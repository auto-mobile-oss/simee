//! The mock backend engine: answers HTTP requests and keeps realtime rooms from a declarative
//! definition, with no network. Canned routes win over collections, faults are decided before either,
//! and latency and `rate` faults draw from the injected `Random`, so a run replays identically. A
//! write can broadcast to a room, and actors write on their own. Ported from AutoMobile's
//! `PrototypeMockBackend.ts` and `prototypeMockOrigin.ts`.
//!
//! The engine never waits and has no clock: [`MockBackend::advance`] tells it the time, and plays what
//! was scheduled up to then. A request is answered in three steps ([`MockBackend::latency`],
//! [`MockBackend::choose`], [`MockBackend::finish`]) with the caller's waits between them, so one that
//! is cancelled while it waits changes nothing.

mod actors;
mod binding;
mod collections;
mod rooms;
mod schema;

use crate::contract::contract;
use crate::host::{Url, max_frame_bytes};
use actors::{Actors, Write};
use binding::{BindingContext, bind_value, decode_component, match_path};
use collections::{CollectionDeps, CollectionRequest, answer_collection};
use rooms::Rooms;
use serde_json::{Value, json};
use std::collections::{BTreeMap, VecDeque};

pub use actors::MAX_PENDING as MAX_MOCK_ACTOR_PENDING;
pub use rooms::{Delivery, MemberId, Refused};
pub use schema::{
    DefinitionError, MAX_MOCK_ACTOR_DELAY_MS, MAX_MOCK_ACTOR_RUNS, MAX_MOCK_ACTOR_STEPS, MAX_MOCK_ACTORS, MAX_MOCK_BACKEND_BYTES,
    MAX_MOCK_COLLECTIONS, MAX_MOCK_FAULTS, MAX_MOCK_LATENCY_MS, MAX_MOCK_ROOM_FRAMES, MAX_MOCK_ROOM_MEMBERS, MAX_MOCK_ROOMS,
    MAX_MOCK_ROUTE_DELAY_MS, MAX_MOCK_ROUTES, MAX_MOCK_TIMELINE_MS, MIN_MOCK_ACTOR_EVERY_MS, MockActor, MockBackendDefinition,
    MockBroadcast, MockCue, MockFault, MockLatency, MockRoom, MockRoute, MockStep, MockWrite, check_definition, is_backend_id,
    is_collection_name, is_item_id, is_route_path,
};

const MAX_LOG_ENTRIES: usize = 200;
/// Backends one device may have.
pub const MAX_MOCK_BACKENDS: usize = 16;

/// Hosts under this name are mock backends (RFC 2606: it never resolves).
const ORIGIN_SUFFIX: &str = ".mock.automobile.invalid";

/// The base URL a spec asks to reach backend `id`; `wss:` for a WebSocket.
pub fn origin(id: &str) -> String {
    format!("https://{id}{ORIGIN_SUFFIX}")
}

/// What a URL under the mock suffix addresses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MockTarget {
    pub backend: String,
    /// Percent-encoded, as the URL has it.
    pub path: String,
    pub query: BTreeMap<String, String>,
}

/// The backend `url` addresses, or `None` for an ordinary destination. Any host under the suffix is
/// a mock address, one that names no valid backend too: it must never reach a DNS lookup.
pub fn target(url: &str) -> Option<MockTarget> {
    let url = Url::parse(url, &["http", "https", "ws", "wss"]).ok()?;
    let backend = url.host.strip_suffix(ORIGIN_SUFFIX)?.to_owned();
    let (path, query) = url.target.split_once('?').unwrap_or((&url.target, ""));
    let decode = |text: &str| decode_component(&text.replace('+', " "));
    let pairs = query.split('&').filter(|pair| !pair.is_empty()).map(|pair| pair.split_once('=').unwrap_or((pair, "")));
    Some(MockTarget { backend, path: path.to_owned(), query: pairs.map(|(k, v)| (decode(k), decode(v))).collect() })
}

/// A stream of numbers in `[0, 1)`, behind latency and `rate` faults.
pub trait Random: Send {
    fn next(&mut self) -> f64;
}

/// AutoMobile's seeded stream (mulberry32): one seed always gives one sequence.
pub struct Seeded(u32);

impl Seeded {
    pub fn new(seed: u32) -> Seeded {
        Seeded(seed.max(1))
    }
}

