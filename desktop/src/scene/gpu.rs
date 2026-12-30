//! The compositor: with the 3D view off it draws Rune's default frame (`Frame::draw_ui`), so the
//! window is what it is without one. With it on it draws the frame through
//! `Renderer::draw_with_backdrop`; at the scene's slot, while the pass is closed, it renders the
//! body into its own 4x MSAA color and depth targets (Rune's passes have neither), sampling the
//! flat screen's rect of the backdrop copy for the live screen, then draws the resolved picture
//! into the slot. The body is shaded as glass and metal under a studio fixed to the camera, over
//! a floor that carries its contact shadow (scene.wgsl; the materials are `layout::material`). Nothing is cached between frames: the window draws only when something changed
//! (a device frame, input, a resize), so a still scene costs nothing.
//!
//! The pass takes its target's size and screen picture from a [`Stage`], which the window builds from Rune's
//! effect slot and `offscreen` builds from a frame (#3887), so a take draws with the same pass and shader.

/// Black at its own alpha over an opaque target: color blends by alpha, alpha accumulates to 1.
const FLOOR_SHADOW_BLEND: wgpu::BlendState = wgpu::BlendState {
    color: wgpu::BlendComponent {
        src_factor: wgpu::BlendFactor::SrcAlpha,
        dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
        operation: wgpu::BlendOperation::Add,
    },
    alpha: wgpu::BlendComponent {
        src_factor: wgpu::BlendFactor::One,
        dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
        operation: wgpu::BlendOperation::Add,
    },
};

/// The scene shader: scene.wgsl with environment.wgsl (#1378, the glass) appended, then one file
/// per environment preset (#1766), one sorted line each. One module, so the files share one
/// namespace: a test checks no name is defined twice.
pub(crate) const SCENE_WGSL: &str = concat!(
    include_str!("scene.wgsl"),
    "\n",
    include_str!("environment.wgsl"),
    "\n",
    include_str!("environment_city.wgsl"),
    "\n",
    include_str!("environment_forest.wgsl"),
    "\n",
    include_str!("environment_highway.wgsl"),
    "\n",
    include_str!("environment_jog.wgsl"),
);

use std::num::NonZeroU64;
use std::sync::Arc;

use rune::compose::{Compositor, DeviceKey, Frame};
use rune::render::{EffectPhase, EffectSite};
use rune::wgpu;
use sim_body::body::{self, Body, Bounds, Detail, Display, HingeAxis, Mesh, Role};
use sim_body::environment::Quality;
use sim_body::hinge::face_source;
use sim_body::scene::glasses;
use sim_body::screen_hold::{Hold, Show};
#[cfg(test)]
use sim_core::screen_spec::Face;

use super::camera::{self, Camera, Framing, Mat4, Studio, Turn};
use super::layout::{self, STRIDE};
use super::pick::{Pick, Solid, Target};
use super::{MARK, Placement};
use crate::State;

#[path = "offscreen.rs"]
mod offscreen;
mod target;

const SAMPLES: u32 = 4;
/// The color format the window draws the scene in: sRGB-encoded on store, so the shader's linear
/// output blends and shows as the window's own surface does. An offscreen take draws in
/// [`offscreen::COLOR`] instead (a [`Gpu`]'s `color`).
const COLOR: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8UnormSrgb;
const DEPTH: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;
/// Bytes of the frame uniform (`Frame` in scene.wgsl) and of one draw's (`Draw`).
const FRAME_BYTES: u64 = 224 + super::environment::VEC4 as u64 * 16;
const DRAW_BYTES: u64 = 96;
/// How dark the contact shadow is at its middle (a share of the stage's color taken away), how
/// far it fades beyond the body's footprint and how far under the body the floor lies, the last
/// two as shares of the body's height.
const SHADOW: f32 = 0.62;
const SHADOW_BLUR: f32 = 0.16;
const FLOOR_GAP: f32 = 0.012;

/// What one frame of the scene draws, read from the state before Rune's passes borrow it.
struct Job {
    body: Arc<Body>,
    mesh: Arc<Mesh>,
    placement: Placement,
    /// The hinge angle drawn this frame ([`super::hinge_angle`]): the screen's rest angle until
    /// the view tracks the hinge. The camera frames the body open flat (`placement.hinge` is
    /// flat), so neither a fold in motion nor a swap of screens moves the camera or swaps the
    /// model: one body at every angle.
    hinge: f32,
    /// Where the hinge rests for the screen shown (`super::place`): where the live screen's box
    /// is for a face-on view.
    rest: f32,
    /// The device whose screens the faces show (each display's last frame is kept per device).
    device: String,
    camera: Camera,
    turn: Turn,
    /// The studio light (#2157).
    studio: Studio,
    /// The screen shown faces away from the front once the hinge is set (a book's cover screen
    /// folded shut, any back-face screen); a flip's cover screen on its lid faces the front shut.
    back: bool,
    /// A second body standing beside this one, at its real size (#506).
    mate: Option<Mate>,
    /// Which frames of each display to stage and keep, and whether the live face shows its
    /// display's kept frame (a blank frame mid-posture-change, #896): `super::Hinge::hold`.
    hold: Hold<Display>,
    /// The quality its materials draw at when it isn't the environment's ([`super::quality`]): low
    /// with the low mesh or a CPU drawing a cabin, so the shader's costly effects stay off.
    quality: Option<Quality>,
}

/// The second body of a pair: it stands beside the first ([`body::beside`]) and shows its own
/// screen, a second flat element of the stage (`super::companion_rect`).
#[derive(Clone)]
pub struct Mate {
    body: Arc<Body>,
    mesh: Arc<Mesh>,
    placement: Placement,
    back: bool,
    /// The aspect ratio of its flat screen.
    pub aspect: f32,
}

impl Mate {
    pub fn new(body: Arc<Body>, placement: Placement, aspect: f32, detail: Detail) -> Mate {
        let mesh = body::cached_mesh_at(&body, detail);
        Mate { back: facing_back(&body, &placement), body, mesh, placement, aspect }
    }
}

/// One body's geometry: its mesh as the scene lays it (rolled to read upright, a panel's hinge
/// set), whichever of a [`Job`]'s bodies it is.
struct Item<'a> {
    body: &'a Body,
    mesh: &'a Mesh,
    placement: Placement,
    back: bool,
}

/// One frame's camera and the body's turn, solved for its slot.
struct Solved {
    view_proj: Mat4,
    eye: [f32; 3],
    /// The scene's [`Turn`] about the middle of its box, applied after each body's placement.
    turn: Mat4,
    /// Where the second body's center moves to stand beside the first (the placement's, before
    /// the turn).
    shift: [f32; 3],
    /// Where the live screen's corners land, slot device pixels, when it faces the camera (where
    /// the screen was at rest: tests hold the camera's maths to the flat view's with it, and
    /// [`Job::pick`] is what the pointer uses).
    #[cfg(test)]
    screen: Option<[[f32; 2]; 4]>,
    /// The box the turned scene fills (its center and half size, world): what the floor lies under.
    body: ([f32; 3], [f32; 3]),
}

/// What [`Item::bounds`] was asked: the mesh's identity and the bits of each panel's transform.
#[derive(PartialEq, Eq, Hash)]
struct BoundsKey {
    mesh: usize,
    indices: usize,
    models: [[[u32; 4]; 4]; 2],
}

/// Boxes already walked. A turning body asks under a new transform each frame, so the map is
/// emptied at a size rather than grown without end.
static BOUNDS: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<BoundsKey, Bounds>>> =
    std::sync::LazyLock::new(Default::default);
const BOUNDS_CAP: usize = 256;

impl Item<'_> {
    /// The box the live screen's face fills, placed (without the turn).
    fn screen_box(&self, root: &Mat4) -> Bounds {
        let models = [self.panel(root, 0), self.panel(root, 1)];
        let mesh = self.mesh;
        let live = Role::Screen(self.placement.display);
        let points = mesh.parts.iter().filter(|p| p.role == live).flat_map(move |part| {
            let m = models[part.panel.min(1)];
            mesh.part_positions(part).iter().map(move |&p| camera::apply(&m, p))
        });
        camera::bounds(points)
    }

    /// The body's roll about z: clockwise as its screen is seen (from the back for a back-face
    /// screen).
    fn root(&self) -> Mat4 {
        sim_body::scene::frame::root(&self.placement, self.back)
    }

    /// Each panel's transform: the one the body's motion profile holds still stays put, and the
    /// other turns about the hinge (panel 1 by the hinge's transform, panel 0 by its inverse).
    fn panel(&self, root: &Mat4, panel: usize) -> Mat4 {
        sim_body::scene::frame::panel_model(self.body, root, self.placement.hinge, panel)
    }

    /// The box the drawn body fills (every vertex under its panel's transform): what the camera
    /// frames, a folded foldable's stacked panels included.
    fn bounds(&self, root: &Mat4) -> Bounds {
        let models = [self.panel(root, 0), self.panel(root, 1)];
        let mesh = self.mesh;
        // A view build asks again and again for the same box (the camera, the margins, `bleed`),
        // each time a walk over every vertex of a mesh of up to 600k indices: remember it by the
        // mesh (cached meshes live as long as the process) and the transforms it was walked under.
        let key = BoundsKey {
            mesh: mesh as *const Mesh as usize,
            indices: mesh.indices.len() + mesh.positions.len(),
            models: models.map(|m| m.map(|r| r.map(f32::to_bits))),
        };
        if let Some(b) = BOUNDS.lock().unwrap_or_else(|e| e.into_inner()).get(&key) {
            return *b;
        }
        // Each vertex once: a part's positions, and a panel's skin (three parts on the same
        // vertices) by its band alone.
        let points = mesh.parts.iter().filter(|p| !matches!(p.role, Role::Glass | Role::Back)).flat_map(move |part| {
            let m = models[part.panel.min(1)];
            mesh.part_positions(part).iter().map(move |&p| camera::apply(&m, p))
        });
        let b = camera::bounds(points);
        let mut cache = BOUNDS.lock().unwrap_or_else(|e| e.into_inner());
        if cache.len() >= BOUNDS_CAP {
            cache.clear();
        }
        cache.insert(key, b);
        b
    }
}

impl Job {
    fn from_state(s: &State) -> Option<Job> {
        let body = crate::look::styled(s, super::active(s)?);
        let raw = super::place(&body, s.screen_size(), s.screen_rotation())?;
        let detail = super::detail(s, &body);
        let mesh = sim_body::body::cached_mesh_at(&body, detail);
        let quality = super::quality(s, &body, detail);
        let back = facing_back(&body, &raw);
        let view = &s.scene.view3d.view;
        let hinge = super::hinge_angle(s).unwrap_or(raw.hinge);
        let placement = Placement { hinge: HingeAxis::FLAT, ..raw };
        let device = s.selected.clone().unwrap_or_default();
        Some(Job {
            body,
            mesh,
            placement,
            hinge,
            rest: raw.hinge,
            device,
            camera: view.camera_now(),
            turn: view.turn_now(),
            studio: view.studio_now(),
            back,
            mate: super::mate(s),
            hold: s.scene.hinge.hold.clone(),
            quality,
        })
    }

    /// A split view's 3D pane (#1457): its device's body under its own camera, or the window's
    /// own job while it is the focused pane mid-gesture.
    fn for_pane(s: &State, p: &crate::split_view::PaneScene) -> Option<Job> {
        if p.focused {
            return Job::from_state(s);
        }
        // Its own device's case color, not the focused device's.
        let body = crate::look::styled_for(s, &p.device, p.body.clone());
        let detail = super::detail(s, &p.body);
        let job = Job::for_scene(p, detail, super::quality(s, &p.body, detail), body)?;
        // The device's pair stands beside it here as in the window's scene (#1460).
        Some(Job { mate: super::mate_for(s, &p.device), ..job })
    }

    /// A 3D pane's own job: its device's body under its own camera, meshed at `detail` (a
    /// pop-out's panes all draw this way, #1459).
    fn for_scene(
        p: &crate::split_view::PaneScene,
        detail: sim_body::body::Detail,
        quality: Option<Quality>,
        body: std::sync::Arc<sim_body::body::Body>,
    ) -> Option<Job> {
        let raw = super::place(&p.body, p.size, p.turn)?;
        let mesh = sim_body::body::cached_mesh_at(&p.body, detail);
        let back = facing_back(&p.body, &raw);
        Some(Job {
            body,
            mesh,
            placement: Placement { hinge: HingeAxis::FLAT, ..raw },
            hinge: raw.hinge,
            rest: raw.hinge,
            device: p.device.clone(),
            camera: p.view.camera_now(),
            turn: p.view.turn_now(),
            studio: p.view.studio_now(),
            back,
            mate: None,
            hold: Hold::default(),
            quality,
        })
    }

