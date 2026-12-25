//! Running translated code: finding and making blocks, filling the area's TLB, and what each way out of it asks for.
//!
//! The vCPU's loop calls [`Vcpu::translated`] in place of the interpreter's one instruction. It runs blocks until the loop has
//! something to look at again. Whatever this can't do, or isn't sure of, the interpreter does: it raises the guest's
//! faults itself, so an exception is worked out in one place.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};

use emu_x86cache::{Block, BlockId, Cache, Copied, Host, Inside, Link, Linked, PageId, Patch, Refused, Timed, Wait};
use emu_x86cpu::{CodeMode, CodeSize, CpuState, Event, Exception, rflags};
use emu_x86dec::{MAX_LEN, Model};
use emu_x86gen::{HostCpu, Key, Moves, Point, Unit, generate_movable};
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
    /// Blocks are copied where they can be. `EMU_X86_COPY=0` turns that off, to tell what a mistake comes from.
    copying: bool,
    /// While blocks are checked: what each copy is of, for a report.
    copies: Mutex<HashMap<u32, Key>>,
}

impl Translator {
    /// For a guest that is offered `offered`: an error where the host lacks some of it.
    pub fn new(offered: &Model, bytes: u32, ram_pages: usize, cpus: usize) -> Result<Translator, Error> {
        let code = CodeMemory::new(bytes)?;
        let check = match std::env::var("EMU_X86_CHECK").as_deref() {
            Ok("1") => u32::MAX,
            Ok(n) => n.parse().map_err(|_| Error::Unavailable("EMU_X86_CHECK isn't a number".into()))?,
            Err(_) => 0,
        };
        let cache = Cache::new(bytes, ram_pages, cpus).ok_or_else(|| Error::Unavailable("too small a code cache".into()))?;
        let area = |_| Area::new(offered).map(|a| Slot { remote: a.remote(), area: Mutex::new(Some(Box::new(a))) });
        Ok(Translator {
            cache,
            code,
            areas: (0..cpus).map(area).collect::<Result<_, _>>()?,
            cpu: HostCpu { count: wanted(), ..HostCpu::default() },
            check,
            copying: std::env::var("EMU_X86_COPY").as_deref() != Ok("0"),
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
    fn write(&self, id: BlockId, at: u32, code: &[u8]) {
        self.translator.code.write_block(id, at, code);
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

    /// `No` when the access is the interpreter's: it faults, or reaches a device or code, or no entry could allow it.
    fn fill(&self, area: &mut Area, host: u32, va: u64, access: Access, len: Option<u16>) -> Filled {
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

/// What a vCPU keeps for translated code.
#[derive(Default)]
pub(crate) struct Ahead {
    /// The exit it last left through, to be linked to the block that is found for it.
    from: Option<(BlockId, u16)>,
    /// Links to blocks that are too new for one, and how often each was taken.
    links: Vec<(Link, u32)>,
    /// It left for want of a block, so the area has no way to the next one.
    missed: bool,
    /// The last instruction was the interpreter's. Those come in runs, so the next one's name is looked up before a block's.
    interpreted: bool,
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
        && s.code_size() == CodeSize::Bits64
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
    /// Its bytes changed meanwhile, or aren't in memory.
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
        // Most often it has been here before.
        if first && let Some(left) = self.start_known(code) {
            return self.go_on(left);
        }
        // Its bytes are compared each time.
        if first && let Some(plain) = self.decoded.refused(self.regs.get(), &mut self.bus) {
            self.ahead.interpreted = true;
            self.because(Why::Alone);
            return self.plain(plain);
        }
        self.because(Why::NoPlace);
        let Some(place) = self.place() else { return self.interpret() };
        let block = match self.find(code, &place, !first) {
            Ok(block) => block,
            Err(Some(plain)) => {
                (self.ahead.from, self.ahead.missed, self.ahead.interpreted) = (None, false, true);
                self.because(Why::Alone);
                return self.plain(plain);
            }
            Err(None) => return self.interpret(),
        };
        if code.translator.check != 0 {
            return self.checked(code, block, &place.key);
        }
        let Registers::Area(area) = &mut self.regs else { unreachable!("a translator has areas") };
        if (std::mem::take(&mut self.ahead.missed) || first)
            && let Some(id) = self.bus.inside.as_ref().and_then(|i| code.translator.cache.page_of(i, block))
        {
            enter_page(area, &place, id, block);
        }
        if let Some((from, exit)) = self.ahead.from.take() {
            self.link(code, Link { from, exit, to: block.id });
        }
        let left = self.start(code, block);
        self.go_on(left)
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
    fn go_on(&mut self, left: Left) -> Result<(), Stop> {
        if let Some(count) = &mut self.count {
            let (how, why) = match &left {
                Left::Miss { .. } => ("for an access", Why::Miss),
                Left::Interpret => ("for the interpreter", Why::Asked),
                Left::NoBlock { from: Some(_) } => ("at an exit without a link", Why::default()),
                Left::NoBlock { from: None } => ("at an address the jump cache doesn't have", Why::default()),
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
            Left::Miss { .. } | Left::Interpret => self.interpret(),
            Left::NoBlock { from } => {
                (self.ahead.from, self.ahead.missed) = (from, true);
                Ok(())
            }
            Left::Request => Ok(()),
            Left::Exception(e) => deliver(self.regs.get_mut(), &mut self.bus, Event::Exception(e)),
        }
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
    fn checked(&mut self, code: Code<'_>, block: Block, key: &Key) -> Result<(), Stop> {
        let Registers::Area(area) = &mut self.regs else { unreachable!("a translator has areas") };
        area.reset_returns();
        let runs = self.ahead.checked.entry(block.id.0).or_default();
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
            let block = code.translator.cache.find(&inside, key);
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
        }
        if let Some(Verdict::Wrong(wrong)) = &verdict {
            assert!(!alone && code.inner.mail.len() > 1, "{wrong}");
            self.bus.counters.rechecked += 1;
            self.ahead.checked.entry(block.id.0).or_default().alone = ALONE;
        }
        match left {
            Left::Miss { .. } | Left::Interpret => self.interpret(),
            Left::Exception(e) => deliver(self.regs.get_mut(), &mut self.bus, Event::Exception(e)),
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
        let mut text = match code.translator.cache.point(inside, block.entry) {
            Some((key, _)) => format!("block {} at {:x} is of {key:x?}", block.id.0, block.entry),
            None => format!("block {} at {:x} isn't there", block.id.0, block.entry),
        };
        let copies = code.translator.copies.lock().unwrap_or_else(PoisonError::into_inner);
        text += &copies.get(&block.id.0).map_or(", generated".into(), |from| format!(", a copy of {from:x?}"));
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
        let key = Key { pc: s.rip, frame: at & !(PAGE - 1), mode };
        Some(Place { key, entry: entry(s.rip, current_pcid(s.cr3, s.cr4), page) })
    }

    /// The block for `place`, made now if there is none. Without one the interpreter goes first, with the instruction if it is
    /// known; `ask` is whether to look that up.
    fn find(&mut self, code: Code<'_>, place: &Place, ask: bool) -> Result<Block, Option<Plain>> {
        self.bus.counters.lookups += 1;
        let cache = &code.translator.cache;
        assert!(self.bus.counters.lookups != 20_000 || std::env::var_os("EMU_X86_PANIC").is_none(), "planted");
        self.ahead.removals = cache.removals();
        if let Some(block) = self.bus.inside.as_ref().and_then(|i| cache.find(i, &place.key)) {
            return Ok(block);
        }
        if ask && let Some(plain) = self.decoded.refused(self.regs.get(), &mut self.bus) {
            return Err(Some(plain));
        }
        let before = self.bus.counters.spent.enter(Part::Translating);
        let inside = self.bus.inside.as_ref().filter(|_| code.translator.copying);
        let copied = inside.map_or(Copied::Nothing, |i| cache.copy(i, &place.key, &code));
        if let Copied::Block(block) = copied {
            let counters = &mut self.bus.counters;
            (counters.copied, counters.blocks) = (counters.copied + 1, counters.blocks + 1);
            self.ahead.made_one(code);
            self.bus.counters.spent.leave(before);
            return Ok(block);
        }
        self.bus.counters.unfit += u64::from(copied == Copied::Unfit);
        let made = self.make(code, &place.key);
        self.bus.counters.spent.leave(before);
        match made {
            Made::Block => {}
            Made::Never => {
                self.decoded.refuse(self.regs.get(), &mut self.bus);
                return Err(None);
            }
            Made::NotNow => return Err(None),
        }
        // It went out for that, and what others did meanwhile may have taken the block away again.
        self.ahead.removals = cache.removals();
        self.bus.inside.as_ref().and_then(|i| cache.find(i, &place.key)).ok_or(None)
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
                let number = page.map(|id| id.0);
                let made = generate_movable(code.translator.cpu, code.inner.decodes, key, number, bytes, &mut ahead.unit, &mut ahead.moves);
                // The first instruction, which it couldn't translate, was all there.
                if made.is_err() {
                    return Made::Never;
                }
                // It may have stopped because the bytes did: at their end, or at an instruction that goes on after it.
                if len < most && usize::from(ahead.unit.source_len) + MAX_LEN > len {
                    len = most;
                    continue;
                }
                match cache.publish(&source, key, page, &ahead.unit, Some(&ahead.moves), &code) {
                    Ok(_) => break,
                    Err(Refused::Full(seen)) => {
                        // Nobody is in there, and whoever comes back forgets the way first. Of several vCPUs that found
                        // it full, one makes room.
                        let stopped = grace.exclusive(cpu, &|c| code.poke(c));
                        bus.counters.evictions += u64::from(!cache.evict(&stopped, seen, &code).gone().is_empty());
                    }
                    Err(_) => return Made::NotNow,
                }
            }
            bus.counters.blocks += 1;
            ahead.made_one(code);
            Made::Block
        })
    }

    /// The interpreter's instruction, and then what it changed in the area.
    fn interpret(&mut self) -> Result<(), Stop> {
        (self.ahead.from, self.ahead.missed, self.ahead.interpreted) = (None, false, true);
        self.instruction()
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
    use emu_x86walk::{ACCESSED, By, PRESENT, USER, WRITABLE};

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

    /// What [`crate::mmu`]'s known pages must not hide: a block for an address that isn't mapped, or not any more.
    #[test]
    fn a_copy_at_an_address_that_is_not_mapped_is_a_mistake() {
        const AT: u64 = 0x8_0000;
        // The first and the second entry of the upper half, which lead where the first of all does: a copy needs a long address.
        const HERE: u64 = 0xffff_8000_0000_0000 + AT;
        const THERE: u64 = 0xffff_8080_0000_0000 + AT;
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
        let key = Key { pc: THERE, ..cpu.place().expect("mapped").key };
        let copied = code.translator.cache.copy(cpu.bus.inside.as_ref().expect("it went in"), &key, &code);
        let Copied::Block(block) = copied else { panic!("{copied:?}") };
        let refused = |cpu: &mut Vcpu<'_>| {
            go(cpu, THERE);
            assert!(cpu.place().is_none(), "only a mistake gets there");
            go(cpu, THERE);
            let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| cpu.checked(code, block, &key).is_ok()));
            let said = ran.expect_err("nothing is mapped there");
            let said = said.downcast_ref::<String>().expect("a report").clone();
            for part in [
                "went where the interpreter didn't",
                "a copy of Key { pc: ffff800000080000",
                "ffff808000080000, Exception",
                "known: nothing",
            ] {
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
            assert!(cpu.checked(code, block, &place.key).is_ok());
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
        assert!(said.downcast_ref::<String>().is_some_and(|s| s.contains("went where the interpreter didn't")), "{said:?}");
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
}
