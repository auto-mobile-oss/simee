//! Placeholder binding for canned mock responses: `{params.id}`, `{query.q}` and `{body:/pointer}`,
//! the same placeholder family as specs and no expressions. A string that is exactly one
//! placeholder takes the bound value's type; a placeholder inside longer text is interpolated as
//! text. An unbound placeholder is `null` (exact) or empty (interpolated). A broadcast also binds
//! `{item}` and `{item:/pointer}`, the item a write stored; elsewhere those stay as written. Ported
//! from AutoMobile's `prototypeMockBinding.ts`.

use super::MockError;
use crate::json::{js_stringify, utf16_len};
use crate::pointer::resolve_pointer;
use serde_json::{Map, Value};
use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};

/// What a placeholder reads.
pub(super) struct BindingContext<'a> {
    pub params: &'a BTreeMap<String, String>,
    pub query: &'a BTreeMap<String, String>,
    pub body: Option<&'a Value>,
    /// The stored item of a collection write; only a broadcast has one.
    pub item: Option<&'a Value>,
}

/// The token of the placeholder that starts at byte `at` (a `{`), and the index just past its `}`.
/// `items` says whether `{item}` is one.
fn placeholder_at(text: &str, at: usize, items: bool) -> Option<(&str, usize)> {
    let rest = &text[at + 1..];
    let close = rest.find('}')?;
    let token = &rest[..close];
    // `[^{}\s]` for the query and body forms; an identifier for params.
    let plain = |t: &str| !t.is_empty() && !t.contains(|c: char| c == '{' || c.is_whitespace());
    let valid = if let Some(name) = token.strip_prefix("params.") {
        name.chars().next().is_some_and(|c| c.is_ascii_alphabetic()) && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    } else if let Some(name) = token.strip_prefix("query.") {
        plain(name)
    } else if let Some(pointer) = token.strip_prefix("body:/").or_else(|| token.strip_prefix("item:/").filter(|_| items)) {
        pointer.is_empty() || plain(pointer)
    } else if token == "item" {
        items
    } else {
        false
    };
    valid.then_some((token, at + 1 + close + 1))
}

/// Each `{token}` in `text`: its byte range and token, left to right.
fn placeholders(text: &str, items: bool) -> Vec<(usize, usize, &str)> {
    let mut found = Vec::new();
    let mut at = 0;
    while let Some(offset) = text[at..].find('{') {
        let start = at + offset;
        match placeholder_at(text, start, items) {
            Some((token, end)) => {
                found.push((start, end, token));
                at = end;
            }
            None => at = start + 1,
        }
    }
    found
}

fn lookup<'a>(token: &str, context: &'a BindingContext) -> Option<Cow<'a, Value>> {
    // Own entries only: `{query.toString}` is unbound.
    if let Some(name) = token.strip_prefix("params.") {
        return context.params.get(name).map(|text| Cow::Owned(Value::String(text.clone())));
    }
    if let Some(name) = token.strip_prefix("query.") {
        return context.query.get(name).map(|text| Cow::Owned(Value::String(text.clone())));
    }
    if token == "item" {
        return context.item.map(Cow::Borrowed);
    }
    if let Some(pointer) = token.strip_prefix("item:") {
        return resolve_pointer(context.item?, pointer).map(Cow::Borrowed);
    }
    let pointer = token.strip_prefix("body:")?;
    resolve_pointer(context.body?, pointer).map(Cow::Borrowed)
}

fn as_text(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(text)) => text.clone(),
        Some(other) => js_stringify(other),
    }
}

struct Binder<'a> {
    context: &'a BindingContext<'a>,
    limit: usize,
    left: i64,
    sizes: HashMap<String, usize>,
}

