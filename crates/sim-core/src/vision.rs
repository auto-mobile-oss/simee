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
//! w); everything is in meters, in the world frame the guest renders from. The plugin's world has
//! y up and the camera looking down -z.

use serde::{Deserialize, Serialize};

use crate::geometry::{Point, Size};
use crate::indigo::{EVENT_SIZE, HEADER_SIZE, UNION};
use crate::reuse::BootKey;

/// The message's size: header and one event.
pub const MESSAGE_SIZE: usize = HEADER_SIZE + EVENT_SIZE;
const KIND_OFFSET: usize = HEADER_SIZE + UNION;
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

/// The visionOS runtimes (major, minor) these messages were checked on: the guest parsed them as
/// the plugin's own (a pinch opened an app, a camera yaw turned the view; Xcode 27.2's plugin, whose
/// builders the tests pin byte for byte). Every other runtime is
/// refused, since a changed layout would be a mis-parsed event the caller never hears about.
pub const VERIFIED_RUNTIMES: &[(u32, u32)] = &[(26, 5), (27, 2)];

/// Why visionOS input isn't sent to a device of `runtime_id`
/// (`com.apple.CoreSimulator.SimRuntime.xrOS-27-2`), or `None` when its runtime is verified.
pub fn refusal(runtime_id: &str) -> Option<String> {
    let tail = runtime_id.rsplit('.').next().unwrap_or(runtime_id);
    let version = tail.strip_prefix("xrOS-").and_then(crate::xctrace::runtime_version);
    if version.is_some_and(|v| VERIFIED_RUNTIMES.contains(&v)) {
        return None;
    }
    let verified: Vec<String> = VERIFIED_RUNTIMES.iter().map(|(a, b)| format!("{a}.{b}")).collect();
    let runtime = match version {
        Some((a, b)) => format!("visionOS {a}.{b}"),
        None if runtime_id.is_empty() => "unknown".to_string(),
        None => runtime_id.to_string(),
    };
    Some(format!(
        "visionOS gaze, pinch and camera input is verified on visionOS {}; this device's runtime is {runtime}",
        verified.join(", ")
    ))
}

/// The plugin's projection for a 16:9 (4K) device screen (`ProjectionMatrices.matrix4K`): a 90°
/// horizontal field of view, y scaled by 16/9.
const ASPECT_Y: f32 = 16.0 / 9.0;

/// The hands' default places relative to the head (`defaultLeftHandPosition`,
/// `defaultRightHandPosition`).
pub const LEFT_HAND_OFFSET: [f32; 3] = [-0.25, -0.2, -0.3];
pub const RIGHT_HAND_OFFSET: [f32; 3] = [0.25, -0.2, -0.3];

/// A rigid pose: translation in meters and a unit quaternion (x, y, z, w).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pose {
    pub translation: [f32; 3],
    pub orientation: [f32; 4],
}

impl Pose {
    pub const IDENTITY: Pose = Pose { translation: [0.0; 3], orientation: [0.0, 0.0, 0.0, 1.0] };

    /// This pose with its orientation scaled to a unit quaternion (the identity for a zero one):
    /// what the messages carry.
    pub fn normalized(self) -> Pose {
        let [x, y, z, w] = self.orientation;
        let n = (x * x + y * y + z * z + w * w).sqrt();
        let orientation = if n.is_finite() && n > 0.0 { [x / n, y / n, z / n, w / n] } else { Pose::IDENTITY.orientation };
        Pose { translation: self.translation, orientation }
    }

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

/// The ray from `camera` through `at` on the device's screen (normalized `0..=1`, origin top-left;
/// a point off the screen is clamped to its edge), as the plugin unprojects the pointer for its
/// gaze. It assumes the 16:9 (4K) screen's projection.
pub fn gaze(camera: Pose, at: Point) -> Ray {
    let camera = camera.normalized();
    let x = (2.0 * at.x.clamp(0.0, 1.0) as f32) - 1.0;
    let y = 1.0 - (2.0 * at.y.clamp(0.0, 1.0) as f32);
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
        Hand { pose: camera.normalized().then(Pose { translation: offset, orientation: [0.0, 0.0, 0.0, 1.0] }), pinching, touching: false }
    }
}

/// How far past level the head may pitch, in degrees: at ±90° the yaw would flip the view.
pub const MAX_PITCH: f32 = 89.0;

