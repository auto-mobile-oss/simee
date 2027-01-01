//! The scene's camera and the device's transform in it (#155), and the matrices they become: the
//! one camera both the desktop's 3D view and the API (`scene_describe`, `scene_render`) solve.
//! Column-major 4x4 matrices (`m[column][row]`), as `sim_body::body::HingeAxis::transform`
//! returns them; right-handed, depth 0..1 (wgpu).
//!
//! A [`Camera`] is a plain value: where it looks from (yaw, pitch), how far it is zoomed and
//! panned, and how much its framing is "the screen at 1:1" rather than "the whole body fitted".
//! It holds nothing about the window or the body, so one value means the same view in any slot,
//! and two values blend (the desktop's `Lerp`): every change of view is a motion of it.
//! [`Camera::solve`] turns it into matrices for one frame against that frame's [`Framing`].
//! [`Turn`] is the device's own flip and spin in the scene, blended the same way.
//!
//! The camera has a lens (#2156): a focal length ([`Camera::lens_mm`], a full-frame equivalent:
//! the vertical field of view is that of a 24 mm-high sensor behind it), where it focuses
//! ([`Focus`]: the live screen, the body or a distance) and how wide it opens ([`Camera::aperture`],
//! one over the f-number). The world is in real millimeters and the eye stands at a real distance,
//! so the lens is a physical one: its entrance pupil is `lens_mm / f_number` wide. A pinhole (the
//! default) draws everything sharp; an open lens is drawn by aperture accumulation
//! ([`Camera::solve_lens`]: the eye moved across the pupil, the view re-aimed so the focus plane
//! holds still, and the draws averaged). The center of the pupil is the pinhole's view, so a pick
//! or a locate through [`Camera::solve`] lands exactly where the sharp parts of the picture are.

use std::f32::consts::{PI, TAU};

use super::View;

/// A column-major 4x4 matrix.
pub type Mat4 = [[f32; 4]; 4];

pub const IDENTITY: Mat4 = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]];

/// `a * b`: `b` applies first.
pub fn mul(a: &Mat4, b: &Mat4) -> Mat4 {
    std::array::from_fn(|c| std::array::from_fn(|r| (0..4).map(|k| a[k][r] * b[c][k]).sum()))
}

/// Turns about x by `t` radians (counter-clockwise looking down the axis).
pub fn rot_x(t: f32) -> Mat4 {
    let (s, c) = t.sin_cos();
    [[1.0, 0.0, 0.0, 0.0], [0.0, c, s, 0.0], [0.0, -s, c, 0.0], [0.0, 0.0, 0.0, 1.0]]
}

pub fn rot_y(t: f32) -> Mat4 {
    let (s, c) = t.sin_cos();
    [[c, 0.0, -s, 0.0], [0.0, 1.0, 0.0, 0.0], [s, 0.0, c, 0.0], [0.0, 0.0, 0.0, 1.0]]
}

pub fn rot_z(t: f32) -> Mat4 {
    let (s, c) = t.sin_cos();
    [[c, s, 0.0, 0.0], [-s, c, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]]
}

pub fn translate([x, y, z]: [f32; 3]) -> Mat4 {
    [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [x, y, z, 1.0]]
}

/// A right-handed perspective projection onto wgpu's clip space (depth 0 at `near`, 1 at `far`).
pub fn perspective(fovy: f32, aspect: f32, near: f32, far: f32) -> Mat4 {
    let f = 1.0 / (fovy / 2.0).tan();
    [[f / aspect, 0.0, 0.0, 0.0], [0.0, f, 0.0, 0.0], [0.0, 0.0, far / (near - far), -1.0], [0.0, 0.0, near * far / (near - far), 0.0]]
}

/// The inverse of `m`, none when it has none (Gauss-Jordan in f64: a projection's far/near
/// ratio is large).
pub fn invert(m: &Mat4) -> Option<Mat4> {
    // Rows of `m` beside the identity.
    let mut a = [[0.0f64; 8]; 4];
    for r in 0..4 {
        for c in 0..4 {
            a[r][c] = f64::from(m[c][r]);
        }
        a[r][4 + r] = 1.0;
    }
    for col in 0..4 {
        let pivot = (col..4).max_by(|&i, &j| a[i][col].abs().total_cmp(&a[j][col].abs()))?;
        if a[pivot][col].abs() < 1e-12 {
            return None;
        }
        a.swap(col, pivot);
        let p = a[col][col];
        a[col].iter_mut().for_each(|v| *v /= p);
        let pivot_row = a[col];
        for row in a.iter_mut().enumerate().filter(|(r, _)| *r != col).map(|(_, row)| row) {
            let f = row[col];
            row.iter_mut().zip(pivot_row).for_each(|(v, p)| *v -= f * p);
        }
    }
    Some(std::array::from_fn(|c| std::array::from_fn(|r| a[r][4 + c] as f32)))
}

/// `m` applied to point `p`, divided through by w.
pub fn apply(m: &Mat4, [x, y, z]: [f32; 3]) -> [f32; 3] {
    let v: [f32; 4] = std::array::from_fn(|r| m[0][r] * x + m[1][r] * y + m[2][r] * z + m[3][r]);
    [v[0] / v[3], v[1] / v[3], v[2] / v[3]]
}

/// `m` applied to direction `v` (no translation).
pub fn turn(m: &Mat4, [x, y, z]: [f32; 3]) -> [f32; 3] {
    std::array::from_fn(|r| m[0][r] * x + m[1][r] * y + m[2][r] * z)
}

