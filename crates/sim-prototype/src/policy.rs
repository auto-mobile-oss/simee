//! Policy checks AutoMobile runs outside the contract walk: secure storage (`storage.secure`,
//! `secureAuth`, and where a secure key may be bound) and, for a spec shipped in a library, the
//! privileged features and `secure` text field values a library may not use or send.
//!
//! Ported from AutoMobile's `prototypeSecureStorage.ts` (secure storage) and
//! `prototypeStrictPolicy.ts`'s `libraryPolicyError` (library), in their order and at the binding
//! positions they check: a literal `{value: ...}` is never searched for secure keys. The library's
//! sensitive-sink taint analysis (`sensitive_sinks.rs`) and sensitive platform modules
//! (`platform.rs`) run after them. Secure text field keys inside repeats are matched as templates
//! instead of being expanded per row.

use crate::contract::contract;
use crate::json::{cmp_utf16, key_path};
use crate::repeat::{RepeatData, applicable, key_scopes};
use crate::template::has_placeholder;
use crate::validate::{Ctx, Failure, Located, fail};
use serde_json::{Map, Value};

const REQUEST: &str = "Secure value cannot be bound into a request";
const PAYLOAD: &str = "Secure value cannot be bound into an action payload";
const HOST: &str = "Host requests are unavailable in a library";

fn record(value: Option<&Value>) -> Option<&Map<String, Value>> {
    value.and_then(Value::as_object)
}

fn strings(value: Option<&Value>) -> Vec<&str> {
    value.and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default()
}

/// An object's members in JavaScript's default sort order.
fn sorted(map: Option<&Map<String, Value>>) -> Vec<(&String, &Value)> {
    let mut members: Vec<_> = map.into_iter().flatten().collect();
    members.sort_by(|a, b| cmp_utf16(a.0, b.0));
    members
}

fn is_type(node: &Map<String, Value>, name: &str) -> bool {
    node.get("type").and_then(Value::as_str) == Some(name)
}

/// Secure storage (`prototypeSecureStorageError`, a root block check): the module, each listed
/// key, then `secureAuth`, which is checked even without `storage.secure`.
pub(crate) fn secure_storage_errors(spec: &Value) -> Failure {
    let storage = record(spec.get("storage"))?;
    let platform = strings(spec.get("requires").and_then(|r| r.get("platform")));
    let secure: &[Value] = storage.get("secure").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
    if storage.get("secure").is_some_and(Value::is_array) {
        if !platform.contains(&"secureStorage") {
            return Some(fail("storage.secure", "storage.secure requires secureStorage in requires.platform"));
        }
        let keys = strings(storage.get("keys"));
        for (index, entry) in secure.iter().enumerate() {
            if let Some(message) = secure_key_error(entry, spec, &keys) {
                return Some(fail(format!("storage.secure[{index}]"), message));
            }
        }
    }
    for name in record(storage.get("secureAuth")).into_iter().flat_map(Map::keys) {
        let path = key_path("storage.secureAuth", name);
        if !secure.iter().any(|entry| entry.as_str() == Some(name)) {
            return Some(fail(path, "secureAuth names a key that is not in storage.secure"));
        }
        if !platform.contains(&"biometric") {
            return Some(fail(path, "Biometric secure keys require biometric in requires.platform"));
        }
    }
    None
}

/// The `storage` block's cross references (`prototypeStorageError`, the last layout check): every
/// `state:` key is declared, every `data:` pointer is a member of `/data` and none overlaps
/// another, every `stack:` names a stack, and the values the spec supplies fit the byte limit.
pub(crate) fn storage_errors(spec: &Value) -> Failure {
    let storage = record(spec.get("storage"))?;
    let keys = storage.get("keys").and_then(Value::as_array).filter(|_| storage.get("version").is_some_and(Value::is_number))?;
    let mut claimed: Vec<(&str, usize)> = Vec::new();
    let mut bytes = 0usize;
    for (index, key) in keys.iter().enumerate() {
        let key = key.as_str().unwrap_or_default();
        match storage_key_cost(key, spec, &mut claimed, index) {
            Ok(cost) => bytes += cost,
            Err(message) => return Some(fail(format!("storage.keys[{index}]"), message)),
        }
    }
    (bytes > crate::contract::contract().limits.count("MAX_PROTOTYPE_STORAGE_BYTES"))
        .then(|| fail("storage.keys", "Storage byte limit exceeded"))
}

