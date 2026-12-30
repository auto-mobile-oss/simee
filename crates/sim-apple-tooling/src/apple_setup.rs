//! Guided Apple setup (#1357): from what a Mac has (each Xcode with its license and first-launch
//! state and the runtimes its SDKs are paired with, `xcodes`, the `xcode-select` path), the plan that
//! gets it to a usable Xcode and simulator runtimes, as the exact commands that would run.
//!
//! An Xcode that isn't installed comes through the user's browser (#3662): one step simee takes itself
//! ([`Step::get`]), which opens Apple's page, waits for the `.xip` and installs it as `simee tooling xcode
//! install` does. Only with `backend: stock`, and only where `xcodes` is installed already, does `xcodes`
//! install it. simee installs no Homebrew and nothing from it.
//!
//! One consent covers a plan: its token hashes the request and every step's line ([`Step::line`]: its
//! command, and for the browser the address that is opened), so a plan that changed (another Xcode, a new
//! step) needs a new consent, and nothing is installed or accepted without one. A run may finish a plan
//! another run (or the user, in a terminal) began: [`reconcile`] runs what is left of the reviewed plan
//! when the fresh plan is a part of it, and refuses a step the reviewed plan didn't list. A plan reviewed
//! before #3662 that lists Homebrew's steps is refused that way.
//!
//! What the plan accepts for the user is listed by name in [`Plan::licenses`]: the Xcode and Apple
//! SDKs Agreement (`sudo xcodebuild -license accept`), which also covers the runtimes
//! `xcodebuild -downloadPlatform` fetches. An Apple sign-in is never simee's: it happens on Apple's page,
//! or in `xcodes signin` in the user's own terminal.
//!
//! Pure: the caller probes the host (sim-api's `tooling/apple.rs`, macOS only) and runs the steps.

use std::fmt::Write;

use sha2::{Digest, Sha256};

use sim_core::backend::Requested;
use sim_core::platform::AppleOs;
use sim_core::shell::quote;
use sim_core::support::Version;

use crate::xcode_download::Download;
use crate::xcode_prepare::needs_root;

/// The agreement `xcodebuild -license accept` accepts.
pub const XCODE_LICENSE: &str = "Xcode and Apple SDKs Agreement";

/// Where an Xcode goes unless told otherwise.
pub const XCODE_DIR: &str = "/Applications";

/// Where simee installs an Xcode: `$SIMEE_XCODE_DIR` (#5612), else [`XCODE_DIR`].
pub fn xcode_dir() -> String {
    sim_core::dirs::xcode_dir().map_or_else(|| XCODE_DIR.to_owned(), |d| d.display().to_string())
}

/// The platforms `xcodebuild -downloadPlatform` takes, as `runtimes` names them.
pub const RUNTIMES: &[(&str, AppleOs)] =
    &[("iOS", AppleOs::Ios), ("watchOS", AppleOs::WatchOs), ("tvOS", AppleOs::TvOs), ("visionOS", AppleOs::VisionOs)];

/// A helper program, found or not.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Tool {
    pub path: Option<String>,
    pub version: Option<String>,
}

/// One installed Xcode as the setup sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct XcodeState {
    /// `/Applications/Xcode-27.2.0.app`.
    pub app: String,
    pub version: Option<Version>,
    pub build: Option<String>,
    /// `xcodebuild -license check` passed; `None`: it couldn't be asked.
    pub license_accepted: Option<bool>,
    /// `xcodebuild -checkFirstLaunchStatus` passed.
    pub first_launch_done: Option<bool>,
    /// `licenseID` of the app's `LicenseInfo.plist` (`EA2002`): the agreement's version.
    pub license_id: Option<String>,
    /// The platforms whose SDK is paired with an installed runtime, or why that couldn't be read.
    pub ready: Result<Vec<AppleOs>, String>,
    /// It is the Xcode simee uses.
    pub simee: bool,
    /// `xcode-select` names it.
    pub selected: bool,
}

impl XcodeState {
    /// The developer directory inside the app.
    pub fn developer_dir(&self) -> String {
        format!("{}/Contents/Developer", self.app)
    }

    /// Whether a privileged step is left; `None`: not known.
    pub fn needs_root(&self) -> Option<bool> {
        needs_root(self.license_accepted, self.first_launch_done)
    }
}

