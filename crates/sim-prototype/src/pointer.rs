//! RFC 6901 pointers into a prototype's `/data` document.

use crate::contract::contract;
use crate::json::utf16_len;

/// A pointer relative to data; the whole-document empty pointer is excluded.
pub fn is_data_pointer(text: &str) -> bool {
    let c = contract();
    !text.is_empty() && utf16_len(text) <= c.limits.count("MAX_PROTOTYPE_DATA_POINTER_LENGTH") && c.pattern_matches("pointer", text)
}

/// The unescaped reference tokens of a data pointer; none for an invalid pointer.
pub fn pointer_tokens(pointer: &str) -> Vec<String> {
    if !is_data_pointer(pointer) {
        return Vec::new();
    }
    pointer[1..].split('/').map(|token| token.replace("~1", "/").replace("~0", "~")).collect()
}

/// The array index a token names (`0`, or digits without a leading zero).
pub fn array_index(token: &str) -> Option<usize> {
    let digits = !token.is_empty() && token.bytes().all(|b| b.is_ascii_digit());
    let canonical = token == "0" || !token.starts_with('0');
    if digits && canonical { token.parse().ok() } else { None }
}

/// The value a data pointer names; `None` when it is missing or the pointer is invalid.
pub fn resolve_pointer<'a>(data: &'a serde_json::Value, pointer: &str) -> Option<&'a serde_json::Value> {
    if !is_data_pointer(pointer) {
        return None;
    }
    let mut value = data;
    for token in pointer_tokens(pointer) {
        value = match value {
            serde_json::Value::Array(items) => items.get(array_index(&token)?)?,
            serde_json::Value::Object(map) => map.get(&token)?,
            _ => return None,
        };
    }
    Some(value)
}
