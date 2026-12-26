//! `scroll` as touch drags (#1243): a scroll by `(dx, dy)` pixels at a point becomes one or more
//! straight strokes of a finger, each slowed to a stop and held still before it lifts so the
//! content stops where the finger left it (no fling).
//!
//! Content follows the finger, so scrolling down (`dy > 0`, as a wheel or trackpad reports it)
//! drags the finger up. A stroke that would carry the finger out of the screen's inner box (an
//! [`EDGE_MARGIN`] in from every side, away from the system's edge gestures) stops at the box,
//! lifts, and comes down again on the box's far side of each axis it ran out of, the other axis
//! staying where the finger was: the next stroke carries on the same scroll. The plan is pure;
//! each platform plays its samples through its own touch path.
//!
//! An iPad scrolls the way a trackpad does instead ([`wheel`]): the pointer service takes a
//! phased scroll event where the pointer is, about one point of content per point of delta.

use std::time::Duration;

use crate::geometry::{Point, Size};
use crate::gesture::{Phase, Sample};

/// How far in from each side of the screen a stroke stays, as a share of the side: clear of the
/// home indicator, the status bar and the back gesture's edges (serve-sim's 8%).
pub const EDGE_MARGIN: f64 = 0.08;

/// How far from the point a stroke reaches along each axis, as a share of the side: a later
/// stroke comes down again at the far end of this span, on the content the first one touched,
/// not on a navigation or tab bar at the screen's edge.
pub const SPAN: f64 = 0.25;

/// The shortest stroke, in pixels: past the touch slop on every device (iOS's 10 points is 30
/// pixels at 3x, Android's 8 dp is 21 at 2.625x), so a leftover never lands as a tap. A screen
/// whose span is narrower takes half the span.
pub const MIN_STROKE: f64 = 40.0;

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
/// The wait between a touch and its first move past the slop ([`samples`]): two steps, so
/// that SimulatorKit's touch builder, which drops a move under 16 ms after the last, keeps it
/// (`SIMEE_HID_BUILDERS=1`).
const LEAD: Duration = Duration::from_millis(34);
/// The moves a stroke's last step is spread over, each half the one before, so the finger comes
/// to rest before it lifts (#2181): iOS takes the fling's velocity from the last moves that went
/// anywhere, so still samples alone leave a stroke that stops dead flinging at full speed.
pub const EASE_MOVES: usize = 6;
/// How long the finger rests where it lifts.
const HOLD: Duration = Duration::from_millis(150);

/// How far past the touch a stroke's first move goes on iOS, in points: just past UIKit's 10 pt
/// pan threshold. A scroll view follows the finger from the first sample past it, not from the
/// touch, so a stroke loses that sample's distance; [`samples`] moves the whole stroke on by it.
pub const IOS_TOUCH_SLOP_PT: f64 = 12.0;

/// How far past the touch a stroke's first move goes on iOS, in pixels: [`IOS_TOUCH_SLOP_PT`] at
/// the touched screen's own pixels per point (`screen_scale`, what its display mode says) where
/// that is a positive number, else at the main screen's (`main_scale`, the device type's), so a
/// scroll on a screen of another scale leads by that screen's slop (#2293). No slop when neither
/// is a positive number.
pub fn ios_slop(screen_scale: Option<f64>, main_scale: f64) -> f64 {
    let usable = |s: f64| s.is_finite() && s > 0.0;
    screen_scale.filter(|s| usable(*s)).or_else(|| usable(main_scale).then_some(main_scale)).map_or(0.0, |s| IOS_TOUCH_SLOP_PT * s)
}

/// [`ios_slop`] for the CarPlay screen: it is [`crate::carplay::SCALE`] pixels per point whatever
/// the phone's scale is (#2293).
pub fn carplay_slop() -> f64 {
    ios_slop(Some(crate::carplay::SCALE), 0.0)
}

/// A scroll on the CarPlay screen, `car` pixels across (the car display's own size, not the
/// phone's): the [`plan`] made in the car screen's pixels, played with [`carplay_slop`] (its 2x,
/// whatever the phone's scale is), each point mapped into the unit square the CarPlay HID service
/// takes ([`Size::normalize`], as `tap` and `swipe` map theirs). Answers the strokes planned and
/// the samples to play (#2293).
pub fn carplay(car: Size, at: Point, dx: f64, dy: f64) -> Result<(usize, Vec<Sample>), String> {
    let strokes = plan(car, at, dx, dy)?;
    let mut played = samples(&strokes, carplay_slop());
    for s in &mut played {
        s.point = car.normalize(s.point);
    }
    Ok((strokes.len(), played))
}

/// Android's touch slop, in dp: `ViewConfiguration`'s `config_viewConfigurationTouchSlop`.
pub const ANDROID_TOUCH_SLOP_DP: f64 = 8.0;

/// How far past the touch a stroke's first move goes on Android, in pixels, on a screen of
/// `scale` pixels per dp (a 420 dpi screen's 2.625): two pixels past the touch slop as Android
/// rounds it (8 dp to the nearest pixel, 21 at 420 dpi), so the move clears it after both its
/// points are rounded to whole pixels. A View scroller (RecyclerView, ScrollView) starts dragging
/// from the first move past the slop and drops that move's whole distance, which [`samples`] makes
/// up; Compose drops only the slop, so it runs two pixels on. No slop for a scale that isn't a
/// positive number.
pub fn android_slop(scale: f64) -> f64 {
    if !scale.is_finite() || scale <= 0.0 {
        return 0.0;
    }
    (ANDROID_TOUCH_SLOP_DP * scale).round().max(1.0) + 2.0
}

