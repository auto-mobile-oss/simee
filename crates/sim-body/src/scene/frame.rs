//! One device's body in the 3D view's scene (#156), framed for a slot: which screen shows the
//! frame and how the body lies so it reads upright ([`place`]), which panel of a foldable holds
//! still ([`fixed_panel`]), whether the camera looks from behind ([`facing_back`]), where the
//! stage lays the flat screen ([`stage`]) and the camera solved against all of it ([`solve`]).
//!
//! The desktop's 3D view draws with these (`desktop/src/scene`, `player/scene`), and the API describes and renders
//! a device's scene with them (`scene_describe`, `scene_render`), so a client's projection is the
//! window's for a body alone in a slot of the same size. Pure: a body, its mesh and numbers.

use super::camera::{self, Camera, FOVY, Framing, Mat4, Turn};
use crate::body::{Body, Bounds, Display, Face, HingeAxis, Mesh, Role};
use crate::hinge::rigid_inverse;
use sim_core::rotation::Rotation;

/// Which screen of the body shows the frame, and how the body lies so it reads upright.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placement {
    pub display: Display,
    pub face: Face,
    /// Quarter turns clockwise, as the screen is seen, that the body is rolled by: the frame's
    /// rows run along the screen's rows after this turn.
    pub quarters: u32,
    /// The hinge's angle, degrees (180 flat).
    pub hinge: f32,
}

/// How far apart two aspect ratios can be and still be one screen (Android streams frames
/// scaled to a width, and rounds).
const ASPECT_SLACK: f32 = 0.04;

fn aspect((w, h): (u32, u32)) -> f32 {
    w as f32 / h.max(1) as f32
}

fn same_shape(a: (u32, u32), b: (u32, u32)) -> bool {
    (aspect(a) / aspect(b) - 1.0).abs() < ASPECT_SLACK
}

/// Places a frame shown upright at `shown` pixels, whose panel lies turned `turn` (clockwise,
/// as the flat view turns it to show it upright), on `body`: on the screen of that shape (the
/// outer screen of a folded foldable, its inner one unfolded), the body rolled with the panel.
/// A screen stored the other way round from its frame (the iPhone Duo's inner screen) takes the
/// frame a quarter turn clockwise, as `crate::body::Screen` documents: the body rolls a quarter
/// counter-clockwise so the frame reads upright. A frame no screen matches goes on the first front screen.
/// The hinge is closed when the frame is a foldable's outer screen (emu streams only that one
/// folded) and flat otherwise: where the desktop's hinge track rests.
pub fn place(body: &Body, shown: (u32, u32), turn: Rotation) -> Option<Placement> {
    let panel = if turn.is_sideways() { (shown.1, shown.0) } else { shown };
    let at = |s: &crate::body::Screen, extra: u32| Placement {
        display: s.display,
        face: s.face,
        quarters: (turn.quarters() + extra) % 4,
        hinge: rest(body, s.display),
    };
    let front_first = || body.screens.iter().filter(|s| s.face == Face::Front).chain(body.screens.iter().filter(|s| s.face == Face::Back));
    // The screen of exactly that size first (two screens can be close in shape: the iPhone Duo's),
    // then one of that shape (a stream scaled to a width).
    let fits = |px: (u32, u32), exact: bool| if exact { px == panel } else { same_shape(px, panel) };
    for (exact, extra) in [(true, 0), (true, 3), (false, 0), (false, 3)] {
        let turned = |s: &&crate::body::Screen| if extra == 0 { s.px } else { (s.px.1, s.px.0) };
        if let Some(s) = front_first().find(|s| fits(turned(s), exact)) {
            return Some(at(s, extra));
        }
    }
    body.screens.iter().find(|s| s.face == Face::Front).map(|s| at(s, 0))
}

