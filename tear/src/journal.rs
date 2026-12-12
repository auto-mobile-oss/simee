//! `journal`: the mutation journal `sim_core::journal::Journal` (#2462), carried out the way
//! `sim-api` carries it out (`crates/sim-api/src/journal.rs`: `revert_one` maps each
//! `decide` to `mark` or `failed`, `settle_where` reverts each lapsed lease's entries and then
//! `forget_closed`), against a fake device of two settings.
//!
//! The holder changes setters on the device, which the journal records; a writer outside the
//! journal changes them too; leases hand over, and `Settle` reverts the lapsed one's changes at
//! the clock's now (backoff applies); `Revert` is `journal_revert`, every open entry, newest
//! first. Writes fail while `Fail` is on, and reads while `Blind` is on (an unknown prior).
//!
//! Invariants:
//! - `restore`: after a `Revert` in which no write failed, every setting that no outside writer
//!   touched and no entry left `diverged` or `abandoned` holds the value it started with.
//! - `never-overwrite-foreign`: a revert never writes a setting whose last write was an outside one.
//! - `first-prior-wins`: a second change to a setting under one open entry keeps the entry's prior.
//! - `backoff`: a settle never tries an entry still inside its backoff, or one that is abandoned,
//!   and no entry fails more than `MAX_ATTEMPTS` times.
//! - `prune-keeps-open`: `prune` drops finished entries only.
//!
//! Known bug `stacked-owners` (#3746): an entry settled while another owner's newer open entry
//! covers the same setting is judged against that owner's write, so its change can be lost.
//! A `restore` breach on such a setting is reported as that known bug.
//!
//! `--plant-bug` writes the prior back without comparing first (no `decide`).

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sim_core::journal::{Change, Decision, Entry, Journal, MAX_ATTEMPTS, Prior, State, decide};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World};

const BUG: &str = "write-without-compare";
const DEVICE: &str = "emulator-5554";
const KEYS: [&str; 2] = ["k1", "k2"];
const OWNERS: [&str; 2] = ["alice", "bob"];

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Act {
    /// The holder's setter: `None` deletes the setting.
    Set {
        key: String,
        val: Option<u8>,
    },
    /// A write the journal doesn't see (another tool, the device itself).
    Outside {
        key: String,
        val: u8,
    },
    /// The lease goes to `to` (`None`: nobody holds the device).
    Hand {
        to: Option<String>,
    },
    /// `settle_where`: the lapsed leases' entries reverted at now.
    Settle,
    /// `journal_revert`: every open entry, newest first, no backoff.
    Revert,
    Tick {
        ms: u64,
    },
    Fail {
        on: bool,
    },
    Blind {
        on: bool,
    },
    /// The journal kept at most one finished entry.
    Prune,
}

pub struct Bench {
    journal: Journal,
    device: BTreeMap<String, Option<String>>,
    initial: BTreeMap<String, Option<String>>,
    holder: Option<String>,
    now: u64,
    fail: bool,
    blind: bool,
    planted: bool,
    /// Settings an outside writer touched.
    outside: BTreeSet<String>,
    /// Whether a setting's last write was an outside one.
    last_outside: BTreeSet<String>,
    /// Settings whose restore an entry gave up on (diverged, abandoned, or pruned while open).
    excused: BTreeSet<String>,
    /// Settings where an entry was settled under another owner's newer open entry (#3746).
    stacked: BTreeSet<String>,
}

pub struct JournalHost;

fn breach(name: &str, msg: impl Into<String>) -> Failure {
    Failure::assert(name, msg.into())
}

impl Bench {
    fn set(&mut self, key: &str, val: Option<String>, outside: bool) {
        self.device.insert(key.to_owned(), val);
        if outside {
            self.outside.insert(key.to_owned());
            self.last_outside.insert(key.to_owned());
        } else {
            self.last_outside.remove(key);
        }
    }

    fn entry(&self, seq: u64) -> Option<Entry> {
        self.journal.entries(DEVICE).into_iter().find(|e| e.seq == seq)
    }

