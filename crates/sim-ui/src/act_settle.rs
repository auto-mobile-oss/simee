//! Waiting for a settled tree after an action, and judging a tap that changed nothing (#4465): the
//! pure half of `wait_settled` and `retry_if_no_change`, ported from AutoMobile's server
//! (`SettleObserve.ts`, `androidGhostTapRetry.ts`). The method wrappers in `sim-api`'s
//! `act_around.rs` read frames and send the gestures; this module decides.
//!
//! - A [`Snapshot`] is one observe frame reduced to what settling compares: per node a shape hash
//!   (role, bounds, flags, actions, and the native fields but `drawing-order` and the `occlu*` marks:
//!   see `DRAWN_NATIVE`) and a text hash (label, value, hint, `text` and
//!   `desc`), over the windows of the app, not the status bar (its clock, battery and signal change
//!   on their own).
//! - [`wait`] reads until [`Options::stable_reads`] consecutive snapshots hold still (150 ms apart
//!   by default) or [`Options::timeout_ms`] passes. A node whose text changed in two of the last
//!   three comparisons (a clock, a typing indicator) is masked for the rest of the wait, so a
//!   screen with one ticking node settles once everything else does, as AutoMobile's
//!   `VolatileTextTracker` does. A different screen (another set of windows) starts the count over.
//! - [`judge`] says whether a tap changed the screen: the fingerprint before against the one after
//!   (text included, status bar left out, draw order left out too; [`Snapshot::fingerprint_ordered`]
//!   keeps it, for the check that a frame a gesture carries is still current, #4679). [`RETRY_AFTER_MS`] and [`PRE_RETRY_DELAY_MS`] are
//!   AutoMobile's waits before judging and before the one retry.
//!
//! Reading and sleeping are closures, so the whole wait runs in a test with a fake clock.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};

use sim_core::a11y::act::Quiet;
use sim_core::a11y::wire::{Node, ObserveFrame, Window};

/// AutoMobile's `DEFAULT_SETTLE_TIMEOUT_MS`.
pub const DEFAULT_TIMEOUT_MS: u64 = 2500;
/// AutoMobile's `DEFAULT_SETTLE_POLL_MS`.
pub const DEFAULT_POLL_MS: u64 = 150;
/// AutoMobile's `DEFAULT_SETTLE_STABLE_READS`.
pub const DEFAULT_STABLE_READS: u32 = 2;
/// The pause before the first read, for the action's first change to reach the tree: AutoMobile's
/// CtrlProxy waits up to 200 ms for the first accessibility event the same way
/// (`NodeActionController.kt`). Without it a tree that hasn't started to change yet reads as settled.
/// After a node action the device's reader does that wait itself ([`Options::quiet`]) and nothing is paused for here.
pub const DEFAULT_LEAD_MS: u64 = 200;
/// The most a caller may ask a wait to run.
pub const MAX_TIMEOUT_MS: u64 = 60_000;
/// AutoMobile's embedded settle gate, the one a tap runs after itself
/// (`EMBEDDED_OBSERVATION_SETTLE_TIMEOUT_MS`): tighter than the standalone wait, because a screen
/// that never settles (a ticking clock, a blinking caret) would otherwise cost every tap the full
/// 2.5 s. A screen that is only finishing its inflation settles in two polls.
pub const EMBEDDED_TIMEOUT_MS: u64 = 1000;
/// The most a per-call budget may raise the embedded gate to
/// (`EMBEDDED_OBSERVATION_SETTLE_MAX_TIMEOUT_MS`); `0` skips it.
pub const EMBEDDED_MAX_TIMEOUT_MS: u64 = 3000;
/// Extra time the embedded gate may spend while only ticking or blinking text changes between its
/// reads (`EMBEDDED_OBSERVATION_SETTLE_TICK_EXTENSION_MS`): a running stopwatch needs three polls to
/// prove its tick and a terminal read, which a 1 s budget would cut off every time.
pub const EMBEDDED_TICK_EXTENSION_MS: u64 = 500;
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
    /// Time past `timeout_ms` the wait may spend while the only changes between its reads are
    /// text that ticks (a clock, a blink); any other change withdraws it. 0: none.
    pub tick_extension_ms: u64,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            timeout_ms: DEFAULT_TIMEOUT_MS,
            poll_ms: DEFAULT_POLL_MS,
            stable_reads: DEFAULT_STABLE_READS,
            lead_ms: DEFAULT_LEAD_MS,
            tick_extension_ms: 0,
        }
    }
}

