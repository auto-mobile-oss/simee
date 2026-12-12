//! Secret redaction: the rules the MCP audit log writes its arguments with, and that a recording's
//! export applies to its rows (docs/design/record-playback.md, section 8).
//!
//! Pure and shared: `sim-api` cannot depend on `sim-mcp`, so the rules live here. [`RULES`] is a
//! version a later change to them bumps, so an export says which rules it was made with.

use serde_json::Value;

/// The version of these rules; an export records it beside its `redacted` state.
pub const RULES: u32 = 6;

/// Words that make a key's value a secret (matched anywhere in the key, whatever its case).
const SECRET_KEYS: &[&str] = &[
    "password",
    "passwd",
    "passcode",
    "secret",
    "token",
    "apikey",
    "api_key",
    "api-key",
    "authorization",
    "credential",
    "cookie",
    "private_key",
    "privatekey",
    "bearer",
];

/// Words that start a secret in text: `password=hunter2`, `Authorization: Bearer x`.
const SECRET_WORDS: &[&str] =
    &["password", "passwd", "secret", "token", "api_key", "apikey", "api-key", "authorization", "bearer", "access_key", "private_key"];

/// What stands for a removed value.
pub const REDACTED: &str = "[redacted]";

/// The longest string kept whole: a file's contents or a payload isn't an argument worth a megabyte
/// of log.
const MAX_STRING: usize = 256;

/// Arguments that are what the client typed, wrote or delivered: the log keeps their size, not
/// their text (a password typed into a device is still a password).
fn content_fields(tool: &str) -> &'static [&'static str] {
    match tool {
        // Clipboard text is often a password or a one-time code, like what `type` types.
        "type" | "clipboard_set" => &["text"],
        "write" => &["text", "base64"],
        "defaults_write" | "prefs_write" => &["value"],
        "prefs_batch" => &["ops"],
        "push" => &["payload"],
        // An SMS body is often a one-time code; the console's commands carry SMS text, finger and event injection.
        "sms" => &["text"],
        // What is said to Siri is what the caller typed (#2486).
        "siri" => &["phrase"],
        "console" => &["command", "commands"],
        "notify" => &["extras"],
        // `act`'s arguments carry set_text's text, and `expect` what a field showed (#2115).
        "act" => &["args", "expect"],
        // The screen lock credential and the one it replaces (#2473). `pin` isn't a secret key:
        // it would match `pinch` and `pinned`.
        "screen_lock" => &["pin", "password", "old"],
        // The screen lock PIN wake_and_unlock types (#2450).
        "wake_and_unlock" => &["pin"],
        // The screen lock PIN biometric's Android enroll confirms in Settings (#2473).
        "biometric" => &["pin"],
        _ => &[],
    }
}

/// `args` as the log keeps them: secret keys and what a tool carries as content removed, secrets
/// inside text masked, long strings cut.
pub fn redact(tool: &str, args: &Value) -> Value {
    let mut out = args.clone();
    if let Some(fields) = out.as_object_mut() {
        for name in content_fields(tool) {
            if let Some(v) = fields.get_mut(*name) {
                *v = match v {
                    Value::String(s) => format!("{REDACTED} ({} bytes)", s.len()).into(),
                    Value::Null => Value::Null,
                    _ => REDACTED.into(),
                };
            }
        }
    }
    scrub(&mut out, 0);
    out
}

