//! The definition of a declarative mock backend: json-server style collections, canned routes and
//! faults, with their caps; plain data, no code. Ported from AutoMobile's `prototypeMockSchema.ts`.

use crate::contract::contract;
use crate::json::js_stringify;
use serde_json::{Map, Value};
use std::collections::BTreeMap;

pub const MAX_MOCK_COLLECTIONS: usize = 16;
pub const MAX_MOCK_ROUTES: usize = 64;
pub const MAX_MOCK_FAULTS: usize = 16;
/// Collection data plus routes, as JSON text.
pub const MAX_MOCK_BACKEND_BYTES: usize = 1024 * 1024;
pub const MAX_MOCK_LATENCY_MS: u64 = 10_000;
pub const MAX_MOCK_ROUTE_DELAY_MS: u64 = 10_000;

const METHODS: [&str; 5] = ["GET", "POST", "PUT", "PATCH", "DELETE"];
/// Parts of AutoMobile's definition this engine does not run yet.
const LATER: [&str; 3] = ["rooms", "broadcasts", "actors"];

/// A definition the check refused: where, and why.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{path}: {message}")]
pub struct DefinitionError {
    pub path: String,
    pub message: String,
}

fn refuse<T>(path: impl Into<String>, message: impl Into<String>) -> Result<T, DefinitionError> {
    Err(DefinitionError { path: path.into(), message: message.into() })
}

/// A canned route: answers `method` on `path` before any collection does.
#[derive(Debug, Clone, PartialEq)]
pub struct MockRoute {
    pub method: String,
    pub path: String,
    pub status: u16,
    pub headers: BTreeMap<String, String>,
    pub body: Option<Value>,
    pub delay_ms: u64,
}

/// A fault: answers `status` on every `every`-th matching request, or with probability `rate`.
#[derive(Debug, Clone, PartialEq)]
pub struct MockFault {
    pub path: String,
    pub method: Option<String>,
    pub status: u16,
    pub every: Option<u64>,
    pub rate: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MockLatency {
    pub min: u64,
    pub max: u64,
}

/// A checked backend definition.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MockBackendDefinition {
    /// Collection name to its items, each an object with a valid `id`.
    pub collections: BTreeMap<String, Vec<Value>>,
    pub routes: Vec<MockRoute>,
    pub faults: Vec<MockFault>,
    pub latency_ms: Option<MockLatency>,
    /// The seed of the random stream behind latency and `rate` faults, for the `Random` a caller builds.
    pub seed: Option<u32>,
    /// `JSON.stringify` size of the routes, which count against the backend budget.
    pub(super) routes_bytes: usize,
}

/// A backend id: `[a-z0-9][a-z0-9-]{0,30}`.
pub fn is_backend_id(id: &str) -> bool {
    let mut chars = id.chars();
    chars.next().is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && id.len() <= 31
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// A collection name: `[A-Za-z][A-Za-z0-9_-]{0,31}`.
pub fn is_collection_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && name.len() <= 32
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// An id a request path and a cursor can both name: a non-empty string or a number. `.` and `..`
/// are refused because URL normalization turns them into path navigation, so the item would exist
/// but could never be addressed.
pub fn is_item_id(id: &Value) -> bool {
    match id {
        Value::String(text) => !text.is_empty() && text != "." && text != "..",
        Value::Number(_) => true,
        _ => false,
    }
}

/// `/feed/:id`: `/`, or one or more segments of literal text or `:name` parameters.
pub fn is_route_path(path: &str) -> bool {
    if path == "/" {
        return true;
    }
    let Some(rest) = path.strip_prefix('/') else { return false };
    rest.split('/').all(|segment| match segment.strip_prefix(':') {
        Some(name) => {
            name.chars().next().is_some_and(|c| c.is_ascii_alphabetic()) && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        }
        None => !segment.is_empty() && segment.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '~' | '-')),
    })
}

fn depth_of(value: &Value) -> usize {
    match value {
        Value::Array(items) => 1 + items.iter().map(depth_of).max().unwrap_or(0),
        Value::Object(map) => 1 + map.values().map(depth_of).max().unwrap_or(0),
        _ => 0,
    }
}

fn int(value: &Value, min: u64, max: u64) -> Option<u64> {
    let number = value.as_f64()?;
    (number.fract() == 0.0 && number >= min as f64 && number <= max as f64).then_some(number as u64)
}

fn strict<'a>(value: &'a Value, path: &str, allowed: &[&str]) -> Result<&'a Map<String, Value>, DefinitionError> {
    let Some(map) = value.as_object() else { return refuse(path, "expected an object") };
    for key in map.keys() {
        if !allowed.contains(&key.as_str()) {
            return refuse(format!("{path}.{key}"), "unknown key");
        }
    }
    Ok(map)
}

