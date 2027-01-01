//! Environment effects in the 3D view (#1378): the glass over the live screen lit by the device's
//! environment (`sim_body::environment`). This module packs what the shader wants of a resolved one
//! (`environment.wgsl`, appended to scene.wgsl), and keeps the frame-time meter, the quality governor
//! and the frame log's lines. Everything it is given is plain data: which environment lights the
//! window, its clock, the HUD and the headless scenes are the desktop's (its `scene::envfx`). Each preset's own part (its
//! uniform block and readout) is its module here. The scene's own
//! files change by a few lines: the frame uniform grows by [`VEC4`] and the screen's branch calls
//! the glass.
//!
//! The pose motion (a hand's sway) moves the light over the glass, never the drawn body, so taps
//! (`pick`) and the dev overlays (Rune layers above the slot) stay exact through it. A runner's
//! bob and sway (`jogging`, #1383) move the world drawn behind the device instead, as the eye held
//! on the screen sees it, and blur only that. With no environment, nothing here runs and the glass
//! is what it was.

use std::io::Write;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use sim_body::environment::{BUDGET_MS, Cadence, FrameTimes, Governor, Quality, Report, Resolved};

use super::wgpu;

// One module per environment preset that packs a block of its own (#1766): the block, its readout
// and the settings its scenes pin. Its shading is `environment_<preset>.wgsl`.
pub mod city;
pub mod forest;
pub mod highway;
pub mod jog;

/// The glass's own vec4s at the start of the environment's part of the frame uniform (`fr.env` in
/// scene.wgsl), which every environment shares.
pub(crate) const GLASS_VEC4: usize = 14;
/// The vec4 after the glass's that tags the block after it (`fr.env_kind`): its x is the `KIND` of
/// the one environment that packed a block of its own, as a `u32`, and 0 when none did. Only one
/// preset applies at a time, so they share one block (#1766): a new preset adds a `KIND` and
/// shifts no other preset's slots.
pub(crate) const KIND_AT: usize = GLASS_VEC4;
/// Where that environment's own block starts (`fr.env_extra`), each module's slot 0.
pub(crate) const EXTRA_AT: usize = KIND_AT + 1;
/// The block's vec4s: the largest any environment packs (the night city's). A preset that needs
/// more raises it here and in scene.wgsl's `env_extra`.
pub(crate) const EXTRA_VEC4: usize = 7;

/// vec4s the environment adds to the frame uniform: the glass's, the tag and the block.
pub const VEC4: usize = EXTRA_AT + EXTRA_VEC4;

/// Tags the shared block as `kind`'s (`fr.env_kind.x`, a `u32` in the shader) and gives back
/// what writes its vec4 `i` (`fr.env_extra[i]`), `i` under the module's own `vec4`. One
/// environment packs it at most.
fn block(u: &mut [f32], kind: u32, vec4: usize) -> impl FnMut(usize, [f32; 4]) + '_ {
    debug_assert_eq!(u[KIND_AT * 4].to_bits(), 0, "one environment packs the shared block");
    u[KIND_AT * 4] = f32::from_bits(kind);
    move |i, v| {
        debug_assert!(i < vec4.min(EXTRA_VEC4), "slot {i} is past the block");
        u[(EXTRA_AT + i) * 4..(EXTRA_AT + i) * 4 + 4].copy_from_slice(&v);
    }
}

/// A display's own refresh rounds a frame's interval up: a frame is over budget past the 60 fps
/// budget with this much slack.
const SLACK: f32 = 1.1;

/// The frame times of the scene's draws and the governor choosing a quality from them.
struct Meter {
    /// Which gaps between frames are frame times: a still scene waking is not (#1520).
    cadence: Cadence,
    /// The interval [`frame_begin`] measured, until [`frame_end`] hands it on with the render time.
    interval: Option<f32>,
    frames: FrameTimes,
    cpu: FrameTimes,
    /// The scene pass's GPU time, when the adapter meters it (`gputime`), and the latest sample:
    /// samples come a frame or two late, so a frame without a fresh one reuses it.
    gpu: FrameTimes,
    gpu_latest: Option<f32>,
    /// GPU time of the samples that arrived since the last [`frame_end`], summed over the panes
    /// (each split pane has its own timer, and the frame costs all their passes).
    gpu_pending: Option<f32>,
    governor: Governor,
}

/// The quality generation: it changes whenever the governor steps or the meter resets. A GPU
/// sample is tagged with it when its frame is recorded, and one that comes back (1-3 frames
/// late) under another generation measured a quality no longer drawn, so it is dropped.
static EPOCH: AtomicU32 = AtomicU32::new(0);

/// The generation a frame being recorded now belongs to.
pub fn epoch() -> u32 {
    EPOCH.load(Ordering::Relaxed)
}

static METER: Mutex<Option<Meter>> = Mutex::new(None);

fn meter<T>(f: impl FnOnce(&mut Meter) -> T) -> T {
    let mut guard = METER.lock().unwrap_or_else(|e| e.into_inner());
    f(guard.get_or_insert_with(Meter::new))
}

impl Meter {
    fn new() -> Meter {
        Meter {
            cadence: Cadence::default(),
            interval: None,
            frames: FrameTimes::default(),
            cpu: FrameTimes::default(),
            gpu: FrameTimes::default(),
            gpu_latest: None,
            gpu_pending: None,
            governor: Governor::new(Quality::High, BUDGET_MS * SLACK),
        }
    }

    /// A frame begins at `now`: its interval, when it continues a run.
    fn begin(&mut self, now: Duration) {
        self.interval = self.cadence.begin(now);
        if let Some(ms) = self.interval {
            self.frames.push(ms);
        }
    }

    /// The frame took `cpu` ms to encode: it and the interval go to the governor when it `govern`s
    /// (some scene is lit and not every lit one pins its quality). Returns its frame log row and
    /// the governor's step, if it took one.
    fn end(&mut self, cpu: f32, govern: bool, drawn: Option<(Quality, bool)>) -> (Row, Option<Step>) {
        self.cpu.push(cpu);
        let fresh = self.gpu_pending.take();
        if let Some(gpu) = fresh {
            self.gpu.push(gpu);
            self.gpu_latest = Some(gpu);
        }
        let interval = self.interval.take();
        let (mut render, mut step) = (None, None);
        if let (Some(interval), true) = (interval, govern) {
            let sample = render_sample(Some(interval), cpu, self.gpu_latest);
            render = Some(sample);
            let from = self.governor.quality();
            if let Some(to) = self.governor.push(sample) {
                self.gpu_latest = None;
                self.gpu_pending = None;
                step = Some(Step { from, to, render_ms: sample });
            }
        }
        (Row { interval_ms: interval, cpu_ms: cpu, gpu_ms: fresh, render_ms: render, drawn }, step)
    }
}

