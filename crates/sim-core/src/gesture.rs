//! Gesture planning: turns a high-level gesture into timed touch samples.

use std::time::Duration;

use crate::geometry::Point;

/// Phase of one touch sample.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Down,
    Move,
    Up,
}

/// Which devices have a touch held down by a `touch` call (#4207): an `up` with no `down` before
/// it is refused rather than sent to a device with nothing to lift.
#[derive(Debug, Default)]
pub struct TouchTracker(std::sync::Mutex<std::collections::BTreeSet<String>>);

impl TouchTracker {
    pub const fn new() -> Self {
        Self(std::sync::Mutex::new(std::collections::BTreeSet::new()))
    }

    /// Refuses an `up` on `device` with no `down` before it.
    pub fn check(&self, device: &str, phase: Phase) -> Result<(), String> {
        let down = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if phase == Phase::Up && !down.contains(device) {
            return Err(format!("`up` with no touch down on {device}: send `down` first (phases: down, move, up)"));
        }
        Ok(())
    }

    /// Records a sent sample: `down` holds the touch, `up` releases it.
    pub fn record(&self, device: &str, phase: Phase) {
        let mut down = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        match phase {
            Phase::Down => {
                down.insert(device.to_owned());
            }
            Phase::Up => {
                down.remove(device);
            }
            Phase::Move => {}
        }
    }
}

/// The screen edge a touch comes in from: what a system edge gesture needs (iOS: home or the app
/// switcher from the bottom, Notification Center from the top, Control Center from the top right,
/// the menu bar from the top of an iPad). A touch that merely starts at the edge pixel is an
/// ordinary touch to iOS; the edge is a flag on the contact, which Simulator.app sets when a drag
/// starts on the bezel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScreenEdge {
    Top,
    Left,
    Bottom,
    Right,
}

impl ScreenEdge {
    pub const NAMES: &'static str = "top, bottom, left, right";

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "top" => Self::Top,
            "left" => Self::Left,
            "bottom" => Self::Bottom,
            "right" => Self::Right,
            _ => return None,
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Top => "top",
            Self::Left => "left",
            Self::Bottom => "bottom",
            Self::Right => "right",
        }
    }

    /// The simulator HID's edge value (`IndigoHIDEdge`), which its touch builder turns into the
    /// contact's edge bits; SpringBoard logs the edge it recognized as top 1, left 2, bottom 4,
    /// right 8 (`UIRectEdge`) for 1, 2, 3 and 4.
    pub fn apple_edge(self) -> u32 {
        match self {
            Self::Top => 1,
            Self::Left => 2,
            Self::Bottom => 3,
            Self::Right => 4,
        }
    }
}

/// One touch sample: where, which phase, and how long to wait before sending it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sample {
    pub point: Point,
    pub phase: Phase,
    pub delay: Duration,
}

/// A tap: down, hold, up.
pub fn tap(at: Point, hold: Duration) -> Vec<Sample> {
    vec![Sample { point: at, phase: Phase::Down, delay: Duration::ZERO }, Sample { point: at, phase: Phase::Up, delay: hold }]
}

/// A straight swipe over `duration`, sampled every `step` (at least two moves so the system sees
/// motion). The finger lingers one step at the end so the gesture reads as a drag, not a flick,
/// only when `settle` is true.
pub fn swipe(from: Point, to: Point, duration: Duration, step: Duration, settle: bool) -> Vec<Sample> {
    let step = if step.is_zero() { Duration::from_millis(16) } else { step };
    let moves = ((duration.as_secs_f64() / step.as_secs_f64()).round() as usize).max(2);
    let delay = duration.div_f64(moves as f64);
    let mut out = Vec::with_capacity(moves + 3);
    out.push(Sample { point: from, phase: Phase::Down, delay: Duration::ZERO });
    for i in 1..=moves {
        out.push(Sample { point: from.lerp(to, i as f64 / moves as f64), phase: Phase::Move, delay });
    }
    if settle {
        out.push(Sample { point: to, phase: Phase::Move, delay: Duration::from_millis(150) });
    }
    out.push(Sample { point: to, phase: Phase::Up, delay });
    out
}

