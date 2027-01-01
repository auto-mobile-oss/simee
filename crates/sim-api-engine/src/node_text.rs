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
//!
//! `stale` promises nothing ran, so it is answered only before a key reaches the device. After
//! that a failure partway is `ambiguous`, and a field that can't be read back once every step ran
//! (gone from the screen, or the read failed) answers `value: null`, `verified: false` and a
//! warning: a client that resent the edit would type it twice. A read-back that fails because the
//! device is gone (`not_booted`) is that error, with a note that keys may have been sent.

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
const EMPTY_WAIT_MS: u64 = 600;
const EMPTY_WAIT: Duration = Duration::from_millis(EMPTY_WAIT_MS);
/// The most an edit waits in all, typing and reads aside: every focus tap's wait, the wait for
/// select-all to empty the field and the read-back, each overshooting by at most one poll.
/// `act`'s help states it.
#[cfg(any(test, feature = "testing"))]
pub const MAX_WAIT: Duration = Duration::from_millis(
    FOCUS_TAPS as u64 * (nt::FOCUS_WAIT_MS + nt::POLL_MS) + (EMPTY_WAIT_MS + nt::POLL_MS) + (nt::READ_BACK_MS + nt::POLL_MS),
);

/// What the edit runs on: one device's reads and input.
pub trait Editor {
    /// One observe frame of the device.
    fn observe(&mut self) -> Result<Value, String>;
    /// A tap at a screen pixel.
    fn tap(&mut self, x: i32, y: i32) -> Result<(), String>;
    /// Whether a screen reader takes that tap, by the last read: it would only select the field.
    fn reader_takes_taps(&mut self) -> Result<bool, String>;
    /// `act click` on a node of the last read, which presses it with a screen reader on, while it still shows
    /// `expect` (`act`'s): that call's answer.
    fn click(&mut self, window: i64, key: &str, expect: &Value) -> Result<Value, String>;
    /// Key reports, in order.
    fn keys(&mut self, keys: &[KeyEvent]) -> Result<(), String>;
    /// Selects the focused field's text and deletes it, as `type`'s `clear` does.
    fn clear(&mut self) -> Result<(), String>;
    /// Text entered as `type` enters it. `secret` is a secure field's text: what has to be
    /// pasted (no US key) mustn't stay on the pasteboard.
    fn type_text(&mut self, text: &str, secret: bool) -> Result<(), String>;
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
    // What a screen reader's press checks that the node still shows, as a tap for an element does.
    let mut shows = req.expect.clone().unwrap_or_default();
    shows.extend(["label", "identifier"].map(|k| (k.to_owned(), node.get(k).cloned().unwrap_or(Value::Null))));
    let shows = Value::Object(shows);
    let field = Field::from_node(node)?;
    let plan = nt::plan(req.edit, &field, &req.text)?;
    // Where the field is read: a tap can move it in the tree.
    let mut here = req.clone();
    // Whether a key or text has reached the device: from then on the edit may have run, so no
    // failure is `stale` (which promises nothing ran) and the caller is told not to resend it.
    let mut sent = false;
    for step in &plan.steps {
        let done = match step {
            Step::Focus => focus(ed, &field, &shows, &mut here),
            Step::Empty => {
                sent = true;
                empty(ed, &here)
            }
            Step::ToEnd => {
                sent = true;
                ed.keys(&nt::to_end())
            }
            Step::Type(text) => {
                sent = true;
                ed.type_text(text, field.secure)
            }
        };
        done.map_err(|e| if sent { partly_ran(&e) } else { e })?;
    }
    let deadline = ed.now() + READ_BACK;
    let read = wait_for(ed, &here, deadline, |f| plan.expected.matches(f)).and_then(|found| match found {
        Some(found) => Ok((true, Some(found))),
        None => last_read(ed, &here).map(|read| (false, read)),
    });
    let (verified, read) = match read {
        Ok(read) => read,
        // The device went down: not a field that vanished. It is the device's error, never
        // success and never `stale`, and says the keys may have reached it.
        Err(e) if sent && e.strip_prefix(code::NOT_BOOTED).is_some_and(|r| r.starts_with(": ")) => {
            return Err(format!(
                "{}: the device went away while the edit was read back (keys may have been sent before: {}): observe before sending it again",
                code::NOT_BOOTED,
                uncoded(&e)
            ));
        }
        Err(e) if sent => return Ok(unread(req, &here, &field, &format!("reading it back failed: {}", uncoded(&e)))),
        Err(e) => return Err(e),
    };
    let Some((window, key, field)) = read else {
        if sent {
            return Ok(unread(
                req,
                &here,
                &field,
                "the field is gone from the screen (a form that moved on, a search bar that changed nodes)",
            ));
        }
        return Err(coded(code::STALE, "the field is gone from the screen and no key reached it: observe again".to_owned()));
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

/// Taps the field until it takes the keyboard's focus; `here` follows it if it moved in the tree. With VoiceOver on it is
/// pressed VoiceOver's way, once (#6161).
fn focus(ed: &mut dyn Editor, field: &Field, shows: &Value, here: &mut Request) -> Result<(), String> {
    if ed.reader_takes_taps()? {
        crate::reader_press::pressed_ios(&ed.click(here.window, &here.key, shows)?)?;
        let deadline = ed.now() + FOCUS_WAIT;
        let (window, key, _) = wait_for(ed, here, deadline, |f| f.focused)?.ok_or_else(|| {
            let ms = FOCUS_WAIT.as_millis();
            format!(
                "VoiceOver is on: the field was pressed once, but it didn't take the keyboard's focus within {ms} ms; nothing was typed"
            )
        })?;
        (here.window, here.key) = (window, key);
        return Ok(());
    }
    // A tap can land before the page or view takes touches (seen on iOS 26.5 with a web page just
    // loaded): a field that didn't take the focus is tapped once more.
    for _ in 0..FOCUS_TAPS {
        ed.tap(field.center.0, field.center.1)?;
        let deadline = ed.now() + FOCUS_WAIT;
        if let Some((window, key, _)) = wait_for(ed, here, deadline, |f| f.focused)? {
            (here.window, here.key) = (window, key);
            return Ok(());
        }
    }
    Err(format!(
        "tapped the field at ({}, {}) {FOCUS_TAPS} times but it didn't take the keyboard's focus within {} ms of either",
        field.center.0,
        field.center.1,
        FOCUS_WAIT.as_millis()
    ))
}

/// Select-all and Delete; a field that ignores select-all (a React Native wrapper) keeps its text
/// and is deleted a character at a time. A secure field reads its bullets.
fn empty(ed: &mut dyn Editor, here: &Request) -> Result<(), String> {
    ed.clear()?;
    let deadline = ed.now() + EMPTY_WAIT;
    if wait_for(ed, here, deadline, |f| f.text.is_empty())?.is_none()
        && let Some((_, _, left)) = last_read(ed, here)?
    {
        ed.keys(&nt::deletes(&left.text))?;
    }
    Ok(())
}

/// `e`, which came after keys reached the device, as `ambiguous`: the edit may have partly run.
fn partly_ran(e: &str) -> String {
    format!(
        "{}: the edit may have partly run (keys reached the device before this failed: {}): observe before sending it again",
        code::AMBIGUOUS,
        uncoded(e)
    )
}

/// `e` without the code it may start with.
fn uncoded(e: &str) -> &str {
    code::ALL.iter().find_map(|c| e.strip_prefix(c).and_then(|rest| rest.strip_prefix(": "))).unwrap_or(e)
}

/// The answer to an edit whose steps all ran but whose field couldn't be read back (`why`): the
/// value is unknown, so it is null and unverified, and the warning says not to send it again.
fn unread(req: &Request, here: &Request, field: &Field, why: &str) -> Value {
    json!({
        "accepted": true,
        "offered": Value::Null,
        "window": here.window,
        "key": here.key,
        "action": req.edit.action(),
        "value": Value::Null,
        "secure": field.secure,
        "verified": false,
        "warning": format!("the edit ran but its value is unknown: {why}; observe to see it, and don't send it again (it would type twice)"),
    })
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
