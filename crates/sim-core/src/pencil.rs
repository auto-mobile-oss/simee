//! The Apple Pencil on an iPad simulator, with pressure, tilt and hover (#4124;
//! docs/research/ipad-pencil.md).
//!
//! The simulator's HID channel (Indigo) makes finger events only, so a touch it marks as a stylus
//! has no force, tilt or hover. backboardd takes any HID service with the digitizer page's stylus
//! usage ([`USAGE_PAGE`], [`USAGE`]) as the pencil's digitizer; an in-device program (`sim-coresim`'s
//! `native/pencil.m`) is one, and dispatches one digitizer event per line on its stdin. This module
//! holds what a `stylus` call asks for ([`Request`]) and writes those lines ([`Tip::next`]).

use std::f64::consts::{FRAC_PI_2, PI};
use std::time::Duration;

use crate::geometry::Point;
use crate::gesture::{self, Phase};
use crate::rotation::Rotation;
use crate::stylus::PenPhase;

/// The digitizer page's stylus: the service backboardd takes for the pencil's.
pub const USAGE_PAGE: u32 = 0x0d;
pub const USAGE: u32 = 0x20;
/// The pressure apps read as `UITouch.maximumPossibleForce` (5.833), in the event's grams: more
/// reads as the same.
pub const MAX_GRAMS: f64 = 700.0;
/// The pressure apps read as a force of 1.0, UIKit's average touch: what a touch with no `pressure`
/// presses with.
pub const TOUCH_GRAMS: f64 = 120.0;
/// How high a hovering tip is, of the height the pencil is seen from (`zOffset`).
pub const HOVER_HEIGHT: f64 = 0.5;

/// The runtimes this was checked on. The events are private, so others are refused.
pub const VERIFIED_RUNTIMES: &[(u32, u32)] = &[(27, 2)];

/// Why pressure, tilt and hover aren't offered on a device of `runtime_id`, or `None` when they are.
pub fn refusal(runtime_id: &str) -> Option<String> {
    let version = runtime_id.rsplit('.').next().and_then(|t| t.strip_prefix("iOS-")).and_then(crate::xctrace::runtime_version);
    if version.is_some_and(|v| VERIFIED_RUNTIMES.contains(&v)) {
        return None;
    }
    let verified: Vec<String> = VERIFIED_RUNTIMES.iter().map(|(a, b)| format!("iOS {a}.{b}")).collect();
    let runtime = version.map_or_else(|| "of a version simee can't read".to_owned(), |(a, b)| format!("iOS {a}.{b}"));
    Some(format!("the Apple Pencil's pressure, tilt and hover are verified on {}; this device's runtime is {runtime}", verified.join(", ")))
}

/// One pencil sample at the screen's pixels, and how long to wait before sending it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sample {
    pub point: Point,
    pub phase: PenPhase,
    pub delay: Duration,
}

impl From<gesture::Sample> for Sample {
    fn from(s: gesture::Sample) -> Self {
        let phase = match s.phase {
            Phase::Down => PenPhase::Down,
            Phase::Move => PenPhase::Move,
            Phase::Up => PenPhase::Up,
        };
        Self { point: s.point, phase, delay: s.delay }
    }
}

/// What one `stylus` call asks of the pencil.
#[derive(Clone, Debug, PartialEq)]
pub struct Request {
    pub samples: Vec<Sample>,
    /// 1..=255 of the hardest press; `None` presses as an average touch.
    pub pressure: Option<u8>,
    /// Radians from upright.
    pub tilt: Option<f64>,
}

impl Request {
    /// The request as plain touches, when it asks for nothing the simulator's own touch lacks:
    /// no pressure, tilt or hover.
    pub fn touches(&self) -> Option<Vec<gesture::Sample>> {
        if self.pressure.is_some() || self.tilt.is_some() {
            return None;
        }
        let touch = |s: &Sample| {
            let phase = match s.phase {
                PenPhase::Down => Phase::Down,
                PenPhase::Move => Phase::Move,
                PenPhase::Up => Phase::Up,
                PenPhase::Hover | PenPhase::Leave => return None,
            };
            Some(gesture::Sample { point: s.point, phase, delay: s.delay })
        };
        self.samples.iter().map(touch).collect()
    }

    pub fn grams(&self) -> f64 {
        self.pressure.map_or(TOUCH_GRAMS, |p| f64::from(p) / 255.0 * MAX_GRAMS)
    }
}

/// The event's azimuth for a pencil tilted to the right of the upright screen, on a panel turned
/// `turn` clockwise to show upright: apps then read `azimuthAngle(in:)` 0. The event's runs
/// counterclockwise on the panel, UIKit's clockwise on the screen.
pub fn azimuth(turn: Rotation) -> f64 {
    match turn {
        Rotation::Deg0 => 0.0,
        Rotation::Deg90 => FRAC_PI_2,
        Rotation::Deg180 => PI,
        Rotation::Deg270 => -FRAC_PI_2,
    }
}

/// How the pencil is held at one sample.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Hold {
    pub grams: f64,
    pub tilt: f64,
    pub azimuth: f64,
}

/// Where the tip was left: on the screen, over it, or away (the start).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tip {
    #[default]
    Away,
    Over,
    On,
}

/// What an event says changed.
const RANGE: u32 = 1;
const TOUCH: u32 = 2;
const POSITION: u32 = 4;

