//! An installed Chromium, headless on a temporary profile, driven over the DevTools protocol
//! (#4061). Nothing is downloaded or bundled: [`find`] looks for `$CHROME_BIN` and then for a
//! Chromium already installed, and says how to install one when there is none.
//!
//! The browser runs in a group of its own ([`crate::procgroup`]) and is stopped by that recorded
//! PID: asked to close, given five seconds, then the group killed. On Unix the protocol goes over a
//! pipe, so no port is opened and a browser whose simee dies sees the pipe end and exits; on
//! Windows it goes over a WebSocket on loopback and the browser is in a Job Object.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::procgroup;
use cdp::{Cdp, exception_text};

pub mod cdp;

/// Names a Chromium goes by on `PATH` (Chrome for Testing's launcher is `chrome`).
#[cfg(not(windows))]
const NAMES: &[&str] = &["chrome", "google-chrome", "google-chrome-stable", "chromium", "chromium-browser", "microsoft-edge"];
#[cfg(windows)]
const NAMES: &[&str] = &["chrome.exe", "chromium.exe", "msedge.exe"];

/// Where a browser sits when it isn't on `PATH`: absolute on macOS, under the program
/// directories on Windows.
#[cfg(not(windows))]
const APPS: &[&str] = &[
    "/Applications/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing",
    "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
    "/Applications/Chromium.app/Contents/MacOS/Chromium",
    "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
];
#[cfg(windows)]
const APPS: &[&str] =
    &[r"Google\Chrome\Application\chrome.exe", r"Chromium\Application\chrome.exe", r"Microsoft\Edge\Application\msedge.exe"];

/// The command that installs a browser on this OS.
const INSTALL: &str = if cfg!(target_os = "macos") {
    "`brew install --cask google-chrome`"
} else if cfg!(windows) {
    "`winget install Google.Chrome`"
} else {
    "`sudo apt-get install chromium` (Debian; `sudo dnf install chromium` on Fedora)"
};

/// The flags every run gets, besides the profile directory and how to reach the browser.
///
/// `--use-mock-keychain`: on macOS a navigation loads the profile's cookies, whose key Chrome
/// reads from the login keychain; with nobody to answer the keychain's prompt the request waits
/// forever (#2053). Ignored elsewhere.
const FLAGS: &[&str] =
    &["--headless=new", "--use-mock-keychain", "--no-first-run", "--no-default-browser-check", "--disable-dev-shm-usage"];

/// How long a browser has to answer its first command.
const START: Duration = Duration::from_secs(30);
/// How long it has to close by itself, and then to be gone after being killed.
const STOP: Duration = Duration::from_secs(5);

static PROFILES: AtomicUsize = AtomicUsize::new(0);

/// The Chromium to run.
///
/// # Errors
/// When there is none, how to install one; when `$CHROME_BIN` names no file, that (it is a
/// mistake, not a reason to take another).
pub fn find() -> Result<PathBuf, String> {
    let dirs = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect()).unwrap_or_default();
    find_in(std::env::var_os("CHROME_BIN").map(PathBuf::from), dirs, apps())
}

fn apps() -> Vec<PathBuf> {
    #[cfg(not(windows))]
    return APPS.iter().map(PathBuf::from).collect();
    #[cfg(windows)]
    return ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"]
        .into_iter()
        .filter_map(std::env::var_os)
        .flat_map(|root| APPS.iter().map(move |app| Path::new(&root).join(app)))
        .collect();
}

fn find_in(named: Option<PathBuf>, path: Vec<PathBuf>, apps: Vec<PathBuf>) -> Result<PathBuf, String> {
    if let Some(bin) = named {
        return if bin.is_file() { Ok(bin) } else { Err(format!("CHROME_BIN={} is not a file", bin.display())) };
    }
    path.iter().flat_map(|dir| NAMES.iter().map(move |name| dir.join(name))).chain(apps).find(|p| p.is_file()).ok_or_else(|| {
        format!("no Chromium is installed: install one with {INSTALL}, or set CHROME_BIN to a Chromium or Chrome executable")
    })
}

