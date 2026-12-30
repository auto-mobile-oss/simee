//! The framerate HUD (#667): a small translucent readout in the stage's top-left corner, over the
//! canvas, of the frames the device presented in the last second and its long frames over the
//! last [`WINDOW_S`], from the always-on frame monitor (#665). The same on both platforms, in the
//! main window (flat or 3D) and in pop-outs, toggled per window with ⌘⌥F or View > Frame Rate.
//!
//! - **iOS:** the capture thread stamps each new frame it shows (it wakes on the framebuffer's
//!   frame callback) into [`crate::device::Shared::monitor`]; the HUD reads that in place.
//! - **Android:** emu stamps every guest post; while the HUD shows, a feed thread asks emu's
//!   console for its rollup once a second ([`Feed`]), and stops when the HUD is hidden.
//! - **View:** the frames this window took for the device in the last second, labeled `view`,
//!   so a slow device is told apart from a slow window.
//! - **Zero-copy:** of those, the Android frames shown straight from emu's IOSurfaces (`emu -gpu
//!   metal`, #1642), each a readback and a copy that didn't happen; said only when there are some.
//!
//! It is drawn by Rune over the stage, never into the device's frames (screenshots, streams and
//! recordings don't have it), and it is inert: touches, drags and keys pass through it to the
//! device. It samples once a [`SAMPLE`] and the view is rebuilt only when what it says changed;
//! off, it samples nothing and asks for no wakeups.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rune::tok::{radius, type_};
use rune::{Color, El, Tx, col, oklch, row, text};
use sim_core::frames::{FrameMonitor, Jank, Rollup, now_ns};

/// How often the HUD samples, and so the most it redraws.
pub const SAMPLE: Duration = Duration::from_secs(1);
/// The window its long frames are counted over.
pub const WINDOW_S: f64 = 5.0;
/// Its inset from the stage's top-left corner, in points.
pub const INSET: f32 = 8.0;
/// The element's key.
pub const KEY: &str = "fps-hud";

/// What the HUD says.
#[derive(Clone, Debug, PartialEq)]
pub enum Readout {
    /// Nothing sampled yet.
    Waiting,
    /// The device's frames: `fps` in the last second (`idle` when none), `long` over the window,
    /// and the frames this window took in the last second. `lost` is an Android device's ring
    /// reader's `(superseded, torn)` frame counts so far (#1618), none for iOS. `zero_copy` is
    /// the view's frames in the last second that came as emu's surfaces (#1642).
    Live { fps: u32, idle: bool, long: u32, view: Option<u32>, lost: Option<(u64, u64)>, zero_copy: Option<u32> },
    /// The monitor can't be read, and why (shown as `—`, never as a different layout).
    Unavailable(String),
}

impl Readout {
    fn of(r: &Rollup, view: Option<u32>, lost: Option<(u64, u64)>) -> Readout {
        Readout::Live { fps: r.fps.round() as u32, idle: r.idle, long: r.long, view, lost, zero_copy: None }
    }

    /// This readout with the view's zero-copy rate (frames a second shown from emu's surfaces).
    fn with_zero_copy(self, rate: Option<u32>) -> Readout {
        match self {
            Readout::Live { fps, idle, long, view, lost, .. } => Readout::Live { fps, idle, long, view, lost, zero_copy: rate },
            other => other,
        }
    }

    /// The first line: the rate, `idle` for a still screen, `—` when unknown.
    pub fn rate(&self) -> String {
        match self {
            Readout::Live { idle: true, .. } => "idle".into(),
            Readout::Live { fps, .. } => format!("{fps} fps"),
            Readout::Waiting | Readout::Unavailable(_) => "— fps".into(),
        }
    }

    /// The second line: long frames over the window and the view's rate, or why it's unknown.
    pub fn detail(&self) -> String {
        let line = self.counts();
        match self {
            Readout::Live { view: Some(_), zero_copy: Some(z), .. } if *z > 0 => format!("{line} · zero-copy {z}"),
            _ => line,
        }
    }