/// The head as simee's `vision` method holds it between calls: where it stands (world meters) and
/// which way it faces, in degrees (yaw positive turns left, about +y, wrapped to ±180; pitch
/// positive looks up, clamped to ±[`MAX_PITCH`]). The camera message is absolute, so relative turns
/// and moves compose here; [`Head::default`] is the recentered head a device boots with.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Head {
    pub position: [f32; 3],
    pub yaw: f32,
    pub pitch: f32,
}

impl Head {
    /// This head turned by `yaw` and `pitch` degrees more.
    pub fn turned(self, yaw: f32, pitch: f32) -> Head {
        let wrapped = (self.yaw + yaw).rem_euclid(360.0);
        let yaw = if wrapped > 180.0 { wrapped - 360.0 } else { wrapped };
        Head { yaw, pitch: (self.pitch + pitch).clamp(-MAX_PITCH, MAX_PITCH), ..self }
    }

    /// This head moved by `by` meters in its own level frame: x to its right, y up, z backward
    /// (negative z walks forward). The yaw turns the move and the pitch doesn't, so walking forward
    /// while looking up stays at the same height.
    pub fn moved(self, by: [f32; 3]) -> Head {
        let level = Pose::look([0.0; 3], self.yaw.to_radians(), 0.0);
        Head { position: add(self.position, level.rotate(by)), ..self }
    }

    /// The camera pose to send.
    pub fn pose(&self) -> Pose {
        Pose::look(self.position, self.yaw.to_radians(), self.pitch.to_radians())
    }
}

/// The right hand partway through a drag that pinched at screen point `from` and is now at `to`
/// (normalized, as [`gaze`]): the hand at rest at `offset`, moved as far as the point where the
/// gaze meets its reach (`offset`'s length) moved between the two. The guest drags with the hand,
/// not the eyes, once a pinch holds.
pub fn drag_hand(camera: Pose, offset: [f32; 3], from: Point, to: Point, pinching: bool) -> Hand {
    let reach = (offset[0] * offset[0] + offset[1] * offset[1] + offset[2] * offset[2]).sqrt();
    let (a, b) = (gaze(camera, from), gaze(camera, to));
    let shift = scale(add(b.direction, scale(a.direction, -1.0)), reach);
    let mut hand = Hand::at_rest(camera, offset, pinching);
    hand.pose.translation = add(hand.pose.translation, shift);
    hand
}

/// What a pinch does: down and up at once (`click`), or one step of a drag: `down` pinches and
/// holds, `move` drags the held pinch, `up` lets go.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PinchPhase {
    #[default]
    Click,
    Down,
    Move,
    Up,
}

/// One call of simee's `vision` method: points in the screenshot's pixels, turns in degrees,
/// moves in meters (a [`Head`]'s frame).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "lowercase")]
pub enum VisionCommand {
    /// Rest the eyes on a point without selecting it.
    Gaze { x: f64, y: f64 },
    /// Look at a point and pinch: select it, or a step of a drag.
    Pinch {
        x: f64,
        y: f64,
        #[serde(default)]
        phase: PinchPhase,
    },
    /// Turn the head by yaw and pitch degrees.
    Look {
        #[serde(default)]
        yaw: f32,
        #[serde(default)]
        pitch: f32,
    },
    /// Move the head by meters.
    Move {
        #[serde(default)]
        dx: f32,
        #[serde(default)]
        dy: f32,
        #[serde(default)]
        dz: f32,
    },
    /// Put the head back where the device booted with it.
    Recenter,
}

/// The `vision` command's words, as the CLI takes them.
pub const USAGE: &str = "vision gaze <x> <y> | pinch <x> <y> [click|down|move|up] | look <yaw> <pitch> (degrees) | \
                         move <dx> <dy> <dz> (meters) | recenter";

impl VisionCommand {
    /// Parses the words after the device (`look 30 0`).
    pub fn parse(words: &[&str]) -> Result<VisionCommand, String> {
        let num = |w: &str| w.parse::<f32>().ok().filter(|v| v.is_finite()).ok_or_else(|| format!("`{w}` is not a number"));
        let px = |w: &str| w.parse::<f64>().ok().filter(|v| v.is_finite()).ok_or_else(|| format!("`{w}` is not a pixel coordinate"));
        let command = match words {
            ["gaze", x, y] => VisionCommand::Gaze { x: px(x)?, y: px(y)? },
            ["pinch", x, y] => VisionCommand::Pinch { x: px(x)?, y: px(y)?, phase: PinchPhase::Click },
            ["pinch", x, y, phase] => {
                let phase = match *phase {
                    "click" => PinchPhase::Click,
                    "down" => PinchPhase::Down,
                    "move" => PinchPhase::Move,
                    "up" => PinchPhase::Up,
                    other => return Err(format!("unknown pinch phase `{other}` (click, down, move, up)")),
                };
                VisionCommand::Pinch { x: px(x)?, y: px(y)?, phase }
            }
            ["look", yaw, pitch] => VisionCommand::Look { yaw: num(yaw)?, pitch: num(pitch)? },
            ["move", dx, dy, dz] => VisionCommand::Move { dx: num(dx)?, dy: num(dy)?, dz: num(dz)? },
            ["recenter"] => VisionCommand::Recenter,
            _ => return Err(format!("usage: {USAGE}")),
        };
        command.check()?;
        Ok(command)
    }

