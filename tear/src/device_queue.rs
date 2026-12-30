//! `device-queue`: the per-device call queue `sim_api::device_queue` (#2461, `lease::ORDERED`),
//! through its `tear` seam: a caller takes a number, asks whether it is `ready`, and leaves.
//!
//! The real `enter` waits on a `Condvar` on real threads, which Tear doesn't schedule, and a
//! call from a thread that already holds the device's ticket passes through (`HELD`). The seam
//! skips both: one thread, many callers, and the model decides who asks next, so a replay is
//! exact. So this model proves the ordering rule (`take`, `ready`, `leave`, which production
//! `enter` is built from) and not the wake-up: a lost wake-up on the `Condvar` is covered by
//! `calls_on_one_device_run_one_at_a_time_in_arrival_order`, with real threads.
//!
//! Actions: `Enter` (a caller arrives), `Admit` (a waiting caller asks `ready` and, if told yes,
//! runs), `Leave` (a running caller's call ends), `TimeOut` (a waiting caller gives up, as
//! `max_wait` running out does: `device_busy`).
//!
//! Invariants:
//! - `fifo`: a caller told `ready` is the earliest one still waiting, so callers run in the order
//!   they entered, whoever timed out in between.
//! - `one-in`: a caller is told `ready` only while nobody else is running.
//! - `no-stall`: with nobody running, the earliest waiting caller is told `ready`.
//!
//! `--plant-bug` answers `ready` without the front check (the production check is that the
//! caller's number is first in the queue).

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sim_api::tear_device_queue::Line;
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World};

const BUG: &str = "ready-without-front-check";
const KEY: &str = "emulator-5554";
const CALLERS: u8 = 4;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Act {
    Enter { caller: u8 },
    Admit { caller: u8 },
    Leave { caller: u8 },
    TimeOut { caller: u8 },
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum At {
    Away,
    Waiting(u64),
    Running(u64),
}

pub struct Bench {
    line: Line,
    at: [At; CALLERS as usize],
    planted: bool,
}

pub struct DeviceQueueHost;

fn breach(name: &str, msg: impl Into<String>) -> Failure {
    Failure::assert(name, msg.into())
}

impl Bench {
    /// The waiting caller with the smallest number: the one that entered first.
    fn earliest(&self) -> Option<(usize, u64)> {
        self.at.iter().enumerate().filter_map(|(c, a)| if let At::Waiting(n) = a { Some((c, *n)) } else { None }).min_by_key(|(_, n)| *n)
    }

    fn running(&self) -> Option<usize> {
        self.at.iter().position(|a| matches!(a, At::Running(_)))
    }
}

impl Host for DeviceQueueHost {
    type App = Bench;
    type Action = Act;
    type Reply = Value;
    type Snap = Value;

    fn open(&self, ctx: &HostCtx) -> Result<Bench, Failure> {
        Ok(Bench { line: Line::default(), at: [At::Away; CALLERS as usize], planted: ctx.bug.as_deref() == Some(BUG) })
    }

    fn act(&self, b: &mut Bench, action: Act, _ctx: &HostCtx) -> Result<Value, Failure> {
        let reply = match action {
            Act::Enter { caller } => {
                let c = usize::from(caller);
                if b.at[c] != At::Away {
                    return Ok(json!({ "entered": false }));
                }
                let n = b.line.take(KEY);
                b.at[c] = At::Waiting(n);
                json!({ "number": n })
            }
            Act::Admit { caller } => {
                let c = usize::from(caller);
                let At::Waiting(n) = b.at[c] else { return Ok(json!({ "admitted": false })) };
                let ready = if b.planted { b.line.ready_unchecked(KEY, n) } else { b.line.ready(KEY, n) };
                let (first, first_n) = b.earliest().expect("this caller waits");
                if ready {
                    if let Some(other) = b.running() {
                        return Err(breach("one-in", format!("caller {c} (#{n}) is ready while caller {other} runs")));
                    }
                    if first != c {
                        return Err(breach(
                            "fifo",
                            format!("caller {c} (#{n}) is ready while caller {first} (#{first_n}) entered earlier and waits"),
                        ));
                    }
                    b.at[c] = At::Running(n);
                } else if b.running().is_none() && first == c {
                    return Err(breach("no-stall", format!("caller {c} (#{n}) is first, nobody runs, and it isn't ready")));
                }
                json!({ "admitted": ready })
            }
            Act::Leave { caller } => {
                let c = usize::from(caller);
                let At::Running(n) = b.at[c] else { return Ok(json!({ "left": false })) };
                b.line.leave(KEY, n);
                b.at[c] = At::Away;
                json!({ "left": true })
            }
            Act::TimeOut { caller } => {
                let c = usize::from(caller);
                let At::Waiting(n) = b.at[c] else { return Ok(json!({ "timed_out": false })) };
                b.line.leave(KEY, n);
                b.at[c] = At::Away;
                json!({ "timed_out": true })
            }
        };
        Ok(reply)
    }

    fn observe(&self, b: &Bench, _ctx: &HostCtx) -> Option<Value> {
        let at: Vec<String> = b.at.iter().map(|a| format!("{a:?}")).collect();
        Some(json!({ "callers": at }))
    }
}

pub struct DeviceQueueTest;

impl Test for DeviceQueueTest {
    type State = ();
    type Action = Act;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "device-queue".into(),
            description: Some("sim_api::device_queue: callers entering, being admitted, leaving and timing out".into()),
            max_steps: Some(24),
            bug: Some(BUG.into()),
            hosts: vec!["device-queue".into()],
            ..TestInfo::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("device-queue", DeviceQueueHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<Act>> {
        let mut c = Vec::new();
        for caller in 0..CALLERS {
            c.push(Choice::exact(Act::Enter { caller }).weight(2));
            c.push(Choice::exact(Act::Admit { caller }).weight(3));
            c.push(Choice::exact(Act::Leave { caller }).weight(2));
            c.push(Choice::exact(Act::TimeOut { caller }));
        }
        c
    }

    fn act(&self, w: &mut World<'_, ()>, action: Act) -> Result<(), Failure> {
        w.send("device-queue", action);
        Ok(())
    }

    fn reply(&self, _w: &mut World<'_, ()>, _sent: &Sent, _reply: Value) -> Result<(), Failure> {
        Ok(())
    }
}
