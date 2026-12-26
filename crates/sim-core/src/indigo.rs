//! The simulator HID channel's messages (Indigo), written by simee: a touch, a button, a key, the
//! iPad's pointer and the rest, each the bytes SimulatorKit's builders write
//! (`IndigoHIDMessageForMouseNSEvent` and the others). Building them here means no call to a C
//! function whose arguments a new Xcode may change without an error (#2745), and no builder state
//! shared by a process: SimulatorKit's touch builder drops every move that comes within 16 ms of
//! the one before, whichever device each is for. Layouts were read from idb's published `Indigo.h`
//! (MIT, facebook/idb) and from the builders' output (Xcode 26.6 and 27.2, the same bytes); a test
//! in `sim-coresim` compares every message with the builder of the Xcode it runs on.
//!
//! A message is a 0x20-byte header, then `count` events of [`EVENT_SIZE`] bytes each. An event is
//! its type, a timestamp, and a union of per-type fields from offset 0x10.

use crate::gesture::{Phase, ScreenEdge};
use crate::hid::Direction;
use crate::scroll::WheelPhase;

/// Each event's size, which the header also records at `STRIDE_OFFSET`.
pub const EVENT_SIZE: usize = 0xa0;
/// Where the first event starts.
pub const HEADER_SIZE: usize = 0x20;
const STRIDE_OFFSET: usize = 0x18;
const COUNT_OFFSET: usize = 0x1c;

/// Event types.
const TOUCH: u32 = 0xb;
const POINTER: u32 = 0x11;
/// A button event inside a pointer message (the guest makes an `IOHIDEventCreateButtonEvent`).
const POINTER_BUTTON: u32 = 0x7a41;
/// A watch gesture.
const GESTURE: u32 = 1;
const BUTTON: u32 = 2;
/// A scroll: the Digital Crown's on its own, or a pointer event's child.
const WHEEL: u32 = 6;
/// A message that creates or removes a HID service in the guest.
const SERVICE: u32 = 0x7fff_0001;

/// Within an event: its union of per-type fields.
pub(crate) const UNION: usize = 0x10;
/// Within an event: the timestamp, and the flag byte whose low bit says it is in nanoseconds
/// (the guest converts it to its own clock; SimulatorKit's builders always set it).
const TIMESTAMP: usize = 0x4;
const FLAGS: usize = 0x91;
/// Within an event: its options. A scroll's phase is in the top byte.
const OPTIONS: usize = 0xc;

/// Within a touch event: the first two words (the hand's are [`HAND`] and 1, a finger's its index
/// and identity), the digitizer event mask, the normalized position, a finger's angle in degrees,
/// the contact's range and touch flags, the digitizer it is for, a word the main touch screen's
/// events set, the transducer (`IOHIDDigitizerTransducerType`), and the finger's shape.
const FIRST: usize = UNION;
const SECOND: usize = UNION + 0x4;
const MASK: usize = UNION + 0x8;
const X: usize = UNION + 0xc;
const Y: usize = UNION + 0x14;
const ANGLE: usize = 0x3c;
const RANGE: usize = 0x44;
const TOUCHING: usize = 0x48;
const TOUCH_TARGET: usize = 0x4c;
const SCREEN: usize = 0x50;
const TRANSDUCER: usize = 0x54;
/// The finger's shape: what the builder writes for every finger, whatever the event was.
const SHAPE: [(usize, f64); 4] = [(0x58, 1.5), (0x60, 1.5), (0x70, 4.6), (0x78, 3.8)];
const UPRIGHT: f64 = 90.0;
const HAND: u32 = 0x40_0002;
const STYLUS: u32 = 0;
const FINGER: u32 = 2;
/// The transducer of the hand on the Siri Remote.
const REMOTE_HAND: u32 = 3;
/// The byte before [`FLAGS`], which every touch event sets.
const TOUCH_FLAGS: usize = 0x90;

/// Within a button event: source, direction, target, key code, keyboard type.
const SOURCE: usize = UNION;
const DIRECTION: usize = UNION + 0x4;
const BUTTON_TARGET: usize = UNION + 0x8;
const CODE: usize = UNION + 0xc;
const KEYBOARD: usize = UNION + 0x10;
/// A key's source and the keyboard service.
const SOURCE_KEY: u32 = 0x2710;
const TARGET_KEYBOARD: u32 = 0x64;