fn add(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

fn scale(a: [f32; 3], k: f32) -> [f32; 3] {
    a.map(|v| v * k)
}

fn length(a: [f32; 3]) -> f32 {
    a[0].hypot(a[1]).hypot(a[2])
}

/// `a` at `t` 0, `b` at 1, straight between.
pub fn mix(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

fn lerp3(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    std::array::from_fn(|k| mix(a[k], b[k], t))
}

/// `angle` plus whole turns, as close to `from` as it gets: the short way round.
pub fn nearest_turn(angle: f32, from: f32) -> f32 {
    angle + ((from - angle) / TAU).round() * TAU
}

/// The default lens's vertical field of view, radians. Face-on, the screen's plane is square to
/// the view, so perspective maps it to the window by a uniform scale (1:1 is exact) with any lens.
pub const FOVY: f32 = 24.0 * PI / 180.0;
/// The height of the sensor a focal length is measured against, mm: full frame.
pub const SENSOR_H_MM: f32 = 24.0;
/// The focal length whose field of view is [`FOVY`] (`12 / tan 12°`): the default lens.
pub const DEFAULT_LENS_MM: f32 = 56.455_563;
/// The shortest and longest focal lengths, mm.
pub const LENS_MIN_MM: f32 = 10.0;
pub const LENS_MAX_MM: f32 = 400.0;
/// The widest and narrowest an open lens's f-number goes.
pub const F_NUMBER_MIN: f32 = 1.0;
pub const F_NUMBER_MAX: f32 = 64.0;
/// The nearest and farthest a focus distance goes, mm from the eye.
pub const FOCUS_MIN_MM: f32 = 1.0;
pub const FOCUS_MAX_MM: f32 = 1_000_000.0;
/// How many draws an open lens averages for a picture: points spread evenly over its pupil.
pub const LENS_SAMPLES: usize = 16;
/// What the fitted framing fills of the slot's height (or width, if narrower): every corner of
/// the body's box inside it from wherever the camera looks, so an orbit keeps the body whole
/// (the distance follows the angle continuously; it never jumps).
const FILL: f32 = 0.88;
/// How far outside the body's bounding sphere the eye always stays, as a fraction of its radius:
/// however far a zoom brings the camera in (face on at 1:1 it is close) and wherever an orbit
/// takes it, the eye is never inside the body and the near plane never cuts it.
const CLEARANCE: f32 = 0.05;
/// How far the camera may tilt above or below the body.
pub const PITCH_LIMIT: f32 = super::PITCH_LIMIT_DEG * PI / 180.0;
/// Zoom, stops (powers of two) either side of the framing.
pub const ZOOM_LIMIT: f32 = super::ZOOM_LIMIT;
/// How far a pan may take the look-at point from the framing's, in slot heights at zoom 0
/// (half the slot: the body's center stays on screen).
pub const PAN_LIMIT: f32 = super::PAN_LIMIT_Y;
/// Orbit per point dragged, radians: a drag across a 400-point stage turns the body ~230°.
pub const ORBIT_PER_POINT: f32 = 0.01;

/// The vertical field of view of a `lens_mm` lens, radians: exactly [`FOVY`] for the default.
pub fn fovy_of(lens_mm: f32) -> f32 {
    if lens_mm == DEFAULT_LENS_MM { FOVY } else { 2.0 * (SENSOR_H_MM / 2.0 / lens_mm.max(1e-3)).atan() }
}

/// Where a lens focuses: a blend of the live screen's plane, the body's center and a distance,
/// each as its depth from the eye along the view, so a focus pull between any two is a straight
/// blend of the distances. A named target is one of them whole: [`Focus::SCREEN`] (the default),
/// [`Focus::DEVICE`], [`Focus::at_mm`]. A target follows the camera: focused on the screen, an
/// orbit or a zoom keeps the screen sharp.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Focus {
    /// The share of the screen's depth.
    pub screen: f32,
    /// The share of the body's center's depth.
    pub device: f32,
    /// Millimeters added: a distance's share times the distance.
    pub mm: f32,
}

impl Focus {
    pub const SCREEN: Focus = Focus { screen: 1.0, device: 0.0, mm: 0.0 };
    pub const DEVICE: Focus = Focus { screen: 0.0, device: 1.0, mm: 0.0 };

    /// `mm` from the eye, within [`FOCUS_MIN_MM`] and [`FOCUS_MAX_MM`].
    pub fn at_mm(mm: f32) -> Focus {
        Focus { screen: 0.0, device: 0.0, mm: mm.clamp(FOCUS_MIN_MM, FOCUS_MAX_MM) }
    }

    /// `a` at `t` 0, `b` at 1: the distance moves straight between theirs.
    pub fn lerp(a: Focus, b: Focus, t: f32) -> Focus {
        Focus { screen: mix(a.screen, b.screen, t), device: mix(a.device, b.device, t), mm: mix(a.mm, b.mm, t) }
    }

    /// The distance it focuses at, mm from the eye, with the screen `screen` and the body's center
    /// `device` mm deep.
    pub fn distance(self, screen: f32, device: f32) -> f32 {
        (self.screen * screen + self.device * device + self.mm).clamp(FOCUS_MIN_MM, FOCUS_MAX_MM)
    }
}

impl Default for Focus {
    fn default() -> Focus {
        Focus::SCREEN
    }
}

/// `n` points spread evenly over the unit disc (a Vogel spiral: equal area each, no two on a
/// line), the first nearest the center: where an open lens's draws stand on its pupil.
pub fn lens_samples(n: usize) -> Vec<[f32; 2]> {
    let golden = PI * (3.0 - 5f32.sqrt());
    (0..n)
        .map(|i| {
            let r = ((i as f32 + 0.5) / n as f32).sqrt();
            let (s, c) = (i as f32 * golden).sin_cos();
            [r * c, r * s]
        })
        .collect()
}

/// One draw of a camera solved for a slot: what [`Camera::solve_lens`] gives.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Solution {
    /// Projection times view.
    pub view_proj: Mat4,
    /// The eye, world mm (on the pupil, for a draw off its center).
    pub eye: [f32; 3],
    /// Where the lens focuses, mm from the eye along the view.
    pub focus_mm: f32,
    /// How wide the entrance pupil is, mm (0 for a pinhole).
    pub pupil_mm: f32,
}

