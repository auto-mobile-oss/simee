//! The host camera permission. On macOS, camera access is a TCC grant held by the *responsible
//! app* of the capturing process: the app that started the simee server (Terminal, iTerm, an IDE,
//! or the launchd job's own bundle), not the `simee` binary. A capture without the grant gets no
//! frames (or black ones), so a webcam source checks the status first and fails with the fix.
//!
//! Only the status is read here ([`HostAuthorizer`]); [`request_access`] is the one call that can
//! show the prompt, and nothing calls it implicitly. Linux has no camera permission system: access
//! is the device node's file mode (`/dev/video*`, usually the `video` group).

use serde::Serialize;

use crate::error::{Error, Result};

/// The camera permission of this process (its responsible app, on macOS).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Authorization {
    Authorized,
    Denied,
    /// Never asked: the prompt hasn't been shown to the responsible app.
    NotDetermined,
    /// Blocked by a configuration profile or Screen Time; the user can't grant it.
    Restricted,
    /// The host has no camera permission (Linux).
    NotRequired,
}

impl Authorization {
    /// Maps `AVAuthorizationStatus` (`+[AVCaptureDevice authorizationStatusForMediaType:]`).
    pub fn from_av_status(raw: isize) -> Option<Authorization> {
        match raw {
            0 => Some(Authorization::NotDetermined),
            1 => Some(Authorization::Restricted),
            2 => Some(Authorization::Denied),
            3 => Some(Authorization::Authorized),
            _ => None,
        }
    }

    /// Maps what Windows records for camera access (Settings > Privacy & security > Camera). Each
    /// of `consent` is a `Value` of a `CapabilityAccessManager\\ConsentStore\\webcam` key, read
    /// machine-wide and per user, for apps in general and for desktop apps (`NonPackaged`): `Allow`,
    /// `Deny`, or `None` when the key or value is missing (access is on until someone turns it
    /// off). `policy` is the `LetAppsAccessCamera` group policy: 2 forces access off for apps,
    /// which no setting overrides.
    pub fn from_windows_consent(consent: &[Option<&str>], policy: Option<u32>) -> Authorization {
        if policy == Some(2) {
            Authorization::Restricted
        } else if consent.iter().flatten().any(|v| v.eq_ignore_ascii_case("deny")) {
            Authorization::Denied
        } else {
            Authorization::Authorized
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Authorization::Authorized => "authorized",
            Authorization::Denied => "denied",
            Authorization::NotDetermined => "not-determined",
            Authorization::Restricted => "restricted",
            Authorization::NotRequired => "not-required",
        }
    }

    /// Whether a capture can start.
    pub fn allows_capture(self) -> bool {
        matches!(self, Authorization::Authorized | Authorization::NotRequired)
    }

    /// What to do about a status that blocks capture.
    pub fn fix(self) -> Option<&'static str> {
        match self {
            Authorization::Authorized | Authorization::NotRequired => None,
            Authorization::Denied => Some(
                "camera access was denied to the app that started the simee server (its responsible app: the terminal, \
                 IDE or launchd job). Turn it on in System Settings > Privacy & Security > Camera, or run \
                 `tccutil reset Camera <that app's bundle id>` to be asked again, then restart the simee server",
            ),
            Authorization::NotDetermined => Some(
                "macOS hasn't asked the app that started the simee server (the terminal, IDE or launchd job) for camera \
                 access yet. Ask once from a logged-in session (`sim_camera::tcc::request_access`), allow it in the \
                 prompt, then restart the simee server; a capture never starts unasked",
            ),
            Authorization::Restricted => Some(
                "camera access is restricted on this Mac by a configuration profile or Screen Time, and can't be granted \
                 from here; lift the restriction (System Settings > Screen Time > Content & Privacy, or the MDM's \
                 Privacy Preferences Policy Control payload), then restart the simee server",
            ),
        }
    }
}

/// The app macOS attributes this process's camera use to (its *responsible* process), and the
/// parts of its code signature that decide whether macOS can ask it at all.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Responsible {
    /// What System Settings lists it as: the bundle's name, or the binary's file name.
    pub name: String,
    /// The bundle id TCC keys a bundled app's grant by (`tccutil reset Camera <id>`).
    pub bundle_id: Option<String>,
    /// The app bundle, or the binary when it isn't in one.
    pub path: String,
    /// This process is its own responsible app (simee.app opened from Finder or `open`).
    pub is_self: bool,
    #[serde(skip)]
    pub signing: Signing,
}

