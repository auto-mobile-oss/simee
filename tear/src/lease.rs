//! `lease`: the session broker's `device_lease` (`crates/sim-api-engine/src/lease.rs`) on the shared table
//! (`sim_core::device_lease_store::Store`: the file the desktop, `simee serve`, the CLI and MCP
//! servers all take under one lock), driven through `sim_api`'s `tear_seams::lease_action`, which is
//! the method's own `table_action`.
//!
//! Two clients, `a` and `b`, each its own `Store` on one directory. `a` is a live connection of this
//! process. `b`'s connection belongs to a process nobody keeps alive: a lease it takes without
//! `persist` is swept at the next update by anyone, as an owner that disappeared (a closed socket, a
//! crashed `simee serve`) loses it. Time is the model's: `Advance` moves the `now` every action is
//! given, so a lease's ttl ends without a wait.
//!
//! Actions: `Acquire` (a ttl of 1 s or 60 s, with or without `persist`), `Renew`, `Release` and
//! `Advance`. A round of two is two clients' actions on two threads; the order they took the table's
//! lock in is the order the model checks them in.
//!
//! Invariant `one-holder`: the holder is who the replies made it. A grant to a second owner while
//! the first still holds (its ttl not ended, its connection alive), or a holder that isn't the last
//! one granted, is a breach. Invariant `non-holder-changes-nothing`: a release or renew by an owner
//! that doesn't hold is refused, and the holder after it is the holder before.
//!
//! `--plant-bug` (`release-skips-holder`) makes `Release` take the lease for the caller first and
//! then give it up, as a release that never checked who held it would.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sim_api::tear_seams;
use sim_core::device_lease::{ConnId, Leases, conn_id};
use sim_core::device_lease_store::{Store, process_id};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World};

const BUG: &str = "release-skips-holder";
const DEVICE: &str = "emulator-5554";
const START_MS: u64 = 1_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Who {
    A,
    B,
}

impl Who {
    fn name(self) -> &'static str {
        match self {
            Who::A => "a",
            Who::B => "b",
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub enum Act {
    Acquire { who: Who, long: bool, persist: bool },
    Renew { who: Who, long: bool },
    Release { who: Who },
    Advance { secs: u16 },
}

/// A holder as the replies made it: the owner, when it ends, and whether its connection is one
/// that has disappeared.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Held {
    owner: &'static str,
    expires_ms: u64,
    gone: bool,
}

pub struct Table {
    stores: [Store; 2],
    now: u64,
    held: Option<Held>,
    planted: bool,
}

pub struct LeaseHost;

/// What one action did inside the table's lock, in the order the locks were taken.
struct Done {
    seq: u64,
    act: Act,
    reply: Result<Value, String>,
    before: Option<String>,
    after: Option<String>,
}

fn conn_of(who: Who) -> ConnId {
    match who {
        // This process's own connection: alive for as long as the test runs.
        Who::A => conn_id(process_id(), 1),
        // A process that no one registered a liveness lock for.
        Who::B => conn_id(process_id().wrapping_add(1), 1),
    }
}

fn ttl_s(long: bool) -> f64 {
    if long { 60.0 } else { 1.0 }
}

fn holder_of(t: &mut Leases, now: u64) -> Option<String> {
    t.status(DEVICE, now).holder.map(|h| h.owner)
}

impl Table {
    fn store(&self, who: Who) -> &Store {
        &self.stores[usize::from(who == Who::B)]
    }

