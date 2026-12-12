//! The Apple Vision Pro's body (#1463): a curved headset, meshed here rather than by the slab
//! [`fn@super::mesh`] builds for every other body.
//!
//! The front is one piece of laminated glass over an outline that is wide and rounded, narrower
//! at the bottom and cut up over the nose. The device's screen (the passthrough room the simulator
//! draws) is set into the glass's flat middle, which is exactly the screen's plane, so face on the
//! 3D view is the flat view pixel for pixel and a pick (rays against the very triangles drawn)
//! lands on the device pixel it is drawn from; beyond the screen the glass curves away, sharply
//! round the sides and gently over the top and bottom (`bend`). The glass rolls
//! over its edge into a thin brushed aluminum frame ([`Role::Shell`]) carrying the Digital Crown
//! (top right), the top button (top left) and the vents along its top. Behind the frame: the gray
//! Light Seal cushion ([`Role::Seal`]), deeper at the temples than at the brow, round a dark eye
//! side with its two lenses; then the white audio straps ([`Role::AudioStrap`]) running back past
//! the ears into the ribbed Solo Knit Band ([`Role::Knit`]) round the back of the head, with its
//! Fit Dial ([`Role::Knob`]) on the right.
//!
//! The front unit (glass, screen, frame and eye side) is one closed skin like every body's; every
//! other part is a closed solid of its own. [`Detail::Low`] keeps the shapes on coarser grids and
//! drops the small parts (crown, button, vents, Fit Dial) and the band's knit ribs.

use std::f32::consts::{FRAC_PI_2, PI, TAU};

use super::{Body, Detail, FormFactor, Mesh, Part, Role};
use sim_core::platform::Platform;

type V3 = [f32; 3];

/// The front glass's half width along its curve and half height, mm.
pub(super) const HALF: [f32; 2] = [96.0, 52.0];
/// The glass is flat over the screen (half its width and height round [`SCREEN_UP`], mm), so face
/// on the screen is the flat view's pixel for pixel, and curves away beyond it: round the sides
/// and over the top and bottom with these radii, mm.
const FLAT: [f32; 2] = [47.0, 35.0];
const CURVE: f32 = 52.0;
const CURVE_Y: f32 = 45.0;
/// The outline's superellipse exponent, how much narrower it is at the bottom, and the nose cut:
/// how far up it reaches and how wide it is (a gaussian's sigma), mm.
const EXPONENT: f32 = 3.4;
const TAPER: f32 = 0.07;
const NOSE: [f32; 2] = [13.0, 17.0];
/// The radius the glass rolls over its edge with, and how much of that roll is glass (the rest
/// is the frame), mm and share.
const ROLL: f32 = 5.0;
const GLASS_ROLL: f32 = 0.55;
/// How far the frame runs straight back behind the roll, and the radius of its back edge, mm.
const WALL: f32 = 13.0;
const BACK_ROLL: f32 = 3.0;
/// How far above the middle the screen sits, mm: clear of the nose cut below it.
const SCREEN_UP: f32 = 6.0;
/// The front unit's thickness, mm, glass to eye side (the body's thickness): the glass's middle is at
/// z = DEPTH / 2.
pub(super) const DEPTH: f32 = 22.0;
/// The Light Seal: its depth at the brow and how much deeper at the temples, how far it bulges
/// past the frame and how far in it reaches (the face opening's edge), mm.
const SEAL: [f32; 2] = [20.0, 9.0];
const SEAL_BULGE: f32 = 1.5;
const SEAL_IN: f32 = 19.0;
/// The lenses on the eye side: their centers either side, their diameter, mm.
const LENS_AT: f32 = 31.0;
const LENS: f32 = 34.0;
/// The Digital Crown (top right) and the top button (top left): where along the top, mm.
pub(super) const CROWN_AT: f32 = 64.0;
pub(super) const CROWN: [f32; 2] = [11.0, 4.5];
pub(super) const BUTTON_AT: f32 = -62.0;
pub(super) const BUTTON: [f32; 3] = [20.0, 5.0, 1.6];
/// The audio straps: thickness and height, and the speaker pod's, mm.
const STRAP: [f32; 2] = [4.5, 12.0];
const POD: [f32; 2] = [7.5, 17.0];
/// The Solo Knit Band: where it joins the straps (x and z), how far back it reaches past them,
/// how far it drops at the back, its thickness and its height at the sides and the back, mm.
const BAND_JOIN: [f32; 2] = [80.0, -116.0];
const BAND_BACK: f32 = 92.0;
const BAND_DROP: f32 = 16.0;
const BAND: [f32; 3] = [6.0, 28.0, 46.0];
/// The knit's ribs: their pitch and how far they stand, mm.
const RIB: [f32; 2] = [3.0, 0.55];
/// The Fit Dial: where round the band (radians from its right end), diameter and height, mm.
const DIAL: [f32; 3] = [0.42, 22.0, 6.0];

