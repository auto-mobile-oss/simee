//! The empty and failure states that offer an action (#2385, part of #2361): what the device list
//! says when it has nothing to list (no devices, a scan that failed, no Android SDK), and the
//! one button that does something about it, instead of a bare "No devices".
//!
//! [`classify`] is pure data: the scan's facts in, an [`Empty`] with its cause and its [`Fix`]
//! out, so every case is tested without a window. [`Fix::perform`] reaches the existing screens
//! (the New device sheet, the Tooling and Health pages); nothing here installs anything itself.
//! A missing Xcode or Android SDK points at the Health page (#2382), which says what `doctor`
//! found and carries the fix; the New device sheet's own "no device types, images or runtimes" states use
//! [`Fix::OpenHealth`] too: for Android its `tooling_install` fix asks before it downloads an
//! image; Health has no iOS runtime fix, so there the sheet's status line names
//! `simee tooling setup --runtime iOS`. No button runs `tooling_setup` or `tooling_xcode` directly.
//! A missing SDK's button is a folder picker ([`SdkPick`]): the host's own dialog, then
//! `tooling_sdk {path}` saves the folder for every front end, and the scanner looks for the SDK
//! again, so the list fills without a restart. `ANDROID_HOME` and `ANDROID_SDK_ROOT` still win
//! over the saved folder, and the page says so ([`env_note`]).

use std::sync::{Arc, Mutex};

use rune::tok::{Theme, radius, type_};
use rune::{El, col, row, text};
use serde_json::json;

use crate::scan::{ScanCause, ScanError};
use crate::sidebar::PaneId;

/// What the button does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fix {
    /// Open the New device sheet.
    NewDevice,
    /// Open the Tooling page: Xcodes and runtimes, the Android SDK's inventory and its setup.
    OpenTooling,
    /// Open the Health page: what the host check found, with a fix for each problem.
    OpenHealth,
    /// Choose the Android SDK's folder with the host's dialog and save it ([`SdkPick`]).
    ChooseSdk,
}

impl Fix {
    /// The button's label for `cause`.
    fn label(self, cause: Cause) -> &'static str {
        match (self, cause) {
            (Fix::NewDevice, _) => "New device",
            // The Tooling page lists Xcodes, the SDK and runtimes; it has no setup flow yet, so
            // the buttons say only what they do.
            (Fix::OpenTooling, _) => "Open Tooling",
            (Fix::OpenHealth, Cause::Xcode) => "Check Xcode",
            (Fix::OpenHealth, _) => "Open Health",
            (Fix::ChooseSdk, _) => "Choose SDK folder…",
        }
    }

    /// Does it: the sheet opens, or the Tooling page.
    pub fn perform(self, s: &mut crate::State) {
        match self {
            Fix::NewDevice => crate::new_device::open(s),
            Fix::OpenTooling => crate::sidebar::select(s, PaneId::Tooling, crate::panes::Cause::Key),
            Fix::OpenHealth => crate::sidebar::select(s, PaneId::Health, crate::panes::Cause::Key),
            Fix::ChooseSdk => s.sdk_pick.start(),
        }
    }
}

/// Asks for a folder with the host's dialog: `Ok(None)` when it was cancelled.
pub type Choose = fn(&str) -> Result<Option<String>, String>;

/// The host's folder dialog ([`crate::host_terms::Host::pick_folder_command`]).
fn host_dialog(prompt: &str) -> Result<Option<String>, String> {
    let (program, args, env) = crate::host_terms::HOST.pick_folder_command(prompt);
    let out = std::process::Command::new(program)
        .args(args)
        .envs(env)
        .output()
        .map_err(|e| format!("can't open a folder dialog ({program}: {e}); run `simee tooling sdk <folder>` instead"))?;
    dialog_answer(out.status.success(), &String::from_utf8_lossy(&out.stdout), &String::from_utf8_lossy(&out.stderr))
}

