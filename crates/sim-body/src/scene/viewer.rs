//! Where the camera is while a recording plays in 3D: by itself (`auto`), moved by hand (`free`) or as a
//! script has it. One rig for every front end that plays a recording.
//!
//! - `auto` looks at the device from a side that follows its hinge, and frames the body as it is folded now:
//!   a function of the hinge's angle and the slot.
//! - `free` keeps the angle, zoom and pan the hand gave it, on top of the same framing.
//! - a [`Script`] is `scene_record`'s: the same format ([`super::timeline`]), read at the recording's time by the
//!   same [`Track`], so the camera is where a take of that recording has it. It isn't reframed.
//!
//! What is carried from one call of [`Viewer::at`] to the next: the mode, the hand's camera (and its way to a
//! saved view), and for [`HANDOVER`] seconds after a change of mode the pose it set off from. Once
//! [`Viewer::moving`] says no, the pose is a function of the arguments and of those alone, never of the calls
//! made before: a pause shows what a seek to the same time shows.

use std::sync::Arc;

use serde_json::Value;

use super::camera::{self, Camera, Framing, Mat4};
use super::describe;
use super::frame::{self, Placement};
use super::motion::{Ease, Lerp, Motion, mix};
use super::record::{Pose, Track};
use super::{Edit, Scene, Studio, View, timeline};
use crate::body::{Body, Bounds, HingeAxis, Mesh};

/// How much of the slot the body fills, of its nearer edge.
const FILL: f32 = 0.82;
/// How long one kind of camera takes to become another, and a saved view to come, seconds.
pub const HANDOVER: f64 = 0.6;
/// Where `auto` looks from with the hinge shut and open flat (yaw), and from how far above, degrees.
const SHUT_YAW: f32 = -24.0;
const OPEN_YAW: f32 = 20.0;
const PITCH: f32 = 10.0;

/// What [`Viewer::set`] takes.
const FIELDS: [&str; 11] = ["view", "yaw", "pitch", "zoom", "pan_x", "pan_y", "lens_mm", "focus", "focus_mm", "f_number", "duration_ms"];

/// What moves the camera.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Auto,
    Free,
    Script,
}

/// What a pose is asked for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct At {
    /// The recording's time, nanoseconds from its start: a script's clock. Whole, so a step begins on its own time.
    pub time_ns: u64,
    /// The page's own clock, seconds: the hand's and a change of mode's.
    pub now_s: f64,
    /// How the live display's picture lies on the body.
    pub live: Placement,
    /// The hinge's angle as the recording has it, degrees; none where it doesn't say.
    pub recorded: Option<f32>,
    /// The slot, in any unit.
    pub size: (f32, f32),
}

/// The camera of one player. See the module's documentation for what it carries.
pub struct Viewer {
    body: Arc<Body>,
    mesh: Arc<Mesh>,
    /// Each panel's own box, before the hinge turns it.
    panels: Vec<(usize, Bounds)>,
    /// The box of the body laid flat, which the renderers frame, by the roll and the side it is seen from.
    flat: Vec<((u32, bool), Bounds)>,
    mode: Mode,
    hand: Motion<Camera>,
    script: Option<Script>,
    /// Cameras that were asked for by their fields, until the next pose: only that knows the framing under them.
    asked: Vec<Asked>,
    /// What the framing last added to the hand's zoom, stops.
    fit_zoom: f32,
    /// The pose last answered, and the one a change of mode set off from.
    last: Option<Pose>,
    from: Option<Pose>,
    handover: Motion<f32>,
    still: bool,
}

struct Asked {
    edit: Edit,
    since: f64,
    /// The camera that a script had: what is left out stays as that has it, which knows of no framing.
    script: Option<Camera>,
}

fn degrees(yaw: f32, pitch: f32) -> Camera {
    Camera { yaw: yaw.to_radians(), pitch: pitch.to_radians(), ..Camera::default() }
}

impl Viewer {
    /// The camera of `body` meshed as `mesh`, in `auto`.
    pub fn new(body: Arc<Body>, mesh: Arc<Mesh>) -> Viewer {
        let panels = [0, 1]
            .into_iter()
            .filter(|&n| mesh.parts.iter().any(|p| p.panel.min(1) == n))
            .map(|n| {
                let parts = mesh.parts.iter().filter(|p| p.panel.min(1) == n);
                (n, camera::bounds(parts.flat_map(|p| mesh.part_positions(p).iter().copied())))
            })
            .collect();
        Viewer {
            body,
            mesh,
            panels,
            flat: Vec::new(),
            mode: Mode::Auto,
            hand: Motion::still(degrees(0.0, PITCH)),
            script: None,
            asked: Vec::new(),
            fit_zoom: 0.0,
            last: None,
            from: None,
            handover: Motion::still(1.0),
            still: false,
        }
    }

