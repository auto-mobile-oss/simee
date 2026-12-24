//! Node and global actions through the observe reader (#2115): what `act`, `global_action` and
//! `hit_test` send to Android's UiAutomation server (`crates/sim-android/native/SimeeUi.java`) and
//! read back, checked here so the server only resolves and performs.
//!
//! - [`Act`]: an accessibility action on one node, addressed as the wire format addresses it
//!   (`docs/observe.md` "Keys"): a window id and a node key. Its name is one an observe frame's
//!   `actions` lists (Android's names in snake case, or `custom:<label>` / `custom:<id>`), or
//!   `clear_text`, which is `set_text` with no text. Its arguments are checked against the action
//!   ([`NODE_ACTIONS`]) and sent as the typed `Bundle` entries the framework reads, so the server
//!   holds no argument rules of its own.
//! - [`Global`]: a global action ([`GLOBAL_ACTIONS`]), by `AccessibilityService`'s stable id.
//! - [`Acted`]: the server's answer, whether the framework accepted the action and whether the
//!   node offered it. A key the window no longer holds is the server's `stale` error. A key names a
//!   View, and a list that recycles its rows (RecyclerView, ListView, Compose's lazy lists) keeps
//!   the View's key when it rebinds it to other data, so an [`Act`] may carry `expect` (the node's
//!   `label`, `value` or `identifier` as observe gave them), which the server checks before it
//!   performs: a node that no longer matches is `stale` too.
//! - [`hit_test`]: the node an observe frame shows at a screen pixel.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::Role;
use super::wire::{Node, ObserveFrame, Window};

/// The largest request the server reads (its `MAX_REQUEST`): room for a long `set_text`.
pub const MAX_REQUEST: usize = 1 << 20;

/// One argument an action takes: its name in `args`, the `Bundle` key the framework reads, and its type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ArgSpec {
    pub name: &'static str,
    pub bundle_key: &'static str,
    pub kind: ArgKind,
    pub required: bool,
}

/// A `Bundle` entry's type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArgKind {
    /// `putCharSequence`.
    Text,
    /// `putString`.
    Str,
    /// `putInt`.
    Int,
    /// `putFloat`.
    Float,
    /// `putBoolean`.
    Bool,
    /// `putInt` of a movement granularity, by name or number ([`GRANULARITIES`]).
    Granularity,
    /// `putInt` of a `View.FOCUS_*` direction, by name ([`DIRECTIONS`]).
    Direction,
}

impl ArgKind {
    /// The type the server puts: `chars`, `string`, `int`, `float` or `bool`.
    fn bundle_type(self) -> &'static str {
        match self {
            ArgKind::Text => "chars",
            ArgKind::Str => "string",
            ArgKind::Int | ArgKind::Granularity | ArgKind::Direction => "int",
            ArgKind::Float => "float",
            ArgKind::Bool => "bool",
        }
    }
}

const fn arg(name: &'static str, bundle_key: &'static str, kind: ArgKind, required: bool) -> ArgSpec {
    ArgSpec { name, bundle_key, kind, required }
}

