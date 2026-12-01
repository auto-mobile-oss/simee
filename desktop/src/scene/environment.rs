//! Environment effects in the 3D view (#1378): the glass over the live screen lit by the device's
//! environment (`sim_core::environment`, set with the API's `environment`). This module reads the
//! saved settings, keeps the frame-time meter and quality governor, packs what the shader wants
//! (`environment.wgsl`, appended to scene.wgsl) and draws the frame-time HUD. The scene's own
//! files change by a few lines: the frame uniform grows by [`VEC4`] and the screen's branch calls
//! the glass.
//!
//! The pose motion (a hand's sway) moves the light over the glass, never the drawn body, so taps
//! (`pick`) and the dev overlays (Rune layers above the slot) stay exact through it. With no
//! environment, nothing here runs and the glass is what it was.

use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

use rune::tok::{radius, type_};
use rune::{Color, El, Tx, col, text};
use sim_core::environment::{BUDGET_MS, FrameTimes, Governor, Quality, Resolved, Settings, Store};

use crate::State;

/// vec4s the environment adds to the frame uniform (`fr.env` in scene.wgsl).
pub const VEC4: usize = 14;
/// How often the settings file is looked at.
const CHECK: f64 = 0.5;
/// The HUD samples this often.
const HUD_EVERY: f64 = 1.0;
/// The element's key.
pub const HUD_KEY: &str = "env-hud";
/// Frames further apart than this are a still scene waking, not a frame time.
const IDLE_GAP: Duration = Duration::from_millis(250);
/// The meter reads intervals, which a display's own refresh rounds up: a frame is over budget past
/// the 60 fps budget with this much slack.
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
    /// The HUD's text, as last sampled.
    hud: Option<String>,
    /// The screen's contrast under the glare, as last sampled (environments that care).
    readout: Option<String>,
    hud_at: f64,
    /// Seconds the pose motion has been running.
    pub started: Option<Instant>,
}

impl Live {
    pub fn resolved(&self) -> Option<&Resolved> {
        self.resolved.as_ref()
    }

    /// Pins these settings for a headless scene.
    pub fn fix(&mut self, settings: &Settings) {
        self.resolved = settings.resolve().ok().flatten();
        self.fixed = true;
    }
}

/// The frame times of the scene's draws and the governor choosing a quality from them.
struct Meter {
    last: Option<Instant>,
    frames: FrameTimes,
    cpu: FrameTimes,
    governor: Governor,
}

static METER: Mutex<Option<Meter>> = Mutex::new(None);

fn meter<T>(f: impl FnOnce(&mut Meter) -> T) -> T {
    let mut guard = METER.lock().unwrap_or_else(|e| e.into_inner());
    f(guard.get_or_insert_with(|| Meter {
        last: None,
        frames: FrameTimes::default(),
        cpu: FrameTimes::default(),
        governor: Governor::new(Quality::High, BUDGET_MS * SLACK),
    }))
}

/// A frame of the scene is about to be recorded: the time since the last one (when it was a
/// continuous run) is its frame time. Returns when it began, for [`frame_end`].
pub fn frame_begin() -> Instant {
    let now = Instant::now();
    meter(|m| {
        if let Some(last) = m.last.replace(now).filter(|l| now.duration_since(*l) < IDLE_GAP) {
            let ms = now.duration_since(last).as_secs_f32() * 1000.0;
            m.frames.push(ms);
            m.governor.push(ms);
        }
    });
    now
}

/// The frame's CPU time: encoding the scene, apart from what the GPU then spends.
pub fn frame_end(began: Instant) {
    meter(|m| m.cpu.push(began.elapsed().as_secs_f32() * 1000.0));
}

/// The quality a frame draws at: the settings' pin, else what the governor holds.
pub fn quality(r: &Resolved) -> Quality {
    r.quality.unwrap_or_else(|| meter(|m| m.governor.quality()))
}

/// The readability line for an environment that has one: the screen's contrast ratio under the
/// glare at the pose it holds `seconds` in, against WCAG's 4.5:1 for body text and 3:1 for large.
fn contrast_text(r: &Resolved, seconds: f32) -> Option<String> {
    (r.name == "sunlight").then(|| {
        let c = r.contrast_at(r.motion.pose(seconds));
        let verdict = if c >= 4.5 {
            "readable"
        } else if c >= 3.0 {
            "large text only"
        } else {
            "washed out"
        };
        format!("contrast {c:.1}:1 · {verdict}")
    })
}

