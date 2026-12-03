//! `scroll` as touch drags (#1243): a scroll by `(dx, dy)` pixels at a point becomes one or more
//! straight strokes of a finger, each held still before it lifts so the content stops where the
//! finger left it (no fling).
//!
//! Content follows the finger, so scrolling down (`dy > 0`, as a wheel or trackpad reports it)
//! drags the finger up. A stroke that would carry the finger out of the screen's inner box (an
//! [`EDGE_MARGIN`] in from every side, away from the system's edge gestures) stops at the box,
//! lifts, and comes down again on the box's far side of each axis it ran out of, the other axis
//! staying where the finger was: the next stroke carries on the same scroll. The plan is pure;
//! each platform plays its samples through its own touch path.

use std::time::Duration;

use crate::geometry::{Point, Size};
use crate::gesture::{self, Phase, Sample};

/// How far in from each side of the screen a stroke stays, as a share of the side: clear of the
/// home indicator, the status bar and the back gesture's edges (serve-sim's 8%).
pub const EDGE_MARGIN: f64 = 0.08;

/// The most strokes one call plans; a longer scroll is refused, not cut short.
pub const MAX_STROKES: usize = 32;

/// How fast a stroke moves, in pixels per millisecond.
const SPEED_PX_PER_MS: f64 = 2.0;
/// The shortest and longest stroke.
const STROKE_MS: (u64, u64) = (60, 400);
/// The time between touch samples within a stroke.
const STEP: Duration = Duration::from_millis(17);
/// The wait between one stroke's lift and the next one's touch.
const GAP: Duration = Duration::from_millis(40);

/// The longest a planned scroll plays: [`MAX_STROKES`] of the longest stroke, its hold before the
/// lift ([`gesture::swipe`]'s settle) and the gap after it.
pub const LONGEST: Duration = Duration::from_millis(MAX_STROKES as u64 * (STROKE_MS.1 + 150 + 17 + 40));

/// One straight drag: down at `from`, up at `to`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stroke {
    pub from: Point,
    pub to: Point,
}

impl Stroke {
    fn length(&self) -> f64 {
        (self.to.x - self.from.x).hypot(self.to.y - self.from.y)
    }
}

/// The strokes that scroll content at `at` by `(dx, dy)` pixels on a `screen` that many pixels
/// across. Points run from 0 to the side's length minus one, as a screenshot's pixels do. No
/// strokes for a zero delta. Refused: a point off the screen, a delta that isn't a number, a
/// delta along an axis too short to drag on, or one needing more than [`MAX_STROKES`] strokes.
pub fn plan(screen: Size, at: Point, dx: f64, dy: f64) -> Result<Vec<Stroke>, String> {
    if ![at.x, at.y, dx, dy, screen.width, screen.height].iter().all(|v| v.is_finite()) {
        return Err("scroll: x, y, dx and dy must be numbers".into());
    }
    if screen.width < 1.0 || screen.height < 1.0 {
        return Err(format!("scroll: no screen to scroll on ({}x{})", screen.width, screen.height));
    }
    let (max_x, max_y) = (screen.width - 1.0, screen.height - 1.0);
    if !(0.0..=max_x).contains(&at.x) || !(0.0..=max_y).contains(&at.y) {
        return Err(format!("scroll: ({}, {}) is off the {}x{} screen", at.x, at.y, screen.width, screen.height));
    }
    // The inner box per axis, and the finger's travel: against the scroll.
    let bounds = [(EDGE_MARGIN * max_x, (1.0 - EDGE_MARGIN) * max_x), (EDGE_MARGIN * max_y, (1.0 - EDGE_MARGIN) * max_y)];
    let mut rest = [-dx, -dy];
    for (axis, &(lo, hi)) in bounds.iter().enumerate() {
        if rest[axis] != 0.0 && hi - lo < 1.0 {
            let name = ["x", "y"][axis];
            return Err(format!("scroll: the screen is too small to drag along {name} ({}x{})", screen.width, screen.height));
        }
    }
    let mut pos = [at.x.clamp(bounds[0].0, bounds[0].1), at.y.clamp(bounds[1].0, bounds[1].1)];
    let mut strokes = Vec::new();
    while rest.iter().any(|r| *r != 0.0) {
        // The share of what is left that fits before the finger meets the box, and which axes
        // meet it there.
        let room = |axis: usize| {
            let (lo, hi) = bounds[axis];
            let r = rest[axis];
            if r > 0.0 {
                (hi - pos[axis]) / r
            } else if r < 0.0 {
                (pos[axis] - lo) / -r
            } else {
                f64::INFINITY
            }
        };
        let t = room(0).min(room(1)).min(1.0);
        let end = [pos[0] + rest[0] * t, pos[1] + rest[1] * t];
        if t > 0.0 {
            if strokes.len() == MAX_STROKES {
                return Err(format!("scroll: ({dx}, {dy}) needs more than {MAX_STROKES} strokes on this screen; scroll less at a time"));
            }
            strokes.push(Stroke { from: Point::new(pos[0], pos[1]), to: Point::new(end[0], end[1]) });
        }
        if t >= 1.0 {
            break;
        }
        let hit = [room(0) <= t, room(1) <= t];
        for axis in 0..2 {
            rest[axis] *= 1.0 - t;
            let (lo, hi) = bounds[axis];
            pos[axis] = match (hit[axis], rest[axis] > 0.0) {
                (false, _) => end[axis],
                // Come down again on the side it moves away from.
                (true, true) => lo,
                (true, false) => hi,
            };
        }
    }
    Ok(strokes)
}

