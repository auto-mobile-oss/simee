//! Makes the committed recordings (#6294, #6295) in `testdata/recordings/v1/`: what a player and a reader's
//! tests open instead of a device's recording. No device, no person's data, no host path: the picture is
//! drawn here and every row is made up, from fixed numbers. The three of a foldable are made here, the small
//! ones, each a state or a form of docs/recording-format.md, in `make_corpus/small.rs`.
//!
//! ```text
//! cargo run -p simee-recording --example make_corpus                  # writes testdata/recordings/v1/
//! cargo run -p simee-recording --example make_corpus -- <dir>         # the same recordings, elsewhere
//! cargo run -p simee-recording --example make_corpus -- --long <dir>  # <dir>/long/: 30 minutes, 100,000 rows
//! ```
//!
//! - `fold-duo`: an iPhone Duo as a player gets it, a VP9 WebM; its hinge rows are as few as SpringBoard logs.
//! - `fold-duo-segments`: the same take before its transcode, H.264 segments with an init per picture size.
//! - `fold-pixel`: a Pixel Fold on emu, a WebM; its hinge is read ten times a second. The angle is a ramp because
//!   this hinge is moved gradually: `fold` with `folded` sets it at once, and a recording of that has no rows between.
//!
//! **The hinge's rows** are what a source can know. The first comes a little after the start. A Duo's first says
//! what its lit screen says, as SpringBoard logs no pose at rest; on closing, both of its screens stay lit until
//! the sweep ends, so `outer` starts there. `moving` on a row takes the next reading to know.
//!
//! **The picture** has the display's name, the recording's time, the frame's number, the hinge's angle, a red
//! corner at the top left (yellow, blue and green follow clockwise) and a cross where each touch lands. Along the
//! bottom is a row of cells a program can read: white, black, the display (white is the inner one), then the
//! frame's number, 16 bits, highest first, white is 1. [`verify`] reads them back from every frame it wrote.
//!
//! **Encoders.** ffmpeg's libx264 and libvpx-vp9, one thread each and in its bitexact mode, from `SIMEE_FFMPEG` or
//! `PATH`; simee's own [`Fmp4Muxer`] makes the segments, and ffmpeg the WebM, as in a real transcode. The same ffmpeg
//! build gives the same bytes again; another may not (`testdata/recordings/provenance.jsonc` names the one used).

use std::collections::BTreeMap;
use std::error::Error;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{Value, json};
use sim_core::fold::{StockPosture, pixel_fold};
use sim_core::signposts::{Collected, Interval, export::perfetto};
use simee_recording::fmp4::{Fmp4Muxer, Sample as VideoSample, TIMESCALE, tick_floor_ns};
use simee_recording::recording::events::{Event, Flow, LogLine, Sample, encode};
use simee_recording::recording::track::TrackWriter;
use simee_recording::recording::{Manifest, SEGMENT_NS};
use simee_recording::{playback, webm};

#[path = "make_corpus/small.rs"]
mod small;

type Res<T> = Result<T, Box<dyn Error>>;

const MS: i64 = 1_000_000;
const SEC: i64 = 1_000 * MS;
const FPS: i64 = 30;
/// 2026-12-01 09:00:00 UTC, and a host clock that had run for 1000 s: made up, so that nothing depends on the host.
const ORIGIN_UNIX_NS: i64 = 1_796_115_600 * SEC;
const ORIGIN_MONO_NS: i64 = 1_000 * SEC;
/// Mach ticks in a nanosecond on Apple silicon, as a fraction: the stamps of the unified log are ticks.
const MACH_TICKS: (i64, i64) = (3, 125);
/// The rows of the long recording, all tracks together.
const LONG_ROWS: usize = 100_000;

fn main() -> Res<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let ffmpeg = sim_core::ffmpeg::locate().ok_or("no ffmpeg on PATH (or in SIMEE_FFMPEG)")?.0;
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["--long", dir] => make(&ffmpeg, Path::new(dir), &Spec::long())?,
        [] => short(&ffmpeg, &Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/recordings/v1"))?,
        [dir] if !dir.starts_with('-') => short(&ffmpeg, Path::new(dir))?,
        _ => return Err("usage: make_corpus [<dir> | --long <dir>]".into()),
    }
    Ok(())
}

fn short(ffmpeg: &Path, dir: &Path) -> Res<()> {
    for (name, id, device, body, webm) in [
        ("fold-duo", "6295", "00000000-0000-0000-0000-000000006295", &DUO, true),
        ("fold-duo-segments", "6296", "00000000-0000-0000-0000-000000006296", &DUO, false),
        ("fold-pixel", "6297", "Pixel_Fold", &PIXEL, true),
    ] {
        make(ffmpeg, dir, &Spec { name, id, device, body, webm, folds: SHORT, cycles: 1, span_ns: 6_500 * MS, rows: None })?;
    }
    small::make(ffmpeg, dir)
}

// ----- what is recorded

/// The longest side of any picture, as `record_start` is asked for one.
const MAX_SIZE: usize = 480;

/// A screen: its pixels on the device, and its picture's in the video: what sim-encode's `output_size` gives for
/// [`MAX_SIZE`], so the two screens' pictures have different scales, as in a real take.
struct Glass {
    px: (u32, u32),
    pic: (usize, usize),
}

struct Body {
    duo: bool,
    outer: Glass,
    inner: Glass,
}

const DUO: Body =
    Body { duo: true, outer: Glass { px: (1398, 2034), pic: (328, 480) }, inner: Glass { px: (2853, 2007), pic: (480, 336) } };
/// The outer picture has the shape emu draws (949x1840 of the inner scanout); apps and touches see 1080x2092.
const PIXEL: Body =
    Body { duo: false, outer: Glass { px: (1080, 2092), pic: (246, 480) }, inner: Glass { px: (2208, 1840), pic: (480, 400) } };

impl Body {
    fn glass(&self, inner: bool) -> &Glass {
        if inner { &self.inner } else { &self.outer }
    }

    /// The WebM's frame: large enough for either picture.
    fn canvas(&self) -> (usize, usize) {
        let (a, b) = (self.outer.pic, self.inner.pic);
        (a.0.max(b.0), a.1.max(b.1))
    }

