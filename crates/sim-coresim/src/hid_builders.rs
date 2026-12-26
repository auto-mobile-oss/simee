//! SimulatorKit's own builders of the simulator's HID messages (`IndigoHIDMessageFor*`), beside
//! [`sim_core::indigo`], which writes the same bytes without them (#2745). They are C functions with
//! no published signature, so a new Xcode may change one without an error: simee calls them only
//! when `SIMEE_HID_BUILDERS=1` asks, and in this module's test, which compares each message with
//! the installed Xcode's.

use std::ffi::{CStr, c_void};
use std::ptr;

use sim_core::gesture::{Phase, ScreenEdge};
use sim_core::hid::Direction;
use sim_core::indigo::{self, Message, TARGET_MOUSE, TARGET_REMOTE_TOUCH};

use crate::error::{Error, Result};
use crate::rt::{CGPoint, Library};

/// A malloc'd message, which the caller frees.
type Raw = *mut c_void;
type MouseFn = unsafe extern "C" fn(*const CGPoint, *const CGPoint, u32, u64, u64, f64, f64) -> Raw;
type ButtonFn = unsafe extern "C" fn(u32, u32, u32) -> Raw;
type KeyboardFn = unsafe extern "C" fn(u32, u32) -> Raw;
type CrownFn = unsafe extern "C" fn(f64) -> Raw;
type GestureFn = unsafe extern "C" fn(u32) -> Raw;
type TrackpadFn = unsafe extern "C" fn(CGPoint, u32) -> Raw;
type CreateCarPlayFn = unsafe extern "C" fn(bool) -> Raw;
type ServiceFn = unsafe extern "C" fn() -> Raw;
type ScrollFn = unsafe extern "C" fn(*mut c_void, u32) -> Raw;
type CreateScrollFn = unsafe extern "C" fn(*const c_void, u64, f64, f64, f64, u32) -> *mut c_void;
type SetPhaseFn = unsafe extern "C" fn(*mut c_void, u16);

unsafe extern "C" {
    fn malloc_size(ptr: *const c_void) -> usize;
    #[link_name = "free"]
    fn libc_free(ptr: *mut c_void);
    fn mach_absolute_time() -> u64;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(object: *const c_void);
}

/// What a builder made of a message.
#[derive(Debug, PartialEq)]
pub(crate) enum Built {
    Message(Vec<u8>),
    /// Nothing: the touch builder drops a move within 16 ms of the process's last one.
    Dropped,
    /// SimulatorKit has no builder for it: an Apple Pencil, three or more fingers, and a finger
    /// that begins or ends on the Siri Remote.
    NoBuilder,
}

