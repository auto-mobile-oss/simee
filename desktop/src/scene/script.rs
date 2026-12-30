//! `--scene-script FILE` (#2153): a `scene_play` script (the same JSON, planned by
//! `sim_body::scene::timeline`) played in a headless run on Rune's capture clock, so `--video`,
//! `--out` and `--snap --at` render a timeline frame-exact and the same script renders the same
//! frames every time.
//!
//! Each planned call lands at its own time on the capture clock, not at the poll that first sees
//! it: the change sets off from `start + at_ms` ([`follow::apply`] and the hinge's track read any
//! time), so the frames don't depend on the frame rate. The script plays into a scene of its own
//! (no API socket, no device) that starts from the view's own pose, as a live `scene_play` starts
//! from the scene the window published: the camera and the selected device's turn ease as the
//! window follows a client's `scene_set`, and a `hinge` step moves the drawn hinge of the selected
//! foldable on its own profile, the way the window's slider does. While it plays, the environment's
//! motion is drawn at the capture clock's time and its quality is pinned (the settings' own, else
//! high), and its HUD holds one line: nothing drawn reads the wall clock or the frame times.

use std::sync::Mutex;
use std::time::Duration;

use rune::Tx;
use serde_json::Value;
use sim_body::scene::timeline::{self, Plan, Script};
use sim_body::scene::{Ease, Edit, Scene, StudioEdit, View as Named};

use super::follow;
use crate::State;

/// The flag, and its file after it (or after `=`).
pub const FLAG: &str = "--scene-script";

/// Rune's flags that make a capture: a script plays only into one.
const CAPTURES: [&str; 4] = ["--video", "--out", "--snap", "--frames"];

/// What the HUD says while a script plays, instead of the frame times.
pub const HUD_LINE: &str = "scripted capture · motion and quality pinned";

/// How far before a call's time a frame still lands it: Rune's capture clock adds `1/fps` a frame,
/// so a frame-aligned time comes a rounding error early (30 fps: frame 6 at 0.19999999999999998).
/// Rune's own script events use the same tolerance.
const EARLY: f64 = 1e-9;

/// Rune's frame rate when the run names none.
const RUNE_FPS: f64 = 60.0;

/// The plan `main` made, until the first poll starts it.
static PENDING: Mutex<Option<Plan>> = Mutex::new(None);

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

/// The value after `flag` in `argv`.
fn value_of<'a>(argv: &'a [String], flag: &str) -> Option<&'a str> {
    argv.iter().position(|a| a == flag).and_then(|i| argv.get(i + 1)).map(String::as_str)
}

/// How many frames Rune renders so the last one is at or after `total_ms` on its capture clock:
/// frame `n` is at `n / fps`, counted from `--start`'s frame.
pub fn frames_for(total_ms: u64, fps: f64, start: f64) -> usize {
    let fps = fps.max(1.0);
    let last = (total_ms as f64 * fps / 1000.0 - EARLY).ceil().max(0.0) as usize;
    last.saturating_sub((start * fps).round().max(0.0) as usize) + 1
}

/// `argv` for Rune: without the flag and its file, and with the run's length when it gives none.
/// A run with no `--frames`, no `--duration` or `--duration auto` lasts the script, its end frame
/// included (`--frames`, from `--fps` and `--start`). A run with Rune's own `--script` and no
/// length keeps Rune's rule (its `end` mark, else a second after its last event); a length the
/// run gives is kept as it is.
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
    if out.iter().any(|a| a == "--frames" || a == "--script") {
        return out;
    }
    match out.iter().position(|a| a == "--duration") {
        Some(i) if out.get(i + 1).is_some_and(|v| v == "auto") => {
            out.drain(i..i + 2);
        }
        Some(_) => return out,
        None => {}
    }
    let fps = value_of(&out, "--fps").and_then(|v| v.parse::<f64>().ok()).unwrap_or(RUNE_FPS);
    let start = value_of(&out, "--start").and_then(|v| v.parse::<f64>().ok()).unwrap_or(0.0);
    let frames = frames_for(total_ms, fps, start);
    out.push("--frames".into());
    out.push(frames.to_string());
    out
}