    /// Refuses a value that isn't a finite number (a JSON number too big for an `f32`) or a point
    /// left of or above the screen. One right of or below it is refused by [`VisionState::plan`],
    /// which knows the screen's size.
    pub fn check(&self) -> Result<(), String> {
        let finite = match *self {
            VisionCommand::Gaze { x, y } | VisionCommand::Pinch { x, y, .. } => {
                if x < 0.0 || y < 0.0 {
                    return Err(format!("({x}, {y}) is off the screen: points are the screenshot's pixels"));
                }
                x.is_finite() && y.is_finite()
            }
            VisionCommand::Look { yaw, pitch } => yaw.is_finite() && pitch.is_finite(),
            VisionCommand::Move { dx, dy, dz } => dx.is_finite() && dy.is_finite() && dz.is_finite(),
            VisionCommand::Recenter => true,
        };
        if finite { Ok(()) } else { Err("vision: every number must be finite".into()) }
    }
}

/// The time between the manipulator messages of one pinch: what `examples/vision_input.rs`
/// checked on a device (a pinch at an icon opens its app).
pub const PINCH_GAP: std::time::Duration = std::time::Duration::from_millis(80);

/// One message a `vision` call sends.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Send {
    Camera(Pose),
    Manipulator { gaze: Ray, left: Hand, right: Hand },
}

/// What simee's `vision` method keeps per device between calls: the head (the camera message is
/// absolute) and a pinch held by `pinch down` (where it started, normalized), for one boot. A new
/// boot starts recentered with nothing held.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct VisionState {
    boot: Option<BootKey>,
    pub head: Head,
    /// Where a held pinch started, normalized.
    pub pinch: Option<Point>,
}

impl VisionState {
    /// The state in `boot`: this one when it was kept in that boot, else a recentered head with
    /// nothing held. A device whose boots can't be told apart (`None`) keeps its state.
    pub fn in_boot(self, boot: Option<BootKey>) -> VisionState {
        if boot == self.boot { self } else { VisionState { boot, ..VisionState::default() } }
    }

    /// The messages `command` sends on a screen of `screen` pixels, and the state after them.
    /// `serving` says whether the state outlives this call (a server), which a held pinch needs.
    pub fn plan(self, command: VisionCommand, screen: Size, serving: bool) -> Result<(Vec<Send>, VisionState), String> {
        command.check()?;
        if let VisionCommand::Gaze { x, y } | VisionCommand::Pinch { x, y, .. } = command
            && (x > screen.width || y > screen.height)
        {
            return Err(format!("({x}, {y}) is off the {}x{} screen: points are the screenshot's pixels", screen.width, screen.height));
        }
        let camera = self.head.pose();
        let hands = |gaze: Ray, right: Hand| Send::Manipulator { gaze, left: Hand::at_rest(camera, LEFT_HAND_OFFSET, false), right };
        let at_rest = |pinching: bool| Hand::at_rest(camera, RIGHT_HAND_OFFSET, pinching);
        let mut next = self;
        let sends = match command {
            VisionCommand::Look { yaw, pitch } => {
                next.head = self.head.turned(yaw, pitch);
                vec![Send::Camera(next.head.pose())]
            }
            VisionCommand::Move { dx, dy, dz } => {
                next.head = self.head.moved([dx, dy, dz]);
                vec![Send::Camera(next.head.pose())]
            }
            VisionCommand::Recenter => {
                next.head = Head::default();
                vec![Send::Camera(next.head.pose())]
            }
            VisionCommand::Gaze { x, y } => {
                if self.pinch.is_some() {
                    return Err("a pinch is held: `pinch move` drags it, `pinch up` lets go".into());
                }
                vec![hands(gaze(camera, screen.normalize(Point::new(x, y))), at_rest(false))]
            }
            VisionCommand::Pinch { x, y, phase } => {
                let at = screen.normalize(Point::new(x, y));
                let ray = gaze(camera, at);
                match (phase, self.pinch) {
                    (PinchPhase::Click | PinchPhase::Down, Some(_)) => {
                        return Err("a pinch is already held: `pinch up` lets go first".into());
                    }
                    (PinchPhase::Down, None) if !serving => {
                        return Err("`pinch down` needs a server (`simee serve`, or `simee mcp`) to hold the pinch for the next call: \
                                    use `pinch` (a click), or run the drag on a server"
                            .into());
                    }
                    (PinchPhase::Move | PinchPhase::Up, None) => return Err("no pinch is held: `pinch down` starts one".into()),
                    (PinchPhase::Click, None) => [false, true, true, false].map(|p| hands(ray, at_rest(p))).to_vec(),
                    (PinchPhase::Down, None) => {
                        next.pinch = Some(at);
                        [false, true].map(|p| hands(ray, at_rest(p))).to_vec()
                    }
                    (PinchPhase::Move, Some(from)) => vec![hands(ray, drag_hand(camera, RIGHT_HAND_OFFSET, from, at, true))],
                    (PinchPhase::Up, Some(from)) => {
                        next.pinch = None;
                        [true, false].map(|p| hands(ray, drag_hand(camera, RIGHT_HAND_OFFSET, from, at, p))).to_vec()
                    }
                }
            }
        };
        Ok((sends, next))
    }
}

