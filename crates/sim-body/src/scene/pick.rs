//! Picking the drawn screen (#1220): which pixel of which device a point of the 3D slot lands on.
//! The desktop casts its pointer through it, and the API its `scene_locate` and `scene_tap` (#156).
//!
//! The pointer is a ray from the eye through the slot's point, cast at the very triangles the
//! compositor draws (each body's mesh under the models it was drawn with this frame), so a tilted,
//! flipped, spun or half-folded body needs no case of its own: the live screen's triangles that
//! the ray reaches first give the point's UV on the screen face (a triangle's vertex UVs
//! interpolated by the ray's barycentric position, which is perspective-correct because it is
//! taken in 3D, not in the projected quad), and the roll the shader applies ([`super::frame::frame_uv`])
//! turns that into the upright frame's UV, which times the device's size is its pixel.
//!
//! A screen seen from behind or edge on isn't hit, and neither is one under another part of the
//! body: the other panel of a half-folded device, a bezel in front of an edge-on screen. A drag
//! that leaves the screen keeps going on the plane of the face it began on, clamped to its edges
//! ([`Pick::on_face`]), the way the flat view's bezel pulls a press onto the screen's edge.
//!
//! Pure: everything here is the solved camera and the drawn models, with no window or GPU.

use std::sync::Arc;

use crate::body::{Display, Face, Mesh, Part, Role};
use crate::hinge::rigid_inverse;

use super::camera::{self, Mat4};

/// How far in front of the screen another part must be to hide it, mm: the cover glass shares
/// the screen's plane at its edge.
const HIDES: f32 = 0.02;
/// The least a ray's direction may point into a screen face (the cosine of the angle to its
/// normal): a screen seen edge on maps a pixel to a long sliver and isn't pressed.
const FACING: f32 = 0.05;

/// Which screen a press is for: the device's own, or the companion head unit's (#506).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Device,
    Companion,
}

/// One body as drawn this frame.
pub struct Solid {
    pub target: Target,
    mesh: Arc<Mesh>,
    /// Each panel's model, and its way back from the world.
    models: [Mat4; 2],
    inverse: [Mat4; 2],
    /// The screen shown: its display, and its edges in the body's frame as `Screen::rect`
    /// (left, right, bottom, top), and the face it is on.
    live: Display,
    rect: [f32; 4],
    face: Face,
    /// Quarter turns the body is rolled by ([`super::frame::Placement::quarters`]).
    quarters: u32,
}

impl Solid {
    pub fn new(target: Target, mesh: Arc<Mesh>, models: [Mat4; 2], live: Display, rect: [f32; 4], face: Face, quarters: u32) -> Solid {
        Solid { target, mesh, models, inverse: models.map(|m| rigid_inverse(&m)), live, rect, face, quarters }
    }

    /// `ray` in the frame of `panel`'s parts.
    fn local(&self, ray: &Ray, panel: usize) -> Ray {
        let m = &self.inverse[panel.min(1)];
        Ray { origin: camera::apply(m, ray.origin), dir: camera::turn(m, ray.dir) }
    }

    /// Whether `part`, whose box is `bounds`, stands on `ray` nearer than `t`.
    fn meets(&self, ray: &Ray, part: &Part, bounds: &[[f32; 3]; 2], t: f32) -> bool {
        let local = self.local(ray, part.panel);
        crosses_box(&local, bounds, t)
            && self.mesh.part_indices(part).as_chunks::<3>().0.iter().any(|tri| {
                let v = tri.map(|i| self.mesh.positions[i as usize]);
                triangle(&local, v).is_some_and(|(hit, _)| hit < t)
            })
    }

    /// The upright frame's UV of the screen-face UV `uv` (the mesh's, mirrored for a back face
    /// already).
    fn frame(&self, uv: [f32; 2]) -> [f32; 2] {
        super::frame::frame_uv(uv, self.quarters)
    }
}

/// A part that may stand before a screen, and its box.
struct Cover<'a> {
    solid: &'a Solid,
    part: &'a Part,
    bounds: [[f32; 3]; 2],
}

/// A ray in some frame; `dir` is a unit vector.
#[derive(Clone, Copy, Debug)]
pub struct Ray {
    pub origin: [f32; 3],
    pub dir: [f32; 3],
}

/// The face of a screen a press began on: its body and panel, and the face's plane (local z).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Surface {
    solid: usize,
    panel: usize,
    z: f32,
}

