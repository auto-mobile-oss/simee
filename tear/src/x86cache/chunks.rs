//! Publishing in a chunk of one's own, and what the CPUs have fetched of the code: the part of the blocks' model for several vCPUs that
//! write code at the same time.
//!
//! `x86-early-number`, `x86-old-chunk` and `x86-closed-chunk` are the machine of `x86-blocks` with other weights and regions of two chunks,
//! each with a bug of its own:
//!
//! - `early-number`: a block gets its number before its code is written, as it did when all of that was one hold of the lock. Meanwhile
//!   another vCPU publishes the next one, and says that the code of all up to that is stored. Whoever serializes then believes it (`fetched`);
//! - `write-unasked`: a vCPU that comes back writes in the chunk it had, and the region has been emptied since (`freed`);
//! - `commit-unasked`: a vCPU publishes the code it wrote, though its region was closed meanwhile and somebody has gone through its blocks
//!   already. This one stays findable when the region is emptied (`freed`).
//!
//! `x86-evict`, `x86-evict-notes` and `x86-evict-returns` are after a region that is emptied while the vCPUs go on:
//!
//! - `empty-at-once`: nobody waits for the vCPUs to poll once its blocks are cleared out, and one is still there (`freed`);
//! - `noted-too-early`: who is inside is noted when the clearing begins. A vCPU that goes in after that and finds a block that isn't cleared
//!   out yet isn't waited for (`freed`);
//! - `stack-kept`: a vCPU takes the order to forget blocks, goes on in one of them and calls from there, and doesn't empty its return stack
//!   once more on the way out (`freed`).

use emu_x86cache::{BlockId, Inside, Made, PageId, Refused, Source};
use serde_json::Value;
use tear_host::{Choice, Failure, Hosts, Sent, Test, TestInfo, World};

use super::{Act, BlocksTest, CACHE, Doing, Machine, MachineHost, Mark, Outcome, fail, key, reads, unit};

const EARLY: &str = "early-number";
const WRITE_UNASKED: &str = "write-unasked";
const COMMIT_UNASKED: &str = "commit-unasked";
const AT_ONCE: &str = "empty-at-once";
const TOO_EARLY: &str = "noted-too-early";
const STACK: &str = "stack-kept";
/// More calls than that start the return stack over.
const CALLS: usize = 3;

/// A translation that isn't published yet.
pub struct Work {
    pub line: usize,
    pub page: Option<PageId>,
    pub source: Source,
    /// The store that its bytes were read after.
    pub value: u64,
}

impl Machine {
    pub(super) fn before_clearing(&self) {
        if self.planted(TOO_EARLY) {
            self.cache.note_early(self.grace);
        }
    }

    pub(super) fn after_clearing(&self) {
        if self.planted(TOO_EARLY) {
            self.cache.use_early_note();
        }
        if self.planted(AT_ONCE) {
            self.cache.skip_wait();
        }
    }

    /// It goes in to publish, if it isn't kept out.
    pub(super) fn go_in(&mut self, v: usize, work: Work) -> Doing {
        match self.grace.enter(v) {
            Some(inside) => {
                self.drop_place(v);
                if self.planted(EARLY) {
                    self.cache.number_early(&mut self.cpus[v].room);
                }
                Doing::Publishing(inside, work, None)
            }
            None => Doing::Generated(work),
        }
    }

    /// The code, without the cache's lock.
    pub(super) fn write(&mut self, v: usize, inside: Inside<'static>, work: Work) -> Result<Doing, Failure> {
        let (k, line) = (key(work.line), work.line);
        self.memory.publishing.set(Some((line, work.value)));
        self.memory.truth.publishing(k, work.page, reads::points(line));
        let room = &mut self.cpus[v].room;
        if self.bug.as_deref() == Some(WRITE_UNASKED) {
            self.cache.trust_room(room);
        }
        let made = Made { key: &k, page: work.page, beyond: None, unit: &unit(line) };
        match self.cache.write_step(&inside, room, &work.source, &made, &*self.memory) {
            Ok(entry) => {
                self.memory.writing[v].set(Some(entry));
                Ok(Doing::Publishing(inside, work, Some(entry)))
            }
            Err(Refused::Full(seen)) => {
                drop(inside);
                Ok(Doing::Evicting(false, seen, true))
            }
            Err(e) => Err(fail("model", format!("the cache refused a good unit: {e:?}"))),
        }
    }

