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
//!
//! Every window moves its own device's head (#1536): the main window and each pop-out is a
//! [`Host`] with its own [`Nav`] and its own line to the API, so a step, a gaze or a drag made in
//! one window can only reach that window's device, and what waits is dropped when the window's
//! device changes ([`Nav::forget`]).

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

use crate::Input;
use crate::bezel::Bezel;

/// One window's head state: Look around, the steps and gaze waiting for the line, the pointer's
/// last place while ⌘ was held.
#[derive(Default)]
pub struct Nav {
    /// Vision Pro: Look around is on.
    pub look_around: bool,
    /// Vision Pro: the head's steps waiting for the line to the device.
    pub head: headnav::Pending,
    /// Vision Pro: the last point of a Look around drag.
    pub look_drag: Option<(f32, f32)>,
    /// Vision Pro: where the pointer last rested, waiting to be gazed at.
    pub gaze: Option<(f32, f32)>,
    /// Vision Pro and Android XR: the pointer's last place while ⌘ was held.
    pub mouse_look: headnav::MouseLook,
    /// Android XR: an `xr rotate` is on the console, so the next waits.
    pub xr_busy: Arc<AtomicBool>,
}

impl Nav {
    /// The window's device is about to change: head steps, a gaze point or a look drag still
    /// waiting were meant for the device being left, so they never go to the next one (another
    /// headset included), and Look around ends.
    pub fn forget(&mut self) {
        self.head.clear();
        self.gaze = None;
        self.look_drag = None;
        self.mouse_look.reset();
        self.look_around = false;
    }
}

/// A window whose device's head moves: the main window and every pop-out (#1536).
pub trait Host {
    fn nav(&self) -> &Nav;
    fn nav_mut(&mut self) -> &mut Nav;
    /// The window's device: the one its toolbar, keys and stage act on.
    fn head_device(&self) -> Option<&DeviceInfo>;
    /// That device's screen in pixels, upright.
    fn head_screen_size(&self) -> (u32, u32);
    /// That device's Android screen, whose console takes `xr rotate`.
    fn head_screen(&self) -> Option<&crate::android::Screen>;
    /// The window's line to the API: `vision` calls go out on it after the window's pinches.
    fn head_line(&self) -> &Bezel;
    /// The window's status line.
    fn status_mut(&mut self) -> &mut Option<String>;
}

/// What the status line says when the pointer comes over a headset's screen: "Hold ⌘" on macOS,
/// "Hold Ctrl" on Windows (#2015).
pub fn mouse_look_hint() -> String {
    format!("Hold {} and move the mouse to look around", look_key())
}

/// The key that turns the head with the mouse, as this host names it: Rune's `cmd`, Ctrl off macOS.
fn look_key() -> &'static str {
    crate::shortcut_label::modifier_on(crate::shortcut_label::host(), "mod")
}

/// The device the head belongs to: a Vision Pro (its calls go to the API's `vision`), or the
/// Android XR device on screen (its console's `xr`).
enum Head {
    Vision,
    Xr,
}

/// The window's device's head, when it is a running headset or pair of glasses.
fn head(s: &impl Host) -> Option<Head> {
    let d = s.head_device().filter(|d| d.form_factor == Some(FormFactor::Vision))?;
    match d.platform {
        Platform::Ios if d.state == DeviceState::Booted => Some(Head::Vision),
        Platform::Android if s.head_screen().is_some() => Some(Head::Xr),
        _ => None,
    }
}

/// Whether `d` has a head ⌘ and the mouse could turn once it is the window's device: a running
/// Vision Pro, or an Android XR headset or pair of glasses (whose screen a pane shows). A split
/// pane asks before it takes focus for a ⌘ move (`split_view`), as a touch's press takes it.
pub fn is_headset(d: &DeviceInfo) -> bool {
    d.form_factor == Some(FormFactor::Vision) && (d.platform == Platform::Android || d.state == DeviceState::Booted)
}

