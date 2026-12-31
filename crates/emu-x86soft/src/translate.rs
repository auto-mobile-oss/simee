//! Running translated code: finding and making blocks, filling the area's TLB, and what each way out of it asks for.
//!
//! The vCPU's loop calls [`Vcpu::translated`] in place of the interpreter's one instruction. It runs blocks until the loop has
//! something to look at again. Whatever this can't do, or isn't sure of, the interpreter does: it raises the guest's
//! faults itself, so an exception is worked out in one place.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};

use emu_x86cache::{Block, BlockId, Cache, Copied, Host, Inside, Link, Linked, NewCode, PageId, Patch, Refused, Timed, Wait, Way};
use emu_x86cpu::{CodeMode, CodeSize, CpuState, Event, Exception, rflags};
use emu_x86dec::{Fault, MAX_LEN, Mode, Model};
use emu_x86gen::{Beyond, HostCpu, Key, Moves, Point, Unit, generate_across, generate_movable};
use emu_x86interp::{Stop, deliver};
use emu_x86run::{Area, Blocks, CodeMemory, Error, Filled, Left, Remote};
use emu_x86walk::tlb::{Entry, current_pcid, entry};
use emu_x86walk::{Access, Operation, physical};

use crate::check::{Checks, Trace, Verdict};
use crate::count::{Why, wanted};
use crate::mailbox::request;
use crate::mmu::Bus;
use crate::spent::Part;
use crate::vcpu::{DR7_ENABLED, Plain, Vcpu};
use crate::{Inner, Registers};

const PAGE: u64 = 4096;
/// Bytes of guest code to give the generator: more than its longest block of 64 instructions takes.
const SOURCE: usize = 1024;
/// What it gets at first. Nearly every block is far shorter, and one that isn't is made again from [`SOURCE`].
const FIRST: usize = 256;
/// How often old blocks are cleared away, and how many at a time, so that an eviction stops everybody for less.
const RETIRE_EVERY: u64 = 4;
const RETIRE: usize = 8;
/// How many links a vCPU makes at a time where every CPU has to serialize first, and how often one of them is taken before the vCPU
/// doesn't wait for more.
const LINKS: usize = 64;
const TAKEN: u32 = 8;
/// How many blocks at most are copied along with one, because the original's links lead there: 0.3 ms' worth.
const AHEAD: u64 = 128;

/// A vCPU's area until it runs, and how others reach it.
struct Slot {
    area: Mutex<Option<Box<Area>>>,
    remote: Remote,
}

/// The blocks of all vCPUs.
pub(crate) struct Translator {
    pub cache: Cache,
    code: CodeMemory,
    /// By vCPU.
    areas: Box<[Slot]>,
    pub cpu: HostCpu,
    /// `EMU_X86_CHECK`: how many of a block's runs are checked. 0: that is off.
    pub check: u32,
    /// While blocks are checked: what each copy is of, for a report.
    copies: Mutex<HashMap<u32, Key>>,
}

impl Translator {
    /// For a guest that is offered `offered`: an error where the host lacks some of it.
    pub fn new(offered: &Model, bytes: u32, ram_pages: usize, cpus: usize) -> Result<Translator, Error> {
        let check = match std::env::var("EMU_X86_CHECK").as_deref() {
            Ok("1") => u32::MAX,
            Ok(n) => n.parse().map_err(|_| Error::Unavailable("EMU_X86_CHECK isn't a number".into()))?,
            Err(_) => 0,
        };
        let cache = Cache::new(bytes, ram_pages, cpus).ok_or_else(|| Error::Unavailable("too small a code cache".into()))?;
        let code = CodeMemory::for_cache(&cache)?;
        let area = |_| Area::new(offered).map(|a| Slot { remote: a.remote(), area: Mutex::new(Some(Box::new(a))) });
        Ok(Translator {
            cache,
            code,
            areas: (0..cpus).map(area).collect::<Result<_, _>>()?,
            cpu: HostCpu { count: wanted(), ..HostCpu::default() },
            check,
            copies: Mutex::default(),
        })
    }

    pub fn area(&self, cpu: usize) -> Remote {
        self.areas[cpu].remote.clone()
    }

    /// The vCPU's area, once.
    pub fn take_area(&self, cpu: usize) -> Option<Box<Area>> {
        self.areas[cpu].area.lock().unwrap_or_else(PoisonError::into_inner).take()
    }
}

/// A translator with the vCPUs it has to reach.
#[derive(Clone, Copy)]
pub(crate) struct Code<'a> {
    pub inner: &'a Inner,
    pub translator: &'a Translator,
}

impl Host for Code<'_> {
    fn write(&self, new: NewCode<'_>) {
        self.translator.code.write_block(new);
    }
    fn read(&self, at: u32, into: &mut [u8]) {
        self.translator.code.read(at, into);
    }
    fn copied(&self, id: BlockId, from: Key) {
        if self.translator.check != 0 {
            self.translator.copies.lock().unwrap_or_else(PoisonError::into_inner).insert(id.0, from);
        }
    }
    fn patch(&self, patch: Patch) {
        self.translator.code.patch(patch);
    }
    fn serialize(&self) {
        let _waits = Timed::begun(Wait::Serialize);
        self.translator.code.serialize();
    }
    fn forget(&self, cpu: usize) {
        self.translator.areas[cpu].remote.forget();
    }
    fn clear_write_tags(&self, cpu: usize, frame: u64) {
        self.translator.areas[cpu].remote.clear_write_tags(frame);
    }
    fn poke(&self, cpu: usize) {
        self.inner.mail[cpu].bell.request(request::POKE);
    }
}

/// The cache as the runtime asks it, and the walk for a miss. The vCPU stays inside meanwhile.
struct Found<'a, 'b> {
    code: Code<'a>,
    inside: &'a Inside<'a>,
    bus: RefCell<&'a mut Bus<'b>>,
    /// `Cache::removals` when the block it is in was still found.
    removals: Cell<u64>,
}

impl Blocks for Found<'_, '_> {
    fn point(&self, host: u32) -> Option<(Key, Point)> {
        self.code.translator.cache.point(self.inside, host)
    }
    fn block(&self, host: u32) -> Option<BlockId> {
        self.code.translator.cache.block_at(self.inside, host)
    }

    /// `No` when the access is the interpreter's: it faults, or reaches a device or code, or no entry could allow it. And when somebody wants
    /// this vCPU: a page of code has room for 4,096 accesses that all miss, a millisecond's worth, and no poll (#4837).
    fn fill(&self, area: &mut Area, host: u32, va: u64, access: Access, len: Option<u16>) -> Filled {
        if area.has_requests() {
            return Filled::No;
        }
        let mut bus = self.bus.borrow_mut();
        bus.walk_stored = false;
        let s = area.registers();
        let Some(page) = bus.page_for_area(s, va, access) else { return Filled::No };
        // This very block may be one of them.
        if bus.has_unsettled() {
            return Filled::No;
        }
        let entry = entry(va, current_pcid(s.cr3, s.cr4), page);
        let at = physical(page, va);
        let frame = at & !(PAGE - 1);
        if bus.is_apic(frame) {
            return Filled::No;
        }
        let Some(memory) = bus.memory.page(frame) else { return Filled::No };
        let cache = &self.code.translator.cache;
        let mut writable = page.writable && page.dirty;
        // No block comes from anything else (`Vcpu::make`), so nobody has to know of stores there.
        let watched = writable && bus.memory.is_ram(frame);
        let mut inserted = false;
        if watched {
            writable = cache.allow_writes(frame, || {
                area.insert(va, entry, memory, true);
                inserted = true;
            });
        }
        let write = access.kind == Operation::Write;
        // A page of code, but maybe not its lines.
        let once = watched && !writable && write && len.is_some_and(|len| self.code.allow_once(self.inside, at, len));
        if !watched || !writable && (inserted || !once) {
            area.insert(va, entry, memory, writable);
        }
        bus.counters.let_through += u64::from(once);
        // The access, or the walk, may write to this block's own bytes. The cache takes the block away for that, but nobody
        // watches them any more if another vCPU had it forgotten before.
        if writable && watched || once || bus.walk_stored {
            // Before the question: it is about that moment or a later one.
            let now = cache.removals();
            if now != self.removals.get() {
                if !cache.still_has(self.inside, host) {
                    return Filled::No;
                }
                self.removals.set(now);
            }
        }
        if once {
            bus.counters.beside_code += 1;
            return Filled::Once(memory);
        }
        let filled = writable || !write;
        bus.counters.entries += u64::from(filled);
        if filled { Filled::Entry } else { Filled::No }
    }
}

/// How a checked block did so far.
#[derive(Clone, Copy, Default)]
struct Runs {
    count: u32,
    /// How many of its next runs have the guest's memory to themselves.
    alone: u32,
}

/// So many follow one that another vCPU may have spoiled.
const ALONE: u32 = 16;

/// Translations of a page's code that were out of date before they were done, because other vCPUs keep writing there (#5247). An attempt
/// costs a wait for every vCPU, so after each the interpreter does twice as many instructions of that page before the next: 1, 3, 7 and so
/// on, up to [`REST`]. Fewer wouldn't get the vCPU anywhere, and more would be slow for long once the others stop.
#[derive(Debug, Default)]
struct GivenUp {
    frame: u64,
    /// How many instructions it was the last time, or 0.
    last: u32,
    left: u32,
}

const REST: u32 = 63;

impl GivenUp {
    fn again(&mut self, frame: u64) {
        let last = if self.frame == frame { self.last } else { 0 };
        let next = (last * 2 + 1).min(REST);
        *self = GivenUp { frame, last: next, left: next };
    }

    /// A translation of the page's code was up to date.
    fn over(&mut self, frame: u64) {
        if self.frame == frame {
            *self = GivenUp::default();
        }
    }

    /// Whether the interpreter does the next instruction, if that has no block.
    fn rests(&mut self, frame: u64) -> bool {
        let rests = self.left != 0 && self.frame == frame;
        self.left -= u32::from(rests);
        rests
    }
}

/// What a vCPU keeps for translated code.
#[derive(Default)]
pub(crate) struct Ahead {
    given_up: GivenUp,
    /// The exit it last left through, to be linked to the block that is found for it.
    from: Option<(BlockId, u16)>,
    /// Links to blocks that are too new for one, and how often each was taken.
    links: Vec<(Link, u32)>,
    /// Where a check for several accesses failed: the block without any goes on there.
    alone: Option<u64>,
    /// It left for want of a block, so the area has no way to the next one.
    missed: bool,
    /// The last instruction was the interpreter's. Those come in runs, so the next one's name is looked up before a block's.
    interpreted: bool,
    /// Where the interpreter goes on after an access that a block was left for.
    behind: Option<u64>,
    /// Where the links of the last copy's original lead, and those that are to be followed.
    ways: Vec<Way>,
    queue: Vec<(BlockId, Way)>,
    unit: Unit,
    moves: Moves,
    /// The guest's bytes for it.
    source: Bytes,
    made: u64,
    /// The blocks that ran while they are checked.
    checked: HashMap<u32, Runs>,
    pub checks: Checks,
    /// Whose view the area has.
    pcid: Option<u16>,
    /// `Cache::removals` before the last block was looked up.
    removals: u64,
}

impl Ahead {
    /// There is a new block.
    fn made_one(&mut self, code: Code<'_>) {
        self.made += 1;
        if self.made.is_multiple_of(RETIRE_EVERY) {
            code.translator.cache.retire(RETIRE, &code);
        }
    }
}

struct Bytes([u8; SOURCE]);

impl Default for Bytes {
    fn default() -> Self {
        Bytes([0; SOURCE])
    }
}

/// Whether blocks do all that this state asks for. They know nothing of a single step, breakpoints, or an instruction
/// that holds interrupts back. RF is about breakpoints alone.
fn suits(s: &CpuState) -> bool {
    s.rflags & rflags::TF == 0
        && s.dr[7] & DR7_ENABLED == 0
        && !s.blocked.after_sti
        && !s.blocked.after_mov_ss
        && (s.code_size() == CodeSize::Bits64 || s.code_size() == CodeSize::Bits32 && s.cpl() == 3 && s.code_mode().has(CodeMode::FLAT))
}

/// Where the block at RIP comes from.
struct Place {
    key: Key,
    entry: Entry,
}

enum Made {
    Block,
    /// The instruction there is one for the interpreter.
    Never,
    /// Its bytes changed meanwhile.
    Changed,
    /// They aren't in RAM, or there is no place for it.
    NotNow,
}

