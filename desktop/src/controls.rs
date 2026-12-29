//! Which controls a device gets, by platform and form factor: an iPhone or iPad its hardware
//! buttons, rotation and appearance (an iPhone on iOS 26 or earlier its CarPlay display too); an Apple Watch its crown (press and turn) and side button; an
//! Apple TV the Siri Remote; Android devices Back/Home/Recents and power, a foldable its hinge
//! postures, a watch its rotary input, a TV its D-pad, an XR headset head turns and recentering,
//! a Vision Pro Look around and head turns, a head unit only what it has.

use rune::Icon;
use sim_body::headnav::{BUTTON_TURN, Step};
use sim_core::device::DeviceInfo;
use sim_core::form_factor::{FormFactor, Posture};
use sim_core::hid::{Button, CROWN_ROW_TICKS, Direction};
use sim_core::platform::Platform;

use crate::{Action, icons, work};

/// One toolbar control.
pub struct Control {
    pub key: &'static str,
    pub icon: &'static Icon,
    pub label: &'static str,
    pub action: Action,
}

const fn control(key: &'static str, icon: &'static Icon, label: &'static str, action: Action) -> Control {
    Control { key, icon, label, action }
}

/// The status line for a control whose action failed, worded as a failed screenshot's is.
pub fn failure(what: &str, err: impl std::fmt::Display) -> String {
    format!("{what} failed: {err}")
}

/// What the window shows after a control ran: its failure (`<what> failed: <why>`), or, when it
/// worked, nothing new except that this control's older failure goes off the line. Another
/// control's line, or any other status, stays.
pub fn settle(status: &mut Option<String>, what: &str, result: Result<(), impl std::fmt::Display>) {
    match result {
        Err(e) => *status = Some(failure(what, e)),
        Ok(()) => {
            if status.as_deref().is_some_and(|line| line.starts_with(&format!("{what} failed: "))) {
                *status = None;
            }
        }
    }
}

/// [`settle`] for a control that runs as a device's own job, whose line names the device
/// (`<what> failed: <device>: <why>`): a success clears only that device's line for the control.
pub fn settle_for_device(status: &mut Option<String>, what: &str, device: &str, result: Result<(), impl std::fmt::Display>) {
    match result {
        Err(e) => *status = Some(failure(what, format!("{device}: {e}"))),
        Ok(()) => {
            if status.as_deref().is_some_and(|line| line.starts_with(&format!("{what} failed: {device}: "))) {
                *status = None;
            }
        }
    }
}

/// What a window has settled of the controls that work off its thread (#4634). Their outcomes
/// arrive when the device answers, so one can be late or for a device that is no longer shown:
///
/// - an outcome for another device than the one shown is dropped, so it never touches the line;
/// - each control keeps the newest ask ([`crate::work::next_seq`]) it has settled, and an outcome
///   for an older ask is dropped, so an old success can't clear a newer failure and an old
///   failure can't show over a newer success.
#[derive(Default)]
pub struct Settled {
    newest: std::collections::HashMap<&'static str, u64>,
}

impl Settled {
    /// Applies `done` to `status` when it is for `shown` and the newest of its control. Whether
    /// the line changed.
    pub fn apply(&mut self, status: &mut Option<String>, shown: Option<&str>, done: crate::work::Done) -> bool {
        let work::Done { what, device, seq, result } = done;
        if shown != Some(device.as_str()) {
            dlog!("{}", result.err().map_or_else(|| format!("{what} worked on {device}, no longer shown"), |e| failure(what, e)));
            return false;
        }
        if self.newest.get(what).is_some_and(|&newest| newest > seq) {
            return false;
        }
        self.newest.insert(what, seq);
        let before = status.clone();
        settle(status, what, result);
        *status != before
    }
}

/// What an iOS device does for a header control: each call returns what the device answered, so
/// the decision to show it is [`settle`]'s and builds on every host (the live device is macOS only).
pub trait Pad {
    fn button(&self, button: Button, direction: Direction) -> Result<(), String>;
    fn rotate(&mut self) -> Result<(), String>;
    fn toggle_appearance(&mut self) -> Result<(), String>;
    fn crown(&self, ticks: i32) -> Result<(), String>;
}