    /// Where a display's picture lies in the WebM's frame: centered, on even pixels, never scaled.
    fn place(&self, inner: bool) -> (usize, usize) {
        let (c, p) = (self.canvas(), self.glass(inner).pic);
        ((c.0 - p.0) / 4 * 2, (c.1 - p.1) / 4 * 2)
    }
}

/// How long the device is closed, opens, stays open and closes, in one cycle.
#[derive(Clone, Copy)]
struct Folds {
    closed: i64,
    opening: i64,
    open: i64,
    closing: i64,
}

const SHORT: Folds = Folds { closed: SEC, opening: 2 * SEC, open: SEC, closing: 2 * SEC };

impl Folds {
    fn period(self) -> i64 {
        self.closed + self.opening + self.open + self.closing
    }
}

struct Spec {
    name: &'static str,
    /// The end of the recording's id, and the device's: no two recordings share a place in a store.
    id: &'static str,
    device: &'static str,
    body: &'static Body,
    /// The WebM, else H.264 segments.
    webm: bool,
    folds: Folds,
    cycles: i64,
    span_ns: i64,
    /// How many rows all tracks hold together: the logs fill up to it.
    rows: Option<usize>,
}

impl Spec {
    fn long() -> Spec {
        let folds = Folds { closed: 20 * SEC, opening: 2 * SEC, open: 36 * SEC, closing: 2 * SEC };
        Spec {
            name: "long",
            id: "6298",
            device: "00000000-0000-0000-0000-000000006298",
            body: &DUO,
            webm: true,
            folds,
            cycles: 30,
            span_ns: 1_800 * SEC,
            rows: Some(LONG_ROWS),
        }
    }

    /// A frame's time: the first is one frame after the origin, so a reader that forgets `offset_ns` is a frame off.
    fn frame_ns(n: i64) -> i64 {
        // Whole 90 kHz ticks, which is how the segments keep time.
        (n + 1) * (i64::from(TIMESCALE) / FPS) * SEC / i64::from(TIMESCALE)
    }

    fn frames(&self) -> i64 {
        (0..).take_while(|n| Self::frame_ns(*n) < self.span_ns).count() as i64
    }
}

/// One line of `device_state.jsonl`.
struct State {
    t: i64,
    angle: f64,
    moving: bool,
    inner: bool,
    /// The device's own words for the pose, where it has said some.
    said: Option<&'static str>,
}

/// When the first reading of the device comes.
const FIRST_READING: i64 = 20 * MS;

/// The hinge's rows: the first reading, then for each sweep its start, the readings in it and its end.
fn states(spec: &Spec) -> Vec<State> {
    let hinge = pixel_fold().hinge;
    let duo = spec.body.duo;
    let folded = |angle: f64| hinge.folded_at(angle as f32);
    let mut out = vec![State { t: FIRST_READING, angle: 0.0, moving: false, inner: false, said: None }];
    for cycle in 0..spec.cycles {
        let opens = cycle * spec.folds.period() + spec.folds.closed;
        let closes = opens + spec.folds.opening + spec.folds.open;
        for (from, to, t0, d) in [(0.0, 180.0, opens, spec.folds.opening), (180.0, 0.0, closes, spec.folds.closing)] {
            let opening = to > from;
            let mut row = |t, angle, moving, inner, said| out.push(State { t, angle, moving, inner, said });
            if duo {
                // The poses, their words and the angle the screens swap at are SpringBoard's own
                // (crates/sim-api/tests/fixtures/duo/), its 0.4 s sweep slowed down.
                let at = |angle: f64| t0 + (d as f64 * (angle - from) / (to - from)) as i64;
                if opening {
                    // A pose has words once the hinge has moved.
                    row(t0, from, true, false, (cycle > 0).then_some("fullyClosed"));
                    row(at(5.7), 5.7, true, false, Some("closed+toOpen"));
                    row(at(85.3), 85.3, true, true, Some("partiallyOpen+toOpen"));
                    row(t0 + d, to, false, true, Some("openFlat"));
                } else {
                    row(t0, from, true, true, Some("openFlat"));
                    row(at(166.6), 166.6, true, true, Some("partiallyOpen+toClosed"));
                    row(at(84.3), 84.3, true, true, Some("closed+toClosed"));
                    row(at(2.2), 2.2, true, true, Some("fullyClosed"));
                    row(t0 + d, to, false, false, Some("fullyClosed"));
                }
            } else {
                let steps = d / (100 * MS);
                for i in 0..=steps {
                    let angle = from + (to - from) * i as f64 / steps as f64;
                    row(t0 + i * 100 * MS, angle, i < steps, !folded(angle), None);
                }
            }
        }
    }
    out
}

fn posture(body: &Body, angle: f64) -> &'static str {
    if body.duo {
        // `fold`'s own bounds for a Duo.
        return if angle < 5.0 {
            "closed"
        } else if angle < 176.0 {
            "half_open"
        } else {
            "open"
        };
    }
    match pixel_fold().hinge.posture_at(angle as f32) {
        StockPosture::Closed => "closed",
        StockPosture::HalfOpen => "half_open",
        StockPosture::Open => "open",
        _ => "unknown",
    }
}

/// The row in force at `t`, and the angle on the line to the next one while the hinge moves.
fn state_at(states: &[State], t: i64) -> (&State, f64) {
    let i = states.partition_point(|s| s.t <= t).max(1) - 1;
    let s = &states[i];
    let angle = match states.get(i + 1) {
        Some(next) if s.moving => s.angle + (next.angle - s.angle) * (t - s.t) as f64 / (next.t - s.t).max(1) as f64,
        _ => s.angle,
    };
    (s, angle)
}

fn state_line(body: &Body, s: &State) -> Res<Vec<u8>> {
    let angle = (s.angle * 10.0).round() / 10.0;
    let (source, lit) = match body.duo {
        true if s.t == FIRST_READING => ("lit", "lit"),
        true => ("pose_log", "lit"),
        false => ("console", "console"),
    };
    let mut rest = json!({
        "angle": angle, "posture": posture(body, s.angle), "display": if s.inner { "inner" } else { "outer" },
        "rotation": 0, "screen": "on", "src": {"angle": source, "display": lit},
    });
    if s.moving {
        rest["moving"] = true.into();
    }
    if let Some(said) = s.said {
        rest["state"] = said.into();
    }
    t_first(s.t, &rest)
}

