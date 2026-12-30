//! What a renderer is given to draw a running prototype, and the way back from a tap on the
//! drawing to the node's actions.
//!
//! The drawing is the live spec (`state` and `data` as they are now) with what a renderer can't
//! know written into it: each stack starts at its top screen, a pager without a `stateKey` gets
//! one holding its page, and every node with an `onTap` gets a `testTag` of this module's own,
//! which the web page writes as the element's `data-testid`.

use super::{NODE_SKIP_KEYS, RunError, Runtime, bad, is_node, refuse};
use serde_json::{Map, Value, json};

/// Starts the `testTag` a drawn node with an `onTap` gets; its index follows.
const MARK: &str = "simee-run-";
/// Starts the state key a drawn pager without one gets.
const PAGE_KEY: &str = "simee-run-page-";

#[derive(Debug, Clone)]
struct Target {
    actions: Vec<Value>,
    /// Under a `repeat`: the one node stands for every item drawn.
    repeated: bool,
}

/// A running prototype as a renderer takes it.
#[derive(Debug, Clone)]
pub struct Drawing {
    pub spec: Value,
    targets: Vec<Target>,
}

struct Marker<'a> {
    runtime: &'a Runtime,
    targets: Vec<Target>,
    pages: Map<String, Value>,
}

impl Marker<'_> {
    fn walk(&mut self, value: &mut Value, repeated: bool) {
        match value {
            Value::Array(items) => items.iter_mut().for_each(|item| self.walk(item, repeated)),
            Value::Object(object) => {
                if is_node(object) {
                    self.node(object, repeated);
                }
                let repeated = repeated || object.contains_key("repeat");
                for (key, child) in object.iter_mut() {
                    if !NODE_SKIP_KEYS.contains(&key.as_str()) && key != "onTap" {
                        self.walk(child, repeated);
                    }
                }
            }
            _ => {}
        }
    }

    fn node(&mut self, node: &mut Map<String, Value>, repeated: bool) {
        let id = node.get("id").and_then(Value::as_str).unwrap_or_default().to_owned();
        match node.get("type").and_then(Value::as_str) {
            Some("stack") => {
                if let Some(top) = self.runtime.stacks.get(&id).and_then(|path| path.last()) {
                    node.insert("start".into(), json!(top));
                }
            }
            Some("pager") if !node.contains_key("stateKey") => {
                let key = format!("{PAGE_KEY}{}", self.pages.len());
                self.pages.insert(key.clone(), json!(self.runtime.pages.get(&id).copied().unwrap_or(0)));
                node.insert("stateKey".into(), json!(key));
            }
            _ => {}
        }
        if let Some(actions) = node.get("onTap").and_then(Value::as_array).cloned() {
            node.insert("testTag".into(), json!(format!("{MARK}{}", self.targets.len())));
            self.targets.push(Target { actions, repeated: repeated || node.contains_key("repeat") });
        }
    }
}

/// Whether any string under `value` holds a `{placeholder}`.
fn has_braces(value: &Value) -> bool {
    match value {
        Value::String(s) => s.contains('{'),
        Value::Array(items) => items.iter().any(has_braces),
        Value::Object(map) => map.values().any(has_braces),
        _ => false,
    }
}

impl Runtime {
    /// The prototype as it stands, for a renderer.
    ///
    /// # Errors
    /// [`RunError::Dismissed`] when there is nothing on screen.
    pub fn drawing(&self) -> Result<Drawing, RunError> {
        if !self.shown {
            return Err(RunError::Dismissed);
        }
        let mut spec = self.live_spec();
        let mut marker = Marker { runtime: self, targets: Vec::new(), pages: Map::new() };
        marker.walk(&mut spec["root"], false);
        let Marker { targets, pages, .. } = marker;
        if let (false, Some(object)) = (pages.is_empty(), spec.as_object_mut()) {
            let state = object.entry("state").or_insert_with(|| json!({}));
            if let Some(state) = state.as_object_mut() {
                state.extend(pages);
            }
        }
        Ok(Drawing { spec, targets })
    }

    /// Taps what was drawn: `test_ids` are the `data-testid`s of the elements under the point,
    /// the innermost first, and the first that is a node with an `onTap` has its actions run.
    ///
    /// # Errors
    /// When none is, when the node stands for every item of a `repeat` and its actions would need
    /// the item, and whatever the actions themselves answer.
    pub fn tap_drawn(&mut self, drawing: &Drawing, test_ids: &[String]) -> Result<(), RunError> {
        let target = test_ids
            .iter()
            // A part of a node is `<tag>.<part>`, and has no node of its own to tap.
            .find_map(|id| id.strip_prefix(MARK)?.parse::<usize>().ok().and_then(|n| drawing.targets.get(n)))
            .ok_or_else(|| bad("nothing under the tap has an `onTap` (a control's own change, such as a switch, isn't run)"))?;
        if target.repeated && target.actions.iter().any(has_braces) {
            return Err(refuse("a tap on a repeated item", "its actions read the item, which the host doesn't bind"));
        }
        self.run(&target.actions)
    }
}
