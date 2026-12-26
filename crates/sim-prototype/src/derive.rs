//! Derived values (`derive`), ported from AutoMobile's `prototypeDerive.ts`,
//! `prototypeDerivedValidation.ts` and `prototypeDerivedRepeatKeys.ts`: the raw values a `derive`
//! block computes from data, state and literals (collections filtered, sorted, limited and
//! reduced), and the checks AutoMobile runs on them after the layout checks: every derived read
//! names a declared value, fraction bounds are ordered, a repeat's `derived` source names a
//! collection without `reduce`, and a repeat's own `derive` names shadow no item field.
//!
//! Formatting is the device's: validation never reads a clock or a locale, so repeat templates
//! see a derived field as an empty string.

use crate::pointer::resolve_pointer;
use crate::template::{Raw, state_key};
use crate::validate::{Ctx, Failure, ValidationError, fail};
use serde_json::{Map, Value};
use std::cmp::Ordering;
use std::collections::BTreeSet;

/// The most source rows a collection reads.
const MAX_COLLECTION_ROWS: usize = 500;

fn object(value: Option<&Value>) -> Option<&Raw> {
    value.and_then(Value::as_object)
}

fn sortable(value: Option<&Value>) -> bool {
    match value {
        Some(Value::String(_)) => true,
        Some(Value::Number(n)) => n.as_f64().is_some_and(f64::is_finite),
        _ => false,
    }
}

/// Strings by code point, numbers by value, numbers before strings.
fn compare_values(left: &Value, right: &Value) -> f64 {
    match (left, right) {
        (Value::Number(a), Value::Number(b)) => a.as_f64().unwrap_or(0.0) - b.as_f64().unwrap_or(0.0),
        (Value::Number(_), _) => -1.0,
        (Value::String(a), Value::String(b)) => match a.cmp(b) {
            Ordering::Less => -1.0,
            Ordering::Equal => 0.0,
            Ordering::Greater => 1.0,
        },
        _ => 1.0,
    }
}

fn matches(item: &Raw, clause: &Raw, state: &Raw) -> bool {
    let left = clause.get("field").and_then(Value::as_str).and_then(|f| item.get(f));
    let operand = object(clause.get("value"));
    let right = match operand.and_then(|v| v.get("state")).and_then(Value::as_str) {
        Some(key) => state.get(key),
        None => operand.and_then(|v| v.get("value")),
    };
    let op = clause.get("op").and_then(Value::as_str).unwrap_or_default();
    if op == "contains" {
        return match (left, right) {
            (Some(Value::String(l)), Some(Value::String(r))) => l.to_lowercase().contains(&r.to_lowercase()),
            _ => false,
        };
    }
    let same_type =
        matches!((left, right), (Some(Value::Number(_)), Some(Value::Number(_))) | (Some(Value::String(_)), Some(Value::String(_))));
    if !same_type || !sortable(left) || !sortable(right) {
        return false;
    }
    let (Some(left), Some(right)) = (left, right) else { return false };
    let comparison = compare_values(left, right);
    match op {
        "eq" => comparison == 0.0,
        "neq" => comparison != 0.0,
        "gt" => comparison > 0.0,
        "gte" => comparison >= 0.0,
        "lt" => comparison < 0.0,
        "lte" => comparison <= 0.0,
        _ => false,
    }
}

/// Rows without a sortable value come last in either order, as both renderers put them.
fn compare_rows(a: &Raw, b: &Raw, sort: &Raw) -> Ordering {
    let field = sort.get("field").and_then(Value::as_str).unwrap_or_default();
    let (left, right) = (a.get(field), b.get(field));
    let (Some(l), Some(r)) = (left.filter(|_| sortable(left)), right.filter(|_| sortable(right))) else {
        return sortable(right).cmp(&sortable(left));
    };
    let order = compare_values(l, r).partial_cmp(&0.0).unwrap_or(Ordering::Equal);
    if sort.get("order").and_then(Value::as_str) == Some("desc") { order.reverse() } else { order }
}

