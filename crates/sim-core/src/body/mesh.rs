//! The procedural mesh for a [`Body`]: each panel a rounded box (the outline extruded through the
//! body's thickness, its front and back edges rounded over by the bevel), the screens set flush
//! into its faces with their own UVs, and the bump, buttons, crown and extra blocks
//! (`Body::extras`) as rounded boxes.
//!
//! A panel's skin is three parts, so the scene can shade each as what it is: the cover glass
//! round the front screen ([`Role::Glass`], and the front edge too where
//! [`super::Finish::glass_wraps`]), the band round the sides ([`Role::Shell`]) and the back
//! ([`Role::Back`]; cover glass again where a screen is set into it). A side key is a pill of the
//! band's metal in a dark recess ([`Role::Recess`]) cut where the band's outline really is at
//! that point, so it sits in a round case as it does in a flat side.
//!
//! One vertex and index buffer per body, split into [`Part`]s by role and panel so the scene picks
//! a material per part and draws a foldable's panel 1 with [`super::HingeAxis::transform`]. The
//! mesh is authored flat (unfolded), in the body's frame (millimeters, right-handed, origin at
//! the center), triangles wound counter-clockwise seen from outside. A panel's shell and the
//! screens set into it close up into one watertight, outward-facing surface.

use std::collections::HashMap;
use std::f32::consts::{FRAC_PI_2, TAU};
use std::sync::{Arc, Mutex, OnceLock};

use super::sculpt::{Form, Sculpt};
use super::{Body, Display, Face, Side};
use crate::form_factor::Shape;

/// How finely a body is meshed: the points on each rounded corner and the steps across each
/// rounded-over edge. A scene of many devices, or drawn in software, takes [`Detail::Low`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Detail {
    /// Every part, smooth corners and edges.
    High,
    /// Coarser corners and edges, torus parts with fewer segments, and none of the body's
    /// [`Role::Detail`] blocks or minor rings: a fraction of the triangles.
    Low,
}

/// The meshing of one [`Detail`].
#[derive(Clone, Copy)]
struct Steps {
    /// Points per rounded corner, ends included.
    corner: usize,
    /// Steps across each rounded-over edge.
    bevel: usize,
    /// Segments round a ring part's center line and round its tube.
    ring: (usize, usize),
}

impl Steps {
    const fn of(detail: Detail) -> Steps {
        match detail {
            Detail::High => Steps { corner: 16, bevel: 6, ring: (48, 14) },
            Detail::Low => Steps { corner: 4, bevel: 2, ring: (20, 6) },
        }
    }

    /// Points around an outline.
    const fn points(self) -> usize {
        4 * (self.corner + 1)
    }
}
/// The smallest corner radius drawn, mm: a square corner is rounded this much.
pub const MIN_RADIUS: f32 = 0.3;
/// How far a bump, button or crown sinks into the body, mm, so no seam shows where it sits.
const EMBED: f32 = 0.3;
/// How much wider than its key a recess is on every side, mm, and how far it stands off the side.
const RECESS: f32 = 0.22;
const RECESS_LIFT: f32 = 0.03;
/// How far a cutout floats off the screen it sits on, mm (draw it after the screen).
pub const CUTOUT_LIFT: f32 = 0.05;

/// Triangles in f32: positions (mm) and unit normals in the body's frame, UVs in 0..1.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Mesh {
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    pub uvs: Vec<[f32; 2]>,
    /// Each vertex's ambient occlusion, 0 (fully hidden) to 1 (open): a sculpt's crease or contact
    /// (#1450). 1 everywhere else.
    pub ao: Vec<f32>,
    pub indices: Vec<u32>,
    pub parts: Vec<Part>,
}

impl Mesh {
    /// The indices a part draws.
    pub fn part_indices(&self, part: &Part) -> &[u32] {
        &self.indices[part.first as usize..(part.first + part.count) as usize]
    }

    /// The positions a part's triangles are drawn from, each once: what to walk for its bounds
    /// (a sixth of the points its indices name). The parts of one panel's skin share theirs.
    pub fn part_positions(&self, part: &Part) -> &[[f32; 3]] {
        &self.positions[part.vertex_first as usize..(part.vertex_first + part.vertex_count) as usize]
    }
}

/// A run of the index buffer: what it draws and which panel it moves with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Part {
    pub role: Role,
    /// 0, or 1 for the half of a foldable that turns about the hinge.
    pub panel: usize,
    pub first: u32,
    pub count: u32,
    /// The run of vertices its indices fall in ([`Mesh::part_positions`]).
    pub vertex_first: u32,
    pub vertex_count: u32,
}

/// What a part is, for its material.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Role {
    /// The band round the body's sides: UVs project its outline onto 0..1.
    Shell,
    /// The cover glass round a screen: black under glass.
    Glass,
    /// The back, where no screen is set into it.
    Back,
    /// The dark gap a key or crown sits in.
    Recess,
    /// A camera lens: coated glass over a dark barrel.
    Camera,
    /// A flash or sensor window: a pale diffuser.
    Flash,
    /// A screen's glass: UV (0, 0) is the screen's top-left as it shows, v grows down its rows.
    Screen(Display),
    Cutout,
    Bump,
    /// A polished face of the frame's metal: the bright rim round a Pixel's camera visor.
    Polish,
    /// A satin face of the frame's metal: a Pixel's camera visor's top, whatever the band's finish.
    Satin,
    /// A lens's machined ring: dark polished metal round a lens under a black glass window.
    LensRing,
    Button,
    Crown,
    /// A [`super::Block`] of dark matte trim: a headset's light seal, a head unit's dash surround,
    /// a speaker slot or port, a streaming box, a remote's keys.
    Trim,
    /// A watch strap or lug, a headset's head strap, a pair of glasses' temple.
    Strap,
    /// What a TV stands on: a pedestal, feet.
    Stand,
    /// A rotary knob.
    Knob,
    /// A lens: glasses', a headset's visor glass.
    Lens,
    /// Glossy black glass trim: a fascia panel, a console's top.
    GlossBlack,
    /// Dark brushed titanium: a frame round the display, an accent line, a cluster's mount.
    Titanium,
    /// Stitched leather or soft-touch: a dash's pad, a wheel's rim.
    Leather,
    /// Brushed aluminum trim: a vent's surround, a frame, a cup holder's ring, a Siri Remote's body,
    /// a pair of glasses' hinges.
    Metal,
    /// A light that shines: an ambient strip.
    Light,
    /// An instrument cluster's glass, its dials drawn from its UVs.
    Gauge,
    /// A windshield seen from inside: the soft environment beyond it, from its UVs.
    Window,
    /// A small part that [`Detail::Low`] leaves out: a vent's louver, a stitch line, a switch.
    Detail,
    /// Carbon fiber under clear coat: a twill weave drawn by the shader.
    Carbon,
    /// Suede (Alcantara-like microfiber): a matte nap with a soft sheen at grazing angles.
    Suede,
    /// Perforated leather: a steering wheel's grip, a seat's center.
    Perforated,
    /// A speaker grille: dark metal punched with a grid of holes.
    Grille,
    /// A second instrument hue that shines: a warning lamp, a lit key in a row of them.
    Accent,
    /// Contrast stitching: a thread's stitches along a seam.
    Stitch,
    /// The cabin's one accent line that shines: a thin strip along the dash's edge.
    Neon,
    /// Ribbed leather: the grain, sewn into padded horizontal channels (a seat, a door card).
    Ribbed,
    /// Painted metal, worn through to bare steel in patches and scratches (a floor, a sill).
    Paint,
    /// A headset's light seal: a fabric cushion round the eye side (the Vision Pro's Light Seal).
    Seal,
    /// A knit head band, ribbed along its length (the Vision Pro's Solo Knit Band).
    Knit,
    /// White soft-touch: a headset's audio strap and its speaker pod over the ear, a Google TV
    /// Streamer and its voice remote.
    AudioStrap,
}

