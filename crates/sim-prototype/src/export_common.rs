//! What the native exports (Compose, SwiftUI) share: names derived from the spec, the number and
//! color parsers, and the kinds of state values. Nothing here knows a target language's syntax.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

/// Deepest node nesting rendered; a deeper node is left out with a warning. The contract's own
/// limit is far lower, this only bounds a caller that skipped validation.
pub(crate) const MAX_DEPTH: usize = 64;

/// Largest magnitude a number literal is written for; a spec past it is warned about.
pub(crate) const MAX_NUMBER: f64 = 1e9;

/// `PascalCase` from the ASCII letters and digits of `id`; `Prototype` when none is left or the
/// first would be a digit.
pub(crate) fn pascal(id: &str) -> String {
    let mut out = String::new();
    let mut upper = true;
    for c in id.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(if upper { c.to_ascii_uppercase() } else { c });
            upper = false;
        } else {
            upper = true;
        }
    }
    if out.is_empty() || out.starts_with(|c: char| c.is_ascii_digit()) {
        out.insert_str(0, "Prototype");
    }
    out
}

/// Text safe inside a `//` comment and a warning: ASCII letters, digits and `_-. ` only.
pub(crate) fn comment_text(s: &str) -> String {
    s.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | ' ') { c } else { '?' }).take(120).collect()
}

/// A number literal body: finite, within `MAX_NUMBER`, no exponent.
pub(crate) fn number(n: f64) -> Option<String> {
    (n.is_finite() && n.abs() <= MAX_NUMBER)
        .then(|| if n.fract() == 0.0 && n.abs() < 1e15 { format!("{}", n as i64) } else { format!("{n}") })
}

/// `#RRGGBB` or `#AARRGGBB` as `[alpha, red, green, blue]`; anything else is `None`.
pub(crate) fn argb(s: &str) -> Option<[u8; 4]> {
    let digits = s.strip_prefix('#')?;
    if !digits.chars().all(|c| c.is_ascii_hexdigit()) || !matches!(digits.len(), 6 | 8) {
        return None;
    }
    let mut bytes = (0..digits.len()).step_by(2).filter_map(|i| u8::from_str_radix(&digits[i..i + 2], 16).ok());
    let mut next = || bytes.next();
    if digits.len() == 6 { Some([0xFF, next()?, next()?, next()?]) } else { Some([next()?, next()?, next()?, next()?]) }
}

/// An identifier per state key: `s_` and the key's ASCII letters, digits and `_` (anything else
/// becomes `_`), collisions numbered. The prefix keeps every name clear of a keyword.
pub(crate) fn state_idents(spec: &Value) -> BTreeMap<String, String> {
    let mut state = BTreeMap::new();
    let mut used = BTreeSet::new();
    let Some(keys) = spec.get("state").and_then(Value::as_object) else { return state };
    for key in keys.keys() {
        let mut ident: String = std::iter::once("s_".to_owned())
            .chain(key.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' { c.to_string() } else { "_".to_owned() }))
            .collect();
        let base = ident.clone();
        let mut n = 2;
        while !used.insert(ident.clone()) {
            ident = format!("{base}_{n}");
            n += 1;
        }
        state.insert(key.clone(), ident);
    }
    state
}

/// The type a JSON state value or action value maps to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Bool,
    Int,
    Float,
    String,
}

/// `None` for null, arrays, objects and numbers past `MAX_NUMBER` (no literal is written).
pub(crate) fn kind_of(v: &Value) -> Option<Kind> {
    match v {
        Value::Bool(_) => Some(Kind::Bool),
        Value::String(_) => Some(Kind::String),
        Value::Number(n) if n.as_f64().is_some_and(|f| f.abs() > MAX_NUMBER) => None,
        Value::Number(n) if n.is_i64() => Some(Kind::Int),
        Value::Number(_) => Some(Kind::Float),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn colors_parse_to_bytes() {
        assert_eq!(argb("#2255cc"), Some([0xFF, 0x22, 0x55, 0xCC]));
        assert_eq!(argb("#80FF0000"), Some([0x80, 0xFF, 0, 0]));
        assert_eq!(argb("#12345"), None);
        assert_eq!(argb("2255CC"), None);
        assert_eq!(argb("#22 5CC"), None);
        assert_eq!(argb("#+22+55"), None);
    }

    #[test]
    fn state_identifiers_never_collide() {
        let ids = state_idents(&json!({ "state": { "a-b": 1, "a_b": 2, "a.b": 3, "class": 4 } }));
        let set: BTreeSet<&String> = ids.values().collect();
        assert_eq!(set.len(), 4);
        assert_eq!(ids["class"], "s_class");
    }
}
