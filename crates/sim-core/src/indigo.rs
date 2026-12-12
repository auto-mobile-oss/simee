//! The simulator HID channel's messages (Indigo), where simee writes or changes one itself because
//! SimulatorKit has no builder that makes it: the iPad pointer's motion and buttons, and an Apple
//! Pencil contact. Layouts are SimulatorKit's (Xcode 26.6 and 27.x) and the guest's
//! `SimulatorHID.framework`, which turns each event into an `IOHIDEvent`; every patch checks the
//! fields around it first and changes nothing in a message it doesn't recognize. The module also
//! builds the other messages SimulatorKit's builders make (touch, button, keyboard, scroll) from the
//! layout idb publishes, and [`read`] gives their fields back; `sim-coresim` doesn't use them yet.
//!
//! A message is a 0x20-byte header, then `count` events of [`EVENT_SIZE`] bytes each. An event is
//! its type, a timestamp, and a union of per-type fields from offset 0x10.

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
/// A message that creates or removes a HID service in the guest.
const SERVICE: u32 = 0x7fff_0001;

/// Within an event: its union of per-type fields.
pub(crate) const UNION: usize = 0x10;
/// Within an event: the timestamp, and the flag byte whose low bit says it is in nanoseconds
/// (the guest converts it to its own clock; SimulatorKit's builders always set it).
const TIMESTAMP: usize = 0x4;
const FLAGS: usize = 0x91;
/// Within a service message's event: the target id that the service's events are sent to.
const SERVICE_TARGET: usize = 0x20;
/// Within a touch event: the transducer type (`IOHIDDigitizerTransducerType`), which the guest sets
/// on the finger event it creates.
const TRANSDUCER: usize = 0x54;
const FINGER: u32 = 2;
const STYLUS: u32 = 0;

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

/// The target id a service-creating message (`IndigoHIDMessageToCreateMouseService`'s) gives its
/// service, when the message has the layout this module writes; else `None`.
pub fn service_target(m: &[u8]) -> Option<u32> {
    let known = m.len() >= HEADER_SIZE + EVENT_SIZE
        && get_u32(m, STRIDE_OFFSET) == Some(EVENT_SIZE as u32)
        && m[COUNT_OFFSET] == 1
        && get_u32(m, HEADER_SIZE) == Some(SERVICE);
    known.then(|| get_u32(m, HEADER_SIZE + SERVICE_TARGET)).flatten().filter(|t| *t != 0)
}

/// Makes a one-finger touch message (`IndigoHIDMessageForMouseNSEvent`'s: a hand event and its
/// finger) an Apple Pencil's: the finger's transducer becomes a stylus, which UIKit reports as a
/// `UITouch` of type `.pencil`. `false`, leaving it unchanged, for a message it doesn't recognize.
pub fn make_pencil(m: &mut [u8]) -> bool {
    let child = HEADER_SIZE + EVENT_SIZE;
    let known = m.len() >= HEADER_SIZE + 2 * EVENT_SIZE
        && get_u32(m, STRIDE_OFFSET) == Some(EVENT_SIZE as u32)
        && m[COUNT_OFFSET] == 2
        && get_u32(m, HEADER_SIZE) == Some(TOUCH)
        && get_u32(m, child) == Some(TOUCH)
        && get_u32(m, child + TRANSDUCER) == Some(FINGER);
    if known {
        put_u32(m, child + TRANSDUCER, STYLUS);
    }
    known
}

/// The most fingers one touch message carries ([`add_fingers`]): the hand and five fingers.
pub const MAX_FINGERS: usize = crate::multitouch::MULTI_TOUCH_MAX_FINGERS as usize;
/// Within a finger's union: its index and identity (1, 2… and 2, 3… in the builder's messages),
/// and its normalized position.
const FINGER_INDEX: usize = UNION;
const FINGER_IDENTITY: usize = UNION + 0x4;
const FINGER_X: usize = UNION + 0xc;
const FINGER_Y: usize = UNION + 0x14;