/// The mesh for `body`, generated (use [`cached_mesh`] in a frame loop).
pub fn mesh(body: &Body) -> Mesh {
    mesh_at(body, Detail::High)
}

/// [`mesh`] at a level of [`Detail`].
pub fn mesh_at(body: &Body, detail: Detail) -> Mesh {
    // The Vision Pro is curved all over: its own mesh.
    if super::vision::draws(body) {
        return super::vision::mesh(body, detail);
    }
    let mut b = Builder::new(Steps::of(detail));
    let t = body.size[2];
    let panels = body.panels();
    let margin = body.bevel + MIN_RADIUS;
    for (pi, panel) in panels.iter().enumerate() {
        let [cx, cy] = panel.center;
        let frame = Frame::at([cx, cy, 0.0]);
        let shell = RoundRect {
            center: [0.0, 0.0],
            half: [panel.size[0] / 2.0, panel.size[1] / 2.0],
            radii: panel.radii,
            exponent: body.corner.exponent,
        };
        // The part of each face's screen on this panel, clear of the edges. A foldable's front
        // screen runs to the hinge: right up to it for one flexible display (the body's front edge
        // there is square, so the two halves meet exactly), else stopping half the gap short.
        let hinge_side = body.fold.as_ref().map(|f| f.hinge_side(pi));
        let flexible = body.fold.as_ref().is_some_and(|f| f.screen_gap <= 0.0);
        let bounds = |face: Face| {
            let mut inner = [
                cx - panel.size[0] / 2.0 + margin,
                cx + panel.size[0] / 2.0 - margin,
                cy - panel.size[1] / 2.0 + margin,
                cy + panel.size[1] / 2.0 - margin,
            ];
            if let (Some(f), Some(side), Face::Front) = (&body.fold, hinge_side, face) {
                let near = if flexible { 0.0 } else { (f.screen_gap / 2.0).max(margin) };
                let at = f.hinge.at;
                match side {
                    Side::Right => inner[1] = at - near,
                    Side::Left => inner[0] = at + near,
                    Side::Top => inner[3] = at - near,
                    Side::Bottom => inner[2] = at + near,
                }
            }
            inner
        };
        let square = hinge_side.filter(|_| flexible);
        let piece = |face: Face| {
            body.screens.iter().filter(|s| s.face == face).find_map(|s| {
                let sharp = square.filter(|_| face == Face::Front);
                let rect = screen_piece(body, s, bounds(face), sharp)?;
                Some((s, RoundRect { center: [rect.center[0] - cx, rect.center[1] - cy], ..rect }))
            })
        };
        let (front, back) = (piece(Face::Front), piece(Face::Back));
        // A flexible display's panel has no rounded-over edge at the hinge on its front.
        let (front_hole, back_hole) = (front.map(|(_, r)| r), back.map(|(_, r)| r));
        let faces = Faces { front: front_hole.as_ref(), back: back_hole.as_ref(), flat: square.filter(|_| front.is_some()) };
        let (first, vertices) = (b.mark(), b.mesh.positions.len() as u32);
        let [band, back_cap] = slab(&mut b, &frame, &shell, t, body.bevel, &faces, body.finish.glass_wraps);
        let end = b.mark();
        b.cut(Role::Glass, pi, first, band, vertices);
        b.cut(Role::Shell, pi, band, back_cap, vertices);
        // A back with a screen set into it is cover glass too.
        b.cut(if back_hole.is_some() { Role::Glass } else { Role::Back }, pi, back_cap, end, vertices);
        for (face, piece) in [(Face::Front, front), (Face::Back, back)] {
            let Some((s, local)) = piece else { continue };
            let [l, r, bottom, top] = s.rect();
            let uv = move |p: [f32; 3]| {
                let u = (p[0] - l) / (r - l);
                [if face == Face::Front { u } else { 1.0 - u }, (top - p[1]) / (top - bottom)]
            };
            let z = if face == Face::Front { t / 2.0 } else { -t / 2.0 };
            b.part(Role::Screen(s.display), pi, |b| fill(b, &frame, &local, z, face == Face::Front, uv));
        }
    }
    for s in &body.screens {
        let Some(c) = s.cutout else { continue };
        let center = [s.center[0] + c.center[0], s.center[1] + c.center[1]];
        let pi = body.panel_at(center);
        let [cx, cy] = panels[pi].center;
        let world =
            RoundRect { center, half: [c.size[0] / 2.0, c.size[1] / 2.0], radii: [c.size[0].min(c.size[1]) / 2.0; 4], exponent: 2.0 };
        let local = RoundRect { center: [center[0] - cx, center[1] - cy], ..world };
        let front = s.face == Face::Front;
        let z = if front { t / 2.0 + CUTOUT_LIFT } else { -t / 2.0 - CUTOUT_LIFT };
        b.part(Role::Cutout, pi, |b| fill(b, &Frame::at([cx, cy, 0.0]), &local, z, front, planar(&world)));
    }
    if let Some(bump) = &body.bump {
        let pi = body.panel_at(bump.center);
        let frame = Frame::back([bump.center[0], bump.center[1], -t / 2.0 + (EMBED - bump.height) / 2.0]);
        let shape = RoundRect {
            center: [0.0, 0.0],
            half: [bump.size[0] / 2.0, bump.size[1] / 2.0],
            radii: [bump.corner.radius; 4],
            exponent: bump.corner.exponent,
        };
        let bevel = (0.3 * bump.height).clamp(0.2, 0.7);
        b.part(Role::Bump, pi, |b| {
            slab(b, &frame, &shape, bump.height + EMBED, bevel, &Faces::default(), false);
        });
    }
    let mut keys: Vec<SideKey> = body
        .buttons
        .iter()
        .map(|k| SideKey {
            role: Role::Button,
            side: k.side,
            at: k.at,
            size: [k.width, k.length],
            radius: k.width.min(k.length) / 2.0,
            depth: k.depth,
            bevel: (0.5 * k.depth).clamp(0.05, 0.2),
        })
        .collect();
    if let Some(c) = &body.crown {
        let d = c.diameter;
        keys.push(SideKey { role: Role::Crown, side: c.side, at: c.at, size: [d, d], radius: d / 2.0, depth: c.length, bevel: 0.4 });
    }
    for SideKey { role, side, at, size: [across, along], radius, depth, bevel } in keys {
        let on_side = match side {
            Side::Left => [-body.size[0] / 2.0, at],
            Side::Right => [body.size[0] / 2.0, at],
            Side::Top => [at, body.size[1] / 2.0],
            Side::Bottom => [at, -body.size[1] / 2.0],
        };
        let pi = body.panel_at(on_side);
        let p = panels[pi];
        let outline =
            RoundRect { center: p.center, half: [p.size[0] / 2.0, p.size[1] / 2.0], radii: p.radii, exponent: body.corner.exponent };
        // Where the band's outline is at the key's middle, and how far it falls away by the key's
        // ends (a round case): the key is sunk that much deeper so its back stays inside.
        let edge = outline.edge(side, at);
        let sag = (edge - outline.edge(side, at - along / 2.0).min(outline.edge(side, at + along / 2.0))).max(0.0);
        let place = |b: &mut Builder, role: Role, grow: f32, proud: f32, bevel: f32| {
            let depth = proud + EMBED + sag;
            let mid = edge + (proud - EMBED - sag) / 2.0;
            let origin = match side {
                Side::Left => [p.center[0] - mid, at, 0.0],
                Side::Right => [p.center[0] + mid, at, 0.0],
                Side::Top => [at, p.center[1] + mid, 0.0],
                Side::Bottom => [at, p.center[1] - mid, 0.0],
            };
            let half = [across / 2.0 + grow, along / 2.0 + grow];
            let shape = RoundRect { center: [0.0, 0.0], half, radii: [radius + grow; 4], exponent: 2.0 };
            b.part(role, pi, |b| {
                slab(b, &Frame::side(side, origin), &shape, depth, bevel, &Faces::default(), false);
            });
        };
        // The recess the key is machined into, a hair proud of the side so it shows round the key.
        place(&mut b, Role::Recess, RECESS, RECESS_LIFT, 0.0);
        place(&mut b, role, 0.0, depth, bevel);
    }
    // The sculpts (#1450): every sculpt of one role is one part, in the order the roles first
    // appear, after the body's own parts and before the rings and blocks.
    let sculpts: Vec<&Sculpt> = body.sculpts.iter().filter(|s| detail == Detail::High || !s.minor).collect();
    let mut roles: Vec<Role> = Vec::new();
    for s in &sculpts {
        if !roles.contains(&s.role) {
            roles.push(s.role);
        }
    }
    for role in roles {
        b.part(role, 0, |b| {
            for s in sculpts.iter().filter(|s| s.role == role) {
                sculpt(b, s, detail);
            }
        });
    }
    // Each ring is a part of its own, before the blocks (which end the mesh's parts).
    for r in body.rings.iter().filter(|r| detail == Detail::High || !r.minor) {
        let pi = body.panel_at([r.center[0], r.center[1]]);
        b.part(r.role, pi, |b| torus(b, r));
    }
    // Each extra block is a part of its own, on the panel its center is on.
    for x in body.extras.iter().filter(|x| detail == Detail::High || x.role != Role::Detail) {
        let pi = body.panel_at([x.center[0], x.center[1]]);
        let shape = RoundRect {
            center: [0.0, 0.0],
            half: [x.size[0] / 2.0, x.size[1] / 2.0],
            radii: [x.corner.radius; 4],
            exponent: x.corner.exponent,
        };
        b.part(x.role, pi, |b| {
            slab(b, &Frame::tilted(x.center, x.tilt), &shape, x.size[2], x.bevel, &Faces::default(), false);
        });
    }
    b.mesh
}