fn storage_entry_bytes(key: &str, value: &Value) -> usize {
    key.len() + crate::json::js_stringify(value).len()
}

/// What one listed key costs against the byte limit, or why it is refused.
fn storage_key_cost<'a>(key: &'a str, spec: &Value, claimed: &mut Vec<(&'a str, usize)>, index: usize) -> Result<usize, String> {
    if let Some(stack) = key.strip_prefix("stack:") {
        let declared = crate::semantic::walk_nodes(spec)
            .iter()
            .any(|(node, _)| is_type(node, "stack") && node.get("id").and_then(Value::as_str) == Some(stack));
        return if declared { Ok(0) } else { Err("Unknown storage stack".into()) };
    }
    if let Some(name) = key.strip_prefix("state:").filter(|name| crate::template::state_key(name)) {
        return match record(spec.get("state")).and_then(|state| state.get(name)) {
            Some(value) => Ok(storage_entry_bytes(key, value)),
            None => Err(format!("Storage key {key} is not declared in state")),
        };
    }
    let pointer = key.strip_prefix("data:").filter(|pointer| pointer.starts_with('/') && crate::pointer::is_data_pointer(pointer));
    let Some(pointer) = pointer else {
        return Err("Storage keys are state:<key> or data:<pointer under /data, such as /cart>".into());
    };
    let overlaps = |other: &str| pointer == other || pointer.starts_with(&format!("{other}/")) || other.starts_with(&format!("{pointer}/"));
    if let Some((_, first)) = claimed.iter().find(|(other, _)| overlaps(other)) {
        return Err(format!("Storage key {key} overlaps storage.keys[{first}]; list a data pointer once, or list its parent only"));
    }
    claimed.push((pointer, index));
    Ok(spec.get("data").and_then(|data| crate::pointer::resolve_pointer(data, pointer)).map_or(0, |value| storage_entry_bytes(key, value)))
}

/// Where a secure key may be bound (`prototypeSecureStorageActionError`): AutoMobile checks each
/// action after every platform use, right after that action's own platform rule `first` (the
/// reserved emit names).
pub(crate) fn secure_storage_action_errors(spec: &Value, ctx: &Ctx<'_>, first: impl Fn(&Map<String, Value>, &str) -> Failure) -> Failure {
    let secure = record(spec.get("storage")).map(|storage| strings(storage.get("secure"))).unwrap_or_default();
    let flow = Flow { secure, derive: spec.get("derive") };
    ctx.actions.iter().find_map(|Located { value, path }| {
        first(value, path).or_else(|| (!flow.secure.is_empty()).then(|| flow.action_error(value, path)).flatten())
    })
}

fn secure_key_error(entry: &Value, spec: &Value, keys: &[&str]) -> Option<String> {
    let text = entry.as_str();
    let key = text.and_then(|t| t.strip_prefix("state:"));
    let Some(key) = key.filter(|k| crate::contract::contract().pattern_matches("stateKey", k)) else {
        return Some("Secure storage keys are state:<key>".into());
    };
    let entry = text.unwrap_or_default();
    match spec.get("state").and_then(Value::as_object).and_then(|s| s.get(key)) {
        None => Some(format!("Secure storage key {entry} is not declared in state")),
        Some(value) if !value.is_string() => Some("Secure storage keys must hold a string state value".into()),
        Some(_) if keys.contains(&entry) => Some(format!("Secure storage key {entry} is also listed in storage.keys")),
        Some(_) => None,
    }
}

/// Where a secure key may not be bound (`prototypeSecureStorageActionError`).
struct Flow<'a> {
    secure: Vec<&'a str>,
    derive: Option<&'a Value>,
}

