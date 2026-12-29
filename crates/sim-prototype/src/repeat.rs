//! The `repeat` checks, ported from AutoMobile's `prototypeRepeat.ts` and the `PrototypeRepeatData`
//! of `prototypeData.ts`. A container with `repeat: {items, as}` draws its children once per item,
//! so over the walked tree: placeholders name a field every item has, state keys bind to a literal
//! key for every item, repeats nest once through a `field` source, templates hold no list, stack
//! or pager, sources resolve to arrays of objects within the item and cell limits, `repeat.key`
//! names a unique field, substituted text stays within its limits, and the expanded tree fits the
//! node, image, effect, keyframe, loop and video budgets. Also the repeat scopes the state type
//! checks bind keys with (`repeatKeyInstances`).

use crate::budget::ScreenBudget;
use crate::contract::contract;
use crate::json::{stringify, utf16_len};
use crate::pointer::resolve_pointer;
use crate::template::{
    Binding, Raw, Segment, bind_text, field_references, has_placeholder, render_member, render_scalar, route_binding, segments, state_key,
};
use crate::validate::{Failure, ValidationError, fail};
use serde_json::{Map, Value};
use std::collections::BTreeSet;

fn limit(name: &str) -> usize {
    contract().limits.count(name)
}

/// The most items a literal or path source may hold (`repeat.items`' array maximum).
fn max_repeat_items() -> usize {
    contract()
        .definition("repeat")
        .and_then(|r| r.fields.get("items"))
        .and_then(|f| f.rule.options.iter().find(|o| o.kind == "array"))
        .and_then(|o| o.max)
        .map_or(usize::MAX, |m| m as usize)
}

fn object(value: Option<&Value>) -> Option<&Raw> {
    value.and_then(Value::as_object)
}

fn text<'v>(value: &'v Raw, key: &str) -> Option<&'v str> {
    value.get(key).and_then(Value::as_str)
}

fn kind(value: &Raw) -> &str {
    text(value, "type").unwrap_or_default()
}

fn quoted(text: &str) -> String {
    stringify(&Value::String(text.to_owned()))
}

/// `String(x)` of a repeat's alias or field name as authored.
fn name_of(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(s)) => s.clone(),
        other => render_member(other),
    }
}

fn projectable(key: &str, member: &Value) -> bool {
    state_key(key) && (member.is_string() || member.is_boolean() || member.is_number())
}

/// Repeat templates see only named finite scalars (`projectPrototypeDataItem`).
pub(crate) fn project(item: &Raw) -> Raw {
    item.iter().filter(|(key, member)| projectable(key, member)).map(|(k, v)| (k.clone(), v.clone())).collect()
}

/// `PrototypeRepeatData.cells`: each object row of a source costs its projected members, at
/// least one.
fn cells(source: Option<&Value>, list_items: usize) -> usize {
    let rows = source.and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_object).collect::<Vec<_>>()).unwrap_or_default();
    rows.iter()
        .take(max_repeat_items().max(list_items))
        .map(|row| row.iter().filter(|(key, member)| projectable(key, member)).count().max(1))
        .sum()
}

/// One validation's view of `/data` and the `derive` values (AutoMobile's `PrototypeRepeatData`).
pub(crate) struct RepeatData<'d> {
    data: Option<&'d Value>,
    /// The list item limit of the target runtime's budget.
    pub list_items: usize,
    pub derived: Map<String, Value>,
}

impl<'d> RepeatData<'d> {
    pub(crate) fn new(spec: &'d Value, list_items: usize) -> Self {
        RepeatData { data: spec.get("data"), list_items, derived: crate::derive::derive_values(spec) }
    }

    fn source(&self, pointer: &str) -> Option<&'d Value> {
        self.data.and_then(|d| resolve_pointer(d, pointer))
    }

    fn rendered(&self, pointer: &str) -> String {
        match self.source(pointer) {
            Some(value @ (Value::String(_) | Value::Bool(_) | Value::Number(_))) => render_scalar(value),
            _ => String::new(),
        }
    }

    fn items(&self, pointer: &str) -> Vec<Raw> {
        self.source(pointer)
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_object).map(project).collect())
            .unwrap_or_default()
    }

    /// The text with its `{data:/pointer}` placeholders bound; `None` for an oversized
    /// substitution, whose charge `charge` refused or whose length passed the limit.
    fn text(&self, text: &str, charge: &mut dyn FnMut(usize) -> bool) -> Option<String> {
        let spans = crate::gates::placeholder_spans(text, "data:");
        if spans.is_empty() {
            return Some(text.to_owned());
        }
        let max = limit("MAX_PROTOTYPE_SUBSTITUTED_TEXT_LENGTH");
        let mut length = 0;
        let mut rendered = Vec::with_capacity(spans.len());
        for (pointer, _, _) in &spans {
            let value = self.rendered(pointer);
            length += utf16_len(&value);
            if length > max {
                return None;
            }
            rendered.push(value);
        }
        if !charge(utf16_len(text) + length) {
            return None;
        }
        let units: Vec<u16> = text.encode_utf16().collect();
        let mut out: Vec<u16> = Vec::with_capacity(units.len() + length);
        let mut cursor = 0;
        for ((_, start, end), value) in spans.iter().zip(&rendered) {
            out.extend_from_slice(&units[cursor..*start]);
            out.extend(value.encode_utf16());
            cursor = *end;
        }
        out.extend_from_slice(&units[cursor..]);
        Some(String::from_utf16_lossy(&out))
    }
}