/// A button or crown: a small rounded box standing out of a side.
struct SideKey {
    role: Role,
    side: Side,
    at: f32,
    /// Across the side (along z) and along it.
    size: [f32; 2],
    radius: f32,
    depth: f32,
    bevel: f32,
}

/// [`mesh`], generated once per device type (keyed by the body's id) and shared after: a frame
/// costs a lookup.
pub fn cached_mesh(body: &Body) -> Arc<Mesh> {
    cached_mesh_at(body, Detail::High)
}

/// [`cached_mesh`] at a level of [`Detail`]: one mesh per device type and level.
pub fn cached_mesh_at(body: &Body, detail: Detail) -> Arc<Mesh> {
    type Cache = Mutex<HashMap<(String, Detail), Arc<Mesh>>>;
    static CACHE: OnceLock<Cache> = OnceLock::new();
    let mut map = CACHE.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
    Arc::clone(map.entry((body.id.clone(), detail)).or_insert_with(|| Arc::new(mesh_at(body, detail))))
}

/// The part of screen `s` inside `bounds` (left, right, bottom and top), in body coordinates: its
/// own corners where they fall inside, small corners where a hinge cuts it, and none on the side
/// `sharp` names where it is cut: there it meets the screen's other half.
fn screen_piece(body: &Body, s: &super::Screen, [bl, br, bb, bt]: [f32; 4], sharp: Option<Side>) -> Option<RoundRect> {
    let [l, r, b, t] = s.rect();
    let (cl, cr, cb, ct) = (l.max(bl), r.min(br), b.max(bb), t.min(bt));
    if cr - cl < 1.0 || ct - cb < 1.0 {
        return None;
    }
    let exponent = if s.shape == Shape::Round { 2.0 } else { body.corner.exponent };
    // A continuous corner reaches further along its edges than the circular one it reads as.
    let radius = opening_radius(s, body.corner.exponent);
    let (keep_l, keep_r, keep_b, keep_t) = (cl == l, cr == r, cb == b, ct == t);
    let corner = |a: bool, b: bool| if a && b { radius } else { MIN_RADIUS };
    let mut radii = [corner(keep_r, keep_t), corner(keep_l, keep_t), corner(keep_l, keep_b), corner(keep_r, keep_b)];
    let cut = match sharp {
        Some(Side::Right) => !keep_r,
        Some(Side::Left) => !keep_l,
        Some(Side::Top) => !keep_t,
        Some(Side::Bottom) => !keep_b,
        None => false,
    };
    if let (true, Some(side)) = (cut, sharp) {
        for k in side_quadrants(side) {
            radii[k] = 0.0;
        }
    }
    Some(RoundRect { center: [(cl + cr) / 2.0, (cb + ct) / 2.0], half: [(cr - cl) / 2.0, (ct - cb) / 2.0], radii, exponent })
}

