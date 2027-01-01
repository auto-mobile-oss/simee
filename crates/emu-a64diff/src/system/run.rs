//! Running a [`Scenario`] on a machine: one or two vCPUs over one memory, taken a few hundred or
//! thousand instructions at a time in an order that doesn't depend on who runs it, and the
//! comparison of what two machines made of it.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use emu_a64cpu::{CpuState, Vector};
use emu_a64interp::{Env, Mmu, Step, Tlbi, step};

use super::layout::*;
use super::scenario::Scenario;

/// What one call of [`Machine::run`] came to.
#[derive(Clone, Debug)]
pub struct Slice {
    /// Instructions run; an exception taken counts as the instruction that raised it, an interrupt
    /// taken as none.
    pub instructions: u64,
    pub interrupted: bool,
    pub step: Step,
    /// What the vCPU's instructions asked of the others: `TLBI`s of the inner shareable forms, and
    /// `IC`s (the address is physical; `None`: all of the code).
    pub tlbi: Vec<Tlbi>,
    pub code: Vec<Option<u64>>,
}

/// Something that runs vCPUs over a memory.
pub trait Machine {
    fn name(&self) -> String;

    /// Puts `ram` in memory and empties every cache of `vcpus` vCPUs: what a machine starts from.
    fn load(&mut self, ram: &[u8], vcpus: usize);

    /// Runs vCPU `vcpu` for up to `budget` instructions on `cpu`, taking an interrupt if `pending`
    /// and PSTATE allows, and coming back at a step that isn't [`Step::Next`] or when the budget is
    /// spent. It may come back sooner.
    fn run(&mut self, vcpu: usize, cpu: &mut CpuState, pending: bool, budget: u64) -> Slice;

    /// Another vCPU ran an inner shareable `TLBI`: this one drops what it names.
    fn tlbi(&mut self, vcpu: usize, what: Tlbi);

    /// Another vCPU invalidated code: this one drops what it made of it.
    fn code_changed(&mut self, vcpu: usize, address: Option<u64>);

    /// The memory.
    fn ram(&mut self) -> Vec<u8>;
}

/// What a machine ended with.
#[derive(Clone, Debug)]
pub struct Ended {
    pub cpus: Vec<CpuState>,
    pub ram: Vec<u8>,
    /// Instructions each vCPU ran.
    pub instructions: Vec<u64>,
    pub interrupts: u64,
    /// vCPU 0's registers every `A64DIFF_CHUNK` instructions, when that is set: to find where two
    /// runs first differ.
    pub checkpoints: Vec<(u64, CpuState)>,
}

/// Runs the scenario to its end.
pub fn run(machine: &mut dyn Machine, scenario: &Scenario) -> Ended {
    machine.load(&scenario.ram, scenario.cpus.len());
    let mut cpus = scenario.cpus.clone();
    let mut instructions = vec![0u64; cpus.len()];
    let (mut next_irq, mut next_step, mut pending, mut interrupts) = (0, 0, false, 0);
    let mut stalled = 0;
    // `A64DIFF_TRACE=1`: each call of the machine, for reading two runs side by side.
    let trace = crate::rng::setting("A64DIFF_TRACE", 0) != 0;
    let chunk = crate::rng::setting("A64DIFF_CHUNK", 0);
    let mut checkpoints = Vec::new();
    while instructions[0] < scenario.budget {
        let done = instructions[0];
        // What is due at this count happens first.
        while next_step < scenario.steps.len() && scenario.steps[next_step] <= done {
            modifier(machine, &mut cpus, &mut instructions);
            next_step += 1;
        }
        if !pending && next_irq < scenario.irqs.len() && scenario.irqs[next_irq] <= done {
            pending = true;
            next_irq += 1;
        }
        let mut limit = scenario.budget;
        if let Some(&at) = scenario.steps.get(next_step) {
            limit = limit.min(at);
        }
        if !pending && let Some(&at) = scenario.irqs.get(next_irq) {
            limit = limit.min(at);
        }
        let before = (cpus[0].pc, cpus[0].pstate);
        if let Some(n) = done.checked_div(chunk) {
            limit = limit.min((n + 1) * chunk);
        }
        let slice = machine.run(0, &mut cpus[0], pending, limit - done);
        if trace {
            println!("   from pc {:#x} {:?} spsr {:#x} elr {:#x}", before.0, before.1, cpus[0].sys.spsr, cpus[0].sys.elr);
            println!(
                "{}: after {done} asked {} pending {pending}: ran {} interrupted {}, {:?}, pc {:#x} EL{} daif {:#x}",
                machine.name(),
                limit - done,
                slice.instructions,
                slice.interrupted,
                slice.step,
                cpus[0].pc,
                cpus[0].pstate.el,
                cpus[0].pstate.daif
            );
        }
        instructions[0] += slice.instructions;
        if chunk > 0 && instructions[0].is_multiple_of(chunk) && checkpoints.last().is_none_or(|(at, _)| *at != instructions[0]) {
            if trace {
                println!("   checkpoint {}: pc {:#x} {:?}", instructions[0], cpus[0].pc, cpus[0].pstate);
            }
            checkpoints.push((instructions[0], cpus[0].clone()));
        }
        if slice.interrupted {
            pending = false;
            interrupts += 1;
        }
        forward(machine, 0, &slice, cpus.len());
        stalled = if slice.instructions == 0 && !slice.interrupted { stalled + 1 } else { 0 };
        assert!(stalled < 1000, "{} made no progress", machine.name());
    }
    Ended { cpus, ram: machine.ram(), instructions, interrupts, checkpoints }
}

