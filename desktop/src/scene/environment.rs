//! Environment effects in the 3D view (#1378): the glass over the live screen lit by the device's
//! environment (`sim_core::environment`, set with the API's `environment`). This module reads the
//! saved settings, keeps the frame-time meter and quality governor, packs what the shader wants
//! (`environment.wgsl`, appended to scene.wgsl) and draws the frame-time HUD. The scene's own
//! files change by a few lines: the frame uniform grows by [`VEC4`] and the screen's branch calls
//! the glass.
//!
//! The pose motion (a hand's sway) moves the light over the glass, never the drawn body, so taps
//! (`pick`) and the dev overlays (Rune layers above the slot) stay exact through it. A runner's
//! bob and sway (`jogging`, #1383) move the world drawn behind the device instead, as the eye held
//! on the screen sees it, and blur only that. With no environment, nothing here runs and the glass
//! is what it was.

use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use rune::tok::{radius, type_};
use rune::{Color, El, Tx, col, text};
use sim_api::EnvironmentStore as Store;
use sim_core::environment::{BUDGET_MS, Cadence, FrameTimes, Governor, Hold, Quality, Resolved, Settings, Weather};

use crate::State;

pub mod city;

/// Where each environment's block starts in the frame uniform's `env` (vec4s): the glass's own
/// slots run from 0 to [`FOREST_AT`], then one block per environment that needs one, in this
/// order and never overlapping (`every_environments_uniform_slots_are_its_own` checks it).
/// The canopy overhead (#1381): one vec4 (environment.wgsl reads `fr.env[14]`). The night city
/// follows it at [`city::BASE`].
pub const FOREST_AT: usize = 14;
/// Jogging (#1383): the trail's switch, shade, roll and distance, then the world's shift and streak
/// (environment.wgsl's `JOG_AT`).
pub const JOGGING_AT: usize = city::BASE + city::VEC4;
pub const JOGGING_VEC4: usize = 2;
/// The highway drive (#1382): on, night, the windshield's rain and the road's curvature, then the
/// car's heading, speed and distance (environment.wgsl reads `fr.env[24]` and `fr.env[25]`).
pub const HIGHWAY_AT: usize = JOGGING_AT + JOGGING_VEC4;
pub const HIGHWAY_VEC4: usize = 2;

/// vec4s the environment adds to the frame uniform (`fr.env` in scene.wgsl): the glass's 14, the
/// forest's canopy, the night city's block, jogging's reserved pair, then the highway's.
pub const VEC4: usize = HIGHWAY_AT + HIGHWAY_VEC4;
/// Meters run wrap at this in the uniform, so the trail's texture keeps its precision (a multiple
/// of the shade's 7 m spacing).
const RUN_WRAP: f32 = 3500.0;
/// How often the settings file is looked at.
const CHECK: f64 = 0.5;
/// The HUD samples this often.
const HUD_EVERY: f64 = 1.0;
/// Points from the stage's left and bottom edges (the foldable's hinge controls' own inset).
const HUD_INSET: f32 = super::HINGE_INSET;
/// The element's key.
pub const HUD_KEY: &str = "env-hud";
/// A display's own refresh rounds a frame's interval up: a frame is over budget past the 60 fps
/// budget with this much slack.
const SLACK: f32 = 1.1;

/// The window's environment: what the device's saved settings resolve to.
#[derive(Debug, Default)]
pub struct Live {
    /// The device the settings were read for, and the file's time then.
    device: Option<String>,
    stamp: Option<SystemTime>,
    checked: f64,
    resolved: Option<Resolved>,
    /// A headless scene's or test's environment: the file is never read.
    fixed: bool,
    /// The HUD's text, as last sampled, and whether the tail was inside the budget then (so the
    /// element's build reads two fields and takes no lock).
    hud: Option<String>,
    /// The screen's contrast under the glare, as last sampled (environments that care).
    readout: Option<String>,
    hud_ok: bool,
    hud_at: f64,
    /// Seconds the pose motion has been running.
    pub started: Option<Instant>,
    /// A headless scene's moment of the motion, drawn instead of the running clock's.
    pinned_at: Option<f32>,
    /// The window's reduced-motion setting as the view last read it (`Cx::is_reduced_motion`;
    /// the view holds only `&State`, so it is an atomic it can set).
    reduced: AtomicBool,
    /// While reduced motion is on, the moment the motion stands still at, as a pause holds one.
    still_at: Option<f32>,
}

impl Live {
    pub fn resolved(&self) -> Option<&Resolved> {
        self.resolved.as_ref()
    }

    /// Sets the HUD's words (a headless scene's or a test's), as a sample would.
    pub fn set_hud(&mut self, text: &str) {
        self.hud = Some(text.to_owned());
        self.hud_ok = true;
    }

    /// Pins these settings for a headless scene.
    pub fn fix(&mut self, settings: &Settings) {
        self.resolved = settings.resolve().ok().flatten();
        self.fixed = true;
        self.pinned_at = None;
    }
}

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
    fn begin(&mut self, now: Instant) {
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

/// The main window drew a frame no scene of it was lit in (`gpu::metered`): a request made
/// meanwhile, and the last metered frame, no longer say anything about the next one (#1520).
pub fn unmetered() {
    meter(|m| m.cadence.rest());
}

/// A frame of the scene is about to be recorded: the time since the last one (when it was a
/// continuous run, [`Cadence`]) is its frame time. Returns when it began, for [`frame_end`].
pub fn frame_begin() -> Instant {
    frame_begin_at(Instant::now())
}

/// [`frame_begin`] at `now`: the clock is the caller's, so a test runs frames on a clock it steps.
fn frame_begin_at(now: Instant) -> Instant {
    meter(|m| m.begin(now));
    now
}

/// What a metered frame was, for the governor and the frame log.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Metering {
    /// Some scene on the frame is lit (the window's own 3D view or any split pane: `gpu::metered`),
    /// so the governor is fed the frame's cost, whether or not the window's own device is lit
    /// (#1460). False for the frame log's unlit baseline (#1384), which feeds nothing, and when
    /// every lit scene pins its quality (`gpu::pinned`, #1520): then none draws the governor's
    /// choice, and a step would only drop GPU samples that measured the pinned quality.
    pub govern: bool,
    /// The window's own environment's quality and whether it is pinned ([`drawn`]), when it has one.
    pub drawn: Option<(Quality, bool)>,
}

/// The frame's CPU time: encoding the scene, apart from what the GPU then spends. It and the
/// interval go to the governor as one sample ([`render_sample`]) when the frame
/// [`Metering::govern`]s.
pub fn frame_end(began: Instant, metering: Metering) {
    frame_end_at(began, Instant::now(), metering);
}

/// [`frame_end`] at `now`, on the caller's clock like [`frame_begin_at`].
fn frame_end_at(began: Instant, now: Instant, metering: Metering) {
    let cpu = now.saturating_duration_since(began).as_secs_f32() * 1000.0;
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

/// The quality the state's environment draws at and whether it is pinned; none with no environment.
pub fn drawn(s: &State) -> Option<(Quality, bool)> {
    s.envfx.resolved.as_ref().map(|r| (quality(r), r.quality.is_some()))
}

/// The frame log (#1384): `SIMEE_FRAME_LOG=<file>` writes a JSON line for every metered frame
/// of the 3D view and one for every step the governor takes, for `scripts/bench/environment.sh`
/// and for reading a live window's governor after the fact. Frames are metered while an
/// environment is on, and with the log on also without one (the studio's glass, for the
/// comparison). The line is written after the frame's CPU time is taken, so it isn't in it.
struct Log {
    out: Box<dyn Write + Send>,
    frame: u64,
}

static LOG: Mutex<Option<Log>> = Mutex::new(None);
static LOG_OPENED: OnceLock<bool> = OnceLock::new();

/// Opens `SIMEE_FRAME_LOG` the first time it is asked; whether a log is being written.
pub fn logging() -> bool {
    *LOG_OPENED.get_or_init(|| open_log(std::env::var_os("SIMEE_FRAME_LOG")))
}

/// Opens the log at `path` (none or empty: no log); whether one is being written.
fn open_log(path: Option<std::ffi::OsString>) -> bool {
    let Some(path) = path.filter(|p| !p.is_empty()) else { return false };
    match std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        Ok(f) => {
            set_log(Box::new(std::io::LineWriter::new(f)));
            true
        }
        Err(e) => {
            eprintln!("simee: SIMEE_FRAME_LOG={}: {e}; no frame log", path.to_string_lossy());
            false
        }
    }
}