    fn counts(&self) -> String {
        match self {
            Readout::Live { long, view: Some(v), lost: Some((s, t)), .. } => format!("jank {long} · view {v} · sup {s} · torn {t}"),
            Readout::Live { long, view: Some(v), lost: None, .. } => format!("jank {long} · view {v}"),
            Readout::Live { long, view: None, .. } => format!("jank {long}"),
            Readout::Waiting => "measuring".into(),
            Readout::Unavailable(why) => why.clone(),
        }
    }

    /// The jank line's color level; none when unknown.
    pub fn jank(&self) -> Option<Jank> {
        match self {
            Readout::Live { long, .. } => Some(Jank::of(*long)),
            _ => None,
        }
    }
}

/// Where a window's device frames come from, for one sample.
pub enum Source<'a> {
    /// An iOS device's capture-thread monitor, and the frames the window took so far.
    Ios { monitor: &'a Mutex<FrameMonitor>, view_frames: u64 },
    /// An Android device by AVD name, found through `backend` for its console.
    /// `zero_copy` is how many of `view_frames` came as emu's surfaces.
    Android { udid: &'a str, backend: Option<&'a sim_android::Android>, view_frames: u64, lost: (u64, u64), zero_copy: u64 },
    /// A headless scene's fixed rollup.
    Fixed(Rollup),
    /// No running device.
    Nothing,
}

/// Reads an Android device's monitor once a [`SAMPLE`] on a thread of its own, while it lives:
/// emu's console can take seconds on a busy guest, and the window never waits for it. Dropped,
/// the thread ends after its current read.
pub struct Feed {
    udid: String,
    latest: Arc<Mutex<Option<Result<Rollup, String>>>>,
    stop: Arc<AtomicBool>,
}

impl Feed {
    fn start(backend: sim_android::Android, udid: &str) -> Feed {
        let latest: Arc<Mutex<Option<Result<Rollup, String>>>> = Arc::default();
        let stop = Arc::new(AtomicBool::new(false));
        let (out, done, name) = (latest.clone(), stop.clone(), udid.to_owned());
        let spawned = std::thread::Builder::new().name("simee-hud".into()).spawn(move || {
            while !done.load(Ordering::Relaxed) {
                let read = backend.device(&name).and_then(|d| d.frame_rollup(WINDOW_S));
                if let Ok(mut l) = out.lock() {
                    *l = Some(read);
                }
                std::thread::sleep(SAMPLE);
            }
        });
        if let Err(e) = spawned {
            *latest.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Err(format!("no reader thread: {e}")));
        }
        Feed { udid: udid.to_owned(), latest, stop }
    }

    fn latest(&self) -> Option<Result<Rollup, String>> {
        self.latest.lock().ok()?.clone()
    }
}

impl Drop for Feed {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// One window's HUD: what it shows and when it last looked.
#[derive(Default)]
pub struct Hud {
    readout: Option<Readout>,
    /// The poll clock at the last sample.
    sampled_at: Option<f64>,
    /// The window's frame count for the device at the last sample, and when.
    view: Option<(u64, f64)>,
    /// Its zero-copy frame count at the last sample, and when (Android).
    zero_copy: Option<(u64, f64)>,
    feed: Option<Feed>,
}

impl Hud {
    /// What it shows now ([`Readout::Waiting`] before its first sample).
    pub fn readout(&self) -> Readout {
        self.readout.clone().unwrap_or(Readout::Waiting)
    }

    /// Whether an Android feed is reading (the HUD's lease on emu's console).
    pub fn reading(&self) -> bool {
        self.feed.is_some()
    }

    /// One window poll at `t` (seconds). Off, it lets go of everything and asks for nothing. On,
    /// it samples `source` once a [`SAMPLE`] and wakes the window for the next; returns whether
    /// what it says changed (the view needs rebuilding).
    pub fn poll(&mut self, on: bool, t: f64, source: Source<'_>, tx: &mut Tx) -> bool {
        if !on {
            self.feed = None;
            self.sampled_at = None;
            self.view = None;
            self.zero_copy = None;
            return self.readout.take().is_some();
        }
        let since = self.sampled_at.map(|at| t - at);
        if let Some(since) = since.filter(|s| *s < SAMPLE.as_secs_f64() - 1e-3) {
            // Polled early for something else: the next sample is still due on time.
            tx.wake_after(Duration::from_secs_f64((SAMPLE.as_secs_f64() - since).max(0.0)));
            return false;
        }
        self.sampled_at = Some(t);
        tx.wake_after(SAMPLE);
        let next = self.sample(t, source);
        let changed = self.readout.as_ref() != Some(&next);
        self.readout = Some(next);
        changed
    }

