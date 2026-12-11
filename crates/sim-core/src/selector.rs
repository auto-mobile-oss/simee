//! Element selectors (#3341): the shortest query AutoMobile's tools take that selects exactly one
//! node of an observe frame.
//!
//! [`for_node`] tries, in order: the resource id (`elementId`), the text, the content description,
//! the same three inside the nearest container that is itself selected by id or text alone, then
//! the class with its index. Matching follows AutoMobile's defaults: exact, case-sensitive, and
//! only on-screen nodes count, so a duplicate scrolled out of view doesn't make a text ambiguous.
//! A `text` selector matches a node's text, content description or hint, as `tapOn`'s does.
//!
//! Pure, no I/O. [`Selector::to_json`] is the object a plan step's `tapOn` takes.

use serde_json::{Map, Value, json};
use sim_a11y::Bounds;
use sim_a11y::wire::{Node, ObserveFrame};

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
    /// Which match of the field, in the frame's reading order; `None` is all of them.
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
}

fn flatten(frame: &ObserveFrame) -> Vec<Flat<'_>> {
    fn walk<'a>(node: &'a Node, parent: Option<usize>, screen: Option<Bounds>, out: &mut Vec<Flat<'a>>) {
        let at = out.len();
        out.push(Flat { node, parent, end: at + 1, on_screen: on_screen(node, screen) });
        for child in &node.children {
            walk(child, Some(at), screen, out);
        }
        out[at].end = out.len();
    }
    let mut out = Vec::new();
    for window in &frame.windows {
        let Some(root) = &window.root else { continue };
        let screen =
            frame.displays.iter().find(|d| d.id == window.display).map(|d| Bounds { x: 0, y: 0, width: d.width, height: d.height });
        walk(root, None, screen, &mut out);
    }
    out
}

/// Whether a person can see the node: a box with area that meets the display, and, on Android,
/// the reader's `visible_to_user` flag when it gives flags.
fn on_screen(node: &Node, screen: Option<Bounds>) -> bool {
    let Some(b) = node.bounds.filter(|b| b.width > 0 && b.height > 0) else { return false };
    if let Some(s) = screen {
        let inside = b.x < s.x + s.width && b.y < s.y + s.height && b.x + b.width > s.x && b.y + b.height > s.y;
        if !inside {
            return false;
        }
    }
    node.native.get("flags").and_then(Value::as_array).is_none_or(|f| f.iter().any(|v| v == "visible_to_user"))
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

impl Field {
    fn value(&self) -> &str {
        match self {
            Field::ElementId(v) | Field::Text(v) | Field::ContentDescription(v) | Field::ClassName(v) => v,
        }
    }

    fn holds(&self, node: &Node, ios: bool) -> bool {
        let want = Some(self.value());
        match self {
            Field::ElementId(_) => element_id(node) == want,
            Field::Text(_) => text(node, ios) == want || description(node) == want || non_empty(node.hint.as_deref()) == want,
            Field::ContentDescription(_) => description(node) == want,
            Field::ClassName(_) => class(node) == want,
        }
    }
}

impl Selector {
    fn plain(field: Field) -> Selector {
        Selector { field, index: None, container: None }
    }

    /// The flat indexes the selector selects, in reading order.
    fn select(&self, flat: &[Flat<'_>], ios: bool) -> Vec<usize> {
        let in_scope: Vec<usize> = match &self.container {
            None => (0..flat.len()).collect(),
            Some(c) => {
                let mut v = Vec::new();
                for i in c.select(flat, ios) {
                    v.extend(i + 1..flat[i].end);
                }
                v.sort_unstable();
                v.dedup();
                v
            }
        };
        let found: Vec<usize> = in_scope.into_iter().filter(|&i| flat[i].on_screen && self.field.holds(flat[i].node, ios)).collect();
        match self.index {
            None => found,
            Some(n) => found.get(n).copied().into_iter().collect(),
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
    let same = all.select(&flat, ios);
    if same == [target] {
        return Some(all);
    }
    let index = same.iter().position(|&i| i == target)?;
    Some(Selector { field: class, index: Some(index), container: None })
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
