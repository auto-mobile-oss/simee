//! The observe/watch wire format, v1 (`docs/observe.md`, #2113), and the transport of Android's
//! reader (#2104), `crates/sim-android/native/SimeeUi.java`, which speaks it. `sim_android::ui`
//! runs that server and is its client.
//!
//! - Transport: a frame is a 4-byte big-endian length, then that many bytes of UTF-8 JSON, both
//!   ways ([`FrameReader`], [`encode_frame`]). Requests are `{"op": ...}` ([`Request`]).
//! - What the reader answers ([`Message`]): v1 frames, told apart by `frame`: an observe frame
//!   (the envelope, [`ObserveFrame`]) or a diff frame ([`DiffFrame`]); and the reader's own
//!   replies, told apart by `t`: `error {code, msg}`, `pong {up}`, `unwatched`, `released`, and
//!   `acted {accepted, offered?}` (the answer to `act` and `global`, [`super::act`]). The
//!   reader fills every envelope field but the two only the host knows, `device` and
//!   `captured_ns`, which the client stamps on receipt.
//! - Hashing ([`window_hash`]): each window's structural hash, FNV-1a 64 over the byte stream
//!   `docs/observe.md` "Hashing" defines ([`canonical_bytes`]). The Java server computes it the
//!   same way; a receiver recomputes it to check the tree it built from diffs.
//! - Applying diffs ([`Frame`]): what a receiver holds, and the nine steps of "Applying a diff".
//!   [`Frame::diff`] is the reference sender: applying its result to `self` gives `next`.
//!
//! A [`Frame`] keeps windows' and nodes' fields as the JSON they arrived as, so it hashes exactly
//! what the sender sent; [`ObserveFrame`] is the typed view of one.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value, json};

use super::keyboard::{self, Keyboard, KeyboardWindow, View};
use super::{A11yNode, Bounds, Role};

/// The abstract socket the server listens on (`adb forward tcp:0 localabstract:simee-ui`).
pub const SOCKET: &str = "simee-ui";
/// The largest frame either side sends or accepts, 64 MiB. A screen is usually tens to hundreds of
/// kilobytes; the room above that is for text-heavy trees (a long web page's nodes), and a length
/// past it means the peer isn't speaking this protocol.
pub const MAX_FRAME: usize = 64 << 20;
/// The format version every frame carries in `wire`.
pub const WIRE: u32 = 1;

/// A window's hashed fields (`docs/observe.md` "Hashing"): not `id`, not `hash`.
pub const WINDOW_HASHED: [&str; 11] = ["kind", "pid", "app", "bounds", "display", "layer", "active", "focused", "title", "pip", "root"];
/// A node's hashed fields: not `id`, `order` or a diff's `child_keys`.
pub const NODE_HASHED: [&str; 16] = [
    "key",
    "role",
    "label",
    "value",
    "hint",
    "identifier",
    "bounds",
    "enabled",
    "focusable",
    "focused",
    "selected",
    "checked",
    "heading",
    "actions",
    "native",
    "children",
];

// ---- Frames ---------------------------------------------------------------------------------

/// `body` as one frame; refused past [`MAX_FRAME`], which no reader would accept.
pub fn encode_frame(body: &[u8]) -> Result<Vec<u8>, String> {
    if body.len() > MAX_FRAME {
        return Err(format!("a frame of {} bytes; the largest is {MAX_FRAME}", body.len()));
    }
    Ok(frame_of(body))
}

/// `body` (at most [`MAX_FRAME`] bytes, so its length fits the 4-byte prefix) as one frame.
fn frame_of(body: &[u8]) -> Vec<u8> {
    let len = u32::try_from(body.len()).unwrap_or(u32::MAX);
    let mut out = Vec::with_capacity(4 + body.len());
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(body);
    out
}

/// Splits a byte stream into frames, however the bytes arrive.
#[derive(Debug, Default)]
pub struct FrameReader {
    buf: Vec<u8>,
}

impl FrameReader {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds bytes read from the stream.
    pub fn push(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    /// The next whole frame's body; `None` until one has arrived. A length past [`MAX_FRAME`] is
    /// an error: the stream isn't this protocol.
    pub fn next_frame(&mut self) -> Result<Option<Vec<u8>>, String> {
        let Some(head) = self.buf.get(..4) else { return Ok(None) };
        let len = u32::from_be_bytes([head[0], head[1], head[2], head[3]]) as usize;
        if len > MAX_FRAME {
            return Err(format!("a frame of {len} bytes; the largest is {MAX_FRAME}: the peer isn't the simee-ui server"));
        }
        if self.buf.len() < 4 + len {
            return Ok(None);
        }
        let body = self.buf[4..4 + len].to_vec();
        self.buf.drain(..4 + len);
        Ok(Some(body))
    }

    /// Bytes held that aren't a whole frame yet.
    pub fn pending(&self) -> usize {
        self.buf.len()
    }
}

// ---- Requests and messages --------------------------------------------------------------------

/// What a client asks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Request {
    /// One observe frame.
    Observe,
    /// An observe frame now, then a diff frame after each settled change.
    Watch,
    /// Stop the diffs (the connection stays).
    Unwatch,
    Ping,
    /// Disconnect UiAutomation and exit, so another client (uiautomator, a test) can connect.
    Release,
}

impl Request {
    pub fn op(self) -> &'static str {
        match self {
            Request::Observe => "observe",
            Request::Watch => "watch",
            Request::Unwatch => "unwatch",
            Request::Ping => "ping",
            Request::Release => "release",
        }
    }

    /// The request as a frame.
    pub fn frame(self) -> Vec<u8> {
        // A request is a few bytes, far under the limit.
        frame_of(json!({ "op": self.op() }).to_string().as_bytes())
    }
}

/// One frame from the reader.
#[derive(Clone, Debug, PartialEq)]
pub enum Message {
    /// An observe frame, as the JSON it arrived as (what [`Frame::new`] takes, so nothing the
    /// sender hashed is lost to a typed round trip); [`ObserveFrame::from_value`] reads it.
    Observe(Value),
    Diff(Box<DiffFrame>),
    /// `code`: `busy` (another UiAutomation client holds the connection), `extract`, `timeout`
    /// (the watch thread didn't take a `watch`), `bad_request`, or (to `act`) `stale`: the window
    /// or the node key is gone.
    Error {
        code: String,
        msg: String,
    },
    Pong {
        up: u64,
    },
    Unwatched,
    Released,
    /// The answer to an `act` or a `global` request ([`super::act`]).
    Acted(super::act::Acted),
    /// A transient UI event (#3048), pushed to watchers as it happens: `{"t": "event", "type",
    /// ...}` as it arrived, which `sim_core::ui_events::from_android` reads.
    Event(Value),
}

