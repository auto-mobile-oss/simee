//! `tooling_xcode {action: install}` with neither `xip` nor `from` (#3662): simee gets the file first.
//!
//! - **Native, the default:** the user's own browser. `sim_apple_tooling::xcode_download` opens Apple's page and
//!   waits for the file in Downloads; then the install of `xcode_install` runs on it as on any `xip`, with every
//!   check. No file within the wait answers `needs_download`, and the same call goes on.
//! - **`backend: stock`:** a tool the user has: `xcodes`, else `mas`, which has only the App Store's newest
//!   release. Each signs in and checks what it downloads itself. `auto` never takes one of them.
//!
//! simee asks for no Apple Account and no password. `mas` needs root and would ask for a password, so it runs
//! only where sudo needs none; elsewhere the answer is the command for the user's terminal.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::Value;
use sim_apple_tooling::apple_setup::Get;
use sim_apple_tooling::xcode_remove::Installed;
use sim_apple_tooling::{xcode_download, xcode_releases};

use super::xcode_install::Install;
use crate::params::opt_u64;

/// How long a call waits for the browser's download unless told: a sign-in and a few gigabytes.
pub const WAIT: Duration = Duration::from_secs(30 * 60);
/// The longest `timeout_ms`.
const LONGEST: Duration = Duration::from_secs(6 * 3600);

/// The wait for a browser's download.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fetch {
    /// The browser's download folder; relative when the user has no home folder, and refused then.
    pub folder: PathBuf,
    pub wait: Duration,
}

/// `timeout_ms`, and the user's Downloads.
pub(crate) fn fetch(p: &Value) -> Result<Fetch, String> {
    let wait = opt_u64(p, "timeout_ms").map_or(WAIT, Duration::from_millis);
    if wait > LONGEST {
        return Err(format!("`timeout_ms` is at most {} (6 hours): repeating the call goes on waiting", LONGEST.as_millis()));
    }
    Ok(Fetch { folder: downloads(), wait })
}

/// Whether a call with these parameters gets an Xcode first: it downloads the one `from` names, opens the user's
/// browser, or runs their `xcodes` or `mas`.
pub fn fetches(p: &Value) -> bool {
    p.get("action").and_then(Value::as_str) == Some("install") && p.get("xip").is_none_or(Value::is_null)
}

/// What such a call does, for the person confirming it. Nothing is fetched for the answer: the page is named in
/// full when the release list is here.
pub fn consent(state: Option<&Path>, p: &Value) -> String {
    let version = p.get("version").and_then(Value::as_str).unwrap_or("?");
    let dir = p.get("dir").and_then(Value::as_str).map_or_else(sim_apple_tooling::apple_setup::xcode_dir, str::to_owned);
    if let Some(from) = p.get("from").and_then(Value::as_str) {
        // An address may have a secret in its query.
        let shown = sim_core::dirs::address_shown(from.trim());
        let bucket = if from.trim().starts_with("s3://") { ", signed with this Mac's AWS credentials," } else { "" };
        return format!("download Xcode {version} (gigabytes) from {shown}{bucket} and install it in {dir} once it is checked as Apple's");
    }
    if p.get("backend").and_then(Value::as_str) == Some("stock") {
        return format!(
            "run the `xcodes` on this Mac, or its `mas` when there is no `xcodes`, to download Xcode {version} from Apple (gigabytes) and install it in {dir}"
        );
    }
    let known = || {
        let list = xcode_releases::parse(&std::fs::read_to_string(xcode_releases::cache_path(state?)).ok()?).ok()?;
        xcode_download::find(&list, sim_apple_tooling::apple_setup::parse_xcode(version).ok()?, cfg!(target_arch = "aarch64")).ok()
    };
    let page = known().map_or_else(|| format!("Xcode {version}'s page under {}", xcode_download::GATE), |d| d.url());
    format!(
        "open {page} in your browser on this Mac, unless the file is in your Downloads folder already; you sign in to Apple there yourself, and simee installs the Xcode {version} it downloads (gigabytes) in {dir}"
    )
}

fn downloads() -> PathBuf {
    PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join("Downloads")
}

#[cfg(target_os = "macos")]
pub(crate) use unix::tool;
#[cfg(unix)]
pub(crate) use unix::{for_setup, here};