/// Where a point of the slot lands on a screen.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Hit {
    pub target: Target,
    /// The point in the upright frame: (0, 0) its top-left, (1, 1) its bottom-right.
    pub uv: [f32; 2],
    pub face: Surface,
}

/// One frame's scene to cast pointer rays into.
pub struct Pick {
    /// The world to clip space, and back.
    view_proj: Mat4,
    inverse: Mat4,
    /// The slot, in the points the pointer is in.
    size: (f32, f32),
    solids: Vec<Solid>,
}

impl Pick {
    /// The scene seen through `view_proj` in a slot of `size` points; none when the matrix
    /// can't be undone.
    pub fn new(view_proj: &Mat4, size: (f32, f32), solids: Vec<Solid>) -> Option<Pick> {
        Some(Pick { view_proj: *view_proj, inverse: camera::invert(view_proj)?, size, solids })
    }

    /// The ray through slot point `[x, y]` (points from the slot's top-left).
    pub fn ray(&self, [x, y]: [f32; 2]) -> Ray {
        let ndc = [x / self.size.0.max(1.0) * 2.0 - 1.0, 1.0 - y / self.size.1.max(1.0) * 2.0];
        let near = camera::apply(&self.inverse, [ndc[0], ndc[1], 0.0]);
        let far = camera::apply(&self.inverse, [ndc[0], ndc[1], 1.0]);
        Ray { origin: near, dir: unit(sub(far, near)) }
    }

    /// The screen the pointer at slot point `p` is over: the nearest live-screen triangle the
    /// ray enters from the front, and nothing else in front of it.
    pub fn at(&self, p: [f32; 2]) -> Option<Hit> {
        let ray = self.ray(p);
        let mut best: Option<(f32, usize, usize, [f32; 2], f32)> = None;
        for (si, solid) in self.solids.iter().enumerate() {
            let mesh = &*solid.mesh;
            for part in mesh.parts.iter().filter(|part| part.role == Role::Screen(solid.live)) {
                let local = solid.local(&ray, part.panel);
                for tri in mesh.part_indices(part).as_chunks::<3>().0 {
                    let v = tri.map(|i| i as usize);
                    let Some((t, b)) = triangle(&local, v.map(|i| mesh.positions[i])) else { continue };
                    if best.is_some_and(|(nearest, ..)| nearest <= t) {
                        continue;
                    }
                    // The face's own side only, and not edge on.
                    let n = mesh.normals[v[0]];
                    if -dot(n, local.dir) < FACING {
                        continue;
                    }
                    let uv = [0, 1].map(|k| (1.0 - b[0] - b[1]) * mesh.uvs[v[0]][k] + b[0] * mesh.uvs[v[1]][k] + b[1] * mesh.uvs[v[2]][k]);
                    best = Some((t, si, part.panel, uv, mesh.positions[v[0]][2]));
                }
            }
        }
        let (t, si, panel, uv, z) = best?;
        if self.hidden(&ray, t - HIDES) {
            return None;
        }
        let solid = &self.solids[si];
        Some(Hit { target: solid.target, uv: solid.frame(uv), face: Surface { solid: si, panel, z } })
    }

    /// The slot points at which `target`'s screen shows places `uvs` of its upright frame: the way back from
    /// [`Pick::at`]. None beside the screen, and where the place is turned away or hidden.
    pub fn places(&self, target: Target, uvs: &[[f32; 2]]) -> Vec<Option<[f32; 2]>> {
        let Some(solid) = self.solids.iter().find(|s| s.target == target) else { return vec![None; uvs.len()] };
        let screens = solid.mesh.parts.iter().filter(|part| part.role == Role::Screen(solid.live));
        let screens: Vec<(&Part, Vec<Cover>)> = screens.map(|part| (part, self.covers(solid, part))).collect();
        uvs.iter().map(|uv| self.place(solid, &screens, *uv)).collect()
    }