/// The strokes as touch samples: each a [`gesture::swipe`] held still before its lift (no fling),
/// the next one touching down [`GAP`] after it.
pub fn samples(strokes: &[Stroke]) -> Vec<Sample> {
    let mut out = Vec::new();
    for stroke in strokes {
        let ms = ((stroke.length() / SPEED_PX_PER_MS).round() as u64).clamp(STROKE_MS.0, STROKE_MS.1);
        let mut drag = gesture::swipe(stroke.from, stroke.to, Duration::from_millis(ms), STEP, true);
        if !out.is_empty() {
            drag[0].delay = GAP;
        }
        out.extend(drag);
    }
    debug_assert!(out.iter().filter(|s| s.phase == Phase::Down).count() == strokes.len());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const PHONE: Size = Size { width: 1179.0, height: 2556.0 };

    fn travel(strokes: &[Stroke]) -> (f64, f64) {
        strokes.iter().fold((0.0, 0.0), |(x, y), s| (x + s.to.x - s.from.x, y + s.to.y - s.from.y))
    }

    fn inside(s: &Size, p: Point) -> bool {
        let (mx, my) = (s.width - 1.0, s.height - 1.0);
        let eps = 1e-9;
        p.x >= EDGE_MARGIN * mx - eps
            && p.x <= (1.0 - EDGE_MARGIN) * mx + eps
            && p.y >= EDGE_MARGIN * my - eps
            && p.y <= (1.0 - EDGE_MARGIN) * my + eps
    }

    #[test]
    fn a_short_scroll_is_one_stroke_against_the_delta() {
        let strokes = plan(PHONE, Point::new(589.0, 1278.0), 0.0, 300.0).expect("planned");
        assert_eq!(strokes, [Stroke { from: Point::new(589.0, 1278.0), to: Point::new(589.0, 978.0) }]);
        let up = plan(PHONE, Point::new(589.0, 1278.0), -40.0, -300.0).expect("planned");
        assert_eq!(up, [Stroke { from: Point::new(589.0, 1278.0), to: Point::new(629.0, 1578.0) }]);
    }

    #[test]
    fn zero_delta_plans_nothing() {
        assert_eq!(plan(PHONE, Point::new(10.0, 10.0), 0.0, 0.0).expect("planned"), []);
        assert!(samples(&[]).is_empty());
    }

    #[test]
    fn a_long_scroll_re_anchors_at_the_far_edge_and_adds_up() {
        let at = Point::new(589.0, 1278.0);
        let strokes = plan(PHONE, at, 0.0, 6000.0).expect("planned");
        assert!(strokes.len() > 2, "{strokes:?}");
        let (tx, ty) = travel(&strokes);
        assert!(tx.abs() < 1e-9 && (ty + 6000.0).abs() < 1e-6, "({tx}, {ty})");
        let (lo, hi) = (EDGE_MARGIN * 2555.0, (1.0 - EDGE_MARGIN) * 2555.0);
        assert_eq!(strokes[0].from, at);
        for (i, s) in strokes.iter().enumerate() {
            assert!(inside(&PHONE, s.from) && inside(&PHONE, s.to), "{s:?}");
            assert_eq!(s.from.x, at.x, "x stays put");
            if i > 0 {
                assert!((s.from.y - hi).abs() < 1e-9, "re-anchored at the bottom: {s:?}");
            }
            if i + 1 < strokes.len() {
                assert!((s.to.y - lo).abs() < 1e-9, "ran to the top: {s:?}");
            }
        }
    }

    #[test]
    fn a_point_in_the_margin_starts_inside_the_box() {
        let strokes = plan(PHONE, Point::new(0.0, 2555.0), 100.0, 100.0).expect("planned");
        assert_eq!(strokes.len(), 1);
        assert!(inside(&PHONE, strokes[0].from) && inside(&PHONE, strokes[0].to));
        assert_eq!(travel(&strokes), (-100.0, -100.0));
        // At the top edge scrolling up: the finger is re-anchored inside, then moves down.
        let down = plan(PHONE, Point::new(589.0, 0.0), 0.0, -50.0).expect("planned");
        assert!((down[0].from.y - EDGE_MARGIN * 2555.0).abs() < 1e-9);
        assert_eq!(travel(&down), (0.0, 50.0));
    }

    #[test]
    fn a_diagonal_re_anchors_only_the_axis_that_ran_out() {
        let s = Size::new(1000.0, 1000.0);
        let strokes = plan(s, Point::new(500.0, 500.0), 100.0, 1000.0).expect("planned");
        assert!(strokes.len() >= 2);
        let (tx, ty) = travel(&strokes);
        assert!((tx + 100.0).abs() < 1e-6 && (ty + 1000.0).abs() < 1e-6, "({tx}, {ty})");
        // The second stroke starts where the first left x, and at the bottom of the box.
        assert!((strokes[1].from.x - strokes[0].to.x).abs() < 1e-9);
        assert!((strokes[1].from.y - (1.0 - EDGE_MARGIN) * 999.0).abs() < 1e-9);
    }

    #[test]
    fn odd_sizes() {
        // One pixel high: horizontal scroll works, vertical is refused with the reason.
        let strip = Size::new(301.0, 1.0);
        assert_eq!(travel(&plan(strip, Point::new(150.0, 0.0), 30.0, 0.0).expect("planned")), (-30.0, 0.0));
        assert!(plan(strip, Point::new(150.0, 0.0), 0.0, 1.0).expect_err("refused").contains("too small to drag along y"));
        assert!(plan(Size::new(0.0, 0.0), Point::new(0.0, 0.0), 0.0, 1.0).expect_err("refused").contains("no screen"));
        // An odd, small screen still adds up and stays inside.
        let small = Size::new(37.0, 51.0);
        let strokes = plan(small, Point::new(18.0, 25.0), -77.0, 333.0).expect("planned");
        let (tx, ty) = travel(&strokes);
        assert!((tx - 77.0).abs() < 1e-6 && (ty + 333.0).abs() < 1e-6, "({tx}, {ty})");
        assert!(strokes.iter().all(|s| inside(&small, s.from) && inside(&small, s.to)));
    }

    #[test]
    fn refusals() {
        assert!(plan(PHONE, Point::new(-1.0, 10.0), 0.0, 1.0).expect_err("refused").contains("off the"));
        assert!(plan(PHONE, Point::new(10.0, 2556.0), 0.0, 1.0).expect_err("refused").contains("off the"));
        assert!(plan(PHONE, Point::new(10.0, 10.0), f64::NAN, 1.0).expect_err("refused").contains("numbers"));
        assert!(plan(PHONE, Point::new(10.0, 10.0), 0.0, 1e9).expect_err("refused").contains("more than 32 strokes"));
    }

    #[test]
    fn samples_hold_before_each_lift_and_pause_between_strokes() {
        let strokes = plan(PHONE, Point::new(589.0, 1278.0), 0.0, 4000.0).expect("planned");
        let samples = samples(&strokes);
        let downs: Vec<usize> = samples.iter().enumerate().filter(|(_, s)| s.phase == Phase::Down).map(|(i, _)| i).collect();
        assert_eq!(downs.len(), strokes.len());
        assert_eq!(samples[0].delay, Duration::ZERO);
        for &i in &downs[1..] {
            assert_eq!(samples[i].delay, GAP);
            assert_eq!(samples[i - 1].phase, Phase::Up);
        }
        // Before every lift the finger rests where it lifts: no velocity, no fling.
        for (i, s) in samples.iter().enumerate().filter(|(_, s)| s.phase == Phase::Up) {
            let held = &samples[i - 1];
            assert_eq!((held.phase, held.point), (Phase::Move, s.point));
            assert!(held.delay >= Duration::from_millis(100));
        }
        let total: Duration = samples.iter().map(|s| s.delay).sum();
        assert!(total <= LONGEST, "{total:?}");
    }
}