/// A camera pose (see the module docs). All of it blends, so any two views have a path between.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Camera {
    /// About the vertical, radians: positive moves the camera to the right. Unbounded (an orbit
    /// can go round and round); motions take the short way ([`nearest_turn`]).
    pub yaw: f32,
    /// Radians above (positive) or below, within [`PITCH_LIMIT`].
    pub pitch: f32,
    /// Stops in (positive) or out from the framing, within [`ZOOM_LIMIT`].
    pub zoom: f32,
    /// Where the body sits off the framing's center, x right and y down, in slot heights at
    /// zoom 0: a pan follows the pointer at any zoom, and zooming keeps what's centered centered.
    pub pan: [f32; 2],
    /// 0 frames the whole body (its bounding sphere, centered); 1 frames the live screen so it
    /// lands exactly where the flat view draws it, one backdrop pixel per window pixel; between
    /// blends the two, so face-on and any 3D view move into each other smoothly.
    pub one_to_one: f32,
    /// The focal length, mm (full-frame equivalent), within [`LENS_MIN_MM`] and [`LENS_MAX_MM`]:
    /// a longer lens frames from farther away, so a lens change at a fixed framing is a dolly zoom.
    pub lens_mm: f32,
    /// Where the lens focuses.
    pub focus: Focus,
    /// One over the f-number: 0 is a pinhole (all sharp), 0.5 is f/2. It blends straight, as the
    /// pupil's width does.
    pub aperture: f32,
}

impl Default for Camera {
    fn default() -> Camera {
        Camera {
            yaw: 0.0,
            pitch: 0.0,
            zoom: 0.0,
            pan: [0.0; 2],
            one_to_one: 0.0,
            lens_mm: DEFAULT_LENS_MM,
            focus: Focus::SCREEN,
            aperture: 0.0,
        }
    }
}

impl Camera {
    /// A saved view: `View::Face` frames the screen at 1:1, the others fit the whole body.
    pub fn preset(v: View) -> Camera {
        let (yaw, pitch, one_to_one) = match v {
            View::ThreeQuarter => (28f32.to_radians(), 14f32.to_radians(), 0.0),
            View::Front => (0.0, 0.0, 0.0),
            View::Side => (105f32.to_radians(), 8f32.to_radians(), 0.0),
            View::Back => (PI, 0.0, 0.0),
            View::Face => (0.0, 0.0, 1.0),
        };
        Camera { yaw, pitch, one_to_one, ..Camera::default() }
    }

    /// Orbits by a drag of `dx`, `dy` points: the body turns with the pointer (a drag to the
    /// right swings the camera left), and a drag down tilts its top toward the viewer.
    pub fn orbit(self, dx: f32, dy: f32) -> Camera {
        if !(dx.is_finite() && dy.is_finite()) {
            return self;
        }
        let pitch = (self.pitch + dy * ORBIT_PER_POINT).clamp(-PITCH_LIMIT, PITCH_LIMIT);
        Camera { yaw: self.yaw - dx * ORBIT_PER_POINT, pitch, ..self }
    }

    /// Pans by `dx`, `dy` points in a slot of `slot` points (width, height): the body follows
    /// the pointer, as far as [`PAN_LIMIT`] (wider across a wide slot).
    pub fn pan_by(self, dx: f32, dy: f32, [w, h]: [f32; 2]) -> Camera {
        if ![dx, dy, w, h].iter().all(|v| v.is_finite()) {
            return self;
        }
        let h = h.max(1.0);
        let k = 1.0 / (h * self.zoom.exp2());
        let x_limit = super::pan_x_limit(w / h);
        let pan = [(self.pan[0] + dx * k).clamp(-x_limit, x_limit), (self.pan[1] + dy * k).clamp(-PAN_LIMIT, PAN_LIMIT)];
        Camera { pan, ..self }
    }

    /// Zooms by `stops` (positive in), within [`ZOOM_LIMIT`].
    pub fn zoom_by(self, stops: f32) -> Camera {
        let stops = if stops.is_finite() { stops } else { 0.0 };
        Camera { zoom: (self.zoom + stops).clamp(-ZOOM_LIMIT, ZOOM_LIMIT), ..self }
    }

    /// The vertical field of view, radians.
    pub fn fovy(&self) -> f32 {
        fovy_of(self.lens_mm)
    }

    /// The camera's turn, world to view (without the pull-back along z), looking at the back
    /// instead when `back`.
    fn rotation(&self, back: bool) -> Mat4 {
        mul(&rot_x(self.pitch), &rot_y(-self.yaw(back)))
    }

    fn yaw(&self, back: bool) -> f32 {
        if back { self.yaw + PI } else { self.yaw }
    }

    /// A direction given in the camera's frame (x right, y up, z toward the viewer), in the
    /// world.
    pub fn world(&self, v: [f32; 3], back: bool) -> [f32; 3] {
        turn(&mul(&rot_y(self.yaw(back)), &rot_x(-self.pitch)), v)
    }

    /// Projection times view for one frame of `f` in a slot of `size` device pixels, and the
    /// eye (world mm). `back`: the screen shown faces -z, so every yaw is from behind.
    pub fn solve(&self, f: &Framing, size: (u32, u32), back: bool) -> (Mat4, [f32; 3]) {
        self.solve_in(f, (size.0 as f32, size.1 as f32), back)
    }

    /// [`Camera::solve`] for a slot of `size` in any unit (the framing's `flat` in the same one):
    /// the picture is the same in points as in the device pixels the compositor draws.
    pub fn solve_in(&self, f: &Framing, size: (f32, f32), back: bool) -> (Mat4, [f32; 3]) {
        let s = self.solve_lens(f, size, back, [0.0; 2]);
        (s.view_proj, s.eye)
    }