/// What a finished dialog chose: a folder, nothing (cancelled), or why it failed. A cancel exits
/// non-zero with no output (zenity) or says so on stderr (osascript's "User canceled.").
fn dialog_answer(ok: bool, stdout: &str, stderr: &str) -> Result<Option<String>, String> {
    if let Some(folder) = crate::host_terms::parse_folder(stdout) {
        return Ok(Some(folder));
    }
    let why = stderr.trim();
    if ok || why.is_empty() || why.to_lowercase().contains("cancel") {
        return Ok(None);
    }
    Err(format!("the folder dialog failed: {why}"))
}

/// What a finished pick says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Picked {
    /// The folder was saved, so the SDK should be looked for again.
    pub saved: bool,
    pub message: String,
}

/// Asks for a folder with `choose`, then saves it with `tooling_sdk` through `call`.
pub fn pick_with(choose: Choose, call: crate::health::Call) -> Picked {
    let folder = match choose("Choose the Android SDK folder") {
        Ok(Some(f)) => f,
        Ok(None) => return Picked { saved: false, message: "No folder chosen.".into() },
        Err(e) => return Picked { saved: false, message: e },
    };
    match call(&mut sim_api::Session::default(), "tooling_sdk", &json!({"path": folder})) {
        Ok(v) => {
            let mut message = format!("Saved {folder} as the Android SDK location.");
            if let Some(note) = v["note"].as_str() {
                message.push(' ');
                message.push_str(note);
            }
            Picked { saved: true, message }
        }
        Err(e) => Picked { saved: false, message: format!("Couldn't save {folder}: {e}") },
    }
}

/// The note under a missing SDK when a variable is set: it wins over any saved folder.
pub fn env_note(var: impl Fn(&str) -> Option<String>) -> Option<String> {
    let set = ["ANDROID_HOME", "ANDROID_SDK_ROOT"].into_iter().find(|k| var(k).is_some_and(|v| !v.is_empty()))?;
    Some(format!("{set} is set in this window's environment and wins over a saved folder; unset it, or choose a folder it names."))
}

/// The SDK folder picker's state: the dialog runs on a thread, its answer waits for [`drain`].
pub struct SdkPick {
    choose: Choose,
    call: crate::health::Call,
    waker: Option<rune::Waker>,
    done: Arc<Mutex<Option<Picked>>>,
    busy: bool,
    /// What the last pick said, shown under the empty state's cause.
    pub message: Option<String>,
    /// Which variable wins over a saved folder, read once.
    pub env_note: Option<String>,
}

impl Default for SdkPick {
    fn default() -> Self {
        SdkPick::with(host_dialog, sim_api::call_method)
    }
}

impl SdkPick {
    pub fn with(choose: Choose, call: crate::health::Call) -> SdkPick {
        SdkPick {
            choose,
            call,
            waker: None,
            done: Arc::default(),
            busy: false,
            message: None,
            env_note: env_note(|k| std::env::var(k).ok()),
        }
    }

    pub fn connect(&mut self, waker: rune::Waker) {
        self.waker = Some(waker);
    }

    /// Opens the dialog off the UI thread; a second press while one is open does nothing.
    pub fn start(&mut self) {
        if std::mem::replace(&mut self.busy, true) {
            return;
        }
        let (choose, call, done, waker) = (self.choose, self.call, self.done.clone(), self.waker.clone());
        let spawned = std::thread::Builder::new().name("simee-sdk-pick".into()).spawn({
            let done = done.clone();
            let waker = waker.clone();
            move || {
                let picked = pick_with(choose, call);
                if let Ok(mut d) = done.lock() {
                    *d = Some(picked);
                }
                if let Some(w) = waker {
                    w();
                }
            }
        });
        if let Err(e) = spawned {
            self.busy = false;
            self.message = Some(format!("Couldn't open the folder dialog: {e}"));
        }
    }

    /// The answer of a finished pick, once.
    fn take(&mut self) -> Option<Picked> {
        let picked = self.done.lock().ok()?.take()?;
        self.busy = false;
        self.message = Some(picked.message.clone());
        Some(picked)
    }
}

/// Applies a finished pick: its message shows, and a saved folder rescans so the list fills
/// without a restart. Returns whether anything changed.
pub fn drain(s: &mut crate::State) -> bool {
    let Some(picked) = s.sdk_pick.take() else { return false };
    if picked.saved {
        // The window's own Android backend and booter were made without an SDK.
        crate::connect_android(s);
        s.rescan_sdk();
    }
    true
}

