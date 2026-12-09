//! Patches: `add`, `replace`, `remove` and `test` against `/data` and `/state`, and `replaceNode`
//! for one node by id. A patch is pure and atomic: the first error in op order wins and nothing
//! is applied.

use crate::contract::contract;
use crate::json::{json_equal, stringify};
use crate::pointer::{array_index, is_data_pointer, pointer_tokens};
use crate::validate::{ValidationError, fail};
use serde_json::{Map, Value};

/// The most ops one patch may carry.
pub fn max_patch_ops() -> usize {
    contract().limits.count("MAX_PROTOTYPE_PATCH_OPS")
}

/// How a patch is applied.
#[derive(Debug, Clone, Copy, Default)]
pub struct PatchOptions {
    /// A `/state` test checks structure and key existence only: the host's copy of the state is
    /// not authoritative, so its value cannot decide.
    pub skip_state_tests: bool,
}

type Failure = Option<ValidationError>;

fn own<'a>(object: &'a Map<String, Value>, key: &str) -> Option<&'a Value> {
    object.get(key)
}

/// The first unknown member by Unicode code point, for cross-language ordering.
fn first_unknown<'a>(op: &'a Map<String, Value>, known: &[&str]) -> Option<&'a String> {
    op.keys().filter(|k| !known.contains(&k.as_str())).min()
}

fn op_shape(value: &Value, at: &str) -> Failure {
    let Some(op) = value.as_object() else {
        return Some(fail(at, "Expected object"));
    };
    let name = match own(op, "op").and_then(Value::as_str) {
        Some(n @ ("add" | "replace" | "remove" | "test" | "replaceNode")) => n,
        _ => return Some(fail(format!("{at}.op"), "Unknown or missing op")),
    };
    let required: &[&str] = match name {
        "replaceNode" => &["id", "node"],
        "remove" => &["path"],
        _ => &["path", "value"],
    };
    let mut known = vec!["op"];
    known.extend_from_slice(required);
    if let Some(unknown) = first_unknown(op, &known) {
        return Some(fail(format!("{at}.{unknown}"), "Unknown property"));
    }
    if let Some(missing) = required.iter().find(|k| !op.contains_key(**k)) {
        return Some(fail(format!("{at}.{missing}"), "Required property"));
    }
    op_types(op, name, at)
}

fn op_types(op: &Map<String, Value>, name: &str, at: &str) -> Failure {
    if name != "replaceNode" {
        return (!own(op, "path").is_some_and(Value::is_string)).then(|| fail(format!("{at}.path"), "Expected string"));
    }
    if !own(op, "id").and_then(Value::as_str).is_some_and(|id| !id.is_empty()) {
        return Some(fail(format!("{at}.id"), "Expected string"));
    }
    (!own(op, "node").is_some_and(Value::is_object)).then(|| fail(format!("{at}.node"), "Expected object"))
}

fn path_error(path: &str, at: &str) -> Failure {
    let prefix = path.split('/').nth(1);
    if path.starts_with('/') && matches!(prefix, Some("root" | "window" | "theme")) {
        return Some(fail(format!("{at}.path"), "Not patchable: use show for window, theme and root changes, or replaceNode for one node"));
    }
    let cut = if prefix == Some("data") { 5 } else { 6 };
    let suffix = path.get(cut..).unwrap_or_default();
    if matches!(prefix, Some("data" | "state")) && path.starts_with('/') && (suffix.is_empty() || is_data_pointer(suffix)) {
        return None;
    }
    Some(fail(format!("{at}.path"), "Patch paths start with /data or /state"))
}

fn scalar(value: &Value) -> bool {
    match value {
        Value::String(_) | Value::Bool(_) => true,
        Value::Number(n) => n.as_f64().is_some_and(f64::is_finite),
        _ => false,
    }
}

/// One step from a node to a child, for finding the node again to replace it.
#[derive(Clone)]
enum Step {
    Key(String),
    Index(usize),
}

struct TreeNode<'a> {
    node: &'a Map<String, Value>,
    path: String,
    steps: Vec<Step>,
    inside_repeat: bool,
}