/// What the host has.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Probe {
    pub brew: Tool,
    pub xcodes: Tool,
    pub aria2: Tool,
    pub installed: Vec<XcodeState>,
    /// What `xcode-select -p` would print.
    pub xcode_select: Option<String>,
    /// The user's environment sets `HOMEBREW_ASK`. Only told: setup runs no Homebrew.
    pub homebrew_ask: bool,
    /// Apple silicon: which of a release's downloads fits.
    pub arm64: bool,
    /// Where Apple has the Xcode asked for, or why that isn't known; `None`: no download is needed.
    pub download: Option<Result<Download, String>>,
    /// Whether this user can use sudo (`xcode_prepare::can_sudo`); `None`: not known, so a step tries.
    pub can_sudo: Option<bool>,
}

/// What the user asks for.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Request {
    /// The Xcode release to set up (`26.4`); `None`: the Xcode simee uses, or the newest installed.
    pub xcode: Option<Version>,
    /// The simulator runtimes to have paired with it.
    pub runtimes: Vec<AppleOs>,
    /// Also point `xcode-select` at it.
    pub select: bool,
    /// How an Xcode that isn't installed gets here: the browser, or `Stock`: `xcodes`.
    pub backend: Requested,
    /// The SHA-256 its `.xip` must have.
    pub sha256: Option<String>,
    /// The one the working directory's project has for it, when the user named none. It is no option of the call:
    /// the token binds it through the step's command.
    pub project_sha256: Option<String>,
}

impl Request {
    fn digest(&self) -> Option<&String> {
        self.sha256.as_ref().or(self.project_sha256.as_ref())
    }

    /// What the token binds besides the steps. The last two only when given, so a token from before they were
    /// options still names its plan.
    pub fn canonical(&self) -> String {
        let runtimes: Vec<&str> = self.runtimes.iter().map(|os| runtime_name(*os)).collect();
        let xcode = self.xcode.map_or_else(|| "-".to_owned(), version_text);
        let mut out = format!("xcode={xcode};runtimes={};select={}", runtimes.join(","), self.select);
        if self.backend != Requested::Auto {
            let _ = write!(out, ";backend={}", backend_name(self.backend));
        }
        if let Some(sha) = &self.sha256 {
            let _ = write!(out, ";xip_sha256={sha}");
        }
        out
    }
}

/// `backend`'s value for `b`.
fn backend_name(b: Requested) -> &'static str {
    match b {
        Requested::Auto => "auto",
        Requested::Native => "native",
        Requested::Stock => "stock",
    }
}

/// `xcode`: a release number (`26.4`, `26.4.1`); betas aren't planned.
pub fn parse_xcode(text: &str) -> Result<Version, String> {
    let v =
        Version::parse(text).ok_or_else(|| format!("`xcode` is a release number such as 26.4, not '{text}' (betas aren't set up here)"))?;
    check_xcode_major(v, host_year())?;
    Ok(v)
}

/// Xcode's major version is the year since 1999 (Xcode 26 shipped in 2025, 27 in 2026), so a
/// major past this year's can't be a release: refused without a lookup, where `xcodes` would plan
/// the download, the license and a `sudo` for a version that doesn't exist.
fn check_xcode_major(v: Version, year: u64) -> Result<(), String> {
    let newest = year.saturating_sub(1999);
    if u64::from(v.major) > newest {
        return Err(format!("`xcode` {} isn't a release: the newest Xcode major in {year} is {newest}", version_text(v)));
    }
    Ok(())
}

/// The calendar year of the host's clock (365.2425 days a year; exact to the day is not needed).
fn host_year() -> u64 {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    1970 + secs / 31_556_952
}

/// `runtimes`: `iOS`, `watchOS`, `tvOS`, `visionOS` (any case).
pub fn parse_runtime(text: &str) -> Result<AppleOs, String> {
    RUNTIMES
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case(text.trim()))
        .map(|(_, os)| *os)
        .ok_or_else(|| format!("`runtimes` takes {}, not '{text}'", RUNTIMES.iter().map(|(n, _)| *n).collect::<Vec<_>>().join(", ")))
}

