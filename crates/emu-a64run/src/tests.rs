//! Translated code against the interpreter: the same program from the same state, on two copies
//! of the same memory, compared register by register and byte by byte.

#![allow(clippy::unwrap_used)]

use std::sync::Arc;

use emu_a64cpu::{CpuState, sctlr};
use emu_a64dec::{Args, decode};
use emu_a64gen::{Features, Mode};
use emu_a64interp::{Env, Mmu, Step, Tlbi, step};
use emu_hvf::{GuestRam, RamRange};

use super::*;

/// Guest RAM: the tables, then the code, then from 1 MiB the data.
const BASE: u64 = 0x4000_0000;
const SIZE: u64 = 4 << 20;
const CODE: u64 = BASE + 0x1_0000;
/// Where the pointer registers point: the middle of the data.
const MIDDLE: u64 = BASE + 0x28_0000;
const HVC: u32 = 0xd400_0002;
const NOP: u32 = 0xd503_201f;

struct Machine {
    ram: Arc<GuestRam>,
}

impl Env for Machine {
    fn read(&mut self, address: u64, into: &mut [u8]) -> bool {
        self.ram.read(address, into).is_ok()
    }

    fn write(&mut self, address: u64, from: &[u8]) -> bool {
        self.ram.write(address, from).is_ok()
    }

    fn compare_exchange(&mut self, address: u64, size: u8, current: u128, new: u128) -> Option<bool> {
        self.ram.compare_exchange(address, size, current, new)
    }

    fn read_register(&mut self, _number: u16) -> Option<u64> {
        None
    }

    fn write_register(&mut self, _number: u16, _value: u64) -> bool {
        false
    }
}

/// Numbers from a small generator, the same every run.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    /// A value that reaches the edges more often than chance would.
    fn value(&mut self) -> u64 {
        match self.below(8) {
            0 => 0,
            1 => u64::MAX,
            2 => 1 << self.below(64),
            3 => self.below(64),
            4 => 0x8000_0000,
            _ => self.next(),
        }
    }
}

fn machine(program: &[u32]) -> Machine {
    let ram = Arc::new(GuestRam::new(BASE, SIZE).unwrap());
    // TTBR0 names a level 1 table (39-bit addresses) with one 1 GiB block over the RAM: Normal
    // memory, inner shareable, accessed, for EL1.
    let block: u64 = BASE | (1 << 10) | (3 << 8) | 1;
    ram.write(BASE + 8, &block.to_le_bytes()).unwrap();
    for (i, word) in program.iter().enumerate() {
        ram.write(CODE + 4 * i as u64, &word.to_le_bytes()).unwrap();
    }
    Machine { ram }
}

fn cpu(random: &mut Random) -> CpuState {
    let mut cpu = CpuState::new(0);
    // T0SZ 25; no walks of TTBR1.
    cpu.sys.tcr = 25 | (1 << 23);
    cpu.sys.ttbr0 = BASE;
    cpu.sys.mair = 0xff;
    cpu.sys.sctlr = sctlr::RESET | sctlr::M | sctlr::SA;
    cpu.pc = CODE;
    for x in &mut cpu.x {
        *x = random.value();
    }
    cpu.sp_el1 = MIDDLE + 16 * random.below(64);
    cpu.sp_el0 = random.value();
    cpu.pstate.nzcv = random.below(16) as u8;
    // Floating point and SIMD don't trap.
    cpu.sys.cpacr = 3 << 20;
    for v in &mut cpu.fp.v {
        *v = vector(random);
    }
    cpu.fp.fpcr = if random.below(2) == 0 { 0 } else { random.next() & area::FPCR_WRITABLE };
    cpu.fp.fpsr = if random.below(4) == 0 { random.next() & area::FPSR_WRITABLE } else { 0 };
    cpu
}

/// A vector register of floating point numbers of one width, the edges of their formats often.
fn vector(random: &mut Random) -> u128 {
    let width: u32 = [16, 32, 64][random.below(3) as usize];
    let (exponent, fraction) = match width {
        16 => (5, 10),
        32 => (8, 23),
        _ => (11, 52),
    };
    let max = (1u64 << exponent) - 1;
    (0..128 / width).fold(0, |all, lane| {
        let e = match random.below(6) {
            0 => 0,
            1 => max,
            2 => max >> 1,
            _ => random.below(max + 1),
        };
        let mantissa = match random.below(3) {
            0 => 0,
            _ => random.next() & ((1 << fraction) - 1),
        };
        let element = (random.below(2) << (width - 1)) | (e << fraction) | mantissa;
        all | u128::from(element) << (lane * width)
    })
}

/// Runs both to the first step that isn't the next instruction, and compares them.
fn compare(program: &[u32], mut cpu: CpuState, translator: &mut Translator, what: &str) {
    let mut theirs = machine(program);
    let mut ours = machine(program);
    let mut their_cpu = cpu.clone();
    let mut mmu = Box::new(Mmu::new());
    let mut steps = 0u64;
    let their_step = loop {
        let came = step(&mut their_cpu, &mut mmu, &mut theirs);
        steps += 1;
        if came != Step::Next || steps == 100_000 {
            break came;
        }
    };
    // Other memory at the same addresses: nothing of the last program's holds.
    translator.ram.clear();
    translator.code_changed(None);
    translator.map(BASE, Arc::new(RamRange::new(ours.ram.clone(), BASE, SIZE as usize).unwrap()));
    let mut mmu = Box::new(Mmu::new());
    let mut ran = 0u64;
    let our_step = loop {
        let came = translator.run(&mut cpu, &mut mmu, &mut ours, None, 100_000 - ran);
        ran += came.instructions;
        if came.step != Step::Next || ran == 100_000 {
            break came.step;
        }
        assert!(came.instructions > 0, "{what}: no progress at {:#x}", cpu.pc);
    };
    // What the store-exclusive would compare with is the interpreter's alone.
    cpu.monitor = None;
    their_cpu.monitor = None;
    let listing = || program.iter().map(|w| format!("{w:#010x} {:?}", decode(*w).map(|i| i.op))).collect::<Vec<_>>().join("\n");
    assert_eq!(cpu, their_cpu, "{what}\n{}", listing());
    assert_eq!(our_step, their_step, "{what}\n{}", listing());
    assert_eq!(ran, steps, "{what}: instructions\n{}", listing());
    let mut a = vec![0; SIZE as usize];
    let mut b = vec![0; SIZE as usize];
    theirs.ram.read(BASE, &mut a).unwrap();
    ours.ram.read(BASE, &mut b).unwrap();
    let differs = a.iter().zip(&b).position(|(x, y)| x != y);
    assert_eq!(differs, None, "{what}: RAM from {BASE:#x}\n{}", listing());
}

/// Whether the generator takes `word` alone.
fn taken(word: u32) -> bool {
    let mode = Mode { view: 1, memory: true, check_sp: true, host: host_features() };
    emu_a64gen::block(CODE, &[word], mode, 4096, &emu_a64gen::gate()).is_some()
}

/// A random instruction of general data processing that the generator takes.
fn data_processing(random: &mut Random) -> u32 {
    loop {
        let word = random.next() as u32;
        let Some(insn) = decode(word) else { continue };
        let kind = matches!(
            insn.args,
            Args::Adr { .. }
                | Args::Imm2 { .. }
                | Args::MovWide { .. }
                | Args::Bitfield { .. }
                | Args::Extr { .. }
                | Args::Shifted { .. }
                | Args::Extended { .. }
                | Args::Regs { .. }
                | Args::CondSelect { .. }
                | Args::CondCompare { .. }
                | Args::CondCompareImm { .. }
        );
        if kind && taken(word) {
            return word;
        }
    }
}