const ADAPTIVE_SLOTS: [&str; 5] = ["list", "detail", "content", "main", "supporting"];

/// The node tree in the order the contract's hosts scan it: a node, then its `child`, adaptive
/// slots (last slot first), `screens` and `children`, each in order.
fn tree<'a>(root: &'a Map<String, Value>, path: String) -> Vec<TreeNode<'a>> {
    let mut stack = vec![TreeNode { node: root, path, steps: Vec::new(), inside_repeat: false }];
    let mut order = Vec::new();
    while let Some(current) = stack.pop() {
        let inside_repeat = current.inside_repeat || current.node.contains_key("repeat");
        let mut pushed: Vec<TreeNode<'a>> = Vec::new();
        if let Some(Value::Array(children)) = current.node.get("children") {
            for (i, value) in children.iter().enumerate().rev() {
                if let Some(node) = value.as_object() {
                    let mut steps = current.steps.clone();
                    steps.push(Step::Key("children".into()));
                    steps.push(Step::Index(i));
                    pushed.push(TreeNode { node, path: format!("{}.children[{i}]", current.path), steps, inside_repeat });
                }
            }
        }
        if let Some(Value::Object(screens)) = current.node.get("screens") {
            for (key, value) in screens.iter().rev() {
                if let Some(node) = value.as_object() {
                    let mut steps = current.steps.clone();
                    steps.push(Step::Key("screens".into()));
                    steps.push(Step::Key(key.clone()));
                    pushed.push(TreeNode {
                        node,
                        path: format!("{}.screens[{}]", current.path, stringify(&Value::String(key.clone()))),
                        steps,
                        inside_repeat,
                    });
                }
            }
        }
        if current.node.get("type").and_then(Value::as_str) == Some("adaptive") {
            for slot in ADAPTIVE_SLOTS {
                if let Some(node) = current.node.get(slot).and_then(Value::as_object) {
                    let mut steps = current.steps.clone();
                    steps.push(Step::Key(slot.into()));
                    pushed.push(TreeNode { node, path: format!("{}.{slot}", current.path), steps, inside_repeat });
                }
            }
        }
        if let Some(node) = current.node.get("child").and_then(Value::as_object) {
            let mut steps = current.steps.clone();
            steps.push(Step::Key("child".into()));
            pushed.push(TreeNode { node, path: format!("{}.child", current.path), steps, inside_repeat });
        }
        stack.extend(pushed);
        order.push(current);
    }
    order
}

/// A page write clamps to the pager's pages before control validation; other writes are unchanged.
fn pager_state_value(spec: &Map<String, Value>, key: &str, value: &Value) -> Value {
    let integer = value.as_f64().filter(|n| value.is_number() && n.fract() == 0.0);
    let (Some(root), Some(n)) = (spec.get("root").and_then(Value::as_object), integer) else {
        return value.clone();
    };
    for entry in tree(root, "root".into()) {
        let node = entry.node;
        if node.get("type").and_then(Value::as_str) == Some("pager")
            && node.get("stateKey").and_then(Value::as_str) == Some(key)
            && let Some(Value::Array(children)) = node.get("children")
            && !children.is_empty()
        {
            return Value::from(n.clamp(0.0, children.len() as f64 - 1.0) as i64);
        }
    }
    value.clone()
}

fn op_value(op: &Map<String, Value>) -> Value {
    op.get("value").cloned().unwrap_or(Value::Null)
}

fn apply_state(spec: &mut Map<String, Value>, op: &Map<String, Value>, kind: &str, at: &str, skip: bool) -> Failure {
    let path = op.get("path").and_then(Value::as_str).unwrap_or_default();
    let tokens = pointer_tokens(path.get(6..).unwrap_or_default());
    if tokens.len() != 1 {
        return Some(fail(format!("{at}.path"), "State patches address one key: /state/<key>"));
    }
    let key = &tokens[0];
    if !contract().pattern_matches("stateKey", key) {
        return Some(fail(format!("{at}.path"), "Invalid state key"));
    }
    let value = op_value(op);
    if kind != "remove" && !scalar(&value) {
        return Some(fail(format!("{at}.value"), "Invalid scalar value"));
    }
    let mut state = match spec.get("state") {
        Some(Value::Object(existing)) => existing.clone(),
        _ => Map::new(),
    };
    if kind != "add" && !state.contains_key(key) {
        return Some(fail(format!("{at}.path"), "Path does not exist"));
    }
    if kind == "test" {
        let equal = state.get(key).is_some_and(|v| json_equal(v, &value));
        return (!(skip || equal)).then(|| fail(format!("{at}.value"), "Test failed"));
    }
    if kind == "remove" {
        state.remove(key);
    } else {
        let stored = pager_state_value(spec, key, &value);
        state.insert(key.clone(), stored);
    }
    // The key was written into the working copy; keep the state object even when empty.
    spec.insert("state".into(), Value::Object(state));
    None
}

