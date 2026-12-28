//! `x86-blocks`, `x86-first-translation`, `x86-beside-code`, `x86-copies` and `x86-grace`: the bookkeeping of simee's own x86-64 CPU
//! translator (`emu_x86cache::{Cache, Grace}`, `crates/emu-x86cache/src/`; #4837, #4838).
//!
//! The first four run three vCPUs over the real cache, each a step at a time: look a block
//! up, follow its exit, link it, translate, store to code through the slow path or through a write tag, poll,
//! evict. An answer to a request is three steps, so that others get between them: the vCPU takes the bits and does what they
//! ask, says `Inside::point`, and looks at the word again. The code's memory is a fake that knows where each block is and where its exit leads. A line of
//! guest code is a number that counts its stores, and a block carries the number it was translated from.
//! The first has more links, stores and evictions, the second more translations and tags, the third more single stores that are let
//! through beside code (`Cache::allow_store`) while their line is translated, and the last copies and retired blocks.
//!
//! In `x86-copies` each line is mapped at two virtual addresses, and a line at one of them is a place. A vCPU that is inside can have the
//! block of one copied to the other (`Cache::copy`). It is a model of its own because with twice the places to choose from, the first
//! found its planted bug three times less often. What the model knows of a block it reads out of the block's bytes: the line and store it was
//! made from, its address, its page's number and where its exit leads. A copy has them only as the cache copied and changed them.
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
//! exclusive step. `copy-after-removal` looks up the block to copy in one action and copies it at the vCPU's next: a store or `retire` may
//! have come between. `over-too-early` says that a single store is over before it has landed.
//!
//! Invariants: `freed`: no vCPU arrives where there is no block, none is in a block whose bytes are written, and nothing
//! is patched there; `stale`: once a store to code has waited for grace, no vCPU enters a block from before it,
//! and the vCPU that stored doesn't as soon as its store returns; `unseen`: no store through a tag, or let through once, hits a line
//! that has a block, or had its bytes read for one that is published or copied, and every block that is found is from the last store, its
//! line watched; `own`: a block has its own address and page number, leads nowhere but to its stub when it is new, and is linked
//! to the next block at its own address and to no other; `alone`: nobody is inside during an exclusive
//! step; `twice`: vCPUs that found the cache full at the same time evict one region between them; `grace`: a wait is over
//! exactly when all that were inside have polled or left; `stuck`: when vCPUs answer their pokes, and do no more than that,
//! every wait and every exclusive step ends, and none is told to leave for nothing.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

pub mod reads;

use emu_x86cache::{
    Block, BlockId, Cache, Claim, Copied, Evictions, Exclusive, Grace, Host as Code, Inside, Link, Linked, NewCode, PageId, Patch, Polled,
    Refused, Settling, Sibling, Source, Waiting,
};
use emu_x86cpu::CodeMode;
use emu_x86gen::{Exit, ExitKind, Key, Moves, Spot, Unit, What};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World};

const LATE_PATCH: &str = "patch-after-unlock";
const TRUST: &str = "watched-means-settled";
const UNASKED: &str = "enter-unasked";
const EARLY: &str = "over-too-early";
const LATE_COPY: &str = "copy-after-removal";
const CPUS: usize = 3;
/// Lines of guest code, two in each of two pages. The block of each jumps to the next.
const LINES: usize = 4;
/// Each line at each of its two addresses: first all at the one, then all at the other.
const PLACES: usize = 2 * LINES;
const CACHE: u32 = 1 << 16;
const REGION: u32 = CACHE / 16;
/// A block's length, and where its displacement and its stub are.
const LEN: u32 = 64;
const EXIT: u32 = 8;
const STUB: u32 = 60;
/// Where it has its address, the store it was translated from, its line plus 1, and 0 minus its page's number.
const PC: usize = 16;
const STORE: usize = 24;
const LINE: usize = 32;
const NUMBER: usize = 33;
/// The highest page number that has a field of one byte.
const SHORT: u32 = 128;

fn fail(name: &str, msg: impl Into<String>) -> Failure {
    Failure::assert(name, msg.into())
}

