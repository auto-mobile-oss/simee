//! Static route relationships, checked after the contract walk: each stack's declared `routes`
//! (known screens, param names, no params on the start screen, no `onBack`/`onEnter` loops), the
//! params each `push`, `replace` and `setStack` supplies, and where `{route.x}` placeholders may
//! appear. Route values stay dynamic until navigation runs on a device. Ported from AutoMobile's
//! `prototypeRoutes.ts` (`prototypeRoutesError`).

use crate::json::{cmp_utf16, key_path, stringify};
use crate::template::{field_references, render_scalar, route_binding};
use crate::validate::{Ctx, Failure, Located, ValidationError, fail};
use serde_json::{Map, Value};
use std::cell::RefCell;
use std::collections::HashMap;

type Raw = Map<String, Value>;

fn record(value: Option<&Value>) -> Option<&Raw> {
    value.and_then(Value::as_object)
}

fn route_fields(text: &str) -> Vec<String> {
    field_references(text, &route_binding())
}

fn path_key(key: &str) -> bool {
    crate::contract::contract().pattern_matches("pathKey", key)
}

/// JavaScript's `===` between two members, `None` being `undefined`.
pub(crate) fn strict_eq(left: Option<&Value>, right: Option<&Value>) -> bool {
    match (left, right) {
        (None, None) => true,
        (Some(Value::Number(a)), Some(Value::Number(b))) => a.as_f64() == b.as_f64(),
        (Some(Value::Array(_) | Value::Object(_)), _) | (_, Some(Value::Array(_) | Value::Object(_))) => false,
        (Some(a), Some(b)) => a == b,
        _ => false,
    }
}

/// JavaScript's `String(value)`, `None` being `undefined`.
pub(crate) fn js_string(value: Option<&Value>) -> String {
    value.map_or_else(|| "undefined".to_owned(), render_scalar)
}

pub(crate) fn sorted_keys(map: &Raw) -> Vec<&String> {
    let mut keys: Vec<&String> = map.keys().collect();
    keys.sort_by(|a, b| cmp_utf16(a, b));
    keys
}

pub(crate) fn type_of(value: &Value) -> &'static str {
    match value {
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        _ => "object",
    }
}

fn declared_route_params_error(route: &Raw, route_path: &str, is_start: bool) -> Failure {
    let empty = Raw::new();
    let params = record(route.get("params")).unwrap_or(&empty);
    if let Some(key) = sorted_keys(params).into_iter().find(|k| !path_key(k)) {
        return Some(fail(key_path(&format!("{route_path}.params"), key), "Invalid route param name"));
    }
    (is_start && !params.is_empty()).then(|| fail(format!("{route_path}.params"), "Start screen cannot declare route params"))
}

fn on_back_loop_error(action: &Located<'_>, route_path: &str, stack_id: Option<&Value>) -> Failure {
    let value = action.value;
    let loops = action.path.starts_with(&format!("{route_path}.onBack["))
        && value.get("type").and_then(Value::as_str) == Some("pop")
        && strict_eq(value.get("stack"), stack_id)
        && value.get("force") != Some(&Value::Bool(true));
    loops.then(|| fail(&action.path, "Direct onBack pop requires force: true"))
}

fn on_enter_loop_error(action: &Located<'_>, route_path: &str, stack_id: Option<&Value>, screen: &str) -> Failure {
    let value = action.value;
    let loops = action.path.starts_with(&format!("{route_path}.onEnter["))
        && matches!(js_string(value.get("type")).as_str(), "push" | "replace")
        && strict_eq(value.get("stack"), stack_id)
        && value.get("screen").and_then(Value::as_str) == Some(screen);
    loops.then(|| fail(&action.path, "onEnter cannot navigate to its own screen"))
}

fn stack_routes_error(stack: &Located<'_>, actions: &[Located<'_>]) -> Failure {
    let empty = Raw::new();
    let screens = record(stack.value.get("screens")).unwrap_or(&empty);
    let routes = record(stack.value.get("routes")).unwrap_or(&empty);
    for name in sorted_keys(routes) {
        let route_path = key_path(&format!("{}.routes", stack.path), name);
        if !screens.contains_key(name) {
            return Some(fail(route_path, "Unknown route screen"));
        }
        let is_start = stack.value.get("start").and_then(Value::as_str) == Some(name.as_str());
        if let Some(error) = declared_route_params_error(record(routes.get(name)).unwrap_or(&empty), &route_path, is_start) {
            return Some(error);
        }
        let id = stack.value.get("id");
        if let Some(error) =
            actions.iter().find_map(|a| on_back_loop_error(a, &route_path, id).or_else(|| on_enter_loop_error(a, &route_path, id, name)))
        {
            return Some(error);
        }
    }
    None
}

fn supplied_route_params_error(params: &Raw, declared: &Raw, path: &str) -> Failure {
    for key in sorted_keys(params) {
        if !path_key(key) {
            return Some(fail(path, "Invalid route param name"));
        }
        let quoted = stringify(&Value::String(key.clone()));
        let Some(kind) = declared.get(key) else {
            return Some(fail(path, format!("Undeclared route param {quoted}")));
        };
        let supplied = &params[key];
        if !supplied.is_object() && kind.as_str() != Some(type_of(supplied)) {
            return Some(fail(path, format!("Wrong type for route param {quoted}")));
        }
    }
    let missing = sorted_keys(declared).into_iter().find(|key| !params.contains_key(*key))?;
    Some(fail(path, format!("Missing route param {}", stringify(&Value::String(missing.clone())))))
}