const TEXT: ArgSpec = arg("text", "ACTION_ARGUMENT_SET_TEXT_CHARSEQUENCE", ArgKind::Text, true);
const START: ArgSpec = arg("start", "ACTION_ARGUMENT_SELECTION_START_INT", ArgKind::Int, true);
const END: ArgSpec = arg("end", "ACTION_ARGUMENT_SELECTION_END_INT", ArgKind::Int, true);
const GRANULARITY: ArgSpec = arg("granularity", "ACTION_ARGUMENT_MOVEMENT_GRANULARITY_INT", ArgKind::Granularity, true);
const EXTEND: ArgSpec = arg("extend_selection", "ACTION_ARGUMENT_EXTEND_SELECTION_BOOLEAN", ArgKind::Bool, false);
const ELEMENT: ArgSpec = arg("element", "ACTION_ARGUMENT_HTML_ELEMENT_STRING", ArgKind::Str, false);
const ROW: ArgSpec = arg("row", "android.view.accessibility.action.ARGUMENT_ROW_INT", ArgKind::Int, true);
const COLUMN: ArgSpec = arg("column", "android.view.accessibility.action.ARGUMENT_COLUMN_INT", ArgKind::Int, true);
const PROGRESS: ArgSpec = arg("value", "android.view.accessibility.action.ARGUMENT_PROGRESS_VALUE", ArgKind::Float, true);
const MOVE_X: ArgSpec = arg("x", "ACTION_ARGUMENT_MOVE_WINDOW_X", ArgKind::Int, true);
const MOVE_Y: ArgSpec = arg("y", "ACTION_ARGUMENT_MOVE_WINDOW_Y", ArgKind::Int, true);
const DIRECTION: ArgSpec = arg("direction", "android.view.accessibility.action.ARGUMENT_DIRECTION_INT", ArgKind::Direction, true);
const HOLD: ArgSpec =
    arg("duration_ms", "android.view.accessibility.action.ARGUMENT_PRESS_AND_HOLD_DURATION_MILLIS_INT", ArgKind::Int, false);

/// The standard node actions the server knows by name (its `ACTIONS` table, which an observe
/// frame's `actions` lists) and the arguments each takes. Any other name must be `custom:...`.
pub const NODE_ACTIONS: &[(&str, &[ArgSpec])] = &[
    ("focus", &[]),
    ("clear_focus", &[]),
    ("select", &[]),
    ("clear_selection", &[]),
    ("click", &[]),
    ("long_click", &[]),
    ("accessibility_focus", &[]),
    ("clear_accessibility_focus", &[]),
    ("next_at_movement_granularity", &[GRANULARITY, EXTEND]),
    ("previous_at_movement_granularity", &[GRANULARITY, EXTEND]),
    ("next_html_element", &[ELEMENT]),
    ("previous_html_element", &[ELEMENT]),
    ("scroll_forward", &[]),
    ("scroll_backward", &[]),
    ("copy", &[]),
    ("paste", &[]),
    ("cut", &[]),
    ("set_selection", &[START, END]),
    ("expand", &[]),
    ("collapse", &[]),
    ("dismiss", &[]),
    ("set_text", &[TEXT]),
    ("show_on_screen", &[]),
    ("scroll_to_position", &[ROW, COLUMN]),
    ("scroll_up", &[]),
    ("scroll_left", &[]),
    ("scroll_down", &[]),
    ("scroll_right", &[]),
    ("context_click", &[]),
    ("set_progress", &[PROGRESS]),
    ("move_window", &[MOVE_X, MOVE_Y]),
    ("show_tooltip", &[]),
    ("hide_tooltip", &[]),
    ("page_up", &[]),
    ("page_down", &[]),
    ("page_left", &[]),
    ("page_right", &[]),
    ("press_and_hold", &[HOLD]),
    ("ime_enter", &[]),
    ("drag_start", &[]),
    ("drag_drop", &[]),
    ("drag_cancel", &[]),
    ("show_text_suggestions", &[]),
    ("scroll_in_direction", &[DIRECTION]),
];

/// `set_text` with no text: the field emptied.
pub const CLEAR_TEXT: &str = "clear_text";

/// Movement granularities by name (`AccessibilityNodeInfo.MOVEMENT_GRANULARITY_*`).
pub const GRANULARITIES: &[(&str, i64)] = &[("character", 1), ("word", 2), ("line", 4), ("paragraph", 8), ("page", 16)];

/// `scroll_in_direction`'s directions (`View.FOCUS_*`).
pub const DIRECTIONS: &[(&str, i64)] = &[("backward", 1), ("forward", 2), ("left", 17), ("up", 33), ("right", 66), ("down", 130)];

