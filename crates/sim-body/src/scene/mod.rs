//! The 3D device view's scene state (#156), as the API holds it: the camera's pose and each
//! device's turn and drawn hinge. Pure data and arithmetic, no I/O and no renderer: `sim-api` keeps one [`Scene`]
//! per process and edits it with [`Scene::apply`], and the desktop draws whatever it says.
//!
//! Angles in the pose are degrees and spins are whole quarter turns, so a client never meets
//! radians. The limits are the camera's own: an edit past one lands on it.
//!
//! What a renderer does with the state is here too, so the API and the desktop solve one camera:
//! [`camera`] (the pose as matrices for a slot), [`frame`] (a device's body placed and framed,
//! where its screen lands), [`pick`] (the screen pixel a point of the slot lands on), [`raster`]
//! (a software render of it), [`glasses`] (a foldable's two screens, a picture each) and [`describe`] (what `scene_describe` answers, `scene_render` draws
//! and `scene_locate` finds for one device).
//!
//! The camera has a lens (#2156): `lens_mm`, `focus` and `f_number` ([`camera`]'s module docs).
//! The lens isn't part of a saved view: a `view` keeps it.
//!
//! A change takes `duration_ms` and follows an [`Ease`] ([`ease`]): the scene keeps both with the
//! change, and where the scene rested before it, so [`Scene::at`] reads the change partway
//! through, as the window moves it (what `scene_render {at_ms}` draws).

pub mod camera;
pub mod describe;
pub mod ease;
pub mod envmap;
pub mod frame;
pub mod glasses;
pub mod layout;
pub mod motion;
pub mod params;
pub mod pick;
pub mod pointer;
pub mod post;
pub mod raster;
pub mod record;
pub mod rig;
pub mod studio;
pub mod timeline;
pub mod viewer;

use std::collections::BTreeMap;
use std::f32::consts::{FRAC_PI_2, PI, TAU};

use serde_json::{Value, json};

pub use camera::Focus;
pub use ease::Ease;
pub use layout::Layout;
pub use studio::{Studio, StudioEdit};

/// How far the camera may tilt above or below the body, degrees.
pub const PITCH_LIMIT_DEG: f32 = 80.0;
/// Zoom, stops (powers of two) either side of the framing.
pub const ZOOM_LIMIT: f32 = 2.0;
/// How far a pan may take the body off the framing's center vertically: slot heights at zoom 0
/// (half the slot: the body's center stays on screen).
pub const PAN_LIMIT_Y: f32 = 0.5;
/// The farthest a pan goes horizontally, whatever the slot.
pub const PAN_X_MAX: f32 = 2.0;
/// The scene's pan limits (x, y): what any slot can reach.
pub const PAN_LIMIT: [f32; 2] = [PAN_X_MAX, PAN_LIMIT_Y];

/// How far a pan may go horizontally in a slot of `aspect` (width over height): wider across a
/// wide slot, up to [`PAN_X_MAX`]. The camera clamps by this, so the scene never clamps it again.
pub fn pan_x_limit(aspect: f32) -> f32 {
    (PAN_LIMIT_Y * aspect.max(1.0)).min(PAN_X_MAX)
}
/// The widest any hinge opens, degrees (a dual-screen device folds all the way back).
pub const HINGE_LIMIT_DEG: f32 = 360.0;
/// The longest a change may take, milliseconds.
pub const MAX_DURATION_MS: u32 = 10_000;
/// How long a change that names no `duration_ms` takes, milliseconds: the window's own pace.
pub const DEFAULT_DURATION_MS: u32 = 250;
/// Devices the scene remembers a turn or a hinge for: a turned device is kept, an upright one with
/// no hinge set is not. A full table drops the one set longest ago, so a real device always fits.
pub const MAX_TURNS: usize = 256;
/// The longest device id a turn is kept for.
pub const MAX_ID_LEN: usize = 128;

/// The saved views, by name.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum View {
    /// A little to the right of and above the screen: the default.
    #[default]
    ThreeQuarter,
    Front,
    /// Edge on from the right and a little behind.
    Side,
    Back,
    /// Straight at the screen, framed to show at 1:1 where the flat view draws it.
    Face,
}

impl View {
    pub const ALL: [View; 5] = [View::ThreeQuarter, View::Front, View::Side, View::Back, View::Face];

    pub fn name(self) -> &'static str {
        match self {
            View::ThreeQuarter => "three_quarter",
            View::Front => "front",
            View::Side => "side",
            View::Back => "back",
            View::Face => "face",
        }
    }

    /// A view by its name (`-` and `_` alike, any case).
    pub fn parse(s: &str) -> Option<View> {
        let s = s.trim().to_ascii_lowercase().replace('-', "_");
        View::ALL.into_iter().find(|v| v.name() == s)
    }
}

/// A camera pose (the desktop's `Camera`, in degrees).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CameraPose {
    /// About the vertical: positive moves the camera to the right. Unbounded.
    pub yaw: f32,
    /// Above (positive) or below, within [`PITCH_LIMIT_DEG`].
    pub pitch: f32,
    /// Stops in (positive) or out from the framing, within [`ZOOM_LIMIT`].
    pub zoom: f32,
    /// Where the body sits off the framing's center (x right, y down), within [`PAN_LIMIT`].
    pub pan: [f32; 2],
    /// 0 frames the whole body; 1 shows the screen at 1:1 as the flat view does.
    pub one_to_one: f32,
    /// The focal length, mm (full-frame equivalent), within [`camera::LENS_MIN_MM`] and
    /// [`camera::LENS_MAX_MM`].
    pub lens_mm: f32,
    /// Where the lens focuses.
    pub focus: Focus,
    /// How wide the lens opens, within [`camera::F_NUMBER_MIN`] and [`camera::F_NUMBER_MAX`];
    /// none for a pinhole, everything sharp (the default).
    pub f_number: Option<f32>,
}

impl CameraPose {
    pub fn preset(v: View) -> CameraPose {
        let (yaw, pitch, one_to_one) = match v {
            View::ThreeQuarter => (28.0, 14.0, 0.0),
            View::Front => (0.0, 0.0, 0.0),
            View::Side => (105.0, 8.0, 0.0),
            View::Back => (180.0, 0.0, 0.0),
            View::Face => (0.0, 0.0, 1.0),
        };
        CameraPose {
            yaw,
            pitch,
            zoom: 0.0,
            pan: [0.0; 2],
            one_to_one,
            lens_mm: camera::DEFAULT_LENS_MM,
            focus: Focus::SCREEN,
            f_number: None,
        }
    }