/// Base registers of the memory instructions: with a home, without one, and SP.
const BASES: [u32; 5] = [20, 21, 13, 16, 31];
/// Index registers, which hold small numbers.
const INDEXES: [u32; 2] = [24, 15];

fn memory_access(random: &mut Random) -> u32 {
    loop {
        let mut word = random.next() as u32;
        word = (word & !(31 << 5)) | (BASES[random.below(5) as usize] << 5);
        let Some(insn) = decode(word) else { continue };
        match insn.args {
            Args::Mem { vector: false, addr, .. } => match addr {
                emu_a64dec::Addr::Index { .. } => {
                    word = (word & !(31 << 16)) | (INDEXES[random.below(2) as usize] << 16);
                }
                emu_a64dec::Addr::Literal { .. } => continue,
                _ => {}
            },
            Args::Pair { vector: false, .. } | Args::Atomic { .. } => {}
            Args::Exclusive { .. } if matches!(insn.op, emu_a64dec::Op::Ldar | emu_a64dec::Op::Stlr) => {}
            _ => continue,
        }
        if taken(word) {
            return word;
        }
    }
}

fn pointers(cpu: &mut CpuState, random: &mut Random) {
    for r in BASES.into_iter().filter(|&r| r != 31) {
        // Aligned more often than not, for the atomics.
        let low = if random.below(4) == 0 { random.below(64) } else { 16 * random.below(64) };
        cpu.x[r as usize] = MIDDLE + low;
    }
    for r in INDEXES {
        cpu.x[r as usize] = random.below(512);
    }
}

#[test]
fn data_processing_is_what_the_interpreter_does() {
    let mut translator = Translator::new().unwrap();
    let mut random = Random(0x6235);
    for case in 0..3000 {
        let mut program: Vec<u32> = (0..24).map(|_| data_processing(&mut random)).collect();
        program.push(HVC);
        let cpu = cpu(&mut random);
        compare(&program, cpu, &mut translator, &format!("case {case}"));
    }
    assert!(translator.stats().translated > 60_000, "{:?}", translator.stats());
}

#[test]
fn loads_and_stores_are_what_the_interpreter_does() {
    let mut translator = Translator::new().unwrap();
    let mut random = Random(0x6227);
    for case in 0..3000 {
        let mut program: Vec<u32> =
            (0..24).map(|_| if random.below(3) == 0 { data_processing(&mut random) } else { memory_access(&mut random) }).collect();
        program.push(HVC);
        let mut cpu = cpu(&mut random);
        pointers(&mut cpu, &mut random);
        compare(&program, cpu, &mut translator, &format!("case {case}"));
    }
    assert!(translator.stats().translated > 10_000, "{:?}", translator.stats());
}

/// Arithmetic, a stack frame, a call, a return and a loop: `x0` counts up to `rounds`.
fn loop_program(rounds: u16) -> Vec<u32> {
    vec![
        0xd280_0000,                            // mov x0, #0
        0xd280_0001 | (u32::from(rounds) << 5), // mov x1, #rounds
        0xa9bf_7bfd,                            // loop: stp x29, x30, [sp, #-16]!
        0x9400_0006,                            // bl add
        0xa8c1_7bfd,                            // ldp x29, x30, [sp], #16
        0x9100_0400,                            // add x0, x0, #1
        0xeb01_001f,                            // cmp x0, x1
        0x54ff_ff61,                            // b.ne loop
        HVC,
        0xf940_0282, // add: ldr x2, [x20]
        0x8b00_0042, // add x2, x2, x0
        0xf900_0282, // str x2, [x20]
        0xca42_1c43, // eor x3, x2, x2, lsr #7
        0xd65f_03c0, // ret
    ]
}

#[test]
fn a_loop_with_calls_runs_translated() {
    let mut translator = Translator::new().unwrap();
    let mut random = Random(1);
    let mut cpu = cpu(&mut random);
    pointers(&mut cpu, &mut random);
    compare(&loop_program(5000), cpu, &mut translator, "the loop");
    let stats = translator.stats();
    assert!(stats.interpreted < 100 && stats.translated > 50_000, "{stats:?}");
}

#[test]
fn a_budget_is_kept_to_the_instruction() {
    let mut translator = Translator::new().unwrap();
    let mut random = Random(2);
    let mut cpu = cpu(&mut random);
    pointers(&mut cpu, &mut random);
    let program = loop_program(10_000);
    let mut theirs = machine(&program);
    let mut ours = machine(&program);
    translator.map(BASE, Arc::new(RamRange::new(ours.ram.clone(), BASE, SIZE as usize).unwrap()));
    let (mut their_cpu, mut mmu, mut their_mmu) = (cpu.clone(), Box::new(Mmu::new()), Box::new(Mmu::new()));
    for budget in (1..200).chain([1000, 31, 32, 33]) {
        let ran = translator.run(&mut cpu, &mut mmu, &mut ours, None, budget);
        assert_eq!((ran.instructions, ran.step), (budget, Step::Next), "{budget}");
        for _ in 0..budget {
            assert_eq!(step(&mut their_cpu, &mut their_mmu, &mut theirs), Step::Next);
        }
        assert_eq!(cpu, their_cpu, "after a budget of {budget}");
    }
}

#[test]
fn code_that_is_written_over_runs_anew_after_ic() {
    // mov x0, #1; the same word is then written to say #2.
    let program = [
        0xd280_0020, // at: mov x0, #1
        0x8b00_0021, // add x1, x1, x0
        0x9100_0442, // add x2, x2, #1
        0xf100_0c5f, // cmp x2, #3
        0x5400_0100, // b.eq done
        0xb900_02a3, // str w3, [x21]
        0xd50b_7b35, // dc cvau, x21
        0xd503_3b9f, // dsb ish
        0xd50b_7535, // ic ivau, x21
        0xd503_3b9f, // dsb ish
        0xd503_3fdf, // isb
        0x17ff_fff5, // b at
        HVC,         // done:
    ];
    let mut translator = Translator::new().unwrap();
    let mut random = Random(3);
    let mut cpu = cpu(&mut random);
    cpu.x[1] = 0;
    cpu.x[2] = 0;
    cpu.x[3] = 0xd280_0040; // mov x0, #2
    cpu.x[21] = CODE;
    compare(&program, cpu, &mut translator, "written over");
}

#[test]
fn ic_of_a_page_drops_that_pages_blocks_and_no_others() {
    // Here: `b there`, and `back: hvc`. A page on, `there: mov x0, #1; b back`.
    let program = [0x1400_0400, HVC];
    let mut ours = machine(&program);
    let there = CODE + 0x1000;
    let write = |ram: &GuestRam, value: u32| {
        for (i, word) in [0xd280_0000 | value << 5, 0x17ff_fc00].into_iter().enumerate() {
            ram.write(there + 4 * i as u64, &u32::to_le_bytes(word)).unwrap();
        }
    };
    let ram = ours.ram.clone();
    write(&ram, 1);
    let mut translator = Translator::new().unwrap();
    translator.map(BASE, Arc::new(RamRange::new(ours.ram.clone(), BASE, SIZE as usize).unwrap()));
    let mut mmu = Box::new(Mmu::new());
    let mut run = |translator: &mut Translator| {
        let mut cpu = cpu(&mut Random(6));
        while translator.run(&mut cpu, &mut mmu, &mut ours, None, 100).step == Step::Next {}
        cpu.x[0]
    };
    assert_eq!(run(&mut translator), 1);
    let blocks = translator.stats().blocks;
    write(&ram, 2);
    translator.code_changed(Some(there));
    assert_eq!(run(&mut translator), 2);
    assert_eq!((translator.stats().blocks, translator.stats().flushes), (blocks + 1, 0), "{}", translator.report());
}

