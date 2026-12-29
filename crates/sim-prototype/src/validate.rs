//! The spec validator: a walk over the contract's rule tree that reports the first error, in
//! the order every host reports it, with a JSON path.

use crate::budget::ScreenBudget;
use crate::contract::{Contract, Limits, Rule, contract};
use crate::json::{cmp_utf16, json_cost, key_path, parse_strict, utf16_len};
use crate::pointer::is_data_pointer;
use serde_json::{Map, Value};
use std::collections::BTreeSet;

/// A validation failure: where (a JSON path, `$` for the document) and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidationError {
    pub path: String,
    pub message: String,
}

pub(crate) fn fail(path: impl Into<String>, message: impl Into<String>) -> ValidationError {
    ValidationError { path: path.into(), message: message.into() }
}

pub(crate) type Failure = Option<ValidationError>;

/// What the caller knows about the target runtime and the spec's use.
#[derive(Debug, Clone, Default)]
pub struct ValidationOptions {
    /// Capabilities the target renderer advertises; `None` skips the capability gates.
    pub supported_capabilities: Option<BTreeSet<String>>,
    /// The spec ships in a library: sensitive values may not reach a host sink.
    pub library: bool,
    /// Asset ids a share may name; `None` skips the check.
    pub share_asset_ids: Option<BTreeSet<String>>,
    /// The runtime advertises `prototype_large_budget_v1`: larger spec, data and list limits.
    pub large_budget: bool,
}

/// A node or action with the path it was found at.
pub(crate) struct Located<'a> {
    pub value: &'a Map<String, Value>,
    pub path: String,
}

pub(crate) struct Ctx<'a> {
    pub nodes: Vec<Located<'a>>,
    pub actions: Vec<Located<'a>>,
    budget: ScreenBudget,
    effects: usize,
    animated_effects: usize,
    keyframe_nodes: usize,
    video_nodes: usize,
    loops: usize,
    nesting: [usize; 3],
    pub limits: &'a Limits,
    pub contract: &'static Contract,
}

impl<'a> Ctx<'a> {
    fn new(limits: &'a Limits) -> Self {
        let contract = contract();
        Ctx {
            nodes: Vec::new(),
            actions: Vec::new(),
            budget: ScreenBudget::new(&contract.limits),
            effects: 0,
            animated_effects: 0,
            keyframe_nodes: 0,
            video_nodes: 0,
            loops: 0,
            nesting: [0; 3],
            limits,
            contract,
        }
    }
}

const NESTED: [(&str, &str, &str); 3] = [
    ("container", "MAX_PROTOTYPE_SELECTOR_DEPTH", "Selector depth limit exceeded"),
    ("condition", "MAX_PROTOTYPE_CONDITION_DEPTH", "Condition depth limit exceeded"),
    ("action", "MAX_PROTOTYPE_ACTION_DEPTH", "Action nesting limit exceeded"),
];

fn definition(rule: &Rule) -> Option<&'static Rule> {
    contract().definition(rule.name.as_deref().unwrap_or_default())
}

fn is_definition(rule: &Rule, name: &str) -> bool {
    contract().definition(name).is_some_and(|d| std::ptr::eq(d, rule))
}

fn visit_reference<'a>(value: &'a Value, rule: &Rule, path: &str, ctx: &mut Ctx<'a>, depth: usize) -> Failure {
    let name = rule.name.as_deref().unwrap_or_default();
    if name == "iconName" {
        let known = value.as_str().is_some_and(|s| icon_names().contains(s));
        if !known {
            return Some(fail(path, icon_name_error(value)));
        }
    }
    let Some(target) = definition(rule) else {
        return Some(fail(path, format!("Unknown contract reference {name}")));
    };
    if let Some(slot) = NESTED.iter().position(|(n, _, _)| *n == name) {
        let (_, limit, message) = NESTED[slot];
        ctx.nesting[slot] += 1;
        if ctx.nesting[slot] > ctx.contract.limits.count(limit) {
            return Some(fail(path, message));
        }
        let error = walk(value, target, path, ctx, depth);
        ctx.nesting[slot] -= 1;
        return error;
    }
    if name == "item" {
        let images = image_slot_uses(value.get("image"));
        if images > 0
            && let Some(overflow) = ctx.budget.charge(0, images)
        {
            return Some(fail(format!("{path}.image"), overflow.message()));
        }
    }
    if name == "node" {
        return visit_node(value, target, path, ctx, depth);
    }
    walk(value, target, path, ctx, depth)
}

