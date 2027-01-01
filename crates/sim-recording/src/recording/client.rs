//! Tracks the program driving a device adds to a recording (#6296): an agent's transcript and tool
//! calls, a test's steps, an app's own log. One file per track, `client/<name>.jsonl`, written and
//! indexed as simee's own ([`super::track`]). No file I/O here.
//!
//! What a client sends is untrusted: [`check`] takes one row apart field by field, and a row that
//! isn't understood is refused, never repaired. An error names a field or a limit and never quotes
//! a value, which may be the secret the caller was marking.
//!
//! **Secrets.** A row's `secret` lists JSON pointers into it (`/args/password`). The value there is
//! replaced before anything else is made of the row, so no file ever holds it; the row keeps the
//! pointers as `redacted`. Only what is marked is taken out: the same text in another field stays.
//!
//! **Order.** A track is ordered by `t` and only grows, so a live row can't go before one already
//! written. [`Ledger::place`] writes a row that is up to [`LATE_NS`] late at the last row's time,
//! with its own time in `at`, and refuses an older one. An import has every row and sorts them
//! ([`arrange`]). Neither puts a row after the recording's now or end: one up to [`EARLY_NS`] past
//! it is written there with its own time in `at`. Beyond that a live row is refused, and an import
//! leaves it out and counts it: a transcript often goes on after the recording.
//!
//! **Wall times.** An import may give Unix times, placed by the recording's clock readings. When
//! the wall clock was set back, a stretch of it happened twice: a time in it is taken as the later
//! one, and counted as ambiguous. When it jumped ahead (the host slept, or the clock was set forward), a
//! time it jumped over is taken as when the recorder saw the jump, and counted as jumped.
//!
//! **Open spans.** A `span` or `call` whose end isn't known is sent with `open: true` and closed by
//! a later `end` row with its `id`; [`join`] puts the two together for a reader.

use std::collections::{HashMap, VecDeque};
use std::hash::Hasher;
use std::io;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use sim_core::clock::ClockMap;
use sim_core::redact::REDACTED;

use super::events::{Line, encode};
use super::manifest::{ClientTrack, Extra};

/// The most client tracks a recording has.
pub const MAX_TRACKS: usize = 16;
/// The most bytes one row takes in the file.
pub const MAX_ROW_BYTES: usize = 16 << 10;
/// The most rows and bytes one call carries (an import from a file has the track's limits).
pub const MAX_CALL_ROWS: usize = 1_000;
pub const MAX_CALL_BYTES: u64 = 1 << 20;
/// The most rows and bytes one track holds.
pub const MAX_TRACK_ROWS: u64 = 100_000;
pub const MAX_TRACK_BYTES: u64 = 64 << 20;
/// Every name a field of some row has, or is likely to be tried with, which an error may say.
const FIELDS: &[&str] = &[
    "t", "t_ns", "t_ms", "d_ns", "d_ms", "id", "parent", "title", "body", "role", "level", "source", "args", "result", "error", "ok",
    "open", "data", "secret", "redacted", "at",
];
/// How deep `args`, `result` and `data` may nest.
pub const MAX_DEPTH: usize = 16;
/// The longest track label, in characters.
pub const MAX_LABEL: usize = 80;
/// The longest `id`, `parent`, `role`, `source` and `batch`, in bytes.
pub const MAX_WORD: usize = 64;
/// The most fields one row marks secret.
pub const MAX_SECRETS: usize = 64;
/// The most spans and calls of one track open at once.
pub const MAX_OPEN: usize = 1_024;
/// How many `batch` ids a track remembers.
pub const MAX_BATCHES: usize = 64;
/// How much older than the track's last row a live row may be.
pub const LATE_NS: i64 = 2_000_000_000;
/// How far ahead of the recording's clock a live row may be, and how far past its end an imported one.
pub const EARLY_NS: i64 = 1_000_000_000;
/// A wall clock may be set back this much between two snapshots without one saying so.
const SLEW_NS: i64 = sim_core::clock::STEP_THRESHOLD_NS as i64;

/// The kinds of row a client may send.
pub const KINDS: [&str; 6] = ["point", "span", "text", "call", "log", "end"];
/// The levels of a `log` row.
pub const LEVELS: [&str; 6] = ["trace", "debug", "info", "warn", "error", "fatal"];
/// The parts of a row that may hold a secret.
const SECRET_IN: [&str; 6] = ["title", "body", "args", "result", "error", "data"];

/// Names of simee's own tracks and parts, which a client's can't be mistaken for.
const OWN_NAMES: [&str; 16] = [
    "app",
    "attachments",
    "audio",
    "client",
    "device",
    "device_state",
    "events",
    "input",
    "logs",
    "manifest",
    "marker",
    "markers",
    "network",
    "perf",
    "timeline",
    "video",
];

