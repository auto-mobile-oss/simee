//! The always-on frame monitor (#665): how often a device presents frames, how evenly, and how
//! many came late, from the host-side timestamps of the frames simee already sees. Android's
//! emu stamps each frame the guest posts (its `FrameStore`); on iOS it is the framebuffer's frame
//! callback. Nothing runs in the device, and nothing is read from it.
//!
//! A [`FrameMonitor`] keeps the last [`RING`] presentation times in a buffer it allocates once:
//! [`FrameMonitor::record`] is two stores and an add, with no allocation, lock or syscall of its
//! own. [`FrameMonitor::rollup`] reads them back over a short window (at most [`MAX_WINDOW_S`])
//! into a [`Rollup`]: frames per second over the last second, interval percentiles, long frames
//! and idle time, sorting on the stack.
//!
//! **Long frames.** An interval is a long frame when it is over [`LONG_FACTOR`] vsync intervals
//! while the screen keeps changing: at most [`STALL_MAX_MS`], and between two intervals of at most
//! [`BURST_GAP_MS`] (an animation ran before it and after it: a hitch inside it, not the wait
//! before its first frame or after its last). A gap with no
//! animation on either side is a still screen, not jank: a caret blinking every 500 ms is idle,
//! and so is the wait before the first frame after a tap. The [`Jank`] levels that color it are
//! shared by the framerate HUD (#667) and the budgets (#670).
//!
//! **Video cadence.** A video's own frame rate on a 60 Hz panel is steady, not jank: 24 fps is
//! 2:3 pulldown (33 and 50 ms intervals alternating), 25 fps is 2,3,2,2,3, 30 fps is 2:2. Intervals
//! of two or three vsyncs that repeat with a period of up to [`CADENCE_PERIOD_MAX`] intervals, for at
//! least [`CADENCE_RUN_MS`], are on the cadence and not long frames; a frame that breaks it (a
//! dropped frame, a late one, a freeze) still is. Runs a few intervals apart (the hitch itself)
//! join. Without a hint only a *mixed* 2,3 pattern is taken for video: a UI never produces
//! pulldown, but a steady 30 fps UI scroll is the same 2:2 stream as 30 fps video and must still
//! count. A caller that knows the content is video says so with [`Content::Video`]
//! ([`FrameMonitor::rollup_with`]), which recognizes uniform cadences too, after [`HINTED_RUN_MS`].
//!
//! **Idle.** A screen that animated nothing in the last second reads [`Rollup::idle`], not
//! `0 fps`: nothing presented, or only a slow steady tick (iOS 26.5's 10 Hz still-screen
//! callback, a caret) with no interval within [`BURST_GAP_MS`]; `idle_s` is the window's time outside animations.
//!
//! **Series.** [`Rollup::samples`] names the metrics the time-series store (#664) records
//! (`frames.fps`, `frames.interval_p95_ms`, `frames.long`, `frames.idle_s`), and [`SeriesSink`] is
//! the narrow seam a store plugs in through.
//!
//! The console line ([`Rollup::to_line`], [`Rollup::parse_line`]) is how emu serves a rollup on
//! its console (`frames stats [window_s]`) to `sim-android`, and so to the API and the desktop.

use std::sync::OnceLock;
use std::time::Instant;

/// Presentation times a monitor keeps: 10 s at 200 frames per second.
pub const RING: usize = 2048;
/// The default rollup window, in seconds.
pub const DEFAULT_WINDOW_S: f64 = 5.0;
/// The longest rollup window, in seconds: what [`RING`] holds at the fastest panels.
pub const MAX_WINDOW_S: f64 = 10.0;
/// An interval over this many vsync intervals is a long frame (within an animation).
pub const LONG_FACTOR: f64 = 1.5;
/// An interval at most this long belongs to an animation: the frames on both sides of a long
/// frame inside one were moving. Under iOS 26.5's 10 Hz still-screen callback (100 ms), so a
/// still screen's ticks are neither animation nor long frames; an animation runs at 20 fps or more.
pub const BURST_GAP_MS: f64 = 50.0;
/// Slack on [`BURST_GAP_MS`]: three 60 Hz vsyncs are 50.000001 ms in nanoseconds, and a 24 fps
/// video's 2:3 cadence is made of them, so a drop beside one is still inside the animation.
const BURST_SLACK_MS: f64 = 1.0;
/// The longest interval that still counts as a (very) long frame; longer is a still screen.
pub const STALL_MAX_MS: f64 = 1000.0;
/// How many intervals a repeating video cadence may take to repeat: 25 fps on 60 Hz is 2,3,2,2,3.
pub const CADENCE_PERIOD_MAX: usize = 5;
/// How long a cadence must hold, unhinted, to be taken for video: 3 s, 72 frames at 24 fps. A chosen
/// bound, not a measurement: long enough that a few intervals which happen to alternate are not
/// a cadence, short enough that a clip is recognized within the HUD's 5 s window.
pub const CADENCE_RUN_MS: f64 = 3000.0;
/// The same when the caller says the content is video: only enough to know the cadence is steady.
pub const HINTED_RUN_MS: f64 = 1000.0;
/// How far an interval may be from a whole number of vsyncs and still be on a cadence, in vsyncs.
const CADENCE_TOL: f64 = 0.3;
/// How many off-cadence intervals may sit between two cadence runs of one clip.
const CADENCE_GAP_MAX: usize = 2;
/// The refresh rate assumed when the device doesn't say (both platforms' default).
pub const DEFAULT_VSYNC_HZ: f64 = 60.0;
/// The HUD turns amber at this many long frames in its window (#667, shared with #670's budgets).
pub const JANK_WARN: u32 = 1;
/// The HUD turns red at this many.
pub const JANK_BAD: u32 = 5;

/// Metric names in the time-series store (#664), the same on both platforms.
pub const FPS: &str = "frames.fps";
pub const INTERVAL_P95_MS: &str = "frames.interval_p95_ms";
pub const LONG: &str = "frames.long";
pub const IDLE_S: &str = "frames.idle_s";
/// 1 when nothing moved in the last second ([`Rollup::idle`]), so its [`FPS`] says nothing of how
/// smoothly the device draws; else 0.
pub const STILL: &str = "frames.still";
/// Every metric [`Rollup::samples`] gives, in its order.
pub const METRICS: [&str; 5] = [FPS, INTERVAL_P95_MS, LONG, IDLE_S, STILL];

const NS_PER_S: f64 = 1e9;
const NS_PER_MS: f64 = 1e6;

/// Nanoseconds on this process's monotonic clock (since its first call): the time base a monitor
/// is fed with outside tests.
pub fn now_ns() -> u64 {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    EPOCH.get_or_init(Instant::now).elapsed().as_nanos() as u64
}

/// What the caller knows of the content on screen, for judging cadences.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Content {
    /// Nothing: only a mixed 2,3 pulldown cadence is taken for video.
    #[default]
    Auto,
    /// Video is playing (say, a guest video layer): uniform cadences, 30 fps 2:2 too, are steady.
    Video,
    /// A UI: no cadence excuses a long frame.
    Ui,
}

