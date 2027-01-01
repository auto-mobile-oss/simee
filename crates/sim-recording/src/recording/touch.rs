//! Touch indicators drawn from a recording's input events (#3006): where a viewer sees what was
//! tapped. Pure arithmetic over [`Event`]s: [`gestures`] reads the taps, long presses and swipes
//! of the `input` track, and [`Gestures::marks`] says what is on the screen at a recorded time, so the same
//! take draws the same marks every time. The marks are drawn on the host over the frame and never
//! injected into the device, so the recording renders with or without them.
//!
//! - **Tap:** a ring that grows from half its size to full while it fades out over
//!   [`Style::fade_ms`].
//! - **Long press** (a `tap` held [`LONG_PRESS_MS`] or more): a ring that stays at full size and
//!   opacity while the finger is down, then fades like a tap's.
//! - **Swipe or drag:** a ring at the finger and a trail behind it from where it started, which
//!   fades once the finger lifts.
//! - **Raw touches** (a click or drag in the desktop, recorded as `touch` samples with a phase):
//!   each `down` to its `up` is a tap, a long press, or a swipe along the samples when it wandered
//!   more than a few pixels.
//! - **Left out:** events that failed, on another display, and kinds with no position (`key`,
//!   `type`, edge swipes).
//!
//! Coordinates are the recorded ones, in the screen's pixels: the video is usually smaller than the screen,
//! so [`Screens::place`] says where a picture of the screen lies in a frame and how large a screen's pixel is
//! there, and [`Place::strokes`] the lines to draw. Sizes are fractions of the picture's width, so a mark has
//! the same look on any screen. The player and an export draw the same strokes.

use serde_json::Value;

use super::events::Event;
use super::manifest::{Manifest, Picture};
use crate::order::{signed, sort_by_key};

/// A `tap` held this long (milliseconds) is a long press, as in the plan export.
pub const LONG_PRESS_MS: i64 = 500;

/// The most marks on the screen at once: far more than fingers, fading ones too. A damaged track may have any
/// number of touches that never end.
pub const MAX_MARKS: usize = 64;

/// The points in a swipe's trail.
const TRAIL_POINTS: usize = 24;

/// A raw touch sample: time from the gesture's start, and place.
pub type Sample = (i64, [f64; 2]);

/// What a gesture was.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Tap,
    LongPress,
    Swipe,
}

/// One touch gesture of the input track.
#[derive(Clone, Debug, PartialEq)]
pub struct Gesture {
    pub kind: Kind,
    /// When the finger went down, nanoseconds from the recording's origin.
    pub t_ns: i64,
    /// How long it stayed down.
    pub d_ns: i64,
    pub from: [f64; 2],
    /// Where it lifted: `from` for a tap.
    pub to: [f64; 2],
    /// A raw drag's samples, time from `t_ns` and place; empty for a straight swipe.
    pub path: Vec<Sample>,
}

/// How the indicators look; the script picks it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Style {
    /// The ring's diameter, as a fraction of the frame's width.
    pub size: f32,
    /// The ring's and trail's color, `[r, g, b]`.
    pub color: [u8; 3],
    /// How long a mark takes to fade once the finger is up, milliseconds.
    pub fade_ms: u32,
}

impl Default for Style {
    fn default() -> Style {
        Style { size: 0.08, color: [255, 255, 255], fade_ms: 450 }
    }
}

impl Style {
    /// The style a script asks for: `true` (the default look), `false` (none: `Ok(None)`), or
    /// `{size?, color?, fade_ms?}` (`color` as `#rrggbb`).
    pub fn parse(v: &Value) -> Result<Option<Style>, String> {
        let mut style = Style::default();
        match v {
            Value::Bool(on) => return Ok(on.then_some(style)),
            Value::Null => return Ok(Some(style)),
            Value::Object(m) => {
                for (k, v) in m {
                    match k.as_str() {
                        "size" => {
                            style.size =
                                v.as_f64()
                                    .filter(|s| (0.01..=0.5).contains(s))
                                    .ok_or("touches.size: a fraction of the width, 0.01 to 0.5")? as f32
                        }
                        "fade_ms" => {
                            style.fade_ms = v.as_u64().filter(|f| (1..=10_000).contains(f)).ok_or("touches.fade_ms: 1 to 10000")? as u32
                        }
                        "color" => style.color = v.as_str().and_then(hex).ok_or("touches.color: #rrggbb")?,
                        other => return Err(format!("touches: unknown key {other:?} (size, color, fade_ms)")),
                    }
                }
            }
            _ => return Err("touches: true, false or {size, color, fade_ms}".into()),
        }
        Ok(Some(style))
    }
}