fn visit_node<'a>(value: &'a Value, rule: &Rule, path: &str, ctx: &mut Ctx<'a>, depth: usize) -> Failure {
    let Some(node) = value.as_object() else {
        return Some(fail(path, "Expected object"));
    };
    if node.contains_key("onAppear") && path != "root" && !node.contains_key("visibleWhen") {
        return Some(fail(format!("{path}.onAppear"), "onAppear requires visibleWhen or the root"));
    }
    ctx.nodes.push(Located { value: node, path: path.to_owned() });
    if let Some(overflow) = ctx.budget.charge(1, 0) {
        return Some(fail(path, overflow.message()));
    }
    if depth + 1 > ctx.contract.limits.count("MAX_PROTOTYPE_DEPTH") {
        return Some(fail(path, "Tree depth limit exceeded"));
    }
    if let Some(error) = charge_node_budgets(node, path, ctx) {
        return Some(error);
    }
    walk(value, rule, path, ctx, depth + 1)
}

fn charge_node_budgets(node: &Map<String, Value>, path: &str, ctx: &mut Ctx<'_>) -> Failure {
    if let Some(overflow) = ctx.budget.charge(0, node_image_uses(node)) {
        return Some(fail(path, overflow.message()));
    }
    if node.contains_key("keyframes") {
        ctx.keyframe_nodes += 1;
        if ctx.keyframe_nodes > ctx.contract.limits.count("MAX_PROTOTYPE_KEYFRAME_NODES") {
            return Some(fail(format!("{path}.keyframes"), "Keyframe node limit exceeded"));
        }
    }
    if node.contains_key("attentionLoop") {
        ctx.loops += 1;
        if ctx.loops > ctx.contract.limits.count("MAX_PROTOTYPE_LOOPS") {
            return Some(fail(format!("{path}.attentionLoop"), "Loop node limit exceeded"));
        }
    }
    if node.get("type").and_then(Value::as_str) == Some("videoPlayer") {
        ctx.video_nodes += 1;
        if ctx.video_nodes > ctx.contract.limits.count("MAX_PROTOTYPE_VIDEO_NODES") {
            return Some(fail(path, "Video node limit exceeded"));
        }
    }
    let (total, animated) = effect_uses(node, ctx.contract);
    ctx.effects += total;
    ctx.animated_effects += animated;
    if ctx.effects > ctx.contract.limits.count("MAX_PROTOTYPE_EFFECTS") {
        return Some(fail(path, "Effect limit exceeded"));
    }
    if ctx.animated_effects > ctx.contract.limits.count("MAX_PROTOTYPE_ANIMATED_EFFECTS") {
        return Some(fail(path, "Animated effect limit exceeded"));
    }
    None
}

/// What one image slot costs against `MAX_PROTOTYPE_IMAGES`: an asset id costs 1, a `{light, dark}`
/// pair 2 when the modes name different assets, a data-bound slot nothing.
pub(crate) fn image_slot_uses(value: Option<&Value>) -> usize {
    match value {
        Some(Value::String(_)) => 1,
        Some(Value::Object(pair)) => {
            if pair.get("data").is_some_and(Value::is_string) {
                return 0;
            }
            match (pair.get("light").and_then(Value::as_str), pair.get("dark").and_then(Value::as_str)) {
                (Some(light), Some(dark)) if light != dark => 2,
                _ => 1,
            }
        }
        _ => 0,
    }
}

pub(crate) fn node_image_uses(node: &Map<String, Value>) -> usize {
    let slot = |key: &str| image_slot_uses(node.get(key).and_then(|v| v.get("asset")));
    match node.get("type").and_then(Value::as_str) {
        Some("image") => {
            let own = if node.contains_key("url") { 0 } else { image_slot_uses(node.get("asset")).max(1) };
            own + slot("placeholder") + slot("error")
        }
        Some("videoPlayer") => image_slot_uses(node.get("poster")),
        _ => 0,
    }
}

pub(crate) fn effect_uses(node: &Map<String, Value>, contract: &Contract) -> (usize, usize) {
    let max_per_list = contract
        .definition("style")
        .and_then(|style| style.fields.get("effects"))
        .and_then(|field| field.rule.max)
        .map_or(usize::MAX, |m| m as usize);
    let repeated_icon =
        node.get("type").and_then(Value::as_str) == Some("icon") && node.get("effect").and_then(|e| e.get("repeat")).is_some();
    let (mut total, mut animated) = (0, usize::from(repeated_icon));
    let mut styles = vec![node.get("style")];
    if let Some(Value::Array(entries)) = node.get("styleWhen") {
        styles.extend(entries.iter().map(|entry| entry.get("style")));
    }
    for style in styles.into_iter().flatten() {
        if let Some(Value::Array(effects)) = style.get("effects") {
            for effect in effects.iter().take(max_per_list) {
                total += 1;
                if effect.get("animate").is_some() {
                    animated += 1;
                }
            }
        }
    }
    (total, animated)
}

/// Every name an `iconName` slot accepts, sorted.
pub fn icon_names() -> &'static BTreeSet<String> {
    static NAMES: std::sync::OnceLock<BTreeSet<String>> = std::sync::OnceLock::new();
    NAMES.get_or_init(|| {
        contract()
            .definition("iconName")
            .map(|rule| rule.values.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect())
            .unwrap_or_default()
    })
}

