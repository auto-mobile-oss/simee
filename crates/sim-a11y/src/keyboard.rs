//! The software keyboard's state in an observe frame (#2431, `docs/observe.md` "Keyboard"): whether
//! it is shown, its layout and its return key, read from what the frame already holds, so both
//! platforms and both forms of a frame (an observe frame's JSON, a receiver's `wire::Frame`) give
//! the same answer.
//!
//! - `shown`: a window of kind `keyboard` is on screen (Android `TYPE_INPUT_METHOD`, iOS the
//!   `UIRemoteKeyboardWindow`) with a non-empty box; on iOS its keyboard element must also be in
//!   the window's box, since a hidden keyboard stays in the window, moved below the screen.
//! - `type`: the layout. Android: the focused field's `native.input_type` (`InputType`'s class and
//!   variation). iOS: the keys the keyboard shows (a text keyboard has a plane key, `more`; a
//!   number or phone pad has none), since iOS doesn't expose a field's `keyboardType` (the
//!   helper's attributes, traits included, are the same for every type, #2821). Only a text
//!   keyboard's letters plane tells `email` and `url` from `text`: its other planes read `text`.
//! - `return_key`: the return key's kind (`return`, `go`, `search`, `send`, `done`, `next`...),
//!   lowercased; `return_label` its label as the keyboard shows it. iOS: the key whose identifier is
//!   one of `UIReturnKeyType`'s titles (the identifier is the same in every language; the label is
//!   the translation). Android: the IME's action key, when the IME exposes its keys to
//!   accessibility: Gboard's (`<package>:id/key_pos_ime_action`, on API 36's Google APIs images)
//!   gives only its translated label, so the kind is read from English labels and is `null` in
//!   another language, `return_label` still set.
//!
//! With no keyboard shown every field but `shown` is null.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// The keyboard's layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Layout {
    Text,
    Number,
    Decimal,
    Phone,
    Email,
    Url,
    Datetime,
}

/// The envelope's `keyboard`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Keyboard {
    pub shown: bool,
    /// The keyboard window's id.
    #[serde(default)]
    pub window: Option<i64>,
    #[serde(default, rename = "type")]
    pub layout: Option<Layout>,
    #[serde(default)]
    pub return_key: Option<String>,
    #[serde(default)]
    pub return_label: Option<String>,
}

/// What [`state`] reads: the platform, the topmost keyboard window (its id, box and nodes' fields,
/// pre-order) and the fields of the node with input focus.
pub struct View<'a> {
    pub platform: &'a str,
    pub keyboard: Option<KeyboardWindow<'a>>,
    pub focused: Option<&'a Map<String, Value>>,
}

pub struct KeyboardWindow<'a> {
    pub id: i64,
    pub bounds: Option<&'a Value>,
    pub nodes: Vec<&'a Map<String, Value>>,
}

/// `UIReturnKeyType`'s titles, as iOS keyboards give them in the return key's identifier.
const IOS_RETURN_KEYS: [&str; 12] =
    ["Return", "Go", "Google", "Join", "Next", "Route", "Search", "Send", "Yahoo", "Done", "Emergency call", "Continue"];

/// The keyboard's state in `v`.
pub fn state(v: &View) -> Keyboard {
    let Some(kb) = v.keyboard.as_ref().filter(|k| has_area(k.bounds)) else { return Keyboard::default() };
    if v.platform == "ios" {
        // The window outlives the keyboard: a hidden keyboard (a hardware key typed, or the field
        // let go) is moved below the screen, and a torn-down one is gone from the window.
        let board = kb
            .nodes
            .iter()
            .find(|n| automation_type(n) == Some(KEYBOARD))
            .or_else(|| kb.nodes.iter().find(|n| automation_type(n) == Some(KEY)));
        if !board.is_some_and(|b| overlap(b.get("bounds"), kb.bounds)) {
            return Keyboard::default();
        }
    }
    let (layout, ret) = if v.platform == "ios" {
        (Some(ios_layout(&kb.nodes)), ios_return_key(&kb.nodes))
    } else {
        (v.focused.and_then(android_layout), android_return_key(&kb.nodes))
    };
    let (return_key, return_label) = ret.unwrap_or_default();
    Keyboard { shown: true, window: Some(kb.id), layout, return_key, return_label }
}

