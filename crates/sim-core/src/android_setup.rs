//! Android's guided setup plan (#3671, the Windows half of #3660), pure over the host's facts so
//! every host and every hypervisor state is tested anywhere. `sim-api`'s `tooling_setup_plan` and
//! `tooling_setup` with `platform: android` read the facts, show this plan and run it.
//!
//! The plan installs what the SDK lacks (platform-tools, the system image for this host's ABI,
//! simee's renderer where it renders) through `tooling_install`. On Windows it also brings up the
//! Windows Hypervisor Platform (`crate::whpx`):
//! - feature off: exactly one elevated step, the [`ELEVATED_SCRIPT`] behind one UAC prompt the
//!   user approves (`Start-Process -Verb RunAs -Wait`; simee never elevates silently), then the
//!   downloads, then a stop: `needs_restart`. simee never restarts the machine.
//! - restart pending: the downloads, then the same stop.
//! - firmware virtualization off: blocked, with the vendor-neutral fix; Windows can't change it.
//! - arm64 Windows: blocked until there is an arm64 Windows build of emu; nothing is provisioned
//!   that couldn't boot.
//!
//! After the restart the same `plan_token` resumes: the fresh plan is a part of the reviewed one
//! ([`reconcile`]), so what is left runs and what was done is `already_done`.

use std::fmt::Write as _;

use base64::Engine as _;
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::support::HostOs;
use crate::whpx::{self, State};

/// What the person asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    /// The system image's API level (`36`).
    pub api: String,
    /// Its tag (`google_apis`).
    pub tag: String,
}

impl Default for Request {
    fn default() -> Request {
        Request { api: DEFAULT_API.into(), tag: DEFAULT_TAG.into() }
    }
}

impl Request {
    /// The request as the token hashes it.
    pub fn canonical(&self) -> String {
        format!("api={};tag={}", self.api, self.tag)
    }
}

/// The image a setup installs when none is named: the newest stable API the emulators boot.
pub const DEFAULT_API: &str = "36";
pub const DEFAULT_TAG: &str = "google_apis";

/// An item `tooling_install` installs, and whether the SDK has it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    /// `system-image`, `platform-tools` or `simee-renderer`.
    pub id: &'static str,
    pub have: bool,
}

/// What the host has.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Facts {
    pub os: HostOs,
    /// `std::env::consts::ARCH`.
    pub arch: String,
    /// The image ABI this host runs (`x86_64`, `arm64-v8a`).
    pub abi: String,
    /// Windows: the platform's state; `None` elsewhere.
    pub whpx: Option<whpx::Report>,
    /// The items to have, in install order.
    pub items: Vec<Item>,
}

/// What a step does when it runs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Action {
    /// [`ELEVATED_SCRIPT`] in an elevated PowerShell, behind one UAC prompt.
    Elevated,
    /// `tooling_install` with these parameters.
    Install { params: serde_json::Value },
    /// A stop: the person restarts Windows, then runs setup again with the same token.
    Restart,
}

/// One step of the plan.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Step {
    pub id: &'static str,
    pub what: String,
    /// What runs, as the person reviews it (and the token hashes).
    pub command: String,
    /// Runs elevated (a UAC prompt).
    pub elevated: bool,
    pub action: Action,
}

/// The plan.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Plan {
    pub steps: Vec<Step>,
    /// Why nothing can run.
    pub blocked: Option<String>,
    pub notes: Vec<String>,
}

impl Plan {
    /// Each step's command, the lines the token hashes.
    pub fn lines(&self) -> Vec<String> {
        self.steps.iter().map(|s| s.command.clone()).collect()
    }

    /// How many UAC prompts running it shows.
    pub fn prompts(&self) -> usize {
        self.steps.iter().filter(|s| s.elevated).count()
    }
}

/// What runs elevated, whole: the feature on, no restart. Shown in the plan and hashed into the
/// token; it is passed to PowerShell as `-EncodedCommand`, never written to a file another process
/// could change before the prompt is approved.
pub const ELEVATED_SCRIPT: &str =
    "$ErrorActionPreference = 'Stop'\nEnable-WindowsOptionalFeature -Online -FeatureName HypervisorPlatform -All -NoRestart | Out-Null\n";

/// The arguments for `powershell.exe` (unelevated) that show one UAC prompt and run `script`
/// elevated, waiting for it: its exit code is the call's. A declined prompt fails with "canceled
/// by the user" ([`declined`]).
pub fn uac_args(script: &str) -> Vec<String> {
    let utf16: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let encoded = base64::engine::general_purpose::STANDARD.encode(utf16);
    let launch = format!(
        "$p = Start-Process -FilePath powershell.exe -ArgumentList '-NoProfile','-NonInteractive','-EncodedCommand','{encoded}' -Verb RunAs -Wait -PassThru -WindowStyle Hidden; exit $p.ExitCode"
    );
    ["-NoProfile", "-NonInteractive", "-Command", &launch].map(str::to_owned).to_vec()
}