/// Bounded substring suggestions cover removed compound names and common extra-letter typos.
fn icon_name_error(value: &Value) -> String {
    let query: String = value.as_str().map(|s| s.to_lowercase().chars().take(128).collect()).unwrap_or_default();
    let mut suggestions: Vec<&String> = if query.is_empty() {
        Vec::new()
    } else {
        icon_names().iter().filter(|name| query.contains(name.as_str()) || name.contains(&query)).collect()
    };
    let query_len = utf16_len(&query) as i64;
    suggestions.sort_by(|a, b| {
        let da = (utf16_len(a) as i64 - query_len).abs();
        let db = (utf16_len(b) as i64 - query_len).abs();
        da.cmp(&db).then_with(|| cmp_utf16(a, b))
    });
    suggestions.truncate(3);
    let hint = if suggestions.is_empty() {
        " Choose an allowed icon name.".to_owned()
    } else {
        let list: Vec<String> = suggestions.iter().map(|n| format!("{n:?}")).collect();
        format!(" Did you mean {}?", list.join(", "))
    };
    format!(
        "Invalid enum value: Unknown prototype icon name {}.{hint} Browse automobile:prototype/icons?query=<substring> for allowed names.",
        crate::json::stringify(value)
    )
}

fn visit_tagged<'a>(value: &'a Value, rule: &Rule, path: &str, ctx: &mut Ctx<'a>, depth: usize) -> Failure {
    let Some(data) = value.as_object() else {
        return Some(fail(path, "Expected object"));
    };
    let variant = data.get("type").and_then(Value::as_str).and_then(|t| rule.variants.get(t));
    let Some(variant) = variant else {
        return Some(fail(key_path(path, "type"), "Unknown or missing discriminator"));
    };
    if is_definition(rule, "action") {
        ctx.actions.push(Located { value: data, path: path.to_owned() });
    }
    walk(value, variant, path, ctx, depth)
}

/// Text's two content forms and its span count are pinned by the shared contract.
fn text_node_constraint(data: &Map<String, Value>, rule: &Rule, path: &str, limits: &Limits) -> Failure {
    let is_text = contract().definition("node").and_then(|node| node.variants.get("text")).is_some_and(|text| std::ptr::eq(text, rule));
    if !is_text {
        return None;
    }
    let text = data.contains_key("text");
    let spans = data.contains_key("spans");
    if text == spans {
        return Some(fail(
            key_path(path, if spans { "spans" } else { "text" }),
            if spans { "text and spans cannot both be set" } else { "text node needs text or spans" },
        ));
    }
    if let Some(Value::Array(items)) = data.get("spans")
        && items.len() > limits.count("MAX_PROTOTYPE_TEXT_SPANS")
    {
        return Some(fail(key_path(path, "spans"), "Text span limit exceeded"));
    }
    None
}

fn search_bar_constraint(data: &Map<String, Value>, path: &str) -> Failure {
    let search = data.get("type").and_then(Value::as_str) == Some("searchBar");
    (search && data.contains_key("child") && !data.contains_key("activeKey"))
        .then(|| fail(key_path(path, "child"), "Search bar child requires activeKey"))
}

/// `empty` tests a `/data` value; state key and `/platform` conditions have no emptiness.
fn empty_condition_constraint(data: &Map<String, Value>, path: &str) -> Failure {
    let conflict = data.contains_key("empty") && (data.contains_key("key") || data.contains_key("platform"));
    conflict
        .then(|| fail(if path.is_empty() { "empty".to_owned() } else { format!("{path}.empty") }, "empty applies only to data conditions"))
}

fn visit_object<'a>(value: &'a Value, rule: &Rule, path: &str, ctx: &mut Ctx<'a>, depth: usize) -> Failure {
    let Some(data) = value.as_object() else {
        return Some(fail(path, "Expected object"));
    };
    if let Some(error) = text_node_constraint(data, rule, path, &ctx.contract.limits) {
        return Some(error);
    }
    if let Some(error) = search_bar_constraint(data, path).or_else(|| empty_condition_constraint(data, path)) {
        return Some(error);
    }
    let mut keys: Vec<&str> = data.keys().map(String::as_str).collect();
    keys.extend(rule.fields.keys().map(String::as_str).filter(|k| !data.contains_key(*k)));
    keys.sort_by(|a, b| cmp_utf16(a, b));
    for key in keys {
        let child_path = key_path(path, key);
        let Some(field) = rule.fields.get(key) else {
            return Some(fail(child_path, "Unknown property"));
        };
        let Some(child) = data.get(key) else {
            if !field.optional {
                return Some(fail(child_path, "Required property"));
            }
            continue;
        };
        if let Some(error) = walk(child, &field.rule, &child_path, ctx, depth) {
            return Some(error);
        }
    }
    glass_object_error(data, rule, path)
        .or_else(|| crate::object_rules::object_error(data, rule, path))
        .or_else(|| object_constraint(data, rule, path))
}

