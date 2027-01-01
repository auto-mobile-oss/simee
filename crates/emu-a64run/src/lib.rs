//! Running translated A64 code on an arm64 host (#6235, docs/design/arm64-translator.md "The
//! translator"): the code cache, one vCPU's area and software TLB, and the loop that moves between
//! translated code and the interpreter.
//!
//! A [`Translator`] is one vCPU's: its area, TLB and what it knows of the guest's code are its
//! own. Its code cache can be shared with the translators [`Translator::sibling`] makes (`cache.rs`
//! has the rules). What another vCPU invalidates has to reach it through
//! [`Translator::flush_tlb`] and [`Translator::code_changed`].
//!
//! [`Translator::run`] stands where `emu_a64interp::step` stands in a vCPU's loop. It runs what it
//! can as translated code, hands the rest to the interpreter one instruction at a time, and comes
//! back when the caller has something to do.
//!
//! The guest controls every input. Translated code reaches memory only through its TLB, whose
//! entries are pages of the guest RAM given to [`Translator::map`].

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use emu_a64cpu::{CpuState, Vector, sctlr};
#[cfg(target_arch = "aarch64")]
use emu_a64gen::Feature;
use emu_a64gen::{Features, Mode, Reason, area};
use emu_a64interp::{Env, Mmu, Step, Tlbi, fp_trapped, step};
use emu_a64walk::{Access, Memory, Page, Reach, Walked};
use emu_hvf::{HostMemory, HostView};

mod cache;
#[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
mod code;
#[cfg(not(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos"))))]
#[path = "elsewhere.rs"]
mod code;
mod counts;
mod table;
#[cfg(all(test, target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
mod tests;

use cache::{Cache, Chunk, Cpu, Found, Key, Linked, Lookup, Published, Quickly, Refused, Verified};
use code::Area;
use counts::{Class, Counts};

/// How many lookups of a block, and of a fetch's page, are remembered (`EMU_ARM_RECENT` sets the
/// first, a power of two).
const RECENT: usize = 1 << 16;
const FETCHES: usize = 1024;

/// How many sets of translation registers are told apart before what was learned under them is
/// forgotten: what a tag has bits for.
const REGIMES: usize = 511;

/// A tag is the generation's low 8 bits, its page's generation's 8, the regime's 9 and the mode's 4.
/// Tag 0 is no lookup.
const GENERATION_BITS: u32 = 8;

/// How many pages have a generation of their own (a page's number modulo this), for a `TLBI` of one address.
const PAGE_GENERATIONS: usize = 4096;

/// A page's number in a `TLBI`'s address or a guest address: bits 55:12, 44 bits (a `TLBI` names no higher bit, and a
/// kernel address has them set).
const PAGE_BITS: u64 = 0x0000_0fff_ffff_ffff;

/// How often a block is made again when code changes as it is made, before giving up.
const TRIES: usize = 4;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("translated code runs on arm64 Linux and macOS hosts only")]
    Unavailable,
    #[error("can't map {0}")]
    Map(&'static str),
}

/// What [`Translator::run`] came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ran {
    /// What the last instruction's step was, [`Step::Next`] when the caller only has to look
    /// around.
    pub step: Step,
    /// Guest instructions run.
    pub instructions: u64,
    /// The interrupt offered was taken.
    pub interrupted: bool,
}

/// What a translator has done since it was made.
#[derive(Clone, Copy, Debug, Default)]
pub struct Stats {
    /// Guest instructions run as translated code, and by the interpreter.
    pub translated: u64,
    pub interpreted: u64,
    /// Blocks made, and times a region of the cache was emptied (by any vCPU sharing it).
    pub blocks: u64,
    pub flushes: u64,
    /// Times translated code came out for the interpreter, and for the TLB.
    pub left: u64,
    pub misses: u64,
}

/// What a lookup of the block at an address came to: good while the tag says the generation,
/// the registers and the mode are the translator's. `at` is 0 where the first instruction isn't
/// translated.
#[derive(Clone, Copy)]
struct Recent {
    pc: u64,
    tag: u32,
    at: u32,
}

/// The physical page a fetch from a virtual page goes to, good for the same time.
#[derive(Clone, Copy, Default)]
struct Fetch {
    page: u64,
    user: bool,
    generation: u64,
    regime: u32,
    physical: u64,
}

struct Ram {
    base: u64,
    view: HostView,
    host: u64,
}