#[derive(Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
enum Reply {
    Error { code: String, msg: String },
    Pong { up: u64 },
    Unwatched,
    Released,
    Acted { accepted: bool, offered: Option<bool> },
}

/// The deepest JSON nesting a frame body or an API answer carrying a tree may have: a tree `MAX_TREE_DEPTH` levels down is a node
/// object and its `children` array per level, with the envelope, a window and a node's `native`
/// around it. A body nested deeper than this is refused before it is parsed.
const MAX_JSON_DEPTH: usize = 2 * MAX_TREE_DEPTH + 32;

/// `automobile::MAX_DEPTH`, the deepest level the reader sends a node at.
const MAX_TREE_DEPTH: usize = super::automobile::MAX_DEPTH;

/// `body` as JSON, past serde_json's nesting limit of 128 (a tree 100 levels down is about 210
/// deep) but within `MAX_JSON_DEPTH`, which a scan of the bytes checks first so the parser's
/// recursion stays bounded for a peer that sends more.
pub fn parse_json(body: &[u8]) -> Result<Value, String> {
    let (mut depth, mut deepest, mut in_string, mut escaped) = (0usize, 0usize, false, false);
    for &b in body {
        if in_string {
            match (escaped, b) {
                (true, _) => escaped = false,
                (false, b'\\') => escaped = true,
                (false, b'"') => in_string = false,
                _ => {}
            }
            continue;
        }
        match b {
            b'"' => in_string = true,
            b'{' | b'[' => {
                depth += 1;
                deepest = deepest.max(depth);
            }
            b'}' | b']' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    if deepest > MAX_JSON_DEPTH {
        return Err(format!("JSON nested {deepest} levels deep; the limit is {MAX_JSON_DEPTH}"));
    }
    let mut de = serde_json::Deserializer::from_slice(body);
    de.disable_recursion_limit();
    let value = Value::deserialize(&mut de).map_err(|e| e.to_string())?;
    de.end().map_err(|e| e.to_string())?;
    Ok(value)
}

impl Message {
    pub fn parse(body: &[u8]) -> Result<Message, String> {
        let bad = |e: &dyn std::fmt::Display| format!("the simee-ui server sent a frame this client can't read: {e}");
        let value = parse_json(body).map_err(|e| bad(&e))?;
        if let Some(kind) = value.get("frame").and_then(Value::as_str) {
            let wire = value.get("wire").and_then(Value::as_u64);
            if wire != Some(u64::from(WIRE)) {
                return Err(bad(&format!("wire version {wire:?}; this client reads {WIRE}")));
            }
            return match kind {
                "observe" => Ok(Message::Observe(value)),
                "diff" => serde_json::from_value(value).map(|d| Message::Diff(Box::new(d))).map_err(|e| bad(&e)),
                other => Err(bad(&format!("an unknown frame `{other}`"))),
            };
        }
        if value.get("t").and_then(Value::as_str) == Some("event") {
            return Ok(Message::Event(value));
        }
        Ok(match serde_json::from_value(value).map_err(|e| bad(&e))? {
            Reply::Error { code, msg } => Message::Error { code, msg },
            Reply::Pong { up } => Message::Pong { up },
            Reply::Unwatched => Message::Unwatched,
            Reply::Released => Message::Released,
            Reply::Acted { accepted, offered } => Message::Acted(super::act::Acted { accepted, offered }),
        })
    }
}

// ---- The typed frames -------------------------------------------------------------------------

/// One display that has windows.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Display {
    pub id: i64,
    /// Size in pixels as the display is turned.
    pub width: i32,
    pub height: i32,
    /// Pixels per point: Android's density in dpi over 160.
    pub scale: f64,
    /// Clockwise quarter turns of the content from the display's natural orientation, 0 to 3.
    pub rotation: u8,
}

/// A read that failed (iOS: an app or SpringBoard whose accessibility server didn't answer, or the
/// interface orientation); the other processes' windows are still in the frame.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadError {
    /// The process whose read failed; `None` for a read that isn't one process's (the interface
    /// orientation).
    #[serde(default)]
    pub pid: Option<i64>,
    /// The process's bundle id, when the helper knows it.
    #[serde(default)]
    pub app: Option<String>,
    /// The reader's reason.
    pub error: String,
}

/// The node with input focus.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Focus {
    pub window: i64,
    pub node: String,
}

/// A node: `A11yNode`'s fields plus `key`. `id` (the path in its window) and `order` (its
/// pre-order position in its window) come in observe frames only.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Node {
    pub key: String,
    #[serde(default)]
    pub id: String,
    pub role: Role,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub value: Option<String>,
    #[serde(default)]
    pub hint: Option<String>,
    #[serde(default)]
    pub identifier: Option<String>,
    #[serde(default)]
    pub bounds: Option<Bounds>,
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub focusable: Option<bool>,
    #[serde(default)]
    pub focused: Option<bool>,
    #[serde(default)]
    pub selected: Option<bool>,
    #[serde(default)]
    pub checked: Option<bool>,
    #[serde(default)]
    pub heading: Option<bool>,
    #[serde(default)]
    pub actions: Vec<String>,
    #[serde(default)]
    pub order: u32,
    /// Platform-only fields: Android's `flags`, `text`, `desc`, `class`... (`docs/observe.md`).
    #[serde(default)]
    pub native: BTreeMap<String, Value>,
    #[serde(default)]
    pub children: Vec<Node>,
}

impl Node {
    /// This node and every node below it, pre-order.
    pub fn walk(&self) -> Vec<&Node> {
        let mut out = vec![self];
        for c in &self.children {
            out.extend(c.walk());
        }
        out
    }
}