/// The tick extension for an embedded budget: at most half of it, so a shortened budget shrinks
/// its extension with it (`embeddedObservationSettleTickExtensionMs`).
pub fn embedded_tick_extension_ms(budget_ms: u64) -> u64 {
    EMBEDDED_TICK_EXTENSION_MS.min(budget_ms / 2)
}

impl Options {
    /// The settings of AutoMobile's embedded gate: 1 s, and half a second more on a ticking screen.
    pub fn embedded() -> Options {
        Options {
            timeout_ms: EMBEDDED_TIMEOUT_MS,
            tick_extension_ms: embedded_tick_extension_ms(EMBEDDED_TIMEOUT_MS),
            ..Options::default()
        }
    }

    /// What a plan step's `wait_settled` asks, as the object each step's call carries, or `None`
    /// for no wait. Left out or `true` is the embedded gate; `false` (or `timeout_ms: 0`, AutoMobile's
    /// skip) is no wait; an object may name `timeout_ms` up to [`EMBEDDED_MAX_TIMEOUT_MS`] and the
    /// other settings of [`Options::parse`]. The tick extension always follows the budget (half of it,
    /// at most 500 ms) and can't be named, so a step waits 3.5 s at the very most.
    pub fn embedded_settings(value: Option<&Value>) -> Result<Option<Value>, String> {
        let settings = |o: Options| {
            Some(json!({"timeout_ms": o.timeout_ms, "poll_ms": o.poll_ms, "stable_reads": o.stable_reads, "lead_ms": o.lead_ms,
                        "tick_extension_ms": o.tick_extension_ms}))
        };
        match value {
            None | Some(Value::Null) | Some(Value::Bool(true)) => Ok(settings(Options::embedded())),
            Some(Value::Bool(false)) => Ok(None),
            Some(Value::Object(o)) => {
                if o.get("timeout_ms").and_then(Value::as_u64) == Some(0) {
                    return Ok(None);
                }
                if o.contains_key("tick_extension_ms") {
                    return Err(format!(
                        "a plan step's tick extension follows its budget (half of it, at most {EMBEDDED_TICK_EXTENSION_MS} ms, as AutoMobile's): name `timeout_ms`, up to {EMBEDDED_MAX_TIMEOUT_MS}"
                    ));
                }
                let mut named = o.clone();
                named.entry("timeout_ms").or_insert(json!(EMBEDDED_TIMEOUT_MS));
                let mut parsed = Options::parse(Some(&Value::Object(named)), false)?.unwrap_or_default();
                if parsed.timeout_ms > EMBEDDED_MAX_TIMEOUT_MS {
                    return Err(format!(
                        "a plan step's `wait_settled.timeout_ms` is at most {EMBEDDED_MAX_TIMEOUT_MS} (AutoMobile's cap on the wait after a tap; 0 skips it), not {}",
                        parsed.timeout_ms
                    ));
                }
                parsed.tick_extension_ms = embedded_tick_extension_ms(parsed.timeout_ms);
                Ok(settings(parsed))
            }
            Some(_) => Err("`wait_settled` is true, false or {timeout_ms?, poll_ms?, stable_reads?, lead_ms?, tick_extension_ms?}".into()),
        }
    }