/// The name `xcodebuild -downloadPlatform` takes.
pub fn runtime_name(os: AppleOs) -> &'static str {
    RUNTIMES.iter().find(|(_, o)| *o == os).map_or("iOS", |(n, _)| n)
}

/// `26.4` for 26.4.0, `26.4.1` otherwise: how `xcodes` names a release.
fn version_text(v: Version) -> String {
    if v.patch == 0 { format!("{}.{}", v.major, v.minor) } else { format!("{}.{}.{}", v.major, v.minor, v.patch) }
}

/// The app an install makes in [`xcode_dir`], simee's or `xcodes`': `Xcode-26.4.0.app`.
pub fn xcodes_app(v: Version) -> String {
    format!("{}/Xcode-{}.{}.{}.app", xcode_dir().trim_end_matches('/'), v.major, v.minor, v.patch)
}

/// `xcodes`' install of `v` into `dir`, with aria2 when it is there: the stock path to an Xcode.
pub fn xcodes_argv(xcodes: &str, aria2: Option<&str>, v: Version, dir: &str) -> Vec<String> {
    let mut argv = vec![xcodes.to_owned(), "install".into(), version_text(v), "--directory".into(), dir.to_owned()];
    if let Some(a) = aria2 {
        argv.extend(["--aria2".into(), a.to_owned()]);
    }
    argv.extend(["--experimental-unxip", "--no-superuser", "--no-color"].map(str::to_owned));
    argv
}

/// An Xcode that comes through the browser, in this process.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Get {
    pub download: Download,
    /// The folder the app goes in.
    pub dir: String,
    pub backend: Requested,
    pub sha256: Option<String>,
}

/// One command of the plan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step {
    /// `xcode_install`, `license`, `first_launch`, `select`, `runtime_iOS`.
    pub id: String,
    /// What it does, in a sentence.
    pub what: String,
    /// The program and its arguments (without `sudo`).
    pub argv: Vec<String>,
    /// Variables set for it.
    pub env: Vec<(String, String)>,
    /// It runs as root: simee tries `sudo -n` (no prompt), and when sudo wants a password the user
    /// runs [`Step::command`] in their terminal. For a user who can't use sudo it isn't tried: an
    /// administrator runs `xcode_prepare`'s script.
    pub sudo: bool,
    /// When it fails, the user runs it in their own terminal.
    pub terminal: bool,
    /// What it installs.
    pub installs: Vec<String>,
    /// The agreement it accepts.
    pub accepts: Option<String>,
    /// simee does this itself, with no process: `argv` is the command that does the same.
    pub get: Option<Get>,
}

impl Step {
    /// The command as a person types it in a shell.
    pub fn command(&self) -> String {
        let mut parts: Vec<String> = self.env.iter().map(|(k, v)| format!("{k}={}", quote(v))).collect();
        if self.sudo {
            parts.push("sudo".into());
        }
        parts.extend(self.argv.iter().map(|a| quote(a)));
        parts.join(" ")
    }

    /// What the token and a saved plan have of it: the command, and the address a browser is sent to.
    pub fn line(&self) -> String {
        match &self.get {
            Some(g) => format!("{} # {}", self.command(), g.download.url()),
            None => self.command(),
        }
    }
}

/// A license the plan accepts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct License {
    pub name: String,
    /// What it covers.
    pub covers: String,
    /// Its version (`EA2002`), when the Xcode is installed already.
    pub license_id: Option<String>,
    /// The step that accepts it.
    pub step: String,
}

/// The Xcode the plan sets up.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub app: String,
    pub version: Option<Version>,
    pub installed: bool,
    /// Why this one.
    pub why: String,
}

/// The plan: what is there, what runs, what is accepted.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Plan {
    pub target: Option<Target>,
    pub steps: Vec<Step>,
    pub licenses: Vec<License>,
    /// What it can't do, so nothing runs.
    pub blocked: Option<String>,
    pub notes: Vec<String>,
}

impl Plan {
    /// The lines the token hashes, one a step.
    pub fn lines(&self) -> Vec<String> {
        self.steps.iter().map(Step::line).collect()
    }
}