/// One step of the second vCPU: it runs until its `WFI`.
fn modifier(machine: &mut dyn Machine, cpus: &mut [CpuState], instructions: &mut [u64]) {
    let mut budget = 100_000u64;
    while budget > 0 {
        let slice = machine.run(1, &mut cpus[1], false, budget);
        instructions[1] += slice.instructions;
        budget = budget.saturating_sub(slice.instructions.max(1));
        forward(machine, 1, &slice, cpus.len());
        if slice.step == Step::WaitForInterrupt {
            return;
        }
    }
    panic!("{}: a step of the second vCPU didn't end", machine.name());
}

/// What `from` asked of the others reaches them.
fn forward(machine: &mut dyn Machine, from: usize, slice: &Slice, vcpus: usize) {
    for to in (0..vcpus).filter(|&to| to != from) {
        for &what in &slice.tlbi {
            machine.tlbi(to, what);
        }
        for &address in &slice.code {
            machine.code_changed(to, address);
        }
    }
}

/// What the entries of [`LOG`] and the counters say of a run, for a report of what it reached.
#[derive(Clone, Debug, Default)]
pub struct Reached {
    /// Exceptions taken, by `ESR_EL1` class.
    pub exceptions: BTreeMap<u32, u64>,
    pub interrupts: u64,
    pub scenarios: u64,
}

impl Reached {
    pub fn add(&mut self, other: &Reached) {
        for (class, n) in &other.exceptions {
            *self.exceptions.entry(*class).or_default() += n;
        }
        self.interrupts += other.interrupts;
        self.scenarios += other.scenarios;
    }
}

/// Whether `two` has cleared the exclusive monitor `one` holds: a translator that clears it when it
/// takes an exception (which the interpreter does when the exception returns, so that nothing a guest
/// does can tell) ends with none where the interpreter has one. The architecture lets a CPU clear its
/// monitor, and a store-exclusive then fails; a difference that does show in a register or in memory
/// is reported as that.
fn monitor_cleared(one: &CpuState, two: &CpuState) -> bool {
    one.monitor.is_some() && two.monitor.is_none()
}

/// Whether the registers of two vCPUs are the same but for what [`monitor_cleared`] allows.
fn same_registers(one: &CpuState, two: &CpuState) -> bool {
    let mut other = two.clone();
    if monitor_cleared(one, two) {
        other.monitor = one.monitor;
    }
    *one == other
}

/// Where two vCPUs' registers differ, a line each, by name.
fn register_differences(one: &str, x: &CpuState, two: &str, y: &CpuState) -> Vec<String> {
    let mut out = Vec::new();
    let mut note = |name: String, a: String, b: String| {
        if a != b {
            out.push(format!("{name}: {one} {a}, {two} {b}"));
        }
    };
    for n in 0..31 {
        note(format!("x{n}"), format!("{:#x}", x.x[n]), format!("{:#x}", y.x[n]));
    }
    note("pc".into(), format!("{:#x}", x.pc), format!("{:#x}", y.pc));
    note("sp_el0".into(), format!("{:#x}", x.sp_el0), format!("{:#x}", y.sp_el0));
    note("sp_el1".into(), format!("{:#x}", x.sp_el1), format!("{:#x}", y.sp_el1));
    note("pstate".into(), format!("{:?}", x.pstate), format!("{:?}", y.pstate));
    if !monitor_cleared(x, y) {
        note("exclusive monitor".into(), format!("{:?}", x.monitor), format!("{:?}", y.monitor));
    }
    for n in 0..32 {
        note(format!("v{n}"), format!("{:#x}", x.fp.v[n]), format!("{:#x}", y.fp.v[n]));
    }
    note("fpcr".into(), format!("{:#x}", x.fp.fpcr), format!("{:#x}", y.fp.fpcr));
    note("fpsr".into(), format!("{:#x}", x.fp.fpsr), format!("{:#x}", y.fp.fpsr));
    let (p, q) = (format!("{:#?}", x.sys), format!("{:#?}", y.sys));
    for (l, r) in p.lines().zip(q.lines()).filter(|(l, r)| l != r) {
        let (name, a) = l.trim().split_once(':').unwrap_or((l.trim(), ""));
        let b = r.trim().split_once(':').map_or("", |(_, b)| b);
        note(format!("sys.{name}"), a.trim().to_string(), b.trim().to_string());
    }
    out
}

