//! Where a tap on an iOS node of a wire frame may land (#5107): [`super::ios_act::press_point`]'s
//! rules, which are for the reader's own tree, over an [`ObserveFrame`]. The frame has what they
//! read but whether a row is scrolled out of its list, which is worked out again here
//! ([`mark_clipped`]). Its boxes are in the turned interface's pixels, as its display is.

use serde_json::Value;

use super::ios_act::{Blocked, press_point_in};
use super::ios_ax::{Observation, Screen, Window as AxWindow, WindowKind};
use super::ios_wire::locate_in;
use super::wire::{Node, ObserveFrame, Window};
use super::{A11yNode, mark_clipped};

/// The point of the node `key` of window `window` that a finger can press: in the part of its box
/// that shows, with nothing else on top. `Err` says why there is none, naming what covers it.
pub fn press_point(frame: &ObserveFrame, window: i64, key: &str) -> Result<(i32, i32), String> {
    press_point_at(frame, window, key, None)
}

/// [`press_point`], trying first `activation`, the app's own point for the node as parts of its box
/// ([`super::ios_act::press_point_at`]): a frame doesn't hold it.
pub fn press_point_at(frame: &ObserveFrame, window: i64, key: &str, activation: Option<(f64, f64)>) -> Result<(i32, i32), String> {
    let gone = || "the node isn't in the frame any more: observe again".to_owned();
    let own = frame.windows.iter().find(|w| w.id == window).ok_or_else(gone)?;
    let display = frame.displays.iter().find(|d| d.id == own.display).ok_or_else(|| Blocked::OffScreen.reason())?;
    let size = |n: i32| u32::try_from(n).unwrap_or(0);
    let screen = Screen { scale: display.scale, width_px: size(display.width), height_px: size(display.height) };
    let mut order = Vec::new();
    let mut windows = Vec::new();
    for w in frame.windows.iter().filter(|w| w.display == own.display) {
        if let Some(read) = window_of(w) {
            order.push((windows.len(), w.id));
            windows.push(read);
        }
    }
    let o = Observation {
        windows,
        focus: None,
        errors: Vec::new(),
        enabled_app_accessibility: false,
        automation: None,
        voiceover: None,
        helper_ms: 0.0,
        turn: None,
        card_hits: vec![],
        scale: None,
    };
    let (_, node) = locate_in(&o, &order, window, key).ok_or_else(gone)?;
    press_point_in(&o, &order, (window, node), activation, screen, 0).map_err(|b| b.reason())
}

/// The window as the reader gave it; `None` when it holds no elements.
fn window_of(w: &Window) -> Option<AxWindow> {
    let mut root = node_of(w.root.as_ref()?);
    mark_clipped(&mut root);
    let kind = match w.kind.as_str() {
        "alert" => WindowKind::Alert,
        "keyboard" => WindowKind::Keyboard,
        "system" => WindowKind::System,
        _ => WindowKind::Application,
    };
    Some(AxWindow {
        pid: w.pid.and_then(|p| i32::try_from(p).ok()).unwrap_or(0),
        bundle_id: w.app.clone(),
        kind,
        class: root.native.get("class").and_then(Value::as_str).map(str::to_owned),
        bounds: Some(w.bounds),
        focused: w.focused,
        root,
    })
}

/// The node with its key as the reader keeps it. The frame's keys are unique in a window, so
/// [`locate_in`] finds each by the key it was sent with.
fn node_of(n: &Node) -> A11yNode {
    let mut native = n.native.clone();
    native.insert("key".into(), Value::String(n.key.clone()));
    A11yNode {
        id: n.id.clone(),
        role: n.role,
        label: n.label.clone(),
        value: n.value.clone(),
        hint: n.hint.clone(),
        identifier: n.identifier.clone(),
        bounds: n.bounds,
        enabled: n.enabled,
        focusable: n.focusable,
        focused: n.focused,
        selected: n.selected,
        checked: n.checked,
        heading: n.heading,
        actions: n.actions.clone(),
        order: n.order,
        visible: true,
        native,
        children: n.children.iter().map(node_of).collect(),
    }
}

#[cfg(test)]
#[path = "ios_press_tests.rs"]
mod tests;