/// Marks in `out[i]` (a bitmask: 1 for two vsyncs, 2 for three; 0 not steady) the intervals of
/// `all` (oldest first, ms) that sit on a video cadence of at least `min_run_ms`; see the module
/// docs. `require_mixed`: only runs holding both two- and three-vsync intervals.
fn mark_cadence(all: &[f64], vsync_ms: f64, require_mixed: bool, min_run_ms: f64, out: &mut [u8]) {
    let n = all.len();
    let mut m = [0u8; RING];
    for (i, &iv) in all.iter().enumerate() {
        let q = (iv / vsync_ms).round();
        if (q == 2.0 || q == 3.0) && (iv - q * vsync_ms).abs() <= CADENCE_TOL * vsync_ms {
            m[i] = q as u8;
        }
    }
    let mut cand = [false; RING];
    for p in 1..=CADENCE_PERIOD_MAX {
        let mut start = 0;
        for i in 0..=n {
            let broke = i == n || m[i] == 0 || (i >= start + p && m[i] != m[i - p]);
            if !broke {
                continue;
            }
            let run = &m[start.min(i)..i];
            let mixed = run.contains(&2) && run.contains(&3);
            if run.len() >= 2 * p && (mixed || !require_mixed) {
                cand[start..i].fill(true);
            }
            start = if i < n && m[i] != 0 { i } else { i + 1 };
        }
    }
    // Runs a few intervals apart are one clip; it counts when the runs add up to `min_run_ms`.
    let bit = |v: u8| 1u8 << (v - 2);
    let mut i = 0;
    while i < n {
        if !cand[i] {
            i += 1;
            continue;
        }
        let (first, mut last, mut dur, mut mask) = (i, i, 0.0, 0u8);
        let mut j = i;
        while j < n && j <= last + CADENCE_GAP_MAX {
            if cand[j] {
                last = j;
                dur += all[j];
                mask |= bit(m[j]);
            }
            j += 1;
        }
        if dur >= min_run_ms {
            for k in first..=last {
                if cand[k] {
                    out[k] = mask;
                }
            }
        }
        i = last + 1;
    }
    // A cadence's first and last intervals, which no full period vouches for, and a frame the
    // cadence itself may hold (a 3 in 2:3), follow their steady neighbor; a value the clip
    // never had (a 3 in 30 fps) does not.
    let ok = |k: usize, mask: u8| m[k] != 0 && mask & bit(m[k]) != 0;
    for k in 1..n {
        if out[k] == 0 && out[k - 1] != 0 && ok(k, out[k - 1]) {
            out[k] = out[k - 1];
        }
    }
    for k in (0..n.saturating_sub(1)).rev() {
        if out[k] == 0 && out[k + 1] != 0 && ok(k, out[k + 1]) {
            out[k] = out[k + 1];
        }
    }
}

/// The last [`RING`] presentation times of one display, oldest overwritten first.
#[derive(Clone, Debug)]
pub struct FrameMonitor {
    /// Presentation times in ns, a ring: the next one goes at `head`.
    times: Box<[u64]>,
    head: usize,
    /// How many of `times` hold a frame (at most [`RING`]).
    len: usize,
    /// Every frame recorded.
    total: u64,
    /// When the monitor started watching (ns).
    started: u64,
    vsync_hz: f64,
}

/// A window of a monitor's frames, read back.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Rollup {
    /// Frames presented in the last second (over the time watched, when that is shorter).
    pub fps: f64,
    /// Frames presented in the window.
    pub frames: u32,
    /// The window's length in seconds: the one asked for, or how long the monitor has watched
    /// if that is shorter.
    pub window_s: f64,
    /// Percentiles of the window's frame intervals within animations, in ms; `None` with fewer
    /// than two such frames.
    pub interval_p50_ms: Option<f64>,
    pub interval_p95_ms: Option<f64>,
    pub interval_p99_ms: Option<f64>,
    /// Long frames in the window (see the module docs).
    pub long: u32,
    /// Seconds of the window outside animations.
    pub idle_s: f64,
    /// No animation in the last second (nothing presented, or only slow ticks): a still screen.
    pub idle: bool,
    /// The refresh rate long frames are judged against.
    pub vsync_hz: f64,
    /// Every frame the monitor has seen.
    pub total: u64,
    /// Seconds the monitor has watched.
    pub since_s: f64,
}

/// How many long frames a window had, as the HUD colors it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Jank {
    /// None: green.
    Smooth,
    /// At least [`JANK_WARN`]: amber.
    Some,
    /// At least [`JANK_BAD`]: red.
    Bad,
}

impl Jank {
    pub fn of(long: u32) -> Jank {
        match long {
            n if n >= JANK_BAD => Jank::Bad,
            n if n >= JANK_WARN => Jank::Some,
            _ => Jank::Smooth,
        }
    }
}