/// The corner radius of the opening a screen is set into, mm, in a body whose outline's corner
/// has `exponent`: what [`mesh`] cuts, so a part that wants to be concentric with it (a bezel)
/// reads it from here.
pub fn opening_radius(s: &super::Screen, exponent: f32) -> f32 {
    let [w, h] = s.size();
    match s.shape {
        Shape::Round => w.min(h) / 2.0,
        Shape::Rounded => s.corner_radius * reach(exponent),
        Shape::Rectangle => MIN_RADIUS,
    }
}

/// How much further than a circular corner a superellipse one of `exponent` reaches along its
/// edges to stand as far in from the corner at its middle ([`super::CONTINUOUS_REACH`] at 3).
fn reach(exponent: f32) -> f32 {
    if exponent <= 2.0 { 1.0 } else { (1.0 - 0.5f32.sqrt()) / (1.0 - 0.5f32.powf(1.0 / exponent)) }
}

/// The two corners (indices into [`RoundRect::radii`]) on a side.
fn side_quadrants(side: Side) -> [usize; 2] {
    match side {
        Side::Right => [0, 3],
        Side::Top => [0, 1],
        Side::Left => [1, 2],
        Side::Bottom => [2, 3],
    }
}

// --- geometry ---

type V3 = [f32; 3];

