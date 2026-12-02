//! The cabin round a car head unit (#1376): the dash it is set into, an instrument binnacle, a
//! steering yoke, a center console, vents, door cards, seats and a floor, and a windshield onto the
//! city at night. As the rest of a body, it is data: [`Block`]s, [`Ring`]s and [`Sculpt`]s the mesh
//! draws and the scene shades by [`Role`], with no brand marks and no carmaker's or game's design.
//!
//! The design is simee's own retro-futurist cockpit (#1450), seen from over the driver's shoulder:
//! a deep dash that wraps round into the door cards, a console running back between two bucket
//! seats, a yoke on its column, the footwells under it all. Its form language is chunky and
//! faceted, blocks with chamfered edges and visible panel breaks; modules bolt on with brackets: a
//! boxy instrument binnacle, a computer unit on an arm beside the driver, a fire bottle clipped
//! along the tunnel, an exposed cable run.
//!
//! Its palette is three materials: matte black leather (ribbed into padded channels on the seats,
//! the door cards and the glovebox), gunmetal (frames, brackets, the binnacle's hood, the vents'
//! slats) and burnt-orange paint worn through to the steel (the floor, the sills, the bottle). Its
//! light comes from the instruments: amber segmented readouts and rows of small lit square keys
//! ([`Role::Light`]) with a few red ([`Role::Accent`]), knobs ringed in amber, one thin yellow line
//! along the pad's edge ([`Role::Neon`]) and a little teal only in the binnacle's hologram.
//!
//! The cabin is a vignette, not a car at 1:1: the display is the subject, so the binnacle, the yoke
//! and the seats are drawn smaller than a real cabin's to keep the whole scene a few screen-widths
//! wide (the 3D view's stage makes room for the whole body, and the screen has to stay big enough to
//! read and tap). Seams, perforations and textures are at real size.
//!
//! Everything is sized from the housing (`w` x `h` x `t`, mm) through one unit `u`, the mean of
//! its width and height, so a landscape, a portrait and an ultrawide unit each get a cabin in
//! proportion. Parts under [`Role::Detail`], minor rings and minor sculpts (stitches, dark keys,
//! bolts) are what [`super::Detail::Low`] leaves out.

use std::f32::consts::{FRAC_PI_2, PI, TAU};

use super::sculpt::{
    AXES, Form, Knurl, Sculpt, V3, add, along, at, circle, cross, dot, frame, length, normalize, place, rounded_polygon, scale, sub, sweep,
    turned,
};
use super::{Block, Corner, Ring, Role};

/// What the cabin is made of, to the scene.
pub(super) struct Cabin {
    pub blocks: Vec<Block>,
    pub rings: Vec<Ring>,
    pub sculpts: Vec<Sculpt>,
}

/// The unit the cabin is sized by: the housing's mean side, within what a real dash can be.
pub(super) fn unit(w: f32, h: f32) -> f32 {
    ((w + h) / 2.0).clamp(150.0, 300.0)
}

/// How far the dash reaches past the housing's side, in [`unit`]s (the door cards a little further).
pub(super) const SIDE_REACH: f32 = 0.85;
/// How far the crown reaches above the housing's top, in [`unit`]s (the windshield, its frame and
/// the headliner rise further, behind it).
pub(super) const UP_REACH: f32 = 0.22;
/// How far the floor reaches below the housing's bottom, in [`unit`]s.
pub(super) const DOWN_REACH: f32 = 0.45;
/// How far the cabin reaches toward the driver past the housing's face, in [`unit`]s: the console
/// and the seats' cushions run back to it.
pub(super) const FRONT_REACH: f32 = 1.1;
/// The cluster glass's width over its height: its dials are drawn from the block's UVs, so the
/// scene's shader holds the same number (`CLUSTER_ASPECT` in scene.wgsl).
pub const CLUSTER_ASPECT: f32 = 2.6;
/// The windshield leans back this far, radians.
const RAKE: f32 = 0.55;
/// The contrast thread's stitch pitch, mm.
const PITCH: f32 = 3.2;

fn round(radius: f32) -> Corner {
    Corner { radius, exponent: 2.0 }
}

#[derive(Default)]
struct Builder {
    blocks: Vec<Block>,
    rings: Vec<Ring>,
    sculpts: Vec<Sculpt>,
    /// Whether what is added now is a minor part (Low detail leaves it out).
    minor: bool,
}

impl Builder {
    fn block(&mut self, role: Role, center: V3, size: V3, radius: f32, bevel: f32) {
        self.blocks.push(Block::new(role, center, size, round(radius), bevel));
    }

    /// A round part (a knob, a hub): a block whose corners are its half width.
    fn disc(&mut self, role: Role, center: V3, diameter: f32, depth: f32, bevel: f32) {
        self.block(role, center, [diameter, diameter, depth], diameter / 2.0, bevel);
    }

    fn push(&mut self, role: Role, form: Form) {
        self.sculpts.push(Sculpt { role, minor: self.minor, form });
    }

    /// Whatever `f` adds, as minor parts.
    fn small(&mut self, f: impl FnOnce(&mut Builder)) {
        let was = self.minor;
        self.minor = true;
        f(self);
        self.minor = was;
    }

    /// A rounded box in `axes`, darker toward its back by `ao`.
    #[allow(clippy::too_many_arguments)]
    fn slab(&mut self, role: Role, center: V3, axes: [V3; 3], size: V3, radius: f32, bevel: f32, ao: f32) {
        self.push(role, Form::Slab { center, axes, size, radius, bevel, ao });
    }

    /// A rounded box in the body's axes.
    fn bar(&mut self, role: Role, center: V3, size: V3, radius: f32, bevel: f32) {
        self.slab(role, center, AXES, size, radius, bevel, 0.6);
    }

    fn lathe(&mut self, role: Role, center: V3, axes: [V3; 3], profile: Vec<[f32; 2]>, segments: u32, knurl: Option<Knurl>) {
        self.push(role, Form::Lathe { center, axes, profile, segments, knurl, ao: [0.45, 1.0] });
    }

    fn loft(&mut self, role: Role, sections: Vec<Vec<V3>>, ao: Vec<f32>) {
        self.push(role, Form::Loft { sections, ao });
    }

    /// A round tube of `radius` along `path`, `sides` round.
    fn tube(&mut self, role: Role, path: &[V3], radius: f32, sides: usize) {
        self.loft(role, transported(path, &circle(radius, sides)), Vec::new());
    }

    /// A row of contrast stitches along `path`, each point with the normal of the surface there,
    /// standing a hair proud of it.
    fn stitches(&mut self, path: &[(V3, V3)]) {
        let points: Vec<V3> = path.iter().map(|p| p.0).collect();
        self.small(|b| {
            for (p, dir) in along(&points, PITCH) {
                // The normal of the nearest path point.
                let n = path.iter().min_by(|a, b| length(sub(a.0, p)).total_cmp(&length(sub(b.0, p)))).map_or([0.0, 0.0, 1.0], |q| q.1);
                let axes = frame(dir, n);
                b.slab(Role::Stitch, add(p, scale(axes[2], 0.12)), axes, [PITCH * 0.62, 0.7, 0.5], 0.3, 0.2, 1.0);
            }
        });
    }

    /// A ring: an annulus `inner` to `outer` mm round local z, `height` tall from z = 0, ridged
    /// round its outside when `ridges` is more than 0.
    #[allow(clippy::too_many_arguments)]
    fn ring(&mut self, role: Role, center: V3, axes: [V3; 3], inner: f32, outer: f32, height: f32, ridges: u32) {
        let n = 3;
        let r = (0.35 * height).min(0.3 * (outer - inner));
        let profile: Vec<[f32; 2]> = rounded_polygon(&[[outer, 0.0], [outer, height], [inner, height], [inner, 0.0]], &[r; 4], n);
        // The outer wall runs from the first corner's last point to the second's first.
        let knurl = (ridges > 0).then(|| Knurl { count: ridges, depth: (0.06 * (outer - inner)).clamp(0.15, 0.6), rows: [n - 1, n] });
        let segments = if ridges > 0 { ridges * 4 } else { 64 };
        self.lathe(role, center, axes, profile, segments, knurl);
    }

    /// A round button: a disc `radius` mm, `height` tall from z = 0, its top domed by `dome`.
    fn button(&mut self, role: Role, center: V3, axes: [V3; 3], radius: f32, height: f32, dome: f32) {
        let e = (0.2 * radius).min(0.4 * height);
        let profile = vec![
            [0.0, 0.0],
            [radius, 0.0],
            [radius, 0.0],
            [radius, height - e],
            [radius - 0.3 * e, height - 0.2 * e],
            [radius - e, height],
            [0.5 * radius, height + 0.75 * dome],
            [0.0, height + dome],
        ];
        self.lathe(role, center, axes, profile, 32, None);
    }