/// Forgets the lowered quality and the times behind it: a new environment, one switched on or off,
/// or another device is judged afresh (the governor starts at high again).
pub fn reset_meter() {
    EPOCH.fetch_add(1, Ordering::Relaxed);
    *METER.lock().unwrap_or_else(|e| e.into_inner()) = None;
    log(false, |frame| serde_json::json!({ "frame": frame, "reset": true }).to_string());
}

/// What the governor is fed for one frame: what the frame cost to make. The CPU encodes while the
/// GPU draws the frame before, so a frame costs the slower of the two (#1479: the CPU time alone
/// called a GPU-bound frame cheap). The GPU time is the scene pass's, from timestamp queries
/// (`gputime`) where the adapter has them; without them the presented-frame interval is the only
/// word the GPU gets. That interval can't go below the display's refresh (16.7 ms at 60 Hz), so on
/// its own it never shows headroom and the governor could not step back up: it counts only when
/// the frame ran past the budget, which is an overrun whatever the CPU took.
fn render_sample(interval: Option<f32>, cpu_ms: f32, gpu_ms: Option<f32>) -> f32 {
    let render = gpu_ms.map_or(cpu_ms, |g| g.max(cpu_ms));
    match interval {
        Some(i) if i > BUDGET_MS * SLACK => i.max(render),
        _ => render,
    }
}

/// The scene pass of one pane took `ms` on the GPU (a sample from a frame or two ago, recorded
/// under `epoch`). A sample from another quality generation is dropped; the rest are summed until
/// [`frame_end`], so split panes add up instead of the last one standing for the frame.
pub fn gpu_sample(ms: f32, epoch: u32) {
    meter(|m| {
        if epoch == self::epoch() {
            m.gpu_pending = Some(m.gpu_pending.unwrap_or(0.0) + ms);
        }
    });
}

/// The window asked for the next frame at once (the pose sways, the camera moves): the scene draws
/// continuously, so the gap to that frame is a frame time however long it is (#1520: a software
/// renderer a second a frame is the slowest there is, not a still scene waking).
pub fn ask_frame() {
    meter(|m| m.cadence.ask());
}

/// The main window drew a frame no scene of it was lit in (the desktop's `scene::windows::metered`): a request made
/// meanwhile, and the last metered frame, no longer say anything about the next one (#1520).
pub fn unmetered() {
    meter(|m| m.cadence.rest());
}

/// A frame of the scene is about to be recorded: the time since the last one (when it was a
/// continuous run, [`Cadence`]) is its frame time. Returns when it began, for [`frame_end`].
///
/// `now` is the time on the caller's clock, from any fixed start: a browser has no `Instant`, and a
/// test runs frames on a clock it steps.
pub fn frame_begin(now: Duration) -> Duration {
    meter(|m| m.begin(now));
    now
}

/// What a metered frame was, for the governor and the frame log.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Metering {
    /// Some scene on the frame is lit (the window's own 3D view or any split pane: the desktop's `scene::windows::metered`),
    /// so the governor is fed the frame's cost, whether or not the window's own device is lit
    /// (#1460). False for the frame log's unlit baseline (#1384), which feeds nothing, and when
    /// every lit scene pins its quality (its `pinned`, #1520): then none draws the governor's
    /// choice, and a step would only drop GPU samples that measured the pinned quality.
    pub govern: bool,
    /// The window's own environment's quality and whether it is pinned, when it has one.
    pub drawn: Option<(Quality, bool)>,
}

/// The frame's CPU time: encoding the scene, apart from what the GPU then spends. It and the
/// interval go to the governor as one sample (`render_sample`) when the frame
/// [`Metering::govern`]s.
/// `now` is on the clock [`frame_begin`] was given.
pub fn frame_end(began: Duration, now: Duration, metering: Metering) {
    let cpu = now.saturating_sub(began).as_secs_f32() * 1000.0;
    let (row, step) = meter(|m| {
        // A frame lit only by a split pane draws at the governor's quality: the log says so.
        let drawn = metering.drawn.or(metering.govern.then_some((m.governor.quality(), false)));
        let (row, step) = m.end(cpu, metering.govern, drawn);
        if step.is_some() {
            // The held time and the samples in flight measured the quality just left.
            EPOCH.fetch_add(1, Ordering::Relaxed);
        }
        (row, step)
    });
    log(true, |frame| {
        let mut out = row.json(frame);
        if let Some(step) = step {
            out.push('\n');
            out.push_str(&step.json(frame));
        }
        out
    });
}

/// The frame log (#1384, `SIMEE_FRAME_LOG`, which the window opens: [`set_log`]): a JSON line for every metered frame
/// of the 3D view and one for every step the governor takes, for `scripts/bench/environment.sh`
/// and for reading a live window's governor after the fact. Frames are metered while an
/// environment is on, and with the log on also without one (the studio's glass, for the
/// comparison). The line is written after the frame's CPU time is taken, so it isn't in it.
struct Log {
    out: Box<dyn Write + Send>,
    frame: u64,
    failed: fn(&std::io::Error),
}

static LOG: Mutex<Option<Log>> = Mutex::new(None);

/// Writes the frame log to `out` from here on, or closes it with none. A write that fails closes it
/// and is told to `failed`, once.
pub fn set_log(out: Option<Box<dyn Write + Send>>, failed: fn(&std::io::Error)) {
    *LOG.lock().unwrap_or_else(|e| e.into_inner()) = out.map(|out| Log { out, frame: 0, failed });
}

/// Writes the line(s) `line` makes of the frame's index, when a log is open, and counts a frame
/// when `frame` says the line is one; a write that fails closes the log (and says so once) rather
/// than failing every frame.
///
/// Nothing opens a log in a browser, so there the lines and the JSON writer behind them stay out of the module.
fn log(frame: bool, line: impl FnOnce(u64) -> String) {
    if cfg!(target_family = "wasm") {
        return;
    }
    let mut guard = LOG.lock().unwrap_or_else(|e| e.into_inner());
    let Some(l) = guard.as_mut() else { return };
    let mut text = line(l.frame);
    text.push('\n');
    l.frame += u64::from(frame);
    if let Err(e) = l.out.write_all(text.as_bytes()) {
        (l.failed)(&e);
        *guard = None;
    }
}

/// Which GPU a pane meters on, and whether it has timestamp queries (without them no `gpu_ms`
/// comes, and the governor goes on the CPU time and overruns alone): a line in the frame log when
/// a pane's timer is first made, so a result says what drew it.
pub(crate) fn log_adapter(info: &wgpu::AdapterInfo, timestamps: bool) {
    log(false, |frame| adapter_json(info, timestamps, frame));
}

fn adapter_json(info: &wgpu::AdapterInfo, timestamps: bool, frame: u64) -> String {
    serde_json::json!({
        "frame": frame,
        "adapter": info.name,
        "driver": info.driver_info,
        "backend": info.backend.to_str(),
        "device_type": format!("{:?}", info.device_type),
        "timestamps": timestamps,
    })
    .to_string()
}

