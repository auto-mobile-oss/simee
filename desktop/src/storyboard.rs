//! The sidebar's Storyboard pane (#2161): a timeline script (`scene_play`'s JSON, #254) previewed
//! on the recordings timeline's widget ([`crate::timeline::view_named`]), with play and scrub.
//! The script file stays the source of truth (an agent edits it); the pane only shows it.
//!
//! - **Lanes.** Each step is a bar from its start to its end on the lane of what it changes:
//!   Camera (the view, `yaw`, `pitch`, `zoom`, pan, lens and focus), Device (`flip`, `spin`,
//!   `hinge`), Look (`studio`, `environment`, `finish`) and Pauses (`wait_ms`). A step that
//!   changes several things is a bar on each of their lanes. The lanes are the recording
//!   timeline's own widget, so a ruler press scrubs and the wheel zooms the same way; its
//!   input, device, app and marker lanes carry these four, and the rest are left out
//!   ([`lane_data`]).
//! - **The scene at a time.** The playhead's time is put on the 3D view: [`pose_at`] applies the
//!   plan's calls at their times to `sim_body::scene::record::Track`, the sampler a take renders
//!   by, so a scrub shows the camera, the device's turn and the studio light a take would draw
//!   there. A hinge step is on its lane but not drawn: the window's hinge is the device's own.
//! - **Play** moves the playhead on the window's clock at the script's speed and stops at its end.
//! - **Reload.** The file's size and time are looked at every [`WATCH_S`] seconds while the pane
//!   shows, and a changed file is read again, keeping the playhead where it was. A script that
//!   doesn't parse (an edit half done) is named in the pane and the last good one stays.
//! - **Set camera from the view.** For the step under the playhead, writes the 3D view's yaw,
//!   pitch, zoom and pan into the file (the step's `view` preset, which they would override, is
//!   dropped) and the reload shows it.
//!
//! The pane previews with a device standing in for the selected one (steps for a device name
//! one, or take the script's), so what it draws doesn't depend on which device is on screen.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use rune::tok::{Theme, radius, type_};
use rune::{El, Key, KeyEvent, TextEdit, Tx, col, row, text};
use serde_json::{Map, Value, json};
use sim_body::scene::record::{Pose, Track as Sampler};
use sim_body::scene::timeline::{self, Plan, SCENE_SET};
use sim_body::scene::{CameraPose, Scene};
use sim_recording::recording::events::Event;
use sim_recording::timeline::lanes::{self, Data};
use sim_recording::timeline::{Cursor, Track};

use crate::State as Window;
use crate::icons;
use crate::scene::{follow, script};
use crate::sidebar::PaneId;
use crate::timeline::{self as widget, Hooks, Names, Timeline};

/// Seconds between looks at the script's file while the pane shows.
pub const WATCH_S: f64 = 0.5;

/// The device a plan is made for: a script's steps for a device name it, the rest are for this.
const DEVICE: &str = "selected";

/// The lanes, top to bottom: the recording timeline's tracks that carry them.
pub const CAMERA: Track = Track::Input;
pub const DEVICE_LANE: Track = Track::Device;
pub const LOOK: Track = Track::App;
pub const PAUSES: Track = Track::Markers;
const SHOWN: [Track; 4] = [CAMERA, DEVICE_LANE, LOOK, PAUSES];

/// What a lane is called here.
pub fn lane_name(track: Track) -> &'static str {
    match track {
        CAMERA => "Camera",
        DEVICE_LANE => "Device",
        LOOK => "Look",
        PAUSES => "Pauses",
        other => lanes::label(other),
    }
}

/// The `scene_set` parameters that move the camera, and those that turn or fold the device.
const CAMERA_KEYS: [&str; 12] =
    ["reset", "view", "yaw", "pitch", "zoom", "pan_x", "pan_y", "one_to_one", "lens_mm", "focus", "focus_mm", "f_number"];
const DEVICE_KEYS: [&str; 3] = ["flip", "spin", "hinge"];

/// The tracks the lanes leave out of the widget.
fn hidden() -> Vec<Track> {
    Track::ALL.into_iter().filter(|t| !SHOWN.contains(t)).collect()
}

// ----- pure: steps to lanes, a time to a scene ---------------------------------------------------

