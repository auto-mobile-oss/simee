//! `type {mode: "ime"}` and `keyboard_profiles` on Android (#2516): text committed through
//! CtrlProxy's own input method, as a soft keyboard does it, so an editor sees composition and its
//! input connection rather than hardware keys. CtrlProxy does the typing; this selects its input
//! method for the call and puts back what was selected, enabled and active before, whether or not
//! the typing worked. There is no stock path: adb types keys, never through an input connection.

use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sim_core::ctrlproxy::Request;
use sim_core::ctrlproxy::ime::{self, Delivery};
use unicode_normalization::UnicodeNormalization;

/// CtrlProxy's input method, as `ime list` names it.
pub(crate) const IME: &str = "dev.jasonpearson.automobile.ctrlproxy/.ime.CtrlProxyIme";
/// The profile catalog versions this client reads.
const CATALOG: [u32; 1] = [1];

pub(crate) const STOCK_UNSUPPORTED: &str =
    "keyboard_profiles has no stock path: the profiles are CtrlProxy's input method's, and adb has no command for them";

/// What CtrlProxy (`ImeCommitDriver.NONE_APPLIED_ERROR`) says when the editor restarted its input
/// connection and holds nothing of the text, so sending it again can't type it twice.
const NONE_APPLIED: &str = "none of the dispatched text is in the editor";
/// The waits before each retry of a commit that landed nowhere, as AutoMobile's.
const RESTART_WAITS: [Duration; 2] = [Duration::from_millis(100), Duration::from_millis(200)];
/// The file of a device's state directory that holds a [`Before`] while its keyboard is swapped.
const RECORD_FILE: &str = "ime_before.json";

/// The device's keyboard before a call swapped it. Kept in a file until it is back, so a call that
/// was killed in between is made good by the next one (#5117).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Before {
    /// The input method that was selected.
    keyboard: Option<String>,
    /// CtrlProxy's was enabled already.
    enabled: bool,
    /// `keyboard` is selected again, and only CtrlProxy's is still to be disabled: one selected
    /// since is the user's choice, CtrlProxy's too.
    #[serde(default)]
    back: bool,
}

impl Before {
    /// What a call left in `dir`, if one did.
    pub(crate) fn read(dir: &Path) -> Option<Before> {
        serde_json::from_slice(&std::fs::read(dir.join(RECORD_FILE)).ok()?).ok()
    }

    /// Keeps `before` in `dir`, or with `None` drops what is there.
    pub(crate) fn write(dir: &Path, before: Option<&Before>) -> std::io::Result<()> {
        let file = dir.join(RECORD_FILE);
        match before {
            Some(b) => {
                std::fs::create_dir_all(dir)?;
                std::fs::write(file, serde_json::to_vec(b)?)
            }
            None => match std::fs::remove_file(file) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            },
        }
    }
}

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
    /// What an earlier call that never ended had swapped.
    fn before(&mut self) -> Option<Before>;
    /// Remembers what this call swaps, or with `None` that it is back.
    fn remember(&mut self, before: Option<&Before>) -> Result<(), String>;
    fn wait(&mut self, time: Duration);
}

fn request(r: Result<Request, sim_core::ctrlproxy::ProtocolError>) -> Result<Request, String> {
    r.map_err(|e| e.to_string())
}

fn set_profile(k: &mut dyn Keyboard, id: &str) -> Result<Option<String>, String> {
    let r = k.ask(request(ime::set_keyboard_profile(id))?)?;
    Ok(r.get("previousProfileId").and_then(Value::as_str).map(str::to_owned))
}

/// Commits `text`, again when the editor restarted before any of it landed (#5115).
fn commit(k: &mut dyn Keyboard, text: &str, delivery: Delivery) -> Result<Map<String, Value>, String> {
    let mut waits = RESTART_WAITS.iter();
    loop {
        match k.ask(request(ime::commit_text(text, delivery))?) {
            Err(e) if e.contains(NONE_APPLIED) => match waits.next() {
                Some(time) => k.wait(*time),
                None => return Err(e),
            },
            done => return done,
        }
    }
}

