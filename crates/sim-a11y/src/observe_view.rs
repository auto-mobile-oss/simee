//! AutoMobile's tree on `observe` and `watch` (#4462), the windows that have none (#4468) and the
//! frame's own `primary_window`, `foreground_activity` and `a11y_focus` (#4469), all over the v1
//! frames of `wire.rs` (`docs/observe.md` "AutoMobile's view").
//!
//! - [`automobile`] reads an Android observe frame as AutoMobile's CtrlProxy would for one display:
//!   [`super::automobile`]'s rules (extraction, wrapper pruning, 95% occlusion, the node and depth
//!   budget) applied per window, windows bottom first by layer then id, each window's kept tree
//!   under the keys the reader gave, so `act` still names them. `a11y_tree` applies the same rules
//!   but answers one tree with simee's own clipping; this answers a frame, so `watch` can diff it.
//!   A window with no root stays, saying why (`incomplete`), and the frame names the
//!   `ctrlProxyIncompleteReason` AutoMobile gives (`incomplete`).
//! - [`view_frame`] is [`automobile`] over a receiver's [`Frame`], which a feed's stream diffs with
//!   [`Frame::diff`] so a view's diffs are consistent from frame to frame.
//! - An iOS frame's view is [`super::ios_automobile`]'s; [`view_of`] and [`view_frame`] take either.
//! - [`supplement`] is AutoMobile's fallback for a frame with an unread window: the nodes a
//!   `uiautomator dump` has that the reader didn't, merged under that window, marked
//!   coordinate-only.

use std::collections::HashSet;

use serde_json::{Map, Value, json};

use super::automobile::{self as am, Captured, Rules};
use super::wire::{self, Frame, Node, ObserveFrame, Window};
use super::{A11yNode, Bounds, Role, hidden_regions, keyboard};

/// The name of AutoMobile's view in `view.name`, and the `view` parameter's value.
pub const AUTOMOBILE: &str = "automobile";

/// The key of a root the rules made (several nodes left at the top below API 30 go under one bare
/// node, which has none of its own).
pub(super) const BARE_ROOT: &str = "am:root";

/// The most dropped subtrees a view records in `covered`; the rest are counted in `covered_omitted`.
pub const MAX_COVERED: usize = 64;

/// The most named nodes of one dropped subtree a record keeps in `nodes`, and the most that all
/// the records of a view keep: a dialog over a whole screen drops a big tree, and the record is
/// there to be named, not to hold it.
pub const MAX_COVERED_NODES: usize = 64;
pub const MAX_COVERED_NODES_TOTAL: usize = 512;

/// The name of the view [`on_display`] makes (`view.name`).
pub const RAW: &str = "raw";

/// The member of AutoMobile's tree of every display that holds the other displays' frames, by id.
pub const OTHER_DISPLAYS: &str = "other_displays";

/// The display a call asks for (`display?` of `observe` and `watch`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DisplaySel {
    /// A display's `id` from observe.
    Id(i64),
    /// AutoMobile's `targetDisplayId` ([`target_display`]), taken at each read.
    Active,
    /// Every display: the frame as it is.
    All,
}

impl DisplaySel {
    /// `display?`: an integer id, `"active"` or `"all"`; `None` when left out.
    pub fn parse(v: Option<&Value>) -> Result<Option<DisplaySel>, String> {
        match v {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) if s == "active" => Ok(Some(DisplaySel::Active)),
            Some(Value::String(s)) if s == "all" => Ok(Some(DisplaySel::All)),
            Some(v) => match v.as_i64() {
                Some(id) => Ok(Some(DisplaySel::Id(id))),
                None => Err(format!("`display` is a display's `id` from observe, `active` or `all`, not {v}")),
            },
        }
    }

    /// The display this reads in `frame`; `None` for every display.
    pub fn resolve(self, frame: &ObserveFrame) -> Option<i64> {
        match self {
            DisplaySel::Id(id) => Some(id),
            DisplaySel::Active => Some(target_display(frame)),
            DisplaySel::All => None,
        }
    }
}

/// What a call asks of the frame: AutoMobile's tree or the reader's own, of which display.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ViewKey {
    /// `view: automobile`.
    pub automobile: bool,
    pub display: DisplaySel,
}