/// `message` as SimulatorKit's builder writes it, or [`Error::Unavailable`] when this Xcode has no
/// such builder.
pub(crate) fn build(kit: Library, message: &Message<'_>) -> Result<Built> {
    let raw = match *message {
        Message::Touch { points: [a, rest @ ..], target, phase, edge, pencil: false } if rest.len() < 2 => {
            // SAFETY: SimulatorKit's builder: (point, second point or null, target, NSEventType,
            // edge, width, height) -> a malloc'd message or null.
            let build = unsafe { std::mem::transmute::<Raw, MouseFn>(symbol(kit, c"IndigoHIDMessageForMouseNSEvent")?) };
            // NSEventType: left mouse down, up, dragged.
            let event = match phase {
                Phase::Down => 1,
                Phase::Up => 2,
                Phase::Move => 6,
            };
            let first = point(*a);
            let second = rest.first().map(|&b| point(b));
            let edge = u64::from(edge.map_or(0, ScreenEdge::apple_edge));
            // SAFETY: both points outlive the call, and the second may be null; a size of (1, 1)
            // makes the builder take them as normalized.
            let raw = unsafe { build(&first, second.as_ref().map_or(ptr::null(), ptr::from_ref), target, event, edge, 1.0, 1.0) };
            if raw.is_null() && phase == Phase::Move {
                return Ok(Built::Dropped);
            }
            raw
        }
        Message::Touch { .. } => return Ok(Built::NoBuilder),
        Message::RemoteTouch { point: at, phase: Phase::Move } => {
            // SAFETY: SimulatorKit's builder: (point, target) -> a malloc'd message or null.
            let build = unsafe { std::mem::transmute::<Raw, TrackpadFn>(symbol(kit, c"IndigoHIDMessageForTrackpadMoveEvent")?) };
            // SAFETY: plain arguments.
            unsafe { build(point(at), TARGET_REMOTE_TOUCH) }
        }
        Message::RemoteTouch { .. } => return Ok(Built::NoBuilder),
        Message::Button { source, value, target } => {
            // SAFETY: SimulatorKit's builder: (source, direction, target) -> a malloc'd message or null.
            let build = unsafe { std::mem::transmute::<Raw, ButtonFn>(symbol(kit, c"IndigoHIDMessageForButton")?) };
            // SAFETY: plain arguments.
            unsafe { build(source, value, target) }
        }
        // The builder asks for the keyboard's type itself.
        Message::Key { usage, direction, keyboard: _ } => {
            // SAFETY: SimulatorKit's builder: (usage, direction) -> a malloc'd message or null.
            let build = unsafe { std::mem::transmute::<Raw, KeyboardFn>(symbol(kit, c"IndigoHIDMessageForKeyboardArbitrary")?) };
            // SAFETY: plain arguments.
            unsafe { build(usage, if direction == Direction::Down { 1 } else { 2 }) }
        }
        Message::Crown { delta } => {
            // SAFETY: SimulatorKit's builder: (delta) -> a malloc'd message or null.
            let build = unsafe { std::mem::transmute::<Raw, CrownFn>(symbol(kit, c"IndigoHIDMessageForDigitalCrownEvent")?) };
            // SAFETY: a plain argument.
            unsafe { build(delta) }
        }
        Message::WatchGesture { code } => {
            // SAFETY: SimulatorKit's builder: (code) -> a malloc'd message or null.
            let build = unsafe { std::mem::transmute::<Raw, GestureFn>(symbol(kit, c"IndigoHIDMessageForWatchGesture")?) };
            // SAFETY: a plain argument.
            unsafe { build(code) }
        }
        Message::Scroll { dx, dy, phase } => scroll(kit, dx, dy, phase.bits() as u16)?,
        Message::CreateMouse => service(kit, c"IndigoHIDMessageToCreateMouseService")?,
        Message::CreateCarPlay => {
            // SAFETY: SimulatorKit's builder: (whether it takes touches) -> a malloc'd message or null.
            let build = unsafe { std::mem::transmute::<Raw, CreateCarPlayFn>(symbol(kit, c"IndigoHIDMessageToCreateCarPlayService")?) };
            // SAFETY: a plain argument.
            unsafe { build(true) }
        }
        Message::RemoveCarPlay => service(kit, c"IndigoHIDMessageToRemoveCarPlayService")?,
    };
    if raw.is_null() {
        return Err(Error::Service { op: "HID", message: "message builder returned nothing".into() });
    }
    let bytes = copied(raw);
    // SAFETY: the message is malloc'd and this function owns it; its bytes were copied.
    unsafe { libc_free(raw) };
    bytes.map(Built::Message).ok_or_else(|| Error::Unavailable("SimulatorKit builds a message this version doesn't know".into()))
}

fn symbol(kit: Library, name: &CStr) -> Result<Raw> {
    kit.symbol(name).map(|p| p.as_ptr())
}

fn point((x, y): (f64, f64)) -> CGPoint {
    CGPoint { x: x.clamp(0.0, 1.0), y: y.clamp(0.0, 1.0) }
}

/// A message about a service, from a builder that takes nothing.
fn service(kit: Library, name: &CStr) -> Result<Raw> {
    // SAFETY: SimulatorKit's builders of this kind: () -> a malloc'd message or null.
    let build = unsafe { std::mem::transmute::<Raw, ServiceFn>(symbol(kit, name)?) };
    // SAFETY: no arguments.
    Ok(unsafe { build() })
}

/// A scroll, which the builder makes from IOKit's own event.
fn scroll(kit: Library, dx: f64, dy: f64, phase: u16) -> Result<Raw> {
    let iokit = Library::open("/System/Library/Frameworks/IOKit.framework/IOKit")?;
    // SAFETY: SimulatorKit's builder: (IOHIDEventRef, target) -> a malloc'd message or null.
    let build = unsafe { std::mem::transmute::<Raw, ScrollFn>(symbol(kit, c"IndigoHIDMessageForScrollEventFromHIDEventRef")?) };
    // SAFETY: IOKit's SPI: (allocator or null, timestamp, x, y, z, options) -> an event or null.
    let create = unsafe { std::mem::transmute::<Raw, CreateScrollFn>(symbol(iokit, c"IOHIDEventCreateScrollEvent")?) };
    // SAFETY: IOKit's SPI: (event, phase bits).
    let set_phase = unsafe { std::mem::transmute::<Raw, SetPhaseFn>(symbol(iokit, c"IOHIDEventSetPhase")?) };
    // SAFETY: a null allocator is the default one; the clock call has no preconditions.
    let event = unsafe { create(ptr::null(), mach_absolute_time(), dx, dy, 0.0, 0) };
    if event.is_null() {
        return Err(Error::Service { op: "HID", message: "IOHIDEventCreateScrollEvent returned nothing".into() });
    }
    // SAFETY: `event` is a live event this function owns; the builder copies what it needs of it,
    // and the last call releases its one reference.
    unsafe {
        set_phase(event, phase);
        let raw = build(event, TARGET_MOUSE);
        CFRelease(event);
        Ok(raw)
    }
}