    /// The saved view `v` through this pose's lens.
    pub fn view(self, v: View) -> CameraPose {
        CameraPose { lens_mm: self.lens_mm, focus: self.focus, f_number: self.f_number, ..CameraPose::preset(v) }
    }

    /// The pose with every part within its limit.
    pub fn clamped(self) -> CameraPose {
        CameraPose {
            yaw: self.yaw,
            pitch: self.pitch.clamp(-PITCH_LIMIT_DEG, PITCH_LIMIT_DEG),
            zoom: self.zoom.clamp(-ZOOM_LIMIT, ZOOM_LIMIT),
            pan: [self.pan[0].clamp(-PAN_LIMIT[0], PAN_LIMIT[0]), self.pan[1].clamp(-PAN_LIMIT[1], PAN_LIMIT[1])],
            one_to_one: self.one_to_one.clamp(0.0, 1.0),
            lens_mm: self.lens_mm.clamp(camera::LENS_MIN_MM, camera::LENS_MAX_MM),
            focus: self.focus,
            f_number: self.f_number.map(|n| n.clamp(camera::F_NUMBER_MIN, camera::F_NUMBER_MAX)),
        }
    }

    pub fn to_json(self) -> Value {
        json!({"yaw": self.yaw, "pitch": self.pitch, "zoom": self.zoom, "pan_x": self.pan[0], "pan_y": self.pan[1],
               "one_to_one": self.one_to_one, "lens_mm": self.lens_mm, "focus": focus_json(self.focus), "f_number": self.f_number})
    }
}

/// A focus as a client names it: `"screen"`, `"device"`, a distance in mm, or mid-pull the blend
/// (`{screen, device, mm}`).
pub fn focus_json(f: Focus) -> Value {
    match f {
        Focus::SCREEN => json!("screen"),
        Focus::DEVICE => json!("device"),
        Focus { screen: 0.0, device: 0.0, mm } => json!(mm),
        Focus { screen, device, mm } => json!({"screen": screen, "device": device, "mm": mm}),
    }
}

/// The focus a client asks for: `focus` a target by name (`screen`, the live screen's plane, or
/// `device`, the body's center) or `focus_mm` a distance from the eye; none when it names neither.
pub fn parse_focus(focus: Option<&str>, focus_mm: Option<f64>) -> Result<Option<Focus>, String> {
    match (focus.map(|f| f.trim().to_ascii_lowercase()), focus_mm) {
        (Some(_), Some(_)) => Err("give `focus` (a target) or `focus_mm` (a distance), not both".into()),
        (Some(f), None) => match f.as_str() {
            "screen" => Ok(Some(Focus::SCREEN)),
            "device" => Ok(Some(Focus::DEVICE)),
            _ => Err(format!("unknown focus `{f}`; the targets are screen and device (or `focus_mm`, a distance)")),
        },
        (None, Some(mm)) if mm.is_finite() && mm > 0.0 => Ok(Some(Focus::at_mm(mm as f32))),
        (None, Some(mm)) => Err(format!("`focus_mm` is a distance from the eye, more than 0 mm, not {mm}")),
        (None, None) => Ok(None),
    }
}

impl Default for CameraPose {
    fn default() -> CameraPose {
        CameraPose::preset(View::default())
    }
}

/// A device's own transform in the scene: turned over (the back faces front) and rolled about the
/// view axis in quarter turns.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Turn {
    pub flipped: bool,
    /// Quarter turns clockwise as seen from the front, 0 to 3.
    pub spin: u8,
}

impl Turn {
    pub fn is_upright(self) -> bool {
        self == Turn::default()
    }

    /// The flip as the renderer's angle (radians, π shows the back): the equivalent of this turn
    /// nearest `from`, so a view already at some angle goes the short way, never a whole turn back.
    pub fn flip_angle_near(self, from: f32) -> f32 {
        near(if self.flipped { PI } else { 0.0 }, from)
    }

    /// The spin as the renderer's angle (radians, counter-clockwise: a clockwise quarter is
    /// negative), the equivalent nearest `from`.
    pub fn spin_angle_near(self, from: f32) -> f32 {
        near(-f32::from(self.spin) * FRAC_PI_2, from)
    }

    /// The turn a renderer's angles stand for (to the nearest quarter and half turn).
    pub fn from_angles(flip: f32, spin: f32) -> Turn {
        Turn { flipped: (flip / PI).round().rem_euclid(2.0) == 1.0, spin: (-(spin / FRAC_PI_2).round()).rem_euclid(4.0) as u8 }
    }
}

/// `angle` plus whole turns, as close to `from` as it gets.
fn near(angle: f32, from: f32) -> f32 {
    angle + ((from - angle) / TAU).round() * TAU
}

/// What a client changes: every part is optional, and a part not given stays.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Edit {
    /// Back to the default scene first: the 3/4 camera, every device upright.
    pub reset: bool,
    /// A saved view, set before the parts below.
    pub view: Option<View>,
    pub yaw: Option<f32>,
    pub pitch: Option<f32>,
    pub zoom: Option<f32>,
    pub pan_x: Option<f32>,
    pub pan_y: Option<f32>,
    pub one_to_one: Option<f32>,
    /// The focal length, mm (clamped to the lens's range).
    pub lens_mm: Option<f32>,
    /// Where the lens focuses ([`parse_focus`]).
    pub focus: Option<Focus>,
    /// The f-number (clamped to its range), 0 for a pinhole.
    pub f_number: Option<f32>,
    /// The device `flip` and `spin` are for.
    pub device: Option<String>,
    pub flip: Option<bool>,
    /// Absolute quarter turns clockwise (any whole number: 5 is 1).
    pub spin: Option<i64>,
    /// The angle a foldable's hinge is drawn at, degrees ([`HINGE_LIMIT_DEG`]; the API checks the
    /// device's own range).
    pub hinge: Option<f32>,
    /// A change of the studio light (#2157).
    pub studio: StudioEdit,
    /// The devices in the scene, by id, in order; none keeps the list ([`layout`]).
    pub members: Option<Vec<String>>,
    /// How they stand; none keeps it. Setting `positions` without one switches to
    /// [`Layout::Free`].
    pub layout: Option<Layout>,
    /// Where members stand, mm on the floor plane ([`layout::arrange`]), by device id.
    pub positions: BTreeMap<String, [f32; 2]>,
    /// How long followers take to get there; none for their own default.
    pub duration_ms: Option<u32>,
    /// How they get there; none for their own choice.
    pub ease: Option<Ease>,
}