/// Whether the window's device's head turns with ⌘ and the mouse.
pub fn head_tracked(s: &impl Host) -> bool {
    head(s).is_some()
}

/// A pointer move over the flat screen at device pixel `at`, with ⌘ held or not: true when it
/// turned (or anchored) the head, so it isn't also a gaze.
pub fn command_move(s: &mut impl Host, at: (f32, f32), command: bool) -> bool {
    if !head_tracked(s) || s.nav().look_around {
        s.nav_mut().mouse_look.reset();
        return false;
    }
    let width = s.head_screen_size().0;
    let nav = s.nav_mut();
    if let Some(step) = nav.mouse_look.moved(at, command, width) {
        nav.head.add(step);
    }
    nav.mouse_look.active()
}

/// The pointer left the screen: a ⌘ look starts again when it comes back.
pub fn left(s: &mut impl Host) {
    s.nav_mut().mouse_look.reset();
}

/// The pointer came over the screen: a headset's says how to look around, unless the status line
/// has something to say already.
pub fn entered(s: &mut impl Host) {
    if head_tracked(s) && s.status_mut().is_none() {
        *s.status_mut() = Some(mouse_look_hint());
    }
}

/// What Look around says it does on the status line, in this host's keys.
pub fn look_help() -> String {
    format!(
        "Look around: drag to turn, W A S D to walk, E and Q to rise and sink, the arrows to turn \
         (those keys don't type while it's on), Esc to stop. Without it, hold {} and move the mouse to look",
        look_key()
    )
}

/// [`look_help()`] as macOS says it, which tests that don't pick a host compare with.
#[cfg(test)]
pub const LOOK_HELP: &str = "Look around: drag to turn, W A S D to walk, E and Q to rise and sink, the arrows to turn \
                             (those keys don't type while it's on), Esc to stop. Without it, hold ⌘ and move the mouse to look";

/// The window's device when it is a running Vision Pro.
fn target(s: &impl Host) -> Option<&str> {
    s.head_device()
        .filter(|d| d.platform == Platform::Ios && d.form_factor == Some(FormFactor::Vision) && d.state == DeviceState::Booted)
        .map(|d| d.udid.as_str())
}

/// Whether the window's device is a running Vision Pro.
pub fn applies(s: &impl Host) -> bool {
    target(s).is_some()
}

/// Whether the pointer over the screen should be reported as it moves: a Vision Pro's gaze.
pub fn wants_hover(s: &impl Host) -> bool {
    applies(s) && !s.nav().look_around
}

/// The toolbar's Look around: on, or off again.
pub fn toggle(s: &mut impl Host) {
    s.nav_mut().look_drag = None;
    if !s.nav().look_around && !applies(s) {
        *s.status_mut() = Some("Look around needs the Vision Pro running: boot it first".into());
        return;
    }
    s.nav_mut().look_around ^= true;
    *s.status_mut() = Some(if s.nav().look_around { look_help() } else { "Look around off: a click pinches".into() });
}

/// Turns or moves the head by `step` (a toolbar button).
pub fn step(s: &mut impl Host, step: Step) {
    if applies(s) {
        s.nav_mut().head.add(step);
    }
}

/// Puts the head back where the device booted with it: what waits to go out is dropped.
pub fn recenter(s: &mut impl Host) {
    s.nav_mut().head.clear();
    s.nav_mut().gaze = None;
    send(s, json!({"action": "recenter"}));
}

/// Takes a pointer sample meant for a Vision Pro's head or gaze; false leaves it to the pinch
/// (or to whatever else handles it).
pub fn input(s: &mut impl Host, input: &Input) -> bool {
    if !applies(s) {
        return false;
    }
    match *input {
        Input::Hover(x, y) if !s.nav().look_around => {
            s.nav_mut().gaze = Some((x, y));
            true
        }
        Input::Down(x, y) if s.nav().look_around => {
            s.nav_mut().look_drag = Some((x, y));
            true
        }
        Input::Move(x, y) | Input::Up(x, y) if s.nav().look_around => {
            let width = s.head_screen_size().0;
            if let Some(from) = s.nav().look_drag {
                s.nav_mut().head.add(headnav::drag(from, (x, y), width));
            }
            s.nav_mut().look_drag = matches!(input, Input::Move(..)).then_some((x, y));
            true
        }
        _ => false,
    }
}