    /// Less motion, for someone who asked the system for it: changes of mode and saved views come at once, `auto`
    /// looks from one side at every angle of the hinge, and a script's steps cut to where they end.
    pub fn set_still(&mut self, still: bool) {
        self.still = still;
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// Whether the pose still changes by itself at `now_s`: draw again.
    pub fn moving(&self, now_s: f64) -> bool {
        !self.asked.is_empty() || self.handover.moving(now_s) || (self.mode == Mode::Free && self.hand.moving(now_s))
    }

    /// The pose to draw. Its hinge is none unless a script holds it.
    pub fn at(&mut self, a: &At) -> Pose {
        for asked in std::mem::take(&mut self.asked) {
            self.head_for(&asked, a);
        }
        let to = match self.mode {
            Mode::Auto => {
                let hinge = self.drawn(a);
                let open = if self.still || self.body.fold.is_none() { 1.0 } else { (hinge / HingeAxis::FLAT).clamp(0.0, 1.0) };
                let yaw = mix(SHUT_YAW, OPEN_YAW, Ease::InOutCubic.apply(open));
                plain(self.framed(degrees(yaw, PITCH), hinge, a))
            }
            Mode::Free => plain(self.framed(self.hand.at(a.now_s), self.drawn(a), a)),
            Mode::Script => self.script.as_ref().map_or_else(|| plain(Camera::default()), |s| s.pose(a, self.still)),
        };
        let pose = match self.from.filter(|_| self.handover.moving(a.now_s)) {
            None => to,
            Some(from) => {
                let t = self.handover.at(a.now_s);
                Pose {
                    camera: Camera::lerp(from.camera, to.camera.near(from.camera), t),
                    turn: camera::Turn::lerp(from.turn, to.turn, t),
                    hinge: to.hinge,
                    studio: Studio::lerp(from.studio, to.studio, t),
                }
            }
        };
        self.last = Some(pose);
        pose
    }

    /// The hinge's angle where no script moves it.
    fn drawn(&self, a: &At) -> f32 {
        a.recorded.unwrap_or(a.live.hinge)
    }

    /// The camera moves by itself from now on.
    pub fn auto(&mut self, now_s: f64) {
        self.go(Mode::Auto, now_s, HANDOVER);
    }

    /// The camera stays where it looks from and is moved by hand from now on.
    pub fn free(&mut self, now_s: f64) {
        self.free_in(now_s, HANDOVER);
    }

    fn free_in(&mut self, now_s: f64, secs: f64) {
        if self.mode != Mode::Free {
            if let Some(p) = self.last {
                self.hand = Motion::still(Camera { yaw: p.camera.yaw, pitch: p.camera.pitch, ..Camera::default() });
            }
            self.go(Mode::Free, now_s, secs);
        }
    }

    /// `script` moves the camera from now on.
    pub fn script(&mut self, script: Script, now_s: f64) {
        self.script = Some(script);
        self.go(Mode::Script, now_s, HANDOVER);
    }

    /// Orbits by a drag of `dx`, `dy` points ([`Camera::orbit`]).
    pub fn orbit(&mut self, dx: f32, dy: f32, now_s: f64) {
        self.by_hand(now_s, |c| c.orbit(dx, dy));
    }

    /// Pans by `dx`, `dy` points in a slot of `size` points ([`Camera::pan_by`]): the body follows the pointer, at the
    /// zoom it is drawn at.
    pub fn pan(&mut self, dx: f32, dy: f32, size: [f32; 2], now_s: f64) {
        let fit = self.fit_zoom;
        self.by_hand(now_s, |c| Camera { zoom: c.zoom, ..Camera { zoom: c.zoom + fit, ..c }.pan_by(dx, dy, size) });
    }

    /// Zooms in by `stops`, or out below 0. The limit is the drawn zoom's, so a zoom back from it shows at once.
    pub fn zoom(&mut self, stops: f32, now_s: f64) {
        let fit = self.fit_zoom;
        self.by_hand(now_s, |c| {
            let drawn = Camera { zoom: c.zoom + fit, ..c }.zoom_by(0.0).zoom_by(stops);
            Camera { zoom: drawn.zoom - fit, ..c }
        });
    }

    /// Turns to a saved view, framed as the body is now.
    pub fn look(&mut self, view: View, now_s: f64) {
        self.free(now_s);
        self.asked.clear();
        let secs = if self.still { 0.0 } else { HANDOVER };
        self.hand.go(Camera { one_to_one: 0.0, ..Camera::preset(view) }, now_s, secs);
    }

    /// Turns to the camera that `fields` say, in `scene_set`'s names, or says what is wrong with them. What
    /// they leave out stays as it is. `zoom` and the pans are those of the pose that is drawn, as [`Viewer::at`] answers
    /// them; a fold later frames the body anew.
    pub fn set(&mut self, fields: &Value, now_s: f64) -> Result<(), String> {
        let all = fields.as_object().ok_or("a camera is an object")?;
        if let Some(other) = all.keys().find(|k| !FIELDS.contains(&k.as_str())) {
            return Err(format!("a camera has no `{other}`; it has {}", FIELDS.join(", ")));
        }
        let e = Edit::from_params(fields)?;
        Scene::default().apply(&e)?;
        let script = self.last.filter(|_| self.mode == Mode::Script).map(|p| p.camera);
        let secs = self.secs(&e);
        self.free_in(now_s, secs);
        if self.handover.moving(now_s) {
            // One under way is over when this is.
            self.hand_over(now_s, secs);
        }
        self.asked.push(Asked { edit: e, since: now_s, script });
        Ok(())
    }

    /// How long a camera set by its fields takes.
    fn secs(&self, e: &Edit) -> f64 {
        if self.still { 0.0 } else { e.duration_ms.map_or(HANDOVER, |ms| f64::from(ms) / 1000.0) }
    }

    /// Sends the hand's camera off to what [`Viewer::set`] was given.
    fn head_for(&mut self, Asked { edit: e, since, script }: &Asked, a: &At) {
        let mut scene = Scene::default();
        // `set` tried it.
        if scene.apply(e).is_err() {
            return;
        }
        let (was, to) = (script.unwrap_or(self.hand.target()), describe::camera_of(scene.camera));
        let side = e.view.is_some();
        let mut c = Camera {
            yaw: if side || e.yaw.is_some() { to.yaw } else { was.yaw },
            pitch: if side || e.pitch.is_some() { to.pitch } else { was.pitch },
            zoom: if side { 0.0 } else { was.zoom },
            pan: if side { [0.0; 2] } else { was.pan },
            one_to_one: 0.0,
            lens_mm: e.lens_mm.map_or(was.lens_mm, |_| to.lens_mm),
            focus: e.focus.unwrap_or(was.focus),
            aperture: e.f_number.map_or(was.aperture, |_| to.aperture),
        };
        let hinge = self.drawn(a);
        let fit = self.framed(Camera { zoom: 0.0, pan: [0.0; 2], ..c }, hinge, a);
        let stays = script.filter(|_| !side);
        if let Some(zoom) = e.zoom.map(|_| to.zoom).or(stays.map(|s| s.zoom)) {
            c.zoom = zoom - fit.zoom;
        }
        for (k, given) in [e.pan_x, e.pan_y].into_iter().enumerate() {
            if let Some(pan) = given.or(stays.map(|s| s.pan[k])) {
                c.pan[k] = pan - fit.pan[k];
            }
        }
        self.hand.go(c, *since, self.secs(e));
    }

    fn by_hand(&mut self, now_s: f64, f: impl Fn(Camera) -> Camera) {
        self.free(now_s);
        self.hand.set(f(self.hand.at(now_s)));
    }

    fn go(&mut self, mode: Mode, now_s: f64, secs: f64) {
        self.asked.clear();
        self.mode = mode;
        self.hand_over(now_s, secs);
    }

    /// Sets off from the pose drawn last, and is where the mode has the camera after `secs`.
    fn hand_over(&mut self, now_s: f64, secs: f64) {
        self.from = self.last;
        self.handover = Motion::still(1.0);
        if self.from.is_some() && !self.still && secs > 0.0 {
            self.handover.set(0.0);
            self.handover.go_with(1.0, now_s, secs, Ease::OutCubic);
        }
    }

    /// The box the renderers frame: the body open flat, rolled as `live` lies.
    fn flat_box(&mut self, live: &Placement, back: bool, root: &Mat4) -> Bounds {
        let key = (live.quarters % 4, back);
        if let Some((_, b)) = self.flat.iter().find(|(k, _)| *k == key) {
            return *b;
        }
        let b = frame::body_bounds(&self.mesh, &frame::models(&self.body, root, HingeAxis::FLAT));
        self.flat.push((key, b));
        b
    }

    /// `c` moved so that the body, folded to `hinge`, stands in the middle and fills the slot. The renderers frame a
    /// foldable as if it were open, so shut it would stand aside.
    fn framed(&mut self, c: Camera, hinge: f32, a: &At) -> Camera {
        let (w, h) = (a.size.0.max(1.0), a.size.1.max(1.0));
        let back = frame::facing_back(&self.body, &a.live);
        let root = frame::root(&a.live, back);
        let (center, half) = self.flat_box(&a.live, back, &root);
        let framing = Framing { center, half, screen: center, screen_h: 1.0, flat: [0.0, 0.0, h] };
        let models = frame::models(&self.body, &root, hinge);
        let mut fit = Camera { zoom: 0.0, pan: [0.0; 2], ..c };
        // Near things move more than far ones: what the first round leaves, the next takes up.
        for _ in 0..3 {
            let (view_proj, _) = fit.solve_in(&framing, (w, h), back);
            let (mut lo, mut hi) = ([f32::MAX; 2], [f32::MIN; 2]);
            for (panel, (center, half)) in &self.panels {
                for i in 0..8 {
                    let corner = std::array::from_fn(|k| center[k] + if i >> k & 1 == 1 { half[k] } else { -half[k] });
                    let p = camera::apply(&view_proj, camera::apply(&models[*panel], corner));
                    for k in 0..2 {
                        (lo[k], hi[k]) = (lo[k].min(p[k]), hi[k].max(p[k]));
                    }
                }
            }
            // Pans are in slot heights at zoom 0, y down; clip space is 2 high, y up.
            let part = 4.0 * fit.zoom.exp2();
            fit.pan[0] -= (lo[0] + hi[0]) / part * w / h;
            fit.pan[1] += (lo[1] + hi[1]) / part;
            let widest = ((hi[0] - lo[0]) / 2.0).max((hi[1] - lo[1]) / 2.0).max(0.01);
            fit.zoom += (FILL / widest).log2();
        }
        self.fit_zoom = fit.zoom;
        Camera {
            pan: [c.pan[0] + fit.pan[0], c.pan[1] + fit.pan[1]],
            zoom: (c.zoom + fit.zoom).clamp(-camera::ZOOM_LIMIT, camera::ZOOM_LIMIT),
            ..c
        }
    }
}

fn plain(camera: Camera) -> Pose {
    Pose { camera, turn: camera::Turn::default(), hinge: None, studio: Studio::default() }
}

/// What the recorded device is called in a script's [`Track`].
const DEVICE: &str = "device";

/// A script read for one recording: `scene_record`'s format, its time 0 the recording's start.
#[derive(Clone, Debug)]
pub struct Script {
    /// Each change: its time in milliseconds, and the angle the recording has the hinge at then.
    edits: Vec<(u64, Edit, Option<f32>)>,
    /// What of the script isn't drawn, and why.
    skipped: Vec<String>,
}

impl Script {
    /// Reads `script` for `body`, or says what is wrong with it. `names` are the recorded device's id and name: a
    /// script that turns several devices moves only the one it calls so. `recorded` is the angle the recording has
    /// the hinge at, at a time in milliseconds: a `hinge` step sets off from there.
    pub fn read(script: &Value, body: &Body, names: &[&str], recorded: impl Fn(u64) -> Option<f32>) -> Result<Script, String> {
        let plan = timeline::plan(&timeline::parse(script)?, Some(DEVICE))?;
        let devices = plan.devices();
        let ours = |d: &str| devices.len() <= 1 || d == DEVICE || names.contains(&d);
        let (mut edits, mut skipped) = (Vec::new(), Vec::new());
        for a in &plan.actions {
            let at = |m: String| format!("step {}: {m}", a.step + 1);
            if a.method != timeline::SCENE_SET {
                skipped.push(at(format!("`{}` isn't drawn here", a.method)));
                continue;
            }
            let mut e = Edit::from_params(&a.params).map_err(at)?;
            let device = a.params["device"].as_str();
            if device.is_none_or(ours) {
                describe::hinge(body, e.hinge.map(f64::from)).map_err(at)?;
                e.device = device.map(|_| DEVICE.to_owned());
            } else {
                skipped.push(at(format!("it turns or folds another device, `{}`", device.unwrap_or_default())));
                // A camera move in the same step is still ours.
                (e.flip, e.spin, e.hinge) = (None, None, None);
            }
            edits.push((a.at_ms, e, recorded(a.at_ms)));
        }
        let script = Script { edits, skipped };
        // An edit the scene refuses is said now, not while playing.
        script.track(u64::MAX, None, false)?;
        Ok(script)
    }