/// AutoMobile's `targetDisplayId` with no display asked for: display 0 while one of its windows is
/// focused or active, else the first display (by id) with a focused window, else the first with an
/// active one, else 0.
pub fn target_display(frame: &ObserveFrame) -> i64 {
    let mut ids: Vec<i64> = frame.windows.iter().map(|w| w.display).collect();
    ids.sort_unstable();
    ids.dedup();
    let any = |display: i64, has: fn(&Window) -> bool| frame.windows.iter().any(|w| w.display == display && has(w));
    if any(0, |w| w.focused || w.active) {
        return 0;
    }
    ids.iter().copied().find(|&d| any(d, |w| w.focused)).or_else(|| ids.iter().copied().find(|&d| any(d, |w| w.active))).unwrap_or(0)
}

/// The frame must have windows on `display` unless it has none at all (a mistyped id is an error,
/// not an empty frame).
fn check_display(frame: &ObserveFrame, display: i64) -> Result<(), String> {
    if frame.displays.iter().all(|d| d.id != display) && !frame.windows.is_empty() {
        let shown: Vec<String> = frame.displays.iter().map(|d| d.id.to_string()).collect();
        return Err(format!("display {display} isn't one the frame has windows on ({})", shown.join(", ")));
    }
    Ok(())
}

/// `observe`, an Android observe frame as JSON, cut to `display`: the windows AutoMobile reads for
/// it ([`am::windows_for_display`]: the display's own, and on display 0, while one of them is
/// focused or active, the keyboard and SystemUI windows of the others), each as the reader read it
/// and in the order the frame has them. `displays`, `focus`, `primary_window`, `a11y_focus`,
/// `keyboard` and `foreground_activity` are those of what is left, and `view` says `{name: "raw",
/// display, api: null}`.
pub fn on_display(observe: &Value, display: i64) -> Result<Value, String> {
    on_display_of(observe, &typed_android(observe)?, display)
}

fn typed_android(observe: &Value) -> Result<ObserveFrame, String> {
    let frame = ObserveFrame::from_value(observe)?;
    if frame.platform != "android" {
        return Err(format!("AutoMobile's display rules are Android's: this frame is {}'s", frame.platform));
    }
    if let Some(view) = &frame.view {
        return Err(format!("this frame is already the {} view", view.name));
    }
    Ok(frame)
}

fn on_display_of(observe: &Value, frame: &ObserveFrame, display: i64) -> Result<Value, String> {
    check_display(frame, display)?;
    let refs: Vec<am::WindowRef<'_>> = frame.windows.iter().map(Window::as_ref).collect();
    let chosen: HashSet<usize> = am::windows_for_display(display, &refs).into_iter().collect();
    let kept: Vec<Window> = frame.windows.iter().enumerate().filter(|(i, _)| chosen.contains(i)).map(|(_, w)| w.clone()).collect();
    let mut out: Map<String, Value> =
        observe.as_object().into_iter().flatten().filter(|(k, _)| k.as_str() != "windows").map(|(k, v)| (k.clone(), v.clone())).collect();
    let shown: HashSet<i64> = kept.iter().map(|w| w.display).chain([display]).collect();
    let displays: Vec<_> = frame.displays.iter().filter(|d| shown.contains(&d.id)).collect();
    out.insert("displays".into(), json_of(&displays)?);
    let focus = frame.focus.clone().filter(|f| holds(&kept, f.window, &f.node));
    out.insert("focus".into(), json_of(&focus)?);
    out.insert("view".into(), json!({"name": RAW, "display": display, "api": null}));
    out.insert("windows".into(), Value::Array(written(&kept)?));
    let mut out = Value::Object(out);
    wire::derive_into(&mut out)?;
    let keyboard = json!(keyboard::of_frame(&out));
    if let Some(m) = out.as_object_mut() {
        m.insert("keyboard".into(), keyboard);
    }
    Ok(out)
}

