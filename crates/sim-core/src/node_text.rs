//! Setting, appending to and clearing the text of one node (#2434): `act`'s `set_text`,
//! `append_text` and `clear_text` on iOS. The field is focused with a tap at its center (unless it
//! already has the keyboard's focus), emptied with Cmd+A and Delete (then one Delete per character
//! still there, for a field that ignores select-all), the caret moved to the end for an append
//! (Cmd+Down), the text entered as `type` enters it, and the value read back from the next observe
//! frames until it is what the edit should leave.
//!
//! Pure: the field as an observe frame shows it ([`Field::from_node`]), the plan ([`plan`]), the
//! key chords, and the check of what was read back ([`Expected::matches`]). A secure field's value
//! is its bullets: it is compared by length and never echoed, and appending to one is refused
//! (UIKit empties a secure field when typing resumes in it).

use serde_json::Value;

use crate::hid::{Direction, KEY_LEFT_GUI, KeyEvent};

const KEY_A: u32 = 0x04;
const KEY_BACKSPACE: u32 = 0x2a;
const KEY_DOWN: u32 = 0x51;
/// The bullet UIKit shows (and reads out as the value) for each character of a secure field.
const BULLET: char = '\u{2022}';
/// The automation type (`XCUIElementType`) of a secure text field.
const SECURE_TEXT_FIELD: i64 = 50;
/// The private `UIAccessibilityTraits` bit a secure field carries: seen on iOS 27.2 on a web page's
/// `<input type=password>`, whose automation type is 0 (a text input beside it lacks the bit).
const SECURE_TRAIT: u64 = 1 << 24;
/// The most Delete presses the fallback clear sends: one per character still in the field.
pub const MAX_DELETES: usize = 4096;
/// How long the edit waits for a tapped field to take the keyboard's focus, and for the value read
/// back to be the expected one.
pub const FOCUS_WAIT_MS: u64 = 3000;
pub const READ_BACK_MS: u64 = 3000;
/// The wait between two reads while waiting.
pub const POLL_MS: u64 = 150;

/// One of the three edits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edit {
    /// The field holds `text` and nothing else.
    Set,
    /// `text` goes after what the field holds.
    Append,
    /// The field is emptied.
    Clear,
}

impl Edit {
    /// The `act` actions, as an observe client names them.
    pub const ACTIONS: [&'static str; 3] = ["set_text", "append_text", "clear_text"];

    pub fn parse(action: &str) -> Option<Edit> {
        match action {
            "set_text" => Some(Edit::Set),
            "append_text" => Some(Edit::Append),
            "clear_text" => Some(Edit::Clear),
            _ => None,
        }
    }

    pub fn action(self) -> &'static str {
        match self {
            Edit::Set => "set_text",
            Edit::Append => "append_text",
            Edit::Clear => "clear_text",
        }
    }

    /// The text `args` gives this edit: `set_text` and `append_text` need `args.text` (a string;
    /// `set_text`'s may be empty, which clears), `clear_text` takes no arguments.
    pub fn text(self, args: &Value) -> Result<String, String> {
        let args = match args {
            Value::Null => serde_json::Map::new(),
            Value::Object(m) => m.clone(),
            other => return Err(format!("`args` must be an object, not {}", json_type(other))),
        };
        if let Some(extra) = args.keys().find(|k| k.as_str() != "text" || self == Edit::Clear) {
            let takes = if self == Edit::Clear { "none" } else { "text" };
            return Err(format!("`{}` takes no argument `{extra}` (its arguments: {takes})", self.action()));
        }
        match (self, args.get("text")) {
            (Edit::Clear, _) => Ok(String::new()),
            (_, Some(Value::String(t))) => Ok(t.clone()),
            (_, None | Some(Value::Null)) => Err(format!("`{}` needs `args.text`", self.action())),
            (_, Some(other)) => Err(format!("`args.text` must be a string, not {}", json_type(other))),
        }
    }
}

