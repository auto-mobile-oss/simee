//! Waiting for a settled tree after an action, and judging a tap that changed nothing (#4465): the
//! pure half of `wait_settled` and `retry_if_no_change`, ported from AutoMobile's server
//! (`SettleObserve.ts`, `androidGhostTapRetry.ts`). The method wrappers in `sim-api`'s
//! `act_around.rs` read frames and send the gestures; this module decides.
//!
//! - A [`Snapshot`] is one observe frame reduced to what settling compares: per node a shape hash
//!   (role, bounds, flags, actions, native fields) and a text hash (label, value, hint, `text` and
//!   `desc`), over the windows of the app, not the status bar (its clock, battery and signal change
//!   on their own).
//! - [`wait`] reads until [`Options::stable_reads`] consecutive snapshots hold still (150 ms apart
//!   by default) or [`Options::timeout_ms`] passes. A node whose text changed in two of the last
//!   three comparisons (a clock, a typing indicator) is masked for the rest of the wait, so a
//!   screen with one ticking node settles once everything else does, as AutoMobile's
//!   `VolatileTextTracker` does. A different screen (another set of windows) starts the count over.
//! - [`judge`] says whether a tap changed the screen: the fingerprint before against the one after
//!   (text included, status bar left out). [`RETRY_AFTER_MS`] and [`PRE_RETRY_DELAY_MS`] are
//!   AutoMobile's waits before judging and before the one retry.
//!
//! Reading and sleeping are closures, so the whole wait runs in a test with a fake clock.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};

use crate::a11y::wire::{Node, ObserveFrame};

/// AutoMobile's `DEFAULT_SETTLE_TIMEOUT_MS`.
pub const DEFAULT_TIMEOUT_MS: u64 = 2500;
/// AutoMobile's `DEFAULT_SETTLE_POLL_MS`.
pub const DEFAULT_POLL_MS: u64 = 150;
/// AutoMobile's `DEFAULT_SETTLE_STABLE_READS`.
pub const DEFAULT_STABLE_READS: u32 = 2;
/// The pause before the first read, for the action's first change to reach the tree: AutoMobile's
/// CtrlProxy waits up to 200 ms for the first accessibility event the same way
/// (`NodeActionController.kt`). Without it a tree that hasn't started to change yet reads as settled.
pub const DEFAULT_LEAD_MS: u64 = 200;
/// The most a caller may ask a wait to run.
pub const MAX_TIMEOUT_MS: u64 = 60_000;
/// Wait before judging whether a tap changed the screen (`POST_TAP_SETTLE_MS`): activity
/// transitions can take a second or two.
pub const RETRY_AFTER_MS: u64 = 300;
/// Let the gesture queue drain before the one permitted retry (`PRE_RETRY_DELAY_MS`).
pub const PRE_RETRY_DELAY_MS: u64 = 100;
/// Nodes named in `unsettled_by` when a wait ran out of time.
const UNSETTLED_NAMED: usize = 5;

/// How a wait runs. Absent fields take AutoMobile's values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Options {
    pub timeout_ms: u64,
    pub poll_ms: u64,
    pub stable_reads: u32,
    /// Pause before the first read, at most `timeout_ms`.
    pub lead_ms: u64,
}

impl Default for Options {
    fn default() -> Self {
        Options { timeout_ms: DEFAULT_TIMEOUT_MS, poll_ms: DEFAULT_POLL_MS, stable_reads: DEFAULT_STABLE_READS, lead_ms: DEFAULT_LEAD_MS }
    }
}