/// Whether `argv` asks Rune for a capture the script can play into.
pub fn captures(argv: &[String]) -> bool {
    argv.iter().any(|a| CAPTURES.contains(&a.as_str()))
}

/// Parses `text` as a script and checks every step (a stand-in device for steps that need one;
/// [`prepare`] plans it for the scene's own).
pub fn load(text: &str) -> Result<Script, String> {
    let v: Value = serde_json::from_str(text).map_err(|e| format!("script: not JSON: {e}"))?;
    let script = timeline::parse(&v)?;
    timeline::plan(&script, Some("selected"))?;
    Ok(script)
}

/// Whether some step names no device and the script none either: it turns the scene's selected
/// device, which [`prepare`] then needs.
pub fn needs_device(script: &Script) -> bool {
    timeline::plan(script, None).is_err()
}

/// `script` planned for `device` (the scene's selected one) and played through once on a scene
/// of its own, so a script the run can't play fails here, before Rune starts, and never mid-run.
pub fn prepare(script: &Script, device: Option<&str>) -> Result<Plan, String> {
    let plan = timeline::plan(script, device).map_err(|e| match device {
        None if needs_device(script) => format!("{e} (the scene selects no device: name one in the script or its steps)"),
        _ => e,
    })?;
    Run::new(plan.clone(), 0.0, Scene::default()).due(f64::INFINITY, device)?;
    Ok(plan)
}

/// Hands the plan to the first poll.
pub fn set_pending(plan: Plan) {
    *PENDING.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(plan);
}

fn take_pending() -> Option<Plan> {
    PENDING.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take()
}

