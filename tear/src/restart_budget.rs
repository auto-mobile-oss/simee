//! `restart-budget`: the broker's restart budget and admission retry, `sim_core::broker::restart_budget`
//! (#3571), on a clock the model keeps. Two targets share one `RestartBudget` (3 attempts over a
//! 10 s window, so the window's edge is within a few ticks); one `AdmissionRetry` (a 60 s window)
//! serves a recovery that a `NewRecovery` replaces.
//!
//! The model keeps a reference list of attempt times per target and checks the code against it
//! after every action:
//! - `expires-at-window` (the module's "counts while `now - at < window`"): an attempt is gone at
//!   exactly `window_ms`, one tick earlier it still counts. The reference and `used` agree for
//!   both targets after every action, so an attempt that outlives (or leaves before) its window
//!   shows as a different count.
//! - `refund-pops-latest`: `refund` gives back the latest attempt whoever made it, so the model
//!   pairs it with its own `begin` (a refund is offered only while the latest attempt is the
//!   model's last, unrefunded `begin`); afterwards the older attempts must still count, which
//!   `expires-at-window`'s comparison sees as the count and the next expiry.
//! - `begin-refused-when-full`: `begin` and `check` refuse at `max_attempts` used, with `used` in
//!   the refusal, and `begin` returns the attempt's number among those in the window.
//! - `first-refusal-sets-deadline`: `AdmissionRetry`'s deadline is the first refusal's time plus
//!   the window; later refusals don't move it, `refused` never returns a wait past it, and
//!   `expired` is true from the deadline on.
//!
//! `--plant-bug` runs the budget as a copy whose window test is `<=`, so an attempt still counts
//! at exactly `window_ms`.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sim_core::broker::restart_budget::{AdmissionRetry, DEFAULT_ADMISSION_RETRY_AFTER_MS, Exhausted, RestartBudget};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World};

const BUG: &str = "window-inclusive";
const MAX_ATTEMPTS: u32 = 3;
const WINDOW_MS: u64 = 10_000;
const RETRY_WINDOW_MS: u64 = 60_000;
const TARGETS: [(&str, &str); 2] = [("android", "Pixel_8"), ("ios", "iPhone 16")];

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Act {
    Begin {
        k: usize,
    },
    Refund {
        k: usize,
    },
    Check {
        k: usize,
    },
    Clear {
        k: usize,
    },
    Tick {
        ms: u64,
    },
    /// An admission refusal with the host's hint (or none).
    Refused {
        hint: Option<u64>,
    },
    NewRecovery,
}

/// The budget under test: the real one, or the planted copy.
enum Subject {
    Real(RestartBudget),
    Planted(Inclusive),
}

/// `RestartBudget`'s attempt list with the bug: `<=` where the window test is `<`.
struct Inclusive {
    attempts: HashMap<String, Vec<u64>>,
}

impl Inclusive {
    fn used(&mut self, key: &str, now: u64) -> u32 {
        let Some(list) = self.attempts.get_mut(key) else { return 0 };
        list.retain(|at| now.saturating_sub(*at) <= WINDOW_MS);
        let n = list.len() as u32;
        if list.is_empty() {
            self.attempts.remove(key);
        }
        n
    }
}

impl Subject {
    fn used(&mut self, key: &str, now: u64) -> u32 {
        match self {
            Subject::Real(b) => b.used(key, now),
            Subject::Planted(p) => p.used(key, now),
        }
    }

    fn begin(&mut self, key: &str, now: u64) -> Result<u32, Exhausted> {
        match self {
            Subject::Real(b) => b.begin(key, now),
            Subject::Planted(p) => {
                let used = p.used(key, now);
                if used >= MAX_ATTEMPTS {
                    return Err(Exhausted { used, max: MAX_ATTEMPTS, window_minutes: 1 });
                }
                let list = p.attempts.entry(key.to_owned()).or_default();
                list.push(now);
                Ok(list.len() as u32)
            }
        }
    }

