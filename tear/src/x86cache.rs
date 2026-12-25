//! `x86-blocks`, `x86-first-translation`, `x86-beside-code` and `x86-grace`: the bookkeeping of simee's own x86-64 CPU
//! translator (`emu_x86cache::{Cache, Grace}`, `crates/emu-x86cache/src/`; #4837, #4838).
//!
//! The first three run three vCPUs over the real cache, each a step at a time: look a block
//! up, follow its exit, link it, translate, store to code through the slow path or through a write tag, poll,
//! evict. An answer to a request is three steps, so that others get between them: the vCPU takes the bits and does what they
//! ask, says `Inside::point`, and looks at the word again. The code's memory is a fake that knows where each block is and where its exit leads. A line of
//! guest code is a number that counts its stores, and a block carries the number it was translated from.
//! The first has more links, stores and evictions, the second more translations and tags, the third more single stores that are let
//! through beside code (`Cache::allow_store`) while their line is translated.
//!
//! A vCPU publishes in three steps too: it goes in, writes the code in its own chunk without the cache's lock, and adds the block with it.
//! Each vCPU's CPU is taken to have fetched the code as it was when it last serialized.
//!
//! `x86-grace` runs three vCPUs and a thread that isn't one over `Grace` alone: enter, poll, leave, waits and exclusive
//! steps, any number at once. Each wait pokes a vCPU once.
//!
//! No threads: a blocking call is taken apart into the steps it is made of, and the actions decide who
//! takes the next one, so a replay is exact. Not covered: the memory orderings, and the condition variable a
//! waiter sleeps on. `no_vcpu_enters_an_old_block` and `many_waiters_at_once` in the crate run those on
//! real threads. Nor what a CPU fetched ahead and still has (the design's section 4.1): here every vCPU sees each change to the code
//! at once, `serialize` does nothing, and a link that has to wait for it is made in the same action.
//!
//! `--plant-bug`: `patch-after-unlock` stores a link's displacement one action after the cache made the link, as a
//! caller would who gets a list of patches. `watched-means-settled` doesn't wait for grace when the page
//! was watched already, as docs/design/x86-translator.md first had it. `enter-unasked` enters without a look at the
//! exclusive step. `over-too-early` says that a single store is over before it has landed.
//!
//! Invariants: `freed`: no vCPU arrives where there is no block, none is in a block whose bytes are written, and nothing
//! is patched there; `stale`: once a store to code has waited for grace, no vCPU enters a block from before it,
//! and the vCPU that stored doesn't as soon as its store returns; `unseen`: no store through a tag, or let through once, hits a line
//! that has a block, or had its bytes read for one that is published; `fetched`: no vCPU runs a block whose code was written after its CPU last
//! serialized; `alone`: nobody is inside during an exclusive
//! step; `twice`: vCPUs that found the cache full at the same time evict one region between them; `grace`: a wait is over
//! exactly when all that were inside have polled or left; `stuck`: when vCPUs answer their pokes, and do no more than that,
//! every wait and every exclusive step ends, and none is told to leave for nothing.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

pub mod chunks;
pub mod reads;

use chunks::Work;
use emu_x86cache::{
    Block, BlockId, Cache, Claim, Evictions, Exclusive, Grace, Host as Code, Inside, Link, Linked, Made, PageId, Patch, Polled, Refused,
    Room, Settling, Waiting,
};
use emu_x86cpu::CodeMode;
use emu_x86gen::{Exit, ExitKind, Key, Unit};
use emu_x86math::CHUNK;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World};

const LATE_PATCH: &str = "patch-after-unlock";
const TRUST: &str = "watched-means-settled";
const UNASKED: &str = "enter-unasked";
const EARLY: &str = "over-too-early";
const CPUS: usize = 3;
/// Lines of guest code, two in each of two pages. The block of each jumps to the next.
const LINES: usize = 4;
const CACHE: u32 = 1 << 16;
/// A block's length, and where its displacement and its stub are.
const LEN: u32 = 64;
const EXIT: u32 = 8;
const STUB: u32 = 60;

fn fail(name: &str, msg: impl Into<String>) -> Failure {
    Failure::assert(name, msg.into())
}

/// It is never freed: what waits for it is kept beside it, and a run makes one or two.
fn grace(cpus: usize) -> &'static Grace {
    Box::leak(Box::new(Grace::new(cpus)))
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Act {
    /// vCPU `v` enters translated code, if it is outside, and looks at its request word.
    Enter {
        v: usize,
    },
    /// It looks for the block of `line`, in its jump cache first, and links the exit it came from.
    Find {
        v: usize,
        line: usize,
    },
    /// It takes its block's exit.
    Follow {
        v: usize,
    },
    /// An interrupt, or whatever else sets a bit in its request word and has nothing to do with blocks.
    Ring {
        v: usize,
    },
    /// It looks at its request word, takes the bits and does what they ask.
    Poll {
        v: usize,
    },
    /// It says that it has, and leaves when it is told to.
    Point {
        v: usize,
    },
    /// It looks at the word again, and if it is 0 goes on, with its jump if that is what polled.
    Again {
        v: usize,
    },
    Leave {
        v: usize,
    },
    /// It begins to translate `line`.
    Translate {
        v: usize,
        line: usize,
    },
    /// Whatever it waits for or works at goes on by a step.
    Step {
        v: usize,
    },
    /// It stores to `line` through the slow path.
    Store {
        v: usize,
        line: usize,
    },
    /// The same, and vCPU `w` takes a step right before or right after the bytes change.
    StoreAcross {
        v: usize,
        line: usize,
        w: usize,
        before: bool,
    },
    /// It looks its page up for a write.
    Tag {
        v: usize,
        page: usize,
    },
    /// Translated code checks its tag for `line`, and stores later.
    Check {
        v: usize,
        line: usize,
    },
    /// It asks to store to `line` once without a tag, and does so later if it may.
    Allow {
        v: usize,
        line: usize,
    },
    Land {
        v: usize,
    },
    /// It begins to evict, though nobody was refused a place.
    Evict {
        v: usize,
    },
    /// Blocks as long as a region fill up to `n` of them.
    Fill {
        n: u32,
    },
    /// Up to `n` blocks of the oldest region are forgotten ahead of its eviction.
    Retire {
        n: usize,
    },
    /// vCPU `v` does that to one block, and the vCPUs are told of it if there are `tell` by now.
    Slice {
        v: usize,
        tell: usize,
    },
    /// The block it is in stores to `page`, misses, and gets a write tag if it can have one.
    Write {
        v: usize,
        page: usize,
    },
    /// The walk for a miss of the block it is in stores to `line`.
    Walk {
        v: usize,
        line: usize,
    },
    /// It asks which block and which guest instruction are at a host offset that it was at.
    Ask {
        v: usize,
    },
    /// On its way back into its block, as after a miss that was filled, it takes an order to forget blocks. It goes on in the block, though it
    /// may be one of them, and its poke is for the next poll.
    Obey {
        v: usize,
    },
    /// Its block calls: where that comes back is on the vCPU's return stack.
    Call {
        v: usize,
    },
}

