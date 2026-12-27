//! Scripted actors: timed and request-triggered writes to a mock backend's collections, so a demo has
//! "the other side" (a reply arrives, an order moves on) with no one patching `/data`. A run's steps
//! go in order, each `afterMs` after the one before; a step with no delay applies at once. Ported
//! from AutoMobile's `PrototypeMockActors.ts`: its timers are a schedule here, which the engine
//! plays forward to the time it is asked something, so a write lands with the time it was due.

use super::binding::{BindingContext, bind_value, match_path};
use super::collections::js_string;
use super::schema::{MockActor, MockCue, MockWrite};
use crate::contract::contract;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::Arc;

/// Steps scheduled across all runs; one past this is dropped, and its run ends. The next run of an
/// `every` actor isn't counted, so a full schedule drops runs and keeps the cadence.
pub const MAX_PENDING: usize = 256;

/// What the request that started a run gives its placeholders.
#[derive(Default)]
struct Cause {
    params: BTreeMap<String, String>,
    query: BTreeMap<String, String>,
    body: Option<Value>,
}

enum Due {
    /// The `run`th run of an `every` actor, counted from 1.
    Run {
        actor: usize,
        run: u64,
    },
    Step {
        actor: usize,
        step: usize,
        cause: Arc<Cause>,
    },
}

/// A write to a collection, its placeholders bound.
#[derive(Debug, PartialEq)]
pub(super) struct Write {
    pub method: &'static str,
    pub collection: String,
    pub id: Option<String>,
    pub body: Option<Value>,
}

#[derive(Default)]
pub(super) struct Actors {
    actors: Vec<MockActor>,
    /// By when, then in the order they were scheduled.
    ahead: BTreeMap<(u64, u64), Due>,
    scheduled: u64,
}

impl Actors {
    /// Starts every `every` actor at time 0: its run k begins at `afterMs + k * every`.
    pub fn new(actors: Vec<MockActor>) -> Actors {
        let mut all = Actors { actors, ..Actors::default() };
        for at in 0..all.actors.len() {
            if let MockCue::Every { ms, .. } = all.actors[at].cue {
                all.schedule(all.actors[at].after_ms + ms, Due::Run { actor: at, run: 1 });
            }
        }
        all
    }

    pub fn len(&self) -> usize {
        self.actors.len()
    }

    fn schedule(&mut self, at: u64, due: Due) {
        let steps = || self.ahead.values().filter(|d| matches!(d, Due::Step { .. })).count();
        if matches!(due, Due::Step { .. }) && steps() >= MAX_PENDING {
            return;
        }
        self.ahead.insert((at, self.scheduled), due);
        self.scheduled += 1;
    }

    /// When the next step or run is due.
    pub fn next(&self) -> Option<u64> {
        self.ahead.keys().next().map(|(at, _)| *at)
    }

    /// Plays what comes first; the writes it makes, in order.
    pub fn play(&mut self) -> Vec<Write> {
        match self.ahead.pop_first() {
            None => Vec::new(),
            Some(((now, _), Due::Step { actor, step, cause })) => {
                let mut writes: Vec<Write> = self.write(actor, step, &cause).into_iter().collect();
                writes.extend(self.run(actor, step + 1, 0, &cause, now));
                writes
            }
            Some(((now, _), Due::Run { actor, run })) => {
                if let MockCue::Every { ms, runs } = self.actors[actor].cue
                    && run < runs
                {
                    self.schedule(now + ms, Due::Run { actor, run: run + 1 });
                }
                self.run(actor, 0, 0, &Arc::default(), now)
            }
        }
    }

    /// Starts a run of each actor whose route matches a request that succeeded; the writes due at once.
    pub fn on_request(&mut self, method: &str, path: &str, query: &BTreeMap<String, String>, body: Option<&Value>, now: u64) -> Vec<Write> {
        let mut writes = Vec::new();
        for at in 0..self.actors.len() {
            let actor = &self.actors[at];
            let MockCue::Request { method: wanted, path: route } = &actor.cue else { continue };
            let Some(params) = (wanted == method).then(|| match_path(route, path)).flatten() else { continue };
            let (after, cause) = (actor.after_ms, Arc::new(Cause { params, query: query.clone(), body: body.cloned() }));
            writes.extend(self.run(at, 0, after, &cause, now));
        }
        writes
    }

    /// Goes through a run from `step` until one has to wait.
    fn run(&mut self, actor: usize, step: usize, mut lead: u64, cause: &Arc<Cause>, now: u64) -> Vec<Write> {
        let mut writes = Vec::new();
        for step in step..self.actors[actor].steps.len() {
            let wait = lead + self.actors[actor].steps[step].after_ms;
            if wait > 0 {
                self.schedule(now + wait, Due::Step { actor, step, cause: cause.clone() });
                break;
            }
            writes.extend(self.write(actor, step, cause));
            lead = 0;
        }
        writes
    }

    /// A step's write; `None` for a step that only waits, or whose value would be too large.
    fn write(&self, actor: usize, step: usize, cause: &Cause) -> Option<Write> {
        let MockWrite { method, collection, id, value } = self.actors[actor].steps[step].write.as_ref()?;
        let context = BindingContext { params: &cause.params, query: &cause.query, body: cause.body.as_ref(), item: None };
        let bind = |v: &Option<Value>| {
            v.as_ref().map(|v| bind_value(v, &context, contract().limits.count("MAX_PROTOTYPE_RESPONSE_BYTES"))).transpose().ok()
        };
        let id = bind(id)?.filter(|id| !id.is_null());
        Some(Write { method, collection: collection.clone(), id: id.map(|id| js_string(Some(&id))), body: bind(value)? })
    }

    /// Nothing is written any more.
    pub fn stop(&mut self) {
        self.ahead.clear();
        self.actors.clear();
    }
}