/// Places a frame of `shown` pixels, upright, on the screen `display` of `body`, whatever the
/// frame's scale: a recording says which display a picture is of, where [`place`] tells it by the
/// shape. The body rolls a quarter counter-clockwise, as there, when the frame lies across the
/// screen. None when `body` has no such screen.
pub fn place_on(body: &Body, display: Display, shown: (u32, u32)) -> Option<Placement> {
    let screen = body.screen(display)?;
    // How far the shapes are apart, the same for twice as wide and half as wide.
    let apart = |px: (u32, u32)| (aspect(shown).max(1e-6) / aspect(px)).ln().abs();
    let across = apart((screen.px.1, screen.px.0)) < apart(screen.px);
    Some(Placement { display, face: screen.face, quarters: if across { 3 } else { 0 }, hinge: rest(body, display) })
}

/// Where the hinge rests with `display` live: shut for a foldable's outer screen, else flat.
fn rest(body: &Body, display: Display) -> f32 {
    match (display, &body.fold) {
        (Display::Outer, Some(f)) => f.hinge.range.0,
        _ => HingeAxis::FLAT,
    }
}

/// The panel that holds still while the hinge turns: the one without the cover screen, so the
/// cover swings over it and faces the camera shut, with no flip of the view at any angle (the
/// iPhone Duo's camera half, a Pixel Fold's right half, a flip's lid); panel 0 with no cover.
pub fn fixed_panel(b: &Body) -> usize {
    match (&b.fold, b.screen(Display::Outer)) {
        (Some(_), Some(cover)) => 1 - b.panel_at(cover.center).min(1),
        _ => 0,
    }
}

/// Whether the screen `placement` shows faces -z with the hinge where it puts it: its face's
/// normal turned by its panel's transform (the panel that swings, [`fixed_panel`]).
pub fn facing_back(body: &Body, placement: &Placement) -> bool {
    let Some(screen) = body.screen(placement.display) else { return false };
    let z = if screen.face == Face::Front { 1.0 } else { -1.0 };
    let m = match &body.fold {
        Some(f) if body.panel_at(screen.center) != fixed_panel(body) => f.hinge.transform(placement.hinge),
        _ => return z < 0.0,
    };
    // The normal's z after the panel's turn: the third column's z, the same for the inverse turn
    // (a rotation's transpose keeps its diagonal).
    m[2][2] * z < 0.0
}

/// The body's roll about z for `placement`: clockwise as its screen is seen (from the back for a
/// back-face screen, `back`).
pub fn root(placement: &Placement, back: bool) -> Mat4 {
    let quarter = -std::f32::consts::FRAC_PI_2 * placement.quarters as f32;
    camera::rot_z(if back { -quarter } else { quarter })
}

/// A panel's transform under `root` with the hinge at `hinge` degrees: the panel the body's motion
/// holds still ([`fixed_panel`]) stays put, and the other turns about the hinge (panel 1 by the
/// hinge's transform, panel 0 by its inverse). A body that doesn't fold is `root` throughout.
pub fn panel_model(body: &Body, root: &Mat4, hinge: f32, panel: usize) -> Mat4 {
    let Some(f) = &body.fold else { return *root };
    match (panel, fixed_panel(body)) {
        (1, 0) => camera::mul(root, &f.hinge.transform(hinge)),
        (0, 1) => camera::mul(root, &rigid_inverse(&f.hinge.transform(hinge))),
        _ => *root,
    }
}

/// Both panels' transforms ([`panel_model`]).
pub fn models(body: &Body, root: &Mat4, hinge: f32) -> [Mat4; 2] {
    [0, 1].map(|panel| panel_model(body, root, hinge, panel))
}

/// The box the drawn body fills: every vertex under its panel's transform, each once (a panel's
/// skin is three parts on the same vertices: its band alone stands for them).
pub fn body_bounds(mesh: &Mesh, models: &[Mat4; 2]) -> Bounds {
    let points = mesh.parts.iter().filter(|p| !matches!(p.role, Role::Glass | Role::Back)).flat_map(move |part| {
        let m = models[part.panel.min(1)];
        mesh.part_positions(part).iter().map(move |&p| camera::apply(&m, p))
    });
    camera::bounds(points)
}