/// The browser process and what it leaves behind: stopped by the PID that was spawned (its group,
/// which holds the helpers it started) and its profile directory removed, when dropped.
struct Process {
    child: Child,
    group: procgroup::Group,
    profile: PathBuf,
    /// Chromium's own stderr.
    stderr: Arc<Mutex<String>>,
}

impl Process {
    fn stderr(&self) -> String {
        lock(&self.stderr).clone()
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        // The group first, while its leader is unreaped: the helpers outlive a browser killed alone.
        self.group.kill();
        let _ = self.child.kill();
        let end = Instant::now() + STOP;
        while matches!(self.child.try_wait(), Ok(None)) && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(10));
        }
        // A helper still dying can write one more file into the profile.
        while std::fs::remove_dir_all(&self.profile).is_err() && self.profile.exists() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

/// A new directory only its owner can read, for a browser's profile.
fn profile_dir() -> Result<PathBuf, String> {
    let nanos = std::time::SystemTime::UNIX_EPOCH.elapsed().map_or(0, |d| d.as_nanos());
    let n = PROFILES.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("simee-chrome-{}-{n}-{nanos}", std::process::id()));
    use sim_core::hostfs::DirBuilderExt as _;
    std::fs::DirBuilder::new().mode(0o700).create(&dir).map_err(|e| format!("profile directory {}: {e}", dir.display()))?;
    Ok(dir)
}

/// A running headless browser.
pub struct Browser {
    cdp: Arc<Mutex<Cdp>>,
    version: String,
    process: Process,
}

impl Browser {
    /// Starts `bin` with `flags` besides the ones every run gets, and connects to it.
    ///
    /// # Errors
    /// When it can't be started or doesn't answer in time, with what it wrote to stderr.
    pub fn launch(bin: &Path, flags: &[&str]) -> Result<Browser, String> {
        let profile = profile_dir()?;
        let mut command = command(bin);
        command.args(FLAGS).args(flags).arg(format!("--user-data-dir={}", profile.display())).arg("about:blank").stderr(Stdio::piped());
        let (mut child, group) = match procgroup::spawn(&mut command) {
            Ok(spawned) => spawned,
            Err(e) => {
                let _ = std::fs::remove_dir_all(&profile);
                return Err(format!("can't start {}: {e}", bin.display()));
            }
        };
        let log: Arc<Mutex<String>> = Arc::default();
        let (url_tx, url_rx) = mpsc::channel();
        if let Some(pipe) = child.stderr.take() {
            let log = log.clone();
            std::thread::spawn(move || {
                for line in BufReader::new(pipe).lines().map_while(Result::ok) {
                    if let Some(url) = line.split("DevTools listening on ").nth(1) {
                        let _ = url_tx.send(url.trim().to_owned());
                    }
                    let mut log = lock(&log);
                    log.push_str(&line);
                    log.push('\n');
                }
            });
        }
        let mut process = Process { child, group, profile, stderr: log };
        let started = connect(&mut process.child, &url_rx).and_then(|mut cdp| {
            let version = cdp.call_within(None, "Browser.getVersion", json!({}), START).map_err(|e| e.to_string())?;
            Ok((cdp, version.get("product").and_then(Value::as_str).unwrap_or("unknown").to_owned()))
        });
        match started {
            Ok((cdp, version)) => Ok(Browser { cdp: Arc::new(Mutex::new(cdp)), version, process }),
            Err(e) => {
                // Its stderr's last lines may still be on their way.
                std::thread::sleep(Duration::from_millis(200));
                Err(format!("{} didn't start: {e}\n{}", bin.display(), process.stderr()))
            }
        }
    }

    /// `HeadlessChrome/158.0.8127.88`, as the browser reports itself.
    pub fn version(&self) -> &str {
        &self.version
    }

    /// The process started.
    pub fn pid(&self) -> u32 {
        self.process.child.id()
    }

    /// The profile directory, removed with the browser.
    pub fn profile(&self) -> &Path {
        &self.process.profile
    }

    /// Chromium's stderr so far.
    pub fn stderr(&self) -> String {
        self.process.stderr()
    }

    /// What the pages logged to their consoles, and what crashed.
    pub fn console(&self) -> Vec<String> {
        let mut cdp = lock(&self.cdp);
        let _ = cdp.pump(Duration::from_millis(1));
        cdp.log().to_vec()
    }