    /// A panel: the convex outline `poly` (x, y) standing from `z0` to `z1`, its front edge cut to a
    /// `bevel` mm facet, every edge crisp.
    fn prism(&mut self, role: Role, poly: &[[f32; 2]], z0: f32, z1: f32, bevel: f32) {
        let at_z = |outline: &[[f32; 2]], z: f32| place(&hard(outline), [0.0, 0.0, z], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]);
        let sections = vec![at_z(poly, z0), at_z(poly, z1 - bevel), at_z(&inset(poly, bevel), z1)];
        self.loft(role, sections, Vec::new());
    }

    /// A faceted block: a `size` box round `center` in `axes`, the corners of its outline cut by
    /// `chamfer` and its front (local +z) edge cut to a facet as deep, every edge crisp, darker
    /// toward its foot (local -y).
    fn chamfered(&mut self, role: Role, center: V3, axes: [V3; 3], size: V3, chamfer: f32) {
        let [hx, hy, hz] = size.map(|s| s / 2.0);
        let c = chamfer.min(0.45 * hx).min(0.45 * hy).min(hz);
        let outline = |k: f32| facet(&[[hx - k, hy - k], [k - hx, hy - k], [k - hx, k - hy], [hx - k, k - hy]], c);
        let ring = |k: f32, z: f32| place(&outline(k), at(center, &axes, [0.0, 0.0, z]), axes[0], axes[1]);
        let ao = outline(0.0).iter().map(|p| 0.55 + 0.45 * (p[1] + hy) / (2.0 * hy)).collect();
        let mid = ring(0.0, hz - c);
        self.loft(role, vec![ring(0.0, -hz), mid.clone(), mid, ring(0.7 * c, hz)], ao);
    }

    /// A grid of small square keys, `cols` x `rows` of them `pitch` apart round `center`, standing
    /// out of the plane of `axes`: most lit amber, one in seven red, one in three dark (`seed` turns
    /// which).
    #[allow(clippy::too_many_arguments)]
    fn keys(&mut self, center: V3, axes: [V3; 3], cols: usize, rows: usize, pitch: f32, seed: usize) {
        let size = 0.72 * pitch;
        for j in 0..rows {
            for i in 0..cols {
                let k = seed + j * cols + i;
                let role = if k % 7 == 3 {
                    Role::Accent
                } else if k % 3 == 1 {
                    Role::Detail
                } else {
                    Role::Light
                };
                let x = (i as f32 - (cols as f32 - 1.0) / 2.0) * pitch;
                let y = ((rows as f32 - 1.0) / 2.0 - j as f32) * pitch;
                let p = at(center, &axes, [x, y, 0.2 * size]);
                let key = |b: &mut Builder| b.slab(role, p, axes, [size, size, 0.4 * size], 0.1 * size, 0.1 * size, 0.8);
                if role == Role::Detail { self.small(key) } else { key(self) }
            }
        }
    }

    /// A segmented readout on a gloss window: `n` segments `tall` along `len` of `axes[0]` round
    /// `center`, the first `lit` shining in `role`, the rest dark (a VFD's unlit cells).
    #[allow(clippy::too_many_arguments)]
    fn readout(&mut self, center: V3, axes: [V3; 3], len: f32, tall: f32, n: usize, lit: usize, role: Role) {
        self.slab(Role::GlossBlack, center, axes, [len + 0.6 * tall, 1.8 * tall, 1.0], 0.2 * tall, 0.3, 0.8);
        let pitch = len / n as f32;
        for k in 0..n {
            let p = at(center, &axes, [-len / 2.0 + pitch * (k as f32 + 0.5), 0.0, 0.55]);
            let r = if k < lit { role } else { Role::Detail };
            let cell = |b: &mut Builder| b.slab(r, p, axes, [0.68 * pitch, tall, 0.4], 0.05 * pitch.min(tall), 0.1, 1.0);
            if k < lit { cell(self) } else { self.small(cell) }
        }
    }

    /// A slatted vent `size` (across, tall) round `center`, facing `axes[2]`: a dark throat, a
    /// gunmetal surround `rim` wide, and `n` thin horizontal slats tipped toward the cabin.
    fn vent(&mut self, center: V3, axes: [V3; 3], size: [f32; 2], n: usize, rim: f32) {
        let [vw, vh] = size;
        self.slab(Role::Trim, at(center, &axes, [0.0, 0.0, -1.5]), axes, [vw, vh, 3.0], 0.4, 0.3, 0.4);
        for s in [-1.0f32, 1.0] {
            self.slab(Role::Titanium, at(center, &axes, [0.0, s * (vh + rim) / 2.0, 0.6]), axes, [vw + 2.0 * rim, rim, 2.6], 0.3, 0.5, 0.7);
            self.slab(
                Role::Titanium,
                at(center, &axes, [s * (vw + rim) / 2.0, 0.0, 0.35]),
                axes,
                [rim * 0.96, vh + 1.9 * rim, 2.3],
                0.3,
                0.5,
                0.7,
            );
        }
        let pitch = vh / n as f32;
        let tip = frame(axes[0], add(scale(axes[1], 0.93), scale(axes[2], 0.37)));
        for k in 0..n {
            let y = -vh / 2.0 + pitch * (k as f32 + 0.5);
            self.slab(Role::Titanium, at(center, &axes, [0.0, y, -0.4]), tip, [vw - 0.4, 2.2, 0.45], 0.15, 0.15, 0.6);
        }
    }

    /// A machined hex bolt head `across` mm across its flats, standing out of the plane whose
    /// normal is `axes[2]`, on a washer.
    fn bolt(&mut self, center: V3, axes: [V3; 3], across: f32) {
        self.small(|b| {
            let r = across / 3f32.sqrt();
            let hex: Vec<[f32; 2]> = (0..6).map(|k| polar(r, k as f32 * TAU / 6.0 + PI / 6.0)).collect();
            let h = 0.55 * across;
            let at_z = |outline: &[[f32; 2]], z: f32| place(&hard(outline), at(center, &axes, [0.0, 0.0, z]), axes[0], axes[1]);
            let top = shrunk(&hex, 0.82);
            b.loft(Role::Metal, vec![at_z(&hex, 0.25 * h), at_z(&hex, 0.85 * h), at_z(&top, h)], Vec::new());
            let washer = vec![
                [0.0, 0.0],
                [0.62 * across, 0.0],
                [0.62 * across, 0.0],
                [0.62 * across, 0.25 * h],
                [0.62 * across, 0.25 * h],
                [0.0, 0.25 * h],
            ];
            b.lathe(Role::Titanium, center, axes, washer, 24, None);
        });
    }
}

/// Sections of `outline` along `path`, each across the path there, carried along it without
/// twisting (a rotation-minimizing frame): a tube's sections stay true round any bend.
fn transported(path: &[V3], outline: &[[f32; 2]]) -> Vec<Vec<V3>> {
    let n = path.len();
    let tangent = |i: usize| normalize(sub(path[(i + 1).min(n - 1)], path[i.saturating_sub(1)]));
    let t0 = tangent(0);
    let seed = if t0[0].abs() < 0.9 { [1.0, 0.0, 0.0] } else { [0.0, 1.0, 0.0] };
    let mut normal = normalize(sub(seed, scale(t0, dot(seed, t0))));
    (0..n)
        .map(|i| {
            let t = tangent(i);
            normal = normalize(sub(normal, scale(t, dot(normal, t))));
            place(outline, path[i], normal, cross(t, normal))
        })
        .collect()
}

fn polar(r: f32, a: f32) -> [f32; 2] {
    [r * a.cos(), r * a.sin()]
}

/// Every point of `outline` twice: a crease at each, so its faces are flat facets.
fn hard(outline: &[[f32; 2]]) -> Vec<[f32; 2]> {
    outline.iter().flat_map(|p| [*p, *p]).collect()
}

/// A faceted outline through `corners`, each corner cut by a `chamfer` mm facet, every edge crisp.
fn facet(corners: &[[f32; 2]], chamfer: f32) -> Vec<[f32; 2]> {
    hard(&rounded_polygon(corners, &vec![chamfer; corners.len()], 2))
}

/// A convex outline moved in by `d` mm on every side (either winding).
fn inset(poly: &[[f32; 2]], d: f32) -> Vec<[f32; 2]> {
    let n = poly.len();
    let area: f32 = (0..n).map(|i| poly[i][0] * poly[(i + 1) % n][1] - poly[(i + 1) % n][0] * poly[i][1]).sum();
    let side = if area >= 0.0 { 1.0 } else { -1.0 };
    // Each edge's inward normal, then each corner where its two moved edges meet.
    let inward = |i: usize| {
        let (a, b) = (poly[i], poly[(i + 1) % n]);
        let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
        let l = dx.hypot(dy).max(1e-9);
        [-dy / l * side, dx / l * side]
    };
    (0..n)
        .map(|i| {
            let (m0, m1) = (inward((i + n - 1) % n), inward(i));
            let bis = [m0[0] + m1[0], m0[1] + m1[1]];
            let k = (bis[0] * m1[0] + bis[1] * m1[1]).max(0.2);
            [poly[i][0] + bis[0] * d / k, poly[i][1] + bis[1] * d / k]
        })
        .collect()
}

/// An open path with its inner corners rounded by `r` mm, `n` points each.
fn rounded_path(points: &[V3], r: f32, n: usize) -> Vec<V3> {
    let mut out = vec![points[0]];
    for w in points.windows(3) {
        let (a, c, b) = (w[0], w[1], w[2]);
        let rr = r.min(length(sub(a, c)) * 0.45).min(length(sub(b, c)) * 0.45);
        let p = add(c, scale(normalize(sub(a, c)), rr));
        let q = add(c, scale(normalize(sub(b, c)), rr));
        for j in 0..n {
            let t = j as f32 / (n - 1) as f32;
            out.push(add(add(scale(p, (1.0 - t) * (1.0 - t)), scale(c, 2.0 * t * (1.0 - t))), scale(q, t * t)));
        }
    }
    out.push(points[points.len() - 1]);
    out
}

/// A cubic Bézier from `p[0]` to `p[3]` pulled toward `p[1]` and `p[2]`, in `k` steps.
fn bezier(p: [V3; 4], k: usize) -> Vec<V3> {
    (0..=k)
        .map(|i| {
            let t = i as f32 / k as f32;
            let s = 1.0 - t;
            let w = [s * s * s, 3.0 * s * s * t, 3.0 * s * t * t, t * t * t];
            add(add(scale(p[0], w[0]), scale(p[1], w[1])), add(scale(p[2], w[2]), scale(p[3], w[3])))
        })
        .collect()
}

/// A point along a closed 2D outline, `dist` mm on from point `from`, and the outline's outward
/// normal there (the outline runs counter-clockwise).
fn walk(outline: &[[f32; 2]], from: usize, dist: f32) -> ([f32; 2], [f32; 2]) {
    let n = outline.len();
    let mut left = dist;
    let mut i = from;
    loop {
        let (a, b) = (outline[i % n], outline[(i + 1) % n]);
        let d = [b[0] - a[0], b[1] - a[1]];
        let len = d[0].hypot(d[1]).max(1e-9);
        let normal = [d[1] / len, -d[0] / len];
        if left <= len || i >= from + n {
            let t = (left / len).min(1.0);
            return ([a[0] + d[0] * t, a[1] + d[1] * t], normal);
        }
        left -= len;
        i += 1;
    }
}

/// `outline` scaled about its own middle by `k`.
fn shrunk(outline: &[[f32; 2]], k: f32) -> Vec<[f32; 2]> {
    let n = outline.len() as f32;
    let c = outline.iter().fold([0.0, 0.0], |a, p| [a[0] + p[0] / n, a[1] + p[1] / n]);
    outline.iter().map(|p| [c[0] + (p[0] - c[0]) * k, c[1] + (p[1] - c[1]) * k]).collect()
}

/// A loft across x from `x0` to `x1` through a (z, y) outline `profile(x, t)` (t 0..1 across), its
/// two ends cut back within `round` mm: `steps` sections between.
fn across(x0: f32, x1: f32, steps: usize, round: f32, profile: &dyn Fn(f32, f32) -> Vec<[f32; 2]>) -> Vec<Vec<V3>> {
    let z_y = |outline: &[[f32; 2]], x: f32| place(outline, [x, 0.0, 0.0], [0.0, 0.0, 1.0], [0.0, 1.0, 0.0]);
    let mut out = Vec::with_capacity(steps + 3);
    out.push(z_y(&shrunk(&profile(x0, 0.0), 0.9), x0));
    for i in 0..=steps {
        let t = i as f32 / steps as f32;
        let x = x0 + round + (x1 - x0 - 2.0 * round) * t;
        out.push(z_y(&profile(x, t), x));
    }
    out.push(z_y(&shrunk(&profile(x1, 1.0), 0.9), x1));
    out
}

