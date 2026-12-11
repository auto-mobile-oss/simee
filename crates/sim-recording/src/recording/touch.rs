//! Touch indicators drawn from a recording's input events (#3006): where a viewer sees what was
//! tapped. Pure arithmetic over [`Event`]s: [`gestures`] reads the taps, long presses and swipes
//! of the `input` track, and [`marks`] says what is on the screen at a recorded time, so the same
//! take draws the same marks every time. The marks are drawn on the host over the frame and never
//! injected into the device, so the recording renders with or without them.
//!
//! - **Tap:** a ring that grows from half its size to full while it fades out over
//!   [`Style::fade_ms`].
//! - **Long press** (a `tap` held [`LONG_PRESS_MS`] or more): a ring that stays at full size and
//!   opacity while the finger is down, then fades like a tap's.
//! - **Swipe or drag:** a ring at the finger and a trail behind it from where it started, which
//!   fades once the finger lifts.
//! - **Left out:** events that failed, on another display, and kinds with no position (`key`,
//!   `type`, raw `touch` samples, edge swipes).
//!
//! Coordinates are the recorded ones, in the screen's pixels; the caller divides by the frame's
//! size. Sizes are fractions of the frame's width, so a mark has the same look on any screen.

use serde_json::Value;

use super::events::Event;

/// A `tap` held this long (milliseconds) is a long press, as in the plan export.
pub const LONG_PRESS_MS: i64 = 500;

/// The points in a swipe's trail.
const TRAIL_POINTS: usize = 24;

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

/// The gestures of `events`' input track, in time order.
pub fn gestures(events: &[Event]) -> Vec<Gesture> {
    let mut out: Vec<Gesture> = events.iter().filter_map(gesture).collect();
    out.sort_by_key(|g| g.t_ns);
    out
}

fn gesture(e: &Event) -> Option<Gesture> {
    if e.track != "input" || e.ok == Some(false) {
        return None;
    }
    let a = &e.args;
    if a.get("display").and_then(Value::as_str).is_some_and(|d| d != "main") {
        return None;
    }
    let num = |k: &str| a.get(k).and_then(Value::as_f64);
    let span = e.d_ns.unwrap_or(0).max(0);
    match e.kind.as_str() {
        "tap" => {
            let at = [num("x")?, num("y")?];
            let hold = num("hold_ms").map_or(0, |h| h as i64);
            let kind = if hold >= LONG_PRESS_MS { Kind::LongPress } else { Kind::Tap };
            Some(Gesture { kind, t_ns: e.t, d_ns: hold.max(0) * 1_000_000, from: at, to: at })
        }
        "swipe" => {
            if a.get("edge").is_some_and(|v| !v.is_null()) {
                return None;
            }
            let ms = num("duration_ms").map_or(span, |d| d as i64 * 1_000_000);
            Some(Gesture { kind: Kind::Swipe, t_ns: e.t, d_ns: ms.max(1), from: [num("x1")?, num("y1")?], to: [num("x2")?, num("y2")?] })
        }
        _ => None,
    }
}

/// What is on the screen at `t_ns`.
pub fn marks(gestures: &[Gesture], style: &Style, t_ns: i64) -> Vec<Mark> {
    let fade = i64::from(style.fade_ms) * 1_000_000;
    // Gestures are in time order: stop at the first not yet begun.
    let live = gestures.iter().take_while(|g| g.t_ns <= t_ns).filter(|g| t_ns - (g.t_ns + g.d_ns) < fade);
    live.map(|g| mark(g, style, t_ns, fade)).collect()
}

