//! Sculpted parts (#1450): shapes a rounded box can't make, for a body as detailed as a car's
//! cabin. A [`Sculpt`] is a rounded box in any orientation, a surface of revolution (a knob, a vent's
//! bezel, a button, knurled where it says) or a loft through closed sections (a dash's pad, a
//! steering wheel's spoke, a pillar, a seam's tube). Each is closed and faces out, whichever way
//! its sections run.
//!
//! The mesh draws every sculpt of one role as one part ([`fn@super::mesh`]), so a cabin of a
//! thousand pieces is a few dozen draws. Each vertex carries an occlusion term ([`super::Mesh::ao`])
//! the sculpt authors: darker where a part meets what it sits on, or in a crease of its own.
//!
//! The helpers here build sections and frames: a rounded polygon, a circle, a tube along a path,
//! the orientation of a part from its axes.

use super::Role;

/// A point or direction, mm, in the body's frame.
pub type V3 = [f32; 3];

/// A sculpted part: what it is, its shape, and whether [`super::Detail::Low`] leaves it out.
#[derive(Clone, Debug, PartialEq)]
pub struct Sculpt {
    pub role: Role,
    /// A small part: Low detail leaves it out.
    pub minor: bool,
    pub form: Form,
}

/// A sculpt's shape.
#[derive(Clone, Debug, PartialEq)]
pub enum Form {
    /// A rounded box `size` mm round `center`, its local x, y and z along `axes` (orthonormal,
    /// right-handed); its outline's corners are `radius`, its front and back edges rounded over by
    /// `bevel`. Occlusion runs from `ao` at its back (local -z) to none at its front.
    Slab { center: V3, axes: [V3; 3], size: V3, radius: f32, bevel: f32, ao: f32 },
    /// A surface of revolution about local z (`axes[2]`) through `center`: `profile` is (radius, z)
    /// from one pole (radius 0) to the other, or a closed loop clear of the axis (a ring, which
    /// starts off it), round `segments` steps. A repeated profile point is a crease. `knurl` cuts
    /// ridges round the profile points it names. Occlusion runs from `ao[0]` at the lowest z to
    /// `ao[1]` at the highest.
    Lathe { center: V3, axes: [V3; 3], profile: Vec<[f32; 2]>, segments: u32, knurl: Option<Knurl>, ao: [f32; 2] },
    /// Closed sections, each the same number of points, lofted in order and closed at each end by a
    /// point at the end section's middle. A repeated section is a crease, a repeated point in every
    /// section a crease along the loft. `ao` is each section point's occlusion (empty: none).
    Loft { sections: Vec<Vec<V3>>, ao: Vec<f32> },
}

/// Ridges round a lathe: `count` of them, `depth` mm deep, cut into the profile's points from
/// `rows[0]` to `rows[1]` (inclusive).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Knurl {
    pub count: u32,
    pub depth: f32,
    pub rows: [usize; 2],
}

/// The body's own axes.
pub const AXES: [V3; 3] = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];