/// One vCPU's translated code and its software TLB.
pub struct Translator {
    /// The code and the books of blocks, shared with the other vCPUs' translators.
    cache: Arc<Cache>,
    cpu: Arc<Cpu>,
    /// Where this one puts the blocks it makes.
    chunk: Option<Chunk>,
    /// The eviction count the lookups below are of, and the last block number this thread
    /// synchronized for.
    seen: u64,
    synced: u64,
    area: Area,
    /// In front of the cache's index and the page walk, which cost more than the code they lead to.
    recent: Box<[Recent]>,
    fetches: Box<[Fetch]>,
    /// Counts the times a `TLBI` or a change of code made what `recent` and `fetches` hold wrong.
    /// A change of the translation registers doesn't: see `regime`.
    generation: u64,
    /// Which of the sets of registers seen is the CPU's now, so that a guest switching between
    /// address spaces (every kernel entry with KPTI does) finds what it learned under each when it
    /// comes back. What the area holds is not tagged, and is emptied at each switch.
    regime: u32,
    regimes: HashMap<[u64; 5], u32, Quickly>,
    /// Counts the `TLBI`s of one address for each page (by number modulo `PAGE_GENERATIONS`): what `recent` holds of
    /// the page is good while its tag says the count it was made at.
    page_generation: Box<[u8]>,
    /// The largest page or block the guest's tables have led a fetch to, in bits: a `TLBI` of an address drops the
    /// lookups of every address in its block.
    max_shift: u32,
    /// The largest page or block a fill of the area's TLB was cut from since that was last emptied,
    /// in bits: a `TLBI` of an address drops every slot in its block.
    tlb_shift: u32,
    /// The regime each view's jump cache in the area was filled under.
    jump_regime: [u32; area::VIEWS as usize],
    ram: Vec<Ram>,
    /// The registers the TLB's entries came from.
    registers: [u64; 5],
    /// The optional instructions this host's CPU runs.
    host: Features,
    /// EL0 is the caller's to run.
    leaves_at_el0: bool,
    stats: Stats,
    counts: Box<Counts>,
}

impl Translator {
    /// A translator with a code cache of its own.
    pub fn new() -> Result<Translator, Error> {
        Translator::over(Cache::new()?)
    }

    /// Another vCPU's translator, with the code cache of this one: what either makes the other
    /// runs. It has its own TLB, and RAM to [`Translator::map`].
    pub fn sibling(&self) -> Result<Translator, Error> {
        Translator::over(self.cache.clone())
    }

    pub(crate) fn over(cache: Arc<Cache>) -> Result<Translator, Error> {
        let host = host_features();
        let mut translator = Translator {
            cpu: cache.register(),
            cache,
            chunk: None,
            seen: 0,
            synced: 0,
            area: Area::new()?,
            recent: vec![Recent { pc: 0, tag: 0, at: 0 }; recent_entries()].into(),
            fetches: vec![Fetch::default(); FETCHES].into(),
            generation: 1,
            regime: 0,
            regimes: HashMap::default(),
            page_generation: vec![0; PAGE_GENERATIONS].into(),
            max_shift: 12,
            tlb_shift: 12,
            jump_regime: [0; area::VIEWS as usize],
            ram: Vec::new(),
            registers: [0; 5],
            host,
            leaves_at_el0: false,
            stats: Stats::default(),
            counts: Box::default(),
        };
        translator.empty_tlb();
        Ok(translator)
    }

    /// Guest RAM at physical address `base`: what code is read from and what translated loads and
    /// stores reach. The rest of memory is the interpreter's.
    pub fn map(&mut self, base: u64, ram: Arc<dyn HostMemory>) {
        let host = ram.range().as_ptr().addr() as u64;
        self.ram.push(Ram { base, view: HostView::new(ram), host });
    }

    /// Makes [`Translator::run`] come back as soon as the CPU is at EL0, for a caller that runs
    /// the guest's user code some other way.
    pub fn leave_at_el0(&mut self) {
        self.leaves_at_el0 = true;
    }

    pub fn stats(&self) -> Stats {
        Stats { flushes: self.cache.evictions(), ..self.stats }
    }

    /// What it has left to the interpreter and why it has dropped what it made, in one line.
    pub fn report(&self) -> String {
        let hz = code::Code::tick_hz() as f64;
        let c = &self.counts;
        format!(
            "{}; {}; in seconds: table lookups {:.1}, entering code {:.1}, linking {:.1}, hashing pages {:.1}; {}",
            c.report(),
            self.cache.report(),
            c.lookup_ticks as f64 / hz,
            c.enter_ticks as f64 / hz,
            c.link_ticks as f64 / hz,
            c.hash_ticks as f64 / hz,
            resident()
        )
    }

    /// Forgets every translation of an address: the TLB and the jump caches. For an invalidation
    /// of another vCPU's.
    pub fn flush_tlb(&mut self) {
        self.flush_tlbi(&[Tlbi::All]);
    }

    /// As [`Translator::flush_tlb`], for these operations: one address forgets that page's lookups
    /// and keeps the rest.
    pub fn flush_tlbi(&mut self, items: &[Tlbi]) {
        self.counts.flushed_asked += 1;
        self.forget_translations(items);
    }

    /// What `TLBI`s of the guest's drop. An operation by address drops the lookups of blocks and
    /// the jump caches' entries of its page, and the area's TLB's slots of its block (the area holds
    /// only what the current registers translate, so the ASID of the operation changes nothing);
    /// the others empty all of it.
    fn forget_translations(&mut self, items: &[Tlbi]) {
        let mut addresses = Vec::new();
        for item in items {
            match *item {
                Tlbi::Address { va, .. } | Tlbi::EveryAsid { va } => addresses.push(va),
                Tlbi::All | Tlbi::Asid(_) => return self.empty_tlb(),
            }
        }
        // Each block once: a batch may name several pages of one.
        addresses.sort_unstable();
        let shift = self.max_shift;
        let mut last = None;
        for &va in &addresses {
            if last != Some(va >> shift) {
                last = Some(va >> shift);
                self.forget_page((va >> 12) & PAGE_BITS);
            }
        }
        addresses.dedup_by_key(|va| *va >> self.tlb_shift);
        for va in addresses {
            self.forget_area_slots(va);
        }
    }

