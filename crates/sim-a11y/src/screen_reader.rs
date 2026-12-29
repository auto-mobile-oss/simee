//! The screen reader's own navigation (#673, `screen_reader_nav`), TalkBack on Android and
//! VoiceOver on iOS, as pure rules over an observe frame:
//!
//! - [`Nav`] is what a user does, and [`gesture`] the reader's own gesture for it: a one-finger swipe
//!   right or left moves to the next or previous item, a double tap activates, two fingers
//!   (TalkBack) or three (VoiceOver) swiped up or down scroll, and four fingers tapped in the
//!   screen's upper half go to VoiceOver's first item. TalkBack has no gesture of its own for the
//!   first item in every version, so there [`first_stop`] names the node to put its focus on.
//! - [`focused`] is the node the reader's focus is on: the one whose `native.flags` list
//!   [`FOCUS_FLAG`]. Android's reader flags it, and on iOS [`mark_focus`] does, on the element the
//!   helper's `reader_focus` ([`focus_request`]) names.
//! - [`announcement`] composes what the reader says of an element from its label, value, state, role
//!   and hint, in the reader's default order and in English. It is composed, not heard: the usage
//!   hint a reader adds on its own ("double tap to activate"), a position in a list and the user's
//!   verbosity settings aren't in it.
//! - [`Stop`] tells one focus from the next ([`went`]), and [`signature`] one screen's content from the next.

use std::hash::{Hash, Hasher};
use std::time::Duration;

use serde_json::{Value, json};

use super::ios_ax::{Observation, WindowKind, trait_bit};
use super::wire::{Node, ObserveFrame, Window};
use super::{A11yNode, Role};

/// The entry of `native.flags` on the node with the screen reader's focus.
pub const FOCUS_FLAG: &str = "accessibility_focused";
/// iOS: the element's own accessibility hint, as `native` holds it ([`mark_focus`]).
pub const HINT: &str = "accessibility_hint";
/// iOS: the focused element's AX identity, as `native` holds it ([`mark_focus`]). A frame leaves
/// `native.ax_id` out, and a key there is a place among siblings, not the element.
pub const ELEMENT: &str = "reader_element";

/// A screen reader.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reader {
    TalkBack,
    VoiceOver,
}

impl Reader {
    /// The name `accessibility` turns it on by.
    pub fn as_str(self) -> &'static str {
        match self {
            Reader::TalkBack => "talkback",
            Reader::VoiceOver => "voiceover",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Reader::TalkBack => "TalkBack",
            Reader::VoiceOver => "VoiceOver",
        }
    }
}

/// What `screen_reader_nav` does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Nav {
    Next,
    Previous,
    Activate,
    ScrollForward,
    ScrollBackward,
    First,
}

impl Nav {
    const ALL: [Nav; 6] = [Nav::Next, Nav::Previous, Nav::Activate, Nav::ScrollForward, Nav::ScrollBackward, Nav::First];

    pub fn as_str(self) -> &'static str {
        match self {
            Nav::Next => "next",
            Nav::Previous => "previous",
            Nav::Activate => "activate",
            Nav::ScrollForward => "scroll_forward",
            Nav::ScrollBackward => "scroll_backward",
            Nav::First => "first",
        }
    }

    pub fn parse(name: &str) -> Result<Nav, String> {
        Nav::ALL
            .into_iter()
            .find(|n| n.as_str() == name)
            .ok_or_else(|| format!("unknown action `{name}` ({})", Nav::ALL.map(Nav::as_str).join(", ")))
    }
}

/// Where a swipe goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Toward {
    Left,
    Right,
    Up,
    Down,
}

impl Toward {
    pub fn as_str(self) -> &'static str {
        match self {
            Toward::Left => "left",
            Toward::Right => "right",
            Toward::Up => "up",
            Toward::Down => "down",
        }
    }
}

