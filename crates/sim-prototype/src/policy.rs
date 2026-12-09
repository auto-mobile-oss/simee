//! Policy checks that run after the cross-node rules: secure storage (`storage.secure` and where
//! its keys may flow) and, for a spec shipped in a library, the host-only features and secure
//! values (`secure` text fields) that may not reach a request, an action payload or storage.
//!
//! The reference validator is not in this repository: the rules, paths and messages here are the
//! ones the shared corpus's `secure-storage-*` and `strict-library-*` fixtures name. A flow no
//! fixture shows (for example a secure key inside a notification payload) is not judged yet.

use crate::json::key_path;
use crate::validate::{Ctx, Failure, Located, ValidationOptions, fail};
use serde_json::{Map, Value};

const REQUEST: &str = "Secure value cannot be bound into a request";
const PAYLOAD: &str = "Secure value cannot be bound into an action payload";

/// Runs the secure storage checks, then the library checks when the spec ships in a library.
pub(crate) fn errors(spec: &Value, ctx: &Ctx<'_>, options: &ValidationOptions) -> Failure {
    secure_storage_errors(spec, ctx).or_else(|| if options.library { library_errors(spec, ctx) } else { None })
}

/// A state key as authored: literal text with `{...}` placeholders standing for any text.
struct Key {
    pieces: Vec<String>,
}

impl Key {
    fn parse(text: &str) -> Key {
        let mut pieces = vec![String::new()];
        let chars: Vec<char> = text.chars().collect();
        let mut at = 0;
        while at < chars.len() {
            match balanced(&chars, at) {
                Some(end) => {
                    pieces.push(String::new());
                    at = end + 1;
                }
                None => {
                    pieces.last_mut().expect("a piece").push(chars[at]);
                    at += 1;
                }
            }
        }
        Key { pieces }
    }

    fn literal(&self) -> Option<&str> {
        (self.pieces.len() == 1).then(|| self.pieces[0].as_str())
    }

    /// Whether some state key both keys can name.
    fn overlaps(&self, other: &Key) -> bool {
        match (self.literal(), other.literal()) {
            (Some(a), Some(b)) => a == b,
            (Some(text), None) => other.matches(text),
            (None, Some(text)) => self.matches(text),
            (None, None) => {
                let (a, b) = (&self.pieces, &other.pieces);
                let (first, last) = (a.len() - 1, b.len() - 1);
                (a[0].starts_with(&b[0]) || b[0].starts_with(&a[0])) && (a[first].ends_with(&b[last]) || b[last].ends_with(&a[first]))
            }
        }
    }

    /// Whether a placeholder-free text is one of the keys this one names.
    fn matches(&self, text: &str) -> bool {
        let (first, rest) = self.pieces.split_first().expect("a piece");
        let Some(mut remaining) = text.strip_prefix(first.as_str()) else { return false };
        let Some((last, middle)) = rest.split_last() else { return remaining.is_empty() };
        for piece in middle {
            let Some(found) = remaining.find(piece.as_str()) else { return false };
            remaining = &remaining[found + piece.len()..];
        }
        remaining.ends_with(last.as_str())
    }
}

/// The index of the `}` closing the `{` at `open`, or `None` when it is not a balanced opener.
fn balanced(chars: &[char], open: usize) -> Option<usize> {
    if chars.get(open) != Some(&'{') {
        return None;
    }
    let mut depth = 0usize;
    for (offset, c) in chars[open..].iter().enumerate() {
        match c {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(open + offset);
                }
            }
            _ => {}
        }
    }
    None
}

/// The `{name}` placeholders of a text, outermost first; an unbalanced `{` is plain text.
fn placeholders(text: &str) -> Vec<Key> {
    let chars: Vec<char> = text.chars().collect();
    let mut found = Vec::new();
    let mut at = 0;
    while at < chars.len() {
        match balanced(&chars, at) {
            Some(end) => {
                found.push(Key::parse(&chars[at + 1..end].iter().collect::<String>()));
                at = end + 1;
            }
            None => at += 1,
        }
    }
    found
}