fn ns(ms: u64) -> i64 {
    i64::try_from(ms.saturating_mul(1_000_000)).unwrap_or(i64::MAX)
}

/// The keys of `params` among `keys`, as the args of a step's bar.
fn pick(params: &Value, keys: &[&str]) -> Map<String, Value> {
    keys.iter().filter_map(|k| params.get(*k).map(|v| ((*k).to_owned(), v.clone()))).collect()
}

/// `plan`'s steps as the lanes' rows: one bar per lane a step changes, over the step's span; a
/// step that changes nothing is a bar on the Pauses lane. `environment` and `finish` calls are
/// instants on Look.
pub fn lane_data(plan: &Plan) -> Data {
    let mut data = Data::default();
    let mut put = |track: &str, step: usize, span: (u64, u64), dur: bool, args: Map<String, Value>| {
        let (t0, t1) = span;
        data.push_event(&Event {
            t: ns(t0),
            d_ns: dur.then(|| ns(t1 - t0)),
            track: track.into(),
            kind: format!("step {}", step + 1),
            src: "storyboard".into(),
            args: Value::Object(args),
            ok: None,
        });
    };
    for (step, &span) in plan.spans.iter().enumerate() {
        let mut any = false;
        for a in plan.actions.iter().filter(|a| a.step == step) {
            any = true;
            match a.method {
                SCENE_SET => {
                    for (track, keys, lane) in
                        [("input", &CAMERA_KEYS[..], CAMERA), ("device", &DEVICE_KEYS[..], DEVICE_LANE), ("app", &["studio"][..], LOOK)]
                    {
                        let args = pick(&a.params, keys);
                        if !args.is_empty() {
                            debug_assert!(SHOWN.contains(&lane));
                            put(track, step, span, true, args);
                        }
                    }
                }
                method => {
                    let key = if method == timeline::ENVIRONMENT { "environment" } else { "finish" };
                    let what = a.params.get("name").or_else(|| a.params.get("finish")).cloned().unwrap_or(Value::Null);
                    put("app", step, span, false, Map::from_iter([(key.to_owned(), what)]));
                }
            }
        }
        if !any {
            put("marker", step, span, true, Map::from_iter([("label".to_owned(), json!(format!("step {}: pause", step + 1)))]));
        }
    }
    data.finish();
    data
}

/// The step the playhead is in: the last one to have started by `t_ms` (the one it is in, or the
/// one it last left), none before the first starts.
pub fn step_at(spans: &[(u64, u64)], t_ms: u64) -> Option<usize> {
    spans.iter().enumerate().filter(|(_, (start, _))| *start <= t_ms).max_by_key(|(i, (start, _))| (*start, *i)).map(|(i, _)| i)
}

/// What the scene draws at `t_ms` into the plan: its `scene_set` calls up to then applied at their
/// times to the sampler a take renders by. The calls for the API (`environment`, `finish`) have no
/// pose.
pub fn pose_at(plan: &Plan, t_ms: u64) -> Result<Pose, String> {
    let mut track = Sampler::new(Scene::default(), DEVICE, None);
    for a in plan.actions.iter().take_while(|a| a.at_ms <= t_ms).filter(|a| a.method == SCENE_SET) {
        track.apply(&script::edit_of(&a.params), a.at_ms as f64 / 1000.0, None).map_err(|e| format!("step {}: {e}", a.step + 1))?;
    }
    Ok(track.pose(t_ms as f64 / 1000.0, None))
}

/// `text` with step `step` (0-based) given `pose`'s camera: its `yaw`, `pitch`, `zoom` and pan,
/// and no `view` preset. The script's other steps and keys stay as they were; the file comes back
/// as pretty JSON.
pub fn set_camera(text: &str, step: usize, pose: &CameraPose) -> Result<String, String> {
    let mut doc: Value = serde_json::from_str(text).map_err(|e| format!("not JSON: {e}"))?;
    let steps = match &mut doc {
        Value::Array(a) => a,
        Value::Object(o) => o.get_mut("steps").and_then(Value::as_array_mut).ok_or("the script has no `steps`")?,
        _ => return Err("the script is neither a list of steps nor an object with `steps`".into()),
    };
    let n = steps.len();
    let Some(Value::Object(s)) = steps.get_mut(step) else { return Err(format!("no step {} (the script has {n})", step + 1)) };
    if s.contains_key("wait_ms") {
        return Err(format!("step {} is a pause: it takes no change", step + 1));
    }
    let round = |v: f32| json!((f64::from(v) * 100.0).round() / 100.0);
    s.remove("view");
    for (key, v) in [("yaw", pose.yaw), ("pitch", pose.pitch), ("zoom", pose.zoom), ("pan_x", pose.pan[0]), ("pan_y", pose.pan[1])] {
        s.insert(key.into(), round(v));
    }
    let mut out = serde_json::to_string_pretty(&doc).map_err(|e| e.to_string())?;
    out.push('\n');
    Ok(out)
}

