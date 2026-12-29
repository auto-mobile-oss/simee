//! Android's stock observe and act path (#2432): `uiautomator dump` as a wire format v1 observe
//! frame, and a node action as `input` commands at the node's bounds.
//!
//! The native path is simee's UiAutomation server (`wire.rs`, #2104); this is what the stock tools
//! give instead, read as far as a dump allows, so a client reads one frame shape from either. What
//! a dump can't give is left out or null, never made up (`docs/observe.md` "The stock path (Android)"):
//!
//! - Node keys are paths (`p0.1.2`), the form the native reader falls back to: a dump has no source
//!   node id. A path names a position, so a key outlives no change above it.
//! - Windows are the dump's window roots. A dump names no window id, type, layer, title or focus:
//!   `id` is FNV-1a of the window's display, package and root class in 31 bits (the next free id on a
//!   clash); `kind` is `alert` by the native rule (the dialog's resource ids), `system` for SystemUI's (and its `com.android.systemui.*` siblings', #4503)
//!   package and `app` otherwise; `layer` counts down from the first window listed; `active` and
//!   `focused` are the window holding the focused node, else the first app window. `pid` and `title`
//!   are null and `pip` false, as natively for `pid`.
//! - Nodes have no `heading` (null), a non-field's `value` (the state description) is null, `hint`
//!   is null before API 34 (whose dump adds it), and `actions` are those `input` can perform here,
//!   from the dump's flags ([`stock_actions`]). `native` has `flags` (the dump's own ones, and
//!   `visible_to_user` for a node with a box on the screen: a dump lists rows scrolled out of a
//!   list with an empty one), `text`, `desc`, `class`, `resource-id`,
//!   `package` and `drawing-order` (API 34); none of `links`, `state_description`, `error`,
//!   `pane_title`, `tooltip`, `unique_id`, `range`, `collection`, `collection_item`, `input_type`,
//!   `live_region` or `max_text_length`.
//! - A display has `insets` as the native reader's (#4568, [`window_insets`]) when the read's
//!   `dumpsys window displays` came whole from API 30+ and describes the frame's screen, else none.
//! - The envelope's `source` is `uiautomator`, `read_ms` is the host's round trip of the read (a
//!   dump says nothing of its own time), and `keyboard` is left out: a dump lists no input method
//!   window (the `keyboard` method's stock path reads `dumpsys input_method`). Where the keyboard
//!   is comes from the window manager's lines instead (API 30 and up, #4502): a `keyboard` window on
//!   top with its box and no nodes, so a tap keeps off it ([`window_insets::keyboard`]).

use std::collections::{BTreeMap, HashSet};
use std::time::Duration;

use serde_json::{Map, Value, json};

use super::act::{Act, Acted};
use super::uiautomator::{parse_bounds, role_for_class};
use super::window_insets::{self, Window};
use super::wire::{self, ObserveFrame};
use super::{Bounds, Role};

/// The frames' `source`.
pub const SOURCE: &str = "uiautomator";

/// The shell line that reads everything a stock frame holds, in one `adb exec-out`: the uptime,
/// the display's size and density, then the dump (`/dev/tty` is the command's stdout under
/// `exec-out`; not `--compressed`, so the views accessibility ignores are in it, as natively).
///
/// After the dump, in the same call (#4568), the display's insets: `dumpsys window displays` cut
/// to the lines [`window_insets`] reads and the input method window's (#4735), between two marker lines, on a device at the insets'
/// API floor; the first marker line carries the API level. The dump is read last so that the
/// frame is never later than the insets: a turn between the two is seen by comparing rotations.
pub const READ: &str = concat!(
    "cat /proc/uptime; wm size; wm density; uiautomator dump /dev/tty; ",
    "s=$(getprop ro.build.version.sdk); echo \"--simee-window-displays-- sdk=$s\"; ",
    "if [ \"${s:-0}\" -ge 30 ]; then dumpsys window displays | grep -E '^ *(Display: |DisplayFrames |InsetsSource)|^ *mDisplayCutout='; ",
    "dumpsys window InputMethod | grep -E '^ *(mDisplayId=|touchable region=)'; fi; ",
    "echo --simee-window-displays-end--"
);

