//! `x86-serialize-*`: no host CPU runs stale code in simee's own x86-64 CPU translator (#4827), when each vCPU serializes its CPU by itself
//! on its way into translated code, and publishing or forgetting a block stops nobody.
//!
//! The vCPUs' threads move between more host CPUs than there are vCPUs. Every store to the code's memory has a number, and each CPU
//! the number of the last one before it last serialized. The worst is assumed: a CPU may have old bytes of anything that was stored later, whether
//! it ran something there or only fetched ahead, and in a region that never held code too, since blocks share lines. So a vCPU that
//! gets to such a block breaks `unserialized`, unless it came by a way that the manual allows: on an AMD host, a link that was stored after the
//! code it leads to, by one aligned store (APM volume 2, 7.6.1). A CPU that got to a block that way has it from then on. A CPU may also take a
//! link that isn't there any more, until it serializes.
//!
//! **Real**: `emu_x86cache::Cache` (find, publish, link, store, retire, evict, with the order in which it calls its `Host`) and `Grace`.
//!
//! **Only modeled**, as it builds on x86-64 Linux alone, each in a few lines:
//! - `CodeMemory::{write_block, patch, serialize, entering, left}` and `Mark` (`crates/emu-x86run/src/code.rs`): [`Machine::write_block`],
//!   [`Stage`], [`Machine::test`], [`Mark`]. The test is taken apart, each load and the instruction a step of its own;
//! - `Area::{obey, set_jump, jump, reset_returns}` (`area.rs`), and `Area::{run, run_known, go}` (`enter.rs`): [`Machine::obey`],
//!   [`Act::Known`], [`Machine::step`], [`Vcpu::forgot`];
//! - what a block does behind a call that came back (`emu-x86gen`'s "Exits"): `Vcpu::behind`;
//! - `Vcpu::{translated, link}` (`crates/emu-x86soft/src/translate.rs`): [`Act::Find`];
//! - the barrier of `Cache::link_all`, taken apart, and which links have to wait for one: [`Machine::link`] and [`Stage`]. The cache's own
//!   is one call without a gap, and it has links wait on AMD hosts too. Links made at once are a possible step there, which needs two things
//!   that an Intel host does without here: a vCPU that comes out on another CPU than its mark's serializes on its next way in (`left` does
//!   that on every host), and so does one that comes out by a fault (which the runtime doesn't do);
//! - the kernel: an interrupt can move a thread at any point, and ends with IRET, which serializes the CPU it goes on on. Outside of the
//!   entry test and translated code there are system calls and locks, and a thread that comes back from one hasn't serialized (SYSRET).
//!   A signal handler's return is a system call too: a fault in translated code can move the thread without it;
//!   `membarrier` goes from CPU to CPU, and serializes those that run one of the other threads at that moment.
//!
//! No threads: the actions decide who takes the next step, so a replay is exact. A step of another vCPU can come between the stores of one
//! `publish`, `store`, `retire` or `link` too ([`Gap`]). Not covered: memory orderings; a kernel that returns from interrupts with ERETU (FRED);
//! a hypervisor that moves a virtual CPU to another physical one; that Intel promises nothing for a displacement that is patched while others
//! run it; write tags, which `x86-first-translation` has, and single stores beside code, which `x86-beside-code` has.
//!
//! Invariants: `unserialized`, above; `freed`: no vCPU gets to a block that isn't there any more, by an old link either; `stale`: once a vCPU
//! has polled or come in after a store to code, it gets to no block from before that.
//!
//! `../x86-serialize.py` tries every order of steps, in a smaller form of the same rules.
//!
//! `--plant-bug`: each test has its own, and `--bug-name` plants any of them in any test. See [`PLANS`].

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};

use emu_x86cache::{Block, BlockId, Cache, Evictions, Grace, Host as Code, Inside, Link, Linked, Patch, Polled, Refused, Source, Waiting};
use emu_x86cpu::CodeMode;
use emu_x86gen::{Exit, ExitKind, Key, Unit};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World};

/// The number that says which blocks are stored goes up before the code is there.
const COUNT_FIRST: &str = "count-before-code";
/// The barriers are counted after the barrier: who slept through it doesn't hear of it.
const COUNTED_LATE: &str = "barrier-counted-late";
/// The entry test doesn't ask which CPU it is on.
const NO_CPU: &str = "no-cpu-test";
/// Links go to blocks from after the barrier began.
const TOO_NEW: &str = "link-too-new";
/// The entry serializes, and then asks what is stored.
const EARLY: &str = "serialize-before-count";
/// Who sees an order to forget serializes, and then takes it, with another that came meanwhile.
const LATE_ORDER: &str = "obey-before-order";
/// An order to forget is no reason to serialize.
const NO_ORDER: &str = "forget-unserialized";
/// A new block in a region that never held code is no reason to serialize.
const FRESH: &str = "fresh-is-exempt";
/// The entry asks which CPU it is on, and then serializes, maybe another one.
const CPU_FIRST: &str = "cpu-before-serialize";
/// The entry asks a system call which CPU it is on, as `sched_getcpu` may: it can come back on another one, and that hasn't serialized.
const BY_CALL: &str = "cpu-read-by-call";
/// Who leaves translated code on another CPU than it went in on doesn't take note.
const UNNOTED: &str = "moved-unnoted";
/// It takes note, but after a lock, where the thread may have come back to the first CPU.
const NOTED_LATE: &str = "leave-test-late";
/// Nor does who leaves it by a fault, though the signal handler's return may take the thread back.
const FAULT: &str = "fault-unnoted";
/// The stack of return addresses is emptied when an order is taken, and not again on the way out, though the vCPU may have gone on in a
/// forgotten block and called there.
const ONCE: &str = "returns-emptied-once";
/// The order that an eviction gives leaves the stacks of return addresses as they are.
const KEEPS: &str = "evict-keeps-returns";
/// The handler for a full stack of return addresses goes straight back into the block.
const BACK: &str = "handler-goes-back";

/// What a test does most.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Focus {
    All,
    /// New blocks, links to them, and threads that move: nothing is forgotten.
    Links,
    /// Stores to code, blocks that are retired, evictions.
    Forget,
}

/// A test: its name after `x86-serialize-`, its host, the bug it plants, and where it begins.
struct Plan {
    name: &'static str,
    kind: Kind,
    bug: &'static str,
    focus: Focus,
    vcpus: usize,
    opening: &'static [Act],
}

const fn plan(name: &'static str, kind: Kind, bug: &'static str, focus: Focus, opening: &'static [Act]) -> Plan {
    Plan { name, kind, bug, focus, vcpus: 2, opening }
}

