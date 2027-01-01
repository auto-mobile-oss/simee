//! `identity`'s `table_hash` (#5971): a hash of what the methods take and answer, so a client generated
//! from the method table can tell that a server has another one.
//!
//! It is the sum of a hash per method ([`method_hashes`]). A generated client carries those, one a
//! line, and adds them up: a hash of the whole table in a committed file would make every two open
//! changes to the table conflict.
//!
//! A method's hash covers its name and its two schemas without the descriptions: a reworded help text is the
//! same table. The schemas are written with their keys and sets sorted, so neither the order fields
//! are listed in nor a build's `serde_json` features change it. `identity`'s `build` hashes the raw
//! texts instead, help included, because a CLI and a server must be the same build.
use std::fmt::Write as _;
use std::sync::OnceLock;

use serde_json::{Value, json};

use crate::{METHODS, input_schema, output_schema};

/// Each method and its hash, in `METHODS`' order.
pub fn method_hashes() -> &'static [(&'static str, u64)] {
    crate::table::register_table();
    static HASHES: OnceLock<Vec<(&str, u64)>> = OnceLock::new();
    HASHES.get_or_init(|| {
        let hash = |name| of_method(name, &input_schema(name).unwrap_or_default(), &output_schema(name).unwrap_or_default());
        METHODS.iter().map(|(name, ..)| (*name, hash(name))).collect()
    })
}

/// The table's hash as `identity` answers it: the methods' hashes added up, 16 hex digits.
pub fn table_hash() -> String {
    sum(method_hashes().iter().map(|(_, hash)| *hash))
}

fn sum(hashes: impl Iterator<Item = u64>) -> String {
    format!("{:016x}", hashes.fold(0, u64::wrapping_add))
}

/// The `identity` method's answer: this process's, and the table's hash. The hash isn't in [`crate::identity`]
/// because every CLI command reads that one, and building every schema takes milliseconds.
pub(crate) fn identity() -> Value {
    let mut identity = crate::identity().clone();
    identity["table_hash"] = json!(table_hash());
    identity
}

fn of_method(name: &str, input: &Value, output: &Value) -> u64 {
    let mut text = name.to_owned();
    for schema in [input, output] {
        text.push('\n');
        write_schema(schema, &mut text);
    }
    // FNV-1a, then a mix, so that adding the hashes up keeps every bit of each.
    let mut h = text.bytes().fold(0xcbf2_9ce4_8422_2325, |h: u64, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3));
    h = (h ^ (h >> 33)).wrapping_mul(0xff51_afd7_ed55_8ccd);
    h ^ (h >> 33)
}

/// `schema` as text: keys sorted, the lists too (`type`, `enum`, `required` and `anyOf` are sets), the
/// keywords that are only for a reader left out.
fn write_schema(schema: &Value, out: &mut String) {
    match schema {
        Value::Object(keywords) => {
            let mut keywords: Vec<_> =
                keywords.iter().filter(|(k, v)| !(v.is_string() && ["description", "title"].contains(&k.as_str()))).collect();
            keywords.sort_by_key(|(k, _)| *k);
            out.push('{');
            for (key, value) in keywords {
                let _ = write!(out, "{key:?}:");
                write_schema(value, out);
                out.push(',');
            }
            out.push('}');
        }
        Value::Array(items) => {
            let written = |item| {
                let mut text = String::new();
                write_schema(item, &mut text);
                text
            };
            let mut items: Vec<String> = items.iter().map(written).collect();
            items.sort();
            let _ = write!(out, "[{}]", items.join(","));
        }
        other => {
            let _ = write!(out, "{other}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_hash_is_of_what_a_method_takes_and_answers() {
        let input = json!({"type": "object", "properties": {"a": {"type": "string", "enum": ["x", "y"], "description": "one"}, "b": {"type": "integer"}},
            "required": ["a", "b"]});
        let same: Value = serde_json::from_str(
            r#"{"required": ["b", "a"], "properties": {"b": {"type": "integer"}, "a": {"description": "reworded", "enum": ["y", "x"], "type": "string"}}, "type": "object"}"#,
        )
        .expect("json");
        let output = json!({"type": "object", "properties": {"description": {"type": "string"}}});
        let hash = of_method("m", &input, &output);
        assert_eq!(of_method("m", &same, &output), hash, "order and wording don't count");
        let mut number = input.clone();
        number["properties"]["b"]["type"] = json!("number");
        let nothing = json!({"type": "object", "properties": {}});
        for (what, other) in [
            ("a renamed method", of_method("n", &input, &output)),
            ("a parameter's type", of_method("m", &number, &output)),
            ("a result's key, though it is named `description`", of_method("m", &input, &nothing)),
            ("the two schemas swapped", of_method("m", &output, &input)),
        ] {
            assert_ne!(other, hash, "{what}");
        }
        // Pinned: a client made on one machine is compared with a server built on another.
        assert_eq!(of_method("m", &json!({"type": "object"}), &json!({"type": "null"})), PINNED);
    }
    const PINNED: u64 = 0x864a_2754_f446_590e;

    #[test]
    fn the_tables_hash_is_the_sum_of_its_methods_in_any_order() {
        crate::table::register_table();
        let hashes: Vec<u64> = method_hashes().iter().map(|(_, h)| *h).collect();
        assert_eq!(hashes.len(), METHODS.len());
        assert_eq!(hashes.iter().collect::<std::collections::BTreeSet<_>>().len(), METHODS.len(), "two methods have one hash");
        assert_eq!(sum(hashes.iter().rev().copied()), table_hash());
        assert_ne!(sum(hashes.iter().skip(1).copied()), table_hash());
        let identity = identity();
        assert_eq!(identity["table_hash"], json!(table_hash()));
        assert!(crate::outputs::conforms(&output_schema("identity").expect("schema"), &identity), "{identity}");
    }
}