/// Presses or releases a hardware button, showing a failure under the button's own name.
/// A press is a Down and, about 60 ms later, an Up: only a Down that went clears the button's
/// older failure, so an Up that goes can't wipe the line a failed Down just showed. A failed Up
/// shows its own.
pub fn press(pad: &impl Pad, status: &mut Option<String>, button: Button, direction: Direction) {
    match (direction, pad.button(button, direction)) {
        (Direction::Up, Ok(())) => {}
        (_, result) => settle(status, button.as_str(), result),
    }
}

/// Releases `button` where no status line is at hand (a window closing, a device handed over):
/// a failure goes to the log.
pub fn release_quietly(pad: &impl Pad, button: Button) {
    if let Err(e) = pad.button(button, Direction::Up) {
        dlog!("{}", failure(button.as_str(), e));
    }
}

/// The Rotate control.
pub fn rotate(pad: &mut impl Pad, status: &mut Option<String>) {
    settle(status, ROTATE, pad.rotate());
}

/// The Appearance control.
pub fn toggle_appearance(pad: &mut impl Pad, status: &mut Option<String>) {
    settle(status, APPEARANCE, pad.toggle_appearance());
}

/// The Digital Crown's turn.
pub fn crown(pad: &impl Pad, status: &mut Option<String>, ticks: i32) {
    settle(status, CROWN, pad.crown(ticks));
}

/// An Android button as one key tap: the key `send` takes, or why the button has none.
pub fn android_key(status: &mut Option<String>, button: Button, send: impl FnOnce(&str) -> Result<(), String>) {
    match button.android_key() {
        Some(key) => settle(status, button.as_str(), send(key)),
        None => *status = Some(format!("the {} button doesn't exist on Android", button.as_str())),
    }
}

/// The names failures carry for the controls that aren't a [`Button`].
pub const ROTATE: &str = "rotate";
pub const APPEARANCE: &str = "appearance";
pub const CROWN: &str = "crown";
pub const FOLD: &str = "fold";
pub const XR: &str = "xr";
pub const SHUT_DOWN: &str = "shut down";