#[test]
fn a_block_looked_up_before_is_not_run_once_the_tables_no_longer_lead_to_it() {
    // mov x0, #1; hvc
    let mut ours = machine(&[0xd280_0020, HVC]);
    let mut translator = Translator::new().unwrap();
    translator.map(BASE, Arc::new(RamRange::new(ours.ram.clone(), BASE, SIZE as usize).unwrap()));
    let mut run = |table: u64| {
        let mut cpu = cpu(&mut Random(7));
        cpu.sys.ttbr0 = table;
        // The interpreter's TLB may keep what no TLBI has taken.
        let mut mmu = Box::new(Mmu::new());
        let step = loop {
            let came = translator.run(&mut cpu, &mut mmu, &mut ours, None, 100).step;
            if came != Step::Next {
                break came;
            }
        };
        (step, cpu.x[0])
    };
    let (step, x0) = run(BASE);
    assert!(matches!(step, Step::Hypercall(_)) && x0 == 1, "{step:?} {x0}");
    // A table with nothing in it.
    let (step, _) = run(BASE + 0x2000);
    assert!(matches!(step, Step::Exception(_)), "{step:?}");
}

/// A second address space over `machine`'s RAM: stage 1 maps the page at `CODE` to the one after
/// it, and nothing else. Its root is at `BASE + 0x2000`.
fn second_space(ram: &GuestRam) {
    let page = CODE & !0xfff;
    let write = |at: u64, value: u64| ram.write(at, &value.to_le_bytes()).unwrap();
    // Level 1 entry 1 (1 GiB) to a level 2 table, its entry 0 (2 MiB) to a level 3 table.
    write(BASE + 0x2000 + 8, (BASE + 0x3000) | 3);
    write(BASE + 0x3000, (BASE + 0x4000) | 3);
    let index = ((page - 0x4000_0000) >> 12) * 8;
    write(BASE + 0x4000 + index, (page + 0x1000) | (1 << 10) | (3 << 8) | 3);
}

#[test]
fn what_is_learned_in_an_address_space_is_still_known_when_the_guest_comes_back() {
    // `mov x0, #1; hvc` at CODE, `mov x0, #2; hvc` a page on, which the second space maps at CODE.
    let mut ours = machine(&[0xd280_0020, HVC]);
    for (i, word) in [0xd280_0040, HVC].into_iter().enumerate() {
        ours.ram.write(CODE + 0x1000 + 4 * i as u64, &u32::to_le_bytes(word)).unwrap();
    }
    second_space(&ours.ram);
    let mut translator = Translator::new().unwrap();
    translator.map(BASE, Arc::new(RamRange::new(ours.ram.clone(), BASE, SIZE as usize).unwrap()));
    let mut mmu = Box::new(Mmu::new());
    let mut run = |translator: &mut Translator, table: u64| {
        let mut cpu = cpu(&mut Random(8));
        cpu.sys.ttbr0 = table;
        let step = loop {
            let came = translator.run(&mut cpu, &mut mmu, &mut ours, None, 100).step;
            if came != Step::Next {
                break came;
            }
        };
        assert!(matches!(step, Step::Hypercall(_)), "{step:?}");
        cpu.x[0]
    };
    let seen: Vec<u64> = [BASE, BASE + 0x2000, BASE, BASE + 0x2000, BASE].into_iter().map(|table| run(&mut translator, table)).collect();
    assert_eq!(seen, [1, 2, 1, 2, 1], "{}", translator.report());
    // One block for each space, made once, and two sets of registers told apart.
    assert_eq!((translator.stats().blocks, translator.counts.regimes), (2, 2), "{}", translator.report());
    assert!(translator.counts.recent_hits >= 3, "{}", translator.report());
}

/// `a_tlbi_of_one_address_...` for code at `va` and the page after, mapped by `ttbr` at level 3: the lookups of the
/// second page are dropped by a `TLBI` of it as `tlb::operand` gives its address (bits 55:12), and those of the first are not.
fn tlbi_of_one_page(upper: bool) {
    // Here: `b there`. A page on, `there: mov x0, #1; hvc`. Mapped by 4 KiB pages, so a page is the block.
    let ours = machine(&[0x1400_0400]);
    for (i, word) in [0xd280_0020, HVC].into_iter().enumerate() {
        ours.ram.write(CODE + 0x1000 + 4 * i as u64, &u32::to_le_bytes(word)).unwrap();
    }
    let write = |at: u64, value: u64| ours.ram.write(at, &value.to_le_bytes()).unwrap();
    // The low half is level 1 entry 1 of TTBR0; the upper half of 39 bits is level 1 entry 1 of TTBR1 (from
    // 0xffff_ff80_0000_0000): a table of level 2, one of level 3, entries from 0x4000_0000 on.
    write(BASE + 0x2000 + 8, (BASE + 0x3000) | 3);
    write(BASE + 0x3000, (BASE + 0x4000) | 3);
    for page in [CODE, CODE + 0x1000] {
        let index = ((page - 0x4000_0000) >> 12) * 8;
        write(BASE + 0x4000 + index, page | (1 << 10) | (3 << 8) | 3);
    }
    let offset = if upper { 0xffff_ff80_0000_0000 } else { 0 };
    let mut ours = ours;
    let mut translator = Translator::new().unwrap();
    translator.map(BASE, Arc::new(RamRange::new(ours.ram.clone(), BASE, SIZE as usize).unwrap()));
    let mut mmu = Box::new(Mmu::new());
    let mut run = |translator: &mut Translator| {
        let mut cpu = cpu(&mut Random(11));
        cpu.pc = CODE + offset;
        if upper {
            // T1SZ 25, 4 KiB granule, TTBR0 not walked.
            cpu.sys.tcr = 25 | 25 << 16 | 2 << 30 | 1 << 7;
            cpu.sys.ttbr1 = BASE + 0x2000;
            cpu.sys.ttbr0 = 0;
        } else {
            cpu.sys.ttbr0 = BASE + 0x2000;
        }
        while translator.run(&mut cpu, &mut mmu, &mut ours, None, 100).step == Step::Next {}
        cpu.x[0]
    };
    // `b there` is at `CODE`: a branch of 0x1000 bytes (0x400 words): the second page is at CODE + 0x1000.
    assert_eq!(run(&mut translator), 1);
    assert_eq!(run(&mut translator), 1);
    let (recent, table) = (translator.counts.recent_hits, translator.counts.found);
    // What `tlb::operand` makes of the register of a `TLBI VAE1IS` for it.
    let va = (CODE + 0x1000 + offset) & 0x00ff_ffff_ffff_f000;
    translator.flush_tlbi(&[Tlbi::Address { va, asid: 0 }]);
    assert_eq!(run(&mut translator), 1);
    // The first page's block was known; the second's was looked up again.
    assert_eq!((translator.counts.recent_hits - recent, translator.counts.found - table), (1, 1), "{}", translator.report());
    assert_eq!(translator.stats().blocks, 2);
}

/// Three loads, from the addresses in x2, x4 and x6, into x1, x3 and x5, and the tables of
/// [`small_pages`]: level 1 at `BASE + 0x2000`, its level 2 at `BASE + 0x3000`, the
/// first 2 MiB's level 3 at `BASE + 0x4000` and the second's at `BASE + 0x5000`.
const LOADS: [u32; 4] = [0xf940_0041, 0xf940_0083, 0xf940_00c5, HVC];
const TABLES: u64 = BASE + 0x2000;
/// Three data pages, each in a slot of its own: two in the first 2 MiB and one in the second.
const DATA: [u64; 3] = [BASE + 0x10_0000, BASE + 0x10_1000, BASE + 0x30_2000];

