//! A virtual device in the host: `Runtime` runs a prototype spec with no emulator or simulator,
//! for `show`, `patch`, `inspect`, `tap` (by node), `type_text` and `await_event`, and `drawing` and
//! `tap_drawn` for a renderer that draws it (`runtime/drawing.rs`).
//!
//! Time is a fake clock that only `advance` and `await_event` move, so timers are deterministic.
//! What the host cannot run is refused by name with `RunError::Refused` (`request`, `platform`,
//! `scrollTo`, setState values that read a platform, event, link, generated or clock value, data
//! actions that bind an item, index or object, `removeData` with `where`, `emit` with `context`),
//! never skipped: the state a caller sees stays what the spec says it should be.
//!
//! `run` and `tap` are all or nothing: an action that errors, or a state or `/data` write the
//! spec no longer validates with, leaves everything as it was (the Android runtime skips a
//! refused data write and runs the rest; the host stops and says why).
//!
//! Not modeled: `visibleWhen` and `openWhen` (a node under one is listed with `conditional` set
//! and `tap` and `type_text` refuse it), `repeat` (a template is listed once, not per item), `enabledWhen`, `onAppear`, route params, control
//! gestures other than a tap (a switch toggling itself), and the `change` events. The shared
//! action traces are the checked behavior (`tests/action_traces.rs`).

use crate::events::{EventBuffer, EventFilter, PrototypeEvent};
use crate::patch::{PatchOptions, apply_patch};
use crate::pointer::{array_index, pointer_tokens};
use crate::validate::{ValidationError, ValidationOptions, validate_value};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

mod drawing;
pub use drawing::Drawing;

/// The event kinds the host produces: `emit`, a pager's `page_changed`, a stack's `screen_changed`
/// and `dismissed`.
const PRODUCED_EVENTS: &[&str] = &["emit", "page_changed", "screen_changed", "dismissed"];

/// The most timer firings one `advance` runs, so a short period over a long span can't spin.
const MAX_FIRINGS: usize = 100_000;

/// Why the host would not run something.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum RunError {
    /// The spec (or a patched spec) fails validation.
    #[error("spec refused at {}: {}", .0.path, .0.message)]
    Invalid(ValidationError),
    /// The host can't run this by itself: what it is and why.
    #[error("the device-free host can't run {what}: {reason}")]
    Refused { what: String, reason: &'static str },
    /// The action names something the spec doesn't have, or a state of the wrong type.
    #[error("{0}")]
    Action(String),
    /// No visible node has this id or test tag.
    #[error("no visible node `{0}`")]
    NoNode(String),
    /// The node is there but has nothing to run (no `onTap`, not a text field).
    #[error("node `{node}` has no {what}")]
    NoHandler { node: String, what: &'static str },
    /// A `dismiss` ended the prototype; show it again to run more.
    #[error("the prototype was dismissed")]
    Dismissed,
}

fn refuse(what: impl Into<String>, reason: &'static str) -> RunError {
    RunError::Refused { what: what.into(), reason }
}

fn bad(message: impl Into<String>) -> RunError {
    RunError::Action(message.into())
}

/// What a node shows, for `inspect`.
#[derive(Debug, Clone, PartialEq)]
pub struct NodeView {
    pub kind: String,
    pub id: Option<String>,
    pub test_tag: Option<String>,
    /// The `text` (or `label`) with `{state}` placeholders filled from the live state.
    pub text: Option<String>,
    /// The node is under a `visibleWhen` or `openWhen` the host doesn't evaluate: it is listed
    /// as if shown, and a device may hide it. `tap` and `type_text` refuse it.
    pub conditional: bool,
}

/// Everything `inspect` reports.
#[derive(Debug, Clone, PartialEq)]
pub struct Snapshot {
    pub shown: bool,
    pub state: Map<String, Value>,
    pub data: Value,
    pub stacks: BTreeMap<String, Vec<String>>,
    pub pages: BTreeMap<String, i64>,
    pub clock_ms: u64,
    /// The nodes on screen: the top screen of each stack and the current page of each pager.
    pub nodes: Vec<NodeView>,
}

#[derive(Debug, Clone)]
struct Timer {
    id: String,
    seq: u64,
    due: u64,
    every: Option<u64>,
    runs_left: Option<u64>,
    actions: Vec<Value>,
}

/// One spec running in the host.
#[derive(Debug, Clone)]
pub struct Runtime {
    spec: Value,
    state: Map<String, Value>,
    data: Value,
    stacks: BTreeMap<String, Vec<String>>,
    pages: BTreeMap<String, i64>,
    shown: bool,
    clock: u64,
    timers: Vec<Timer>,
    timer_seq: u64,
    events: EventBuffer,
    event_seq: u64,
}

/// A node on screen and whether a condition may hide it.
struct Shown<'a> {
    node: &'a Map<String, Value>,
    conditional: bool,
}

