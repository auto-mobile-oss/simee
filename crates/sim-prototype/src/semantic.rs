//! Checks over the whole tree that run after the contract walk, in the order the hosts report
//! them: the cross-node rules a field-by-field rule tree cannot say.
//!
//! This is the part of AutoMobile's validator ported so far; docs/prototype.md lists the rest.

use crate::contract::Limits;
use crate::json::key_path;
use crate::pointer::resolve_pointer;
use crate::validate::{Ctx, Failure, Located, fail};
use serde_json::{Map, Value};
use std::collections::BTreeSet;

/// The layout checks over the whole tree (grid spans, swipe actions, pager keys, repeat sources).
pub(crate) fn layout_errors(spec: &Value, ctx: &Ctx<'_>) -> Failure {
    grid_span_errors(ctx)
        .or_else(|| swipe_actions_errors(ctx))
        .or_else(|| pager_state_key_errors(ctx))
        .or_else(|| repeat_source_errors(spec, ctx))
}

/// The node reference checks (pagers, stacks), then the state type checks: AutoMobile runs these
/// after its platform checks.
pub(crate) fn reference_errors(spec: &Value, ctx: &Ctx<'_>) -> Failure {
    let state = spec.get("state").and_then(Value::as_object);
    pager_errors(ctx).or_else(|| stack_errors(ctx)).or_else(|| literal_binding_errors(ctx, state))
}

fn is_type(node: &Map<String, Value>, name: &str) -> bool {
    node.get("type").and_then(Value::as_str) == Some(name)
}

fn inside(path: &str, ancestor: &str) -> bool {
    path.strip_prefix(ancestor).is_some_and(|rest| rest.starts_with('.'))
}

/// Span belongs to the immediate grid parent, including repeat templates.
fn grid_span_errors(ctx: &Ctx<'_>) -> Failure {
    let mut parents: std::collections::HashMap<String, &Map<String, Value>> = std::collections::HashMap::new();
    for Located { value, path } in &ctx.nodes {
        if let Some(span) = value.get("span") {
            let parent = parents.get(path).filter(|p| is_type(p, "grid"));
            let Some(parent) = parent else {
                return Some(fail(format!("{path}.span"), "span requires a direct grid parent"));
            };
            if let (Some(columns), Some(span)) = (parent.get("columns").and_then(Value::as_f64), span.as_f64())
                && span > columns
            {
                return Some(fail(format!("{path}.span"), "span exceeds grid columns"));
            }
        }
        if let Some(Value::Array(children)) = value.get("children") {
            for index in 0..children.len() {
                parents.insert(format!("{path}.children[{index}]"), value);
            }
        }
    }
    None
}

/// A swipe needs an action side, and a horizontal pager or carousel would steal its drag.
fn swipe_actions_errors(ctx: &Ctx<'_>) -> Failure {
    for Located { value, path } in &ctx.nodes {
        let Some(swipe) = value.get("swipeActions").and_then(Value::as_object) else { continue };
        if !swipe.contains_key("start") && !swipe.contains_key("end") {
            return Some(fail(format!("{path}.swipeActions"), "swipeActions needs start or end"));
        }
        let blocked = ctx.nodes.iter().any(|a| {
            inside(path, &a.path)
                && (is_type(a.value, "carousel")
                    || (is_type(a.value, "pager") && a.value.get("axis").and_then(Value::as_str) != Some("vertical")))
        });
        if blocked {
            return Some(fail(format!("{path}.swipeActions"), "swipeActions cannot appear inside a horizontal pager or carousel"));
        }
    }
    None
}

fn pager_state_key_errors(ctx: &Ctx<'_>) -> Failure {
    let mut keys = BTreeSet::new();
    for Located { value, path } in &ctx.nodes {
        let Some(key) = value.get("stateKey").and_then(Value::as_str).filter(|_| is_type(value, "pager")) else {
            continue;
        };
        if ctx.nodes.iter().any(|a| a.value.contains_key("repeat") && inside(path, &a.path)) {
            return Some(fail(format!("{path}.stateKey"), "Pager stateKey cannot appear inside repeat"));
        }
        if !keys.insert(key.to_owned()) {
            return Some(fail(format!("{path}.stateKey"), "Two pagers cannot bind the same state key"));
        }
    }
    None
}

