//! Running translated A64 code on an arm64 host (#6235, docs/design/arm64-translator.md "The
//! translator"): the code cache, one vCPU's area and software TLB, and the loop that moves between
//! translated code and the interpreter.
//!
//! A [`Translator`] is one vCPU's: its cache, its area and what it knows of the guest's code are
//! its own, so vCPUs share nothing here but guest memory. What another vCPU invalidates has to
//! reach it through [`Translator::flush_tlb`] and [`Translator::code_changed`].
//!
//! [`Translator::run`] stands where `emu_a64interp::step` stands in a vCPU's loop. It runs what it
//! can as translated code, hands the rest to the interpreter one instruction at a time, and comes
//! back when the caller has something to do.
//!
//! The guest controls every input. Translated code reaches memory only through its TLB, whose
//! entries are pages of the guest RAM given to [`Translator::map`].

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hash, Hasher};
use std::sync::Arc;
use std::time::Instant;

use emu_a64cpu::{CpuState, Pstate, Vector, sctlr};
#[cfg(target_arch = "aarch64")]
use emu_a64gen::Feature;
use emu_a64gen::{Features, Gate, Mode, Reason, area};
use emu_a64interp::{Env, Mmu, Step, Tlbi, fp_trapped, step};
use emu_a64walk::{Access, Memory, Page, Reach, Walked};
use emu_hvf::{HostMemory, HostView};

#[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
mod code;
#[cfg(not(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos"))))]
#[path = "elsewhere.rs"]
mod code;
mod counts;
mod profile;
#[cfg(all(test, target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
mod tests;

use code::{Area, Code};
use counts::{Class, Counts};
use profile::{Exit, Profile};

/// The code cache's size. A branch reaches 128 MiB either way, and the cache is emptied when it is
/// full.
const CACHE: usize = 64 << 20;

/// How many lookups of a block, and of a fetch's page, are remembered.
const RECENT: usize = 4096;
const FETCHES: usize = 64;

/// How many sets of translation registers are told apart before what was learned under them is
/// forgotten.
const REGIMES: usize = 256;

/// A cheap hash for keys made of addresses, which the guest doesn't choose a way to collide
/// (`std`'s is built to resist that, and was the largest cost of finding a block).
#[derive(Default)]
struct Quick(u64);

impl Hasher for Quick {
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.write_u64(u64::from(b));
        }
    }

    fn write_u64(&mut self, n: u64) {
        self.0 = (self.0.rotate_left(5) ^ n).wrapping_mul(0x517c_c1b7_2722_0a95);
    }

    fn finish(&self) -> u64 {
        // The multiplication leaves its entropy high, and the table indexes by the low bits.
        self.0 ^ (self.0 >> 32)
    }
}

type Quickly = BuildHasherDefault<Quick>;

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
    /// Blocks made, and times the cache was emptied.
    pub blocks: u64,
    pub flushes: u64,
    /// Times translated code came out for the interpreter, and for the TLB.
    pub left: u64,
    pub misses: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Key {
    pc: u64,
    /// The physical page `pc` translates to.
    page: u64,
    mode: Mode,
}

impl Hash for Key {
    fn hash<H: Hasher>(&self, state: &mut H) {
        // Equal keys have equal addresses and views, which is all a hash needs; the rest of the
        // mode tells keys apart when the table compares them.
        state.write_u64(self.pc);
        state.write_u64(self.page ^ u64::from(self.mode.view));
    }
}

/// What a lookup of the block at an address came to, good for as long as `generation` is the
/// translator's and the translation registers are the ones `regime` names.
#[derive(Clone, Copy)]
struct Recent {
    pc: u64,
    mode: Mode,
    generation: u64,
    regime: u32,
    at: Option<usize>,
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
    code: Code,
    area: Area,
    /// Where the next block goes, and where the first one did.
    next: usize,
    first: usize,
    gate: Gate,
    /// Where each block is; `None` where the first instruction isn't translated.
    blocks: HashMap<Key, Option<usize>, Quickly>,
    /// The physical pages `blocks` has something of, and the keys of each.
    pages: HashMap<u64, Vec<Key>, Quickly>,
    /// In front of `blocks` and the page walk, which cost more than the code they lead to.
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
    ram: Vec<Ram>,
    /// The registers the TLB's entries came from.
    registers: [u64; 5],
    /// The optional instructions this host's CPU runs.
    host: Features,
    /// EL0 is the caller's to run.
    leaves_at_el0: bool,
    /// A run may end up to a block past its budget instead of at the instruction.
    past_budget: bool,
    stats: Stats,
    counts: Box<Counts>,
    /// Where host time goes around translated code, when `EMU_ARM_TRANSLATE_PROFILE` is set.
    profile: Option<Box<Profile>>,
}