/// vCPU 0 is in block 1, and has been moved since it went in. 1 has published block 2 and linked it to that.
const MOVED: &[Act] = &[
    Act::Enter { v: 0 },
    Act::Find { v: 0, line: 1 },
    Act::Run { v: 0 },
    Act::Interrupt { v: 0, to: 2 },
    Act::Enter { v: 1 },
    Act::Find { v: 1, line: 1 },
    Act::Run { v: 1 },
    Act::Follow { v: 1, old: 0 },
    Act::Run { v: 1 },
    Act::Leave { v: 1 },
    Act::Translate { v: 1, line: 2 },
    Act::Step { v: 1, gap: None },
    Act::Enter { v: 1 },
    Act::Find { v: 1, line: 2 },
];
/// vCPU 0 has come out of block 1 and sleeps. 1 has published block 2, and is in the middle of `link_all` for the link to it.
const ASLEEP: &[Act] = &[
    Act::Enter { v: 0 },
    Act::Find { v: 0, line: 1 },
    Act::Run { v: 0 },
    Act::Poll { v: 0 },
    Act::Step { v: 0, gap: None },
    Act::Sleep { v: 0 },
    Act::Enter { v: 1 },
    Act::Find { v: 1, line: 1 },
    Act::Run { v: 1 },
    Act::Follow { v: 1, old: 0 },
    Act::Run { v: 1 },
    Act::Leave { v: 1 },
    Act::Translate { v: 1, line: 2 },
    Act::Step { v: 1, gap: None },
    Act::Enter { v: 1 },
    Act::Find { v: 1, line: 2 },
    Act::LinkAll { v: 1 },
    Act::Step { v: 1, gap: None },
    Act::Step { v: 1, gap: None },
];
/// vCPU 0 has found block 1, and is in its entry test. 1 has read the bytes of the next.
const ON_THE_WAY: &[Act] = &[
    Act::Enter { v: 0 },
    Act::Find { v: 0, line: 1 },
    Act::Translate { v: 1, line: 2 },
    Act::Step { v: 0, gap: None },
    Act::Step { v: 0, gap: None },
    Act::Step { v: 0, gap: None },
];
/// The same, a step later.
const FURTHER: &[Act] = &[
    Act::Enter { v: 0 },
    Act::Find { v: 0, line: 1 },
    Act::Translate { v: 1, line: 2 },
    Act::Step { v: 0, gap: None },
    Act::Step { v: 0, gap: None },
    Act::Step { v: 0, gap: None },
    Act::Step { v: 0, gap: None },
];
/// vCPU 0 is in the middle of `link_all`, for a link to block 2. 1 is in that block. 2 has come from there and has read the bytes of the next.
const LINKING: &[Act] = &[
    Act::Enter { v: 0 },
    Act::Find { v: 0, line: 1 },
    Act::Run { v: 0 },
    Act::Follow { v: 0, old: 0 },
    Act::Run { v: 0 },
    Act::Translate { v: 1, line: 2 },
    Act::Step { v: 1, gap: None },
    Act::Find { v: 0, line: 2 },
    Act::Enter { v: 1 },
    Act::Find { v: 1, line: 2 },
    Act::Run { v: 1 },
    Act::Enter { v: 2 },
    Act::Find { v: 2, line: 2 },
    Act::Run { v: 2 },
    Act::Follow { v: 2, old: 0 },
    Act::Run { v: 2 },
    Act::Leave { v: 2 },
    Act::Translate { v: 2, line: 3 },
    Act::LinkAll { v: 0 },
    Act::Step { v: 0, gap: None },
    Act::Step { v: 0, gap: None },
    Act::Step { v: 0, gap: None },
];
/// vCPU 0 has come out of block 0, which has a link.
const OUT_OF_CODE: &[Act] =
    &[Act::Enter { v: 0 }, Act::Find { v: 0, line: 0 }, Act::Run { v: 0 }, Act::Poll { v: 0 }, Act::Step { v: 0, gap: None }];
/// vCPU 0 was between seeing an order to forget block 2 and taking it, when another came for block 1. It is in block 0, which had a link there.
const ONE_ORDER: &[Act] = &[
    Act::Translate { v: 1, line: 2 },
    Act::Step { v: 1, gap: None },
    Act::Enter { v: 0 },
    Act::Find { v: 0, line: 0 },
    Act::Run { v: 0 },
    Act::Poll { v: 0 },
    Act::Step { v: 0, gap: None },
    Act::Store { v: 1, line: 2, gap: None },
    Act::Answer { v: 0 },
    Act::Step { v: 1, gap: None },
    Act::Find { v: 0, line: 0 },
    Act::Step { v: 0, gap: None },
    Act::Store { v: 1, line: 1, gap: None },
    Act::Run { v: 0 },
];
/// vCPU 0 has found block 0, and 1 has taken all blocks out of its region since. 0 takes the order for that, goes on to the block, and calls.
const FOUND: &[Act] = &[
    Act::Translate { v: 1, line: 2 },
    Act::Step { v: 1, gap: None },
    Act::Enter { v: 0 },
    Act::Find { v: 0, line: 0 },
    Act::Evict { v: 1 },
    Act::Step { v: 1, gap: None },
    Act::Step { v: 1, gap: None },
    Act::Step { v: 1, gap: None },
    Act::Run { v: 0 },
    Act::Call { v: 0 },
];
/// vCPU 0 has called from block 0 and is outside. 1 has taken all blocks out of its region, and can empty it.
const CALLED: &[Act] = &[
    Act::Translate { v: 1, line: 2 },
    Act::Step { v: 1, gap: None },
    Act::Enter { v: 0 },
    Act::Find { v: 0, line: 0 },
    Act::Run { v: 0 },
    Act::Call { v: 0 },
    Act::Poll { v: 0 },
    Act::Step { v: 0, gap: None },
    Act::Leave { v: 0 },
    Act::Evict { v: 1 },
    Act::Step { v: 1, gap: None },
    Act::Step { v: 1, gap: None },
    Act::Step { v: 1, gap: None },
];

const PLANS: [Plan; 16] = [
    plan("amd", Kind::Amd, NO_CPU, Focus::All, &[]),
    plan("intel", Kind::Intel, BACK, Focus::All, &[]),
    plan("moved", Kind::Amd, UNNOTED, Focus::Links, MOVED),
    plan("leave", Kind::Amd, NOTED_LATE, Focus::Links, MOVED),
    plan("fault", Kind::Amd, FAULT, Focus::Links, MOVED),
    plan("barrier", Kind::Intel, COUNTED_LATE, Focus::Links, ASLEEP),
    Plan { vcpus: 3, ..plan("links", Kind::Intel, TOO_NEW, Focus::Links, LINKING) },
    plan("count", Kind::Amd, COUNT_FIRST, Focus::Links, ON_THE_WAY),
    plan("order", Kind::Intel, EARLY, Focus::Links, FURTHER),
    plan("cpu-order", Kind::Intel, CPU_FIRST, Focus::Links, ON_THE_WAY),
    plan("cpu-call", Kind::Intel, BY_CALL, Focus::Links, FURTHER),
    plan("fresh", Kind::Amd, FRESH, Focus::Links, ON_THE_WAY),
    plan("forget", Kind::Amd, NO_ORDER, Focus::Forget, OUT_OF_CODE),
    plan("forget-order", Kind::Intel, LATE_ORDER, Focus::Forget, ONE_ORDER),
    plan("returns", Kind::Amd, ONCE, Focus::Forget, FOUND),
    plan("evict", Kind::Intel, KEEPS, Focus::Forget, CALLED),
];

/// The most vCPUs of a test. There is one more host CPU than it has.
const VCPUS: usize = 3;
/// Lines of guest code, all in one page. The block of each jumps to the next.
const LINES: usize = 4;
/// How many have a block at the start, each linked to the next.
const WARM: usize = 2;
const FRAME: u64 = 4096;
const CACHE: u32 = 1 << 16;
const REGIONS: u32 = 16;
const REGION: u32 = CACHE / REGIONS;
/// A block's length: with the next one in its last line. And where its displacement and its stub are.
const LEN: u32 = 48;
const EXIT: u32 = 8;
const STUB: u32 = 44;
/// Of so many retired blocks the vCPUs are told at once: more than there are, so a store or the last of the region does it.
const LATER: usize = 64;

fn fail(name: &str, msg: impl Into<String>) -> Failure {
    Failure::assert(name, msg.into())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Links are made at once.
    Amd,
    /// Links to new blocks wait in a list for a barrier.
    Intel,
}

/// The stores of a call into the cache that another vCPU's steps can follow.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum After {
    /// The first of the two that `write_block` makes: the code, and the number of blocks that are stored.
    Code,
    Count,
    /// The first displacement.
    Patch,
    /// The first order to forget.
    Forget,
}

