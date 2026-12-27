//! The definition of a declarative mock backend: json-server style collections, canned routes,
//! faults, realtime rooms, broadcasts and actors, with their caps; plain data, no code. Ported from
//! AutoMobile's `prototypeMockSchema.ts`.

use crate::contract::contract;
use crate::json::js_stringify;
use serde_json::{Map, Value};
use std::collections::BTreeMap;

pub const MAX_MOCK_COLLECTIONS: usize = 16;
pub const MAX_MOCK_ROUTES: usize = 64;
pub const MAX_MOCK_FAULTS: usize = 16;
pub const MAX_MOCK_ROOMS: usize = 64;
/// Connections per room path.
pub const MAX_MOCK_ROOM_MEMBERS: usize = 64;
pub const MAX_MOCK_ROOM_FRAMES: usize = 64;
/// A timeline entry fires at most this long after its connection opened.
pub const MAX_MOCK_TIMELINE_MS: u64 = 600_000;
pub const MAX_MOCK_ACTORS: usize = 16;
pub const MAX_MOCK_ACTOR_STEPS: usize = 64;
pub const MAX_MOCK_ACTOR_DELAY_MS: u64 = 600_000;
pub const MIN_MOCK_ACTOR_EVERY_MS: u64 = 100;
pub const MAX_MOCK_ACTOR_RUNS: u64 = 10_000;
/// Collection data plus routes, rooms and broadcasts, as JSON text.
pub const MAX_MOCK_BACKEND_BYTES: usize = 1024 * 1024;
pub const MAX_MOCK_LATENCY_MS: u64 = 10_000;
pub const MAX_MOCK_ROUTE_DELAY_MS: u64 = 10_000;

const METHODS: [&str; 5] = ["GET", "POST", "PUT", "PATCH", "DELETE"];
const WRITE_METHODS: [&str; 3] = ["POST", "PUT", "PATCH"];
/// Actor steps AutoMobile names and refuses.
const LATER_STEPS: [(&str, &str); 3] = [
    ("publish", "an actor writes to collections; a broadcast sends its write to a room"),
    ("advance", "mock backends have no routes along a polyline"),
    ("notify", "mock backends cannot deliver simulated push"),
];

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

/// A realtime room: a WebSocket or an event stream to a path that matches joins the room of that path.
#[derive(Debug, Clone, PartialEq)]
pub struct MockRoom {
    pub path: String,
    /// Sent to each connection as it opens, before anything else.
    pub on_connect: Vec<Value>,
    /// A client's send comes back to that client.
    pub echo: bool,
    /// A client's send goes to every other member of the same room path.
    pub relay: bool,
    /// Scripted frames, each so many milliseconds after its connection opened.
    pub timeline: Vec<(u64, Value)>,
}

/// What a successful write to a collection sends, and to which room.
#[derive(Debug, Clone, PartialEq)]
pub struct MockBroadcast {
    /// The room path, e.g. `/rooms/{item:/roomId}`.
    pub room: String,
    pub frame: Value,
    /// The methods that broadcast; `POST` alone unless the definition says.
    pub on: Vec<String>,
}

/// What starts an actor's run.
#[derive(Debug, Clone, PartialEq)]
pub enum MockCue {
    /// A request that succeeded.
    Request { method: String, path: String },
    /// So often, this many times.
    Every { ms: u64, runs: u64 },
}

