//! What the desktop's device inspector offers a device, by its kind (#1350).
//!
//! The inspector's tabs, the Tools pane's sections and their tools say which devices they belong
//! to, the way `help` lists each API method's platforms. The platform is already decided by the
//! method table (`sim_api::platforms`); this module decides the rest, keyed by
//! (platform, form factor): a fold control only on a foldable, CarPlay only on an iPhone, the Siri
//! Remote only on an Apple TV, a camera never on a watch or a TV.
//!
//! What is decided here can never apply to the device's kind, so the inspector hides it. What
//! applies to the kind but not to this device's current state (an image's API level, a Play Store
//! image without root) stays listed and dimmed with its reason: changing the image fixes it.
//!
//! Each function answers `None` when the thing fits, else why it doesn't. A device whose form
//! factor isn't known gets everything its platform has: hiding a tool it might have would be
//! worse than offering one it doesn't.

use crate::form_factor::FormFactor;
use crate::form_factor::FormFactor::{Auto, Foldable, Phone, Tablet, Tv, Vision, Watch};
use crate::platform::Platform;

/// A device's kind, which decides what the inspector offers it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Kind {
    pub platform: Platform,
    pub form_factor: Option<FormFactor>,
}

impl Kind {
    pub fn new(platform: Platform, form_factor: Option<FormFactor>) -> Kind {
        Kind { platform, form_factor }
    }

    /// `None` when the device's form factor is one of `want` (or isn't known), else `why`.
    fn only(self, want: &[FormFactor], why: &'static str) -> Option<&'static str> {
        self.form_factor.filter(|ff| !want.contains(ff)).map(|_| why)
    }

    /// `None` unless the device's form factor is one of `not`, else `why`.
    fn never(self, not: &[FormFactor], why: &'static str) -> Option<&'static str> {
        self.form_factor.filter(|ff| not.contains(ff)).map(|_| why)
    }
}

const NO_CAMERA: &str = "Watches and TVs have no camera";
const NO_BIOMETRICS: &str = "Watches and TVs have no Face ID or Touch ID";
const NO_STATUS_BAR: &str = "TVs have no status bar";

/// Why `method` (an API method, or the method a tool's id starts with before `:`) isn't for a
/// device of this kind; `None` when it is.
pub fn method(kind: Kind, method: &str) -> Option<&'static str> {
    let method = method.split(':').next().unwrap_or(method);
    let ios = |why| (kind.platform != Platform::Ios).then_some(why);
    let android = |why| (kind.platform != Platform::Android).then_some(why);
    match method {
        "fold" => kind.only(&[Foldable], "For foldables: this device has no hinge"),
        "rotary" => kind.only(&[Watch], "For watches: this device has no crown or rotary input"),
        "watch_gesture" => ios("For Apple Watch").or(kind.only(&[Watch], "For Apple Watch: its hand gestures")),
        "remote_swipe" => ios("For Apple TV").or(kind.only(&[Tv], "For Apple TV: the Siri Remote's touch surface")),
        "vision" => ios("For Apple Vision Pro").or(kind.only(&[Vision], "For Apple Vision Pro")),
        "xr" => android("For Android XR").or(kind.only(&[Vision], "For Android XR devices")),
        "touchpad" => android("For Android XR").or(kind.only(&[Vision], "For Android XR display glasses (`hw.touchpad0`)")),
        "vehicle" => android("For Android Automotive").or(kind.only(&[Auto], "For Android Automotive devices (the vehicle HAL)")),
        "car_start" | "car_stop" | "car_prepare" => {
            android("For Android Auto").or(kind.only(&[Phone, Foldable], "Projects Android Auto from a phone"))
        }
        "carplay" => ios("CarPlay attaches to an iPhone").or(kind.only(&[Phone], "CarPlay attaches to an iPhone")),
        "external_display" => {
            ios("Connects to an iPhone or iPad").or(kind.only(&[Phone, Foldable, Tablet], "Connects to an iPhone or iPad"))
        }
        "dynamic_island" => ios("For iPhones").or(kind.only(&[Phone], "For iPhones with a Dynamic Island")),
        "biometric" => kind.never(&[Watch, Tv], NO_BIOMETRICS),
        "status_bar" | "clear_status_bar" => kind.never(&[Tv], NO_STATUS_BAR),
        m if m.starts_with("camera_") => kind.never(&[Watch, Tv], NO_CAMERA),
        _ => None,
    }
}

/// Why the Tools pane's section `id` isn't for a device of this kind; `None` when it is. A section
/// that fits still shows only when one of its tools does.
pub fn section(kind: Kind, id: &str) -> Option<&'static str> {
    match id {
        "biometrics" => kind.never(&[Watch, Tv], NO_BIOMETRICS),
        "status-bar" => kind.never(&[Tv], NO_STATUS_BAR),
        "camera" => kind.never(&[Watch, Tv], NO_CAMERA),
        "car" => match kind.platform {
            // CarPlay on an iPhone; Android Auto from a phone, or the car itself.
            Platform::Ios => kind.only(&[Phone], "CarPlay attaches to an iPhone"),
            Platform::Android => kind.only(&[Phone, Foldable, Auto], "For phones that project Android Auto, and cars"),
        },
        _ => None,
    }
}

