//! JSON helpers with JavaScript semantics where the contract depends on them: UTF-16 string
//! length and ordering, `JSON.stringify` sizes, structural equality and strict decoding.

use serde_json::Value;
use std::cmp::Ordering;

/// `String.prototype.length`: UTF-16 code units.
pub fn utf16_len(text: &str) -> usize {
    text.chars().map(char::len_utf16).sum()
}

/// The default `Array.prototype.sort` order of strings: UTF-16 code units.
pub fn cmp_utf16(a: &str, b: &str) -> Ordering {
    a.encode_utf16().cmp(b.encode_utf16())
}

/// Compact JSON text of a value, as `JSON.stringify`.
pub fn stringify(value: &Value) -> String {
    serde_json::to_string(value).unwrap_or_default()
}

/// `JSON.stringify` for comparing values: numbers are written by value as JavaScript writes them
/// (`240.0` is `240`, `-0` is `0`), so two spellings of one number compare equal.
pub fn js_stringify(value: &Value) -> String {
    match value {
        // `-0` writes as `0`, like every other zero.
        Value::Number(n) => n.as_f64().map_or_else(|| n.to_string(), |f| (f + 0.0).to_string()),
        Value::Array(items) => format!("[{}]", items.iter().map(js_stringify).collect::<Vec<_>>().join(",")),
        Value::Object(map) => {
            let members: Vec<String> =
                map.iter().map(|(k, v)| format!("{}:{}", stringify(&Value::String(k.clone())), js_stringify(v))).collect();
            format!("{{{}}}", members.join(","))
        }
        other => stringify(other),
    }
}

/// `Buffer.byteLength(JSON.stringify(value))`.
pub fn json_bytes(value: &Value) -> usize {
    stringify(value).len()
}

/// A plain-object member, or `None` when the value is not an object.
pub fn object(value: &Value) -> Option<&serde_json::Map<String, Value>> {
    value.as_object()
}

/// The path of an object member: `a.b` when the key is an identifier, `a["b-c"]` otherwise.
pub fn key_path(path: &str, key: &str) -> String {
    if is_path_key(key) {
        if path.is_empty() { key.to_owned() } else { format!("{path}.{key}") }
    } else {
        let base = if path.is_empty() { "$" } else { path };
        format!("{base}[{}]", stringify(&Value::String(key.to_owned())))
    }
}

fn is_path_key(key: &str) -> bool {
    let mut chars = key.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_') && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// JSON equality that ignores object key order and compares numbers by value.
pub fn json_equal(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Number(a), Value::Number(b)) => a.as_f64() == b.as_f64(),
        (Value::Array(a), Value::Array(b)) => a.len() == b.len() && a.iter().zip(b).all(|(x, y)| json_equal(x, y)),
        (Value::Object(a), Value::Object(b)) => a.len() == b.len() && a.iter().all(|(key, x)| b.get(key).is_some_and(|y| json_equal(x, y))),
        _ => left == right,
    }
}

/// The contract's cost of a JSON value: 32 bytes per finite number so lexical spellings cannot
/// change acceptance between decoders. `None` past `max_depth` or for a value with no cost.
pub fn json_cost(value: &Value, depth: usize, max_depth: usize) -> Option<usize> {
    if depth > max_depth {
        return None;
    }
    Some(match value {
        Value::Null => 4,
        Value::Number(n) => {
            if n.as_f64().is_some_and(f64::is_finite) {
                32
            } else {
                return None;
            }
        }
        Value::String(_) | Value::Bool(_) => json_bytes(value),
        Value::Array(items) => {
            let mut sum = 2 + items.len().saturating_sub(1);
            for item in items {
                sum += json_cost(item, depth + 1, max_depth)?;
            }
            sum
        }
        Value::Object(map) => {
            let mut sum = 2 + map.len().saturating_sub(1);
            for (key, child) in map {
                sum += json_bytes(&Value::String(key.clone())) + 1;
                sum += json_cost(child, depth + 1, max_depth)?;
            }
            sum
        }
    })
}

const MAX_JSON_NESTING: usize = 128;

/// Why a document is not strict JSON.
#[derive(Debug, PartialEq, Eq)]
pub struct StrictJsonError;

/// Decodes `input` like the contract's hosts do: JSON grammar, plus no duplicate member names,
/// no lone surrogate escapes, no number outside the finite range and nesting of at most 128. One
/// leading byte-order mark is allowed.
pub fn parse_strict(input: &str) -> Result<Value, StrictJsonError> {
    let source = input.strip_prefix('\u{feff}').unwrap_or(input);
    preflight(source)?;
    serde_json::from_str(source).map_err(|_| StrictJsonError)
}

fn preflight(source: &str) -> Result<(), StrictJsonError> {
    let bytes = source.as_bytes();
    // One entry per open container: the member names seen so far, or `None` for an array.
    let mut stack: Vec<Option<std::collections::HashSet<String>>> = Vec::new();
    let mut cursor = 0;
    while cursor < bytes.len() {
        let byte = bytes[cursor];
        cursor += 1;
        match byte {
            b'"' => {
                let start = cursor - 1;
                while cursor < bytes.len() {
                    let next = bytes[cursor];
                    cursor += 1;
                    if next == b'\\' {
                        cursor += 1;
                    } else if next == b'"' {
                        break;
                    }
                }
                let end = cursor.min(bytes.len());
                let token: String = serde_json::from_str(&source[start..end]).map_err(|_| StrictJsonError)?;
                let mut after = cursor;
                while after < bytes.len() && matches!(bytes[after], b' ' | b'\r' | b'\n' | b'\t') {
                    after += 1;
                }
                if bytes.get(after) == Some(&b':')
                    && let Some(Some(keys)) = stack.last_mut()
                    && !keys.insert(token)
                {
                    return Err(StrictJsonError);
                }
            }
            b'{' | b'[' => {
                stack.push((byte == b'{').then(std::collections::HashSet::new));
                if stack.len() > MAX_JSON_NESTING {
                    return Err(StrictJsonError);
                }
            }
            b'}' | b']' => {
                stack.pop();
            }
            b'-' | b'0'..=b'9' => {
                let start = cursor - 1;
                while cursor < bytes.len() && !matches!(bytes[cursor], b' ' | b'\r' | b'\n' | b'\t' | b',' | b']' | b'}' | b':') {
                    cursor += 1;
                }
                let finite = source[start..cursor].parse::<f64>().is_ok_and(f64::is_finite);
                if !finite {
                    return Err(StrictJsonError);
                }
            }
            _ => {}
        }
    }
    Ok(())
}