/// A key on the screen while Look around is on: a walk or turn, or Esc to stop. False for every
/// other key, which goes to the device as typing.
pub fn key(s: &mut impl Host, k: &KeyEvent) -> bool {
    if !s.nav().look_around || !applies(s) || k.mods.cmd || k.mods.ctrl {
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
    s.nav_mut().head.add(nav.step());
    true
}

/// Sends what waits, when the line has nothing in flight: the head's step, else the latest gaze.
/// True while something still waits, so the caller polls again.
pub fn flush(s: &mut impl Host) -> bool {
    if !applies(s) {
        s.nav_mut().gaze = None;
        s.nav_mut().look_drag = None;
        s.nav_mut().look_around = false;
    }
    match head(s) {
        None => {
            s.nav_mut().head.clear();
            s.nav_mut().mouse_look.reset();
            return false;
        }
        Some(Head::Xr) => return flush_xr(s),
        Some(Head::Vision) => {}
    }
    if s.head_line().busy() {
        return s.nav().gaze.is_some() || !s.nav().head.is_empty();
    }
    let steps = s.nav_mut().head.take();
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
        return s.nav().gaze.is_some();
    }
    if let Some((x, y)) = s.nav_mut().gaze.take() {
        // The API refuses a point past the screen's last pixel.
        let (w, h) = s.head_screen_size();
        let (x, y) = (x.clamp(0.0, w.saturating_sub(1) as f32), y.clamp(0.0, h.saturating_sub(1) as f32));
        send(s, json!({"action": "gaze", "x": x, "y": y}));
    }
    false
}

/// Android XR: the turns waiting, as `xr rotate` on the console, one at a time.
fn flush_xr(s: &mut impl Host) -> bool {
    if s.nav().xr_busy.load(Ordering::Acquire) {
        return !s.nav().head.is_empty();
    }
    let steps = s.nav_mut().head.take();
    let Some(sc) = s.head_screen() else { return false };
    let commands: Vec<XrCommand> = steps.iter().map(Step::xr).collect();
    if commands.is_empty() {
        return false;
    }
    let busy: Arc<AtomicBool> = s.nav().xr_busy.clone();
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

/// Sends a press on the screen as the window's device takes it when it isn't a touch: a Vision
/// Pro's gaze and pinch (the API's `vision`, on the window's line so the samples keep their order
/// with the head's steps), or an Android XR headset's hand ray (the console's `xr hand`). False
/// for a device that takes a touch (#1220, #1134). `udid` is the connected device's.
pub fn press(s: &impl Host, udid: Option<&str>, phase: Phase, x: f32, y: f32) -> bool {
    use sim_core::pointing::{Route, pointing, route};
    match route(pointing(s.head_device().and_then(DeviceInfo::kind)), phase, x, y, s.head_screen_size()) {
        Route::Touch => false,
        Route::Vision(command) => {
            if let (Some(udid), Ok(mut params)) = (udid, serde_json::to_value(command)) {
                params["device"] = udid.into();
                s.head_line().send_call("vision", params, phase);
            }
            true
        }
        Route::Xr(command) => {
            if let Some(sc) = s.head_screen() {
                sc.console(move |d| d.xr(&command).map(|_| None));
            }
            true
        }
    }
}

fn send(s: &impl Host, mut params: serde_json::Value) {
    if let Some(udid) = target(s) {
        params["device"] = udid.into();
        s.head_line().send_call("vision", params, Phase::Down);
    }
}