/// Names Windows keeps for devices, whatever the extension.
fn is_windows_device(name: &str) -> bool {
    matches!(name, "con" | "prn" | "aux" | "nul")
        || ["com", "lpt"].iter().any(|p| name.strip_prefix(p).is_some_and(|n| n.len() == 1 && n.as_bytes()[0].is_ascii_digit()))
}

/// A track's name, which becomes its file's: lowercase letters, digits, `_` and `-`, starting with
/// a letter or digit, at most 32 bytes, and neither a name of simee's own nor a Windows device's.
pub fn check_name(name: &str) -> Result<(), String> {
    let plain = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    let shaped = (1..=32).contains(&name.len()) && plain(name.as_bytes()[0]) && name.bytes().all(|b| plain(b) || matches!(b, b'_' | b'-'));
    if !shaped {
        return Err("`track` is 1 to 32 lowercase letters, digits, `_` and `-`, starting with a letter or digit".into());
    }
    if OWN_NAMES.contains(&name) {
        return Err(format!("`track` can't be `{name}`: simee uses that name itself"));
    }
    if is_windows_device(name) {
        return Err(format!("`track` can't be `{name}`: Windows has no file of that name"));
    }
    Ok(())
}

/// The track `name`'s file in the recording's directory.
pub fn file(name: &str) -> String {
    format!("client/{name}.jsonl")
}

/// The name each of `tracks` is known by: its own, and its number after it when one before it has that too. Only a manifest
/// that simee didn't write names two tracks alike.
pub fn names(tracks: &[ClientTrack]) -> Vec<String> {
    let mut names = Vec::with_capacity(tracks.len());
    for (i, track) in tracks.iter().enumerate() {
        let mut name = track.name.clone();
        while names.contains(&name) {
            name.push_str(&format!(" ({})", i + 1));
        }
        names.push(name);
    }
    names
}

/// A track's label, trimmed; an empty one clears it.
pub fn check_label(label: &str) -> Result<Option<String>, String> {
    let label = label.trim();
    if label.chars().count() > MAX_LABEL || label.contains(char::is_control) {
        return Err(format!("`label` is at most {MAX_LABEL} characters on one line"));
    }
    Ok(Some(label.to_owned()).filter(|l| !l.is_empty()))
}

/// A track's color, in lowercase; an empty one clears it.
pub fn check_color(color: &str) -> Result<Option<String>, String> {
    if color.is_empty() {
        return Ok(None);
    }
    match color.strip_prefix('#') {
        Some(hex) if hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()) => Ok(Some(color.to_ascii_lowercase())),
        _ => Err("`color` is `#rrggbb`".into()),
    }
}

fn is_word(s: &str) -> bool {
    (1..=MAX_WORD).contains(&s.len()) && !s.trim().is_empty() && !s.contains(char::is_control)
}

/// A caller's `batch` id.
pub fn check_batch(batch: &str) -> Result<(), String> {
    if is_word(batch) { Ok(()) } else { Err(format!("`batch` is 1 to {MAX_WORD} bytes of text on one line")) }
}

/// One line of a client track. A reader keeps a `kind` and fields it doesn't know.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ClientRow {
    pub t: i64,
    #[serde(default)]
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// The `id` of the span or call this one is inside.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    /// How long it took, as the client said it: it may pass the recording's end.
    #[serde(rename = "d", default, skip_serializing_if = "Option::is_none")]
    pub d_ns: Option<i64>,
    /// Its end comes in an `end` row, or never.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub open: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ok: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
    /// The time the client gave, where `t` had to be another ([`Ledger::place`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<i64>,
    /// JSON pointers to the values the client marked secret, which were never written.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub redacted: Vec<String>,
    #[serde(flatten)]
    pub extra: Extra,
}

impl Line for ClientRow {
    fn t_ns(&self) -> i64 {
        self.t
    }
}

/// What a client's rows are stamped with, and so which fields carry their times.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stamps {
    /// `t_ns` and `d_ns`: nanoseconds from the recording's start.
    Recording,
    /// `t_ms` and `d_ms`: Unix time and a length, both in milliseconds.
    UnixMs,
}

impl Stamps {
    /// The `clock` parameter.
    pub fn parse(clock: Option<&str>) -> Result<Stamps, String> {
        match clock {
            None | Some("recording") => Ok(Stamps::Recording),
            Some("unix_ms") => Ok(Stamps::UnixMs),
            Some(_) => Err("`clock` is `recording` (rows with `t_ns`) or `unix_ms` (rows with `t_ms`)".into()),
        }
    }

    fn fields(self) -> (&'static str, &'static str) {
        match self {
            Stamps::Recording => ("t_ns", "d_ns"),
            Stamps::UnixMs => ("t_ms", "d_ms"),
        }
    }
}