impl Flow<'_> {
    fn action_error(&self, action: &Map<String, Value>, path: &str) -> Failure {
        let kind = action.get("type").and_then(Value::as_str).unwrap_or_default();
        match kind {
            "setData" | "appendData" | "upsertData" | "prependData" => self
                .data_write_error(action.get("value"), &format!("{path}.value"))
                .or_else(|| self.binding_map_error(action.get("where"), &format!("{path}.where"), "data actions")),
            "removeData" => self.binding_map_error(action.get("where"), &format!("{path}.where"), "data actions"),
            "emit" => record(action.get("context")).into_iter().flatten().find_map(|(name, binding)| {
                let key = self.binding_key(binding)?;
                Some(fail(
                    key_path(&format!("{path}.context"), name),
                    format!("Secure storage key {key} cannot be sent in an emit context"),
                ))
            }),
            "request" => self.request_error(action, path),
            "push" | "replace" => self.binding_map_error(action.get("params"), &format!("{path}.params"), "route params"),
            "setStack" => action.get("path").and_then(Value::as_array).into_iter().flatten().enumerate().find_map(|(index, entry)| {
                self.binding_map_error(entry.get("params"), &format!("{path}.path[{index}].params"), "route params")
            }),
            "platform" => self.binding_map_error(action.get("args"), &format!("{path}.args"), "platform args"),
            _ => None,
        }
    }

    /// A data write's `{state}` (or `{derived}`) value, or each member of an `{object}` value.
    fn data_write_error(&self, value: Option<&Value>, path: &str) -> Failure {
        if let Some(members) = record(value.and_then(|v| v.get("object"))) {
            return sorted(Some(members))
                .into_iter()
                .find_map(|(name, member)| self.data_write_error(Some(member), &key_path(&format!("{path}.object"), name)));
        }
        let key = self.binding_key(value?)?;
        Some(fail(path, format!("Secure storage key {key} cannot be written to data")))
    }

    /// Each member binding of a map, in sorted order; literal strings do not expand placeholders.
    fn binding_map_error(&self, value: Option<&Value>, path: &str, destination: &str) -> Failure {
        sorted(record(value)).into_iter().find_map(|(name, binding)| {
            let key = self.binding_key(binding)?;
            Some(fail(key_path(path, name), format!("Secure storage key {key} cannot be sent in {destination}")))
        })
    }

    /// A request without `allowSecureInRequest`: placeholders in its url, header and query text,
    /// bindings at `where.equals`, headers, query, the whole body, form entries and multipart values.
    fn request_error(&self, action: &Map<String, Value>, path: &str) -> Failure {
        if action.get("allowSecureInRequest").and_then(Value::as_bool) == Some(true) {
            return None;
        }
        let body = record(action.get("body"));
        fn members(value: Option<&Value>, at: String) -> impl Iterator<Item = (Option<&Value>, String)> {
            sorted(record(value)).into_iter().map(move |(name, member)| (Some(member), key_path(&at, name)))
        }
        let multipart = body.and_then(|b| b.get("multipart")).and_then(Value::as_array);
        let candidates = std::iter::once((action.get("url"), format!("{path}.url")))
            .chain(std::iter::once((action.get("where").and_then(|w| w.get("equals")), format!("{path}.where.equals"))))
            .chain(members(action.get("headers"), format!("{path}.headers")))
            .chain(members(action.get("query"), format!("{path}.query")))
            .chain(std::iter::once((action.get("body"), format!("{path}.body"))))
            .chain(members(body.and_then(|b| b.get("form")), format!("{path}.body.form")))
            .chain(
                multipart
                    .into_iter()
                    .flatten()
                    .enumerate()
                    .map(|(index, part)| (part.get("value"), format!("{path}.body.multipart[{index}].value"))),
            );
        for (value, at) in candidates {
            let key = match value {
                Some(Value::String(text)) => self.placeholder_key(text),
                Some(value) => self.binding_key(value),
                None => None,
            };
            if let Some(key) = key {
                return Some(fail(at, format!("Secure storage key {key} cannot be sent in a request without allowSecureInRequest")));
            }
        }
        None
    }

    /// The secure key a `{state}` binding reads, or the first among a `{derived}` binding's state inputs.
    fn binding_key(&self, value: &Value) -> Option<&str> {
        let binding = value.as_object()?;
        if let Some(Value::String(key)) = binding.get("state") {
            return self.secure_key_for(key);
        }
        let name = binding.get("derived").and_then(Value::as_str)?;
        derived_state_inputs(self.derive, name).into_iter().find_map(|key| self.secure_key_for(key))
    }

    /// The secure key a `{key}` placeholder names: every `{...}` group that closes, at every depth.
    fn placeholder_key(&self, text: &str) -> Option<&str> {
        let mut open = Vec::new();
        for (index, c) in text.char_indices() {
            match c {
                '{' => open.push(index + 1),
                '}' => {
                    if let Some(start) = open.pop()
                        && let Some(key) = self.secure_key_for(&text[start..index])
                    {
                        return Some(key);
                    }
                }
                _ => {}
            }
        }
        None
    }

    /// The first `state:` secure entry a (possibly repeat-templated) state key can name.
    fn secure_key_for(&self, state_key: &str) -> Option<&str> {
        let literals = template_literals(state_key);
        self.secure.iter().copied().find(|entry| entry.strip_prefix("state:").is_some_and(|key| template_matches(&literals, key)))
    }
}

