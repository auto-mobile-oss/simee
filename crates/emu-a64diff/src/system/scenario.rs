//! Scenarios: a machine's memory (tables, kernel, programs, data), the vCPUs' registers, and what
//! happens while they run (interrupts, the second vCPU's steps), drawn from a seed for one of five
//! groups, and shrunk to what still differs.

use std::fmt::Write as _;

use emu_a64cpu::{CpuState, sctlr};

use super::asm::{self, Tlbi};
use super::kernel::{self, CodeSync, Op};
use super::layout::*;
use super::program::{self, Shape, Units};
use super::run::{Machine, differences, run};
use crate::rng::Random;

/// The five groups of the comparison.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Group {
    /// Loads, stores, pairs and branches across pages, and faults in the middle of a program that
    /// the handler records and returns from.
    Faults,
    /// Page tables that change between and inside programs, TLB maintenance of each kind, and two
    /// address spaces that map one address to different code.
    Tables,
    /// Code that writes code, with the cache maintenance the architecture asks, and one frame at
    /// two addresses.
    Rewrites,
    /// `SVC` and `ERET` between EL0 and EL1 with random PSTATE bits, and interrupts at random counts.
    Privilege,
    /// A second vCPU that changes page tables with broadcast `TLBI` or rewrites code.
    Cores,
}

impl Group {
    pub const ALL: [Group; 5] = [Group::Faults, Group::Tables, Group::Rewrites, Group::Privilege, Group::Cores];

    pub fn name(self) -> &'static str {
        match self {
            Group::Faults => "faults",
            Group::Tables => "tables",
            Group::Rewrites => "rewrites",
            Group::Privilege => "privilege",
            Group::Cores => "cores",
        }
    }
}

/// A program in memory, for shrinking and reports.
#[derive(Clone, Debug)]
pub struct Program {
    pub name: &'static str,
    /// The frame of each page of it.
    pub frames: Vec<u64>,
    pub words: usize,
    /// The address its first word is run at.
    pub at: u64,
    /// The sequences that rewrite a word, whole or not at all.
    pub units: Units,
}

impl Program {
    fn address(&self, index: usize) -> u64 {
        self.frames[index / 1024] + 4 * (index as u64 % 1024)
    }
}

#[derive(Clone)]
pub struct Scenario {
    pub group: Group,
    pub ram: Vec<u8>,
    pub cpus: Vec<CpuState>,
    /// Instructions vCPU 0 runs.
    pub budget: u64,
    /// At these counts of vCPU 0's instructions the interrupt line goes high, until it is taken.
    pub irqs: Vec<u64>,
    /// At these counts the second vCPU runs its next step.
    pub steps: Vec<u64>,
    pub services: Vec<Vec<Op>>,
    pub modifier: Vec<Vec<Op>>,
    pub programs: Vec<Program>,
    /// What the rights of the pages that X1's loads and stores reach were made.
    pub rights: Vec<(u64, Rights)>,
    pub notes: Vec<String>,
}

fn put_words(ram: &mut [u8], at: u64, words: &[u32]) {
    for (i, word) in words.iter().enumerate() {
        ram[at as usize + 4 * i..][..4].copy_from_slice(&word.to_le_bytes());
    }
}

fn put_entry(ram: &mut [u8], table: u64, index: u64, entry: u64) {
    ram[(table + 8 * index) as usize..][..8].copy_from_slice(&entry.to_le_bytes());
}

fn get_word(ram: &[u8], at: u64) -> u32 {
    u32::from_le_bytes(ram[at as usize..][..4].try_into().unwrap_or([0; 4]))
}

impl Scenario {
    /// Rewrites the kernel's code from `services` and `modifier`.
    pub fn rebuild_kernel(&mut self) {
        kernel::install(&mut self.ram, &self.services);
        kernel::install_steps(&mut self.ram, &self.modifier);
    }

    /// The program's word `index` and a replacement.
    fn word(&self, program: usize, index: usize) -> u32 {
        get_word(&self.ram, self.programs[program].address(index))
    }