fn descriptor(at: u64, value: u64, ram: &GuestRam) {
    ram.write(at, &value.to_le_bytes()).unwrap();
}

/// Every page of the code and `pages` onto itself, 4 KiB at a time, in the first 2 MiB, and the
/// second 2 MiB's level 3 table (`second`) at `BASE + 0x5000`.
fn small_pages(ram: &GuestRam, pages: &[u64]) {
    descriptor(TABLES + 8, (BASE + 0x3000) | 3, ram);
    descriptor(BASE + 0x3000, (BASE + 0x4000) | 3, ram);
    descriptor(BASE + 0x3008, (BASE + 0x5000) | 3, ram);
    for &page in [CODE].iter().chain(pages) {
        let first = page & !0x1f_ffff;
        let table = if first == BASE { BASE + 0x4000 } else { BASE + 0x5000 };
        descriptor(table + ((page - first) >> 12) * 8, page | (1 << 10) | (3 << 8) | 3, ram);
    }
}

/// Runs [`LOADS`] on `addresses` from a fresh CPU, and what it loaded and the translator's misses.
fn load_all(translator: &mut Translator, ours: &mut Machine, addresses: [u64; 3]) -> ([u64; 3], u64) {
    let before = translator.stats().misses;
    let mut cpu = cpu(&mut Random(12));
    cpu.sys.ttbr0 = TABLES;
    (cpu.x[2], cpu.x[4], cpu.x[6]) = (addresses[0], addresses[1], addresses[2]);
    let mut mmu = Box::new(Mmu::new());
    let step = loop {
        let came = translator.run(&mut cpu, &mut mmu, ours, None, 100).step;
        if came != Step::Next {
            break came;
        }
    };
    assert!(matches!(step, Step::Hypercall(_)), "{step:?}");
    ([cpu.x[1], cpu.x[3], cpu.x[5]], translator.stats().misses - before)
}

fn paged_machine(pages: &[u64]) -> (Machine, Translator) {
    let ours = machine(&LOADS);
    small_pages(&ours.ram, pages);
    for (i, page) in pages.iter().enumerate() {
        ours.ram.write(*page, &(0x1000 * (i as u64 + 1) + 0x11).to_le_bytes()).unwrap();
    }
    let mut translator = Translator::new().unwrap();
    translator.map(BASE, Arc::new(RamRange::new(ours.ram.clone(), BASE, SIZE as usize).unwrap()));
    (ours, translator)
}

const VALUES: [u64; 3] = [0x1011, 0x2011, 0x3011];

#[test]
fn a_tlbi_of_one_address_keeps_the_tlb_entries_of_other_pages() {
    let (mut ours, mut translator) = paged_machine(&DATA);
    // Three pages: each misses once, and then none does.
    assert_eq!(load_all(&mut translator, &mut ours, DATA), (VALUES, 3), "{}", translator.report());
    assert_eq!(load_all(&mut translator, &mut ours, DATA), (VALUES, 0), "{}", translator.report());
    // The first page's, by any of the operations by address, and only it.
    for what in [Tlbi::Address { va: DATA[0] | 0x123, asid: 0 }, Tlbi::EveryAsid { va: DATA[0] }] {
        translator.flush_tlbi(&[what]);
        assert_eq!(load_all(&mut translator, &mut ours, DATA), (VALUES, 1), "{what:?}\n{}", translator.report());
    }
    // Two operations in one call, and an address that no page of the TLB has.
    translator.flush_tlbi(&[
        Tlbi::Address { va: DATA[1], asid: 0 },
        Tlbi::Address { va: DATA[2], asid: 0 },
        Tlbi::Address { va: BASE + 0x20_0000, asid: 0 },
    ]);
    assert_eq!(load_all(&mut translator, &mut ours, DATA), (VALUES, 2), "{}", translator.report());
    // The top byte of an address is not compared.
    translator.flush_tlbi(&[Tlbi::Address { va: DATA[2] | (0x5a << 56), asid: 0 }]);
    assert_eq!(load_all(&mut translator, &mut ours, DATA), (VALUES, 1), "{}", translator.report());
    // Everything else still empties it all.
    for what in [Tlbi::All, Tlbi::Asid(0)] {
        translator.flush_tlbi(&[what]);
        assert_eq!(load_all(&mut translator, &mut ours, DATA), (VALUES, 3), "{what:?}\n{}", translator.report());
    }
}

#[test]
fn a_tlbi_of_one_address_in_a_block_drops_every_entry_cut_from_the_block() {
    let (mut ours, mut translator) = paged_machine(&DATA[..2]);
    // The second 2 MiB is one block instead of a table of pages, with two pages to load in it.
    descriptor(BASE + 0x3008, (BASE + 0x20_0000) | (1 << 10) | (3 << 8) | 1, &ours.ram);
    let inside = [BASE + 0x30_1000, BASE + 0x30_2000];
    for (i, address) in inside.iter().enumerate() {
        ours.ram.write(*address, &(0x1000 * (i as u64 + 1) + 0x11).to_le_bytes()).unwrap();
    }
    let first = [DATA[0], inside[0], inside[1]];
    assert_eq!(load_all(&mut translator, &mut ours, first), ([0x1011, 0x1011, 0x2011], 3), "{}", translator.report());
    assert_eq!(load_all(&mut translator, &mut ours, first), ([0x1011, 0x1011, 0x2011], 0), "{}", translator.report());
    // An address of the block that no entry has: both entries of the block go, the first 2 MiB's stays.
    translator.flush_tlbi(&[Tlbi::Address { va: BASE + 0x3f_f000, asid: 0 }]);
    assert_eq!(load_all(&mut translator, &mut ours, first), ([0x1011, 0x1011, 0x2011], 2), "{}", translator.report());
    // And an address of a page's own: the block goes, whichever page it names.
    translator.flush_tlbi(&[Tlbi::Address { va: BASE + 0x30_1000, asid: 0 }]);
    assert_eq!(load_all(&mut translator, &mut ours, first), ([0x1011, 0x1011, 0x2011], 2), "{}", translator.report());
    // The next block's address drops none of them.
    translator.flush_tlbi(&[Tlbi::Address { va: BASE + 0x40_0000, asid: 0 }]);
    assert_eq!(load_all(&mut translator, &mut ours, first), ([0x1011, 0x1011, 0x2011], 0), "{}", translator.report());
}

#[test]
fn a_tlbi_after_a_change_above_the_leaf_shows_the_new_page() {
    // DATA[2] is in the second 2 MiB, whose level 3 table a level 2 entry names: the guest points
    // the entry at another table whose page for the address is another page, and a TLBI of the address.
    let (mut ours, mut translator) = paged_machine(&DATA);
    let other = BASE + 0x31_0000;
    ours.ram.write(other, &0x7777u64.to_le_bytes()).unwrap();
    descriptor(BASE + 0x6000 + ((DATA[2] - (BASE + 0x20_0000)) >> 12) * 8, other | (1 << 10) | (3 << 8) | 3, &ours.ram);
    assert_eq!(load_all(&mut translator, &mut ours, DATA), (VALUES, 3), "{}", translator.report());
    descriptor(BASE + 0x3008, (BASE + 0x6000) | 3, &ours.ram);
    translator.flush_tlbi(&[Tlbi::Address { va: DATA[2], asid: 0 }]);
    // The pages of the first table are still its own, and the dropped page is the new table's.
    assert_eq!(load_all(&mut translator, &mut ours, DATA), ([0x1011, 0x2011, 0x7777], 1), "{}", translator.report());
    // The page nothing dropped is the second table's page again, with nothing left of the first.
    assert_eq!(load_all(&mut translator, &mut ours, DATA), ([0x1011, 0x2011, 0x7777], 0), "{}", translator.report());
}