impl Vcpu<'_> {
    /// Runs blocks from RIP on, until one asks for something that the loop has to see to.
    pub(crate) fn translated(&mut self, code: Code<'_>) -> Result<(), Stop> {
        self.bus.limit_known();
        self.pass_on();
        if !suits(self.regs.get()) {
            self.because(Why::State);
            return self.interpret();
        }
        // The next instruction turns it off (SDM 3B, 19.3.1.1), and blocks don't. An IRET leaves it on, after a page fault say.
        if self.regs.get().rflags & rflags::RF != 0 {
            self.regs.get_mut().rflags &= !rflags::RF;
        }
        let first = std::mem::take(&mut self.ahead.interpreted);
        let behind = self.ahead.behind.take() == Some(self.regs.get().rip);
        // Most often it has been here before.
        if first && let Some(left) = self.start_known(code) {
            return self.go_on(code, left);
        }
        // Its bytes are compared each time.
        if first && let Some(plain) = self.decoded.refused(self.regs.get(), &mut self.bus) {
            self.because(Why::Alone);
            return self.known(plain, behind);
        }
        self.because(Why::NoPlace);
        let Some(place) = self.place() else { return self.interpret() };
        // The block that was left goes on over this instruction, so another one from here on would have nothing new. A guest that does one
        // device access after the other would have one made for each.
        if behind
            && self.bus.inside.as_ref().is_none_or(|i| code.translator.cache.find(i, &place.key).is_none())
            && let Some(plain) = self.decoded.early(self.regs.get(), &mut self.bus)
        {
            self.because(Why::Behind);
            return self.known(plain, true);
        }
        let block = match self.find(code, &place, !first) {
            Ok(block) => block,
            Err(Some(plain)) => {
                self.because(Why::Alone);
                return self.known(plain, false);
            }
            Err(None) => return self.interpret(),
        };
        if code.translator.check != 0 {
            return self.checked(code, block, &place);
        }
        let Registers::Area(area) = &mut self.regs else { unreachable!("a translator has areas") };
        if (std::mem::take(&mut self.ahead.missed) || first)
            && let Some(id) = self.bus.inside.as_ref().and_then(|i| code.translator.cache.page_of(i, block))
        {
            enter_page(area, &place, id, block);
        }
        if let Some((from, exit)) = self.ahead.from.take() {
            self.link(code, Link { from, exit, to: block.id() });
        }
        let left = self.start(code, block);
        self.go_on(code, left)
    }

    /// Has an exit go straight to its block from now on, or from when there are more of them ([`Cache::link`]), or it was taken often: a
    /// loop goes round through the exit until then.
    fn link(&mut self, code: Code<'_>, link: Link) {
        let cache = &code.translator.cache;
        let linked = cache.link(link, &code);
        let waiting = &mut self.ahead.links;
        if linked != Linked::Later {
            // It may have waited here: another vCPU's `link_all` was good for it too.
            waiting.retain(|(l, _)| *l != link);
            return;
        }
        let taken = match waiting.iter_mut().find(|(l, _)| *l == link) {
            Some((_, taken)) => {
                *taken += 1;
                *taken
            }
            None => {
                waiting.push((link, 1));
                1
            }
        };
        if let Some(count) = &mut self.count
            && taken > 1
        {
            count.leaves("at an exit whose link waits");
        }
        if waiting.len() >= LINKS || taken >= TAKEN {
            let links: Vec<Link> = waiting.drain(..).map(|(l, _)| l).collect();
            cache.link_all(&links, &code);
        }
    }

    /// Sees to what blocks were left for.
    fn go_on(&mut self, code: Code<'_>, left: Left) -> Result<(), Stop> {
        if let Some(count) = &mut self.count {
            let (how, why) = match &left {
                Left::Miss { .. } => ("for an access", Why::Miss),
                Left::Interpret => ("for the interpreter", Why::Asked),
                Left::NoBlock { from: Some(_) } => ("at an exit without a link", Why::default()),
                Left::NoBlock { from: None } => ("at an address the jump cache doesn't have", Why::default()),
                Left::Alone { .. } => ("for the block without groups", Why::default()),
                Left::Request => ("for a request", Why::default()),
                Left::Exception(_) => ("at an exception", Why::default()),
            };
            count.why = why;
            count.leaves(how);
            if let (Left::NoBlock { from: None }, Registers::Area(area)) = (&left, &self.regs) {
                let s = area.registers();
                count.leaves(area.why_no_jump(s.rip, s.code_mode()));
            }
        }
        match left {
            Left::Miss { .. } => {
                let at = self.regs.get().rip;
                let done = self.interpret();
                self.go_behind(at);
                done
            }
            Left::Interpret => {
                self.renew_beyond(code);
                self.interpret()
            }
            Left::NoBlock { from } => {
                (self.ahead.from, self.ahead.missed) = (from, true);
                Ok(())
            }
            Left::Alone { from } => {
                self.ahead.from = from;
                self.without_groups()
            }
            Left::Request => Ok(()),
            Left::Exception(e) => deliver(self.regs.get_mut(), &mut self.bus, Event::Exception(e)),
        }
    }

    /// The next block is the one for RIP in which each access has its own check. No jump finds that one, so it is found by the exit or here.
    fn without_groups(&mut self) -> Result<(), Stop> {
        self.ahead.alone = Some(self.regs.get().rip);
        Ok(())
    }

    fn start(&mut self, code: Code<'_>, block: Block) -> Left {
        let inside = self.bus.inside.take().expect("the loop goes in");
        let left = self.start_inside(code, &inside, block);
        self.bus.inside = Some(inside);
        self.bus.settle();
        left
    }

    /// From the block that the jump cache has for RIP, if it has one. Finding it says nothing about `Cache::removals`, which stays
    /// as it was.
    fn start_known(&mut self, code: Code<'_>) -> Option<Left> {
        if code.translator.check != 0 {
            return None;
        }
        let inside = self.bus.inside.take().expect("the loop goes in");
        let left = self.enter(code, &inside, |area, found| area.run_known(&code.translator.code, &code.inner.memory, found));
        self.bus.inside = Some(inside);
        self.bus.settle();
        left
    }

    fn start_inside(&mut self, code: Code<'_>, inside: &Inside<'_>, block: Block) -> Left {
        self.enter(code, inside, |area, found| area.run(&code.translator.code, &code.inner.memory, found, block))
    }

    fn enter<T>(&mut self, code: Code<'_>, inside: &Inside<'_>, run: impl FnOnce(&mut Area, &Found<'_, '_>) -> T) -> T {
        let Registers::Area(area) = &mut self.regs else { unreachable!("a translator has areas") };
        self.bus.counters.entries += 1;
        let before = self.bus.counters.spent.enter(Part::Running);
        // What comes from now on sets a bit in the request word.
        area.hold_interrupt(self.bus.irq.may_have());
        let found = Found { code, inside, bus: RefCell::new(&mut self.bus), removals: Cell::new(self.ahead.removals) };
        let left = run(area, &found);
        code.translator.cache.store_is_over(inside);
        self.bus.counters.spent.leave(before);
        left
    }

    /// One block, compared with what the interpreter makes of it. It leaves at its end: nothing leads out of it.
    ///
    /// Another vCPU's store between the two looks like a mistake. So with several, one that differs is only counted, and the block's
    /// next runs keep the others out: they have to agree.
    #[cold]
    fn checked(&mut self, code: Code<'_>, block: Block, place: &Place) -> Result<(), Stop> {
        let Registers::Area(area) = &mut self.regs else { unreachable!("a translator has areas") };
        area.reset_returns();
        // A block whose instruction goes on in the next page looks for that page's number.
        if let Some(id) = self.bus.inside.as_ref().and_then(|i| code.translator.cache.page_of(i, block)) {
            area.set_page(&place.key, place.entry, id);
        }
        let runs = self.ahead.checked.entry(block.id().0).or_default();
        let check = runs.count < code.translator.check;
        let alone = check && runs.alone != 0;
        runs.count = runs.count.saturating_add(1);
        runs.alone -= u32::from(alone);
        // It is out of the bus's hands meanwhile: it stays inside, or `block` might not be there afterwards.
        let inside = self.bus.inside.take().expect("the loop goes in");
        let ran = if alone {
            drop(inside);
            let mut stopped = code.inner.grace.exclusive(Some(self.bus.cpu), &|c| code.poke(c));
            let inside = stopped.enter().expect("a vCPU's step");
            // Unless it went away before the others stopped.
            let block = code.translator.cache.find(&inside, &place.key);
            let ran = block.and_then(|block| self.compared(code, &inside, block, true));
            drop(inside);
            drop(stopped);
            self.bus.enter();
            ran
        } else {
            let ran = self.compared(code, &inside, block, check);
            self.bus.inside = Some(inside);
            ran
        };
        self.bus.settle();
        let Some((left, verdict)) = ran else { return Ok(()) };
        if let Some(verdict) = &verdict {
            self.ahead.checks.add(verdict);
            self.bus.counters.checked += 1;
            if let Verdict::Partly(why) = verdict {
                self.bus.counters.checked_in_part += 1;
                self.bus.counters.in_part[*why as usize] += 1;
            }
        }
        if let Some(Verdict::Wrong(wrong)) = &verdict {
            assert!(!alone && code.inner.mail.len() > 1, "{wrong}");
            self.bus.counters.rechecked += 1;
            self.ahead.checked.entry(block.id().0).or_default().alone = ALONE;
        }
        match left {
            Left::Interpret => {
                self.renew_beyond(code);
                self.interpret()
            }
            Left::Miss { .. } => self.interpret(),
            Left::Exception(e) => deliver(self.regs.get_mut(), &mut self.bus, Event::Exception(e)),
            Left::Alone { .. } => self.without_groups(),
            Left::NoBlock { .. } | Left::Request => Ok(()),
        }
    }

    /// Runs `block`, and says whether it did what the interpreter does, if that is to be checked. `None` when it wasn't run, as it may
    /// be gone.
    fn compared(&mut self, code: Code<'_>, inside: &Inside<'_>, block: Block, check: bool) -> Option<(Left, Option<Verdict>)> {
        let trace = check.then(|| Trace::new(self.regs.get(), &mut self.bus));
        // It may have found that a page is another one by now.
        self.pass_on();
        if self.bus.has_unsettled() {
            return None;
        }
        let pc = self.regs.get().rip;
        let left = self.start_inside(code, inside, block);
        let verdict = trace.map(|t| match t.compare(self.regs.get(), self.bus.memory, &left) {
            Verdict::Wrong(wrong) => Verdict::Wrong(format!("{wrong}\n{}", self.shown(code, inside, block, pc, t.fault()))),
            verdict => verdict,
        });
        Some((left, verdict))
    }

    /// What tells a stale TLB entry from a block that is at the wrong address, for a report. `pc` is where the vCPU was as `block` began,
    /// and `fault` the access that stopped the interpreter.
    fn shown(&mut self, code: Code<'_>, inside: &Inside<'_>, block: Block, pc: u64, fault: Option<(u64, Exception)>) -> String {
        let Registers::Area(area) = &self.regs else { unreachable!("a translator has areas") };
        let s = area.registers();
        let cache = &code.translator.cache;
        let mut text = match cache.key_at(inside, block.entry()) {
            Some(key) => format!("block {} at {:x} is of {key:x?}", block.id().0, block.entry()),
            None => format!("no block is at {:x}, where block {} was", block.entry(), block.id().0),
        };
        let copies = code.translator.copies.lock().unwrap_or_else(PoisonError::into_inner);
        text += &copies.get(&block.id().0).map_or(", generated".into(), |from| format!(", a copy of {from:x?}"));
        if !cache.still_has(inside, block.entry()) {
            text += ", forgotten by now";
        }
        text += &format!("\nthe interpreter's fault: {fault:x?}\nthe last invalidation: {:x?}", self.bus.last_dropped());
        for (what, va) in [("the block", Some(pc)), ("the fault", fault.map(|f| f.0))] {
            if let Some(va) = va {
                text += &format!("\n{what}'s page, {va:x}: {}; generated code's TLB: {}", self.bus.shown(s, va), area.shown(va));
            }
        }
        text
    }

    /// Does to the area's TLB what instructions and exceptions did to the interpreter's.
    fn pass_on(&mut self) {
        let Registers::Area(area) = &mut self.regs else { return };
        for what in self.bus.flushes.drain(..) {
            area.flush(what);
        }
        let s = area.registers();
        let pcid = current_pcid(s.cr3, s.cr4);
        if self.ahead.pcid != Some(pcid) {
            self.ahead.pcid = Some(pcid);
            area.select(pcid);
        }
    }

    /// The page RIP is in, as a fetch finds it. `None` where the fetch fails, or finds a device.
    fn place(&mut self) -> Option<Place> {
        let s = self.regs.get();
        let mode = s.code_mode();
        if mode.has(CodeMode::ALIGN) {
            return None;
        }
        let page = self.bus.code_page(s, s.rip)?;
        let at = physical(page, s.rip);
        let alone = self.ahead.alone.take() == Some(s.rip);
        let mode = if alone { CodeMode(mode.0 | CodeMode::ALONE) } else { mode };
        let key = Key { pc: s.rip, frame: at & !(PAGE - 1), mode };
        Some(Place { key, entry: entry(s.rip, current_pcid(s.cr3, s.cr4), page) })
    }

    /// The block for `place`, made now if there is none. Without one the interpreter goes first, with the instruction if it is
    /// known; `ask` is whether to look that up.
    fn find(&mut self, code: Code<'_>, place: &Place, ask: bool) -> Result<Block, Option<Plain>> {
        self.bus.counters.lookups += 1;
        let cache = &code.translator.cache;
        self.ahead.removals = cache.removals();
        if let Some(block) = self.bus.inside.as_ref().and_then(|i| cache.find(i, &place.key)) {
            return Ok(block);
        }
        if ask && let Some(plain) = self.decoded.refused(self.regs.get(), &mut self.bus) {
            return Err(Some(plain));
        }
        if self.ahead.given_up.rests(place.key.frame) {
            return Err(None);
        }
        let before = self.bus.counters.spent.enter(Part::Translating);
        let copied = self.bus.inside.as_ref().map_or(Copied::Nothing, |i| cache.copy_ways(i, &place.key, &code, &mut self.ahead.ways));
        if let Copied::Block(block) = copied {
            let counters = &mut self.bus.counters;
            (counters.copied, counters.blocks) = (counters.copied + 1, counters.blocks + 1);
            self.ahead.made_one(code);
            self.copy_ahead(code, block.id());
            self.bus.counters.spent.leave(before);
            return Ok(block);
        }
        self.bus.counters.unfit += u64::from(copied == Copied::Unfit);
        let made = self.make(code, &place.key);
        self.bus.counters.spent.leave(before);
        match made {
            Made::Block => {}
            Made::Never => {
                self.bus.counters.refused += 1;
                self.decoded.refuse(self.regs.get(), &mut self.bus);
                return Err(None);
            }
            Made::Changed => {
                self.ahead.given_up.again(place.key.frame);
                return Err(None);
            }
            Made::NotNow => return Err(None),
        }
        // It went out for that, and what others did meanwhile may have taken the block away again.
        self.ahead.removals = cache.removals();
        let block = self.bus.inside.as_ref().and_then(|i| cache.find(i, &place.key));
        match block {
            Some(_) => self.ahead.given_up.over(place.key.frame),
            None => self.ahead.given_up.again(place.key.frame),
        }
        block.ok_or(None)
    }

    /// Copies the blocks that the last copy's original is linked to as well, and those that theirs are, and links them: another address
    /// space's program went that way. Each would be left for and looked up otherwise.
    ///
    /// In another page it is a guess, as another one may be mapped there. That block is found by nobody, and a link to it arrives where the
    /// page's number is compared.
    fn copy_ahead(&mut self, code: Code<'_>, first: BlockId) {
        let Registers::Area(area) = &self.regs else { unreachable!("a translator has areas") };
        let inside = self.bus.inside.as_ref().expect("the loop goes in");
        let (cache, ahead) = (&code.translator.cache, &mut self.ahead);
        let mut queue = std::mem::take(&mut ahead.queue);
        queue.clear();
        queue.extend(ahead.ways.drain(..).map(|way| (first, way)));
        let (mut made, mut at) = (0, 0);
        // Nobody waits for it: not an interrupt, and not who wants every vCPU to stop.
        while made < AHEAD
            && !area.has_requests()
            && let Some(&(from, way)) = queue.get(at)
        {
            at += 1;
            let to = match cache.find(inside, &way.key) {
                Some(block) => block.id(),
                None => {
                    let Copied::Block(block) = cache.copy_ways(inside, &way.key, &code, &mut ahead.ways) else { continue };
                    made += 1;
                    ahead.made_one(code);
                    queue.extend(ahead.ways.drain(..).map(|way| (block.id(), way)));
                    block.id()
                }
            };
            ahead.links.push((Link { from, exit: way.exit, to }, 0));
        }
        ahead.queue = queue;
        let counters = &mut self.bus.counters;
        (counters.copied, counters.blocks) = (counters.copied + made, counters.blocks + made);
        if ahead.links.len() >= LINKS {
            let links: Vec<Link> = ahead.links.drain(..).map(|(l, _)| l).collect();
            cache.link_all(&links, &code);
        }
    }

    /// Translates the block at `key`, if that is in RAM. Code in mapped host memory is the interpreter's: whoever else has that memory,
    /// as the renderer does, writes there without telling anyone, and so vCPUs' stores there needn't be watched either.
    fn make(&mut self, code: Code<'_>, key: &Key) -> Made {
        if !self.bus.memory.is_ram(key.frame) {
            // Not `Never`, which is about the instruction: RAM may be at this address next.
            return Made::NotNow;
        }
        let (cache, grace) = (&code.translator.cache, &code.inner.grace);
        let from = key.pc & (PAGE - 1);
        let most = SOURCE.min((PAGE - from) as usize);
        let mut len = FIRST.min(most);
        let beyond = self.beyond(code, key, most);
        let ahead = &mut self.ahead;
        self.bus.outside(|bus| {
            let cpu = Some(bus.cpu);
            loop {
                let (first, last) = (from >> 6, (from + len as u64 - 1) >> 6);
                let lines = u64::MAX >> (63 - (last - first)) << first;
                let (watched, page) = cache.watch_for(key, lines);
                let source = watched.clear(cache, grace, cpu, &code).wait(cache, &code);
                let bytes = &mut ahead.source.0[..len];
                if !bus.memory.read(key.frame + from, bytes) {
                    return Made::NotNow;
                }
                let (host_cpu, number, decodes) = (code.translator.cpu, page.map(|id| id.0), code.inner.decodes);
                let (unit, moves) = (&mut ahead.unit, &mut ahead.moves);
                let mut made = generate_movable(host_cpu, decodes, key, number, bytes, unit, moves);
                let across = beyond.as_ref().filter(|_| made.is_err());
                if let Some((_, page, host, next)) = across {
                    let beyond = Beyond { number: page.0, host: *host, bytes: next };
                    made = generate_across(host_cpu, decodes, key, number, bytes, beyond, unit, moves);
                }
                // The first instruction, which it couldn't translate, was all there, or the next page's part was too.
                if made.is_err() {
                    return Made::Never;
                }
                // It may have stopped because the bytes did: at their end, or at an instruction that goes on after it.
                if len < most && usize::from(unit.source_len()) + MAX_LEN > len {
                    len = most;
                    continue;
                }
                let published = match across {
                    Some((next, id, ..)) => cache.publish_across(&source, key, page, (next, *id), unit, &code),
                    None => cache.publish(&source, key, page, unit, Some(moves), &code),
                };
                match published {
                    Ok(_) => break,
                    Err(Refused::Full(seen)) => {
                        // Nobody is in there, and whoever comes back forgets the way first. Of several vCPUs that found
                        // it full, one makes room.
                        let stopped = grace.exclusive(cpu, &|c| code.poke(c));
                        bus.counters.evictions += u64::from(!cache.evict(&stopped, seen, &code).gone().is_empty());
                    }
                    Err(Refused::Changed) => return Made::Changed,
                    Err(Refused::Broken) => return Made::NotNow,
                }
            }
            bus.counters.blocks += 1;
            ahead.made_one(code);
            Made::Block
        })
    }

    /// For an instruction at RIP that goes on in the next page: where, that page's number, where it is in the host, and its first bytes.
    /// `None` for another one, and where the fetch fails or isn't from RAM: that is the interpreter's.
    fn beyond(&mut self, code: Code<'_>, key: &Key, len: usize) -> Option<(Key, PageId, u64, [u8; MAX_LEN])> {
        let mode = if key.mode.size() == CodeSize::Bits32 { Mode::Bits32 } else { Mode::Bits64 };
        let mut bytes = [0; MAX_LEN];
        let first = bytes.get_mut(..len).filter(|_| len < MAX_LEN)?;
        // The guest's CPU fetches from the next page only if it has to, and so does this. The bytes are read again once they are watched.
        if !self.bus.memory.read(key.frame + (key.pc & (PAGE - 1)), first)
            || !matches!(emu_x86dec::decode(code.inner.decodes, mode, first, key.pc), Err(Fault::NeedMore))
        {
            return None;
        }
        let next = key.pc.wrapping_add(len as u64);
        let page = self.bus.code_page(self.regs.get(), next)?;
        let frame = physical(page, next) & !(PAGE - 1);
        let host = self.bus.memory.words(frame)?.as_ptr().addr() as u64;
        self.bus.memory.read(frame, &mut bytes).then_some(())?;
        let next = Key { pc: next, frame, mode: key.mode };
        Some((next, code.translator.cache.page(&next)?, host, bytes))
    }

    /// A block whose instruction goes on in the next page leaves for the interpreter unless the area has that page's number. Another
    /// page in the same place, or the same one under another mode, takes it, and nothing else need bring it back: jumps to a page
    /// that was put aside work. So the number goes back before the interpreter does the instruction.
    fn renew_beyond(&mut self, code: Code<'_>) {
        let s = self.regs.get();
        let (rip, mode) = (s.rip, s.code_mode());
        let room = (PAGE - (rip & (PAGE - 1))) as usize;
        if room >= MAX_LEN {
            return;
        }
        let Some(page) = self.bus.code_page(self.regs.get(), rip) else { return };
        let key = Key { pc: rip, frame: physical(page, rip) & !(PAGE - 1), mode };
        let Some((next, id, ..)) = self.beyond(code, &key, room) else { return };
        let Some(page) = self.bus.code_page(self.regs.get(), next.pc) else { return };
        let s = self.regs.get();
        let entry = entry(next.pc, current_pcid(s.cr3, s.cr4), page);
        if let Registers::Area(area) = &mut self.regs {
            area.set_page(&next, entry, id);
        }
    }

    /// The interpreter's instruction, and then what it changed in the area.
    fn interpret(&mut self) -> Result<(), Stop> {
        (self.ahead.from, self.ahead.missed, self.ahead.interpreted) = (None, false, true);
        self.ahead.alone = None;
        self.instruction()
    }

    /// The same for one that is decoded. `behind`: it follows an access that a block was left for.
    fn known(&mut self, plain: Plain, behind: bool) -> Result<(), Stop> {
        (self.ahead.from, self.ahead.missed, self.ahead.interpreted) = (None, false, true);
        let at = self.regs.get().rip;
        let done = self.plain(plain);
        if behind {
            self.go_behind(at);
        }
        done
    }

    /// Notes where the interpreter goes on after the instruction at `at`, unless that has faulted or jumped. For one that repeats that is
    /// `at` again.
    fn go_behind(&mut self, at: u64) {
        let next = self.regs.get().rip;
        self.ahead.behind = (next.wrapping_sub(at) <= MAX_LEN as u64).then_some(next);
    }
}