/// `a.b s` for a time in milliseconds.
pub fn seconds(ms: u64) -> String {
    format!("{}.{} s", ms / 1000, ms % 1000 / 100)
}

// ----- state -------------------------------------------------------------------------------------

/// A script loaded: its plan and the widget's timeline and playhead over it.
pub struct Doc {
    pub plan: Plan,
    pub timeline: Timeline,
    pub cursor: Cursor,
}

/// A script as it was written, by the number of its load.
#[derive(Clone, Debug, PartialEq)]
pub struct Source {
    pub load: u64,
    pub script: Value,
}

/// The script in the pane, while it is the one on screen: what moves the camera of a recording that plays in 3D.
pub fn for_recording(s: &Window) -> Option<Arc<Source>> {
    s.storyboard.source.clone().filter(|_| crate::sidebar::on_screen(s) == Some(PaneId::Storyboard))
}

/// The pane's own state: the file it follows and what it has loaded from it.
#[derive(Default)]
pub struct State {
    /// The path field.
    pub path: TextEdit,
    file: Option<PathBuf>,
    /// The file's size and time when last read.
    stamp: Option<(u64, SystemTime)>,
    checked: Option<f64>,
    /// How many times a script has been put in, so a new one's lanes don't reuse the last one's memo.
    loads: u64,
    pub doc: Option<Doc>,
    /// The script of `doc` as it was written, and which load it was: a recording's camera plays it (#6297).
    source: Option<Arc<Source>>,
    /// Why the file isn't (or no longer) read, or what the last write did.
    pub error: Option<String>,
    pub note: Option<String>,
    played_at: Option<f64>,
    /// The load and playhead last put on the 3D view.
    shown: Option<(u64, u64)>,
}

fn stamp_of(path: &Path) -> Result<(u64, SystemTime), String> {
    let m = std::fs::metadata(path).map_err(|e| format!("Can't read {}: {e}", path.display()))?;
    Ok((m.len(), m.modified().unwrap_or(SystemTime::UNIX_EPOCH)))
}

impl State {
    /// Follows the script in `path`: reads it now and again when it changes.
    pub fn open(&mut self, path: &Path) {
        self.file = Some(path.to_owned());
        self.stamp = None;
        self.reload();
    }

    /// Reads the file again. A script that doesn't plan leaves the last good one in place.
    pub fn reload(&mut self) {
        let Some(path) = self.file.clone() else { return };
        let read = stamp_of(&path).and_then(|stamp| {
            let text = std::fs::read_to_string(&path).map_err(|e| format!("Can't read {}: {e}", path.display()))?;
            Ok((stamp, text))
        });
        match read {
            Ok((stamp, text)) => {
                self.stamp = Some(stamp);
                self.put(&text);
            }
            Err(e) => self.error = Some(e),
        }
    }

    /// Puts script `text` in, keeping the playhead and the widget's width.
    pub fn put(&mut self, text: &str) {
        match script::load(text).and_then(|s| timeline::plan(&s, Some(DEVICE))) {
            Ok(plan) => {
                self.loads += 1;
                let total = plan.total_ms.saturating_mul(1_000_000);
                let (t, playing, width) =
                    self.doc.as_ref().map_or((0, false, 600.0), |d| (d.cursor.t_ns, d.cursor.playing, d.timeline.view.width()));
                let mut timeline = Timeline::new(&format!("storyboard:{}", self.loads), total, lane_data(&plan), width);
                timeline.view.set_width(width);
                let mut cursor = Cursor::new(total);
                cursor.seek(t);
                cursor.playing = playing && cursor.t_ns < total;
                self.doc = Some(Doc { plan, timeline, cursor });
                self.source = serde_json::from_str(text).ok().map(|script| Arc::new(Source { load: self.loads, script }));
                self.error = None;
            }
            Err(e) => self.error = Some(e),
        }
    }

