//! Inbound `links` and text `linkify`: the link table (path patterns, captures, query
//! declarations, duplicate shapes, the 32-entry limit), `prototype_links_v1`, the `{link}`
//! bindings each action may read with their route param and state types, then `linkify` on text
//! nodes and `{match}` bindings outside `linkify.onTap`. Ported from AutoMobile's
//! `prototypeInboundLinks.ts`, `prototypeLinkMatcher.ts` and `prototypeLinkify.ts`.

use crate::json::{cmp_utf16, js_stringify, stringify};
use crate::validate::{Ctx, Failure, Located, fail};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashSet};

type Raw = Map<String, Value>;

/// The most link entries a table may have; the error is reported once, at this index.
const MAX_LINK_ENTRIES: usize = 32;
const BINDING_MAPS: [&str; 6] = ["params", "context", "args", "headers", "query", "form"];

/// `String(value)` for the scalars a spec carries (`undefined` for a missing member).
fn js_string(value: Option<&Value>) -> String {
    match value {
        None => "undefined".into(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Null) => "null".into(),
        Some(Value::Object(_)) => "[object Object]".into(),
        Some(Value::Array(items)) => {
            items.iter().map(|item| if item.is_null() { String::new() } else { js_string(Some(item)) }).collect::<Vec<_>>().join(",")
        }
        Some(other) => js_stringify(other),
    }
}

/// JavaScript truthiness.
fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Some(Value::String(s)) => !s.is_empty(),
        Some(_) => true,
    }
}

/// `===` between two members, where a missing member is `undefined`.
fn strict_equal(a: Option<&Value>, b: Option<&Value>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(Value::Null), Some(Value::Null)) => true,
        (Some(Value::String(x)), Some(Value::String(y))) => x == y,
        (Some(Value::Bool(x)), Some(Value::Bool(y))) => x == y,
        (Some(Value::Number(x)), Some(Value::Number(y))) => x.as_f64() == y.as_f64(),
        _ => false,
    }
}

fn is_name(text: &str) -> bool {
    let mut chars = text.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic()) && text.len() <= 32 && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn is_literal_segment(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'~' | b'-'))
}

fn is_query_type(text: &str) -> bool {
    matches!(text.strip_suffix('?').unwrap_or(text), "string" | "int" | "number" | "boolean")
}

fn capture_name(segment: &str) -> Option<&str> {
    segment.strip_prefix('{').and_then(|s| s.strip_suffix('}')).filter(|name| is_name(name))
}

fn pattern_segments(path: &str) -> Option<Vec<&str>> {
    if path == "/" {
        return Some(Vec::new());
    }
    let segments: Vec<&str> = path.strip_prefix('/')?.split('/').collect();
    segments.iter().all(|part| is_literal_segment(part) || capture_name(part).is_some()).then_some(segments)
}

/// One link entry as the matcher sees it: its path, scalar query declarations and the captures
/// its actions read.
struct Entry<'a> {
    path: String,
    query: Vec<(&'a str, String)>,
    used: BTreeSet<&'a str>,
}

fn entry(value: &Value) -> Entry<'_> {
    let raw = value.as_object();
    let query = raw
        .and_then(|r| r.get("query"))
        .and_then(Value::as_object)
        .map(|q| {
            q.iter()
                .map(|(name, declaration)| {
                    let kind = match declaration {
                        Value::String(s) => s.clone(),
                        other => js_string(other.as_object().and_then(|d| d.get("type"))),
                    };
                    (name.as_str(), kind)
                })
                .collect()
        })
        .unwrap_or_default();
    let mut used = BTreeSet::new();
    if let Some(actions) = raw.and_then(|r| r.get("actions")) {
        bindings(actions, &mut |name| {
            used.insert(name);
            false
        });
    }
    Entry { path: js_string(raw.and_then(|r| r.get("path"))), query, used }
}

/// Every `{link: name}` binding an action reads, in member order; stops when `found` says so.
/// Literal `{value}` objects (unless a `value` holds a link) and payloads are never bindings.
fn bindings<'a>(value: &'a Value, found: &mut dyn FnMut(&'a str) -> bool) -> bool {
    match value {
        Value::Array(items) => items.iter().any(|item| bindings(item, found)),
        Value::Object(form) => form_bindings(form, found),
        _ => false,
    }
}

