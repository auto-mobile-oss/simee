//! Secret redaction: the rules the MCP audit log writes its arguments with, and that a recording's
//! export applies to its rows (docs/design/record-playback.md, section 8).
//!
//! Pure and shared: `sim-api` cannot depend on `sim-mcp`, so the rules live here. [`RULES`] is a
//! version a later change to them bumps, so an export says which rules it was made with.

use std::collections::HashMap;

use serde_json::{Map, Value};

use crate::device::invisible;
use crate::dirs::address_shown;

/// The version of these rules; an export records it beside its `redacted` state.
pub const RULES: u32 = 13;

/// Words that make a key's value a secret (matched anywhere in the key, whatever its case), and that start one in
/// text: `password=hunter2`, `Authorization: Bearer x`, `"token": "x"`.
const SECRET_WORDS: [&str; 15] = [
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
    "access_key",
    "private_key",
    "privatekey",
    "bearer",
];

/// How many strings deep JSON inside a string of JSON is still read by its keys. Every level escapes its quotes
/// once more, so what is deeper goes through the word rule alone ([`mask_words`]).
const MAX_TEXT_DEPTH: usize = 8;

/// What stands for a removed value.
pub const REDACTED: &str = "[redacted]";

/// The longest string kept whole: a file's contents or a payload isn't an argument worth a megabyte
/// of log.
const MAX_STRING: usize = 256;

/// Arguments that are what the client typed, wrote or delivered: the log keeps their size, not
/// their text (a password typed into a device is still a password).
///
/// Every parameter of the method table that may carry such text is either here or in
/// [`REVIEWED`] with the reason it stays; a test in `sim-api` fails for a text-like parameter name
/// in neither.
pub fn content_fields(tool: &str) -> &'static [&'static str] {
    match tool {
        // Clipboard text is often a password or a one-time code, like what `type` types.
        "type" | "clipboard_set" => &["text"],
        "write" => &["text", "base64"],
        "defaults_write" | "prefs_write" => &["value"],
        // Android's settings provider takes any text: a Wi-Fi password, a custom keyboard's word list (#4625).
        "settings" | "setprop" => &["value"],
        // A notification's title and text are a message's content (#4625).
        "notification_post" => &["text", "title", "actions"],
        "notification" => &["text", "title", "contains", "reply"],
        // What is spoken into the WAV, and later into the microphone (#4625).
        "audio_synthesize" => &["text"],
        // A key press is a character of typed text: a PIN typed key by key is a run of them, as in a
        // recording's `key` events ([`redact_event_row`]; #4625).
        "key" => &["usage", "android_keycode"],
        // Rows a provider is given and extras an intent or a launch carries: a shared text, a message body (#4625).
        "content" => &["values", "extras"],
        "intent" | "launch" => &["extras"],
        // Contacts, calls and messages: made up, but nothing says so (#2512).
        "seed" => &["contacts", "calendar", "call_log", "sms_inbox"],
        // Values bound into a SQL statement and what a held request is edited to (#4625).
        "db_query" | "db_exec" => &["params"],
        "network_release" => &["edit"],
        // An SDK request's payload is what an app is told (#4625).
        "sdk_request" => &["payload"],
        // The values a plan's `${name}` placeholders fill: typed by its `type` steps (#4625).
        "plan_run" | "plan_suite" => &["params"],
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
        // What a field is waited to show, which is often what was typed into it (#4768).
        "wait_for" => &["text"],
        // The values typed into a form (#4776).
        "set_ui_state" => &["fields"],
        // The screen lock credential and the one it replaces (#2473). `pin` isn't a secret key:
        // it would match `pinch` and `pinned`.
        "screen_lock" => &["pin", "password", "pattern", "old"],
        // The screen lock PIN wake_and_unlock types (#2450).
        "wake_and_unlock" => &["pin"],
        // The screen lock PIN biometric's Android enroll confirms in Settings (#2473).
        "biometric" => &["pin"],
        // Whoever has it gets the session back (#5478).
        "session_open" | "session_status" => &["request_id"],
        // A client's own rows hold what it did and typed, and the values it marks secret (#6296).
        "record_track_append" | "recording_track_import" => &["rows"],
        _ => &[],
    }
}