    /// The step under the playhead.
    pub fn step(&self) -> Option<usize> {
        let d = self.doc.as_ref()?;
        step_at(&d.plan.spans, d.cursor.t_ns / 1_000_000)
    }

    /// Moves the playhead to the `by`th step start after (or, negative, before) where it is,
    /// staying at the last or first start at the ends. Steps that start together are one stop.
    pub fn step_by(&mut self, by: isize) {
        let Some(d) = self.doc.as_mut() else { return };
        let now = d.cursor.t_ns / 1_000_000;
        let mut starts: Vec<u64> = d.plan.spans.iter().map(|s| s.0).collect();
        starts.sort_unstable();
        starts.dedup();
        let n = by.unsigned_abs().saturating_sub(1);
        let to = if by > 0 {
            starts.iter().filter(|&&t| t > now).nth(n).or(starts.last())
        } else {
            starts.iter().rev().filter(|&&t| t < now).nth(n).or(starts.first())
        };
        if let Some(&start) = to {
            d.cursor.seek(start.saturating_mul(1_000_000));
            d.cursor.pause();
        }
    }

    /// A look at the file, when [`WATCH_S`] has passed: whether the pane changed.
    fn watch(&mut self, t: f64) -> bool {
        if self.checked.is_some_and(|c| t - c < WATCH_S) {
            return false;
        }
        self.checked = Some(t);
        let Some(path) = self.file.clone() else { return false };
        match stamp_of(&path) {
            Ok(stamp) if self.stamp != Some(stamp) => {
                self.reload();
                true
            }
            Ok(_) => false,
            Err(e) => {
                let changed = self.error.as_ref() != Some(&e);
                self.error = Some(e);
                changed
            }
        }
    }

    /// Writes the step under the playhead's camera into the file from `pose`.
    pub fn set_camera(&mut self, pose: &CameraPose) {
        let (Some(path), Some(step)) = (self.file.clone(), self.step()) else {
            self.note = Some("Open a script file first".into());
            return;
        };
        let done = std::fs::read_to_string(&path)
            .map_err(|e| format!("Can't read {}: {e}", path.display()))
            .and_then(|text| set_camera(&text, step, pose))
            .and_then(|out| std::fs::write(&path, out).map_err(|e| format!("Can't write {}: {e}", path.display())));
        match done {
            Ok(()) => {
                self.note = Some(format!("Step {}: camera set from the view", step + 1));
                self.reload();
            }
            Err(e) => self.note = Some(e),
        }
    }
}

/// Settles `view` on `pose`: the camera, the device's turn and the studio light, where a take
/// would draw them.
fn put_on_view(view: &mut crate::scene::View, pose: &Pose) {
    use sim_body::scene::motion::Motion;
    view.camera = Motion::still(pose.camera);
    view.flip = Motion::still(pose.turn.flip);
    view.spin = Motion::still(pose.turn.spin);
    view.studio = Motion::still(pose.studio);
    crate::scene::environment::ask_frame();
}

/// Puts the scene at the playhead on the 3D view when the playhead or the script moved since it
/// was last put there: whether it did.
pub fn sync_view(s: &mut Window) -> bool {
    let Some(d) = &s.storyboard.doc else { return false };
    let key = (s.storyboard.loads, d.cursor.t_ns);
    if s.storyboard.shown == Some(key) {
        return false;
    }
    s.storyboard.shown = Some(key);
    match pose_at(&d.plan, d.cursor.t_ns / 1_000_000) {
        Ok(pose) => {
            put_on_view(&mut s.scene.view3d.view, &pose);
            true
        }
        Err(e) => {
            s.storyboard.error = Some(e);
            false
        }
    }
}