/// vCPU `w` takes `n` steps there, those that need no lock.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct Gap {
    after: After,
    w: usize,
    n: u8,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Act {
    /// The thread of vCPU `v` is interrupted, and goes on on CPU `to`.
    Interrupt {
        v: usize,
        to: usize,
    },
    /// It is interrupted, and another program's thread has its CPU.
    Preempt {
        v: usize,
    },
    /// A system call or a lock puts it to sleep.
    Sleep {
        v: usize,
    },
    /// It goes on on CPU `to`.
    Wake {
        v: usize,
        to: usize,
    },
    /// `Sleep` and `Wake`.
    Switch {
        v: usize,
        to: usize,
    },
    /// vCPU `v` enters `Grace`.
    Enter {
        v: usize,
    },
    /// It leaves it.
    Leave {
        v: usize,
    },
    /// It answers its poke.
    Answer {
        v: usize,
    },
    /// It looks for the block of `line`, puts it in its jump cache and links the exit it came from.
    Find {
        v: usize,
        line: usize,
    },
    /// It takes the block of `line` from its jump cache.
    Known {
        v: usize,
        line: usize,
    },
    /// Whatever it is at goes on by a step.
    Step {
        v: usize,
        gap: Option<Gap>,
    },
    /// By all steps, until it has a choice.
    Run {
        v: usize,
    },
    /// It takes its block's exit. The CPU has the displacement from `old` stores ago.
    Follow {
        v: usize,
        old: usize,
    },
    /// An indirect jump in translated code, through the jump cache.
    Jump {
        v: usize,
        line: usize,
    },
    /// Its block calls: it is on the stack of return addresses.
    Call {
        v: usize,
    },
    /// A return in translated code, through that stack.
    Return {
        v: usize,
    },
    /// It comes out of translated code, and will go on there: a poll, or a miss in the TLB.
    Poll {
        v: usize,
    },
    /// Its block faults, which goes to a signal handler. That returns by a system call, on CPU `to`. `full`: by a call for which
    /// the stack of return addresses had no room.
    Fault {
        v: usize,
        to: usize,
        full: bool,
    },
    /// It makes the links that wait for a barrier.
    LinkAll {
        v: usize,
    },
    /// It begins to translate `line`.
    Translate {
        v: usize,
        line: usize,
    },
    Store {
        v: usize,
        line: usize,
        gap: Option<Gap>,
    },
    /// It evicts, a block at a time, and waits for who may be in the region. The others go on.
    Evict {
        v: usize,
    },
    /// A block that nobody runs fills the current region.
    Fill,
    /// Up to `n` blocks of the oldest region are forgotten ahead of its eviction. The vCPUs are told once for `tell` blocks: until then
    /// a store to one of them has to.
    Retire {
        n: usize,
        tell: usize,
        gap: Option<Gap>,
    },
}

fn key(line: usize) -> Key {
    Key { pc: 0x7f00_0000_1000 + line as u64 * 64, frame: FRAME, mode: CodeMode(0x4e) }
}

fn next(line: usize) -> usize {
    (line + 1) % LINES
}

fn unit(line: usize) -> Unit {
    let mut code = vec![0; LEN as usize];
    code[EXIT as usize] = (STUB - EXIT - 4) as u8;
    let exits = vec![Exit { at: EXIT, kind: ExitKind::SamePage, target: key(next(line)).pc }];
    Unit { code, source_len: 64, exits, points: Vec::new(), outer: None }
}

/// A block's code.
#[derive(Clone, Debug)]
struct Image {
    id: BlockId,
    /// Its line and the number of the store to it that it was translated from; `None` for one that only fills a region.
    of: Option<(usize, u64)>,
    len: u32,
    /// The number of the store that put it there.
    stored: u64,
    /// The cache has forgotten it. Its code stays until the region is evicted.
    dead: bool,
    /// Where its exit led, and since which store: the oldest first. `None` is its stub.
    goes: Vec<(u64, Option<Block>)>,
}

#[derive(Clone, Debug, Default)]
struct Cpu {
    /// The last store before it last serialized.
    serialized: u64,
    /// The blocks it got to by a link that shows them.
    shown: BTreeSet<u32>,
}

/// `Mark` in code.rs: what a vCPU's last serializing instruction was good for.
#[derive(Clone, Copy, Debug)]
struct Mark {
    /// The code of the blocks before this one.
    stored: u32,
    barriers: u32,
    cpu: Option<usize>,
    wanted: bool,
}

/// The steps of the entry test, `CodeMemory::entering`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Look {
    Barriers,
    /// It reads which CPU it is on, and is through if there is no reason to serialize.
    Cpu,
    Stored,
    Serialize,
    /// It reads which CPU it is on again, and notes all that.
    Note,
    Enter,
}

const TEST: [Look; 6] = [Look::Barriers, Look::Cpu, Look::Stored, Look::Serialize, Look::Note, Look::Enter];
const TEST_EARLY: [Look; 6] = [Look::Barriers, Look::Cpu, Look::Serialize, Look::Stored, Look::Note, Look::Enter];

/// What it has read so far.
#[derive(Clone, Copy, Debug)]
struct Read {
    at: usize,
    barriers: u32,
    cpu: usize,
    stored: u32,
}

/// The steps of `Cache::link_all`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    Newest,
    /// The two of `CodeMemory::serialize`: it counts the barrier, and `membarrier` gets to one CPU after the other.
    Raise,
    Hit(usize),
    Link,
}

/// What a vCPU is doing. From `Runtime` on it is inside `Grace`.
enum Doing {
    Outside,
    /// It has read the bytes of a line.
    Generated(usize, Source, u64),
    /// Its store to this line waits for the others to leave the removed blocks.
    Removing(Waiting<'static>, usize, u64),
    /// Whether it has taken all of the region's blocks out, and waits.
    Evicting(bool, Evictions),
    /// Not in translated code, and with the block it goes to next, if it knows.
    Runtime(Option<Block>),
    /// Planted: it has serialized, and takes its orders next.
    Obeying(Block),
    Testing(Block, Read),
    Linking(usize, u32, Option<Block>),
    Code(Block),
    /// It has left translated code, and done nothing since.
    Left(Option<Block>),
}

struct Vcpu {
    inside: Option<Inside<'static>>,
    doing: Doing,
    /// Where its thread runs.
    on: Option<usize>,
    /// It doesn't, because of an interrupt.
    interrupted: bool,
    mark: Mark,
    jumps: [Option<Block>; LINES],
    returns: Vec<Block>,
    /// `Area::forgot`: it took an order since it last left translated code, and may have gone on in one of those blocks, and called from there.
    forgot: bool,
    /// It is where a call in its block came back: only a comparison, and the block's exit. The block may be forgotten.
    behind: bool,
    /// The exit it left through last, and the line that this goes to.
    from: Option<(BlockId, usize)>,
    /// The line it would go on with, and whether that has no block.
    wants: Option<(usize, bool)>,
    /// `Ahead::links`.
    links: Vec<(BlockId, BlockId)>,
    /// For each line the last store when it last polled or came in, or its own: it may run nothing from before that. (Before then it
    /// may, though the store is over: nobody waits for who is in a block that was retired.)
    floor: [u64; LINES],
}

impl Vcpu {
    /// `Mark::found`.
    fn found(&mut self, block: Block, exempt: bool) {
        self.mark.wanted |= self.mark.stored <= block.id.0 && !exempt;
    }
}

pub struct Machine {
    kind: Kind,
    /// The steps of `Cache::link_all`.
    link_all: Vec<Stage>,
    bug: Option<String>,
    cache: Cache,
    grace: &'static Grace,
    cpus: RefCell<Vec<Cpu>>,
    vcpus: Vec<RefCell<Vcpu>>,
    /// What others asked of each vCPU.
    forget: [Cell<bool>; VCPUS],
    /// The order is about the stack of return addresses too, as every one is.
    returns_too: [Cell<bool>; VCPUS],
    evicting: Cell<bool>,
    /// To ask the cache which blocks it has.
    asks: Inside<'static>,
    poked: [Cell<bool>; VCPUS],
    /// Counts the stores to the code's memory.
    now: Cell<u64>,
    images: RefCell<BTreeMap<u32, Image>>,
    /// `CodeMemory::stored` and `CodeMemory::serialized`.
    stored: Cell<u32>,
    barriers: Cell<u32>,
    /// The links go to blocks before this one, which may be more than `Books::linkable` allows; and the number of the next block.
    linkable: Cell<u32>,
    next: Cell<u32>,
    linking: Cell<bool>,
    /// What the block being published is from.
    publishing: Cell<Option<(usize, u64)>>,
    gap: Cell<Option<Gap>>,
    /// What went wrong inside a call into the cache.
    breach: RefCell<Option<Failure>>,
    ram: [Cell<u64>; LINES],
    filled: Cell<u64>,
    /// Where the last block ends, and a bit for each region that was emptied.
    end: Cell<u32>,
    reused: Cell<u32>,
    /// How often something worth reaching was reached.
    reached: RefCell<BTreeMap<&'static str, u32>>,
}

type Outcome = Result<(), Failure>;

/// What the cache asks of the runtime. With the cache's lock held, so no step that takes it can come in between.
impl Code for Machine {
    fn write(&self, id: BlockId, at: u32, code: &[u8]) {
        self.write_block(id, at, code);
    }