fn cross(a: V3, b: V3) -> V3 {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

fn normalize(v: V3) -> V3 {
    let len = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    if len > 0.0 { v.map(|c| c / len) } else { [0.0, 0.0, 1.0] }
}

/// A local frame: an origin and a right-handed basis, local z the way the part extrudes.
#[derive(Clone, Copy)]
struct Frame {
    origin: V3,
    ex: V3,
    ey: V3,
    ez: V3,
}

impl Frame {
    fn at(origin: V3) -> Self {
        Frame { origin, ex: [1.0, 0.0, 0.0], ey: [0.0, 1.0, 0.0], ez: [0.0, 0.0, 1.0] }
    }

    /// As [`Frame::at`], leaning back about its x axis by `tilt` radians (local +y tips to -z).
    fn tilted(origin: V3, tilt: f32) -> Self {
        if tilt == 0.0 {
            return Self::at(origin);
        }
        let (s, c) = tilt.sin_cos();
        Frame { origin, ex: [1.0, 0.0, 0.0], ey: [0.0, c, -s], ez: [0.0, s, c] }
    }

    /// Local z out of the back face.
    fn back(origin: V3) -> Self {
        Self::basis(origin, [0.0, 1.0, 0.0], [0.0, 0.0, -1.0])
    }

    /// Local z out of a side, local y along it.
    fn side(side: Side, origin: V3) -> Self {
        match side {
            Side::Left => Self::basis(origin, [0.0, 1.0, 0.0], [-1.0, 0.0, 0.0]),
            Side::Right => Self::basis(origin, [0.0, 1.0, 0.0], [1.0, 0.0, 0.0]),
            Side::Top => Self::basis(origin, [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]),
            Side::Bottom => Self::basis(origin, [1.0, 0.0, 0.0], [0.0, -1.0, 0.0]),
        }
    }

    fn basis(origin: V3, ey: V3, ez: V3) -> Self {
        Frame { origin, ex: cross(ey, ez), ey, ez }
    }

    fn dir(&self, [x, y]: [f32; 2], z: f32) -> V3 {
        [0, 1, 2].map(|i| self.ex[i] * x + self.ey[i] * y + self.ez[i] * z)
    }

    fn point(&self, p: [f32; 2], z: f32) -> V3 {
        let d = self.dir(p, z);
        [0, 1, 2].map(|i| self.origin[i] + d[i])
    }
}

/// A rounded rectangle in a frame's x/y plane, each corner a superellipse quadrant.
#[derive(Clone, Copy, Debug)]
struct RoundRect {
    center: [f32; 2],
    half: [f32; 2],
    /// Top-right, top-left, bottom-left, bottom-right.
    radii: [f32; 4],
    exponent: f32,
}

/// The corners' quadrants, in the order [`RoundRect::radii`] lists them (counter-clockwise).
const QUADRANTS: [[f32; 2]; 4] = [[1.0, 1.0], [-1.0, 1.0], [-1.0, -1.0], [1.0, -1.0]];

impl RoundRect {
    /// The outline shrunk by `inset` about the same corner centers, counter-clockwise from the
    /// top-right corner's right end: [`Steps::points`] points, each with its outward normal. Corners that
    /// meet (a circle) repeat a point; the triangles that makes are dropped.
    fn ring(&self, inset: f32, steps: Steps) -> Vec<([f32; 2], [f32; 2])> {
        let n = self.exponent.max(1.0);
        let limit = self.half[0].min(self.half[1]);
        let mut out = Vec::with_capacity(steps.points());
        for (k, q) in QUADRANTS.iter().enumerate() {
            let r0 = self.radii[k].clamp(0.0, limit);
            let c = [self.center[0] + q[0] * (self.half[0] - r0), self.center[1] + q[1] * (self.half[1] - r0)];
            let r = (r0 - inset).max(0.0);
            for j in 0..=steps.corner {
                let theta = (k as f32 + j as f32 / steps.corner as f32) * FRAC_PI_2;
                let (s, co) = theta.sin_cos();
                // Each corner keeps to its quadrant, and its ends land exactly on the axes, so
                // corners that meet repeat the same point.
                let snap = |v: f32| if v.abs() < 1e-6 { 0.0 } else { v.abs() };
                let (s, co) = (snap(s) * q[1], snap(co) * q[0]);
                let shape = |v: f32, e: f32| v.signum() * v.abs().powf(e);
                let p = [shape(co, 2.0 / n), shape(s, 2.0 / n)];
                let g = [shape(co, 2.0 * (n - 1.0) / n), shape(s, 2.0 * (n - 1.0) / n)];
                let len = g[0].hypot(g[1]).max(1e-12);
                out.push(([c[0] + r * p[0], c[1] + r * p[1]], [g[0] / len, g[1] / len]));
            }
        }
        out
    }
}

impl RoundRect {
    /// How far the outline reaches from its center toward `side`, at `at` along that side (`at`
    /// in the frame the outline's center is given in).
    fn edge(&self, side: Side, at: f32) -> f32 {
        // The axis the edge is measured on, and the one along the side.
        let (a, o) = if matches!(side, Side::Left | Side::Right) { (0, 1) } else { (1, 0) };
        let rel = at - self.center[o];
        let limit = self.half[0].min(self.half[1]);
        let k = match (side, rel >= 0.0) {
            (Side::Right, true) | (Side::Top, true) => 0,
            (Side::Left, true) | (Side::Top, false) => 1,
            (Side::Left, false) | (Side::Bottom, false) => 2,
            (Side::Right, false) | (Side::Bottom, true) => 3,
        };
        let r = self.radii[k].clamp(0.0, limit);
        let past = rel.abs() - (self.half[o] - r);
        if past <= 0.0 || r <= 0.0 {
            return self.half[a];
        }
        let n = self.exponent.max(1.0);
        let d = (past / r).min(1.0);
        self.half[a] - r + r * (1.0 - d.powf(n)).max(0.0).powf(1.0 / n)
    }
}

/// UVs projecting `rect`'s bounds onto 0..1, v down.
fn planar(rect: &RoundRect) -> impl Fn(V3) -> [f32; 2] + use<> {
    let (l, top, w, h) = (rect.center[0] - rect.half[0], rect.center[1] + rect.half[1], 2.0 * rect.half[0], 2.0 * rect.half[1]);
    move |p| [(p[0] - l) / w, (top - p[1]) / h]
}

struct Builder {
    mesh: Mesh,
    steps: Steps,
}

impl Builder {
    fn new(steps: Steps) -> Builder {
        Builder { mesh: Mesh::default(), steps }
    }

    fn vertex(&mut self, p: V3, n: V3, uv: [f32; 2]) -> u32 {
        let m = &mut self.mesh;
        m.positions.push(p);
        m.normals.push(normalize(n));
        m.uvs.push(uv.map(|c| c.clamp(0.0, 1.0)));
        m.ao.push(1.0);
        (m.positions.len() - 1) as u32
    }

    /// A triangle, unless it has no area (where an outline repeats a point).
    fn tri(&mut self, a: u32, b: u32, c: u32) {
        let p = |i: u32| self.mesh.positions[i as usize];
        let (pa, pb, pc) = (p(a), p(b), p(c));
        let g = cross([0, 1, 2].map(|i| pb[i] - pa[i]), [0, 1, 2].map(|i| pc[i] - pa[i]));
        if g[0] * g[0] + g[1] * g[1] + g[2] * g[2] > 1e-14 {
            self.mesh.indices.extend([a, b, c]);
        }
    }

    /// A triangle unless two of its corners coincide: one that has area zero but runs along an
    /// edge another face meets (a screen's edge on the body's) stays, so the surface has no seam.
    fn tri_exact(&mut self, a: u32, b: u32, c: u32) {
        let p = |i: u32| self.mesh.positions[i as usize];
        let near = |x: V3, y: V3| (0..3).map(|i| (x[i] - y[i]) * (x[i] - y[i])).sum::<f32>() < 1e-10;
        let (pa, pb, pc) = (p(a), p(b), p(c));
        if !(near(pa, pb) || near(pb, pc) || near(pa, pc)) {
            self.mesh.indices.extend([a, b, c]);
        }
    }

    /// Where the index buffer is now.
    fn mark(&self) -> u32 {
        self.mesh.indices.len() as u32
    }

    /// The indices from `first` to `end` as a part, if there are any; its vertices are those from
    /// `vertices` on.
    fn cut(&mut self, role: Role, panel: usize, first: u32, end: u32, vertices: u32) {
        if end > first {
            let vertex_count = self.mesh.positions.len() as u32 - vertices;
            self.mesh.parts.push(Part { role, panel, first, count: end - first, vertex_first: vertices, vertex_count });
        }
    }

    fn part(&mut self, role: Role, panel: usize, build: impl FnOnce(&mut Self)) {
        let (first, vertices) = (self.mark(), self.mesh.positions.len() as u32);
        build(self);
        let end = self.mark();
        self.cut(role, panel, first, end, vertices);
    }
}

/// What a [`slab`]'s caps carry: holes left in them for [`fill`] to close (the screens), and a
/// side whose front edge is square, not rounded over.
#[derive(Default)]
struct Faces<'a> {
    front: Option<&'a RoundRect>,
    back: Option<&'a RoundRect>,
    flat: Option<Side>,
}

/// How square the front edge is at each outline point, 0 (rounded over) to 1 (square), for a
/// slab whose front edge on `side` is flat: 1 along the side, easing to 0 round its two corners.
fn flat_weights(side: Option<Side>, steps: Steps) -> Vec<f32> {
    let mut w = vec![0.0; steps.points()];
    let Some(side) = side else { return w };
    // The quarter turn the side sits at, counter-clockwise from the right.
    let at = match side {
        Side::Right => 0,
        Side::Top => 1,
        Side::Left => 2,
        Side::Bottom => 3,
    };
    for k in 0..4 {
        for j in 0..=steps.corner {
            let t = j as f32 / steps.corner as f32;
            if k == at {
                w[k * (steps.corner + 1) + j] = 1.0 - t;
            } else if (k + 1) % 4 == at {
                w[k * (steps.corner + 1) + j] = t;
            }
        }
    }
    w
}

