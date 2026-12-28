//! What a person would likely do on a screen (#4785): AutoMobile's `identifyInteractions`
//! (`IdentifyInteractions.ts`) over an observe frame, each action as the call that does it.
//!
//! - **What counts.** A text field (`input`), a switch, checkbox or radio (`toggle`), a scrollable
//!   (`scroll`), and what else a tap does something to: `navigation` when it is a tab or a link, or
//!   its text or id has a word such as `next` or `settings`, else `action`. One with no text,
//!   description or id is left out, as in AutoMobile, but a row is named by the text in it.
//! - **Confidence** is AutoMobile's score: 0.4, and more for a clickable or scrollable node, a text,
//!   an id and a description, with a floor per type.
//! - **Order.** Best confidence first, then reading order. AutoMobile answers in traversal order, so
//!   its `limit` can drop the best.
//! - **The call** is checked against the frame: its selector finds the node by the resolver `tap` and
//!   `swipe` use, and nothing covers it. An action with no such call is left out.
//!
//! Where it differs from AutoMobile otherwise: roles stand in for class names, a word counts whole
//! (`Design system` isn't `sign`) and an id by its last part (every id of Settings has `settings` in
//! its package), a disabled control isn't suggested, and a dialog hides what is under it. The system
//! bars and the keyboard's keys are never suggested.

use std::cmp::Reverse;

use serde_json::{Value, json};
use sim_a11y::wire::{Display, Node, ObserveFrame, Window};
use sim_a11y::{Bounds, Role};

use super::scroll_search::{Direction, auto_picks, known_axis, scrollable};
use super::{Field, Flat, Intent, Query, Selector, description, element_id, flatten, for_node, non_empty, resolve, text};

/// The most actions one call suggests.
pub const MAX: usize = 50;

/// How many of the texts inside a row are tried as its name.
const NAMES: usize = 4;

/// The words that say a control goes somewhere (AutoMobile's `navKeywords`).
const NAVIGATION: [&str; 15] = [
    "menu",
    "settings",
    "profile",
    "home",
    "back",
    "next",
    "continue",
    "tab",
    "nav",
    "navigation",
    "search",
    "login",
    "sign",
    "account",
    "more",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Input,
    Toggle,
    Scroll,
    Navigation,
    Action,
}

impl Kind {
    fn as_str(self) -> &'static str {
        match self {
            Kind::Input => "input",
            Kind::Toggle => "toggle",
            Kind::Scroll => "scroll",
            Kind::Navigation => "navigation",
            Kind::Action => "action",
        }
    }
}

/// A node something can be done to.
struct Candidate<'a> {
    node: &'a Node,
    /// The flat index of what a tap on it presses.
    owner: usize,
    /// The flat index of the row a toggle is in, when a tap on the row is a tap on the toggle.
    row: Option<usize>,
    kind: Kind,
    /// The nodes whose text names it, itself first.
    names: Vec<&'a Node>,
    label: Option<&'a str>,
    /// In hundredths.
    confidence: u32,
}

/// The `limit` likeliest actions on the screen `frame` shows, best first: `{type, label, confidence,
/// method, params, window, key}` each, where `method` with `params` (and the device) does it.
pub fn suggest(frame: &ObserveFrame, limit: usize) -> Vec<Value> {
    let ios = frame.platform == "ios";
    let flat = flatten(frame);
    let windows = in_play(frame);
    let by_tap = |c: &Candidate<'_>| matches!(c.kind, Kind::Action | Kind::Navigation);
    // An unnamed box as large as its window is the backdrop of a dialog.
    let boxes: Vec<Bounds> = frame.windows.iter().filter(|w| w.root.is_some()).map(|w| w.bounds).collect();
    let mut found: Vec<Candidate<'_>> = (0..flat.len())
        .filter(|&i| flat[i].on_screen && windows[flat[i].window].is_some())
        .filter_map(|i| candidate(&flat, i, ios))
        .filter(|c| !by_tap(c) || said(c.node, ios).is_some() || c.node.bounds != Some(boxes[flat[c.owner].window]))
        .collect();
    // A switch and its row are one press, and the switch says more of it.
    let toggled: Vec<usize> = found.iter().filter_map(|c| c.row).collect();
    found.retain(|c| !by_tap(c) || !toggled.contains(&c.owner));
    found.sort_by_key(|c| Reverse(c.confidence));
    let mut out = Vec::new();
    // iOS lists some controls twice.
    let mut pressed: Vec<usize> = Vec::new();
    let mut places: Vec<(Option<&str>, Option<Bounds>)> = Vec::new();
    for c in found {
        if out.len() == limit {
            break;
        }
        let place = (c.label, c.node.bounds);
        if pressed.contains(&c.owner) || places.contains(&place) {
            continue;
        }
        let Some((method, params)) = call(frame, &c, flat[c.owner].node, ios) else { continue };
        pressed.push(c.owner);
        places.push(place);
        out.push(json!({
            "type": c.kind.as_str(), "label": c.label, "confidence": f64::from(c.confidence) / 100.0,
            "method": method, "params": params, "window": windows[flat[c.owner].window], "key": c.node.key,
        }));
    }
    out
}

