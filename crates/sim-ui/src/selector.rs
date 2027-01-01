//! Element selectors (#3341): the shortest query AutoMobile's tools take that selects exactly one
//! node of an observe frame.
//!
//! [`for_node`] tries, in order: the resource id (`elementId`), the text, the content description,
//! the same three inside the nearest container that is itself selected by id or text alone, then
//! the class with its index. Matching is AutoMobile's resolver (`resolve`, #4459, #4456): exact
//! text first, then case-insensitive contains, and only on-screen nodes count, so a duplicate
//! scrolled out of view doesn't make a text ambiguous. A selector `for_node` gives selects its
//! node and no other under those rules, and a tap on it reaches that node's clickable owner. A
//! `text` selector matches a node's text, content description, label or value, or, with nothing
//! else matching, the hint of an input field, as `tapOn`'s does.
//!
//! Pure, no I/O. [`Selector::to_json`] is the object a plan step's `tapOn` takes, and
//! [`Query::from_json`] reads it back.

use serde_json::{Map, Value, json};
use sim_a11y::wire::{Node, ObserveFrame, Window};
use sim_a11y::{Bounds, ClipScope, ios_owner};

mod covered;
mod resolve;
pub use resolve::{
    Error, Intent, Matching, Mode, Query, Resolved, Strategy, normalize_quotes, other_display, press_point, resolve, resolve_all,
    resolve_field, shows,
};
pub mod scroll_search;
mod sibling;
pub mod stable_tap;
pub mod still;
pub mod suggest;

#[cfg(test)]
mod covered_tests;
#[cfg(test)]
mod resolve_tests;
#[cfg(test)]
mod sibling_tests;
#[cfg(test)]
mod tests;

/// What a selector compares a node's field with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Field {
    /// Android's `resource-id`, iOS's accessibility identifier.
    ElementId(String),
    /// The node's text (Android's `text`, iOS's label), its content description or its hint.
    Text(String),
    ContentDescription(String),
    /// The platform class, whole (`android.widget.Button`).
    ClassName(String),
}

/// A query: a field, the nth match of it (`className` only), inside the nodes under a container.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Selector {
    pub field: Field,
    /// Which match of the field, in the resolver's ranking (topmost window, smaller box, reading
    /// order); `None` is all of them.
    pub index: Option<usize>,
    /// The selector only looks under the nodes this one selects.
    pub container: Option<Box<Selector>>,
}

/// A node of the frame with where it sits, flattened in reading order.
struct Flat<'a> {
    node: &'a Node,
    parent: Option<usize>,
    /// One past the last descendant: the subtree is `i + 1..end`.
    end: usize,
    on_screen: bool,
    /// iOS: the flat index of the switch, checkbox, radio or slider this node is the label of
    /// ([`sim_a11y::ios_owner`], #4452).
    labels: Option<usize>,
    /// The window's place in the frame, topmost first (windows with no root don't count).
    window: usize,
    /// One of the soft keyboard's own elements ([`keyboards_own`], #5106).
    key: bool,
    /// On the display looked at. A node of another display is never `on_screen`.
    here: bool,
}

/// Whether `node`, in the window `w`, is the soft keyboard's: a key, or anything else the keyboard
/// app draws. On Android the framework's buttons in that window (`android:id/input_method_nav_back`)
/// are not: their resource id names another package (AutoMobile's `isImeOwnedId`).
fn keyboards_own(w: &Window, node: &Node, ios: bool) -> bool {
    let package = || native_str(node, "resource-id").and_then(|id| id.split_once(":id/")).map(|(package, _)| package);
    w.kind == "keyboard" && (ios || package().is_none_or(|p| w.app.as_deref().is_none_or(|app| app == p)))
}

/// Where a window's nodes are read from: its display's box, its place in the frame and the platform.
#[derive(Clone, Copy)]
struct Site<'a> {
    screen: Option<Bounds>,
    window: usize,
    of: &'a Window,
    here: bool,
    ios: bool,
}

/// The display a gesture that names none goes to: Android's default display, 0, or the only one of
/// a frame read from another.
fn main_display(frame: &ObserveFrame) -> i64 {
    if frame.displays.iter().any(|d| d.id == 0) { 0 } else { frame.displays.first().map_or(0, |d| d.id) }
}

/// The frame's nodes, those of the main display on screen: a selector's gesture goes there, so an
/// element of another display would be pressed at its place on the wrong one (#5112).
fn flatten(frame: &ObserveFrame) -> Vec<Flat<'_>> {
    flatten_on(frame, main_display(frame))
}

