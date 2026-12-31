//! Translated code against the interpreter: the same program from the same state, on two copies
//! of the same memory, compared register by register and byte by byte.

#![allow(clippy::unwrap_used)]

use std::sync::Arc;

use emu_a64cpu::{CpuState, sctlr};
use emu_a64dec::{Args, decode};
use emu_a64interp::{Env, Mmu, Step, step};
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
    cpu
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
    let mode = Mode { view: 1, memory: true, check_sp: true, lse: has_lse(), crc32: has_crc32() };
    emu_a64gen::block(CODE, &[word], mode, 4096, 80).is_some()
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