fn key(line: usize) -> Key {
    let page = 1 + line as u64 / 2;
    Key { pc: 0x7f00_0000_0000 + page * 4096 + line as u64 % 2 * 64, frame: page * 4096, mode: CodeMode(0x4e) }
}

fn next(line: usize) -> usize {
    (line + 1) % LINES
}

fn unit(line: usize) -> Unit {
    let mut code = vec![0; LEN as usize];
    code[EXIT as usize] = (STUB - EXIT - 4) as u8;
    let kind = if line.is_multiple_of(2) { ExitKind::SamePage } else { ExitKind::OtherPage };
    let exits = vec![Exit { at: EXIT, kind, target: key(next(line)).pc }];
    Unit { code, source_len: 64, exits, points: reads::points(line), outer: Some(4) }
}

#[derive(Clone, Debug)]
struct Image {
    /// Its line and the number it was translated from; `None` for one that only fills a region.
    of: Option<(usize, u64)>,
    len: u32,
    /// Where its exit leads.
    goes: u32,
    /// [`Memory::clock`] when its bytes were stored.
    written: u64,
}

/// A `Cell` for a host that has to be `Send`. One thread uses it, so it is never contended.
#[derive(Default)]
struct Slot<T>(Mutex<T>);

impl<T> Slot<T> {
    fn borrow(&self) -> MutexGuard<'_, T> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn set(&self, value: T) {
        *self.borrow() = value;
    }

    fn get(&self) -> T
    where
        T: Copy,
    {
        *self.borrow()
    }

    fn take(&self) -> T
    where
        T: Default,
    {
        std::mem::take(&mut *self.borrow())
    }
}

/// The code's memory and what the vCPUs were asked, as `emu-x86run` would have them.
#[derive(Default)]
struct Memory {
    images: Slot<BTreeMap<u32, Image>>,
    /// What the code being written is from.
    publishing: Slot<Option<(usize, u64)>>,
    /// Goes up with every write of code.
    clock: Slot<u64>,
    /// What each vCPU's CPU has fetched is from then, or later.
    fetched: [Slot<u64>; CPUS],
    /// As `CodeMemory` in emu-x86run has them: the code of every block before `stored` is, and how often everyone serialized.
    stored: Slot<u32>,
    serialized: Slot<u32>,
    /// Where the block is that is getting its number.
    committing: Slot<Option<u32>>,
    /// Where each vCPU's code is that isn't published yet.
    writing: [Slot<Option<u32>>; CPUS],
    /// The regions that were closed and aren't emptied yet, oldest first; a region's size; and how many were emptied.
    closed: Slot<Vec<u32>>,
    region: Slot<u32>,
    evictions: Slot<u32>,
    /// The entry of the block each vCPU is in.
    at: [Slot<Option<u32>>; CPUS],
    tags: [[Slot<bool>; 2]; CPUS],
    forget: [Slot<bool>; CPUS],
    /// The blocks whose calls each vCPU may return to.
    returns: [Slot<Vec<u32>>; CPUS],
    poked: [Slot<bool>; CPUS],
    /// With the planted bug, a link's patch waits here.
    keep: Slot<bool>,
    kept: Slot<Option<Patch>>,
    breach: Slot<Option<String>>,
    /// Which block is where, to compare the cache's answers with.
    truth: reads::Truth,
}

impl Memory {
    fn breach(&self, msg: String) {
        self.breach.borrow().get_or_insert(msg);
    }

    /// Notes the regions that the cache has emptied since the last time. Whoever still is in one, or writes there, was missed.
    fn settle_evictions(&self) {
        for _ in 0..self.truth.take_evictions() {
            self.evictions.set(self.evictions.get() + 1);
            if self.closed.borrow().is_empty() {
                return self.breach("a region is emptied that wasn't closed".into());
            }
            let start = self.closed.borrow().remove(0);
            let gone = start..start + self.region.get();
            for v in 0..CPUS {
                for (at, what) in [(self.at[v].get(), "is in a block"), (self.writing[v].get(), "has written a block")] {
                    if let Some(at) = at.filter(|at| gone.contains(at)) {
                        self.breach(format!("vCPU {v} {what} at {at:#x}, in a region that is emptied"));
                    }
                }
            }
            // One that hasn't taken its order yet empties its stack before it runs anything.
            for v in (0..CPUS).filter(|&v| !self.forget[v].get()) {
                if let Some(at) = self.returns[v].borrow().iter().find(|at| gone.contains(at)) {
                    self.breach(format!("vCPU {v} may return to a block at {at:#x}, in a region that is emptied"));
                }
            }
            self.images.borrow().retain(|e, _| !gone.contains(e));
            self.truth.evicted(&gone);
        }
    }

    /// Asks the cache about every block, from inside one of its calls. `told` as for [`reads::Truth::look`].
    fn look(&self, told: bool) {
        self.settle_evictions();
        self.truth.look(told);
    }

    fn store(&self, p: Patch) {
        let mut images = self.images.borrow();
        match images.range_mut(..=p.at).next_back() {
            Some((entry, image)) if p.at == entry + EXIT => image.goes = p.to,
            _ => self.breach(format!("a patch at {:#x}, where no block's exit is", p.at)),
        }
    }
}

impl Code for Memory {
    fn write(&self, at: u32, code: &[u8]) {
        let len = code.len() as u32;
        self.look(true);
        self.truth.written(at, len);
        let mut images = self.images.borrow();
        let over: Vec<u32> = images.iter().filter(|(e, i)| **e < at + len && at < **e + i.len).map(|(e, _)| *e).collect();
        for e in over {
            images.remove(&e);
            self.breach(format!("new code at {at:#x} over the block at {e:#x}, which wasn't evicted"));
        }
        if let Some(v) = self.at.iter().position(|a| a.get().is_some_and(|a| a >= at && a < at + len)) {
            self.breach(format!("vCPU {v} is where new code is written, at {at:#x}"));
        }
        let written = self.clock.get() + 1;
        self.clock.set(written);
        images.insert(at, Image { of: self.publishing.get(), len, goes: at + STUB, written });
    }

