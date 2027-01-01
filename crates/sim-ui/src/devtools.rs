//! The model behind the desktop's DevTools host (#3862, part of #3842): simee's own event ring,
//! the Console's filters and its closed command language, and the JSON `snapshot` a panel serves.
//! Pure: no window, no clock (callers pass the time) and no I/O, so every rule here is tested
//! headlessly; `desktop/src/devtools.rs` draws it and `devtools_store` carries it to the API.
//!
//! - **The ring** ([`Ring`]) is bounded: at [`CAPACITY`] events the oldest go and are counted in
//!   `dropped`. It fills from launch whether or not a host is open, so the Console shows what
//!   happened before it opened.
//! - **Redaction happens as an event enters** ([`Ring::push`]): a credential-shaped field's value
//!   is replaced, and secrets in the message and in field values are masked ([`redact_text`]:
//!   `redact::scrub_string`'s rules plus token shapes: well-known prefixes, JWTs and long mixed
//!   runs). Nothing stores the original, so no view, snapshot or export can show it.
//! - **The Console** ([`Console`]) is a [`Filter`] (levels, target, a find box that is plain text
//!   or a regex) over the ring, a pause and a clear mark. Its commands ([`Command`]) are a small
//!   closed language: nothing is evaluated.

use std::collections::VecDeque;
use std::sync::OnceLock;

use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use sim_core::redact::{REDACTED, is_secret_key, scrub_string};

/// Events the ring keeps: the oldest go first.
pub const CAPACITY: usize = 5_000;

/// The longest message kept, in bytes (cut at a character boundary). With the fields below, one
/// event holds at most about 13 KB of text, so a full ring is bounded near 65 MB.
pub const MAX_MESSAGE: usize = 4_096;

/// Fields kept per event, and the longest value of one, in bytes.
pub const MAX_FIELDS: usize = 16;
pub const MAX_FIELD_VALUE: usize = 512;

/// The longest find pattern the Console compiles, and the compiled program's size limit.
pub const MAX_PATTERN: usize = 256;
const REGEX_SIZE_LIMIT: usize = 1 << 20;

/// The version of a panel's snapshot shape.
pub const SNAPSHOT_VERSION: u32 = 1;

/// Events a snapshot or an export carries at most.
pub const MAX_EVENTS: usize = 1_000;

// ----- levels, events and the ring --------------------------------------------------------------

/// An event's severity, the `tracing` crate's five.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Trace,
    Debug,
    Info,
    Warn,
    Error,
}

impl Level {
    /// Every level, quietest first.
    pub const ALL: [Level; 5] = [Level::Trace, Level::Debug, Level::Info, Level::Warn, Level::Error];

    pub fn name(self) -> &'static str {
        match self {
            Level::Trace => "trace",
            Level::Debug => "debug",
            Level::Info => "info",
            Level::Warn => "warn",
            Level::Error => "error",
        }
    }

    /// A level by name (any case; `warning` too).
    pub fn parse(word: &str) -> Option<Level> {
        let word = word.trim().to_ascii_lowercase();
        Level::ALL.into_iter().find(|l| l.name() == word).or((word == "warning").then_some(Level::Warn))
    }

    fn bit(self) -> u8 {
        1 << (self as u8)
    }

    /// The level of a line the desktop printed to stderr, which carried none: what it says.
    pub fn infer(line: &str) -> Level {
        let lower = line.to_ascii_lowercase();
        let has = |words: &[&str]| words.iter().any(|w| lower.contains(w));
        if has(&["error", "failed", "cannot", "can't", "couldn't", "could not", "panic", "refused"]) {
            Level::Error
        } else if has(&["warn", "unavailable", "ignoring", "ignored", "falling back", "fell back", "unsupported", "no such"]) {
            Level::Warn
        } else {
            Level::Info
        }
    }
}

/// One `name=value` of an event.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Field {
    pub name: String,
    pub value: String,
}

/// One thing simee logged: when (milliseconds since the Unix epoch), how bad, from where, what it
/// said and its fields. Always already redacted.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Event {
    pub seq: u64,
    pub at_ms: u64,
    pub level: Level,
    pub target: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<Field>,
}

impl Event {
    /// The event as one text line: `info target: message name=value`.
    pub fn line(&self) -> String {
        let mut out = format!("{:<5} {}: {}", self.level.name(), self.target, self.message);
        for f in &self.fields {
            out.push_str(&format!(" {}={}", f.name, f.value));
        }
        out
    }
}

