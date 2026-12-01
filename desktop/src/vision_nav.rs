//! Moving around a Vision Pro (#1135): the toolbar's Look around mode, where a drag turns the
//! head and W/A/S/D/Q/E move it and the arrows turn it; the toolbar's turns and Recenter; and,
//! outside Look around, the gaze following the pointer, so what a click would pinch lights up
//! first, as it does under the eyes. Everything goes out as the API's `vision` on the bezel's line,
//! after the pinches already on it. Steps made while the line is busy fold into one
//! (`sim_core::headnav::Pending`), and only the pointer's latest place is gazed at, so a slow device
//! never builds a backlog.

use rune::{Key, KeyEvent};
use serde_json::json;
use sim_core::device::DeviceState;
use sim_core::form_factor::FormFactor;
use sim_core::gesture::Phase;
use sim_core::headnav::{self, NavKey, Step};
use sim_core::platform::Platform;

use crate::{Input, State};

/// What Look around says it does on the status line.
pub const LOOK_HELP: &str = "Look around: drag to turn, W A S D to walk, E and Q to rise and sink, the arrows to turn \
                             (those keys don't type while it's on), Esc to stop";

/// The selected device when it is a running Vision Pro.
fn target(s: &State) -> Option<&str> {
    s.selected_info()
        .filter(|d| d.platform == Platform::Ios && d.form_factor == Some(FormFactor::Vision) && d.state == DeviceState::Booted)
        .map(|d| d.udid.as_str())
}

/// Whether the selected device is a running Vision Pro.
pub fn applies(s: &State) -> bool {
    target(s).is_some()
}

/// Whether the pointer over the screen should be reported as it moves: a Vision Pro's gaze.
pub fn wants_hover(s: &State) -> bool {
    applies(s) && !s.look_around
}

/// The toolbar's Look around: on, or off again.
pub fn toggle(s: &mut State) {
    s.look_drag = None;
    if !s.look_around && !applies(s) {
        s.status = Some("Look around needs the Vision Pro running: boot it first".into());
        return;
    }
    s.look_around = !s.look_around;
    s.status = Some(if s.look_around { LOOK_HELP.into() } else { "Look around off: a click pinches".into() });
}

/// Turns or moves the head by `step` (a toolbar button).
pub fn step(s: &mut State, step: Step) {
    if applies(s) {
        s.head.add(step);
    }
}

/// Puts the head back where the device booted with it: what waits to go out is dropped.
pub fn recenter(s: &mut State) {
    s.head.clear();
    s.gaze = None;
    send(s, json!({"action": "recenter"}));
}

/// Takes a pointer sample meant for a Vision Pro's head or gaze; false leaves it to the pinch
/// (or to whatever else handles it).
pub fn input(s: &mut State, input: &Input) -> bool {
    if !applies(s) {
        return false;
    }
    match *input {
        Input::Hover(x, y) if !s.look_around => {
            s.gaze = Some((x, y));
            true
        }
        Input::Down(x, y) if s.look_around => {
            s.look_drag = Some((x, y));
            true
        }
        Input::Move(x, y) | Input::Up(x, y) if s.look_around => {
            if let Some(from) = s.look_drag {
                s.head.add(headnav::drag(from, (x, y), s.screen_size().0));
            }
            s.look_drag = matches!(input, Input::Move(..)).then_some((x, y));
            true
        }
        _ => false,
    }
}

/// A key on the screen while Look around is on: a walk or turn, or Esc to stop. False for every
/// other key, which goes to the device as typing.
pub fn key(s: &mut State, k: &KeyEvent) -> bool {
    if !s.look_around || !applies(s) || k.mods.cmd || k.mods.ctrl {
        return false;
    }
    let nav = match &k.key {
        Key::Escape => {
            toggle(s);
            return true;
        }
        Key::Left => Some(NavKey::TurnLeft),
        Key::Right => Some(NavKey::TurnRight),
        Key::Up => Some(NavKey::LookUp),
        Key::Down => Some(NavKey::LookDown),
        Key::Text(t) => {
            let mut chars = t.chars();
            chars.next().filter(|_| chars.next().is_none()).and_then(NavKey::from_letter)
        }
        _ => None,
    };
    let Some(nav) = nav else { return false };
    s.head.add(nav.step());
    true
}

/// Sends what waits, when the line has nothing in flight: the head's step, else the latest gaze.
/// True while something still waits, so the caller polls again.
pub fn flush(s: &mut State) -> bool {
    if !applies(s) {
        s.head.clear();
        s.gaze = None;
        s.look_drag = None;
        s.look_around = false;
        return false;
    }
    if s.bezel.busy() {
        return s.gaze.is_some() || !s.head.is_empty();
    }
    let steps = s.head.take();
    if !steps.is_empty() {
        // In the order they were made: each is a turn alone or a move alone.
        for step in steps {
            if step.turns() {
                send(s, json!({"action": "look", "yaw": step.yaw, "pitch": step.pitch}));
            } else {
                let [dx, dy, dz] = step.by;
                send(s, json!({"action": "move", "dx": dx, "dy": dy, "dz": dz}));
            }
        }
        return s.gaze.is_some();
    }
    if let Some((x, y)) = s.gaze.take() {
        // The API refuses a point past the screen's last pixel.
        let (w, h) = s.screen_size();
        let (x, y) = (x.clamp(0.0, w.saturating_sub(1) as f32), y.clamp(0.0, h.saturating_sub(1) as f32));
        send(s, json!({"action": "gaze", "x": x, "y": y}));
    }
    false
}

fn send(s: &State, mut params: serde_json::Value) {
    if let Some(udid) = target(s) {
        params["device"] = udid.into();
        s.bezel.send_call("vision", params, Phase::Down);
    }
}