/// The state keys a `derive` entry reads: its `of.state`, or its collection's `where` clause values.
fn derived_state_inputs<'a>(derive: Option<&'a Value>, name: &str) -> Vec<&'a str> {
    let entry = record(derive).and_then(|d| d.get(name));
    let collection = record(entry.and_then(|e| e.get("collection")));
    let source = match collection {
        Some(c) => c.get("of"),
        None => entry.and_then(|e| e.get("of")),
    };
    if let Some(key) = source.and_then(|s| s.get("state")).and_then(Value::as_str) {
        return vec![key];
    }
    let clauses = collection.and_then(|c| c.get("where")).and_then(Value::as_array);
    clauses.into_iter().flatten().filter_map(|clause| clause.get("value")?.get("state")?.as_str()).collect()
}

/// A key split on its `{...}` groups (`/\{[^}]*\}/`): the literal parts around the gaps.
fn template_literals(key: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let (mut from, mut at) = (0, 0);
    while let Some(open) = key[at..].find('{').map(|i| at + i) {
        let Some(close) = key[open..].find('}').map(|i| open + i) else { break };
        parts.push(&key[from..open]);
        from = close + 1;
        at = from;
    }
    parts.push(&key[from..]);
    parts
}

/// Whether `key` fits literal parts whose gaps match any text; linear, no backtracking.
fn template_matches(literals: &[&str], key: &str) -> bool {
    let first = literals[0];
    let Some((last, middle)) = literals[1..].split_last() else { return key == first };
    let Some(end) = key.len().checked_sub(last.len()) else { return false };
    if end < first.len() || !key.starts_with(first) || !key.ends_with(last) {
        return false;
    }
    let mut at = first.len();
    for part in middle {
        let Some(found) = key[at..].find(part).map(|i| at + i) else { return false };
        if found + part.len() > end {
            return false;
        }
        at = found + part.len();
    }
    true
}

/// The library boundary (`libraryPolicyError`): custom shaders, the system layer, device
/// persistence, host requests and channels, then secure text field values reaching a request, an
/// action payload or storage.
pub(crate) fn library_errors(spec: &Value, ctx: &Ctx<'_>) -> Failure {
    if ctx.nodes.iter().any(|Located { value, .. }| has_shader(value)) {
        return Some(fail("$", "ProtoViewer bundles refuse custom AGSL shaders"));
    }
    let window = spec.get("window");
    if window.and_then(|w| w.get("layer")).and_then(Value::as_str) == Some("system") {
        return Some(fail("window.layer", "Privileged window layer"));
    }
    if window.and_then(|w| w.get("persistence")).and_then(Value::as_str) == Some("device") {
        return Some(fail("window.persistence", "Privileged window persistence"));
    }
    let host = ctx
        .actions
        .iter()
        .find(|Located { value, .. }| is_type(value, "request") && value.get("via").and_then(Value::as_str) == Some("host"));
    if let Some(Located { path, .. }) = host {
        return Some(fail(format!("{path}.via"), HOST));
    }
    for (id, channel) in sorted(record(spec.get("channels"))) {
        if channel.get("via").and_then(Value::as_str) != Some("device") {
            return Some(fail(format!("{}.via", key_path("channels", id)), HOST));
        }
    }
    derived_key_error(ctx)
        .or_else(|| secure_library_error(spec, ctx))
        .or_else(|| crate::sensitive_sinks::sink_errors(spec, ctx).into_iter().next())
        .or_else(|| crate::platform::sensitive_module_error(spec))
}

/// A node `style.shader` or `styleWhen[i].style.shader` object.
fn has_shader(node: &Map<String, Value>) -> bool {
    let shader = |style: Option<&Value>| style.and_then(|s| s.get("shader")).is_some_and(Value::is_object);
    shader(node.get("style"))
        || node.get("styleWhen").and_then(Value::as_array).into_iter().flatten().any(|entry| shader(entry.get("style")))
}

/// What a secure text field value may reach: a field the library policy scans.
enum Sink {
    /// A `{state}` binding's key.
    Key(String),
    /// Request text whose `{key}` placeholders read state.
    Text(String),
    /// The state inputs of a `{derived}` binding.
    Derived(Vec<String>),
}