/// [`state`] of an observe frame's JSON.
pub fn of_frame(frame: &Value) -> Keyboard {
    let platform = frame.get("platform").and_then(Value::as_str).unwrap_or_default();
    let windows = frame.get("windows").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
    let keyboard = windows.iter().find(|w| w.get("kind").and_then(Value::as_str) == Some("keyboard")).map(|w| {
        let mut nodes = Vec::new();
        if let Some(root) = w.get("root") {
            collect(root, &mut nodes);
        }
        KeyboardWindow { id: w.get("id").and_then(Value::as_i64).unwrap_or_default(), bounds: w.get("bounds"), nodes }
    });
    let focused = frame.get("focus").filter(|f| !f.is_null()).and_then(|f| {
        let window = f.get("window").and_then(Value::as_i64)?;
        let key = f.get("node").and_then(Value::as_str)?;
        let w = windows.iter().find(|w| w.get("id").and_then(Value::as_i64) == Some(window))?;
        find(w.get("root")?, key)
    });
    state(&View { platform, keyboard, focused })
}

/// The top edge of a shown keyboard in an observe frame, in the frame's pixels: where a touch
/// stops landing on content and starts landing on keys (#4198). iOS: the keyboard element's top,
/// raised to its input assistant bar's (the predictions, `SystemInputAssistantView`) when that sits
/// above it, since the keyboard window itself covers the whole screen. Android: the IME window's
/// top. `None` with no keyboard shown.
pub fn top(frame: &Value) -> Option<i64> {
    let k = of_frame(frame);
    let id = k.window.filter(|_| k.shown)?;
    let windows = frame.get("windows").and_then(Value::as_array)?;
    let window = windows.iter().find(|w| w.get("id").and_then(Value::as_i64) == Some(id))?;
    if frame.get("platform").and_then(Value::as_str) != Some("ios") {
        return Some(edges(window.get("bounds")).1);
    }
    let mut nodes = Vec::new();
    collect(window.get("root")?, &mut nodes);
    let board =
        nodes.iter().find(|n| automation_type(n) == Some(KEYBOARD)).or_else(|| nodes.iter().find(|n| automation_type(n) == Some(KEY)))?;
    let board_top = edges(board.get("bounds")).1;
    let assistant = nodes
        .iter()
        .filter(|n| text(n, "identifier") == Some("SystemInputAssistantView") && has_area(n.get("bounds")))
        .map(|n| edges(n.get("bounds")))
        // Directly above the keyboard (touching or overlapping it), not a bar elsewhere.
        .filter(|&(_, t, _, b)| t < board_top && b >= board_top)
        .map(|(_, t, _, _)| t)
        .min();
    Some(assistant.unwrap_or(board_top))
}

fn collect<'a>(n: &'a Value, out: &mut Vec<&'a Map<String, Value>>) {
    let Some(m) = n.as_object() else { return };
    out.push(m);
    for c in m.get("children").and_then(Value::as_array).into_iter().flatten() {
        collect(c, out);
    }
}

fn find<'a>(n: &'a Value, key: &str) -> Option<&'a Map<String, Value>> {
    let m = n.as_object()?;
    if m.get("key").and_then(Value::as_str) == Some(key) {
        return Some(m);
    }
    m.get("children").and_then(Value::as_array)?.iter().find_map(|c| find(c, key))
}

fn edges(bounds: Option<&Value>) -> (i64, i64, i64, i64) {
    let n = |name: &str| bounds.and_then(|b| b.get(name)).and_then(Value::as_i64).unwrap_or(0);
    let (x, y) = (n("x"), n("y"));
    (x, y, x + n("width").max(0), y + n("height").max(0))
}

fn has_area(bounds: Option<&Value>) -> bool {
    let (l, t, r, b) = edges(bounds);
    r > l && b > t
}

/// Whether two boxes share some area.
fn overlap(a: Option<&Value>, b: Option<&Value>) -> bool {
    let (al, at, ar, ab) = edges(a);
    let (bl, bt, br, bb) = edges(b);
    al.max(bl) < ar.min(br) && at.max(bt) < ab.min(bb)
}

/// `XCUIElementType`s: the keyboard and a key.
const KEYBOARD: i64 = 19;
const KEY: i64 = 20;

fn automation_type(n: &Map<String, Value>) -> Option<i64> {
    n.get("native")?.get("automation_type")?.as_i64()
}

fn text<'a>(n: &'a Map<String, Value>, name: &str) -> Option<&'a str> {
    n.get(name).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
}

/// `InputType`'s class and variation as a layout; `None` when the field has no input type.
pub fn android_layout(focused: &Map<String, Value>) -> Option<Layout> {
    let it = focused.get("native")?.get("input_type")?.as_u64()?;
    const CLASS: u64 = 0xf;
    const VARIATION: u64 = 0xff0;
    const NUMBER_FLAG_DECIMAL: u64 = 0x2000;
    Some(match it & CLASS {
        1 => match it & VARIATION {
            // URI; EMAIL_ADDRESS and WEB_EMAIL_ADDRESS.
            0x10 => Layout::Url,
            0x20 | 0xd0 => Layout::Email,
            _ => Layout::Text,
        },
        2 if it & NUMBER_FLAG_DECIMAL != 0 => Layout::Decimal,
        2 => Layout::Number,
        3 => Layout::Phone,
        4 => Layout::Datetime,
        _ => return None,
    })
}