/// Parameters whose names read as text but stay in the log, as `(method, parameter, why)`. A
/// parameter that carries typed text or a message's content is in [`content_fields`] instead. A
/// test in `sim-api` walks the method table: a text-like parameter name in neither fails it, and
/// so does an entry here that names no parameter or one redacted now.
pub const REVIEWED: &[(&str, &str, &str)] = &[
    ("scene_describe", "body", "a device type id of the 3D body table"),
    ("scene_render", "body", "a device type id of the 3D body table"),
    ("scene_play", "script", "a scene script: a 3D scene's choreography, not text typed on a device"),
    ("scene_record", "script", "a scene script: a 3D scene's choreography, not text typed on a device"),
    ("perf_record_query", "query", "a query over a recorded trace's own data, not typed device text"),
    ("mem_artifact", "content", "a boolean: whether to include contents"),
    ("stream_start", "input", "a boolean: whether the stream takes input"),
    ("record_mark", "label", "a name the caller gives a mark, shown with it"),
    ("record_track_append", "label", "a name the caller gives a track, shown with it"),
    ("recording_track_import", "label", "a name the caller gives a track, shown with it"),
    ("session_open", "label", "a name the caller gives a session"),
    ("sessions", "label", "the name that picks sessions"),
    ("record_save", "label", "a name the caller gives a saved recording"),
    ("focus_navigate", "label", "the text of the element to focus: what the screen shows, not what is typed"),
    ("focus_navigate", "text", "the text of the element to focus: what the screen shows, not what is typed"),
    ("recording", "label", "a name that picks a recording"),
    ("recording_hold", "label", "whose hold it is, shown to whoever finds the recording held"),
    ("share_sheet", "label", "the target to pick: what the sheet shows, not what is typed"),
    ("recording_events", "q", "a search term over events that are redacted where they are read (docs/design/record-playback.md)"),
    ("plan_runs", "plan", "the name of the plan whose runs to list, not a plan's text"),
    ("gym_check", "answer", "an agent's answer to a gym task, not text typed on a device"),
    ("gym_check", "params", "the values a task's generator drew, a test fixture"),
    (
        "plan_run",
        "plan",
        "a plan file's path; an inline plan (a value with a newline) is masked by redact_content, since its steps hold typed text",
    ),
    ("a11y_audit", "rules", "audit rule names"),
    ("open_url", "url", "a URL to open; credentials in it are masked by scrub_string, and `secret: true` keeps only its host"),
    ("launch", "args", "an app's launch arguments: a command line, not typed text"),
    ("content", "arg", "a provider call's argument: a name or identifier"),
    ("content", "uri", "a content:// URI; credentials in it are masked by scrub_string, and `secret: true` keeps only its host"),
    ("content", "where", "a selection clause naming columns"),
    ("connectivity", "data", "a boolean"),
    ("prototype", "data", "a simulated platform event's payload, not typed text"),
    ("prototype", "label", "a name the caller gives a saved prototype, shown under its icon"),
    ("prototype", "pin", "a boolean: whether to ask for a home-screen shortcut"),
    ("ble_peripheral", "value", "a simulated characteristic's bytes in hex: a test fixture, not typed text"),
    ("prototype", "patch", "a prototype's design patch (an array of edits), not typed text"),
    ("prototype_run", "spec", "a prototype's design document, not typed text"),
    ("prototype_export", "spec", "a prototype's design document, not typed text"),
    ("prototype_stamp", "spec", "a prototype's design document, not typed text"),
    ("prototype_stamp", "label", "the name the caller gives the app, shown under its icon"),
    ("prototype", "spec", "a prototype's design document, not typed text"),
    ("locale", "value", "language tags, a region, a time zone or a flag"),
    ("intent", "data", "an intent's data URI; credentials in it are masked by scrub_string, and `secret: true` keeps only its host"),
    ("exec", "args", "a command line run on the device, which is what an audit should show"),
    ("logs", "predicate", "a log filter"),
    ("db_query", "sql", "the statement, which is what an audit should show; bound values go in params, which is redacted"),
    ("db_exec", "sql", "the statement, which is what an audit should show; bound values go in params, which is redacted"),
    ("network_shape", "rules", "shaping rules: hosts and numbers"),
    ("network_mock", "expect", "the request shape a mock answers, a test fixture"),
    (
        "network_mock",
        "rules",
        "mock rules: matchers and canned responses written as test fixtures; a secret-named key is masked by is_secret_key",
    ),
    ("network_breakpoints", "rules", "breakpoint matchers"),
    ("device_finish", "body", "a body model's name"),
    ("cellular", "data", "a data network's name"),
    ("phone_call", "number", "the dialed number: dialing data, not typed content or a secret"),
    ("sensor", "values", "sensor readings (numbers)"),
    ("prototype_launch", "args", "an app's launch arguments: a command line, not typed text"),
    ("car_start", "input", "an input source's name"),
    ("vehicle", "value", "a vehicle property's value (a gear, a speed, a flag)"),
    ("tooling_xcode", "pin", "whether to save the installed Xcode as simee's pin: a boolean"),
];

/// Whether `tool`'s parameter `name` is removed from the log as content.
pub fn is_content_field(tool: &str, name: &str) -> bool {
    content_fields(tool).contains(&name)
}

/// The parameter of `tool` that holds a URL which `secret: true` in the call says carries a secret (#5518).
pub fn secret_url_field(tool: &str) -> Option<&'static str> {
    match tool {
        "open_url" => Some("url"),
        "intent" => Some("data"),
        "content" => Some("uri"),
        _ => None,
    }
}

