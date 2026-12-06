//! The Android UI observation server's transport (#2104), v0: frames, messages, the screen they
//! describe and the diffs `watch` pushes. The server is `crates/sim-android/native/SimeeUi.java`,
//! which reads every window on every display through UiAutomation; `sim_android::ui` runs it and is
//! the client. This is that server's own wire, not the observation envelope shared across
//! platforms: #2113 conforms it to that envelope.
//!
//! A frame is a 4-byte big-endian length, then that many bytes of UTF-8 JSON, both ways. Requests
//! are `{"op": ...}` ([`Request`]). Answers carry `t` ([`Message`]):
//!
//! - `observe` ([`Observation`]): every window with its node tree, plus displays, focus and the IME
//!   window. Bounds are `[left, top, right, bottom]` in screen pixels.
//! - `diff` ([`Diff`]): what changed since the frame whose `seq` is `base`. Nodes are keyed by
//!   `(window id, k)`, where `k` is the node's source node id (its view's accessibility id and
//!   virtual id, in hex): stable for as long as the view lives, so a node that moves or changes
//!   text is one upsert, not a remove and an add. [`Screen`] applies a diff.
//! - `error` (`code`: `busy` when another UiAutomation client holds the connection, `extract`,
//!   `timeout` when the watch thread didn't take a `watch`, `bad_request`), `pong`, `unwatched`, `released`.
//!
//! Field names are short because a tree is thousands of nodes; [`to_a11y`] maps an observation onto
//! [`A11yNode`], the schema every other reader converts into.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::uiautomator::role_for_class;
use super::{A11yNode, Bounds, Role, finish_windows};

/// The abstract socket the server listens on (`adb forward tcp:0 localabstract:simee-ui`).
pub const SOCKET: &str = "simee-ui";
/// The largest frame either side sends or accepts, 64 MiB. A screen is usually tens to hundreds of
/// kilobytes; the room above that is for text-heavy trees (a long web page's nodes), and a length
/// past it means the peer isn't speaking this protocol.
pub const MAX_FRAME: usize = 64 << 20;

/// A node's flag bits (`f`), as the server sets them.
pub mod flag {
    pub const CLICKABLE: u32 = 1;
    pub const LONG_CLICKABLE: u32 = 1 << 1;
    pub const FOCUSABLE: u32 = 1 << 2;
    pub const FOCUSED: u32 = 1 << 3;
    pub const A11Y_FOCUSED: u32 = 1 << 4;
    pub const SCROLLABLE: u32 = 1 << 5;
    pub const CHECKABLE: u32 = 1 << 6;
    pub const CHECKED: u32 = 1 << 7;
    pub const SELECTED: u32 = 1 << 8;
    pub const ENABLED: u32 = 1 << 9;
    pub const PASSWORD: u32 = 1 << 10;
    pub const EDITABLE: u32 = 1 << 11;
    pub const VISIBLE: u32 = 1 << 12;
    pub const HEADING: u32 = 1 << 13;
    pub const IMPORTANT: u32 = 1 << 14;
    pub const MULTI_LINE: u32 = 1 << 15;
    pub const CONTENT_INVALID: u32 = 1 << 16;
    pub const DISMISSABLE: u32 = 1 << 17;
    pub const CONTEXT_CLICKABLE: u32 = 1 << 18;
    pub const SCREEN_READER_FOCUSABLE: u32 = 1 << 19;
    pub const SHOWING_HINT: u32 = 1 << 20;
    pub const TEXT_ENTRY_KEY: u32 = 1 << 21;

    /// Each bit's name, for `native.flags`.
    pub const NAMES: [(u32, &str); 22] = [
        (CLICKABLE, "clickable"),
        (LONG_CLICKABLE, "long_clickable"),
        (FOCUSABLE, "focusable"),
        (FOCUSED, "focused"),
        (A11Y_FOCUSED, "accessibility_focused"),
        (SCROLLABLE, "scrollable"),
        (CHECKABLE, "checkable"),
        (CHECKED, "checked"),
        (SELECTED, "selected"),
        (ENABLED, "enabled"),
        (PASSWORD, "password"),
        (EDITABLE, "editable"),
        (VISIBLE, "visible_to_user"),
        (HEADING, "heading"),
        (IMPORTANT, "important"),
        (MULTI_LINE, "multi_line"),
        (CONTENT_INVALID, "content_invalid"),
        (DISMISSABLE, "dismissable"),
        (CONTEXT_CLICKABLE, "context_clickable"),
        (SCREEN_READER_FOCUSABLE, "screen_reader_focusable"),
        (SHOWING_HINT, "showing_hint"),
        (TEXT_ENTRY_KEY, "text_entry_key"),
    ];
}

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