fn punctuation(c: char) -> bool {
    c.is_ascii()
        || c.is_whitespace()
        || matches!(c, '\u{a0}'..='\u{bf}' | '\u{2000}'..='\u{206f}' | '\u{3000}'..='\u{3020}' | '\u{fe00}'..='\u{fe0f}')
}

/// Whether `part`'s characters are all in `whole`, in that order.
fn within(part: &[char], whole: &[char]) -> bool {
    let mut rest = whole.iter();
    part.iter().all(|c| rest.any(|h| h == c))
}

/// The marks of `s` that are read: no spaces, no joiners or selectors, and not Markdown's, which an
/// editor turns into a style.
fn marks(s: &str) -> Vec<char> {
    let unseen = |c: char| c.is_whitespace() || matches!(c, '\u{200b}'..='\u{200f}' | '\u{2060}'..='\u{206f}' | '\u{fe00}'..='\u{fe0f}');
    s.nfc().filter(|c| !c.is_alphanumeric() && punctuation(*c) && !unseen(*c) && !"*_~`".contains(*c)).collect()
}

/// `s` without what an editor turns into a list or a quote at a line's start (`- `, `1. `, `> `).
fn without_shortcuts(s: &str) -> String {
    let rest = |line: &str| {
        let digits = line.bytes().take_while(u8::is_ascii_digit).count();
        let sign = &line[digits..];
        let signs: &[char] = if digits > 0 { &['.', ')'] } else { &['>', '-', '*', '•', '+'] };
        sign.strip_prefix(signs).and_then(|r| r.strip_prefix(' ')).unwrap_or(line).to_owned()
    };
    s.split('\n').map(rest).collect::<Vec<_>>().join("\n")
}

/// The characters of `s` that a field can't change by formatting it: letters and digits whatever
/// their case or script, and symbols such as emoji. Punctuation and spaces are formatting.
fn content(s: &str) -> Vec<char> {
    let digit = |c: char| {
        let zero = [0x660, 0x6F0, 0x966, 0xFF10].into_iter().find(|z| (*z..z + 10).contains(&u32::from(c)));
        zero.and_then(|z| char::from_digit(u32::from(c) - z, 10)).unwrap_or(c)
    };
    s.nfc().filter(|c| c.is_alphanumeric() || !punctuation(*c)).flat_map(|c| digit(c).to_uppercase()).collect()
}

/// Text the app formatted.
#[derive(Debug, PartialEq)]
struct Formatted {
    text: String,
    /// Some punctuation of what was sent isn't in it: `1.5` that became `15`.
    lost_marks: bool,
}

/// What the editor took of `sent`, from the commit's reply: `None` when that is all of it, as sent,
/// or the reply doesn't say; `Ok` when the app formatted it; an error when text is missing (#5114).
fn inserted(sent: &str, reply: &Map<String, Value>) -> Option<Result<Formatted, String>> {
    let got = reply.get("insertedText")?.as_str()?;
    // A last newline can be the editor's action (send, search), which inserts none.
    if got == sent || got == sent.strip_suffix('\n').unwrap_or(sent) {
        return None;
    }
    // A chat field that sent its text on that newline is empty.
    if got.is_empty() && sent.ends_with('\n') {
        return None;
    }
    let (sent_plain, got_plain) = (without_shortcuts(sent), without_shortcuts(got));
    let (want, have) = (content(&sent_plain), content(&got_plain));
    // A chat field that sent a line and emptied itself holds only what came after it.
    if reply.get("editorConsumed") == Some(&json!(true)) && !have.is_empty() && want.ends_with(&have) {
        return None;
    }
    // Text of nothing but punctuation is gone when nothing is there; Markdown's marks can turn into a style.
    let gone = want.is_empty() && got.is_empty() && sent.chars().any(|c| !c.is_whitespace() && !"*_~`".contains(c));
    if within(&want, &have) && !gone {
        let lost_marks = !within(&marks(&sent_plain), &marks(&got_plain));
        return Some(Ok(Formatted { text: got.to_owned(), lost_marks }));
    }
    let length = sent.chars().count();
    Some(Err(format!("the field didn't take all of the text: of {length} characters sent it holds {got:?}")))
}

