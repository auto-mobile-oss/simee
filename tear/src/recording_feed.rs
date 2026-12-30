//! `recording-feed`: `sim_recording::recording::feed::FeedQueue`, the bounded queue a process
//! feeds another process's recorder through, against a reference deque in the model.
//!
//! Lines are numbered as pushed. `Push { n }` pushes `n` lines, `Pop` takes the oldest with the
//! drops reported since the last pop, `Lose { n }` counts `n` lines lost after they left the queue
//! (a failed send), `Abandon` empties it and reports what was lost.
//!
//! Invariants:
//! - `conservation`: lines delivered (popped and not lost afterwards) plus lines reported lost plus
//!   lines queued plus lines dropped but not yet reported equal lines pushed.
//! - `oldest-first`: a pop returns the oldest line the queue still holds; only the oldest are dropped.
//!
//! `--plant-bug` drops the newest line on overflow instead of the oldest (the push counts it as a
//! drop, so conservation holds and only the order shows it).

use std::collections::VecDeque;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sim_recording::recording::feed::FeedQueue;
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World};

const BUG: &str = "drop-newest";
const CAP: usize = 4;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Act {
    Push { n: u8 },
    Pop,
    Lose { n: u8 },
    Abandon,
}

pub struct Bench {
    queue: FeedQueue<u64>,
    /// What the queue should hold, oldest first.
    expect: VecDeque<u64>,
    next: u64,
    pushed: u64,
    popped: u64,
    /// Popped lines later counted lost by `lose`.
    lost_after: u64,
    reported: u64,
    planted: bool,
}

fn breach(name: &str, msg: impl Into<String>) -> Failure {
    Failure::assert(name, msg.into())
}

impl Bench {
    fn check(&self) -> Result<(), Failure> {
        let seen = self.popped - self.lost_after + self.reported + self.queue.len() as u64 + self.queue.unreported();
        if seen != self.pushed {
            return Err(breach(
                "conservation",
                format!(
                    "{} delivered + {} reported + {} queued + {} unreported != {} pushed",
                    self.popped - self.lost_after,
                    self.reported,
                    self.queue.len(),
                    self.queue.unreported(),
                    self.pushed
                ),
            ));
        }
        Ok(())
    }
}

pub struct FeedHost;

impl Host for FeedHost {
    type App = Bench;
    type Action = Act;
    type Reply = Value;
    type Snap = Value;

    fn open(&self, ctx: &HostCtx) -> Result<Bench, Failure> {
        Ok(Bench {
            queue: FeedQueue::new(CAP),
            expect: VecDeque::new(),
            next: 0,
            pushed: 0,
            popped: 0,
            lost_after: 0,
            reported: 0,
            planted: ctx.bug.as_deref() == Some(BUG),
        })
    }

    fn act(&self, b: &mut Bench, action: Act, _ctx: &HostCtx) -> Result<Value, Failure> {
        let out = match action {
            Act::Push { n } => {
                for _ in 0..n {
                    let line = b.next;
                    b.next += 1;
                    b.pushed += 1;
                    if b.expect.len() >= CAP {
                        b.expect.pop_front();
                    }
                    b.expect.push_back(line);
                    if b.planted && b.queue.len() >= CAP {
                        // The newest line is the one dropped, and counted.
                        b.queue.lose(1);
                    } else {
                        b.queue.push(line);
                    }
                }
                json!({ "push": n, "held": b.queue.len() })
            }
            Act::Pop => match b.queue.pop() {
                None => {
                    if !b.expect.is_empty() {
                        return Err(breach("oldest-first", "an empty pop with lines expected"));
                    }
                    json!({ "pop": null })
                }
                Some(fed) => {
                    let want = b.expect.pop_front();
                    if want != Some(fed.line) {
                        return Err(breach("oldest-first", format!("popped line {}, the oldest held is {want:?}", fed.line)));
                    }
                    b.popped += 1;
                    b.reported += fed.dropped;
                    json!({ "pop": fed.line, "dropped": fed.dropped })
                }
            },
            Act::Lose { n } => {
                let n = u64::from(n).min(b.popped - b.lost_after);
                b.lost_after += n;
                b.queue.lose(n);
                json!({ "lose": n })
            }
            Act::Abandon => {
                let lost = b.queue.abandon();
                b.reported += lost;
                b.expect.clear();
                json!({ "abandon": lost })
            }
        };
        b.check()?;
        Ok(out)
    }

    fn observe(&self, b: &Bench, _ctx: &HostCtx) -> Option<Value> {
        Some(json!({ "held": b.queue.len(), "unreported": b.queue.unreported(), "pushed": b.pushed }))
    }
}

pub struct RecordingFeedTest;

impl Test for RecordingFeedTest {
    type State = ();
    type Action = Act;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "recording-feed".into(),
            description: Some("the record_feed queue: every line delivered, reported lost or queued, the oldest dropped first".into()),
            max_steps: Some(30),
            bug: Some(BUG.into()),
            hosts: vec!["feed".into()],
            ..TestInfo::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("feed", FeedHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<Act>> {
        let mut c = Vec::new();
        for n in [1, 2, 5, 9] {
            c.push(Choice::exact(Act::Push { n }).weight(3));
        }
        c.push(Choice::exact(Act::Pop).weight(4));
        for n in [1, 3] {
            c.push(Choice::exact(Act::Lose { n }));
        }
        c.push(Choice::exact(Act::Abandon));
        c
    }

    fn act(&self, w: &mut World<'_, ()>, action: Act) -> Result<(), Failure> {
        w.send("feed", action);
        Ok(())
    }

    fn reply(&self, _w: &mut World<'_, ()>, _sent: &Sent, _reply: Value) -> Result<(), Failure> {
        Ok(())
    }
}
