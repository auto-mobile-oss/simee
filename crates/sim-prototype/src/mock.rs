//! The mock backend engine: answers an HTTP request from a declarative definition with no network.
//! Canned routes win over collections, faults are decided before either, and latency and `rate`
//! faults draw from the injected `Random` and wait on the injected `Clock`, so a run replays
//! identically. Ported from AutoMobile's `PrototypeMockBackend.ts`; rooms, broadcasts and actors
//! are not ported yet (a definition that names them is refused).

mod binding;
mod collections;
mod schema;

use crate::contract::contract;
use binding::{BindingContext, bind_value, decode_component, match_path};
use collections::{CollectionDeps, CollectionRequest, answer_collection};
use serde_json::Value;
use std::collections::{BTreeMap, VecDeque};

pub use schema::{
    DefinitionError, MAX_MOCK_BACKEND_BYTES, MAX_MOCK_COLLECTIONS, MAX_MOCK_FAULTS, MAX_MOCK_LATENCY_MS, MAX_MOCK_ROUTE_DELAY_MS,
    MAX_MOCK_ROUTES, MockBackendDefinition, MockFault, MockLatency, MockRoute, check_definition, is_backend_id, is_collection_name,
    is_item_id, is_route_path,
};

const MAX_LOG_ENTRIES: usize = 200;

/// A stream of numbers in `[0, 1)`, behind latency and `rate` faults.
pub trait Random: Send {
    fn next(&mut self) -> f64;
}

/// The ids of created items.
pub trait Ids: Send {
    fn next(&mut self) -> String;
}

/// Where latency and route delays wait.
pub trait Clock: Send {
    fn sleep(&mut self, ms: u64);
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

/// An answered request, numbered from 1.
#[derive(Debug, Clone, PartialEq)]
pub struct MockLogEntry {
    pub seq: u64,
    pub method: String,
    pub path: String,
    pub query: BTreeMap<String, String>,
    pub status: u16,
    pub body: Option<Value>,
}

/// Why a request got no answer.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum MockError {
    /// Binding a canned route would produce more than the response cap.
    #[error("Response body exceeds {limit} bytes.")]
    ResponseTooLarge { limit: usize },
}

/// The injected sources of randomness, ids and time.
pub struct MockDeps {
    pub random: Box<dyn Random>,
    pub ids: Box<dyn Ids>,
    pub clock: Box<dyn Clock>,
}

pub struct MockBackend {
    definition: MockBackendDefinition,
    collections: BTreeMap<String, Vec<Value>>,
    fault_hits: Vec<u64>,
    log: VecDeque<MockLogEntry>,
    seq: u64,
    deps: MockDeps,
}

fn not_found() -> MockResponse {
    MockResponse { status: 404, headers: BTreeMap::new(), body: serde_json::json!({ "error": "No such route" }) }
}

impl MockBackend {
    pub fn new(definition: MockBackendDefinition, deps: MockDeps) -> Self {
        MockBackend {
            collections: definition.collections.clone(),
            fault_hits: vec![0; definition.faults.len()],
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

    /// Requests answered with `seq` above `since`, oldest first; bounded to the latest 200.
    pub fn request_log(&self, since: u64) -> Vec<MockLogEntry> {
        self.log.iter().filter(|entry| entry.seq > since).cloned().collect()
    }

    /// Current collection contents, for assertions.
    pub fn snapshot(&self) -> BTreeMap<String, Vec<Value>> {
        self.collections.clone()
    }

    /// Answers one request: latency, then faults, then canned routes, then collections.
    pub fn answer(&mut self, request: &MockRequest) -> Result<MockResponse, MockError> {
        let method = request.method.to_uppercase();
        self.wait_latency();
        let response = match self.fault_for(&method, &request.path) {
            Some(fault) => fault,
            None => match self.canned_route(&method, request)? {
                Some(route) => route,
                None => self.collection_response(&method, request).unwrap_or_else(not_found),
            },
        };
        self.record(&method, request, &response);
        Ok(response)
    }

    fn wait_latency(&mut self) {
        let Some(latency) = self.definition.latency_ms else { return };
        let span = (latency.max - latency.min + 1) as f64;
        let wait = latency.min + (self.deps.random.next() * span).floor() as u64;
        if wait > 0 {
            self.deps.clock.sleep(wait);
        }
    }

    fn fault_for(&mut self, method: &str, path: &str) -> Option<MockResponse> {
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
                return Some(MockResponse {
                    status: fault.status,
                    headers: BTreeMap::new(),
                    body: serde_json::json!({ "error": "mock fault" }),
                });
            }
        }
        None
    }

    fn canned_route(&mut self, method: &str, request: &MockRequest) -> Result<Option<MockResponse>, MockError> {
        let Some((route, params)) = self.definition.routes.iter().find_map(|route| {
            (route.method == method).then(|| match_path(&route.path, &request.path).map(|params| (route, params))).flatten()
        }) else {
            return Ok(None);
        };
        if route.delay_ms > 0 {
            self.deps.clock.sleep(route.delay_ms);
        }
        let context = BindingContext { params: &params, query: &request.query, body: request.body.as_ref() };
        let body = match &route.body {
            None => Value::Null,
            Some(body) => bind_value(body, &context, contract().limits.count("MAX_PROTOTYPE_RESPONSE_BYTES"))?,
        };
        Ok(Some(MockResponse { status: route.status, headers: route.headers.clone(), body }))
    }

    fn collection_response(&mut self, method: &str, request: &MockRequest) -> Option<MockResponse> {
        // The path keeps its percent-encoding; names and ids are compared decoded, like route params.
        let mut segments = request.path.split('/').map(decode_component);
        let name = {
            segments.next();
            segments.next()?
        };
        let rest: Vec<String> = segments.collect();
        let items = self.collections.get(&name)?;
        let snapshot_others: Vec<(&String, usize)> = self
            .collections
            .iter()
            .filter(|(other, _)| **other != name)
            .map(|(other, items)| (other, schema::items_bytes(items)))
            .collect();
        let routes_bytes = self.definition.routes_bytes;
        let fits = |next: &[Value]| {
            let entries = snapshot_others.iter().copied().chain(std::iter::once((&name, schema::items_bytes(next))));
            schema::backend_bytes(Some(entries), routes_bytes) <= MAX_MOCK_BACKEND_BYTES
        };
        let mut working = items.clone();
        let response = answer_collection(
            &mut working,
            &CollectionRequest { method, rest: &rest, query: &request.query, body: request.body.as_ref() },
            &mut CollectionDeps { ids: self.deps.ids.as_mut(), fits: &fits },
        );
        self.collections.insert(name, working);
        Some(response)
    }

    fn record(&mut self, method: &str, request: &MockRequest, response: &MockResponse) {
        self.seq += 1;
        self.log.push_back(MockLogEntry {
            seq: self.seq,
            method: method.to_owned(),
            path: request.path.clone(),
            query: request.query.clone(),
            status: response.status,
            body: request.body.clone(),
        });
        if self.log.len() > MAX_LOG_ENTRIES {
            self.log.pop_front();
        }
    }
}