/// Whether a failed elevated step's output says the person declined the UAC prompt.
pub fn declined(output: &str) -> bool {
    let o = output.to_ascii_lowercase();
    o.contains("canceled by the user") || o.contains("cancelled by the user")
}

/// The plan for `f` and `req`.
pub fn plan(f: &Facts, req: &Request) -> Plan {
    let mut p = Plan::default();
    if f.os == HostOs::Windows {
        if f.arch != "x86_64" {
            p.blocked = Some(format!(
                "this is {} Windows, and emu has no build for it yet (only x86_64 Windows is released): nothing is provisioned that couldn't boot here",
                f.arch
            ));
            return p;
        }
        match f.whpx.as_ref().map(|r| r.state) {
            Some(State::FirmwareOff) => {
                p.blocked = Some(f.whpx.as_ref().map_or_else(String::new, |r| r.reason.clone()));
                return p;
            }
            Some(State::FeatureOff) => p.steps.push(Step {
                id: "enable_hypervisor_platform",
                what: "turn on the Windows Hypervisor Platform (one UAC prompt; takes effect after a restart)".into(),
                command: ELEVATED_SCRIPT.trim_end().replace('\n', "; "),
                elevated: true,
                action: Action::Elevated,
            }),
            _ => {}
        }
        p.notes.push(
            "booting an Android guest on Windows isn't supported yet (#2250): setup installs the SDK packages, and the boot follows when emu-whpx boots Android"
                .into(),
        );
    }
    for item in f.items.iter().filter(|i| !i.have) {
        let mut params = serde_json::json!({"platform": "android", "items": [item.id]});
        let what = if item.id == "system-image" {
            params["api"] = req.api.clone().into();
            params["tag"] = req.tag.clone().into();
            params["abi"] = f.abi.clone().into();
            format!("download and install system-images;android-{};{};{}", req.api, req.tag, f.abi)
        } else {
            format!("download and install {}", item.id)
        };
        let command = format!("tooling_install {params}");
        p.steps.push(Step { id: item.id, what, command, elevated: false, action: Action::Install { params } });
    }
    if matches!(f.whpx.as_ref().map(|r| r.state), Some(State::FeatureOff | State::RestartPending)) {
        p.steps.push(Step {
            id: "restart",
            what: "restart Windows to start the hypervisor (simee never restarts it), then run the same setup again".into(),
            command: "restart Windows".into(),
            elevated: false,
            action: Action::Restart,
        });
    }
    p
}

/// The plan's token: a hash of the request and every command, so a changed plan needs a new one.
pub fn token(req: &Request, lines: &[String]) -> String {
    let mut h = Sha256::new();
    h.update(b"android-setup/1\n");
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

/// The fresh steps to run against the reviewed plan's lines, or the commands the reviewed plan
/// didn't list (nothing runs then).
pub fn reconcile<'a>(reviewed: &[String], fresh: &'a Plan) -> Result<Vec<&'a Step>, Vec<String>> {
    let new: Vec<String> = fresh.steps.iter().map(|s| s.command.clone()).filter(|c| !reviewed.contains(c)).collect();
    if new.is_empty() { Ok(fresh.steps.iter().collect()) } else { Err(new) }
}

