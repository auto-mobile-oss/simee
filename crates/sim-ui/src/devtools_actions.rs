//! The model behind the DevTools Actions panel (#3849, part of #3842): a bounded ring of every
//! action the desktop dispatched, with when it ran, how long it took and whether it changed
//! anything visible, and the pause gate that holds queued actions and steps them one at a time.
//! Pure: no window, no clock (callers pass the time) and no I/O, so the rules are tested
//! headlessly; `desktop/src/devtools/actions.rs` draws it and `devtools_store` carries the
//! snapshot to the API.
//!
//! - **The ring** ([`ActionLog`]) is bounded at [`CAPACITY`]: the oldest go and are counted in
//!   `dropped`. An entry keeps the action's name and a short summary, redacted as it enters
//!   (the same rules as the Console's ring), never the action itself.
//! - **Visible change** is a digest of the State panel's tree before and after the action
//!   ([`digest`]). It is measured only while the host is open (`changed` is `None` otherwise),
//!   so a closed host pays for a name and two clock reads per action and nothing more.
//! - **The gate** ([`Gate`]) holds what is queued while paused. [`Gate::step`] lets exactly one
//!   held item out, the oldest; [`Gate::resume`] lets all of them out in order.

use std::collections::VecDeque;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::devtools::{SNAPSHOT_VERSION, redact_text};
use sim_core::redact::{REDACTED, is_secret_key};

/// Actions the ring keeps: the oldest go first.
pub const CAPACITY: usize = 500;

/// The longest summary kept, in characters.
pub const MAX_SUMMARY: usize = 160;

/// Items a [`Gate`] holds at most. A queue that refills each poll (a pane asking to load again
/// until it does) would otherwise grow without bound while paused; what comes after the bound is
/// dropped and counted in [`Gate::overflowed`].
pub const MAX_HELD: usize = 500;

/// Entries a snapshot carries at most.
pub const MAX_ENTRIES: usize = 500;

/// One dispatched action.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionEntry {
    pub seq: u64,
    /// When it started, in milliseconds since the Unix epoch.
    pub at_ms: u64,
    /// Its variant's name: `Select`, `Boot`, `TogglePane`.
    pub name: String,
    /// The action as text, redacted and cut to [`MAX_SUMMARY`].
    pub summary: String,
    /// How long it took, in microseconds.
    pub duration_us: u64,
    /// Whether it changed anything the State panel shows; `None` when the host was closed and
    /// nothing was measured.
    pub changed: Option<bool>,
    /// It was held by a pause and let out by Step.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stepped: bool,
}

/// The ring of dispatched actions and the gate's state, as the API reads it.
#[derive(Clone, Debug)]
pub struct ActionLog {
    capacity: usize,
    entries: VecDeque<ActionEntry>,
    next_seq: u64,
    dropped: u64,
    paused: bool,
    held: Vec<String>,
    overflowed: u64,
}

impl Default for ActionLog {
    fn default() -> Self {
        ActionLog::new(CAPACITY)
    }
}

impl ActionLog {
    pub fn new(capacity: usize) -> ActionLog {
        ActionLog {
            capacity: capacity.max(1),
            entries: VecDeque::new(),
            next_seq: 0,
            dropped: 0,
            paused: false,
            held: Vec::new(),
            overflowed: 0,
        }
    }

    /// Keeps one action: `debug` is its `Debug` text, from which the name and the redacted
    /// summary come. Returns its sequence number.
    pub fn record(&mut self, at_ms: u64, debug: &str, duration_us: u64, changed: Option<bool>, stepped: bool) -> u64 {
        let entry =
            ActionEntry { seq: self.next_seq, at_ms, name: action_name(debug), summary: summarize(debug), duration_us, changed, stepped };
        self.next_seq += 1;
        if self.entries.len() == self.capacity {
            self.entries.pop_front();
            self.dropped += 1;
        }
        self.entries.push_back(entry);
        self.next_seq - 1
    }