/// One repeat template: its binding, the items validation sees (projected, derived fields as
/// empty strings, an inner row's outer fields), and the raw rows nested sources read.
#[derive(Clone)]
pub(crate) struct Scope {
    pub path: String,
    pub binding: Binding,
    pub items: Vec<Raw>,
    /// Where a bound key error is reported: `repeat.items.<path_bound>`, or each literal item.
    path_bound: Option<&'static str>,
    outer_item: Option<Raw>,
    source_items: Option<Vec<Value>>,
    pub derived_fields: BTreeSet<String>,
}

impl Scope {
    /// One row as a nested source reads it: the raw source row, or the item itself.
    fn source_row(&self, index: usize) -> Option<&Raw> {
        match &self.source_items {
            Some(rows) => rows.get(index).and_then(Value::as_object),
            None => self.items.get(index),
        }
    }
}

/// Validation sees a repeat's derived fields as empty strings: only the device formats them.
fn with_derived(items: Vec<Raw>, derive: Option<&Value>) -> Vec<Raw> {
    let Some(names) = object(derive).filter(|d| !d.is_empty()) else { return items };
    items
        .into_iter()
        .map(|mut item| {
            for name in names.keys() {
                item.insert(name.clone(), Value::String(String::new()));
            }
            item
        })
        .collect()
}

fn derive_names(repeat: &Raw) -> BTreeSet<String> {
    object(repeat.get("derive")).map(|d| d.keys().cloned().collect()).unwrap_or_default()
}

fn scope_items(repeat: &Raw, data: &RepeatData<'_>) -> Vec<Raw> {
    let source = object(repeat.get("items"));
    if let Some(pointer) = source.and_then(|s| text(s, "path")) {
        return data.items(pointer);
    }
    let derived = source.and_then(|s| text(s, "derived"));
    let items = match derived {
        Some(name) => data.derived.get(name),
        None => repeat.get("items"),
    };
    let objects = items.and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_object));
    match derived {
        Some(_) => objects.map(|o| o.map(project).collect()).unwrap_or_default(),
        None => objects.map(|o| o.cloned().collect()).unwrap_or_default(),
    }
}

pub(crate) fn scope_of(node: &Raw, path: &str, data: &RepeatData<'_>) -> Option<Scope> {
    let repeat = object(node.get("repeat"))?;
    let alias = text(repeat, "as")?;
    let source = object(repeat.get("items"));
    let derived = source.and_then(|s| text(s, "derived"));
    let raw = match (source.and_then(|s| text(s, "path")), derived) {
        (Some(pointer), _) => data.source(pointer),
        (None, Some(name)) => data.derived.get(name),
        _ => None,
    };
    Some(Scope {
        path: path.to_owned(),
        binding: Binding { alias: alias.to_owned(), index: true, outer_alias: None },
        items: with_derived(scope_items(repeat, data), repeat.get("derive")),
        path_bound: match (derived, source) {
            (Some(_), _) => Some("derived"),
            (None, Some(_)) => Some("path"),
            _ => None,
        },
        outer_item: None,
        source_items: raw.and_then(Value::as_array).cloned(),
        derived_fields: derive_names(repeat),
    })
}

/// A nested repeat's rows for one outer item: its field's rows plus the outer item's fields.
pub(crate) fn inner_scope(node: &Raw, path: &str, outer: &Scope, index: usize) -> Scope {
    let empty = Raw::new();
    let repeat = object(node.get("repeat")).unwrap_or(&empty);
    let field = name_of(object(repeat.get("items")).and_then(|i| i.get("field")));
    let outer_item = outer.items.get(index);
    let rows: Vec<Value> = outer
        .source_row(index)
        .and_then(|row| row.get(&field))
        .and_then(Value::as_array)
        .map(|rows| rows.iter().filter(|r| r.is_object()).cloned().collect())
        .unwrap_or_default();
    let projected = rows.iter().filter_map(Value::as_object).map(project).collect();
    let items = with_derived(projected, repeat.get("derive"))
        .into_iter()
        .map(|mut row| {
            for (key, value) in outer_item.into_iter().flatten() {
                row.insert(format!("outer.{key}"), value.clone());
            }
            row.insert("$outerIndex".into(), Value::from(index));
            row
        })
        .collect();
    let mut derived_fields = derive_names(repeat);
    derived_fields.extend(outer.derived_fields.iter().map(|name| format!("outer.{name}")));
    Scope {
        path: path.to_owned(),
        binding: Binding { alias: name_of(repeat.get("as")), index: true, outer_alias: Some(outer.binding.alias.clone()) },
        items,
        path_bound: Some("field"),
        outer_item: outer_item.cloned(),
        source_items: Some(rows),
        derived_fields,
    }
}