/// The plan for `req` on a host that has `probe`.
pub fn plan(probe: &Probe, req: &Request) -> Plan {
    let mut out = Plan::default();
    let target = match req.xcode {
        Some(v) => match probe.installed.iter().find(|x| x.version == Some(v)) {
            Some(x) => {
                Target { app: x.app.clone(), version: x.version, installed: true, why: format!("Xcode {} is installed", version_text(v)) }
            }
            None => Target {
                app: xcodes_app(v),
                version: Some(v),
                installed: false,
                why: match req.backend {
                    Requested::Stock => format!("Xcode {} isn't installed: xcodes installs it", version_text(v)),
                    _ => format!("Xcode {} isn't installed: it comes from Apple through your browser", version_text(v)),
                },
            },
        },
        None => {
            let pick = probe
                .installed
                .iter()
                .find(|x| x.simee)
                .map(|x| (x, "the Xcode simee uses"))
                .or_else(|| probe.installed.iter().find(|x| x.selected).map(|x| (x, "the Xcode xcode-select names")))
                .or_else(|| probe.installed.iter().max_by_key(|x| x.version).map(|x| (x, "the newest Xcode installed")));
            match pick {
                Some((x, why)) => Target { app: x.app.clone(), version: x.version, installed: true, why: why.to_owned() },
                None => {
                    out.blocked = Some(
                        "no Xcode is installed: name the release to install with `xcode` (`simee tooling xcode list` shows them)".into(),
                    );
                    return out;
                }
            }
        }
    };
    let state = probe.installed.iter().find(|x| x.app == target.app);
    let xcodebuild = format!("{}/Contents/Developer/usr/bin/xcodebuild", target.app);

    if !target.installed {
        match install_step(probe, req, target.version.unwrap_or(Version::new(0, 0, 0)), &target.app) {
            Ok((step, note)) => {
                if step.get.is_some() && probe.xcodes.path.is_some() {
                    out.notes.push("xcodes is installed here too: plan with `backend: stock` (`--backend stock`) to install this Xcode with it instead of your browser".into());
                }
                out.steps.push(step);
                out.notes.push(note);
            }
            Err(why) => {
                out.blocked = Some(why);
                return out;
            }
        }
    }

    if !target.installed || state.and_then(|s| s.license_accepted) != Some(true) {
        out.steps.push(Step {
            id: "license".into(),
            what: format!("accept the {XCODE_LICENSE} for {}", target.app),
            argv: vec![xcodebuild.clone(), "-license".into(), "accept".into()],
            env: Vec::new(),
            sudo: true,
            terminal: true,
            installs: Vec::new(),
            accepts: Some(XCODE_LICENSE.into()),
            get: None,
        });
        out.licenses.push(License {
            name: XCODE_LICENSE.into(),
            covers: format!("{} and the simulator runtimes it downloads", target.app),
            license_id: state.and_then(|s| s.license_id.clone()),
            step: "license".into(),
        });
    }
    if !target.installed || state.and_then(|s| s.first_launch_done) != Some(true) {
        out.steps.push(Step {
            id: "first_launch".into(),
            what: "install Xcode's system components (what Xcode installs on its first launch)".into(),
            argv: vec![xcodebuild.clone(), "-runFirstLaunch".into()],
            env: Vec::new(),
            sudo: true,
            terminal: true,
            installs: vec!["Xcode's system components".into()],
            accepts: None,
            get: None,
        });
    }
    let developer = format!("{}/Contents/Developer", target.app);
    if req.select && probe.xcode_select.as_deref().map(|s| s.trim_end_matches('/')) != Some(developer.as_str()) {
        out.steps.push(Step {
            id: "select".into(),
            what: format!("point xcode-select at {}", target.app),
            argv: vec!["/usr/bin/xcode-select".into(), "-s".into(), developer.clone()],
            env: Vec::new(),
            sudo: true,
            terminal: true,
            installs: Vec::new(),
            accepts: None,
            get: None,
        });
    }
    for os in &req.runtimes {
        let ready = match state.map(|s| &s.ready) {
            Some(Ok(r)) => r.contains(os),
            Some(Err(e)) => {
                out.notes.push(format!(
                    "the runtime pairings of {} couldn't be read ({e}): the {} runtime is downloaded",
                    target.app,
                    runtime_name(*os)
                ));
                false
            }
            None => false,
        };
        if !ready {
            out.steps.push(Step {
                id: format!("runtime_{}", runtime_name(*os)),
                what: format!("download the {} simulator runtime paired with {}", runtime_name(*os), target.app),
                argv: vec![xcodebuild.clone(), "-downloadPlatform".into(), runtime_name(*os).into()],
                env: Vec::new(),
                sudo: false,
                terminal: false,
                installs: vec![format!("the {} simulator runtime", runtime_name(*os))],
                accepts: None,
                get: None,
            });
        }
    }
    if probe.can_sudo == Some(false) && out.steps.iter().any(|s| s.sudo) {
        out.notes.push(
            "this user can't use sudo (not root, not in the admin group), so a run stops at the first step that needs it with `needs_admin` and a script an administrator runs once; `simee tooling xcode prepare --print` prints it now. If a sudo rule lets this user run these steps, run with `try_sudo` (`--try-sudo`)"
                .into(),
        );
    }
    out.target = Some(target);
    out
}