fn collect(entry: &Raw, data: Option<&Value>, state: &Raw) -> Option<Value> {
    let collection = object(entry.get("collection"))?;
    let pointer = object(collection.get("of")).and_then(|of| of.get("data")).and_then(Value::as_str).unwrap_or_default();
    let source = data.and_then(|d| resolve_pointer(d, pointer)).and_then(Value::as_array);
    let clauses = collection.get("where").and_then(Value::as_array);
    let mut rows: Vec<&Raw> =
        source.map(|items| items.iter().take(MAX_COLLECTION_ROWS).filter_map(Value::as_object).collect()).unwrap_or_default();
    rows.retain(|item| clauses.into_iter().flatten().filter_map(Value::as_object).all(|clause| matches(item, clause, state)));
    if let Some(sort) = object(collection.get("sort")) {
        rows.sort_by(|a, b| compare_rows(a, b, sort));
    }
    // `1.0` is a whole number too, as in the other runtimes. The validator bounds the limit.
    if let Some(limit) = collection.get("limit").and_then(Value::as_f64).filter(|n| n.fract() == 0.0 && *n >= 0.0) {
        rows.truncate(limit as usize);
    }
    let Some(reduce) = object(entry.get("reduce")) else {
        return Some(Value::Array(rows.into_iter().map(|row| Value::Object(row.clone())).collect()));
    };
    let op = reduce.get("op").and_then(Value::as_str).unwrap_or_default();
    if op == "count" {
        return Some(Value::from(rows.len()));
    }
    let field = reduce.get("field").and_then(Value::as_str).unwrap_or_default();
    if op == "first" {
        return rows.first()?.get(field).cloned();
    }
    let numbers: Vec<f64> = rows.iter().filter_map(|row| row.get(field)?.as_f64()).filter(|n| n.is_finite()).collect();
    let result = match op {
        "sum" => numbers.iter().sum(),
        _ if numbers.is_empty() => 0.0,
        "min" => numbers.iter().copied().fold(f64::INFINITY, f64::min),
        _ => numbers.iter().copied().fold(f64::NEG_INFINITY, f64::max),
    };
    Some(serde_json::Number::from_f64(result).map_or(Value::Null, |n| {
        if result.fract() == 0.0 && result.abs() < 9.0e15 { Value::from(result as i64) } else { Value::Number(n) }
    }))
}

fn evaluate(entry: &Raw, data: Option<&Value>, state: &Raw) -> Option<Value> {
    if entry.contains_key("collection") {
        return collect(entry, data, state);
    }
    let of = object(entry.get("of"))?;
    if let Some(pointer) = of.get("data").and_then(Value::as_str) {
        return data.and_then(|d| resolve_pointer(d, pointer)).cloned();
    }
    if let Some(key) = of.get("state").and_then(Value::as_str) {
        return state.get(key).cloned();
    }
    of.get("value").cloned()
}

/// `derivePrototypeValues`: each entry's raw value; a missing one is absent from the map.
pub(crate) fn derive_values(spec: &Value) -> Map<String, Value> {
    let empty = Raw::new();
    let state = object(spec.get("state")).unwrap_or(&empty);
    let data = spec.get("data");
    object(spec.get("derive"))
        .into_iter()
        .flatten()
        .filter_map(|(name, entry)| Some((name.clone(), evaluate(entry.as_object()?, data, state)?)))
        .collect()
}

fn fraction_error(derive: Option<&Raw>, path: &str) -> Failure {
    for (name, raw) in derive.into_iter().flatten() {
        let format = object(raw.get("format"));
        for kind in ["number", "percent"] {
            let options = object(format.and_then(|f| f.get(kind)));
            let bound = |key: &str| options.and_then(|o| o.get(key)).and_then(Value::as_f64);
            if let (Some(min), Some(max)) = (bound("minFraction"), bound("maxFraction"))
                && min > max
            {
                return Some(fail(format!("{path}.{name}.format.{kind}.minFraction"), "minFraction cannot exceed maxFraction"));
            }
        }
    }
    None
}

