//! What a pointer press on a drawn screen becomes for each kind of device (#1220, #1134).
//!
//! A phone, tablet, watch or TV takes a touch. A Vision Pro ignores touches: it takes a gaze
//! with a pinch (`vision pinch`, [`VisionCommand`]). Android XR takes the hand ray's pointer
//! (`xr hand`, [`XrCommand::Hand`]): aiming with the button up, pinching with it down. The 3D
//! view's hit, a pixel and a phase, goes through [`route`] to one of these. On a phone or a
//! tablet, Option held makes one pointer two fingers ([`TwoFingers`], [`FingerPair`], #1176).

use crate::form_factor::{FormFactor, Kind};
use crate::gesture::Phase;
use crate::platform::Platform;
use crate::rotation::Rotation;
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

/// The turn an iOS input call maps its points through: none with `panel` (the framebuffer's own
/// pixels), else the upright turn, read only then (it costs service calls, #948).
pub fn input_turn(panel: bool, upright: impl FnOnce() -> Rotation) -> Rotation {
    if panel { Rotation::Deg0 } else { upright() }
}

/// What one sample of a press at screen pixel `(x, y)` is sent as.
#[derive(Clone, Debug, PartialEq)]
pub enum Route {
    Touch,
    Vision(VisionCommand),
    Xr(XrCommand),
}

/// One sample of a press (`phase`) at the device's pixel `(x, y)` for a device that takes
/// `pointing`, on a screen of `size` pixels. A down pinches and holds, a move drags the held pinch, an up lets go, so a tap is
/// a down and an up and a drag is the samples between.
pub fn route(pointing: Pointing, phase: Phase, x: f32, y: f32, size: (u32, u32)) -> Route {
    // A point past the screen (a drag that left it) lands on its last pixel.
    let (x, y) = (x.clamp(0.0, size.0.saturating_sub(1) as f32), y.clamp(0.0, size.1.saturating_sub(1) as f32));
    let (px, py) = (f64::from(x), f64::from(y));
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
            Route::Xr(XrCommand::Hand { x: x.round() as u32, y: y.round() as u32, press })
        }
    }
}

/// Two fingers from one pointer (#1176), as Simulator.app does it: with Option held the pointer
/// is one finger and its mirror around the screen's center the other, so a drag pinches and
/// turns; Shift as well moves both together (a two-finger pan).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TwoFingers {
    /// The second finger mirrors the first around the screen's center.
    Pinch,
    /// The second finger keeps the offset it had at the press.
    Pan,
}

impl TwoFingers {
    /// The mode the held modifiers ask for: Option pinches, Shift+Option pans, none without
    /// Option. `cmd`/`ctrl` held leave the pointer a single touch.
    pub fn from_mods(alt: bool, shift: bool, cmd_or_ctrl: bool) -> Option<Self> {
        match (alt && !cmd_or_ctrl, shift) {
            (false, _) => None,
            (true, false) => Some(Self::Pinch),
            (true, true) => Some(Self::Pan),
        }
    }
}

/// Whether a device of `kind` takes two fingers from one pointer: phones, foldables and tablets only. A
/// watch's and a TV's screens take no pinch, and a headset's press is a gaze and a pinch
/// ([`pointing`]); a device whose kind isn't known keeps its single touch.
pub fn takes_two_fingers(kind: Option<Kind>) -> bool {
    matches!(kind, Some(k) if matches!(k.form_factor, FormFactor::Phone | FormFactor::Tablet | FormFactor::Foldable))
        && pointing(kind) == Pointing::Touch
}

/// `p` held to a screen of `size` pixels.
fn on_screen((x, y): (f32, f32), size: (u32, u32)) -> (f32, f32) {
    (x.clamp(0.0, size.0.saturating_sub(1) as f32), y.clamp(0.0, size.1.saturating_sub(1) as f32))
}

/// `p` mirrored around the center of a screen of `size` pixels, held to the screen.
pub fn mirrored((x, y): (f32, f32), size: (u32, u32)) -> (f32, f32) {
    on_screen((size.0 as f32 - x, size.1 as f32 - y), size)
}

/// One two-finger gesture from a pointer: the mode and the second finger's offset from the
/// first, fixed at the press (a pan keeps it; a pinch recomputes it from the mirror).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FingerPair {
    pub mode: TwoFingers,
    offset: (f32, f32),
}

impl FingerPair {
    /// A pair pressed (or previewed) with the pointer at `at` on a screen of `size` pixels: the
    /// second finger starts at the mirror of the first in both modes.
    pub fn start(mode: TwoFingers, at: (f32, f32), size: (u32, u32)) -> Self {
        let first = on_screen(at, size);
        let second = mirrored(first, size);
        Self { mode, offset: (second.0 - first.0, second.1 - first.1) }
    }