    fn stored(&self, id: BlockId) {
        self.look(true);
        self.stored.set(id.0.wrapping_add(1));
        self.truth.published(id, self.committing.take().expect("the model said which block it is"));
    }

    fn close(&self, at: u32) {
        self.closed.borrow().push(at);
    }

    fn patch(&self, p: Patch) {
        self.look(false);
        if self.keep.get() { self.kept.set(Some(p)) } else { self.store(p) }
    }

    /// Those in translated code do it at once, and the others before they go in, because of the count.
    fn serialize(&self) {
        self.serialized.set(self.serialized.get() + 1);
        for v in (0..CPUS).filter(|&v| self.at[v].get().is_some()) {
            self.fetched[v].set(self.clock.get());
        }
    }

    fn forget(&self, cpu: usize) {
        // Nothing is removed between the first vCPU's order and the last one's.
        if cpu == 0 {
            self.look(true);
        }
        self.forget[cpu].set(true);
        self.truth.untold.set(false);
    }

    fn clear_write_tags(&self, cpu: usize, frame: u64) {
        self.tags[cpu][frame as usize / 4096 - 1].set(false);
    }

    fn poke(&self, cpu: usize) {
        self.poked[cpu].set(true);
    }
}

/// What a vCPU is doing.
enum Doing {
    Outside,
    Inside(Inside<'static>),
    Settling(usize, Option<PageId>, Settling<'static>),
    /// The bytes were read, and it is outside.
    Generated(Work),
    /// It is inside to publish that, and its code is there if it says where.
    Publishing(Inside<'static>, Work, Option<u32>),
    /// Its store to these lines waits for the others to leave the removed blocks.
    Removing(Waiting<'static>, usize, u64),
    /// To evict: whether the region is cleared out, the evictions there had been when it was refused a place, and whether it was.
    Evicting(bool, Evictions, bool),
}

/// How far it is with its answer to a request.
#[derive(Clone, Copy, PartialEq)]
enum Answer {
    Done,
    /// It took bits out of its request word, and did what they ask.
    Taken,
    /// It said [`Inside::point`], and hasn't looked at the word again.
    Pointed,
}

struct Vcpu {
    doing: Doing,
    answer: Answer,
    /// The indirect jump that polled.
    jump: Option<usize>,
    jumps: [Option<u32>; LINES],
    /// The number of its own last store to each line.
    own: [u64; LINES],
    /// The block and line whose exit it took last.
    from: Option<(BlockId, usize)>,
    /// A store that has passed its check.
    landing: Option<usize>,
    /// A patch it hasn't stored yet (planted).
    late: Option<Patch>,
    /// [`Cache::removals`] before it last looked up a block that it then went to.
    removals: u64,
    kept: Option<reads::Kept>,
    room: Room,
    mark: Mark,
    /// `Area::forgot` in emu-x86run: it took an order to forget blocks and stayed in one. And that block, if it was gone already.
    forgot: bool,
    old: Option<u32>,
}

/// `Mark` in emu-x86run: what its CPU's last serializing instruction was good for.
#[derive(Clone, Copy)]
struct Mark {
    stored: BlockId,
    serialized: u32,
    wanted: bool,
}

pub struct Machine {
    cache: Arc<Cache>,
    grace: &'static Grace,
    memory: Arc<Memory>,
    cpus: Vec<Vcpu>,
    ram: [u64; LINES],
    /// The last store to each line whose removal has waited for grace.
    settled: [u64; LINES],
    /// The cache's size, and the chunk of somebody who fills it with other blocks: one more vCPU, which never stays inside.
    bytes: u32,
    filler: Room,
    /// By line, the removed blocks that vCPUs were in when a store to the line began, and that they had been told to forget before. They may
    /// go on to their next poll, and nobody waits for them again.
    excused: [[Option<u32>; CPUS]; LINES],
    filled: u64,
    bug: Option<String>,
    /// Whose removed blocks are still alive in the index (planted).
    burier: Option<usize>,
    /// The line that an exit was linked to last, until somebody stores to it.
    linked: Option<usize>,
}

type Outcome = Result<(), Failure>;

impl Machine {
    /// With `warm`, every line has its block.
    fn new(bug: Option<String>, warm: bool, bytes: u32) -> Result<Machine, Failure> {
        let vcpu = |_| Vcpu {
            doing: Doing::Outside,
            answer: Answer::Done,
            jump: None,
            jumps: [None; LINES],
            own: [0; LINES],
            from: None,
            landing: None,
            late: None,
            removals: 0,
            kept: None,
            room: Room::default(),
            mark: Mark { stored: BlockId(0), serialized: 0, wanted: true },
            forgot: false,
            old: None,
        };
        let mut m = Machine {
            cache: Arc::new(Cache::new(bytes, 1024, CPUS).expect("64 KiB")),
            grace: grace(CPUS + 1),
            memory: Arc::default(),
            cpus: (0..CPUS).map(vcpu).collect(),
            ram: [1; LINES],
            settled: [0; LINES],
            bytes,
            filler: Room::default(),
            excused: [[None; CPUS]; LINES],
            filled: 0,
            bug,
            burier: None,
            linked: None,
        };
        m.memory.region.set(bytes / 16);
        m.memory.truth.start(&m.cache, m.bug.is_some(), bytes / 16);
        m.bury();
        for line in 0..if warm { LINES } else { 0 } {
            m.act(Act::Translate { v: 0, line })?;
            for _ in 0..4 {
                m.step(0)?;
            }
            m.act(Act::Leave { v: 0 })?;
        }
        Ok(m)
    }

    fn planted(&self, bug: &str) -> bool {
        self.bug.as_deref() == Some(bug)
    }

    /// The vCPU looks at its request word: when it enters, at a poll, and after each `point`. True when it is 0. If not, it
    /// can do nothing but answer.
    fn look(&mut self, v: usize) -> bool {
        let asked = self.memory.poked[v].take();
        let forget = self.memory.forget[v].take();
        if forget {
            self.cpus[v].jumps = [None; LINES];
            self.cpus[v].mark.wanted = true;
            self.memory.returns[v].take();
        }
        self.cpus[v].answer = if asked || forget { Answer::Taken } else { Answer::Done };
        self.cpus[v].answer == Answer::Done
    }

    /// The jump cache first, as translated code does, and the exit it came from is linked.
    fn jump(&mut self, v: usize, inside: &Inside<'_>, line: usize) -> Outcome {
        let removals = self.cache.removals();
        let found = self.find(inside, line);
        if let Some((id, entry)) = found {
            self.ask_page(v, inside, Block { id, entry })?;
            self.found(v, id);
        }
        if self.cpus[v].jumps[line].is_none() {
            self.cpus[v].removals = removals;
        }
        if let Some(entry) = self.cpus[v].jumps[line].or(found.map(|f| f.1)) {
            // Translated code that finds it in its jump cache goes there without asking anybody.
            if self.memory.at[v].get().is_none() || self.cpus[v].jumps[line].is_none() {
                self.entering(v);
            }
            self.cpus[v].jumps[line] = Some(entry);
            self.arrive(v, line, entry)?;
        }
        if let (Some((from, target)), Some((to, _))) = (self.cpus[v].from.take(), found)
            && target == line
        {
            self.memory.keep.set(self.planted(LATE_PATCH));
            let link = Link { from, exit: 0, to };
            let made = match self.cache.link(link, &*self.memory) {
                Linked::Done => true,
                Linked::Never => false,
                Linked::Later => self.cache.link_all(&[link], &*self.memory) == 1,
            };
            if made {
                self.linked = Some(line);
            }
            self.memory.keep.set(false);
            self.cpus[v].late = self.memory.kept.take();
        }
        Ok(())
    }

    fn arrive(&mut self, v: usize, line: usize, entry: u32) -> Outcome {
        let image = self.memory.images.borrow().get(&entry).cloned();
        let Some(Image { of: Some((l, value)), written, .. }) = image else {
            return Err(fail("freed", format!("vCPU {v} goes to {entry:#x} for line {line}, where there is no block of code")));
        };
        if l != line {
            return Err(fail("freed", format!("vCPU {v} goes to {entry:#x} for line {line}, where line {l}'s block is")));
        }
        let floor = self.settled[line].max(self.cpus[v].own[line]);
        if value < floor {
            return Err(fail("stale", format!("vCPU {v} enters a block of line {line} from store {value}, after store {floor}")));
        }
        self.is_fresh(v, entry, written)?;
        self.memory.at[v].set(Some(entry));
        self.keep_place(v, entry);
        Ok(())
    }

    /// The entry of the living block of `line`, asked by who is inside.
    fn find(&self, inside: &Inside<'_>, line: usize) -> Option<(BlockId, u32)> {
        self.cache.find(inside, &key(line)).map(|b| (b.id, b.entry))
    }

    fn act(&mut self, action: Act) -> Outcome {
        let v = match action {
            Act::Fill { n } => return self.fill(n),
            Act::Retire { n } => {
                self.before_clearing();
                self.cache.retire(n, self.grace, &*self.memory);
                self.after_clearing();
                self.removed_by(None);
                return Ok(());
            }
            Act::Enter { v }
            | Act::Find { v, .. }
            | Act::Follow { v }
            | Act::Ring { v }
            | Act::Poll { v }
            | Act::Point { v }
            | Act::Again { v }
            | Act::Leave { v }
            | Act::Translate { v, .. }
            | Act::Step { v }
            | Act::Store { v, .. }
            | Act::StoreAcross { v, .. }
            | Act::Tag { v, .. }
            | Act::Check { v, .. }
            | Act::Allow { v, .. }
            | Act::Land { v }
            | Act::Evict { v }
            | Act::Slice { v, .. }
            | Act::Write { v, .. }
            | Act::Walk { v, .. }
            | Act::Ask { v }
            | Act::Obey { v }
            | Act::Call { v } => v,
        };
        self.begins(v);
        if let Some(p) = self.cpus[v].late.take() {
            self.memory.store(p);
        }
        let outside = matches!(self.cpus[v].doing, Doing::Outside);
        match action {
            Act::Ring { .. } => {
                self.memory.poked[v].set(true);
                Ok(())
            }
            Act::Enter { .. } if outside => {
                if let Some(inside) = self.grace.enter(v) {
                    self.drop_place(v);
                    self.look(v);
                    self.cpus[v].doing = Doing::Inside(inside);
                }
                Ok(())
            }
            Act::Translate { line, .. } if outside => {
                let page = self.cache.page(&key(line));
                let watched_before = self.cache.watched(key(line).frame) != 0;
                let watched = self.cache.watch(key(line).frame, 1 << (line % 2));
                self.cpus[v].doing = if watched_before && self.planted(TRUST) {
                    Doing::Generated(Work { line, page, source: watched.trust(), value: self.ram[line] })
                } else {
                    let settling = watched.clear(&self.cache, self.grace, Some(v), &*self.memory);
                    settling.left().for_each(|c| self.memory.poke(c));
                    Doing::Settling(line, page, settling)
                };
                Ok(())
            }
            Act::Store { line, .. } if outside => self.slow_store(v, line, None),
            Act::StoreAcross { line, w, before, .. } if outside && w != v => self.slow_store(v, line, Some((w, before))),
            Act::Tag { page, .. } if outside => {
                let tag = &self.memory.tags[v][page];
                if !self.cache.allow_writes((page as u64 + 1) * 4096, || tag.set(true)) {
                    tag.set(false);
                }
                Ok(())
            }
            Act::Evict { .. } if outside => {
                let seen = self.cache.evictions();
                self.cpus[v].doing = Doing::Evicting(false, seen, false);
                Ok(())
            }
            Act::Slice { tell, .. } if outside => {
                self.retire_one(v, tell);
                Ok(())
            }
            Act::Step { .. } => self.step(v),
            _ if matches!(self.cpus[v].doing, Doing::Inside(_)) => self.run(v, action),
            _ => Ok(()),
        }
    }

    /// What a vCPU does in translated code.
    fn run(&mut self, v: usize, action: Act) -> Outcome {
        let Doing::Inside(inside) = std::mem::replace(&mut self.cpus[v].doing, Doing::Outside) else { unreachable!("checked by `act`") };
        // Between its check and the store, translated code does nothing else.
        let landing = self.cpus[v].landing;
        let answer = self.cpus[v].answer;
        match action {
            Act::Land { .. } => {
                if let Some(line) = self.cpus[v].landing.take() {
                    self.ram[line] += 1;
                    self.cpus[v].own[line] = self.ram[line];
                    if self.find(&inside, line).is_some() {
                        return Err(fail("unseen", format!("vCPU {v} stores to line {line} without a word, and the line has a block")));
                    }
                }
            }
            _ if landing.is_some() => {}
            Act::Point { .. } if answer == Answer::Taken => {
                self.goes_out(v);
                self.cache.store_is_over(&inside);
                match inside.point() {
                    Polled::GoOn => {
                        self.cpus[v].answer = Answer::Pointed;
                        self.drop_place(v);
                    }
                    Polled::Leave => {
                        self.cpus[v].answer = Answer::Done;
                        self.cpus[v].jump = None;
                        drop(inside);
                        return Ok(());
                    }
                }
            }
            // The stores that the vCPU knows of now are those it may not miss, so nothing gets between this look and the jump.
            Act::Again { .. } if answer == Answer::Pointed => {
                if self.look(v)
                    && let Some(line) = self.cpus[v].jump.take()
                {
                    self.jump(v, &inside, line)?;
                }
            }
            _ if answer != Answer::Done => {}
            Act::Leave { .. } => {
                self.memory.at[v].set(None);
                self.goes_out(v);
                self.cache.store_is_over(&inside);
                drop(inside);
                return Ok(());
            }
            Act::Poll { .. } => {
                if !self.look(v) {
                    self.memory.at[v].set(None);
                    self.cpus[v].from = None;
                }
            }
            Act::Check { line, .. } => {
                if self.memory.tags[v][line / 2].get() {
                    self.cpus[v].landing = Some(line);
                }
            }
            Act::Allow { line, .. } => {
                let allowed = self.cache.allow_store(&inside, key(line).frame + line as u64 % 2 * 64, 8);
                // It may be storing to its own block, which nobody watches once it is forgotten.
                let gone = |at| !self.cache.still_has(&inside, at);
                if allowed && self.memory.at[v].get().is_some_and(gone) {
                    self.cache.store_is_over(&inside);
                    self.memory.at[v].set(None);
                } else if allowed {
                    self.cpus[v].landing = Some(line);
                    if self.planted(EARLY) {
                        self.cache.store_is_over(&inside);
                    }
                }
            }
            Act::Find { line, .. } => {
                // An indirect jump polls before it looks in the jump cache.
                if self.look(v) {
                    self.jump(v, &inside, line)?;
                } else {
                    self.memory.at[v].set(None);
                    self.cpus[v].jump = Some(line);
                }
            }
            Act::Follow { .. } => {
                if let Some(at) = self.memory.at[v].get() {
                    let image = self.memory.images.borrow().get(&at).cloned();
                    let Some(Image { of: Some((line, _)), goes, .. }) = image else {
                        return Err(fail("freed", format!("vCPU {v} is at {at:#x}, where there is no block of code")));
                    };
                    if goes == at + STUB {
                        self.cpus[v].from = self.left_through(v, &inside, at)?.map(|id| (id, next(line)));
                        self.memory.at[v].set(None);
                    } else {
                        // Another page's block is entered one word in.
                        self.arrive(v, next(line), goes / 16 * 16)?;
                    }
                }
            }
            Act::Obey { .. } => self.obey(v),
            Act::Call { .. } => self.call(v),
            Act::Write { .. } | Act::Walk { .. } | Act::Ask { .. } => {
                if let Some(inside) = self.ask(v, inside, &action)? {
                    self.cpus[v].doing = Doing::Inside(inside);
                }
                return Ok(());
            }
            _ => {}
        }
        if self.memory.at[v].get().is_none() {
            self.goes_out(v);
        }
        self.cpus[v].doing = Doing::Inside(inside);
        Ok(())
    }

    fn step(&mut self, v: usize) -> Outcome {
        self.cpus[v].doing = match std::mem::replace(&mut self.cpus[v].doing, Doing::Outside) {
            Doing::Settling(line, page, s) => match s.done(&self.cache) {
                Ok(source) => Doing::Generated(Work { line, page, source, value: self.ram[line] }),
                Err(s) => Doing::Settling(line, page, s),
            },
            Doing::Generated(work) => self.go_in(v, work),
            Doing::Publishing(inside, work, None) => self.write(v, inside, work)?,
            Doing::Publishing(inside, work, Some(entry)) => self.commit(v, inside, work, entry)?,
            Doing::Removing(mut w, line, value) => {
                if w.done() {
                    self.settle(line, value)?;
                    Doing::Outside
                } else {
                    Doing::Removing(w, line, value)
                }
            }
            Doing::Evicting(false, seen, full) => Doing::Evicting(self.evict_step(v, seen), seen, full),
            Doing::Evicting(true, seen, full) => {
                let others = self.memory.evictions.get();
                match self.cache.finish_evict(self.grace, seen) {
                    None => Doing::Evicting(true, seen, full),
                    Some(emptied) => {
                        self.memory.settle_evictions();
                        if self.memory.evictions.get() != others + u32::from(emptied) {
                            return Err(fail("twice", format!("a vCPU empties a region: {emptied}, and the count says otherwise")));
                        }
                        Doing::Outside
                    }
                }
            }
            other => other,
        };
        Ok(())
    }

    /// A store to `line` begins.
    fn excuse(&mut self, line: usize) {
        for v in 0..CPUS {
            let told = |at| self.memory.forget[v].get() && !self.memory.truth.lives(at) || self.cpus[v].old == Some(at);
            let at = self.memory.at[v].get().filter(|&at| told(at));
            self.excused[line][v] = at;
        }
    }

    /// The store that wrote `value` is over. Whoever made it counts on that nobody runs the old bytes from now on.
    fn settle(&mut self, line: usize, value: u64) -> Outcome {
        self.settled[line] = self.settled[line].max(value);
        let images = self.memory.images.borrow();
        for v in 0..CPUS {
            let Some(at) = self.memory.at[v].get().filter(|&at| self.excused[line][v] != Some(at)) else { continue };
            if let Some(Image { of: Some((l, from)), .. }) = images.get(&at)
                && *l == line
                && *from < value
            {
                return Err(fail("running", format!("vCPU {v} is in a block of line {line} from store {from}, and store {value} is over")));
            }
        }
        Ok(())
    }

    fn slow_store(&mut self, v: usize, line: usize, across: Option<(usize, bool)>) -> Outcome {
        let (cache, memory, grace) = (self.cache.clone(), self.memory.clone(), self.grace);
        let at = key(line).frame + line as u64 % 2 * 64;
        self.excuse(line);
        let (stepped, removed) = cache.store(at, 8, &*memory, || {
            let before = across.filter(|a| a.1).map_or(Ok(()), |(w, _)| self.step(w));
            self.ram[line] += 1;
            self.linked = self.linked.filter(|&l| l != line);
            let after = across.filter(|a| !a.1).map_or(Ok(()), |(w, _)| self.step(w));
            before.and(after)
        });
        self.removed_by(Some(v));
        stepped?;
        self.cpus[v].own[line] = self.ram[line];
        let waiting = removed.start(grace, Some(v));
        waiting.left().for_each(|c| memory.poke(c));
        self.cpus[v].doing = Doing::Removing(waiting, line, self.ram[line]);
        Ok(())
    }

    fn fill(&mut self, n: u32) -> Outcome {
        for _ in 0..n {
            // Kept out by an exclusive step.
            let Some(inside) = self.grace.enter(CPUS) else { break };
            let k = Key { pc: 0x7e00_0000_0000 + self.filled * 64, frame: 0x3000 + self.filled / 64 * 4096, ..key(0) };
            let code = vec![0; (self.bytes / 16).min(CHUNK) as usize];
            let unit = Unit { code, source_len: 64, exits: Vec::new(), points: Vec::new(), outer: None };
            let settling = self.cache.watch(k.frame, !0).clear(&self.cache, self.grace, None, &*self.memory);
            let Ok(source) = settling.done(&self.cache) else { return Err(fail("model", "nobody has a tag for this page")) };
            self.memory.publishing.set(None);
            self.memory.truth.publishing(k, None, Vec::new());
            let made = Made { key: &k, page: None, beyond: None, unit: &unit };
            let wrote = self.cache.write_step(&inside, &mut self.filler, &source, &made, &*self.memory);
            let published = wrote.and_then(|entry| {
                self.memory.committing.set(Some(entry));
                self.cache.commit_step(&mut self.filler, &source, &made, entry, &*self.memory).expect("nobody else had a turn")
            });
            match published {
                Ok(_) => self.filled += 1,
                Err(Refused::Full(_)) => break,
                Err(e) => return Err(fail("model", format!("a block that fills a region: {e:?}"))),
            }
        }
        Ok(())
    }
}

pub struct MachineHost {
    warm: bool,
    /// Every region holds code from the start.
    full: bool,
    bytes: u32,
}

impl Host for MachineHost {
    type App = Machine;
    type Action = Act;
    type Reply = Value;
    type Snap = Value;

    fn open(&self, ctx: &HostCtx) -> Result<Machine, Failure> {
        let mut m = Machine::new(ctx.bug.clone(), self.warm, self.bytes)?;
        if self.full {
            // The first chunk is a vCPU's.
            m.act(Act::Fill { n: 16 * (self.bytes / 16).div_ceil(CHUNK) - 1 })?;
        }
        Ok(m)
    }

    fn act(&self, m: &mut Machine, action: Act, _ctx: &HostCtx) -> Result<Value, Failure> {
        m.act(action)?;
        m.memory.settle_evictions();
        match m.memory.breach.take() {
            Some(msg) => Err(fail("freed", msg)),
            None => m.look_on().map(|()| json!({ "stores": m.ram })),
        }
    }

    fn observe(&self, m: &Machine, _ctx: &HostCtx) -> Option<Value> {
        let doing = |c: &Vcpu| match &c.doing {
            Doing::Outside => "outside".to_string(),
            Doing::Inside(_) if c.answer == Answer::Taken => "inside, and took its request bits".to_string(),
            Doing::Inside(_) if c.answer == Answer::Pointed => "inside, and said point".to_string(),
            Doing::Inside(i) => format!("inside at {:x?}", m.memory.at[i.cpu()].get()),
            Doing::Settling(l, ..) => format!("settling for line {l}"),
            Doing::Generated(w) => format!("generated line {} from store {}", w.line, w.value),
            Doing::Publishing(_, w, at) => format!("publishing line {} from store {}, written at {at:x?}", w.line, w.value),
            Doing::Removing(_, l, value) => format!("waiting after store {value} to line {l}"),
            Doing::Evicting(false, ..) => "clearing a region out".to_string(),
            Doing::Evicting(true, ..) => "waiting to empty a region".to_string(),
        };
        let blocks: Vec<_> = m.memory.images.borrow().iter().filter_map(|(e, i)| i.of.map(|of| (*e, of, i.goes))).collect();
        Some(json!({ "cpus": m.cpus.iter().map(doing).collect::<Vec<_>>(), "blocks": blocks, "ram": m.ram, "settled": m.settled }))
    }
}

/// `x86-blocks`, or `x86-first-translation` with `first`, and `x86-beside-code` with `once` too.
pub struct BlocksTest {
    pub first: bool,
    pub once: bool,
}

impl Test for BlocksTest {
    type State = ();
    type Action = Act;

    fn info(&self) -> TestInfo {
        let (id, what, bug) = if self.once {
            ("x86-beside-code", "single stores beside code against its translation", EARLY)
        } else if self.first {
            ("x86-first-translation", "a store against the first translation of its page", TRUST)
        } else {
            ("x86-blocks", "links against stores to code against evictions", LATE_PATCH)
        };
        TestInfo {
            id: id.into(),
            description: Some(format!("emu_x86cache::Cache: {what}")),
            max_steps: Some(if self.first { 40 } else { 80 }),
            bug: Some(bug.into()),
            hosts: vec!["machine".into()],
            ..TestInfo::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("machine", MachineHost { warm: !self.first, full: false, bytes: CACHE })
    }

    fn state(&self) {}

    fn choices(&self, w: &World<'_, ()>) -> Vec<Choice<Act>> {
        self.offers(w.app::<Machine>("machine"), None)
    }

    fn act(&self, w: &mut World<'_, ()>, action: Act) -> Result<(), Failure> {
        w.send("machine", action);
        Ok(())
    }

    fn reply(&self, _w: &mut World<'_, ()>, _sent: &Sent, _reply: Value) -> Result<(), Failure> {
        Ok(())
    }
}

impl BlocksTest {
    /// Only what the vCPUs can do from where they are: most of a random mix would do nothing.
    fn offers(&self, m: &Machine, focus: Option<reads::Focus>) -> Vec<Choice<Act>> {
        let mut c = Vec::new();
        let mut add = |weight: u32, a: Act| {
            if weight > 0 {
                c.push(Choice::exact(a).weight(weight));
            }
        };
        let first = u32::from(self.first);
        let once = u32::from(self.once);
        let blocks = 1 - first;
        // One page is enough for the race, and is hit more often.
        let lines = if self.first { 2 } else { LINES };
        // Both races are short: a store to the line that was just linked to, and a translation from a page with a store on its way.
        let store = |line: usize| if m.linked == Some(line) { 1 + 11 * blocks } else { 1 };
        let translate = |line: usize| if m.cpus.iter().any(|c| c.landing.is_some_and(|l| l / 2 == line / 2)) { 1 + 5 * first } else { 1 };
        let busy = |v: usize| !matches!(m.cpus[v].doing, Doing::Outside | Doing::Inside(_));
        for (v, cpu) in m.cpus.iter().enumerate() {
            match &cpu.doing {
                Doing::Outside => {
                    add(10, Act::Enter { v });
                    add(blocks, Act::Evict { v });
                    for page in 0..lines / 2 {
                        add(1 + 8 * (first - once), Act::Tag { v, page });
                    }
                    for line in 0..lines {
                        add(3 * translate(line), Act::Translate { v, line });
                        add(2 * store(line), Act::Store { v, line });
                        for w in (0..CPUS).filter(|&w| w != v && busy(w)) {
                            add(store(line), Act::StoreAcross { v, line, w, before: true });
                            add(store(line), Act::StoreAcross { v, line, w, before: false });
                        }
                    }
                }
                Doing::Inside(_) if cpu.landing.is_some() => add(10, Act::Land { v }),
                Doing::Inside(_) if cpu.answer == Answer::Taken => add(10, Act::Point { v }),
                Doing::Inside(_) if cpu.answer == Answer::Pointed => add(10, Act::Again { v }),
                Doing::Inside(_) => {
                    add(3, Act::Poll { v });
                    add(6, Act::Ring { v });
                    add(4, Act::Leave { v });
                    if m.memory.at[v].get().is_some() {
                        add(20, Act::Follow { v });
                    }
                    if let Some((_, line)) = cpu.from {
                        add(20, Act::Find { v, line });
                    }
                    for line in 0..lines {
                        add(2, Act::Find { v, line });
                        add(1 + 5 * (first - once), Act::Check { v, line });
                        add(9 * once, Act::Allow { v, line });
                    }
                }
                // What comes between a retirement and its order, and between a removal and its vCPU's next step, is what two of the tests are about.
                Doing::Removing(..) if focus == Some(reads::Focus::TagInside) => add(4, Act::Step { v }),
                _ => add(12, Act::Step { v }),
            }
        }
        for n in [5, 16] {
            add(blocks, Act::Fill { n });
        }
        for n in [1, 9] {
            // Where `Slice` is to do it, this leaves it nothing.
            add(if focus.is_some_and(reads::Focus::retires) { 0 } else { blocks }, Act::Retire { n });
        }
        // The bugs of the two tests without a focus are about other steps, and more kinds of them only make the bugs rarer.
        if focus.is_some() || m.bug.is_none() {
            c.extend(reads::choices(m, lines, focus));
        }
        c
    }
}

/// Threads of the grace model: the vCPUs, and one that isn't a vCPU's.
const THREADS: usize = CPUS + 1;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum GraceAct {
    Enter {
        v: usize,
    },
    /// vCPU `v` looks at its request word, and takes the bit if it was poked.
    Look {
        v: usize,
    },
    /// It says so, or polls for a reason of its own, and leaves if it is told to.
    Point {
        v: usize,
    },
    Leave {
        v: usize,
    },
    /// Thread `t` begins to wait for the others.
    Wait {
        t: usize,
    },
    /// It begins an exclusive step.
    Claim {
        t: usize,
    },
    /// Its wait or exclusive step goes on, if it can. `patient`: vCPUs that the last step kept out go first.
    Step {
        t: usize,
        patient: bool,
    },
    Release {
        t: usize,
    },
    /// The vCPUs do nothing but answer their pokes, and everyone's steps go on until nothing is waited for.
    Quiet,
}

enum Thread {
    Idle,
    /// And whether it took its request bit, and hasn't said `point` since.
    Inside(Inside<'static>, bool),
    /// And the vCPUs that were inside when it began, and haven't polled or left since.
    Waiting(Waiting<'static>, Vec<usize>),
    Claiming(Claim<'static>),
    Alone(#[expect(dead_code, reason = "held for its drop, which ends the step")] Exclusive<'static>),
}

pub struct GraceRig {
    grace: &'static Grace,
    threads: Vec<Thread>,
    /// The vCPUs' request words.
    poked: [bool; CPUS],
    unasked: bool,
}

impl GraceRig {
    fn cpu(t: usize) -> Option<usize> {
        (t < CPUS).then_some(t)
    }

    /// vCPU `v` polled or left.
    fn seen(&mut self, v: usize) {
        for t in &mut self.threads {
            if let Thread::Waiting(_, left) = t {
                left.retain(|&l| l != v);
            }
        }
    }

    fn alone(&self) -> Outcome {
        let inside = self.threads.iter().position(|t| matches!(t, Thread::Inside(..)));
        let alone: Vec<usize> = (0..THREADS).filter(|&t| matches!(self.threads[t], Thread::Alone(_))).collect();
        match (inside, &alone[..]) {
            (Some(v), [t, ..]) => Err(fail("alone", format!("vCPU {v} is inside during thread {t}'s exclusive step"))),
            (_, [_, _, ..]) => Err(fail("alone", format!("threads {alone:?} have an exclusive step at once"))),
            _ => Ok(()),
        }
    }

    fn step(&mut self, t: usize, patient: bool) -> Outcome {
        self.threads[t] = match std::mem::replace(&mut self.threads[t], Thread::Idle) {
            Thread::Waiting(mut w, left) => {
                let done = w.done();
                if done != left.is_empty() {
                    return Err(fail("grace", format!("thread {t}'s wait: over is {done}, with {left:?} not seen outside")));
                }
                if done { Thread::Idle } else { Thread::Waiting(w, left) }
            }
            Thread::Claiming(mut c) => {
                if c.try_take(patient) {
                    c.left().iter().for_each(|&v| self.poked[v] = true);
                }
                c.try_finish().map_or_else(Thread::Claiming, Thread::Alone)
            }
            other => other,
        };
        self.alone()
    }

    fn act(&mut self, action: GraceAct) -> Outcome {
        match action {
            GraceAct::Enter { v } if matches!(self.threads[v], Thread::Idle) => {
                let entered = if self.unasked { Some(self.grace.enter_unasked(v)) } else { self.grace.enter(v) };
                let stopped = self.threads.iter().any(|t| matches!(t, Thread::Alone(_)));
                match entered {
                    Some(inside) => self.threads[v] = Thread::Inside(inside, false),
                    None if !stopped && !self.threads.iter().any(|t| matches!(t, Thread::Claiming(_))) => {
                        return Err(fail("stuck", format!("vCPU {v} is kept out, and nobody wants to be alone")));
                    }
                    None => {}
                }
                self.alone()
            }
            GraceAct::Look { v } => {
                if let Thread::Inside(_, taken) = &mut self.threads[v] {
                    *taken |= std::mem::take(&mut self.poked[v]);
                }
                Ok(())
            }
            GraceAct::Point { v } => {
                let Thread::Inside(i, taken) = &mut self.threads[v] else { return Ok(()) };
                *taken = false;
                let answer = i.point();
                self.seen(v);
                if answer == Polled::GoOn {
                    return Ok(());
                }
                if !self.threads.iter().any(|t| matches!(t, Thread::Claiming(_))) {
                    return Err(fail("stuck", format!("vCPU {v} is told to leave, and nobody wants to be alone")));
                }
                self.threads[v] = Thread::Idle;
                Ok(())
            }
            GraceAct::Leave { v } => {
                if matches!(self.threads[v], Thread::Inside(..)) {
                    self.threads[v] = Thread::Idle;
                    self.seen(v);
                }
                Ok(())
            }
            GraceAct::Wait { t } if matches!(self.threads[t], Thread::Idle) => {
                let inside = (0..CPUS).filter(|&v| matches!(self.threads[v], Thread::Inside(..))).collect();
                let waiting = self.grace.start(Self::cpu(t));
                waiting.left().for_each(|v| self.poked[v] = true);
                self.threads[t] = Thread::Waiting(waiting, inside);
                Ok(())
            }
            GraceAct::Claim { t } if matches!(self.threads[t], Thread::Idle) => {
                self.threads[t] = Thread::Claiming(self.grace.start_claim(Self::cpu(t)));
                Ok(())
            }
            GraceAct::Step { t, patient } => self.step(t, patient),
            GraceAct::Release { t } => {
                if matches!(self.threads[t], Thread::Alone(_)) {
                    self.threads[t] = Thread::Idle;
                }
                Ok(())
            }
            GraceAct::Quiet => self.quiet(),
            _ => Ok(()),
        }
    }

    fn quiet(&mut self) -> Outcome {
        // In each round an exclusive step ends, or pokes who is inside for the next round. Everything else is over after two.
        for _ in 0..2 * THREADS + 2 {
            for v in 0..CPUS {
                self.act(GraceAct::Look { v })?;
                if matches!(self.threads[v], Thread::Inside(_, true)) {
                    self.act(GraceAct::Point { v })?;
                }
            }
            for t in 0..THREADS {
                self.step(t, false)?;
                self.act(GraceAct::Release { t })?;
            }
        }
        match self.threads.iter().position(|t| !matches!(t, Thread::Idle | Thread::Inside(..))) {
            Some(t) => Err(fail("stuck", format!("thread {t} still waits, and every vCPU has answered its pokes"))),
            None => Ok(()),
        }
    }
}

pub struct GraceHost;

impl Host for GraceHost {
    type App = GraceRig;
    type Action = GraceAct;
    type Reply = Value;
    type Snap = Value;

    fn open(&self, ctx: &HostCtx) -> Result<GraceRig, Failure> {
        let threads = (0..THREADS).map(|_| Thread::Idle).collect();
        Ok(GraceRig { grace: grace(CPUS), threads, poked: [false; CPUS], unasked: ctx.bug.as_deref() == Some(UNASKED) })
    }

    fn act(&self, rig: &mut GraceRig, action: GraceAct, _ctx: &HostCtx) -> Result<Value, Failure> {
        rig.act(action)?;
        Ok(Value::Null)
    }

    fn observe(&self, rig: &GraceRig, _ctx: &HostCtx) -> Option<Value> {
        let doing = |t: &Thread| match t {
            Thread::Idle => "outside".to_string(),
            Thread::Inside(_, false) => "inside".to_string(),
            Thread::Inside(_, true) => "inside, and took its request bit".to_string(),
            Thread::Waiting(_, left) => format!("waiting for {left:?}"),
            Thread::Claiming(_) => "claiming".to_string(),
            Thread::Alone(_) => "alone".to_string(),
        };
        Some(json!(rig.threads.iter().map(doing).collect::<Vec<_>>()))
    }
}

pub struct GraceTest;

impl Test for GraceTest {
    type State = ();
    type Action = GraceAct;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "x86-grace".into(),
            description: Some("emu_x86cache::Grace: vCPUs in translated code against waits and exclusive steps".into()),
            max_steps: Some(40),
            bug: Some(UNASKED.into()),
            hosts: vec!["grace".into()],
            ..TestInfo::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("grace", GraceHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<GraceAct>> {
        let mut c = vec![Choice::exact(GraceAct::Quiet).weight(2)];
        for v in 0..CPUS {
            c.push(Choice::exact(GraceAct::Enter { v }).weight(6));
            c.push(Choice::exact(GraceAct::Look { v }).weight(3));
            c.push(Choice::exact(GraceAct::Point { v }).weight(3));
            c.push(Choice::exact(GraceAct::Leave { v }).weight(3));
        }
        for t in 0..THREADS {
            c.push(Choice::exact(GraceAct::Wait { t }).weight(2));
            c.push(Choice::exact(GraceAct::Claim { t }).weight(2));
            c.push(Choice::exact(GraceAct::Release { t }).weight(2));
            c.push(Choice::exact(GraceAct::Step { t, patient: true }).weight(2));
            c.push(Choice::exact(GraceAct::Step { t, patient: false }).weight(4));
        }
        c
    }

    fn act(&self, w: &mut World<'_, ()>, action: GraceAct) -> Result<(), Failure> {
        w.send("grace", action);
        Ok(())
    }

    fn reply(&self, _w: &mut World<'_, ()>, _sent: &Sent, _reply: Value) -> Result<(), Failure> {
        Ok(())
    }
}