/// Turns a two-finger touch message (`IndigoHIDMessageForMouseNSEvent`'s with a second point: a
/// hand event and two finger events) into one of `2 + extra.len()` fingers, up to
/// [`MAX_FINGERS`]: each extra finger is a copy of the second, with the next index and identity
/// and its own normalized `(x, y)`, so it shares the phase and flags the builder gave the second.
/// `None` for a message it doesn't recognize or too many fingers.
pub fn add_fingers(m: &[u8], extra: &[(f64, f64)]) -> Option<Vec<u8>> {
    let event = |i: usize| HEADER_SIZE + i * EVENT_SIZE;
    let known = m.len() >= event(3)
        && get_u32(m, STRIDE_OFFSET) == Some(EVENT_SIZE as u32)
        && m[COUNT_OFFSET] == 3
        && (0..3).all(|i| get_u32(m, event(i)) == Some(TOUCH))
        && (1..3).all(|i| {
            get_u32(m, event(i) + FINGER_INDEX) == Some(i as u32)
                && get_u32(m, event(i) + FINGER_IDENTITY) == Some(i as u32 + 1)
                && get_u32(m, event(i) + TRANSDUCER) == Some(FINGER)
        });
    if !known || 2 + extra.len() > MAX_FINGERS {
        return None;
    }
    let mut out = m[..event(3)].to_vec();
    let second = m[event(2)..event(3)].to_vec();
    for (k, &(x, y)) in extra.iter().enumerate() {
        let at = out.len();
        out.extend_from_slice(&second);
        let index = 3 + k as u32;
        put_u32(&mut out, at + FINGER_INDEX, index);
        put_u32(&mut out, at + FINGER_IDENTITY, index + 1);
        put_f64(&mut out, at + FINGER_X, x.clamp(0.0, 1.0));
        put_f64(&mut out, at + FINGER_Y, y.clamp(0.0, 1.0));
    }
    out[COUNT_OFFSET] = (3 + extra.len()) as u8;
    Some(out)
}

// Builders for the messages SimulatorKit's `IndigoHIDMessageFor*` functions make, from the layout
// idb publishes in `Indigo.h` (MIT, facebook/idb, `PrivateHeaders/SimulatorApp/Indigo.h`): a pure
// construction that needs no `dlsym`'d function and so can't be broken by one changing its
// arguments (#2745). Offsets below are the header's, relative to an event's start (the header
// writes them as `0x20 + 0x10 + n`, from the message's). Fields the header hasn't named stay
// zero: `field3` at 0x0c of every event, a touch's `field6`..`field8` and `field11`..`field18`, the trailing word a touch type encoding
// ends in, and a button's `field5`. Nothing here is byte-compared against SimulatorKit's own
// output yet (that needs a Mac and runs from #2745); the tests pin the layout and the patchers.

/// Event kinds beyond the ones above: `IndigoPayload.eventKind`, what the guest dispatches on.
const BUTTON: u32 = 2;
/// The kind the guest's accepted set (1, 2, 6, 11, 17) leaves for a wheel after button (2), touch
/// (11) and pointer (17); the header gives the wheel's fields but not its kind, so this one is
/// inferred and unmeasured.
const WHEEL: u32 = 6;

/// Within a touch event: the first two words (the hand's are 0x40_0002 and 1; a finger's are its
/// index and identity, [`FINGER_INDEX`]), the digitizer event mask, the contact's range and touch
/// bits.
const HAND_WORD: u32 = 0x40_0002;
const EVENT_MASK: usize = UNION + 0x8;
const RANGE: usize = 0x44;
const TOUCH_BIT: usize = 0x48;
/// `IOHIDDigitizerEventMask`: range, touch, position.
const MASK_CONTACT: u32 = 0x3;
const MASK_POSITION: u32 = 0x4;
/// The bits an edge adds to the mask (`IndigoHIDMessageForMouseNSEvent`'s table).
const EDGE_BITS: u32 = 0x0f04_0000;

/// Within a button event: source, direction, target, key code, usage page.
const BUTTON_SOURCE: usize = UNION;
const BUTTON_DIRECTION: usize = UNION + 0x4;
const BUTTON_TARGET: usize = UNION + 0x8;
const BUTTON_CODE: usize = UNION + 0xc;
const BUTTON_PAGE: usize = UNION + 0x14;
/// A button event's source for a keyboard key, and for a HID usage that has no source of its own;
/// their targets (the keyboard, and the digitizer service, the only one that acts on a usage).
const SOURCE_KEYBOARD: u32 = 0x2710;
const SOURCE_ARBITRARY: u32 = 0x2711;
const TARGET_KEYBOARD: u32 = 0x64;
const TARGET_DIGITIZER: u32 = 0x32;
/// Button directions (`NSEventTypeKeyDown` and `KeyUp` less 10).
const DOWN: u32 = 1;
const UP: u32 = 2;