    fn place(&self, solid: &Solid, screens: &[(&Part, Vec<Cover>)], uv: [f32; 2]) -> Option<[f32; 2]> {
        let mesh = &*solid.mesh;
        // The roll undone is the rest of a whole turn.
        let [u, v] = super::frame::frame_uv(uv, 4 - solid.quarters % 4);
        let (on, normal, covers) = screens.iter().find_map(|(part, covers)| {
            mesh.part_indices(part).as_chunks::<3>().0.iter().find_map(|tri| {
                let [a, b, c] = tri.map(|i| i as usize);
                let [ua, ub, uc] = [a, b, c].map(|i| mesh.uvs[i]);
                let (e1, e2, e) = ([ub[0] - ua[0], ub[1] - ua[1]], [uc[0] - ua[0], uc[1] - ua[1]], [u - ua[0], v - ua[1]]);
                let det = e1[0] * e2[1] - e1[1] * e2[0];
                let (s, t) = ((e[0] * e2[1] - e[1] * e2[0]) / det, (e1[0] * e[1] - e1[1] * e[0]) / det);
                // Not so either for a triangle without an area, whose weights aren't numbers.
                (s >= 0.0 && t >= 0.0 && s + t <= 1.0).then(|| {
                    let [pa, pb, pc] = [a, b, c].map(|i| mesh.positions[i]);
                    let p = std::array::from_fn(|k| (1.0 - s - t) * pa[k] + s * pb[k] + t * pc[k]);
                    let model = &solid.models[part.panel.min(1)];
                    (camera::apply(model, p), camera::turn(model, mesh.normals[a]), covers)
                })
            })
        })?;
        let [x, y, _] = camera::apply(&self.view_proj, on);
        let p = [(x + 1.0) / 2.0 * self.size.0, (1.0 - y) / 2.0 * self.size.1];
        let ray = self.ray(p);
        // The face's own side only, and not edge on.
        if -dot(normal, ray.dir) < FACING {
            return None;
        }
        let reach = dot(sub(on, ray.origin), ray.dir) - HIDES;
        (!covers.iter().any(|c| c.solid.meets(&ray, c.part, &c.bounds, reach))).then_some(p)
    }

    /// The parts that may hide some of `screen`, a part of `solid`, from some side.
    fn covers<'a>(&'a self, solid: &'a Solid, screen: &Part) -> Vec<Cover<'a>> {
        let first = solid.mesh.part_indices(screen).first().map_or(0, |i| *i as usize);
        let (Some(on), Some(normal)) = (solid.mesh.positions.get(first), solid.mesh.normals.get(first)) else { return Vec::new() };
        let plane = dot(*on, *normal);
        let mut all = Vec::new();
        for s in &self.solids {
            let same = std::ptr::eq(s, solid);
            // A foldable is there once for each of its displays.
            if !same && Arc::ptr_eq(&s.mesh, &solid.mesh) && s.models == solid.models {
                continue;
            }
            for part in s.mesh.parts.iter().filter(|part| part.role != Role::Cutout) {
                let bounds = bounds(s.mesh.part_positions(part));
                // On the screen's own panel only what stands out past the glass: nothing of most phones.
                let out = |k: usize| (bounds[0][k] * normal[k]).max(bounds[1][k] * normal[k]);
                if !same || part.panel.min(1) != screen.panel.min(1) || out(0) + out(1) + out(2) > plane + HIDES {
                    all.push(Cover { solid: s, part, bounds });
                }
            }
        }
        all
    }

    /// Whether any part of any body but a live screen (and the cutouts drawn on it) stands on
    /// `ray` nearer than `t`.
    fn hidden(&self, ray: &Ray, t: f32) -> bool {
        self.solids.iter().any(|solid| {
            let mesh = &*solid.mesh;
            let mut parts = mesh.parts.iter().filter(|part| part.role != Role::Screen(solid.live) && part.role != Role::Cutout);
            parts.any(|part| solid.meets(ray, part, &bounds(mesh.part_positions(part)), t))
        })
    }

    /// The UV in the upright frame of slot point `p` on the plane of `face`, clamped to the
    /// screen's edges: where a drag that began on the face is when the pointer has left it. None
    /// when the ray never reaches the plane.
    pub fn on_face(&self, face: Surface, p: [f32; 2]) -> Option<[f32; 2]> {
        let solid = self.solids.get(face.solid)?;
        let local = solid.local(&self.ray(p), face.panel);
        if local.dir[2].abs() < 1e-4 {
            return None;
        }
        let s = (face.z - local.origin[2]) / local.dir[2];
        if s < 0.0 {
            return None;
        }
        let [l, r, bottom, top] = solid.rect;
        let (x, y) = (local.origin[0] + s * local.dir[0], local.origin[1] + s * local.dir[1]);
        let u = ((x - l) / (r - l)).clamp(0.0, 1.0);
        let uv = [if solid.face == Face::Front { u } else { 1.0 - u }, ((top - y) / (top - bottom)).clamp(0.0, 1.0)];
        Some(solid.frame(uv))
    }
}