fn unknown(name: &str) -> String {
    format!("Unknown derived value {}", crate::json::stringify(&Value::String(name.to_owned())))
}

/// `reduce: {op: "first"}`: one field of the first matching row, as it is in the data. No row, or
/// a row without the field, gives what a missing pointer gives: no value.
pub(crate) fn reads_first(entry: &Raw) -> bool {
    object(entry.get("reduce")).and_then(|r| r.get("op")).and_then(Value::as_str) == Some("first")
}

fn derived_repeat_source_error(source: Option<&Raw>, spec: &Value, at: &str) -> Failure {
    let name = source?.get("derived")?.as_str()?;
    let Some(entry) = object(spec.get("derive")).and_then(|d| object(d.get(name))) else {
        return Some(fail(at, unknown(name)));
    };
    (!entry.contains_key("collection") || (entry.contains_key("reduce") && !reads_first(entry)))
        .then(|| fail(at, "Repeat derived items must name a collection without reduce, or with op first"))
}

fn repeat_derived_error(node: &Raw, path: &str, spec: &Value, values: &Map<String, Value>) -> Failure {
    let repeat = object(node.get("repeat"));
    let entries = object(repeat.and_then(|r| r.get("derive")));
    if let Some(error) = fraction_error(entries, &format!("{path}.repeat.derive")) {
        return Some(error);
    }
    let source = object(repeat.and_then(|r| r.get("items")));
    if let Some(error) = derived_repeat_source_error(source, spec, &format!("{path}.repeat.items.derived")) {
        return Some(error);
    }
    let items = match source {
        Some(source) if source.get("path").is_some_and(Value::is_string) => {
            spec.get("data").and_then(|d| resolve_pointer(d, source.get("path")?.as_str()?))
        }
        Some(source) if source.get("derived").is_some_and(Value::is_string) => values.get(source.get("derived")?.as_str()?),
        _ => repeat.and_then(|r| r.get("items")),
    };
    let rows = items.and_then(Value::as_array)?;
    entries?
        .keys()
        .find(|name| rows.iter().any(|row| row.as_object().is_some_and(|r| r.contains_key(*name))))
        .map(|name| fail(format!("{path}.repeat.derive.{name}"), "Derived name collides with an item field"))
}

/// A derived condition or binding names a declared value, and so does each `{derived:name}`.
fn derived_read(value: &Value, at: &str, kind: &str, derived: &Raw) -> Failure {
    let text = value.as_str()?;
    if matches!(kind, "derivedCondition" | "derivedBinding") && !derived.contains_key(text) {
        return Some(fail(at, unknown(text)));
    }
    if kind == "text" {
        return crate::gates::placeholder_spans_where(text, "derived:", state_key)
            .into_iter()
            .find(|(name, _, _)| !derived.contains_key(name))
            .map(|(name, _, _)| fail(at, unknown(&name)));
    }
    None
}

/// `prototypeDerivedError`: the first derived read, fraction or repeat-derive error.
pub(crate) fn derived_errors(spec: &Value, ctx: &Ctx<'_>, values: &Map<String, Value>) -> Failure {
    let empty = Raw::new();
    let derived = object(spec.get("derive")).unwrap_or(&empty);
    if let Some(error) = fraction_error(Some(derived), "derive") {
        return Some(error);
    }
    for node in &ctx.nodes {
        let mut first: Option<ValidationError> = None;
        crate::fields::node_fields(node.value, &node.path, false, &mut |value, at, kind| {
            if first.is_none() {
                first = derived_read(value, at, kind, derived);
            }
        });
        if let Some(error) = first.or_else(|| repeat_derived_error(node.value, &node.path, spec, values)) {
            return Some(error);
        }
    }
    let mut first: Option<ValidationError> = None;
    crate::fields::handler_fields(spec, &mut |value, at, kind| {
        if first.is_none() && kind == "derivedBinding" {
            first = derived_read(value, at, kind, derived);
        }
    });
    first
}