fn method_of(value: &Value, path: &str) -> Result<String, DefinitionError> {
    match value.as_str() {
        Some(method) if METHODS.contains(&method) => Ok(method.to_owned()),
        _ => refuse(path, format!("method must be one of {}", METHODS.join(", "))),
    }
}

fn check_collection(name: &str, value: &Value, path: &str) -> Result<Vec<Value>, DefinitionError> {
    let max_items = contract().limits.count("MAX_PROTOTYPE_DATA_ARRAY_ITEMS");
    let max_depth = contract().limits.count("MAX_PROTOTYPE_DATA_DEPTH");
    let Some(items) = value.as_array() else { return refuse(path, format!("collection {name} must be an array")) };
    if items.len() > max_items {
        return refuse(path, format!("at most {max_items} items"));
    }
    let mut seen = std::collections::HashSet::new();
    for (at, item) in items.iter().enumerate() {
        let here = format!("{path}[{at}]");
        if !item.is_object() {
            return refuse(here, "an item must be an object");
        }
        if depth_of(item) > max_depth {
            return refuse(here, format!("items may nest at most {max_depth} levels"));
        }
        let Some(id) = item.get("id").filter(|id| is_item_id(id)) else {
            return refuse(here, "every item needs an id: a number or a non-empty string other than . and ..");
        };
        let key = match id {
            Value::String(text) => text.clone(),
            other => js_stringify(other),
        };
        if !seen.insert(key) {
            return refuse(path, "item ids must be unique within a collection");
        }
    }
    Ok(items.clone())
}

fn check_route(value: &Value, path: &str) -> Result<MockRoute, DefinitionError> {
    let map = strict(value, path, &["method", "path", "status", "headers", "body", "delayMs"])?;
    let method = method_of(map.get("method").unwrap_or(&Value::Null), &format!("{path}.method"))?;
    let route_path = match map.get("path").and_then(Value::as_str) {
        Some(text) if is_route_path(text) => text.to_owned(),
        _ => return refuse(format!("{path}.path"), "path must look like /feed/:id"),
    };
    let status = match map.get("status") {
        None => 200,
        Some(status) => int(status, 100, 599)
            .map(|n| n as u16)
            .map_or_else(|| refuse(format!("{path}.status"), "status must be an integer from 100 to 599"), Ok)?,
    };
    let mut headers = BTreeMap::new();
    if let Some(value) = map.get("headers") {
        let Some(members) = value.as_object() else { return refuse(format!("{path}.headers"), "headers must be an object") };
        for (name, header) in members {
            match header.as_str() {
                Some(text) if text.encode_utf16().count() <= 1024 => headers.insert(name.clone(), text.to_owned()),
                _ => return refuse(format!("{path}.headers.{name}"), "a header value is a string of at most 1024 characters"),
            };
        }
    }
    let max_depth = contract().limits.count("MAX_PROTOTYPE_DATA_DEPTH");
    if map.get("body").is_some_and(|body| depth_of(body) > max_depth) {
        return refuse(format!("{path}.body"), format!("body may nest at most {max_depth} levels"));
    }
    let delay_ms = match map.get("delayMs") {
        None => 0,
        Some(delay) => int(delay, 0, MAX_MOCK_ROUTE_DELAY_MS).map_or_else(
            || refuse(format!("{path}.delayMs"), format!("delayMs must be an integer from 0 to {MAX_MOCK_ROUTE_DELAY_MS}")),
            Ok,
        )?,
    };
    Ok(MockRoute { method, path: route_path, status, headers, body: map.get("body").cloned(), delay_ms })
}

fn check_fault(value: &Value, path: &str) -> Result<MockFault, DefinitionError> {
    let map = strict(value, path, &["path", "method", "status", "every", "rate"])?;
    let fault_path = match map.get("path").and_then(Value::as_str) {
        Some(text) if is_route_path(text) => text.to_owned(),
        _ => return refuse(format!("{path}.path"), "path must look like /feed/:id"),
    };
    let method = map.get("method").map(|method| method_of(method, &format!("{path}.method"))).transpose()?;
    let status = match map.get("status").and_then(|status| int(status, 400, 599)) {
        Some(status) => status as u16,
        None => return refuse(format!("{path}.status"), "status must be an integer from 400 to 599"),
    };
    let every = match map.get("every") {
        None => None,
        Some(every) => Some(
            int(every, 1, 1_000_000).map_or_else(|| refuse(format!("{path}.every"), "every must be an integer from 1 to 1000000"), Ok)?,
        ),
    };
    let rate = match map.get("rate") {
        None => None,
        Some(rate) => match rate.as_f64() {
            Some(rate) if rate > 0.0 && rate <= 1.0 => Some(rate),
            _ => return refuse(format!("{path}.rate"), "rate must be above 0 and at most 1"),
        },
    };
    if every.is_some() == rate.is_some() {
        return refuse(path, "a fault takes exactly one of every or rate");
    }
    Ok(MockFault { path: fault_path, method, status, every, rate })
}