/// The bounded event ring.
#[derive(Clone, Debug)]
pub struct Ring {
    capacity: usize,
    events: VecDeque<Event>,
    next_seq: u64,
    dropped: u64,
}

impl Default for Ring {
    fn default() -> Self {
        Ring::new(CAPACITY)
    }
}

impl Ring {
    pub fn new(capacity: usize) -> Ring {
        Ring { capacity: capacity.max(1), events: VecDeque::new(), next_seq: 0, dropped: 0 }
    }

    /// Redacts an event and keeps it, dropping the oldest at capacity; returns its sequence
    /// number. Over-long messages and values are cut ([`MAX_MESSAGE`], [`MAX_FIELD_VALUE`]) and
    /// fields past [`MAX_FIELDS`] are left out.
    pub fn push(&mut self, at_ms: u64, level: Level, target: &str, message: &str, fields: &[(&str, &str)]) -> u64 {
        let fields = fields
            .iter()
            .take(MAX_FIELDS)
            .map(|(name, value)| Field {
                name: clip_bytes(name, 64),
                value: if is_secret_key(name) { REDACTED.to_owned() } else { clip_bytes(&redact_text(value), MAX_FIELD_VALUE) },
            })
            .collect();
        let event = Event {
            seq: self.next_seq,
            at_ms,
            level,
            target: clip_bytes(target, 128),
            message: clip_bytes(&redact_text(message), MAX_MESSAGE),
            fields,
        };
        self.next_seq += 1;
        if self.events.len() == self.capacity {
            self.events.pop_front();
            self.dropped += 1;
        }
        self.events.push_back(event);
        self.next_seq - 1
    }

    pub fn len(&self) -> usize {
        self.events.len()
    }

    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// Events pushed out by the bound so far.
    pub fn dropped(&self) -> u64 {
        self.dropped
    }

    /// The sequence number the next event gets (the count of every event ever pushed).
    pub fn next_seq(&self) -> u64 {
        self.next_seq
    }

    /// The kept events, oldest first.
    pub fn iter(&self) -> impl DoubleEndedIterator<Item = &Event> {
        self.events.iter()
    }
}

/// `text` cut to at most `max` bytes at a character boundary, saying how long it was.
fn clip_bytes(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_owned();
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…[{} bytes]", &text[..end], text.len())
}

// ----- redaction --------------------------------------------------------------------------------

/// Runs of letters, digits and `_` this long that mix both are token-shaped; a UUID (its dashes
/// break it up) and an ordinary word are not.
const TOKEN_RUN: usize = 32;

fn named_tokens() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(concat!(
            r"gh[pousr]_[A-Za-z0-9]{16,}|github_pat_[A-Za-z0-9_]{20,}|sk-[A-Za-z0-9_-]{16,}|xox[abprs]-[A-Za-z0-9-]{10,}",
            r"|AKIA[0-9A-Z]{16}|eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{4,}\.[A-Za-z0-9_-]*",
        ))
        .expect("named token shapes compile")
    })
}

fn long_runs() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(&format!("[A-Za-z0-9_]{{{TOKEN_RUN},}}")).expect("long runs compile"))
}

/// `text` with secrets masked: [`scrub_string`]'s (`password=...`, `Bearer ...`, a URL's user and
/// password) and token shapes (`ghp_...`, `sk-...`, `xoxb-...`, AWS key ids, JWTs, and any run of
/// 32 or more letters, digits and underscores that has both a letter and a digit).
pub fn redact_text(text: &str) -> String {
    let scrubbed = scrub_string(text);
    let named = named_tokens().replace_all(&scrubbed, REDACTED);
    long_runs()
        .replace_all(&named, |m: &regex::Captures<'_>| {
            let run = &m[0];
            // All letters or all digits is a word or a number, not a token.
            let mixed = run.bytes().any(|b| b.is_ascii_digit()) && run.bytes().any(|b| b.is_ascii_alphabetic());
            // A run of only lowercase hex is a digest (SHA-256, blake3 in a cache path), which logs
            // legitimately carry. The trade-off: a token that happens to be lowercase hex passes.
            let digest = run.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
            if mixed && !digest { REDACTED.to_owned() } else { run.to_owned() }
        })
        .into_owned()
}

// ----- the Console's filter ---------------------------------------------------------------------

/// Which events the Console shows: levels, a target and a find box.
#[derive(Clone, Debug)]
pub struct Filter {
    levels: u8,
    /// Targets to show, comma separated: an event shows when its target contains one of them
    /// (any case). Empty shows every target.
    pub target: String,
    find: String,
    regex: bool,
    case: bool,
    compiled: Option<Regex>,
    error: Option<String>,
}