/// The controls for a running device, in toolbar order.
pub fn for_device(d: &DeviceInfo) -> Vec<Control> {
    let button = |key, icon, label, b| control(key, icon, label, Action::Button(b));
    let mut out = Vec::new();
    match d.platform {
        Platform::Ios => match d.form_factor.unwrap_or(FormFactor::Phone) {
            FormFactor::Watch => {
                out.push(button("home-button", &icons::HOME, "Crown press", Button::Home));
                out.push(button("side-button", &icons::LOCK, "Side button", Button::Side));
                out.push(control("crown-up", &icons::CROWN_UP, "Crown up", Action::Rotary(-CROWN_ROW_TICKS)));
                out.push(control("crown-down", &icons::CROWN_DOWN, "Crown down", Action::Rotary(CROWN_ROW_TICKS)));
            }
            FormFactor::Tv => {
                out.push(button("back-button", &icons::BACK, "Menu", Button::Menu));
                out.push(button("home-button", &icons::HOME, "TV", Button::Home));
                out.push(button("dpad-up", &icons::CHEVRON_UP, "Up", Button::DpadUp));
                out.push(button("dpad-down", &icons::CHEVRON_DOWN, "Down", Button::DpadDown));
                out.push(button("dpad-left", &icons::CHEVRON_LEFT, "Left", Button::DpadLeft));
                out.push(button("dpad-right", &icons::CHEVRON_RIGHT, "Right", Button::DpadRight));
                out.push(button("dpad-select", &icons::SELECT, "Select", Button::DpadCenter));
                out.push(control("appearance-button", &icons::MOON, "Appearance", Action::ToggleAppearance));
            }
            // Vision Pro: Look around (a drag and the keys move the head, `crate::vision_nav`),
            // head turns and recentering.
            FormFactor::Vision => {
                let turn = |yaw| Action::Head(Step { yaw, ..Step::default() });
                out.push(button("home-button", &icons::HOME, "Home", Button::Home));
                out.push(control("look-around", &icons::EYE, "Look around (drag, W A S D, arrows)", Action::ToggleLookAround));
                out.push(control("look-left", &icons::CHEVRON_LEFT, "Look left", turn(BUTTON_TURN)));
                out.push(control("recenter", &icons::SELECT, "Recenter", Action::Recenter));
                out.push(control("look-right", &icons::CHEVRON_RIGHT, "Look right", turn(-BUTTON_TURN)));
                out.push(control("appearance-button", &icons::MOON, "Appearance", Action::ToggleAppearance));
            }
            _ => {
                out.push(button("home-button", &icons::HOME, "Home", Button::Home));
                out.push(button("lock-button", &icons::LOCK, "Lock", Button::Lock));
                out.push(control("rotate-button", &icons::ROTATE, "Rotate", Action::Rotate));
                out.push(control("appearance-button", &icons::MOON, "Appearance", Action::ToggleAppearance));
                out.extend(apple_fold(d));
                out.extend(carplay(d));
            }
        },
        Platform::Android => {
            let form_factor = d.form_factor.unwrap_or(FormFactor::Phone);
            out.push(button("back-button", &icons::BACK, "Back", Button::Back));
            out.push(button("home-button", &icons::HOME, "Home", Button::Home));
            if matches!(form_factor, FormFactor::Phone | FormFactor::Tablet | FormFactor::Foldable) {
                out.push(button("recents-button", &icons::RECENTS, "Recents", Button::Recents));
            }
            if form_factor != FormFactor::Auto {
                out.push(button("lock-button", &icons::LOCK, "Power", Button::Lock));
            }
            match form_factor {
                FormFactor::Phone => out.push(control("rotate-button", &icons::ROTATE, "Rotate", Action::Rotate)),
                FormFactor::Tablet => {
                    out.push(control("rotate-button", &icons::ROTATE, "Rotate", Action::Rotate));
                    out.push(control("stylus-button", &icons::PEN, "Stylus", Action::ToggleStylus));
                }
                FormFactor::Foldable => {
                    out.push(control("rotate-button", &icons::ROTATE, "Rotate", Action::Rotate));
                    out.push(control("fold-closed", &icons::FOLD_CLOSED, "Fold", Action::Fold(Posture::Closed)));
                    out.push(control("fold-half", &icons::FOLD_HALF, "Half open", Action::Fold(Posture::HalfOpened)));
                    out.push(control("fold-opened", &icons::FOLD_OPEN, "Unfold", Action::Fold(Posture::Opened)));
                }
                FormFactor::Watch => {
                    out.push(control("crown-up", &icons::CROWN_UP, "Rotary up", Action::Rotary(-1)));
                    out.push(control("crown-down", &icons::CROWN_DOWN, "Rotary down", Action::Rotary(1)));
                }
                FormFactor::Tv => {
                    out.push(button("dpad-up", &icons::CHEVRON_UP, "D-pad up", Button::DpadUp));
                    out.push(button("dpad-down", &icons::CHEVRON_DOWN, "D-pad down", Button::DpadDown));
                    out.push(button("dpad-left", &icons::CHEVRON_LEFT, "D-pad left", Button::DpadLeft));
                    out.push(button("dpad-right", &icons::CHEVRON_RIGHT, "D-pad right", Button::DpadRight));
                    out.push(button("dpad-select", &icons::SELECT, "Select", Button::DpadCenter));
                }
                // Android XR: Navigate or Interact (a drag, W A S D and scroll move the head, `crate::
                // vision_nav`), turn the head 15°, recenter and set the speed.
                FormFactor::Vision => {
                    let turn = |yaw| Action::Head(Step { yaw, ..Step::default() });
                    out.push(control(
                        "xr-navigate",
                        &icons::EYE,
                        "Navigate or Interact (drag, W A S D, scroll, ? for help)",
                        Action::ToggleLookAround,
                    ));
                    out.push(control("xr-look-left", &icons::CHEVRON_LEFT, "Look left", turn(BUTTON_TURN)));
                    out.push(control("xr-recenter", &icons::SELECT, "Recenter", Action::Recenter));
                    out.push(control("xr-look-right", &icons::CHEVRON_RIGHT, "Look right", turn(-BUTTON_TURN)));
                    out.push(control("xr-speed", &icons::SLIDERS, "Head speed: slow, normal or fast", Action::CycleHeadSpeed));
                }
                FormFactor::Auto => {}
            }
            out.extend(android_auto(d));
        }
    }
    out.push(control("screenshot-button", &icons::CAMERA, "Screenshot", Action::Screenshot));
    out.push(control("shutdown-button", &icons::POWER, "Shut Down", Action::Shutdown));
    out
}