/// The box screen `display`'s face fills, under the panels' transforms.
pub fn screen_bounds(mesh: &Mesh, models: &[Mat4; 2], display: Display) -> Bounds {
    let live = Role::Screen(display);
    let points = mesh.parts.iter().filter(|p| p.role == live).flat_map(move |part| {
        let m = models[part.panel.min(1)];
        mesh.part_positions(part).iter().map(move |&p| camera::apply(&m, p))
    });
    camera::bounds(points)
}

/// One body to frame: its mesh, where the frame lies on it, and the angle its hinge is drawn at
/// (the placement's own for a body at rest).
#[derive(Clone, Copy)]
pub struct Subject<'a> {
    pub body: &'a Body,
    pub mesh: &'a Mesh,
    pub placement: Placement,
    pub hinge: f32,
}

impl Subject<'_> {
    /// Whether the camera looks from behind: the shown screen faces -z where it rests.
    pub fn back(&self) -> bool {
        facing_back(self.body, &self.placement)
    }

    fn root(&self) -> Mat4 {
        root(&self.placement, self.back())
    }

    /// The framed box: the body laid flat (a folded foldable is framed as the desktop frames it,
    /// unfolded, so a fold doesn't zoom the camera).
    fn framed(&self, root: &Mat4) -> Bounds {
        body_bounds(self.mesh, &models(self.body, root, HingeAxis::FLAT))
    }

    /// The live screen's box where it lies at rest (a cover screen over the closed body).
    fn screen_box(&self, root: &Mat4) -> Bounds {
        screen_bounds(self.mesh, &models(self.body, root, self.placement.hinge), self.placement.display)
    }
}

/// What a share of the screen each side adds, so float rounding between the stage's margin and the
/// camera's fit never backs face on off by a hair.
const BLEED_SLACK: f32 = 0.001;

/// How far the body reaches past its live screen, face on at 1:1, as shares of the screen's width
/// (left and right, the same: its widest) and height (up): `[left, right, up]`, what the stage
/// makes room for ([`stage`]). The box's face nearest the eye can stand in front of the screen's
/// plane, and perspective draws it larger: by as much as it can at 1:1, where the eye is nearest
/// (the screen filling the slot's height), so a margin made from this always holds the body.
pub fn bleed(s: &Subject) -> [f32; 3] {
    let root = s.root();
    let (center, half) = s.framed(&root);
    let (screen, face) = s.screen_box(&root);
    let toward = if s.back() { -1.0 } else { 1.0 };
    let ahead = (toward * (center[2] - screen[2]) + half[2]).max(0.0);
    let nearest = face[1] / (FOVY / 2.0).tan();
    let grow = nearest / (nearest - ahead).max(1e-3);
    // How far past the screen's edge the box reaches, as a share of the screen's size.
    let past = |k: usize, reach: f32| ((reach * grow - face[k]) / (2.0 * face[k].max(1e-3))).max(0.0) + BLEED_SLACK;
    let (left, right) = (screen[0] - (center[0] - half[0]), center[0] + half[0] - screen[0]);
    let up = past(1, (screen[1] - (center[1] - half[1])).max(center[1] + half[1] - screen[1]));
    let across = past(0, left.max(right));
    [across, across, up]
}

/// The share of the stage's width (or height) each side's margin takes so that a screen filling
/// the rest has `bleed` of its own width (height) of room beyond it: `bleed / (1 + 2 bleed)`.
/// Proportional, so it holds at any window size.
pub fn margin(bleed: f32) -> f32 {
    let bleed = if bleed.is_finite() { bleed.max(0.0) } else { 0.0 };
    bleed / (1.0 + 2.0 * bleed)
}