/// A node's children in field order, as `prototypeNodeChildren` lists them.
pub(crate) fn children<'n>(node: &'n Raw, path: &str) -> Vec<(String, &'n Raw)> {
    let mut out = Vec::new();
    let adaptive = kind(node) == "adaptive";
    let list = kind(node) == "list";
    for (key, value) in node {
        let slot = adaptive && matches!(key.as_str(), "list" | "detail" | "content" | "main" | "supporting");
        if slot || key == "child" || (list && matches!(key.as_str(), "header" | "footer")) {
            out.extend(value.as_object().map(|child| (format!("{path}.{key}"), child)));
        }
        if key == "children"
            && let Value::Array(items) = value
        {
            out.extend(items.iter().enumerate().filter_map(|(i, c)| c.as_object().map(|c| (format!("{path}.children[{i}]"), c))));
        }
        if key == "screens"
            && let Value::Object(screens) = value
        {
            out.extend(screens.iter().filter_map(|(name, c)| c.as_object().map(|c| (format!("{path}.screens[{}]", quoted(name)), c))));
        }
    }
    out
}

// ---- Template checks ----

struct Walk<'d> {
    data: &'d RepeatData<'d>,
    cells: usize,
    total: usize,
}

impl Walk<'_> {
    fn charge_text(&mut self, length: usize) -> bool {
        self.total += length;
        self.total <= limit("MAX_PROTOTYPE_SUBSTITUTED_TEXT_TOTAL")
    }

    fn data_text_error(&self, path: &str) -> ValidationError {
        let total = self.total > limit("MAX_PROTOTYPE_SUBSTITUTED_TEXT_TOTAL");
        fail(path, if total { "Substituted text total limit exceeded" } else { "Substituted text length limit exceeded" })
    }
}

fn unknown_field_message(name: &str) -> String {
    format!("Unknown repeat field {}", quoted(name))
}

fn unknown_field(authored: &[Segment], path: &str, scope: &Scope) -> Failure {
    authored.iter().find_map(|segment| {
        let Segment::Field(name) = segment else { return None };
        let missing = match (name.strip_prefix("outer."), &scope.outer_item) {
            (Some(field), Some(outer)) => !outer.contains_key(field),
            _ => !scope.items.iter().all(|item| item.contains_key(name)),
        };
        missing.then(|| fail(path, unknown_field_message(name.strip_prefix("outer.").unwrap_or(name))))
    })
}

/// An emit name must stay non-empty for every item once its placeholders are bound.
fn empty_emit_name(name: &str, path: &str, scope: &Scope) -> Failure {
    let empty = scope.items.iter().enumerate().position(|(index, item)| bind_text(name, &scope.binding, item, index).is_empty())?;
    Some(fail(path, format!("Expanded emit name is empty for item {empty}")))
}

/// A state key must bind to a literal key for every item; the failing item is reported.
fn invalid_bound_key(key: &str, path: &str, scope: &Scope) -> Failure {
    let c = contract();
    let pattern =
        if scope.binding.alias != "route" && !field_references(key, &route_binding()).is_empty() { "boundKey" } else { "stateKey" };
    if !has_placeholder(key, &scope.binding) {
        return (!c.pattern_matches(pattern, key)).then(|| fail(path, "Invalid key value"));
    }
    let authored = segments(key, &scope.binding);
    for (index, item) in scope.items.iter().enumerate() {
        let bound = bind_text(key, &scope.binding, item, index);
        let invalid_part = authored.iter().any(|segment| {
            matches!(segment, Segment::Field(name) if !c.pattern_matches("pathKey", &format!("_{}", render_member(item.get(name)))))
        });
        if invalid_part || !c.pattern_matches(pattern, &bound) {
            let at = match scope.path_bound {
                Some(bound) => format!("{}.repeat.items.{bound}", scope.path),
                None => format!("{}.repeat.items[{index}]", scope.path),
            };
            let item = if scope.path_bound.is_some() { format!(" (repeat item {index})") } else { String::new() };
            return Some(fail(at, format!("Bound state key {} is invalid{item}", quoted(&bound))));
        }
    }
    None
}