impl Default for Filter {
    fn default() -> Self {
        Filter {
            levels: Level::ALL.iter().fold(0, |m, l| m | l.bit()),
            target: String::new(),
            find: String::new(),
            regex: false,
            case: false,
            compiled: None,
            error: None,
        }
    }
}

impl Filter {
    pub fn shows_level(&self, level: Level) -> bool {
        self.levels & level.bit() != 0
    }

    pub fn set_level(&mut self, level: Level, on: bool) {
        if on {
            self.levels |= level.bit();
        } else {
            self.levels &= !level.bit();
        }
    }

    /// Shows `level` and everything worse, hides the rest.
    pub fn set_min_level(&mut self, level: Level) {
        for l in Level::ALL {
            self.set_level(l, l >= level);
        }
    }

    pub fn levels(&self) -> Vec<Level> {
        Level::ALL.into_iter().filter(|l| self.shows_level(*l)).collect()
    }

    pub fn find(&self) -> &str {
        &self.find
    }

    pub fn is_regex(&self) -> bool {
        self.regex
    }

    pub fn is_case_sensitive(&self) -> bool {
        self.case
    }

    /// Why the find box isn't a pattern, while it isn't. A find that fails matches everything, so
    /// a half-typed pattern doesn't empty the view.
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// Sets the find box: plain text, or with `regex` a pattern (at most [`MAX_PATTERN`] long, and
    /// of bounded size); `case` makes it case sensitive. Empty clears it.
    pub fn set_find(&mut self, find: &str, regex: bool, case: bool) {
        self.find = find.to_owned();
        self.regex = regex;
        self.case = case;
        self.compiled = None;
        self.error = None;
        if find.is_empty() {
            return;
        }
        if find.chars().count() > MAX_PATTERN {
            self.error = Some(format!("a find is at most {MAX_PATTERN} characters"));
            return;
        }
        let pattern = if regex { find.to_owned() } else { regex::escape(find) };
        match RegexBuilder::new(&pattern).case_insensitive(!case).size_limit(REGEX_SIZE_LIMIT).build() {
            Ok(re) => self.compiled = Some(re),
            Err(e) => self.error = Some(first_line(&e.to_string())),
        }
    }

    /// Whether `event` shows.
    pub fn matches(&self, event: &Event) -> bool {
        if !self.shows_level(event.level) {
            return false;
        }
        if !self.target.trim().is_empty() {
            let target = event.target.to_ascii_lowercase();
            let any = self.target.split(',').map(|t| t.trim().to_ascii_lowercase()).filter(|t| !t.is_empty()).any(|t| target.contains(&t));
            if !any {
                return false;
            }
        }
        match &self.compiled {
            Some(re) => re.is_match(&event.message) || event.fields.iter().any(|f| re.is_match(&format!("{}={}", f.name, f.value))),
            None => true,
        }
    }

    /// The filter as a snapshot carries it.
    pub fn to_json(&self) -> Value {
        json!({
            "levels": self.levels().iter().map(|l| l.name()).collect::<Vec<_>>(),
            "target": self.target,
            "find": self.find,
            "regex": self.regex,
            "case_sensitive": self.case,
            "error": self.error,
        })
    }
}

fn first_line(s: &str) -> String {
    s.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or(s).trim().trim_start_matches("error:").trim().to_owned()
}

// ----- commands ---------------------------------------------------------------------------------

/// One command of the Console's closed language. Nothing in it evaluates anything: a command
/// changes the filter, the pause or the clear mark, or asks for text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    Help,
    Clear,
    Reset,
    /// Show this level and worse.
    Level(Level),
    Show(Level),
    Hide(Level),
    /// Targets to show; `None` shows all.
    Target(Option<String>),
    /// A find: plain text or a regex; `None` clears it.
    Find {
        text: Option<String>,
        regex: bool,
    },
    Case(bool),
    Pause,
    Resume,
    Export,
}

/// What the commands are, for `help` and for a mistyped one.
pub const COMMANDS: &[(&str, &str)] = &[
    ("help", "list the commands"),
    ("clear", "hide what is shown now (the ring keeps it)"),
    ("reset", "show every level and target, no find, unpaused"),
    ("level <trace|debug|info|warn|error>", "show this level and worse"),
    ("show <level>", "show one more level"),
    ("hide <level>", "hide one level"),
    ("target <text[,text]>|off", "only targets containing the text"),
    ("find <text>|off", "only events containing the text"),
    ("regex <pattern>", "only events matching the pattern"),
    ("case on|off", "make find and regex case sensitive"),
    ("pause", "stop adding new events to the view"),
    ("resume", "follow new events again"),
    ("export", "the shown events as JSON lines"),
];