    /// `revert_one`: decide, then write and mark, or count a failure.
    fn revert_one(&mut self, e: &Entry, wrote_failed: &mut bool) -> Result<(), Failure> {
        let entries = self.journal.entries(DEVICE);
        if entries.iter().any(|n| n.seq > e.seq && n.key == e.key && n.owner != e.owner && n.state.open()) {
            self.stacked.insert(e.key.clone());
        }
        let current = self.device.get(&e.key).cloned().flatten();
        let decision = if self.planted {
            match &e.prior {
                Prior::Value(v) => Decision::Write(Some(v.clone())),
                Prior::Absent => Decision::Write(None),
                Prior::Unobservable(why) => Decision::Unrevertable(why.clone()),
            }
        } else {
            decide(e, current.as_deref())
        };
        match decision {
            Decision::AlreadyBack => self.journal.mark(e.seq, State::Reverted),
            Decision::Diverged => {
                self.journal.mark(e.seq, State::Diverged);
                self.excused.insert(e.key.clone());
            }
            Decision::Unrevertable(_) => {
                self.journal.mark(e.seq, State::Abandoned);
                self.excused.insert(e.key.clone());
            }
            Decision::Write(back) => {
                if self.last_outside.contains(&e.key) {
                    return Err(breach(
                        "never-overwrite-foreign",
                        format!("seq {} wrote {back:?} over {current:?}, an outside write to {}", e.seq, e.key),
                    ));
                }
                if self.fail {
                    *wrote_failed = true;
                    if self.journal.failed(e.seq, self.now) == State::Abandoned {
                        self.excused.insert(e.key.clone());
                    }
                } else {
                    self.set(&e.key, back, false);
                    self.journal.mark(e.seq, State::Reverted);
                }
            }
        }
        Ok(())
    }

    fn check_attempts(&self) -> Result<(), Failure> {
        match self.journal.entries(DEVICE).iter().find(|e| e.attempts > MAX_ATTEMPTS) {
            Some(e) => Err(breach("backoff", format!("seq {} failed {} times, over {MAX_ATTEMPTS}", e.seq, e.attempts))),
            None => Ok(()),
        }
    }
}

impl Host for JournalHost {
    type App = Bench;
    type Action = Act;
    type Reply = Value;
    type Snap = Value;

    fn open(&self, ctx: &HostCtx) -> Result<Bench, Failure> {
        let device: BTreeMap<String, Option<String>> =
            [("k1".to_owned(), Some("0".to_owned())), ("k2".to_owned(), None)].into_iter().collect();
        Ok(Bench {
            journal: Journal::new(),
            initial: device.clone(),
            device,
            holder: Some("alice".into()),
            now: 0,
            fail: false,
            blind: false,
            planted: ctx.bug.as_deref() == Some(BUG),
            outside: BTreeSet::new(),
            last_outside: BTreeSet::new(),
            excused: BTreeSet::new(),
            stacked: BTreeSet::new(),
        })
    }

