//! `--scene-script FILE` (#2153): a `scene_play` script (the same JSON, planned by
//! `sim_core::scene::timeline`) played in a headless run on Rune's capture clock, so `--video`,
//! `--out` and `--snap --at` render a timeline frame-exact and the same script renders the same
//! frames every time.
//!
//! Each planned call lands at its own time on the capture clock, not at the poll that first sees
//! it: the change sets off from `start + at_ms` ([`follow::apply`] and the hinge's track read any
//! time), so the frames don't depend on the frame rate. The script plays into a scene of its own
//! (no API socket, no device): the camera and the selected device's turn ease as the window
//! follows a client's `scene_set`, and a `hinge` step moves the drawn hinge of the selected
//! foldable on its own profile, the way the window's slider does. While it plays, the environment's
//! motion is drawn at the capture clock's time and its quality is pinned (the settings' own, else
//! high), and its HUD holds one line: nothing drawn reads the wall clock or the frame times.

use std::sync::Mutex;
use std::time::Duration;

use rune::Tx;
use serde_json::Value;
use sim_core::scene::timeline::{self, Plan, Script};
use sim_core::scene::{Edit, Scene, View as Named};

use super::follow;
use crate::State;

/// The flag, and its file after it (or after `=`).
pub const FLAG: &str = "--scene-script";

/// Rune's flags that make a capture: a script plays only into one.
const CAPTURES: [&str; 4] = ["--video", "--out", "--snap", "--frames"];

/// What the HUD says while a script plays, instead of the frame times.
pub const HUD_LINE: &str = "scripted capture · motion and quality pinned";

/// The script `main` read, until the first poll starts it.
static PENDING: Mutex<Option<Script>> = Mutex::new(None);

/// The flag's file in `argv`: none without the flag, an error for a flag with no file.
pub fn path_in(argv: &[String]) -> Result<Option<String>, String> {
    for (i, a) in argv.iter().enumerate() {
        if a == FLAG {
            return argv.get(i + 1).filter(|v| !v.starts_with("--")).cloned().map(Some).ok_or_else(|| format!("{FLAG} needs a file"));
        }
        if let Some(v) = a.strip_prefix(FLAG).and_then(|r| r.strip_prefix('=')) {
            return if v.is_empty() { Err(format!("{FLAG} needs a file")) } else { Ok(Some(v.to_owned())) };
        }
    }
    Ok(None)
}

/// `argv` for Rune: without the flag and its file, and with `--duration` the script's length
/// (`total_ms`) when the run gives neither `--duration` nor `--frames`.
pub fn rune_args(argv: Vec<String>, total_ms: u64) -> Vec<String> {
    let mut out = Vec::with_capacity(argv.len() + 2);
    let mut it = argv.into_iter();
    while let Some(a) = it.next() {
        if a == FLAG {
            it.next();
            continue;
        }
        if a.strip_prefix(FLAG).is_some_and(|r| r.starts_with('=')) {
            continue;
        }
        out.push(a);
    }
    if !out.iter().any(|a| a == "--duration" || a == "--frames") {
        out.push("--duration".into());
        out.push(format!("{}", total_ms as f64 / 1000.0));
    }
    out
}

/// Whether `argv` asks Rune for a capture the script can play into.
pub fn captures(argv: &[String]) -> bool {
    argv.iter().any(|a| CAPTURES.contains(&a.as_str()))
}

/// Parses `text` as a script and checks every step (a stand-in device for steps that need one;
/// the scene's selected device plays them). The script and how long it runs, milliseconds.
pub fn load(text: &str) -> Result<(Script, u64), String> {
    let v: Value = serde_json::from_str(text).map_err(|e| format!("script: not JSON: {e}"))?;
    let script = timeline::parse(&v)?;
    let plan = timeline::plan(&script, Some("selected"))?;
    Ok((script, plan.total_ms))
}

/// Hands the script to the first poll.
pub fn set_pending(script: Script) {
    *PENDING.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(script);
}

fn take_pending() -> Option<Script> {
    PENDING.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take()
}