/// Counts each placeholder once, then evaluates field multiplicities per item.
fn repeat_text_error(text: &str, segments: &[Segment], data_recognized: bool, path: &str, scope: &Scope, walk: &mut Walk<'_>) -> Failure {
    let mut fields: Vec<(&str, usize)> = Vec::new();
    let mut indices = 0;
    let mut recognized = data_recognized;
    for segment in segments {
        match segment {
            Segment::Index => {
                recognized = true;
                indices += 1;
            }
            Segment::Field(name) => {
                recognized = true;
                match fields.iter_mut().find(|(n, _)| *n == name.as_str()) {
                    Some((_, count)) => *count += 1,
                    None => fields.push((name, 1)),
                }
            }
            Segment::Literal(_) => {}
        }
    }
    if !recognized {
        return None;
    }
    let max = limit("MAX_PROTOTYPE_SUBSTITUTED_TEXT_LENGTH");
    for (index, item) in scope.items.iter().enumerate() {
        let mut length = indices * index.to_string().len();
        if length > max {
            return Some(fail(path, "Substituted text length limit exceeded"));
        }
        for (name, count) in &fields {
            let Some(value) = item.get(*name) else { continue };
            length += count * utf16_len(&render_scalar(value));
            if length > max {
                return Some(fail(path, "Substituted text length limit exceeded"));
            }
        }
        if !walk.charge_text(utf16_len(text) + length) {
            return Some(fail(path, "Substituted text total limit exceeded"));
        }
    }
    None
}

fn has_derived_field(text: &str, scope: &Scope) -> bool {
    field_references(text, &scope.binding).iter().any(|name| scope.derived_fields.contains(name))
}

fn repeated_value_error(kind: &str, value: &str, path: &str, scope: &Scope) -> Failure {
    // Device locale and clock determine derived strings; their value-dependent checks run there.
    if has_derived_field(value, scope) {
        return None;
    }
    match kind {
        "emitName" => empty_emit_name(value, path, scope),
        "key" => invalid_bound_key(value, path, scope),
        _ => None,
    }
}

fn field_error(value: &Value, path: &str, kind: &str, data_condition: bool, scope: &Scope, walk: &mut Walk<'_>) -> Failure {
    let value = value.as_str()?;
    if value.contains("{outerIndex}") && scope.binding.outer_alias.is_none() {
        return Some(fail(path, "{outerIndex} outside an inner repeat template"));
    }
    let authored = segments(value, &scope.binding);
    if data_condition && authored.iter().any(|s| !matches!(s, Segment::Literal(_))) {
        return Some(fail(path, "Repeat placeholder in a data condition operand is not supported"));
    }
    if let Some(error) = unknown_field(&authored, path, scope) {
        return Some(error);
    }
    let mut data_recognized = false;
    let resolved = if kind == "text" {
        let data = walk.data;
        let resolved = data.text(value, &mut |length| {
            data_recognized = true;
            walk.charge_text(length)
        });
        match resolved {
            Some(resolved) => resolved,
            None => return Some(walk.data_text_error(path)),
        }
    } else {
        value.to_owned()
    };
    let rebound;
    let segments = if resolved == value {
        &authored
    } else {
        rebound = segments(&resolved, &scope.binding);
        &rebound
    };
    repeat_text_error(&resolved, segments, data_recognized, path, scope, walk).or_else(|| repeated_value_error(kind, value, path, scope))
}

fn is_data_path_kind(kind: &str) -> bool {
    matches!(kind, "dataPath" | "requestInto")
}

/// A data action path binds only a whole `{index}` segment; `{alias.field}` is refused.
fn data_path_placeholder_error(kind: &str, value: &Value, path: &str, scope: &Scope) -> Failure {
    let value = value.as_str().filter(|_| is_data_path_kind(kind))?;
    if segments(value, &scope.binding).iter().any(|s| matches!(s, Segment::Field(_))) {
        return Some(fail(path, "Only a whole {index} segment may be a placeholder in a data path"));
    }
    value
        .split('/')
        .any(|segment| segment.contains("{index}") && segment != "{index}")
        .then(|| fail(path, "{index} must be a whole data path segment"))
}

fn emit_binding_error(value: &Value, path: &str, scope: Option<&Scope>) -> Failure {
    let binding = value.as_object()?;
    let Some(scope) = scope else {
        return (binding.contains_key("item") || binding.contains_key("index"))
            .then(|| fail(path, "Emit item/index binding outside a repeat template"));
    };
    let item = text(binding, "item")?;
    (!scope.items.iter().all(|row| row.contains_key(item))).then(|| fail(path, unknown_field_message(item)))
}

/// One step of an authored path below a node: a member or an array index.
enum PathStep {
    Key(String),
    Index(usize),
}

fn path_steps(suffix: &str) -> Option<Vec<PathStep>> {
    let mut steps = Vec::new();
    let mut rest = suffix;
    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix('.') {
            let end = after.find(['.', '[']).unwrap_or(after.len());
            steps.push(PathStep::Key(after[..end].to_owned()));
            rest = &after[end..];
        } else if let Some(after) = rest.strip_prefix("[\"") {
            let close = after.find("\"]")?;
            steps.push(PathStep::Key(serde_json::from_str(&format!("\"{}\"", &after[..close])).ok()?));
            rest = &after[close + 2..];
        } else {
            let after = rest.strip_prefix('[')?;
            let close = after.find(']')?;
            steps.push(PathStep::Index(after[..close].parse().ok()?));
            rest = &after[close + 1..];
        }
    }
    Some(steps)
}