    /// Empties the slots of the area's TLB whose page is in the block `va` is in, as large as any
    /// page the TLB was filled from.
    fn forget_area_slots(&mut self, va: u64) {
        let shift = self.tlb_shift;
        for view in 0..area::VIEWS {
            for write in [false, true] {
                let table = area::tlb(view, write);
                // A page's own slot, for pages that are the largest; every slot for a block.
                let slots = if shift == 12 { area::page_index(va)..area::page_index(va) + 1 } else { 0..area::PAGES };
                for slot in slots {
                    if area::dropped_by(self.area.get(table + 16 * slot), va, shift) {
                        self.area.set(table + 16 * slot, area::empty_page(slot));
                        self.counts.tlb_slots_dropped += 1;
                    }
                }
            }
        }
    }

    fn forget_page(&mut self, page: u64) {
        self.counts.flushed_pages += 1;
        let block = page >> (self.max_shift - 12);
        let slot = block as usize % PAGE_GENERATIONS;
        self.page_generation[slot] = self.page_generation[slot].wrapping_add(1);
        if self.page_generation[slot] == 0 {
            // Tags from 256 counts ago could say this one's.
            self.forget_lookups();
        }
        let shift = self.max_shift - 12;
        if shift == 0 {
            let known = &mut self.fetches[page as usize % FETCHES];
            if known.page & PAGE_BITS == page {
                *known = Fetch::default();
            }
        } else {
            for known in self.fetches.iter_mut() {
                if (known.page & PAGE_BITS) >> shift == block {
                    *known = Fetch::default();
                }
            }
        }
        for view in 0..area::VIEWS {
            for entry in 0..area::JUMPS {
                let at = area::jump_cache(view) + 16 * entry;
                if ((self.area.get(at) >> 12) & PAGE_BITS) >> shift == block {
                    self.area.set(at, area::empty_jump(entry));
                }
            }
        }
    }

    /// Forgets what was learned of where addresses lead.
    fn forget_lookups(&mut self) {
        self.generation += 1;
        // A tag keeps the generation's low bits: when they come round to nothing, so does every
        // tag that may still say one.
        if self.generation & ((1 << GENERATION_BITS) - 1) == 0 {
            self.recent.fill(Recent { pc: 0, tag: 0, at: 0 });
            self.generation += 1;
        }
    }

    fn empty_jumps(&mut self) {
        self.forget_lookups();
        self.empty_area_jumps();
    }

    fn empty_area_jumps(&mut self) {
        for view in 0..area::VIEWS {
            self.empty_view_jumps(view);
            // Empty is right under any registers.
            self.jump_regime[view as usize] = self.regime;
        }
    }

    fn empty_view_jumps(&mut self, view: u32) {
        for entry in 0..area::JUMPS {
            self.area.set(area::jump_cache(view) + 16 * entry, area::empty_jump(entry));
        }
    }

    /// Before code of `view` runs: its jump cache is the one filled under the registers the CPU
    /// has now, or empty. A write of a translation register doesn't empty them: a guest that writes
    /// `TTBR1_EL1` at every kernel entry finds each view's cache as it left it when it comes back.
    fn jumps_for(&mut self, view: u32) {
        if self.jump_regime[view as usize] != self.regime {
            self.empty_view_jumps(view);
            self.jump_regime[view as usize] = self.regime;
        }
    }

    fn empty_tlb(&mut self) {
        self.empty_jumps();
        self.empty_area_tlb();
    }

    fn empty_area_tlb(&mut self) {
        self.empty_area_jumps();
        self.empty_area_tables();
    }

    fn empty_area_tables(&mut self) {
        self.tlb_shift = 12;
        for view in 0..area::VIEWS {
            for write in [false, true] {
                for slot in 0..area::PAGES {
                    self.area.set(area::tlb(view, write) + 16 * slot, area::empty_page(slot));
                }
            }
        }
    }

    /// The guest says code at this physical address, or anywhere, may have changed.
    pub fn code_changed(&mut self, address: Option<u64>) {
        match address {
            None => {
                self.counts.code_all += 1;
                self.cache.drop_all();
                self.empty_tlb();
            }
            // A block is linked only to blocks of its own page, so a page's go together and leave
            // no way into them but the jump caches, which this empties. Their code stays until
            // the region is evicted.
            Some(address) => {
                if self.cache.drop_page(address & !0xfff) {
                    self.counts.code_page += 1;
                }
            }
        }
        // Another vCPU may have taken the blocks out: this one may still hold them.
        self.empty_jumps();
    }

