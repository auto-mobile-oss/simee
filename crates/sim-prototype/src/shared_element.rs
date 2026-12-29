//! Shared elements, checked after the route rules: zoom sources first, then each `sharedKey` or
//! `shared` node in contract pre-order (usage, literal keys, repeat key templates, glass groups,
//! then the pair rules), then every visibility pair's size. Ported from AutoMobile's
//! `prototypeSharedElement.ts`, `prototypeStackTransitions.ts` (`prototypeZoomError`,
//! `prototypeZoomSources`) and `prototypeGlass.ts` (`prototypeGlassSharedGroup`).

use crate::repeat::project;
use crate::routes::{js_string, strict_eq};
use crate::template::{Binding, Segment, render_scalar, segments};
use crate::validate::{Ctx, Failure, Located, ValidationError, fail};
use serde_json::{Map, Value};
use std::collections::{BTreeSet, HashMap};

type Raw = Map<String, Value>;

fn record(value: Option<&Value>) -> Option<&Raw> {
    value.and_then(Value::as_object)
}

fn text<'v>(map: &'v Raw, key: &str) -> Option<&'v str> {
    map.get(key).and_then(Value::as_str)
}

fn inside_or_at(path: &str, ancestor: &str) -> bool {
    path == ancestor || path.strip_prefix(ancestor).is_some_and(|rest| rest.starts_with('.'))
}

/// `shared.key ?? sharedKey`.
fn shared_key(node: &Raw) -> Option<&Value> {
    record(node.get("shared")).and_then(|s| s.get("key")).filter(|k| !k.is_null()).or_else(|| node.get("sharedKey"))
}

/// `/^[A-Za-z_][A-Za-z0-9_-]{0,63}$/`.
fn shared_key_text(key: &str) -> bool {
    let mut chars = key.chars();
    key.len() <= 64
        && chars.next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// `value.transition ?? fallback`.
fn transition<'v>(action: &'v Raw, fallback: Option<&'v Value>) -> Option<&'v Value> {
    action.get("transition").filter(|t| !t.is_null()).or(fallback)
}

fn is_zoom_action(action: &Raw, stack_transition: Option<&Value>) -> bool {
    matches!(js_string(action.get("type")).as_str(), "push" | "replace")
        && transition(action, stack_transition).and_then(Value::as_str) == Some("zoom")
}

/// The last stack with this id, as a `Map` keyed by id keeps it.
fn stack_with<'n, 'a>(nodes: &'n [Located<'a>], id: Option<&Value>) -> Option<&'n Located<'a>> {
    nodes.iter().rev().find(|n| n.value.get("type").and_then(Value::as_str) == Some("stack") && strict_eq(n.value.get("id"), id))
}

/// `prototypeZoomError`: a zoom needs a source naming exactly one shared node inside the stack.
fn zoom_error(nodes: &[Located<'_>], actions: &[Located<'_>]) -> Failure {
    for Located { value, path } in actions {
        let stack = stack_with(nodes, value.get("stack"));
        if !is_zoom_action(value, stack.and_then(|s| s.value.get("transition"))) {
            continue;
        }
        let at = format!("{path}.source");
        let Some(source) = text(value, "source").filter(|s| !s.contains('{')) else {
            return Some(fail(at, "zoom requires source to resolve to exactly one sharedKey node"));
        };
        let sources: Vec<&Located<'_>> = nodes.iter().filter(|n| shared_key(n.value).and_then(Value::as_str) == Some(source)).collect();
        if sources.len() != 1 {
            return Some(fail(at, "zoom requires source to resolve to exactly one sharedKey node"));
        }
        let screens = format!("{}.screens[", stack.map_or("undefined", |s| s.path.as_str()));
        if !sources[0].path.starts_with(&screens) {
            return Some(fail(at, "zoom source must be inside the target stack's screens"));
        }
    }
    None
}

/// `prototypeZoomSources`: the source keys of zoom navigations.
fn zoom_sources(nodes: &[Located<'_>], actions: &[Located<'_>]) -> BTreeSet<String> {
    actions
        .iter()
        .filter(|a| is_zoom_action(a.value, stack_with(nodes, a.value.get("stack")).and_then(|s| s.value.get("transition"))))
        .filter_map(|a| text(a.value, "source").map(str::to_owned))
        .collect()
}

/// `prototypeGlassSharedGroup`: a glass `shared` node's nearest `ios.glassGroup` ancestor.
fn glass_group<'n>(node: &Raw, path: &str, nodes: &'n [Located<'_>]) -> Option<&'n str> {
    let glass = record(node.get("style")).and_then(|s| text(s, "surface")) == Some("glass");
    if record(node.get("shared")).is_none() || !glass {
        return None;
    }
    nodes
        .iter()
        .rev()
        .find(|a| {
            path.strip_prefix(a.path.as_str()).is_some_and(|rest| rest.starts_with('.'))
                && record(a.value.get("ios")).is_some_and(|ios| ios.contains_key("glassGroup"))
        })
        .map(|a| a.path.as_str())
}

/// The innermost repeat template holding the node, the node itself included.
fn repeat_parent<'n, 'a>(nodes: &'n [Located<'a>], path: &str) -> Option<&'n Located<'a>> {
    nodes.iter().rev().find(|n| n.value.contains_key("repeat") && inside_or_at(path, &n.path))
}