    fn run(&self, act: Act, seq: &AtomicU64) -> Done {
        let now = self.now;
        let (who, name) = match act {
            Act::Acquire { who, .. } | Act::Renew { who, .. } | Act::Release { who } => (who, who.name()),
            Act::Advance { .. } => unreachable!("time isn't a client's"),
        };
        let planted = self.planted;
        let out = self.store(who).update(|t| {
            let seq = seq.fetch_add(1, Ordering::SeqCst);
            let before = holder_of(t, now);
            let conn = Some(conn_of(who));
            let reply = match act {
                Act::Acquire { long, persist, .. } => {
                    tear_seams::lease_action(t, "acquire", DEVICE, Some(name), Some(ttl_s(long)), now, conn, persist)
                }
                Act::Renew { long, .. } => tear_seams::lease_action(t, "renew", DEVICE, Some(name), Some(ttl_s(long)), now, conn, false),
                Act::Release { .. } => {
                    if planted {
                        // A release that never looked at the holder.
                        let _ = t.force(DEVICE, name, conn, 1000, now);
                    }
                    tear_seams::lease_action(t, "release", DEVICE, Some(name), None, now, conn, false)
                }
                Act::Advance { .. } => unreachable!(),
            };
            let after = holder_of(t, now);
            (seq, before, reply, after)
        });
        match out {
            Ok((seq, before, reply, after)) => Done { seq, act, reply, before, after },
            Err(e) => Done { seq: u64::MAX, act, reply: Err(format!("table: {e}")), before: None, after: None },
        }
    }

    /// Checks one action, in table order, against what the replies have made the holder.
    fn check(&mut self, d: &Done) -> Option<(&'static str, String)> {
        // What the table sweeps before an update: a holder whose connection is gone, one past its ttl.
        if self.held.as_ref().is_some_and(|h| h.gone || h.expires_ms <= self.now) {
            self.held = None;
        }
        let expect = self.held.as_ref().map(|h| h.owner);
        if d.before.as_deref() != expect {
            return Some(("one-holder", format!("the holder was {:?} before {:?}; the replies made it {expect:?}", d.before, d.act)));
        }
        let (who, ttl_ms) = match d.act {
            Act::Acquire { who, long, .. } | Act::Renew { who, long } => (who, if long { 60_000 } else { 1_000 }),
            Act::Release { who } => (who, 0),
            Act::Advance { .. } => return None,
        };
        let name = who.name();
        let others_hold = expect.is_some_and(|h| h != name);
        match (d.act, &d.reply) {
            (Act::Acquire { persist, .. }, Ok(_)) => {
                if others_hold {
                    return Some(("one-holder", format!("{name} was granted the lease while {expect:?} held it")));
                }
                self.held = Some(Held { owner: name, expires_ms: self.now + ttl_ms, gone: who == Who::B && !persist });
            }
            (Act::Acquire { .. }, Err(e)) if !others_hold => {
                return Some(("one-holder", format!("{name} was refused a free lease: {e}")));
            }
            (Act::Renew { .. }, Ok(_)) => {
                if expect != Some(name) {
                    return Some(("non-holder-changes-nothing", format!("{name} renewed a lease {expect:?} holds")));
                }
                if let Some(h) = &mut self.held {
                    h.expires_ms = self.now + ttl_ms;
                }
            }
            (Act::Release { .. }, Ok(freed)) => {
                if expect.is_some_and(|h| h != name) {
                    return Some(("non-holder-changes-nothing", format!("{name} released a lease {expect:?} holds")));
                }
                if freed["released"] != json!(expect == Some(name)) {
                    return Some(("one-holder", format!("a release by {name} of {expect:?}'s lease answered {freed}")));
                }
                self.held = None;
            }
            _ => {}
        }
        if others_hold && d.after.as_deref() != expect {
            let what = format!("{:?} by {name} refused, and the holder went from {expect:?} to {:?}", d.act, d.after);
            return Some(("non-holder-changes-nothing", what));
        }
        let want = self.held.as_ref().map(|h| h.owner);
        if d.after.as_deref() != want {
            return Some(("one-holder", format!("after {:?} the holder is {:?}; the replies made it {want:?}", d.act, d.after)));
        }
        None
    }