/// A line with `t` first, as every track has it.
fn t_first(t: i64, rest: &Value) -> Res<Vec<u8>> {
    let rest = serde_json::to_string(rest)?;
    Ok(format!("{{\"t\":{t},{}", &rest[1..]).into_bytes())
}

/// A small fixed sequence of numbers (an LCG): the same on every host and every run.
struct Numbers(u64);

impl Numbers {
    fn below(&mut self, n: u64) -> u64 {
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) % n.max(1)
    }
}

/// A touch as the picture shows it.
struct Touch {
    t: i64,
    end: i64,
    from: [f64; 2],
    to: [f64; 2],
}

struct Rows {
    events: Vec<Event>,
    touches: Vec<Touch>,
    logs: Vec<LogLine>,
    flows: Vec<Flow>,
    samples: Vec<Sample>,
}

/// Touches land on this line, in a part of the picture with nothing else in it.
const TOUCH_Y: f64 = 0.74;

fn rows(spec: &Spec, states: &[State]) -> Rows {
    let mut n = Numbers(6295);
    let (mut events, mut touches) = (Vec::new(), Vec::new());
    let app = "com.example.fixture";
    let device = spec.device;
    let px = |t: i64, x: f64| {
        let (w, h) = spec.body.glass(state_at(states, t).0.inner).px;
        [(x * f64::from(w)).round(), (TOUCH_Y * f64::from(h)).round()]
    };
    let event = |t: i64, d: Option<i64>, track: &str, kind: &str, src: &str, args: Value, ok: Option<bool>| Event {
        t,
        d_ns: d,
        track: track.into(),
        kind: kind.into(),
        src: src.into(),
        args,
        ok,
    };
    let tap = |events: &mut Vec<Event>, touches: &mut Vec<Touch>, t: i64, x: f64, src: &str| {
        let at = px(t, x);
        events.push(event(t, Some(9 * MS), "input", "tap", src, json!({"device": device, "x": at[0], "y": at[1]}), Some(true)));
        touches.push(Touch { t, end: t, from: at, to: at });
    };
    events.push(event(120 * MS, Some(180 * MS), "app", "launch", "api", json!({"device": device, "bundle_id": app}), Some(true)));
    let f = spec.folds;
    for cycle in 0..spec.cycles {
        let base = cycle * f.period();
        let opens = base + f.closed;
        let open = opens + f.opening;
        let closes = open + f.open;
        let closed = closes + f.closing;
        let fold = |folded: bool| {
            if spec.body.duo {
                json!({"device": device, "angle": if folded { 0 } else { 180 }})
            } else {
                json!({"device": device, "folded": folded})
            }
        };
        tap(&mut events, &mut touches, opens - 550 * MS, 0.3, "api");
        events.push(event(opens - 50 * MS, None, "marker", "marker", "api", json!({"label": "unfold"}), None));
        events.push(event(opens, Some(f.opening), "device", "fold", "api", fold(false), Some(true)));
        tap(&mut events, &mut touches, open + 100 * MS, 0.7, "mcp");
        let t = open + 250 * MS;
        let (from, to) = (px(t, 0.8), px(t, 0.2));
        let args = json!({"device": device, "x1": from[0], "y1": from[1], "x2": to[0], "y2": to[1], "duration_ms": 250});
        events.push(event(t, Some(250 * MS), "input", "swipe", "api", args, Some(true)));
        touches.push(Touch { t, end: t + 250 * MS, from, to });
        events.push(event(open + 560 * MS, Some(60 * MS), "input", "type", "api", json!({"device": device, "text": "hello"}), Some(true)));
        // A finger in the desktop's window: raw samples, not a call.
        let t = open + 700 * MS;
        let (from, to) = (px(t, 0.25), px(t, 0.55));
        for (i, phase) in ["down", "move", "move", "move", "up"].into_iter().enumerate() {
            let k = i as f64 / 4.0;
            let args = json!({"phase": phase, "x": (from[0] + (to[0] - from[0]) * k).round(), "y": from[1]});
            events.push(event(t + i as i64 * 40 * MS, None, "input", "touch", "desktop", args, None));
        }
        touches.push(Touch { t, end: t + 160 * MS, from, to });
        if spec.rows.is_some() {
            // Taps through the long open part, one of them held.
            for i in 0..(f.open - 4 * SEC) / SEC {
                tap(&mut events, &mut touches, open + 2 * SEC + i * SEC, 0.1 + n.below(80) as f64 / 100.0, "api");
            }
            let (t, at) = (closes - SEC, px(closes - SEC, 0.5));
            events.push(event(
                t,
                Some(700 * MS),
                "input",
                "tap",
                "api",
                json!({"device": device, "x": at[0], "y": at[1], "hold_ms": 700}),
                Some(true),
            ));
            touches.push(Touch { t, end: t + 700 * MS, from: at, to: at });
        }
        events.push(event(closes, Some(f.closing), "device", "fold", "api", fold(true), Some(true)));
        events.push(event(closed - 10 * MS, None, "marker", "marker", "api", json!({"label": "folded"}), None));
        let refused = json!({"device": device, "bundle_id": "com.example.missing"});
        events.push(event(closed.min(spec.span_ns - 100 * MS), Some(20 * MS), "app", "launch", "api", refused, Some(false)));
    }
    events.sort_by_key(|e| e.t);

    let flows = flows(spec, &mut n);
    let mut samples = Vec::new();
    for t in (0..spec.span_ns).step_by(SEC as usize).map(|t| t + 500 * MS).filter(|t| *t < spec.span_ns) {
        let moving = state_at(states, t).0.moving;
        let long = if moving { 3 + n.below(5) } else { n.below(2) } as f64;
        let cpu = if moving { 55.0 } else { 12.0 } + n.below(100) as f64 / 10.0;
        let footprint = (180_000_000 + (t / SEC % 120) * 400_000) as f64 + n.below(2_000_000) as f64;
        for (m, v) in [("frames.fps", 60.0 - long * 2.0), ("frames.long", long), ("cpu.pct", cpu), ("mem.footprint", footprint)] {
            samples.push(Sample { t, m: m.into(), v });
        }
    }
    let count = spec.rows.map_or(60, |all| all.saturating_sub(states.len() + events.len() + flows.len() + samples.len()));
    let logs = logs(spec, count, &mut n);
    Rows { events, touches, logs, flows, samples }
}