/// The fields `secureLibraryError` checks, with the request, channel and web view paths whose
/// url, body, headers and query reach the wire.
#[derive(Default)]
struct Sinks {
    fields: Vec<(String, Sink)>,
    requests: Vec<String>,
    shares: Vec<String>,
}

impl Sinks {
    fn collect(spec: &Value, ctx: &Ctx<'_>) -> Sinks {
        let mut sinks = Sinks::default();
        for Located { value, path } in &ctx.nodes {
            if is_type(value, "webView") {
                sinks.requests.push(path.clone());
                if let Some(Value::String(url)) = value.get("url") {
                    sinks.fields.push((format!("{path}.url"), Sink::Text(url.clone())));
                }
            }
        }
        for Located { value, path } in &ctx.actions {
            sinks.action(spec, value, path);
        }
        for (id, channel) in record(spec.get("channels")).into_iter().flatten() {
            let at = key_path("channels", id);
            sinks.requests.push(at.clone());
            let url = match channel.get("url") {
                Some(Value::String(url)) => url.clone(),
                Some(other) => other.to_string(),
                None => String::new(),
            };
            sinks.fields.push((format!("{at}.url"), Sink::Text(url)));
            for (name, value) in record(channel.get("headers")).into_iter().flatten() {
                let path = key_path(&format!("{at}.headers"), name);
                match value {
                    Value::String(text) => sinks.fields.push((path, Sink::Text(text.clone()))),
                    _ => {
                        if let Some(Value::String(key)) = value.get("state") {
                            sinks.fields.push((format!("{path}.state"), Sink::Key(key.clone())));
                        }
                    }
                }
            }
        }
        sinks
    }

    /// The value bindings of one action, at the positions AutoMobile's template mapper binds.
    fn action(&mut self, spec: &Value, action: &Map<String, Value>, path: &str) {
        let kind = action.get("type").and_then(Value::as_str).unwrap_or_default();
        match kind {
            "setData" | "appendData" | "prependData" | "upsertData" | "removeData" => {
                if let Some(Value::Object(where_)) = action.get("where") {
                    self.binding(spec, where_.get("equals"), &format!("{path}.where.equals"), true);
                }
                if kind != "removeData" {
                    let value = action.get("value");
                    match record(value).filter(|v| v.contains_key("object")).and_then(|v| record(v.get("object"))) {
                        Some(members) => {
                            for (name, member) in members {
                                self.binding(spec, Some(member), &key_path(&format!("{path}.value.object"), name), true);
                            }
                        }
                        None => self.binding(spec, value, &format!("{path}.value"), true),
                    }
                }
            }
            "emit" => {
                for (name, value) in record(action.get("context")).into_iter().flatten() {
                    self.binding(spec, Some(value), &key_path(&format!("{path}.context"), name), true);
                }
            }
            "request" => {
                self.requests.push(path.to_owned());
                if let Some(Value::Object(where_)) = action.get("where") {
                    self.binding(spec, where_.get("equals"), &format!("{path}.where.equals"), false);
                }
                if let Some(Value::String(url)) = action.get("url") {
                    self.fields.push((format!("{path}.url"), Sink::Text(url.clone())));
                }
                for field in ["headers", "query"] {
                    for (name, value) in record(action.get(field)).into_iter().flatten() {
                        let at = key_path(&format!("{path}.{field}"), name);
                        match value {
                            Value::String(text) => self.fields.push((at, Sink::Text(text.clone()))),
                            _ => self.binding(spec, Some(value), &at, field == "query"),
                        }
                    }
                }
                let body = action.get("body");
                let fields = record(body);
                if let Some(parts) = fields.and_then(|b| b.get("multipart")).and_then(Value::as_array) {
                    for (index, part) in parts.iter().enumerate() {
                        self.binding(spec, part.get("value"), &format!("{path}.body.multipart[{index}].value"), true);
                    }
                } else if let Some(form) = record(fields.and_then(|b| b.get("form"))) {
                    for (name, value) in form {
                        self.binding(spec, Some(value), &key_path(&format!("{path}.body.form"), name), true);
                    }
                } else if fields.is_none_or(|b| !b.contains_key("file")) {
                    self.binding(spec, body, &format!("{path}.body"), true);
                }
            }
            "platform" => {
                let share = action.get("call").and_then(Value::as_str) == Some("share.open");
                for (name, value) in record(action.get("args")).into_iter().flatten() {
                    self.binding(spec, Some(value), &key_path(&format!("{path}.args"), name), false);
                    if share && let Some(literal) = record(Some(value)).and_then(|v| v.get("value")) {
                        self.share_strings(literal, &format!("{path}.args.{name}.value"));
                    }
                }
            }
            "push" | "replace" => self.params(spec, action.get("params"), &format!("{path}.params")),
            "setStack" => {
                for (index, entry) in action.get("path").and_then(Value::as_array).into_iter().flatten().enumerate() {
                    self.params(spec, entry.get("params"), &format!("{path}.path[{index}].params"));
                }
            }
            _ => {}
        }
    }

