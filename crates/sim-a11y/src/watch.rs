//! Watching the screen (#2119): what makes a watcher read again, when it reads, and what a change
//! says caused it. Pure: the clock is passed in, and the transport is the caller's
//! (`sim_coresim::axwatch` on iOS).
//!
//! - Triggers ([`Cause`]): simee's own calls on the device (an input or an app call, poked through
//!   [`pokes`] by the dispatcher and by front ends that send input without the API) and the
//!   accessibility notifications the device sends (on iOS, the helper's pid-0 `AXObserver`).
//! - The debounce ([`Debounce`]) follows `docs/observe.md` "Debounce" (AutoMobile's
//!   `HierarchyDebouncer.kt`): a read at most every [`Timings::interval`], none before
//!   [`Timings::quick`] after the first trigger, and none inside the animation window that a read
//!   whose structural hash (bounds left out) didn't change opens. On top of that, how the screen
//!   is let settle ([`Settle`], owner decision C on #2119): by default a read waits until no
//!   trigger has come for [`Timings::quiet`] (at most [`Timings::quiet_cap`] after the first); a
//!   device whose automation mode is already on is settled by its apps instead (iOS's run-loop-idle
//!   and animations-done actions), so the quiet wait is skipped.
//! - Causes merge ([`Causes`]): every trigger a read answers is kept once with its count, in the
//!   order first seen, so a change says what led to it.
//! - Hashing an iOS observation ([`observation_hashes`]): the whole screen with and without
//!   bounds, with the wire format's byte stream and FNV-1a (`wire::canonical_bytes`).

use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::{Map, Value, json};

use super::A11yNode;
use super::ios_ax::{Observation, Window};
use super::wire;

/// What made a watcher read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "source", rename_all = "snake_case")]
pub enum Cause {
    /// A simee call on the device: an input (`tap`, `swipe`, `type`) or an app call (`launch`,
    /// `terminate`, `open_url`), from the API or from a front end's own input.
    Simee { method: String },
    /// An accessibility notification the device sent: its number, its name in simee's words
    /// ([`notification_name`]), the event a 4002 names, and the process it is about.
    Accessibility {
        notification: u32,
        name: &'static str,
        #[serde(skip_serializing_if = "Option::is_none")]
        event: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pid: Option<i32>,
    },
    /// A read again after one in which a process couldn't be read ([`Retry`]).
    Retry,
    /// iOS: the screen said its properties changed, which is how it tells of a rotation: an app
    /// that turns may send no notification (#4455).
    Rotation,
}

impl Cause {
    pub fn simee(method: &str) -> Self {
        Cause::Simee { method: method.to_string() }
    }

    pub fn accessibility(notification: u32, event: Option<String>, pid: Option<i32>) -> Self {
        Cause::Accessibility { notification, name: notification_name(notification), event, pid }
    }
}

/// The iOS accessibility notifications a watcher reads after (#2117's spike S2,
/// `docs/research/a11y-tree.md`). 1025 is left out: it fires 100+ times in 6 s on an idle screen.
pub const IOS_NOTIFICATIONS: [u32; 8] = [1000, 1001, 1005, 1017, 1021, 1072, 4002, 5000];

/// UIAccessibility's announcement notification (`UIAccessibilityAnnouncementNotification`), as the
/// helper's observer gets it: its payload's `data` is the announced text, and it comes with
/// VoiceOver off (#3048). The helper sends it as a transient UI event, never a trigger: it changes
/// nothing on screen.
pub const IOS_ANNOUNCEMENT: u32 = 1008;

/// The name simee gives an iOS accessibility notification (inferred from payloads and timing in
/// spike S2; Apple's headers don't name them).
pub fn notification_name(n: u32) -> &'static str {
    match n {
        1000 => "screen_changed",
        1001 => "layout_changed",
        1005 => "value_changed",
        1017 => "focus_changed",
        1021 => "app_switched",
        1072 => "web_load",
        4002 => "event",
        5000 => "app_launched",
        IOS_ANNOUNCEMENT => "announcement",
        _ => "other",
    }
}

/// The events a 4002 carries when an app answers the settle actions; they are answers, never
/// triggers (reading after them would read after every settle).
pub const SETTLE_EVENTS: [&str; 2] = ["RunLoopIsIdle", "AnimationsNonActive"];