    /// Runs up to `budget` instructions on `cpu`, taking `pending` as soon as PSTATE allows. Comes
    /// back for a step that isn't [`Step::Next`], after an instruction that reached outside the
    /// CPU, and when the budget is spent.
    pub fn run<E: Env>(&mut self, cpu: &mut CpuState, mmu: &mut Mmu, env: &mut E, pending: Option<Vector>, budget: u64) -> Ran {
        let mut ran = Ran { step: Step::Next, instructions: 0, interrupted: false };
        while ran.instructions < budget {
            if !ran.interrupted
                && let Some(vector) = pending
                && cpu.interrupt(vector)
            {
                ran.interrupted = true;
                return ran;
            }
            if self.leaves_at_el0 && cpu.pstate.el == 0 && ran.instructions > 0 {
                return ran;
            }
            self.sync(cpu);
            let left = budget - ran.instructions;
            // A caller that runs EL0 itself hears of no invalidation EL0 makes there.
            let theirs = self.leaves_at_el0 && cpu.pstate.el == 0;
            let outcome = match view(cpu).filter(|_| !theirs) {
                Some(view) => {
                    self.jumps_for(view);
                    self.pin();
                    let outcome = match self.find(cpu, view) {
                        Some(entry) => self.execute(cpu, entry, pending.is_some() && !ran.interrupted, left, &mut ran.instructions),
                        None => Outcome::Interpret,
                    };
                    self.cache.unpin(&self.cpu);
                    outcome
                }
                None => Outcome::Interpret,
            };
            if outcome == Outcome::Look || ran.instructions >= budget {
                continue;
            }
            self.note(cpu);
            let (came, outside) = self.interpret(cpu, mmu, env);
            ran.instructions += 1;
            if came != Step::Next {
                ran.step = came;
                return ran;
            }
            if outside {
                return ran;
            }
        }
        ran
    }

    /// Counts the instruction at the PC, which the interpreter is about to run.
    fn note(&mut self, cpu: &CpuState) {
        if view(cpu).is_none() || cpu.sys.sctlr & sctlr::M == 0 {
            self.counts.untranslated_state += 1;
            return;
        }
        let Some(physical) = self.fetch(cpu, cpu.pc) else { return };
        let mut word = [0; 4];
        if let Some((ram, offset)) = self.ram(physical, 4)
            && ram.view.read(offset, &mut word)
        {
            let class = Class::of(u32::from_le_bytes(word));
            self.counts.note(class);
        }
    }

    /// One instruction on the interpreter, and whether it reached outside the CPU and the RAM.
    fn interpret<E: Env>(&mut self, cpu: &mut CpuState, mmu: &mut Mmu, env: &mut E) -> (Step, bool) {
        let mut watch = Watch { env, ram: &self.ram, outside: false, tlbi: Vec::new(), code: Vec::new() };
        let came = step(cpu, mmu, &mut watch);
        let Watch { outside, tlbi, code, .. } = watch;
        if !tlbi.is_empty() {
            self.counts.flushed_tlbi += 1;
            self.forget_translations(&tlbi);
        }
        for address in code {
            self.code_changed(address);
        }
        self.stats.interpreted += 1;
        (came, outside)
    }

    /// Empties what the registers no longer allow, however they were written.
    fn sync(&mut self, cpu: &CpuState) {
        let s = &cpu.sys;
        let registers = [s.tcr, s.ttbr0, s.ttbr1, s.sctlr, s.mair];
        if registers != self.registers {
            self.registers = registers;
            self.counts.flushed_registers += 1;
            // The TLB's entries name pages by the registers they came from, and aren't tagged; each view's jump
            // cache is, and is looked at when code of the view runs (`jumps_for`).
            self.empty_area_tables();
            self.regime = self.regime_of(registers);
        }
    }

    /// The number of a set of registers, new to this translator or not.
    fn regime_of(&mut self, registers: [u64; 5]) -> u32 {
        if let Some(&known) = self.regimes.get(&registers) {
            return known;
        }
        if self.regimes.len() >= REGIMES {
            // Forgetting them all leaves what was learned under the numbers no number.
            self.regimes.clear();
            self.forget_lookups();
            // And the jump caches filled under them: no regime has these numbers.
            self.jump_regime = [u32::MAX; area::VIEWS as usize];
        }
        let number = self.regimes.len() as u32 + 1;
        self.regimes.insert(registers, number);
        self.counts.regimes += 1;
        number
    }

    fn mode(&self, cpu: &CpuState, view: u32) -> Mode {
        let check = if view == 0 { sctlr::SA0 } else { sctlr::SA };
        Mode { view, memory: cpu.sys.sctlr & sctlr::A == 0, check_sp: cpu.sys.sctlr & check != 0, host: self.host }
    }

    fn ram(&self, physical: u64, len: u64) -> Option<(&Ram, u64)> {
        ram_at(&self.ram, physical, len)
    }

    /// The page an access goes to, when it may and it is ordinary memory in RAM.
    fn walk(&self, cpu: &CpuState, va: u64, access: Access) -> Option<(u64, u32)> {
        let translation = cpu.translation();
        let Walked::Mapped(page) = emu_a64walk::walk(&mut Tables(&self.ram), &translation, va, access) else { return None };
        normal(cpu, page).then(|| (emu_a64walk::physical(page, va), page.shift))
    }

