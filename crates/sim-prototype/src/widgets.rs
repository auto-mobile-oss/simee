//! Widget checks over the walked nodes: bar scroll targets, lazy list nesting and options, scroll
//! linked motion, `shimmer`, attention loops, keyframe triggers, charts and tooltip anchors,
//! ported from AutoMobile's `prototypeBarScroll.ts`, `prototypeLazyList.ts`,
//! `prototypeScrollMotion.ts`, `prototypeLoadingStates.ts`, `prototypeLoops.ts`,
//! `prototypeKeyframes.ts`, `prototypeChart.ts` and `prototypeTooltip.ts`. `errors` runs them
//! with the strings and links checks in AutoMobile's relative order.
//!
//! Ancestors are found by looking up each path prefix rather than scanning every node, so a wide
//! tree costs its node count times its depth, never its node count squared.

use crate::json::stringify;
use crate::pointer::resolve_pointer;
use crate::validate::{Ctx, Failure, Located, fail};
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};

type Raw = Map<String, Value>;

/// The group's checks in AutoMobile's order: inbound links (after the walk), bar scroll and lazy
/// lists (layout), scroll motion, then strings, shimmer, loops, keyframes, charts, linkify and
/// tooltips (behavior).
pub(crate) fn errors(spec: &Value, ctx: &Ctx<'_>) -> Failure {
    let nodes = &ctx.nodes;
    crate::links::inbound_links_error(spec, ctx)
        .or_else(|| bar_scroll_error(nodes))
        .or_else(|| lazy_list_error(nodes))
        .or_else(|| scroll_motion_error(spec, nodes, ctx.limits.count("MAX_PROTOTYPE_SCROLL_BINDINGS")))
        .or_else(|| crate::strings::strings_error(spec, nodes))
        .or_else(|| shimmer_error(nodes))
        .or_else(|| loops_error(nodes))
        .or_else(|| keyframes_error(spec, nodes))
        .or_else(|| chart_error(nodes, spec.get("data")))
        .or_else(|| crate::links::linkify_error(spec))
        .or_else(|| tooltip_error(nodes, spec.get("data")))
}

fn type_of(node: &Raw) -> Option<&str> {
    node.get("type").and_then(Value::as_str)
}

/// Nodes by path, for ancestor lookups.
fn by_path<'n>(nodes: &'n [Located<'_>]) -> HashMap<&'n str, Vec<&'n Raw>> {
    let mut map: HashMap<&str, Vec<&Raw>> = HashMap::new();
    for Located { value, path } in nodes {
        map.entry(path.as_str()).or_default().push(value);
    }
    map
}

/// Every path `p` such that `path` starts with `p` followed by `separator`, outermost first.
fn prefixes<'p>(path: &'p str, separator: &'p str) -> impl Iterator<Item = &'p str> + 'p {
    path.match_indices(separator).map(move |(i, _)| &path[..i])
}

/// The ancestors `path` starts within (`<ancestor>.` is a prefix), outermost first.
fn ancestors<'n>(path: &str, index: &HashMap<&str, Vec<&'n Raw>>) -> Vec<&'n Raw> {
    prefixes(path, ".").filter_map(|p| index.get(p)).flatten().copied().collect()
}

/// Stack screens scope their scroll ids: the innermost `<stack>.screens["name"]` a path is in.
struct Screens(HashSet<String>);

impl Screens {
    fn scope<'p>(&self, path: &'p str) -> &'p str {
        if self.0.contains(path) {
            return path;
        }
        let mut cuts: Vec<usize> = path.match_indices('.').map(|(i, _)| i).collect();
        cuts.reverse();
        cuts.into_iter().map(|i| &path[..i]).find(|p| self.0.contains(*p)).unwrap_or("root")
    }
}

fn screen_name_path(path: &str, name: &str) -> String {
    format!("{path}.screens[{}]", stringify(&Value::String(name.to_owned())))
}

const BARS: [&str; 3] = ["topAppBar", "bottomNav", "tabBar"];