/// Whether a condition operand belongs to a `{data}` condition (`mapCondition`'s `dataCondition`).
fn data_condition(node: &Raw, node_path: &str, field_path: &str, kind: &str) -> bool {
    if !matches!(kind, "operand" | "substring") {
        return false;
    }
    let Some(mut steps) = field_path.strip_prefix(node_path).and_then(path_steps) else { return false };
    let operand =
        matches!(steps.pop(), Some(PathStep::Key(last)) if matches!(last.as_str(), "equals" | "notEquals" | "contains" | "startsWith"));
    if !operand || steps.is_empty() {
        return false;
    }
    let mut at: Option<&Value> = None;
    for (i, step) in steps.iter().enumerate() {
        at = match (i, step) {
            (0, PathStep::Key(key)) => node.get(key),
            (_, PathStep::Key(key)) => at.and_then(|v| v.get(key)),
            (_, PathStep::Index(index)) => at.and_then(|v| v.get(index)),
        };
    }
    at.and_then(Value::as_object).is_some_and(|condition| condition.contains_key("data"))
}

/// The first error among a template node's own bindable fields, in visiting order.
fn check_own_fields(node: &Raw, path: &str, scope: &Scope, walk: &mut Walk<'_>) -> Failure {
    let mut first: Failure = None;
    crate::fields::node_fields(node, path, false, &mut |value, at, kind| {
        if first.is_none() && kind == "emitBinding" {
            first = emit_binding_error(value, at, Some(scope));
        }
        if first.is_none() {
            first = data_path_placeholder_error(kind, value, at, scope);
        }
        if first.is_none() {
            first = field_error(value, at, kind, data_condition(node, path, at, kind), scope, walk);
        }
    });
    first
}

/// Outside a template a state key is literal and a data path has no `{index}`.
fn literal_placeholder_error(kind: &str, value: &Value, path: &str) -> Failure {
    let value = value.as_str()?;
    if value.contains("{outerIndex}") {
        return Some(fail(path, "{outerIndex} outside an inner repeat template"));
    }
    if kind == "key" {
        let route = Binding { alias: "route".into(), index: false, outer_alias: None };
        let masked: String = segments(value, &route)
            .into_iter()
            .map(|segment| match segment {
                Segment::Literal(c) => c.to_string(),
                _ => "r".into(),
            })
            .collect();
        if !state_key(&masked) {
            return Some(fail(path, "State key placeholder outside a repeat template"));
        }
    }
    (is_data_path_kind(kind) && value.contains("{index}")).then(|| fail(path, "{index} outside a repeat template"))
}

/// Outside every template a state key is literal, so a placeholder there is an invalid key.
fn check_literal_keys(node: &Raw, path: &str, walk: &mut Walk<'_>) -> Failure {
    let mut first: Failure = None;
    crate::fields::node_fields(node, path, false, &mut |value, at, kind| {
        if first.is_none() && kind == "emitBinding" {
            first = emit_binding_error(value, at, None);
        }
        if first.is_none()
            && kind == "text"
            && let Some(text) = value.as_str()
        {
            let data = walk.data;
            if data.text(text, &mut |length| walk.charge_text(length)).is_none() {
                first = Some(walk.data_text_error(at));
            }
        }
        if first.is_none() {
            first = literal_placeholder_error(kind, value, at);
        }
    });
    first
}

fn template_node_error(node: &Raw, path: &str, scope: &Scope) -> Failure {
    if kind(node) == "list" {
        return Some(fail(path, "A list cannot sit inside a repeat template"));
    }
    if let Some(repeat) = node.get("repeat") {
        if scope.binding.outer_alias.is_some() {
            return Some(fail(format!("{path}.repeat"), "Repeat nesting depth exceeds 2"));
        }
        if !repeat.get("items").and_then(|i| i.get("field")).is_some_and(Value::is_string) {
            return Some(fail(format!("{path}.repeat"), "Nested repeat is not supported"));
        }
        let alias = repeat.get("as");
        if alias.and_then(Value::as_str).is_some_and(|a| a == scope.binding.alias || a == "route") {
            return Some(fail(format!("{path}.repeat.as"), "Inner repeat alias must differ from the outer alias and route"));
        }
    }
    match kind(node) {
        "stack" => Some(fail(path, "Stack cannot appear inside a repeat template")),
        "pager" => Some(fail(path, "Pager cannot appear inside a repeat template")),
        _ => None,
    }
}

fn template_errors(node: &Raw, path: &str, walk: &mut Walk<'_>, scope: Option<&Scope>) -> Failure {
    if let Some(error) = scope.and_then(|scope| template_node_error(node, path, scope)) {
        return Some(error);
    }
    let own = match scope {
        Some(scope) => check_own_fields(node, path, scope, walk),
        None => check_literal_keys(node, path, walk),
    };
    own.or_else(|| template_children_errors(node, path, walk, scope))
}