/// Where two runs differ, as text, or `None`.
pub fn differences(one: (&str, &Ended), two: (&str, &Ended)) -> Option<String> {
    let mut out = String::new();
    let (a, b) = (one.1, two.1);
    if let Some(((at, x), (_, y))) = a.checkpoints.iter().zip(&b.checkpoints).find(|((_, x), (_, y))| !same_registers(x, y)) {
        let _ = writeln!(out, "  the first checkpoint that differs is after {at} instructions:");
        for line in register_differences(one.0, x, two.0, y) {
            let _ = writeln!(out, "    {line}");
        }
    }
    for (n, (x, y)) in a.cpus.iter().zip(&b.cpus).enumerate() {
        if !same_registers(x, y) {
            let _ = writeln!(out, "  vCPU {n}:");
            for line in register_differences(one.0, x, two.0, y) {
                let _ = writeln!(out, "    {line}");
            }
        }
    }
    for (n, (x, y)) in a.instructions.iter().zip(&b.instructions).enumerate() {
        if x != y {
            let _ = writeln!(out, "  vCPU {n} ran {x} instructions on {}, {y} on {}", one.0, two.0);
        }
    }
    if a.ram != b.ram {
        let differing: Vec<usize> = (0..a.ram.len()).filter(|&i| a.ram[i] != b.ram[i]).collect();
        let first = differing[0] as u64;
        let _ = writeln!(
            out,
            "  memory: {} bytes differ, the first at {first:#x} ({}; {:#04x} on {}, {:#04x} on {})",
            differing.len(),
            region(first),
            a.ram[first as usize],
            one.0,
            b.ram[first as usize],
            two.0
        );
        let mut last = u64::MAX;
        for &i in differing.iter().take(200) {
            let page = i as u64 >> 12;
            if page != last {
                last = page;
                let _ = writeln!(out, "    page {:#x} ({})", page << 12, region((page << 12) + (i as u64 & 0xfff)));
            }
        }
    }
    (!out.is_empty()).then_some(out)
}

/// What lives at a physical address, for a report.
pub fn region(pa: u64) -> &'static str {
    match pa {
        0..0x1000 => "null",
        0x1000..VBAR => "page tables",
        VBAR..MODIFIER => "kernel: vectors, handlers, services",
        MODIFIER..LOG => "the second vCPU's steps",
        LOG..STACK => "the exception log",
        STACK..FRAMES => "the kernel's stacks",
        FRAMES..DATA => "code frames",
        DATA..SPARE => "data",
        _ => "spare frames",
    }
}

/// Counts the exceptions of a run from its log: the entries from `LOG` to the cursor (the last
/// `LOG_END - LOG` bytes of them, when it has wrapped round).
pub fn reached(ended: &Ended) -> Reached {
    let mut seen = Reached { scenarios: 1, interrupts: ended.interrupts, ..Reached::default() };
    let cursor = ended.cpus[0].sys.tpidr_el1.clamp(LOG, LOG_END);
    for at in (LOG..cursor).step_by(32) {
        let esr = u64::from_le_bytes(ended.ram[at as usize..][..8].try_into().unwrap_or([0; 8]));
        if esr != 0x1ee7 {
            *seen.exceptions.entry((esr >> 26) as u32).or_default() += 1;
        }
    }
    seen
}

/// The interpreter as a [`Machine`]: the reference. `warm` keeps what its TLBs learned from
/// one scenario to the next; the scenarios change tables, so it forgets them at each `load` unless
/// asked not to (a [`Mmu`] learns from the registers alone).
pub struct Interpreters {
    memory: Vec<u8>,
    mmus: Vec<Mmu>,
    /// Exceptions taken, by `ESR_EL1` class, and interrupts, over all the runs of this machine.
    pub reached: Reached,
    /// A fault planted in this machine, to see that the comparison finds it.
    pub plant: Option<Plant>,
}

/// What a planted machine gets wrong, one for each group of [`super::scenario::Group`] that the
/// interpreter can be wrong in by itself (the group of code that writes code needs a translator,
/// whose stale blocks are the fault).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Plant {
    /// A data abort's `FAR_EL1` is the page, not the address.
    FarIsPage,
    /// A `TLBI` this vCPU runs drops nothing.
    TlbiIgnored,
    /// An interrupt is never taken.
    InterruptsIgnored,
    /// What another vCPU asked (`TLBI`s) doesn't reach this one.
    BroadcastsIgnored,
}