    /// Route params: a string is an operand, anything else a value binding.
    fn params(&mut self, spec: &Value, params: Option<&Value>, path: &str) {
        for (name, value) in record(params).into_iter().flatten() {
            if !value.is_string() {
                self.binding(spec, Some(value), &key_path(path, name), false);
            }
        }
    }

    /// A value binding: its `{state}` key and, where derived bindings are allowed, its
    /// `{derived}` inputs. Any other form (a literal `{value}` included) is not a secure sink.
    fn binding(&mut self, spec: &Value, value: Option<&Value>, at: &str, allow_derived: bool) {
        let Some(binding) = record(value) else { return };
        if allow_derived && let Some(Value::String(name)) = binding.get("derived") {
            let keys = derived_state_inputs(spec.get("derive"), name).into_iter().map(str::to_owned).collect();
            self.fields.push((format!("{at}.derived"), Sink::Derived(keys)));
        }
        if let Some(Value::String(key)) = binding.get("state") {
            self.fields.push((format!("{at}.state"), Sink::Key(key.clone())));
        }
    }

    /// Every string inside a share argument's literal `value`.
    fn share_strings(&mut self, value: &Value, path: &str) {
        match value {
            Value::String(text) => {
                self.fields.push((path.to_owned(), Sink::Text(text.clone())));
                self.shares.push(path.to_owned());
            }
            Value::Array(items) => {
                for (index, item) in items.iter().enumerate() {
                    self.share_strings(item, &format!("{path}[{index}]"));
                }
            }
            Value::Object(members) => {
                for (name, member) in members {
                    self.share_strings(member, &key_path(path, name));
                }
            }
            _ => {}
        }
    }

    /// Whether a path is a request's url, or under its body, headers or query.
    fn in_request(&self, path: &str) -> bool {
        self.requests.iter().any(|at| {
            path.strip_prefix(at.as_str()).is_some_and(|rest| {
                rest == ".url"
                    || rest.starts_with(".body.")
                    || ["headers", "query"]
                        .iter()
                        .any(|name| rest.starts_with(&format!(".{name}.")) || rest.starts_with(&format!(".{name}[")))
            })
        })
    }
}