impl Random for Seeded {
    fn next(&mut self) -> f64 {
        self.0 = self.0.wrapping_add(0x6d2b_79f5);
        let mut v = self.0;
        v = (v ^ (v >> 15)).wrapping_mul(v | 1);
        v ^= v.wrapping_add((v ^ (v >> 7)).wrapping_mul(v | 61));
        f64::from(v ^ (v >> 14)) / 4_294_967_296.0
    }
}

/// The ids of created items.
pub trait Ids: Send {
    fn next(&mut self) -> String;
}

/// A request the engine answers; `path` keeps its percent-encoding.
#[derive(Debug, Clone, PartialEq)]
pub struct MockRequest {
    pub method: String,
    pub path: String,
    pub query: BTreeMap<String, String>,
    pub body: Option<Value>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MockResponse {
    pub status: u16,
    pub headers: BTreeMap<String, String>,
    pub body: Value,
}

/// Something a backend saw, numbered from 1.
#[derive(Debug, Clone, PartialEq)]
pub struct MockLogEntry {
    pub seq: u64,
    pub what: Seen,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Seen {
    /// A request that was answered.
    Request { request: MockRequest, status: u16 },
    /// A frame put into a room.
    Frame { room: String, from: FrameFrom, data: String },
}

/// Who put a frame into a room.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameFrom {
    Client,
    Publish,
    Broadcast,
}

impl MockLogEntry {
    pub fn to_json(&self) -> Value {
        match &self.what {
            Seen::Request { request, status } => {
                let mut out =
                    json!({"seq": self.seq, "method": request.method, "path": request.path, "query": request.query, "status": status});
                if let Some(body) = &request.body {
                    out["body"] = body.clone();
                }
                out
            }
            Seen::Frame { room, from, data } => {
                let from = match from {
                    FrameFrom::Client => "client",
                    FrameFrom::Publish => "publish",
                    FrameFrom::Broadcast => "broadcast",
                };
                json!({"seq": self.seq, "room": room, "from": from, "data": data})
            }
        }
    }
}

/// How a request will be answered, decided before a route's own delay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chosen {
    /// To wait before [`MockBackend::finish`].
    pub delay_ms: u64,
    by: By,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum By {
    /// The status of a fault.
    Fault(u16),
    Route(usize),
    Collection,
}

/// Why a request got no answer.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum MockError {
    /// Binding a canned route would produce more than the response cap.
    #[error("Response body exceeds {limit} bytes.")]
    ResponseTooLarge { limit: usize },
}

/// The injected sources of randomness and ids.
pub struct MockDeps {
    pub random: Box<dyn Random>,
    pub ids: Box<dyn Ids>,
}

pub struct MockBackend {
    definition: MockBackendDefinition,
    collections: BTreeMap<String, Vec<Value>>,
    fault_hits: Vec<u64>,
    rooms: Rooms,
    actors: Actors,
    /// The time last told, in milliseconds since the backend was made.
    now: u64,
    log: VecDeque<MockLogEntry>,
    seq: u64,
    deps: MockDeps,
}

fn not_found() -> MockResponse {
    MockResponse { status: 404, headers: BTreeMap::new(), body: serde_json::json!({ "error": "No such route" }) }
}

impl MockBackend {
    /// A backend at time 0.
    pub fn new(definition: MockBackendDefinition, deps: MockDeps) -> Self {
        MockBackend {
            collections: definition.collections.clone(),
            fault_hits: vec![0; definition.faults.len()],
            rooms: Rooms::new(definition.rooms.clone()),
            actors: Actors::new(definition.actors.clone()),
            now: 0,
            definition,
            log: VecDeque::new(),
            seq: 0,
            deps,
        }
    }

    pub fn route_count(&self) -> usize {
        self.definition.routes.len()
    }

    pub fn fault_count(&self) -> usize {
        self.definition.faults.len()
    }

    pub fn room_count(&self) -> usize {
        self.rooms.len()
    }

    pub fn actor_count(&self) -> usize {
        self.actors.len()
    }

    /// It is `now` milliseconds since the backend was made: what was scheduled until then happens.
    /// To be called before anything else is asked, for that to see it.
    pub fn advance(&mut self, now: u64) {
        while let Some(due) = self.actors.next().filter(|due| *due <= now) {
            self.now = self.now.max(due);
            for write in self.actors.play() {
                self.write(write);
            }
        }
        self.now = self.now.max(now);
        self.rooms.advance(self.now);
    }