/// One cause and how many times it came.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CauseCount {
    #[serde(flatten)]
    pub cause: Cause,
    pub count: u32,
}

/// The causes one read answers, each once with its count, in the order first seen. Past
/// [`Causes::MAX`] distinct causes the rest are only counted in `dropped`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Causes {
    pub causes: Vec<CauseCount>,
    #[serde(skip_serializing_if = "is_zero")]
    pub dropped: u32,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

impl Causes {
    pub const MAX: usize = 16;

    pub fn add(&mut self, cause: Cause) {
        if let Some(c) = self.causes.iter_mut().find(|c| c.cause == cause) {
            c.count = c.count.saturating_add(1);
        } else if self.causes.len() < Self::MAX {
            self.causes.push(CauseCount { cause, count: 1 });
        } else {
            self.dropped = self.dropped.saturating_add(1);
        }
    }

    /// Another read's causes, folded in (a read that found no change hands its causes on).
    pub fn merge(&mut self, other: Causes) {
        for c in other.causes {
            for _ in 0..c.count {
                self.add(c.cause.clone());
            }
        }
        self.dropped = self.dropped.saturating_add(other.dropped);
    }

    pub fn is_empty(&self) -> bool {
        self.causes.is_empty() && self.dropped == 0
    }

    /// The causes as a diff frame's `causes` (`wire::DiffFrame::causes`): each with its `source`
    /// and `count`, and the ones past [`Causes::MAX`] as one `{"source": "more", "count": n}`.
    pub fn to_wire(&self) -> Vec<Value> {
        let mut out: Vec<Value> = self.causes.iter().filter_map(|c| serde_json::to_value(c).ok()).collect();
        if self.dropped > 0 {
            out.push(json!({"source": "more", "count": self.dropped}));
        }
        out
    }
}

/// When to read again after a read in which a process couldn't be read (an app or SpringBoard
/// whose accessibility server isn't loaded yet, right after boot or launch). The watch keeps that
/// process's last good windows ([`keep_failed`]); without this, it would read it again only at the
/// next trigger, which a static screen never sends. The retries back off from
/// [`Retry::FIRST`] to [`Retry::MAX_STEP`] and stop [`Retry::GIVE_UP`] after the first failed read
/// in a row (a process that never answers costs a bounded number of reads); a good read resets
/// them, and so does a process that starts failing (an app launched while another one never
/// answers gets its own [`Retry::GIVE_UP`]). An idle screen whose reads succeed still gets no read
/// at all.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Retry {
    since: Option<Instant>,
    step: Duration,
    next: Option<Instant>,
    /// Every process that failed since the last error-free read (only grows until then, so one
    /// that recovers for a read and fails again is not new and can't restart the window).
    failing: Vec<i32>,
}

impl Retry {
    pub const FIRST: Duration = Duration::from_millis(500);
    pub const MAX_STEP: Duration = Duration::from_secs(4);
    pub const GIVE_UP: Duration = Duration::from_secs(30);

    /// A read ended at `now`; `failed` are the processes in it that couldn't be read (its
    /// `errors`' pids).
    pub fn after_read(&mut self, now: Instant, failed: &[i32]) {
        if failed.is_empty() {
            *self = Self::default();
            return;
        }
        let fresh: Vec<i32> = failed.iter().copied().filter(|p| !self.failing.contains(p)).collect();
        if !fresh.is_empty() {
            // A process failing for the first time since the last good read: its retries start
            // over, from the first step.
            self.since = None;
            self.step = Duration::ZERO;
            self.failing.extend(fresh);
        }
        let since = *self.since.get_or_insert(now);
        if now.saturating_duration_since(since) >= Self::GIVE_UP {
            self.next = None;
            return;
        }
        self.step = if self.step.is_zero() { Self::FIRST } else { (self.step * 2).min(Self::MAX_STEP) };
        self.next = Some(now + self.step);
    }

    /// When the next retry is due, if one is.
    pub fn due(&self) -> Option<Instant> {
        self.next
    }

    /// Whether a retry is due at `now`; it is taken (the next comes after the read it causes).
    pub fn take(&mut self, now: Instant) -> bool {
        if self.next.is_some_and(|at| at <= now) {
            self.next = None;
            return true;
        }
        false
    }
}