fn template_children_errors(node: &Raw, path: &str, walk: &mut Walk<'_>, scope: Option<&Scope>) -> Failure {
    let source = object(node.get("repeat")).and_then(|r| object(r.get("items")));
    if let Some(field) = source.and_then(|s| text(s, "field")) {
        return match scope {
            Some(outer) => nested_template_errors(node, path, walk, outer, field),
            None => Some(fail(format!("{path}.repeat.items.field"), "Repeat field source requires an outer repeat template")),
        };
    }
    if let Some(error) = repeat_source_errors(node, path, walk) {
        return Some(error);
    }
    let own = scope_of(node, path, walk.data);
    let child_scope = own.as_ref().or(scope);
    let header = format!("{path}.children[");
    for (child_path, child) in children(node, path) {
        let inner = if kind(node) == "list" && !child_path.starts_with(&header) { scope } else { child_scope };
        if let Some(error) = template_errors(child, &child_path, walk, inner) {
            return Some(error);
        }
    }
    repeat_identity_error(node, path, own.as_ref())
}

/// Source validation runs even when a template has no children.
fn inner_source_error(item: Option<&Raw>, field: &str, at: &str, walk: &mut Walk<'_>) -> Failure {
    let Some(rows) = item.and_then(|item| item.get(field)) else {
        return Some(fail(at, unknown_field_message(field)));
    };
    let Some(rows) = rows.as_array() else {
        return Some(fail(at, "Repeat field does not resolve to an array"));
    };
    if rows.len() > limit("MAX_PROTOTYPE_INNER_REPEAT_ITEMS") {
        return Some(fail(at, "Repeat field resolves to more than 100 items"));
    }
    if let Some(invalid) = rows.iter().position(|row| !row.is_object()) {
        return Some(fail(at, format!("Repeat field item {invalid} is not an object")));
    }
    if rows.iter().filter_map(Value::as_object).any(|row| row.keys().any(|key| key.starts_with("outer."))) {
        return Some(fail(at, "Inner repeat fields starting with \"outer.\" are reserved"));
    }
    walk.cells += cells(item.and_then(|i| i.get(field)), limit("MAX_PROTOTYPE_LIST_ITEMS"));
    (walk.cells > limit("MAX_PROTOTYPE_REPEAT_PATH_CELLS")).then(|| fail(at, "Repeat path cell limit exceeded"))
}

fn nested_template_errors(node: &Raw, path: &str, walk: &mut Walk<'_>, outer: &Scope, field: &str) -> Failure {
    if outer.items.is_empty() {
        let alias = name_of(node.get("repeat").and_then(|r| r.get("as")));
        let scope = Scope {
            path: path.to_owned(),
            binding: Binding { alias, index: true, outer_alias: Some(outer.binding.alias.clone()) },
            items: Vec::new(),
            path_bound: None,
            outer_item: None,
            source_items: None,
            derived_fields: BTreeSet::new(),
        };
        for (child_path, child) in children(node, path) {
            if let Some(error) = template_errors(child, &child_path, walk, Some(&scope)) {
                return Some(error);
            }
        }
    }
    let at = format!("{path}.repeat.items.field");
    for index in 0..outer.items.len() {
        let item = outer.source_row(index);
        let source = inner_source_error(item, field, &at, walk)
            .or_else(|| crate::derive::inner_derive_collision_error(node, path, item.and_then(|i| i.get(field))));
        if source.is_some() {
            return source;
        }
        let scope = inner_scope(node, path, outer, index);
        for (child_path, child) in children(node, path) {
            if let Some(error) = template_errors(child, &child_path, walk, Some(&scope)) {
                return Some(error);
            }
        }
        if let Some(error) = repeat_identity_error(node, path, Some(&scope)) {
            return Some(error);
        }
    }
    None
}

fn repeat_identity_error(node: &Raw, path: &str, scope: Option<&Scope>) -> Failure {
    let key = node.get("repeat").and_then(|r| r.get("key")).and_then(Value::as_str)?;
    let scope = scope?;
    let at = format!("{path}.repeat.key");
    if scope.derived_fields.contains(key) {
        return crate::derive::derived_repeat_key_error(node, &scope.items, &scope.derived_fields, key, &at);
    }
    repeat_key_error(&scope.items, key, &at)
}

fn repeat_key_error(items: &[Raw], key: &str, path: &str) -> Failure {
    if items.iter().any(|item| !item.contains_key(key)) {
        return Some(fail(path, unknown_field_message(key)));
    }
    let mut seen: Vec<(String, usize)> = Vec::new();
    for (index, item) in items.iter().enumerate() {
        let text = render_member(item.get(key));
        if let Some((_, first)) = seen.iter().find(|(t, _)| *t == text) {
            return Some(fail(path, format!("Duplicate repeat key {} (items {first} and {index})", quoted(&text))));
        }
        seen.push((text, index));
    }
    None
}

fn resolved_items_error(items: Option<&Value>, node: &Raw, at: &str, list_items: usize) -> Failure {
    let Some(items) = items.and_then(Value::as_array) else {
        return Some(fail(at, "Repeat path does not resolve to an array"));
    };
    let list = kind(node) == "list";
    let maximum = if list { list_items } else { max_repeat_items() };
    if items.len() > maximum {
        return Some(fail(at, format!("Repeat path resolves to more than {maximum} items")));
    }
    if list && node.get("maxItems").and_then(Value::as_f64).is_some_and(|m| items.len() as f64 > m) {
        return Some(fail(at, "List data has more items than maxItems"));
    }
    let invalid = items.iter().position(|item| !item.is_object())?;
    Some(fail(at, format!("Repeat path item {invalid} is not an object")))
}

