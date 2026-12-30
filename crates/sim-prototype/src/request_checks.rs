//! The action checks AutoMobile runs after the layout checks: generated values (`lastGenerated`
//! needs a `generate` before it), the data actions (`setData`, `appendData`, `upsertData`,
//! `prependData`, `removeData`), the `request` action (url, body, headers, `into`, `append`,
//! keyed writes) and the reserved `automobile-` test tag namespace.
//!
//! Ported from AutoMobile's `prototypeGeneratedBindings.ts`, `prototypeDataActions.ts`,
//! `prototypeRequest.ts`, `prototypeRequestAppend.ts` and `prototypePlatform.ts`'s reserved test
//! tag rule, in the order its behavior checks run. Header and query entries are visited in sorted member
//! order (serde_json objects do not keep the authored order).

use crate::json::{cmp_utf16, key_path};
use crate::pointer::{is_data_pointer, resolve_pointer};
use crate::validate::{Ctx, Failure, Located, data_error, fail};
use serde_json::{Map, Value, json};
use std::collections::HashMap;

const DATA_ACTIONS: [&str; 5] = ["setData", "appendData", "upsertData", "prependData", "removeData"];
const REQUEST_EVENT: &str = "prototype_request";
const RESERVED_TEST_TAG: &str = "automobile-";
const WRITE_VALUE: &str = "A data write value must be a string, boolean, finite number, array or object";

/// The action stage: generated values, data actions, then requests; the host vocabulary's string
/// tables follow it and then `reserved_test_tag_error`.
pub(crate) fn action_errors(spec: &Value, ctx: &Ctx<'_>) -> Failure {
    let data = spec.get("data");
    generated_values_error(&ctx.actions)
        .or_else(|| ctx.actions.iter().find_map(|action| data_action_error(action, data, ctx)))
        .or_else(|| ctx.actions.iter().find_map(|action| request_error(action, data)))
}

fn record(value: Option<&Value>) -> Option<&Map<String, Value>> {
    value.and_then(Value::as_object)
}

fn sorted_values(value: Option<&Value>) -> Vec<&Value> {
    let mut members: Vec<_> = record(value).into_iter().flatten().collect();
    members.sort_by(|a, b| cmp_utf16(a.0, b.0));
    members.into_iter().map(|(_, v)| v).collect()
}

// ---------------------------------------------------------------------------------------------
// Generated values
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
enum Form {
    Generate,
    Now,
    LastGenerated,
}

/// `{generate: "id"}`, `{now: "epochMs" | "iso"}` or `{lastGenerated: true}`, alone in its object.
fn generated_form(value: &Value) -> Option<Form> {
    let binding = value.as_object().filter(|b| b.len() == 1)?;
    if binding.get("generate").is_some_and(|v| v == "id") {
        return Some(Form::Generate);
    }
    if binding.get("now").is_some_and(|v| v == "epochMs" || v == "iso") {
        return Some(Form::Now);
    }
    (binding.get("lastGenerated") == Some(&Value::Bool(true))).then_some(Form::LastGenerated)
}

fn literal_forms(value: &Value, out: &mut Vec<Form>) {
    if let Some(form) = generated_form(value) {
        out.push(form);
        return;
    }
    match value {
        Value::Array(items) => items.iter().for_each(|item| literal_forms(item, out)),
        Value::Object(_) => sorted_values(Some(value)).into_iter().for_each(|item| literal_forms(item, out)),
        _ => {}
    }
}

/// Generation markers in a binding or in its literal JSON, in evaluation order.
fn generated_forms(value: &Value, out: &mut Vec<Form>) {
    if let Some(form) = generated_form(value) {
        out.push(form);
    } else if let Some(literal) = value.as_object().and_then(|b| b.get("value")) {
        literal_forms(literal, out);
    }
}

/// The binding destinations of an action, in the order the runtimes resolve them.
fn action_bindings(action: &Map<String, Value>) -> Vec<&Value> {
    let kind = action.get("type").and_then(Value::as_str).unwrap_or_default();
    let mut values = Vec::new();
    if matches!(kind, "setData" | "appendData" | "upsertData" | "prependData" | "setState") {
        let members = if kind == "setState" { None } else { record(record(action.get("value")).and_then(|v| v.get("object"))) };
        match members {
            Some(_) => values.extend(sorted_values(record(action.get("value")).and_then(|v| v.get("object")))),
            None => values.extend(action.get("value")),
        }
    }
    if kind == "request" {
        values.extend(sorted_values(action.get("headers")));
        values.extend(sorted_values(action.get("query")));
        let body = record(action.get("body"));
        if let Some(form) = body.and_then(|b| b.get("form")).filter(|f| is_truthy(f)) {
            values.extend(sorted_values(Some(form)));
        } else if let Some(parts) = body.and_then(|b| b.get("multipart")).and_then(Value::as_array) {
            values.extend(parts.iter().filter_map(|part| record(Some(part)).and_then(|p| p.get("value"))));
        } else {
            values.extend(action.get("body"));
        }
    }
    if matches!(kind, "setData" | "removeData" | "request") {
        values.extend(record(action.get("where")).and_then(|w| w.get("equals")));
    }
    values
}