    fn set_word(&mut self, program: usize, index: usize, word: u32) {
        let at = self.programs[program].address(index);
        put_words(&mut self.ram, at, &[word]);
    }

    /// Whether removing words `range` of program `program` leaves each sequence that rewrites a word
    /// whole, or removes all of it: a sequence without its cache maintenance is allowed to run stale.
    fn whole_units(&self, program: usize, range: std::ops::Range<usize>) -> bool {
        self.programs[program].units.all().into_iter().all(|(start, len)| {
            let inside = start..start + len;
            let live = inside.clone().any(|k| self.word(program, k) != asm::NOP);
            let touched = range.start < inside.end && inside.start < range.end;
            !live || !touched || (range.start <= inside.start && range.end >= inside.end)
        })
    }

    /// A text that says what the scenario is, with the words of each program that aren't `NOP`.
    pub fn describe(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(
            out,
            "group {}, {} instructions, interrupts at {:?}, second vCPU's steps at {:?}",
            self.group.name(),
            self.budget,
            self.irqs,
            self.steps
        );
        for note in &self.notes {
            let _ = writeln!(out, "  {note}");
        }
        let c = &self.cpus[0];
        let _ = writeln!(
            out,
            "  vCPU 0 starts at EL{} pc {:#x}, daif {:#x}, nzcv {:#x}, x0-x9 {:x?}",
            c.pstate.el,
            c.pc,
            c.pstate.daif,
            c.pstate.nzcv,
            &c.x[..10]
        );
        let _ = writeln!(out, "  data pages: {}", self.rights.iter().map(|(p, r)| format!("{p:#x} {r:?}")).collect::<Vec<_>>().join(", "));
        for (n, ops) in self.services.iter().enumerate() {
            if !ops.is_empty() {
                let _ = writeln!(out, "  service {n}: {ops:x?}");
            }
        }
        for (n, ops) in self.modifier.iter().enumerate() {
            let _ = writeln!(out, "  second vCPU step {n}: {ops:x?}");
        }
        for (n, p) in self.programs.iter().enumerate() {
            let _ = writeln!(out, "  program {} at {:#x}, {} words, frames {:x?}, the other words NOP:", p.name, p.at, p.words, p.frames);
            for i in 0..p.words {
                let w = self.word(n, i);
                if w != asm::NOP {
                    let _ = writeln!(out, "    {:#07x}: {w:08x}", 4 * i);
                }
            }
        }
        out
    }
}

/// Whether the two machines end differently on `scenario`.
pub fn compare(one: &mut dyn Machine, two: &mut dyn Machine, scenario: &Scenario) -> Option<String> {
    let first = run(one, scenario);
    let second = run(two, scenario);
    let (a, b) = (one.name(), two.name());
    differences((&a, &first), (&b, &second))
}

/// The smallest scenario that still differs that this can find: a shorter run, fewer interrupts
/// and steps, services of fewer operations, and the words of the programs replaced by `NOP`.
pub fn shrink(one: &mut dyn Machine, two: &mut dyn Machine, scenario: &Scenario) -> Scenario {
    let mut s = scenario.clone();
    let mut differs = |s: &Scenario| compare(one, two, s).is_some();
    loop {
        let mut changed = false;
        // A shorter run.
        let mut cut = s.budget / 2;
        while cut >= 1 {
            let mut t = s.clone();
            t.budget = t.budget.saturating_sub(cut);
            if t.budget > 0 && t.budget < s.budget && differs(&t) {
                s = t;
                changed = true;
            } else {
                cut /= 2;
            }
        }
        for i in (0..s.irqs.len()).rev() {
            let mut t = s.clone();
            t.irqs.remove(i);
            if differs(&t) {
                s = t;
                changed = true;
            }
        }
        for i in (0..s.steps.len()).rev() {
            let mut t = s.clone();
            t.steps.remove(i);
            t.modifier[i].clear();
            t.rebuild_kernel();
            if differs(&t) {
                s = t;
                changed = true;
            }
        }
        // A service goes whole: its TLB maintenance with the write of the entry it is for.
        for n in 0..s.services.len() {
            if s.services[n].is_empty() {
                continue;
            }
            let mut t = s.clone();
            t.services[n].clear();
            t.rebuild_kernel();
            if differs(&t) {
                s = t;
                changed = true;
            }
        }
        for n in 0..s.programs.len() {
            let words = s.programs[n].words;
            let mut size = words.next_power_of_two() / 2;
            while size >= 1 {
                let mut i = 0;
                while i < words {
                    let end = (i + size).min(words);
                    let held: Vec<u32> = (i..end).map(|k| s.word(n, k)).collect();
                    if held.iter().all(|&w| w == asm::NOP) || !s.whole_units(n, i..end) {
                        i = end;
                        continue;
                    }
                    let mut t = s.clone();
                    for k in i..end {
                        t.set_word(n, k, asm::NOP);
                    }
                    if differs(&t) {
                        s = t;
                        changed = true;
                    }
                    i = end;
                }
                size /= 2;
            }
        }
        if !changed {
            return s;
        }
    }
}

