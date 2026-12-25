//! Running translated code: finding and making blocks, filling the area's TLB, and what each way out of it asks for.
//!
//! The vCPU's loop calls [`Vcpu::translated`] in place of the interpreter's one instruction. It runs blocks until the loop has
//! something to look at again. Whatever this can't do, or isn't sure of, the interpreter does: it raises the guest's
//! faults itself, so an exception is worked out in one place.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};

use emu_x86cache::{Block, BlockId, Cache, Host, Inside, PageId, Patch, Refused, Removed};
use emu_x86cpu::{CodeMode, CodeSize, CpuState, Event, rflags};
use emu_x86gen::{HostCpu, Key, Point, Unit};
use emu_x86interp::{Stop, deliver};
use emu_x86run::{Area, Blocks, CodeMemory, Error, Left, Remote};
use emu_x86walk::tlb::{Entry, current_pcid, entry};
use emu_x86walk::{Access, Operation, physical};

use emu_x86cache::stats::{self, Got, T, Waste, time};

use crate::check::Trace;
use crate::irq::request;
use crate::mmu::Bus;
use crate::vcpu::{DR7_ENABLED, Plain, Vcpu};
use crate::{Inner, Registers};

const PAGE: u64 = 4096;
/// Bytes of guest code to give the generator: more than its longest block of 64 instructions takes.
const SOURCE: usize = 1024;
/// How often old blocks are cleared away, and how many at a time, so that an eviction stops everybody for less.
const RETIRE_EVERY: u64 = 250;
const RETIRE: usize = 500;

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
    cpu: HostCpu,
    /// `EMU_X86_CHECK`: how many of a block's runs are checked. 0: that is off.
    pub check: u32,
}