fn flows(spec: &Spec, n: &mut Numbers) -> Vec<Flow> {
    let every = 700 * MS;
    let mut out: Vec<Flow> = (0..(spec.span_ns - 500 * MS) / every)
        .map(|i| {
            let t = 200 * MS + i * every + n.below(200) as i64 * MS;
            let (method, path, status) = [
                ("GET", "/v1/items?page=1", Some(200)),
                ("GET", "/v1/images/cover.png", Some(200)),
                ("POST", "/v1/events", Some(204)),
                ("GET", "/v1/missing", Some(404)),
                ("GET", "/v1/items?page=2", Some(304)),
                ("PUT", "/v1/settings", Some(500)),
                ("GET", "/v1/slow", None),
            ][i as usize % 7];
            let ttfb = 20 + n.below(80) as i64;
            let end = (t + (ttfb + 30 + n.below(900) as i64) * MS).min(spec.span_ns - MS);
            Flow {
                t,
                end,
                method: method.into(),
                url: format!("https://api.example.com{path}"),
                status,
                // No answer, 204 and 304 have no body.
                bytes_in: if matches!(status, None | Some(204 | 304)) { 0 } else { 200 + n.below(90_000) },
                bytes_out: 180 + n.below(600),
                ttfb_ms: status.map(|_| ttfb as f64),
                http_version: None,
                headers: BTreeMap::from([("accept".into(), "application/json".into())]),
            }
        })
        .collect();
    // A flow is written when it ends, so starts are a little out of order, as in a real recording.
    out.sort_by_key(|f| f.end);
    out
}

/// A log line's own stamp at `t`: the unified log's in mach ticks, logcat's in nanoseconds.
fn log_stamp(t: i64, ticks: bool) -> i64 {
    let ns = ORIGIN_MONO_NS + t;
    if ticks { ns * MACH_TICKS.0 / MACH_TICKS.1 } else { ns }
}

fn logs(spec: &Spec, count: usize, n: &mut Numbers) -> Vec<LogLine> {
    let said = [
        ("I", "Fixture", "list drew 24 rows"),
        ("D", "Layout", "measured the root view"),
        ("I", "Network", "GET /v1/items finished"),
        ("D", "Fixture", "timer fired"),
        ("V", "Input", "a touch moved"),
        ("W", "Layout", "a pass took longer than one frame"),
        ("I", "Display", "the content size is unchanged"),
        ("E", "Network", "PUT /v1/settings answered 500"),
    ];
    (0..count as i64)
        .map(|i| {
            // One line in each equal part of the recording, so the lines are in order.
            let (from, to) = (spec.span_ns * i / count as i64, spec.span_ns * (i + 1) / count as i64);
            let t = from + n.below((to - from).max(1) as u64) as i64;
            // Errors and warnings are few.
            let pick = if n.below(12) == 0 { 5 + n.below(3) } else { n.below(5) } as usize;
            let (lvl, tag, msg) = said[pick];
            LogLine {
                t,
                src_t: Some(log_stamp(t, spec.body.duo)),
                lvl: lvl.into(),
                tag: tag.into(),
                pid: 4242,
                msg: format!("{msg} (line {i})"),
            }
        })
        .collect()
}

// ----- the picture

/// A color as BT.709 limited-range Y, Cb and Cr. The picture is drawn in these, so no converter's rounding is in it.
type Yuv = [u8; 3];

const fn yuv(r: i32, g: i32, b: i32) -> Yuv {
    [
        (16 + (1826 * r + 6142 * g + 620 * b) / 10_000) as u8,
        (128 + (-1006 * r - 3386 * g + 4392 * b) / 10_000) as u8,
        (128 + (4392 * r - 3989 * g - 403 * b) / 10_000) as u8,
    ]
}

const BLACK: Yuv = yuv(0, 0, 0);
const WHITE: Yuv = yuv(255, 255, 255);
const OUTER_BG: Yuv = yuv(12, 74, 110);
const INNER_BG: Yuv = yuv(112, 48, 16);
const CORNERS: [Yuv; 4] = [yuv(230, 30, 30), yuv(240, 200, 30), yuv(50, 110, 240), yuv(40, 180, 80)];

struct Picture {
    w: usize,
    h: usize,
    y: Vec<u8>,
    u: Vec<u8>,
    v: Vec<u8>,
}

impl Picture {
    fn new(w: usize, h: usize, c: Yuv) -> Picture {
        Picture { w, h, y: vec![c[0]; w * h], u: vec![c[1]; w * h / 4], v: vec![c[2]; w * h / 4] }
    }

    /// Fills a rectangle, on even pixels, clipped to the picture.
    fn rect(&mut self, x: usize, y: usize, w: usize, h: usize, c: Yuv) {
        let (x0, y0) = (x.min(self.w) / 2, y.min(self.h) / 2);
        let (x1, y1) = ((x + w).min(self.w) / 2, (y + h).min(self.h) / 2);
        for row in 2 * y0..2 * y1 {
            self.y[row * self.w + 2 * x0..row * self.w + 2 * x1].fill(c[0]);
        }
        for row in y0..y1 {
            let at = row * (self.w / 2);
            self.u[at + x0..at + x1].fill(c[1]);
            self.v[at + x0..at + x1].fill(c[2]);
        }
    }

    /// Text centered on the picture at `y`, in the largest even size up to `most` that fits.
    fn text(&mut self, y: usize, most: usize, text: &str) {
        let units = text.len() * 6 - 1;
        let size = ((self.w - 24) / units / 2 * 2).clamp(2, most);
        let left = (self.w - units * size) / 2;
        for (i, c) in text.chars().enumerate() {
            for (row, bits) in glyph(c).into_iter().enumerate() {
                for col in (0..5).filter(|col| bits >> (4 - col) & 1 == 1) {
                    self.rect(left + (i * 6 + col) * size, y + row * size, size, size, WHITE);
                }
            }
        }
    }

    fn put(&mut self, p: &Picture, x: usize, y: usize) {
        for row in 0..p.h {
            let at = (y + row) * self.w + x;
            self.y[at..at + p.w].copy_from_slice(&p.y[row * p.w..(row + 1) * p.w]);
        }
        let (cw, pw) = (self.w / 2, p.w / 2);
        for row in 0..p.h / 2 {
            let at = (y / 2 + row) * cw + x / 2;
            self.u[at..at + pw].copy_from_slice(&p.u[row * pw..(row + 1) * pw]);
            self.v[at..at + pw].copy_from_slice(&p.v[row * pw..(row + 1) * pw]);
        }
    }
}

