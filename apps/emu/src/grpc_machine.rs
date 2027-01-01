//! The machine behind the gRPC service's unary methods (`grpc::Input`, `Frames` and `Run`): the
//! guest's virtio input devices, the display's frame store and the run state. Touch and key events
//! go to the devices the console's `event` and `text` commands use.
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use emu_proto::grpc::controller::{Failure, KeyCodeType, KeyEventType, KeyboardEvent, RunState, TouchEvent};
use emu_proto::grpc::status;
use emu_vmm::display::FrameStore;
use emu_vmm::virtio::input::{EV_KEY, InputEvent};
use sim_core::gesture::Phase;
use sim_core::hid::{dom_key, keystroke, linux_keycode};

use crate::grpc::{Frames, Input, RawFrame, Run};

const SHIFT: u16 = 42;

/// Injects into the current boot's input devices.
pub struct Devices {
    inputs: Arc<Mutex<Option<emu_vmm::Inputs>>>,
    /// The fingers down, by the identifier the client gave them.
    down: Mutex<BTreeMap<i32, (i32, i32)>>,
}

impl Devices {
    pub fn new(inputs: Arc<Mutex<Option<emu_vmm::Inputs>>>) -> Devices {
        Devices { inputs, down: Mutex::new(BTreeMap::new()) }
    }
}

fn unavailable() -> Failure {
    Failure::new(status::UNAVAILABLE, "the guest has no input devices yet")
}

/// The Linux keycodes (with shift held or not) one key event types: text, a named or single-character
/// `key`, or a `key_code` in Linux (evdev) or USB HID numbering.
pub fn keystrokes(e: &KeyboardEvent) -> Result<Vec<(u16, bool)>, Failure> {
    let unmapped = |what: String| Failure::new(status::UNIMPLEMENTED, format!("no keyboard key for {what}"));
    if !e.text.is_empty() {
        return e
            .text
            .chars()
            .map(|c| keystroke(c).and_then(|k| Some((linux_keycode(k.usage)?, k.shift))).ok_or_else(|| unmapped(format!("{c:?}"))))
            .collect();
    }
    if !e.key.is_empty() {
        let k = dom_key(&e.key).ok_or_else(|| unmapped(format!("key {:?}", e.key)))?;
        return Ok(vec![(linux_keycode(k.usage).ok_or_else(|| unmapped(format!("key {:?}", e.key)))?, k.shift)]);
    }
    let code = u32::try_from(e.key_code).map_err(|_| Failure::new(status::INVALID_ARGUMENT, "negative key_code"))?;
    match e.code_type {
        KeyCodeType::Evdev => {
            u16::try_from(code).map(|c| vec![(c, false)]).map_err(|_| Failure::new(status::INVALID_ARGUMENT, "key_code out of range"))
        }
        KeyCodeType::Usb => linux_keycode(code).map(|c| vec![(c, false)]).ok_or_else(|| unmapped(format!("USB usage {code:#x}"))),
        other => Err(Failure::new(
            status::UNIMPLEMENTED,
            format!("key codes of type {other:?} are not implemented; use evdev, usb, `key` or `text`"),
        )),
    }
}

/// The touches of one event, given the fingers `down` before it: `one` finger down (or moved) or lifted, or `several`.
pub fn fingers(
    down: &mut BTreeMap<i32, (i32, i32)>,
    event: &TouchEvent,
    one: impl Fn(i32, i32, bool),
    several: impl Fn(&[(i32, i32)], Phase),
) {
    for t in &event.touches {
        let before = down.len();
        if t.pressure > 0 {
            down.insert(t.identifier, (t.x, t.y));
        } else {
            down.remove(&t.identifier);
        }
        let points: Vec<(i32, i32)> = down.values().copied().collect();
        match (before, down.len()) {
            (0, 0) => {}
            (_, 0) => one(t.x, t.y, false),
            (0 | 1, 1) => one(t.x, t.y, true),
            (b, n) => several(
                &points,
                if b < n {
                    Phase::Down
                } else if b > n {
                    Phase::Up
                } else {
                    Phase::Move
                },
            ),
        }
    }
}