#[derive(Clone)]
struct Occurrence {
    path: String,
    at: String,
    boundary: String,
    kind: Value,
    templated: bool,
    repeat_path: Option<String>,
}

/// Visibility pairs by key in first-use order, and the glass groups each key is used in.
#[derive(Default)]
struct Pairs {
    pairs: Vec<(String, Vec<Occurrence>)>,
    glass: HashMap<String, BTreeSet<String>>,
}

impl Pairs {
    fn has(&self, key: &str) -> bool {
        self.pairs.iter().any(|(k, _)| k == key)
    }
}

/// `prototypeSharedElementError`.
pub(crate) fn shared_element_error(spec: &Value, ctx: &Ctx<'_>) -> Failure {
    let nodes = &ctx.nodes;
    if let Some(error) = zoom_error(nodes, &ctx.actions) {
        return Some(error);
    }
    let sources = zoom_sources(nodes, &ctx.actions);
    let mut pairs = Pairs::default();
    for located in nodes {
        if let Some(error) = add_shared_node(located, nodes, spec.get("data"), &sources, &mut pairs) {
            return Some(error);
        }
    }
    pairs.pairs.iter().find_map(|(key, entries)| {
        (entries.len() != 2 && !entries[0].templated)
            .then(|| fail(&entries[0].at, format!("sharedKey \"{key}\" must be used by exactly two nodes")))
    })
}

