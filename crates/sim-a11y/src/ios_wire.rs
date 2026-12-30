//! iOS observations as wire format v1 frames (#2180, `docs/observe.md`): the step that turns the
//! accessibility helper's [`Observation`] (`ios_ax`) into the observe frame `observe` answers and
//! `watch` diffs (`wire::Frame::diff`).
//!
//! - `source` is `axserver`, `platform` `ios`, and `automation` is on every frame the helper said
//!   it for (whether the device's automation mode was on at the read).
//! - A node's `key` is its structural key (`ios_ax`'s `native.key`: the path of role and index, or
//!   role and identifier, from the window down), the iOS key rule of "Keys": AX identities aren't
//!   stable across reads, so `native.ax_id` isn't sent either (a rebuilt but unchanged element
//!   would be an update). A key already used in the window gets `#1`, `#2`, ... appended.
//! - `native.traits` is the element's `UIAccessibilityTraits`, public and private bits, as a
//!   number; the other `native` fields are `ios_ax`'s.
//! - A window's `id` is derived from its own key (`<bundle>/<class>[n]`), so it is the same on
//!   every read while the window lives, in every process: FNV-1a of the key, in 31 bits, the next
//!   free id on a clash within the frame.
//! - Windows are topmost first by kind: alerts, a notification banner, Control Center, the keyboard, an open cover sheet, apps' windows, then SpringBoard's,
//!   each kind front to back (`ios_ax::AppOrder`); `layer` is that position (higher on top), not the window
//!   level, which the helper doesn't read.
//! - `keyboard` is the keyboard's state (`keyboard::of_frame`): shown, its layout and its return key.
//! - `screen_identity` is AutoMobile's iOS identity (`ios_identity`), read off the windows just built; `null` with no signal.
//! - One display, id 0: the screen's pixels as the interface is turned (a landscape interface swaps
//!   the portrait screen's width and height, [`display_size`]), its scale, and `rotation`, the
//!   interface's clockwise quarter turns from portrait ([`Read::rotation`]). The helper's bounds are
//!   already in the interface's space (an app's window is 2622x1206 in landscape on a 1206x2622
//!   screen, checked on iOS 26.5 and 27.2), so they are sent as read.
//! - `errors`: one `{pid, app, error}` per process whose read failed ([`errors`]), `[]` when none,
//!   and one `{pid: null, app: null, error}` when the interface orientation couldn't be read
//!   ([`Read::rotation_error`]; `rotation` is then the last one read, [`kept_rotation`]).

use std::collections::HashSet;

use serde_json::{Map, Value, json};

use super::A11yNode;
use super::ios_ax::{Observation, Screen, WindowKind};
use super::keyboard;
use super::wire::{self, WIRE};

/// The reader's name in `source`.
pub const SOURCE: &str = "axserver";

/// What an observe frame says beyond the observation: the device, the reader instance and its read
/// counter, and the two clocks.
#[derive(Clone, Debug)]
pub struct Read<'a> {
    pub device: &'a str,
    pub epoch: &'a str,
    pub seq: u64,
    /// When simee received the read, on the host's raw monotonic clock.
    pub captured_ns: u64,
    /// The device's uptime when the read ended.
    pub device_uptime_ms: u64,
    /// The interface's clockwise quarter turns from portrait, 0 to 3 (`Orientation::wire_rotation`).
    pub rotation: u8,
    /// Why the interface orientation couldn't be read for this frame, when it couldn't: `rotation`
    /// is then the last one read ([`kept_rotation`]), and the frame's `errors` say so.
    pub rotation_error: Option<&'a str>,
    /// Whether the interface was still turning when the last read allowed ended (#4455): the frame
    /// then gives no `rotation`, and its `errors` say why.
    pub turning: bool,
    /// What the display keeps clear, for a device type whose insets are measured (#4454).
    pub safe_area: Option<wire::DisplaySafeArea>,
}

/// The rotation a frame sends from this frame's orientation read and the last one that worked
/// (`last`, `None` before any did), and why the read failed when it did: a failed read keeps the
/// last known rotation (0 before any) instead of turning the display to portrait.
pub fn kept_rotation(read: Result<u8, String>, last: Option<u8>) -> (u8, Option<String>) {
    match read {
        Ok(rotation) => (rotation % 4, None),
        Err(e) => (last.unwrap_or(0), Some(e)),
    }
}

/// The display's size in pixels as the interface is turned by `rotation` quarter turns: a sideways
/// interface swaps the portrait screen's width and height.
pub fn display_size(screen: Screen, rotation: u8) -> (u32, u32) {
    if rotation % 2 == 1 { (screen.height_px, screen.width_px) } else { (screen.width_px, screen.height_px) }
}

/// `o`'s failed processes as the frame's `errors`, in the helper's order.
pub fn errors(o: &Observation) -> Vec<Value> {
    o.errors.iter().map(|e| json!({"pid": e.pid, "app": e.bundle_id, "error": e.error})).collect()
}