impl Input for Devices {
    fn touch(&self, event: &TouchEvent) -> Result<(), Failure> {
        let guard = self.inputs.lock().unwrap_or_else(|e| e.into_inner());
        let Some(touch) = guard.as_ref().ok_or_else(unavailable)?.touch.clone() else {
            return Err(Failure::new(status::FAILED_PRECONDITION, "this device has no touch screen"));
        };
        let mut down = self.down.lock().unwrap_or_else(|e| e.into_inner());
        fingers(&mut down, event, |x, y, on| touch.touch(x, y, on), |points, phase| touch.touches(points, phase));
        Ok(())
    }

    fn key(&self, event: &KeyboardEvent) -> Result<(), Failure> {
        let keys = keystrokes(event)?;
        let guard = self.inputs.lock().unwrap_or_else(|e| e.into_inner());
        let kb = &guard.as_ref().ok_or_else(unavailable)?.keyboard;
        let press = |code: u16, value: i32| kb.send(vec![InputEvent::new(EV_KEY, code, value), InputEvent::syn()]);
        for (code, shift) in keys {
            if shift {
                press(SHIFT, 1);
            }
            match event.event_type {
                KeyEventType::KeyDown => press(code, 1),
                KeyEventType::KeyUp => press(code, 0),
                KeyEventType::KeyPress => kb.tap_key(code),
                KeyEventType::Other(v) => return Err(Failure::new(status::INVALID_ARGUMENT, format!("unknown key event type {v}"))),
            }
            if shift {
                press(SHIFT, 0);
            }
        }
        Ok(())
    }
}

/// The display's frames, upright; none without host rendering.
pub struct Display(pub Option<Arc<FrameStore>>);

impl Frames for Display {
    fn latest(&self) -> Option<RawFrame> {
        self.0.as_ref()?.latest_upright(|c| RawFrame { width: c.width, height: c.height, rgba: c.rgba.clone() })
    }
}

/// The run state: the VMM runs from `run` until it stops and has no pause or reset control, so
/// RUNNING is the one state that can be set. `booted` is the guest's `bootcomplete` event.
pub struct Machine {
    pub booted: Arc<AtomicBool>,
}

impl Run for Machine {
    fn booted(&self) -> bool {
        self.booted.load(Ordering::Acquire)
    }

    fn set(&self, state: RunState) -> Result<(), Failure> {
        match state {
            RunState::Running => Ok(()),
            other => Err(Failure::new(
                status::UNIMPLEMENTED,
                format!("{other:?}: the VMM has no pause or reset control yet; only RUNNING is accepted"),
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(k: &str) -> KeyboardEvent {
        KeyboardEvent { key: k.into(), ..Default::default() }
    }

    #[test]
    fn key_events_map_to_linux_keycodes() {
        assert_eq!(keystrokes(&key("Enter")).expect("enter"), [(28, false)]);
        assert_eq!(keystrokes(&KeyboardEvent { text: "Hi".into(), ..Default::default() }).expect("text"), [(35, true), (23, false)]);
        let evdev = KeyboardEvent { code_type: KeyCodeType::Evdev, key_code: 102, ..Default::default() };
        assert_eq!(keystrokes(&evdev).expect("evdev"), [(102, false)]);
        assert_eq!(keystrokes(&key("F13")).expect_err("unmapped").code, status::UNIMPLEMENTED);
        let mac = KeyboardEvent { code_type: KeyCodeType::Mac, key_code: 4, ..Default::default() };
        assert_eq!(keystrokes(&mac).expect_err("mac").code, status::UNIMPLEMENTED);
    }

    #[test]
    fn input_without_devices_is_unavailable_and_only_running_can_be_set() {
        let d = Devices::new(Arc::new(Mutex::new(None)));
        assert_eq!(d.touch(&TouchEvent::default()).expect_err("no devices").code, status::UNAVAILABLE);
        assert_eq!(d.key(&key("Enter")).expect_err("no devices").code, status::UNAVAILABLE);
        let m = Machine { booted: Arc::new(AtomicBool::new(false)) };
        assert!(!m.booted(), "not before the guest's bootcomplete");
        m.booted.store(true, Ordering::Release);
        assert!(m.booted() && m.set(RunState::Running).is_ok());
        assert_eq!(m.set(RunState::Paused).expect_err("no pause").code, status::UNIMPLEMENTED);
    }
}