    fn item(&self) -> Item<'_> {
        Item { body: &self.body, mesh: &self.mesh, placement: self.placement, back: self.back }
    }

    fn mate_item(&self) -> Option<Item<'_>> {
        self.mate.as_ref().map(|m| Item { body: &m.body, mesh: &m.mesh, placement: m.placement, back: m.back })
    }

    fn root(&self) -> Mat4 {
        self.item().root()
    }

    /// Each panel's transform as drawn this frame: panel 1 turned to the drawn hinge angle.
    fn drawn_panel(&self, root: &Mat4, panel: usize) -> Mat4 {
        Item { placement: Placement { hinge: self.hinge, ..self.placement }, ..self.item() }.panel(root, panel)
    }

    fn bounds(&self, root: &Mat4) -> Bounds {
        self.item().bounds(root)
    }

    /// The live screen's box where it lies at rest (a cover screen over the closed body).
    fn screen_box(&self, root: &Mat4) -> Bounds {
        Item { placement: Placement { hinge: self.rest, ..self.placement }, ..self.item() }.screen_box(root)
    }

    /// Where the second body's center moves to stand beside the first, placed and not turned.
    fn shift(&self) -> [f32; 3] {
        let Some(mate) = self.mate_item() else { return [0.0; 3] };
        let first = self.bounds(&self.root());
        let (center, half) = mate.bounds(&mate.root());
        let at = body::beside(first, half);
        std::array::from_fn(|k| at[k] - center[k])
    }

    /// The box the whole scene fills under `turn`: the first body's, and with a pair the union
    /// with the second's, each as it is placed.
    fn scene_box(&self, turn: &Mat4, shift: [f32; 3]) -> Bounds {
        let first = self.bounds(&camera::mul(turn, &self.root()));
        let Some(mate) = self.mate_item() else { return first };
        let root = camera::mul(turn, &camera::mul(&camera::translate(shift), &mate.root()));
        body::union(first, mate.bounds(&root))
    }

    /// The camera and turn for a slot of `size` device pixels whose flat screen is `flat` (its
    /// center off the slot's center and its height, device pixels).
    fn solve(&self, size: (u32, u32), flat: [f32; 3]) -> Solved {
        self.solve_in((size.0 as f32, size.1 as f32), flat)
    }

    /// [`Job::solve`] for a slot of `size` in any unit, `flat` in the same one.
    fn solve_in(&self, size: (f32, f32), flat: [f32; 3]) -> Solved {
        let root = self.root();
        let shift = self.shift();
        let (center, placed) = self.scene_box(&camera::IDENTITY, shift);
        let (screen, screen_half) = self.screen_box(&root);
        let turn = self.turn.matrix(center);
        // The fit is the turned scene's box: a spun phone lies across the slot and fits that way.
        let half = if self.turn == Turn::default() { placed } else { self.scene_box(&turn, shift).1 };
        let framing = Framing { center, half, screen: camera::apply(&turn, screen), screen_h: 2.0 * screen_half[1], flat };
        let (view_proj, eye) = self.camera.solve_in(&framing, size, self.back);
        #[cfg(test)]
        let screen = {
            // The screen's corners on its face's plane, and whether that face looks at the eye.
            let normal = camera::turn(&turn, [0.0, 0.0, if self.back { -1.0 } else { 1.0 }]);
            let to_eye: [f32; 3] = std::array::from_fn(|k| eye[k] - framing.screen[k]);
            let facing = (0..3).map(|k| normal[k] * to_eye[k]).sum::<f32>() > 0.0;
            let (w, h) = size;
            let corners = [[-1.0, 1.0], [1.0, 1.0], [1.0, -1.0], [-1.0, -1.0]].map(|[sx, sy]: [f32; 2]| {
                let p = camera::apply(&turn, [screen[0] + sx * screen_half[0], screen[1] + sy * screen_half[1], screen[2]]);
                camera::apply(&view_proj, p)
            });
            let in_front = corners.iter().all(|c| (0.0..=1.0).contains(&c[2]));
            (facing && in_front).then(|| corners.map(|[x, y, _]| [(x + 1.0) / 2.0 * w, (1.0 - y) / 2.0 * h]))
        };
        Solved {
            view_proj,
            eye,
            turn,
            shift,
            #[cfg(test)]
            screen,
            body: (center, half),
        }
    }

    /// [`Job::solve_in`] for a slot of `size` points whose payload is `data` (what [`super::slot`]
    /// carries): the flat screen lies where the stage lays it out, and at 1:1 the camera frames
    /// that.
    fn solve_slot(&self, size: (f32, f32), data: [f32; 4]) -> Solved {
        let right = if self.mate.is_some() { self.bleed()[1] } else { data[2] };
        let [x, y, w, h] = super::screen_rect_sides([0.0, 0.0, size.0, size.1], 1.0, data, right);
        self.solve_in(size, [x + w / 2.0 - size.0 / 2.0, y + h / 2.0 - size.1 / 2.0, h])
    }

    /// Each panel's model, local to world, as drawn this frame: the first body's, or with
    /// `mate` the companion's.
    fn models(&self, solved: &Solved, mate: bool) -> Option<[Mat4; 2]> {
        if !mate {
            let root = self.root();
            return Some([0, 1].map(|panel| camera::mul(&solved.turn, &self.drawn_panel(&root, panel))));
        }
        let item = self.mate_item()?;
        let root = camera::mul(&solved.turn, &camera::mul(&camera::translate(solved.shift), &item.root()));
        Some([0, 1].map(|panel| item.panel(&root, panel)))
    }

    /// The scene as drawn this frame, to cast the pointer's rays into: for a slot of `size`
    /// points whose payload is `data`.
    pub fn pick(&self, size: (f32, f32), data: [f32; 4]) -> Option<Pick> {
        let solved = self.solve_slot(size, data);
        let screen = self.body.screen(self.placement.display)?;
        let mut solids = vec![Solid::new(
            Target::Device,
            self.mesh.clone(),
            self.models(&solved, false)?,
            screen.display,
            screen.rect(),
            screen.face,
            self.placement.quarters,
        )];
        if let Some(mate) = &self.mate {
            let screen = mate.body.screen(mate.placement.display)?;
            solids.push(Solid::new(
                Target::Companion,
                mate.mesh.clone(),
                self.models(&solved, true)?,
                screen.display,
                screen.rect(),
                screen.face,
                mate.placement.quarters,
            ));
        }
        Pick::new(&solved.view_proj, size, solids)
    }

    /// Where the point `uv` of the upright frame of `target`'s screen is drawn in the slot, slot
    /// points: the forward path the pointer's ray is the inverse of (for tests).
    #[cfg(test)]
    pub fn project(&self, size: (f32, f32), data: [f32; 4], target: Target, uv: [f32; 2]) -> [f32; 2] {
        let solved = self.solve_slot(size, data);
        let (body, placement) = match (&self.mate, target) {
            (Some(m), Target::Companion) => (&m.body, m.placement),
            _ => (&self.body, self.placement),
        };
        let models = self.models(&solved, target == Target::Companion).expect("a body to draw");
        let screen = body.screen(placement.display).expect("its screen");
        let [l, r, bottom, top] = screen.rect();
        // The frame's point on the face: undo the roll, then the mirror of a back face.
        let [u, v] = super::frame_uv(uv, (4 - placement.quarters % 4) % 4);
        let u = if screen.face == Face::Front { u } else { 1.0 - u };
        let (x, y) = (l + u * (r - l), top - v * (top - bottom));
        let z = if screen.face == Face::Front { body.size[2] / 2.0 } else { -body.size[2] / 2.0 };
        let [cx, cy, _] = camera::apply(&solved.view_proj, camera::apply(&models[body.panel_at([x, y])], [x, y, z]));
        [(cx + 1.0) / 2.0 * size.0, (1.0 - cy) / 2.0 * size.1]
    }
}

/// The scene as `s` draws it now, for a slot of `size` points (`None` with the 3D view off).
pub fn pick(s: &State, size: [f32; 2]) -> Option<Pick> {
    Job::from_state(s)?.pick((size[0], size[1]), crate::view::slot_data(s))
}

/// Where the point `uv` of `target`'s upright frame is drawn in `s`'s 3D slot of `size` points
/// (for tests: the forward path [`pick`] inverts).
#[cfg(test)]
pub fn project(s: &State, size: [f32; 2], target: Target, uv: [f32; 2]) -> Option<[f32; 2]> {
    Some(Job::from_state(s)?.project((size[0], size[1]), crate::view::slot_data(s), target, uv))
}

/// What [`bleed`] adds to each side's reach, as a share of the screen: so float rounding between
/// the layout's margin and the camera's fit never backs face on off by a hair.
const BLEED_SLACK: f32 = 0.001;

/// How far `body`, placed by `placement` and not turned, reaches past its live screen, face on
/// at 1:1, as shares of the screen's width (left and right) and height (up): `[left, right, up]`
/// (`super::bleed`). A body alone reaches the same on both sides, the widest (a margin of one
/// size each side, as it always has); with a `mate` standing beside it, each side reaches as far
/// as the box both fill does there, so the pair's margins fit it. The box's face nearest the eye
/// can stand in front of the screen's plane, and perspective draws it larger: by as much as it
/// can at 1:1, where the eye is nearest (the screen filling the slot's height), so the margin
/// made from this always holds the body. `body` is measured meshed at `detail`, the level it is
/// drawn at: on a CPU adapter a head unit is drawn Low, and measuring its High mesh would build
/// and keep 100k to 600k indices nothing draws (#1441).
pub fn bleed(body: Arc<Body>, placement: Placement, detail: Detail, mate: Option<Mate>) -> [f32; 3] {
    bleed_job(body, placement, detail, mate).bleed()
}

/// The job [`bleed`] measures: `body` alone at rest, face on, meshed at `detail`.
fn bleed_job(body: Arc<Body>, placement: Placement, detail: Detail, mate: Option<Mate>) -> Job {
    let mesh = sim_body::body::cached_mesh_at(&body, detail);
    let (back, rest) = (facing_back(&body, &placement), placement.hinge);
    let placement = Placement { hinge: HingeAxis::FLAT, ..placement };
    let device = String::new();
    Job {
        back,
        body,
        mesh,
        placement,
        hinge: rest,
        rest,
        device,
        camera: Camera::default(),
        turn: Turn::default(),
        studio: Studio::default(),
        mate,
        hold: Hold::default(),
        quality: None,
    }
}

impl Job {
    /// [`bleed`] of this job's bodies.
    pub fn bleed(&self) -> [f32; 3] {
        let root = self.root();
        let (center, half) = self.scene_box(&camera::IDENTITY, self.shift());
        let (screen, face) = self.screen_box(&root);
        let toward = if self.back { -1.0 } else { 1.0 };
        let ahead = (toward * (center[2] - screen[2]) + half[2]).max(0.0);
        let nearest = face[1] / (camera::FOVY / 2.0).tan();
        let grow = nearest / (nearest - ahead).max(1e-3);
        // How far past the screen's edge the box reaches, as a share of the screen's size.
        let past = |k: usize, reach: f32| ((reach * grow - face[k]) / (2.0 * face[k].max(1e-3))).max(0.0) + BLEED_SLACK;
        let (left, right) = (screen[0] - (center[0] - half[0]), center[0] + half[0] - screen[0]);
        let up = past(1, (screen[1] - (center[1] - half[1])).max(center[1] + half[1] - screen[1]));
        match self.mate {
            Some(_) => [past(0, left), past(0, right), up],
            None => {
                let across = past(0, left.max(right));
                [across, across, up]
            }
        }
    }
}

/// What the scene draws for the state, for tests: the body and mesh (by address), the framing
/// placement, the drawn hinge and whether the camera looks from behind.
#[cfg(test)]
pub fn drawn(s: &State) -> Option<(*const Body, *const Mesh, Placement, f32, bool)> {
    let j = Job::from_state(s)?;
    Some((Arc::as_ptr(&j.body), Arc::as_ptr(&j.mesh), j.placement, j.hinge, j.back))
}

pub use sim_body::scene::frame::facing_back;

/// The floor under a body and the footprint it casts there.
struct Floor {
    /// The unit quad (`layout::floor_quad`) scaled over the shadow and set at the floor's height.
    model: Mat4,
    /// Center x and z, half width and half depth of the body's box on the floor, mm.
    foot: [f32; 4],
    /// How far the shadow fades beyond the footprint, mm.
    blur: f32,
}

impl Floor {
    /// The floor for a body whose box is `half` about `center` (world, mm): just under it, with
    /// a quad that reaches as far as the shadow does.
    fn under(center: [f32; 3], half: [f32; 3]) -> Floor {
        let height = 2.0 * half[1];
        let blur = (SHADOW_BLUR * height).max(1.0);
        let y = center[1] - half[1] - FLOOR_GAP * height;
        let (sx, sz) = (half[0] + blur, half[2] + blur);
        let model = [[sx, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, sz, 0.0], [center[0], y, center[2], 1.0]];
        // The footprint is drawn in a little from the box: a body's corners are rounded.
        Floor { model, foot: [center[0], center[2], 0.94 * half[0], 0.94 * half[2]], blur }
    }
}

/// The 3D view's compositor (see the module docs).
#[derive(Default)]
pub struct Scene {
    gpu: Option<Gpu>,
    /// A split view's other 3D panes (#1457), by their slot's mark: each its own targets, camera
    /// and draw, at the same time as the focused one's.
    panes: Vec<(u32, Gpu)>,
    drew: bool,
    /// The device whose adapter [`super::set_software`] last noted ([`Scene::note_adapter`]).
    adapter: Option<DeviceKey>,
}

/// The one compositor for every window the 3D view is drawn in (#1766): each window's own part,
/// what its frame's scenes are, is its [`target::Target`] impl; the loop is [`Scene::render_jobs`].
impl<S: target::Target> Compositor<S> for Scene {
    fn render(&mut self, f: &mut Frame<'_, S>) {
        self.note_adapter(f);
        let scenes = S::scenes(f);
        self.render_jobs(f, scenes);
    }

    fn draws_own(&self) -> bool {
        self.drew
    }

    fn release_gpu(&mut self) {
        self.gpu = None;
        self.panes.clear();
        self.drew = false;
        self.adapter = None;
    }
}

/// Whether an adapter draws in software: a CPU one (Mesa's lavapipe, WARP), whose frame rate the
/// scene's detail and quality are chosen for ([`super::set_software`]).
fn is_software(kind: wgpu::DeviceType) -> bool {
    kind == wgpu::DeviceType::Cpu
}

/// A pane's scene to draw: its slot's effect mark, its job and the environment lighting it.
type Lit = (u32, Job, Option<super::environment::Draw>);

/// Whether a frame's passes are timed for the governor: in the main window, while any scene on it
/// is lit (`stage_lit`, the window's own 3D view; `panes_lit`, each split pane's), every scene's
/// pass with it. Each lit scene draws at the governor's one quality, so the governor is fed what
/// the whole frame cost (#1493: the panes' GPU times are summed). A pop-out's frames never are:
/// the governor's meter times the main window's frames, and a second window's between them would
/// read as its own.
fn metered(main_window: bool, stage_lit: bool, mut panes_lit: impl Iterator<Item = bool>) -> bool {
    main_window && (stage_lit || panes_lit.any(|lit| lit))
}

/// Whether a metered frame's lit scenes (`lit`) all pin their quality: then none draws the
/// governor's choice, and it isn't fed (#1520). One scene at `auto` draws it, so the frame counts.
/// Whether this frame is metered: an environment lit it, or the frame log is on and there is a 3D
/// view. `logging` always runs, first: it opens `SIMEE_FRAME_LOG`, which an environment being on
/// must not skip (#1384).
fn frame_metered(lit: bool, has_job: bool, logging: impl FnOnce() -> bool) -> bool {
    let logging = logging();
    lit || (logging && has_job)
}