/// The part of [`READ`] after its dump: what the window manager says, for `Window::split`.
pub fn window_read() -> &'static str {
    READ.split_once("/dev/tty; ").map_or(READ, |(_, after)| after)
}

/// [`READ`] with the dump given at most `limit` on the device, whose own `timeout` ends it: ended from
/// here, uiautomator would keep the device's one UiAutomation connection until it gave up by itself. A
/// device too old to have `timeout` runs the dump without a limit.
pub fn read_within(limit: Duration) -> String {
    // `timeout 0` is no limit at all.
    let secs = limit.max(Duration::from_millis(1)).as_secs_f64();
    READ.replacen("uiautomator dump", &format!("$(command -v timeout >/dev/null && echo timeout {secs:.3}) uiautomator dump"), 1)
}

/// What the stock read printed, taken apart ([`split_read`]).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Printed {
    /// The device's uptime, from `/proc/uptime`.
    pub uptime_ms: Option<u64>,
    /// `wm size`: the override size when one is set, else the physical one, in the display's
    /// natural orientation.
    pub size: Option<(i32, i32)>,
    /// `wm density`: the override density when one is set, else the physical one, in dpi.
    pub density: Option<u32>,
    /// The dump, from `<?xml` or `<hierarchy` on (up to the window manager's lines).
    pub xml: String,
    /// The device's API level and `dumpsys window displays`, when the read printed them whole.
    pub window: Window,
}

/// [`READ`]'s output taken apart. A dump that failed leaves `xml` as what uiautomator printed.
pub fn split_read(text: &str) -> Printed {
    let window = Window::split(text);
    let text = text.rfind(window_insets::BEGIN).map_or(text, |i| &text[..i]);
    let start = text.find("<?xml").or_else(|| text.find("<hierarchy"));
    let (head, xml) = match start {
        Some(i) => (&text[..i], &text[i..]),
        None => (text, text),
    };
    let mut out = Printed { xml: xml.to_owned(), window, ..Printed::default() };
    // What a dump that failed said: the lines that aren't the other commands' answers.
    let mut said = Vec::new();
    let (mut size, mut override_size, mut density, mut override_density) = (None, None, None, None);
    for line in head.lines().map(str::trim) {
        if let Some(v) = line.strip_prefix("Physical size:") {
            size = parse_size(v);
        } else if let Some(v) = line.strip_prefix("Override size:") {
            override_size = parse_size(v);
        } else if let Some(v) = line.strip_prefix("Physical density:") {
            density = v.trim().parse().ok();
        } else if let Some(v) = line.strip_prefix("Override density:") {
            override_density = v.trim().parse().ok();
        } else if out.uptime_ms.is_none()
            && let Some(first) = line.split_whitespace().next()
            && let Ok(s) = first.parse::<f64>()
            && s.is_finite()
            && s >= 0.0
        {
            out.uptime_ms = Some((s * 1000.0).round() as u64);
        } else if !line.is_empty() {
            said.push(line);
        }
    }
    out.size = override_size.or(size);
    out.density = override_density.or(density);
    if start.is_none() {
        out.xml = said.join("\n");
    }
    out
}

fn parse_size(v: &str) -> Option<(i32, i32)> {
    let (w, h) = v.trim().split_once('x')?;
    Some((w.trim().parse().ok()?, h.trim().parse().ok()?))
}

/// The envelope fields of a stock read that only the host knows.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StockRead {
    /// The device as simee names it (the emulator's serial).
    pub device: String,
    /// This process's stock epoch: `seq` counts within it.
    pub epoch: String,
    pub seq: u64,
    /// When the read arrived, on the host's raw monotonic clock.
    pub captured_ns: u64,
    /// The host's round trip of the read, in ms.
    pub read_ms: u64,
}