/// The secure keys a spec names, each with the name its messages use.
struct Secure {
    keys: Vec<(Key, String)>,
}

impl Secure {
    /// The name of the secure key a state key may be, if any.
    fn named(&self, key: &Key) -> Option<&str> {
        self.keys.iter().find(|(secure, _)| secure.overlaps(key)).map(|(_, name)| name.as_str())
    }

    /// The first secure key a value reads, in authored order: a `{state: key}` binding or a
    /// `{key}` placeholder in a text. `suffix` is appended to a binding's path.
    fn read_by(&self, value: &Value, path: &str, suffix: &str, texts: bool) -> Option<(String, String)> {
        match value {
            Value::String(text) if texts => {
                let name = placeholders(text).iter().find_map(|key| self.named(key))?;
                Some((path.to_owned(), name.to_owned()))
            }
            Value::Array(items) => {
                items.iter().enumerate().find_map(|(i, item)| self.read_by(item, &format!("{path}[{i}]"), suffix, texts))
            }
            Value::Object(members) => {
                if let Some(Value::String(key)) = members.get("state")
                    && let Some(name) = self.named(&Key::parse(key))
                {
                    return Some((format!("{path}{suffix}"), name.to_owned()));
                }
                members
                    .iter()
                    .filter(|(name, _)| name.as_str() != "state")
                    .find_map(|(name, member)| self.read_by(member, &key_path(path, name), suffix, texts))
            }
            _ => None,
        }
    }
}

fn is_type(node: &Map<String, Value>, name: &str) -> bool {
    node.get("type").and_then(Value::as_str) == Some(name)
}

fn requires_platform(spec: &Value, module: &str) -> bool {
    spec.get("requires")
        .and_then(|r| r.get("platform"))
        .and_then(Value::as_array)
        .is_some_and(|modules| modules.iter().any(|m| m.as_str() == Some(module)))
}

/// `storage.secure` names string state keys, needs the module, and stays out of `storage.keys`;
/// a secure key never rides in a request, an emit context or a derived copy into `/data`.
fn secure_storage_errors(spec: &Value, ctx: &Ctx<'_>) -> Failure {
    let storage = spec.get("storage").and_then(Value::as_object)?;
    let listed = |name: &str| -> Vec<&str> {
        storage.get(name).and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default()
    };
    let (secure, keys) = (listed("secure"), listed("keys"));
    let state = spec.get("state").and_then(Value::as_object);
    if !secure.is_empty() && !requires_platform(spec, "secureStorage") {
        return Some(fail("storage.secure", "Secure storage keys need the secureStorage platform module"));
    }
    for (index, entry) in secure.iter().enumerate() {
        let at = format!("storage.secure[{index}]");
        let Some(name) = entry.strip_prefix("state:") else {
            return Some(fail(at, "Secure storage keys must be state keys"));
        };
        match state.and_then(|s| s.get(name)) {
            None => return Some(fail(at, format!("Secure storage key {entry} is not declared in state"))),
            Some(value) if !value.is_string() => return Some(fail(at, format!("Secure storage key {entry} must hold a string"))),
            Some(_) => {}
        }
        if keys.contains(entry) {
            return Some(fail(at, format!("Secure storage key {entry} cannot also be in storage.keys")));
        }
    }
    if let Some(Value::Object(auth)) = storage.get("secureAuth") {
        for name in auth.keys() {
            let at = key_path("storage.secureAuth", name);
            if !secure.contains(&name.as_str()) {
                return Some(fail(at, format!("secureAuth key {name} is not in storage.secure")));
            }
            if !requires_platform(spec, "biometric") {
                return Some(fail(at, "secureAuth needs the biometric platform module"));
            }
        }
    }
    let table = Secure { keys: secure.iter().filter_map(|e| Some((Key::parse(e.strip_prefix("state:")?), (*e).to_owned()))).collect() };
    if table.keys.is_empty() {
        return None;
    }
    let derived = spec.get("derive").and_then(Value::as_object);
    for Located { value, path } in &ctx.actions {
        let kind = value.get("type").and_then(Value::as_str).unwrap_or_default();
        let hit = match kind {
            "request" if value.get("allowSecureInRequest").and_then(Value::as_bool) != Some(true) => {
                ["url", "headers", "query", "body"].iter().find_map(|field| {
                    let (at, name) = table.read_by(value.get(*field)?, &key_path(path, field), "", true)?;
                    Some(fail(at, format!("Secure storage key {name} cannot be sent in a request without allowSecureInRequest")))
                })
            }
            "emit" => value
                .get("context")
                .and_then(|c| table.read_by(c, &key_path(path, "context"), "", false))
                .map(|(at, name)| fail(at, format!("Secure storage key {name} cannot be sent in an emit context"))),
            "setData" | "appendData" => {
                let copy = value.get("value").and_then(|v| v.get("derived")).and_then(Value::as_str);
                let source = copy.and_then(|name| derived?.get(name)?.get("of"));
                source
                    .and_then(|of| table.read_by(of, "", "", false))
                    .map(|(_, name)| fail(key_path(path, "value"), format!("Secure storage key {name} cannot be copied into data")))
            }
            _ => None,
        };
        if hit.is_some() {
            return hit;
        }
    }
    None
}