    /// The physical address a fetch from `va` goes to.
    fn fetch(&mut self, cpu: &CpuState, va: u64) -> Option<u64> {
        let (page, user) = (va >> 12, cpu.pstate.el == 0);
        let slot = page as usize % FETCHES;
        let known = self.fetches[slot];
        if known.generation == self.generation && known.regime == self.regime && known.page == page && known.user == user {
            return Some(known.physical | (va & 0xfff));
        }
        let (physical, shift) = self.walk(cpu, va, Access { reach: Reach::Fetch, unprivileged: user })?;
        if shift > self.max_shift {
            // What was learned under smaller pages names none of this one's.
            self.max_shift = shift;
            self.empty_jumps();
        }
        self.fetches[slot] = Fetch { page, user, generation: self.generation, regime: self.regime, physical: physical & !0xfff };
        Some(physical)
    }

    /// Holds the cache at its eviction count while this translator looks at it and runs what it
    /// has: a region is written again only when no one holds it at an older count. What was
    /// learned at another count is forgotten.
    fn pin(&mut self) {
        let epoch = self.cache.pin(&self.cpu);
        if epoch != self.seen {
            self.seen = epoch;
            self.empty_jumps();
            // A region may be written again, with code this thread may have fetched the old of.
            code::Code::synchronize();
        }
        if self.chunk.is_some_and(|c| c.epoch != epoch) {
            self.chunk = None;
        }
    }

    /// Where a block goes, in this translator's chunk or a new one.
    fn room(&mut self, words: usize) -> Option<usize> {
        if let Some(chunk) = self.chunk
            && chunk.end - chunk.next >= words
        {
            return Some(chunk.next);
        }
        let chunk = self.cache.chunk();
        if chunk.is_none() {
            self.counts.no_chunk += 1;
        }
        self.chunk = chunk;
        self.chunk.filter(|c| c.end - c.next >= words).map(|c| c.next)
    }

    /// What a lookup of the block at `pc` is good for.
    fn tag(&self, pc: u64, mode: &Mode) -> u32 {
        let page = self.page_generation[(((pc >> 12) & PAGE_BITS) >> (self.max_shift - 12)) as usize % PAGE_GENERATIONS];
        ((self.generation as u32 & ((1 << GENERATION_BITS) - 1)) << 24)
            | u32::from(page) << 16
            | (self.regime << 4)
            | cache::mode_bits(mode) as u32
    }

    /// The block at the PC, made if it has to be.
    fn find(&mut self, cpu: &CpuState, view: u32) -> Option<usize> {
        let pc = cpu.pc;
        // With the MMU off, or a PC the fetch would fault for, the interpreter runs.
        if cpu.sys.sctlr & sctlr::M == 0 || pc & 3 != 0 {
            return None;
        }
        let mode = self.mode(cpu, view);
        let tag = self.tag(pc, &mode);
        // The regime spreads one address of several address spaces over several entries.
        let slot = ((pc >> 2) as usize ^ (self.regime as usize).wrapping_mul(0x9e5)) & (self.recent.len() - 1);
        let known = self.recent[slot];
        if known.tag == tag && known.pc == pc {
            self.counts.recent_hits += 1;
            return (known.at != 0).then_some(known.at as usize);
        }
        let physical = self.fetch(cpu, pc)?;
        let key = Key { pc, page: physical & !0xfff, mode };
        let from = code::Code::ticks();
        let looked = self.cache.lookup(&key);
        self.counts.lookup_ticks += code::Code::ticks() - from;
        let found = match looked {
            Lookup::Hit(found) => {
                self.counts.found += 1;
                found
            }
            Lookup::Stale(all) => {
                let drops = self.cache.drops();
                let from = code::Code::ticks();
                let hash = page_hash(&self.ram, key.page)?;
                self.counts.hash_ticks += code::Code::ticks() - from;
                match self.cache.verify(&key, hash, all, drops) {
                    Verified::Yes(found) => {
                        self.counts.verified += 1;
                        found
                    }
                    Verified::Changed => {
                        self.counts.changed += 1;
                        self.make(key)?
                    }
                    // Code changed while the page was read: the interpreter runs, and this is asked again.
                    Verified::Again => return None,
                }
            }
            Lookup::Miss => self.make(key)?,
        };
        // The tag is made again: making the block may have emptied what it counts.
        let tag = self.tag(pc, &mode);
        let at = found.map_or(0, |f| f.at as u32);
        self.recent[slot] = Recent { pc, tag, at };
        found.map(|f| f.at)
    }

    /// Makes the branch at `site` go to the block at `at`, the one at the PC.
    fn link(&mut self, cpu: &CpuState, view: u32, site: usize, at: usize) {
        let Some(physical) = self.fetch(cpu, cpu.pc) else { return };
        let key = Key { pc: cpu.pc, page: physical & !0xfff, mode: self.mode(cpu, view) };
        let Lookup::Hit(Some(found)) = self.cache.lookup(&key) else { return };
        if found.at != at {
            return;
        }
        let from = code::Code::ticks();
        let linked = self.cache.link(site, &key, found);
        self.counts.link_ticks += code::Code::ticks() - from;
        match linked {
            Linked::Made => self.counts.linked += 1,
            Linked::Later => self.counts.link_later += 1,
            Linked::Not => {}
        }
    }