/// A gesture a screen reader takes for itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gesture {
    Swipe {
        fingers: u32,
        toward: Toward,
    },
    DoubleTap,
    /// A double tap whose second tap stays down for `ms`: VoiceOver's way to a long press.
    DoubleTapHold {
        ms: u64,
    },
    /// VoiceOver's "first item": four fingers tapped once in the screen's upper half.
    TopTap {
        fingers: u32,
    },
}

impl Gesture {
    /// The gesture as the answer names it: `swipe_right`, `3_finger_swipe_up`, `double_tap`.
    pub fn name(self) -> String {
        match self {
            Gesture::Swipe { fingers: 1, toward } => format!("swipe_{}", toward.as_str()),
            Gesture::Swipe { fingers, toward } => format!("{fingers}_finger_swipe_{}", toward.as_str()),
            Gesture::DoubleTap => "double_tap".into(),
            Gesture::DoubleTapHold { .. } => "double_tap_hold".into(),
            Gesture::TopTap { fingers } => format!("{fingers}_finger_tap_top"),
        }
    }
}

/// `reader`'s gesture for `nav`; `None` where it has none (TalkBack's first item).
pub fn gesture(reader: Reader, nav: Nav) -> Option<Gesture> {
    let swipe = |fingers, toward| Some(Gesture::Swipe { fingers, toward });
    let scroll = match reader {
        Reader::TalkBack => 2,
        Reader::VoiceOver => 3,
    };
    match nav {
        Nav::Next => swipe(1, Toward::Right),
        Nav::Previous => swipe(1, Toward::Left),
        Nav::Activate => Some(Gesture::DoubleTap),
        // The content follows the fingers: up shows what comes after.
        Nav::ScrollForward => swipe(scroll, Toward::Up),
        Nav::ScrollBackward => swipe(scroll, Toward::Down),
        Nav::First => match reader {
            Reader::TalkBack => None,
            Reader::VoiceOver => Some(Gesture::TopTap { fingers: 4 }),
        },
    }
}

fn has_flag(n: &Node, flag: &str) -> bool {
    n.native.get("flags").and_then(Value::as_array).is_some_and(|f| f.iter().any(|v| v == flag))
}

/// The node with the reader's focus and the window it is in; `None` when no node of the frame has it.
pub fn focused(frame: &ObserveFrame) -> Option<(&Window, &Node)> {
    frame.windows.iter().find_map(|w| {
        let n = w.root.as_ref()?.walk().into_iter().find(|n| has_flag(n, FOCUS_FLAG))?;
        Some((w, n))
    })
}

/// What tells one focus from the next: the element's window, key and label, and on iOS its identity.
/// A list that recycles its rows keeps a key on another row, so the label counts too; a value
/// doesn't, or a slider's or a clock's would read as a move.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stop {
    pub window: i64,
    pub key: String,
    label: Option<String>,
    element: Option<String>,
}

impl Stop {
    /// iOS: the identity of the element, which a rebuilt one doesn't keep.
    pub fn element(&self) -> Option<&str> {
        self.element.as_deref()
    }
}

/// Why VoiceOver's focus isn't in a read though an element said it has it: a tap elsewhere moves it.
pub const LEFT_OUT: &str = "VoiceOver's focus is on an element the read left out";

pub fn stop(frame: &ObserveFrame) -> Option<Stop> {
    let element = |n: &Node| n.native.get(ELEMENT).and_then(Value::as_str).map(str::to_owned);
    focused(frame).map(|(w, n)| Stop { window: w.id, key: n.key.clone(), label: n.label.clone(), element: element(n) })
}

/// Whether the focus went from `from` to another element, `to`; `changed` is whether the screen's
/// [`signature`] did. The same identity is the same element, wherever a row put in above it moved its
/// key. Another identity at the same key with the same label is another row of a list that scrolled,
/// or the same element rebuilt: it counts as a move only on a screen that changed.
pub fn went(from: Option<&Stop>, to: Option<&Stop>, changed: bool) -> bool {
    let (Some(from), Some(to)) = (from, to) else { return to.is_some() };
    if from.element.is_some() && from.element == to.element {
        return false;
    }
    let same_place = (from.window, &from.key, &from.label) == (to.window, &to.key, &to.label);
    !same_place || (changed && from.element != to.element)
}