/// Where a row came from, for an error that names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    /// The parameter `rows`, from 0.
    Rows(usize),
    /// A line of a file, from 1.
    Line(usize),
}

impl std::fmt::Display for Place {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Place::Rows(n) => write!(f, "`rows[{n}]`"),
            Place::Line(n) => write!(f, "line {n}"),
        }
    }
}

/// A row that passed [`check`]: secrets out, its time not yet settled (`row.t` is 0).
#[derive(Clone, Debug, PartialEq)]
pub struct Checked {
    place: Place,
    /// As sent, in the unit of its [`Stamps`].
    time: Option<u64>,
    row: ClientRow,
}

/// The fields each kind takes beside its time, `secret` and `data`; the ones it needs come first.
fn fields_of(kind: &str) -> Option<(&'static [&'static str], &'static [&'static str])> {
    Some(match kind {
        "point" => (&["title"], &["body"]),
        "span" => (&["title"], &["id", "parent", "d", "open", "body", "ok"]),
        "text" => (&["role", "body"], &["title"]),
        "call" => (&["title"], &["id", "parent", "d", "open", "body", "ok", "args", "result", "error"]),
        "log" => (&["level", "body"], &["source"]),
        "end" => (&["id"], &["ok", "result", "error"]),
        _ => return None,
    })
}

fn deeper_than(v: &Value, levels: usize) -> bool {
    let inside = |v: &Value| deeper_than(v, levels - 1);
    match v {
        Value::Array(_) | Value::Object(_) if levels == 0 => true,
        Value::Array(items) => items.iter().any(inside),
        Value::Object(map) => map.values().any(inside),
        _ => false,
    }
}

/// Takes the values that `secret` points at out of `row`: the pointers, each once.
fn take_secrets(row: &mut Value) -> Result<Vec<String>, String> {
    let list = match row.as_object_mut().and_then(|m| m.remove("secret")) {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(Value::Array(list)) if list.len() <= MAX_SECRETS => list,
        Some(_) => return Err(format!("`secret` is a list of at most {MAX_SECRETS} JSON pointers, such as `/args/password`")),
    };
    let mut pointers: Vec<String> = Vec::with_capacity(list.len());
    // An entry is named by its place: a client may have put the value there instead of a pointer.
    for (i, p) in list.into_iter().enumerate() {
        let Value::String(p) = p else { return Err("`secret` holds JSON pointers, such as `/args/password`".into()) };
        let top = p.strip_prefix('/').and_then(|rest| rest.split('/').next());
        if !top.is_some_and(|t| SECRET_IN.contains(&t)) {
            return Err(format!("`secret[{i}]` isn't a JSON pointer inside one of `{}`", SECRET_IN.join("`, `")));
        }
        // One that finds nothing is a mistake that would leave the secret in the file.
        if row.pointer(&p).is_none() {
            return Err(format!("`secret[{i}]` matches nothing in the row"));
        }
        if !pointers.contains(&p) {
            pointers.push(p);
        }
    }
    // Every pointer was found before any value goes: one inside another's value is gone with it.
    for p in &pointers {
        if let Some(v) = row.pointer_mut(p) {
            *v = REDACTED.into();
        }
    }
    Ok(pointers)
}