fn navigation_entry_error(raw: &Value, stack: &Raw, action: &Located<'_>) -> Failure {
    let empty = Raw::new();
    let entry = raw.as_object().unwrap_or(&empty);
    let screen = js_string(entry.get("screen"));
    if !record(stack.get("screens")).is_some_and(|s| s.contains_key(&screen)) {
        let set_stack = action.value.get("type").and_then(Value::as_str) == Some("setStack");
        return set_stack.then(|| fail(&action.path, "Unknown stack screen"));
    }
    let declared = record(record(stack.get("routes")).and_then(|r| r.get(&screen))).and_then(|r| record(r.get("params")));
    supplied_route_params_error(record(entry.get("params")).unwrap_or(&empty), declared.unwrap_or(&empty), &action.path)
}

fn navigation_route_error(action: &Located<'_>, stacks: &[&Located<'_>]) -> Failure {
    let value = action.value;
    let kind = js_string(value.get("type"));
    if !matches!(kind.as_str(), "push" | "replace" | "setStack") {
        return None;
    }
    // An unknown stack is the stack reference check's to report.
    let stack = stacks.iter().find(|s| strict_eq(s.value.get("id"), value.get("stack")))?.value;
    match value.get("path") {
        Some(Value::Array(entries)) if kind == "setStack" => entries.iter().find_map(|entry| navigation_entry_error(entry, stack, action)),
        _ => navigation_entry_error(&Value::Object(value.clone()), stack, action),
    }
}

/// `prototypeRoutesError`: each stack's routes, then each navigation action's params, then the
/// placeholder scope.
pub(crate) fn routes_error(spec: &Value, ctx: &Ctx<'_>) -> Failure {
    let stacks: Vec<&Located<'_>> = ctx.nodes.iter().filter(|n| n.value.get("type").and_then(Value::as_str) == Some("stack")).collect();
    stacks
        .iter()
        .find_map(|stack| stack_routes_error(stack, &ctx.actions))
        .or_else(|| ctx.actions.iter().find_map(|action| navigation_route_error(action, &stacks)))
        .or_else(|| placeholder_scope_error(spec, ctx, &stacks))
}

/// The screen whose route params a field may name: the nearest enclosing screen or route
/// lifecycle path.
fn placeholder_scope<'m>(field_path: &str, owners: &HashMap<String, &'m Raw>) -> Option<&'m Raw> {
    let mut parent = field_path;
    while parent.contains('.') {
        parent = &parent[..parent.rfind('.').unwrap_or_default()];
        if let Some(scope) = owners.get(parent) {
            return Some(*scope);
        }
    }
    None
}

fn route_placeholder_error(value: &str, field_path: &str, scope: Option<&Raw>) -> Failure {
    let names = route_fields(value);
    if names.is_empty() {
        return None;
    }
    let Some(scope) = scope else {
        return Some(fail(field_path, "Route placeholder outside a screen"));
    };
    let name = names.into_iter().find(|name| !scope.contains_key(name))?;
    Some(fail(field_path, format!("Undeclared route param {}", stringify(&Value::String(name)))))
}

fn route_pointer_error(value: &str, field_path: &str, kind: &str) -> Failure {
    let pointer = matches!(kind, "dataPath" | "requestInto" | "routePointer");
    let split = value.split('/').any(|part| {
        let names = route_fields(part);
        !names.is_empty() && (names.len() != 1 || part != format!("{{route.{}}}", names[0]))
    });
    (pointer && split).then(|| fail(field_path, "Route placeholder must occupy a whole data pointer segment"))
}

fn repeat_alias(node: &Raw) -> bool {
    record(node.get("repeat")).and_then(|r| r.get("as")).and_then(Value::as_str) == Some("route")
}

fn placeholder_scope_error(spec: &Value, ctx: &Ctx<'_>, stacks: &[&Located<'_>]) -> Failure {
    let empty = Raw::new();
    let mut owners: HashMap<String, &Raw> = HashMap::new();
    for stack in stacks {
        let routes = record(stack.value.get("routes"));
        for screen in record(stack.value.get("screens")).into_iter().flat_map(Map::keys) {
            let params = record(routes.and_then(|r| r.get(screen))).and_then(|r| record(r.get("params"))).unwrap_or(&empty);
            owners.insert(format!("{}.screens[{}]", stack.path, stringify(&Value::String(screen.clone()))), params);
            owners.insert(key_path(&format!("{}.routes", stack.path), screen), params);
        }
    }
    let uses_routes = !(crate::platform_gates::ROUTES.fields)(&crate::tree::Tree::new(spec), None).is_empty();
    let aliases: Vec<String> = ctx.nodes.iter().filter(|n| repeat_alias(n.value)).map(|n| format!("{}.children[", n.path)).collect();
    let error: RefCell<Option<ValidationError>> = RefCell::new(None);
    let mut visit = |value: &Value, field_path: &str, kind: &'static str| {
        let Some(text) = value.as_str() else { return };
        if !uses_routes && aliases.iter().any(|prefix| field_path.starts_with(prefix.as_str())) {
            return;
        }
        let mut error = error.borrow_mut();
        if error.is_none() {
            let scope = placeholder_scope(field_path, &owners);
            *error = route_placeholder_error(text, field_path, scope).or_else(|| route_pointer_error(text, field_path, kind));
        }
    };
    for (node, path) in crate::semantic::walk_nodes(spec) {
        if uses_routes && repeat_alias(node) && error.borrow().is_none() {
            *error.borrow_mut() = Some(fail(format!("{path}.repeat.as"), "route is reserved for route params"));
        }
        crate::fields::node_fields(node, &path, true, &mut visit);
    }
    crate::fields::handler_fields(spec, &mut visit);
    error.into_inner()
}