/// The HUD's words: the frame time, its tail, the rate and the quality, then the CPU time.
fn hud_text(r: &Resolved) -> String {
    meter(|m| {
        let q = r.quality.unwrap_or_else(|| m.governor.quality());
        let pin = if r.quality.is_some() { " (pinned)" } else { "" };
        match (m.frames.report(), m.cpu.report()) {
            (Some(f), Some(c)) => format!("{} · cpu {:.1} ms{pin}", f.line(q), c.avg_ms),
            (None, Some(c)) => format!("still · {} · cpu {:.1} ms{pin}", q.as_str(), c.avg_ms),
            _ => format!("waiting · {}{pin}", q.as_str()),
        }
    })
}

/// Reads the selected device's saved settings when they change, keeps the HUD's text and asks for
/// frames while the pose moves. Returns whether the window needs a redraw.
pub fn poll(s: &mut State, t: f64, tx: &mut Tx) -> bool {
    let mut changed = false;
    if !s.envfx.fixed && t - s.envfx.checked >= CHECK {
        s.envfx.checked = t;
        let device = s.selected.clone();
        let store = sim_api::state_dir().map(|d| Store::at(d.join("environment")));
        let stamp = device.as_deref().zip(store.as_ref()).and_then(|(d, st)| st.modified(d));
        if device != s.envfx.device || stamp != s.envfx.stamp {
            let settings = device.as_deref().zip(store.as_ref()).and_then(|(d, st)| st.read(d).ok().flatten());
            let resolved = settings.and_then(|v| v.resolve().ok().flatten());
            // Looking at another device, or a file that holds the same thing, changes nothing drawn.
            changed = resolved != s.envfx.resolved;
            if changed {
                s.envfx.started = resolved.is_some().then(Instant::now);
            }
            s.envfx.readout = resolved.as_ref().and_then(|r| contrast_text(r, 0.0));
            s.envfx.resolved = resolved;
            (s.envfx.device, s.envfx.stamp) = (device, stamp);
        }
    }
    changed |= sample(s, t);
    if showing(s) {
        if s.envfx.resolved.as_ref().is_some_and(|r| r.motion.moves()) {
            tx.wake_after(Duration::ZERO);
        }
        tx.wake_after(Duration::from_secs_f64(HUD_EVERY));
    }
    changed
}

fn showing(s: &State) -> bool {
    s.view3d.on && s.view3d.supported && s.envfx.resolved.is_some()
}