impl Translator {
    pub fn new() -> Result<Translator, Error> {
        let mut code = Code::new(CACHE)?;
        let gate = emu_a64gen::gate();
        code.put(0, &gate.code);
        let first = gate.code.len().next_multiple_of(16);
        let host = host_features();
        let mut translator = Translator {
            code,
            area: Area::new()?,
            next: first,
            first,
            gate,
            blocks: HashMap::default(),
            pages: HashMap::default(),
            recent: vec![
                Recent {
                    pc: 0,
                    mode: Mode { view: 0, memory: false, check_sp: false, host, el0_zva: false, el0_cache: false },
                    generation: 0,
                    regime: 0,
                    at: None
                };
                RECENT
            ]
            .into(),
            fetches: vec![Fetch::default(); FETCHES].into(),
            generation: 1,
            regime: 0,
            regimes: HashMap::default(),
            ram: Vec::new(),
            registers: [0; 5],
            host,
            leaves_at_el0: false,
            past_budget: false,
            stats: Stats::default(),
            counts: Box::default(),
            profile: std::env::var_os("EMU_ARM_TRANSLATE_PROFILE").filter(|v| !v.is_empty() && v != "0").map(|_| Box::default()),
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

    /// Lets a run end after the block that spends its budget, up to [`emu_a64gen::LIMIT`] - 1
    /// instructions past it, instead of interpreting the instructions that are left one at a
    /// time. [`Ran::instructions`] says how many ran. For a caller that uses the budget to look
    /// around now and then, and doesn't need it kept to the instruction.
    pub fn run_past_budget(&mut self) {
        self.past_budget = true;
    }

    pub fn stats(&self) -> Stats {
        self.stats
    }

    /// What it has left to the interpreter and why it has dropped what it made, in one line.
    pub fn report(&self) -> String {
        let mut out = self.counts.report();
        if let Some(profile) = &self.profile {
            out.push('\n');
            out.push_str(&profile.report());
        }
        out
    }

    /// Forgets every translation of an address: the TLB and the jump caches. For an invalidation
    /// of another vCPU's.
    pub fn flush_tlb(&mut self) {
        self.counts.flushed_asked += 1;
        self.empty_tlb();
    }

    /// Forgets what was learned of where addresses lead.
    fn forget_lookups(&mut self) {
        self.generation += 1;
    }

    fn empty_jumps(&mut self) {
        self.forget_lookups();
        self.empty_area_jumps();
    }

    fn empty_area_jumps(&mut self) {
        for view in 0..area::VIEWS {
            for entry in 0..area::JUMPS {
                self.area.set(area::jump_cache(view) + 16 * entry, area::empty_jump(entry));
            }
        }
    }

    fn empty_tlb(&mut self) {
        self.empty_jumps();
        self.empty_area_tlb();
    }

    fn empty_area_tlb(&mut self) {
        self.empty_area_jumps();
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
        let Some(address) = address else {
            self.counts.code_all += 1;
            return self.flush_code();
        };
        // A block is linked only to blocks of its own page, so a page's go together and leave
        // no way into them but the jump caches. Their code stays until the cache is full.
        let Some(keys) = self.pages.remove(&(address & !0xfff)) else { return };
        for key in keys {
            self.blocks.remove(&key);
        }
        self.counts.code_page += 1;
        self.empty_jumps();
    }

    fn flush_code(&mut self) {
        self.blocks.clear();
        self.pages.clear();
        self.next = self.first;
        self.stats.flushes += 1;
        self.empty_tlb();
    }

    /// Runs up to `budget` instructions on `cpu`, taking `pending` as soon as PSTATE allows. Comes
    /// back for a step that isn't [`Step::Next`], after an instruction that reached outside the
    /// CPU, and when the budget is spent.
    pub fn run<E: Env>(&mut self, cpu: &mut CpuState, mmu: &mut Mmu, env: &mut E, pending: Option<Vector>, budget: u64) -> Ran {
        let ran = self.run_inside(cpu, mmu, env, pending, budget);
        if let Some(profile) = &mut self.profile {
            profile.closed();
        }
        ran
    }

    fn run_inside<E: Env>(&mut self, cpu: &mut CpuState, mmu: &mut Mmu, env: &mut E, pending: Option<Vector>, budget: u64) -> Ran {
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
            let outcome = match view(cpu).filter(|_| !theirs).and_then(|view| self.find(cpu, view)) {
                Some(entry) => self.execute(cpu, entry, pending.is_some() && !ran.interrupted, left, &mut ran.instructions),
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
        if let Some(profile) = &mut self.profile {
            profile.interpreting(cpu.pc, u8::from(cpu.pstate.el != 0));
        }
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
            if let Some(profile) = &mut self.profile {
                let (name, register) = class.label();
                profile.classed(name, register);
            }
        }
    }

    /// One instruction on the interpreter, and whether it reached outside the CPU and the RAM.
    fn interpret<E: Env>(&mut self, cpu: &mut CpuState, mmu: &mut Mmu, env: &mut E) -> (Step, bool) {
        let mut watch = Watch { env, ram: &self.ram, outside: false, tlb: false, code: Vec::new() };
        let began = self.profile.is_some().then(profile::ticks);
        let came = step(cpu, mmu, &mut watch);
        if let (Some(profile), Some(began)) = (&mut self.profile, began) {
            profile.stepped(profile::ticks().wrapping_sub(began));
        }
        let Watch { outside, tlb, code, .. } = watch;
        if tlb {
            self.counts.flushed_tlbi += 1;
            self.empty_tlb();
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
            // The area's entries name pages by the registers they came from, and aren't tagged.
            self.empty_area_tlb();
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
        }
        let number = self.regimes.len() as u32 + 1;
        self.regimes.insert(registers, number);
        self.counts.regimes += 1;
        number
    }

    fn mode(&self, cpu: &CpuState, view: u32) -> Mode {
        let check = if view == 0 { sctlr::SA0 } else { sctlr::SA };
        let el0 = view == 0;
        Mode {
            view,
            memory: cpu.sys.sctlr & sctlr::A == 0,
            check_sp: cpu.sys.sctlr & check != 0,
            host: self.host,
            el0_zva: el0 && cpu.sys.sctlr & sctlr::DZE != 0,
            el0_cache: el0 && cpu.sys.sctlr & sctlr::UCI != 0,
        }
    }

    fn ram(&self, physical: u64, len: u64) -> Option<(&Ram, u64)> {
        ram_at(&self.ram, physical, len)
    }

    /// The page an access goes to, when it may and it is ordinary memory in RAM.
    fn walk(&self, cpu: &CpuState, va: u64, access: Access) -> Option<u64> {
        let translation = cpu.translation();
        let Walked::Mapped(page) = emu_a64walk::walk(&mut Tables(&self.ram), &translation, va, access) else { return None };
        normal(cpu, page).then(|| emu_a64walk::physical(page, va))
    }

    /// The physical address a fetch from `va` goes to.
    fn fetch(&mut self, cpu: &CpuState, va: u64) -> Option<u64> {
        let (page, user) = (va >> 12, cpu.pstate.el == 0);
        let slot = page as usize % FETCHES;
        let known = self.fetches[slot];
        if known.generation == self.generation && known.regime == self.regime && known.page == page && known.user == user {
            return Some(known.physical | (va & 0xfff));
        }
        let physical = self.walk(cpu, va, Access { reach: Reach::Fetch, unprivileged: user })?;
        self.fetches[slot] = Fetch { page, user, generation: self.generation, regime: self.regime, physical: physical & !0xfff };
        Some(physical)
    }

    /// The block at the PC, made if it has to be.
    fn find(&mut self, cpu: &CpuState, view: u32) -> Option<usize> {
        let pc = cpu.pc;
        // With the MMU off, or a PC the fetch would fault for, the interpreter runs.
        if cpu.sys.sctlr & sctlr::M == 0 || pc & 3 != 0 {
            return None;
        }
        let mode = self.mode(cpu, view);
        // The regime spreads one address of several address spaces over several entries.
        let slot = ((pc >> 2) as usize ^ (self.regime as usize).wrapping_mul(0x9e5)) % RECENT;
        let known = self.recent[slot];
        if known.generation == self.generation && known.regime == self.regime && known.pc == pc && known.mode == mode {
            self.counts.recent_hits += 1;
            return known.at;
        }
        let physical = self.fetch(cpu, pc)?;
        let key = Key { pc, page: physical & !0xfff, mode };
        if let Some(&at) = self.blocks.get(&key) {
            self.counts.found += 1;
            self.recent[slot] = Recent { pc, mode, generation: self.generation, regime: self.regime, at };
            return at;
        }
        let mut bytes = [0; 4 * emu_a64gen::LIMIT];
        let room = ((0x1000 - (pc & 0xfff)) as usize).min(bytes.len());
        let (ram, offset) = self.ram(physical, room as u64)?;
        if !ram.view.read(offset, &mut bytes[..room]) {
            return None;
        }
        let words: Vec<u32> = bytes[..room].as_chunks::<4>().0.iter().map(|&w| u32::from_le_bytes(w)).collect();
        let began = Instant::now();
        let mut made = emu_a64gen::block(pc, &words, key.mode, self.next as u32, &self.gate);
        if made.as_ref().is_some_and(|b| self.next + b.code.len() > self.code.words()) {
            self.counts.code_full += 1;
            self.flush_code();
            made = emu_a64gen::block(pc, &words, key.mode, self.next as u32, &self.gate);
        }
        let at = made.map(|block| {
            let at = self.next;
            self.code.put(at, &block.code);
            self.next = (at + block.code.len()).next_multiple_of(4);
            self.stats.blocks += 1;
            at
        });
        self.counts.making_ns += began.elapsed().as_nanos() as u64;
        self.pages.entry(key.page).or_default().push(key);
        self.blocks.insert(key, at);
        // The generation is read here: making the block may have emptied the cache.
        self.recent[slot] = Recent { pc, mode, generation: self.generation, regime: self.regime, at };
        at
    }

    /// Translated code from `entry` until something has to be done outside it.
    fn execute(&mut self, cpu: &mut CpuState, entry: usize, pending: bool, budget: u64, instructions: &mut u64) -> Outcome {
        // The budget's sign says it is spent.
        let budget = budget.min(i64::MAX as u64 / 2);
        let slack = if self.past_budget { emu_a64gen::LIMIT as u64 - 1 } else { 0 };
        self.load(cpu, pending, budget + slack);
        let mut view = view(cpu).unwrap_or(0);
        let mut entry = entry;
        // The last miss that was filled and tried again.
        let mut retried = None;
        let reason = loop {
            // Taken anew each time: what ran in between may have borrowed `cpu`.
            self.area.set(area::V, cpu.fp.v.as_mut_ptr().addr() as u64);
            if let Some(profile) = &mut self.profile {
                profile.entering();
            }
            // SAFETY: the cache starts with the gate, `entry` is a block `find` made since the
            // cache was last emptied or, after a miss, the start of an instruction's code in
            // such a block (an address its own code stored), and the TLB's entries are pages of `ram`, which lives as
            // long as this value (`fill`). `V` is the address of `cpu`'s 32 vector registers,
            // which nothing else touches while the code runs.
            unsafe { self.code.run(entry, &mut self.area) };
            let Some(reason) = Reason::from_code(self.area.get(area::REASON)) else { break Reason::Interpret };
            if let Some(profile) = &mut self.profile {
                let exit = match Exit::of(reason) {
                    Exit::Next(_) => Exit::Next(self.area.get(area::DETAIL) as u16),
                    exit => exit,
                };
                profile.came_out(exit, self.area.get(area::PC), u8::from(view != 0));
            }
            if let Reason::Miss { view: missed, write } = reason {
                // Fill the entry and run the instruction again, from the area's registers: no trip
                // through the interpreter. The same miss again, with nothing between, is one that
                // an entry doesn't cure (an access across two pages).
                let (pc, address) = (self.area.get(area::PC), self.area.get(area::DETAIL));
                let again = (pc, address >> 12, missed, write);
                let resume = self.area.get(area::RESUME);
                let filled = retried != Some(again) && self.fill(cpu, address, missed, write);
                // The instructions after the missing one are charged already, and given back for
                // the interpreter or a block of its own.
                if !filled || resume == 0 {
                    let left = self.area.get(area::BUDGET) + self.area.get(area::REFUND);
                    self.area.set(area::BUDGET, left);
                }
                if filled {
                    retried = Some(again);
                    self.stats.misses += 1;
                    if resume != 0 {
                        entry = self.code.index_of(resume);
                        continue;
                    }
                    cpu.pc = pc;
                    if let Some(found) = self.find(cpu, view) {
                        entry = found;
                        continue;
                    }
                }
                break reason;
            }
            if matches!(reason, Reason::Svc | Reason::Eret) {
                // The exception or the return is made on the area, and the code at the new
                // level goes on at once unless the caller has something to do first.
                let Some(target) = self.exception(cpu, reason) else {
                    // The interpreter makes it, and counts the instruction: not charged twice.
                    let left = self.area.get(area::BUDGET);
                    self.area.set(area::BUDGET, left.wrapping_add(1));
                    break reason;
                };
                cpu.pc = target;
                self.area.set(area::FP, fp_area(cpu));
                let unmasked = pending && (self.area.get(area::DAIF) >> 6) & 3 != 3;
                let next = crate::view(cpu).filter(|_| !unmasked && !(self.leaves_at_el0 && cpu.pstate.el == 0));
                if let Some(new) = next {
                    view = new;
                    if let Some(found) = self.find(cpu, view) {
                        entry = found;
                        continue;
                    }
                }
                break Reason::Next;
            }
            if !matches!(reason, Reason::Next | Reason::Link) {
                break reason;
            }
            let target = self.area.get(area::PC);
            cpu.branch_to(target);
            // An instruction that unmasks (`MSR DAIF`, `DAIFClr`) leaves this way to have the
            // interrupt taken after it, and so may a jump cache miss: the caller looks first.
            if reason == Reason::Next && pending && (self.area.get(area::DAIF) >> 6) & 3 != 3 {
                break reason;
            }
            let site = self.area.get(area::DETAIL) as usize;
            let flushes = self.stats.flushes;
            let Some(found) = self.find(cpu, view) else { break reason };
            entry = found;
            if reason == Reason::Link {
                // Unless making the block emptied the cache the branch was in.
                if flushes == self.stats.flushes {
                    self.code.put(site, &[emu_a64gen::asm::b(found as i32 - site as i32)]);
                }
            } else if cpu.pc == target {
                let slot = area::jump_cache(view) + 16 * area::jump_index(target);
                self.area.set(slot, target);
                let host = self.code.address(found);
                self.area.set(slot + 8, host);
            }
        };
        if !matches!(reason, Reason::Next | Reason::Link) {
            cpu.pc = self.area.get(area::PC);
        }
        self.store(cpu);
        let done = (budget + slack) - self.area.get(area::BUDGET).min(budget + slack);
        *instructions += done;
        self.stats.translated += done;
        match reason {
            Reason::Next | Reason::Link => Outcome::Look,
            // The block at the PC is longer than what is left: the interpreter runs those.
            Reason::Budget => Outcome::Interpret,
            Reason::Interpret | Reason::Svc | Reason::Eret => {
                self.stats.left += 1;
                Outcome::Interpret
            }
            // A miss that came out: one that isn't RAM, or that an entry doesn't cure.
            Reason::Miss { .. } => {
                self.stats.misses += 1;
                Outcome::Interpret
            }
        }
    }

    /// `SVC` from EL0 or `ERET` from EL1 made as the interpreter makes them, on the CPU's own
    /// state and the registers in the area (the stack pointers, `NZCV` and `DAIF`, which the
    /// area holds while code runs). The guest's PC there, or `None` for a case the interpreter
    /// takes: a return to EL1 with the thread's stack pointer, to another state, or one
    /// that is illegal.
    fn exception(&mut self, cpu: &mut CpuState, reason: Reason) -> Option<u64> {
        let s = &mut cpu.sys;
        let (nzcv, daif) = (((self.area.get(area::NZCV) >> 28) & 15) as u8, ((self.area.get(area::DAIF) >> 6) & 15) as u8);
        let sp_slot = area::X + 8 * 31;
        if reason == Reason::Svc && cpu.pstate.el == 0 {
            let from = Pstate { nzcv, daif, el: 0, sp_sel: false, pan: cpu.pstate.pan, il: false };
            s.esr = u64::from((0x15 << 26) | (1 << 25) | (self.area.get(area::DETAIL) as u32 & 0xffff));
            s.spsr = from.spsr();
            s.elr = self.area.get(area::PC).wrapping_add(4);
            let pan = from.pan || s.sctlr & sctlr::SPAN == 0;
            cpu.pstate = Pstate { nzcv, daif: 0xf, el: 1, sp_sel: true, pan, il: false };
            // The kernel runs on its own stack; `SP_EL0` is the user's.
            let user = self.area.get(sp_slot);
            self.area.set(area::SP_EL0, user);
            cpu.sp_el0 = user;
            self.area.set(sp_slot, cpu.sp_el1);
            self.area.set(area::DAIF, 0xf << 6);
            cpu.monitor = None;
            return Some((s.vbar & !0x7ff).wrapping_add(0x400));
        }
        if reason == Reason::Eret && cpu.pstate.el == 1 && cpu.pstate.sp_sel {
            let spsr = s.spsr;
            let el = match spsr & 0x1f {
                0b00000 => 0,
                0b00101 => 1,
                _ => return None,
            };
            if spsr & (1 << 20) != 0 {
                return None;
            }
            let (nzcv, daif) = (((spsr >> 28) & 15) as u8, ((spsr >> 6) & 15) as u8);
            if el == 0 {
                // Back to the user's stack, and the kernel's is kept for the next entry.
                cpu.sp_el1 = self.area.get(sp_slot);
                let user = self.area.get(area::SP_EL0);
                self.area.set(sp_slot, user);
                cpu.sp_el0 = user;
            }
            cpu.pstate = Pstate { nzcv, daif, el, sp_sel: el == 1, pan: spsr & (1 << 22) != 0, il: false };
            self.area.set(area::NZCV, u64::from(nzcv) << 28);
            self.area.set(area::DAIF, u64::from(daif) << 6);
            cpu.monitor = None;
            let target = cpu.sys.elr;
            cpu.branch_to(target);
            return Some(cpu.pc);
        }
        None
    }

    /// Puts the page of `va` in a view's table, when an access like the one that missed may use
    /// it. Whether it did.
    fn fill(&mut self, cpu: &CpuState, va: u64, view: u32, write: bool) -> bool {
        let reach = if write { Reach::Write } else { Reach::Read };
        let mut translation = cpu.translation();
        translation.privileged_access_never = view == 2;
        let access = Access { reach, unprivileged: view == 0 };
        let physical = match cpu.sys.sctlr & sctlr::M {
            0 => return false,
            _ => match emu_a64walk::walk(&mut Tables(&self.ram), &translation, va, access) {
                Walked::Mapped(page) if normal(cpu, page) => emu_a64walk::physical(page, va),
                _ => {
                    self.counts.unfilled += 1;
                    return false;
                }
            },
        };
        let Some((ram, offset)) = ram_at(&self.ram, physical & !0xfff, 0x1000) else {
            self.counts.unfilled += 1;
            return false;
        };
        let host = ram.host.wrapping_add(offset);
        let page = va & !0xfff;
        let slot = area::tlb(view, write) + 16 * area::page_index(va);
        self.area.set(slot, page);
        self.area.set(slot + 8, host.wrapping_sub(page));
        true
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
        a.set(area::FP, fp_area(cpu));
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

/// What to do after translated code.
#[derive(PartialEq, Eq)]
enum Outcome {
    /// Look again: at the interrupt, the budget and the block at the PC.
    Look,
    Interpret,
}

/// What the area says of floating point for the CPU's level.
fn fp_area(cpu: &CpuState) -> u64 {
    if fp_trapped(cpu) { area::FP_TRAPPED } else { area::FP_ALLOWED }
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
    tlb: bool,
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
        self.tlb = true;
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