fn pinned<'a>(mut lit: impl Iterator<Item = &'a super::environment::Draw>) -> bool {
    lit.all(|d| d.pinned)
}

impl Scene {
    /// Notes whether `f`'s device draws in software, once a device and before the frame builds
    /// its jobs: they mesh and shade by it, so a CPU adapter's first frame of a cabin is Low like
    /// its later ones, not the 140k-triangle High mesh at full quality (#1551).
    fn note_adapter<S>(&mut self, f: &Frame<'_, S>) {
        let key = f.device_key();
        if self.adapter != Some(key) {
            self.adapter = Some(key);
            super::set_software(is_software(f.device.adapter_info().device_type));
        }
    }

    /// Draws the window's scene (`job`, the stage's own 3D view, lit by `env`) and each pane's
    /// (`panes`, by effect mark, each lit by its own) behind the UI, every scene's pass timed for
    /// the governor when the frame is `metered`.
    fn render_jobs<S: 'static>(&mut self, f: &mut Frame<'_, S>, scenes: target::Scenes) {
        let target::Scenes { job, env, panes, metered, metering } = scenes;
        // A pane that left 3D lets go of its targets.
        self.panes.retain(|(mark, _)| panes.iter().any(|(m, ..)| m == mark));
        if job.is_none() {
            // 3D is off (or nothing is selected): the MSAA, depth and resolve targets (~107 MB at
            // 2x) and the displays' last frames go until it is on again.
            if let Some(gpu) = self.gpu.as_mut() {
                gpu.targets = None;
                gpu.cache.clear();
            }
        }
        if job.is_none() && panes.is_empty() {
            self.drew = false;
            f.draw_ui();
            return;
        }
        let key = f.device_key();
        if self.gpu.as_ref().is_none_or(|g| g.key != Some(key)) {
            self.gpu = Some(Gpu::new(f.device, Some(key), COLOR, false));
        }
        self.panes.retain(|(_, g)| g.key == Some(key));
        for (mark, ..) in &panes {
            if !self.panes.iter().any(|(m, _)| m == mark) {
                self.panes.push((*mark, Gpu::new(f.device, Some(key), COLOR, false)));
            }
        }
        let (device, queue) = (f.device, f.queue);
        let clear = f.rt.clear_color();
        f.prepare_ui();
        let Some(gpu) = self.gpu.as_mut() else { return };
        gpu.ready = false;
        let side = &mut self.panes;
        side.iter_mut().for_each(|(_, g)| g.ready = false);
        let began = metered.then(super::environment::frame_begin);
        f.ui.draw_with_backdrop(f.encoder, f.target, clear, &mut |phase, site| {
            let (gpu, job, lit) = match (site.mark == MARK, &job) {
                (true, Some(job)) => (&mut *gpu, job, env.as_ref()),
                (true, None) => return,
                (false, _) => {
                    let Some((_, job, lit)) = panes.iter().find(|(m, ..)| *m == site.mark) else { return };
                    let Some((_, gpu)) = side.iter_mut().find(|(m, _)| *m == site.mark) else { return };
                    (gpu, job, lit.as_ref())
                }
            };
            match phase {
                EffectPhase::Backdrop(encoder) => gpu.draw_scene(device, queue, encoder, site, job, (lit, metered)),
                EffectPhase::Draw(pass) => gpu.blit(device, queue, pass, site),
            }
        });
        self.drew = gpu.ready || side.iter().any(|(_, g)| g.ready);
        if let Some(began) = began {
            super::environment::frame_end(began, metering);
        }
    }
}

struct Targets {
    size: (u32, u32),
    msaa: wgpu::TextureView,
    depth: wgpu::TextureView,
    resolve: wgpu::TextureView,
    blit: wgpu::BindGroup,
}

struct MeshBuffers {
    key: MeshKey,
    vertices: wgpu::Buffer,
    indices: wgpu::Buffer,
    /// Where the floor's quad starts in the index buffer, after the body's own indices.
    floor: u32,
}

/// Which mesh a body's buffers hold: its body and that mesh's size. A body's High and Low meshes
/// differ in size, so a change of detail remakes the buffers rather than drawing the new mesh's
/// parts out of the old one's (#1551).
#[derive(Debug, PartialEq)]
struct MeshKey {
    body: String,
    vertices: usize,
    indices: usize,
}

impl MeshKey {
    fn of(body: &Body, mesh: &Mesh) -> MeshKey {
        MeshKey { body: body.id.clone(), vertices: mesh.positions.len(), indices: mesh.indices.len() }
    }
}

struct Gpu {
    /// The Rune device it was made for: none for an offscreen take's own device.
    key: Option<DeviceKey>,
    /// The format its pipelines and targets draw in.
    color: wgpu::TextureFormat,
    /// Whether its resolved picture can be copied out ([`offscreen`]); the window's can't.
    readable: bool,
    pipeline: wgpu::RenderPipeline,
    /// An environment's surroundings behind the body (#1530; a runner's trail, #1383): one triangle
    /// over the target, drawn first, testing and writing no depth.
    backdrop: wgpu::RenderPipeline,
    frame_layout: wgpu::BindGroupLayout,
    frame_u: wgpu::Buffer,
    /// The second body's frame uniform: the same, with its own screen's rect.
    mate_frame_u: wgpu::Buffer,
    /// The frame uniform for a foldable's other screen ([`Stage::other`]).
    other_frame_u: wgpu::Buffer,
    draw_layout: wgpu::BindGroupLayout,
    draws: Option<(usize, wgpu::Buffer, wgpu::BindGroup)>,
    draw_stride: u64,
    sampler: wgpu::Sampler,
    mesh: Option<MeshBuffers>,
    mate_mesh: Option<MeshBuffers>,
    targets: Option<Targets>,
    blit_layout: wgpu::BindGroupLayout,
    blit_pipeline_layout: wgpu::PipelineLayout,
    blit_module: wgpu::ShaderModule,
    blits: Vec<(wgpu::TextureFormat, wgpu::RenderPipeline)>,
    blit_u: wgpu::Buffer,
    /// Each display's kept frame of the device on show, so a foldable's face whose display is
    /// off keeps its picture while the other display is live, and the live face keeps its
    /// picture through a posture change's blank frames (`Cached`).
    cache: Vec<Cached>,
    /// The scene was drawn this frame, so the slot shows it.
    ready: bool,
    /// The scene pass's GPU time, where the adapter has timestamp queries (#1479).
    timer: Option<super::gputime::GpuTimer>,
    /// Whether the timer was tried (an adapter without timestamp queries tries once).
    timer_tried: bool,
}

/// One display's copies of its live frame, made as the job's [`Hold`] asks: a staged copy of the
/// live screen's rect of the backdrop, kept once its verdict holds (`sim_body::screen_hold`), and
/// the kept one drawn on its face while another display is live, or on the live face while that
/// one's frame is blank mid-posture-change.
struct Cached {
    device: String,
    display: Display,
    format: wgpu::TextureFormat,
    /// The kept copy's own frame uniform: the scene's, sampling the whole texture.
    frame_u: wgpu::Buffer,
    copies: Copies<FrameCopy>,
}

/// What a copy knows of the [`Hold`] generation it holds.
trait Generation {
    fn generation(&self) -> u64;
}

impl Generation for FrameCopy {
    fn generation(&self) -> u64 {
        self.generation
    }
}

/// One display's staged, kept and spare copies, and how a [`Hold`]'s generations move them (#907:
/// apart from the textures, so a test can walk the bookkeeping).
struct Copies<T> {
    staged: Option<T>,
    kept: Option<T>,
    /// The copy the last keep replaced, reused by the next stage of the same size.
    spare: Option<T>,
}

impl<T> Default for Copies<T> {
    fn default() -> Self {
        Copies { staged: None, kept: None, spare: None }
    }
}

impl<T: Generation> Copies<T> {
    /// Keeps the staged copy when the hold says its generation (`keep`) is kept and it isn't yet:
    /// it becomes the kept copy and the one it replaces the spare. A copy the hold asks to keep
    /// that was never made keeps nothing.
    fn keep(&mut self, keep: Option<u64>) {
        let generation = |c: &Option<T>| c.as_ref().map(Generation::generation);
        if let Some(keep) = keep
            && generation(&self.kept) != Some(keep)
            && generation(&self.staged) == Some(keep)
        {
            self.spare = std::mem::replace(&mut self.kept, self.staged.take());
        }
    }

    /// Makes room for a new staged copy when the hold names a generation (`stage`) that isn't
    /// staged: `None` when it is (nothing to copy), else `Some` of a texture to copy into again
    /// (the staged copy, or the spare, whichever `fits`), if one does. The staged copy is gone
    /// either way; the caller stores the new one.
    fn restage(&mut self, stage: u64, fits: impl Fn(&T) -> bool) -> Option<Option<T>> {
        if self.staged.as_ref().map(Generation::generation) == Some(stage) {
            return None;
        }
        Some(self.staged.take().filter(&fits).or_else(|| self.spare.take().filter(&fits)))
    }
}

/// One copy of a display's frame and the [`Hold`] generation it holds.
struct FrameCopy {
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    /// The body's roll when it was copied (its frame lies on the face so).
    quarters: u32,
    generation: u64,
}

fn uniform_entry(binding: u32, dynamic: bool, size: u64) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: dynamic,
            min_binding_size: NonZeroU64::new(size),
        },
        count: None,
    }
}

/// A uniform, a filterable 2D texture and a sampler: the scene's frame group and the blit's.
fn textured_layout(device: &wgpu::Device, uniform: u64) -> wgpu::BindGroupLayout {
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("simee scene textured"),
        entries: &[
            uniform_entry(0, false, uniform),
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 2,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            },
        ],
    })
}

fn uniform_buffer(device: &wgpu::Device, label: &str, size: u64) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

/// How much of the cover glass's reflection the live screen shows: none face on (1:1), where the
/// screen's pixels are the flat view's untouched.
fn screen_sheen(camera: &Camera) -> f32 {
    (1.0 - camera.one_to_one).clamp(0.0, 1.0)
}

fn bytes(values: &[f32]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_le_bytes()).collect()
}

fn flat(m: &Mat4) -> impl Iterator<Item = f32> + '_ {
    m.iter().flatten().copied()
}

/// What one draw of the scene is given besides the job: the size of its target and the picture its
/// screens show. The window builds it from Rune's effect slot and backdrop ([`Stage::of_site`]); an
/// offscreen take builds it from a frame ([`offscreen`]). One pass and one shader serve both.
struct Stage<'a> {
    /// The target's size, pixels.
    size: (u32, u32),
    /// The texture the screens sample.
    screen: &'a wgpu::TextureView,
    /// The first body's screen picture on `screen`: x, y, width and height in texels.
    rect: [f32; 4],
    /// The second body's, for a pair.
    mate_rect: Option<[f32; 4]>,
    /// Where the flat screen lies in the target: its center off the target's center and its
    /// height, pixels. The camera frames it ([`Job::solve`]).
    flat: [f32; 3],
    /// Whether `screen` holds sRGB-encoded values the shader must decode: Rune's backdrop does when
    /// the surface blends in sRGB space; a texture of an sRGB format is decoded by the sampler.
    srgb: bool,
    /// The stage's color, linear, where no environment tints it.
    bg: [f32; 3],
    /// The other screen of a foldable, when its picture is at hand too (#6295). With it no frames are
    /// kept; the window has none, and shows the copies it kept.
    other: Option<Other<'a>>,
}

/// The picture of the display that isn't live: the whole of `screen`, encoded as [`Stage::screen`] is.
struct Other<'a> {
    screen: &'a wgpu::TextureView,
    /// Which display it is, how its picture lies and how lit it is.
    glass: glasses::Other,
}

/// The stage's color, linear: the window's theme's.
fn stage_color() -> [f32; 3] {
    let bg = super::background();
    [bg.r, bg.g, bg.b]
}

impl<'a> Stage<'a> {
    /// The window's: the slot's size, the flat screen as the stage lays it out (its margins, and
    /// a pair's second screen beside it) on Rune's backdrop copy.
    fn of_site(site: &EffectSite<'_>, backdrop: &'a wgpu::TextureView, job: &Job) -> Stage<'a> {
        Stage::slot(site.instance.rect, site.scale, site.data, site.origin, site.srgb_blend, backdrop, job)
    }

    /// The window's stage for a slot `r` (x, y, width, height, window pixels) at `scale`, carrying
    /// `data` ([`super::slot`]'s payload), on a backdrop whose pixel (0, 0) is at `origin` in the
    /// window; `srgb` when the backdrop holds sRGB-encoded values.
    fn slot(
        r: [f32; 4],
        scale: f32,
        data: [f32; 4],
        origin: [f32; 2],
        srgb: bool,
        backdrop: &'a wgpu::TextureView,
        job: &Job,
    ) -> Stage<'a> {
        let size = ((r[2].round() as u32).max(1), (r[3].round() as u32).max(1));
        // The stage's right margin: the one `data` carries for a body alone, a pair's own.
        let right = if job.mate.is_some() { job.bleed()[1] } else { data[2] };
        let [x, y, w, h] = super::screen_rect_sides(r, scale, data, right);
        let on_backdrop = |[x, y, w, h]: [f32; 4]| [x - origin[0], y - origin[1], w, h];
        Stage {
            size,
            screen: backdrop,
            rect: on_backdrop([x, y, w, h]),
            mate_rect: job.mate.as_ref().map(|m| on_backdrop(super::companion_rect(r, scale, data, right, m.aspect))),
            flat: [x + w / 2.0 - (r[0] + r[2] / 2.0), y + h / 2.0 - (r[1] + r[3] / 2.0), h],
            srgb,
            bg: stage_color(),
            other: None,
        }
    }
}

