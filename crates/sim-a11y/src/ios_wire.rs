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
//! - Windows are topmost first by kind: alerts, the keyboard, apps' windows, then SpringBoard's,
//!   each kind in the helper's order; `layer` is that position (higher on top), not the window
//!   level, which the helper doesn't read.
//! - `keyboard` is the keyboard's state (`keyboard::of_frame`): shown, its layout and its return key.
//! - One display, id 0: the screen's pixels and scale, `rotation` 0 (the helper doesn't read the
//!   interface orientation yet).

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
#[derive(Clone, Copy, Debug)]
pub struct Read<'a> {
    pub device: &'a str,
    pub epoch: &'a str,
    pub seq: u64,
    /// When simee received the read, on the host's raw monotonic clock.
    pub captured_ns: u64,
    /// The device's uptime when the read ended.
    pub device_uptime_ms: u64,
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

/// Lower is nearer the top.
fn stacking(kind: WindowKind) -> u8 {
    match kind {
        WindowKind::Alert => 0,
        WindowKind::Keyboard => 1,
        WindowKind::Application => 2,
        WindowKind::System => 3,
    }
}

/// The window id a window key gives before clashes: FNV-1a 64 of the key, in 31 bits.
pub fn window_id(key: &str) -> i64 {
    i64::try_from(wire::fnv1a64(key.as_bytes()) & 0x7fff_ffff).unwrap_or(0)
}

/// `o`'s windows topmost first, each as its index in `o.windows` and the `id` the frame gives it.
pub(crate) fn window_ids(o: &Observation) -> Vec<(usize, i64)> {
    let mut order: Vec<usize> = (0..o.windows.len()).collect();
    order.sort_by_key(|&i| stacking(o.windows[i].kind));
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
    let (i, _) = window_ids(o).into_iter().find(|&(_, id)| id == window)?;
    let w = &o.windows[i];
    let mut keys = HashSet::new();
    find_keyed(&w.root, key, &mut keys).map(|n| (w, n))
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
        let bounds = w.bounds.unwrap_or(super::Bounds { x: 0, y: 0, width: to_i32(screen.width_px), height: to_i32(screen.height_px) });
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
        "displays": [{"id": 0, "width": screen.width_px, "height": screen.height_px, "scale": screen.scale, "rotation": 0}],
        "focus": focus,
        "windows": windows,
    });
    if let Some(on) = o.automation {
        frame["automation"] = json!(on);
    }
    frame["keyboard"] = json!(keyboard::of_frame(&frame));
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
    let mut native = n.native.clone();
    let base = match native.remove("key") {
        Some(Value::String(k)) => k,
        _ => format!("p{}", n.id),
    };
    native.remove("ax_id");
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
    out.insert("native".into(), Value::Object(native.into_iter().collect()));
    out.insert("children".into(), Value::Array(children));
    Value::Object(out)
}

#[cfg(test)]
#[path = "ios_wire_tests.rs"]
mod tests;