fn check_latency(value: &Value, path: &str) -> Result<MockLatency, DefinitionError> {
    let map = strict(value, path, &["min", "max"])?;
    let read = |name: &str| {
        map.get(name)
            .and_then(|n| int(n, 0, MAX_MOCK_LATENCY_MS))
            .map_or_else(|| refuse(format!("{path}.{name}"), format!("{name} must be an integer from 0 to {MAX_MOCK_LATENCY_MS}")), Ok)
    };
    let (min, max) = (read("min")?, read("max")?);
    if min > max {
        return refuse(path, "latencyMs.min cannot exceed max");
    }
    Ok(MockLatency { min, max })
}

/// `JSON.stringify` of one collection's items.
pub(super) fn items_bytes(items: &[Value]) -> usize {
    2 + items.iter().map(|item| js_stringify(item).len()).sum::<usize>() + items.len().saturating_sub(1)
}

/// The size the backend budget counts: `JSON.stringify([collections, routes, rooms, broadcasts])`
/// with no rooms or broadcasts, where `collections` is `None` when the definition has none.
pub(super) fn backend_bytes<'a>(collections: Option<impl Iterator<Item = (&'a String, usize)>>, routes_bytes: usize) -> usize {
    let collections = collections.map_or(4, |entries| {
        let members: Vec<usize> = entries.map(|(name, bytes)| js_stringify(&Value::String(name.clone())).len() + 1 + bytes).collect();
        2 + members.iter().sum::<usize>() + members.len().saturating_sub(1)
    });
    // `[` collections `,` routes `,null,null]`
    1 + collections + 1 + routes_bytes + ",null,null]".len()
}

/// Checks a backend definition (the JSON an AutoMobile mock document holds): strict keys, the
/// collection, route and fault caps, ids, depths and the whole-backend byte budget.
pub fn check_definition(value: &Value) -> Result<MockBackendDefinition, DefinitionError> {
    let Some(map) = value.as_object() else { return refuse("", "a backend definition is an object") };
    for key in map.keys() {
        if LATER.contains(&key.as_str()) {
            return refuse(key.clone(), format!("{key} are not supported by this engine yet"));
        }
        if !["collections", "routes", "faults", "latencyMs", "seed"].contains(&key.as_str()) {
            return refuse(key.clone(), "unknown key");
        }
    }
    let mut definition = MockBackendDefinition::default();
    if let Some(collections) = map.get("collections") {
        let Some(members) = collections.as_object() else { return refuse("collections", "collections must be an object") };
        if members.len() > MAX_MOCK_COLLECTIONS {
            return refuse("collections", format!("at most {MAX_MOCK_COLLECTIONS} collections"));
        }
        for (name, items) in members {
            if !is_collection_name(name) {
                return refuse("collections", "collection names must match [A-Za-z][A-Za-z0-9_-]{0,31}");
            }
            let path = format!("collections.{name}");
            definition.collections.insert(name.clone(), check_collection(name, items, &path)?);
        }
    }
    let list = |name: &str, max: usize| -> Result<Vec<&Value>, DefinitionError> {
        match map.get(name) {
            None => Ok(Vec::new()),
            Some(Value::Array(entries)) if entries.len() <= max => Ok(entries.iter().collect()),
            Some(Value::Array(_)) => refuse(name, format!("at most {max} {name}")),
            Some(_) => refuse(name, format!("{name} must be an array")),
        }
    };
    for (at, route) in list("routes", MAX_MOCK_ROUTES)?.into_iter().enumerate() {
        definition.routes.push(check_route(route, &format!("routes[{at}]"))?);
    }
    for (at, fault) in list("faults", MAX_MOCK_FAULTS)?.into_iter().enumerate() {
        definition.faults.push(check_fault(fault, &format!("faults[{at}]"))?);
    }
    if let Some(latency) = map.get("latencyMs") {
        definition.latency_ms = Some(check_latency(latency, "latencyMs")?);
    }
    if let Some(seed) = map.get("seed") {
        match int(seed, 0, u64::from(u32::MAX)) {
            Some(seed) => definition.seed = Some(seed as u32),
            None => return refuse("seed", "seed must be an integer from 0 to 4294967295"),
        }
    }
    definition.routes_bytes = map.get("routes").map_or(4, |routes| js_stringify(routes).len());
    let bytes = backend_bytes(
        map.contains_key("collections").then(|| definition.collections.iter().map(|(name, items)| (name, items_bytes(items)))),
        definition.routes_bytes,
    );
    if bytes > MAX_MOCK_BACKEND_BYTES {
        return refuse("", format!("a backend holds at most {MAX_MOCK_BACKEND_BYTES} bytes of collections and routes"));
    }
    Ok(definition)
}