#[test]
fn a_tlbi_of_one_address_drops_the_lookups_of_its_page_and_keeps_the_rest() {
    tlbi_of_one_page(false);
}

#[test]
fn the_same_through_ttbr1_where_a_tlbi_names_no_bit_above_55() {
    tlbi_of_one_page(true);
}

#[test]
fn system_registers_in_the_area_and_dc_zva_agree() {
    let program = [
        0xd53b_d040, // mrs x0, tpidr_el0
        0xd518_d081, // msr tpidr_el1, x1
        0xd538_d082, // mrs x2, tpidr_el1
        0xd518_4103, // msr sp_el0, x3
        0xd538_4104, // mrs x4, sp_el0
        0xd53b_4225, // mrs x5, daif
        0xd503_4fdf, // msr daifset, #15
        0xd503_42ff, // msr daifclr, #2
        0xd51b_4226, // msr daif, x6
        0xd53b_4227, // mrs x7, daif
        0xd53b_4208, // mrs x8, nzcv
        0xd51b_4209, // msr nzcv, x9
        0xd538_424a, // mrs x10, currentel
        0xd50b_7434, // dc zva, x20
        0xd50b_7430, // dc zva, x16
        NOP,
        HVC,
    ];
    let mut translator = Translator::new().unwrap();
    let mut random = Random(4);
    for case in 0..200 {
        let mut cpu = cpu(&mut random);
        pointers(&mut cpu, &mut random);
        compare(&program, cpu, &mut translator, &format!("case {case}"));
    }
    let stats = translator.stats();
    assert!(stats.translated > 2000, "{stats:?}");
}

#[test]
fn a_fault_is_the_interpreters() {
    // ldr x1, [x2] of an address nothing maps, after a load that the TLB takes.
    let program = [0xf940_0281, 0xf940_0041, HVC];
    let mut translator = Translator::new().unwrap();
    let mut random = Random(5);
    let mut cpu = cpu(&mut random);
    pointers(&mut cpu, &mut random);
    cpu.x[2] = 0x1234_5000;
    compare(&program, cpu, &mut translator, "a fault");
}

#[test]
fn el0_that_the_caller_runs_is_not_translated() {
    let mut translator = Translator::new().unwrap();
    translator.leave_at_el0();
    let mut random = Random(8);
    let mut cpu = cpu(&mut random);
    cpu.pstate.el = 0;
    cpu.pstate.sp_sel = false;
    // Its page may be run from EL0.
    let mut ours = machine(&[NOP, NOP]);
    let block: u64 = BASE | (1 << 10) | (3 << 8) | (1 << 6) | 1;
    ours.ram.write(BASE + 8, &block.to_le_bytes()).unwrap();
    translator.map(BASE, Arc::new(RamRange::new(ours.ram.clone(), BASE, SIZE as usize).unwrap()));
    let ran = translator.run(&mut cpu, &mut Box::new(Mmu::new()), &mut ours, None, 100);
    assert_eq!((ran.instructions, translator.stats().translated), (1, 0), "{:?}", translator.stats());
}

/// Addresses that an empty TLB slot or jump cache entry could be taken for.
#[test]
fn an_address_nothing_has_matches_nothing() {
    let mut translator = Translator::new().unwrap();
    let mut random = Random(7);
    let addresses = [u64::MAX, !0x8_0000, !0x8_0000 | 0xfff, 0x8_0000, 0x7_ffff, 0xf_ffff, 0, 1, 4];
    for address in addresses {
        // add x0, x0, #1; ldr x1, [x2] and str x1, [x2]; br x2: each after a block has been
        // entered, so the fault or the branch comes from translated code.
        for last in [0xf940_0041, 0xb940_0041, 0x7940_0041, 0x3940_0041, 0xf900_0041, 0xd61f_0040] {
            let mut cpu = cpu(&mut random);
            cpu.x[2] = address;
            compare(&[0x9100_0400, last, HVC], cpu, &mut translator, &format!("{address:#x} {last:#x}"));
        }
    }
}

/// A random floating point or Advanced SIMD instruction on registers alone that the generator
/// takes.
fn vector_operation(random: &mut Random) -> u32 {
    loop {
        // Bits 27:25 are 111.
        let mut word = random.next() as u32 | 0x0e00_0000;
        let Some(insn) = decode(word) else { continue };
        match insn.args {
            // Moves to and from general registers: with a home, without one, and ZR.
            Args::FpInt { .. } | Args::Lane { .. } => {
                let at = if random.below(2) == 0 { 0 } else { 5 };
                let register = [0, 12, 13, 16, 18, 31][random.below(6) as usize];
                word = (word & !(31 << at)) | (register << at);
                // A general destination mustn't be one the memory accesses count on.
                let again = decode(word);
                if !matches!(again.map(|i| i.args), Some(Args::FpInt { .. } | Args::Lane { .. })) {
                    continue;
                }
            }
            Args::Fp { .. }
            | Args::FpCompare { .. }
            | Args::FpCondCompare { .. }
            | Args::FpSelect { .. }
            | Args::FpConvert { .. }
            | Args::FpImm { .. }
            | Args::Vec { .. }
            | Args::VecImm { .. }
            | Args::VecElem { .. } => {}
            _ => continue,
        }
        if taken(word) {
            return word;
        }
    }
}

/// A random load or store of V registers, structures among them.
fn vector_access(random: &mut Random) -> u32 {
    loop {
        // Bits 27 and 26 are set and 25 clear.
        let mut word = (random.next() as u32 | 0x0c00_0000) & !0x0200_0000;
        word = (word & !(31 << 5)) | (BASES[random.below(5) as usize] << 5);
        let Some(insn) = decode(word) else { continue };
        match insn.args {
            Args::Mem { vector: true, addr, .. } => match addr {
                emu_a64dec::Addr::Index { .. } => word = (word & !(31 << 16)) | (INDEXES[random.below(2) as usize] << 16),
                emu_a64dec::Addr::Literal { .. } => continue,
                _ => {}
            },
            Args::Pair { vector: true, .. } => {}
            Args::Structure { addr, .. } => {
                if matches!(addr, emu_a64dec::Addr::PostReg { .. }) {
                    word = (word & !(31 << 16)) | (INDEXES[random.below(2) as usize] << 16);
                }
            }
            _ => continue,
        }
        if taken(word) {
            return word;
        }
    }
}

/// `FPCR` and `FPSR` read and written, from registers with a home, without one, and ZR.
fn status_access(random: &mut Random) -> u32 {
    let register = [1, 2, 13, 17, 31][random.below(5) as usize];
    // `mrs` and `msr` of `fpcr`, then of `fpsr`.
    [0xd53b_4400, 0xd51b_4400, 0xd53b_4420, 0xd51b_4420][random.below(4) as usize] | register
}

/// Instructions of every kind that meets floating point: operations, moves, loads, stores, the
/// two status registers, integer code around them, and now and then one the interpreter runs.
fn fp_program(random: &mut Random) -> Vec<u32> {
    let mut program: Vec<u32> = (0..28)
        .map(|_| match random.below(16) {
            0..=6 => vector_operation(random),
            7..=10 => vector_access(random),
            11 => status_access(random),
            // `fjcvtzs w1, d2`, the interpreter's: it sees what translated code left.
            12 if random.below(4) == 0 => 0x1e7e_0041,
            _ => data_processing(random),
        })
        .collect();
    program.push(HVC);
    program
}