/// One metered frame, as the frame log writes it.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Row {
    /// Since the frame before, when it was a continuous run.
    interval_ms: Option<f32>,
    cpu_ms: f32,
    /// The GPU time of the scene passes whose readback arrived during this frame (1-3 frames late).
    gpu_ms: Option<f32>,
    /// What the governor was fed.
    render_ms: Option<f32>,
    drawn: Option<(Quality, bool)>,
}

impl Row {
    fn json(&self, frame: u64) -> String {
        let (quality, pinned) = self.drawn.map_or(("off", false), |(q, p)| (q.as_str(), p));
        serde_json::json!({
            "frame": frame,
            "interval_ms": self.interval_ms,
            "cpu_ms": self.cpu_ms,
            "gpu_ms": self.gpu_ms,
            "render_ms": self.render_ms,
            "quality": quality,
            "pinned": pinned,
        })
        .to_string()
    }
}

/// A step the governor took, as the frame log writes it.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Step {
    from: Quality,
    to: Quality,
    /// The sample that ended the window it decided on.
    render_ms: f32,
}

impl Step {
    fn json(&self, frame: u64) -> String {
        serde_json::json!({
            "frame": frame,
            "step": { "from": self.from.as_str(), "to": self.to.as_str(), "render_ms": self.render_ms },
        })
        .to_string()
    }
}

/// The quality a frame draws at: the settings' pin, else what the governor holds.
pub fn quality(r: &Resolved) -> Quality {
    r.quality.unwrap_or_else(|| meter(|m| m.governor.quality()))
}

/// The readability line for an environment that has one: the night city's screen against its
/// street (#1380), or sunlight's contrast ratio under the glare at the pose it holds `seconds` in,
/// against WCAG's 4.5:1 for body text and 3:1 for large.
pub fn contrast_text(r: &Resolved, seconds: f32) -> Option<String> {
    if let Some(c) = &r.city {
        return Some(city::readout(r, c));
    }
    if r.canopy.is_some() {
        return forest::readout(r, seconds);
    }
    match (r.name, r.motion.gait) {
        // A drive's curves sweep the sun on and off the glass, so it reads out too (#1382).
        (name, None) if name == "sunlight" || r.drive.is_some() => {
            let c = r.contrast_at_time(seconds);
            Some(format!("contrast {c:.1}:1 · {}", verdict(c)))
        }
        (_, Some(g)) => Some(jog::readout(r, g, seconds)),
        _ => None,
    }
}

/// A contrast ratio against WCAG's 4.5:1 for body text and 3:1 for large, in words.
fn verdict(c: f32) -> &'static str {
    if c >= 4.5 {
        "readable"
    } else if c >= 3.0 {
        "large text only"
    } else {
        "washed out"
    }
}

/// The HUD's words: the frame time, its tail, the rate and the quality, then the CPU time; and
/// whether the tail is inside the budget.
pub fn hud_sample(r: &Resolved) -> (String, bool) {
    meter(|m| {
        let q = r.quality.unwrap_or_else(|| m.governor.quality());
        let pin = if r.quality.is_some() { " (pinned)" } else { "" };
        let frames = m.frames.report();
        let gpu = m.gpu.report().map_or(String::new(), |g| format!(" · gpu {:.1} ms", g.avg_ms));
        let ok = frames.is_none_or(|f| f.p95_ms <= BUDGET_MS * SLACK);
        let line = match (frames, m.cpu.report()) {
            (Some(f), Some(c)) => format!("{} · cpu {:.1} ms{}{pin}", f.line(q), c.avg_ms, gpu),
            (None, Some(c)) => format!("still · {} · cpu {:.1} ms{}{pin}", q.as_str(), c.avg_ms, gpu),
            _ => format!("waiting · {}{pin}", q.as_str()),
        };
        (line, ok)
    })
}

/// What the frames metered lately cost.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Costs {
    /// The time from one frame of a continuous run to the next.
    pub frames: Option<Report>,
    /// The time the CPU took to encode one.
    pub cpu: Option<Report>,
}

/// The meter's [`Costs`]: of every scene this process (or page) draws, since they share it.
pub fn costs() -> Costs {
    meter(|m| Costs { frames: m.frames.report(), cpu: m.cpu.report() })
}

/// What the scene draws this frame: the packed uniform and the stage's color, or none.
#[derive(Clone, Debug, PartialEq)]
pub struct Draw {
    pub uniform: [f32; VEC4 * 4],
    /// The stage's color under this sky: what the floor and the clear color are.
    pub stage: [f32; 3],
    /// The settings pin the quality: the governor isn't fed ([`frame_end`]).
    pub pinned: bool,
}

impl Draw {
    /// Whether the device is carried through its surroundings (a runner's trail), so it stands on
    /// no floor. Every environment draws its backdrop behind the device (#1530); this one's is the
    /// trail.
    pub(crate) fn carried(&self) -> bool {
        self.kind() == jog::KIND && self.uniform[EXTRA_AT * 4] > 0.5
    }

    /// The `KIND` of the environment whose block the shared one is, 0 for none.
    pub(crate) fn kind(&self) -> u32 {
        self.uniform[KIND_AT * 4].to_bits()
    }

    /// What `fs_backdrop` evaluates for each pixel of the stage at this draw's quality (#1480): a
    /// runner's trail sampled along its streak, a lit night city's fields of lights and its cars,
    /// else the preset's world sampled over the blur's disc. The shader's branches, in its order.
    #[cfg(test)]
    fn backdrop_work(&self) -> u32 {
        let q = self.uniform[2] as usize;
        if self.carried() {
            jog::TAPS[q]
        } else if self.kind() == city::KIND && self.uniform[EXTRA_AT * 4] > 0.0 {
            city::BACKDROP_FIELDS[q] + u32::from(q >= 1)
        } else {
            BACKDROP_TAPS[q]
        }
    }
}

/// The samples the backdrop's blur takes at low, medium and high (environment.wgsl's
/// `BACKDROP_TAPS_*`).
#[cfg(test)]
const BACKDROP_TAPS: [u32; 3] = [1, 6, 12];