/// The longest a planned scroll plays: [`MAX_STROKES`] of the longest stroke, its lead past the
/// slop and the wait after it, its easing, its hold before the lift, the lift and the gap after it.
pub const LONGEST: Duration = Duration::from_millis(
    MAX_STROKES as u64
        * (STROKE_MS.1 + 2 * LEAD.as_millis() as u64 + EASE_MOVES as u64 * 17 + HOLD.as_millis() as u64 + 17 + GAP.as_millis() as u64),
);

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
/// strokes for a delta under a pixel. Refused: a point off the screen, a delta that isn't a
/// number, a delta along an axis too short to drag on, or one needing more than [`MAX_STROKES`]
/// strokes.
///
/// Every stroke stays within [`SPAN`] of `at` (inside the safe box), so a later stroke touches
/// down on what the first one did, not on a bar at the screen's edge. Played with a slop
/// ([`samples`]), a stroke's finger runs that much further, so it lifts up to one slop past the
/// span (and the box): 36 pixels on a 3x iPhone, 23 on a 420 dpi Android, in a margin of about
/// 200. No stroke but a whole
/// scroll's one is shorter than [`MIN_STROKE`] (past the platforms' touch slop, so none lands as
/// a tap): a short leftover runs on past the span inside the box, or the stroke before it ends
/// early to leave it that much.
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
    if dx.hypot(dy) < 1.0 {
        return Ok(Vec::new());
    }
    // The safe box per axis, and the finger's travel: against the scroll.
    let sides = [max_x, max_y];
    let boxed = sides.map(|side| (EDGE_MARGIN * side, (1.0 - EDGE_MARGIN) * side));
    let travel = [-dx, -dy];
    for axis in 0..2 {
        let (lo, hi) = boxed[axis];
        if travel[axis] != 0.0 && hi - lo < 1.0 {
            let name = ["x", "y"][axis];
            return Err(format!("scroll: the screen is too small to drag along {name} ({}x{})", screen.width, screen.height));
        }
    }
    let start = [at.x.clamp(boxed[0].0, boxed[0].1), at.y.clamp(boxed[1].0, boxed[1].1)];
    // The span each stroke stays in: around the (boxed) point, inside the box.
    let span: [(f64, f64); 2] =
        std::array::from_fn(|a| ((start[a] - SPAN * sides[a]).max(boxed[a].0), (start[a] + SPAN * sides[a]).min(boxed[a].1)));
    // The shortest stroke: at most half the narrowest span a stroke runs in, so a fresh span
    // always holds two.
    let min_len = (0..2).filter(|&a| travel[a] != 0.0).map(|a| (span[a].1 - span[a].0) / 2.0).fold(MIN_STROKE, f64::min);
    let mut pos = start;
    let mut rest = travel;
    let mut strokes = Vec::new();
    // The share of what is left that fits before the finger leaves `bounds` on `axis`.
    let room = |bounds: &[(f64, f64); 2], pos: &[f64; 2], rest: &[f64; 2], axis: usize| {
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
    // Each pass either finishes, draws a stroke, or lifts to the far side of an axis whose span
    // it reached; two lifts in a row re-anchor both axes, after which a stroke always fits.
    for _ in 0..3 * MAX_STROKES + 3 {
        let len = rest[0].hypot(rest[1]);
        let t_span = room(&span, &pos, &rest, 0).min(room(&span, &pos, &rest, 1));
        let hit = [room(&span, &pos, &rest, 0) <= t_span, room(&span, &pos, &rest, 1) <= t_span];
        let t = if t_span >= 1.0 {
            Some(1.0)
        } else if t_span * len < min_len {
            // Too short to drag: lift to the far side first.
            None
        } else if (1.0 - t_span) * len >= min_len {
            Some(t_span)
        } else if room(&boxed, &pos, &rest, 0).min(room(&boxed, &pos, &rest, 1)) >= 1.0 {
            // A short leftover: carry it in this stroke, past the span but inside the box.
            Some(1.0)
        } else if len - min_len >= min_len {
            // Or end this stroke early to leave the next one `min_len`.
            Some(1.0 - min_len / len)
        } else {
            // Or lift now: the whole rest fits in a fresh span.
            None
        };
        let end = t.map_or(pos, |t| [pos[0] + rest[0] * t, pos[1] + rest[1] * t]);
        if let Some(t) = t {
            if strokes.len() == MAX_STROKES {
                return Err(format!("scroll: ({dx}, {dy}) needs more than {MAX_STROKES} strokes on this screen; scroll less at a time"));
            }
            strokes.push(Stroke { from: Point::new(pos[0], pos[1]), to: Point::new(end[0], end[1]) });
            if t >= 1.0 {
                return Ok(strokes);
            }
            rest = rest.map(|r| r * (1.0 - t));
        }
        for axis in 0..2 {
            let (lo, hi) = span[axis];
            pos[axis] = match (hit[axis], rest[axis] > 0.0) {
                (false, _) => end[axis],
                // Come down again on the side it moves away from.
                (true, true) => lo,
                (true, false) => hi,
            };
        }
    }
    Err(format!("scroll: ({dx}, {dy}) found no strokes on this {}x{} screen", screen.width, screen.height))
}