/// The step that gets Xcode `v` to `app`, and what is said of it.
fn install_step(probe: &Probe, req: &Request, v: Version, app: &str) -> Result<(Step, String), String> {
    let (text, dir) = (version_text(v), xcode_dir());
    let mut step = Step {
        id: "xcode_install".into(),
        what: String::new(),
        argv: Vec::new(),
        env: Vec::new(),
        sudo: false,
        terminal: false,
        installs: vec![format!("Xcode {text} at {app}")],
        accepts: None,
        get: None,
    };
    if req.backend == Requested::Stock {
        if req.digest().is_some() {
            return Err("xcodes picks the file it downloads, so a digest (`xip_sha256`, or `xcode_xip_sha256` in the project's .simee/tooling.toml) doesn't go with `backend: stock`: leave `backend` out".into());
        }
        let Some(xcodes) = &probe.xcodes.path else {
            return Err(format!(
                "`backend: stock` installs Xcode {text} with xcodes, which isn't installed, and simee doesn't install it: leave `backend` out to get it through your browser"
            ));
        };
        step.what = format!("download and install Xcode {text} with xcodes (it uses aria2 when that is installed)");
        step.argv = xcodes_argv(xcodes, probe.aria2.path.as_deref(), v, &dir);
        let note = "xcodes signs in to Apple with your Apple Account: if it has no session, the run stops and asks you to run `xcodes signin` in your own terminal (simee never reads, stores or types your account or password)";
        return Ok((step, note.into()));
    }
    let download = match &probe.download {
        Some(Ok(d)) => d.clone(),
        Some(Err(e)) => return Err(e.clone()),
        None => return Err(format!("where Apple has Xcode {text} wasn't looked up")),
    };
    step.what = format!(
        "get Xcode {text} from Apple through your browser: simee opens {}, you sign in there, and it installs {} once that is in your Downloads folder (several gigabytes: the release list has no size, Xcode 27.2's is 2.0 GB){}",
        download.url(),
        download.file(),
        download.requires.as_ref().map_or(String::new(), |r| format!("; it needs macOS {r} or later")),
    );
    step.argv = ["simee", "tooling", "xcode", "install", &text, "--dir", &dir].map(str::to_owned).to_vec();
    if req.backend != Requested::Auto {
        step.argv.extend(["--backend".into(), backend_name(req.backend).into()]);
    }
    if let Some(sha) = req.digest() {
        step.argv.extend(["--xip-sha256".into(), sha.clone()]);
    }
    step.get = Some(Get { download, dir, backend: req.backend, sha256: req.digest().cloned() });
    let note = "you sign in to Apple on Apple's own page: simee never sees your account or password. It waits for the download; if that takes longer, the run stops with `needs_download`, and the same call with the same token goes on";
    Ok((step, note.into()))
}

/// Blocks a plan that would download an Xcode this user can't finish: its license and first launch need an
/// administrator, and whether this Mac has both for a release is only known once that release is here.
pub fn stop_without_admin(plan: &mut Plan, probe: &Probe) {
    let Some(t) = plan.target.as_ref().filter(|t| !t.installed) else { return };
    if plan.blocked.is_some() || probe.can_sudo != Some(false) {
        return;
    }
    let v = t.version.map(version_text).unwrap_or_default();
    plan.blocked = Some(format!(
        "nothing is downloaded: this user can't use sudo (not root, not in the admin group), and Xcode {v}'s license and first launch need an administrator. An administrator runs `simee tooling xcode install {v} --dir /Applications` on this Mac, then the script that `simee tooling xcode prepare --xcode {v} --print` prints; then repeat this. For the app alone, run `simee tooling xcode install {v} --dir ~/Applications`. If a sudo rule lets this user run those steps, add `try_sudo` (`--try-sudo`)"
    ));
}