fn repeat_source_errors(node: &Raw, path: &str, walk: &mut Walk<'_>) -> Failure {
    let source = object(node.get("repeat")).and_then(|r| object(r.get("items")))?;
    let (items, bound) = match (text(source, "path"), text(source, "derived")) {
        (_, Some(name)) => (walk.data.derived.get(name), "derived"),
        (Some(pointer), None) => (walk.data.source(pointer), "path"),
        (None, None) => return None,
    };
    if bound == "derived" && items.is_none() {
        // `first` without a row, or a row without the field: no rows. `derived_errors` names an unknown entry.
        return None;
    }
    let at = format!("{path}.repeat.items.{bound}");
    if let Some(error) = resolved_items_error(items, node, &at, walk.data.list_items) {
        return Some(error);
    }
    walk.cells += cells(items, walk.data.list_items);
    (walk.cells > limit("MAX_PROTOTYPE_REPEAT_PATH_CELLS")).then(|| fail(at, "Repeat path cell limit exceeded"))
}

// ---- The expanded tree ----

/// Expanded nodes and images per stack screen and for the whole spec, effects, and the motion
/// counters, charged once per drawn instance.
struct Budget {
    screens: ScreenBudget,
    effects: usize,
    animated_effects: usize,
    keyframe_nodes: usize,
    video_nodes: usize,
    loops: usize,
}

/// `imageUses`: an image or video's own slots, or the images of a node's items.
fn image_uses(node: &Raw) -> usize {
    match kind(node) {
        "image" | "videoPlayer" => crate::validate::node_image_uses(node),
        _ => node
            .get("items")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|item| crate::validate::image_slot_uses(item.get("image")))
            .sum(),
    }
}

fn expanded_message(message: &str) -> String {
    let mut chars = message.chars();
    let first = chars.next().map(|c| c.to_lowercase().collect::<String>()).unwrap_or_default();
    format!("Expanded {first}{}", chars.as_str())
}

/// Charges one expanded node against every budget; returns the first limit it breaks.
fn charge_expanded_node(node: &Raw, path: &str, budget: &mut Budget, at: &str) -> Failure {
    let overflow = budget.screens.charge(1, 0).or_else(|| budget.screens.charge(0, image_uses(node)));
    if let Some(overflow) = overflow {
        return Some(fail(at, expanded_message(overflow.message())));
    }
    if node.contains_key("keyframes") {
        budget.keyframe_nodes += 1;
        if budget.keyframe_nodes > limit("MAX_PROTOTYPE_KEYFRAME_NODES") {
            return Some(fail(format!("{path}.keyframes"), "Keyframe node limit exceeded"));
        }
    }
    if node.contains_key("attentionLoop") {
        budget.loops += 1;
        if budget.loops > limit("MAX_PROTOTYPE_LOOPS") {
            return Some(fail(format!("{path}.attentionLoop"), "Loop node limit exceeded"));
        }
    }
    if kind(node) == "videoPlayer" {
        budget.video_nodes += 1;
        if budget.video_nodes > limit("MAX_PROTOTYPE_VIDEO_NODES") {
            return Some(fail(path, "Video node limit exceeded"));
        }
    }
    let (total, animated) = crate::validate::effect_uses(node, contract());
    budget.effects += total;
    budget.animated_effects += animated;
    if budget.effects > limit("MAX_PROTOTYPE_EFFECTS") {
        return Some(fail(at, "Expanded effect limit exceeded"));
    }
    if budget.animated_effects > limit("MAX_PROTOTYPE_ANIMATED_EFFECTS") {
        return Some(fail(at, "Expanded animated effect limit exceeded"));
    }
    None
}

/// Where an expansion stands: the template it is in, and whether its nodes are already counted.
#[derive(Clone, Copy)]
struct Expansion<'s> {
    repeat_path: Option<&'s str>,
    outer: Option<&'s Scope>,
    template_counted: bool,
}

fn expansion_scope(node: &Raw, path: &str, data: &RepeatData<'_>, outer: Option<&Scope>) -> Option<Scope> {
    let field = node.get("repeat").and_then(|r| r.get("items")).and_then(|i| i.get("field")).is_some_and(Value::is_string);
    match outer {
        Some(outer) if field => Some(inner_scope(node, path, outer, 0)),
        _ => scope_of(node, path, data),
    }
}

/// One instance of a template: its item alone, with its source row. Built from the scope's parts,
/// so each instance copies one item and one row, never the whole scope (AutoMobile slices one row).
fn instance_scope(scope: &Scope, instance: usize) -> Scope {
    let item = scope.items.get(instance);
    let row = match &scope.source_items {
        Some(rows) => rows.get(instance).cloned(),
        None => item.map(|item| Value::Object(item.clone())),
    };
    Scope {
        path: scope.path.clone(),
        binding: scope.binding.clone(),
        items: item.cloned().into_iter().collect(),
        path_bound: scope.path_bound,
        outer_item: scope.outer_item.clone(),
        source_items: Some(row.into_iter().collect()),
        derived_fields: scope.derived_fields.clone(),
    }
}