    /// A new tab on `url`.
    ///
    /// # Errors
    /// The browser's, or a broken connection.
    pub fn new_page(&self, url: &str) -> Result<Page, cdp::Error> {
        let mut cdp = lock(&self.cdp);
        let target = cdp.call(None, "Target.createTarget", json!({ "url": url }))?;
        let target_id = string(&target, "targetId")?;
        let attached = cdp.call(None, "Target.attachToTarget", json!({ "targetId": target_id, "flatten": true }))?;
        let session = string(&attached, "sessionId")?;
        cdp.call(Some(&session), "Runtime.enable", json!({}))?;
        drop(cdp);
        Ok(Page { cdp: self.cdp.clone(), session, target_id })
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        // Asked first, so it takes its helpers with it; `Process` kills what is left.
        let mut cdp = lock(&self.cdp);
        if cdp.call_within(None, "Browser.close", json!({}), STOP).is_ok() {
            // Until the connection ends, which is the browser exiting.
            let end = Instant::now() + STOP;
            while Instant::now() < end && cdp.pump(Duration::from_millis(50)).is_ok() {}
        }
    }
}

/// What `sh` runs to give the browser its two pipes as fds 3 and 4, then become it (the same PID).
#[cfg(unix)]
const HANDOFF: &str = r#"exec "$0" "$@" 3<&0 4>&1 </dev/null >/dev/null"#;

#[cfg(unix)]
fn command(bin: &Path) -> Command {
    let mut command = Command::new("/bin/sh");
    command.args(["-c", HANDOFF]).arg(bin).arg("--remote-debugging-pipe");
    command.stdin(Stdio::piped()).stdout(Stdio::piped());
    command
}

#[cfg(unix)]
fn connect(child: &mut Child, _url: &mpsc::Receiver<String>) -> Result<Cdp, String> {
    match (child.stdin.take(), child.stdout.take()) {
        (Some(to), Some(from)) => Ok(Cdp::pipe(to, from)),
        _ => Err("no pipe to it".into()),
    }
}

#[cfg(windows)]
fn command(bin: &Path) -> Command {
    let mut command = Command::new(bin);
    command.arg("--remote-debugging-port=0").stdin(Stdio::null()).stdout(Stdio::null());
    command
}