/// Lets linked blocks and indirect jumps go to `block`.
fn enter_page(area: &mut Area, place: &Place, id: PageId, block: Block) {
    area.set_page(&place.key, place.entry, id);
    area.set_jump(&place.key, block);
}

#[cfg(all(test, target_os = "linux", target_arch = "x86_64"))]
mod tests {
    use std::sync::Arc;

    use emu_hvf::{GuestRam, RamRange};
    use emu_x86cpu::{Segment, efer, seg};
    use emu_x86interp::{Env, Flush};
    use emu_x86walk::{ACCESSED, By, DIRTY, PAGE_SIZE, PRESENT, USER, WRITABLE};

    use super::*;
    use crate::Machine;
    use crate::mmu::tests::{ROOT, Rig, TABLE, kernel};

    /// The interpreter reads other bytes than the block was made from, as if that were wrong.
    #[test]
    fn a_wrong_block_is_found_with_several_vcpus() {
        const AT: u64 = 0x8_0000;
        let mut r = Rig::new(2);
        r.inner.translator =
            Some(Translator { check: u32::MAX, ..Translator::new(r.inner.decodes, 1 << 20, 256, 2).expect("a translator") });
        // mov eax, 1; ret
        assert!(r.inner.memory.write(AT, &[0xb8, 1, 0, 0, 0, 0xc3]));
        let mut cpu = Vcpu::new(&r.inner, 0, &r.devices, kernel());
        cpu.bus.enter();
        let code = r.inner.code().expect("a translator");
        let run = |cpu: &mut Vcpu<'_>| {
            let s = cpu.regs.get_mut();
            (s.rip, s.gpr[4]) = (AT, 0x9_0800);
            assert!(cpu.translated(code).is_ok());
            cpu.bus.counters.rechecked
        };
        // The first miss is the interpreter's.
        assert_eq!((0..4).map(|_| run(&mut cpu)).max(), Some(0));
        // Behind the cache's back.
        assert!(r.inner.memory.write(AT + 1, &[2]));
        assert_eq!(run(&mut cpu), 1, "another vCPU may have done that");
        let again = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(&mut cpu)));
        let said = again.expect_err("nobody else ran");
        assert!(said.downcast_ref::<String>().is_some_and(|s| s.contains("register 0: 2 interpreted, 1 generated")), "{said:?}");
    }

    /// One check stands for the block's first and last access, and pages that share its set push its page out in between. Generated code then stops at
    /// the last one with everything before it done, which is no mistake.
    #[test]
    fn a_checked_block_may_lose_the_page_of_a_group() {
        const AT: u64 = 0x8_0000;
        const DATA: u64 = 0x9_1000;
        const APART: u64 = 4 << 20;
        let mut r = Rig::new(1);
        r.inner.translator =
            Some(Translator { check: u32::MAX, ..Translator::new(r.inner.decodes, 1 << 20, 256, 1).expect("a translator") });
        // The first 2 MiB again, every 4 MiB.
        (1..17).for_each(|n| assert!(r.inner.memory.write(0x3000 + 16 * n, &(TABLE | PRESENT | WRITABLE | USER).to_le_bytes())));
        // add rax, [rbx]; add rcx, [rsi]; add [rbx + 8], rax; ret
        assert!(r.inner.memory.write(AT, &[0x48, 3, 3, 0x48, 3, 0x0e, 0x48, 1, 0x43, 8, 0xc3]));
        assert!(r.inner.memory.write(DATA, &[7]));
        let mut cpu = Vcpu::new(&r.inner, 0, &r.devices, kernel());
        cpu.bus.enter();
        let code = r.inner.code().expect("a translator");
        for n in 0..1000 {
            let s = cpu.regs.get_mut();
            (s.rip, s.gpr[0], s.gpr[4]) = (AT, n, 0x9_0800);
            (s.gpr[3], s.gpr[6]) = (DATA, DATA + APART * (1 + n % 16));
            // To its end, in several steps.
            while (AT..AT + 11).contains(&cpu.regs.get().rip) {
                assert!(cpu.translated(code).is_ok());
            }
            assert_eq!(cpu.regs.get().gpr[0], n + 7);
        }
        let Registers::Area(area) = &cpu.regs else { unreachable!("a translator has areas") };
        assert!(area.unmade() > 100, "{} of 1000", area.unmade());
        let c = &cpu.bus.counters;
        assert!(c.checked > 1000 && (c.checked_in_part, c.rechecked) == (0, 0), "{c:?}");
    }

    /// An access that an earlier one has checked for is compared like any other. The interpreter reads another displacement than the block has.
    #[test]
    fn a_wrong_access_of_a_group_is_found() {
        const AT: u64 = 0x8_0000;
        const DATA: u64 = 0x9_1000;
        let mut r = Rig::new(1);
        r.inner.translator =
            Some(Translator { check: u32::MAX, ..Translator::new(r.inner.decodes, 1 << 20, 256, 1).expect("a translator") });
        // mov rax, [rsi]; mov rcx, [rsi + 8]; ret
        assert!(r.inner.memory.write(AT, &[0x48, 0x8b, 6, 0x48, 0x8b, 0x4e, 8, 0xc3]));
        assert!(r.inner.memory.write(DATA, &[1, 0, 0, 0, 0, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 3]));
        let mut cpu = Vcpu::new(&r.inner, 0, &r.devices, kernel());
        cpu.bus.enter();
        let code = r.inner.code().expect("a translator");
        let run = |cpu: &mut Vcpu<'_>| {
            let s = cpu.regs.get_mut();
            (s.rip, s.gpr[4], s.gpr[6]) = (AT, 0x9_0800, DATA);
            assert!(cpu.translated(code).is_ok());
        };
        (0..4).for_each(|_| run(&mut cpu));
        assert_eq!(cpu.regs.get().gpr[1], 2);
        // Behind the cache's back.
        assert!(r.inner.memory.write(AT + 6, &[16]));
        let wrong = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(&mut cpu)));
        let said = wrong.expect_err("it reads another word");
        assert!(said.downcast_ref::<String>().is_some_and(|s| s.contains("register 1: 3 interpreted, 2 generated")), "{said:?}");
    }

    /// Another vCPU has changed the page's entry in memory, and its `invlpg` here is still to come: both may use the page until then. When
    /// only generated code goes on after that, it is a mistake.
    #[test]
    fn a_checked_block_may_use_a_page_until_its_invlpg() {
        const AT: u64 = 0x8_0000;
        const DATA: u64 = 0x9_1000;
        let mut r = Rig::new(1);
        r.inner.translator =
            Some(Translator { check: u32::MAX, ..Translator::new(r.inner.decodes, 1 << 20, 256, 1).expect("a translator") });
        // mov eax, [rsi]; ret
        assert!(r.inner.memory.write(AT, &[0x8b, 0x06, 0xc3]));
        assert!(r.inner.memory.write(DATA, &[7]));
        let entry_at = TABLE + (DATA >> 12) * 8;
        // Accessed before, so that no walk has to set the bit.
        assert!(r.inner.memory.write(entry_at, &(DATA | PRESENT | WRITABLE | USER | ACCESSED).to_le_bytes()));
        let mut cpu = Vcpu::new(&r.inner, 0, &r.devices, kernel());
        cpu.bus.enter();
        let code = r.inner.code().expect("a translator");
        let run = |cpu: &mut Vcpu<'_>, from: u64| {
            let s = cpu.regs.get_mut();
            (s.rip, s.gpr[0], s.gpr[4], s.gpr[6]) = (AT, 1, 0x9_0800, from);
            assert!(cpu.translated(code).is_ok());
            let s = cpu.regs.get_mut();
            (s.rip, s.gpr[0])
        };
        // The first misses are the interpreter's.
        for _ in 0..4 {
            run(&mut cpu, 0x9_2000);
        }
        assert_eq!(run(&mut cpu, 0x9_2000), (0, 0));
        cpu.regs.get_mut().rip = AT;
        let place = cpu.place().expect("mapped");
        let block = cpu.find(code, &place, false).ok().expect("a block").entry;
        // As generated code finds the page when the interpreter, just before it, found none.
        let inside = cpu.bus.inside.take().expect("it went in");
        {
            let Registers::Area(area) = &mut cpu.regs else { unreachable!("a translator has areas") };
            let found = Found { code, inside: &inside, bus: RefCell::new(&mut cpu.bus), removals: Cell::new(cpu.ahead.removals) };
            assert!(matches!(found.fill(area, block, DATA, Access { kind: Operation::Read, by: By::Supervisor }, None), Filled::Entry));
        }
        cpu.bus.inside = Some(inside);
        assert!(r.inner.memory.write(entry_at, &[0; 8]));
        assert_eq!(run(&mut cpu, DATA), (0, 7));
        // It would have lost the page to others that need its slot.
        cpu.bus.tlb.flush(Flush::All);
        assert_eq!(run(&mut cpu, DATA), (0, 7));

        // An `invlpg` that generated code's TLB never hears of.
        let s = cpu.regs.get_mut().clone();
        Env::flush(&mut cpu.bus, &s, Flush::Page { va: DATA, pcid: 0 });
        cpu.bus.flushes.clear();
        let missed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(&mut cpu, DATA)));
        let said = missed.expect_err("a page that was dropped is used");
        assert!(said.downcast_ref::<String>().is_some_and(|s| s.contains("went where the interpreter didn't")), "{said:?}");
    }

    /// A block that is found where nothing is mapped any more: a mistake from this vCPU's `invlpg` on, and not before.
    #[test]
    fn a_block_at_an_address_that_is_not_mapped_is_a_mistake() {
        const AT: u64 = 0x8_0000;
        const ALIAS: u64 = 0x9_1000;
        let mut r = Rig::new(1);
        r.inner.translator =
            Some(Translator { check: u32::MAX, ..Translator::new(r.inner.decodes, 1 << 20, 256, 1).expect("a translator") });
        // mov eax, 7; ret
        assert!(r.inner.memory.write(AT, &[0xb8, 7, 0, 0, 0, 0xc3]));
        let entry_at = TABLE + (ALIAS >> 12) * 8;
        assert!(r.inner.memory.write(entry_at, &(AT | PRESENT | WRITABLE | USER | ACCESSED).to_le_bytes()));
        let mut cpu = Vcpu::new(&r.inner, 0, &r.devices, kernel());
        cpu.bus.enter();
        let code = r.inner.code().expect("a translator");
        cpu.regs.get_mut().rip = ALIAS;
        let place = cpu.place().expect("mapped");
        let block = cpu.find(code, &place, false).ok().expect("a block");
        // As if a lookup had found it.
        let run = |cpu: &mut Vcpu<'_>| {
            let s = cpu.regs.get_mut();
            (s.rip, s.gpr[0], s.gpr[4]) = (ALIAS, 0, 0x9_0800);
            assert!(cpu.checked(code, block, &place).is_ok());
            cpu.regs.get_mut().gpr[0]
        };
        // The interpreter's TLB may lose it at any time.
        for _ in 0..2 {
            assert_eq!(run(&mut cpu), 7);
            cpu.bus.tlb.flush(Flush::All);
        }
        assert!(r.inner.memory.write(entry_at, &[0; 8]));
        assert_eq!(run(&mut cpu), 7);

        let s = cpu.regs.get_mut().clone();
        Env::flush(&mut cpu.bus, &s, Flush::Page { va: ALIAS, pcid: 0 });
        cpu.pass_on();
        let missed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(&mut cpu)));
        let said = missed.expect_err("nothing is mapped there");
        let said = said.downcast_ref::<String>().expect("a report");
        for part in
            ["went where the interpreter didn't", "is of Key { pc: 91000", "the block's page, 91000", "known: nothing", "Page { va: 91000"]
        {
            assert!(said.contains(part), "{part} isn't in: {said}");
        }
        assert!(!said.contains("forgotten"), "it is there: {said}");
    }

    /// The same for a copy, whose report says what it is of.
    #[test]
    fn a_copy_at_an_address_that_is_not_mapped_is_a_mistake() {
        const AT: u64 = 0x8_0000;
        // By the second and the third entry of the top table, which lead where the first does: only a block above 4 GiB can be moved.
        const HERE: u64 = (1 << 39) + AT;
        const THERE: u64 = (2 << 39) + AT;
        let mut r = Rig::new(1);
        r.inner.translator =
            Some(Translator { check: u32::MAX, ..Translator::new(r.inner.decodes, 1 << 20, 256, 1).expect("a translator") });
        // mov eax, 7; ret
        assert!(r.inner.memory.write(AT, &[0xb8, 7, 0, 0, 0, 0xc3]));
        let mut low = [0; 8];
        assert!(r.inner.memory.read(ROOT, &mut low));
        let map = |va: u64, entry: [u8; 8]| assert!(r.inner.memory.write(ROOT + (va >> 39 & 511) * 8, &entry));
        map(HERE, low);
        let mut cpu = Vcpu::new(&r.inner, 0, &r.devices, kernel());
        cpu.bus.enter();
        let code = r.inner.code().expect("a translator");
        let go = |cpu: &mut Vcpu<'_>, to: u64| {
            let s = cpu.regs.get_mut();
            (s.rip, s.gpr[0], s.gpr[4]) = (to, 1, 0x9_0800);
        };
        for _ in 0..2 {
            go(&mut cpu, HERE);
            assert!(cpu.translated(code).is_ok());
            assert_eq!((cpu.regs.get().rip, cpu.regs.get().gpr[0]), (0, 7));
        }
        go(&mut cpu, HERE);
        let mut place = cpu.place().expect("mapped");
        place.key.pc = THERE;
        let copied = code.translator.cache.copy(cpu.bus.inside.as_ref().expect("it went in"), &place.key, &code);
        let Copied::Block(block) = copied else { panic!("{copied:?}") };
        let refused = |cpu: &mut Vcpu<'_>| {
            go(cpu, THERE);
            assert!(cpu.place().is_none(), "only a mistake gets there");
            go(cpu, THERE);
            let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| cpu.checked(code, block, &place).is_ok()));
            let said = ran.expect_err("nothing is mapped there");
            let said = said.downcast_ref::<String>().expect("a report").clone();
            for part in ["went where the interpreter didn't", "a copy of Key { pc: 8000080000", "10000080000, Exception", "known: nothing"]
            {
                assert!(said.contains(part), "{part} isn't in: {said}");
            }
            cpu.bus.enter();
        };
        refused(&mut cpu);

        // Another vCPU takes it out again. Until the `invlpg` the vCPU may go on there, and not after it.
        map(THERE, low);
        for entry in [low, [0; 8]] {
            map(THERE, entry);
            go(&mut cpu, THERE);
            assert!(cpu.translated(code).is_ok());
            assert_eq!((cpu.regs.get().rip, cpu.regs.get().gpr[0]), (0, 7));
        }
        let s = cpu.regs.get().clone();
        Env::flush(&mut cpu.bus, &s, Flush::Page { va: THERE, pcid: 0 });
        cpu.pass_on();
        refused(&mut cpu);
    }

    /// The same for the block's own page, which the store in the block is the first to find changed.
    #[test]
    fn a_checked_block_stays_in_its_page() {
        const AT: u64 = 0x8_0000;
        const OTHER: u64 = 0x8_8000;
        let mut r = Rig::new(1);
        r.inner.translator =
            Some(Translator { check: u32::MAX, ..Translator::new(r.inner.decodes, 1 << 20, 256, 1).expect("a translator") });
        // inc dword [rip + 0xfa]; mov eax, 1 or 2; ret
        let code_of = |n: u8| [0xff, 0x05, 0xfa, 0, 0, 0, 0xb8, n, 0, 0, 0, 0xc3];
        assert!(r.inner.memory.write(AT, &code_of(1)) && r.inner.memory.write(OTHER, &code_of(2)));
        let entry_at = TABLE + (AT >> 12) * 8;
        let set = |frame: u64| assert!(r.inner.memory.write(entry_at, &(frame | PRESENT | WRITABLE | USER | ACCESSED).to_le_bytes()));
        let mut cpu = Vcpu::new(&r.inner, 0, &r.devices, kernel());
        cpu.bus.enter();
        let code = r.inner.code().expect("a translator");
        let run = |cpu: &mut Vcpu<'_>| {
            let s = cpu.regs.get_mut();
            (s.rip, s.gpr[0], s.gpr[4]) = (AT, 0, 0x9_0800);
            for _ in 0..8 {
                assert!(cpu.translated(code).is_ok());
                if cpu.regs.get_mut().rip == 0 {
                    return cpu.regs.get_mut().gpr[0];
                }
            }
            panic!("it stays at {:#x}", cpu.regs.get_mut().rip);
        };
        for _ in 0..4 {
            assert_eq!(run(&mut cpu), 1);
        }
        let s = cpu.regs.get_mut().clone();
        // Known without its dirty bit, so that the store walks.
        set(AT);
        Env::flush(&mut cpu.bus, &s, Flush::All);
        cpu.pass_on();
        cpu.regs.get_mut().rip = AT;
        assert!(cpu.place().is_some());
        set(OTHER);
        assert_eq!(run(&mut cpu), 1);
        assert_eq!(run(&mut cpu), 2, "the store has found the other page");
    }

    /// `xor` leaves AF open (SDM volume 2, XOR), and `syscall` has it in R11.
    #[test]
    fn a_flag_that_is_open_is_not_compared_in_r11() {
        const AT: u64 = 0x8_0000;
        let mut r = Rig::new(1);
        r.inner.translator =
            Some(Translator { check: u32::MAX, ..Translator::new(r.inner.decodes, 1 << 20, 256, 1).expect("a translator") });
        // xor eax, eax; syscall
        assert!(r.inner.memory.write(AT, &[0x31, 0xc0, 0x0f, 0x05]));
        let mut user = kernel();
        user.msr.efer |= efer::SCE;
        // Without AC in there it is the interpreter's, as from CPL 0.
        (user.msr.star, user.msr.lstar, user.msr.sfmask) = (8 << 32, AT + 0x100, rflags::AC);
        user.seg[seg::CS] = Segment { selector: 0x2b, attrs: 0xa0fb, limit: u32::MAX, base: 0 };
        user.seg[seg::SS] = Segment { selector: 0x23, attrs: 0xc0f3, limit: u32::MAX, base: 0 };
        let mut cpu = Vcpu::new(&r.inner, 0, &r.devices, user.clone());
        cpu.bus.enter();
        let code = r.inner.code().expect("a translator");
        for af in [0, rflags::AF].repeat(4) {
            let s = cpu.regs.get_mut();
            *s = user.clone();
            (s.rip, s.gpr[4]) = (AT, 0x9_0800);
            s.rflags = rflags::fixed(af);
            assert!(cpu.translated(code).is_ok());
            // The first miss is the interpreter's, and may end there.
            assert!([AT, AT + 2, AT + 0x100].contains(&cpu.regs.get_mut().rip));
        }
        assert_eq!(cpu.regs.get_mut().rip, AT + 0x100);
        // So a block did it.
        assert!(cpu.ahead.checks.report().contains("past what only the machine can do"), "{}", cpu.ahead.checks.report());
        // Each round compares one run at most, and one with `syscall` only in part.
        let counters = cpu.bus.counters;
        assert!((1..=8).contains(&counters.checked), "{counters:?}");
        assert!((1..=counters.checked).contains(&counters.checked_in_part), "{counters:?}");
        assert_eq!(counters.in_part, [0, counters.checked_in_part, 0, 0], "a `syscall` is what only the machine can do");
    }

    /// Runs each of `all`, then a `ret`, checked, on 100 elements at `to`: zeros, but for a 1 in RAX to look for. Answers the counts left.
    fn checked_strings(all: [&[u8]; 4], to: u64) -> [u64; 4] {
        let mut r = Rig::new(1);
        r.inner.translator =
            Some(Translator { check: u32::MAX, ..Translator::new(r.inner.decodes, 1 << 20, 256, 1).expect("a translator") });
        let mut cpu = Vcpu::new(&r.inner, 0, &r.devices, kernel());
        cpu.bus.enter();
        let code = r.inner.code().expect("a translator");
        let mut at = 0x8_0000;
        all.map(|own| {
            at += 16;
            assert!(r.inner.memory.write(at, &[own, &[0xc3]].concat()));
            let s = cpu.regs.get_mut();
            (s.rip, s.gpr[0], s.gpr[1], s.gpr[4]) = (at, 1, 100, 0x9_0800);
            (s.gpr[6], s.gpr[7]) = (0x9_4000, to);
            assert!(cpu.translated(code).is_ok());
            cpu.regs.get_mut().gpr[1]
        })
    }

    /// Generated code leaves an element across a page's end to the interpreter, whose trace goes on to the end.
    #[test]
    fn a_repeated_instruction_may_stop_before_the_interpreter_does() {
        // repe cmpsw, repne scasw, rep movsw and rep stosw, which leaves no zeros
        let left = checked_strings([&[0xf3, 0x66, 0xa7], &[0xf2, 0x66, 0xaf], &[0xf3, 0x66, 0xa5], &[0xf3, 0x66, 0xab]], 0x9_1fe1);
        assert!(left.iter().all(|&n| n < 85), "{left:?}");
    }

    /// There is no RAM after 16 bytes, so both stop there: in the middle, with those done.
    #[test]
    fn a_repeated_instruction_may_fail_in_the_middle() {
        // repe cmpsb, repne scasb, rep movsb and rep stosb, which leaves no zeros
        let left = checked_strings([&[0xf3, 0xa6], &[0xf2, 0xae], &[0xf3, 0xa4], &[0xf3, 0xaa]], (1 << 20) - 16);
        assert!(left.iter().all(|&n| n < 85), "{left:?}");
    }

    /// Four loads, each from a page that the vCPU hasn't used. With a request it does the one that misses, and comes out.
    #[test]
    fn a_miss_lets_a_request_in() {
        const AT: u64 = 0x8_0000;
        let mut r = Rig::new(1);
        r.inner.translator = Some(Translator::new(r.inner.decodes, 1 << 20, 256, 1).expect("a translator"));
        // mov rax, [rbx + 0x1000 * n], and hlt, which is the interpreter's
        let loads = (0..4u8).flat_map(|n| [0x48, 0x8b, 0x83, 0, n << 4, 0, 0]);
        assert!(r.inner.memory.write(AT, &loads.chain([0xf4]).collect::<Vec<_>>()));
        let mut cpu = Vcpu::new(&r.inner, 0, &r.devices, kernel());
        cpu.bus.enter();
        let code = r.inner.code().expect("a translator");
        // As `Machine::new` does: requests go to the area's word.
        r.inner.mail[0].bell.set_area(code.translator.area(0));
        let mut run = |data: u64, request: bool| {
            let s = cpu.regs.get_mut();
            (s.rip, s.gpr[3], s.gpr[4]) = (AT, data, 0x9_0800);
            if request {
                r.inner.mail[0].bell.request(request::POKE);
            }
            assert!(cpu.translated(code).is_ok());
            cpu.regs.get().rip - AT
        };
        assert!((0..100).any(|_| run(0x9_1000, false) >= 28), "the block is made");
        assert!(run(0xa_0000, false) >= 28, "without a request it goes on");
        assert_eq!(run(0xb_0000, true), 7);
    }

    /// It would count among those that are worth a stop of every CPU.
    #[test]
    fn a_link_that_another_vcpu_made_possible_waits_no_longer() {
        let mut r = Rig::new(2);
        r.inner.translator = Some(Translator::new(r.inner.decodes, 1 << 20, 256, 2).expect("a translator"));
        let code = r.inner.code().expect("a translator");
        let mut cpu = Vcpu::new(&r.inner, 0, &r.devices, kernel());
        cpu.bus.enter();
        // jmp to the next one
        let ids = [0x8_0000, 0x8_0010, 0x8_0020].map(|at| {
            assert!(r.inner.memory.write(at, &[0xeb, 0x0e]));
            cpu.regs.get_mut().rip = at;
            let place = cpu.place().expect("mapped");
            cpu.find(code, &place, false).ok().expect("a block").id
        });
        let links = [0, 1].map(|i| Link { from: ids[i], exit: 0, to: ids[i + 1] });
        for l in links {
            cpu.link(code, l);
        }
        assert_eq!(cpu.ahead.links, links.map(|l| (l, 1)));
        // The other vCPU has links of its own.
        code.translator.cache.link_all(&[], &code);
        cpu.link(code, links[0]);
        assert_eq!(cpu.ahead.links, [(links[1], 1)]);
    }

    /// A page fault drops what is cached for its address (SDM 5.10.4.1), so the guest's handler may map another page without an `invlpg`.
    /// Both engines, each way that a write faults, each table that an entry is in, and a large page's too.
    #[test]
    fn after_a_page_fault_nobody_has_the_old_page() {
        const VA: u64 = 0x20_0000;
        const BLOCKS: u64 = 0x7_0000;
        const STACK: u64 = 0x7_8000;
        const OLD: u64 = 0x9_0000;
        const NEW: u64 = 0xa_0000;
        // Each goes back to address 0. RSI is the address, RBP the stack; the ones with RSP or RDI there say so.
        const READS: [(&str, &[u8]); 3] = [
            ("mov", &[0x8b, 0x06, 0xc3]),
            // From RSP: the entry for the stack is kept in one more place.
            ("pop", &[0x58, 0x48, 0x89, 0xec, 0xc3]),
            // It is run: page numbers and jump caches.
            ("jmp", &[0xff, 0xe6]),
        ];
        const WRITES: [(&str, &[u8]); 4] = [
            ("mov", &[0x89, 0x0e, 0xc3]),
            ("push", &[0x51, 0x48, 0x89, 0xec, 0xc3]),
            // Four bytes before the page, and then the fault.
            ("rep stosb", &[0xf3, 0xaa, 0xc3]),
            // One that the interpreter runs.
            ("sgdt", &[0x0f, 0x01, 0x06, 0xc3]),
        ];
        // mov eax, 1 or 2; ret
        let code_of = |n: u8| [0xb8, n, 0, 0, 0, 0xc3, 0, 0];
        let mut stale = Vec::new();
        for (translated, large) in [(false, false), (false, true), (true, false), (true, true)] {
            for ((write, writes), (read, reads)) in WRITES.into_iter().flat_map(|w| READS.map(|r| (w, r))) {
                let mut r = Rig::new(1);
                if translated {
                    r.inner.translator = Some(Translator::new(r.inner.decodes, 1 << 20, 256, 1).expect("a translator"));
                }
                let word = |at: u64, value: u64| assert!(r.inner.memory.write(at, &value.to_le_bytes()));
                assert!(r.inner.memory.write(BLOCKS, reads) && r.inner.memory.write(BLOCKS + 0x100, writes));
                // The large page is at 0, and its first 4 KiB are nobody's.
                assert!(r.inner.memory.write(if large { 0 } else { OLD }, &code_of(1)) && r.inner.memory.write(NEW, &code_of(2)));
                let (all, readable) = (PRESENT | WRITABLE | USER | ACCESSED | DIRTY, PRESENT | USER | ACCESSED);
                // The page before it may be written.
                word(TABLE + 0x1ff * 8, 0x6_f000 | all);
                word(0x6000, OLD | readable);
                word(0x3000 + 8, if large { readable | PAGE_SIZE } else { 0x6000 | all });

                let mut cpu = Vcpu::new(&r.inner, 0, &r.devices, kernel());
                cpu.bus.enter();
                let code = r.inner.code();
                let mut run = |block: u64, on_stack: u64| {
                    let s = cpu.regs.get_mut();
                    (s.rip, s.gpr[0], s.gpr[1], s.gpr[6], s.gpr[7]) = (block, 0, 8, VA, VA - 4);
                    (s.gpr[4], s.gpr[5]) = (if on_stack == 0 { STACK } else { on_stack }, STACK);
                    for _ in 0..200 {
                        let done = match code {
                            Some(code) => cpu.translated(code),
                            None => cpu.instruction(),
                        };
                        let s = cpu.regs.get_mut();
                        if done.is_err() || s.rip == 0 {
                            return (done.is_ok(), s.gpr[0] as u32, s.cr2, s.gpr[1], cpu.bus.counters.interpreted);
                        }
                    }
                    panic!("{write}, {read}: it stays at {:#x}", cpu.regs.get_mut().rip);
                };
                let on_stack = if read == "pop" { VA } else { 0 };
                let result = |n: u8| if read == "jmp" { n.into() } else { u32::from_le_bytes([0xb8, n, 0, 0]) };
                let warm: Vec<_> = (0..12).map(|_| run(BLOCKS, on_stack)).collect();
                assert!(warm.iter().all(|w| w.0 && w.1 == result(1)), "{warm:?}");
                assert_eq!(warm[11].4 == warm[8].4, translated, "whose the last ones were");

                // There are no handlers here, so the fault ends the vCPU, with the instruction still to run.
                let (ok, _, at, left, _) = run(BLOCKS + 0x100, if write == "push" { VA + 8 } else { 0 });
                assert_eq!((ok, at, left), (false, VA, if write == "rep stosb" { 4 } else { 8 }), "{write}");
                word(0x6000, NEW | all);
                word(0x3000 + 8, 0x6000 | all);
                let after = run(BLOCKS, on_stack);
                if (after.0, after.1) != (true, result(2)) {
                    stale.push((translated, large, write, read, after));
                }
            }
        }
        assert!(stale.is_empty(), "translated, a large page, the write, the read: {stale:#x?}");
    }

    /// The bytes it is made from at first are fewer than the longest block takes.
    #[test]
    fn a_long_block_is_as_long_as_from_all_its_bytes() {
        const CODE: u64 = 0x8_0000;
        let mut r = Rig::new(1);
        r.inner.translator = Some(Translator::new(r.inner.decodes, 1 << 20, 256, 1).expect("a translator"));
        // mov rax, imm64: 10 bytes, so one goes on after the first bytes end. Then ret.
        let mut bytes = [0x48, 0xb8, 1, 2, 3, 4, 5, 6, 7, 8].repeat(50);
        bytes.push(0xc3);
        assert!(bytes.len() > FIRST && !FIRST.is_multiple_of(10) && r.inner.memory.write(CODE, &bytes));
        let mut cpu = Vcpu::new(&r.inner, 0, &r.devices, kernel());
        cpu.bus.enter();
        let code = r.inner.code().expect("a translator");
        cpu.regs.get_mut().rip = CODE;
        let place = cpu.place().expect("mapped");
        assert!(cpu.find(code, &place, false).is_ok());
        assert_eq!(cpu.ahead.unit.source_len as usize, bytes.len());
        // A store to its last line takes it away, and none to the next one does.
        assert_eq!(code.store(CODE + 512, 1, || ()).gone().len(), 0);
        assert_eq!(code.store(CODE + bytes.len() as u64 - 1, 1, || ()).gone().len(), 1);
    }

    /// Nobody watches the bytes of a block that is forgotten, so a store to them from inside it wouldn't be noticed.
    #[test]
    fn a_vcpu_goes_on_only_in_a_block_that_the_cache_still_has() {
        const MINE: u64 = 0x8_0000;
        const OTHER: u64 = 0x8_1000;
        let mut r = Rig::new(2);
        r.inner.translator = Some(Translator::new(r.inner.decodes, 1 << 20, 256, 2).expect("a translator"));
        for at in [MINE, OTHER] {
            // nop; ret
            assert!(r.inner.memory.write(at, &[0x90, 0xc3]));
        }
        let mut cpu = Vcpu::new(&r.inner, 0, &r.devices, kernel());
        cpu.bus.enter();
        let code = r.inner.code().expect("a translator");
        let [mine, other] = [MINE, OTHER].map(|rip| {
            cpu.regs.get_mut().rip = rip;
            let place = cpu.place().expect("mapped");
            cpu.find(code, &place, false).ok().expect("a block").entry
        });
        let inside = cpu.bus.inside.take().expect("it went in");
        let Registers::Area(area) = &mut cpu.regs else { unreachable!("a translator has areas") };
        let found = Found { code, inside: &inside, bus: RefCell::new(&mut cpu.bus), removals: Cell::new(cpu.ahead.removals) };
        let mut fill = |block, va, kind| matches!(found.fill(area, block, va, Access { kind, by: By::Supervisor }, None), Filled::Entry);

        assert!(fill(mine, MINE + 0x800, Operation::Read));
        assert!(!fill(mine, MINE + 0x800, Operation::Write), "the page holds code");
        assert!(fill(mine, 0x9_0000, Operation::Write));
        // Another vCPU's store.
        let removed = code.store(MINE, 1, || ());
        assert_eq!(removed.gone().len(), 1);
        assert!(!fill(mine, MINE + 0x800, Operation::Write), "the page is anybody's now, and the block stale after that");
        // The first walk to a page sets a bit in its table, which may be the block's bytes as well.
        assert!(!fill(mine, 0x9_1000, Operation::Read) && fill(mine, 0x9_1000, Operation::Read));
        // Nothing leads into it any more, so what is asked for another block says that this one was left.
        assert!(fill(other, MINE + 0x800, Operation::Write));
        assert!(fill(other, 0x9_2000, Operation::Read));
    }

    /// The block was retired, and no vCPU told of that, so one may run it until it hears of the device's write.
    #[test]
    fn a_device_that_writes_to_a_retired_block_waits_for_who_is_in_it() {
        let mut r = Rig::new(2);
        r.inner.translator = Some(Translator::new(r.inner.decodes, 1 << 20, 256, 2).expect("a translator"));
        let code = r.inner.code().expect("a translator");
        let cache = &code.translator.cache;
        // Two fill a region, and a retirement of one tells nobody.
        let unit = Unit { code: vec![0xcc; 32 << 10], source_len: 64, exits: Vec::new(), points: Vec::new(), outer: None };
        for page in 8..40 {
            let key = Key { pc: page << 12, frame: page << 12, mode: kernel().code_mode() };
            let source = cache.watch(key.frame, 1).clear(cache, &r.inner.grace, None, &code).wait(cache, &code);
            cache.publish(&source, &key, None, &unit, None, &code).expect("room");
        }
        assert_eq!(cache.retire(1, &code), 1);
        let machine = Machine { inner: Arc::new(r.inner), alarm: None };
        let (inside, bell) = (machine.inner.grace.enter(1).expect("no step"), &machine.inner.mail[1].bell);
        std::thread::scope(|s| {
            let device = s.spawn(|| machine.ram_written(8 << 12, 4));
            while !bell.is_rung() && !device.is_finished() {
                std::thread::yield_now();
            }
            assert!(!device.is_finished(), "it went on, and the block still runs");
            drop(inside);
        });
    }

    /// The first write takes the block away, and the page's marks. So the second finds nothing to do, but the vCPU may still be in the block.
    #[test]
    fn a_device_waits_for_who_is_in_a_block_that_another_write_took_away() {
        let mut r = Rig::new(2);
        r.inner.translator = Some(Translator::new(r.inner.decodes, 1 << 20, 256, 2).expect("a translator"));
        let code = r.inner.code().expect("a translator");
        let cache = &code.translator.cache;
        let unit = Unit { code: vec![0xcc; 64], source_len: 64, exits: Vec::new(), points: Vec::new(), outer: None };
        let key = Key { pc: 8 << 12, frame: 8 << 12, mode: kernel().code_mode() };
        let source = cache.watch(key.frame, 1).clear(cache, &r.inner.grace, None, &code).wait(cache, &code);
        cache.publish(&source, &key, None, &unit, None, &code).expect("room");
        let machine = Machine { inner: Arc::new(r.inner), alarm: None };
        let (inside, bell) = (machine.inner.grace.enter(1).expect("no step"), &machine.inner.mail[1].bell);
        let cache = &machine.inner.code().expect("a translator").translator.cache;
        std::thread::scope(|s| {
            let first = s.spawn(|| machine.ram_written(8 << 12, 4));
            while !bell.is_rung() || cache.watched(8 << 12) != 0 {
                std::thread::yield_now();
            }
            let second = s.spawn(|| machine.ram_written(8 << 12, 4));
            // Long enough for one that doesn't wait. One that does passes however long this is.
            let until = std::time::Instant::now() + std::time::Duration::from_millis(200);
            while !second.is_finished() && std::time::Instant::now() < until {
                std::thread::yield_now();
            }
            let waits = [&first, &second].map(|device| !device.is_finished());
            // Before anything can fail, or the devices would wait for good.
            drop(inside);
            assert_eq!(waits, [true, true], "one went on, and the block still runs");
        });
        // Now that nobody is in there, nobody is waited for.
        machine.ram_written(8 << 12, 4);
    }

    #[test]
    fn a_store_beside_code_is_let_through_once() {
        const CODE: u64 = 0x8_0000;
        let mut r = Rig::new(2);
        r.inner.translator = Some(Translator::new(r.inner.decodes, 1 << 20, 256, 2).expect("a translator"));
        // nop; ret
        assert!(r.inner.memory.write(CODE, &[0x90, 0xc3]));
        let mut cpu = Vcpu::new(&r.inner, 0, &r.devices, kernel());
        cpu.bus.enter();
        let code = r.inner.code().expect("a translator");
        cpu.regs.get_mut().rip = CODE;
        let place = cpu.place().expect("mapped");
        let block = cpu.find(code, &place, false).ok().expect("a block").entry;
        let marked = code.translator.cache.watched(CODE);
        assert_eq!(marked, (1 << (FIRST / 64)) - 1, "what the translator may have read");

        let inside = cpu.bus.inside.take().expect("it went in");
        let Registers::Area(area) = &mut cpu.regs else { unreachable!("a translator has areas") };
        let found = Found { code, inside: &inside, bus: RefCell::new(&mut cpu.bus), removals: Cell::new(cpu.ahead.removals) };
        let access = Access { kind: Operation::Write, by: By::Supervisor };
        // The first walk sets bits in the table, which is RAM.
        let _ = found.fill(area, block, CODE + 0x800, access, None);
        let mut fill = |offset, len| found.fill(area, block, CODE + offset, access, len);
        let end = FIRST as u64;
        for (offset, len) in [(end, 1), (0x7fc, 8), (0xff0, 16)] {
            assert!(matches!(fill(offset, Some(len)), Filled::Once(_)), "{offset:#x}");
        }
        assert!(matches!(fill(0x800, None), Filled::No), "it needs an entry");
        assert!(matches!(fill(end - 4, Some(8)), Filled::No), "the first half may be code");
        assert_eq!(found.bus.borrow().counters.beside_code, 3);
        // Nobody would notice a store to the block it is in once that is forgotten. A store to the other page's code says so to all.
        assert_eq!(code.store(CODE, 1, || ()).gone().len(), 1);
        let _ = code.translator.cache.watch(CODE & !(PAGE - 1), 1).clear(&code.translator.cache, &code.inner.grace, Some(0), &code);
        assert!(matches!(fill(0x800, Some(8)), Filled::No), "the block is gone");
    }

    /// Nobody tells its block when the second page changes, so it looks each time.
    #[test]
    fn an_instruction_across_two_pages_is_translated_and_always_the_one_that_is_there() {
        const SECOND: u64 = 0x8_1000;
        const OTHER: u64 = 0x8_5000;
        const FLUSH: u64 = 0x8_8000;
        const PAGE_TABLE: u64 = 0x4000;
        const LOOP: u64 = SECOND - 3;
        const END: u64 = LOOP + 11;
        let mut r = Rig::new(1);
        r.inner.translator = Some(Translator::new(r.inner.decodes, 1 << 20, 256, 1).expect("a translator"));
        // add rax, 0x01020304, whose constant's last three bytes are in the next page; dec rcx; jnz back to it; hlt
        let code = [0x48, 0x05, 0x04, 0x03, 0x02, 0x01, 0x48, 0xff, 0xc9, 0x75, 0xf5, 0xf4];
        assert!(r.inner.memory.write(LOOP, &code));
        assert!(r.inner.memory.write(OTHER, &code[3..]) && r.inner.memory.write(OTHER, &[5]));
        // invlpg [rdx]
        assert!(r.inner.memory.write(FLUSH, &[0x0f, 0x01, 0x3a]));
        let mut cpu = Vcpu::new(&r.inner, 0, &r.devices, kernel());
        cpu.bus.enter();
        let translator = r.inner.code().expect("a translator");
        let turns = |cpu: &mut Vcpu<'_>, n: u64| {
            let s = cpu.regs.get_mut();
            (s.rip, s.gpr[0], s.gpr[1]) = (LOOP, 0, n);
            let before = cpu.bus.counters.interpreted;
            while cpu.regs.get().rip != END {
                cpu.translated(translator).ok()?;
            }
            Some((cpu.regs.get().gpr[0], cpu.bus.counters.interpreted - before))
        };
        let map_second = |cpu: &mut Vcpu<'_>, entry: u64| {
            assert!(r.inner.memory.write(PAGE_TABLE + (SECOND >> 12) * 8, &entry.to_le_bytes()));
            let s = cpu.regs.get_mut();
            (s.rip, s.gpr[2]) = (FLUSH, SECOND);
            assert!(cpu.instruction().is_ok());
        };

        let (sum, interpreted) = turns(&mut cpu, 1000).expect("no fault");
        assert_eq!(sum, 1000 * 0x0102_0304);
        assert!(interpreted < 20, "{interpreted} of 1000 interpreted");
        assert_eq!(turns(&mut cpu, 1000), Some((1000 * 0x0102_0304, 0)));

        // A store that tells nobody, as if another vCPU's were on its way.
        assert!(r.inner.memory.write(SECOND, &[7]));
        assert_eq!(turns(&mut cpu, 10).expect("no fault").0, 10 * 0x0102_0704);
        assert!(r.inner.memory.write(SECOND, &[3]));
        assert_eq!(turns(&mut cpu, 10).expect("no fault").0, 10 * 0x0102_0304);

        // Another page there, then the first one again, which has lost nothing.
        map_second(&mut cpu, OTHER | 7);
        assert_eq!(turns(&mut cpu, 10).expect("no fault").0, 10 * 0x0102_0504);
        map_second(&mut cpu, SECOND | 7);
        assert_eq!(turns(&mut cpu, 10).expect("no fault").0, 10 * 0x0102_0304);

        // It may not be executed any more: a page fault, and without a table of handlers the vCPU stops.
        map_second(&mut cpu, SECOND | 7 | 1 << 63);
        assert_eq!(turns(&mut cpu, 10), None);
        assert_eq!(cpu.regs.get().gpr[0], 0);
    }

    /// Code 16 MiB from the next page takes that page's place in the area's page numbers, and jumps into the page that was put aside
    /// still work, so only the block's failed check is left to bring the number back.
    #[test]
    fn an_instruction_across_two_pages_is_not_interpreted_for_good_once_another_page_took_the_next_ones_place() {
        const SECOND: u64 = 0x8_1000;
        const LOOP: u64 = SECOND - 3;
        const END: u64 = LOOP + 11;
        // The second page again, at an address with the same place.
        const ALIAS: u64 = SECOND + (16 << 20);
        let mut r = Rig::new(1);
        r.inner.translator = Some(Translator::new(r.inner.decodes, 1 << 20, 256, 1).expect("a translator"));
        // add rax, 0x01020304; dec rcx; jnz back to it; hlt
        assert!(r.inner.memory.write(LOOP, &[0x48, 0x05, 0x04, 0x03, 0x02, 0x01, 0x48, 0xff, 0xc9, 0x75, 0xf5, 0xf4]));
        // nop; hlt
        assert!(r.inner.memory.write(SECOND + 0x40, &[0x90, 0xf4]));
        // A 2 MiB page at 16 MiB, over the first one.
        assert!(r.inner.memory.write(0x3000 + 8 * 8, &0x87u64.to_le_bytes()));
        let mut cpu = Vcpu::new(&r.inner, 0, &r.devices, kernel());
        cpu.bus.enter();
        let translator = r.inner.code().expect("a translator");
        let turns = |cpu: &mut Vcpu<'_>| {
            let s = cpu.regs.get_mut();
            (s.rip, s.gpr[0], s.gpr[1]) = (LOOP, 0, 1000);
            let before = cpu.bus.counters.interpreted;
            while cpu.regs.get().rip != END {
                assert!(cpu.translated(translator).is_ok());
            }
            assert_eq!(cpu.regs.get().gpr[0], 1000 * 0x0102_0304);
            cpu.bus.counters.interpreted - before
        };
        let interpreted = turns(&mut cpu);
        assert!(interpreted < 20, "{interpreted} of 1000 interpreted");
        for _ in 0..3 {
            cpu.regs.get_mut().rip = ALIAS + 0x40;
            while cpu.regs.get().rip == ALIAS + 0x40 {
                assert!(cpu.translated(translator).is_ok());
            }
            let interpreted = turns(&mut cpu);
            assert!(interpreted < 20, "{interpreted} of 1000 interpreted");
        }
    }

    /// The block does what the interpreter does, wherever the page ends in the instruction, and for the kernel and a process.
    #[test]
    fn an_instruction_across_two_pages_does_what_the_interpreter_does() {
        const DATA: u64 = 0x9_4000;
        let all: &[&[u8]] = &[
            // add, adc and sbb with constants, mov r64, imm64
            &[0x48, 0x05, 4, 3, 2, 1],
            &[0x48, 0x81, 0xd3, 4, 3, 2, 0x81],
            &[0x66, 0x81, 0xd9, 0x34, 0x92],
            &[0x48, 0xb8, 1, 2, 3, 4, 5, 6, 7, 0x88],
            // mov dword ptr [rbx + rcx * 4 + 100h], imm32, and qword ptr with two prefixes that say nothing
            &[0xc7, 0x84, 0x8b, 0, 1, 0, 0, 9, 8, 7, 6],
            &[0x2e, 0x2e, 0x48, 0xc7, 0x84, 0xcb, 0, 1, 0, 0, 9, 8, 7, 0x86],
            // add r8, [rip + 100h]; lea rax, [rip + 100h]; adc ebx, ebx; setc al; cmovc rax, rbx
            &[0x4c, 0x03, 0x05, 0, 1, 0, 0],
            &[0x48, 0x8d, 0x05, 0, 1, 0, 0],
            &[0x11, 0xdb],
            &[0x0f, 0x92, 0xc0],
            &[0x48, 0x0f, 0x42, 0xc3],
            // push imm32; push [rbx]; pop r9; leave with rbp set; popfq's like
            &[0x68, 1, 2, 3, 0x84],
            &[0xff, 0x33],
            &[0x41, 0x59],
            // call rel32; jz and jc rel32; jz rel8; jmp rel32; ret 8; call [rbx]; jmp rax; jrcxz; jecxz
            &[0xe8, 0x20, 0, 0, 0],
            &[0x0f, 0x84, 0x20, 0, 0, 0],
            &[0x0f, 0x82, 0x20, 0, 0, 0],
            &[0x74, 0x20],
            &[0xe9, 0x20, 0, 0, 0],
            &[0xc2, 8, 0],
            &[0xff, 0x13],
            &[0xff, 0xe0],
            &[0xe3, 0x20],
            &[0x67, 0xe3, 0x20],
            // jc back, before the instruction, and over the whole page
            &[0x0f, 0x82, 0, 0xff, 0xff, 0xff],
            &[0xe9, 0, 0xf0, 0xff, 0xff],
            // rep movsb; rep stosq; repe cmpsb; repne scasq
            &[0xf3, 0xa4],
            &[0xf3, 0x48, 0xab],
            &[0xf3, 0xa6],
            &[0xf2, 0x48, 0xaf],
            // lock xadd [rbx], rax; lock cmpxchg [rbx], rcx; bt [rbx], rax; xchg [rbx], rax
            &[0xf0, 0x48, 0x0f, 0xc1, 0x03],
            &[0xf0, 0x48, 0x0f, 0xb1, 0x0b],
            &[0x48, 0x0f, 0xa3, 0x03],
            &[0x48, 0x87, 0x03],
            // shl rax, 5; imul rax, rbx, 77h; div rcx; movzx eax, byte ptr [rbx + 1]
            &[0x48, 0xc1, 0xe0, 5],
            &[0x48, 0x6b, 0xc3, 0x77],
            &[0x48, 0xf7, 0xf1],
            &[0x0f, 0xb6, 0x43, 1],
            // movdqu xmm0, [rbx]; paddd xmm0, xmm1; pshufb xmm0, [rbx]; movups [rbx + 10h], xmm1; fld qword ptr [rbx]
            &[0xf3, 0x0f, 0x6f, 0x03],
            &[0x66, 0x0f, 0xfe, 0xc1],
            &[0x66, 0x0f, 0x38, 0x00, 0x03],
            &[0x0f, 0x11, 0x4b, 0x10],
            &[0xdd, 0x03],
        ];
        let fill = |r: &Rig| {
            let mut data: Vec<u8> = (0..512u32).map(|n| ((n * 37) >> 3) as u8 & 0x3f).collect();
            // Where `call [rbx]` goes.
            data[..8].copy_from_slice(&0x2_9000u64.to_le_bytes());
            assert!(r.inner.memory.write(DATA, &data) && r.inner.memory.write(DATA + 0x1000, &data));
        };
        let look = |r: &Rig, at: u64| {
            let mut data = [0; 512];
            assert!(r.inner.memory.read(at, &mut data));
            data
        };
        let (mut blocks, mut wrong) = (0, Vec::new());
        for user in [false, true] {
            for own in all {
                let (mut r, plain) = (Rig::new(1), Rig::new(1));
                r.inner.translator = Some(Translator::new(r.inner.decodes, 1 << 20, 256, 1).expect("a translator"));
                let mut start = kernel();
                if user {
                    start.seg[seg::CS] = Segment { selector: 0x2b, attrs: 0xa0fb, limit: u32::MAX, base: 0 };
                    start.seg[seg::SS] = Segment { selector: 0x23, attrs: 0xc0f3, limit: u32::MAX, base: 0 };
                }
                start.cr4 |= emu_x86cpu::cr4::OSFXSR;
                let mut cpu = Vcpu::new(&r.inner, 0, &r.devices, start.clone());
                let mut other = Vcpu::new(&plain.inner, 0, &plain.devices, start.clone());
                cpu.bus.enter();
                other.bus.enter();
                let code = r.inner.code().expect("a translator");
                for split in 1..own.len() {
                    let second = 0x2_0000 + 0x2000 * split as u64;
                    let pc = second - split as u64;
                    for m in [&r.inner.memory, &plain.inner.memory] {
                        // And a block in the second page, which gets it its number: nop; jmp
                        assert!(m.write(pc, own) && m.write(second + 0x40, &[0x90, 0xeb, 0x10]));
                    }
                    for flags in [0, rflags::ARITHMETIC] {
                        let mut s = start.clone();
                        s.rflags = rflags::fixed(flags);
                        s.gpr = [0x2_9000, 5, 0, DATA, DATA + 0x800, DATA, DATA + 0x1000, DATA + 0x40, 7, 8, 9, 10, 11, 12, 13, 14];
                        s.rip = pc;
                        let undefined = emu_x86dec::decode(r.inner.decodes, Mode::Bits64, own, pc).expect("one").flags().undefined;
                        fill(&plain);
                        *other.regs.get_mut() = s.clone();
                        while other.regs.get().rip == pc {
                            assert!(other.instruction().is_ok(), "{own:02x?}");
                        }
                        let mut last = u64::MAX;
                        for _ in 0..6 {
                            fill(&r);
                            let to = cpu.regs.get_mut();
                            *to = s.clone();
                            to.rip = second + 0x40;
                            cpu.ahead.missed = true;
                            assert!(cpu.translated(code).is_ok());
                            assert_eq!(cpu.regs.get().rip, second + 0x53);
                            *cpu.regs.get_mut() = s.clone();
                            let before = cpu.bus.counters.interpreted;
                            while cpu.regs.get().rip == pc {
                                assert!(cpu.translated(code).is_ok(), "{own:02x?}");
                            }
                            last = cpu.bus.counters.interpreted - before;
                            let (a, b) = (cpu.regs.get(), other.regs.get());
                            let same = (a.rip, a.gpr) == (b.rip, b.gpr)
                                && (a.rflags ^ b.rflags) & !undefined & !rflags::RF == 0
                                && a.fpu.0[32..416] == b.fpu.0[32..416]
                                && look(&r, DATA) == look(&plain, DATA)
                                && look(&r, DATA + 0x700) == look(&plain, DATA + 0x700);
                            assert!(
                                same,
                                "{own:02x?} after {split}, user {user}\n{:x} {:x} {:x?}\n{:x} {:x} {:x?}",
                                a.rip, a.rflags, a.gpr, b.rip, b.rflags, b.gpr
                            );
                        }
                        blocks += 1;
                        if last != 0 {
                            wrong.push((own, split, user, last));
                        }
                    }
                }
            }
        }
        println!("{blocks} blocks");
        assert!(wrong.is_empty(), "still interpreted: {wrong:02x?}");
    }

    /// Checked runs are of generated code there too.
    #[test]
    fn an_instruction_across_two_pages_is_checked() {
        const SECOND: u64 = 0x8_1000;
        const LOOP: u64 = SECOND - 3;
        let mut r = Rig::new(1);
        r.inner.translator =
            Some(Translator { check: u32::MAX, ..Translator::new(r.inner.decodes, 1 << 20, 256, 1).expect("a translator") });
        // add rax, 0x01020304; dec rcx; jnz back to it
        assert!(r.inner.memory.write(LOOP, &[0x48, 0x05, 0x04, 0x03, 0x02, 0x01, 0x48, 0xff, 0xc9, 0x75, 0xf5]));
        let mut cpu = Vcpu::new(&r.inner, 0, &r.devices, kernel());
        cpu.bus.enter();
        let code = r.inner.code().expect("a translator");
        let s = cpu.regs.get_mut();
        (s.rip, s.gpr[1]) = (LOOP, 1000);
        while cpu.regs.get().rip != LOOP + 11 {
            assert!(cpu.translated(code).is_ok());
        }
        assert_eq!(cpu.regs.get().gpr[0], 1000 * 0x0102_0304);
        assert!(cpu.bus.counters.interpreted < 20, "{} of 1000 interpreted", cpu.bus.counters.interpreted);
    }

    /// One page at four addresses, with another one after it at each but the last. The block that begins there is copied, and not the one that goes on: neither
    /// while the bytes in the next page are as they were, nor once they are others.
    #[test]
    fn a_block_across_two_pages_is_not_copied_to_where_another_page_comes_next() {
        const FIRST: u64 = 0x8_0000;
        const JUMP: u64 = 0xf00;
        const LOOP: u64 = 0xffd;
        const END: u64 = LOOP + 11;
        let mut r = Rig::new(1);
        r.inner.translator = Some(Translator::new(r.inner.decodes, 1 << 20, 256, 1).expect("a translator"));
        let word = |at: u64, value: u64| assert!(r.inner.memory.write(at, &value.to_le_bytes()));
        // Above 6 GiB, as a block with a low address isn't copied: a directory and a table for each.
        let places =
            [(8 << 30, 0x1_0000, 0x8_1000), (16 << 30, 0x1_2000, 0x8_5000), (24 << 30, 0x1_4000, 0x8_9000), (32 << 30, 0x1_6000, 0x8_5000)];
        for (at, tables, next) in places {
            word(0x2000 + (at >> 30) * 8, tables | 7);
            word(tables, (tables + 0x1000) | 7);
            word(tables + 0x1000, FIRST | 7);
            word(tables + 0x1008, next | 7);
        }
        // jmp to: add rax, 0x01020304, whose constant's last three bytes are in the next page; dec rcx; jnz back to it; hlt
        let code = [0x48, 0x05, 0x04, 0x03, 0x02, 0x01, 0x48, 0xff, 0xc9, 0x75, 0xf5, 0xf4];
        assert!(r.inner.memory.write(FIRST + JUMP, &[0xe9, (LOOP - JUMP - 5) as u8, 0, 0, 0]));
        assert!(r.inner.memory.write(FIRST + LOOP, &code));
        assert!([0x8_5000, 0x8_9000].iter().all(|&at| r.inner.memory.write(at, &code[3..])));
        let mut cpu = Vcpu::new(&r.inner, 0, &r.devices, kernel());
        cpu.bus.enter();
        let translator = r.inner.code().expect("a translator");
        let runs = [
            (places[0], 0x03, 0),
            (places[1], 0x05, 1),
            (places[0], 0x03, 1),
            (places[1], 0x07, 1),
            (places[2], 0x09, 2),
            // The end of the loop is a block of the second page alone, which the second address has too: that one is copied as well.
            (places[3], 0x07, 4),
            (places[3], 0x0b, 4),
            (places[1], 0x0b, 4),
        ];
        for ((at, _, next), byte, copied) in runs {
            // Nobody watches the next page for the block: this changes it, or nothing.
            assert!(r.inner.memory.write(next, &[byte]));
            let each = 0x0102_0004 | u64::from(byte) << 8;
            for _ in 0..20 {
                let s = cpu.regs.get_mut();
                (s.rip, s.gpr[0], s.gpr[1]) = (at + JUMP, 0, 50);
                while cpu.regs.get().rip != at + END {
                    assert!(cpu.translated(translator).is_ok());
                }
                assert_eq!(cpu.regs.get().gpr[0], 50 * each, "at {at:#x}");
            }
            assert_eq!(cpu.bus.counters.copied, copied, "at {at:#x}");
        }
    }

    /// A page that goes on in the next one, at three addresses, and at the second another page comes next. With the first page's block the next
    /// one's is copied too, since the original is linked to it. It is the wrong one there, and must not run.
    #[test]
    fn a_block_that_is_copied_ahead_for_the_wrong_page_does_not_run() {
        const FIRST: u64 = 0x8_0000;
        const JUMP: u64 = 0xf00;
        const NEXT: u64 = 0x1000;
        let mut r = Rig::new(1);
        r.inner.translator = Some(Translator::new(r.inner.decodes, 1 << 20, 256, 1).expect("a translator"));
        let word = |at: u64, value: u64| assert!(r.inner.memory.write(at, &value.to_le_bytes()));
        // Above 6 GiB, as a block with a low address isn't copied: a directory and a table for each.
        let places = [(8 << 30, 0x1_0000, 0x8_1000), (16 << 30, 0x1_2000, 0x8_5000), (24 << 30, 0x1_4000, 0x8_1000)];
        for (at, tables, next) in places {
            word(0x2000 + (at >> 30) * 8, tables | 7);
            word(tables, (tables + 0x1000) | 7);
            word(tables + 0x1000, FIRST | 7);
            word(tables + 0x1008, next | 7);
        }
        // jmp to the next page: mov eax, which page it is; jmp to: hlt
        assert!(r.inner.memory.write(FIRST + JUMP, &[0xe9, (NEXT - JUMP - 5) as u8, 0, 0, 0]));
        assert!([0x8_1000, 0x8_5000].iter().all(|&at| r.inner.memory.write(at, &[0xb8, (at >> 12) as u8, 0, 0, 0, 0xeb, 0, 0xf4])));
        let mut cpu = Vcpu::new(&r.inner, 0, &r.devices, kernel());
        cpu.bus.enter();
        let translator = r.inner.code().expect("a translator");
        // Beside the first block, the one that is wrong, and the one that is right: no more at the third address, however often it runs.
        for ((at, _, next), blocks, copied) in [(places[0], 2, 0), (places[1], 5, 2), (places[2], 7, 4), (places[1], 7, 4)] {
            // More often than a link waits.
            for _ in 0..3 * TAKEN {
                let s = cpu.regs.get_mut();
                (s.rip, s.gpr[0]) = (at + JUMP, 0);
                while cpu.regs.get().rip != at + NEXT + 7 {
                    assert!(cpu.translated(translator).is_ok());
                }
                assert_eq!(cpu.regs.get().gpr[0], next >> 12, "at {at:#x}");
            }
            assert_eq!((cpu.bus.counters.blocks, cpu.bus.counters.copied), (blocks, copied), "at {at:#x}");
        }
    }

    /// Else each instruction costs an attempt, while others keep writing the code.
    #[test]
    fn after_a_translation_that_was_out_of_date_the_interpreter_goes_on_for_longer_each_time() {
        const CODE: u64 = 0x8_0000;
        const OTHER: u64 = 0x9_0000;
        let mut r = Rig::new(1);
        r.inner.translator = Some(Translator::new(r.inner.decodes, 1 << 20, 256, 1).expect("a translator"));
        // inc eax, 200 times, and a jump to itself
        let code: Vec<u8> = [[0xff, 0xc0]; 200].concat().into_iter().chain([0xeb, 0xfe]).collect();
        assert!([CODE, OTHER].iter().all(|&at| r.inner.memory.write(at, &code)));
        let mut cpu = Vcpu::new(&r.inner, 0, &r.devices, kernel());
        cpu.bus.enter();
        let code = r.inner.code().expect("a translator");
        (cpu.regs.get_mut().rip, cpu.regs.get_mut().gpr[0]) = (CODE, 0);
        let mut done = 0;
        for rest in [1, 3, 7, 15, 31, 63, 63] {
            cpu.ahead.given_up.again(CODE);
            assert_eq!(cpu.ahead.given_up.left, rest);
            if done + rest > 150 {
                break;
            }
            for _ in 0..rest {
                assert!(cpu.translated(code).is_ok());
                done += 1;
                assert_eq!((cpu.regs.get().gpr[0], cpu.bus.counters.blocks), (u64::from(done), 0), "one instruction, and no attempt");
            }
        }
        // Another page's code is translated meanwhile.
        cpu.ahead.given_up.again(CODE);
        let here = std::mem::replace(&mut cpu.regs.get_mut().rip, OTHER);
        assert!(cpu.translated(code).is_ok());
        assert_eq!((cpu.bus.counters.blocks, cpu.ahead.given_up.left), (1, REST));
        // One that is up to date ends it.
        cpu.ahead.given_up.left = 0;
        cpu.regs.get_mut().rip = here;
        assert!(cpu.translated(code).is_ok());
        assert_eq!((cpu.bus.counters.blocks, cpu.ahead.given_up.last), (2, 0));
    }

    /// The renderer writes there too, and says nothing: a block could be out of date at any time. Without one, stores there can have a tag.
    #[test]
    fn code_in_mapped_host_memory_is_interpreted_and_the_page_gets_write_tags() {
        const WINDOW: u64 = 0xd000_0000;
        const CODE: u64 = 0x8_0000;
        let mut r = Rig::new(1);
        r.inner.translator = Some(Translator::new(r.inner.decodes, 1 << 20, 256, 1).expect("a translator"));
        let ram = Arc::new(GuestRam::new(0, 1 << 16).expect("RAM"));
        let owner = Arc::new(RamRange::new(ram, 0, 1 << 16).expect("in RAM"));
        r.inner.memory.map(owner, WINDOW).expect("nothing is there");
        assert!([WINDOW, CODE].iter().all(|&at| r.inner.memory.write(at, &[0x90, 0xc3])));
        let mut cpu = Vcpu::new(&r.inner, 0, &r.devices, kernel());
        cpu.bus.enter();
        let code = r.inner.code().expect("a translator");
        cpu.regs.get_mut().rip = WINDOW;
        let place = cpu.place().expect("mapped");
        assert!(matches!(cpu.make(code, &place.key), Made::NotNow));
        assert!(cpu.find(code, &place, true).is_err() && cpu.bus.counters.blocks == 0);
        assert!(cpu.decoded.refused(cpu.regs.get(), &mut cpu.bus).is_none(), "in RAM a block could begin so");
        cpu.regs.get_mut().rip = CODE;
        let place = cpu.place().expect("mapped");
        let block = cpu.find(code, &place, false).ok().expect("a block").entry;

        let inside = cpu.bus.inside.take().expect("it went in");
        let Registers::Area(area) = &mut cpu.regs else { unreachable!("a translator has areas") };
        let found = Found { code, inside: &inside, bus: RefCell::new(&mut cpu.bus), removals: Cell::new(cpu.ahead.removals) };
        let access = Access { kind: Operation::Write, by: By::Supervisor };
        // The first walk sets bits in the table, which is RAM.
        let _ = found.fill(area, block, WINDOW + 0x800, access, None);
        assert_eq!(code.store(CODE, 1, || ()).gone().len(), 1);
        assert!(
            matches!(found.fill(area, block, WINDOW + 0x800, access, None), Filled::Entry),
            "the block is gone, and wasn't made from this page"
        );
        assert!(matches!(found.fill(area, block, CODE + 0x800, access, None), Filled::No), "as it may have been from this one");
    }

    /// Each run of one was another try at a block, and the interpreter decoded it anew: a boot has 1.4 million runs of the same one.
    #[test]
    fn an_instruction_that_goes_on_in_the_next_page_is_known_until_its_bytes_change() {
        const AT: u64 = 0x8_0ffe;
        let mut r = Rig::new(1);
        r.inner.translator = Some(Translator::new(r.inner.decodes, 1 << 20, 256, 1).expect("a translator"));
        // enter imm16, 0, which no block has
        assert!(r.inner.memory.write(AT, &[0xc8, 8, 1, 0]));
        let mut cpu = Vcpu::new(&r.inner, 0, &r.devices, kernel());
        cpu.bus.enter();
        let code = r.inner.code().expect("a translator");
        cpu.regs.get_mut().rip = AT;
        let place = cpu.place().expect("mapped");
        assert!(matches!(cpu.find(code, &place, true), Err(None)), "no block, and nothing known of it");
        for last in [1, 2] {
            // In the second page alone.
            assert!(r.inner.memory.write(AT + 2, &[last]));
            let s = cpu.regs.get_mut();
            (s.rip, s.gpr[4]) = (AT, 0x9_0800);
            if last == 1 {
                let Err(Some(plain)) = cpu.find(code, &place, true) else { panic!("it is known") };
                cpu.plain(plain).expect("it runs");
            } else {
                assert!(cpu.decoded.refused(cpu.regs.get(), &mut cpu.bus).is_none(), "other bytes");
                cpu.instruction().expect("it runs");
            }
            let s = cpu.regs.get();
            assert_eq!((s.gpr[5] - s.gpr[4], s.rip), (u64::from(last) << 8 | 8, AT + 4));
        }
        // Without the second page there is a page fault, and here no handler for it.
        assert!(r.inner.memory.write(0x4000 + 0x81 * 8, &[0; 8]));
        cpu.regs.get_mut().rip = AT;
        cpu.bus.flush(cpu.regs.get(), Flush::All);
        assert!(cpu.decoded.refused(cpu.regs.get(), &mut cpu.bus).is_none());
        assert!(cpu.instruction().is_err());
        assert_eq!(cpu.regs.get().cr2, 0x8_1000);
        // nop; ret
        assert!(r.inner.memory.write(AT, &[0x90, 0xc3]));
        cpu.regs.get_mut().rip = AT;
        assert!(cpu.find(code, &place, true).is_ok(), "all in the first page");
        assert_eq!((cpu.bus.counters.refused, cpu.bus.counters.blocks), (1, 1));
    }
}