/// Takes one client row apart. The error doesn't name the row.
fn check_row(value: &Value, stamps: Stamps) -> Result<(Option<u64>, ClientRow), String> {
    if !value.is_object() {
        return Err("a row is a JSON object".into());
    }
    for part in ["args", "result", "data"] {
        if value.get(part).is_some_and(|v| deeper_than(v, MAX_DEPTH)) {
            return Err(format!("`{part}` nests more than {MAX_DEPTH} deep"));
        }
    }
    let mut value = value.clone();
    let redacted = take_secrets(&mut value)?;
    let Value::Object(mut map) = value else { return Err("a row is a JSON object".into()) };
    // `null` is a field left out.
    map.retain(|_, v| !v.is_null());

    let kinds = || format!("`kind` is one of `{}`", KINDS.join("`, `"));
    let kind = text(&mut map, "kind")?.ok_or_else(kinds)?;
    let (needs, takes) = fields_of(&kind).ok_or_else(kinds)?;
    let (t_field, d_field) = stamps.fields();
    let time = whole(&mut map, t_field)?;
    let length = if takes.contains(&"d") { whole(&mut map, d_field)? } else { None };
    let scale = if stamps == Stamps::UnixMs { 1_000_000 } else { 1 };
    let d_ns = length
        .map(|d| d.checked_mul(scale).and_then(|d| i64::try_from(d).ok()).ok_or_else(|| format!("`{d_field}` is too large")))
        .transpose()?;

    let has = |f: &str| needs.contains(&f) || takes.contains(&f);
    let mut row = ClientRow { d_ns, redacted, data: map.remove("data"), ..ClientRow::default() };
    for (field, slot) in [("id", &mut row.id), ("parent", &mut row.parent), ("role", &mut row.role), ("source", &mut row.source)] {
        if has(field) {
            *slot = text(&mut map, field)?;
            if slot.as_deref().is_some_and(|s| !is_word(s)) {
                return Err(format!("`{field}` is 1 to {MAX_WORD} bytes of text on one line"));
            }
        }
    }
    for (field, slot) in [("title", &mut row.title), ("body", &mut row.body), ("error", &mut row.error), ("level", &mut row.level)] {
        if has(field) {
            *slot = text(&mut map, field)?;
        }
    }
    if has("args") {
        row.args = map.remove("args");
    }
    if has("result") {
        row.result = map.remove("result");
    }
    if has("ok") {
        row.ok = flag(&mut map, "ok")?;
    }
    if has("open") {
        row.open = flag(&mut map, "open")?.unwrap_or(false);
    }
    if !map.is_empty() {
        // Only a name of ours is said: another may be a value put in the wrong place.
        let ours = FIELDS.iter().find(|f| map.contains_key(**f)).copied();
        let hint = match (ours.unwrap_or(""), stamps) {
            ("t" | "t_ms", Stamps::Recording) => "; a row's time is `t_ns`, or `t_ms` in an import with `clock: \"unix_ms\"`".to_owned(),
            ("t" | "t_ns", Stamps::UnixMs) => "; with `clock: \"unix_ms\"` a row's time is `t_ms`".to_owned(),
            _ => {
                let list: Vec<&str> = needs.iter().chain(takes).map(|f| if *f == "d" { d_field } else { *f }).collect();
                format!("; it takes `{t_field}`, `{}`, `secret`, and `data` for anything else", list.join("`, `"))
            }
        };
        let what = match ours {
            Some(name) => format!("`{name}` isn't a field of a `{kind}`"),
            None if map.len() == 1 => format!("it has a field that a `{kind}` doesn't"),
            None => format!("it has {} fields that a `{kind}` doesn't", map.len()),
        };
        return Err(format!("{what}{hint}"));
    }
    let given = |f: &str| match f {
        "id" => row.id.is_some(),
        "title" => row.title.as_deref().is_some_and(|t| !t.trim().is_empty()),
        "role" => row.role.is_some(),
        "level" => row.level.is_some(),
        "body" => row.body.is_some(),
        _ => true,
    };
    if let Some(missing) = needs.iter().find(|f| !given(f)) {
        return Err(format!("a `{kind}` needs `{missing}`"));
    }
    if row.level.as_deref().is_some_and(|l| !LEVELS.contains(&l)) {
        return Err(format!("`level` is one of `{}`", LEVELS.join("`, `")));
    }
    if row.open && row.d_ns.is_some() {
        return Err(format!("give `{d_field}` or `open: true`, not both"));
    }
    if row.open && row.id.is_none() {
        return Err("`open: true` needs an `id`, for the `end` row that closes it".into());
    }
    if kind == "span" && !row.open && row.d_ns.is_none() {
        return Err(format!("a `span` needs `{d_field}`, or `open: true` and an `end` row later"));
    }
    row.kind = kind;
    Ok((time, row))
}

fn text(map: &mut Map<String, Value>, field: &str) -> Result<Option<String>, String> {
    match map.remove(field) {
        None => Ok(None),
        Some(Value::String(s)) => Ok(Some(s)),
        Some(_) => Err(format!("`{field}` is text")),
    }
}

fn flag(map: &mut Map<String, Value>, field: &str) -> Result<Option<bool>, String> {
    match map.remove(field) {
        None => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(b)),
        Some(_) => Err(format!("`{field}` is true or false")),
    }
}

fn whole(map: &mut Map<String, Value>, field: &str) -> Result<Option<u64>, String> {
    map.remove(field).map(|v| v.as_u64().ok_or_else(|| format!("`{field}` is a whole number, 0 or more"))).transpose()
}

/// Checks one row as a client sent it: known fields of the right type, within the limits, its
/// secrets taken out.
pub fn check(value: &Value, stamps: Stamps, place: Place) -> Result<Checked, String> {
    let (time, row) = check_row(value, stamps).map_err(|e| format!("{place}: {e}"))?;
    Ok(Checked { place, time, row })
}