const GLASS_NAMESPACE_FIELDS: [&str; 4] = ["glassGroup", "glassUnion", "glassTransition", "backgroundExtension"];
const GLASS_CONTAINERS: [&str; 7] = ["column", "row", "box", "flow", "grid", "list", "listItem"];

/// Glass rules that run after a style or node's fields and before its generic constraints.
fn glass_object_error(data: &Map<String, Value>, rule: &Rule, path: &str) -> Failure {
    if is_definition(rule, "style") && data.contains_key("glass") && data.get("surface").and_then(Value::as_str) != Some("glass") {
        let message = if path.contains(".styleWhen[") {
            "styleWhen glass requires surface: \"glass\" in the same style"
        } else {
            "glass requires surface: \"glass\""
        };
        return Some(fail(format!("{path}.glass"), message));
    }
    let ios = data.get("ios").and_then(Value::as_object);
    if (path == "window" || path == "theme")
        && let Some(key) = GLASS_NAMESPACE_FIELDS.iter().find(|k| ios.is_some_and(|ios| ios.contains_key(**k)))
    {
        return Some(fail(format!("{path}.ios.{key}"), format!("{key} is only valid on a node")));
    }
    let ios = ios?;
    let kind = data.get("type").and_then(Value::as_str).unwrap_or_default();
    if ios.contains_key("glassGroup") && !GLASS_CONTAINERS.contains(&kind) {
        return Some(fail(format!("{path}.ios.glassGroup"), "glassGroup requires a container node"));
    }
    let glass_surface = data.get("style").and_then(|s| s.get("surface")).and_then(Value::as_str) == Some("glass");
    for key in ["glassUnion", "glassTransition"] {
        if ios.contains_key(key) && !glass_surface {
            return Some(fail(format!("{path}.ios.{key}"), format!("{key} requires a glass surface")));
        }
    }
    (ios.contains_key("backgroundExtension") && kind != "image")
        .then(|| fail(format!("{path}.ios.backgroundExtension"), "backgroundExtension requires an image node"))
}

fn present(data: &Map<String, Value>, keys: &[String]) -> usize {
    keys.iter().filter(|k| data.contains_key(*k)).count()
}

fn object_constraint(data: &Map<String, Value>, rule: &Rule, path: &str) -> Failure {
    if !rule.at_most_one.is_empty() && present(data, &rule.at_most_one) > 1 {
        return Some(fail(key_path(path, &rule.at_most_one[0]), format!("At most one of {} is allowed", rule.at_most_one.join(", "))));
    }
    if rule.binding && data.contains_key("pager") == data.contains_key("stateKey") {
        return Some(fail(key_path(path, "pager"), "Exactly one of pager or stateKey is required"));
    }
    if !rule.exclusive.is_empty() && present(data, &rule.exclusive) != 1 {
        return Some(fail(key_path(path, &rule.exclusive[0]), "Exactly one container selector is required"));
    }
    if let Some(error) = form_constraint(data, rule, path) {
        return Some(error);
    }
    if rule.at_least_one && data.is_empty() {
        let message = if is_definition(rule, "semantics") {
            "Expected at least one semantics field"
        } else {
            "At least one selector field is required"
        };
        return Some(fail(path, message));
    }
    None
}

fn form_constraint(data: &Map<String, Value>, rule: &Rule, path: &str) -> Failure {
    if !rule.exactly_one.is_empty() && present(data, &rule.exactly_one) != 1 {
        let at = if rule.exactly_one_at_object { path.to_owned() } else { key_path(path, &rule.exactly_one[0]) };
        return Some(fail(at, format!("Exactly one of {} is required", rule.exactly_one.join(", "))));
    }
    dependent_constraint(data, rule, path)
}

/// Multi-trigger groups require one dependent unless the contract marks the group optional.
fn dependent_constraint(data: &Map<String, Value>, rule: &Rule, path: &str) -> Failure {
    let mut triggers: Vec<&String> = rule.dependents.keys().collect();
    triggers.sort_by(|a, b| cmp_utf16(a, b));
    for trigger in triggers {
        let dependents = &rule.dependents[trigger];
        let found: Vec<&String> = dependents.iter().filter(|k| data.contains_key(*k)).collect();
        let names: Vec<&str> = trigger.split('|').collect();
        if !names.iter().any(|k| data.contains_key(*k)) {
            if let Some(first) = found.first() {
                return Some(fail(key_path(path, first), format!("Requires {}", names.join(" or "))));
            }
        } else if names.len() > 1 && !rule.optional_dependent_groups.contains(trigger) && found.len() != 1 {
            let target = found.get(1).copied().or(dependents.first());
            if let Some(target) = target {
                return Some(fail(key_path(path, target), format!("Exactly one of {} is required", dependents.join(", "))));
            }
        }
    }
    None
}