    fn check(&mut self, key: &str, now: u64) -> Result<(), Exhausted> {
        match self {
            Subject::Real(b) => b.check(key, now),
            Subject::Planted(p) => {
                let used = p.used(key, now);
                if used >= MAX_ATTEMPTS { Err(Exhausted { used, max: MAX_ATTEMPTS, window_minutes: 1 }) } else { Ok(()) }
            }
        }
    }

    fn refund(&mut self, key: &str) {
        match self {
            Subject::Real(b) => b.refund(key),
            Subject::Planted(p) => {
                if let Some(list) = p.attempts.get_mut(key) {
                    list.pop();
                    if list.is_empty() {
                        p.attempts.remove(key);
                    }
                }
            }
        }
    }

    fn clear(&mut self, key: &str) {
        match self {
            Subject::Real(b) => b.clear(key),
            Subject::Planted(p) => drop(p.attempts.remove(key)),
        }
    }
}

pub struct Bench {
    budget: Subject,
    now: u64,
    /// The reference: attempt times per target, oldest first.
    attempts: [Vec<u64>; 2],
    /// The time of the model's latest `begin` per target that has not been refunded or cleared.
    own: [Option<u64>; 2],
    retry: AdmissionRetry,
    deadline: Option<u64>,
}

pub struct BudgetHost;

fn breach(name: &str, msg: impl Into<String>) -> Failure {
    Failure::assert(name, msg.into())
}

fn key(k: usize) -> String {
    RestartBudget::key(TARGETS[k].0, TARGETS[k].1)
}

impl Bench {
    fn in_window(&mut self, k: usize) -> u32 {
        let now = self.now;
        self.attempts[k].retain(|at| now.saturating_sub(*at) < WINDOW_MS);
        self.attempts[k].len() as u32
    }

    fn compare(&mut self) -> Result<(), Failure> {
        for k in 0..2 {
            let want = self.in_window(k);
            let got = self.budget.used(&key(k), self.now);
            if got != want {
                return Err(breach(
                    "expires-at-window",
                    format!(
                        "{}: {got} attempts count at {} ms, the window of {WINDOW_MS} ms leaves {want} ({:?})",
                        key(k),
                        self.now,
                        self.attempts[k]
                    ),
                ));
            }
        }
        let expired = self.retry.expired(self.now);
        let want = self.deadline.is_some_and(|d| self.now >= d);
        if expired != want {
            return Err(breach(
                "first-refusal-sets-deadline",
                format!("expired is {expired} at {} ms, the first refusal's deadline {:?} says {want}", self.now, self.deadline),
            ));
        }
        Ok(())
    }
}

impl Host for BudgetHost {
    type App = Bench;
    type Action = Act;
    type Reply = Value;
    type Snap = Value;

    fn open(&self, ctx: &HostCtx) -> Result<Bench, Failure> {
        let budget = if ctx.bug.as_deref() == Some(BUG) {
            Subject::Planted(Inclusive { attempts: HashMap::new() })
        } else {
            Subject::Real(RestartBudget::new(MAX_ATTEMPTS, WINDOW_MS))
        };
        Ok(Bench {
            budget,
            now: 0,
            attempts: [Vec::new(), Vec::new()],
            own: [None; 2],
            retry: AdmissionRetry::new(RETRY_WINDOW_MS),
            deadline: None,
        })
    }