/// Whether some object in the JSON text `json` names a field twice, however the name is escaped. A
/// JSON reader keeps one of the two without a word, and the other `secret` may be the one that
/// counts: its value would be written. So it is asked of the text, before anything reads it. Text
/// that can't be read (it isn't JSON, or nests over 128 deep) counts as one that does.
pub fn names_twice(json: &[u8]) -> bool {
    struct Once;
    impl<'de> Deserialize<'de> for Once {
        fn deserialize<D: serde::Deserializer<'de>>(from: D) -> Result<Once, D::Error> {
            from.deserialize_any(Once)
        }
    }
    impl<'de> serde::de::Visitor<'de> for Once {
        type Value = Once;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("JSON with each field once")
        }
        fn visit_unit<E>(self) -> Result<Once, E> {
            Ok(Once)
        }
        fn visit_bool<E>(self, _: bool) -> Result<Once, E> {
            Ok(Once)
        }
        fn visit_i64<E>(self, _: i64) -> Result<Once, E> {
            Ok(Once)
        }
        fn visit_u64<E>(self, _: u64) -> Result<Once, E> {
            Ok(Once)
        }
        fn visit_f64<E>(self, _: f64) -> Result<Once, E> {
            Ok(Once)
        }
        fn visit_str<E>(self, _: &str) -> Result<Once, E> {
            Ok(Once)
        }
        fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut from: A) -> Result<Once, A::Error> {
            while from.next_element::<Once>()?.is_some() {}
            Ok(Once)
        }
        fn visit_map<A: serde::de::MapAccess<'de>>(self, mut from: A) -> Result<Once, A::Error> {
            let mut names = std::collections::HashSet::new();
            while let Some(name) = from.next_key::<String>()? {
                if !names.insert(name) {
                    return Err(serde::de::Error::custom("a field twice"));
                }
                from.next_value::<Once>()?;
            }
            Ok(Once)
        }
    }
    serde_json::from_slice::<Once>(json).is_err()
}

/// One JSON text of a client's. The parser's message is left out: it may quote the text.
fn read(json: &[u8], place: &dyn std::fmt::Display) -> Result<Value, String> {
    let value = serde_json::from_slice(json).map_err(|_| format!("{place} isn't one JSON value in UTF-8"))?;
    if names_twice(json) {
        return Err(format!("{place}: it has a field twice"));
    }
    Ok(value)
}

/// The lines of a file that aren't blank, each with its place.
fn lines(bytes: &[u8]) -> impl Iterator<Item = (Place, &[u8])> {
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    let blank = |line: &[u8]| line.iter().all(u8::is_ascii_whitespace);
    bytes.split(|&b| b == b'\n').enumerate().filter(move |(_, l)| !blank(l)).map(|(i, line)| (Place::Line(i + 1), line))
}

/// The rows of a file, one JSON object a line; blank lines are skipped. A row with a field twice is
/// refused ([`names_twice`]).
pub fn check_lines(bytes: &[u8], stamps: Stamps) -> impl Iterator<Item = Result<Checked, String>> {
    lines(bytes).map(move |(place, line)| check(&read(line, &place)?, stamps, place))
}

/// The rows a person types or pipes, for a call's `rows`: a JSON list, or one row a line. They are
/// checked by the call; here, only that no field is there twice.
pub fn rows_of(text: &[u8]) -> Result<Vec<Value>, String> {
    if text.trim_ascii_start().starts_with(b"[") {
        return match read(text, &"the list of rows")? {
            Value::Array(rows) => Ok(rows),
            _ => Err("the rows are a JSON list".into()),
        };
    }
    lines(text).map(|(place, line)| read(line, &place)).collect()
}

/// The size of a call's `rows` and a fingerprint of them, to tell a repeated `batch` from a reused id.
pub fn measure(rows: &[Value]) -> (u64, u64) {
    #[derive(Default)]
    struct Digest(std::hash::DefaultHasher, u64);
    impl io::Write for Digest {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            self.0.write(b);
            self.1 += b.len() as u64;
            Ok(b.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut digest = Digest::default();
    // Writing a `Value` to memory doesn't fail.
    let _ = serde_json::to_writer(&mut digest, rows);
    (digest.1, digest.0.finish())
}

/// What a row does to the track's open spans.
#[derive(Clone, Debug, PartialEq)]
enum Link {
    None,
    Open(String),
    End(String),
}

impl Link {
    fn of(row: &ClientRow) -> Link {
        match (&row.id, row.kind.as_str()) {
            (Some(id), "end") => Link::End(id.clone()),
            (Some(id), _) if row.open => Link::Open(id.clone()),
            _ => Link::None,
        }
    }
}

fn line_of(row: &ClientRow) -> Result<Vec<u8>, String> {
    let line = encode(row).map_err(|_| "it can't be written as JSON".to_owned())?;
    if line.len() > MAX_ROW_BYTES {
        return Err(format!("it takes {} bytes, and a row has at most {MAX_ROW_BYTES}", line.len()));
    }
    Ok(line)
}

/// What a track holds, as far as the next row needs to know.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Ledger {
    /// The last row's time.
    last: Option<i64>,
    pub rows: u64,
    /// The file's length: every byte before it is final while the track is only appended to.
    pub bytes: u64,
    /// The spans and calls waiting for their `end`.
    open: std::collections::HashSet<String>,
}

/// Rows ready to be written, in order, and the track after them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Batch {
    pub lines: Vec<(i64, Vec<u8>)>,
    /// Rows written at another time than theirs.
    pub moved: u64,
    /// Rows left out: they are after the recording's end.
    pub skipped: u64,
    /// Rows whose wall time happened twice in the recording; the later one was taken.
    pub ambiguous: u64,
    /// Rows whose wall time the clock jumped over; the time of its next reading was taken.
    pub jumped: u64,
    /// Values taken out.
    pub redacted: u64,
    pub after: Ledger,
}

