//! The 3D device view (#151, #152): the selected device's body (`sim_body::body`) drawn in
//! perspective with depth and 4x MSAA, shaded as the glass and metal it is made of under a soft
//! studio with a contact shadow beneath it (#590), with the live screen on its screen face. ⌘3 toggles it; `SIMEE_VIEW=3d` starts with it on.
//!
//! The screen texture is the flat view's own picture: the view keeps the flat screen element
//! where it always is and lays an effect slot over the stage that asks Rune for a backdrop copy
//! (`El::effect_backdrop`). The compositor ([`gpu::Scene`]) renders the body into its own MSAA and
//! depth targets, sampling the screen element's rect of that copy, and draws the result into the
//! slot, which hides the flat screen. So whatever the flat view shows (an iOS IOSurface sampled
//! in place, Android's frames, a turned panel, an iPhone Duo's screen in use) is on the body,
//! with no CPU copy of any pixel: the copy is one GPU texture copy per drawn frame.
//! (`Frame::surface_texture` imports a `NativeSurface`'s texture, but only for the iOS IOSurface;
//! the backdrop copy serves every device alike, so it stays the one path.)
//!
//! Both of Rune's backends draw it: its native Metal backend (macOS's default) has depth
//! attachments and MSAA resolves since anomalyco/rune#2563 (simee#193), and wgpu's
//! (`SIMEE_GPU_BACKEND=wgpu`) always had them. With the view off the window draws exactly as
//! without it.
//!
//! The user moves the camera (#155, [`View`]): a drag beside the drawn screen orbits, ⇧-drag or a
//! two-finger trackpad drag pans, a mouse wheel, ⌘-scroll or a pinch zooms. A drag that starts on
//! the drawn screen is the device's ([`pick`](mod@pick): the pointer's ray cast at the drawn screen, #1220) unless ⌥ is held;
//! the pointer is an open hand wherever a drag moves the camera. Keys and the toolbar reach the
//! saved views ([`Command`]), each an eased [`Motion`] of one [`Camera`] value; the device's own
//! [`Turn`] (flipped, spun) moves the same way. Nothing runs while nothing moves: `poll` asks for
//! frames only while a motion is on its way. One device, or a pair (#506): a second
//! body stands beside the first at its real size ([`Companion`], `docs/desktop.md`); arranging more is #155's part 3.
//! A foldable's hinge ([`hinge`], #154): a slider over the stage and an open/closed toggle set
//! one target angle, the drawn hinge eases to it along the hinge's own rotation (each panel
//! carrying its half of the live screen), the angle goes to the device through the API's `fold`,
//! and the device's own fold changes move the drawn hinge. The same path for every foldable body.

// Live Rust editing (`hot`) runs the spec without a compositor.
#![cfg_attr(feature = "hot", allow(dead_code))]

mod camera;
pub mod environment;
pub mod follow;
mod gpu;
mod gputime;
mod layout;
mod motion;
pub mod pane_env;
mod pick;
pub mod script;

pub use sim_body::hinge;
pub use sim_body::screen_hold;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};

use rune::tok::{radius, type_};
use rune::{
    Color, Cursor, Drag, El, GesturePhase, Key, KeyEvent, MagnifyEvent, Mods, Phase, PointerEvent, RotateEvent, Tx, WheelEvent, col, el,
    row, text,
};
use sim_body::body::{self, Body, Detail, Display};
use sim_body::environment::Quality;
use sim_core::form_factor::FormFactor;
use sim_core::rotation::Rotation;

pub use camera::{Camera, Preset, Studio, Turn};
use gpu::Mate;
pub use gpu::Scene;
#[cfg(test)]
pub use gpu::project;
pub use motion::{DURATION, Motion};
pub use pick::Target;
use pick::{Pick, Surface};
// The body's placement, the stage's margins and the screen's roll are the API's too (#156): one
// rule for the window and for `scene_describe`/`scene_render`.
#[cfg(test)]
pub use sim_body::scene::frame::fixed_panel;
pub use sim_body::scene::frame::{Placement, fit, margin, place};
// The roll the shader and the picker apply; the window's own code reaches it through `pick`.
#[cfg(test)]
pub use sim_body::scene::frame::frame_uv;

use crate::{Input, State};

/// The slot's `El::effect` mark.
const MARK: u32 = 152;

/// What ⌘3 says where no compositor draws the scene (live Rust editing runs without one).
pub const UNAVAILABLE: &str = "The 3D view needs the scene's compositor, which live Rust editing (the hot feature) runs without";
/// What ⌘3 says once the view is on, in this host's keys: "⌘0 face on" on macOS, "Ctrl+0 face
/// on" on Windows (#2015).
pub fn on() -> String {
    use crate::shortcut_label::{FACE_ON, FLIP, label, modifier_on, shown};
    let (shift, alt) = (modifier_on(shown(), "shift"), modifier_on(shown(), "alt"));
    let views = ["mod+1", "mod+2", "mod+4", "mod+5"].map(label).join(" ");
    let (face, flip, left, right) = (FACE_ON.label(), FLIP.label(), label("mod+["), label("mod+]"));
    format!(
        "3D view on: drag beside the device to orbit, {shift}-drag to pan, scroll or pinch to zoom; {face} face on, \
         {views} 3/4, front, side, back, {flip} flip, {left} {right} turn; touches on its screen reach the device, {alt}-drag there to orbit"
    )
}

/// [`on()`] as macOS says it, which tests that don't pick a host compare with.
#[cfg(test)]
pub const ON: &str = "3D view on: drag beside the device to orbit, ⇧-drag to pan, scroll or pinch to zoom; ⌘0 face on, \
                      ⌘1 ⌘2 ⌘4 ⌘5 3/4, front, side, back, ⌘F flip, ⌘[ ⌘] turn; touches on its screen reach the device, ⌥-drag there to orbit";
/// The body row of an iPhone's CarPlay display (a car head unit, `sim_body::body`'s car rows):
/// drawn while the display shows ([`body_for`]). Without that row the view stays flat.
pub const CARPLAY_BODY: &str = "CarPlay-800x480";
/// The id of the head unit that stands beside an iPhone in the `carplay-pair` scene (#506): the
/// [`CARPLAY_BODY`]'s unit without its cabin, which would make the phone a speck beside it.
pub const PAIR_BODY: &str = body::PAIR_UNIT;
/// What ⌘3 says for a device with no body: the form factors that have one ([`body::has_body`]).
pub static NO_BODY: LazyLock<String> = LazyLock::new(|| no_body(body::has_body));

/// "The 3D view has bodies for …", listing the form factors `has` says have one.
fn no_body(has: impl Fn(FormFactor) -> bool) -> String {
    let names: Vec<&str> = FormFactor::ALL
        .into_iter()
        .filter(|f| has(*f))
        .map(|f| match f {
            FormFactor::Phone => "phones",
            FormFactor::Tablet => "tablets",
            FormFactor::Foldable => "foldables",
            FormFactor::Watch => "watches",
            FormFactor::Tv => "TVs",
            FormFactor::Auto => "car head units",
            FormFactor::Vision => "XR headsets and glasses",
        })
        .collect();
    match names.split_last() {
        Some((last, [])) => format!("The 3D view has bodies for {last}"),
        Some((last, rest)) => format!("The 3D view has bodies for {} and {last}", rest.join(", ")),
        None => "The 3D view has no device bodies".into(),
    }
}

/// Whether this process has the scene's compositor, set once in `main` before the window opens
/// (live Rust editing has none; tests leave it false unless they set it).
static SUPPORTED: AtomicBool = AtomicBool::new(false);

pub fn set_supported(on: bool) {
    SUPPORTED.store(on, Ordering::Relaxed);
}

/// Whether this process has the scene's compositor ([`set_supported`]): a pop-out's 3D panes draw
/// only then (#1459).
pub fn supported() -> bool {
    SUPPORTED.load(Ordering::Relaxed)
}

/// [`detail`] for a window with no detail of its own (a pop-out's panes, #1459): the process's.
pub fn default_detail(body: &Body) -> Detail {
    detail_for(asked().detail, software(), body)
}

/// What the process asked of every scene it draws: `SIMEE_SCENE_DETAIL` and `SIMEE_SCENE_QUALITY`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Asked {
    pub detail: Option<Detail>,
    pub quality: Option<Quality>,
}

impl Asked {
    /// From the two variables' values; anything unreadable leaves that choice to the renderer.
    pub fn from_vars(detail: Option<&str>, quality: Option<&str>) -> Asked {
        Asked { detail: parse_detail(detail), quality: parse_quality(quality) }
    }

    /// A window's own choices ([`Toggle::detail`], [`Toggle::quality`]: a scene's), else these.
    fn under(self, t: &Toggle) -> Asked {
        Asked { detail: t.detail.or(self.detail), quality: t.quality.or(self.quality) }
    }
}

/// The process's [`Asked`], read once. Kept out of [`State`] so a headless scene that sets its
/// own [`Toggle`] still draws at what the process asked (#1551). Unit tests ask nothing, whatever
/// the developer's shell exports (#1587): a test that wants a choice passes its own [`Asked`].
fn asked() -> Asked {
    if cfg!(test) {
        return Asked::default();
    }
    static ASKED: LazyLock<Asked> = LazyLock::new(|| {
        let var = |k| std::env::var(k).ok();
        Asked::from_vars(var("SIMEE_SCENE_DETAIL").as_deref(), var("SIMEE_SCENE_QUALITY").as_deref())
    });
    *ASKED
}

/// Whether the compositor found it is drawing in software (a CPU adapter: Mesa's lavapipe, WARP),
/// set before a frame on a new device builds its jobs, so its first frame is meshed and shaded
/// as every later one (#1551). Software gets [`Detail::Low`] unless asked otherwise.
static SOFTWARE: AtomicBool = AtomicBool::new(false);

pub fn set_software(on: bool) {
    SOFTWARE.store(on, Ordering::Relaxed);
}

/// Whether the process is rendering a take (a frame-exact clip, not real time): it draws at its
/// scripted detail and quality whatever the adapter costs, so a CPU adapter's step-down is off.
/// A headless `--scene-script` run is one (`type_ramp::is_take`, the headless `demo render`
/// path, #3658), and `SIMEE_SCENE_TAKE=1` makes any run one, read once; a unit test is never one.
fn take() -> bool {
    if cfg!(test) {
        return false;
    }
    static TAKE: LazyLock<bool> =
        LazyLock::new(|| take_asked(std::env::var("SIMEE_SCENE_TAKE").ok().as_deref(), crate::type_ramp::is_take()));
    *TAKE
}

/// [`take`] with its inputs: the variable's value and whether the arguments are a scripted run.
fn take_asked(var: Option<&str>, scripted: bool) -> bool {
    scripted || var.is_some_and(|v| matches!(v.trim(), "1" | "true"))
}

/// Whether the scene steps down for a CPU adapter: it is on one and no take is rendering.
fn software() -> bool {
    steps_down(SOFTWARE.load(Ordering::Relaxed), take())
}

/// [`software`] with its inputs: a take keeps its scripted quality on a CPU adapter.
fn steps_down(cpu_adapter: bool, take: bool) -> bool {
    cpu_adapter && !take
}

/// How finely the scene meshes its bodies: what was asked for (a scene's own, else
/// `SIMEE_SCENE_DETAIL=low|high`), else [`Detail::Low`] for a body with small parts (a car interior: a hundred
/// parts) when drawing in software, and [`Detail::High`] otherwise: a GPU draws them at 60 fps, a
/// CPU does not, but a phone's corners cost a CPU nothing worth the change.
pub fn detail(s: &State, body: &Body) -> Detail {
    detail_with(s, asked(), software(), body)
}

/// [`detail`] with the process's choices and the renderer's kind as inputs.
fn detail_with(s: &State, process: Asked, software: bool, body: &Body) -> Detail {
    detail_for(process.under(&s.scene.view3d).detail, software, body)
}

/// [`detail`] with its inputs: what was asked for, and whether the renderer is a CPU.
fn detail_for(asked: Option<Detail>, software: bool, body: &Body) -> Detail {
    asked.unwrap_or(if software && body.has_small_parts() { Detail::Low } else { Detail::High })
}

/// The quality a body's materials draw at when it isn't the environment's (the shader's
/// `quality`; `None` follows the environment, high without one): what was asked for (a scene's
/// own, else `SIMEE_SCENE_QUALITY`), else low with the low mesh, or on a CPU adapter for a body with small
/// parts even when the High mesh was asked for (`SIMEE_SCENE_DETAIL=high` asks for the mesh, not
/// for the leather's grain and the cabin's glow at a CPU's frame rate, #1532).
pub fn quality(s: &State, body: &Body, detail: Detail) -> Option<Quality> {
    quality_with(s, asked(), detail, software(), body)
}

/// [`quality`] with the process's choices and the renderer's kind as inputs.
fn quality_with(s: &State, process: Asked, detail: Detail, software: bool, body: &Body) -> Option<Quality> {
    quality_for(process.under(&s.scene.view3d).quality, detail, software, body)
}

/// [`quality`] for a window with no quality of its own (a pop-out's panes): the process's.
pub fn default_quality(body: &Body, detail: Detail) -> Option<Quality> {
    quality_for(asked().quality, detail, software(), body)
}

/// [`quality`] with its inputs: what was asked for, the mesh's detail and whether the renderer is a CPU.
fn quality_for(asked: Option<Quality>, detail: Detail, software: bool, body: &Body) -> Option<Quality> {
    asked.or((detail == Detail::Low || (software && body.has_small_parts())).then_some(Quality::Low))
}

/// `SIMEE_SCENE_QUALITY`: `low`, `medium` or `high`; anything else leaves it to the renderer.
pub fn parse_quality(v: Option<&str>) -> Option<Quality> {
    Quality::parse(v?).ok()
}

/// `SIMEE_SCENE_DETAIL`: `low` or `high`; anything else leaves it to the renderer.
pub fn parse_detail(v: Option<&str>) -> Option<Detail> {
    match v?.trim().to_ascii_lowercase().as_str() {
        "low" => Some(Detail::Low),
        "high" => Some(Detail::High),
        _ => None,
    }
}

/// The 3D view's own window state ([`crate::State::scene`]): its switch, the environment it
/// lights the device with, a foldable's hinge, the API scene it follows, its pointer, and a
/// second device beside the first.
#[derive(Default)]
pub struct Live {
    /// The 3D device view's switch, and the view itself.
    pub view3d: Toggle,
    /// The environment the 3D view lights the device with (#1378).
    pub envfx: environment::Live,
    /// The 3D view's hinge of the selected foldable, and its angles on their way to the device
    /// ([`Hinge`], #154).
    pub hinge: Hinge,
    /// The API's scene this window follows (#156).
    pub follow: follow::Follow,
    /// The 3D slot's pointer: the device's drag in progress and the stylus over it (#1220).
    pub pointer: Pointer,
    /// The second device standing beside the selected one in the 3D view (a head unit showing
    /// the iPhone's CarPlay screen), when there is one ([`Companion`]).
    pub companion: Option<Companion>,
    /// A headless run's `--scene-script` while it plays ([`script`], #2153).
    pub script: Option<script::Run>,
}