/// The other side of a demo: scripted writes to the backend's collections.
#[derive(Debug, Clone, PartialEq)]
pub struct MockActor {
    pub cue: MockCue,
    pub after_ms: u64,
    pub steps: Vec<MockStep>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MockStep {
    /// How long after the step before.
    pub after_ms: u64,
    /// `None` only waits.
    pub write: Option<MockWrite>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MockWrite {
    /// `POST`, `PATCH` or `DELETE`.
    pub method: &'static str,
    pub collection: String,
    pub id: Option<Value>,
    pub value: Option<Value>,
}

/// A checked backend definition.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MockBackendDefinition {
    /// Collection name to its items, each an object with a valid `id`.
    pub collections: BTreeMap<String, Vec<Value>>,
    pub routes: Vec<MockRoute>,
    pub faults: Vec<MockFault>,
    pub rooms: Vec<MockRoom>,
    /// By collection name.
    pub broadcasts: BTreeMap<String, MockBroadcast>,
    pub actors: Vec<MockActor>,
    pub latency_ms: Option<MockLatency>,
    /// The seed of the random stream behind latency and `rate` faults, for the `Random` a caller builds.
    pub seed: Option<u32>,
    /// `JSON.stringify` size of the routes, rooms and broadcasts, which count against the backend budget.
    pub(super) fixed_bytes: usize,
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

/// The size the backend budget counts: `JSON.stringify([collections, routes, rooms, broadcasts])`,
/// where `fixed` is the size of the last three and `collections` is `None` when the definition has none.
pub(super) fn backend_bytes<'a>(collections: Option<impl Iterator<Item = (&'a String, usize)>>, fixed: usize) -> usize {
    let collections = collections.map_or(4, |entries| {
        let members: Vec<usize> = entries.map(|(name, bytes)| js_stringify(&Value::String(name.clone())).len() + 1 + bytes).collect();
        2 + members.iter().sum::<usize>() + members.len().saturating_sub(1)
    });
    // Brackets and the commas between the four.
    2 + 3 + collections + fixed
}

fn check_frame(value: Option<&Value>, path: &str) -> Result<Value, DefinitionError> {
    let max_depth = contract().limits.count("MAX_PROTOTYPE_DATA_DEPTH");
    match value {
        None => refuse(path, "a frame is required"),
        Some(frame) if depth_of(frame) > max_depth => refuse(path, format!("a frame may nest at most {max_depth} levels")),
        Some(frame) => Ok(frame.clone()),
    }
}

fn check_flag(map: &Map<String, Value>, name: &str, path: &str) -> Result<bool, DefinitionError> {
    match map.get(name) {
        None => Ok(false),
        Some(Value::Bool(on)) => Ok(*on),
        Some(_) => refuse(format!("{path}.{name}"), format!("{name} must be true or false")),
    }
}

/// `name` of `map`, an array of at most `max` entries; empty when it is absent.
fn check_list<'a>(map: &'a Map<String, Value>, name: &str, max: usize, path: &str) -> Result<&'a [Value], DefinitionError> {
    match map.get(name) {
        None => Ok(&[]),
        Some(Value::Array(entries)) if entries.len() <= max => Ok(entries),
        Some(Value::Array(_)) => refuse(path, format!("at most {max} {name}")),
        Some(_) => refuse(path, format!("{name} must be an array")),
    }
}

/// `name` of `map`, a whole number of milliseconds.
fn check_ms(map: &Map<String, Value>, name: &str, min: u64, max: u64, path: &str) -> Result<Option<u64>, DefinitionError> {
    match map.get(name) {
        None => Ok(None),
        Some(ms) => int(ms, min, max)
            .map_or_else(|| refuse(format!("{path}.{name}"), format!("{name} must be an integer from {min} to {max}")), |ms| Ok(Some(ms))),
    }
}

fn check_room(value: &Value, path: &str) -> Result<MockRoom, DefinitionError> {
    let map = strict(value, path, &["path", "onConnect", "echo", "relay", "timeline"])?;
    let room_path = match map.get("path").and_then(Value::as_str) {
        Some(text) if is_route_path(text) => text.to_owned(),
        _ => return refuse(format!("{path}.path"), "path must look like /rooms/:roomId"),
    };
    let mut on_connect = Vec::new();
    for (at, frame) in check_list(map, "onConnect", MAX_MOCK_ROOM_FRAMES, &format!("{path}.onConnect"))?.iter().enumerate() {
        on_connect.push(check_frame(Some(frame), &format!("{path}.onConnect[{at}]"))?);
    }
    let mut timeline = Vec::new();
    for (at, entry) in check_list(map, "timeline", MAX_MOCK_ROOM_FRAMES, &format!("{path}.timeline"))?.iter().enumerate() {
        let here = format!("{path}.timeline[{at}]");
        let entry = strict(entry, &here, &["afterMs", "frame"])?;
        let Some(after) = check_ms(entry, "afterMs", 0, MAX_MOCK_TIMELINE_MS, &here)? else {
            return refuse(format!("{here}.afterMs"), "afterMs is required");
        };
        timeline.push((after, check_frame(entry.get("frame"), &format!("{here}.frame"))?));
    }
    Ok(MockRoom { path: room_path, on_connect, echo: check_flag(map, "echo", path)?, relay: check_flag(map, "relay", path)?, timeline })
}