/// Whether a `scroll` with the given axis encloses the node at `path`.
fn inside_scroll(ctx: &Ctx<'_>, path: &str, horizontal: bool) -> bool {
    ctx.nodes.iter().any(|a| {
        is_type(a.value, "scroll")
            && (a.value.get("axis").and_then(Value::as_str) == Some("horizontal")) == horizontal
            && inside(path, &a.path)
    })
}

fn pager_errors(ctx: &Ctx<'_>) -> Failure {
    let mut pagers = BTreeSet::new();
    for Located { value, path } in &ctx.nodes {
        let horizontal_pager = is_type(value, "pager") && value.get("axis").and_then(Value::as_str) != Some("vertical");
        if is_type(value, "carousel") && inside_scroll(ctx, path, true) {
            return Some(fail(path, "A carousel cannot appear inside a horizontal scroll"));
        }
        if horizontal_pager && inside_scroll(ctx, path, true) {
            return Some(fail(path, "A horizontal pager cannot appear inside a horizontal scroll"));
        }
        if let Some(id) = value.get("id").and_then(Value::as_str).filter(|_| is_type(value, "pager")) {
            if !pagers.insert(id.to_owned()) {
                return Some(fail(format!("{path}.id"), "Duplicate pager id"));
            }
            if value.get("axis").and_then(Value::as_str) == Some("vertical") && inside_scroll(ctx, path, false) {
                return Some(fail(format!("{path}.axis"), "A vertical pager cannot appear inside a vertical scroll"));
            }
        }
    }
    for Located { value, path } in ctx.nodes.iter().chain(&ctx.actions) {
        if let Some(pager) = value.get("pager").and_then(Value::as_str)
            && !pagers.contains(pager)
        {
            return Some(fail(format!("{path}.pager"), "Unknown pager id"));
        }
    }
    for Located { value, path } in &ctx.actions {
        let Some(context) = value.get("context").and_then(Value::as_object) else { continue };
        for (name, binding) in context {
            let page = binding.get("page").and_then(Value::as_str);
            if page.is_some_and(|p| !pagers.contains(p)) {
                return Some(fail(key_path(&format!("{path}.context"), name), "Unknown pager id"));
            }
        }
    }
    None
}

fn stack_errors(ctx: &Ctx<'_>) -> Failure {
    let mut stacks: std::collections::HashMap<&str, &Map<String, Value>> = std::collections::HashMap::new();
    for Located { value, path } in &ctx.nodes {
        let Some(id) = value.get("id").and_then(Value::as_str).filter(|_| is_type(value, "stack")) else { continue };
        if stacks.contains_key(id) {
            return Some(fail(format!("{path}.id"), "Duplicate stack id"));
        }
        let screens = value.get("screens").and_then(Value::as_object);
        let start = value.get("start").and_then(Value::as_str);
        let Some(screens) = screens.filter(|s| start.is_some_and(|name| s.contains_key(name))) else {
            return Some(fail(format!("{path}.start"), "Unknown start screen"));
        };
        stacks.insert(id, screens);
    }
    for Located { value, path } in &ctx.actions {
        let Some(stack) = value.get("stack").and_then(Value::as_str) else { continue };
        let Some(screens) = stacks.get(stack) else {
            return Some(fail(format!("{path}.stack"), "Unknown stack id"));
        };
        if value.get("screen").and_then(Value::as_str).is_some_and(|screen| !screens.contains_key(screen)) {
            return Some(fail(format!("{path}.screen"), "Unknown stack screen"));
        }
    }
    None
}

/// A control bound to a literal state key needs a state value of its type. A templated key
/// (`item_{index}`) is bound per repeat instance and is not checked here.
fn literal_binding_errors(ctx: &Ctx<'_>, state: Option<&Map<String, Value>>) -> Failure {
    // The state value a literal key names: `None` for a templated key, `Some(None)` when undeclared.
    let stored = |key: Option<&Value>| -> Option<Option<&Value>> {
        let key = key?.as_str().filter(|k| ctx.contract.pattern_matches("stateKey", k))?;
        Some(state.and_then(|s| s.get(key)))
    };
    for Located { value, path } in &ctx.nodes {
        let kind = value.get("type").and_then(Value::as_str).unwrap_or_default();
        let wants = |found: Option<Option<&Value>>, ok: fn(&Value) -> bool| found.is_some_and(|v| !v.is_some_and(ok));
        if matches!(kind, "textField" | "searchBar") && wants(stored(value.get("stateKey")), Value::is_string) {
            return Some(fail(format!("{path}.stateKey"), "Text field requires a string state key"));
        }
        if kind == "searchBar" && wants(stored(value.get("activeKey")), Value::is_boolean) {
            return Some(fail(format!("{path}.activeKey"), "Search bar requires a boolean active key"));
        }
        if matches!(kind, "switch" | "checkbox") && wants(stored(value.get("stateKey")), Value::is_boolean) {
            return Some(fail(format!("{path}.stateKey"), "Toggle control requires a boolean state key"));
        }
    }
    None
}