    fn patch(&self, p: Patch) {
        let now = self.tick();
        let mut images = self.images.borrow_mut();
        let to = images.get(&p.to).map(|i| Block { id: i.id, entry: p.to });
        match images.range_mut(..=p.at).next_back() {
            Some((entry, image)) if p.at == entry + EXIT && (to.is_some() || p.to == entry + STUB) => image.goes.push((now, to)),
            _ => self.breach(fail("freed", format!("a patch at {:#x} to {:#x}, where there is no exit or no block", p.at, p.to))),
        }
        drop(images);
        self.between(After::Patch);
    }

    /// Only `Cache::link_all` asks for it, from [`Machine::link`]: the barrier is [`Machine::link_step`]'s. Nobody else may.
    fn serialize(&self) {
        if !self.linking.get() {
            self.breach(fail("model", "the cache has every CPU serialize, and the model does nothing for it"));
        }
    }

    fn forget(&self, cpu: usize) {
        self.forget[cpu].set(true);
        if !(self.evicting.get() && self.planted(KEEPS)) {
            self.returns_too[cpu].set(true);
        }
        self.between(After::Forget);
    }

    fn clear_write_tags(&self, _: usize, _: u64) {}

    fn poke(&self, cpu: usize) {
        self.poked[cpu].set(true);
    }
}

impl Machine {
    fn new(plan: &Plan, bug: Option<String>) -> Result<Machine, Failure> {
        let (before, after): (&[Stage], &[Stage]) = match bug.as_deref() {
            Some(COUNTED_LATE) => (&[Stage::Newest], &[Stage::Raise, Stage::Link]),
            Some(TOO_NEW) => (&[Stage::Raise], &[Stage::Newest, Stage::Link]),
            _ => (&[Stage::Newest, Stage::Raise], &[Stage::Link]),
        };
        let hits = (0..=plan.vcpus).map(Stage::Hit);
        let link_all = before.iter().copied().chain(hits).chain(after.iter().copied()).collect();
        let vcpu = |v| Vcpu {
            inside: None,
            doing: Doing::Outside,
            on: Some(v),
            interrupted: false,
            mark: Mark { stored: 0, barriers: 0, cpu: None, wanted: true },
            jumps: [None; LINES],
            returns: Vec::new(),
            forgot: false,
            behind: false,
            from: None,
            wants: None,
            links: Vec::new(),
            floor: [1; LINES],
        };
        let m = Machine {
            kind: plan.kind,
            link_all,
            bug,
            cache: Cache::new(CACHE, 1024, plan.vcpus).expect("64 KiB"),
            // Never freed: what waits for it is kept beside it, and a run makes one or two.
            grace: Box::leak(Box::new(Grace::new(plan.vcpus))),
            cpus: RefCell::new(vec![Cpu::default(); plan.vcpus + 1]),
            vcpus: (0..plan.vcpus).map(|v| RefCell::new(vcpu(v))).collect(),
            forget: Default::default(),
            returns_too: Default::default(),
            evicting: Cell::new(false),
            asks: Box::leak(Box::new(Grace::new(1))).enter(0).expect("nobody else is there"),
            poked: Default::default(),
            now: Cell::new(0),
            images: RefCell::default(),
            stored: Cell::new(0),
            barriers: Cell::new(0),
            linkable: Cell::new(0),
            next: Cell::new(0),
            linking: Cell::new(false),
            publishing: Cell::new(None),
            gap: Cell::new(None),
            breach: RefCell::new(None),
            ram: [const { Cell::new(1) }; LINES],
            filled: Cell::new(0),
            end: Cell::new(0),
            reused: Cell::new(0),
            reached: RefCell::default(),
        };
        for line in 0..WARM {
            m.publish(&m.source(FRAME, 1 << line)?, &key(line), Some((line, 1)), &unit(line))?
                .map_err(|e| fail("model", format!("no block for line {line}: {e:?}")))?;
        }
        // Region 0 has those blocks and will be evicted first. The last one holds nothing yet.
        for _ in 0..REGIONS - 1 {
            m.fill()?;
        }
        // Before any vCPU ran.
        m.linkable.set(m.next.get());
        for line in 1..WARM {
            m.link(BlockId(line as u32 - 1), BlockId(line as u32));
        }
        m.reached.borrow_mut().clear();
        for act in plan.opening {
            m.act(act.clone())?;
        }
        Ok(m)
    }

    fn planted(&self, bug: &str) -> bool {
        self.bug.as_deref() == Some(bug)
    }

    /// It may make a system call or take a lock here. Not between the entry test and the way out of translated code: the last thing the
    /// test does before `Look::Enter` is to read the CPU's number, whether it serialized or not.
    fn may_sleep(&self, vcpu: &Vcpu) -> bool {
        match vcpu.doing {
            Doing::Testing(_, read) => self.planted(BY_CALL) && TEST[read.at] == Look::Enter,
            Doing::Code(_) => false,
            Doing::Left(_) => self.planted(NOTED_LATE),
            _ => true,
        }
    }

    fn reach(&self, what: &'static str) {
        *self.reached.borrow_mut().entry(what).or_default() += 1;
    }

    fn breach(&self, failure: Failure) {
        self.breach.borrow_mut().get_or_insert(failure);
    }

    fn tick(&self) -> u64 {
        self.now.set(self.now.get() + 1);
        self.now.get()
    }

    fn is_reused(&self, entry: u32) -> bool {
        self.reused.get() >> (entry / REGION) & 1 != 0
    }

    /// `CodeMemory::write_block`.
    fn write_block(&self, id: BlockId, at: u32, code: &[u8]) {
        let count = || self.stored.set(id.0 + 1);
        if self.planted(COUNT_FIRST) {
            count();
            self.between(After::Code);
        }
        let (len, stored) = (code.len() as u32, self.tick());
        let mut images = self.images.borrow_mut();
        if let Some((e, _)) = images.iter().find(|(e, i)| **e < at + len && at < **e + i.len) {
            self.breach(fail("freed", format!("new code at {at:#x} over the block at {e:#x}, which wasn't evicted")));
        }
        images.insert(at, Image { id, of: self.publishing.get(), len, stored, dead: false, goes: vec![(stored, None)] });
        drop(images);
        self.end.set(at + len);
        if !self.planted(COUNT_FIRST) {
            self.between(After::Code);
            count();
        }
        self.between(After::Count);
    }

    /// Another vCPU's steps, if they come here.
    fn between(&self, after: After) {
        let Some(gap) = self.gap.take_if_at(after) else { return };
        for _ in 0..gap.n {
            let needs_lock = match &self.vcpus[gap.w].borrow().doing {
                Doing::Runtime(Some(_)) | Doing::Obeying(_) | Doing::Testing(..) | Doing::Left(_) => false,
                Doing::Linking(at, ..) => matches!(self.link_all[*at], Stage::Newest | Stage::Link),
                _ => true,
            };
            if needs_lock {
                return;
            }
            self.reach("a step between two stores");
            if let Err(f) = self.step(gap.w) {
                return self.breach(f);
            }
        }
    }