fn check_broadcast(value: &Value, path: &str) -> Result<MockBroadcast, DefinitionError> {
    let map = strict(value, path, &["room", "frame", "on"])?;
    let room = match map.get("room").and_then(Value::as_str) {
        Some(room) if room.starts_with('/') && room.encode_utf16().count() <= 256 => room.to_owned(),
        _ => return refuse(format!("{path}.room"), "room must be a path of at most 256 characters"),
    };
    let on = match map.get("on") {
        None => vec!["POST".to_owned()],
        Some(on) => on
            .as_array()
            .filter(|on| (1..=WRITE_METHODS.len()).contains(&on.len()))
            .and_then(|on| on.iter().map(|m| m.as_str().filter(|m| WRITE_METHODS.contains(m)).map(str::to_owned)).collect())
            .map_or_else(|| refuse(format!("{path}.on"), format!("on must name one or more of {}", WRITE_METHODS.join(", "))), Ok)?,
    };
    Ok(MockBroadcast { room, frame: check_frame(map.get("frame"), &format!("{path}.frame"))?, on })
}

fn check_step(value: &Value, path: &str) -> Result<MockStep, DefinitionError> {
    let map = strict(value, path, &["afterMs", "append", "update", "remove", "id", "value", "publish", "advance", "notify"])?;
    for (key, why) in LATER_STEPS {
        if map.contains_key(key) {
            return refuse(format!("{path}.{key}"), format!("{key} is not supported: {why}"));
        }
    }
    let after = check_ms(map, "afterMs", 0, MAX_MOCK_ACTOR_DELAY_MS, path)?;
    let mut kinds = [("append", "POST"), ("update", "PATCH"), ("remove", "DELETE")].into_iter().filter(|(kind, _)| map.contains_key(*kind));
    let kind = kinds.next();
    if kinds.next().is_some() {
        return refuse(path, "a step takes at most one of append, update or remove");
    }
    if kind.is_none() && after.is_none() {
        return refuse(path, "a step needs append, update, remove or afterMs");
    }
    let named = kind.map(|(kind, _)| kind);
    if matches!(named, Some("append" | "update")) != map.contains_key("value") {
        return refuse(format!("{path}.value"), "value goes with append or update");
    }
    if matches!(named, Some("update" | "remove")) != map.contains_key("id") {
        return refuse(format!("{path}.id"), "id goes with update or remove");
    }
    let write = match kind {
        None => None,
        Some((kind, method)) => {
            let Some(collection) = map[kind].as_str().filter(|name| is_collection_name(name)) else {
                return refuse(format!("{path}.{kind}"), format!("{kind} must name a collection"));
            };
            let id = match map.get("id") {
                Some(Value::String(id)) if id.is_empty() || id.encode_utf16().count() > 256 => {
                    return refuse(format!("{path}.id"), "id is 1 to 256 characters");
                }
                Some(id) if !(id.is_string() || id.is_number()) => return refuse(format!("{path}.id"), "id must be a string or a number"),
                id => id.cloned(),
            };
            let max_depth = contract().limits.count("MAX_PROTOTYPE_DATA_DEPTH");
            let value = map.get("value");
            if value.is_some_and(|v| !v.is_object() || depth_of(v) > max_depth) {
                return refuse(format!("{path}.value"), format!("value must be an object that nests at most {max_depth} levels"));
            }
            Some(MockWrite { method, collection: collection.to_owned(), id, value: value.cloned() })
        }
    };
    Ok(MockStep { after_ms: after.unwrap_or(0), write })
}