/// A hash of what the screen shows (every window but the status bar): each element's key, label,
/// value, state and box, and not where the reader's focus is.
pub fn signature(frame: &ObserveFrame) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for w in frame.windows.iter().filter(|w| w.kind != "status_bar") {
        w.id.hash(&mut h);
        for n in w.root.iter().flat_map(Node::walk) {
            (&n.key, &n.label, &n.value, n.checked, n.selected, n.enabled).hash(&mut h);
            n.bounds.map(|b| (b.x, b.y, b.width, b.height)).hash(&mut h);
        }
    }
    h.finish()
}

/// Whether TalkBack stops on this node itself: something a person operates, or marked as a stop.
fn operated(n: &Node) -> bool {
    ["clickable", "long_clickable", "focusable", "screen_reader_focusable", "checkable"].iter().any(|f| has_flag(n, f))
}

/// A node's own text.
fn own(n: &Node) -> Option<String> {
    n.label.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned)
}

/// A switch or a checkbox a row holds for itself: it is checked through the row, and TalkBack stops
/// on the row and speaks both.
fn held_toggle(n: &Node) -> bool {
    has_flag(n, "checkable") && !["clickable", "long_clickable", "focusable", "screen_reader_focusable"].iter().any(|f| has_flag(n, f))
}

/// The nodes below `n` it speaks for, in tree order: each with text, or a toggle, that isn't a stop
/// of its own.
fn spoken_below(n: &Node) -> Vec<&Node> {
    let mut out = Vec::new();
    for c in n.children.iter().filter(|c| c.visible && (!operated(c) || held_toggle(c))) {
        match own(c).is_some() || held_toggle(c) {
            true => out.push(c),
            false => out.extend(spoken_below(c)),
        }
    }
    out
}

/// The text a node speaks: its own, else what the nodes below it say that aren't stops of their own.
fn spoken(n: &Node) -> Option<String> {
    own(n).or_else(|| {
        let parts: Vec<String> = spoken_below(n).into_iter().filter_map(own).collect();
        (!parts.is_empty()).then(|| parts.join(", "))
    })
}

/// The first element of the active window TalkBack would stop on: the first, in reading order, that
/// is operated or speaks for itself, has a box and takes accessibility focus. A list or scroller
/// that only holds others isn't one. The element that has the focus offers to clear it instead.
pub fn first_stop(frame: &ObserveFrame) -> Option<(&Window, &Node)> {
    let app = |w: &&Window| w.root.is_some() && matches!(w.kind.as_str(), "app" | "alert");
    let w = frame.windows.iter().filter(app).find(|w| w.active).or_else(|| frame.windows.iter().find(app))?;
    let stops = |n: &&Node| {
        let speaks = match operated(n) {
            true => spoken(n).is_some() || n.role == Role::TextField,
            false => n.label.as_deref().is_some_and(|l| !l.trim().is_empty()),
        };
        let holds = matches!(n.role, Role::List | Role::ScrollView | Role::Application) || has_flag(n, "scrollable");
        speaks
            && !holds
            && n.visible
            && n.bounds.is_some_and(|b| b.width > 0 && b.height > 0)
            && n.actions.iter().any(|a| matches!(a.as_str(), "accessibility_focus" | "clear_accessibility_focus"))
    };
    let n = w.root.as_ref()?.walk().into_iter().find(stops)?;
    Some((w, n))
}

/// What a reader says of an element, and the parts it is made of.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Announcement {
    pub label: Option<String>,
    /// The element's value: a field's text, a slider's position.
    pub value: Option<String>,
    /// Checked, on, selected, as the reader words it.
    pub state: Option<&'static str>,
    pub role: Option<&'static str>,
    pub disabled: Option<&'static str>,
    pub hint: Option<String>,
    pub text: String,
}