    fn sample(&mut self, t: f64, source: Source<'_>) -> Readout {
        let per_second = |last: &mut Option<(u64, f64)>, frames: u64| {
            let rate = last.filter(|(n, at)| frames >= *n && t > *at).map(|(n, at)| ((frames - n) as f64 / (t - at)).round() as u32);
            *last = Some((frames, t));
            rate
        };
        let view = |hud: &mut Hud, frames: u64| per_second(&mut hud.view, frames);
        match source {
            Source::Ios { monitor, view_frames } => {
                self.feed = None;
                let r = monitor.lock().map(|m| m.rollup(now_ns(), WINDOW_S));
                let v = view(self, view_frames);
                match r {
                    Ok(r) => Readout::of(&r, v, None),
                    Err(_) => Readout::Unavailable("monitor unreadable".into()),
                }
            }
            Source::Android { udid, backend, view_frames, lost, zero_copy } => {
                let Some(backend) = backend else { return Readout::Unavailable("no Android SDK".into()) };
                if self.feed.as_ref().is_none_or(|f| f.udid != udid) {
                    self.feed = Some(Feed::start(backend.clone(), udid));
                    self.view = None;
                    self.zero_copy = None;
                }
                let v = view(self, view_frames);
                let z = per_second(&mut self.zero_copy, zero_copy);
                match self.feed.as_ref().and_then(Feed::latest) {
                    None => Readout::Waiting,
                    Some(Ok(r)) => Readout::of(&r, v, Some(lost)).with_zero_copy(z),
                    Some(Err(why)) => Readout::Unavailable(short_reason(&why)),
                }
            }
            Source::Fixed(r) => {
                self.feed = None;
                Readout::of(&r, Some(r.fps.round() as u32), None)
            }
            Source::Nothing => {
                self.feed = None;
                self.view = None;
                Readout::Unavailable("no running device".into())
            }
        }
    }
}

/// The main window's poll: its HUD follows the screen it shows (none for a device out in its own
/// window). Returns whether the view needs rebuilding.
pub fn poll_main(s: &mut crate::State, t: f64, tx: &mut Tx) -> bool {
    // A hidden or minimized window samples nothing (and its Android feed thread stops).
    let on = s.prefs.current.frame_rate && s.visible && s.showing_screen();
    let popped = s.selected.as_deref().is_some_and(|u| s.popouts.is_open(u));
    let source = match (&s.live, &s.screen) {
        _ if popped => Source::Nothing,
        (Some(l), _) => Source::Ios { monitor: &l.shared.monitor, view_frames: u64::from(l.shared.frames.load(Ordering::Relaxed)) },
        (None, Some(sc)) => Source::Android {
            udid: &sc.udid,
            backend: s.android_backend.as_ref(),
            view_frames: sc.frames_read(),
            lost: sc.frames_lost(),
            zero_copy: sc.frames_zero_copy(),
        },
        (None, None) => s.hud_scene.map_or(Source::Nothing, Source::Fixed),
    };
    s.hud.poll(on && !popped, t, source, tx)
}

/// The main window's overlay, while its HUD is on over a screen.
pub fn main_overlay(s: &crate::State) -> Option<El> {
    let popped = s.selected.as_deref().is_some_and(|u| s.popouts.is_open(u));
    (s.prefs.current.frame_rate && s.showing_screen() && !popped).then(|| overlay(&s.hud.readout()))
}

/// ⌘⌥F and View > Frame Rate in the main window: its HUD on or off, kept in its settings.
pub fn toggle_main(s: &mut crate::State) {
    s.prefs.current.frame_rate = !s.prefs.current.frame_rate;
}

/// A fixed rollup for headless scenes: `fps` in the last second and `long` long frames.
pub fn scene_rollup(fps: f64, long: u32) -> Rollup {
    Rollup {
        fps,
        frames: (fps * WINDOW_S) as u32,
        window_s: WINDOW_S,
        interval_p50_ms: Some(16.7),
        interval_p95_ms: Some(if long > 0 { 34.0 } else { 17.2 }),
        interval_p99_ms: Some(if long > 0 { 51.0 } else { 18.0 }),
        long,
        idle_s: 0.0,
        idle: fps == 0.0,
        vsync_hz: 60.0,
        total: 12_000,
        since_s: 200.0,
    }
}

/// `--scene hud`: an iPhone at 60 fps with the HUD on.
pub fn scene(s: &mut crate::State) {
    crate::demo(s);
    s.prefs.current.frame_rate = true;
    s.hud_scene = Some(scene_rollup(60.0, 0));
}

/// `--scene hud-android`: a Pixel at 57 fps with two long frames (amber).
pub fn scene_android(s: &mut crate::State) {
    crate::bodies::android_scene(s);
    s.prefs.current.frame_rate = true;
    s.hud_scene = Some(scene_rollup(57.0, 2));
}

/// `--scene hud-3d`: the HUD over the 3D view, in the stage's corner and not on the model.
pub fn scene_3d(s: &mut crate::State) {
    scene(s);
    s.scene.view3d = crate::scene::Toggle { on: true, supported: true, ..crate::scene::Toggle::default() };
}

/// A console error cut to what fits the HUD's line: a stock emulator, an old emu, or the first
/// clause of anything else.
fn short_reason(why: &str) -> String {
    if why.contains("stock emulator") {
        "stock emulator: no monitor".into()
    } else if why.contains("predates the frame monitor") {
        "emu too old: no monitor".into()
    } else {
        let first = why.split([':', ';', '(']).next().unwrap_or(why).trim();
        first.chars().take(32).collect()
    }
}

/// The jank line's color: green, amber at any long frame, red at [`sim_core::frames::JANK_BAD`].
pub fn jank_color(j: Option<Jank>) -> Color {
    match j {
        Some(Jank::Smooth) => oklch(0.80, 0.17, 150.0),
        Some(Jank::Some) => oklch(0.84, 0.16, 80.0),
        Some(Jank::Bad) => oklch(0.70, 0.20, 25.0),
        None => Color::WHITE.alpha(0.7),
    }
}

/// The overlay, pinned [`INSET`] from its parent's top-left corner (the stage area), inert so
/// the device under it gets every touch and key. Its words are the same on a light or dark
/// window: white on a dark translucent plate, over any screen.
pub fn overlay(r: &Readout) -> El {
    let label = format!("Frame rate: {}, {}", r.rate(), r.detail());
    col()
        .key(KEY)
        .label(label)
        .pin(Some(INSET), Some(INSET), None, None)
        .inert()
        .px(8.0)
        .py(4.0)
        .gap(1.0)
        .radius(radius::SM)
        .fill(Color::BLACK.alpha(0.55))
        .child(text(r.rate()).key("fps-hud-rate").font(type_::MONO_CAPTION).color(Color::WHITE))
        .child(row().child(text(r.detail()).key("fps-hud-detail").font(type_::MONO_CAPTION).color(jank_color(r.jank()))))
}

/// The framerate HUD's headless scenes (#667).
pub static SCENES: &[crate::Scene] = &[("hud", scene), ("hud-3d", scene_3d), ("hud-android", scene_android)];

#[cfg(test)]
mod tests {
    use super::*;