/// A window and its tree.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Window {
    pub id: i64,
    /// `app`, `system`, `keyboard`, `alert`, `status_bar` or `overlay`.
    pub kind: String,
    #[serde(default)]
    pub pid: Option<i64>,
    /// The package (Android) or bundle id (iOS) of its content.
    #[serde(default)]
    pub app: Option<String>,
    pub bounds: Bounds,
    pub display: i64,
    pub layer: i64,
    pub active: bool,
    pub focused: bool,
    #[serde(default)]
    pub title: Option<String>,
    pub pip: bool,
    /// Why the reader left part of this window's tree out (`max_depth`, `max_nodes`,
    /// `max_children`, `root_timeout`, `window_list_timeout`); empty when it read all of it. Sent, not hashed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub truncation: Vec<String>,
    pub hash: String,
    #[serde(default)]
    pub root: Option<Node>,
}

/// The envelope: every window on every display, topmost first.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ObserveFrame {
    pub wire: u32,
    /// `observe`.
    pub frame: String,
    pub platform: String,
    #[serde(default)]
    pub device: String,
    pub epoch: String,
    pub seq: u64,
    #[serde(default)]
    pub captured_ns: u64,
    pub device_uptime_ms: u64,
    pub source: String,
    pub read_ms: u64,
    /// iOS: whether the device's automation mode was on at the read (`ios_automation`). Absent on
    /// Android, which has no such switch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub automation: Option<bool>,
    pub displays: Vec<Display>,
    #[serde(default)]
    pub focus: Option<Focus>,
    /// iOS: the processes whose read failed, empty when none did. Absent on Android.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<ReadError>,
    /// The software keyboard's state (`keyboard`, #2431); absent from a reader that predates it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keyboard: Option<Keyboard>,
    pub windows: Vec<Window>,
}

impl ObserveFrame {
    pub fn from_value(value: &Value) -> Result<ObserveFrame, String> {
        ObserveFrame::deserialize(value).map_err(|e| format!("an observe frame this client can't read: {e}"))
    }

    /// `display`'s screen as one accessibility tree in the shape `uiautomator::parse` gives (#2114),
    /// so `a11y_tree` and the readers above it can read through the resident reader while it holds
    /// the device's one UiAutomation connection. The nodes kept are AutoMobile's
    /// ([`super::automobile`], `docs/observe.md` "The tree read through the reader"), for a device
    /// at `api` (`None`: unknown, the API 30+ rules).
    ///
    /// The windows are AutoMobile's `windowsForDisplay`: every window on `display` with a root, and
    /// on display 0 while one of its windows is focused or active, the keyboard and SystemUI
    /// windows of the other displays too. Each window's tree is [`super::automobile::extract`]ed
    /// against the display's size within one [`super::automobile::Budget`] and
    /// [`super::automobile::optimize_window_root`]ed; with more than one window left,
    /// [`super::automobile::occlude`] drops the nodes later windows cover. Then each window's tree
    /// is [`super::automobile::clip_to_window`]ped to its window, which AutoMobile doesn't do, so a
    /// root that overstates its window can't take the pixels of the windows below. The window
    /// roots go under a synthetic `application` root bottom window first (layer, then id), so the
    /// topmost is the last child, as hit-testing reads them.
    ///
    /// The root's bounds are the windows' union; its `native` holds the display's `rotation`, the
    /// `package` of AutoMobile's primary window ([`super::automobile::primary_window`], else the
    /// active window) and, when the budget stopped the read, its `truncation` reasons. Each window
    /// root's `native` holds its window's `window_kind` (`app`, `keyboard`, `system`...) and, when
    /// it has none, its window's app as `package`. Ids and reading order are numbered anew
    /// (`finish_windows`): an observe frame's `key`s aren't kept.
    pub fn a11y_tree(&self, display: i64, api: Option<u32>) -> A11yNode {
        use super::automobile::{self as am, Captured, Rules, WindowMeta};
        let rules = Rules::for_api(api);
        let mut root = A11yNode::new(Role::Application);
        let shown = self.displays.iter().find(|d| d.id == display);
        if let Some(d) = shown {
            root.native.insert("rotation".into(), json!(d.rotation.to_string()));
        }
        let screen = shown.map(|d| (d.width, d.height));
        // Frame order, as the framework listed them.
        let mut on: Vec<&Window> = self.windows.iter().filter(|w| w.display == display).collect();
        if display == 0 && on.iter().any(|w| w.focused || w.active) {
            let overlays = self
                .windows
                .iter()
                .filter(|w| w.display != display && (w.kind == "keyboard" || w.app.as_deref() == Some("com.android.systemui")));
            on.extend(overlays);
        }
        let mut seen = HashSet::new();
        on.retain(|w| seen.insert(w.id));
        let meta: Vec<WindowMeta> = on
            .iter()
            .map(|w| WindowMeta {
                id: w.id,
                app: w.kind == "app" || w.kind == "alert",
                keyboard: w.kind == "keyboard",
                layer: w.layer,
                has_root: w.root.is_some(),
                focused: w.focused,
                active: w.active,
            })
            .collect();
        let primary = am::primary_window(&meta);
        // One budget for the read, a slot per window and one for the active window's fallback
        // read (`reserveFallback`), which simee never makes: its reservation only holds nodes back
        // from the windows before it, as in AutoMobile.
        let fallback = on.iter().any(|w| w.active && w.root.is_some()) && !(on.len() == 1 && Some(on[0].id) == primary);
        let mut budget = am::Budget::new(on.len() + usize::from(fallback));
        let mut captured: Vec<Captured> = on
            .iter()
            .filter_map(|w| {
                budget.open_scope(true);
                let tree = w.root.as_ref()?.to_a11y();
                let mut tree = am::optimize_window_root(am::extract_within(&tree, screen, rules, &mut budget, 0)?, rules)?;
                // After pruning, so a root that gave way (below API 30) or a bare wrapper over
                // several still names its window's app and kind.
                if let Some(app) = &w.app {
                    tree.native.entry("package".to_owned()).or_insert_with(|| json!(app));
                }
                tree.native.insert("window_kind".into(), json!(w.kind));
                Some(Captured { id: w.id, layer: w.layer, keyboard: w.kind == "keyboard", bounds: Some(w.bounds), tree })
            })
            .collect();
        am::occlude(&mut captured);
        for c in &mut captured {
            if let Some(bounds) = c.bounds {
                am::clip_to_window(&mut c.tree, bounds);
            }
        }
        let main = |id: Option<i64>| captured.iter().find(|c| Some(c.id) == id).and_then(|c| c.tree.native.get("package").cloned());
        let package = main(primary).or_else(|| main(on.iter().find(|w| w.active).map(|w| w.id)));
        captured.sort_by_key(|c| (c.layer, c.id));
        root.children = captured.into_iter().map(|c| c.tree).collect();
        root.bounds = super::uiautomator::union(&root.children);
        if let Some(package) = package {
            root.native.insert("package".into(), package);
        }
        // The host's own budget over the reader's tree, and what the reader itself cut.
        let mut reasons: std::collections::BTreeSet<&str> = budget.reasons().into_iter().collect();
        reasons.extend(on.iter().flat_map(|w| w.truncation.iter().map(String::as_str)));
        let reasons: Vec<&str> = reasons.into_iter().collect();
        if !reasons.is_empty() {
            root.native.insert("truncation".into(), json!(reasons));
        }
        super::finish_windows(&mut root);
        root
    }
}