/// `validateLinkTable`'s first error: the table limit, then each entry's pattern, captures and
/// query, then a repeated pattern shape.
fn link_table_error(entries: &[Entry<'_>]) -> Option<(usize, String)> {
    let mut shapes = HashSet::new();
    for (index, entry) in entries.iter().enumerate() {
        if index == MAX_LINK_ENTRIES {
            return Some((index, format!("At most {MAX_LINK_ENTRIES} link entries are allowed")));
        }
        let Some(segments) = pattern_segments(&entry.path) else {
            return Some((index, "Invalid link path pattern".into()));
        };
        let mut captures = BTreeSet::new();
        for name in segments.iter().filter_map(|s| capture_name(s)) {
            if !captures.insert(name) {
                return Some((index, format!("Duplicate capture: {name}")));
            }
            if !entry.used.contains(name) {
                return Some((index, format!("Unused capture: {name}")));
            }
        }
        let mut names: Vec<&(&str, String)> = entry.query.iter().collect();
        names.sort_by(|a, b| cmp_utf16(a.0, b.0));
        if let Some((name, _)) = names.into_iter().find(|(name, kind)| !is_name(name) || captures.contains(name) || !is_query_type(kind)) {
            return Some((index, format!("Invalid query declaration: {name}")));
        }
        let shape = segments.iter().map(|part| if capture_name(part).is_some() { "{}" } else { part }).collect::<Vec<_>>().join("/");
        if !shapes.insert(shape) {
            return Some((index, "Duplicate link pattern shape".into()));
        }
    }
    None
}

/// The value type each capture and query name binds (`int` reads as `number`).
fn link_types(entry: Option<&Entry<'_>>) -> BTreeMap<String, String> {
    let mut types = BTreeMap::new();
    let Some(entry) = entry else { return types };
    for segment in entry.path.split('/') {
        if let Some(name) = segment.strip_prefix('{').and_then(|s| s.strip_suffix('}')) {
            types.insert(name.to_owned(), "string".to_owned());
        }
    }
    for (name, kind) in &entry.query {
        let kind = kind.strip_suffix('?').unwrap_or(kind);
        types.insert((*name).to_owned(), if kind == "int" { "number" } else { kind }.to_owned());
    }
    types
}

fn route_type_error(target: &Raw, stack: Option<&Raw>, types: &BTreeMap<String, String>) -> Option<String> {
    let screen = js_string(target.get("screen"));
    let declared =
        stack.and_then(|s| s.get("routes")).and_then(|r| r.get(&screen)).and_then(|r| r.get("params")).and_then(Value::as_object);
    for (name, value) in target.get("params").and_then(Value::as_object).into_iter().flatten() {
        let Some(binding) = value.get("link").and_then(Value::as_str) else { continue };
        let same = match (types.get(binding), declared.and_then(|d| d.get(name))) {
            (None, None) => true,
            (Some(kind), Some(Value::String(declared))) => kind == declared,
            _ => false,
        };
        if !same {
            return Some(format!("Wrong type for route param {}", stringify(&Value::String(name.clone()))));
        }
    }
    None
}

fn type_of(value: &Value) -> &'static str {
    match value {
        Value::String(_) => "string",
        Value::Number(_) => "number",
        Value::Bool(_) => "boolean",
        _ => "object",
    }
}

fn action_error(action: &Raw, types: &BTreeMap<String, String>, spec: &Value, ctx: &Ctx<'_>) -> Option<String> {
    if form_bindings(action, &mut |name| !types.contains_key(name)) {
        return Some("Unknown link binding".into());
    }
    let kind = action.get("type").and_then(Value::as_str);
    let written = action.get("value").and_then(|v| v.get("link")).and_then(Value::as_str);
    let key = js_string(action.get("key"));
    let state_value = spec.get("state").and_then(Value::as_object).and_then(|s| s.get(&key));
    if kind == Some("setState")
        && let (Some(written), Some(state_value)) = (written, state_value)
        && types.get(written).map(String::as_str) != Some(type_of(state_value))
    {
        return Some("Wrong type for link state value".into());
    }
    let stack = ctx
        .nodes
        .iter()
        .find(|n| n.value.get("type").and_then(Value::as_str) == Some("stack") && strict_equal(n.value.get("id"), action.get("stack")))
        .map(|n| n.value);
    let empty = Map::new();
    match action.get("path") {
        Some(Value::Array(targets)) if kind == Some("setStack") => {
            targets.iter().find_map(|t| route_type_error(t.as_object().unwrap_or(&empty), stack, types))
        }
        _ => route_type_error(action, stack, types),
    }
}