/// The point `t` of the way from `a` to `b`.
fn lerp2(a: [f32; 2], b: [f32; 2], t: f32) -> [f32; 2] {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t]
}

/// Where the pad overhangs the fascia, for a housing `w` x `h` x `t` mm: the height of its underside
/// and how far forward its nose reaches (y and z, mm), and the floor's height. The scene shades what
/// lies under the pad as in its shadow from the light through the windshield, washes the fascia
/// under it in the accent line's light, and darkens the footwell toward the floor.
pub(super) fn overhang(w: f32, h: f32, t: f32) -> [f32; 3] {
    let u = unit(w, h);
    [h / 2.0 + 0.07 * u, t / 2.0 + 0.07 * u, -h / 2.0 - DOWN_REACH * u]
}

/// The cabin's measures, mm, for a housing `w` x `h` with its screen face at `zf`.
#[derive(Clone, Copy)]
struct Dims {
    w: f32,
    u: f32,
    zf: f32,
    top: f32,
    bottom: f32,
    /// The dash's half width.
    reach: f32,
    /// The pad's crown and underside.
    crown: f32,
    pad_low: f32,
    floor: f32,
    /// The pad's nose, the back of the dash, the front of the scene (toward the driver).
    lip: f32,
    back: f32,
    front: f32,
    /// The bulkhead's face, a little behind the glass.
    face: f32,
    /// The console's half width and its top.
    tunnel: f32,
    tunnel_top: f32,
}

/// The cabin round a housing `w` x `h` x `t` mm, its screen face at z = t/2, centered on the origin.
pub(super) fn cabin(w: f32, h: f32, t: f32) -> Cabin {
    let u = unit(w, h);
    let (zf, top, bottom) = (t / 2.0, h / 2.0, -h / 2.0);
    let d = Dims {
        w,
        u,
        zf,
        top,
        bottom,
        reach: w / 2.0 + SIDE_REACH * u,
        crown: top + UP_REACH * u,
        pad_low: top + 0.07 * u,
        floor: bottom - DOWN_REACH * u,
        lip: zf + 0.07 * u,
        back: -0.6 * u,
        front: zf + FRONT_REACH * u,
        face: zf - 9.0,
        tunnel: 0.25 * u + 0.15 * w,
        tunnel_top: bottom - 0.29 * u,
    };
    let mut b = Builder::default();
    // The bulkhead the dash is built on: a dark panel, its face a little behind the glass, which
    // stands through it. It is what shows through every shut line.
    b.block(Role::Trim, [0.0, (d.crown + d.floor) / 2.0, d.face - 8.0], [2.0 * d.reach, d.crown - d.floor, 16.0], 0.04 * u, 2.0);

    pad(&mut b, &d);
    let cl = binnacle(&mut b, &d);
    yoke(&mut b, &d, cl);
    head_unit_bezel(&mut b, &d, h);
    wraps(&mut b, &d);
    passenger(&mut b, &d);
    driver(&mut b, &d, cl);
    stack(&mut b, &d);
    console(&mut b, &d);
    side_module(&mut b, &d);
    doors(&mut b, &d);
    floor(&mut b, &d, cl);
    for x in [cl.center[0], -cl.center[0]] {
        seat(&mut b, &d, x);
    }
    glasshouse(&mut b, &d);
    Cabin { blocks: b.blocks, rings: b.rings, sculpts: b.sculpts }
}

/// The pad across the top of the dash: a faceted wedge in matte suede (no glare in the glass) whose nose juts furthest
/// over the driver (the binnacle's brow) and least over the display, its top slanting back to the
/// windshield; the cabin's one yellow line along the nose's crease, and stitches up its face.
fn pad(b: &mut Builder, d: &Dims) {
    let Dims { w, u, reach, crown, pad_low, lip, back, .. } = *d;
    let corners = |forward: f32| {
        [
            [lip - 0.03 * u + forward, pad_low],
            [lip + 0.012 * u + forward, pad_low + 0.032 * u],
            [lip - 0.035 * u + 0.6 * forward, crown - 0.012 * u],
            [lip - 0.1 * u + 0.4 * forward, crown],
            [back + 0.06 * u, crown - 0.075 * u],
            [back, crown - 0.08 * u],
            [back, pad_low],
        ]
    };
    // The nose: well forward over the driver, back over the display, between over the passenger,
    // stepping from one to the next in a short ramp.
    let ramp = |x: f32, at: f32| ((x - at) / (0.06 * u)).clamp(-1.0, 1.0) * 0.5 + 0.5;
    let forward = |x: f32| {
        let driver = 0.05 * u * (1.0 - ramp(x, -w / 2.0 - 0.04 * u));
        let passenger = 0.012 * u * ramp(x, w / 2.0 + 0.06 * u);
        driver + passenger - 0.006 * u
    };
    let profile = |x: f32, _: f32| facet(&corners(forward(x)), 0.006 * u);
    let ao: Vec<f32> = profile(0.0, 0.0).iter().map(|p| (0.35 + 1.1 * (p[1] - pad_low) / (crown - pad_low)).clamp(0.35, 1.0)).collect();
    b.loft(Role::Suede, across(-reach, reach, 72, 0.01 * u, &profile), ao);
    // The line along the nose's crease, a hair proud of it.
    let xs = |i: usize, k: usize| -reach + 0.02 * u + (2.0 * reach - 0.04 * u) * i as f32 / k as f32;
    let crease: Vec<V3> = (0..=72)
        .map(|i| {
            let x = xs(i, 72);
            let c = corners(forward(x))[1];
            [x, c[1], c[0] + 0.3]
        })
        .collect();
    b.tube(Role::Neon, &crease, 0.6, 10);
    // Two rows of stitches up the nose's upper face.
    for k in [0.3, 0.42] {
        let row: Vec<(V3, V3)> = (0..=72)
            .map(|i| {
                let x = xs(i, 72);
                let c = corners(forward(x));
                let p = lerp2(c[1], c[2], k);
                let dd = [c[2][0] - c[1][0], c[2][1] - c[1][1]];
                let l = dd[0].hypot(dd[1]);
                ([x, p[1], p[0]], [0.0, -dd[0] / l, dd[1] / l])
            })
            .collect();
        b.stitches(&row);
    }
}

/// Where the cluster is: its center.
#[derive(Clone, Copy)]
struct Cluster {
    center: V3,
}

/// The binnacle over the driver's side: a faceted matte box standing proud of the dash under the
/// pad's brow, the cluster's glass on a gloss frame in its face, a gunmetal visor over it, gunmetal
/// cheeks bolted to its sides carrying a knurled knob ringed in amber each, and a row of square lamps
/// along its lip.
fn binnacle(b: &mut Builder, d: &Dims) -> Cluster {
    let Dims { w, u, top, zf, pad_low, .. } = *d;
    let cx = -(w / 2.0 + 0.41 * u);
    let size = [CLUSTER_ASPECT * 0.19 * u, 0.19 * u];
    let cy = top - 0.065 * u;
    let cz = zf + 0.045 * u;
    b.block(Role::GlossBlack, [cx, cy, cz], [size[0] + 0.02 * u, size[1] + 0.02 * u, 3.0], 0.012 * u, 0.8);
    b.block(Role::Gauge, [cx, cy, cz + 1.6], [size[0], size[1], 0.8], 0.008 * u, 0.2);
    // The housing: from under the glass up into the pad, its face just behind the frame.
    let (y0, y1) = (cy - size[1] / 2.0 - 0.075 * u, pad_low - 0.5);
    let (hw, depth) = (size[0] + 0.07 * u, 0.2 * u);
    let hc = [cx, (y0 + y1) / 2.0, cz - 1.5 - depth / 2.0];
    b.chamfered(Role::Trim, hc, AXES, [hw, y1 - y0, depth], 0.016 * u);
    // The visor: a gunmetal plate jutting over the glass, its front drooping.
    b.chamfered(
        Role::Titanium,
        [cx, y1 - 0.006 * u, cz + 0.012 * u],
        turned(-0.1, 0.0, 0.0),
        [hw + 0.03 * u, 0.016 * u, 0.09 * u],
        0.006 * u,
    );
    // The lamps along the lip, under the glass.
    b.keys([cx, cy - size[1] / 2.0 - 0.04 * u, cz - 1.5], AXES, 9, 1, 0.034 * u, 2);
    // The cheek toward the display: a faceted pod with a knob ringed in light and two bolts.
    {
        let s = 1.0f32;
        let pc = [cx + s * (hw / 2.0 + 0.045 * u), (y0 + y1) / 2.0 - 0.01 * u, cz - 0.04 * u];
        let toward = turned(0.0, -s * 0.35, 0.0);
        b.chamfered(Role::Titanium, pc, toward, [0.09 * u, y1 - y0 - 0.03 * u, 0.1 * u], 0.012 * u);
        let face = at(pc, &toward, [0.0, -0.02 * u, 0.05 * u]);
        b.ring(Role::Light, face, toward, 0.026 * u, 0.031 * u, 0.003 * u, 0);
        b.ring(Role::Metal, face, toward, 0.012 * u, 0.024 * u, 0.026 * u, 30);
        b.button(Role::GlossBlack, at(face, &toward, [0.0, 0.0, 0.002 * u]), toward, 0.0125 * u, 0.025 * u, 0.003 * u);
        for dy in [-1.0, 1.0] {
            b.bolt(at(pc, &toward, [0.0, dy * 0.5 * (y1 - y0 - 0.06 * u) + 0.02 * u, 0.05 * u]), toward, 0.014 * u);
        }
        b.small(|b| b.bar(Role::Light, at(face, &toward, [0.0, 0.0255 * u, 0.0265 * u]), [1.0, 0.007 * u, 0.6], 0.3, 0.1));
    }
    Cluster { center: [cx, cy, cz] }
}