impl Gpu {
    fn new(device: &wgpu::Device, key: Option<DeviceKey>, color: wgpu::TextureFormat, readable: bool) -> Gpu {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("simee scene"),
            source: wgpu::ShaderSource::Wgsl(SCENE_WGSL.into()),
        });
        let frame_layout = textured_layout(device, FRAME_BYTES);
        let draw_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("simee scene draw"),
            entries: &[uniform_entry(0, true, DRAW_BYTES)],
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("simee scene"),
            bind_group_layouts: &[Some(&frame_layout), Some(&draw_layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("simee scene"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: STRIDE as u64,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x3, 2 => Float32x2, 3 => Float32],
                })],
            },
            // Lit from both sides, so no face can vanish to a winding slip.
            primitive: wgpu::PrimitiveState { cull_mode: None, ..Default::default() },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: DEPTH,
                depth_write_enabled: Some(true),
                depth_compare: Some(wgpu::CompareFunction::Less),
                stencil: Default::default(),
                bias: Default::default(),
            }),
            multisample: wgpu::MultisampleState { count: SAMPLES, ..Default::default() },
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                // Every surface is opaque (alpha 1); the floor's shadow is black at its own alpha,
                // so it darkens whatever is behind it: the stage's color or the backdrop (#1530).
                targets: &[Some(wgpu::ColorTargetState {
                    format: color,
                    blend: Some(FLOOR_SHADOW_BLEND),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });
        let backdrop_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("simee scene backdrop"),
            bind_group_layouts: &[Some(&frame_layout)],
            immediate_size: 0,
        });
        let backdrop = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("simee scene backdrop"),
            layout: Some(&backdrop_layout),
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("vs_backdrop"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: Some(wgpu::DepthStencilState {
                format: DEPTH,
                depth_write_enabled: Some(false),
                depth_compare: Some(wgpu::CompareFunction::Always),
                stencil: Default::default(),
                bias: Default::default(),
            }),
            multisample: wgpu::MultisampleState { count: SAMPLES, ..Default::default() },
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs_backdrop"),
                compilation_options: Default::default(),
                targets: &[Some(color.into())],
            }),
            multiview_mask: None,
            cache: None,
        });
        let align = u64::from(device.limits().min_uniform_buffer_offset_alignment).max(1);
        let blit_layout = textured_layout(device, 48);
        let blit_pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("simee scene blit"),
            bind_group_layouts: &[Some(&blit_layout)],
            immediate_size: 0,
        });
        let blit_module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("simee scene blit"),
            source: wgpu::ShaderSource::Wgsl(include_str!("blit.wgsl").into()),
        });
        Gpu {
            key,
            color,
            readable,
            pipeline,
            backdrop,
            frame_u: uniform_buffer(device, "simee scene frame", FRAME_BYTES),
            mate_frame_u: uniform_buffer(device, "simee scene mate frame", FRAME_BYTES),
            other_frame_u: uniform_buffer(device, "simee scene other screen frame", FRAME_BYTES),
            frame_layout,
            draw_layout,
            draws: None,
            draw_stride: DRAW_BYTES.div_ceil(align) * align,
            sampler: device.create_sampler(&wgpu::SamplerDescriptor {
                label: Some("simee scene"),
                mag_filter: wgpu::FilterMode::Linear,
                min_filter: wgpu::FilterMode::Linear,
                // A picture with mips (an offscreen take's) is read from the level near its drawn size.
                mipmap_filter: wgpu::MipmapFilterMode::Linear,
                ..Default::default()
            }),
            mesh: None,
            mate_mesh: None,
            targets: None,
            blit_layout,
            blit_pipeline_layout,
            blit_module,
            blits: Vec::new(),
            blit_u: uniform_buffer(device, "simee scene blit", 48),
            cache: Vec::new(),
            ready: false,
            timer: None,
            timer_tried: false,
        }
    }

    /// The MSAA color and depth targets and the resolve texture, at the slot's size.
    fn targets(&mut self, device: &wgpu::Device, size: (u32, u32)) {
        if self.targets.as_ref().is_some_and(|t| t.size == size) {
            return;
        }
        let texture = |samples, format, usage| {
            device
                .create_texture(&wgpu::TextureDescriptor {
                    label: Some("simee scene"),
                    size: wgpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
                    mip_level_count: 1,
                    sample_count: samples,
                    dimension: wgpu::TextureDimension::D2,
                    format,
                    usage,
                    view_formats: &[],
                })
                .create_view(&Default::default())
        };
        let msaa = texture(SAMPLES, self.color, wgpu::TextureUsages::RENDER_ATTACHMENT);
        let depth = texture(SAMPLES, DEPTH, wgpu::TextureUsages::RENDER_ATTACHMENT);
        let copy = if self.readable { wgpu::TextureUsages::COPY_SRC } else { wgpu::TextureUsages::empty() };
        let resolve = texture(1, self.color, wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING | copy);
        let blit = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("simee scene blit"),
            layout: &self.blit_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: self.blit_u.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&resolve) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(&self.sampler) },
            ],
        });
        self.targets = Some(Targets { size, msaa, depth, resolve, blit });
    }

    /// The body's vertex and index buffers, made once per body and mesh ([`MeshKey`]).
    fn buffers(device: &wgpu::Device, slot: &mut Option<MeshBuffers>, body: &Body, mesh: &Mesh) {
        let key = MeshKey::of(body, mesh);
        if slot.as_ref().is_some_and(|m| m.key == key) {
            return;
        }
        let buffer = |label, data: Vec<u8>, usage| {
            use wgpu::util::DeviceExt;
            device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some(label), contents: &data, usage })
        };
        // The floor's quad rides at the end of the body's buffers.
        let (mut vertices, mut indices) = (layout::vertices(mesh), layout::indices(mesh));
        let (quad_v, quad_i) = layout::floor_quad(mesh.positions.len() as u32);
        vertices.extend(quad_v);
        indices.extend(quad_i);
        *slot = Some(MeshBuffers {
            key,
            vertices: buffer("simee body vertices", vertices, wgpu::BufferUsages::VERTEX),
            indices: buffer("simee body indices", indices, wgpu::BufferUsages::INDEX),
            floor: mesh.indices.len() as u32,
        });
    }

    /// Room for `n` draws' uniforms.
    fn draws(&mut self, device: &wgpu::Device, n: usize) {
        if self.draws.as_ref().is_some_and(|(cap, ..)| *cap >= n) {
            return;
        }
        let cap = n.max(32).next_power_of_two();
        let buffer = uniform_buffer(device, "simee scene draws", cap as u64 * self.draw_stride);
        let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("simee scene draws"),
            layout: &self.draw_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: &buffer,
                    offset: 0,
                    size: NonZeroU64::new(DRAW_BYTES),
                }),
            }],
        });
        self.draws = Some((cap, buffer, group));
    }

    /// Renders the body into the MSAA targets and resolves it, with the screen sampled from
    /// `site.backdrop` (the frame up to the slot, the flat screen included), lit by `env` when it
    /// has one, and its pass timed for the governor when the frame is `metered`.
    fn draw_scene(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        site: &EffectSite<'_>,
        job: &Job,
        (env, metered): (Option<&super::environment::Draw>, bool),
    ) {
        let Some(backdrop) = site.backdrop else { return };
        let stage = Stage::of_site(site, backdrop, job);
        self.draw(device, queue, encoder, &stage, job, (env, metered));
    }

    /// Renders the body into the MSAA targets and resolves it: `stage` says how big the target is
    /// and where the picture the screens show is, `env` lights it when it has one, and the pass is
    /// timed for the governor when the frame is `metered` (an offscreen take never is).
    fn draw(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        stage: &Stage<'_>,
        job: &Job,
        (env, metered): (Option<&super::environment::Draw>, bool),
    ) {
        let backdrop = stage.screen;
        let size = stage.size;
        self.targets(device, size);
        Gpu::buffers(device, &mut self.mesh, &job.body, &job.mesh);
        match &job.mate {
            Some(m) => Gpu::buffers(device, &mut self.mate_mesh, &m.body, &m.mesh),
            None => self.mate_mesh = None,
        }
        // One draw per part of each body, and the floor.
        let parts = job.mesh.parts.len();
        let mate_parts = job.mate.as_ref().map_or(0, |m| m.mesh.parts.len());
        self.draws(device, parts + mate_parts + 1);
        let [x, y, w, h] = stage.rect;
        // A foldable keeps each display's last lit frame for its face while the other is live, and
        // for the live face through a posture change's blank frames.
        if job.body.fold.is_some() && stage.other.is_none() {
            self.cache_live(device, encoder, backdrop, job, stage.rect);
        } else {
            // A body that doesn't fold keeps no last frames (a foldable's go with it), nor does one
            // whose other screen's picture is given.
            self.cache.clear();
        }
        let (Some(t), Some(mesh), Some((_, draw_u, draw_group))) = (&self.targets, &self.mesh, &self.draws) else { return };

        let root = job.root();
        let Solved { view_proj, eye, turn, shift, body: (center, half), .. } = job.solve(size, stage.flat);
        // The studio is fixed to the camera: its axes in the world.
        let axes = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]].map(|v| job.camera.world(v, job.back));
        // The floor lies just under the turned body, which casts its footprint on it.
        let floor = Floor::under(center, half);
        // The sky tints the stage the floor and the clear color share.
        let bg = env.map_or(stage.bg, |e| e.stage);
        // The glass's reflection leaves the live screen as the view comes face on (1:1).
        let sheen = screen_sheen(&job.camera);
        let bd = backdrop.texture();
        let (bw, bh) = (bd.width().max(1) as f32, bd.height().max(1) as f32);
        // A body's frame uniform: the scene's, and where its screen is in the backdrop.
        // A car cabin (#1450): where its pad overhangs the fascia (the shader's shadow under it),
        // and the quality its materials are drawn at (the job's, else the environment's, else high).
        let overhang = job.body.cabin_overhang();
        let quality = job.quality.map_or_else(|| env.map_or(2.0, |e| e.uniform[2]), Quality::code);
        let frame = |uv: [f32; 4], quarters: u32, cabin: Option<[f32; 3]>| {
            let mut frame: Vec<f32> = flat(&view_proj).collect();
            frame.extend([eye[0], eye[1], eye[2], sheen]);
            let [shade_y, shade_z, floor_y] = cabin.unwrap_or([0.0; 3]);
            for (a, w) in axes.iter().zip([shade_y, shade_z, floor_y]) {
                frame.extend([a[0], a[1], a[2], w]);
            }
            frame.extend([uv[0] / bw, uv[1] / bh, uv[2] / bw, uv[3] / bh]);
            frame.extend([if stage.srgb { 1.0 } else { 0.0 }, quarters as f32, if cabin.is_some() { 1.0 } else { 0.0 }, quality]);
            frame.extend([bg[0], bg[1], bg[2], SHADOW]);
            frame.extend(floor.foot);
            frame.extend(job.studio.uniform());
            frame.extend(env.map_or([0.0; super::environment::VEC4 * 4], |e| e.uniform));
            bytes(&frame)
        };
        queue.write_buffer(&self.frame_u, 0, &frame([x, y, w, h], job.placement.quarters, overhang));
        if let (Some(m), Some(rect)) = (&job.mate, stage.mate_rect) {
            queue.write_buffer(&self.mate_frame_u, 0, &frame(rect, m.placement.quarters, m.body.cabin_overhang()));
        }
        let mut draws = vec![0u8; (parts + mate_parts + 1) * self.draw_stride as usize];
        let mut put = |i: usize, model: &Mat4, m: &layout::Material, extra: f32| {
            let mut d: Vec<f32> = flat(model).collect();
            d.extend([m.base[0], m.base[1], m.base[2], m.kind.code(), m.metallic, m.roughness, m.reflectance, extra]);
            let at = i * self.draw_stride as usize;
            draws[at..at + DRAW_BYTES as usize].copy_from_slice(&bytes(&d));
        };
        // Each picture besides the live one (its display, frame uniform, view and roll): the other
        // screen's where the stage has it, else the kept frames. The faces of the displays not live
        // this frame show theirs, and so does the live one's while its frame is blank
        // mid-posture-change (#896).
        let live = job.placement.display;
        let held = job.hold.show() == Show::Kept;
        let cached: Vec<(Display, &wgpu::Buffer, &wgpu::TextureView, u32)> = match &stage.other {
            Some(o) => vec![(o.glass.display, &self.other_frame_u, o.screen, o.glass.quarters)],
            None => self
                .cache
                .iter()
                .filter(|c| c.device == job.device && (c.display != live || held))
                .filter_map(|c| c.copies.kept.as_ref().map(|k| (c.display, &c.frame_u, &k.view, k.quarters)))
                .collect(),
        };
        for (_, uniform, _, quarters) in &cached {
            queue.write_buffer(uniform, 0, &frame([0.0, 0.0, bw, bh], *quarters, overhang));
        }
        let kept: Vec<Display> = cached.iter().map(|c| c.0).collect();
        // The live picture: the live frame, or the live display's kept one while held. A face
        // whose display has nothing kept shows it too.
        let live_cached = kept.iter().position(|k| *k == live);
        let cached_face = |role: Role| match face_source(role, live, &kept).filter(|_| job.body.fold.is_some()) {
            Some(d) if d != live => kept.iter().position(|k| *k == d),
            Some(_) => live_cached,
            None => None,
        };
        // How lit each display is at the drawn angle: both between closed and open. A stage with
        // both pictures says it, and the live one is lit.
        let light = |d: Display| match (&stage.other, &job.body.fold) {
            (Some(o), _) => {
                if d == live {
                    1.0
                } else {
                    o.glass.light
                }
            }
            (None, Some(f)) => {
                let range = f.hinge.range;
                super::hinge::face_light(d, job.hinge, range, super::hinge::opened(super::hinge::profile(&job.body.id), range))
            }
            (None, None) => 1.0,
        };
        for (i, part) in job.mesh.parts.iter().enumerate() {
            // Every screen face shows a picture: its display live, its last frame, or the live one.
            let (m, dim) = match (part.role, face_source(part.role, job.placement.display, &kept)) {
                (Role::Screen(d), Some(_)) if job.body.fold.is_some() || d == job.placement.display => {
                    (layout::material(part.role, d, &job.body.finish), 1.0 - light(d))
                }
                _ => (layout::material(part.role, job.placement.display, &job.body.finish), 0.0),
            };
            put(i, &camera::mul(&turn, &job.drawn_panel(&root, part.panel)), &m, dim);
        }
        if let Some(m) = &job.mate {
            let item = job.mate_item().expect("a mate");
            let root = camera::mul(&turn, &camera::mul(&camera::translate(shift), &item.root()));
            for (i, part) in m.mesh.parts.iter().enumerate() {
                let material = layout::material(part.role, m.placement.display, &m.body.finish);
                put(parts + i, &item.panel(&root, part.panel), &material, 0.0);
            }
        }
        put(parts + mate_parts, &floor.model, &layout::FLOOR, floor.blur);
        queue.write_buffer(draw_u, 0, &draws);
        let frame_group = |buffer: &wgpu::Buffer| {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("simee scene frame"),
                layout: &self.frame_layout,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: buffer.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(backdrop) },
                    wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(&self.sampler) },
                ],
            })
        };
        let (frame_group, mate_group) = (frame_group(&self.frame_u), job.mate.as_ref().map(|_| frame_group(&self.mate_frame_u)));
        let cached_groups: Vec<wgpu::BindGroup> = cached
            .iter()
            .map(|(_, uniform, view, _)| {
                device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("simee scene display cache frame"),
                    layout: &self.frame_layout,
                    entries: &[
                        wgpu::BindGroupEntry { binding: 0, resource: uniform.as_entire_binding() },
                        wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(view) },
                        wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(&self.sampler) },
                    ],
                })
            })
            .collect();
        let [cr, cg, cb] = bg.map(f64::from);
        // Metered while an environment lights a scene on the frame: that is when the governor
        // runs. An unlit pane beside a lit one is metered too: the frame costs both. The frame
        // log (#1384) meters the window's unlit 3D view as well, for the baseline.
        if metered && !self.timer_tried {
            self.timer_tried = true;
            self.timer = super::gputime::GpuTimer::new(device, queue);
            super::environment::log_adapter(&device.adapter_info(), self.timer.is_some());
        }
        let mut timer = if metered { self.timer.take() } else { None };
        if let Some(t) = timer.as_mut() {
            for (ms, epoch) in t.collect(device) {
                super::environment::gpu_sample(ms, epoch);
            }
        }
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("simee scene"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &t.msaa,
                depth_slice: None,
                resolve_target: Some(&t.resolve),
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color { r: cr, g: cg, b: cb, a: 1.0 }),
                    store: wgpu::StoreOp::Discard,
                },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &t.depth,
                depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(1.0), store: wgpu::StoreOp::Discard }),
                stencil_ops: None,
            }),
            timestamp_writes: timer.as_mut().and_then(|t| t.writes()),
            occlusion_query_set: None,
            multiview_mask: None,
        });
        // The surroundings first, behind everything, in place of the stage's color (#1530): the
        // environment's blurred backdrop, or a runner's trail.
        if env.is_some() {
            pass.set_pipeline(&self.backdrop);
            pass.set_bind_group(0, &frame_group, &[]);
            pass.draw(0..3, 0..1);
        }
        pass.set_pipeline(&self.pipeline);
        let draw_body = |pass: &mut wgpu::RenderPass<'_>,
                         buffers: &MeshBuffers,
                         group: &wgpu::BindGroup,
                         parts: std::ops::Range<usize>,
                         mesh: &Mesh| {
            pass.set_bind_group(0, group, &[]);
            pass.set_vertex_buffer(0, buffers.vertices.slice(..));
            pass.set_index_buffer(buffers.indices.slice(..), wgpu::IndexFormat::Uint32);
            for (i, part) in parts.zip(&mesh.parts) {
                pass.set_bind_group(1, draw_group, &[(i as u64 * self.draw_stride) as u32]);
                pass.draw_indexed(part.first..part.first + part.count, 0, 0..1);
            }
        };
        // The first body, each face whose display isn't live showing that display's kept frame
        // (its cache's frame group), and the live face its own while held.
        pass.set_vertex_buffer(0, mesh.vertices.slice(..));
        pass.set_index_buffer(mesh.indices.slice(..), wgpu::IndexFormat::Uint32);
        for (i, part) in job.mesh.parts.iter().enumerate() {
            pass.set_bind_group(0, cached_face(part.role).map_or(&frame_group, |k| &cached_groups[k]), &[]);
            pass.set_bind_group(1, draw_group, &[(i as u64 * self.draw_stride) as u32]);
            pass.draw_indexed(part.first..part.first + part.count, 0, 0..1);
        }
        pass.set_bind_group(0, &frame_group, &[]);
        if let (Some(m), Some(buffers), Some(mate_group)) = (&job.mate, &self.mate_mesh, &mate_group) {
            draw_body(&mut pass, buffers, mate_group, parts..parts + mate_parts, &m.mesh);
            // Back to the first body's buffers, where the floor's quad is.
            pass.set_bind_group(0, &frame_group, &[]);
            pass.set_vertex_buffer(0, mesh.vertices.slice(..));
            pass.set_index_buffer(mesh.indices.slice(..), wgpu::IndexFormat::Uint32);
        }
        // The floor last: the bodies have already written their depth over it. A device carried
        // through surroundings stands on no floor.
        if !env.is_some_and(super::environment::Draw::carried) {
            pass.set_bind_group(1, draw_group, &[((parts + mate_parts) as u64 * self.draw_stride) as u32]);
            pass.draw_indexed(mesh.floor..mesh.floor + 6, 0, 0..1);
        }
        drop(pass);
        if let Some(mut t) = timer {
            t.finish(encoder, super::environment::epoch());
            self.timer = Some(t);
        }
        self.ready = true;
    }

    /// Draws the resolved scene over the slot's rect.
    fn blit(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, pass: &mut wgpu::RenderPass<'_>, site: &EffectSite<'_>) {
        if !self.ready {
            return;
        }
        if self.targets.is_none() {
            return;
        }
        self.blit_pipeline(device, site.format);
        let Some(t) = &self.targets else { return };
        let Some((_, pipeline)) = self.blits.iter().find(|(f, _)| *f == site.format) else { return };
        let r = site.instance.rect;
        let u = [
            r[0],
            r[1],
            r[2],
            r[3],
            site.origin[0],
            site.origin[1],
            site.size[0] as f32,
            site.size[1] as f32,
            if site.srgb_blend { 1.0 } else { 0.0 },
            0.0,
            0.0,
            0.0,
        ];
        queue.write_buffer(&self.blit_u, 0, &bytes(&u));
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &t.blit, &[]);
        pass.draw(0..4, 0..1);
    }

    /// The blit's pipeline for target `format`, made once.
    fn blit_pipeline(&mut self, device: &wgpu::Device, format: wgpu::TextureFormat) {
        if !self.blits.iter().any(|(f, _)| *f == format) {
            let p = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("simee scene blit"),
                layout: Some(&self.blit_pipeline_layout),
                vertex: wgpu::VertexState {
                    module: &self.blit_module,
                    entry_point: Some("blit_vs"),
                    compilation_options: Default::default(),
                    buffers: &[],
                },
                primitive: wgpu::PrimitiveState { topology: wgpu::PrimitiveTopology::TriangleStrip, ..Default::default() },
                depth_stencil: None,
                multisample: Default::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &self.blit_module,
                    entry_point: Some("blit_fs"),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState { format, blend: None, write_mask: wgpu::ColorWrites::ALL })],
                }),
                multiview_mask: None,
                cache: None,
            });
            self.blits.push((format, p));
        }
    }

    /// Makes the copies `job`'s [`Hold`] asks of the live display, for `job`'s device: keeps the
    /// staged copy of the generation it says is kept, and copies the live screen's rect of the
    /// backdrop (`rect`, backdrop pixels) into a new staged copy when it names a new generation,
    /// as a texture copy. Drops the caches of other devices. A copy the hold asks to keep that
    /// was never made keeps nothing.
    fn cache_live(
        &mut self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        backdrop: &wgpu::TextureView,
        job: &Job,
        rect: [f32; 4],
    ) {
        self.cache.retain(|c| c.device == job.device);
        let format = backdrop.texture().format();
        let size = ((rect[2].round() as u32).max(1), (rect[3].round() as u32).max(1));
        let display = job.placement.display;
        if !self.cache.iter().any(|c| c.display == display) {
            self.cache.push(Cached {
                device: job.device.clone(),
                display,
                format,
                frame_u: uniform_buffer(device, "simee scene display cache frame", FRAME_BYTES),
                copies: Copies::default(),
            });
        }
        let Some(c) = self.cache.iter_mut().find(|c| c.display == display) else { return };
        if c.format != format {
            (c.format, c.copies) = (format, Copies::default());
        }
        c.copies.keep(job.hold.kept(display));
        let Some(stage) = job.hold.staged(display) else { return };
        let fits = |k: &FrameCopy| (k.texture.width(), k.texture.height()) == size;
        let Some(reuse) = c.copies.restage(stage, fits) else { return };
        let (texture, view) = match reuse {
            Some(k) => (k.texture, k.view),
            None => {
                let texture = device.create_texture(&wgpu::TextureDescriptor {
                    label: Some("simee scene display cache"),
                    size: wgpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format,
                    // A render target too, only to clear what a clipped copy leaves.
                    usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::RENDER_ATTACHMENT,
                    view_formats: &[],
                });
                let view = texture.create_view(&Default::default());
                (texture, view)
            }
        };
        let bd = backdrop.texture();
        let crop = crop_of(rect, size, (bd.width(), bd.height()));
        // A screen partly off the backdrop: what the copy doesn't reach is black, not an older
        // frame's pixels (a reused texture still holds one).
        if crop.as_ref().is_none_or(|k| !k.covers(size)) {
            let pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("simee scene display cache clear"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            drop(pass);
        }
        if let Some(crop) = crop {
            encoder.copy_texture_to_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: bd,
                    mip_level: 0,
                    origin: wgpu::Origin3d { x: crop.src.0, y: crop.src.1, z: 0 },
                    aspect: wgpu::TextureAspect::All,
                },
                wgpu::TexelCopyTextureInfo {
                    texture: &texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d { x: crop.dst.0, y: crop.dst.1, z: 0 },
                    aspect: wgpu::TextureAspect::All,
                },
                wgpu::Extent3d { width: crop.extent.0, height: crop.extent.1, depth_or_array_layers: 1 },
            );
        }
        c.copies.staged = Some(FrameCopy { texture, view, quarters: job.placement.quarters, generation: stage });
    }
}