/// A wheel event's fields: a leading word, the x, y and z deltas, a trailing word.
const WHEEL_DX: usize = UNION + 0x4;
const WHEEL_DY: usize = UNION + 0xc;
const WHEEL_DZ: usize = UNION + 0x14;

/// Where a digitizer contact is in its life.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Down,
    Move,
    Up,
}

/// The edge a contact starts at, which the guest reads its system gestures from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edge {
    Top,
    Left,
    Bottom,
    Right,
}

impl Edge {
    fn bits(self) -> u32 {
        match self {
            Self::Top => 0x0204_0000,
            Self::Left => 0x0804_0000,
            Self::Bottom => 0x0104_0000,
            Self::Right => 0x0404_0000,
        }
    }
}

/// A contact of a touch message read back ([`read`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Contact {
    pub x: f64,
    pub y: f64,
}

/// What a message built here says, read back from its bytes.
#[derive(Clone, Debug, PartialEq)]
pub enum Read {
    /// Fingers (or a stylus when `stylus`), one contact each, in a phase, from an edge.
    Touch {
        contacts: Vec<Contact>,
        phase: Phase,
        edge: Option<Edge>,
        stylus: bool,
    },
    /// A button press or release: its source, target, key code, usage page.
    Button {
        source: u32,
        target: u32,
        code: u32,
        page: u32,
        pressed: bool,
    },
    /// The pointer moving, with the buttons held, to a service.
    Pointer {
        dx: f64,
        dy: f64,
        buttons: u32,
        target: u32,
    },
    /// A pointer button change: the mask after it, the button, whether pressed, the service.
    PointerButton {
        buttons: u32,
        number: u32,
        pressed: bool,
        target: u32,
    },
    Wheel {
        dx: f64,
        dy: f64,
        dz: f64,
    },
}

/// A message of one or more fingers or a stylus at `points` (each normalized to 0..=1, the top
/// left being 0, 0), in `phase`: the hand event, then one finger event per point, the shape
/// `IndigoHIDMessageForMouseNSEvent` builds for one point (two events) and two (three). `None`
/// for no point or more than [`MAX_FINGERS`].
pub fn digitizer(points: &[(f64, f64)], phase: Phase, edge: Option<Edge>, now_ns: u64) -> Option<Vec<u8>> {
    if points.is_empty() || points.len() > MAX_FINGERS {
        return None;
    }
    let mut m = message(&vec![TOUCH; 1 + points.len()], now_ns);
    let contact = |m: &mut [u8], event: usize, (x, y): (f64, f64), first: u32, second: u32| {
        let e = HEADER_SIZE + event * EVENT_SIZE;
        put_u32(m, e + FINGER_INDEX, first);
        put_u32(m, e + FINGER_IDENTITY, second);
        let (mask, held) = match phase {
            Phase::Down => (MASK_CONTACT, 1),
            Phase::Move => (MASK_POSITION, 1),
            Phase::Up => (MASK_CONTACT, 0),
        };
        put_u32(m, e + EVENT_MASK, mask | edge.map_or(0, Edge::bits));
        put_f64(m, e + FINGER_X, x.clamp(0.0, 1.0));
        put_f64(m, e + FINGER_Y, y.clamp(0.0, 1.0));
        put_u32(m, e + RANGE, held);
        put_u32(m, e + TOUCH_BIT, held);
        put_u32(m, e + TRANSDUCER, FINGER);
    };
    contact(&mut m, 0, points[0], HAND_WORD, 1);
    for (i, &p) in points.iter().enumerate() {
        contact(&mut m, 1 + i, p, i as u32 + 1, i as u32 + 2);
    }
    Some(m)
}

/// An Apple Pencil contact at `point`: a one-finger touch whose finger [`make_pencil`] made a
/// stylus.
pub fn pencil(point: (f64, f64), phase: Phase, edge: Option<Edge>, now_ns: u64) -> Vec<u8> {
    let mut m = digitizer(&[point], phase, edge, now_ns).expect("one point");
    let made = make_pencil(&mut m);
    debug_assert!(made, "the touch this module builds is one make_pencil knows");
    m
}