/// What a library may not do: outlive its host, run in the system layer, call through the host,
/// or let a `secure` text field's value reach a request, an action payload or storage.
fn library_errors(spec: &Value, ctx: &Ctx<'_>) -> Failure {
    let window = spec.get("window");
    if window.and_then(|w| w.get("persistence")).and_then(Value::as_str) == Some("device") {
        return Some(fail("window.persistence", "A library cannot persist its window on the device"));
    }
    if window.and_then(|w| w.get("layer")).and_then(Value::as_str) == Some("system") {
        return Some(fail("window.layer", "A library cannot use the system layer"));
    }
    let channels = spec.get("channels").and_then(Value::as_object);
    let host = |value: &Map<String, Value>, path: &str| {
        (value.get("via").and_then(Value::as_str) == Some("host"))
            .then(|| fail(key_path(path, "via"), "Host requests are unavailable in a library"))
    };
    for Located { value, path } in &ctx.actions {
        if is_type(value, "request")
            && let Some(error) = host(value, path)
        {
            return Some(error);
        }
    }
    for (name, channel) in channels.into_iter().flatten() {
        if let Some(error) = channel.as_object().and_then(|c| host(c, &key_path("channels", name))) {
            return Some(error);
        }
    }
    if let Some(error) = derived_key_error(ctx) {
        return Some(error);
    }
    let secure = secure_fields(ctx)?;
    for Located { value, path } in &ctx.nodes {
        if is_type(value, "webView")
            && let Some(url) = value.get("url")
            && let Some((at, _)) = secure.read_by(url, &key_path(path, "url"), ".state", true)
        {
            return Some(fail(at, REQUEST));
        }
    }
    for Located { value, path } in &ctx.actions {
        let kind = value.get("type").and_then(Value::as_str).unwrap_or_default();
        let (fields, message): (&[&str], _) = match kind {
            "request" => (&["url", "headers", "query", "body"], REQUEST),
            "setData" | "appendData" => (&["value"], PAYLOAD),
            "emit" => (&["context"], PAYLOAD),
            "platform" => (&["args"], PAYLOAD),
            _ => continue,
        };
        let texts = kind == "request";
        let hit = fields.iter().find_map(|f| secure.read_by(value.get(*f)?, &key_path(path, f), ".state", texts));
        if let Some((at, _)) = hit {
            return Some(fail(at, message));
        }
    }
    for (name, channel) in channels.into_iter().flatten() {
        let base = key_path("channels", name);
        let hit = ["url", "headers"].iter().find_map(|f| secure.read_by(channel.get(*f)?, &key_path(&base, f), ".state", true));
        if let Some((at, _)) = hit {
            return Some(fail(at, REQUEST));
        }
    }
    let keys = spec.get("storage").and_then(|s| s.get("keys")).and_then(Value::as_array);
    for (index, key) in keys.into_iter().flatten().enumerate() {
        if let Some(key) = key.as_str().and_then(|k| k.strip_prefix("state:"))
            && secure.named(&Key::parse(key)).is_some()
        {
            return Some(fail(format!("storage.keys[{index}]"), "Secure value cannot be persisted"));
        }
    }
    None
}