/// The part of a screen's rect that lies on the backdrop, as a texel copy into the screen's
/// cache texture (whose pixel (0, 0) is the rect's top-left corner).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Crop {
    /// Where the visible part starts on the backdrop.
    src: (u32, u32),
    /// Where it lands in the cache: past the rect's part off the left or top edge.
    dst: (u32, u32),
    extent: (u32, u32),
}

impl Crop {
    /// Whether the copy fills a cache texture of `size`.
    fn covers(&self, size: (u32, u32)) -> bool {
        self.dst == (0, 0) && self.extent == size
    }
}

/// The copy of `rect` (backdrop pixels: x, y, width, height) into a cache of `size` from a
/// backdrop of `backdrop` pixels: only the visible sub-rect, at its own offset in the cache, so a
/// screen past an edge is cropped rather than shifted. None when none of it is on the backdrop.
fn crop_of(rect: [f32; 4], size: (u32, u32), backdrop: (u32, u32)) -> Option<Crop> {
    let axis = |start: f32, len: u32, room: u32| {
        let start = start.round() as i64;
        let lo = start.max(0);
        let hi = (start + i64::from(len)).min(i64::from(room));
        (hi > lo).then(|| (lo as u32, (lo - start) as u32, (hi - lo) as u32))
    };
    let (sx, dx, w) = axis(rect[0], size.0, backdrop.0)?;
    let (sy, dy, h) = axis(rect[1], size.1, backdrop.1)?;
    Some(Crop { src: (sx, sy), dst: (dx, dy), extent: (w, h) })
}

#[cfg(test)]
mod tests {
    /// The floor shadow darkens by its alpha but leaves the target's alpha at 1 (the blit passes
    /// alpha through to the window): with an opaque destination, `a*1 + 1*(1-a)` is 1.
    #[test]
    fn the_floor_shadow_keeps_the_targets_alpha_opaque() {
        let b = super::FLOOR_SHADOW_BLEND;
        assert_eq!((b.color.src_factor, b.color.dst_factor), (wgpu::BlendFactor::SrcAlpha, wgpu::BlendFactor::OneMinusSrcAlpha));
        assert_eq!((b.alpha.src_factor, b.alpha.dst_factor), (wgpu::BlendFactor::One, wgpu::BlendFactor::OneMinusSrcAlpha));
    }

    #[test]
    fn frame_log_is_asked_even_when_an_environment_is_lit() {
        for lit in [false, true] {
            let mut asked = false;
            let m = super::frame_metered(lit, true, || {
                asked = true;
                true
            });
            assert!(asked, "lit={lit}: the log must be opened");
            assert!(m);
        }
        assert!(!super::frame_metered(false, true, || false));
        assert!(!super::frame_metered(false, false, || true));
    }

    use super::camera::IDENTITY;
    use super::*;

    /// A body's buffers are remade when its mesh's detail changes, not only when the body does
    /// (#1551): lavapipe's Low frames drew their parts out of the High mesh's buffers.
    #[test]
    fn a_change_of_detail_is_a_new_mesh() {
        let unit = body::get("CarPlay-800x480").expect("a head unit");
        let key = |d| MeshKey::of(&unit, &body::cached_mesh_at(&unit, d));
        assert_eq!(key(Detail::High), key(Detail::High));
        assert_ne!(key(Detail::High), key(Detail::Low));
        let phone = body::get("iPhone-17-Pro").expect("a phone");
        let mesh = body::cached_mesh_at(&phone, Detail::High);
        assert_ne!(MeshKey::of(&phone, &mesh), key(Detail::High), "another body");
    }

    /// Only a CPU adapter draws in software (#1551): an integrated or discrete GPU, or one wgpu
    /// can't name, draws the cabin's High mesh.
    #[test]
    fn only_a_cpu_adapter_is_software() {
        assert!(is_software(wgpu::DeviceType::Cpu));
        use wgpu::DeviceType::{DiscreteGpu, IntegratedGpu, Other, VirtualGpu};
        for kind in [IntegratedGpu, DiscreteGpu, VirtualGpu, Other] {
            assert!(!is_software(kind), "{kind:?}");
        }
    }

