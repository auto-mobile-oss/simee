//! The window's environment (#1378): which one lights the 3D view and when. Reads the device's saved
//! settings (the API's `environment`), runs the pose motion's clock, holds it under reduced motion,
//! opens the frame log and draws the frame-time HUD. What an environment packs for the shader, the
//! meter and the governor are [`super::environment`]'s, which knows nothing of the window. The
//! environments' headless scenes are in `envfx/scenes.rs`.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

use rune::tok::{radius, type_};
use rune::{Color, El, Tx, col, text};
use sim_api::EnvironmentStore as Store;
use sim_body::environment::{Quality, Resolved, Settings};

use super::environment::{Draw, ask_frame, contrast_text, hud_sample, pack, quality, reset_meter, set_log};
use crate::State;

mod scenes;
pub use scenes::SCENES;

/// How often the settings file is looked at.
const CHECK: f64 = 0.5;
/// The HUD samples this often.
const HUD_EVERY: f64 = 1.0;
/// Points from the stage's left and bottom edges (the foldable's hinge controls' own inset).
const HUD_INSET: f32 = super::HINGE_INSET;
/// The element's key.
pub const HUD_KEY: &str = "env-hud";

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

    /// A scripted capture's moment (`--scene-script`, #2153): the motion drawn `seconds` into the
    /// capture clock, and the quality pinned (the settings' own, else high) so the governor, which
    /// follows frame times, never changes a frame.
    pub fn pin(&mut self, seconds: f32) {
        self.pinned_at = Some(seconds);
        if let Some(r) = self.resolved.as_mut() {
            r.quality.get_or_insert(Quality::High);
        }
    }
}

/// The quality the state's environment draws at and whether it is pinned; none with no environment.
pub fn drawn(s: &State) -> Option<(Quality, bool)> {
    s.scene.envfx.resolved.as_ref().map(|r| (quality(r), r.quality.is_some()))
}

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
            set_log(Some(Box::new(std::io::LineWriter::new(f))), |e| dlog!("simee: frame log: {e}; closed"));
            true
        }
        Err(e) => {
            dlog!("simee: SIMEE_FRAME_LOG={}: {e}; no frame log", path.to_string_lossy());
            false
        }
    }
}

