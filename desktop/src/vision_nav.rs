//! Moving around a Vision Pro (#1135): the toolbar's Look around mode, where a drag turns the
//! head and W/A/S/D/Q/E move it and the arrows turn it; the toolbar's turns and Recenter; and,
//! outside Look around, the gaze following the pointer, so what a click would pinch lights up
//! first, as it does under the eyes. Everything goes out as the API's `vision` on the bezel's line,
//! after the pinches already on it. Steps made while the line is busy fold into one
//! (`sim_core::headnav::Pending`), and only the pointer's latest place is gazed at, so a slow device
//! never builds a backlog.
//!
//! Holding ⌘ and moving the mouse over the flat screen turns the head of a Vision Pro or an
//! Android XR headset or glasses, no click needed (`sim_core::headnav::MouseLook`): a Vision Pro's
//! as `vision look`, Android XR's as the console's `xr rotate` (radians, relative), one call in
//! flight at a time with the moves made meanwhile folded into the next.

use rune::{Key, KeyEvent};
use serde_json::json;
use sim_core::device::{DeviceInfo, DeviceState};
use sim_core::form_factor::FormFactor;
use sim_core::gesture::Phase;
use sim_core::headnav::{self, NavKey, Step};
use sim_core::platform::Platform;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use sim_core::xr::XrCommand;

use crate::{Input, State};

/// What the status line says when the pointer comes over a headset's screen.
pub const MOUSE_LOOK_HINT: &str = "Hold ⌘ and move the mouse to look around";

/// The device the head belongs to: a Vision Pro (its calls go to the API's `vision`), or the
/// Android XR device on screen (its console's `xr`).
enum Head {
    Vision,
    Xr,
}

/// The selected device's head, when it is a running headset or pair of glasses.
fn head(s: &State) -> Option<Head> {
    let d = s.selected_info().filter(|d| d.form_factor == Some(FormFactor::Vision))?;
    match d.platform {
        Platform::Ios if d.state == DeviceState::Booted => Some(Head::Vision),
        Platform::Android if s.screen.is_some() => Some(Head::Xr),
        _ => None,
    }
}

/// Whether `d` has a head ⌘ and the mouse could turn once it is the window's device: a running
/// Vision Pro, or an Android XR headset or pair of glasses (whose screen a pane shows). A split
/// pane asks before it takes focus for a ⌘ move (`split_view`), as a touch's press takes it.
pub fn is_headset(d: &DeviceInfo) -> bool {
    d.form_factor == Some(FormFactor::Vision) && (d.platform == Platform::Android || d.state == DeviceState::Booted)
}

/// Whether the selected device's head turns with ⌘ and the mouse.
pub fn head_tracked(s: &State) -> bool {
    head(s).is_some()
}

/// A pointer move over the flat screen at device pixel `at`, with ⌘ held or not: true when it
/// turned (or anchored) the head, so it isn't also a gaze.
pub fn command_move(s: &mut State, at: (f32, f32), command: bool) -> bool {
    if !head_tracked(s) || s.look_around {
        s.mouse_look.reset();
        return false;
    }
    let width = s.screen_size().0;
    if let Some(step) = s.mouse_look.moved(at, command, width) {
        s.head.add(step);
    }
    s.mouse_look.active()
}

/// The pointer left the screen: a ⌘ look starts again when it comes back.
pub fn left(s: &mut State) {
    s.mouse_look.reset();
}

/// The pointer came over the screen: a headset's says how to look around, unless the status line
/// has something to say already.
pub fn entered(s: &mut State) {
    if head_tracked(s) && s.status.is_none() {
        s.status = Some(MOUSE_LOOK_HINT.into());
    }
}

/// What Look around says it does on the status line.
pub const LOOK_HELP: &str = "Look around: drag to turn, W A S D to walk, E and Q to rise and sink, the arrows to turn \
                             (those keys don't type while it's on), Esc to stop. Without it, hold ⌘ and move the mouse to look";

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
        s.gaze = None;
        s.look_drag = None;
        s.look_around = false;
    }
    match head(s) {
        None => {
            s.head.clear();
            s.mouse_look.reset();
            return false;
        }
        Some(Head::Xr) => return flush_xr(s),
        Some(Head::Vision) => {}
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

/// Android XR: the turns waiting, as `xr rotate` on the console, one at a time.
fn flush_xr(s: &mut State) -> bool {
    if s.xr_busy.load(Ordering::Acquire) {
        return !s.head.is_empty();
    }
    let steps = s.head.take();
    let Some(sc) = &s.screen else { return false };
    let commands: Vec<XrCommand> = steps.iter().map(Step::xr).collect();
    if commands.is_empty() {
        return false;
    }
    let busy: Arc<AtomicBool> = s.xr_busy.clone();
    busy.store(true, Ordering::Release);
    let done = busy.clone();
    let queued = sc.console(move |d| {
        let sent = commands.iter().try_for_each(|c| d.xr(c).map(drop));
        done.store(false, Ordering::Release);
        sent.map(|()| None)
    });
    if !queued {
        busy.store(false, Ordering::Release);
    }
    false
}

fn send(s: &State, mut params: serde_json::Value) {
    if let Some(udid) = target(s) {
        params["device"] = udid.into();
        s.bezel.send_call("vision", params, Phase::Down);
    }
}