/// The causes of reads a watch feed found nothing to send for (only what the wire leaves out
/// moved), held for the next diff it sends (#2223). Held causes older than [`HeldCauses::WINDOW`]
/// at that diff are dropped: they led to nothing the wire showed, and a tap minutes earlier isn't
/// what moved an `app_switched` diff now.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HeldCauses {
    held: Vec<(Instant, Causes)>,
}

impl HeldCauses {
    /// How long held causes may still go with a diff: the debounce's longest hold of a read from
    /// its first trigger ([`Timings::quiet_cap`], 2 s) plus room for the read itself, since this
    /// window runs from one read's end to the next diff's.
    pub const WINDOW: Duration = Duration::from_secs(3);

    /// A read at `now` with `causes` found nothing the wire shows.
    pub fn hold(&mut self, now: Instant, causes: Causes) {
        if !causes.is_empty() {
            self.held.push((now, causes));
        }
    }

    /// A diff at `now` answers `causes`: those, after the held causes still within
    /// [`HeldCauses::WINDOW`]; nothing stays held.
    pub fn take(&mut self, now: Instant, causes: Causes) -> Causes {
        let mut out = Causes::default();
        for (at, held) in self.held.drain(..) {
            if now.saturating_duration_since(at) <= Self::WINDOW {
                out.merge(held);
            }
        }
        out.merge(causes);
        out
    }
}

/// How a read is let settle (owner decision C on #2119).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Settle {
    /// Read once no trigger has come for [`Timings::quiet`]: the default.
    Quiet,
    /// The device's automation mode is on, so its apps answer run-loop-idle and animations-done:
    /// read once they have, with no quiet wait. Never turned on for this.
    Actions,
}

/// The debounce's timings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Timings {
    /// The least time from the first trigger to a read (`QUICK_MS`).
    pub quick: Duration,
    /// The least time between two reads' starts (`INTERVAL_MS`).
    pub interval: Duration,
    /// The animation window after a read whose structure didn't change (`ANIMATION_MS`).
    pub animation: Duration,
    /// [`Settle::Quiet`]: how long no trigger must come before a read.
    pub quiet: Duration,
    /// [`Settle::Quiet`]: the longest a stream of triggers holds a read back from the first.
    pub quiet_cap: Duration,
}

impl Default for Timings {
    /// Android's reader's 5 ms, 250 ms and 100 ms; a 300 ms quiet wait (UIKit's standard animation
    /// lasts 0.3 s to 0.35 s) held back at most 2 s.
    fn default() -> Self {
        Self {
            quick: Duration::from_millis(5),
            interval: Duration::from_millis(250),
            animation: Duration::from_millis(100),
            quiet: Duration::from_millis(300),
            quiet_cap: Duration::from_secs(2),
        }
    }
}

/// What a read found against the last one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Nothing changed, bounds included.
    Same,
    /// Something changed; `structural` when more than bounds did.
    Changed { structural: bool },
}

/// When to read, and whether a read changed anything. Feed it triggers ([`Debounce::trigger`]),
/// read once [`Debounce::due`] has passed, bracketing the read with [`Debounce::begin_read`] and
/// [`Debounce::end_read`].
#[derive(Clone, Debug)]
pub struct Debounce {
    t: Timings,
    first: Option<Instant>,
    last_trigger: Option<Instant>,
    pending: Causes,
    /// The causes of the read under way.
    reading: Causes,
    last_start: Option<Instant>,
    animation_end: Option<Instant>,
    last_structural: Option<u64>,
    last_full: Option<u64>,
}

impl Debounce {
    pub fn new(t: Timings) -> Self {
        Self {
            t,
            first: None,
            last_trigger: None,
            pending: Causes::default(),
            reading: Causes::default(),
            last_start: None,
            animation_end: None,
            last_structural: None,
            last_full: None,
        }
    }

    pub fn timings(&self) -> Timings {
        self.t
    }

    /// The read every later one is compared with (a watch's first, whole read).
    pub fn base(&mut self, now: Instant, structural: u64, full: u64) {
        self.last_start = Some(now);
        self.last_structural = Some(structural);
        self.last_full = Some(full);
    }

    /// A trigger came at `now`.
    pub fn trigger(&mut self, now: Instant, cause: Cause) {
        self.first.get_or_insert(now);
        self.last_trigger = Some(now);
        self.pending.add(cause);
    }