impl Node {
    /// This node and its subtree as the shared model: the same fields without `key`.
    pub fn to_a11y(&self) -> A11yNode {
        let mut n = A11yNode::new(self.role);
        n.label = self.label.clone();
        n.value = self.value.clone();
        n.hint = self.hint.clone();
        n.identifier = self.identifier.clone();
        n.bounds = self.bounds;
        n.enabled = self.enabled;
        n.focusable = self.focusable;
        n.focused = self.focused;
        n.selected = self.selected;
        n.checked = self.checked;
        n.heading = self.heading;
        n.actions = self.actions.clone();
        n.native = self.native.clone();
        n.children = self.children.iter().map(Node::to_a11y).collect();
        n
    }
}

/// An add, update or remove of one node of a window that stays. A node payload is the node's
/// fields without `key`, `id`, `order` or `children`, plus `child_keys`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Op {
    Add { key: String, node: Map<String, Value> },
    Update { key: String, node: Map<String, Value> },
    Remove { key: String },
}

impl Op {
    pub fn key(&self) -> &str {
        match self {
            Op::Add { key, .. } | Op::Update { key, .. } | Op::Remove { key } => key,
        }
    }
}

/// A window that stays and changed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WindowChange {
    pub id: i64,
    /// The window's hash after the change.
    pub hash: String,
    /// Every own field but `id`, `hash` and `root`, plus `root`: its root's key or null. Present
    /// only when one of them changed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<Map<String, Value>>,
    #[serde(default)]
    pub ops: Vec<Op>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct WindowChanges {
    /// Whole windows; an id the receiver holds replaces that window.
    #[serde(default)]
    pub added: Vec<Map<String, Value>>,
    #[serde(default)]
    pub removed: Vec<i64>,
    #[serde(default)]
    pub changed: Vec<WindowChange>,
}

/// A diff frame: from the read `base_seq` to the read `seq`, in one epoch.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DiffFrame {
    pub wire: u32,
    /// `diff`.
    pub frame: String,
    pub epoch: String,
    pub seq: u64,
    pub base_seq: u64,
    #[serde(default)]
    pub captured_ns: u64,
    #[serde(default)]
    pub device_uptime_ms: u64,
    #[serde(default)]
    pub read_ms: u64,
    /// iOS: whether automation mode was on at the read, on every diff as on every observe frame.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub automation: Option<bool>,
    /// iOS: what led to the read (`watch::Causes`'s entries, each with its `source` and `count`);
    /// absent when the reader doesn't say. Not a change by itself, and not applied.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub causes: Option<Vec<Value>>,
    pub windows: WindowChanges,
    /// Every window id, topmost first; present when it changed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order: Option<Vec<i64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub displays: Option<Vec<Display>>,
    /// Absent: unchanged. `Some(None)` (JSON null): no node has input focus now.
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "present")]
    pub focus: Option<Option<Focus>>,
    /// iOS: the processes whose read failed now (empty: none), present when the list changed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub errors: Option<Vec<ReadError>>,
    /// The keyboard's state (#2431); present when it changed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keyboard: Option<Keyboard>,
}

/// A member that is there, null included, is `Some`; an absent one is the `default` `None`.
fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

impl DiffFrame {
    /// Whether it changes nothing but the read it names.
    pub fn is_empty(&self) -> bool {
        let w = &self.windows;
        w.added.is_empty()
            && w.removed.is_empty()
            && w.changed.is_empty()
            && self.order.is_none()
            && self.displays.is_none()
            && self.focus.is_none()
            && self.errors.is_none()
            && self.keyboard.is_none()
    }
}

// ---- Hashing ----------------------------------------------------------------------------------

/// FNV-1a 64's standard offset basis and prime.
pub const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
pub const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

/// FNV-1a, 64 bits, from the standard offset basis.
pub fn fnv1a64(bytes: &[u8]) -> u64 {
    bytes.iter().fold(FNV_OFFSET, |h, b| (h ^ u64::from(*b)).wrapping_mul(FNV_PRIME))
}

/// `value` as `docs/observe.md` "Hashing" writes it: a tag byte and a payload per part, objects'
/// members sorted by name with null members left out, numbers as big-endian binary64.
pub fn canonical_bytes(value: &Value) -> Vec<u8> {
    let mut out = Vec::new();
    write_canonical(value, &mut out);
    out
}

fn write_len(len: usize, out: &mut Vec<u8>) {
    out.extend_from_slice(&u32::try_from(len).unwrap_or(u32::MAX).to_be_bytes());
}

fn write_str(s: &str, out: &mut Vec<u8>) {
    out.push(b's');
    write_len(s.len(), out);
    out.extend_from_slice(s.as_bytes());
}

fn write_canonical(value: &Value, out: &mut Vec<u8>) {
    match value {
        Value::Null => out.push(b'n'),
        Value::Bool(b) => out.push(if *b { b't' } else { b'f' }),
        Value::Number(n) => {
            let d = n.as_f64().unwrap_or(0.0);
            // -0 is written as 0.
            let d = if d == 0.0 { 0.0 } else { d };
            out.push(b'd');
            out.extend_from_slice(&d.to_bits().to_be_bytes());
        }
        Value::String(s) => write_str(s, out),
        Value::Array(items) => {
            out.push(b'a');
            write_len(items.len(), out);
            for item in items {
                write_canonical(item, out);
            }
        }
        Value::Object(members) => {
            let mut kept: Vec<(&String, &Value)> = members.iter().filter(|(_, v)| !v.is_null()).collect();
            kept.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
            out.push(b'o');
            write_len(kept.len(), out);
            for (name, v) in kept {
                write_str(name, out);
                write_canonical(v, out);
            }
        }
    }
}

