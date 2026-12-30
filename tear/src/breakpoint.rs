//! `breakpoint`: `sim_netshape::breakpoint::Registry`'s holds, driven the way a relay and a user
//! drive them: a relay `open`s a hold, takes its outcome with `poll` (never `wait`) and `close`s
//! it; a user `release`s by id, with or without an edit.
//!
//! The waiting side blocks on a `Condvar` on a real thread, whose order Tear doesn't record
//! (anomalyco/tear#76), so the model has no threads: the interleaving of a relay's poll and a
//! user's release is in the actions. The registry reads `Instant::now` itself, so the clock isn't
//! an action either: a hold opened `due` has a zero timeout and stands for one whose deadline
//! has passed; a long hold has an hour and stands for one still waiting.
//!
//! Invariants:
//! - `ends-once`: every hold ends exactly once: by a release (its note says so, and says "edited"
//!   for an edit), or, when due, by its deadline; `poll` gives that end once and then nothing; a
//!   live hold accepts a release; after a drain, nothing is listed.
//! - `no-late-release`: a release after the hold ended (its outcome taken, closed, or its deadline
//!   passed before the relay polled) is refused and changes nothing; the registry lists exactly the holds not closed.
//!
//! `--plant-bug` has the relay forget a due hold (`close`) without taking its outcome through
//! `poll`: the hold never ends, and the drain finds it.
//!
//! Found: a release on a hold past its deadline that the relay hadn't polled yet was accepted
//! and edited the exchange after its timeout; `Registry::release` now refuses it.

use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sim_netshape::breakpoint::{Edit, Hold, Pause, Registry, Stage};
use sim_netshape::mock::Respond;
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World};

const BUG: &str = "forget-due-hold";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Act {
    /// A request hits a breakpoint; `due`: its deadline has already passed.
    Open { due: bool },
    /// A user releases hold `i` (counted in the order opened), edited or as it was.
    Release { i: u8, edit: bool },
    /// The relay forgets hold `i` once it has taken its outcome.
    Close { i: u8 },
    /// The relay asks hold `i` how it ended.
    Poll { i: u8 },
    /// Every hold is ended and closed, the way a relay shutting down does.
    Drain,
}

struct Mine {
    hold: Arc<Hold>,
    due: bool,
    /// A release was accepted: its edit.
    released: Option<bool>,
    /// The relay has its outcome.
    taken: bool,
    closed: bool,
}

pub struct Bench {
    reg: Registry,
    holds: Vec<Mine>,
    planted: bool,
}

fn breach(name: &str, msg: impl Into<String>) -> Failure {
    Failure::assert(name, msg.into())
}

fn edit() -> Edit {
    Edit { respond: Some(Respond { status: 200, headers: Vec::new(), body: None, body_file: None }), ..Edit::default() }
}

impl Bench {
    fn pick(&self, i: u8) -> Option<usize> {
        (!self.holds.is_empty()).then(|| usize::from(i) % self.holds.len())
    }

    fn release(&mut self, k: usize, with_edit: bool) -> Result<Value, Failure> {
        let m = &mut self.holds[k];
        let id = m.hold.id.clone();
        // A due hold is past its deadline: a release before the relay polls is refused too (the hold
        // ends by its timeout).
        let live = !m.closed && !m.taken && m.released.is_none() && !m.due;
        match self.reg.release(&id, with_edit.then(edit)) {
            Ok(_) if !live => {
                Err(breach("no-late-release", format!("`{id}` was released after it ended (taken {}, closed {})", m.taken, m.closed)))
            }
            Ok(_) => {
                m.released = Some(with_edit);
                Ok(json!({ "released": id, "edit": with_edit }))
            }
            Err(e) if live => Err(breach("ends-once", format!("a live hold `{id}` refused its release: {e}"))),
            Err(_) => Ok(json!({ "refused": id })),
        }
    }

    fn poll(&mut self, k: usize) -> Result<Value, Failure> {
        let planted = self.planted;
        let m = &mut self.holds[k];
        let id = m.hold.id.clone();
        if planted && m.due && m.released.is_none() && !m.taken {
            // The relay sees the deadline pass and forgets the hold without taking its outcome.
            self.reg.close(&m.hold);
            m.closed = true;
            return Ok(json!({ "forgot": id }));
        }
        let Some(o) = m.hold.poll() else {
            if m.released.is_some() && !m.taken {
                return Err(breach("ends-once", format!("`{id}` was released and gave no outcome")));
            }
            if m.due && !m.taken {
                return Err(breach("ends-once", format!("`{id}` is past its deadline and gave no outcome")));
            }
            return Ok(json!({ "pending": id }));
        };
        if m.taken {
            return Err(breach("ends-once", format!("`{id}` ended twice: {}", o.note)));
        }
        match m.released {
            Some(edited) => {
                if o.note.contains("timeout") || o.note.contains("edited") != edited || o.edit.is_some() != edited {
                    return Err(breach("ends-once", format!("`{id}` was released (edit {edited}) and ended as {:?}", o.note)));
                }
            }
            None if !m.due => return Err(breach("ends-once", format!("a long hold `{id}` ended by itself: {}", o.note))),
            None if !o.note.contains("timeout") || o.edit.is_some() => {
                return Err(breach("ends-once", format!("a due hold `{id}` ended as {:?}", o.note)));
            }
            None => {}
        }
        m.taken = true;
        Ok(json!({ "outcome": id, "note": o.note }))
    }