/// One Paloma event of `kind`, stamped in mach ticks (the nanosecond flag clear).
fn header(kind: u32, stamp: u64) -> Vec<u8> {
    let mut m = crate::indigo::stamped(&[PALOMA], stamp, false);
    put_u32(&mut m, KIND_OFFSET, kind);
    m
}

/// The head moved to `pose`: what the plugin sends for look-around, pan, orbit and dolly.
/// `stamp` is the host's `mach_absolute_time`; the orientation is sent normalized.
pub fn camera_message(pose: Pose, stamp: u64) -> Vec<u8> {
    let pose = pose.normalized();
    let mut m = header(CAMERA, stamp);
    put_vec3(&mut m, POSE_TRANSLATION, pose.translation);
    put_f32s(&mut m, POSE_ORIENTATION, &pose.orientation);
    m
}

/// The gaze ray and both hands, world-space: a pinch at the gaze is a hand with `pinching` set
/// followed by one without. Orientations are sent normalized; the gaze direction is sent as given.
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
        let pose = hand.pose.normalized();
        put_vec3(&mut m, at, pose.translation);
        put_f32s(&mut m, at + 0x10, &pose.orientation);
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

    fn close(a: [f32; 3], b: [f32; 3]) -> bool {
        a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-5)
    }

    /// `IndigoHIDMessageForPalomaPose(300, (1, 2, 3), (0.5, 0.5, 0.5, 0.5))` from Xcode 27.2's
    /// `XROS.simdeviceui` (called through dlsym, its mach timestamp zeroed): every byte, so a moved
    /// field or a stray write fails.
    #[rustfmt::skip]
    const PLUGIN_CAMERA: [u8; MESSAGE_SIZE] = [
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xa0, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00,
        0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x2c, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x80, 0x3f, 0x00, 0x00, 0x00, 0x40, 0x00, 0x00, 0x40, 0x40,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x3f, 0x00, 0x00, 0x00, 0x3f, 0x00, 0x00, 0x00, 0x3f,
        0x00, 0x00, 0x00, 0x3f, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    ];

    /// `IndigoHIDMessageForPalomaCollection(302, gaze, selection 0, left: not pinching, touching,
    /// 0, right: pinching, not touching, 0, left pose, right pose)` from the same plugin, the gaze
    /// from (0.1, 1.5, -0.2) along -z, the left hand at (-0.25, 0.8, -0.3) turned
    /// (0.5, -0.5, 0.5, 0.5), the right at (0.5, 0.6, 0.7) unturned.
    #[rustfmt::skip]
    const PLUGIN_MANIPULATOR: [u8; MESSAGE_SIZE] = [
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xa0, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00,
        0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x2e, 0x01, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00, 0x00, 0x02, 0x01, 0x03, 0x00, 0x00, 0x00, 0x01,
        0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xcd, 0xcc, 0xcc, 0x3d, 0x00, 0x00, 0xc0, 0x3f, 0xcd,
        0xcc, 0x4c, 0xbe, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x80, 0xbf, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x80, 0xbe, 0xcd, 0xcc, 0x4c, 0x3f, 0x9a,
        0x99, 0x99, 0xbe, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x3f, 0x00, 0x00, 0x00, 0xbf, 0x00,
        0x00, 0x00, 0x3f, 0x00, 0x00, 0x00, 0x3f, 0x00, 0x00, 0x00, 0x3f, 0x9a, 0x99, 0x19, 0x3f, 0x33,
        0x33, 0x33, 0x3f, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x80, 0x3f, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    ];

    #[test]
    fn a_camera_message_is_the_plugins_byte_for_byte() {
        let pose = Pose { translation: [1.0, 2.0, 3.0], orientation: [0.5, 0.5, 0.5, 0.5] };
        assert_eq!(camera_message(pose, 0), PLUGIN_CAMERA);
        // The stamp is mach ticks at 0x24, with the nanosecond flag (0x20 + 0x91) left clear.
        let m = camera_message(pose, 0x0102_0304_0506_0708);
        assert_eq!(&m[0x24..0x2c], &0x0102_0304_0506_0708u64.to_le_bytes());
        assert_eq!(m[0xb1], 0);
    }

    #[test]
    fn a_manipulator_message_is_the_plugins_byte_for_byte() {
        let ray = Ray { origin: [0.1, 1.5, -0.2], direction: [0.0, 0.0, -1.0] };
        let left =
            Hand { pose: Pose { translation: [-0.25, 0.8, -0.3], orientation: [0.5, -0.5, 0.5, 0.5] }, pinching: false, touching: true };
        let right =
            Hand { pose: Pose { translation: [0.5, 0.6, 0.7], orientation: [0.0, 0.0, 0.0, 1.0] }, pinching: true, touching: false };
        assert_eq!(manipulator_message(ray, left, right, 0), PLUGIN_MANIPULATOR);
    }

    #[test]
    fn regions_no_field_covers_stay_zero() {
        let pose = Pose { translation: [1.0, 2.0, 3.0], orientation: [0.5, 0.5, 0.5, 0.5] };
        let m = camera_message(pose, u64::MAX);
        for r in [0x00..0x18, 0x1d..0x20, 0x2c..0x30, 0x34..0x54, 0x60..0x64, 0x74..0xc0] {
            assert!(m[r.clone()].iter().all(|b| *b == 0), "camera {r:x?}");
        }
        let hand = Hand { pose, pinching: true, touching: true };
        let m = manipulator_message(Ray { origin: [1.0; 3], direction: [1.0; 3] }, hand, hand, u64::MAX);
        // The selection byte and the two shorts after it, the vectors' padding, and the tail.
        for r in [0x00..0x18, 0x1d..0x20, 0x2c..0x30, 0x42..0x47, 0x53..0x57, 0x63..0x67, 0x73..0x77, 0x93..0x97, 0xa7..0xc0] {
            assert!(m[r.clone()].iter().all(|b| *b == 0), "manipulator {r:x?}");
        }
    }

    #[test]
    fn orientations_are_sent_normalized() {
        let raw = Pose { translation: [0.0; 3], orientation: [0.0, 0.0, 0.0, 2.0] };
        assert_eq!(camera_message(raw, 0), camera_message(Pose::IDENTITY, 0));
        let zero = Pose { translation: [0.0; 3], orientation: [0.0; 4] };
        assert_eq!(camera_message(zero, 0), camera_message(Pose::IDENTITY, 0));
        let q = Pose { translation: [0.0; 3], orientation: [0.1, 0.2, 0.3, 0.9] }.normalized().orientation;
        assert!((q.iter().map(|v| v * v).sum::<f32>() - 1.0).abs() < 1e-6, "{q:?}");
        // A scaled head doesn't scale the hand's offset.
        let scaled = Pose { translation: [0.0; 3], orientation: [0.0, 0.0, 0.0, 3.0] };
        assert!(close(Hand::at_rest(scaled, RIGHT_HAND_OFFSET, false).pose.translation, RIGHT_HAND_OFFSET));
        let hand = Hand { pose: raw, pinching: false, touching: false };
        let ray = Ray { origin: [0.0; 3], direction: [0.0, 0.0, -1.0] };
        let unit = Hand { pose: Pose::IDENTITY, ..hand };
        assert_eq!(manipulator_message(ray, hand, hand, 0), manipulator_message(ray, unit, unit, 0));
    }

    #[test]
    fn an_off_screen_gaze_is_clamped_to_the_edge() {
        assert_eq!(gaze(Pose::IDENTITY, Point { x: 3.0, y: -1.0 }), gaze(Pose::IDENTITY, Point { x: 1.0, y: 0.0 }));
        assert_eq!(gaze(Pose::IDENTITY, Point { x: -0.5, y: 9.0 }), gaze(Pose::IDENTITY, Point { x: 0.0, y: 1.0 }));
    }

    #[test]
    fn only_verified_runtimes_take_vision_input() {
        assert_eq!(refusal("com.apple.CoreSimulator.SimRuntime.xrOS-27-2"), None);
        assert_eq!(refusal("com.apple.CoreSimulator.SimRuntime.xrOS-26-5"), None);
        let why = refusal("com.apple.CoreSimulator.SimRuntime.xrOS-2-0").expect("refused");
        assert!(why.contains("this device's runtime is visionOS 2.0") && why.contains("27.2"), "{why}");
        // Not a visionOS runtime at all, or none known.
        assert!(refusal("com.apple.CoreSimulator.SimRuntime.iOS-27-2").expect("refused").contains("SimRuntime.iOS-27-2"));
        assert!(refusal("").expect("refused").ends_with("is unknown"));
    }

    #[test]
    fn the_gaze_through_the_center_looks_straight_ahead() {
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

    #[test]
    fn turns_compose_wrap_the_yaw_and_clamp_the_pitch() {
        let head = Head::default().turned(30.0, 0.0).turned(30.0, 10.0);
        assert_eq!((head.yaw, head.pitch), (60.0, 10.0));
        // Past 180° the yaw comes round the other side.
        assert_eq!(Head::default().turned(170.0, 0.0).turned(20.0, 0.0).yaw, -170.0);
        assert_eq!(Head::default().turned(-190.0, 0.0).yaw, 170.0);
        assert_eq!(Head::default().turned(360.0, 0.0).yaw, 0.0);
        // Pitch stops short of straight up and down, and comes back from there at once.
        let up = Head::default().turned(0.0, 80.0).turned(0.0, 80.0);
        assert_eq!(up.pitch, MAX_PITCH);
        assert_eq!(up.turned(0.0, -9.0).pitch, 80.0);
        assert_eq!(Head::default().turned(0.0, -500.0).pitch, -MAX_PITCH);
    }

    #[test]
    fn the_pose_of_a_turned_head_is_the_look_it_names() {
        let head = Head { position: [0.0, 1.0, 2.0], yaw: 90.0, pitch: 0.0 };
        let pose = head.pose();
        assert_eq!(pose.translation, [0.0, 1.0, 2.0]);
        // Yaw 90 looks down -x (turned left).
        assert!(close(pose.rotate([0.0, 0.0, -1.0]), [-1.0, 0.0, 0.0]));
        assert_eq!(Head::default().pose(), Pose::IDENTITY);
    }

    #[test]
    fn moves_go_along_the_level_heading() {
        // Forward (negative z) facing ahead walks down -z.
        let ahead = Head::default().moved([0.0, 0.0, -1.0]);
        assert!(close(ahead.position, [0.0, 0.0, -1.0]));
        // Turned left 90° and looking up, forward walks down -x and stays level.
        let head = Head::default().turned(90.0, 45.0).moved([0.0, 0.0, -1.0]);
        assert!(close(head.position, [-1.0, 0.0, 0.0]), "{:?}", head.position);
        // Right and up are the head's right and the world's up; moves add up.
        let head = Head::default().turned(90.0, 0.0).moved([1.0, 0.5, 0.0]).moved([1.0, 0.0, 0.0]);
        assert!(close(head.position, [0.0, 0.5, -2.0]), "{:?}", head.position);
        assert_eq!((head.yaw, head.pitch), (90.0, 0.0), "a move doesn't turn");
    }

    #[test]
    fn a_drag_moves_the_pinching_hand_with_the_gaze() {
        let camera = Pose::IDENTITY;
        let at = Point { x: 0.5, y: 0.5 };
        let still = drag_hand(camera, RIGHT_HAND_OFFSET, at, at, true);
        assert_eq!(still, Hand::at_rest(camera, RIGHT_HAND_OFFSET, true), "no move: the hand at rest");
        let right = drag_hand(camera, RIGHT_HAND_OFFSET, at, Point { x: 1.0, y: 0.5 }, true);
        let rest = Hand::at_rest(camera, RIGHT_HAND_OFFSET, true).pose.translation;
        assert!(right.pose.translation[0] > rest[0] + 0.1, "dragged right: {:?}", right.pose.translation);
        assert!((right.pose.translation[1] - rest[1]).abs() < 1e-5, "level");
        assert!(right.pinching);
        let down = drag_hand(camera, RIGHT_HAND_OFFSET, at, Point { x: 0.5, y: 1.0 }, false);
        assert!(down.pose.translation[1] < rest[1] - 0.05 && !down.pinching);
    }

    #[test]
    fn vision_words_parse_to_commands() {
        let p = |s: &str| VisionCommand::parse(&s.split_whitespace().collect::<Vec<_>>());
        assert_eq!(p("gaze 1920 1210"), Ok(VisionCommand::Gaze { x: 1920.0, y: 1210.0 }));
        assert_eq!(p("pinch 10 20"), Ok(VisionCommand::Pinch { x: 10.0, y: 20.0, phase: PinchPhase::Click }));
        assert_eq!(p("pinch 10 20 down"), Ok(VisionCommand::Pinch { x: 10.0, y: 20.0, phase: PinchPhase::Down }));
        assert_eq!(p("look -30 5.5"), Ok(VisionCommand::Look { yaw: -30.0, pitch: 5.5 }));
        assert_eq!(p("move 0 0 -1"), Ok(VisionCommand::Move { dx: 0.0, dy: 0.0, dz: -1.0 }));
        assert_eq!(p("recenter"), Ok(VisionCommand::Recenter));
        assert!(p("look 30").expect_err("refused").contains("usage"));
        assert!(p("pinch 1 2 hold").expect_err("refused").contains("click, down, move, up"));
        assert!(p("look nan 0").is_err() && p("gaze -1 0").is_err() && p("move 1 2 inf").is_err());
    }

    #[test]
    fn vision_params_read_as_the_api_gives_them() {
        let from = |v: serde_json::Value| serde_json::from_value::<VisionCommand>(v).map_err(|e| e.to_string());
        let cmd = from(serde_json::json!({"device": "booted", "action": "pinch", "x": 3, "y": 4.5}));
        assert_eq!(cmd, Ok(VisionCommand::Pinch { x: 3.0, y: 4.5, phase: PinchPhase::Click }));
        assert_eq!(from(serde_json::json!({"action": "look", "yaw": 30})), Ok(VisionCommand::Look { yaw: 30.0, pitch: 0.0 }));
        assert_eq!(from(serde_json::json!({"action": "recenter", "set": "x"})), Ok(VisionCommand::Recenter));
        assert!(from(serde_json::json!({"action": "gaze", "x": 1})).is_err(), "y is needed");
        assert!(from(serde_json::json!({"action": "fly"})).is_err());
        let huge = from(serde_json::json!({"action": "look", "yaw": 1e300})).expect("parses");
        assert!(huge.check().is_err(), "an f32 overflow is refused");
    }

    const SCREEN: Size = Size { width: 3840.0, height: 2160.0 };

    fn boot(n: u64) -> Option<BootKey> {
        BootKey::of(true, Some(n), None)
    }

    #[test]
    fn looks_compose_onto_the_kept_head_and_recenter_resets_it() {
        let state = VisionState::default().in_boot(boot(1));
        let (sends, state) = state.plan(VisionCommand::Look { yaw: 30.0, pitch: 0.0 }, SCREEN, true).expect("look");
        let (again, state) = state.plan(VisionCommand::Look { yaw: 30.0, pitch: 100.0 }, SCREEN, true).expect("look");
        assert_eq!(sends, [Send::Camera(Head { yaw: 30.0, ..Head::default() }.pose())]);
        assert_eq!((state.head.yaw, state.head.pitch), (60.0, MAX_PITCH));
        assert_eq!(again, [Send::Camera(state.head.pose())]);
        let (_, state) = state.plan(VisionCommand::Move { dx: 0.0, dy: 0.0, dz: -1.0 }, SCREEN, false).expect("move");
        assert!(state.head.position[2] < 0.0);
        let (sends, state) = state.plan(VisionCommand::Recenter, SCREEN, false).expect("recenter");
        assert_eq!(sends, [Send::Camera(Pose::IDENTITY)]);
        assert_eq!(state.head, Head::default());
    }

    #[test]
    fn a_point_off_any_side_of_the_screen_is_refused() {
        let plan = |x, y| VisionState::default().plan(VisionCommand::Gaze { x, y }, SCREEN, true).map(|_| ());
        for (x, y) in [(-1.0, 10.0), (10.0, -1.0), (3841.0, 10.0), (10.0, 2161.0)] {
            assert!(plan(x, y).expect_err("off the screen").contains("off the"), "({x}, {y})");
        }
        assert!(plan(3840.0, 2160.0).is_ok(), "the far edge is on the screen");
        let pinch = VisionState::default().plan(VisionCommand::Pinch { x: 5000.0, y: 0.0, phase: PinchPhase::Click }, SCREEN, true);
        assert!(pinch.is_err(), "a pinch off the screen is refused too");
    }

    #[test]
    fn a_new_boot_starts_recentered_with_nothing_held() {
        let (_, state) =
            VisionState::default().in_boot(boot(1)).plan(VisionCommand::Look { yaw: 30.0, pitch: 0.0 }, SCREEN, true).expect("planned");
        let (_, state) = state.plan(VisionCommand::Pinch { x: 1.0, y: 1.0, phase: PinchPhase::Down }, SCREEN, true).expect("planned");
        assert_eq!(state.in_boot(boot(1)), state, "the same boot keeps it");
        assert_eq!(state.in_boot(boot(2)).head, Head::default());
        assert_eq!(state.in_boot(boot(2)).pinch, None);
        let unknown = VisionState::default().in_boot(None);
        let (_, unknown) = unknown.plan(VisionCommand::Look { yaw: 10.0, pitch: 0.0 }, SCREEN, true).expect("planned");
        assert_eq!(unknown.in_boot(None).head.yaw, 10.0, "boots that can't be told apart keep the head");
    }

    #[test]
    fn a_pinch_gazes_at_the_screenshots_pixel_then_pinches_and_lets_go() {
        let state = VisionState::default();
        let (sends, after) =
            state.plan(VisionCommand::Pinch { x: 1920.0, y: 1080.0, phase: PinchPhase::Click }, SCREEN, false).expect("planned");
        let pinching: Vec<bool> = sends
            .iter()
            .map(|s| match s {
                Send::Manipulator { gaze, left, right } => {
                    assert!(close(gaze.direction, [0.0, 0.0, -1.0]), "the center pixel: straight ahead");
                    assert!(!left.pinching);
                    right.pinching
                }
                Send::Camera(_) => panic!("a pinch doesn't move the head"),
            })
            .collect();
        assert_eq!(pinching, [false, true, true, false]);
        assert_eq!(after, state, "a click holds nothing");
        let (sends, _) = state.plan(VisionCommand::Gaze { x: 3840.0, y: 1080.0 }, SCREEN, false).expect("planned");
        let [Send::Manipulator { gaze: g, right, .. }] = sends[..] else { panic!("one message: {sends:?}") };
        assert!(close(g.direction, normalize([1.0, 0.0, -1.0])) && !right.pinching, "the right edge, not pinching");
    }

    #[test]
    fn a_drag_holds_the_pinch_moves_the_hand_and_lets_go() {
        let state = VisionState::default();
        let down = VisionCommand::Pinch { x: 1920.0, y: 1080.0, phase: PinchPhase::Down };
        assert!(state.plan(down, SCREEN, false).expect_err("refused").contains("server"), "no server: nothing would hold it");
        let (sends, held) = state.plan(down, SCREEN, true).expect("planned");
        assert_eq!(sends.len(), 2);
        assert_eq!(held.pinch, Some(Point::new(0.5, 0.5)));
        let (sends, moved) =
            held.plan(VisionCommand::Pinch { x: 2880.0, y: 1080.0, phase: PinchPhase::Move }, SCREEN, true).expect("planned");
        let [Send::Manipulator { right, .. }] = sends[..] else { panic!("{sends:?}") };
        assert!(right.pinching && right.pose.translation[0] > RIGHT_HAND_OFFSET[0]);
        assert_eq!(moved, held, "a move keeps where the drag started");
        assert!(moved.plan(VisionCommand::Gaze { x: 0.0, y: 0.0 }, SCREEN, true).is_err(), "gaze while held");
        assert!(moved.plan(down, SCREEN, true).is_err(), "a second down");
        let (sends, up) = moved.plan(VisionCommand::Pinch { x: 2880.0, y: 1080.0, phase: PinchPhase::Up }, SCREEN, true).expect("planned");
        let rights: Vec<bool> = sends.iter().map(|s| matches!(s, Send::Manipulator { right, .. } if right.pinching)).collect();
        assert_eq!(rights, [true, false]);
        assert_eq!(up.pinch, None);
        let up_again = VisionCommand::Pinch { x: 0.0, y: 0.0, phase: PinchPhase::Up };
        assert!(up.plan(up_again, SCREEN, true).expect_err("refused").contains("no pinch is held"));
    }
}