/// The way back of a swipe that returns to where it began in the same touch.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Return {
    /// How long the finger rests at the turn.
    pub pause: Duration,
    /// How long the way back takes.
    pub duration: Duration,
}

impl Return {
    pub const DEFAULT_PAUSE: Duration = Duration::from_millis(100);
    pub const MAX_PAUSE: Duration = Duration::from_secs(3);

    /// The way back of a swipe that takes `out`, at `speed` times its speed; the whole gesture stays
    /// within what one may run.
    pub fn plan(out: Duration, pause: Duration, speed: f64) -> Result<Return, String> {
        if pause > Self::MAX_PAUSE {
            return Err(format!("`return_pause_ms` is at most {}", Self::MAX_PAUSE.as_millis()));
        }
        if !(speed.is_finite() && speed > 0.0) {
            return Err(format!("`return_speed` is a number over 0 (2 comes back twice as fast), not {speed}"));
        }
        let most = crate::input::MAX_DURATION;
        let back = out.as_secs_f64() / speed;
        if out.as_secs_f64() + pause.as_secs_f64() + back > most.as_secs_f64() {
            return Err(format!("out, pause and back take over the {} s one gesture may run", most.as_secs()));
        }
        Ok(Return { pause, duration: Duration::from_secs_f64(back) })
    }
}

/// [`swipe`] from `from` to `to`, then back to `from` without lifting. `settle` holds the finger
/// where it lifts, back at `from`.
pub fn swipe_and_return(from: Point, to: Point, duration: Duration, back: Return, step: Duration, settle: bool) -> Vec<Sample> {
    let mut out = swipe(from, to, duration, step, false);
    out.pop();
    let mut home = swipe(to, from, back.duration, step, settle).split_off(1);
    if let Some(first) = home.first_mut() {
        first.delay += back.pause;
    }
    out.extend(home);
    out
}

/// How far in from its edge an edge swipe starts, in pixels, unless the call says.
pub const EDGE_INSET: f64 = 4.0;
pub const MAX_EDGE_INSET: f64 = 50.0;
/// How much of the screen an edge swipe crosses.
const EDGE_TRAVEL: f64 = 0.7;

/// A swipe inward from `edge` of a `width` by `height` screen: it starts `inset` pixels in, `at` (0
/// to 1) of the way along the edge, and crosses 70% of the screen.
pub fn edge_swipe(edge: ScreenEdge, (width, height): (f64, f64), inset: f64, at: f64) -> (Point, Point) {
    let (last_x, last_y) = (width - 1.0, height - 1.0);
    let point = |x: f64, y: f64| Point::new(x.round().clamp(0.0, last_x), y.round().clamp(0.0, last_y));
    let (x, y, far_x, far_y) = (at * width, at * height, inset + width * EDGE_TRAVEL, inset + height * EDGE_TRAVEL);
    match edge {
        ScreenEdge::Left => (point(inset, y), point(far_x, y)),
        ScreenEdge::Right => (point(last_x - inset, y), point(last_x - far_x, y)),
        ScreenEdge::Top => (point(x, inset), point(x, far_y)),
        ScreenEdge::Bottom => (point(x, last_y - inset), point(x, last_y - far_y)),
    }
}

/// How far apart planned gestures move the finger: a frame of a 60 Hz display.
pub const FRAME: Duration = Duration::from_millis(17);

/// How many moves, at most `step` apart, take the place of one that comes `delay` after the sample before it. A longer wait than
/// any planned move has (a drag's, [`DRAG_PATH_MOVE_INTERVAL_MS`]) is a hold, such as the long press before a drag, and stays one.
///
/// [`DRAG_PATH_MOVE_INTERVAL_MS`]: crate::multitouch::DRAG_PATH_MOVE_INTERVAL_MS
pub(crate) fn pieces(delay: Duration, step: Duration) -> u32 {
    // A plan's 60 Hz moves come a little late when they are stretched to end on time: often enough for a 60 Hz display.
    let often_enough = step >= FRAME && delay <= FRAME * 3 / 2;
    if step.is_zero() || often_enough || delay > Duration::from_millis(crate::multitouch::DRAG_PATH_MOVE_INTERVAL_MS) {
        return 1;
    }
    u32::try_from(delay.as_nanos().div_ceil(step.as_nanos())).unwrap_or(1).max(1)
}