    fn rollup(fps: f64, long: u32) -> Rollup {
        let mut m = FrameMonitor::new(60.0, 0);
        m.record(1);
        let mut r = m.rollup(2, 1.0);
        (r.fps, r.long, r.idle) = (fps, long, fps == 0.0);
        r
    }

    #[test]
    fn the_readout_says_the_rate_idle_or_why_not() {
        let live = Readout::of(&rollup(59.6, 0), Some(58), None);
        assert_eq!((live.rate(), live.detail()), ("60 fps".to_owned(), "jank 0 · view 58".to_owned()));
        assert_eq!(live.jank(), Some(Jank::Smooth));
        let idle = Readout::of(&rollup(0.0, 0), None, None);
        assert_eq!((idle.rate(), idle.detail()), ("idle".to_owned(), "jank 0".to_owned()), "a still screen isn't 0 fps in red");
        let some = Readout::of(&rollup(48.0, 2), None, None);
        assert_eq!(some.jank(), Some(Jank::Some));
        assert_eq!(Readout::of(&rollup(30.0, 5), None, None).jank(), Some(Jank::Bad));
        let gone = Readout::Unavailable("stock emulator: no monitor".into());
        assert_eq!((gone.rate(), gone.detail(), gone.jank()), ("— fps".to_owned(), "stock emulator: no monitor".to_owned(), None));
        assert_eq!(Readout::Waiting.rate(), "— fps");
    }