    /// Whether a trigger waits for a read.
    pub fn pending(&self) -> bool {
        self.first.is_some()
    }

    /// When the pending read may run, settled `settle`'s way; `None` when nothing is pending.
    pub fn due(&self, settle: Settle) -> Option<Instant> {
        let first = self.first?;
        let mut at = first + self.t.quick;
        if let Some(start) = self.last_start {
            at = at.max(start + self.t.interval);
        }
        if let Some(end) = self.animation_end {
            at = at.max(end);
        }
        if settle == Settle::Quiet {
            let quiet = self.last_trigger.unwrap_or(first) + self.t.quiet;
            at = at.max(quiet.min(first + self.t.quiet_cap));
        }
        Some(at)
    }

    /// A read starts at `now`: the triggers so far are its causes; later ones wait for the next.
    pub fn begin_read(&mut self, now: Instant) {
        self.first = None;
        self.last_trigger = None;
        self.last_start = Some(now);
        self.reading = std::mem::take(&mut self.pending);
    }

    /// The read that began last ended at `now` with these hashes: what it found, and the causes
    /// it answered (a read that found nothing drops them: they led nowhere).
    pub fn end_read(&mut self, now: Instant, structural: u64, full: u64) -> (Outcome, Causes) {
        let causes = std::mem::take(&mut self.reading);
        let same_structure = self.last_structural == Some(structural);
        if same_structure {
            // Boxes moved or nothing did: an animation, so the next read waits out its window.
            self.animation_end = Some(now + self.t.animation);
        } else {
            self.animation_end = None;
            self.last_structural = Some(structural);
        }
        if self.last_full == Some(full) {
            return (Outcome::Same, Causes::default());
        }
        self.last_full = Some(full);
        (Outcome::Changed { structural: !same_structure }, causes)
    }
}

impl Default for Debounce {
    fn default() -> Self {
        Self::new(Timings::default())
    }
}

/// Keeps `previous`'s windows for each process whose read failed in `next` (it is in
/// `next.errors` and has no window there), at their process's place, and finds the focus again. A
/// failed read is not a change: without this, the app's windows would seem to vanish and then come
/// back at the next good read. `next.errors` still says the read failed.
///
/// A process's windows stay together (the helper lists them process by process): a kept process
/// goes right after the last window of the processes listed before it in `previous` (first when
/// none of them is in `next`), never in the middle of another process's windows, whose count may
/// have changed since (#2180).
pub fn keep_failed(previous: &Observation, next: &mut Observation) {
    let failed = |pid: i32| next.errors.iter().any(|e| e.pid == pid) && !next.windows.iter().any(|w| w.pid == pid);
    // The processes in `previous`'s order, each once.
    let mut processes: Vec<i32> = Vec::new();
    for w in &previous.windows {
        if !processes.contains(&w.pid) {
            processes.push(w.pid);
        }
    }
    let kept: Vec<i32> = processes.iter().copied().filter(|&pid| failed(pid)).collect();
    if kept.is_empty() {
        return;
    }
    for pid in kept {
        let before = &processes[..processes.iter().position(|&p| p == pid).unwrap_or(0)];
        let at = next.windows.iter().rposition(|w| before.contains(&w.pid)).map_or(0, |i| i + 1);
        let windows: Vec<Window> = previous.windows.iter().filter(|w| w.pid == pid).cloned().collect();
        next.windows.splice(at..at, windows);
    }
    for w in &mut next.windows {
        w.focused = false;
    }
    next.focus = super::ios_ax::focus(&mut next.windows);
}

/// An iOS observation's two hashes, `(structural, full)`: every window (its pid, bundle, kind,
/// class, focus and tree) and the focus, the structural one with every `bounds` left out. A node's
/// AX identity (`native.ax_id`, which changes when an unchanged element is rebuilt), its path and
/// its reading order aren't hashed; read errors aren't either (a watcher keeps a failed process's
/// last good windows, [`keep_failed`], so a failed read hashes as the screen it last saw).
pub fn observation_hashes(o: &Observation) -> (u64, u64) {
    let hash = |bounds: bool| {
        let windows: Vec<Value> = o
            .windows
            .iter()
            .map(|w| {
                let mut v = json!({
                    "pid": w.pid,
                    "bundle": w.bundle_id,
                    "kind": w.kind.as_str(),
                    "class": w.class,
                    "focused": w.focused,
                    "root": node_value(&w.root, bounds),
                });
                if bounds {
                    v["bounds"] = json!(w.bounds);
                }
                v
            })
            .collect();
        let focus = o.focus.as_ref().map(|f| json!({"window": f.window, "key": f.key}));
        wire::fnv1a64(&wire::canonical_bytes(&json!({"windows": windows, "focus": focus})))
    };
    (hash(false), hash(true))
}