    fn act(&self, b: &mut Bench, action: Act, _ctx: &HostCtx) -> Result<Value, Failure> {
        match action {
            Act::Tick { ms } => b.now += ms,
            Act::Begin { k } => {
                let full = b.in_window(k) >= MAX_ATTEMPTS;
                let used = b.in_window(k);
                match (b.budget.begin(&key(k), b.now), full) {
                    (Ok(n), false) => {
                        b.attempts[k].push(b.now);
                        b.own[k] = Some(b.now);
                        if n != b.attempts[k].len() as u32 {
                            return Err(breach(
                                "begin-refused-when-full",
                                format!("begin returned attempt {n}, {} are in the window", b.attempts[k].len()),
                            ));
                        }
                    }
                    (Err(e), true) if e.used == used && e.max == MAX_ATTEMPTS => {}
                    (got, _) => {
                        return Err(breach(
                            "begin-refused-when-full",
                            format!("begin at {used}/{MAX_ATTEMPTS} used answered {got:?}, a full budget refuses and an open one admits"),
                        ));
                    }
                }
            }
            Act::Check { k } => {
                let full = b.in_window(k) >= MAX_ATTEMPTS;
                if b.budget.check(&key(k), b.now).is_err() != full {
                    return Err(breach(
                        "begin-refused-when-full",
                        format!("check disagrees with {} of {MAX_ATTEMPTS} used", b.in_window(k)),
                    ));
                }
            }
            Act::Refund { k } => {
                // Only the model's own, latest attempt: a refund pops whoever made the latest.
                if b.own[k].is_some() && b.attempts[k].last() == b.own[k].as_ref() {
                    b.budget.refund(&key(k));
                    b.attempts[k].pop();
                    b.own[k] = None;
                }
            }
            Act::Clear { k } => {
                b.budget.clear(&key(k));
                b.attempts[k].clear();
                b.own[k] = None;
            }
            Act::Refused { hint } => {
                let now = b.now;
                let deadline = *b.deadline.get_or_insert(now + RETRY_WINDOW_MS);
                let want = hint.unwrap_or(DEFAULT_ADMISSION_RETRY_AFTER_MS).min(deadline.saturating_sub(now));
                let got = b.retry.refused(now, hint);
                if got != want {
                    return Err(breach(
                        "first-refusal-sets-deadline",
                        format!("refused at {now} ms with hint {hint:?} waits {got} ms, the deadline {deadline} allows {want}"),
                    ));
                }
            }
            Act::NewRecovery => {
                b.retry = AdmissionRetry::new(RETRY_WINDOW_MS);
                b.deadline = None;
            }
        }
        b.compare()?;
        Ok(json!({ "now": b.now, "attempts": b.attempts }))
    }

    fn observe(&self, b: &Bench, _ctx: &HostCtx) -> Option<Value> {
        Some(json!({ "now": b.now, "attempts": b.attempts, "deadline": b.deadline }))
    }
}

pub struct BudgetTest;

impl Test for BudgetTest {
    type State = ();
    type Action = Act;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "restart-budget".into(),
            description: Some("sim_core::broker::restart_budget: attempts over a window, refunds, the admission retry's deadline".into()),
            max_steps: Some(30),
            bug: Some(BUG.into()),
            hosts: vec!["restart-budget".into()],
            ..TestInfo::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("restart-budget", BudgetHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<Act>> {
        let mut c = Vec::new();
        for k in 0..2 {
            c.push(Choice::exact(Act::Begin { k }).weight(4));
            c.push(Choice::exact(Act::Refund { k }));
            c.push(Choice::exact(Act::Check { k }));
            c.push(Choice::exact(Act::Clear { k }).weight(1));
        }
        for ms in [1, 999, 1_000, 2_500, 5_000, 10_000] {
            c.push(Choice::exact(Act::Tick { ms }).weight(2));
        }
        for hint in [None, Some(0), Some(5_000), Some(90_000)] {
            c.push(Choice::exact(Act::Refused { hint }));
        }
        c.push(Choice::exact(Act::NewRecovery));
        c
    }

    fn act(&self, w: &mut World<'_, ()>, action: Act) -> Result<(), Failure> {
        w.send("restart-budget", action);
        Ok(())
    }

    fn reply(&self, _w: &mut World<'_, ()>, _sent: &Sent, _reply: Value) -> Result<(), Failure> {
        Ok(())
    }
}