impl Ledger {
    /// Counts a row of `len` bytes at `t`, or says which limit or open span stops it.
    fn add(&mut self, t: i64, len: usize, link: Link) -> Result<(), String> {
        self.rows += 1;
        self.bytes += len as u64 + 1;
        if self.rows > MAX_TRACK_ROWS {
            return Err(format!("a track holds at most {MAX_TRACK_ROWS} rows"));
        }
        if self.bytes > MAX_TRACK_BYTES {
            return Err(format!("a track holds at most {} MiB", MAX_TRACK_BYTES >> 20));
        }
        self.last = Some(t);
        match link {
            Link::None => {}
            Link::Open(id) => {
                if self.open.len() >= MAX_OPEN {
                    return Err(format!("a track has at most {MAX_OPEN} spans and calls open at once"));
                }
                if !self.open.insert(id) {
                    return Err("its `id` is open already: close it with an `end` row first".into());
                }
            }
            Link::End(id) => {
                if !self.open.remove(&id) {
                    return Err("no open span or call of this track has its `id`".into());
                }
            }
        }
        Ok(())
    }

    /// Puts a live call's rows in order after the track's last at `now_ns` on the recording's
    /// clock. A row without a time is now. One ahead of now, or older than the last row, is written
    /// at that time with its own in `at`, within [`EARLY_NS`] and [`LATE_NS`]; beyond them it is
    /// refused. All rows or none: `self` isn't changed.
    pub fn place(&self, rows: Vec<Checked>, now_ns: i64) -> Result<Batch, String> {
        let mut timed: Vec<(i64, Checked)> = Vec::with_capacity(rows.len());
        for r in rows {
            let asked = r.time.map_or(now_ns, |t| i64::try_from(t).unwrap_or(i64::MAX));
            if asked.saturating_sub(now_ns) > EARLY_NS {
                return Err(format!("{}: its `t_ns` is after the recording's now ({now_ns})", r.place));
            }
            timed.push((asked, r));
        }
        timed.sort_by_key(|(t, _)| *t);
        let mut out = Batch { after: self.clone(), ..Batch::default() };
        for (asked, Checked { place, mut row, .. }) in timed {
            let mut t = asked.min(now_ns);
            if let Some(last) = out.after.last.filter(|&last| t < last) {
                if last - t > LATE_NS {
                    return Err(format!(
                        "{place}: its `t_ns` is more than {} s before the track's last row ({last}): send a span when it starts with \
                         `open: true`, or import the rows after the recording stopped",
                        LATE_NS / 1_000_000_000
                    ));
                }
                t = last;
            }
            row.t = t;
            row.at = (t != asked).then_some(asked);
            out.moved += u64::from(row.at.is_some());
            out.redacted += row.redacted.len() as u64;
            let link = Link::of(&row);
            let line = line_of(&row).and_then(|l| out.after.add(t, l.len(), link).map(|()| l)).map_err(|e| format!("{place}: {e}"))?;
            out.lines.push((t, line));
        }
        Ok(out)
    }
}

/// How well a row's time is known on the recording's clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fit {
    Sure,
    /// The wall clock was set back and passed it twice.
    Twice,
    /// The wall clock jumped over it.
    Jumped,
}

/// The recording's clock, for rows sent after it stopped.
#[derive(Clone, Debug)]
pub struct Timeline {
    pub map: ClockMap,
    pub origin_mono_ns: u64,
    /// Where the recording ends.
    pub end_ns: u64,
}