/// Why the list is empty.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cause {
    /// Nothing is wrong: the host has no devices yet.
    None,
    /// Nothing is wrong: nothing has made the device set the window is scoped to yet (#6071).
    NoSet,
    /// The simulator service can't be reached: Xcode is missing, not selected, or too old.
    Xcode,
    /// The simulator service hasn't answered yet; the scanner keeps asking (#5898).
    Waiting,
    /// The scan failed for another reason.
    Scan,
    /// No Android SDK resolves, so no AVD or image can be found.
    NoSdk,
}

/// What the empty list shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Empty {
    pub cause: Cause,
    pub title: &'static str,
    /// The cause in a sentence (the scan's own error when it has one).
    pub detail: String,
    pub fix: Fix,
}

const WAITING_TITLE: &str = "Waiting for Apple's simulator service";

/// The line over a list that has devices while the simulators are still to come.
pub fn waiting_line(s: &crate::State, t: Theme) -> Option<El> {
    let waiting = !s.devices.is_empty() && s.scan.error.as_ref().is_some_and(|e| e.cause == ScanCause::Waiting);
    waiting.then(|| text(format!("{WAITING_TITLE}…")).key("devices-waiting").font(type_::LABEL).color(t.text_secondary).padding(8.0).wrap())
}

/// What to show for a list with no devices: `error` is the last scan's, `sdk_missing` that no
/// Android SDK root resolved. The button follows the error's cause, never its text.
pub fn classify(error: Option<&ScanError>, sdk_missing: bool) -> Empty {
    // A host with no iOS simulators at all (not a Mac) isn't a failure, only a platform it lacks.
    let error = error.filter(|e| e.cause != ScanCause::NoIos);
    match error {
        Some(e) if matches!(e.cause, ScanCause::Xcode | ScanCause::Service) => {
            Empty { cause: Cause::Xcode, title: "iOS simulators are unavailable", detail: e.message.clone(), fix: Fix::OpenHealth }
        }
        Some(e) if e.cause == ScanCause::Waiting => {
            Empty { cause: Cause::Waiting, title: WAITING_TITLE, detail: e.message.clone(), fix: Fix::OpenHealth }
        }
        Some(e) if e.cause == ScanCause::NoSet => {
            Empty { cause: Cause::NoSet, title: "No simulators yet", detail: e.message.clone(), fix: Fix::NewDevice }
        }
        Some(e) => Empty { cause: Cause::Scan, title: "Couldn't list devices", detail: e.message.clone(), fix: Fix::OpenTooling },
        None if sdk_missing => Empty {
            cause: Cause::NoSdk,
            title: "No Android SDK found",
            detail: "ANDROID_HOME and ANDROID_SDK_ROOT name no SDK, no folder is saved and there is none in the default place. Choose the folder it is in; Health says what else to set up."
                .into(),
            fix: Fix::ChooseSdk,
        },
        None => Empty { cause: Cause::None, title: "No devices", detail: "Create one to get started.".into(), fix: Fix::NewDevice },
    }
}

/// The classification for the window's last scan.
pub fn current(s: &crate::State) -> Empty {
    classify(s.scan.error.as_ref(), s.scan.sdk_missing)
}