impl Announcement {
    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }
}

/// `text`, trimmed; `None` when there is nothing in it.
fn some(text: Option<&str>) -> Option<String> {
    text.map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned)
}

fn same(a: Option<&String>, b: Option<&String>) -> bool {
    matches!((a, b), (Some(a), Some(b)) if a.eq_ignore_ascii_case(b))
}

pub fn announcement(reader: Reader, n: &Node) -> Announcement {
    match reader {
        Reader::TalkBack => talkback(n),
        Reader::VoiceOver => voiceover(n),
    }
}

/// TalkBack's default order: state, name, role; then that it is disabled, and the element's hint. A
/// row that holds a switch speaks what it holds in tree order, as TalkBack 16 logs it for Settings'
/// "Use location, ON, Switch", and the switch's state and role are the row's.
fn talkback(n: &Node) -> Announcement {
    let native = |name: &str| some(n.native.get(name).and_then(Value::as_str));
    let role = match n.role {
        Role::Button => Some("Button"),
        Role::Switch => Some("Switch"),
        Role::Checkbox => Some("Checkbox"),
        Role::Radio => Some("Radio button"),
        Role::TextField => Some("Edit box"),
        Role::Slider => Some("Slider"),
        Role::Image => Some("Image"),
        Role::Link => Some("Link"),
        Role::Tab => Some("Tab"),
        _ if n.heading == Some(true) || n.role == Role::Heading => Some("Heading"),
        _ => None,
    };
    let label = spoken(n);
    // The node's own words for its state come before the framework's.
    let own_state = native("state_description");
    let state = match (n.checked, n.role) {
        _ if own_state.is_some() => None,
        (Some(true), Role::Switch) => Some("On"),
        (Some(false), Role::Switch) => Some("Off"),
        (Some(true), _) => Some("Checked"),
        (Some(false), _) => Some("Not checked"),
        (None, _) if n.selected == Some(true) => Some("Selected"),
        _ => None,
    };
    let field = n.role == Role::TextField;
    let value = own_state.clone().or_else(|| some(n.value.as_deref())).filter(|v| !same(Some(v), label.as_ref()));
    // An empty field shows its hint in place of text.
    let hint = some(n.hint.as_deref()).filter(|h| !same(Some(h), label.as_ref()) && !same(Some(h), value.as_ref()));
    let disabled = (n.enabled == Some(false)).then_some("Disabled");
    let held = if own(n).is_none() { spoken_below(n) } else { Vec::new() };
    let toggle = held.iter().find(|c| held_toggle(c)).filter(|_| n.checked.is_none() && own_state.is_none()).map(|c| talkback(c));
    let words = match &toggle {
        Some(_) => {
            held.iter().filter_map(|c| if held_toggle(c) { Some(talkback(c).text) } else { own(c) }).reduce(|a, b| format!("{a}, {b}"))
        }
        None => label.clone(),
    };
    let mut parts: Vec<String> = Vec::new();
    if own_state.is_some() {
        parts.extend(value.clone());
    }
    parts.extend(state.map(str::to_owned));
    if field {
        parts.extend(value.clone().filter(|_| own_state.is_none()));
        parts.extend(words);
    } else {
        parts.extend(words);
        parts.extend(value.clone().filter(|_| own_state.is_none()));
    }
    parts.extend(role.map(str::to_owned));
    parts.extend(disabled.map(str::to_owned));
    parts.extend(hint.clone());
    let (value, state, role) = match toggle {
        Some(t) => (value.or(t.value), state.or(t.state), role.or(t.role)),
        None => (value, state, role),
    };
    Announcement { label, value, state, role, disabled, hint, text: parts.join(", ") }
}