fn visit_array<'a>(value: &'a Value, rule: &Rule, path: &str, ctx: &mut Ctx<'a>, depth: usize) -> Failure {
    let Some(items) = value.as_array() else {
        return Some(fail(path, "Expected array"));
    };
    let min = rule.min.unwrap_or(0.0);
    let max = rule.max.unwrap_or(f64::INFINITY);
    if (items.len() as f64) < min || (items.len() as f64) > max {
        return Some(fail(path, "Array length out of range"));
    }
    let fallback = Rule { kind: "json".into(), ..Rule::default() };
    let item_rule = rule.item.as_deref().unwrap_or(&fallback);
    let mut seen = BTreeSet::new();
    for (index, item) in items.iter().enumerate() {
        let child_path = format!("{path}[{index}]");
        if let Some(error) = walk(item, item_rule, &child_path, ctx, depth) {
            return Some(error);
        }
        if !seen.insert(crate::json::js_stringify(item)) && rule.unique {
            return Some(fail(child_path, "Duplicate array value"));
        }
    }
    None
}

fn visit_map<'a>(value: &'a Value, rule: &Rule, path: &str, ctx: &mut Ctx<'a>, depth: usize) -> Failure {
    let Some(data) = value.as_object() else {
        return Some(fail(path, "Expected object"));
    };
    if data.len() > rule.max_entries.unwrap_or(usize::MAX) {
        return Some(fail(path, "Map entry limit exceeded"));
    }
    let fallback = Rule { kind: "scalar".into(), ..Rule::default() };
    let item = rule.item.as_deref().unwrap_or(&fallback);
    let mut keys: Vec<&String> = data.keys().collect();
    keys.sort_by(|a, b| cmp_utf16(a, b));
    for key in keys {
        let child_path = key_path(path, key);
        if !ctx.contract.pattern_matches("stateKey", key) {
            return Some(fail(child_path, "Invalid state key"));
        }
        if let Some(error) = walk(&data[key], item, &child_path, ctx, depth) {
            return Some(error);
        }
    }
    None
}

fn visit_screen_map<'a>(value: &'a Value, rule: &Rule, path: &str, ctx: &mut Ctx<'a>, depth: usize) -> Failure {
    let Some(screens) = value.as_object() else {
        return Some(fail(path, "Expected object"));
    };
    let mut names: Vec<&String> = screens.keys().collect();
    names.sort_by(|a, b| cmp_utf16(a, b));
    if names.is_empty() || names.len() > ctx.contract.limits.count("MAX_PROTOTYPE_STACK_SCREENS") {
        return Some(fail(path, "Screen count out of range"));
    }
    let item = rule.item.as_deref()?;
    ctx.budget.enter_stack();
    for name in names {
        let at = format!("{path}[{}]", crate::json::stringify(&Value::String(name.clone())));
        if name.is_empty() {
            return Some(fail(at, "Empty screen name"));
        }
        ctx.budget.enter_screen();
        if let Some(error) = walk(&screens[name], item, &at, ctx, depth) {
            return Some(error);
        }
        ctx.budget.exit_screen();
    }
    ctx.budget.exit_stack();
    None
}

fn visit_record<'a>(value: &'a Value, rule: &Rule, path: &str, ctx: &mut Ctx<'a>, depth: usize) -> Failure {
    let Some(data) = value.as_object() else {
        return Some(fail(path, "Expected object"));
    };
    if data.len() < rule.min_entries.unwrap_or(0) {
        return Some(fail(path, "Record entry minimum not met"));
    }
    if data.len() > rule.max_entries.unwrap_or(usize::MAX) {
        return Some(fail(path, "Record entry limit exceeded"));
    }
    let fallback = Rule { kind: "json".into(), ..Rule::default() };
    let item = rule.item.as_deref().unwrap_or(&fallback);
    for (key, child) in data {
        let at = key_path(path, key);
        if key.is_empty() {
            return Some(fail(at, "Invalid context name"));
        }
        if let Some(pattern) = &rule.key_pattern
            && !ctx.contract.pattern_matches(pattern, key)
        {
            return Some(fail(at, "Invalid record key"));
        }
        if let Some(error) = walk(child, item, &at, ctx, depth) {
            return Some(error);
        }
    }
    None
}

fn is_scalar(value: &Value) -> bool {
    match value {
        Value::String(_) | Value::Bool(_) => true,
        Value::Number(n) => n.as_f64().is_some_and(f64::is_finite),
        _ => false,
    }
}

fn number_valid(value: &Value, rule: &Rule, max: Option<f64>) -> bool {
    let Some(n) = value.as_f64().filter(|n| n.is_finite() && value.is_number()) else {
        return false;
    };
    (!rule.integer || n.fract() == 0.0) && n >= rule.min.unwrap_or(f64::NEG_INFINITY) && n <= max.unwrap_or(f64::INFINITY)
}