/// A failed interface orientation read as an entry of the frame's `errors`: no process's.
pub fn rotation_error(error: &str) -> Value {
    json!({"pid": null, "app": null, "error": format!("the interface orientation couldn't be read: {error}")})
}

/// The entry of the frame's `errors` for boxes read while the interface turned: no process's.
fn turning_error() -> Value {
    json!({"pid": null, "app": null, "error": "the interface turned while it was read, so the boxes may be in either orientation's space: observe again"})
}

/// `kind` on the wire.
pub fn kind(kind: WindowKind) -> &'static str {
    match kind {
        WindowKind::Application => "app",
        WindowKind::System => "system",
        WindowKind::Alert => "alert",
        WindowKind::Keyboard => "keyboard",
    }
}

/// Lower is nearer the top. An app's keyboard draws over the app's own alert, which has the field it types in;
/// another process's alert, a system one, is over both.
fn stacking(o: &Observation, w: &super::ios_ax::Window) -> u8 {
    let beside = |kind| o.windows.iter().any(|other| other.kind == kind && other.pid == w.pid);
    match w.kind {
        WindowKind::Alert if beside(WindowKind::Keyboard) => 2,
        WindowKind::Alert => 0,
        WindowKind::Keyboard if beside(WindowKind::Alert) => 1,
        WindowKind::System if super::ios_ax::banner(w) => 3,
        WindowKind::System if super::ios_ax::control_center(w) => 4,
        WindowKind::Keyboard => 5,
        WindowKind::System if super::ios_ax::cover_sheet(w) => 6,
        WindowKind::Application => 7,
        WindowKind::System => 8,
    }
}

/// The window id a window key gives before clashes: FNV-1a 64 of the key, in 31 bits.
pub fn window_id(key: &str) -> i64 {
    i64::try_from(wire::fnv1a64(key.as_bytes()) & 0x7fff_ffff).unwrap_or(0)
}

/// `o`'s windows topmost first, each as its index in `o.windows` and the `id` the frame gives it.
pub(crate) fn window_ids(o: &Observation) -> Vec<(usize, i64)> {
    let mut order: Vec<usize> = (0..o.windows.len()).collect();
    order.sort_by_key(|&i| stacking(o, &o.windows[i]));
    let mut ids: HashSet<i64> = HashSet::new();
    order
        .into_iter()
        .map(|i| {
            let w = &o.windows[i];
            let window_key = w.root.native.get("key").and_then(Value::as_str).map_or_else(|| format!("window{i}"), str::to_string);
            let mut id = window_id(&window_key);
            while !ids.insert(id) {
                id = (id + 1) & 0x7fff_ffff;
            }
            (i, id)
        })
        .collect()
}

/// The node an observe frame of `o` sends as `key` in the window `window` (its `id`), with its
/// window: what `act` acts on (#2429). Keys are given as [`observe_frame`] gives them, so a key
/// suffixed `#n` there names the same node here. `None` when the window or the key is gone.
pub fn locate<'a>(o: &'a Observation, window: i64, key: &str) -> Option<(&'a super::ios_ax::Window, &'a A11yNode)> {
    locate_in(o, &window_ids(o), window, key)
}

/// [`locate`] with `o`'s windows and their ids given ([`window_ids`]).
pub(super) fn locate_in<'a>(
    o: &'a Observation,
    order: &[(usize, i64)],
    window: i64,
    key: &str,
) -> Option<(&'a super::ios_ax::Window, &'a A11yNode)> {
    let (i, _) = order.iter().copied().find(|&(_, id)| id == window)?;
    let w = &o.windows[i];
    let mut keys = HashSet::new();
    find_keyed(&w.root, key, &mut keys).map(|n| (w, n))
}

/// The key an observe frame sends for `target`, a node of the tree at `root` (found by identity):
/// what `act` takes to name it, with the `#n` a clash gets. `None` when `target` isn't in the tree.
pub fn key_of(root: &A11yNode, target: &A11yNode) -> Option<String> {
    fn walk(n: &A11yNode, target: &A11yNode, keys: &mut HashSet<String>) -> Option<String> {
        let base = match n.native.get("key") {
            Some(Value::String(k)) => k.clone(),
            _ => format!("p{}", n.id),
        };
        let mut key = base.clone();
        let mut again = 0;
        while !keys.insert(key.clone()) {
            again += 1;
            key = format!("{base}#{again}");
        }
        if std::ptr::eq(n, target) {
            return Some(key);
        }
        n.children.iter().find_map(|c| walk(c, target, keys))
    }
    walk(root, target, &mut HashSet::new())
}

/// The node of `n`'s subtree whose key, given in [`node`]'s order (`keys` holding those taken), is
/// `want`.
fn find_keyed<'a>(n: &'a A11yNode, want: &str, keys: &mut HashSet<String>) -> Option<&'a A11yNode> {
    let base = match n.native.get("key") {
        Some(Value::String(k)) => k.clone(),
        _ => format!("p{}", n.id),
    };
    let mut key = base.clone();
    let mut again = 0;
    while !keys.insert(key.clone()) {
        again += 1;
        key = format!("{base}#{again}");
    }
    if key == want {
        return Some(n);
    }
    n.children.iter().find_map(|c| find_keyed(c, want, keys))
}