impl Translator {
    pub fn new(bytes: u32, ram_pages: usize, cpus: usize) -> Result<Translator, Error> {
        let code = CodeMemory::new(bytes)?;
        let check = match std::env::var("EMU_X86_CHECK").as_deref() {
            Ok("1") => u32::MAX,
            Ok(n) => n.parse().map_err(|_| Error::Unavailable("EMU_X86_CHECK isn't a number".into()))?,
            Err(_) => 0,
        };
        let cache = Cache::new(bytes, ram_pages, cpus).ok_or_else(|| Error::Unavailable("too small a code cache".into()))?;
        let area = |_| Area::new().map(|a| Slot { remote: a.remote(), area: Mutex::new(Some(Box::new(a))) });
        Ok(Translator { cache, code, areas: (0..cpus).map(area).collect::<Result<_, _>>()?, cpu: HostCpu::default(), check })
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
    fn write(&self, at: u32, code: &[u8]) {
        self.translator.code.write(at, code);
    }
    fn patch(&self, patch: Patch) {
        self.translator.code.patch(patch);
    }
    fn serialize(&self) {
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

impl Code<'_> {
    /// Runs `write`, which stores to the `len` bytes at `at` of guest RAM, and takes away the blocks made from them.
    pub fn store(&self, at: u64, len: u64, write: impl FnOnce()) -> Removed {
        self.translator.cache.store(at, len, self, write).1
    }

    /// Returns once no vCPU can still be in one of the blocks. `cpu` as for `emu_x86cache::Grace::start`.
    pub fn settle(&self, removed: &Removed, cpu: Option<usize>) {
        removed.start(&self.inner.grace, cpu).wait(&|c| self.poke(c));
    }
}

/// The cache as the runtime asks it, and the walk for a miss. The vCPU stays inside meanwhile.
struct Found<'a, 'b> {
    code: Code<'a>,
    inside: &'a Inside<'a>,
    bus: RefCell<&'a mut Bus<'b>>,
}

impl Blocks for Found<'_, '_> {
    fn point(&self, host: u32) -> Option<(Key, Point)> {
        let _t = time(T::Point, 64);
        self.code.translator.cache.point(self.inside, host)
    }
    fn block(&self, host: u32) -> Option<BlockId> {
        let _t = time(T::BlockAt, 64);
        self.code.translator.cache.block_at(self.inside, host)
    }

    /// False when the access is the interpreter's: it faults, or reaches a device or a page that holds code, or no
    /// entry could allow it.
    fn fill(&self, area: &mut Area, host: u32, va: u64, access: Access) -> bool {
        let _t = time(T::Fill, 64);
        let mut bus = self.bus.borrow_mut();
        bus.walk_stored = false;
        let s = area.registers();
        let Ok(Some(page)) = bus.page(s, va, access) else { return false };
        // This very block may be one of them.
        if bus.has_unsettled() {
            return false;
        }
        let entry = entry(va, current_pcid(s.cr3, s.cr4), page);
        let frame = physical(page, va) & !(PAGE - 1);
        if bus.is_apic(frame) {
            return false;
        }
        let Some(memory) = bus.memory.page(frame) else { return false };
        let mut writable = page.writable && page.dirty;
        if writable {
            writable = self.code.translator.cache.allow_writes(frame, || area.insert(va, entry, memory, true));
        }
        if !writable {
            area.insert(va, entry, memory, false);
        }
        // The access, or the walk, may write to this block's own bytes. The cache takes the block away for that, but nobody
        // watches them any more if another vCPU had it forgotten before.
        let has = || {
            let _t = time(T::StillHas, 64);
            self.code.translator.cache.still_has(self.inside, host)
        };
        if (writable || bus.walk_stored) && !has() {
            return false;
        }
        let filled = writable || access.kind != Operation::Write;
        bus.counters.entries += u64::from(filled);
        filled
    }
}

/// What a vCPU keeps for translated code.
#[derive(Default)]
pub(crate) struct Ahead {
    /// The exit it last left through, to be linked to the block that is found for it.
    from: Option<(BlockId, u16)>,
    /// It left for want of a block, so the area has no way to the next one.
    missed: bool,
    /// The last instruction was the interpreter's. Those come in runs, so the next one's name is looked up before a block's.
    interpreted: bool,
    unit: Unit,
    made: u64,
    /// How often each block ran, while they are checked.
    checked: HashMap<u32, u32>,
    /// Whose view the area has.
    pcid: Option<u16>,
}

/// Whether blocks do all that this state asks for. They know nothing of a single step, breakpoints, RF, or an instruction
/// that holds interrupts back.
fn suits(s: &CpuState) -> bool {
    s.rflags & (rflags::TF | rflags::RF) == 0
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
        self.pass_on();
        if !suits(self.regs.get()) {
            return self.interpret();
        }
        // Its bytes are compared each time.
        let first = std::mem::take(&mut self.ahead.interpreted);
        let t = time(T::Refused, 64);
        let known = if first { self.decoded.refused(self.regs.get(), &mut self.bus) } else { None };
        drop(t);
        if let Some(plain) = known {
            stats::got(Got::Known);
            stats::came(stats::From::Alone);
            self.ahead.interpreted = true;
            return self.plain(plain);
        }
        let t = time(T::Place, 64);
        let place = self.place();
        drop(t);
        let Some(place) = place else {
            stats::got(Got::Nothing);
            stats::came(stats::From::Alone);
            return self.interpret();
        };
        let block = match self.find(code, &place, !first) {
            Ok(block) => block,
            Err(Some(plain)) => {
                stats::got(Got::Known);
                stats::came(stats::From::Alone);
                (self.ahead.from, self.ahead.missed, self.ahead.interpreted) = (None, false, true);
                return self.plain(plain);
            }
            Err(None) => {
                stats::came(stats::From::Alone);
                return self.interpret();
            }
        };
        if code.translator.check != 0 {
            return self.checked(code, block);
        }
        let Registers::Area(area) = &mut self.regs else { unreachable!("a translator has areas") };
        if std::mem::take(&mut self.ahead.missed) {
            let t = time(T::Number, 64);
            let id = code.translator.cache.page(&place.key);
            drop(t);
            if let Some(id) = id {
                let _t = time(T::Enter, 64);
                enter_page(area, &place, id, block);
            }
        }
        if let Some((from, exit)) = self.ahead.from.take() {
            let _t = time(T::Link, 64);
            code.translator.cache.link(from, exit, block.id, &code);
        }
        let t = time(T::Run, 64);
        let left = self.start(code, block);
        drop(t);
        stats::came(match &left {
            Left::Miss { .. } => stats::From::Missed,
            Left::Interpret => stats::From::Asked,
            Left::NoBlock { from: Some(_) } => stats::From::Exit,
            Left::NoBlock { from: None } => stats::From::Indirect,
            Left::Request => stats::From::Request,
            Left::Exception(_) => stats::From::Raised,
        });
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
        let Registers::Area(area) = &mut self.regs else { unreachable!("a translator has areas") };
        self.bus.counters.entries += 1;
        let inside = self.bus.inside.take().expect("the loop goes in");
        let found = Found { code, inside: &inside, bus: RefCell::new(&mut self.bus) };
        let left = area.run(&code.translator.code, &code.inner.memory, &found, block);
        self.bus.inside = Some(inside);
        self.bus.settle();
        left
    }

    /// One block, compared with what the interpreter makes of it. It leaves at its end: nothing leads out of it.
    #[cold]
    fn checked(&mut self, code: Code<'_>, block: Block) -> Result<(), Stop> {
        let Registers::Area(area) = &mut self.regs else { unreachable!("a translator has areas") };
        area.reset_returns();
        let runs = self.ahead.checked.entry(block.id.0).or_default();
        // It stays inside, or `block` might not be there afterwards.
        let inside = self.bus.inside.take();
        let trace = (*runs < code.translator.check).then(|| Trace::new(area.state(), &mut self.bus));
        self.bus.inside = inside;
        *runs = runs.saturating_add(1);
        if self.bus.has_unsettled() {
            self.bus.settle();
            return Ok(());
        }
        let left = self.start(code, block);
        if let Some(wrong) = trace.and_then(|t| t.wrong(self.regs.get(), self.bus.memory, &left)) {
            panic!("{wrong}");
        }
        match left {
            Left::Miss { .. } | Left::Interpret => self.interpret(),
            Left::Exception(e) => deliver(self.regs.get_mut(), &mut self.bus, Event::Exception(e)),
            Left::NoBlock { .. } | Left::Request => Ok(()),
        }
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
        let t = time(T::Find, 64);
        let found = self.bus.inside.as_ref().and_then(|i| cache.find(i, &place.key));
        drop(t);
        if let Some(block) = found {
            stats::got(Got::Found);
            return Ok(block);
        }
        if ask && let Some(plain) = self.decoded.refused(self.regs.get(), &mut self.bus) {
            return Err(Some(plain));
        }
        let t = time(T::Make, 1);
        let made = self.make(code, &place.key);
        drop(t);
        stats::got(match made {
            Made::Block => Got::Made,
            Made::Never => Got::Never,
            Made::NotNow => Got::NotNow,
        });
        match made {
            Made::Block => {}
            Made::Never => {
                self.decoded.refuse(self.regs.get(), &mut self.bus);
                return Err(None);
            }
            Made::NotNow => return Err(None),
        }
        // It went out for that, and what others did meanwhile may have taken the block away again.
        self.bus.inside.as_ref().and_then(|i| cache.find(i, &place.key)).ok_or(None)
    }

    /// Translates the block at `key`.
    fn make(&mut self, code: Code<'_>, key: &Key) -> Made {
        let (cache, grace) = (&code.translator.cache, &code.inner.grace);
        let from = key.pc & (PAGE - 1);
        let len = SOURCE.min((PAGE - from) as usize);
        let (first, last) = (from >> 6, (from + len as u64 - 1) >> 6);
        let lines = u64::MAX >> (63 - (last - first)) << first;
        let ahead = &mut self.ahead;
        let page = cache.page(key);
        let number = page.map(|id| id.0);
        self.bus.outside(|bus| {
            let cpu = Some(bus.cpu);
            // Without evictions, which count by themselves.
            let mut start = std::time::Instant::now();
            loop {
                let t = time(T::Watch, 1);
                let source = cache.watch(key.frame, lines).clear(cache, grace, cpu, &code).wait(cache, &code);
                drop(t);
                let t = time(T::Generate, 1);
                let mut bytes = [0; SOURCE];
                if !bus.memory.read(key.frame + from, &mut bytes[..len]) {
                    stats::wasted(Waste::NoBytes, start.elapsed().as_nanos() as u64);
                    return Made::NotNow;
                }
                emu_x86gen::COUNT_AT.store(stats::attempt(), std::sync::atomic::Ordering::Relaxed);
                let mut counts = emu_x86gen::Counts::default();
                let made = emu_x86gen::generate_counting(
                    code.translator.cpu,
                    code.inner.decodes,
                    key,
                    number,
                    &bytes[..len],
                    &mut ahead.unit,
                    &mut counts,
                );
                drop(t);
                if made.is_err() {
                    stats::wasted(Waste::Never, start.elapsed().as_nanos() as u64);
                    return Made::Never;
                }
                let taken = &bytes[..usize::from(ahead.unit.source_len)];
                stats::source(taken, counts.instructions, parts(code.inner.decodes, key.pc, taken, ahead.unit.exits.len()));
                let t = time(T::Publish, 1);
                let published = cache.publish(&source, key, page, &ahead.unit, &code);
                drop(t);
                match published {
                    Ok(_) => break,
                    Err(Refused::Full(seen)) => {
                        stats::wasted(Waste::Full, start.elapsed().as_nanos() as u64);
                        let _t = time(T::Evict, 1);
                        // Nobody is in there, and whoever comes back forgets the way first. Of several vCPUs that found
                        // it full, one makes room.
                        let stopped = grace.exclusive(cpu, &|c| code.poke(c));
                        bus.counters.evictions += u64::from(!cache.evict(&stopped, seen, &code).gone().is_empty());
                        start = std::time::Instant::now();
                    }
                    Err(_) => {
                        stats::wasted(Waste::Changed, start.elapsed().as_nanos() as u64);
                        return Made::NotNow;
                    }
                }
            }
            stats::cost(start.elapsed().as_nanos() as u64);
            bus.counters.blocks += 1;
            ahead.made += 1;
            if ahead.made.is_multiple_of(RETIRE_EVERY) {
                let _t = time(T::Retire, 1);
                cache.retire(RETIRE, &code);
            }
            Made::Block
        })
    }

    /// The interpreter's instruction, and then what it changed in the area.
    fn interpret(&mut self) -> Result<(), Stop> {
        (self.ahead.from, self.ahead.missed, self.ahead.interpreted) = (None, false, true);
        self.instruction()
    }
}

/// TEMPORARY: what of a block depends on its address (`stats::PARTS`).
fn parts(model: &emu_x86dec::Model, pc: u64, source: &[u8], exits: usize) -> [u8; stats::PARTS.len()] {
    use emu_x86dec::{Flow, Mode, Op, Operand};
    let mut n = [0u8; stats::PARTS.len()];
    n[9] = exits as u8;
    let away = |to: u64| (to ^ pc) & !(PAGE - 1) != 0;
    let mut at = 0;
    while let Ok(insn) = emu_x86dec::decode(model, Mode::Bits64, &source[at..], pc + at as u64) {
        at += insn.bytes().len();
        let end = pc + at as u64;
        if insn.mem().is_some_and(|m| m.rip_relative) {
            n[usize::from(insn.op() == Op::Lea)] += 1;
        }
        let near = if let Some(Operand::Near(to)) = insn.operand(0) { Some(to) } else { None };
        match insn.flow() {
            Flow::Call | Flow::IndirectCall => {
                n[2] += 1;
                n[3] += u8::from(near.is_none());
            }
            Flow::Return => n[4] += 1,
            Flow::IndirectBranch => n[5] += 1,
            Flow::ConditionalBranch => n[7] += u8::from(near.is_some_and(away) || away(end)),
            Flow::Next if at >= source.len() => n[8] += u8::from(away(end)),
            _ => {}
        }
        if matches!(insn.flow(), Flow::Call | Flow::UnconditionalBranch) {
            n[6] += u8::from(near.is_some_and(away));
        }
        if at >= source.len() {
            break;
        }
    }
    n
}

/// Lets linked blocks and indirect jumps go to `block`.
fn enter_page(area: &mut Area, place: &Place, id: PageId, block: Block) {
    area.set_page(&place.key, place.entry, id);
    area.set_jump(&place.key, block);
}

#[cfg(all(test, target_os = "linux", target_arch = "x86_64"))]
mod tests {
    use emu_x86walk::By;