    /// [`Camera::solve_in`] seen from `sample` of the lens's pupil (a point of the unit disc,
    /// [`lens_samples`]): the eye moved that far across it and the view sheared back so the focus
    /// plane draws where the pupil's center draws it. Points nearer or farther move apart in
    /// proportion to their distance from that plane, so the mean of the draws over the pupil is
    /// the lens's depth of field. The center, and any sample of a pinhole, is [`Camera::solve_in`].
    pub fn solve_lens(&self, f: &Framing, size: (f32, f32), back: bool, sample: [f32; 2]) -> Solution {
        let (w, h) = (size.0.max(1.0), size.1.max(1.0));
        let aspect = w / h;
        let fovy = self.fovy();
        let t = (fovy / 2.0).tan();
        let rotation = self.rotation(back);
        // How far back from the box's center every corner is inside FILL of the slot.
        let fit = {
            let ty = t * FILL;
            let tx = ty * aspect;
            (0..8).fold(1.0f32, |d, i| {
                let corner = [0, 1, 2].map(|k| if i >> k & 1 == 1 { f.half[k] } else { -f.half[k] });
                let [x, y, z] = turn(&rotation, corner);
                d.max(z + x.abs() / tx).max(z + y.abs() / ty)
            })
        };
        // The distance at which the screen's height covers the flat screen's pixels.
        let exact = f.screen_h.max(0.01) * h / (2.0 * t * f.flat[2].max(1.0));
        let blend = self.one_to_one.clamp(0.0, 1.0);
        // Face on at 1:1 the body bleeds past the screen's edge by its bezel. The 3D view's stage
        // leaves room for it (`super::screen_rect`), so this backs off only where that room is
        // short (a slot laid out without it, a body spun across it), and only as far as keeps
        // the whole body inside the slot.
        let base = (fit.ln() * (1.0 - blend) + exact.ln() * blend).exp().max(edge(f, &rotation, blend, (w, h), t));
        // Pans and the flat screen's offset from the slot's center, as world mm at the target.
        let per_height = 2.0 * base * t;
        let px = (self.pan[0] + blend * f.flat[0] / h) * per_height;
        let py = (self.pan[1] + blend * f.flat[1] / h) * per_height;
        let right = self.world([1.0, 0.0, 0.0], back);
        let up = self.world([0.0, 1.0, 0.0], back);
        let toward = self.world([0.0, 0.0, 1.0], back);
        let target = add(add(lerp3(f.center, f.screen, blend), scale(right, -px)), scale(up, py));
        let d = (base / self.zoom.exp2()).max(outside(f, target, toward));
        let reach = (length(f.half) + length(add(target, scale(f.center, -1.0)))) * 1.05;
        let (near, far) = ((d - reach).max(d * 0.02).max(0.1), d + reach.max(1.0));
        let view = mul(&mul(&translate([0.0, 0.0, -d]), &self.rotation(back)), &translate(target.map(|c| -c)));
        let eye = add(target, scale(toward, d));
        // Depth from the eye along the view.
        let depth = |p: [f32; 3]| (0..3).map(|k| (eye[k] - p[k]) * toward[k]).sum::<f32>();
        let focus_mm = self.focus.distance(depth(f.screen), depth(f.center));
        let pupil_mm = if self.aperture > 0.0 { self.lens_mm * self.aperture.min(1.0 / F_NUMBER_MIN) } else { 0.0 };
        let mut proj = perspective(fovy, aspect, near, far);
        let [ox, oy] = sample.map(|v| v * pupil_mm / 2.0);
        if ox == 0.0 && oy == 0.0 {
            return Solution { view_proj: mul(&proj, &view), eye, focus_mm, pupil_mm };
        }
        // Moved across the pupil, sheared so a point `focus_mm` deep lands where it did: x in
        // clip space is `fx (x - ox)` plus `fx ox` times its depth over the focus distance.
        proj[2][0] -= proj[0][0] * ox / focus_mm;
        proj[2][1] -= proj[1][1] * oy / focus_mm;
        let view = mul(&translate([-ox, -oy, 0.0]), &view);
        let eye = add(eye, add(scale(right, ox), scale(up, oy)));
        Solution { view_proj: mul(&proj, &view), eye, focus_mm, pupil_mm }
    }
}

/// The least distance back from the framing's aim point (the box's center blended toward the
/// screen by `blend`, before any pan) at which every corner of the box, turned into view by
/// `rotation`, is inside a slot of `w` by `h` px. The flat screen's offset from the slot's center
/// counts: the pan it adds grows with the distance. Each corner bounds the distance from below
/// at each of the slot's four edges (in view a corner is `x + a d` across with `(d - z) tan` of
/// room, linear in `d`; `ty` is the tangent of half the field of view). Measured from where the
/// camera looks, not from the box's center, it backs off exactly when the body would cross an
/// edge, never earlier.
fn edge(f: &Framing, rotation: &Mat4, blend: f32, (w, h): (f32, f32), ty: f32) -> f32 {
    let tx = ty * w / h;
    let aim = lerp3(f.center, f.screen, blend);
    // The flat screen's offset as view units per unit of distance: `px` and `py` in `solve`.
    let (ax, ay) = (blend * f.flat[0] / h * 2.0 * ty, blend * f.flat[1] / h * 2.0 * ty);
    (0..8).fold(0.0f32, |d, i| {
        let corner = [0, 1, 2].map(|k| f.center[k] - aim[k] + if i >> k & 1 == 1 { f.half[k] } else { -f.half[k] });
        let [x, y, z] = turn(rotation, corner);
        // Across the corner is at `x + ax d`, up at `y - ay d`: each edge is `s + a d <= (d - z) t`.
        [(x, ax, tx), (-x, -ax, tx), (-y, ay, ty), (y, -ay, ty)].into_iter().fold(d, |d, (s, a, t)| {
            let room = t - a;
            if room > 1e-6 { d.max((s + z * t) / room) } else { d }
        })
    })
}

/// The least distance back from `target` along `toward_eye` (a unit vector) that keeps the eye
/// outside the body's bounding sphere, [`CLEARANCE`] beyond it: the far side of where that ray
/// crosses the sphere, and where it misses no nearer than the foot of the perpendicular from the
/// center (a few mm at most: the target is near the body). The two meet at a tangent ray, so it
/// follows the angle and the target continuously: a zoom or an orbit that meets it slides along
/// the sphere instead of jumping.
fn outside(f: &Framing, target: [f32; 3], toward_eye: [f32; 3]) -> f32 {
    let r = length(f.half) * (1.0 + CLEARANCE);
    let o = add(target, scale(f.center, -1.0));
    let along: f32 = (0..3).map(|k| o[k] * toward_eye[k]).sum();
    let gap = along * along - (length(o).powi(2) - r * r);
    (gap.max(0.0).sqrt() - along).max(0.0)
}

/// What a frame's camera frames, world mm (the body as its placement lays it, under its
/// [`Turn`]), and where the flat view draws the screen.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Framing {
    /// The body's box (center, half extents): the camera orbits its center and fits it.
    pub center: [f32; 3],
    pub half: [f32; 3],
    /// The live screen's center, and its height (along world y, as the frame reads upright).
    pub screen: [f32; 3],
    pub screen_h: f32,
    /// The flat screen's center off the slot's center (x right, y down) and its height, device
    /// pixels.
    pub flat: [f32; 3],
}