/// `observe` as `key` asks: AutoMobile's tree of one display ([`automobile`]), the reader's frame cut
/// to one ([`on_display`]), or, with every display and no AutoMobile tree, the frame as it is.
/// AutoMobile's tree of every display (#4552) is the one of the display [`target_display`] picks,
/// with every other display's in [`OTHER_DISPLAYS`]: its rules (the occlusion scope, the primary
/// window, the budget) are one display's, so each display is a whole frame of its own.
///
/// An iOS frame has one display and one view, AutoMobile's iOS hierarchy ([`super::ios_automobile`]).
pub fn view_of(observe: &Value, key: ViewKey, api: Option<u32>) -> Result<Value, String> {
    if key.automobile && observe.get("platform").and_then(Value::as_str) == Some("ios") {
        return super::ios_automobile::view(observe);
    }
    let frame = typed_android(observe)?;
    match (key.display.resolve(&frame), key.automobile) {
        (None, false) => Ok(observe.clone()),
        (None, true) => {
            // A target the reader couldn't describe isn't in `displays`: the lowest that is.
            let target = target_display(&frame);
            let listed = |id: i64| frame.displays.iter().any(|d| d.id == id);
            let main = if listed(target) { target } else { frame.displays.iter().map(|d| d.id).min().unwrap_or(target) };
            let mut out = automobile_of(observe, &frame, main, api)?;
            let mut ids: Vec<i64> = frame.displays.iter().map(|d| d.id).filter(|&d| d != main).collect();
            ids.sort_unstable();
            let others = ids.into_iter().map(|d| automobile_of(observe, &frame, d, api)).collect::<Result<Vec<_>, _>>()?;
            out[OTHER_DISPLAYS] = Value::Array(others);
            Ok(out)
        }
        (Some(display), true) => automobile_of(observe, &frame, display, api),
        (Some(display), false) => on_display_of(observe, &frame, display),
    }
}

/// What a window with no root says when the reader didn't say why.
pub const NULL_ROOT: &str = "null_root";

/// The key of the node [`supplement`] puts the dump's nodes under, and the prefix of theirs.
const MERGED: &str = "uia:";

pub(super) fn json_of<T: serde::Serialize>(value: &T) -> Result<Value, String> {
    serde_json::to_value(value).map_err(|e| format!("couldn't write the frame: {e}"))
}

/// `windows`, ids by pre-order, as JSON with each window's hash taken over what is written.
pub(super) fn written(windows: &[Window]) -> Result<Vec<Value>, String> {
    windows
        .iter()
        .map(|w| {
            let mut v = json_of(w)?;
            let hash = wire::window_hash(&v);
            if let Some(m) = v.as_object_mut() {
                m.insert("hash".into(), json!(hash));
            }
            Ok(v)
        })
        .collect()
}

/// Whether `node` is in `windows` (a node key is unique within its window).
pub(super) fn holds(windows: &[Window], window: i64, node: &str) -> bool {
    windows.iter().any(|w| w.id == window && w.root.as_ref().is_some_and(|r| r.walk().iter().any(|n| n.key == node)))
}

/// `observe`, an Android observe frame as JSON, as AutoMobile's tree for `display` (`api`: the
/// device's API level, `None` when unknown: the API 30+ rules).
///
/// The windows are AutoMobile's [`am::windows_for_display`]. Each has its tree read within one
/// [`am::Budget`] ([`am::extract_within`]), optimized ([`am::optimize_window_root`]) and, with more
/// than one window left, occluded ([`am::occlude_marked`]: a node 95% covered goes, a node partly covered says what covers it, in `native`); nothing is clipped, as in AutoMobile. A window
/// whose tree came to nothing is left out, as AutoMobile leaves it. A window with no root is kept,
/// with its `incomplete` (the reader's, else [`NULL_ROOT`]). Windows go bottom first, by layer and
/// then id. Node keys are the reader's, with `id` and `order` numbered anew.
///
/// The envelope keeps every member it had but `windows`, and says what it is: `view`, `displays`
/// (those the windows are on, and `display`), `focus` (null when the node it names went),
/// `primary_window`, `a11y_focus`, `keyboard`, `foreground_activity` and `screen_identity` of what is left, `incomplete`
/// (AutoMobile's reason, [`am::incomplete_reason`]) when the tree is short, and `truncation` when
/// the budget stopped the read or the reader cut part of a window out (as `a11y_tree`'s).
pub fn automobile(observe: &Value, display: i64, api: Option<u32>) -> Result<Value, String> {
    automobile_of(observe, &typed_android(observe)?, display, api)
}