fn node_value(n: &A11yNode, bounds: bool) -> Value {
    let mut m = Map::new();
    m.insert("role".into(), json!(n.role));
    for (k, v) in [("label", &n.label), ("value", &n.value), ("hint", &n.hint), ("identifier", &n.identifier)] {
        m.insert(k.into(), json!(v));
    }
    for (k, v) in [
        ("enabled", n.enabled),
        ("focusable", n.focusable),
        ("focused", n.focused),
        ("selected", n.selected),
        ("checked", n.checked),
        ("heading", n.heading),
    ] {
        m.insert(k.into(), json!(v));
    }
    m.insert("actions".into(), json!(n.actions));
    if bounds {
        m.insert("bounds".into(), json!(n.bounds));
    }
    let native: Map<String, Value> = n.native.iter().filter(|(k, _)| k.as_str() != "ax_id").map(|(k, v)| (k.clone(), v.clone())).collect();
    m.insert("native".into(), Value::Object(native));
    m.insert("children".into(), Value::Array(n.children.iter().map(|c| node_value(c, bounds)).collect()));
    Value::Object(m)
}

// ---- The iOS helper's watch frames ------------------------------------------------------------

/// The request that turns a new connection to the helper into its trigger stream.
pub fn ios_watch_request() -> Vec<u8> {
    br#"{"op":"watch"}"#.to_vec()
}

/// The `settle` request: the helper runs the settle actions on each app on screen (SpringBoard's
/// pid when none is) and waits up to `wait_ms` for their answers, but only when the device's
/// automation mode is already on; otherwise it answers at once.
pub fn ios_settle_request(springboard: Option<i32>, wait_ms: u64) -> Vec<u8> {
    let mut req = json!({"op": "settle", "wait_ms": wait_ms});
    if let Some(pid) = springboard {
        req["springboard"] = json!(pid);
    }
    req.to_string().into_bytes()
}

/// What the helper sends on its trigger stream, or answers to `settle`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IosWatchMessage {
    /// The stream is open: whether automation mode is on, and whether opening it turned
    /// ApplicationAccessibility on.
    Watching { automation: bool, enabled_app_accessibility: bool },
    /// A notification that should lead to a read.
    Trigger(Cause),
    /// `settle`'s answer: whether automation mode is on (no action was run when it isn't), the
    /// apps it ran the actions on, and how many answered each.
    Settled(Settled),
    /// A transient UI event (#3048: an announcement), whole: it leads to no read, and
    /// `sim_core::ui_events::from_ios` reads it.
    Event(Value),
}

/// How a read was let settle, as [`IosWatchMessage::Settled`] says.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Settled {
    pub automation: bool,
    pub apps: u32,
    pub idle: u32,
    pub animations_done: u32,
    pub ms: u64,
}