/// Where `ray` meets triangle `v` ahead of its origin: the distance along the ray and the
/// barycentric weights of the second and third vertices (Möller–Trumbore, both sides).
fn triangle(ray: &Ray, v: [[f32; 3]; 3]) -> Option<(f32, [f32; 2])> {
    let (e1, e2) = (sub(v[1], v[0]), sub(v[2], v[0]));
    let p = cross(ray.dir, e2);
    let det = dot(e1, p);
    if det.abs() < 1e-9 {
        return None;
    }
    let inv = 1.0 / det;
    let s = sub(ray.origin, v[0]);
    let u = dot(s, p) * inv;
    if !(0.0..=1.0).contains(&u) {
        return None;
    }
    let q = cross(s, e1);
    let w = dot(ray.dir, q) * inv;
    if w < 0.0 || u + w > 1.0 {
        return None;
    }
    let t = dot(e2, q) * inv;
    (t > 0.0).then_some((t, [u, w]))
}

/// The least and the greatest corner of the box of `points`.
fn bounds(points: &[[f32; 3]]) -> [[f32; 3]; 2] {
    let (mut lo, mut hi) = ([f32::MAX; 3], [f32::MIN; 3]);
    for p in points {
        for k in 0..3 {
            lo[k] = lo[k].min(p[k]);
            hi[k] = hi[k].max(p[k]);
        }
    }
    [lo, hi]
}

/// Whether `ray` could meet the box from `lo` to `hi` within `reach`: the slab test, a part's quick
/// out before its triangles.
fn crosses_box(ray: &Ray, [lo, hi]: &[[f32; 3]; 2], reach: f32) -> bool {
    let (mut near, mut far) = (0.0f32, reach);
    for k in 0..3 {
        if ray.dir[k].abs() < 1e-9 {
            if ray.origin[k] < lo[k] || ray.origin[k] > hi[k] {
                return false;
            }
            continue;
        }
        let (a, b) = ((lo[k] - ray.origin[k]) / ray.dir[k], (hi[k] - ray.origin[k]) / ray.dir[k]);
        near = near.max(a.min(b));
        far = far.min(a.max(b));
    }
    near <= far
}

fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    std::array::from_fn(|k| a[k] - b[k])
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

fn unit(a: [f32; 3]) -> [f32; 3] {
    let n = dot(a, a).sqrt().max(f32::MIN_POSITIVE);
    a.map(|v| v / n)
}