/// Why the inspector's pane `id` (the desktop's pane ids: `tools`, `camera`, …) isn't for a
/// device of this kind; `None` when it is.
pub fn pane(kind: Kind, id: &str) -> Option<&'static str> {
    match id {
        "camera" => kind.never(&[Watch, Tv], NO_CAMERA),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ios(ff: FormFactor) -> Kind {
        Kind::new(Platform::Ios, Some(ff))
    }

    fn android(ff: FormFactor) -> Kind {
        Kind::new(Platform::Android, Some(ff))
    }

    /// The methods that fit, out of `methods`, for `kind`.
    fn fitting(kind: Kind, methods: &[&'static str]) -> Vec<&'static str> {
        methods.iter().copied().filter(|m| method(kind, m).is_none()).collect()
    }

    const SPECIFIC: &[&str] = &[
        "fold",
        "rotary",
        "watch_gesture",
        "remote_swipe",
        "vision",
        "xr",
        "touchpad",
        "vehicle",
        "car_start",
        "carplay",
        "external_display",
        "dynamic_island",
        "biometric",
        "status_bar",
        "camera_link",
    ];

    #[test]
    fn each_kind_gets_its_own_controls() {
        assert_eq!(
            fitting(ios(Phone), SPECIFIC),
            ["carplay", "external_display", "dynamic_island", "biometric", "status_bar", "camera_link"]
        );
        assert_eq!(fitting(ios(Tablet), SPECIFIC), ["external_display", "biometric", "status_bar", "camera_link"]);
        assert_eq!(fitting(ios(Watch), SPECIFIC), ["rotary", "watch_gesture", "status_bar"]);
        assert_eq!(fitting(ios(Tv), SPECIFIC), ["remote_swipe"]);
        assert_eq!(fitting(ios(Vision), SPECIFIC), ["vision", "biometric", "status_bar", "camera_link"]);
        assert_eq!(fitting(android(Phone), SPECIFIC), ["car_start", "biometric", "status_bar", "camera_link"]);
        assert_eq!(fitting(android(Foldable), SPECIFIC), ["fold", "car_start", "biometric", "status_bar", "camera_link"]);
        assert_eq!(fitting(android(Watch), SPECIFIC), ["rotary", "status_bar"]);
        assert_eq!(fitting(android(Tv), SPECIFIC), Vec::<&str>::new());
        assert_eq!(fitting(android(Vision), SPECIFIC), ["xr", "touchpad", "biometric", "status_bar", "camera_link"]);
        assert_eq!(fitting(android(Auto), SPECIFIC), ["vehicle", "biometric", "status_bar", "camera_link"]);
    }

    #[test]
    fn a_tools_id_is_judged_by_its_method() {
        assert!(method(ios(Watch), "biometric:enroll").is_some());
        assert!(method(ios(Phone), "biometric:face-match").is_none());
        assert_eq!(method(ios(Tablet), "carplay"), Some("CarPlay attaches to an iPhone"));
        assert_eq!(method(ios(Tv), "tap"), None, "a method with no rule fits every kind");
    }

    #[test]
    fn an_unknown_form_factor_gets_everything_its_platform_has() {
        let other_platform = |kind: Kind| -> Vec<&str> { SPECIFIC.iter().copied().filter(|m| method(kind, m).is_some()).collect() };
        assert_eq!(other_platform(Kind::new(Platform::Ios, None)), ["xr", "touchpad", "vehicle", "car_start"]);
        assert_eq!(
            other_platform(Kind::new(Platform::Android, None)),
            ["watch_gesture", "remote_swipe", "vision", "carplay", "external_display", "dynamic_island"]
        );
        for platform in Platform::ALL {
            let kind = Kind::new(platform, None);
            assert_eq!(section(kind, "car"), None);
            assert_eq!(pane(kind, "camera"), None);
        }
    }

    #[test]
    fn sections_and_panes_follow_the_same_kinds() {
        assert!(section(ios(Watch), "biometrics").is_some() && section(ios(Phone), "biometrics").is_none());
        assert!(section(ios(Tv), "status-bar").is_some() && section(ios(Watch), "status-bar").is_none());
        assert!(section(ios(Tablet), "car").is_some() && section(ios(Phone), "car").is_none());
        assert!(section(android(Tv), "car").is_some() && section(android(Auto), "car").is_none());
        for ff in FormFactor::ALL {
            let hidden = matches!(ff, Watch | Tv);
            assert_eq!(pane(android(ff), "camera").is_some(), hidden, "{ff:?}");
            assert_eq!(section(ios(ff), "camera").is_some(), hidden, "{ff:?}");
            assert_eq!(pane(ios(ff), "tools"), None, "every device has its Tools pane");
        }
    }
}