/// A script playing: its plan on the capture clock from `start`, and the scene it has made.
#[derive(Debug)]
pub struct Run {
    plan: Plan,
    /// The capture clock's time the script started at, seconds.
    start: f64,
    /// The next planned call.
    next: usize,
    scene: Scene,
    /// A hinge angle and its time, until the selected foldable's track is there to take it.
    hinge: Option<(f32, f64)>,
}

/// One planned call due: the scene after it and the time it lands at.
#[derive(Clone, Debug, PartialEq)]
pub struct Due {
    pub at: f64,
    pub scene: Scene,
    /// The selected device's hinge, when the call set one.
    pub hinge: Option<f32>,
}

impl Run {
    /// `script` planned for `device` (the scene's selected one), starting at clock `start`.
    pub fn new(script: &Script, device: Option<&str>, start: f64) -> Result<Run, String> {
        Ok(Run { plan: timeline::plan(script, device)?, start, next: 0, scene: Scene::default(), hinge: None })
    }

    /// The calls due by clock `now`, in order, each applied to the run's scene.
    pub fn due(&mut self, now: f64, device: Option<&str>) -> Result<Vec<Due>, String> {
        let mut out = Vec::new();
        while let Some(a) = self.plan.actions.get(self.next) {
            let at = self.start + a.at_ms as f64 / 1000.0;
            if at > now {
                break;
            }
            let e = edit_of(&a.params);
            self.scene.apply(&e).map_err(|m| format!("step {}: {m}", a.step + 1))?;
            let hinge = e.hinge.filter(|_| e.device.is_some() && e.device.as_deref() == device);
            out.push(Due { at, scene: self.scene.clone(), hinge });
            self.next += 1;
        }
        Ok(out)
    }

    /// When the next call lands, if one is left.
    pub fn next_at(&self) -> Option<f64> {
        self.plan.actions.get(self.next).map(|a| self.start + a.at_ms as f64 / 1000.0)
    }

    /// Seconds of the script at clock `now` (0 before it starts).
    pub fn seconds(&self, now: f64) -> f32 {
        (now - self.start).max(0.0) as f32
    }
}

/// A planned call's `scene_set` parameters as the scene's edit (the plan checked them).
fn edit_of(p: &Value) -> Edit {
    let num = |k: &str| p.get(k).and_then(Value::as_f64).map(|v| v as f32);
    Edit {
        reset: p.get("reset").and_then(Value::as_bool).unwrap_or(false),
        view: p.get("view").and_then(Value::as_str).and_then(Named::parse),
        yaw: num("yaw"),
        pitch: num("pitch"),
        zoom: num("zoom"),
        pan_x: num("pan_x"),
        pan_y: num("pan_y"),
        one_to_one: num("one_to_one"),
        device: p.get("device").and_then(Value::as_str).map(str::to_owned),
        flip: p.get("flip").and_then(Value::as_bool),
        spin: p.get("spin").and_then(Value::as_i64),
        hinge: num("hinge"),
        duration_ms: p.get("duration_ms").and_then(Value::as_u64).map(|d| u32::try_from(d).unwrap_or(u32::MAX)),
    }
}

/// `poll` at capture clock `t`, before the view steps: starts the pending script at the first
/// poll, then lands every call due by `t` at its own time. True when the frame must draw. A script
/// the scene can't play (a `flip` with no device selected) ends the run with exit status 2.
pub fn poll(s: &mut State, t: f64, tx: &mut Tx) -> bool {
    if s.scene.script.is_none() {
        let Some(script) = take_pending() else { return false };
        match Run::new(&script, s.selected.as_deref(), t) {
            Ok(run) => s.scene.script = Some(run),
            Err(e) => fail(&e),
        }
    }
    let device = s.selected.clone();
    let Some(run) = s.scene.script.as_mut() else { return false };
    let due = run.due(t, device.as_deref()).unwrap_or_else(|e| fail(&e));
    let next = run.next_at();
    let mut changed = false;
    for d in due {
        follow::apply(&mut s.scene.view3d.view, &d.scene, device.as_deref(), d.at);
        if let Some(h) = d.hinge
            && let Some(run) = s.scene.script.as_mut()
        {
            run.hinge = Some((h, d.at));
        }
        changed = true;
    }
    // The selected foldable's track is made by the hinge's poll: a hinge set before it waits.
    if s.scene.hinge.track.is_some()
        && let Some((angle, at)) = s.scene.script.as_mut().and_then(|r| r.hinge.take())
    {
        super::set_hinge(s, angle, at);
        changed = true;
    }
    if changed {
        tx.wake_after(Duration::ZERO);
        super::environment::ask_frame();
    }
    if let Some(at) = next {
        tx.wake_after(Duration::from_secs_f64((at - t).max(0.0)));
    }
    changed
}

