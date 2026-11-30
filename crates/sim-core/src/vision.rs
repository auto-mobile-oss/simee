//! visionOS input: the head (camera) pose, the gaze ray and the hands, as the simulator's HID
//! channel carries them. visionOS ignores digitizer touches; Simulator.app's visionOS plugin
//! (`XROS.simdeviceui`, `PalomaSimService`) instead sends "Paloma" events, built by its own
//! `IndigoHIDMessageForPalomaPose` and `IndigoHIDMessageForPalomaCollection` (Xcode 27.2; they are
//! not in SimulatorKit, so simee writes the same bytes).
//!
//! A message is the usual Indigo header and one 0xa0-byte event (0xc0 bytes in all) of type 1,
//! stamped with the host's `mach_absolute_time` (the nanosecond flag clear). The event's union,
//! from 0x30 in the message, starts with a kind: [`CAMERA`] or [`MANIPULATOR`].
//!
//! Vectors are `simd_float3` (16 bytes: x, y, z and padding), quaternions `simd_quatf` (x, y, z,
//! w); everything is in metres, in the world frame the guest renders from. The plugin's world has
//! y up and the camera looking down -z.

use crate::geometry::Point;

/// The message's size: header and one event.
pub const MESSAGE_SIZE: usize = 0xc0;
const STRIDE_OFFSET: usize = 0x18;
const COUNT_OFFSET: usize = 0x1c;
const EVENT_TYPE_OFFSET: usize = 0x20;
const TIMESTAMP_OFFSET: usize = 0x24;
const KIND_OFFSET: usize = 0x30;
/// Every Paloma event's type.
const PALOMA: u32 = 1;
/// The camera pose (`IndigoHIDMessageForPalomaPose(300, pose)`, the plugin's `.camera`).
pub const CAMERA: u32 = 300;
/// The gaze ray and both hands (`IndigoHIDMessageForPalomaCollection(302, …)`, `.manipulator`).
pub const MANIPULATOR: u32 = 302;

/// The camera pose event: translation and orientation.
const POSE_TRANSLATION: usize = 0x54;
const POSE_ORIENTATION: usize = 0x64;

/// The collection event: a count of 3 then (pinching, chirality, touching) per hand; the
/// selection flag and two shorts; then the gaze ray and both hands' poses.
const LEFT_HAND: usize = 0x34;
const RIGHT_HAND: usize = 0x3b;
const SELECTION: usize = 0x42;
const GAZE_ORIGIN: usize = 0x47;
const GAZE_DIRECTION: usize = 0x57;
const LEFT_POSE: usize = 0x67;
const RIGHT_POSE: usize = 0x87;
/// `Manipulator.Chirality` as the event carries it.
const CHIRALITY_LEFT: u8 = 2;
const CHIRALITY_RIGHT: u8 = 1;

/// The plugin's projection for a 16:9 (4K) device screen (`ProjectionMatrices.matrix4K`): a 90°
/// horizontal field of view, y scaled by 16/9.
const ASPECT_Y: f32 = 16.0 / 9.0;

/// The hands' default places relative to the head (`defaultLeftHandPosition`,
/// `defaultRightHandPosition`).
pub const LEFT_HAND_OFFSET: [f32; 3] = [-0.25, -0.2, -0.3];
pub const RIGHT_HAND_OFFSET: [f32; 3] = [0.25, -0.2, -0.3];

/// A rigid pose: translation in metres and a unit quaternion (x, y, z, w).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pose {
    pub translation: [f32; 3],
    pub orientation: [f32; 4],
}

impl Pose {
    pub const IDENTITY: Pose = Pose { translation: [0.0; 3], orientation: [0.0, 0.0, 0.0, 1.0] };

    /// A head at `translation` turned by `yaw` (radians, positive turns left, about +y) then
    /// `pitch` (positive looks up, about the turned +x).
    pub fn look(translation: [f32; 3], yaw: f32, pitch: f32) -> Pose {
        let (sy, cy) = (yaw / 2.0).sin_cos();
        let (sp, cp) = (pitch / 2.0).sin_cos();
        // q = yaw(y) * pitch(x)
        let orientation = [cy * sp, sy * cp, -sy * sp, cy * cp];
        Pose { translation, orientation }
    }

    /// `v` rotated by this pose's orientation.
    pub fn rotate(&self, v: [f32; 3]) -> [f32; 3] {
        let [x, y, z, w] = self.orientation;
        let u = [x, y, z];
        let t = scale(cross(u, v), 2.0);
        add(add(v, scale(t, w)), cross(u, t))
    }

    /// `local` (relative to this pose) in this pose's parent frame: `self ∘ local`.
    pub fn then(&self, local: Pose) -> Pose {
        Pose { translation: add(self.translation, self.rotate(local.translation)), orientation: mul(self.orientation, local.orientation) }
    }
}