/// The HUD's sampling, apart from the window's wake-ups: whether the view needs a rebuild.
fn sample(s: &mut State, t: f64) -> bool {
    let mut changed = false;
    if showing(s) {
        changed |= s.envfx.resolved.as_ref().is_some_and(|r| r.motion.moves());
        if t - s.envfx.hud_at >= HUD_EVERY {
            s.envfx.hud_at = t;
            let text = s.envfx.resolved.as_ref().map(hud_text);
            let seconds = s.envfx.started.map_or(0.0, |at| at.elapsed().as_secs_f32());
            changed |= text != s.envfx.hud;
            s.envfx.hud = text;
            // A held pose never changes the readout: it is built when the settings change (in
            // `poll`) and kept across the view being off, and only a moving pose rebuilds it, so
            // the steady case allocates nothing here.
            if s.envfx.resolved.as_ref().is_some_and(|r| r.motion.moves()) {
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
}

/// The environment the state draws now (`seconds` of pose motion into it).
pub fn draw_of(s: &State) -> Option<Draw> {
    let r = s.envfx.resolved.as_ref()?;
    let t = s.envfx.started.map_or(0.0, |at| at.elapsed().as_secs_f32());
    Some(pack(r, quality(r), t))
}

/// The uniform for `r` at `seconds`, drawn at `quality` (see environment.wgsl for the layout).
pub fn pack(r: &Resolved, quality: Quality, seconds: f32) -> Draw {
    let mut u = [0.0f32; VEC4 * 4];
    let mut put = |i: usize, v: [f32; 4]| u[i * 4..i * 4 + 4].copy_from_slice(&v);
    let rgb = |c: [f32; 3], w: f32| [c[0], c[1], c[2], w];
    put(0, [1.0, 0.0, quality.code(), seconds]);
    put(1, [r.sun_dir[0], r.sun_dir[1], r.sun_dir[2], r.sun_lux]);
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
    Draw { uniform: u, stage: stage(r) }
}

/// The color behind the device: the sky's light seen through an exposure that keeps a bright day
/// from blowing the window out (a quarter of the way from the window's dark to the sky).
pub fn stage(r: &Resolved) -> [f32; 3] {
    let expose = |nits: f32| 1.0 - (-nits / 4000.0).exp();
    let sky = [0, 1, 2].map(|i| expose(0.5 * (r.horizon[i] + r.zenith[i])));
    let base = super::background();
    let b = [base.r, base.g, base.b];
    [0, 1, 2].map(|i| b[i] + 0.45 * (sky[i] - b[i]))
}

/// The frame-time HUD over the stage's bottom-left corner, while an environment is on in the 3D
/// view: inert, in words and a color that read over any stage.
pub fn hud(s: &State) -> Option<El> {
    let line = s.envfx.hud.as_ref()?;
    let r = s.envfx.resolved.as_ref()?;
    let ok = meter(|m| m.frames.report().is_none_or(|f| f.p95_ms <= BUDGET_MS * SLACK));
    let tone = if ok { Color::WHITE } else { rune::oklch(0.80, 0.17, 70.0) };
    Some(
        col()
            .key(HUD_KEY)
            .label(format!("Environment {}: {line}", r.name))
            .pin(Some(8.0), None, None, Some(8.0))
            .inert()
            .px(8.0)
            .py(4.0)
            .gap(1.0)
            .radius(radius::SM)
            .fill(Color::BLACK.alpha(0.55))
            .child(text(r.describe()).key("env-hud-scene").font(type_::MONO_CAPTION).color(Color::WHITE))
            .child(text(line.clone()).key("env-hud-times").font(type_::MONO_CAPTION).color(tone))
            .children(
                s.envfx.readout.as_ref().map(|c| text(c.clone()).key("env-hud-contrast").font(type_::MONO_CAPTION).color(Color::WHITE)),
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

fn scene_with(s: &mut State, settings: Settings) {
    crate::demo(s);
    s.view3d = super::Toggle { on: true, supported: true, ..super::Toggle::default() };
    s.view3d.view = super::View::new(super::Preset::ThreeQuarter);
    s.envfx.fix(&settings);
    s.envfx.hud = Some("still · snapshot".into());
    s.envfx.readout = s.envfx.resolved.as_ref().and_then(|r| contrast_text(r, 0.0));
    s.envfx.started = None;
}

#[cfg(test)]
mod tests {
    use super::*;
    use sim_core::environment::{Coating, Weather};

    fn resolved(s: Settings) -> Resolved {
        s.resolve().expect("ok").expect("on")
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

    #[test]
    fn the_meter_counts_continuous_frames_and_ignores_a_still_scene_waking() {
        let began = frame_begin();
        std::thread::sleep(Duration::from_millis(5));
        frame_end(began);
        let first = meter(|m| m.frames.report().map(|r| r.max_ms));
        let _ = frame_begin();
        let second = meter(|m| m.frames.report().map(|r| r.max_ms));
        assert!(second.is_some() && second >= first, "{first:?} {second:?}");
        meter(|m| m.last = Instant::now().checked_sub(Duration::from_secs(5)));
        let before = meter(|m| m.frames.report().map(|r| r.avg_ms));
        let _ = frame_begin();
        assert_eq!(meter(|m| m.frames.report().map(|r| r.avg_ms)), before, "a 5 s gap is not a frame time");
    }

    #[test]
    fn a_pinned_quality_wins_over_the_governor_and_the_hud_says_so() {
        let pinned = resolved(Settings { name: "daylight".into(), quality: Some(Quality::Low), ..Settings::default() });
        assert_eq!(quality(&pinned), Quality::Low);
        assert!(hud_text(&pinned).contains("(pinned)"));
        let auto = resolved(Settings { name: "daylight".into(), ..Settings::default() });
        assert!(!hud_text(&auto).contains("pinned"));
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
        assert!(hud(&s).is_some());
        // Settings set while the view is off: the readout waits for the view.
        s.view3d.on = false;
        let _ = sample(&mut s, 13.0);
        s.envfx.fix(&sunlight(12.0, |v| v.tilt = Some(35.0)));
        s.envfx.readout = s.envfx.resolved.as_ref().and_then(|r| contrast_text(r, 0.0));
        s.view3d.on = true;
        let _ = sample(&mut s, 14.0);
        assert!(has(&s));
    }
}