fn automobile_of(observe: &Value, frame: &ObserveFrame, display: i64, api: Option<u32>) -> Result<Value, String> {
    check_display(frame, display)?;
    let rules = Rules::for_api(api);
    let screen = frame.displays.iter().find(|d| d.id == display).map(|d| (d.width, d.height));
    let (on, meta) = frame.display_windows(display);
    let primary = am::primary_window(&meta);
    let active = on.iter().find(|w| w.active).map(|w| w.id);
    // One slot per window, and one for the active window's fallback read (`reserveFallback`),
    // which simee never makes: as `ObserveFrame::a11y_tree`'s.
    let fallback = on.iter().any(|w| w.active && w.root.is_some()) && !(on.len() == 1 && Some(on[0].id) == primary);
    let mut budget = am::Budget::new(on.len() + usize::from(fallback));
    let mut captured: Vec<Captured> = Vec::new();
    for w in &on {
        budget.open_scope(true);
        let Some(root) = &w.root else { continue };
        let read = am::extract_within(&root.to_a11y_keyed(), screen, rules, &mut budget, 0);
        if let Some(tree) = read.and_then(|t| am::optimize_window_root(t, rules)) {
            captured.push(Captured { id: w.id, layer: w.layer, keyboard: w.kind == "keyboard", bounds: Some(w.bounds), tree });
        }
    }
    let dropped = am::occlude_marked(&mut captured, true);

    let mut kept: Vec<Window> = Vec::new();
    for w in &on {
        let mut window = (*w).clone();
        match captured.iter().find(|c| c.id == w.id) {
            Some(c) => {
                window.root = Some(Node::from_a11y_keyed(&c.tree, BARE_ROOT));
                window.incomplete = None;
            }
            // Read, and nothing of it was kept.
            None if w.root.is_some() => continue,
            None => {
                window.incomplete = Some(w.incomplete.clone().unwrap_or_else(|| NULL_ROOT.to_owned()));
                window.root = None;
            }
        }
        kept.push(window);
    }
    kept.sort_by_key(|w| (w.layer, w.id));

    let refs: Vec<am::WindowRef<'_>> = on.iter().map(|w| w.as_ref()).collect();
    let main_package = primary.or(active).and_then(|id| on.iter().find(|w| w.id == id)).and_then(|w| w.app.as_deref());
    let incomplete = am::incomplete_reason(&refs, primary, main_package);

    // Every member the frame had but its windows, which are written anew.
    let mut out: Map<String, Value> =
        observe.as_object().into_iter().flatten().filter(|(k, _)| k.as_str() != "windows").map(|(k, v)| (k.clone(), v.clone())).collect();
    let shown: HashSet<i64> = kept.iter().map(|w| w.display).chain([display]).collect();
    let displays: Vec<_> = frame.displays.iter().filter(|d| shown.contains(&d.id)).collect();
    out.insert("displays".into(), json_of(&displays)?);
    let focus = frame.focus.clone().filter(|f| holds(&kept, f.window, &f.node));
    out.insert("focus".into(), json_of(&focus)?);
    out.insert("view".into(), json!({"name": AUTOMOBILE, "display": display, "api": api}));
    // What the view dropped for being covered, so a call that names such a node can say what
    // covers it (#4527): the top of each dropped subtree, at most `MAX_COVERED`.
    // `nodes` are the dropped subtree's named nodes, as the frame writes nodes, so a selector reads
    // them as it reads the tree.
    let mut room = MAX_COVERED_NODES_TOTAL;
    let covered: Vec<Value> = dropped
        .iter()
        .take(MAX_COVERED)
        .map(|d| {
            let keep = d.inside.len().min(MAX_COVERED_NODES).min(room);
            room -= keep;
            let nodes: Vec<Node> = d.inside.iter().take(keep).map(|n| Node::from_a11y_keyed(n, BARE_ROOT)).collect();
            let mut record = json!({"window": d.window, "node": d.key, "label": d.label, "bounds": d.bounds,
                                    "by": {"window": d.by_window, "node": d.by_key, "label": d.by}, "nodes": nodes});
            // The named nodes the caps left out of this record (#4539), so a selector that finds
            // nothing in `nodes` knows the list was cut and not that nothing was there.
            if d.inside.len() > keep {
                record["nodes_omitted"] = json!(d.inside.len() - keep);
            }
            record
        })
        .collect();
    set_or_remove(&mut out, "covered", (!covered.is_empty()).then_some(Value::Array(covered)));
    let omitted = dropped.len().saturating_sub(MAX_COVERED);
    set_or_remove(&mut out, "covered_omitted", (omitted > 0).then(|| json!(omitted)));
    set_or_remove(&mut out, "incomplete", incomplete.map(Value::from));
    // The view's own budget, and what the reader itself cut (`root_timeout`, `read_busy`, ...),
    // as `ObserveFrame::a11y_tree`'s `truncation` has them.
    let mut reasons: std::collections::BTreeSet<&str> = budget.reasons().into_iter().collect();
    reasons.extend(on.iter().flat_map(|w| w.truncation.iter().map(String::as_str)));
    set_or_remove(&mut out, "truncation", (!reasons.is_empty()).then(|| json!(reasons)));
    out.insert("windows".into(), Value::Array(written(&kept)?));
    let mut out = Value::Object(out);
    wire::derive_into(&mut out)?;
    // The primary window is the one AutoMobile picked among the windows it read, which stays the
    // primary one when its own tree came to nothing and the view leaves it out.
    let main = primary.or(active).and_then(|id| on.iter().find(|w| w.id == id));
    let primary_window = main.map(|w| wire::PrimaryWindow { window: w.id, app: w.app.clone() });
    let activity = frame
        .window_state
        .as_ref()
        .and_then(|s| am::foreground_activity(main.and_then(|w| w.app.as_deref()), s.package.as_deref(), s.class.as_deref()));
    let keyboard = json!(keyboard::of_frame(&out));
    if let Some(m) = out.as_object_mut() {
        m.insert("primary_window".into(), json!(primary_window));
        m.insert("foreground_activity".into(), json!(activity));
        m.insert("keyboard".into(), keyboard);
    }
    // Read from the windows before pruning, as AutoMobile does: the rules drop the Compose hosts.
    let regions: Vec<_> = hidden_regions::of_frame(observe).into_iter().filter(|r| on.iter().any(|w| w.id == r.window)).collect();
    if let Some(m) = out.as_object_mut() {
        hidden_regions::put(m, &regions);
    }
    // The identity of the primary window the view says, which `derive_into` took from what is left.
    wire::stamp_screen_identity(&mut out);
    Ok(out)
}