/// The gaze: where the eyes are and the unit direction they look in.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Ray {
    pub origin: [f32; 3],
    pub direction: [f32; 3],
}

/// The ray from `camera` through `at` on the device's screen (normalized `0..=1`, origin top-left),
/// as the plugin unprojects the pointer for its gaze.
pub fn gaze(camera: Pose, at: Point) -> Ray {
    let x = (2.0 * at.x as f32) - 1.0;
    let y = 1.0 - (2.0 * at.y as f32);
    let local = normalize([x, y / ASPECT_Y, -1.0]);
    Ray { origin: camera.translation, direction: normalize(camera.rotate(local)) }
}

/// One hand: its pose and whether it pinches (index and thumb together) or touches.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Hand {
    pub pose: Pose,
    pub pinching: bool,
    pub touching: bool,
}

impl Hand {
    /// A hand at its default place in front of the head at `camera`.
    pub fn at_rest(camera: Pose, offset: [f32; 3], pinching: bool) -> Hand {
        Hand { pose: camera.then(Pose { translation: offset, orientation: [0.0, 0.0, 0.0, 1.0] }), pinching, touching: false }
    }
}

fn header(kind: u32, stamp: u64) -> Vec<u8> {
    let mut m = vec![0; MESSAGE_SIZE];
    put_u32(&mut m, STRIDE_OFFSET, 0xa0);
    m[COUNT_OFFSET] = 1;
    put_u32(&mut m, EVENT_TYPE_OFFSET, PALOMA);
    m[TIMESTAMP_OFFSET..TIMESTAMP_OFFSET + 8].copy_from_slice(&stamp.to_le_bytes());
    put_u32(&mut m, KIND_OFFSET, kind);
    m
}

/// The head moved to `pose`: what the plugin sends for look-around, pan, orbit and dolly.
/// `stamp` is the host's `mach_absolute_time`.
pub fn camera_message(pose: Pose, stamp: u64) -> Vec<u8> {
    let mut m = header(CAMERA, stamp);
    put_vec3(&mut m, POSE_TRANSLATION, pose.translation);
    put_f32s(&mut m, POSE_ORIENTATION, &pose.orientation);
    m
}

/// The gaze ray and both hands, world-space: a pinch at the gaze is a hand with `pinching` set
/// followed by one without.
pub fn manipulator_message(gaze: Ray, left: Hand, right: Hand, stamp: u64) -> Vec<u8> {
    let mut m = header(MANIPULATOR, stamp);
    for (at, hand, chirality) in [(LEFT_HAND, left, CHIRALITY_LEFT), (RIGHT_HAND, right, CHIRALITY_RIGHT)] {
        put_u32(&mut m, at, 3);
        m[at + 4] = u8::from(hand.pinching);
        m[at + 5] = chirality;
        m[at + 6] = u8::from(hand.touching);
    }
    m[SELECTION] = 0;
    put_vec3(&mut m, GAZE_ORIGIN, gaze.origin);
    put_vec3(&mut m, GAZE_DIRECTION, gaze.direction);
    for (at, hand) in [(LEFT_POSE, left), (RIGHT_POSE, right)] {
        put_vec3(&mut m, at, hand.pose.translation);
        put_f32s(&mut m, at + 0x10, &hand.pose.orientation);
    }
    m
}

