//! The mock backends of a device (#2532): what a prototype asks of `https://<id>.mock.automobile.invalid`
//! is answered by `sim_prototype::mock`'s engine in this process. No address is looked up, no
//! connection made and the egress policy not asked. A backend lives until it is cleared or replaced,
//! or this process ends; its clock starts when it is defined.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};
use sim_prototype::host::{Answered, Call, Open, Problem, max_response_bytes};
use sim_prototype::mock::{
    Delivery, Ids, MAX_MOCK_BACKENDS, MockBackend, MockBackendDefinition, MockDeps, MockRequest, MockTarget, Seeded, check_definition,
    is_backend_id, origin,
};

use super::net::{Closed, Command, End, TICK, Tells};
use crate::prototype::lock;

struct Backend {
    engine: Mutex<MockBackend>,
    since: Instant,
}

impl Backend {
    fn new(definition: MockBackendDefinition) -> Backend {
        let seed = definition.seed.unwrap_or_else(|| u32::from_le_bytes(random()));
        let deps = MockDeps { random: Box::new(Seeded::new(seed)), ids: Box::new(Uuids) };
        Backend { engine: Mutex::new(MockBackend::new(definition, deps)), since: Instant::now() }
    }

    /// Does `ask` on the engine as it is now.
    fn ask<T>(&self, ask: impl FnOnce(&mut MockBackend) -> T) -> T {
        let mut engine = lock(&self.engine);
        engine.advance(u64::try_from(self.since.elapsed().as_millis()).unwrap_or(u64::MAX));
        ask(&mut engine)
    }
}

/// Random bytes; zeros, still good for a demo, when the system has none.
fn random<const N: usize>() -> [u8; N] {
    let mut bytes = [0; N];
    let _ = sim_core::entropy::fill(&mut bytes);
    bytes
}

/// Ids as AutoMobile's: a version 4 UUID each.
struct Uuids;

impl Ids for Uuids {
    fn next(&mut self) -> String {
        let bits = (u128::from_be_bytes(random()) & !(0xf << 76 | 0x3 << 62)) | 0x4 << 76 | 0x2 << 62;
        let hex = format!("{bits:032x}");
        [&hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..]].join("-")
    }
}

/// One device's backends, by id.
#[derive(Clone, Default)]
pub(in crate::prototype) struct Mocks(Arc<Mutex<BTreeMap<String, Arc<Backend>>>>);

/// Reads `definitions`, `{id: definition}`: all of them, or the first problem.
pub(in crate::prototype) fn check(definitions: &Map<String, Value>) -> Result<Vec<(String, MockBackendDefinition)>, String> {
    let read = |(id, definition): (&String, &Value)| {
        if !is_backend_id(id) {
            return Err(format!("the mock backend id \"{id}\" isn't 1 to 31 of a-z, 0-9 and -, starting with a letter or a digit"));
        }
        let definition = check_definition(definition).map_err(|e| {
            let at = if e.path.is_empty() { String::new() } else { format!(".{}", e.path) };
            format!("invalid mock backend definition at {id}{at}: {}", e.message)
        })?;
        Ok((id.clone(), definition))
    };
    definitions.iter().map(read).collect()
}

impl Mocks {
    /// Defines or replaces each backend, or none when there would be too many. A replaced one loses
    /// what it held, and its connections are closed.
    pub fn define(&self, definitions: Vec<(String, MockBackendDefinition)>) -> Result<(), String> {
        let mut all = lock(&self.0);
        let new = definitions.iter().filter(|(id, _)| !all.contains_key(id)).count();
        if all.len() + new > MAX_MOCK_BACKENDS {
            return Err(format!("a device may have at most {MAX_MOCK_BACKENDS} mock backends: `clear_backend` one first"));
        }
        for (id, definition) in definitions {
            let old = all.insert(id.clone(), Arc::new(Backend::new(definition)));
            if let Some(old) = old {
                old.ask(|b| b.end(&format!("Mock backend \"{id}\" was replaced.")));
            }
        }
        Ok(())
    }

    /// Whether there was one to clear; its connections are closed.
    pub fn clear(&self, id: &str) -> bool {
        let old = lock(&self.0).remove(id);
        old.inspect(|old| old.ask(|b| b.end(&format!("Mock backend \"{id}\" was cleared.")))).is_some()
    }

    pub fn ids(&self) -> Vec<String> {
        lock(&self.0).keys().cloned().collect()
    }

    fn find(&self, id: &str) -> Option<Arc<Backend>> {
        lock(&self.0).get(id).cloned()
    }

    fn known(&self, id: &str) -> Result<Arc<Backend>, String> {
        self.find(id).ok_or_else(|| format!("no mock backend \"{id}\" is defined on this device"))
    }