impl Responsible {
    /// `Terminal (com.apple.Terminal)`, or the name alone.
    pub fn label(&self) -> String {
        match &self.bundle_id {
            Some(id) if *id != self.name => format!("{} ({id})", self.name),
            _ => self.name.clone(),
        }
    }
}

/// What `codesign -d` says about a responsible app.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Signing {
    /// Ad-hoc signed: its designated requirement is its cdhash, so a TCC grant fits one build.
    pub adhoc: bool,
    /// Runs with the hardened runtime: TCC asks it only with the matching entitlement.
    pub hardened: bool,
    /// Carries `com.apple.security.device.camera`.
    pub camera_entitlement: bool,
}

/// The entitlement a hardened app needs before TCC will show it the camera prompt.
pub const CAMERA_ENTITLEMENT: &str = "com.apple.security.device.camera";

/// Reads `codesign -d -v --entitlements - --xml <app>`: its stderr (the `flags=` line) and
/// stdout (the entitlements plist).
pub fn parse_codesign(stderr: &str, stdout: &str) -> Signing {
    let flags = stderr.lines().find_map(|l| l.split("flags=").nth(1)).unwrap_or("");
    let flags = flags.split_whitespace().next().unwrap_or("");
    let compact: String = stdout.split_whitespace().collect();
    Signing {
        adhoc: flags.contains("adhoc") || stderr.lines().any(|l| l.trim() == "Signature=adhoc"),
        hardened: flags.contains("runtime"),
        camera_entitlement: compact.contains(&format!("<key>{CAMERA_ENTITLEMENT}</key><true/>")),
    }
}

/// The app bundle a binary belongs to: its innermost `.app` ancestor, the unit TCC lists.
pub fn app_bundle(binary: &std::path::Path) -> Option<&std::path::Path> {
    binary.ancestors().skip(1).find(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("app")))
}

/// What the person can do about a status, beyond reading the fix.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Action {
    /// Nothing here can help: the fix says what to do elsewhere (or nothing is needed).
    #[default]
    None,
    /// Show the prompt ([`request_access`]): this process can.
    Ask,
    /// Open System Settings > Privacy & Security > Camera and turn the app on.
    OpenSettings,
    /// Forget the stale grant of this app's earlier build (`tccutil reset Camera <id>`), then ask.
    ResetAndAsk,
}

/// A status, why it blocks capture (if it does) and what to do about it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Advice {
    pub status: Authorization,
    pub fix: Option<String>,
    pub action: Action,
    /// The app the grant belongs to, when the host could tell.
    pub responsible: Option<Responsible>,
}

/// What `status` means for this process, given the app macOS attributes it to (`who`) and whether
/// this process's bundle declares a camera usage description (without one it can't ask).
pub fn advise(status: Authorization, who: Option<&Responsible>, declares_usage: bool) -> Advice {
    let advice = |fix: Option<String>, action| Advice { status, fix, action, responsible: who.cloned() };
    let blocked = matches!(status, Authorization::Denied | Authorization::NotDetermined);
    match who {
        None => advice(
            status.fix().map(str::to_owned),
            match status {
                Authorization::NotDetermined if declares_usage => Action::Ask,
                Authorization::Denied => Action::OpenSettings,
                _ => Action::None,
            },
        ),
        // TCC never prompts a hardened app without the entitlement: it answers no at once, and
        // nothing appears in System Settings (an agent, an IDE's helper, a CI runner's node).
        Some(w) if blocked && w.signing.hardened && !w.signing.camera_entitlement => advice(
            Some(format!(
                "macOS attributes this process's camera use to {}, which runs with the hardened runtime without the \
                 camera entitlement ({CAMERA_ENTITLEMENT}), so macOS never asks it and System Settings never lists it. \
                 Start simee from an app that can be asked: simee.app (`scripts/desktop-app.sh --open`) or Terminal",
                w.label()
            )),
            Action::None,
        ),
        // An ad-hoc signed app's grant is pinned to the cdhash of the build that was allowed: a
        // rebuilt simee.app reads as denied while System Settings still shows it turned on.
        Some(w) if status == Authorization::Denied && w.is_self && w.signing.adhoc => {
            let id = w.bundle_id.as_deref().unwrap_or(&w.name);
            advice(
                Some(format!(
                    "camera access is denied to this build of {}. It is ad-hoc signed, so macOS ties a camera grant to \
                     the exact build that was allowed: after a rebuild it reads as denied while System Settings still \
                     shows {} turned on. Reset it and ask again (`tccutil reset Camera {id}`), or turn it off and on \
                     in System Settings > Privacy & Security > Camera and reopen it",
                    w.label(),
                    w.name
                )),
                if declares_usage { Action::ResetAndAsk } else { Action::OpenSettings },
            )
        }
        Some(w) if status == Authorization::Denied => {
            let reset = w.bundle_id.as_deref().map(|id| format!(" (or `tccutil reset Camera {id}` to be asked again)")).unwrap_or_default();
            advice(
                Some(format!(
                    "camera access is turned off for {}, the app macOS attributes this process to. Turn {} on in System \
                     Settings > Privacy & Security > Camera{reset}, then restart it",
                    w.label(),
                    w.name
                )),
                Action::OpenSettings,
            )
        }
        Some(w) if status == Authorization::NotDetermined && declares_usage => {
            advice(Some(format!("macOS hasn't asked {} for camera access yet: allow it in the prompt", w.label())), Action::Ask)
        }
        Some(w) if status == Authorization::NotDetermined => advice(
            Some(format!(
                "macOS hasn't asked {} for camera access yet, and this process can't show the prompt (it isn't an app \
                 with {CAMERA_USAGE_KEY}). Open simee.app (`scripts/desktop-app.sh --open`) and allow it there, or \
                 start simee from an app that already has camera access",
                w.label()
            )),
            Action::None,
        ),
        Some(_) => advice(status.fix().map(str::to_owned), Action::None),
    }
}