impl Binder<'_> {
    fn charge(&mut self, size: usize) -> Result<(), MockError> {
        self.left -= i64::try_from(size).unwrap_or(i64::MAX);
        if self.left < 0 {
            return Err(MockError::ResponseTooLarge { limit: self.limit });
        }
        Ok(())
    }

    fn bind(&mut self, entry: &Value) -> Result<Value, MockError> {
        match entry {
            Value::String(text) => self.bind_text(text),
            Value::Array(items) => {
                // Brackets and the commas between elements.
                self.charge(2 + items.len().saturating_sub(1))?;
                items.iter().map(|item| self.bind(item)).collect::<Result<Vec<_>, _>>().map(Value::Array)
            }
            Value::Object(members) => {
                // Braces and the commas between members.
                self.charge(2 + members.len().saturating_sub(1))?;
                let mut bound = Map::new();
                for (key, member) in members {
                    self.charge(utf16_len(key) + 3)?;
                    bound.insert(key.clone(), self.bind(member)?);
                }
                Ok(Value::Object(bound))
            }
            other => {
                self.charge(utf16_len(&js_stringify(other)))?;
                Ok(other.clone())
            }
        }
    }

    fn bind_text(&mut self, text: &str) -> Result<Value, MockError> {
        let found = placeholders(text, self.context.item.is_some());
        if let [(0, end, token)] = found.as_slice()
            && *end == text.len()
        {
            let bound = lookup(token, self.context).map_or(Value::Null, Cow::into_owned);
            // The size of a value bound by an exact placeholder is measured once per token.
            let size = match self.sizes.get(*token) {
                Some(size) => *size,
                None => {
                    let size = utf16_len(&js_stringify(&bound));
                    self.sizes.insert((*token).to_owned(), size);
                    size
                }
            };
            self.charge(size)?;
            return Ok(bound);
        }
        // Literal text only: each placeholder is charged for what it emits, not for its own syntax.
        let mut out = String::new();
        let mut at = 0;
        for (start, end, _) in &found {
            out.push_str(&text[at..*start]);
            at = *end;
        }
        out.push_str(&text[at..]);
        self.charge(utf16_len(&out))?;
        let mut bound = String::new();
        let mut at = 0;
        for (start, end, token) in found {
            bound.push_str(&text[at..start]);
            let emitted = as_text(lookup(token, self.context).as_deref());
            self.charge(utf16_len(&emitted))?;
            bound.push_str(&emitted);
            at = end;
        }
        bound.push_str(&text[at..]);
        Ok(Value::String(bound))
    }
}

/// Binds the placeholders in `value`. The output is charged against `limit` characters as it is
/// built, so a small body with many placeholders over a long query cannot expand to a huge string
/// before the response cap is checked: the first charge past the limit fails.
pub(super) fn bind_value(value: &Value, context: &BindingContext, limit: usize) -> Result<Value, MockError> {
    Binder { context, limit, left: i64::try_from(limit).unwrap_or(i64::MAX), sizes: HashMap::new() }.bind(value)
}

/// `decodeURIComponent`, or the text itself when it is not valid percent-encoding, so a
/// hand-typed path still matches.
pub(super) fn decode_component(segment: &str) -> String {
    if !segment.contains('%') {
        return segment.to_owned();
    }
    let bytes = segment.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] == b'%' {
            let hex = bytes
                .get(at + 1..at + 3)
                .and_then(|pair| std::str::from_utf8(pair).ok())
                .filter(|pair| pair.bytes().all(|b| b.is_ascii_hexdigit()));
            let Some(byte) = hex.and_then(|pair| u8::from_str_radix(pair, 16).ok()) else { return segment.to_owned() };
            out.push(byte);
            at += 3;
        } else {
            out.push(bytes[at]);
            at += 1;
        }
    }
    String::from_utf8(out).unwrap_or_else(|_| segment.to_owned())
}

/// Matches `/feed/:id` against a request path; the captured parameters, or `None` on a miss.
pub(super) fn match_path(pattern: &str, path: &str) -> Option<BTreeMap<String, String>> {
    let want: Vec<&str> = pattern.split('/').collect();
    let got: Vec<&str> = path.split('/').collect();
    if want.len() != got.len() {
        return None;
    }
    let mut params = BTreeMap::new();
    for (segment, actual) in want.iter().zip(&got) {
        if let Some(name) = segment.strip_prefix(':') {
            params.insert(name.to_owned(), decode_component(actual));
        } else if segment != actual {
            return None;
        }
    }
    Some(params)
}