/// `prototypeBarScrollError`: a bar that scrolls names exactly one scroll id in its screen.
pub(crate) fn bar_scroll_error(nodes: &[Located<'_>]) -> Failure {
    let mut scopes = HashSet::from(["root".to_owned()]);
    for Located { value, path } in nodes {
        for name in value.get("screens").and_then(Value::as_object).into_iter().flat_map(Map::keys) {
            scopes.insert(screen_name_path(path, name));
        }
    }
    let screens = Screens(scopes);
    let mut scrolls: HashMap<(&str, &str), usize> = HashMap::new();
    for Located { value, path } in nodes {
        if type_of(value) == Some("scroll")
            && let Some(id) = value.get("id").and_then(Value::as_str)
        {
            *scrolls.entry((screens.scope(path), id)).or_default() += 1;
        }
    }
    for Located { value, path } in nodes {
        if !type_of(value).is_some_and(|t| BARS.contains(&t)) {
            continue;
        }
        let on_scroll = value.get("onScroll");
        let active = on_scroll.is_some() && !matches!(on_scroll.and_then(Value::as_str), Some("pinned" | "none"));
        let scroll = value.get("scroll");
        if scroll.is_none() && !active {
            continue;
        }
        let targets = scroll.and_then(Value::as_str).map_or(0, |id| scrolls.get(&(screens.scope(path), id)).copied().unwrap_or(0));
        if targets != 1 {
            return Some(fail(format!("{path}.scroll"), "Expected one scroll id in the same screen"));
        }
    }
    None
}

/// `axis ?? "vertical"`; `None` for a non-string axis, which equals nothing.
fn axis(node: &Raw) -> Option<&str> {
    match node.get("axis") {
        None | Some(Value::Null) => Some("vertical"),
        Some(value) => value.as_str(),
    }
}

fn same_axis(a: &Raw, b: &Raw) -> bool {
    matches!((axis(a), axis(b)), (Some(x), Some(y)) if x == y)
}

/// `prototypeLazyListError`: where a list or scroll may sit, and a list's end trigger options.
pub(crate) fn lazy_list_error(nodes: &[Located<'_>]) -> Failure {
    let containers: Vec<Located<'_>> = nodes
        .iter()
        .filter(|n| matches!(type_of(n.value), Some("list" | "scroll")) || n.value.contains_key("repeat"))
        .map(|n| Located { value: n.value, path: n.path.clone() })
        .collect();
    let index = by_path(&containers);
    for Located { value, path } in nodes {
        let kind = type_of(value);
        if !matches!(kind, Some("list" | "scroll")) {
            continue;
        }
        let ancestors = ancestors(path, &index);
        let error = if kind == Some("list") {
            list_nesting_error(value, path, &ancestors, &index).or_else(|| list_options_error(value, path))
        } else {
            ancestors
                .iter()
                .any(|a| type_of(a) == Some("list") && same_axis(a, value))
                .then(|| fail(path, "A scroll cannot sit inside a list on the same axis"))
        };
        if error.is_some() {
            return error;
        }
    }
    None
}

fn list_nesting_error(value: &Raw, path: &str, ancestors: &[&Raw], index: &HashMap<&str, Vec<&Raw>>) -> Failure {
    if ancestors.iter().any(|a| type_of(a) == Some("list")) {
        return Some(fail(path, "A list cannot sit inside another list"));
    }
    let in_template = prefixes(path, ".children[").filter_map(|p| index.get(p)).flatten().any(|a| a.contains_key("repeat"));
    if in_template {
        return Some(fail(path, "A list cannot sit inside a repeat template"));
    }
    if ancestors.iter().any(|a| type_of(a) == Some("scroll") && same_axis(a, value)) {
        return Some(fail(path, "A list cannot sit inside a scroll on the same axis"));
    }
    None
}

fn list_options_error(value: &Raw, path: &str) -> Failure {
    if value.contains_key("endThreshold") && !value.contains_key("onEndReached") {
        return Some(fail(format!("{path}.endThreshold"), "endThreshold needs onEndReached"));
    }
    let threshold = value.get("endThreshold").and_then(Value::as_f64).unwrap_or(3.0);
    let max_items = value.get("maxItems").and_then(Value::as_f64);
    if value.contains_key("onEndReached") && max_items.is_some_and(|m| m <= threshold) {
        return Some(fail(format!("{path}.maxItems"), "maxItems must be greater than endThreshold"));
    }
    None
}

/// The object items a data array holds (`PrototypeRepeatData.items(pointer).length`).
fn data_items(data: Option<&Value>, pointer: &str) -> usize {
    data.and_then(|d| resolve_pointer(d, pointer)).and_then(Value::as_array).map_or(0, |a| a.iter().filter(|i| i.is_object()).count())
}

/// The rows a repeat projects: a literal array's length or its data array's object items.
fn repeat_count(node: &Raw, data: Option<&Value>) -> Option<usize> {
    let items = node.get("repeat")?.as_object()?.get("items")?;
    match items {
        Value::Array(items) => Some(items.len()),
        Value::Object(source) => source.get("path").and_then(Value::as_str).map(|p| data_items(data, p)),
        _ => None,
    }
}

const SCROLL_OUTPUTS: [&str; 5] = ["alpha", "scale", "offsetY", "offsetX", "blur"];

/// `prototypeScrollMotionError`: the binding budget over repeat instances, `scrollLinked` ranges,
/// outputs and same-screen sources, and a `scrollTransition`'s scrolling ancestor.
pub(crate) fn scroll_motion_error(spec: &Value, nodes: &[Located<'_>], max_bindings: usize) -> Failure {
    let mut scopes = HashSet::new();
    for Located { value, path } in nodes {
        for (name, screen) in value.get("screens").and_then(Value::as_object).into_iter().flatten() {
            if screen.is_object() {
                scopes.insert(screen_name_path(path, name));
            }
        }
    }
    let screens = Screens(scopes);
    let index = by_path(nodes);
    let scroll_ids: HashSet<(&str, &str)> = nodes
        .iter()
        .filter(|n| type_of(n.value) == Some("scroll"))
        .filter_map(|n| Some((screens.scope(&n.path), n.value.get("id")?.as_str()?)))
        .collect();
    let data = spec.get("data");
    let mut count: usize = 0;
    for Located { value, path } in nodes {
        let linked = value.get("scrollLinked").and_then(Value::as_object);
        let transition = value.get("scrollTransition").and_then(Value::as_object);
        if linked.is_none() && transition.is_none() {
            continue;
        }
        let instances = prefixes(path, ".children[")
            .filter_map(|p| index.get(p))
            .flatten()
            .filter_map(|parent| repeat_count(parent, data))
            .fold(1usize, usize::saturating_mul);
        let bindings = usize::from(linked.is_some()) + usize::from(transition.is_some());
        count = count.saturating_add(bindings.saturating_mul(instances));
        if count > max_bindings {
            return Some(fail(path, "Scroll binding limit exceeded"));
        }
        let screen = screens.scope(path);
        if let Some(linked) = linked {
            let at = format!("{path}.scrollLinked");
            let range = linked.get("range").and_then(Value::as_array);
            let bounds = range.map(|r| (r.first().and_then(Value::as_f64), r.get(1).and_then(Value::as_f64)));
            if let Some((Some(low), Some(high))) = bounds
                && low >= high
            {
                return Some(fail(format!("{at}.range"), "Expected two increasing numbers"));
            }
            if !SCROLL_OUTPUTS.iter().any(|k| linked.contains_key(*k)) {
                return Some(fail(at, "Expected at least one scroll output"));
            }
            let source = linked.get("source").and_then(Value::as_str);
            if !source.is_some_and(|id| scroll_ids.contains(&(screen, id))) {
                return Some(fail(format!("{at}.source"), "Expected a scroll id in the same screen"));
            }
        }
        if transition.is_some() {
            let scrolling = prefixes(path, ".")
                .filter(|p| screens.scope(p) == screen)
                .filter_map(|p| index.get(p))
                .flatten()
                .any(|parent| matches!(type_of(parent), Some("scroll" | "pager" | "carousel")) || parent.contains_key("repeat"));
            if !scrolling {
                return Some(fail(format!("{path}.scrollTransition"), "Expected a scroll, pager, carousel or repeat ancestor"));
            }
        }
    }
    None
}

const SHIMMER_TYPES: [&str; 4] = ["box", "row", "column", "card"];

/// A node's `style` then each `styleWhen[i].style`, with their paths.
fn styles<'n>(node: &'n Raw, path: &str) -> Vec<(Option<&'n Value>, String)> {
    let mut styles = vec![(node.get("style"), format!("{path}.style"))];
    if let Some(Value::Array(entries)) = node.get("styleWhen") {
        styles.extend(
            entries.iter().enumerate().map(|(i, e)| (e.as_object().and_then(|e| e.get("style")), format!("{path}.styleWhen[{i}].style"))),
        );
    }
    styles
}

/// `prototypeLoadingStatesError`: `shimmer` sweeps a container's background.
pub(crate) fn shimmer_error(nodes: &[Located<'_>]) -> Failure {
    for Located { value, path } in nodes {
        if type_of(value).is_some_and(|t| SHIMMER_TYPES.contains(&t)) {
            continue;
        }
        if let Some((_, at)) =
            styles(value, path).into_iter().find(|(s, _)| s.and_then(Value::as_object).is_some_and(|s| s.contains_key("shimmer")))
        {
            return Some(fail(format!("{at}.shimmer"), "shimmer applies only to box, row, column and card"));
        }
    }
    None
}

/// `prototypeLoopsError`: a pulse or spin loop owns its node's scale or rotation.
pub(crate) fn loops_error(nodes: &[Located<'_>]) -> Failure {
    for Located { value, path } in nodes {
        let effect = value.get("attentionLoop").and_then(Value::as_object).and_then(|l| l.get("effect")).and_then(Value::as_str);
        let field = match effect {
            Some("pulse") => "scale",
            Some("spin") => "rotation",
            _ => continue,
        };
        if styles(value, path).iter().any(|(s, _)| s.and_then(Value::as_object).is_some_and(|s| s.contains_key(field))) {
            return Some(fail(format!("{path}.attentionLoop"), format!("{} loop cannot set style.{field}", effect.unwrap_or_default())));
        }
    }
    None
}

/// `prototypeKeyframesError`: a keyframe trigger names a declared state key or resolving data.
pub(crate) fn keyframes_error(spec: &Value, nodes: &[Located<'_>]) -> Failure {
    let state = spec.get("state").and_then(Value::as_object);
    for Located { value, path } in nodes {
        let Some(trigger) = value.get("keyframes").and_then(|k| k.get("trigger")).and_then(Value::as_object) else { continue };
        if let Some(key) = trigger.get("key").and_then(Value::as_str)
            && !state.is_some_and(|s| s.contains_key(key))
        {
            return Some(fail(format!("{path}.keyframes.trigger.key"), "Unknown state key"));
        }
        if let Some(pointer) = trigger.get("data").and_then(Value::as_str)
            && spec.get("data").and_then(|d| resolve_pointer(d, pointer)).is_none()
        {
            return Some(fail(format!("{path}.keyframes.trigger.data"), "Data pointer does not resolve"));
        }
    }
    None
}

fn ring_error(node: &Raw, path: &str) -> Failure {
    if node.get("variant").and_then(Value::as_str) != Some("ring") {
        return None;
    }
    if node.get("series").and_then(Value::as_array).is_some_and(|s| s.len() != 1) {
        return Some(fail(format!("{path}.series"), "A ring chart takes exactly one series"));
    }
    match node.get("goal").and_then(Value::as_f64) {
        None => Some(fail(format!("{path}.goal"), "A ring chart needs a goal")),
        Some(goal) if goal <= 0.0 => Some(fail(format!("{path}.goal"), "A ring chart goal must be positive")),
        Some(_) => None,
    }
}

fn range_error(node: &Raw, path: &str) -> Failure {
    let range = node.get("yRange").and_then(Value::as_object)?;
    let (min, max) = (range.get("min").and_then(Value::as_f64)?, range.get("max").and_then(Value::as_f64)?);
    (max <= min).then(|| fail(format!("{path}.yRange.max"), "Chart yRange max must be above min"))
}

/// A series with a literal path resolves to an array of objects with a numeric `y`; a
/// repeat-bound path (`{`) is bound per row.
fn series_error(series: Option<&Raw>, path: &str, data: Option<&Value>) -> Failure {
    let pointer = series.and_then(|s| s.get("path")).and_then(Value::as_str).filter(|p| !p.contains('{'))?;
    let Some(points) = data.and_then(|d| resolve_pointer(d, pointer)).and_then(Value::as_array) else {
        return Some(fail(format!("{path}.path"), "Chart series path does not resolve to an array"));
    };
    let y = series.and_then(|s| s.get("y")).and_then(Value::as_str);
    for (index, point) in points.iter().enumerate() {
        let Some(point) = point.as_object() else {
            return Some(fail(format!("{path}.path"), format!("Chart series point {index} is not an object")));
        };
        if !y.and_then(|y| point.get(y)).is_some_and(Value::is_number) {
            return Some(fail(format!("{path}.y"), format!("Chart series point {index} y is not a number")));
        }
    }
    None
}

/// `prototypeChartError`: ring series and goal, the y range, then each series' points.
pub(crate) fn chart_error(nodes: &[Located<'_>], data: Option<&Value>) -> Failure {
    for Located { value, path } in nodes {
        if type_of(value) != Some("chart") {
            continue;
        }
        if let Some(error) = ring_error(value, path).or_else(|| range_error(value, path)) {
            return Some(error);
        }
        for (index, entry) in value.get("series").and_then(Value::as_array).into_iter().flatten().enumerate() {
            if let Some(error) = series_error(entry.as_object(), &format!("{path}.series[{index}]"), data) {
                return Some(error);
            }
        }
    }
    None
}

/// `prototypeTooltipError`: an `anchorTo` names exactly one other node, counting a repeat
/// template's ids once per row of its outermost repeat.
pub(crate) fn tooltip_error(nodes: &[Located<'_>], data: Option<&Value>) -> Failure {
    let tooltips: Vec<&Located<'_>> =
        nodes.iter().filter(|n| type_of(n.value) == Some("tooltip") && n.value.get("anchorTo").is_some_and(Value::is_string)).collect();
    if tooltips.is_empty() {
        return None;
    }
    let mut repeats: HashMap<&str, usize> = HashMap::new();
    for Located { value, path } in nodes {
        if value.get("repeat").is_some_and(Value::is_object) {
            repeats.entry(path.as_str()).or_insert_with(|| repeat_count(value, data).unwrap_or(0));
        }
    }
    let mut ids: HashMap<&str, usize> = HashMap::new();
    for Located { value, path } in nodes {
        let Some(id) = value.get("id").and_then(Value::as_str) else { continue };
        let count = prefixes(path, ".children[").find_map(|p| repeats.get(p)).copied().unwrap_or(1);
        let total = ids.entry(id).or_default();
        *total = total.saturating_add(count);
    }
    for Located { value, path } in tooltips {
        let Some(anchor) = value.get("anchorTo").and_then(Value::as_str) else { continue };
        let count = ids.get(anchor).copied().unwrap_or(0);
        if count != 1 || value.get("id").and_then(Value::as_str) == Some(anchor) {
            let kind = if count > 1 { "Duplicate" } else { "Unknown" };
            return Some(fail(format!("{path}.anchorTo"), format!("{kind} anchorTo id {}", stringify(&Value::String(anchor.to_owned())))));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Far more nodes than the contract allows, nested and side by side: each check finishes in
    /// time linear in the nodes (times their depth), so a hostile tree cannot stall validation.
    #[test]
    fn wide_and_deep_node_lists_stay_linear() {
        let kinds = ["scroll", "list", "topAppBar", "tooltip", "chart", "column"];
        let values: Vec<Value> = (0..20_000)
            .map(|i| {
                json!({"type": kinds[i % kinds.len()], "id": format!("n{}", i % 7), "scroll": "n1", "anchorTo": "n2",
                    "repeat": {"items": {"path": "/rows"}}, "scrollLinked": {"source": "n0", "range": [0, 1], "alpha": [1, 0]}})
            })
            .collect();
        let mut nodes = Vec::new();
        let mut path = String::new();
        for (i, value) in values.iter().enumerate() {
            // Chains as deep as the contract allows (MAX_PROTOTYPE_DEPTH), side by side.
            if i % 24 == 0 {
                path = format!("root.children[{}]", i / 24);
            } else {
                path.push_str(if i % 2 == 0 { ".child" } else { ".children[0]" });
            }
            nodes.push(Located { value: value.as_object().expect("node"), path: path.clone() });
        }
        let data = json!({"rows": vec![json!({}); 3]});
        let started = std::time::Instant::now();
        assert!(bar_scroll_error(&nodes).is_some());
        assert!(lazy_list_error(&nodes).is_some());
        assert!(scroll_motion_error(&json!({"data": data}), &nodes, usize::MAX).is_none());
        assert!(tooltip_error(&nodes, Some(&data)).is_some());
        assert!(chart_error(&nodes, Some(&data)).is_none());
        assert!(started.elapsed() < std::time::Duration::from_secs(10), "took {:?}", started.elapsed());
    }
}