impl Command {
    /// Reads one command line. An unknown or malformed one is an `Err` saying what is accepted.
    pub fn parse(line: &str) -> Result<Command, String> {
        let line = line.trim();
        let (word, rest) = line.split_once(char::is_whitespace).map_or((line, ""), |(w, r)| (w, r.trim()));
        let level =
            |what: &str| Level::parse(rest).ok_or_else(|| format!("{what}: `{rest}` is not a level (trace, debug, info, warn, error)"));
        let no_args = |c: Command| if rest.is_empty() { Ok(c) } else { Err(format!("{word} takes no arguments")) };
        match word.to_ascii_lowercase().as_str() {
            "help" | "?" => no_args(Command::Help),
            "clear" => no_args(Command::Clear),
            "reset" => no_args(Command::Reset),
            "pause" => no_args(Command::Pause),
            "resume" => no_args(Command::Resume),
            "export" => no_args(Command::Export),
            "level" => level("level").map(Command::Level),
            "show" => level("show").map(Command::Show),
            "hide" => level("hide").map(Command::Hide),
            "target" if rest.is_empty() => Err("target: give a text, or `off`".to_owned()),
            "target" => Ok(Command::Target((!rest.eq_ignore_ascii_case("off")).then(|| rest.to_owned()))),
            "find" | "regex" if rest.is_empty() => {
                Err(format!("{word}: give a {}, or `off`", if word == "find" { "text" } else { "pattern" }))
            }
            "find" | "regex" => {
                Ok(Command::Find { text: (!rest.eq_ignore_ascii_case("off")).then(|| rest.to_owned()), regex: word == "regex" })
            }
            "case" => match rest.to_ascii_lowercase().as_str() {
                "on" => Ok(Command::Case(true)),
                "off" => Ok(Command::Case(false)),
                _ => Err("case: say `on` or `off`".to_owned()),
            },
            "" => Err("type a command: `help` lists them".to_owned()),
            other => Err(format!(
                "unknown command `{other}`: {}",
                COMMANDS.iter().map(|(c, _)| c.split(' ').next().unwrap_or(c)).collect::<Vec<_>>().join(", ")
            )),
        }
    }
}

/// What running a command gave.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Done; a line to show the person.
    Done(String),
    /// The text of an `export`.
    Text(String),
}

// ----- the Console ------------------------------------------------------------------------------

/// The Console's view of the ring: a filter, a pause and a clear mark.
#[derive(Clone, Debug, Default)]
pub struct Console {
    pub filter: Filter,
    /// While paused, the sequence number the view stops before.
    paused_at: Option<u64>,
    /// Events before this sequence number are hidden by `clear`.
    cleared_before: u64,
}

impl Console {
    pub fn is_paused(&self) -> bool {
        self.paused_at.is_some()
    }