/// Reads the selected device's saved settings when they change, keeps the HUD's text and asks for
/// frames while the pose moves. Returns whether the window needs a redraw.
pub fn poll(s: &mut State, t: f64, tx: &mut Tx) -> bool {
    let mut changed = false;
    if !s.scene.envfx.fixed && t - s.scene.envfx.checked >= CHECK {
        s.scene.envfx.checked = t;
        let device = s.selected.clone();
        let store = crate::state_dir::get().map(|d| Store::at(d.join("environment")));
        let stamp = device.as_deref().zip(store.as_ref()).and_then(|(d, st)| st.modified(d));
        if device != s.scene.envfx.device || stamp != s.scene.envfx.stamp {
            let settings = device.as_deref().zip(store.as_ref()).and_then(|(d, st)| st.read(d).ok().flatten());
            // A runner's hold follows the device when the settings don't name one: a watch on the wrist.
            let form = crate::scene::body_for(s).map_or(sim_core::form_factor::FormFactor::Phone, |b| b.form_factor);
            let resolved = settings.and_then(|v| v.resolve_as(form).ok().flatten());
            // Looking at another device, or a file that holds the same thing, changes nothing drawn.
            changed = resolved != s.scene.envfx.resolved;
            // A new environment, one on or off, or another device starts the governor over.
            if changed || device != s.scene.envfx.device {
                reset_meter();
                s.scene.envfx.hud_at = f64::NEG_INFINITY;
            }
            if changed {
                s.scene.envfx.started = resolved.as_ref().map(|r| resumed_from(s.scene.envfx.resolved.as_ref(), r));
                s.scene.envfx.still_at = s.scene.envfx.still_at.map(|_| clock(s));
            }
            s.scene.envfx.readout = resolved.as_ref().and_then(|r| contrast_text(r, 0.0));
            s.scene.envfx.resolved = resolved;
            (s.scene.envfx.device, s.scene.envfx.stamp) = (device, stamp);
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
    s.scene.view3d.on && s.scene.view3d.supported && s.scene.envfx.resolved.is_some()
}

/// The HUD's sampling, apart from the window's wake-ups: whether the view needs a rebuild (a
/// swaying pose alone does not: it redraws the scene without one).
fn sample(s: &mut State, t: f64) -> bool {
    let mut changed = false;
    if showing(s) {
        if t - s.scene.envfx.hud_at >= HUD_EVERY {
            s.scene.envfx.hud_at = t;
            let (text, ok) = match s.scene.envfx.resolved.as_ref().map(hud_sample) {
                Some((text, ok)) => (Some(text), ok),
                None => (None, true),
            };
            let seconds = elapsed(s);
            changed |= text != s.scene.envfx.hud || ok != s.scene.envfx.hud_ok;
            s.scene.envfx.hud = text;
            s.scene.envfx.hud_ok = ok;
            // A held pose never changes the readout: it is built when the settings change (in
            // `poll`) and kept across the view being off, and only a moving pose rebuilds it, so
            // the steady case allocates nothing here.
            if running(s) {
                let readout = s.scene.envfx.resolved.as_ref().and_then(|r| contrast_text(r, seconds));
                changed |= readout != s.scene.envfx.readout;
                s.scene.envfx.readout = readout;
            }
        }
    } else if s.scene.envfx.hud.take().is_some() {
        changed = true;
    }
    changed
}

/// Seconds the pose motion has run, as the state's clock says: a headless scene's pinned moment, or
/// under reduced motion the moment it stands still at.
pub fn elapsed(s: &State) -> f32 {
    s.scene.envfx.pinned_at.or(s.scene.envfx.still_at).unwrap_or_else(|| clock(s))
}

/// Seconds since the motion started, whatever holds it.
fn clock(s: &State) -> f32 {
    s.scene.envfx.started.map_or(0.0, |at| at.elapsed().as_secs_f32())
}

/// The view tells the environment whether the window asks for reduced motion.
pub fn note_reduced_motion(s: &State, on: bool) {
    s.scene.envfx.reduced.store(on, Ordering::Relaxed);
    s.split.envs.note_reduced_motion(on);
}

/// Whether the window last asked for reduced motion.
pub fn reduced(s: &State) -> bool {
    s.scene.envfx.reduced.load(Ordering::Relaxed)
}

/// Reduced motion holds every environment's motion (a hand's sway, a walk, a run) still where it
/// is, as a pause does, and lets it carry on from there when it is turned off.
fn hold_for_reduced_motion(s: &mut State) {
    match (s.scene.envfx.reduced.load(Ordering::Relaxed), s.scene.envfx.still_at) {
        (true, None) => s.scene.envfx.still_at = Some(clock(s)),
        (false, Some(t)) => {
            let now = Instant::now();
            s.scene.envfx.started = Some(now.checked_sub(Duration::from_secs_f32(t)).unwrap_or(now));
            s.scene.envfx.still_at = None;
        }
        _ => {}
    }
}

/// Whether the motion is running: it moves, and neither a pause nor reduced motion holds it.
fn running(s: &State) -> bool {
    s.scene.envfx.still_at.is_none() && s.scene.envfx.resolved.as_ref().is_some_and(|r| r.motion.moves())
}

/// The environment the state draws now (`seconds` of pose motion into it).
pub fn draw_of(s: &State) -> Option<Draw> {
    let r = s.scene.envfx.resolved.as_ref()?;
    Some(pack(r, quality(r), elapsed(s), super::background()))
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
    let line = s.scene.envfx.hud.as_ref()?;
    let r = s.scene.envfx.resolved.as_ref()?;
    let (max_w, stacked) = hud_layout(room);
    let bottom = super::hud_bottom(s);
    let bottom = if stacked { crate::record::INSET.max(bottom) + BAR_HEIGHT + STACK_GAP } else { bottom };
    let tone = if s.scene.envfx.hud_ok { Color::WHITE } else { rune::oklch(0.80, 0.17, 70.0) };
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
                s.scene
                    .envfx
                    .readout
                    .as_ref()
                    .map(|c| text(c.clone()).key("env-hud-contrast").font(type_::MONO_CAPTION).color(Color::WHITE).wrap()),
            ),
    )
}

#[cfg(test)]
mod tests {
    use super::super::environment::jog::jogging;
    use super::super::environment::{Metering, epoch, frame_begin, frame_end, gpu_sample};
    use super::*;
    use sim_body::environment::Hold;
    use std::sync::{Mutex, MutexGuard};

    /// The renderer's meter, governor and frame log are process-wide: tests here that touch them take turns.
    fn serial() -> MutexGuard<'static, ()> {
        static SERIAL: Mutex<()> = Mutex::new(());
        SERIAL.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn resolved(s: Settings) -> Resolved {
        s.resolve().expect("ok").expect("on")
    }