impl Edit {
    fn camera_parts(&self) -> [Option<f32>; 8] {
        [self.yaw, self.pitch, self.zoom, self.pan_x, self.pan_y, self.one_to_one, self.lens_mm, self.f_number]
    }

    /// Whether it changes a device of its own: a turn or a hinge.
    fn for_device(&self) -> bool {
        self.flip.is_some() || self.spin.is_some() || self.hinge.is_some()
    }
}

/// The scene: the camera, the devices' turns and hinges, and a revision that rises with every change, so a
/// follower knows when to look again.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Scene {
    pub camera: CameraPose,
    /// The studio light (#2157).
    pub studio: Studio,
    /// By device id; a device not here is upright.
    pub turns: BTreeMap<String, Turn>,
    /// The angle each foldable's hinge is drawn at, degrees, by device id; a device not here is
    /// drawn where its placement rests.
    pub hinges: BTreeMap<String, f32>,
    /// The devices in the scene, in order (none: the scene is the one device a window draws).
    pub members: Vec<String>,
    /// How the members stand.
    pub layout: Layout,
    /// Where `free` puts a member, mm on the floor plane; one with none is where a row puts it.
    /// Moves at once: a change of layout is not eased.
    pub positions: BTreeMap<String, [f32; 2]>,
    /// The revision each device's turn or hinge was last set at: what a full table drops by.
    set_at: BTreeMap<String, u64>,
    /// How long the last change should take to show, milliseconds.
    pub duration_ms: Option<u32>,
    /// How the last change should ease; none for the follower's own choice.
    pub ease: Option<Ease>,
    /// Where the scene rested before the last change: what [`Scene::at`] moves from.
    from: Option<Box<Rest>>,
    pub revision: u64,
}

/// What a change moves: the camera and each device's turn and hinge.
#[derive(Clone, Debug, Default, PartialEq)]
struct Rest {
    camera: CameraPose,
    studio: Studio,
    turns: BTreeMap<String, Turn>,
    hinges: BTreeMap<String, f32>,
}

/// The scene partway through its last change, for one device: what a renderer draws then.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Moment {
    pub pose: CameraPose,
    /// The device's turn as the renderer's angles (radians), partway between its two turns.
    pub turn: camera::Turn,
    /// The hinge's drawn angle, degrees: between the two the change went between, else the one
    /// set now.
    pub hinge: Option<f32>,
    /// The studio light partway between its two settings.
    pub studio: Studio,
    /// How far along the change is, eased: 0 where it started, 1 where it ends.
    pub progress: f32,
}

impl Scene {
    pub fn turn(&self, device: &str) -> Turn {
        self.turns.get(device).copied().unwrap_or_default()
    }

    /// The angle `device`'s hinge is drawn at, when one was set.
    pub fn hinge(&self, device: &str) -> Option<f32> {
        self.hinges.get(device).copied()
    }

    /// Forgets everything kept for `device`.
    fn forget(&mut self, device: &str) {
        self.turns.remove(device);
        self.hinges.remove(device);
        self.set_at.remove(device);
    }