/// The reviewed commands a fresh plan no longer has: done since the plan.
pub fn already_done(reviewed: &[String], fresh: &Plan) -> Vec<String> {
    let lines = fresh.lines();
    reviewed.iter().filter(|r| !lines.contains(r)).cloned().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(state: State) -> Option<whpx::Report> {
        Some(whpx::Report { state, reason: format!("{} because", state.as_str()) })
    }

    fn windows(state: State, have: bool) -> Facts {
        Facts {
            os: HostOs::Windows,
            arch: "x86_64".into(),
            abi: "x86_64".into(),
            whpx: report(state),
            items: vec![Item { id: "platform-tools", have }, Item { id: "system-image", have }],
        }
    }

    fn ids(p: &Plan) -> Vec<&'static str> {
        p.steps.iter().map(|s| s.id).collect()
    }

    #[test]
    fn feature_off_is_one_elevated_step_then_the_downloads_then_the_restart_stop() {
        let p = plan(&windows(State::FeatureOff, false), &Request::default());
        assert_eq!(ids(&p), ["enable_hypervisor_platform", "platform-tools", "system-image", "restart"]);
        assert_eq!(p.prompts(), 1, "one UAC prompt");
        assert!(p.steps[0].command.contains("Enable-WindowsOptionalFeature -Online -FeatureName HypervisorPlatform -All -NoRestart"));
        assert_eq!(p.steps[3].action, Action::Restart);
        let Action::Install { params } = &p.steps[2].action else { panic!("{:?}", p.steps[2]) };
        assert_eq!(
            params,
            &serde_json::json!({"platform": "android", "items": ["system-image"], "api": "36", "tag": "google_apis", "abi": "x86_64"})
        );
        assert!(p.blocked.is_none() && p.notes.iter().any(|n| n.contains("#2250")), "{p:?}");
    }

    #[test]
    fn restart_pending_downloads_and_stops_for_the_restart_without_a_prompt() {
        let p = plan(&windows(State::RestartPending, false), &Request::default());
        assert_eq!(ids(&p), ["platform-tools", "system-image", "restart"]);
        assert_eq!(p.prompts(), 0);
    }

    #[test]
    fn enabled_with_everything_installed_is_an_empty_plan() {
        assert_eq!(ids(&plan(&windows(State::Enabled, true), &Request::default())), Vec::<&str>::new());
        assert_eq!(ids(&plan(&windows(State::Enabled, false), &Request::default())), ["platform-tools", "system-image"]);
    }

    #[test]
    fn firmware_off_blocks_with_its_reason_and_downloads_nothing() {
        let p = plan(&windows(State::FirmwareOff, false), &Request::default());
        assert!(p.steps.is_empty());
        assert_eq!(p.blocked.as_deref(), Some("firmware_off because"));
    }

    #[test]
    fn arm64_windows_provisions_nothing_and_says_why() {
        let mut f = windows(State::Enabled, false);
        f.arch = "aarch64".into();
        let p = plan(&f, &Request::default());
        assert!(p.steps.is_empty());
        assert!(p.blocked.as_deref().is_some_and(|b| b.contains("aarch64") && b.contains("x86_64")), "{p:?}");
    }

    #[test]
    fn other_hosts_have_no_hypervisor_steps() {
        let f = Facts {
            os: HostOs::MacOs,
            arch: "aarch64".into(),
            abi: "arm64-v8a".into(),
            whpx: None,
            items: vec![Item { id: "system-image", have: false }, Item { id: "simee-renderer", have: false }],
        };
        let p = plan(&f, &Request { api: "35".into(), tag: "google_apis_playstore".into() });
        assert_eq!(ids(&p), ["system-image", "simee-renderer"]);
        assert!(p.steps[0].what.ends_with("android-35;google_apis_playstore;arm64-v8a"), "{}", p.steps[0].what);
        assert!(p.notes.is_empty());
    }

    /// The run stops at `needs_restart` after the downloads; after the restart the platform is
    /// enabled and the packages are there, so the fresh plan is empty and a part of the reviewed
    /// one: the same token resumes and runs nothing more, every reviewed step `already_done`.
    #[test]
    fn the_same_token_resumes_after_the_restart() {
        let req = Request::default();
        let reviewed = plan(&windows(State::FeatureOff, false), &req);
        let lines = reviewed.lines();
        let t = token(&req, &lines);
        assert_eq!(t.len(), 16);

        // The restart happened, the downloads finished before it.
        let after = plan(&windows(State::Enabled, true), &req);
        assert_eq!(reconcile(&lines, &after).expect("a part of the reviewed plan").len(), 0);
        assert_eq!(already_done(&lines, &after), lines);

        // The person restarted before the downloads finished: what is left runs.
        let mut f = windows(State::Enabled, false);
        f.items[0].have = true;
        let partial = plan(&f, &req);
        let left: Vec<_> = reconcile(&lines, &partial).expect("subset").iter().map(|s| s.id).collect();
        assert_eq!(left, ["system-image"]);

        // A plan that would run something the reviewed one didn't list needs a new token.
        let other = plan(&windows(State::Enabled, false), &Request { api: "35".into(), ..req.clone() });
        assert!(reconcile(&lines, &other).is_err());
        assert_ne!(token(&req, &other.lines()), t);
    }

    #[test]
    fn the_uac_launch_runs_the_script_encoded_and_waits_for_its_exit_code() {
        let args = uac_args(ELEVATED_SCRIPT);
        assert_eq!(&args[..3], ["-NoProfile", "-NonInteractive", "-Command"]);
        let launch = &args[3];
        assert!(launch.contains("-Verb RunAs -Wait -PassThru") && launch.ends_with("exit $p.ExitCode"), "{launch}");
        let b64 = launch.split("'-EncodedCommand','").nth(1).and_then(|r| r.split('\'').next()).expect("encoded");
        let bytes = base64::engine::general_purpose::STANDARD.decode(b64).expect("base64");
        let units: Vec<u16> = bytes.chunks(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        assert_eq!(String::from_utf16(&units).expect("utf16"), ELEVATED_SCRIPT);
        assert!(declined("Start-Process : This operation was canceled by the user."));
        assert!(!declined("Enable-WindowsOptionalFeature : The requested operation requires elevation."));
    }
}