/// The largest rect of `aspect` (width over height, the area's own when it isn't a ratio) inside
/// `area` (`[x, y, w, h]`), centered.
pub fn fit([x, y, w, h]: [f32; 4], aspect: f32) -> [f32; 4] {
    let (w, h) = (w.max(1.0), h.max(1.0));
    let aspect = if aspect.is_finite() && aspect > 0.0 { aspect } else { w / h };
    let (sw, sh) = if w / h > aspect { (h * aspect, h) } else { (w, w / aspect) };
    [x + (w - sw) / 2.0, y + (h - sh) / 2.0, sw, sh]
}

/// Where the desktop's stage lays the flat screen in a slot of `size` for a body alone with no
/// bezel band: `[x, y, w, h]`, the largest rect of the frame's `aspect` inside the margins its
/// [`bleed`] needs. The camera frames that rect at 1:1 ([`Camera::one_to_one`]).
pub fn stage(s: &Subject, size: (f32, f32), aspect: f32) -> [f32; 4] {
    let [across, _, up] = bleed(s);
    let (pl, py) = (size.0 * margin(across), size.1 * margin(up));
    fit([pl, py, size.0 - 2.0 * pl, size.1 - 2.0 * py], aspect)
}

/// Where the body UV `uv` of the screen face falls in the upright frame, with the body rolled
/// `quarters` clockwise: what the desktop's shader does to sample the frame, and the pointer's
/// pick inverts to find the frame's pixel.
pub fn frame_uv([u, v]: [f32; 2], quarters: u32) -> [f32; 2] {
    match quarters % 4 {
        0 => [u, v],
        1 => [1.0 - v, u],
        2 => [1.0 - u, 1.0 - v],
        _ => [v, 1.0 - u],
    }
}

/// One frame of a body, solved for a slot.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shot {
    /// Projection times view: world mm to wgpu's clip space (depth 0..1).
    pub view_proj: Mat4,
    /// Where the camera is, world mm.
    pub eye: [f32; 3],
    /// Each panel's model, body mm to world, as drawn (roll, hinge and turn).
    pub models: [Mat4; 2],
    /// What the camera framed.
    pub framing: Framing,
    /// Whether the camera looks from behind (the shown screen faces -z).
    pub back: bool,
    /// Where the live screen's corners land in the slot (top-left, top-right, bottom-right,
    /// bottom-left as the frame reads upright; slot units, y down) where it rests, when it faces
    /// the eye and lies in front of it; `None` when it is turned away.
    pub screen: Option<[[f32; 2]; 4]>,
    /// Where the lens focuses, mm from the eye along the view.
    pub focus_mm: f32,
    /// The lens's pupil, mm wide: 0 for a pinhole.
    pub pupil_mm: f32,
}

/// The camera and turn for `s` in a slot of `size` (any unit) whose flat screen is `flat` (its
/// center off the slot's center, x right and y down, and its height, in the same unit): the
/// desktop's `Job::solve_in` for a body alone.
pub fn solve(s: &Subject, camera: &Camera, turn: Turn, size: (f32, f32), flat: [f32; 3]) -> Shot {
    solve_lens(s, camera, turn, size, flat, [0.0; 2])
}