    fn serialize(&self, cpu: usize) {
        self.cpus.borrow_mut()[cpu].serialized = self.now.get();
    }

    /// Which blocks the cache has forgotten by now.
    fn look_for_dead(&self) {
        for (&entry, image) in self.images.borrow_mut().iter_mut() {
            image.dead = !self.cache.still_has(&self.asks, entry);
        }
    }

    /// The cache may have emptied a region in the call before this, where there had been `before` evictions.
    fn after_emptying(&self, before: Evictions) {
        if self.cache.evictions() != before {
            let mut images = self.images.borrow_mut();
            // Blocks have ascending numbers and regions are filled one after the other, so the first block is in the oldest.
            let oldest = images.iter().min_by_key(|(_, i)| i.id.0).map(|(e, _)| e / REGION).expect("a region with blocks");
            if images.iter().any(|(e, i)| e / REGION == oldest && !i.dead && self.cache.still_has(&self.asks, *e)) {
                self.breach(fail("freed", format!("region {oldest} was emptied, and has blocks that weren't forgotten")));
            }
            images.retain(|e, _| e / REGION != oldest);
            self.reused.set(self.reused.get() | 1 << oldest);
            drop(images);
            self.reach("a region evicted");
        }
        self.look_for_dead();
    }

    fn cpu_of(&self, v: usize) -> usize {
        self.vcpus[v].borrow().on.expect("only a thread that runs does anything")
    }

    fn is_free(&self, cpu: usize) -> bool {
        self.vcpus.iter().all(|v| v.borrow().on != Some(cpu))
    }

    /// vCPU `v` gets to a block on the CPU it is on. `link`: by one that was stored then.
    fn arrive(&self, v: usize, to: Block, link: Option<u64>, behind: bool) -> Outcome {
        let c = self.cpu_of(v);
        let Block { id, entry } = to;
        let images = self.images.borrow();
        let Some(image) = images.get(&entry).filter(|i| i.id == id) else {
            return Err(fail("freed", format!("vCPU {v} goes to block {} at {entry:#x}, which isn't there any more", id.0)));
        };
        let cpu = &mut self.cpus.borrow_mut()[c];
        if image.stored > cpu.serialized && !cpu.shown.contains(&id.0) {
            if self.kind == Kind::Intel || link.is_none_or(|l| l < image.stored) {
                let last = cpu.serialized;
                let line = images.iter().find(|(e, i)| **e < entry && i.stored <= last && (**e + i.len - 1) / 64 == entry / 64);
                let near = line.map_or(String::new(), |(_, i)| format!(", and shares a line with block {}", i.id.0));
                let msg = format!(
                    "vCPU {v} goes to block {} at {entry:#x} on CPU {c}: store {}, and the CPU last serialized after store {last}{near}",
                    id.0, image.stored
                );
                return Err(fail("unserialized", msg));
            }
            self.reach("a new block shown by a link");
            cpu.shown.insert(id.0);
        }
        let Some((line, value)) = image.of else { return Err(fail("model", "a block that nobody finds")) };
        if behind && image.dead {
            self.reach("a return to a forgotten block");
        }
        let floor = self.vcpus[v].borrow().floor[line];
        if value < floor && !behind {
            return Err(fail("stale", format!("vCPU {v} goes to a block of line {line} from store {value}, after store {floor}")));
        }
        if self.is_reused(entry) {
            self.reach("in a region that was used again");
        } else if entry % 64 != 0 && image.stored > 1 {
            self.reach("in a line that it shares");
        }
        drop(images);
        let mut cpu = self.vcpus[v].borrow_mut();
        (cpu.doing, cpu.behind) = (Doing::Code(to), behind);
        Ok(())
    }

    /// `Area::obey`: the vCPU takes its order. The links to forgotten blocks went before that was given.
    fn obey(&self, v: usize) {
        if self.forget[v].take() {
            let mut cpu = self.vcpus[v].borrow_mut();
            cpu.jumps = [None; LINES];
            if self.returns_too[v].take() {
                cpu.returns.clear();
                cpu.forgot = true;
            }
            cpu.mark.wanted |= !self.planted(NO_ORDER) && !self.planted(LATE_ORDER);
            self.reach("an order obeyed");
        }
    }

    /// A step of `CodeMemory::entering`.
    fn test(&self, v: usize, to: Block, mut read: Read) -> Outcome {
        let steps = if self.planted(EARLY) { &TEST_EARLY } else { &TEST };
        let c = self.cpu_of(v);
        match steps[read.at] {
            Look::Barriers => read.barriers = self.barriers.get(),
            Look::Cpu => {
                read.cpu = c;
                let mark = self.vcpus[v].borrow().mark;
                let moved = mark.cpu != Some(c) && !(self.planted(NO_CPU) && mark.cpu.is_some());
                if !mark.wanted && !moved && mark.barriers == read.barriers {
                    self.reach("an entry that doesn't serialize");
                    read.at = steps.len() - 2;
                }
            }
            Look::Stored => read.stored = self.stored.get(),
            Look::Serialize => self.serialize(c),
            Look::Note => {
                // Only now: an interrupt may have moved it since `Look::Cpu`. If one does after the instruction, that CPU has serialized
                // later still.
                let cpu = Some(if self.planted(CPU_FIRST) { read.cpu } else { c });
                self.vcpus[v].borrow_mut().mark = Mark { stored: read.stored, barriers: read.barriers, cpu, wanted: false };
                self.reach("an entry that serializes");
            }
            Look::Enter => return self.arrive(v, to, None, false),
        }
        read.at += 1;
        self.vcpus[v].borrow_mut().doing = Doing::Testing(to, read);
        Ok(())
    }

    /// `Cache::link`. False when it has to wait for a barrier. The cache has every link to a new block wait. On an AMD host none has to,
    /// and on an Intel one [`Machine::link_step`] has been through the barrier, so the cache's own does nothing here.
    fn link(&self, from: BlockId, to: BlockId) -> bool {
        if self.kind == Kind::Intel && to.0 >= self.linkable.get() {
            return false;
        }
        let link = Link { from, exit: 0, to };
        let mut made = self.cache.link(link, self);
        if made == Linked::Later {
            self.linking.set(true);
            made = if self.cache.link_all(&[link], self) == 1 { Linked::Done } else { Linked::Never };
            self.linking.set(false);
        }
        if made == Linked::Done {
            self.reach("a link made");
        }
        true
    }

    /// A step of `Cache::link_all`.
    fn link_step(&self, v: usize, at: usize, mut newest: u32, then: Option<Block>) {
        let steps = &self.link_all;
        match steps[at] {
            // Under the lock, so no block is half published.
            Stage::Newest => newest = self.next.get(),
            Stage::Raise => self.barriers.set(self.barriers.get() + 1),
            Stage::Hit(cpu) => {
                // The caller's own isn't promised to have serialized.
                if self.vcpus.iter().enumerate().any(|(w, vcpu)| w != v && vcpu.borrow().on == Some(cpu)) {
                    self.serialize(cpu);
                    self.reach("a CPU hit by a barrier");
                }
            }
            Stage::Link => {
                self.linkable.set(self.linkable.get().max(newest));
                let links = std::mem::take(&mut self.vcpus[v].borrow_mut().links);
                links.iter().for_each(|&(from, to)| {
                    self.link(from, to);
                });
            }
        }
        let done = at + 1 == steps.len();
        self.vcpus[v].borrow_mut().doing = if done { Doing::Runtime(then) } else { Doing::Linking(at + 1, newest, then) };
    }

