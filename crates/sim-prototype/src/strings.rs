//! The `strings` translation tables as the contract walk checks them (a `default` table, locale
//! tags, string keys, plural objects and forbidden placeholders), and the `{t:}` placeholders in
//! display text after it (`semantics`, `contentDescription`, known keys, plural counts). Ported
//! from AutoMobile's `prototypeStrings.ts` (`prototypeStringsTableError`, `prototypeStringsError`).
//! Members are scanned in authored order when the spec came as text (`order.rs`).

use crate::contract::contract;
use crate::json::utf16_len;
use crate::order::KeyOrder;
use crate::validate::{Failure, fail};
use serde_json::{Map, Value};
use std::collections::BTreeSet;

const CATEGORIES: [&str; 6] = ["zero", "one", "two", "few", "many", "other"];

/// `prototypeStringsTableError`: the first problem with the root `strings` tables.
pub(crate) fn table_error(value: &Value) -> Failure {
    let Some(tables) = value.as_object() else {
        return Some(fail("strings", "Expected string tables"));
    };
    if !tables.contains_key("default") {
        return Some(fail("strings", "Missing default string table"));
    }
    let c = contract();
    if tables.len() > c.limits.count("MAX_PROTOTYPE_STRING_LOCALES") {
        return Some(fail("strings", "String locale limit exceeded"));
    }
    let mut seen = BTreeSet::new();
    for (tag, table) in tables {
        let path = format!("strings.{tag}");
        if tag != "default" && !c.pattern_matches("localeTag", tag) {
            return Some(fail(path, "Invalid locale tag"));
        }
        if !seen.insert(tag.to_lowercase().replace('_', "-")) {
            return Some(fail(path, "Duplicate locale tag"));
        }
        if let Some(error) = string_table_error(table, &path) {
            return Some(error);
        }
    }
    None
}

fn translation_value_error(text: &Value, plural: bool, path: &str) -> Failure {
    let max = contract().limits.count("MAX_PROTOTYPE_STRING_LENGTH");
    let Some(text) = text.as_str().filter(|t| !t.is_empty() && utf16_len(t) <= max) else {
        return Some(fail(path, "Invalid translation string"));
    };
    let forbidden = ["{t:", "{data:", "{platform:"].iter().any(|token| text.contains(token)) || (!plural && text.contains("{#}"));
    forbidden.then(|| fail(path, "Forbidden translation placeholder"))
}

fn string_entry_error(entry: &Value, path: &str) -> Failure {
    let plural: Option<&Map<String, Value>> = entry.as_object();
    if !entry.is_string() && !plural.is_some_and(|p| p.contains_key("other") && p.keys().all(|k| CATEGORIES.contains(&k.as_str()))) {
        return Some(fail(path, "Invalid plural object"));
    }
    match plural {
        Some(plural) => plural.values().find_map(|text| translation_value_error(text, true, path)),
        None => translation_value_error(entry, false, path),
    }
}

fn string_table_error(table: &Value, path: &str) -> Failure {
    let Some(entries) = table.as_object() else {
        return Some(fail(path, "Expected string table"));
    };
    let c = contract();
    if entries.len() > c.limits.count("MAX_PROTOTYPE_STRING_KEYS") {
        return Some(fail(path, "String key limit exceeded"));
    }
    entries.iter().find_map(|(key, entry)| {
        let at = format!("{path}.{key}");
        if !c.pattern_matches("stringKey", key) {
            return Some(fail(at, "Invalid string key"));
        }
        string_entry_error(entry, &at)
    })
}

/// Members that hold data or other opaque JSON: never display text.
pub(crate) const OPAQUE: [&str; 13] =
    ["context", "data", "state", "assets", "theme", "storage", "value", "repeat", "payload", "body", "headers", "query", "strings"];
/// Display text members, bare or under their parent member (`semantics.label`).
const DISPLAY: [&str; 12] = [
    "text",
    "label",
    "placeholder",
    "headline",
    "title",
    "supportingText",
    "errorText",
    "supporting",
    "trailingText",
    "message",
    "semantics.label",
    "semantics.hint",
];

fn is_display(key: &str, parent: &str) -> bool {
    DISPLAY.contains(&key) || DISPLAY.iter().any(|d| d.strip_prefix(parent).and_then(|rest| rest.strip_prefix('.')) == Some(key))
}

/// One text a `{t:}` placeholder may sit in.
struct TextField<'a> {
    path: String,
    text: &'a str,
    content_description: bool,
}

/// `textFields`: a node's display text and `contentDescription` members, nested ones included,
/// skipping child nodes (walked as their own nodes) and opaque members.
fn scan_text<'a>(value: &'a Value, path: &str, parent: &str, order: &KeyOrder, fields: &mut Vec<TextField<'a>>) {
    match value {
        Value::Array(items) => {
            for (i, item) in items.iter().enumerate() {
                scan_text(item, &format!("{path}[{i}]"), parent, order, fields);
            }
        }
        Value::Object(object) => scan_members(object, path, parent, order, fields),
        _ => {}
    }
}

/// One `{t:key}` or `{t:key|count}` placeholder.
struct Translation<'a> {
    key: &'a str,
    count: Option<&'a str>,
}

