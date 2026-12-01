//! What a pointer press on a drawn screen becomes for each kind of device (#1220, #1134).
//!
//! A phone, tablet, watch or TV takes a touch. A Vision Pro ignores touches: it takes a gaze
//! with a pinch (`vision pinch`, [`VisionCommand`]). Android XR takes the hand ray's pointer
//! (`xr hand`, [`XrCommand::Hand`]): aiming with the button up, pinching with it down. The 3D
//! view's hit, a pixel and a phase, goes through [`route`] to one of these.

use crate::form_factor::{FormFactor, Kind};
use crate::gesture::Phase;
use crate::platform::Platform;
use crate::vision::{PinchPhase, VisionCommand};
use crate::xr::{XrCommand, XrPress};

/// How a device takes a press on its screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pointing {
    /// A touch.
    Touch,
    /// visionOS: a gaze and a pinch.
    VisionPinch,
    /// Android XR: the hand ray.
    XrHand,
}

/// How a device of `kind` takes a press; a touch when the kind isn't known.
pub fn pointing(kind: Option<Kind>) -> Pointing {
    match kind {
        Some(Kind { form_factor: FormFactor::Vision, platform: Platform::Ios, .. }) => Pointing::VisionPinch,
        Some(Kind { form_factor: FormFactor::Vision, platform: Platform::Android, .. }) => Pointing::XrHand,
        _ => Pointing::Touch,
    }
}

/// What one sample of a press at screen pixel `(x, y)` is sent as.
#[derive(Clone, Debug, PartialEq)]
pub enum Route {
    Touch,
    Vision(VisionCommand),
    Xr(XrCommand),
}

/// One sample of a press (`phase`) at the device's pixel `(x, y)` for a device that takes
/// `pointing`. A down pinches and holds, a move drags the held pinch, an up lets go, so a tap is
/// a down and an up and a drag is the samples between.
pub fn route(pointing: Pointing, phase: Phase, x: f32, y: f32) -> Route {
    let (px, py) = (f64::from(x.max(0.0)), f64::from(y.max(0.0)));
    match pointing {
        Pointing::Touch => Route::Touch,
        Pointing::VisionPinch => {
            let phase = match phase {
                Phase::Down => PinchPhase::Down,
                Phase::Move => PinchPhase::Move,
                Phase::Up => PinchPhase::Up,
            };
            Route::Vision(VisionCommand::Pinch { x: px, y: py, phase })
        }
        Pointing::XrHand => {
            let press = if phase == Phase::Up { XrPress::Aim } else { XrPress::Press };
            Route::Xr(XrCommand::Hand { x: x.max(0.0).round() as u32, y: y.max(0.0).round() as u32, press })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::form_factor::FormFactor::*;

    fn kind(platform: Platform, form: FormFactor) -> Option<Kind> {
        Kind::new(platform, form).ok()
    }

    #[test]
    fn only_the_vision_kinds_leave_touch() {
        assert_eq!(pointing(kind(Platform::Ios, Vision)), Pointing::VisionPinch);
        assert_eq!(pointing(kind(Platform::Android, Vision)), Pointing::XrHand);
        for (p, f) in [
            (Platform::Ios, Phone),
            (Platform::Ios, Tablet),
            (Platform::Ios, Tv),
            (Platform::Android, Phone),
            (Platform::Android, Foldable),
            (Platform::Android, Watch),
        ] {
            assert_eq!(pointing(kind(p, f)), Pointing::Touch, "{p:?} {f:?}");
        }
        assert_eq!(pointing(None), Pointing::Touch);
    }

    #[test]
    fn a_vision_pro_press_is_a_pinch_down_move_up() {
        let at = |phase| route(Pointing::VisionPinch, phase, 12.0, 34.5);
        for (phase, want) in [(Phase::Down, PinchPhase::Down), (Phase::Move, PinchPhase::Move), (Phase::Up, PinchPhase::Up)] {
            assert_eq!(at(phase), Route::Vision(VisionCommand::Pinch { x: 12.0, y: 34.5, phase: want }));
        }
    }

    #[test]
    fn an_xr_press_pinches_the_hand_ray_until_it_lets_go() {
        let at = |phase| route(Pointing::XrHand, phase, 100.4, 200.6);
        assert_eq!(at(Phase::Down), Route::Xr(XrCommand::Hand { x: 100, y: 201, press: XrPress::Press }));
        assert_eq!(at(Phase::Move), Route::Xr(XrCommand::Hand { x: 100, y: 201, press: XrPress::Press }));
        assert_eq!(at(Phase::Up), Route::Xr(XrCommand::Hand { x: 100, y: 201, press: XrPress::Aim }));
    }

    #[test]
    fn a_touch_device_keeps_its_touch_and_a_point_left_of_the_screen_clamps() {
        assert_eq!(route(Pointing::Touch, Phase::Down, 1.0, 2.0), Route::Touch);
        let Route::Vision(v) = route(Pointing::VisionPinch, Phase::Down, -3.0, -1.0) else { panic!() };
        assert!(v.check().is_ok(), "clamped to the screen's edge");
    }
}