/// A row's input to a derived key, or `None` when it is not a comparable scalar.
fn derived_key_input(constant: bool, item: &Raw, field: &str) -> Option<String> {
    if constant {
        return Some("constant".into());
    }
    match item.get(field)? {
        Value::String(s) => Some(format!("string:{s}")),
        Value::Bool(b) => Some(format!("boolean:{b}")),
        Value::Number(n) if n.as_f64().is_some_and(|f| f == 0.0 && f.is_sign_negative()) => Some("number:-0".into()),
        number @ Value::Number(_) => Some(format!("number:{}", crate::template::render_scalar(number))),
        _ => None,
    }
}

/// A derived key's string is formatted on the device, but one entry formats equal inputs to equal
/// strings, so two rows that feed it the same input always share a key.
pub(crate) fn derived_repeat_key_error(node: &Raw, items: &[Raw], derived_fields: &BTreeSet<String>, key: &str, path: &str) -> Failure {
    let repeat = object(node.get("repeat"));
    let of = object(object(repeat.and_then(|r| r.get("derive"))).and_then(|d| d.get(key))).and_then(|e| object(e.get("of")))?;
    if items.len() < 2 {
        return None;
    }
    let constant = of.contains_key("value");
    let field = of.get("item").and_then(Value::as_str);
    if !constant && field.is_none_or(|f| derived_fields.contains(f)) {
        return None;
    }
    let mut seen: Vec<(String, usize)> = Vec::new();
    for (index, item) in items.iter().enumerate() {
        let Some(input) = derived_key_input(constant, item, field.unwrap_or_default()) else { continue };
        if let Some((_, first)) = seen.iter().find(|(seen, _)| *seen == input) {
            let name = crate::json::stringify(&Value::String(key.to_owned()));
            return Some(fail(path, format!("Derived repeat key {name} has the same input for items {first} and {index}")));
        }
        seen.push((input, index));
    }
    None
}

/// A derive name that is also a field of an inner row would replace that field.
pub(crate) fn inner_derive_collision_error(node: &Raw, path: &str, rows: Option<&Value>) -> Failure {
    let rows = rows.and_then(Value::as_array)?;
    let derive = object(object(node.get("repeat")).and_then(|r| r.get("derive")))?;
    derive
        .keys()
        .find(|name| rows.iter().any(|row| row.as_object().is_some_and(|r| r.contains_key(*name))))
        .map(|name| fail(format!("{path}.repeat.derive.{name}"), "Derived name collides with an item field"))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    /// Equal by value: the fixtures write `3`, a reduction may give `3.0`.
    fn same(a: &Value, b: &Value) -> bool {
        match (a, b) {
            (Value::Number(a), Value::Number(b)) => a.as_f64() == b.as_f64(),
            (Value::Array(a), Value::Array(b)) => a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same(a, b)),
            (Value::Object(a), Value::Object(b)) => a.len() == b.len() && a.iter().all(|(k, a)| b.get(k).is_some_and(|b| same(a, b))),
            _ => a == b,
        }
    }

    /// The evaluation cases the Kotlin and Swift evaluators read too.
    #[test]
    fn the_shared_collection_cases_give_the_shared_values() {
        let path =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../ondevice/test/fixtures/prototype-spec/derive/collections.json");
        let cases: Vec<Value> = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let mut checked = 0;
        for case in cases.iter().filter(|c| c.get("expected").is_some()) {
            let spec = serde_json::json!({"derive": case["spec"]["derive"], "data": case["data"], "state": case["state"]});
            let values = derive_values(&spec);
            for (name, expected) in case["expected"].as_object().unwrap() {
                let value = values.get(name).unwrap_or(&Value::Null);
                assert!(same(expected, value), "{} {name}: {value} is not {expected}", case["name"]);
            }
            checked += 1;
        }
        assert!(checked > 10, "{checked} cases");
    }
}