/// It is never freed: what waits for it is kept beside it, and a run makes one or two.
fn grace() -> &'static Grace {
    Box::leak(Box::new(Grace::new(CPUS)))
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Act {
    /// vCPU `v` enters translated code, if it is outside, and looks at its request word.
    Enter {
        v: usize,
    },
    /// It looks for the block of `place`, in its jump cache first, and links the exit it came from.
    Find {
        v: usize,
        place: usize,
    },
    /// It has the block of the line's other address copied to `place`, and goes there.
    Copy {
        v: usize,
        place: usize,
    },
    /// The first half of that: it reads the other block's code. Its next action begins with the second, under the lock.
    Look {
        v: usize,
        place: usize,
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
    /// It begins to translate `place`.
    Translate {
        v: usize,
        place: usize,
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
    /// The same, and right before or right after the bytes change vCPU `w` takes a step, or if it is inside has the line's block copied.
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
    /// It begins an exclusive step, to evict.
    Evict {
        v: usize,
    },
    /// Blocks as long as a region fill up to `n` of them.
    Fill {
        n: u32,
    },
    /// Blocks of half a region fill up all but the end of the newest, so that the oldest is the next to go and there is room.
    Crowd,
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
}

fn key(place: usize) -> Key {
    let (line, address) = ((place % LINES) as u64, (place / LINES) as u64);
    let page = 1 + line / 2;
    let pc = 0x7f00_0000_0000 + address * 0x12_3456_7000 + page * 4096 + line % 2 * 64;
    Key { pc, frame: page * 4096, mode: CodeMode(0x4e) }
}

/// Whether a block of `key` is from `line`, at either address.
fn is_from(key: &Key, line: usize) -> bool {
    (line..PLACES).step_by(LINES).any(|place| *key == self::key(place))
}

/// The next line's place, at the same address.
fn next(place: usize) -> usize {
    place / LINES * LINES + (place + 1) % LINES
}

fn previous(place: usize) -> usize {
    place / LINES * LINES + (place + LINES - 1) % LINES
}

/// What the generator would make of the line as it was after store `value`.
fn unit(place: usize, value: u64, page: Option<PageId>) -> (Unit, Moves) {
    let page = page.map_or(0, |p| p.0);
    let mut code = vec![0; LEN as usize];
    code[EXIT as usize] = (STUB - EXIT - 4) as u8;
    code[PC..PC + 8].copy_from_slice(&key(place).pc.to_le_bytes());
    code[STORE..STORE + 8].copy_from_slice(&value.to_le_bytes());
    code[LINE] = 1 + (place % LINES) as u8;
    code[NUMBER] = page.wrapping_neg() as u8;
    let kind = if place.is_multiple_of(2) { ExitKind::SamePage } else { ExitKind::OtherPage };
    let exits = vec![Exit { at: EXIT, kind, target: key(next(place)).pc }];
    let spots = vec![Spot { at: PC as u32, what: What::Address }, Spot { at: NUMBER as u32, what: What::ShortNumber }];
    let moves = Moves { spots, pinned: page > SHORT };
    (Unit { code, source_len: 64, exits, points: reads::points(place % LINES), outer: Some(4) }, moves)
}

/// The bytes of a block.
#[derive(Clone, Debug)]
struct Image(Vec<u8>);

/// What they say.
#[derive(Clone, Copy, Debug)]
struct Says {
    line: usize,
    /// The store it was translated from.
    value: u64,
    pc: u64,
    number: u8,
}

impl Image {
    fn len(&self) -> u32 {
        self.0.len() as u32
    }

    /// `None` for a block that only fills a region.
    fn says(&self) -> Option<Says> {
        let word = |at: usize| u64::from_le_bytes(self.0[at..at + 8].try_into().expect("8 bytes"));
        let line = usize::from(self.0[LINE]).checked_sub(1)?;
        Some(Says { line, value: word(STORE), pc: word(PC), number: self.0[NUMBER] })
    }

    /// Where its exit leads, if it is at `entry`.
    fn goes(&self, entry: u32) -> u32 {
        let field = self.0[EXIT as usize..][..4].try_into().expect("4 bytes");
        (entry + EXIT + 4).wrapping_add_signed(i32::from_le_bytes(field))
    }

    fn point_to(&mut self, entry: u32, to: u32) {
        let field = to.wrapping_sub(entry + EXIT + 4).to_le_bytes();
        self.0[EXIT as usize..][..4].copy_from_slice(&field);
    }
}

impl Says {
    /// `None` when its address isn't one of its line's.
    fn place(&self) -> Option<usize> {
        [self.line, self.line + LINES].into_iter().find(|&p| p < PLACES && key(p).pc == self.pc)
    }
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
    /// Where the last new block ends.
    end: Slot<u32>,
    /// The entry of the block each vCPU is in.
    at: [Slot<Option<u32>>; CPUS],
    tags: [[Slot<bool>; 2]; CPUS],
    forget: [Slot<bool>; CPUS],
    poked: [Slot<bool>; CPUS],
    /// With the planted bug, a link's patch waits here.
    keep: Slot<bool>,
    kept: Slot<Option<Patch>>,
    /// The invariant, and what happened.
    breach: Slot<Option<(&'static str, String)>>,
    /// Which block is where, to compare the cache's answers with.
    truth: reads::Truth,
}

impl Memory {
    fn breach(&self, name: &'static str, msg: String) {
        self.breach.borrow().get_or_insert((name, msg));
    }

    /// Whether every region has code, and the newest is half full: then `retire` takes blocks of the oldest.
    fn is_crowded(&self) -> bool {
        let mut regions: Vec<u32> = self.images.borrow().keys().map(|e| e / REGION).collect();
        regions.dedup();
        regions.len() as u32 == CACHE / REGION && (self.end.get() - 1) % REGION + 1 >= REGION / 2
    }

    fn store(&self, p: Patch) {
        let mut images = self.images.borrow();
        let to = images.get(&(p.to / 16 * 16)).and_then(Image::says);
        match images.range_mut(..=p.at).next_back() {
            Some((&entry, image)) if p.at == entry + EXIT => {
                let next = image.says().and_then(|s| s.place()).map(|p| key(next(p)).pc);
                if p.to != entry + STUB && to.is_some_and(|t| Some(t.pc) != next) {
                    self.breach("own", format!("the exit of {entry:#x} should go to {next:x?}, and is linked to {to:x?}"));
                }
                image.point_to(entry, p.to);
            }
            _ => self.breach("freed", format!("a patch at {:#x}, where no block's exit is", p.at)),
        }
    }
}

impl Code for Memory {
    fn write(&self, NewCode { id, at, code, .. }: NewCode<'_>) {
        let len = code.len() as u32;
        self.truth.look(true);
        self.truth.written(id, at, len);
        let mut images = self.images.borrow();
        let over: Vec<u32> = images.iter().filter(|(e, i)| **e < at + len && at < **e + i.len()).map(|(e, _)| *e).collect();
        for e in over {
            images.remove(&e);
            self.breach("freed", format!("new code at {at:#x} over the block at {e:#x}, which wasn't evicted"));
        }
        if let Some(v) = self.at.iter().position(|a| a.get().is_some_and(|a| a >= at && a < at + len)) {
            self.breach("freed", format!("vCPU {v} is where new code is written, at {at:#x}"));
        }
        let image = Image(code.to_vec());
        if let Some(says) = image.says() {
            if says.place().is_none() {
                self.breach("own", format!("the new block at {at:#x} has an address that its line isn't at: {says:x?}"));
            }
            if image.goes(at) != at + STUB {
                self.breach("own", format!("the new block at {at:#x} leads to {:#x}, and nobody linked it", image.goes(at)));
            }
        }
        images.insert(at, image);
        self.end.set(at + len);
    }

    fn read(&self, at: u32, into: &mut [u8]) {
        self.truth.look(true);
        match self.images.borrow().get(&at) {
            Some(image) if image.0.len() == into.len() => into.copy_from_slice(&image.0),
            _ => self.breach("freed", format!("{} bytes are read at {at:#x}, where there is no such block", into.len())),
        }
    }

    fn patch(&self, p: Patch) {
        self.truth.look(false);
        if self.keep.get() { self.kept.set(Some(p)) } else { self.store(p) }
    }

    fn serialize(&self) {}

    fn forget(&self, cpu: usize) {
        // Nothing is removed between the first vCPU's order and the last one's.
        if cpu == 0 {
            self.truth.look(true);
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
    /// The bytes were read.
    Generated(usize, Option<PageId>, Source, u64),
    /// Its store to these lines waits for the others to leave the removed blocks.
    Removing(Waiting<'static>, usize, u64),
    /// To evict. With the evictions there had been when it was refused a place, and the model's count of them then.
    Claiming(Claim<'static>, Option<(Evictions, u32)>),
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
    jumps: [Option<u32>; PLACES],
    /// The number of its own last store to each line.
    own: [u64; LINES],
    /// The block whose exit it took last, and the place it wants to go to.
    from: Option<(BlockId, usize)>,
    /// A store that has passed its check.
    landing: Option<usize>,
    /// A patch it hasn't stored yet (planted).
    late: Option<Patch>,
    /// [`Cache::removals`] before it last looked up a block that it then went to.
    removals: u64,
    kept: Option<reads::Kept>,
    /// A place, and the block it will copy there.
    found: Option<(usize, Sibling)>,
}

pub struct Machine {
    cache: Arc<Cache>,
    grace: &'static Grace,
    memory: Arc<Memory>,
    cpus: Vec<Vcpu>,
    ram: [u64; LINES],
    /// The last store to each line whose removal has waited for grace.
    settled: [u64; LINES],
    /// By line, the removed blocks that vCPUs were in when a store to the line began, and that they had been told to forget before. They may
    /// go on to their next poll, and nobody waits for them again.
    excused: [[Option<u32>; CPUS]; LINES],
    filled: u64,
    evictions: u32,
    bug: Option<String>,
    /// Whose removed blocks are still alive in the index (planted).
    burier: Option<usize>,
    /// The line that an exit was linked to last, until somebody stores to it.
    linked: Option<usize>,
}

type Outcome = Result<(), Failure>;

impl Machine {
    /// With `warm`, every line has its block.
    fn new(bug: Option<String>, warm: bool) -> Result<Machine, Failure> {
        let vcpu = |_| Vcpu {
            doing: Doing::Outside,
            answer: Answer::Done,
            jump: None,
            jumps: [None; PLACES],
            own: [0; LINES],
            from: None,
            landing: None,
            late: None,
            removals: 0,
            kept: None,
            found: None,
        };
        let mut m = Machine {
            cache: Arc::new(Cache::new(CACHE, 1024, CPUS).expect("64 KiB")),
            grace: grace(),
            memory: Arc::default(),
            cpus: (0..CPUS).map(vcpu).collect(),
            ram: [1; LINES],
            settled: [0; LINES],
            excused: [[None; CPUS]; LINES],
            filled: 0,
            evictions: 0,
            bug,
            burier: None,
            linked: None,
        };
        m.memory.truth.start(&m.cache, m.bug.is_some());
        m.bury();
        for place in 0..if warm { LINES } else { 0 } {
            m.act(Act::Translate { v: 0, place })?;
            m.step(0)?;
            m.step(0)?;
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
            self.cpus[v].jumps = [None; PLACES];
        }
        self.cpus[v].answer = if asked || forget { Answer::Taken } else { Answer::Done };
        self.cpus[v].answer == Answer::Done
    }

    /// The jump cache first, as translated code does, and the exit it came from is linked.
    fn jump(&mut self, v: usize, inside: &Inside<'_>, place: usize) -> Outcome {
        let removals = self.cache.removals();
        let found = self.find(inside, place)?;
        if let Some(block) = found {
            self.ask_page(v, inside, block)?;
        }
        if self.cpus[v].jumps[place].is_none() {
            self.cpus[v].removals = removals;
        }
        if let Some(entry) = self.cpus[v].jumps[place].or(found.map(|f| f.entry)) {
            self.cpus[v].jumps[place] = Some(entry);
            self.arrive(v, place, entry)?;
        }
        self.link(v, inside, place, found)
    }

    /// The vCPU may have come from the line's other address: then the cache has to refuse.
    fn link(&mut self, v: usize, inside: &Inside<'_>, place: usize, found: Option<Block>) -> Outcome {
        let (Some((from, target)), Some(to)) = (self.cpus[v].from.take(), found) else { return Ok(()) };
        if target % LINES != place % LINES {
            return Ok(());
        }
        let good = target == place && self.find(inside, previous(target))?.is_some_and(|b| b.id == from);
        self.memory.keep.set(self.planted(LATE_PATCH));
        let link = Link { from, exit: 0, to: to.id };
        let linked = match self.cache.link(link, &*self.memory) {
            Linked::Done => true,
            Linked::Never => false,
            Linked::Later => self.cache.link_all(&[link], &*self.memory) == 1,
        };
        if linked {
            self.linked = Some(place % LINES);
        }
        self.memory.keep.set(false);
        self.cpus[v].late = self.memory.kept.take();
        // That bug has the cache take a dead block for a living one here too, and it is to be found by what the vCPUs run.
        if linked != good && !self.planted(reads::LATE_DEATH) {
            let msg = format!("an exit to {:x?} is offered the block of {:x?}: linked is {linked}", key(target), key(place));
            return Err(fail("own", msg));
        }
        Ok(())
    }

    fn arrive(&mut self, v: usize, place: usize, entry: u32) -> Outcome {
        let line = place % LINES;
        let Some(says) = self.memory.images.borrow().get(&entry).and_then(Image::says) else {
            return Err(fail("freed", format!("vCPU {v} goes to {entry:#x} for line {line}, where there is no block of code")));
        };
        if says.line != line {
            return Err(fail("freed", format!("vCPU {v} goes to {entry:#x} for line {line}, where line {}'s block is", says.line)));
        }
        if says.pc != key(place).pc {
            return Err(fail(
                "own",
                format!("vCPU {v} goes to {entry:#x} for {:x?}, where the block has address {:#x}", key(place), says.pc),
            ));
        }
        let floor = self.settled[line].max(self.cpus[v].own[line]);
        if says.value < floor {
            let msg = format!("vCPU {v} enters a block of line {line} from store {}, after store {floor}", says.value);
            return Err(fail("stale", msg));
        }
        self.memory.at[v].set(Some(entry));
        self.keep_place(v, entry);
        Ok(())
    }

    /// The living block of `place`, asked by who is inside.
    fn find(&self, inside: &Inside<'_>, place: usize) -> Result<Option<Block>, Failure> {
        self.cache.find(inside, &key(place)).map(|b| self.living(place, b)).transpose()
    }

    /// `block`, which the cache says is `place`'s: made of the line as it is now, and the next store will be seen.
    fn living(&self, place: usize, block: Block) -> Result<Block, Failure> {
        let (line, key) = (place % LINES, key(place));
        let Some(says) = self.memory.images.borrow().get(&block.entry).and_then(Image::says) else {
            return Err(fail("freed", format!("the block of {key:x?} is said to be at {:#x}, where there is none", block.entry)));
        };
        if (says.line, says.pc) != (line, key.pc) {
            return Err(fail("own", format!("the block of {key:x?} says {says:x?}")));
        }
        if says.value != self.ram[line] {
            let msg = format!("the block of {key:x?} is from store {}, and store {} has landed", says.value, self.ram[line]);
            return Err(fail("unseen", msg));
        }
        if self.cache.watched(key.frame) >> (line % 2) & 1 == 0 {
            return Err(fail("unseen", format!("nobody watches line {line}, and {key:x?} has a block")));
        }
        let number = self.cache.page(&key).map_or(0, |p| p.0);
        if says.number != number.wrapping_neg() as u8 {
            return Err(fail("own", format!("the page of {key:x?} has number {number}, and its block says {says:x?}")));
        }
        Ok(block)
    }

    /// What the cache made of a wish for a copy at `place`.
    fn copied(&self, place: usize, did: Copied) -> Result<Option<Block>, Failure> {
        match did {
            Copied::Block(b) => {
                self.memory.truth.numbered(b.entry, self.cache.page(&key(place)));
                self.living(place, b).map(Some)
            }
            Copied::Nothing => Ok(None),
            Copied::Unfit if self.cache.page(&key(place)).is_none_or(|p| p.0 > SHORT) => Ok(None),
            Copied::Unfit => Err(fail("model", "the cache can't copy a good unit")),
        }
    }

    /// The vCPU copies what it read in its last action. With the planted bug, whether it still lives or not.
    fn copy_late(&mut self, v: usize) -> Outcome {
        if let Some((place, sibling)) = self.cpus[v].found.take()
            && let Doing::Inside(inside) = &self.cpus[v].doing
        {
            self.memory.truth.publishing(key(place), None, reads::points(place % LINES));
            let did = self.cache.copy_of(inside, sibling, &key(place), &*self.memory, !self.planted(LATE_COPY));
            self.copied(place, did)?;
        }
        Ok(())
    }

    fn act(&mut self, action: Act) -> Outcome {
        let v = match action {
            Act::Fill { n } => return self.fill(n),
            Act::Crowd => return self.crowd(),
            Act::Retire { n } => {
                self.cache.retire(n, &*self.memory);
                self.removed_by(None);
                return Ok(());
            }
            Act::Enter { v }
            | Act::Find { v, .. }
            | Act::Copy { v, .. }
            | Act::Look { v, .. }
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
            | Act::Ask { v } => v,
        };
        self.begins(v);
        if let Some(p) = self.cpus[v].late.take() {
            self.memory.store(p);
        }
        self.copy_late(v)?;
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
            Act::Translate { place, .. } if outside => {
                let page = self.cache.page(&key(place));
                let watched_before = self.cache.watched(key(place).frame) != 0;
                let watched = self.cache.watch(key(place).frame, 1 << (place % 2));
                self.cpus[v].doing = if watched_before && self.planted(TRUST) {
                    Doing::Generated(place, page, watched.trust(), self.ram[place % LINES])
                } else {
                    let settling = watched.clear(&self.cache, self.grace, Some(v), &*self.memory);
                    settling.left().for_each(|c| self.memory.poke(c));
                    Doing::Settling(place, page, settling)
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
                self.cpus[v].doing = Doing::Claiming(self.grace.start_claim(Some(v)), None);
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
                    if self.find(&inside, line)?.is_some() || self.find(&inside, line + LINES)?.is_some() {
                        return Err(fail("unseen", format!("vCPU {v} stores to line {line} without a word, and the line has a block")));
                    }
                }
            }
            _ if landing.is_some() => {}
            Act::Point { .. } if answer == Answer::Taken => {
                self.cache.store_is_over(&inside);
                match inside.point() {
                    Polled::GoOn => self.cpus[v].answer = Answer::Pointed,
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
                    && let Some(place) = self.cpus[v].jump.take()
                {
                    self.jump(v, &inside, place)?;
                }
            }
            _ if answer != Answer::Done => {}
            Act::Leave { .. } => {
                self.memory.at[v].set(None);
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
            Act::Find { place, .. } => {
                // An indirect jump polls before it looks in the jump cache.
                if self.look(v) {
                    self.jump(v, &inside, place)?;
                } else {
                    self.memory.at[v].set(None);
                    self.cpus[v].jump = Some(place);
                }
            }
            Act::Look { place, .. } => {
                self.cpus[v].found = self.cache.sibling(&inside, &key(place), &*self.memory).map(|s| (place, s));
            }
            Act::Copy { place, .. } => {
                let removals = self.cache.removals();
                self.memory.truth.publishing(key(place), None, reads::points(place % LINES));
                let did = self.cache.copy(&inside, &key(place), &*self.memory);
                let block = self.copied(place, did)?;
                if let Some(b) = block {
                    self.ask_page(v, &inside, b)?;
                    self.cpus[v].removals = removals;
                    self.cpus[v].jumps[place] = Some(b.entry);
                    self.arrive(v, place, b.entry)?;
                }
                self.link(v, &inside, place, block)?;
            }
            Act::Follow { .. } => {
                if let Some(at) = self.memory.at[v].get() {
                    let image = self.memory.images.borrow().get(&at).cloned();
                    let Some((goes, place)) = image.and_then(|i| Some((i.goes(at), i.says()?.place()?))) else {
                        return Err(fail("freed", format!("vCPU {v} is at {at:#x}, where there is no block of code")));
                    };
                    if goes == at + STUB {
                        self.find(&inside, place)?;
                        self.cpus[v].from = self.left_through(v, &inside, at)?.map(|id| (id, next(place)));
                        self.memory.at[v].set(None);
                    } else {
                        // Another page's block is entered one word in.
                        self.arrive(v, next(place), goes / 16 * 16)?;
                    }
                }
            }
            Act::Write { .. } | Act::Walk { .. } | Act::Ask { .. } => {
                if let Some(inside) = self.ask(v, inside, &action)? {
                    self.cpus[v].doing = Doing::Inside(inside);
                }
                return Ok(());
            }
            _ => {}
        }
        self.cpus[v].doing = Doing::Inside(inside);
        Ok(())
    }

    fn step(&mut self, v: usize) -> Outcome {
        self.cpus[v].doing = match std::mem::replace(&mut self.cpus[v].doing, Doing::Outside) {
            Doing::Settling(place, page, s) => match s.done(&self.cache) {
                Ok(source) => Doing::Generated(place, page, source, self.ram[place % LINES]),
                Err(s) => Doing::Settling(place, page, s),
            },
            Doing::Generated(place, page, source, value) => {
                let (line, (unit, moves)) = (place % LINES, unit(place, value, page));
                self.memory.truth.publishing(key(place), page, reads::points(line));
                match self.cache.publish(&source, &key(place), page, &unit, Some(&moves), &*self.memory) {
                    Ok(_) if value != self.ram[line] => {
                        let msg = format!("line {line} was read at store {value} and published after store {}", self.ram[line]);
                        return Err(fail("unseen", msg));
                    }
                    Ok(_) | Err(Refused::Changed) => Doing::Outside,
                    Err(Refused::Full(seen)) => Doing::Claiming(self.grace.start_claim(Some(v)), Some((seen, self.evictions))),
                    Err(Refused::Broken) => return Err(fail("model", "the cache refused a good unit")),
                }
            }
            Doing::Removing(mut w, line, value) => {
                if w.done() {
                    self.settle(line, value)?;
                    Doing::Outside
                } else {
                    Doing::Removing(w, line, value)
                }
            }
            Doing::Claiming(mut claim, full) => {
                if claim.try_take(false) {
                    claim.left().iter().for_each(|&c| self.memory.poke(c));
                }
                match claim.try_finish() {
                    Ok(stopped) => {
                        self.evict(&stopped, full)?;
                        Doing::Outside
                    }
                    Err(claim) => Doing::Claiming(claim, full),
                }
            }
            other => other,
        };
        Ok(())
    }

    fn evict(&mut self, stopped: &Exclusive<'_>, full: Option<(Evictions, u32)>) -> Outcome {
        if let Some(v) = self.cpus.iter().position(|c| matches!(c.doing, Doing::Inside(_))) {
            return Err(fail("alone", format!("vCPU {v} is inside during an exclusive step")));
        }
        let (seen, then) = full.unwrap_or_else(|| (self.cache.evictions(), self.evictions));
        self.bury();
        let removed = self.cache.evict(stopped, seen, &*self.memory);
        self.removed_by(None);
        match (then == self.evictions, removed.gone().is_empty()) {
            (false, false) => return Err(fail("twice", "a region is evicted for want of room, after another one was")),
            (true, true) => return Err(fail("twice", "nothing is evicted, and nobody made room")),
            _ => self.evictions += u32::from(!removed.gone().is_empty()),
        }
        for gone in removed.gone() {
            self.memory.images.borrow().retain(|e, _| !gone.contains(e));
            self.memory.truth.evicted(gone);
        }
        Ok(())
    }

    /// What vCPU `w` does in the middle of another's store to `line`.
    fn between(&mut self, w: usize, line: usize) -> Outcome {
        self.copy_late(w)?;
        if !matches!(self.cpus[w].doing, Doing::Inside(_)) {
            return self.step(w);
        }
        self.run(w, Act::Copy { v: w, place: line })?;
        self.run(w, Act::Copy { v: w, place: line + LINES })
    }

    /// A store to `line` begins.
    fn excuse(&mut self, line: usize) {
        for v in 0..CPUS {
            let at = self.memory.at[v].get().filter(|&at| self.memory.forget[v].get() && !self.memory.truth.lives(at));
            self.excused[line][v] = at;
        }
    }

    /// The store that wrote `value` is over. Whoever made it counts on that nobody runs the old bytes from now on.
    fn settle(&mut self, line: usize, value: u64) -> Outcome {
        self.settled[line] = self.settled[line].max(value);
        let images = self.memory.images.borrow();
        for v in 0..CPUS {
            let Some(at) = self.memory.at[v].get().filter(|&at| self.excused[line][v] != Some(at)) else { continue };
            if let Some(says) = images.get(&at).and_then(Image::says)
                && says.line == line
                && says.value < value
            {
                let from = says.value;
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
            let before = across.filter(|a| a.1).map_or(Ok(()), |(w, _)| self.between(w, line));
            self.ram[line] += 1;
            self.linked = self.linked.filter(|&l| l != line);
            let after = across.filter(|a| !a.1).map_or(Ok(()), |(w, _)| self.between(w, line));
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
            if !self.filler(REGION)? {
                break;
            }
        }
        Ok(())
    }

    fn crowd(&mut self) -> Outcome {
        while !self.memory.is_crowded() && self.filler(REGION / 2)? {}
        Ok(())
    }

    /// A block of `len` bytes that no vCPU runs. False when there is no room for it.
    fn filler(&mut self, len: u32) -> Result<bool, Failure> {
        let k = Key { pc: 0x7e00_0000_0000 + self.filled * 64, frame: 0x3000 + self.filled / 64 * 4096, ..key(0) };
        let unit = Unit { code: vec![0; len as usize], source_len: 64, exits: Vec::new(), points: Vec::new(), outer: None };
        let settling = self.cache.watch(k.frame, !0).clear(&self.cache, self.grace, None, &*self.memory);
        let Ok(source) = settling.done(&self.cache) else { return Err(fail("model", "nobody has a tag for this page")) };
        self.memory.truth.publishing(k, None, Vec::new());
        match self.cache.publish(&source, &k, None, &unit, None, &*self.memory) {
            Ok(_) => self.filled += 1,
            Err(Refused::Full(_)) => return Ok(false),
            Err(e) => return Err(fail("model", format!("a block that fills a region: {e:?}"))),
        }
        Ok(true)
    }
}

pub struct MachineHost {
    warm: bool,
    /// Every region holds code from the start.
    full: bool,
}

impl Host for MachineHost {
    type App = Machine;
    type Action = Act;
    type Reply = Value;
    type Snap = Value;

    fn open(&self, ctx: &HostCtx) -> Result<Machine, Failure> {
        let mut m = Machine::new(ctx.bug.clone(), self.warm)?;
        if self.full {
            m.act(Act::Fill { n: 15 })?;
        }
        Ok(m)
    }

    fn act(&self, m: &mut Machine, action: Act, _ctx: &HostCtx) -> Result<Value, Failure> {
        m.act(action)?;
        match m.memory.breach.take() {
            Some((name, msg)) => Err(fail(name, msg)),
            None => m.look_on().map(|()| json!({ "stores": m.ram })),
        }
    }

    fn observe(&self, m: &Machine, _ctx: &HostCtx) -> Option<Value> {
        let doing = |c: &Vcpu| match &c.doing {
            Doing::Outside => "outside".to_string(),
            Doing::Inside(_) if c.answer == Answer::Taken => "inside, and took its request bits".to_string(),
            Doing::Inside(_) if c.answer == Answer::Pointed => "inside, and said point".to_string(),
            Doing::Inside(i) => format!("inside at {:x?}", m.memory.at[i.cpu()].get()),
            Doing::Settling(l, ..) => format!("settling for place {l}"),
            Doing::Generated(l, _, _, value) => format!("generated place {l} from store {value}"),
            Doing::Removing(_, l, value) => format!("waiting after store {value} to line {l}"),
            Doing::Claiming(..) => "claiming".to_string(),
        };
        let block = |(&e, i): (&u32, &Image)| i.says().map(|s| (e, s.place(), s.value, i.goes(e)));
        let blocks: Vec<_> = m.memory.images.borrow().iter().filter_map(block).collect();
        Some(json!({ "cpus": m.cpus.iter().map(doing).collect::<Vec<_>>(), "blocks": blocks, "ram": m.ram, "settled": m.settled }))
    }
}

/// What the vCPUs do most.
#[derive(Clone, Copy, PartialEq)]
pub enum Mix {
    /// `x86-blocks`.
    Links,
    /// `x86-first-translation`.
    First,
    /// `x86-beside-code`.
    Beside,
    /// `x86-copies`: the one that uses the second addresses.
    Copies,
}

impl Mix {
    /// Whether it is about the first translation of a page.
    fn is_first(self) -> bool {
        matches!(self, Mix::First | Mix::Beside)
    }
}

pub struct BlocksTest(pub Mix);

impl Test for BlocksTest {
    type State = ();
    type Action = Act;

    fn info(&self) -> TestInfo {
        let (id, what, bug) = match self.0 {
            Mix::Links => ("x86-blocks", "links against stores to code against evictions", LATE_PATCH),
            Mix::First => ("x86-first-translation", "a store against the first translation of its page", TRUST),
            Mix::Beside => ("x86-beside-code", "single stores beside code against its translation", EARLY),
            Mix::Copies => ("x86-copies", "copies to another address against stores and retired blocks", LATE_COPY),
        };
        TestInfo {
            id: id.into(),
            description: Some(format!("emu_x86cache::Cache: {what}")),
            max_steps: Some(if self.0.is_first() { 40 } else { 80 }),
            bug: Some(bug.into()),
            hosts: vec!["machine".into()],
            ..TestInfo::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("machine", MachineHost { warm: !self.0.is_first(), full: false })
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
        let first = u32::from(self.0.is_first());
        let once = u32::from(self.0 == Mix::Beside);
        let blocks = 1 - first;
        let copies = u32::from(self.0 == Mix::Copies);
        // One page is enough for the race, and is hit more often.
        let lines = if first == 1 { 2 } else { LINES };
        // Both races are short: a store to the line that was just linked to, and a translation from a page with a store on its way.
        let store = |line: usize| if m.linked == Some(line) { 1 + 11 * (blocks - copies) } else { 1 };
        let translate = |line: usize| if m.cpus.iter().any(|c| c.landing.is_some_and(|l| l / 2 == line / 2)) { 1 + 5 * first } else { 1 };
        let at = |line: usize| (line..PLACES).step_by(LINES).take(1 + copies as usize);
        let busy = |v: usize| match m.cpus[v].doing {
            Doing::Outside => false,
            Doing::Inside(_) => copies == 1,
            _ => true,
        };
        // Dead or alive: whether it may be copied is the cache's to know.
        let translated: Vec<usize> = m.memory.images.borrow().values().filter_map(|i| i.says().map(|s| s.line)).collect();
        for (v, cpu) in m.cpus.iter().enumerate() {
            match &cpu.doing {
                Doing::Outside => {
                    add(10, Act::Enter { v });
                    add(blocks, Act::Evict { v });
                    for page in 0..lines / 2 {
                        add(1 + 8 * (first - once) + copies, Act::Tag { v, page });
                    }
                    for line in 0..lines {
                        at(line).for_each(|place| add((3 - copies) * translate(line), Act::Translate { v, place }));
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
                    if let Some((_, place)) = cpu.from {
                        add(20, Act::Find { v, place });
                        add(2 * copies, Act::Copy { v, place });
                        add(2 * copies, Act::Look { v, place });
                    }
                    for line in 0..lines {
                        for place in at(line) {
                            add(2 - copies, Act::Find { v, place });
                            let there = if translated.contains(&line) { copies } else { 0 };
                            add(there, Act::Copy { v, place });
                            add(there, Act::Look { v, place });
                        }
                        add(1 + 5 * (first - once) + copies, Act::Check { v, line });
                        add(9 * once + copies, Act::Allow { v, line });
                    }
                }
                // What comes between a retirement and its order, and between a removal and its vCPU's next step, is what two of the tests are about.
                Doing::Removing(..) if focus == Some(reads::Focus::TagInside) => add(4, Act::Step { v }),
                _ => add(12, Act::Step { v }),
            }
        }
        for n in [5, 16] {
            add(blocks - copies, Act::Fill { n });
        }
        add(2 * copies, Act::Crowd);
        let retire = if copies == 0 { blocks } else { 6 * u32::from(m.memory.is_crowded()) };
        for n in [1, 9] {
            // Where `Slice` is to do it, this leaves it nothing.
            add(if focus.is_some_and(reads::Focus::retires) { 0 } else { retire }, Act::Retire { n });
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
        Ok(GraceRig { grace: grace(), threads, poked: [false; CPUS], unasked: ctx.bug.as_deref() == Some(UNASKED) })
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