/// The stock read `printed` (and `read`'s envelope fields) as an observe frame. An error when the
/// dump isn't one (uiautomator's own message is in it).
pub fn observe_frame(printed: &Printed, read: &StockRead) -> Result<Value, String> {
    let start = printed.xml.find("<hierarchy").ok_or_else(|| {
        let said = printed.xml.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("nothing");
        format!("uiautomator printed no dump: {said}")
    })?;
    let body = &printed.xml[start..];
    let end = body.find("</hierarchy>").map_or(body.len(), |i| i + "</hierarchy>".len());
    let doc = roxmltree::Document::parse(&body[..end]).map_err(|e| format!("the uiautomator dump isn't well-formed XML: {e}"))?;
    let hierarchy = doc.root_element();
    let rotation = hierarchy.attribute("rotation").and_then(|r| r.parse::<u8>().ok()).unwrap_or(0) % 4;
    let roots: Vec<roxmltree::Node> = hierarchy.children().filter(|n| n.has_tag_name("node")).collect();

    let mut windows: Vec<Map<String, Value>> = Vec::with_capacity(roots.len());
    let mut ids = HashSet::new();
    let mut focus: Option<(usize, String)> = None;
    for (i, root) in roots.iter().enumerate() {
        let package = text_attr(*root, "package");
        let display = root.attribute("display-id").and_then(|d| d.parse::<i64>().ok()).unwrap_or(0);
        let mut id = window_id(display, package.as_deref(), root.attribute("class").unwrap_or_default());
        while !ids.insert(id) {
            id = (id + 1) & 0x7fff_ffff;
        }
        let mut order = 0;
        let mut identifiers = Vec::new();
        let mut focused = None;
        let tree = node(*root, "0", &mut order, package.as_deref(), &mut identifiers, &mut focused);
        if focus.is_none()
            && let Some(key) = focused
        {
            focus = Some((i, key));
        }
        let bounds = root.attribute("bounds").and_then(parse_bounds).unwrap_or_default();
        let base = if package.as_deref().is_some_and(super::android_press::is_system_ui) { "system" } else { "app" };
        let kind = if identifiers.iter().any(|id| dialog_id(id)) { "alert" } else { base };
        let mut w = Map::new();
        w.insert("id".into(), json!(id));
        w.insert("kind".into(), json!(kind));
        w.insert("app".into(), json!(package));
        w.insert("bounds".into(), json!(bounds));
        w.insert("display".into(), json!(display));
        w.insert("layer".into(), json!(i64::try_from(roots.len() - i).unwrap_or(i64::MAX)));
        w.insert("pip".into(), json!(false));
        w.insert("root".into(), tree);
        windows.push(w);
    }
    // The window holding the focused node is the one being used; without one, the first app's. A dump
    // of one window is the active one's, SystemUI's too (the open shade).
    let app = || windows.iter().position(|w| w["kind"] != "system");
    let active = focus.as_ref().map(|(i, _)| *i).or_else(app).or_else(|| (windows.len() == 1).then_some(0));
    for (i, w) in windows.iter_mut().enumerate() {
        w.insert("active".into(), json!(Some(i) == active));
        w.insert("focused".into(), json!(Some(i) == active));
        let hash = wire::window_hash(&Value::Object(w.clone()));
        w.insert("hash".into(), json!(hash));
    }
    let focus = focus.map_or(Value::Null, |(i, key)| json!({"window": windows[i]["id"], "node": key}));
    let mut displays: BTreeMap<i64, Value> = BTreeMap::new();
    for w in &windows {
        let display = w["display"].as_i64().unwrap_or(0);
        displays.entry(display).or_insert_with(|| describe_display(display, printed, rotation, &windows));
    }
    if displays.is_empty() {
        displays.insert(0, describe_display(0, printed, rotation, &windows));
    }
    for d in displays.values_mut() {
        add_insets(d, &printed.window);
    }
    // The keyboard is over every window the dump lists: topmost first.
    let keyboards: Vec<_> = displays.values().filter_map(|d| keyboard_window(d, &printed.window, windows.len() + 1, &mut ids)).collect();
    windows.splice(0..0, keyboards);
    let mut frame = json!({
        "wire": wire::WIRE,
        "frame": "observe",
        "platform": "android",
        "device": read.device,
        "epoch": read.epoch,
        "seq": read.seq,
        "captured_ns": read.captured_ns,
        "device_uptime_ms": printed.uptime_ms.unwrap_or(0),
        "source": SOURCE,
        "read_ms": read.read_ms,
        "displays": displays.into_values().collect::<Vec<_>>(),
        "focus": focus,
        "windows": windows,
    });
    // The window in front, and no node with accessibility focus: a dump doesn't say which has it.
    wire::derive_into(&mut frame)?;
    Ok(frame)
}