fn index(token: &str, len: usize, add: bool) -> Option<usize> {
    if add && token == "-" {
        return Some(len);
    }
    let n = array_index(token)?;
    (n < len || (add && n == len)).then_some(n)
}

fn apply_member(parent: &mut Map<String, Value>, key: &str, kind: &str, op: &Map<String, Value>, at: &str) -> Failure {
    if kind != "add" && !parent.contains_key(key) {
        return Some(fail(format!("{at}.path"), "Path does not exist"));
    }
    let value = op_value(op);
    match kind {
        "test" => (!parent.get(key).is_some_and(|v| json_equal(v, &value))).then(|| fail(format!("{at}.value"), "Test failed")),
        "remove" => {
            parent.remove(key);
            None
        }
        _ => {
            parent.insert(key.to_owned(), value);
            None
        }
    }
}

fn apply_array(parent: &mut Vec<Value>, token: &str, kind: &str, op: &Map<String, Value>, at: &str) -> Failure {
    let Some(i) = index(token, parent.len(), kind == "add") else {
        return Some(fail(format!("{at}.path"), "Path does not exist"));
    };
    let value = op_value(op);
    match kind {
        "test" => (!json_equal(&parent[i], &value)).then(|| fail(format!("{at}.value"), "Test failed")),
        "add" => {
            parent.insert(i, value);
            None
        }
        "replace" => {
            parent[i] = value;
            None
        }
        _ => {
            parent.remove(i);
            None
        }
    }
}

fn descend_mut<'a>(value: &'a mut Value, token: &str) -> Option<&'a mut Value> {
    match value {
        Value::Array(items) => {
            let i = index(token, items.len(), false)?;
            items.get_mut(i)
        }
        Value::Object(map) => map.get_mut(token),
        _ => None,
    }
}

fn apply_data(spec: &mut Map<String, Value>, op: &Map<String, Value>, kind: &str, at: &str) -> Failure {
    let path = op.get("path").and_then(Value::as_str).unwrap_or_default();
    let tokens = pointer_tokens(path.get(5..).unwrap_or_default());
    let Some((key, parents)) = tokens.split_last() else {
        return apply_member(spec, "data", kind, op, at);
    };
    let mut parent = spec.get_mut("data");
    for token in parents {
        parent = parent.and_then(|p| descend_mut(p, token));
    }
    match parent {
        Some(Value::Array(items)) => apply_array(items, key, kind, op, at),
        Some(Value::Object(map)) => apply_member(map, key, kind, op, at),
        _ => Some(fail(format!("{at}.path"), "Path does not exist")),
    }
}

fn replacement_error(id: &str, node: &Map<String, Value>, at: &str) -> Failure {
    if node.get("id").and_then(Value::as_str) != Some(id) {
        return Some(fail(format!("{at}.node.id"), "Replacement must keep the same id"));
    }
    for entry in tree(node, format!("{at}.node")) {
        if entry.node.get("type").and_then(Value::as_str) == Some("use") {
            return Some(fail(format!("{}.type", entry.path), "Components are not expanded in a patch: inline the node or use show"));
        }
        let element =
            entry.node.get("anchor").and_then(Value::as_object).and_then(|a| a.get("type")).and_then(Value::as_str) == Some("element");
        if element {
            return Some(fail(
                format!("{}.anchor.type", entry.path),
                "Element anchors are resolved by show: use a bounds anchor or use show",
            ));
        }
    }
    None
}