/// A button event: `source` pressed or released, sent to `target` (`IndigoHIDMessageForButton`).
pub fn button(source: u32, target: u32, pressed: bool, now_ns: u64) -> Vec<u8> {
    let mut m = message(&[BUTTON], now_ns);
    put_u32(&mut m, HEADER_SIZE + BUTTON_SOURCE, source);
    put_u32(&mut m, HEADER_SIZE + BUTTON_DIRECTION, if pressed { DOWN } else { UP });
    put_u32(&mut m, HEADER_SIZE + BUTTON_TARGET, target);
    m
}

/// A hardware button (home, lock, Siri, side, Apple Pay) of an iOS device pressed or released
/// (the legacy way: `Button::apple_press`'s source and the hardware target), or `None` for a
/// button no Apple device presses so. Siri's press crashes some runtimes
/// ([`crate::hid::apple_legacy_refusal`]); that is the caller's to refuse.
pub fn hardware_button(button: crate::hid::Button, pressed: bool, now_ns: u64) -> Option<Vec<u8>> {
    let press = button.apple_press(None)?;
    let direction = if pressed { crate::hid::Direction::Down } else { crate::hid::Direction::Up };
    let mut m = self::button(press.source, press.target, true, now_ns);
    put_u32(&mut m, HEADER_SIZE + BUTTON_DIRECTION, press.value(direction));
    Some(m)
}

/// A key (a HID keyboard-page usage, [`crate::hid::keystroke`]'s) pressed or released
/// (`IndigoHIDMessageForKeyboardArbitrary`): a button event from the keyboard source.
pub fn keyboard(usage: u32, pressed: bool, now_ns: u64) -> Vec<u8> {
    let mut m = button(SOURCE_KEYBOARD, TARGET_KEYBOARD, pressed, now_ns);
    put_u32(&mut m, HEADER_SIZE + BUTTON_CODE, usage);
    m
}

/// Any HID usage on `page` (the Consumer page's volume and play/pause among them) pressed or
/// released (`IndigoHIDMessageForHIDArbitrary`), to the digitizer service, the only one that acts
/// on a usage.
pub fn hid_usage(page: u32, usage: u32, pressed: bool, now_ns: u64) -> Vec<u8> {
    let mut m = button(SOURCE_ARBITRARY, TARGET_DIGITIZER, pressed, now_ns);
    put_u32(&mut m, HEADER_SIZE + BUTTON_CODE, usage);
    put_u32(&mut m, HEADER_SIZE + BUTTON_PAGE, page);
    m
}

/// A scroll by `(dx, dy, dz)` points as a wheel event.
pub fn scroll(dx: f64, dy: f64, dz: f64, now_ns: u64) -> Vec<u8> {
    let mut m = message(&[WHEEL], now_ns);
    put_f64(&mut m, HEADER_SIZE + WHEEL_DX, dx);
    put_f64(&mut m, HEADER_SIZE + WHEEL_DY, dy);
    put_f64(&mut m, HEADER_SIZE + WHEEL_DZ, dz);
    m
}

fn get_f64(m: &[u8], at: usize) -> Option<f64> {
    m.get(at..at + 8).map(|b| f64::from_le_bytes(b.try_into().expect("8 bytes")))
}