/// A text field as an observe frame shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Field {
    /// What the field holds: its value, or empty when the value is only its placeholder (UIKit
    /// reads an empty field's placeholder out as its value). A secure field's bullets.
    pub text: String,
    /// A secure (password) field.
    pub secure: bool,
    /// Whether it has the keyboard's focus (the frame's `focused`).
    pub focused: bool,
    /// The center of its box, in screen pixels, where a tap focuses it.
    pub center: (i32, i32),
}

impl Field {
    /// The text field `node` (an observe frame's node) is; an error when it is no text field or
    /// has no box to tap.
    pub fn from_node(node: &Value) -> Result<Field, String> {
        let role = node["role"].as_str().unwrap_or("");
        if role != "text_field" {
            return Err(format!(
                "the node is a {}, not a text field: set_text, append_text and clear_text edit text fields",
                role_name(role)
            ));
        }
        let b = &node["bounds"];
        let (x, y, w, h) = (b["x"].as_i64(), b["y"].as_i64(), b["width"].as_i64(), b["height"].as_i64());
        let (Some(x), Some(y), Some(w), Some(h)) = (x, y, w, h) else {
            return Err("the text field has no box on screen to tap: scroll it into view and observe again".into());
        };
        if w <= 0 || h <= 0 {
            return Err("the text field's box is empty: scroll it into view and observe again".into());
        }
        let center = (i32::try_from(x + w / 2).unwrap_or(i32::MAX), i32::try_from(y + h / 2).unwrap_or(i32::MAX));
        let native = &node["native"];
        let secure = native["automation_type"].as_i64() == Some(SECURE_TEXT_FIELD)
            || native["traits"].as_u64().is_some_and(|t| t & SECURE_TRAIT != 0)
            || native["class"].as_str().is_some_and(|c| c.contains("SecureTextField"));
        let text = shown_text(node["value"].as_str(), native["placeholder"].as_str());
        Ok(Field { text, secure, focused: node["focused"] == true, center })
    }
}

/// A JSON value's type name, for errors: the caller's text may be a secret and is never echoed.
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

fn role_name(role: &str) -> String {
    if role.is_empty() { "node without a role".into() } else { role.replace('_', " ") }
}

/// What a field holds, given its value and placeholder as read: the value, or empty when it is
/// absent or only the placeholder.
pub fn shown_text(value: Option<&str>, placeholder: Option<&str>) -> String {
    match value {
        Some(v) if Some(v) != placeholder => v.to_owned(),
        _ => String::new(),
    }
}

/// One step of an edit, in order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// Tap the field's center, then wait for it to take the keyboard's focus.
    Focus,
    /// Cmd+A, Delete; then, if text is still there, one Delete per character ([`deletes`]).
    Empty,
    /// Cmd+Down: the caret to the end of the text.
    ToEnd,
    /// Enter the text, as `type` does (keys, or the pasteboard for what has no US key).
    Type(String),
}

/// What the field must hold once the edit is done.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Expected {
    Text(String),
    /// A secure field: this many bullets.
    Secure(usize),
}

impl Expected {
    /// Whether `field`, read back, holds what the edit should leave.
    pub fn matches(&self, field: &Field) -> bool {
        match self {
            Expected::Text(t) => field.text == *t,
            Expected::Secure(n) => field.text.chars().count() == *n && field.text.chars().all(|c| c == BULLET),
        }
    }
}

/// An edit's steps and the text it should leave.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    pub steps: Vec<Step>,
    pub expected: Expected,
}