/// The 3D view's switch, and the view itself.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Toggle {
    /// Asked for (⌘3, `SIMEE_VIEW=3d`) where the compositor can draw it.
    pub on: bool,
    /// The compositor is there to draw it.
    pub supported: bool,
    /// The view it started in (`SIMEE_SCENE_CAMERA`).
    pub preset: Preset,
    /// The camera and the device's turn, kept while the view is off.
    pub view: View,
    /// How finely this window's bodies are meshed, when a scene asks; else the process's
    /// `SIMEE_SCENE_DETAIL` ([`Asked`]), else [`detail`] chooses.
    pub detail: Option<Detail>,
    /// The quality this window's bodies' materials draw at, when a scene asks; else the
    /// process's `SIMEE_SCENE_QUALITY` ([`Asked`]), else [`quality`] chooses.
    pub quality: Option<Quality>,
    /// ⌘3 asked for the 3D view while a headset (a Vision Pro, Android XR) was on screen. Until
    /// then a headset shows flat even with the view on: its screen is what matters, and ⌘ with the
    /// mouse turns its head there (`crate::vision_nav`).
    pub headsets: bool,
}

impl Toggle {
    /// From `SIMEE_VIEW` and `SIMEE_SCENE_CAMERA`; a status line when 3D was asked for and can't be drawn.
    pub fn from_env(view: Option<&str>, camera: Option<&str>, supported: bool) -> (Toggle, Option<String>) {
        let asked = view.is_some_and(|v| v.trim().eq_ignore_ascii_case("3d"));
        let preset = camera::preset_from_env(camera);
        let t = Toggle { on: asked && supported, supported, preset, view: View::new(preset), detail: None, quality: None, headsets: false };
        (t, (asked && !supported).then(|| UNAVAILABLE.to_string()))
    }

    /// The process's own settings (its detail and quality are [`Asked`]'s, read where they're used).
    pub fn from_process() -> (Toggle, Option<String>) {
        let var = |k| std::env::var(k).ok();
        Toggle::from_env(var("SIMEE_VIEW").as_deref(), var("SIMEE_SCENE_CAMERA").as_deref(), SUPPORTED.load(Ordering::Relaxed))
    }

    /// ⌘3: turns it on or off, or says why it can't.
    pub fn flip(&mut self) -> Option<String> {
        if !self.supported {
            return Some(UNAVAILABLE.into());
        }
        self.on = !self.on;
        None
    }
}

/// A change of view a key or a toolbar button asks for. Each animates ([`DURATION`]) from
/// wherever the view is, interrupting any change still running.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Command {
    /// ⌘0 and the toolbar's Face on: the screen at 1:1 where the flat view draws it, the device
    /// turned back upright and to the front.
    FaceOn,
    /// A saved view of the camera (the device keeps its turn): ⌘1 3/4, ⌘2 front, ⌘4 side, ⌘5 back.
    View(Preset),
    /// ⌘F and the toolbar's Flip: the device turns over to its back, and again to its front.
    Flip,
    /// ⌘] a quarter turn clockwise in the scene, ⌘[ counter-clockwise: the body only, not the
    /// guest's orientation (Rotate turns that).
    Spin(i32),
}

impl Command {
    /// The command a window shortcut is, if any (⌘3 is the toggle, so the views skip it).
    pub fn for_key(k: &KeyEvent) -> Option<Command> {
        let Key::Command(c) = k.key else { return None };
        if k.mods.shift || k.mods.alt {
            return None;
        }
        Some(match c {
            '0' => Command::FaceOn,
            '1' => Command::View(Preset::ThreeQuarter),
            '2' => Command::View(Preset::Front),
            '4' => Command::View(Preset::Side),
            '5' => Command::View(Preset::Back),
            'f' => Command::Flip,
            '[' => Command::Spin(-1),
            ']' => Command::Spin(1),
            _ => return None,
        })
    }
}

/// What a press on the slot is moving.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Grab {
    /// The camera round the body, with the pointer travel already applied (points).
    Orbit([f32; 2]),
    Pan([f32; 2]),
    /// It started on the drawn screen: the device's (#1220), so the camera stays.
    Screen,
}

/// The 3D view's camera and device transform, and the input that moves them (see the module
/// docs). Each is its own [`Motion`] track (the camera, the flip, the spin), read at `clock`, the
/// window's clock at the last `poll`, so the compositor draws what `poll` last saw; a change on
/// one track never stops or re-times another.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct View {
    pub camera: Motion<Camera>,
    /// The device's [`Turn`], a track each: turned over, and rolled about the view axis.
    pub flip: Motion<f32>,
    pub spin: Motion<f32>,
    /// The studio light (#2157): the scene's, eased like the camera.
    pub studio: Motion<Studio>,
    pub clock: f64,
    /// A motion was on its way at the last step, so the next one draws its end.
    moving: bool,
    grab: Option<Grab>,
    /// The slot's size, points (what a pan's points are a fraction of).
    pub slot: [f32; 2],
    /// The pointer is over the drawn screen (no open hand there).
    pub over_screen: bool,
    /// The screen shown faces -z, so the camera looks from behind at every yaw (a folded book's
    /// cover screen): set from the state before a spin, which turns the way it looks.
    pub back: bool,
    /// The user's own scroll is under way: macOS momentum after it carries the camera on, but
    /// stops counting once a change of view or a grab takes over.
    scrolling: bool,
}

/// Zoom per point of a precise scroll, as Rune's Ctrl + wheel zoom: `1 + dy / 200`.
const ZOOM_PER_POINT: f32 = 1.0 / 200.0;

impl View {
    pub fn new(preset: Preset) -> View {
        View { camera: Motion::still(Camera::preset(preset)), ..View::default() }
    }

    /// A view from `camera`, still: a headless scene's own angle.
    pub fn from(camera: Camera) -> View {
        View { camera: Motion::still(camera), ..View::default() }
    }

    /// The camera and the turn as of the last step.
    /// The studio light at the view's clock.
    pub fn studio_now(&self) -> Studio {
        self.studio.at(self.clock)
    }

    pub fn camera_now(&self) -> Camera {
        self.camera.at(self.clock)
    }

    pub fn turn_now(&self) -> Turn {
        self.turn_at(self.clock)
    }

    /// The device's turn at clock `now`.
    pub fn turn_at(&self, now: f64) -> Turn {
        Turn { flip: self.flip.at(now), spin: self.spin.at(now) }
    }

    /// Where the turn is going.
    fn turn_target(&self) -> Turn {
        Turn { flip: self.flip.target(), spin: self.spin.target() }
    }

    /// 1 when the camera looks at the device's front at `now`, -1 from behind (past a quarter
    /// orbit, the back view, a back-face screen): a spin about the scene's z looks the other way
    /// round from there, so a spin asked for as seen on screen turns by this sign.
    fn spin_sign(&self, now: f64) -> f32 {
        if self.camera.at(now).world([0.0, 0.0, 1.0], self.back)[2] < 0.0 { -1.0 } else { 1.0 }
    }

    /// Starts `c` at clock `now`.
    pub fn command(&mut self, c: Command, now: f64) {
        // A change of view takes over from a scroll still coasting.
        self.scrolling = false;
        match c {
            Command::FaceOn => {
                let home = self.turn_at(now).home();
                self.camera.go(Camera::preset(Preset::Face), now, DURATION);
                self.flip.go(home.flip, now, DURATION);
                self.spin.go(home.spin, now, DURATION);
            }
            Command::View(p) => self.camera.go(Camera::preset(p), now, DURATION),
            Command::Flip => self.flip.go(self.turn_target().flip().flip, now, DURATION),
            Command::Spin(q) => {
                // Clockwise as seen on screen, from whichever side the camera is on.
                let q = if self.spin_sign(now) < 0.0 { -q } else { q };
                self.spin.go(self.turn_target().spin_by(q).spin, now, DURATION);
            }
        }
    }

    /// `poll` at clock `now`: true when the frame must draw (a motion moved, or just ended).
    pub fn step(&mut self, now: f64) -> bool {
        self.clock = now;
        let moving = self.moving();
        let changed = moving || self.moving;
        self.moving = moving;
        changed
    }

    /// A motion is still on its way at the last step: `poll` asks for the next frame.
    pub fn moving(&self) -> bool {
        self.camera.moving(self.clock) || self.flip.moving(self.clock) || self.spin.moving(self.clock)
    }

    /// One phase of a drag on the slot (a [`Drag`]'s: the pointer's `travel` since the press in
    /// slot points, the slot's `size`), with `mods` held, at clock `now`; `screen`
    /// says a press began on the drawn screen. Whether the device has the drag: a press on its
    /// screen, unless ⌥ or ⇧ is held, then every phase to its end; the camera stays.
    pub fn drag(&mut self, phase: Phase, travel: [f32; 2], size: [f32; 2], mods: Mods, now: f64, screen: bool) -> bool {
        if phase == Phase::Down {
            let grab = if mods.shift {
                Grab::Pan([0.0; 2])
            } else if !mods.alt && screen {
                Grab::Screen
            } else {
                Grab::Orbit([0.0; 2])
            };
            self.grab = Some(grab);
            // A grab holds the camera where it is: a running change stops there, and so does a
            // scroll's momentum. A device's drag keeps the mapping of the press, so the screen it
            // maps through must not move under it.
            self.camera.set(self.camera.at(now));
            self.scrolling = false;
            return grab == Grab::Screen;
        }
        let camera = self.camera.at(now);
        let device = self.grab == Some(Grab::Screen);
        match self.grab {
            Some(Grab::Orbit(done)) => {
                self.camera.set(camera.orbit(travel[0] - done[0], travel[1] - done[1]));
                self.grab = Some(Grab::Orbit(travel));
            }
            Some(Grab::Pan(done)) => {
                self.camera.set(camera.pan_by(travel[0] - done[0], travel[1] - done[1], size));
                self.grab = Some(Grab::Pan(travel));
            }
            Some(Grab::Screen) | None => {}
        }
        if phase == Phase::Up {
            self.grab = None;
        }
        device
    }

    /// The camera is being dragged (the pointer is a closed hand).
    pub fn grabbing(&self) -> bool {
        matches!(self.grab, Some(Grab::Orbit(_) | Grab::Pan(_)))
    }

    /// A wheel or two-finger scroll: a trackpad's (point-precise) pans, a mouse wheel's notches
    /// or a ⌘-scroll zoom. Momentum (macOS coasting after the fingers lift) only carries on a
    /// scroll of the user's that nothing has taken over from since: after a change of view or a
    /// grab it is dropped, so it can't stop a transition partway.
    pub fn wheel(&mut self, e: &WheelEvent, now: f64) {
        if e.momentum && !self.scrolling {
            return;
        }
        self.scrolling = true;
        let camera = self.camera.at(now);
        let next = if e.mods.cmd || !e.precise {
            camera.zoom_by((1.0 + e.dy * ZOOM_PER_POINT).max(0.1).log2())
        } else {
            camera.pan_by(e.dx, e.dy, self.slot)
        };
        self.camera.set(next);
    }

    /// A pinch: zooms by its scale.
    pub fn magnify(&mut self, e: &MagnifyEvent, now: f64) {
        let camera = self.camera.at(now);
        self.camera.set(camera.zoom_by((1.0 + e.delta).max(0.1).log2()));
    }

    /// A two-finger rotation spins the device with the fingers as seen on screen, from either
    /// side, and settles on the nearest quarter turn when they lift. Only the spin: a flip still
    /// on its way lands as it would have.
    pub fn rotate(&mut self, e: &RotateEvent, now: f64) {
        let spin = self.spin.at(now);
        match e.phase {
            GesturePhase::Began => {}
            GesturePhase::Moved => self.spin.set(spin + self.spin_sign(now) * e.degrees.to_radians()),
            GesturePhase::Ended => self.spin.go(Turn { spin, flip: 0.0 }.spin_by(0).spin, now, DURATION),
        }
    }
}

/// The head unit round an iPhone's CarPlay display of `size` pixels: the row for that size, or a
/// head unit built for it (an iOS 27 runtime's 720x480 is not the 800x480 row's screen: drawn on
/// it, the picture would stretch). A size no body fits (zero pixels) gets the standard unit.
fn carplay_body(size: (u32, u32)) -> Option<Arc<Body>> {
    body::for_carplay(size).or_else(|| body::get(CARPLAY_BODY))
}

/// The selected device's body: the table's row for its device type (an Apple identifier, an
/// AVD's `hw.device.name`) when it has one, else a generic body for its screen. An Android
/// device not running here gets the reference screen of its system image (AI glasses' own). While
/// an iPhone's CarPlay display shows in its place, the car head unit's ([`CARPLAY_BODY`]), never
/// the iPhone's.
pub fn body_for(s: &State) -> Option<Arc<Body>> {
    let d = s.selected_info()?;
    if s.carplay_shown() {
        return carplay_body(s.screen_size());
    }
    body_of(s, d)
}

/// Device `d`'s body, as [`body_for`] finds the selected one's (a split view's other panes draw
/// theirs, #1457).
pub fn body_of(s: &State, d: &sim_core::device::DeviceInfo) -> Option<Arc<Body>> {
    body_with(d, s.scan.android.as_ref())
}

/// Device `d`'s body by the rule `device_finish` checks colors by ([`body::for_listed`], #1515):
/// whether its own screen decides is the listed device's (`d`: an Android device that runs), never
/// which AVD the window holds. Then `android`, the window's read of that AVD, gives its profile
/// and hinge (an unlisted foldable folds the way its AVD says). Without that read (not made yet, a
/// headless scene's device, an AVD that can't be read) it draws the body the device has when not
/// running: the API refuses every color for an AVD it can't read, so the two can't disagree on one.
pub fn body_with(d: &sim_core::device::DeviceInfo, android: Option<&sim_android::Device>) -> Option<Arc<Body>> {
    let device = android.filter(|a| a.info.udid == d.udid);
    body::for_listed(d, || device.ok_or_else(|| format!("{}: its AVD isn't read", d.name))?.body_live())
        .unwrap_or_else(|_| body::for_device(d, None))
}

/// The body to draw when the 3D view is on and the screen is showing.
pub fn active(s: &State) -> Option<Arc<Body>> {
    (s.scene.view3d.on && s.showing_screen() && (s.scene.view3d.headsets || !headset(s))).then(|| body_for(s)).flatten()
}

/// Whether the device on screen is a headset (a Vision Pro, an Android XR headset or glasses),
/// which shows flat until ⌘3 asks for its body ([`Toggle::headsets`]).
pub fn headset(s: &State) -> bool {
    s.selected_info().is_some_and(|d| d.form_factor == Some(sim_core::form_factor::FormFactor::Vision))
}

/// Whether the screen the 3D view shows faces -z, so its camera looks from behind (a folded
/// book's cover screen): what [`View::back`] is set from before a spin.
pub fn shows_back(s: &State) -> bool {
    active(s).and_then(|b| place(&b, s.screen_size(), s.screen_rotation()).map(|p| gpu::facing_back(&b, &p))).unwrap_or(false)
}