/// A key's label (its identifier when it has none).
fn key_labels<'a>(nodes: &[&'a Map<String, Value>]) -> Vec<(&'a str, Option<&'a str>)> {
    nodes
        .iter()
        .filter(|n| automation_type(n) == Some(KEY))
        .filter_map(|n| Some((text(n, "label").or_else(|| text(n, "identifier"))?, text(n, "identifier"))))
        .collect()
}

/// The layout the keys show (the captures in `testdata/a11y-ios-keyboard-keys-*.json`, #2821).
/// Letters are a text keyboard's letters plane, which shows `@` for an email field and `/` or `.com`
/// for a URL's. A plane key (`more`) without letters is one of its other planes (numbers, symbols),
/// the same for every text field, and for a numbers-and-punctuation field: `text`, whatever its `@`
/// and `/`. Without either it is a pad: `+`, `*` or `#` (the phone pad's second plane) a phone pad's,
/// a decimal separator a decimal pad's, and two keys besides the digits a phone pad's too (its plane
/// key and delete: the number pad leaves the plane key's place blank); digits alone a number pad's.
fn ios_layout(nodes: &[&Map<String, Value>]) -> Layout {
    let keys = key_labels(nodes);
    let has = |s: &str| keys.iter().any(|(label, _)| *label == s);
    let digits = |label: &str| label.chars().all(|c| c.is_ascii_digit());
    let letters = keys.iter().any(|(label, _)| label.chars().count() == 1 && label.chars().all(char::is_alphabetic));
    let plane = keys.iter().any(|(_, id)| *id == Some("more"));
    if letters {
        if has("@") {
            Layout::Email
        } else if has("/") || has(".com") {
            Layout::Url
        } else {
            Layout::Text
        }
    } else if plane {
        Layout::Text
    } else if has("+") || has("*") || has("#") || has("+*#") {
        Layout::Phone
    } else if has(".") || has(",") {
        Layout::Decimal
    } else if keys.iter().filter(|(label, _)| !digits(label)).count() >= 2 {
        Layout::Phone
    } else if keys.iter().any(|(label, _)| digits(label)) {
        Layout::Number
    } else {
        Layout::Text
    }
}

/// Android IME action labels (Gboard's English ones) and the kind each is.
const ANDROID_ACTIONS: [(&str, &str); 8] = [
    ("enter", "return"),
    ("return", "return"),
    ("go", "go"),
    ("search", "search"),
    ("send", "send"),
    ("next", "next"),
    ("previous", "previous"),
    ("done", "done"),
];

/// The IME's action key: Gboard's `key_pos_ime_action`.
fn android_action_key<'a>(nodes: &[&'a Map<String, Value>]) -> Option<&'a Map<String, Value>> {
    nodes.iter().copied().find(|n| text(n, "identifier").is_some_and(|id| id.ends_with(":id/key_pos_ime_action")))
}

/// The node an Android frame's shown keyboard gives as its action key, as `(window, key)` for `act`:
/// clicking it does what a person's press does, so the app gets the field's own action id (#4739).
/// `None` when the IME doesn't expose its keys.
pub fn android_action_node(frame: &Value) -> Option<(i64, String)> {
    let window = frame.get("windows")?.as_array()?.iter().find(|w| w.get("kind").and_then(Value::as_str) == Some("keyboard"))?;
    let mut nodes = Vec::new();
    collect(window.get("root")?, &mut nodes);
    let key = android_action_key(&nodes)?;
    Some((window.get("id")?.as_i64()?, text(key, "key")?.to_owned()))
}

/// The action key's kind, from its English label, and the label.
fn android_return_key(nodes: &[&Map<String, Value>]) -> Option<(Option<String>, Option<String>)> {
    let key = android_action_key(nodes)?;
    let label = text(key, "label");
    let kind =
        label.and_then(|l| ANDROID_ACTIONS.iter().find(|(name, _)| name.eq_ignore_ascii_case(l))).map(|(_, kind)| (*kind).to_owned());
    Some((kind, label.map(str::to_owned)))
}

/// The return key: its kind from the identifier, and its label.
fn ios_return_key(nodes: &[&Map<String, Value>]) -> Option<(Option<String>, Option<String>)> {
    nodes.iter().filter(|n| automation_type(n) == Some(KEY)).find_map(|n| {
        let id = text(n, "identifier")?;
        let title = IOS_RETURN_KEYS.iter().find(|t| t.eq_ignore_ascii_case(id))?;
        Some((Some(title.to_lowercase().replace(' ', "_")), text(n, "label").map(str::to_owned)))
    })
}

#[cfg(test)]
#[path = "keyboard_tests.rs"]
mod tests;
