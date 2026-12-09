//! Jogging on a trail while glancing at a phone or a watch (#1383): the device's motion relative to
//! the runner's eye at a running cadence, and the trail's sun and shade. Deterministic in time, so
//! a snapshot at a moment is reproducible.
//!
//! The model, from published practice (docs/desktop.md "Jogging"):
//! - Cadence is steps a minute: recreational runners land near 160-170, trained ones near 180
//!   (Heiderscheit et al. 2011; Daniels' 180 rule), so the default is 170 and 120-220 is accepted.
//!   The body rises and falls once a step (the step frequency, cadence / 60 Hz) and rocks side to
//!   side and swings its arms once a stride (two steps: half that).
//! - The trunk's vertical oscillation is 6-10 cm a step; a hand held in front to read a phone
//!   follows the trunk and the eyes stabilize on what they look at (the vestibulo-ocular reflex),
//!   so what is left between the eye and the phone is about a centimeter of bob a step, a little
//!   less of sway a stride, and a few degrees of pitch and roll.
//! - A watch is read by raising the forearm and turning the wrist so the face points at the eye;
//!   between glances the arm swings at the stride frequency with the face turned to the body.
//!   [`Gait::glance`] is that cycle: a raise, a hold and a lowering every [`GLANCE_PERIOD`].
//! - Speed is cadence times step length (about a meter at an easy pace), and trees along the
//!   trail throw shade every few meters: [`Gait::sun`] is the share of the sun that reaches the
//!   device at the distance run.
//!
//! The view rides with the eye fixed on the screen (as a reader's does), so the drawn device stays
//! put and the world behind it moves by the opposite of [`Gait::offset`], blurred by its speed
//! ([`Gait::world_shift`], [`Gait::world_velocity`]); the screen itself is never blurred.

use serde::{Deserialize, Serialize};

use super::{Coating, MotionKind, Pose, Preset, Weather};
use sim_core::form_factor::FormFactor;

pub const PRESET: Preset = Preset {
    name: "jogging",
    label: "Jogging",
    summary: "Running on a wooded trail while glancing at a phone in the hand or a watch on the wrist: a bob and sway at the running cadence, the wrist's turn for a glance, sun and shade from the trees, and the trail blurred by the motion behind a sharp screen.",
    time_of_day: 9.5,
    weather: Weather::Clear,
    coating: Coating::Glossy,
    lamps: &[],
    motion: MotionKind::Jog,
};

/// Steps a minute when the settings don't say.
pub const DEFAULT_CADENCE: f32 = 170.0;
/// The cadences accepted, steps a minute.
pub const CADENCE_RANGE: (f32, f32) = (120.0, 220.0);
/// Meters a step covers at an easy running pace.
pub const STEP_LENGTH: f32 = 1.0;
/// Seconds from one watch glance to the next.
pub const GLANCE_PERIOD: f32 = 8.0;
/// Seconds the arm takes to raise the watch (and to lower it).
pub const GLANCE_RAISE: f32 = 0.5;
/// Seconds a glance holds the face toward the eye.
pub const GLANCE_HOLD: f32 = 3.0;
/// The eye's distance to a held phone or a raised watch, mm: turns a millimeter of movement into
/// an angle the world appears to move by.
pub const VIEW_DISTANCE: f32 = 300.0;
/// The vertical field of view the backdrop spans, radians (a window seen at arm's length).
pub const BACKDROP_FOV: f32 = 0.7;
/// A frame's exposure for the surroundings' motion blur, seconds (the eye integrates about this
/// long; a 60 fps frame is 1/60 s).
pub const EXPOSURE: f32 = 1.0 / 60.0;

/// How the device is carried.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Hold {
    /// A phone held in front of the chest and read while running.
    #[default]
    Hand,
    /// A watch on the wrist, raised for a glance.
    Wrist,
}

impl Hold {
    pub const ALL: [Hold; 2] = [Hold::Hand, Hold::Wrist];