/// A stack's screens and start, or a pager's page count, read from the spec.
struct Structure {
    stacks: BTreeMap<String, (String, Vec<String>)>,
    pagers: BTreeMap<String, (usize, Option<String>)>,
}

const NODE_SKIP_KEYS: &[&str] = &["style", "styleWhen", "window", "theme", "data", "state", "visibleWhen", "semantics"];

fn is_node(object: &Map<String, Value>) -> bool {
    let kinds = crate::contract::contract().raw.pointer("/definitions/node/variants").and_then(Value::as_object);
    object.get("type").and_then(Value::as_str).is_some_and(|t| kinds.is_some_and(|k| k.contains_key(t)))
}

/// Every node under `value`, parents before children, in document order.
fn collect_nodes<'a>(value: &'a Value, out: &mut Vec<&'a Map<String, Value>>) {
    match value {
        Value::Object(object) => {
            if is_node(object) {
                out.push(object);
            }
            for (key, child) in object {
                if !NODE_SKIP_KEYS.contains(&key.as_str()) {
                    collect_nodes(child, out);
                }
            }
        }
        Value::Array(items) => items.iter().for_each(|item| collect_nodes(item, out)),
        _ => {}
    }
}

fn structure(spec: &Value) -> Structure {
    let mut nodes = Vec::new();
    collect_nodes(&spec["root"], &mut nodes);
    let mut found = Structure { stacks: BTreeMap::new(), pagers: BTreeMap::new() };
    for node in nodes {
        let (Some(kind), Some(id)) = (node.get("type").and_then(Value::as_str), node.get("id").and_then(Value::as_str)) else { continue };
        match kind {
            "stack" => {
                let screens = node.get("screens").and_then(Value::as_object).map(|s| s.keys().cloned().collect()).unwrap_or_default();
                let start = node.get("start").and_then(Value::as_str).unwrap_or_default().to_owned();
                found.stacks.insert(id.to_owned(), (start, screens));
            }
            "pager" => {
                let count = node.get("children").and_then(Value::as_array).map_or(0, Vec::len);
                let key = node.get("stateKey").and_then(Value::as_str).map(str::to_owned);
                found.pagers.insert(id.to_owned(), (count, key));
            }
            _ => {}
        }
    }
    found
}

fn number_sum(left: &Value, right: f64, sign: f64) -> Option<Value> {
    let a = left.as_f64()?;
    if let (Some(x), true) = (left.as_i64(), right.fract() == 0.0 && right.abs() < 9e15) {
        return Some(json!(x + (sign * right) as i64));
    }
    Some(json!(a + sign * right))
}

fn string_of(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// `{key}` placeholders filled from `state`; a brace pair that names no state key stays as typed.
fn fill(text: &str, state: &Map<String, Value>) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let tail = &rest[open + 1..];
        match tail.find('}') {
            Some(close) if state.contains_key(&tail[..close]) => {
                out.push_str(&string_of(&state[&tail[..close]]));
                rest = &tail[close + 1..];
            }
            _ => {
                out.push('{');
                rest = tail;
            }
        }
    }
    out.push_str(rest);
    out
}

impl Runtime {
    /// Validates `spec` and shows it: state from `state`, `/data` from `data`, each stack at its
    /// start screen and each pager on page 0.
    pub fn show(spec: Value) -> Result<Self, RunError> {
        validate_value(&spec, &ValidationOptions::default()).map_err(RunError::Invalid)?;
        let state = spec.get("state").and_then(Value::as_object).cloned().unwrap_or_default();
        let data = spec.get("data").cloned().unwrap_or_else(|| json!({}));
        let mut runtime = Self {
            spec,
            state,
            data,
            stacks: BTreeMap::new(),
            pages: BTreeMap::new(),
            shown: true,
            clock: 0,
            timers: Vec::new(),
            timer_seq: 0,
            events: EventBuffer::new(),
            event_seq: 0,
        };
        runtime.resync();
        Ok(runtime)
    }