/// The URL of a call that marks it `secret`. Anything but `false` or nothing marks it: a call whose
/// `secret` is of the wrong type is refused, and still logged.
fn secret_url<'a>(tool: &str, args: &'a Value) -> Option<&'a Value> {
    let marked = args.get("secret").is_some_and(|v| !matches!(v, Value::Null | Value::Bool(false)));
    args.get(secret_url_field(tool)?).filter(|v| marked && !v.is_null())
}

/// Whether the call marks its URL `secret`.
pub fn has_secret_url(tool: &str, args: &Value) -> bool {
    secret_url(tool, args).is_some()
}

/// `url` with only its scheme and host: `app://host/[redacted]`. One with no `://` (`tel:...`) keeps its scheme.
pub fn host_only(url: &str) -> String {
    let is_scheme = |s: &str| {
        s.starts_with(|c: char| c.is_ascii_alphabetic()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
    };
    let Some((scheme, rest)) = url.split_once(':').filter(|(s, _)| is_scheme(s)) else { return REDACTED.into() };
    let Some(rest) = rest.strip_prefix("//") else { return format!("{scheme}:{REDACTED}") };
    let end = rest.find(|c: char| matches!(c, '/' | '?' | '#' | '\\') || c.is_whitespace()).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(end);
    let host = match authority.rsplit_once('@') {
        Some((_, host)) => format!("{REDACTED}@{host}"),
        None => authority.to_owned(),
    };
    let tail = if matches!(tail, "" | "/") { tail.to_owned() } else { format!("/{REDACTED}") };
    format!("{scheme}://{host}{tail}")
}

/// The shortest part of a secret URL looked for on its own in an error's text.
const MIN_PART: usize = 4;

/// `text` (an error about the call) without the URL the call marks `secret`, nor any part of what
/// follows its host: an error may quote the URL, or only a piece of it.
pub fn mask_secret_url(tool: &str, args: &Value, text: &str) -> String {
    let Some(url) = secret_url(tool, args).and_then(Value::as_str).filter(|u| !u.is_empty()) else { return text.to_owned() };
    let mut out = text.replace(url, &host_only(url));
    let after_scheme = url.split_once(':').map_or(url, |(_, rest)| rest);
    let tail = match after_scheme.strip_prefix("//") {
        Some(rest) => rest.find(['/', '?', '#']).map_or("", |i| &rest[i..]),
        None => after_scheme,
    };
    let user = after_scheme.strip_prefix("//").and_then(|r| r[..r.len() - tail.len()].rsplit_once('@')).map_or("", |(user, _)| user);
    let separator = |c: char| matches!(c, '/' | '?' | '#' | '&' | '=' | ':');
    let mut parts: Vec<&str> = tail.split(separator).chain(user.split(separator)).filter(|p| p.len() >= MIN_PART).collect();
    parts.sort_by_key(|p| std::cmp::Reverse(p.len()));
    for part in parts {
        out = out.replace(part, REDACTED);
    }
    out
}

/// `args` with only the content fields of `tool` replaced (see [`content_fields`]) and a URL marked
/// `secret` cut to its host: what a record
/// that keeps its own arguments whole needs, with no scrubbing or cutting of the rest.
pub fn redact_content(tool: &str, args: &Value) -> Value {
    let mut out = args.clone();
    mask_content(tool, &mut out);
    out
}

fn mask_content(tool: &str, args: &mut Value) {
    if let Some(url) = secret_url(tool, args) {
        let kept = url.as_str().map_or_else(|| REDACTED.to_owned(), host_only);
        if let Some(field) = secret_url_field(tool) {
            args[field] = kept.into();
        }
    }
    if let Some(fields) = args.as_object_mut() {
        // `plan_run`'s plan is a path or the YAML itself: the YAML's `type` steps hold typed text.
        if tool == "plan_run"
            && let Some(v) = fields.get_mut("plan")
            && v.as_str().is_some_and(|s| s.contains('\n'))
        {
            *v = format!("{REDACTED} ({} bytes)", v.as_str().map_or(0, str::len)).into();
        }
        // `prototype_run`'s `type` steps hold typed text; the other steps say what was done.
        if tool == "prototype_run" {
            for step in fields.get_mut("steps").and_then(Value::as_array_mut).into_iter().flatten() {
                if let Some(text) = step.pointer_mut("/type/text") {
                    *text = REDACTED.into();
                }
            }
        }
        // A download address is kept without its user and query (#3662).
        let address = match tool {
            "tooling_xcode" => Some("from"),
            "tooling_stage" => Some("cache"),
            _ => None,
        };
        if let Some(Value::String(address)) = address.and_then(|name| fields.get_mut(name)) {
            *address = address_shown(address);
        }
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
}

/// `args` as the log keeps them: secret keys and what a tool carries as content removed, secrets
/// inside text masked, long strings cut.
pub fn redact(tool: &str, args: &Value) -> Value {
    let mut out = redact_content(tool, args);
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
    SECRET_WORDS.iter().any(|w| names(&key, w))
}

/// Whether the lowercase `key` has `word` in it. A `tokenizer` has no token, but a `tokenizer_key` and a `tokenizer_auth` are secrets.
fn names(key: &str, word: &str) -> bool {
    key.match_indices(word).any(|(i, _)| {
        let rest = &key[i + word.len()..];
        let tokenizer = word == "token" && (rest.starts_with("izer") || rest.starts_with("iser"));
        !tokenizer || key.contains("key") || key.contains("auth")
    })
}

/// `text` cut to `max` characters, saying how long it was.
pub fn clip(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((end, _)) => format!("{}…[{} bytes]", &text[..end], text.len()),
        None => text.to_owned(),
    }
}

/// `text` with the secrets in it masked: in JSON the values of secret keys, at any depth and in JSON inside
/// its strings; in any other text the value after `password=`, `"token":`, `Cookie:` or `Bearer `, a quoted
/// one to its closing quote, and the user and password of a URL.
pub fn scrub_string(text: &str) -> String {
    scrub_text(text, 0)
}

fn scrub_text(text: &str, depth: usize) -> String {
    let json = if depth < MAX_TEXT_DEPTH { mask_json(text, depth) } else { None };
    json.unwrap_or_else(|| mask_userinfo(&mask_words(text)))
}

/// `text` with its secrets masked when it is JSON; as it was written when there are none.
fn mask_json(text: &str, depth: usize) -> Option<String> {
    let json = text.trim();
    if !json.starts_with(['{', '[', '"']) || !json.ends_with(['}', ']', '"']) {
        return None;
    }
    // As bytes, like all else the web player's module reads: its parser is there once.
    let mut value: Value = serde_json::from_slice(json.as_bytes()).ok()?;
    let changed = mask_value(&mut value, depth + 1);
    // The word rule sees what the walk doesn't: a key that is there twice.
    // A `Value` always can be written; its `to_string` would be a second writer in the module.
    Some(if changed { mask_words(&serde_json::to_string(&value).unwrap_or_else(|_| REDACTED.into())) } else { mask_words(text) })
}

/// Masks the values of secret keys in `value` and the secrets in its other strings, which are `depth` strings
/// deep. Whether anything changed.
fn mask_value(value: &mut Value, depth: usize) -> bool {
    let mut changed = false;
    match value {
        Value::Object(map) => {
            let shown = |key: &str| mask_userinfo(&mask_words(key));
            if map.keys().any(|k| shown(k) != *k) {
                rename_keys(map, shown);
                changed = true;
            }
            for (key, v) in map.iter_mut() {
                if !holds_secret(key, v) {
                    changed |= mask_value(v, depth);
                } else if v != REDACTED {
                    *v = REDACTED.into();
                    changed = true;
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(|v| changed |= mask_value(v, depth)),
        Value::String(s) => {
            let masked = scrub_text(s, depth);
            changed = masked != *s;
            *s = masked;
        }
        _ => {}
    }
    changed
}

/// Gives every key of `map` its `name`. Of keys that get the same one, the later have ` (2)`, ` (3)` after it: no value is lost.
fn rename_keys(map: &mut Map<String, Value>, name: impl Fn(&str) -> String) {
    let mut taken: HashMap<String, usize> = HashMap::new();
    let mut named = Map::new();
    for (key, value) in std::mem::take(map) {
        let name = name(&key);
        let mut unique = name.clone();
        if named.contains_key(&unique) {
            // Goes on from the last number this name got, so that many of them don't each try them all.
            let count = taken.entry(name.clone()).or_insert(1);
            while named.contains_key(&unique) {
                *count += 1;
                unique = format!("{name} ({count})");
            }
        }
        named.insert(unique, value);
    }
    *map = named;
}

/// Whether `key` is a secret's and `value` can be one: `has_password: true` isn't, nor is a count of tokens
/// (`input_tokens: 512`).
fn holds_secret(key: &str, value: &Value) -> bool {
    match value {
        Value::Null | Value::Bool(_) => false,
        Value::Number(_) => is_secret_number(key),
        _ => is_secret_key(key),
    }
}

fn is_secret_number(key: &str) -> bool {
    let key = key.to_ascii_lowercase();
    SECRET_WORDS.iter().any(|w| names(&key, w) && (*w != "token" || key.ends_with("token") || key.ends_with("code")))
}

/// Whether `s`, in lowercase, is what `f64`'s parser takes, but for a `+` before it. Parsing it would bring tables of 10 KB
/// into the web player's module.
fn is_number(s: &str) -> bool {
    let s = s.strip_prefix('-').unwrap_or(s);
    let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    let (number, exponent) = s.split_once('e').map_or((s, None), |(n, e)| (n, Some(e)));
    let (whole, fraction) = number.split_once('.').unwrap_or((number, ""));
    let exponent = exponent.is_none_or(|e| {
        let e = e.strip_prefix(['+', '-']).unwrap_or(e);
        !e.is_empty() && digits(e)
    });
    matches!(s, "inf" | "infinity" | "nan") || (whole.len() + fraction.len() > 0 && digits(whole) && digits(fraction) && exponent)
}

fn is_delimiter(b: u8) -> bool {
    b.is_ascii_whitespace() || matches!(b, b'&' | b',' | b';' | b'"' | b'\'' | b')' | b'}' | b']' | b'<' | b'>')
}

/// A quote in text: the character, the backslashes before each, which say how many strings deep it is, and how many
/// there are together (`"""`).
#[derive(Clone, Copy, PartialEq)]
struct Quote {
    mark: u8,
    level: usize,
    run: usize,
}

/// How the start of a private key reads.
const PEM: &str = "-----BEGIN";

/// The most backslashes before a quote, and quotes together, whose closing one is looked for past what is then masked: four
/// strings deep, and one more than `"""`. Quotes that find none all differ in one of the two, so this bounds how often the
/// same text is read for them.
const MAX_LEVEL_AHEAD: usize = 15;
const MAX_RUN_AHEAD: usize = 4;

/// The name that a secret word is in, and what follows it.
#[derive(Clone, Copy, Default)]
struct Name {
    end: usize,
    /// Where the quote after a quoted key ends.
    quote: Option<usize>,
    /// Where what follows the name, that quote and blanks starts.
    next: usize,
    /// Where the name starts, no earlier than the text before it was passed.
    start: usize,
    /// Whether it is a quoted key, and a secret's.
    secret_key: bool,
}

#[cfg(test)]
thread_local! {
    /// The bytes [`Scan`] read on this thread, those it read again among them.
    static STEPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Counts bytes read, for the test that they are in proportion to the text.
#[cfg(test)]
fn stepped(bytes: usize) {
    STEPS.with(|steps| steps.set(steps.get() + bytes));
}

#[cfg(not(test))]
fn stepped(_: usize) {}

/// Text read from its start, for [`mask_words`]. The time it takes is in proportion to the text's length, because each step
/// passes what it read, or remembers it ([`Scan::name`], [`Scan::count`], [`Scan::cookies`]), or reads what only one word
/// comes before. A new step has to do one of these.
struct Scan<'a> {
    text: &'a str,
    bytes: &'a [u8],
    /// The quotes (and their level) open at `counted`: those seen an odd number of times, the latest last.
    open: Vec<(u8, usize)>,
    counted: usize,
    /// The last name asked for: a name may have many words in it.
    name: Name,
    /// Up to where [`Scan::cookies`] found no `=`.
    no_cookies: usize,
}

impl Scan<'_> {
    fn while_at(&self, from: usize, wanted: impl Fn(u8) -> bool) -> usize {
        let mut i = from;
        while self.bytes.get(i).is_some_and(|b| wanted(*b)) {
            i += 1;
        }
        stepped(i - from + 1);
        i
    }

    fn blanks(&self, i: usize) -> usize {
        self.while_at(i, |b| b == b' ' || b == b'\t')
    }

    fn line_end(&self, i: usize) -> usize {
        self.while_at(i, |b| b != b'\n' && b != b'\r')
    }

    /// The name that the word ending at `i` is in. The text before `passed` was passed before that word was found.
    fn name(&mut self, i: usize, passed: usize) -> Name {
        if self.name.end < i {
            let end = self.while_at(i, |b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'$') || b >= 0x80);
            let quote = self.quote(end).map(|(_, end)| end);
            let start = self.text[passed..end].rfind(['"', '\'']).map_or(passed, |quote| passed + quote + 1);
            let secret_key = quote.is_some() && is_secret_key(&self.text[start..end]);
            self.name = Name { end, quote, next: self.blanks(quote.unwrap_or(end)), start, secret_key };
        }
        self.name
    }

    /// The quote that starts at `i`, and where it ends.
    fn quote(&self, i: usize) -> Option<(Quote, usize)> {
        let mark_at = self.while_at(i, |b| b == b'\\');
        let mark = *self.bytes.get(mark_at).filter(|b| matches!(b, b'"' | b'\''))?;
        let level = mark_at - i;
        let mut end = mark_at + 1;
        let mut run = 1;
        // As many backslashes and the same mark again.
        while self.bytes.get(end..=end + level).is_some_and(|next| next[level] == mark && next[..level].iter().all(|b| *b == b'\\')) {
            end += level + 1;
            run += 1;
        }
        stepped(end - i);
        Some((Quote { mark, level, run }, end))
    }

    /// Where what follows `quote` ends, and where its closing quote does; without one, `Err` with where the line (or
    /// with `lines` the text) ends. A quote inside it has more backslashes, and one that ends the text around it fewer.
    fn closing(&self, quote: Quote, from: usize, lines: bool) -> Result<(usize, usize), usize> {
        let found = self.find_closing(quote, from, lines);
        stepped(found.map_or_else(|cut| cut, |(_, end)| end) - from);
        found
    }

    fn find_closing(&self, quote: Quote, from: usize, lines: bool) -> Result<(usize, usize), usize> {
        let (mut slashes, mut run, mut first, mut last) = (0, 0, from, from);
        for (i, b) in self.bytes.iter().enumerate().skip(from) {
            if *b == b'\\' {
                slashes += 1;
                continue;
            }
            let own = slashes % (2 * quote.level + 2);
            slashes = 0;
            if *b == quote.mark && own <= quote.level {
                let start = i - own;
                (run, first) = if run > 0 && start == last { (run + 1, first) } else { (1, start) };
                last = i + 1;
                if run == quote.run || own < quote.level {
                    return Ok((first, last));
                }
            } else if matches!(b, b'\n' | b'\r') && !lines {
                return Err(i);
            }
        }
        Err(self.bytes.len())
    }

    /// The end of the private key that starts at `i`: after its last line, or the text's.
    fn pem(&self, i: usize) -> Option<usize> {
        let key = self.text[i..].starts_with(PEM).then(|| &self.text[i..])?;
        let last = key.find("-----END").map(|end| end + 8);
        Some(last.and_then(|end| key[end..].find("-----").map(|dashes| i + end + dashes + 5)).unwrap_or(self.text.len()))
    }

    /// The value in the quotes that start at `i`, without them; `None` when they hold nothing.
    fn quoted(&mut self, i: usize, word: usize, is_key: bool) -> Option<(usize, usize)> {
        let (quote, inside) = self.quote(i)?;
        let next = self.bytes.get(inside);
        let blank = next.is_some_and(u8::is_ascii_whitespace);
        let ends = blank || next.is_none_or(|b| matches!(b, b',' | b';' | b')' | b'}' | b']'));
        // `""`, or the quote around `"password:"`.
        if ends && (quote.run % 2 == 0 || quote.run == 1 && !is_key && self.is_open(quote, word)) {
            return None;
        }
        let start = self.while_at(inside, |b| b.is_ascii_whitespace());
        // Looked for to its end only when no quote closes it: the text after is then passed.
        let pem = self.text[start..].starts_with(PEM);
        let ahead = quote.level <= MAX_LEVEL_AHEAD && quote.run <= MAX_RUN_AHEAD;
        match self.closing(quote, inside, ahead && (pem || quote.run > 2)) {
            Ok((end, _)) => Some((inside, end)),
            // `unexpected token: " at 5` has none.
            Err(_) if ahead && blank && quote.run == 1 && !pem => None,
            // One that was cut, or that goes on after its line. Of such a value only the first line is masked, unless it is a
            // private key or in `"""`: a quote on a later line is as likely another's, and the lines between would be lost.
            Err(cut) => {
                let end = self.pem(start).unwrap_or_else(|| self.line_end(start));
                // Past the bound on quotes, all that was read is passed: here the line, also after a private key's end.
                Some((inside, if ahead { end } else { end.max(cut) }))
            }
        }
    }

    /// Counts the quotes up to `at`, which is no earlier than the last place asked for.
    fn count(&mut self, at: usize) {
        stepped(at - self.counted);
        let mut slashes = 0;
        for b in &self.bytes[self.counted..at] {
            match b {
                b'\\' => slashes += 1,
                b'"' | b'\'' => {
                    let seen = (*b, slashes.min(16));
                    match self.open.iter().position(|q| *q == seen) {
                        Some(i) => drop(self.open.remove(i)),
                        None => self.open.push(seen),
                    }
                    slashes = 0;
                }
                _ => slashes = 0,
            }
        }
        self.counted = at;
    }

    /// Whether `quote` is open at `at`.
    fn is_open(&mut self, quote: Quote, at: usize) -> bool {
        self.count(at);
        self.open.contains(&(quote.mark, quote.level.min(16)))
    }

    /// The end of the unquoted word at `i`.
    fn word(&self, i: usize, ends: impl Fn(u8) -> bool) -> usize {
        if self.text[i..].starts_with(REDACTED) {
            return i + REDACTED.len();
        }
        let end = self.while_at(i, |b| !ends(b));
        // The backslashes before a quote are the quote's.
        let quoted = matches!(self.bytes.get(end), Some(b'"' | b'\''));
        if quoted { i + self.text[i..end].trim_end_matches('\\').len() } else { end }
    }

    /// The end of the JSON object or array at `i` in text that isn't whole JSON, or where it was cut: the end of
    /// the text with `lines`, else of its line. `None` when a bracket is only a bracket.
    fn container(&self, i: usize, lines: bool) -> Option<usize> {
        let bracket = |i: usize| matches!(self.bytes.get(i), Some(b'{' | b'['));
        if !bracket(i) {
            return None;
        }
        let first = self.while_at(i + 1, |b| if lines { b.is_ascii_whitespace() } else { b == b' ' });
        if !bracket(first) && self.quote(first).is_none() && !self.bytes.get(first).is_some_and(u8::is_ascii_digit) {
            return None;
        }
        let (mut at, mut depth) = (i, 0usize);
        while let Some(b) = self.bytes.get(at) {
            stepped(1);
            match b {
                b'{' | b'[' => depth += 1,
                b'}' | b']' => depth -= 1,
                b'\n' | b'\r' if !lines => return Some(at),
                b'\\' | b'"' | b'\'' => {
                    let Some((quote, inside)) = self.quote(at) else {
                        // Backslashes that no quote follows.
                        at = self.while_at(at, |b| b == b'\\');
                        continue;
                    };
                    // `""` is an empty string.
                    at =
                        if quote.run % 2 == 0 { inside } else { self.closing(quote, inside, lines).map_or_else(|cut| cut, |(_, end)| end) };
                    continue;
                }
                _ => {}
            }
            at += 1;
            if depth == 0 {
                break;
            }
        }
        Some(at)
    }

    /// The end of the header value `a=1; b=2` at `i`: its line's, or the quote's around it. `word` is where its name is.
    fn cookies(&mut self, i: usize, word: usize) -> Option<usize> {
        if i < self.no_cookies {
            return None;
        }
        let first = self.word(i, |b| b.is_ascii_whitespace() || matches!(b, b'"' | b'\''));
        if !self.text[i..first].contains('=') && !self.text[i..first].ends_with(';') {
            self.no_cookies = first;
            return None;
        }
        self.count(word);
        let Some((mark, level)) = self.open.last().copied() else { return Some(self.line_end(i)) };
        let quote = Quote { mark, level, run: 1 };
        let mut from = i;
        loop {
            match self.closing(quote, from, false) {
                Err(end) => return Some(end),
                // A quoted value (`a='x y'`) is part of it.
                Ok((end, inside)) if self.text[..end].ends_with('=') => match self.closing(quote, inside, false) {
                    Ok((_, end)) => from = end,
                    Err(_) => return Some(end),
                },
                Ok((end, _)) => return Some(end),
            }
        }
    }
}

/// Masks the value after each of [`SECRET_WORDS`]: `word=x`, `Bearer x`, and after a quoted key with one in it,
/// `"word": "x"` or `\"my_words\":\"x\"`, by the rule for JSON's keys ([`holds_secret`]).
fn mask_words(text: &str) -> String {
    let lower = text.to_ascii_lowercase();
    let mut scan = Scan { text, bytes: text.as_bytes(), open: Vec::new(), counted: 0, name: Name::default(), no_cookies: 0 };
    // Where each word is next, so that the text is searched once for each.
    let mut next = SECRET_WORDS.map(|w| lower.find(w));
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    loop {
        for (place, word) in next.iter_mut().zip(SECRET_WORDS) {
            if place.is_some_and(|p| p < at) {
                *place = lower[at..].find(word).map(|p| at + p);
            }
        }
        let Some((start, word)) = next.iter().zip(SECRET_WORDS).filter_map(|(p, w)| Some(((*p)?, w))).min_by_key(|(p, _)| *p) else {
            break;
        };
        let end_of_word = start + word.len();
        let before = at;
        out.push_str(&text[at..end_of_word]);
        at = end_of_word;
        // The value follows after blanks and `=` or `:`, or after a quoted key and those; for `Bearer x` after the blanks alone.
        let name = scan.name(end_of_word, before);
        let is_key = name.quote.is_some();
        let mut i = if is_key || name.end == end_of_word { name.next } else { end_of_word };
        let separated = scan.bytes.get(i).is_some_and(|b| matches!(b, b'=' | b':'));
        if is_key && !name.secret_key {
            // `"tokenizer": "bert"`.
            continue;
        } else if separated {
            // `=>`, `==` and `:=` too.
            i = scan.blanks(scan.while_at(i, |b| matches!(b, b'=' | b':' | b'>')));
        } else if is_key || word != "bearer" || i == end_of_word {
            // `tokens`, `token_count`: a word that only starts like one.
            continue;
        }
        // The value; empty when there is none. A bare one after a quoted key is quoted, so that JSON stays JSON.
        let mut bare = true;
        let (value, end) = if separated && scan.quote(i).is_some() {
            bare = false;
            scan.quoted(i, start, is_key).unwrap_or((i, i))
        } else if let Some(end) = separated.then(|| scan.container(i, is_key).or_else(|| scan.pem(i))).flatten() {
            (i, end)
        } else {
            let mut end = scan.word(i, is_delimiter);
            let shown = &lower[i..end];
            let number = shown.starts_with(|c: char| c.is_ascii_digit() || c == '-') && is_number(shown);
            // `case "password": return x` is source.
            let source = is_key && matches!(shown, "return" | "break" | "continue" | "throw");
            let count = number && is_key && !is_secret_number(&text[name.start..name.end]);
            if separated && (matches!(shown, "null" | "true" | "false") || source || count) {
                end = i;
            }
            // A scheme in front of the credential (`Authorization: Bearer x`) takes the next word too.
            if matches!(shown, "bearer" | "basic" | "token") && scan.bytes.get(end) == Some(&b' ') {
                end = scan.word(end + 1, is_delimiter);
            }
            if word == "cookie"
                && let Some(cookies) = scan.cookies(i, start)
            {
                end = end.max(cookies);
            }
            (i, end)
        };
        out.push_str(&text[at..value]);
        if end > value {
            let quote = name.quote.filter(|_| bare).map_or("", |end| &text[name.end..end]);
            out.extend([quote, REDACTED, quote]);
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
                rename_keys(map, |k| if needs_home_mask(k, home) { mask_home_as(k, home, false) } else { k.to_owned() });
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

/// One line of a recording's `client/<name>.jsonl` (#6296) as it leaves the host: at any depth, the value of
/// a secret key removed and every other string through [`scrub_string`] (not cut: a transcript is
/// text to read), and home folders masked. What the client marked secret was never written. An `id` or
/// `parent` that had to change is one mark per value, so that rows still find each other.
pub fn redact_client_row(row: &Value) -> Value {
    let mut out = row.clone();
    mask_value(&mut out, 0);
    mask_home_in(&mut out, Home::host());
    for name in ["id", "parent"] {
        if let (Some(Value::String(was)), Some(Value::String(now))) = (row.get(name), out.get_mut(name))
            && was != now
        {
            *now = stand_in(was);
        }
    }
    out
}

/// Letters and marks that draw as nothing: fillers and joiners, and the empty Braille cell.
const BLANK: [char; 8] = ['\u{34f}', '\u{115f}', '\u{1160}', '\u{17b4}', '\u{17b5}', '\u{2800}', '\u{3164}', '\u{ffa0}'];

/// `text` on one line: one space for blanks and line ends, and no character that can't be seen or turns text round.
fn one_line(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    loop {
        // A word at a time: a text may be long.
        let word = rest.bytes().take_while(u8::is_ascii_graphic).count();
        out.push_str(&rest[..word]);
        rest = &rest[word..];
        let Some(c) = rest.chars().next() else { break };
        rest = &rest[c.len_utf8()..];
        if !c.is_whitespace() {
            if !invisible(c) && !BLANK.contains(&c) {
                out.push(c);
            }
        } else if !out.is_empty() && !out.ends_with(' ') {
            out.push(' ');
        }
    }
    out.truncate(out.trim_end().len());
    out
}

/// The text `text` of a client row's field `name` for a reader that shows it: on one line, and then by the rules of
/// [`redact_client_row`], so that they see what the reader of it does. An `id` or `parent` without a secret stays as it is.
pub fn redact_client_text(name: &str, text: &str) -> String {
    let first = one_line(text);
    let mut line = first.clone();
    // JSON that is written anew may have such characters again, which were escapes in it: once for each string in a string.
    for _ in 0..=MAX_TEXT_DEPTH {
        let now = mask_home(&scrub_string(&line), Home::host());
        let settled = now == line || {
            line = one_line(&now);
            line == now
        };
        if settled {
            return match name {
                "id" | "parent" if now == first => text.to_owned(),
                "id" | "parent" => stand_in(text),
                _ => now,
            };
        }
    }
    REDACTED.to_owned()
}

/// A client row for a reader that shows its fields: each of its texts that has a secret is masked as
/// [`redact_client_text`] does, and so on one line. The others stay as they are.
pub fn redact_shown_client_row(row: &Value) -> Value {
    let mut out = row.clone();
    if let Value::Object(fields) = &mut out {
        for name in ["id", "parent"] {
            if let Some(Value::String(text)) = fields.get_mut(name) {
                *text = redact_client_text(name, text);
            }
        }
    }
    mask_shown(&mut out);
    out
}

fn mask_shown(value: &mut Value) {
    /// The text when it has a secret.
    fn masked(text: &str) -> Option<String> {
        let shown = redact_client_text("", text);
        (shown != one_line(text)).then_some(shown)
    }
    match value {
        Value::Object(map) => {
            // By the key as it was written: what it is shown as may not name a secret.
            for (key, v) in map.iter_mut() {
                if holds_secret(&one_line(key), v) { *v = REDACTED.into() } else { mask_shown(v) }
            }
            if map.keys().any(|key| masked(key).is_some()) {
                rename_keys(map, |key| masked(key).unwrap_or_else(|| key.to_owned()));
            }
        }
        Value::Array(items) => items.iter_mut().for_each(mask_shown),
        Value::String(text) => {
            if let Some(shown) = masked(text) {
                *text = shown;
            }
        }
        _ => {}
    }
}

/// A mark that is the same for the same `value`, while this process runs: its key is random, so the value can't be
/// found by trying.
fn stand_in(value: &str) -> String {
    use std::hash::{BuildHasher as _, RandomState};
    static KEY: std::sync::OnceLock<RandomState> = std::sync::OnceLock::new();
    format!("[redacted:{:016x}]", KEY.get_or_init(RandomState::new).hash_one(value))
}

#[cfg(test)]
mod tests;
