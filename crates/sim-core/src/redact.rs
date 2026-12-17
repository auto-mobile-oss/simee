//! Secret redaction: the rules the MCP audit log writes its arguments with, and that a recording's
//! export applies to its rows (docs/design/record-playback.md, section 8).
//!
//! Pure and shared: `sim-api` cannot depend on `sim-mcp`, so the rules live here. [`RULES`] is a
//! version a later change to them bumps, so an export says which rules it was made with.

use serde_json::Value;

/// The version of these rules; an export records it beside its `redacted` state.
pub const RULES: u32 = 7;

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
        // An iOS device set, an app's or a file's path: the host's home names its user (#4189).
        mask_home_in(args, Home::host());
    }
    out
}

/// The host's home directory and user name: what [`mask_home`] takes out of text leaving the host.
#[derive(Clone, Debug, Default)]
pub struct Home {
    dir: Option<String>,
    user: Option<String>,
}

/// What stands for a home directory in redacted text.
pub const HOME_MARK: &str = "~";

/// The roots under which each directory is a user's home: `/Users/<name>`, `/home/<name>`, `C:\Users\<name>`.
const HOME_ROOTS: &[&str] = &["/Users/", "/home/", "\\Users\\"];

impl Home {
    /// A home at `dir` (ignored when it is the root or empty) for `user`.
    pub fn new(dir: Option<&str>, user: Option<&str>) -> Home {
        let dir = dir.map(|d| d.trim_end_matches(['/', '\\'])).filter(|d| d.len() > 1).map(str::to_owned);
        let user = user.filter(|u| !u.is_empty()).map(str::to_owned);
        Home { dir, user }
    }

    /// This host's: `HOME` (`USERPROFILE` on Windows) and `USER` (`USERNAME`), read once.
    pub fn host() -> &'static Home {
        static HOST: std::sync::OnceLock<Home> = std::sync::OnceLock::new();
        HOST.get_or_init(|| {
            let var = |names: &[&str]| names.iter().find_map(|n| std::env::var(n).ok().filter(|v| !v.is_empty()));
            let dir = var(&["HOME", "USERPROFILE"]);
            let user = var(&["USER", "USERNAME", "LOGNAME"]);
            Home::new(dir.as_deref(), user.as_deref())
        })
    }
}

/// Whether `b` can continue a path segment (a name like `jason2` isn't `jason`).
fn is_name_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'@' | b'+')
}

/// `text` with every home directory in it as [`HOME_MARK`]: the host's own (wherever it is),
/// and any `/Users/<name>`, `/home/<name>` or `<drive>:\Users\<name>`, whoever's it is. What
/// follows the home (`/Library/...`) stays, so a path still says what it was.
pub fn mask_home(text: &str, home: &Home) -> String {
    mask_home_as(text, home, false)
}

/// [`mask_home`], where `route` says the text is a URL or an in-app route (`/home/feed` is a
/// screen there, not a home): only the host's own home directory is masked in it.
fn mask_home_as(text: &str, home: &Home, route: bool) -> String {
    let mut out = text.to_owned();
    if let Some(dir) = &home.dir {
        out = replace_bounded(&out, dir, HOME_MARK);
    }
    // A route or web URL keeps its `/home/feed`; a `file://` URL is a path on a host, so it is
    // masked like one (a home other than this host's, as on Windows where `$HOME` isn't the home).
    if route && !out.contains("file://") {
        return out;
    }
    for root in HOME_ROOTS {
        out = mask_root(&out, root);
    }
    // The user's name as a whole path segment elsewhere (`/var/<user>/x`): never a bare word,
    // which may be any word (`dev`, `test`).
    if let Some(user) = &home.user {
        for sep in ["/", "\\"] {
            out = replace_bounded(&out, &format!("{sep}{user}"), &format!("{sep}{HOME_MARK}"));
        }
    }
    out
}

/// `text` with `needle` as `with` wherever the byte after it doesn't continue its last name.
fn replace_bounded(text: &str, needle: &str, with: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find(needle) {
        let end = i + needle.len();
        out.push_str(&rest[..i]);
        out.push_str(if rest.as_bytes().get(end).is_none_or(|b| !is_name_byte(*b)) { with } else { needle });
        rest = &rest[end..];
    }
    out.push_str(rest);
    out
}

/// `text` with each `<root><name>` (and a Windows drive before it) as [`HOME_MARK`].
fn mask_root(text: &str, root: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find(root) {
        let after = &rest[i + root.len()..];
        let name = after.bytes().take_while(|b| is_name_byte(*b) || *b >= 0x80).count();
        let mut start = i;
        // `C:\Users\x`: the drive goes with it.
        if root.starts_with('\\') && i >= 2 && rest.as_bytes()[i - 1] == b':' && rest.as_bytes()[i - 2].is_ascii_alphabetic() {
            start = i - 2;
        }
        out.push_str(&rest[..start]);
        // Inside a URL (`https://x.com/home/feed`, `app://home/x`) or a longer segment, it is no home.
        let before = &out[..];
        let mid_url =
            // `app://home/x` ends in `/` before the root; a bare `:` (`disk:/Users/x`) is a label, not a URL.
            before.as_bytes().last().is_some_and(|b| is_name_byte(*b) || *b == b'/') && !before.ends_with("file://");
        if name == 0 || mid_url {
            out.push_str(&rest[start..i + root.len()]);
            rest = after;
            continue;
        } else {
            out.push_str(HOME_MARK);
        }
        rest = &after[name..];
    }
    out.push_str(rest);
    out
}

/// Every string in `value` (keys too) through [`mask_home`]; a URL or route field (`url`,
/// `deep_link`, `route`...) keeps its `/home/feed`, and loses only the host's own home.
pub fn mask_home_in(value: &mut Value, home: &Home) {
    mask_home_field(value, home, false);
}

/// Whether a field's name says its value is a URL or an in-app route.
fn is_route_key(key: &str) -> bool {
    let k = key.to_ascii_lowercase();
    ["url", "uri", "link", "route", "screen", "destination", "deeplink"].iter().any(|w| k.contains(w))
}

fn mask_home_field(value: &mut Value, home: &Home, route: bool) {
    match value {
        Value::String(s) => {
            if needs_home_mask(s, home) {
                *s = mask_home_as(s, home, route);
            }
        }
        Value::Array(items) => items.iter_mut().for_each(|v| mask_home_field(v, home, route)),
        Value::Object(map) => {
            if map.keys().any(|k| needs_home_mask(k, home)) {
                *map = std::mem::take(map)
                    .into_iter()
                    .map(|(k, v)| (if needs_home_mask(&k, home) { mask_home_as(&k, home, false) } else { k }, v))
                    .collect();
            }
            for (k, v) in map.iter_mut() {
                mask_home_field(v, home, route || is_route_key(k));
            }
        }
        _ => {}
    }
}

/// A cheap check before the rewrite: most strings name no path.
fn needs_home_mask(s: &str, home: &Home) -> bool {
    HOME_ROOTS.iter().any(|r| s.contains(r))
        || home.dir.as_deref().is_some_and(|d| s.contains(d))
        || home.user.as_deref().is_some_and(|u| s.contains(u))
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
    mask_home_in(&mut out, Home::host());
    out
}

#[cfg(test)]
mod tests;