/// The id a stock frame gives a window before clashes: FNV-1a 64 of `<display>/<package>/<root
/// class>`, in 31 bits, so the same window keeps it from one read to the next.
pub fn window_id(display: i64, package: Option<&str>, class: &str) -> i64 {
    let key = format!("{display}/{}/{class}", package.unwrap_or_default());
    i64::try_from(wire::fnv1a64(key.as_bytes()) & 0x7fff_ffff).unwrap_or(0)
}

/// A display of the frame: `wm size` (turned with the content) and `wm density` where they were
/// read, else the box of its windows at the baseline density.
fn describe_display(id: i64, printed: &Printed, rotation: u8, windows: &[Map<String, Value>]) -> Value {
    let (width, height) = match printed.size.filter(|_| id == 0) {
        Some((w, h)) if rotation % 2 == 1 => (h, w),
        Some(size) => size,
        None => {
            let boxes: Vec<Bounds> = windows
                .iter()
                .filter(|w| w["display"].as_i64() == Some(id))
                .filter_map(|w| serde_json::from_value::<Bounds>(w["bounds"].clone()).ok())
                .collect();
            (boxes.iter().map(|b| b.x + b.width).max().unwrap_or(0), boxes.iter().map(|b| b.y + b.height).max().unwrap_or(0))
        }
    };
    let scale = f64::from(printed.density.unwrap_or(160)) / 160.0;
    json!({"id": id, "width": width, "height": height, "scale": scale, "rotation": rotation})
}

/// A display's id, size and rotation, as [`window_insets`] matches them to its dump.
fn screen(display: &Value) -> Option<(i64, (i32, i32), u8)> {
    let edge = |name: &str| i32::try_from(display[name].as_i64()?).ok();
    Some((display["id"].as_i64()?, (edge("width")?, edge("height")?), u8::try_from(display["rotation"].as_u64()?).ok()?))
}

/// A display's `insets`, when the stock read has a whole window manager dump for the screen the
/// frame reads ([`window_insets::display_insets`]); the display as it was otherwise.
fn add_insets(display: &mut Value, window: &Window) {
    if let Some((id, size, rotation)) = screen(display)
        && let Some(insets) = window_insets::display_insets(window, id, size, rotation)
        && let Ok(v) = serde_json::to_value(insets)
    {
        display["insets"] = v;
    }
}

/// The software keyboard's window on a display that shows it (#4502): its box from the window
/// manager's lines ([`window_insets::keyboard`]), with no nodes (a dump never has its keys), no
/// package or title (those lines don't say), and never the active or focused window.
fn keyboard_window(display: &Value, window: &Window, layer: usize, ids: &mut HashSet<i64>) -> Option<Map<String, Value>> {
    let (display, size, rotation) = screen(display)?;
    let bounds = window_insets::keyboard(window, display, size, rotation)?;
    let mut id = window_id(display, None, "keyboard");
    while !ids.insert(id) {
        id = (id + 1) & 0x7fff_ffff;
    }
    let mut w = json!({
        "id": id, "kind": "keyboard", "app": null, "title": null, "bounds": bounds, "display": display, "layer": layer,
        "active": false, "focused": false, "pip": false, "root": null,
    });
    w["hash"] = json!(wire::window_hash(&w));
    w.as_object().cloned()
}

fn text_attr(n: roxmltree::Node, name: &str) -> Option<String> {
    n.attribute(name).filter(|v| !v.is_empty()).map(str::to_owned)
}