    /// Whatever vCPU `v` is at goes on by a step.
    fn step(&self, v: usize) -> Outcome {
        let doing = std::mem::replace(&mut self.vcpus[v].borrow_mut().doing, Doing::Outside);
        let next = match doing {
            Doing::Generated(line, source, value) => match self.publish(&source, &key(line), Some((line, value)), &unit(line))? {
                Ok(()) => {
                    self.vcpus[v].borrow_mut().wants = Some((line, false));
                    Doing::Outside
                }
                Err(Refused::Full(seen)) => Doing::Evicting(false, seen),
                Err(_) => Doing::Outside,
            },
            Doing::Removing(mut waiting, line, value) => {
                if waiting.done() {
                    Doing::Outside
                } else {
                    Doing::Removing(waiting, line, value)
                }
            }
            Doing::Evicting(cleared, seen) => {
                let before = self.cache.evictions();
                self.evicting.set(true);
                let done = if cleared {
                    self.cache.finish_evict(self.grace, seen).is_some()
                } else {
                    self.cache.evict_step(seen, self.grace, self)
                };
                self.evicting.set(false);
                self.after_emptying(before);
                if cleared && done { Doing::Outside } else { Doing::Evicting(cleared || done, seen) }
            }
            Doing::Runtime(Some(to)) if self.planted(LATE_ORDER) && self.forget[v].get() => {
                self.serialize(self.cpu_of(v));
                Doing::Obeying(to)
            }
            Doing::Runtime(Some(to)) | Doing::Obeying(to) => {
                // The order may be about this very block. It may go on in it until its next poll, and what the block's calls put on the stack
                // of return addresses leads to no guest code: `Vcpu::behind`.
                self.obey(v);
                Doing::Testing(to, Read { at: 0, barriers: 0, cpu: 0, stored: 0 })
            }
            Doing::Testing(to, read) => return self.test(v, to, read),
            Doing::Linking(at, newest, then) => {
                self.link_step(v, at, newest, then);
                return Ok(());
            }
            Doing::Left(then) => {
                // On an AMD host it may have been to blocks that are newer than its mark, on a CPU that an interrupt brought it to. They are on
                // its stack of return addresses, or it goes on in one, and the CPU of its mark knows nothing of them. Before any system call.
                let c = self.cpu_of(v);
                let mut cpu = self.vcpus[v].borrow_mut();
                if self.kind == Kind::Amd && cpu.mark.cpu != Some(c) && !self.planted(UNNOTED) {
                    cpu.mark.wanted = true;
                }
                if std::mem::take(&mut cpu.forgot) {
                    if !self.planted(ONCE) {
                        cpu.returns.clear();
                    }
                    // Nor does it go on where it was.
                    Doing::Runtime(None)
                } else {
                    Doing::Runtime(then)
                }
            }
            other => other,
        };
        self.vcpus[v].borrow_mut().doing = next;
        Ok(())
    }

    /// The bytes can be read from here on. Nobody has a write tag in this model, so there is nothing to wait for.
    fn source(&self, frame: u64, lines: u64) -> Result<Source, Failure> {
        let settling = self.cache.watch(frame, lines).clear(&self.cache, self.grace, None, self);
        settling.done(&self.cache).map_err(|_| fail("model", "nobody has a tag for this page"))
    }

    fn publish(&self, source: &Source, key: &Key, of: Option<(usize, u64)>, unit: &Unit) -> Result<Result<(), Refused>, Failure> {
        self.publishing.set(of);
        let id = self.next.get();
        match self.cache.publish(source, key, None, unit, self) {
            Ok(b) if b.0 == id => {
                self.next.set(id + 1);
                Ok(Ok(()))
            }
            // Somebody else had one by then.
            Ok(b) if b.0 < id => Ok(Ok(())),
            Ok(b) => Err(fail("model", format!("block {} after {id}", b.0))),
            Err(Refused::Broken) => Err(fail("model", "the cache refused a good unit")),
            Err(e) => Ok(Err(e)),
        }
    }

    /// A block that takes what the current region has left, or a whole one.
    fn fill(&self) -> Outcome {
        let n = self.filled.replace(self.filled.get() + 1);
        let k = Key { pc: 0x7e00_0000_0000 + n * 64, frame: 0x3000 + n / 64 * 4096, ..key(0) };
        let code = vec![0; (REGION - self.end.get() % REGION) as usize];
        let unit = Unit { code, source_len: 64, exits: Vec::new(), points: Vec::new(), outer: None };
        self.publish(&self.source(k.frame, !0)?, &k, None, &unit).map(|_| ())
    }

    /// Where the exit of `block` leads for CPU `cpu`, the newest first: anything that was there when it serialized, or since.
    fn exits(&self, block: Block, cpu: usize) -> Vec<(u64, Option<Block>)> {
        let images = self.images.borrow();
        let Some(image) = images.get(&block.entry).filter(|i| i.id == block.id) else { return Vec::new() };
        let last = self.cpus.borrow()[cpu].serialized;
        let old = image.goes.iter().rposition(|g| g.0 <= last).unwrap_or(0);
        image.goes[old..].iter().rev().copied().collect()
    }

    fn act(&self, action: Act) -> Outcome {
        match action {
            Act::Fill => return self.fill(),
            Act::Retire { n, tell, gap } => {
                self.gap.set(gap);
                let before = self.cache.evictions();
                if self.cache.retire_some(n, tell, self.grace, self) > 0 {
                    self.reach("blocks retired");
                }
                self.after_emptying(before);
                self.gap.set(None);
                return Ok(());
            }
            Act::Wake { v, to } => {
                if self.is_free(to) && self.vcpus[v].borrow().on.is_none() {
                    self.wake(v, to);
                }
                return Ok(());
            }
            _ => {}
        }
        let v = action.vcpu();
        if self.vcpus[v].borrow().on.is_none() {
            return Ok(());
        }
        let c = self.cpu_of(v);
        let may_sleep = self.may_sleep(&self.vcpus[v].borrow());
        match action {
            Act::Interrupt { to, .. } if to == c || self.is_free(to) => {
                self.off(v, true);
                self.wake(v, to);
            }
            Act::Preempt { .. } => self.off(v, true),
            Act::Fault { to, full, .. } if to == c || self.is_free(to) => {
                let Doing::Code(at) = self.vcpus[v].borrow().doing else { return Ok(()) };
                if self.vcpus[v].borrow().behind {
                    return Ok(());
                }
                self.off(v, false);
                self.wake(v, to);
                self.reach("a fault");
                if full && self.planted(BACK) {
                    return self.arrive(v, at, None, false);
                }
                // The CPU may be the mark's again, and not the one that got to newer blocks by a link: the test on leaving can't tell.
                let mut cpu = self.vcpus[v].borrow_mut();
                cpu.mark.wanted |= self.kind == Kind::Amd && !self.planted(FAULT);
                cpu.doing = Doing::Left(Some(at));
            }
            Act::Sleep { .. } if may_sleep => self.off(v, false),
            Act::Switch { to, .. } if may_sleep && self.is_free(to) => {
                self.off(v, false);
                self.wake(v, to);
            }
            Act::Step { gap, .. } => {
                self.gap.set(gap);
                self.step(v)?;
                self.gap.set(None);
            }
            Act::Run { .. } => {
                while matches!(
                    self.vcpus[v].borrow().doing,
                    Doing::Runtime(Some(_)) | Doing::Obeying(_) | Doing::Testing(..) | Doing::Linking(..) | Doing::Left(_)
                ) {
                    let linking = matches!(self.vcpus[v].borrow().doing, Doing::Linking(..));
                    self.step(v)?;
                    if linking && !matches!(self.vcpus[v].borrow().doing, Doing::Linking(..)) {
                        break;
                    }
                }
            }
            _ => return self.choose(v, action),
        }
        Ok(())
    }

    fn off(&self, v: usize, interrupted: bool) {
        let mut cpu = self.vcpus[v].borrow_mut();
        (cpu.on, cpu.interrupted) = (None, interrupted);
    }

    fn wake(&self, v: usize, to: usize) {
        let mut cpu = self.vcpus[v].borrow_mut();
        cpu.on = Some(to);
        if cpu.interrupted {
            // IRET.
            self.serialize(to);
            self.reach("moved by an interrupt");
        } else {
            self.reach("moved by a system call");
        }
    }