    fn close(&mut self, k: usize) -> Value {
        let m = &mut self.holds[k];
        if !m.taken || m.closed {
            return json!({ "skip": true });
        }
        self.reg.close(&m.hold);
        m.closed = true;
        json!({ "closed": m.hold.id })
    }

    /// The registry lists exactly the holds not closed, oldest first.
    fn listed(&self) -> Result<(), Failure> {
        let want: Vec<&str> = self.holds.iter().filter(|m| !m.closed).map(|m| m.hold.id.as_str()).collect();
        let got = self.reg.paused();
        let got: Vec<&str> = got.iter().map(|h| h.id.as_str()).collect();
        if got != want {
            return Err(breach("no-late-release", format!("the registry lists {got:?}, the relay has {want:?} open")));
        }
        Ok(())
    }
}

pub struct BreakpointHost;

impl Host for BreakpointHost {
    type App = Bench;
    type Action = Act;
    type Reply = Value;
    type Snap = Value;

    fn open(&self, ctx: &HostCtx) -> Result<Bench, Failure> {
        Ok(Bench { reg: Registry::default(), holds: Vec::new(), planted: ctx.bug.as_deref() == Some(BUG) })
    }

    fn act(&self, b: &mut Bench, action: Act, _ctx: &HostCtx) -> Result<Value, Failure> {
        let reply = match action {
            Act::Open { due } => {
                let n = b.holds.len() as u32;
                let pause = Pause {
                    key: n,
                    stage: Stage::Request,
                    breakpoint: "bp".into(),
                    timeout: if due { Duration::ZERO } else { Duration::from_secs(3600) },
                    host: "example.test".into(),
                    method: "GET".into(),
                    target: format!("/{n}"),
                    headers: Vec::new(),
                    status: None,
                    response_headers: Vec::new(),
                    blocking: false,
                };
                let Some(hold) = b.reg.open(&pause) else {
                    return Err(breach("ends-once", "a registry with room refused to hold a request"));
                };
                let id = hold.id.clone();
                b.holds.push(Mine { hold, due, released: None, taken: false, closed: false });
                json!({ "open": id, "due": due })
            }
            Act::Release { i, edit } => match b.pick(i) {
                Some(k) => b.release(k, edit)?,
                None => json!({ "skip": true }),
            },
            Act::Close { i } => match b.pick(i) {
                Some(k) => b.close(k),
                None => json!({ "skip": true }),
            },
            Act::Poll { i } => match b.pick(i) {
                Some(k) => b.poll(k)?,
                None => json!({ "skip": true }),
            },
            Act::Drain => {
                for k in 0..b.holds.len() {
                    if b.holds[k].closed && !b.holds[k].taken {
                        return Err(breach("ends-once", format!("`{}` was forgotten without ending", b.holds[k].hold.id)));
                    }
                    if b.holds[k].closed {
                        continue;
                    }
                    if !b.holds[k].taken {
                        if !b.holds[k].due && b.holds[k].released.is_none() {
                            b.release(k, false)?;
                        }
                        b.poll(k)?;
                        if !b.holds[k].taken {
                            return Err(breach("ends-once", format!("`{}` never ended", b.holds[k].hold.id)));
                        }
                    }
                    b.close(k);
                }
                if !b.reg.paused().is_empty() {
                    return Err(breach("ends-once", "holds are still listed after every one ended and closed"));
                }
                json!({ "drained": b.holds.len() })
            }
        };
        b.listed()?;
        Ok(reply)
    }

    fn observe(&self, b: &Bench, _ctx: &HostCtx) -> Option<Value> {
        let open = b.holds.iter().filter(|m| !m.closed).count();
        let taken = b.holds.iter().filter(|m| m.taken).count();
        Some(json!({ "holds": b.holds.len(), "open": open, "taken": taken }))
    }
}

pub struct BreakpointTest;

impl Test for BreakpointTest {
    type State = ();
    type Action = Act;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "breakpoint".into(),
            description: Some("sim-netshape's breakpoint registry: holds opened, released, polled and closed".into()),
            max_steps: Some(30),
            bug: Some(BUG.into()),
            hosts: vec!["breakpoint".into()],
            ..TestInfo::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("breakpoint", BreakpointHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<Act>> {
        let mut c = vec![
            Choice::exact(Act::Open { due: false }).weight(4),
            Choice::exact(Act::Open { due: true }).weight(3),
            Choice::exact(Act::Drain),
        ];
        for i in 0..4 {
            c.push(Choice::exact(Act::Release { i, edit: false }).weight(3));
            c.push(Choice::exact(Act::Release { i, edit: true }).weight(2));
            c.push(Choice::exact(Act::Poll { i }).weight(4));
            c.push(Choice::exact(Act::Close { i }).weight(2));
        }
        c
    }

    fn act(&self, w: &mut World<'_, ()>, action: Act) -> Result<(), Failure> {
        w.send("breakpoint", action);
        Ok(())
    }

    fn reply(&self, _w: &mut World<'_, ()>, _sent: &Sent, _reply: Value) -> Result<(), Failure> {
        Ok(())
    }
}