/// Where the permission status comes from: the host, or a fake in tests.
pub trait Authorizer: Send + Sync {
    fn status(&self) -> Result<Authorization>;

    /// What a status means here; a fake knows no responsible app.
    fn advise(&self, status: Authorization) -> Advice {
        advise(status, None, false)
    }
}

/// The host's camera permission, read without ever showing a prompt.
#[derive(Clone, Copy, Debug, Default)]
pub struct HostAuthorizer;

impl Authorizer for HostAuthorizer {
    fn status(&self) -> Result<Authorization> {
        status()
    }

    fn advise(&self, status: Authorization) -> Advice {
        host_advice(status)
    }
}

/// The Windows Settings page that turns camera access on, for [`Action::OpenSettings`].
pub const WINDOWS_CAMERA_SETTINGS_URI: &str = "ms-settings:privacy-webcam";

/// What a status means on Windows: there is no prompt and no responsible app, only the Settings
/// page ([`WINDOWS_CAMERA_SETTINGS_URI`]).
pub fn advise_windows(status: Authorization) -> Advice {
    let (fix, action) = match status {
        Authorization::Denied => (
            Some(
                "Windows is blocking camera access. Open Settings > Privacy & security > Camera and turn on \"Camera access\" \
                 and \"Let desktop apps access your camera\" (ms-settings:privacy-webcam), then try again",
            ),
            Action::OpenSettings,
        ),
        Authorization::Restricted => (
            Some(
                "camera access is turned off for apps by a group policy (LetAppsAccessCamera) or the device's administrator, \
                 and can't be turned on from Settings; ask whoever manages this PC",
            ),
            Action::None,
        ),
        _ => (None, Action::None),
    };
    Advice { status, fix: fix.map(str::to_owned), action, responsible: None }
}

/// What `status` means for this process on this host: [`advise`] with the responsible app and
/// whether this process can ask.
pub fn host_advice(status: Authorization) -> Advice {
    #[cfg(windows)]
    {
        advise_windows(status)
    }
    #[cfg(target_os = "macos")]
    {
        let declares = crate::avf::bundle_declares(CAMERA_USAGE_KEY).unwrap_or(false);
        advise(status, responsible().as_ref(), declares)
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        advise(status, None, false)
    }
}