/// Whether `body` is a Vision Pro, drawn by this module: every visionOS body.
pub(super) fn draws(body: &Body) -> bool {
    body.form_factor == FormFactor::Vision && body.platform == Platform::Ios
}

/// The body's width and height, mm: the front unit's, frame included.
pub(super) fn size() -> [f32; 3] {
    let x = bend(HALF[0], FLAT[0], CURVE).0 + ROLL;
    [2.0 * x, 2.0 * (HALF[1] + ROLL), DEPTH]
}

/// The pixels per inch and center a screen of `px` is drawn at: as large as fits the flat of the
/// glass, above the nose and centered across it.
pub(super) fn screen_fit(px: (u32, u32)) -> (f32, [f32; 2]) {
    let (w, h) = (px.0.max(1) as f32, px.1.max(1) as f32);
    let mm_h = (2.0 * FLAT[1]).min(2.0 * FLAT[0] * h / w);
    (h * super::MM_PER_INCH / mm_h, [0.0, SCREEN_UP])
}

/// Whether the point (`s` along the glass, `y`) is inside the glass's outline, `margin` in from it.
#[cfg(test)]
pub(super) fn inside([s, y]: [f32; 2], margin: f32) -> bool {
    let o = Outline::new();
    let c = [0.0, SCREEN_UP];
    let d = [s - c[0], y - c[1]];
    let len = (d[0] * d[0] + d[1] * d[1]).sqrt();
    if len < 1e-3 {
        return true;
    }
    let (hit, _) = o.cast(c, [d[0] / len, d[1] / len]);
    let reach = ((hit[0] - c[0]).powi(2) + (hit[1] - c[1]).powi(2)).sqrt();
    len <= reach - margin
}