/// The node tree depth-first in authored order, safe before nesting depth is checked.
pub(crate) fn walk_nodes(spec: &Value) -> Vec<(&Map<String, Value>, String)> {
    let mut pending: Vec<(&Value, String)> = Vec::new();
    if let Some(root) = spec.get("root") {
        pending.push((root, "root".into()));
    }
    let mut order = Vec::new();
    while let Some((value, path)) = pending.pop() {
        let Some(node) = value.as_object() else { continue };
        let mut children: Vec<(&Value, String)> = Vec::new();
        for (key, child) in node {
            let adaptive = is_type(node, "adaptive") && matches!(key.as_str(), "list" | "detail" | "content" | "main" | "supporting");
            let list_part = is_type(node, "list") && matches!(key.as_str(), "header" | "footer");
            if adaptive || key == "child" || list_part {
                children.push((child, format!("{path}.{key}")));
            }
            if key == "children"
                && let Value::Array(items) = child
            {
                children.extend(items.iter().enumerate().map(|(i, c)| (c, format!("{path}.children[{i}]"))));
            }
            if key == "screens"
                && let Value::Object(screens) = child
            {
                children.extend(
                    screens
                        .iter()
                        .map(|(name, c)| (c, format!("{path}.screens[{}]", crate::json::stringify(&Value::String(name.clone()))))),
                );
            }
        }
        order.push((node, path));
        pending.extend(children.into_iter().rev());
    }
    order
}

/// Prefer a list's source path over the generic data-array budget for oversized feeds.
pub(crate) fn list_limit_error(spec: &Value, limits: &Limits) -> Failure {
    let max = limits.count("MAX_PROTOTYPE_LIST_ITEMS");
    walk_nodes(spec).into_iter().find_map(|(node, path)| {
        let pointer = node.get("repeat")?.get("items")?.get("path")?.as_str()?;
        if !is_type(node, "list") {
            return None;
        }
        let items = resolve_pointer(spec.get("data")?, pointer)?.as_array()?;
        (items.len() > max).then(|| fail(format!("{path}.repeat.items.path"), format!("Repeat path resolves to more than {max} items")))
    })
}

/// A top-level repeat reads an array of objects from `/data`.
fn repeat_source_errors(spec: &Value, ctx: &Ctx<'_>) -> Failure {
    let max_items = ctx
        .contract
        .definition("repeat")
        .and_then(|r| r.fields.get("items"))
        .and_then(|f| f.rule.options.iter().find(|o| o.kind == "array"))
        .and_then(|o| o.max)
        .map_or(usize::MAX, |m| m as usize);
    let list_items = ctx.limits.count("MAX_PROTOTYPE_LIST_ITEMS");
    for Located { value, path } in &ctx.nodes {
        let Some(pointer) = value.get("repeat").and_then(|r| r.get("items")).and_then(|i| i.get("path")).and_then(Value::as_str) else {
            continue;
        };
        let at = format!("{path}.repeat.items.path");
        let Some(items) = spec.get("data").and_then(|d| resolve_pointer(d, pointer)).and_then(Value::as_array) else {
            return Some(fail(at, "Repeat path does not resolve to an array"));
        };
        let maximum = if is_type(value, "list") { list_items } else { max_items };
        if items.len() > maximum {
            return Some(fail(at, format!("Repeat path resolves to more than {maximum} items")));
        }
        if is_type(value, "list") && value.get("maxItems").and_then(Value::as_f64).is_some_and(|m| items.len() as f64 > m) {
            return Some(fail(at, "List data has more items than maxItems"));
        }
        if let Some(bad) = items.iter().position(|item| !item.is_object()) {
            return Some(fail(at, format!("Repeat path item {bad} is not an object")));
        }
    }
    None
}