/// The slot laid over the stage while the 3D view is on: it covers the flat screen (still laid
/// out where it always is, so Rune draws it into the backdrop copy) and takes the pointer, so a
/// click on the 3D view doesn't land on the flat screen beneath; a drag that starts on the drawn
/// screen is the device's, mapped through the projection ([`pick`](mod@pick), #1220); any other drag,
/// scrolls, pinches and rotations on it move the camera ([`View`]).
/// It tells the compositor where that screen is in the same frame: the stage's padding (`inset`,
/// points), the screen's aspect ratio and the body's [`bleed`], from which the view lays out the
/// stage's margin and centers the screen in what's left ([`screen_rect_sides`]).
pub fn slot(inset: f32, aspect: f32, [kx, ky]: [f32; 2], view: &View) -> El {
    let cursor = if view.grabbing() {
        Cursor::Grabbing
    } else if view.over_screen {
        Cursor::Default
    } else {
        Cursor::Grab
    };
    rune::effect(MARK)
        .key("scene-3d")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .effect_backdrop(true)
        .effect_data([inset, aspect, kx, ky])
        .cursor(cursor)
        .on_layout(|s: &mut State, r: [f32; 4]| s.scene.view3d.view.slot = [r[2], r[3]])
        .on_drag(|s: &mut State, d: &mut Drag, tx: &mut Tx| on_drag(s, d, tx.mods(), tx.clock()))
        .on_pointer_move_local(|s: &mut State, p: PointerEvent, tx: &mut Tx| {
            if on_pointer(s, [p.x, p.y], p.pressing) {
                tx.live_only();
            }
        })
        .on_hover_change(|s: &mut State, inside: bool, tx: &mut Tx| {
            if !inside && (s.scene.view3d.view.over_screen || s.scene.pointer.hovering) {
                leave(s);
            } else {
                tx.live_only();
            }
        })
        .on_wheel(|s: &mut State, e: WheelEvent, tx: &mut Tx| {
            s.scene.view3d.view.wheel(&e, tx.clock());
            true
        })
        .on_magnify(|s: &mut State, e: MagnifyEvent, tx: &mut Tx| {
            s.scene.view3d.view.magnify(&e, tx.clock());
            true
        })
        .on_rotate(|s: &mut State, e: RotateEvent, tx: &mut Tx| {
            s.scene.view3d.view.back = shows_back(s);
            s.scene.view3d.view.rotate(&e, tx.clock());
            true
        })
}

/// The scene as it is drawn now, for a slot of `size` points: what the pointer's rays are cast
/// into. None with the 3D view off.
pub fn pick(s: &State, size: [f32; 2]) -> Option<Pick> {
    gpu::pick(s, size)
}

/// A press on the drawn screen that the device has until it lets go: the scene as it was drawn
/// at the press, so the drag keeps its mapping while it goes on.
pub struct Touch {
    pick: Pick,
    target: Target,
    /// The face it began on: a drag that leaves the screen goes on in its plane, clamped.
    face: Surface,
    /// The last point sent, as UV in the upright frame: where a sample with no point lands.
    last: [f32; 2],
}

/// The 3D slot's pointer state, apart from the camera's [`View`] (it holds the scene, which
/// isn't `Copy`).
#[derive(Default)]
pub struct Pointer {
    /// The device's drag in progress, if the press began on its screen.
    pub touch: Option<Touch>,
    /// The stylus is hovering over the screen (so leaving it sends a `Leave`).
    pub hovering: bool,
}

/// One phase of a drag on the slot: the camera's, or the device's when the press began on the
/// drawn screen without ⌥ or ⇧ held, in which case it is `Input::Down`, `Move` and `Up` at the
/// pixel the pointer's ray reaches (`Input::Companion` on a pair's head unit).
pub(crate) fn on_drag(s: &mut State, d: &Drag, mods: Mods, now: f64) {
    let (at, size) = ([d.x, d.y], [d.w, d.h]);
    if d.phase == Phase::Down {
        s.scene.pointer.touch = None;
        if !mods.alt
            && !mods.shift
            && let Some(hit) = pick(s, size).and_then(|k| k.at(at).map(|hit| (k, hit)))
        {
            let (pick, hit) = hit;
            s.scene.pointer.touch = Some(Touch { pick, target: hit.target, face: hit.face, last: hit.uv });
        }
    }
    let device = s.scene.view3d.view.drag(d.phase, [d.dx, d.dy], size, mods, now, s.scene.pointer.touch.is_some());
    if device {
        send(s, d.phase, at);
    }
}

/// One sample of the device's drag at slot point `at`: the screen under the pointer, else the
/// press's face (clamped to its edges), else where the last one was.
fn send(s: &mut State, phase: Phase, at: [f32; 2]) {
    let Some(mut touch) = s.scene.pointer.touch.take() else { return };
    let uv = touch
        .pick
        .at(at)
        .filter(|hit| hit.target == touch.target)
        .map(|hit| hit.uv)
        .or_else(|| touch.pick.on_face(touch.face, at))
        .unwrap_or(touch.last);
    touch.last = uv;
    let size = match touch.target {
        Target::Device => Some(s.screen_size()),
        Target::Companion => s.selected.as_deref().and_then(|d| companion_for(s, d)).map(|c| c.size),
    };
    // The ruler and the magnifier take the pointer from the device, here as in the flat view
    // (#190): the pixel the ray reaches measures or picks.
    if touch.target == Target::Device
        && crate::overlays::takes_pointer(s)
        && let Some(size) = size
    {
        crate::overlays::on_point(s, phase, pick::pixel(uv, size));
    } else if let Some(size) = size.filter(|_| !crate::overlays::takes_pointer(s)) {
        let (x, y) = pick::pixel(uv, size);
        s.inputs.push(match (touch.target, phase) {
            (Target::Device, Phase::Down) => Input::Down(x, y),
            (Target::Device, Phase::Move) => Input::Move(x, y),
            (Target::Device, Phase::Up) => Input::Up(x, y),
            (Target::Companion, Phase::Down) => Input::Companion(x, y, sim_core::gesture::Phase::Down),
            (Target::Companion, Phase::Move) => Input::Companion(x, y, sim_core::gesture::Phase::Move),
            (Target::Companion, Phase::Up) => Input::Companion(x, y, sim_core::gesture::Phase::Up),
        });
    }
    if phase != Phase::Up {
        s.scene.pointer.touch = Some(touch);
    }
}

/// The pointer at slot point `at` with no drag: whether it is over a drawn screen (the cursor),
/// and with the stylus on, the pen hovering over the device's. True when `over_screen` stayed as
/// it was (the frame needs no redraw).
fn on_pointer(s: &mut State, at: [f32; 2], pressing: bool) -> bool {
    let size = s.scene.view3d.view.slot;
    let hit = pick(s, size).and_then(|k| k.at(at));
    let over = hit.is_some();
    let same = over == s.scene.view3d.view.over_screen;
    s.scene.view3d.view.over_screen = over;
    // The magnifier's loupe follows the pointer over the drawn screen, and goes with it.
    let loupe = s.overlays.pointer;
    match hit.filter(|h| h.target == Target::Device) {
        Some(h) => crate::overlays::on_hover(s, pick::pixel(h.uv, s.screen_size())),
        None => crate::overlays::on_leave(s),
    }
    // With the stylus on, the pointer over the screen is the pen hovering, not over the ruler.
    if s.stylus.on && !pressing && !crate::overlays::takes_pointer(s) {
        match hit.filter(|h| h.target == Target::Device) {
            Some(h) => {
                let (x, y) = pick::pixel(h.uv, s.screen_size());
                s.inputs.push(Input::Hover(x, y));
                s.scene.pointer.hovering = true;
            }
            None => leave_pen(s),
        }
    }
    // The loupe moving is drawn by the view: only then is the frame not live-only.
    same && s.overlays.pointer == loupe
}

/// The pointer left the slot or the screen: the pen goes out of range.
fn leave(s: &mut State) {
    s.scene.view3d.view.over_screen = false;
    crate::overlays::on_leave(s);
    leave_pen(s);
}

fn leave_pen(s: &mut State) {
    if std::mem::take(&mut s.scene.pointer.hovering) && s.stylus.on {
        s.inputs.push(Input::Leave);
    }
}

/// The second device of a pair (#506): the screen of the head unit that stands beside `device`
/// while a 3D view shows it (the window's, or a split pane's, #1460). Its body is the table's row
/// `body`; `pixels` are its frames at `size`, shown by a second flat element laid out in the
/// stage's right margin (the scene samples it like the first, `view::companion_screen`).
pub struct Companion {
    /// The device it stands beside (UDID or AVD name).
    pub device: String,
    pub body: &'static str,
    pub size: (u32, u32),
    pub pixels: rune::Pixels,
}

/// The headless `carplay-pair` scene (#506): an iPhone 17 running iOS 26.5 with the CarPlay head
/// unit beside it, each with its own synthetic screen. Flat, the window shows the iPhone alone;
/// `SIMEE_VIEW=3d` draws both bodies in one scene.
pub fn carplay_pair_scene(s: &mut State) {
    crate::select_running(s, "A1", (402, 874), sim_core::form_factor::Shape::Rounded);
    let (w, h) = (sim_core::carplay::WIDTH, sim_core::carplay::HEIGHT);
    // Not the iPhone's gradient: each screen is told apart in the scene.
    let rgba = (0..w * h).flat_map(|i| [(255 - (i % w) * 255 / w) as u8, 200, ((i / w) * 255 / h) as u8, 255]).collect();
    let pixels = rune::Pixels::new();
    pixels.set(w, h, rgba);
    s.scene.companion = Some(Companion { device: "A1".into(), body: PAIR_BODY, size: (w, h), pixels });
}

/// The pair's second body with its placement, when the 3D view is on and shows a device beside
/// which one stands. It stands at its real size ([`body::beside`]), so the scene is as wide as
/// the two real devices and a phone is as small beside it as a phone is: see `docs/form-factors.md`.
fn mate(s: &State) -> Option<Mate> {
    // Not while the iPhone's own place shows the head unit (`body_for`): that would draw two.
    if s.carplay_shown() {
        return None;
    }
    active(s)?;
    mate_for(s, s.selected.as_deref()?)
}

/// The second device standing beside `device`, when one does ([`Companion`]).
pub fn companion_for<'a>(s: &'a State, device: &str) -> Option<&'a Companion> {
    s.scene.companion.as_ref().filter(|c| c.device == device)
}

/// The pair's second body beside `device` with its placement, in whichever 3D view shows it: the
/// window's ([`mate`]) or a split pane's (#1460).
pub(crate) fn mate_for(s: &State, device: &str) -> Option<Mate> {
    let c = companion_for(s, device)?;
    mate_of(c, |body| detail(s, body))
}

/// `c`'s body as the pair's second, meshed at what `level` picks for it.
fn mate_of(c: &Companion, level: impl Fn(&Body) -> Detail) -> Option<Mate> {
    let body = body::get(c.body)?;
    let placement = place(&body, c.size, Rotation::Deg0)?;
    let level = level(&body);
    Some(Mate::new(body, placement, aspect(c.size), level))
}

/// The flat screen inside a slot at `rect` (`[x, y, w, h]`, device pixels) with `scale` device
/// pixels per point, from the slot's payload `[inset, aspect, bleed x, bleed y]`: the largest
/// rect of the screen's aspect inside the stage's margin, centered, as the view lays it out. The
/// margin on each side is the stage's padding (`inset`, points) or the body's bleed past the
/// screen face on at 1:1 ([`bleed`], a share of the screen's width or height), whichever is
/// wider ([`margin`]): so the 3D view's face-on body fits the slot at 1:1 at any size.
#[cfg(test)]
pub fn screen_rect(rect: [f32; 4], scale: f32, data: [f32; 4]) -> [f32; 4] {
    screen_rect_sides(rect, scale, data, data[2])
}

/// `screen_rect` with the right margin made for `right` (a share of the screen, as the payload's
/// `bleed x` is for the left): a pair's stage reaches farther on one side (#506).
pub fn screen_rect_sides(rect: [f32; 4], scale: f32, [inset, aspect, left, up]: [f32; 4], right: f32) -> [f32; 4] {
    let (pl, pr, py) = margins(rect, scale, inset, [left, right, up]);
    // Equal sides take one margin twice, as a body alone always has (to the bit).
    let across = if pl == pr { rect[2] - 2.0 * pl } else { rect[2] - pl - pr };
    fit([rect[0] + pl, rect[1] + py, across, rect[3] - 2.0 * py], aspect)
}

/// The flat screen of a pair's second device ([`Companion`]): the largest rect of its `aspect`
/// inside the stage's right margin, centered, as the view lays it out (`view::right_margin` is
/// the margin's one child). The scene samples this rect for the second body's screen, so it is the
/// view's own layout, not a second guess at it; a test holds the two together.
pub fn companion_rect(rect: [f32; 4], scale: f32, [inset, _, left, up]: [f32; 4], right: f32, aspect: f32) -> [f32; 4] {
    let (_, pr, py) = margins(rect, scale, inset, [left, right, up]);
    fit([rect[0] + rect[2] - pr, rect[1] + py, pr, rect[3] - 2.0 * py], aspect)
}

/// The stage's margin on the left, the right and down, device pixels: the padding or the share
/// [`shares`] takes of the stage, whichever is wider. A pair's right margin is the share of what
/// the left leaves ([`inner_right`]), so a left held to the padding doesn't leave the right
/// margin wider than the head unit needs.
fn margins(rect: [f32; 4], scale: f32, inset: f32, bleed: [f32; 3]) -> (f32, f32, f32) {
    let pad = inset * scale;
    let [ml, mr, my] = shares(bleed);
    let pl = pad.max(rect[2] * ml);
    let pr = if bleed[0] == bleed[1] { pad.max(rect[2] * mr) } else { pad.max((rect[2] - pl) * inner_right(bleed[1])) };
    (pl, pr, pad.max(rect[3] * my))
}

/// The share of the stage that remains once the left margin is laid that a pair's right margin
/// takes: `right / (1 + right)` (a screen filling the rest has `right` of its width at its right).
pub fn inner_right(right: f32) -> f32 {
    let right = if right.is_finite() { right.max(0.0) } else { 0.0 };
    right / (1.0 + right)
}

/// The share of the stage's width each side's margin takes, and of its height the margin down,
/// from the bleed `[left, right, up]`: a screen filling the rest has `left` of its own width of
/// room at its left and `right` at its right, so the margins are `left / (1 + left + right)` and
/// `right / (1 + left + right)`. With equal sides that is [`margin`], exactly.
pub fn shares([left, right, up]: [f32; 3]) -> [f32; 3] {
    if left == right {
        return [margin(left), margin(right), margin(up)];
    }
    let clean = |b: f32| if b.is_finite() { b.max(0.0) } else { 0.0 };
    let (left, right) = (clean(left), clean(right));
    let whole = 1.0 + left + right;
    [left / whole, right / whole, margin(up)]
}

/// How far the selected device's body reaches past its screen, as shares of the screen's width
/// (left and right) and height (up), face on at 1:1 with its frame upright: `[left, right, up]`,
/// all 0 with no body (the 3D view off). A body alone reaches the same on both sides, its widest;
/// a pair's sides are the box both bodies fill. What the 3D view's stage makes room for
/// ([`shares`]).
pub fn reach(s: &State) -> [f32; 3] {
    let Some(body) = active(s) else { return [0.0; 3] };
    let Some(placement) = place(&body, s.screen_size(), s.screen_rotation()) else { return [0.0; 3] };
    let level = detail(s, &body);
    gpu::bleed(body, placement, level, mate(s))
}