/// The device's own transform in the scene, apart from the guest's orientation: turned over
/// about the vertical (`flip`, radians; π shows the back) and rolled about the view axis
/// (`spin`, radians, counter-clockwise as seen from the front). Both accumulate, so flipping
/// again keeps turning the same way.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Turn {
    pub flip: f32,
    pub spin: f32,
}

impl Turn {
    /// Turned over: the back faces where the screen did.
    pub fn flipped(self) -> bool {
        (self.flip / PI).round().rem_euclid(2.0) == 1.0
    }

    /// Half a turn further over.
    pub fn flip(self) -> Turn {
        Turn { flip: (self.flip / PI).round() * PI + PI, ..self }
    }

    /// `quarters` quarter turns clockwise as seen from the front (negative counter-clockwise),
    /// from the nearest quarter.
    pub fn spin_by(self, quarters: i32) -> Turn {
        let q = PI / 2.0;
        Turn { spin: ((self.spin / q).round() - quarters as f32) * q, ..self }
    }

    /// The nearest upright, front-facing turn: whole turns of each.
    pub fn home(self) -> Turn {
        Turn { flip: (self.flip / TAU).round() * TAU, spin: (self.spin / TAU).round() * TAU }
    }

    /// The model transform about `center`: rolled, then turned over about the vertical through
    /// the center (the roll is about the view axis, so a flipped device rolls the same way).
    pub fn matrix(&self, center: [f32; 3]) -> Mat4 {
        let about = mul(&rot_z(self.spin), &rot_y(self.flip));
        mul(&mul(&translate(center), &about), &translate(center.map(|c| -c)))
    }
}