#[cfg(windows)]
fn connect(_child: &mut Child, url: &mpsc::Receiver<String>) -> Result<Cdp, String> {
    let url = url.recv_timeout(START).map_err(|_| format!("it printed no DevTools URL in {} s", START.as_secs()))?;
    Cdp::connect(&url).map_err(|e| e.to_string())
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn string(value: &Value, key: &str) -> Result<String, cdp::Error> {
    value.get(key).and_then(Value::as_str).map(str::to_owned).ok_or_else(|| cdp::Error::Connection(format!("no `{key}` in {value}")))
}

/// One tab.
#[derive(Clone)]
pub struct Page {
    cdp: Arc<Mutex<Cdp>>,
    session: String,
    target_id: String,
}

impl Page {
    /// One DevTools command to this tab.
    ///
    /// # Errors
    /// The browser's, or a broken connection.
    pub fn call(&self, method: &str, params: Value) -> Result<Value, cdp::Error> {
        lock(&self.cdp).call(Some(&self.session), method, params)
    }

    /// Evaluates `expression` in the page, waiting for a promise it returns, and gives its value
    /// as JSON (`null` for `undefined`). A script exception is an error.
    ///
    /// # Errors
    /// The script's exception, the browser's error, or a broken connection.
    pub fn eval(&self, expression: &str) -> Result<Value, cdp::Error> {
        let reply = self.call("Runtime.evaluate", json!({ "expression": expression, "awaitPromise": true, "returnByValue": true }))?;
        if let Some(text) = exception_text(&reply) {
            return Err(cdp::Error::Script(text));
        }
        Ok(reply.pointer("/result/value").cloned().unwrap_or(Value::Null))
    }

    /// The tab's `width`×`height` CSS pixels from `x`, `y` as they show now, as PNG.
    ///
    /// # Errors
    /// The browser's, or a broken connection.
    pub fn screenshot_at(&self, x: f64, y: f64, width: u32, height: u32) -> Result<Vec<u8>, cdp::Error> {
        use base64::Engine as _;
        let clip = json!({ "x": x, "y": y, "width": width, "height": height, "scale": 1 });
        let params = json!({ "format": "png", "clip": clip, "captureBeyondViewport": true });
        let shot = self.call("Page.captureScreenshot", params)?;
        let data = string(&shot, "data")?;
        base64::engine::general_purpose::STANDARD.decode(data).map_err(|e| cdp::Error::Connection(format!("screenshot: {e}")))
    }

    /// The tab's top-left `width`×`height` CSS pixels, as PNG.
    ///
    /// # Errors
    /// The browser's, or a broken connection.
    pub fn screenshot(&self, width: u32, height: u32) -> Result<Vec<u8>, cdp::Error> {
        self.screenshot_at(0.0, 0.0, width, height)
    }

    /// Closes the tab.
    ///
    /// # Errors
    /// The browser's, or a broken connection.
    pub fn close(&self) -> Result<(), cdp::Error> {
        lock(&self.cdp).call(None, "Target.closeTarget", json!({ "targetId": self.target_id })).map(drop)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_browser_is_found_by_name_and_its_absence_says_how_to_install_one() {
        let dir = std::env::temp_dir().join(format!("simee-browser-find-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a directory");
        let bin = dir.join(NAMES[1]);
        let none = find_in(None, vec![dir.clone()], Vec::new()).expect_err("nothing there");
        assert!(none.contains(INSTALL) && none.contains("CHROME_BIN"), "{none}");
        std::fs::write(&bin, "").expect("a file");
        assert_eq!(find_in(None, vec![dir.clone()], Vec::new()), Ok(bin.clone()));
        assert_eq!(find_in(None, Vec::new(), vec![bin.clone()]), Ok(bin.clone()));
        let wrong = find_in(Some(dir.join("nope")), vec![dir.clone()], Vec::new()).expect_err("named wrongly");
        assert!(wrong.contains("CHROME_BIN") && wrong.contains("nope"), "{wrong}");
        std::fs::remove_dir_all(dir).ok();
    }

    /// A shell standing in for the browser: it starts a helper (as a browser starts renderers) and
    /// waits for it. Dropping the `Process` must take the helper too, which killing the shell's PID
    /// alone does not.
    #[cfg(unix)]
    #[test]
    fn dropping_the_process_kills_its_helpers_as_well() {
        let mut command = Command::new("sh");
        command.args(["-c", "sleep 300 & echo $!; wait"]).stdin(Stdio::null()).stdout(Stdio::piped());
        let (mut child, group) = procgroup::spawn(&mut command).expect("spawn sh");
        let mut line = String::new();
        BufReader::new(child.stdout.take().expect("stdout")).read_line(&mut line).expect("the helper's pid");
        let helper = line.trim().parse::<i32>().ok().and_then(rustix::process::Pid::from_raw).expect("a pid");
        assert!(rustix::process::test_kill_process(helper).is_ok(), "the helper runs");
        let profile = std::env::temp_dir().join("simee-chrome-test-never-made");
        drop(Process { child, group, profile, stderr: Arc::default() });
        // The helper is the dead shell's orphan until init reaps it: wait for the kill to land.
        let end = Instant::now() + Duration::from_secs(5);
        while rustix::process::test_kill_process(helper).is_ok() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(rustix::process::test_kill_process(helper).is_err(), "the helper is gone");
    }

    /// The shell hands its standard input and output to the program as fds 3 and 4.
    #[cfg(unix)]
    #[test]
    fn a_program_is_given_the_two_pipes_a_browser_reads_and_writes() {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", HANDOFF, "/bin/sh", "-c", "cat <&3 >&4"]).stdin(Stdio::piped()).stdout(Stdio::piped());
        let mut child = command.spawn().expect("spawn");
        std::io::Write::write_all(&mut child.stdin.take().expect("stdin"), b"ping").expect("written");
        let out = child.wait_with_output().expect("output");
        assert_eq!(out.stdout, b"ping");
    }
}