    pub fn as_str(self) -> &'static str {
        match self {
            Hold::Hand => "hand",
            Hold::Wrist => "wrist",
        }
    }

    pub fn parse(s: &str) -> Result<Hold, String> {
        Hold::ALL
            .into_iter()
            .find(|h| h.as_str() == s.trim().to_ascii_lowercase())
            .ok_or_else(|| format!("unknown hold `{s}`: one of hand, wrist"))
    }

    /// How a device of this form factor is carried when the settings don't say: a watch on the
    /// wrist, anything else in the hand.
    pub fn for_form(form: FormFactor) -> Hold {
        if form == FormFactor::Watch { Hold::Wrist } else { Hold::Hand }
    }
}

/// A runner's gait as it moves the device.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Gait {
    /// Steps a minute.
    pub cadence: f32,
    pub hold: Hold,
}

/// One part of the motion at the step or the stride frequency: how far, and where in the cycle.
#[derive(Clone, Copy, Debug)]
struct Wave {
    amp: f32,
    phase: f32,
}

/// The motion of one way of carrying the device: (pitch, yaw, roll) in degrees, then the bob (up)
/// and the sway (right), mm; the bob and pitch run at the step frequency, the rest at the stride's.
#[derive(Clone, Copy, Debug)]
struct Motion {
    pitch: Wave,
    yaw: Wave,
    roll: Wave,
    bob: Wave,
    sway: Wave,
}

/// A phone read while running, held in front of the chest.
const HAND: Motion = Motion {
    pitch: Wave { amp: 3.0, phase: 0.6 },
    yaw: Wave { amp: 2.0, phase: 1.1 },
    roll: Wave { amp: 4.0, phase: 0.0 },
    bob: Wave { amp: 12.0, phase: 0.0 },
    sway: Wave { amp: 8.0, phase: 0.4 },
};

/// A watch held up for a glance: the forearm across the chest still bobs with each step.
const GLANCING: Motion = Motion {
    pitch: Wave { amp: 4.0, phase: 0.5 },
    yaw: Wave { amp: 3.0, phase: 1.2 },
    roll: Wave { amp: 6.0, phase: 0.0 },
    bob: Wave { amp: 16.0, phase: 0.0 },
    sway: Wave { amp: 10.0, phase: 0.3 },
};

/// A watch on a swinging arm: the arm's swing, a stride at a time.
const SWINGING: Motion = Motion {
    pitch: Wave { amp: 28.0, phase: 0.0 },
    yaw: Wave { amp: 8.0, phase: 0.9 },
    roll: Wave { amp: 10.0, phase: 0.2 },
    bob: Wave { amp: 45.0, phase: 0.0 },
    sway: Wave { amp: 60.0, phase: 0.0 },
};

/// The rest pose of a raised watch: the forearm across the body, the face toward the eye.
const GLANCE_REST: Pose = Pose { pitch: 20.0, yaw: 0.0, roll: 0.0 };
/// The rest pose of a lowered watch: the wrist turned so the face looks at the body (the wrist
/// rotation a glance undoes), the forearm hanging forward.
const SWING_REST: Pose = Pose { pitch: 55.0, yaw: 0.0, roll: -75.0 };

impl Default for Gait {
    fn default() -> Gait {
        Gait { cadence: DEFAULT_CADENCE, hold: Hold::Hand }
    }
}