/// [`flatten`] with the nodes of `display` on screen.
fn flatten_on(frame: &ObserveFrame, display: i64) -> Vec<Flat<'_>> {
    fn walk<'a>(node: &'a Node, parent: Option<usize>, site: Site<'_>, (scope, in_copy): (ClipScope, bool), out: &mut Vec<Flat<'a>>) {
        let at = out.len();
        let ios = site.ios;
        // iOS: a row scrolled out of the list that holds it is drawn off screen (#4508).
        let scope = scope.enter(&node.native);
        // An iOS read lists some rows twice (#4453): a copy and its subtree are the original's twin,
        // not other elements, so they neither win a lookup nor make `unique` ambiguous (#4520).
        let in_copy = in_copy || (ios && node.native.contains_key(sim_a11y::ios_dupes::DUPLICATE_OF));
        let shown = site.here && on_screen(node, site.screen, ios) && !(ios && scope.hides(node.bounds)) && !in_copy;
        out.push(Flat {
            node,
            parent,
            end: at + 1,
            on_screen: shown,
            labels: None,
            window: site.window,
            key: keyboards_own(site.of, node, ios),
            here: site.here,
        });
        let inner = scope.within(node.role, node.bounds);
        for child in &node.children {
            walk(child, Some(at), site, (inner, in_copy), out);
        }
        out[at].end = out.len();
    }
    let mut out = Vec::new();
    let ios = frame.platform == "ios";
    for (rank, window) in frame.windows.iter().filter(|w| w.root.is_some()).enumerate() {
        let Some(root) = &window.root else { continue };
        let screen =
            frame.displays.iter().find(|d| d.id == window.display).map(|d| Bounds { x: 0, y: 0, width: d.width, height: d.height });
        let base = out.len();
        walk(
            root,
            None,
            Site { screen, window: rank, of: window, here: window.display == display, ios },
            (ClipScope::default(), false),
            &mut out,
        );
        if ios {
            // Pre-order, as the walk is: a node's number in the tree is its flat index less `base`.
            for (text, control) in ios_owner::labeled_controls(root).into_iter().enumerate() {
                out[base + text].labels = control.map(|c| base + c);
            }
        }
    }
    out
}

/// Whether a person can see the node: a box with area that meets the display, and, on Android,
/// the reader's `visible_to_user` flag when it gives flags. An iOS node's `flags` are not that
/// reader's: a secure field carries `password` alone (#4494) and is as visible as any other. The
/// caller clips an iOS node by the scroll views that hold it, and drops one the read lists twice
/// ([`flatten`]).
fn on_screen(node: &Node, screen: Option<Bounds>, ios: bool) -> bool {
    let Some(b) = node.bounds.filter(|b| b.width > 0 && b.height > 0) else { return false };
    if let Some(s) = screen {
        let inside = b.x < s.x + s.width && b.y < s.y + s.height && b.x + b.width > s.x && b.y + b.height > s.y;
        if !inside {
            return false;
        }
    }
    ios || node.native.get("flags").and_then(Value::as_array).is_none_or(|f| f.iter().any(|v| v == "visible_to_user"))
}

/// The nodes of the main display a person can see, topmost window first, in reading order.
pub fn nodes_on_screen(frame: &ObserveFrame) -> Vec<&Node> {
    flatten(frame).into_iter().filter(|f| f.on_screen).map(|f| f.node).collect()
}

fn non_empty(s: Option<&str>) -> Option<&str> {
    s.filter(|s| !s.is_empty())
}

fn native_str<'a>(node: &'a Node, name: &str) -> Option<&'a str> {
    non_empty(node.native.get(name).and_then(Value::as_str))
}

fn password(node: &Node) -> bool {
    node.native.get("flags").and_then(Value::as_array).is_some_and(|f| f.iter().any(|v| v == "password"))
}

/// The node's resource id or identifier.
fn element_id(node: &Node) -> Option<&str> {
    native_str(node, "resource-id").or(non_empty(node.identifier.as_deref()))
}

/// The node's own text: Android's `text` (never a password's, which the reader masks), iOS's label.
fn text(node: &Node, ios: bool) -> Option<&str> {
    if ios {
        non_empty(node.label.as_deref())
    } else if password(node) {
        None
    } else {
        native_str(node, "text")
    }
}

fn description(node: &Node) -> Option<&str> {
    native_str(node, "desc")
}

fn class(node: &Node) -> Option<&str> {
    native_str(node, "class")
}

impl Selector {
    fn plain(field: Field) -> Selector {
        Selector { field, index: None, container: None }
    }

    /// The resolver's query for the field alone.
    fn query(&self) -> Query {
        let mut q = Query::default();
        match &self.field {
            Field::ElementId(v) => q.element_id = Some(v.clone()),
            Field::Text(v) => q.text = Some(v.clone()),
            Field::ContentDescription(v) => q.content_description = Some(v.clone()),
            Field::ClassName(v) => q.class_name = Some(v.clone()),
        }
        q
    }