/// VoiceOver's order: "selected", the label, "dimmed", the value, the traits, the hint.
fn voiceover(n: &Node) -> Announcement {
    let traits = n.native.get("traits").and_then(Value::as_u64).unwrap_or(0);
    let is = |bit: u64| traits & bit != 0;
    let role = match n.role {
        Role::Switch => Some("switch button"),
        Role::Button if n.heading == Some(true) => Some("button, heading"),
        Role::Button => Some("button"),
        Role::Checkbox => Some("checkbox"),
        Role::Radio => Some("radio button"),
        Role::TextField if has_flag(n, "password") => Some("secure text field"),
        Role::TextField if is(trait_bit::SEARCH_FIELD) => Some("search field"),
        Role::TextField => Some("text field"),
        Role::Slider => Some("adjustable"),
        Role::Image => Some("image"),
        Role::Link => Some("link"),
        Role::Tab => Some("tab"),
        _ if n.heading == Some(true) || n.role == Role::Heading => Some("heading"),
        _ if is(trait_bit::ADJUSTABLE) => Some("adjustable"),
        _ if is(trait_bit::LINK) => Some("link"),
        _ if is(trait_bit::BUTTON) => Some("button"),
        _ => None,
    };
    let own = some(n.label.as_deref());
    let selected = n.selected == Some(true);
    let state = match n.checked {
        Some(true) if n.role == Role::Switch => Some("on"),
        Some(false) if n.role == Role::Switch => Some("off"),
        Some(true) => Some("checked"),
        Some(false) => Some("not checked"),
        None => selected.then_some("selected"),
    };
    // A switch's value is its state ("1", "0"): the state says it.
    let value = some(n.value.as_deref()).filter(|v| n.checked.is_none() && !same(Some(v), own.as_ref()));
    // An empty field's placeholder is spoken as its value.
    let placeholder = some(n.hint.as_deref()).filter(|h| n.role == Role::TextField && value.is_none() && !same(Some(h), own.as_ref()));
    let value = value.or(placeholder);
    let disabled = (n.enabled == Some(false)).then_some("dimmed");
    let hint = some(n.native.get(HINT).and_then(Value::as_str));
    let mut parts: Vec<String> = Vec::new();
    if selected {
        parts.push("selected".into());
    }
    parts.extend(own.clone());
    parts.extend(disabled.map(str::to_owned));
    parts.extend(value.clone());
    parts.extend(state.filter(|s| *s != "selected").map(str::to_owned));
    parts.extend(role.map(str::to_owned));
    parts.extend(hint.clone());
    Announcement { label: own, value, state, role, disabled, hint, text: parts.join(", ") }
}

/// The focused element as the answer gives it: the node as `act` addresses it, and what the reader
/// says of it.
pub fn describe(reader: Reader, w: &Window, n: &Node) -> Value {
    let a = announcement(reader, n);
    json!({
        "window": w.id,
        "key": n.key,
        "role": n.role,
        "identifier": n.identifier,
        "bounds": n.bounds,
        "announcement": a.text,
        "label": a.label,
        "value": a.value,
        "state": a.state,
        "spoken_role": a.role,
        "disabled": a.disabled.is_some(),
        "hint": a.hint,
    })
}

// ----- iOS: the helper's `reader_focus` -----------------------------------------------------------

/// The helper's request for the element of its last read that has the screen reader's focus, which it
/// looks for no longer than `within`.
pub fn focus_request(within: Duration) -> Vec<u8> {
    json!({"op": "reader_focus", "timeout_ms": within.as_millis() as u64}).to_string().into_bytes()
}

/// How the elements of one process answered the helper's question.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Asked {
    pub pid: i32,
    /// The elements the read has of it.
    pub elements: u64,
    /// Those that said whether the focus is on them.
    pub answered: u64,
    /// The last AX error of one that didn't; 0 when there was none.
    pub ax_error: i64,
}

/// The helper's answer: which element of its last read has the reader's focus.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IosFocus {
    /// The element's identity, as `native.ax_id` holds it; `None` when no element said it has it.
    pub ax_id: Option<String>,
    /// The element's own accessibility hint.
    pub hint: Option<String>,
    pub processes: Vec<Asked>,
    /// Whether the time ran out before every element was asked.
    pub late: bool,
}