    #[test]
    fn open_log_writes_to_the_named_file() {
        let _turn = serial();
        assert!(!open_log(None));
        assert!(!open_log(Some("".into())));
        let path = std::env::temp_dir().join(format!("simee-frame-log-{}.jsonl", std::process::id()));
        let _ = std::fs::remove_file(&path);
        assert!(open_log(Some(path.clone().into_os_string())));
        // A reset is a line of its own.
        reset_meter();
        set_log(None, |_| {});
        let text = std::fs::read_to_string(&path).expect("the log file exists");
        let _ = std::fs::remove_file(&path);
        assert!(text.contains("\"reset\":true"), "{text}");
    }

    /// #1440: the hand's sway moves the light, not the UI: a poll while it runs asks to be woken
    /// again, and reports a change only when the HUD's words do.
    #[test]
    fn a_swaying_environment_does_not_ask_for_a_rebuild_every_poll() {
        let _turn = serial();
        reset_meter();
        let mut s = crate::init();
        s.scene.view3d = super::super::Toggle { on: true, supported: true, ..super::super::Toggle::default() };
        s.scene.envfx.fix(&Settings { name: "daylight".into(), ..Settings::default() });
        assert!(s.scene.envfx.resolved().is_some_and(|r| r.motion.moves()), "the sway runs");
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
        s.scene.view3d = super::super::Toggle { on: true, supported: true, ..super::super::Toggle::default() };
        s.scene.envfx.fix(&Settings { name: "daylight".into(), ..Settings::default() });
        const FRAMES: u32 = 50;
        const AUTO: Metering = Metering { govern: true, drawn: Some((Quality::High, false)) };
        // Frames 16 ms apart, 3 ms of them CPU time, on a clock the test steps.
        let step = |clock: &mut Duration, ms: u64| {
            *clock += Duration::from_millis(ms);
            *clock
        };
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
            let mut clock = Duration::from_secs(5);
            let _ = frame_begin(clock);
            // Warm: every ring fills (frame, CPU and GPU times), the HUD takes its sample at t = 10.
            for _ in 0..sim_body::environment::WINDOW {
                let began = frame_begin(step(&mut clock, 13));
                gpu_sample(4.0, epoch());
                frame_end(began, step(&mut clock, 3), AUTO);
            }
            let _ = poll(&mut s, 10.0, &mut Tx::default());
            let before = epoch();
            let counted = allocation_counter::measure(|| {
                for i in 1..=FRAMES {
                    let mut tx = Tx::default();
                    assert!(!poll(&mut s, 10.0 + f64::from(i) / 60.0, &mut tx), "no rebuild between samples");
                    let began = frame_begin(step(&mut clock, 13));
                    gpu_sample(4.0, epoch());
                    frame_end(began, step(&mut clock, 3), AUTO);
                }
            });
            if epoch() != before {
                continue;
            }
            assert!(running(&s), "the sway runs");
            assert_eq!(counted.count_total, wakes.count_total, "Rune's wake lists only: {counted:?} vs {wakes:?}");
            assert_eq!(counted.bytes_total, wakes.bytes_total, "{counted:?} vs {wakes:?}");
            return;
        }
        panic!("the meter was reset under every run");
    }

    /// #1466: the run moves the trail, not the UI: two seconds of it rebuild the tree only as often
    /// as the HUD's words change (once a second), however many frames it draws.
    #[test]
    fn a_run_does_not_ask_for_a_rebuild_every_poll() {
        let _turn = serial();
        reset_meter();
        let mut s = crate::init();
        s.scene.view3d = super::super::Toggle { on: true, supported: true, ..super::super::Toggle::default() };
        s.scene.envfx.fix(&Settings { name: "jogging".into(), ..Settings::default() });
        s.scene.envfx.started = Some(Instant::now());
        assert!(s.scene.envfx.resolved().is_some_and(|r| r.motion.moves()), "the run moves");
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
            s.scene.view3d = super::super::Toggle { on: true, supported: true, ..super::super::Toggle::default() };
            s.scene.envfx.fix(&Settings { name: name.into(), quality: Some(Quality::High), ..Settings::default() });
            s.scene.envfx.started = Instant::now().checked_sub(Duration::from_secs(2));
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
        scenes::jogging_moving_scene(&mut s);
        let mut rt = rune::Runtime::new(s, crate::view::view, (1340.0, 870.0), rune::Env::new(true, 2.0));
        rt.frame(1.0 / 60.0);
        assert!(!rt.state.scene.envfx.reduced.load(Ordering::Relaxed));
        rt.set_system_reduced_motion(true);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.scene.envfx.reduced.load(Ordering::Relaxed));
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
}