/// The yoke in front of the cluster's lower half, leaning back: an open-topped rim of a chunky
/// faceted section, perforated grips and a carbon bar across its bottom; gunmetal spokes carrying
/// gloss button pads, keys and knurled rollers; a boxy gunmetal hub with a gloss face (no mark on
/// it); carbon paddles behind the grips; the column it stands on.
fn yoke(b: &mut Builder, d: &Dims, cl: Cluster) {
    let Dims { u, zf, floor, .. } = *d;
    let lean: f32 = 0.30;
    let axes = turned(lean, 0.0, 0.0);
    // On a short unit the yoke stands no lower than its bottom bar clears the floor.
    let wc = [cl.center[0], (cl.center[1] - 0.46 * u).max(floor + 0.36 * u), zf + 0.36 * u];
    let on = |dx: f32, dy: f32, dz: f32| at(wc, &axes, [dx, dy, dz]);
    let r = 0.345 * u;
    let tube = 0.056 * u;
    // The rim's centerline: up from the bottom bar's corners to horns that turn in at the top.
    let corners = [[-0.8, 0.46], [-1.0, 0.3], [-1.0, -0.36], [-0.7, -0.74], [0.7, -0.74], [1.0, -0.36], [1.0, 0.3], [0.8, 0.46]]
        .map(|[x, y]| on(x * r, y * r, 0.0));
    let path = rounded_path(&corners, 0.12 * r, 5);
    // Its section: a chamfered block, deeper toward the driver than across.
    let section = facet(&[[0.8, 0.95], [-0.8, 0.95], [-0.8, -0.95], [0.8, -0.95]].map(|[a, c]| [a * tube, c * tube]), 0.3 * tube);
    b.loft(Role::Perforated, sweep(&path, &section, axes[2], &[]), Vec::new());
    // The carbon bar: a sleeve over the bottom run.
    let bottom: Vec<V3> = (0..=8).map(|i| on((-0.5 + i as f32 / 8.0) * 1.08 * r, -0.74 * r, 0.0)).collect();
    let bigger = |k: f32| -> Vec<[f32; 2]> { section.iter().map(|p| [p[0] * k, p[1] * k]).collect() };
    b.loft(Role::Carbon, sweep(&bottom, &bigger(1.06), axes[2], &[]), Vec::new());
    // Stitches up each grip's inner face.
    for side in [0..path.len() / 2 - 2, path.len() / 2 + 2..path.len()] {
        let row: Vec<(V3, V3)> = path[side].iter().map(|p| (add(*p, scale(axes[2], 0.96 * tube)), axes[2])).collect();
        b.stitches(&row);
    }

    // The spokes: gunmetal, from the hub to the grips, dished back toward the hub.
    let hub = [0.21 * u, 0.13 * u];
    for s in [-1.0f32, 1.0] {
        let sections: Vec<Vec<V3>> = (0..=8)
            .map(|i| {
                let k = i as f32 / 8.0;
                let dx = s * (hub[0] * 0.45 + (r - tube * 0.5 - hub[0] * 0.45) * k);
                let width = 0.09 * u + (0.06 * u - 0.09 * u) * k;
                let dz = -0.035 * u * (1.0 - k);
                let (a, c) = (0.012 * u, width / 2.0);
                let outline = facet(&[[a, c], [-a, c], [-a, -c], [a, -c]], 0.005 * u);
                place(&outline, on(dx, -0.02 * u - 0.012 * u * k, dz), axes[2], axes[1])
            })
            .collect();
        b.loft(Role::Titanium, sections, Vec::new());
        // The gloss button pad on the spoke, its keys, a knurled roller.
        let px = s * (hub[0] / 2.0 + 0.06 * u);
        let pad_z = -0.035 * u * 0.55 + 0.012 * u;
        b.slab(Role::GlossBlack, on(px, -0.022 * u, pad_z), axes, [0.1 * u, 0.07 * u, 0.006 * u], 0.004 * u, 0.6, 0.7);
        b.small(|b| {
            for (i, j) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                let p = on(px + s * (-0.025 * u + 0.025 * u * i as f32), -0.022 * u + 0.016 * u - 0.032 * u * j as f32, pad_z + 0.003 * u);
                b.slab(Role::Detail, p, axes, [0.018 * u, 0.018 * u, 0.006 * u], 0.003 * u, 0.15, 0.8);
            }
            let roller = frame(axes[1], axes[0]);
            b.ring(Role::Metal, on(px + s * 0.036 * u, -0.022 * u, pad_z + 0.008 * u), roller, 0.5, 0.012 * u, 0.008 * u, 18);
        });
        // The paddles behind the grips, cut square at their outer ends.
        let paddle = turned(lean, 0.0, s * 0.3);
        let blade: Vec<[f32; 2]> =
            [[0.12, 0.035], [-0.12, 0.035], [-0.12, -0.035], [0.12, -0.035]].iter().map(|&[x, y]| [s * x * u, y * u]).collect();
        let pc = on(s * r * 0.8, 0.16 * r, -tube - 0.022 * u);
        let at_z = |z: f32, k: f32| place(&hard(&shrunk(&blade, k)), at(pc, &paddle, [0.0, 0.0, z]), paddle[0], paddle[1]);
        b.loft(Role::Carbon, vec![at_z(-0.004 * u, 1.0), at_z(0.003 * u, 1.0), at_z(0.004 * u, 0.94)], Vec::new());
    }
    // The hub: a faceted gunmetal box, a gloss face with four dark keys, bolts at its corners.
    let hc = on(0.0, -0.02 * u, -0.02 * u);
    b.chamfered(Role::Titanium, hc, axes, [hub[0], hub[1], 0.05 * u], 0.016 * u);
    let face = on(0.0, -0.02 * u, 0.006 * u);
    b.slab(Role::GlossBlack, face, axes, [hub[0] - 0.05 * u, hub[1] - 0.045 * u, 0.006 * u], 0.006 * u, 0.6, 0.8);
    b.small(|b| {
        for (i, j) in [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
            b.slab(
                Role::Detail,
                at(face, &axes, [i * 0.016 * u, j * 0.014 * u, 0.004 * u]),
                axes,
                [0.022 * u, 0.018 * u, 0.006 * u],
                0.003 * u,
                0.15,
                0.8,
            );
        }
    });
    for (sx, sy) in [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
        b.bolt(at(face, &axes, [sx * (hub[0] / 2.0 - 0.018 * u), sy * (hub[1] / 2.0 - 0.016 * u), -0.002 * u]), axes, 0.013 * u);
    }
    // The column: a gunmetal shroud back into the dash, and its knurled collar.
    let column: Vec<V3> = (0..=4).map(|i| on(0.0, -0.02 * u, -0.045 * u - 0.075 * i as f32 * u)).collect();
    b.tube(Role::Titanium, &column, 0.05 * u, 8);
    b.ring(Role::Metal, on(0.0, -0.02 * u, -0.07 * u), frame(axes[0], axes[2]), 0.044 * u, 0.056 * u, 0.014 * u, 40);
}

/// The head unit's frame: gunmetal round it, a hair behind the glass, steel bars round that,
/// braces bolted at its four corners, and the stalk it floats on.
fn head_unit_bezel(b: &mut Builder, d: &Dims, h: f32) {
    let Dims { w, u, zf, face, .. } = *d;
    b.block(Role::Titanium, [0.0, 0.0, zf - 3.6], [w + 6.0, h + 6.0, 6.0], 3.5, 0.8);
    for s in [-1.0, 1.0] {
        b.bar(Role::Metal, [0.0, s * (h / 2.0 + 3.9), zf - 2.4], [w + 10.0, 2.2, 3.4], 1.0, 0.7);
        b.bar(Role::Metal, [s * (w / 2.0 + 3.9), 0.0, zf - 2.4], [2.2, h + 9.4, 3.4], 1.0, 0.7);
    }
    b.bar(Role::Trim, [0.0, 0.0, (zf - 6.6 + face) / 2.0], [0.5 * w, 0.4 * h, zf - 6.6 - face + 2.0], 0.04 * u, 1.0);
    // The corner braces: gunmetal triangles across each corner, each with a bolt.
    let leg = 0.05 * u;
    for (sx, sy) in [(-1.0f32, -1.0f32), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
        let c = [sx * (w / 2.0 + 7.0), sy * (h / 2.0 + 7.0)];
        let poly = [[c[0], c[1]], [c[0] - sx * leg, c[1]], [c[0], c[1] - sy * leg]];
        b.prism(Role::Titanium, &poly, zf - 5.0, zf - 0.6, 0.6);
        b.bolt([c[0] - sx * 0.3 * leg, c[1] - sy * 0.3 * leg, zf - 0.6], AXES, 0.016 * u);
    }
}

/// The dash's ends, where it wraps round toward the doors: a faceted leather pod at each end, its
/// face turned in toward the cabin, a slatted vent in it.
fn wraps(b: &mut Builder, d: &Dims) {
    let Dims { u, zf, reach, pad_low, bottom, .. } = *d;
    for s in [-1.0f32, 1.0] {
        let (y0, y1) = (bottom - 0.1 * u, pad_low + 0.02 * u);
        let toward = turned(0.0, -s * 0.55, 0.0);
        let c = [s * (reach - 0.085 * u), (y0 + y1) / 2.0, zf + 0.04 * u];
        b.chamfered(Role::Leather, c, toward, [0.16 * u, y1 - y0, 0.18 * u], 0.02 * u);
        let vc = at(c, &toward, [0.0, 0.2 * (y1 - y0), 0.09 * u + 0.4]);
        b.vent(vc, toward, [0.11 * u, 0.07 * u], 6, 0.01 * u);
        // A steel seam where the pod meets the dash, and two bolts.
        b.small(|b| {
            for dy in [-0.3, 0.05] {
                b.bolt(at(c, &toward, [-s * 0.06 * u, dy * (y1 - y0), 0.09 * u]), toward, 0.013 * u);
            }
        });
    }
}

/// The passenger's side: a gunmetal panel under the pad with a long slatted vent, a ribbed
/// glovebox under it with a steel pull and a small amber readout, bolts at the panel's corners, a
/// ribbed knee pad.
fn passenger(b: &mut Builder, d: &Dims) {
    let Dims { w, u, reach, top, bottom, zf, face, pad_low, .. } = *d;
    let x0 = w / 2.0 + 5.5;
    let x1 = reach - 0.012 * u;
    let fz = zf - 1.0;
    let gap = 0.012 * u;
    let split = (top - 0.17 * u).max(bottom + 0.12 * u);
    let glove_low = (bottom - 0.03 * u).min(split - gap - 0.08 * u);
    b.prism(Role::Titanium, &[[x0, split], [x1, split], [x1, pad_low - 0.5], [x0, pad_low - 0.5]], face, fz, 0.01 * u);
    b.prism(Role::Ribbed, &[[x0, glove_low], [x1, glove_low], [x1, split - gap], [x0, split - gap]], face, fz, 0.012 * u);
    for (x, y) in [(x0 + 0.025 * u, pad_low - 0.025 * u), (x0 + 0.025 * u, split + 0.025 * u)] {
        b.bolt([x, y, fz], AXES, 0.016 * u);
    }
    // The long vent across the panel, clear of the pod at the dash's end.
    let (v0, v1) = (x0 + 0.05 * u, reach - 0.2 * u);
    if v1 - v0 > 0.1 * u {
        let vh = (pad_low - split - 0.05 * u).min(0.07 * u);
        b.vent([(v0 + v1) / 2.0, (split + pad_low) / 2.0, fz + 0.4], AXES, [v1 - v0, vh], 5, 0.01 * u);
    }
    // The glovebox's pull along its top, and an amber readout beside it.
    let py = split - gap - 0.035 * u;
    b.bar(Role::Metal, [x0 + 0.45 * (x1 - x0), py, fz + 0.012 * u], [0.18 * u, 0.014 * u, 0.01 * u], 0.005 * u, 0.6);
    b.readout([x0 + 0.13 * u, py, fz + 0.4], AXES, 0.14 * u, 0.012 * u, 9, 6, Role::Light);

    // The knee pad: a ribbed bolster under the glovebox, stitched along its top.
    knee_pad(b, u, x0 + 0.02 * u, x1 - 0.13 * u, bottom - 0.05 * u, bottom - 0.2 * u, zf + 0.03 * u, face);
}