    /// #1618: an Android device's HUD says the frames its ring reader passed over next to `view`,
    /// so a measurement says why a frame didn't reach the window; iOS has no such counts.
    #[test]
    fn an_android_readout_says_the_frames_its_reader_passed_over() {
        let android = Readout::of(&rollup(52.0, 4), Some(34), Some((12, 3)));
        assert_eq!(android.detail(), "jank 4 · view 34 · sup 12 · torn 3");
        let clean = Readout::of(&rollup(60.0, 0), Some(60), Some((0, 0)));
        assert_eq!(clean.detail(), "jank 0 · view 60 · sup 0 · torn 0", "zero is said too: it's the evidence");
        assert_eq!(Readout::of(&rollup(60.0, 0), Some(60), None).detail(), "jank 0 · view 60");
        assert_eq!(Readout::of(&rollup(60.0, 0), None, Some((1, 1))).detail(), "jank 0", "no view rate yet: no counts either");
    }

    /// #1642: an Android device whose frames come as emu's surfaces says how many of the view's
    /// frames were zero-copy; a device on pixels (none were) says nothing more than before.
    #[test]
    fn an_android_readout_says_its_zero_copy_frames_when_there_are_some() {
        let surfaces = Readout::of(&rollup(60.0, 0), Some(58), Some((0, 0))).with_zero_copy(Some(58));
        assert_eq!(surfaces.detail(), "jank 0 · view 58 · sup 0 · torn 0 · zero-copy 58");
        let pixels = Readout::of(&rollup(60.0, 0), Some(58), Some((0, 0))).with_zero_copy(Some(0));
        assert_eq!(pixels.detail(), "jank 0 · view 58 · sup 0 · torn 0");
        let first = Readout::of(&rollup(60.0, 0), None, Some((0, 0))).with_zero_copy(Some(9));
        assert_eq!(first.detail(), "jank 0", "no view rate yet: no zero-copy rate either");
        assert_eq!(Readout::Waiting.with_zero_copy(Some(3)), Readout::Waiting);
    }

    #[test]
    fn jank_colors_are_green_amber_red() {
        let [g, a, r] = [Jank::Smooth, Jank::Some, Jank::Bad].map(|j| jank_color(Some(j)));
        assert!(g.g > g.r && a.r > a.b && r.r > r.g, "{g:?} {a:?} {r:?}");
        assert_ne!(g, a);
        assert_ne!(a, r);
    }

    use rune::{Env, Key, KeyEvent, Mods, Runtime};

    use crate::State;

    /// The main window as the app runs it: polled, with its keys.
    fn window(scene: fn(&mut State), size: (f32, f32)) -> Runtime<State> {
        let mut s = crate::init();
        scene(&mut s);
        let mut rt = Runtime::new(s, crate::view::view, size, Env::new(true, 2.0));
        rt.poll = Some(crate::poll);
        rt.on_key = Some(crate::on_key);
        rt.frame(0.0);
        rt
    }

    /// Runs `secs` of frames.
    fn run(rt: &mut Runtime<State>, secs: f64) {
        for _ in 0..(secs * 60.0) as usize {
            rt.frame(1.0 / 60.0);
        }
    }

