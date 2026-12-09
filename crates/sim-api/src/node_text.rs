//! `act`'s text edits on iOS (#2434): `set_text`, `append_text` and `clear_text` on one node,
//! addressed as observe addresses it, with the value read back. The steps and their checks are
//! `sim_core::node_text`'s; this module runs them against an [`Editor`]: the device's observe
//! reader for the reads, its HID input for the tap, the key chords and the typing (`ios/text.rs`
//! on macOS). Built and tested on every host with a fake editor.
//!
//! The answer is `act`'s, plus `value` (what the field holds now, read back from the last frame;
//! null for a secure field, whose text is never echoed), `secure` and `verified` (whether that is
//! what the edit should leave; a field that still differs when [`READ_BACK`] has passed answers
//! `verified: false` with a `warning` saying what it holds). `window` and `key` are where the
//! field was read back: a field that moved in the tree when it took the focus (a search bar that
//! became its search controller's) is found again as the focused one.

use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};
use sim_core::hid::KeyEvent;
use sim_core::node_text::{self as nt, Edit, Expected, Field, Step};

use crate::observe::{code, coded};
use crate::params::need_str;

/// How long a tapped field has to take the keyboard's focus.
pub const FOCUS_WAIT: Duration = Duration::from_millis(nt::FOCUS_WAIT_MS);
/// How long the value read back has to become the expected one.
pub const READ_BACK: Duration = Duration::from_millis(nt::READ_BACK_MS);
const POLL: Duration = Duration::from_millis(nt::POLL_MS);
/// How many taps a field gets to take the focus.
const FOCUS_TAPS: u32 = 2;
/// How long select-all and Delete have to empty the field before it is deleted a character at a
/// time.
const EMPTY_WAIT: Duration = Duration::from_millis(600);

/// What the edit runs on: one device's reads and input.
pub trait Editor {
    /// One observe frame of the device.
    fn observe(&mut self) -> Result<Value, String>;
    /// A tap at a screen pixel.
    fn tap(&mut self, x: i32, y: i32) -> Result<(), String>;
    /// Key reports, in order.
    fn keys(&mut self, keys: &[KeyEvent]) -> Result<(), String>;
    /// Text entered as `type` enters it.
    fn type_text(&mut self, text: &str) -> Result<(), String>;
    /// The wait between two reads.
    fn pause(&mut self, d: Duration);
    fn now(&self) -> Instant;
}

/// One text edit, checked before anything reaches the device.
#[derive(Clone, Debug, PartialEq)]
pub struct Request {
    pub window: i64,
    pub key: String,
    pub edit: Edit,
    pub text: String,
    /// `expect`'s fields, as `act` takes them (`sim_a11y::act::EXPECT_FIELDS`).
    pub expect: Option<Map<String, Value>>,
}

/// Whether `p` asks `act` for a text edit ([`Edit::ACTIONS`]).
pub fn is_text_edit(p: &Value) -> bool {
    p.get("action").and_then(Value::as_str).and_then(Edit::parse).is_some()
}

impl Request {
    /// `act`'s parameters for a text edit.
    pub fn parse(p: &Value) -> Result<Request, String> {
        let window = p.get("window").and_then(Value::as_i64).ok_or("`window` must be a window's `id` from observe or watch")?;
        let key = need_str(p, "key")?;
        let action = need_str(p, "action")?;
        let edit = Edit::parse(action).ok_or_else(|| format!("`{action}` isn't a text edit ({})", Edit::ACTIONS.join(", ")))?;
        let text = edit.text(p.get("args").unwrap_or(&Value::Null))?;
        sim_core::paste::check_length(&text)?;
        // `expect` is checked as Android's `act` checks it.
        let expect = sim_a11y::act::Act::new(window, key, sim_a11y::act::CLEAR_TEXT, &Value::Null)?
            .expecting(p.get("expect").unwrap_or(&Value::Null))?
            .expect;
        Ok(Request { window, key: key.to_owned(), edit, text, expect })
    }
}