/// The box around `points` (center, half extents), or a unit box at the origin for none.
pub fn bounds(points: impl Iterator<Item = [f32; 3]>) -> ([f32; 3], [f32; 3]) {
    let (mut lo, mut hi) = ([f32::MAX; 3], [f32::MIN; 3]);
    for p in points {
        for k in 0..3 {
            lo[k] = lo[k].min(p[k]);
            hi[k] = hi[k].max(p[k]);
        }
    }
    if lo[0] > hi[0] {
        return ([0.0; 3], [1.0; 3]);
    }
    (std::array::from_fn(|k| (lo[k] + hi[k]) / 2.0), std::array::from_fn(|k| (hi[k] - lo[k]) / 2.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: [f32; 3], b: [f32; 3]) -> bool {
        a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-3)
    }

    #[test]
    fn matrices_compose_and_turn_the_right_way() {
        assert!(close(apply(&rot_z(PI / 2.0), [1.0, 0.0, 0.0]), [0.0, 1.0, 0.0]));
        assert!(close(apply(&rot_y(PI / 2.0), [0.0, 0.0, 1.0]), [1.0, 0.0, 0.0]));
        let m = mul(&translate([1.0, 2.0, 3.0]), &rot_x(PI / 2.0));
        assert!(close(apply(&m, [0.0, 1.0, 0.0]), [1.0, 2.0, 4.0]));
        assert!(close(turn(&m, [0.0, 1.0, 0.0]), [0.0, 0.0, 1.0]), "a direction doesn't move");
        assert_eq!(mul(&IDENTITY, &m), m);
    }

    #[test]
    fn bounds_frame_the_points() {
        assert_eq!(bounds([[0.0, -2.0, 1.0], [4.0, 2.0, 3.0]].into_iter()), ([2.0, 0.0, 2.0], [2.0, 2.0, 1.0]));
        assert_eq!(bounds(std::iter::empty()), ([0.0; 3], [1.0; 3]));
    }

    /// A phone-sized body at the origin with its screen on the front face, in a slot whose flat
    /// screen is `flat` (offset x, y and height, px).
    fn phone(flat: [f32; 3]) -> Framing {
        let half: [f32; 3] = [36.0, 75.0, 4.0];
        Framing { center: [0.0; 3], half, screen: [0.0, 0.0, 4.0], screen_h: 140.0, flat }
    }

    /// Every corner of a `half` box lands inside clip space, near and far included.
    fn fits(cam: Camera, half: [f32; 3], size: (u32, u32), back: bool) {
        let f = Framing { center: [0.0; 3], half, screen: [0.0, 0.0, half[2]], screen_h: half[1], flat: [0.0, 0.0, 100.0] };
        let (vp, _) = cam.solve(&f, size, back);
        for i in 0..8 {
            let c = [0, 1, 2].map(|k| if i >> k & 1 == 1 { half[k] } else { -half[k] });
            let [x, y, z] = apply(&vp, c);
            assert!(x.abs() <= 1.0 && y.abs() <= 1.0 && (0.0..=1.0).contains(&z), "{c:?} -> {:?} ({cam:?}, {size:?})", [x, y, z]);
        }
    }

    #[test]
    fn every_fitted_view_fits_the_body_in_any_slot_and_any_orbit() {
        let phone = [36.0, 75.0, 4.0];
        let tablet = [125.0, 90.0, 3.0];
        for size in [(500, 1000), (1000, 1000), (1600, 1000)] {
            for back in [false, true] {
                for preset in [View::ThreeQuarter, View::Front, View::Side, View::Back] {
                    fits(Camera::preset(preset), phone, size, back);
                    fits(Camera::preset(preset), tablet, size, back);
                }
                // Anywhere an orbit can go, and zoomed all the way out.
                for (yaw, pitch) in [(0.7, 1.3), (-2.0, -1.39), (3.0, 0.0)] {
                    let cam = Camera { yaw, pitch, ..Camera::default() };
                    fits(cam, phone, size, back);
                    fits(cam.zoom_by(-10.0), tablet, size, back);
                }
            }
        }
    }

    #[test]
    fn the_front_view_looks_straight_at_the_screen_and_fills_the_slot() {
        let f = phone([0.0, 0.0, 100.0]);
        let (vp, eye) = Camera::preset(View::Front).solve(&f, (600, 1000), false);
        assert!(eye[0].abs() < 1e-3 && eye[1].abs() < 1e-3 && eye[2] > 0.0);
        // The body's top edge sits near (not past) the top of the slot.
        let top = apply(&vp, [0.0, 75.0, 4.0]);
        assert!(top[1] > 0.75 && top[1] <= 0.95, "{top:?}");
        // The 3/4 view stands to the right and above; looking at the back, behind.
        let (_, eye) = Camera::preset(View::ThreeQuarter).solve(&f, (600, 1000), false);
        assert!(eye[0] > 0.0 && eye[1] > 0.0 && eye[2] > 0.0);
        let (_, eye) = Camera::preset(View::ThreeQuarter).solve(&f, (600, 1000), true);
        assert!(eye[2] < 0.0);
        let (_, eye) = Camera::preset(View::Back).solve(&f, (600, 1000), false);
        assert!(eye[2] < 0.0 && eye[0].abs() < 1e-2);
    }

    #[test]
    fn an_off_center_body_is_looked_at_and_orbited_about_its_center() {
        let f = Framing {
            center: [50.0, 0.0, 0.0],
            half: [10.0, 10.0, 1.0],
            screen: [50.0, 0.0, 1.0],
            screen_h: 20.0,
            flat: [0.0, 0.0, 100.0],
        };
        for cam in [Camera::preset(View::Front), Camera::preset(View::Front).orbit(80.0, -30.0)] {
            let (vp, _) = cam.solve(&f, (1000, 1000), false);
            let c = apply(&vp, [50.0, 0.0, 0.0]);
            assert!(c[0].abs() < 1e-4 && c[1].abs() < 1e-4, "{cam:?}: {c:?}");
        }
    }

    /// Where the flat view draws a 1000-px screen, centered 30 px right of and 20 px below the
    /// center of a 1600x1200 slot.
    const FLAT: [f32; 3] = [30.0, 20.0, 1000.0];

    /// Window pixels of a world point, in a `size` slot.
    fn pixel(vp: &Mat4, p: [f32; 3], (w, h): (u32, u32)) -> [f32; 2] {
        let [x, y, _] = apply(vp, p);
        [(x + 1.0) / 2.0 * w as f32, (1.0 - y) / 2.0 * h as f32]
    }

    #[test]
    fn face_on_puts_the_screen_where_the_flat_view_does_one_pixel_per_pixel() {
        let size = (1600, 1200);
        let f = phone(FLAT);
        let (vp, _) = Camera::preset(View::Face).solve(&f, size, false);
        // The screen's top and bottom edges, 140 mm apart, are the flat screen's 1000 px apart,
        // centered where it is: 800 + 30 across, 600 + 20 down.
        let top = pixel(&vp, [0.0, 70.0, 4.0], size);
        let bottom = pixel(&vp, [0.0, -70.0, 4.0], size);
        assert!((bottom[1] - top[1] - 1000.0).abs() < 0.05, "{top:?} {bottom:?}");
        assert!((top[0] - 830.0).abs() < 0.05 && ((top[1] + bottom[1]) / 2.0 - 620.0).abs() < 0.05, "{top:?} {bottom:?}");
        // Uniform across the face: equal mm are equal pixels in x as in y, anywhere on it.
        let a = pixel(&vp, [-30.0, 50.0, 4.0], size);
        let b = pixel(&vp, [30.0, -50.0, 4.0], size);
        assert!(((b[0] - a[0]) - 60.0 / 140.0 * 1000.0).abs() < 0.05, "{a:?} {b:?}");
        assert!(((b[1] - a[1]) - 100.0 / 140.0 * 1000.0).abs() < 0.05, "{a:?} {b:?}");
        // Looking at a back-face screen, it's the same from behind.
        let back = Framing { screen: [0.0, 0.0, -4.0], ..f };
        let (vp, _) = Camera::preset(View::Face).solve(&back, size, true);
        let top = pixel(&vp, [0.0, 70.0, -4.0], size);
        let bottom = pixel(&vp, [0.0, -70.0, -4.0], size);
        assert!((bottom[1] - top[1] - 1000.0).abs() < 0.05 && (top[0] - 830.0).abs() < 0.05, "{top:?} {bottom:?}");
    }

    #[test]
    fn face_on_stays_one_to_one_at_any_window_size_and_blends_into_the_fit() {
        // The body (150 mm) bleeds 5 mm past its 140 mm screen top and bottom: at 1:1 it fits an
        // 1800 px slot while the screen is at most 1680 px (140/150 of it) high.
        for (size, flat) in [((800, 600), [0.0, 0.0, 500.0]), ((2400, 1800), [-12.0, 0.0, 1500.0]), ((2400, 1800), [0.0, 0.0, 1679.0])] {
            let (vp, _) = Camera::preset(View::Face).solve(&phone(flat), size, false);
            let h = pixel(&vp, [0.0, -70.0, 4.0], size)[1] - pixel(&vp, [0.0, 70.0, 4.0], size)[1];
            assert!((h - flat[2]).abs() < 0.05, "{size:?}: {h}");
        }
        // Past that it backs off exactly to the edge: the body's top and bottom on the slot's.
        let size = (2400, 1800);
        let (vp, _) = Camera::preset(View::Face).solve(&phone([0.0, 0.0, 1700.0]), size, false);
        let (top, bottom) = (pixel(&vp, [0.0, 75.0, 4.0], size)[1], pixel(&vp, [0.0, -75.0, 4.0], size)[1]);
        assert!(top.abs() < 0.05 && (bottom - 1800.0).abs() < 0.05, "{top} {bottom}");
        // Off center the aim point counts: a flat screen 40 px below the center backs off as soon
        // as the body's bottom reaches the slot's, 40 px sooner than a centered one.
        let (vp, _) = Camera::preset(View::Face).solve(&phone([0.0, 40.0, 1650.0]), size, false);
        let bottom = pixel(&vp, [0.0, -75.0, 4.0], size)[1];
        assert!((bottom - 1800.0).abs() < 0.05, "{bottom}");
        // Halfway from the fitted front view to face-on, the screen's height is between the two.
        let size = (1600, 1200);
        let f = phone(FLAT);
        let height = |cam: Camera| {
            let (vp, _) = cam.solve(&f, size, false);
            pixel(&vp, [0.0, -70.0, 4.0], size)[1] - pixel(&vp, [0.0, 70.0, 4.0], size)[1]
        };
        let (fit, face) = (height(Camera::preset(View::Front)), height(Camera::preset(View::Face)));
        let mid = height(Camera { one_to_one: 0.5, ..Camera::preset(View::Front) });
        assert!(fit.min(face) < mid && mid < fit.max(face), "{fit} {mid} {face}");
    }

    #[test]
    fn orbit_turns_with_the_pointer_and_stops_short_of_the_poles() {
        let c = Camera::default().orbit(100.0, 50.0);
        assert!((c.yaw + 1.0).abs() < 1e-6, "a drag right swings the camera left");
        assert!((c.pitch - 0.5).abs() < 1e-6, "a drag down raises it");
        assert_eq!(Camera::default().orbit(0.0, 1e6).pitch, PITCH_LIMIT);
        assert_eq!(Camera::default().orbit(0.0, -1e6).pitch, -PITCH_LIMIT);
        // Yaw has no limit: round and round.
        assert!((Camera::default().orbit(-1000.0, 0.0).yaw - 10.0).abs() < 1e-4);
    }

    #[test]
    fn zoom_and_pan_stay_inside_their_limits() {
        assert_eq!(Camera::default().zoom_by(0.5).zoom, 0.5);
        assert_eq!(Camera::default().zoom_by(9.0).zoom, ZOOM_LIMIT);
        assert_eq!(Camera::default().zoom_by(-9.0).zoom, -ZOOM_LIMIT);
        assert_eq!(Camera::default().zoom_by(f32::NAN).zoom, 0.0);
        // 100 points in a 1000-point-high slot is a tenth of its height; zoomed in a stop, half that.
        let slot = [800.0, 1000.0];
        assert_eq!(Camera::default().pan_by(100.0, -100.0, slot).pan, [0.1, -0.1]);
        assert_eq!(Camera::default().zoom_by(1.0).pan_by(100.0, 0.0, slot).pan, [0.05, 0.0]);
        assert_eq!(Camera::default().pan_by(1e6, 1e6, slot).pan, [PAN_LIMIT, PAN_LIMIT]);
        // A wide slot lets it go further across.
        assert_eq!(Camera::default().pan_by(-1e6, 0.0, [2000.0, 1000.0]).pan, [-1.0, 0.0]);
    }

    #[test]
    fn a_pan_moves_the_body_with_the_pointer_at_any_zoom() {
        let size = (1000, 1000);
        let f = phone([0.0, 0.0, 500.0]);
        for zoom in [0.0, 1.0] {
            let cam = Camera { zoom, ..Camera::default() };
            let (vp, _) = cam.solve(&f, size, false);
            let before = pixel(&vp, [0.0, 0.0, 0.0], size);
            // 50 points in a 500-point slot drawn at 2 px a point: 100 px.
            let (vp, _) = cam.pan_by(50.0, 25.0, [500.0, 500.0]).solve(&f, size, false);
            let after = pixel(&vp, [0.0, 0.0, 0.0], size);
            assert!(
                (after[0] - before[0] - 100.0).abs() < 0.1 && (after[1] - before[1] - 50.0).abs() < 0.1,
                "{zoom}: {before:?} {after:?}"
            );
        }
    }

    #[test]
    fn a_turn_flips_over_and_back_and_spins_by_quarters() {
        let t = Turn::default();
        assert!(!t.flipped());
        let over = t.flip();
        assert!(over.flipped() && (over.flip - PI).abs() < 1e-6);
        let back = over.flip();
        assert!(!back.flipped() && (back.flip - TAU).abs() < 1e-6, "it keeps turning the same way");
        assert_eq!(back.home(), back, "a whole turn over is home already: no turn back");
        assert_eq!(Turn { flip: 0.4, spin: -0.5 }.home(), Turn::default());
        assert!(!over.home().flipped(), "home from the back turns on round to the front");
        // A flip halfway through a flip lands on the next half turn.
        let mid = Turn { flip: 0.4 * PI, ..t };
        assert!((mid.flip().flip - TAU).abs() < 1e-5 || (mid.flip().flip - PI).abs() < 1e-5);
        let cw = t.spin_by(1);
        assert!((cw.spin + PI / 2.0).abs() < 1e-6, "clockwise is negative");
        assert!((cw.spin_by(-1).spin).abs() < 1e-6);
        assert_eq!(Turn { spin: 0.3, flip: 0.0 }.spin_by(0).spin, 0.0, "snaps to the nearest quarter");
        // Flipped about the vertical through the center: the front face's normal points back.
        let m = Turn { flip: PI, spin: 0.0 }.matrix([10.0, 0.0, 0.0]);
        assert!(close(apply(&m, [10.0, 0.0, 4.0]), [10.0, 0.0, -4.0]));
        assert!(close(apply(&m, [12.0, 0.0, 0.0]), [8.0, 0.0, 0.0]));
        // Spun clockwise a quarter, the top edge points right.
        let m = cw.matrix([0.0; 3]);
        assert!(close(apply(&m, [0.0, 1.0, 0.0]), [1.0, 0.0, 0.0]));
    }

    #[test]
    fn the_default_lens_is_the_old_field_of_view_and_a_lens_sets_its_own() {
        assert_eq!(Camera::default().fovy(), FOVY);
        assert!((fovy_of(DEFAULT_LENS_MM + 1e-3) - FOVY).abs() < 1e-4, "the default is 12 / tan 12° to the hundredth of a mm");
        // A 24 mm-high sensor behind a 24 mm lens sees 2 atan(1/2), a wider view than a 100 mm one.
        assert!((fovy_of(24.0) - 2.0 * 0.5f32.atan()).abs() < 1e-6);
        assert!(fovy_of(100.0) < FOVY && FOVY < fovy_of(24.0));
    }

    #[test]
    fn a_lens_change_face_on_is_a_dolly_zoom_and_every_lens_fits_the_body() {
        let size = (1600, 1200);
        let f = phone(FLAT);
        let mut eyes = Vec::new();
        for lens_mm in [24.0, DEFAULT_LENS_MM, 135.0] {
            let cam = Camera { lens_mm, ..Camera::preset(View::Face) };
            let (vp, eye) = cam.solve(&f, size, false);
            // The screen keeps its flat pixels whatever the lens: the eye moves instead.
            let top = pixel(&vp, [0.0, 70.0, 4.0], size);
            let bottom = pixel(&vp, [0.0, -70.0, 4.0], size);
            assert!((bottom[1] - top[1] - 1000.0).abs() < 0.05, "{lens_mm}: {top:?} {bottom:?}");
            eyes.push(eye[2]);
            for preset in [View::ThreeQuarter, View::Side] {
                fits(Camera { lens_mm, ..Camera::preset(preset) }, [36.0, 75.0, 4.0], size, false);
            }
        }
        assert!(eyes[0] < eyes[1] && eyes[1] < eyes[2], "a longer lens stands farther back: {eyes:?}");
    }

    #[test]
    fn the_focus_follows_its_target_and_a_pull_moves_the_distance_straight() {
        let f = Framing { center: [0.0, 0.0, -20.0], ..phone(FLAT) };
        let at = |focus: Focus| Camera { focus, ..Camera::preset(View::Front) }.solve_lens(&f, (1600.0, 1200.0), false, [0.0; 2]);
        let screen = at(Focus::SCREEN);
        let eye = screen.eye[2];
        assert!((screen.focus_mm - (eye - 4.0)).abs() < 1e-2, "the screen's plane: {screen:?}");
        assert!((at(Focus::DEVICE).focus_mm - (eye + 20.0)).abs() < 1e-2, "the body's center, behind it");
        assert_eq!(at(Focus::at_mm(300.0)).focus_mm, 300.0);
        let mid = at(Focus::lerp(Focus::SCREEN, Focus::at_mm(300.0), 0.25)).focus_mm;
        assert!((mid - (0.75 * (eye - 4.0) + 0.25 * 300.0)).abs() < 1e-2, "{mid}");
        assert_eq!(Focus::at_mm(-5.0).mm, FOCUS_MIN_MM);
        assert_eq!((screen.pupil_mm, at(Focus::SCREEN).view_proj), (0.0, Camera::preset(View::Front).solve(&f, (1600, 1200), false).0));
    }

    #[test]
    fn across_the_pupil_the_focus_plane_holds_still_and_the_rest_spreads_with_its_distance_from_it() {
        let size = (1000, 1000);
        let slot = (1000.0, 1000.0);
        let f = phone([0.0, 0.0, 500.0]);
        let cam = Camera { aperture: 0.5, ..Camera::preset(View::Front) };
        let center = cam.solve_lens(&f, slot, false, [0.0; 2]);
        assert_eq!((center.view_proj, center.eye), cam.solve(&f, size, false), "the pupil's center is the pinhole's view");
        assert!((center.pupil_mm - DEFAULT_LENS_MM / 2.0).abs() < 1e-3, "f/2: the pupil is half the focal length");
        let depth = center.eye[2];
        // A point on the focus plane (the screen, 4 mm in front of the center), one 40 mm behind it
        // and one 80 mm behind.
        let on = [10.0, 20.0, 4.0];
        let behind = |mm: f32| [10.0, 20.0, 4.0 - mm];
        let mut spreads = [0.0f32; 2];
        for sample in lens_samples(LENS_SAMPLES) {
            let s = cam.solve_lens(&f, slot, false, sample);
            assert!((s.eye[2] - depth).abs() < 1e-3 && (s.eye[0] - sample[0] * s.pupil_mm / 2.0).abs() < 1e-3, "{sample:?}: {s:?}");
            let a = pixel(&s.view_proj, on, size);
            let b = pixel(&center.view_proj, on, size);
            assert!((a[0] - b[0]).abs() < 0.01 && (a[1] - b[1]).abs() < 0.01, "in focus at {sample:?}: {a:?} vs {b:?}");
            for (k, mm) in [40.0, 80.0].into_iter().enumerate() {
                let (a, b) = (pixel(&s.view_proj, behind(mm), size), pixel(&center.view_proj, behind(mm), size));
                spreads[k] = spreads[k].max((a[0] - b[0]).hypot(a[1] - b[1]));
            }
        }
        assert!(spreads[0] > 2.0 && spreads[1] > 1.5 * spreads[0], "out of focus spreads, more the farther: {spreads:?}");
        // A pinhole has no pupil: every sample is its one view.
        let pinhole = Camera::preset(View::Front);
        assert_eq!(pinhole.solve_lens(&f, slot, false, [0.7, -0.3]).view_proj, pinhole.solve(&f, size, false).0);
    }

    #[test]
    fn lens_samples_cover_the_pupil_evenly() {
        let s = lens_samples(LENS_SAMPLES);
        assert_eq!(s.len(), LENS_SAMPLES);
        assert!(s.iter().all(|p| p[0].hypot(p[1]) <= 1.0));
        let mean = s.iter().fold([0.0f32; 2], |m, p| [m[0] + p[0] / s.len() as f32, m[1] + p[1] / s.len() as f32]);
        assert!(mean[0].hypot(mean[1]) < 0.1, "centered: {mean:?}");
        assert!(s.iter().any(|p| p[0].hypot(p[1]) > 0.9), "out to the rim");
    }

    #[test]
    fn a_matrix_times_its_inverse_is_the_identity() {
        let (vp, _) = Camera { yaw: 0.6, pitch: -0.3, ..Camera::default() }.solve(
            &Framing { center: [0.0; 3], half: [40.0, 80.0, 4.0], screen: [0.0; 3], screen_h: 160.0, flat: [0.0, 0.0, 400.0] },
            (600, 800),
            false,
        );
        let inv = invert(&vp).expect("a camera is invertible");
        let id = mul(&vp, &inv);
        for (c, col) in id.iter().enumerate() {
            for (r, v) in col.iter().enumerate() {
                let want = if c == r { 1.0 } else { 0.0 };
                assert!((v - want).abs() < 1e-3, "{c},{r}: {v}");
            }
        }
        assert_eq!(invert(&[[0.0; 4]; 4]), None, "a zero matrix has none");
    }
}