/// A ribbed knee pad across x from `x0` to `x1`, `top` to `low`, standing out to `front` in
/// facets, stitched along its top.
#[allow(clippy::too_many_arguments)]
fn knee_pad(b: &mut Builder, u: f32, x0: f32, x1: f32, top: f32, low: f32, front: f32, face: f32) {
    let corners = [[face, low], [front - 0.03 * u, low], [front, (top + low) / 2.0 + 0.02 * u], [front - 0.012 * u, top], [face, top]];
    let section = facet(&corners, 0.008 * u);
    let ao: Vec<f32> = section.iter().map(|p| (0.4 + 0.7 * (p[1] - low) / (top - low)).clamp(0.4, 1.0)).collect();
    b.loft(Role::Ribbed, across(x0, x1, 12, 0.006 * u, &|_, _| section.clone()), ao);
    let row: Vec<(V3, V3)> = (0..=24)
        .map(|i| {
            let x = x0 + 0.02 * u + (x1 - x0 - 0.04 * u) * i as f32 / 24.0;
            let (p, nrm) = walk(&corners, 3, 0.012 * u);
            ([x, p[1], p[0]], [0.0, nrm[1], nrm[0]])
        })
        .collect();
    b.stitches(&row);
}

/// The driver's side: the leather fascia behind the binnacle, a gunmetal switch panel of lit keys
/// beside the column, a ribbed knee bolster, the cable run from under the binnacle down to the floor
/// and back along the tunnel, and the footwell's steel pedals.
fn driver(b: &mut Builder, d: &Dims, cl: Cluster) {
    let Dims { w, u, reach, bottom, zf, face, pad_low, floor, tunnel, front, .. } = *d;
    let (x0, x1) = (-reach + 0.012 * u, -w / 2.0 - 5.5);
    let fz = zf - 1.0;
    b.prism(
        Role::Leather,
        &[[x0, bottom - 0.03 * u], [x1, bottom - 0.03 * u], [x1, pad_low - 0.5], [x0, pad_low - 0.5]],
        face,
        fz,
        0.01 * u,
    );
    knee_pad(b, u, x0 + 0.2 * u, x1 - 0.04 * u, bottom - 0.05 * u, bottom - 0.21 * u, zf + 0.05 * u, face);
    // The switch panel inboard of the column: a gunmetal plate, two rows of keys, four bolts.
    let sp = [x1 - 0.1 * u, cl.center[1] - 0.2 * u, fz + 0.004 * u];
    b.chamfered(Role::Titanium, sp, AXES, [0.16 * u, 0.09 * u, 0.012 * u], 0.008 * u);
    b.keys(add(sp, [0.0, 0.0, 0.006 * u]), AXES, 4, 2, 0.032 * u, 5);
    for (sx, sy) in [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
        b.bolt([sp[0] + sx * 0.068 * u, sp[1] + sy * 0.033 * u, sp[2] + 0.006 * u], AXES, 0.01 * u);
    }
    // The cables: three from under the binnacle down the fascia, bellying out, to the floor, then
    // back along the tunnel's side in steel clips; one sleeved in the floor's orange.
    let cr = 0.0085 * u;
    let tx = -tunnel - 0.016 * u;
    for (k, role) in [Role::Detail, Role::Paint, Role::Detail].into_iter().enumerate() {
        let dx = (k as f32 - 1.0) * 2.3 * cr;
        let start = [x1 - 0.022 * u + dx, cl.center[1] - 0.1 * u, fz - 2.0];
        // Down the fascia to the floor, across to the tunnel's side, then back along it.
        let belly = 0.012 * u * (1.0 + 0.3 * k as f32);
        let y = floor + 0.012 * u + cr;
        let z = fz + belly + 0.02 * u;
        let mut points = vec![start, [start[0], y, z]];
        if (tx - start[0]).abs() > 0.06 * u {
            points.push([tx + dx, y, z]);
        }
        points.push([points[points.len() - 1][0], y, front - 0.5 * u]);
        let path = rounded_path(&points, 0.03 * u, 6);
        if role == Role::Detail {
            b.small(|b| b.tube(role, &path, cr, 10));
        } else {
            b.tube(role, &path, cr, 10);
        }
    }
    b.small(|b| {
        for z in [zf + 0.18 * u, zf + 0.34 * u] {
            b.slab(Role::Metal, [tx, floor + 0.02 * u + cr, z], AXES, [0.012 * u, 3.0 * cr, 7.0 * cr], 0.002 * u, 0.4, 0.8);
        }
    });
    // The pedals: a floor-hinged throttle, a wide brake on its arm, a dead pedal, rubber studs.
    let well = bottom - 0.23 * u;
    let cx = cl.center[0];
    let throttle = turned(0.45, 0.0, 0.0);
    let brake = turned(0.35, 0.0, 0.0);
    let pedal = |b: &mut Builder, c: V3, axes: [V3; 3], half: [f32; 2]| {
        let poly = facet(&[[half[0], half[1]], [-half[0], half[1]], [-half[0], -half[1]], [half[0], -half[1] * 0.7]], 0.15 * half[0]);
        let at_z = |z: f32| place(&poly, at(c, &axes, [0.0, 0.0, z]), axes[0], axes[1]);
        b.loft(Role::Metal, vec![at_z(-0.0035 * u), at_z(0.0035 * u)], Vec::new());
    };
    let t_c = [cx + 0.15 * u, floor + 0.08 * u, zf + 0.05 * u];
    let b_c = [cx - 0.03 * u, floor + 0.12 * u, zf + 0.08 * u];
    pedal(b, t_c, throttle, [0.028 * u, 0.065 * u]);
    pedal(b, b_c, brake, [0.048 * u, 0.03 * u]);
    b.tube(
        Role::Titanium,
        &[[cx - 0.03 * u, floor + 0.13 * u, zf + 0.06 * u], [cx - 0.03 * u, well + 0.02 * u, zf - 0.04 * u]],
        0.008 * u,
        6,
    );
    pedal(b, [cx - 0.25 * u, floor + 0.06 * u, zf + 0.03 * u], turned(0.6, 0.0, 0.0), [0.03 * u, 0.06 * u]);
    b.small(|b| {
        for k in 0..4 {
            let along = (k as f32 - 1.5) * 0.026 * u;
            b.slab(
                Role::Detail,
                at(t_c, &throttle, [0.0, along, 0.0045 * u]),
                throttle,
                [0.042 * u, 0.006 * u, 0.004 * u],
                0.002 * u,
                0.15,
                1.0,
            );
        }
        for (i, j) in (0..4).flat_map(|i| (0..2).map(move |j| (i, j))) {
            let c = at(b_c, &brake, [(i as f32 - 1.5) * 0.02 * u, (j as f32 - 0.5) * 0.024 * u, 0.003 * u]);
            b.button(Role::Detail, c, brake, 0.006 * u, 0.002 * u, 0.0005 * u);
        }
    });
}

/// The center stack under the display: a leather panel with the head unit's keys and knob, a
/// carbon plate of guarded toggle switches bolted over them with an amber or red tell-tale each,
/// and a steel edge along its top.
fn stack(b: &mut Builder, d: &Dims) {
    let Dims { w, u, bottom, zf, face, .. } = *d;
    let stack_width = w + 0.16 * u;
    let stack_top = bottom - 0.018 * u;
    let stack_bottom = bottom - 0.27 * u;
    let stack_face = zf + 0.014 * u;
    let (l, r) = (-stack_width / 2.0, stack_width / 2.0);
    b.block(
        Role::Leather,
        [0.0, (stack_top + stack_bottom) / 2.0, (stack_face + face) / 2.0],
        [r - l, stack_top - stack_bottom, stack_face - face],
        0.006 * u,
        1.5,
    );
    b.bar(Role::Metal, [0.0, stack_top - 0.5, stack_face + 0.2], [stack_width - 0.04 * u, 1.0, 0.8], 0.3, 0.2);
    // Home, back and volume at the left of the lower row, the knob at its right: they shrink on a
    // narrow unit so none touches another.
    let key_y = stack_bottom + 0.075 * u;
    let f = ((stack_width - 0.04 * u) / 90.0).min(1.0);
    for i in 0..3 {
        let x = -stack_width / 2.0 + 0.02 * u + 7.0 * f + i as f32 * 18.0 * f;
        b.block(Role::Button, [x, key_y, stack_face + 1.0], [14.0 * f, 9.0 * f, 3.5], 2.0, 0.8);
    }
    let knob = [stack_width / 2.0 - 0.02 * u - 11.0 * f, key_y, stack_face + 5.0];
    b.disc(Role::Knob, knob, 22.0 * f, 14.0, 1.5);
    // The knob's knurled skirt, its ring of light and its lit index.
    b.ring(Role::Metal, [knob[0], knob[1], stack_face - 1.0], AXES, 8.0 * f, 11.6 * f, 9.0, 60);
    b.ring(Role::Light, [knob[0], knob[1], stack_face - 1.2], AXES, 11.8 * f, 13.2 * f, 1.4, 0);
    b.small(|b| b.bar(Role::Light, [knob[0], knob[1] + 7.0 * f, knob[2] + 7.1], [1.2, 3.0 * f, 0.4], 0.3, 0.1));
    // A readout between the keys and the knob.
    let keys_end = -stack_width / 2.0 + 0.02 * u + 54.0 * f;
    let ro = (keys_end + 0.01 * u, knob[0] - 11.0 * f - 0.01 * u);
    if ro.1 - ro.0 > 0.08 * u {
        b.readout([(ro.0 + ro.1) / 2.0, key_y, stack_face + 0.6], AXES, ro.1 - ro.0 - 0.02 * u, 0.012 * u, 14, 9, Role::Light);
    }
    // The toggles: a carbon plate, five bat switches between gunmetal guards, a tell-tale each.
    let ty = stack_top - 0.075 * u;
    let pitch = (0.07 * u).min(stack_width / 7.0);
    let plate = [5.0 * pitch + 0.05 * u, 0.09 * u];
    b.slab(Role::Carbon, [0.0, ty, stack_face + 0.4], AXES, [plate[0], plate[1], 1.6], 0.004 * u, 0.5, 0.7);
    for (sx, sy) in [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
        b.bolt([sx * (plate[0] / 2.0 - 0.012 * u), ty + sy * (plate[1] / 2.0 - 0.012 * u), stack_face + 1.2], AXES, 0.012 * u);
    }
    for k in 0..5 {
        let x = (k as f32 - 2.0) * pitch;
        let tell = if k == 2 { Role::Accent } else { Role::Light };
        b.bar(tell, [x, ty + 0.034 * u, stack_face + 1.3], [0.014 * u, 0.006 * u, 0.6], 0.3, 0.1);
    }
    b.small(|b| {
        for k in 0..5 {
            let x = (k as f32 - 2.0) * pitch;
            let base = [x, ty - 0.008 * u, stack_face + 1.2];
            let plate =
                vec![[0.0, 0.0], [0.012 * u, 0.0], [0.012 * u, 0.0], [0.012 * u, 0.004 * u], [0.009 * u, 0.006 * u], [0.0, 0.006 * u]];
            b.lathe(Role::Metal, base, AXES, plate, 32, None);
            let up = frame([1.0, 0.0, 0.0], normalize([0.0, 0.42, 1.0]));
            let len = 0.06 * u;
            let bat = vec![
                [0.0, 0.0],
                [0.0045 * u, 0.0],
                [0.0035 * u, 0.5 * len],
                [0.0042 * u, 0.88 * len],
                [0.0036 * u, len],
                [0.0, len + 0.001 * u],
            ];
            b.lathe(Role::Metal, add(base, [0.0, 0.0, 0.004 * u]), up, bat, 24, None);
            for s in [-1.0, 1.0] {
                b.slab(
                    Role::Titanium,
                    [x + s * 0.021 * u, ty, stack_face + 1.2 + 0.02 * u],
                    turned(-0.2, 0.0, 0.0),
                    [0.004 * u, 0.06 * u, 0.04 * u],
                    0.0018 * u,
                    0.4,
                    0.6,
                );
            }
        }
    });
}