impl Options {
    /// `wait_settled`'s value: `true` (the defaults), `false` (no wait: `None`), or an object
    /// `{timeout_ms?, poll_ms?, stable_reads?}`. A call that leaves it out gets `when_absent`.
    pub fn parse(value: Option<&Value>, when_absent: bool) -> Result<Option<Options>, String> {
        let bad = || "`wait_settled` is true, false or {timeout_ms?, poll_ms?, stable_reads?, lead_ms?}".to_owned();
        match value {
            None | Some(Value::Null) => Ok(when_absent.then(Options::default)),
            Some(Value::Bool(on)) => Ok(on.then(Options::default)),
            Some(Value::Object(o)) => {
                let mut options = Options::default();
                for (key, v) in o {
                    let n = v.as_u64().ok_or_else(|| format!("`wait_settled.{key}` is a whole number, not {v}"))?;
                    match key.as_str() {
                        "timeout_ms" if (1..=MAX_TIMEOUT_MS).contains(&n) => options.timeout_ms = n,
                        "timeout_ms" => return Err(format!("`wait_settled.timeout_ms` is 1 to {MAX_TIMEOUT_MS}, not {n}")),
                        "poll_ms" if n >= 1 => options.poll_ms = n,
                        "poll_ms" => return Err("`wait_settled.poll_ms` is at least 1".into()),
                        "lead_ms" if n <= 5000 => options.lead_ms = n,
                        "lead_ms" => return Err(format!("`wait_settled.lead_ms` is 0 to 5000, not {n}")),
                        "stable_reads" if (1..=20).contains(&n) => options.stable_reads = n as u32,
                        "stable_reads" => return Err(format!("`wait_settled.stable_reads` is 1 to 20, not {n}")),
                        other => return Err(format!("`wait_settled.{other}` isn't a setting; {}", bad())),
                    }
                }
                Ok(Some(options))
            }
            Some(_) => Err(bad()),
        }
    }
}