fn hex(s: &str) -> Option<[u8; 3]> {
    let s = s.strip_prefix('#')?;
    if s.len() != 6 || !s.is_ascii() {
        return None;
    }
    let b = |i: usize| u8::from_str_radix(&s[i..i + 2], 16).ok();
    Some([b(0)?, b(2)?, b(4)?])
}

/// What is drawn for one gesture at one time.
#[derive(Clone, Debug, PartialEq)]
pub struct Mark {
    /// The ring's center, in recorded pixels.
    pub at: [f64; 2],
    /// The ring's diameter, as a fraction of the frame's width.
    pub size: f32,
    /// Opacity, 0 to 1.
    pub alpha: f32,
    /// A swipe's trail from where it began to the ring, oldest first; empty for a tap.
    pub trail: Vec<[f64; 2]>,
}

/// A trail's opacity next to its ring's.
const TRAIL_ALPHA: f32 = 0.6;

/// Straight pieces a ring is drawn as.
const RING_POINTS: usize = 40;

/// The sizes of a recorded device's screens: what its touches' coordinates are in.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Screens {
    /// A foldable's, by name.
    displays: Vec<(String, (u32, u32))>,
    /// The one screen's, as it was held when the recording began.
    screen: Option<(u32, u32)>,
    /// The video was scaled, so without a screen's size its pixels say nothing of a touch's.
    scaled: bool,
}

/// Where a picture of the screen lies in a frame, in the frame's pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Place {
    pub left: f32,
    pub top: f32,
    pub width: f32,
    /// How many of the frame's pixels one of the screen's is.
    pub scale: f32,
}

/// The lines of one [`Mark`] in a frame.
#[derive(Clone, Debug, PartialEq)]
pub struct Strokes {
    /// Closed: its last point is its first.
    pub ring: Vec<[f32; 2]>,
    pub ring_width: f32,
    pub ring_alpha: f32,
    /// Empty for a tap.
    pub trail: Vec<[f32; 2]>,
    pub trail_width: f32,
    pub trail_alpha: f32,
}

impl Screens {
    pub fn of(m: &Manifest) -> Screens {
        Screens {
            displays: m.device.displays.iter().map(|d| (d.name.clone(), (d.width, d.height))).collect(),
            screen: m.device.screen.as_ref().map(|s| (s.width, s.height)),
            // 0: no limit was asked for, so a picture has the screen's own pixels.
            scaled: m.video.as_ref().is_some_and(|v| v.max_size_requested > 0),
        }
    }

    /// Where `picture` lies in a frame of `frame` pixels; `None` for the picture is a recording that says
    /// nothing of its pictures, whose frame is the picture. Also for a frame that was already cut to its
    /// picture. `None` when the screen's size isn't known and the video may be smaller than it.
    pub fn place(&self, picture: Option<&Picture>, frame: (u32, u32)) -> Option<Place> {
        let size = picture.map_or(frame, |p| (p.width, p.height));
        let (left, top, width) = match picture.and_then(|p| p.rect.as_ref()) {
            Some(r) if (r.width, r.height) != frame => (r.x, r.y, r.width),
            Some(r) => (0, 0, r.width),
            None => (0, 0, frame.0),
        };
        let screen = match self.screen(size, picture.and_then(|p| p.display.as_deref())) {
            Some(screen) => screen,
            None if self.scaled => return None,
            None => size,
        };
        if screen.0 == 0 || width == 0 {
            return None;
        }
        Some(Place { left: left as f32, top: top as f32, width: width as f32, scale: width as f32 / screen.0 as f32 })
    }

    /// The size of the screen `picture` shows, held as it is there.
    fn screen(&self, picture: (u32, u32), display: Option<&str>) -> Option<(u32, u32)> {
        // How far a screen's shape is from the picture's, whichever way it is held.
        let unlike = |(w, h): (u32, u32)| {
            let sides = |(a, b): (u32, u32)| (u64::from(a.max(b)), u64::from(a.min(b)));
            let ((long, short), (of_long, of_short)) = (sides(picture), sides((w, h)));
            (short * of_long).abs_diff(of_short * long) as f64 / (long * of_long).max(1) as f64
        };
        let named = self.displays.iter().find(|(name, _)| Some(name.as_str()) == display);
        let (width, height) = named
            .or_else(|| self.displays.iter().min_by(|a, b| unlike(a.1).total_cmp(&unlike(b.1))))
            .map(|(_, size)| *size)
            .or(self.screen)?;
        let turned = (picture.0 > picture.1) != (width > height) && picture.0 != picture.1;
        Some(if turned { (height, width) } else { (width, height) })
    }
}