/// The device list's empty state: the cause, then its button.
pub fn view(s: &crate::State, t: Theme) -> El {
    let e = current(s);
    let notes = [s.sdk_pick.message.clone(), (e.cause == Cause::NoSdk).then(|| s.sdk_pick.env_note.clone()).flatten()];
    let button = row()
        .key("empty-state-action")
        .role("button")
        .label(e.fix.label(e.cause))
        .h(28.0)
        .px(12.0)
        .center_y()
        .radius(radius::SM)
        .fill(t.control_off)
        .hover(t.hover)
        .on_press(move |s: &mut crate::State| e.fix.perform(s))
        .child(text(e.fix.label(e.cause)).font(type_::LABEL).color(t.text));
    let mut notes_col = col().w_full().gap(2.0);
    for n in notes.into_iter().flatten() {
        notes_col = notes_col.child(text(n).key("empty-state-note").font(type_::LABEL).color(t.text_secondary).wrap());
    }
    col()
        .key("empty-state")
        .w_full()
        .gap(6.0)
        .padding(8.0)
        .child(text(e.title).key("devices-empty").font(type_::BODY).color(t.text_secondary))
        .child(text(e.detail).key("empty-state-detail").font(type_::LABEL).color(t.text_secondary).wrap())
        .child(notes_col)
        .child(button)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_cause_has_its_fix() {
        let none = classify(None, false);
        assert_eq!((none.cause, none.fix), (Cause::None, Fix::NewDevice));
        for cause in [ScanCause::Xcode, ScanCause::Service] {
            let xcode = classify(Some(&ScanError::new(cause, "the simulator service is down")), false);
            assert_eq!((xcode.cause, xcode.fix, Fix::OpenHealth.label(xcode.cause)), (Cause::Xcode, Fix::OpenHealth, "Check Xcode"));
            assert!(xcode.detail.contains("service is down"), "the scan's own words stay");
        }
        let other = classify(Some(&ScanError::other("the state directory is unreadable")), false);
        assert_eq!((other.cause, other.fix, Fix::OpenTooling.label(other.cause)), (Cause::Scan, Fix::OpenTooling, "Open Tooling"));
        let sdk = classify(None, true);
        assert_eq!((sdk.cause, sdk.fix, Fix::ChooseSdk.label(sdk.cause)), (Cause::NoSdk, Fix::ChooseSdk, "Choose SDK folder…"));
        let slow = classify(Some(&crate::service_link::waiting()), true);
        assert_eq!((slow.cause, slow.fix, slow.title), (Cause::Waiting, Fix::OpenHealth, "Waiting for Apple's simulator service"));
        assert!(slow.detail.contains("keeps trying"), "{}", slow.detail);
        // An error outranks a missing SDK, and a host with no iOS is no Xcode problem.
        assert_eq!(classify(Some(&ScanError::other("boom")), true).cause, Cause::Scan);
        assert_eq!(classify(Some(&ScanError::new(ScanCause::NoIos, "needs a Mac")), false).cause, Cause::None);
    }

    /// The words in an "other" error never pick the Xcode button.
    #[test]
    fn an_other_error_naming_xcode_gets_no_xcode_button() {
        let e = classify(Some(&ScanError::other("xcrun: Xcode developer dir, CoreSimulator, simulator service")), false);
        assert_eq!((e.cause, e.fix), (Cause::Scan, Fix::OpenTooling));
    }

    /// The scan result off a Mac, as the scanner makes it: iOS can't open a context, there's an
    /// Android SDK and no AVD (or no SDK at all). The empty list says "No devices" with New
    /// device, or the missing SDK, never an Xcode error.
    #[cfg(not(target_os = "macos"))]
    #[test]
    fn off_a_mac_the_real_scan_has_no_xcode_error() {
        let ctx = crate::device::open_context();
        let dir = std::env::temp_dir().join(format!("empty-state-{}", std::process::id()));
        let scan_with = |sdk: Option<std::path::PathBuf>| {
            let android = sim_android::Android::new(sim_android::Env { sdk_root: sdk, avd_home: dir.join("avds") });
            crate::scan::scan_for_test(ctx.as_ref(), &android)
        };
        let found = scan_with(Some(dir.join("sdk")));
        assert!(found.error.is_some(), "the scan does carry iOS's reason");
        let e = classify(found.error.as_ref(), found.sdk_missing);
        assert_eq!((e.cause, e.fix, e.title), (Cause::None, Fix::NewDevice, "No devices"));
        let found = scan_with(None);
        assert_eq!(classify(found.error.as_ref(), found.sdk_missing).cause, Cause::NoSdk);
    }

    fn runtime(setup: fn(&mut crate::State)) -> rune::Runtime<crate::State> {
        let mut s = crate::init();
        crate::empty(&mut s);
        setup(&mut s);
        let mut rt = rune::Runtime::new(s, crate::view::view, (1340.0, 900.0), rune::Env::new(true, 2.0));
        rt.frame(0.0);
        rt
    }

    fn press(rt: &mut rune::Runtime<crate::State>, key: &str) {
        let (x, y) = rt.find(key).unwrap_or_else(|| panic!("{key} is on screen"));
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 60.0);
    }

    /// A slow simulator service (#5898) on screen: said in the empty list and over the Android
    /// devices, gone once it answers, and no saved setting is dropped for a device not listed yet.
    #[test]
    fn a_slow_simulator_service_is_said_until_it_answers() {
        use crate::scan::Scan;
        let mut rt = runtime(|_| {});
        let show = |rt: &mut rune::Runtime<crate::State>, scan: Scan| {
            assert!(rt.state.apply_scan(scan), "the window redraws");
            rt.invalidate();
            rt.frame(1.0);
            rt.frame(2.0);
        };
        let slow = |devices| Scan { devices, error: Some(crate::service_link::waiting()), ios_unknown: true, ..Scan::default() };
        show(&mut rt, slow(vec![]));
        assert_eq!(current(&rt.state).cause, Cause::Waiting);
        assert!(rt.find("devices-empty").is_some() && rt.find("devices-waiting").is_none());
        let (phone, off) = (sim_core::form_factor::FormFactor::Phone, sim_core::device::DeviceState::Shutdown);
        let pixel = crate::android_info("Pixel_9", phone, "android-36;google_apis", off);
        show(&mut rt, slow(vec![pixel.clone()]));
        assert!(rt.find("devices-waiting").is_some() && rt.find("device-row:Pixel_9").is_some(), "Android meanwhile");
        assert!(rt.state.scan_error, "not a complete list");
        assert_eq!(rt.state.status.as_deref(), Some(crate::service_link::WAITING));
        show(&mut rt, Scan { devices: vec![pixel], ..Scan::default() });
        assert!(rt.find("devices-waiting").is_none());
        assert_eq!((rt.state.scan_error, rt.state.status.as_deref()), (false, None));
    }

    /// A window scoped to a device set nothing has made (a new namespace, #6071): an empty list that names
    /// the set and offers New device, no error, and looking at it makes no directory.
    #[test]
    fn a_device_set_not_made_yet_is_an_empty_list() {
        use crate::scan::Scan;
        let set = std::env::temp_dir().join(format!("simee-unmade-set-{}", std::process::id()));
        let path = set.to_str().expect("utf-8");
        let unmade = ScanError::unmade_set(Some(path)).expect("not made");
        assert_eq!(unmade.cause, ScanCause::NoSet);
        assert!(!set.exists(), "looking makes nothing");
        assert!(ScanError::unmade_set(None).is_none() && ScanError::unmade_set(std::env::temp_dir().to_str()).is_none());

        let mut rt = runtime(|_| {});
        rt.state.apply_scan(Scan { error: Some(unmade), ..Scan::default() });
        rt.invalidate();
        rt.frame(1.0);
        rt.frame(2.0);
        let e = current(&rt.state);
        assert_eq!((e.cause, e.title), (Cause::NoSet, "No simulators yet"));
        assert!(e.detail.contains(path), "{}", e.detail);
        assert_eq!((rt.state.scan_error, rt.state.status.as_deref()), (false, None), "not an error");
        press(&mut rt, "empty-state-action");
        assert!(rt.state.new_device.form.is_some(), "the New device sheet opened");
        assert!(!set.exists());
    }

    #[test]
    fn no_devices_offers_new_device() {
        let mut rt = runtime(|_| {});
        assert!(rt.find("devices-empty").is_some());
        press(&mut rt, "empty-state-action");
        assert!(rt.state.new_device.form.is_some(), "the New device sheet opened");
    }

    fn fake_call(_: &mut sim_api::Session, method: &str, p: &serde_json::Value) -> Result<serde_json::Value, String> {
        assert_eq!(method, "tooling_sdk");
        match p["path"].as_str() {
            Some("/no/such") => Err("/no/such isn't a directory".into()),
            Some("/with/var") => Ok(json!({"note": "ANDROID_HOME is set in this process and wins over the setting"})),
            _ => Ok(json!({})),
        }
    }

    fn wait_for_pick(rt: &mut rune::Runtime<crate::State>) -> bool {
        for _ in 0..200 {
            if drain(&mut rt.state) {
                rt.invalidate();
                rt.frame(1.0);
                rt.frame(2.0);
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        false
    }

    #[test]
    fn a_missing_sdk_is_named_and_offers_the_folder_picker() {
        let mut rt = runtime(|s| {
            s.scan.sdk_missing = true;
            s.sdk_pick = SdkPick::with(|_| Ok(Some("/opt/sdk".into())), fake_call);
        });
        assert!(rt.find("empty-state-detail").is_some());
        press(&mut rt, "empty-state-action");
        assert!(wait_for_pick(&mut rt), "the pick finished");
        assert_eq!(rt.state.sdk_pick.message.as_deref(), Some("Saved /opt/sdk as the Android SDK location."));
        assert!(rt.find("empty-state-note").is_some(), "the answer is on screen");
        assert_eq!(rt.state.layouts.page, None, "the picker is not a page");
    }

    #[test]
    fn a_cancelled_dialog_and_a_refused_folder_say_so() {
        assert_eq!(pick_with(|_| Ok(None), fake_call), Picked { saved: false, message: "No folder chosen.".into() });
        let refused = pick_with(|_| Ok(Some("/no/such".into())), fake_call);
        assert!(!refused.saved && refused.message.contains("isn't a directory"), "{refused:?}");
        let broken = pick_with(|_| Err("no dialog".into()), fake_call);
        assert_eq!(broken, Picked { saved: false, message: "no dialog".into() });
    }

    /// A variable set in the process wins over the saved folder, and the pick says so.
    #[test]
    fn a_variable_that_wins_is_said() {
        let picked = pick_with(|_| Ok(Some("/with/var".into())), fake_call);
        assert!(picked.saved && picked.message.contains("ANDROID_HOME is set"), "{picked:?}");
        let note = env_note(|k| (k == "ANDROID_SDK_ROOT").then(|| "/x".to_owned())).expect("a note");
        assert!(note.starts_with("ANDROID_SDK_ROOT is set"), "{note}");
        assert_eq!(env_note(|_| None), None);
        assert_eq!(env_note(|_| Some(String::new())), None);
    }

    /// A pick started from the state finishes through [`drain`], which shows its message.
    #[test]
    fn a_dialog_that_failed_says_why_and_a_cancel_is_no_choice() {
        assert_eq!(dialog_answer(true, "/sdk/\n", ""), Ok(Some("/sdk".into())));
        assert_eq!(dialog_answer(false, "", ""), Ok(None));
        assert_eq!(dialog_answer(false, "", "execution error: User canceled. (-128)"), Ok(None));
        assert!(dialog_answer(false, "", "zenity: cannot open display").unwrap_err().contains("cannot open display"));
    }

    #[test]
    fn drain_shows_a_finished_picks_message() {
        let mut s = crate::init();
        s.sdk_pick = SdkPick::with(|_| Ok(Some("/opt/sdk".into())), fake_call);
        s.sdk_pick.start();
        for _ in 0..200 {
            if drain(&mut s) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(s.sdk_pick.message.as_deref().is_some_and(|m| m.starts_with("Saved")));
    }

    /// #2382: an Xcode the simulator service can't use is the same page's fix (the scan only says
    /// so on a Mac, so the fix is performed directly).
    #[test]
    fn the_xcode_fix_opens_health() {
        let mut s = crate::init();
        Fix::OpenHealth.perform(&mut s);
        assert_eq!(s.layouts.page, Some(PaneId::Health));
    }

    #[test]
    fn a_scan_error_offers_its_fix() {
        let mut rt = runtime(|s| s.scan.error = Some(ScanError::other("the state directory is unreadable")));
        assert!(rt.find("empty-state-action").is_some());
        press(&mut rt, "empty-state-action");
        assert_eq!(rt.state.layouts.page, Some(PaneId::Tooling));
        assert!(rt.state.new_device.form.is_none());
    }
}