/// [`reach`] for a body at `placement` in a split view's other 3D panes (#1457): with a
/// `companion` standing beside it, the box both fill (#1460).
pub fn reach_of(body: Arc<Body>, placement: Placement, companion: Option<&Companion>) -> [f32; 3] {
    let level = default_detail(&body);
    gpu::bleed(body, placement, level, companion.and_then(|c| mate_of(c, default_detail)))
}

/// [`reach`] as `[across, up]` with the left side across: the one bleed of a body alone (what
/// the window fit budgets for each side), a pair's left.
pub fn bleed(s: &State) -> [f32; 2] {
    let [left, _, up] = reach(s);
    [left, up]
}

/// Whether a second device stands beside the selected one in the scene now ([`Companion`]).
pub fn paired(s: &State) -> bool {
    mate(s).is_some()
}

/// What the window fit budgets for the margin each side ([`bleed`]): with a companion, the mean
/// of the pair's two sides (the window's width is the same, the screen's and both margins), and
/// the pair's height.
pub fn fit_bleed(s: &State) -> [f32; 2] {
    let [left, right, up] = reach(s);
    [(left + right) / 2.0, up]
}

/// What the scene is cleared to: the stage's color (the window is always dark).
pub fn background() -> Color {
    rune::tok::theme(true).bg
}

fn aspect((w, h): (u32, u32)) -> f32 {
    w as f32 / h.max(1) as f32
}

/// The 3D view's hinge for the selected foldable ([`hinge`]): its drawn track and the angles on
/// their way to the device. Kept apart from [`Toggle`]: it holds the replies' mailbox.
#[derive(Default)]
pub struct Hinge {
    pub track: Option<hinge::Track>,
    throttle: hinge::Throttle,
    /// When to ask the device for its own angle.
    poller: hinge::Poller,
    /// Where the track's angles go: the device it was made for, kept so an angle still owed when
    /// the view lets go of the track reaches that device, not the one selected since.
    dest: Option<Dest>,
    inbox: Arc<Mutex<Inbox>>,
    /// It moved at the last poll, so the next one draws where it landed.
    moving: bool,
    /// The posture a device that only takes postures was last sent (the toolbar's, or this
    /// view's), by device: all the desktop knows of the device's own posture while its screen
    /// says only which side of the swap it is on. Kept when the view lets go of its track.
    known: Option<(String, f32)>,
    /// Each display's kept frame and the posture change under way (#896): through the change a
    /// blank live frame shows the display's last lit one, so both faces stay on.
    pub hold: screen_hold::Hold<Display>,
}

/// The device a track's angles go to through the API's `fold`, and how it takes them.
#[derive(Clone, Debug, PartialEq)]
pub struct Dest {
    pub device: String,
    pub android: bool,
    pub sync: hinge::Sync,
}

/// What the threads that talk to the device leave for the next poll.
#[derive(Default)]
struct Inbox {
    /// The `fold` call that sent the last angle returned.
    replied: bool,
    /// A `fold` call is out (set before its thread starts, cleared when it returns): an angle
    /// flushed as the track goes waits for it, so the two land in order.
    sending: bool,
    /// The angle the device reported (a poll of simee's emulator).
    angle: Option<f32>,
    /// A poll is out.
    polling: bool,
    error: Option<String>,
}

fn inbox(m: &Mutex<Inbox>) -> std::sync::MutexGuard<'_, Inbox> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The hinge of the body the 3D view shows, its motion profile and the live screen's placement:
/// any foldable.
fn folding(s: &State) -> Option<(body::HingeAxis, &'static hinge::Profile, Placement)> {
    let body = active(s)?;
    let axis = body.fold.as_ref()?.hinge;
    // An iPhone Duo takes any angle where its continuous hinge is verified, else postures.
    let runtime = s.selected_info().map(|d| d.runtime_id.as_str()).unwrap_or_default();
    Some((axis, hinge::profile_on(&body.id, runtime), place(&body, s.screen_size(), s.screen_rotation())?))
}

/// Where a new track rests: as the screen shown says (`place`: shut, or flat), flat being where
/// the profile's open rests.
fn rest_angle(axis: &body::HingeAxis, profile: &hinge::Profile, placement: &Placement) -> f32 {
    if placement.hinge >= body::HingeAxis::FLAT { hinge::opened(profile, axis.range) } else { placement.hinge }
}

/// Where a new track rests and what the throttle takes the device to be at. A device that reports
/// its angle is where its screen says (`rest`). One that only takes postures is certain on its
/// outer screen (shut), and on its inner one only when it was sent a posture there (`known`): the
/// track then rests on that posture. Otherwise its posture is unknown (the book and open look
/// alike), the track rests open and nothing is seeded, so a release always sends.
fn seed_rest(profile: &hinge::Profile, placement: &Placement, rest: f32, known: Option<f32>, swap: Option<f32>) -> (f32, Option<f32>) {
    let hinge::Sync::Postures(_) = profile.sync else { return (rest, Some(rest)) };
    if placement.display == Display::Outer {
        return (rest, Some(rest));
    }
    // Drawn at the last posture sent, but never seeded as sent: the device may have moved since
    // (a fold with 3D off, from the CLI or an agent, or a send that failed), so a release always sends.
    match known.filter(|a| swap.is_none_or(|w| *a >= w)) {
        Some(a) => (a, None),
        None => (rest, None),
    }
}

/// The view's hinge track, when it is the selected device's.
fn track(s: &State) -> Option<&hinge::Track> {
    s.scene.hinge.track.as_ref().filter(|k| s.selected.as_deref() == Some(k.device.as_str()))
}

/// The drawn angle of the hinge [`active`]'s body has, at the view's clock, while the view tracks it.
pub fn hinge_angle(s: &State) -> Option<f32> {
    track(s).map(|k| k.at(s.scene.view3d.view.clock))
}

#[cfg(test)]
pub use gpu::drawn;
#[cfg(test)]
pub use hinge::face_source;

/// The selected foldable's hinge at rest at `angle` (held to its range): a headless scene's pose.
pub fn rest_hinge(s: &mut State, angle: f32) {
    if let (Some((axis, profile, _)), Some(device)) = (folding(s), s.selected.clone()) {
        s.scene.hinge.track = Some(hinge::Track::new(&device, axis.range, profile, angle));
    }
}

/// The slider's drag and the toggle's one way in: the drawn hinge sets off toward `angle` at
/// `now`, and the device gets it after. A device that only sweeps to postures gets one when the
/// drag ends ([`release_hinge`]), not as it goes; the toggle's ends are postures already.
pub fn set_hinge(s: &mut State, angle: f32, now: f64) {
    let Some(k) = s.scene.hinge.track.as_mut() else { return };
    let streams = !k.dragging || k.profile.sync == hinge::Sync::Angles;
    if let Some(to) = k.go(angle, now)
        && streams
    {
        s.scene.hinge.throttle.want(to);
    }
}

/// A keyboard step or an accessibility set: as [`set_hinge`], but a device that only sweeps to
/// postures gets the last of a run of steps once they settle ([`hinge::STEP_SETTLE`]): one sweep,
/// not one per press.
pub fn step_hinge(s: &mut State, angle: f32, now: f64) {
    let Some(k) = s.scene.hinge.track.as_mut() else { return };
    match k.profile.sync {
        hinge::Sync::Angles => {
            if let Some(to) = k.go(angle, now) {
                s.scene.hinge.throttle.want(to);
            }
        }
        hinge::Sync::Postures(postures) => {
            // One step is one posture that way (or the nearest to a bigger jump, when that is
            // farther): the drawn hinge sweeps there, and the device gets it once steps settle.
            let from = k.target();
            let Some(next) = hinge::step_posture(postures, from, angle) else { return };
            let to = if (angle > from && angle > next) || (angle < from && angle < next) { hinge::resting(k.profile, angle) } else { next };
            if let Some(to) = k.sweep(to, now) {
                s.scene.hinge.throttle.want_after(to, now + hinge::STEP_SETTLE);
            }
        }
    }
}

/// The slider let go at `now`: the device gets where it ended. A posture device gets the nearest
/// posture, and the drawn hinge sweeps there on the profile's curve, so the two agree.
pub fn release_hinge(s: &mut State, now: f64) {
    let Some(k) = s.scene.hinge.track.as_mut() else { return };
    k.dragging = false;
    let to = hinge::resting(k.profile, k.target());
    k.sweep(to, now);
    s.scene.hinge.throttle.want(to);
}

/// The toolbar's fold buttons (which send their own posture): the drawn hinge sweeps there (a
/// posture device's rest for it), and the device's reports wait for that posture to land.
pub fn hinge_follows(s: &mut State, angle: f32, now: f64) {
    if let (Some((_, profile, _)), Some(device)) = (folding(s), s.selected.clone())
        && let hinge::Sync::Postures(_) = profile.sync
    {
        s.scene.hinge.known = Some((device, hinge::resting(profile, angle)));
    }
    let Some(k) = s.scene.hinge.track.as_mut() else { return };
    if let Some(to) = k.sweep(hinge::resting(k.profile, angle), now) {
        s.scene.hinge.throttle.note(to, now);
        s.scene.hinge.poller.sent();
    }
}

/// The open/closed toggle: shut when open at all, else flat.
pub fn toggle_hinge(s: &mut State, now: f64) {
    if let Some(k) = track(s) {
        let to = hinge::toggled(k.target(), k.range, k.profile);
        set_hinge(s, to, now);
    }
}

/// Where the selected device's angles go: its live iOS connection or its Android screen, once that
/// is the selected device's (just after a switch the old one may still be up).
fn dest_for(s: &State, profile: &hinge::Profile) -> Option<Dest> {
    let selected = s.selected.as_deref()?;
    let (device, android) = match (&s.live, &s.screen) {
        (Some(l), _) if l.udid == selected => (l.udid.clone(), false),
        (None, Some(sc)) if sc.udid == selected => (sc.udid.clone(), true),
        _ => return None,
    };
    Some(Dest { device, android, sync: profile.sync })
}

/// The view lets go of its track (3D off, another device, a body that doesn't fold): an angle
/// still owed goes to the device it was meant for, after any call still out, and the mailbox
/// goes with the track. Nothing to drop costs nothing.
fn drop_hinge(s: &mut State) {
    if s.scene.hinge.track.is_none() {
        return;
    }
    if let (Some(angle), Some(dest)) = (s.scene.hinge.throttle.pending(), &s.scene.hinge.dest) {
        flush_fold(dest, angle, s.api, s.scene.hinge.inbox.clone());
    }
    s.scene.hinge = Hinge { known: s.scene.hinge.known.take(), ..Hinge::default() };
}

/// `poll` at clock `t`, after the view's step: the selected foldable's track (made at the angle
/// its screen says, `place`), the device's replies and reports, the angle due to go out, and a
/// frame for every step of the motion and one to land it. True when the frame must draw.
pub fn poll_hinge(s: &mut State, t: f64, tx: &mut Tx) -> bool {
    let Some((axis, profile, placement)) = folding(s) else {
        // 3D off mid-change: the capture thread stops reading each frame's verdict (#907).
        if let Some(l) = &s.live {
            l.shared.watch_blank.store(false, Ordering::Relaxed);
        }
        let had = s.scene.hinge.track.is_some();
        drop_hinge(s);
        return had;
    };
    let range = axis.range;
    let stale = s.scene.hinge.track.as_ref().is_none_or(|k| s.selected.as_deref() != Some(k.device.as_str()) || k.range != range);
    if stale {
        // A fresh mailbox too: a reply still out for another device lands in the old one.
        drop_hinge(s);
        let device = s.selected.clone().unwrap_or_default();
        let rest = rest_angle(&axis, profile, &placement);
        let known = s.scene.hinge.known.as_ref().filter(|(d, _)| *d == device).map(|(_, a)| *a);
        let (rest, seed) = seed_rest(profile, &placement, rest, known, profile.swap);
        s.scene.hinge.track = Some(hinge::Track::new(&device, range, profile, rest));
        // Where the device is for certain, going back there sends nothing; where it isn't, the
        // first angle always goes.
        if let Some(at) = seed {
            s.scene.hinge.throttle.seen(at);
        }
    }
    if s.scene.hinge.dest.is_none() {
        s.scene.hinge.dest = dest_for(s, profile);
    }
    let mut changed = false;
    let (replied, reported, error) = {
        let mut i = inbox(&s.scene.hinge.inbox);
        (std::mem::take(&mut i.replied), i.angle.take(), i.error.take())
    };
    if replied
        && s.scene.hinge.throttle.done(error.is_none())
        && let Some(e) = &error
    {
        s.status = Some(format!("fold: {e}"));
        changed = true;
    }
    if let Some(a) = reported {
        s.scene.hinge.poller.reported(a);
    }
    let dragging = s.scene.hinge.track.as_ref().is_some_and(|k| k.dragging);
    let quiet = s.scene.hinge.throttle.busy(t) || dragging;
    if !quiet && let Some(k) = s.scene.hinge.track.as_mut() {
        // A device that reports its angle moves the drawn hinge there; one that only shows which
        // screen is in use (a live iPhone Duo), to that screen's side of its swap. From the angle
        // drawn now, on the profile's curve.
        let swap = profile.swap.filter(|_| s.live.is_some());
        let to = reported
            .and_then(|a| hinge::follow_angle(k.target(), a, range))
            .or_else(|| swap.and_then(|w| hinge::follow_screen(k.target(), placement.display, w, range, profile)));
        if let Some(to) = to.and_then(|to| k.sweep(to, t)) {
            s.scene.hinge.throttle.seen(to);
        }
    }
    // Steps on a posture device have settled: the posture they stand for is what goes, and the
    // drawn hinge sweeps to it.
    if let hinge::Sync::Postures(_) = profile.sync
        && let Some(angle) = s.scene.hinge.throttle.settled(t)
    {
        let to = hinge::resting(profile, angle);
        if (to - angle).abs() > 1e-3 {
            s.scene.hinge.throttle.want(to);
        }
        if let Some(k) = s.scene.hinge.track.as_mut().filter(|k| !k.dragging) {
            k.sweep(to, t);
        }
    }
    if let Some(angle) = s.scene.hinge.throttle.take(t) {
        match s.scene.hinge.dest.clone() {
            Some(dest) if send_fold(s, &dest, angle) => {
                s.scene.hinge.poller.sent();
                if let hinge::Sync::Postures(_) = dest.sync {
                    s.scene.hinge.known = Some((dest.device, angle));
                }
            }
            // No device to send to (a headless scene): the view's angle stands.
            _ => {
                s.scene.hinge.throttle.done(true);
            }
        }
    }
    if let Some(wait) = s.scene.hinge.throttle.wake_in(t) {
        tx.wake_after(std::time::Duration::from_secs_f64(wait));
    }
    // A device that reports its angle (simee's emulator) is asked while someone watches (the view
    // shown, its window focused) or until an angle sent settles; never while its own is on the way.
    if s.screen.is_some() {
        let watched = s.visible && s.focused;
        if s.scene.hinge.poller.due(t, watched, quiet) {
            poll_device(s);
        }
        let resume = if dragging { None } else { s.scene.hinge.throttle.quiet_until() };
        if let Some(wait) = s.scene.hinge.poller.wake_in(t, watched, resume) {
            tx.wake_after(std::time::Duration::from_secs_f64(wait));
        }
    }
    let moving = s.scene.hinge.track.as_ref().is_some_and(|k| k.moving(t));
    if moving {
        tx.wake_after(std::time::Duration::ZERO);
        environment::ask_frame();
    }
    changed |= moving || s.scene.hinge.moving;
    s.scene.hinge.moving = moving;
    changed |= poll_hold(s, t, placement.display, tx);
    changed
}