/// A 5x7 letter, one row a number, the left pixel in bit 4.
fn glyph(c: char) -> [u8; 7] {
    match c {
        '0' => [14, 17, 19, 21, 25, 17, 14],
        '1' => [4, 12, 4, 4, 4, 4, 14],
        '2' => [14, 17, 1, 2, 4, 8, 31],
        '3' => [31, 2, 4, 2, 1, 17, 14],
        '4' => [2, 6, 10, 18, 31, 2, 2],
        '5' => [31, 16, 30, 1, 1, 17, 14],
        '6' => [6, 8, 16, 30, 17, 17, 14],
        '7' => [31, 1, 2, 4, 8, 8, 8],
        '8' => [14, 17, 17, 14, 17, 17, 14],
        '9' => [14, 17, 17, 15, 1, 2, 12],
        'D' => [30, 17, 17, 17, 17, 17, 30],
        'E' => [31, 16, 16, 30, 16, 16, 31],
        'F' => [31, 16, 16, 30, 16, 16, 16],
        'G' => [14, 17, 16, 23, 17, 17, 15],
        'I' => [14, 4, 4, 4, 4, 4, 14],
        'N' => [17, 17, 25, 21, 19, 17, 17],
        'O' => [14, 17, 17, 17, 17, 17, 14],
        'R' => [30, 17, 17, 30, 20, 18, 17],
        'T' => [31, 4, 4, 4, 4, 4, 4],
        'U' => [17, 17, 17, 17, 17, 17, 14],
        '.' => [0, 0, 0, 0, 0, 12, 12],
        _ => [0; 7],
    }
}

/// The cells along the bottom: white, black, the display, and the frame number's 16 bits.
const CELLS: usize = 19;
const CELL_H: usize = 16;

/// A cell's left edge and width, and the row's top.
fn cell(w: usize, h: usize, i: usize) -> (usize, usize, usize) {
    let size = (w - 24) / CELLS / 2 * 2;
    ((w - CELLS * size) / 4 * 2 + i * size, size, (h - 48) / 2 * 2)
}

fn draw(spec: &Spec, states: &[State], touches: &[Touch], n: i64) -> (bool, Picture) {
    let t = Spec::frame_ns(n);
    let (state, angle) = state_at(states, t);
    let inner = state.inner;
    let glass = spec.body.glass(inner);
    let (w, h) = glass.pic;
    let mut p = Picture::new(w, h, if inner { INNER_BG } else { OUTER_BG });
    for (i, c) in CORNERS.into_iter().enumerate() {
        // Top left is the large one, so a turned or mirrored picture shows at a glance.
        let size = if i == 0 { 36 } else { 16 };
        let (right, bottom) = (i == 1 || i == 2, i >= 2);
        p.rect(if right { w - size } else { 0 }, if bottom { h - size } else { 0 }, size, size, c);
    }
    p.text(44, 6, if inner { "INNER" } else { "OUTER" });
    let ms = t / MS;
    p.text(100, 8, &format!("{:02}.{:03}", ms / 1000, ms % 1000));
    p.text(164, 4, &format!("F {n:05}"));
    p.text(202, 4, &format!("{angle:03.0} DEG"));
    for i in 0..CELLS {
        let (x, size, y) = cell(w, h, i);
        let on = match i {
            0 => true,
            1 => false,
            2 => inner,
            _ => n >> (CELLS - 1 - i) & 1 == 1,
        };
        p.rect(x, y, size, CELL_H, if on { WHITE } else { BLACK });
    }
    // How far the recording is.
    p.rect(20, h - 24, w - 40, 6, BLACK);
    p.rect(20, h - 24, ((w - 40) as i64 * t / spec.span_ns) as usize, 6, WHITE);

    let from = touches.partition_point(|x| x.t < t - 2 * SEC);
    for touch in touches[from..].iter().take_while(|x| x.t <= t + 200 * MS).filter(|x| t <= x.end + 300 * MS) {
        let k = ((t - touch.t) as f64 / (touch.end - touch.t).max(1) as f64).clamp(0.0, 1.0);
        let at = |i: usize, size: usize, px: u32| {
            let v = touch.from[i] + (touch.to[i] - touch.from[i]) * k;
            (v / f64::from(px) * size as f64) as usize
        };
        let (x, y) = (at(0, w, glass.px.0), at(1, h, glass.px.1));
        p.rect(x.saturating_sub(8), y.saturating_sub(1), 18, 2, WHITE);
        p.rect(x.saturating_sub(1), y.saturating_sub(8), 2, 18, WHITE);
    }
    (inner, p)
}

// ----- the encoders

/// Pipes `frames` as raw 4:2:0 into ffmpeg, which writes `out`.
fn encode_with(ffmpeg: &Path, (w, h): (usize, usize), args: &str, out: &Path, frames: impl Iterator<Item = Picture>) -> Res<()> {
    let mut child = Command::new(ffmpeg)
        .args(["-y", "-hide_banner", "-loglevel", "error", "-f", "rawvideo", "-pix_fmt", "yuv420p", "-framerate", "30"])
        .args(["-color_range", "tv", "-colorspace", "bt709", "-color_primaries", "bt709", "-color_trc", "bt709"])
        .args(["-video_size", &format!("{w}x{h}"), "-i", "-", "-threads", "1", "-fflags", "+bitexact", "-flags:v", "+bitexact"])
        .args(args.split(' '))
        .arg(out)
        .stdin(Stdio::piped())
        .spawn()?;
    let mut pipe = child.stdin.take().ok_or("ffmpeg has no stdin")?;
    let mut sent = Ok(());
    for p in frames {
        sent = [&p.y, &p.u, &p.v].into_iter().try_for_each(|plane| pipe.write_all(plane));
        if sent.is_err() {
            break;
        }
    }
    drop(pipe);
    if !child.wait()?.success() {
        return Err("ffmpeg failed; its message is above".into());
    }
    Ok(sent?)
}

/// The access units of an Annex B stream whose every unit starts with a delimiter.
fn access_units(stream: &[u8]) -> Vec<&[u8]> {
    let mut starts: Vec<usize> = stream.windows(4).enumerate().filter(|(_, w)| *w == [0, 0, 1, 9]).map(|(i, _)| i).collect();
    starts.push(stream.len());
    starts.windows(2).map(|w| &stream[w[0]..w[1]]).collect()
}