/// The uniform for `r` at `seconds`, drawn at `quality` (see environment.wgsl for the layout), over a stage that is
/// `bg` (linear) with no environment.
pub fn pack(r: &Resolved, quality: Quality, seconds: f32, bg: [f32; 3]) -> Draw {
    let mut u = [0.0f32; VEC4 * 4];
    let mut put = |i: usize, v: [f32; 4]| u[i * 4..i * 4 + 4].copy_from_slice(&v);
    let rgb = |c: [f32; 3], w: f32| [c[0], c[1], c[2], w];
    // A paused motion's time stands still too: the drops on the glass and a car's road hold where
    // they are.
    let t = r.motion.time(seconds);
    put(0, [1.0, backdrop_blur(), quality.code(), t]);
    // A car's turns carry the sun round the sky (#1382); elsewhere it stays put.
    let sun = r.sun_dir_at(t);
    put(1, [sun[0], sun[1], sun[2], r.sun_lux]);
    put(2, rgb(r.sun_color, r.rain));
    put(3, rgb(r.zenith, r.f0));
    put(4, rgb(r.horizon, r.roughness));
    put(5, rgb(r.ground, r.screen_nits));
    // `mat3x3f(a, b, c)` takes columns: the transpose of the row-major pose.
    let pose = r.motion.pose(seconds);
    let m = pose.matrix();
    for (i, col) in (0..3).map(|j| [m[0][j], m[1][j], m[2][j], 0.0]).enumerate() {
        put(6 + i, col);
    }
    for (i, lamp) in r.lamps.iter().take(2).enumerate() {
        put(9 + 2 * i, [lamp.direction[0], lamp.direction[1], lamp.direction[2], lamp.radius]);
        let c = sim_body::environment::kelvin_rgb(lamp.kelvin);
        put(10 + 2 * i, [c[0] * lamp.nits, c[1] * lamp.nits, c[2] * lamp.nits, 1.0]);
    }
    put(13, [r.wetness, r.intensity, r.glare_scale(), r.screen_scale(pose.roll)]);
    // The one environment whose block it is tags and fills the shared block; the others leave it
    // (one line a preset, sorted).
    city::pack(r, &mut u);
    forest::pack(r, &mut u);
    highway::pack(r, t, &mut u);
    jog::pack(r, seconds, &mut u);
    Draw { uniform: u, stage: stage(r, bg), pinned: r.quality.is_some() }
}

/// The phone camera the backdrop is seen through (#1530): portrait mode on a phone's 2x lens (52
/// mm, full-frame equivalent) at f/2.8, framing the stage's `BACKDROP_FIELD_M` (a phone and its
/// margins) on a 24 mm-high frame and focused on the device.
const BACKDROP_LENS_MM: f32 = 52.0;
const BACKDROP_F_NUMBER: f32 = 2.8;
const BACKDROP_FRAME_MM: f32 = 24.0;
const BACKDROP_FIELD_M: f32 = 0.19;
/// How far behind the device its surroundings are, meters.
const BACKDROP_M: f32 = 15.0;

/// The camera's magnification and the distance it focuses at (meters) to frame the stage.
fn backdrop_focus() -> (f32, f32) {
    let m = BACKDROP_FRAME_MM / (BACKDROP_FIELD_M * 1000.0);
    (m, BACKDROP_LENS_MM * (1.0 + 1.0 / m) / 1000.0)
}

/// The backdrop's blur: the radius of a background point's circle of confusion, in heights of the
/// frame. A thin lens of focal length f at f-number N focused at s with magnification m blurs a
/// point D away into a disc c = f·m/N·(D − s)/D across.
pub(crate) fn backdrop_blur() -> f32 {
    let (m, s) = backdrop_focus();
    let c = BACKDROP_LENS_MM * m / BACKDROP_F_NUMBER * (BACKDROP_M - s) / BACKDROP_M;
    0.5 * c / BACKDROP_FRAME_MM
}

/// The stage's angle, radians a stage height: the field over the focus distance
/// (environment.wgsl's `BACKDROP_FOV`, which a test checks against it).
#[cfg(test)]
fn backdrop_fov() -> f32 {
    BACKDROP_FIELD_M / backdrop_focus().1
}

/// The color behind the device: the sky's light seen through an exposure that keeps a bright day
/// from blowing the window out (a quarter of the way from the window's dark, `bg`, to the sky).
pub(crate) fn stage(r: &Resolved, bg: [f32; 3]) -> [f32; 3] {
    if let Some(c) = &r.city {
        return city::stage(r, c, bg);
    }
    let expose = |nits: f32| 1.0 - (-nits / 4000.0).exp();
    let sky = [0, 1, 2].map(|i| expose(0.5 * (r.horizon[i] + r.zenith[i])));
    [0, 1, 2].map(|i| bg[i] + 0.45 * (sky[i] - bg[i]))
}

/// A dark stage for the tests, as the window's is.
#[cfg(test)]
pub(crate) const DARK: [f32; 3] = [0.012; 3];

/// [`pack`] over the [`DARK`] stage.
#[cfg(test)]
pub(crate) fn pack_on_dark(r: &Resolved, quality: Quality, seconds: f32) -> Draw {
    pack(r, quality, seconds, DARK)
}