    fn all(&mut self, acts: Vec<Act>) -> Vec<Value> {
        let mut out = Vec::new();
        let seq = AtomicU64::new(0);
        let clients: Vec<Act> = acts
            .iter()
            .copied()
            .filter(|a| {
                if let Act::Advance { secs } = a {
                    self.now += u64::from(*secs) * 1000;
                }
                !matches!(a, Act::Advance { .. })
            })
            .collect();
        let mut done: Vec<Done> = if clients.len() == 2 {
            let me = &*self;
            let results = Mutex::new(Vec::new());
            std::thread::scope(|s| {
                for &a in &clients {
                    let (results, seq) = (&results, &seq);
                    s.spawn(move || {
                        let d = me.run(a, seq);
                        results.lock().unwrap_or_else(|e| e.into_inner()).push(d);
                    });
                }
            });
            results.into_inner().unwrap_or_else(|e| e.into_inner())
        } else {
            clients.iter().map(|&a| self.run(a, &seq)).collect()
        };
        done.sort_by_key(|d| d.seq);
        let mut breach = None;
        for d in &done {
            if let Err(e) = &d.reply
                && d.seq == u64::MAX
            {
                breach.get_or_insert(("table", e.clone()));
                continue;
            }
            if let Some(b) = self.check(d) {
                breach.get_or_insert(b);
            }
        }
        for a in &acts {
            out.push(json!({"act": format!("{a:?}")}));
        }
        if let (Some((name, msg)), Some(last)) = (breach, out.last_mut()) {
            last["breach"] = json!({"name": name, "msg": msg});
        }
        out
    }
}

impl Host for LeaseHost {
    type App = Table;
    type Action = Act;
    type Reply = Value;
    type Snap = Value;

    fn open(&self, ctx: &HostCtx) -> Result<Table, Failure> {
        static TRIAL: AtomicU64 = AtomicU64::new(0);
        let n = TRIAL.fetch_add(1, Ordering::Relaxed);
        let dir = std::path::PathBuf::from(&ctx.data_dir).join(format!("lease-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        Ok(Table { stores: [Store::new(&dir), Store::new(&dir)], now: START_MS, held: None, planted: ctx.bug.as_deref() == Some(BUG) })
    }

    fn act(&self, app: &mut Table, action: Act, _ctx: &HostCtx) -> Result<Value, Failure> {
        Ok(app.all(vec![action]).remove(0))
    }

    /// Two actions in one step: two clients on two threads (time moves first).
    fn round(&self, app: &mut Table, actions: Vec<Act>, _ctx: &HostCtx) -> Result<Vec<Value>, Failure> {
        Ok(app.all(actions))
    }

    fn observe(&self, app: &Table, _ctx: &HostCtx) -> Option<Value> {
        Some(json!({"now": app.now, "holder": app.held.as_ref().map(|h| h.owner)}))
    }
}

pub struct LeaseTest;

impl Test for LeaseTest {
    type State = ();
    type Action = Act;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "lease".into(),
            description: Some("sim_api's device_lease on the shared table: two clients, ttl, an owner that disappears".into()),
            max_steps: Some(10),
            bug: Some(BUG.into()),
            hosts: vec!["table".into()],
            concurrency: Some(2),
            ..TestInfo::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("table", LeaseHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<Act>> {
        let mut c = vec![Choice::exact(Act::Advance { secs: 2 }), Choice::exact(Act::Advance { secs: 90 })];
        for who in [Who::A, Who::B] {
            c.push(Choice::exact(Act::Release { who }).weight(2));
            for long in [false, true] {
                c.push(Choice::exact(Act::Renew { who, long }));
                for persist in [false, true] {
                    c.push(Choice::exact(Act::Acquire { who, long, persist }).weight(2));
                }
            }
        }
        c
    }

    fn act(&self, w: &mut World<'_, ()>, action: Act) -> Result<(), Failure> {
        w.send("table", action);
        Ok(())
    }

    fn reply(&self, _w: &mut World<'_, ()>, _sent: &Sent, reply: Value) -> Result<(), Failure> {
        let b = &reply["breach"];
        if let (Some(name), Some(msg)) = (b["name"].as_str(), b["msg"].as_str()) {
            return Err(Failure::assert(name.to_owned(), msg));
        }
        Ok(())
    }
}