fn string_valid(value: &Value, rule: &Rule, ctx: &Ctx<'_>) -> bool {
    let Some(text) = value.as_str() else { return false };
    (rule.empty || !text.is_empty())
        && (!rule.nonblank || !ctx.contract.pattern_matches("blankText", text))
        && (utf16_len(text) as f64) <= rule.max.unwrap_or(f64::INFINITY)
        && (text.len() as f64) <= rule.max_bytes.unwrap_or(f64::INFINITY)
        && rule.pattern.as_deref().is_none_or(|p| ctx.contract.pattern_matches(p, text))
}

/// Whether the pattern behind a primitive rule hit the regex backtrack limit on this value, so
/// the rejection says so rather than blaming the text.
fn pattern_gave_up(value: &Value, rule: &Rule, ctx: &Ctx<'_>) -> bool {
    let Some(text) = value.as_str() else { return false };
    let name = match rule.kind.as_str() {
        "string" => rule.pattern.as_deref(),
        "key" => Some("stateKey"),
        "boundKey" => Some("boundKey"),
        "color" => Some("color"),
        _ => None,
    };
    name.is_some_and(|name| ctx.contract.pattern_too_expensive(name, text))
}

fn primitive_valid(value: &Value, rule: &Rule, ctx: &Ctx<'_>) -> bool {
    match rule.kind.as_str() {
        "string" => string_valid(value, rule, ctx),
        "pointer" => value.as_str().is_some_and(is_data_pointer),
        "key" => value.as_str().is_some_and(|s| ctx.contract.pattern_matches("stateKey", s)),
        "boundKey" => value.as_str().is_some_and(|s| ctx.contract.pattern_matches("boundKey", s)),
        "color" => value.as_str().is_some_and(|s| ctx.contract.pattern_matches("color", s)),
        "number" => {
            let max = match &rule.max_limit {
                Some(name) if ctx.limits.get(name) > 0.0 => Some(ctx.limits.get(name)),
                _ => rule.max,
            };
            number_valid(value, rule, max)
        }
        "true" => value == &Value::Bool(true),
        "boolean" => value.is_boolean(),
        "scalar" => is_scalar(value),
        "enum" => (value.is_string() || value.is_boolean()) && rule.values.contains(value),
        "json" => json_cost(value, 0, ctx.contract.limits.count("MAX_PROTOTYPE_EMIT_PAYLOAD_DEPTH"))
            .is_some_and(|cost| (cost as f64) <= rule.max_bytes.unwrap_or(f64::INFINITY)),
        _ => false,
    }
}

/// The data document: an object of strings, booleans, finite numbers, arrays and objects within
/// the data limits. Errors are reported at `data`, whatever path the walk reached it by.
pub(crate) fn data_error(value: &Value, max_bytes: usize, max_array_items: usize, limits: &Limits) -> Failure {
    if !value.is_object() {
        return Some(fail("data", "Expected object"));
    }
    if let Some(error) = walk_data_value(value, "data", 1, max_array_items, limits) {
        return Some(error);
    }
    let cost = json_cost(value, 0, limits.count("MAX_PROTOTYPE_EMIT_PAYLOAD_DEPTH"));
    cost.is_none_or(|c| c > max_bytes).then(|| fail("data", "Data byte limit exceeded"))
}

fn walk_data_value(value: &Value, path: &str, depth: usize, max_items: usize, limits: &Limits) -> Failure {
    match value {
        Value::Array(items) => {
            if depth > limits.count("MAX_PROTOTYPE_DATA_DEPTH") {
                return Some(fail(path, "Data depth limit exceeded"));
            }
            if items.len() > max_items {
                return Some(fail(path, "Data array limit exceeded"));
            }
            items.iter().enumerate().find_map(|(i, child)| walk_data_value(child, &format!("{path}[{i}]"), depth + 1, max_items, limits))
        }
        Value::Object(map) => {
            if depth > limits.count("MAX_PROTOTYPE_DATA_DEPTH") {
                return Some(fail(path, "Data depth limit exceeded"));
            }
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort_by(|a, b| cmp_utf16(a, b));
            keys.into_iter().find_map(|key| walk_data_value(&map[key], &key_path(path, key), depth + 1, max_items, limits))
        }
        scalar => (!is_scalar(scalar)).then(|| fail(path, "Invalid data value")),
    }
}