/// A closed rounded box in `frame`: `outline` in the local x/y plane, `depth` along local z
/// (centered), the edges of both caps rounded over by `bevel` (but for [`Faces::flat`], where the
/// front goes straight down to the side). The holes in `faces` are for [`fill`] to close.
///
/// Its triangles come in three runs, and it returns where the second and third start: the front
/// cap (with the front's rounded-over edge when `wraps`: cover glass that curves down to the
/// band), the band (the rounded-over edges and the wall between), and the back cap.
fn slab(b: &mut Builder, frame: &Frame, outline: &RoundRect, depth: f32, bevel: f32, faces: &Faces, wraps: bool) -> [u32; 2] {
    let limit = outline.half[0].min(outline.half[1]);
    let bevel = bevel.min(depth / 2.0).min(limit - MIN_RADIUS).max(0.0);
    let outline = RoundRect { radii: outline.radii.map(|r| r.max(bevel + MIN_RADIUS)), ..*outline };
    let uv = planar(&outline);
    // Each ring: inset, z, and how much of its normal points out (xy) and along z.
    let (ring_len, bevel_steps) = (b.steps.points(), b.steps.bevel);
    let mut rings = Vec::with_capacity(2 * (bevel_steps + 1));
    for i in 0..=bevel_steps {
        let (s, c) = (i as f32 / bevel_steps as f32 * FRAC_PI_2).sin_cos();
        rings.push((bevel * (1.0 - s), depth / 2.0 - bevel * (1.0 - c), s, c));
    }
    for i in 0..=bevel_steps {
        let (s, c) = (i as f32 / bevel_steps as f32 * FRAC_PI_2).sin_cos();
        rings.push((bevel * (1.0 - c), -depth / 2.0 + bevel * (1.0 - s), c, -s));
    }
    let flat = flat_weights(faces.flat, b.steps);
    let square = outline.ring(0.0, b.steps);
    let base = b.mesh.positions.len() as u32;
    for (r, &(inset, z, out, along)) in rings.iter().enumerate() {
        for (i, (p, n)) in outline.ring(inset, b.steps).into_iter().enumerate() {
            // On the front, a flat side drops straight to the side wall instead of rounding over.
            let w = if r <= bevel_steps { flat[i] } else { 0.0 };
            let lerp = |a: f32, b: f32| a + (b - a) * w;
            let p = [lerp(p[0], square[i].0[0]), lerp(p[1], square[i].0[1])];
            let (out, along) = if r == 0 { (lerp(out, 0.0), lerp(along, 1.0)) } else { (lerp(out, 1.0), lerp(along, 0.0)) };
            let pos = frame.point(p, z);
            b.vertex(pos, frame.dir([n[0] * out, n[1] * out], along), uv(pos_local(frame, pos)));
        }
    }
    let at = |ring: usize, i: usize| base + (ring * ring_len + i % ring_len) as u32;
    let walls = |b: &mut Builder, from: usize, to: usize| {
        for ring in from..to {
            for i in 0..ring_len {
                let (a0, a1, b0, b1) = (at(ring, i), at(ring, i + 1), at(ring + 1, i), at(ring + 1, i + 1));
                b.tri(a0, b0, b1);
                b.tri(a0, b1, a1);
            }
        }
    };
    cap(b, frame, &outline, &uv, at(0, 0), depth / 2.0, true, faces.front, faces.flat.is_some());
    let glass = if wraps { bevel_steps } else { 0 };
    walls(b, 0, glass);
    let band = b.mark();
    walls(b, glass, rings.len() - 1);
    let back = b.mark();
    cap(b, frame, &outline, &uv, at(rings.len() - 1, 0), -depth / 2.0, false, faces.back, false);
    [band, back]
}

/// A position back in `frame`'s x/y plane.
fn pos_local(frame: &Frame, p: V3) -> V3 {
    let d = [0, 1, 2].map(|i| p[i] - frame.origin[i]);
    let dot = |a: V3| a[0] * d[0] + a[1] * d[1] + a[2] * d[2];
    [dot(frame.ex), dot(frame.ey), dot(frame.ez)]
}

/// Closes a slab's cap ring (`first` its first vertex): a fan, or the band between it and a hole.
/// `exact` keeps the band's triangles that have no area but lie along the hole's edge, where the
/// hole runs along the ring (a flat side).
#[allow(clippy::too_many_arguments)]
fn cap(
    b: &mut Builder,
    frame: &Frame,
    outline: &RoundRect,
    uv: &impl Fn(V3) -> [f32; 2],
    first: u32,
    z: f32,
    front: bool,
    hole: Option<&RoundRect>,
    exact: bool,
) {
    let normal = frame.dir([0.0, 0.0], if front { 1.0 } else { -1.0 });
    let ring_len = b.steps.points();
    let o = |i: usize| first + (i % ring_len) as u32;
    match hole {
        Some(hole) => {
            let s0 = b.mesh.positions.len() as u32;
            for (p, _) in hole.ring(0.0, b.steps) {
                b.vertex(frame.point(p, z), normal, uv([p[0], p[1], 0.0]));
            }
            let s = |i: usize| s0 + (i % ring_len) as u32;
            let tri = |b: &mut Builder, x, y, z| if exact { b.tri_exact(x, y, z) } else { b.tri(x, y, z) };
            for i in 0..ring_len {
                if front {
                    tri(b, o(i), o(i + 1), s(i + 1));
                    tri(b, o(i), s(i + 1), s(i));
                } else {
                    tri(b, o(i), s(i + 1), o(i + 1));
                    tri(b, o(i), s(i), s(i + 1));
                }
            }
        }
        None => {
            let c = b.vertex(frame.point(outline.center, z), normal, uv([outline.center[0], outline.center[1], 0.0]));
            for i in 0..ring_len {
                if front { b.tri(c, o(i), o(i + 1)) } else { b.tri(c, o(i + 1), o(i)) }
            }
        }
    }
}