#[test]
fn floating_point_and_simd_are_what_the_interpreter_does() {
    let mut translator = Translator::new().unwrap();
    let mut random = Random(0x6230);
    for case in 0..3000 {
        let program = fp_program(&mut random);
        let mut cpu = cpu(&mut random);
        pointers(&mut cpu, &mut random);
        compare(&program, cpu, &mut translator, &format!("case {case}"));
    }
    let stats = translator.stats();
    // Loads and stores miss the TLB once for each page of each program.
    assert!(stats.translated > 4 * stats.interpreted && stats.translated > 30_000, "{stats:?} {}", translator.report());
}

#[test]
fn a_trap_of_floating_point_is_taken_where_cpacr_says() {
    let mut translator = Translator::new().unwrap();
    let mut random = Random(0x9);
    for case in 0..600 {
        let mut program = vec![0x9100_0400];
        program.push(match case % 3 {
            0 => vector_operation(&mut random),
            1 => vector_access(&mut random),
            _ => status_access(&mut random),
        });
        program.push(HVC);
        let mut cpu = cpu(&mut random);
        pointers(&mut cpu, &mut random);
        cpu.sys.cpacr = (case / 3 % 4) << 20;
        compare(&program, cpu, &mut translator, &format!("case {case}"));
    }
}

#[test]
fn a_change_of_cpacr_is_seen_by_code_already_linked() {
    // Each round runs `fmov d0, x0`, then sets FPEN from x1 or x2, so its second round traps.
    let program = [
        0x9e67_0000, // at: fmov d0, x0
        0xd518_1041, // msr cpacr_el1, x1
        0xaa02_03e1, // mov x1, x2
        0x17ff_fffd, // b at
    ];
    let mut translator = Translator::new().unwrap();
    let mut random = Random(0xa);
    let mut cpu = cpu(&mut random);
    cpu.x[1] = 3 << 20;
    cpu.x[2] = 0;
    compare(&program, cpu, &mut translator, "cpacr");
}

/// The registers are handed over at every way out: to the interpreter, to the run loop and back.
#[test]
fn a_budget_keeps_the_vector_registers_exact() {
    let mut translator = Translator::new().unwrap();
    let mut random = Random(0xb);
    for case in 0..50 {
        let program = fp_program(&mut random);
        let mut cpu = cpu(&mut random);
        pointers(&mut cpu, &mut random);
        let mut theirs = machine(&program);
        let mut ours = machine(&program);
        translator.ram.clear();
        translator.code_changed(None);
        translator.map(BASE, Arc::new(RamRange::new(ours.ram.clone(), BASE, SIZE as usize).unwrap()));
        let (mut their_cpu, mut mmu, mut their_mmu) = (cpu.clone(), Box::new(Mmu::new()), Box::new(Mmu::new()));
        // Twice over, so that the second time the TLB has the pages.
        for round in 0..2 {
            let mut at = cpu.clone();
            let mut their_at = their_cpu.clone();
            loop {
                let ran = translator.run(&mut at, &mut mmu, &mut ours, None, 1 + random.below(9));
                let mut came = Step::Next;
                for _ in 0..ran.instructions {
                    came = step(&mut their_at, &mut their_mmu, &mut theirs);
                }
                assert_eq!(ran.step, came, "case {case} round {round}");
                (at.monitor, their_at.monitor) = (None, None);
                assert_eq!(at, their_at, "case {case} round {round}");
                if came != Step::Next {
                    break;
                }
            }
            (cpu.pc, their_cpu.pc) = (CODE, CODE);
        }
    }
}

/// Rust's own floating point must find its rounding and flush modes as it left them.
#[test]
fn the_hosts_fpcr_comes_back() {
    let fpcr = || {
        let value: u64;
        // SAFETY: reads this thread's floating point control register.
        unsafe { core::arch::asm!("mrs {}, fpcr", out(reg) value, options(nomem, nostack)) };
        value
    };
    let before = fpcr();
    let mut translator = Translator::new().unwrap();
    let mut random = Random(0xc);
    for case in 0..100 {
        let program = [status_access(&mut random), vector_operation(&mut random), HVC];
        let mut cpu = cpu(&mut random);
        cpu.fp.fpcr = area::FPCR_WRITABLE;
        compare(&program, cpu, &mut translator, &format!("case {case}"));
        assert_eq!(fpcr(), before, "case {case}");
    }
}

const SMALL: cache::Geometry = cache::Geometry { region: 1 << 9, chunk: 1 << 8, least: 1 << 7 };

fn key(pc: u64) -> Key {
    Key { pc, page: pc & !0xfff, mode: Mode { view: 0, memory: true, check_sp: false, host: Features::NONE } }
}

/// What the index has for the key at `pc`, when it is not stale.
fn hit(cache: &Cache, pc: u64) -> Option<Option<Found>> {
    match cache.lookup(&key(pc)) {
        Lookup::Miss => None,
        Lookup::Hit(found) => Some(found),
        Lookup::Stale(_) => panic!("stale"),
    }
}

/// Puts a block of `len` words in the next room of `chunk`, and the index.
fn add(cache: &Cache, chunk: &mut Chunk, pc: u64, len: usize) -> Found {
    let at = chunk.next;
    assert!(at + len <= chunk.end);
    // SAFETY: the chunk is this test's.
    unsafe { cache.code.put(at, &vec![emu_a64gen::asm::b(1); len]) };
    chunk.next += len;
    match cache.publish(key(pc), Some(at), cache.drops(), cache.all(), Some(0)) {
        Ok(Published::Added(Some(found))) => found,
        _ => panic!("not added"),
    }
}

/// Fills chunks and regions until `wanted` evictions have started: the keys added, in order.
fn fill_until(cache: &Cache, wanted: u64) -> Vec<(u64, Found)> {
    let mut made = Vec::new();
    let mut chunk = cache.chunk().unwrap();
    for pc in (0x10_0000u64..).step_by(0x40) {
        if chunk.end - chunk.next < 64 {
            chunk = match cache.chunk() {
                Some(chunk) => chunk,
                None => break,
            };
        }
        made.push((pc, add(cache, &mut chunk, pc, 16)));
        if cache.evictions() >= wanted {
            break;
        }
    }
    made
}

#[test]
fn the_oldest_region_is_evicted_whole_and_written_again_only_when_no_one_holds_it() {
    let cache = Cache::of(4, SMALL).unwrap();
    let cpu = cache.register();
    let made = fill_until(&cache, 1);
    assert_eq!(cache.evictions(), 1);
    // The first region's blocks are gone, the later ones are not.
    let region = |f: &Found| f.at / SMALL.region;
    for (pc, found) in &made {
        let known = hit(&cache, *pc);
        assert_eq!(known.is_none(), region(found) == 0, "{pc:#x} in region {}", region(found));
    }
    // A vCPU that holds the cache at the count before keeps the region from being written.
    let held = cache.pin(&cpu) - 1;
    cpu.pinned.store(held, std::sync::atomic::Ordering::SeqCst);
    let mut chunk = None;
    for _ in 0..1000 {
        chunk = cache.chunk();
        if chunk.is_none() {
            break;
        }
    }
    assert!(chunk.is_none(), "a chunk was handed out while a vCPU still held the cache at the count before");
    cache.unpin(&cpu);
    let chunk = cache.chunk().expect("nobody holds the region now");
    assert!(chunk.next >= cache.geometry.region * 2 || chunk.next < cache.geometry.region, "{}", chunk.next);
}