    /// Says what the gate holds: whether it is paused, the held actions, oldest first, as their
    /// `Debug` text (summarized here), and how many were dropped past [`MAX_HELD`].
    pub fn set_gate(&mut self, paused: bool, held: &[String], overflowed: u64) {
        self.paused = paused;
        self.overflowed = overflowed;
        self.held = held.iter().map(|d| summarize(d)).collect();
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn dropped(&self) -> u64 {
        self.dropped
    }

    /// The sequence number the next action gets: the count of every action ever recorded.
    pub fn next_seq(&self) -> u64 {
        self.next_seq
    }

    pub fn is_paused(&self) -> bool {
        self.paused
    }

    pub fn held(&self) -> &[String] {
        &self.held
    }

    /// The kept actions, oldest first.
    pub fn iter(&self) -> impl DoubleEndedIterator<Item = &ActionEntry> {
        self.entries.iter()
    }

    /// The panel's JSON: the ring's counters, the gate, and the newest `limit` entries (at most
    /// [`MAX_ENTRIES`]), oldest first.
    pub fn snapshot(&self, limit: usize) -> Value {
        let limit = limit.clamp(1, MAX_ENTRIES);
        let from = self.entries.len().saturating_sub(limit);
        let entries: Vec<&ActionEntry> = self.entries.iter().skip(from).collect();
        let measured = self.entries.iter().filter(|e| e.changed.is_some()).count();
        let idle = self.entries.iter().filter(|e| e.changed == Some(false)).count();
        json!({
            "panel": "actions",
            "version": SNAPSHOT_VERSION,
            "ring": {"capacity": self.capacity, "len": self.entries.len(), "dropped": self.dropped, "next_seq": self.next_seq},
            "gate": {"paused": self.paused, "held": self.held, "overflowed": self.overflowed},
            "measured": measured,
            "unchanged": idle,
            "actions": entries,
        })
    }
}

/// The variant name in an action's `Debug` text: `Select("A1")` is `Select`.
pub fn action_name(debug: &str) -> String {
    debug.chars().take_while(|c| c.is_alphanumeric() || *c == '_' || *c == ':').collect()
}

/// An action's `Debug` text, redacted and cut to [`MAX_SUMMARY`] characters.
pub fn summarize(debug: &str) -> String {
    let text = redact_text(debug);
    if text.chars().count() <= MAX_SUMMARY {
        return text;
    }
    let cut: String = text.chars().take(MAX_SUMMARY).collect();
    format!("{cut}…")
}

/// `value` with credential-shaped keys' values masked and secrets in every string masked
/// ([`redact_text`]), for the State panel's tree: nothing it shows can carry one.
pub fn redact_tree(value: &Value) -> Value {
    match value {
        Value::String(s) => Value::String(redact_text(s)),
        Value::Array(items) => Value::Array(items.iter().map(redact_tree).collect()),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, v)| (k.clone(), if is_secret_key(k) { Value::String(REDACTED.to_owned()) } else { redact_tree(v) }))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// A digest of a JSON value (FNV-1a over its text): equal state gives an equal digest, so a
/// different one means something the tree shows changed.
pub fn digest(value: &Value) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in value.to_string().bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// Holds what is queued while paused. Generic over the queued item so the rules stay testable
/// without the desktop's types.
#[derive(Clone, Debug)]
pub struct Gate<T> {
    paused: bool,
    held: VecDeque<T>,
    steps: usize,
    overflowed: u64,
}

impl<T> Default for Gate<T> {
    fn default() -> Self {
        Gate { paused: false, held: VecDeque::new(), steps: 0, overflowed: 0 }
    }
}

impl<T> Gate<T> {
    pub fn is_paused(&self) -> bool {
        self.paused
    }

    /// The held items, oldest first.
    pub fn held(&self) -> impl ExactSizeIterator<Item = &T> {
        self.held.iter()
    }

    /// Items dropped because [`MAX_HELD`] were already held.
    pub fn overflowed(&self) -> u64 {
        self.overflowed
    }

    pub fn held_len(&self) -> usize {
        self.held.len()
    }

    /// Holds new items from now on.
    pub fn pause(&mut self) {
        self.paused = true;
    }

    /// Lets everything held out, in order, at the next [`Gate::admit`].
    pub fn resume(&mut self) {
        self.paused = false;
        self.steps = 0;
    }

    /// While paused, lets the oldest held item out at the next [`Gate::admit`]. Asks for no more
    /// steps than there are held items, so a press with nothing held does nothing.
    pub fn step(&mut self) -> bool {
        if self.paused && self.held.len() > self.steps {
            self.steps += 1;
            return true;
        }
        false
    }

    /// Takes what was queued since the last call and returns what may run now: everything held
    /// and queued when not paused, and when paused only the stepped items, oldest first.
    /// Returns each item with whether Step let it out.
    pub fn admit(&mut self, queued: impl IntoIterator<Item = T>) -> Vec<(T, bool)> {
        for item in queued {
            if self.paused && self.held.len() >= MAX_HELD {
                self.overflowed += 1;
            } else {
                self.held.push_back(item);
            }
        }
        if !self.paused {
            self.steps = 0;
            return self.held.drain(..).map(|t| (t, false)).collect();
        }
        let n = std::mem::take(&mut self.steps).min(self.held.len());
        self.held.drain(..n).map(|t| (t, true)).collect()
    }
}

#[cfg(test)]
mod tests;