/// The frames a program's pages are in, drawn without repeating from the code frames.
fn frames(random: &mut Random, pool: &mut Vec<u64>, pages: usize) -> Vec<u64> {
    (0..pages).map(|_| pool.swap_remove(random.below(pool.len() as u64) as usize)).collect()
}

/// A level 3 operation's TLBI of the page at `va` for the ASIDs given, of a kind drawn.
fn tlbi(random: &mut Random, va: u64, asids: &[u64], broadcast: Option<bool>) -> Op {
    let what =
        [Tlbi::All, Tlbi::Asid, Tlbi::Address, Tlbi::AddressAllAsids, Tlbi::LastLevel, Tlbi::LastLevelAllAsids][random.below(6) as usize];
    let broadcast = broadcast.unwrap_or(random.below(2) == 0);
    Op::Tlbi { what, broadcast, va, asids: asids.to_vec() }
}

/// A scenario of `group` from `random`.
// The services are numbered, and a service's number is what a program calls it by.
#[allow(clippy::needless_range_loop)]
pub fn generate(random: &mut Random, group: Group) -> Scenario {
    let mut ram = vec![0u8; RAM];
    for chunk in ram[DATA as usize..SPARE_END as usize].chunks_mut(8) {
        let value = random.next().to_le_bytes();
        chunk.copy_from_slice(&value[..chunk.len()]);
    }
    let mut notes = Vec::new();
    // The program: its length, pages and shape.
    let lengths: &[usize] = match group {
        Group::Faults => &[64, 400, 1200, 2500, 3000],
        Group::Rewrites => &[64, 300, 1100, 2100],
        _ => &[64, 200, 600, 1500],
    };
    let len = lengths[random.below(lengths.len() as u64) as usize];
    let pages = len.div_ceil(1024);
    let mut pool: Vec<u64> = (0..(FRAMES_END - FRAMES) / 0x1000).map(|i| FRAMES + 0x1000 * i).collect();
    let frames_a = frames(random, &mut pool, pages);
    let frames_b = if group == Group::Tables { frames(random, &mut pool, pages) } else { Vec::new() };
    let high = group == Group::Tables && random.below(3) == 0;
    let rewrites = (group == Group::Rewrites).then(|| random.below(2) == 0);
    let nservices = match group {
        Group::Tables => 4 + random.below(5) as u32,
        Group::Privilege => 2 + random.below(5) as u32,
        Group::Rewrites => 2,
        _ => 0,
    };
    let shape = Shape {
        services: if group == Group::Rewrites { nservices.min(2) } else { nservices },
        rewrites,
        high,
        crossing: true,
        masks: group == Group::Privilege,
    };
    let (program_a, units_a) = program::program(random, len, &shape);
    let (program_b, units_b) = if frames_b.is_empty() { (Vec::new(), Units::default()) } else { program::program(random, len, &shape) };
    let at = if high { HIGH } else { CODE };
    for (i, w) in program_a.iter().enumerate() {
        put_words(&mut ram, frames_a[i / 1024] + 4 * (i as u64 % 1024), &[*w]);
    }
    for (i, w) in program_b.iter().enumerate() {
        put_words(&mut ram, frames_b[i / 1024] + 4 * (i as u64 % 1024), &[*w]);
    }
    let mut programs = vec![Program { name: "A", frames: frames_a.clone(), words: len, at, units: units_a.clone() }];
    if !frames_b.is_empty() {
        programs.push(Program { name: "B", frames: frames_b.clone(), words: len, at, units: units_b });
    }
    // Page tables.
    put_entry(&mut ram, A_L1, 0, table(A_L2));
    put_entry(&mut ram, A_L2, 0, table(LOW_L3));
    put_entry(&mut ram, A_L2, 1, table(CODE_L3_A));
    put_entry(&mut ram, B_L1, 0, table(B_L2));
    put_entry(&mut ram, B_L2, 0, table(LOW_L3));
    put_entry(&mut ram, B_L2, 1, table(CODE_L3_B));
    put_entry(&mut ram, B_L0, 0, table(B_L1));
    put_entry(&mut ram, HIGH_A_L1, 0, table(HIGH_A_L2));
    put_entry(&mut ram, HIGH_A_L2, 1, table(CODE_L3_A));
    put_entry(&mut ram, HIGH_B_L1, 0, table(HIGH_B_L2));
    put_entry(&mut ram, HIGH_B_L2, 1, table(CODE_L3_B));
    // The low 2 MiB: the kernel, the frames and data, each page at its own address.
    // How much of the data the programs reach is refused: none of it, or a little, or a third.
    let bad = [0, 4, 12, 35][random.below(4) as usize];
    let mut rights = Vec::new();
    for index in 1..((SPARE_END) / 0x1000) {
        let pa = index * 0x1000;
        let r = if (DATA..DATA_END).contains(&pa) {
            if (WINDOW..WINDOW_END).contains(&pa) {
                // A little of everything, more of what works.
                let roll = random.below(100);
                let r = if roll < bad / 2 {
                    Rights::Nothing
                } else if roll < bad {
                    Rights::ReadOnly
                } else {
                    Rights::ReadWrite
                };
                rights.push((pa, r));
                r
            } else {
                Rights::ReadWrite
            }
        } else {
            Rights::Kernel
        };
        put_entry(&mut ram, LOW_L3, index, page(pa, r));
    }
    // The code: A's and B's frames at `CODE`, and at `ALIAS` the same frames for writing.
    // EL1 never runs what EL0 writes: a program that is written in place is EL0's alone.
    let code_rights = if rewrites == Some(false) { Rights::CodeWrite } else { Rights::Code };
    for (i, &frame) in frames_a.iter().enumerate() {
        put_entry(&mut ram, CODE_L3_A, i as u64, page(frame, code_rights));
        put_entry(&mut ram, CODE_L3_A, 64 + i as u64, page(frame, Rights::ReadWrite));
    }
    for (i, &frame) in frames_b.iter().enumerate() {
        put_entry(&mut ram, CODE_L3_B, i as u64, page(frame, code_rights));
        put_entry(&mut ram, CODE_L3_B, 64 + i as u64, page(frame, Rights::ReadWrite));
    }
    // The services.
    let asid_a = 1;
    let asid_b = if random.below(2) == 0 { 1 } else { 2 };
    let asids = if asid_a == asid_b { vec![asid_a] } else { vec![asid_a, asid_b] };
    let page_frame = |va: u64| va & !0xfff;
    let window_page = |random: &mut Random| WINDOW + 0x1000 * random.below((WINDOW_END - WINDOW) / 0x1000);
    let mut services: Vec<Vec<Op>> = vec![Vec::new(); SERVICE_SLOTS as usize];
    let mut modifier = Vec::new();
    let mut steps = Vec::new();
    let budget = match group {
        Group::Faults => 100 + random.below(6000),
        Group::Cores => 400 + random.below(6000),
        _ => 200 + random.below(8000),
    };
    let tcr_a = tcr(25, high);
    let tcr_b = tcr(25 + random.below(3), high);
    let switched_ttbr0 = ttbr(B_L1, asid_b);
    let home_ttbr0 = ttbr(A_L1, asid_a);
    let switched_ttbr1 = ttbr(HIGH_B_L1, 0);
    let home_ttbr1 = ttbr(HIGH_A_L1, 0);
    match group {
        Group::Tables => {
            for n in 0..nservices as usize {
                let mut ops = Vec::new();
                match random.below(7) {
                    // A data page's rights, or its frame.
                    0..=2 => {
                        let va = window_page(random);
                        let r = [Rights::Nothing, Rights::ReadOnly, Rights::ReadWrite][random.below(3) as usize];
                        ops.push(Op::Pte { table: LOW_L3, index: va >> 12, value: page(page_frame(va), r) });
                        ops.push(tlbi(random, va, &asids, None));
                        notes.push(format!("service {n}: page {va:#x} becomes {r:?}"));
                    }
                    3 => {
                        let va = window_page(random);
                        let spare = SPARE + 0x1000 * random.below((SPARE_END - SPARE) / 0x1000);
                        ops.push(Op::Pte { table: LOW_L3, index: va >> 12, value: page(spare, Rights::ReadWrite) });
                        ops.push(tlbi(random, va, &asids, None));
                        notes.push(format!("service {n}: page {va:#x} is the frame {spare:#x}"));
                    }
                    // Another address space at the same addresses.
                    4 | 5 if !frames_b.is_empty() => {
                        if high {
                            ops.push(Op::Ttbr1(if random.below(2) == 0 { switched_ttbr1 } else { home_ttbr1 }));
                        } else {
                            let to_b = random.below(2) == 0;
                            if to_b {
                                ops.push(Op::Tcr(tcr_b));
                                ops.push(Op::Ttbr0(switched_ttbr0));
                            } else {
                                ops.push(Op::Ttbr0(home_ttbr0));
                                ops.push(Op::Tcr(tcr_a));
                            }
                        }
                        // With one ASID for both the old space's entries answer for the new one's.
                        if asid_a == asid_b || high || random.below(3) == 0 {
                            ops.push(tlbi(random, CODE, &asids, None));
                            if asid_a == asid_b || high {
                                ops.push(Op::Tlbi { what: Tlbi::All, broadcast: random.below(2) == 0, va: 0, asids: vec![] });
                            }
                        }
                        notes.push(format!("service {n}: switch space"));
                    }
                    // A code page of A's mapped to B's frame (or not there).
                    _ => {
                        let i = random.below(pages as u64);
                        let va = CODE + 0x1000 * i;
                        let entry = match (frames_b.get(i as usize), random.below(3)) {
                            (Some(&b), 0 | 1) => page(b, Rights::Code),
                            (_, 2) => 0,
                            _ => page(frames_a[i as usize], Rights::Code),
                        };
                        ops.push(Op::Pte { table: CODE_L3_A, index: i, value: entry });
                        ops.push(tlbi(random, if high { HIGH + 0x1000 * i } else { va }, &asids, None));
                        notes.push(format!("service {n}: code page {i} of A is {entry:#x}"));
                    }
                }
                if !kernel::fits(&ops) {
                    ops.truncate(1);
                }
                services[n] = ops;
            }
        }
        Group::Rewrites => {
            // The kernel writes code, too, and invalidates the way each service says.
            for n in 0..2 {
                let index = units_a.target(random, len);
                let at = programs[0].address(index);
                let word = match crate::flow::word(random, index, len, &|s| units_a.interior(s)).as_slice() {
                    [one] => *one,
                    _ => asm::NOP,
                };
                let sync = [CodeSync::Address, CodeSync::AllBroadcast, CodeSync::All][random.below(3) as usize];
                services[n] = vec![Op::Write { pa: at, word, sync }];
                notes.push(format!("service {n}: the kernel writes {word:08x} at slot {index}, {sync:?}"));
            }
        }
        Group::Privilege => {
            for n in 0..nservices as usize {
                let modes = [0b00000u64, 0b00100, 0b00101, 0b00000, 0b00100, 0b01000];
                let mut set = modes[random.below(6) as usize];
                set |= random.below(16) << 28;
                set |= random.below(16) << 6;
                if random.below(3) == 0 {
                    set |= 1 << 22;
                }
                if random.below(8) == 0 {
                    set |= 1 << 20;
                }
                let keep = !(0x1f | (0xf << 28) | (0xf << 6) | (1 << 22) | (1 << 20));
                services[n] = vec![Op::Spsr { keep, set }];
                notes.push(format!("service {n}: returns with {set:#x}"));
            }
        }
        Group::Cores => {
            let count = 2 + random.below(5) as usize;
            for _ in 0..count {
                let mut ops = Vec::new();
                match random.below(4) {
                    0 | 1 => {
                        let va = window_page(random);
                        let r = [Rights::Nothing, Rights::ReadOnly, Rights::ReadWrite][random.below(3) as usize];
                        ops.push(Op::Pte { table: LOW_L3, index: va >> 12, value: page(page_frame(va), r) });
                        ops.push(tlbi(random, va, &asids, Some(true)));
                    }
                    2 => {
                        let va = window_page(random);
                        let spare = SPARE + 0x1000 * random.below((SPARE_END - SPARE) / 0x1000);
                        ops.push(Op::Pte { table: LOW_L3, index: va >> 12, value: page(spare, Rights::ReadWrite) });
                        ops.push(tlbi(random, va, &asids, Some(true)));
                    }
                    _ => {
                        let index = units_a.target(random, len);
                        let at = programs[0].address(index);
                        let word = match crate::flow::word(random, index, len, &|s| units_a.interior(s)).as_slice() {
                            [one] => *one,
                            _ => asm::NOP,
                        };
                        let sync = [CodeSync::Address, CodeSync::AllBroadcast][random.below(2) as usize];
                        ops.push(Op::Write { pa: at, word, sync });
                    }
                }
                modifier.push(ops);
                steps.push(random.below(budget));
            }
        }
        Group::Faults => {}
    }
    // The vCPUs.
    let mut cpu = CpuState::new(0);
    cpu.pstate.el = 0;
    cpu.pstate.sp_sel = false;
    cpu.pstate.daif = if group == Group::Privilege { [0, 0, 0, 0x2, 0x1, 0x3][random.below(6) as usize] } else { 0xf };
    cpu.pstate.nzcv = random.below(16) as u8;
    cpu.pc = at;
    for n in [0, 2, 3, 4] {
        cpu.x[n] = random.value();
    }
    cpu.x[1] = BASE;
    cpu.x[5] = at;
    cpu.x[8] = program::CROSS_UP;
    cpu.x[9] = program::CROSS_DOWN;
    cpu.sp_el0 = BASE + 0x8000;
    cpu.sp_el1 = STACK;
    for v in &mut cpu.fp.v {
        *v = (u128::from(random.next()) << 64) | u128::from(random.next());
    }
    cpu.sys.sctlr = sctlr::RESET | sctlr::M | (1 << 9) | sctlr::DZE | sctlr::UCT | sctlr::UCI;
    cpu.sys.tcr = tcr_a;
    cpu.sys.ttbr0 = home_ttbr0;
    cpu.sys.ttbr1 = home_ttbr1;
    cpu.sys.mair = MAIR;
    cpu.sys.vbar = VBAR;
    cpu.sys.cpacr = 3 << 20;
    cpu.sys.tpidr_el1 = LOG;
    let mut cpus = vec![cpu.clone()];
    if group == Group::Cores {
        let mut other = CpuState::new(1);
        other.pstate.daif = 0xf;
        other.pc = MODIFIER;
        other.sp_el1 = STACK1;
        other.sys = cpu.sys.clone();
        other.sys.tcr = tcr(25, false);
        other.sys.ttbr0 = home_ttbr0;
        other.sys.tpidr_el1 = LOG + 0x2000;
        cpus.push(other);
    }
    steps.sort_unstable();
    let mut irqs: Vec<u64> = Vec::new();
    if group == Group::Privilege {
        irqs = (0..1 + random.below(4)).map(|_| random.below(budget)).collect();
        irqs.sort_unstable();
    }
    let mut scenario = Scenario { group, ram, cpus, budget, irqs, steps, services, modifier, programs, rights, notes };
    scenario.rebuild_kernel();
    scenario
}