/// `samples` for a display that draws a frame every `step`: more moves along the same path, in the same time. A plan's own moves
/// are a 60 Hz frame apart, a drag's 50 ms, and a drag is drawn no more often than the finger moves.
pub fn finer(samples: &[Sample], step: Duration) -> Vec<Sample> {
    let mut out: Vec<Sample> = Vec::with_capacity(samples.len());
    for s in samples {
        match out.last().map(|l| l.point) {
            Some(from) if s.phase == Phase::Move => {
                let n = pieces(s.delay, step);
                out.extend((1..=n).map(|i| Sample {
                    point: if i == n { s.point } else { from.lerp(s.point, f64::from(i) / f64::from(n)) },
                    phase: s.phase,
                    delay: s.delay / n,
                }));
            }
            _ => out.push(*s),
        }
    }
    out
}

/// Plays `delays` (each the wait before its step, as in [`Sample::delay`]) against absolute
/// deadlines measured from the start of the gesture: step `i` is due at the sum of the first
/// `i + 1` delays, however long the earlier sends and sleeps actually took. Sleeping each delay
/// in turn lets every send's cost and every oversleep (a timer's slack, a busy host) pile up on
/// the gesture; against deadlines a late step is sent at once and the next one still lands on
/// schedule. Steps are never skipped or merged, and the planned total is unchanged.
///
/// `elapsed` is the time since the gesture started and `sleep` waits that long; both are
/// injected, so a fake clock tests this on any host. `send` gets the step's index.
pub fn pace<E>(
    delays: &[Duration],
    mut elapsed: impl FnMut() -> Duration,
    mut sleep: impl FnMut(Duration),
    mut send: impl FnMut(usize) -> Result<(), E>,
) -> Result<(), E> {
    let mut due = Duration::ZERO;
    for (i, delay) in delays.iter().enumerate() {
        due += *delay;
        if let Some(wait) = due.checked_sub(elapsed()).filter(|w| !w.is_zero()) {
            sleep(wait);
        }
        send(i)?;
    }
    Ok(())
}

