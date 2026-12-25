//! `type {mode: "ime"}` and `keyboard_profiles` on Android (#2516): text committed through
//! CtrlProxy's own input method, as a soft keyboard does it, so an editor sees composition and its
//! input connection rather than hardware keys. CtrlProxy does the typing; this selects its input
//! method for the call and puts back what was selected, enabled and active before, whether or not
//! the typing worked. There is no stock path: adb types keys, never through an input connection.

use serde_json::{Map, Value, json};
use sim_core::ctrlproxy::Request;
use sim_core::ctrlproxy::ime::{self, Delivery};

/// CtrlProxy's input method, as `ime list` names it.
pub(crate) const IME: &str = "dev.jasonpearson.automobile.ctrlproxy/.ime.CtrlProxyIme";
/// The profile catalog versions this client reads.
const CATALOG: [u32; 1] = [1];

pub(crate) const STOCK_UNSUPPORTED: &str =
    "keyboard_profiles has no stock path: the profiles are CtrlProxy's input method's, and adb has no command for them";

/// How `type` commits, and the keyboard it imitates meanwhile.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ImeTyping<'a> {
    pub(crate) keys: bool,
    pub(crate) profile: Option<&'a str>,
}

impl<'a> ImeTyping<'a> {
    /// `mode: ime|ime_keys` and `keyboard_profile`; `None` for the other modes.
    pub(crate) fn parse(p: &'a Value, text: &str) -> Result<Option<ImeTyping<'a>>, String> {
        let str = |k: &str| p.get(k).and_then(Value::as_str);
        let profile = str("keyboard_profile");
        let keys = match str("mode") {
            Some("ime") => false,
            Some("ime_keys") => true,
            _ if profile.is_some() => return Err("`keyboard_profile` goes with mode ime: it is how that input method types".into()),
            _ => return Ok(None),
        };
        if keys && let Some(c) = text.chars().find(|c| !(' '..='~').contains(c)) {
            return Err(format!("mode ime_keys types printable ASCII, and the text has {c:?}: use mode ime"));
        }
        if keys && profile.is_some() {
            return Err("`keyboard_profile` goes with mode ime, not ime_keys: key events have no composition".into());
        }
        if text.is_empty() {
            return Err("mode ime needs a `text` that isn't empty".into());
        }
        Ok(Some(ImeTyping { keys, profile }))
    }
}

/// What this needs of a device: `ime`'s calls and CtrlProxy's.
pub(crate) trait Keyboard {
    fn ime(&mut self, p: Value) -> Result<Value, String>;
    fn ask(&mut self, r: Request) -> Result<Map<String, Value>, String>;
}

fn request(r: Result<Request, sim_core::ctrlproxy::ProtocolError>) -> Result<Request, String> {
    r.map_err(|e| e.to_string())
}

fn set_profile(k: &mut dyn Keyboard, id: &str) -> Result<Option<String>, String> {
    let r = k.ask(request(ime::set_keyboard_profile(id))?)?;
    Ok(r.get("previousProfileId").and_then(Value::as_str).map(str::to_owned))
}

pub(crate) fn type_text(k: &mut dyn Keyboard, how: ImeTyping<'_>, text: &str, clear: bool) -> Result<Value, String> {
    // First, so a device without CtrlProxy is refused before its keyboard changes.
    let active = profiles(k, None)?["active"].clone();
    let before = k.ime(json!({"action": "current"}))?;
    let prior = before["current"].as_str().map(str::to_owned);
    let is_enabled = |v: &Value| v["enabled"].as_array().is_some_and(|a| a.iter().any(|i| i.as_str().is_some_and(is_ours)));
    let enabled = is_enabled(&before);
    let selected = prior.as_deref().is_some_and(is_ours);
    let mut swapped = None;
    let mut commit = || -> Result<(), String> {
        if !enabled {
            k.ime(json!({"action": "enable", "id": IME}))?;
        }
        if !selected {
            k.ime(json!({"action": "set", "id": IME}))?;
        }
        if let Some(p) = how.profile {
            swapped = set_profile(k, p)?.filter(|was| was != p);
        }
        if clear {
            k.ask(request(ime::commit_text("", Delivery::ClearField))?)?;
        }
        let delivery = if how.keys { Delivery::KeyEvents } else { Delivery::Type };
        k.ask(request(ime::commit_text(text, delivery))?).map(drop)
    };
    let typed = commit();
    let mut left = Vec::new();
    let mut put_back = |what: &str, r: Result<(), String>| {
        if let Err(e) = r {
            left.push(format!("{what} wasn't put back: {e}"));
        }
    };
    if let Some(p) = &swapped {
        put_back("the keyboard profile", set_profile(k, p).map(drop));
    }
    if !selected {
        let back = match &prior {
            Some(id) => k.ime(json!({"action": "set", "id": id})),
            None => k.ime(json!({"action": "reset"})),
        };
        put_back("the input method", back.map(drop));
    }
    if !enabled {
        put_back("CtrlProxy's input method, off before,", k.ime(json!({"action": "disable", "id": IME})).map(drop));
    }
    if let Err(e) = typed {
        let left = if left.is_empty() { String::new() } else { format!("; {}", left.join("; ")) };
        return Err(format!("typing through CtrlProxy's input method failed, and the field may hold part of the text: {e}{left}"));
    }
    let mut out = json!({"mode": if how.keys { "ime_keys" } else { "ime" }, "keyboard_profile": how.profile.map_or(active, |p| json!(p))});
    if !left.is_empty() {
        out["warning"] = left.join("; ").into();
    }
    Ok(out)
}

fn is_ours(id: &str) -> bool {
    id == IME || id == IME.replace("/.", "/dev.jasonpearson.automobile.ctrlproxy.")
}

/// `keyboard_profiles`: the catalog and the active profile, after setting `set`.
pub(crate) fn profiles(k: &mut dyn Keyboard, set: Option<&str>) -> Result<Value, String> {
    let previous = set.map(|id| set_profile(k, id)).transpose()?;
    let r = k.ask(request(ime::list_keyboard_profiles(&CATALOG))?)?;
    let s = |v: &Value, k: &str| v.get(k).cloned().unwrap_or(Value::Null);
    let list: Vec<Value> = r.get("profiles").and_then(Value::as_array).into_iter().flatten().map(|p| {
        let b = &p["behavior"];
        json!({"id": s(p, "id"), "name": s(p, "displayName"), "version": s(p, "version"), "evidence": s(p, "evidenceStatus"), "note": s(p, "evidenceNote"),
            "behavior": {"compose_words": s(b, "composeWords"), "enter": s(b, "enterStrategy"), "backspace": s(b, "backspaceStrategy"),
                "recompose_on_cursor_move": s(b, "recomposeOnCursorMove"), "recompose_on_backspace": s(b, "recomposeOnBackspaceIntoWord"),
                "batch_edits": s(b, "batchEdits")}})
    }).collect();
    let mut out = json!({"active": r.get("activeProfileId"), "profiles": list});
    if let Some(p) = previous {
        out["previous"] = json!(p);
    }
    Ok(out)
}

#[cfg(test)]
#[path = "ime_typing_tests.rs"]
mod tests;