/// Global actions: the name `global_action` takes, `AccessibilityService.GLOBAL_ACTION_*`'s id,
/// and the first API level that has it (an older device answers `accepted: false`).
pub const GLOBAL_ACTIONS: &[(&str, i32, u32)] = &[
    ("back", 1, 16),
    ("home", 2, 16),
    ("recents", 3, 16),
    ("notifications", 4, 16),
    ("quick_settings", 5, 17),
    ("power_dialog", 6, 21),
    ("toggle_split_screen", 7, 24),
    ("lock_screen", 8, 28),
    ("take_screenshot", 9, 28),
    ("keycode_headsethook", 10, 31),
    ("accessibility_button", 11, 31),
    ("accessibility_button_chooser", 12, 31),
    ("accessibility_shortcut", 13, 31),
    ("accessibility_all_apps", 14, 31),
    ("dismiss_notification_shade", 15, 31),
    ("dpad_up", 16, 33),
    ("dpad_down", 17, 33),
    ("dpad_left", 18, 33),
    ("dpad_right", 19, 33),
    ("dpad_center", 20, 33),
    ("menu", 21, 36),
    ("media_play_pause", 22, 36),
];

/// An action on one node, checked: what the server is sent.
#[derive(Clone, Debug, PartialEq)]
pub struct Act {
    pub window: i64,
    pub key: String,
    /// The action as asked (`clear_text` stays `clear_text` here).
    pub action: String,
    /// The action the server performs: `set_text` for `clear_text`, otherwise `action`.
    pub performs: String,
    /// The `Bundle` entries: `{key, type, value}`.
    pub bundle: Vec<Value>,
    /// What the node must still show to be acted on ([`EXPECT_FIELDS`] to a string or null), or
    /// `None` to act on whatever node the key names now.
    pub expect: Option<Map<String, Value>>,
    /// Hold the answer until the screen has gone quiet after the action, or `None` to answer at once.
    pub quiet: Option<Quiet>,
}

/// How long the server holds an accepted action's answer (#4559), as AutoMobile's CtrlProxy does
/// after a node action (`NodeActionController.kt`, `HierarchyDebouncer.kt`): up to `first_ms` for
/// the first accessibility event that changes the screen, then until none has come for `quiet_ms`,
/// `cap_ms` after the action at the latest.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Quiet {
    pub first_ms: u64,
    pub quiet_ms: u64,
    pub cap_ms: u64,
}

/// AutoMobile's `HierarchyQuiescence.POLL_MS`: no event for this long is a quiet screen.
pub const QUIET_MS: u64 = 50;
/// AutoMobile's `HierarchyQuiescence.TIMEOUT_MS`: the longest it holds an answer.
pub const QUIET_CAP_MS: u64 = 500;

impl Quiet {
    /// AutoMobile's debounce with `first_ms` for the first event (its own is 200), inside `budget_ms`.
    pub fn within(first_ms: u64, budget_ms: u64) -> Quiet {
        Quiet { first_ms: first_ms.min(budget_ms), quiet_ms: QUIET_MS, cap_ms: QUIET_CAP_MS.max(first_ms).min(budget_ms) }
    }
}

/// The node fields `expect` may name: an observe frame's `label`, `value` and `identifier`.
pub const EXPECT_FIELDS: &[&str] = &["label", "value", "identifier"];