    /// Applies `e`. Nothing changes when it is refused. The revision rises once if anything
    /// moved.
    pub fn apply(&mut self, e: &Edit) -> Result<(), String> {
        if e.camera_parts().iter().flatten().any(|v| !v.is_finite()) {
            return Err("camera values must be finite numbers".into());
        }
        if e.for_device() && e.device.as_deref().is_none_or(|d| d.trim().is_empty()) {
            return Err("`flip`, `spin` and `hinge` are for one device: say which one".into());
        }
        if let Some(h) = e.hinge
            && !(h.is_finite() && (0.0..=HINGE_LIMIT_DEG).contains(&h))
        {
            return Err(format!("`hinge` is a finite angle, 0 to {HINGE_LIMIT_DEG} degrees, not {h}"));
        }
        if let Some(d) = e.device.as_deref().filter(|_| e.for_device())
            && (d.len() > MAX_ID_LEN || d.chars().any(char::is_control))
        {
            return Err(format!("a device id is at most {MAX_ID_LEN} characters, with no control characters"));
        }
        if e.lens_mm.is_some_and(|l| l <= 0.0) {
            return Err(format!("`lens_mm` is a focal length, {} to {} mm", camera::LENS_MIN_MM, camera::LENS_MAX_MM));
        }
        if e.f_number.is_some_and(|n| n < 0.0) {
            return Err(format!("`f_number` is {} to {}, or 0 for a pinhole (all sharp)", camera::F_NUMBER_MIN, camera::F_NUMBER_MAX));
        }
        if e.focus.is_some_and(|f| ![f.screen, f.device, f.mm].iter().all(|v| v.is_finite())) {
            return Err("`focus_mm` must be a finite number".into());
        }
        if e.duration_ms.is_some_and(|d| d > MAX_DURATION_MS) {
            return Err(format!("duration_ms is at most {MAX_DURATION_MS}"));
        }
        if let Some(ms) = &e.members {
            if ms.len() > layout::MAX_DEVICES {
                return Err(format!("a scene holds at most {} devices, not {}", layout::MAX_DEVICES, ms.len()));
            }
            for (i, m) in ms.iter().enumerate() {
                if m.trim().is_empty() || m.len() > MAX_ID_LEN || m.chars().any(char::is_control) {
                    return Err(format!("a device id is 1 to {MAX_ID_LEN} characters, with no control characters"));
                }
                if ms[..i].contains(m) {
                    return Err(format!("`devices` lists {m} twice"));
                }
            }
        }
        for [x, z] in e.positions.values() {
            if ![x, z].iter().all(|v| v.is_finite() && v.abs() <= layout::POSITION_LIMIT_MM) {
                return Err(format!("a position is finite, within {} mm of the origin", layout::POSITION_LIMIT_MM));
            }
        }
        let mut next = if e.reset { Scene { revision: self.revision, ..Scene::default() } } else { self.clone() };
        let mut pose = e.view.map_or(next.camera, |v| next.camera.view(v));
        pose.yaw = e.yaw.unwrap_or(pose.yaw);
        pose.pitch = e.pitch.unwrap_or(pose.pitch);
        pose.zoom = e.zoom.unwrap_or(pose.zoom);
        pose.pan = [e.pan_x.unwrap_or(pose.pan[0]), e.pan_y.unwrap_or(pose.pan[1])];
        pose.one_to_one = e.one_to_one.unwrap_or(pose.one_to_one);
        pose.lens_mm = e.lens_mm.unwrap_or(pose.lens_mm);
        pose.focus = e.focus.unwrap_or(pose.focus);
        pose.f_number = e.f_number.map_or(pose.f_number, |n| (n > 0.0).then_some(n));
        next.camera = pose.clamped();
        next.studio = next.studio.with(&e.studio);
        if let Some(ms) = &e.members {
            next.members.clone_from(ms);
            next.positions.retain(|d, _| ms.contains(d));
        }
        if let Some(d) = e.positions.keys().find(|d| !next.members.contains(d)) {
            return Err(format!("{d} isn't in the scene: list it in `devices` to place it"));
        }
        next.positions.extend(e.positions.iter().map(|(d, p)| (d.clone(), *p)));
        next.layout = e.layout.unwrap_or(if e.positions.is_empty() { next.layout } else { Layout::Free });
        if let Some(device) = e.device.as_deref().filter(|_| e.for_device()) {
            let mut turn = next.turn(device);
            turn.flipped = e.flip.unwrap_or(turn.flipped);
            turn.spin = e.spin.map_or(turn.spin, |q| q.rem_euclid(4) as u8);
            let hinge = e.hinge.or(next.hinge(device));
            if turn.is_upright() && hinge.is_none() {
                next.forget(device);
            } else {
                if !next.set_at.contains_key(device)
                    && next.set_at.len() >= MAX_TURNS
                    && let Some(oldest) = next.set_at.iter().min_by_key(|(_, at)| **at).map(|(d, _)| d.clone())
                {
                    next.forget(&oldest);
                }
                if turn.is_upright() {
                    next.turns.remove(device);
                } else {
                    next.turns.insert(device.to_owned(), turn);
                }
                if let Some(h) = hinge {
                    next.hinges.insert(device.to_owned(), h);
                }
                next.set_at.insert(device.to_owned(), self.revision + 1);
            }
        }
        if next.camera != self.camera
            || next.studio != self.studio
            || next.turns != self.turns
            || next.hinges != self.hinges
            || next.members != self.members
            || next.layout != self.layout
            || next.positions != self.positions
        {
            next.duration_ms = e.duration_ms;
            next.ease = e.ease;
            next.from =
                Some(Box::new(Rest { camera: self.camera, studio: self.studio, turns: self.turns.clone(), hinges: self.hinges.clone() }));
            next.revision = self.revision + 1;
            *self = next;
        }
        Ok(())
    }

    /// The last change `at_ms` after it set off, for `device`'s turn and hinge: eased by its
    /// `ease` (else [`Ease::default`]) over its `duration_ms` (else [`DEFAULT_DURATION_MS`]), from
    /// where the scene rested before it, the yaw and the turn the short way round as the window
    /// moves them. At or past its end, and for a scene that never changed, it is the scene now.
    pub fn at(&self, device: Option<&str>, at_ms: u32) -> Moment {
        let duration = self.duration_ms.unwrap_or(DEFAULT_DURATION_MS);
        let t = if duration == 0 { 1.0 } else { at_ms as f32 / duration as f32 };
        let p = self.ease.unwrap_or_default().apply(t);
        let now = Rest { camera: self.camera, studio: self.studio, turns: self.turns.clone(), hinges: self.hinges.clone() };
        let from = self.from.as_deref().unwrap_or(&now);
        let mix = |a: f32, b: f32| a + (b - a) * p;
        let (a, b) = (from.camera, self.camera);
        let yaw_to = near(b.yaw.to_radians(), a.yaw.to_radians()).to_degrees();
        let pose = CameraPose {
            yaw: mix(a.yaw, yaw_to),
            pitch: mix(a.pitch, b.pitch),
            zoom: mix(a.zoom, b.zoom),
            pan: [mix(a.pan[0], b.pan[0]), mix(a.pan[1], b.pan[1])],
            one_to_one: mix(a.one_to_one, b.one_to_one),
            lens_mm: mix(a.lens_mm, b.lens_mm),
            focus: Focus::lerp(a.focus, b.focus, p),
            // The pupil's width moves straight, as the window's does (one over the f-number).
            f_number: if a.f_number == b.f_number {
                b.f_number
            } else {
                let open = mix(a.f_number.map_or(0.0, |n| 1.0 / n), b.f_number.map_or(0.0, |n| 1.0 / n));
                (open > 0.0).then(|| 1.0 / open)
            },
        };
        let turn_in = |r: &Rest| device.and_then(|d| r.turns.get(d)).copied().unwrap_or_default();
        let hinge_in = |r: &Rest| device.and_then(|d| r.hinges.get(d)).copied();
        let (t0, t1) = (turn_in(from), self.turn_or_upright(device));
        let (f0, s0) = (t0.flip_angle_near(0.0), t0.spin_angle_near(0.0));
        let turn = camera::Turn { flip: mix(f0, t1.flip_angle_near(f0)), spin: mix(s0, t1.spin_angle_near(s0)) };
        let hinge = match (hinge_in(from), device.and_then(|d| self.hinge(d))) {
            (Some(h0), Some(h1)) => Some(mix(h0, h1)),
            (_, h1) => h1,
        };
        Moment { pose, turn, hinge, studio: Studio::lerp(from.studio, self.studio, p), progress: p }
    }

    fn turn_or_upright(&self, device: Option<&str>) -> Turn {
        device.map_or_else(Turn::default, |d| self.turn(d))
    }