fn scrub(value: &mut Value, depth: usize) {
    // Nothing a client sends is nested this deep on purpose.
    if depth > 16 {
        *value = REDACTED.into();
        return;
    }
    match value {
        Value::Object(map) => {
            for (key, v) in map.iter_mut() {
                if is_secret_key(key) {
                    *v = REDACTED.into();
                } else {
                    scrub(v, depth + 1);
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(|v| scrub(v, depth + 1)),
        Value::String(s) => *s = scrub_string(&clip(s, MAX_STRING)),
        _ => {}
    }
}

pub fn is_secret_key(key: &str) -> bool {
    let key = key.to_ascii_lowercase();
    SECRET_KEYS.iter().any(|w| key.contains(w))
}

/// `text` cut to `max` characters, saying how long it was.
pub fn clip(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((end, _)) => format!("{}…[{} bytes]", &text[..end], text.len()),
        None => text.to_owned(),
    }
}

/// `text` with the secrets in it masked: the value after `password=`, `token:`, `Bearer `, and
/// the user and password of a URL.
pub fn scrub_string(text: &str) -> String {
    mask_userinfo(&mask_words(text))
}

fn is_delimiter(b: u8) -> bool {
    b.is_ascii_whitespace() || matches!(b, b'&' | b',' | b';' | b'"' | b'\'' | b')' | b'}' | b']' | b'<' | b'>')
}

fn mask_words(text: &str) -> String {
    let lower = text.to_ascii_lowercase();
    let bytes = text.as_bytes();
    let blanks = |mut i: usize| {
        while i < bytes.len() && (bytes[i] == b' ' || bytes[i] == b'\t') {
            i += 1;
        }
        i
    };
    let word_end = |mut i: usize| {
        while i < bytes.len() && !is_delimiter(bytes[i]) {
            i += 1;
        }
        i
    };
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    while let Some((start, len)) = SECRET_WORDS.iter().filter_map(|w| lower[at..].find(w).map(|i| (at + i, w.len()))).min() {
        let end_of_word = start + len;
        out.push_str(&text[at..end_of_word]);
        at = end_of_word;
        // The value follows after blanks and `=` or `:`; for `Bearer x` after the blanks alone.
        let mut i = blanks(end_of_word);
        let separated = bytes.get(i).is_some_and(|b| matches!(b, b'=' | b':'));
        if separated {
            i = blanks(i + 1);
            while bytes.get(i).is_some_and(|b| matches!(b, b'"' | b'\'')) {
                i += 1;
            }
        } else if !(lower[start..end_of_word] == *"bearer" && i > end_of_word) {
            // `tokens`, `token_count`: a word that only starts like one.
            continue;
        }
        out.push_str(&text[end_of_word..i]);
        let mut end = word_end(i);
        // A scheme in front of the credential (`Authorization: Bearer x`) takes the next word too.
        if matches!(&lower[i..end], "bearer" | "basic" | "token") && bytes.get(end) == Some(&b' ') {
            end = word_end(end + 1);
        }
        if end > i {
            out.push_str(REDACTED);
        }
        at = end;
    }
    out.push_str(&text[at..]);
    out
}

fn mask_userinfo(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find("://") {
        let (head, tail) = rest.split_at(i + 3);
        out.push_str(head);
        let authority_end = tail.find(|c: char| matches!(c, '/' | '?' | '#') || c.is_whitespace()).unwrap_or(tail.len());
        let authority = &tail[..authority_end];
        match authority.rfind('@') {
            Some(at) => {
                out.push_str(REDACTED);
                out.push_str(&tail[at..authority_end]);
            }
            None => out.push_str(authority),
        }
        rest = &tail[authority_end..];
    }
    out.push_str(rest);
    out
}

/// The event `type` whose `args` name keys pressed: a key sequence is typed text.
const KEY_EVENT: &str = "key";

/// One line of a recording's `events.jsonl` as it leaves the host: `args` through
/// [`redact`] (keyed by the event's `type`, which is the tool's name), and a `key` event's `usage` (and any
/// other argument but its device) masked. Its time, span, track and type are kept.
pub fn redact_event_row(row: &Value) -> Value {
    let mut out = row.clone();
    let Some(fields) = out.as_object_mut() else { return out };
    let tool = fields.get("type").and_then(Value::as_str).unwrap_or("").to_owned();
    if let Some(args) = fields.get_mut("args") {
        *args = redact(&tool, args);
        if tool == KEY_EVENT {
            mask_key_args(args);
        }
    }
    out
}

/// A `key` event's arguments that say where it went, not what was pressed.
const KEY_KEPT: &[&str] = &["device", "set"];

/// Masks every argument of a `key` event but [`KEY_KEPT`]: its `usage` is a HID code (a number, so
/// no string rule would touch it), and a PIN typed key by key is a run of them.
fn mask_key_args(args: &mut Value) {
    match args {
        Value::Object(map) => map.iter_mut().filter(|(k, _)| !KEY_KEPT.contains(&k.as_str())).for_each(|(_, v)| *v = REDACTED.into()),
        Value::Null => {}
        other => *other = REDACTED.into(),
    }
}

/// One line of a recording's `logs/<source>.jsonl` as it leaves the host: `msg` through
/// [`scrub_string`] (not cut: a log line is not an argument), the rest untouched.
pub fn redact_log_row(row: &Value) -> Value {
    let mut out = row.clone();
    if let Some(Value::String(s)) = out.get_mut("msg") {
        *s = scrub_string(s);
    }
    out
}

#[cfg(test)]
mod tests;
