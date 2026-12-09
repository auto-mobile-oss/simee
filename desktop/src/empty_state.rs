//! The empty and failure states that offer an action (#2385, part of #2361): what the device list
//! says when it has nothing to list (no devices, a scan that failed, no Android SDK), and the
//! one button that does something about it, instead of a bare "No devices".
//!
//! [`classify`] is pure data: the scan's facts in, an [`Empty`] with its cause and its [`Fix`]
//! out, so every case is tested without a window. [`Fix::perform`] reaches the existing screens
//! (the New device sheet, the Tooling page); nothing here installs anything itself. The New
//! device sheet's own "no images or runtimes" states use [`Fix::OpenTooling`] too.

use rune::tok::{Theme, radius, type_};
use rune::{El, col, row, text};

use crate::sidebar::PaneId;

/// What the button does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fix {
    /// Open the New device sheet.
    NewDevice,
    /// Open the Tooling page: Xcodes and runtimes, the Android SDK's inventory and its setup.
    OpenTooling,
}

impl Fix {
    /// The button's label for `cause`.
    fn label(self, cause: Cause) -> &'static str {
        match (self, cause) {
            (Fix::NewDevice, _) => "New device",
            // The Tooling page lists Xcodes, the SDK and runtimes; it has no setup flow yet, so
            // the buttons say only what they do.
            (Fix::OpenTooling, _) => "Open Tooling",
        }
    }

    /// Does it: the sheet opens, or the Tooling page.
    pub fn perform(self, s: &mut crate::State) {
        match self {
            Fix::NewDevice => crate::new_device::open(s),
            Fix::OpenTooling => crate::sidebar::select(s, PaneId::Tooling, crate::panes::Cause::Key),
        }
    }
}

/// Why the list is empty.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cause {
    /// Nothing is wrong: the host has no devices yet.
    None,
    /// The simulator service can't be reached: Xcode is missing, not selected, or too old.
    Xcode,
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

/// Whether a scan's error is the simulator service or Xcode being unavailable.
fn about_xcode(error: &str) -> bool {
    let e = error.to_ascii_lowercase();
    ["xcode", "developer dir", "xcrun", "coresimulator", "simulator service"].iter().any(|k| e.contains(k))
}

/// What to show for a list with no devices: `error` is the last scan's, `sdk_missing` that no
/// Android SDK root resolved, `apple` that the host can run iOS simulators at all (an Xcode fix
/// means nothing elsewhere).
pub fn classify(error: Option<&str>, sdk_missing: bool, apple: bool) -> Empty {
    // Off a Mac every scan says iOS simulators need one: no failure, only a platform this host
    // doesn't have.
    let error = error.filter(|e| apple || !about_xcode(e));
    match error {
        Some(e) if apple && about_xcode(e) => {
            Empty { cause: Cause::Xcode, title: "iOS simulators are unavailable", detail: e.to_owned(), fix: Fix::OpenTooling }
        }
        Some(e) => Empty { cause: Cause::Scan, title: "Couldn't list devices", detail: e.to_owned(), fix: Fix::OpenTooling },
        None if sdk_missing => Empty {
            cause: Cause::NoSdk,
            title: "No Android SDK found",
            detail: "ANDROID_HOME and ANDROID_SDK_ROOT name no SDK, and there is none in the default place. Set one up in Tooling.".into(),
            fix: Fix::OpenTooling,
        },
        None => Empty { cause: Cause::None, title: "No devices", detail: "Create one to get started.".into(), fix: Fix::NewDevice },
    }
}

/// The classification for the window's last scan.
pub fn current(s: &crate::State) -> Empty {
    classify(s.scan.error.as_deref(), s.scan.sdk_missing, cfg!(target_os = "macos"))
}

/// The device list's empty state: the cause, then its button.
pub fn view(s: &crate::State, t: Theme) -> El {
    let e = current(s);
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
    col()
        .key("empty-state")
        .w_full()
        .gap(6.0)
        .padding(8.0)
        .child(text(e.title).key("devices-empty").font(type_::BODY).color(t.text_secondary))
        .child(text(e.detail).key("empty-state-detail").font(type_::LABEL).color(t.text_secondary).wrap())
        .child(button)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_cause_has_its_fix() {
        let none = classify(None, false, true);
        assert_eq!((none.cause, none.fix), (Cause::None, Fix::NewDevice));
        let xcode = classify(Some("no simulator service: Xcode isn't selected"), false, true);
        assert_eq!((xcode.cause, xcode.fix, Fix::OpenTooling.label(xcode.cause)), (Cause::Xcode, Fix::OpenTooling, "Open Tooling"));
        assert!(xcode.detail.contains("Xcode isn't selected"), "the scan's own words stay");
        let other = classify(Some("the state directory is unreadable"), false, true);
        assert_eq!((other.cause, Fix::OpenTooling.label(other.cause)), (Cause::Scan, "Open Tooling"));
        let sdk = classify(None, true, true);
        assert_eq!((sdk.cause, Fix::OpenTooling.label(sdk.cause)), (Cause::NoSdk, "Open Tooling"));
        // An error outranks a missing SDK, and off a Mac an Xcode error is no Xcode problem.
        assert_eq!(classify(Some("boom"), true, true).cause, Cause::Scan);
        assert_eq!(classify(Some("xcode-select: no developer directory"), false, false).cause, Cause::None);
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
            crate::scan::scan_for_test(ctx.as_ref().map_err(String::as_str), &android)
        };
        let found = scan_with(Some(dir.join("sdk")));
        assert!(found.error.is_some(), "the scan does carry iOS's reason");
        let e = classify(found.error.as_deref(), found.sdk_missing, false);
        assert_eq!((e.cause, e.fix, e.title), (Cause::None, Fix::NewDevice, "No devices"));
        let found = scan_with(None);
        assert_eq!(classify(found.error.as_deref(), found.sdk_missing, false).cause, Cause::NoSdk);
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

    #[test]
    fn no_devices_offers_new_device() {
        let mut rt = runtime(|_| {});
        assert!(rt.find("devices-empty").is_some());
        press(&mut rt, "empty-state-action");
        assert!(rt.state.new_device.form.is_some(), "the New device sheet opened");
    }

    #[test]
    fn a_missing_sdk_is_named_and_opens_tooling() {
        let mut rt = runtime(|s| s.scan.sdk_missing = true);
        assert!(rt.find("empty-state-detail").is_some());
        press(&mut rt, "empty-state-action");
        assert_eq!(rt.state.layouts.page, Some(PaneId::Tooling));
    }

    #[test]
    fn a_scan_error_offers_its_fix() {
        let mut rt = runtime(|s| s.scan.error = Some("the state directory is unreadable".into()));
        assert!(rt.find("empty-state-action").is_some());
        press(&mut rt, "empty-state-action");
        assert_eq!(rt.state.layouts.page, Some(PaneId::Tooling));
        assert!(rt.state.new_device.form.is_none());
    }
}