    /// What `define_backend` answers: the backend's address and the size of each part.
    pub fn describe(&self, id: &str) -> Result<Value, String> {
        Ok(self.known(id)?.ask(|b| {
            let collections: BTreeMap<String, usize> = b.snapshot().into_iter().map(|(name, items)| (name, items.len())).collect();
            json!({
                "id": id, "origin": origin(id), "collections": collections, "routes": b.route_count(), "faults": b.fault_count(),
                "rooms": b.room_count(), "actors": b.actor_count(),
            })
        }))
    }

    /// The requests and frames a backend saw after number `since`.
    pub fn log(&self, id: &str, since: u64) -> Result<Vec<Value>, String> {
        Ok(self.known(id)?.ask(|b| b.request_log(since)).iter().map(sim_prototype::mock::MockLogEntry::to_json).collect())
    }

    /// Says `frame` in `room`; how many connections heard it.
    pub fn publish(&self, id: &str, room: &str, frame: &Value) -> Result<usize, String> {
        self.known(id)?
            .ask(|b| b.publish(room, frame))
            .ok_or_else(|| format!("the frame is over {} bytes", sim_prototype::host::max_frame_bytes()))
    }

    fn reached(&self, id: &str) -> Result<Arc<Backend>, Problem> {
        self.find(id).ok_or_else(|| Problem::new("network", format!("No mock backend \"{id}\" is defined.")))
    }

    /// Answers `call`. One that ends while it waits has changed nothing.
    pub(super) fn call(&self, target: MockTarget, call: &Call, end: &End) -> Result<Answered, Problem> {
        let backend = self.reached(&target.backend)?;
        // Text that is JSON is read as such, as a server would.
        let body = call.body.as_ref().map(|body| body.as_str().and_then(|t| serde_json::from_str(t).ok()).unwrap_or_else(|| body.clone()));
        let request = MockRequest { method: call.method.clone(), path: target.path, query: target.query, body };
        wait(backend.ask(MockBackend::latency), end)?;
        let chosen = backend.ask(|b| b.choose(&request));
        wait(chosen.delay_ms, end)?;
        let answer = backend.ask(|b| b.finish(&request, &chosen)).map_err(|e| Problem::new("too_large", e.to_string()))?;
        if answer.body.to_string().len() > max_response_bytes() {
            return Err(Problem::new("too_large", format!("Response body exceeds {} bytes.", max_response_bytes())));
        }
        let body = if call.method == "HEAD" { Value::Null } else { answer.body };
        Ok(Answered { status: answer.status, headers: answer.headers, body })
    }

    /// Keeps the channel `open` in the room its URL names until either side ends it. `commands` are a
    /// WebSocket's; an event stream has none.
    pub(super) fn channel(
        &self,
        target: MockTarget,
        open: &Open,
        tells: &dyn Tells,
        commands: Option<&Receiver<Command>>,
        stop: &AtomicBool,
    ) -> Result<Closed, Problem> {
        let backend = self.reached(&target.backend)?;
        let who = backend.ask(|b| b.join(&target.path, target.query)).map_err(|refused| Problem {
            code: "handshake_failed",
            message: refused.message,
            status: Some(refused.status),
        })?;
        let leave = |closed| {
            backend.ask(|b| b.leave(who));
            Ok(closed)
        };
        tells.opened(commands.and(open.protocols.first()).map(String::as_str));
        loop {
            if stop.load(Ordering::Relaxed) {
                return leave(Closed::default());
            }
            while let Some(command) = commands.and_then(|c| c.try_recv().ok()) {
                match command {
                    Command::Send(data) => drop(backend.ask(|b| b.send(who, &data))),
                    Command::Close(code, reason) => return leave(Closed { code: code.or(Some(1000)), reason }),
                }
            }
            let Delivery { frames, closed } = backend.ask(|b| b.take(who));
            if !frames.iter().all(|frame| tells.message(frame, None, None)) {
                return leave(Closed::default());
            }
            if let Some((code, reason)) = closed {
                return Ok(commands.map_or_else(Closed::default, |_| Closed { code: Some(code), reason: Some(reason) }));
            }
            std::thread::sleep(TICK);
        }
    }
}

fn wait(ms: u64, end: &End) -> Result<(), Problem> {
    let until = Instant::now() + Duration::from_millis(ms);
    loop {
        let left = end.left()?;
        let ahead = until.saturating_duration_since(Instant::now());
        if ahead.is_zero() {
            return Ok(());
        }
        std::thread::sleep(ahead.min(left).min(TICK));
    }
}

#[cfg(test)]
mod tests;