/// [`plan`] on the part of the `screen` above `floor`, a pixel row such as a shown software
/// keyboard's top (#4198): every stroke touches down, moves and lifts above it, so none lands on a
/// key (iOS swipe-types a stroke that comes down on its keyboard). A point at or below the floor is
/// moved up into that part, as the content behind the keyboard can't be dragged. No floor, or one
/// outside the screen, plans on the whole screen; a point off the screen is refused as [`plan`]
/// refuses it. When the part above the floor is too small for the delta, the whole screen plans it.
pub fn plan_above(screen: Size, at: Point, dx: f64, dy: f64, floor: Option<f64>) -> Result<Vec<Stroke>, String> {
    let on_screen = at.y.is_finite() && (0.0..=screen.height - 1.0).contains(&at.y);
    let Some(floor) = floor.filter(|f| on_screen && f.is_finite() && *f >= 1.0 && *f < screen.height) else {
        return plan(screen, at, dx, dy);
    };
    let clear = Size::new(screen.width, floor.floor());
    // A delta the whole screen allows can exceed what the part above the keyboard does: plan on
    // the whole screen then, which may touch the keyboard, rather than refuse the scroll.
    plan(clear, Point::new(at.x, at.y.min(clear.height - 1.0)), dx, dy).or_else(|_| plan(screen, at, dx, dy))
}

/// The most `(dx, dy)` one scroll on a `screen` takes, per axis, wherever its point is: a delta
/// within it always plans in [`MAX_STROKES`] or fewer strokes. Half of [`MAX_STROKES`] strokes
/// along each axis, each as long as the narrowest span (a point at the safe box's edge has only
/// [`SPAN`] of the side to one side): the other half covers lifts, short leftovers and a
/// diagonal's second axis. A caller adding deltas up (a stream's wheel events, #1243) caps the
/// sum here.
pub fn max_delta(screen: Size) -> (f64, f64) {
    let reach = |side: f64| MAX_STROKES as f64 / 2.0 * SPAN * (side - 1.0).max(0.0);
    (reach(screen.width), reach(screen.height))
}

/// The strokes as touch samples. Each stroke touches down at its `from`; with a `slop` (pixels,
/// the platform's touch slop, 0 for none) its first move goes `slop` along the stroke, past the
/// point where a scroll view starts following, and the rest of the stroke is moved on by `slop`,
/// so the content moves the stroke's whole length: the finger lifts `slop` past the stroke's `to`.
/// A stroke no longer than the slop still leads by it. The finger runs at a steady speed, slows over
/// its last step ([`EASE_MOVES`] moves, each half the one before) to rest at the end, holds there
/// and lifts: nothing left to fling. The next stroke touches down 40 ms after the lift.
pub fn samples(strokes: &[Stroke], slop: f64) -> Vec<Sample> {
    let slop = if slop.is_finite() { slop.max(0.0) } else { 0.0 };
    let mut out = Vec::new();
    for stroke in strokes {
        let length = stroke.length();
        let ms = ((length / SPEED_PX_PER_MS).round() as u64).clamp(STROKE_MS.0, STROKE_MS.1);
        let moves = ((ms as f64 / STEP.as_millis() as f64).round() as usize).max(2);
        let delay = Duration::from_millis(ms).div_f64(moves as f64);
        let lead = if length > 0.0 { slop / length } else { 0.0 };
        // A point `t` of the way along the stroke, moved on by the slop.
        let at = |t: f64| stroke.from.lerp(stroke.to, t + lead);
        out.push(Sample { point: stroke.from, phase: Phase::Down, delay: if out.is_empty() { Duration::ZERO } else { GAP } });
        if lead > 0.0 {
            out.push(Sample { point: at(0.0), phase: Phase::Move, delay: LEAD });
        }
        out.extend((1..moves).map(|i| Sample {
            point: at(i as f64 / moves as f64),
            phase: Phase::Move,
            // The lead's own frame: a move delivered in the same frame as the lead is merged
            // with it, and the scroll view follows only from the merged one.
            delay: if i == 1 && lead > 0.0 { LEAD } else { delay },
        }));
        // The last step: halves that add up to it, the last one landing on the end.
        let from = (moves - 1) as f64 / moves as f64;
        let mut done = 0.0;
        for i in 1..=EASE_MOVES {
            done += if i == EASE_MOVES { 1.0 - done } else { 0.5f64.powi(i as i32) };
            out.push(Sample { point: at(from + done / moves as f64), phase: Phase::Move, delay: STEP });
        }
        let end = at(1.0);
        out.push(Sample { point: end, phase: Phase::Move, delay: HOLD });
        out.push(Sample { point: end, phase: Phase::Up, delay: STEP });
    }
    debug_assert!(out.iter().filter(|s| s.phase == Phase::Down).count() == strokes.len());
    out
}

/// A pointer scroll event's phase, numbered as `IOHIDEventPhaseBits` numbers it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WheelPhase {
    MayBegin,
    Began,
    Changed,
    Ended,
}

impl WheelPhase {
    /// The phase's `IOHIDEventPhaseBits` value.
    pub fn bits(self) -> u32 {
        match self {
            Self::MayBegin => 0x80,
            Self::Began => 1,
            Self::Changed => 2,
            Self::Ended => 4,
        }
    }
}

/// One scroll event of a [`wheel`] plan: sent `delay` after the one before, moving content by
/// `(dx, dy)` points.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WheelEvent {
    pub delay: Duration,
    pub dx: f64,
    pub dy: f64,
    pub phase: WheelPhase,
}

/// The time between a [`wheel`] plan's events: a trackpad's report rate.
pub const WHEEL_STEP: Duration = Duration::from_millis(16);
/// The most points one event moves while the plan stays under [`WHEEL_MAX_EVENTS`] events
/// (1000 points a second): iPadOS follows it without dropping any.
pub const WHEEL_POINTS: f64 = 16.0;
/// The most moving events a plan has; a longer scroll takes longer steps instead.
pub const WHEEL_MAX_EVENTS: usize = 120;
/// Still events before the end: the scroll's velocity is zero when it ends, so the content
/// doesn't coast on (a phased scroll that ends moving flings).
pub const WHEEL_REST: usize = 8;