impl Act {
    /// Checks `action` and its `args` (an object, or null for none) for the node `key` of `window`.
    pub fn new(window: i64, key: &str, action: &str, args: &Value) -> Result<Act, String> {
        if key.is_empty() {
            return Err("`key` is empty: pass a node's `key` from observe or watch".into());
        }
        let args = match args {
            Value::Null => Map::new(),
            Value::Object(m) => m.clone(),
            other => return Err(format!("`args` must be an object, not {}", json_type(other))),
        };
        let (performs, specs): (&str, &[ArgSpec]) = if action == CLEAR_TEXT {
            ("set_text", &[])
        } else if let Some(rest) = action.strip_prefix("custom:") {
            if rest.is_empty() {
                return Err(
                    "`custom:` needs the action's label or numeric id, as observe lists it (`custom:Archive`, `custom:2131230800`)".into(),
                );
            }
            (action, &[])
        } else {
            match NODE_ACTIONS.iter().find(|(name, _)| *name == action) {
                Some((name, specs)) => (*name, *specs),
                None => {
                    return Err(format!(
                        "unknown action `{action}`: one a node's `actions` lists ({}), `{CLEAR_TEXT}`, or `custom:<label>` / `custom:<id>`",
                        NODE_ACTIONS.iter().map(|(n, _)| *n).collect::<Vec<_>>().join(", ")
                    ));
                }
            }
        };
        if let Some(extra) = args.keys().find(|k| !specs.iter().any(|s| s.name == k.as_str())) {
            let takes = if specs.is_empty() { "none".to_owned() } else { specs.iter().map(|s| s.name).collect::<Vec<_>>().join(", ") };
            return Err(format!("`{action}` takes no argument `{extra}` (its arguments: {takes})"));
        }
        let mut bundle = Vec::new();
        if action == CLEAR_TEXT {
            bundle.push(json!({"key": TEXT.bundle_key, "type": "chars", "value": ""}));
        }
        for spec in specs {
            let Some(v) = args.get(spec.name).filter(|v| !v.is_null()) else {
                if spec.required {
                    return Err(format!("`{action}` needs `args.{}`", spec.name));
                }
                continue;
            };
            let value = arg_value(action, spec, v)?;
            bundle.push(json!({"key": spec.bundle_key, "type": spec.kind.bundle_type(), "value": value}));
        }
        Ok(Act { window, key: key.to_owned(), action: action.to_owned(), performs: performs.to_owned(), bundle, expect: None, quiet: None })
    }

    /// Guards the action with what the node must still show (`expect`: an object of
    /// [`EXPECT_FIELDS`], each a string or null as observe gave it; null or absent for no guard).
    /// The server compares each named field with the node the key names now and answers `stale`
    /// on any difference, so a recycled row bound to other data isn't acted on.
    pub fn expecting(mut self, expect: &Value) -> Result<Act, String> {
        let fields = match expect {
            Value::Null => return Ok(self),
            Value::Object(m) => m,
            other => return Err(format!("`expect` must be an object of {}, not {}", EXPECT_FIELDS.join(", "), json_type(other))),
        };
        if fields.is_empty() {
            return Err(format!("`expect` is empty: name one or more of {} as observe gave them", EXPECT_FIELDS.join(", ")));
        }
        for (name, v) in fields {
            if !EXPECT_FIELDS.contains(&name.as_str()) {
                return Err(format!("`expect` has no field `{name}`: it takes {}", EXPECT_FIELDS.join(", ")));
            }
            if !matches!(v, Value::String(_) | Value::Null) {
                return Err(format!("`expect.{name}` must be a string or null, as observe gives it"));
            }
        }
        self.expect = Some(fields.clone());
        Ok(self)
    }

    /// The request frame's JSON: `{op: "act", window, key, action, bundle, expect?, quiet?}`.
    pub fn request(&self) -> Value {
        let mut r = json!({"op": "act", "window": self.window, "key": self.key, "action": self.performs, "bundle": self.bundle});
        if let Some(expect) = &self.expect {
            r["expect"] = Value::Object(expect.clone());
        }
        if let Some(q) = &self.quiet {
            r["quiet"] = json!({"first_ms": q.first_ms, "quiet_ms": q.quiet_ms, "cap_ms": q.cap_ms});
        }
        r
    }
}

/// A JSON value's type name, for errors: a caller's value may be a secret and is never echoed.
fn json_type(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "a boolean",
        Value::Number(_) => "a number",
        Value::String(_) => "a string",
        Value::Array(_) => "an array",
        Value::Object(_) => "an object",
    }
}