// ---- Messages -------------------------------------------------------------------------------

/// What a client asks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Request {
    /// One observation.
    Observe,
    /// An observation now, then a diff after each settled change.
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

/// A box as the wire sends it: `[left, top, right, bottom]`.
pub type Ltrb = [i32; 4];

fn bounds(b: Ltrb) -> Bounds {
    Bounds::from_corners(b[0], b[1], b[2], b[3])
}

/// One display.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Display {
    pub id: i32,
    /// Real size in pixels, as the display is turned.
    pub w: i32,
    pub h: i32,
    /// `Surface.ROTATION_*`: 0, 1 (90°), 2, 3.
    pub rot: i32,
    pub dpi: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// A node named by window and key.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct NodeRef {
    pub w: i32,
    pub k: String,
}

/// Input and accessibility focus, when some node has them.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Focus {
    #[serde(default)]
    pub input: Option<NodeRef>,
    #[serde(default)]
    pub a11y: Option<NodeRef>,
}

/// One node of a window's tree. Text fields are absent when empty.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct WireNode {
    /// The key: unique in its window, stable while the view lives.
    pub k: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cls: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Content description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desc: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    /// The view's resource id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// Error text (`setError`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub err: Option<String>,
    /// State description (API 30+).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tip: Option<String>,
    /// `getUniqueId` (API 33+), when the app set one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uid: Option<String>,
    /// The node's package, only when it differs from its window's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pkg: Option<String>,
    #[serde(default)]
    pub b: Ltrb,
    /// [`flag`] bits.
    #[serde(default)]
    pub f: u32,
    /// Actions by name (`click`, `scroll_forward`...); a custom action is `custom:<label>`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub a: Vec<String>,
    /// `[type, min, max, current]`; type 0 int, 1 float, 2 percent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub range: Option<[f64; 4]>,
    /// `[rows, columns, hierarchical, selection mode]`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coll: Option<[i32; 4]>,
    /// `[row, row span, column, column span, heading, selected]`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item: Option<[i32; 6]>,
    /// `InputType` bits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub it: Option<i32>,
    /// Live region: 1 polite, 2 assertive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lr: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<i32>,
    /// Drawing order among siblings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub z: Option<i32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub c: Vec<WireNode>,
}

impl WireNode {
    pub fn has(&self, bit: u32) -> bool {
        self.f & bit != 0
    }

    fn without_children(&self) -> WireNode {
        WireNode { c: Vec::new(), ..self.clone() }
    }
}

/// A window's own fields.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowMeta {
    pub id: i32,
    /// `application`, `input_method`, `system`, `accessibility_overlay`, `split_screen_divider`,
    /// `magnification_overlay`.
    #[serde(rename = "type")]
    pub kind: String,
    pub layer: i32,
    pub b: Ltrb,
    pub active: bool,
    pub focused: bool,
    pub display: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pkg: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub a11y_focused: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pip: bool,
}

/// A window and its tree, as `observe` sends it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Window {
    #[serde(flatten)]
    pub meta: WindowMeta,
    /// Null when the window has no content to read (a window being torn down).
    pub root: Option<WireNode>,
}

/// What every frame that describes the screen starts with.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Head {
    /// Counts the server's extractions; a diff's `base` names the frame it applies to.
    pub seq: u64,
    /// The guest's `SystemClock.uptimeMillis()` when the extraction ended.
    pub up: u64,
    /// How long the extraction took on the guest, in ms.
    pub ms: u64,
    pub api: u32,
    pub displays: Vec<Display>,
    #[serde(default)]
    pub focus: Focus,
    /// The input method's window, while it shows.
    #[serde(default)]
    pub ime: Option<i32>,
}

