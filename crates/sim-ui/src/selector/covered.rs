//! A node a window covers (#4527): when a tap's selector finds no node a person can see, it may
//! still name one that is there under a dialog or an overlay app, and the answer then names the
//! window on top instead of "no element matches" (`ApplicationWindowCover`).
//!
//! The nodes searched are those the resolver passed over, from two places:
//!
//! - the frame's own windows with the reader's `visible_to_user` flag ignored (a node under another
//!   window may not carry it): a raw frame holds every window, so a node a window covers is in it;
//! - a view's `covered` record ([`sim_a11y::observe_view`]): the subtrees the view dropped for being
//!   covered, with their named nodes and the window over them.
//!
//! Both go through the resolver itself, over a copy of the frame that holds them as windows, so
//! `text`, `id`, `testTag`, `container` and `exact` mean what they mean on the visible tree. A hit
//! counts only when its press point is covered (`sim_a11y::android_press`): a node that is merely
//! scrolled out or clipped stays "no element matches".

use serde_json::{Value, json};
use sim_a11y::android_press::{self, Blocked, Cover};
use sim_a11y::wire::{Node, ObserveFrame, Window};
use sim_a11y::{Bounds, Role};

use super::resolve::{Intent, Query, resolve_all};

/// What covers the best node `q` names that the frame holds but doesn't show, `None` when no such
/// node is covered. Android only: iOS frames have no windows over one another.
pub(super) fn covering(frame: &ObserveFrame, q: &Query) -> Option<Cover> {
    if frame.platform != "android" || (frame.windows.len() < 2 && frame.covered.is_empty()) {
        return None;
    }
    let mut probe = frame.clone();
    for root in probe.windows.iter_mut().filter_map(|w| w.root.as_mut()) {
        show(root);
    }
    let from_record: Vec<Option<Cover>> = frame.covered.iter().map(|r| record_cover(frame, r)).collect();
    for (e, record) in frame.covered.iter().enumerate() {
        if let Some(window) = synthetic(frame, record, e) {
            probe.windows.push(window);
        }
    }
    for found in resolve_all(&probe, q, Intent::Tap).ok()? {
        if found.window < 0 {
            let at = usize::try_from(-(found.window + 1)).ok()?;
            if let Some(Some(cover)) = from_record.get(at) {
                return Some(cover.clone());
            }
        } else if let Err(Blocked::Covered(cover)) = android_press::press_point(frame, found.window, &found.node.key) {
            return Some(cover);
        }
    }
    None
}

/// The window on top of a stock dump's frame when it holds that window alone: the dump reads the
/// active window only (docs/observe.md, "Stock reads"), so what lies under a dialog or an overlay
/// app is not there to match, and a miss can't say the node doesn't exist. `None` for a frame from
/// the native reader, which lists every window.
pub(super) fn only_on_top(frame: &ObserveFrame) -> Option<Cover> {
    let [top] = frame.windows.as_slice() else { return None };
    if frame.platform != "android" || frame.source != "uiautomator" {
        return None;
    }
    Some(Cover { window: top.id, kind: top.kind.clone(), app: top.app.clone(), title: top.title.clone(), bounds: top.bounds })
}

/// The node and its subtree as the resolver's `on_screen` counts them: with `visible_to_user`.
fn show(node: &mut Node) {
    if let Some(flags) = node.native.get_mut("flags").and_then(Value::as_array_mut)
        && !flags.iter().any(|f| f == "visible_to_user")
    {
        flags.push(json!("visible_to_user"));
    }
    node.children.iter_mut().for_each(show);
}

/// A window holding the named nodes a covered record kept, id `-1 - e` for the record `e`, in the
/// window the record says they were in.
fn synthetic(frame: &ObserveFrame, record: &Value, e: usize) -> Option<Window> {
    let own = frame.windows.iter().find(|w| Some(w.id) == record["window"].as_i64())?;
    let mut nodes: Vec<Node> = serde_json::from_value(record["nodes"].clone()).ok()?;
    if nodes.is_empty() {
        return None;
    }
    for n in &mut nodes {
        n.children.clear();
        show(n);
    }
    let bounds: Bounds = serde_json::from_value(record["bounds"].clone()).ok()?;
    let root = Node {
        key: "covered".into(),
        id: String::new(),
        role: Role::Group,
        label: None,
        value: None,
        hint: None,
        identifier: None,
        bounds: Some(bounds),
        visible: true,
        enabled: None,
        focusable: None,
        focused: None,
        selected: None,
        checked: None,
        heading: None,
        actions: Vec::new(),
        order: 0,
        native: Default::default(),
        automobile: Default::default(),
        extras: Default::default(),
        children: nodes,
    };
    Some(Window { id: -1 - i64::try_from(e).ok()?, root: Some(root), incomplete: None, ..own.clone() })
}

/// The window over a dropped subtree: the window of the node that covers it, as the frame holds it.
fn record_cover(frame: &ObserveFrame, record: &Value) -> Option<Cover> {
    let by = frame.windows.iter().find(|w| Some(w.id) == record["by"]["window"].as_i64())?;
    Some(Cover { window: by.id, kind: by.kind.clone(), app: by.app.clone(), title: by.title.clone(), bounds: by.bounds })
}