impl Tip {
    /// The program's line for a tip that goes on to `phase` at `at` (0 to 1 across the panel), and
    /// where that leaves it; `None` when it changes nothing (away already). `up` lifts it away; a
    /// `hover` while it touches lifts it to over the screen.
    pub fn next(self, at: Point, phase: PenPhase, hold: Hold) -> Result<Option<(String, Tip)>, String> {
        let (mask, tip) = match (phase, self) {
            (PenPhase::Hover, Tip::Away) => (RANGE, Tip::Over),
            (PenPhase::Hover, Tip::On) => (TOUCH, Tip::Over),
            (PenPhase::Down, Tip::Away) => (RANGE | TOUCH, Tip::On),
            (PenPhase::Down, Tip::Over) => (TOUCH, Tip::On),
            (PenPhase::Hover | PenPhase::Move, Tip::Over) => (POSITION, Tip::Over),
            (PenPhase::Down | PenPhase::Move, Tip::On) => (POSITION, Tip::On),
            (PenPhase::Move, Tip::Away) => {
                return Err("the pencil isn't on or over the screen: `down` or `hover` before `move`".into());
            }
            (PenPhase::Up | PenPhase::Leave, Tip::On) => (RANGE | TOUCH, Tip::Away),
            (PenPhase::Up | PenPhase::Leave, Tip::Over) => (RANGE, Tip::Away),
            (PenPhase::Up | PenPhase::Leave, Tip::Away) => return Ok(None),
        };
        let (range, touch) = (u8::from(tip != Tip::Away), u8::from(tip == Tip::On));
        let (height, grams) = match tip {
            // It leaves from where it hovers: at height 0 an app is never told that the hover ended.
            Tip::Away | Tip::Over => (HOVER_HEIGHT, 0.0),
            Tip::On => (0.0, hold.grams),
        };
        let line = format!("{mask} {range} {touch} {:.6} {:.6} {height} {grams:.3} {:.6} {:.6}\n", at.x, at.y, hold.tilt, hold.azimuth);
        Ok(Some((line, tip)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOLD: Hold = Hold { grams: 120.0, tilt: 0.5, azimuth: 0.0 };

    /// The lines of `phases` from away, and where the tip ends.
    fn play(phases: &[PenPhase]) -> (Vec<String>, Tip) {
        let (mut tip, mut lines) = (Tip::Away, Vec::new());
        for phase in phases {
            if let Some((line, next)) = tip.next(Point::new(0.25, 0.5), *phase, HOLD).expect("a line") {
                lines.push(line.trim_end().to_owned());
                tip = next;
            }
        }
        (lines, tip)
    }

    #[test]
    fn a_stroke_comes_into_range_touching_and_goes_away() {
        let (lines, tip) = play(&[PenPhase::Down, PenPhase::Move, PenPhase::Up, PenPhase::Leave]);
        assert_eq!(
            lines,
            [
                "3 1 1 0.250000 0.500000 0 120.000 0.500000 0.000000",
                "4 1 1 0.250000 0.500000 0 120.000 0.500000 0.000000",
                "3 0 0 0.250000 0.500000 0.5 0.000 0.500000 0.000000",
            ],
            "leaving after it went away changes nothing"
        );
        assert_eq!(tip, Tip::Away);
    }

    #[test]
    fn a_hovering_tip_touches_down_lifts_back_and_leaves() {
        let (lines, tip) =
            play(&[PenPhase::Hover, PenPhase::Move, PenPhase::Down, PenPhase::Move, PenPhase::Hover, PenPhase::Hover, PenPhase::Leave]);
        let flags: Vec<&str> = lines.iter().map(|l| &l[..5]).collect();
        assert_eq!(flags, ["1 1 0", "4 1 0", "2 1 1", "4 1 1", "2 1 0", "4 1 0", "1 0 0"]);
        assert!(lines[0].contains(" 0.5 0.000 "), "over the screen it has a height and no pressure: {}", lines[0]);
        assert!(lines[6].contains(" 0.5 0.000 "), "it leaves from that height, or the app's hover never ends: {}", lines[6]);
        assert_eq!(tip, Tip::Away);
    }

    #[test]
    fn a_move_with_the_pencil_away_is_refused() {
        assert!(Tip::Away.next(Point::new(0.0, 0.0), PenPhase::Move, HOLD).expect_err("away").contains("before `move`"));
    }

    #[test]
    fn only_plain_touches_go_the_simulators_own_way() {
        let tap: Vec<Sample> = gesture::tap(Point::new(1.0, 2.0), Duration::from_millis(60)).into_iter().map(Sample::from).collect();
        let plain = Request { samples: tap.clone(), pressure: None, tilt: None };
        assert_eq!(plain.touches(), Some(gesture::tap(Point::new(1.0, 2.0), Duration::from_millis(60))));
        assert_eq!(plain.grams(), TOUCH_GRAMS);
        let hard = Request { pressure: Some(255), ..plain.clone() };
        assert_eq!((hard.touches(), hard.grams()), (None, MAX_GRAMS));
        assert_eq!(Request { tilt: Some(0.0), ..plain }.touches(), None);
        let hover = vec![Sample { phase: PenPhase::Hover, ..tap[0] }];
        assert_eq!(Request { samples: hover, pressure: None, tilt: None }.touches(), None);
    }

    #[test]
    fn other_runtimes_are_refused_by_name() {
        assert_eq!(refusal("com.apple.CoreSimulator.SimRuntime.iOS-27-2"), None);
        assert!(refusal("com.apple.CoreSimulator.SimRuntime.iOS-26-5").expect("refused").contains("is iOS 26.5"));
        assert!(refusal("").expect("refused").contains("can't read"));
    }
}
