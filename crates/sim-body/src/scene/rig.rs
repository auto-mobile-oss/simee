//! Camera-rig math (#3601): the pure part of a camera operator. A critically damped spring that
//! moves the same way at any frame rate, seeded handheld noise, a crane's pivot and arm, and a
//! framing solver with a dead zone. No I/O and no clock of its own: a caller steps these on the
//! virtual clock, so a take renders the same bytes twice.
//!
//! Angles are radians and lengths are scene units; the scene's API converts at its edge. Not
//! here yet: the rail constraint (it needs #3002's splines) and the timeline script steps.

use std::f64::consts::{FRAC_PI_2, TAU};

pub type Vec3 = [f64; 3];

/// A scalar critically damped spring toward a target. Stepped by its analytic solution, so one
/// step of `a + b` seconds equals a step of `a` then one of `b`: the pose at a time is the same
/// at 24, 30 or 60 fps up to rounding. From rest it never overshoots.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spring {
    pub value: f64,
    pub velocity: f64,
}

impl Spring {
    pub fn at_rest(value: f64) -> Spring {
        Spring { value, velocity: 0.0 }
    }

    /// Step `dt` seconds toward `target`. `smooth_time` is the time constant: about how long
    /// the spring takes to cover most of the distance (`omega = 2 / smooth_time`). A
    /// non-positive or non-finite `smooth_time` snaps; a non-positive or non-finite `dt`, or a
    /// non-finite `target`, holds, so the state never turns NaN.
    pub fn step(&mut self, target: f64, smooth_time: f64, dt: f64) {
        if !(dt > 0.0 && dt.is_finite()) || !target.is_finite() {
            return;
        }
        if smooth_time.is_nan() || smooth_time <= 1e-9 || smooth_time.is_infinite() {
            *self = Spring::at_rest(target);
            return;
        }
        let w = 2.0 / smooth_time;
        let c1 = self.value - target;
        let c2 = self.velocity + w * c1;
        let e = (-w * dt).exp();
        self.value = target + (c1 + c2 * dt) * e;
        self.velocity = (c2 - w * (c1 + c2 * dt)) * e;
    }
}

/// Three springs, one per axis, sharing a time constant.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spring3(pub [Spring; 3]);

impl Spring3 {
    pub fn at_rest(p: Vec3) -> Spring3 {
        Spring3([Spring::at_rest(p[0]), Spring::at_rest(p[1]), Spring::at_rest(p[2])])
    }

    pub fn step(&mut self, target: Vec3, smooth_time: f64, dt: f64) {
        for (s, t) in self.0.iter_mut().zip(target) {
            s.step(t, smooth_time, dt);
        }
    }

    pub fn value(&self) -> Vec3 {
        [self.0[0].value, self.0[1].value, self.0[2].value]
    }
}

/// Handheld shake: smooth value noise, deterministic for a seed. One independent channel per
/// axis of position and rotation; zero amplitude (the default) is a locked-off camera.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Handheld {
    pub seed: u64,
    /// Position amplitude, scene units.
    pub position: f64,
    /// Rotation amplitude, radians.
    pub rotation: f64,
    /// Noise frequency, Hz.
    pub frequency: f64,
}

impl Default for Handheld {
    fn default() -> Handheld {
        Handheld { seed: 0, position: 0.0, rotation: 0.0, frequency: 0.8 }
    }
}

/// An offset of position and rotation (pitch, yaw, roll).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Shake {
    pub position: Vec3,
    pub rotation: Vec3,
}

impl Handheld {
    /// The shake at `t` seconds. Each channel stays within its amplitude.
    pub fn at(&self, t: f64) -> Shake {
        let x = t * self.frequency;
        let ch = |c: u64, amp: f64| amp * value_noise(self.seed, c, x);
        Shake {
            position: [ch(0, self.position), ch(1, self.position), ch(2, self.position)],
            rotation: [ch(3, self.rotation), ch(4, self.rotation), ch(5, self.rotation)],
        }
    }
}