/// After the environment's poll at clock `t`: while a script plays, its motion is drawn at the
/// script's time, its quality pinned and its HUD one fixed line.
pub fn pin(s: &mut State, t: f64) {
    if let Some(seconds) = s.scene.script.as_ref().map(|r| r.seconds(t)) {
        s.scene.envfx.pin(seconds);
        if s.scene.envfx.resolved().is_some() {
            s.scene.envfx.set_hud(HUD_LINE);
        }
    }
}

fn fail(e: &str) -> ! {
    eprintln!("simee-desktop: {FLAG}: {e}");
    std::process::exit(2);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::follow::pose_of;

    fn script(text: &str) -> Script {
        load(text).expect("loads").0
    }

    const TOUR: &str = r#"{"name": "t", "steps": [
        {"view": "front", "duration_ms": 600},
        {"yaw": 80, "pitch": 20, "duration_ms": 900},
        {"flip": true, "duration_ms": 700, "with_previous": true},
        {"wait_ms": 200},
        {"view": "three_quarter", "flip": false, "duration_ms": 500}
    ]}"#;

    /// The camera and turn a run shows at each of `samples`, polling every `step` seconds.
    fn play(step: f64, samples: &[f64]) -> Vec<(sim_core::scene::CameraPose, f32)> {
        let mut run = Run::new(&script(TOUR), Some("dev"), 0.0).expect("plans");
        let mut view = crate::scene::View::new(crate::scene::Preset::ThreeQuarter);
        let mut out = Vec::new();
        let mut want = samples.iter().copied().peekable();
        for i in 0..10_000 {
            let t = f64::from(i) * step;
            for d in run.due(t, Some("dev")).expect("due") {
                follow::apply(&mut view, &d.scene, Some("dev"), d.at);
            }
            if want.peek().is_some_and(|w| (t - w).abs() < 1e-6) {
                out.push((pose_of(view.camera.at(t)), view.flip.at(t)));
                want.next();
            }
            if want.peek().is_none() {
                break;
            }
        }
        assert_eq!(out.len(), samples.len(), "every sample is a frame");
        out
    }

    /// The same script lands on the same frames twice, and at the frames two frame rates share it
    /// shows the same picture: each change sets off at its own time, not at the poll that sees it.
    #[test]
    fn a_script_plays_frame_exact_whatever_the_frame_rate() {
        let shared: Vec<f64> = (0..=24).map(|i| f64::from(i) * 0.1).collect();
        let at30: Vec<f64> = (0..=72).map(|i| f64::from(i) / 30.0).collect();
        assert_eq!(play(1.0 / 30.0, &at30), play(1.0 / 30.0, &at30), "twice");
        let at10 = play(0.1, &shared);
        let at50 = play(0.02, &shared);
        for (i, (a, b)) in at10.iter().zip(&at50).enumerate() {
            assert!((a.0.yaw - b.0.yaw).abs() < 1e-3 && (a.1 - b.1).abs() < 1e-4, "t {}: {a:?} vs {b:?}", shared[i]);
        }
        // It went somewhere: front, then yaw 80 while turning over, then back to 3/4 face up.
        let mid = at10[12];
        assert!(mid.0.yaw > 1.0 && mid.1.abs() > 0.1, "{mid:?}");
        let end = at10.last().expect("end");
        assert!((end.0.yaw - 28.0).abs() < 1e-3 && (end.1.cos() - 1.0).abs() < 1e-4, "{end:?}");
    }

    #[test]
    fn calls_land_at_their_own_time_and_say_the_next() {
        let mut run = Run::new(&script(TOUR), Some("dev"), 2.0).expect("plans");
        assert_eq!(run.next_at(), Some(2.0));
        assert!(run.due(1.9, Some("dev")).expect("due").is_empty());
        // A late poll lands everything due at its own time.
        let due = run.due(2.65, Some("dev")).expect("due");
        let at: Vec<f64> = due.iter().map(|d| d.at).collect();
        assert_eq!(at, [2.0, 2.6, 2.6]);
        // The pause follows the flip, the step before it, so the last call is at 1.5 s.
        assert_eq!(run.next_at(), Some(2.0 + 1.5));
        assert!(due[2].scene.turn("dev").flipped);
        assert!((run.seconds(1.0)).abs() < f32::EPSILON && (run.seconds(3.0) - 1.0).abs() < 1e-6);
    }

    #[test]
    fn a_hinge_is_for_the_selected_device_only() {
        let text = r#"{"steps": [{"hinge": 90, "duration_ms": 500}, {"hinge": 10, "device": "other", "duration_ms": 500}]}"#;
        let mut run = Run::new(&script(text), Some("fold"), 0.0).expect("plans");
        let due = run.due(10.0, Some("fold")).expect("due");
        assert_eq!(due.iter().map(|d| d.hinge).collect::<Vec<_>>(), [Some(90.0), None]);
    }

    #[test]
    fn the_flag_reads_its_file_and_rune_never_sees_it() {
        let argv = |v: &[&str]| v.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert_eq!(path_in(&argv(&["--scene", "demo", FLAG, "a.json"])), Ok(Some("a.json".into())));
        assert_eq!(path_in(&argv(&["--scene-script=b.json"])), Ok(Some("b.json".into())));
        assert!(path_in(&argv(&[FLAG])).is_err() && path_in(&argv(&[FLAG, "--video"])).is_err());
        assert_eq!(path_in(&argv(&["--script", "x.json"])), Ok(None));
        let out = rune_args(argv(&["--scene", "demo", FLAG, "a.json", "--video", "o.mp4"]), 2500);
        assert_eq!(out, argv(&["--scene", "demo", "--video", "o.mp4", "--duration", "2.5"]));
        let kept = rune_args(argv(&["--scene-script=a.json", "--video", "o.mp4", "--duration", "4"]), 2500);
        assert_eq!(kept, argv(&["--video", "o.mp4", "--duration", "4"]));
        assert!(captures(&argv(&["--out", "d"])) && !captures(&argv(&["--scene", "demo"])));
    }

    #[test]
    fn a_bad_script_says_what_is_wrong() {
        assert!(load("[").expect_err("not JSON").contains("not JSON"));
        assert!(load(r#"{"steps": [{"view": "top"}]}"#).expect_err("view").contains("unknown view"));
        assert!(load(r#"{"steps": [{"lens_mm": 50}]}"#).expect_err("field").contains("lens_mm"));
        // A flip needs a device: the scene's selected one, which a run without one lacks.
        assert!(Run::new(&script(r#"[{"flip": true}]"#), None, 0.0).is_err());
        assert_eq!(load(r#"[{"flip": true, "duration_ms": 1500}, {"wait_ms": 500}]"#).expect("loads").1, 2000);
    }

    /// While a script plays, the environment's motion is the script's time, its quality pinned
    /// and its HUD one line: a frame never reads the wall clock or the frame times.
    #[test]
    fn a_playing_script_pins_the_environment() {
        let mut s = crate::init();
        s.scene.envfx.fix(&sim_core::environment::Settings { name: "jogging".into(), ..Default::default() });
        s.scene.envfx.started = Some(std::time::Instant::now());
        s.scene.script = Some(Run::new(&script(TOUR), Some("dev"), 1.0).expect("plans"));
        pin(&mut s, 3.5);
        assert!((super::super::environment::elapsed(&s) - 2.5).abs() < 1e-6);
        let r = s.scene.envfx.resolved().expect("resolved");
        assert_eq!(r.quality, Some(sim_core::environment::Quality::High));
        let first = super::super::environment::draw_of(&s).expect("drawn");
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(super::super::environment::draw_of(&s).expect("drawn"), first, "the wall clock moves nothing");
    }
}