/// Runs `req` on `ed`: reads the node, plans the edit, runs its steps and reads the value back.
pub fn edit(ed: &mut dyn Editor, req: &Request) -> Result<Value, String> {
    let frame = ed.observe()?;
    let node = nt::find_node(&frame, req.window, &req.key).ok_or_else(|| {
        coded(code::STALE, format!("window {} has no node `{}` now: observe again and act on its key there", req.window, req.key))
    })?;
    if let Some(expect) = &req.expect {
        for (name, want) in expect {
            if node.get(name).unwrap_or(&Value::Null) != want {
                return Err(coded(code::STALE, format!("the node's `{name}` isn't what `expect` names now: observe again")));
            }
        }
    }
    let field = Field::from_node(node)?;
    let plan = nt::plan(req.edit, &field, &req.text)?;
    // Where the field is read: a tap can move it in the tree.
    let mut here = req.clone();
    for step in &plan.steps {
        match step {
            Step::Focus => {
                // A tap can land before the page or view takes touches (seen on iOS 26.5 with a web
                // page just loaded): a field that didn't take the focus is tapped once more.
                let mut focused = None;
                for _ in 0..FOCUS_TAPS {
                    ed.tap(field.center.0, field.center.1)?;
                    let deadline = ed.now() + FOCUS_WAIT;
                    focused = wait_for(ed, &here, deadline, |f| f.focused)?;
                    if focused.is_some() {
                        break;
                    }
                }
                let (window, key, _) = focused.ok_or_else(|| {
                    format!(
                        "tapped the field at ({}, {}) {FOCUS_TAPS} times but it didn't take the keyboard's focus within {} ms of either",
                        field.center.0,
                        field.center.1,
                        FOCUS_WAIT.as_millis()
                    )
                })?;
                (here.window, here.key) = (window, key);
            }
            Step::Empty => {
                ed.keys(&nt::select_all_delete())?;
                // A field that ignores select-all (a React Native wrapper) keeps its text: delete
                // it a character at a time. A secure field reads its bullets.
                let deadline = ed.now() + EMPTY_WAIT;
                if wait_for(ed, &here, deadline, |f| f.text.is_empty())?.is_none()
                    && let Some((_, _, left)) = last_read(ed, &here)?
                {
                    ed.keys(&nt::deletes(&left.text))?;
                }
            }
            Step::ToEnd => ed.keys(&nt::to_end())?,
            Step::Type(text) => ed.type_text(text)?,
        }
    }
    let deadline = ed.now() + READ_BACK;
    let (verified, read) = match wait_for(ed, &here, deadline, |f| plan.expected.matches(f))? {
        Some(found) => (true, Some(found)),
        None => (false, last_read(ed, &here)?),
    };
    let Some((window, key, field)) = read else {
        return Err(coded(code::STALE, "the field is gone from the screen after the edit: observe again".to_owned()));
    };
    let mut out = json!({
        "accepted": true,
        "offered": Value::Null,
        "window": window,
        "key": key,
        "action": req.edit.action(),
        "value": if field.secure { Value::Null } else { json!(field.text) },
        "secure": field.secure,
        "verified": verified,
    });
    if !verified {
        out["warning"] = json!(mismatch(&plan.expected, &field));
    }
    Ok(out)
}

/// Reads until `done` holds for the field (found by key, else as the focused one) or `deadline`
/// passes: the field where it holds, or `None`.
fn wait_for(
    ed: &mut dyn Editor,
    req: &Request,
    deadline: Instant,
    done: impl Fn(&Field) -> bool,
) -> Result<Option<(i64, String, Field)>, String> {
    loop {
        let frame = ed.observe()?;
        // The field by its key, then the focused one: a field that took the focus as another node
        // (a search bar's) can leave its old node behind.
        let by_key =
            nt::find_node(&frame, req.window, &req.key).and_then(|n| Field::from_node(n).ok()).map(|f| (req.window, req.key.clone(), f));
        let focused = nt::focused_node(&frame).and_then(|(w, k, n)| Field::from_node(n).ok().map(|f| (w, k.to_owned(), f)));
        if let Some(found) = by_key.into_iter().chain(focused).find(|(_, _, f)| done(f)) {
            return Ok(Some(found));
        }
        if ed.now() >= deadline {
            return Ok(None);
        }
        ed.pause(POLL);
    }
}

/// The field as one more read shows it.
fn last_read(ed: &mut dyn Editor, req: &Request) -> Result<Option<(i64, String, Field)>, String> {
    Ok(nt::read_back(&ed.observe()?, req.window, &req.key))
}

/// What a field that isn't what the edit should leave holds, without echoing a secure field's
/// text or the caller's.
fn mismatch(expected: &Expected, field: &Field) -> String {
    let waited = READ_BACK.as_millis();
    match expected {
        Expected::Secure(n) => {
            format!("the secure field reads {} characters, not {n}, {waited} ms after the edit", field.text.chars().count())
        }
        Expected::Text(t) => {
            let (have, want) = (field.text.chars().count(), t.chars().count());
            let why = if have == want {
                "with other characters (autocapitalization, autocorrection or the app's formatting)".to_owned()
            } else {
                format!("{have} characters where the edit should leave {want} (an app that formats or limits its input)")
            };
            format!("the field differs from the text {waited} ms after the edit: it reads {why}; `value` is what it holds")
        }
    }
}

#[cfg(test)]
#[path = "node_text_tests.rs"]
mod tests;