/// A press at slot point `p`'s device pixel on a screen of `size` pixels: the UV times the size,
/// kept on the screen's last pixel.
pub fn pixel([u, v]: [f32; 2], (w, h): (u32, u32)) -> (f32, f32) {
    let along = |c: f32, px: u32| (c * px as f32).clamp(0.0, px.saturating_sub(1) as f32);
    (along(u, w), along(v, h))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::camera::{Camera, Framing, IDENTITY};

    const SLOT: (f32, f32) = (600.0, 800.0);
    /// The test screen: 100 x 200 mm centered on the origin, its face at z = 0.
    const RECT: [f32; 4] = [-50.0, 50.0, -100.0, 100.0];

    /// A quad of `role` at `z` over `rect` (two triangles, normals toward +z, UVs as the body's
    /// screen faces have them: u runs left to right, v top to bottom), appended to `mesh`.
    fn quad(mesh: &mut Mesh, role: Role, rect: [f32; 4], z: f32, normal: f32) {
        let [l, r, b, t] = rect;
        let at = mesh.positions.len() as u32;
        let (first, vertex_first) = (mesh.indices.len() as u32, at);
        for [x, y] in [[l, t], [r, t], [r, b], [l, b]] {
            mesh.positions.push([x, y, z]);
            mesh.normals.push([0.0, 0.0, normal]);
            mesh.uvs.push([(x - RECT[0]) / (RECT[1] - RECT[0]), (RECT[3] - y) / (RECT[3] - RECT[2])]);
        }
        mesh.indices.extend([0, 1, 2, 0, 2, 3].map(|i| at + i));
        mesh.parts.push(Part { role, panel: 0, first, count: 6, vertex_first, vertex_count: 4 });
    }

    fn screen_mesh() -> Mesh {
        let mut mesh = Mesh::default();
        quad(&mut mesh, Role::Screen(Display::Main), RECT, 0.0, 1.0);
        mesh
    }

    /// The scene seen from `yaw` and `pitch` degrees: its pick and the matrix that draws it.
    fn scene(mesh: Mesh, face: Face, quarters: u32, yaw: f32, pitch: f32) -> (Pick, Mat4) {
        let camera = Camera { yaw: yaw.to_radians(), pitch: pitch.to_radians(), ..Camera::default() };
        let framing = Framing { center: [0.0; 3], half: [50.0, 100.0, 5.0], screen: [0.0; 3], screen_h: 200.0, flat: [0.0, 0.0, 400.0] };
        let (view_proj, _) = camera.solve_in(&framing, SLOT, false);
        let solid = Solid::new(Target::Device, Arc::new(mesh), [IDENTITY; 2], Display::Main, RECT, face, quarters);
        (Pick::new(&view_proj, SLOT, vec![solid]).expect("an invertible view"), view_proj)
    }

    /// Where the body point (x, y, 0) is drawn.
    fn drawn(view_proj: &Mat4, x: f32, y: f32) -> [f32; 2] {
        let [cx, cy, _] = camera::apply(view_proj, [x, y, 0.0]);
        [(cx + 1.0) / 2.0 * SLOT.0, (1.0 - cy) / 2.0 * SLOT.1]
    }

    fn near(a: [f32; 2], b: [f32; 2], tol: f32) -> bool {
        (a[0] - b[0]).abs() < tol && (a[1] - b[1]).abs() < tol
    }

    #[test]
    fn the_corners_and_the_center_map_exactly_face_on() {
        let (pick, vp) = scene(screen_mesh(), Face::Front, 0, 0.0, 0.0);
        let eps = 0.01;
        for ([x, y], want) in [
            ([-50.0 + eps, 100.0 - eps], [0.0, 0.0]),
            ([50.0 - eps, 100.0 - eps], [1.0, 0.0]),
            ([50.0 - eps, -100.0 + eps], [1.0, 1.0]),
            ([-50.0 + eps, -100.0 + eps], [0.0, 1.0]),
            ([0.0, 0.0], [0.5, 0.5]),
        ] {
            let hit = pick.at(drawn(&vp, x, y)).expect("on the screen");
            assert!(near(hit.uv, want, 1e-3), "{x},{y}: {:?} vs {want:?}", hit.uv);
        }
    }

    #[test]
    fn a_tilted_screen_maps_through_the_perspective_within_a_pixel() {
        // Perspective foreshortens the far side: a bilinear guess on the projected quad is off by
        // far more than a device pixel (2622 rows) at these angles.
        for (yaw, pitch) in [(30.0, 30.0), (45.0, 45.0), (60.0, 60.0), (-45.0, 30.0), (60.0, -30.0)] {
            let (pick, vp) = scene(screen_mesh(), Face::Front, 0, yaw, pitch);
            for u in [0.05, 0.3, 0.5, 0.9] {
                for v in [0.04, 0.4, 0.5, 0.96] {
                    let (x, y) = (RECT[0] + u * 100.0, RECT[3] - v * 200.0);
                    let hit = pick.at(drawn(&vp, x, y)).unwrap_or_else(|| panic!("{yaw}/{pitch}: ({u}, {v}) is on the screen"));
                    // One device pixel of a 1206 x 2622 screen.
                    assert!(near(hit.uv, [u, v], 1.0 / 2622.0), "{yaw}/{pitch}: ({u}, {v}) came back as {:?}", hit.uv);
                }
            }
        }
    }

    #[test]
    fn a_spun_body_maps_through_its_roll() {
        for quarters in 0..4 {
            let (pick, vp) = scene(screen_mesh(), Face::Front, quarters, 20.0, 10.0);
            let (x, y) = (RECT[0] + 0.25 * 100.0, RECT[3] - 0.1 * 200.0);
            let hit = pick.at(drawn(&vp, x, y)).expect("on the screen");
            assert!(near(hit.uv, crate::scene::frame::frame_uv([0.25, 0.1], quarters), 1e-4), "{quarters}: {:?}", hit.uv);
        }
    }

    /// Every way a body may be rolled and seen, `place` leads to where `at` finds the place again.
    #[test]
    fn a_place_on_the_screen_is_found_in_the_slot_and_back() {
        for (quarters, yaw, pitch) in [(0, 0.0, 0.0), (1, 30.0, 20.0), (2, -45.0, 10.0), (3, 60.0, -30.0)] {
            let (pick, _) = scene(screen_mesh(), Face::Front, quarters, yaw, pitch);
            for uv in [[0.05, 0.04], [0.5, 0.5], [0.3, 0.9], [0.95, 0.2]] {
                let p = pick.places(Target::Device, &[uv])[0].unwrap_or_else(|| panic!("{quarters} {yaw}/{pitch}: {uv:?} is in sight"));
                assert!(near(pick.at(p).expect("on the screen").uv, uv, 1e-3), "{quarters} {yaw}/{pitch}: {uv:?}");
            }
            assert_eq!(pick.places(Target::Device, &[[1.1, 0.5]])[0], None, "beside it");
            assert_eq!(pick.places(Target::Companion, &[[0.5, 0.5]])[0], None, "there is no such screen");
        }
        let (pick, _) = scene(screen_mesh(), Face::Front, 0, 180.0, 0.0);
        assert_eq!(pick.places(Target::Device, &[[0.5, 0.5]])[0], None, "turned away");
        let mut mesh = screen_mesh();
        quad(&mut mesh, Role::Shell, [0.0, 50.0, -100.0, 100.0], 6.0, 1.0);
        let (pick, _) = scene(mesh, Face::Front, 0, 0.0, 0.0);
        assert!(pick.places(Target::Device, &[[0.2, 0.5]])[0].is_some());
        assert_eq!(pick.places(Target::Device, &[[0.8, 0.5]])[0], None, "under another part");
    }

    /// On real bodies from many sides, folded too: what `at` finds is in sight where `at` found it, and the other way round.
    #[test]
    fn places_and_points_agree_on_a_folded_body() {
        use crate::body::{self, Detail};
        use crate::scene::frame;
        for (id, display, px) in [
            ("iPhone-Duo", Display::Inner, (480, 336)),
            ("iPhone-Duo", Display::Outer, (328, 480)),
            ("pixel_fold", Display::Inner, (480, 400)),
            ("iPhone-17", Display::Main, (300, 650)),
        ] {
            let body = body::get(id).expect("a body");
            let mesh = body::cached_mesh_at(&body, Detail::Low);
            let live = frame::place_on(&body, display, px).expect("its screen");
            let screen = body.screen(display).expect("its screen");
            let (mut seen, mut unseen) = (0, 0);
            for hinge in [60.0, 110.0, 180.0] {
                for yaw in [-150.0f32, -60.0, -20.0, 0.0, 50.0, 100.0, 180.0] {
                    let camera = Camera { yaw: yaw.to_radians(), pitch: 0.3, ..Camera::default() };
                    let subject = frame::Subject { body: &body, mesh: &mesh, placement: live, hinge };
                    let shot = frame::solve_staged(&subject, &camera, camera::Turn::default(), SLOT, 0.6);
                    let solid = Solid::new(Target::Device, mesh.clone(), shot.models, display, screen.rect(), screen.face, live.quarters);
                    let pick = Pick::new(&shot.view_proj, SLOT, vec![solid]).expect("a pick");
                    let uvs: Vec<[f32; 2]> = (0..200).map(|i| [(i % 20) as f32 / 20.0 + 0.021, (i / 20) as f32 / 10.0 + 0.043]).collect();
                    for (uv, p) in uvs.iter().zip(pick.places(Target::Device, &uvs)) {
                        let what = format!("{id} {display:?} {hinge} {yaw} {uv:?}");
                        match p {
                            Some(p) => assert!(pick.at(p).is_some_and(|hit| near(hit.uv, *uv, 5e-3)), "{what}: {p:?}"),
                            None => unseen += 1,
                        }
                    }
                    for i in 0..300 {
                        let p = [(i % 20) as f32 * 30.0 + 7.0, (i / 20) as f32 * 53.0 + 11.0];
                        let Some(hit) = pick.at(p) else { continue };
                        seen += 1;
                        // A place at the very rim of a part may fall on either side of it.
                        let back = [[0.0, 0.0], [2e-3, 0.0], [-2e-3, 0.0], [0.0, 2e-3], [0.0, -2e-3]]
                            .map(|d| [hit.uv[0] + d[0], hit.uv[1] + d[1]]);
                        let found = pick.places(Target::Device, &back);
                        assert!(found.into_iter().flatten().any(|q| near(q, p, 4.0)), "{id} {display:?} {hinge} {yaw}: {p:?} {hit:?}");
                    }
                }
            }
            assert!(seen > 100 && unseen > 100, "{id} {display:?}: {seen} in sight, {unseen} not");
        }
    }

    #[test]
    fn a_screen_seen_from_behind_or_edge_on_is_not_there() {
        let (pick, vp) = scene(screen_mesh(), Face::Front, 0, 180.0, 0.0);
        assert!(pick.at(drawn(&vp, 0.0, 0.0)).is_none(), "its back faces the camera");
        let (pick, vp) = scene(screen_mesh(), Face::Front, 0, 90.0, 0.0);
        assert!(pick.at(drawn(&vp, 0.0, 0.0)).is_none(), "edge on");
        let (pick, vp) = scene(screen_mesh(), Face::Front, 0, 89.0, 0.0);
        assert!(pick.at(drawn(&vp, 0.0, 0.0)).is_none(), "nearly edge on");
        let (pick, vp) = scene(screen_mesh(), Face::Front, 0, 75.0, 0.0);
        assert!(pick.at(drawn(&vp, 0.0, 0.0)).is_some(), "a steep view still presses");
        // A back-face screen is hit from behind, its u mirrored the way its face is (the mesh's UVs are).
        let mut mesh = Mesh::default();
        quad(&mut mesh, Role::Screen(Display::Main), RECT, 0.0, -1.0);
        mesh.uvs.iter_mut().for_each(|uv| uv[0] = 1.0 - uv[0]);
        let (pick, vp) = scene(mesh, Face::Back, 0, 180.0, 0.0);
        let hit = pick.at(drawn(&vp, -50.0 + 25.0, 0.0)).expect("seen from behind");
        assert!(near(hit.uv, [0.75, 0.5], 1e-3), "{:?}", hit.uv);
    }

    #[test]
    fn a_part_in_front_of_the_screen_hides_it() {
        let mut mesh = screen_mesh();
        // A slab across the screen's right half, 6 mm up: what an edge-on view looks over.
        quad(&mut mesh, Role::Shell, [0.0, 50.0, -100.0, 100.0], 6.0, 1.0);
        let (pick, vp) = scene(mesh, Face::Front, 0, 0.0, 0.0);
        assert!(pick.at(drawn(&vp, -25.0, 0.0)).is_some(), "the left half is open");
        assert!(pick.at(drawn(&vp, 25.0, 0.0)).is_none(), "the right half is covered");
        // Behind the screen it hides nothing, and a cutout drawn on it is part of it.
        let mut mesh = screen_mesh();
        quad(&mut mesh, Role::Shell, RECT, -6.0, 1.0);
        quad(&mut mesh, Role::Cutout, [-10.0, 10.0, 80.0, 100.0], 0.05, 1.0);
        let (pick, vp) = scene(mesh, Face::Front, 0, 0.0, 0.0);
        assert!(pick.at(drawn(&vp, 0.0, 90.0)).is_some());
        assert!(pick.at(drawn(&vp, 0.0, 0.0)).is_some());
    }

    #[test]
    fn a_pointer_off_the_screen_goes_on_its_plane_clamped_to_its_edges() {
        let (pick, vp) = scene(screen_mesh(), Face::Front, 0, 30.0, 20.0);
        let hit = pick.at(drawn(&vp, 0.0, 0.0)).expect("on the screen");
        // Beyond the right edge and above the top, and well inside it.
        assert_eq!(pick.on_face(hit.face, drawn(&vp, 80.0, 150.0)), Some([1.0, 0.0]));
        assert_eq!(pick.on_face(hit.face, drawn(&vp, -80.0, -150.0)), Some([0.0, 1.0]));
        let inside = pick.on_face(hit.face, drawn(&vp, 25.0, 50.0)).expect("on the plane");
        assert!(near(inside, [0.75, 0.25], 1e-4), "{inside:?}");
    }

    #[test]
    fn a_pixel_is_the_uv_times_the_size_and_stays_on_the_screen() {
        assert_eq!(pixel([0.5, 0.25], (400, 800)), (200.0, 200.0));
        assert_eq!(pixel([0.0, 0.0], (400, 800)), (0.0, 0.0));
        assert_eq!(pixel([1.0, 1.0], (400, 800)), (399.0, 799.0), "the last pixel, not one past it");
    }
}