/// One whole screen.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Observation {
    #[serde(flatten)]
    pub head: Head,
    /// In the order the system lists them: topmost first.
    pub windows: Vec<Window>,
}

/// A window's fields in a diff: its meta and its root's key.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowUpsert {
    #[serde(flatten)]
    pub meta: WindowMeta,
    pub r: Option<String>,
}

/// A node added or changed: its own fields and its children's keys, in order.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NodeUpsert {
    pub w: i32,
    #[serde(flatten)]
    pub node: WireNode,
    pub ck: Vec<String>,
}

/// What changed between two observations.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Diff {
    #[serde(flatten)]
    pub head: Head,
    /// The `seq` of the observation this applies to.
    pub base: u64,
    /// Every window's id, in order, after the change.
    pub order: Vec<i32>,
    /// Windows added, or whose fields or root changed.
    pub windows: Vec<WindowUpsert>,
    /// Windows that closed.
    pub gone: Vec<i32>,
    pub nodes: Vec<NodeUpsert>,
    /// Nodes removed from windows that remain.
    pub drop: Vec<NodeRef>,
}

/// One frame from the server.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum Message {
    Observe(Observation),
    Diff(Diff),
    Error { code: String, msg: String },
    Pong { up: u64 },
    Unwatched,
    Released,
}

impl Message {
    pub fn parse(body: &[u8]) -> Result<Message, String> {
        serde_json::from_slice(body).map_err(|e| format!("the simee-ui server sent a frame this client can't read: {e}"))
    }
}

// ---- The screen and diffs -------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
struct Entry {
    node: WireNode,
    kids: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
struct ScreenWindow {
    meta: WindowMeta,
    root: Option<String>,
    nodes: HashMap<String, Entry>,
}

/// The screen as a client keeps it while watching: windows and their nodes by key. A diff applies
/// to the observation it names; [`Screen::observation`] gives the trees back.
#[derive(Clone, Debug, PartialEq)]
pub struct Screen {
    head: Head,
    order: Vec<i32>,
    windows: HashMap<i32, ScreenWindow>,
}

impl Screen {
    pub fn new(observation: &Observation) -> Screen {
        let mut windows = HashMap::new();
        for w in &observation.windows {
            let mut nodes = HashMap::new();
            let root = w.root.as_ref().map(|r| {
                index(r, &mut nodes);
                r.k.clone()
            });
            windows.insert(w.meta.id, ScreenWindow { meta: w.meta.clone(), root, nodes });
        }
        Screen { head: observation.head.clone(), order: observation.windows.iter().map(|w| w.meta.id).collect(), windows }
    }

    /// The last frame applied.
    pub fn seq(&self) -> u64 {
        self.head.seq
    }

    /// Applies `diff`. Refused, leaving the screen as it was, when it is for another frame or names
    /// nodes or windows it doesn't carry.
    pub fn apply(&mut self, diff: &Diff) -> Result<(), String> {
        if diff.base != self.head.seq {
            return Err(format!("a diff from frame {} onto frame {}; this screen is frame {}", diff.base, diff.head.seq, self.head.seq));
        }
        let mut next = self.clone();
        for id in &diff.gone {
            next.windows.remove(id);
        }
        for w in &diff.windows {
            let entry =
                next.windows.entry(w.meta.id).or_insert_with(|| ScreenWindow { meta: w.meta.clone(), root: None, nodes: HashMap::new() });
            entry.meta = w.meta.clone();
            entry.root = w.r.clone();
        }
        for n in &diff.nodes {
            let window = next
                .windows
                .get_mut(&n.w)
                .ok_or_else(|| format!("a diff changes node {} of window {}, which isn't on screen", n.node.k, n.w))?;
            window.nodes.insert(n.node.k.clone(), Entry { node: n.node.without_children(), kids: n.ck.clone() });
        }
        for d in &diff.drop {
            if let Some(window) = next.windows.get_mut(&d.w) {
                window.nodes.remove(&d.k);
            }
        }
        next.order = diff.order.clone();
        next.head = diff.head.clone();
        next.check()?;
        *self = next;
        Ok(())
    }