    /// Rebuilds stack paths and pages after the spec changed: a path or page that still fits is
    /// kept, anything else starts over.
    fn resync(&mut self) {
        let found = structure(&self.spec);
        self.stacks = found
            .stacks
            .iter()
            .map(|(id, (start, screens))| {
                let kept = self.stacks.get(id).filter(|path| path.iter().all(|s| screens.contains(s))).cloned();
                (id.clone(), kept.unwrap_or_else(|| vec![start.clone()]))
            })
            .collect();
        // A pager's page comes from its state key when that holds a number (written back clamped,
        // as the Android runtime's `normalizePagerState` does), else from where it was, else 0.
        let mut pages = BTreeMap::new();
        for (id, (count, key)) in &found.pagers {
            let last = (*count as i64 - 1).max(0);
            let from_state = key.as_ref().and_then(|k| self.state.get(k)).and_then(Value::as_f64).filter(|v| v.is_finite());
            let page = from_state.map_or_else(|| self.pages.get(id).copied().unwrap_or(0), |v| v as i64).clamp(0, last);
            if let (Some(key), true) = (key, from_state.is_some_and(|v| v.fract() == 0.0)) {
                self.state.insert(key.clone(), json!(page));
            }
            pages.insert(id.clone(), page);
        }
        self.pages = pages;
    }

    /// The spec as it stands: `state` and `data` are the live values.
    fn live_spec(&self) -> Value {
        let mut spec = self.spec.clone();
        if let Some(object) = spec.as_object_mut() {
            if object.contains_key("state") || !self.state.is_empty() {
                object.insert("state".into(), Value::Object(self.state.clone()));
            }
            if object.contains_key("data") || self.data.as_object().is_some_and(|d| !d.is_empty()) {
                object.insert("data".into(), self.data.clone());
            }
        }
        spec
    }

    /// Applies a patch (`/data`, `/state`, `replaceNode`) to the live spec and validates the
    /// result; on any error nothing changes.
    pub fn patch(&mut self, ops: &Value) -> Result<(), RunError> {
        if !self.shown {
            return Err(RunError::Dismissed);
        }
        let patched = apply_patch(&self.live_spec(), ops, PatchOptions::default()).map_err(RunError::Invalid)?;
        validate_value(&patched, &ValidationOptions::default()).map_err(RunError::Invalid)?;
        self.state = patched.get("state").and_then(Value::as_object).cloned().unwrap_or_default();
        self.data = patched.get("data").cloned().unwrap_or_else(|| json!({}));
        self.spec = patched;
        self.resync();
        Ok(())
    }