impl Timeline {
    /// A Unix time on the recording's clock: the later one when the wall clock passed it twice, and
    /// the next reading's when it jumped over it. A stamp is cut to its millisecond, so one taken in
    /// the recording's first may read as before it: that is its start.
    fn of_unix_ms(&self, ms: u64) -> Result<(u64, Fit), String> {
        const BEFORE: &str = "its `t_ms` is before the recording's start";
        let read = &self.map.snapshots;
        let first =
            read.iter().map(|s| s.unix_ns).min().ok_or(
                "the recording's clock is unknown (its manifest was rebuilt), so `clock: \"unix_ms\"` can't be placed: give `t_ns`",
            )?;
        let ns = ms.checked_mul(1_000_000).ok_or("its `t_ms` is too large")?;
        if ns < first {
            return if first - ns < 1_000_000 { Ok((0, Fit::Sure)) } else { Err(BEFORE.into()) };
        }
        // A reading holds until the next one. A time past that is one the wall clock jumped over, at the next's.
        let (mut held, mut jumped) = (Vec::new(), None);
        for (i, s) in read.iter().enumerate().filter(|(_, s)| s.unix_ns <= ns) {
            let mono = s.mono_ns.saturating_add(ns - s.unix_ns);
            match read.get(i + 1).filter(|next| next.mono_ns <= mono) {
                // How far the clock jumped, not how far into the jump this time is.
                Some(next) => {
                    jumped =
                        Some((next.mono_ns, next.unix_ns.saturating_sub(s.unix_ns).saturating_sub(next.mono_ns.saturating_sub(s.mono_ns))))
                }
                None => held.push(mono),
            }
        }
        // The last reading has no next one, but the recording has an end.
        let end = self.origin_mono_ns.saturating_add(self.end_ns);
        if held.iter().any(|&mono| mono <= end) {
            held.retain(|&mono| mono <= end);
        }
        // Closer than this is a clock being trimmed, not one that was set.
        let far = |ns: u64| ns > SLEW_NS as u64;
        let (mono, fit) = match (held.first(), held.last(), jumped) {
            (Some(&earlier), Some(&later), _) => (later, if far(later.saturating_sub(earlier)) { Fit::Twice } else { Fit::Sure }),
            (_, _, Some((next, by))) => (next, if far(by) { Fit::Jumped } else { Fit::Sure }),
            _ => return Err(BEFORE.into()),
        };
        Ok((mono.checked_sub(self.origin_mono_ns).ok_or(BEFORE)?, fit))
    }

    /// A row's time from the recording's start.
    fn place(&self, time: Option<u64>, stamps: Stamps) -> Result<(u64, Fit), String> {
        let time = time.ok_or_else(|| format!("it has no `{}`, which an import needs", stamps.fields().0))?;
        match stamps {
            Stamps::Recording => Ok((time, Fit::Sure)),
            Stamps::UnixMs => self.of_unix_ms(time),
        }
    }
}

/// A whole track's rows, sorted by time (rows of one time keep their order). One up to [`EARLY_NS`]
/// after the recording's end is written at the end with its own time in `at`, as a live one ahead
/// of now is; a later one is left out and counted.
pub fn arrange(rows: impl IntoIterator<Item = Result<Checked, String>>, stamps: Stamps, on: &Timeline) -> Result<Batch, String> {
    let end = i64::try_from(on.end_ns).unwrap_or(i64::MAX);
    let mut out = Batch::default();
    // By the row's own time: those put at the end keep their order.
    let mut ready: Vec<(i64, Place, Vec<u8>, Link)> = Vec::new();
    let mut bytes = 0u64;
    let mut opened: HashMap<String, (i64, bool)> = HashMap::new();
    for r in rows {
        let Checked { place, time, mut row } = r?;
        let named = |e: String| format!("{place}: {e}");
        let (asked, fit) = on.place(time, stamps).map_err(named)?;
        let twice = fit == Fit::Twice;
        let mut asked = i64::try_from(asked).unwrap_or(i64::MAX);
        let link = Link::of(&row);
        // A wall clock set back may put an end before its start: it is not before it for that.
        match &link {
            Link::Open(id) if stamps == Stamps::UnixMs => drop(opened.insert(id.clone(), (asked, twice))),
            Link::End(id) => {
                if let Some((start, start_twice)) = opened.remove(id)
                    && start > asked
                    && (start - asked <= SLEW_NS || twice || start_twice)
                {
                    asked = start;
                }
            }
            _ => {}
        }
        if asked.saturating_sub(end) > EARLY_NS {
            out.skipped += 1;
            continue;
        }
        row.t = asked.min(end);
        row.at = (row.t != asked).then_some(asked);
        out.moved += u64::from(row.at.is_some());
        out.ambiguous += u64::from(twice);
        out.jumped += u64::from(fit == Fit::Jumped);
        out.redacted += row.redacted.len() as u64;
        let line = line_of(&row).map_err(named)?;
        bytes += line.len() as u64 + 1;
        // Here too, so that a long input stops at the limit and not after it was all kept.
        if ready.len() as u64 >= MAX_TRACK_ROWS || bytes > MAX_TRACK_BYTES {
            return Err(format!("a track holds at most {MAX_TRACK_ROWS} rows and {} MiB", MAX_TRACK_BYTES >> 20));
        }
        ready.push((asked, place, line, link));
    }
    ready.sort_by_key(|(asked, ..)| *asked);
    for (asked, place, line, link) in ready {
        let t = asked.min(end);
        out.after.add(t, line.len(), link).map_err(|e| format!("{place}: {e}"))?;
        out.lines.push((t, line));
    }
    Ok(out)
}