/// Within a wheel event: the deltas, the target, the phase (`IOHIDEventPhaseBits`).
const WHEEL_X: usize = UNION + 0x4;
const WHEEL_Y: usize = UNION + 0xc;
const WHEEL_TARGET: usize = 0x2c;
const WHEEL_PHASE: usize = 0x34;
/// The crown's options, and its target.
const CROWN_OPTIONS: u32 = 0x10;
const TARGET_CROWN: u32 = 0x34;
/// Within a pointer event: its target.
const POINTER_TARGET: usize = UNION + 0x1c;

/// Within a service message: which kind, the target its events are then sent to, whether a CarPlay
/// screen takes touches.
const SERVICE_KIND: usize = UNION;
const SERVICE_TARGET: usize = 0x20;
const SERVICE_TOUCHES: usize = 0x24;

/// The main touch screen's digitizer.
pub const TARGET_TOUCH: u32 = 0x32;
/// The CarPlay screen's digitizer (Simulator.app's target for TVOut screens). Never compute a
/// per-screen target for it: those abort backboardd.
pub const TARGET_CARPLAY: u32 = 1;
/// The Siri Remote's touch surface.
pub const TARGET_REMOTE_TOUCH: u32 = 0x16;
/// The pointer (mouse) service, once [`Message::CreateMouse`] made it.
pub const TARGET_MOUSE: u32 = 0x36;

/// The most fingers one touch message carries: the hand and five fingers.
pub const MAX_FINGERS: usize = crate::multitouch::MULTI_TOUCH_MAX_FINGERS as usize;

/// The pointer's buttons: the bit each sets in the button mask, and its HID button number.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PointerButton {
    Primary,
    Secondary,
}

impl PointerButton {
    pub const NAMES: &'static str = "primary, secondary";

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "primary" | "left" => Self::Primary,
            "secondary" | "right" => Self::Secondary,
            _ => return None,
        })
    }

    pub fn mask(self) -> u32 {
        match self {
            Self::Primary => 1,
            Self::Secondary => 2,
        }
    }

    pub fn number(self) -> u32 {
        self.mask()
    }
}

