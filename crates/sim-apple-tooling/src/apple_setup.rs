//! Guided Apple setup (#1357): from what a Mac has (Homebrew, `xcodes`, `aria2c`, each Xcode with
//! its license and first-launch state and the runtimes its SDKs are paired with, the
//! `xcode-select` path), the plan that gets it to a usable Xcode and simulator runtimes, as the
//! exact commands that would run. Nothing is bundled: every step is the user's own tool (Homebrew's
//! official installer, `brew`, `xcodes`, Xcode's `xcodebuild`, `xcode-select`).
//!
//! One consent covers a plan: its token hashes the request and every step's command line, so a
//! plan that changed (another Xcode, a new step) needs a new consent, and nothing is installed or
//! accepted without one. A run may finish a plan another run (or the user, in a terminal) began:
//! [`reconcile`] runs what is left of the reviewed plan when the fresh plan is a part of it, and
//! refuses a step the reviewed plan didn't list.
//!
//! What the plan accepts for the user is listed by name in [`Plan::licenses`]: the Xcode and Apple
//! SDKs Agreement (`sudo xcodebuild -license accept`), which also covers the runtimes
//! `xcodebuild -downloadPlatform` fetches. Homebrew runs without its prompt (`HOMEBREW_NO_ASK=1`
//! when the user's environment sets `HOMEBREW_ASK`, `NONINTERACTIVE=1` for its installer). Never
//! accepted here: a third-party tap's trust (simee only installs homebrew/core formulae) and an
//! Apple ID sign-in, which `xcodes` asks for in the user's own terminal (`xcodes signin`).
//!
//! Pure: the caller probes the host (sim-api's `tooling/apple.rs`, macOS only) and runs the steps.

use std::fmt::Write;

use sha2::{Digest, Sha256};

use sim_core::platform::AppleOs;
use sim_core::shell::quote;
use sim_core::support::Version;

use crate::xcode_prepare::needs_root;

/// Homebrew's official installer, from the default branch (`HEAD`) of github.com/Homebrew/install:
/// what Homebrew's own instructions run. The plan downloads it to a file first (`curl -fsSL -o`, so
/// a failed download stops the run) and then runs that file.
pub const HOMEBREW_INSTALL_URL: &str = "https://raw.githubusercontent.com/Homebrew/install/HEAD/install.sh";

/// The agreement `xcodebuild -license accept` accepts.
pub const XCODE_LICENSE: &str = "Xcode and Apple SDKs Agreement";

/// Where `xcodes` puts an Xcode unless told otherwise; simee names it explicitly.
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
    /// The user's environment sets `HOMEBREW_ASK` (Homebrew then asks before installing).
    pub homebrew_ask: bool,
    /// Apple silicon: a Homebrew that isn't installed yet goes to `/opt/homebrew`, else
    /// `/usr/local`. An installed brew's own path decides instead (an Intel Homebrew under Rosetta
    /// on Apple silicon is in `/usr/local`).
    pub arm64: bool,
    /// Where the plan saves Homebrew's installer before running it: a file in simee's private state
    /// directory (the caller sets it; empty, and a plan that needs Homebrew is blocked).
    pub installer: String,
    /// Whether this user can use sudo (`xcode_prepare::can_sudo`); `None`: not known, so a step tries.
    pub can_sudo: Option<bool>,
}

impl Probe {
    /// Homebrew's `bin` directory: the installed brew's, else where its installer puts it.
    fn brew_bin(&self) -> String {
        match self.brew.path.as_deref().and_then(|p| p.rsplit_once('/')).map(|(dir, _)| dir) {
            Some(dir) if !dir.is_empty() => dir.to_owned(),
            _ => format!("{}/bin", if self.arm64 { "/opt/homebrew" } else { "/usr/local" }),
        }
    }

    /// Homebrew's prefix (the `bin` directory's parent).
    fn prefix(&self) -> String {
        let bin = self.brew_bin();
        bin.strip_suffix("/bin").map_or(bin.clone(), str::to_owned)
    }

    /// The helper's path, or where Homebrew would put it.
    fn bin(&self, tool: &Tool, name: &str) -> String {
        tool.path.clone().unwrap_or_else(|| format!("{}/{name}", self.brew_bin()))
    }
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
}