/// [`pace`] over a gesture plan: `send` gets each [`Sample`] at its deadline.
pub fn pace_samples<E>(
    samples: &[Sample],
    elapsed: impl FnMut() -> Duration,
    sleep: impl FnMut(Duration),
    mut send: impl FnMut(&Sample) -> Result<(), E>,
) -> Result<(), E> {
    let delays: Vec<Duration> = samples.iter().map(|s| s.delay).collect();
    pace(&delays, elapsed, sleep, |i| send(&samples[i]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn a_fast_display_gets_more_moves_on_the_same_path_in_the_same_time() {
        let (a, b) = (Point::new(0.0, 0.0), Point::new(300.0, 0.0));
        let mut plan = swipe(a, b, Duration::from_millis(306), FRAME, true);
        assert_eq!(finer(&plan, FRAME), plan, "60 Hz is unchanged");
        // A long press before the drag.
        plan[1].delay = Duration::from_millis(500);
        let fast = finer(&plan, Duration::from_millis(8));
        let took = |s: &[Sample]| s.iter().map(|s| s.delay).sum::<Duration>();
        assert!(took(&plan).abs_diff(took(&fast)) < Duration::from_micros(1));
        assert_eq!((fast[0], fast[1], fast.last()), (plan[0], plan[1], plan.last()), "the hold is still one wait");
        assert_eq!(fast.len(), 2 + 17 * 3 + 2, "each later 17 ms move in three; the settle and the lift stay");
        assert!(fast.windows(2).all(|w| w[1].point.x >= w[0].point.x) && plan.iter().all(|p| fast.iter().any(|f| f.point == p.point)));
    }

    #[test]
    fn an_up_needs_a_down_first_on_the_same_device() {
        let t = TouchTracker::new();
        let e = t.check("a", Phase::Up).expect_err("no down");
        assert!(e.contains("send `down` first"), "{e}");
        t.record("a", Phase::Down);
        assert!(t.check("b", Phase::Up).is_err(), "another device's down doesn't count");
        assert!(t.check("a", Phase::Move).is_ok() && t.check("a", Phase::Down).is_ok(), "neighboring phases are unchanged");
        assert!(t.check("a", Phase::Up).is_ok());
        t.record("a", Phase::Up);
        assert!(t.check("a", Phase::Up).is_err(), "the up released it");
    }

    #[test]
    fn tap_is_down_then_up() {
        let s = tap(Point::new(1.0, 2.0), Duration::from_millis(50));
        assert_eq!(s.len(), 2);
        assert_eq!((s[0].phase, s[1].phase), (Phase::Down, Phase::Up));
        assert_eq!(s[1].delay, Duration::from_millis(50));
    }

    #[test]
    fn swipe_reaches_the_end_and_takes_the_duration() {
        let s = swipe(Point::new(0.0, 0.0), Point::new(100.0, 0.0), Duration::from_millis(160), Duration::from_millis(16), false);
        assert_eq!(s.first().map(|x| x.phase), Some(Phase::Down));
        assert_eq!(s.last().map(|x| (x.phase, x.point)), Some((Phase::Up, Point::new(100.0, 0.0))));
        assert_eq!(s.iter().filter(|x| x.phase == Phase::Move).count(), 10);
        let total: Duration = s.iter().filter(|x| x.phase == Phase::Move).map(|x| x.delay).sum();
        assert_eq!(total, Duration::from_millis(160));
    }

    #[test]
    fn edges_parse_and_map_to_the_simulator_values() {
        for (name, edge, apple) in
            [("top", ScreenEdge::Top, 1), ("left", ScreenEdge::Left, 2), ("bottom", ScreenEdge::Bottom, 3), ("right", ScreenEdge::Right, 4)]
        {
            assert_eq!(ScreenEdge::parse(name), Some(edge));
            assert_eq!((edge.as_str(), edge.apple_edge()), (name, apple));
        }
        assert_eq!(ScreenEdge::parse("bezel"), None);
    }

    #[test]
    fn a_swipe_that_returns_is_one_touch_with_its_own_pause_and_speed() {
        let ms = Duration::from_millis;
        let (a, b) = (Point::new(100.0, 800.0), Point::new(100.0, 200.0));
        let back = Return::plan(ms(300), ms(250), 2.0).expect("plan");
        assert_eq!(back, Return { pause: ms(250), duration: ms(150) });
        let s = swipe_and_return(a, b, ms(300), back, ms(10), false);
        let of = |phase| s.iter().filter(|x| x.phase == phase).count();
        assert_eq!((of(Phase::Down), of(Phase::Up), s.first().map(|x| x.point), s.last().map(|x| x.point)), (1, 1, Some(a), Some(a)));
        let turn = s.iter().position(|x| x.point == b).expect("reaches the far end");
        let took = |part: &[Sample]| part.iter().map(|x| x.delay).sum::<Duration>().as_millis();
        assert_eq!(took(&s[..=turn]), 300);
        // The pause, the way back and the step before the lift.
        assert_eq!(took(&s[turn + 1..]), 250 + 150 + 10);
        assert!(s.windows(2).all(|w| w[0].point != w[1].point || w[1].phase == Phase::Up), "the pause is one wait: {s:?}");
        for (pause, speed, why) in [(3001, 1.0, "at most 3000"), (0, 0.0, "over 0"), (0, f64::NAN, "over 0"), (0, 0.001, "60 s")] {
            let e = Return::plan(ms(300), ms(pause), speed).expect_err(why);
            assert!(e.contains(why), "{e}");
        }
    }

    #[test]
    fn an_edge_swipe_starts_inside_its_edge_and_crosses_the_screen() {
        let of = |edge| edge_swipe(edge, (1000.0, 2000.0), EDGE_INSET, 0.5);
        assert_eq!(of(ScreenEdge::Left), (Point::new(4.0, 1000.0), Point::new(704.0, 1000.0)));
        assert_eq!(of(ScreenEdge::Right), (Point::new(995.0, 1000.0), Point::new(295.0, 1000.0)));
        assert_eq!(of(ScreenEdge::Top), (Point::new(500.0, 4.0), Point::new(500.0, 1404.0)));
        assert_eq!(of(ScreenEdge::Bottom), (Point::new(500.0, 1995.0), Point::new(500.0, 595.0)));
        // Every point is on the screen, however small it is.
        assert_eq!(edge_swipe(ScreenEdge::Left, (60.0, 60.0), 50.0, 1.0), (Point::new(50.0, 59.0), Point::new(59.0, 59.0)));
    }

    #[test]
    fn swipe_always_moves_at_least_twice() {
        let s = swipe(Point::default(), Point::new(1.0, 1.0), Duration::ZERO, Duration::ZERO, true);
        assert!(s.iter().filter(|x| x.phase == Phase::Move).count() >= 3);
    }

    /// A clock the test advances: `sleep` adds what it was asked (plus `slack`), `send` costs `cost`.
    fn run(samples: &[Sample], slack: Duration, cost: Duration) -> Vec<(Phase, Duration)> {
        let now = Cell::new(Duration::ZERO);
        let mut sent = Vec::new();
        pace_samples::<()>(
            samples,
            || now.get(),
            |d| now.set(now.get() + d + slack),
            |s| {
                sent.push((s.phase, now.get()));
                now.set(now.get() + cost);
                Ok(())
            },
        )
        .expect("sends");
        sent
    }

    #[test]
    fn pacing_keeps_the_planned_samples_and_total() {
        let s = swipe(Point::new(0.0, 0.0), Point::new(100.0, 0.0), Duration::from_millis(160), Duration::from_millis(16), true);
        let planned: Duration = s.iter().map(|x| x.delay).sum();
        assert_eq!(planned, Duration::from_millis(160 + 150 + 16));
        assert_eq!(s.len(), 1 + 10 + 1 + 1, "down, ten moves, the settle, up");
        let sent = run(&s, Duration::ZERO, Duration::ZERO);
        assert_eq!(sent.len(), s.len());
        assert_eq!(sent.last().map(|x| x.1), Some(planned), "the last sample lands on the planned total");
        let t = tap(Point::new(1.0, 1.0), Duration::from_millis(80));
        assert_eq!(run(&t, Duration::ZERO, Duration::ZERO), [(Phase::Down, Duration::ZERO), (Phase::Up, Duration::from_millis(80))]);
    }

    #[test]
    fn oversleeps_and_send_costs_do_not_accumulate() {
        let s = swipe(Point::new(0.0, 0.0), Point::new(100.0, 0.0), Duration::from_millis(160), Duration::from_millis(16), false);
        let planned: Duration = s.iter().map(|x| x.delay).sum();
        // Each sleep overshoots by 2 ms and each send takes 1 ms: relative sleeping drifts by
        // 3 ms a step; deadlines absorb it (a late sample goes out at once, then it catches up).
        let sent = run(&s, Duration::from_millis(2), Duration::from_millis(1));
        let last = sent.last().expect("sent").1;
        assert!(last <= planned + Duration::from_millis(3), "{last:?} vs {planned:?}");
        let drifting: Duration = s.iter().map(|x| x.delay + Duration::from_millis(3)).sum();
        assert!(last < drifting - Duration::from_millis(20), "relative sleeps would end at {drifting:?}");
    }

    #[test]
    fn late_steps_are_sent_without_sleeping() {
        let slept = Cell::new(0);
        let now = Cell::new(Duration::ZERO);
        let delays = [Duration::from_millis(10); 3];
        let mut sent = 0;
        pace::<()>(
            &delays,
            || now.get(),
            |d| {
                slept.set(slept.get() + 1);
                now.set(now.get() + d);
            },
            |_| {
                sent += 1;
                now.set(now.get() + Duration::from_millis(50)); // every send stalls past the next deadline
                Ok(())
            },
        )
        .expect("sends");
        assert_eq!((sent, slept.get()), (3, 1), "only the first deadline was in the future");
    }

    #[test]
    fn a_failed_send_stops_the_gesture() {
        let delays = [Duration::ZERO; 3];
        let mut n = 0;
        let r = pace(
            &delays,
            || Duration::ZERO,
            |_| {},
            |i| {
                n += 1;
                if i == 1 { Err("gone") } else { Ok(()) }
            },
        );
        assert_eq!((r, n), (Err("gone"), 2));
    }
}