fn set_or_remove(out: &mut Map<String, Value>, name: &str, value: Option<Value>) {
    match value {
        Some(v) => out.insert(name.to_owned(), v),
        None => out.remove(name),
    };
}

/// [`view_of`] the frame a receiver holds, as a receiver's frame: what a feed keeps and diffs with
/// [`Frame::diff`]. Its `seq` and `epoch` are the read's, so a diff between two of these names the
/// reads it leads between.
pub fn view_frame(raw: &Frame, key: ViewKey, api: Option<u32>) -> Result<Frame, String> {
    Frame::new(&view_of(&raw.to_value(), key, api)?)
}

// ---- Supplementing from uiautomator ---------------------------------------------------------

/// `AndroidHierarchyFallback.nodeKey`: what makes a dump's node the same as one the reader read.
fn node_key(n: &Node, window_app: Option<&str>) -> String {
    let text = |name: &str| n.native.get(name).and_then(Value::as_str).unwrap_or_default().to_owned();
    let package = n.native.get("package").and_then(Value::as_str).or(window_app).unwrap_or_default().to_owned();
    let b = n.bounds.map(|b| [b.x, b.y, b.x + b.width, b.y + b.height]);
    json!([package, text("class"), n.identifier.clone().unwrap_or_default(), text("text"), text("desc"), b]).to_string()
}