/// A run of frames that show one display.
struct Run {
    inner: bool,
    first: i64,
    end: i64,
}

fn runs(spec: &Spec, states: &[State]) -> Vec<Run> {
    let mut out: Vec<Run> = Vec::new();
    for n in 0..spec.frames() {
        let inner = state_at(states, Spec::frame_ns(n)).0.inner;
        match out.last_mut() {
            Some(r) if r.inner == inner => r.end = n + 1,
            _ => out.push(Run { inner, first: n, end: n + 1 }),
        }
    }
    out
}

/// Frames `first..end`, all of one size.
struct Stretch {
    size: (usize, usize),
    first: i64,
    end: i64,
}

/// The video's clock: when frame `n` is on it, and where a ring save's origin is on it (none in a take, whose
/// index has the times as they were).
struct Times<'a> {
    pts: &'a dyn Fn(i64) -> i64,
    base_ns: Option<u64>,
}

fn write_segments(ffmpeg: &Path, dir: &Path, spec: &Spec, states: &[State], touches: &[Touch], runs: &[Run]) -> Res<u64> {
    let stretches: Vec<Stretch> = runs.iter().map(|r| Stretch { size: spec.body.glass(r.inner).pic, first: r.first, end: r.end }).collect();
    segments(ffmpeg, dir, &stretches, &Times { pts: &Spec::frame_ns, base_ns: None }, |n| draw(spec, states, touches, n).1)
}

/// `video/` as the recorder writes it: a segment is cut at the first IDR past 1.5 s, and where the picture's size
/// changes, which also starts a new init segment. One muxer makes them all, as there, so a later init's `avc1` box
/// still says the first picture's size and its SPS the true one.
fn segments(ffmpeg: &Path, dir: &Path, runs: &[Stretch], times: &Times<'_>, picture: impl Fn(i64) -> Picture) -> Res<u64> {
    let video = dir.join("video");
    fs::create_dir_all(&video)?;
    let (w, h) = runs[0].size;
    let mut muxer = Fmp4Muxer::new(w as u16, h as u16, TIMESCALE);
    let (mut seq, mut bytes, mut index) = (0u32, 0, String::new());
    // A save's are what a reader gets: a sample's `tfdt` read back, less the base.
    let at = |t: u64| times.base_ns.map_or(t, |base| tick_floor_ns(t, TIMESCALE).saturating_sub(base));
    for run in runs {
        let raw = dir.join("run.h264");
        let args = "-c:v libx264 -preset veryslow -tune animation -profile:v baseline -crf 24 -g 30 -keyint_min 30 -sc_threshold 0 \
                    -x264-params aud=1:scenecut=0 -bsf:v filter_units=remove_types=6 -f h264";
        encode_with(ffmpeg, run.size, args, &raw, (run.first..run.end).map(&picture))?;
        let stream = fs::read(&raw)?;
        fs::remove_file(&raw)?;
        let units = access_units(&stream);
        if units.len() as i64 != run.end - run.first {
            return Err(format!("{} pictures came back as {} access units", run.end - run.first, units.len()).into());
        }
        let samples: Vec<VideoSample<'_>> = (run.first..)
            .zip(units)
            .map(|(n, annexb)| VideoSample {
                annexb,
                pts_ns: (times.pts)(n) as u64,
                keyframe: annexb.windows(4).any(|w| w[..3] == [0, 0, 1] && w[3] & 0x1f == 5),
            })
            .collect();
        let mut from = 0;
        while from < samples.len() {
            let start = samples[from].pts_ns;
            let cut = |s: &VideoSample<'_>| s.keyframe && s.pts_ns - start >= SEGMENT_NS - SEGMENT_NS / 4;
            let to = samples[from..].iter().position(cut).map_or(samples.len(), |i| from + i);
            let part = &samples[from..to];
            let made = muxer.segment(part, seq + 1)?;
            let mut line = json!({
                "seq": seq, "t_ns": at(start), "end_ns": at((times.pts)(run.first + to as i64) as u64), "bytes": made.media.len(),
                "idr_t_ns": part.iter().filter(|s| s.keyframe).map(|s| at(s.pts_ns)).collect::<Vec<_>>(), "samples": part.len(),
            });
            if let Some(init) = made.new_init {
                let name = if seq == 0 { "init.mp4".to_owned() } else { format!("init-{seq:06}.mp4") };
                if seq > 0 {
                    line["init"] = name.clone().into();
                }
                bytes += init.len() as u64;
                fs::write(video.join(name), init)?;
            }
            bytes += made.media.len() as u64;
            fs::write(video.join(format!("seg-{seq:06}.m4s")), made.media)?;
            index += &format!("{line}\n");
            seq += 1;
            from = to;
        }
    }
    fs::write(video.join("index.jsonl"), index)?;
    Ok(bytes)
}

/// The transcode's own settings, in one pass.
fn webm_args(speed: u8) -> String {
    format!(
        "-an -c:v libvpx-vp9 -b:v 0 -crf 36 -deadline good -cpu-used {speed} -row-mt 0 -tune-content screen -g 60 -auto-alt-ref 0 \
         -enc_time_base:v 1/1000 -f webm"
    )
}

fn write_webm(ffmpeg: &Path, dir: &Path, spec: &Spec, states: &[State], touches: &[Touch]) -> Res<u64> {
    let (w, h) = spec.body.canvas();
    // The long one is made faster.
    let args = webm_args(if spec.rows.is_some() { 5 } else { 2 });
    let pictures = (0..spec.frames()).map(|n| {
        let (inner, p) = draw(spec, states, touches, n);
        let mut canvas = Picture::new(w, h, BLACK);
        let (x, y) = spec.body.place(inner);
        canvas.put(&p, x, y);
        canvas
    });
    let out = dir.join("video.webm");
    encode_with(ffmpeg, (w, h), &args, &out, pictures)?;
    Ok(fs::metadata(out)?.len())
}

// ----- the files

fn write_track(path: &Path, lines: impl IntoIterator<Item = Res<(i64, Vec<u8>)>>) -> Res<usize> {
    let mut w = TrackWriter::open(path)?;
    let mut count = 0;
    for line in lines {
        let (t, line) = line?;
        w.append(t, &line)?;
        count += 1;
    }
    w.flush()?;
    Ok(count)
}