    /// The block, with it. The vCPU stays inside, and looks at its request word before it runs anything.
    pub(super) fn commit(&mut self, v: usize, inside: Inside<'static>, work: Work, entry: u32) -> Result<Doing, Failure> {
        let (k, line, value) = (key(work.line), work.line, work.value);
        let room = &mut self.cpus[v].room;
        if self.bug.as_deref() == Some(COMMIT_UNASKED) {
            self.cache.trust_room(room);
        }
        self.memory.writing[v].set(None);
        self.memory.committing.set(Some(entry));
        let made = Made { key: &k, page: work.page, beyond: None, unit: &unit(line) };
        let answer = self.cache.commit_step(room, &work.source, &made, entry, &*self.memory);
        if self.memory.committing.take().is_some() {
            // It wasn't published, and its place is somebody else's, or this vCPU's next block's.
            self.memory.images.borrow().remove(&entry);
        }
        match answer {
            None => Ok(Doing::Publishing(inside, work, None)),
            Some(Ok(_)) if value != self.ram[line] => {
                Err(fail("unseen", format!("line {line} was read at store {value} and published after store {}", self.ram[line])))
            }
            Some(Ok(_) | Err(Refused::Changed)) => {
                self.look(v);
                Ok(Doing::Inside(inside))
            }
            Some(Err(e)) => Err(fail("model", format!("the cache refused a good unit: {e:?}"))),
        }
    }

    /// `Area::obey` in emu-x86run, where `v` goes on in its block.
    pub(super) fn obey(&mut self, v: usize) {
        let Some(at) = self.memory.at[v].get() else { return };
        if self.memory.forget[v].take() {
            let gone = !self.memory.truth.lives(at);
            let cpu = &mut self.cpus[v];
            (cpu.jumps, cpu.mark.wanted, cpu.forgot) = ([None; super::LINES], true, true);
            cpu.old = gone.then_some(at);
            self.memory.returns[v].take();
            self.entering(v);
        }
    }

    pub(super) fn call(&mut self, v: usize) {
        let Some(at) = self.memory.at[v].get() else { return };
        let mut returns = self.memory.returns[v].borrow();
        if returns.len() == CALLS {
            returns.clear();
        }
        returns.push(at);
    }

    /// `v` leaves translated code, and hasn't polled yet: the end of `Area::go`.
    pub(super) fn goes_out(&mut self, v: usize) {
        self.cpus[v].old = None;
        if std::mem::take(&mut self.cpus[v].forgot) && !self.planted(STACK) {
            self.memory.returns[v].take();
        }
    }

    /// The runtime learns of a block that `v` may run: `Mark::found` in emu-x86run.
    pub(super) fn found(&mut self, v: usize, id: BlockId) {
        let mark = &mut self.cpus[v].mark;
        mark.wanted |= !mark.stored.is_after(id);
    }

    /// The last thing before translated code: `CodeMemory::entering` in emu-x86run.
    pub(super) fn entering(&mut self, v: usize) {
        let (stored, serialized) = (BlockId(self.memory.stored.get()), self.memory.serialized.get());
        let mark = &mut self.cpus[v].mark;
        if mark.wanted || mark.serialized != serialized {
            *mark = Mark { stored, serialized, wanted: false };
            self.memory.fetched[v].set(self.memory.clock.get());
        }
    }

    pub(super) fn is_fresh(&self, v: usize, entry: u32, written: u64) -> Outcome {
        let fetched = self.memory.fetched[v].get();
        if fetched < written {
            let msg = format!("vCPU {v} runs the block at {entry:#x}, written at {written}, and its CPU serialized last at {fetched}");
            return Err(fail("fetched", msg));
        }
        Ok(())
    }
}