    /// The flat indexes the selector selects, in reading order; with an `index`, the one the
    /// resolver ranks there.
    fn select(&self, flat: &[Flat<'_>], ios: bool) -> Vec<usize> {
        let q = self.query();
        let found = |scope: Option<usize>| resolve::matched(flat, &q, ios, scope).map(|(v, _)| v).unwrap_or_default();
        let mut found: Vec<usize> = match &self.container {
            None => found(None),
            Some(c) => {
                let mut v: Vec<usize> = c.select(flat, ios).into_iter().flat_map(|i| found(Some(i))).collect();
                v.sort_unstable();
                v.dedup();
                v
            }
        };
        match self.index {
            None => found,
            Some(n) => {
                resolve::rank(flat, &mut found, Intent::Inspect, ios);
                found.get(n).copied().into_iter().collect()
            }
        }
    }

    /// The on-screen nodes of the frame the selector selects, in reading order.
    pub fn matches<'a>(&self, frame: &'a ObserveFrame) -> Vec<&'a Node> {
        let flat = flatten(frame);
        self.select(&flat, frame.platform == "ios").into_iter().map(|i| flat[i].node).collect()
    }

    /// The JSON object AutoMobile's tools take (`tapOn`, a gesture's `container`).
    pub fn to_json(&self) -> Value {
        let mut m = Map::new();
        let (key, value) = match &self.field {
            Field::ElementId(v) => ("elementId", v),
            Field::Text(v) => ("text", v),
            Field::ContentDescription(v) => ("contentDescription", v),
            Field::ClassName(v) => ("className", v),
        };
        m.insert(key.into(), json!(value));
        if let Some(i) = self.index {
            m.insert("index".into(), json!(i));
        }
        if let Some(c) = &self.container {
            m.insert("container".into(), c.to_json());
        }
        Value::Object(m)
    }
}

/// The shortest selector that selects `node` and no other on-screen node of the frame. `node` is
/// a node of `frame` (found by identity). `None` when it isn't on screen, or nothing about it
/// tells it apart: no id, text or description, and no class (iOS nodes have none).
pub fn for_node(frame: &ObserveFrame, node: &Node) -> Option<Selector> {
    let flat = flatten(frame);
    let ios = frame.platform == "ios";
    let target = flat.iter().position(|f| std::ptr::eq(f.node, node))?;
    if !flat[target].on_screen {
        return None;
    }
    let unique = |s: &Selector| s.select(&flat, ios) == [target];
    let fields = |n: &Node| -> Vec<Field> {
        let mut v = Vec::new();
        v.extend(element_id(n).map(|s| Field::ElementId(s.to_owned())));
        v.extend(text(n, ios).map(|s| Field::Text(s.to_owned())));
        v.extend(description(n).map(|s| Field::ContentDescription(s.to_owned())));
        v
    };
    let own = fields(node);
    if let Some(f) = own.iter().map(|f| Selector::plain(f.clone())).find(&unique) {
        return Some(f);
    }
    // Containers only offer an id or text: AutoMobile's container schema takes no other.
    let mut up = flat[target].parent;
    while let Some(a) = up {
        up = flat[a].parent;
        let container = fields(flat[a].node)
            .into_iter()
            .filter(|f| !matches!(f, Field::ContentDescription(_)))
            .map(Selector::plain)
            .find(|c| c.select(&flat, ios) == [a]);
        let Some(container) = container else { continue };
        for f in &own {
            let s = Selector { field: f.clone(), index: None, container: Some(Box::new(container.clone())) };
            if unique(&s) {
                return Some(s);
            }
        }
    }
    let class = Field::ClassName(class(node)?.to_owned());
    let all = Selector::plain(class.clone());
    let mut same = all.select(&flat, ios);
    if same == [target] {
        return Some(all);
    }
    // `index` counts in the resolver's ranking, not the reading order, and a tap ranks the clickable
    // owners of the matches where a look ranks the matches themselves. Offer the position in
    // either list and keep the one that gives this node to a look and its owner to a tap.
    resolve::rank(&flat, &mut same, Intent::Inspect, ios);
    let owner = resolve::tap_owner(&flat, target, ios);
    let by_tap = resolve::ranked_targets(&flat, &all.query(), ios, Intent::Tap);
    [same.iter().position(|&i| i == target), by_tap.iter().position(|&i| i == owner)].into_iter().flatten().find_map(|index| {
        let selector = Selector { field: class.clone(), index: Some(index), container: None };
        let tapped = resolve::first_target(&flat, &Query { index: Some(index), ..all.query() }, ios, Intent::Tap);
        (selector.select(&flat, ios) == [target] && tapped == Some(owner)).then_some(selector)
    })
}

/// The selector of the node at `id` (its path) in window `window`; see [`for_node`].
pub fn for_path(frame: &ObserveFrame, window: i64, id: &str) -> Option<Selector> {
    let root = frame.windows.iter().find(|w| w.id == window)?.root.as_ref()?;
    for_node(frame, root.walk().into_iter().find(|n| n.id == id)?)
}

/// The XPath-like form the desktop copies (`//Button[@resource-id='com.app:id/ok']`): the first of
/// resource id, text and content description the node has on its class's simple name. It doesn't
/// check that the form is unique; [`for_node`] does.
pub fn xpath_for(node: &Node, ios: bool) -> String {
    let simple = class(node).map_or("", |c| c.rsplit('.').next().unwrap_or(c));
    if let Some(v) = element_id(node) {
        format!("//{simple}[@resource-id='{v}']")
    } else if let Some(v) = text(node, ios) {
        format!("//{simple}[@text='{v}']")
    } else if let Some(v) = description(node) {
        format!("//{simple}[@content-desc='{v}']")
    } else {
        format!("//{simple}")
    }
}