fn put_u32(m: &mut [u8], at: usize, v: u32) {
    m[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

fn put_f32s(m: &mut [u8], at: usize, v: &[f32]) {
    for (i, f) in v.iter().enumerate() {
        m[at + 4 * i..at + 4 * i + 4].copy_from_slice(&f.to_le_bytes());
    }
}

/// A `simd_float3`: three floats, then four bytes of padding left as they are.
fn put_vec3(m: &mut [u8], at: usize, v: [f32; 3]) {
    put_f32s(m, at, &v);
}

fn add(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

fn scale(a: [f32; 3], s: f32) -> [f32; 3] {
    [a[0] * s, a[1] * s, a[2] * s]
}

fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

fn normalize(a: [f32; 3]) -> [f32; 3] {
    let n = (a[0] * a[0] + a[1] * a[1] + a[2] * a[2]).sqrt();
    if n == 0.0 { a } else { scale(a, 1.0 / n) }
}

/// Hamilton product `a * b` of (x, y, z, w) quaternions.
fn mul(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    let [ax, ay, az, aw] = a;
    let [bx, by, bz, bw] = b;
    [
        aw * bx + ax * bw + ay * bz - az * by,
        aw * by - ax * bz + ay * bw + az * bx,
        aw * bz + ax * by - ay * bx + az * bw,
        aw * bw - ax * bx - ay * by - az * bz,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f32_at(m: &[u8], at: usize) -> f32 {
        f32::from_le_bytes([m[at], m[at + 1], m[at + 2], m[at + 3]])
    }

    fn close(a: [f32; 3], b: [f32; 3]) -> bool {
        a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-5)
    }

    #[test]
    fn a_camera_message_has_the_plugins_layout() {
        let pose = Pose { translation: [1.0, 2.0, 3.0], orientation: [0.1, 0.2, 0.3, 0.9] };
        let m = camera_message(pose, 0x0102_0304_0506_0708);
        assert_eq!(m.len(), 0xc0);
        assert_eq!(&m[0x18..0x1d], &[0xa0, 0, 0, 0, 1]);
        assert_eq!(&m[0x20..0x24], &1u32.to_le_bytes());
        assert_eq!(&m[0x24..0x2c], &0x0102_0304_0506_0708u64.to_le_bytes());
        assert_eq!(&m[0x30..0x34], &300u32.to_le_bytes());
        assert_eq!([f32_at(&m, 0x54), f32_at(&m, 0x58), f32_at(&m, 0x5c)], [1.0, 2.0, 3.0]);
        assert_eq!([f32_at(&m, 0x64), f32_at(&m, 0x68), f32_at(&m, 0x6c), f32_at(&m, 0x70)], [0.1, 0.2, 0.3, 0.9]);
        // Nanosecond flag (0x20 + 0x91) left clear: the stamp is in mach ticks.
        assert_eq!(m[0xb1], 0);
    }

    #[test]
    fn a_manipulator_message_has_the_plugins_layout() {
        let ray = Ray { origin: [0.0, 1.0, 0.0], direction: [0.0, 0.0, -1.0] };
        let left = Hand { pose: Pose::IDENTITY, pinching: false, touching: true };
        let right =
            Hand { pose: Pose { translation: [0.5, 0.6, 0.7], orientation: [0.0, 0.0, 0.0, 1.0] }, pinching: true, touching: false };
        let m = manipulator_message(ray, left, right, 7);
        assert_eq!(&m[0x30..0x34], &302u32.to_le_bytes());
        assert_eq!(&m[0x34..0x3b], &[3, 0, 0, 0, 0, 2, 1]);
        assert_eq!(&m[0x3b..0x42], &[3, 0, 0, 0, 1, 1, 0]);
        assert_eq!(m[0x42], 0);
        assert_eq!([f32_at(&m, 0x47), f32_at(&m, 0x4b), f32_at(&m, 0x4f)], [0.0, 1.0, 0.0]);
        assert_eq!([f32_at(&m, 0x57), f32_at(&m, 0x5b), f32_at(&m, 0x5f)], [0.0, 0.0, -1.0]);
        assert_eq!([f32_at(&m, 0x87), f32_at(&m, 0x8b), f32_at(&m, 0x8f)], [0.5, 0.6, 0.7]);
        assert_eq!(f32_at(&m, 0x97 + 12), 1.0);
        assert_eq!(f32_at(&m, 0x77 + 12), 1.0);
    }

    #[test]
    fn the_gaze_through_the_centre_looks_straight_ahead() {
        let r = gaze(Pose::IDENTITY, Point { x: 0.5, y: 0.5 });
        assert!(close(r.direction, [0.0, 0.0, -1.0]));
        // The right edge is 45° off: a 90° horizontal field of view.
        let r = gaze(Pose::IDENTITY, Point { x: 1.0, y: 0.5 });
        assert!(close(r.direction, normalize([1.0, 0.0, -1.0])));
        // Upward on screen is +y.
        let r = gaze(Pose::IDENTITY, Point { x: 0.5, y: 0.0 });
        assert!(r.direction[1] > 0.0);
    }

    #[test]
    fn a_yaw_turns_the_gaze_left() {
        let camera = Pose::look([0.0, 1.5, 0.0], std::f32::consts::FRAC_PI_2, 0.0);
        let r = gaze(camera, Point { x: 0.5, y: 0.5 });
        assert!(close(r.direction, [-1.0, 0.0, 0.0]), "{:?}", r.direction);
        assert_eq!(r.origin, [0.0, 1.5, 0.0]);
        let up = Pose::look([0.0; 3], 0.0, std::f32::consts::FRAC_PI_2);
        assert!(close(up.rotate([0.0, 0.0, -1.0]), [0.0, 1.0, 0.0]));
    }

    #[test]
    fn hands_at_rest_follow_the_head() {
        let camera = Pose::look([0.0, 1.0, 0.0], std::f32::consts::PI, 0.0);
        let hand = Hand::at_rest(camera, RIGHT_HAND_OFFSET, true);
        assert!(close(hand.pose.translation, [-0.25, 0.8, 0.3]), "{:?}", hand.pose.translation);
        assert!(hand.pinching);
    }
}