impl Request {
    /// What the token binds besides the steps.
    pub fn canonical(&self) -> String {
        let runtimes: Vec<&str> = self.runtimes.iter().map(|os| runtime_name(*os)).collect();
        format!("xcode={};runtimes={};select={}", self.xcode.map_or_else(|| "-".to_owned(), version_text), runtimes.join(","), self.select)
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

/// The app `xcodes install` makes in [`xcode_dir`]: `Xcode-26.4.0.app`.
pub fn xcodes_app(v: Version) -> String {
    format!("{}/Xcode-{}.{}.{}.app", xcode_dir().trim_end_matches('/'), v.major, v.minor, v.patch)
}

/// One command of the plan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step {
    /// `homebrew_download`, `homebrew`, `brew_install`, `xcode_install`, `license`, `first_launch`, `select`, `runtime_iOS`.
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
    /// When it fails, the user runs it in their own terminal (Homebrew's installer needs an
    /// administrator's password).
    pub terminal: bool,
    /// What it installs.
    pub installs: Vec<String>,
    /// The agreement it accepts.
    pub accepts: Option<String>,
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
        self.steps.iter().map(Step::command).collect()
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
                why: format!("Xcode {} isn't installed: xcodes installs it", version_text(v)),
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
                        "no Xcode is installed: name the release to install with `xcode` (`simee tooling check --platform ios` lists them once xcodes is installed)"
                            .into(),
                    );
                    return out;
                }
            }
        }
    };
    let state = probe.installed.iter().find(|x| x.app == target.app);
    let xcodebuild = format!("{}/Contents/Developer/usr/bin/xcodebuild", target.app);

    if !target.installed {
        let v = target.version.unwrap_or(Version::new(0, 0, 0));
        let mut formulae = Vec::new();
        if probe.xcodes.path.is_none() {
            formulae.push("xcodes");
        }
        if probe.aria2.path.is_none() {
            formulae.push("aria2");
        }
        if !formulae.is_empty() && probe.brew.path.is_none() {
            if probe.installer.is_empty() {
                out.blocked = Some("Homebrew is needed and there is no private place to save its installer".into());
                return out;
            }
            out.steps.push(Step {
                id: "homebrew_download".into(),
                what: format!(
                    "download Homebrew's official installer (the default branch of github.com/Homebrew/install) to {}; a failed download stops the run",
                    probe.installer
                ),
                argv: vec!["/usr/bin/curl".into(), "-fsSL".into(), "-o".into(), probe.installer.clone(), HOMEBREW_INSTALL_URL.into()],
                env: Vec::new(),
                sudo: false,
                terminal: false,
                installs: Vec::new(),
                accepts: None,
            });
            out.steps.push(Step {
                id: "homebrew".into(),
                what:
                    "install Homebrew with its official installer, the file just downloaded (it installs the Command Line Tools for Xcode too when they're missing)"
                        .into(),
                argv: vec!["/bin/bash".into(), probe.installer.clone()],
                env: vec![("NONINTERACTIVE".into(), "1".into())],
                sudo: false,
                terminal: true,
                installs: vec![format!("Homebrew (in {})", probe.prefix())],
                accepts: None,
            });
            out.licenses.push(License {
                name: XCODE_LICENSE.into(),
                covers: "the Command Line Tools for Xcode, which Homebrew's installer installs when they're missing".into(),
                license_id: None,
                step: "homebrew".into(),
            });
        }
        if !formulae.is_empty() {
            let mut argv = vec![probe.bin(&probe.brew, "brew"), "install".into()];
            argv.extend(formulae.iter().map(|f| (*f).to_owned()));
            let mut env = Vec::new();
            if probe.homebrew_ask {
                env.push(("HOMEBREW_NO_ASK".into(), "1".into()));
            }
            out.steps.push(Step {
                id: "brew_install".into(),
                what: format!("install {} from homebrew/core", formulae.join(" and ")),
                argv,
                env,
                sudo: false,
                terminal: false,
                installs: formulae
                    .iter()
                    .map(|f| match *f {
                        "xcodes" => "xcodes (homebrew/core, MIT): installs Xcode releases".to_owned(),
                        _ => "aria2 (homebrew/core, GPL-2.0-or-later): xcodes downloads with it when it is there".to_owned(),
                    })
                    .collect(),
                accepts: None,
            });
        }
        out.steps.push(Step {
            id: "xcode_install".into(),
            what: format!("download and install Xcode {} with xcodes (it uses aria2 when given one)", version_text(v)),
            argv: vec![
                probe.bin(&probe.xcodes, "xcodes"),
                "install".into(),
                version_text(v),
                "--directory".into(),
                xcode_dir(),
                "--aria2".into(),
                probe.bin(&probe.aria2, "aria2c"),
                "--experimental-unxip".into(),
                "--no-superuser".into(),
                "--no-color".into(),
            ],
            env: Vec::new(),
            sudo: false,
            terminal: false,
            installs: vec![format!("Xcode {} at {}", version_text(v), target.app)],
            accepts: None,
        });
        out.notes.push(
            "xcodes signs in to Apple with your Apple ID: if it has no session, the run stops and asks you to run `xcodes signin` in your own terminal (simee never reads, stores or types your Apple ID or password)"
                .into(),
        );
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
    let new: Vec<String> = fresh.steps.iter().map(Step::command).filter(|c| !reviewed.contains(c)).collect();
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
        "brew" => "Homebrew: installs xcodes and aria2 from homebrew/core",
        "xcodes" => "installs Xcode releases and lists Apple's (`tooling_check`)",
        "aria2c" => "aria2: xcodes downloads Xcode with it, over several connections, when it is there",
        _ => "",
    }
}

#[cfg(test)]
#[path = "apple_setup_tests.rs"]
mod tests;
