//! A headless Chromium on a temporary profile, driven over the DevTools protocol.
//!
//! Chromium is found through `$CHROME_BIN` or well-known names on `PATH`; nothing is downloaded
//! here (`scripts/chrome-fetch.sh` fetches the pinned Chrome for Testing build CI uses). The child
//! is killed by the PID this struct spawned, and its profile directory removed, on drop.

use std::io::{BufRead, BufReader};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use serde_json::{Value, json};

use crate::cdp::{self, Cdp, exception_text};

/// Names a Chromium or Chrome goes by on `PATH` (Chrome for Testing's launcher is `chrome`).
const NAMES: [&str; 5] = ["chrome", "google-chrome", "google-chrome-stable", "chromium", "chromium-browser"];

/// Where Chrome sits on macOS when it isn't on `PATH`.
const MAC_APPS: [&str; 2] = [
    "/Applications/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing",
    "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
];

/// The flags every run gets, besides the profile directory and the debugging port:
///
/// - `--no-sandbox`: the sandbox needs user namespaces, which a container (and root) lacks and
///   recent Ubuntu denies to an unconfined browser. The pages are the tests' own and talk to a
///   server on loopback.
/// - `--autoplay-policy=no-user-gesture-required`, `--mute-audio`: the player starts by itself.
/// - `WebRtcHideLocalIpsWithMdns` off: the browser's host candidates are plain loopback
///   addresses, not `<uuid>.local` names the media server can't resolve.
/// - the three `--disable-*` timers and backgrounding flags: a window nobody looks at keeps
///   decoding and drawing at full rate.
/// - `--use-mock-keychain`: on macOS a navigation loads the profile's cookies, whose key Chrome
///   reads from the login keychain ("Chrome for Testing Safe Storage"); with nobody to answer the
///   keychain's prompt (a CI runner, a headless run) the request waits forever and the tab stays
///   on `about:blank` (#2053). Ignored elsewhere.
const FLAGS: [&str; 14] = [
    "--headless=new",
    "--no-sandbox",
    "--use-mock-keychain",
    "--no-first-run",
    "--no-default-browser-check",
    "--autoplay-policy=no-user-gesture-required",
    "--mute-audio",
    "--disable-dev-shm-usage",
    "--disable-features=WebRtcHideLocalIpsWithMdns",
    "--disable-background-timer-throttling",
    "--disable-renderer-backgrounding",
    "--disable-backgrounding-occluded-windows",
    "--window-size=1280,720",
    "--remote-debugging-port=0",
];

static PROFILES: AtomicUsize = AtomicUsize::new(0);

/// The Chromium to run: `$CHROME_BIN` (which must exist: a path that doesn't is a mistake, not a
/// reason to skip), else a known name on `PATH`, else Chrome's macOS app.
pub fn find() -> Option<PathBuf> {
    if let Some(bin) = std::env::var_os("CHROME_BIN") {
        let bin = PathBuf::from(bin);
        assert!(bin.is_file(), "CHROME_BIN={} is not a file", bin.display());
        return Some(bin);
    }
    let on_path = std::env::var_os("PATH").into_iter().flat_map(|p| std::env::split_paths(&p).collect::<Vec<_>>());
    on_path
        .flat_map(|dir| NAMES.map(|n| dir.join(n)))
        .find(|p| p.is_file())
        .or_else(|| MAC_APPS.iter().map(PathBuf::from).find(|p| p.is_file()))
}

/// The browser process and what it leaves behind: its process group (the PID that was spawned,
/// and the helpers it started) killed, profile directory removed, when dropped.
struct Process {
    child: Child,
    profile: PathBuf,
    /// Chromium's own stderr.
    stderr: Arc<Mutex<String>>,
}

impl Process {
    fn stderr(&self) -> String {
        self.stderr.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        // The group first: the browser's helpers outlive it when it is killed alone. Its id is the
        // child's PID (`process_group(0)`), and nothing else is in it.
        if let Some(group) = i32::try_from(self.child.id()).ok().and_then(rustix::process::Pid::from_raw) {
            let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.profile);
    }
}

/// A running headless browser.
pub struct Chrome {
    cdp: Arc<Mutex<Cdp>>,
    version: String,
    process: Process,
}