    /// `wait_settled`'s value: `true` (the defaults), `false` (no wait: `None`), or an object
    /// `{timeout_ms?, poll_ms?, stable_reads?, lead_ms?, tick_extension_ms?}`. A call that leaves it out gets `when_absent`.
    pub fn parse(value: Option<&Value>, when_absent: bool) -> Result<Option<Options>, String> {
        let bad = || "`wait_settled` is true, false or {timeout_ms?, poll_ms?, stable_reads?, lead_ms?, tick_extension_ms?}".to_owned();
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
                        "tick_extension_ms" if n <= 5000 => options.tick_extension_ms = n,
                        "tick_extension_ms" => return Err(format!("`wait_settled.tick_extension_ms` is 0 to 5000, not {n}")),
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

impl Options {
    /// The reader's own wait after a node action, in place of the fixed lead (#4559): `lead_ms` is then
    /// the longest wait for the action's first change. `None` with no lead: nothing to replace.
    pub fn quiet(&self) -> Option<Quiet> {
        (self.lead_ms > 0).then(|| Quiet::within(self.lead_ms, self.timeout_ms))
    }

    /// These options for the wait that follows an answer the reader held for `ms`: no lead, and what is left of the time.
    pub fn after_held(&self, ms: u64) -> Options {
        Options { lead_ms: 0, timeout_ms: self.timeout_ms.saturating_sub(ms), ..*self }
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
pub(crate) type Id = (i64, String);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Sig {
    shape: u64,
    text: u64,
    /// The node's draw order (0 when it has none): not in `shape`, so settling and [`judge`] don't
    /// see it; only [`Snapshot::fingerprint_ordered`] does.
    order: u64,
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

/// Native fields that come from how the view is drawn, not from what the screen shows, and so are
/// left out of the shape (#4660). `drawing-order` is the framework's draw-order index: a pressed
/// Material button is drawn later while it is pressed and while its elevation settles back, so it
/// flips on a tap that changed nothing, and a missed tap would be read as a screen change and not
/// retried. AutoMobile's fingerprint (`hierarchyFingerprint.ts`) leaves out the same kind of
/// capture-time noise (`sdk-capture-identity`, `web-snapshot-id`) and its reader doesn't carry the
/// draw order. The `occlu*` marks are skipped likewise ([`add`]). Every other native field is
/// content or identity and stays: `flags` (the node's states: checked, selected, enabled, focus,
/// `visible_to_user`), `class`, `resource-id`, `package`, `test-tag`, `container-title`, `links`,
/// `state_description`, `error`, `pane_title`, `tooltip`, `unique_id`, `range` (a slider's value),
/// `collection` and `collection_item` (rows and selection), `input_type`, `live_region`,
/// `max_text_length`, `display-id`, `NAF`, `password`, and the iOS fields (`traits`, `ax_*`, ...).
const DRAWN_NATIVE: [&str; 1] = ["drawing-order"];

impl Snapshot {
    /// `frame` without its status bar windows.
    pub fn of(frame: &ObserveFrame) -> Snapshot {
        let mut snap = Snapshot::default();
        let tallest = frame.windows.iter().map(|w| w.bounds.height).chain(frame.displays.iter().map(|d| d.height)).max().unwrap_or(0);
        for window in frame.windows.iter().filter(|w| !is_status_bar_window(w, tallest)) {
            snap.screen.insert((window.kind.clone(), window.app.clone().unwrap_or_default(), window.title.clone().unwrap_or_default()));
            // The window's own geometry and focus are part of its shape: a dialog moving counts.
            let shape = fnv(&[
                window.kind.as_bytes(),
                window.app.as_deref().unwrap_or("").as_bytes(),
                format!("{:?}{}{}{}", window.bounds, window.layer, window.active, window.focused).as_bytes(),
            ]);
            snap.nodes.insert(
                (window.id, String::new()),
                Sig { shape, text: fnv(&[window.title.as_deref().unwrap_or("").as_bytes()]), order: 0 },
            );
            if let Some(root) = &window.root {
                add(&mut snap.nodes, window.id, root, false);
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

    /// [`Self::fingerprint`] with each node's draw order: which of two overlapping views is on top.
    /// A draw order flips on a tap that changed nothing (#4660), so settling and [`judge`] leave it
    /// out; a gesture sent at a position from an older frame must not (#4679), for after a swap the
    /// same point lands on the other view.
    pub fn fingerprint_ordered(&self) -> u64 {
        let mut h = self.fingerprint();
        for ((window, key), sig) in &self.nodes {
            h = fnv(&[&h.to_le_bytes(), &window.to_le_bytes(), key.as_bytes(), &sig.order.to_le_bytes()]);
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

/// The SystemUI package: its status bar is a window of its own.
const SYSTEM_UI: &str = "com.android.systemui";

/// The SystemUI status bar window: one the reader labels `status_bar`, or (as the Android reader
/// does, which has no such kind) a `system` window of SystemUI along the top edge that is at most
/// an eighth of the screen tall. The notification shade is SystemUI too, but it is tall: it counts.
fn is_status_bar_window(w: &Window, tallest: i32) -> bool {
    w.kind == "status_bar"
        || (w.kind == "system"
            && w.app.as_deref() == Some(SYSTEM_UI)
            && w.bounds.y <= 0
            && w.bounds.height > 0
            && i64::from(w.bounds.height) * 8 <= i64::from(tallest))
}

/// AutoMobile's status bar roots (`STATUS_BAR_ROOT_IDS`) and the clock, which are chrome wherever they
/// show: even the clock of the expanded shade, clickable, rolls over every minute on its own.
fn is_status_bar_root(id: &str) -> bool {
    matches!(
        id,
        "com.android.systemui:id/status_bar_launch_animation_container"
            | "com.android.systemui:id/status_bar_container"
            | "com.android.systemui:id/status_bar"
            | "com.android.systemui:id/clock"
    )
}

/// AutoMobile's allowlist of status bar chrome ids (`SYSTEMUI_STATUS_BAR_ID_PATTERN`, and the cell
/// signal rows of `SYSTEMUI_SIGNAL_ROW_ID_PATTERN`, whose descriptions follow the simulated signal
/// strength): letters and underscores after the SystemUI prefix. The notification shade's rows
/// (`notification_row_1`, ...) aren't on it.
fn is_status_bar_chrome_id(id: &str) -> bool {
    let Some(name) = id.strip_prefix("com.android.systemui:id/") else { return false };
    if !name.chars().all(|c| c.is_ascii_alphabetic() || c == '_') {
        return false;
    }
    ["status_bar", "battery", "wifi_", "mobile_", "signal_cluster"].iter().any(|p| name.starts_with(p))
        || matches!(name, "system_icons" | "statusIcons" | "notification_icon_area" | "notificationIcons")
}

/// Whether a node does something when touched (AutoMobile's `AFFORDANCE_ATTRIBUTES`).
fn actionable(node: &Node) -> bool {
    node.checked.is_some() || node.actions.iter().any(|a| a == "click" || a == "long_click" || a.starts_with("scroll"))
}

fn any_actionable(node: &Node) -> bool {
    actionable(node) || node.children.iter().any(any_actionable)
}

/// Whether `node` and its subtree are status bar chrome that screen-change detection leaves out
/// (`isStatusBarDiffSubtree`): a root or the clock always; an allowlisted id only when nothing in
/// its subtree and no ancestor is actionable, since dialogs reuse `wifi_*` and `mobile_*` ids for
/// toggle rows whose changes must still count.
fn is_status_bar_node(node: &Node, inside_actionable: bool) -> bool {
    let Some(id) = node.identifier.as_deref().or_else(|| node.native.get("resource-id").and_then(Value::as_str)) else { return false };
    is_status_bar_root(id) || (is_status_bar_chrome_id(id) && !any_actionable(node) && !inside_actionable)
}

fn add(out: &mut BTreeMap<Id, Sig>, window: i64, node: &Node, inside_actionable: bool) {
    if is_status_bar_node(node, inside_actionable) {
        return;
    }
    let inside_actionable = inside_actionable || actionable(node);
    let mut native: Vec<String> = Vec::new();
    let mut texts: Vec<String> = Vec::new();
    let mut order = 0;
    for (k, v) in &node.native {
        if k == "drawing-order" {
            order = fnv(&[format!("{v}").as_bytes()]);
        }
        if TEXT_NATIVE.contains(&k.as_str()) {
            texts.push(format!("{k}={v}"));
        } else if !k.starts_with("occlu") && !DRAWN_NATIVE.contains(&k.as_str()) {
            // Occlusion marks and the draw order come from the view, not the screen: they are not instability.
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
    out.insert((window, node.key.clone()), Sig { shape, text, order });
    for child in &node.children {
        add(out, window, child, inside_actionable);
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

/// Nodes whose text keeps changing (a clock, a stopwatch, a typing indicator): AutoMobile's
/// `VolatileTextTracker`. A node whose text changed in two of the last three comparisons is volatile
/// for the rest of the wait, and only the changes that come after it became volatile are ignored:
/// the two comparisons that marked it still count, so it takes three changes of one node before
/// they are masked, and a transition that rewrites one node's text twice and then stops is not
/// taken for a tick (#17692).
#[derive(Default)]
pub(crate) struct Tracker {
    volatile: BTreeSet<Id>,
    /// The text changes of the last two comparisons, newest last.
    recent: Vec<BTreeSet<Id>>,
}

impl Tracker {
    /// Records this comparison's text changes and returns those that still count: every one that
    /// wasn't already volatile before it.
    pub(crate) fn mask(&mut self, text_changed: &[Id]) -> Vec<Id> {
        let changes: BTreeSet<Id> = text_changed.iter().cloned().collect();
        let loud: Vec<Id> = text_changed.iter().filter(|id| !self.volatile.contains(*id)).cloned().collect();
        for id in &changes {
            if self.recent.iter().any(|earlier| earlier.contains(id)) {
                self.volatile.insert(id.clone());
            }
        }
        self.recent.push(changes);
        if self.recent.len() > 2 {
            self.recent.remove(0);
        }
        loud
    }

    pub(crate) fn volatile(&self) -> usize {
        self.volatile.len()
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
    // Whether the last comparison changed nothing but text that ticks: it earns the tick extension.
    let mut only_ticking = false;
    loop {
        match read().and_then(|v| ObserveFrame::from_value(&v).map(|f| (v, f))) {
            Err(e) => {
                out.error = Some(e);
                break;
            }
            Ok((value, frame)) => {
                out.polls += 1;
                // Without the app's elements nothing says the screen held still (#5111).
                if let Some(why) = frame.unread() {
                    (run, previous, tracker, only_ticking) = (0, None, Tracker::default(), false);
                    out.volatile_nodes = 0;
                    out.unsettled_by = vec![why];
                    out.fingerprint = None;
                    out.frame = Some(value);
                } else {
                    let snap = Snapshot::of(&frame);
                    out.fingerprint = Some(snap.fingerprint());
                    match previous.take() {
                        Some(prev) if prev.screen == snap.screen => {
                            let d = diff(&prev, &snap);
                            let loud = tracker.mask(&d.text);
                            only_ticking = d.structural.is_empty() && (!d.text.is_empty() || only_ticking);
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
                            only_ticking = false;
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
        }
        let elapsed = now_ms().saturating_sub(started);
        let extension = if only_ticking { options.tick_extension_ms } else { 0 };
        if elapsed + options.poll_ms > options.timeout_ms + extension {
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