fn secure_library_error(spec: &Value, ctx: &Ctx<'_>) -> Failure {
    let secure = secure_fields(ctx)?;
    let sinks = Sinks::collect(spec, ctx);
    let mut fields: Vec<&(String, Sink)> = sinks
        .fields
        .iter()
        .filter(|(path, sink)| match sink {
            Sink::Key(_) => path.ends_with(".state") || sinks.in_request(path),
            Sink::Derived(keys) => !keys.is_empty() || sinks.in_request(path),
            Sink::Text(_) => sinks.in_request(path) || sinks.shares.contains(path),
        })
        .collect();
    fields.sort_by(|a, b| cmp_utf16(&a.0, &b.0));
    if let Some(error) = scan_budget_error(spec, &fields) {
        return Some(error);
    }
    for (path, sink) in fields {
        let reads = match sink {
            Sink::Key(key) => secure.named(&Key::parse(key)).is_some(),
            Sink::Text(text) => placeholders(text).iter().any(|key| secure.named(key).is_some()),
            Sink::Derived(keys) => keys.iter().any(|key| secure.named(&Key::parse(key)).is_some()),
        };
        if reads {
            return Some(fail(path.as_str(), if sinks.in_request(path) { REQUEST } else { PAYLOAD }));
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

/// Expanded UTF-8 bytes the secure scan may read (`secureScanBudgetError`).
const SCAN_BUDGET_BYTES: usize = 4_194_304;

/// The bytes a sink's authored text costs.
fn sink_bytes(sink: &Sink) -> usize {
    match sink {
        Sink::Key(text) | Sink::Text(text) => text.len(),
        Sink::Derived(_) => 0,
    }
}

/// Bounds the scan before it allocates per-row strings: every sink's authored bytes are charged
/// once per repeat row that holds it (at least once), in sink path order.
fn scan_budget_error(spec: &Value, fields: &[&(String, Sink)]) -> Failure {
    let data = RepeatData::new(spec, contract().limits.count("MAX_PROTOTYPE_LIST_ITEMS"));
    let scopes = key_scopes(spec, &data);
    let mut expanded = 0usize;
    for (path, sink) in fields {
        // A sink binds `{index}`, so it appears once per item of each scope that holds it.
        let copies: usize = applicable(&scopes, path)
            .iter()
            .map(|scope| if has_placeholder("{index}", &scope.binding) { scope.items.len() } else { 1 })
            .sum();
        expanded = expanded.saturating_add(sink_bytes(sink).saturating_mul(copies.max(1)));
        if expanded > SCAN_BUDGET_BYTES {
            return Some(fail(path.as_str(), "Secure binding scan exceeds 4194304 expanded UTF-8 bytes"));
        }
    }
    None
}

/// The secure text field keys a library spec names, each as authored.
struct Secure {
    keys: Vec<Key>,
}

impl Secure {
    /// The secure key a state key may be, if any.
    fn named(&self, key: &Key) -> Option<&Key> {
        self.keys.iter().find(|secure| secure.overlaps(key))
    }
}

/// A `textField` that is `secure: true` or has a password keyboard.
fn is_secure_field(node: &Map<String, Value>) -> bool {
    is_type(node, "textField")
        && (node.get("secure").and_then(Value::as_bool) == Some(true)
            || node.get("keyboardType").and_then(Value::as_str) == Some("password"))
}

/// The state keys of secure text fields; `None` when the spec has none.
fn secure_fields(ctx: &Ctx<'_>) -> Option<Secure> {
    let keys: Vec<Key> = ctx
        .nodes
        .iter()
        .filter(|Located { value, .. }| is_secure_field(value))
        .filter_map(|Located { value, .. }| value.get("stateKey").and_then(Value::as_str).map(Key::parse))
        .collect();
    (!keys.is_empty()).then_some(Secure { keys })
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
    use crate::{ValidationOptions, validate_spec};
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
    fn secure_keys_match_templates_and_every_closed_group() {
        assert_eq!(template_literals("tok_{row.id}"), ["tok_", ""]);
        assert_eq!(template_literals("a{{b}c{d"), ["a", "c{d"]);
        assert!(template_matches(&template_literals("tok{row.id}"), "token"));
        assert!(!template_matches(&template_literals("x{a}y"), "xy_"));
        let flow = Flow { secure: vec!["state:token"], derive: None };
        assert_eq!(flow.placeholder_key("Bearer {{token}"), Some("state:token"));
        assert_eq!(flow.placeholder_key("{a{token}b}"), Some("state:token"));
        assert_eq!(flow.placeholder_key("{tok{row.id}}"), Some("state:token"));
        assert_eq!(flow.placeholder_key("token"), None);
    }

    /// The `secure-storage` corpus spec with `actions` run by its button.
    fn spec(actions: Value) -> String {
        json!({
            "id": "secure",
            "window": {"placement": {"type": "fullscreen"}},
            "state": {"token": "", "remember": false},
            "requires": {"platform": ["secureStorage"]},
            "storage": {"version": 1, "keys": ["state:remember"], "secure": ["state:token"]},
            "derive": {"copy": {"of": {"state": "token"}, "format": {"number": {}}}},
            "root": {"type": "column", "children": [
                {"type": "textField", "stateKey": "token"},
                {"type": "button", "label": "Save", "onTap": actions}
            ]}
        })
        .to_string()
    }

    fn check(actions: Value) -> Option<(String, String)> {
        validate_spec(&spec(actions), &ValidationOptions::default()).err().map(|e| (e.path, e.message))
    }

    #[test]
    fn a_literal_request_body_is_never_searched_for_secure_keys() {
        let request = |body: Value| json!([{"type": "request", "url": "https://example.com", "method": "POST", "body": body}]);
        assert_eq!(check(request(json!({"value": {"note": "Hello {token}"}}))), None);
        assert_eq!(check(request(json!({"value": {"state": "token"}}))), None);
        assert_eq!(
            check(request(json!({"state": "token"}))),
            Some((
                "root.children[1].onTap[0].body".into(),
                "Secure storage key state:token cannot be sent in a request without allowSecureInRequest".into()
            ))
        );
    }

    #[test]
    fn a_secure_key_cannot_be_written_to_data() {
        let write = |value: Value| json!([{"type": "setData", "path": "/data/saved", "value": value}]);
        let message = "Secure storage key state:token cannot be written to data";
        let at = "root.children[1].onTap[0].value";
        assert_eq!(check(write(json!({"state": "token"}))), Some((at.into(), message.into())));
        assert_eq!(check(write(json!({"derived": "copy"}))), Some((at.into(), message.into())));
        assert_eq!(check(write(json!({"value": {"state": "token"}}))), None);
        assert_eq!(check(write(json!({"state": "remember"}))), None);
    }

    #[test]
    fn an_emit_context_is_checked_member_by_member_only() {
        let emit = |context: Value| json!([{"type": "emit", "name": "save", "context": context}]);
        assert_eq!(
            check(emit(json!({"t": {"state": "token"}}))),
            Some(("root.children[1].onTap[0].context.t".into(), "Secure storage key state:token cannot be sent in an emit context".into()))
        );
        assert_eq!(check(emit(json!({"t": {"value": {"state": "token"}}}))), None);
    }

    fn library(spec: Value) -> Option<(String, String)> {
        let options = ValidationOptions { library: true, ..ValidationOptions::default() };
        validate_spec(&spec.to_string(), &options).err().map(|e| (e.path, e.message))
    }

    #[test]
    fn a_library_channel_must_name_the_device() {
        let spec = json!({
            "id": "channel",
            "window": {"placement": {"type": "fullscreen"}},
            "requires": {"platform": ["realtime"]},
            "channels": {"feed": {"kind": "sse", "url": "https://example.com/feed"}},
            "root": {"type": "text", "text": "Hi"}
        });
        let options = ValidationOptions::default();
        assert_eq!(validate_spec(&spec.to_string(), &options).err().map(|e| e.message), None);
        assert_eq!(library(spec), Some(("channels.feed.via".into(), HOST.into())));
    }

    #[test]
    fn only_a_secure_text_field_makes_a_key_secure() {
        let spec = |kind: &str| {
            json!({
                "id": "field",
                "window": {"placement": {"type": "fullscreen"}},
                "state": {"pw": ""},
                "root": {"type": "column", "children": [
                    {"type": kind, "stateKey": "pw", "secure": true, "label": "x"},
                    {"type": "button", "label": "Go", "onTap": [{"type": "emit", "name": "go", "context": {"p": {"state": "pw"}}}]}
                ]}
            })
        };
        assert_eq!(library(spec("textField")), Some(("root.children[1].onTap[0].context.p.state".into(), PAYLOAD.into())));
    }

    #[test]
    fn a_secure_scan_stops_at_the_expanded_byte_budget() {
        let spec = |row_bytes: usize, rows: usize| {
            json!({
                "id": "share",
                "window": {"placement": {"type": "fullscreen"}},
                "requires": {"platform": ["share"]},
                "state": {"secret": ""},
                "root": {"type": "column", "children": [
                    {"type": "textField", "stateKey": "secret", "secure": true},
                    {"type": "column",
                     "repeat": {"as": "row", "items": (0..rows).map(|_| json!({"k": "x"})).collect::<Vec<_>>()},
                     "children": [{"type": "button", "label": "Share", "onTap": [
                        {"type": "platform", "call": "share.open", "args": {"text": {"value": "a".repeat(row_bytes)}}}
                     ]}]}
                ]}
            })
        };
        let message = "Secure binding scan exceeds 4194304 expanded UTF-8 bytes";
        let at = "root.children[1].children[0].onTap[0].args.text.value".to_owned();
        // 128 rows of 32768 bytes is exactly the budget; one more byte is over it.
        // (The share call is itself a sensitive module, refused last, after the secure scan.)
        let module = (
            "root.children[1].children[0].onTap[0]".to_owned(),
            "Sensitive platform call share.open is unavailable in a library".to_owned(),
        );
        assert_eq!(library(spec(32768, 128)), Some(module));
        assert_eq!(library(spec(32769, 128)), Some((at, message.into())));
    }
}