fn hash(seed: u64, channel: u64, i: i64) -> u64 {
    // splitmix64 over the three inputs.
    let mut z = seed.wrapping_add(channel.wrapping_mul(0x9E37_79B9_7F4A_7C15)).wrapping_add((i as u64).wrapping_mul(0xBF58_476D_1CE4_E5B9));
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// Lattice values in `[-1, 1]` blended with a quintic fade: continuous, in `[-1, 1]`.
fn value_noise(seed: u64, channel: u64, x: f64) -> f64 {
    let i = x.floor();
    let f = x - i;
    let lattice = |k: i64| (hash(seed, channel, k) >> 11) as f64 / (1u64 << 52) as f64 - 1.0;
    let u = f * f * f * (f * (f * 6.0 - 15.0) + 10.0);
    let a = lattice(i as i64);
    let b = lattice(i as i64 + 1);
    a + (b - a) * u
}

/// A crane or jib: an arm of `length` from a `pivot`, swung by `swing` (yaw about +Y, from +Z)
/// and lifted by `lift` (angle above the horizontal). The camera sits at the arm's tip.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Crane {
    pub pivot: Vec3,
    pub length: f64,
    pub swing: f64,
    pub lift: f64,
}

impl Crane {
    pub fn tip(&self) -> Vec3 {
        let (sl, cl) = self.lift.sin_cos();
        let (ss, cs) = self.swing.sin_cos();
        [self.pivot[0] + self.length * cl * ss, self.pivot[1] + self.length * sl, self.pivot[2] + self.length * cl * cs]
    }
}

/// The screen-space framing of a target: where it should sit and how far it may stray first.
/// Coordinates are normalized device coordinates, `[-1, 1]`, +y up.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Framing {
    pub anchor: [f64; 2],
    /// Half-size of the dead zone around the anchor, NDC. The camera ignores error inside it.
    pub dead_zone: [f64; 2],
}

impl Framing {
    /// The four rule-of-thirds points: `(±1/3, ±1/3)` of the half-extent.
    pub const THIRDS: [[f64; 2]; 4] = [[-1.0 / 3.0, 1.0 / 3.0], [1.0 / 3.0, 1.0 / 3.0], [-1.0 / 3.0, -1.0 / 3.0], [1.0 / 3.0, -1.0 / 3.0]];

    pub fn centered(dead_zone: [f64; 2]) -> Framing {
        Framing { anchor: [0.0, 0.0], dead_zone }
    }

    /// The NDC correction that brings `target` back into the dead zone: zero while it is
    /// inside, otherwise the shortest move to the zone's edge (so a jittering target near the
    /// anchor never moves the camera, and a leaving one is followed without a jump).
    pub fn correction(&self, target: [f64; 2]) -> [f64; 2] {
        let one = |t: f64, a: f64, dz: f64| {
            let dz = if dz.is_nan() { 0.0 } else { dz.max(0.0) };
            let d = t - a;
            if d > dz {
                d - dz
            } else if d < -dz {
                d + dz
            } else {
                0.0
            }
        };
        [one(target[0], self.anchor[0], self.dead_zone[0]), one(target[1], self.anchor[1], self.dead_zone[1])]
    }

    /// The `(yaw, pitch)` change, radians, that applies [`Framing::correction`] for a camera
    /// with vertical field of view `fov_y` and `aspect` (width over height): a target right of
    /// where it should be needs a positive yaw, one above needs a positive pitch.
    pub fn aim_delta(&self, target: [f64; 2], fov_y: f64, aspect: f64) -> [f64; 2] {
        let c = self.correction(target);
        let ty = (fov_y * 0.5).tan();
        let tx = ty * aspect;
        // NDC is linear in the tangent of the angle off the axis, so turn by the difference of
        // the angles to the target and to where it should land (not the angle of the offset).
        let turn = |t: f64, c: f64, k: f64| (t * k).atan() - ((t - c) * k).atan();
        [turn(target[0], c[0], tx), turn(target[1], c[1], ty)]
    }
}