/// FNV-1a 64 over bytes: cheap and the same on every host.
fn fnv(parts: &[&[u8]]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for part in parts {
        for b in *part {
            h ^= u64::from(*b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        // A separator no part contains, so ["ab", "c"] and ["a", "bc"] differ.
        h ^= 0xff;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// A node's identity in a snapshot: its window and key.
type Id = (i64, String);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Sig {
    shape: u64,
    text: u64,
}

/// One frame as the wait compares it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Snapshot {
    nodes: BTreeMap<Id, Sig>,
    /// Which windows are up, as (kind, app, title): the screen's identity.
    screen: BTreeSet<(String, String, String)>,
}

/// Native fields that describe the node's text, not its shape.
const TEXT_NATIVE: [&str; 2] = ["text", "desc"];

impl Snapshot {
    /// `frame` without its status bar windows.
    pub fn of(frame: &ObserveFrame) -> Snapshot {
        let mut snap = Snapshot::default();
        for window in frame.windows.iter().filter(|w| w.kind != "status_bar") {
            snap.screen.insert((window.kind.clone(), window.app.clone().unwrap_or_default(), window.title.clone().unwrap_or_default()));
            // The window's own geometry and focus are part of its shape: a dialog moving counts.
            let shape = fnv(&[
                window.kind.as_bytes(),
                window.app.as_deref().unwrap_or("").as_bytes(),
                format!("{:?}{}{}{}", window.bounds, window.layer, window.active, window.focused).as_bytes(),
            ]);
            snap.nodes.insert((window.id, String::new()), Sig { shape, text: fnv(&[window.title.as_deref().unwrap_or("").as_bytes()]) });
            if let Some(root) = &window.root {
                add(&mut snap.nodes, window.id, root);
            }
        }
        snap
    }

    /// Every node and window, text included: what [`judge`] compares.
    pub fn fingerprint(&self) -> u64 {
        let mut h = fnv(&[b"screen"]);
        for ((window, key), sig) in &self.nodes {
            h = fnv(&[&h.to_le_bytes(), &window.to_le_bytes(), key.as_bytes(), &sig.shape.to_le_bytes(), &sig.text.to_le_bytes()]);
        }
        h
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }
}

fn add(out: &mut BTreeMap<Id, Sig>, window: i64, node: &Node) {
    let mut native: Vec<String> = Vec::new();
    let mut texts: Vec<String> = Vec::new();
    for (k, v) in &node.native {
        if TEXT_NATIVE.contains(&k.as_str()) {
            texts.push(format!("{k}={v}"));
        } else if !k.starts_with("occlu") {
            // Occlusion marks come from the view, not the screen: they are not instability.
            native.push(format!("{k}={v}"));
        }
    }
    let kids: Vec<&str> = node.children.iter().map(|c| c.key.as_str()).collect();
    let shape = fnv(&[
        node.key.as_bytes(),
        format!("{:?}", node.role).as_bytes(),
        node.identifier.as_deref().unwrap_or("").as_bytes(),
        format!(
            "{:?}{:?}{:?}{:?}{:?}{:?}{:?}",
            node.bounds, node.enabled, node.focusable, node.focused, node.selected, node.checked, node.heading
        )
        .as_bytes(),
        node.actions.join(",").as_bytes(),
        native.join(",").as_bytes(),
        kids.join(",").as_bytes(),
    ]);
    let text = fnv(&[
        node.label.as_deref().unwrap_or("").as_bytes(),
        node.value.as_deref().unwrap_or("").as_bytes(),
        node.hint.as_deref().unwrap_or("").as_bytes(),
        texts.join(",").as_bytes(),
    ]);
    out.insert((window, node.key.clone()), Sig { shape, text });
    for child in &node.children {
        add(out, window, child);
    }
}

/// What comparing two same-screen snapshots found.
#[derive(Debug, Default)]
struct Diff {
    /// Nodes added, removed or reshaped: never masked.
    structural: Vec<Id>,
    /// Nodes whose text alone changed.
    text: Vec<Id>,
}

fn diff(previous: &Snapshot, next: &Snapshot) -> Diff {
    let mut out = Diff::default();
    for (id, sig) in &next.nodes {
        match previous.nodes.get(id) {
            None => out.structural.push(id.clone()),
            Some(old) if old.shape != sig.shape => out.structural.push(id.clone()),
            Some(old) if old.text != sig.text => out.text.push(id.clone()),
            Some(_) => {}
        }
    }
    out.structural.extend(previous.nodes.keys().filter(|id| !next.nodes.contains_key(*id)).cloned());
    out
}

/// A node whose text changed in two of the last three comparisons is volatile.
#[derive(Default)]
struct Tracker {
    /// Per node: the last three comparisons, newest in the low bit (1: its text changed).
    bits: BTreeMap<Id, u8>,
}

impl Tracker {
    /// Records this comparison and returns the text changes that aren't volatile.
    fn mask(&mut self, text_changed: &[Id], compared: &Snapshot) -> Vec<Id> {
        for bits in self.bits.values_mut() {
            *bits = (*bits << 1) & 0b111;
        }
        for id in text_changed {
            *self.bits.entry(id.clone()).or_insert(0) |= 1;
        }
        self.bits.retain(|id, bits| *bits != 0 && compared.nodes.contains_key(id));
        text_changed.iter().filter(|id| self.bits.get(*id).is_none_or(|b| b.count_ones() < 2)).cloned().collect()
    }

    fn volatile(&self) -> usize {
        self.bits.values().filter(|b| b.count_ones() >= 2).count()
    }
}

/// How a wait ended, and what it saw.
#[derive(Clone, Debug, PartialEq)]
pub struct Outcome {
    /// `stable_reads` consecutive reads held still.
    pub settled: bool,
    /// Reads taken.
    pub polls: u32,
    /// From the first read's start to the end, by the caller's clock.
    pub waited_ms: u64,
    /// Nodes masked as volatile text when the wait ended.
    pub volatile_nodes: usize,
    /// When it ran out of time: the nodes that changed in the last comparison that differed
    /// (`<window>:<key>`, at most five).
    pub unsettled_by: Vec<String>,
    /// The last frame read: the first that held still when `settled`. `None` when no read worked.
    pub frame: Option<Value>,
    /// The read that failed and ended the wait early.
    pub error: Option<String>,
    /// The last snapshot's fingerprint.
    pub fingerprint: Option<u64>,
}

impl Outcome {
    /// The part of a result that says what the wait did.
    pub fn to_json(&self, via: &str) -> Value {
        let mut out = json!({"settled": self.settled, "waited_ms": self.waited_ms, "polls": self.polls, "via": via});
        if self.volatile_nodes > 0 {
            out["volatile_nodes"] = json!(self.volatile_nodes);
        }
        if !self.unsettled_by.is_empty() {
            out["unsettled_by"] = json!(self.unsettled_by);
        }
        if let Some(e) = &self.error {
            out["error"] = json!(e);
        }
        out
    }
}

/// Reads until the screen holds still. `read` gives the next frame; `now_ms` and `sleep_ms` are
/// the caller's clock. The first read follows the `lead_ms` pause, so a screen that is already
/// still settles after `stable_reads - 1` pauses of `poll_ms` more. Time is checked after each read: a wait never
/// starts a pause that would end past `timeout_ms`.
pub fn wait(
    options: Options,
    mut read: impl FnMut() -> Result<Value, String>,
    mut now_ms: impl FnMut() -> u64,
    mut sleep_ms: impl FnMut(u64),
) -> Outcome {
    let started = now_ms();
    if options.lead_ms > 0 {
        sleep_ms(options.lead_ms.min(options.timeout_ms));
    }
    let mut out = Outcome {
        settled: false,
        polls: 0,
        waited_ms: 0,
        volatile_nodes: 0,
        unsettled_by: Vec::new(),
        frame: None,
        error: None,
        fingerprint: None,
    };
    let mut previous: Option<Snapshot> = None;
    let mut run = 0u32;
    let mut tracker = Tracker::default();
    loop {
        match read().and_then(|v| ObserveFrame::from_value(&v).map(|f| (v, f))) {
            Err(e) => {
                out.error = Some(e);
                break;
            }
            Ok((value, frame)) => {
                out.polls += 1;
                let snap = Snapshot::of(&frame);
                out.fingerprint = Some(snap.fingerprint());
                match previous.take() {
                    Some(prev) if prev.screen == snap.screen => {
                        let d = diff(&prev, &snap);
                        let loud = tracker.mask(&d.text, &snap);
                        if d.structural.is_empty() && loud.is_empty() {
                            run += 1;
                        } else {
                            run = 1;
                            out.unsettled_by =
                                d.structural.iter().chain(&loud).take(UNSETTLED_NAMED).map(|(w, k)| format!("{w}:{k}")).collect();
                        }
                    }
                    // The first read, or another screen: nothing before it says anything about this.
                    _ => {
                        tracker = Tracker::default();
                        out.unsettled_by.clear();
                        run = 1;
                    }
                }
                out.volatile_nodes = tracker.volatile();
                out.frame = Some(value);
                previous = Some(snap);
                if run >= options.stable_reads {
                    out.settled = true;
                    out.unsettled_by.clear();
                    break;
                }
            }
        }
        let elapsed = now_ms().saturating_sub(started);
        if elapsed + options.poll_ms > options.timeout_ms {
            break;
        }
        sleep_ms(options.poll_ms);
    }
    out.waited_ms = now_ms().saturating_sub(started);
    out
}

/// Whether a tap changed the screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Judgment {
    Changed,
    /// The fingerprint after is the one before: nothing happened, or nothing visible.
    Unchanged,
    /// A read failed, so no judgment: never retried.
    Unavailable,
}

/// `before` and `after` are [`Snapshot::fingerprint`]s, `None` for a read that failed.
pub fn judge(before: Option<u64>, after: Option<u64>) -> Judgment {
    match (before, after) {
        (Some(b), Some(a)) if a == b => Judgment::Unchanged,
        (Some(_), Some(_)) => Judgment::Changed,
        _ => Judgment::Unavailable,
    }
}

#[cfg(test)]
#[path = "act_settle_tests.rs"]
mod tests;