/// [`solve`] seen from `sample` of the lens's pupil ([`Camera::solve_lens`]).
pub fn solve_lens(s: &Subject, camera: &Camera, turn: Turn, size: (f32, f32), flat: [f32; 3], sample: [f32; 2]) -> Shot {
    let back = s.back();
    let root = root(&s.placement, back);
    let (center, placed) = s.framed(&root);
    let (screen, screen_half) = s.screen_box(&root);
    let turned = turn.matrix(center);
    // The fit is the turned body's box: a spun phone lies across the slot and fits that way.
    let half = if turn == Turn::default() { placed } else { s.framed(&camera::mul(&turned, &root)).1 };
    let framing = Framing { center, half, screen: camera::apply(&turned, screen), screen_h: 2.0 * screen_half[1], flat };
    let camera::Solution { view_proj, eye, focus_mm, pupil_mm } = camera.solve_lens(&framing, size, back, sample);
    let models = models(s.body, &root, s.hinge).map(|m| camera::mul(&turned, &m));
    // The screen's corners on its face's plane, and whether that face looks at the eye.
    let normal = camera::turn(&turned, [0.0, 0.0, if back { -1.0 } else { 1.0 }]);
    let to_eye: [f32; 3] = std::array::from_fn(|k| eye[k] - framing.screen[k]);
    let facing = (0..3).map(|k| normal[k] * to_eye[k]).sum::<f32>() > 0.0;
    let (w, h) = size;
    let corners = [[-1.0, 1.0], [1.0, 1.0], [1.0, -1.0], [-1.0, -1.0]].map(|[sx, sy]: [f32; 2]| {
        let p = camera::apply(&turned, [screen[0] + sx * screen_half[0], screen[1] + sy * screen_half[1], screen[2]]);
        camera::apply(&view_proj, p)
    });
    let in_front = corners.iter().all(|c| (0.0..=1.0).contains(&c[2]));
    let screen = (facing && in_front).then(|| corners.map(|[x, y, _]| [(x + 1.0) / 2.0 * w, (1.0 - y) / 2.0 * h]));
    Shot { view_proj, eye, models, framing, back, screen, focus_mm, pupil_mm }
}

/// [`solve`] with the flat screen where [`stage`] lays it for a frame of `aspect`.
pub fn solve_staged(s: &Subject, camera: &Camera, turn: Turn, size: (f32, f32), aspect: f32) -> Shot {
    solve_staged_lens(s, camera, turn, size, aspect, [0.0; 2])
}