fn visit_choice<'a>(value: &'a Value, rule: &Rule, path: &str, ctx: &mut Ctx<'a>, depth: usize) -> Failure {
    let options = &rule.options;
    if !value.is_object() && !options.is_empty() && options.iter().all(|o| o.kind == "object") {
        return Some(fail(path, "Expected object"));
    }
    let mut candidates: Vec<&Rule> = options
        .iter()
        .filter(|option| match option.kind.as_str() {
            "array" => value.is_array(),
            "object" => value.is_object(),
            "number" => value.is_number(),
            "scalar" => value.is_string() || value.is_number() || value.is_boolean(),
            _ => value.is_string(),
        })
        .collect();
    // Prefer diagnostics from the object alternative sharing the most authored fields.
    let matches =
        |option: &Rule| -> usize { value.as_object().map_or(0, |fields| option.fields.keys().filter(|k| fields.contains_key(*k)).count()) };
    if rule.prefer_matching_fields {
        candidates.sort_by_key(|option| std::cmp::Reverse(matches(option)));
    }
    let mut first: Failure = None;
    let found = !candidates.is_empty();
    for option in candidates {
        let error = walk(value, option, path, ctx, depth)?;
        first.get_or_insert(error);
    }
    if found { first } else { Some(fail(path, "Invalid union value")) }
}

pub(crate) fn walk<'a>(value: &'a Value, rule: &Rule, path: &str, ctx: &mut Ctx<'a>, depth: usize) -> Failure {
    match rule.kind.as_str() {
        "strings" => crate::strings::table_error(value),
        "data" => {
            data_error(value, ctx.limits.count("MAX_PROTOTYPE_DATA_BYTES"), ctx.limits.count("MAX_PROTOTYPE_DATA_ARRAY_ITEMS"), ctx.limits)
        }
        "ref" => visit_reference(value, rule, path, ctx, depth),
        "tagged" => visit_tagged(value, rule, path, ctx, depth),
        "object" => visit_object(value, rule, path, ctx, depth),
        "array" => visit_array(value, rule, path, ctx, depth),
        "map" => visit_map(value, rule, path, ctx, depth),
        "screenMap" => visit_screen_map(value, rule, path, ctx, depth),
        "record" => visit_record(value, rule, path, ctx, depth),
        "choice" => visit_choice(value, rule, path, ctx, depth),
        kind => {
            if primitive_valid(value, rule, ctx) {
                None
            } else {
                let shown = if kind == "boundKey" { "key" } else { kind };
                if pattern_gave_up(value, rule, ctx) {
                    return Some(fail(path, format!("Invalid {shown} value: pattern too expensive to check")));
                }
                Some(fail(path, format!("Invalid {shown} value")))
            }
        }
    }
}

/// Validates a decoded spec. A raw JSON string measures its transmitted bytes; a decoded value
/// measures its compact JSON.
pub fn validate_value(spec: &Value, options: &ValidationOptions) -> Result<(), ValidationError> {
    validate_text(&crate::json::stringify(spec), Some(spec), options)
}

/// Validates spec JSON text with strict decoding (no duplicate members, no lone surrogates).
pub fn validate_spec(json: &str, options: &ValidationOptions) -> Result<(), ValidationError> {
    validate_text(json, None, options)
}

/// Validates spec bytes; invalid UTF-8 is never replacement-decoded.
pub fn validate_spec_bytes(bytes: &[u8], options: &ValidationOptions) -> Result<(), ValidationError> {
    let c = contract();
    let limits = budget_of(options);
    if bytes.len() > limits.count("MAX_PROTOTYPE_SPEC_BYTES") {
        return Err(fail("$", "Spec byte limit exceeded"));
    }
    let _ = c;
    match std::str::from_utf8(bytes) {
        Ok(text) => validate_spec(text, options),
        Err(_) => Err(fail("$", "Invalid UTF-8")),
    }
}

/// A literal platform-call argument against its `platformModules` rule, walked with the base
/// budget as AutoMobile's `platformArgumentError` does.
pub(crate) fn check_value(value: &Value, rule: &Rule, path: &str) -> Failure {
    let mut ctx = Ctx::new(&contract().limits);
    walk(value, rule, path, &mut ctx, 0)
}

fn budget_of(options: &ValidationOptions) -> &'static Limits {
    let c = contract();
    if options.large_budget { &c.large_budget } else { &c.limits }
}

fn validate_text(text: &str, decoded: Option<&Value>, options: &ValidationOptions) -> Result<(), ValidationError> {
    let limits = budget_of(options);
    if text.len() > limits.count("MAX_PROTOTYPE_SPEC_BYTES") {
        return Err(fail("$", "Spec byte limit exceeded"));
    }
    let strict = parse_strict(text).map_err(|_| fail("$", "Invalid JSON"))?;
    let value = decoded.unwrap_or(&strict);
    // Only a spec read from text has an authored order; the strings check reads it when it needs it.
    validate_decoded(value, options, limits, decoded.is_none().then_some(text))
}

/// A bottom accessory of anything but a bar is not drawn: the checks after the walk do not see its
/// nodes or actions (AutoMobile's `excludeAccessoryReferences`). A bar's is placed before this.
fn exclude_accessory_references(ctx: &mut Ctx<'_>) {
    let ignored: Vec<String> = ctx
        .nodes
        .iter()
        .filter(|n| n.value.get("ios").and_then(|ios| ios.get("bottomAccessory")).is_some_and(Value::is_object))
        .map(|n| format!("{}.ios.bottomAccessory", n.path))
        .collect();
    if ignored.is_empty() {
        return;
    }
    let rendered = |located: &Located<'_>| {
        !ignored.iter().any(|prefix| {
            located.path.strip_prefix(prefix.as_str()).is_some_and(|rest| rest.is_empty() || rest.starts_with('.') || rest.starts_with('['))
        })
    };
    ctx.nodes.retain(rendered);
    ctx.actions.retain(rendered);
}