/// An empty directory `name` for a recording, in place of one this program made before.
fn fresh_dir(root: &Path, name: &str) -> Res<PathBuf> {
    let dir = root.join(name);
    if dir.exists() {
        // Only a recording this program made: a path given by mistake is left alone.
        let made = fs::read(dir.join("manifest.json")).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok());
        if made.is_none_or(|m| m["synthetic"] != true) {
            return Err(format!("{} is there and isn't a recording this program made", dir.display()).into());
        }
        fs::remove_dir_all(&dir)?;
    }
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

fn make(ffmpeg: &Path, root: &Path, spec: &Spec) -> Res<()> {
    let dir = fresh_dir(root, spec.name)?;
    let states = states(spec);
    let rows = rows(spec, &states);
    let runs = runs(spec, &states);
    let body = spec.body;
    let log = if body.duo { "unified-log" } else { "logcat" };
    let log_file = format!("logs/{log}.jsonl");
    write_track(&dir.join("device_state.jsonl"), states.iter().map(|s| Ok((s.t, state_line(body, s)?))))?;
    write_track(&dir.join("events.jsonl"), rows.events.iter().map(|e| Ok((e.t, encode(e)?))))?;
    write_track(&dir.join(&log_file), rows.logs.iter().map(|l| Ok((l.t, encode(l)?))))?;
    write_track(&dir.join("network/flows.jsonl"), rows.flows.iter().map(|f| Ok((f.t, encode(f)?))))?;
    write_track(&dir.join("perf/samples.jsonl"), rows.samples.iter().map(|s| Ok((s.t, encode(s)?))))?;
    let trace = write_trace(&dir, spec)?;

    let bytes = if spec.webm {
        write_webm(ffmpeg, &dir, spec, &states, &rows.touches)?
    } else {
        write_segments(ffmpeg, &dir, spec, &states, &rows.touches, &runs)?
    };
    let (w, h) = if spec.webm { body.canvas() } else { body.glass(runs[0].inner).pic };
    let mut video = json!({
        "state": if spec.webm { "webm" } else { "segments" }, "codec": if spec.webm { "vp9" } else { "h264" },
        "width": w, "height": h, "max_size": MAX_SIZE, "max_size_requested": MAX_SIZE, "offset_ns": Spec::frame_ns(0), "tfdt_base_ns": 0,
        "fps_max": FPS, "keyframe_interval_ms": 1000, "bitrate_min_bps": null, "bytes": bytes, "shared_encoder": false,
        // A take names its preset from the start; the transcode adds what ran.
        "transcode": {"preset": "size", "tool": if spec.webm { "ffmpeg" } else { "" }, "seconds": 0.0},
    });
    if spec.webm {
        video["file"] = "video.webm".into();
    }
    // A picture begins at its first frame's time as the file has it: a WebM's are whole milliseconds.
    let index = playback::read_index(&dir, &serde_json::from_value(video.clone())?)?;
    let times = index.times();
    let pictures: Vec<Value> = runs
        .iter()
        .map(|r| {
            let ((w, h), (x, y)) = (body.glass(r.inner).pic, body.place(r.inner));
            let mut p = json!({
                "t_ns": times[r.first as usize], "display": if r.inner { "inner" } else { "outer" }, "width": w, "height": h,
            });
            if spec.webm {
                p["rect"] = json!({"x": x, "y": y, "width": w, "height": h});
            }
            p
        })
        .collect();
    video["pictures"] = pictures.into();
    let (name, platform, sub, runtime, scale) =
        if body.duo { ("iPhone Duo", "ios", "ios", "iOS 27.2", 3.0) } else { ("Pixel Fold", "android", "android", "android-36", 2.625) };
    let display = |name: &str, g: &Glass| json!({"name": name, "width": g.px.0, "height": g.px.1});
    let mono = |t: i64| json!({"mono_ns": ORIGIN_MONO_NS + t, "unix_ns": ORIGIN_UNIX_NS + t});
    let manifest = json!({
        "schema_version": 1, "id": format!("rec-20261201T090000-{}", spec.id), "simee_version": "synthetic", "synthetic": true,
        "device": {
            "id": spec.device, "name": name, "platform": platform, "form_factor": "foldable", "sub_platform": sub, "runtime": runtime,
            "screen": {"width": body.outer.px.0, "height": body.outer.px.1, "scale": scale},
            "displays": [display("outer", &body.outer), display("inner", &body.inner)],
        },
        "state": "complete", "origin": {"kind": "manual", "reason": null}, "keep": true, "transcode_off": false,
        "label": format!("Synthetic: {}", spec.name),
        "span": {"t0_ns": 0, "t1_ns": spec.span_ns},
        "clock": {
            "base": "host-monotonic", "source": "CLOCK_UPTIME_RAW", "origin_mono_ns": ORIGIN_MONO_NS, "origin_unix_ns": ORIGIN_UNIX_NS,
            "snapshots": [mono(0), mono(spec.span_ns)],
        },
        "video": video,
        "tracks": {
            "events": {"file": "events.jsonl", "count": rows.events.len()},
            "logs": [{
                "source": log, "file": log_file, "count": rows.logs.len(), "clock": if body.duo { "host-ticks" } else { "guest-monotonic" },
            }],
            "network": {"file": "network/flows.jsonl", "count": rows.flows.len(), "bodies": false, "kind": "inspect"},
            "perf": {"file": "perf/samples.jsonl", "metrics": ["frames.fps", "frames.long", "cpu.pct", "mem.footprint"]},
            "device_state": {
                "file": "device_state.jsonl", "count": states.len(), "source": if body.duo { "pose_log" } else { "console" },
            },
        },
        "attachments": [trace],
        "markers": rows.events.iter().filter(|e| e.track == "marker").count(),
        "redaction": {"state": "raw", "rules": 0}, "warnings": [],
    });
    let text = serde_json::to_vec_pretty(&manifest)?;
    let read = Manifest::parse(&text)?;
    fs::write(dir.join("manifest.json"), [&text[..], b"\n"].concat())?;

    verify(ffmpeg, &dir, spec, &states, &read)?;
    let all = states.len() + rows.events.len() + rows.logs.len() + rows.flows.len() + rows.samples.len();
    println!("{}: {} frames, {bytes} bytes of video, {all} rows", dir.display(), spec.frames());
    Ok(())
}