fn is_truthy(value: &Value) -> bool {
    !matches!(value, Value::Null | Value::Bool(false)) && value.as_str() != Some("") && value.as_f64() != Some(0.0)
}

/// A `lastGenerated` needs a `generate` earlier in its action list or the list that dispatched it
/// (`onSuccess` and `onError` inherit the scope at dispatch).
fn generated_values_error(actions: &[Located<'_>]) -> Failure {
    let mut order: Vec<&str> = Vec::new();
    let mut lists: HashMap<&str, Vec<&Located<'_>>> = HashMap::new();
    for action in actions {
        let list = &action.path[..action.path.rfind('[').unwrap_or(action.path.len())];
        lists.entry(list).or_insert_with(|| {
            order.push(list);
            Vec::new()
        });
        lists.get_mut(list).expect("inserted above").push(action);
    }
    fn check(path: &str, inherited: bool, lists: &HashMap<&str, Vec<&Located<'_>>>) -> Failure {
        let mut generated = inherited;
        for action in lists.get(path).into_iter().flatten() {
            let mut forms = Vec::new();
            action_bindings(action.value).into_iter().for_each(|binding| generated_forms(binding, &mut forms));
            for form in forms {
                if form == Form::Generate {
                    generated = true;
                }
                if form == Form::LastGenerated && !generated {
                    return Some(fail(&action.path, "lastGenerated_unset: no preceding generate in this action list"));
                }
            }
            // Only a request's follow-ups keep its list's context; a platform call's start a new one.
            let follows = generated && action.value.get("type").and_then(Value::as_str) == Some("request");
            for branch in ["onSuccess", "onError"] {
                if let Some(error) = check(&format!("{}.{branch}", action.path), follows, lists) {
                    return Some(error);
                }
            }
        }
        None
    }
    order
        .into_iter()
        .filter(|path| !path.ends_with(".onSuccess") && !path.ends_with(".onError"))
        .find_map(|path| check(path, false, &lists))
}

// ---------------------------------------------------------------------------------------------
// Data actions
// ---------------------------------------------------------------------------------------------

/// The pointer of a `/data/<pointer>` path.
fn data_path_pointer(path: &str) -> Option<&str> {
    let pointer = path.strip_prefix("/data")?;
    (path.starts_with("/data/") && is_data_pointer(pointer)).then_some(pointer)
}

fn has_index(path: &str) -> bool {
    path.contains("{index}")
}

/// The path with each whole `{index}` segment bound to a row (0).
fn static_path(path: &str) -> String {
    path.split('/').map(|segment| if segment == "{index}" { "0" } else { segment }).collect::<Vec<_>>().join("/")
}

fn data_write_invalid(value: &Value, ctx: &Ctx<'_>) -> bool {
    let wrapped = json!({ "value": value });
    data_error(&wrapped, ctx.limits.count("MAX_PROTOTYPE_DATA_BYTES"), ctx.limits.count("MAX_PROTOTYPE_DATA_ARRAY_ITEMS"), ctx.limits)
        .is_some()
}

fn data_action_error(action: &Located<'_>, data: Option<&Value>, ctx: &Ctx<'_>) -> Failure {
    let (value, at) = (action.value, action.path.as_str());
    let kind = value.get("type").and_then(Value::as_str).filter(|kind| DATA_ACTIONS.contains(kind))?;
    let path = value.get("path").and_then(Value::as_str).unwrap_or_default();
    let Some(pointer) = data_path_pointer(&static_path(path)).map(str::to_owned) else {
        return Some(fail(format!("{at}.path"), "Data action paths are /data/<RFC 6901 pointer> and address a member of data"));
    };
    if let Some(error) = data_literal_error(value, at, ctx) {
        return Some(error);
    }
    let keyed = matches!(kind, "appendData" | "prependData" | "upsertData") || value.contains_key("where");
    if keyed && !has_index(path) {
        let target = resolve_pointer(data?, &pointer);
        if target.is_some_and(|t| !t.is_array()) {
            return Some(fail(format!("{at}.path"), format!("{kind} target is not an array")));
        }
    }
    None
}

/// UTF-16 `slice(from)` of a string.
fn slice_utf16(text: &str, from: usize) -> String {
    String::from_utf16_lossy(&text.encode_utf16().skip(from).collect::<Vec<_>>())
}

/// Whether an `upsertData` key names an `{object}` member that can carry its identity.
fn key_names_member(key: &str, members: &Map<String, Value>) -> bool {
    let name = key.split('/').nth(1).unwrap_or_default();
    let member = record(members.get(name));
    let Some(member) = member else { return false };
    let Some(literal) = member.get("value") else { return true };
    let rest = slice_utf16(key, name.encode_utf16().count() + 1);
    let identity = if rest.is_empty() { Some(literal) } else { resolve_pointer(literal, &rest) };
    identity.is_some_and(|v| !v.is_null())
}

fn data_literal_error(action: &Map<String, Value>, at: &str, ctx: &Ctx<'_>) -> Failure {
    let empty = Map::new();
    let value = record(action.get("value")).unwrap_or(&empty);
    let upsert = action.get("type").and_then(Value::as_str) == Some("upsertData");
    let key = action.get("key").and_then(Value::as_str).unwrap_or_default();
    if let Some(members) = record(value.get("object")) {
        if upsert && !key_names_member(key, members) {
            return Some(fail(
                format!("{at}.key"),
                "upsertData key pointer must start with an object value member, non-null when that member is a literal",
            ));
        }
        let mut names: Vec<&String> = members.keys().collect();
        names.sort_by(|a, b| cmp_utf16(a, b));
        let invalid = names
            .into_iter()
            .find(|name| record(members.get(*name)).and_then(|m| m.get("value")).is_some_and(|literal| data_write_invalid(literal, ctx)))?;
        return Some(fail(format!("{at}.value.object.{invalid}.value"), WRITE_VALUE));
    }
    let literal = value.get("value");
    if upsert && let Some(literal) = literal {
        let identity = resolve_pointer(literal, key);
        if identity.is_none_or(Value::is_null) {
            return Some(fail(format!("{at}.value.value"), "upsertData key pointer must be present and non-null in the literal value"));
        }
    }
    literal.filter(|literal| data_write_invalid(literal, ctx)).map(|_| fail(format!("{at}.value.value"), WRITE_VALUE))
}

// ---------------------------------------------------------------------------------------------
// Requests
// ---------------------------------------------------------------------------------------------

fn request_error(action: &Located<'_>, data: Option<&Value>) -> Failure {
    let (value, at) = (action.value, action.path.as_str());
    match value.get("type").and_then(Value::as_str) {
        Some("emit") if value.get("name").is_some_and(|n| n == REQUEST_EVENT) => {
            Some(fail(format!("{at}.name"), format!("The emit name {REQUEST_EVENT} is reserved for request events")))
        }
        Some("request") => request_action_error(value, at)
            .or_else(|| append_error(value, at, Some(data.unwrap_or(&Value::Null))))
            .or_else(|| keyed_target_error(value, at, data)),
        _ => None,
    }
}

fn request_action_error(action: &Map<String, Value>, at: &str) -> Failure {
    if let Some(url) = action.get("url").and_then(Value::as_str)
        && let Some(message) = url_error(url)
    {
        return Some(fail(format!("{at}.url"), message));
    }
    let method = action.get("method").and_then(Value::as_str).unwrap_or("GET");
    if action.contains_key("body") && matches!(method, "GET" | "HEAD") {
        return Some(fail(format!("{at}.body"), "A GET or HEAD request cannot have a body"));
    }
    if action.contains_key("member") && !action.contains_key("where") {
        return Some(fail(format!("{at}.member"), "member requires where"));
    }
    if action.contains_key("where") && !action.get("into").is_some_and(Value::is_string) {
        return Some(fail(format!("{at}.where"), "where requires into"));
    }
    if let Some(message) = action.get("into").and_then(Value::as_str).and_then(|into| crate::platform::into_error(into, "request")) {
        return Some(fail(format!("{at}.into"), message));
    }
    append_error(action, at, None)
        .or_else(|| entry_error(action.get("headers"), at, "headers"))
        .or_else(|| entry_error(action.get("query"), at, "query"))
}

fn url_error(url: &str) -> Option<&'static str> {
    if url.contains('{') {
        let literal = |scheme: &str| {
            url.len() >= scheme.len() && url.is_char_boundary(scheme.len()) && url[..scheme.len()].eq_ignore_ascii_case(scheme)
        };
        return (!(literal("http://") || literal("https://")))
            .then_some("A templated request url must start with a literal http:// or https://");
    }
    (!crate::http_url::is_http_url(url)).then_some("A request url must be an absolute http or https URL")
}