fn replace_node(spec: &mut Map<String, Value>, op: &Map<String, Value>, at: &str) -> Failure {
    let id = op.get("id").and_then(Value::as_str).unwrap_or_default();
    let Some(node) = op.get("node").and_then(Value::as_object) else {
        return Some(fail(format!("{at}.node"), "Expected object"));
    };
    if let Some(error) = replacement_error(id, node, at) {
        return Some(error);
    }
    let steps = {
        let Some(root) = spec.get("root").and_then(Value::as_object) else {
            return Some(fail(format!("{at}.id"), "Unknown node id"));
        };
        let matches: Vec<TreeNode<'_>> =
            tree(root, "root".into()).into_iter().filter(|entry| entry.node.get("id").and_then(Value::as_str) == Some(id)).collect();
        match matches.as_slice() {
            [] => return Some(fail(format!("{at}.id"), "Unknown node id")),
            [one] => {
                if one.steps.is_empty() {
                    return Some(fail(format!("{at}.id"), "The root cannot be replaced: use show"));
                }
                if one.inside_repeat {
                    return Some(fail(format!("{at}.id"), "A node inside a repeat cannot be replaced: replace the repeating node"));
                }
                one.steps.clone()
            }
            _ => return Some(fail(format!("{at}.id"), "Node id is not unique")),
        }
    };
    let mut cursor = spec.get_mut("root");
    for step in &steps {
        cursor = cursor.and_then(|value| match (step, value) {
            (Step::Key(key), Value::Object(map)) => map.get_mut(key),
            (Step::Index(i), Value::Array(items)) => items.get_mut(*i),
            _ => None,
        });
    }
    if let Some(slot) = cursor {
        *slot = Value::Object(node.clone());
    }
    None
}

fn apply_op(spec: &mut Map<String, Value>, op: &Map<String, Value>, at: &str, skip: bool) -> Failure {
    let kind = op.get("op").and_then(Value::as_str).unwrap_or_default();
    if kind == "replaceNode" {
        return replace_node(spec, op, at);
    }
    let path = op.get("path").and_then(Value::as_str).unwrap_or_default();
    if let Some(error) = path_error(path, at) {
        return Some(error);
    }
    if path.starts_with("/state") { apply_state(spec, op, kind, at, skip) } else { apply_data(spec, op, kind, at) }
}

/// Applies `ops` to a copy of `spec`. Pure: neither argument changes, the first error in op order
/// wins and nothing is applied.
pub fn apply_patch(spec: &Value, ops: &Value, options: PatchOptions) -> Result<Value, ValidationError> {
    let Some(object) = spec.as_object() else {
        return Err(fail("$", "Expected object"));
    };
    let Some(ops) = ops.as_array() else {
        return Err(fail("ops", "Expected array"));
    };
    if ops.is_empty() || ops.len() > max_patch_ops() {
        return Err(fail("ops", "Array length out of range"));
    }
    let mut copy = object.clone();
    for (i, op) in ops.iter().enumerate() {
        let at = format!("ops[{i}]");
        if let Some(error) = op_shape(op, &at) {
            return Err(error);
        }
        let Some(op) = op.as_object() else { continue };
        if let Some(error) = apply_op(&mut copy, op, &at, options.skip_state_tests) {
            return Err(error);
        }
    }
    Ok(Value::Object(copy))
}

fn op_path(value: &Value) -> Option<&str> {
    value.as_object().and_then(|op| op.get("path")).and_then(Value::as_str)
}

/// True when any op addresses `/state`; callers require `baseRevision` then.
pub fn patch_touches_state(ops: &Value) -> bool {
    ops.as_array().is_some_and(|ops| ops.iter().filter_map(op_path).any(|p| p == "/state" || p.starts_with("/state/")))
}

/// The `/data` paths the ops address; `replaceNode` and `/state` ops touch none.
pub fn patch_data_paths(ops: &Value) -> Vec<String> {
    ops.as_array()
        .map(|ops| ops.iter().filter_map(op_path).filter(|p| *p == "/data" || p.starts_with("/data/")).map(str::to_owned).collect())
        .unwrap_or_default()
}