/// Walks the expanded tree; an overflow inside a template is reported at its `repeat`.
fn expanded_errors(node: &Raw, path: &str, budget: &mut Budget, data: &RepeatData<'_>, at: Expansion<'_>) -> Failure {
    if !at.template_counted
        && let Some(error) = charge_expanded_node(node, path, budget, at.repeat_path.unwrap_or(path))
    {
        return Some(error);
    }
    let scope = expansion_scope(node, path, data, at.outer);
    let list = kind(node) == "list";
    let instances = match &scope {
        Some(scope) if list => scope.items.len().max(1),
        Some(scope) => scope.items.len(),
        None => 1,
    };
    let nested_path = format!("{path}.repeat");
    let repeat_path = if scope.is_some() { Some(nested_path.as_str()) } else { at.repeat_path };
    for instance in 0..instances {
        let single = scope.as_ref().map(|scope| instance_scope(scope, instance));
        let template_counted = if list { instance > 0 } else { scope.is_none() && at.template_counted };
        let next = Expansion { repeat_path, outer: single.as_ref().or(at.outer), template_counted };
        if let Some(error) = expanded_child_errors(node, path, budget, data, next) {
            return Some(error);
        }
    }
    None
}

/// One instance's children; a stack's screens each open their own screen budget.
fn expanded_child_errors(node: &Raw, path: &str, budget: &mut Budget, data: &RepeatData<'_>, at: Expansion<'_>) -> Failure {
    let stack = node.get("screens").is_some_and(Value::is_object);
    if stack {
        budget.screens.enter_stack();
    }
    let rows = format!("{path}.children[");
    let screens = format!("{path}.screens[");
    for (child_path, child) in children(node, path) {
        if kind(node) == "list" && at.template_counted && !child_path.starts_with(&rows) {
            continue;
        }
        let screen = stack && child_path.starts_with(&screens);
        if screen {
            budget.screens.enter_screen();
        }
        if let Some(error) = expanded_errors(child, &child_path, budget, data, at) {
            return Some(error);
        }
        if screen {
            budget.screens.exit_screen();
        }
    }
    if stack {
        budget.screens.exit_stack();
    }
    None
}

/// `repeatErrors`: the first repeat error in traversal order, then the expanded budgets.
pub(crate) fn repeat_errors(spec: &Value, data: &RepeatData<'_>) -> Failure {
    let root = object(spec.get("root"))?;
    let mut walk = Walk { data, cells: 0, total: 0 };
    if let Some(error) = template_errors(root, "root", &mut walk, None) {
        return Some(error);
    }
    let mut budget = Budget {
        screens: ScreenBudget::new(&contract().limits),
        effects: 0,
        animated_effects: 0,
        keyframe_nodes: 0,
        video_nodes: 0,
        loops: 0,
    };
    expanded_errors(root, "root", &mut budget, data, Expansion { repeat_path: None, outer: None, template_counted: false })
}

// ---- Key scopes for the state type checks ----

fn collect_scopes(node: &Raw, path: &str, scopes: &mut Vec<Scope>, data: &RepeatData<'_>, outer: Option<usize>) {
    let nested = node.get("repeat").and_then(|r| r.get("items")).and_then(|i| i.get("field")).is_some_and(Value::is_string);
    let own: Vec<Option<Scope>> = match outer {
        Some(outer) if nested => {
            let count = scopes[outer].items.len().max(1);
            (0..count).map(|index| Some(inner_scope(node, path, &scopes[outer], index))).collect()
        }
        _ => vec![scope_of(node, path, data)],
    };
    for scope in own {
        let inner = scope.map(|scope| {
            scopes.push(scope);
            scopes.len() - 1
        });
        for (child_path, child) in children(node, path) {
            collect_scopes(child, &child_path, scopes, data, inner.or(outer));
        }
    }
}

/// Every repeat scope of the tree, inner scopes once per outer item.
pub(crate) fn key_scopes(spec: &Value, data: &RepeatData<'_>) -> Vec<Scope> {
    let mut scopes = Vec::new();
    if let Some(root) = object(spec.get("root")) {
        collect_scopes(root, "root", &mut scopes, data, None);
    }
    scopes
}

/// The innermost repeat scopes whose template holds `path`.
pub(crate) fn applicable<'s>(scopes: &'s [Scope], path: &str) -> Vec<&'s Scope> {
    let matches: Vec<&Scope> = scopes.iter().filter(|s| path.starts_with(&format!("{}.children[", s.path))).collect();
    let deepest = matches.iter().map(|s| s.path.len()).max().unwrap_or(0);
    matches.into_iter().filter(|s| s.path.len() == deepest).collect()
}