/// The last [`MAX_BATCHES`] `batch` ids of a track with what each was answered, so a client that
/// lost the answer can send the rows again.
#[derive(Clone, Debug, Default)]
pub struct Batches(VecDeque<(String, u64, Value)>);

impl Batches {
    /// What `batch` was answered, or `None` when it is new. The same id with other rows is refused.
    pub fn seen(&self, batch: &str, fingerprint: u64) -> Result<Option<&Value>, String> {
        match self.0.iter().find(|(b, ..)| b == batch) {
            None => Ok(None),
            Some((_, print, answer)) if *print == fingerprint => Ok(Some(answer)),
            Some(_) => Err("this `batch` was used for other rows: give each call its own".into()),
        }
    }

    pub fn note(&mut self, batch: &str, fingerprint: u64, answer: Value) {
        if self.0.len() >= MAX_BATCHES {
            self.0.pop_front();
        }
        self.0.push_back((batch.to_owned(), fingerprint, answer));
    }
}

/// A row as a reader shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct Joined {
    /// The row, with what its `end` row said.
    pub row: ClientRow,
    /// The `end` row's `data`, where the row has `data` of its own.
    pub end_data: Option<Value>,
    /// When it was, by the client's own time.
    pub t: i64,
    /// Where a span or call with a length ends, at most the recording's end.
    pub end: Option<i64>,
    /// It was never closed, so it ends with the recording.
    pub unclosed: bool,
}

/// A track's rows, in file order, with every open span and call joined to its `end` row. An `end`
/// that closes nothing (its start is in a part that wasn't read) is left out.
pub fn join(rows: impl IntoIterator<Item = ClientRow>, end_ns: i64) -> Vec<Joined> {
    let mut out: Vec<Joined> = Vec::new();
    let mut open: HashMap<String, usize> = HashMap::new();
    for mut row in rows {
        let t = row.at.unwrap_or(row.t).max(0);
        if row.kind == "end" {
            let Some(started) = row.id.as_ref().and_then(|id| open.remove(id)).and_then(|i| out.get_mut(i)) else { continue };
            let end = t.max(started.t);
            (started.end, started.unclosed) = (Some(end), false);
            let into = &mut started.row;
            into.redacted.append(&mut row.redacted);
            (into.open, into.d_ns) = (false, Some(end - started.t));
            into.ok = row.ok.or(into.ok);
            into.result = row.result.take().or(into.result.take());
            into.error = row.error.take().or(into.error.take());
            if into.data.is_none() {
                into.data = row.data.take();
            } else {
                started.end_data = row.data.take();
            }
            continue;
        }
        let last = end_ns.max(t);
        let end = if row.open { Some(last) } else { row.d_ns.map(|d| t.saturating_add(d.max(0)).min(last)) };
        if let (true, Some(id)) = (row.open, &row.id) {
            open.insert(id.clone(), out.len());
        }
        out.push(Joined { t, end, unclosed: row.open, row, end_data: None });
    }
    out
}

/// Which of a track's `rows`, in file order, a cut to `[from, to)` keeps: those that overlap it by the
/// client's own time. An open span or call goes with its `end` row, both or neither, so that what is
/// left joins ([`join`]) as the whole track does.
pub fn overlapping(rows: &[Value], from: i64, to: i64) -> Vec<bool> {
    let overlaps = |t: i64, end: i64| super::events::overlaps(t, end, from, to);
    let mut keep = vec![false; rows.len()];
    let mut open: HashMap<&str, (usize, i64)> = HashMap::new();
    for (i, row) in rows.iter().enumerate() {
        let time = |key: &str| row.get(key).and_then(Value::as_i64);
        let Some(t) = time("at").or_else(|| time("t")) else { continue };
        let id = row.get("id").and_then(Value::as_str);
        if row["kind"] == "end" {
            match id.and_then(|id| open.remove(id)) {
                Some((start, began)) => (keep[start], keep[i]) = (overlaps(began, t.max(began)), overlaps(began, t.max(began))),
                None => keep[i] = overlaps(t, t),
            }
        } else if let (Some(id), Some(true)) = (id, row["open"].as_bool()) {
            open.insert(id, (i, t));
            // Until its end is found it has none.
            keep[i] = overlaps(t, i64::MAX);
        } else {
            keep[i] = overlaps(t, t.saturating_add(time("d").unwrap_or(0).max(0)));
        }
    }
    keep
}

#[cfg(test)]
mod tests;