    fn act(&self, b: &mut Bench, action: Act, _ctx: &HostCtx) -> Result<Value, Failure> {
        let reply = match action {
            Act::Set { key, val } => {
                let Some(owner) = b.holder.clone() else { return Ok(json!({ "set": false })) };
                let prior = if b.blind {
                    Prior::Unobservable("the read failed".into())
                } else {
                    Prior::from_read(b.device.get(&key).cloned().flatten())
                };
                let val = val.map(|v| v.to_string());
                let open = b.journal.entries(DEVICE).into_iter().find(|e| e.state.open() && e.owner == owner && e.key == key);
                b.set(&key, val.clone(), false);
                let seq = b.journal.record(Change {
                    device: DEVICE,
                    owner: &owner,
                    kind: "setting:global",
                    key: &key,
                    method: "settings",
                    backend_used: Some("native"),
                    prior,
                    applied: val,
                    target: json!({ "namespace": "global", "key": key }),
                });
                if let Some(open) = open {
                    let now = b.entry(seq).map(|e| e.prior);
                    if open.seq != seq || now.as_ref() != Some(&open.prior) {
                        return Err(breach(
                            "first-prior-wins",
                            format!(
                                "{key} had open seq {} with prior {:?}; the change gave seq {seq}, prior {now:?}",
                                open.seq, open.prior
                            ),
                        ));
                    }
                }
                json!({ "set": true, "seq": seq })
            }
            Act::Outside { key, val } => {
                b.set(&key, Some(format!("x{val}")), true);
                json!({ "outside": true })
            }
            Act::Hand { to } => {
                b.holder = to;
                json!({ "holder": b.holder })
            }
            Act::Settle => {
                let holder = b.holder.clone();
                let lapsed = b.journal.lapsed(|_| holder.clone());
                let mut failed = false;
                for (dev, owner) in lapsed {
                    let plan = b.journal.plan(&dev, Some(&owner), None, Some(b.now));
                    if let Some(e) = plan.iter().find(|e| e.retry_at_ms > b.now || !e.state.open()) {
                        return Err(breach(
                            "backoff",
                            format!("settle at {} planned seq {} ({:?}, retry at {})", b.now, e.seq, e.state, e.retry_at_ms),
                        ));
                    }
                    for e in &plan {
                        b.revert_one(e, &mut failed)?;
                    }
                    b.journal.forget_closed(&dev, &owner);
                }
                b.check_attempts()?;
                json!({ "settled": true, "failed": failed })
            }
            Act::Revert => {
                let plan = b.journal.plan(DEVICE, None, None, None);
                let mut failed = false;
                for e in &plan {
                    b.revert_one(e, &mut failed)?;
                }
                b.check_attempts()?;
                if !failed {
                    for key in KEYS {
                        if b.outside.contains(key) || b.excused.contains(key) {
                            continue;
                        }
                        let (now, was) = (b.device.get(key).cloned().flatten(), b.initial.get(key).cloned().flatten());
                        if now != was && b.stacked.contains(key) {
                            return Err(Failure::known_bug("stacked-owners").with_issue("#3746"));
                        }
                        if now != was {
                            let entries: Vec<Value> = b.journal.entries(DEVICE).iter().map(|e| e.to_json(true)).collect();
                            return Err(breach(
                                "restore",
                                format!("{key} is {now:?} after a full revert, was {was:?}; entries {entries:?}"),
                            ));
                        }
                    }
                }
                json!({ "reverted": plan.len(), "failed": failed })
            }
            Act::Tick { ms } => {
                b.now += ms;
                json!({ "now": b.now })
            }
            Act::Fail { on } => {
                b.fail = on;
                json!({ "fail": on })
            }
            Act::Blind { on } => {
                b.blind = on;
                json!({ "blind": on })
            }
            Act::Prune => {
                let before = b.journal.entries(DEVICE);
                b.journal.prune(1);
                let after = b.journal.entries(DEVICE);
                for e in &before {
                    let kept = after.iter().any(|a| a.seq == e.seq);
                    if e.state.open() && !kept {
                        return Err(breach("prune-keeps-open", format!("prune dropped open seq {} ({:?})", e.seq, e.state)));
                    }
                    if !kept && e.state == State::Abandoned {
                        b.excused.insert(e.key.clone());
                    }
                }
                json!({ "kept": after.len() })
            }
        };
        Ok(reply)
    }

    fn observe(&self, b: &Bench, _ctx: &HostCtx) -> Option<Value> {
        let entries: Vec<Value> =
            b.journal.entries(DEVICE).iter().map(|e| json!([e.seq, e.owner, e.key, e.state.name(), e.attempts])).collect();
        Some(json!({ "device": b.device, "holder": b.holder, "entries": entries }))
    }
}

pub struct JournalTest;

impl Test for JournalTest {
    type State = ();
    type Action = Act;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "journal".into(),
            description: Some("sim_core::journal: setters, outside writes, lease hand-overs, settles and reverts".into()),
            max_steps: Some(16),
            bug: Some(BUG.into()),
            hosts: vec!["journal".into()],
            ..TestInfo::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("journal", JournalHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<Act>> {
        let mut c = Vec::new();
        for key in KEYS {
            for val in [None, Some(1), Some(2), Some(0)] {
                c.push(Choice::exact(Act::Set { key: key.into(), val }).weight(2));
            }
            c.push(Choice::exact(Act::Outside { key: key.into(), val: 1 }));
        }
        for to in OWNERS.iter().map(|o| Some((*o).to_owned())).chain([None]) {
            c.push(Choice::exact(Act::Hand { to }));
        }
        c.push(Choice::exact(Act::Settle).weight(3));
        c.push(Choice::exact(Act::Revert).weight(2));
        for ms in [1_000, 5_000, 60_000] {
            c.push(Choice::exact(Act::Tick { ms }));
        }
        for on in [true, false] {
            c.push(Choice::exact(Act::Fail { on }));
            c.push(Choice::exact(Act::Blind { on }));
        }
        c.push(Choice::exact(Act::Prune));
        c
    }

    fn act(&self, w: &mut World<'_, ()>, action: Act) -> Result<(), Failure> {
        w.send("journal", action);
        Ok(())
    }

    fn reply(&self, _w: &mut World<'_, ()>, _sent: &Sent, _reply: Value) -> Result<(), Failure> {
        Ok(())
    }
}