/// The console: a faceted leather tunnel from under the stack back between the seats, a carbon
/// deck on it with a boxy shift lever in a steel gate, a guarded red start key, a row of lit keys
/// and a knurled controller ringed in amber; a ribbed armrest box at its back end; and a fire
/// bottle in orange paint clipped along its passenger side on gunmetal brackets.
fn console(b: &mut Builder, d: &Dims) {
    let Dims { u, zf, face, floor, front, tunnel, tunnel_top, .. } = *d;
    let rest_z = front - 0.32 * u;
    // The tunnel, from the stack to the armrest box, its top rising toward the box.
    let rise = 0.06 * u;
    let c = 0.018 * u;
    let section = |z: f32, top: f32, k: f32| {
        let outline = facet(&[[tunnel - k, top - k], [k - tunnel, top - k], [k - tunnel, floor], [tunnel - k, floor]], c);
        place(&outline, [0.0, 0.0, z], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0])
    };
    let end = section(rest_z - c, tunnel_top + rise, 0.0);
    let ao = facet(&[[1.0, 1.0], [-1.0, 1.0], [-1.0, 0.0], [1.0, 0.0]], 0.1).iter().map(|p| 0.5 + 0.5 * p[1]).collect();
    b.loft(Role::Leather, vec![section(face, tunnel_top, 0.0), end.clone(), end, section(rest_z, tunnel_top + rise, 0.7 * c)], ao);
    // A gunmetal rail along each side: the panel break between the tunnel's top and its flank.
    for k in [-1.0f32, 1.0] {
        let y = tunnel_top - 0.03 * u;
        let side = frame([0.0, 0.0, 1.0], [k, 0.0, 0.0]);
        b.slab(
            Role::Titanium,
            [k * (tunnel + 0.002 * u), y + rise * 0.5, (face + rest_z) / 2.0],
            side,
            [rest_z - face - 0.06 * u, 0.012 * u, 0.008 * u],
            0.003 * u,
            0.6,
            0.7,
        );
    }
    // Its deck: a carbon plate along the top, bolted at its corners. In its axes local y runs
    // toward the dash and z up out of the deck.
    let len = rest_z - zf - 0.08 * u;
    let slope = rise / (rest_z - face);
    let up = frame([1.0, 0.0, 0.0], normalize([0.0, 1.0, -slope]));
    let deck_z = zf + 0.04 * u + len / 2.0;
    let deck_y = tunnel_top + rise * (deck_z - face) / (rest_z - face);
    let deck = [1.4 * tunnel, len];
    b.chamfered(Role::Carbon, [0.0, deck_y, deck_z], up, [deck[0], deck[1], 0.012 * u], 0.008 * u);
    let on = |dx: f32, dz: f32, above: f32| at([0.0, deck_y, deck_z], &up, [dx, -dz, 0.006 * u + above]);
    b.small(|b| {
        for (sx, sz) in [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
            b.bolt(on(sx * (deck[0] / 2.0 - 0.016 * u), sz * (deck[1] / 2.0 - 0.016 * u), 0.0), up, 0.011 * u);
        }
    });
    // The gate: a steel plate with a slot, the gaiter's square boot, the lever and its boxy grip.
    let g = on(0.0, 0.05 * deck[1], 0.0);
    b.slab(Role::Metal, g, up, [0.09 * u, 0.15 * u, 0.006 * u], 0.006 * u, 0.6, 0.8);
    b.slab(Role::Trim, at(g, &up, [0.0, 0.0, 0.003 * u]), up, [0.016 * u, 0.12 * u, 0.004 * u], 0.006 * u, 0.3, 0.5);
    b.chamfered(Role::Suede, at(g, &up, [0.0, 0.0, 0.016 * u]), up, [0.06 * u, 0.06 * u, 0.026 * u], 0.012 * u);
    let shaft = [at(g, &up, [0.0, 0.0, 0.02 * u]), at(g, &up, [0.0, -0.025 * u, 0.1 * u])];
    b.tube(Role::Metal, &shaft, 0.006 * u, 10);
    let grip_axes = frame([1.0, 0.0, 0.0], normalize(add(up[2], scale(up[1], -0.25))));
    let grip = at(shaft[1], &grip_axes, [0.0, 0.0, 0.02 * u]);
    b.chamfered(Role::Leather, grip, grip_axes, [0.045 * u, 0.06 * u, 0.04 * u], 0.012 * u);
    b.slab(Role::GlossBlack, at(grip, &grip_axes, [0.0, 0.0, 0.02 * u]), grip_axes, [0.032 * u, 0.042 * u, 0.004 * u], 0.004 * u, 0.4, 0.8);
    // The start key: red, under a gunmetal guard, toward the stack.
    let sk = on(-0.55 * tunnel, -0.32 * deck[1], 0.0);
    b.chamfered(Role::Titanium, at(sk, &up, [0.0, 0.0, 0.003 * u]), up, [0.044 * u, 0.044 * u, 0.006 * u], 0.006 * u);
    b.slab(Role::Accent, at(sk, &up, [0.0, 0.0, 0.008 * u]), up, [0.026 * u, 0.026 * u, 0.008 * u], 0.003 * u, 0.4, 0.9);
    let guard = frame(up[0], normalize(add(up[2], scale(up[1], 1.2))));
    b.slab(Role::Titanium, at(sk, &up, [0.0, 0.03 * u, 0.026 * u]), guard, [0.05 * u, 0.04 * u, 0.004 * u], 0.004 * u, 0.4, 0.8);
    // A row of lit keys toward the stack, the controller toward the armrest.
    b.keys(on(0.3 * tunnel, -0.36 * deck[1], 0.0), up, 3, 2, 0.03 * u, 1);
    let dial = on(-0.5 * tunnel, 0.3 * deck[1], 0.0);
    b.ring(Role::Light, dial, up, 0.04 * u, 0.046 * u, 0.004 * u, 0);
    b.ring(Role::Metal, dial, up, 0.022 * u, 0.038 * u, 0.03 * u, 48);
    b.button(Role::GlossBlack, at(dial, &up, [0.0, 0.0, 0.002 * u]), up, 0.022 * u, 0.03 * u, 0.004 * u);
    b.ring(Role::Metal, on(0.55 * tunnel, 0.3 * deck[1], 0.0), up, 0.01 * u, 0.022 * u, 0.018 * u, 28);

    // The armrest box: a leather body under a ribbed lid, stitched round its top.
    let box_top = tunnel_top + rise + 0.05 * u;
    let bz = (rest_z + front - 0.02 * u) / 2.0;
    let bl = front - 0.02 * u - rest_z;
    let bw = 2.0 * tunnel - 0.02 * u;
    b.chamfered(
        Role::Leather,
        [0.0, (floor + box_top - 0.03 * u) / 2.0, bz],
        frame([1.0, 0.0, 0.0], [0.0, 0.0, 1.0]),
        [bw, box_top - 0.03 * u - floor, bl],
        0.02 * u,
    );
    b.chamfered(
        Role::Ribbed,
        [0.0, box_top - 0.02 * u, bz],
        frame([1.0, 0.0, 0.0], [0.0, 1.0, 0.0]),
        [bw + 0.01 * u, bl + 0.01 * u, 0.04 * u],
        0.014 * u,
    );
    for s in [-1.0f32, 1.0] {
        let row: Vec<(V3, V3)> = (0..=16)
            .map(|i| {
                ([s * (bw / 2.0 - 0.012 * u), box_top + 0.0005 * u, rest_z + 0.02 * u + (bl - 0.04 * u) * i as f32 / 16.0], [0.0, 1.0, 0.0])
            })
            .collect();
        b.stitches(&row);
    }

    // The fire bottle: a painted cylinder with domed ends lying along the tunnel, a gunmetal valve
    // head toward the dash with a knurled steel handwheel, two steel clamps on bolted brackets.
    let r = 0.05 * u;
    let bl = 0.34 * u;
    let fb = [tunnel + r + 0.01 * u, floor + r + 0.045 * u, zf + 0.32 * u];
    let along = frame([1.0, 0.0, 0.0], [0.0, 0.0, -1.0]);
    let mut profile = vec![[0.0, 0.0]];
    for k in 0..=6 {
        let a = k as f32 / 6.0 * FRAC_PI_2;
        profile.push([r * a.sin(), r * 0.6 * (1.0 - a.cos())]);
    }
    for k in 0..=6 {
        let a = k as f32 / 6.0 * FRAC_PI_2;
        profile.push([r * a.cos(), bl - r * 0.6 * (1.0 - a.sin())]);
    }
    profile.push([0.0, bl]);
    b.lathe(Role::Paint, at(fb, &along, [0.0, 0.0, -bl / 2.0]), along, profile, 40, None);
    let head = at(fb, &along, [0.0, 0.0, bl / 2.0]);
    b.lathe(
        Role::Titanium,
        head,
        along,
        vec![[0.0, -0.002 * u], [0.016 * u, -0.002 * u], [0.016 * u, 0.03 * u], [0.012 * u, 0.034 * u], [0.0, 0.034 * u]],
        24,
        None,
    );
    b.ring(Role::Metal, at(head, &along, [0.0, 0.0, 0.034 * u]), along, 0.004 * u, 0.02 * u, 0.008 * u, 24);
    b.small(|b| b.ring(Role::Light, at(head, &along, [0.0, 0.0, 0.012 * u]), along, 0.0165 * u, 0.019 * u, 0.006 * u, 0));
    for k in [-0.3f32, 0.3] {
        let c = at(fb, &along, [0.0, 0.0, k * bl]);
        b.ring(Role::Metal, at(c, &along, [0.0, 0.0, -0.008 * u]), along, r - 0.0005 * u, r + 0.006 * u, 0.016 * u, 0);
        b.slab(
            Role::Titanium,
            [tunnel + 0.003 * u, fb[1], c[2]],
            frame([0.0, 0.0, 1.0], [1.0, 0.0, 0.0]),
            [0.03 * u, 0.07 * u, 0.008 * u],
            0.003 * u,
            0.4,
            0.7,
        );
        b.bolt([tunnel + 0.008 * u, fb[1] + 0.02 * u, c[2]], frame([0.0, 0.0, 1.0], [1.0, 0.0, 0.0]), 0.011 * u);
    }
}