    #[test]
    fn a_main_window_frame_is_metered_while_any_scene_on_it_is_lit() {
        let none = || [false, false, false].into_iter();
        assert!(!metered(true, false, none()), "nothing lit: no timer runs");
        assert!(metered(true, true, none()), "the window's own 3D view lit");
        assert!(metered(true, false, [false, true, false].into_iter()), "one pane lit meters every pass");
        assert!(!metered(true, false, std::iter::empty()), "unsplit, unlit");
        // A pop-out's frames would read as the main window's to the governor's meter.
        assert!(!metered(false, false, [true, true].into_iter()));
        assert!(!metered(false, true, none()));
    }

    /// #1520: the governor is fed unless every lit scene pins its quality.
    #[test]
    fn a_frame_feeds_the_governor_unless_every_lit_scene_pins_its_quality() {
        let draw =
            |pinned| super::super::environment::Draw { uniform: [0.0; super::super::environment::VEC4 * 4], stage: [0.0; 3], pinned };
        let (pin, auto) = (draw(true), draw(false));
        assert!(pinned([&pin, &pin].into_iter()));
        assert!(!pinned([&pin, &auto].into_iter()), "a pane at auto draws the governor's quality");
        assert!(!pinned([&auto].into_iter()));
    }

    /// A remembered box (#1441) is the box a walk finds: asking again under the same transform
    /// returns it, and a new transform gets its own. (Not an assert on the shared map, which a
    /// parallel test can empty at its cap.)
    #[test]
    fn a_bodys_bounds_are_the_same_each_time_and_follow_the_transform() {
        let body = body::get("CarPlay-800x480").expect("a head unit");
        let mesh = body::cached_mesh(&body);
        let item = Item {
            body: &body,
            mesh: &mesh,
            placement: Placement { display: Display::Main, face: Face::Front, quarters: 0, hinge: 180.0 },
            back: false,
        };
        let root = item.root();
        let first = item.bounds(&root);
        assert_eq!(item.bounds(&root), first);
        let turned = camera::mul(&camera::rot_z(0.5), &root);
        assert_ne!(item.bounds(&turned), first, "a turn is another box");
    }

    /// #1443: scene.wgsl and the environment's files are one shader module, so a function two define
    /// (two PRs each adding `hash21`) fails every 3D render at pipeline creation. No module-scope
    /// function, constant or struct is defined twice.
    #[test]
    fn the_scene_shader_defines_each_name_once() {
        let mut seen = std::collections::HashSet::new();
        for line in SCENE_WGSL.lines() {
            let line = line.trim_start();
            for kw in ["fn ", "const ", "struct ", "alias ", "override "] {
                if let Some(rest) = line.strip_prefix(kw) {
                    let name: String = rest.chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
                    // Locals are indented; only module scope (column 0) counts.
                    let module_scope = !SCENE_WGSL.lines().any(|l| l.trim_start() == line && l.starts_with(' '));
                    if !name.is_empty() && module_scope {
                        assert!(
                            seen.insert((kw, name.clone())),
                            "`{kw}{name}` is defined twice across scene.wgsl and the environment_*.wgsl files"
                        );
                    }
                }
            }
        }
    }

    /// #886: a screen past the backdrop's left or top edge is cropped into the cache at its own
    /// offset, not shifted to the cache's corner; one past the right or bottom is cut short; both
    /// leave the rest to be cleared. One inside is copied whole.
    #[test]
    fn a_clipped_screen_is_cropped_into_its_cache() {
        let bd = (1000, 800);
        let inside = crop_of([100.0, 50.0, 300.0, 600.0], (300, 600), bd).expect("on the backdrop");
        assert_eq!(inside, Crop { src: (100, 50), dst: (0, 0), extent: (300, 600) });
        assert!(inside.covers((300, 600)));
        let left_top = crop_of([-10.0, -20.0, 300.0, 600.0], (300, 600), bd).expect("on the backdrop");
        assert_eq!(left_top, Crop { src: (0, 0), dst: (10, 20), extent: (290, 580) });
        assert!(!left_top.covers((300, 600)));
        let right_bottom = crop_of([800.0, 500.0, 300.0, 600.0], (300, 600), bd).expect("on the backdrop");
        assert_eq!(right_bottom, Crop { src: (800, 500), dst: (0, 0), extent: (200, 300) });
        assert!(!right_bottom.covers((300, 600)));
        // Rounding past the edge by a pixel is cut, not copied out of bounds.
        let by_one = crop_of([700.6, 0.0, 299.6, 800.0], (300, 800), bd).expect("on the backdrop");
        assert_eq!(by_one.extent, (299, 800));
        assert_eq!(crop_of([-400.0, 0.0, 300.0, 600.0], (300, 600), bd), None, "wholly off");
        assert_eq!(crop_of([1000.0, 0.0, 300.0, 600.0], (300, 600), bd), None, "wholly off");
    }

    #[test]
    fn the_duos_camera_half_holds_still_and_its_cover_faces_the_camera_shut() {
        let duo = sim_body::body::get("iPhone-Duo").unwrap();
        assert_eq!(super::super::fixed_panel(&duo), 1);
        let at = |display, hinge| Placement { display, face: duo.screen(display).unwrap().face, quarters: 0, hinge };
        // Shut, the cover half has swung over: its back (the cover screen) faces the camera, no flip.
        assert!(!facing_back(&duo, &at(sim_core::screen_spec::Display::Outer, 0.0)));
        assert!(!facing_back(&duo, &at(sim_core::screen_spec::Display::Inner, 177.0)));
        let mesh = sim_body::body::cached_mesh(&duo);
        let item = |hinge| Item { body: &duo, mesh: &mesh, placement: at(sim_core::screen_spec::Display::Inner, hinge), back: false };
        for angle in [0.0, 60.0, 120.0, 177.0] {
            let i = item(angle);
            assert_eq!(i.panel(&camera::IDENTITY, 1), camera::IDENTITY, "the camera half never moves");
            // The cover half's transform undoes the hinge's: together they are the identity.
            let f = duo.fold.unwrap().hinge.transform(angle);
            let both = camera::mul(&f, &i.panel(&camera::IDENTITY, 0));
            for (c, col) in both.iter().enumerate() {
                for (r, v) in col.iter().enumerate() {
                    assert!((v - camera::IDENTITY[c][r]).abs() < 1e-4, "{angle}: {both:?}");
                }
            }
        }
        // A Pixel Fold the same way: its cover is on panel 0, so panel 1 holds still and the cover
        // faces the camera shut; a phone has no hinge.
        let fold = sim_body::body::get("pixel_fold").unwrap();
        assert_eq!(super::super::fixed_panel(&fold), 1);
        let at = |display, hinge| Placement { display, face: fold.screen(display).unwrap().face, quarters: 0, hinge };
        assert!(!facing_back(&fold, &at(sim_core::screen_spec::Display::Outer, 0.0)));
    }

    #[test]
    fn the_camera_faces_the_screen_shown_with_the_hinge_set() {
        let fold = sim_body::body::get("pixel_fold").unwrap();
        let at = |display, hinge| Placement { display, face: fold.screen(display).unwrap().face, quarters: 0, hinge };
        assert!(!facing_back(&fold, &at(sim_core::screen_spec::Display::Inner, 180.0)));
        // Shut, a book's cover screen (on panel 0's back) has swung over the still half: it
        // faces the camera, with no flip of the view.
        assert!(!facing_back(&fold, &at(sim_core::screen_spec::Display::Outer, 0.0)));
        // A flip (an AVD's horizontal hinge): its cover screen is on the lid's back, which faces
        // the front once shut.
        let config: std::collections::HashMap<&str, &str> = [
            ("tag.id", "google_apis"),
            ("hw.lcd.width", "1080"),
            ("hw.lcd.height", "2640"),
            ("hw.lcd.density", "420"),
            ("hw.sensor.hinge", "yes"),
            ("hw.sensor.hinge.type", "0"),
            ("hw.sensor.hinge.sub_type", "0"),
            ("hw.sensor.hinge.ranges", "0-180"),
            ("hw.sensor.hinge.defaults", "180"),
            ("hw.displayRegion.0.1.xOffset", "0"),
            ("hw.displayRegion.0.1.yOffset", "0"),
            ("hw.displayRegion.0.1.width", "720"),
            ("hw.displayRegion.0.1.height", "748"),
        ]
        .into_iter()
        .collect();
        let get = |k: &str| config.get(k).map(|v| (*v).to_owned());
        let profile = sim_core::form_factor::android_profile(get);
        let flip = sim_body::body::for_android_hinge("flip", &profile, sim_core::fold::Hinge::from_config(get).as_ref()).unwrap();
        let shut = super::super::place(&flip, (720, 748), sim_core::rotation::Rotation::Deg0).unwrap();
        assert_eq!((shut.display, shut.hinge), (sim_core::screen_spec::Display::Outer, 0.0));
        assert!(!facing_back(&flip, &shut));
        let phone = sim_body::body::get("iPhone-17").unwrap();
        assert!(!facing_back(
            &phone,
            &Placement { display: sim_core::screen_spec::Display::Main, face: Face::Front, quarters: 0, hinge: 180.0 }
        ));
    }

    #[test]
    fn uniform_layouts_match_the_shader() {
        // view_proj, eye, the camera's three axes, uv_rect, flags, stage, foot, studio lights, studio key (10 vec4).
        assert_eq!(FRAME_BYTES, 64 + (10 + super::super::environment::VEC4 as u64) * 16);
        // The shader's struct holds as many vec4s as the environment packs.
        assert!(SCENE_WGSL.contains(&format!("env: array<vec4f, {}>", super::super::environment::GLASS_VEC4)));
        // model, base, params.
        assert_eq!(DRAW_BYTES, 64 + 2 * 16);
        assert_eq!(bytes(&[1.0, -2.0]).len(), 8);
        assert_eq!(flat(&IDENTITY).count(), 16);
    }

    #[test]
    fn the_floor_lies_under_the_body_and_reaches_as_far_as_its_shadow() {
        let f = Floor::under([10.0, 5.0, -2.0], [36.0, 75.0, 4.0]);
        // Under the box's bottom (5 - 75), by a little.
        let y = f.model[3][1];
        assert!(y < -70.0 && y > -73.0, "{y}");
        assert_eq!((f.model[3][0], f.model[3][2]), (10.0, -2.0));
        // The quad covers the footprint and the blur beyond it; the footprint is inside the box.
        assert_eq!(f.blur, SHADOW_BLUR * 150.0);
        assert_eq!((f.model[0][0], f.model[2][2]), (36.0 + f.blur, 4.0 + f.blur));
        assert!(f.foot[2] < 36.0 && f.foot[3] < 4.0 && f.foot[..2] == [10.0, -2.0]);
        // A body with no height still has a shadow of some width.
        assert!(Floor::under([0.0; 3], [1.0, 0.0, 1.0]).blur >= 1.0);
    }

    #[derive(Debug, PartialEq)]
    struct Copy(u64, u32);

    impl Generation for Copy {
        fn generation(&self) -> u64 {
            self.0
        }
    }

    /// #907: a staged copy is kept only when the hold says its own generation is, the copy it
    /// replaces is reused for the next stage of the same size, and a stage already made isn't
    /// made again.
    #[test]
    fn the_copies_follow_the_holds_generations() {
        let mut c = Copies::<Copy>::default();
        // Nothing staged yet: a kept generation asks for a copy that was never made.
        c.keep(Some(1));
        assert!(c.kept.is_none(), "nothing to keep");
        assert_eq!(c.restage(1, |_| true), Some(None), "a copy to make, nothing to reuse");
        c.staged = Some(Copy(1, 100));
        assert_eq!(c.restage(1, |_| true), None, "already staged");
        // Staged is not kept until the hold says so.
        c.keep(None);
        c.keep(Some(7));
        assert!(c.kept.is_none() && c.staged.is_some(), "another generation");
        c.keep(Some(1));
        assert_eq!((c.kept.as_ref(), c.staged.as_ref()), (Some(&Copy(1, 100)), None));
        assert!(c.spare.is_none());
        // A second stage and keep: the first kept copy becomes the spare.
        assert_eq!(c.restage(2, |_| true), Some(None));
        c.staged = Some(Copy(2, 200));
        c.keep(Some(2));
        assert_eq!((c.kept.as_ref(), c.spare.as_ref()), (Some(&Copy(2, 200)), Some(&Copy(1, 100))));
        // The next stage reuses the spare when it fits, and drops it when it doesn't.
        assert_eq!(c.restage(3, |k| k.1 == 100), Some(Some(Copy(1, 100))));
        assert!(c.spare.is_none());
        c.keep(Some(2));
        assert_eq!(c.kept.as_ref(), Some(&Copy(2, 200)), "kept again: no change");
        c.staged = Some(Copy(3, 300));
        assert_eq!(c.restage(4, |k| k.1 == 999), Some(None), "nothing fits: made afresh");
        assert!(c.staged.is_none() && c.spare.is_none());
    }

    /// An iPhone 17 showing its frame upright, with `camera` and `turn`.
    fn phone(camera: Camera, turn: Turn) -> Job {
        let body = sim_body::body::get("iPhone-17").unwrap();
        let placement = super::super::place(&body, (1206, 2622), sim_core::rotation::Rotation::Deg0).unwrap();
        let mesh = sim_body::body::cached_mesh(&body);
        Job {
            back: facing_back(&body, &placement),
            body,
            mesh,
            hinge: placement.hinge,
            rest: placement.hinge,
            device: String::new(),
            placement,
            camera,
            turn,
            studio: Studio::default(),
            mate: None,
            hold: Hold::default(),
            quality: None,
        }
    }

    /// A 1700x1500 px slot (850x750 points at 2x) whose flat screen is the one the view lays out
    /// there: 1404 px high (the stage's 24-point bezel band each side), centered.
    const SLOT: (u32, u32) = (1700, 1500);
    fn flat_rect() -> [f32; 4] {
        super::super::screen_rect([0.0, 0.0, SLOT.0 as f32, SLOT.1 as f32], 2.0, [crate::bezel::BAND, 1206.0 / 2622.0, 0.0, 0.0])
    }

