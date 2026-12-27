//! Multi-finger gestures and drag paths (#1176), planned as timed frames: a pinch (with an optional
//! turn along an arc), a 2–5 finger tap, long press or swipe, and one finger along a polyline with
//! holds, and a drag and drop (a long press, a drag, a pause on the target). Modeled on
//! AutoMobile's `pinchOn`, `multiTouch`, `dragPath` and `dragAndDrop`: their geometry, limits
//! and wording, so one of their calls maps onto one of these. Points are pixels of the screen the
//! caller names (`screen`); every finger stays on it.

use std::time::Duration;

use crate::geometry::{Point, Size};
use crate::gesture::{Phase, Sample};

/// Every finger at one instant: all go down, move and lift together.
#[derive(Clone, Debug, PartialEq)]
pub struct Frame {
    pub points: Vec<Point>,
    pub phase: Phase,
    /// The wait before this frame, as in [`Sample::delay`].
    pub delay: Duration,
}

/// The time between move frames of a pinch or a swipe, as `swipe`'s: just over the 16 ms
/// within which SimulatorKit's touch builder drops a move, for `SIMEE_HID_BUILDERS=1`.
pub const STEP: Duration = crate::gesture::FRAME;

/// Whether `p` is on a `screen`-sized screen (pixel `width - 1` is its last column).
fn on_screen(p: Point, screen: Size) -> bool {
    p.x.is_finite() && p.y.is_finite() && p.x >= 0.0 && p.y >= 0.0 && p.x <= screen.width - 1.0 && p.y <= screen.height - 1.0
}

fn off_screen(what: &str, p: Point, screen: Size) -> String {
    format!("{what} ({:.0}, {:.0}) is off the {:.0}x{:.0} screen", p.x, p.y, screen.width, screen.height)
}

/// The frames of fingers that go down at `from`, move together over `duration` in [`STEP`]s (at
/// least `min_moves`) along `at(fraction)`, and lift where they ended.
fn travel(at: impl Fn(f64) -> Vec<Point>, duration: Duration, min_moves: usize) -> Vec<Frame> {
    let moves = ((duration.as_secs_f64() / STEP.as_secs_f64()).round() as usize).max(2).max(min_moves);
    let delay = duration.div_f64(moves as f64);
    let mut out = Vec::with_capacity(moves + 2);
    out.push(Frame { points: at(0.0), phase: Phase::Down, delay: Duration::ZERO });
    for i in 1..=moves {
        out.push(Frame { points: at(i as f64 / moves as f64), phase: Phase::Move, delay });
    }
    out.push(Frame { points: at(1.0), phase: Phase::Up, delay });
    out
}

/// [`crate::gesture::finer`] over frames: every finger moves more often, on the same path in the same time.
pub fn finer(frames: &[Frame], step: Duration) -> Vec<Frame> {
    let mut out: Vec<Frame> = Vec::with_capacity(frames.len());
    for f in frames {
        let from = out.last().map(|l| l.points.clone()).filter(|from| f.phase == Phase::Move && from.len() == f.points.len());
        let Some(from) = from else {
            out.push(f.clone());
            continue;
        };
        let n = crate::gesture::pieces(f.delay, step);
        out.extend((1..=n).map(|i| {
            let t = f64::from(i) / f64::from(n);
            let points = if i == n { f.points.clone() } else { from.iter().zip(&f.points).map(|(a, b)| a.lerp(*b, t)).collect() };
            Frame { points, phase: f.phase, delay: f.delay / n }
        }));
    }
    out
}

/// [`crate::gesture::pace`] over frames: `send` gets each [`Frame`] at its deadline from the first.
pub fn pace_frames<E>(
    frames: &[Frame],
    elapsed: impl FnMut() -> Duration,
    sleep: impl FnMut(Duration),
    mut send: impl FnMut(&Frame) -> Result<(), E>,
) -> Result<(), E> {
    let delays: Vec<Duration> = frames.iter().map(|f| f.delay).collect();
    crate::gesture::pace(&delays, elapsed, sleep, |i| send(&frames[i]))
}

// ---- pinch ----------------------------------------------------------------------------------

pub const PINCH_DURATION_MIN_MS: u64 = 1;
pub const PINCH_DURATION_MAX_MS: u64 = 10_000;
pub const PINCH_DEFAULT_DURATION_MS: u64 = 300;
/// The largest turn: the arc is followed in 10° segments, at most 36 of them.
pub const PINCH_MAX_ROTATION_DEGREES: f64 = 360.0;
pub const PINCH_MIN_DISTANCE: f64 = 10.0;
/// The fingers end at most this fraction of the screen's smaller side apart.
pub const PINCH_MAX_DISTANCE_RATIO: f64 = 0.9;
const PINCH_SEGMENT_DEGREES: f64 = 10.0;
const PINCH_MAX_SEGMENTS: usize = 36;

/// `in` brings the fingers together (zoom out), `out` spreads them (zoom in).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PinchDirection {
    In,
    Out,
}

impl PinchDirection {
    pub fn parse(s: &str) -> Result<Self, String> {
        match s {
            "in" => Ok(Self::In),
            "out" => Ok(Self::Out),
            other => Err(format!("unknown pinch direction `{other}` (in, out)")),
        }
    }
}

/// What a caller asks of a pinch. `center` defaults to the screen's.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PinchRequest {
    pub center: Option<Point>,
    pub direction: Option<PinchDirection>,
    pub distance_start: Option<f64>,
    pub distance_end: Option<f64>,
    pub scale: Option<f64>,
    pub rotation_degrees: Option<f64>,
    pub duration_ms: Option<u64>,
}

/// A planned pinch: two fingers opposite each other through `center`, starting on the horizontal
/// axis `distance_start` apart and ending `distance_end` apart on the axis turned by
/// `rotation_degrees` (clockwise on screen, y down). The radius and the angle change linearly, so
/// a pure turn keeps its distance and a turning pinch traces a spiral.
#[derive(Clone, Debug, PartialEq)]
pub struct Pinch {
    pub center: Point,
    pub distance_start: f64,
    pub distance_end: f64,
    pub rotation_degrees: f64,
    pub duration: Duration,
}

impl Pinch {
    pub fn scale(&self) -> f64 {
        self.distance_end / self.distance_start
    }

    /// Both fingers after `fraction` (0..=1) of the gesture: the first at the axis angle, the
    /// second opposite.
    pub fn fingers_at(&self, fraction: f64) -> [Point; 2] {
        let radius = (self.distance_start + (self.distance_end - self.distance_start) * fraction) / 2.0;
        let angle = self.rotation_degrees.to_radians() * fraction;
        let (dx, dy) = (radius * angle.cos(), radius * angle.sin());
        [Point::new(self.center.x + dx, self.center.y + dy), Point::new(self.center.x - dx, self.center.y - dy)]
    }