/// The scene the view shows for `device`: its camera and that device's turn (where each is
/// going). A script plays from here, as a live `scene_play` does from the scene the window
/// published, so a flip-only script keeps the camera the run started with.
pub fn seed(view: &super::View, device: Option<&str>) -> Scene {
    let mut scene = Scene::default();
    // The view's own pose: finite, and its device the scene's own; a refusal keeps the default.
    if let Some(e) = follow::diff(view, &scene, device)
        && scene.apply(&e).is_err()
    {
        scene = Scene::default();
    }
    scene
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
    /// `plan` starting at clock `start` from scene `from` (the view's, [`seed`]).
    pub fn new(plan: Plan, start: f64, from: Scene) -> Run {
        Run { plan, start, next: 0, scene: from, hinge: None }
    }

    /// The calls due by clock `now` (within [`EARLY`]), in order, each applied to the run's scene.
    pub fn due(&mut self, now: f64, device: Option<&str>) -> Result<Vec<Due>, String> {
        let mut out = Vec::new();
        while let Some(a) = self.plan.actions.get(self.next) {
            let at = self.start + a.at_ms as f64 / 1000.0;
            if at > now + EARLY {
                break;
            }
            if a.method != timeline::SCENE_SET {
                return Err(format!(
                    "step {}: a headless script can't make `{}` calls (the backdrop and the case color are the API's: use `scene_play`)",
                    a.step + 1,
                    a.method
                ));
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
pub fn edit_of(p: &Value) -> Edit {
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
        lens_mm: num("lens_mm"),
        focus: sim_body::scene::parse_focus(p.get("focus").and_then(Value::as_str), p.get("focus_mm").and_then(Value::as_f64))
            .ok()
            .flatten(),
        f_number: num("f_number"),
        device: p.get("device").and_then(Value::as_str).map(str::to_owned),
        flip: p.get("flip").and_then(Value::as_bool),
        spin: p.get("spin").and_then(Value::as_i64),
        hinge: num("hinge"),
        studio: p.get("studio").and_then(|v| StudioEdit::parse(v).ok()).unwrap_or_default(),
        duration_ms: p.get("duration_ms").and_then(Value::as_u64).map(|d| u32::try_from(d).unwrap_or(u32::MAX)),
        ease: p.get("ease").and_then(Value::as_str).and_then(Ease::parse),
        // The devices and where they stand are the API's until the window draws several (#155).
        ..Edit::default()
    }
}

/// `poll` at capture clock `t`, before the view steps: starts the pending plan at the first poll
/// from the view's own pose, then lands every call due by `t` at its own time. True when the frame
/// must draw. `main` played the plan through before Rune started, so a call the scene refuses
/// here can't happen; if one did, the script would stop there and the capture carry on.
pub fn poll(s: &mut State, t: f64, tx: &mut Tx) -> bool {
    let device = s.selected.clone();
    if s.scene.script.is_none() {
        let Some(plan) = take_pending() else { return false };
        let from = seed(&s.scene.view3d.view, device.as_deref());
        s.scene.script = Some(Run::new(plan, t, from));
    }
    let Some(run) = s.scene.script.as_mut() else { return false };
    let due = match run.due(t, device.as_deref()) {
        Ok(due) => due,
        Err(e) => {
            dlog!("simee-desktop: {FLAG}: {e}; the script stops here");
            run.plan.actions.clear();
            Vec::new()
        }
    };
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::follow::pose_of;
    use crate::scene::{Preset, View};

    fn script(text: &str) -> Script {
        load(text).expect("loads")
    }

    /// `text` planned for `device`, starting at clock `start` from `view`'s pose.
    fn run(text: &str, device: Option<&str>, start: f64, view: &View) -> Run {
        Run::new(prepare(&script(text), device).expect("plans"), start, seed(view, device))
    }

    /// #2157: the studio light plays on the capture clock like the camera; the API's backdrop and
    /// case color steps are refused before Rune starts.
    #[test]
    fn a_script_moves_the_studio_light_and_refuses_the_backdrop() {
        let view = View::new(Preset::ThreeQuarter);
        let mut r = run(r#"[{"studio": {"key": 3}, "duration_ms": 1000, "ease": "linear"}]"#, None, 0.0, &view);
        let due = r.due(0.0, None).expect("due");
        let mut v = view;
        follow::apply(&mut v, &due[0].scene, None, due[0].at);
        assert_eq!(v.studio.at(0.0).key, 1.0);
        assert!((v.studio.at(0.5).key - 2.0).abs() < 1e-5);
        assert_eq!(v.studio.at(1.0).key, 3.0);
        let s = script(r#"[{"environment": {"name": "forest"}}]"#);
        let e = prepare(&s, Some("dev")).expect_err("the API's");
        assert!(e.contains("step 1") && e.contains("scene_play"), "{e}");
    }

    const TOUR: &str = r#"{"name": "t", "steps": [
        {"view": "front", "duration_ms": 600},
        {"yaw": 80, "pitch": 20, "duration_ms": 900},
        {"flip": true, "duration_ms": 700, "with_previous": true},
        {"wait_ms": 200},
        {"view": "three_quarter", "flip": false, "duration_ms": 500}
    ]}"#;

    /// The camera and turn a run shows at each of `samples`, polling every `step` seconds.
    fn play(step: f64, samples: &[f64]) -> Vec<(sim_body::scene::CameraPose, f32)> {
        let mut view = View::new(Preset::ThreeQuarter);
        let mut run = run(TOUR, Some("dev"), 0.0, &view);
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
        let mut run = run(TOUR, Some("dev"), 2.0, &View::new(Preset::ThreeQuarter));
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

    /// A flip-only script turns the body and leaves the camera where the run started it (here the
    /// front view `SIMEE_SCENE_CAMERA=front` gives), as a live `scene_play` does.
    #[test]
    fn a_script_starts_from_the_views_own_pose() {
        let mut view = View::new(Preset::Front);
        let front = pose_of(view.camera.target());
        assert_ne!(front, sim_body::scene::CameraPose::preset(Named::ThreeQuarter), "not the default");
        let mut run = run(r#"[{"flip": true, "duration_ms": 1000}]"#, Some("dev"), 0.0, &view);
        for d in run.due(0.0, Some("dev")).expect("due") {
            follow::apply(&mut view, &d.scene, Some("dev"), d.at);
        }
        assert_eq!(pose_of(view.camera.target()), front, "the camera stays");
        assert_eq!(pose_of(view.camera.at(0.5)), front, "and doesn't swing on the way");
        assert!((view.flip.target().abs() - std::f32::consts::PI).abs() < 1e-4, "{}", view.flip.target());
    }

    /// #2154: a step's `ease` reaches the capture: a linear yaw is a quarter of the way at a
    /// quarter of its time, an in-cubic one far behind.
    #[test]
    fn a_steps_ease_moves_the_capture_along_its_curve() {
        for (ease, want) in [("linear", 0.25), ("in_cubic", Ease::InCubic.apply(0.25))] {
            let mut view = View::new(Preset::Front);
            let text = format!(r#"[{{"yaw": 80, "duration_ms": 1000, "ease": "{ease}"}}]"#);
            let mut run = run(&text, Some("dev"), 0.0, &view);
            for d in run.due(0.0, Some("dev")).expect("due") {
                assert_eq!(d.scene.ease, Ease::parse(ease));
                follow::apply(&mut view, &d.scene, Some("dev"), d.at);
            }
            let yaw = pose_of(view.camera.at(0.25)).yaw;
            assert!((yaw - 80.0 * want).abs() < 1e-3, "{ease}: {yaw}");
        }
    }

    /// An instant change at a frame-aligned time lands on that frame, though Rune's clock reaches
    /// it a rounding error early (30 fps, 200 ms: frame 6 at 0.19999999999999998).
    #[test]
    fn an_instant_change_lands_on_its_own_frame() {
        let view = View::new(Preset::ThreeQuarter);
        let mut run = run(r#"[{"wait_ms": 200}, {"yaw": 45, "duration_ms": 0}]"#, Some("dev"), 0.0, &view);
        let mut t = 0.0_f64;
        let mut landed = None;
        for frame in 0..10 {
            if !run.due(t, Some("dev")).expect("due").is_empty() {
                landed = Some(frame);
                break;
            }
            t += 1.0 / 30.0;
        }
        assert_eq!(landed, Some(6));
        assert!(t < 0.2, "the clock is early: {t}");
    }

    #[test]
    fn a_hinge_is_for_the_selected_device_only() {
        let text = r#"{"steps": [{"hinge": 90, "duration_ms": 500}, {"hinge": 10, "device": "other", "duration_ms": 500}]}"#;
        let mut run = run(text, Some("fold"), 0.0, &View::new(Preset::ThreeQuarter));
        let due = run.due(10.0, Some("fold")).expect("due");
        assert_eq!(due.iter().map(|d| d.hinge).collect::<Vec<_>>(), [Some(90.0), None]);
    }

    fn argv(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn the_flag_reads_its_file_and_rune_never_sees_it() {
        assert_eq!(path_in(&argv(&["--scene", "demo", FLAG, "a.json"])), Ok(Some("a.json".into())));
        assert_eq!(path_in(&argv(&["--scene-script=b.json"])), Ok(Some("b.json".into())));
        assert!(path_in(&argv(&[FLAG])).is_err() && path_in(&argv(&[FLAG, "--video"])).is_err());
        assert_eq!(path_in(&argv(&["--script", "x.json"])), Ok(None));
        let out = rune_args(argv(&["--scene", "demo", FLAG, "a.json", "--video", "o.mp4", "--fps", "30"]), 2500);
        assert_eq!(out, argv(&["--scene", "demo", "--video", "o.mp4", "--fps", "30", "--frames", "76"]));
        assert!(captures(&argv(&["--out", "d"])) && !captures(&argv(&["--scene", "demo"])));
    }

    /// The run's last frame is at or after the script's end: Rune renders frame `n` at `n / fps`.
    #[test]
    fn the_default_length_renders_the_scripts_last_frame() {
        for (ms, fps, start) in [(2500, 30.0, 0.0), (1010, 30.0, 0.0), (1000, 60.0, 0.0), (333, 24.0, 0.0), (2500, 30.0, 0.5)] {
            let n = frames_for(ms, fps, start);
            let first = (start * fps).round();
            let last = (first + n as f64 - 1.0) / fps;
            assert!(last >= ms as f64 / 1000.0 - 1e-9, "{ms} ms at {fps}: last frame {last}");
            assert!(last - 1.0 / fps < ms as f64 / 1000.0, "{ms} ms at {fps}: one frame past at most ({last})");
        }
        assert_eq!(frames_for(2500, 30.0, 0.0), 76);
        assert_eq!(frames_for(1010, 30.0, 0.0), 32);
        // Rune's own rate when the run names none.
        assert_eq!(rune_args(argv(&["--video", "o.mp4"]), 1000), argv(&["--video", "o.mp4", "--frames", "61"]));
        assert_eq!(rune_args(argv(&["--snap", "s.png", "--fps", "30", "--start", "0.5"]), 2500).last().map(String::as_str), Some("61"));
    }

    /// `--duration auto` means the script's length; a length the run gives is its own, and Rune's
    /// own `--script` keeps Rune's rule for how long it runs.
    #[test]
    fn a_given_length_or_runes_script_wins() {
        let auto = rune_args(argv(&["--video", "o.mp4", "--duration", "auto", "--fps", "30"]), 2500);
        assert_eq!(auto, argv(&["--video", "o.mp4", "--fps", "30", "--frames", "76"]));
        let kept = rune_args(argv(&["--scene-script=a.json", "--video", "o.mp4", "--duration", "4"]), 2500);
        assert_eq!(kept, argv(&["--video", "o.mp4", "--duration", "4"]));
        let frames = argv(&["--out", "d", "--frames", "10"]);
        assert_eq!(rune_args(frames.clone(), 2500), frames);
        let rune_script = argv(&["--video", "o.mp4", "--script", "in.json"]);
        assert_eq!(rune_args(rune_script.clone(), 2500), rune_script);
        let rune_auto = argv(&["--video", "o.mp4", "--script", "in.json", "--duration", "auto"]);
        assert_eq!(rune_args(rune_auto.clone(), 2500), rune_auto);
    }

    #[test]
    fn a_bad_script_says_what_is_wrong() {
        assert!(load("[").expect_err("not JSON").contains("not JSON"));
        assert!(load(r#"{"steps": [{"view": "top"}]}"#).expect_err("view").contains("unknown view"));
        assert!(load(r#"{"steps": [{"mark": "a"}]}"#).expect_err("field").contains("mark"));
        let plan = prepare(&script(r#"[{"flip": true, "duration_ms": 1500}, {"wait_ms": 500}]"#), Some("dev")).expect("plans");
        assert_eq!(plan.total_ms, 2000);
    }

    /// A flip needs a device: the scene's selected one, which a run without one lacks. `main`
    /// asks before Rune starts, so the run ends there (exit 2) and leaves no capture behind.
    #[test]
    fn a_script_the_scene_cant_play_fails_before_the_run() {
        let flip = script(r#"[{"flip": true}]"#);
        assert!(needs_device(&flip));
        assert!(prepare(&flip, None).expect_err("no device").contains("selects no device"));
        assert!(prepare(&flip, Some("dev")).is_ok());
        let named = script(r#"{"device": "pixel_9", "steps": [{"flip": true}]}"#);
        assert!(!needs_device(&named) && prepare(&named, None).is_ok());
    }

    /// While a script plays, the environment's motion is the script's time, its quality pinned
    /// and its HUD one line: a frame never reads the wall clock or the frame times.
    #[test]
    fn a_playing_script_pins_the_environment() {
        let mut s = crate::init();
        s.scene.envfx.fix(&sim_body::environment::Settings { name: "jogging".into(), ..Default::default() });
        s.scene.envfx.started = Some(std::time::Instant::now());
        s.scene.script = Some(run(TOUR, Some("dev"), 1.0, &View::new(Preset::ThreeQuarter)));
        pin(&mut s, 3.5);
        assert!((super::super::environment::elapsed(&s) - 2.5).abs() < 1e-6);
        let r = s.scene.envfx.resolved().expect("resolved");
        assert_eq!(r.quality, Some(sim_body::environment::Quality::High));
        let first = super::super::environment::draw_of(&s).expect("drawn");
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(super::super::environment::draw_of(&s).expect("drawn"), first, "the wall clock moves nothing");
    }
}