    use super::*;
    use crate::mmu::tests::{Rig, kernel};

    /// Nobody watches the bytes of a block that is forgotten, so a store to them from inside it wouldn't be noticed.
    #[test]
    fn a_vcpu_goes_on_only_in_a_block_that_the_cache_still_has() {
        const MINE: u64 = 0x8_0000;
        const OTHER: u64 = 0x8_1000;
        let mut r = Rig::new(2);
        r.inner.translator = Some(Translator::new(1 << 20, 256, 2).expect("a translator"));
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
        let found = Found { code, inside: &inside, bus: RefCell::new(&mut cpu.bus) };
        let mut fill = |block, va, kind| found.fill(area, block, va, Access { kind, by: By::Supervisor });

        assert!(fill(mine, MINE + 0x800, Operation::Read));
        assert!(!fill(mine, MINE + 0x800, Operation::Write), "the page holds code");
        assert!(fill(mine, 0x9_0000, Operation::Write));
        // Another vCPU's store.
        let removed = code.store(MINE, 1, || ());
        assert_eq!(removed.gone().len(), 1);
        assert!(!fill(mine, MINE + 0x800, Operation::Write), "the page is anybody's now, and the block stale after that");
        assert!(fill(other, MINE + 0x800, Operation::Write));
        // The first walk to a page sets a bit in its table, which may be the block's bytes as well.
        assert!(!fill(mine, 0x9_1000, Operation::Read) && fill(mine, 0x9_1000, Operation::Read));
        assert!(fill(other, 0x9_2000, Operation::Read));
    }
}