/// The pane's tick at window clock `t`: while it shows, the file is watched and a playing
/// playhead moves; the scene at the playhead goes on the 3D view. True when it must redraw.
pub fn poll(s: &mut Window, t: f64, tx: &mut Tx) -> bool {
    if crate::sidebar::loading(s) != Some(PaneId::Storyboard) {
        s.storyboard.played_at = None;
        if let Some(d) = s.storyboard.doc.as_mut() {
            d.cursor.pause();
        }
        return false;
    }
    let mut changed = s.storyboard.watch(t);
    let sb = &mut s.storyboard;
    let before = sb.played_at.take();
    let mut playing = false;
    if let Some(d) = sb.doc.as_mut().filter(|d| d.cursor.playing) {
        if let Some(b) = before {
            changed |= d.cursor.advance(((t - b).max(0.0) * 1e9).round() as u64);
        }
        sb.played_at = Some(t);
        playing = d.cursor.playing;
    }
    changed |= sync_view(s);
    tx.wake_after(Duration::from_secs_f64(if playing { 1.0 / 60.0 } else { WATCH_S }));
    changed
}

// ----- view --------------------------------------------------------------------------------------

fn window_at(s: &mut Window) -> Option<(&mut Timeline, &mut Cursor)> {
    let d = s.storyboard.doc.as_mut()?;
    Some((&mut d.timeline, &mut d.cursor))
}

fn no_hide(_: &mut Window, _: Track, _: bool) {}

fn no_open(_: &mut Window, _: &str) {}

/// The widget's host here: the pane's own timeline and playhead, no lane to hide, no record to open.
const HOOKS: Hooks<Window> = Hooks { at: window_at, hide: no_hide, open: no_open };

fn button(key: &str, glyph: &'static rune::Icon, label: &str, show: bool, t: Theme, on: impl Fn(&mut Window) + 'static) -> El {
    crate::debug::icon_button(key, glyph, label, show, t, on)
}

fn clock(ns: u64) -> String {
    seconds(ns / 1_000_000)
}

fn path_key(s: &mut Window, k: &KeyEvent, _: &mut Tx) -> bool {
    if k.key != Key::Enter {
        return false;
    }
    open_field(s);
    true
}

fn open_field(s: &mut Window) {
    let path = s.storyboard.path.text.trim().to_owned();
    if !path.is_empty() {
        s.storyboard.open(Path::new(&path));
    }
}