#[test]
fn a_link_into_a_region_is_put_back_when_it_is_evicted() {
    let cache = Cache::of(4, SMALL).unwrap();
    let mut chunk = cache.chunk().unwrap();
    let target = add(&cache, &mut chunk, 0x1000, 16);
    // The site is in the last region, as a block there would be: a branch to 4 words on.
    let site = cache.geometry.region * 4 - 8;
    let original = emu_a64gen::asm::b(4);
    // SAFETY: the words are this test's.
    unsafe { cache.code.put(site, &[original]) };
    assert_eq!(cache.link(site, &key(0x1000), target), Linked::Made);
    assert_eq!(cache.code.word(site), emu_a64gen::asm::b(target.at as i32 - site as i32));
    // Again: the branch is linked already.
    assert_eq!(cache.link(site, &key(0x1000), target), Linked::Not);
    fill_until(&cache, 1);
    assert_eq!(cache.code.word(site), original);
    assert!(hit(&cache, 0x1000).is_none());
}

#[test]
fn a_link_waits_for_a_vcpu_that_has_not_synchronized_for_the_block() {
    let cache = Cache::of(4, SMALL).unwrap();
    let cpu = cache.register();
    // With a second, they share the cache: what a vCPU alone needn't do is done.
    let _other = cache.register();
    let mut chunk = cache.chunk().unwrap();
    let target = add(&cache, &mut chunk, 0x1000, 16);
    let site = chunk.next;
    // SAFETY: the word is this test's.
    unsafe { cache.code.put(site, &[emu_a64gen::asm::b(4)]) };
    // In translated code since before the block.
    cpu.running.store(target.seq - 1, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(cache.link(site, &key(0x1000), target), Linked::Later);
    let mut synced = 0;
    cache.enter(&cpu, &mut synced);
    assert_eq!(synced, target.seq);
    assert_eq!(cache.link(site, &key(0x1000), target), Linked::Made);
    cache.leave(&cpu);
}

#[test]
fn after_ic_iallu_a_block_is_found_again_if_its_page_is_as_it_was_and_gone_if_not() {
    let cache = Cache::of(4, SMALL).unwrap();
    let chunk = cache.chunk().unwrap();
    let hash = |n: u8| cache::hash_page(&[n; 4096]);
    let at = chunk.next;
    // SAFETY: the words are this test's.
    unsafe { cache.code.put(at, &[emu_a64gen::asm::b(1); 8]) };
    assert!(matches!(cache.publish(key(0x1000), Some(at), cache.drops(), cache.all(), Some(hash(1))), Ok(Published::Added(Some(_)))));
    let kept = cache.drops();
    assert!(matches!(cache.lookup(&key(0x1000)), Lookup::Hit(Some(_))));
    cache.drop_all();
    assert_ne!(cache.drops(), kept);
    let Lookup::Stale(all) = cache.lookup(&key(0x1000)) else { panic!("not stale") };
    // Its page is as it was: good, and not stale again until the next.
    assert!(matches!(cache.verify(&key(0x1000), hash(1), all, cache.drops()), Verified::Yes(Some(_))));
    assert!(matches!(cache.lookup(&key(0x1000)), Lookup::Hit(Some(_))));
    cache.drop_all();
    let Lookup::Stale(all) = cache.lookup(&key(0x1000)) else { panic!("not stale") };
    assert!(matches!(cache.verify(&key(0x1000), hash(2), all, cache.drops()), Verified::Changed));
    assert!(matches!(cache.lookup(&key(0x1000)), Lookup::Miss));
}

#[test]
fn a_block_of_another_content_of_the_page_drops_the_blocks_made_from_the_old() {
    let cache = Cache::of(4, SMALL).unwrap();
    let mut chunk = cache.chunk().unwrap();
    let mut add = |pc: u64, hash: u128| {
        let at = chunk.next;
        // SAFETY: the words are this test's.
        unsafe { cache.code.put(at, &[emu_a64gen::asm::b(1); 8]) };
        chunk.next += 8;
        cache.publish(key(pc), Some(at), cache.drops(), cache.all(), Some(hash))
    };
    assert!(matches!(add(0x10_0000, 1), Ok(Published::Added(Some(_)))));
    assert!(matches!(add(0x10_0040, 1), Ok(Published::Added(Some(_)))));
    // The page holds something else now, and one block is made from it: the others were not.
    assert!(matches!(add(0x10_0080, 2), Ok(Published::Added(Some(_)))));
    assert!(hit(&cache, 0x10_0000).is_none() && hit(&cache, 0x10_0040).is_none());
    assert!(hit(&cache, 0x10_0080).is_some());
    // And a block made again from the first content, the same way.
    assert!(matches!(add(0x10_0000, 1), Ok(Published::Added(Some(_)))));
    assert!(hit(&cache, 0x10_0080).is_none());
}

#[test]
fn a_page_is_read_whole_and_hashed_when_it_has_no_blocks_or_ic_has_run_since() {
    let cache = Cache::of(4, SMALL).unwrap();
    let mut chunk = cache.chunk().unwrap();
    let mut add = |pc: u64, hash: Option<u128>| {
        let at = chunk.next;
        // SAFETY: the words are this test's.
        unsafe { cache.code.put(at, &[emu_a64gen::asm::b(1); 8]) };
        chunk.next += 8;
        cache.publish(key(pc), Some(at), cache.drops(), cache.all(), hash)
    };
    let page = 0x10_0000;
    assert!(cache.page_needs_hash(page));
    assert!(matches!(add(page, None), Err(Refused::NeedsHash)));
    assert!(matches!(add(page, Some(5)), Ok(Published::Added(_))));
    // Known to be of what it holds: the block's bytes are enough.
    assert!(!cache.page_needs_hash(page));
    assert!(matches!(add(page + 0x40, None), Ok(Published::Added(_))));
    // After `IC` for it, or for everything, the whole page is read again, and a block is not added without.
    for ic in [
        |c: &Cache| {
            c.drop_page(0x10_0000);
        },
        |c: &Cache| c.drop_all(),
    ] {
        ic(&cache);
        assert!(cache.page_needs_hash(page));
        assert!(matches!(add(page + 0x80, None), Err(Refused::NeedsHash)));
        // As it was: the blocks are known again. (A new key each time.)
        assert!(matches!(add(page + 0x80 + 0x40 * cache.all(), Some(5)), Ok(Published::Added(_))));
        assert!(!cache.page_needs_hash(page));
    }
}

#[test]
fn what_a_region_lists_is_bounded_and_a_full_index_is_emptied() {
    let cache = Cache::with_table(4, SMALL, 10).unwrap();
    // One key whose page changes back and forth: its entry is added and dropped again and again, and uses no code.
    for n in 0..100_000u128 {
        assert!(matches!(cache.publish(key(0x10_0000), None, cache.drops(), cache.all(), Some(n % 2)), Ok(Published::Added(None))));
    }
    assert!(cache.listed() <= 2 * 4096 + 1, "{}", cache.listed());
    // More distinct keys than the index has slots: it never refuses for good.
    let mut added = 0;
    for n in 0..5_000u64 {
        if let Ok(Published::Added(_)) = cache.publish(key(0x20_0000 + 4 * n), None, cache.drops(), cache.all(), Some(7)) {
            added += 1;
        }
    }
    assert!(added > 3_000, "{added}");
}

#[test]
fn old_code_does_not_run_when_the_page_goes_from_one_content_to_another_and_back() {
    // `x: mov x0, #1; hvc` at the page's start and `y: mov x1, #n; hvc` at 0x100, in the same page.
    let mut ours = machine(&[0xd280_0020, HVC]);
    let page = CODE & !0xfff;
    let set = |ram: &GuestRam, n: u32| {
        for (i, word) in [0xd280_0001 | n << 5, HVC].into_iter().enumerate() {
            ram.write(page + 0x100 + 4 * i as u64, &u32::to_le_bytes(word)).unwrap();
        }
    };
    set(&ours.ram, 10);
    let ram = ours.ram.clone();
    let mut translator = Translator::new().unwrap();
    translator.map(BASE, Arc::new(RamRange::new(ours.ram.clone(), BASE, SIZE as usize).unwrap()));
    let mut mmu = Box::new(Mmu::new());
    let mut run = |translator: &mut Translator, at: u64| {
        let mut cpu = cpu(&mut Random(12));
        cpu.pc = at;
        while translator.run(&mut cpu, &mut mmu, &mut ours, None, 100).step == Step::Next {}
        (cpu.x[0], cpu.x[1])
    };
    assert_eq!(run(&mut translator, page + 0x100).1, 10);
    assert_eq!(run(&mut translator, CODE).0, 1);
    // Another content, run: the guest has run `IC` for the page.
    set(&ram, 20);
    translator.code_changed(Some(page));
    assert_eq!(run(&mut translator, page + 0x100).1, 20);
    // And the first again, as kernel code patched on and off is.
    set(&ram, 10);
    translator.code_changed(Some(page));
    assert_eq!(run(&mut translator, page + 0x100).1, 10);
}

#[test]
fn a_block_made_from_bytes_read_before_a_drop_is_not_added() {
    let cache = Cache::of(4, SMALL).unwrap();
    let mut chunk = cache.chunk().unwrap();
    let before = cache.drops();
    assert!(!cache.drop_page(0x1000));
    assert!(matches!(cache.publish(key(0x1000), Some(chunk.next), before, cache.all(), Some(0)), Err(Refused::Dropped)));
    let found = add(&cache, &mut chunk, 0x1000, 16);
    assert_eq!(hit(&cache, 0x1000), Some(Some(found)));
    assert!(cache.drop_page(0x1000));
    // The page is asked about again, and a hash that is not the one it had drops its blocks.
    let Lookup::Stale(all) = cache.lookup(&key(0x1000)) else { panic!("not stale") };
    assert!(matches!(cache.verify(&key(0x1000), 7, all, cache.drops() - 1), Verified::Again));
    assert!(matches!(cache.verify(&key(0x1000), 7, all, cache.drops()), Verified::Changed));
    assert_eq!(hit(&cache, 0x1000), None);
}

/// `x0` counts up to `rounds * adds`: a straight line of `adds` instructions, repeated.
fn long_program(rounds: u16, adds: usize) -> Vec<u32> {
    let mut program = vec![0xd280_0000, 0xd280_0001 | (u32::from(rounds) << 5)];
    program.extend(std::iter::repeat_n(0x9100_0400, adds));
    program.push(0xd100_0421); // sub x1, x1, #1
    let back = -(adds as i32 + 1);
    program.push(0xb500_0001 | (((back as u32) & 0x7_ffff) << 5)); // cbnz x1, top
    program.push(HVC);
    program
}

fn run_to_hvc(translator: &mut Translator, ours: &mut Machine, seed: u64) -> u64 {
    let mut cpu = cpu(&mut Random(seed));
    let mut mmu = Box::new(Mmu::new());
    let step = loop {
        let came = translator.run(&mut cpu, &mut mmu, ours, None, 10_000).step;
        if came != Step::Next {
            break came;
        }
    };
    assert!(matches!(step, Step::Hypercall(_)), "{step:?}");
    cpu.x[0]
}

#[test]
fn a_cache_too_small_for_the_program_evicts_and_the_program_still_runs_right() {
    let (rounds, adds) = (3, 2_000);
    let mut ours = machine(&long_program(rounds, adds));
    let mut translator = Translator::over(Cache::of(4, SMALL).unwrap()).unwrap();
    translator.map(BASE, Arc::new(RamRange::new(ours.ram.clone(), BASE, SIZE as usize).unwrap()));
    assert_eq!(run_to_hvc(&mut translator, &mut ours, 9), u64::from(rounds) * adds as u64);
    assert!(translator.stats().flushes > 0, "{} {:?}", translator.report(), translator.stats());
}

#[test]
fn vcpus_sharing_a_cache_make_a_block_once_and_run_it_right_while_regions_are_evicted() {
    let (rounds, adds) = (6, 2_000);
    let ours = machine(&long_program(rounds, adds));
    let first = Translator::over(Cache::of(4, SMALL).unwrap()).unwrap();
    let mut translators = vec![first];
    for _ in 0..2 {
        translators.push(translators[0].sibling().unwrap());
    }
    let done: Vec<(u64, Stats)> = std::thread::scope(|scope| {
        let threads: Vec<_> = translators
            .into_iter()
            .enumerate()
            .map(|(i, mut translator)| {
                let ram = ours.ram.clone();
                scope.spawn(move || {
                    translator.map(BASE, Arc::new(RamRange::new(ram.clone(), BASE, SIZE as usize).unwrap()));
                    let mut machine = Machine { ram };
                    (run_to_hvc(&mut translator, &mut machine, 10 + i as u64), translator.stats())
                })
            })
            .collect();
        threads.into_iter().map(|t| t.join().unwrap()).collect()
    });
    for (x0, stats) in &done {
        assert_eq!(*x0, u64::from(rounds) * adds as u64, "{stats:?}");
    }
    assert!(done[0].1.flushes > 0, "{:?}", done[0].1);
}

#[test]
fn a_sibling_runs_what_another_vcpu_made_and_hears_of_code_that_changed() {
    let mut ours = machine(&[0xd280_0020, HVC]);
    let mut a = Translator::new().unwrap();
    let mut b = a.sibling().unwrap();
    for translator in [&mut a, &mut b] {
        translator.map(BASE, Arc::new(RamRange::new(ours.ram.clone(), BASE, SIZE as usize).unwrap()));
    }
    assert_eq!(run_to_hvc(&mut a, &mut ours, 1), 1);
    assert_eq!(run_to_hvc(&mut b, &mut ours, 2), 1);
    assert_eq!((a.stats().blocks, b.stats().blocks), (1, 0), "{}", b.report());
    // New code, and `IC` by a, heard by both.
    ours.ram.write(CODE, &0xd280_0040u32.to_le_bytes()).unwrap();
    a.code_changed(Some(CODE));
    b.code_changed(Some(CODE));
    assert_eq!(run_to_hvc(&mut b, &mut ours, 3), 2);
    assert_eq!(run_to_hvc(&mut a, &mut ours, 4), 2);
    assert_eq!((a.stats().blocks, b.stats().blocks), (1, 1));
}

/// Not a check: how fast each runs the loop. `cargo test --release -p simee-emu-a64run -- --ignored --nocapture speed`
#[test]
#[ignore = "a measurement"]
fn speed_of_a_loop() {
    let program = loop_program(60_000);
    let mut random = Random(6);
    let mut start = cpu(&mut random);
    pointers(&mut start, &mut random);
    for round in 0..3 {
        for translate in [false, true] {
            let mut translator = Translator::new().unwrap();
            let mut machine = machine(&program);
            translator.map(BASE, Arc::new(RamRange::new(machine.ram.clone(), BASE, SIZE as usize).unwrap()));
            let mut mmu = Box::new(Mmu::new());
            let mut instructions = 0u64;
            let from = std::time::Instant::now();
            for _ in 0..if translate { 500 } else { 10 } {
                let mut cpu = start.clone();
                loop {
                    let came = if translate {
                        let ran = translator.run(&mut cpu, &mut mmu, &mut machine, None, 100_000);
                        instructions += ran.instructions;
                        ran.step
                    } else {
                        instructions += 1;
                        step(&mut cpu, &mut mmu, &mut machine)
                    };
                    if came != Step::Next {
                        break;
                    }
                }
            }
            let seconds = from.elapsed().as_secs_f64();
            let name = if translate { "translated" } else { "interpreted" };
            println!("round {round}: {name}: {:.1} million instructions a second", instructions as f64 / seconds / 1e6);
        }
    }
}