/// Parses one frame of the helper's trigger stream, or its answer to `settle`.
pub fn parse_ios_watch(body: &[u8]) -> Result<IosWatchMessage, String> {
    let v: Value = serde_json::from_slice(body).map_err(|e| format!("the helper's answer isn't its JSON: {e}"))?;
    let num = |k: &str| v.get(k).and_then(Value::as_u64).unwrap_or(0);
    let flag = |k: &str| v.get(k).and_then(Value::as_bool).unwrap_or(false);
    match v.get("t").and_then(Value::as_str) {
        Some("watching") => {
            Ok(IosWatchMessage::Watching { automation: flag("automation"), enabled_app_accessibility: flag("enabled_app_accessibility") })
        }
        Some("trigger") => {
            let n = v.get("n").and_then(Value::as_u64).and_then(|n| u32::try_from(n).ok()).ok_or("a trigger without its number")?;
            let event = v.get("event").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string);
            let pid = v.get("pid").and_then(Value::as_i64).and_then(|p| i32::try_from(p).ok()).filter(|&p| p > 0);
            Ok(IosWatchMessage::Trigger(Cause::accessibility(n, event, pid)))
        }
        Some("event") => {
            v.get("type").and_then(Value::as_str).ok_or("an event without its type")?;
            Ok(IosWatchMessage::Event(v))
        }
        Some("settle") => Ok(IosWatchMessage::Settled(Settled {
            automation: flag("automation"),
            apps: u32::try_from(num("apps")).unwrap_or(u32::MAX),
            idle: u32::try_from(num("idle")).unwrap_or(u32::MAX),
            animations_done: u32::try_from(num("animations_done")).unwrap_or(u32::MAX),
            ms: v.get("ms").and_then(Value::as_f64).filter(|m| m.is_finite() && *m >= 0.0).map_or(0, |m| m.round() as u64),
        })),
        Some("error") => Err(format!(
            "the helper refused the request ({}): {}",
            v.get("code").and_then(Value::as_str).unwrap_or("error"),
            v.get("message").and_then(Value::as_str).unwrap_or("no message")
        )),
        Some(other) => Err(format!("the helper sent `{other}`, which this simee doesn't know")),
        None => Err("the helper's answer has no `t`".into()),
    }
}

// ---- simee's own input -----------------------------------------------------------------------

/// The process's registry of watchers, by device id (a simulator's UDID): the dispatcher and
/// front ends in the same process poke it after
/// simee's own input and app calls, and each watcher of that device gets the cause. A watcher
/// subscribes with a channel; dropping its [`pokes::Subscription`] leaves.
pub mod pokes {
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
    use std::sync::{Mutex, mpsc};

    use super::Cause;

    /// What a watcher's channel carries: a trigger, a transient UI event, or the end of a source it
    /// reads.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub enum Event {
        Trigger(Cause),
        /// A transient UI event from the device (#3048; [`super::IosWatchMessage::Event`]), with
        /// when the host received it (`sim_hostclock::mono_ns()`). It leads to no read.
        Ui {
            raw: serde_json::Value,
            captured_ns: u64,
        },
        /// A trigger source ended (the helper's stream closed), with why.
        Ended(String),
    }

    type Entry = (u64, String, mpsc::Sender<Event>);

    static WATCHERS: Mutex<Vec<Entry>> = Mutex::new(Vec::new());
    static COUNT: AtomicUsize = AtomicUsize::new(0);
    static NEXT: AtomicU64 = AtomicU64::new(1);

    /// A watcher's place in the registry; dropping it leaves.
    #[derive(Debug)]
    pub struct Subscription(u64);

    impl Drop for Subscription {
        fn drop(&mut self) {
            let mut list = WATCHERS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            list.retain(|(id, _, _)| *id != self.0);
            COUNT.store(list.len(), Ordering::Relaxed);
        }
    }

    /// `tx` gets every poke for `device` until the subscription drops.
    pub fn subscribe(device: &str, tx: mpsc::Sender<Event>) -> Subscription {
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let mut list = WATCHERS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        list.push((id, device.to_string(), tx));
        COUNT.store(list.len(), Ordering::Relaxed);
        Subscription(id)
    }

    /// Whether anyone watches any device: one atomic load, for the dispatcher's every call.
    pub fn any() -> bool {
        COUNT.load(Ordering::Relaxed) > 0
    }

    /// Whether anyone watches `device` (its id, as the watcher subscribed with it; a UDID's case
    /// doesn't matter): one atomic load when nobody watches, else one lock and a scan.
    pub fn watched(device: &str) -> bool {
        if !any() {
            return false;
        }
        let list = WATCHERS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        list.iter().any(|(_, d, _)| d.eq_ignore_ascii_case(device))
    }

    /// Tells `device`'s watchers that simee did `cause` on it. A no-op when nobody watches.
    pub fn poke(device: &str, cause: Cause) {
        if !any() {
            return;
        }
        let list = WATCHERS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        for (_, d, tx) in list.iter() {
            if d.eq_ignore_ascii_case(device) {
                // A watcher whose receiver is gone leaves when its subscription drops.
                tx.send(Event::Trigger(cause.clone())).ok();
            }
        }
    }
}

#[cfg(test)]
#[path = "watch_tests.rs"]
mod tests;