/// The posture change and the kept frames at clock `t`, with `live` the display shown (#896). A
/// change is under way while the drawn hinge sweeps, a `fold` call is out or the toolbar's fold
/// job runs, and for [`screen_hold::HOLD_AFTER`] after; meanwhile the live frame's blank verdict
/// is read (the capture thread's for an iOS device, the frame's pixels otherwise), and a blank one
/// shows the display's kept frame. True when what the live face shows changed.
fn poll_hold(s: &mut State, t: f64, live: Display, tx: &mut Tx) -> bool {
    let folding_job = s.selected.as_deref().is_some_and(|d| s.jobs.label(d) == Some(crate::FOLDING));
    let running = s.scene.hinge.track.as_ref().is_some_and(|k| k.moving(t))
        || s.scene.hinge.throttle.in_flight()
        || inbox(&s.scene.hinge.inbox).sending
        || folding_job;
    s.scene.hinge.hold.running(t, running, s.scene.hinge.throttle.sent_at());
    let active = s.scene.hinge.hold.active(t);
    if let Some(l) = &s.live {
        l.shared.watch_blank.store(active, Ordering::Relaxed);
    }
    let blank = active && live_blank(s);
    let before = s.scene.hinge.hold.show();
    let show = s.scene.hinge.hold.frame(live, blank, t);
    // The change ends by the clock: a held face goes back to its live frame then.
    if let Some(end) = s.scene.hinge.hold.ends(t) {
        tx.wake_after(std::time::Duration::from_secs_f64((end - t).max(0.0)));
    }
    show != before
}

/// Whether the live frame shows nothing (not [`sim_core::duo::lit`]): an iOS device's as its capture
/// thread read it, an Android device's or a headless scene's from its pixels. An Android frame
/// that came as the emulator's surface has no pixels (those are stale), so it is copied out once
/// ([`crate::android::Screen::capture`]); this runs only while the fold hold watches.
fn live_blank(s: &State) -> bool {
    let blank = |w: u32, h: u32, px: &[u8]| !sim_core::duo::lit(px, w as usize, h as usize, w as usize * 4, screen_hold::BLANK_STEP);
    let pixels = |p: &rune::Pixels| p.with_rgba(blank).unwrap_or(false);
    match (&s.live, &s.screen) {
        (Some(l), _) => l.shared.blank.load(Ordering::Relaxed),
        (None, Some(sc)) if sc.on_surface() => sc.capture().is_some_and(|f| blank(f.width, f.height, &f.rgba)),
        (None, Some(sc)) => pixels(&sc.pixels),
        (None, None) if s.offline_screen => pixels(&s.pixels),
        (None, None) => false,
    }
}

/// What the live display's face shows now, for tests: its live frame or its kept one.
#[cfg(test)]
pub fn held(s: &State) -> screen_hold::Show {
    s.scene.hinge.hold.show()
}

/// The API's `fold` parameters that send `angle` to `dest`: the angle itself (on iOS, an iPhone
/// Duo's, through its hinge relay: `continuous`), or the nearest posture's name for a device that
/// only takes postures. `None` without a posture to name.
pub fn fold_params(dest: &Dest, angle: f32) -> Option<serde_json::Value> {
    let mut params = serde_json::json!({"device": dest.device});
    if dest.android {
        params["platform"] = "android".into();
    }
    match dest.sync {
        hinge::Sync::Angles if !dest.android => {
            params["angle"] = angle.into();
            params["continuous"] = true.into();
        }
        hinge::Sync::Angles => params["angle"] = angle.into(),
        hinge::Sync::Postures(postures) => params["posture"] = hinge::nearest(angle, postures)?.0.into(),
    }
    Some(params)
}

/// Sends `angle` to `dest` through the API's `fold`, off the UI thread; the reply lands in the
/// mailbox and wakes the window. False when nothing went.
fn send_fold(s: &State, dest: &Dest, angle: f32) -> bool {
    let Some(params) = fold_params(dest, angle) else { return false };
    let (call, mailbox, waker) = (s.api, s.scene.hinge.inbox.clone(), s.waker.clone());
    inbox(&mailbox).sending = true;
    let thread = mailbox.clone();
    let spawned = std::thread::Builder::new().name("simee-fold".into()).spawn(move || {
        let reply = call(&mut sim_api::Session::default(), "fold", &params);
        {
            let mut i = inbox(&thread);
            (i.replied, i.sending) = (true, false);
            if let Err(e) = reply {
                i.error = Some(e);
            }
        }
        if let Some(w) = waker {
            w();
        }
    });
    if spawned.is_err() {
        inbox(&mailbox).sending = false;
    }
    spawned.is_ok()
}