    /// Requests answered and room frames seen with `seq` above `since`, oldest first; bounded to the
    /// latest 200.
    pub fn request_log(&self, since: u64) -> Vec<MockLogEntry> {
        self.log.iter().filter(|entry| entry.seq > since).cloned().collect()
    }

    /// Current collection contents, for assertions.
    pub fn snapshot(&self) -> BTreeMap<String, Vec<Value>> {
        self.collections.clone()
    }

    /// How long to wait before [`MockBackend::choose`].
    pub fn latency(&mut self) -> u64 {
        self.definition.latency_ms.map_or(0, |latency| {
            let span = (latency.max - latency.min + 1) as f64;
            latency.min + (self.deps.random.next() * span).floor() as u64
        })
    }

    /// What will answer `request`: a fault, else a canned route, else a collection.
    pub fn choose(&mut self, request: &MockRequest) -> Chosen {
        let method = request.method.to_uppercase();
        if let Some(status) = self.fault_for(&method, &request.path) {
            return Chosen { delay_ms: 0, by: By::Fault(status) };
        }
        let route = self.definition.routes.iter().position(|r| r.method == method && match_path(&r.path, &request.path).is_some());
        route.map_or(Chosen { delay_ms: 0, by: By::Collection }, |at| Chosen {
            delay_ms: self.definition.routes[at].delay_ms,
            by: By::Route(at),
        })
    }

    /// Answers `request` as `chosen`, and does what follows from it: the log, a broadcast, actors.
    pub fn finish(&mut self, request: &MockRequest, chosen: &Chosen) -> Result<MockResponse, MockError> {
        let method = request.method.to_uppercase();
        let written = match chosen.by {
            By::Collection => {
                // The path keeps its percent-encoding; names and ids are compared decoded, like route params.
                let mut segments = request.path.split('/').skip(1).map(decode_component);
                let name = segments.next().unwrap_or_default();
                let rest: Vec<String> = segments.collect();
                let asked = CollectionRequest { method: &method, rest: &rest, query: &request.query, body: request.body.as_ref() };
                self.collection(&name, &asked).map(|response| (name, response))
            }
            _ => None,
        };
        let response = match (&written, chosen.by) {
            (Some((_, response)), _) => response.clone(),
            (None, By::Fault(status)) => MockResponse { status, headers: BTreeMap::new(), body: json!({"error": "mock fault"}) },
            (None, By::Route(at)) => self.canned(at, request)?,
            (None, By::Collection) => not_found(),
        };
        self.record(Seen::Request { request: MockRequest { method: method.clone(), ..request.clone() }, status: response.status });
        // Only a collection's own answer is a stored write; a fault or canned route stored nothing.
        if let Some((name, _)) = written {
            self.broadcast(&name, &method, request, &response);
        }
        if response.status < 400 {
            for write in self.actors.on_request(&method, &request.path, &request.query, request.body.as_ref(), self.now) {
                self.write(write);
            }
        }
        Ok(response)
    }

    /// Joins the room `path` names; what greets the connection waits for [`MockBackend::take`].
    pub fn join(&mut self, path: &str, query: BTreeMap<String, String>) -> Result<MemberId, Refused> {
        self.rooms.join(path, query, self.now)
    }

    /// A frame from a member. False when it has left, or the frame is over the limit.
    pub fn send(&mut self, from: MemberId, data: &str) -> bool {
        let path = self.rooms.send(from, data);
        let sent = path.is_some();
        if let Some(room) = path {
            self.record(Seen::Frame { room, from: FrameFrom::Client, data: data.to_owned() });
        }
        sent
    }

    /// What came for a member since the last time.
    pub fn take(&mut self, who: MemberId) -> Delivery {
        self.rooms.take(who)
    }

    pub fn leave(&mut self, who: MemberId) {
        self.rooms.leave(who);
    }

    /// The agent speaks as the other side: `frame` to every member of `room`; how many it reached,
    /// or `None` for a frame over the limit.
    pub fn publish(&mut self, room: &str, frame: &Value) -> Option<usize> {
        self.put(room, frame, FrameFrom::Publish)
    }