/// [`solve_staged`] seen from `sample` of the lens's pupil.
pub fn solve_staged_lens(s: &Subject, camera: &Camera, turn: Turn, size: (f32, f32), aspect: f32, sample: [f32; 2]) -> Shot {
    let [x, y, w, h] = stage(s, size, aspect);
    solve_lens(s, camera, turn, size, [x + w / 2.0 - size.0 / 2.0, y + h / 2.0 - size.1 / 2.0, h], sample)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::body;
    use crate::scene::View;

    fn subject(id: &str) -> (std::sync::Arc<Body>, std::sync::Arc<Mesh>, Placement) {
        let b = body::get(id).expect("a body");
        let m = body::cached_mesh_at(&b, body::Detail::Low);
        let screen = b.screen(Display::Main).expect("a main screen");
        let p = place(&b, screen.px, Rotation::Deg0).expect("placed");
        (b, m, p)
    }

    #[test]
    fn a_phone_is_placed_on_its_main_screen_and_rolled_with_its_panel() {
        let b = body::get("iPhone-17-Pro").expect("a body");
        let p = place(&b, (1206, 2622), Rotation::Deg0).expect("placed");
        assert_eq!((p.display, p.face, p.quarters, p.hinge), (Display::Main, Face::Front, 0, HingeAxis::FLAT));
        assert_eq!(place(&b, (2622, 1206), Rotation::Deg90).expect("placed").quarters, 1);
        assert!(!facing_back(&b, &p));
        assert_eq!(fixed_panel(&b), 0);
    }

    #[test]
    fn face_on_the_screen_fills_the_staged_rect_one_unit_per_unit() {
        let (b, m, p) = subject("iPhone-17-Pro");
        let s = Subject { body: &b, mesh: &m, placement: p, hinge: p.hinge };
        let size = (1280.0, 800.0);
        let aspect = 1206.0 / 2622.0;
        let [x, y, w, h] = stage(&s, size, aspect);
        assert!(x > 0.0 && y > 0.0 && (w / h - aspect).abs() < 1e-4, "{x} {y} {w} {h}");
        let shot = solve_staged(&s, &Camera::preset(View::Face), Turn::default(), size, aspect);
        let c = shot.screen.expect("face on, the screen faces the eye");
        // The screen's corners where the stage put the flat screen, to a fraction of a pixel.
        for (got, want) in c.iter().zip([[x, y], [x + w, y], [x + w, y + h], [x, y + h]]) {
            assert!((got[0] - want[0]).abs() < 0.5 && (got[1] - want[1]).abs() < 0.5, "{c:?} vs {:?}", [x, y, w, h]);
        }
    }

    #[test]
    fn the_back_view_and_a_flip_turn_the_screen_away_and_two_flips_bring_it_back() {
        let (b, m, p) = subject("pixel_9");
        let s = Subject { body: &b, mesh: &m, placement: p, hinge: p.hinge };
        let size = (1000.0, 1000.0);
        let front = solve_staged(&s, &Camera::preset(View::Front), Turn::default(), size, 0.45);
        assert!(front.screen.is_some() && !front.back);
        assert!(solve_staged(&s, &Camera::preset(View::Back), Turn::default(), size, 0.45).screen.is_none());
        let over = Turn::default().flip();
        assert!(solve_staged(&s, &Camera::preset(View::Front), over, size, 0.45).screen.is_none());
        assert!(solve_staged(&s, &Camera::preset(View::Back), over, size, 0.45).screen.is_some());
    }

    #[test]
    fn a_quarter_spin_lays_the_screen_across_the_slot() {
        let (b, m, p) = subject("pixel_9");
        let s = Subject { body: &b, mesh: &m, placement: p, hinge: p.hinge };
        let shot = solve_staged(&s, &Camera::preset(View::Front), Turn::default().spin_by(1), (1000.0, 1000.0), 0.45);
        let c = shot.screen.expect("still facing");
        // Clockwise a quarter: the frame's top edge (top-left to top-right) runs down the slot.
        assert!((c[1][1] - c[0][1]) > 100.0 && (c[1][0] - c[0][0]).abs() < 1.0, "{c:?}");
    }

    #[test]
    fn every_drawn_vertex_of_a_three_quarter_view_lands_in_the_slot() {
        for id in ["iPhone-17-Pro", "pixel_9", "pixel_9_pro_fold"] {
            let Some(b) = body::get(id) else { continue };
            let m = body::cached_mesh_at(&b, body::Detail::Low);
            let p = place(&b, b.screens[0].px, Rotation::Deg0).expect("placed");
            let s = Subject { body: &b, mesh: &m, placement: p, hinge: p.hinge };
            let shot = solve_staged(&s, &Camera::preset(View::ThreeQuarter), Turn::default(), (800.0, 600.0), 0.5);
            for part in &m.parts {
                for &v in m.part_positions(part) {
                    let [x, y, z] = camera::apply(&shot.view_proj, camera::apply(&shot.models[part.panel.min(1)], v));
                    assert!(x.abs() <= 1.0 && y.abs() <= 1.0 && (0.0..=1.0).contains(&z), "{id}: {v:?}");
                }
            }
        }
    }

    #[test]
    fn a_roll_turns_the_frame_uv_and_four_come_back() {
        assert_eq!(frame_uv([0.25, 0.75], 0), [0.25, 0.75]);
        assert_eq!(frame_uv([0.25, 0.75], 1), [0.25, 0.25]);
        assert_eq!(frame_uv([0.25, 0.75], 2), [0.75, 0.25]);
        assert_eq!(frame_uv([0.25, 0.75], 3), [0.75, 0.75]);
        assert_eq!(frame_uv([0.25, 0.75], 4), frame_uv([0.25, 0.75], 0));
    }

    #[test]
    fn stage_margins_hold_the_body_and_fit_keeps_the_aspect() {
        assert_eq!(margin(0.0), 0.0);
        assert!((margin(0.5) - 0.25).abs() < 1e-6);
        assert_eq!(margin(f32::NAN), 0.0);
        assert_eq!(fit([0.0, 0.0, 200.0, 100.0], 1.0), [50.0, 0.0, 100.0, 100.0]);
        assert_eq!(fit([0.0, 0.0, 100.0, 200.0], 1.0), [0.0, 50.0, 100.0, 100.0]);
        assert_eq!(fit([0.0, 0.0, 100.0, 50.0], f32::NAN), [0.0, 0.0, 100.0, 50.0]);
    }
}