    pub fn to_json(&self) -> Value {
        let turns: serde_json::Map<String, Value> = self
            .set_at
            .keys()
            .map(|d| {
                let t = self.turn(d);
                let mut v = json!({"flip": t.flipped, "spin": t.spin});
                if let Some(h) = self.hinge(d) {
                    v["hinge"] = json!(h);
                }
                (d.clone(), v)
            })
            .collect();
        let positions: serde_json::Map<String, Value> =
            self.positions.iter().map(|(d, [x, z])| (d.clone(), json!({"x_mm": x, "z_mm": z}))).collect();
        json!({"revision": self.revision, "camera": self.camera.to_json(), "studio": self.studio.to_json(), "devices": turns, "duration_ms": self.duration_ms,
               "ease": self.ease.map(Ease::name), "views": View::ALL.map(View::name), "members": self.members, "layout": self.layout.name(),
               "positions": positions, "layouts": Layout::ALL.map(Layout::name)})
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edit() -> Edit {
        Edit::default()
    }

    #[test]
    fn views_parse_by_name() {
        assert_eq!(View::parse(" Three-Quarter "), Some(View::ThreeQuarter));
        assert_eq!(View::parse("back"), Some(View::Back));
        assert_eq!(View::parse("top"), None);
        assert!(View::ALL.iter().all(|v| View::parse(v.name()) == Some(*v)));
    }

    #[test]
    fn a_view_sets_the_pose_and_parts_override_it() {
        let mut s = Scene::default();
        s.apply(&Edit { view: Some(View::Side), yaw: Some(90.0), ..edit() }).expect("apply");
        assert_eq!(s.camera, CameraPose { yaw: 90.0, ..CameraPose::preset(View::Side) });
        assert_eq!(s.revision, 1);
    }

    #[test]
    fn parts_not_given_stay() {
        let mut s = Scene::default();
        s.apply(&Edit { zoom: Some(1.0), pan_y: Some(0.25), ..edit() }).expect("apply");
        s.apply(&Edit { yaw: Some(-10.0), ..edit() }).expect("apply");
        assert_eq!((s.camera.zoom, s.camera.pan, s.camera.yaw), (1.0, [0.0, 0.25], -10.0));
        assert_eq!(s.camera.pitch, CameraPose::default().pitch);
    }

    #[test]
    fn the_studio_is_part_of_the_scene_and_eases_with_it() {
        let mut s = Scene::default();
        let e = StudioEdit { key: Some(3.0), ..StudioEdit::default() };
        s.apply(&Edit { studio: e, duration_ms: Some(1000), ease: Some(Ease::Linear), ..edit() }).expect("apply");
        assert_eq!((s.studio.key, s.revision), (3.0, 1));
        assert_eq!(s.at(None, 500).studio.key, 2.0);
        assert_eq!(s.at(None, 1000).studio.key, 3.0);
        assert_eq!(s.to_json()["studio"]["key"], 3.0);
        s.apply(&Edit { studio: e, ..edit() }).expect("same again");
        assert_eq!(s.revision, 1, "nothing changed");
        s.apply(&Edit { reset: true, ..edit() }).expect("reset");
        assert_eq!(s.studio, Studio::default());
    }

    fn ids(v: &[&str]) -> Option<Vec<String>> {
        Some(v.iter().map(|d| (*d).to_owned()).collect())
    }

    #[test]
    fn the_scene_keeps_an_explicit_device_list_and_a_layout() {
        let mut s = Scene::default();
        assert_eq!((s.members.is_empty(), s.layout), (true, Layout::Row));
        s.apply(&Edit { members: ids(&["A", "B"]), layout: Some(Layout::Fan), ..edit() }).expect("apply");
        assert_eq!((s.members.clone(), s.layout, s.revision), (vec!["A".to_owned(), "B".to_owned()], Layout::Fan, 1));
        let j = s.to_json();
        assert_eq!((j["members"].clone(), j["layout"].clone()), (serde_json::json!(["A", "B"]), serde_json::json!("fan")));
        s.apply(&Edit { members: ids(&["A", "B"]), layout: Some(Layout::Fan), ..edit() }).expect("same again");
        assert_eq!(s.revision, 1, "nothing changed");
        s.apply(&Edit { reset: true, ..edit() }).expect("reset");
        assert_eq!((s.members.is_empty(), s.layout), (true, Layout::Row));
    }

    #[test]
    fn a_position_switches_to_free_and_is_dropped_with_its_device() {
        let mut s = Scene::default();
        s.apply(&Edit { members: ids(&["A", "B"]), layout: Some(Layout::Grid), ..edit() }).expect("apply");
        let at = BTreeMap::from([("A".to_owned(), [10.0, -20.0])]);
        s.apply(&Edit { positions: at.clone(), ..edit() }).expect("place");
        assert_eq!((s.layout, s.positions.clone()), (Layout::Free, at.clone()));
        assert_eq!(s.to_json()["positions"]["A"], serde_json::json!({"x_mm": 10.0, "z_mm": -20.0}));
        s.apply(&Edit { layout: Some(Layout::Row), ..edit() }).expect("row again");
        assert_eq!((s.layout, s.positions.clone()), (Layout::Row, at), "the positions are kept for a later free");
        s.apply(&Edit { members: ids(&["B"]), ..edit() }).expect("A leaves");
        assert!(s.positions.is_empty());
    }

    #[test]
    fn a_bad_device_list_or_position_is_refused_and_changes_nothing() {
        let mut s = Scene::default();
        s.apply(&Edit { members: ids(&["A"]), ..edit() }).expect("apply");
        let before = s.clone();
        let far = BTreeMap::from([("A".to_owned(), [layout::POSITION_LIMIT_MM * 2.0, 0.0])]);
        let nan = BTreeMap::from([("A".to_owned(), [f32::NAN, 0.0])]);
        let stranger = BTreeMap::from([("Z".to_owned(), [0.0, 0.0])]);
        let too_many: Vec<String> = (0..=layout::MAX_DEVICES).map(|i| format!("d{i}")).collect();
        for (e, want) in [
            (Edit { members: ids(&["A", "A"]), ..edit() }, "twice"),
            (Edit { members: ids(&[" "]), ..edit() }, "characters"),
            (Edit { members: Some(too_many), ..edit() }, "at most"),
            (Edit { positions: far, ..edit() }, "within"),
            (Edit { positions: nan, ..edit() }, "finite"),
            (Edit { positions: stranger, ..edit() }, "isn't in the scene"),
        ] {
            let err = s.apply(&e).expect_err("refused");
            assert!(err.contains(want), "{err}");
            assert_eq!(s, before, "{err}");
        }
    }

    #[test]
    fn limits_hold() {
        let mut s = Scene::default();
        s.apply(&Edit { pitch: Some(120.0), zoom: Some(-9.0), pan_x: Some(5.0), pan_y: Some(-5.0), one_to_one: Some(3.0), ..edit() })
            .expect("apply");
        assert_eq!(s.camera.pitch, PITCH_LIMIT_DEG);
        assert_eq!((s.camera.zoom, s.camera.pan, s.camera.one_to_one), (-ZOOM_LIMIT, [PAN_LIMIT[0], -PAN_LIMIT[1]], 1.0));
    }

    #[test]
    fn refused_edits_change_nothing() {
        let mut s = Scene::default();
        s.apply(&Edit { zoom: Some(1.0), ..edit() }).expect("apply");
        let before = s.clone();
        assert!(s.apply(&Edit { yaw: Some(f32::NAN), zoom: Some(0.0), ..edit() }).is_err());
        assert!(s.apply(&Edit { flip: Some(true), ..edit() }).expect_err("no device").contains("say which"));
        assert!(s.apply(&Edit { device: Some(" ".into()), spin: Some(1), ..edit() }).is_err());
        assert!(s.apply(&Edit { duration_ms: Some(MAX_DURATION_MS + 1), ..edit() }).is_err());
        assert_eq!(s, before);
    }

    #[test]
    fn a_change_that_changes_nothing_keeps_the_revision() {
        let mut s = Scene::default();
        s.apply(&Edit { view: Some(View::ThreeQuarter), ..edit() }).expect("apply");
        s.apply(&Edit { device: Some("A".into()), spin: Some(4), flip: Some(false), ..edit() }).expect("apply");
        assert_eq!(s.revision, 0);
        assert!(s.turns.is_empty());
    }

    #[test]
    fn a_device_turns_by_itself() {
        let mut s = Scene::default();
        s.apply(&Edit { device: Some("A".into()), spin: Some(-1), ..edit() }).expect("apply");
        s.apply(&Edit { device: Some("A".into()), flip: Some(true), ..edit() }).expect("apply");
        s.apply(&Edit { device: Some("B".into()), spin: Some(6), ..edit() }).expect("apply");
        assert_eq!(s.turn("A"), Turn { flipped: true, spin: 3 }, "spin is absolute and keeps across a flip");
        assert_eq!(s.turn("B"), Turn { flipped: false, spin: 2 });
        assert!(s.turn("C").is_upright());
        s.apply(&Edit { device: Some("A".into()), flip: Some(false), spin: Some(0), ..edit() }).expect("apply");
        assert_eq!(s.turns.keys().collect::<Vec<_>>(), ["B"], "an upright device is forgotten");
    }

    #[test]
    fn reset_returns_the_default_scene_and_keeps_counting() {
        let mut s = Scene::default();
        s.apply(&Edit { view: Some(View::Back), device: Some("A".into()), flip: Some(true), ..edit() }).expect("apply");
        s.apply(&Edit { reset: true, ..edit() }).expect("apply");
        assert_eq!((s.camera, s.turns.len(), s.revision), (CameraPose::default(), 0, 2));
        s.apply(&Edit { reset: true, yaw: Some(5.0), ..edit() }).expect("apply");
        assert_eq!(s.camera.yaw, 5.0, "a reset with parts applies them on the default");
    }

    #[test]
    fn the_duration_belongs_to_its_change() {
        let mut s = Scene::default();
        s.apply(&Edit { yaw: Some(1.0), duration_ms: Some(800), ..edit() }).expect("apply");
        assert_eq!(s.duration_ms, Some(800));
        s.apply(&Edit { yaw: Some(2.0), ..edit() }).expect("apply");
        assert_eq!(s.duration_ms, None);
    }

    #[test]
    fn the_ease_belongs_to_its_change() {
        let mut s = Scene::default();
        s.apply(&Edit { yaw: Some(1.0), ease: Some(Ease::Linear), ..edit() }).expect("apply");
        assert_eq!((s.ease, s.to_json()["ease"].clone()), (Some(Ease::Linear), json!("linear")));
        s.apply(&Edit { yaw: Some(1.0), ease: Some(Ease::InCubic), ..edit() }).expect("nothing moves");
        assert_eq!(s.ease, Some(Ease::Linear), "a change that changes nothing keeps the last one's");
        s.apply(&Edit { yaw: Some(2.0), ..edit() }).expect("apply");
        assert_eq!((s.ease, s.to_json()["ease"].clone()), (None, Value::Null));
    }

    #[test]
    fn a_moment_follows_the_change_along_its_curve() {
        let mut s = Scene::default();
        s.apply(&Edit { view: Some(View::Front), duration_ms: Some(0), ..edit() }).expect("apply");
        s.apply(&Edit { yaw: Some(100.0), pitch: Some(40.0), duration_ms: Some(1000), ease: Some(Ease::Linear), ..edit() }).expect("apply");
        let at = |ms| s.at(None, ms);
        assert_eq!(at(0).pose, CameraPose::preset(View::Front), "it sets off from where the scene rested");
        assert_eq!((at(250).pose.yaw, at(250).pose.pitch, at(250).progress), (25.0, 10.0, 0.25), "linear: a quarter at a quarter");
        assert_eq!(at(1000).pose, s.camera);
        assert_eq!(at(5000).pose, s.camera, "past its end it rests");
        // The same change in-cubic is behind linear at a quarter; out-cubic ahead.
        for (ease, behind) in [(Ease::InCubic, true), (Ease::OutCubic, false)] {
            let mut e = s.clone();
            e.ease = Some(ease);
            let y = e.at(None, 250).pose.yaw;
            assert_eq!(y < 25.0, behind, "{ease:?}: {y}");
            assert!((y - 100.0 * ease.apply(0.25)).abs() < 1e-3);
        }
        // No ease named: the window's own from rest, in-out; no duration named: its own pace.
        let mut d = s.clone();
        (d.ease, d.duration_ms) = (None, None);
        assert!((d.at(None, DEFAULT_DURATION_MS / 2).pose.yaw - 50.0).abs() < 1e-3);
        assert_eq!(d.at(None, DEFAULT_DURATION_MS).pose, s.camera);
        assert_eq!(Scene::default().at(None, 0).pose, CameraPose::default(), "a scene that never changed is still");
    }

    #[test]
    fn a_moment_turns_and_folds_the_short_way() {
        let mut s = Scene::default();
        s.apply(&Edit { yaw: Some(350.0), duration_ms: Some(0), ..edit() }).expect("apply");
        s.apply(&Edit { yaw: Some(10.0), ease: Some(Ease::Linear), duration_ms: Some(100), ..edit() }).expect("apply");
        assert!((s.at(None, 50).pose.yaw - 360.0).abs() < 1e-3, "through 0, not back the long way");
        let d = Some("F");
        s.apply(&Edit { device: Some("F".into()), hinge: Some(0.0), ..edit() }).expect("apply");
        s.apply(&Edit {
            device: Some("F".into()),
            flip: Some(true),
            hinge: Some(180.0),
            ease: Some(Ease::Linear),
            duration_ms: Some(1000),
            ..edit()
        })
        .expect("apply");
        let mid = s.at(d, 500);
        assert!((mid.turn.flip.abs() - FRAC_PI_2).abs() < 1e-4, "half a flip: {mid:?}");
        assert_eq!(mid.hinge, Some(90.0));
        assert_eq!(s.at(d, 1000).turn, describe::turn_of(s.turn("F")));
        assert_eq!(s.at(Some("G"), 500).turn, camera::Turn::default(), "another device stays upright");
        // A hinge set by this change alone has nothing to move from: it is drawn where it is set.
        s.apply(&Edit { device: Some("H".into()), hinge: Some(120.0), duration_ms: Some(1000), ..edit() }).expect("apply");
        assert_eq!(s.at(Some("H"), 0).hinge, Some(120.0));
    }

    #[test]
    fn the_turns_are_bounded_and_a_real_device_always_fits() {
        let mut s = Scene::default();
        for i in 0..MAX_TURNS + 50 {
            s.apply(&Edit { device: Some(format!("made-up-{i}")), flip: Some(true), ..edit() }).expect("apply");
        }
        assert_eq!(s.turns.len(), MAX_TURNS);
        s.apply(&Edit { device: Some("real".into()), flip: Some(true), ..edit() }).expect("a full table doesn't refuse a device");
        assert!(s.turn("real").flipped);
        assert!(s.turn("made-up-0").is_upright() && s.turn("made-up-305").flipped, "the longest-set went, the latest stayed");
        s.apply(&Edit { device: Some("made-up-60".into()), spin: Some(1), ..edit() }).expect("set again: now the newest");
        s.apply(&Edit { device: Some("real2".into()), flip: Some(true), ..edit() }).expect("apply");
        assert!(s.turn("made-up-60").spin == 1, "a device set again isn't the oldest");
    }

    #[test]
    fn a_device_id_is_checked() {
        let mut s = Scene::default();
        for bad in ["x".repeat(MAX_ID_LEN + 1), "a\nb".to_owned()] {
            assert!(s.apply(&Edit { device: Some(bad), flip: Some(true), ..edit() }).is_err());
        }
        assert!(s.turns.is_empty());
    }

    #[test]
    fn the_pan_limit_is_the_slots_up_to_a_ceiling() {
        assert_eq!(pan_x_limit(1.0), PAN_LIMIT_Y);
        assert_eq!(pan_x_limit(0.3), PAN_LIMIT_Y, "a tall slot has no more than the square one");
        assert_eq!(pan_x_limit(3.0), 1.5);
        assert_eq!(pan_x_limit(40.0), PAN_X_MAX);
        let mut s = Scene::default();
        s.apply(&Edit { pan_x: Some(pan_x_limit(40.0)), ..edit() }).expect("apply");
        assert_eq!(s.camera.pan[0], pan_x_limit(40.0), "the widest slot's pan survives the scene's clamp");
    }

    #[test]
    fn angles_go_the_short_way_and_round_trip() {
        for flipped in [false, true] {
            for spin in 0..4u8 {
                let t = Turn { flipped, spin };
                for from in [0.0, 7.0, -13.0, 40.0] {
                    let (f, r) = (t.flip_angle_near(from), t.spin_angle_near(from));
                    assert!((f - from).abs() <= PI + 1e-3 && (r - from).abs() <= PI + 1e-3, "{t:?} from {from}");
                    assert_eq!(Turn::from_angles(f, r), t);
                }
            }
        }
        assert!((Turn { flipped: false, spin: 1 }.spin_angle_near(0.0) + FRAC_PI_2).abs() < 1e-6, "clockwise is negative");
    }

    #[test]
    fn json_names_everything_a_client_can_set() {
        let mut s = Scene::default();
        s.apply(&Edit { device: Some("A".into()), spin: Some(1), ..edit() }).expect("apply");
        let j = s.to_json();
        assert_eq!(j["devices"]["A"], json!({"flip": false, "spin": 1}));
        assert_eq!(j["camera"]["yaw"], 28.0);
        assert_eq!(j["views"][0], "three_quarter");
    }

    #[test]
    fn the_lens_is_set_held_to_its_limits_and_kept_by_a_view() {
        let mut s = Scene::default();
        assert_eq!((s.camera.lens_mm, s.camera.focus, s.camera.f_number), (camera::DEFAULT_LENS_MM, Focus::SCREEN, None));
        s.apply(&Edit { lens_mm: Some(85.0), focus: Some(Focus::DEVICE), f_number: Some(2.0), ..edit() }).expect("apply");
        assert_eq!((s.camera.lens_mm, s.camera.focus, s.camera.f_number, s.revision), (85.0, Focus::DEVICE, Some(2.0), 1));
        s.apply(&Edit { view: Some(View::Side), ..edit() }).expect("a view");
        assert_eq!((s.camera.yaw, s.camera.lens_mm, s.camera.f_number), (105.0, 85.0, Some(2.0)), "a view keeps the lens");
        s.apply(&Edit { lens_mm: Some(5000.0), f_number: Some(0.5), ..edit() }).expect("past the limits");
        assert_eq!((s.camera.lens_mm, s.camera.f_number), (camera::LENS_MAX_MM, Some(camera::F_NUMBER_MIN)));
        s.apply(&Edit { f_number: Some(0.0), ..edit() }).expect("a pinhole");
        assert_eq!(s.camera.f_number, None);
        let before = s.clone();
        for e in [
            Edit { lens_mm: Some(0.0), ..edit() },
            Edit { lens_mm: Some(f32::INFINITY), ..edit() },
            Edit { f_number: Some(-1.0), ..edit() },
            Edit { focus: Some(Focus { mm: f32::NAN, ..Focus::SCREEN }), ..edit() },
        ] {
            assert!(s.apply(&e).is_err(), "{e:?}");
        }
        assert_eq!(s, before);
        s.apply(&Edit { reset: true, ..edit() }).expect("reset");
        assert_eq!(s.camera, CameraPose::default(), "a reset returns the default lens");
    }

    #[test]
    fn a_focus_is_named_or_a_distance_and_reads_back_as_it_was_named() {
        assert_eq!(parse_focus(Some(" Screen"), None), Ok(Some(Focus::SCREEN)));
        assert_eq!(parse_focus(Some("device"), None), Ok(Some(Focus::DEVICE)));
        assert_eq!(parse_focus(None, Some(240.0)), Ok(Some(Focus::at_mm(240.0))));
        assert_eq!(parse_focus(None, None), Ok(None));
        assert!(parse_focus(Some("sky"), None).expect_err("unknown").contains("screen and device"));
        assert!(parse_focus(Some("screen"), Some(1.0)).expect_err("both").contains("not both"));
        assert!(parse_focus(None, Some(0.0)).is_err() && parse_focus(None, Some(f64::NAN)).is_err());
        assert_eq!(focus_json(Focus::SCREEN), json!("screen"));
        assert_eq!(focus_json(Focus::DEVICE), json!("device"));
        assert_eq!(focus_json(Focus::at_mm(240.0)), json!(240.0));
        assert_eq!(focus_json(Focus::lerp(Focus::SCREEN, Focus::at_mm(200.0), 0.5)), json!({"screen": 0.5, "device": 0.0, "mm": 100.0}));
        let mut s = Scene::default();
        s.apply(&Edit { focus: Some(Focus::at_mm(300.0)), f_number: Some(4.0), ..edit() }).expect("apply");
        let j = s.to_json();
        assert_eq!((j["camera"]["focus"].clone(), j["camera"]["f_number"].clone()), (json!(300.0), json!(4.0)));
        assert_eq!(Scene::default().to_json()["camera"]["f_number"], Value::Null);
    }

    #[test]
    fn a_moment_pulls_focus_and_opens_the_lens_along_the_change() {
        let mut s = Scene::default();
        s.apply(&Edit { f_number: Some(4.0), duration_ms: Some(0), ..edit() }).expect("open");
        s.apply(&Edit {
            focus: Some(Focus::DEVICE),
            f_number: Some(2.0),
            lens_mm: Some(100.0),
            duration_ms: Some(1000),
            ease: Some(Ease::Linear),
            ..edit()
        })
        .expect("pull");
        let mid = s.at(None, 500).pose;
        assert_eq!(mid.focus, Focus::lerp(Focus::SCREEN, Focus::DEVICE, 0.5));
        assert!((mid.lens_mm - (camera::DEFAULT_LENS_MM + 100.0) / 2.0).abs() < 1e-3);
        // The pupil opens straight: halfway from f/4 to f/2 is 1 / (3/8).
        assert!((mid.f_number.expect("open") - 8.0 / 3.0).abs() < 1e-4, "{mid:?}");
        assert_eq!(s.at(None, 1000).pose, s.camera);
        s.apply(&Edit { f_number: Some(0.0), duration_ms: Some(1000), ease: Some(Ease::Linear), ..edit() }).expect("close");
        assert!((s.at(None, 500).pose.f_number.expect("still open") - 4.0).abs() < 1e-4, "half a pupil on the way to none");
        assert_eq!(s.at(None, 1000).pose.f_number, None);
    }

    #[test]
    fn a_device_keeps_its_drawn_hinge() {
        let mut s = Scene::default();
        s.apply(&Edit { device: Some("F".into()), hinge: Some(120.0), ..edit() }).expect("apply");
        assert_eq!((s.hinge("F"), s.hinge("G"), s.revision), (Some(120.0), None, 1));
        assert!(s.turn("F").is_upright(), "a hinge turns nothing");
        s.apply(&Edit { device: Some("F".into()), spin: Some(1), ..edit() }).expect("apply");
        assert_eq!(s.hinge("F"), Some(120.0), "a turn keeps the hinge");
        assert_eq!(s.to_json()["devices"]["F"], json!({"flip": false, "spin": 1, "hinge": 120.0}));
        s.apply(&Edit { device: Some("F".into()), spin: Some(0), ..edit() }).expect("apply");
        assert_eq!(s.to_json()["devices"]["F"], json!({"flip": false, "spin": 0, "hinge": 120.0}), "upright, it stays for its hinge");
        s.apply(&Edit { device: Some("F".into()), hinge: Some(120.0), ..edit() }).expect("the same again");
        assert_eq!(s.revision, 3, "nothing moved");
        s.apply(&Edit { reset: true, ..edit() }).expect("reset");
        assert_eq!((s.hinge("F"), s.to_json()["devices"].as_object().map(|m| m.len())), (None, Some(0)));
    }

    #[test]
    fn a_hinge_is_checked_and_for_one_device() {
        let mut s = Scene::default();
        for (e, want) in [
            (Edit { hinge: Some(90.0), ..edit() }, "say which one"),
            (Edit { device: Some("F".into()), hinge: Some(f32::NAN), ..edit() }, "finite"),
            (Edit { device: Some("F".into()), hinge: Some(-1.0), ..edit() }, "0 to 360"),
            (Edit { device: Some("F".into()), hinge: Some(361.0), ..edit() }, "0 to 360"),
        ] {
            let err = s.apply(&e).expect_err("refused");
            assert!(err.contains(want), "{e:?}: {err}");
        }
        assert_eq!(s, Scene::default());
    }

    #[test]
    fn hinges_share_the_turns_bound() {
        let mut s = Scene::default();
        for i in 0..MAX_TURNS + 10 {
            s.apply(&Edit { device: Some(format!("d{i}")), hinge: Some(90.0), ..edit() }).expect("apply");
        }
        assert_eq!(s.hinges.len(), MAX_TURNS);
        assert_eq!((s.hinge("d0"), s.hinge(&format!("d{}", MAX_TURNS + 9))), (None, Some(90.0)), "the longest-set went");
    }
}