/// FNV-1a 64 of `value`'s canonical bytes, as 16 lowercase hex digits.
pub fn hash_hex(value: &Value) -> String {
    format!("{:016x}", fnv1a64(&canonical_bytes(value)))
}

/// The value a window's hash is taken over: its hashed fields, and each node's.
pub fn window_hash_input(window: &Value) -> Value {
    let Some(w) = window.as_object() else { return window.clone() };
    let mut out = Map::new();
    for name in WINDOW_HASHED {
        if let Some(v) = w.get(name) {
            out.insert(name.to_owned(), if name == "root" { node_hash_input(v) } else { v.clone() });
        }
    }
    Value::Object(out)
}

fn node_hash_input(node: &Value) -> Value {
    let Some(n) = node.as_object() else { return node.clone() };
    let mut out = Map::new();
    for name in NODE_HASHED {
        let v = match (name, n.get(name)) {
            ("children", Some(Value::Array(kids))) => Value::Array(kids.iter().map(node_hash_input).collect()),
            // A leaf may leave `children` out (or null): it hashes as `[]`, what a receiver rebuilds.
            ("children", None | Some(Value::Null)) => Value::Array(Vec::new()),
            (_, Some(v)) => v.clone(),
            (_, None) => continue,
        };
        out.insert(name.to_owned(), v);
    }
    Value::Object(out)
}

/// A window's hash (`hash` in an observe frame and a diff), from the window as JSON.
pub fn window_hash(window: &Value) -> String {
    let mut out = Vec::new();
    write_window_hash_input(window, &mut out);
    format!("{:016x}", fnv1a64(&out))
}

/// What [`canonical_bytes`] of [`window_hash_input`] gives, written straight from `window`.
fn write_window_hash_input(window: &Value, out: &mut Vec<u8>) {
    let Some(w) = window.as_object() else { return write_canonical(window, out) };
    let mut parts: Vec<(&str, &Value)> =
        WINDOW_HASHED.iter().filter_map(|name| w.get(*name).map(|v| (*name, v))).filter(|(_, v)| !v.is_null()).collect();
    parts.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
    out.push(b'o');
    write_len(parts.len(), out);
    for (name, v) in parts {
        write_str(name, out);
        if name == "root" {
            write_node_hash_input(v, out);
        } else {
            write_canonical(v, out);
        }
    }
}

/// What [`canonical_bytes`] of `node_hash_input(node)` gives, written straight from `node`.
fn write_node_hash_input(node: &Value, out: &mut Vec<u8>) {
    let Some(n) = node.as_object() else { return write_canonical(node, out) };
    let mut parts: Vec<(&str, Option<&Value>)> = NODE_HASHED
        .iter()
        .filter_map(|name| match (*name, n.get(*name)) {
            // `None` stands for the `[]` a leaf without `children` hashes as.
            ("children", None | Some(Value::Null)) => Some((*name, None)),
            (_, Some(v)) if !v.is_null() => Some((*name, Some(v))),
            _ => None,
        })
        .collect();
    parts.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
    out.push(b'o');
    write_len(parts.len(), out);
    for (name, v) in parts {
        write_str(name, out);
        match (name, v) {
            (_, None) => {
                out.push(b'a');
                write_len(0, out);
            }
            ("children", Some(Value::Array(kids))) => {
                out.push(b'a');
                write_len(kids.len(), out);
                for k in kids {
                    write_node_hash_input(k, out);
                }
            }
            (_, Some(v)) => write_canonical(v, out),
        }
    }
}

// ---- The receiver -----------------------------------------------------------------------------

/// A window's members that aren't its own fields.
const NOT_WINDOW_FIELDS: [&str; 3] = ["id", "hash", "root"];
/// A node's members that aren't its own fields.
const NOT_NODE_FIELDS: [&str; 5] = ["key", "id", "order", "children", "child_keys"];

fn without(members: &Map<String, Value>, names: &[&str]) -> Map<String, Value> {
    members.iter().filter(|(k, _)| !names.contains(&k.as_str())).map(|(k, v)| (k.clone(), v.clone())).collect()
}

#[derive(Clone, Debug, PartialEq)]
struct HeldNode {
    fields: Map<String, Value>,
    child_keys: Vec<String>,
}