/// An Android phone's or foldable's Android Auto head unit, on and off (the API's `car_start` and
/// `car_stop`): the view shows the head unit in the phone's place while it is on. Gated as the
/// inspector gates `car_start`.
fn android_auto(d: &DeviceInfo) -> Option<Control> {
    let kind = sim_core::inspector::Kind::new(d.platform, d.form_factor);
    sim_core::inspector::method(kind, "car_start").is_none().then(|| control("car-button", &icons::CAR, "Android Auto", Action::ToggleCar))
}

/// An iPhone Duo's hinge: folded (the outer screen), the book posture and open flat (the inner
/// screen). The view follows the screen in use.
fn apple_fold(d: &DeviceInfo) -> Vec<Control> {
    if !sim_core::duo::folds(&d.device_type_id) {
        return Vec::new();
    }
    vec![
        control("fold-closed", &icons::FOLD_CLOSED, "Fold", Action::Fold(Posture::Closed)),
        control("fold-half", &icons::FOLD_HALF, "Half open", Action::Fold(Posture::HalfOpened)),
        control("fold-opened", &icons::FOLD_OPEN, "Unfold", Action::Fold(Posture::Opened)),
    ]
}

/// An iPhone's CarPlay display, on and off (the API's `carplay`): the view shows the car display
/// in the iPhone's place while it is on. iPhones on any iOS runtime, as `carplay` itself requires
/// (`sim_core::carplay::runtime_supports`; iOS 27 through a CarPlayApp shim).
fn carplay(d: &DeviceInfo) -> Option<Control> {
    let iphone = matches!(d.form_factor, Some(FormFactor::Phone | FormFactor::Foldable));
    (iphone && sim_core::carplay::runtime_supports(&d.runtime_id).is_ok())
        .then(|| control("carplay-button", &icons::CAR, "CarPlay", Action::ToggleCarPlay))
}

