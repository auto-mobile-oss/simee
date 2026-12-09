//! The `strings` translation tables as the contract walk checks them: a `default` table, locale
//! tags, string keys, plural objects and forbidden placeholders. Ported from AutoMobile's
//! `prototypeStrings.ts` (`prototypeStringsTableError`).

use crate::contract::contract;
use crate::json::utf16_len;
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