impl Interpreters {
    pub fn new() -> Interpreters {
        Interpreters { memory: Vec::new(), mmus: Vec::new(), reached: Reached::default(), plant: None }
    }
}

impl Default for Interpreters {
    fn default() -> Interpreters {
        Interpreters::new()
    }
}

/// The memory as the CPU's [`Env`], noting what the instructions ask of other vCPUs.
pub struct Bus<'a> {
    pub memory: &'a mut [u8],
    pub tlbi: Vec<Tlbi>,
    pub code: Vec<Option<u64>>,
}

impl Env for Bus<'_> {
    fn read(&mut self, address: u64, into: &mut [u8]) -> bool {
        match self.memory.get(address as usize..).and_then(|m| m.get(..into.len())) {
            Some(held) if address < RAM as u64 => {
                into.copy_from_slice(held);
                true
            }
            _ => false,
        }
    }

    fn write(&mut self, address: u64, from: &[u8]) -> bool {
        match self.memory.get_mut(address as usize..).and_then(|m| m.get_mut(..from.len())) {
            Some(held) if address < RAM as u64 => {
                held.copy_from_slice(from);
                true
            }
            _ => false,
        }
    }

    fn compare_exchange(&mut self, address: u64, size: u8, current: u128, new: u128) -> Option<bool> {
        let held = self.memory.get_mut(address as usize..)?.get_mut(..usize::from(size))?;
        let same = held[..] == current.to_le_bytes()[..held.len()];
        if same {
            held.copy_from_slice(&new.to_le_bytes()[..held.len()]);
        }
        Some(same)
    }

    fn read_register(&mut self, _: u16) -> Option<u64> {
        None
    }

    fn write_register(&mut self, _: u16, _: u64) -> bool {
        false
    }

    fn tlbi(&mut self, what: Tlbi, broadcast: bool) {
        if broadcast {
            self.tlbi.push(what);
        }
    }

    fn invalidate_code(&mut self, address: Option<u64>) {
        self.code.push(address);
    }
}

impl Machine for Interpreters {
    fn name(&self) -> String {
        match self.plant {
            Some(plant) => format!("interpreter with a fault planted: {plant:?}"),
            None => "interpreter".into(),
        }
    }

    fn load(&mut self, ram: &[u8], vcpus: usize) {
        self.memory = ram.to_vec();
        self.mmus = (0..vcpus).map(|_| Mmu::new()).collect();
    }

    fn run(&mut self, vcpu: usize, cpu: &mut CpuState, pending: bool, budget: u64) -> Slice {
        let mut bus = Bus { memory: &mut self.memory, tlbi: Vec::new(), code: Vec::new() };
        let (mut n, mut interrupted, mut last) = (0, false, Step::Next);
        while n < budget {
            if pending && self.plant != Some(Plant::InterruptsIgnored) && cpu.interrupt(Vector::Irq) {
                interrupted = true;
                break;
            }
            // A planted `TLBI` that does nothing keeps the TLB as it was before it.
            let mut kept = None;
            if self.plant == Some(Plant::TlbiIgnored) {
                let mut word = [0; 4];
                if emu_a64interp::peek(cpu, &mut self.mmus[vcpu], &mut bus, cpu.pc, &mut word)
                    && u32::from_le_bytes(word) & 0xfff8_f000 == 0xd508_8000
                {
                    kept = Some(self.mmus[vcpu].clone());
                }
            }
            last = step(cpu, &mut self.mmus[vcpu], &mut bus);
            if let Some(mmu) = kept {
                self.mmus[vcpu] = mmu;
            }
            if self.plant == Some(Plant::FarIsPage)
                && let Step::Exception(e) = last
                && e.syndrome >> 26 == 0x24
            {
                cpu.sys.far &= !0xfff;
            }
            n += 1;
            if let Step::Exception(e) = last {
                *self.reached.exceptions.entry(e.syndrome >> 26).or_default() += 1;
            }
            if !matches!(last, Step::Next | Step::Exception(_)) {
                break;
            }
        }
        if interrupted {
            self.reached.interrupts += 1;
        }
        Slice { instructions: n, interrupted, step: last, tlbi: bus.tlbi, code: bus.code }
    }

    fn tlbi(&mut self, vcpu: usize, what: Tlbi) {
        if self.plant != Some(Plant::BroadcastsIgnored) {
            self.mmus[vcpu].flush(what);
        }
    }

    fn code_changed(&mut self, _: usize, _: Option<u64>) {
        // The interpreter reads each instruction from memory.
    }

    fn ram(&mut self) -> Vec<u8> {
        self.memory.clone()
    }
}