/// How long an angle flushed as the track goes waits for the call still out, at most.
const FLUSH_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// Sends the angle a dropped track still owed `dest`, once the call `mailbox` says is out has
/// returned (so the older angle can't land last), tried twice; nobody is left to show an error.
fn flush_fold(dest: &Dest, angle: f32, call: crate::admission::Call, mailbox: Arc<Mutex<Inbox>>) {
    let Some(params) = fold_params(dest, angle) else { return };
    let _ = std::thread::Builder::new().name("simee-fold-flush".into()).spawn(move || {
        let start = std::time::Instant::now();
        while inbox(&mailbox).sending && start.elapsed() < FLUSH_WAIT {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let mut session = sim_api::Session::default();
        if call(&mut session, "fold", &params).is_err()
            && let Err(e) = call(&mut session, "fold", &params)
        {
            dlog!("simee: fold {params}: {e}");
        }
    });
}

/// Asks a running Android foldable for its hinge (simee's `fold status`) on its console worker,
/// as a query that typing doesn't wait behind; the angle lands in the mailbox. A device that
/// doesn't say (the stock emulator) leaves nothing.
fn poll_device(s: &State) {
    let Some(sc) = &s.screen else { return };
    let (mailbox, waker) = (s.scene.hinge.inbox.clone(), s.waker.clone());
    {
        let mut i = inbox(&mailbox);
        if i.polling {
            return;
        }
        i.polling = true;
    }
    let out = mailbox.clone();
    let queued = sc.query(move |d| {
        let state = d.fold_state();
        {
            let mut i = inbox(&out);
            i.polling = false;
            if let Ok(Some(st)) = state {
                i.angle = Some(st.angle);
            }
        }
        if let Some(w) = waker {
            w();
        }
        Ok(None)
    });
    if !queued {
        inbox(&mailbox).polling = false;
    }
}

/// The slider's track width, points.
pub const SLIDER_W: f32 = 180.0;
/// The hinge controls' inset from the stage's bottom-left corner, points.
pub const HINGE_INSET: f32 = 8.0;
/// The hinge controls' row: its height with its padding (22 + 2 × 5), and a gap above it.
const HINGE_ROW: f32 = 32.0;

/// The bottom inset of what else sits in the stage's bottom-left corner (the frame-time HUD): above
/// the hinge controls when they are shown, else the corner's own inset.
pub fn hud_bottom(s: &State) -> f32 {
    if active(s).is_some() && track(s).is_some() { HINGE_INSET + HINGE_ROW + HINGE_INSET } else { HINGE_INSET }
}

/// The hinge controls over the stage's bottom-left corner while the 3D view shows a foldable: the
/// open/closed toggle, the slider across the body's whole hinge range, and the angle with its
/// posture. Both controls set the one target angle ([`set_hinge`]).
pub fn hinge_controls(s: &State) -> Option<El> {
    active(s)?;
    let k = track(s)?;
    let (range, target) = (k.range, k.target());
    let shut = hinge::shut(target, range);
    let at = hinge::fraction(target, range) * SLIDER_W;
    let white = Color::WHITE;
    let toggle = row()
        .key("hinge-toggle")
        .role("button")
        .label(if shut { "Open the hinge" } else { "Close the hinge" })
        .checked(!shut)
        .focusable(true)
        .h(22.0)
        .px(8.0)
        .center_y()
        .radius(radius::SM)
        .fill(white.alpha(0.16))
        .hover(white.alpha(0.26))
        .on_press(|s: &mut State| {
            let now = s.scene.view3d.view.clock;
            toggle_hinge(s, now);
        })
        .child(text(if shut { "Open" } else { "Close" }).font(type_::LABEL).color(white));
    let part = |key: &str| el().key(key.to_owned()).inert();
    let slider = el()
        .key("hinge-slider")
        .role("slider")
        .label("Hinge angle")
        .range_value(f64::from(target), f64::from(range.0), f64::from(range.1))
        .range_step(f64::from(hinge::STEP))
        .focusable(true)
        .size(SLIDER_W, 22.0)
        .cursor(Cursor::Default)
        .on_drag(|s: &mut State, d: &mut Drag, tx: &mut Tx| {
            let Some(range) = s.scene.hinge.track.as_ref().map(|k| k.range) else { return };
            if let Some(k) = s.scene.hinge.track.as_mut() {
                k.dragging = true;
            }
            set_hinge(s, hinge::angle_at(d.x, d.w, range), tx.clock());
            if d.phase == Phase::Up {
                release_hinge(s, tx.clock());
            }
        })
        .on_step(|s: &mut State, steps: i32, tx: &mut Tx| {
            if let Some(target) = s.scene.hinge.track.as_ref().map(hinge::Track::target) {
                step_hinge(s, target + steps as f32 * hinge::STEP, tx.clock());
            }
        })
        .on_set_value(|s: &mut State, v: f64, tx: &mut Tx| step_hinge(s, v as f32, tx.clock()))
        .child(part("hinge-groove").pin(Some(0.0), Some(9.0), Some(0.0), None).h(4.0).radius(2.0).fill(white.alpha(0.28)))
        .child(part("hinge-fill").pin(Some(0.0), Some(9.0), None, None).size(at, 4.0).radius(2.0).fill(white.alpha(0.85)))
        .child(part("hinge-thumb").pin(Some(at - 7.0), Some(4.0), None, None).size(14.0, 14.0).radius(7.0).fill(white));
    let said = format!("{:.0}° {}", target, hinge::posture(target));
    Some(
        row()
            .key("hinge-controls")
            .pin(Some(HINGE_INSET), None, None, Some(HINGE_INSET))
            .px(8.0)
            .py(5.0)
            .gap(10.0)
            .center_y()
            .radius(radius::SM)
            .fill(Color::BLACK.alpha(0.55))
            .child(toggle)
            .child(slider)
            .child(col().min_w(110.0).child(text(said).key("hinge-angle").font(type_::MONO_CAPTION).color(white))),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use sim_core::screen_spec::Face;

    /// #1515: the window draws a device's body by the rule `device_finish` checks its colors by.
    /// A `pixel_9` AVD at a custom resolution that the window holds (it is selected) but that
    /// doesn't run is its hardware row, which offers peony, as the API says; running, the body its
    /// own screen makes; running with its AVD not read or unreadable, the body it has when not running.
    #[test]
    fn a_held_avd_decides_the_body_only_while_it_runs() {
        use sim_core::device::DeviceState;
        let config: std::collections::BTreeMap<String, String> = [
            ("hw.device.name", "pixel_9"),
            ("hw.lcd.width", "777"),
            ("hw.lcd.height", "1500"),
            ("hw.lcd.density", "420"),
            ("image.sysdir.1", "system-images/android-36/google_apis/arm64-v8a/"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect();
        let dir = std::env::temp_dir();
        let avd = sim_android::Avd { name: "pixel_9".into(), dir: dir.clone(), config: Arc::new(config), sysdir: dir, sdk_root: None };
        let off = crate::android_info("pixel_9", FormFactor::Phone, "android-36;google_apis", DeviceState::Shutdown);
        let on = sim_core::device::DeviceInfo { state: DeviceState::Booted, ..off.clone() };
        let held = sim_android::Device { info: off.clone(), avd: Some(avd), load_error: None, running: None };

        let row = body_with(&off, Some(&held)).expect("a body");
        assert_eq!(row.id, "pixel_9", "not running: the row, though the window holds its AVD");
        assert!(sim_body::finish::resolve(&row, &sim_body::finish::Choice::Named("peony".into())).is_ok());
        let own = body_with(&on, Some(&held)).expect("a body");
        assert_ne!(own.id, "pixel_9", "running: its own 777x1500 screen");
        assert_eq!(body_with(&on, None).expect("a body").id, "pixel_9", "running, its AVD not read");
        let unreadable = sim_android::Device { avd: None, ..held };
        assert_eq!(body_with(&on, Some(&unreadable)).expect("a body").id, "pixel_9", "running, its AVD unreadable");
    }

    /// Software rendering drops only a body with small parts to low detail (#1441): a phone keeps
    /// its 16 points per corner, a head unit's cabin goes low, and what was asked for wins.
    #[test]
    fn software_lowers_only_bodies_with_small_parts() {
        let phone = body::get("iPhone-17-Pro").expect("a phone");
        let unit = body::get("CarPlay-800x480").expect("a head unit");
        assert!(!phone.has_small_parts() && unit.has_small_parts());
        assert_eq!(detail_for(None, true, &phone), Detail::High);
        assert_eq!(detail_for(None, true, &unit), Detail::Low);
        assert_eq!(detail_for(None, false, &unit), Detail::High);
        assert_eq!(detail_for(Some(Detail::Low), false, &phone), Detail::Low);
        assert_eq!(detail_for(Some(Detail::High), true, &unit), Detail::High);
        let corner = |d| body::cached_mesh_at(&phone, d).positions.len();
        assert_eq!(corner(detail_for(None, true, &phone)), corner(Detail::High), "the phone's mesh is the GPU's");
    }

    /// What a unit test reads as the process's choices is fixed (#1587): `SIMEE_SCENE_DETAIL` or
    /// `SIMEE_SCENE_QUALITY` exported in the shell that runs `cargo test` changes no test's result.
    #[test]
    fn tests_ask_nothing_whatever_the_shell_exports() {
        assert_eq!(asked(), Asked::default());
        let unit = body::get("CarPlay-800x480").expect("a head unit");
        let s = crate::init();
        assert_eq!(detail_with(&s, asked(), false, &unit), Detail::High, "a GPU's choice, not the shell's");
        assert_eq!(quality_with(&s, asked(), Detail::High, false, &unit), None);
    }

    /// A headless scene sets its own [`Toggle`], and still draws at the detail and quality the
    /// process asked for (#1551); a scene's own choice (`carplay-3d-low`) wins over the process's.
    #[test]
    fn scenes_keep_the_process_detail_and_quality() {
        let unit = body::get("CarPlay-800x480").expect("a head unit");
        let high = Asked::from_vars(Some("high"), Some("low"));
        assert_eq!(high, Asked { detail: Some(Detail::High), quality: Some(Quality::Low) });
        assert_eq!(Asked::from_vars(Some("ultra"), None), Asked::default(), "unreadable leaves it to the renderer");
        let mut s = crate::init();
        crate::bodies::carplay_3d_scene(&mut s);
        assert!(s.scene.view3d.on);
        assert_eq!(detail_with(&s, high, true, &unit), Detail::High, "SIMEE_SCENE_DETAIL=high on lavapipe");
        assert_eq!(quality_with(&s, high, Detail::High, false, &unit), Some(Quality::Low), "SIMEE_SCENE_QUALITY=low on a GPU");
        assert_eq!(detail_with(&s, Asked::default(), true, &unit), Detail::Low, "nothing asked: software's choice");
        assert_eq!(quality_with(&s, Asked::default(), Detail::High, false, &unit), None);
        crate::bodies::carplay_3d_low_scene(&mut s);
        assert_eq!(detail_with(&s, high, false, &unit), Detail::Low, "the scene's own detail");
        assert_eq!(quality_with(&s, high, Detail::Low, false, &unit), Some(Quality::Low));
    }

    /// A take renders at its scripted quality on lavapipe and WARP: no software step-down (#3658).
    #[test]
    fn a_scripted_run_or_the_variable_is_a_take() {
        assert!(take_asked(None, true));
        assert!(take_asked(Some(" 1 "), false) && take_asked(Some("true"), false));
        assert!(!take_asked(None, false) && !take_asked(Some("0"), false) && !take_asked(Some(""), false));
    }

    #[test]
    fn a_take_never_steps_down_for_a_cpu_adapter() {
        assert!(steps_down(true, false));
        assert!(!steps_down(true, true));
        assert!(!steps_down(false, false));
        let unit = body::get("CarPlay-800x480").expect("a head unit");
        assert_eq!(detail_for(None, steps_down(true, true), &unit), Detail::High);
        assert_eq!(quality_for(None, Detail::High, steps_down(true, true), &unit), None);
    }

    /// A CPU adapter draws a body with small parts' materials at low quality even with the High
    /// mesh asked for (#1532); a phone there, and any body on a GPU, follows the environment (high
    /// without one); the low mesh is always low; `SIMEE_SCENE_QUALITY` wins over all of it.
    #[test]
    fn software_caps_quality_unless_it_is_asked_for() {
        let phone = body::get("iPhone-17-Pro").expect("a phone");
        let unit = body::get("CarPlay-800x480").expect("a head unit");
        assert_eq!(quality_for(None, Detail::High, true, &unit), Some(Quality::Low), "SIMEE_SCENE_DETAIL=high on lavapipe");
        assert_eq!(quality_for(None, Detail::High, true, &phone), None);
        assert_eq!(quality_for(None, Detail::High, false, &unit), None);
        assert_eq!(quality_for(None, Detail::Low, false, &phone), Some(Quality::Low));
        assert_eq!(quality_for(Some(Quality::High), Detail::High, true, &unit), Some(Quality::High));
        assert_eq!(quality_for(Some(Quality::Medium), Detail::Low, false, &unit), Some(Quality::Medium));
        assert_eq!(parse_quality(Some(" High")), Some(Quality::High));
        assert_eq!(parse_quality(Some("ultra")), None);
        assert_eq!(parse_quality(None), None);
    }

    #[test]
    fn toggle_starts_from_the_environment_and_explains_a_missing_compositor() {
        let still = |p| View::new(p);
        assert_eq!(
            Toggle::from_env(None, None, true),
            (
                Toggle {
                    on: false,
                    supported: true,
                    preset: Preset::ThreeQuarter,
                    view: still(Preset::ThreeQuarter),
                    detail: None,
                    quality: None,
                    headsets: false
                },
                None
            )
        );
        assert!(Toggle::from_env(Some("3d"), None, true).0.on);
        assert!(Toggle::from_env(Some("3D"), Some("side"), true).0.on);
        let side = Toggle::from_env(None, Some("side"), true).0;
        assert_eq!((side.preset, side.view.camera_now()), (Preset::Side, Camera::preset(Preset::Side)));
        assert_eq!(Toggle::from_env(None, Some(" Face"), true).0.view.camera_now(), Camera::preset(Preset::Face));
        assert_eq!(Toggle::from_env(None, Some("back"), true).0.preset, Preset::Back);
        assert!(!Toggle::from_env(Some("flat"), None, true).0.on);
        let (t, msg) = Toggle::from_env(Some("3d"), None, false);
        assert!(!t.on);
        assert_eq!(msg.as_deref(), Some(UNAVAILABLE));
    }

    #[test]
    fn no_body_lists_the_form_factors_with_bodies() {
        let before = |f: FormFactor| matches!(f, FormFactor::Phone | FormFactor::Tablet | FormFactor::Foldable | FormFactor::Watch);
        assert_eq!(no_body(before), "The 3D view has bodies for phones, tablets, foldables and watches");
        assert_eq!(
            no_body(|_| true),
            "The 3D view has bodies for phones, tablets, foldables, watches, TVs, car head units and XR headsets and glasses"
        );
        assert_eq!(no_body(|f| f == FormFactor::Phone), "The 3D view has bodies for phones");
        assert_eq!(*NO_BODY, no_body(body::has_body));
        for f in FormFactor::ALL {
            assert!(NO_BODY.contains(no_body(|g| g == f).trim_start_matches("The 3D view has bodies for ")) == body::has_body(f), "{f:?}");
        }
    }

    #[test]
    fn flip_turns_it_on_and_off_only_where_it_can_draw() {
        let mut t = Toggle { supported: true, ..Toggle::default() };
        assert_eq!(t.flip(), None);
        assert!(t.on);
        assert_eq!(t.flip(), None);
        assert!(!t.on);
        let mut hot = Toggle::default();
        assert_eq!(hot.flip().as_deref(), Some(UNAVAILABLE));
        assert!(!hot.on);
    }

    #[test]
    fn a_phone_frame_goes_on_its_one_screen_upright_or_turned() {
        let b = body::get("iPhone-17").unwrap();
        let p = place(&b, (1206, 2622), Rotation::Deg0).unwrap();
        assert_eq!((p.display, p.face, p.quarters, p.hinge), (Display::Main, Face::Front, 0, 180.0));
        // Turned a quarter: the flat view shows it 2622x1206 and the body rolls with the panel.
        assert_eq!(place(&b, (2622, 1206), Rotation::Deg90).unwrap().quarters, 1);
        assert_eq!(place(&b, (1206, 2622), Rotation::Deg180).unwrap().quarters, 2);
        assert_eq!(place(&b, (2622, 1206), Rotation::Deg270).unwrap().quarters, 3);
        // A scaled stream is the same screen.
        assert_eq!(place(&b, (603, 1311), Rotation::Deg0).unwrap().quarters, 0);
    }

    #[test]
    fn a_foldable_shows_the_screen_its_frame_is() {
        let b = body::get("pixel_fold").unwrap();
        let inner = b.screen(Display::Inner).unwrap().px;
        let outer = b.screen(Display::Outer).unwrap().px;
        let open = place(&b, inner, Rotation::Deg0).unwrap();
        assert_eq!((open.display, open.face), (Display::Inner, Face::Front));
        let folded = place(&b, outer, Rotation::Deg0).unwrap();
        assert_eq!((folded.display, folded.face), (Display::Outer, Face::Back));
        assert_eq!(folded.hinge, b.fold.unwrap().hinge.range.0, "folded shut");
        assert_eq!(open.hinge, 180.0);
    }

    #[test]
    fn a_screen_stored_the_other_way_round_takes_the_frame_a_quarter_clockwise() {
        let b = body::get("iPhone-Duo").unwrap();
        let (w, h) = b.screen(Display::Inner).unwrap().px;
        let p = place(&b, (h, w), Rotation::Deg0).unwrap();
        assert_eq!((p.display, p.quarters), (Display::Inner, 3));
        // sim_core::screen_spec::Screen: a face UV (u, v) samples the frame at (v, 1 - u); the frame's
        // top-left corner is the face's top-right.
        assert_eq!(frame_uv([0.25, 0.5], p.quarters), [0.5, 0.75]);
        assert_eq!(frame_uv([1.0, 0.0], p.quarters), [0.0, 0.0]);
    }

    #[test]
    fn the_screen_rect_is_the_flat_screen_centered_in_the_stage() {
        // A 1000x800 slot at (100, 50), 2 px a point, 10 points of padding: a 1:2 screen fills
        // the 760 px high content box and is centered across its 960 px.
        assert_eq!(screen_rect([100.0, 50.0, 1000.0, 800.0], 2.0, [10.0, 0.5, 0.0, 0.0]), [410.0, 70.0, 380.0, 760.0]);
        // A wide screen fills the width instead.
        assert_eq!(screen_rect([0.0, 0.0, 400.0, 400.0], 1.0, [0.0, 2.0, 0.0, 0.0]), [0.0, 100.0, 400.0, 200.0]);
        // A body bleeding a tenth of the screen's height past it top and bottom: the margin is
        // 1/12 of the slot each side, so the 800 px slot holds a 666.7 px screen with 66.7 px of
        // room above and below it, a tenth of it. A bleed narrower than the padding leaves it.
        let [_, y, _, h] = screen_rect([0.0, 0.0, 1000.0, 800.0], 2.0, [10.0, 0.5, 0.0, 0.1]);
        assert!((h - 800.0 / 1.2).abs() < 1e-3 && (y - h * 0.1).abs() < 1e-3, "{y} {h}");
        assert_eq!(screen_rect([100.0, 50.0, 1000.0, 800.0], 2.0, [10.0, 0.5, 0.01, 0.01]), [410.0, 70.0, 380.0, 760.0]);
        assert_eq!(margin(0.1), 0.1 / 1.2);
        assert_eq!((margin(-1.0), margin(f32::NAN)), (0.0, 0.0));
    }

    #[test]
    fn frame_uv_follows_the_roll() {
        // Rolled a quarter clockwise, the screen's top-left corner is the frame's top-right.
        assert_eq!(frame_uv([0.0, 0.0], 1), [1.0, 0.0]);
        assert_eq!(frame_uv([1.0, 0.0], 1), [1.0, 1.0]);
        assert_eq!(frame_uv([0.25, 0.5], 0), [0.25, 0.5]);
        assert_eq!(frame_uv([0.0, 0.0], 2), [1.0, 1.0]);
        assert_eq!(frame_uv([0.0, 0.0], 3), [0.0, 1.0]);
    }

    fn cmd(c: char) -> KeyEvent {
        KeyEvent { key: Key::Command(c), mods: Mods { cmd: true, ..Mods::default() } }
    }

    #[test]
    fn keys_reach_face_on_the_saved_views_flip_and_spin() {
        assert_eq!(Command::for_key(&cmd('0')), Some(Command::FaceOn));
        assert_eq!(Command::for_key(&cmd('1')), Some(Command::View(Preset::ThreeQuarter)));
        assert_eq!(Command::for_key(&cmd('2')), Some(Command::View(Preset::Front)));
        assert_eq!(Command::for_key(&cmd('4')), Some(Command::View(Preset::Side)));
        assert_eq!(Command::for_key(&cmd('5')), Some(Command::View(Preset::Back)));
        assert_eq!(Command::for_key(&cmd('f')), Some(Command::Flip));
        assert_eq!(Command::for_key(&cmd('[')), Some(Command::Spin(-1)));
        assert_eq!(Command::for_key(&cmd(']')), Some(Command::Spin(1)));
        // ⌘3 is the toggle; ⌘S, ⌘L and ⌘⇧H stay the device's; plain keys are typing.
        for c in ['3', 's', 'l'] {
            assert_eq!(Command::for_key(&cmd(c)), None, "{c}");
        }
        let mut home = cmd('h');
        home.mods.shift = true;
        assert_eq!(Command::for_key(&home), None);
        let mut shifted = cmd('0');
        shifted.mods.shift = true;
        assert_eq!(Command::for_key(&shifted), None);
        assert_eq!(Command::for_key(&KeyEvent::from(Key::Text("0".into()))), None);
    }

    /// Steps `v` like `poll` does at 60 Hz from `from` to `to`, and counts the frames that drew.
    fn frames(v: &mut View, from: f64, to: f64) -> usize {
        let mut drew = 0;
        let mut t = from;
        while t <= to + 1e-9 {
            drew += usize::from(v.step(t));
            t += 1.0 / 60.0;
        }
        drew
    }

    #[test]
    fn a_still_view_draws_nothing_and_a_change_draws_only_while_it_moves() {
        let mut v = View::new(Preset::ThreeQuarter);
        assert_eq!(frames(&mut v, 0.0, 2.0), 0, "a still view asks for no frames");
        v.command(Command::FaceOn, 2.0);
        let drew = frames(&mut v, 2.0, 4.0);
        // ~250 ms at 60 Hz, plus the frame that lands it: then nothing.
        assert!((15..=17).contains(&drew), "{drew}");
        assert!(!v.moving());
        assert_eq!(v.camera_now(), Camera::preset(Preset::Face));
        assert_eq!(frames(&mut v, 4.0, 6.0), 0);
    }

    #[test]
    fn face_on_resets_the_camera_and_the_turn() {
        let mut v = View::new(Preset::Side);
        v.command(Command::Flip, 0.0);
        v.command(Command::Spin(1), 0.0);
        v.step(1.0);
        assert!(v.turn_now().flipped());
        v.camera.set(v.camera_now().orbit(30.0, 10.0).zoom_by(1.0).pan_by(20.0, 0.0, [400.0, 400.0]));
        v.command(Command::FaceOn, 1.0);
        v.step(1.1);
        assert!(v.moving(), "it animates");
        v.step(1.3);
        assert_eq!(v.camera_now(), Camera::preset(Preset::Face));
        // Front and upright: whole turns of each (it turned on round rather than back).
        let turn = v.turn_now();
        assert!(!turn.flipped() && turn == turn.home() && (turn.spin / std::f32::consts::TAU).fract() == 0.0, "{turn:?}");
    }

    #[test]
    fn a_saved_view_keeps_the_device_turned_and_flip_turns_it_back() {
        let mut v = View::new(Preset::ThreeQuarter);
        v.command(Command::Flip, 0.0);
        v.step(0.1);
        let mid = v.turn_now();
        assert!(mid.flip > 0.0 && mid.flip < std::f32::consts::PI, "mid-flip: {mid:?}");
        v.step(0.3);
        assert!(v.turn_now().flipped());
        v.command(Command::View(Preset::Front), 0.3);
        v.step(1.0);
        assert!(v.turn_now().flipped(), "the camera moved, the device didn't");
        assert_eq!(v.camera_now(), Camera::preset(Preset::Front));
        v.command(Command::Flip, 1.0);
        v.step(2.0);
        assert!(!v.turn_now().flipped());
        // Spins are quarter turns, a quick double press two of them.
        v.command(Command::Spin(1), 2.0);
        v.command(Command::Spin(1), 2.05);
        v.step(3.0);
        assert!((v.turn_now().spin + std::f32::consts::PI).abs() < 1e-5, "{:?}", v.turn_now());
    }

    #[test]
    fn a_new_view_interrupts_a_running_one_where_it_is() {
        let mut v = View::new(Preset::Front);
        v.command(Command::View(Preset::Side), 0.0);
        v.step(0.1);
        let mid = v.camera_now();
        v.command(Command::View(Preset::ThreeQuarter), 0.1);
        assert_eq!(v.camera.at(0.1), mid, "no jump");
        v.step(0.5);
        assert_eq!(v.camera_now(), Camera::preset(Preset::ThreeQuarter));
    }

    const SLOT: [f32; 2] = [600.0, 800.0];

    /// A drag by `by` points, in two moves, with `mods`, from a press on the drawn screen or
    /// not: whether the device had it, every phase.
    fn drag(v: &mut View, on_screen: bool, by: [f32; 2], mods: Mods) -> bool {
        let down = v.drag(Phase::Down, [0.0; 2], SLOT, mods, 0.0, on_screen);
        let half = [by[0] / 2.0, by[1] / 2.0];
        let moved = v.drag(Phase::Move, half, SLOT, mods, 0.0, on_screen);
        assert!(v.grabbing() || down);
        let up = v.drag(Phase::Up, by, SLOT, mods, 0.0, on_screen);
        assert!(!v.grabbing());
        assert!(down == moved && moved == up, "one owner from press to release");
        down
    }

    #[test]
    fn a_drag_beside_the_screen_orbits_and_with_shift_pans() {
        let mut v = View::new(Preset::Front);
        assert!(!drag(&mut v, false, [100.0, -40.0], Mods::default()));
        assert_eq!(v.camera_now(), Camera::preset(Preset::Front).orbit(100.0, -40.0), "the moves add up to the drag");
        let before = v.camera_now();
        let shift = Mods { shift: true, ..Mods::default() };
        assert!(!drag(&mut v, true, [80.0, 40.0], shift));
        assert_eq!(v.camera_now(), before.pan_by(80.0, 40.0, SLOT), "⇧ pans, on the screen too");
    }

    #[test]
    fn a_drag_on_the_drawn_screen_is_the_devices_unless_option_is_held() {
        let mut v = View::new(Preset::Front);
        assert!(drag(&mut v, true, [100.0, 0.0], Mods::default()));
        assert_eq!(v.camera_now(), Camera::preset(Preset::Front), "the camera stayed");
        assert!(!drag(&mut v, true, [100.0, 0.0], Mods { alt: true, ..Mods::default() }));
        assert_eq!(v.camera_now(), Camera::preset(Preset::Front).orbit(100.0, 0.0));
    }

    #[test]
    fn a_grab_stops_a_running_change_where_it_is() {
        let mut v = View::new(Preset::Front);
        v.command(Command::View(Preset::Side), 0.0);
        let mid = v.camera.at(0.1);
        v.drag(Phase::Down, [0.0; 2], SLOT, Mods::default(), 0.1, false);
        assert_eq!(v.camera.at(0.5), mid);
        assert!(!v.camera.moving(0.1));
    }

    #[test]
    fn a_grab_of_the_screen_stops_a_running_change_too() {
        let mut v = View::new(Preset::Front);
        v.command(Command::View(Preset::Side), 0.0);
        let mid = v.camera.at(0.1);
        assert!(v.drag(Phase::Down, [0.0; 2], SLOT, Mods::default(), 0.1, true), "the device has the drag");
        // The press-time mapping stays true: the camera is where the press saw it, through the drag.
        assert!(v.drag(Phase::Move, [30.0, 0.0], SLOT, Mods::default(), 0.3, true));
        assert_eq!(v.camera.at(0.5), mid);
        assert!(!v.camera.moving(0.3));
        assert!(v.drag(Phase::Up, [30.0, 0.0], SLOT, Mods::default(), 0.4, true));
        assert_eq!(v.camera_now(), mid);
    }

    #[test]
    fn scrolls_pinches_and_rotations_move_the_camera_and_the_device() {
        let mut v = View::new(Preset::Front);
        v.slot = SLOT;
        // A trackpad's two-finger scroll pans with the fingers.
        v.wheel(&WheelEvent::new(60.0, 0.0).precise(true), 0.0);
        let pan = v.camera_now().pan;
        assert!((pan[0] - 60.0 / 800.0).abs() < 1e-6 && pan[1] == 0.0, "{pan:?}");
        // A mouse wheel's notch (40 points) zooms in by log2(1.2); ⌘ makes a trackpad scroll zoom.
        v.wheel(&WheelEvent::new(0.0, 40.0), 0.0);
        assert!((v.camera_now().zoom - 1.2f32.log2()).abs() < 1e-5);
        v.wheel(&WheelEvent::new(0.0, -40.0).precise(true).mods(Mods { cmd: true, ..Mods::default() }), 0.0);
        assert!((v.camera_now().zoom - (1.2f32.log2() + 0.8f32.log2())).abs() < 1e-5);
        // A pinch to twice the size is one stop; a huge one stops at the limit.
        let before = v.camera_now().zoom;
        v.magnify(&MagnifyEvent::new(1.0), 0.0);
        assert!((v.camera_now().zoom - before - 1.0).abs() < 1e-5);
        v.magnify(&MagnifyEvent::new(1e9), 0.0);
        assert_eq!(v.camera_now().zoom, camera::ZOOM_LIMIT);
        v.magnify(&MagnifyEvent::new(-5.0), 0.0);
        assert!(v.camera_now().zoom.is_finite());
        // Two fingers turning spin the device with them, then it settles on a quarter turn.
        v.rotate(&RotateEvent::new(0.0).phase(GesturePhase::Began), 0.0);
        v.rotate(&RotateEvent::new(30.0).phase(GesturePhase::Moved), 0.0);
        v.rotate(&RotateEvent::new(35.0).phase(GesturePhase::Moved), 0.0);
        assert!((v.turn_now().spin - 65f32.to_radians()).abs() < 1e-5);
        v.rotate(&RotateEvent::new(0.0).phase(GesturePhase::Ended), 0.0);
        v.step(1.0);
        assert!((v.turn_now().spin - std::f32::consts::FRAC_PI_2).abs() < 1e-5, "{:?}", v.turn_now());
    }

    /// The on-screen angle (radians, counter-clockwise from the right) of the device's top as
    /// `v`'s camera sees it at its last step.
    fn top_on_screen(v: &View, back: bool) -> f32 {
        let f = camera::Framing {
            center: [0.0; 3],
            half: [36.0, 75.0, 4.0],
            screen: [0.0, 0.0, 4.0],
            screen_h: 140.0,
            flat: [0.0, 0.0, 1000.0],
        };
        let (vp, _) = v.camera_now().solve(&f, (1200, 1200), back);
        let m = v.turn_now().matrix([0.0; 3]);
        let c = camera::apply(&vp, camera::apply(&m, [0.0; 3]));
        let top = camera::apply(&vp, camera::apply(&m, [0.0, 75.0, 0.0]));
        (top[1] - c[1]).atan2(top[0] - c[0])
    }

    /// How far it turned from `a` to `b` on screen, counter-clockwise positive, the short way.
    fn turned(a: f32, b: f32) -> f32 {
        use std::f32::consts::{PI, TAU};
        (b - a + PI).rem_euclid(TAU) - PI
    }

    /// The views a spin is checked from: (name, camera, the screen shown faces the back).
    fn spin_views() -> [(&'static str, Camera, bool); 4] {
        [
            ("front", Camera::preset(Preset::Front), false),
            ("⌘5 back", Camera::preset(Preset::Back), false),
            ("orbited 135°", Camera { yaw: 135f32.to_radians(), ..Camera::preset(Preset::Front) }, false),
            ("a folded book's cover screen", Camera::preset(Preset::Front), true),
        ]
    }

    #[test]
    fn spin_keys_turn_the_way_they_say_on_screen_from_any_side() {
        for (name, cam, back) in spin_views() {
            let mut v = View::new(Preset::Front);
            v.camera.set(cam);
            v.back = back;
            let before = top_on_screen(&v, back);
            v.command(Command::Spin(1), 0.0);
            v.step(1.0);
            let after = top_on_screen(&v, back);
            assert!(turned(before, after) < -0.5, "{name}: ⌘] turns clockwise: {before} -> {after}");
            v.command(Command::Spin(-1), 1.0);
            v.command(Command::Spin(-1), 1.05);
            v.step(2.0);
            let ccw = top_on_screen(&v, back);
            assert!(turned(before, ccw) > 0.5, "{name}: ⌘[ ⌘[ ends counter-clockwise of the start: {before} -> {ccw}");
        }
    }

    #[test]
    fn a_trackpad_rotation_turns_the_device_with_the_fingers_from_any_side() {
        for (name, cam, back) in spin_views() {
            let mut v = View::new(Preset::Front);
            v.camera.set(cam);
            v.back = back;
            let before = top_on_screen(&v, back);
            // Counter-clockwise fingers (RotateEvent's degrees are positive counter-clockwise).
            v.rotate(&RotateEvent::new(0.0).phase(GesturePhase::Began), 0.0);
            v.rotate(&RotateEvent::new(30.0).phase(GesturePhase::Moved), 0.0);
            let after = top_on_screen(&v, back);
            assert!(turned(before, after) > 0.1, "{name}: the device follows the fingers: {before} -> {after}");
        }
    }

    #[test]
    fn a_rotation_during_a_flip_leaves_the_flip_to_land() {
        let mut v = View::new(Preset::Front);
        v.command(Command::Flip, 0.0);
        // Two fingers turn 20° and lift while it's still turning over.
        v.rotate(&RotateEvent::new(0.0).phase(GesturePhase::Began), 0.05);
        v.rotate(&RotateEvent::new(20.0).phase(GesturePhase::Moved), 0.1);
        v.rotate(&RotateEvent::new(0.0).phase(GesturePhase::Ended), 0.15);
        v.step(1.0);
        let t = v.turn_now();
        assert!((t.flip - std::f32::consts::PI).abs() < 1e-5, "turned all the way over, not left edge on: {t:?}");
        assert!(t.spin.abs() < 1e-5, "20° settles back on the nearest quarter: {t:?}");
        // And a ⌘] mid-flip doesn't re-time the flip: each lands on its own schedule.
        let mut v = View::new(Preset::Front);
        v.command(Command::Flip, 0.0);
        let mid = v.turn_at(0.2);
        v.command(Command::Spin(1), 0.1);
        assert_eq!(v.turn_at(0.2).flip, mid.flip, "the flip runs on as it was");
    }

    #[test]
    fn scroll_momentum_continues_a_pan_but_never_freezes_a_view_change() {
        let mut v = View::new(Preset::ThreeQuarter);
        v.slot = SLOT;
        let coast = || WheelEvent::new(20.0, 0.0).precise(true).momentum(true);
        // A flick: the fingers pan, then the pan coasts on.
        v.wheel(&WheelEvent::new(40.0, 0.0).precise(true), 0.0);
        v.wheel(&coast(), 0.02);
        assert!((v.camera_now().pan[0] - 60.0 / 800.0).abs() < 1e-6, "momentum carries the user's pan on: {:?}", v.camera_now());
        // ⌘0 while it's still coasting: the rest of the coast leaves the change alone.
        v.command(Command::FaceOn, 0.05);
        v.wheel(&coast(), 0.1);
        v.wheel(&coast(), 0.15);
        v.step(1.0);
        assert_eq!(v.camera_now(), Camera::preset(Preset::Face));
        // Momentum with no gesture of the user's behind it does nothing either.
        let mut still = View::new(Preset::Front);
        still.wheel(&coast(), 0.0);
        assert_eq!(still.camera_now(), Camera::preset(Preset::Front));
    }

    /// The hinge's wiring (#154): what goes to the device through the API's `fold`, and what the
    /// drawn hinge does meanwhile, on a recording API.
    mod hinge_wiring {
        use super::super::*;
        use rune::{Env, Runtime};
        use serde_json::{Value, json};
        use std::time::{Duration, Instant};

        static CALLS: Mutex<Vec<Value>> = Mutex::new(Vec::new());

        /// Records each `fold`; a device whose name starts with `fail` refuses every one.
        fn record(_: &mut sim_api::Session, method: &str, p: &Value) -> Result<Value, String> {
            assert_eq!(method, "fold");
            CALLS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(p.clone());
            if p["device"].as_str().is_some_and(|d| d.starts_with("fail")) {
                Err("the display tool is busy".into())
            } else {
                Ok(Value::Null)
            }
        }

        fn calls(device: &str) -> Vec<Value> {
            CALLS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).iter().filter(|p| p["device"] == device).cloned().collect()
        }

        /// The calls to `device` once there are `n`.
        fn wait_calls(device: &str, n: usize) -> Vec<Value> {
            let start = Instant::now();
            while calls(device).len() < n {
                assert!(start.elapsed() < Duration::from_secs(5), "{n} calls to {device}: {:?}", calls(device));
                std::thread::sleep(Duration::from_millis(2));
            }
            calls(device)
        }

        fn run(rt: &mut Runtime<State>, secs: f64) {
            for _ in 0..(secs * 60.0).round() as usize {
                rt.frame(1.0 / 60.0);
            }
        }

        /// Waits for the answer to a `fold` that is out, for the next frame to take in. Frames here
        /// are on the test's clock and answers on the host's: without this, a slow host answers the
        /// first call after every frame has been drawn, and no other angle goes (#5149).
        fn answered(rt: &Runtime<State>) {
            let hinge = &rt.state.scene.hinge;
            let start = Instant::now();
            while hinge.throttle.in_flight() && !inbox(&hinge.inbox).replied {
                assert!(start.elapsed() < Duration::from_secs(5), "the fold call was never answered");
                std::thread::sleep(Duration::from_millis(1));
            }
        }

        /// A foldable scene in 3D on the recording API, its angles going to `device`.
        fn foldable(scene: fn(&mut State), device: &str, android: bool) -> Runtime<State> {
            let mut s = crate::init();
            scene(&mut s);
            s.scene.view3d = Toggle { on: true, supported: true, ..Toggle::default() };
            s.api = record;
            let mut rt = Runtime::new(s, crate::view::view, (1340.0, 870.0), Env::new(true, 2.0));
            rt.poll = Some(crate::poll);
            rt.frame(0.0);
            rt.frame(1.0 / 60.0);
            let sync = rt.state.scene.hinge.track.as_ref().expect("a track").profile.sync;
            rt.state.scene.hinge.dest = Some(Dest { device: device.into(), android, sync });
            rt
        }

        /// The iPhone Duo on iOS 27.2: its continuous hinge takes any angle.
        fn duo(device: &str) -> Runtime<State> {
            foldable(crate::bodies::duo_scene, device, false)
        }

        /// The Duo scene's device on a runtime its continuous hinge isn't verified on.
        fn duo_postures_scene(s: &mut State) {
            crate::bodies::duo_scene(s);
            for d in s.devices.iter_mut().filter(|d| d.udid == "H8") {
                d.runtime_id = "com.apple.CoreSimulator.SimRuntime.iOS-27-1".into();
            }
        }

        /// The iPhone Duo where it takes postures only (the display tool).
        fn duo_postures(device: &str) -> Runtime<State> {
            foldable(duo_postures_scene, device, false)
        }

        fn target(rt: &Runtime<State>) -> f32 {
            rt.state.scene.hinge.track.as_ref().expect("a track").target()
        }

        fn drawn(rt: &Runtime<State>) -> f32 {
            hinge_angle(&rt.state).expect("drawn")
        }

        /// Drags the slider from `from` degrees to `to` and holds it there, not let go.
        fn drag(rt: &mut Runtime<State>, from: f32, to: f32) -> (f32, f32) {
            let r = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("hinge-slider")).expect("the slider").rect;
            let (y, x) = (r[1] + r[3] / 2.0, |a: f32| r[0] + r[2] * a / 180.0);
            rt.pointer_down(x(from), y);
            rt.frame(1.0 / 60.0);
            rt.pointer_move(x(to), y);
            rt.frame(1.0 / 60.0);
            (x(to), y)
        }

        #[test]
        fn the_api_gets_an_angle_or_a_posture_name_for_the_device_it_was_meant_for() {
            let continuous = Dest { device: "D1".into(), android: false, sync: hinge::IPHONE_DUO.sync };
            assert_eq!(fold_params(&continuous, 61.5), Some(json!({"device": "D1", "angle": 61.5, "continuous": true})));
            let duo = Dest { device: "D1".into(), android: false, sync: hinge::IPHONE_DUO_POSTURES.sync };
            assert_eq!(fold_params(&duo, 60.0), Some(json!({"device": "D1", "posture": "half-opened"})));
            assert_eq!(fold_params(&duo, 40.0), Some(json!({"device": "D1", "posture": "closed"})));
            assert_eq!(fold_params(&duo, 177.0), Some(json!({"device": "D1", "posture": "opened"})));
            let fold = Dest { device: "pixel_fold".into(), android: true, sync: hinge::Sync::Angles };
            assert_eq!(fold_params(&fold, 72.5), Some(json!({"device": "pixel_fold", "platform": "android", "angle": 72.5})));
            let none = Dest { sync: hinge::Sync::Postures(&[]), ..duo };
            assert_eq!(fold_params(&none, 60.0), None, "no posture to name");
        }

        /// The iPhone Duo on iOS 27.2 gets angles as a drag goes (`continuous`), at most one every
        /// [`hinge::SEND_EVERY`], and where it is let go is where it stays: no posture snap.
        #[test]
        fn a_drag_on_a_continuous_duo_streams_its_angles() {
            let device = "duo-continuous";
            let mut rt = duo(device);
            assert_eq!(rt.state.scene.hinge.track.as_ref().expect("a track").profile.sync, hinge::Sync::Angles);
            let (mut x, y) = drag(&mut rt, 170.0, 150.0);
            for _ in 0..30 {
                x -= 4.0;
                rt.pointer_move(x, y);
                rt.frame(1.0 / 60.0);
                answered(&rt);
            }
            let held = target(&rt);
            let mid = wait_calls(device, 3);
            assert!(mid.iter().all(|p| p["continuous"] == true && p["angle"].is_number() && p.get("posture").is_none()), "{mid:?}");
            assert!(mid.len() <= 1 + (31.0 / 60.0 / hinge::SEND_EVERY).ceil() as usize, "throttled: {} calls", mid.len());
            rt.pointer_up(x, y);
            for _ in 0..60 {
                rt.frame(1.0 / 60.0);
                answered(&rt);
            }
            assert!((target(&rt) - held).abs() < 1e-3, "rests where let go: {} vs {held}", target(&rt));
            let last = calls(device).last().and_then(|p| p["angle"].as_f64()).expect("an angle");
            assert!((last - f64::from(held)).abs() < 1e-3, "the last angle sent is where it rests: {last}");
        }

        /// Owner's ask: the guest's posture matches the drawn angle. Let go at 60° the Duo is sent
        /// the book and the drawn hinge sweeps to 100°; at 40°, closed and 0°; at 150°, opened and
        /// 177°. Nothing goes while the hand holds it, and no later report moves it elsewhere.
        #[test]
        fn letting_go_on_a_duo_sweeps_the_drawn_hinge_to_the_posture_sent() {
            // The scene rests open but the device's posture isn't known: even open goes.
            for (from, at, posture, angle) in
                [(170.0, 60.0, Some("half-opened"), 100.0), (170.0, 40.0, Some("closed"), 0.0), (90.0, 150.0, Some("opened"), 177.0)]
            {
                let device = format!("duo-release-{at}");
                let mut rt = duo_postures(&device);
                let (x, y) = drag(&mut rt, from, at);
                run(&mut rt, 0.5);
                assert!((target(&rt) - at).abs() < 2.0, "{at}: the hand's angle while held: {}", target(&rt));
                assert!(calls(&device).is_empty(), "{at}: a posture device gets nothing mid-drag");
                rt.pointer_up(x, y);
                rt.frame(1.0 / 60.0);
                assert_eq!(target(&rt), angle, "{at}: the drawn hinge goes where the device goes");
                let k = rt.state.scene.hinge.track.as_ref().expect("a track");
                let sweep = if angle > at { hinge::IPHONE_DUO.open } else { hinge::IPHONE_DUO.close };
                let share = f64::from((angle - k.at(rt.state.scene.view3d.view.clock)).abs() / 180.0).clamp(hinge::SHORTEST_SHARE, 1.0);
                assert!((k.seconds() - sweep.seconds * share).abs() < 0.02, "{at}: on the profile's curve: {}", k.seconds());
                let mid = drawn(&rt);
                let sent = posture.map(|p| json!({"device": device, "posture": p}));
                assert_eq!(wait_calls(&device, sent.iter().len()), sent.into_iter().collect::<Vec<_>>(), "{at}");
                assert!((mid - at).abs() < 3.0, "{at}: it sets off from where it was drawn: {mid}");
                run(&mut rt, 1.0);
                assert_eq!(drawn(&rt), angle, "{at}: drawn and sent agree");
                let n = calls(&device).len();
                run(&mut rt, hinge::QUIET_AFTER_SEND + 0.5);
                assert_eq!((drawn(&rt), calls(&device).len()), (angle, n), "{at}: and stay so");
            }
        }

        /// A keyboard or VoiceOver step on a Duo moves one posture its way (closed, book, open):
        /// the drawn hinge sweeps there with the step and, once steps settle, that posture goes.
        #[test]
        fn one_step_on_a_duo_moves_one_posture_each_way() {
            // (the posture the device is at, the step, where it goes, the posture sent)
            let cases = [
                (177.0, -1.0, 100.0, Some("half-opened")),
                (100.0, -1.0, 0.0, Some("closed")),
                (0.0, -1.0, 0.0, None),
                (0.0, 1.0, 100.0, Some("half-opened")),
                (100.0, 1.0, 177.0, Some("opened")),
                (177.0, 1.0, 177.0, None),
            ];
            for (n, (at, dir, to, sent)) in cases.into_iter().enumerate() {
                let device = format!("duo-step-{n}");
                let mut rt = duo_postures(&device);
                // The device is at `at` (a posture it was sent): the first one in a different place sends.
                rt.state.scene.hinge.track.as_mut().expect("a track").sweep(at, 0.0);
                rt.state.scene.hinge.throttle.seen(at);
                run(&mut rt, 1.0);
                assert_eq!(target(&rt), at, "{n}: starts at the posture");
                let now = rt.state.scene.view3d.view.clock;
                step_hinge(&mut rt.state, at + dir * hinge::STEP, now);
                assert_eq!(target(&rt), to, "{n}: one step is one posture");
                run(&mut rt, hinge::STEP_SETTLE + 0.1);
                assert_eq!(target(&rt), to, "{n}: and stays there");
                let want: Vec<_> = sent.map(|p| json!({"device": device, "posture": p})).into_iter().collect();
                assert_eq!(wait_calls(&device, want.len()), want, "{n}");
                run(&mut rt, 1.0);
                assert_eq!((drawn(&rt), calls(&device).len()), (to, want.len()), "{n}: one sweep, one call");
            }
        }

        /// Presses in a run each move a posture; one sweep ends it and the last posture is sent once.
        #[test]
        fn a_run_of_steps_on_a_duo_sends_the_last_posture_once() {
            let device = "duo-steps";
            let mut rt = duo_postures(device);
            for _ in 0..2 {
                let (now, at) = (rt.state.scene.view3d.view.clock, target(&rt));
                step_hinge(&mut rt.state, at - hinge::STEP, now);
                rt.frame(0.1);
            }
            assert_eq!(target(&rt), 0.0, "open, book, closed");
            assert!(calls(device).is_empty(), "nothing while stepping");
            run(&mut rt, hinge::STEP_SETTLE + 0.1);
            assert_eq!(wait_calls(device, 1), [json!({"device": device, "posture": "closed"})]);
            run(&mut rt, 1.0);
            assert_eq!((drawn(&rt), calls(device).len()), (0.0, 1));
        }

        /// The Duo is at the book when 3D comes on (sent from the toolbar with 3D off): dragging
        /// the slider to 160° and letting go sends opened, not nothing.
        #[test]
        fn a_duo_at_the_book_when_3d_comes_on_opens_from_the_slider() {
            let device = "duo-book-on";
            let mut s = crate::init();
            duo_postures_scene(&mut s);
            s.api = record;
            s.scene.view3d = Toggle { on: false, supported: true, ..Toggle::default() };
            s.scene.hinge.known = Some(("H8".into(), 100.0));
            s.scene.view3d.on = true;
            let mut rt = Runtime::new(s, crate::view::view, (1340.0, 870.0), Env::new(true, 2.0));
            rt.poll = Some(crate::poll);
            rt.frame(0.0);
            rt.frame(1.0 / 60.0);
            let sync = rt.state.scene.hinge.track.as_ref().expect("a track").profile.sync;
            rt.state.scene.hinge.dest = Some(Dest { device: device.into(), android: false, sync });
            run(&mut rt, 0.5);
            assert_eq!(target(&rt), 100.0, "drawn at the posture it was sent");
            let (x, y) = drag(&mut rt, 100.0, 160.0);
            rt.pointer_up(x, y);
            rt.frame(1.0 / 60.0);
            assert_eq!(wait_calls(device, 1), [json!({"device": device, "posture": "opened"})]);
            run(&mut rt, 1.0);
            assert_eq!(drawn(&rt), 177.0);
        }

        /// A stale known posture (open, while the device was folded to the book from the CLI) is
        /// drawn but never taken as sent: letting go at open still sends opened.
        #[test]
        fn a_stale_known_posture_never_swallows_a_release() {
            let device = "duo-stale";
            let mut s = crate::init();
            duo_postures_scene(&mut s);
            s.api = record;
            s.scene.view3d = Toggle { on: false, supported: true, ..Toggle::default() };
            s.scene.hinge.known = Some(("H8".into(), 177.0));
            s.scene.view3d.on = true;
            let mut rt = Runtime::new(s, crate::view::view, (1340.0, 870.0), Env::new(true, 2.0));
            rt.poll = Some(crate::poll);
            rt.frame(0.0);
            rt.frame(1.0 / 60.0);
            let sync = rt.state.scene.hinge.track.as_ref().expect("a track").profile.sync;
            rt.state.scene.hinge.dest = Some(Dest { device: device.into(), android: false, sync });
            run(&mut rt, 0.5);
            assert_eq!(target(&rt), 177.0, "drawn at the posture last sent");
            let (x, y) = drag(&mut rt, 177.0, 170.0);
            rt.pointer_up(x, y);
            rt.frame(1.0 / 60.0);
            assert_eq!(wait_calls(device, 1), [json!({"device": device, "posture": "opened"})]);
        }

        /// A Duo whose posture isn't known when 3D comes on (inner screen: the book or open) gets
        /// whatever the slider ends at, even the posture the view rests at.
        #[test]
        fn a_duo_of_unknown_posture_is_sent_the_first_release() {
            let device = "duo-unknown";
            let mut rt = duo_postures(device);
            let (x, y) = drag(&mut rt, 170.0, 160.0);
            rt.pointer_up(x, y);
            rt.frame(1.0 / 60.0);
            assert_eq!(wait_calls(device, 1), [json!({"device": device, "posture": "opened"})]);
        }

        /// A device that takes any angle gets them as a drag goes; the last angle still waiting
        /// when 3D turns off goes anyway, to the device it was meant for.
        #[test]
        fn the_last_angle_lands_when_3d_turns_off() {
            let device = "fold-flush";
            let mut rt = foldable(crate::bodies::foldable_scene, device, true);
            let owed = owe_an_angle(&mut rt);
            rt.state.scene.view3d.on = false;
            rt.frame(1.0 / 60.0);
            assert!(rt.state.scene.hinge.track.is_none(), "the track goes with 3D");
            wait_for_angle(device, owed);
            assert!(calls(device).iter().all(|p| p["platform"] == "android"));
        }

        /// The same when another device is selected: the angle goes to the foldable, not the new one.
        #[test]
        fn the_last_angle_goes_to_its_own_device_after_a_switch() {
            let device = "fold-switch";
            let mut rt = foldable(crate::bodies::foldable_scene, device, true);
            let owed = owe_an_angle(&mut rt);
            rt.state.selected = Some("pixel_9".into());
            rt.frame(1.0 / 60.0);
            wait_for_angle(device, owed);
            assert!(calls("pixel_9").is_empty(), "nothing to the phone");
        }

        /// Drags until an angle waits behind the last one sent (moves closer together than
        /// [`hinge::SEND_EVERY`]), and returns it.
        fn owe_an_angle(rt: &mut Runtime<State>) -> f32 {
            let (mut x, y) = drag(rt, 170.0, 120.0);
            for _ in 0..40 {
                x -= 2.0;
                rt.pointer_move(x, y);
                rt.frame(1.0 / 240.0);
                if let Some(a) = rt.state.scene.hinge.throttle.pending() {
                    return a;
                }
            }
            panic!("no angle waited: {:?}", rt.state.scene.hinge.throttle);
        }

        /// Waits for `angle` to reach `device` as the last call.
        fn wait_for_angle(device: &str, angle: f32) {
            let start = Instant::now();
            let last = || calls(device).last().and_then(|p| p["angle"].as_f64());
            while last().is_none_or(|a| (a - f64::from(angle)).abs() > 1e-3) {
                assert!(start.elapsed() < Duration::from_secs(5), "{angle} never reached {device}: {:?}", calls(device));
                std::thread::sleep(Duration::from_millis(2));
            }
        }

        /// A refused call is tried once more, then its error shows.
        #[test]
        fn a_refused_fold_is_retried_once_then_shown() {
            let device = "fail-duo";
            let mut rt = duo_postures(device);
            let now = rt.state.scene.view3d.view.clock;
            toggle_hinge(&mut rt.state, now);
            rt.frame(1.0 / 60.0);
            wait_calls(device, 1);
            for _ in 0..30 {
                rt.frame(1.0 / 60.0);
                std::thread::sleep(Duration::from_millis(2));
            }
            assert_eq!(wait_calls(device, 2), vec![json!({"device": device, "posture": "closed"}); 2], "the same posture twice");
            assert_eq!(rt.state.status.as_deref(), Some("fold: the display tool is busy"));
            run(&mut rt, 0.5);
            assert_eq!(calls(device).len(), 2, "and no more");
        }

        /// Neither 3D off nor a phone costs a poll anything: the mailbox isn't remade each frame.
        #[test]
        fn no_hinge_costs_nothing_per_poll() {
            let mut rt = duo("duo-idle");
            rt.state.scene.view3d.on = false;
            rt.frame(1.0 / 60.0);
            let inbox = Arc::as_ptr(&rt.state.scene.hinge.inbox);
            run(&mut rt, 0.2);
            assert_eq!(Arc::as_ptr(&rt.state.scene.hinge.inbox), inbox, "the same mailbox: nothing allocated");
            assert!(rt.state.scene.hinge.track.is_none() && rt.state.scene.hinge.dest.is_none());
        }
    }
}