fn smoothstep(a: f32, b: f32, x: f32) -> f32 {
    let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// A value noise in one dimension, 0..1, smooth between integer lattice points.
fn noise(x: f32) -> f32 {
    let hash = |i: f32| {
        let v = (i * 127.1).sin() * 43_758.547;
        v - v.floor()
    };
    let i = x.floor();
    let f = x - i;
    let u = f * f * (3.0 - 2.0 * f);
    hash(i) + u * (hash(i + 1.0) - hash(i))
}

impl Gait {
    /// Rises and falls a second: one a step.
    pub fn step_hz(&self) -> f32 {
        self.cadence / 60.0
    }

    /// Strides a second: a stride is two steps, one with each foot.
    pub fn stride_hz(&self) -> f32 {
        self.step_hz() / 2.0
    }

    /// Meters a second.
    pub fn speed(&self) -> f32 {
        self.step_hz() * STEP_LENGTH
    }

    /// Meters run in `seconds`.
    pub fn distance(&self, seconds: f32) -> f32 {
        self.speed() * seconds
    }

    /// How far into a glance the watch is at `seconds`: 0 lowered on a swinging arm, 1 raised with
    /// the face toward the eye. A phone is always read: 1.
    pub fn glance(&self, seconds: f32) -> f32 {
        if self.hold == Hold::Hand {
            return 1.0;
        }
        let t = seconds.rem_euclid(GLANCE_PERIOD);
        let up = smoothstep(0.0, GLANCE_RAISE, t);
        let down = smoothstep(GLANCE_RAISE + GLANCE_HOLD, 2.0 * GLANCE_RAISE + GLANCE_HOLD, t);
        up * (1.0 - down)
    }

    /// The step's and the stride's phase, radians, at `seconds`.
    fn phases(&self, seconds: f32) -> (f32, f32) {
        let tau = std::f32::consts::TAU;
        (tau * self.step_hz() * seconds, tau * self.stride_hz() * seconds)
    }

    /// The pose and the offset (right, up, mm) of one way of carrying, and their rates of change
    /// (per second) at `seconds`.
    fn of(&self, m: &Motion, seconds: f32) -> ([f32; 5], [f32; 5]) {
        let (step, stride) = self.phases(seconds);
        let tau = std::f32::consts::TAU;
        let (ws, wr) = (tau * self.step_hz(), tau * self.stride_hz());
        let wave = |w: Wave, at: f32, rate: f32| (w.amp * (at + w.phase).sin(), w.amp * rate * (at + w.phase).cos());
        let parts = [
            wave(m.pitch, step, ws),
            wave(m.yaw, stride, wr),
            wave(m.roll, stride, wr),
            wave(m.sway, stride, wr),
            // The bob: lowest as the foot lands, highest in flight.
            wave(m.bob, step, ws),
        ];
        (parts.map(|p| p.0), parts.map(|p| p.1))
    }

    /// The motion's pose and offset at `seconds`, and their rates: a phone's, or a watch's between
    /// its swinging arm and its glance.
    fn sample(&self, seconds: f32) -> (Pose, [f32; 2], [f32; 2], f32) {
        let mix = |a: f32, b: f32, k: f32| a + k * (b - a);
        let (rest, (v, dv)) = match self.hold {
            Hold::Hand => (Pose::default(), self.of(&HAND, seconds)),
            Hold::Wrist => {
                let k = self.glance(seconds);
                let (sv, sd) = self.of(&SWINGING, seconds);
                let (gv, gd) = self.of(&GLANCING, seconds);
                let rest = Pose {
                    pitch: mix(SWING_REST.pitch, GLANCE_REST.pitch, k),
                    yaw: mix(SWING_REST.yaw, GLANCE_REST.yaw, k),
                    roll: mix(SWING_REST.roll, GLANCE_REST.roll, k),
                };
                (rest, ([0, 1, 2, 3, 4].map(|i| mix(sv[i], gv[i], k)), [0, 1, 2, 3, 4].map(|i| mix(sd[i], gd[i], k))))
            }
        };
        let pose = Pose { pitch: rest.pitch + v[0], yaw: rest.yaw + v[1], roll: rest.roll + v[2] };
        (pose, [v[3], v[4]], [dv[3], dv[4]], v[2])
    }

    /// The pose the gait adds at `seconds` (to the hold's own rest: a watch's raise and wrist turn
    /// are in it).
    pub fn pose(&self, seconds: f32) -> Pose {
        self.sample(seconds).0
    }

    /// Where the device is relative to the eye's line to it at `seconds`: right and up, mm.
    pub fn offset(&self, seconds: f32) -> [f32; 2] {
        self.sample(seconds).1
    }

    /// How fast [`Gait::offset`] moves at `seconds`, mm/s.
    pub fn velocity(&self, seconds: f32) -> [f32; 2] {
        self.sample(seconds).2
    }

    /// The roll the gait rocks the device by about its hold's rest at `seconds`, degrees: what the
    /// world behind the screen the eye holds still turns by (the other way). A watch's wrist turn
    /// for a glance is not in it: the eye follows the raised face, not the arm.
    pub fn wobble(&self, seconds: f32) -> f32 {
        self.sample(seconds).3
    }

    /// How far the world appears to move behind the screen the eye holds still, in heights of the
    /// backdrop: the opposite of the device's offset, as an angle over the field of view.
    pub fn world_shift(&self, seconds: f32) -> [f32; 2] {
        self.offset(seconds).map(|mm| -mm / VIEW_DISTANCE / BACKDROP_FOV)
    }

    /// How fast [`Gait::world_shift`] moves, in heights a second.
    pub fn world_velocity(&self, seconds: f32) -> [f32; 2] {
        self.velocity(seconds).map(|mm| -mm / VIEW_DISTANCE / BACKDROP_FOV)
    }

    /// The streak a frame's exposure leaves of the surroundings, in heights of the backdrop.
    pub fn blur(&self, seconds: f32) -> [f32; 2] {
        self.world_velocity(seconds).map(|v| v * EXPOSURE)
    }

    /// The share of the sun's disk that reaches the device at `seconds`: 1 in a clearing, 0 under
    /// the trees (which come every few meters along the trail), where only the sky lights it.
    pub fn sun(&self, seconds: f32) -> f32 {
        sun_at(self.distance(seconds))
    }
}

/// The trail's sun and shade at `meters` along it (the desktop packs it into the shader's uniform each frame).
pub fn sun_at(meters: f32) -> f32 {
    // Crowns about 7 m apart, some gaps wider than others.
    let canopy = noise(meters / 7.0);
    smoothstep(0.42, 0.62, canopy)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn near(a: f32, b: f32, tol: f32) {
        assert!((a - b).abs() <= tol, "{a} vs {b}");
    }

    #[test]
    fn a_cadence_is_steps_a_minute_and_a_stride_is_two_of_them() {
        let g = Gait::default();
        near(g.step_hz(), 170.0 / 60.0, 1e-5);
        near(g.stride_hz(), g.step_hz() / 2.0, 1e-6);
        near(g.speed(), 2.833, 1e-3);
        near(g.distance(60.0), 170.0, 1e-2);
    }

    #[test]
    fn the_bob_repeats_every_step_and_the_sway_every_stride() {
        let g = Gait::default();
        let (step, stride) = (1.0 / g.step_hz(), 1.0 / g.stride_hz());
        for t in [0.0, 0.13, 0.77, 3.1] {
            near(g.offset(t)[1], g.offset(t + step)[1], 1e-2);
            near(g.offset(t)[0], g.offset(t + stride)[0], 1e-2);
            // Half a stride later the sway is on the other side.
            near(g.offset(t)[0], -g.offset(t + stride / 2.0)[0], 1e-2);
        }
        // A phone is held within about a centimeter and a few degrees.
        for i in 0..400 {
            let t = i as f32 * 0.01;
            let (p, o) = (g.pose(t), g.offset(t));
            assert!(o[1].abs() <= 12.0 + 1e-3 && o[0].abs() <= 8.0 + 1e-3, "{o:?}");
            assert!(p.pitch.abs() <= 3.0 + 1e-3 && p.roll.abs() <= 4.0 + 1e-3, "{p:?}");
        }
    }

    #[test]
    fn a_faster_cadence_bobs_faster_with_the_same_reach() {
        let slow = Gait { cadence: 160.0, ..Gait::default() };
        let fast = Gait { cadence: 180.0, ..Gait::default() };
        let peak = |g: &Gait| (0..2000).map(|i| g.velocity(i as f32 * 0.001)[1].abs()).fold(0.0, f32::max);
        assert!(peak(&fast) > peak(&slow) * 1.1, "{} vs {}", peak(&fast), peak(&slow));
        let reach = |g: &Gait| (0..2000).map(|i| g.offset(i as f32 * 0.001)[1].abs()).fold(0.0, f32::max);
        near(reach(&fast), reach(&slow), 0.1);
    }

    #[test]
    fn the_velocity_is_the_offsets_rate_of_change() {
        for hold in Hold::ALL {
            let g = Gait { hold, ..Gait::default() };
            // Away from the glance's raise and lowering, where the blend between motions moves too.
            for t in [1.0, 1.37, 2.9, 5.0] {
                let h = 1e-3;
                let (a, b) = (g.offset(t - h), g.offset(t + h));
                let v = g.velocity(t);
                for i in 0..2 {
                    near(v[i], (b[i] - a[i]) / (2.0 * h), 0.02 * v[i].abs().max(10.0));
                }
            }
        }
    }

    #[test]
    fn the_world_moves_against_the_device_and_blurs_by_its_speed() {
        let g = Gait::default();
        for t in [0.05, 0.4, 1.1] {
            let (o, w) = (g.offset(t), g.world_shift(t));
            assert!(o[0] * w[0] <= 0.0 && o[1] * w[1] <= 0.0, "{o:?} {w:?}");
            let (v, b) = (g.world_velocity(t), g.blur(t));
            near(b[1], v[1] * EXPOSURE, 1e-6);
        }
        // A centimeter at 30 cm is about 2° of a 40° view: a few percent of the backdrop's height.
        let most = (0..1000).map(|i| g.world_shift(i as f32 * 0.002)[1].abs()).fold(0.0, f32::max);
        assert!(most > 0.03 && most < 0.1, "{most}");
    }

    #[test]
    fn a_watch_glance_raises_and_turns_the_wrist_toward_the_eye_then_lowers_it() {
        let w = Gait { hold: Hold::Wrist, ..Gait::default() };
        assert_eq!(w.glance(0.0), 0.0);
        near(w.glance(GLANCE_RAISE + 1.0), 1.0, 1e-6);
        assert_eq!(w.glance(GLANCE_PERIOD - 0.5), 0.0, "lowered between glances");
        near(w.glance(GLANCE_RAISE + 1.0 + GLANCE_PERIOD), 1.0, 1e-6);
        // Raised, the face points at the eye (roll near 0); lowered, the wrist is turned away.
        let up = w.pose(GLANCE_RAISE + 1.0);
        let down = w.pose(GLANCE_PERIOD - 1.0);
        assert!(up.roll.abs() < 7.0 && up.pitch < 25.0, "{up:?}");
        assert!(down.roll < -60.0, "{down:?}");
        // A swinging arm moves the watch much more than a raised one does.
        let reach = |t0: f32| (0..300).map(|i| w.offset(t0 + i as f32 * 0.003)[0].abs()).fold(0.0, f32::max);
        assert!(reach(GLANCE_PERIOD - 1.5) > 3.0 * reach(GLANCE_RAISE + 0.8));
        // A phone is always read.
        assert_eq!(Gait::default().glance(5.0), 1.0);
        // The world rocks by the gait's few degrees, never by the wrist's turn.
        assert!((0..800).all(|i| w.wobble(i as f32 * 0.01).abs() <= 10.0 + 1e-3));
        let phone = Gait::default();
        assert!((0..400).all(|i| (phone.wobble(i as f32 * 0.01) - phone.pose(i as f32 * 0.01).roll).abs() < 1e-4));
    }

    #[test]
    fn the_trail_has_sun_and_shade_and_a_time_is_one_light() {
        let g = Gait::default();
        let shares: Vec<f32> = (0..2000).map(|i| g.sun(i as f32 * 0.05)).collect();
        assert!(shares.iter().all(|s| (0.0..=1.0).contains(s)));
        assert!(shares.iter().any(|s| *s > 0.95), "clearings");
        assert!(shares.iter().any(|s| *s < 0.2), "shade");
        assert_eq!(g.sun(12.3), g.sun(12.3));
    }

    #[test]
    fn a_hold_parses_and_follows_the_form_factor() {
        assert_eq!(Hold::parse(" Wrist "), Ok(Hold::Wrist));
        assert!(Hold::parse("pocket").expect_err("bad").contains("hand, wrist"));
        assert_eq!(Hold::for_form(FormFactor::Watch), Hold::Wrist);
        assert_eq!(Hold::for_form(FormFactor::Phone), Hold::Hand);
        assert_eq!(Hold::for_form(FormFactor::Foldable), Hold::Hand);
    }
}