/// The `(yaw, pitch)` that looks from `eye` at `target`, yaw about +Y from +Z, pitch up.
/// A degenerate pair (the same point) looks along +Z.
pub fn look_at_angles(eye: Vec3, target: Vec3) -> [f64; 2] {
    let d = [target[0] - eye[0], target[1] - eye[1], target[2] - eye[2]];
    let h = d[0].hypot(d[2]);
    if h < 1e-12 && d[1].abs() < 1e-12 {
        return [0.0, 0.0];
    }
    let pitch = d[1].atan2(h).clamp(-FRAC_PI_2, FRAC_PI_2);
    [if h < 1e-12 { 0.0 } else { d[0].atan2(d[2]) }, pitch]
}

/// The shortest signed angle from `a` to `b`, in `[-π, π]`, so a spring on an angle turns the
/// short way across the wrap.
pub fn angle_delta(a: f64, b: f64) -> f64 {
    let d = (b - a).rem_euclid(TAU);
    if d > TAU / 2.0 { d - TAU } else { d }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EPS: f64 = 1e-9;

    fn run(fps: f64, secs: f64, start: Spring, target: f64, smooth: f64) -> Spring {
        let mut s = start;
        let n = (fps * secs).round() as usize;
        for _ in 0..n {
            s.step(target, smooth, 1.0 / fps);
        }
        s
    }

    #[test]
    fn spring_is_frame_rate_independent() {
        let start = Spring { value: 1.0, velocity: 3.0 };
        let a = run(24.0, 2.0, start, -2.0, 0.6);
        let b = run(30.0, 2.0, start, -2.0, 0.6);
        let c = run(60.0, 2.0, start, -2.0, 0.6);
        for s in [b, c] {
            assert!((s.value - a.value).abs() < EPS, "{s:?} vs {a:?}");
            assert!((s.velocity - a.velocity).abs() < EPS);
        }
    }

    #[test]
    fn spring_from_rest_never_overshoots() {
        for fps in [24.0, 30.0, 60.0] {
            let mut s = Spring::at_rest(0.0);
            let mut prev = 0.0;
            for _ in 0..(fps * 5.0) as usize {
                s.step(10.0, 0.5, 1.0 / fps);
                assert!(s.value <= 10.0 + EPS && s.value >= prev - EPS);
                prev = s.value;
            }
            assert!((s.value - 10.0).abs() < 1e-3);
        }
    }

    #[test]
    fn spring_edge_cases() {
        let mut s = Spring::at_rest(1.0);
        s.step(5.0, 0.5, 0.0);
        assert_eq!(s, Spring::at_rest(1.0));
        s.step(5.0, 0.0, 0.1);
        assert_eq!(s, Spring::at_rest(5.0));
        let mut v = Spring3::at_rest([0.0; 3]);
        v.step([1.0, 2.0, 3.0], 0.2, 10.0);
        let p = v.value();
        assert!((p[2] - 3.0).abs() < 1e-6);
    }

    #[test]
    fn handheld_is_deterministic_and_bounded() {
        let h = Handheld { seed: 7, position: 0.02, rotation: 0.01, frequency: 1.5 };
        for i in 0..500 {
            let t = i as f64 / 24.0;
            let a = h.at(t);
            assert_eq!(a, h.at(t));
            assert!(a.position.iter().all(|v| v.abs() <= 0.02 + EPS));
            assert!(a.rotation.iter().all(|v| v.abs() <= 0.01 + EPS));
        }
        let other = Handheld { seed: 8, ..h };
        assert_ne!(h.at(1.3), other.at(1.3));
        // Smooth, including across a lattice point (t = k / frequency): a tiny step moves it a
        // tiny amount.
        for k in [1.0, 2.0, 5.0] {
            let t = k / h.frequency;
            for dt in [-1e-4, 1e-4] {
                let (a, b) = (h.at(t), h.at(t + dt));
                for i in 0..3 {
                    assert!((a.position[i] - b.position[i]).abs() < 1e-4);
                    assert!((a.rotation[i] - b.rotation[i]).abs() < 1e-4);
                }
            }
        }
    }

    #[test]
    fn handheld_values_are_pinned() {
        // Exact IEEE operations only, so these hold on every platform.
        let h = Handheld { seed: 7, position: 0.02, rotation: 0.01, frequency: 1.5 };
        let want = [
            (
                0.0,
                [-0.01708118405676603, -0.00440681006434914, -0.019328468218873757],
                [0.008015213612137669, 0.0016586058605615617, -0.0009511620997706327],
            ),
            (
                0.5,
                [0.015622070406583087, -0.010541471159446774, 0.0038708868819149257],
                [-0.007770131188554463, 0.007816215175509402, 0.00552480814541933],
            ),
            (
                1.3,
                [-0.01280818468332006, 0.008360915096861082, 0.007768501653664042],
                [-0.007237548129936129, 0.009495262118059076, -0.003148108535256704],
            ),
        ];
        for (t, position, rotation) in want {
            assert_eq!(h.at(t), Shake { position, rotation }, "t {t}");
        }
    }

    #[test]
    fn spring_ignores_non_finite_input() {
        let start = Spring { value: 1.0, velocity: 2.0 };
        for dt in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let mut s = start;
            s.step(5.0, 0.5, dt);
            assert_eq!(s, start, "dt {dt}");
        }
        for smooth in [f64::NAN, f64::INFINITY] {
            let mut s = start;
            s.step(5.0, smooth, 0.1);
            assert_eq!(s, Spring::at_rest(5.0), "smooth {smooth}");
        }
        for target in [f64::NAN, f64::INFINITY] {
            let mut s = start;
            s.step(target, 0.5, 0.1);
            assert_eq!(s, start, "target {target}");
        }
    }

    #[test]
    fn dead_zone_clamps_negative_and_nan() {
        let neg = Framing { anchor: [0.0, 0.0], dead_zone: [-0.5, f64::NAN] };
        assert_eq!(neg.correction([0.3, -0.2]), [0.3, -0.2]);
        assert_eq!(neg.correction([0.0, 0.0]), [0.0, 0.0]);
    }

    #[test]
    fn aim_delta_off_center_anchor_lands_on_zone_edge() {
        let f = Framing { anchor: [1.0 / 3.0, 1.0 / 3.0], dead_zone: [0.1, 0.1] };
        let (fov, aspect) = (0.9_f64, 16.0 / 9.0);
        let ty = (fov / 2.0).tan();
        let tx = ty * aspect;
        let d = f.aim_delta([0.6, 0.0], fov, aspect);
        assert!((d[0] - 0.1195).abs() < 1e-3, "{}", d[0]);
        for target in [[0.6, -0.4], [0.95, 0.9], [-0.8, 0.0], [0.0, 0.7]] {
            let d = f.aim_delta(target, fov, aspect);
            // Turn by the delta and re-project: the target's NDC is tan(angle off axis) / k.
            let after = [((target[0] * tx).atan() - d[0]).tan() / tx, ((target[1] * ty).atan() - d[1]).tan() / ty];
            let c = f.correction(target);
            for i in 0..2 {
                let want = target[i] - c[i];
                assert!((after[i] - want).abs() < 1e-9, "{target:?} axis {i}: {after:?}");
            }
            // And it sits on the zone's edge or inside it.
            let rest = f.correction(after);
            assert!(rest[0].abs() < 1e-9 && rest[1].abs() < 1e-9, "{after:?}");
        }
        // With no dead zone the target converges onto the anchor without oscillating.
        let f0 = Framing { dead_zone: [0.0, 0.0], ..f };
        let d = f0.aim_delta([0.95, 0.0], fov, aspect);
        let after = ((0.95 * tx).atan() - d[0]).tan() / tx;
        assert!((after - 1.0 / 3.0).abs() < 1e-9, "{after}");
    }

    #[test]
    fn handheld_default_is_still() {
        assert_eq!(Handheld::default().at(3.7), Shake::default());
    }

    #[test]
    fn crane_tip_keeps_arm_length() {
        let c = Crane { pivot: [1.0, 0.5, -2.0], length: 3.0, swing: 0.7, lift: 0.4 };
        let t = c.tip();
        let d = ((t[0] - 1.0).powi(2) + (t[1] - 0.5).powi(2) + (t[2] + 2.0).powi(2)).sqrt();
        assert!((d - 3.0).abs() < EPS);
        let up = Crane { lift: FRAC_PI_2, ..c };
        assert!((up.tip()[1] - 3.5).abs() < EPS);
        let flat = Crane { swing: 0.0, lift: 0.0, ..c };
        assert!((flat.tip()[2] - 1.0).abs() < EPS);
    }

    #[test]
    fn framing_ignores_jitter_inside_dead_zone() {
        let f = Framing { anchor: Framing::THIRDS[0], dead_zone: [0.1, 0.1] };
        assert_eq!(f.correction([-0.30, 0.38]), [0.0, 0.0]);
        let c = f.correction([0.2, 0.0]);
        assert!(c[0] > 0.0 && c[1] < 0.0);
        // Applying the correction lands the target on the zone's edge.
        let landed = [0.2 - c[0], 0.0 - c[1]];
        assert_eq!(f.correction(landed), [0.0, 0.0]);
        assert!((landed[0] - (f.anchor[0] + 0.1)).abs() < EPS);
    }

    #[test]
    fn framing_follow_keeps_target_in_zone() {
        // A camera pans toward a target moving right; the spring-driven yaw keeps the target
        // within the dead zone plus the lag the spring allows.
        let f = Framing::centered([0.05, 0.05]);
        let (fov, aspect) = (0.9_f64, 16.0 / 9.0);
        let mut yaw = Spring::at_rest(0.0);
        let dt = 1.0 / 30.0;
        let mut worst = 0.0_f64;
        for i in 0..300 {
            let target_yaw = 0.002 * i as f64;
            let ndc = [(target_yaw - yaw.value).tan() / ((fov / 2.0).tan() * aspect), 0.0];
            worst = worst.max(ndc[0].abs());
            let d = f.aim_delta(ndc, fov, aspect)[0];
            yaw.step(yaw.value + d, 0.15, dt);
        }
        assert!(worst < 0.1, "{worst}");
        // The camera stopped moving once the target is back inside the zone.
        assert_eq!(f.aim_delta([0.04, -0.04], fov, aspect), [0.0, 0.0]);
    }

    #[test]
    fn aim_delta_signs() {
        let f = Framing::centered([0.0, 0.0]);
        let d = f.aim_delta([0.5, 0.5], 1.0, 1.0);
        assert!(d[0] > 0.0 && d[1] > 0.0);
    }

    #[test]
    fn look_at_and_angle_delta() {
        let a = look_at_angles([0.0; 3], [1.0, 0.0, 0.0]);
        assert!((a[0] - FRAC_PI_2).abs() < EPS && a[1].abs() < EPS);
        let up = look_at_angles([0.0; 3], [0.0, 2.0, 0.0]);
        assert!((up[1] - FRAC_PI_2).abs() < EPS);
        assert_eq!(look_at_angles([1.0; 3], [1.0; 3]), [0.0, 0.0]);
        let d = angle_delta(3.0, -3.0);
        assert!((d - (TAU - 6.0)).abs() < EPS);
    }
}