/// Gets and installs on this host.
#[cfg(not(unix))]
pub(crate) fn here(_: &Path, _: Vec<Installed>, _: &Install, _: &Fetch) -> Result<Value, String> {
    Err(super::xcode_install::NOT_HERE.into())
}

/// Guided setup's step.
#[cfg(not(unix))]
pub(crate) fn for_setup(_: &Path, _: Vec<Installed>, _: &Get) -> Result<Value, String> {
    Err(super::xcode_install::NOT_HERE.into())
}

#[cfg(unix)]
mod unix {
    use std::process::Command;
    use std::time::Instant;

    use serde_json::json;
    use sim_apple_tooling::xcode_download::{Desk, Download, Found, Why};
    use sim_apple_tooling::xcode_install::{Fail, Host, Request, Source, app_name, run};
    use sim_apple_tooling::xcode_releases::Release;
    use sim_apple_tooling::{apple_setup, runtime_fetch, xcode_prepare};
    use sim_core::backend::Requested;
    use sim_core::support::{Version, xcode_version};

    use sim_api_core::bounded::{passes, stdout};

    use super::*;
    use crate::progress::{call_canceled, call_step};
    use crate::tooling::setup::{Exec, run_command_said};
    use crate::tooling::xcode::Host as _;
    use crate::tooling::xcode_install::{FirstRun, NOT_HERE, Tools, ended, with};
    use crate::tooling::{apple, xcode};

    /// Xcode's number in the App Store.
    const APP_STORE_ID: &str = "497799835";
    /// How long a tool gets after each signal once the call is canceled.
    const GRACE: Duration = Duration::from_secs(5);
    /// How long a question to this host may take.
    const ASK: Duration = Duration::from_secs(5);

    /// How long `xcodes` or `mas` may take: a slow download, and no wait without an end.
    const TOOL: Duration = Duration::from_secs(3 * 3600);

    /// Runs its arguments in a session of their own, so that a tool that asks for a password on `/dev/tty` fails at
    /// once: as a background group of the user's terminal it would be stopped there for good. A signal goes on to
    /// all of them, and TERM ends in KILL.
    const DETACHED: &str = "use POSIX (); \
        my $p = fork; defined $p or exit 126; \
        if (!$p) { POSIX::setsid(); exec { $ARGV[0] } @ARGV; exit 127 } \
        $SIG{INT} = sub { kill 'INT', -$p }; \
        $SIG{TERM} = sub { kill 'TERM', -$p; alarm 3 }; \
        $SIG{ALRM} = sub { kill 'KILL', -$p }; \
        while (waitpid($p, 0) != $p) { exit 126 if $! == POSIX::ECHILD() } \
        exit($? & 127 ? 128 + ($? & 127) : $? >> 8);";

    /// Runs one of the user's tools without a terminal, for `limit` at most.
    pub(crate) fn run_tool(name: &str, argv: &[String], limit: Duration) -> Exec {
        let mut cmd = Command::new("/usr/bin/perl");
        cmd.args(["-e", DETACHED, "--"]).args(argv).env("NO_COLOR", "1");
        let begun = Instant::now();
        match run_command_said(cmd, name, &|| call_canceled() || begun.elapsed() >= limit, GRACE).0 {
            Exec::Cancelled if !call_canceled() => {
                Exec::Failed { status: "stopped".into(), tail: format!("it didn't end within {} minutes", limit.as_secs().div_ceil(60)) }
            }
            done => done,
        }
    }

    /// The same, for as long as a download may take.
    pub(crate) fn tool(name: &str, argv: &[String]) -> Exec {
        run_tool(name, argv, TOOL)
    }