fn add(a: V3, b: V3) -> V3 {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

fn sub(a: V3, b: V3) -> V3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn mul(a: V3, k: f32) -> V3 {
    [a[0] * k, a[1] * k, a[2] * k]
}

fn dot(a: V3, b: V3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross(a: V3, b: V3) -> V3 {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

fn unit(a: V3) -> V3 {
    let l = dot(a, a).sqrt();
    if l > 1e-12 { mul(a, 1.0 / l) } else { [0.0, 0.0, 1.0] }
}

fn lerp2(a: [f32; 2], b: [f32; 2], t: f32) -> [f32; 2] {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t]
}

const Z: V3 = [0.0, 0.0, 1.0];

/// A distance `s` along the glass bent round an arc of `radius` beyond `flat` either side: where
/// it lands across, and how far back.
fn bend(s: f32, flat: f32, radius: f32) -> (f32, f32) {
    let beyond = s.abs() - flat;
    if beyond <= 0.0 {
        return (s, 0.0);
    }
    let a = beyond / radius;
    (s.signum() * (flat + radius * a.sin()), -radius * (1.0 - a.cos()))
}

/// The glass's front surface at (`s` along it, `y` up it).
fn surface(s: f32, y: f32) -> V3 {
    let (x, back_x) = bend(s, FLAT[0], CURVE);
    let (up, back_y) = bend(y - SCREEN_UP, FLAT[1], CURVE_Y);
    [x, SCREEN_UP + up, DEPTH / 2.0 + back_x + back_y]
}

/// The glass's front surface at (`s`, `y`) and its outward normal.
fn glass(s: f32, y: f32) -> (V3, V3) {
    (surface(s, y), unit(cross(tangent_s(s, y), tangent_y(s, y))))
}

/// The glass's direction along s and up y at (`s`, `y`), unit.
fn tangent_s(s: f32, y: f32) -> V3 {
    const H: f32 = 0.01;
    unit(sub(surface(s + H, y), surface(s - H, y)))
}

fn tangent_y(s: f32, y: f32) -> V3 {
    const H: f32 = 0.01;
    unit(sub(surface(s, y + H), surface(s, y - H)))
}

/// The outline of the glass, in (s, y): a polygon dense enough to cast rays at.
struct Outline {
    points: Vec<[f32; 2]>,
    /// Each point's outward normal (the mean of its two edges').
    normals: Vec<[f32; 2]>,
}

impl Outline {
    fn new() -> Outline {
        const N: usize = 720;
        let points: Vec<[f32; 2]> = (0..N)
            .map(|i| {
                let phi = TAU * i as f32 / N as f32;
                let (sn, c) = phi.sin_cos();
                let e = 2.0 / EXPONENT;
                let mut s = HALF[0] * c.signum() * c.abs().powf(e);
                let mut y = HALF[1] * sn.signum() * sn.abs().powf(e);
                if y < 0.0 {
                    s *= 1.0 - TAPER * (y / HALF[1]).powi(2);
                    // The nose cut: the bottom edge rises in the middle.
                    y += NOSE[0] * (-(s / NOSE[1]).powi(2)).exp() * (-sn).max(0.0).powi(6);
                }
                [s, y]
            })
            .collect();
        let edge = |i: usize| {
            let (a, b) = (points[i], points[(i + 1) % N]);
            let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
            let l = (dx * dx + dy * dy).sqrt().max(1e-9);
            [dy / l, -dx / l]
        };
        let normals = (0..N)
            .map(|i| {
                let (a, b) = (edge((i + N - 1) % N), edge(i));
                let (x, y) = (a[0] + b[0], a[1] + b[1]);
                let l = (x * x + y * y).sqrt().max(1e-9);
                [x / l, y / l]
            })
            .collect();
        Outline { points, normals }
    }

    /// Where the ray from `from` along `dir` leaves the outline, and the outline's normal there.
    fn cast(&self, from: [f32; 2], dir: [f32; 2]) -> ([f32; 2], [f32; 2]) {
        let n = self.points.len();
        let mut best: Option<(f32, usize, f32)> = None;
        for i in 0..n {
            let (a, b) = (self.points[i], self.points[(i + 1) % n]);
            let e = [b[0] - a[0], b[1] - a[1]];
            let det = dir[0] * (-e[1]) - dir[1] * (-e[0]);
            if det.abs() < 1e-12 {
                continue;
            }
            let w = [a[0] - from[0], a[1] - from[1]];
            let t = (w[0] * (-e[1]) - w[1] * (-e[0])) / det;
            let u = (dir[0] * w[1] - dir[1] * w[0]) / det;
            if t > 0.0 && (0.0..=1.0).contains(&u) && best.is_none_or(|(bt, ..)| t > bt) {
                best = Some((t, i, u));
            }
        }
        let (t, i, u) = best.unwrap_or((0.0, 0, 0.0));
        let (na, nb) = (self.normals[i], self.normals[(i + 1) % n]);
        let nu = lerp2(na, nb, u);
        let l = (nu[0] * nu[0] + nu[1] * nu[1]).sqrt().max(1e-9);
        ([from[0] + dir[0] * t, from[1] + dir[1] * t], [nu[0] / l, nu[1] / l])
    }
}

/// One spot of the glass's edge: where the roll over it starts (`q`, along the glass), the roll's
/// center, the glass's normal there, and the outward direction the frame faces (level, square to
/// z: the frame runs straight back).
#[derive(Clone, Copy)]
struct Edge {
    q: [f32; 2],
    center: V3,
    normal: V3,
    out: V3,
}

impl Edge {
    fn new(hit: [f32; 2], nu: [f32; 2]) -> Edge {
        let q = [hit[0] - ROLL * nu[0], hit[1] - ROLL * nu[1]];
        let (p, normal) = glass(q[0], q[1]);
        let (ts, ty) = (tangent_s(q[0], q[1]), tangent_y(q[0], q[1]));
        let o3 = add(mul(ts, nu[0]), mul(ty, nu[1]));
        let out = unit([o3[0], o3[1], 0.0]);
        Edge { q, center: sub(p, mul(normal, ROLL)), normal, out }
    }

    /// The roll over the edge, `t` from 0 (on the glass's face) to 1 (facing out, level).
    fn roll(&self, t: f32) -> V3 {
        let theta = dot(self.normal, self.out).clamp(-1.0, 1.0).acos();
        let dir = if theta < 1e-4 {
            self.normal
        } else {
            let s = theta.sin();
            add(mul(self.normal, ((1.0 - t) * theta).sin() / s), mul(self.out, (t * theta).sin() / s))
        };
        add(self.center, mul(dir, ROLL))
    }

    /// The frame's wall, `d` mm behind the roll.
    fn wall(&self, d: f32) -> V3 {
        sub(add(self.center, mul(self.out, ROLL)), mul(Z, d))
    }

    /// The frame's back edge, `g` from 0 (the wall) to π/2 (facing back).
    fn back_roll(&self, g: f32) -> V3 {
        let base = add(sub(self.center, mul(Z, WALL)), mul(self.out, ROLL - BACK_ROLL));
        add(base, mul(add(mul(self.out, g.cos()), mul(Z, -g.sin())), BACK_ROLL))
    }

    /// Where the Light Seal's cross-section is laid out from: the frame's back edge, outside.
    fn seal_origin(&self) -> V3 {
        self.wall(WALL)
    }
}

/// The eye side behind the glass at `q` (along the glass), `f` of the way from the edge (0) to the
/// middle (1): the frame's back edge carried in at its depth.
fn eye_side(e: &Edge, q: [f32; 2], f: f32) -> V3 {
    let (p, n) = glass(q[0], q[1]);
    let p = sub(sub(p, mul(n, ROLL)), mul(Z, WALL + BACK_ROLL));
    add(p, mul(e.out, (ROLL - BACK_ROLL) * (1.0 - f)))
}

/// How finely each part is meshed.
#[derive(Clone, Copy)]
struct Grid {
    screen: [usize; 2],
    ring: usize,
    roll: usize,
    wall: usize,
    back: usize,
    eye: usize,
    seal: usize,
    strap: usize,
    band: usize,
    round: usize,
    ribs: bool,
    small: bool,
}

impl Grid {
    const fn of(detail: Detail) -> Grid {
        match detail {
            Detail::High => Grid {
                screen: [32, 24],
                ring: 6,
                roll: 4,
                wall: 2,
                back: 3,
                eye: 8,
                seal: 28,
                strap: 40,
                band: 80,
                round: 28,
                ribs: true,
                small: true,
            },
            Detail::Low => Grid {
                screen: [16, 10],
                ring: 3,
                roll: 3,
                wall: 1,
                back: 1,
                eye: 3,
                seal: 12,
                strap: 10,
                band: 24,
                round: 12,
                ribs: false,
                small: false,
            },
        }
    }
}

/// A mesh being built: grids of points, each closed or open, and the parts they make.
struct Builder {
    mesh: Mesh,
    part: Option<(Role, u32, u32)>,
}

impl Builder {
    fn begin(&mut self, role: Role) {
        self.end();
        self.part = Some((role, self.mesh.indices.len() as u32, self.mesh.positions.len() as u32));
    }

    fn end(&mut self) {
        if let Some((role, first, vertex_first)) = self.part.take() {
            let count = self.mesh.indices.len() as u32 - first;
            let vertex_count = self.mesh.positions.len() as u32 - vertex_first;
            self.mesh.parts.push(Part { role, panel: 0, first, count, vertex_first, vertex_count });
        }
    }

    /// A grid of `pts[a][b]`, `a` round (closed when `wrap`, with a seam column so its UVs run
    /// 0..1) and `b` across. Triangles wind counter-clockwise about `da × db`, or the other way
    /// with `flip`; normals are the triangles', averaged at each vertex (and across the seam).
    fn grid(&mut self, pts: &[Vec<V3>], wrap: bool, flip: bool, uv: impl Fn(f32, f32) -> [f32; 2]) {
        let (na, nb) = (pts.len() + usize::from(wrap), pts[0].len());
        let at = |a: usize| &pts[a % pts.len()];
        let base = self.mesh.positions.len();
        let mut normals = vec![[0.0f32; 3]; na * nb];
        for a in 0..na {
            for b in 0..nb {
                self.mesh.positions.push(at(a)[b]);
                let u = a as f32 / (na - 1).max(1) as f32;
                let v = b as f32 / (nb - 1).max(1) as f32;
                self.mesh.uvs.push(uv(u, v).map(|c| c.clamp(0.0, 1.0)));
            }
        }
        let id = |a: usize, b: usize| a * nb + b;
        for a in 0..na - 1 {
            for b in 0..nb - 1 {
                let quad = [id(a, b), id(a + 1, b), id(a + 1, b + 1), id(a, b + 1)];
                let tris = if flip {
                    [[quad[0], quad[3], quad[2]], [quad[0], quad[2], quad[1]]]
                } else {
                    [[quad[0], quad[1], quad[2]], [quad[0], quad[2], quad[3]]]
                };
                for t in tris {
                    let p = t.map(|i| self.mesh.positions[base + i]);
                    let n = cross(sub(p[1], p[0]), sub(p[2], p[0]));
                    if dot(n, n) < 1e-14 {
                        continue;
                    }
                    for &i in &t {
                        normals[i] = add(normals[i], n);
                    }
                    self.mesh.indices.extend(t.map(|i| (base + i) as u32));
                }
            }
        }
        if wrap {
            for b in 0..nb {
                let n = add(normals[id(0, b)], normals[id(na - 1, b)]);
                normals[id(0, b)] = n;
                normals[id(na - 1, b)] = n;
            }
        }
        self.mesh.normals.extend(normals.into_iter().map(unit));
    }

    /// A closed loop of points swept along a path: `ring(i, t)` is the loop at path point `i` of
    /// `n` (`t` its share of the way), and the ends are capped flat.
    fn sweep(&mut self, n: usize, ring: impl Fn(usize, f32) -> Vec<V3>, flip: bool) {
        let rings: Vec<Vec<V3>> = (0..n).map(|i| ring(i, i as f32 / (n - 1) as f32)).collect();
        let around = rings[0].len();
        let pts: Vec<Vec<V3>> = (0..around).map(|k| rings.iter().map(|r| r[k]).collect()).collect();
        self.grid(&pts, true, flip, |u, v| [v, u]);
        let mid = |r: &Vec<V3>| mul(r.iter().fold([0.0; 3], |s, &p| add(s, p)), 1.0 / r.len() as f32);
        for (r, end) in [(&rings[0], false), (&rings[n - 1], true)] {
            let c = mid(r);
            let cap: Vec<Vec<V3>> = r.iter().map(|&p| vec![p, c]).collect();
            self.grid(&cap, true, flip == end, |u, v| [u, v]);
        }
    }

    /// A prism standing on `base` along `up`: the loop `shape(angle)` (in the `x` and `y` axes'
    /// plane, mm) extruded `height`, both ends capped, UVs planar across the caps.
    fn prism(&mut self, base: V3, up: V3, x: V3, n: usize, height: f32, shape: impl Fn(f32) -> [f32; 2]) {
        let y = unit(cross(up, x));
        let x = unit(cross(y, up));
        let loop2: Vec<[f32; 2]> = (0..n).map(|k| shape(TAU * k as f32 / n as f32)).collect();
        let reach = loop2.iter().fold(1e-3f32, |m, p| m.max(p[0].abs()).max(p[1].abs()));
        let place = |p: [f32; 2], h: f32| add(add(base, mul(up, h)), add(mul(x, p[0]), mul(y, p[1])));
        let side: Vec<Vec<V3>> = loop2.iter().map(|&p| vec![place(p, 0.0), place(p, height)]).collect();
        self.grid(&side, true, false, |u, v| [u, v]);
        let planar = move |p: [f32; 2]| [0.5 + p[0] / (2.0 * reach), 0.5 - p[1] / (2.0 * reach)];
        for (h, flip) in [(height, false), (0.0, true)] {
            let c = place([0.0, 0.0], h);
            let cap: Vec<Vec<V3>> = loop2.iter().map(|&p| vec![place(p, h), c]).collect();
            // The cap's UVs are planar: each vertex's from where it is across the loop.
            let start = self.mesh.uvs.len();
            self.grid(&cap, true, flip, |_, _| [0.5, 0.5]);
            for (k, uv) in self.mesh.uvs[start..].iter_mut().enumerate() {
                let (a, b) = (k / 2, k % 2);
                *uv = if b == 1 { [0.5, 0.5] } else { planar(loop2[a % loop2.len()]) };
            }
        }
    }
}

/// A rounded rectangle `w` by `h` with corners of radius `r`, at `angle` round it.
fn stadium(w: f32, h: f32, r: f32, angle: f32) -> [f32; 2] {
    let (s, c) = angle.sin_cos();
    let e = 2.0 / (2.0 + 6.0 * (1.0 - 2.0 * r / w.min(h)).clamp(0.0, 1.0));
    [w / 2.0 * c.signum() * c.abs().powf(e), h / 2.0 * s.signum() * s.abs().powf(e)]
}

/// A point on a cubic Bézier through `p`.
fn bezier(p: [V3; 4], t: f32) -> V3 {
    let u = 1.0 - t;
    add(add(mul(p[0], u * u * u), mul(p[1], 3.0 * u * u * t)), add(mul(p[2], 3.0 * u * t * t), mul(p[3], t * t * t)))
}

/// The mesh of a Vision Pro body at `detail`.
pub(super) fn mesh(body: &Body, detail: Detail) -> Mesh {
    let g = Grid::of(detail);
    let mut b = Builder { mesh: Mesh::default(), part: None };
    let outline = Outline::new();
    let screen = body.screens.first().cloned();
    let [l, r, bottom, top] = screen.as_ref().map(|s| s.rect()).unwrap_or([-40.0, 40.0, -30.0, 30.0]);
    let center = [(l + r) / 2.0, (bottom + top) / 2.0];
    let [nc, nr] = g.screen;
    let sx = |j: usize| l + (r - l) * j as f32 / nc as f32;
    let sy = |i: usize| bottom + (top - bottom) * i as f32 / nr as f32;

    // The screen, set into the glass along its curve.
    b.begin(Role::Screen(super::Display::Main));
    let pts: Vec<Vec<V3>> = (0..=nc).map(|j| (0..=nr).map(|i| glass(sx(j), sy(i)).0).collect()).collect();
    b.grid(&pts, false, false, |u, v| [u, 1.0 - v]);

    // The screen's edge, counter-clockwise from its bottom-left as the front is seen: the glass's
    // inner edge, each point the start of a column out to the outline.
    let mut rim: Vec<[f32; 2]> = Vec::new();
    rim.extend((0..nc).map(|j| [sx(j), sy(0)]));
    rim.extend((0..nr).map(|i| [sx(nc), sy(i)]));
    rim.extend((0..nc).map(|j| [sx(nc - j), sy(nr)]));
    rim.extend((0..nr).map(|i| [sx(0), sy(nr - i)]));
    let edges: Vec<Edge> = rim
        .iter()
        .map(|&p| {
            let d = [p[0] - center[0], p[1] - center[1]];
            let len = (d[0] * d[0] + d[1] * d[1]).sqrt().max(1e-6);
            let (hit, nu) = outline.cast(center, [d[0] / len, d[1] / len]);
            Edge::new(hit, nu)
        })
        .collect();

    // The glass round the screen, rolling over the edge.
    b.begin(Role::Glass);
    let cols: Vec<Vec<V3>> = rim
        .iter()
        .zip(&edges)
        .map(|(&p, e)| {
            let mut c: Vec<V3> = (0..=g.ring)
                .map(|k| {
                    let q = lerp2(p, e.q, k as f32 / g.ring as f32);
                    glass(q[0], q[1]).0
                })
                .collect();
            c[g.ring] = e.roll(0.0);
            c.extend((1..=g.roll).map(|k| e.roll(GLASS_ROLL * k as f32 / g.roll as f32)));
            c
        })
        .collect();
    b.grid(&cols, true, true, |u, v| [u, v]);

    // The frame: the rest of the roll, the wall, the back edge.
    b.begin(Role::Shell);
    let frame = |e: &Edge| {
        let mut c: Vec<V3> = (0..=g.roll).map(|k| e.roll(GLASS_ROLL + (1.0 - GLASS_ROLL) * k as f32 / g.roll as f32)).collect();
        c.extend((1..=g.wall).map(|k| e.wall(WALL * k as f32 / g.wall as f32)));
        c.extend((1..=g.back).map(|k| e.back_roll(FRAC_PI_2 * k as f32 / g.back as f32)));
        c
    };
    let cols: Vec<Vec<V3>> = edges.iter().map(frame).collect();
    b.grid(&cols, true, true, |u, v| [u, v]);

    // The eye side, from the frame's back edge in to the middle.
    b.begin(Role::Back);
    let middle = eye_side(&edges[0], center, 1.0);
    let cols: Vec<Vec<V3>> = edges
        .iter()
        .map(|e| {
            let mut c = vec![e.back_roll(FRAC_PI_2)];
            c.extend((1..g.eye).map(|k| {
                let f = k as f32 / g.eye as f32;
                eye_side(e, lerp2(e.q, center, f), f)
            }));
            // The middle is one point for every column.
            c.push(middle);
            c
        })
        .collect();
    b.grid(&cols, true, true, |u, v| [u, v]);

    // The top of the frame at `s`: the edge there.
    let top_edge = |s: f32| {
        let d = [s - center[0], HALF[1] - center[1]];
        let len = (d[0] * d[0] + d[1] * d[1]).sqrt();
        let (hit, nu) = outline.cast(center, [d[0] / len, d[1] / len]);
        Edge::new(hit, nu)
    };
    let up = [0.0, 1.0, 0.0];
    if g.small {
        // The top button and the Digital Crown, each in its recess, standing up from the top of the
        // frame a little behind the glass.
        let key = |b: &mut Builder, role: Role, s: f32, shape: &dyn Fn(f32, f32) -> [f32; 2], height: f32| {
            let e = top_edge(s);
            let base = e.wall(0.45 * WALL);
            let x = [1.0, 0.0, 0.0];
            b.begin(Role::Recess);
            b.prism(sub(base, mul(up, 0.6)), up, x, g.round, 0.9, |a| shape(a, 0.5));
            b.begin(role);
            b.prism(sub(base, mul(up, 0.6)), up, x, g.round, height + 0.6, |a| shape(a, 0.0));
        };
        let [bl, bw, bh] = BUTTON;
        let button = |a: f32, grow: f32| stadium(bl + 2.0 * grow, bw + 2.0 * grow, bw / 2.0 + grow, a);
        key(&mut b, Role::Button, BUTTON_AT, &button, bh);
        let [cd, ch] = CROWN;
        let crown = |a: f32, grow: f32| {
            let r = cd / 2.0 + grow + if grow == 0.0 { 0.25 * (24.0 * a).cos() } else { 0.0 };
            [r * a.cos(), r * a.sin()]
        };
        key(&mut b, Role::Crown, CROWN_AT, &crown, ch);
        // The vents: slots along the top, either side of the middle.
        b.begin(Role::Recess);
        for k in -10..=10 {
            let s = 4.2 * k as f32;
            if k == 0 {
                continue;
            }
            let e = top_edge(s);
            let base = e.wall(0.5 * WALL);
            b.prism(sub(base, mul(up, 0.3)), up, [1.0, 0.0, 0.0], 8, 0.42, |a| stadium(1.2, 0.62 * WALL, 0.55, a));
        }
    }

    // The lenses on the eye side.
    b.begin(Role::Camera);
    for side in [-1.0f32, 1.0] {
        let q = [side * LENS_AT, center[1]];
        let d = [q[0] - center[0], q[1] - center[1]];
        let len = (d[0] * d[0] + d[1] * d[1]).sqrt().max(1e-6);
        let (hit, nu) = outline.cast(center, [d[0] / len, d[1] / len]);
        let e = Edge::new(hit, nu);
        let span = ((e.q[0] - center[0]).powi(2) + (e.q[1] - center[1]).powi(2)).sqrt();
        let p = eye_side(&e, q, 1.0 - len / span);
        // Square to the eye side, which follows the glass's curve: sunk in at its rim, standing
        // proud in its middle.
        let back = mul(glass(q[0], q[1]).1, -1.0);
        b.prism(sub(p, mul(back, 3.0)), back, [-1.0, 0.0, 0.0], g.round, 5.0, |a| [LENS / 2.0 * a.cos(), LENS / 2.0 * a.sin()]);
    }

    // The Light Seal: a cushion round the back of the frame, deeper at the temples.
    b.begin(Role::Seal);
    let cols: Vec<Vec<V3>> = edges
        .iter()
        .map(|e| {
            let deep = SEAL[0] + SEAL[1] * (e.q[0] / HALF[0]).powi(2);
            let origin = e.seal_origin();
            (0..g.seal)
                .map(|k| {
                    let a = TAU * k as f32 / g.seal as f32;
                    let (s, c) = a.sin_cos();
                    // Out (along the frame's outward direction) and back (-z), a soft-cornered loop
                    // that starts tucked inside the frame and swells past it.
                    let e2 = 2.0 / 2.6;
                    let o = -SEAL_IN / 2.0 + (SEAL_IN / 2.0 + SEAL_BULGE) * c.signum() * c.abs().powf(e2);
                    let back = deep / 2.0 - 2.0 + (deep / 2.0 + 2.0) * s.signum() * s.abs().powf(e2);
                    add(add(origin, mul(e.out, o)), mul(Z, -back))
                })
                .collect()
        })
        .collect();
    // Round the seal's cross-section first, then along the frame: transpose to rows along it.
    let along: Vec<Vec<V3>> = (0..g.seal).map(|k| cols.iter().map(|c| c[k]).collect()).collect();
    b.wrap_both(&along, |u, v| [v, u]);

    // The audio straps: from the frame's sides, past the seal, back to the band.
    b.begin(Role::AudioStrap);
    for side in [-1.0f32, 1.0] {
        let e = {
            let (hit, nu) = outline.cast(center, [side, 0.0]);
            Edge::new(hit, nu)
        };
        let root = e.wall(0.45 * WALL);
        let root = [root[0] - side * 1.5, root[1] - 2.0, root[2]];
        // Out past the seal's swell, then in toward the ear.
        let end = [side * BAND_JOIN[0], -3.0, BAND_JOIN[1] + 6.0];
        let path = [root, add(root, [side * 8.0, 0.0, -30.0]), add(end, [side * 12.0, 0.0, 34.0]), end];
        b.sweep(
            g.strap,
            |_, t| {
                let p = bezier(path, t);
                let tangent = unit(sub(bezier(path, (t + 0.01).min(1.0)), bezier(path, (t - 0.01).max(0.0))));
                let up = unit(sub(up, mul(tangent, dot(up, tangent))));
                let out = unit(cross(up, tangent));
                // A speaker pod swells the strap over the ear.
                let pod = (-((t - 0.72) / 0.12).powi(2)).exp();
                let th = STRAP[0] + (POD[0] - STRAP[0]) * pod;
                let h = STRAP[1] + (POD[1] - STRAP[1]) * pod;
                let n = if g.ribs { 20 } else { 10 };
                (0..n)
                    .map(|k| {
                        let [a, c] = stadium(th, h, th / 2.0, TAU * k as f32 / n as f32);
                        add(p, add(mul(out, a), mul(up, c)))
                    })
                    .collect()
            },
            false,
        );
    }

    // The Solo Knit Band round the back of the head, ribbed along its length.
    b.begin(Role::Knit);
    let band_at = |theta: f32| -> (V3, V3, V3) {
        let p = [BAND_JOIN[0] * theta.cos(), -3.0 - BAND_DROP * theta.sin().max(0.0), BAND_JOIN[1] - BAND_BACK * theta.sin()];
        let d = [-BAND_JOIN[0] * theta.sin(), -BAND_DROP * theta.cos() * f32::from(theta.sin() > 0.0), -BAND_BACK * theta.cos()];
        let tangent = unit(d);
        let up = unit(sub(up, mul(tangent, dot(up, tangent))));
        // Out: away from the head.
        let out = unit(cross(tangent, up));
        (p, up, out)
    };
    let lead = 0.06;
    b.sweep(
        g.band,
        |_, t| {
            let theta = -lead + (PI + 2.0 * lead) * t;
            let (p, up, out) = band_at(theta);
            let h = BAND[1] + (BAND[2] - BAND[1]) * theta.sin().max(0.0);
            let th = BAND[0];
            // Outer face bottom to top (ribbed), the top's round, the inner face down, the bottom's.
            // As many points down every section (four a rib at the back), the ribs closer where
            // the band is narrower.
            let rows = if g.ribs { (BAND[2] / RIB[0] * 4.0).round() as usize } else { 4 };
            let pitch = RIB[0] * h / BAND[2];
            let mut pts: Vec<[f32; 2]> = Vec::new();
            let flat = h / 2.0 - th / 2.0;
            for k in 0..=rows {
                let y = -flat + 2.0 * flat * k as f32 / rows as f32;
                let rib = if g.ribs { RIB[1] * (0.5 + 0.5 * (TAU * y / pitch).cos()) } else { 0.0 };
                pts.push([th / 2.0 + rib, y]);
            }
            for k in 1..6 {
                let a = PI * k as f32 / 6.0;
                pts.push([th / 2.0 * a.cos(), flat + th / 2.0 * a.sin()]);
            }
            for k in 0..=3 {
                pts.push([-th / 2.0, flat - 2.0 * flat * k as f32 / 3.0]);
            }
            for k in 1..6 {
                let a = PI + PI * k as f32 / 6.0;
                pts.push([th / 2.0 * a.cos(), -flat + th / 2.0 * a.sin()]);
            }
            pts.into_iter().map(|[o, y]| add(p, add(mul(out, o), mul(up, y)))).collect()
        },
        true,
    );

    if g.small {
        // The Fit Dial on the band's right, behind the ear.
        b.begin(Role::Knob);
        let (p, up, out) = band_at(DIAL[0]);
        let base = add(p, mul(out, BAND[0] / 2.0 - 0.5));
        b.prism(base, out, up, g.round * 2, DIAL[2], |a| {
            let r = DIAL[1] / 2.0 + 0.35 * (30.0 * a).cos();
            [r * a.cos(), r * a.sin()]
        });
    }
    b.end();
    b.mesh
}

impl Builder {
    /// A grid closed both ways (a torus): `pts[a][b]`, both indices wrapping.
    fn wrap_both(&mut self, pts: &[Vec<V3>], uv: impl Fn(f32, f32) -> [f32; 2]) {
        let mut closed: Vec<Vec<V3>> = pts.to_vec();
        for row in &mut closed {
            row.push(row[0]);
        }
        let start = self.mesh.normals.len();
        self.grid(&closed, true, false, uv);
        // The seam across `b`: average its two copies' normals.
        let nb = closed[0].len();
        let na = closed.len() + 1;
        for a in 0..na {
            let (i, j) = (start + a * nb, start + a * nb + nb - 1);
            let n = unit(add(self.mesh.normals[i], self.mesh.normals[j]));
            self.mesh.normals[i] = n;
            self.mesh.normals[j] = n;
        }
    }
}