/// What iPadOS adds to a phased scroll, in moving events: it goes half an event further than the
/// deltas sent, whatever their size (iOS 27.2: one event of 8 points moved 12, two of 10 moved 25,
/// 120 of 33.3 moved 4016.5). On a loaded host, where events arrive unevenly, it adds up to
/// another few points; nothing here can allow for that.
pub const WHEEL_EXTRA: f64 = 0.5;

/// A trackpad-style scroll by `(dx, dy)` points (dy > 0 scrolls down, as `plan` takes it): a
/// may-begin, equal began and changed events [`WHEEL_STEP`] apart that move the content by the delta
/// (they add up to less: [`WHEEL_EXTRA`]), still events, and the end. Nothing for a delta under half a point or one that isn't a number.
pub fn wheel(dx: f64, dy: f64) -> Vec<WheelEvent> {
    if !dx.is_finite() || !dy.is_finite() || dx.abs().max(dy.abs()) < 0.5 {
        return Vec::new();
    }
    let n = ((dx.abs().max(dy.abs()) / WHEEL_POINTS).ceil() as usize).clamp(1, WHEEL_MAX_EVENTS);
    let share = n as f64 + WHEEL_EXTRA;
    let (sx, sy) = (dx / share, dy / share);
    let event = |delay, dx, dy, phase| WheelEvent { delay, dx, dy, phase };
    let mut out = vec![event(Duration::ZERO, 0.0, 0.0, WheelPhase::MayBegin), event(WHEEL_STEP, sx, sy, WheelPhase::Began)];
    out.extend((1..n).map(|_| event(WHEEL_STEP, sx, sy, WheelPhase::Changed)));
    out.extend((0..WHEEL_REST).map(|_| event(WHEEL_STEP, 0.0, 0.0, WheelPhase::Changed)));
    out.push(event(WHEEL_STEP, 0.0, 0.0, WheelPhase::Ended));
    out
}

/// A [`send_wheel`] that stopped: the error, and how many of the plan's events went out before it.
#[derive(Debug, PartialEq, Eq)]
pub struct WheelStopped<E> {
    pub error: E,
    pub sent: usize,
}