impl Chrome {
    /// Starts `bin` and connects to its DevTools endpoint.
    pub fn launch(bin: &Path) -> Result<Chrome, String> {
        let profile = std::env::temp_dir().join(format!("simee-chrome-{}-{}", std::process::id(), PROFILES.fetch_add(1, Ordering::SeqCst)));
        std::fs::create_dir_all(&profile).map_err(|e| format!("profile dir: {e}"))?;
        let mut child = Command::new(bin)
            .args(FLAGS)
            .arg(format!("--user-data-dir={}", profile.display()))
            .arg("about:blank")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            // Its own process group, so the whole browser (zygote, GPU and renderer processes)
            // can be killed with it.
            .process_group(0)
            .spawn()
            .map_err(|e| format!("spawn {}: {e}", bin.display()))?;
        let pipe = child.stderr.take();
        let process = Process { child, profile, stderr: Arc::default() };
        let (url_tx, url_rx) = mpsc::channel();
        let pipe = pipe.ok_or("no stderr")?;
        let log = process.stderr.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(pipe).lines().map_while(Result::ok) {
                if let Some(url) = line.split("DevTools listening on ").nth(1) {
                    let _ = url_tx.send(url.trim().to_owned());
                }
                let mut log = log.lock().unwrap_or_else(|e| e.into_inner());
                log.push_str(&line);
                log.push('\n');
            }
        });
        let url = url_rx
            .recv_timeout(Duration::from_secs(30))
            .map_err(|_| format!("Chromium printed no DevTools URL in 30 s:\n{}", process.stderr()))?;
        let mut cdp = Cdp::connect(&url).map_err(|e| format!("{e}\n{}", process.stderr()))?;
        let version = cdp.call(None, "Browser.getVersion", json!({})).map_err(|e| e.to_string())?;
        let version = version.get("product").and_then(Value::as_str).unwrap_or("unknown").to_owned();
        Ok(Chrome { cdp: Arc::new(Mutex::new(cdp)), version, process })
    }

    /// `HeadlessChrome/158.0.8127.88`, as the browser reports itself.
    pub fn version(&self) -> &str {
        &self.version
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

impl Drop for Chrome {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!(
                "--- chromium console ---\n{}\n--- chromium stderr ({}) ---\n{}\n--- end chromium ---",
                self.console().join("\n"),
                self.process.profile.display(),
                self.stderr()
            );
        }
    }
}

fn lock(cdp: &Mutex<Cdp>) -> MutexGuard<'_, Cdp> {
    cdp.lock().unwrap_or_else(|e| e.into_inner())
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
    /// Evaluates `expression` in the page, waiting for a promise it returns, and gives its value
    /// as JSON (`null` for `undefined`). A script exception is an error.
    pub fn eval(&self, expression: &str) -> Result<Value, cdp::Error> {
        let reply = lock(&self.cdp).call(
            Some(&self.session),
            "Runtime.evaluate",
            json!({ "expression": expression, "awaitPromise": true, "returnByValue": true }),
        )?;
        if let Some(text) = exception_text(&reply) {
            return Err(cdp::Error::Script(text));
        }
        Ok(reply.pointer("/result/value").cloned().unwrap_or(Value::Null))
    }

    /// The tab's top-left `width`×`height` CSS pixels as they show now, as PNG.
    pub fn screenshot(&self, width: u32, height: u32) -> Result<Vec<u8>, cdp::Error> {
        use base64::Engine;
        let clip = json!({ "x": 0, "y": 0, "width": width, "height": height, "scale": 1 });
        let params = json!({ "format": "png", "clip": clip, "captureBeyondViewport": true });
        let shot = lock(&self.cdp).call(Some(&self.session), "Page.captureScreenshot", params)?;
        let data = string(&shot, "data")?;
        base64::engine::general_purpose::STANDARD.decode(data).map_err(|e| cdp::Error::Connection(format!("screenshot: {e}")))
    }

    /// Closes the tab.
    pub fn close(&self) -> Result<(), cdp::Error> {
        lock(&self.cdp).call(None, "Target.closeTarget", json!({ "targetId": self.target_id })).map(drop)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A shell standing in for the browser: it starts a helper (as a browser starts renderers) and
    /// waits for it. Dropping the `Process` must take the helper too, which killing the shell's PID
    /// alone does not.
    #[test]
    fn dropping_the_process_kills_its_helpers_as_well() {
        let mut child = Command::new("sh")
            .args(["-c", "sleep 300 & echo $!; wait"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .process_group(0)
            .spawn()
            .expect("spawn sh");
        let mut line = String::new();
        BufReader::new(child.stdout.take().expect("stdout")).read_line(&mut line).expect("the helper's pid");
        let helper = line.trim().parse::<i32>().ok().and_then(rustix::process::Pid::from_raw).expect("a pid");
        assert!(rustix::process::test_kill_process(helper).is_ok(), "the helper runs");
        drop(Process { child, profile: std::env::temp_dir().join("simee-chrome-test-never-made"), stderr: Arc::default() });
        // The helper is the dead shell's orphan until init reaps it: wait for the kill to land.
        let end = std::time::Instant::now() + Duration::from_secs(5);
        while rustix::process::test_kill_process(helper).is_ok() && std::time::Instant::now() < end {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(rustix::process::test_kill_process(helper).is_err(), "the helper is gone");
    }
}