/// `o`, read from a `screen`, as an observe frame.
pub fn observe_frame(o: &Observation, screen: Screen, read: &Read) -> Value {
    let order = window_ids(o);
    let count = order.len();
    let rotation = read.rotation % 4;
    let (display_w, display_h) = display_size(screen, rotation);
    let mut focus = Value::Null;
    let mut windows = Vec::with_capacity(count);
    for (place, &(i, id)) in order.iter().enumerate() {
        let w = &o.windows[i];
        let mut keys = HashSet::new();
        let root = node(&w.root, &mut keys);
        if let Some(f) = o.focus.as_ref().filter(|f| f.window == i)
            && let Some(key) = &f.key
        {
            // The key as sent: the first node holding it keeps it unsuffixed.
            focus = json!({"window": id, "node": key});
        }
        let bounds = w.bounds.unwrap_or(super::Bounds { x: 0, y: 0, width: to_i32(display_w), height: to_i32(display_h) });
        let mut v = json!({
            "id": id,
            "kind": kind(w.kind),
            "pid": w.pid,
            "app": w.bundle_id,
            "bounds": bounds,
            "display": 0,
            "layer": i64::try_from(count - place).unwrap_or(i64::MAX),
            "active": w.focused,
            "focused": w.focused,
            "title": Value::Null,
            "pip": false,
            "root": root,
        });
        v["hash"] = json!(wire::window_hash(&v));
        windows.push(v);
    }
    let mut frame = json!({
        "wire": WIRE,
        "frame": "observe",
        "platform": "ios",
        "device": read.device,
        "epoch": read.epoch,
        "seq": read.seq,
        "captured_ns": read.captured_ns,
        "device_uptime_ms": read.device_uptime_ms,
        "source": SOURCE,
        "read_ms": read_ms(o.helper_ms),
        "displays": [{"id": 0, "width": display_w, "height": display_h, "scale": screen.scale, "rotation": rotation}],
        "focus": focus,
        "errors": errors(o).into_iter().chain(read.rotation_error.map(rotation_error)).chain(read.turning.then(turning_error)).collect::<Vec<_>>(),
        "windows": windows,
    });
    if read.turning {
        frame["displays"][0]["rotation"] = Value::Null;
    }
    if let Some(area) = &read.safe_area {
        frame["displays"][0]["safe_area"] = json!(area);
    }
    if let Some(on) = o.automation {
        frame["automation"] = json!(on);
    }
    frame["keyboard"] = json!(keyboard::of_frame(&frame));
    wire::stamp_screen_identity(&mut frame);
    frame
}

fn to_i32(n: u32) -> i32 {
    i32::try_from(n).unwrap_or(i32::MAX)
}

fn read_ms(ms: f64) -> u64 {
    if ms.is_finite() && ms > 0.0 { ms.round() as u64 } else { 0 }
}

/// A node with its `key` (unique in the window, `keys` holding those taken) and without the native
/// fields the wire doesn't send.
fn node(n: &A11yNode, keys: &mut HashSet<String>) -> Value {
    let base = match n.native.get("key") {
        Some(Value::String(k)) => k.clone(),
        _ => format!("p{}", n.id),
    };
    let mut key = base.clone();
    let mut again = 0;
    while !keys.insert(key.clone()) {
        again += 1;
        key = format!("{base}#{again}");
    }
    let children: Vec<Value> = n.children.iter().map(|c| node(c, keys)).collect();
    let mut out = Map::new();
    out.insert("key".into(), json!(key));
    out.insert("id".into(), json!(n.id));
    out.insert("role".into(), json!(n.role));
    out.insert("label".into(), json!(n.label));
    out.insert("value".into(), json!(n.value));
    out.insert("hint".into(), json!(n.hint));
    out.insert("identifier".into(), json!(n.identifier));
    out.insert("bounds".into(), json!(n.bounds));
    out.insert("enabled".into(), json!(n.enabled));
    out.insert("focusable".into(), json!(n.focusable));
    out.insert("focused".into(), json!(n.focused));
    out.insert("selected".into(), json!(n.selected));
    out.insert("checked".into(), json!(n.checked));
    out.insert("heading".into(), json!(n.heading));
    out.insert("actions".into(), json!(n.actions));
    out.insert("order".into(), json!(n.order));
    if !n.visible {
        out.insert("visible".into(), json!(false));
    }
    out.insert(
        "native".into(),
        Value::Object(
            n.native.iter().filter(|(k, _)| !matches!(k.as_str(), "key" | "ax_id")).map(|(k, v)| (k.clone(), v.clone())).collect(),
        ),
    );
    out.insert("children".into(), Value::Array(children));
    Value::Object(out)
}

#[cfg(test)]
#[path = "ios_wire_tests.rs"]
mod tests;