    /// Ends every connection with `reason` and stops the actors.
    pub fn end(&mut self, reason: &str) {
        self.actors.stop();
        self.rooms.close_all(reason);
    }

    fn put(&mut self, room: &str, frame: &Value, from: FrameFrom) -> Option<usize> {
        let (room, data) = Rooms::addressed(room, frame)?;
        let reached = self.rooms.spread(&room, &data);
        self.record(Seen::Frame { room, from, data });
        Some(reached)
    }

    /// An actor's write: answered as the request would be, though nobody reads the answer. A run goes
    /// on after one that was refused, as a real server's would.
    fn write(&mut self, write: Write) {
        let rest: Vec<String> = write.id.into_iter().collect();
        let asked = CollectionRequest { method: write.method, rest: &rest, query: &BTreeMap::new(), body: write.body.as_ref() };
        self.collection(&write.collection, &asked);
    }

    /// A successful write to a collection with a broadcast sends its frame to the room it names. The
    /// write is stored and answered either way.
    fn broadcast(&mut self, name: &str, method: &str, request: &MockRequest, response: &MockResponse) {
        let Some(broadcast) = self.definition.broadcasts.get(name).filter(|b| b.on.iter().any(|on| on == method)) else { return };
        if !(200..300).contains(&response.status) {
            return;
        }
        let none = BTreeMap::new();
        let context = BindingContext { params: &none, query: &request.query, body: request.body.as_ref(), item: Some(&response.body) };
        let room = bind_value(&Value::String(broadcast.room.clone()), &context, contract().limits.count("MAX_PROTOTYPE_RESPONSE_BYTES"));
        let frame = bind_value(&broadcast.frame, &context, max_frame_bytes());
        if let (Ok(Value::String(room)), Ok(frame)) = (room, frame)
            && room.starts_with('/')
        {
            self.put(&room, &frame, FrameFrom::Broadcast);
        }
    }

    /// The status of the fault that fires, counting this request against each that matches.
    fn fault_for(&mut self, method: &str, path: &str) -> Option<u16> {
        for (at, fault) in self.definition.faults.iter().enumerate() {
            if fault.method.as_deref().is_some_and(|m| m != method) || match_path(&fault.path, path).is_none() {
                continue;
            }
            self.fault_hits[at] += 1;
            let fires = match (fault.every, fault.rate) {
                (Some(every), _) => self.fault_hits[at].is_multiple_of(every),
                (None, rate) => self.deps.random.next() < rate.unwrap_or(0.0),
            };
            if fires {
                return Some(fault.status);
            }
        }
        None
    }

    fn canned(&self, at: usize, request: &MockRequest) -> Result<MockResponse, MockError> {
        let route = &self.definition.routes[at];
        let params = match_path(&route.path, &request.path).unwrap_or_default();
        let context = BindingContext { params: &params, query: &request.query, body: request.body.as_ref(), item: None };
        let body = match &route.body {
            None => Value::Null,
            Some(body) => bind_value(body, &context, contract().limits.count("MAX_PROTOTYPE_RESPONSE_BYTES"))?,
        };
        Ok(MockResponse { status: route.status, headers: route.headers.clone(), body })
    }

    /// What collection `name` answers; `None` when there is none.
    fn collection(&mut self, name: &str, request: &CollectionRequest) -> Option<MockResponse> {
        let mut working = self.collections.get(name)?.clone();
        let others: Vec<(&String, usize)> =
            self.collections.iter().filter(|(other, _)| *other != name).map(|(other, items)| (other, schema::items_bytes(items))).collect();
        let (own, fixed) = (name.to_owned(), self.definition.fixed_bytes);
        let fits = |next: &[Value]| {
            let entries = others.iter().copied().chain(std::iter::once((&own, schema::items_bytes(next))));
            schema::backend_bytes(Some(entries), fixed) <= MAX_MOCK_BACKEND_BYTES
        };
        let response = answer_collection(&mut working, request, &mut CollectionDeps { ids: self.deps.ids.as_mut(), fits: &fits });
        self.collections.insert(name.to_owned(), working);
        Some(response)
    }

    fn record(&mut self, what: Seen) {
        self.seq += 1;
        self.log.push_back(MockLogEntry { seq: self.seq, what });
        if self.log.len() > MAX_LOG_ENTRIES {
            self.log.pop_front();
        }
    }
}