pub(crate) fn type_text(k: &mut dyn Keyboard, how: ImeTyping<'_>, text: &str, clear: bool) -> Result<Value, String> {
    // First, so a device without CtrlProxy is refused before its keyboard changes.
    let active = profiles(k, None)?["active"].clone();
    let now = k.ime(json!({"action": "current"}))?;
    let prior = now["current"].as_str().map(str::to_owned);
    let is_enabled = |v: &Value| v["enabled"].as_array().is_some_and(|a| a.iter().any(|i| i.as_str().is_some_and(is_ours)));
    let (enabled, selected) = (is_enabled(&now), prior.as_deref().is_some_and(is_ours));
    // What to end with is what is there now, unless a call was cut short: then CtrlProxy's input
    // method is still selected or enabled from it. Any other keyboard selected since is the user's.
    let cut = k.before();
    let before = Before {
        keyboard: cut.as_ref().filter(|b| selected && !b.back).map_or(prior, |b| b.keyboard.clone()),
        enabled: enabled && cut.as_ref().is_none_or(|b| b.enabled || b.back && selected),
        back: false,
    };
    let restore = !before.keyboard.as_deref().is_some_and(is_ours);
    let mut left = Vec::new();
    if restore && let Err(e) = k.remember(Some(&before)) {
        left.push(format!("the keyboard to put back couldn't be noted: {e}"));
    }
    let mut swapped = None;
    let mut typing = || -> Result<Option<Formatted>, String> {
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
            commit(k, "", Delivery::ClearField)?;
        }
        let delivery = if how.keys { Delivery::KeyEvents } else { Delivery::Type };
        inserted(text, &commit(k, text, delivery)?).transpose()
    };
    let typed = typing();
    let noted = left.len();
    let mut is_back = false;
    let mut put_back = |what: &str, r: Result<(), String>| {
        if let Err(e) = r {
            left.push(format!("{what} wasn't put back: {e}"));
        }
    };
    if let Some(p) = &swapped {
        put_back("the keyboard profile", set_profile(k, p).map(drop));
    }
    if restore {
        let back = match &before.keyboard {
            Some(id) => k.ime(json!({"action": "set", "id": id})),
            None => k.ime(json!({"action": "reset"})),
        };
        is_back = back.is_ok();
        put_back("the input method", back.map(drop));
    }
    if !before.enabled {
        put_back("CtrlProxy's input method, off before,", k.ime(json!({"action": "disable", "id": IME})).map(drop));
    }
    // What didn't go back is the next call's to try again.
    if left.len() == noted && (restore || cut.is_some()) {
        let _ = k.remember(None);
    } else if is_back {
        let _ = k.remember(Some(&Before { back: true, ..before.clone() }));
    }
    let formatted = typed.map_err(|e| {
        let left = if left.is_empty() { String::new() } else { format!("; {}", left.join("; ")) };
        let holds = if e.contains(NONE_APPLIED) { "" } else { ", and the field may hold part of the text" };
        format!("typing through CtrlProxy's input method failed{holds}: {e}{left}")
    })?;
    let mut out = json!({"mode": if how.keys { "ime_keys" } else { "ime" }, "keyboard_profile": how.profile.map_or(active, |p| json!(p))});
    if let Some(Formatted { text, lost_marks }) = formatted {
        if lost_marks {
            left.push(format!("the field left out or changed punctuation of the text: it holds {text:?}"));
        }
        out["inserted"] = text.into();
    }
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