    /// Makes the block for `key`, whose first instruction is at `physical`, and puts it in the
    /// cache. `None`: there is no room now, or what the bytes are keeps changing.
    fn make(&mut self, key: Key) -> Option<Option<Found>> {
        let pc = key.pc;
        for _ in 0..TRIES {
            let (drops, all) = (self.cache.drops(), self.cache.all());
            // The page is read once, and the block and the hash are of that copy.
            let mut page = [0; 0x1000];
            let (ram, offset) = self.ram(key.page, 0x1000)?;
            if !ram.view.read(offset, &mut page) {
                return None;
            }
            let began = Instant::now();
            let from = code::Code::ticks();
            let hash = cache::hash_page(&page);
            self.counts.hash_ticks += code::Code::ticks() - from;
            let start = (pc & 0xfff) as usize;
            let room = (0x1000 - start).min(4 * emu_a64gen::LIMIT);
            let words: Vec<u32> = page[start..start + room].as_chunks::<4>().0.iter().map(|&w| u32::from_le_bytes(w)).collect();
            let mut at = self.room(self.cache.geometry.least)?;
            let mut made = emu_a64gen::block(pc, &words, key.mode, at as u32, &self.cache.gate);
            if let Some(block) = &made
                && at + block.code.len() > self.chunk?.end
            {
                // The chunk's end: another, where it surely fits.
                self.chunk = None;
                at = self.room(self.cache.geometry.least)?;
                made = emu_a64gen::block(pc, &words, key.mode, at as u32, &self.cache.gate);
            }
            let at = made.map(|block| {
                let len = block.code.len();
                assert!(at + len <= self.chunk.map_or(0, |c| c.end), "a block of {len} words is longer than the room for it");
                // SAFETY: the range is in this translator's chunk, which no one else writes, and
                // no one runs code in a region that nothing has published.
                unsafe { self.cache.code.put(at, &block.code) };
                if let Some(chunk) = &mut self.chunk {
                    chunk.next = (at + len).next_multiple_of(4);
                }
                at
            });
            self.counts.making_ns += began.elapsed().as_nanos() as u64;
            match self.cache.publish(key, at, drops, all, hash) {
                Ok(Published::Added(found)) => {
                    self.stats.blocks += u64::from(found.is_some());
                    return Some(found);
                }
                Ok(Published::Had(found)) => {
                    self.counts.made_twice += 1;
                    return Some(found);
                }
                Err(Refused::Dropped) => self.counts.refused_dropped += 1,
                Err(Refused::Evicted) => {
                    self.counts.refused_evicted += 1;
                    self.chunk = None;
                }
                Err(Refused::Full) => {
                    self.counts.refused_full += 1;
                    return None;
                }
            }
        }
        None
    }

    /// Translated code from `entry` until something has to be done outside it.
    fn execute(&mut self, cpu: &mut CpuState, entry: usize, pending: bool, budget: u64, instructions: &mut u64) -> Outcome {
        // The budget's sign says it is spent.
        let budget = budget.min(i64::MAX as u64);
        self.load(cpu, pending, budget);
        let view = view(cpu).unwrap_or(0);
        let mut entry = entry;
        let reason = loop {
            // Taken anew each time: what ran in between may have borrowed `cpu`.
            self.area.set(area::V, cpu.fp.v.as_mut_ptr().addr() as u64);
            let from = code::Code::ticks();
            self.cache.enter(&self.cpu, &mut self.synced);
            self.counts.enter_ticks += code::Code::ticks() - from;
            // SAFETY: the cache starts with the gate, `entry` is a block in the index at the
            // count this translator holds the cache at (`find`), and the TLB's entries are pages
            // of `ram`, which lives as long as this value (`fill`). `V` is the address of `cpu`'s
            // 32 vector registers, which nothing else touches while the code runs.
            unsafe { self.cache.code.run(entry, &mut self.area) };
            self.cache.leave(&self.cpu);
            let Some(reason) = Reason::from_code(self.area.get(area::REASON)) else { break Reason::Interpret };
            self.counts.exits[match reason {
                Reason::Next => 0,
                Reason::Link => 1,
                Reason::Budget => 2,
                Reason::Interpret => 3,
                Reason::Miss { write: false, .. } => 4,
                Reason::Miss { write: true, .. } => 5,
            }] += 1;
            if !matches!(reason, Reason::Next | Reason::Link) {
                break reason;
            }
            let target = self.area.get(area::PC);
            cpu.branch_to(target);
            let site = self.area.get(area::DETAIL) as usize;
            let Some(found) = self.find(cpu, view) else { break reason };
            entry = found;
            if reason == Reason::Link {
                self.link(cpu, view, site, found);
            } else if cpu.pc == target {
                let slot = area::jump_cache(view) + 16 * area::jump_index(target);
                self.area.set(slot, target);
                let host = self.cache.code.address(found);
                self.area.set(slot + 8, host);
            }
        };
        if !matches!(reason, Reason::Next | Reason::Link) {
            cpu.pc = self.area.get(area::PC);
        }
        self.store(cpu);
        let done = budget - self.area.get(area::BUDGET).min(budget);
        *instructions += done;
        self.stats.translated += done;
        match reason {
            Reason::Next | Reason::Link => Outcome::Look,
            // The block at the PC is longer than what is left: the interpreter runs those.
            Reason::Budget => Outcome::Interpret,
            Reason::Interpret => {
                self.stats.left += 1;
                Outcome::Interpret
            }
            Reason::Miss { view, write } => {
                self.stats.misses += 1;
                let address = self.area.get(area::DETAIL);
                self.fill(cpu, address, view, write);
                Outcome::Interpret
            }
        }
    }