/// The app macOS attributes this process's camera use to, looked up once (it can't change while
/// the process runs). `None` where the host can't say (Linux, or a macOS without the call).
pub fn responsible() -> Option<Responsible> {
    #[cfg(target_os = "macos")]
    {
        static WHO: std::sync::OnceLock<Option<Responsible>> = std::sync::OnceLock::new();
        WHO.get_or_init(host_responsible).clone()
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

/// Whether the responsible app holds macOS's Screen & System Audio Recording permission, which
/// covers audio taps (#4103), read without a prompt; `None` where the host has none or can't say.
/// `false` says nothing about the narrower System Audio Recording Only, which no public call reads.
pub fn screen_capture_access() -> Option<bool> {
    #[cfg(target_os = "macos")]
    {
        crate::avf::screen_capture_access()
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

#[cfg(target_os = "macos")]
fn host_responsible() -> Option<Responsible> {
    let me = std::process::id() as i32;
    let pid = crate::avf::responsible_pid(me)?;
    let binary = crate::avf::pid_path(pid)?;
    let app = app_bundle(&binary).unwrap_or(&binary).to_path_buf();
    let (bundle_id, bundle_name) = if app != binary { crate::avf::bundle_info(&app) } else { (None, None) };
    let name =
        bundle_name.or_else(|| app.file_stem().map(|s| s.to_string_lossy().into_owned())).unwrap_or_else(|| binary.display().to_string());
    // `-d` only displays the signature (no verification): quick, and a missing or unsigned binary
    // just reads as unsigned.
    let signing = std::process::Command::new("/usr/bin/codesign")
        .args(["-d", "-v", "--entitlements", "-", "--xml"])
        .arg(&app)
        .output()
        .map(|o| parse_codesign(&String::from_utf8_lossy(&o.stderr), &String::from_utf8_lossy(&o.stdout)))
        .unwrap_or_default();
    Some(Responsible { name, bundle_id, path: app.display().to_string(), is_self: pid == me, signing })
}

/// The host's camera permission (`authorizationStatusForMediaType:` on macOS, the camera privacy
/// settings on Windows; never prompts).
pub fn status() -> Result<Authorization> {
    #[cfg(target_os = "macos")]
    {
        crate::avf::authorization_status()
    }
    #[cfg(windows)]
    {
        Ok(crate::mf::authorization_status())
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        Ok(Authorization::NotRequired)
    }
}

/// Shows the camera prompt when the status is `not-determined` and waits for the answer (macOS);
/// returns the status otherwise. The prompt is attributed to this process's responsible app.
pub fn request_access() -> Result<Authorization> {
    #[cfg(target_os = "macos")]
    {
        crate::avf::request_access()
    }
    // Windows has no prompt for a desktop app: the status is all there is to report.
    #[cfg(windows)]
    {
        status()
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        Ok(Authorization::NotRequired)
    }
}

/// The Info.plist key macOS requires before it shows the camera prompt.
pub const CAMERA_USAGE_KEY: &str = "NSCameraUsageDescription";

/// Set (to `1`) in the environment of a process [`respawn_disclaimed`] started: that process never
/// relaunches again, so a relaunch can't loop.
pub const DISCLAIMED_ENV: &str = "SIMEE_DISCLAIMED";

/// Set (to anything but empty or `0`) to keep a bundled app from relaunching itself disclaimed:
/// its camera use stays attributed to whoever started it.
pub const NO_DISCLAIM_ENV: &str = "SIMEE_NO_DISCLAIM";

/// Whether a process should relaunch itself as its own responsible app, and if not, why.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Disclaim {
    /// Relaunch through [`respawn_disclaimed`] and exit.
    Relaunch,
    /// Already started disclaimed ([`DISCLAIMED_ENV`]).
    AlreadyDisclaimed,
    /// [`NO_DISCLAIM_ENV`] asks not to.
    OptedOut,
    /// The executable isn't in an app bundle declaring [`CAMERA_USAGE_KEY`] (`cargo run`, the
    /// CLI): disclaimed, it would get no prompt at all and lose its parent's grant.
    NoUsageDescription,
    /// The process is already its own responsible app (opened from Finder or `open`).
    AlreadyResponsible,
    /// The host can't say who is responsible (no `responsibility_get_pid_responsible_for_pid`).
    Unknown,
}

/// What the process knows about itself when deciding whether to relaunch disclaimed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DisclaimFacts {
    /// [`DISCLAIMED_ENV`] is set: this process is the relaunched one.
    pub disclaimed: bool,
    /// [`NO_DISCLAIM_ENV`] is set.
    pub opted_out: bool,
    /// The executable is inside a `.app` bundle whose Info.plist has [`CAMERA_USAGE_KEY`].
    pub bundle_declares_usage: bool,
    /// Whether the responsible process is this one; `None` when the host can't tell.
    pub is_self: Option<bool>,
}

/// The pure decision: relaunch only a bundled app that can show the camera prompt, isn't its own
/// responsible app, and wasn't relaunched or told not to. Any responsible parent counts, not only
/// one macOS can't ask (a hardened app without the camera entitlement): the grant then belongs
/// to simee.app itself, the same app whoever started it, instead of widening a terminal's or an
/// IDE's camera access, and the check needs no `codesign` run before the window opens.
pub fn disclaim_decision(f: DisclaimFacts) -> Disclaim {
    if f.disclaimed {
        Disclaim::AlreadyDisclaimed
    } else if f.opted_out {
        Disclaim::OptedOut
    } else if !f.bundle_declares_usage {
        Disclaim::NoUsageDescription
    } else {
        match f.is_self {
            None => Disclaim::Unknown,
            Some(true) => Disclaim::AlreadyResponsible,
            Some(false) => Disclaim::Relaunch,
        }
    }
}

/// Whether an environment flag's value turns it on (set, not empty, not `0`).
pub fn env_flag(value: Option<&std::ffi::OsStr>) -> bool {
    value.is_some_and(|v| !v.is_empty() && v != "0")
}

/// [`disclaim_decision`] for this process: `exe` is its executable (`std::env::current_exe`). Reads
/// the environment first, then the bundle, and asks who is responsible last.
pub fn host_disclaim(exe: &std::path::Path) -> Disclaim {
    #[cfg_attr(not(target_os = "macos"), allow(unused_mut))]
    let mut facts = DisclaimFacts {
        disclaimed: env_flag(std::env::var_os(DISCLAIMED_ENV).as_deref()),
        opted_out: env_flag(std::env::var_os(NO_DISCLAIM_ENV).as_deref()),
        ..DisclaimFacts::default()
    };
    if facts.disclaimed || facts.opted_out {
        return disclaim_decision(facts);
    }
    #[cfg(target_os = "macos")]
    {
        facts.bundle_declares_usage = app_bundle(exe).is_some() && crate::avf::bundle_declares(CAMERA_USAGE_KEY).unwrap_or(false);
        if facts.bundle_declares_usage {
            let me = std::process::id() as i32;
            facts.is_self = crate::avf::responsible_pid(me).map(|pid| pid == me);
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = exe;
    disclaim_decision(facts)
}

/// Starts `exe` with `args` (not counting `argv[0]`) and this environment plus [`DISCLAIMED_ENV`]`=1`
/// as its own responsible process (macOS's private `responsibility_spawnattrs_setdisclaim`), and
/// returns its pid. `Error::Unavailable` where the host has no such call (older macOS, Linux).
pub fn respawn_disclaimed(exe: &std::path::Path, args: &[std::ffi::OsString]) -> Result<i32> {
    #[cfg(target_os = "macos")]
    {
        crate::avf::respawn_disclaimed(exe, args)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (exe, args);
        Err(Error::Unavailable("disclaiming responsibility is macOS only".into()))
    }
}

/// Refuses to ask for camera access when the process's bundle has no usage description: macOS
/// kills a process that asks without one (SIGABRT, namespace TCC), so the request never starts.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn require_usage_description(declared: bool) -> Result<()> {
    if declared {
        Ok(())
    } else {
        Err(Error::Unavailable(format!(
            "camera access needs a usage description ({CAMERA_USAGE_KEY} in the app's Info.plist): run the simee.app \
             bundle (scripts/desktop-app.sh)"
        )))
    }
}

/// Fails with [`Error::Permission`] unless capture is allowed.
pub fn require(auth: &dyn Authorizer) -> Result<()> {
    let status = auth.status()?;
    if status.allows_capture() {
        return Ok(());
    }
    let fix = auth.advise(status).fix.or_else(|| status.fix().map(str::to_owned)).unwrap_or_default();
    Err(Error::Permission { status, fix })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A fixed permission status.
    pub(crate) struct Fixed(pub Authorization);

    impl Authorizer for Fixed {
        fn status(&self) -> Result<Authorization> {
            Ok(self.0)
        }
    }

    #[test]
    fn windows_consent_maps_to_a_status() {
        let map = |c: &[Option<&str>], p| Authorization::from_windows_consent(c, p);
        assert_eq!(map(&[], None), Authorization::Authorized, "no keys: on by default");
        assert_eq!(map(&[Some("Allow"), Some("Allow"), None], None), Authorization::Authorized);
        assert_eq!(map(&[Some("Allow"), Some("Deny")], None), Authorization::Denied, "desktop apps off");
        assert_eq!(map(&[Some("deny")], Some(0)), Authorization::Denied);
        assert_eq!(map(&[Some("Allow")], Some(1)), Authorization::Authorized);
        assert_eq!(map(&[Some("Allow")], Some(2)), Authorization::Restricted, "policy wins");
        assert_eq!(map(&[Some("Deny")], Some(2)), Authorization::Restricted);
    }

    #[test]
    fn windows_advice_points_at_the_settings_page() {
        let denied = advise_windows(Authorization::Denied);
        assert_eq!(denied.action, Action::OpenSettings);
        assert!(denied.fix.as_deref().is_some_and(|f| f.contains(WINDOWS_CAMERA_SETTINGS_URI)));
        let restricted = advise_windows(Authorization::Restricted);
        assert_eq!((restricted.action, restricted.fix.is_some()), (Action::None, true));
        let ok = advise_windows(Authorization::Authorized);
        assert_eq!((ok.action, ok.fix), (Action::None, None));
    }

    #[test]
    fn av_statuses_map_to_their_names() {
        let mapped: Vec<_> = (0..4).map(|raw| Authorization::from_av_status(raw).map(Authorization::as_str)).collect();
        assert_eq!(mapped, [Some("not-determined"), Some("restricted"), Some("denied"), Some("authorized")]);
        assert_eq!(Authorization::from_av_status(4), None);
        assert_eq!(Authorization::from_av_status(-1), None);
    }

    #[test]
    fn blocking_statuses_fail_with_their_fix() {
        for status in [Authorization::Denied, Authorization::NotDetermined, Authorization::Restricted] {
            let err = require(&Fixed(status)).expect_err("must fail");
            let Error::Permission { status: got, fix } = &err else { panic!("{err:?}") };
            assert_eq!(*got, status);
            assert!(fix.contains("simee server"), "{fix}");
            assert!(err.to_string().starts_with(&format!("camera permission is {}:", status.as_str())), "{err}");
        }
        let denied = require(&Fixed(Authorization::Denied)).expect_err("must fail").to_string();
        assert!(denied.contains("Privacy & Security > Camera") && denied.contains("tccutil reset Camera"), "{denied}");
    }

    #[test]
    fn asking_without_a_usage_description_is_refused() {
        let err = require_usage_description(false).expect_err("must refuse");
        let text = err.to_string();
        assert!(text.contains("NSCameraUsageDescription") && text.contains("scripts/desktop-app.sh"), "{text}");
        assert_eq!(require_usage_description(true), Ok(()));
    }

    /// The bundle script's Info.plist template declares what the desktop can trigger a prompt for.
    #[test]
    fn app_bundle_template_has_the_usage_descriptions() {
        let plist = std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/macos/Info.plist.in"))
            .expect("assets/macos/Info.plist.in");
        for key in [CAMERA_USAGE_KEY, "NSMicrophoneUsageDescription"] {
            let at = plist.find(&format!("<key>{key}</key>")).unwrap_or_else(|| panic!("{key} missing"));
            let value = plist[at..].split("<string>").nth(1).and_then(|r| r.split("</string>").next()).unwrap_or("");
            assert!(value.trim().len() > 20, "{key} needs a plain sentence, got {value:?}");
        }
        assert!(plist.contains("@VERSION@"));
    }

    #[test]
    fn authorized_and_not_required_allow_capture() {
        assert_eq!(require(&Fixed(Authorization::Authorized)), Ok(()));
        assert_eq!(require(&Fixed(Authorization::NotRequired)), Ok(()));
        assert!(!Authorization::Denied.allows_capture());
    }

    #[test]
    fn statuses_serialize_kebab_case() {
        assert_eq!(serde_json::to_string(&Authorization::NotDetermined).ok().as_deref(), Some("\"not-determined\""));
    }

    fn who(name: &str, id: &str, is_self: bool, signing: Signing) -> Responsible {
        Responsible { name: name.into(), bundle_id: Some(id.into()), path: format!("/Applications/{name}.app"), is_self, signing }
    }

    const PLAIN: Signing = Signing { adhoc: false, hardened: false, camera_entitlement: false };
    const HARDENED: Signing = Signing { adhoc: false, hardened: true, camera_entitlement: false };
    const ADHOC: Signing = Signing { adhoc: true, hardened: false, camera_entitlement: false };

    /// Claude Code, an IDE helper or a CI runner's node: TCC never asks, so neither denied nor
    /// not-determined can be fixed from here, and the fix names the app and the entitlement.
    #[test]
    fn a_hardened_app_without_the_entitlement_is_named_and_never_asked() {
        let agent = who("claude", "com.anthropic.claude-code", false, HARDENED);
        for status in [Authorization::Denied, Authorization::NotDetermined] {
            let a = advise(status, Some(&agent), true);
            let fix = a.fix.expect("a fix");
            assert_eq!(a.action, Action::None, "{status:?}");
            assert!(fix.contains("claude (com.anthropic.claude-code)") && fix.contains(CAMERA_ENTITLEMENT), "{fix}");
            assert!(fix.contains("simee.app") && fix.contains("never lists it"), "{fix}");
        }
        let entitled = who("iTerm2", "com.googlecode.iterm2", false, Signing { camera_entitlement: true, ..HARDENED });
        assert_eq!(advise(Authorization::Denied, Some(&entitled), false).action, Action::OpenSettings);
        assert_eq!(
            advise(Authorization::Authorized, Some(&agent), false),
            Advice { status: Authorization::Authorized, fix: None, action: Action::None, responsible: Some(agent.clone()) }
        );
    }

    /// A rebuilt ad-hoc simee.app: denied though Settings shows it on. Reset and ask again.
    #[test]
    fn a_rebuilt_adhoc_app_is_told_to_reset_its_stale_grant() {
        let simee = who("simee", "dev.simee.desktop", true, ADHOC);
        let a = advise(Authorization::Denied, Some(&simee), true);
        assert_eq!(a.action, Action::ResetAndAsk);
        let fix = a.fix.expect("a fix");
        assert!(fix.contains("tccutil reset Camera dev.simee.desktop") && fix.contains("still shows simee turned on"), "{fix}");
        // Started by Terminal, the grant is Terminal's: that is the app to turn on.
        let terminal = who("Terminal", "com.apple.Terminal", false, PLAIN);
        let a = advise(Authorization::Denied, Some(&terminal), false);
        assert_eq!(a.action, Action::OpenSettings);
        let fix = a.fix.expect("a fix");
        assert!(fix.contains("turned off for Terminal (com.apple.Terminal)") && fix.contains("Turn Terminal on"), "{fix}");
        assert!(fix.contains("tccutil reset Camera com.apple.Terminal"), "{fix}");
    }

    #[test]
    fn not_determined_asks_only_where_the_prompt_can_show() {
        let simee = who("simee", "dev.simee.desktop", true, ADHOC);
        let a = advise(Authorization::NotDetermined, Some(&simee), true);
        assert_eq!(a.action, Action::Ask);
        assert!(a.fix.is_some_and(|f| f.contains("hasn't asked simee (dev.simee.desktop)")));
        let terminal = who("Terminal", "com.apple.Terminal", false, PLAIN);
        let a = advise(Authorization::NotDetermined, Some(&terminal), false);
        assert_eq!(a.action, Action::None);
        assert!(a.fix.is_some_and(|f| f.contains("can't show the prompt") && f.contains("scripts/desktop-app.sh --open")));
        // Unknown responsible app: the generic fixes, asking only with a usage description.
        assert_eq!(advise(Authorization::NotDetermined, None, true).action, Action::Ask);
        assert_eq!(advise(Authorization::NotDetermined, None, false).action, Action::None);
        assert_eq!(advise(Authorization::Denied, None, false).action, Action::OpenSettings);
        let restricted = advise(Authorization::Restricted, Some(&simee), true);
        assert_eq!((restricted.action, restricted.fix.as_deref()), (Action::None, Authorization::Restricted.fix()));
    }

    #[test]
    fn requiring_uses_the_authorizers_advice() {
        struct Agent;
        impl Authorizer for Agent {
            fn status(&self) -> Result<Authorization> {
                Ok(Authorization::NotDetermined)
            }
            fn advise(&self, status: Authorization) -> Advice {
                advise(status, Some(&who("claude", "com.anthropic.claude-code", false, HARDENED)), false)
            }
        }
        let err = require(&Agent).expect_err("blocked").to_string();
        assert!(err.starts_with("camera permission is not-determined: macOS attributes") && err.contains("claude"), "{err}");
    }

    #[test]
    fn codesign_output_is_read() {
        let claude = parse_codesign(
            "Executable=/x/claude\nIdentifier=com.anthropic.claude-code\nCodeDirectory v=20500 size=709605 flags=0x10000(runtime) hashes=1+7 location=embedded\n",
            "<?xml version=\"1.0\"?><plist><dict><key>com.apple.security.device.audio-input</key><true/></dict></plist>",
        );
        assert_eq!(claude, HARDENED);
        let iterm = parse_codesign(
            "CodeDirectory v=20500 size=1 flags=0x10000(runtime) hashes=1+7\n",
            "<dict>\n\t<key>com.apple.security.device.camera</key>\n\t<true/>\n</dict>",
        );
        assert!(iterm.hardened && iterm.camera_entitlement);
        let simee = parse_codesign("CodeDirectory v=20400 size=1 flags=0x2(adhoc) hashes=1+3\nSignature=adhoc\n", "");
        assert_eq!(simee, ADHOC);
        let terminal = parse_codesign("CodeDirectory v=20400 size=2571 flags=0x0(none) hashes=70+7\n", "");
        assert_eq!(terminal, PLAIN);
        let off = parse_codesign("<dict><key>com.apple.security.device.camera</key><false/></dict>", "");
        assert!(!off.camera_entitlement);
        assert_eq!(parse_codesign("/x: code object is not signed at all", ""), Signing::default());
    }

    #[test]
    fn a_binary_belongs_to_its_innermost_app() {
        use std::path::Path;
        let claude = Path::new("/Users/me/Library/Claude/claude.app/Contents/MacOS/claude");
        assert_eq!(app_bundle(claude), Some(Path::new("/Users/me/Library/Claude/claude.app")));
        let helper = Path::new("/Applications/Code.app/Contents/Frameworks/Code Helper.app/Contents/MacOS/Code Helper");
        assert_eq!(app_bundle(helper), Some(Path::new("/Applications/Code.app/Contents/Frameworks/Code Helper.app")));
        assert_eq!(app_bundle(Path::new("/usr/local/bin/node")), None);
        assert_eq!(app_bundle(Path::new("/x/simee.app")), None, "the bundle itself isn't a binary in one");
    }

    /// Only a bundled app that can show the prompt, started by another app, relaunches; the
    /// relaunched child (and anyone who opts out) never does.
    #[test]
    fn only_a_bundled_app_started_by_another_relaunches_disclaimed() {
        let started = DisclaimFacts { bundle_declares_usage: true, is_self: Some(false), ..DisclaimFacts::default() };
        assert_eq!(disclaim_decision(started), Disclaim::Relaunch);
        assert_eq!(disclaim_decision(DisclaimFacts { disclaimed: true, ..started }), Disclaim::AlreadyDisclaimed);
        assert_eq!(disclaim_decision(DisclaimFacts { opted_out: true, ..started }), Disclaim::OptedOut);
        assert_eq!(disclaim_decision(DisclaimFacts { bundle_declares_usage: false, ..started }), Disclaim::NoUsageDescription);
        assert_eq!(disclaim_decision(DisclaimFacts { is_self: Some(true), ..started }), Disclaim::AlreadyResponsible);
        assert_eq!(disclaim_decision(DisclaimFacts { is_self: None, ..started }), Disclaim::Unknown);
        // The guard wins over everything, so a child can't loop even if opted out is unset.
        let all = DisclaimFacts { disclaimed: true, opted_out: true, bundle_declares_usage: false, is_self: None };
        assert_eq!(disclaim_decision(all), Disclaim::AlreadyDisclaimed);
    }

    #[test]
    fn env_flags_are_on_unless_empty_or_zero() {
        use std::ffi::OsStr;
        assert!(env_flag(Some(OsStr::new("1"))) && env_flag(Some(OsStr::new("yes"))));
        assert!(!env_flag(None) && !env_flag(Some(OsStr::new(""))) && !env_flag(Some(OsStr::new("0"))));
    }

    /// The test binary isn't in an app bundle: it never relaunches (or, disclaimed, says so).
    #[test]
    fn a_bare_binary_never_relaunches() {
        let d = host_disclaim(std::path::Path::new("/usr/local/bin/simee-desktop"));
        assert_ne!(d, Disclaim::Relaunch, "{d:?}");
        if cfg!(not(target_os = "macos")) {
            assert!(respawn_disclaimed(std::path::Path::new("/bin/true"), &[]).is_err());
        }
    }

    #[test]
    fn advice_serializes_for_the_api() {
        let a = advise(Authorization::Denied, Some(&who("simee", "dev.simee.desktop", true, ADHOC)), true);
        let v = serde_json::to_value(&a).expect("serializes");
        assert_eq!(v["action"], "reset-and-ask");
        assert_eq!(v["responsible"]["bundle_id"], "dev.simee.desktop");
        assert!(v["responsible"].get("signing").is_none());
    }

    /// Reads the host status (never prompts) and prints it; passes whatever the answer.
    #[test]
    fn host_status_is_readable() {
        let status = status();
        println!("camera permission: {status:?}; responsible app: {:?}", responsible());
        if cfg!(windows) {
            // Read from the privacy settings: any answer but an error is right on a given PC.
            assert!(status.is_ok(), "{status:?}");
        } else if cfg!(not(target_os = "macos")) {
            assert_eq!(status, Ok(Authorization::NotRequired));
        }
    }
}