    /// The nodes on screen, parents first: every node-bearing slot of a node (`children`,
    /// `child`, a list's `header` and `footer`, the adaptive slots, as the contract names them),
    /// the top screen of each stack and the current page of each pager.
    fn visible(&self) -> Vec<Shown<'_>> {
        fn walk<'a>(rt: &'a Runtime, value: &'a Value, conditional: bool, out: &mut Vec<Shown<'a>>) {
            match value {
                Value::Array(items) => items.iter().for_each(|item| walk(rt, item, conditional, out)),
                Value::Object(object) if is_node(object) => {
                    let conditional = conditional || object.contains_key("visibleWhen") || object.contains_key("openWhen");
                    out.push(Shown { node: object, conditional });
                    let id = object.get("id").and_then(Value::as_str).unwrap_or_default();
                    match object.get("type").and_then(Value::as_str) {
                        Some("stack") => {
                            if let Some(top) = rt.stacks.get(id).and_then(|p| p.last()) {
                                walk(rt, &object["screens"][top], conditional, out);
                            }
                        }
                        Some("pager") => {
                            let page = rt.pages.get(id).copied().unwrap_or(0) as usize;
                            walk(rt, &object["children"][page], conditional, out);
                        }
                        _ => {
                            for (key, child) in object {
                                if !NODE_SKIP_KEYS.contains(&key.as_str()) {
                                    walk(rt, child, conditional, out);
                                }
                            }
                        }
                    }
                }
                Value::Object(object) => {
                    for (key, child) in object {
                        if !NODE_SKIP_KEYS.contains(&key.as_str()) {
                            walk(rt, child, conditional, out);
                        }
                    }
                }
                _ => {}
            }
        }
        let mut out = Vec::new();
        walk(self, &self.spec["root"], false, &mut out);
        out
    }

    /// What is on screen and what the state is.
    pub fn inspect(&self) -> Snapshot {
        let text = |n: &Map<String, Value>| n.get("text").or_else(|| n.get("label")).and_then(Value::as_str).map(|t| fill(t, &self.state));
        let str_of = |n: &Map<String, Value>, k: &str| n.get(k).and_then(Value::as_str).map(str::to_owned);
        Snapshot {
            shown: self.shown,
            state: self.state.clone(),
            data: self.data.clone(),
            stacks: self.stacks.clone(),
            pages: self.pages.clone(),
            clock_ms: self.clock,
            nodes: self
                .visible()
                .into_iter()
                .map(|Shown { node: n, conditional }| NodeView {
                    conditional,
                    kind: str_of(n, "type").unwrap_or_default(),
                    id: str_of(n, "id"),
                    test_tag: str_of(n, "testTag"),
                    text: text(n),
                })
                .collect(),
        }
    }

    /// The on-screen node with this id or test tag; refused when a condition the host doesn't
    /// evaluate may hide it.
    fn find(&self, node: &str) -> Result<&Map<String, Value>, RunError> {
        let found = self
            .visible()
            .into_iter()
            .find(|s| s.node.get("id").and_then(Value::as_str) == Some(node) || s.node.get("testTag").and_then(Value::as_str) == Some(node))
            .ok_or_else(|| RunError::NoNode(node.to_owned()))?;
        if found.conditional {
            return Err(refuse(format!("node `{node}`"), "it sits under a visibleWhen or openWhen the host doesn't evaluate"));
        }
        Ok(found.node)
    }

    /// Runs `f`; on an error, or when the state or `/data` it wrote no longer validates, nothing
    /// it did is kept.
    fn transact<T>(&mut self, f: impl FnOnce(&mut Self) -> Result<T, RunError>) -> Result<T, RunError> {
        let saved = self.clone();
        let result = f(self).and_then(|value| {
            if self.state != saved.state || self.data != saved.data {
                validate_value(&self.live_spec(), &ValidationOptions::default()).map_err(RunError::Invalid)?;
            }
            Ok(value)
        });
        if result.is_err() {
            *self = saved;
        }
        result
    }

    /// Taps the node with this id or test tag: runs its `onTap` actions in order.
    pub fn tap(&mut self, node: &str) -> Result<(), RunError> {
        if !self.shown {
            return Err(RunError::Dismissed);
        }
        let actions = self
            .find(node)?
            .get("onTap")
            .and_then(Value::as_array)
            .cloned()
            .ok_or_else(|| RunError::NoHandler { node: node.to_owned(), what: "onTap" })?;
        self.run(&actions)
    }

    /// Runs actions as one tap would: all or nothing. An action that errors, or a state write
    /// the spec's controls would not accept, leaves everything as it was.
    pub fn run(&mut self, actions: &[Value]) -> Result<(), RunError> {
        if !self.shown {
            return Err(RunError::Dismissed);
        }
        self.transact(|rt| {
            for action in actions {
                if !rt.shown {
                    break;
                }
                rt.action(action)?;
            }
            Ok(())
        })
    }

    /// Types into the text field with this id or test tag: its `stateKey` becomes `text`,
    /// cut to `maxLength` characters.
    pub fn type_text(&mut self, node: &str, text: &str) -> Result<(), RunError> {
        if !self.shown {
            return Err(RunError::Dismissed);
        }
        let field = self.find(node)?;
        let key = (field.get("type").and_then(Value::as_str) == Some("textField"))
            .then(|| field.get("stateKey").and_then(Value::as_str))
            .flatten();
        let Some(key) = key.map(str::to_owned) else {
            return Err(RunError::NoHandler { node: node.to_owned(), what: "text field state key" });
        };
        let limit = field.get("maxLength").and_then(Value::as_u64).map(|n| n as usize);
        let typed: String = limit.map_or_else(|| text.to_owned(), |n| text.chars().take(n).collect());
        self.transact(|rt| {
            rt.state.insert(key, Value::String(typed));
            Ok(())
        })
    }

    /// Moves the fake clock forward, firing due timers in time order (ties by start order).
    pub fn advance(&mut self, ms: u64) -> Result<(), RunError> {
        let target = self.clock.saturating_add(ms);
        let mut fired = 0;
        while self.shown {
            let Some(next) = self.timers.iter().filter(|t| t.due <= target).min_by_key(|t| (t.due, t.seq)).cloned() else { break };
            fired += 1;
            if fired > MAX_FIRINGS {
                return Err(refuse("this advance", "it would fire more than 100000 timers"));
            }
            self.clock = next.due;
            self.timers.retain(|t| t.id != next.id || t.seq != next.seq);
            let runs_left = next.runs_left.map(|n| n - 1);
            if let (Some(every), true) = (next.every, runs_left != Some(0)) {
                self.timers.push(Timer { due: next.due + every, runs_left, ..next.clone() });
            }
            self.run(&next.actions)?;
        }
        if self.shown {
            self.clock = target;
        }
        Ok(())
    }

    /// The first pending event the filter accepts. When none is pending, the clock runs forward
    /// up to `within_ms`, stopping at the first timer firing that produces one.
    pub fn await_event(&mut self, filter: &EventFilter, within_ms: u64) -> Result<Option<PrototypeEvent>, RunError> {
        if let Some(kind) = filter.kind.as_deref().filter(|k| !PRODUCED_EVENTS.contains(k)) {
            return Err(refuse(format!("waiting for `{kind}` events"), "the host never produces them"));
        }
        // The Android runtime reports state changes as an `emit` named `change`.
        if filter.name.as_deref() == Some("change") {
            return Err(refuse("waiting for `change` events", "the host never produces them"));
        }
        let deadline = self.clock.saturating_add(within_ms);
        loop {
            if let Some(event) = self.events.take(filter) {
                return Ok(Some(event));
            }
            let next = self.timers.iter().map(|t| t.due).filter(|due| *due <= deadline).min();
            let Some(next) = next.filter(|_| self.shown) else {
                self.advance(deadline - self.clock)?;
                return Ok(self.events.take(filter));
            };
            self.advance(next.saturating_sub(self.clock))?;
        }
    }

    fn emit(&mut self, kind: &str, name: Option<String>, payload: Value) {
        self.event_seq += 1;
        self.events.push(PrototypeEvent { sequence: self.event_seq, kind: kind.to_owned(), name, payload });
    }

    fn text(action: &Value, key: &str) -> Result<String, RunError> {
        action.get(key).and_then(Value::as_str).map(str::to_owned).ok_or_else(|| bad(format!("action needs `{key}`")))
    }

    fn action(&mut self, action: &Value) -> Result<(), RunError> {
        let kind = Self::text(action, "type")?;
        match kind.as_str() {
            "setState" => {
                let key = Self::text(action, "key")?;
                let value = action.get("value").cloned().unwrap_or(Value::Null);
                if value.is_object() {
                    let reads = value.as_object().and_then(|o| o.keys().next()).cloned().unwrap_or_default();
                    return Err(refuse(format!("setState reading `{reads}`"), "only literal values run in the host"));
                }
                self.state.insert(key, value);
            }
            "toggle" => {
                let key = Self::text(action, "key")?;
                let Some(Value::Bool(on)) = self.state.get(&key) else {
                    return Err(bad(format!("toggle: state `{key}` is not a boolean")));
                };
                self.state.insert(key, Value::Bool(!on));
            }
            "increment" | "decrement" => {
                let key = Self::text(action, "key")?;
                let by = action.get("by").and_then(Value::as_f64).unwrap_or(1.0);
                let sign = if kind == "increment" { 1.0 } else { -1.0 };
                let next = self
                    .state
                    .get(&key)
                    .and_then(|v| number_sum(v, by, sign))
                    .ok_or_else(|| bad(format!("{kind}: state `{key}` is not a number")))?;
                self.state.insert(key, next);
            }
            "dismiss" => {
                self.shown = false;
                self.timers.clear();
                self.emit("dismissed", None, json!({ "reason": "user" }));
            }
            "hideKeyboard" => {}
            "push" | "replace" | "pop" | "popToRoot" | "setStack" => self.navigate(&kind, action)?,
            "setPage" => self.set_page(action)?,
            "setData" | "appendData" | "prependData" | "removeData" | "upsertData" => self.edit_data(&kind, action)?,
            "startTimer" => {
                let id = Self::text(action, "id")?;
                let after = action.get("afterMs").and_then(Value::as_u64).ok_or_else(|| bad("startTimer needs `afterMs`"))?;
                let actions = action.get("actions").and_then(Value::as_array).cloned().unwrap_or_default();
                self.timers.retain(|t| t.id != id);
                self.timer_seq += 1;
                self.timers.push(Timer {
                    id,
                    seq: self.timer_seq,
                    due: self.clock + after,
                    every: action.get("everyMs").and_then(Value::as_u64),
                    runs_left: action.get("maxRuns").and_then(Value::as_u64),
                    actions,
                });
            }
            "cancelTimer" => {
                let id = Self::text(action, "id")?;
                self.timers.retain(|t| t.id != id);
            }
            "emit" => {
                if action.get("context").is_some() {
                    return Err(refuse("emit with `context`", "its values come from the device's scope"));
                }
                let name = Self::text(action, "name")?;
                self.emit("emit", Some(name), action.get("payload").cloned().unwrap_or(Value::Null));
            }
            "request" => return Err(refuse("a `request` action", "the host makes no network requests")),
            "platform" => return Err(refuse("a `platform` action", "the host has no platform modules")),
            "scrollTo" => return Err(refuse("a `scrollTo` action", "the host does no layout")),
            other => return Err(refuse(format!("a `{other}` action"), "it isn't implemented in the host")),
        }
        Ok(())
    }

    /// A stack action, as the Android runtime does it: an unknown stack or screen changes
    /// nothing, and `screen_changed` (named by the stack) is reported only when the top screen
    /// or the depth changed. Route params aren't carried by the host and are refused.
    fn navigate(&mut self, kind: &str, action: &Value) -> Result<(), RunError> {
        let has_params = |entry: &Value| entry.get("params").and_then(Value::as_object).is_some_and(|p| !p.is_empty());
        if has_params(action) || action.get("path").and_then(Value::as_array).is_some_and(|p| p.iter().any(has_params)) {
            return Err(refuse(format!("a `{kind}` action with route params"), "the host doesn't carry route params"));
        }
        let stack = Self::text(action, "stack")?;
        let found = structure(&self.spec);
        let Some((start, screens)) = found.stacks.get(&stack) else { return Ok(()) };
        let known = |screen: &str| screens.iter().any(|s| s == screen).then(|| screen.to_owned());
        let before = self.stacks.get(&stack).cloned().unwrap_or_else(|| vec![start.clone()]);
        let mut path = before.clone();
        let screen = || known(action.get("screen").and_then(Value::as_str).unwrap_or_default());
        match kind {
            "push" => path.extend(screen()),
            "replace" => {
                if let (Some(screen), Some(last)) = (screen(), path.last_mut()) {
                    *last = screen;
                }
            }
            "pop" => {
                if path.len() > 1 {
                    path.pop();
                }
            }
            "popToRoot" => path.truncate(1),
            _ => {
                let entries = action.get("path").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
                let next: Option<Vec<String>> =
                    entries.iter().map(|e| known(e.get("screen").and_then(Value::as_str).unwrap_or_default())).collect();
                if let Some(next) = next.filter(|n| !n.is_empty() && n.len() <= 32) {
                    path = next;
                }
            }
        }
        let moved = path.last() != before.last() || path.len() != before.len();
        let (screen, depth) = (path.last().cloned().unwrap_or_default(), path.len());
        self.stacks.insert(stack.clone(), path);
        if moved {
            self.emit("screen_changed", Some(stack), json!({ "screen": screen, "depth": depth }));
        }
        Ok(())
    }

    /// `setPage`: an unknown pager changes nothing; the page is clamped, written to the pager's
    /// `stateKey` when it has one, and reported as `page_changed` (named by the pager) when it moved.
    fn set_page(&mut self, action: &Value) -> Result<(), RunError> {
        let pager = Self::text(action, "pager")?;
        let Some((count, key)) = structure(&self.spec).pagers.get(&pager).cloned() else { return Ok(()) };
        let current = self.pages.get(&pager).copied().unwrap_or(0);
        let want = match action.get("page") {
            Some(Value::String(s)) if s == "next" => current + 1,
            Some(Value::String(s)) if s == "prev" => current - 1,
            Some(n) => n.as_i64().ok_or_else(|| bad("setPage `page` is not next, prev or an index"))?,
            None => return Err(bad("setPage needs `page`")),
        };
        let page = want.clamp(0, (count as i64 - 1).max(0));
        if page == current {
            return Ok(());
        }
        if let Some(key) = key {
            self.state.insert(key, json!(page));
        }
        self.pages.insert(pager.clone(), page);
        self.emit("page_changed", Some(pager), json!(page));
        Ok(())
    }

    /// The literal a data action writes: `{value}`, `{state}` or `{data}`; anything bound to an
    /// item, index or object is refused.
    fn data_value(&self, action: &Value) -> Result<Value, RunError> {
        let spec = action.get("value").and_then(Value::as_object).ok_or_else(|| bad("data action needs `value`"))?;
        match spec.iter().next() {
            Some((k, v)) if k == "value" => Ok(v.clone()),
            Some((k, v)) if k == "state" => {
                self.state.get(v.as_str().unwrap_or_default()).cloned().ok_or_else(|| bad(format!("no state key {v}")))
            }
            Some((k, v)) if k == "data" => crate::pointer::resolve_pointer(&self.data, v.as_str().unwrap_or_default())
                .cloned()
                .ok_or_else(|| bad(format!("no data at {v}"))),
            other => Err(refuse(
                format!("a data action value of `{}`", other.map_or("", |(k, _)| k.as_str())),
                "only value, state and data bindings run in the host",
            )),
        }
    }

    fn edit_data(&mut self, kind: &str, action: &Value) -> Result<(), RunError> {
        if action.get("where").is_some() {
            return Err(refuse("`where` on a data action", "row matching isn't implemented in the host"));
        }
        let path = Self::text(action, "path")?;
        let mut tokens = pointer_tokens(&path);
        if tokens.first().map(String::as_str) != Some("data") {
            return Err(bad(format!("data path `{path}` must start with /data")));
        }
        tokens.remove(0);
        let value = if kind == "removeData" { Value::Null } else { self.data_value(action)? };
        let missing = || bad(format!("nothing at {path}"));
        if tokens.is_empty() {
            return Err(bad("data actions need a path below /data"));
        }
        if matches!(kind, "setData" | "removeData") {
            let (last, parents) = tokens.split_last().ok_or_else(missing)?;
            let parent = descend(&mut self.data, parents).ok_or_else(missing)?;
            match (parent, kind) {
                (Value::Object(map), "setData") => {
                    map.insert(last.clone(), value);
                }
                (Value::Object(map), _) => {
                    map.remove(last).ok_or_else(missing)?;
                }
                (Value::Array(items), _) => {
                    let at = array_index(last).filter(|i| *i < items.len()).ok_or_else(missing)?;
                    if kind == "setData" {
                        items[at] = value;
                    } else {
                        items.remove(at);
                    }
                }
                _ => return Err(missing()),
            }
            return Ok(());
        }
        let Some(Value::Array(rows)) = descend(&mut self.data, &tokens) else { return Err(bad(format!("{path} is not an array"))) };
        match kind {
            "appendData" => rows.push(value),
            "prependData" => rows.insert(0, value),
            _ => {
                let key = Self::text(action, "key")?;
                let wanted =
                    crate::pointer::resolve_pointer(&value, &key).cloned().ok_or_else(|| bad(format!("the row has nothing at {key}")))?;
                let same = |row: &Value| crate::pointer::resolve_pointer(row, &key).is_some_and(|k| crate::json::json_equal(k, &wanted));
                match rows.iter().position(same) {
                    Some(at) => rows[at] = value,
                    None => rows.push(value),
                }
            }
        }
        Ok(())
    }
}

fn descend<'a>(mut at: &'a mut Value, tokens: &[String]) -> Option<&'a mut Value> {
    for token in tokens {
        at = match at {
            Value::Object(map) => map.get_mut(token)?,
            Value::Array(items) => items.get_mut(array_index(token)?)?,
            _ => return None,
        };
    }
    Some(at)
}