    /// The user's screen, for real.
    pub(crate) struct Screen<'a> {
        pub start: Instant,
        pub launchctl: &'a Path,
        pub open: &'a Path,
        pub root: bool,
        /// Whether the environment has the variable.
        pub set: &'a dyn Fn(&str) -> bool,
    }

    impl Desk for Screen<'_> {
        fn no_browser(&self) -> Option<String> {
            let mut asked = Command::new(self.launchctl);
            asked.arg("managername");
            let session = stdout(asked, ASK);
            let container = ["/.dockerenv", "/run/.containerenv"].iter().any(|f| Path::new(f).exists());
            xcode_download::no_desktop(self.set, self.root, container, session.as_deref())
        }

        fn open(&self, url: &str) -> Result<(), String> {
            let mut cmd = Command::new(self.open);
            cmd.arg(url);
            match run_command_said(cmd, "open", &call_canceled, GRACE).0 {
                Exec::Done => Ok(()),
                Exec::Failed { status, tail } => Err(format!("the browser didn't open ({status}: {})", tail.trim())),
                Exec::Cancelled => Err("the call was canceled".into()),
            }
        }

        fn now(&self) -> Duration {
            self.start.elapsed()
        }

        fn pause(&self, time: Duration) {
            let end = Instant::now() + time;
            while Instant::now() < end && !call_canceled() {
                std::thread::sleep(Duration::from_millis(100));
            }
        }

        fn canceled(&self) -> bool {
            call_canceled()
        }

        fn step(&self, waited: u64, limit: u64, message: &str) {
            call_step("downloading", waited, limit, message);
        }
    }

    /// The tools a stock install takes, so a test answers for them.
    pub(crate) trait Stock {
        fn find(&self, name: &str) -> Option<String>;
        fn run(&self, name: &str, argv: &[String]) -> Exec;
        /// Whether a command gets root here without anyone typing a password.
        fn root(&self) -> bool;
    }

    pub(crate) struct Users<'a> {
        pub id: &'a Path,
        pub sudo: &'a Path,
    }

    impl Stock for Users<'_> {
        fn find(&self, name: &str) -> Option<String> {
            apple::helper(name)
        }

        fn run(&self, name: &str, argv: &[String]) -> Exec {
            tool(name, argv)
        }

        fn root(&self) -> bool {
            let id = |arg: &str| {
                let mut cmd = Command::new(self.id);
                cmd.arg(arg);
                stdout(cmd, ASK)
            };
            let Some((uid, groups)) = id("-u").zip(id("-Gn")) else { return false };
            // Never tried for a user outside `admin`: sudo would only report it.
            let may = uid.trim() == "0" || xcode_prepare::can_sudo(&uid, &groups) == Some(true);
            let mut sudo = Command::new(self.sudo);
            sudo.args(["-n", "-v"]);
            may && (uid.trim() == "0" || passes(sudo, ASK) == Some(true))
        }
    }

    /// What an install with neither `xip` nor `from` reads and runs.
    pub(crate) struct Env<'a> {
        pub apple: &'a dyn Host,
        pub first_run: FirstRun<'a>,
        pub desk: &'a dyn Desk,
        pub stock: &'a dyn Stock,
        pub releases: &'a dyn Fn() -> Result<Vec<Release>, String>,
        pub state: &'a Path,
        pub installed: Vec<Installed>,
        /// Where the App Store puts apps.
        pub applications: &'a Path,
        /// This Mac's macOS.
        pub macos: &'a dyn Fn() -> Option<Version>,
    }

    fn real(state: &Path, installed: Vec<Installed>, f: impl FnOnce(&Env<'_>) -> Result<Value, String>) -> Result<Value, String> {
        if !cfg!(target_os = "macos") {
            return Err(NOT_HERE.into());
        }
        sim_core::mounts::refuse(sim_core::mounts::PLACES)?;
        f(&Env {
            apple: &Tools::default(),
            first_run: &apple::first_run_of,
            desk: &Screen {
                start: Instant::now(),
                launchctl: Path::new("/bin/launchctl"),
                open: Path::new("/usr/bin/open"),
                root: rustix::process::geteuid().is_root(),
                set: &|k| std::env::var_os(k).is_some_and(|v| !v.is_empty()),
            },
            stock: &Users { id: Path::new("/usr/bin/id"), sudo: Path::new("/usr/bin/sudo") },
            releases: &|| xcode::Real { state_dir: state }.releases(false).map(|(list, _)| list),
            state,
            installed,
            applications: Path::new(apple_setup::XCODE_DIR),
            macos: &|| {
                let mut asked = Command::new("/usr/bin/sw_vers");
                asked.arg("-productVersion");
                Version::parse(stdout(asked, ASK)?.trim())
            },
        })
    }

    pub(crate) fn here(state: &Path, installed: Vec<Installed>, i: &Install, fetch: &Fetch) -> Result<Value, String> {
        real(state, installed, |e| get(e, i, fetch, None))
    }

    /// Guided setup's step: the address is the one its plan showed.
    pub(crate) fn for_setup(state: &Path, installed: Vec<Installed>, g: &Get) -> Result<Value, String> {
        real(state, installed, |e| setup_step(e, g, &Fetch { folder: downloads(), wait: WAIT }, xcode::project_unnamed_digest()))
    }

    pub(crate) fn setup_step(e: &Env<'_>, g: &Get, fetch: &Fetch, unnamed_digest: Option<PathBuf>) -> Result<Value, String> {
        // Setup makes the folder an Xcode goes to, as `xcodes` needs it (#5612).
        std::fs::create_dir_all(&g.dir).map_err(|e| format!("can't make the directory {}: {e}", g.dir))?;
        let request = Request {
            version: g.download.version,
            source: Source::Local(fetch.folder.clone()),
            sha256: g.sha256.clone(),
            dir: PathBuf::from(&g.dir),
            backend: g.backend,
        };
        get(e, &Install { request, pin: false, fetch: None, digest_file: None, unnamed_digest }, fetch, Some(&g.download))
    }

    /// Gets the release `i` asks for and installs it. `known`: where Apple has it, when that is settled.
    pub(crate) fn get(e: &Env<'_>, i: &Install, fetch: &Fetch, known: Option<&Download>) -> Result<Value, String> {
        let req = &i.request;
        // What would refuse the install, or make it needless, is said before gigabytes are downloaded.
        if run::present(req, &e.installed).map_err(|f| failed(req.version, f))?.is_some() {
            return with(e.apple, e.first_run, e.state, &e.installed, i);
        }
        run::writable(&req.dir).map_err(|why| failed(req.version, why.into()))?;
        if req.backend == Requested::Stock {
            return stock(e, i);
        }
        if !fetch.folder.is_absolute() {
            return Err(
                "this user has no home folder (`HOME` isn't set), so there is no Downloads to look in: name the .xip with `xip`".into()
            );
        }
        let download = match known {
            Some(d) => d.clone(),
            None => xcode_download::find(&(e.releases)()?, req.version, e.apple.arm64())?,
        };
        let found = xcode_download::wait(e.desk, &download, &fetch.folder, fetch.wait, e.apple.arm64(), &|| {
            xcode_download::fits(
                &download,
                (e.macos)(),
                e.apple.free(&req.dir),
                xcode_download::app_bytes(&req.dir),
                e.apple.free(&fetch.folder),
            )
        });
        match found.map_err(|f| failed(req.version, f))? {
            Found::NotYet { why, opened, unfinished, other } => {
                Ok(needs_download(&download, &fetch.folder, &why, opened, unfinished.as_deref(), other.as_deref()))
            }
            Found::File { path, others, opened } => {
                let path = match &req.sha256 {
                    Some(want) if !others.is_empty() => with_digest(e.apple, want, &path, &others).map_err(|f| failed(req.version, f))?,
                    _ => path,
                };
                let mut i = i.clone();
                i.request.source = Source::Local(path.clone());
                let mut out = with(e.apple, e.first_run, e.state, &e.installed, &i).map_err(|why| {
                    if why.starts_with("canceled") {
                        return why;
                    }
                    format!("{why}. simee left {} as it was: if the file is the problem, move it away and repeat this call to download it again", path.display())
                })?;
                out["url"] = json!(download.url());
                out["opened_browser"] = json!(opened);
                let mut note =
                    format!("simee left your download where it is and doesn't need it any more: you can delete {}", path.display());
                if !others.is_empty() {
                    note.push_str(&format!(". It is the one simee took of {} whole files of Xcode {}", others.len() + 1, req.version));
                }
                if let Some(more) = out["note"].as_str() {
                    note = format!("{more}. {note}");
                }
                out["note"] = json!(note);
                Ok(out)
            }
        }
    }

    /// The one of several whole files that has the digest `want`; `first` when none does, which the install then refuses.
    fn with_digest(host: &dyn Host, want: &str, first: &Path, others: &[PathBuf]) -> Result<PathBuf, Fail> {
        for path in std::iter::once(first).chain(others.iter().map(PathBuf::as_path)) {
            host.step("hashing", 0, 0, &format!("comparing the digest of {}", path.display()));
            let hashed = runtime_fetch::hash_file_watched(path, &|| host.canceled(), &|_| {});
            if host.canceled() {
                return Err(Fail::Canceled);
            }
            if hashed.is_ok_and(|(_, sha)| sha == want) {
                return Ok(path.to_owned());
            }
        }
        Ok(first.to_owned())
    }

    fn failed(version: Version, why: Fail) -> String {
        match why {
            Fail::Canceled => {
                format!("canceled: Xcode {version} was not installed. A download your browser began goes on, and the same call finds it")
            }
            why => ended(&version.to_string(), why),
        }
    }

    fn needs_download(d: &Download, folder: &Path, why: &Why, opened: bool, unfinished: Option<&Path>, other: Option<&Path>) -> Value {
        let (url, file, at) = (d.url(), d.file(), folder.display());
        let elsewhere = "If it is saved in another folder, name it with `xip` (`--xip`).";
        let (reason, mut next) = match why {
            Why::NoBrowser(why) => (
                "no_browser",
                format!(
                    "{why}, so no browser was opened. Open {url} in a browser, sign in to Apple there and save {file} in {at} on this Mac; then repeat this call. {elsewhere}"
                ),
            ),
            Why::Unreadable(e) => (
                "downloads_unreadable",
                format!(
                    "{at} can't be read ({e}): macOS keeps Downloads from programs that weren't allowed there. Either allow the app simee runs in (System Settings, Privacy & Security, Files & Folders) and repeat this call, or download {file} from {url}, move it to a folder outside Downloads, Documents and the Desktop, and name it with `xip` (`--xip`)."
                ),
            ),
            Why::Time { coming: true, .. } => {
                ("downloading", format!("{file} is still being downloaded: repeat this call to go on waiting for it."))
            }
            Why::Expanded(app) => (
                "expanded_app",
                format!(
                    "{} is in {at} and its .xip isn't: your browser seems to have expanded the download by itself (Safari's setting \"Open 'safe' files after downloading\"). simee installs only from the .xip, whose signature it can check. Turn that setting off, move that app out of {at} and repeat this call; or, if you trust it, move it to the Applications folder yourself.",
                    app.display()
                ),
            ),
            Why::Time { limit, coming: false } if other.is_some() => (
                "waiting",
                format!(
                    "{file} wasn't in {at} after {} minutes, and {} is still being downloaded. Chrome calls a download that until it ends, so simee can't tell whether it is Xcode: don't start another one, and repeat this call. If it isn't Xcode, repeat this call once it has ended, and simee opens {url}.",
                    limit.as_secs().div_ceil(60),
                    other.map(|o| o.display().to_string()).unwrap_or_default()
                ),
            ),
            Why::Time { limit, coming: false } => (
                "waiting",
                format!(
                    "{file} wasn't in {at} after {} minutes. Sign in to Apple at {url} and let the browser save it there; then repeat this call. {elsewhere}",
                    limit.as_secs().div_ceil(60)
                ),
            ),
        };
        if let Some(f) = unfinished {
            next.push_str(&format!(" {} isn't a whole .xip: if nothing is downloading it any more, move it away.", f.display()));
        }
        json!({
            "action": "install", "status": "needs_download", "version": d.version.to_string(), "reason": reason, "url": url,
            "file": file, "folder": folder, "opened_browser": opened, "next": next,
        })
    }

    /// The command of `by` for the user's own terminal, where it can ask for a password.
    fn needs_terminal(v: Version, by: &str, argv: &[String]) -> Value {
        let args = argv.iter().skip(1).map(|a| if a.contains(' ') { format!("'{a}'") } else { a.clone() });
        let command = std::iter::once(by.to_owned()).chain(args).collect::<Vec<_>>().join(" ");
        let first = if by == "mas" { "sign in to the App Store, " } else { "" };
        let new = if by == "mas" { format!(" (`mas get {APP_STORE_ID}` for an account that never had Xcode)") } else { String::new() };
        let next = format!(
            "{by} needs root and asks for your password itself, which simee never handles: {first}run `{command}` in your own terminal{new}, then repeat this call"
        );
        json!({"action": "install", "status": "needs_terminal", "version": v.to_string(), "command": command, "next": next})
    }

    /// `xcodes`, else `mas`.
    fn stock(e: &Env<'_>, i: &Install) -> Result<Value, String> {
        let req = &i.request;
        let v = req.version;
        if req.sha256.is_some() {
            let whose =
                i.digest_file.as_ref().map_or_else(|| "`xip_sha256`".to_owned(), |f| format!("the `xcode_xip_sha256` in {}", f.display()));
            return Err(format!(
                "xcodes and mas pick the file they download, so {whose} can't be compared with it: a digest goes with `xip`, with `from`, or with the browser (leave `backend` out)"
            ));
        }
        let (by, argv, app) = if let Some(xcodes) = e.stock.find("xcodes") {
            // It refuses a folder that isn't there.
            std::fs::create_dir_all(&req.dir).map_err(|e| format!("{}: {e}", req.dir.display()))?;
            let argv = apple_setup::xcodes_argv(&xcodes, e.stock.find("aria2c").as_deref(), v, &req.dir.display().to_string());
            ("xcodes", argv, req.dir.join(app_name(v)))
        } else if let Some(mas) = e.stock.find("mas") {
            let app = e.applications.join("Xcode.app");
            match xcode_download::newest(&(e.releases)()?) {
                Some(n) if n == v => {}
                Some(n) => {
                    return Err(format!(
                        "mas gets only the App Store's release, the newest: that is Xcode {n}, not {v}. Leave `backend` out to get {v} through your browser"
                    ));
                }
                None => return Err("the release list has no final Xcode, so whether mas would get this one isn't known".into()),
            }
            if req.dir != e.applications {
                return Err(format!(
                    "mas installs into {} only: leave `dir` out, or leave `backend` out to use your browser",
                    e.applications.display()
                ));
            }
            if std::fs::symlink_metadata(&app).is_ok() {
                return Err(format!("mas would put Xcode {v} at {}, which is there: simee replaces nothing", app.display()));
            }
            let argv = vec![mas, "install".to_owned(), APP_STORE_ID.to_owned()];
            if !e.stock.root() {
                return Ok(needs_terminal(v, "mas", &argv));
            }
            ("mas", argv, app)
        } else {
            return Err(format!(
                "`backend: stock` with neither `xip` nor `from` takes xcodes or mas, and neither is installed: leave `backend` out to get Xcode {v} through your browser"
            ));
        };
        match e.stock.run(by, &argv) {
            Exec::Done => {}
            Exec::Cancelled => return Err(format!("canceled: Xcode {v} was not installed")),
            // A `sudo` that needs no password here may need one inside the tool.
            Exec::Failed { tail, .. } if apple_setup::sudo_needs_password(&tail) => return Ok(needs_terminal(v, by, &argv)),
            Exec::Failed { tail, .. } if by == "xcodes" && apple_setup::needs_sign_in(&tail) => {
                let next = "xcodes has no Apple session: run `xcodes signin` in your own terminal (simee never sees your account or password), then repeat this call";
                return Ok(
                    json!({"action": "install", "status": "needs_sign_in", "version": v.to_string(), "command": "xcodes signin", "next": next}),
                );
            }
            Exec::Failed { status, tail } => return Err(format!("Xcode {v} was not installed: {by}: {status}: {}", tail.trim())),
        }
        let plist = app.join("Contents/version.plist");
        let there = std::fs::read_to_string(&plist).ok().and_then(|t| xcode_version(&t));
        let Some((_, build)) = there.as_ref().filter(|(have, _)| *have == v) else {
            let have = there.map_or_else(|| "no Xcode".to_owned(), |(have, _)| format!("Xcode {have}"));
            return Err(format!("{by} reported success, but {} is {have}, not Xcode {v}", app.display()));
        };
        let mut installed = e.installed.clone();
        installed.push(Installed { dir: format!("{}/Contents/Developer", app.display()), version: Some(v) });
        // What is left to do, and the pin, as for any installed release.
        let mut out = with(e.apple, e.first_run, e.state, &installed, i)?;
        out["status"] = json!("installed");
        out["backend_used"] = json!("stock");
        out["installed_by"] = json!(by);
        if let Some(b) = build {
            out["build"] = json!(b);
        }
        Ok(out)
    }
}

#[cfg(all(test, unix))]
#[path = "xcode_get_tests.rs"]
mod tests;