/// The pane's body in the main window.
pub fn body(s: &Window, t: Theme) -> El {
    if let Some(why) = crate::sidebar::why_empty(s, PaneId::Storyboard) {
        return crate::sidebar::no_device_for(s, PaneId::Storyboard, &why, t);
    }
    let sb = &s.storyboard;
    let mut c = col().key("panel-storyboard").w_full().gap(8.0).child(crate::sidebar::header(PaneId::Storyboard, Vec::new(), t)).child(
        row()
            .w_full()
            .gap(6.0)
            .center_y()
            .child(
                rune::text_input(&sb.path, type_::MONO_CAPTION)
                    .key("storyboard-path")
                    .label("Script file")
                    .placeholder("A timeline script (.json)", t.text_secondary)
                    .single_line()
                    .color(t.text)
                    .grow(1.0)
                    .min_w(0.0)
                    .h(24.0)
                    .px(4.0)
                    .radius(radius::SM)
                    .fill(t.control_off)
                    .on_edit(|s: &mut Window| &mut s.storyboard.path)
                    .on_input_key(path_key),
            )
            .child(button("storyboard-open", &icons::FOLDER, "Open the script", false, t, open_field)),
    );
    if let Some(e) = &sb.error {
        c = c.child(text(e.clone()).key("storyboard-error").font(type_::LABEL).color(t.text_secondary).wrap());
    }
    let Some(d) = &sb.doc else {
        return c.child(
            text("Name a script file to preview its steps as lanes. The file stays the source: edit it and the pane follows.".to_owned())
                .key("storyboard-empty")
                .font(type_::BODY)
                .color(t.text_secondary)
                .wrap(),
        );
    };
    let step = sb.step();
    let playing = d.cursor.playing;
    let (glyph, word) = if playing { (&icons::PAUSE, "Pause") } else { (&icons::PLAY, "Play") };
    let title = format!("{} · {} steps · {}", d.plan.name, d.plan.steps, seconds(d.plan.total_ms));
    c = c.child(text(title).key("storyboard-title").font(type_::LABEL).color(t.text_secondary).wrap()).child(
        row()
            .key("storyboard-transport")
            .w_full()
            .gap(6.0)
            .center_y()
            .child(button("storyboard-play", glyph, word, false, t, |s: &mut Window| {
                if let Some(d) = s.storyboard.doc.as_mut() {
                    d.cursor.toggle();
                }
            }))
            .child(button("storyboard-prev", &icons::CHEVRON_LEFT, "Previous step", false, t, |s: &mut Window| s.storyboard.step_by(-1)))
            .child(button("storyboard-next", &icons::CHEVRON_RIGHT, "Next step", false, t, |s: &mut Window| s.storyboard.step_by(1)))
            .child(
                text(format!("{} / {}", clock(d.cursor.t_ns), clock(d.cursor.duration_ns())))
                    .key("storyboard-time")
                    .font(type_::MONO_CAPTION)
                    .color(t.text_secondary)
                    .grow(1.0),
            ),
    );
    c = c.child(widget::view_named(&d.timeline, &d.cursor, &hidden(), t, s.dark, HOOKS, Names { label: lane_name, chips: false }));
    if let Some(i) = step {
        let (a, b) = d.plan.spans[i];
        let what: Vec<String> = d
            .plan
            .actions
            .iter()
            .filter(|a| a.step == i)
            .map(|a| match a.method {
                SCENE_SET => pick(&a.params, &[&CAMERA_KEYS[..], &DEVICE_KEYS[..], &["studio"]].concat())
                    .iter()
                    .map(|(k, v)| format!("{k} {}", v.as_str().map_or_else(|| v.to_string(), str::to_owned)))
                    .collect::<Vec<_>>()
                    .join(", "),
                m => m.to_owned(),
            })
            .collect();
        let what = if what.is_empty() { "a pause".to_owned() } else { what.join("; ") };
        c = c
            .child(
                text(format!("Step {} of {} · {}–{} · {what}", i + 1, d.plan.steps, seconds(a), seconds(b)))
                    .key("storyboard-step")
                    .font(type_::LABEL)
                    .color(t.text)
                    .wrap(),
            )
            .child(row().w_full().gap(6.0).child(button(
                "storyboard-set-camera",
                &icons::CAMERA,
                &format!("Set step {}'s camera from the view", i + 1),
                true,
                t,
                |s: &mut Window| {
                    let pose = follow::pose_of(s.scene.view3d.view.camera.target());
                    s.storyboard.set_camera(&pose);
                },
            )));
    }
    if let Some(n) = &sb.note {
        c = c.child(text(n.clone()).key("storyboard-note").font(type_::LABEL).color(t.text_secondary).wrap());
    }
    if !s.scene.view3d.on {
        c = c.child(
            text(format!("The 3D view is off: turn it on ({}) to see the scene at the playhead.", crate::shortcut_label::VIEW3D.label()))
                .key("storyboard-3d-off")
                .font(type_::LABEL)
                .color(t.text_secondary)
                .wrap(),
        );
    }
    c
}

// ----- scenes ------------------------------------------------------------------------------------

/// A tour of a phone: the camera, a flip with the light changing under it, a pause, a last move.
pub const DEMO: &str = r#"{"name": "tour", "steps": [
    {"view": "front", "duration_ms": 800},
    {"yaw": 70, "pitch": 15, "zoom": 0.5, "duration_ms": 1200},
    {"flip": true, "duration_ms": 1000, "with_previous": true},
    {"studio": {"key": 3, "rim": 2}, "duration_ms": 800},
    {"wait_ms": 500},
    {"view": "three_quarter", "flip": false, "duration_ms": 1500}
]}"#;

/// The pane's demo: [`DEMO`] loaded, the playhead at the start.
pub fn demo(s: &mut Window) {
    s.storyboard.put(DEMO);
}

/// `storyboard-scrub`: the tour with the playhead in the flip and the 3D view showing that time.
pub fn scrub_scene(s: &mut Window) {
    crate::sidebar::scene(s, PaneId::Storyboard, false, true);
    if let Some(d) = s.storyboard.doc.as_mut() {
        d.cursor.seek(1_600_000_000);
    }
    sync_view(s);
}

/// The Storyboard's headless scenes (#2161).
pub static SCENES: &[crate::Scene] = &[("storyboard-scrub", scrub_scene)];

#[cfg(test)]
mod tests;