/// The token of a plan: 16 hex digits of the SHA-256 of the request and every step's command.
pub fn token(req: &Request, lines: &[String]) -> String {
    let mut h = Sha256::new();
    h.update(b"apple-setup/1\n");
    h.update(req.canonical().as_bytes());
    for l in lines {
        h.update(b"\n");
        h.update(l.as_bytes());
    }
    let mut out = String::new();
    for b in &h.finalize()[..8] {
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// Whether `text` is shaped like a token.
pub fn is_token(text: &str) -> bool {
    let t = text.trim();
    t.len() == 16 && t.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b.to_ascii_lowercase()))
}

/// What a run does with a fresh plan against the reviewed one's lines: the fresh steps to run, or
/// the commands the reviewed plan didn't list (nothing runs then). Reviewed steps the fresh plan
/// no longer needs were done meanwhile.
pub fn reconcile<'a>(reviewed: &[String], fresh: &'a Plan) -> Result<Vec<&'a Step>, Vec<String>> {
    let new: Vec<String> = fresh.steps.iter().map(Step::line).filter(|c| !reviewed.contains(c)).collect();
    if new.is_empty() { Ok(fresh.steps.iter().collect()) } else { Err(new) }
}

/// The reviewed steps a fresh plan no longer has: done since the plan.
pub fn already_done(reviewed: &[String], fresh: &Plan) -> Vec<String> {
    let lines = fresh.lines();
    reviewed.iter().filter(|r| !lines.contains(r)).cloned().collect()
}

/// sudo refused to run without a password (`sudo -n`).
pub fn sudo_needs_password(output: &str) -> bool {
    let o = output.to_ascii_lowercase();
    o.contains("a password is required") || o.contains("a terminal is required")
}

/// xcodes stopped for an Apple ID sign-in (it had no session and its prompt read nothing).
pub fn needs_sign_in(output: &str) -> bool {
    let o = output.to_ascii_lowercase();
    ["apple id", "username or a password", "two-factor", "sign in", "signin", "authentication code"].iter().any(|k| o.contains(k))
}

/// `Homebrew 4.5.2` (the first line of `brew --version`): `4.5.2`.
pub fn parse_brew_version(text: &str) -> Option<String> {
    text.lines().next()?.strip_prefix("Homebrew ").map(|v| v.trim().to_owned()).filter(|v| !v.is_empty())
}

/// `aria2 version 1.37.0` (the first line of `aria2c --version`): `1.37.0`.
pub fn parse_aria2_version(text: &str) -> Option<String> {
    text.lines().next()?.strip_prefix("aria2 version ").map(|v| v.trim().to_owned()).filter(|v| !v.is_empty())
}

/// `xcodes version`: `2.2.1`.
pub fn parse_xcodes_version(text: &str) -> Option<String> {
    let v = text.lines().next()?.trim();
    (!v.is_empty() && v.bytes().all(|b| b.is_ascii_digit() || b == b'.')).then(|| v.to_owned())
}

/// `licenseID` of an Xcode's `Contents/Resources/LicenseInfo.plist`.
pub fn license_id(plist: &str) -> Option<String> {
    sim_core::plist::parse_dict(plist)?.into_iter().find_map(|(k, v)| match (k.as_str(), v) {
        ("licenseID", sim_core::plist::Scalar::String(s)) => Some(s),
        _ => None,
    })
}

/// What each helper is for, for the inventory.
pub fn helper_purpose(name: &str) -> &'static str {
    match name {
        "brew" => "Homebrew: one place xcodes and aria2 come from; setup doesn't need or install it",
        "xcodes" => "lists Apple's Xcode releases (`tooling_check`), and installs one with `backend: stock`; optional",
        "aria2c" => "aria2: xcodes downloads Xcode with it, over several connections, when it is there; optional",
        _ => "",
    }
}

#[cfg(test)]
#[path = "apple_setup_tests.rs"]
mod tests;