fn append_error(action: &Map<String, Value>, at: &str, data: Option<&Value>) -> Failure {
    let to = record(action.get("append")).and_then(|a| a.get("to")).and_then(Value::as_str)?;
    let path = format!("{at}.append.to");
    if let Some(message) = crate::platform::into_error(to, "request") {
        return Some(fail(path, message));
    }
    if let Some(into) = action.get("into").and_then(Value::as_str)
        && (to == into || to.starts_with(&format!("{into}/")) || into.starts_with(&format!("{to}/")))
    {
        return Some(fail(path, "append.to must not overlap into"));
    }
    if let Some(data) = data
        && !to.split('/').any(|segment| segment == "{index}")
        && let Some(target) = to.strip_prefix("/data").and_then(|pointer| resolve_pointer(data, pointer))
        && !target.is_array()
    {
        return Some(fail(path, "append.to must name an array"));
    }
    None
}

fn keyed_target_error(action: &Map<String, Value>, at: &str, data: Option<&Value>) -> Failure {
    let into = action.get("into").and_then(Value::as_str)?;
    if !action.get("where").is_some_and(is_truthy) || has_index(into) {
        return None;
    }
    let target = resolve_pointer(data?, data_path_pointer(into)?)?;
    (!target.is_array()).then(|| fail(format!("{at}.into"), "Keyed request into target is not an array"))
}

