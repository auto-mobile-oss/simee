//! `audio-ring`: the emulator's lock-free audio ring (`emu_vmm::audio::Ring`, `crates/emu-vmm/src/audio/mod.rs`),
//! a single-producer single-consumer ring of atomics, stepped from one thread.
//!
//! Lost or duplicated audio frames are audible. A real two-thread race would replay only
//! sometimes, so the model has no threads: the producer's and the consumer's steps run on the
//! model's thread in the order the action names. `ProduceSplit` runs the consumer inside one
//! push, at the seam `Ring::push_split` (behind `emu-vmm`'s `tear` feature) offers: after the
//! first of the slot's store and the index's publish. It checks the order of the code's own
//! stores, not memory ordering on weakly ordered hardware (that needs loom, #2285).
//!
//! Every frame the producer offers carries its offer number in both samples, so a frame the
//! consumer reads shows which write it came from. Actions: `Produce { frames }` (a burst, each
//! frame refused when the ring is full), `Consume { frames }` (`pop`s), `Skip { n }` (the reader's
//! skip-back), `ProduceSplit { frames, at }` (a burst whose `at`th push is split, with the
//! consumer popping once inside it). The ring is four frames, so a full ring is common.
//!
//! `--plant-bug` (`publish-before-store`): a push publishes the index before it writes the slot.
//!
//! Invariants: `conservation`: frames offered = frames accepted + frames dropped, and frames
//! accepted = frames consumed + frames skipped + frames still in the ring, in the model's books
//! and in the ring's `stats()`; `never-torn`: a frame consumed is the oldest accepted one, whole
//! (both samples are its offer number), so none is lost, repeated, reordered or half-written.

use std::collections::VecDeque;

use emu_vmm::audio::{Frame, Ring};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World};

const BUG: &str = "publish-before-store";
const CAPACITY: usize = 4;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Act {
    Produce { frames: u8 },
    Consume { frames: u8 },
    Skip { n: u8 },
    ProduceSplit { frames: u8, at: u8 },
}

/// The ring and the model's books.
pub struct Tap {
    ring: Ring,
    planted: bool,
    /// Offers made, and the numbers accepted and not yet consumed or skipped, oldest first.
    offered: u64,
    waiting: VecDeque<u64>,
    accepted: u64,
    dropped: u64,
    consumed: u64,
    skipped: u64,
    /// The first invariant broken.
    breach: Option<(&'static str, String)>,
}

/// The frame of offer `n`: both samples hold `n + 1`, so an unwritten slot (zero) never matches.
fn frame(n: u64) -> Frame {
    [(n + 1) as f32, (n + 1) as f32]
}

impl Tap {
    fn breach(&mut self, name: &'static str, msg: String) {
        self.breach.get_or_insert((name, msg));
    }

    /// The consumer pops once and checks what it got against the oldest accepted frame.
    fn pop(&mut self) {
        let got = self.ring.pop();
        self.took(got);
    }

    fn took(&mut self, got: Option<Frame>) {
        match (got, self.waiting.front().copied()) {
            (None, None) => {}
            (None, Some(n)) => self.breach("never-torn", format!("pop found the ring empty with offer {n} accepted and waiting")),
            (Some(f), None) => self.breach("never-torn", format!("pop returned {f:?} where no frame was accepted yet")),
            (Some(f), Some(n)) => {
                if f != frame(n) {
                    self.breach("never-torn", format!("consumed {f:?}, expected offer {n} {:?}", frame(n)));
                }
                self.waiting.pop_front();
                self.consumed += 1;
            }
        }
    }

    /// One offer; `split` runs the consumer's pop inside the push, between its two stores.
    fn produce(&mut self, split: bool) {
        let n = self.offered;
        self.offered += 1;
        let ok = if split {
            let mut popped = None;
            let ok = self.ring.push_split(frame(n), self.planted, || popped = Some(self.ring.pop()));
            // The pop ran before this offer was accepted: it can only take an older frame.
            if let Some(got) = popped {
                self.took(got);
            }
            ok
        } else {
            self.ring.push(frame(n))
        };
        if ok {
            self.accepted += 1;
            self.waiting.push_back(n);
        } else {
            self.dropped += 1;
        }
    }