fn mark(g: &Gesture, style: &Style, t_ns: i64, fade: i64) -> Mark {
    let down = t_ns - g.t_ns < g.d_ns;
    // 0 while the finger is down, then 0 to 1 over the fade.
    let gone = if down { 0.0 } else { (t_ns - (g.t_ns + g.d_ns)) as f32 / fade as f32 };
    let alpha = 1.0 - gone;
    match g.kind {
        Kind::Tap | Kind::LongPress => {
            // A tap has no down time: it grows as it fades. A long press holds its size.
            let grow = if g.kind == Kind::Tap { (t_ns - g.t_ns) as f32 / fade as f32 } else { 1.0 };
            Mark { at: g.from, size: style.size * (0.5 + 0.5 * grow.clamp(0.0, 1.0)), alpha, trail: Vec::new() }
        }
        Kind::Swipe => {
            let progress = ((t_ns - g.t_ns) as f64 / g.d_ns as f64).clamp(0.0, 1.0);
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
        let kinds: Vec<_> = g.iter().map(|g| (g.t_ns / MS, g.kind)).collect();
        assert_eq!(kinds, [(100, Kind::Tap), (500, Kind::LongPress), (600, Kind::Tap), (900, Kind::Swipe)]);
        assert_eq!(g[1].d_ns, 800 * MS);
        assert_eq!(g[3].to, [10.0, 20.0]);
    }

    #[test]
    fn a_tap_grows_and_fades_then_is_gone() {
        let g = gestures(&[input(100, "tap", json!({"x": 5, "y": 6}), None)]);
        let s = Style { fade_ms: 400, ..Style::default() };
        assert!(marks(&g, &s, 99 * MS).is_empty(), "nothing before the tap");
        let first = &marks(&g, &s, 100 * MS)[0];
        assert_eq!((first.alpha, first.size, first.at), (1.0, s.size * 0.5, [5.0, 6.0]));
        let mid = &marks(&g, &s, 300 * MS)[0];
        assert!((mid.alpha - 0.5).abs() < 1e-6 && (mid.size - s.size * 0.75).abs() < 1e-6);
        assert!(marks(&g, &s, 500 * MS).is_empty(), "faded out after fade_ms");
    }

    #[test]
    fn a_long_press_holds_then_fades() {
        let g = gestures(&[input(0, "tap", json!({"x": 5, "y": 6, "hold_ms": 1000}), None)]);
        let s = Style { fade_ms: 200, ..Style::default() };
        for t in [1, 500, 999] {
            let m = &marks(&g, &s, t * MS)[0];
            assert_eq!((m.alpha, m.size), (1.0, s.size));
        }
        assert!((marks(&g, &s, 1100 * MS)[0].alpha - 0.5).abs() < 1e-6);
        assert!(marks(&g, &s, 1200 * MS).is_empty());
    }

    #[test]
    fn a_swipe_leads_with_a_ring_and_trails_behind_it() {
        let g = gestures(&[input(0, "swipe", json!({"x1": 0, "y1": 0, "x2": 100, "y2": 0, "duration_ms": 200}), None)]);
        let s = Style { fade_ms: 100, ..Style::default() };
        let half = &marks(&g, &s, 100 * MS)[0];
        assert_eq!(half.at, [50.0, 0.0]);
        assert_eq!(half.alpha, 1.0);
        assert_eq!(half.trail.first(), Some(&[0.0, 0.0]));
        assert_eq!(half.trail.last(), Some(&[50.0, 0.0]));
        assert!(half.trail.windows(2).all(|w| w[0][0] <= w[1][0]));
        let after = &marks(&g, &s, 250 * MS)[0];
        assert_eq!((after.at, after.alpha), ([100.0, 0.0], 0.5));
        assert!(marks(&g, &s, 300 * MS).is_empty());
    }

    #[test]
    fn marks_are_a_function_of_time_alone() {
        let g = gestures(&[
            input(0, "tap", json!({"x": 1, "y": 2}), None),
            input(50, "swipe", json!({"x1": 0, "y1": 0, "x2": 9, "y2": 9}), Some(100)),
        ]);
        let s = Style::default();
        assert_eq!(marks(&g, &s, 120 * MS), marks(&g, &s, 120 * MS));
        assert_eq!(marks(&g, &s, 120 * MS).len(), 2);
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
}