impl Place {
    /// A recorded point in the frame.
    pub fn at(&self, [x, y]: [f64; 2]) -> [f32; 2] {
        [self.left + x as f32 * self.scale, self.top + y as f32 * self.scale]
    }

    /// The lines of `mark` in a frame `frame_width` wide.
    pub fn strokes(&self, mark: &Mark, frame_width: u32) -> Strokes {
        let width = (frame_width as f32 * 0.004).max(2.0);
        let radius = self.width * mark.size / 2.0;
        let [x, y] = self.at(mark.at);
        let ring = (0..=RING_POINTS).map(|i| {
            let a = i as f32 / RING_POINTS as f32 * std::f32::consts::TAU;
            [x + radius * a.cos(), y + radius * a.sin()]
        });
        let trail = if mark.trail.len() > 1 { mark.trail.iter().map(|p| self.at(*p)).collect() } else { Vec::new() };
        let alpha = mark.alpha.clamp(0.0, 1.0);
        Strokes {
            ring: ring.collect(),
            ring_width: width,
            ring_alpha: alpha,
            trail,
            trail_width: width * 2.0,
            trail_alpha: alpha * TRAIL_ALPHA,
        }
    }
}

/// The gestures of an input track, in time order, with what [`Gestures::marks`] needs to find the
/// live ones without walking them all.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Gestures {
    items: Vec<Gesture>,
    /// When the last of a stretch of gestures lifts, as a binary tree in one row: node `n` has the
    /// children `2n` and `2n + 1`, and the second half are the gestures themselves.
    ends: Vec<i64>,
}

impl Gestures {
    /// `items` by start time.
    fn new(items: Vec<Gesture>) -> Gestures {
        if items.is_empty() {
            return Gestures::default();
        }
        let leaves = items.len().next_power_of_two();
        let mut ends = vec![i64::MIN; 2 * leaves];
        for (end, g) in ends[leaves..].iter_mut().zip(&items) {
            *end = g.t_ns.saturating_add(g.d_ns);
        }
        for n in (1..leaves).rev() {
            ends[n] = ends[2 * n].max(ends[2 * n + 1]);
        }
        Gestures { items, ends }
    }

    /// The latest [`MAX_MARKS`] of the first `n` gestures that lift when `live` says so, the latest
    /// first. A stretch whose last end isn't `live` is passed over whole: one gesture that never
    /// ends doesn't make every later look walk the track.
    fn latest(&self, n: usize, live: impl Fn(i64) -> bool) -> Vec<&Gesture> {
        let leaves = self.ends.len() / 2;
        let mut out = Vec::new();
        // Nodes to look at with the first gesture under each, the latest on top.
        let mut stack = vec![(1, 0, leaves)];
        while let Some((node, first, len)) = stack.pop() {
            if first >= n || !self.ends.get(node).is_some_and(|&end| live(end)) {
                continue;
            }
            if len > 1 {
                stack.push((2 * node, first, len / 2));
                stack.push((2 * node + 1, first + len / 2, len / 2));
            } else if let Some(g) = self.items.get(first) {
                out.push(g);
                if out.len() == MAX_MARKS {
                    break;
                }
            }
        }
        out
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn as_slice(&self) -> &[Gesture] {
        &self.items
    }

    /// What is on the screen at `t_ns`: the latest [`MAX_MARKS`] gestures that began by then and
    /// haven't faded.
    pub fn marks(&self, style: &Style, t_ns: i64) -> Vec<Mark> {
        let fade = i64::from(style.fade_ms) * 1_000_000;
        let begun = self.items.partition_point(|g| g.t_ns <= t_ns);
        let live = self.latest(begun, |end| t_ns.saturating_sub(end) < fade);
        let mut marks: Vec<Mark> = live.into_iter().map(|g| mark(g, style, t_ns, fade)).collect();
        marks.reverse();
        marks
    }
}

/// The gestures of `events`' input track: the API's `tap` and `swipe`, and the raw `touch`
/// samples (phase `down`, `move`, `up`) the desktop records for a click or a drag.
pub fn gestures(events: &[Event]) -> Gestures {
    let mut touches = Touches::default();
    events.iter().for_each(|e| touches.push(e));
    touches.finish()
}

/// What [`gestures`] takes from the events, for a reader that sees them one by one and doesn't keep them.
#[derive(Clone, Debug, Default)]
pub struct Touches {
    items: Vec<Gesture>,
    raw: Vec<(i64, Phase, [f64; 2])>,
}

#[derive(Clone, Copy, Debug)]
enum Phase {
    Down,
    Move,
    Up,
}

impl Touches {
    pub fn push(&mut self, e: &Event) {
        self.items.extend(gesture(e));
        self.raw.extend(raw_sample(e));
    }