/// The computer unit on an arm beside the driver: a faceted matte box on a gunmetal arm bolted to
/// the dash's end, its face turned to the driver: an amber readout, a grid of lit keys, a knob
/// ringed in amber; a cable from its back down into the door.
fn side_module(b: &mut Builder, d: &Dims) {
    let Dims { u, zf, reach, top, .. } = *d;
    let axes = turned(0.3, 0.55, 0.0);
    let m = [-(reach - 0.15 * u), top - 0.06 * u, zf + 0.3 * u];
    let size = [0.24 * u, 0.15 * u, 0.09 * u];
    b.chamfered(Role::Trim, m, axes, size, 0.014 * u);
    // A gunmetal band round its face.
    b.chamfered(
        Role::Titanium,
        at(m, &axes, [0.0, 0.0, size[2] / 2.0 - 0.006 * u]),
        axes,
        [size[0] + 0.012 * u, size[1] + 0.012 * u, 0.014 * u],
        0.008 * u,
    );
    let face = at(m, &axes, [0.0, 0.0, size[2] / 2.0 + 0.002 * u]);
    b.slab(Role::GlossBlack, face, axes, [size[0] - 0.02 * u, size[1] - 0.02 * u, 0.004 * u], 0.006 * u, 0.4, 0.8);
    b.readout(at(face, &axes, [-0.015 * u, 0.04 * u, 0.002 * u]), axes, 0.13 * u, 0.012 * u, 12, 8, Role::Light);
    b.keys(at(face, &axes, [-0.025 * u, -0.017 * u, 0.002 * u]), axes, 4, 2, 0.03 * u, 3);
    let k = at(face, &axes, [0.068 * u, -0.017 * u, 0.0]);
    b.ring(Role::Light, k, axes, 0.022 * u, 0.026 * u, 0.003 * u, 0);
    b.ring(Role::Metal, k, axes, 0.008 * u, 0.02 * u, 0.02 * u, 28);
    // The arm: from a bracket plate on the dash's end to a clamp on the box's back.
    let mount = [-(reach - 0.07 * u), top - 0.13 * u, zf + 0.09 * u];
    let back = at(m, &axes, [0.0, -0.02 * u, -size[2] / 2.0 - 0.006 * u]);
    let elbow = [mount[0] + 0.01 * u, back[1] - 0.035 * u, (mount[2] + back[2]) / 2.0];
    let arm = bezier([mount, [mount[0], elbow[1], mount[2] + 0.05 * u], [elbow[0], elbow[1], back[2] - 0.06 * u], back], 12);
    b.tube(Role::Titanium, &arm, 0.013 * u, 8);
    b.chamfered(Role::Titanium, mount, frame([0.0, 0.0, 1.0], [1.0, 0.0, 0.0]), [0.07 * u, 0.06 * u, 0.012 * u], 0.008 * u);
    b.chamfered(Role::Titanium, back, axes, [0.06 * u, 0.05 * u, 0.014 * u], 0.006 * u);
    for dz in [-1.0, 1.0] {
        b.bolt([mount[0] + 0.006 * u, mount[1] + 0.018 * u, mount[2] + dz * 0.022 * u], frame([0.0, 0.0, 1.0], [1.0, 0.0, 0.0]), 0.011 * u);
    }
    b.ring(Role::Metal, elbow, frame([1.0, 0.0, 0.0], normalize(sub(back, mount))), 0.012 * u, 0.019 * u, 0.02 * u, 24);
    // Its cable, looping down into the door.
    let cable = bezier(
        [
            back,
            [back[0] - 0.04 * u, back[1] - 0.06 * u, back[2]],
            [-reach - 0.01 * u, top - 0.16 * u, back[2] + 0.04 * u],
            [-reach, top - 0.22 * u, back[2] + 0.02 * u],
        ],
        14,
    );
    b.small(|b| b.tube(Role::Detail, &cable, 0.006 * u, 8));
}

/// The door cards that run back from the dash's ends on both sides: a faceted card of a map pocket,
/// an armrest shelf and an upper panel leaning out to a leather roll, a ribbed insert on the panel, a
/// steel pull, a speaker grille, and the painted sill under it with a steel scuff plate.
fn doors(b: &mut Builder, d: &Dims) {
    let Dims { u, top, bottom, floor, zf, front, reach, .. } = *d;
    let z0 = zf - 0.04 * u;
    let z1 = front;
    for s in [-1.0f32, 1.0] {
        let outer = s * (reach + 0.05 * u);
        let x = |inward: f32| outer - s * inward;
        // The card's section, (inward, y), round from its foot.
        let section: Vec<[f32; 2]> = [
            [0.0, floor + 0.07 * u],
            [0.05 * u, floor + 0.07 * u],
            [0.06 * u, bottom - 0.04 * u],
            [0.15 * u, bottom - 0.01 * u],
            [0.15 * u, bottom + 0.035 * u],
            [0.075 * u, bottom + 0.06 * u],
            [0.05 * u, top - 0.01 * u],
            [0.07 * u, top + 0.025 * u],
            [0.04 * u, top + 0.05 * u],
            [0.0, top + 0.045 * u],
        ]
        .into_iter()
        .map(|[i, y]| [x(i), y])
        .collect();
        let outline = facet(&section, 0.006 * u);
        let at_z = |z: f32| place(&outline, [0.0, 0.0, z], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]);
        let ao: Vec<f32> = outline.iter().map(|p| (0.45 + 0.55 * (p[1] - floor) / (top + 0.05 * u - floor)).clamp(0.4, 1.0)).collect();
        b.loft(Role::Leather, vec![at_z(z0), at_z(z1)], ao);
        // The belt line: a gunmetal cap along the door's top.
        b.chamfered(
            Role::Titanium,
            [s * (reach + 0.05 * u), top + 0.065 * u, (z0 + z1) / 2.0],
            AXES,
            [0.06 * u, 0.014 * u, z1 - z0 + 0.012 * u],
            0.005 * u,
        );
        // The door's own skin outside the card, in the body's orange paint.
        b.chamfered(
            Role::Paint,
            [s * (reach + 0.065 * u), (floor + top + 0.06 * u) / 2.0, (z0 + z1) / 2.0],
            AXES,
            [0.03 * u, top + 0.06 * u - floor, z1 - z0 + 0.01 * u],
            0.01 * u,
        );
        // The ribbed insert on the upper panel, leaning out with it.
        let (lo, hi) = ([0.075 * u, bottom + 0.06 * u], [0.05 * u, top - 0.01 * u]);
        let (di, dy) = (hi[0] - lo[0], hi[1] - lo[1]);
        let l = di.hypot(dy);
        let normal = [-s * dy / l, -di / l, 0.0];
        let c = [x((lo[0] + hi[0]) / 2.0), (lo[1] + hi[1]) / 2.0, (z0 + z1) / 2.0 + 0.03 * u];
        let panel = frame([0.0, 0.0, 1.0], normalize(normal));
        b.slab(
            Role::Ribbed,
            add(c, scale(panel[2], 0.004 * u)),
            panel,
            [z1 - z0 - 0.26 * u, 0.8 * l, 0.014 * u],
            0.012 * u,
            0.008 * u,
            0.6,
        );
        b.small(|b| {
            for k in [-0.42f32, 0.42] {
                let p = add(add(c, scale(panel[1], k * 0.8 * l)), scale(panel[2], 0.012 * u));
                let row: Vec<(V3, V3)> =
                    (0..=24).map(|i| ([p[0], p[1], z0 + 0.15 * u + (z1 - z0 - 0.3 * u) * i as f32 / 24.0], panel[2])).collect();
                b.stitches(&row);
            }
        });
        // The pull: a steel bar standing off the shelf's top.
        b.tube(
            Role::Metal,
            &[[x(0.11 * u), bottom + 0.065 * u, z0 + 0.25 * u], [x(0.11 * u), bottom + 0.075 * u, z0 + 0.48 * u]],
            0.008 * u,
            8,
        );
        // The speaker grille in the map pocket's face, in a gunmetal ring.
        let facing = frame([0.0, 0.0, 1.0], [-s, 0.25, 0.0]);
        let g = [x(0.058 * u), (floor + 0.07 * u + bottom - 0.04 * u) / 2.0 + 0.01 * u, z0 + 0.2 * u];
        b.ring(Role::Titanium, g, facing, 0.048 * u, 0.058 * u, 0.008 * u, 0);
        b.button(Role::Grille, g, facing, 0.049 * u, 0.004 * u, 0.006 * u);
        // The sill: orange paint with a steel scuff plate on it.
        let sill = [s * (reach - 0.005 * u), floor + 0.04 * u, (z0 + z1) / 2.0];
        b.chamfered(Role::Paint, sill, frame([1.0, 0.0, 0.0], [0.0, 0.0, 1.0]), [0.1 * u, 0.08 * u, z1 - z0], 0.012 * u);
        b.slab(
            Role::Metal,
            [sill[0], floor + 0.081 * u, sill[2]],
            frame([0.0, 0.0, 1.0], [0.0, 1.0, 0.0]),
            [z1 - z0 - 0.1 * u, 0.05 * u, 0.004 * u],
            0.004 * u,
            0.4,
            0.8,
        );
    }
}

/// The floor: steel in the orange paint, worn, with stiffening beads; a dark mat in each footwell.
fn floor(b: &mut Builder, d: &Dims, cl: Cluster) {
    let Dims { u, zf, floor, back, front, reach, .. } = *d;
    let span = front - back;
    b.chamfered(
        Role::Paint,
        [0.0, floor - 3.0, (front + back) / 2.0],
        frame([1.0, 0.0, 0.0], [0.0, 0.0, 1.0]),
        [2.0 * reach + 0.1 * u, 6.0, span],
        0.004 * u,
    );
    for x in [cl.center[0], -cl.center[0]] {
        b.slab(
            Role::Suede,
            [x, floor + 1.0, zf + 0.3 * u],
            frame([1.0, 0.0, 0.0], [0.0, 1.0, 0.0]),
            [0.36 * u, 0.48 * u, 2.0],
            0.02 * u,
            0.8,
            0.7,
        );
        for k in [-1.0f32, 1.0] {
            b.slab(
                Role::Paint,
                [x + k * 0.21 * u, floor + 1.0, zf + 0.5 * u],
                frame([1.0, 0.0, 0.0], [0.0, 1.0, 0.0]),
                [0.014 * u, 0.7 * u, 3.0],
                0.006 * u,
                1.2,
                0.8,
            );
        }
    }
}