pub fn add(a: V3, b: V3) -> V3 {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

pub fn sub(a: V3, b: V3) -> V3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

pub fn scale(a: V3, k: f32) -> V3 {
    [a[0] * k, a[1] * k, a[2] * k]
}

pub fn dot(a: V3, b: V3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

pub fn cross(a: V3, b: V3) -> V3 {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

pub fn length(a: V3) -> f32 {
    dot(a, a).sqrt()
}

pub fn normalize(a: V3) -> V3 {
    let l = length(a);
    if l > 1e-12 { scale(a, 1.0 / l) } else { [0.0, 0.0, 1.0] }
}

/// `a` + `x`·ex + `y`·ey + `z`·ez.
pub fn at(a: V3, axes: &[V3; 3], [x, y, z]: V3) -> V3 {
    add(a, add(add(scale(axes[0], x), scale(axes[1], y)), scale(axes[2], z)))
}

/// Axes turned from the body's: about x by `tilt` (local +y tips toward -z, as a block's tilt),
/// then about y by `yaw` (local +z swings toward +x), then about z by `roll` (counter-clockwise
/// seen from the front).
pub fn turned(tilt: f32, yaw: f32, roll: f32) -> [V3; 3] {
    let rx = |v: V3| {
        let (s, c) = tilt.sin_cos();
        [v[0], v[1] * c + v[2] * s, -v[1] * s + v[2] * c]
    };
    let ry = |v: V3| {
        let (s, c) = yaw.sin_cos();
        [v[0] * c + v[2] * s, v[1], -v[0] * s + v[2] * c]
    };
    let rz = |v: V3| {
        let (s, c) = roll.sin_cos();
        [v[0] * c - v[1] * s, v[0] * s + v[1] * c, v[2]]
    };
    // Rolled in its own plane first, then yawed, then tilted: the order a part is posed in.
    AXES.map(|a| rx(ry(rz(a))))
}

/// Orthonormal axes whose z is `z` and whose x is as near `x` as that allows.
pub fn frame(x: V3, z: V3) -> [V3; 3] {
    let ez = normalize(z);
    let mut ex = sub(x, scale(ez, dot(x, ez)));
    if length(ex) < 1e-6 {
        ex = if ez[0].abs() < 0.9 { [1.0, 0.0, 0.0] } else { [0.0, 1.0, 0.0] };
        ex = sub(ex, scale(ez, dot(ex, ez)));
    }
    let ex = normalize(ex);
    [ex, cross(ez, ex), ez]
}

/// A closed polygon through `corners` (2D), each corner rounded by its radius with `n` points (a
/// quadratic curve from where the rounding leaves one edge to where it meets the next): `n` points
/// per corner, so polygons of as many corners have as many points.
pub fn rounded_polygon(corners: &[[f32; 2]], radii: &[f32], n: usize) -> Vec<[f32; 2]> {
    let k = corners.len();
    let mut out = Vec::with_capacity(k * n);
    for i in 0..k {
        let (p, c, q) = (corners[(i + k - 1) % k], corners[i], corners[(i + 1) % k]);
        let d = |a: [f32; 2], b: [f32; 2]| ((b[0] - a[0]).powi(2) + (b[1] - a[1]).powi(2)).sqrt();
        let r = radii[i].min(d(p, c) * 0.49).min(d(c, q) * 0.49).max(0.0);
        let toward = |a: [f32; 2], len: f32| {
            let l = d(c, a).max(1e-9);
            [c[0] + (a[0] - c[0]) * len / l, c[1] + (a[1] - c[1]) * len / l]
        };
        let (a, b) = (toward(p, r), toward(q, r));
        for j in 0..n {
            let t = if n == 1 { 0.5 } else { j as f32 / (n - 1) as f32 };
            let w = [(1.0 - t) * (1.0 - t), 2.0 * t * (1.0 - t), t * t];
            out.push([w[0] * a[0] + w[1] * c[0] + w[2] * b[0], w[0] * a[1] + w[1] * c[1] + w[2] * b[1]]);
        }
    }
    out
}

/// A rounded rectangle `half` mm each way round the origin, corners `r`, `n` points each.
#[cfg(test)]
pub fn rounded_rect(half: [f32; 2], r: f32, n: usize) -> Vec<[f32; 2]> {
    let [x, y] = half;
    rounded_polygon(&[[x, y], [-x, y], [-x, -y], [x, -y]], &[r; 4], n)
}

/// A circle of `radius` round the origin, `n` points.
pub fn circle(radius: f32, n: usize) -> Vec<[f32; 2]> {
    (0..n)
        .map(|i| {
            let (s, c) = (i as f32 / n as f32 * std::f32::consts::TAU).sin_cos();
            [radius * c, radius * s]
        })
        .collect()
}

/// A 2D outline placed in the plane through `center` spanned by `ex` and `ey`.
pub fn place(outline: &[[f32; 2]], center: V3, ex: V3, ey: V3) -> Vec<V3> {
    outline.iter().map(|p| add(center, add(scale(ex, p[0]), scale(ey, p[1])))).collect()
}

/// Sections of `outline` along `path`, each across the path's direction there: its x toward `up`
/// crossed with the direction (a horizontal path's outline stands with its y up), scaled by
/// `widths` (one per path point, or empty for 1).
pub fn sweep(path: &[V3], outline: &[[f32; 2]], up: V3, widths: &[f32]) -> Vec<Vec<V3>> {
    let n = path.len();
    (0..n)
        .map(|i| {
            let (a, b) = (path[i.saturating_sub(1)], path[(i + 1).min(n - 1)]);
            let t = normalize(sub(b, a));
            let ex = normalize(cross(up, t));
            let ex = if length(ex) < 1e-6 { normalize(cross([1.0, 0.0, 0.0], t)) } else { ex };
            let ey = cross(t, ex);
            let k = widths.get(i).copied().unwrap_or(1.0);
            let scaled: Vec<[f32; 2]> = outline.iter().map(|p| [p[0] * k, p[1] * k]).collect();
            place(&scaled, path[i], ex, ey)
        })
        .collect()
}

/// Points spaced `step` mm apart along a polyline, with the direction there: where stitches go.
pub fn along(path: &[V3], step: f32) -> Vec<(V3, V3)> {
    let mut out = Vec::new();
    let mut carry = step / 2.0;
    for w in path.windows(2) {
        let d = sub(w[1], w[0]);
        let len = length(d);
        if len < 1e-6 {
            continue;
        }
        let dir = scale(d, 1.0 / len);
        let mut s = carry;
        while s < len {
            out.push((add(w[0], scale(dir, s)), dir));
            s += step;
        }
        carry = s - len;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turned_axes_stay_orthonormal_and_right_handed() {
        for (t, y, r) in [(0.3, 0.0, 0.0), (0.0, 1.1, 0.0), (0.2, -0.7, 2.0)] {
            let a = turned(t, y, r);
            for i in 0..3 {
                assert!((length(a[i]) - 1.0).abs() < 1e-5);
                assert!(dot(a[i], a[(i + 1) % 3]).abs() < 1e-5);
            }
            assert!(dot(cross(a[0], a[1]), a[2]) > 0.99);
        }
        // A tilt leans local +y back as a block's does.
        assert!(turned(0.5, 0.0, 0.0)[1][2] < 0.0);
    }

    #[test]
    fn a_rounded_polygon_has_n_points_per_corner_and_stays_inside_its_corners() {
        let p = rounded_rect([10.0, 5.0], 2.0, 4);
        assert_eq!(p.len(), 16);
        assert!(p.iter().all(|q| q[0].abs() <= 10.0 + 1e-4 && q[1].abs() <= 5.0 + 1e-4));
        // A corner's rounding never passes the middle of its edges.
        let tight = rounded_polygon(&[[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]], &[5.0; 3], 3);
        assert!(tight.iter().all(|q| q[0] >= -1e-4 && q[1] >= -1e-4));
    }

    #[test]
    fn points_along_a_path_are_evenly_spaced() {
        let pts = along(&[[0.0; 3], [10.0, 0.0, 0.0], [10.0, 10.0, 0.0]], 2.0);
        assert_eq!(pts.len(), 10);
        for w in pts.windows(2) {
            let d = length(sub(w[1].0, w[0].0));
            assert!(d <= 2.0 + 1e-4, "{d}");
        }
    }
}