/// The ids of the windows with a tree, topmost first, `None` for one a person can't act on or
/// wouldn't: on another display than the main one, the keyboard, a system bar, or under a dialog.
fn in_play(frame: &ObserveFrame) -> Vec<Option<i64>> {
    let main = frame.displays.first();
    let mut under_dialog = false;
    let rooted = frame.windows.iter().filter(|w| w.root.is_some());
    rooted
        .map(|w| {
            let shown = !under_dialog && w.kind != "keyboard" && main.is_none_or(|d| d.id == w.display && !system_bar(w, d));
            under_dialog |= shown && w.kind == "alert";
            shown.then_some(w.id)
        })
        .collect()
}

/// The status or navigation bar: Android's reader calls both `system`, as it does the open
/// notification shade, which is no thin strip.
fn system_bar(w: &Window, d: &Display) -> bool {
    let thin = |side: i32, of: i32| i64::from(side) * 8 <= i64::from(of);
    w.kind == "status_bar"
        || (w.kind == "system"
            && w.app.as_deref().is_some_and(|a| a.starts_with("com.android.systemui"))
            && (thin(w.bounds.height, d.height) || thin(w.bounds.width, d.width)))
}

/// What the node says: its text or description, or a field's hint (iOS's hint tells what a press does).
fn said(node: &Node, ios: bool) -> Option<&str> {
    text(node, ios).or(description(node)).or(non_empty(node.hint.as_deref()).filter(|_| !ios))
}

/// The nodes that name `node`: itself, and those in it with a text that aren't in a control of their own.
fn names<'a>(node: &'a Node, ios: bool, out: &mut Vec<&'a Node>) {
    if said(node, ios).is_some() {
        out.push(node);
    }
    for child in node.children.iter().filter(|c| !resolve::clickable(c, ios)) {
        names(child, ios, out);
    }
}

fn candidate<'a>(flat: &[Flat<'a>], at: usize, ios: bool) -> Option<Candidate<'a>> {
    let node = flat[at].node;
    let clickable = resolve::clickable(node, ios);
    let kind = if node.enabled == Some(false) {
        return None;
    } else if resolve::editable(node) || node.actions.iter().any(|a| a == "set_text") {
        Kind::Input
    } else if node.checked.is_some() || matches!(node.role, Role::Switch | Role::Checkbox | Role::Radio) {
        Kind::Toggle
    } else if scrollable(node, ios) {
        Kind::Scroll
    } else if clickable {
        Kind::Action
    } else {
        return None;
    };
    // A tap on a scrollable isn't what is suggested, and the texts in a list name its rows.
    let owner = if kind == Kind::Scroll { at } else { resolve::tap_owner(flat, at, ios) };
    let mut named = Vec::new();
    match kind {
        Kind::Scroll => named.extend(said(node, ios).map(|_| node)),
        _ => names(node, ios, &mut named),
    }
    // A switch is often named by its row alone, or (iOS) by the text drawn before it.
    let row = flat[at].parent.filter(|_| kind == Kind::Toggle).and_then(|p| resolve::clickable_owner(flat, p, ios, None));
    if let Some(row) = row.filter(|_| named.is_empty()) {
        names(flat[row].node, ios, &mut named);
    }
    if named.is_empty() {
        named.extend(flat.iter().find(|f| f.labels == Some(at)).map(|f| f.node));
    }
    // An Android switch that takes clicks itself is apart from its row. An iOS row does nothing.
    let clicks = node.actions.iter().any(|a| a == "click");
    let row = row.filter(|_| ios || !clicks);
    let label = named.first().and_then(|n| said(n, ios)).or(element_id(node));
    if label.is_none() && kind != Kind::Scroll {
        return None;
    }
    let kind = if kind == Kind::Action && navigates(node, label) { Kind::Navigation } else { kind };
    let mut score = 40;
    for (has, worth) in [
        (resolve::clickable(flat[owner].node, ios), 20),
        (scrollable(node, ios), 15),
        (!named.is_empty(), 15),
        (element_id(node).is_some(), 10),
        (description(node).is_some(), 5),
    ] {
        score += if has { worth } else { 0 };
    }
    let confidence = match kind {
        Kind::Input => score.max(85),
        Kind::Toggle => score.max(80),
        Kind::Scroll => score.max(70),
        Kind::Navigation => score.max(75) + 10,
        Kind::Action => score.max(60),
    };
    Some(Candidate { node, owner, row, kind, names: named, label, confidence: confidence.min(99) })
}