/// `{t:key|count}` at the start of `text`: the placeholder and its length in bytes, or `None`
/// when it does not parse (`^\{t:([A-Za-z_][A-Za-z0-9_.-]{0,63})(?:\|(\{data:[^{}]+\}|[^{}]*))?\}`).
fn translation_at(text: &str) -> Option<(Translation<'_>, usize)> {
    let rest = text.strip_prefix("{t:")?;
    let bytes = rest.as_bytes();
    if !bytes.first().is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_') {
        return None;
    }
    let key_len = bytes.iter().take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-')).count();
    if key_len > 64 {
        return None;
    }
    let key = &rest[..key_len];
    let after = &rest[key_len..];
    if after.starts_with('}') {
        return Some((Translation { key, count: None }, 3 + key_len + 1));
    }
    let count_text = after.strip_prefix('|')?;
    let count_len = if let Some(inner) = count_text.strip_prefix("{data:") {
        let body = inner.bytes().take_while(|b| !matches!(b, b'{' | b'}')).count();
        (body > 0 && inner[body..].starts_with("}}")).then_some("{data:".len() + body + 1)?
    } else {
        let body = count_text.bytes().take_while(|b| !matches!(b, b'{' | b'}')).count();
        count_text[body..].starts_with('}').then_some(body)?
    };
    let count = &count_text[..count_len];
    Some((Translation { key, count: Some(count) }, 3 + key_len + 1 + count_len + 1))
}

/// `translations(text, strict)`: every placeholder, or `None` when one is malformed.
fn translations(text: &str) -> Option<Vec<Translation<'_>>> {
    let mut result = Vec::new();
    let mut cursor = 0;
    while let Some(found) = text[cursor..].find("{t:") {
        let start = cursor + found;
        let (use_, len) = translation_at(&text[start..])?;
        if let Some(count) = use_.count {
            let valid = match count.strip_prefix("{data:") {
                Some(pointer) => crate::pointer::is_data_pointer(&pointer[..pointer.len() - 1]),
                None => !count.is_empty() && count.len() <= 9 && count.bytes().all(|b| b.is_ascii_digit()),
            };
            if !valid {
                return None;
            }
        }
        result.push(use_);
        cursor = start + len;
    }
    Some(result)
}

fn string_field_error(field: &TextField<'_>, tables: Option<&Map<String, Value>>) -> Failure {
    if field.content_description {
        return Some(fail(&field.path, "Use semantics.label for string placeholders"));
    }
    let Some(tables) = tables else {
        return Some(fail(&field.path, "String placeholders require strings"));
    };
    let Some(uses) = translations(field.text) else {
        return Some(fail(&field.path, "Invalid string placeholder"));
    };
    let defaults = tables.get("default").and_then(Value::as_object);
    for use_ in uses {
        let Some(entry) = defaults.and_then(|d| d.get(use_.key)) else {
            return Some(fail(&field.path, format!("Unknown string key \"{}\"", use_.key)));
        };
        if !entry.is_string() && use_.count.is_none() {
            return Some(fail(&field.path, format!("String \"{0}\" is plural: write {{t:{0}|count}}", use_.key)));
        }
    }
    None
}

/// `prototypeStringsError`: empty `semantics` and a `semantics.label` beside
/// `contentDescription`, then every `{t:}` placeholder in display text against the default table.
pub(crate) fn strings_error(spec: &Value, nodes: &[crate::validate::Located<'_>], source: Option<&str>) -> Failure {
    for node in nodes {
        let semantics = node.value.get("semantics").and_then(Value::as_object);
        if semantics.is_some_and(Map::is_empty) {
            return Some(fail(format!("{}.semantics", node.path), "Expected at least one semantics field"));
        }
        if semantics.is_some_and(|s| s.contains_key("label")) && node.value.contains_key("contentDescription") {
            return Some(fail(format!("{}.semantics.label", node.path), "semantics.label conflicts with contentDescription"));
        }
    }
    let tables = spec.get("strings").and_then(Value::as_object);
    // The authored order matters only when one node holds two placeholders that could both fail;
    // it is read from the text then, after the walk has bounded the tree, and at most once.
    let mut order: Option<KeyOrder> = None;
    for (node, path) in crate::semantic::walk_nodes(spec) {
        let mut fields = Vec::new();
        scan_members(node, &path, "", &KeyOrder::new(), &mut fields);
        fields.retain(|f| f.text.contains("{t:"));
        if fields.len() > 1
            && let Some(text) = source
        {
            let order = order.get_or_insert_with(|| crate::order::key_order(text));
            fields.clear();
            scan_members(node, &path, "", order, &mut fields);
            fields.retain(|f| f.text.contains("{t:"));
        }
        if let Some(error) = fields.iter().find_map(|f| string_field_error(f, tables)) {
            return Some(error);
        }
    }
    None
}

fn scan_members<'a>(object: &'a Map<String, Value>, path: &str, parent: &str, order: &KeyOrder, fields: &mut Vec<TextField<'a>>) {
    for (key, child) in members(object, path, order) {
        if OPAQUE.contains(&key.as_str()) || matches!(key.as_str(), "child" | "children" | "screens") {
            continue;
        }
        let at = format!("{path}.{key}");
        match child {
            Value::String(text) if is_display(key, parent) || key == "contentDescription" => {
                fields.push(TextField { path: at, text, content_description: key == "contentDescription" });
            }
            _ => scan_text(child, &at, key, order, fields),
        }
    }
}

/// An object's members as authored when the order table knows the object, sorted otherwise.
fn members<'a>(object: &'a Map<String, Value>, path: &str, order: &KeyOrder) -> Vec<(&'a String, &'a Value)> {
    match order.get(path) {
        Some(keys) if keys.len() == object.len() => keys.iter().filter_map(|key| object.get_key_value(key)).collect(),
        _ => object.iter().collect(),
    }
}