/// What a test of the machine is after.
#[derive(Clone, Copy, PartialEq)]
pub enum Focus {
    Number,
    OldChunk,
    ClosedChunk,
    Evict,
    EvictNotes,
    EvictReturns,
}

impl Focus {
    /// Whether it is about regions that are emptied, which are small ones then, full of the vCPUs' blocks.
    fn is_eviction(self) -> bool {
        matches!(self, Focus::Evict | Focus::EvictNotes | Focus::EvictReturns)
    }
}

pub struct ChunksTest(pub Focus);

impl Test for ChunksTest {
    type State = ();
    type Action = Act;

    fn info(&self) -> TestInfo {
        let (id, what, bug) = match self.0 {
            Focus::Number => ("x86-early-number", "code written by several vCPUs at once, and what a CPU has fetched of it", EARLY),
            Focus::OldChunk => ("x86-old-chunk", "chunks of vCPUs that don't translate for a while, against evictions", WRITE_UNASKED),
            Focus::ClosedChunk => ("x86-closed-chunk", "code that is written while its region is cleared out", COMMIT_UNASKED),
            Focus::Evict => ("x86-evict", "regions emptied while vCPUs run", AT_ONCE),
            Focus::EvictNotes => ("x86-evict-notes", "vCPUs that go in while a region is cleared out", TOO_EARLY),
            Focus::EvictReturns => ("x86-evict-returns", "calls from blocks whose region is emptied", STACK),
        };
        TestInfo {
            id: id.into(),
            description: Some(format!("emu_x86cache::Cache: {what}")),
            max_steps: Some(80),
            bug: Some(bug.into()),
            hosts: vec!["machine".into()],
            ..TestInfo::default()
        }
    }

    fn hosts(&self) -> Hosts {
        // Two chunks a region.
        let bytes = if self.0.is_eviction() { CACHE } else { 2 << 20 };
        Hosts::new().host("machine", MachineHost { warm: true, full: self.0 != Focus::Number, bytes })
    }

    fn state(&self) {}

    fn choices(&self, w: &World<'_, ()>) -> Vec<Choice<Act>> {
        let m = w.app::<Machine>("machine");
        let mut c = BlocksTest { first: false, once: false }.offers(m, None);
        let mut add = |weight: u32, a: Act| {
            if weight > 0 {
                c.push(Choice::exact(a).weight(weight));
            }
        };
        for (v, cpu) in m.cpus.iter().enumerate() {
            match &cpu.doing {
                Doing::Outside if self.0.is_eviction() => add(20, Act::Slice { v, tell: 6 }),
                Doing::Outside => (0..super::LINES).for_each(|line| add(4, Act::Translate { v, line })),
                Doing::Inside(_) if self.0 == Focus::EvictReturns && m.memory.at[v].get().is_some() => {
                    if cpu.landing.is_none() && cpu.answer == super::Answer::Done {
                        add(if m.memory.forget[v].get() { 30 } else { 0 }, Act::Obey { v });
                        add(if cpu.forgot { 40 } else { 4 }, Act::Call { v });
                    }
                }
                Doing::Publishing(..) if self.0 != Focus::OldChunk => add(8, Act::Step { v }),
                _ => {}
            }
        }
        if self.0.is_eviction() {
            add(10, Act::Fill { n: 2 });
        } else if self.0 != Focus::Number {
            // A store makes room for another translation of the line, and a region has two blocks or more.
            (0..super::LINES).for_each(|line| add(2, Act::Store { v: line % super::CPUS, line }));
            add(12, Act::Retire { n: 9 });
            add(6, Act::Fill { n: 30 });
        }
        c
    }

    fn act(&self, w: &mut World<'_, ()>, action: Act) -> Result<(), Failure> {
        w.send("machine", action);
        Ok(())
    }

    fn reply(&self, _w: &mut World<'_, ()>, _sent: &Sent, _reply: Value) -> Result<(), Failure> {
        Ok(())
    }
}