/// The meter, the governor and the frame log are process-wide: tests that touch them take turns.
#[cfg(test)]
pub(crate) fn serial() -> std::sync::MutexGuard<'static, ()> {
    static SERIAL: Mutex<()> = Mutex::new(());
    SERIAL.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod tests {
    use super::jog::jogging;
    use super::*;
    use sim_body::environment::{Coating, Hold, Settings, Weather};

    fn resolved(s: Settings) -> Resolved {
        s.resolve().expect("ok").expect("on")
    }

    /// Each environment that packs a block of its own: its `KIND` and how many of the shared
    /// block's vec4s it takes. A new environment that packs one adds its row here (sorted).
    const BLOCKS: &[(&str, u32, usize)] = &[
        ("forest", forest::KIND, forest::VEC4),
        ("highway", highway::KIND, highway::VEC4),
        ("jogging", jog::KIND, jog::VEC4),
        ("night_city", city::KIND, city::VEC4),
    ];

    /// #1480: every level does more work than the one below in every environment, not only in rain:
    /// the backdrop behind the device (the whole stage, every frame) evaluates more for each pixel at
    /// medium than at low and at high than at medium, for each preset's synthetic scene, a lit night
    /// city's and a runner's (in the hand and on the wrist) included; and the shader's counts are
    /// the ones counted here.
    #[test]
    fn each_quality_level_does_more_backdrop_work_in_every_environment() {
        let wgsl = super::super::gpu::SCENE_WGSL;
        for (prefix, counts) in [("BACKDROP_TAPS", BACKDROP_TAPS), ("JOG_TAPS", jog::TAPS), ("CITY_BACKDROP_FIELDS", city::BACKDROP_FIELDS)]
        {
            for (level, n) in ["LOW", "MEDIUM", "HIGH"].iter().zip(counts) {
                let line = format!("const {prefix}_{level}: u32 = {n}u;");
                assert!(wgsl.contains(&line), "the shader should say {line}");
            }
        }
        let mut scenes: Vec<(String, Settings)> = sim_body::environment::PRESETS
            .iter()
            .map(|p| (p.name.to_string(), Settings { name: p.name.into(), ..Settings::default() }))
            .collect();
        let night = Settings { name: "night_city".into(), time_of_day: Some(22.0), ..Settings::default() };
        scenes.push(("night_city at 22:00".into(), night));
        for hold in [Hold::Hand, Hold::Wrist] {
            scenes.push((format!("jogging, {hold:?}"), jogging(hold, 5.0, Quality::High)));
        }
        let mut kinds = std::collections::BTreeSet::new();
        for (name, settings) in scenes {
            let r = resolved(settings);
            let [low, medium, high] = [Quality::Low, Quality::Medium, Quality::High].map(|q| pack_on_dark(&r, q, 1.0));
            kinds.insert((low.kind(), low.carried(), low.backdrop_work()));
            let work = [&low, &medium, &high].map(Draw::backdrop_work);
            assert!(work[0] < work[1] && work[1] < work[2], "{name}: backdrop work at low, medium, high {work:?}");
        }
        let lit_city = kinds.iter().any(|(k, _, _)| *k == city::KIND);
        let carried = kinds.iter().any(|(_, c, _)| *c);
        assert!(lit_city && carried, "the scenes take the city's and the trail's branches: {kinds:?}");
    }

    /// #1530: the backdrop is blurred as portrait mode blurs a background 15 m behind a phone it
    /// frames: a disc about a tenth of the frame across, focused about half a meter off, and the
    /// shader's field of view is the one the camera frames.
    #[test]
    fn the_backdrop_is_blurred_as_a_phone_camera_would_blur_it() {
        let blur = backdrop_blur();
        assert!((0.03..0.07).contains(&blur), "blur {blur}");
        let (_, focus) = backdrop_focus();
        assert!((0.4..0.55).contains(&focus), "focus {focus} m");
        let fov = format!("const BACKDROP_FOV: f32 = {:.2};", backdrop_fov());
        assert!(super::super::gpu::SCENE_WGSL.contains(&fov), "environment.wgsl should say {fov}");
        let d = pack_on_dark(&resolved(Settings { name: "daylight".into(), ..Settings::default() }), Quality::Low, 0.0);
        assert_eq!(d.uniform[1], blur, "env[0].y carries the blur");
    }

    /// Two environments reading each other's slots switch each other's effect on in the shader,
    /// and nothing else notices (#1380 and #1381 both took slot 14). They share one block, so each
    /// tags it with its own `KIND` (distinct, never 0), fits in it, writes only its own share of it
    /// and none of it when it doesn't apply; the shader reads each only under its tag.
    #[test]
    fn every_environments_uniform_slots_are_its_own() {
        let mut kinds: Vec<u32> = BLOCKS.iter().map(|(_, k, _)| *k).collect();
        kinds.sort_unstable();
        kinds.dedup();
        assert_eq!(kinds.len(), BLOCKS.len(), "each environment's KIND is its own");
        assert!(!kinds.contains(&0), "0 is no environment's block");
        for (name, _, vec4) in BLOCKS {
            assert!(*vec4 <= EXTRA_VEC4, "{name}'s block fits the shared one");
        }
        assert_eq!(VEC4, GLASS_VEC4 + 1 + EXTRA_VEC4, "the glass, the tag, the block");
        for p in sim_body::environment::PRESETS {
            let own = BLOCKS.iter().find(|(n, ..)| *n == p.name);
            // Before dawn, by day and at night: the city's lights are on only at night, the highway's
            // block and the forest's canopy at any hour.
            for hours in [3.0, 16.5, 22.0] {
                let r = resolved(Settings { name: p.name.into(), time_of_day: Some(hours), ..Settings::default() });
                let d = pack_on_dark(&r, Quality::High, 3.0);
                assert_eq!(d.carried(), p.name == "jogging", "{}: only a runner draws the trail", p.name);
                assert_eq!(d.kind(), own.map_or(0, |(_, k, _)| *k), "{} at {hours} tags the block as its own", p.name);
                let len = own.map_or(0, |(.., n)| *n);
                if let (Some(_), 22.0) = (own, hours) {
                    assert!(d.uniform[EXTRA_AT * 4..(EXTRA_AT + len) * 4].iter().any(|v| *v != 0.0), "{} packs its block", p.name);
                }
                for slot in EXTRA_AT + len..VEC4 {
                    assert_eq!(d.uniform[slot * 4..slot * 4 + 4], [0.0; 4], "{} at {hours} writes slot {slot}, past its own", p.name);
                }
                assert_eq!(d.uniform[KIND_AT * 4 + 1..KIND_AT * 4 + 4], [0.0; 3], "the tag's yzw stay zero");
            }
        }
        let wgsl = super::super::gpu::SCENE_WGSL;
        for (name, kind, wgsl_const) in [
            ("city", city::KIND, "CITY_KIND"),
            ("forest", forest::KIND, "FOREST_KIND"),
            ("highway", highway::KIND, "HIGHWAY_KIND"),
            ("jog", jog::KIND, "JOG_KIND"),
        ] {
            assert!(wgsl.contains(&format!("const {wgsl_const}: u32 = {kind}u;")), "environment_{name}.wgsl's {wgsl_const} is its KIND");
        }
        assert!(wgsl.contains(&format!("env: array<vec4f, {GLASS_VEC4}>,")), "scene.wgsl's env array is the glass's");
        assert!(wgsl.contains(&format!("env_extra: array<vec4f, {EXTRA_VEC4}>,")), "scene.wgsl's shared block is EXTRA_VEC4 long");
    }

    /// #1384: the frame log's lines say what the bench reads: the frame's times, the quality it
    /// drew at, and the governor's steps.
    #[test]
    fn the_frame_log_writes_frames_steps_and_resets() {
        let row = Row { interval_ms: Some(16.7), cpu_ms: 1.5, gpu_ms: None, render_ms: Some(16.7), drawn: Some((Quality::Low, true)) };
        let v: serde_json::Value = serde_json::from_str(&row.json(7)).expect("json");
        assert_eq!((v["frame"].as_u64(), v["quality"].as_str(), v["pinned"].as_bool()), (Some(7), Some("low"), Some(true)));
        assert!(v["gpu_ms"].is_null() && (v["interval_ms"].as_f64().expect("ms") - 16.7).abs() < 1e-4);
        let off = Row { drawn: None, ..row };
        assert_eq!(serde_json::from_str::<serde_json::Value>(&off.json(0)).expect("json")["quality"], "off");
        let step: serde_json::Value =
            serde_json::from_str(&Step { from: Quality::High, to: Quality::Medium, render_ms: 24.0 }.json(9)).expect("json");
        assert_eq!((step["step"]["from"].as_str(), step["step"]["to"].as_str()), (Some("high"), Some("medium")));

        // Through the meter: a GPU-bound run at high steps down, and the log says when.
        let _turn = serial();
        #[derive(Clone, Default)]
        struct Sink(std::sync::Arc<Mutex<Vec<u8>>>);
        impl Write for Sink {
            fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap_or_else(|e| e.into_inner()).extend_from_slice(b);
                Ok(b.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        // Window tests in other modules reset the shared meter from their polls (a reset line in
        // the log): a run that saw one measured a governor that started over, so it runs again.
        for _ in 0..50 {
            let sink = Sink::default();
            set_log(Some(Box::new(sink.clone())), |_| {});
            reset_meter();
            // 16 ms frames of 3 ms CPU on a stepped clock (#1512), each with 30 ms of GPU time.
            let mut clock = Clock::new();
            let _ = frame_begin(clock.0);
            for _ in 0..200 {
                let began = frame_begin(clock.advance(13));
                gpu_sample(30.0, epoch());
                frame_end(began, clock.advance(3), AUTO);
            }
            set_log(None, |_| {});
            let text = String::from_utf8(sink.0.lock().unwrap_or_else(|e| e.into_inner()).clone()).expect("utf-8");
            let lines: Vec<serde_json::Value> = text.lines().map(|l| serde_json::from_str(l).expect("a JSON line")).collect();
            if lines.iter().filter(|l| l.get("reset").is_some()).count() > 1 {
                continue;
            }
            assert_eq!(lines[0]["reset"], true, "the reset first");
            assert_eq!(lines.iter().filter(|l| l.get("cpu_ms").is_some()).count(), 200, "a line a frame");
            let steps: Vec<_> = lines.iter().filter_map(|l| l.get("step")).collect();
            assert_eq!(steps.first().map(|s| (s["from"].as_str(), s["to"].as_str())), Some((Some("high"), Some("medium"))), "{text}");
            assert!(lines.iter().any(|l| l["gpu_ms"].as_f64() == Some(30.0)));
            return;
        }
        panic!("the meter was reset during every attempt");
    }

    /// A log whose write fails is closed and says so once, rather than on every frame.
    #[test]
    fn a_frame_log_that_cannot_be_written_closes_and_says_so_once() {
        static SAID: AtomicU32 = AtomicU32::new(0);
        struct Full;
        impl Write for Full {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(std::io::ErrorKind::StorageFull.into())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let _turn = serial();
        set_log(Some(Box::new(Full)), |_| {
            SAID.fetch_add(1, Ordering::Relaxed);
        });
        for _ in 0..3 {
            log(true, |n| format!("{n}"));
        }
        assert_eq!(SAID.load(Ordering::Relaxed), 1);
    }

    /// The stage's color is the caller's, tinted by the sky.
    #[test]
    fn the_stage_starts_from_the_color_it_is_given() {
        let r = resolved(Settings { name: "daylight".into(), ..Settings::default() });
        let [dark, light] = [[0.0; 3], [1.0; 3]].map(|bg| pack(&r, Quality::High, 0.0, bg));
        assert_eq!(dark.uniform, light.uniform, "only the stage differs");
        for (d, l) in dark.stage.iter().zip(light.stage) {
            assert!((l - d - 0.55).abs() < 1e-5, "{:?} {:?}", dark.stage, light.stage);
        }
    }

    /// #1460 with #1384: a frame whose only lit scene is a split pane beside an unlit stage still
    /// feeds the governor its cost (and the log calls it the governor's quality); the frame log's
    /// unlit baseline feeds nothing.
    #[test]
    fn a_frame_lit_only_by_a_side_pane_feeds_the_governor_and_the_baseline_does_not() {
        let _turn = serial();
        let run = |metering: Metering| {
            for _ in 0..50 {
                reset_meter();
                let epoch = super::epoch();
                let mut clock = Clock::new();
                let _ = frame_begin(clock.0);
                for _ in 0..200 {
                    let began = frame_begin(clock.advance(13));
                    gpu_sample(30.0, super::epoch());
                    frame_end(began, clock.advance(3), metering);
                }
                let fed = meter(|m| m.governor.quality());
                // A reset from another module's window test (it bumps the epoch, as a step does,
                // but leaves the governor at high) is told apart by the governor still at high.
                if super::epoch() != epoch && fed == Quality::High {
                    continue;
                }
                return fed;
            }
            panic!("the meter was reset during every attempt");
        };
        assert!(run(Metering { govern: true, drawn: None }) < Quality::High, "the lit pane's 30 ms steps the governor down");
        assert_eq!(run(Metering { govern: false, drawn: None }), Quality::High, "the baseline governs nothing");
        let row = Row { interval_ms: None, cpu_ms: 1.0, gpu_ms: None, render_ms: None, drawn: Some((Quality::Medium, false)) };
        assert_eq!(serde_json::from_str::<serde_json::Value>(&row.json(0)).expect("json")["quality"], "medium");
    }

    #[test]
    fn the_uniform_is_what_the_shader_reads() {
        let r = resolved(Settings { name: "daylight".into(), time_of_day: Some(12.0), ..Settings::default() });
        let d = pack_on_dark(&r, Quality::High, 0.0);
        assert_eq!(d.uniform.len(), VEC4 * 4);
        assert_eq!(d.uniform[..4], [1.0, backdrop_blur(), 2.0, 0.0], "on, the backdrop's blur, quality high, time 0");
        let sun = &d.uniform[4..8];
        assert!((sun[..3].iter().map(|v| v * v).sum::<f32>() - 1.0).abs() < 1e-4 && sun[3] > 90_000.0, "{sun:?}");
        assert_eq!((d.uniform[15], d.uniform[19], d.uniform[23]), (0.04, 0.02, r.screen_nits), "F0, roughness, the screen");
        // The pose is a rotation: its columns are unit vectors, and the hand holds the phone leaned back.
        let moving = pack_on_dark(&r, Quality::Low, 0.0);
        let col0 = &moving.uniform[24..27];
        assert!((col0.iter().map(|v| v * v).sum::<f32>() - 1.0).abs() < 1e-4);
        assert!(moving.uniform[29] > 0.2, "leaned back: the normal's up part, {}", moving.uniform[29]);
        assert_eq!(moving.uniform[2], 0.0, "quality low");
        // The pose is a rotation that changes with time.
        let later = pack_on_dark(&r, Quality::Low, 1.7);
        assert_ne!(later.uniform[24..36], moving.uniform[24..36]);
    }

    #[test]
    fn rain_and_coating_reach_the_uniform() {
        let r = resolved(Settings {
            name: "daylight".into(),
            weather: Some(Weather::Rain),
            coating: Some(Coating::AntiReflective),
            ..Settings::default()
        });
        let d = pack_on_dark(&r, Quality::Medium, 0.0);
        assert_eq!((d.uniform[11], d.uniform[15]), (1.0, 0.01), "rain, F0");
        assert_eq!(d.uniform[52], 1.0, "wet");
        assert!(d.uniform[8..11] != [0.0; 3], "the sun's color");
    }

    #[test]
    fn sunlight_reaches_the_uniform_and_the_readout_follows_the_glare() {
        let on = |f: &dyn Fn(&mut Settings)| {
            let mut v = Settings { name: "sunlight".into(), time_of_day: Some(12.0), quality: Some(Quality::High), ..Settings::default() };
            f(&mut v);
            resolved(v)
        };
        let glint = on(&|v| v.tilt = Some(35.0));
        let d = pack_on_dark(&glint, Quality::High, 0.0);
        assert_eq!(d.uniform[52..56], [0.0, 1.0, 1.0, 1.0], "wet, intensity, no lenses");
        // A held device is steady: the pose at any time is the same, so the view needn't redraw.
        assert!(!glint.motion.moves());
        assert_eq!(pack_on_dark(&glint, Quality::High, 9.0).uniform[24..36], d.uniform[24..36]);
        // Polarized lenses: less reflected light, and Malus's share of the screen's own.
        let lens = on(&|v| (v.polarized, v.roll) = (Some(true), Some(45.0)));
        let l = pack_on_dark(&lens, Quality::High, 0.0);
        assert!(
            (l.uniform[54] - sim_body::environment::POLARIZED_GLARE).abs() < 1e-6 && (l.uniform[55] - 0.5).abs() < 1e-3,
            "{:?}",
            &l.uniform[52..56]
        );
        let washed = contrast_text(&glint, 0.0).expect("sunlight has a readout");
        assert!(washed.contains("washed out"), "{washed}");
        // Under full cloud the same tilt reflects a flat sky: a dim screen is only fit for large text, a bright one reads.
        let gray = |b: f32| {
            contrast_text(&on(&|v| (v.tilt, v.cloud_cover, v.brightness) = (Some(35.0), Some(1.0), Some(b))), 0.0).expect("readout")
        };
        assert!(gray(0.5).contains("large text only"), "{}", gray(0.5));
        assert!(gray(1.0).contains("readable"), "{}", gray(1.0));
        assert_eq!(contrast_text(&resolved(Settings { name: "daylight".into(), ..Settings::default() }), 0.0), None);
    }

    #[test]
    fn the_stage_follows_the_sky_and_stays_a_color() {
        let day = stage(&resolved(Settings { name: "daylight".into(), time_of_day: Some(12.0), ..Settings::default() }), DARK);
        let night = stage(&resolved(Settings { name: "daylight".into(), time_of_day: Some(0.5), ..Settings::default() }), DARK);
        assert!(day.iter().sum::<f32>() > night.iter().sum::<f32>());
        assert!(day.iter().chain(&night).all(|c| (0.0..=1.0).contains(c)), "{day:?} {night:?}");
    }

    /// A frame drawn at the governor's quality (the quality named isn't what it governs on).
    const AUTO: Metering = Metering { govern: true, drawn: Some((Quality::High, false)) };

    /// #1440: at 60 Hz the frame interval is 16.7 ms however light the frame is, so a governor
    /// fed intervals could never see headroom. Fed render times it steps back up; a frame that
    /// ran past the budget still counts as one.
    #[test]
    fn the_governor_steps_back_up_on_a_60_hz_display_and_still_steps_down_on_an_overrun() {
        let budget = BUDGET_MS * SLACK;
        let mut intervals = Governor::new(Quality::Low, budget);
        let mut render = Governor::new(Quality::Low, budget);
        for _ in 0..2000 {
            intervals.push(16.7);
            render.push(render_sample(Some(16.7), 3.0, None));
        }
        assert_eq!(intervals.quality(), Quality::Low, "the interval can't show headroom");
        assert_eq!(render.quality(), Quality::High, "the render time can");
        let mut slow = Governor::new(Quality::High, budget);
        for _ in 0..200 {
            slow.push(render_sample(Some(30.0), 3.0, None));
        }
        assert_eq!(slow.quality(), Quality::Low, "a 30 ms interval is an overrun whatever the CPU took");
        assert_eq!(render_sample(None, 4.0, None), 4.0, "the first frame of a run has no interval");
    }

    /// #1479: a frame the GPU takes 24 ms over, with 3 ms of CPU, is a 24 ms frame; and a GPU-bound
    /// scene just under the budget no longer reads as a cheap one that the governor steps up on.
    #[test]
    fn a_gpu_bound_frame_costs_what_the_gpu_took() {
        assert_eq!(render_sample(None, 3.0, Some(24.0)), 24.0);
        assert_eq!(render_sample(Some(16.7), 3.0, Some(14.0)), 14.0, "the slower of cpu and gpu");
        assert_eq!(render_sample(Some(16.7), 9.0, Some(4.0)), 9.0, "cpu-bound");
        assert_eq!(render_sample(Some(40.0), 3.0, Some(10.0)), 40.0, "an overrun still shows in the interval");
        // A scene whose GPU time is 22 ms at high and 6 ms at medium, on a 60 Hz display with 3 ms of
        // CPU: the interval shows nothing under the budget either way.
        let budget = BUDGET_MS * SLACK;
        let mut cpu_only = Governor::new(Quality::High, budget);
        let mut metered = Governor::new(Quality::High, budget);
        let mut downs = 0;
        for _ in 0..3000 {
            cpu_only.push(render_sample(Some(16.7), 3.0, None));
            let gpu = if metered.quality() == Quality::High { 22.0 } else { 6.0 };
            let before = metered.quality();
            metered.push(render_sample(Some(16.7), 3.0, Some(gpu)));
            downs += usize::from(metered.quality() < before);
        }
        assert_eq!(cpu_only.quality(), Quality::High, "blind to the GPU, high looks fine");
        assert!(downs >= 1, "metered, the governor sees 22 ms and steps down");
        assert!(downs <= 5, "and backs off from retrying high: {downs} step-downs in 3000 frames");
    }

    /// #1440: a new environment, one switched on or off, or another device starts at high again.
    #[test]
    fn resetting_the_meter_returns_the_governor_to_high() {
        let _turn = serial();
        let auto = resolved(Settings { name: "daylight".into(), ..Settings::default() });
        meter(|m| m.governor = Governor::new(Quality::Low, BUDGET_MS * SLACK));
        assert_eq!(quality(&auto), Quality::Low);
        reset_meter();
        assert_eq!(quality(&auto), Quality::High);
        assert!(meter(|m| m.frames.report().is_none() && m.cpu.report().is_none()), "the times go too");
    }

    /// The HUD's tone follows the tail of the frame times it reports.
    #[test]
    fn the_hud_says_whether_the_tail_is_inside_the_budget() {
        let _turn = serial();
        reset_meter();
        let r = resolved(Settings { name: "daylight".into(), ..Settings::default() });
        meter(|m| (0..30).for_each(|_| m.frames.push(30.0)));
        assert!(!hud_sample(&r).1, "30 ms frames are over the 60 fps budget");
        reset_meter();
        meter(|m| (0..30).for_each(|_| m.frames.push(16.7)));
        assert!(hud_sample(&r).1, "a 60 Hz display's 16.7 ms is inside it with the slack");
    }

    /// A clock the tests step: frames begin and end at the times it reads, however loaded the host.
    struct Clock(Duration);

    impl Clock {
        fn new() -> Self {
            Clock(Duration::from_secs(5))
        }

        fn advance(&mut self, ms: u64) -> Duration {
            self.0 += Duration::from_millis(ms);
            self.0
        }
    }

    /// #1512: on a stepped clock, a 16 ms frame after a 5 ms one is counted, and a frame after a
    /// 5 s gap is a still scene waking, not a frame time.
    #[test]
    fn the_meter_counts_continuous_frames_and_ignores_a_still_scene_waking() {
        let _turn = serial();
        // Window tests in other modules run beside this one, and a selection change in their poll
        // resets the shared meter (`reset_meter` bumps the epoch, as a quality step does): a run
        // that saw the epoch move measured a meter that changed under it, so it starts over.
        for _ in 0..50 {
            reset_meter();
            let epoch = super::epoch();
            let mut clock = Clock::new();
            let began = frame_begin(clock.0);
            frame_end(began, clock.advance(5), AUTO);
            let opening = meter(|m| m.frames.report());
            let cpu = meter(|m| m.cpu.report().map(|r| r.max_ms.round()));
            let _ = frame_begin(clock.advance(11));
            let first = meter(|m| m.frames.report().map(|r| r.max_ms.round()));
            let _ = frame_begin(clock.advance(20));
            let second = meter(|m| m.frames.report().map(|r| r.max_ms.round()));
            let before = meter(|m| m.frames.report().map(|r| r.avg_ms));
            let _ = frame_begin(clock.advance(5000));
            let after = meter(|m| m.frames.report().map(|r| r.avg_ms));
            let _ = frame_begin(clock.advance(30));
            let resumed = meter(|m| m.frames.report().map(|r| r.max_ms.round()));
            if super::epoch() != epoch {
                continue;
            }
            assert_eq!(opening, None, "the first frame of a run has no interval");
            assert_eq!(cpu, Some(5.0), "its CPU time is counted");
            assert_eq!(first, Some(16.0), "16 ms since the last frame began");
            assert_eq!(second, Some(20.0));
            assert_eq!(after, before, "a 5 s gap is not a frame time");
            assert_eq!(resumed, Some(30.0), "the next frame starts a run again");
            return;
        }
        panic!("the meter was reset during every attempt");
    }

    /// #1520: a software renderer drawing a swaying scene a second a frame feeds the governor, which
    /// steps down; the same seconds-apart frames of a still scene woken each time don't feed it. (A
    /// meter of its own: the window tests' polls reset the shared one.)
    #[test]
    fn slow_continuous_frames_step_down_and_a_still_scene_waking_does_not() {
        let run = |asked: bool| {
            let (mut m, mut clock) = (Meter::new(), Clock::new());
            for _ in 0..200 {
                if asked {
                    m.cadence.ask();
                }
                m.begin(clock.advance(1000));
                m.end(2.0, true, None);
            }
            (m.governor.quality(), m.frames.report().is_some())
        };
        assert_eq!(run(true), (Quality::Low, true), "1 s frames asked for at once are frame times");
        assert_eq!(run(false), (Quality::High, false), "a still scene's gaps are not");
    }

    /// #1520: with the quality pinned the governor isn't fed, so it never bumps the epoch and drops
    /// GPU samples that measured the pinned quality.
    #[test]
    fn a_pinned_quality_does_not_step_the_governor_or_drop_gpu_samples() {
        let run = |pinned: bool| {
            let (mut m, mut clock, mut steps) = (Meter::new(), Clock::new(), 0);
            for _ in 0..200 {
                m.begin(clock.advance(40));
                m.gpu_pending = Some(38.0);
                steps += usize::from(m.end(2.0, !pinned, None).1.is_some());
            }
            (steps, m)
        };
        let (steps, m) = run(true);
        assert_eq!(steps, 0, "no step, so no new generation");
        assert_eq!((m.governor.quality(), m.gpu_latest), (Quality::High, Some(38.0)));
        assert!(m.frames.report().is_some(), "the HUD still reports the frame times");
        let (steps, m) = run(false);
        assert!(steps > 0 && m.governor.quality() < Quality::High, "not pinned, the same 40 ms frames step down");
    }

    #[test]
    fn a_pinned_quality_wins_over_the_governor_and_the_hud_says_so() {
        let _turn = serial();
        let pinned = resolved(Settings { name: "daylight".into(), quality: Some(Quality::Low), ..Settings::default() });
        assert_eq!(quality(&pinned), Quality::Low);
        assert!(hud_sample(&pinned).0.contains("(pinned)"));
        let auto = resolved(Settings { name: "daylight".into(), ..Settings::default() });
        assert!(!hud_sample(&auto).0.contains("pinned"));
    }

    /// One frame of a metered run: its CPU time elapses, the samples whose readback arrives now
    /// (each with the generation it was recorded under) are delivered, and the frame ends.
    /// The frames are 16 ms apart with 3 ms of CPU time, on the test's clock.
    fn metered_frame(clock: &mut Clock, arrivals: &[(f32, u32)]) {
        let began = frame_begin(clock.advance(13));
        for &(ms, epoch) in arrivals {
            gpu_sample(ms, epoch);
        }
        frame_end(began, clock.advance(3), AUTO);
    }

    /// #1493: a readback comes 1-3 frames late, so after a step down the next frames' samples
    /// still measured the quality left. They are dropped, so high's 22 ms doesn't push medium
    /// (6 ms of GPU time) on down to low.
    #[test]
    fn late_gpu_samples_from_the_quality_left_do_not_cascade_the_step_down() {
        let _turn = serial();
        reset_meter();
        let mut in_flight: std::collections::VecDeque<(f32, u32)> = Default::default();
        let mut lowest = Quality::High;
        let mut stepped = false;
        let mut clock = Clock::new();
        for _ in 0..600 {
            // The frame recorded now, at the quality it draws at, delivers 3 frames from now.
            let q = meter(|m| m.governor.quality());
            in_flight.push_back((if q == Quality::High { 22.0 } else { 6.0 }, epoch()));
            let arrived = if in_flight.len() > 3 { in_flight.pop_front().into_iter().collect() } else { vec![] };
            metered_frame(&mut clock, &arrived);
            let now = meter(|m| m.governor.quality());
            stepped |= now < Quality::High;
            lowest = lowest.min(now);
        }
        assert!(stepped, "22 ms of GPU time at high steps down");
        assert_eq!(lowest, Quality::Medium, "and stale high samples don't carry it on to low");
    }

    /// #1493: each split pane meters its own pass; the frame costs all of them.
    #[test]
    fn the_gpu_samples_of_split_panes_add_up() {
        let _turn = serial();
        reset_meter();
        let e = epoch();
        let mut clock = Clock::new();
        let _ = frame_begin(clock.0);
        let began = frame_begin(clock.advance(16));
        gpu_sample(5.0, e);
        gpu_sample(7.0, e);
        gpu_sample(9.0, e.wrapping_add(1));
        frame_end(began, clock.advance(3), AUTO);
        assert_eq!(meter(|m| m.gpu_latest), Some(12.0), "two panes, 5 + 7 ms, and the stale one dropped");
        let began = frame_begin(clock.advance(13));
        frame_end(began, clock.advance(3), AUTO);
        assert_eq!(meter(|m| m.gpu_latest), Some(12.0), "a frame with no fresh sample keeps the last sum");
    }
}