    /// Every window in order has its fields, and every key a window's tree reaches is there.
    fn check(&self) -> Result<(), String> {
        for id in &self.order {
            let w = self.windows.get(id).ok_or_else(|| format!("window {id} is in the order but was never described"))?;
            let mut stack: Vec<&String> = w.root.iter().collect();
            let mut seen = HashSet::new();
            while let Some(key) = stack.pop() {
                if !seen.insert(key) {
                    return Err(format!("node {key} of window {id} is reached twice"));
                }
                let e = w.nodes.get(key).ok_or_else(|| format!("window {id} reaches node {key}, which was never described"))?;
                stack.extend(e.kids.iter());
            }
        }
        Ok(())
    }

    /// The screen as one observation, windows in order.
    pub fn observation(&self) -> Observation {
        let windows = self
            .order
            .iter()
            .filter_map(|id| self.windows.get(id))
            .map(|w| Window { meta: w.meta.clone(), root: w.root.as_ref().and_then(|k| build(&w.nodes, k)) })
            .collect();
        Observation { head: self.head.clone(), windows }
    }

    /// What changed from `self` to `next`: what the server pushes. `apply` of the result on `self`
    /// gives `next`.
    pub fn diff(&self, next: &Screen) -> Diff {
        let mut diff = Diff {
            head: next.head.clone(),
            base: self.head.seq,
            order: next.order.clone(),
            windows: Vec::new(),
            gone: self.order.iter().copied().filter(|id| !next.windows.contains_key(id)).collect(),
            nodes: Vec::new(),
            drop: Vec::new(),
        };
        for id in &next.order {
            let Some(w) = next.windows.get(id) else { continue };
            let old = self.windows.get(id);
            if old.is_none_or(|o| o.meta != w.meta || o.root != w.root) {
                diff.windows.push(WindowUpsert { meta: w.meta.clone(), r: w.root.clone() });
            }
            let mut keys: Vec<&String> = w.nodes.keys().collect();
            keys.sort();
            for key in keys {
                let e = &w.nodes[key];
                if old.and_then(|o| o.nodes.get(key)) != Some(e) {
                    diff.nodes.push(NodeUpsert { w: *id, node: e.node.clone(), ck: e.kids.clone() });
                }
            }
            if let Some(o) = old {
                let mut gone: Vec<&String> = o.nodes.keys().filter(|k| !w.nodes.contains_key(*k)).collect();
                gone.sort();
                diff.drop.extend(gone.into_iter().map(|k| NodeRef { w: *id, k: k.clone() }));
            }
        }
        diff
    }
}

fn index(node: &WireNode, out: &mut HashMap<String, Entry>) {
    out.insert(node.k.clone(), Entry { node: node.without_children(), kids: node.c.iter().map(|c| c.k.clone()).collect() });
    for c in &node.c {
        index(c, out);
    }
}

fn build(nodes: &HashMap<String, Entry>, key: &str) -> Option<WireNode> {
    let e = nodes.get(key)?;
    let mut node = e.node.clone();
    node.c = e.kids.iter().filter_map(|k| build(nodes, k)).collect();
    Some(node)
}

// ---- Onto the shared node model -------------------------------------------------------------

/// The observation as the shared accessibility tree: an `application` root over one `group` per
/// window, bottom window first (so [`super::hit`]'s "later sibling is on top" holds), each holding
/// its node tree. Window and Android-only fields go in `native`.
pub fn to_a11y(observation: &Observation) -> A11yNode {
    let mut root = A11yNode::new(Role::Application);
    let mut windows: Vec<&Window> = observation.windows.iter().collect();
    windows.sort_by_key(|w| w.meta.layer);
    root.children = windows.into_iter().map(|w| window_node(w, &observation.head)).collect();
    if let Some(d) = observation.head.displays.iter().find(|d| d.id == 0).or(observation.head.displays.first()) {
        root.bounds = Some(Bounds { x: 0, y: 0, width: d.w, height: d.h });
        root.native.insert("rotation".into(), json!(d.rot));
    }
    if let Some(pkg) = observation.windows.iter().find(|w| w.meta.kind == "application" && w.meta.focused).and_then(|w| w.meta.pkg.clone())
    {
        root.native.insert("package".into(), json!(pkg));
    }
    root.native.insert("seq".into(), json!(observation.head.seq));
    root.native.insert("uptime_ms".into(), json!(observation.head.up));
    finish_windows(&mut root);
    root
}

fn window_node(w: &Window, head: &Head) -> A11yNode {
    let m = &w.meta;
    let mut node = A11yNode::new(Role::Group);
    node.label = m.title.clone();
    node.bounds = Some(bounds(m.b));
    node.focused = Some(m.focused);
    let mut native = BTreeMap::new();
    native.insert("window_id".to_string(), json!(m.id));
    native.insert("window_type".to_string(), json!(m.kind));
    native.insert("layer".to_string(), json!(m.layer));
    native.insert("active".to_string(), json!(m.active));
    native.insert("display-id".to_string(), json!(m.display));
    if let Some(pkg) = &m.pkg {
        native.insert("package".to_string(), json!(pkg));
    }
    if head.ime == Some(m.id) {
        native.insert("ime".to_string(), json!(true));
    }
    node.native = native;
    node.children = w.root.iter().map(|r| convert(r, m.pkg.as_deref())).collect();
    node
}

fn convert(n: &WireNode, window_pkg: Option<&str>) -> A11yNode {
    let class = n.cls.as_deref().unwrap_or_default();
    let role = role_for_class(class, n.has(flag::CLICKABLE), !n.c.is_empty());
    let role = if n.has(flag::EDITABLE) && role != Role::TextField { Role::TextField } else { role };
    let mut node = A11yNode::new(role);
    if role == Role::TextField {
        node.label = n.desc.clone();
        node.value = n.text.clone();
    } else {
        node.label = n.desc.clone().or_else(|| n.text.clone());
        node.value = n.sd.clone();
    }
    node.hint = n.hint.clone();
    node.identifier = n.id.clone();
    node.bounds = Some(bounds(n.b));
    node.enabled = Some(n.has(flag::ENABLED));
    node.focusable = Some(n.has(flag::FOCUSABLE));
    node.focused = Some(n.has(flag::FOCUSED));
    node.selected = Some(n.has(flag::SELECTED));
    node.checked = n.has(flag::CHECKABLE).then(|| n.has(flag::CHECKED));
    node.heading = Some(n.has(flag::HEADING));
    node.actions = n.a.clone();
    let mut native = BTreeMap::new();
    native.insert("key".to_string(), json!(n.k));
    let text = |native: &mut BTreeMap<String, Value>, key: &str, v: &Option<String>| {
        if let Some(v) = v {
            native.insert(key.to_string(), json!(v));
        }
    };
    text(&mut native, "class", &n.cls);
    text(&mut native, "resource-id", &n.id);
    text(&mut native, "state_description", &n.sd);
    text(&mut native, "error", &n.err);
    text(&mut native, "pane_title", &n.pane);
    text(&mut native, "tooltip", &n.tip);
    text(&mut native, "unique_id", &n.uid);
    if let Some(pkg) = n.pkg.as_deref().or(window_pkg) {
        native.insert("package".to_string(), json!(pkg));
    }
    let flags: Vec<&str> = flag::NAMES.iter().filter(|(bit, _)| n.has(*bit)).map(|(_, name)| *name).collect();
    native.insert("flags".to_string(), json!(flags));
    if let Some([kind, min, max, current]) = n.range {
        native.insert("range".to_string(), json!({ "type": kind, "min": min, "max": max, "current": current }));
    }
    if let Some([rows, columns, hierarchical, selection]) = n.coll {
        native.insert(
            "collection".to_string(),
            json!({ "rows": rows, "columns": columns, "hierarchical": hierarchical == 1, "selection_mode": selection }),
        );
    }
    if let Some([row, row_span, column, column_span, heading, selected]) = n.item {
        native.insert(
            "collection_item".to_string(),
            json!({ "row": row, "row_span": row_span, "column": column, "column_span": column_span, "heading": heading == 1, "selected": selected == 1 }),
        );
    }
    for (key, v) in [("input_type", n.it), ("live_region", n.lr), ("max_text_length", n.max), ("drawing-order", n.z)] {
        if let Some(v) = v {
            native.insert(key.to_string(), json!(v));
        }
    }
    node.native = native;
    let pkg = n.pkg.as_deref().or(window_pkg);
    node.children = n.c.iter().map(|c| convert(c, pkg)).collect();
    node
}

#[cfg(test)]
#[path = "wire_tests.rs"]
mod tests;