    /// Puts the page of `va` in a view's table, when an access like the one that missed may use
    /// it.
    fn fill(&mut self, cpu: &CpuState, va: u64, view: u32, write: bool) {
        let reach = if write { Reach::Write } else { Reach::Read };
        let mut translation = cpu.translation();
        translation.privileged_access_never = view == 2;
        let access = Access { reach, unprivileged: view == 0 };
        let shift;
        let physical = match cpu.sys.sctlr & sctlr::M {
            0 => return,
            _ => match emu_a64walk::walk(&mut Tables(&self.ram), &translation, va, access) {
                Walked::Mapped(page) if normal(cpu, page) => {
                    shift = page.shift;
                    emu_a64walk::physical(page, va)
                }
                _ => {
                    self.counts.unfilled += 1;
                    return;
                }
            },
        };
        let Some((ram, offset)) = ram_at(&self.ram, physical & !0xfff, 0x1000) else {
            self.counts.unfilled += 1;
            return;
        };
        let host = ram.host.wrapping_add(offset);
        let page = va & !0xfff;
        let slot = area::tlb(view, write) + 16 * area::page_index(va);
        self.tlb_shift = self.tlb_shift.max(shift);
        if self.area.get(slot) == area::empty_page(area::page_index(va)) {
            self.counts.tlb_filled_empty += 1;
        } else {
            self.counts.tlb_filled_over += 1;
        }
        self.area.set(slot, page);
        self.area.set(slot + 8, host.wrapping_sub(page));
    }

    fn load(&mut self, cpu: &CpuState, pending: bool, budget: u64) {
        let a = &mut self.area;
        for (i, value) in cpu.x.iter().enumerate() {
            a.set(area::X + 8 * i as u32, *value);
        }
        a.set(area::X + 8 * 31, cpu.sp());
        a.set(area::NZCV, u64::from(cpu.pstate.nzcv) << 28);
        a.set(area::DAIF, u64::from(cpu.pstate.daif) << 6);
        a.set(area::TPIDR_EL0, cpu.sys.tpidr_el0);
        a.set(area::TPIDRRO_EL0, cpu.sys.tpidrro_el0);
        a.set(area::TPIDR_EL1, cpu.sys.tpidr_el1);
        a.set(area::SP_EL0, cpu.sp_el0);
        a.set(area::PENDING, u64::from(pending));
        a.set(area::BUDGET, budget);
        a.set(area::PC, cpu.pc);
        a.set(area::FP, if fp_trapped(cpu) { area::FP_TRAPPED } else { area::FP_ALLOWED });
        a.set(area::FPCR, cpu.fp.fpcr);
        a.set(area::FPSR, cpu.fp.fpsr);
    }

    fn store(&self, cpu: &mut CpuState) {
        let a = &self.area;
        for (i, value) in cpu.x.iter_mut().enumerate() {
            *value = a.get(area::X + 8 * i as u32);
        }
        cpu.set_sp(a.get(area::X + 8 * 31));
        cpu.pstate.nzcv = ((a.get(area::NZCV) >> 28) & 15) as u8;
        cpu.pstate.daif = ((a.get(area::DAIF) >> 6) & 15) as u8;
        cpu.sys.tpidr_el0 = a.get(area::TPIDR_EL0);
        cpu.sys.tpidrro_el0 = a.get(area::TPIDRRO_EL0);
        cpu.sys.tpidr_el1 = a.get(area::TPIDR_EL1);
        cpu.fp.fpcr = a.get(area::FPCR);
        cpu.fp.fpsr = a.get(area::FPSR);
        // With SP_EL0 the stack pointer, `set_sp` has written it.
        if cpu.pstate.sp_sel {
            cpu.sp_el0 = a.get(area::SP_EL0);
        }
    }
}

impl Drop for Translator {
    fn drop(&mut self) {
        self.cache.unregister(&self.cpu);
    }
}

/// What to do after translated code.
#[derive(PartialEq, Eq)]
enum Outcome {
    /// Look again: at the interrupt, the budget and the block at the PC.
    Look,
    Interpret,
}

/// How many lookups of a block are remembered: `EMU_ARM_RECENT` if it is a power of two of at least 1024.
fn recent_entries() -> usize {
    std::env::var("EMU_ARM_RECENT")
        .ok()
        .and_then(|v| v.parse().ok())
        .filter(|n: &usize| n.is_power_of_two() && *n >= 1024)
        .unwrap_or(RECENT)
}