/// The steps that make `field` hold what `edit` with `text` asks.
pub fn plan(edit: Edit, field: &Field, text: &str) -> Result<Plan, String> {
    if edit == Edit::Append && field.secure {
        return Err("append_text can't append to a secure field (UIKit empties one when typing resumes): set_text the whole value".into());
    }
    let mut steps = Vec::new();
    if !field.focused {
        steps.push(Step::Focus);
    }
    match edit {
        // A secure field that reads empty may still hold text it doesn't show: empty it anyway.
        Edit::Set | Edit::Clear if !field.text.is_empty() || field.secure => steps.push(Step::Empty),
        Edit::Append => steps.push(Step::ToEnd),
        _ => {}
    }
    if edit != Edit::Clear && !text.is_empty() {
        steps.push(Step::Type(text.to_owned()));
    }
    let expected = match edit {
        _ if field.secure => Expected::Secure(if edit == Edit::Clear { 0 } else { text.chars().count() }),
        Edit::Set => Expected::Text(text.to_owned()),
        Edit::Append => Expected::Text(format!("{}{text}", field.text)),
        Edit::Clear => Expected::Text(String::new()),
    };
    Ok(Plan { steps, expected })
}

fn press(usage: u32) -> [KeyEvent; 2] {
    [KeyEvent { usage, direction: Direction::Down }, KeyEvent { usage, direction: Direction::Up }]
}

fn chord(modifier: u32, usage: u32) -> Vec<KeyEvent> {
    let mut out = vec![KeyEvent { usage: modifier, direction: Direction::Down }];
    out.extend(press(usage));
    out.push(KeyEvent { usage: modifier, direction: Direction::Up });
    out
}

/// Cmd+A, then Delete: a native field emptied in two presses.
pub fn select_all_delete() -> Vec<KeyEvent> {
    let mut out = chord(KEY_LEFT_GUI, KEY_A);
    out.extend(press(KEY_BACKSPACE));
    out
}

/// Cmd+Down: the caret to the end of the field's text.
pub fn to_end() -> Vec<KeyEvent> {
    chord(KEY_LEFT_GUI, KEY_DOWN)
}

/// The fallback clear for a field select-all didn't empty: the caret to the end, then one Delete
/// per character `left` holds (at most [`MAX_DELETES`]), and none for an empty one.
pub fn deletes(left: &str) -> Vec<KeyEvent> {
    let n = left.chars().count().min(MAX_DELETES);
    if n == 0 {
        return Vec::new();
    }
    let mut out = to_end();
    for _ in 0..n {
        out.extend(press(KEY_BACKSPACE));
    }
    out
}

/// The node `key` of window `window` in an observe `frame`, if the frame still has it.
pub fn find_node<'a>(frame: &'a Value, window: i64, key: &str) -> Option<&'a Value> {
    let w = frame["windows"].as_array()?.iter().find(|w| w["id"].as_i64() == Some(window))?;
    find_in(&w["root"], key)
}

fn find_in<'a>(node: &'a Value, key: &str) -> Option<&'a Value> {
    if node["key"].as_str() == Some(key) {
        return Some(node);
    }
    node["children"].as_array()?.iter().find_map(|c| find_in(c, key))
}

/// The node with the keyboard's focus in an observe `frame` (its `focus`), with its window id and
/// key: where a field that moved in the tree after its tap (a search bar that became a search
/// controller's) is found again.
pub fn focused_node(frame: &Value) -> Option<(i64, &str, &Value)> {
    let window = frame["focus"]["window"].as_i64()?;
    let key = frame["focus"]["node"].as_str()?;
    find_node(frame, window, key).map(|n| (window, key, n))
}

/// The field the edit reads back in `frame`: the node `key` of `window` while it is a text field,
/// else the focused text field. `None` when neither is there.
pub fn read_back(frame: &Value, window: i64, key: &str) -> Option<(i64, String, Field)> {
    if let Some(field) = find_node(frame, window, key).and_then(|n| Field::from_node(n).ok()) {
        return Some((window, key.to_owned(), field));
    }
    let (w, k, n) = focused_node(frame)?;
    Field::from_node(n).ok().map(|f| (w, k.to_owned(), f))
}

#[cfg(test)]
#[path = "node_text_tests.rs"]
mod tests;