/// A bucket seat's cushion at the front of the scene, centered at `x`: padded leather rolls across
/// it between tall faceted bolsters (the outer one taller), stitched between, on a gunmetal pan and
/// steel rails.
fn seat(b: &mut Builder, d: &Dims, x: f32) {
    let Dims { u, floor, front, .. } = *d;
    let half = 0.3 * u;
    let (z0, z1) = (front - 0.44 * u, front - 0.01 * u);
    let base = floor + 0.08 * u;
    // The pan and the rails.
    b.chamfered(
        Role::Titanium,
        [x, floor + 0.05 * u, (z0 + z1) / 2.0],
        frame([1.0, 0.0, 0.0], [0.0, 0.0, 1.0]),
        [2.0 * half - 0.04 * u, 0.06 * u, z1 - z0 - 0.04 * u],
        0.012 * u,
    );
    for k in [-1.0f32, 1.0] {
        b.bar(
            Role::Metal,
            [x + k * 0.18 * u, floor + 0.012 * u, (z0 + z1) / 2.0],
            [0.02 * u, 0.024 * u, z1 - z0 + 0.04 * u],
            0.004 * u,
            0.6,
        );
    }
    // The rolls: five across the middle, the front one (toward the knees) highest.
    let (xi, xo) = (x - half * 0.6, x + half * 0.6);
    let n = 5;
    let pitch = (z1 - z0 - 0.02 * u) / n as f32;
    for k in 0..n {
        let zc = z0 + 0.01 * u + pitch * (k as f32 + 0.5);
        let lift = 0.025 * u * (1.0 - k as f32 / (n - 1) as f32);
        let top = base + 0.07 * u + lift;
        let roll = |_: f32, _: f32| {
            rounded_polygon(
                &[[zc + pitch * 0.48, base], [zc + pitch * 0.48, top], [zc - pitch * 0.48, top], [zc - pitch * 0.48, base]],
                &[0.08 * pitch, 0.45 * pitch, 0.45 * pitch, 0.08 * pitch],
                4,
            )
        };
        b.loft(Role::Leather, across(xi, xo, 8, 0.01 * u, &roll), Vec::new());
        if k > 0 {
            let row: Vec<(V3, V3)> = (0..=14)
                .map(|i| ([xi + 0.02 * u + (xo - xi - 0.04 * u) * i as f32 / 14.0, top + 0.002 * u, zc - pitch * 0.5], [0.0, 1.0, 0.0]))
                .collect();
            b.stitches(&row);
        }
    }
    // The bolsters: faceted, ribbed, rising toward the outside of the car.
    for s in [-1.0f32, 1.0] {
        let outside = (s > 0.0) == (x > 0.0);
        let tall = if outside { 0.15 * u } else { 0.12 * u };
        let bolster = |_: f32, t: f32| {
            let rise = 0.02 * u * if s > 0.0 { t } else { 1.0 - t };
            facet(
                &[
                    [z1, base - 0.02 * u],
                    [z1, base + 0.5 * tall + rise],
                    [z1 - 0.12 * u, base + 0.7 * tall + rise],
                    [z0 + 0.07 * u, base + tall + rise],
                    [z0 + 0.01 * u, base + tall - 0.02 * u + rise],
                    [z0, base - 0.02 * u],
                ],
                0.014 * u,
            )
        };
        let (a, c) = (x + s * half * 0.6, x + s * half);
        b.loft(Role::Ribbed, across(a.min(c), a.max(c), 8, 0.008 * u, &bolster), Vec::new());
        let seam = x + s * half * 0.62;
        let row: Vec<(V3, V3)> =
            (0..=14).map(|i| ([seam, base + 0.09 * u, z0 + 0.02 * u + (z1 - z0 - 0.04 * u) * i as f32 / 14.0], [-s, 0.0, 0.0])).collect();
        b.stitches(&row);
    }
}

/// The windshield onto the city beyond it, leaning back from behind the pad; faceted gunmetal
/// A-pillars, a gunmetal header, a suede headliner, and an angular mirror hanging from the header.
fn glasshouse(b: &mut Builder, d: &Dims) {
    let Dims { u, reach, crown, back, .. } = *d;
    let (sin, cos) = RAKE.sin_cos();
    let glass = 0.34 * u;
    let base = [crown - 2.0, back - 2.0];
    let along = |a: f32| [base[0] + a * cos, base[1] - a * sin];
    let middle = along(glass / 2.0);
    b.blocks.push(Block {
        tilt: RAKE,
        ..Block::new(Role::Window, [0.0, middle[0], middle[1]], [2.0 * reach, glass, 3.0], round(0.02 * u), 0.5)
    });
    // The pillars: gunmetal, faceted, in front of the glass's edges.
    let pillar = facet(&[[0.022, 0.034], [-0.022, 0.034], [-0.03, -0.034], [0.022, -0.034]].map(|[a, c]| [a * u, c * u]), 0.008 * u);
    for s in [-1.0f32, 1.0] {
        let point = |a: f32| {
            let p = along(a);
            [s * (reach - 0.034 * u), p[0] + 0.02 * u * cos, p[1] + 3.0 + 0.02 * u * sin + 0.01 * u]
        };
        let path: Vec<V3> = (0..=6).map(|i| point(-0.03 * u + (glass + 0.06 * u) * i as f32 / 6.0)).collect();
        let outline: Vec<[f32; 2]> = if s > 0.0 { pillar.clone() } else { pillar.iter().rev().map(|p| [-p[0], p[1]]).collect() };
        b.loft(Role::Titanium, sweep(&path, &outline, [1.0, 0.0, 0.0], &[]), Vec::new());
    }
    // The header across the glass's top, and the headliner coming forward from it.
    let at_top = along(glass + 0.02 * u);
    let header_y = at_top[0] + 0.012 * u;
    let header_z = at_top[1] + 3.0 + 0.02 * u;
    let section = |_: f32, _: f32| {
        facet(
            &[[0.03, 0.022], [-0.03, 0.022], [-0.03, -0.022], [0.03, -0.012]].map(|[a, c]| [header_z + a * u, header_y + c * u]),
            0.008 * u,
        )
    };
    b.loft(Role::Titanium, across(-reach, reach, 6, 0.004 * u, &section), Vec::new());
    b.slab(
        Role::Suede,
        [0.0, header_y + 0.02 * u, header_z + 0.07 * u],
        turned(-FRAC_PI_2 + 0.06, 0.0, 0.0),
        [2.0 * reach, 0.17 * u, 0.018 * u],
        0.01 * u,
        0.006 * u,
        0.7,
    );
    // The mirror: a stalk from the header and an angular gloss housing.
    let stalk = [[0.0, header_y - 0.012 * u, header_z + 0.01 * u], [0.0, header_y - 0.07 * u, header_z + 0.035 * u]];
    b.tube(Role::Titanium, &stalk, 0.008 * u, 6);
    let m = [0.0, header_y - 0.1 * u, header_z + 0.04 * u];
    let housing = [[0.17, 0.042], [-0.17, 0.042], [-0.17, -0.042], [0.17, -0.042]].map(|[x, y]| [x * u, y * u]);
    let sections: Vec<Vec<V3>> = [(-0.012, 0.92), (-0.006, 1.0), (0.008, 1.0), (0.014, 0.92)]
        .iter()
        .map(|&(dz, k)| place(&facet(&shrunk(&housing, k), 0.012 * u), [m[0], m[1], m[2] + dz * u], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]))
        .collect();
    b.loft(Role::GlossBlack, sections, Vec::new());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn walking_an_outline_lands_on_it_with_an_outward_normal() {
        // A square, counter-clockwise: one side on, the normal points out.
        let sq = [[0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [0.0, 10.0]];
        let (p, n) = walk(&sq, 0, 4.0);
        assert_eq!(p, [4.0, 0.0]);
        assert_eq!(n, [0.0, -1.0]);
        let (p, n) = walk(&sq, 0, 13.0);
        assert_eq!(p, [10.0, 3.0]);
        assert_eq!(n, [1.0, 0.0]);
    }

    #[test]
    fn an_inset_outline_moves_in_on_every_side_whichever_way_it_runs() {
        let sq = [[0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [0.0, 10.0]];
        let reversed: Vec<[f32; 2]> = sq.iter().rev().copied().collect();
        for poly in [sq.to_vec(), reversed] {
            for p in inset(&poly, 1.0) {
                assert!((p[0] - 1.0).abs() < 1e-4 || (p[0] - 9.0).abs() < 1e-4, "{p:?}");
                assert!((p[1] - 1.0).abs() < 1e-4 || (p[1] - 9.0).abs() < 1e-4, "{p:?}");
            }
        }
    }

    #[test]
    fn a_faceted_outline_doubles_its_points_for_crisp_edges() {
        let f = facet(&[[0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [0.0, 10.0]], 1.0);
        // Two chamfer points per corner, each twice.
        assert_eq!(f.len(), 16);
        assert!(f.chunks(2).all(|p| p[0] == p[1]));
    }

    #[test]
    fn a_transported_section_stays_square_to_its_path_through_every_bend() {
        // Down, then along x, then along z: bends onto the axes a fixed up would flip on.
        let path = rounded_path(&[[0.0, 50.0, 0.0], [0.0, 0.0, 0.0], [30.0, 0.0, 0.0], [30.0, 0.0, 40.0]], 6.0, 6);
        let sections = transported(&path, &circle(2.0, 8));
        assert_eq!(sections.len(), path.len());
        for (i, s) in sections.iter().enumerate() {
            let t = normalize(sub(path[(i + 1).min(path.len() - 1)], path[i.saturating_sub(1)]));
            for p in s {
                let r = sub(*p, path[i]);
                assert!((length(r) - 2.0).abs() < 1e-3 && dot(r, t).abs() < 1e-3, "section {i}");
            }
        }
    }

    #[test]
    fn a_rounded_path_keeps_its_ends_and_rounds_its_corners() {
        let p = rounded_path(&[[0.0; 3], [10.0, 0.0, 0.0], [10.0, 10.0, 0.0]], 2.0, 5);
        assert_eq!((p[0], p[p.len() - 1]), ([0.0; 3], [10.0, 10.0, 0.0]));
        // The corner itself is cut: no point lands on it.
        assert!(p.iter().all(|q| length(sub(*q, [10.0, 0.0, 0.0])) > 0.5));
    }
}