/// `AndroidHierarchyFallback.missingXmlNodes`: the dump's nodes of `package` with a box that the
/// reader didn't read (`have`), nested as the dump nests them (a node left out gives way to what
/// it holds). Each is coordinate-only: no actions, a key of its own, `native.source` and
/// `native.coordinate_only`.
fn missing(node: &Node, package: &str, have: &HashSet<String>, count: &mut usize) -> Vec<Node> {
    let children: Vec<Node> = node.children.iter().flat_map(|c| missing(c, package, have, count)).collect();
    let same = node.native.get("package").and_then(Value::as_str) == Some(package);
    let area = node.bounds.is_some_and(|b| b.width > 0 && b.height > 0);
    if !same || !area || have.contains(&node_key(node, None)) {
        return children;
    }
    let mut kept = node.clone();
    kept.key = format!("{MERGED}{}", node.key);
    kept.actions = Vec::new();
    kept.children = children;
    kept.native.insert("source".into(), json!("uiautomator"));
    kept.native.insert("coordinate_only".into(), json!(true));
    *count += 1;
    vec![kept]
}

/// The nodes of `frame`'s windows that have a root, by [`node_key`].
fn read_keys(frame: &ObserveFrame) -> HashSet<String> {
    let mut keys = HashSet::new();
    for w in &frame.windows {
        for n in w.root.iter().flat_map(Node::walk) {
            keys.insert(node_key(n, w.app.as_deref()));
        }
    }
    keys
}

/// `frame` with `supplement: {merged: false, why}`: nothing was merged, and the frame is as it was.
pub fn declined(frame: &Value, why: &str) -> Value {
    let mut out = frame.clone();
    if let Some(m) = out.as_object_mut() {
        m.insert("supplement".into(), json!({"merged": false, "why": why}));
    }
    out
}

/// What [`needs_supplement`] found: the reason, and the window that has no root to take the nodes.
struct Short {
    reason: String,
    window: i64,
    bounds: Bounds,
}

/// Why `frame`'s windows are short and which has no root to take a dump's nodes, or why a dump
/// can't help (`Err`).
///
/// `frame` is short when it says why (`incomplete`, a view's) or, as a reader's frame, when a
/// window of display 0 has no root ([`am::incomplete_reason`]). The window that takes the nodes is
/// the one whose root is missing: the active one for `active_window_null_root`, the primary one for
/// `app_window_null_root`. For `no_app_window_root` no window is there to take them.
fn short_of(frame: &ObserveFrame) -> Result<Short, String> {
    if frame.source != "uiautomation" {
        return Err(format!("the frame is {}'s, not the reader's: a dump is all it has", frame.source));
    }
    let display = frame.view.as_ref().map_or(0, |v| v.display);
    let (on, meta) = frame.display_windows(display);
    let primary = am::primary_window(&meta);
    let refs: Vec<am::WindowRef<'_>> = on.iter().map(|w| w.as_ref()).collect();
    let main_package = primary
        .or_else(|| on.iter().find(|w| w.active).map(|w| w.id))
        .and_then(|id| on.iter().find(|w| w.id == id))
        .and_then(|w| w.app.as_deref());
    let Some(reason) = frame.incomplete.clone().or_else(|| am::incomplete_reason(&refs, primary, main_package).map(str::to_owned)) else {
        return Err("the reader's tree isn't short of nodes".to_owned());
    };
    let target = match reason.as_str() {
        am::INCOMPLETE_ACTIVE_WINDOW_NULL_ROOT => on.iter().find(|w| w.root.is_none() && w.active),
        am::INCOMPLETE_APP_WINDOW_NULL_ROOT => on.iter().find(|w| w.root.is_none() && Some(w.id) == primary),
        _ => None,
    };
    match target {
        Some(w) => Ok(Short { reason, window: w.id, bounds: w.bounds }),
        None => Err(format!("{reason}: no window of the frame has no root to take the dump's nodes")),
    }
}

/// Whether [`supplement`] could merge anything into `frame`: the reason it is short, or why a dump
/// can't help. Cheap, so a caller reads the dump (seconds, and the reader's connection handed over)
/// only when this says so.
pub fn needs_supplement(frame: &Value) -> Result<String, String> {
    short_of(&ObserveFrame::from_value(frame)?).map(|s| s.reason)
}