    /// What it can do where its next step isn't given.
    fn choose(&self, v: usize, action: Act) -> Outcome {
        let mut cpu = self.vcpus[v].borrow_mut();
        let state = match cpu.doing {
            Doing::Outside => (true, false, None),
            Doing::Runtime(_) => (false, true, None),
            Doing::Code(at) => (false, false, Some(at)),
            _ => return Ok(()),
        };
        match (action, state) {
            (Act::Enter { .. }, (true, ..)) => {
                if let Some(inside) = self.grace.enter(v) {
                    cpu.inside = Some(inside);
                    cpu.floor = self.ram.each_ref().map(Cell::get);
                    cpu.doing = Doing::Runtime(None);
                }
            }
            (Act::Translate { line, .. }, (true, ..)) => {
                cpu.doing = Doing::Generated(line, self.source(FRAME, 1 << line)?, self.ram[line].get())
            }
            (Act::Store { line, gap, .. }, (true, ..)) => {
                drop(cpu);
                self.gap.set(gap);
                let value = self.ram[line].get() + 1;
                let ((), removed) = self.cache.store(FRAME + line as u64 * 64, 8, self, || self.ram[line].set(value));
                self.gap.set(None);
                self.look_for_dead();
                if removed.has_told() && removed.gone().is_empty() {
                    self.reach("an order that a retirement left to a store");
                }
                let waiting = removed.start(self.grace, Some(v));
                waiting.left().for_each(|c| self.poke(c));
                let mut cpu = self.vcpus[v].borrow_mut();
                cpu.floor[line] = value;
                cpu.doing = Doing::Removing(waiting, line, value);
            }
            (Act::Evict { .. }, (true, ..)) => cpu.doing = Doing::Evicting(false, self.cache.evictions()),
            (Act::Leave { .. }, (_, true, _)) => (cpu.inside, cpu.doing) = (None, Doing::Outside),
            (Act::Answer { .. }, (_, true, _)) => {
                if self.poked[v].take() {
                    cpu.floor = self.ram.each_ref().map(Cell::get);
                    let leaves = cpu.inside.as_ref().is_some_and(|i| i.point() == Polled::Leave);
                    cpu.doing = if leaves { Doing::Outside } else { Doing::Runtime(None) };
                    if leaves {
                        cpu.inside = None;
                    }
                }
            }
            (Act::Find { line, .. }, (_, true, _)) => {
                let found = cpu.inside.as_ref().and_then(|i| self.cache.find(i, &key(line)));
                cpu.wants = Some((line, found.is_none()));
                let Some(block) = found else { return Ok(()) };
                cpu.jumps[line] = Some(block);
                cpu.found(block, self.planted(FRESH) && !self.is_reused(block.entry));
                cpu.doing = Doing::Runtime(Some(block));
                if let Some((from, target)) = cpu.from.take()
                    && target == line
                    && !self.link(from, block.id)
                    && !cpu.links.contains(&(from, block.id))
                {
                    cpu.links.push((from, block.id));
                }
            }
            (Act::Known { line, .. }, (_, true, _)) => {
                drop(cpu);
                self.obey(v);
                let mut cpu = self.vcpus[v].borrow_mut();
                if let (Some(block), false) = (cpu.jumps[line], self.poked[v].get()) {
                    cpu.doing = Doing::Testing(block, Read { at: 0, barriers: 0, cpu: 0, stored: 0 });
                }
            }
            (Act::LinkAll { .. }, (_, true, _)) if !cpu.links.is_empty() => {
                let Doing::Runtime(then) = cpu.doing else { unreachable!("asked above") };
                cpu.doing = Doing::Linking(0, 0, then);
            }
            (Act::Follow { old, .. }, (.., Some(at))) => {
                let exits = self.exits(at, cpu.on.expect("asked by `act`"));
                let Some(&(since, to)) = exits.get(old) else { return Ok(()) };
                let line = self.images.borrow().get(&at.entry).and_then(|i| i.of).map_or(0, |of| next(of.0));
                let Some(to) = to else {
                    (cpu.from, cpu.wants, cpu.doing) = (Some((at.id, line)), Some((line, false)), Doing::Left(None));
                    return Ok(());
                };
                drop(cpu);
                self.reach(if old == 0 { "a link followed" } else { "an old link followed" });
                return self.arrive(v, to, Some(since), false);
            }
            (Act::Jump { line, .. }, (.., Some(_))) => {
                let to = cpu.jumps[line].filter(|_| !self.poked[v].get() && !self.forget[v].get());
                let Some(to) = to else {
                    (cpu.from, cpu.wants, cpu.doing) = (None, Some((line, false)), Doing::Left(None));
                    return Ok(());
                };
                drop(cpu);
                self.reach("a jump through the jump cache");
                return self.arrive(v, to, None, false);
            }
            (Act::Call { .. }, (.., Some(at))) if !cpu.behind => {
                if cpu.returns.len() < 2 {
                    cpu.returns.push(at);
                }
            }
            (Act::Return { .. }, (.., Some(_))) => {
                if let Some(to) = cpu.returns.pop() {
                    drop(cpu);
                    self.reach("a return");
                    return self.arrive(v, to, None, true);
                }
            }
            (Act::Poll { .. }, (.., Some(at))) if !cpu.behind => cpu.doing = Doing::Left(Some(at)),
            _ => {}
        }
        Ok(())
    }
}

trait TakeIfAt {
    fn take_if_at(&self, after: After) -> Option<Gap>;
}

impl TakeIfAt for Cell<Option<Gap>> {
    /// The steps come after the first such store only.
    fn take_if_at(&self, after: After) -> Option<Gap> {
        let gap = self.get().filter(|g| g.after == after)?;
        self.set(None);
        Some(gap)
    }
}

impl Act {
    /// Whose action it is.
    fn vcpu(&self) -> usize {
        match *self {
            Act::Interrupt { v, .. }
            | Act::Preempt { v }
            | Act::Sleep { v }
            | Act::Wake { v, .. }
            | Act::Switch { v, .. }
            | Act::Enter { v }
            | Act::Leave { v }
            | Act::Answer { v }
            | Act::Find { v, .. }
            | Act::Known { v, .. }
            | Act::Step { v, .. }
            | Act::Run { v }
            | Act::Follow { v, .. }
            | Act::Jump { v, .. }
            | Act::Call { v }
            | Act::Return { v }
            | Act::Poll { v }
            | Act::Fault { v, .. }
            | Act::LinkAll { v }
            | Act::Translate { v, .. }
            | Act::Store { v, .. }
            | Act::Evict { v } => v,
            Act::Fill | Act::Retire { .. } => 0,
        }
    }
}

pub struct MachineHost {
    plan: &'static Plan,
}

impl Host for MachineHost {
    type App = Machine;
    type Action = Act;
    type Reply = Value;
    type Snap = Value;

    fn open(&self, ctx: &HostCtx) -> Result<Machine, Failure> {
        Machine::new(self.plan, ctx.bug.clone())
    }

    fn act(&self, m: &mut Machine, action: Act, _ctx: &HostCtx) -> Result<Value, Failure> {
        m.act(action)?;
        m.breach.take().map_or(Ok(Value::Null), Err)
    }