/// The view of memory the CPU has, when its code is translated in this state.
fn view(cpu: &CpuState) -> Option<u32> {
    let p = &cpu.pstate;
    match p.el {
        _ if p.il => None,
        0 => Some(0),
        1 if p.sp_sel => Some(1 + u32::from(p.pan)),
        _ => None,
    }
}

/// Whether the page is not Device memory.
fn normal(cpu: &CpuState, page: Page) -> bool {
    (cpu.sys.mair >> (8 * u32::from(page.attribute & 7))) & 0xf0 != 0
}

/// The emulator's resident memory and its peak, from `/proc/self/status` where there is one.
fn resident() -> String {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let field =
        |name: &str| status.lines().find_map(|l| l.strip_prefix(name)?.trim().strip_suffix(" kB")?.trim().parse::<u64>().ok()).unwrap_or(0);
    format!("resident {} MiB, peak {} MiB", field("VmRSS:") / 1024, field("VmHWM:") / 1024)
}

/// What the page at `physical` holds, if it is RAM.
fn page_hash(ram: &[Ram], physical: u64) -> Option<u128> {
    let (ram, offset) = ram_at(ram, physical, 0x1000)?;
    let mut bytes = [0; 0x1000];
    ram.view.read(offset, &mut bytes).then(|| cache::hash_page(&bytes))
}

fn ram_at(ram: &[Ram], physical: u64, len: u64) -> Option<(&Ram, u64)> {
    ram.iter().find_map(|r| {
        let at = physical.checked_sub(r.base)?;
        (at.checked_add(len)? <= r.view.len() as u64).then_some((r, at))
    })
}

struct Tables<'a>(&'a [Ram]);

impl Memory for Tables<'_> {
    fn read(&mut self, address: u64) -> Option<u64> {
        let (ram, at) = ram_at(self.0, address, 8)?;
        let mut bytes = [0; 8];
        ram.view.read(at, &mut bytes).then(|| u64::from_le_bytes(bytes))
    }
}

/// The caller's [`Env`], noting what of the translator's an instruction changed.
struct Watch<'a, E> {
    env: &'a mut E,
    ram: &'a [Ram],
    outside: bool,
    tlbi: Vec<Tlbi>,
    code: Vec<Option<u64>>,
}

impl<E: Env> Env for Watch<'_, E> {
    fn read(&mut self, address: u64, into: &mut [u8]) -> bool {
        self.outside |= ram_at(self.ram, address, into.len() as u64).is_none();
        self.env.read(address, into)
    }

    fn write(&mut self, address: u64, from: &[u8]) -> bool {
        self.outside |= ram_at(self.ram, address, from.len() as u64).is_none();
        self.env.write(address, from)
    }

    fn compare_exchange(&mut self, address: u64, size: u8, current: u128, new: u128) -> Option<bool> {
        self.env.compare_exchange(address, size, current, new)
    }

    fn read_register(&mut self, number: u16) -> Option<u64> {
        self.outside = true;
        self.env.read_register(number)
    }

    fn write_register(&mut self, number: u16, value: u64) -> bool {
        self.outside = true;
        self.env.write_register(number, value)
    }

    // The caller's to complete before the next instruction: come back to it.
    fn dsb(&mut self) {
        self.outside = true;
        self.env.dsb();
    }

    fn tlbi(&mut self, what: Tlbi, broadcast: bool) {
        self.tlbi.push(what);
        self.env.tlbi(what, broadcast);
    }

    fn invalidate_code(&mut self, address: Option<u64>) {
        self.code.push(address);
        self.env.invalidate_code(address);
    }
}

/// The optional instructions this host's CPU runs, of those the CPU offered has.
#[cfg(target_arch = "aarch64")]
fn host_features() -> Features {
    use std::arch::is_aarch64_feature_detected as has;
    let found = [
        (Feature::Simd, has!("asimd")),
        (Feature::Fp16, has!("fp16")),
        (Feature::Crc32, has!("crc")),
        (Feature::Lse, has!("lse")),
        (Feature::Aes, has!("aes")),
        (Feature::Pmull, has!("pmull")),
        // One flag for SHA-1 and SHA-256, one for SHA-512 and SHA-3, one for SM3 and SM4.
        (Feature::Sha1, has!("sha2")),
        (Feature::Sha256, has!("sha2")),
        (Feature::Sha512, has!("sha3")),
        (Feature::Sha3, has!("sha3")),
        (Feature::Sm3, has!("sm4")),
        (Feature::Sm4, has!("sm4")),
        (Feature::Rdm, has!("rdm")),
        (Feature::DotProd, has!("dotprod")),
        (Feature::Fhm, has!("fhm")),
        (Feature::Fcma, has!("fcma")),
        (Feature::Jscvt, has!("jsconv")),
        (Feature::Frintts, has!("frintts")),
        (Feature::I8mm, has!("i8mm")),
        (Feature::Bf16, has!("bf16")),
        (Feature::Sb, has!("sb")),
    ];
    found.into_iter().filter(|&(_, has)| has).fold(Features::NONE, |all, (feature, _)| all.with(feature))
}

#[cfg(not(target_arch = "aarch64"))]
fn host_features() -> Features {
    Features::NONE
}