    /// The events that show, oldest first.
    pub fn visible<'a>(&self, ring: &'a Ring) -> Vec<&'a Event> {
        let end = self.paused_at.unwrap_or(u64::MAX);
        ring.iter().filter(|e| e.seq >= self.cleared_before && e.seq < end && self.filter.matches(e)).collect()
    }

    /// Hides everything pushed so far.
    pub fn clear(&mut self, ring: &Ring) {
        self.cleared_before = ring.next_seq();
    }

    pub fn pause(&mut self, ring: &Ring) {
        self.paused_at.get_or_insert(ring.next_seq());
    }

    pub fn resume(&mut self) {
        self.paused_at = None;
    }

    /// The shown events as JSON lines, the newest [`MAX_EVENTS`] at most. They were redacted as
    /// they entered the ring, so the text holds no secret.
    pub fn export(&self, ring: &Ring) -> String {
        let shown = self.visible(ring);
        let from = shown.len().saturating_sub(MAX_EVENTS);
        shown[from..].iter().filter_map(|e| serde_json::to_string(e).ok()).collect::<Vec<_>>().join("\n")
    }

    /// Runs a command line.
    pub fn run(&mut self, line: &str, ring: &Ring) -> Result<Outcome, String> {
        let done = |s: &str| Ok(Outcome::Done(s.to_owned()));
        match Command::parse(line)? {
            Command::Help => Ok(Outcome::Done(COMMANDS.iter().map(|(c, what)| format!("{c}: {what}")).collect::<Vec<_>>().join("\n"))),
            Command::Clear => {
                self.clear(ring);
                done("cleared")
            }
            Command::Reset => {
                *self = Console { cleared_before: self.cleared_before, ..Console::default() };
                done("filters reset")
            }
            Command::Level(l) => {
                self.filter.set_min_level(l);
                Ok(Outcome::Done(format!("showing {} and worse", l.name())))
            }
            Command::Show(l) => {
                self.filter.set_level(l, true);
                Ok(Outcome::Done(format!("showing {}", l.name())))
            }
            Command::Hide(l) => {
                self.filter.set_level(l, false);
                Ok(Outcome::Done(format!("hiding {}", l.name())))
            }
            Command::Target(t) => {
                let msg = t.as_deref().map_or("showing every target".to_owned(), |t| format!("only targets containing `{t}`"));
                self.filter.target = t.unwrap_or_default();
                Ok(Outcome::Done(msg))
            }
            Command::Find { text, regex } => {
                let case = self.filter.is_case_sensitive();
                self.filter.set_find(text.as_deref().unwrap_or(""), regex, case);
                match self.filter.error() {
                    Some(e) => Err(format!("not a pattern: {e}")),
                    None => Ok(Outcome::Done(text.map_or("find cleared".to_owned(), |t| format!("finding `{t}`")))),
                }
            }
            Command::Case(on) => {
                let (find, regex) = (self.filter.find().to_owned(), self.filter.is_regex());
                self.filter.set_find(&find, regex, on);
                Ok(Outcome::Done(format!("case {}", if on { "sensitive" } else { "insensitive" })))
            }
            Command::Pause => {
                self.pause(ring);
                done("paused")
            }
            Command::Resume => {
                self.resume();
                done("following")
            }
            Command::Export => Ok(Outcome::Text(self.export(ring))),
        }
    }

    /// The Console's snapshot: the ring's counters, the filter and the newest `limit` (at most
    /// [`MAX_EVENTS`]) shown events.
    pub fn snapshot(&self, ring: &Ring, limit: usize) -> Value {
        let shown = self.visible(ring);
        let from = shown.len().saturating_sub(limit.clamp(1, MAX_EVENTS));
        json!({
            "panel": "console",
            "version": SNAPSHOT_VERSION,
            "ring": {"capacity": ring.capacity(), "len": ring.len(), "dropped": ring.dropped(), "next_seq": ring.next_seq()},
            "paused": self.is_paused(),
            "filter": self.filter.to_json(),
            "shown": shown.len(),
            "events": &shown[from..],
        })
    }
}

// ----- the host's registry and settings ---------------------------------------------------------

/// What a panel is called to people and to the API.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PanelInfo {
    pub id: &'static str,
    pub name: &'static str,
    pub summary: &'static str,
}

/// The panels the host registers, in tab order. A panel adds its row here, its view and its
/// snapshot to `desktop/src/devtools.rs`'s registry.
pub const PANELS: &[PanelInfo] = &[
    PanelInfo {
        id: "console",
        name: "Console",
        summary: "simee's own log: the event ring from launch, filters and a small command language",
    },
    PanelInfo {
        id: "state",
        name: "State",
        summary: "a read-only tree of the desktop's state: selection, panes, settings and the device on stage",
    },
    PanelInfo {
        id: "actions",
        name: "Actions",
        summary: "every dispatched action with when it ran, how long it took and whether it changed anything visible; pause and step",
    },
    PanelInfo {
        id: "elements",
        name: "Elements",
        summary: "simee's own element tree with inspect mode: the selected element's box and styles with their theme tokens",
    },
];

/// Where the host docks in the window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Dock {
    #[default]
    Bottom,
    Right,
    Left,
}

impl Dock {
    pub const ALL: [Dock; 3] = [Dock::Bottom, Dock::Right, Dock::Left];

    pub fn name(self) -> &'static str {
        match self {
            Dock::Bottom => "bottom",
            Dock::Right => "right",
            Dock::Left => "left",
        }
    }
}

/// The host's size in points along its dock's axis (height at the bottom, width at a side),
/// kept inside what a window can take.
pub fn clamp_size(size: f32, dock: Dock) -> f32 {
    let (min, max, default) = match dock {
        Dock::Bottom => (120.0, 700.0, 260.0),
        Dock::Right | Dock::Left => (240.0, 900.0, 420.0),
    };
    if size.is_finite() && size > 0.0 { size.clamp(min, max) } else { default }
}

#[cfg(test)]
mod tests;