/// How a running device takes drags that start on its bezel (`crate::bezel`): an iPhone, iPad or
/// Apple Watch as touches from that edge (home, the app switcher, Notification and Control
/// Center); an Android phone, tablet, foldable or watch as touches that start on the edge (gesture
/// navigation's back and home, a watch's dismiss). TVs, Vision Pro, XR headsets and cars have no
/// edge gestures, so no bezel.
pub fn bezel(d: &DeviceInfo) -> Option<crate::bezel::Mode> {
    let form_factor = d.form_factor.unwrap_or(FormFactor::Phone);
    let edges = matches!(form_factor, FormFactor::Phone | FormFactor::Tablet | FormFactor::Watch | FormFactor::Foldable);
    match d.platform {
        Platform::Ios if edges => Some(crate::bezel::Mode::Ios),
        Platform::Android if edges => Some(crate::bezel::Mode::Android),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sim_core::device::DeviceState;
    use sim_core::form_factor::Kind;

    fn device(platform: Platform, form_factor: FormFactor) -> DeviceInfo {
        DeviceInfo {
            udid: "x".into(),
            name: "x".into(),
            state: DeviceState::Booted,
            runtime_id: String::new(),
            device_type_id: String::new(),
            available: true,
            platform,
            form_factor: None,
            sub_platform: None,
            runner: None,
            physical: false,
        }
        .with_kind(Kind::new(platform, form_factor).ok())
    }

    fn keys(platform: Platform, form_factor: FormFactor) -> Vec<&'static str> {
        for_device(&device(platform, form_factor)).iter().map(|c| c.key).collect()
    }

    #[test]
    fn each_form_factor_gets_its_own_controls() {
        let ios = ["home-button", "lock-button", "rotate-button", "appearance-button", "screenshot-button", "shutdown-button"];
        assert_eq!(keys(Platform::Ios, FormFactor::Phone), ios);
        assert_eq!(keys(Platform::Ios, FormFactor::Tablet), ios);
        let apple = |f| keys(Platform::Ios, f);
        assert_eq!(
            apple(FormFactor::Watch),
            ["home-button", "side-button", "crown-up", "crown-down", "screenshot-button", "shutdown-button"]
        );
        assert!(apple(FormFactor::Tv).contains(&"dpad-select") && !apple(FormFactor::Tv).contains(&"lock-button"));
        assert_eq!(
            apple(FormFactor::Vision),
            [
                "home-button",
                "look-around",
                "look-left",
                "recenter",
                "look-right",
                "appearance-button",
                "screenshot-button",
                "shutdown-button"
            ]
        );
        // Every Apple button control names a button that form factor has.
        for f in [FormFactor::Phone, FormFactor::Tablet, FormFactor::Watch, FormFactor::Tv, FormFactor::Vision] {
            for c in for_device(&device(Platform::Ios, f)) {
                if let Action::Button(b) = c.action {
                    assert!(b.apple_press(Some(f)).is_some() || (f == FormFactor::Tv && b.apple_remote_key().is_some()), "{f:?}: {b:?}");
                }
            }
        }
        let android = |f| keys(Platform::Android, f);
        assert_eq!(
            android(FormFactor::Phone),
            [
                "back-button",
                "home-button",
                "recents-button",
                "lock-button",
                "rotate-button",
                "car-button",
                "screenshot-button",
                "shutdown-button"
            ]
        );
        assert_eq!(
            android(FormFactor::Tablet),
            [
                "back-button",
                "home-button",
                "recents-button",
                "lock-button",
                "rotate-button",
                "stylus-button",
                "screenshot-button",
                "shutdown-button"
            ]
        );
        assert!(android(FormFactor::Foldable).ends_with(&[
            "fold-closed",
            "fold-half",
            "fold-opened",
            "car-button",
            "screenshot-button",
            "shutdown-button"
        ]));
        assert!(android(FormFactor::Watch).contains(&"crown-up") && !android(FormFactor::Watch).contains(&"recents-button"));
        assert!(android(FormFactor::Tv).contains(&"dpad-select") && !android(FormFactor::Tv).contains(&"rotate-button"));
        assert_eq!(android(FormFactor::Auto), ["back-button", "home-button", "screenshot-button", "shutdown-button"]);
        assert_eq!(
            android(FormFactor::Vision),
            [
                "back-button",
                "home-button",
                "lock-button",
                "xr-navigate",
                "xr-look-left",
                "xr-recenter",
                "xr-look-right",
                "xr-speed",
                "screenshot-button",
                "shutdown-button"
            ]
        );
        // Every Android button control names a button Android has.
        for f in FormFactor::ALL {
            for c in for_device(&device(Platform::Android, f)) {
                if let Action::Button(b) = c.action {
                    assert!(b.android_key().is_some(), "{f:?}: {b:?}");
                }
            }
        }
    }

    #[test]
    fn the_iphone_duo_gets_its_hinge() {
        let mut duo = device(Platform::Ios, FormFactor::Foldable);
        duo.device_type_id = "com.apple.CoreSimulator.SimDeviceType.iPhone-Duo".into();
        let keys: Vec<&str> = for_device(&duo).iter().map(|c| c.key).collect();
        assert!(keys.ends_with(&["fold-closed", "fold-half", "fold-opened", "screenshot-button", "shutdown-button"]), "{keys:?}");
        assert!(!self::keys(Platform::Ios, FormFactor::Phone).contains(&"fold-closed"), "other iPhones don't fold");
    }

    /// The CarPlay display attaches to an iPhone on any iOS runtime (iOS 27 through a CarPlayApp
    /// shim), so iPhones get the toggle; the rest of the iPhone's toolbar stays as it was.
    #[test]
    fn the_carplay_toggle_shows_only_on_iphones() {
        let on = |platform, form_factor, runtime: &str| {
            let mut d = device(platform, form_factor);
            d.runtime_id = runtime.into();
            for_device(&d).iter().map(|c| c.key).collect::<Vec<_>>()
        };
        let ios = |version: &str| format!("com.apple.CoreSimulator.SimRuntime.iOS-{version}");
        for version in ["27-2", "26-5", "26-0", "18-4"] {
            let keys = on(Platform::Ios, FormFactor::Phone, &ios(version));
            assert_eq!(
                keys,
                [
                    "home-button",
                    "lock-button",
                    "rotate-button",
                    "appearance-button",
                    "carplay-button",
                    "screenshot-button",
                    "shutdown-button"
                ],
                "{version}"
            );
        }
        let carplay = |p, f, r: &str| on(p, f, r).contains(&"carplay-button");
        assert!(carplay(Platform::Ios, FormFactor::Foldable, &ios("26-5")), "an iPhone Duo is an iPhone");
        assert!(!carplay(Platform::Ios, FormFactor::Tablet, &ios("26-5")), "CarPlay attaches to an iPhone");
        assert!(!carplay(Platform::Ios, FormFactor::Watch, "com.apple.CoreSimulator.SimRuntime.watchOS-26-0"));
        assert!(!carplay(Platform::Android, FormFactor::Phone, "system-images;android-36;google_apis;arm64-v8a"));
        assert!(!carplay(Platform::Android, FormFactor::Auto, "system-images;android-34;android-automotive;arm64-v8a"));
        let toggle = for_device(&{
            let mut d = device(Platform::Ios, FormFactor::Phone);
            d.runtime_id = ios("26-5");
            d
        })
        .into_iter()
        .find(|c| c.key == "carplay-button")
        .map(|c| c.action);
        assert_eq!(toggle, Some(Action::ToggleCarPlay));
    }

    /// Android Auto projects from an Android phone or foldable, as the inspector's `car_start`
    /// has it; the toggle sits after the hinge and before Screenshot, where CarPlay's does.
    #[test]
    fn the_android_auto_toggle_shows_only_on_android_phones_and_foldables() {
        let has = |p, f| keys(p, f).contains(&"car-button");
        assert!(has(Platform::Android, FormFactor::Phone));
        assert!(has(Platform::Android, FormFactor::Foldable));
        for f in [FormFactor::Tablet, FormFactor::Watch, FormFactor::Tv, FormFactor::Vision, FormFactor::Auto] {
            assert!(!has(Platform::Android, f), "{f:?}");
        }
        for f in [FormFactor::Phone, FormFactor::Foldable, FormFactor::Tablet] {
            assert!(!has(Platform::Ios, f), "iOS has CarPlay instead: {f:?}");
        }
        assert_eq!(
            keys(Platform::Android, FormFactor::Foldable),
            [
                "back-button",
                "home-button",
                "recents-button",
                "lock-button",
                "rotate-button",
                "fold-closed",
                "fold-half",
                "fold-opened",
                "car-button",
                "screenshot-button",
                "shutdown-button"
            ]
        );
        let toggle =
            for_device(&device(Platform::Android, FormFactor::Phone)).into_iter().find(|c| c.key == "car-button").map(|c| c.action);
        assert_eq!(toggle, Some(Action::ToggleCar));
    }

    #[test]
    fn devices_with_edge_gestures_get_a_bezel() {
        use crate::bezel::Mode;
        let bezel = |p, f| bezel(&device(p, f));
        for f in [FormFactor::Phone, FormFactor::Tablet, FormFactor::Watch] {
            assert_eq!(bezel(Platform::Ios, f), Some(Mode::Ios), "{f:?}");
        }
        for f in [FormFactor::Phone, FormFactor::Tablet, FormFactor::Foldable, FormFactor::Watch] {
            assert_eq!(bezel(Platform::Android, f), Some(Mode::Android), "{f:?}");
        }
        for (p, f) in [(Platform::Ios, FormFactor::Tv), (Platform::Ios, FormFactor::Vision), (Platform::Android, FormFactor::Tv)] {
            assert_eq!(bezel(p, f), None, "{p:?} {f:?}");
        }
        assert_eq!(bezel(Platform::Android, FormFactor::Auto), None);
        assert_eq!(bezel(Platform::Android, FormFactor::Vision), None);
    }

    /// #251: a fake device for the iOS header controls: what it was asked, and what it answers.
    #[derive(Default)]
    struct Fake {
        calls: std::cell::RefCell<Vec<String>>,
        fail: std::cell::Cell<bool>,
    }

    impl Fake {
        fn answer(&self, call: String) -> Result<(), String> {
            self.calls.borrow_mut().push(call);
            if self.fail.get() { Err("no HID service".into()) } else { Ok(()) }
        }
        fn calls(&self) -> Vec<String> {
            std::mem::take(&mut *self.calls.borrow_mut())
        }
    }

    impl Pad for Fake {
        fn button(&self, button: Button, direction: Direction) -> Result<(), String> {
            self.answer(format!("button {} {direction:?}", button.as_str()))
        }
        fn rotate(&mut self) -> Result<(), String> {
            self.answer("rotate".into())
        }
        fn toggle_appearance(&mut self) -> Result<(), String> {
            self.answer("appearance".into())
        }
        fn crown(&self, ticks: i32) -> Result<(), String> {
            self.answer(format!("crown {ticks}"))
        }
    }

    /// #251: each iOS control sends its call, shows `<control> failed: <why>` when it fails, shows
    /// nothing new when it works, and a success takes that control's older failure off the line
    /// but leaves another control's, or any other status, alone.
    #[test]
    fn each_ios_control_sends_its_call_and_shows_its_failure() {
        type Run = fn(&mut Fake, &mut Option<String>);
        let cases: [(&str, Run, &str); 5] = [
            ("home", |p, s| press(p, s, Button::Home, Direction::Down), "button home Down"),
            ("lock", |p, s| press(p, s, Button::Lock, Direction::Down), "button lock Down"),
            ("rotate", rotate, "rotate"),
            ("appearance", toggle_appearance, "appearance"),
            ("crown", |p, s| crown(p, s, 3), "crown 3"),
        ];
        for (name, run, call) in cases {
            let mut pad = Fake::default();
            let mut status = None;
            run(&mut pad, &mut status);
            assert_eq!((pad.calls(), &status), (vec![call.to_owned()], &None), "{name}: works, shows nothing");
            pad.fail.set(true);
            run(&mut pad, &mut status);
            let line = format!("{name} failed: no HID service");
            assert_eq!((pad.calls(), status.as_deref()), (vec![call.to_owned()], Some(line.as_str())), "{name}");
            pad.fail.set(false);
            run(&mut pad, &mut status);
            assert_eq!(status, None, "{name}: its older failure goes when it works");
            status = Some("other failed: x".into());
            run(&mut pad, &mut status);
            assert_eq!(status.as_deref(), Some("other failed: x"), "{name}: another line stays");
        }
        // A press is a Down then an Up: an Up that works leaves a failed Down's line alone, and the
        // next Down that works takes it off.
        let pad = Fake::default();
        let mut status = None;
        pad.fail.set(true);
        press(&pad, &mut status, Button::Home, Direction::Down);
        pad.fail.set(false);
        press(&pad, &mut status, Button::Home, Direction::Up);
        assert_eq!(status.as_deref(), Some("home failed: no HID service"), "the release keeps it");
        press(&pad, &mut status, Button::Home, Direction::Down);
        assert_eq!(status, None, "the next Down clears it");
        // A button's release names the button too.
        let pad = Fake::default();
        pad.fail.set(true);
        let mut status = None;
        press(&pad, &mut status, Button::Home, Direction::Up);
        assert_eq!((pad.calls(), status.as_deref()), (vec!["button home Up".to_owned()], Some("home failed: no HID service")));
    }

    /// #251: Android's buttons send their key and say which button failed.
    #[test]
    fn each_android_button_sends_its_key_and_shows_its_failure() {
        for (button, key) in [(Button::Home, "KEY_HOME"), (Button::Lock, "KEY_POWER"), (Button::Back, "KEY_BACK"), (Button::Recents, "580")]
        {
            let name = button.as_str();
            let mut status = Some(format!("{name} failed: older"));
            android_key(&mut status, button, |k| {
                assert_eq!(k, key);
                Ok(())
            });
            assert_eq!(status, None, "{name}: a key that went clears its older failure");
            android_key(&mut status, button, |_| Err("display socket closed".into()));
            assert_eq!(status, Some(format!("{name} failed: display socket closed")));
        }
        let mut status = None;
        android_key(&mut status, Button::Siri, |_| unreachable!("no key"));
        assert_eq!(status.as_deref(), Some("the siri button doesn't exist on Android"));
    }

    /// #251: a failed shutdown names the control, the device and the reason.
    #[test]
    fn a_failed_shutdown_names_the_control_and_the_device() {
        let mut line = None;
        settle_for_device(&mut line, "shut down", "iPhone 17", Err("device is busy"));
        assert_eq!(line.as_deref(), Some("shut down failed: iPhone 17: device is busy"));
    }

    fn done(what: &'static str, device: &str, seq: u64, result: Result<(), &str>) -> work::Done {
        work::Done { what, device: device.into(), seq, result: result.map_err(str::to_owned) }
    }

    /// #4634: a control's failure shows, and its later success clears it.
    #[test]
    fn a_later_success_clears_the_controls_own_failure() {
        let (mut seen, mut status) = (Settled::default(), None);
        assert!(seen.apply(&mut status, Some("A"), done(ROTATE, "A", 1, Err("no reply"))));
        assert_eq!(status.as_deref(), Some("rotate failed: no reply"));
        assert!(seen.apply(&mut status, Some("A"), done(ROTATE, "A", 2, Ok(()))));
        assert_eq!(status, None);
        assert!(!seen.apply(&mut status, Some("A"), done(ROTATE, "A", 3, Ok(()))), "nothing to clear, nothing changed");
    }

    /// #4634: a success clears only its own control's line; other failures and statuses stay.
    #[test]
    fn a_success_leaves_another_controls_failure_and_other_statuses() {
        let mut seen = Settled::default();
        let mut status = Some("fold failed: no hinge".to_owned());
        seen.apply(&mut status, Some("A"), done(ROTATE, "A", 1, Ok(())));
        assert_eq!(status.as_deref(), Some("fold failed: no hinge"));
        let mut status = Some("saved /tmp/shot.png".to_owned());
        seen.apply(&mut status, Some("A"), done(ROTATE, "A", 2, Ok(())));
        assert_eq!(status.as_deref(), Some("saved /tmp/shot.png"));
        let mut status = Some("rotate failed: x".to_owned());
        seen.apply(&mut status, Some("A"), done("rotate left", "A", 3, Ok(())));
        assert_eq!(status.as_deref(), Some("rotate failed: x"), "a name that only starts the same is another control");
    }

    /// #4634: an outcome for a device no longer shown touches nothing, failure or success.
    #[test]
    fn a_late_outcome_from_another_device_leaves_the_line_alone() {
        let mut seen = Settled::default();
        let mut status = Some("rotate failed: on B".to_owned());
        assert!(!seen.apply(&mut status, Some("B"), done(ROTATE, "A", 5, Ok(()))));
        assert_eq!(status.as_deref(), Some("rotate failed: on B"), "A's success doesn't clear B's failure");
        assert!(!seen.apply(&mut status, Some("B"), done(ROTATE, "A", 6, Err("late"))));
        assert_eq!(status.as_deref(), Some("rotate failed: on B"), "nor does A's failure replace it");
        assert!(!seen.apply(&mut status, None, done(ROTATE, "A", 7, Ok(()))), "no device shown");
        // A's dropped outcomes didn't count as settled: B's own older ask still lands.
        assert!(seen.apply(&mut status, Some("B"), done(ROTATE, "B", 4, Ok(()))));
        assert_eq!(status, None);
    }

    /// #4634: outcomes of one control that arrive out of order settle as the newest ask says.
    #[test]
    fn an_older_outcome_never_overrides_a_newer_one() {
        let mut seen = Settled::default();
        // The newer ask failed first; the older one's success lands late and must not clear it.
        let mut status = None;
        seen.apply(&mut status, Some("A"), done(ROTATE, "A", 9, Err("newer")));
        assert!(!seen.apply(&mut status, Some("A"), done(ROTATE, "A", 8, Ok(()))));
        assert_eq!(status.as_deref(), Some("rotate failed: newer"));
        // The newer ask worked first; the older one's failure lands late and must not show.
        let mut seen = Settled::default();
        let mut status = None;
        seen.apply(&mut status, Some("A"), done(ROTATE, "A", 9, Ok(())));
        assert!(!seen.apply(&mut status, Some("A"), done(ROTATE, "A", 8, Err("older"))));
        assert_eq!(status, None);
        // Another control's newer ask doesn't outrank this one's.
        seen.apply(&mut status, Some("A"), done("fold", "A", 20, Ok(())));
        assert!(seen.apply(&mut status, Some("A"), done(ROTATE, "A", 10, Err("fresh"))));
        assert_eq!(status.as_deref(), Some("rotate failed: fresh"));
    }

    /// #4634: a device's own job (fold, shutdown) clears only that device's line.
    #[test]
    fn a_device_jobs_success_clears_only_its_devices_line() {
        let mut status = None;
        settle_for_device(&mut status, "fold", "Duo A", Err("no hinge"));
        assert_eq!(status.as_deref(), Some("fold failed: Duo A: no hinge"));
        settle_for_device(&mut status, "fold", "Duo B", Ok::<(), String>(()));
        assert_eq!(status.as_deref(), Some("fold failed: Duo A: no hinge"));
        settle_for_device(&mut status, "shut down", "Duo A", Ok::<(), String>(()));
        assert_eq!(status.as_deref(), Some("fold failed: Duo A: no hinge"));
        settle_for_device(&mut status, "fold", "Duo A", Ok::<(), String>(()));
        assert_eq!(status, None);
    }
}