/// The app's signposts as the attachment a real collection keeps, which fills the signposts row.
fn write_trace(dir: &Path, spec: &Spec) -> Res<Value> {
    let name = "signposts.perfetto-trace";
    let every = 1_500 * MS;
    let intervals = (0..(spec.span_ns - SEC) / every)
        .map(|i| {
            let begin = ORIGIN_MONO_NS + 300 * MS + i * every;
            let (name, d) = [("load", 420 * MS), ("layout", 90 * MS), ("sync", 800 * MS)][i as usize % 3];
            Interval {
                pid: 4242,
                subsystem: "com.example.fixture".into(),
                category: "work".into(),
                name: name.into(),
                id: i as u64 + 1,
                begin_s: begin as f64 / SEC as f64,
                end_s: (begin + d) as f64 / SEC as f64,
                message: String::new(),
            }
        })
        .collect();
    let stop = (ORIGIN_MONO_NS + spec.span_ns) as f64 / SEC as f64;
    fs::create_dir_all(dir.join("attachments"))?;
    fs::write(dir.join("attachments").join(name), perfetto(&Collected { intervals, ..Collected::default() }, stop))?;
    Ok(json!({
        "name": name, "path": format!("attachments/{name}"), "kind": "perfetto", "t0_ns": 0, "t1_ns": spec.span_ns, "source": "signposts",
    }))
}

// ----- reading it back

/// Reads the recording with simee's own readers, decodes every frame and compares its cells with what was drawn.
fn verify(ffmpeg: &Path, dir: &Path, spec: &Spec, states: &[State], m: &Manifest) -> Res<()> {
    let video = m.video.as_ref().ok_or("the manifest has no video")?;
    let index = playback::read_index(dir, video)?;
    if index.len() as i64 != spec.frames() {
        return Err(format!("{} frames in the index, not {}", index.len(), spec.frames()).into());
    }
    for (n, t) in (0..).zip(index.times()) {
        // A WebM keeps milliseconds.
        if t.abs_diff(Spec::frame_ns(n) as u64) > MS as u64 {
            return Err(format!("frame {n} is at {t} ns").into());
        }
    }
    if spec.webm {
        let file = dir.join("video.webm");
        let info = webm::parse(std::io::BufReader::new(fs::File::open(&file)?))?;
        let interval = (SEC / FPS) as u64;
        let expect = webm::Expect { span_ns: spec.span_ns as u64, offset_ns: video.offset_ns, frame_interval_ns: interval };
        webm::check(&info, expect).map_err(|e| format!("{e:?}"))?;
        return read_cells(ffmpeg, &file, spec.body.canvas(), 0..spec.frames(), |n| {
            let inner = state_at(states, Spec::frame_ns(n)).0.inner;
            (inner, spec.body.place(inner), spec.body.glass(inner).pic)
        });
    }
    let stretches: Vec<Stretch> =
        runs(spec, states).iter().map(|r| Stretch { size: spec.body.glass(r.inner).pic, first: r.first, end: r.end }).collect();
    check_segments(ffmpeg, dir, &stretches, |n| state_at(states, Spec::frame_ns(n)).0.inner)
}

/// Decodes `video/`: each run of segments with its init segment is a file of its own. `third` is a frame's third cell.
fn check_segments(ffmpeg: &Path, dir: &Path, runs: &[Stretch], third: impl Fn(i64) -> bool) -> Res<()> {
    let mut parts: Vec<Vec<u8>> = Vec::new();
    for line in fs::read_to_string(dir.join("video/index.jsonl"))?.lines() {
        let line: Value = serde_json::from_str(line)?;
        let init = line["init"].as_str().or(parts.is_empty().then_some("init.mp4"));
        if let Some(init) = init {
            parts.push(fs::read(dir.join("video").join(init))?);
        }
        let media = fs::read(dir.join(format!("video/seg-{:06}.m4s", line["seq"].as_u64().ok_or("no seq")?)))?;
        parts.last_mut().ok_or("no init segment")?.extend(media);
    }
    if parts.len() != runs.len() {
        return Err(format!("{} init segments for {} pictures", parts.len(), runs.len()).into());
    }
    for (part, run) in parts.iter().zip(runs) {
        let file = dir.join("part.mp4");
        fs::write(&file, part)?;
        let read = read_cells(ffmpeg, &file, run.size, run.first..run.end, |n| (third(n), (0, 0), run.size));
        fs::remove_file(&file)?;
        read?;
    }
    Ok(())
}

/// Decodes `file` and reads each frame's cells; `at` says which display frame `n` shows and where its picture lies.
fn read_cells(
    ffmpeg: &Path,
    file: &PathBuf,
    (w, h): (usize, usize),
    frames: std::ops::Range<i64>,
    at: impl Fn(i64) -> (bool, (usize, usize), (usize, usize)),
) -> Res<()> {
    let mut child = Command::new(ffmpeg)
        .args(["-hide_banner", "-loglevel", "error", "-i"])
        .arg(file)
        .args(["-fps_mode", "passthrough", "-pix_fmt", "yuv420p", "-f", "rawvideo", "-"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut out = child.stdout.take().ok_or("ffmpeg has no stdout")?;
    let mut frame = vec![0; w * h * 3 / 2];
    let mut wrong = None;
    for n in frames {
        out.read_exact(&mut frame).map_err(|e| format!("{}: frame {n}: {e}", file.display()))?;
        let (inner, (x, y), (pw, ph)) = at(n);
        let on = |i: usize| {
            let (cx, size, cy) = cell(pw, ph, i);
            frame[(y + cy + CELL_H / 2) * w + x + cx + size / 2] > 128
        };
        let number = (3..CELLS).fold(0, |v, i| v << 1 | i64::from(on(i)));
        if !on(0) || on(1) || on(2) != inner || number != n {
            wrong = wrong.or(Some(format!("{}: frame {n} reads {number}, inner {}", file.display(), on(2))));
        }
    }
    let more = std::io::copy(&mut out, &mut std::io::sink())?;
    if !child.wait()?.success() {
        return Err("ffmpeg failed; its message is above".into());
    }
    match wrong {
        Some(w) => Err(w.into()),
        None if more > 0 => Err(format!("{}: {more} bytes of frames too many", file.display()).into()),
        None => Ok(()),
    }
}