/// Sends a [`wheel`] plan through `send`, against deadlines from its first event
/// ([`crate::gesture::pace`]). A failure after an event went out still ends the scroll: one
/// still [`WheelPhase::Ended`] event goes out (its own failure ignored) before the error comes
/// back, so the guest's scroll view isn't left tracking a scroll that never ends. A failure on
/// the first event (`sent` 0) sent nothing, so the caller can scroll another way. `elapsed` and
/// `sleep` are injected, so a fake clock tests this anywhere.
pub fn send_wheel<E>(
    plan: &[WheelEvent],
    elapsed: impl FnMut() -> Duration,
    sleep: impl FnMut(Duration),
    mut send: impl FnMut(&WheelEvent) -> Result<(), E>,
) -> Result<(), WheelStopped<E>> {
    let delays: Vec<Duration> = plan.iter().map(|e| e.delay).collect();
    let mut sent = 0;
    let result = crate::gesture::pace(&delays, elapsed, sleep, |i| {
        send(&plan[i])?;
        sent = i + 1;
        Ok(())
    });
    result.map_err(|error| {
        let failed = plan.get(sent).map(|e| e.phase);
        if sent > 0 && failed != Some(WheelPhase::Ended) {
            let _ = send(&WheelEvent { delay: Duration::ZERO, dx: 0.0, dy: 0.0, phase: WheelPhase::Ended });
        }
        WheelStopped { error, sent }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #4198: Settings' search on an iPhone 17 with the keyboard up (its predictions bar at 1638
    /// px). A scroll down from mid-screen comes down again at its span's bottom, on the keys; above
    /// the keyboard's top every sample stays clear of it.
    #[test]
    fn a_scroll_above_a_keyboard_never_touches_it() {
        let screen = Size::new(1206.0, 2622.0);
        let (at, floor) = (Point::new(600.0, 1300.0), 1638.0);
        let touches_keys = |strokes: &[Stroke]| strokes.iter().any(|s| s.from.y >= floor || s.to.y >= floor);
        assert!(touches_keys(&plan(screen, at, 0.0, 1500.0).expect("planned")), "the whole screen's plan lands on the keys");
        let slop = ios_slop(Some(3.0), 3.0);
        for (dx, dy) in [(0.0, 1500.0), (0.0, -1500.0), (300.0, 900.0), (0.0, 40.0)] {
            let strokes = plan_above(screen, at, dx, dy, Some(floor)).expect("planned");
            assert!(!strokes.is_empty() && !touches_keys(&strokes), "({dx}, {dy}): {strokes:?}");
            // Played with iOS's slop, the finger still lifts above the keyboard.
            assert!(samples(&strokes, slop).iter().all(|s| s.point.y < floor), "({dx}, {dy})");
        }
        // A point on the keyboard scrolls the content just above it.
        let strokes = plan_above(screen, Point::new(600.0, 2000.0), 0.0, 600.0, Some(floor)).expect("planned");
        assert!(strokes[0].from.y < floor && !touches_keys(&strokes), "{strokes:?}");
    }

    #[test]
    fn a_scroll_with_no_keyboard_plans_on_the_whole_screen() {
        let screen = Size::new(1206.0, 2622.0);
        let at = Point::new(600.0, 1300.0);
        for floor in [None, Some(0.0), Some(2622.0), Some(f64::NAN)] {
            assert_eq!(plan_above(screen, at, 0.0, 1500.0, floor), plan(screen, at, 0.0, 1500.0), "{floor:?}");
        }
        let off = plan_above(screen, Point::new(600.0, 3000.0), 0.0, 100.0, Some(1638.0)).expect_err("off the screen");
        assert!(off.contains("off the 1206x2622 screen"), "{off}");
    }

    /// A keyboard near the top leaves too little room for a delta the whole screen allows: the
    /// scroll plans on the whole screen rather than being refused.
    #[test]
    fn a_scroll_with_too_little_room_above_the_keyboard_plans_on_the_whole_screen() {
        let screen = Size::new(1206.0, 2622.0);
        let dy = max_delta(screen).1 * 0.9;
        let at = Point::new(600.0, 1300.0);
        assert!(plan(Size::new(1206.0, 300.0), Point::new(600.0, 299.0), 0.0, dy).is_err(), "the premise: the room above refuses it");
        assert_eq!(plan_above(screen, at, 0.0, dy, Some(300.0)), plan(screen, at, 0.0, dy));
        assert!(plan_above(screen, at, 0.0, dy, Some(300.0)).is_ok());
    }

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
    fn the_largest_delta_plans_anywhere_on_any_screen() {
        let screens = [PHONE, Size::new(2556.0, 1179.0), Size::new(1080.0, 2400.0), Size::new(450.0, 450.0), Size::new(1920.0, 1080.0)];
        for screen in screens {
            let (mx, my) = max_delta(screen);
            assert!(mx > 0.0 && my > 0.0);
            for i in 0..=10 {
                for j in 0..=10 {
                    let at = Point::new((screen.width - 1.0) * f64::from(i) / 10.0, (screen.height - 1.0) * f64::from(j) / 10.0);
                    for (sx, sy) in
                        [(1.0, 0.0), (-1.0, 0.0), (0.0, 1.0), (0.0, -1.0), (1.0, 1.0), (-1.0, 1.0), (1.0, -1.0), (-1.0, -1.0), (1.0, 0.3)]
                    {
                        let (dx, dy) = (sx * mx, sy * my);
                        let strokes = plan(screen, at, dx, dy).unwrap_or_else(|e| panic!("{screen:?} at {at:?}: {e}"));
                        let (tx, ty) = travel(&strokes);
                        assert!((tx + dx).abs() < 1e-6 && (ty + dy).abs() < 1e-6, "({tx}, {ty})");
                    }
                }
            }
        }
    }

    #[test]
    fn zero_delta_plans_nothing() {
        assert_eq!(plan(PHONE, Point::new(10.0, 10.0), 0.0, 0.0).expect("planned"), []);
        assert!(samples(&[], 36.0).is_empty());
    }

    #[test]
    fn a_long_scroll_starts_every_stroke_near_the_point_and_adds_up() {
        let at = Point::new(589.0, 1278.0);
        let strokes = plan(PHONE, at, 0.0, 6000.0).expect("planned");
        assert!(strokes.len() > 2, "{strokes:?}");
        let (tx, ty) = travel(&strokes);
        assert!(tx.abs() < 1e-9 && (ty + 6000.0).abs() < 1e-6, "({tx}, {ty})");
        let reach = SPAN * 2555.0;
        assert_eq!(strokes[0].from, at);
        for (i, s) in strokes.iter().enumerate() {
            assert!(inside(&PHONE, s.from) && inside(&PHONE, s.to), "{s:?}");
            assert_eq!(s.from.x, at.x, "x stays put");
            assert!((s.from.y - at.y).abs() <= reach + 1e-9, "stroke {i} starts near the point: {s:?}");
            if i > 0 {
                assert!((s.from.y - (at.y + reach)).abs() < 1e-9, "re-anchored at the span's bottom: {s:?}");
            }
            if i + 1 < strokes.len() {
                assert!((s.to.y - (at.y - reach)).abs() < 1e-9, "ran to the span's top: {s:?}");
            }
        }
    }

    #[test]
    fn strokes_start_near_the_point_wherever_it_is() {
        // An iPhone's list near the top, the middle and the bottom, scrolled both ways: no stroke
        // after the first comes down on the nav bar or the tab bar.
        for y in [300.0, 700.0, 1278.0, 2000.0, 2300.0] {
            for dy in [-5000.0, 5000.0] {
                let at = Point::new(589.0, y);
                let strokes = plan(PHONE, at, 0.0, dy).expect("planned");
                let (_, ty) = travel(&strokes);
                assert!((ty + dy).abs() < 1e-6, "y {y}, dy {dy}: {ty}");
                for s in &strokes {
                    assert!((s.from.y - y).abs() <= SPAN * 2555.0 + 1e-9, "y {y}, dy {dy}: {s:?}");
                    assert!(inside(&PHONE, s.from) && inside(&PHONE, s.to), "{s:?}");
                }
            }
        }
    }

    #[test]
    fn no_stroke_but_a_whole_scroll_is_shorter_than_the_minimum() {
        let at = Point::new(589.0, 1278.0);
        let reach = SPAN * 2555.0;
        // Leftovers of every size after the first stroke and after full spans.
        for extra in [0.5, 1.0, 5.0, 20.0, 39.0, 41.0, 100.0] {
            for full in [0.0, 1.0, 3.0] {
                let dy = reach + full * 2.0 * reach + extra;
                let strokes = plan(PHONE, at, 0.0, dy).expect("planned");
                let (_, ty) = travel(&strokes);
                assert!((ty + dy).abs() < 1e-6, "{dy}: {ty}");
                for s in &strokes {
                    assert!(s.length() >= MIN_STROKE - 1e-9, "{dy}: {s:?} of {strokes:?}");
                    assert!(inside(&PHONE, s.from) && inside(&PHONE, s.to), "{s:?}");
                }
            }
        }
        // A point at the span's edge (the box's): a few pixels of room are skipped, not tapped.
        let edge = Point::new(589.0, EDGE_MARGIN * 2555.0 + 3.0);
        let strokes = plan(PHONE, edge, 0.0, 500.0).expect("planned");
        assert!(strokes.iter().all(|s| s.length() >= MIN_STROKE), "{strokes:?}");
        assert_eq!(travel(&strokes), (0.0, -500.0));
        // A short scroll on its own is still one stroke; under a pixel is none.
        assert_eq!(plan(PHONE, at, 0.0, 12.0).expect("planned").len(), 1);
        assert_eq!(plan(PHONE, at, 0.4, -0.6).expect("planned"), []);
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
        // The second stroke starts where the first left x, and at the bottom of the span.
        assert!((strokes[1].from.x - strokes[0].to.x).abs() < 1e-9);
        assert!((strokes[1].from.y - (500.0 + SPAN * 999.0)).abs() < 1e-9);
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
        let samples = samples(&strokes, 36.0);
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
        let longest = super::samples(&[Stroke { from: Point::new(600.0, 2000.0), to: Point::new(600.0, 200.0) }; MAX_STROKES], 36.0);
        let total: Duration = longest.iter().map(|s| s.delay).sum();
        assert!(total <= LONGEST, "{total:?} > {LONGEST:?}");
    }

    /// The speeds (pixels per millisecond) of a stroke's moves that go anywhere, in order.
    fn speeds(samples: &[Sample]) -> Vec<f64> {
        samples
            .windows(2)
            .filter(|w| w[1].phase == Phase::Move && w[1].point != w[0].point)
            .map(|w| (w[1].point.x - w[0].point.x).hypot(w[1].point.y - w[0].point.y) / w[1].delay.as_secs_f64() / 1000.0)
            .collect()
    }

    #[test]
    fn a_stroke_slows_to_rest_before_its_hold_in_both_directions() {
        // #2181: iOS flings with the velocity of the last moves that went anywhere, however long
        // the finger then rests; a stroke that ends at full speed scrolled 4x its length.
        for dy in [300.0, -300.0, 1200.0, -1200.0, 50.0, -50.0] {
            let strokes = plan(PHONE, Point::new(600.0, 1300.0), 0.0, dy).expect("planned");
            for stroke in &strokes {
                let one = samples(std::slice::from_ref(stroke), 0.0);
                let v = speeds(&one);
                let (cruise, last) = (v[0], *v.last().expect("moves"));
                assert!(last <= cruise / 20.0, "dy {dy}: last move {last} px/ms against {cruise}");
                assert!(v.windows(2).rev().take(EASE_MOVES - 1).all(|w| w[1] <= w[0] + 1e-9), "dy {dy}: slows steadily {v:?}");
                let lift = one.last().expect("lift");
                assert_eq!((lift.phase, lift.point), (Phase::Up, stroke.to));
            }
        }
    }

    #[test]
    fn a_slop_leads_the_stroke_and_moves_it_on_by_as_much() {
        let stroke = Stroke { from: Point::new(600.0, 1300.0), to: Point::new(600.0, 1600.0) };
        let s = samples(&[stroke], 36.0);
        assert_eq!((s[0].phase, s[0].point), (Phase::Down, stroke.from));
        assert_eq!((s[1].phase, s[1].point, s[1].delay), (Phase::Move, Point::new(600.0, 1336.0), LEAD));
        // From the first move on, the finger travels the stroke's whole length.
        let lift = s.last().expect("lift");
        assert_eq!((lift.phase, lift.point), (Phase::Up, Point::new(600.0, 1636.0)));
        assert!(s[2..].iter().all(|x| x.point.y > 1336.0 && x.point.y <= 1636.0));
        // No slop, or a broken one: the stroke as planned.
        for slop in [0.0, -5.0, f64::NAN] {
            let s = samples(&[stroke], slop);
            assert_eq!(s[1].phase, Phase::Move);
            assert!(s[1].point.y > 1300.0 && s[1].point.y < 1400.0);
            assert_eq!(s.last().expect("lift").point, stroke.to);
        }
    }

    #[test]
    fn a_stroke_shorter_than_the_slop_still_leads_by_it() {
        // 10 px with a 36 px slop: the scroller drops the lead's 36, then follows the stroke's 10.
        let stroke = Stroke { from: Point::new(600.0, 1300.0), to: Point::new(600.0, 1310.0) };
        let s = samples(&[stroke], 36.0);
        assert_eq!((s[1].phase, s[1].point, s[1].delay), (Phase::Move, Point::new(600.0, 1336.0), LEAD));
        let lift = s.last().expect("lift");
        assert_eq!((lift.phase, lift.point), (Phase::Up, Point::new(600.0, 1346.0)));
        // Past the lead the finger only moves on, never back toward the touch.
        assert!(s[1..].windows(2).all(|w| w[1].point.y >= w[0].point.y), "{s:?}");
        let traveled = lift.point.y - s[1].point.y;
        assert!((traveled - 10.0).abs() < 1e-9, "{traveled}");
    }

    #[test]
    fn a_stroke_with_a_slop_still_slows_to_rest() {
        for dy in [300.0, -300.0, 600.0, -600.0, 50.0] {
            for slop in [23.0, 36.0] {
                let strokes = plan(PHONE, Point::new(600.0, 1300.0), 0.0, dy).expect("planned");
                for stroke in &strokes {
                    let one = samples(std::slice::from_ref(stroke), slop);
                    let v = speeds(&one);
                    let fastest = v.iter().copied().fold(0.0, f64::max);
                    let last = *v.last().expect("moves");
                    assert!(last <= fastest / 20.0, "dy {dy}, slop {slop}: last move {last} px/ms against {fastest}");
                    assert!(v.windows(2).rev().take(EASE_MOVES - 1).all(|w| w[1] <= w[0] + 1e-9), "dy {dy}: slows steadily {v:?}");
                    // It rests and lifts one slop past the stroke's end, along the stroke.
                    let (held, lift) = (&one[one.len() - 2], one.last().expect("lift"));
                    let along = (stroke.to.y - stroke.from.y).signum();
                    assert_eq!((held.phase, held.point), (Phase::Move, lift.point));
                    assert!((lift.point.y - (stroke.to.y + along * slop)).abs() < 1e-9, "{lift:?}");
                }
            }
        }
    }

    #[test]
    fn the_ios_slop_takes_the_touched_screens_scale_over_the_main_ones() {
        // A 2x screen on a 3x device (an external or CarPlay screen): that screen's 24 px, not 36.
        assert_eq!(ios_slop(Some(2.0), 3.0), 24.0);
        // The screen says the main scale (an iPhone Duo's inner screen at 3x): the same 36 px.
        assert_eq!(ios_slop(Some(3.0), 3.0), 36.0);
        // The screen says nothing usable: the main screen's, as before.
        for screen in [None, Some(0.0), Some(-1.0), Some(f64::NAN), Some(f64::INFINITY)] {
            assert_eq!(ios_slop(screen, 3.0), 36.0, "{screen:?}");
        }
        // Neither says: no slop.
        assert_eq!(ios_slop(None, 0.0), 0.0);
        assert_eq!(ios_slop(Some(0.0), f64::NAN), 0.0);
    }

    #[test]
    fn the_carplay_slop_is_the_car_screens_not_the_phones() {
        // CarPlay is 2x whatever the phone is: 24 px, never the phone's 3x 36.
        assert_eq!(carplay_slop(), 24.0);
        assert_eq!(carplay_slop(), ios_slop(Some(crate::carplay::SCALE), 3.0));
        assert_ne!(carplay_slop(), ios_slop(None, 3.0));
    }

    /// The samples' points in the car screen's pixels again, from the unit square.
    fn in_car_pixels(car: Size, samples: &[Sample]) -> Vec<Point> {
        samples.iter().map(|s| Point::new(s.point.x * car.width, s.point.y * car.height)).collect()
    }

    #[test]
    fn a_carplay_scroll_is_planned_and_led_in_the_car_screens_pixels() {
        // iOS 27's 720x480 car screen at 2x, under a 3x phone (#2293).
        let car = Size::new(720.0, 480.0);
        let (strokes, played) = carplay(car, Point::new(360.0, 240.0), 0.0, 100.0).expect("plan");
        assert_eq!(strokes, 1);
        // The HID service takes the unit square: every point is inside it.
        assert!(played.iter().all(|s| (0.0..=1.0).contains(&s.point.x) && (0.0..=1.0).contains(&s.point.y)));
        let points = in_car_pixels(car, &played);
        // Down at the asked pixel, the first move 24 px (12 pt at 2x) up, never the phone's 36.
        assert_eq!((played[0].phase, points[0]), (Phase::Down, Point::new(360.0, 240.0)));
        assert!((points[1].y - (240.0 - 24.0)).abs() < 1e-9, "{:?}", points[1]);
        // Lifted 100 px past the lead: the content moves the asked 100 px (50 pt).
        let up = played.iter().rposition(|s| s.phase == Phase::Up).expect("lift");
        assert!((points[up].y - (240.0 - 24.0 - 100.0)).abs() < 1e-9, "{:?}", points[up]);
        assert!(points.iter().all(|p| (p.x - 360.0).abs() < 1e-9), "a vertical scroll keeps x");
        // The same samples [`samples`] makes on the car screen's plan with its slop.
        let plain = samples(&plan(car, Point::new(360.0, 240.0), 0.0, 100.0).expect("plan"), carplay_slop());
        assert_eq!(
            played.iter().map(|s| (s.phase, s.delay)).collect::<Vec<_>>(),
            plain.iter().map(|s| (s.phase, s.delay)).collect::<Vec<_>>()
        );
    }

    #[test]
    fn a_carplay_scroll_maps_each_runtimes_car_screen() {
        // iOS 26's 800x480: the middle pixel is the middle of the unit square on both.
        for car in [Size::new(800.0, 480.0), Size::new(720.0, 480.0)] {
            let at = Point::new(car.width / 2.0, car.height / 2.0);
            let (_, played) = carplay(car, at, 60.0, 0.0).expect("plan");
            assert_eq!(played[0].point, Point::new(0.5, 0.5), "{car:?}");
            // dx > 0 scrolls right, so the finger runs left by the lead and the 60 px.
            let last = played.last().expect("lift").point;
            assert!((last.x * car.width - (at.x - 24.0 - 60.0)).abs() < 1e-9, "{car:?}: {last:?}");
        }
    }

    #[test]
    fn a_carplay_scroll_refuses_a_pixel_off_the_car_screen() {
        // On the phone's screen, but past the 720x480 car screen.
        let e = carplay(Size::new(720.0, 480.0), Point::new(750.0, 100.0), 0.0, 50.0).expect_err("off the car screen");
        assert!(e.contains("off the 720x480 screen"), "{e}");
        assert_eq!(carplay(Size::new(720.0, 480.0), Point::new(10.0, 10.0), 0.0, 0.0), Ok((0, Vec::new())));
    }

    #[test]
    fn the_android_slop_clears_the_touch_slop_as_android_rounds_it() {
        // ViewConfiguration's 8 dp, rounded: 21 px at 420 dpi, 16 at 320, 8 at 160, 28 at 560.
        for (dpi, touch_slop) in [(420.0, 21.0), (320.0, 16.0), (160.0, 8.0), (560.0, 28.0), (480.0, 24.0)] {
            let slop = android_slop(dpi / 160.0);
            assert!(slop >= touch_slop + 2.0, "{dpi} dpi: {slop}");
            assert!(slop <= touch_slop + 3.0, "{dpi} dpi: no more than the slop needs: {slop}");
        }
        for broken in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            assert_eq!(android_slop(broken), 0.0);
        }
    }

    /// How far iPadOS scrolls for `plan`: its events, and half of one more.
    fn moved(plan: &[WheelEvent]) -> (f64, f64) {
        let (x, y) = plan.iter().fold((0.0, 0.0), |(x, y), e| (x + e.dx, y + e.dy));
        (x + plan[1].dx / 2.0, y + plan[1].dy / 2.0)
    }

    #[test]
    fn a_short_wheel_is_not_half_as_far_again() {
        for (dy, events) in [(8.0, 1), (16.0, 1), (20.0, 2), (4_000.0, WHEEL_MAX_EVENTS)] {
            let plan = wheel(0.0, dy);
            assert_eq!(plan.iter().filter(|e| e.dy != 0.0).count(), events);
            assert!((moved(&plan).1 - dy).abs() < 1e-9, "{dy}");
        }
    }

    #[test]
    fn a_wheel_moves_the_whole_delta_then_rests_before_it_ends() {
        let plan = wheel(0.0, 100.0);
        assert_eq!(plan[0].phase, WheelPhase::MayBegin);
        assert_eq!(plan[1].phase, WheelPhase::Began);
        assert_eq!(plan.last().map(|e| e.phase), Some(WheelPhase::Ended));
        assert!((moved(&plan).1 - 100.0).abs() < 1e-9);
        assert!(plan.iter().all(|e| e.dy.abs() <= WHEEL_POINTS + 1e-9 && e.dx == 0.0));
        // The last moving event is followed by WHEEL_REST still ones and the end.
        let tail = &plan[plan.len() - WHEEL_REST - 1..];
        assert!(tail.iter().all(|e| e.dx == 0.0 && e.dy == 0.0));
        assert!(plan[1..].iter().all(|e| e.delay == WHEEL_STEP));
    }

    #[test]
    fn a_wheel_keeps_the_sign_and_both_axes() {
        let plan = wheel(-30.0, -60.0);
        let (x, y) = moved(&plan);
        assert!((x + 30.0).abs() < 1e-9 && (y + 60.0).abs() < 1e-9);
    }

    #[test]
    fn a_long_wheel_takes_longer_steps_not_more_events() {
        let plan = wheel(0.0, 10_000.0);
        let moving = plan.iter().filter(|e| e.dy != 0.0).count();
        assert_eq!(moving, WHEEL_MAX_EVENTS);
        assert!(WHEEL_STEP * plan.len() as u32 <= LONGEST);
    }

    #[test]
    fn a_tiny_or_broken_wheel_plans_nothing() {
        assert!(wheel(0.2, -0.3).is_empty());
        assert!(wheel(f64::NAN, 5.0).is_empty());
        assert!(wheel(0.0, f64::INFINITY).is_empty());
    }

    /// Sends `plan` through a fake that fails on event `fail_at`; what went out, in order.
    fn send_failing(plan: &[WheelEvent], fail_at: usize) -> (Result<(), WheelStopped<&'static str>>, Vec<WheelPhase>) {
        use std::cell::Cell;
        let now = Cell::new(Duration::ZERO);
        let (mut tried, mut out) = (0, Vec::new());
        let result = send_wheel(
            plan,
            || now.get(),
            |d| now.set(now.get() + d),
            |e| {
                tried += 1;
                if tried - 1 == fail_at {
                    return Err("builder returned nothing");
                }
                out.push(e.phase);
                Ok(())
            },
        );
        (result, out)
    }

    #[test]
    fn a_wheel_sends_every_event_in_order() {
        let plan = wheel(0.0, 100.0);
        let (result, out) = send_failing(&plan, usize::MAX);
        assert_eq!(result, Ok(()));
        assert_eq!(out, plan.iter().map(|e| e.phase).collect::<Vec<_>>());
    }

    #[test]
    fn a_wheel_that_fails_partway_still_ends_the_scroll() {
        let plan = wheel(0.0, 100.0);
        let (result, out) = send_failing(&plan, 3);
        assert_eq!(result, Err(WheelStopped { error: "builder returned nothing", sent: 3 }));
        assert_eq!(out[..3], [WheelPhase::MayBegin, WheelPhase::Began, WheelPhase::Changed]);
        assert_eq!(out[3..], [WheelPhase::Ended], "an end goes out after the failure");
    }

    #[test]
    fn a_wheel_that_fails_first_sends_nothing_more() {
        let (result, out) = send_failing(&wheel(0.0, 100.0), 0);
        assert_eq!(result, Err(WheelStopped { error: "builder returned nothing", sent: 0 }));
        assert!(out.is_empty(), "nothing went out, so there is nothing to end: {out:?}");
    }

    #[test]
    fn a_wheel_whose_end_fails_doesnt_send_it_twice() {
        let plan = wheel(0.0, 100.0);
        let last = plan.len() - 1;
        let (result, out) = send_failing(&plan, last);
        assert_eq!(result.map_err(|s| s.sent), Err(last));
        assert_eq!(out.len(), last);
        assert!(!out.contains(&WheelPhase::Ended));
    }
}