/// A torus: a tube of `ring.tube` radius round a circle of `ring.radius` about the frame's local
/// z axis (leaning back by `ring.tilt` like a [`super::Block`]), facing out: cut flat across its
/// bottom when `ring.flat` says, and an open arc (its ends unclosed: a thin line's are too small
/// to see) when `ring.arc` spans less than the whole circle.
fn torus(b: &mut Builder, ring: &super::Ring) {
    let (major, minor) = b.steps.ring;
    let frame = Frame::tilted(ring.center, ring.tilt);
    let base = b.mesh.positions.len() as u32;
    let [from, to] = ring.arc;
    // An open arc has a last column of its own; a whole ring closes on its first.
    let columns = if to - from < TAU - 1e-4 { major + 1 } else { major };
    let floor = -ring.flat * ring.radius;
    for i in 0..columns {
        let (sa, ca) = (from + (to - from) * i as f32 / major as f32).sin_cos();
        // The tube's middle and the in-plane direction out of it: below a flat cut, the chord.
        let (mid, out) = if ring.flat > 0.0 && sa * ring.radius < floor {
            ([ca * ring.radius, floor], [0.0, -1.0])
        } else {
            ([ca * ring.radius, sa * ring.radius], [ca, sa])
        };
        for j in 0..minor {
            let (sb, cb) = (j as f32 / minor as f32 * TAU).sin_cos();
            let p = frame.point([mid[0] + out[0] * ring.tube * cb, mid[1] + out[1] * ring.tube * cb], ring.tube * sb);
            let n = frame.dir([out[0] * cb, out[1] * cb], sb);
            b.vertex(p, n, [i as f32 / major as f32, j as f32 / minor as f32]);
        }
    }
    let at = |i: usize, j: usize| base + ((i % columns) * minor + j % minor) as u32;
    for i in 0..major {
        for j in 0..minor {
            let (a, b0, c, d) = (at(i, j), at(i + 1, j), at(i + 1, j + 1), at(i, j + 1));
            b.tri(a, b0, c);
            b.tri(a, c, d);
        }
    }
    if columns == major {
        return;
    }
    // An open arc's two ends: a fan across the tube from its middle, onto the end columns.
    for (end, angle) in [(0, from), (major, to)] {
        let (sa, ca) = angle.sin_cos();
        let along = if end == 0 { -1.0 } else { 1.0 };
        let middle = b.mesh.positions.len() as u32;
        b.vertex(frame.point([ca * ring.radius, sa * ring.radius], 0.0), frame.dir([-sa * along, ca * along], 0.0), [0.5, 0.5]);
        for j in 0..minor {
            let (p, q) = (at(end, j), at(end, j + 1));
            if end == 0 { b.tri(middle, p, q) } else { b.tri(middle, q, p) }
        }
    }
}

/// A flat face over `outline` at local `z`, facing local +z (`front`) or -z, with UVs from
/// `uv` (given body positions).
fn fill(b: &mut Builder, frame: &Frame, outline: &RoundRect, z: f32, front: bool, uv: impl Fn(V3) -> [f32; 2]) {
    let normal = frame.dir([0.0, 0.0], if front { 1.0 } else { -1.0 });
    let center = frame.point(outline.center, z);
    let c = b.vertex(center, normal, uv(center));
    let ring_len = b.steps.points();
    for (p, _) in outline.ring(0.0, b.steps) {
        let pos = frame.point(p, z);
        b.vertex(pos, normal, uv(pos));
    }
    for i in 0..ring_len {
        let (v0, v1) = (c + 1 + i as u32, c + 1 + ((i + 1) % ring_len) as u32);
        if front { b.tri(c, v0, v1) } else { b.tri(c, v1, v0) }
    }
}

/// One sculpt, closed and facing out ([`super::sculpt`]).
fn sculpt(b: &mut Builder, s: &Sculpt, detail: Detail) {
    let low = detail == Detail::Low;
    match &s.form {
        Form::Slab { center, axes, size, radius, bevel, ao } => {
            let first = b.mesh.positions.len();
            // Corners and edges as fine as their size needs: a stitch is a few points, a panel many.
            let corner = ((radius * 1.5).ceil() as usize).clamp(1, if low { 2 } else { 10 });
            let steps = ((bevel * 3.0).ceil() as usize).clamp(1, if low { 1 } else { 5 });
            let saved = b.steps;
            b.steps = Steps { corner, bevel: steps, ..saved };
            let frame = Frame { origin: *center, ex: axes[0], ey: axes[1], ez: axes[2] };
            let shape = RoundRect { center: [0.0, 0.0], half: [size[0] / 2.0, size[1] / 2.0], radii: [*radius; 4], exponent: 2.0 };
            slab(b, &frame, &shape, size[2], *bevel, &Faces::default(), false);
            b.steps = saved;
            if *ao < 1.0 {
                for i in first..b.mesh.positions.len() {
                    let t = (pos_local(&frame, b.mesh.positions[i])[2] / size[2].max(1e-6) + 0.5).clamp(0.0, 1.0);
                    b.mesh.ao[i] = ao + (1.0 - ao) * t.sqrt();
                }
            }
        }
        Form::Lathe { center, axes, profile, segments, knurl, ao } => {
            // Low detail drops a knurl's ridges, and most of the segments that drew them.
            let segments = match (low, knurl.is_some()) {
                (true, true) => (*segments / 4).max(16),
                (true, false) => (*segments / 2).max(8),
                _ => (*segments).max(8),
            } as usize;
            let knurl = knurl.filter(|_| !low);
            let frame = Frame { origin: *center, ex: axes[0], ey: axes[1], ez: axes[2] };
            let rows: Vec<Vec<V3>> = profile
                .iter()
                .enumerate()
                .map(|(i, &[r, z])| {
                    (0..segments)
                        .map(|k| {
                            let theta = k as f32 / segments as f32 * TAU;
                            let cut = knurl.filter(|n| r > 0.0 && i >= n.rows[0] && i <= n.rows[1]).map_or(0.0, |n| {
                                let w = (theta * n.count as f32 / TAU).fract();
                                n.depth * (1.0 - (2.0 * w - 1.0).abs())
                            });
                            let (sn, cs) = theta.sin_cos();
                            frame.point([(r - cut) * cs, (r - cut) * sn], z)
                        })
                        .collect()
                })
                .collect();
            let (lo, hi) = profile.iter().fold((f32::MAX, f32::MIN), |(lo, hi), p| (lo.min(p[1]), hi.max(p[1])));
            let zs: Vec<f32> = profile.iter().map(|p| p[1]).collect();
            let shade = |i: usize, _: usize| {
                let t = ((zs[i] - lo) / (hi - lo).max(1e-6)).clamp(0.0, 1.0);
                ao[0] + (ao[1] - ao[0]) * t
            };
            // Concentric streaks: v runs along the profile. A profile clear of the axis is a ring.
            let ring = profile.first().is_some_and(|p| p[0] > 1e-6);
            let n = rows.len() - usize::from(!ring);
            grid(b, &rows, ring, &|i, k| [k as f32 / segments as f32, i as f32 / n as f32], &shade);
        }
        Form::Loft { sections, ao } => {
            let n = sections.first().map_or(0, Vec::len);
            if n < 3 || sections.len() < 2 || sections.iter().any(|s| s.len() != n) {
                return;
            }
            // Low detail keeps the end sections and every other one between, and every other
            // point round each.
            let (sections, ao, n) = if low && n >= 12 && n % 2 == 0 {
                let last = sections.len() - 1;
                let kept: Vec<Vec<V3>> = sections
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| *i < 2 || *i + 2 > last || i % 2 == 0)
                    .map(|(_, s)| s.iter().step_by(2).copied().collect())
                    .collect();
                (kept, ao.iter().step_by(2).copied().collect(), n / 2)
            } else {
                (sections.clone(), ao.clone(), n)
            };
            let (sections, ao) = (&sections, &ao);
            let first = &sections[0];
            let middle = |s: &Vec<V3>| {
                let sum = s.iter().fold([0.0; 3], |a, p| [a[0] + p[0], a[1] + p[1], a[2] + p[2]]);
                sum.map(|c| c / n as f32)
            };
            let last = &sections[sections.len() - 1];
            // Each end a crease, then the point it closes on.
            let mut rows = vec![vec![middle(first); n], first.clone()];
            rows.extend(sections.iter().cloned());
            rows.push(last.clone());
            rows.push(vec![middle(last); n]);
            let count = rows.len();
            let mean = if ao.is_empty() { 1.0 } else { ao.iter().sum::<f32>() / ao.len() as f32 };
            let shade = |i: usize, k: usize| if i == 0 || i == count - 1 { mean } else { ao.get(k % n).copied().unwrap_or(1.0) };
            // Streaks along the loft: v runs round the sections.
            grid(b, &rows, false, &|i, k| [i as f32 / (count - 1) as f32, k as f32 / n as f32], &shade);
        }
    }
}