    fn info(rt: &Runtime<State>, key: &str) -> Option<rune::ElementInfo> {
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key))
    }

    fn text_of(rt: &Runtime<State>, key: &str) -> Option<String> {
        info(rt, key).and_then(|e| e.text)
    }

    fn cmd_alt(c: char) -> KeyEvent {
        KeyEvent { key: Key::Command(c), mods: Mods { cmd: true, alt: true, ..Mods::default() } }
    }

    #[test]
    fn the_hud_reads_the_devices_rate_and_jank_in_the_stages_corner() {
        let mut rt = window(scene, (1240.0, 870.0));
        run(&mut rt, 2.2);
        assert_eq!(text_of(&rt, "fps-hud-rate").as_deref(), Some("60 fps"));
        assert_eq!(text_of(&rt, "fps-hud-detail").as_deref(), Some("jank 0 · view 60"));
        let hud = info(&rt, KEY).expect("the HUD");
        let area = info(&rt, "stage-area").expect("the stage");
        assert!(hud.inert, "touches and keys pass through it");
        assert!(
            (hud.rect[0] - area.rect[0] - INSET).abs() < 0.5 && (hud.rect[1] - area.rect[1] - INSET).abs() < 0.5,
            "{hud:?} in {area:?}"
        );
        assert!(hud.rect[2] < 140.0 && hud.rect[3] < 48.0, "about two caption lines: {:?}", hud.rect);
        // The same readout on Android.
        let mut rt = window(scene_android, (1240.0, 870.0));
        run(&mut rt, 2.2);
        assert_eq!(text_of(&rt, "fps-hud-rate").as_deref(), Some("57 fps"));
        assert_eq!(text_of(&rt, "fps-hud-detail").as_deref(), Some("jank 2 · view 57"));
        assert_eq!(rt.state.hud.readout().jank(), Some(Jank::Some));
    }

    #[test]
    fn the_hud_samples_once_a_second_and_redraws_only_on_change() {
        let mut rt = window(scene, (1240.0, 870.0));
        run(&mut rt, 1.5);
        let first = rt.state.hud.readout();
        rt.state.hud_scene = Some(scene_rollup(0.0, 0));
        // Within the second: still what it read.
        run(&mut rt, 0.2);
        assert_eq!(rt.state.hud.readout(), first);
        run(&mut rt, 1.0);
        assert_eq!(text_of(&rt, "fps-hud-rate").as_deref(), Some("idle"), "a still screen reads idle, not 0 fps");
    }

    #[test]
    fn command_option_f_and_the_view_menu_toggle_it_and_the_window_remembers() {
        let mut rt = window(crate::demo, (1240.0, 870.0));
        assert!(info(&rt, KEY).is_none(), "off by default");
        rt.key(cmd_alt('f'));
        run(&mut rt, 1.2);
        assert!(rt.state.prefs.current.frame_rate);
        let hud = info(&rt, KEY).expect("on");
        assert_eq!(hud.text.or(text_of(&rt, "fps-hud-rate")).as_deref(), Some("— fps"), "no live device in the demo");
        assert_eq!(text_of(&rt, "fps-hud-detail").as_deref(), Some("no running device"));
        assert!(crate::panes::ViewItem::FrameRate.on(&rt.state), "View > Frame Rate is checked");
        rt.update(|s, tx| crate::panes::ViewItem::FrameRate.pick(s, tx));
        run(&mut rt, 0.1);
        assert!(!rt.state.prefs.current.frame_rate, "picked off");
        assert!(info(&rt, KEY).is_none_or(|e| e.exiting), "and gone: {:?}", info(&rt, KEY));
        // Kept in the window's settings: a relaunch reads it back.
        rt.key(cmd_alt('f'));
        run(&mut rt, 0.1);
        let saved = serde_json::to_string(&rt.state.prefs.current).expect("settings");
        let back: crate::settings::Settings = serde_json::from_str(&saved).expect("read back");
        assert!(back.frame_rate);
    }

    #[test]
    fn hidden_or_minimized_it_samples_nothing_and_resumes_on_show() {
        let mut rt = window(scene, (1240.0, 870.0));
        run(&mut rt, 1.5);
        assert_eq!(rt.state.hud.readout().rate(), "60 fps");
        rt.update(|s, tx| crate::on_visibility(s, false, tx));
        run(&mut rt, 1.5);
        assert_eq!(rt.state.hud.readout(), Readout::Waiting, "dropped while hidden");
        assert!(!rt.state.hud.reading(), "and the Android feed's console thread with it");
        // A change to the scene while hidden is not read.
        rt.state.hud_scene = Some(scene_rollup(0.0, 0));
        run(&mut rt, 2.0);
        assert_eq!(rt.state.hud.readout(), Readout::Waiting);
        rt.update(|s, tx| crate::on_visibility(s, true, tx));
        run(&mut rt, 0.5);
        assert_eq!(rt.state.hud.readout().rate(), "idle", "sampled again on show");
    }

    #[test]
    fn off_it_asks_for_nothing() {
        let mut rt = window(crate::demo, (1240.0, 870.0));
        run(&mut rt, 1.2);
        assert_eq!(rt.state.hud.readout(), Readout::Waiting, "never sampled");
        assert!(!rt.state.hud.reading());
    }

    #[test]
    fn in_3d_it_stays_in_the_stages_corner_in_screen_space() {
        let mut rt = window(scene_3d, (1240.0, 870.0));
        run(&mut rt, 1.2);
        let ([hx, hy, ..], _) = rt.presented(KEY).expect("drawn over the 3D view");
        let ([sx, sy, ..], _) = rt.presented("scene-3d").expect("the 3D view");
        let area = info(&rt, "stage-area").expect("the stage");
        assert!((hx - area.rect[0] - INSET).abs() < 0.5 && (hy - area.rect[1] - INSET).abs() < 0.5);
        assert!(hx >= sx && hy >= sy, "over the scene, not on the model");
        assert_eq!(text_of(&rt, "fps-hud-rate").as_deref(), Some("60 fps"));
    }

    /// A press where the HUD is drawn reaches the device's screen under it.
    #[test]
    fn touches_on_the_hud_reach_the_device() {
        let wide = |s: &mut State| {
            crate::panes::panes_hidden_scene(s);
            // A landscape screen that fills the stage's width, so the corner is on the screen.
            (s.offline_size, s.offline_turn) = ((2400, 1080), sim_core::rotation::Rotation::Deg0);
            s.prefs.current.frame_rate = true;
            s.hud_scene = Some(scene_rollup(60.0, 0));
        };
        // A window whose stage is about the screen's shape: the screen fills it.
        let mut found = None;
        for h in (300..=900).step_by(10) {
            let rt = window(wide, (1240.0, h as f32));
            let (Some(hud), Some(screen)) = (info(&rt, KEY), info(&rt, "device-screen")) else { continue };
            let (x, y) = (hud.rect[0] + hud.rect[2] / 2.0, hud.rect[1] + hud.rect[3] / 2.0);
            let [sx, sy, sw, sh] = screen.rect;
            if x > sx && y > sy && x < sx + sw && y < sy + sh {
                found = Some((rt, x, y));
                break;
            }
        }
        let (mut rt, x, y) = found.expect("a window where the HUD is over the screen");
        let picked = rt.element_at_with(x, y, rune::Pick::new().interactive(true)).expect("something takes the press");
        assert!(!picked.key().is_some_and(|k| k.starts_with(KEY)), "the HUD takes no press: {:?}", picked.key());
        assert_eq!(picked.key(), Some("device-screen"));
        // Unpolled from here, so the touch stays queued where the test can see it.
        rt.poll = None;
        rt.state.inputs.clear();
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.inputs.iter().any(|i| matches!(i, crate::Input::Down(..))), "the touch went to the device: {:?}", rt.state.inputs);
    }

    #[test]
    fn console_errors_are_cut_to_a_line() {
        assert_eq!(short_reason("Pixel is running under the stock emulator (emulator-5554, PID 1); x"), "stock emulator: no monitor");
        assert_eq!(short_reason("Pixel's emu predates the frame monitor: boot it"), "emu too old: no monitor");
        assert_eq!(short_reason("connection refused (os error 61)"), "connection refused");
    }

    /// #1618: a Logs pane taking a new line every device frame (60 a second) doesn't cost the
    /// window a frame: the ring reader takes every frame the (fake) emulator announces, none
    /// superseded or torn. The reader thread shares nothing with the window's frames but
    /// `Pixels`, so this holds the window's rebuild of the pane against it. Wall-clock paced into a
    /// two-slot ring: one reader stall over a tick counts a frame lost, so it runs on a quiet host
    /// (`cargo test -- --ignored a_logs_pane_flooded`), not in the parallel suite.
    #[test]
    #[cfg(unix)]
    #[ignore = "wall-clock paced at 60 Hz: run on a quiet host"]
    fn a_logs_pane_flooded_at_sixty_lines_a_second_costs_the_view_no_frame() {
        use std::io::Write;
        use std::time::{Duration, Instant};

        use emu_avd::display_link::Listener;
        use sim_core::hostfs::FileExt;
        use sim_core::stream::{FrameHeader, Record, ring};

        const FRAMES: u64 = 120;
        const TICK: Duration = Duration::from_micros(16_667);
        crate::state_dir::tests::isolate();
        let dir = std::path::PathBuf::from("/tmp").join(format!("rs-hud-flood-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("simee")).expect("dir");
        let listener = Listener::bind(sim_android::display::socket(&dir)).expect("bind");
        let ring_path = dir.join("simee/frames-1-0.ring");
        let sent = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        let n = sent.clone();
        // A guest drawing at 60 Hz: one frame per tick into a two-slot ring, announced on the socket.
        let server = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().expect("accept");
            let layout = ring::Layout::new(2, 8);
            let file = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(true).open(&ring_path).expect("ring");
            file.set_len(layout.file_len()).expect("len");
            file.write_all_at(&layout.encode(), 0).expect("header");
            let path = ring_path.to_str().expect("utf8").as_bytes();
            let mut announce = Record::Ring { path_len: path.len() as u32 }.encode().to_vec();
            announce.extend(path);
            conn.write_all(&announce).expect("ring record");
            let start = Instant::now();
            for frame in 1..=FRAMES {
                let slot_n = (frame % 2) as u32;
                let slot = ring::Slot { seq: 2 * frame, frame, width: 2, height: 1, device_width: 4, device_height: 2, len: 8 };
                file.write_all_at(&slot.encode(), layout.slot_header_offset(slot_n)).expect("slot");
                file.write_all_at(&[(frame as u32).to_le_bytes(); 2].concat(), layout.slot_data_offset(slot_n)).expect("pixels");
                let msg = Record::Shared { header: FrameHeader::new(2, 1, 4, 2, frame).expect("size"), slot: slot_n }.encode();
                conn.write_all(&msg).expect("announce");
                n.store(frame, Ordering::Relaxed);
                std::thread::sleep((start + TICK * frame as u32).saturating_duration_since(Instant::now()));
            }
            // Holds the connection open: the reader waits for the next frame, it doesn't see EOF.
            std::thread::sleep(Duration::from_millis(300));
        });

        let mut rt = window(
            |s| {
                crate::sidebar::scene(s, crate::sidebar::PaneId::Logs, true, true);
                s.prefs.current.frame_rate = true;
            },
            (1340.0, 900.0),
        );
        rt.update(|s, _| {
            let console = crate::work::Worker::start(
                "test-console",
                crate::android::lookup(sim_android::Android::default(), "pixel_9".into()),
                s.outbox.clone(),
            );
            s.offline = false;
            s.offline_screen = false;
            s.visible = true;
            s.screen = Some(crate::android::Screen::connect("pixel_9", dir.clone(), 1080, console).expect("connect"));
        });
        let start = Instant::now();
        for i in 1..=FRAMES {
            // The guest's `logCompositionFallback`: a new line with every frame.
            rt.state.debug.log_view.logs.push(format!(
                "12-07 10:00:{:02}.{:03} 1 1 D RanchuHwc: logCompositionFallback frame {i}",
                i / 60,
                i % 60 * 16
            ));
            rt.frame(1.0 / 60.0);
            std::thread::sleep((start + TICK * i as u32).saturating_duration_since(Instant::now()));
        }
        assert!(rt.state.debug.log_view.logs.len() > 100, "the pane kept taking lines: {}", rt.state.debug.log_view.logs.len());
        let sc = rt.state.screen.as_ref().expect("the screen");
        let t = Instant::now();
        while sc.frames_read() < FRAMES && t.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(sent.load(Ordering::Relaxed), FRAMES, "the guest sent them all");
        assert_eq!((sc.frames_read(), sc.frames_lost()), (FRAMES, (0, 0)), "the view took every frame, none superseded or torn");
        server.join().expect("server");
        drop(rt);
        let _ = std::fs::remove_dir_all(dir);
    }
}