    /// What of the script isn't drawn: `step 3: ...`.
    pub fn skipped(&self) -> &[String] {
        &self.skipped
    }

    /// The scene's motion with the changes up to `until_ns`, as `scene_record` applies them.
    fn track(&self, until_ns: u64, rest: Option<f32>, still: bool) -> Result<Track, String> {
        let mut track = Track::new(Scene::default(), DEVICE, rest);
        for (at, e, recorded) in self.edits.iter().take_while(|(at, ..)| at.saturating_mul(1_000_000) <= until_ns) {
            let cut = still.then(|| Edit { duration_ms: Some(0), ..e.clone() });
            track.apply(cut.as_ref().unwrap_or(e), *at as f64 / 1000.0, *recorded)?;
        }
        Ok(track)
    }

    /// The pose at `a`: a function of its time alone, so a seek lands where playing does.
    fn pose(&self, a: &At, still: bool) -> Pose {
        // `read` applied every edit once already.
        let track = self.track(a.time_ns, Some(a.live.hinge), still);
        track.map_or_else(|_| plain(Camera::default()), |t| t.pose(a.time_ns as f64 / 1e9, a.recorded))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::body::{self, Detail, Display};
    use crate::scene::glasses::Held;

    const SIZE: (f32, f32) = (900.0, 600.0);

    fn viewer(id: &str) -> Viewer {
        let body = body::get(id).expect("a body");
        Viewer::new(body.clone(), body::cached_mesh_at(&body, Detail::Low))
    }

    /// The Duo at time `t`: it opens from 0 to 180 degrees between 1 and 3 s, and the inner display takes over at 2 s.
    fn duo(v: &Viewer, t: f64, now_s: f64) -> At {
        let angle = ((t - 1.0) * 90.0).clamp(0.0, 180.0);
        let (display, px) = if t < 2.0 { (Display::Outer, (328, 480)) } else { (Display::Inner, (480, 336)) };
        At {
            time_ns: (t * 1e9) as u64,
            now_s,
            live: frame::place_on(&v.body, display, px).expect("its screen"),
            recorded: Held { angle: Some(angle), on: true }.hinge(&v.body, None),
            size: SIZE,
        }
    }

    /// The body's corners in clip space, as the renderers solve the camera.
    fn outline(v: &Viewer, a: &At, camera: &Camera) -> [[f32; 2]; 2] {
        let hinge = a.recorded.unwrap_or(a.live.hinge);
        let s = frame::Subject { body: &v.body, mesh: &v.mesh, placement: a.live, hinge };
        let shot = frame::solve_staged(&s, camera, camera::Turn::default(), a.size, 0.6);
        let (mut lo, mut hi) = ([f32::MAX; 2], [f32::MIN; 2]);
        for part in &v.mesh.parts {
            for &p in v.mesh.part_positions(part) {
                let p = camera::apply(&shot.view_proj, camera::apply(&shot.models[part.panel.min(1)], p));
                for k in 0..2 {
                    (lo[k], hi[k]) = (lo[k].min(p[k]), hi[k].max(p[k]));
                }
            }
        }
        [lo, hi]
    }

    #[test]
    fn auto_keeps_the_body_in_the_middle_and_filling_the_slot_through_a_fold() {
        let mut v = viewer("iPhone-Duo");
        let mut last: Option<Camera> = None;
        for i in 0..=40 {
            let a = duo(&v, f64::from(i) * 0.1, 0.0);
            let camera = v.at(&a).camera;
            let [lo, hi] = outline(&v, &a, &camera);
            for k in 0..2 {
                assert!((lo[k] + hi[k]).abs() < 0.12, "at {} ns it is off the middle: {lo:?} {hi:?}", a.time_ns);
            }
            let widest = (hi[0] - lo[0]).max(hi[1] - lo[1]) / 2.0;
            assert!((0.7..=0.9).contains(&widest), "at {} ns it fills {widest}", a.time_ns);
            if let Some(last) = last {
                assert!((camera.yaw - last.yaw).abs() < 0.12 && (camera.zoom - last.zoom).abs() < 0.3, "no jump at {} ns", a.time_ns);
            }
            last = Some(camera);
        }
    }

    /// The prototype's open bug: a pause around the fold showed another picture than a seek to the same time.
    #[test]
    fn playing_to_a_time_and_seeking_there_give_the_same_pose() {
        let script = json!({"steps": [
            {"view": "front", "duration_ms": 1500}, {"yaw": 60, "zoom": 0.5, "duration_ms": 1000}, {"hinge": 40, "duration_ms": 800},
            {"reset": true, "duration_ms": 700, "at_ms": 3400},
        ]});
        for scripted in [false, true] {
            let fresh = || {
                let mut v = viewer("iPhone-Duo");
                if scripted {
                    let angle = |ms: u64| Some(((ms as f32 / 1000.0 - 1.0) * 90.0).clamp(0.0, 180.0));
                    v.script(Script::read(&script, &v.body, &[], angle).expect("reads"), 0.0);
                }
                v
            };
            for stop in [1.6, 1.99, 2.0, 2.4, 3.3, 3.7] {
                let mut played = fresh();
                let mut t = 0.0;
                while t < stop {
                    played.at(&duo(&played, t, 10.0 + t));
                    t += 0.0167;
                }
                let paused = played.at(&duo(&played, stop, 10.0 + stop));
                let mut sought = fresh();
                assert_eq!(paused, sought.at(&duo(&sought, stop, 99.0)), "at {stop} s, scripted: {scripted}");
                assert!(!played.moving(10.0 + stop));
            }
        }
    }

    /// A script's pose is what `scene_record` draws of the same recording.
    #[test]
    fn a_script_is_where_a_take_has_it() {
        let script = json!({"device": "Phone", "steps": [
            {"view": "side", "duration_ms": 900, "ease": "linear"},
            {"flip": true, "spin": 1, "duration_ms": 1000, "with_previous": true},
            {"studio": {"key": 0.5}, "duration_ms": 500},
        ]});
        let mut v = viewer("iPhone-17");
        let s = Script::read(&script, &v.body, &["udid", "Phone"], |_| None).expect("reads");
        assert!(s.skipped().is_empty());
        v.script(s, 0.0);
        let live = frame::place_on(&v.body, Display::Main, (300, 650)).expect("its screen");
        for ms in [0u64, 300, 950, 1200, 5000] {
            // As sim-api's `poses_of` does it.
            let mut track = Track::new(Scene::default(), "Phone", None);
            let plan = timeline::plan(&timeline::parse(&script).expect("reads"), None).expect("reads");
            for a in plan.actions.iter().take_while(|a| a.at_ms <= ms) {
                let e = Edit { device: a.params["device"].as_str().map(str::to_owned), ..Edit::from_params(&a.params).expect("reads") };
                track.apply(&e, a.at_ms as f64 / 1000.0, None).expect("reads");
            }
            let time_s = ms as f64 / 1000.0;
            let got = v.at(&At { time_ns: ms * 1_000_000, now_s: 0.0, live, recorded: None, size: SIZE });
            assert_eq!(got, Pose { hinge: got.hinge, ..track.pose(time_s, None) }, "at {ms} ms");
        }
    }

    #[test]
    fn a_script_says_what_is_wrong_and_what_isnt_drawn() {
        let body = body::get("iPhone-17").expect("reads");
        let read = |v: Value| Script::read(&v, &body, &["A"], |_| None);
        assert!(read(json!({"steps": []})).expect_err("refused").contains("empty"));
        assert!(read(json!({"steps": [{"zoom": 9}]})).expect_err("refused").starts_with("step 1: `zoom`"));
        assert!(read(json!({"steps": [{"hinge": 90}]})).expect_err("refused").contains("doesn't fold"));
        let s = read(json!([{"finish": "#336699"}, {"device": "A", "flip": true}, {"device": "B", "spin": 1, "yaw": 5}])).expect("reads");
        assert_eq!(s.skipped().len(), 2, "{:?}", s.skipped());
        assert!(s.skipped()[0].starts_with("step 1: `device_finish`") && s.skipped()[1].contains("`B`"), "{:?}", s.skipped());
        assert_eq!(s.edits.len(), 2, "B's step still moves the camera");
    }

    #[test]
    fn a_hand_takes_over_where_the_camera_is_and_auto_takes_it_back() {
        let mut v = viewer("iPhone-Duo");
        let auto = v.at(&duo(&v, 4.0, 0.0)).camera;
        v.orbit(-100.0, 0.0, 1.0);
        assert_eq!(v.mode(), Mode::Free);
        assert!(v.moving(1.0), "it eases from where it was");
        let turned = v.at(&duo(&v, 4.0, 1.0 + HANDOVER)).camera;
        assert!((turned.yaw - auto.yaw - 1.0).abs() < 1e-4, "100 points are 1 radian: {} from {}", turned.yaw, auto.yaw);
        assert!(!v.moving(1.0 + HANDOVER));
        // The hand's angle stays through a fold, and the body stays in the middle.
        let a = duo(&v, 0.5, 9.0);
        let shut = v.at(&a).camera;
        assert_eq!(shut.yaw, turned.yaw);
        let [lo, hi] = outline(&v, &a, &shut);
        assert!((lo[0] + hi[0]).abs() < 0.12, "{lo:?} {hi:?}");
        v.zoom(0.5, 9.0);
        assert!(v.at(&a).camera.zoom > shut.zoom);
        v.auto(10.0);
        assert_eq!(v.at(&duo(&v, 4.0, 20.0)).camera, auto);
    }

    /// A step begins on its own millisecond, not a frame later.
    #[test]
    fn a_step_begins_on_its_time() {
        let mut v = viewer("iPhone-Duo");
        let steps: Vec<Value> = (0..100).map(|i| json!({"at_ms": 1001 + i * 7, "yaw": i, "duration_ms": 0})).collect();
        let s = Script::read(&json!({ "steps": steps }), &v.body, &[], |_| None).expect("reads");
        v.script(s, 0.0);
        for i in 0..100u64 {
            let at = At { time_ns: (1001 + i * 7) * 1_000_000, ..duo(&v, 0.0, 9.0) };
            assert!((v.at(&at).camera.yaw.to_degrees() - i as f32).abs() < 1e-3, "step {i}");
        }
    }

    /// The body moves as far as the pointer, however much the framing zoomed for the slot, and a zoom past the limit
    /// leaves nothing to undo.
    #[test]
    fn the_hand_moves_what_is_drawn() {
        for (id, live, t) in [("iPhone-Duo", Display::Outer, 0.0), ("iPhone-Duo", Display::Inner, 4.0)] {
            let mut v = viewer(id);
            v.free(0.0);
            let at = |v: &Viewer| At { size: (400.0, 800.0), ..duo(v, t, 9.0) };
            assert_eq!(at(&v).live.display, live);
            let a = at(&v);
            let before = v.at(&a).camera;
            assert!(before.zoom.abs() > 0.1, "the framing zooms here: {}", before.zoom);
            v.pan(40.0, -20.0, [400.0, 800.0], 9.0);
            let after = v.at(&a).camera;
            let moved = [0, 1].map(|k| (after.pan[k] - before.pan[k]) * 800.0 * after.zoom.exp2());
            assert!((moved[0] - 40.0).abs() < 0.1 && (moved[1] + 20.0).abs() < 0.1, "{live:?}: {moved:?}");

            for _ in 0..20 {
                v.zoom(1.0, 9.0);
            }
            assert_eq!(v.at(&a).camera.zoom, camera::ZOOM_LIMIT);
            v.zoom(-0.25, 9.0);
            assert!((v.at(&a).camera.zoom - camera::ZOOM_LIMIT + 0.25).abs() < 1e-4, "it zooms back at once");

            let good = v.at(&a);
            v.orbit(f32::NAN, 1.0, 9.0);
            v.pan(1.0, 1.0, [f32::NAN, 0.0], 9.0);
            v.zoom(f32::INFINITY, 9.0);
            assert_eq!(v.at(&a), good, "what is no number moves nothing");
        }
    }

    /// What a page sets is what is drawn, whatever the framing adds, and the rest stays.
    #[test]
    fn a_camera_set_by_its_fields_is_the_one_drawn() {
        for t in [0.0, 4.0] {
            let mut v = viewer("iPhone-Duo");
            let pitch = v.at(&duo(&v, t, 0.0)).camera.pitch;
            v.set(&json!({"yaw": 40, "zoom": 0.5, "pan_x": 0.1, "pan_y": -0.2, "lens_mm": 85, "focus": "device", "f_number": 4}), 1.0)
                .expect("sets");
            assert!(v.mode() == Mode::Free && v.moving(1.0));
            let first = v.at(&duo(&v, t, 1.0)).camera;
            assert!(first.zoom != 0.5, "it eases there");
            let c = v.at(&duo(&v, t, 2.0)).camera;
            assert!(!v.moving(2.0));
            let near = |a: f32, b: f32| (a - b).abs() < 1e-4;
            assert!(near(c.yaw.to_degrees(), 40.0) && c.pitch == pitch, "{c:?}");
            assert!(near(c.zoom, 0.5) && near(c.pan[0], 0.1) && near(c.pan[1], -0.2), "{c:?}");
            assert_eq!((c.lens_mm, c.focus, c.aperture), (85.0, camera::Focus::DEVICE, 0.25));
            // At once, and only what it names.
            v.set(&json!({"zoom": -0.5, "duration_ms": 0}), 3.0).expect("sets");
            let next = v.at(&duo(&v, t, 3.0)).camera;
            assert!(near(next.zoom, -0.5) && near(next.pan[0], 0.1) && next.yaw == c.yaw && next.lens_mm == 85.0, "{next:?}");
            v.set(&json!({"view": "back"}), 4.0).expect("sets");
            let back = v.at(&duo(&v, t, 5.0)).camera;
            assert!((back.yaw.abs() - std::f32::consts::PI).abs() < 1e-5 && back.lens_mm == 85.0, "{back:?}");
            let good = v.at(&duo(&v, t, 5.0));
            for (wrong, why) in [
                (json!({"zoom": 9}), "`zoom`"),
                (json!({"hinge": 20}), "no `hinge`"),
                (json!({"yaw": "x"}), "`yaw`"),
                (json!(3), "an object"),
            ] {
                assert!(v.set(&wrong, 5.0).expect_err("refused").contains(why), "{wrong}");
            }
            assert_eq!(v.at(&duo(&v, t, 5.0)), good);
        }
    }

    /// The time that a page gives is the whole way's, also from `auto` or a script, and while one is under way.
    #[test]
    fn a_camera_set_by_its_fields_is_there_in_its_own_time() {
        let mut v = viewer("iPhone-Duo");
        v.at(&duo(&v, 4.0, 0.0));
        v.set(&json!({"yaw": 90, "duration_ms": 0}), 1.0).expect("sets");
        assert!((v.at(&duo(&v, 4.0, 1.0)).camera.yaw.to_degrees() - 90.0).abs() < 1e-3);
        assert!(!v.moving(1.0));
        v.auto(2.0);
        v.at(&duo(&v, 4.0, 2.0));
        v.set(&json!({"yaw": -60, "duration_ms": 2000}), 2.0).expect("sets");
        v.at(&duo(&v, 4.0, 3.0));
        assert!(v.moving(3.9));
        assert!((v.at(&duo(&v, 4.0, 4.0)).camera.yaw.to_degrees() + 60.0).abs() < 1e-3);
        v.auto(5.0);
        v.at(&duo(&v, 4.0, 5.1));
        v.orbit(1.0, 0.0, 5.1);
        v.at(&duo(&v, 4.0, 5.2));
        v.set(&json!({"yaw": 10, "duration_ms": 0}), 5.2).expect("sets");
        assert!((v.at(&duo(&v, 4.0, 5.2)).camera.yaw.to_degrees() - 10.0).abs() < 1e-3);
    }

    #[test]
    fn what_a_camera_leaves_out_stays() {
        let near = |a: f32, b: f32| (a - b).abs() < 1e-4;
        let mut v = viewer("iPhone-Duo");
        let step = json!([{"zoom": 1.5, "pan_x": 0.2, "pan_y": 0.1, "lens_mm": 85, "focus": "device", "f_number": 4, "duration_ms": 0}]);
        v.script(Script::read(&step, &v.body, &[], |_| None).expect("reads"), 0.0);
        let was = v.at(&duo(&v, 4.0, 1.0)).camera;
        v.set(&json!({"yaw": 60}), 2.0).expect("sets");
        let c = v.at(&duo(&v, 4.0, 3.0)).camera;
        assert!(near(c.yaw.to_degrees(), 60.0) && near(c.pitch, was.pitch), "{c:?}");
        assert!(near(c.zoom, 1.5) && near(c.pan[0], 0.2) && near(c.pan[1], 0.1), "{c:?}");
        assert_eq!((c.lens_mm, c.focus, c.aperture), (was.lens_mm, was.focus, was.aperture));
        // Two between one drawing and the next.
        v.set(&json!({"yaw": 5}), 4.0).expect("sets");
        v.set(&json!({"pitch": 20, "zoom": 1}), 4.0).expect("sets");
        let c = v.at(&duo(&v, 4.0, 5.0)).camera;
        assert!(near(c.yaw.to_degrees(), 5.0) && near(c.pitch.to_degrees(), 20.0) && near(c.zoom, 1.0), "{c:?}");
    }

    /// What [`Viewer::at`] answers can be set again.
    #[test]
    fn a_camera_that_is_read_is_the_one_set() {
        for (id, t) in [("iPhone-Duo", 0.0), ("iPhone-Duo", 2.5), ("iPhone-Duo", 4.0)] {
            let mut v = viewer(id);
            let was = v.at(&duo(&v, t, 0.0)).camera;
            v.auto(0.0);
            let fields = json!({
                "yaw": was.yaw.to_degrees(), "pitch": was.pitch.to_degrees(), "zoom": was.zoom, "pan_x": was.pan[0], "pan_y": was.pan[1], "duration_ms": 0,
            });
            v.set(&fields, 1.0).expect("sets");
            let c = v.at(&duo(&v, t, 1.0)).camera;
            let apart = [c.yaw - was.yaw, c.pitch - was.pitch, c.zoom - was.zoom, c.pan[0] - was.pan[0], c.pan[1] - was.pan[1]];
            assert!(apart.iter().all(|d| d.abs() < 1e-4), "{apart:?} at {t}");
        }
    }

    #[test]
    fn less_motion_cuts_and_keeps_one_side() {
        let mut v = viewer("iPhone-Duo");
        v.set_still(true);
        let (shut, open) = (v.at(&duo(&v, 0.0, 0.0)).camera, v.at(&duo(&v, 4.0, 0.0)).camera);
        assert_eq!(shut.yaw, open.yaw);
        v.look(View::Back, 1.0);
        assert!(!v.moving(1.0));
        assert!((v.at(&duo(&v, 4.0, 1.0)).camera.yaw.abs() - std::f32::consts::PI).abs() < 1e-5);
        let s = Script::read(&json!([{"yaw": 90, "duration_ms": 4000}]), &v.body, &[], |_| None).expect("reads");
        v.script(s, 2.0);
        assert!((v.at(&duo(&v, 0.1, 2.0)).camera.yaw.to_degrees() - 90.0).abs() < 1e-3, "the step is at its end at once");
    }

    /// A slot with no area, before the page is laid out, gives a camera all the same.
    #[test]
    fn an_empty_slot_gives_finite_numbers() {
        let mut v = viewer("pixel_fold");
        let live = frame::place_on(&v.body, Display::Inner, (480, 400)).expect("its screen");
        let c = v.at(&At { time_ns: 0, now_s: 0.0, live, recorded: None, size: (0.0, 0.0) }).camera;
        assert!([c.yaw, c.pitch, c.zoom, c.pan[0], c.pan[1]].iter().all(|v| v.is_finite()), "{c:?}");
    }
}