fn is_secure_field(node: &Map<String, Value>) -> bool {
    node.get("secure").and_then(Value::as_bool) == Some(true) || node.get("keyboardType").and_then(Value::as_str) == Some("password")
}

/// The state keys of `secure` text fields (`secure: true` or a password keyboard); `None` when the spec has no secure field.
fn secure_fields(ctx: &Ctx<'_>) -> Option<Secure> {
    let mut keys = Vec::new();
    for Located { value, .. } in &ctx.nodes {
        let secure = is_secure_field(value);
        if let (true, Some(key)) = (secure, value.get("stateKey").and_then(Value::as_str)) {
            keys.push((Key::parse(key), key.to_owned()));
        }
    }
    (!keys.is_empty()).then_some(Secure { keys })
}

/// A secure field's key may not use a field its repeat derives: a derived value is computed
/// per row at run time, so the key a secure value is stored under could not be told statically.
fn derived_key_error(ctx: &Ctx<'_>) -> Failure {
    for Located { value, path } in &ctx.nodes {
        let Some(key) = value.get("stateKey").and_then(Value::as_str).filter(|_| is_secure_field(value)) else { continue };
        for placeholder in placeholders(key) {
            let Some((alias, field)) = placeholder.literal().and_then(|p| p.split_once('.')) else { continue };
            let derives = |holder: &Located<'_>| {
                let repeat = holder.value.get("repeat");
                repeat.and_then(|r| r.get("as")).and_then(Value::as_str) == Some(alias)
                    && repeat.and_then(|r| r.get("derive")).and_then(Value::as_object).is_some_and(|d| d.contains_key(field))
                    && (holder.path == *path || path.strip_prefix(holder.path.as_str()).is_some_and(|r| r.starts_with('.')))
            };
            if ctx.nodes.iter().any(derives) {
                return Some(fail(
                    key_path(path, "stateKey"),
                    "Secure state key cannot use a derived repeat field; key it by an item field or {index}",
                ));
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn keys_overlap_through_placeholders() {
        let k = Key::parse;
        assert!(k("token").overlaps(&k("token")));
        assert!(k("tok{row.id}").overlaps(&k("token")));
        assert!(k("pw_a").overlaps(&k("pw_{item.id}")));
        assert!(!k("pw_a").overlaps(&k("secret_{item.id}")));
        assert!(!k("public_{index}").overlaps(&k("secret")));
        assert!(k("a_{x}").overlaps(&k("a_{y}_b")));
    }

    #[test]
    fn placeholders_survive_nesting_and_stray_braces() {
        let names = |text: &str| placeholders(text).iter().map(|k| k.pieces.join("*")).collect::<Vec<_>>();
        assert_eq!(names("Bearer {token}"), ["token"]);
        assert_eq!(names("Bearer {{token}"), ["token"]);
        assert_eq!(names("{tok{row.id}}"), ["tok*"]);
        assert!(names("no braces } {").is_empty());
    }

    #[test]
    fn a_secure_read_reports_the_binding_or_the_text() {
        let table = Secure { keys: vec![(Key::parse("pw"), "state:pw".into())] };
        let value = json!({"h": {"state": "pw"}, "q": "x {pw}"});
        assert_eq!(table.read_by(&value, "a", ".state", true).map(|(p, _)| p), Some("a.h.state".into()));
        assert_eq!(table.read_by(&value["q"], "a.q", ".state", true).map(|(p, _)| p), Some("a.q".into()));
        assert_eq!(table.read_by(&value["q"], "a.q", ".state", false), None);
        assert_eq!(table.read_by(&json!({"state": "other"}), "a", "", true), None);
    }
}