fn arg_value(action: &str, spec: &ArgSpec, v: &Value) -> Result<Value, String> {
    let bad = |want: &str| format!("`{action}`'s `args.{}` must be {want}, not {}", spec.name, json_type(v));
    Ok(match spec.kind {
        ArgKind::Text | ArgKind::Str => Value::String(v.as_str().ok_or_else(|| bad("a string"))?.to_owned()),
        ArgKind::Int => {
            let n = v.as_i64().ok_or_else(|| bad("a whole number"))?;
            i32::try_from(n).map_err(|_| bad("a 32-bit whole number"))?.into()
        }
        ArgKind::Float => {
            let f = v.as_f64().filter(|f| f.is_finite()).ok_or_else(|| bad("a number"))?;
            json!(f)
        }
        ArgKind::Bool => v.as_bool().ok_or_else(|| bad("true or false"))?.into(),
        ArgKind::Granularity => named(v, GRANULARITIES, true).ok_or_else(|| bad(&one_of(GRANULARITIES)))?.into(),
        ArgKind::Direction => named(v, DIRECTIONS, false).ok_or_else(|| bad(&one_of(DIRECTIONS)))?.into(),
    })
}

/// A name from `table`, or (with `numbers`) one of its values.
fn named(v: &Value, table: &[(&str, i64)], numbers: bool) -> Option<i64> {
    match v {
        Value::String(s) => table.iter().find(|(n, _)| n == s).map(|(_, id)| *id),
        Value::Number(_) if numbers => v.as_i64().filter(|n| table.iter().any(|(_, id)| id == n)),
        _ => None,
    }
}

fn one_of(table: &[(&str, i64)]) -> String {
    format!("one of {}", table.iter().map(|(n, _)| *n).collect::<Vec<_>>().join(", "))
}

/// A global action, checked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Global {
    pub action: &'static str,
    pub id: i32,
    pub min_api: u32,
}

impl Global {
    pub fn new(action: &str) -> Result<Global, String> {
        GLOBAL_ACTIONS.iter().find(|(name, ..)| *name == action).map(|&(action, id, min_api)| Global { action, id, min_api }).ok_or_else(
            || {
                format!(
                    "unknown global action `{action}`: one of {}",
                    GLOBAL_ACTIONS.iter().map(|(n, ..)| *n).collect::<Vec<_>>().join(", ")
                )
            },
        )
    }

    /// The request frame's JSON: `{op: "global", action, id}`.
    pub fn request(&self) -> Value {
        json!({"op": "global", "action": self.action, "id": self.id})
    }
}

/// The server's answer to `act` or `global`: `{t: "acted", accepted, offered?, held?}`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Acted {
    /// Whether the framework accepted the action (`performAction` / `performGlobalAction`).
    pub accepted: bool,
    /// For a node action: whether the node listed it among its actions. A global action has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offered: Option<bool>,
    /// How the answer was held, when [`Act::quiet`] asked and the action was accepted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held: Option<Held>,
}

/// What a held answer waited for (#4559).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Held {
    /// From the action's return to the answer.
    pub ms: u64,
    /// An event changed the screen after the action.
    pub changed: bool,
    /// The screen was quiet at the end (nothing changed it at all, included); false when the cap ended it.
    pub quiet: bool,
}