    fn observe(&self, m: &Machine, _ctx: &HostCtx) -> Option<Value> {
        let vcpu = |v: &RefCell<Vcpu>| {
            let v = v.borrow();
            let doing = match &v.doing {
                Doing::Outside => "outside".to_string(),
                Doing::Generated(line, _, value) => format!("generated line {line} from store {value}"),
                Doing::Removing(_, line, value) => format!("waits after store {value} to line {line}"),
                Doing::Evicting(cleared, _) => if *cleared { "waits to empty a region" } else { "evicting" }.to_string(),
                Doing::Runtime(to) => format!("in the runtime, next {:?}", to.map(|b| b.id.0)),
                Doing::Obeying(to) => format!("obeying, next {}", to.id.0),
                Doing::Testing(to, read) => format!("on its way to {}: {read:?}", to.id.0),
                Doing::Linking(at, newest, _) => format!("{:?} for links to blocks before {newest}", m.link_all[*at]),
                Doing::Code(at) => format!("in block {}", at.id.0),
                Doing::Left(to) => format!("just left, next {:?}", to.map(|b| b.id.0)),
            };
            let on = v.on.map_or(if v.interrupted { "interrupted" } else { "asleep" }.to_string(), |c| format!("CPU {c}"));
            format!("{on}: {doing}; {:?}", v.mark)
        };
        let blocks: Vec<_> = (m.images.borrow().iter())
            .filter_map(|(e, i)| {
                i.of.map(|of| json!({ "id": i.id.0, "at": e, "line, store": of, "stored": i.stored, "goes": format!("{:?}", i.goes) }))
            })
            .collect();
        let cpus: Vec<_> = m.cpus.borrow().iter().map(|c| c.serialized).collect();
        let vcpus: Vec<_> = m.vcpus.iter().map(vcpu).collect();
        Some(json!({ "vcpus": vcpus, "serialized": cpus, "blocks": blocks, "stores": m.now.get(), "reached": *m.reached.borrow() }))
    }
}

/// `x86-serialize-*`: one for each of [`PLANS`].
pub struct SerializeTest(&'static Plan);

pub fn tests() -> impl Iterator<Item = SerializeTest> {
    PLANS.iter().map(SerializeTest)
}

impl Test for SerializeTest {
    type State = ();
    type Action = Act;

    fn info(&self) -> TestInfo {
        let Plan { name, kind, bug, focus, .. } = *self.0;
        TestInfo {
            id: format!("x86-serialize-{name}"),
            description: Some(format!("emu_x86cache::Cache: no {kind:?} CPU runs stale code, when each vCPU serializes on its way in")),
            max_steps: Some(if focus == Focus::All { 60 } else { 24 }),
            bug: Some(bug.into()),
            hosts: vec!["machine".into()],
            ..TestInfo::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("machine", MachineHost { plan: self.0 })
    }

    fn state(&self) {}

    /// Only what can be done from where everyone is.
    fn choices(&self, w: &World<'_, ()>) -> Vec<Choice<Act>> {
        let m = w.app::<Machine>("machine");
        let mut c = Vec::new();
        let mut add = |weight: u32, a: Act| {
            if weight > 0 {
                c.push(Choice::exact(a).weight(weight));
            }
        };
        let focus = self.0.focus;
        let (links, forgets) = (u32::from(focus == Focus::Links), u32::from(focus == Focus::Forget));
        // What stores to code or takes blocks away.
        let away = if focus == Focus::Links { 0 } else { 1 + forgets };
        let free: Vec<usize> = (0..m.cpus.borrow().len()).filter(|&c| m.is_free(c)).collect();
        // Who could take a step inside another's call into the cache.
        let between = |v: Option<usize>| {
            let ready = |w: &usize| {
                let w = m.vcpus[*w].borrow();
                w.on.is_some() && matches!(w.doing, Doing::Runtime(Some(_)) | Doing::Testing(..) | Doing::Left(_) | Doing::Linking(..))
            };
            (0..m.vcpus.len()).filter(move |&w| Some(w) != v).filter(ready).collect::<Vec<_>>()
        };
        for (v, vcpu) in m.vcpus.iter().enumerate() {
            let vcpu = vcpu.borrow();
            let Some(on) = vcpu.on else {
                free.iter().for_each(|&to| add(8, Act::Wake { v, to }));
                continue;
            };
            let poked = m.poked[v].get();
            let testing = matches!(vcpu.doing, Doing::Testing(..));
            // It knows the block that it goes to.
            let ready = matches!(vcpu.doing, Doing::Runtime(Some(_)));
            if m.may_sleep(&vcpu) {
                free.iter().for_each(|&to| add(if ready || testing { 2 + 10 * links } else { 2 }, Act::Switch { v, to }));
                add(2, Act::Sleep { v });
            } else {
                free.iter().for_each(|&to| add(if testing { 3 + 5 * links } else { 3 }, Act::Interrupt { v, to }));
                add(1, Act::Preempt { v });
            }
            match &vcpu.doing {
                Doing::Outside => {
                    add(12, Act::Enter { v });
                    add(away, Act::Evict { v });
                    for line in 0..LINES {
                        add(if vcpu.wants == Some((line, true)) { 24 } else { 2 - links }, Act::Translate { v, line });
                        add(2 * away, Act::Store { v, line, gap: None });
                        for w in between(Some(v)) {
                            for after in [After::Patch, After::Forget] {
                                add(away, Act::Store { v, line, gap: Some(Gap { after, w, n: 3 }) });
                            }
                        }
                    }
                }
                Doing::Generated(..) => {
                    add(12, Act::Step { v, gap: None });
                    for w in between(Some(v)) {
                        for (after, n) in [(After::Code, 2), (After::Code, 4), (After::Count, 4)] {
                            add(4, Act::Step { v, gap: Some(Gap { after, w, n }) });
                        }
                    }
                }
                Doing::Removing(..) => add(12, Act::Step { v, gap: None }),
                Doing::Evicting(cleared, _) => {
                    add(12, Act::Step { v, gap: None });
                    for w in between(Some(v)).into_iter().filter(|_| !cleared) {
                        for after in [After::Patch, After::Forget] {
                            add(3, Act::Step { v, gap: Some(Gap { after, w, n: 3 }) });
                        }
                    }
                }
                Doing::Linking(..) => {
                    add(12, Act::Step { v, gap: None });
                    add(6, Act::Run { v });
                }
                Doing::Runtime(to) => {
                    add(if poked { 20 } else { 0 }, Act::Answer { v });
                    if to.is_some() {
                        add(8, Act::Step { v, gap: None });
                        add(12 + 8 * links, Act::Run { v });
                    }
                    let (line, missing) = vcpu.wants.unwrap_or((LINES, false));
                    add(if missing { 20 } else { 3 }, Act::Leave { v });
                    for l in 0..LINES {
                        add(if l == line && !missing && !(ready && links > 0) { 16 } else { 2 - links }, Act::Find { v, line: l });
                        add(if vcpu.jumps[l].is_some() { 2 } else { 0 }, Act::Known { v, line: l });
                    }
                    add(if vcpu.links.is_empty() { 0 } else { 12 }, Act::LinkAll { v });
                }
                Doing::Obeying(_) | Doing::Testing(..) | Doing::Left(_) => {
                    add(10, Act::Step { v, gap: None });
                    add(10, Act::Run { v });
                }
                Doing::Code(at) => {
                    for (old, (_, to)) in m.exits(*at, on).iter().enumerate() {
                        let weight = match (old, to) {
                            (0, None) => 14 - 10 * links,
                            (0, _) => 14,
                            (_, None) => 0,
                            _ => 10 + 14 * forgets,
                        };
                        add(weight, Act::Follow { v, old });
                    }
                    for line in 0..LINES {
                        add(if vcpu.jumps[line].is_some() { 2 } else { 0 }, Act::Jump { v, line });
                    }
                    add(if vcpu.returns.is_empty() { 0 } else { 3 }, Act::Return { v });
                    if vcpu.behind {
                        continue;
                    }
                    add(if vcpu.returns.is_empty() { 3 } else { 0 }, Act::Call { v });
                    add(if poked { 20 } else { 6 + 4 * links }, Act::Poll { v });
                    for &to in free.iter().chain([&on]) {
                        add(1, Act::Fault { v, to, full: false });
                        add(1, Act::Fault { v, to, full: true });
                    }
                }
            }
        }
        add(away, Act::Fill);
        // The cache does nothing before its last region is half full.
        if m.end.get().is_multiple_of(REGION) {
            for tell in [1, LATER] {
                add(away, Act::Retire { n: 1, tell, gap: None });
            }
            for w in between(None) {
                add(away, Act::Retire { n: 2, tell: 1, gap: Some(Gap { after: After::Patch, w, n: 3 }) });
            }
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