/// AutoMobile's fallback for a frame short of nodes (`supplementAndroidHierarchy`): the nodes of
/// `stock`, a `uiautomator dump` read as an observe frame, that the reader didn't read, merged
/// under the window that has no root ([`needs_supplement`]).
///
/// `foreground` is the package of the app in front, read the same before and after the dump (`None`
/// when it couldn't be, or changed: nothing is merged, as AutoMobile merges nothing then). The nodes
/// are those of the dump's window of that package, with a box, that the reader didn't read (not the
/// same package, class, resource id, text, description and bounds), and the frame's primary window,
/// when it names a package, must be that one. A node's key is the dump's, prefixed `uia:`, and it
/// has no `actions`, so `act` can't name it and a tap at its `bounds` does.
///
/// The frame answers `supplement` (`merged`, and `reason`, `window`, `nodes`, `package` and `source`
/// when it did, else `why`) and, merged, `sources`. The window that took the nodes has a root and
/// no `incomplete` now; the frame's `incomplete` stays: it is still what the reader read plus a dump.
pub fn supplement(frame: &Value, stock: &Value, foreground: Option<&str>) -> Result<Value, String> {
    let typed = ObserveFrame::from_value(frame)?;
    let dump = ObserveFrame::from_value(stock)?;
    let target = match short_of(&typed) {
        Ok(t) => t,
        Err(why) => return Ok(declined(frame, &why)),
    };
    let Some(package) = foreground else {
        return Ok(declined(
            frame,
            "the foreground app couldn't be read, the same before and after the dump, so the dump can't be tied to it",
        ));
    };
    if let Some(app) = typed.primary_window.as_ref().and_then(|p| p.app.as_deref()).filter(|app| *app != package) {
        return Ok(declined(frame, &format!("the frame's primary window is {app}'s, and {package} is in front")));
    }
    let dump_app = |w: &Window| {
        w.app.clone().or_else(|| w.root.as_ref().and_then(|r| r.native.get("package").and_then(Value::as_str).map(str::to_owned)))
    };
    let Some(root) = dump.windows.iter().find(|w| dump_app(w).as_deref() == Some(package)).and_then(|w| w.root.as_ref()) else {
        return Ok(declined(frame, &format!("the dump has no window of {package}, which is in front")));
    };
    let have = read_keys(&typed);
    let mut count = 0;
    let nodes = missing(root, package, &have, &mut count);
    if nodes.is_empty() {
        return Ok(declined(frame, "the dump has no node of the app that the reader didn't read"));
    }
    let mut holder = A11yNode::new(Role::Group);
    holder.id = MERGED.to_owned() + "root";
    holder.bounds = Some(target.bounds);
    holder.native.insert("source".into(), json!("uiautomator"));
    holder.native.insert("coordinate_only".into(), json!(true));
    let mut merged = Node::from_a11y_keyed(&holder, BARE_ROOT);
    merged.children = nodes;
    renumber(&mut merged);

    let mut windows = typed.windows.clone();
    for w in &mut windows {
        if w.id == target.window {
            w.app = Some(package.to_owned());
            w.root = Some(merged.clone());
            w.incomplete = None;
        }
    }
    let written = written(&windows)?;
    let mut out = frame.clone();
    if let Some(m) = out.as_object_mut() {
        m.insert("windows".into(), Value::Array(written));
        m.insert("sources".into(), json!(["uiautomation", "uiautomator"]));
        m.insert(
            "supplement".into(),
            json!({"merged": true, "source": "uiautomator", "reason": target.reason, "window": target.window, "nodes": count, "package": package}),
        );
    }
    wire::derive_into(&mut out)?;
    Ok(out)
}

/// Numbers `node` and its subtree's `id` (path) and `order` (pre-order) from the root.
pub(super) fn renumber(root: &mut Node) {
    fn go(n: &mut Node, path: String, order: &mut u32) {
        n.id = path.clone();
        n.order = *order;
        *order += 1;
        for (i, c) in n.children.iter_mut().enumerate() {
            go(c, format!("{path}.{i}"), order);
        }
    }
    go(root, "0".to_owned(), &mut 0);
}

#[cfg(test)]
#[path = "observe_view_tests.rs"]
mod tests;