fn forbidden_header(name: &str) -> bool {
    let lower = name.to_lowercase();
    matches!(
        lower.as_str(),
        "host"
            | "connection"
            | "upgrade"
            | "transfer-encoding"
            | "content-length"
            | "te"
            | "trailer"
            | "keep-alive"
            | "cookie"
            | "origin"
            | "expect"
    ) || lower.starts_with("proxy-")
}

fn header_name_ok(name: &str) -> bool {
    !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
}

/// An invalid header name, or one repeated in another letter case (names are case-insensitive).
fn header_name_problem(name: &str, seen: &mut Vec<String>) -> Option<&'static str> {
    if forbidden_header(name) {
        return Some("Forbidden request header");
    }
    if !header_name_ok(name) {
        return Some("Invalid header name");
    }
    let lower = name.to_lowercase();
    if seen.contains(&lower) {
        return Some("Duplicate header name (names are case-insensitive)");
    }
    seen.push(lower);
    None
}

fn entry_error(entries: Option<&Value>, at: &str, field: &str) -> Failure {
    let mut members: Vec<(&String, &Value)> = record(entries)?.iter().collect();
    members.sort_by(|a, b| cmp_utf16(a.0, b.0));
    let base = format!("{at}.{field}");
    let mut seen = Vec::new();
    for (name, value) in members {
        let entry = key_path(&base, name);
        if field == "headers"
            && let Some(problem) = header_name_problem(name, &mut seen)
        {
            return Some(fail(entry, problem));
        }
        let literal = value.as_object().and_then(|v| v.get("value"));
        let text = value.as_str().or_else(|| literal.and_then(Value::as_str));
        if field == "headers" && text.is_some_and(|t| t.contains(['\r', '\n'])) {
            return Some(fail(entry, "CR/LF in header value"));
        }
        if let Some(literal) = literal
            && !matches!(literal, Value::String(_) | Value::Number(_) | Value::Bool(_))
        {
            return Some(fail(format!("{entry}.value"), "A header or query literal must be a string, number or boolean"));
        }
    }
    None
}

// ---------------------------------------------------------------------------------------------
// Reserved test tags
// ---------------------------------------------------------------------------------------------

pub(crate) fn reserved_test_tag_error(ctx: &Ctx<'_>) -> Failure {
    ctx.nodes.iter().find_map(|node| {
        let tag = node.value.get("testTag").and_then(Value::as_str)?;
        tag.starts_with(RESERVED_TEST_TAG).then(|| {
            fail(
                format!("{}.testTag", node.path),
                format!("testTag values starting with {RESERVED_TEST_TAG} are reserved for host controls"),
            )
        })
    })
}