fn set_log(out: Box<dyn Write + Send>) {
    *LOG.lock().unwrap_or_else(|e| e.into_inner()) = Some(Log { out, frame: 0 });
}

/// Writes the line(s) `line` makes of the frame's index, when a log is open, and counts a frame
/// when `frame` says the line is one; a write that fails closes the log (and says so once) rather
/// than failing every frame.
fn log(frame: bool, line: impl FnOnce(u64) -> String) {
    let mut guard = LOG.lock().unwrap_or_else(|e| e.into_inner());
    let Some(l) = guard.as_mut() else { return };
    let mut text = line(l.frame);
    text.push('\n');
    l.frame += u64::from(frame);
    if let Err(e) = l.out.write_all(text.as_bytes()) {
        eprintln!("simee: frame log: {e}; closed");
        *guard = None;
    }
}

/// Which GPU a pane meters on, and whether it has timestamp queries (without them no `gpu_ms`
/// comes, and the governor goes on the CPU time and overruns alone): a line in the frame log when
/// a pane's timer is first made, so a result says what drew it.
pub fn log_adapter(info: &wgpu::AdapterInfo, timestamps: bool) {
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
fn contrast_text(r: &Resolved, seconds: f32) -> Option<String> {
    if let Some(c) = &r.city {
        return Some(city::readout(r, c));
    }
    if r.canopy.is_some() {
        return forest_text(r, seconds);
    }
    let verdict = |c: f32| {
        if c >= 4.5 {
            "readable"
        } else if c >= 3.0 {
            "large text only"
        } else {
            "washed out"
        }
    };
    match (r.name, r.motion.gait) {
        // A drive's curves sweep the sun on and off the glass, so it reads out too (#1382).
        (name, None) if name == "sunlight" || r.drive.is_some() => {
            let c = r.contrast_at_time(seconds);
            Some(format!("contrast {c:.1}:1 · {}", verdict(c)))
        }
        // A runner's line says what the moment is: in sun or shade, and for a watch whether it is
        // raised for a glance, as well as the contrast the screen keeps then.
        (_, Some(g)) => {
            let t = r.motion.time(seconds);
            let c = r.contrast_at_time(seconds);
            let light = if r.sun_share(seconds) >= 0.5 { "sun" } else { "shade" };
            let glance = match g.hold {
                Hold::Wrist if g.glance(t) >= 0.5 => " · glancing",
                Hold::Wrist => " · arm swinging",
                Hold::Hand => "",
            };
            Some(format!("{light}{glance} · contrast {c:.1}:1 · {}", verdict(c)))
        }
        _ => None,
    }
}

/// The HUD's words: the frame time, its tail, the rate and the quality, then the CPU time; and
/// whether the tail is inside the budget.
fn hud_sample(r: &Resolved) -> (String, bool) {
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

/// Reads the selected device's saved settings when they change, keeps the HUD's text and asks for
/// frames while the pose moves. Returns whether the window needs a redraw.
pub fn poll(s: &mut State, t: f64, tx: &mut Tx) -> bool {
    let mut changed = false;
    if !s.envfx.fixed && t - s.envfx.checked >= CHECK {
        s.envfx.checked = t;
        let device = s.selected.clone();
        let store = crate::state_dir::get().map(|d| Store::at(d.join("environment")));
        let stamp = device.as_deref().zip(store.as_ref()).and_then(|(d, st)| st.modified(d));
        if device != s.envfx.device || stamp != s.envfx.stamp {
            let settings = device.as_deref().zip(store.as_ref()).and_then(|(d, st)| st.read(d).ok().flatten());
            // A runner's hold follows the device when the settings don't name one: a watch on the wrist.
            let form = crate::scene::body_for(s).map_or(sim_core::form_factor::FormFactor::Phone, |b| b.form_factor);
            let resolved = settings.and_then(|v| v.resolve_as(form).ok().flatten());
            // Looking at another device, or a file that holds the same thing, changes nothing drawn.
            changed = resolved != s.envfx.resolved;
            // A new environment, one on or off, or another device starts the governor over.
            if changed || device != s.envfx.device {
                reset_meter();
                s.envfx.hud_at = f64::NEG_INFINITY;
            }
            if changed {
                s.envfx.started = resolved.as_ref().map(|r| resumed_from(s.envfx.resolved.as_ref(), r));
                s.envfx.still_at = s.envfx.still_at.map(|_| clock(s));
            }
            s.envfx.readout = resolved.as_ref().and_then(|r| contrast_text(r, 0.0));
            s.envfx.resolved = resolved;
            (s.envfx.device, s.envfx.stamp) = (device, stamp);
        }
    }
    hold_for_reduced_motion(s);
    changed |= sample(s, t);
    if showing(s) {
        // The sway moves the light over the glass, not the UI: a timer frame redraws the scene
        // (the compositor always draws) and the tree is not rebuilt, so `changed` stays as it was.
        if running(s) {
            tx.wake_after(Duration::ZERO);
            ask_frame();
        }
        tx.wake_after(Duration::from_secs_f64(HUD_EVERY));
    }
    changed
}

/// When the motion of `new` began: now, or for a paused motion that runs again, as long ago as
/// the moment it was paused at, so it carries on from there rather than starting over.
fn resumed_from(old: Option<&Resolved>, new: &Resolved) -> Instant {
    let now = Instant::now();
    let paused = old.and_then(|o| o.motion.frozen.filter(|_| o.name == new.name));
    match paused {
        Some(t) if new.motion.moves() => now.checked_sub(Duration::from_secs_f32(t)).unwrap_or(now),
        _ => now,
    }
}

fn showing(s: &State) -> bool {
    s.view3d.on && s.view3d.supported && s.envfx.resolved.is_some()
}

/// The HUD's sampling, apart from the window's wake-ups: whether the view needs a rebuild (a
/// swaying pose alone does not: it redraws the scene without one).
fn sample(s: &mut State, t: f64) -> bool {
    let mut changed = false;
    if showing(s) {
        if t - s.envfx.hud_at >= HUD_EVERY {
            s.envfx.hud_at = t;
            let (text, ok) = match s.envfx.resolved.as_ref().map(hud_sample) {
                Some((text, ok)) => (Some(text), ok),
                None => (None, true),
            };
            let seconds = elapsed(s);
            changed |= text != s.envfx.hud || ok != s.envfx.hud_ok;
            s.envfx.hud = text;
            s.envfx.hud_ok = ok;
            // A held pose never changes the readout: it is built when the settings change (in
            // `poll`) and kept across the view being off, and only a moving pose rebuilds it, so
            // the steady case allocates nothing here.
            if running(s) {
                let readout = s.envfx.resolved.as_ref().and_then(|r| contrast_text(r, seconds));
                changed |= readout != s.envfx.readout;
                s.envfx.readout = readout;
            }
        }
    } else if s.envfx.hud.take().is_some() {
        changed = true;
    }
    changed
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
    /// Whether the environment draws its surroundings behind the device (a runner's trail), in
    /// place of the stage's color and the floor: a device carried in the hand stands on nothing.
    pub fn backdrop(&self) -> bool {
        self.uniform[JOGGING_AT * 4] > 0.5
    }
}

/// Seconds the pose motion has run, as the state's clock says: a headless scene's pinned moment, or
/// under reduced motion the moment it stands still at.
pub fn elapsed(s: &State) -> f32 {
    s.envfx.pinned_at.or(s.envfx.still_at).unwrap_or_else(|| clock(s))
}

/// Seconds since the motion started, whatever holds it.
fn clock(s: &State) -> f32 {
    s.envfx.started.map_or(0.0, |at| at.elapsed().as_secs_f32())
}

/// The view tells the environment whether the window asks for reduced motion.
pub fn note_reduced_motion(s: &State, on: bool) {
    s.envfx.reduced.store(on, Ordering::Relaxed);
    s.split.envs.note_reduced_motion(on);
}

/// Reduced motion holds every environment's motion (a hand's sway, a walk, a run) still where it
/// is, as a pause does, and lets it carry on from there when it is turned off.
fn hold_for_reduced_motion(s: &mut State) {
    match (s.envfx.reduced.load(Ordering::Relaxed), s.envfx.still_at) {
        (true, None) => s.envfx.still_at = Some(clock(s)),
        (false, Some(t)) => {
            let now = Instant::now();
            s.envfx.started = Some(now.checked_sub(Duration::from_secs_f32(t)).unwrap_or(now));
            s.envfx.still_at = None;
        }
        _ => {}
    }
}

/// Whether the motion is running: it moves, and neither a pause nor reduced motion holds it.
fn running(s: &State) -> bool {
    s.envfx.still_at.is_none() && s.envfx.resolved.as_ref().is_some_and(|r| r.motion.moves())
}

/// The environment the state draws now (`seconds` of pose motion into it).
pub fn draw_of(s: &State) -> Option<Draw> {
    let r = s.envfx.resolved.as_ref()?;
    Some(pack(r, quality(r), elapsed(s)))
}

/// The uniform for `r` at `seconds`, drawn at `quality` (see environment.wgsl for the layout).
pub fn pack(r: &Resolved, quality: Quality, seconds: f32) -> Draw {
    let mut u = [0.0f32; VEC4 * 4];
    let mut put = |i: usize, v: [f32; 4]| u[i * 4..i * 4 + 4].copy_from_slice(&v);
    let rgb = |c: [f32; 3], w: f32| [c[0], c[1], c[2], w];
    // A paused motion's time stands still too: the drops on the glass and a car's road hold where
    // they are.
    let t = r.motion.time(seconds);
    put(0, [1.0, 0.0, quality.code(), t]);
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
        let c = sim_core::environment::kelvin_rgb(lamp.kelvin);
        put(10 + 2 * i, [c[0] * lamp.nits, c[1] * lamp.nits, c[2] * lamp.nits, 1.0]);
    }
    put(13, [r.wetness, r.intensity, r.glare_scale(), r.screen_scale(pose.roll)]);
    put(FOREST_AT, forest_canopy(r));
    if let Some(d) = &r.drive {
        put(HIGHWAY_AT, [1.0, r.night(), d.rain, d.curvature_at(t)]);
        put(HIGHWAY_AT + 1, [d.heading_at(t).to_radians(), d.speed, d.speed * t, 0.0]);
    }
    if let Some(g) = r.motion.gait {
        // A paused moment keeps its streak: the snapshot shows how the trail smears at that phase,
        // and the screen, never blurred, is what there is to inspect.
        let (shift, blur) = (g.world_shift(t), g.blur(t));
        put(JOGGING_AT, [1.0, r.sun_share(seconds), -g.wobble(t).to_radians(), g.distance(t).rem_euclid(RUN_WRAP)]);
        put(JOGGING_AT + 1, [shift[0], shift[1], blur[0], blur[1]]);
    }
    city::pack(r, &mut u);
    Draw { uniform: u, stage: stage(r), pinned: r.quality.is_some() }
}

/// The color behind the device: the sky's light seen through an exposure that keeps a bright day
/// from blowing the window out (a quarter of the way from the window's dark to the sky).
pub fn stage(r: &Resolved) -> [f32; 3] {
    if let Some(c) = &r.city {
        return city::stage(r, c);
    }
    let expose = |nits: f32| 1.0 - (-nits / 4000.0).exp();
    let sky = [0, 1, 2].map(|i| expose(0.5 * (r.horizon[i] + r.zenith[i])));
    let base = super::background();
    let b = [base.r, base.g, base.b];
    [0, 1, 2].map(|i| b[i] + 0.45 * (sky[i] - b[i]))
}

/// The least the caption gets beside the record bar: narrower, it stacks above the bar instead.
const HUD_MIN_BESIDE: f32 = 160.0;
/// The record bar's height (its button and padding) and the gap between it and a stacked caption.
const BAR_HEIGHT: f32 = 40.0;
const STACK_GAP: f32 = 6.0;

/// How the HUD sits against the record bar at the stage's bottom center (#1504): its widest, and
/// whether it stacks above the bar. It stays left of the bar while that leaves it room; on a
/// narrower stage it takes the stage's width above the bar. Its lines wrap and clip within it.
/// `room` is the stage's width.
pub fn hud_layout(room: Option<f32>) -> (f32, bool) {
    let Some(r) = room else { return (f32::MAX, false) };
    let beside = r / 2.0 - crate::record::bar_max_width() / 2.0 - HUD_INSET - 8.0;
    if beside >= HUD_MIN_BESIDE { (beside, false) } else { ((r - 2.0 * HUD_INSET).max(40.0), true) }
}

/// The frame-time HUD over the stage's bottom-left corner, while an environment is on in the 3D
/// view: inert, in words and a color that read over any stage.
pub fn hud(s: &State, room: Option<f32>) -> Option<El> {
    let line = s.envfx.hud.as_ref()?;
    let r = s.envfx.resolved.as_ref()?;
    let (max_w, stacked) = hud_layout(room);
    let bottom = super::hud_bottom(s);
    let bottom = if stacked { crate::record::INSET.max(bottom) + BAR_HEIGHT + STACK_GAP } else { bottom };
    let tone = if s.envfx.hud_ok { Color::WHITE } else { rune::oklch(0.80, 0.17, 70.0) };
    Some(
        col()
            .key(HUD_KEY)
            .label(format!("Environment {}: {line}", r.name))
            .pin(Some(HUD_INSET), None, None, Some(bottom))
            .inert()
            .max_w(max_w)
            .clip_rounded(radius::SM)
            .px(8.0)
            .py(4.0)
            .gap(1.0)
            .radius(radius::SM)
            .fill(Color::BLACK.alpha(0.55))
            .child(text(r.describe()).key("env-hud-scene").font(type_::MONO_CAPTION).color(Color::WHITE).wrap())
            .child(text(line.clone()).key("env-hud-times").font(type_::MONO_CAPTION).color(tone).wrap())
            .children(
                s.envfx
                    .readout
                    .as_ref()
                    .map(|c| text(c.clone()).key("env-hud-contrast").font(type_::MONO_CAPTION).color(Color::WHITE).wrap()),
            ),
    )
}

/// `--scene environment`: the starter environment on a phone in the 3D view at 3/4, at the time
/// and pose the snapshot pins.
pub fn scene(s: &mut State) {
    scene_with(s, Settings { name: "daylight".into(), quality: Some(Quality::High), ..Settings::default() });
}

/// A glossy phone in the afternoon sun, turned so the glass mirrors it: the glint.
pub fn glare_scene(s: &mut State) {
    scene_with(
        s,
        Settings {
            name: "daylight".into(),
            time_of_day: Some(16.2),
            heading: Some(31.0),
            quality: Some(Quality::High),
            ..Settings::default()
        },
    );
}

/// The same sun on anti-reflective glass.
pub fn coated_scene(s: &mut State) {
    scene_with(
        s,
        Settings {
            name: "daylight".into(),
            time_of_day: Some(16.2),
            heading: Some(31.0),
            coating: Some(sim_core::environment::Coating::AntiReflective),
            quality: Some(Quality::High),
            ..Settings::default()
        },
    );
}

/// Rain on the glass.
pub fn rain_scene(s: &mut State) {
    scene_with(
        s,
        Settings {
            name: "daylight".into(),
            weather: Some(sim_core::environment::Weather::Rain),
            quality: Some(Quality::High),
            ..Settings::default()
        },
    );
}

/// Quality low, for the cost's comparison.
pub fn low_scene(s: &mut State) {
    scene_with(
        s,
        Settings {
            name: "daylight".into(),
            time_of_day: Some(16.2),
            heading: Some(31.0),
            quality: Some(Quality::Low),
            ..Settings::default()
        },
    );
}

/// Quality medium, for the cost's comparison.
pub fn medium_scene(s: &mut State) {
    scene_with(
        s,
        Settings {
            name: "daylight".into(),
            time_of_day: Some(16.2),
            heading: Some(31.0),
            quality: Some(Quality::Medium),
            ..Settings::default()
        },
    );
}

/// The hand's sway running, at the quality the governor holds: what the frame-time numbers are
/// measured on (`--frames`).
pub fn moving_scene(s: &mut State) {
    scene_with(s, Settings { name: "daylight".into(), time_of_day: Some(16.2), heading: Some(31.0), ..Settings::default() });
    s.envfx.started = Some(Instant::now());
}

/// Sunlight on a glossy phone at noon, tipped so the glass mirrors the sun: the worst case, the
/// screen washed out and the HUD saying so.
pub fn sunlight_noon_scene(s: &mut State) {
    scene_with(s, sunlight(12.0, |v| v.tilt = Some(35.0)));
}

/// Sunlight in the low golden-hour sun: warm light skimming the glass.
pub fn sunlight_golden_scene(s: &mut State) {
    scene_with(s, sunlight(17.4, |v| v.tilt = Some(5.0)));
}

/// The same noon under full cloud: no glint, a flat sky, contrast back.
pub fn sunlight_overcast_scene(s: &mut State) {
    scene_with(s, sunlight(12.0, |v| (v.tilt, v.cloud_cover) = (Some(35.0), Some(1.0))));
}

fn sunlight(hours: f32, f: impl FnOnce(&mut Settings)) -> Settings {
    let mut v = Settings { name: "sunlight".into(), time_of_day: Some(hours), quality: Some(Quality::High), ..Settings::default() };
    f(&mut v);
    v
}

// Forest (#1381).

/// The canopy's slot of the uniform (environment.wgsl's `fr.env[14]`): zeros without one.
fn forest_canopy(r: &Resolved) -> [f32; 4] {
    r.canopy.map_or([0.0; 4], |c| [c.cover, 1.0 / c.fleck_m(), c.wind, c.walk])
}

/// Under a canopy the screen reads two ways at once: in the leaves' shade and in a sunfleck.
fn forest_text(r: &Resolved, seconds: f32) -> Option<String> {
    let (shade, fleck) = r.dapple_contrast(r.motion.pose(seconds))?;
    if r.sun_lux <= 0.0 {
        return Some(format!("contrast {shade:.1}:1 · no sun through the leaves"));
    }
    Some(format!("contrast {shade:.1}:1 in shade · {fleck:.1}:1 in a sunfleck"))
}

/// `--scene forest`: a hike at midday under the leaves, a sunfleck across the screen's lower half
/// (the pattern's time 0) and its top in shade.
pub fn forest_scene(s: &mut State) {
    scene_with(s, forest(|_| {}));
}

/// The same at quality low (one layer of leaves, hard edges), for the cost's comparison.
pub fn forest_low_scene(s: &mut State) {
    scene_with(s, forest(|v| v.quality = Some(Quality::Low)));
}

/// The same under full cloud: no sun through the gaps, so no flecks, and dimmer leaves.
pub fn forest_overcast_scene(s: &mut State) {
    scene_with(s, forest(|v| v.cloud_cover = Some(1.0)));
}

/// The walk running at the quality the governor holds: the flecks sweep down the screen
/// (`--frames`).
pub fn forest_walking_scene(s: &mut State) {
    scene_with(s, forest(|v| v.quality = None));
    s.envfx.started = Some(Instant::now());
}

fn forest(f: impl FnOnce(&mut Settings)) -> Settings {
    let mut v = Settings { name: "forest".into(), quality: Some(Quality::High), ..Settings::default() };
    f(&mut v);
    v
}

/// The highway (#1382) at `hours` under `weather`, from a CarPlay head unit in its cabin, straight
/// on so the windshield is in view.
fn highway(hours: f32, weather: Weather) -> Settings {
    Settings {
        name: "highway".into(),
        time_of_day: Some(hours),
        weather: Some(weather),
        quality: Some(Quality::High),
        ..Settings::default()
    }
}

/// Jogging on the trail with a phone in the hand, paused mid-run in the sun (the trail's streak
/// at that phase behind a sharp screen).
pub fn jogging_scene(s: &mut State) {
    scene_with(s, jogging(Hold::Hand, 5.0, Quality::High));
}

/// The same run a few seconds earlier, under the trees: the glass in shade.
pub fn jogging_shade_scene(s: &mut State) {
    scene_with(s, jogging(Hold::Hand, 1.5, Quality::High));
}

/// The same run at quality low, for the cost's comparison: one sharp sample of the trail.
pub fn jogging_low_scene(s: &mut State) {
    scene_with(s, jogging(Hold::Hand, 5.0, Quality::Low));
}

/// An Apple Watch raised for a glance, in the sun.
pub fn jogging_watch_scene(s: &mut State) {
    scene_on(s, crate::apple_watch_scene, jogging(Hold::Wrist, 9.0, Quality::High));
}

/// The watch between glances: the arm swinging, the wrist turned away and the trail smeared.
pub fn jogging_watch_swing_scene(s: &mut State) {
    scene_on(s, crate::apple_watch_scene, jogging(Hold::Wrist, 6.0, Quality::High));
}

/// The run going, at the quality the governor holds: what the frame-time numbers are measured on
/// (`--frames`).
pub fn jogging_moving_scene(s: &mut State) {
    scene_with(s, Settings { name: "jogging".into(), hold: Some(Hold::Hand), ..Settings::default() });
    s.envfx.started = Some(Instant::now());
}

/// `jogging` paused `at` seconds into the run.
fn jogging(hold: Hold, at: f32, quality: Quality) -> Settings {
    Settings {
        name: "jogging".into(),
        hold: Some(hold),
        paused: Some(true),
        motion_time: Some(at),
        quality: Some(quality),
        ..Settings::default()
    }
}

/// The seconds of motion a highway scene is pinned at: an oncoming car near, the wipers mid-sweep,
/// the road starting a bend.
const DRIVE_AT: f32 = 5.6;

fn drive_scene(s: &mut State, settings: Settings) {
    crate::carplay_scene(s);
    s.view3d = super::Toggle { on: true, supported: true, ..super::Toggle::default() };
    s.view3d.view = super::View::new(super::Preset::Front);
    pin_drive(s, &settings);
}

fn pin_drive(s: &mut State, settings: &Settings) {
    s.envfx.fix(settings);
    s.envfx.set_hud("still · snapshot");
    s.envfx.readout = s.envfx.resolved.as_ref().and_then(|r| contrast_text(r, DRIVE_AT));
    s.envfx.started = None;
    s.envfx.pinned_at = Some(DRIVE_AT);
}

/// `--scene highway-day`: the afternoon sun over the driver's shoulder, the road curving.
pub fn highway_day_scene(s: &mut State) {
    drive_scene(s, highway(16.5, Weather::Clear));
}

/// `--scene highway-night`: the head unit at night brightness, the cabin's ambient light, oncoming
/// headlights over the median.
pub fn highway_night_scene(s: &mut State) {
    drive_scene(s, highway(22.0, Weather::Clear));
}

/// `--scene highway-rain`: a gray afternoon, the wipers and the water between their passes.
pub fn highway_rain_scene(s: &mut State) {
    drive_scene(s, highway(16.5, Weather::Rain));
}

/// `--scene highway-mount`: a phone in a dash mount on the same drive, the glass mirroring the
/// cabin and the sun through its windows.
pub fn highway_mount_scene(s: &mut State) {
    crate::demo(s);
    s.view3d = super::Toggle { on: true, supported: true, ..super::Toggle::default() };
    s.view3d.view = super::View::new(super::Preset::ThreeQuarter);
    pin_drive(s, &highway(16.5, Weather::Clear));
}

/// `--scene environment-bench` (#1384, `scripts/bench/environment.sh`): the environment
/// `SIMEE_ENVIRONMENT` holds (the API's saved settings as JSON, `{"name": "daylight",
/// "quality": "low"}`, or `off`; unset, daylight at the governor's quality) on
/// `SIMEE_BENCH_DEVICES` phones (1 to 9; default 1), each lit by it, in the 3D view at 3/4, the
/// focused phone's pose motion running. A setting it can't take ends the run with exit status 2,
/// so a bench never measures something it didn't ask for.
pub fn bench_scene(s: &mut State) {
    let settings = std::env::var("SIMEE_ENVIRONMENT")
        .ok()
        .map_or(Ok(Settings { name: "daylight".into(), ..Settings::default() }), |v| bench_settings(&v));
    let devices = std::env::var("SIMEE_BENCH_DEVICES").ok().map_or(Ok(1), |v| bench_devices(&v));
    let (settings, devices) = match (settings, devices) {
        (Ok(v), Ok(n)) => (v, n),
        (Err(e), _) | (_, Err(e)) => {
            eprintln!("simee-desktop: environment-bench: {e}");
            std::process::exit(2);
        }
    };
    crate::demo(s);
    s.view3d = super::Toggle { on: true, supported: true, ..super::Toggle::default() };
    s.view3d.view = super::View::new(super::Preset::ThreeQuarter);
    crate::split_view::bench_panes(s, devices);
    s.envfx.fix(&settings);
    // Each split pane is lit by its own device's environment (#1460): the same one on every phone.
    let others: Vec<String> = s.devices.iter().filter(|d| d.udid.starts_with("bench-")).map(|d| d.udid.clone()).collect();
    for udid in others {
        super::pane_env::fix(s, &udid, &settings);
    }
    s.envfx.readout = s.envfx.resolved.as_ref().and_then(|r| contrast_text(r, 0.0));
    s.envfx.started = s.envfx.resolved.is_some().then(Instant::now);
}

/// `SIMEE_ENVIRONMENT`'s settings: `off`, or the saved settings' JSON, checked as the API checks
/// them. A key the settings don't have is an error (a misspelt `quality` would otherwise measure
/// the governor's choice under a pinned label).
fn bench_settings(text: &str) -> Result<Settings, String> {
    let text = text.trim();
    if text.is_empty() || text == sim_core::environment::OFF {
        return Ok(Settings { name: sim_core::environment::OFF.into(), ..Settings::default() });
    }
    let given: serde_json::Value = serde_json::from_str(text).map_err(|e| format!("SIMEE_ENVIRONMENT is not JSON: {e}"))?;
    let settings: Settings = serde_json::from_value(given.clone()).map_err(|e| format!("SIMEE_ENVIRONMENT: {e}"))?;
    let known = serde_json::to_value(&settings).map_err(|e| e.to_string())?;
    if let (Some(given), Some(known)) = (given.as_object(), known.as_object())
        && let Some(key) = given.keys().find(|k| !known.contains_key(*k) && !given[*k].is_null())
    {
        return Err(format!("SIMEE_ENVIRONMENT: unknown key `{key}`"));
    }
    settings.check()?;
    Ok(settings)
}

/// `SIMEE_BENCH_DEVICES`: how many phones the bench draws, 1 to 9.
fn bench_devices(text: &str) -> Result<usize, String> {
    match text.trim().parse::<usize>() {
        Ok(n @ 1..=9) => Ok(n),
        _ => Err(format!("SIMEE_BENCH_DEVICES is 1 to 9, not `{text}`")),
    }
}

fn scene_with(s: &mut State, settings: Settings) {
    scene_on(s, crate::demo, settings);
}

fn scene_on(s: &mut State, select: fn(&mut State), settings: Settings) {
    select(s);
    s.view3d = super::Toggle { on: true, supported: true, ..super::Toggle::default() };
    s.view3d.view = super::View::new(super::Preset::ThreeQuarter);
    s.envfx.fix(&settings);
    s.envfx.set_hud("still · snapshot");
    s.envfx.readout = s.envfx.resolved.as_ref().and_then(|r| contrast_text(r, 0.0));
    s.envfx.started = None;
}

#[cfg(test)]
mod tests {
    #[test]
    fn open_log_writes_to_the_named_file() {
        assert!(!open_log(None));
        assert!(!open_log(Some("".into())));
        let path = std::env::temp_dir().join(format!("simee-frame-log-{}.jsonl", std::process::id()));
        let _ = std::fs::remove_file(&path);
        assert!(open_log(Some(path.clone().into_os_string())));
        log(true, |n| format!("{{\"frame\":{n}}}"));
        *LOG.lock().unwrap_or_else(|e| e.into_inner()) = None;
        let text = std::fs::read_to_string(&path).expect("the log file exists");
        let _ = std::fs::remove_file(&path);
        assert!(text.contains("\"frame\":0"), "{text}");
    }

    use super::*;
    use sim_core::environment::{Coating, Weather};

    fn resolved(s: Settings) -> Resolved {
        s.resolve().expect("ok").expect("on")
    }

    /// Each environment's own block of the frame uniform, in vec4s; the glass's slots are below
    /// [`FOREST_AT`]. A new environment that packs its own slots adds its row here.
    const BLOCKS: &[(&str, std::ops::Range<usize>)] = &[
        ("forest", FOREST_AT..FOREST_AT + 1),
        ("night_city", city::BASE..city::BASE + city::VEC4),
        ("jogging", JOGGING_AT..JOGGING_AT + JOGGING_VEC4),
        ("highway", HIGHWAY_AT..HIGHWAY_AT + HIGHWAY_VEC4),
    ];

    /// Two environments sharing a slot switch each other's effect on in the shader, and nothing
    /// else notices (#1380 and #1381 both took slot 14): the blocks are disjoint, follow each other
    /// from the glass's slots to [`VEC4`], each environment writes only its own and the shader
    /// reads each where it is packed.
    #[test]
    fn every_environments_uniform_slots_are_its_own() {
        let mut end = FOREST_AT;
        for (name, block) in BLOCKS {
            assert_eq!(block.start, end, "{name}'s block starts where the one before ends");
            end = block.end;
        }
        assert_eq!(end, VEC4, "the blocks fill the uniform");
        for p in sim_core::environment::PRESETS {
            let own = BLOCKS.iter().find(|(n, _)| *n == p.name).map(|(_, b)| b.clone());
            // Before dawn, by day and at night: the city's lights are on only at night, the highway's
            // block and the forest's canopy at any hour.
            for hours in [3.0, 16.5, 22.0] {
                let r = resolved(Settings { name: p.name.into(), time_of_day: Some(hours), ..Settings::default() });
                let d = pack(&r, Quality::High, 3.0);
                assert_eq!(d.backdrop(), p.name == "jogging", "{}: only a runner draws the trail", p.name);
                if let (Some(b), 22.0) = (&own, hours) {
                    assert!(d.uniform[b.start * 4..b.end * 4].iter().any(|v| *v != 0.0), "{} packs its block {b:?}", p.name);
                }
                for slot in FOREST_AT..VEC4 {
                    let v = &d.uniform[slot * 4..slot * 4 + 4];
                    if own.as_ref().is_none_or(|b| !b.contains(&slot)) {
                        assert_eq!(v, [0.0; 4], "{} at {hours} writes slot {slot}, which isn't its own", p.name);
                    }
                }
            }
        }
        let wgsl = crate::scene::gpu::SCENE_WGSL;
        assert!(wgsl.contains(&format!("fr.env[{FOREST_AT}].x > 0.0")), "environment.wgsl reads the canopy at FOREST_AT");
        assert!(wgsl.contains(&format!("const CITY_AT: u32 = {}u;", city::BASE)), "environment_city.wgsl reads the city at its BASE");
        assert!(wgsl.contains(&format!("fr.env[{HIGHWAY_AT}].x > 0.5")), "environment.wgsl reads the highway at HIGHWAY_AT");
        assert!(wgsl.contains(&format!("env: array<vec4f, {VEC4}>,")), "scene.wgsl's env array is VEC4 long");
        assert!(wgsl.contains(&format!("const JOG_AT: u32 = {JOGGING_AT}u;")), "environment.wgsl reads the run at JOGGING_AT");
    }

    /// #1384: the bench takes the saved settings' JSON or `off`, and refuses what it can't measure
    /// as asked rather than measuring something else.
    #[test]
    fn the_bench_scene_takes_settings_and_refuses_a_misspelt_key() {
        let low = bench_settings(r#"{"name": "daylight", "quality": "low"}"#).expect("ok");
        assert_eq!((low.name.as_str(), low.quality), ("daylight", Some(Quality::Low)));
        assert!(bench_settings("off").expect("off").is_off());
        assert!(bench_settings("").expect("off").is_off());
        let rain = bench_settings(r#"{"name": "daylight", "weather": "rain", "quality": null}"#).expect("ok");
        assert_eq!((rain.weather, rain.quality), (Some(Weather::Rain), None));
        let typo = bench_settings(r#"{"name": "daylight", "render_quality": "low"}"#).expect_err("unknown key");
        assert!(typo.contains("render_quality"), "{typo}");
        assert!(bench_settings(r#"{"name": "moonlight"}"#).expect_err("unknown").contains("daylight"));
        assert!(bench_settings(r#"{"name": "daylight", "time_of_day": 30}"#).is_err());
        assert!(bench_settings("{nope").expect_err("not json").contains("not JSON"));
        assert_eq!(bench_devices("4"), Ok(4));
        assert!(bench_devices("0").is_err() && bench_devices("10").is_err() && bench_devices("x").is_err());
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
            set_log(Box::new(sink.clone()));
            reset_meter();
            // 16 ms frames of 3 ms CPU on a stepped clock (#1512), each with 30 ms of GPU time.
            let mut clock = Clock::new();
            let _ = frame_begin_at(clock.0);
            for _ in 0..200 {
                let began = frame_begin_at(clock.advance(13));
                gpu_sample(30.0, epoch());
                frame_end_at(began, clock.advance(3), AUTO);
            }
            *LOG.lock().unwrap_or_else(|e| e.into_inner()) = None;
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
                let _ = frame_begin_at(clock.0);
                for _ in 0..200 {
                    let began = frame_begin_at(clock.advance(13));
                    gpu_sample(30.0, super::epoch());
                    frame_end_at(began, clock.advance(3), metering);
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
        let d = pack(&r, Quality::High, 0.0);
        assert_eq!(d.uniform.len(), VEC4 * 4);
        assert_eq!(d.uniform[..4], [1.0, 0.0, 2.0, 0.0], "on, quality high, time 0");
        let sun = &d.uniform[4..8];
        assert!((sun[..3].iter().map(|v| v * v).sum::<f32>() - 1.0).abs() < 1e-4 && sun[3] > 90_000.0, "{sun:?}");
        assert_eq!((d.uniform[15], d.uniform[19], d.uniform[23]), (0.04, 0.02, r.screen_nits), "F0, roughness, the screen");
        // The pose is a rotation: its columns are unit vectors, and the hand holds the phone leaned back.
        let moving = pack(&r, Quality::Low, 0.0);
        let col0 = &moving.uniform[24..27];
        assert!((col0.iter().map(|v| v * v).sum::<f32>() - 1.0).abs() < 1e-4);
        assert!(moving.uniform[29] > 0.2, "leaned back: the normal's up part, {}", moving.uniform[29]);
        assert_eq!(moving.uniform[2], 0.0, "quality low");
        // The pose is a rotation that changes with time.
        let later = pack(&r, Quality::Low, 1.7);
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
        let d = pack(&r, Quality::Medium, 0.0);
        assert_eq!((d.uniform[11], d.uniform[15]), (1.0, 0.01), "rain, F0");
        assert_eq!(d.uniform[52], 1.0, "wet");
        assert!(d.uniform[8..11] != [0.0; 3], "the sun's color");
    }

    #[test]
    fn the_stage_follows_the_sky_and_stays_a_color() {
        let day = stage(&resolved(Settings { name: "daylight".into(), time_of_day: Some(12.0), ..Settings::default() }));
        let night = stage(&resolved(Settings { name: "daylight".into(), time_of_day: Some(0.5), ..Settings::default() }));
        assert!(day.iter().sum::<f32>() > night.iter().sum::<f32>());
        assert!(day.iter().chain(&night).all(|c| (0.0..=1.0).contains(c)), "{day:?} {night:?}");
    }

    /// A frame drawn at the governor's quality (the quality named isn't what it governs on).
    const AUTO: Metering = Metering { govern: true, drawn: Some((Quality::High, false)) };

    /// The meter, the governor and the `Live` poll are process-wide: tests that touch them take turns.
    static SERIAL: Mutex<()> = Mutex::new(());

    fn serial() -> std::sync::MutexGuard<'static, ()> {
        SERIAL.lock().unwrap_or_else(|e| e.into_inner())
    }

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

    /// #1440: the hand's sway moves the light, not the UI: a poll while it runs asks to be woken
    /// again, and reports a change only when the HUD's words do.
    #[test]
    fn a_swaying_environment_does_not_ask_for_a_rebuild_every_poll() {
        let _turn = serial();
        reset_meter();
        let mut s = crate::init();
        s.view3d = super::super::Toggle { on: true, supported: true, ..super::super::Toggle::default() };
        s.envfx.fix(&Settings { name: "daylight".into(), ..Settings::default() });
        assert!(s.envfx.resolved().is_some_and(|r| r.motion.moves()), "the sway runs");
        let mut tx = Tx::default();
        assert!(poll(&mut s, 10.0, &mut tx), "the first sample puts words in the HUD");
        let mut rebuilds = 0;
        for i in 1..=120 {
            rebuilds += usize::from(poll(&mut s, 10.0 + f64::from(i) / 60.0, &mut tx));
        }
        assert!(rebuilds <= 2, "two seconds of sway, {rebuilds} rebuilds");
    }

    /// #1440: what runs every frame of a swaying scene allocates nothing once warm: the poll
    /// between the HUD's 1 Hz samples, and metering the frame (begin, a GPU sample, end, the
    /// governor) with no frame log open. Counted on this thread (`allocation-counter`). Rune hands
    /// `poll` a new `Tx` each frame, whose wake list allocates when the first wake is asked for:
    /// that is Rune's, so a frame may cost what the same two wakes cost a bare `Tx`, and no more.
    #[test]
    fn a_swaying_frame_allocates_nothing_between_hud_samples() {
        let _turn = serial();
        let mut s = crate::init();
        s.view3d = super::super::Toggle { on: true, supported: true, ..super::super::Toggle::default() };
        s.envfx.fix(&Settings { name: "daylight".into(), ..Settings::default() });
        const FRAMES: u32 = 50;
        let wakes = allocation_counter::measure(|| {
            for _ in 0..FRAMES {
                let mut tx = Tx::default();
                tx.wake_after(Duration::ZERO);
                tx.wake_after(Duration::from_secs_f64(HUD_EVERY));
            }
        });
        // Window tests in other modules reset the shared meter from their polls, and the next frame
        // then fills a new one's rings: a run that saw the epoch move starts over.
        for _ in 0..50 {
            reset_meter();
            let mut clock = Clock::new();
            let _ = frame_begin_at(clock.0);
            // Warm: every ring fills (frame, CPU and GPU times), the HUD takes its sample at t = 10.
            for _ in 0..sim_core::environment::WINDOW {
                let began = frame_begin_at(clock.advance(13));
                gpu_sample(4.0, super::epoch());
                frame_end_at(began, clock.advance(3), AUTO);
            }
            let _ = poll(&mut s, 10.0, &mut Tx::default());
            let epoch = super::epoch();
            let counted = allocation_counter::measure(|| {
                for i in 1..=FRAMES {
                    let mut tx = Tx::default();
                    assert!(!poll(&mut s, 10.0 + f64::from(i) / 60.0, &mut tx), "no rebuild between samples");
                    let began = frame_begin_at(clock.advance(13));
                    gpu_sample(4.0, super::epoch());
                    frame_end_at(began, clock.advance(3), AUTO);
                }
            });
            if super::epoch() != epoch {
                continue;
            }
            assert!(running(&s), "the sway runs");
            assert_eq!(counted.count_total, wakes.count_total, "Rune's wake lists only: {counted:?} vs {wakes:?}");
            assert_eq!(counted.bytes_total, wakes.bytes_total, "{counted:?} vs {wakes:?}");
            return;
        }
        panic!("the meter was reset under every run");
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
    struct Clock(Instant);

    impl Clock {
        fn new() -> Self {
            Clock(Instant::now())
        }

        fn advance(&mut self, ms: u64) -> Instant {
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
            let began = frame_begin_at(clock.0);
            frame_end_at(began, clock.advance(5), AUTO);
            let opening = meter(|m| m.frames.report());
            let cpu = meter(|m| m.cpu.report().map(|r| r.max_ms.round()));
            let _ = frame_begin_at(clock.advance(11));
            let first = meter(|m| m.frames.report().map(|r| r.max_ms.round()));
            let _ = frame_begin_at(clock.advance(20));
            let second = meter(|m| m.frames.report().map(|r| r.max_ms.round()));
            let before = meter(|m| m.frames.report().map(|r| r.avg_ms));
            let _ = frame_begin_at(clock.advance(5000));
            let after = meter(|m| m.frames.report().map(|r| r.avg_ms));
            let _ = frame_begin_at(clock.advance(30));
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

    #[test]
    fn sunlight_reaches_the_uniform_and_the_readout_follows_the_glare() {
        let on = |f: &dyn Fn(&mut Settings)| resolved(sunlight(12.0, f));
        let glint = on(&|v| v.tilt = Some(35.0));
        let d = pack(&glint, Quality::High, 0.0);
        assert_eq!(d.uniform[52..56], [0.0, 1.0, 1.0, 1.0], "wet, intensity, no lenses");
        // A held device is steady: the pose at any time is the same, so the view needn't redraw.
        assert!(!glint.motion.moves());
        assert_eq!(pack(&glint, Quality::High, 9.0).uniform[24..36], d.uniform[24..36]);
        // Polarized lenses: less reflected light, and Malus's share of the screen's own.
        let lens = on(&|v| (v.polarized, v.roll) = (Some(true), Some(45.0)));
        let l = pack(&lens, Quality::High, 0.0);
        assert!(
            (l.uniform[54] - sim_core::environment::POLARIZED_GLARE).abs() < 1e-6 && (l.uniform[55] - 0.5).abs() < 1e-3,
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
    fn the_contrast_line_comes_back_when_the_3d_view_is_toggled_or_sunlight_is_set_with_it_off() {
        let has = |s: &State| s.envfx.hud.is_some() && s.envfx.readout.is_some();
        let mut s = crate::init();
        sunlight_noon_scene(&mut s);
        s.envfx.hud = None;
        assert!(sample(&mut s, 10.0) && has(&s), "shown at once");
        s.view3d.on = false;
        assert!(sample(&mut s, 11.0), "hiding the view clears the HUD");
        assert!(s.envfx.hud.is_none() && s.envfx.readout.is_some(), "the held readout is kept");
        s.view3d.on = true;
        assert!(sample(&mut s, 12.0) && has(&s), "toggled back on: the contrast line returns");
        assert!(hud(&s, None).is_some());
        // Settings set while the view is off: the readout waits for the view.
        s.view3d.on = false;
        let _ = sample(&mut s, 13.0);
        s.envfx.fix(&sunlight(12.0, |v| v.tilt = Some(35.0)));
        s.envfx.readout = s.envfx.resolved.as_ref().and_then(|r| contrast_text(r, 0.0));
        s.view3d.on = true;
        let _ = sample(&mut s, 14.0);
        assert!(has(&s));
    }

    #[test]
    fn a_runner_draws_the_trail_moved_against_the_device_and_shades_the_glass() {
        let r = resolved(jogging(Hold::Hand, 5.0, Quality::High));
        let d = pack(&r, Quality::High, 0.0);
        assert!(d.backdrop(), "a runner draws the trail behind the device");
        let g = r.motion.gait.expect("a gait");
        let u = &d.uniform[JOGGING_AT * 4..JOGGING_AT * 4 + 8];
        assert_eq!(u[0], 1.0);
        assert_eq!(u[1], r.sun_share(0.0), "the sun the glass gets: the device's");
        assert!((u[3] - g.distance(5.0)).abs() < 1e-3, "the paused moment's distance, {}", u[3]);
        assert_eq!([u[4], u[5]], g.world_shift(5.0), "the world against the device");
        assert_eq!([u[6], u[7]], g.blur(5.0), "and its streak at that phase");
        // Paused, every frame is the same picture; running, the world moves.
        assert_eq!(pack(&r, Quality::High, 3.0), d);
        let running = resolved(Settings { name: "jogging".into(), ..Settings::default() });
        assert_ne!(
            pack(&running, Quality::High, 0.1).uniform[JOGGING_AT * 4..JOGGING_AT * 4 + 8],
            pack(&running, Quality::High, 0.2).uniform[JOGGING_AT * 4..JOGGING_AT * 4 + 8]
        );
        // The distance wraps, so the trail's texture keeps its precision over a long run.
        assert!(pack(&running, Quality::High, 2.0 * 3600.0).uniform[JOGGING_AT * 4 + 3] < RUN_WRAP);
        // Nothing else draws a backdrop.
        let day = resolved(Settings { name: "daylight".into(), ..Settings::default() });
        assert!(!pack(&day, Quality::High, 1.0).backdrop());
        assert_eq!(pack(&day, Quality::High, 1.0).uniform[JOGGING_AT * 4..JOGGING_AT * 4 + 8], [0.0; 8]);
    }

    #[test]
    fn the_jogging_scenes_hold_the_moments_they_name() {
        let line = |settings: Settings| contrast_text(&resolved(settings), 0.0).expect("a runner's line");
        assert!(line(jogging(Hold::Hand, 5.0, Quality::High)).starts_with("sun · contrast"));
        assert!(line(jogging(Hold::Hand, 1.5, Quality::High)).starts_with("shade · contrast"));
        assert!(line(jogging(Hold::Wrist, 9.0, Quality::High)).starts_with("sun · glancing"));
        assert!(line(jogging(Hold::Wrist, 6.0, Quality::High)).starts_with("sun · arm swinging"));
        // A swinging arm streaks the trail more than a raised watch does.
        let streak = |at: f32| {
            let d = pack(&resolved(jogging(Hold::Wrist, at, Quality::High)), Quality::High, 0.0);
            d.uniform[JOGGING_AT * 4 + 6].hypot(d.uniform[JOGGING_AT * 4 + 7])
        };
        assert!(streak(6.0) > streak(9.0), "{} vs {}", streak(6.0), streak(9.0));
    }

    /// #1466: the run moves the trail, not the UI: two seconds of it rebuild the tree only as often
    /// as the HUD's words change (once a second), however many frames it draws.
    #[test]
    fn a_run_does_not_ask_for_a_rebuild_every_poll() {
        let _turn = serial();
        reset_meter();
        let mut s = crate::init();
        s.view3d = super::super::Toggle { on: true, supported: true, ..super::super::Toggle::default() };
        s.envfx.fix(&Settings { name: "jogging".into(), ..Settings::default() });
        s.envfx.started = Some(Instant::now());
        assert!(s.envfx.resolved().is_some_and(|r| r.motion.moves()), "the run moves");
        let mut tx = Tx::default();
        let _ = poll(&mut s, 10.0, &mut tx);
        let mut rebuilds = 0;
        for i in 1..=120 {
            rebuilds += usize::from(poll(&mut s, 10.0 + f64::from(i) / 60.0, &mut tx));
        }
        assert!(rebuilds <= 2, "two seconds of running, {rebuilds} rebuilds");
    }

    /// Reduced motion holds the run, the forest's walk and the hand's sway still, asks for no
    /// frames, and lets the motion carry on from where it stood when it is turned off.
    #[test]
    fn reduced_motion_holds_every_motion_still() {
        let _turn = serial();
        for name in ["jogging", "forest", "daylight"] {
            let mut s = crate::init();
            s.view3d = super::super::Toggle { on: true, supported: true, ..super::super::Toggle::default() };
            s.envfx.fix(&Settings { name: name.into(), quality: Some(Quality::High), ..Settings::default() });
            s.envfx.started = Instant::now().checked_sub(Duration::from_secs(2));
            let mut tx = Tx::default();
            note_reduced_motion(&s, true);
            let _ = poll(&mut s, 10.0, &mut tx);
            assert!(!running(&s), "{name}: held");
            let first = draw_of(&s).expect("drawn");
            std::thread::sleep(Duration::from_millis(40));
            let _ = poll(&mut s, 10.05, &mut tx);
            assert_eq!(draw_of(&s).expect("drawn"), first, "{name}: the same picture while held");
            let held = elapsed(&s);
            assert!((held - 2.0).abs() < 0.5, "{name}: held where it was, {held}");
            note_reduced_motion(&s, false);
            let _ = poll(&mut s, 10.1, &mut tx);
            assert!(running(&s), "{name}: runs again");
            assert!((elapsed(&s) - held).abs() < 0.1, "{name}: from where it stood");
        }
    }

    /// The view passes the window's reduced-motion setting on.
    #[test]
    fn the_view_reads_reduced_motion() {
        let mut s = crate::init();
        jogging_moving_scene(&mut s);
        let mut rt = rune::Runtime::new(s, crate::view::view, (1340.0, 870.0), rune::Env::new(true, 2.0));
        rt.frame(1.0 / 60.0);
        assert!(!rt.state.envfx.reduced.load(Ordering::Relaxed));
        rt.set_system_reduced_motion(true);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.envfx.reduced.load(Ordering::Relaxed));
    }

    #[test]
    fn a_paused_run_carries_on_from_its_moment() {
        let paused = resolved(jogging(Hold::Hand, 4.0, Quality::High));
        let running =
            resolved(Settings { name: "jogging".into(), hold: Some(Hold::Hand), quality: Some(Quality::High), ..Settings::default() });
        let began = resumed_from(Some(&paused), &running);
        assert!((began.elapsed().as_secs_f32() - 4.0).abs() < 0.5, "{:?}", began.elapsed());
        assert!(resumed_from(None, &running).elapsed() < Duration::from_millis(500), "a fresh run starts now");
        let day = resolved(Settings { name: "daylight".into(), ..Settings::default() });
        assert!(resumed_from(Some(&paused), &day).elapsed() < Duration::from_millis(500), "another place starts over");
    }

    /// One frame of a metered run: its CPU time elapses, the samples whose readback arrives now
    /// (each with the generation it was recorded under) are delivered, and the frame ends.
    /// The frames are 16 ms apart with 3 ms of CPU time, on the test's clock.
    fn metered_frame(clock: &mut Clock, arrivals: &[(f32, u32)]) {
        let began = frame_begin_at(clock.advance(13));
        for &(ms, epoch) in arrivals {
            gpu_sample(ms, epoch);
        }
        frame_end_at(began, clock.advance(3), AUTO);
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
        let _ = frame_begin_at(clock.0);
        let began = frame_begin_at(clock.advance(16));
        gpu_sample(5.0, e);
        gpu_sample(7.0, e);
        gpu_sample(9.0, e.wrapping_add(1));
        frame_end_at(began, clock.advance(3), AUTO);
        assert_eq!(meter(|m| m.gpu_latest), Some(12.0), "two panes, 5 + 7 ms, and the stale one dropped");
        let began = frame_begin_at(clock.advance(13));
        frame_end_at(began, clock.advance(3), AUTO);
        assert_eq!(meter(|m| m.gpu_latest), Some(12.0), "a frame with no fresh sample keeps the last sum");
    }

    #[test]
    fn the_forest_canopy_reaches_the_uniform_and_the_hud_reads_shade_and_fleck() {
        let r = resolved(forest(|_| {}));
        let d = pack(&r, Quality::High, 0.0);
        let c = sim_core::environment::FOREST_CANOPY;
        assert_eq!(d.uniform[56..60], [c.cover, 1.0 / c.fleck_m(), c.wind, c.walk], "the canopy's slot");
        assert!(d.uniform[57] > 5.0 && d.uniform[57] < 12.0, "flecks about a phone across: {}", d.uniform[57]);
        // Other environments leave the slot zero, which the shader reads as no canopy.
        let open = resolved(Settings { name: "daylight".into(), ..Settings::default() });
        assert_eq!(pack(&open, Quality::High, 0.0).uniform[56..60], [0.0; 4]);
        // The walk moves the pose, so the view keeps drawing.
        assert!(r.motion.moves());
        assert_ne!(pack(&r, Quality::High, 0.4).uniform[24..36], d.uniform[24..36]);
        let line = contrast_text(&r, 0.0).expect("a forest has a readout");
        assert!(line.contains("in shade") && line.contains("in a sunfleck"), "{line}");
        // The stage under the leaves is green, not the open sky's blue.
        let st = stage(&r);
        assert!(st[1] > st[0] && st[1] > st[2], "{st:?}");
    }

    #[test]
    fn the_forest_scenes_pin_the_quality_and_the_walk_runs() {
        let mut s = crate::init();
        forest_scene(&mut s);
        let r = s.envfx.resolved().expect("on");
        assert_eq!((r.name, r.quality), ("forest", Some(Quality::High)));
        assert!(s.envfx.readout.as_deref().is_some_and(|l| l.contains("sunfleck")));
        forest_low_scene(&mut s);
        assert_eq!(s.envfx.resolved().and_then(|r| r.quality), Some(Quality::Low));
        forest_overcast_scene(&mut s);
        assert_eq!(s.envfx.resolved().map(|r| r.sun_lux), Some(0.0));
        assert!(s.envfx.readout.as_deref().is_some_and(|l| l.ends_with("no sun through the leaves")), "{:?}", s.envfx.readout);
        forest_walking_scene(&mut s);
        assert!(s.envfx.started.is_some() && s.envfx.resolved().is_some_and(|r| r.quality.is_none()));
    }

    /// #1382: the drive's slots carry the night, the windshield's rain, the curve and how far the car
    /// has gone, and the sun turns with the road; every other environment leaves them zero.
    #[test]
    fn the_highway_reaches_the_uniform_and_turns_the_sun_with_the_road() {
        let day = resolved(highway(16.5, Weather::Clear));
        let d = pack(&day, Quality::High, 3.0);
        assert_eq!((d.uniform[96], d.uniform[97], d.uniform[98]), (1.0, 0.0, 0.0), "on, day, a dry windshield");
        let drive = day.drive.expect("drive");
        assert_eq!(d.uniform[99], drive.curvature_at(3.0));
        assert_eq!((d.uniform[101], d.uniform[102]), (30.0, 90.0), "30 m/s for 3 s");
        assert_ne!(pack(&day, Quality::High, 9.0).uniform[4..7], d.uniform[4..7], "the sun moves as the road turns");
        let wet_night = resolved(Settings { time_of_day: Some(22.0), weather: Some(Weather::Rain), ..highway(0.0, Weather::Clear) });
        let n = pack(&wet_night, Quality::Low, 0.0);
        assert_eq!((n.uniform[97], n.uniform[98]), (1.0, 1.0), "night, rain on the windshield");
        assert_eq!(n.uniform[11], 0.0, "and none on the device's glass");
        assert!(n.uniform[40] > 1.0 && n.uniform[43] == 1.0, "the cabin's ambient strip is on: {:?}", &n.uniform[36..44]);
        assert_eq!(d.uniform[40], 0.0, "and out by day");
        let elsewhere = pack(&resolved(Settings { name: "daylight".into(), ..Settings::default() }), Quality::High, 3.0);
        assert!(elsewhere.uniform[96..104].iter().all(|v| *v == 0.0));
    }

    /// The `--snap` scenes: a head unit by day, at night and in the rain, a phone in a mount, each
    /// drawn at the pinned moment with the contrast line.
    #[test]
    fn the_highway_scenes_pin_a_moment_of_the_drive() {
        for (scene, night, rain) in [
            (highway_day_scene as fn(&mut State), false, false),
            (highway_night_scene, true, false),
            (highway_rain_scene, false, true),
            (highway_mount_scene, false, false),
        ] {
            let mut s = crate::init();
            scene(&mut s);
            let r = s.envfx.resolved().expect("on").clone();
            assert_eq!(r.name, "highway");
            assert_eq!(r.night() > 0.5, night);
            assert_eq!(r.drive.expect("drive").rain > 0.0, rain);
            assert!(s.envfx.readout.is_some(), "the contrast line");
            let a = draw_of(&s).expect("drawn");
            std::thread::sleep(Duration::from_millis(5));
            assert_eq!(draw_of(&s), Some(a.clone()), "a pinned moment, not the clock's");
            assert_eq!(a.uniform[102], 30.0 * DRIVE_AT);
        }
        assert!(Live::default().pinned_at.is_none());
    }
}