fn put_u32(m: &mut [u8], at: usize, v: u32) {
    m[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

fn put_f64(m: &mut [u8], at: usize, v: f64) {
    m[at..at + 8].copy_from_slice(&v.to_le_bytes());
}

fn get_u32(m: &[u8], at: usize) -> Option<u32> {
    m.get(at..at + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

/// An empty message of `count` events, each of `kind`, stamped `now_ns` (the host's
/// `CLOCK_UPTIME_RAW` in nanoseconds).
fn message(kinds: &[u32], now_ns: u64) -> Vec<u8> {
    stamped(kinds, now_ns, true)
}

/// An empty message of one event per `kinds` entry, each stamped `stamp`: nanoseconds when
/// `nanoseconds` (the flag the guest converts by), else the host's `mach_absolute_time` ticks
/// (what visionOS's Paloma builders write, [`crate::vision`]).
pub(crate) fn stamped(kinds: &[u32], stamp: u64, nanoseconds: bool) -> Vec<u8> {
    let mut m = vec![0; HEADER_SIZE + kinds.len() * EVENT_SIZE];
    put_u32(&mut m, STRIDE_OFFSET, EVENT_SIZE as u32);
    m[COUNT_OFFSET] = kinds.len() as u8;
    for (i, kind) in kinds.iter().enumerate() {
        let e = HEADER_SIZE + i * EVENT_SIZE;
        put_u32(&mut m, e, *kind);
        m[e + TIMESTAMP..e + TIMESTAMP + 8].copy_from_slice(&stamp.to_le_bytes());
        if nanoseconds {
            m[e + FLAGS] |= 1;
        }
    }
    m
}

/// How long a message is by its header: the header and the events it counts, when they have
/// [`EVENT_SIZE`] bytes each; `None` for a header shorter than [`HEADER_SIZE`] or another stride.
pub fn message_len(header: &[u8]) -> Option<usize> {
    let header = header.get(..HEADER_SIZE)?;
    (get_u32(header, STRIDE_OFFSET) == Some(EVENT_SIZE as u32)).then(|| HEADER_SIZE + usize::from(header[COUNT_OFFSET]) * EVENT_SIZE)
}

/// The pointer moving by `(dx, dy)` points with `buttons` (a mask of [`PointerButton::mask`])
/// held, sent to the pointer service `target`: the guest makes a relative pointer event of it.
pub fn pointer_motion(dx: f64, dy: f64, buttons: u32, target: u32, now_ns: u64) -> Vec<u8> {
    let mut m = message(&[POINTER], now_ns);
    let u = HEADER_SIZE + UNION;
    put_f64(&mut m, u, dx);
    put_f64(&mut m, u + 0x8, dy);
    put_u32(&mut m, u + 0x18, buttons);
    put_u32(&mut m, u + 0x1c, target);
    m
}

/// A pointer button pressed or released: a pointer event that doesn't move, with `buttons` (the
/// mask after the change), and the button event as its child, which is what makes it a click.
pub fn pointer_button(button: PointerButton, pressed: bool, buttons: u32, target: u32, now_ns: u64) -> Vec<u8> {
    let mut m = message(&[POINTER, POINTER_BUTTON], now_ns);
    let u = HEADER_SIZE + UNION;
    put_u32(&mut m, u + 0x18, buttons);
    put_u32(&mut m, u + 0x1c, target);
    let b = HEADER_SIZE + EVENT_SIZE + UNION;
    put_u32(&mut m, b, buttons);
    put_u32(&mut m, b + 0x4, button.number());
    put_u32(&mut m, b + 0x8, u32::from(pressed));
    put_u32(&mut m, b + 0xc, target);
    m
}

/// One input to a device. Positions are normalized to `0..=1` on both axes, the origin at the top
/// left, and clamped to that.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Message<'a> {
    /// One to [`MAX_FINGERS`] fingers on the digitizer `target`, all in `phase`; `edge` for a
    /// touch that came in from the bezel. `pencil` makes them an Apple Pencil's tip, which UIKit
    /// reports as a `UITouch` of type `.pencil`.
    Touch {
        points: &'a [(f64, f64)],
        target: u32,
        phase: Phase,
        edge: Option<ScreenEdge>,
        pencil: bool,
    },
    /// The finger on the Siri Remote's touch surface.
    RemoteTouch {
        point: (f64, f64),
        phase: Phase,
    },
    /// A hardware button ([`crate::hid::ApplePress`]'s source, value and target).
    Button {
        source: u32,
        value: u32,
        target: u32,
    },
    /// A key by its HID usage, from a keyboard of type `keyboard` ([`keyboard_type`]).
    Key {
        usage: u32,
        direction: Direction,
        keyboard: u32,
    },
    /// The Digital Crown turned by `delta` units.
    Crown {
        delta: f64,
    },
    /// A watch gesture ([`crate::hid::WatchGesture::apple_code`]).
    WatchGesture {
        code: u32,
    },
    /// One event of a trackpad scroll, to the pointer service.
    Scroll {
        dx: f64,
        dy: f64,
        phase: WheelPhase,
    },
    /// Creates the pointer service, which [`TARGET_MOUSE`] then names.
    CreateMouse,
    /// Creates or removes the CarPlay screen's service.
    CreateCarPlay,
    RemoveCarPlay,
}

impl Message<'_> {
    /// The message, stamped `now_ns` (the host's `CLOCK_UPTIME_RAW` in nanoseconds).
    pub fn bytes(&self, now_ns: u64) -> Vec<u8> {
        let e = HEADER_SIZE;
        match *self {
            Self::Touch { points, target, phase, edge, pencil } => touch(points, target, phase, edge, pencil, now_ns),
            Self::RemoteTouch { point, phase } => remote_touch(point, phase, now_ns),
            Self::Button { source, value, target } => {
                let mut m = message(&[BUTTON], now_ns);
                put_u32(&mut m, e + SOURCE, source);
                put_u32(&mut m, e + DIRECTION, value);
                put_u32(&mut m, e + BUTTON_TARGET, target);
                m
            }
            Self::Key { usage, direction, keyboard } => {
                let mut m = message(&[BUTTON], now_ns);
                put_u32(&mut m, e + SOURCE, SOURCE_KEY);
                put_u32(&mut m, e + DIRECTION, if direction == Direction::Down { 1 } else { 2 });
                put_u32(&mut m, e + BUTTON_TARGET, TARGET_KEYBOARD);
                put_u32(&mut m, e + CODE, usage);
                put_u32(&mut m, e + KEYBOARD, keyboard);
                m
            }
            Self::Crown { delta } => {
                let mut m = message(&[WHEEL], now_ns);
                put_u32(&mut m, e + OPTIONS, CROWN_OPTIONS);
                put_f64(&mut m, e + WHEEL_Y, delta);
                put_u32(&mut m, e + WHEEL_TARGET, TARGET_CROWN);
                m
            }
            Self::WatchGesture { code } => {
                let mut m = message(&[GESTURE], now_ns);
                put_u32(&mut m, e + UNION, 0x46);
                put_u32(&mut m, e + UNION + 0x4, code);
                m
            }
            Self::Scroll { dx, dy, phase } => {
                let mut m = message(&[POINTER, WHEEL], now_ns);
                put_u32(&mut m, e + POINTER_TARGET, TARGET_MOUSE);
                let w = e + EVENT_SIZE;
                put_u32(&mut m, w + OPTIONS, phase.bits() << 24);
                put_f64(&mut m, w + WHEEL_X, dx);
                put_f64(&mut m, w + WHEEL_Y, dy);
                put_u32(&mut m, w + WHEEL_TARGET, TARGET_MOUSE);
                put_u32(&mut m, w + WHEEL_PHASE, phase.bits());
                m
            }
            Self::CreateMouse => service(5, TARGET_MOUSE, false),
            Self::CreateCarPlay => service(7, TARGET_CARPLAY, true),
            Self::RemoveCarPlay => service(8, TARGET_CARPLAY, false),
        }
    }
}

/// The hand, then its fingers.
fn touch(points: &[(f64, f64)], target: u32, phase: Phase, edge: Option<ScreenEdge>, pencil: bool, now_ns: u64) -> Vec<u8> {
    let points = &points[..points.len().min(MAX_FINGERS)];
    let mut m = message(&vec![TOUCH; 1 + points.len()], now_ns);
    let (mask, held) = match phase {
        Phase::Down => (3, true),
        Phase::Move => (4, true),
        Phase::Up => (3, false),
    };
    let mask = mask | edge.map_or(0, edge_bits);
    for (i, &at) in points.first().into_iter().chain(points).enumerate() {
        let event = contact(&mut m, i, at, mask, held, target);
        put_u32(event, SCREEN, 1);
        put_u32(event, TRANSDUCER, if pencil && i > 0 { STYLUS } else { FINGER });
        let (first, second) = if i == 0 { (HAND, 1) } else { (i as u32, i as u32 + 1) };
        put_u32(event, FIRST, first);
        put_u32(event, SECOND, second);
        if i > 0 {
            put_f64(event, ANGLE, UPRIGHT);
            SHAPE.iter().for_each(|&(offset, v)| put_f64(event, offset, v));
        }
    }
    m
}

/// The hand and finger on the Siri Remote. SimulatorKit builds only the moved contact; the masks of
/// one that begins or ends are the ones the tvOS focus engine takes a swipe from.
fn remote_touch(at: (f64, f64), phase: Phase, now_ns: u64) -> Vec<u8> {
    let mut m = message(&[TOUCH, TOUCH], now_ns);
    let (masks, held) = match phase {
        Phase::Down => ([0x23, 3], true),
        Phase::Move => ([4, 4], true),
        Phase::Up => ([0x21, 1], false),
    };
    for (i, mask) in masks.into_iter().enumerate() {
        let event = contact(&mut m, i, at, mask, held, TARGET_REMOTE_TOUCH);
        put_u32(event, OPTIONS, 1);
        let (first, second, transducer) = if i == 0 { (HAND, 1, REMOTE_HAND) } else { (2, 2, FINGER) };
        put_u32(event, FIRST, first);
        put_u32(event, SECOND, second);
        put_u32(event, TRANSDUCER, transducer);
        if i > 0 {
            put_f64(event, ANGLE, UPRIGHT);
        }
    }
    m
}

/// Writes what every touch event has into the message's event `i`, which it returns.
fn contact(m: &mut [u8], i: usize, (x, y): (f64, f64), mask: u32, held: bool, target: u32) -> &mut [u8] {
    let start = HEADER_SIZE + i * EVENT_SIZE;
    let event = &mut m[start..start + EVENT_SIZE];
    put_u32(event, MASK, mask);
    put_f64(event, X, x.clamp(0.0, 1.0));
    put_f64(event, Y, y.clamp(0.0, 1.0));
    put_u32(event, RANGE, u32::from(held));
    put_u32(event, TOUCHING, u32::from(held));
    put_u32(event, TOUCH_TARGET, target);
    event[TOUCH_FLAGS] = 0xff;
    event
}

/// The bits an edge adds to a touch's mask, which the guest reads its system gestures from.
fn edge_bits(edge: ScreenEdge) -> u32 {
    match edge {
        ScreenEdge::Top => 0x0204_0000,
        ScreenEdge::Left => 0x0804_0000,
        ScreenEdge::Bottom => 0x0104_0000,
        ScreenEdge::Right => 0x0404_0000,
    }
}

/// A message about a service: unlike an input's, it has no timestamp.
fn service(kind: u32, target: u32, touches: bool) -> Vec<u8> {
    let mut m = stamped(&[SERVICE], 0, false);
    put_u32(&mut m, HEADER_SIZE + SERVICE_KIND, kind);
    put_u32(&mut m, HEADER_SIZE + SERVICE_TARGET, target);
    put_u32(&mut m, HEADER_SIZE + SERVICE_TOUCHES, u32::from(touches));
    m
}

/// The keyboard type a key message carries, for the Mac's own (`CGEventSourceGetKeyboardType`):
/// 0xcc, 0xcd or 0xce for an ANSI, ISO or JIS keyboard, which the Mac's types 31 to 193 are in
/// turn, and any other type as it is.
pub fn keyboard_type(mac: u32) -> u32 {
    if (31..=193).contains(&mac) { 0xcc + (mac - 1) % 3 } else { mac }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 0x1122_3344_5566_7788;

    fn f64_at(m: &[u8], at: usize) -> f64 {
        f64::from_le_bytes(m[at..at + 8].try_into().expect("8 bytes"))
    }

    /// A message's nonzero words as `offset:value`, a timestamp's as `T`.
    fn words(m: &[u8]) -> String {
        let word = |(i, w): (usize, &[u8])| {
            let v = u32::from_le_bytes(w.try_into().expect("4 bytes"));
            let at = i * 4;
            let stamp = at >= HEADER_SIZE && matches!((at - HEADER_SIZE) % EVENT_SIZE, 4 | 8);
            (v != 0).then(|| if stamp { format!("{at:x}:T") } else { format!("{at:x}:{v:x}") })
        };
        m.chunks(4).enumerate().filter_map(word).collect::<Vec<_>>().join(" ")
    }

    /// Each message as SimulatorKit's builder wrote it, in Xcode 26.6 and 27.2 alike (2026-12-25,
    /// one Mac): `sim-coresim`'s test compares with the installed Xcode's.
    #[test]
    fn messages_are_what_simulator_kit_builds() {
        let one = [(0.25, 0.5)];
        let two = [(0.25, 0.5), (0.75, 0.125)];
        let touch = |points, phase, edge| Message::Touch { points, target: TARGET_TOUCH, phase, edge, pencil: false };
        let cases = [
            (
                touch(&one[..], Phase::Down, None),
                "count=2 18:a0 1c:2 20:b 24:T 28:T 30:400002 34:1 38:3 40:3fd00000 48:3fe00000 64:1 68:1 6c:32 70:1 \
                 74:2 b0:1ff c0:b c4:T c8:T d0:1 d4:2 d8:3 e0:3fd00000 e8:3fe00000 100:40568000 104:1 108:1 10c:32 \
                 110:1 114:2 11c:3ff80000 124:3ff80000 130:66666666 134:40126666 138:66666666 13c:400e6666 150:1ff",
            ),
            (
                touch(&one[..], Phase::Move, None),
                "count=2 18:a0 1c:2 20:b 24:T 28:T 30:400002 34:1 38:4 40:3fd00000 48:3fe00000 64:1 68:1 6c:32 70:1 \
                 74:2 b0:1ff c0:b c4:T c8:T d0:1 d4:2 d8:4 e0:3fd00000 e8:3fe00000 100:40568000 104:1 108:1 10c:32 \
                 110:1 114:2 11c:3ff80000 124:3ff80000 130:66666666 134:40126666 138:66666666 13c:400e6666 150:1ff",
            ),
            (
                touch(&one[..], Phase::Up, None),
                "count=2 18:a0 1c:2 20:b 24:T 28:T 30:400002 34:1 38:3 40:3fd00000 48:3fe00000 6c:32 70:1 74:2 b0:1ff \
                 c0:b c4:T c8:T d0:1 d4:2 d8:3 e0:3fd00000 e8:3fe00000 100:40568000 10c:32 110:1 114:2 11c:3ff80000 \
                 124:3ff80000 130:66666666 134:40126666 138:66666666 13c:400e6666 150:1ff",
            ),
            (
                touch(&one[..], Phase::Down, Some(ScreenEdge::Top)),
                "count=2 18:a0 1c:2 20:b 24:T 28:T 30:400002 34:1 38:2040003 40:3fd00000 48:3fe00000 64:1 68:1 6c:32 \
                 70:1 74:2 b0:1ff c0:b c4:T c8:T d0:1 d4:2 d8:2040003 e0:3fd00000 e8:3fe00000 100:40568000 104:1 \
                 108:1 10c:32 110:1 114:2 11c:3ff80000 124:3ff80000 130:66666666 134:40126666 138:66666666 \
                 13c:400e6666 150:1ff",
            ),
            (
                touch(&one[..], Phase::Move, Some(ScreenEdge::Left)),
                "count=2 18:a0 1c:2 20:b 24:T 28:T 30:400002 34:1 38:8040004 40:3fd00000 48:3fe00000 64:1 68:1 6c:32 \
                 70:1 74:2 b0:1ff c0:b c4:T c8:T d0:1 d4:2 d8:8040004 e0:3fd00000 e8:3fe00000 100:40568000 104:1 \
                 108:1 10c:32 110:1 114:2 11c:3ff80000 124:3ff80000 130:66666666 134:40126666 138:66666666 \
                 13c:400e6666 150:1ff",
            ),
            (
                touch(&one[..], Phase::Up, Some(ScreenEdge::Bottom)),
                "count=2 18:a0 1c:2 20:b 24:T 28:T 30:400002 34:1 38:1040003 40:3fd00000 48:3fe00000 6c:32 70:1 74:2 \
                 b0:1ff c0:b c4:T c8:T d0:1 d4:2 d8:1040003 e0:3fd00000 e8:3fe00000 100:40568000 10c:32 110:1 114:2 \
                 11c:3ff80000 124:3ff80000 130:66666666 134:40126666 138:66666666 13c:400e6666 150:1ff",
            ),
            (
                touch(&one[..], Phase::Down, Some(ScreenEdge::Right)),
                "count=2 18:a0 1c:2 20:b 24:T 28:T 30:400002 34:1 38:4040003 40:3fd00000 48:3fe00000 64:1 68:1 6c:32 \
                 70:1 74:2 b0:1ff c0:b c4:T c8:T d0:1 d4:2 d8:4040003 e0:3fd00000 e8:3fe00000 100:40568000 104:1 \
                 108:1 10c:32 110:1 114:2 11c:3ff80000 124:3ff80000 130:66666666 134:40126666 138:66666666 \
                 13c:400e6666 150:1ff",
            ),
            (
                touch(&two[..], Phase::Down, None),
                "count=3 18:a0 1c:3 20:b 24:T 28:T 30:400002 34:1 38:3 40:3fd00000 48:3fe00000 64:1 68:1 6c:32 70:1 \
                 74:2 b0:1ff c0:b c4:T c8:T d0:1 d4:2 d8:3 e0:3fd00000 e8:3fe00000 100:40568000 104:1 108:1 10c:32 \
                 110:1 114:2 11c:3ff80000 124:3ff80000 130:66666666 134:40126666 138:66666666 13c:400e6666 150:1ff \
                 160:b 164:T 168:T 170:2 174:3 178:3 180:3fe80000 188:3fc00000 1a0:40568000 1a4:1 1a8:1 1ac:32 1b0:1 \
                 1b4:2 1bc:3ff80000 1c4:3ff80000 1d0:66666666 1d4:40126666 1d8:66666666 1dc:400e6666 1f0:1ff",
            ),
            (
                touch(&two[..], Phase::Up, None),
                "count=3 18:a0 1c:3 20:b 24:T 28:T 30:400002 34:1 38:3 40:3fd00000 48:3fe00000 6c:32 70:1 74:2 b0:1ff \
                 c0:b c4:T c8:T d0:1 d4:2 d8:3 e0:3fd00000 e8:3fe00000 100:40568000 10c:32 110:1 114:2 11c:3ff80000 \
                 124:3ff80000 130:66666666 134:40126666 138:66666666 13c:400e6666 150:1ff 160:b 164:T 168:T 170:2 \
                 174:3 178:3 180:3fe80000 188:3fc00000 1a0:40568000 1ac:32 1b0:1 1b4:2 1bc:3ff80000 1c4:3ff80000 \
                 1d0:66666666 1d4:40126666 1d8:66666666 1dc:400e6666 1f0:1ff",
            ),
            (
                Message::RemoteTouch { point: one[0], phase: Phase::Move },
                "count=2 18:a0 1c:2 20:b 24:T 28:T 2c:1 30:400002 34:1 38:4 40:3fd00000 48:3fe00000 64:1 68:1 6c:16 \
                 74:3 b0:1ff c0:b c4:T c8:T cc:1 d0:2 d4:2 d8:4 e0:3fd00000 e8:3fe00000 100:40568000 104:1 108:1 \
                 10c:16 114:2 150:1ff",
            ),
            (Message::Button { source: 0, value: 1, target: 0x33 }, "count=1 18:a0 1c:1 20:2 24:T 28:T 34:1 38:33 b0:100"),
            (Message::Button { source: 1, value: 2, target: 0x33 }, "count=1 18:a0 1c:1 20:2 24:T 28:T 30:1 34:2 38:33 b0:100"),
            (
                Message::Key { usage: 4, direction: Direction::Down, keyboard: 0xcc },
                "count=1 18:a0 1c:1 20:2 24:T 28:T 30:2710 34:1 38:64 3c:4 40:cc b0:100",
            ),
            (
                Message::Key { usage: 4, direction: Direction::Up, keyboard: 0xcc },
                "count=1 18:a0 1c:1 20:2 24:T 28:T 30:2710 34:2 38:64 3c:4 40:cc b0:100",
            ),
            (Message::Crown { delta: 2.5 }, "count=1 18:a0 1c:1 20:6 24:T 28:T 2c:10 40:40040000 4c:34 b0:100"),
            (Message::WatchGesture { code: 1 }, "count=1 18:a0 1c:1 20:1 24:T 28:T 30:46 34:1 b0:100"),
            (
                Message::Scroll { dx: 3.0, dy: -7.0, phase: WheelPhase::Changed },
                "count=2 18:a0 1c:2 20:11 24:T 28:T 4c:36 b0:100 c0:6 c4:T c8:T cc:2000000 d8:40080000 e0:c01c0000 \
                 ec:36 f4:2 150:100",
            ),
            (Message::CreateMouse, "count=1 18:a0 1c:1 20:7fff0001 30:5 40:36"),
            (Message::CreateCarPlay, "count=1 18:a0 1c:1 20:7fff0001 30:7 40:1 44:1"),
            (Message::RemoveCarPlay, "count=1 18:a0 1c:1 20:7fff0001 30:8 40:1"),
        ];
        for (message, built) in cases {
            assert_eq!(words(&message.bytes(NOW)), built, "{message:?}");
        }
    }

    #[test]
    fn a_message_is_as_long_as_its_header_says() {
        let m = Message::CreateMouse.bytes(NOW);
        assert_eq!(message_len(&m[..HEADER_SIZE]), Some(0xc0), "the header alone tells");
        assert_eq!(message_len(&m[..0x1c]), None, "shorter than a header");
        let mut stride = m.clone();
        put_u32(&mut stride, 0x18, 0xb0);
        assert_eq!(message_len(&stride), None);
    }

    #[test]
    fn up_to_five_fingers_have_their_own_place_index_and_identity() {
        let points = [(0.1, 0.1), (0.2, 0.2), (0.8, 0.25), (1.5, -1.0), (0.5, 0.5), (0.6, 0.6)];
        let m = Message::Touch { points: &points, target: 1, phase: Phase::Down, edge: None, pencil: false }.bytes(NOW);
        assert_eq!((m.len(), m[0x1c]), (0x20 + 6 * 0xa0, 6), "the hand and five fingers");
        for (i, (x, y)) in [(0.1, 0.1), (0.2, 0.2), (0.8, 0.25), (1.0, 0.0), (0.5, 0.5)].into_iter().enumerate() {
            let e = 0xc0 + i * 0xa0;
            assert_eq!((get_u32(&m, e + 0x10), get_u32(&m, e + 0x14)), (Some(i as u32 + 1), Some(i as u32 + 2)));
            assert_eq!((f64_at(&m, e + 0x1c), f64_at(&m, e + 0x24)), (x, y), "clamped to the screen");
        }
        let none = Message::Touch { points: &[], target: 1, phase: Phase::Down, edge: None, pencil: false }.bytes(NOW);
        assert_eq!(none.len(), 0xc0, "a hand alone");
    }

    #[test]
    fn a_pencil_is_a_touch_whose_finger_is_a_stylus() {
        let [finger, pen] = [false, true].map(|pencil| {
            Message::Touch { points: &[(0.5, 0.5)], target: TARGET_TOUCH, phase: Phase::Down, edge: None, pencil }.bytes(NOW)
        });
        let differ: Vec<usize> = (0..pen.len()).filter(|&i| pen[i] != finger[i]).collect();
        assert_eq!(differ, [0x114], "the finger's transducer, not the hand's");
        assert_eq!((get_u32(&finger, 0x114), get_u32(&pen, 0x114)), (Some(2), Some(0)));
    }

    #[test]
    fn a_remote_touch_begins_and_ends() {
        let fields = |phase| {
            let m = Message::RemoteTouch { point: (0.5, 0.5), phase }.bytes(NOW);
            [0x38, 0xd8, 0x64, 0x68, 0x104, 0x108].map(|o| get_u32(&m, o).expect("in the message"))
        };
        assert_eq!(fields(Phase::Down), [0x23, 3, 1, 1, 1, 1]);
        assert_eq!(fields(Phase::Move), [4, 4, 1, 1, 1, 1]);
        assert_eq!(fields(Phase::Up), [0x21, 1, 0, 0, 0, 0]);
    }

    #[test]
    fn a_key_says_which_kind_of_keyboard_it_came_from() {
        // 40, 41 and 42 are Apple's ANSI, ISO and JIS; 91, 92 and 93 a MacBook's.
        assert_eq!([40, 41, 42, 91, 92, 93].map(keyboard_type), [0xcc, 0xcd, 0xce, 0xcc, 0xcd, 0xce]);
        assert_eq!([31, 193].map(keyboard_type), [0xcc, 0xcc]);
        assert_eq!([0, 30, 194, 204].map(keyboard_type), [0, 30, 194, 204], "no other type is changed");
    }

    #[test]
    fn motion_is_one_pointer_event() {
        let m = pointer_motion(12.5, -3.0, 1, 0x36, 0x0102_0304_0506_0708);
        assert_eq!(m.len(), 0xc0);
        assert_eq!((get_u32(&m, 0x18), m[0x1c], get_u32(&m, 0x20)), (Some(0xa0), 1, Some(0x11)));
        assert_eq!(&m[0x24..0x2c], &0x0102_0304_0506_0708u64.to_le_bytes());
        assert_eq!(m[0xb1] & 1, 1, "timestamp in nanoseconds");
        assert_eq!((f64_at(&m, 0x30), f64_at(&m, 0x38), f64_at(&m, 0x40)), (12.5, -3.0, 0.0));
        assert_eq!((get_u32(&m, 0x48), get_u32(&m, 0x4c)), (Some(1), Some(0x36)));
    }

    #[test]
    fn a_click_is_a_pointer_event_with_a_button_child() {
        let m = pointer_button(PointerButton::Secondary, true, 2, 0x36, 7);
        assert_eq!((m.len(), m[0x1c]), (0x160, 2));
        assert_eq!((get_u32(&m, 0x20), get_u32(&m, 0x48), get_u32(&m, 0x4c)), (Some(0x11), Some(2), Some(0x36)));
        assert_eq!(get_u32(&m, 0xc0), Some(0x7a41));
        assert_eq!(
            [0xd0, 0xd4, 0xd8, 0xdc].map(|o| get_u32(&m, o)),
            [Some(2), Some(2), Some(1), Some(0x36)],
            "mask, number, pressed, target"
        );
        assert_eq!(m[0x151] & 1, 1);
        let up = pointer_button(PointerButton::Primary, false, 0, 0x36, 7);
        assert_eq!([0xd0, 0xd4, 0xd8].map(|o| get_u32(&up, o)), [Some(0), Some(1), Some(0)]);
    }

    #[test]
    fn buttons_parse() {
        assert_eq!(PointerButton::parse("right"), Some(PointerButton::Secondary));
        assert_eq!(PointerButton::parse("primary").map(PointerButton::mask), Some(1));
        assert_eq!(PointerButton::parse("middle"), None);
    }
}