/// One node and its subtree as the wire sends it (nulls left out, as the native reader leaves
/// them), keyed by its path; `identifiers` collects the resource ids and `focused` the first
/// focused node's key.
fn node(
    n: roxmltree::Node,
    path: &str,
    order: &mut u32,
    window_package: Option<&str>,
    identifiers: &mut Vec<String>,
    focused: &mut Option<String>,
) -> Value {
    let key = format!("p{path}");
    let flag = |name: &str| n.attribute(name) == Some("true");
    let class = text_attr(n, "class");
    let kids: Vec<roxmltree::Node> = n.children().filter(|c| c.has_tag_name("node")).collect();
    let role = role_for_class(class.as_deref().unwrap_or_default(), flag("clickable"), !kids.is_empty());
    // A password field's text never reaches a frame: one `•` per character, as the native reader sends.
    let text = text_attr(n, "text").map(|t| if flag("password") { super::uiautomator::mask_password(&t) } else { t });
    let desc = text_attr(n, "content-desc");
    let identifier = text_attr(n, "resource-id");
    let bounds = n.attribute("bounds").and_then(parse_bounds);
    // A dump lists rows scrolled out of a list with an empty box; the framework calls those not
    // visible to the user, and every node with a box on the screen visible.
    let shown = bounds.is_some_and(|b| b.width > 0 && b.height > 0);
    if let Some(id) = &identifier {
        identifiers.push(id.clone());
    }
    if flag("focused") && focused.is_none() {
        *focused = Some(key.clone());
    }
    let mut m = Map::new();
    m.insert("key".into(), json!(key));
    m.insert("id".into(), json!(path));
    m.insert("role".into(), json!(role));
    let (label, value) = if role == Role::TextField { (desc.clone(), text.clone()) } else { (desc.clone().or(text.clone()), None) };
    put(&mut m, "label", label);
    put(&mut m, "value", value);
    put(&mut m, "hint", text_attr(n, "hint"));
    put(&mut m, "identifier", identifier.clone());
    put(&mut m, "bounds", bounds);
    m.insert("enabled".into(), json!(flag("enabled")));
    m.insert("focusable".into(), json!(flag("focusable")));
    m.insert("focused".into(), json!(flag("focused")));
    m.insert("selected".into(), json!(flag("selected")));
    if flag("checkable") {
        m.insert("checked".into(), json!(flag("checked")));
    }
    m.insert("actions".into(), json!(stock_actions(role, &|name| flag(name))));
    m.insert("order".into(), json!(*order));
    *order += 1;
    let mut native = Map::new();
    let names: Vec<&str> = FLAGS.iter().filter(|(_, attr)| attr.map_or(shown, flag)).map(|(name, _)| *name).collect();
    native.insert("flags".into(), json!(names));
    put(&mut native, "text", text);
    put(&mut native, "desc", desc);
    put(&mut native, "class", class);
    put(&mut native, "resource-id", identifier);
    put(&mut native, "package", text_attr(n, "package").or_else(|| window_package.map(str::to_owned)));
    if let Some(d) = n.attribute("drawing-order").and_then(|d| d.parse::<i64>().ok()).filter(|d| *d != 0) {
        native.insert("drawing-order".into(), json!(d));
    }
    m.insert("native".into(), Value::Object(native));
    let children: Vec<Value> =
        kids.iter().enumerate().map(|(i, c)| node(*c, &format!("{path}.{i}"), order, window_package, identifiers, focused)).collect();
    m.insert("children".into(), Value::Array(children));
    Value::Object(m)
}

fn put<T: serde::Serialize>(m: &mut Map<String, Value>, name: &str, v: Option<T>) {
    if let Some(v) = v {
        m.insert(name.into(), json!(v));
    }
}

/// The native reader's flag names a dump gives, in its order, each with the dump's attribute
/// (`None`: `visible_to_user`, which a dump doesn't say: a node with a box on the screen has it).
const FLAGS: &[(&str, Option<&str>)] = &[
    ("clickable", Some("clickable")),
    ("long_clickable", Some("long-clickable")),
    ("focusable", Some("focusable")),
    ("focused", Some("focused")),
    ("scrollable", Some("scrollable")),
    ("checkable", Some("checkable")),
    ("checked", Some("checked")),
    ("selected", Some("selected")),
    ("enabled", Some("enabled")),
    ("password", Some("password")),
    ("visible_to_user", None),
];