/// Where per-second rollups go: the time-series store (#664) implements it, and whoever holds a
/// monitor calls [`SeriesSink::append`] with [`Rollup::samples`] of a 1 s window once a second.
/// It is the only thing the monitors know of the store.
pub trait SeriesSink: Send + Sync {
    /// The samples of device `device` (its UDID or AVD name) at `unix_ms`.
    fn append(&self, device: &str, unix_ms: u64, samples: &[(&'static str, f64)]);

    /// Samples whose names are built per series (an app's, `sim_core::app_usage::metric`, #666).
    /// A sink that doesn't record them leaves this as it is.
    fn append_named(&self, _device: &str, _unix_ms: u64, _samples: &[(String, f64)]) {}
}

/// A 60 Hz display's monitor, watching from now ([`now_ns`]).
impl Default for FrameMonitor {
    fn default() -> FrameMonitor {
        FrameMonitor::new(DEFAULT_VSYNC_HZ, now_ns())
    }
}

impl FrameMonitor {
    /// A monitor for a display refreshing at `vsync_hz` (≤ 0: [`DEFAULT_VSYNC_HZ`]), watching
    /// from `now_ns`. Its only allocation.
    pub fn new(vsync_hz: f64, now_ns: u64) -> FrameMonitor {
        let vsync_hz = if vsync_hz > 0.0 && vsync_hz.is_finite() { vsync_hz } else { DEFAULT_VSYNC_HZ };
        FrameMonitor { times: vec![0; RING].into_boxed_slice(), head: 0, len: 0, total: 0, started: now_ns, vsync_hz }
    }

    /// A frame was presented at `t_ns`. A time before the last one recorded (a clock that went
    /// back) is taken as the last one's.
    #[inline]
    pub fn record(&mut self, t_ns: u64) {
        let last = if self.len == 0 { 0 } else { self.times[(self.head + RING - 1) % RING] };
        self.times[self.head] = t_ns.max(last);
        self.head = (self.head + 1) % RING;
        self.len = (self.len + 1).min(RING);
        self.total += 1;
    }

    pub fn total(&self) -> u64 {
        self.total
    }

    pub fn vsync_hz(&self) -> f64 {
        self.vsync_hz
    }

    /// Judges long frames against `hz` from now on (a display whose rate became known).
    pub fn set_vsync_hz(&mut self, hz: f64) {
        if hz > 0.0 && hz.is_finite() {
            self.vsync_hz = hz;
        }
    }

    /// The `i`th newest time (0: the newest); `i < len`.
    fn newest(&self, i: usize) -> u64 {
        self.times[(self.head + RING - 1 - i) % RING]
    }

    /// The frames of the last `window_s` seconds (clamped to (0, [`MAX_WINDOW_S`]]) at `now_ns`.
    /// Allocates nothing: the intervals are sorted on the stack.
    pub fn rollup(&self, now_ns: u64, window_s: f64) -> Rollup {
        self.rollup_with(now_ns, window_s, Content::Auto)
    }

    /// [`FrameMonitor::rollup`], told what the content is (see [`Content`]).
    pub fn rollup_with(&self, now_ns: u64, window_s: f64, content: Content) -> Rollup {
        let window_s = if window_s.is_finite() && window_s > 0.0 { window_s.min(MAX_WINDOW_S) } else { DEFAULT_WINDOW_S };
        let since = now_ns.saturating_sub(self.started);
        let span = ((window_s * NS_PER_S) as u64).min(since);
        let from = now_ns.saturating_sub(span);
        let second = 1_000_000_000u64.min(since);
        // Frames in the window, newest first; and in the last second.
        let mut n = 0;
        while n < self.len && self.newest(n) > from {
            n += 1;
        }
        let mut last_second = 0u32;
        while (last_second as usize) < self.len && self.newest(last_second as usize) > now_ns.saturating_sub(second) {
            last_second += 1;
        }
        // Intervals ending at each frame in the window, oldest first: interval k is from frame
        // k to frame k + 1 of the window (the frame before the window starts the first one, when
        // the ring still has it).
        let mut ivs = [0f64; RING];
        let first = if n < self.len { n + 1 } else { n };
        let count = first.saturating_sub(1);
        for (k, iv) in ivs.iter_mut().take(count).enumerate() {
            let (a, b) = (self.newest(first - 1 - k), self.newest(first - 2 - k));
            *iv = b.saturating_sub(a) as f64 / NS_PER_MS;
        }
        let ivs = &ivs[..count];
        // Idle: no interval in the last second was within an animation.
        let moving = (0..last_second as usize).any(|i| {
            i + 1 < self.len && self.newest(i).saturating_sub(self.newest(i + 1)) as f64 / NS_PER_MS <= BURST_GAP_MS + BURST_SLACK_MS
        });
        let long_ms = LONG_FACTOR * 1000.0 / self.vsync_hz;
        // Which of the window's intervals sit on a video cadence: found over the whole ring, since
        // a cadence is judged by how long it has held. Interval `k` of the window is `len - first + k`
        // there. Skipped when nothing in the window is long.
        let mut steady = [0u8; RING];
        let off = self.len.saturating_sub(first);
        if content != Content::Ui && self.len >= 2 && ivs.iter().any(|&iv| iv > long_ms) {
            let mut all = [0f64; RING];
            let total = self.len - 1;
            for (i, iv) in all.iter_mut().take(total).enumerate() {
                *iv = self.newest(self.len - 2 - i).saturating_sub(self.newest(self.len - 1 - i)) as f64 / NS_PER_MS;
            }
            let (mixed, run) = if content == Content::Video { (false, HINTED_RUN_MS) } else { (true, CADENCE_RUN_MS) };
            mark_cadence(&all[..total], 1000.0 / self.vsync_hz, mixed, run, &mut steady[..total]);
        }
        let mut active = [0f64; RING];
        let (mut na, mut long, mut busy_ms) = (0usize, 0u32, 0f64);
        for (k, &iv) in ivs.iter().enumerate() {
            let near = |j: Option<usize>| j.and_then(|j| ivs.get(j)).is_some_and(|&x| x <= BURST_GAP_MS + BURST_SLACK_MS);
            let animating = iv <= BURST_GAP_MS + BURST_SLACK_MS || (iv <= STALL_MAX_MS && (near(k.checked_sub(1)) && near(Some(k + 1))));
            if !animating {
                continue;
            }
            if iv > long_ms && steady[off + k] == 0 {
                long += 1;
            }
            // Only the part of an interval inside the window is busy time.
            let start_in = if k == 0 && n < self.len { (self.newest(n - 1).saturating_sub(from)) as f64 / NS_PER_MS } else { iv };
            busy_ms += iv.min(start_in);
            active[na] = iv;
            na += 1;
        }
        let active = &mut active[..na];
        active.sort_unstable_by(f64::total_cmp);
        let pct = |p: f64| (na >= 1).then(|| active[((p * na as f64).ceil() as usize).clamp(1, na) - 1]);
        let window = span as f64 / NS_PER_S;
        let elapsed = second as f64 / NS_PER_S;
        Rollup {
            fps: if elapsed > 0.0 { f64::from(last_second) / elapsed } else { 0.0 },
            frames: n as u32,
            window_s: window,
            interval_p50_ms: pct(0.50),
            interval_p95_ms: pct(0.95),
            interval_p99_ms: pct(0.99),
            long,
            idle_s: (window - busy_ms / 1000.0).max(0.0),
            idle: !moving,
            vsync_hz: self.vsync_hz,
            total: self.total,
            since_s: since as f64 / NS_PER_S,
        }
    }
}

/// `-` for a missing value on the console line.
fn opt(v: Option<f64>) -> String {
    v.map_or_else(|| "-".to_owned(), |v| format!("{v:.2}"))
}

impl Rollup {
    /// How the HUD colors its long frames.
    pub fn jank(&self) -> Jank {
        Jank::of(self.long)
    }

    /// The store's samples of this rollup, named by [`METRICS`]. A missing p95 is 0.
    pub fn samples(&self) -> [(&'static str, f64); 5] {
        [
            (FPS, self.fps),
            (INTERVAL_P95_MS, self.interval_p95_ms.unwrap_or(0.0)),
            (LONG, f64::from(self.long)),
            (IDLE_S, self.idle_s),
            (STILL, f64::from(u8::from(self.idle))),
        ]
    }

    /// One `key=value` line, as emu's `frames stats` answers: `fps`, `frames`, `window_s`,
    /// `p50_ms`, `p95_ms`, `p99_ms` (`-` when unknown), `long`, `idle_s`, `idle` (0 or 1),
    /// `vsync_hz`, `total`, `since_s`.
    pub fn to_line(&self) -> String {
        format!(
            "fps={:.2} frames={} window_s={:.3} p50_ms={} p95_ms={} p99_ms={} long={} idle_s={:.3} idle={} vsync_hz={} total={} since_s={:.3}",
            self.fps,
            self.frames,
            self.window_s,
            opt(self.interval_p50_ms),
            opt(self.interval_p95_ms),
            opt(self.interval_p99_ms),
            self.long,
            self.idle_s,
            u8::from(self.idle),
            self.vsync_hz,
            self.total,
            self.since_s,
        )
    }

    /// Parses [`Rollup::to_line`]'s line. Unknown keys are skipped (a newer emu may add some);
    /// a missing or malformed known key is an error naming it.
    pub fn parse_line(line: &str) -> Result<Rollup, String> {
        let get = |key: &str| -> Result<&str, String> {
            line.split_whitespace()
                .find_map(|kv| kv.strip_prefix(key).and_then(|v| v.strip_prefix('=')))
                .ok_or_else(|| format!("frame stats: no `{key}` in `{line}`"))
        };
        let num = |key: &str| -> Result<f64, String> {
            let v = get(key)?;
            v.parse::<f64>().ok().filter(|v| v.is_finite()).ok_or_else(|| format!("frame stats: bad `{key}={v}`"))
        };
        let maybe = |key: &str| -> Result<Option<f64>, String> { if get(key)? == "-" { Ok(None) } else { num(key).map(Some) } };
        Ok(Rollup {
            fps: num("fps")?,
            frames: num("frames")? as u32,
            window_s: num("window_s")?,
            interval_p50_ms: maybe("p50_ms")?,
            interval_p95_ms: maybe("p95_ms")?,
            interval_p99_ms: maybe("p99_ms")?,
            long: num("long")? as u32,
            idle_s: num("idle_s")?,
            idle: num("idle")? != 0.0,
            vsync_hz: num("vsync_hz")?,
            total: num("total")? as u64,
            since_s: num("since_s")?,
        })
    }
}

/// Tier B (#665): an Android app's own frame report, `dumpsys gfxinfo <package>`: what its
/// renderer measured of each frame since the stats were last reset (or the app started). Read only
/// while something asks for it; the host-side [`Rollup`] is the always-on tier.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct AppFrameStats {
    pub package: String,
    pub total_frames: u64,
    pub janky_frames: u64,
    /// `None` when no frame has been rendered since the reset.
    pub janky_pct: Option<f64>,
    pub p50_ms: Option<f64>,
    pub p90_ms: Option<f64>,
    pub p95_ms: Option<f64>,
    pub p99_ms: Option<f64>,
    pub missed_vsync: u64,
    pub high_input_latency: u64,
    pub slow_ui_thread: u64,
    pub slow_bitmap_uploads: u64,
    pub slow_draw_commands: u64,
    pub deadline_missed: u64,
}

/// A gap between two of an app's frames this long is an idle app, not a slow frame: both platforms' `frame_stats` count it
/// and leave it out.
pub const IDLE_GAP_NS: u64 = 250_000_000;

/// How often an app drew while something moved: the idle time between its animations left out ([`IDLE_GAP_NS`]).
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Moving {
    /// Frames a second over `moving_s`; `None` when no two frames came within [`IDLE_GAP_NS`].
    pub fps_moving: Option<f64>,
    /// The time those frames took, seconds.
    pub moving_s: f64,
    /// Gaps of [`IDLE_GAP_NS`] or more, left out.
    pub idle_gaps: u64,
}

impl Moving {
    /// Of frames that ended at `ends` (ns, ascending).
    pub fn of(ends: &[u64]) -> Moving {
        let (mut frames, mut ns, mut idle_gaps) = (0u64, 0u64, 0);
        for w in ends.windows(2) {
            match w[1].saturating_sub(w[0]) {
                gap if gap >= IDLE_GAP_NS => idle_gaps += 1,
                gap => {
                    frames += 1;
                    ns += gap;
                }
            }
        }
        let round = |v: f64, k: f64| (v * k).round() / k;
        let moving_s = ns as f64 / NS_PER_S;
        Moving { fps_moving: (ns > 0).then(|| round(frames as f64 / moving_s, 10.0)), moving_s: round(moving_s, 1000.0), idle_gaps }
    }

    /// Of `dumpsys gfxinfo <package> framestats`: each of the app's windows lists its last 120 frames since the reset, and the
    /// window that drew the most is the one read (two windows often draw for the same refresh). `None` when no window lists a frame.
    pub fn parse_framestats(out: &str) -> Option<Moving> {
        /// `FrameInfoFlags::SkippedFrame`: nothing was drawn.
        const SKIPPED: u64 = 1 << 3;
        // Each table stands between two marker lines.
        let windows = out.split("---PROFILEDATA---").skip(1).step_by(2);
        let ends = windows.filter_map(|table| {
            let mut rows = table.trim().lines().map(|l| l.trim().split(',').collect::<Vec<_>>());
            let header = rows.next()?;
            let column = |name: &str| header.iter().position(|c| *c == name);
            let (flags, done) = (column("Flags")?, column("FrameCompleted")?);
            let number = |row: &[&str], at: usize| row.get(at).and_then(|v| v.parse::<u64>().ok());
            let mut ends: Vec<u64> = rows
                .filter(|r| number(r, flags).is_some_and(|f| f & SKIPPED == 0))
                .filter_map(|r| number(&r, done).filter(|&t| t > 0))
                .collect();
            ends.sort_unstable();
            Some(ends)
        });
        ends.max_by_key(Vec::len).filter(|e| !e.is_empty()).map(|e| Moving::of(&e))
    }
}

/// An Android app's frame report and how often it drew while something moved.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct AppFrames {
    #[serde(flatten)]
    pub stats: AppFrameStats,
    #[serde(flatten)]
    pub moving: Moving,
}

impl AppFrames {
    /// Parses `dumpsys gfxinfo <package> framestats`, whose first part is the plain report's.
    pub fn parse(package: &str, out: &str) -> Option<AppFrames> {
        let stats = AppFrameStats::parse_gfxinfo(package, out)?;
        Some(AppFrames { stats, moving: Moving::parse_framestats(out).unwrap_or_default() })
    }
}

impl AppFrameStats {
    /// Parses `dumpsys gfxinfo <package>`'s summary (the first process's, when it lists more).
    /// `None` when it has no `Total frames rendered:` line (the app isn't running or never drew).
    pub fn parse_gfxinfo(package: &str, out: &str) -> Option<AppFrameStats> {
        let lines: Vec<&str> = out.lines().map(str::trim).collect();
        let at = lines.iter().position(|l| l.starts_with("Total frames rendered:"))?;
        // The first process's block: up to the next `** Graphics info` header.
        let block: Vec<&str> = lines[at..].iter().take_while(|l| !l.starts_with("** Graphics info")).copied().collect();
        let field = |name: &str| block.iter().find_map(|l| l.strip_prefix(name)).map(str::trim);
        let count = |name: &str| field(name).and_then(|v| v.split_whitespace().next()).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
        let ms = |name: &str| field(name).and_then(|v| v.strip_suffix("ms")).and_then(|v| v.trim().parse::<f64>().ok());
        let total_frames = count("Total frames rendered:");
        // With no frames the histogram is empty and gfxinfo prints its last bucket (4950ms) for every percentile.
        let empty = total_frames == 0;
        let janky_pct = field("Janky frames:")
            .and_then(|v| v.split_once('(').and_then(|(_, p)| p.split_once('%')).and_then(|(p, _)| p.trim().parse().ok()))
            .or(Some(0.0))
            .filter(|_| !empty);
        let ms = |name: &str| if empty { None } else { ms(name) };
        Some(AppFrameStats {
            package: package.to_owned(),
            total_frames,
            janky_frames: count("Janky frames:"),
            janky_pct,
            p50_ms: ms("50th percentile:"),
            p90_ms: ms("90th percentile:"),
            p95_ms: ms("95th percentile:"),
            p99_ms: ms("99th percentile:"),
            missed_vsync: count("Number Missed Vsync:"),
            high_input_latency: count("Number High input latency:"),
            slow_ui_thread: count("Number Slow UI thread:"),
            slow_bitmap_uploads: count("Number Slow bitmap uploads:"),
            slow_draw_commands: count("Number Slow issue draw commands:"),
            deadline_missed: count("Number Frame deadline missed:"),
        })
    }
}

/// `wait_idle`'s jank criterion (`criterion: jank`, #4477): AutoMobile's reading of when an app's
/// screen has settled, from successive `dumpsys gfxinfo` reports. A report is calm when, since the
/// one before it, missed vsyncs, slow UI thread and missed deadlines did not move, and the
/// percentiles are under [`CALM_P50_MS`], [`CALM_P90_MS`] and [`CALM_P95_MS`]. Percentiles count
/// only once the app has drawn [`CALM_MIN_FRAMES`] frames and drew new ones since the last report:
/// the histogram keeps old frames until a reset, so a quiet app is not held to a past hitch.
#[derive(Clone, Debug, Default)]
pub struct JankCriterion {
    prev: Option<AppFrameStats>,
}

/// The 50th percentile frame time a calm report stays under, in ms.
pub const CALM_P50_MS: f64 = 100.0;
/// The 90th percentile frame time a calm report stays under, in ms.
pub const CALM_P90_MS: f64 = 100.0;
/// The 95th percentile frame time a calm report stays under, in ms.
pub const CALM_P95_MS: f64 = 200.0;
/// Frames an app has drawn before its percentiles are read.
pub const CALM_MIN_FRAMES: u64 = 5;

impl JankCriterion {
    /// Whether `now` is calm against the report before it. The first report has nothing before
    /// it and is only the baseline: its deltas are zero (its percentiles still count).
    pub fn calm(&mut self, now: &AppFrameStats) -> bool {
        let prev = self.prev.replace(now.clone());
        // A counter that went down was reset between the reads: its new value is the delta.
        let delta = |a: u64, b: u64| a.checked_sub(b).unwrap_or(a);
        let (missed, slow, deadline, frames) = match &prev {
            Some(p) => (
                delta(now.missed_vsync, p.missed_vsync),
                delta(now.slow_ui_thread, p.slow_ui_thread),
                delta(now.deadline_missed, p.deadline_missed),
                Some(delta(now.total_frames, p.total_frames)),
            ),
            None => (0, 0, 0, None),
        };
        // Floored to whole ms, as AutoMobile reads them; a missing percentile is 0.
        let under = |v: Option<f64>, limit: f64| v.unwrap_or(0.0).floor() < limit;
        let read_percentiles = match frames {
            None => true,
            Some(n) => n > 0 && now.total_frames >= CALM_MIN_FRAMES,
        };
        let percentiles_ok =
            !read_percentiles || (under(now.p50_ms, CALM_P50_MS) && under(now.p90_ms, CALM_P90_MS) && under(now.p95_ms, CALM_P95_MS));
        missed == 0 && slow == 0 && deadline == 0 && percentiles_ok
    }
}

/// The sum of `dumpsys gfxinfo`'s `Total frames rendered: N` lines (one per process of the
/// package); `None` when it has none (the app isn't running or never drew).
pub fn frames_rendered(out: &str) -> Option<u64> {
    let counts: Vec<u64> = out.lines().filter_map(|l| l.split_once("Total frames rendered:")?.1.trim().parse().ok()).collect();
    (!counts.is_empty()).then(|| counts.iter().sum())
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: u64 = 1_000_000;
    const S: u64 = 1_000_000_000;
    /// A 60 Hz vsync interval, in ns.
    const VSYNC: u64 = 16_666_667;

    /// A monitor fed `times` (ns), started at 0.
    fn fed(times: impl IntoIterator<Item = u64>) -> FrameMonitor {
        let mut m = FrameMonitor::new(60.0, 0);
        for t in times {
            m.record(t);
        }
        m
    }

    fn close(a: f64, b: f64, by: f64) -> bool {
        (a - b).abs() <= by
    }

    #[test]
    fn a_steady_60_hz_animation_reads_60_fps_with_even_intervals_and_no_long_frames() {
        // 10 s of frames; read at the last one.
        let times: Vec<u64> = (1..=600).map(|i| i * VSYNC).collect();
        let now = *times.last().expect("frames");
        let r = fed(times).rollup(now, 5.0);
        assert!(close(r.fps, 60.0, 1.0), "{r:?}");
        assert!((299..=301).contains(&r.frames), "{r:?}");
        assert!(close(r.interval_p50_ms.expect("an interval"), 16.67, 0.01));
        assert!(close(r.interval_p95_ms.expect("an interval"), 16.67, 0.01));
        assert!(close(r.interval_p99_ms.expect("an interval"), 16.67, 0.01));
        assert_eq!(r.long, 0);
        assert!(r.idle_s < 0.05, "{r:?}");
        assert!(!r.idle);
        assert_eq!(r.jank(), Jank::Smooth);
        assert_eq!(r.total, 600);
        assert!(close(r.window_s, 5.0, 1e-9));
    }

    /// Frames from `gaps` (vsyncs between frames), starting at 1 s.
    fn cadence(gaps: &[u64]) -> Vec<u64> {
        let mut t = S;
        let mut v = vec![t];
        for &g in gaps {
            t += g * VSYNC;
            v.push(t);
        }
        v
    }

    fn read(times: &[u64], content: Content) -> Rollup {
        fed(times.iter().copied()).rollup_with(*times.last().expect("frames"), 5.0, content)
    }

    #[test]
    fn a_24_fps_video_on_60_hz_is_steady_not_jank() {
        let gaps: Vec<u64> = (0..120).map(|i| if i % 2 == 0 { 2 } else { 3 }).collect();
        let times = cadence(&gaps);
        for content in [Content::Auto, Content::Video] {
            let r = read(&times, content);
            assert_eq!(r.long, 0, "{content:?}: {r:?}");
            assert_eq!(r.jank(), Jank::Smooth);
            assert!(close(r.fps, 24.0, 1.5), "{r:?}");
        }
        // A UI hint turns the excuse off: the 50 ms intervals count again.
        assert!(read(&times, Content::Ui).long >= 59);
        // 25 fps is 2,3,2,2,3.
        let gaps: Vec<u64> = (0..125).map(|i| [2, 3, 2, 2, 3][i % 5]).collect();
        assert_eq!(read(&cadence(&gaps), Content::Auto).long, 0);
    }

    #[test]
    fn a_dropped_or_late_frame_inside_a_24_fps_cadence_still_counts() {
        let mut gaps: Vec<u64> = (0..120).map(|i| if i % 2 == 0 { 2 } else { 3 }).collect();
        gaps[60] = 6; // a dropped frame: 100 ms
        gaps[90] = 4; // a late one: 67 ms
        let r = read(&cadence(&gaps), Content::Auto);
        assert_eq!(r.long, 2, "{r:?}");
        assert_eq!(r.jank(), Jank::Some);
    }

    #[test]
    fn a_30_fps_video_is_steady_with_the_hint_and_a_late_frame_in_it_counts() {
        let times = cadence(&[2; 120]);
        let r = read(&times, Content::Video);
        assert_eq!(r.long, 0, "{r:?}");
        let mut gaps = [2u64; 120];
        gaps[70] = 3;
        gaps[100] = 5;
        let r = read(&cadence(&gaps), Content::Video);
        assert_eq!(r.long, 2, "{r:?}");
    }

    #[test]
    fn a_steady_30_fps_scroll_without_the_hint_is_still_jank() {
        let times = cadence(&[2; 150]);
        for content in [Content::Auto, Content::Ui] {
            let r = read(&times, content);
            assert!(r.long >= 140, "{content:?}: {r:?}");
            assert_eq!(r.jank(), Jank::Bad);
        }
    }

    #[test]
    fn a_60_fps_animation_with_one_long_frame_has_one_long_frame_in_every_mode() {
        let mut gaps = [1u64; 300];
        gaps[150] = 3;
        let times = cadence(&gaps);
        for content in [Content::Auto, Content::Video, Content::Ui] {
            assert_eq!(read(&times, content).long, 1, "{content:?}");
        }
    }

    #[test]
    fn a_short_alternation_is_not_a_cadence() {
        // 10 intervals of 2,3 (about 0.4 s) in a 60 fps animation: not video.
        let mut gaps = vec![1u64; 60];
        gaps.extend((0..10).map(|i| if i % 2 == 0 { 2 } else { 3 }));
        gaps.extend([1u64; 60]);
        assert_eq!(read(&cadence(&gaps), Content::Auto).long, 10);
    }

    #[test]
    fn jitter_within_half_a_vsync_is_not_jank_but_shows_in_the_tail() {
        // Alternating early and late by 6 ms: never past 1.5 vsyncs (25 ms).
        let mut t = 0;
        let times: Vec<u64> = (0..300)
            .map(|i| {
                t += if i % 2 == 0 { VSYNC - 6 * MS } else { VSYNC + 6 * MS };
                t
            })
            .collect();
        let r = fed(times.clone()).rollup(*times.last().expect("frames"), 5.0);
        assert_eq!(r.long, 0, "{r:?}");
        assert!(close(r.interval_p95_ms.expect("an interval"), 22.67, 0.01), "{r:?}");
        assert!(r.interval_p50_ms.expect("an interval") <= r.interval_p95_ms.expect("an interval"));
        assert!(close(r.fps, 60.0, 1.0));
    }

    #[test]
    fn dropped_and_stalled_frames_in_an_animation_are_long() {
        // A 60 Hz scroll with one dropped frame (33 ms), one 200 ms hitch and one 700 ms freeze.
        let mut times = Vec::new();
        let mut t = 0;
        for i in 0..300 {
            t += match i {
                100 => 2 * VSYNC,
                150 => 200 * MS,
                200 => 700 * MS,
                _ => VSYNC,
            };
            times.push(t);
        }
        let r = fed(times.clone()).rollup(*times.last().expect("frames"), 10.0);
        assert_eq!(r.long, 3, "{r:?}");
        assert_eq!(r.jank(), Jank::Some);
        assert!(close(r.interval_p99_ms.expect("an interval"), 33.33, 0.01), "the dropped frame is in the tail: {r:?}");
        // Sustained 30 fps on a 60 Hz panel: every frame missed its vsync.
        let times: Vec<u64> = (1..=120).map(|i| i * 2 * VSYNC).collect();
        let r = fed(times.clone()).rollup(*times.last().expect("frames"), 5.0);
        assert!(r.long >= 119, "{r:?}");
        assert_eq!(r.jank(), Jank::Bad);
        assert!(close(r.fps, 30.0, 1.0));
    }

    #[test]
    fn a_still_screen_is_idle_not_janky() {
        // A short animation, then nothing for 4 s.
        let times: Vec<u64> = (1..=30).map(|i| i * VSYNC).collect();
        let now = times.last().expect("frames") + 4 * S;
        let r = fed(times).rollup(now, 5.0);
        assert!(r.idle);
        assert_eq!(r.fps, 0.0);
        assert_eq!(r.long, 0);
        assert!(close(r.idle_s, r.window_s - 29.0 * 16.6667 / 1000.0, 0.02), "{r:?}");
        // Nothing at all.
        let r = FrameMonitor::new(60.0, 0).rollup(3 * S, 5.0);
        assert!(r.idle && r.frames == 0 && r.interval_p50_ms.is_none());
        assert!(close(r.idle_s, 3.0, 1e-9), "only the time watched: {r:?}");
        assert!(close(r.window_s, 3.0, 1e-9));
    }

    #[test]
    fn lone_frames_on_a_still_screen_are_not_long_frames() {
        // A caret blinking every 500 ms, and a tap's lone frame after a quiet second.
        let mut times: Vec<u64> = (1..=8).map(|i| i * 500 * MS).collect();
        times.push(5 * S + 300 * MS);
        let r = fed(times.clone()).rollup(*times.last().expect("frames"), 5.0);
        assert_eq!(r.long, 0, "{r:?}");
        assert!(r.idle, "a caret is not animation: {r:?}");
        assert!(r.fps <= 2.0);
        assert!(r.idle_s > 4.9, "{r:?}");
        // The first frame after a quiet spell, then an animation: the wait isn't a long frame.
        let mut times = vec![S];
        times.extend((1..=60).map(|i| 3 * S + i * VSYNC));
        let r = fed(times.clone()).rollup(*times.last().expect("frames"), 5.0);
        assert_eq!(r.long, 0, "{r:?}");
    }

    #[test]
    fn a_10_hz_still_screen_tick_is_idle_with_no_long_frames_and_a_real_animation_still_counts() {
        // iOS 26.5's framebuffer callback ticks at 10 Hz on a still screen, exact and jittered.
        for jitter in [0u64, 7] {
            let times: Vec<u64> = (1..=100).map(|i| i * 100 * MS + if i % 2 == 0 { jitter * MS } else { 0 }).collect();
            let now = *times.last().expect("frames");
            let r = fed(times).rollup(now, 5.0);
            assert_eq!(r.long, 0, "{r:?}");
            assert!(r.idle, "{r:?}");
            assert_eq!(r.jank(), Jank::Smooth);
            assert!(r.idle_s > 4.9, "{r:?}");
        }
        // A real 60 fps animation after the ticks: counted, with its dropped frame long.
        let mut times: Vec<u64> = (1..=20).map(|i| i * 100 * MS).collect();
        let mut t = 2 * S;
        for i in 0..120 {
            t += if i == 60 { 3 * VSYNC } else { VSYNC };
            times.push(t);
        }
        let r = fed(times).rollup(t, 5.0);
        assert!(!r.idle, "{r:?}");
        assert_eq!(r.long, 1, "{r:?}");
        assert!(close(r.fps, 60.0, 3.0), "{r:?}");
    }

    #[test]
    fn the_last_second_counts_only_its_frames_and_a_young_monitor_its_own_time() {
        // 120 fps for half a second, watched for half a second.
        let mut m = FrameMonitor::new(120.0, 0);
        for i in 1..=60 {
            m.record(i * S / 120);
        }
        let r = m.rollup(S / 2, 5.0);
        assert!(close(r.fps, 120.0, 2.5), "{r:?}");
        assert!(close(r.since_s, 0.5, 1e-9));
        assert!(close(r.window_s, 0.5, 1e-9));
        assert_eq!(r.long, 0, "8.3 ms frames on a 120 Hz panel");
    }

    #[test]
    fn the_ring_overwrites_its_oldest_and_never_grows() {
        let mut m = FrameMonitor::new(60.0, 0);
        let (ptr, len) = (m.times.as_ptr(), m.times.len());
        for i in 1..=(3 * RING as u64) {
            m.record(i * VSYNC);
        }
        // The buffer allocated at `new` is the one written: recording never reallocates.
        assert_eq!((m.times.as_ptr(), m.times.len()), (ptr, len));
        assert_eq!(m.total(), 3 * RING as u64);
        let now = 3 * RING as u64 * VSYNC;
        let r = m.rollup(now, MAX_WINDOW_S);
        assert!((599..=601).contains(&r.frames), "{r:?}");
        // A window longer than the ring holds is the ring's.
        let mut fast = FrameMonitor::new(240.0, 0);
        for i in 1..=(4 * RING as u64) {
            fast.record(i * S / 240);
        }
        let r = fast.rollup(4 * RING as u64 * S / 240, MAX_WINDOW_S);
        assert_eq!(r.frames as usize, RING);
        assert_eq!(r.long, 0);
    }

    #[test]
    fn a_clock_that_goes_back_is_held_at_the_last_time() {
        let mut m = fed([10 * MS, 20 * MS]);
        m.record(5 * MS);
        let r = m.rollup(30 * MS, 1.0);
        assert_eq!(r.frames, 3);
        assert_eq!(r.interval_p50_ms, Some(0.0));
    }

    #[test]
    fn windows_are_clamped() {
        let times: Vec<u64> = (1..=900).map(|i| i * VSYNC).collect();
        let now = *times.last().expect("frames");
        let m = fed(times);
        assert!(close(m.rollup(now, 60.0).window_s, MAX_WINDOW_S, 1e-9));
        assert!(close(m.rollup(now, f64::NAN).window_s, DEFAULT_WINDOW_S, 1e-9));
        assert!(close(m.rollup(now, -1.0).window_s, DEFAULT_WINDOW_S, 1e-9));
    }

    #[test]
    fn jank_levels_follow_the_shared_thresholds() {
        assert_eq!(Jank::of(0), Jank::Smooth);
        assert_eq!(Jank::of(JANK_WARN), Jank::Some);
        assert_eq!(Jank::of(JANK_BAD - 1), Jank::Some);
        assert_eq!(Jank::of(JANK_BAD), Jank::Bad);
    }

    #[test]
    fn a_rollup_round_trips_through_its_console_line() {
        let times: Vec<u64> = (1..=300).map(|i| i * VSYNC).collect();
        let r = fed(times.clone()).rollup(*times.last().expect("frames"), 5.0);
        let back = Rollup::parse_line(&r.to_line()).expect("parses");
        assert!(close(back.fps, r.fps, 0.01));
        assert_eq!((back.frames, back.long, back.total, back.idle), (r.frames, r.long, r.total, r.idle));
        assert!(close(back.interval_p95_ms.expect("an interval"), r.interval_p95_ms.expect("an interval"), 0.01));
        let empty = FrameMonitor::new(60.0, 0).rollup(S, 5.0);
        let line = empty.to_line();
        assert!(line.contains("p50_ms=-"), "{line}");
        let back = Rollup::parse_line(&format!("{line} later=1")).expect("unknown keys are skipped");
        assert_eq!(back.interval_p50_ms, None);
        assert!(back.idle);
        assert!(Rollup::parse_line("fps=1").expect_err("refused").contains("frames"));
        assert!(Rollup::parse_line(&line.replace("long=0", "long=x")).expect_err("refused").contains("long=x"));
    }

    #[test]
    fn gfxinfo_summaries_parse() {
        let out = include_str!("../testdata/gfxinfo-settings.txt");
        let s = AppFrameStats::parse_gfxinfo("com.android.settings", out).expect("a summary");
        assert_eq!((s.total_frames, s.janky_frames), (1270, 31));
        assert!(close(s.janky_pct.expect("a percentage"), 2.44, 1e-9));
        assert_eq!((s.p50_ms, s.p90_ms, s.p95_ms, s.p99_ms), (Some(6.0), Some(9.0), Some(12.0), Some(42.0)));
        assert_eq!((s.missed_vsync, s.high_input_latency, s.slow_ui_thread), (3, 417, 12));
        assert_eq!((s.slow_bitmap_uploads, s.slow_draw_commands, s.deadline_missed), (0, 8, 29));
        // An app that isn't running, or never drew, has no summary.
        assert_eq!(AppFrameStats::parse_gfxinfo("x", "No process found for: x\n"), None);
        // Only the first process's block counts.
        let two = format!("{out}\n** Graphics info for pid 2 [com.android.settings:remote] **\nTotal frames rendered: 9\n");
        assert_eq!(AppFrameStats::parse_gfxinfo("com.android.settings", &two).expect("first").total_frames, 1270);
    }

    fn settings() -> AppFrameStats {
        AppFrameStats::parse_gfxinfo("com.android.settings", include_str!("../testdata/gfxinfo-settings.txt")).expect("a summary")
    }

    #[test]
    fn a_report_that_repeats_with_no_new_jank_is_calm() {
        let mut c = JankCriterion::default();
        let s = settings();
        assert!(c.calm(&s), "the baseline: percentiles 6/9/12 ms");
        assert!(c.calm(&s), "the same report again: every delta is zero");
        let more = AppFrameStats { total_frames: s.total_frames + 20, ..s };
        assert!(c.calm(&more), "new frames, none late");
    }

    #[test]
    fn a_new_missed_vsync_slow_ui_thread_or_deadline_is_not_calm() {
        let s = settings();
        for bump in [
            AppFrameStats { missed_vsync: s.missed_vsync + 1, ..s.clone() },
            AppFrameStats { slow_ui_thread: s.slow_ui_thread + 1, ..s.clone() },
            AppFrameStats { deadline_missed: s.deadline_missed + 1, ..s.clone() },
        ] {
            let mut c = JankCriterion::default();
            assert!(c.calm(&s));
            assert!(!c.calm(&bump), "{bump:?}");
            assert!(c.calm(&bump), "and calm again once it stops moving");
        }
        // A reset between reads: the new counts are the delta.
        let mut c = JankCriterion::default();
        assert!(c.calm(&s));
        assert!(!c.calm(&AppFrameStats { missed_vsync: 2, total_frames: 3, ..s }));
    }

    #[test]
    fn slow_percentiles_count_only_with_new_frames_and_enough_of_them() {
        let s = settings();
        let slow = |p50, p90, p95, extra| AppFrameStats {
            p50_ms: Some(p50),
            p90_ms: Some(p90),
            p95_ms: Some(p95),
            total_frames: s.total_frames + extra,
            ..s.clone()
        };
        // 100 ms is not under 100; 199.9 floors to 199, under 200.
        for (bad, calm) in
            [((100.0, 50.0, 50.0), false), ((50.0, 100.0, 50.0), false), ((50.0, 50.0, 200.0), false), ((99.9, 99.9, 199.9), true)]
        {
            let mut c = JankCriterion::default();
            assert!(c.calm(&s));
            assert_eq!(c.calm(&slow(bad.0, bad.1, bad.2, 5)), calm, "{bad:?}");
        }
        // The same slow histogram with no new frame is a quiet app.
        let mut c = JankCriterion::default();
        assert!(c.calm(&s));
        assert!(c.calm(&slow(150.0, 150.0, 300.0, 0)));
        // And an app that has drawn under CALM_MIN_FRAMES isn't judged on its percentiles.
        let few = AppFrameStats { total_frames: 3, p95_ms: Some(300.0), ..s.clone() };
        let mut c = JankCriterion::default();
        assert!(c.calm(&AppFrameStats { total_frames: 1, p95_ms: Some(10.0), ..s }));
        assert!(c.calm(&few));
    }

    #[test]
    fn a_real_api_36_capture_is_calm_when_it_repeats_and_not_when_a_deadline_is_missed() {
        let out = include_str!("../testdata/gfxinfo-settings-api36.txt");
        let s = AppFrameStats::parse_gfxinfo("com.android.settings", out).expect("a capture");
        assert!(s.total_frames >= CALM_MIN_FRAMES);
        let mut c = JankCriterion::default();
        assert!(c.calm(&s), "5/17/18 ms percentiles");
        assert!(c.calm(&s), "the same capture again has no new counts");
        let late = AppFrameStats { deadline_missed: s.deadline_missed + 1, ..s };
        assert!(!c.calm(&late));
    }

    #[test]
    fn an_app_with_no_frames_since_a_reset_is_calm() {
        let out = include_str!("../testdata/gfxinfo-empty.txt");
        let s = AppFrameStats::parse_gfxinfo("com.android.settings", out).expect("a summary");
        let mut c = JankCriterion::default();
        assert!(c.calm(&s) && c.calm(&s));
    }

    #[test]
    fn an_empty_histogram_has_no_percentiles() {
        let out = include_str!("../testdata/gfxinfo-empty.txt");
        let s = AppFrameStats::parse_gfxinfo("com.android.settings", out).expect("a summary");
        assert_eq!((s.total_frames, s.janky_frames, s.janky_pct), (0, 0, None));
        assert_eq!((s.p50_ms, s.p90_ms, s.p95_ms, s.p99_ms), (None, None, None, None));
    }

    #[test]
    fn samples_are_the_store_metrics() {
        let r = FrameMonitor::new(60.0, 0).rollup(S, 1.0);
        let names: Vec<&str> = r.samples().iter().map(|(n, _)| *n).collect();
        assert_eq!(names, METRICS);
        assert_eq!(r.samples()[1].1, 0.0, "a missing p95 is 0");
    }

    #[test]
    fn an_unknown_vsync_is_60_hz() {
        assert_eq!(FrameMonitor::new(0.0, 0).vsync_hz(), DEFAULT_VSYNC_HZ);
        assert_eq!(FrameMonitor::new(f64::NAN, 0).vsync_hz(), DEFAULT_VSYNC_HZ);
        let mut m = FrameMonitor::new(60.0, 0);
        m.set_vsync_hz(-3.0);
        assert_eq!(m.vsync_hz(), 60.0);
        m.set_vsync_hz(90.0);
        assert_eq!(m.vsync_hz(), 90.0);
    }

    /// The hot path's cost, for the report in #665: `cargo test -p simee-core --release frames::tests::record_cost -- --ignored --nocapture`.
    #[test]
    #[ignore = "a measurement, not a check"]
    fn record_cost() {
        let mut m = FrameMonitor::new(60.0, 0);
        let n = 10_000_000u64;
        let start = Instant::now();
        for i in 0..n {
            m.record(std::hint::black_box(i * VSYNC));
        }
        let per = start.elapsed().as_nanos() as f64 / n as f64;
        let start = Instant::now();
        let mut sink = 0.0;
        for _ in 0..1000 {
            sink += std::hint::black_box(&m).rollup(n * VSYNC, 5.0).fps;
        }
        let rollup = start.elapsed().as_nanos() as f64 / 1000.0;
        println!("record: {per:.2} ns per frame; rollup (5 s at 60 fps): {:.1} µs ({sink})", rollup / 1000.0);
    }

    #[test]
    fn the_moving_frame_rate_leaves_idle_time_out() {
        let ms = |v: &[u64]| v.iter().map(|t| t * 1_000_000).collect::<Vec<_>>();
        // Two bursts at 8 ms with a pause between them.
        let m = Moving::of(&ms(&[0, 8, 16, 24, 1000, 1008, 1016]));
        assert_eq!((m.fps_moving, m.moving_s, m.idle_gaps), (Some(125.0), 0.04, 1));
        assert_eq!(Moving::of(&ms(&[0, 249])).idle_gaps, 0);
        assert_eq!(Moving::of(&ms(&[0, 250])), Moving { fps_moving: None, moving_s: 0.0, idle_gaps: 1 });
        assert_eq!((Moving::of(&[]), Moving::of(&[5])), (Moving::default(), Moving::default()));
    }

    /// A recording from an API 36 image at 120 Hz while `drag_path` moved once every 50 ms: 93 rows, of which some are skipped frames.
    #[test]
    fn a_recorded_framestats_dump_reads_its_frame_rate_while_moving() {
        let m = Moving::parse_framestats(include_str!("../testdata/gfxinfo-framestats-120hz-api36.txt")).expect("frames");
        assert_eq!((m.fps_moving, m.moving_s, m.idle_gaps), (Some(23.4), 3.895, 0));
    }

    #[test]
    fn framestats_read_the_window_that_drew_the_most_without_its_skipped_frames() {
        let table = |rows: &str| {
            format!("---PROFILEDATA---\nFlags,FrameTimelineVsyncId,FrameCompleted,\n{rows}---PROFILEDATA---\n\nView hierarchy:\n")
        };
        let still = table("0,1,5000000,\n");
        // A skipped frame (8), one of the render thread's own animation (2) and one that never finished (0).
        let moved = table("0,1,16000000,\n8,2,17000000,\n2,3,32000000,\n0,4,48000000,\n0,5,0,\n");
        let m = Moving::parse_framestats(&format!("{still}{moved}")).expect("two windows");
        assert_eq!((m.fps_moving, m.moving_s, m.idle_gaps), (Some(62.5), 0.032, 0));
        assert_eq!(Moving::parse_framestats("Total frames rendered: 3\n"), None);
        assert_eq!(Moving::parse_framestats(&table("")), None, "a window that drew nothing");
    }

    #[test]
    fn a_real_gfxinfo_report_reads_its_frame_count_and_summary() {
        // `adb shell dumpsys gfxinfo com.android.settings` on API 36 after a fling (#2448).
        let out = include_str!("../testdata/gfxinfo-settings-api36.txt");
        assert_eq!(frames_rendered(out), Some(69));
        let s = AppFrameStats::parse_gfxinfo("com.android.settings", out).expect("a report");
        assert_eq!((s.total_frames, s.janky_frames, s.p95_ms), (69, 1, Some(18.0)));
        assert_eq!(frames_rendered("Total frames rendered: 7\n  Total frames rendered: 5\n"), Some(12), "every process summed");
        assert_eq!(frames_rendered("no frame report"), None);
    }
}