/// `bindings` over an object given as a map (an action), with the same rules as a value.
fn form_bindings<'a>(form: &'a Raw, found: &mut dyn FnMut(&'a str) -> bool) -> bool {
    if form.len() == 1 && form.contains_key("value") {
        return false;
    }
    if form.len() == 1
        && let Some(Value::String(link)) = form.get("link")
    {
        return found(link);
    }
    form.iter().any(|(key, child)| {
        if BINDING_MAPS.contains(&key.as_str()) {
            child.as_object().is_some_and(|m| m.values().any(|v| bindings(v, found)))
        } else if key == "payload" || (key == "value" && !truthy(child.as_object().and_then(|c| c.get("link")))) {
            false
        } else {
            bindings(child, found)
        }
    })
}

/// The link entry an action belongs to: `links[i].actions[...]`.
fn entry_index(path: &str) -> Option<usize> {
    let rest = path.strip_prefix("links[")?;
    let end = rest.find(']')?;
    let digits = &rest[..end];
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) || !rest[end..].starts_with("].actions[") {
        return None;
    }
    digits.parse().ok()
}

/// `prototypeInboundLinksError`: the link table, its capability, then every action's bindings.
pub(crate) fn inbound_links_error(spec: &Value, ctx: &Ctx<'_>) -> Failure {
    let links = spec.get("links");
    let entries: Vec<Entry<'_>> = links.and_then(Value::as_array).map(|a| a.iter().map(entry).collect()).unwrap_or_default();
    if let Some((index, message)) = link_table_error(&entries) {
        return Some(fail(format!("links[{index}]"), message));
    }
    if links.is_some() && !declared_capabilities(spec.get("requires")).contains(&"prototype_links_v1") {
        return Some(fail("requires", "links requires prototype_links_v1"));
    }
    for Located { value, path } in &ctx.actions {
        let types = link_types(entry_index(path).and_then(|i| entries.get(i)));
        if let Some(message) = action_error(value, &types, spec, ctx) {
            return Some(fail(path, message));
        }
    }
    None
}

/// `prototypeDeclaredCapabilities`: the explicit capabilities of either root `requires` form.
pub(crate) fn declared_capabilities(requires: Option<&Value>) -> Vec<&str> {
    let values = match requires {
        Some(Value::Array(items)) => Some(items),
        Some(Value::Object(r)) => r.get("capabilities").and_then(Value::as_array),
        _ => None,
    };
    values.map(|v| v.iter().filter_map(Value::as_str).collect()).unwrap_or_default()
}

fn is_literal(object: &Raw) -> bool {
    object.len() == 1 && object.contains_key("value")
}

/// The first `{match}` binding outside a `linkify.onTap` list, as a path. Keys are visited in
/// UTF-16 order and stack screens are named in brackets.
fn stray_match(value: &Value, path: &str) -> Option<String> {
    match value {
        Value::Array(items) => items.iter().enumerate().find_map(|(i, item)| stray_match(item, &format!("{path}[{i}]"))),
        Value::Object(object) => {
            if is_literal(object) {
                return None;
            }
            if object.len() == 1 && object.get("match").is_some_and(Value::is_string) {
                return Some(format!("{path}.match"));
            }
            sorted_keys(object).into_iter().find_map(|key| {
                if key == "screens"
                    && let Some(screens) = object.get("screens").and_then(Value::as_object)
                {
                    return sorted_keys(screens).into_iter().find_map(|name| {
                        stray_match(&screens[name], &format!("{path}.screens[{}]", stringify(&Value::String(name.clone()))))
                    });
                }
                if matches!(key.as_str(), "linkify" | "payload" | "repeat") {
                    return None;
                }
                stray_match(&object[key], &format!("{path}.{key}"))
            })
        }
        _ => None,
    }
}

fn sorted_keys(object: &Raw) -> Vec<&String> {
    let mut keys: Vec<&String> = object.keys().collect();
    keys.sort_by(|a, b| cmp_utf16(a, b));
    keys
}

/// `prototypeLinkifyError`: `linkify` with `spans`, then a stray `{match}` anywhere in the tree.
pub(crate) fn linkify_error(spec: &Value) -> Failure {
    let root = spec.get("root")?;
    for (node, path) in crate::semantic::walk_nodes(spec) {
        if node.get("type").is_some_and(Value::is_string) && node.get("linkify").is_some_and(Value::is_object) && node.contains_key("spans")
        {
            return Some(fail(format!("{path}.linkify"), "linkify applies to text, not spans"));
        }
    }
    stray_match(root, "root").map(|path| fail(path, "{match} is only available inside linkify.onTap"))
}