/// The actions the stock path performs (`input`), as a node's flags allow them: `focus` (a tap)
/// on a focusable node that isn't focused, `click` (a tap), `long_click` (a held press),
/// `scroll_forward` and `scroll_backward` (a swipe across the node), and `set_text` (a tap, the
/// field emptied with Delete, the text typed) on an enabled text field.
pub fn stock_actions(role: Role, flag: &dyn Fn(&str) -> bool) -> Vec<&'static str> {
    let mut out = Vec::new();
    if flag("focusable") && !flag("focused") {
        out.push("focus");
    }
    if flag("clickable") {
        out.push("click");
    }
    if flag("long-clickable") {
        out.push("long_click");
    }
    if flag("scrollable") {
        out.extend(["scroll_forward", "scroll_backward"]);
    }
    if role == Role::TextField && flag("enabled") {
        out.push("set_text");
    }
    out
}

/// The native rule for a dialog's window (`SimeeUi.dialogId`, `docs/observe.md` "Windows"):
/// AlertDialog's title or buttons, or the permission controller's grant dialog.
pub fn dialog_id(id: &str) -> bool {
    let Some((package, name)) = id.split_once(":id/") else { return false };
    if name == "alertTitle" {
        return true;
    }
    if package == "android" && matches!(name, "button1" | "button2" | "button3") {
        return true;
    }
    let permissions = package.ends_with(".permissioncontroller") || package.ends_with(".packageinstaller");
    permissions && (name == "grant_dialog" || (name.starts_with("permission_") && name.ends_with("_button")))
}

// ---- Acting through `input` -------------------------------------------------------------------

/// How long a long press holds, in ms (Android's long-press timeout is 400 ms by default; 1 s
/// clears a slower setting too).
pub const LONG_PRESS_MS: u32 = 1000;
/// How long a scroll's swipe takes, in ms.
pub const SCROLL_MS: u32 = 300;

/// The `input` lines that perform a stock action, and whether the node listed it. The lines hold
/// a `set_text`'s text, which may be a secret: run them off the host's command line and never
/// echo them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StockInput {
    pub lines: Vec<String>,
    pub offered: bool,
}

impl StockInput {
    /// The lines as one shell script that stops at the first that fails.
    pub fn script(&self) -> String {
        self.lines.join(" && ")
    }

    /// What `act` answers once the lines ran: `accepted` says the input was delivered (the stock
    /// tools can't say whether the app took it).
    pub fn acted(&self) -> Acted {
        Acted { accepted: true, offered: Some(self.offered), held: None }
    }
}