fn navigates(node: &Node, label: Option<&str>) -> bool {
    let id = element_id(node).and_then(|id| id.rsplit(['/', '.']).next());
    matches!(node.role, Role::Tab | Role::Link)
        || [label, description(node), id]
            .into_iter()
            .flatten()
            .flat_map(|s| s.split(|c: char| !c.is_alphanumeric()))
            .any(|word| NAVIGATION.contains(&word.to_lowercase().as_str()))
}

/// The call that does it, when one does.
fn call(frame: &ObserveFrame, c: &Candidate<'_>, owner: &Node, ios: bool) -> Option<(&'static str, Value)> {
    if c.kind == Kind::Scroll {
        let way = way_on(c.node);
        let mut params = json!({"direction": way.as_str()});
        let own = for_node(frame, c.node).filter(|s| reaches(frame, s, c.node, Intent::Inspect));
        // With no name of its own, the list `swipe` picks by itself needs none.
        if own.as_ref().is_none_or(by_class) && auto_picks(frame, way, c.node) {
            return Some(("swipe", params));
        }
        params["container"] = own?.to_json();
        return Some(("swipe", params));
    }
    let fits = |s: &Selector| reaches(frame, s, owner, Intent::Tap);
    let own = for_node(frame, c.node).filter(fits);
    let selector = if own.as_ref().is_none_or(by_class) {
        // A text says more than a class and a place. It need not be the only such text: `fits` says
        // the resolver takes this one.
        let texts =
            c.names.iter().take(NAMES).flat_map(|n| {
                [for_node(frame, n).filter(|s| !by_class(s)), said(n, ios).map(|t| Selector::plain(Field::Text(t.to_owned())))]
            });
        texts.flatten().find(fits).or(own)?
    } else {
        own?
    };
    let mut params = json!({"selector": selector.to_json()});
    // A tap doesn't turn a radio off.
    if let Some(on) = c.node.checked.filter(|on| c.kind == Kind::Toggle && !(*on && c.node.role == Role::Radio)) {
        params["ensure_checked"] = json!(!on);
    }
    Some(("tap", params))
}

/// Whether the selector names the node by its class alone: true of many screens, telling of none.
fn by_class(s: &Selector) -> bool {
    matches!(s.field, Field::ClassName(_))
}

/// Whether the selector, read as a call reads it, acts on `node` where a finger reaches it.
fn reaches(frame: &ObserveFrame, s: &Selector, node: &Node, intent: Intent) -> bool {
    let Some(q) = s.to_json().as_object().and_then(|m| Query::from_json(m).ok()) else { return false };
    resolve::resolve(frame, &q, intent).is_ok_and(|r| std::ptr::eq(r.node, node) && r.tap_point(frame).is_ok())
}

/// The way the finger goes to show more: up (or left) to what is below, down when the list says it
/// only goes back.
fn way_on(node: &Node) -> Direction {
    let can = |names: [&str; 3]| node.actions.iter().any(|a| names.contains(&a.as_str()));
    let sideways = node.actions.iter().any(|a| a == "scroll_left" || a == "scroll_right");
    let upright = known_axis(node).unwrap_or(!sideways);
    let at_end = can(["scroll_backward", "scroll_up", "scroll_left"]) && !can(["scroll_forward", "scroll_down", "scroll_right"]);
    match (upright, at_end) {
        (true, false) => Direction::Up,
        (true, true) => Direction::Down,
        (false, false) => Direction::Left,
        (false, true) => Direction::Right,
    }
}

#[cfg(test)]
#[path = "suggest_tests.rs"]
mod tests;