/// The bytes a builder wrote: the header and the events it counts, never the block's slack past
/// them (which malloc leaves uninitialized). `None` for a layout [`indigo::message_len`] doesn't
/// know.
fn copied(raw: Raw) -> Option<Vec<u8>> {
    // SAFETY: `raw` is a live malloc'd block; `malloc_size` reports its usable size.
    let size = unsafe { malloc_size(raw) };
    if size < indigo::HEADER_SIZE {
        return None;
    }
    // SAFETY: the block has at least that many bytes (checked), and the builders `calloc` the header
    // and its events together, so they are initialized. Nothing else holds the block.
    let header = unsafe { std::slice::from_raw_parts(raw.cast::<u8>(), indigo::HEADER_SIZE) };
    let len = indigo::message_len(header).filter(|&len| len <= size)?;
    // SAFETY: as above, for the header and the events it counts.
    Some(unsafe { std::slice::from_raw_parts(raw.cast::<u8>(), len) }.to_vec())
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use sim_core::indigo::{TARGET_CARPLAY, TARGET_TOUCH};
    use sim_core::scroll::WheelPhase;

    use super::*;

    /// The installed Xcode's SimulatorKit, or `None` on a Mac without one.
    fn kit() -> Option<Library> {
        let dir = crate::service::developer_dir().ok()?;
        sim_apple_tooling::xcode::simulator_kit_paths(&dir).iter().find_map(|path| Library::open(path).ok())
    }

    /// Fails when a new Xcode's builders write something else: then the simulators of that Xcode
    /// may read something else too, and `sim_core::indigo` needs a look.
    #[test]
    fn every_message_is_what_the_installed_simulator_kit_builds() {
        let Some(kit) = kit() else {
            println!("skipped: no Xcode with SimulatorKit");
            return;
        };
        let keyboard = crate::hid::keyboard_type();
        let points = [(0.25, 0.5), (0.8, 0.125)];
        let mut messages = vec![
            Message::Button { source: 0, value: 1, target: 0x33 },
            Message::Button { source: 0xbb8, value: 2, target: 0x33 },
            Message::Key { usage: 4, direction: Direction::Down, keyboard },
            Message::Key { usage: 0xe1, direction: Direction::Up, keyboard },
            Message::Crown { delta: -12.5 },
            Message::WatchGesture { code: 0 },
            Message::WatchGesture { code: 1 },
            Message::RemoteTouch { point: (0.3, 0.7), phase: Phase::Move },
            Message::CreateMouse,
            Message::CreateCarPlay,
            Message::RemoveCarPlay,
        ];
        for phase in [WheelPhase::MayBegin, WheelPhase::Began, WheelPhase::Changed, WheelPhase::Ended] {
            messages.push(Message::Scroll { dx: 1.5, dy: -20.0, phase });
        }
        let edges = [None, Some(ScreenEdge::Top), Some(ScreenEdge::Left), Some(ScreenEdge::Bottom), Some(ScreenEdge::Right)];
        for phase in [Phase::Down, Phase::Move, Phase::Up] {
            for edge in edges {
                messages.push(Message::Touch { points: &points[..1], target: TARGET_TOUCH, phase, edge, pencil: false });
            }
        }
        // Whole gestures: a second finger the builder's last message left down is one that moves.
        for target in [TARGET_TOUCH, TARGET_CARPLAY, sim_core::duo::digitizer_target(3)] {
            for phase in [Phase::Down, Phase::Move, Phase::Up] {
                messages.push(Message::Touch { points: &points, target, phase, edge: None, pencil: false });
            }
        }
        for message in messages {
            // The builder drops a move that comes too soon after the last.
            let built = std::iter::repeat_with(|| build(kit, &message))
                .take(50)
                .find(|built| {
                    let dropped = matches!(built, Ok(Built::Dropped));
                    if dropped {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    !dropped
                })
                .expect("a move that isn't dropped");
            let Ok(Built::Message(built)) = built else { panic!("{message:?}: {built:?}") };
            // Its own timestamp, which every event of a message shares.
            let stamp = u64::from_le_bytes(built[0x24..0x2c].try_into().expect("8 bytes"));
            assert_eq!(message.bytes(stamp), built, "{message:?}");
        }
    }

    #[test]
    fn what_has_no_builder_is_left_to_simee() {
        let Some(kit) = kit() else { return };
        let three = [(0.1, 0.1), (0.2, 0.2), (0.3, 0.3)];
        for message in [
            Message::Touch { points: &three, target: TARGET_TOUCH, phase: Phase::Down, edge: None, pencil: false },
            Message::Touch { points: &three[..1], target: TARGET_TOUCH, phase: Phase::Down, edge: None, pencil: true },
            Message::RemoteTouch { point: three[0], phase: Phase::Down },
        ] {
            assert_eq!(build(kit, &message).expect("asks no builder"), Built::NoBuilder, "{message:?}");
        }
    }
}