fn add_shared_node(
    located: &Located<'_>,
    nodes: &[Located<'_>],
    data: Option<&Value>,
    sources: &BTreeSet<String>,
    pairs: &mut Pairs,
) -> Failure {
    let Located { value: node, path } = located;
    let shared = record(node.get("shared"));
    if shared.is_none() && !node.contains_key("sharedKey") {
        return None;
    }
    let at = format!("{path}.{}", if shared.is_some() { "shared.key" } else { "sharedKey" });
    let group = glass_group(node, path, nodes);
    let source = group.is_some() || sources.contains(&js_string(shared_key(node)));
    if shared.is_some() && node.contains_key("sharedKey") {
        return Some(fail(format!("{path}.shared"), "shared and sharedKey cannot both be set"));
    }
    if !node.contains_key("visibleWhen") && !source {
        return Some(fail(&at, "sharedKey requires visibleWhen on the same node"));
    }
    let keys = match shared_keys(located, nodes, data, group.is_some(), &at) {
        Ok(keys) => keys,
        Err(error) => return Some(error),
    };
    if let Some(error) = glass_keys_error(&keys, group, &at, pairs) {
        return Some(error);
    }
    if source {
        return None;
    }
    let parent = repeat_parent(nodes, path);
    let entry = Occurrence {
        path: path.clone(),
        at: at.clone(),
        boundary: boundary(nodes, path),
        kind: shared.and_then(|s| s.get("as")).filter(|k| !k.is_null()).cloned().unwrap_or_else(|| Value::String("bounds".into())),
        templated: js_string(shared.and_then(|s| s.get("key"))).contains('{'),
        repeat_path: parent.filter(|p| p.path != *path).map(|p| p.path.clone()),
    };
    for key in keys {
        let index = pairs.pairs.iter().position(|(k, _)| *k == key).unwrap_or_else(|| {
            pairs.pairs.push((key.clone(), Vec::new()));
            pairs.pairs.len() - 1
        });
        if let Some(error) = pair_error(&key, &entry, &pairs.pairs[index].1, pairs.pairs.len()) {
            return Some(error);
        }
        pairs.pairs[index].1.push(entry.clone());
    }
    None
}

fn shared_keys(
    located: &Located<'_>,
    nodes: &[Located<'_>],
    data: Option<&Value>,
    glass: bool,
    at: &str,
) -> Result<Vec<String>, ValidationError> {
    let Located { value: node, path } = located;
    let shared = record(node.get("shared"));
    let Some(key) = shared_key(node).and_then(Value::as_str) else {
        return Ok(Vec::new());
    };
    let parent = repeat_parent(nodes, path);
    if shared.is_none() && parent.is_some() {
        return Err(fail(at, "sharedKey is not allowed inside repeat templates"));
    }
    if !key.contains('{') {
        if shared.is_some() && !shared_key_text(key) {
            return Err(fail(at, "Invalid shared key value"));
        }
        let in_repeat = parent.is_some_and(|p| glass || p.path != *path);
        return if in_repeat { Err(fail(at, "shared key inside repeat requires a key template")) } else { Ok(vec![key.to_owned()]) };
    }
    let repeat = parent.and_then(|p| record(p.value.get("repeat")));
    let own = parent.is_some_and(|p| p.path == *path);
    let Some(repeat) = repeat.filter(|r| (glass || !own) && r.get("key").is_some_and(Value::is_string)) else {
        return Err(fail(at, "shared key template requires repeat.key"));
    };
    template_keys(key, repeat, at, data)
}

fn template_keys(key: &str, repeat: &Raw, at: &str, data: Option<&Value>) -> Result<Vec<String>, ValidationError> {
    let binding = Binding { alias: js_string(repeat.get("as")), index: true, outer_alias: None };
    let parts = segments(key, &binding);
    let repeat_key = text(repeat, "key").unwrap_or_default();
    let has_field = parts.iter().any(|s| matches!(s, Segment::Field(_)));
    let only_key = parts.iter().all(|s| match s {
        Segment::Index => false,
        Segment::Field(name) => name == repeat_key,
        Segment::Literal(c) => *c != '{' && *c != '}',
    });
    if !has_field || !only_key {
        return Err(fail(at, "shared key template must reference only repeat.key"));
    }
    let items: Vec<Raw> = match record(repeat.get("items")).and_then(|s| text(s, "path")) {
        Some(pointer) => data
            .and_then(|d| crate::pointer::resolve_pointer(d, pointer))
            .and_then(Value::as_array)
            .map(|rows| rows.iter().filter_map(Value::as_object).map(project).collect())
            .unwrap_or_default(),
        None => repeat
            .get("items")
            .and_then(Value::as_array)
            .map(|rows| rows.iter().map(|row| row.as_object().cloned().unwrap_or_default()).collect())
            .unwrap_or_default(),
    };
    let keys: Vec<String> = items
        .iter()
        .enumerate()
        .map(|(index, values)| {
            parts
                .iter()
                .map(|segment| match segment {
                    Segment::Literal(c) => c.to_string(),
                    Segment::Index => index.to_string(),
                    Segment::Field(name) => values.get(name).map_or_else(|| format!("{{{}.{name}}}", binding.alias), render_scalar),
                })
                .collect()
        })
        .collect();
    if keys.iter().any(|k| !shared_key_text(k)) {
        return Err(fail(at, "Invalid resolved shared key value"));
    }
    if keys.iter().collect::<BTreeSet<_>>().len() != keys.len() {
        return Err(fail(at, "shared key resolves to multiple nodes on the same side"));
    }
    Ok(keys)
}

fn glass_keys_error(keys: &[String], group: Option<&str>, at: &str, pairs: &mut Pairs) -> Failure {
    for key in keys {
        let scoped = pairs.glass.contains_key(key);
        if (group.is_some() && pairs.has(key)) || (group.is_none() && scoped) {
            return Some(fail(at, format!("glass shared key \"{key}\" cannot also be used by a visibility pair")));
        }
        if let Some(group) = group {
            let groups = pairs.glass.entry(key.clone()).or_default();
            if !groups.insert(group.to_owned()) {
                return Some(fail(at, format!("shared key \"{key}\" must be unique within its glassGroup")));
            }
        }
    }
    None
}

/// The dialog, popover and bottom sheet paths around a node (the node included), joined.
fn boundary(nodes: &[Located<'_>], path: &str) -> String {
    nodes
        .iter()
        .filter(|n| {
            matches!(n.value.get("type").and_then(Value::as_str), Some("dialog" | "popover" | "bottomSheet")) && inside_or_at(path, &n.path)
        })
        .map(|n| n.path.as_str())
        .collect::<Vec<_>>()
        .join("/")
}

fn pair_error(key: &str, current: &Occurrence, prior: &[Occurrence], count: usize) -> Failure {
    let at = &current.at;
    if count > 16 {
        return Some(fail(at, "a spec allows at most 16 sharedKey values"));
    }
    if current.repeat_path.is_some() && prior.iter().any(|e| e.repeat_path == current.repeat_path) {
        return Some(fail(at, "shared key resolves to multiple nodes on the same side"));
    }
    if prior.len() == 2 {
        return Some(fail(at, format!("sharedKey \"{key}\" must be used by exactly two nodes")));
    }
    if prior.iter().any(|e| current.path.strip_prefix(e.path.as_str()).is_some_and(|rest| rest.starts_with('.'))) {
        return Some(fail(at, "sharedKey nodes cannot be nested in each other"));
    }
    if prior.iter().any(|e| e.boundary != current.boundary) {
        return Some(fail(at, "shared pair cannot cross a dialog or bottomSheet boundary"));
    }
    if prior.iter().any(|e| !strict_eq(Some(&e.kind), Some(&current.kind))) {
        return Some(fail(at, "shared pair must use the same as value"));
    }
    None
}