    /// Both fingers with the pointer at `at`, each held to the screen: a pinch's second finger at
    /// the first's mirror, a pan's at the offset it had at the press.
    pub fn at(&self, at: (f32, f32), size: (u32, u32)) -> [(f32, f32); 2] {
        let first = on_screen(at, size);
        let second = match self.mode {
            TwoFingers::Pinch => mirrored(first, size),
            TwoFingers::Pan => on_screen((first.0 + self.offset.0, first.1 + self.offset.1), size),
        };
        [first, second]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::form_factor::FormFactor::*;

    const SIZE: (u32, u32) = (1366, 1024);

    #[test]
    fn option_pinches_shift_option_pans_and_command_keeps_one_touch() {
        assert_eq!(TwoFingers::from_mods(false, false, false), None);
        assert_eq!(TwoFingers::from_mods(false, true, false), None, "Shift alone is a single touch");
        assert_eq!(TwoFingers::from_mods(true, false, false), Some(TwoFingers::Pinch));
        assert_eq!(TwoFingers::from_mods(true, true, false), Some(TwoFingers::Pan));
        assert_eq!(TwoFingers::from_mods(true, false, true), None, "⌘⌥ is a window shortcut");
    }

    #[test]
    fn only_phones_foldables_and_tablets_take_two_fingers() {
        for (p, f) in [Platform::Ios, Platform::Android].into_iter().flat_map(|p| [(p, Phone), (p, FormFactor::Foldable), (p, Tablet)]) {
            assert!(takes_two_fingers(kind(p, f)), "{p:?} {f:?}");
        }
        for (p, f) in
            [(Platform::Ios, Watch), (Platform::Ios, Tv), (Platform::Ios, Vision), (Platform::Android, Vision), (Platform::Android, Watch)]
        {
            assert!(!takes_two_fingers(kind(p, f)), "{p:?} {f:?}");
        }
        assert!(!takes_two_fingers(None));
    }

    #[test]
    fn a_pinch_mirrors_the_pointer_around_the_center() {
        let size = (1000, 2000);
        let pair = FingerPair::start(TwoFingers::Pinch, (400.0, 900.0), size);
        assert_eq!(pair.at((400.0, 900.0), size), [(400.0, 900.0), (600.0, 1100.0)]);
        // Dragging out spreads them, dragging in closes them, around the same center.
        assert_eq!(pair.at((100.0, 500.0), size), [(100.0, 500.0), (900.0, 1500.0)]);
        assert_eq!(pair.at((500.0, 1000.0), size), [(500.0, 1000.0), (500.0, 1000.0)]);
        // A turn: the mirror goes round the other side.
        assert_eq!(pair.at((600.0, 900.0), size), [(600.0, 900.0), (400.0, 1100.0)]);
    }

    #[test]
    fn a_pan_moves_both_fingers_together() {
        let size = (1000, 2000);
        let pair = FingerPair::start(TwoFingers::Pan, (400.0, 900.0), size);
        assert_eq!(pair.at((400.0, 900.0), size), [(400.0, 900.0), (600.0, 1100.0)], "starts mirrored");
        assert_eq!(pair.at((300.0, 500.0), size), [(300.0, 500.0), (500.0, 700.0)]);
    }

    #[test]
    fn fingers_stay_on_the_screen() {
        let size = (1000, 2000);
        let pinch = FingerPair::start(TwoFingers::Pinch, (400.0, 900.0), size);
        assert_eq!(pinch.at((-50.0, 2500.0), size), [(0.0, 1999.0), (999.0, 1.0)]);
        assert_eq!(mirrored((0.0, 0.0), size), (999.0, 1999.0));
        let pan = FingerPair::start(TwoFingers::Pan, (100.0, 100.0), size);
        // The second finger starts at (900, 1900); dragged right it stops at the edge.
        assert_eq!(pan.at((500.0, 100.0), size), [(500.0, 100.0), (999.0, 1900.0)]);
    }

    #[test]
    fn panel_input_never_reads_the_orientation() {
        let read = || Rotation::Deg90;
        assert_eq!(input_turn(false, read), Rotation::Deg90);
        assert_eq!(input_turn(true, || unreachable!("panel input reads no orientation")), Rotation::Deg0);
    }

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
        let at = |phase| route(Pointing::VisionPinch, phase, 12.0, 34.5, SIZE);
        for (phase, want) in [(Phase::Down, PinchPhase::Down), (Phase::Move, PinchPhase::Move), (Phase::Up, PinchPhase::Up)] {
            assert_eq!(at(phase), Route::Vision(VisionCommand::Pinch { x: 12.0, y: 34.5, phase: want }));
        }
    }

    #[test]
    fn an_xr_press_pinches_the_hand_ray_until_it_lets_go() {
        let at = |phase| route(Pointing::XrHand, phase, 100.4, 200.6, SIZE);
        assert_eq!(at(Phase::Down), Route::Xr(XrCommand::Hand { x: 100, y: 201, press: XrPress::Press }));
        assert_eq!(at(Phase::Move), Route::Xr(XrCommand::Hand { x: 100, y: 201, press: XrPress::Press }));
        assert_eq!(at(Phase::Up), Route::Xr(XrCommand::Hand { x: 100, y: 201, press: XrPress::Aim }));
    }

    #[test]
    fn a_touch_device_keeps_its_touch_and_a_point_left_of_the_screen_clamps() {
        assert_eq!(route(Pointing::Touch, Phase::Down, 1.0, 2.0, SIZE), Route::Touch);
        let Route::Vision(v) = route(Pointing::VisionPinch, Phase::Down, -3.0, -1.0, SIZE) else { panic!() };
        assert!(v.check().is_ok(), "clamped to the screen's edge");
    }

    #[test]
    fn a_point_past_the_screen_lands_on_its_last_pixel() {
        assert_eq!(
            route(Pointing::XrHand, Phase::Move, 5000.0, 9.0, SIZE),
            Route::Xr(XrCommand::Hand { x: 1365, y: 9, press: XrPress::Press })
        );
        assert_eq!(
            route(Pointing::VisionPinch, Phase::Move, 9.0, 5000.0, SIZE),
            Route::Vision(VisionCommand::Pinch { x: 9.0, y: 1023.0, phase: PinchPhase::Move })
        );
    }
}