    /// The straight segments a turning pinch's arc needs at least: one per 10°, at most 36.
    pub fn segments(&self) -> usize {
        let degrees = self.rotation_degrees.abs();
        if degrees == 0.0 { 1 } else { ((degrees / PINCH_SEGMENT_DEGREES).ceil() as usize).clamp(1, PINCH_MAX_SEGMENTS) }
    }

    pub fn frames(&self) -> Vec<Frame> {
        travel(|f| self.fingers_at(f).to_vec(), self.duration, self.segments())
    }
}

/// Plans a pinch on a `screen`-sized screen, as AutoMobile's `pinchOn` resolves one: distances
/// from `scale` (a start of a quarter of the smaller side when neither distance is given), or the
/// direction's defaults (0.2 to 0.6 of the smaller side, or back), nudged to the direction, then
/// kept from `max(10, 0.1 × side)` to `0.9 × side`. Refused when a finger would leave the screen.
pub fn plan_pinch(req: &PinchRequest, screen: Size) -> Result<Pinch, String> {
    let duration_ms = req.duration_ms.unwrap_or(PINCH_DEFAULT_DURATION_MS);
    if !(PINCH_DURATION_MIN_MS..=PINCH_DURATION_MAX_MS).contains(&duration_ms) {
        return Err(format!("pinch duration_ms must be an integer from {PINCH_DURATION_MIN_MS} to {PINCH_DURATION_MAX_MS} ms"));
    }
    let rotation = req.rotation_degrees.unwrap_or(0.0);
    if !rotation.is_finite() || rotation.abs() > PINCH_MAX_ROTATION_DEGREES {
        return Err(format!(
            "pinch rotation_degrees must be a finite number from -{PINCH_MAX_ROTATION_DEGREES} to {PINCH_MAX_ROTATION_DEGREES}"
        ));
    }
    for (name, v) in [("scale", req.scale), ("distance_start", req.distance_start), ("distance_end", req.distance_end)] {
        if v.is_some_and(|v| !(v.is_finite() && v > 0.0)) {
            return Err(format!("{name} must be greater than 0"));
        }
    }
    if req.direction.is_none() && req.scale.is_none() && (req.distance_start.is_none() || req.distance_end.is_none()) {
        return Err("pinch needs direction (in|out), scale, or both distance_start and distance_end".into());
    }
    let side = screen.width.min(screen.height);
    let need = (PINCH_MIN_DISTANCE / PINCH_MAX_DISTANCE_RATIO).ceil();
    if side.is_nan() || side < need {
        return Err(format!("the screen's smaller side, {side:.0} px, is under the {need:.0} px a pinch needs"));
    }
    let center = req.center.unwrap_or(Point::new((screen.width / 2.0).round(), (screen.height / 2.0).round()));
    if !on_screen(center, screen) {
        return Err(off_screen("the pinch's center", center, screen));
    }
    let max = side * PINCH_MAX_DISTANCE_RATIO;
    // AutoMobile's rule (`PinchOn.ts` resolveDistances: `Math.max(PINCH_MIN_DISTANCE_PX, minDimension * 0.1)`;
    // `PinchGeometry.kt` takes distances already resolved): 10 px, or a tenth of the side when larger.
    let min = PINCH_MIN_DISTANCE.max(side * 0.1);
    let (mut start, mut end) = (req.distance_start, req.distance_end);
    if let Some(scale) = req.scale {
        match (start, end) {
            (None, Some(e)) => start = Some(e / scale),
            (Some(s), None) => end = Some(s * scale),
            (None, None) => {
                start = Some(side * 0.25);
                end = Some(side * 0.25 * scale);
            }
            (Some(_), Some(_)) => {}
        }
    }
    let out = req.direction != Some(PinchDirection::In);
    let mut start = start.unwrap_or(side * if out { 0.2 } else { 0.6 });
    let mut end = end.unwrap_or(side * if out { 0.6 } else { 0.2 });
    // A pure turn (equal distances) stays one: a nudge would make it a 1.5x zoom.
    if start != end {
        match req.direction {
            Some(PinchDirection::Out) if end <= start => end = max.min(start * 1.5),
            Some(PinchDirection::In) if start <= end => start = max.min(end * 1.5),
            _ => {}
        }
    }
    let pinch = Pinch {
        center,
        distance_start: start.clamp(min, max),
        distance_end: end.clamp(min, max),
        rotation_degrees: rotation,
        duration: Duration::from_millis(duration_ms),
    };
    if let Some(p) = pinch.frames().iter().flat_map(|f| f.points.iter().copied()).find(|p| !on_screen(*p, screen)) {
        return Err(format!("{}; move the center inward or pinch smaller", off_screen("a pinch finger", p, screen)));
    }
    Ok(pinch)
}

// ---- multi-finger tap, long press and swipe ------------------------------------------------

pub const MULTI_TOUCH_MIN_FINGERS: u32 = 2;
pub const MULTI_TOUCH_MAX_FINGERS: u32 = 5;
pub const MULTI_TOUCH_DEFAULT_FINGERS: u32 = 2;
/// The longest long press or swipe (AutoMobile's 5 s request less its 2 s headroom).
pub const MULTI_TOUCH_DURATION_MAX_MS: u64 = 3_000;
pub const MULTI_TOUCH_TAP_MS: u64 = 50;
pub const MULTI_TOUCH_LONG_PRESS_MIN_MS: u64 = 500;
pub const MULTI_TOUCH_LONG_PRESS_DEFAULT_MS: u64 = 1_000;
pub const MULTI_TOUCH_SWIPE_DEFAULT_MS: u64 = 300;
pub const MULTI_TOUCH_SPACING_MIN: f64 = 10.0;
pub const MULTI_TOUCH_SPACING_MAX: f64 = 400.0;
/// A swipe's default travel, as a fraction of the screen along it.
pub const MULTI_TOUCH_SWIPE_TRAVEL: f64 = 0.3;
/// A swipe the screen's edge squeezes under this is refused rather than sent.
pub const MULTI_TOUCH_MIN_TRAVEL: f64 = 20.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MultiAction {
    Tap,
    LongPress,
    Swipe,
}

impl MultiAction {
    /// `long_press`, or AutoMobile's `longPress`.
    pub fn parse(s: &str) -> Result<Self, String> {
        match s {
            "tap" => Ok(Self::Tap),
            "long_press" | "longPress" => Ok(Self::LongPress),
            "swipe" => Ok(Self::Swipe),
            other => Err(format!("unknown multi_touch action `{other}` (tap, long_press, swipe)")),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Tap => "tap",
            Self::LongPress => "long_press",
            Self::Swipe => "swipe",
        }
    }