/// A closed surface through `rows` of points, each a closed loop of the same length: the first and
/// last rows each one point repeated (the poles), or, when `wrap`, the rows themselves a closed
/// loop (a ring). It faces out whichever way the rows run. A row repeated is a crease across the
/// surface, a point repeated in every row a crease along it.
fn grid(b: &mut Builder, rows: &[Vec<V3>], wrap: bool, uv: &dyn Fn(usize, usize) -> [f32; 2], ao: &dyn Fn(usize, usize) -> f32) {
    let (r, c) = (rows.len(), rows[0].len());
    let near = |a: V3, b: V3| (0..3).all(|i| (a[i] - b[i]).abs() < 1e-5);
    let same_row = |i: usize, j: usize| (0..c).all(|k| near(rows[i][k], rows[j][k]));
    let pole = |i: usize| !wrap && (1..c).all(|k| near(rows[i][k], rows[i][0]));
    let middle = |i: usize| {
        let s = rows[i].iter().fold([0.0; 3], |a, p| [a[0] + p[0], a[1] + p[1], a[2] + p[2]]);
        s.map(|v| v / c as f32)
    };
    let base = b.mesh.positions.len() as u32;
    let first = b.mark();
    // A ring's rows close up: its first row again at the end, for the seam's UVs.
    let count = if wrap { r + 1 } else { r };
    // Normals worked out from the grid (they turn with the winding) or pointing out of a pole (they don't).
    let mut fixed = Vec::with_capacity(count * (c + 1));
    for i in 0..count {
        let ii = i % r;
        let at_pole = pole(ii);
        let (before, after) = if wrap { ((ii + r - 1) % r, (ii + 1) % r) } else { (ii.saturating_sub(1), (ii + 1).min(r - 1)) };
        let prev = if !same_row(ii, before) { before } else { ii };
        let next = if !same_row(ii, after) { after } else { ii };
        let mid = middle(ii);
        for k in 0..=c {
            let kk = k % c;
            let p = rows[ii][kk];
            let (n, absolute) = if at_pole {
                // Out of the pole: away from the middle of the nearest row whose middle is
                // elsewhere (a flat end's first ring has its middle on the pole).
                let order: Vec<usize> = if ii == 0 { (1..r).collect() } else { (0..ii).rev().collect() };
                let away = order.iter().map(|&j| sub3(p, middle(j))).find(|d| d[0] * d[0] + d[1] * d[1] + d[2] * d[2] > 1e-6);
                (away.unwrap_or([0.0, 0.0, 1.0]), true)
            } else {
                let (pk, nk) = ((kk + c - 1) % c, (kk + 1) % c);
                let pk = if near(rows[ii][pk], p) { kk } else { pk };
                let nk = if near(rows[ii][nk], p) { kk } else { nk };
                let du = sub3(rows[next][kk], rows[prev][kk]);
                let dv = sub3(rows[ii][nk], rows[ii][pk]);
                let g = cross(du, dv);
                if g[0] * g[0] + g[1] * g[1] + g[2] * g[2] > 1e-14 { (g, false) } else { (sub3(p, mid), true) }
            };
            fixed.push(absolute);
            let v = b.vertex(p, n, uv(i, k));
            b.mesh.ao[v as usize] = ao(ii, kk).clamp(0.0, 1.0);
        }
    }
    let at = |i: usize, k: usize| base + (i * (c + 1) + k) as u32;
    for i in 0..count - 1 {
        for k in 0..c {
            let (a, b0, c0, d) = (at(i, k), at(i + 1, k), at(i + 1, k + 1), at(i, k + 1));
            b.tri(a, b0, c0);
            b.tri(a, c0, d);
        }
    }
    // Turn it inside out if its rows ran the other way: the volume it encloses is positive.
    let end = b.mark() as usize;
    // Measured from a point of its own, in f64: a small part far from the body's origin is lost in
    // f32's rounding of the terms about the origin.
    let o = b.mesh.positions[base as usize];
    let volume: f64 = b.mesh.indices[first as usize..end]
        .chunks(3)
        .map(|t| {
            let p = |j: usize| b.mesh.positions[t[j] as usize].map(f64::from);
            let q = |j: usize| {
                let v = p(j);
                [v[0] - f64::from(o[0]), v[1] - f64::from(o[1]), v[2] - f64::from(o[2])]
            };
            let (p0, p1, p2) = (q(0), q(1), q(2));
            p0[0] * (p1[1] * p2[2] - p1[2] * p2[1]) + p0[1] * (p1[2] * p2[0] - p1[0] * p2[2]) + p0[2] * (p1[0] * p2[1] - p1[1] * p2[0])
        })
        .sum();
    if volume < 0.0 {
        for t in b.mesh.indices[first as usize..end].chunks_mut(3) {
            t.swap(1, 2);
        }
        for (j, absolute) in fixed.iter().enumerate() {
            if !absolute {
                let n = &mut b.mesh.normals[base as usize + j];
                *n = n.map(|v| -v);
            }
        }
    }
}

fn sub3(a: V3, b: V3) -> V3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

/// One sculpt meshed alone, as one part: what a test checks each closes up and faces out.
#[cfg(test)]
pub(super) fn sculpt_mesh(s: &Sculpt, detail: Detail) -> Mesh {
    let mut b = Builder::new(Steps::of(detail));
    b.part(s.role, 0, |b| sculpt(b, s, detail));
    b.mesh
}