/// The stock path's plan for `act` on `frame` (a stock observe frame read just now): the node the
/// window and key name, checked against `expect`, and the `input` lines at its bounds. `stale: `
/// when the window or key is gone or the node differs from `expect`; an action the stock path
/// can't perform is refused before anything runs.
pub fn plan(frame: &ObserveFrame, act: &Act) -> Result<StockInput, String> {
    let window = frame.windows.iter().find(|w| w.id == act.window).ok_or_else(|| {
        format!(
            "stale: window {} isn't on the screen now (a stock read names windows by display, package and root class): observe again",
            act.window
        )
    })?;
    let node = window
        .root
        .as_ref()
        .and_then(|r| r.walk().into_iter().find(|n| n.key == act.key))
        .ok_or_else(|| format!("stale: window {} has no node {} now: observe again", act.window, act.key))?;
    if let Some(expect) = &act.expect {
        for (name, want) in expect {
            let have = match name.as_str() {
                "label" => &node.label,
                "value" => &node.value,
                "identifier" => &node.identifier,
                _ => continue,
            };
            if json!(have) != *want {
                return Err(format!("stale: node {} of window {} no longer shows the expected {name}: observe again", act.key, act.window));
            }
        }
    }
    let offered = node.actions.iter().any(|a| *a == act.performs || (act.action == super::act::CLEAR_TEXT && a == "set_text"));
    // An action the stock path doesn't perform is unsupported whatever covers the node.
    if !STOCK_ACTIONS.contains(&act.performs.as_str()) {
        return Err(format!(
            "unsupported: the stock path performs {} through `input`; `{}` needs the native reader (backend native)",
            STOCK_ACTIONS.join(", "),
            act.performs
        ));
    }
    let typed = act.bundle.iter().find(|e| e["type"] == "chars").and_then(|e| e["value"].as_str()).unwrap_or_default();
    if act.performs == "set_text"
        && let Some(c) = typed.chars().find(|c| !(' '..='~').contains(c))
    {
        let what = if c.is_control() { "a control character".to_owned() } else { "a character outside printable ASCII".to_owned() };
        return Err(format!(
            "unsupported: stock set_text types with `input text`, which can't type {what}: use backend native, or tap the field and `type`"
        ));
    }
    // Off the keyboard and any window over the node's (#4460), not the center of its box.
    let place = frame.windows.iter().position(|w| w.id == act.window).expect("the window was found above");
    let ((cx, cy), b) = super::android_press::tap_target(frame, place, window, node).map_err(|b| b.reason())?;
    let tap = format!("input tap {cx} {cy}");
    let lines = match act.performs.as_str() {
        "click" | "focus" => vec![tap],
        "long_click" => vec![format!("input swipe {cx} {cy} {cx} {cy} {LONG_PRESS_MS}")],
        "scroll_forward" | "scroll_backward" => {
            let forward = act.performs == "scroll_forward";
            let horizontal =
                node.native.get("class").and_then(Value::as_str).is_some_and(|c| c.contains("Horizontal") || c.contains("ViewPager"));
            let (near, far) =
                if horizontal { (b.x + b.width / 4, b.x + b.width * 3 / 4) } else { (b.y + b.height / 4, b.y + b.height * 3 / 4) };
            // Inside the part of the node a finger reaches: on the screen and off any window over it.
            // Forward shows what is after: the finger moves from the far edge toward the near one.
            let (from, to) = if forward { (far, near) } else { (near, far) };
            if horizontal {
                vec![format!("input swipe {from} {cy} {to} {cy} {SCROLL_MS}")]
            } else {
                vec![format!("input swipe {cx} {from} {cx} {to} {SCROLL_MS}")]
            }
        }
        "set_text" => {
            let text = typed;
            let mut lines = vec![tap];
            // Emptied from its end: one Delete per character it holds now. A dump's `text` is the
            // hint while the field is empty, so a value equal to the hint holds nothing. A
            // multi-line field's End only reaches the end of the tapped line, so the same number
            // of forward Deletes takes what follows it.
            let shown = node.value.as_deref().filter(|v| node.hint.as_deref() != Some(*v));
            let held = shown.map_or(0, |v| v.chars().count());
            if held > 0 {
                let forward = if shown.is_some_and(|v| v.contains('\n')) { " KEYCODE_FORWARD_DEL".repeat(held) } else { String::new() };
                lines.push(format!("input keyevent KEYCODE_MOVE_END{}{forward}", " KEYCODE_DEL".repeat(held)));
            }
            lines.extend(text_chunks(text).into_iter().map(|chunk| format!("input text {}", quote(&chunk))));
            lines
        }
        other => {
            return Err(format!(
                "unsupported: the stock path performs {} through `input`; `{other}` needs the native reader (backend native)",
                STOCK_ACTIONS.join(", ")
            ));
        }
    };
    Ok(StockInput { lines, offered })
}

/// Every action the stock path performs (`clear_text` is `set_text` with no text).
pub const STOCK_ACTIONS: &[&str] = &["click", "focus", "long_click", "scroll_forward", "scroll_backward", "set_text", "clear_text"];

/// `text` cut so no piece holds `%s`, which `input text` types as a space: the `%` ends one piece
/// and the `s` starts the next. Empty text is no piece.
pub fn text_chunks(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(i) = rest.find("%s") {
        out.push(rest[..=i].to_owned());
        rest = &rest[i + 1..];
    }
    if !rest.is_empty() {
        out.push(rest.to_owned());
    }
    out
}

/// `s` as one word for the guest's shell.
pub fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

#[cfg(test)]
#[path = "uiautomator_wire_tests.rs"]
mod tests;