/// The node an observe frame shows at the pixel (`x`, `y`) of `display`, and its window: the
/// topmost window (highest `layer`) on that display whose bounds hold the pixel and that has a
/// tree, then that tree's deepest node holding it, the later of overlapping siblings on top. On
/// Android, a node it says isn't visible to the user (its `native.flags` lacks `visible_to_user`)
/// is passed over with its subtree; an iOS node's `flags` aren't that reader's (a secure field
/// carries `password` alone, #4494), so none is passed over for them (#4508). An iOS element marked
/// `native.duplicate_of`, a copy of another (#4453), is passed over too. `None` when no window's
/// tree holds the pixel. In an iOS window what draws nothing and takes no touch (`Blank`) answers
/// only where nothing else does (#4749).
pub fn hit_test(frame: &ObserveFrame, display: i64, x: i32, y: i32) -> Option<(&Window, &Node)> {
    let mut windows: Vec<&Window> =
        frame.windows.iter().filter(|w| w.display == display && w.root.is_some() && w.bounds.contains(x, y)).collect();
    // Highest layer first; among equal layers, the one listed first (Android lists top first).
    windows.sort_by_key(|w| std::cmp::Reverse(w.layer));
    let ios = frame.platform == "ios";
    windows.into_iter().find_map(|w| {
        let root = w.root.as_ref()?;
        let nothing = ios.then_some(Blank { window: w.bounds, under: false });
        deepest(root, x, y, ios, nothing).or_else(|| deepest(root, x, y, ios, None)).map(|n| (w, n))
    })
}

/// The classes UIKit lays over an iOS app's content that hand on every touch not on their contents.
const PASS_THROUGH: [&str; 2] = ["_UITouchPassthroughView", "_UIFloatingBarContainerView"];

/// The groups with no actions that a hit test of an iOS window looks past: one as large as the window
/// (a container, as `ios_act::press_point` has it), a pass-through view, and the unlabeled ones in
/// one (iOS 27.2's Settings has a floating bar's container, labeled "Toolbar", over its whole list).
#[derive(Clone, Copy)]
struct Blank {
    window: super::Bounds,
    /// In a pass-through view.
    under: bool,
}

impl Blank {
    fn passes(node: &Node) -> bool {
        node.native.get("class").and_then(Value::as_str).is_some_and(|c| PASS_THROUGH.contains(&c))
    }

    fn is(self, node: &Node) -> bool {
        let unlabeled = node.label.as_deref().is_none_or(str::is_empty);
        node.role == Role::Group
            && node.actions.is_empty()
            && (node.bounds == Some(self.window) || Blank::passes(node) || self.under && unlabeled)
    }
}

/// Whether the pixel (`x`, `y`) is on `display`'s screen: an error naming the size when it is
/// off it, so a point nobody can touch isn't answered as "nothing there". A frame that doesn't
/// list the display has no size to check against, and passes.
pub fn check_point_on_display(frame: &ObserveFrame, display: i64, x: i32, y: i32) -> Result<(), String> {
    match frame.displays.iter().find(|d| d.id == display) {
        Some(d) if x < 0 || y < 0 || x >= d.width || y >= d.height => Err(format!(
            "({x}, {y}) is outside display {display}, which is {}x{} pixels: x is 0 to {} and y is 0 to {}",
            d.width,
            d.height,
            d.width - 1,
            d.height - 1
        )),
        _ => Ok(()),
    }
}

fn visible(node: &Node, ios: bool) -> bool {
    // A copy of another element (iOS lists some twice, #4453) doesn't answer: the original does.
    if node.native.contains_key(super::ios_dupes::DUPLICATE_OF) {
        return false;
    }
    match node.native.get("flags").and_then(Value::as_array) {
        Some(flags) if !ios => flags.iter().any(|f| f == "visible_to_user"),
        _ => true,
    }
}

/// The deepest visible node of `node`'s tree holding the pixel, past what `skip` looks past.
fn deepest(node: &Node, x: i32, y: i32, ios: bool, skip: Option<Blank>) -> Option<&Node> {
    if !visible(node, ios) {
        return None;
    }
    match node.bounds {
        Some(b) if !b.contains(x, y) => return None,
        _ => {}
    }
    let inner = skip.map(|b| Blank { under: b.under || Blank::passes(node), ..b });
    if let Some(hit) = node.children.iter().rev().find_map(|c| deepest(c, x, y, ios, inner)) {
        return Some(hit);
    }
    // A node without a box (a grouping container) is never the answer itself.
    node.bounds.filter(|_| !skip.is_some_and(|b| b.is(node))).map(|_| node)
}

#[cfg(test)]
#[path = "act_tests.rs"]
mod tests;