    fn default_ms(self) -> u64 {
        match self {
            Self::Tap => MULTI_TOUCH_TAP_MS,
            Self::LongPress => MULTI_TOUCH_LONG_PRESS_DEFAULT_MS,
            Self::Swipe => MULTI_TOUCH_SWIPE_DEFAULT_MS,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SwipeDirection {
    Up,
    Down,
    Left,
    Right,
}

impl SwipeDirection {
    pub fn parse(s: &str) -> Result<Self, String> {
        match s {
            "up" => Ok(Self::Up),
            "down" => Ok(Self::Down),
            "left" => Ok(Self::Left),
            "right" => Ok(Self::Right),
            other => Err(format!("unknown direction `{other}` (up, down, left, right)")),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Up => "up",
            Self::Down => "down",
            Self::Left => "left",
            Self::Right => "right",
        }
    }
}

/// What a caller asks of a multi-finger gesture. `center` defaults to the screen's.
#[derive(Clone, Debug, PartialEq)]
pub struct MultiTouchRequest {
    pub center: Option<Point>,
    pub action: MultiAction,
    pub fingers: Option<u32>,
    pub direction: Option<SwipeDirection>,
    pub distance: Option<f64>,
    pub finger_spacing: Option<f64>,
    pub duration_ms: Option<u64>,
}

/// A planned multi-finger gesture: every finger's down point in a row, left to right, and the
/// offset all of them travel (zero but for a swipe).
#[derive(Clone, Debug, PartialEq)]
pub struct MultiTouch {
    pub action: MultiAction,
    pub points: Vec<Point>,
    pub finger_spacing: f64,
    pub offset: Point,
    pub duration: Duration,
    /// Set when a swipe's travel was shortened to keep every finger on the screen.
    pub warning: Option<String>,
}

impl MultiTouch {
    pub fn frames(&self) -> Vec<Frame> {
        if self.action != MultiAction::Swipe {
            return vec![
                Frame { points: self.points.clone(), phase: Phase::Down, delay: Duration::ZERO },
                Frame { points: self.points.clone(), phase: Phase::Up, delay: self.duration },
            ];
        }
        let shifted = |f: f64| self.points.iter().map(|p| Point::new(p.x + self.offset.x * f, p.y + self.offset.y * f)).collect();
        travel(shifted, self.duration, 2)
    }
}

/// Plans a multi-finger gesture on a `screen`-sized screen as AutoMobile's `multiTouch` does: the
/// fingers in one row `finger_spacing` apart (default a tenth of the width, 40–160 px) centered on
/// `center`, the row shifted to stay on the screen; a swipe's travel (default 0.3 of the screen
/// along it) shortened to the room left, refused under 20 px.
pub fn plan_multi_touch(req: &MultiTouchRequest, screen: Size) -> Result<MultiTouch, String> {
    let fingers = req.fingers.unwrap_or(MULTI_TOUCH_DEFAULT_FINGERS);
    if !(MULTI_TOUCH_MIN_FINGERS..=MULTI_TOUCH_MAX_FINGERS).contains(&fingers) {
        return Err(format!(
            "fingers must be an integer from {MULTI_TOUCH_MIN_FINGERS} to {MULTI_TOUCH_MAX_FINGERS}; use tap or swipe for one finger"
        ));
    }
    let action = req.action;
    if action == MultiAction::Swipe && req.direction.is_none() {
        return Err("direction is required for action swipe".into());
    }
    if action != MultiAction::Swipe && (req.direction.is_some() || req.distance.is_some()) {
        return Err("direction and distance are only valid with action swipe".into());
    }
    if let Some(ms) = req.duration_ms {
        if action == MultiAction::Tap {
            return Err("duration_ms is not valid with action tap; use long_press to hold".into());
        }
        let min = if action == MultiAction::LongPress { MULTI_TOUCH_LONG_PRESS_MIN_MS } else { 1 };
        if !(min..=MULTI_TOUCH_DURATION_MAX_MS).contains(&ms) {
            return Err(format!("duration_ms must be an integer from {min} to {MULTI_TOUCH_DURATION_MAX_MS} ms for {}", action.name()));
        }
    }
    if req.distance.is_some_and(|d| !(d.is_finite() && d > 0.0)) {
        return Err("distance must be a positive finite number of px".into());
    }
    if req.finger_spacing.is_some_and(|s| !(s.is_finite() && (MULTI_TOUCH_SPACING_MIN..=MULTI_TOUCH_SPACING_MAX).contains(&s))) {
        return Err(format!("finger_spacing must be {MULTI_TOUCH_SPACING_MIN}-{MULTI_TOUCH_SPACING_MAX} px"));
    }
    let center = req.center.unwrap_or(Point::new((screen.width / 2.0).round(), (screen.height / 2.0).round()));
    if !on_screen(center, screen) {
        return Err(off_screen("the gesture's center", center, screen));
    }
    let spacing = req.finger_spacing.unwrap_or_else(|| (screen.width * 0.1).clamp(40.0, 160.0)).round();
    let row = f64::from(fingers - 1) * spacing;
    let (max_x, max_y) = (screen.width - 1.0, screen.height - 1.0);
    if row > max_x {
        return Err(format!(
            "{fingers} fingers at {spacing:.0} px spacing need {row:.0} px but the screen is {:.0} px wide; reduce fingers or finger_spacing",
            screen.width
        ));
    }
    let first_x = (center.x - row / 2.0).round().clamp(0.0, max_x - row);
    let y = center.y.round();
    let points: Vec<Point> = (0..fingers).map(|i| Point::new(first_x + f64::from(i) * spacing, y)).collect();
    let duration = Duration::from_millis(req.duration_ms.unwrap_or(action.default_ms()));
    let mut plan = MultiTouch { action, points, finger_spacing: spacing, offset: Point::default(), duration, warning: None };
    let Some(direction) = req.direction else { return Ok(plan) };
    let (first, last) = (plan.points[0], plan.points[plan.points.len() - 1]);
    let (room, along) = match direction {
        SwipeDirection::Right => (max_x - last.x, max_x),
        SwipeDirection::Left => (first.x, max_x),
        SwipeDirection::Down => (max_y - first.y, max_y),
        SwipeDirection::Up => (first.y, max_y),
    };
    let requested = req.distance.unwrap_or(along * MULTI_TOUCH_SWIPE_TRAVEL).round();
    let travel = requested.min(room);
    if travel < 1.0 || (travel < requested && travel < MULTI_TOUCH_MIN_TRAVEL) {
        return Err(format!(
            "only {:.0} px remain {}ward of the fingers; start the swipe farther from that edge",
            room.max(0.0),
            direction.name()
        ));
    }
    plan.offset = match direction {
        SwipeDirection::Right => Point::new(travel, 0.0),
        SwipeDirection::Left => Point::new(-travel, 0.0),
        SwipeDirection::Down => Point::new(0.0, travel),
        SwipeDirection::Up => Point::new(0.0, -travel),
    };
    if travel < requested {
        plan.warning = Some(format!("swipe distance clamped from {requested:.0} to {travel:.0} px to keep every finger on screen"));
    }
    Ok(plan)
}

// ---- drag path ------------------------------------------------------------------------------

pub const DRAG_PATH_MIN_POINTS: usize = 2;
pub const DRAG_PATH_MAX_POINTS: usize = 100;
/// A segment's travel time when its point gives none.
pub const DRAG_PATH_DEFAULT_SEGMENT_MS: u64 = 200;
pub const DRAG_PATH_SEGMENT_MAX_MS: u64 = 5_000;
pub const DRAG_PATH_HOLD_MAX_MS: u64 = 3_000;
/// The longest the finger stays down: hold, travel and release hold.
pub const DRAG_PATH_MAX_TOTAL_MS: u64 = 20_000;
/// Moves along a segment are at most this far apart.
pub const DRAG_PATH_MOVE_INTERVAL_MS: u64 = 50;

/// One vertex of a drag path: where, and how long the travel from the previous one takes
/// (ignored on the first).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DragPoint {
    pub at: Point,
    pub duration_ms: Option<u64>,
}

/// Plans one finger along `points` on a `screen`-sized screen: down at the first, held `hold_ms`,
/// along each segment in moves at most 50 ms apart ending on its vertex, held `release_hold_ms`
/// at the last, then lifted. The samples' delays add up to the finger's time down.
pub fn plan_drag_path(points: &[DragPoint], hold_ms: u64, release_hold_ms: u64, screen: Size) -> Result<Vec<Sample>, String> {
    if !(DRAG_PATH_MIN_POINTS..=DRAG_PATH_MAX_POINTS).contains(&points.len()) {
        return Err(format!("drag_path needs {DRAG_PATH_MIN_POINTS} to {DRAG_PATH_MAX_POINTS} points, got {}", points.len()));
    }
    for (name, ms) in [("hold_ms", hold_ms), ("release_hold_ms", release_hold_ms)] {
        if ms > DRAG_PATH_HOLD_MAX_MS {
            return Err(format!("{name} must be from 0 to {DRAG_PATH_HOLD_MAX_MS} ms"));
        }
    }
    let mut travel = 0u64;
    for (i, p) in points.iter().enumerate() {
        if !on_screen(p.at, screen) {
            return Err(off_screen(&format!("points[{i}]"), p.at, screen));
        }
        let ms = p.duration_ms.unwrap_or(DRAG_PATH_DEFAULT_SEGMENT_MS);
        if i > 0 && !(1..=DRAG_PATH_SEGMENT_MAX_MS).contains(&ms) {
            return Err(format!("points[{i}].duration_ms must be from 1 to {DRAG_PATH_SEGMENT_MAX_MS} ms"));
        }
        if i > 0 {
            travel += ms;
        }
    }
    let total = hold_ms + travel + release_hold_ms;
    if total > DRAG_PATH_MAX_TOTAL_MS {
        return Err(format!(
            "drag_path total duration {total} ms exceeds the {DRAG_PATH_MAX_TOTAL_MS} ms limit; shorten the segments or holds. No input was sent."
        ));
    }
    let ms = Duration::from_millis;
    let mut out = vec![Sample { point: points[0].at, phase: Phase::Down, delay: Duration::ZERO }];
    // The wait carried into the next sample: the start's hold, then each move's share.
    let mut wait = ms(hold_ms);
    for pair in points.windows(2) {
        let (from, to) = (pair[0].at, pair[1].at);
        let duration = pair[1].duration_ms.unwrap_or(DRAG_PATH_DEFAULT_SEGMENT_MS);
        let frames = duration.div_ceil(DRAG_PATH_MOVE_INTERVAL_MS).max(1);
        let mut sent = 0;
        for frame in 1..=frames {
            // Each move at its rounded offset into the segment, so the segment takes its duration.
            let at = (duration * frame).div_ceil(frames).min(duration);
            let point = if frame == frames { to } else { from.lerp(to, frame as f64 / frames as f64) };
            out.push(Sample { point, phase: Phase::Move, delay: wait + ms(at - sent) });
            (wait, sent) = (Duration::ZERO, at);
        }
    }
    let last = points[points.len() - 1].at;
    out.push(Sample { point: last, phase: Phase::Up, delay: ms(release_hold_ms) });
    Ok(out)
}

// ---- drag and drop --------------------------------------------------------------------------

/// The press before the drag: AutoMobile's `dragAndDrop` range. Its 600 ms floor clears both
/// platforms' long press that starts a drag: Android's `ViewConfiguration` long-press timeout
/// (400-500 ms) and iOS's `UIDragInteraction` lift (about 500 ms).
pub const DRAG_AND_DROP_HOLD_MIN_MS: u64 = 600;
pub const DRAG_AND_DROP_HOLD_MAX_MS: u64 = 3_000;
pub const DRAG_AND_DROP_DEFAULT_HOLD_MS: u64 = 600;
/// The drag from the press to the target.
pub const DRAG_AND_DROP_DURATION_MIN_MS: u64 = 300;
pub const DRAG_AND_DROP_DURATION_MAX_MS: u64 = 2_000;
pub const DRAG_AND_DROP_DEFAULT_DURATION_MS: u64 = 500;
/// The pause on the target before the release, so the drop target registers the hover.
pub const DRAG_AND_DROP_RELEASE_HOLD_MIN_MS: u64 = 100;
pub const DRAG_AND_DROP_RELEASE_HOLD_MAX_MS: u64 = 3_000;
pub const DRAG_AND_DROP_DEFAULT_RELEASE_HOLD_MS: u64 = 200;
/// The longest a drag and drop keeps the finger down: every phase at its maximum.
pub const DRAG_AND_DROP_MAX_TOTAL_MS: u64 = DRAG_AND_DROP_HOLD_MAX_MS + DRAG_AND_DROP_DURATION_MAX_MS + DRAG_AND_DROP_RELEASE_HOLD_MAX_MS;

/// A drag and drop's request: the press and the target, and each phase's time (`None` takes the
/// default).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DragAndDropRequest {
    pub from: Point,
    pub to: Point,
    pub hold_ms: Option<u64>,
    pub duration_ms: Option<u64>,
    pub release_hold_ms: Option<u64>,
}

/// A planned drag and drop: each phase's time after defaults, the distance, and the samples.
#[derive(Clone, Debug, PartialEq)]
pub struct DragAndDrop {
    pub hold_ms: u64,
    pub duration_ms: u64,
    pub release_hold_ms: u64,
    pub distance: f64,
    pub samples: Vec<Sample>,
}

/// Plans a drag and drop on a `screen`-sized screen as a two-point drag path: down at `from`, held
/// long enough for the platform's long press to pick the item up, moved to `to` in moves at most
/// 50 ms apart, held on the target, then lifted there.
pub fn plan_drag_and_drop(req: &DragAndDropRequest, screen: Size) -> Result<DragAndDrop, String> {
    for (name, p) in [("from", req.from), ("to", req.to)] {
        if !on_screen(p, screen) {
            return Err(off_screen(name, p, screen));
        }
    }
    let distance = (req.to.x - req.from.x).hypot(req.to.y - req.from.y);
    if distance < 1.0 {
        return Err(format!(
            "from and to are {distance:.1} px apart; a drag and drop needs a target at least 1 px away (use a long press to press in place)"
        ));
    }
    let phase = |name: &str, ms: Option<u64>, default: u64, min: u64, max: u64| {
        let ms = ms.unwrap_or(default);
        if (min..=max).contains(&ms) { Ok(ms) } else { Err(format!("{name} must be from {min} to {max} ms, got {ms}")) }
    };
    let hold_ms = phase("hold_ms", req.hold_ms, DRAG_AND_DROP_DEFAULT_HOLD_MS, DRAG_AND_DROP_HOLD_MIN_MS, DRAG_AND_DROP_HOLD_MAX_MS)?;
    let duration_ms = phase(
        "duration_ms",
        req.duration_ms,
        DRAG_AND_DROP_DEFAULT_DURATION_MS,
        DRAG_AND_DROP_DURATION_MIN_MS,
        DRAG_AND_DROP_DURATION_MAX_MS,
    )?;
    let release_hold_ms = phase(
        "release_hold_ms",
        req.release_hold_ms,
        DRAG_AND_DROP_DEFAULT_RELEASE_HOLD_MS,
        DRAG_AND_DROP_RELEASE_HOLD_MIN_MS,
        DRAG_AND_DROP_RELEASE_HOLD_MAX_MS,
    )?;
    let points = [DragPoint { at: req.from, duration_ms: None }, DragPoint { at: req.to, duration_ms: Some(duration_ms) }];
    let samples = plan_drag_path(&points, hold_ms, release_hold_ms, screen)?;
    Ok(DragAndDrop { hold_ms, duration_ms, release_hold_ms, distance, samples })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    const PHONE: Size = Size::new(1080.0, 2400.0);

    fn close(a: Point, b: Point) -> bool {
        (a.x - b.x).abs() < 1e-6 && (a.y - b.y).abs() < 1e-6
    }

    fn total(frames: &[Frame]) -> Duration {
        frames.iter().map(|f| f.delay).sum()
    }

    fn pinch(req: PinchRequest) -> Result<Pinch, String> {
        plan_pinch(&req, PHONE)
    }

    #[test]
    fn a_fast_display_gets_more_moves_of_every_finger() {
        let at = |t: f64| vec![Point::new(100.0 - 50.0 * t, 0.0), Point::new(200.0 + 50.0 * t, 0.0)];
        let plan = travel(at, Duration::from_millis(340), 0);
        assert_eq!(finer(&plan, STEP), plan, "60 Hz is unchanged");
        let fast = finer(&plan, Duration::from_millis(8));
        assert_eq!((plan.len(), fast.len()), (22, 62));
        assert!(fast.windows(2).all(|w| w[1].points[0].x <= w[0].points[0].x && w[1].points[1].x >= w[0].points[1].x));
        assert_eq!((&fast[3].points, &fast[60].points), (&plan[1].points, &plan[20].points));
        let took = |s: &[Frame]| s.iter().map(|s| s.delay).sum::<Duration>();
        assert!(took(&plan).abs_diff(took(&fast)) < Duration::from_micros(1));
    }

    #[test]
    fn a_display_gets_a_drags_moves_every_frame_and_its_hold_whole() {
        let req = DragAndDropRequest {
            from: Point::new(360.0, 900.0),
            to: Point::new(360.0, 500.0),
            hold_ms: None,
            duration_ms: Some(2000),
            release_hold_ms: None,
        };
        let plan = plan_drag_and_drop(&req, PHONE).expect("a plan").samples;
        for step in [STEP, Duration::from_millis(8)] {
            let fast = crate::gesture::finer(&plan, step);
            assert_eq!(fast[..2], plan[..2], "the long press, then the first move");
            assert!(fast[2..fast.len() - 1].iter().all(|s| s.phase == Phase::Move && s.delay <= step), "{fast:?}");
            assert!(plan.iter().all(|p| fast.iter().any(|f| f.point == p.point)), "through every point of the plan");
            assert_eq!(fast.last(), plan.last(), "held on the target before the lift");
            let took = |s: &[Sample]| s.iter().map(|s| s.delay).sum::<Duration>();
            assert!(took(&plan).abs_diff(took(&fast)) < Duration::from_micros(1));
        }
    }

    #[test]
    fn a_pinch_starts_on_the_horizontal_axis_and_ends_turned() {
        let p = pinch(PinchRequest {
            center: Some(Point::new(500.0, 1000.0)),
            distance_start: Some(200.0),
            distance_end: Some(400.0),
            rotation_degrees: Some(90.0),
            ..Default::default()
        })
        .expect("plan");
        let frames = p.frames();
        let (down, up) = (&frames[0], &frames[frames.len() - 1]);
        assert_eq!((down.phase, up.phase), (Phase::Down, Phase::Up));
        assert!(close(down.points[0], Point::new(600.0, 1000.0)) && close(down.points[1], Point::new(400.0, 1000.0)), "{down:?}");
        // 90° clockwise on a y-down screen: finger one ends below the center, 200 px out.
        assert!(close(up.points[0], Point::new(500.0, 1200.0)) && close(up.points[1], Point::new(500.0, 800.0)), "{up:?}");
        // Halfway: 45° and the mean radius, 150 px.
        let [a, _] = p.fingers_at(0.5);
        let r = 150.0 / std::f64::consts::SQRT_2;
        assert!(close(a, Point::new(500.0 + r, 1000.0 + r)), "{a:?}");
        assert_eq!(p.scale(), 2.0);
    }

    #[test]
    fn a_pure_turn_keeps_its_distance_along_the_arc() {
        let p = pinch(PinchRequest { scale: Some(1.0), rotation_degrees: Some(-180.0), ..Default::default() }).expect("plan");
        assert_eq!(p.center, Point::new(540.0, 1200.0), "the screen's center by default");
        assert_eq!((p.distance_start, p.distance_end), (270.0, 270.0), "a quarter of the smaller side, unnudged");
        for f in p.frames() {
            let d = ((f.points[0].x - f.points[1].x).powi(2) + (f.points[0].y - f.points[1].y).powi(2)).sqrt();
            assert!((d - 270.0).abs() < 1e-6, "a chord would pass closer: {d}");
        }
        // -180°: finger one ends where finger two started.
        let frames = p.frames();
        assert!(close(frames.last().expect("up").points[0], Point::new(405.0, 1200.0)));
        assert_eq!(p.segments(), 18);
        assert!(frames.len() >= 18 + 2, "at least one move per 10°");
    }

    #[test]
    fn pinch_distances_follow_scale_direction_and_limits() {
        let p = pinch(PinchRequest { direction: Some(PinchDirection::Out), ..Default::default() }).expect("out");
        assert_eq!((p.distance_start, p.distance_end), (216.0, 648.0), "0.2 then 0.6 of 1080");
        let p = pinch(PinchRequest { direction: Some(PinchDirection::In), ..Default::default() }).expect("in");
        assert_eq!((p.distance_start, p.distance_end), (648.0, 216.0));
        let p = pinch(PinchRequest { distance_start: Some(100.0), scale: Some(3.0), ..Default::default() }).expect("scale");
        assert_eq!((p.distance_start, p.distance_end), (108.0, 300.0), "raised to a tenth of the side");
        // Direction out with distances that close: the end is nudged to 1.5x the start.
        let p = pinch(PinchRequest {
            direction: Some(PinchDirection::Out),
            distance_start: Some(400.0),
            distance_end: Some(300.0),
            ..Default::default()
        })
        .expect("nudged");
        assert_eq!((p.distance_start, p.distance_end), (400.0, 600.0));
        // At most 0.9 of the smaller side, at least 10 px.
        let p = pinch(PinchRequest { distance_start: Some(5000.0), distance_end: Some(1.0), ..Default::default() }).expect("clamped");
        assert_eq!((p.distance_start, p.distance_end), (972.0, 108.0));
        let small =
            plan_pinch(&PinchRequest { distance_start: Some(1.0), distance_end: Some(1.0), ..Default::default() }, Size::new(50.0, 50.0))
                .expect("small screen");
        assert_eq!(small.distance_start, 10.0);
    }

    #[test]
    fn pinch_timing_spans_the_duration() {
        let p = pinch(PinchRequest { direction: Some(PinchDirection::Out), duration_ms: Some(340), ..Default::default() }).expect("plan");
        let frames = p.frames();
        assert_eq!(frames.iter().filter(|f| f.phase == Phase::Move).count(), 20);
        let moves: Duration = frames.iter().filter(|f| f.phase == Phase::Move).map(|f| f.delay).sum();
        assert_eq!(moves, Duration::from_millis(340));
        assert_eq!(total(&frames), Duration::from_millis(357), "and one step before the lift");
        assert!(frames.iter().all(|f| f.points.len() == 2));
    }

    #[test]
    fn bad_pinches_are_refused() {
        let refuse = |req: PinchRequest, want: &str| {
            let e = pinch(req).expect_err(want);
            assert!(e.contains(want), "{e} / {want}");
        };
        let out = || PinchRequest { direction: Some(PinchDirection::Out), ..Default::default() };
        refuse(PinchRequest::default(), "needs direction (in|out), scale, or both");
        refuse(PinchRequest { duration_ms: Some(0), ..out() }, "from 1 to 10000 ms");
        refuse(PinchRequest { duration_ms: Some(10_001), ..out() }, "from 1 to 10000 ms");
        refuse(PinchRequest { rotation_degrees: Some(361.0), ..out() }, "from -360 to 360");
        refuse(PinchRequest { rotation_degrees: Some(f64::NAN), ..out() }, "finite number");
        refuse(PinchRequest { scale: Some(0.0), ..out() }, "scale must be greater than 0");
        refuse(PinchRequest { distance_end: Some(-1.0), ..out() }, "distance_end must be greater than 0");
        refuse(PinchRequest { center: Some(Point::new(1080.0, 5.0)), ..out() }, "center (1080, 5) is off the 1080x2400 screen");
        refuse(PinchRequest { center: Some(Point::new(50.0, 1200.0)), ..out() }, "move the center inward");
        assert!(plan_pinch(&out(), Size::new(11.0, 800.0)).expect_err("tiny").contains("under the 12 px"));
    }

    fn multi(action: MultiAction) -> MultiTouchRequest {
        MultiTouchRequest {
            center: Some(Point::new(540.0, 1200.0)),
            action,
            fingers: None,
            direction: None,
            distance: None,
            finger_spacing: None,
            duration_ms: None,
        }
    }

    #[test]
    fn fingers_sit_in_a_row_on_the_screen() {
        let t = plan_multi_touch(&MultiTouchRequest { fingers: Some(3), ..multi(MultiAction::Tap) }, PHONE).expect("tap");
        assert_eq!(t.finger_spacing, 108.0, "a tenth of the width");
        assert_eq!(t.points, [Point::new(432.0, 1200.0), Point::new(540.0, 1200.0), Point::new(648.0, 1200.0)]);
        let f = t.frames();
        assert_eq!(
            f.iter().map(|f| (f.phase, f.delay)).collect::<Vec<_>>(),
            [(Phase::Down, Duration::ZERO), (Phase::Up, Duration::from_millis(50))]
        );
        // Near the left edge the row shifts right to stay on.
        let t = plan_multi_touch(
            &MultiTouchRequest {
                center: Some(Point::new(10.0, 50.0)),
                fingers: Some(5),
                finger_spacing: Some(100.0),
                ..multi(MultiAction::Tap)
            },
            PHONE,
        )
        .expect("shifted");
        assert_eq!((t.points[0].x, t.points[4].x), (0.0, 400.0));
        let lp = plan_multi_touch(&multi(MultiAction::LongPress), PHONE).expect("long press");
        assert_eq!(lp.frames()[1].delay, Duration::from_millis(1000));
    }

    #[test]
    fn a_multi_finger_swipe_moves_every_finger_and_keeps_them_on() {
        let up = MultiTouchRequest { direction: Some(SwipeDirection::Up), duration_ms: Some(340), ..multi(MultiAction::Swipe) };
        let s = plan_multi_touch(&up, PHONE).expect("swipe");
        assert_eq!(s.offset, Point::new(0.0, -720.0), "0.3 of 2399, rounded");
        let frames = s.frames();
        let up = frames.last().expect("up");
        assert_eq!(up.points, [Point::new(486.0, 480.0), Point::new(594.0, 480.0)]);
        assert_eq!(frames.iter().filter(|f| f.phase == Phase::Move).map(|f| f.delay).sum::<Duration>(), Duration::from_millis(340));
        assert!(s.warning.is_none());
        // Too little room: clamped with a warning, or refused under 20 px.
        let near = |x| MultiTouchRequest {
            center: Some(Point::new(x, 1200.0)),
            direction: Some(SwipeDirection::Right),
            distance: Some(500.0),
            ..multi(MultiAction::Swipe)
        };
        let clamped = plan_multi_touch(&near(900.0), PHONE).expect("clamped");
        assert_eq!(clamped.offset.x, 125.0);
        assert!(clamped.warning.expect("warned").contains("clamped from 500 to 125 px"));
        let e = plan_multi_touch(&near(1020.0), PHONE).expect_err("no room");
        assert!(e.contains("rightward of the fingers"), "{e}");
    }

    #[test]
    fn bad_multi_touches_are_refused() {
        let refuse = |req: MultiTouchRequest, want: &str| {
            let e = plan_multi_touch(&req, PHONE).expect_err(want);
            assert!(e.contains(want), "{e} / {want}");
        };
        refuse(MultiTouchRequest { fingers: Some(1), ..multi(MultiAction::Tap) }, "from 2 to 5; use tap or swipe for one finger");
        refuse(MultiTouchRequest { fingers: Some(6), ..multi(MultiAction::Tap) }, "from 2 to 5");
        refuse(multi(MultiAction::Swipe), "direction is required for action swipe");
        refuse(MultiTouchRequest { direction: Some(SwipeDirection::Up), ..multi(MultiAction::Tap) }, "only valid with action swipe");
        refuse(MultiTouchRequest { duration_ms: Some(100), ..multi(MultiAction::Tap) }, "not valid with action tap");
        refuse(MultiTouchRequest { duration_ms: Some(499), ..multi(MultiAction::LongPress) }, "from 500 to 3000 ms for long_press");
        refuse(
            MultiTouchRequest { duration_ms: Some(3001), direction: Some(SwipeDirection::Up), ..multi(MultiAction::Swipe) },
            "from 1 to 3000 ms for swipe",
        );
        refuse(MultiTouchRequest { finger_spacing: Some(5.0), ..multi(MultiAction::Tap) }, "finger_spacing must be 10-400 px");
        refuse(
            MultiTouchRequest { distance: Some(0.0), direction: Some(SwipeDirection::Up), ..multi(MultiAction::Swipe) },
            "distance must be a positive",
        );
        let narrow =
            plan_multi_touch(&MultiTouchRequest { fingers: Some(5), finger_spacing: Some(400.0), ..multi(MultiAction::Tap) }, PHONE);
        assert!(narrow.expect_err("too wide").contains("need 1600 px but the screen is 1080 px wide"));
        assert_eq!(MultiAction::parse("longPress"), Ok(MultiAction::LongPress));
        assert!(MultiAction::parse("pinch").is_err());
    }

    fn pt(x: f64, y: f64, ms: Option<u64>) -> DragPoint {
        DragPoint { at: Point::new(x, y), duration_ms: ms }
    }

    #[test]
    fn a_drag_path_follows_its_segments_with_holds() {
        let s = plan_drag_path(&[pt(0.0, 0.0, None), pt(100.0, 0.0, Some(120)), pt(100.0, 100.0, None)], 500, 300, PHONE).expect("plan");
        assert_eq!(s[0], Sample { point: Point::new(0.0, 0.0), phase: Phase::Down, delay: Duration::ZERO });
        // 120 ms: three moves 40 ms apart, the first after the 500 ms hold.
        assert_eq!(s[1].delay, Duration::from_millis(540));
        assert!(close(s[1].point, Point::new(100.0 / 3.0, 0.0)));
        assert_eq!((s[3].point, s[3].delay), (Point::new(100.0, 0.0), Duration::from_millis(40)));
        // The default 200 ms segment: four moves, 50 ms apart, ending on the vertex.
        assert_eq!(s[4..8].iter().map(|x| x.delay).collect::<Vec<_>>(), [Duration::from_millis(50); 4]);
        assert_eq!(s[7].point, Point::new(100.0, 100.0));
        let up = s.last().expect("up");
        assert_eq!((up.phase, up.point, up.delay), (Phase::Up, Point::new(100.0, 100.0), Duration::from_millis(300)));
        assert_eq!(s.iter().map(|x| x.delay).sum::<Duration>(), Duration::from_millis(500 + 120 + 200 + 300));
        assert!(s[1..s.len() - 1].iter().all(|x| x.phase == Phase::Move));
        // No move gap over 50 ms while traveling.
        assert!(s[2..s.len() - 1].iter().all(|x| x.delay <= Duration::from_millis(50)));
    }

    #[test]
    fn bad_drag_paths_are_refused() {
        let refuse = |points: &[DragPoint], hold, release, want: &str| {
            let e = plan_drag_path(points, hold, release, PHONE).expect_err(want);
            assert!(e.contains(want), "{e} / {want}");
        };
        let two = [pt(0.0, 0.0, None), pt(10.0, 10.0, None)];
        refuse(&two[..1], 0, 0, "needs 2 to 100 points, got 1");
        refuse(&[pt(1.0, 1.0, None); 101], 0, 0, "got 101");
        refuse(&two, 3001, 0, "hold_ms must be from 0 to 3000 ms");
        refuse(&two, 0, 3001, "release_hold_ms must be from 0 to 3000 ms");
        refuse(&[pt(0.0, 0.0, None), pt(1.0, 1.0, Some(0))], 0, 0, "points[1].duration_ms must be from 1 to 5000 ms");
        refuse(&[pt(0.0, 0.0, None), pt(1.0, 1.0, Some(5001))], 0, 0, "from 1 to 5000 ms");
        refuse(&[pt(0.0, 0.0, None), pt(1080.0, 1.0, None)], 0, 0, "points[1] (1080, 1) is off the 1080x2400 screen");
        let long: Vec<DragPoint> = (0..6).map(|i| pt(f64::from(i), 0.0, Some(5000))).collect();
        refuse(&long, 0, 0, "total duration 25000 ms exceeds the 20000 ms limit");
        // The first point's duration is ignored, as AutoMobile's is.
        assert!(plan_drag_path(&[pt(0.0, 0.0, Some(0)), pt(1.0, 1.0, Some(1))], 0, 0, PHONE).is_ok());
    }

    fn dnd(from: Point, to: Point) -> DragAndDropRequest {
        DragAndDropRequest { from, to, hold_ms: None, duration_ms: None, release_hold_ms: None }
    }

    #[test]
    fn a_drag_and_drop_presses_drags_and_pauses_on_the_target() {
        let (from, to) = (Point::new(100.0, 400.0), Point::new(100.0, 900.0));
        let plan = plan_drag_and_drop(&dnd(from, to), PHONE).expect("plan");
        assert_eq!((plan.hold_ms, plan.duration_ms, plan.release_hold_ms, plan.distance), (600, 500, 200, 500.0));
        let s = &plan.samples;
        assert_eq!(s[0], Sample { point: from, phase: Phase::Down, delay: Duration::ZERO });
        // The press is held past both platforms' long-press timeout before the first move.
        assert_eq!(s[1].delay, Duration::from_millis(600 + 50));
        assert!(s[1].delay >= Duration::from_millis(DRAG_AND_DROP_HOLD_MIN_MS));
        // 500 ms of travel: ten moves 50 ms apart, evenly spaced, ending on the target.
        let moves = &s[1..s.len() - 1];
        assert_eq!(moves.len(), 10);
        assert!(moves.iter().all(|m| m.phase == Phase::Move));
        assert!(moves[1..].iter().all(|m| m.delay == Duration::from_millis(50)));
        for pair in moves.windows(2) {
            assert!(((pair[1].point.x - pair[0].point.x).hypot(pair[1].point.y - pair[0].point.y) - 50.0).abs() < 1e-6, "even steps");
        }
        assert_eq!(moves[moves.len() - 1].point, to);
        // Held on the target, then lifted there.
        let up = s.last().expect("up");
        assert_eq!((up.phase, up.point, up.delay), (Phase::Up, to, Duration::from_millis(200)));
        assert_eq!(s.iter().map(|x| x.delay).sum::<Duration>(), Duration::from_millis(600 + 500 + 200));
    }

    #[test]
    fn a_drag_and_drop_takes_its_phase_times() {
        let req = DragAndDropRequest {
            hold_ms: Some(1500),
            duration_ms: Some(300),
            release_hold_ms: Some(1000),
            ..dnd(Point::new(0.0, 0.0), Point::new(300.0, 0.0))
        };
        let plan = plan_drag_and_drop(&req, PHONE).expect("plan");
        assert_eq!(plan.samples[1].delay, Duration::from_millis(1500 + 50));
        assert_eq!(plan.samples.len(), 1 + 6 + 1);
        assert_eq!(plan.samples.last().expect("up").delay, Duration::from_millis(1000));
        assert_eq!(plan.samples.iter().map(|x| x.delay).sum::<Duration>(), Duration::from_millis(2800));
        let longest = DragAndDropRequest { hold_ms: Some(3000), duration_ms: Some(2000), release_hold_ms: Some(3000), ..req };
        let total: Duration = plan_drag_and_drop(&longest, PHONE).expect("longest").samples.iter().map(|x| x.delay).sum();
        assert_eq!(total, Duration::from_millis(DRAG_AND_DROP_MAX_TOTAL_MS));
    }

    #[test]
    fn bad_drags_and_drops_are_refused() {
        let (a, b) = (Point::new(10.0, 10.0), Point::new(10.0, 500.0));
        let refuse = |req: DragAndDropRequest, want: &str| {
            let e = plan_drag_and_drop(&req, PHONE).expect_err(want);
            assert!(e.contains(want), "{e} / {want}");
        };
        refuse(dnd(a, a), "from and to are 0.0 px apart");
        refuse(dnd(a, Point::new(10.5, 10.0)), "at least 1 px away");
        refuse(dnd(Point::new(-1.0, 10.0), b), "from (-1, 10) is off the 1080x2400 screen");
        refuse(dnd(a, Point::new(10.0, 2400.0)), "to (10, 2400) is off the 1080x2400 screen");
        refuse(dnd(a, Point::new(f64::NAN, 1.0)), "to (NaN, 1) is off");
        refuse(DragAndDropRequest { hold_ms: Some(599), ..dnd(a, b) }, "hold_ms must be from 600 to 3000 ms, got 599");
        refuse(DragAndDropRequest { hold_ms: Some(3001), ..dnd(a, b) }, "hold_ms must be from 600 to 3000 ms");
        refuse(DragAndDropRequest { duration_ms: Some(299), ..dnd(a, b) }, "duration_ms must be from 300 to 2000 ms");
        refuse(DragAndDropRequest { duration_ms: Some(2001), ..dnd(a, b) }, "duration_ms must be from 300 to 2000 ms");
        refuse(DragAndDropRequest { release_hold_ms: Some(99), ..dnd(a, b) }, "release_hold_ms must be from 100 to 3000 ms");
        refuse(DragAndDropRequest { release_hold_ms: Some(3001), ..dnd(a, b) }, "release_hold_ms must be from 100 to 3000 ms");
        // The screen's last pixel is on it.
        assert!(plan_drag_and_drop(&dnd(Point::new(0.0, 0.0), Point::new(1079.0, 2399.0)), PHONE).is_ok());
    }

    // ---- AutoMobile's shared pinch goldens -----------------------------------------------------
    // `pinch-golden-vectors.json` and `pinch-path-golden-vectors.json` are generated by AutoMobile's
    // code and checked by its Swift and Kotlin runners; they are not captured on a device.

    fn golden(name: &str) -> Vec<serde_json::Value> {
        let path = format!("{}/../../ondevice/test/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
        let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        v["vectors"].as_array().unwrap().clone()
    }

    fn num(row: &serde_json::Value, key: &str) -> f64 {
        row[key].as_f64().unwrap_or_else(|| panic!("row lacks {key}"))
    }

    fn pinch_of(row: &serde_json::Value) -> Pinch {
        Pinch {
            center: Point::new(num(row, "centerX"), num(row, "centerY")),
            distance_start: num(row, "distanceStart"),
            distance_end: num(row, "distanceEnd"),
            rotation_degrees: num(row, "rotationDegrees"),
            duration: Duration::from_millis(300),
        }
    }

    fn points(v: &serde_json::Value) -> Vec<Point> {
        v.as_array().unwrap().iter().map(|p| Point::new(p[0].as_f64().unwrap(), p[1].as_f64().unwrap())).collect()
    }

    /// Whether `got` is `want` in some order, each within 1e-4.
    fn same_set(got: [Point; 2], want: &[Point]) -> bool {
        let near = |a: Point, b: Point| (a.x - b.x).abs() < 1e-4 && (a.y - b.y).abs() < 1e-4;
        (near(got[0], want[0]) && near(got[1], want[1])) || (near(got[0], want[1]) && near(got[1], want[0]))
    }

    #[test]
    fn pinch_endpoints_match_the_golden_vectors() {
        let rows = golden("pinch-golden-vectors.json");
        assert!(!rows.is_empty());
        for row in &rows {
            let (pinch, want) = (pinch_of(row), points(&row["expected"]));
            assert!(same_set(pinch.fingers_at(0.0), &want[..2]), "start of {row}");
            assert!(same_set(pinch.fingers_at(1.0), &want[2..]), "end of {row}");
        }
    }

    #[test]
    fn pinch_paths_match_the_golden_vectors() {
        let rows = golden("pinch-path-golden-vectors.json");
        assert!(!rows.is_empty());
        for row in &rows {
            let at = pinch_of(row).fingers_at(num(row, "fraction"));
            assert!(same_set(at, &points(&row["expected"])), "{row}");
        }
    }
}