    /// The slots (device pixels at 2x) of the stage in a window of 1240x870 points (the default),
    /// 2000x760 (wide and short: a landscape screen fills its height, #625) and 1000x560 (the
    /// smallest), as the view lays them out: 628x770, 1388x660 and 388x460 points.
    const DEFAULT_SLOT: (u32, u32) = (1256, 1540);
    const WIDE_SLOT: (u32, u32) = (2776, 1320);
    const SMALL_SLOT: (u32, u32) = (776, 920);

    /// The flat screen the stage lays out for `job` showing a frame `shown` pixels in `slot`
    /// (center offset and height, device pixels at 2x): its margin the band or, with `margin`
    /// (the 3D view's stage), the body's bleed where that is wider.
    fn laid_out(job: &Job, shown: (u32, u32), slot: (u32, u32), margin: bool) -> [f32; 3] {
        let [kx, _, ky] = if margin { bleed(job.body.clone(), job.placement, Detail::High, None) } else { [0.0; 3] };
        let aspect = shown.0 as f32 / shown.1 as f32;
        let [x, y, w, h] = super::super::screen_rect([0.0, 0.0, slot.0 as f32, slot.1 as f32], 2.0, [crate::bezel::BAND, aspect, kx, ky]);
        [x + w / 2.0 - slot.0 as f32 / 2.0, y + h / 2.0 - slot.1 as f32 / 2.0, h]
    }

    /// Face on, the drawn screen's corners against the flat screen `flat` of a frame `shown`
    /// pixels in `slot`: whether it is that screen to a hundredth of a pixel (one backdrop pixel
    /// per window pixel), seen from the front or the back.
    fn one_to_one(job: &Job, shown: (u32, u32), slot: (u32, u32), flat: [f32; 3]) -> Result<(), String> {
        let q = job.solve(slot, flat).screen.ok_or("face on, the screen faces the camera")?;
        let h = flat[2];
        let w = h * shown.0 as f32 / shown.1 as f32;
        let (x, y) = (slot.0 as f32 / 2.0 + flat[0] - w / 2.0, slot.1 as f32 / 2.0 + flat[1] - h / 2.0);
        let want = [[x, y], [x + w, y], [x + w, y + h], [x, y + h]];
        let near = |a: [f32; 2], b: [f32; 2]| (a[0] - b[0]).abs() < 0.01 && (a[1] - b[1]).abs() < 0.01;
        let all = want.iter().all(|w| q.iter().any(|c| near(*c, *w))) && q.iter().all(|c| want.iter().any(|w| near(*c, *w)));
        if all { Ok(()) } else { Err(format!("drawn at {q:?}, the flat screen is {want:?}")) }
    }

    /// The farthest any corner of the solved body's box lands from the slot's center, in clip
    /// space (1 is the slot's edge).
    fn reach(job: &Job, slot: (u32, u32), flat: [f32; 3]) -> f32 {
        let solved = job.solve(slot, flat);
        let (center, half) = solved.body;
        (0..8)
            .map(|i| {
                let c = [0, 1, 2].map(|k| center[k] + if i >> k & 1 == 1 { half[k] } else { -half[k] });
                let [x, y, _] = camera::apply(&solved.view_proj, c);
                x.abs().max(y.abs())
            })
            .fold(0.0, f32::max)
    }

    #[test]
    fn face_on_adds_no_reflection_to_the_screen_so_its_pixels_are_the_flat_views() {
        // The shader's live branch returns `frame + min(glass, 0.2) * 0.45 * sheen`, and never
        // multiplies the frame but by a display's fade (1 unless a fold is ending, `hinge::face_light`):
        // with sheen 0 and no fade it is the backdrop's pixel exactly.
        assert_eq!(screen_sheen(&Camera::preset(super::super::Preset::Face)), 0.0);
        // Off axis the reflection returns, and it is the only term that does.
        assert!(screen_sheen(&Camera::preset(super::super::Preset::ThreeQuarter)) > 0.0);
        let wgsl = include_str!("scene.wgsl");
        assert!(wgsl.contains("let shown = frame * (1.0 - clamp(dr.params.w, 0.0, 1.0));"));
        assert!(wgsl.contains("return vec4f(shown + vec3f(min(glass, 0.2) * SCREEN_SHEEN * fr.eye.w), 1.0);"));
    }

    #[test]
    fn face_on_draws_the_real_screen_over_the_flat_one_pixel_for_pixel() {
        // At the stage's band, as the flat view lays it out: a portrait iPhone's bezel is inside it.
        let [x, y, w, h] = flat_rect();
        let job = phone(Camera::preset(super::super::Preset::Face), Turn::default());
        let flat = [x + w / 2.0 - SLOT.0 as f32 / 2.0, y + h / 2.0 - SLOT.1 as f32 / 2.0, h];
        let q = job.solve(SLOT, flat).screen.expect("face on, the screen faces the camera");
        // Its corners are the flat screen's, to a hundredth of a pixel: one backdrop pixel per
        // window pixel, so it samples the flat view's picture exactly.
        let want = [[x, y], [x + w, y], [x + w, y + h], [x, y + h]];
        for (got, want) in q.iter().zip(want) {
            assert!((got[0] - want[0]).abs() < 0.01 && (got[1] - want[1]).abs() < 0.01, "{q:?} vs {want:?}");
        }
    }

    #[test]
    fn the_drawn_screen_follows_the_camera_and_is_gone_when_flipped() {
        let [x, y, w, h] = flat_rect();
        let flat = [x + w / 2.0 - SLOT.0 as f32 / 2.0, y + h / 2.0 - SLOT.1 as f32 / 2.0, h];
        let three = phone(Camera::preset(super::super::Preset::ThreeQuarter), Turn::default()).solve(SLOT, flat);
        let q = three.screen.expect("the 3/4 view sees the screen");
        // Fitted, the screen is smaller than the flat one and inside the slot.
        assert!(q.iter().all(|p| p[0] > 0.0 && p[0] < SLOT.0 as f32 && p[1] > 0.0 && p[1] < SLOT.1 as f32), "{q:?}");
        assert!(q[3][1] - q[0][1] < h);
        let flipped = Turn::default().flip();
        assert_eq!(phone(Camera::preset(super::super::Preset::Face), flipped).solve(SLOT, flat).screen, None, "its back faces us");
        assert_eq!(phone(Camera::preset(super::super::Preset::Back), Turn::default()).solve(SLOT, flat).screen, None);
        // Flipped and seen from behind, it faces us again.
        assert!(phone(Camera::preset(super::super::Preset::Back), flipped).solve(SLOT, flat).screen.is_some());
        // Spun a quarter clockwise, the screen's top edge is on the right.
        let spun = phone(Camera::preset(super::super::Preset::Front), Turn::default().spin_by(1)).solve(SLOT, flat);
        let q = spun.screen.unwrap();
        assert!(q[0][0] > SLOT.0 as f32 / 2.0 && q[1][0] > SLOT.0 as f32 / 2.0, "{q:?}");
    }

    /// `id`'s body showing a `shown` frame turned `turn`, face on, and the flat screen the 3D
    /// view's stage lays out for it in `slot` (center offset and height, device pixels).
    fn shown(id: &str, shown: (u32, u32), turn: sim_core::rotation::Rotation, slot: (u32, u32)) -> (Job, [f32; 3]) {
        let body = sim_body::body::get(id).unwrap();
        let placement = super::super::place(&body, shown, turn).unwrap();
        let mesh = sim_body::body::cached_mesh(&body);
        let camera = Camera::preset(super::super::Preset::Face);
        let job = Job {
            back: facing_back(&body, &placement),
            body,
            mesh,
            hinge: placement.hinge,
            rest: placement.hinge,
            device: String::new(),
            placement,
            camera,
            turn: Turn::default(),
            studio: Studio::default(),
            mate: None,
            hold: Hold::default(),
            quality: None,
        };
        let flat = laid_out(&job, shown, slot, true);
        (job, flat)
    }

    #[test]
    fn zoomed_in_and_orbited_the_eye_stays_outside_the_body() {
        use sim_core::rotation::Rotation;
        let fold = sim_body::body::get("pixel_fold").unwrap();
        let (inner, outer) = (
            fold.screen(sim_core::screen_spec::Display::Inner).unwrap().px,
            fold.screen(sim_core::screen_spec::Display::Outer).unwrap().px,
        );
        // A landscape iPhone in a window refitted to it (the flat screen height-limited, 1404 of
        // 1500 px), and a foldable open and folded shut.
        let cases = [
            ("landscape iPhone", (2622, 1206), Rotation::Deg90, (3200, 1500)),
            ("open fold", inner, Rotation::Deg0, (1700, 1500)),
            ("folded fold", outer, Rotation::Deg0, (1700, 1500)),
        ];
        for (name, px, turn, slot) in cases {
            let id = if name == "landscape iPhone" { "iPhone-17" } else { "pixel_fold" };
            let (mut job, flat) = shown(id, px, turn, slot);
            let (center, half) = job.bounds(&job.root());
            let radius = (half[0].hypot(half[1])).hypot(half[2]);
            let dist = |eye: [f32; 3]| ((eye[0] - center[0]).hypot(eye[1] - center[1])).hypot(eye[2] - center[2]);
            // ⌘0, pinched in all the way, then orbited round and tilted, panned or not.
            for pan in [[0.0, 0.0], [0.5, -0.5]] {
                for pitch in [-1.2f32, -0.5, 0.0, 0.6, 1.39] {
                    let mut last: Option<f32> = None;
                    for step in -90..=90 {
                        let yaw = step as f32 * 2f32.to_radians();
                        job.camera = Camera { yaw, pitch, pan, ..Camera::preset(super::super::Preset::Face).zoom_by(2.0) };
                        let eye = job.solve(slot, flat).eye;
                        let d = dist(eye);
                        assert!(
                            d > radius * 1.01,
                            "{name}: the eye is {d} mm from the center, inside the {radius} mm sphere ({:?})",
                            job.camera
                        );
                        // Smoothly: a 2° step moves the eye a little, never a jump.
                        if let Some(l) = last {
                            assert!((d - l).abs() < 0.06 * l, "{name}: {l} -> {d} at yaw {yaw}, pitch {pitch}");
                        }
                        last = Some(d);
                    }
                }
            }
            // Zooming in face on and orbited 100°: the eye comes in, then stops outside.
            let mut last = f32::MAX;
            for z in 0..=40 {
                job.camera = Camera { yaw: 100f32.to_radians(), ..Camera::preset(super::super::Preset::Face).zoom_by(z as f32 / 20.0) };
                let d = dist(job.solve(slot, flat).eye);
                assert!(d > radius * 1.01 && d <= last + 1e-3, "{name}: zoom {z}: {last} -> {d}");
                last = d;
            }
        }
    }

    #[test]
    fn face_on_is_one_to_one_for_every_screen_of_every_body_in_the_table() {
        // Every row's every screen showing a frame of its own pixels, face on, in the default,
        // a tall, a wide and the smallest slot, laid out as the 3D view's stage does: its corners
        // are the flat screen's to a hundredth of a pixel, never backed off. A row a form
        // factor's module adds is covered here as it lands.
        let mut checked = 0;
        for body in sim_body::body::all() {
            for s in &body.screens {
                for slot in [DEFAULT_SLOT, (1700, 1500), (3200, 1500), WIDE_SLOT, SMALL_SLOT] {
                    let (job, flat) = shown(&body.id, s.px, sim_core::rotation::Rotation::Deg0, slot);
                    let what = format!("{} {:?} in {slot:?}", body.id, s.display);
                    assert_eq!(job.placement.display, s.display, "{what}: the frame goes on its screen");
                    one_to_one(&job, s.px, slot, flat).unwrap_or_else(|e| panic!("{what}: {e}"));
                    assert!(reach(&job, slot, flat) <= 1.0 + 1e-4, "{what}: the body is inside the slot");
                    checked += 1;
                }
            }
        }
        assert!(checked >= 5 * sim_body::body::all().len(), "every row has a screen");
    }

    #[test]
    fn face_on_is_one_to_one_in_the_default_window_portrait_and_landscape() {
        use sim_core::rotation::Rotation;
        // The scenes' devices in the window the app opens at (and a wide and the smallest one),
        // the screen laid out with the 3D view's margin: a portrait iPhone 17 and Pixel 9, the
        // two turned to landscape, the Pixel Tablet in landscape and the Pixel Fold open.
        let fold = sim_body::body::get("pixel_fold").unwrap().screen(sim_core::screen_spec::Display::Inner).unwrap().px;
        let cases = [
            ("iPhone-17", (1206, 2622), Rotation::Deg0),
            ("pixel_9", (1080, 2424), Rotation::Deg0),
            ("iPhone-17", (2622, 1206), Rotation::Deg90),
            ("pixel_9", (2424, 1080), Rotation::Deg90),
            ("pixel_tablet", (2560, 1600), Rotation::Deg0),
            ("pixel_fold", fold, Rotation::Deg0),
        ];
        for (id, px, turn) in cases {
            for slot in [DEFAULT_SLOT, WIDE_SLOT, SMALL_SLOT] {
                let (job, flat) = shown(id, px, turn, slot);
                one_to_one(&job, px, slot, flat).unwrap_or_else(|e| panic!("{id} {px:?} in {slot:?}: {e}"));
                // The body fits with its margin: the widest corner is inside the slot, and, with
                // no slack beyond what the margin leaves, not far inside.
                let r = reach(&job, slot, flat);
                assert!(r <= 1.0 + 1e-4, "{id} {px:?} in {slot:?}: a corner at {r}");
            }
            // In the default window a portrait phone's bezel is inside the band: 3D keeps the
            // flat view's size, not only 1:1 with it.
            if turn == Rotation::Deg0 && px.1 > px.0 {
                let (job, flat) = shown(id, px, turn, DEFAULT_SLOT);
                assert_eq!(flat, laid_out(&job, px, DEFAULT_SLOT, false), "{id}: the margin is the band");
            }
        }
    }