/// Runs `check` on the context of a spec that walks clean, for tests of a rule that a library's
/// earlier refusals would otherwise hide.
#[cfg(test)]
pub(crate) fn with_walked<T>(spec: &Value, check: impl FnOnce(&Ctx<'_>) -> T) -> Result<T, ValidationError> {
    let mut ctx = Ctx::new(&contract().limits);
    let rule = contract().definition("spec").ok_or_else(|| fail("$", "Contract has no spec definition"))?;
    if let Some(error) = walk(spec, rule, "", &mut ctx, 0) {
        return Err(error);
    }
    exclude_accessory_references(&mut ctx);
    Ok(check(&ctx))
}

fn validate_decoded(spec: &Value, options: &ValidationOptions, limits: &Limits, source: Option<&str>) -> Result<(), ValidationError> {
    if let Some(error) = crate::semantic::list_limit_error(spec, limits) {
        return Err(error);
    }
    let mut ctx = Ctx::new(limits);
    let rule = contract().definition("spec").ok_or_else(|| fail("$", "Contract has no spec definition"))?;
    if let Some(error) = walk(spec, rule, "", &mut ctx, 0) {
        return Err(error);
    }
    let placed = crate::accessory::placed(spec);
    let Some(placed) = placed else {
        exclude_accessory_references(&mut ctx);
        return checked(spec, options, limits, source, &ctx);
    };
    placed.locate(&mut ctx);
    exclude_accessory_references(&mut ctx);
    // The text's key order has no accessory at the place the copy has it.
    checked(&placed.spec, options, limits, None, &ctx).map_err(|e| fail(placed.authored(&e.path), e.message))
}

/// The checks after the walk, over the tree that is drawn.
fn checked(spec: &Value, options: &ValidationOptions, limits: &Limits, source: Option<&str>, ctx: &Ctx<'_>) -> Result<(), ValidationError> {
    // AutoMobile's order: inbound links (the end of its walk), routes and shared elements, the
    // layout checks, scroll linked motion, then the host vocabulary: string tables (where its
    // generated value, data action and request checks would precede them) and the platform checks
    // (the root blocks, secure storage among them, then each platform use: handlers, calls, reads
    // and `{event}` bindings, then per action the reserved emit names and the secure storage
    // rules). The behavior checks (shimmer, loops, keyframes, charts, linkify) and the node
    // references (tooltips, pagers, stacks) follow, then the state types.
    let repeats = crate::repeat::RepeatData::new(spec, limits.count("MAX_PROTOTYPE_LIST_ITEMS"));
    let semantic = crate::links::inbound_links_error(spec, ctx)
        .or_else(|| crate::routes::routes_error(spec, ctx))
        .or_else(|| crate::shared_element::shared_element_error(spec, ctx))
        .or_else(|| crate::semantic::layout_errors(spec, ctx, &repeats))
        .or_else(|| crate::widgets::scroll_motion_error(spec, &ctx.nodes, ctx.limits.count("MAX_PROTOTYPE_SCROLL_BINDINGS")))
        .or_else(|| crate::request_checks::action_errors(spec, ctx))
        .or_else(|| crate::strings::strings_error(spec, &ctx.nodes, source))
        .or_else(|| crate::request_checks::reserved_test_tag_error(ctx))
        .or_else(|| crate::platform_blocks::root_block_errors(spec))
        .or_else(|| crate::platform::platform_errors(spec))
        .or_else(|| crate::policy::secure_storage_action_errors(spec, ctx, crate::platform::emit_name_error))
        .or_else(|| crate::timers::timer_errors(&ctx.actions, limits.count("MAX_PROTOTYPE_TIMERS")))
        .or_else(|| crate::semantic::behavior_errors(spec, ctx))
        .or_else(|| crate::semantic::reference_errors(spec, ctx))
        .or_else(|| crate::state_types::state_type_errors(spec, ctx, &repeats));
    if let Some(error) = semantic {
        return Err(error);
    }
    // The strict policy comes last, capabilities first: it only judges an otherwise valid spec.
    if let Some(supported) = &options.supported_capabilities
        && let Some(message) = crate::capability::unsupported_error(spec, supported)
    {
        return Err(fail("$", message));
    }
    if let Some(ids) = &options.share_asset_ids
        && let Some(error) = crate::platform::share_assets_error(spec, ids)
    {
        return Err(error);
    }
    if options.library
        && let Some(error) = crate::policy::library_errors(spec, ctx)
    {
        return Err(error);
    }
    Ok(())
}