impl IosFocus {
    /// Why "no element of the read `o` has the focus" can't be said, when an element that may have it
    /// didn't answer. SpringBoard's elements behind an app don't count: the app is in front of them.
    pub fn unread(&self, o: &Observation) -> Option<String> {
        if self.ax_id.is_some() {
            return None;
        }
        let app = o.windows.iter().any(|w| w.kind == WindowKind::Application);
        let behind = |pid: i32| {
            let mut own = o.windows.iter().filter(|w| w.pid == pid).peekable();
            app && own.peek().is_some() && own.all(|w| w.kind == WindowKind::System)
        };
        let p = self.processes.iter().find(|p| p.answered < p.elements && !behind(p.pid))?;
        let name = o.windows.iter().find(|w| w.pid == p.pid).and_then(|w| w.bundle_id.clone());
        Some(format!(
            "{} of the {} elements of {} didn't answer whether VoiceOver's focus is on them ({}AX error {})",
            p.elements - p.answered,
            p.elements,
            name.unwrap_or_else(|| format!("process {}", p.pid)),
            if self.late { "the time ran out; " } else { "" },
            p.ax_error
        ))
    }
}

/// Reads the helper's `reader_focus` answer. Whether no `ax_id` means that nothing has the focus is
/// [`IosFocus::unread`]'s to say.
pub fn parse_focus(body: &[u8]) -> Result<IosFocus, String> {
    let v: Value = serde_json::from_slice(body).map_err(|e| format!("the helper's reader_focus answer isn't JSON: {e}"))?;
    match v.get("t").and_then(Value::as_str) {
        Some("reader_focus") => {}
        Some("error") => return Err(format!("the accessibility helper: {}", v["message"].as_str().unwrap_or("no message"))),
        _ => return Err("the helper answered reader_focus with something else".into()),
    }
    let text = |name: &str| some(v.get(name).and_then(Value::as_str));
    let process = |p: &Value| {
        Some(Asked {
            pid: i32::try_from(p["pid"].as_i64()?).ok()?,
            elements: p["elements"].as_u64()?,
            answered: p["answered"].as_u64()?,
            ax_error: p["ax_error"].as_i64()?,
        })
    };
    let processes: Option<Vec<Asked>> = v["processes"].as_array().and_then(|l| l.iter().map(process).collect());
    let processes = processes.ok_or("the helper's reader_focus answer doesn't say how each process answered")?;
    let ax_id = text("ax");
    if ax_id.is_none() && processes.is_empty() {
        return Err("the read before it held no element to ask".into());
    }
    Ok(IosFocus { ax_id, hint: text("hint"), processes, late: v["late"] == true })
}

/// Marks the element `focus` names in the read `o` as Android's reader marks TalkBack's
/// ([`FOCUS_FLAG`]), with its identity ([`ELEMENT`]) and hint; whether the read holds it.
pub fn mark_focus(o: &mut Observation, focus: &IosFocus) -> bool {
    fn mark(n: &mut A11yNode, ax_id: &str, hint: Option<&str>) -> bool {
        if n.native.get("ax_id").and_then(Value::as_str) == Some(ax_id) {
            let flags = n.native.entry("flags".into()).or_insert_with(|| json!([]));
            if let Some(flags) = flags.as_array_mut() {
                flags.push(json!(FOCUS_FLAG));
            }
            n.native.insert(ELEMENT.into(), json!(ax_id));
            if let Some(hint) = hint {
                n.native.insert(HINT.into(), json!(hint));
            }
            return true;
        }
        n.children.iter_mut().any(|c| mark(c, ax_id, hint))
    }
    let Some(ax_id) = &focus.ax_id else { return false };
    o.windows.iter_mut().any(|w| mark(&mut w.root, ax_id, focus.hint.as_deref()))
}

#[cfg(test)]
#[path = "screen_reader_tests.rs"]
mod tests;