    #[test]
    fn face_on_backs_off_only_where_the_margin_is_short_and_only_to_the_edge() {
        use sim_core::rotation::Rotation;
        // The same bodies laid out with the band alone, as a slot without the 3D view's margin
        // (a body spun across it, a frame whose layout is behind) is. Where the bezel fits the
        // band the view stays 1:1; where it doesn't, the camera backs off just far enough that the
        // body's farthest corner touches the slot's edge (#625): measured from where it looks,
        // not from the box's center, so never early. A watch's crown and a foldable's hinge
        // stand off one side only.
        let fold = sim_body::body::get("pixel_fold").unwrap();
        let outer = fold.screen(sim_core::screen_spec::Display::Outer).unwrap().px;
        let ultra = sim_body::body::get("Apple-Watch-Ultra-3-49mm").unwrap().screens[0].px;
        let cases = [
            ("iPhone-17", (2622, 1206), Rotation::Deg90),
            ("iPhone-17", (1206, 2622), Rotation::Deg0),
            ("pixel_9", (2424, 1080), Rotation::Deg90),
            ("pixel_tablet", (2560, 1600), Rotation::Deg0),
            ("pixel_tablet", (1600, 2560), Rotation::Deg90),
            ("pixel_fold", outer, Rotation::Deg0),
            ("pixel_fold", (outer.1, outer.0), Rotation::Deg90),
            ("Apple-Watch-Ultra-3-49mm", ultra, Rotation::Deg0),
        ];
        let mut backed_off = 0;
        for (id, px, turn) in cases {
            for slot in [(1740, 820), (1000, 1400), DEFAULT_SLOT] {
                let (job, _) = shown(id, px, turn, slot);
                let what = format!("{id} {px:?} in {slot:?}");
                let flat = laid_out(&job, px, slot, false);
                let r = reach(&job, slot, flat);
                assert!(r <= 1.0 + 1e-4, "{what}: a corner at {r}, past the slot's edge");
                if one_to_one(&job, px, slot, flat).is_err() {
                    assert!(r >= 1.0 - 1e-4, "{what}: backed off to {r}, further than the body needs");
                    backed_off += 1;
                }
                // The fitted front view stays inside too.
                let front = Job { camera: Camera::preset(super::super::Preset::Front), ..job };
                assert!(reach(&front, slot, flat) < 1.0, "{what}: fitted");
            }
        }
        assert!(backed_off >= 4, "the band alone is short for a landscape phone in a short slot: {backed_off}");
        // A portrait Pixel 9 in its fitted window (760 points of screen and the band, at 2x): its
        // bezel just fits the band, so 1:1 holds there with the band alone.
        let slot = (((760.0 * 1080.0 / 2424.0 + 48.0) * 2.0) as u32, 1616);
        let (job, _) = shown("pixel_9", (1080, 2424), Rotation::Deg0, slot);
        let flat = laid_out(&job, (1080, 2424), slot, false);
        one_to_one(&job, (1080, 2424), slot, flat).unwrap_or_else(|e| panic!("portrait Pixel 9, fitted: {e}"));
    }

    /// The iPhone 17 with the CarPlay head unit beside it, face on, and the flat screen the 3D
    /// stage lays out for the phone in `slot` (the margin made for both bodies).
    fn pair(slot: (u32, u32)) -> (Job, [f32; 3]) {
        use sim_core::rotation::Rotation;
        let head_unit = sim_body::body::get(super::super::PAIR_BODY).unwrap();
        let px = (sim_core::carplay::WIDTH, sim_core::carplay::HEIGHT);
        let placement = super::super::place(&head_unit, px, Rotation::Deg0).unwrap();
        let mate = Mate::new(head_unit, placement, px.0 as f32 / px.1 as f32, Detail::High);
        let (mut job, _) = shown("iPhone-17", (402, 874), Rotation::Deg0, slot);
        job.mate = Some(mate.clone());
        let [kl, kr, ky] = bleed(job.body.clone(), job.placement, Detail::High, Some(mate));
        let data = [crate::bezel::BAND, 402.0 / 874.0, kl, ky];
        let [x, y, w, h] = super::super::screen_rect_sides([0.0, 0.0, slot.0 as f32, slot.1 as f32], 2.0, data, kr);
        (job, [x + w / 2.0 - slot.0 as f32 / 2.0, y + h / 2.0 - slot.1 as f32 / 2.0, h])
    }

    /// Where a screen's face (`center`, `half` extents, world) lands in `slot` device pixels:
    /// left, right, top and bottom.
    fn projected(view_proj: &Mat4, (center, half): Bounds, slot: (u32, u32)) -> [f32; 4] {
        let at = |sx: f32, sy: f32| {
            let [x, y, _] = camera::apply(view_proj, [center[0] + sx * half[0], center[1] + sy * half[1], center[2]]);
            [(x + 1.0) / 2.0 * slot.0 as f32, (1.0 - y) / 2.0 * slot.1 as f32]
        };
        let (lt, rb) = (at(-1.0, 1.0), at(1.0, -1.0));
        [lt[0], rb[0], lt[1], rb[1]]
    }

    #[test]
    fn a_pair_stands_side_by_side_at_real_size_with_both_screens_facing_the_camera() {
        let (job, flat) = pair(DEFAULT_SLOT);
        let mate = job.mate_item().expect("the head unit");
        let (mine, mate_box) = (job.bounds(&job.root()), mate.bounds(&mate.root()));
        // Standing beside the phone: its left edge a gap past the phone's right edge, level, the
        // fronts in one plane (so one camera looks at both face on).
        let shift = job.shift();
        let at: [f32; 3] = std::array::from_fn(|k| mate_box.0[k] + shift[k]);
        assert!((at[0] - mate_box.1[0] - (mine.0[0] + mine.1[0] + sim_body::body::PAIR_GAP)).abs() < 1e-3);
        assert!((at[1] - mine.0[1]).abs() < 1e-3);
        assert!(((at[2] + mate_box.1[2]) - (mine.0[2] + mine.1[2])).abs() < 1e-3);
        // The scene's box holds both bodies, the phone's center off it.
        let (center, half) = job.scene_box(&camera::IDENTITY, shift);
        assert!(half[0] > mine.1[0] + mate_box.1[0], "wider than the two bodies' widths: {half:?}");
        assert!(center[0] > mine.0[0], "the scene's middle is toward the head unit");
        // Both screens are drawn, the phone's first and left of the head unit's, apart.
        let solved = job.solve(DEFAULT_SLOT, flat);
        assert!(solved.screen.is_some(), "the phone's screen faces the camera");
        let root = camera::mul(&solved.turn, &camera::mul(&camera::translate(solved.shift), &mate.root()));
        let head = projected(&solved.view_proj, mate.screen_box(&root), DEFAULT_SLOT);
        let phone = projected(&solved.view_proj, job.screen_box(&camera::mul(&solved.turn, &job.root())), DEFAULT_SLOT);
        assert!(phone[1] < head[0], "the phone's screen ends ({}) before the head unit's starts ({})", phone[1], head[0]);
        for [l, r, t, b] in [phone, head] {
            assert!(l >= 0.0 && r <= DEFAULT_SLOT.0 as f32 && t >= 0.0 && b <= DEFAULT_SLOT.1 as f32, "on screen: {l} {r} {t} {b}");
        }
    }

    #[test]
    fn a_pair_keeps_the_phone_one_to_one_and_draws_the_head_unit_at_the_real_scale_beside_it() {
        // The phone is the anchor: face on, its screen is the flat view's 1:1 (the rule of every
        // single body), where the stage has the room. The head unit is not scaled to match it:
        // its screen is as much bigger than the phone's as the real panels are (the 7.5 inch
        // panel's 163 mm against the phone's 68 mm), so its 800 px land at 1.2x (not 1:1).
        for slot in [DEFAULT_SLOT, WIDE_SLOT, (3200, 1500)] {
            let (job, flat) = pair(slot);
            let what = format!("in {slot:?}");
            let solved = job.solve(slot, flat);
            let phone = projected(&solved.view_proj, job.screen_box(&camera::mul(&solved.turn, &job.root())), slot);
            let mate = job.mate_item().expect("the head unit");
            let root = camera::mul(&solved.turn, &camera::mul(&camera::translate(solved.shift), &mate.root()));
            let head = projected(&solved.view_proj, mate.screen_box(&root), slot);
            // Anchored on the phone: where the flat view puts its screen.
            let h = flat[2];
            let want_w = h * 402.0 / 874.0;
            let near = (phone[1] - phone[0] - want_w).abs() < 0.5 && (phone[3] - phone[2] - h).abs() < 0.5;
            assert!(near, "{what}: the phone's screen is {phone:?}, the flat view's is {want_w} x {h}");
            // The head unit at the real ratio of the two screens' widths, to a few percent: its
            // glass stands a little nearer or farther than the phone's, and perspective shows it.
            let (mm_phone, mm_head) = (job.body.screens[0].size()[0], mate.body.screens[0].size()[0]);
            let ratio = (head[1] - head[0]) / (phone[1] - phone[0]);
            assert!((ratio / (mm_head / mm_phone) - 1.0).abs() < 0.03, "{what}: {ratio} against {}", mm_head / mm_phone);
            // The head unit's screen keeps its own aspect (800 x 480).
            let aspect = (head[1] - head[0]) / (head[3] - head[2]);
            assert!((aspect / (800.0 / 480.0) - 1.0).abs() < 0.01, "{what}: {aspect}");
            // The camera fits both bodies in the slot.
            let r = reach(&job, slot, flat);
            assert!(r <= 1.0 + 1e-4, "{what}: a corner at {r}, past the slot's edge");
        }
    }

    #[test]
    fn a_pair_fits_the_slot_in_every_view_and_turn() {
        let (mut job, flat) = pair(DEFAULT_SLOT);
        use super::super::Preset;
        for preset in [Preset::Front, Preset::ThreeQuarter, Preset::Side, Preset::Back] {
            job.camera = Camera::preset(preset);
            for turn in [Turn::default(), Turn::default().flip(), Turn::default().spin_by(1)] {
                job.turn = turn;
                let r = reach(&job, DEFAULT_SLOT, flat);
                assert!(r < 1.0, "{preset:?} {turn:?}: the pair reaches {r}");
            }
        }
    }

    #[test]
    fn a_single_body_is_what_it_was_with_no_mate() {
        // The pair's changes leave one body's layout alone: one margin each side, its own.
        let (mut job, _) = shown("iPhone-17", (402, 874), sim_core::rotation::Rotation::Deg0, DEFAULT_SLOT);
        let alone = bleed(job.body.clone(), job.placement, Detail::High, None);
        assert_eq!(alone[0], alone[1], "the same each side");
        assert_eq!(job.shift(), [0.0; 3]);
        assert_eq!(super::super::shares(alone), alone.map(super::super::margin), "the margin of one size each side");
        job.mate = pair(DEFAULT_SLOT).0.mate;
        let both = bleed(job.body.clone(), job.placement, Detail::High, job.mate.clone());
        // The head unit is on the right: the phone's left reaches no farther than its own body,
        // the right makes room for the head unit, and it is as tall as the dash needs.
        assert!(both[0] <= alone[0] + 1e-4, "{both:?} against {alone:?}: the left side is the phone's own");
        assert!(both[1] > 4.0 * alone[1], "{both:?} against {alone:?}: the right makes room for the head unit");
        assert!(both[2] >= alone[2], "never shorter than the phone's own");
    }

    /// The margin is measured on the mesh the body is drawn with (#1441): a head unit drawn Low
    /// on a CPU adapter is measured Low, so its High mesh is never built for the margin alone, and
    /// that margin still holds every vertex of what is drawn.
    #[test]
    fn the_margin_measures_the_mesh_at_the_drawn_detail() {
        let unit = sim_body::body::get("CarPlay-800x480").expect("a head unit");
        let px = (sim_core::carplay::WIDTH, sim_core::carplay::HEIGHT);
        let placement = super::super::place(&unit, px, sim_core::rotation::Rotation::Deg0).expect("placed");
        for detail in [Detail::Low, Detail::High] {
            let job = bleed_job(unit.clone(), placement, detail, None);
            assert!(Arc::ptr_eq(&job.mesh, &body::cached_mesh_at(&unit, detail)), "{detail:?}: measured on the drawn mesh");
            assert_eq!(job.bleed(), bleed(unit.clone(), placement, detail, None));
        }
        // The low mesh's box is the high one's to within its coarser corners: the margin barely moves.
        let [low, high] = [Detail::Low, Detail::High].map(|d| bleed(unit.clone(), placement, d, None));
        for k in 0..3 {
            assert!((low[k] - high[k]).abs() < 0.01, "{low:?} against {high:?}");
        }
    }

    #[test]
    fn a_pair_fills_the_slot_with_small_margins_and_a_phone_you_can_read() {
        // Face on, the box both bodies fill spans the slot: neither side leaves more than about a tenth
        // empty (the margins are per side, not the farther reach twice), and the phone's screen is
        // as wide as the stage lets it be, not a tenth of the slot.
        for slot in [DEFAULT_SLOT, (1700, 1500), WIDE_SLOT] {
            let (job, flat) = pair(slot);
            let solved = job.solve(slot, flat);
            let (center, half) = solved.body;
            let xs = (0..8).map(|i| {
                let c = [0, 1, 2].map(|k| center[k] + if i >> k & 1 == 1 { half[k] } else { -half[k] });
                (camera::apply(&solved.view_proj, c)[0] + 1.0) / 2.0 * slot.0 as f32
            });
            let (lo, hi) = xs.fold((f32::MAX, f32::MIN), |(lo, hi), x| (lo.min(x), hi.max(x)));
            let what = format!("in {slot:?}: the pair spans {lo}..{hi}");
            // The unit alone has no dash, so in the widest slot the pair is a little narrower than it
            // was with one: a seventh empty at most.
            assert!(lo / slot.0 as f32 <= 0.12 && (slot.0 as f32 - hi) / slot.0 as f32 <= 0.14, "{what}");
            let phone = projected(&solved.view_proj, job.screen_box(&camera::mul(&solved.turn, &job.root())), slot);
            let wide = phone[1] - phone[0];
            // Height-limited slots show a bigger phone; the default slot's is at least this wide.
            let least = if slot == DEFAULT_SLOT { 220.0 } else { 150.0 };
            assert!(wide >= least, "{what}: the phone's screen is {wide} px wide");
        }
    }
}