fn check_actor(value: &Value, path: &str) -> Result<MockActor, DefinitionError> {
    let map = strict(value, path, &["on", "every", "maxRuns", "afterMs", "do"])?;
    let every = check_ms(map, "every", MIN_MOCK_ACTOR_EVERY_MS, MAX_MOCK_ACTOR_DELAY_MS, path)?;
    let runs = check_ms(map, "maxRuns", 1, MAX_MOCK_ACTOR_RUNS, path)?;
    let cue = match (map.get("on"), every, runs) {
        (Some(on), None, None) => {
            let here = format!("{path}.on");
            let route = strict(on, &here, &["route"])?.get("route").and_then(Value::as_str).and_then(|r| r.split_once(' '));
            match route {
                Some((method, route)) if METHODS.contains(&method) && is_route_path(route) => {
                    MockCue::Request { method: method.to_owned(), path: route.to_owned() }
                }
                _ => return refuse(format!("{here}.route"), "route must look like \"POST /feed/:id\""),
            }
        }
        (None, Some(ms), Some(runs)) => MockCue::Every { ms, runs },
        (Some(_), None, Some(_)) | (None, Some(_), None) => {
            return refuse(path, "every needs maxRuns, and maxRuns goes only with every");
        }
        _ => return refuse(path, "an actor takes exactly one of on or every"),
    };
    let after_ms = check_ms(map, "afterMs", 0, MAX_MOCK_ACTOR_DELAY_MS, path)?.unwrap_or(0);
    let entries = check_list(map, "do", MAX_MOCK_ACTOR_STEPS, &format!("{path}.do"))?;
    if entries.is_empty() {
        return refuse(format!("{path}.do"), "an actor needs at least one step");
    }
    let mut steps = Vec::new();
    for (at, step) in entries.iter().enumerate() {
        steps.push(check_step(step, &format!("{path}.do[{at}]"))?);
    }
    Ok(MockActor { cue, after_ms, steps })
}

/// Checks a backend definition (the JSON an AutoMobile mock document holds): strict keys, the
/// caps of each part, ids, depths, the collections that broadcasts and actors name, and the
/// whole-backend byte budget.
pub fn check_definition(value: &Value) -> Result<MockBackendDefinition, DefinitionError> {
    let Some(map) = value.as_object() else { return refuse("", "a backend definition is an object") };
    for key in map.keys() {
        if !["collections", "routes", "faults", "rooms", "broadcasts", "actors", "latencyMs", "seed"].contains(&key.as_str()) {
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
    for (at, route) in check_list(map, "routes", MAX_MOCK_ROUTES, "routes")?.iter().enumerate() {
        definition.routes.push(check_route(route, &format!("routes[{at}]"))?);
    }
    for (at, fault) in check_list(map, "faults", MAX_MOCK_FAULTS, "faults")?.iter().enumerate() {
        definition.faults.push(check_fault(fault, &format!("faults[{at}]"))?);
    }
    for (at, room) in check_list(map, "rooms", MAX_MOCK_ROOMS, "rooms")?.iter().enumerate() {
        definition.rooms.push(check_room(room, &format!("rooms[{at}]"))?);
    }
    if let Some(broadcasts) = map.get("broadcasts") {
        let Some(members) = broadcasts.as_object() else { return refuse("broadcasts", "broadcasts must be an object") };
        for (name, broadcast) in members {
            if !definition.collections.contains_key(name) {
                return refuse("broadcasts", "every broadcasts key must name a collection");
            }
            definition.broadcasts.insert(name.clone(), check_broadcast(broadcast, &format!("broadcasts.{name}"))?);
        }
    }
    for (at, actor) in check_list(map, "actors", MAX_MOCK_ACTORS, "actors")?.iter().enumerate() {
        let actor = check_actor(actor, &format!("actors[{at}]"))?;
        for (index, step) in actor.steps.iter().enumerate() {
            if let Some(write) = step.write.as_ref().filter(|w| !definition.collections.contains_key(&w.collection)) {
                return refuse(format!("actors[{at}].do[{index}]"), format!("no collection named \"{}\"", write.collection));
            }
        }
        definition.actors.push(actor);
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
    // An absent part is `null` in the array.
    definition.fixed_bytes = ["routes", "rooms", "broadcasts"].iter().map(|part| map.get(*part).map_or(4, |v| js_stringify(v).len())).sum();
    let bytes = backend_bytes(
        map.contains_key("collections").then(|| definition.collections.iter().map(|(name, items)| (name, items_bytes(items)))),
        definition.fixed_bytes,
    );
    if bytes > MAX_MOCK_BACKEND_BYTES {
        return refuse("", format!("a backend holds at most {MAX_MOCK_BACKEND_BYTES} bytes of collections, routes, rooms and broadcasts"));
    }
    Ok(definition)
}