    fn check(&mut self) {
        let stats = self.ring.stats();
        let len = self.ring.len() as u64;
        let books = (self.accepted, self.dropped, self.skipped);
        if self.offered != self.accepted + self.dropped {
            self.breach("conservation", format!("{} offered, {} accepted and {} dropped", self.offered, self.accepted, self.dropped));
        } else if self.accepted != self.consumed + self.skipped + self.waiting.len() as u64 {
            let msg = format!(
                "{} accepted, {} consumed, {} skipped and {} waiting",
                self.accepted,
                self.consumed,
                self.skipped,
                self.waiting.len()
            );
            self.breach("conservation", msg);
        } else if (stats.pushed, stats.dropped, stats.skipped) != books || len != self.waiting.len() as u64 {
            let msg = format!(
                "the ring counts {} pushed, {} dropped, {} skipped and {len} waiting; the books {} accepted, {} dropped, {} skipped and {} waiting",
                stats.pushed,
                stats.dropped,
                stats.skipped,
                self.accepted,
                self.dropped,
                self.skipped,
                self.waiting.len()
            );
            self.breach("conservation", msg);
        }
    }
}

pub struct RingHost;

impl Host for RingHost {
    type App = Tap;
    type Action = Act;
    type Reply = Value;
    type Snap = Value;

    fn open(&self, ctx: &HostCtx) -> Result<Tap, Failure> {
        Ok(Tap {
            ring: Ring::new(CAPACITY, 48_000),
            planted: ctx.bug.as_deref() == Some(BUG),
            offered: 0,
            waiting: VecDeque::new(),
            accepted: 0,
            dropped: 0,
            consumed: 0,
            skipped: 0,
            breach: None,
        })
    }

    fn act(&self, t: &mut Tap, action: Act, _ctx: &HostCtx) -> Result<Value, Failure> {
        match action {
            Act::Produce { frames } => (0..frames).for_each(|_| t.produce(false)),
            Act::Consume { frames } => (0..frames).for_each(|_| t.pop()),
            Act::Skip { n } => {
                let n = usize::from(n).min(t.ring.len());
                t.ring.skip(n);
                t.skipped += n as u64;
                t.waiting.drain(..n);
            }
            Act::ProduceSplit { frames, at } => {
                let at = at % frames.max(1);
                for i in 0..frames.max(1) {
                    t.produce(i == at);
                }
            }
        }
        t.check();
        match t.breach.clone() {
            Some((name, msg)) => Err(Failure::assert(name, msg)),
            None => Ok(json!({ "len": t.ring.len() })),
        }
    }

    fn observe(&self, t: &Tap, _ctx: &HostCtx) -> Option<Value> {
        Some(json!({ "offered": t.offered, "consumed": t.consumed, "skipped": t.skipped, "len": t.ring.len() }))
    }
}

pub struct AudioRingTest;

impl Test for AudioRingTest {
    type State = ();
    type Action = Act;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "audio-ring".into(),
            description: Some("emu_vmm::audio::Ring: one thread runs the producer and the consumer in the order the action names".into()),
            max_steps: Some(12),
            bug: Some(BUG.into()),
            hosts: vec!["ring".into()],
            ..TestInfo::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("ring", RingHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<Act>> {
        let mut c = vec![Choice::exact(Act::Skip { n: 1 }), Choice::exact(Act::Skip { n: 3 })];
        for frames in [1, 2, 5] {
            c.push(Choice::exact(Act::Produce { frames }).weight(2));
            c.push(Choice::exact(Act::Consume { frames }).weight(2));
        }
        for at in 0..3 {
            c.push(Choice::exact(Act::ProduceSplit { frames: 3, at }).weight(2));
        }
        c
    }

    fn act(&self, w: &mut World<'_, ()>, action: Act) -> Result<(), Failure> {
        w.send("ring", action);
        Ok(())
    }

    fn reply(&self, _w: &mut World<'_, ()>, _sent: &Sent, _reply: Value) -> Result<(), Failure> {
        Ok(())
    }
}