/// What a message built by this module says, or `None` for one that isn't of this module's layouts
/// (another stride, a count that doesn't match its length, an unknown first event).
pub fn read(m: &[u8]) -> Option<Read> {
    if message_len(m)? != m.len() || m.len() < HEADER_SIZE + EVENT_SIZE {
        return None;
    }
    let at = |i: usize| HEADER_SIZE + i * EVENT_SIZE;
    let u = |off: usize| get_u32(m, at(0) + off);
    match u(0)? {
        TOUCH => {
            let fingers = usize::from(m[COUNT_OFFSET]).checked_sub(1).filter(|n| (1..=MAX_FINGERS).contains(n))?;
            let mask = get_u32(m, at(1) + EVENT_MASK)?;
            let phase = if mask & MASK_POSITION != 0 && mask & MASK_CONTACT == 0 {
                Phase::Move
            } else if get_u32(m, at(1) + TOUCH_BIT)? == 1 {
                Phase::Down
            } else {
                Phase::Up
            };
            let edge = [Edge::Top, Edge::Left, Edge::Bottom, Edge::Right].into_iter().find(|e| mask & EDGE_BITS == e.bits());
            let contacts = (1..=fingers)
                .map(|i| Some(Contact { x: get_f64(m, at(i) + FINGER_X)?, y: get_f64(m, at(i) + FINGER_Y)? }))
                .collect::<Option<Vec<_>>>()?;
            let stylus = get_u32(m, at(1) + TRANSDUCER)? == STYLUS;
            Some(Read::Touch { contacts, phase, edge, stylus })
        }
        BUTTON if m.len() == at(1) => Some(Read::Button {
            source: u(BUTTON_SOURCE)?,
            target: u(BUTTON_TARGET)?,
            code: u(BUTTON_CODE)?,
            page: u(BUTTON_PAGE)?,
            pressed: u(BUTTON_DIRECTION)? == DOWN,
        }),
        POINTER if m.len() == at(1) => Some(Read::Pointer {
            dx: get_f64(m, at(0) + UNION)?,
            dy: get_f64(m, at(0) + UNION + 0x8)?,
            buttons: u(UNION + 0x18)?,
            target: u(UNION + 0x1c)?,
        }),
        POINTER if m.len() == at(2) && get_u32(m, at(1)) == Some(POINTER_BUTTON) => Some(Read::PointerButton {
            buttons: get_u32(m, at(1) + UNION)?,
            number: get_u32(m, at(1) + UNION + 0x4)?,
            pressed: get_u32(m, at(1) + UNION + 0x8)? == 1,
            target: get_u32(m, at(1) + UNION + 0xc)?,
        }),
        WHEEL if m.len() == at(1) => {
            Some(Read::Wheel { dx: get_f64(m, at(0) + WHEEL_DX)?, dy: get_f64(m, at(0) + WHEEL_DY)?, dz: get_f64(m, at(0) + WHEEL_DZ)? })
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f64_at(m: &[u8], at: usize) -> f64 {
        f64::from_le_bytes(m[at..at + 8].try_into().expect("8 bytes"))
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

    /// `IndigoHIDMessageToCreateMouseService`'s message as Xcode 26.6 and 27.2 build it.
    fn mouse_service() -> Vec<u8> {
        let mut m = vec![0; 0xc0];
        put_u32(&mut m, 0x18, 0xa0);
        m[0x1c] = 1;
        put_u32(&mut m, 0x20, 0x7fff_0001);
        put_u32(&mut m, 0x30, 5);
        put_u32(&mut m, 0x40, 0x36);
        m
    }

    #[test]
    fn the_service_target_is_read_only_from_a_known_layout() {
        assert_eq!(service_target(&mouse_service()), Some(0x36));
        let mut other = mouse_service();
        put_u32(&mut other, 0x20, 0xb);
        assert_eq!(service_target(&other), None, "not a service message");
        assert_eq!(service_target(&mouse_service()[..0x40]), None, "too short");
        let mut stride = mouse_service();
        put_u32(&mut stride, 0x18, 0xb0);
        assert_eq!(service_target(&stride), None, "another event size");
    }

    /// A one-finger touch as `IndigoHIDMessageForMouseNSEvent` builds it (the fields checked).
    fn touch() -> Vec<u8> {
        let mut m = vec![0; 0x160];
        put_u32(&mut m, 0x18, 0xa0);
        m[0x1c] = 2;
        for e in [0x20, 0xc0] {
            put_u32(&mut m, e, 0xb);
            put_u32(&mut m, e + 0x54, 2);
        }
        m
    }

    #[test]
    fn pencil_turns_the_finger_into_a_stylus() {
        let mut m = touch();
        assert!(make_pencil(&mut m));
        assert_eq!((get_u32(&m, 0x114), get_u32(&m, 0x74)), (Some(0), Some(2)), "the finger, not the hand");
        assert!(!make_pencil(&mut m), "already a stylus: not a message it knows");
        let mut two_fingers = touch();
        two_fingers[0x1c] = 3;
        assert!(!make_pencil(&mut two_fingers));
        assert_eq!(get_u32(&two_fingers, 0x114), Some(2), "left unchanged");
        assert!(!make_pencil(&mut touch()[..0x100].to_vec()));
    }

    /// A two-finger touch as `IndigoHIDMessageForMouseNSEvent` builds it (the fields checked).
    fn pair() -> Vec<u8> {
        let mut m = vec![0; 0x200];
        put_u32(&mut m, 0x18, 0xa0);
        m[0x1c] = 3;
        for (i, e) in [0x20, 0xc0, 0x160].into_iter().enumerate() {
            put_u32(&mut m, e, 0xb);
            put_u32(&mut m, e + 0x54, 2);
            if i > 0 {
                put_u32(&mut m, e + 0x10, i as u32);
                put_u32(&mut m, e + 0x14, i as u32 + 1);
                put_f64(&mut m, e + 0x1c, 0.3 * i as f64);
                put_f64(&mut m, e + 0x24, 0.5);
                m[e + 0x91] = 1;
            }
        }
        m
    }

    #[test]
    fn extra_fingers_follow_the_second_with_their_own_place() {
        let m = add_fingers(&pair(), &[(0.8, 0.25), (1.5, -1.0)]).expect("known layout");
        assert_eq!((m.len(), m[0x1c]), (0x20 + 5 * 0xa0, 5));
        assert_eq!(&m[0x20..0x200], &pair()[0x20..], "the builder's events unchanged");
        for (i, (x, y)) in [(3, (0.8, 0.25)), (4, (1.0, 0.0))] {
            let e = 0x20 + (i - 1) * 0xa0 + 0xa0;
            assert_eq!(get_u32(&m, e), Some(0xb));
            assert_eq!((get_u32(&m, e + 0x10), get_u32(&m, e + 0x14)), (Some(i as u32), Some(i as u32 + 1)), "index, identity");
            assert_eq!((f64_at(&m, e + 0x1c), f64_at(&m, e + 0x24)), (x, y), "clamped to the screen");
            assert_eq!((get_u32(&m, e + 0x54), m[e + 0x91]), (Some(2), 1), "a finger, stamped as the second");
        }
        assert_eq!(add_fingers(&pair(), &[]), Some(pair()));
    }

    #[test]
    fn fingers_are_added_only_to_a_known_pair() {
        assert_eq!(add_fingers(&pair(), &[(0.1, 0.1); 4]), None, "six fingers");
        assert_eq!(add_fingers(&touch(), &[(0.1, 0.1)]), None, "one finger");
        assert_eq!(add_fingers(&pair()[..0x1ff], &[(0.1, 0.1)]), None, "too short");
        let mut stylus = pair();
        put_u32(&mut stylus, 0x160 + 0x54, 0);
        assert_eq!(add_fingers(&stylus, &[(0.1, 0.1)]), None);
        let mut index = pair();
        put_u32(&mut index, 0x160 + 0x10, 7);
        assert_eq!(add_fingers(&index, &[(0.1, 0.1)]), None);
    }

    #[test]
    fn a_message_is_as_long_as_its_header_says() {
        assert_eq!(message_len(&touch()), Some(0x160));
        assert_eq!(message_len(&mouse_service()[..HEADER_SIZE]), Some(0xc0), "the header alone tells");
        assert_eq!(message_len(&touch()[..0x1c]), None, "shorter than a header");
        let mut stride = touch();
        put_u32(&mut stride, 0x18, 0xb0);
        assert_eq!(message_len(&stride), None);
    }

    const NOW: u64 = 0x1122_3344_5566_7788;

    /// A built message's header says its count and stride, and each event its kind and clock.
    fn check_shape(m: &[u8], kinds: &[u32]) {
        assert_eq!(m.len(), HEADER_SIZE + kinds.len() * EVENT_SIZE);
        assert_eq!((get_u32(m, 0x18), usize::from(m[0x1c])), (Some(0xa0), kinds.len()));
        assert_eq!(message_len(m), Some(m.len()));
        for (i, k) in kinds.iter().enumerate() {
            let e = HEADER_SIZE + i * EVENT_SIZE;
            assert_eq!(get_u32(m, e), Some(*k), "event {i}'s kind");
            assert_eq!(&m[e + 4..e + 12], &NOW.to_le_bytes());
            assert_eq!(m[e + 0x91] & 1, 1);
        }
    }

    #[test]
    fn a_touch_is_a_hand_and_a_finger_per_point() {
        let m = digitizer(&[(0.25, 0.75)], Phase::Down, None, NOW).expect("one finger");
        check_shape(&m, &[0xb, 0xb]);
        assert_eq!((get_u32(&m, 0x30), get_u32(&m, 0x34)), (Some(0x40_0002), Some(1)), "the hand");
        assert_eq!((get_u32(&m, 0xd0), get_u32(&m, 0xd4)), (Some(1), Some(2)), "the finger's index and identity");
        assert_eq!(get_u32(&m, 0xd8), Some(0x3), "range and touch");
        assert_eq!((f64_at(&m, 0xdc), f64_at(&m, 0xe4)), (0.25, 0.75));
        assert_eq!((get_u32(&m, 0x104), get_u32(&m, 0x108), get_u32(&m, 0x114)), (Some(1), Some(1), Some(2)));
        let two = digitizer(&[(0.1, 0.2), (0.3, 0.4)], Phase::Down, None, NOW).expect("two");
        check_shape(&two, &[0xb, 0xb, 0xb]);
        assert_eq!((get_u32(&two, 0x160 + 0x10), get_u32(&two, 0x160 + 0x14)), (Some(2), Some(3)));
        assert_eq!(digitizer(&[], Phase::Down, None, NOW), None);
        assert_eq!(digitizer(&[(0.0, 0.0); 6], Phase::Down, None, NOW), None);
        assert_eq!(digitizer(&[(0.0, 0.0); 5], Phase::Down, None, NOW).map(|m| m[0x1c]), Some(6));
    }

    #[test]
    fn touch_phases_set_the_mask_range_and_touch() {
        let phase = |p| digitizer(&[(0.5, 0.5)], p, None, NOW).expect("touch");
        let field = |m: &[u8]| [0xd8, 0x104, 0x108].map(|o| get_u32(m, o));
        assert_eq!(field(&phase(Phase::Down)), [Some(3), Some(1), Some(1)]);
        assert_eq!(field(&phase(Phase::Move)), [Some(4), Some(1), Some(1)]);
        assert_eq!(field(&phase(Phase::Up)), [Some(3), Some(0), Some(0)]);
        let edge = digitizer(&[(0.5, 1.0)], Phase::Down, Some(Edge::Bottom), NOW).expect("touch");
        assert_eq!(get_u32(&edge, 0xd8), Some(0x0104_0003), "bottom edge, swipe up");
        assert_eq!(get_u32(&edge, 0x38), Some(0x0104_0003));
    }

    #[test]
    fn points_are_clamped_to_the_screen() {
        let m = digitizer(&[(-1.0, 2.0)], Phase::Down, None, NOW).expect("touch");
        assert_eq!((f64_at(&m, 0xdc), f64_at(&m, 0xe4)), (0.0, 1.0));
    }

    #[test]
    fn the_patchers_accept_what_is_built() {
        let one = digitizer(&[(0.5, 0.5)], Phase::Down, None, NOW).expect("one");
        let mut pen = one.clone();
        assert!(make_pencil(&mut pen));
        assert_eq!(pen, pencil((0.5, 0.5), Phase::Down, None, NOW));
        let two = digitizer(&[(0.1, 0.2), (0.3, 0.4)], Phase::Move, None, NOW).expect("two");
        let five = add_fingers(&two, &[(0.5, 0.5), (0.6, 0.6), (0.7, 0.7)]).expect("five fingers");
        assert_eq!(five, digitizer(&[(0.1, 0.2), (0.3, 0.4), (0.5, 0.5), (0.6, 0.6), (0.7, 0.7)], Phase::Move, None, NOW).expect("five"));
        assert_eq!(service_target(&one), None, "a touch isn't a service message");
    }

    #[test]
    fn touches_read_back() {
        let points = [(0.1, 0.9), (0.4, 0.6), (0.7, 0.3)];
        for (phase, edge) in [(Phase::Down, None), (Phase::Move, None), (Phase::Up, Some(Edge::Left)), (Phase::Down, Some(Edge::Top))] {
            let m = digitizer(&points, phase, edge, NOW).expect("touch");
            let contacts = points.iter().map(|&(x, y)| Contact { x, y }).collect();
            assert_eq!(read(&m), Some(Read::Touch { contacts, phase, edge, stylus: false }));
        }
        let pen = pencil((0.2, 0.3), Phase::Move, Some(Edge::Right), NOW);
        assert_eq!(
            read(&pen),
            Some(Read::Touch { contacts: vec![Contact { x: 0.2, y: 0.3 }], phase: Phase::Move, edge: Some(Edge::Right), stylus: true })
        );
    }

    #[test]
    fn a_button_names_its_source_direction_and_target() {
        let m = button(0xbb8, 0x33, true, NOW);
        check_shape(&m, &[2]);
        assert_eq!(
            [0x30, 0x34, 0x38, 0x3c, 0x40, 0x44].map(|o| get_u32(&m, o)),
            [Some(0xbb8), Some(1), Some(0x33), Some(0), Some(0), Some(0)]
        );
        assert_eq!(get_u32(&button(0, 0x33, false, NOW), 0x34), Some(2));
        assert_eq!(read(&m), Some(Read::Button { source: 0xbb8, target: 0x33, code: 0, page: 0, pressed: true }));
    }

    #[test]
    fn hardware_buttons_use_the_sources_hid_names() {
        use crate::hid::Button;
        for (b, source) in
            [(Button::Home, 0), (Button::Lock, 1), (Button::Side, 0xbb8), (Button::Siri, 0x40_0002), (Button::ApplePay, 0x1f4)]
        {
            let down = hardware_button(b, true, NOW).expect("an iOS button");
            assert_eq!(read(&down), Some(Read::Button { source, target: 0x33, code: 0, page: 0, pressed: true }), "{b:?}");
            assert_eq!(get_u32(&hardware_button(b, false, NOW).expect("up"), 0x34), Some(2));
        }
        assert_eq!(hardware_button(Button::Back, true, NOW), None, "no iOS device has it");
    }

    #[test]
    fn keys_and_usages_are_buttons_from_their_own_sources() {
        let key = keyboard(0x04, true, NOW);
        check_shape(&key, &[2]);
        assert_eq!(read(&key), Some(Read::Button { source: 0x2710, target: 0x64, code: 4, page: 0, pressed: true }));
        let volume = hid_usage(0x0c, 0xe9, false, NOW);
        assert_eq!(read(&volume), Some(Read::Button { source: 0x2711, target: 0x32, code: 0xe9, page: 0x0c, pressed: false }));
        assert_eq!(get_u32(&volume, 0x44), Some(0x0c));
    }

    #[test]
    fn pointer_messages_read_back() {
        let motion = pointer_motion(1.5, -2.5, 3, 0x36, NOW);
        assert_eq!(read(&motion), Some(Read::Pointer { dx: 1.5, dy: -2.5, buttons: 3, target: 0x36 }));
        let click = pointer_button(PointerButton::Secondary, true, 2, 0x36, NOW);
        assert_eq!(read(&click), Some(Read::PointerButton { buttons: 2, number: 2, pressed: true, target: 0x36 }));
    }

    #[test]
    fn a_scroll_is_a_wheel_event() {
        let m = scroll(1.0, -40.0, 0.5, NOW);
        check_shape(&m, &[6]);
        assert_eq!((f64_at(&m, 0x34), f64_at(&m, 0x3c), f64_at(&m, 0x44)), (1.0, -40.0, 0.5));
        assert_eq!(read(&m), Some(Read::Wheel { dx: 1.0, dy: -40.0, dz: 0.5 }));
    }

    #[test]
    fn read_refuses_what_it_does_not_know() {
        let good = keyboard(4, true, NOW);
        assert_eq!(read(&good[..0x80]), None, "shorter than its header says");
        let mut stride = good.clone();
        put_u32(&mut stride, 0x18, 0xb0);
        assert_eq!(read(&stride), None);
        let mut kind = good.clone();
        put_u32(&mut kind, 0x20, 0x7fff_0001);
        assert_eq!(read(&kind), None, "a service message");
        let mut long = digitizer(&[(0.5, 0.5)], Phase::Down, None, NOW).expect("touch");
        long[0x1c] = 1;
        assert_eq!(read(&long), None, "count and length disagree");
        assert_eq!(read(&[]), None);
    }

    #[test]
    fn buttons_parse() {
        assert_eq!(PointerButton::parse("right"), Some(PointerButton::Secondary));
        assert_eq!(PointerButton::parse("primary").map(PointerButton::mask), Some(1));
        assert_eq!(PointerButton::parse("middle"), None);
    }
}