impl HeldNode {
    /// An op's node: its fields and `child_keys`.
    fn from_op(key: &str, node: &Map<String, Value>) -> Result<HeldNode, String> {
        let child_keys = match node.get("child_keys") {
            Some(Value::Array(keys)) => keys
                .iter()
                .map(|k| k.as_str().map(str::to_owned))
                .collect::<Option<Vec<_>>>()
                .ok_or_else(|| format!("node {key}'s child_keys aren't strings"))?,
            _ => return Err(format!("node {key} has no child_keys")),
        };
        Ok(HeldNode { fields: without(node, &NOT_NODE_FIELDS), child_keys })
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Held {
    /// Own fields: every member but `id`, `hash` and `root`.
    fields: Map<String, Value>,
    root: Option<String>,
    nodes: HashMap<String, HeldNode>,
    /// The hash the sender gave.
    hash: String,
}

impl Held {
    /// A whole window, as an observe frame or a diff's `added` carries it.
    fn from_window(w: &Map<String, Value>) -> Result<(i64, Held), String> {
        let id = w.get("id").and_then(Value::as_i64).ok_or("a window without an integer id")?;
        let hash = w.get("hash").and_then(Value::as_str).unwrap_or_default().to_owned();
        let mut nodes = HashMap::new();
        let root = match w.get("root") {
            None | Some(Value::Null) => None,
            Some(r) => Some(index(r, id, &mut nodes)?),
        };
        Ok((id, Held { fields: without(w, &NOT_WINDOW_FIELDS), root, nodes, hash }))
    }

    /// The node `key` and its subtree as JSON; with a `path`, each node's `id` (its path) and
    /// `order` (counted in `next`) too.
    fn tree(&self, key: &str, path: Option<String>, next: &mut u32) -> Value {
        let Some(n) = self.nodes.get(key) else { return Value::Null };
        let mut out = n.fields.clone();
        out.insert("key".into(), json!(key));
        if let Some(p) = &path {
            out.insert("id".into(), json!(p));
            out.insert("order".into(), json!(*next));
            *next += 1;
        }
        let kids = n.child_keys.iter().enumerate().map(|(i, k)| self.tree(k, path.as_ref().map(|p| format!("{p}.{i}")), next)).collect();
        out.insert("children".into(), Value::Array(kids));
        Value::Object(out)
    }

    /// The window as JSON: `id`, its fields, `hash` and its tree.
    fn value(&self, id: i64, numbered: bool) -> Value {
        let mut out = self.fields.clone();
        out.insert("id".into(), json!(id));
        out.insert("hash".into(), json!(self.hash));
        let root = self.root.as_deref().map_or(Value::Null, |r| self.tree(r, numbered.then(|| "0".to_owned()), &mut 0));
        out.insert("root".into(), root);
        Value::Object(out)
    }

    /// The hash of what is held now: [`window_hash`] of [`Held::value`], written straight from the
    /// held nodes without building that value (a diff rehashes every window it changes).
    fn computed_hash(&self) -> String {
        let mut out = Vec::new();
        let mut parts: Vec<(&str, Part<'_>)> = WINDOW_HASHED
            .iter()
            .filter_map(|name| match *name {
                "root" => self.root.as_deref().map(|r| ("root", Part::Node(r))),
                _ => self.fields.get(*name).filter(|v| !v.is_null()).map(|v| (*name, Part::Value(v))),
            })
            .collect();
        self.write_parts(&mut parts, &mut out);
        format!("{:016x}", fnv1a64(&out))
    }

    /// An object of `parts` in canonical form: sorted by name, each written as its kind says.
    fn write_parts(&self, parts: &mut [(&str, Part<'_>)], out: &mut Vec<u8>) {
        parts.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
        out.push(b'o');
        write_len(parts.len(), out);
        for (name, part) in parts.iter() {
            write_str(name, out);
            match part {
                Part::Value(v) => write_canonical(v, out),
                Part::Str(s) => write_str(s, out),
                Part::Node(key) => self.write_node(key, out),
                Part::Kids(keys) => {
                    out.push(b'a');
                    write_len(keys.len(), out);
                    for k in *keys {
                        self.write_node(k, out);
                    }
                }
            }
        }
    }

    /// A node and its subtree as `node_hash_input` would give it, in canonical form.
    fn write_node(&self, key: &str, out: &mut Vec<u8>) {
        let Some(n) = self.nodes.get(key) else {
            out.push(b'n');
            return;
        };
        let mut parts: Vec<(&str, Part<'_>)> = NODE_HASHED
            .iter()
            .filter_map(|name| match *name {
                "key" => Some(("key", Part::Str(key))),
                "children" => Some(("children", Part::Kids(&n.child_keys))),
                _ => n.fields.get(*name).filter(|v| !v.is_null()).map(|v| (*name, Part::Value(v))),
            })
            .collect();
        self.write_parts(&mut parts, out);
    }

    /// Keys reached from the root along `child_keys`, pre-order; refused when a key isn't held or
    /// is reached twice.
    fn walk(&self, id: i64) -> Result<Vec<String>, String> {
        let mut seen = HashSet::new();
        let mut order = Vec::new();
        let mut stack: Vec<&String> = self.root.iter().collect();
        while let Some(key) = stack.pop() {
            if !seen.insert(key) {
                return Err(format!("node {key} of window {id} is reached twice"));
            }
            let n = self.nodes.get(key).ok_or_else(|| format!("window {id} reaches node {key}, which it doesn't hold"))?;
            order.push(key.clone());
            stack.extend(n.child_keys.iter().rev());
        }
        Ok(order)
    }

    fn display(&self) -> Option<i64> {
        self.fields.get("display").and_then(Value::as_i64)
    }
}

/// A member of a hashed object as [`Held::computed_hash`] writes it.
enum Part<'a> {
    Value(&'a Value),
    Str(&'a str),
    /// A node, by key, and its subtree.
    Node(&'a str),
    /// `children`: the nodes these keys name.
    Kids(&'a [String]),
}

/// Indexes a whole node tree; a key twice in one window is refused.
fn index(node: &Value, window: i64, out: &mut HashMap<String, HeldNode>) -> Result<String, String> {
    let m = node.as_object().ok_or_else(|| format!("a node of window {window} isn't an object"))?;
    let key = m.get("key").and_then(Value::as_str).ok_or_else(|| format!("a node of window {window} has no key"))?.to_owned();
    let kids: &[Value] = match m.get("children") {
        None | Some(Value::Null) => &[],
        Some(Value::Array(kids)) => kids,
        Some(_) => return Err(format!("node {key}'s children aren't an array")),
    };
    let mut child_keys = Vec::with_capacity(kids.len());
    for c in kids {
        child_keys.push(index(c, window, out)?);
    }
    if out.insert(key.clone(), HeldNode { fields: without(m, &NOT_NODE_FIELDS), child_keys }).is_some() {
        return Err(format!("key {key} is in window {window} twice"));
    }
    Ok(key)
}

/// What a receiver holds: the envelope's fields, the window order, and per window its own fields,
/// its root key and its nodes by key. [`Frame::apply`] applies a diff to it.
#[derive(Clone, Debug, PartialEq)]
pub struct Frame {
    /// The envelope's members other than `windows`.
    head: Map<String, Value>,
    order: Vec<i64>,
    /// Shared: cloning a frame (a diff's `next`, a feed's copy) copies the map, not the trees.
    windows: HashMap<i64, Arc<Held>>,
}

impl Frame {
    /// The frame an observe frame describes. Refused when it isn't one, or a window or key is in it
    /// twice; hashes aren't checked here ([`Frame::verify`] does).
    pub fn new(observe: &Value) -> Result<Frame, String> {
        let m = observe.as_object().ok_or("an observe frame isn't an object")?;
        let windows = m.get("windows").and_then(Value::as_array).ok_or("an observe frame has no windows")?;
        let mut frame = Frame { head: without(m, &["windows"]), order: Vec::new(), windows: HashMap::new() };
        for w in windows {
            let (id, held) = Held::from_window(w.as_object().ok_or("a window isn't an object")?)?;
            if frame.windows.insert(id, Arc::new(held)).is_some() {
                return Err(format!("window {id} is in the frame twice"));
            }
            frame.order.push(id);
        }
        Ok(frame)
    }

    pub fn epoch(&self) -> &str {
        self.head.get("epoch").and_then(Value::as_str).unwrap_or_default()
    }

    pub fn seq(&self) -> u64 {
        self.head.get("seq").and_then(Value::as_u64).unwrap_or_default()
    }

    /// Window ids, topmost first.
    pub fn order(&self) -> &[i64] {
        &self.order
    }

    /// Every window's hash, recomputed from what is held, is the one its sender gave; the focus
    /// names a window held and a node in it, and every window is on one of the displays (what a
    /// diff's step 8 checks, so a whole frame that breaks it is refused here, not by every diff
    /// after it).
    pub fn verify(&self) -> Result<(), String> {
        for id in &self.order {
            let w = &self.windows[id];
            let computed = w.computed_hash();
            if computed != w.hash {
                return Err(format!("window {id}'s hash is {computed} here; the sender said {}", w.hash));
            }
        }
        self.check_names()
    }

    /// The frame as an observe frame's JSON, with each node's `id` and `order`.
    pub fn to_value(&self) -> Value {
        let mut out = self.head.clone();
        out.insert("windows".into(), Value::Array(self.order.iter().map(|id| self.windows[id].value(*id, true)).collect()));
        Value::Object(out)
    }

    /// The typed observe frame.
    pub fn observe(&self) -> Result<ObserveFrame, String> {
        ObserveFrame::from_value(&self.to_value())
    }

    /// Applies `diff` (`docs/observe.md` "Applying a diff"). Any failed step refuses all of it and
    /// leaves the frame as it was; the receiver then starts again from a fresh observe frame.
    pub fn apply(&mut self, diff: &DiffFrame) -> Result<(), String> {
        // 1. The same epoch, from this frame's read.
        if diff.epoch != self.epoch() {
            return Err(format!("a diff of epoch {} onto a frame of epoch {}", diff.epoch, self.epoch()));
        }
        if diff.base_seq != self.seq() {
            return Err(format!("a diff from read {} (to read {}) onto a frame of read {}", diff.base_seq, diff.seq, self.seq()));
        }
        // 2. No id twice across the lists; no key twice in one window's ops.
        let w = &diff.windows;
        let mut named = HashSet::new();
        let mut added = Vec::with_capacity(w.added.len());
        for a in &w.added {
            let (id, held) = Held::from_window(a)?;
            added.push((id, held));
        }
        for id in w.removed.iter().chain(added.iter().map(|(id, _)| id)).chain(w.changed.iter().map(|c| &c.id)) {
            if !named.insert(*id) {
                return Err(format!("window {id} is named twice in a diff"));
            }
        }
        for c in &w.changed {
            let mut keys = HashSet::new();
            if let Some(op) = c.ops.iter().find(|op| !keys.insert(op.key())) {
                return Err(format!("node {} of window {} has two ops", op.key(), c.id));
            }
        }
        let mut next = self.clone();
        // 3. Removed windows go with their nodes.
        for id in &w.removed {
            next.windows.remove(id).ok_or_else(|| format!("a diff removes window {id}, which this frame doesn't hold"))?;
        }
        // 4. Added windows are stored whole.
        for (id, held) in added {
            next.windows.insert(id, Arc::new(held));
        }
        // 5. Changed windows: fields, ops, the walk, and what it didn't reach goes.
        for c in &w.changed {
            let held = next
                .windows
                .get_mut(&c.id)
                .map(Arc::make_mut)
                .ok_or_else(|| format!("a diff changes window {}, which this frame doesn't hold", c.id))?;
            if let Some(fields) = &c.window {
                held.root = match fields.get("root") {
                    None | Some(Value::Null) => None,
                    Some(Value::String(k)) => Some(k.clone()),
                    Some(_) => return Err(format!("window {}'s root isn't a key", c.id)),
                };
                held.fields = without(fields, &NOT_WINDOW_FIELDS);
            }
            for op in &c.ops {
                match op {
                    Op::Add { key, node } => {
                        if held.nodes.contains_key(key) {
                            return Err(format!("a diff adds node {key} to window {}, which has it", c.id));
                        }
                        held.nodes.insert(key.clone(), HeldNode::from_op(key, node)?);
                    }
                    Op::Update { key, node } => {
                        let slot = held
                            .nodes
                            .get_mut(key)
                            .ok_or_else(|| format!("a diff updates node {key} of window {}, which doesn't have it", c.id))?;
                        *slot = HeldNode::from_op(key, node)?;
                    }
                    Op::Remove { key } => {
                        held.nodes
                            .remove(key)
                            .ok_or_else(|| format!("a diff removes node {key} of window {}, which doesn't have it", c.id))?;
                    }
                }
            }
            let reached: HashSet<String> = held.walk(c.id)?.into_iter().collect();
            held.nodes.retain(|k, _| reached.contains(k));
            held.hash = c.hash.clone();
        }
        // 6. The hashes of what is held now are the sender's.
        for id in diff.windows.added.iter().filter_map(|a| a.get("id").and_then(Value::as_i64)).chain(w.changed.iter().map(|c| c.id)) {
            let held = &next.windows[&id];
            let computed = held.computed_hash();
            if computed != held.hash {
                return Err(format!("window {id}'s hash after the diff is {computed}; the sender said {}", held.hash));
            }
        }
        // 7. The order names every window held exactly once.
        match &diff.order {
            Some(order) => {
                let mut seen = HashSet::new();
                for id in order {
                    if !seen.insert(*id) {
                        return Err(format!("the order names window {id} twice"));
                    }
                    if !next.windows.contains_key(id) {
                        return Err(format!("the order names window {id}, which isn't held"));
                    }
                }
                if seen.len() != next.windows.len() {
                    return Err("the order leaves out a window that is held".to_owned());
                }
                next.order = order.clone();
            }
            None => {
                let old: HashSet<&i64> = next.order.iter().collect();
                if old.len() != next.windows.len() || next.windows.keys().any(|id| !old.contains(id)) {
                    return Err("windows were added or removed and the diff has no order".to_owned());
                }
            }
        }
        // 8. Displays and focus, and what they must name.
        if let Some(displays) = &diff.displays {
            next.head.insert("displays".into(), serde_json::to_value(displays).map_err(|e| e.to_string())?);
        }
        if let Some(focus) = &diff.focus {
            next.head.insert("focus".into(), serde_json::to_value(focus).map_err(|e| e.to_string())?);
        }
        if let Some(errors) = &diff.errors {
            next.head.insert("errors".into(), serde_json::to_value(errors).map_err(|e| e.to_string())?);
        }
        if let Some(keyboard) = &diff.keyboard {
            next.head.insert("keyboard".into(), serde_json::to_value(keyboard).map_err(|e| e.to_string())?);
        }
        next.check_names()?;
        // 9. The read it leads to.
        next.head.insert("seq".into(), json!(diff.seq));
        next.head.insert("captured_ns".into(), json!(diff.captured_ns));
        next.head.insert("device_uptime_ms".into(), json!(diff.device_uptime_ms));
        next.head.insert("read_ms".into(), json!(diff.read_ms));
        if let Some(automation) = diff.automation {
            next.head.insert("automation".into(), json!(automation));
        }
        *self = next;
        Ok(())
    }

    /// The focus names a window held and a node in it; every window is on one of the displays.
    fn check_names(&self) -> Result<(), String> {
        if let Some(f) = self.head.get("focus").filter(|f| !f.is_null()) {
            let focus = Focus::deserialize(f).map_err(|e| format!("the focus isn't {{window, node}}: {e}"))?;
            let held =
                self.windows.get(&focus.window).ok_or_else(|| format!("the focus names window {}, which isn't held", focus.window))?;
            if !held.nodes.contains_key(&focus.node) {
                return Err(format!("the focus names node {} of window {}, which it doesn't hold", focus.node, focus.window));
            }
        }
        let displays: HashSet<i64> = self
            .head
            .get("displays")
            .and_then(Value::as_array)
            .map(|ds| ds.iter().filter_map(|d| d.get("id").and_then(Value::as_i64)).collect())
            .unwrap_or_default();
        for id in &self.order {
            let d = self.windows[id].display();
            if !d.is_some_and(|d| displays.contains(&d)) {
                return Err(format!("window {id} is on display {d:?}, which isn't one of the displays"));
            }
        }
        Ok(())
    }

    /// The diff from `self` to `next`, as a sender writes it: changed windows as ops (adds and
    /// updates pre-order, then one remove per removed subtree), `order`, `displays` and `focus`
    /// only when they changed. Applying it to `self` gives `next`.
    pub fn diff(&self, next: &Frame) -> DiffFrame {
        let num = |name: &str| next.head.get(name).and_then(Value::as_u64).unwrap_or_default();
        let mut windows = WindowChanges {
            removed: self.order.iter().copied().filter(|id| !next.windows.contains_key(id)).collect(),
            ..WindowChanges::default()
        };
        for id in &next.order {
            let w = &next.windows[id];
            let Some(old) = self.windows.get(id) else {
                if let Value::Object(m) = w.value(*id, true) {
                    windows.added.push(m);
                }
                continue;
            };
            let mut ops = Vec::new();
            let keys = w.walk(*id).unwrap_or_default();
            for key in &keys {
                let n = &w.nodes[key];
                let mut node = n.fields.clone();
                node.insert("child_keys".into(), json!(n.child_keys));
                match old.nodes.get(key) {
                    None => ops.push(Op::Add { key: key.clone(), node }),
                    Some(o) if o != n => ops.push(Op::Update { key: key.clone(), node }),
                    Some(_) => {}
                }
            }
            let parents: HashMap<&String, &String> = old.nodes.iter().flat_map(|(k, n)| n.child_keys.iter().map(move |c| (c, k))).collect();
            for key in old.walk(*id).unwrap_or_default() {
                let top = parents.get(&key).is_none_or(|p| w.nodes.contains_key(*p));
                if !w.nodes.contains_key(&key) && top {
                    ops.push(Op::Remove { key });
                }
            }
            let window = (old.fields != w.fields || old.root != w.root).then(|| {
                let mut m = w.fields.clone();
                m.insert("root".into(), json!(w.root));
                m
            });
            if window.is_some() || !ops.is_empty() {
                windows.changed.push(WindowChange { id: *id, hash: w.computed_hash(), window, ops });
            }
        }
        let changed =
            |name: &str| (self.head.get(name) != next.head.get(name)).then(|| next.head.get(name).cloned().unwrap_or(Value::Null));
        DiffFrame {
            wire: WIRE,
            frame: "diff".into(),
            epoch: next.epoch().to_owned(),
            seq: next.seq(),
            base_seq: self.seq(),
            captured_ns: num("captured_ns"),
            device_uptime_ms: num("device_uptime_ms"),
            read_ms: num("read_ms"),
            automation: next.head.get("automation").and_then(Value::as_bool),
            causes: None,
            windows,
            order: (self.order != next.order).then(|| next.order.clone()),
            displays: changed("displays").map(|d| serde_json::from_value(d).unwrap_or_default()),
            focus: changed("focus").map(|f| serde_json::from_value(f).unwrap_or_default()),
            errors: changed("errors").map(|e| serde_json::from_value(e).unwrap_or_default()),
            keyboard: changed("keyboard").and_then(|k| serde_json::from_value(k).ok()),
        }
    }

    /// The keyboard's state as the windows and focus held now show it (`keyboard::state`).
    pub fn keyboard(&self) -> Keyboard {
        let platform = self.head.get("platform").and_then(Value::as_str).unwrap_or_default();
        let keyboard =
            self.order.iter().find(|id| self.windows[id].fields.get("kind").and_then(Value::as_str) == Some("keyboard")).map(|id| {
                let w = &self.windows[id];
                let nodes = w.walk(*id).unwrap_or_default().iter().filter_map(|k| w.nodes.get(k)).map(|n| &n.fields).collect();
                KeyboardWindow { id: *id, bounds: w.fields.get("bounds"), nodes }
            });
        let focused = self.head.get("focus").and_then(|f| {
            let focus = Focus::deserialize(f).ok()?;
            Some(&self.windows.get(&focus.window)?.nodes.get(&focus.node)?.fields)
        });
        keyboard::state(&View { platform, keyboard, focused })
    }

    /// Puts [`Frame::keyboard`] in the envelope (a reader that doesn't send it: Android's, whose
    /// client derives it); `Some` with the new state when it changed, for the diff that led here.
    pub fn refresh_keyboard(&mut self) -> Option<Keyboard> {
        let now = self.keyboard();
        let value = serde_json::to_value(&now).ok()?;
        if self.head.get("keyboard") == Some(&value) {
            return None;
        }
        self.head.insert("keyboard".into(), value);
        Some(now)
    }
}

#[cfg(test)]
#[path = "wire_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "automobile_fixture_tests.rs"]
mod automobile_fixture_tests;