    pub fn finish(self) -> Gestures {
        let mut items = self.items;
        items.extend(raw_touches(self.raw));
        sort_by_key(&mut items, |g| (signed(g.t_ns), 0));
        Gestures::new(items)
    }
}

/// How far (pixels) a raw touch may wander and still be a tap or a long press.
const SLOP_PX: f64 = 20.0;

/// The gestures of the raw `touch` samples: each `down` to the next `up`, the samples between as a
/// path. One that stayed within [`SLOP_PX`] is a tap, or a long press when held [`LONG_PRESS_MS`].
fn raw_touches(mut samples: Vec<(i64, Phase, [f64; 2])>) -> Vec<Gesture> {
    sort_by_key(&mut samples, |s| (signed(s.0), 0));
    let mut out = Vec::new();
    let mut down: Option<(i64, Vec<Sample>)> = None;
    for (t, phase, at) in samples {
        match (phase, down.as_mut()) {
            (Phase::Down, _) => down = Some((t, vec![(0, at)])),
            (Phase::Move, Some((t0, path))) => path.push((t.saturating_sub(*t0), at)),
            (Phase::Up, Some(_)) => {
                let Some((t0, mut path)) = down.take() else { continue };
                path.push((t.saturating_sub(t0), at));
                out.push(raw_gesture(t0, path));
            }
            _ => {}
        }
    }
    out
}

/// A raw `touch` of the main display.
fn raw_sample(e: &Event) -> Option<(i64, Phase, [f64; 2])> {
    if e.track != "input" || e.kind != "touch" || e.ok == Some(false) {
        return None;
    }
    let a = &e.args;
    if a.get("display").and_then(Value::as_str).is_some_and(|d| d != "main") {
        return None;
    }
    let phase = match a.get("phase")?.as_str()? {
        "down" => Phase::Down,
        "move" => Phase::Move,
        "up" => Phase::Up,
        _ => return None,
    };
    Some((e.t, phase, [a.get("x")?.as_f64()?, a.get("y")?.as_f64()?]))
}

fn raw_gesture(t_ns: i64, path: Vec<Sample>) -> Gesture {
    let (from, to) = (path[0].1, path[path.len() - 1].1);
    let d_ns = path[path.len() - 1].0.max(1);
    // Squares, not `hypot`: that is 2.5 KB in the web player's module.
    let wandered = path.iter().any(|(_, p)| (p[0] - from[0]).powi(2) + (p[1] - from[1]).powi(2) > SLOP_PX * SLOP_PX);
    if wandered {
        return Gesture { kind: Kind::Swipe, t_ns, d_ns, from, to, path };
    }
    let long = d_ns >= LONG_PRESS_MS.saturating_mul(1_000_000);
    Gesture {
        kind: if long { Kind::LongPress } else { Kind::Tap },
        t_ns,
        d_ns: if long { d_ns } else { 0 },
        from,
        to: from,
        path: Vec::new(),
    }
}

fn gesture(e: &Event) -> Option<Gesture> {
    if e.track != "input" || e.ok == Some(false) {
        return None;
    }
    let a = &e.args;
    if a.get("display").and_then(Value::as_str).is_some_and(|d| d != "main") {
        return None;
    }
    // Recorded numbers may be anything (an imported bundle's): a float cast saturates, and so do
    // the products and sums here.
    let num = |k: &str| a.get(k).and_then(Value::as_f64);
    let ms_ns = |ms: f64| (ms as i64).saturating_mul(1_000_000);
    let span = e.d_ns.unwrap_or(0).max(0);
    match e.kind.as_str() {
        "tap" => {
            let at = [num("x")?, num("y")?];
            let hold = num("hold_ms").map_or(0, ms_ns).max(0);
            let kind = if hold >= LONG_PRESS_MS.saturating_mul(1_000_000) { Kind::LongPress } else { Kind::Tap };
            Some(Gesture { kind, t_ns: e.t, d_ns: hold, from: at, to: at, path: Vec::new() })
        }
        "swipe" => {
            if a.get("edge").is_some_and(|v| !v.is_null()) {
                return None;
            }
            let ns = num("duration_ms").map_or(span, ms_ns);
            Some(Gesture {
                kind: Kind::Swipe,
                t_ns: e.t,
                d_ns: ns.max(1),
                from: [num("x1")?, num("y1")?],
                to: [num("x2")?, num("y2")?],
                path: Vec::new(),
            })
        }
        _ => None,
    }
}

fn mark(g: &Gesture, style: &Style, t_ns: i64, fade: i64) -> Mark {
    let age = t_ns.saturating_sub(g.t_ns);
    let down = age < g.d_ns;
    // 0 while the finger is down, then 0 to 1 over the fade.
    let gone = if down { 0.0 } else { t_ns.saturating_sub(g.t_ns.saturating_add(g.d_ns)) as f32 / fade as f32 };
    let alpha = 1.0 - gone;
    match g.kind {
        Kind::Tap | Kind::LongPress => {
            // A tap has no down time: it grows as it fades. A long press holds its size.
            let grow = if g.kind == Kind::Tap { age as f32 / fade as f32 } else { 1.0 };
            Mark { at: g.from, size: style.size * (0.5 + 0.5 * grow.clamp(0.0, 1.0)), alpha, trail: Vec::new() }
        }
        Kind::Swipe if !g.path.is_empty() => {
            let upto = g.path.partition_point(|(t, _)| *t <= age);
            let mut trail: Vec<[f64; 2]> = g.path[..upto].iter().map(|(_, p)| *p).collect();
            let at = match g.path.get(upto) {
                Some((t1, p1)) if upto > 0 => {
                    let (t0, p0) = g.path[upto - 1];
                    let f = (age - t0) as f64 / (*t1 - t0).max(1) as f64;
                    [p0[0] + (p1[0] - p0[0]) * f, p0[1] + (p1[1] - p0[1]) * f]
                }
                _ => g.path[upto.saturating_sub(1)].1,
            };
            trail.push(at);
            Mark { at, size: style.size, alpha, trail }
        }
        Kind::Swipe => {
            let progress = (age as f64 / g.d_ns as f64).clamp(0.0, 1.0);
            let lerp = |p: f64| [g.from[0] + (g.to[0] - g.from[0]) * p, g.from[1] + (g.to[1] - g.from[1]) * p];
            let n = ((progress * TRAIL_POINTS as f64).ceil() as usize).max(1);
            let mut trail: Vec<[f64; 2]> = (0..n).map(|i| lerp(progress * i as f64 / n as f64)).collect();
            trail.push(lerp(progress));
            Mark { at: lerp(progress), size: style.size, alpha, trail }
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn input(t_ms: i64, kind: &str, args: Value, d_ms: Option<i64>) -> Event {
        Event {
            t: t_ms * 1_000_000,
            d_ns: d_ms.map(|d| d * 1_000_000),
            track: "input".into(),
            kind: kind.into(),
            src: "api".into(),
            args,
            ok: None,
        }
    }
    const MS: i64 = 1_000_000;

    #[test]
    fn touches_that_never_end_draw_no_more_than_the_latest_marks() {
        let hold = |i: i64| input(i, "tap", json!({"x": i, "y": 1, "hold_ms": 1e15}), None);
        let marks = gestures(&(0..1_000).map(hold).collect::<Vec<_>>()).marks(&Style::default(), 2_000_000_000);
        assert_eq!((marks.len(), marks[0].at[0], marks[MAX_MARKS - 1].at[0]), (MAX_MARKS, 936.0, 999.0));
    }

    fn manifest(device: Value, max_size_requested: u32) -> Manifest {
        let mut device = device;
        device["id"] = json!("d");
        device["name"] = json!("d");
        device["platform"] = json!("ios");
        let clock =
            json!({"base": "host-monotonic", "source": "CLOCK_UPTIME_RAW", "origin_mono_ns": 1, "origin_unix_ns": 1, "snapshots": []});
        let m = json!({"schema_version": 1, "id": "rec-1", "state": "complete", "keep": true, "device": device, "clock": clock,
            "origin": {"kind": "manual", "reason": null}, "redaction": {"state": "raw", "rules": 0}, "span": {"t0_ns": 0, "t1_ns": 1}, "markers": 0,
            "simee_version": "0", "tracks": {}, "attachments": [],
            "video": {"state": "webm", "codec": "vp9", "max_size_requested": max_size_requested}});
        serde_json::from_value(m).expect("a manifest")
    }

    fn picture(width: u32, height: u32, display: Option<&str>, rect: Option<[u32; 4]>) -> Picture {
        let rect = rect.map(|[x, y, width, height]| crate::recording::manifest::Rect { x, y, width, height, ..Default::default() });
        Picture { width, height, display: display.map(str::to_owned), rect, ..Default::default() }
    }

    #[test]
    fn a_touch_lies_where_it_was_on_a_scaled_video() {
        // An iPad's 2064x2752 recorded at 960x1280: a touch keeps the screen's pixels.
        let screens = Screens::of(&manifest(json!({"screen": {"width": 1500, "height": 2000, "scale": 2.0}}), 1280));
        let place = screens.place(None, (960, 1280)).expect("a place");
        assert_eq!((place.left, place.top, place.width, place.scale), (0.0, 0.0, 960.0, 0.64));
        assert_eq!(place.at([750.0, 1000.0]), [480.0, 640.0], "the middle is the middle");
        // Turned: the screen's wide side is now the picture's.
        let turned = screens.place(None, (1280, 960)).expect("a place");
        assert_eq!(turned.at([2000.0, 1500.0]), [1280.0, 960.0]);
        // In a WebM whose frame has bars beside the picture.
        let p = picture(1280, 960, None, Some([0, 280, 960, 720]));
        assert_eq!(screens.place(Some(&p), (960, 1280)).expect("a place").at([2000.0, 1500.0]), [960.0, 1000.0]);
        assert_eq!(screens.place(Some(&p), (960, 720)).expect("cut to the picture").at([2000.0, 1500.0]), [960.0, 720.0]);
    }

    #[test]
    fn a_foldables_touch_goes_by_the_screen_that_shows() {
        let displays = json!([{"name": "outer", "width": 1000, "height": 2000}, {"name": "inner", "width": 2400, "height": 2000}]);
        let screens = Screens::of(&manifest(json!({"displays": displays}), 1200));
        let outer = picture(600, 1200, Some("outer"), None);
        assert_eq!(screens.place(Some(&outer), (600, 1200)).expect("outer").scale, 0.6);
        let inner = picture(1200, 1000, Some("inner"), None);
        assert_eq!(screens.place(Some(&inner), (1200, 1000)).expect("inner").scale, 0.5);
        // No picture says which: the one of its shape.
        assert_eq!(screens.place(None, (1200, 1000)).expect("by shape").scale, 0.5);
        assert_eq!(screens.place(None, (600, 1200)).expect("by shape").scale, 0.6);
    }

    #[test]
    fn a_scaled_video_of_an_unknown_screen_has_no_place() {
        let of = |max| Screens::of(&manifest(json!({}), max)).place(None, (500, 1000));
        assert_eq!(of(1000), None, "its pixels may not be the screen's");
        assert_eq!(of(0).expect("recorded at full size").scale, 1.0);
        assert_eq!(Screens::default().place(None, (0, 0)), None);
    }

    #[test]
    fn strokes_are_a_closed_ring_and_a_trail_for_a_swipe() {
        let place = Place { left: 10.0, top: 0.0, width: 1000.0, scale: 0.5 };
        let tap = Mark { at: [200.0, 100.0], size: 0.08, alpha: 0.5, trail: Vec::new() };
        let s = place.strokes(&tap, 1020);
        assert!((s.ring_width - 4.08).abs() < 0.001);
        assert_eq!((s.ring_alpha, s.trail.len()), (0.5, 0));
        for [x, y] in &s.ring {
            assert!((((x - 110.0).powi(2) + (y - 50.0).powi(2)).sqrt() - 40.0).abs() < 0.01, "a radius of half of 8% of the picture");
        }
        let (first, last) = (s.ring[0], s.ring[s.ring.len() - 1]);
        assert!((first[0] - last[0]).abs() < 0.01 && (first[1] - last[1]).abs() < 0.01);
        let swipe = place.strokes(&Mark { trail: vec![[0.0, 0.0], [200.0, 100.0]], ..tap }, 1020);
        assert_eq!((swipe.trail.as_slice(), swipe.trail_alpha), (&[[10.0, 0.0], [110.0, 50.0]][..], 0.3));
        assert_eq!(swipe.trail_width, swipe.ring_width * 2.0);
    }

    #[test]
    fn reads_taps_long_presses_and_swipes_and_skips_the_rest() {
        let mut failed = input(0, "tap", json!({"x": 1, "y": 1}), None);
        failed.ok = Some(false);
        let events = [
            input(900, "swipe", json!({"x1": 0, "y1": 0, "x2": 10, "y2": 20}), Some(300)),
            input(100, "tap", json!({"x": 5, "y": 6}), None),
            input(500, "tap", json!({"x": 7, "y": 8, "hold_ms": 800}), None),
            input(600, "tap", json!({"x": 7, "y": 8, "hold_ms": 100}), None),
            input(1, "key", json!({"usage": 4}), None),
            input(2, "swipe", json!({"x1": 0, "y1": 0, "x2": 1, "y2": 1, "edge": "left"}), None),
            input(3, "tap", json!({"x": 1, "y": 1, "display": "cluster"}), None),
            input(4, "tap", json!({"x": 1}), None),
            failed,
        ];
        let g = gestures(&events);
        let g = g.as_slice();
        let kinds: Vec<_> = g.iter().map(|g| (g.t_ns / MS, g.kind)).collect();
        assert_eq!(kinds, [(100, Kind::Tap), (500, Kind::LongPress), (600, Kind::Tap), (900, Kind::Swipe)]);
        assert_eq!(g[1].d_ns, 800 * MS);
        assert_eq!(g[3].to, [10.0, 20.0]);
    }

    #[test]
    fn a_tap_grows_and_fades_then_is_gone() {
        let g = gestures(&[input(100, "tap", json!({"x": 5, "y": 6}), None)]);
        let s = Style { fade_ms: 400, ..Style::default() };
        assert!(g.marks(&s, 99 * MS).is_empty(), "nothing before the tap");
        let first = &g.marks(&s, 100 * MS)[0];
        assert_eq!((first.alpha, first.size, first.at), (1.0, s.size * 0.5, [5.0, 6.0]));
        let mid = &g.marks(&s, 300 * MS)[0];
        assert!((mid.alpha - 0.5).abs() < 1e-6 && (mid.size - s.size * 0.75).abs() < 1e-6);
        assert!(g.marks(&s, 500 * MS).is_empty(), "faded out after fade_ms");
    }

    #[test]
    fn a_long_press_holds_then_fades() {
        let g = gestures(&[input(0, "tap", json!({"x": 5, "y": 6, "hold_ms": 1000}), None)]);
        let s = Style { fade_ms: 200, ..Style::default() };
        for t in [1, 500, 999] {
            let m = &g.marks(&s, t * MS)[0];
            assert_eq!((m.alpha, m.size), (1.0, s.size));
        }
        assert!((g.marks(&s, 1100 * MS)[0].alpha - 0.5).abs() < 1e-6);
        assert!(g.marks(&s, 1200 * MS).is_empty());
    }

    #[test]
    fn a_swipe_leads_with_a_ring_and_trails_behind_it() {
        let g = gestures(&[input(0, "swipe", json!({"x1": 0, "y1": 0, "x2": 100, "y2": 0, "duration_ms": 200}), None)]);
        let s = Style { fade_ms: 100, ..Style::default() };
        let half = &g.marks(&s, 100 * MS)[0];
        assert_eq!(half.at, [50.0, 0.0]);
        assert_eq!(half.alpha, 1.0);
        assert_eq!(half.trail.first(), Some(&[0.0, 0.0]));
        assert_eq!(half.trail.last(), Some(&[50.0, 0.0]));
        assert!(half.trail.windows(2).all(|w| w[0][0] <= w[1][0]));
        let after = &g.marks(&s, 250 * MS)[0];
        assert_eq!((after.at, after.alpha), ([100.0, 0.0], 0.5));
        assert!(g.marks(&s, 300 * MS).is_empty());
    }

    #[test]
    fn marks_are_a_function_of_time_alone() {
        let g = gestures(&[
            input(0, "tap", json!({"x": 1, "y": 2}), None),
            input(50, "swipe", json!({"x1": 0, "y1": 0, "x2": 9, "y2": 9}), Some(100)),
        ]);
        let s = Style::default();
        assert_eq!(g.marks(&s, 120 * MS), g.marks(&s, 120 * MS));
        assert_eq!(g.marks(&s, 120 * MS).len(), 2);
    }

    #[test]
    fn style_parses_the_script_forms() {
        assert_eq!(Style::parse(&json!(true)), Ok(Some(Style::default())));
        assert_eq!(Style::parse(&json!(false)), Ok(None));
        let Ok(Some(s)) = Style::parse(&json!({"size": 0.1, "color": "#ff8000", "fade_ms": 300})) else { panic!("a style") };
        assert_eq!((s.size, s.color, s.fade_ms), (0.1, [255, 128, 0], 300));
        assert!(Style::parse(&json!({"size": 2})).is_err());
        assert!(Style::parse(&json!({"color": "red"})).is_err());
        assert!(Style::parse(&json!({"glow": 1})).is_err_and(|e| e.contains("glow")));
        assert!(Style::parse(&json!("on")).is_err());
    }

    #[test]
    fn huge_recorded_numbers_saturate_instead_of_overflowing() {
        let big = u64::MAX as f64;
        let events = [
            input(i64::MAX / MS, "tap", json!({"x": 1, "y": 1, "hold_ms": big}), None),
            input(5, "swipe", json!({"x1": 0, "y1": 0, "x2": 1, "y2": 1, "duration_ms": big}), None),
            input(6, "tap", json!({"x": 1, "y": 1}), Some(i64::MAX / MS)),
        ];
        let g = gestures(&events);
        assert_eq!(g.len(), 3);
        let s = Style::default();
        for t in [0, 10 * MS, i64::MAX / 2, i64::MAX] {
            let _ = g.marks(&s, t);
        }
        assert_eq!(g.marks(&s, 10 * MS).len(), 2, "the endless swipe and the fresh tap");
        assert_eq!(g.marks(&s, i64::MAX / 2).len(), 1, "the endless swipe stays");
    }

    #[test]
    fn raw_touches_make_taps_long_presses_and_drags() {
        let t = |t_ms: i64, phase: &str, x: i64, y: i64| input(t_ms, "touch", json!({"x": x, "y": y, "phase": phase}), None);
        let events = [
            t(100, "down", 10, 10),
            t(160, "up", 11, 10),
            t(1000, "down", 50, 50),
            t(1900, "up", 50, 52),
            t(3000, "down", 0, 0),
            t(3100, "move", 100, 0),
            t(3300, "move", 100, 200),
            t(3400, "up", 100, 200),
            t(5000, "move", 5, 5),
        ];
        let g = gestures(&events);
        let kinds: Vec<_> = g.as_slice().iter().map(|g| g.kind).collect();
        assert_eq!(kinds, [Kind::Tap, Kind::LongPress, Kind::Swipe]);
        let s = Style { fade_ms: 100, ..Style::default() };
        let mid = &g.marks(&s, 3200 * MS)[0];
        assert_eq!(mid.at, [100.0, 100.0], "halfway along the second leg");
        assert_eq!(mid.trail, [[0.0, 0.0], [100.0, 0.0], [100.0, 100.0]]);
        assert_eq!(g.marks(&s, 3500 * MS).len(), 0);
    }

    #[test]
    fn the_search_finds_what_a_full_walk_would() {
        let events: Vec<Event> = (0..200)
            .map(|i| {
                if i % 7 == 0 {
                    input(i * 90, "tap", json!({"x": i, "y": 1, "hold_ms": 700}), None)
                } else {
                    input(i * 90, "tap", json!({"x": i, "y": 1}), None)
                }
            })
            .collect();
        let g = gestures(&events);
        let s = Style::default();
        let fade = i64::from(s.fade_ms) * MS;
        for t in (0..20_000).step_by(37) {
            let t = t * MS;
            let walk = g.as_slice().iter().filter(|x| x.t_ns <= t && t - (x.t_ns + x.d_ns) < fade).count();
            assert_eq!(g.marks(&s, t).len(), walk, "at {t}");
        }
    }

    /// The tree finds what walking the whole track finds, with gestures that never end among them.
    #[test]
    fn the_marks_are_what_walking_every_gesture_gives() {
        let mut x = 7u64;
        let mut below = |n: u64| {
            x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (x >> 33) % n
        };
        let style = Style::default();
        let fade = i64::from(style.fade_ms) * 1_000_000;
        for n in [0, 1, 2, 3, 100, 1_000] {
            let mut touches = Touches::default();
            for _ in 0..n {
                let hold = [0, 0, 700, 5_000, i64::MAX][below(5) as usize];
                touches.push(&input(below(60_000) as i64, "tap", json!({"x": 1, "y": 2, "hold_ms": hold}), None));
            }
            let g = touches.finish();
            for _ in 0..200 {
                let t = below(70_000) as i64 * 1_000_000 - 1_000_000_000;
                let live = g.items.iter().filter(|g| g.t_ns <= t && t.saturating_sub(g.t_ns.saturating_add(g.d_ns)) < fade);
                let mut want: Vec<Mark> = live.rev().take(MAX_MARKS).map(|g| mark(g, &style, t, fade)).collect();
                want.reverse();
                assert_eq!(g.marks(&style, t), want, "{n} gestures at {t}");
            }
        }
    }
}
