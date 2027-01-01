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
    machine_for(program, false)
}

/// The same, with the RAM EL0's as well when `user`: read only, since EL1 doesn't run what EL0
/// can write.
fn machine_for(program: &[u32], user: bool) -> Machine {
    machine_as(program, user, false)
}

/// The same, with the data EL0's to write as well when `writable`: the first 2 MiB, which hold
/// the code, stay read only, since EL1 never runs what EL0 can write.
fn machine_as(program: &[u32], user: bool, writable: bool) -> Machine {
    let ram = Arc::new(GuestRam::new(BASE, SIZE).unwrap());
    // TTBR0 names a level 1 table (39-bit addresses) with one 1 GiB block over the RAM: Normal
    // memory, inner shareable, accessed, for EL1.
    let block = |address: u64, ap: u64| address | (1 << 10) | (3 << 8) | 1 | ((u64::from(user) * ap) << 6);
    if user && writable {
        let put = |at: u64, entry: u64| ram.write(at, &entry.to_le_bytes()).unwrap();
        put(BASE + 8, (BASE + 0x1000) | 3);
        put(BASE + 0x1000, block(BASE, 3));
        put(BASE + 0x1008, block(BASE + (2 << 20), 1));
    } else {
        ram.write(BASE + 8, &block(BASE, 3).to_le_bytes()).unwrap();
    }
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
fn compare(program: &[u32], cpu: CpuState, translator: &mut Translator, what: &str) {
    compare_in(program, cpu, translator, what, false);
}

fn compare_in(program: &[u32], cpu: CpuState, translator: &mut Translator, what: &str, user: bool) {
    compare_as(program, cpu, translator, what, user, false);
}

fn compare_as(program: &[u32], mut cpu: CpuState, translator: &mut Translator, what: &str, user: bool, writable: bool) {
    let mut theirs = machine_as(program, user, writable);
    let mut ours = machine_as(program, user, writable);
    let mut their_cpu = cpu.clone();
    let mut mmu = Box::new(Mmu::new());
    let mut steps = 0u64;
    let their_step = loop {
        let came = step(&mut their_cpu, &mut mmu, &mut theirs);
        steps += 1;
        // A program at EL0 goes on through the exceptions it takes.
        if !(came == Step::Next || user && matches!(came, Step::Exception(_))) || steps == 100_000 {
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
        if !(came.step == Step::Next || user && matches!(came.step, Step::Exception(_))) || ran == 100_000 {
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
    let mode = Mode { view: 1, memory: true, check_sp: true, host: host_features(), el0_zva: false, el0_cache: false };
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

/// A caller that lets a run pass its budget gets no trip through the interpreter for what is
/// left of it, and is told how many instructions ran.
#[test]
fn a_budget_may_be_passed_by_a_block_when_asked() {
    let mut translator = Translator::new().unwrap();
    translator.run_past_budget();
    let mut random = Random(3);
    let mut cpu = cpu(&mut random);
    pointers(&mut cpu, &mut random);
    let program = loop_program(10_000);
    let mut theirs = machine(&program);
    let mut ours = machine(&program);
    translator.map(BASE, Arc::new(RamRange::new(ours.ram.clone(), BASE, SIZE as usize).unwrap()));
    let (mut their_cpu, mut mmu, mut their_mmu) = (cpu.clone(), Box::new(Mmu::new()), Box::new(Mmu::new()));
    for budget in [1, 2, 3, 10, 31, 32, 33, 100, 1000] {
        let ran = translator.run(&mut cpu, &mut mmu, &mut ours, None, budget);
        assert!(ran.instructions >= budget && ran.instructions < budget + 32, "{budget}: {ran:?}");
        for _ in 0..ran.instructions {
            assert_eq!(step(&mut their_cpu, &mut their_mmu, &mut theirs), Step::Next);
        }
        assert_eq!(cpu, their_cpu, "after a budget of {budget}, {} instructions", ran.instructions);
    }
    assert!(translator.stats().interpreted < 20, "{:?}", translator.stats());
}

/// One load from each of 700 pages, more than the TLB holds: every load misses once, and the
/// interpreter runs none of them.
#[test]
fn a_miss_is_filled_and_run_again_without_the_interpreter() {
    let program = vec![
        0xd280_0001 | (700 << 5), // mov x1, #700
        0xd2a8_0203,              // mov x3, #0x4010, lsl #16
        0xf940_0062,              // loop: ldr x2, [x3]
        0x8b02_0000,              // add x0, x0, x2
        0x9140_0463,              // add x3, x3, #1, lsl #12
        0xd100_0421,              // sub x1, x1, #1
        0xb5ff_ff81,              // cbnz x1, loop
        HVC,
    ];
    let mut translator = Translator::new().unwrap();
    let mut random = Random(7);
    let cpu = cpu(&mut random);
    compare(&program, cpu, &mut translator, "the misses");
    let stats = translator.stats();
    assert!(stats.misses >= 700 && stats.interpreted < 20, "{stats:?}");
}

/// A forward branch of a kind the blocks go on past, over `skip` words, that `random` makes.
fn forward_branch(random: &mut Random, skip: u32) -> u32 {
    let (imm, rt) = (skip + 1, random.below(31) as u32);
    let nonzero = random.below(2) as u32;
    match random.below(3) {
        0 => 0x5400_0000 | (imm << 5) | random.below(15) as u32,
        1 => ((random.below(2) as u32) << 31) | 0x3400_0000 | (nonzero << 24) | (imm << 5) | rt,
        _ => {
            let bit = random.below(64) as u32;
            ((bit >> 5) << 31) | 0x3600_0000 | (nonzero << 24) | ((bit & 31) << 19) | (imm << 5) | rt
        }
    }
}

/// Blocks that go on past a branch forward leave by it with the registers, the flags and the
/// count of instructions the interpreter has, taken or not.
#[test]
fn forward_branches_are_what_the_interpreter_does() {
    let mut translator = Translator::new().unwrap();
    let mut random = Random(0xb7);
    for case in 0..3000 {
        let mut program = Vec::new();
        while program.len() < 24 {
            if random.below(3) == 0 {
                let skip = random.below(5) as u32 + 1;
                program.push(forward_branch(&mut random, skip));
                program.extend((0..skip).map(|_| data_processing(&mut random)));
            } else {
                program.push(data_processing(&mut random));
            }
        }
        program.push(HVC);
        let cpu = cpu(&mut random);
        compare(&program, cpu, &mut translator, &format!("case {case}"));
    }
    assert!(translator.stats().translated > 10_000 && translator.stats().interpreted < 4000, "{:?}", translator.stats());
}

/// Cache maintenance by address and `DC ZVA` fault where the interpreter's do and change what
/// its do, in the level the test runs at and with the bits of `SCTLR_EL1` that allow them at EL0.
#[test]
fn cache_maintenance_is_what_the_interpreter_does() {
    // dc cvau, cvac, civac and zva, each of x20 and x21.
    let dc = [0xd50b_7b34, 0xd50b_7b35, 0xd50b_7a34, 0xd50b_7a35, 0xd50b_7e34, 0xd50b_7e35, 0xd50b_7434, 0xd50b_7435];
    let mut translator = Translator::new().unwrap();
    let mut random = Random(0xdc);
    for case in 0..1500 {
        let mut program: Vec<u32> = (0..12)
            .map(|_| if random.below(3) == 0 { data_processing(&mut random) } else { dc[random.below(dc.len() as u64) as usize] })
            .collect();
        program.push(HVC);
        let mut cpu = cpu(&mut random);
        for r in [20, 21] {
            cpu.x[r] = if random.below(8) == 0 { random.value() } else { MIDDLE + random.below(0x8000) };
        }
        compare(&program, cpu, &mut translator, &format!("case {case}"));
    }
    let stats = translator.stats();
    assert!(stats.translated > 5000 && stats.interpreted < 4000, "{stats:?}");
}

/// The same at EL0, where `SCTLR_EL1.UCI` and `DZE` decide whether they trap, and on a page EL0
/// may write as well as one it may only read.
#[test]
fn cache_maintenance_at_el0_is_what_the_interpreter_does() {
    const VECTORS: u64 = CODE + 0x1000;
    let dc = [0xd50b_7b34, 0xd50b_7b35, 0xd50b_7a34, 0xd50b_7a35, 0xd50b_7e34, 0xd50b_7e35, 0xd50b_7434, 0xd50b_7435];
    let mut translator = Translator::new().unwrap();
    let mut random = Random(0xdc0);
    let mut allowed = [0u32; 2];
    for case in 0..1500 {
        let mut program: Vec<u32> = (0..12)
            .map(|_| if random.below(3) == 0 { data_processing(&mut random) } else { dc[random.below(dc.len() as u64) as usize] })
            .collect();
        // Whatever EL0 does that the kernel takes ends at an HVC there.
        program.resize(0x1500 / 4, 0);
        program[0x1400 / 4] = HVC;
        let mut cpu = cpu(&mut random);
        cpu.sys.vbar = VECTORS;
        cpu.pstate.el = 0;
        cpu.pstate.sp_sel = false;
        let bits = [sctlr::UCI, sctlr::DZE].map(|bit| if random.below(2) == 0 { bit } else { 0 });
        cpu.sys.sctlr = cpu.sys.sctlr & !(sctlr::UCI | sctlr::DZE) | bits[0] | bits[1];
        for r in [20, 21] {
            cpu.x[r] = if random.below(8) == 0 { random.value() } else { MIDDLE + random.below(0x8000) };
        }
        allowed[usize::from(bits[0] != 0)] += 1;
        allowed[usize::from(bits[1] != 0)] += 1;
        compare_as(&program, cpu, &mut translator, &format!("case {case}"), true, case % 2 == 0);
    }
    assert!(allowed.iter().all(|&n| n > 500), "{allowed:?}");
    let stats = translator.stats();
    assert!(stats.translated > 3000, "{stats:?}");
}

/// What `SVC` and `ERET` do with the flags, the mask, the stacks and the syndrome registers, at
/// the levels the runtime takes them at, with `SPAN` and the PAN bit both ways.
#[test]
fn svc_and_eret_are_what_the_interpreter_does() {
    const VECTORS: u64 = CODE + 0x1000;
    let mut program = vec![0; 0x1500 / 4];
    program[0] = 0xd69f_03e0; // eret, to EL0 at CODE + 0x100
    let user = [
        0x9100_0400, // add x0, x0, #1
        0xd400_00e1, // svc #7
        0x9100_0442, // add x2, x2, #1
        0xd400_0121, // svc #9
        0x9100_0463, // add x3, x3, #1
        0xd402_4681, // svc #0x1234
        0x1400_0000, // b .
    ];
    program[0x100 / 4..0x100 / 4 + user.len()].copy_from_slice(&user);
    let handler = [
        0x9100_0673, // add x19, x19, #1
        0xd538_5205, // mrs x5, esr_el1
        0xd538_4026, // mrs x6, elr_el1
        0xd538_4007, // mrs x7, spsr_el1
        0xf100_0e7f, // cmp x19, #3
        0x5400_0041, // b.ne +2
        HVC,
        0xd69f_03e0, // eret
    ];
    program[0x1400 / 4..0x1400 / 4 + handler.len()].copy_from_slice(&handler);
    let mut translator = Translator::new().unwrap();
    let mut random = Random(0x5c);
    for case in 0..200 {
        let mut cpu = cpu(&mut random);
        cpu.sys.vbar = VECTORS;
        cpu.sys.elr = CODE + 0x100;
        // EL0t, with flags, mask and PAN as the case has them.
        cpu.sys.spsr = (random.below(16) << 28) | (random.below(16) << 6) | (random.below(2) << 22);
        cpu.x[19] = 0;
        cpu.sys.sctlr = if random.below(2) == 0 { cpu.sys.sctlr | sctlr::SPAN } else { cpu.sys.sctlr & !sctlr::SPAN };
        compare_in(&program, cpu, &mut translator, &format!("case {case}"), true);
    }
    let stats = translator.stats();
    assert!(stats.translated > 1000 && stats.interpreted < 2500, "{stats:?}");
}

/// The level the translated code runs at changes with `SVC` and `ERET`, and what it may do with
/// floating point with it: `CPACR_EL1.FPEN` of 0b01 traps EL0 only. Each value, entering at EL0
/// and at EL1, against the interpreter.
#[test]
fn floating_point_follows_the_level_an_exception_or_a_return_makes() {
    const VECTORS: u64 = CODE + 0x1000;
    let mut program = vec![0; 0x1700 / 4];
    program[0] = 0xd69f_03e0; // eret, to EL0 at CODE + 0x100
    let user = [
        0x9e67_0000, // fmov d0, x0
        0xd400_00e1, // svc #7
        0x9e67_0042, // fmov d2, x2
        0xd400_0121, // svc #9
        0x9e67_0063, // fmov d3, x3
        0x1400_0000, // b .
    ];
    program[0x100 / 4..0x100 / 4 + user.len()].copy_from_slice(&user);
    let handler = [
        0x9e67_0021, // fmov d1, x1
        0x9100_0673, // add x19, x19, #1
        0xd538_5205, // mrs x5, esr_el1
        0xd35a_fca5, // lsr x5, x5, #26
        0xf100_1cbf, // cmp x5, #7
        0x5400_0081, // b.ne +4
        0xd538_4026, // mrs x6, elr_el1
        0x9100_10c6, // add x6, x6, #4
        0xd518_4026, // msr elr_el1, x6
        0xf100_1a7f, // cmp x19, #6
        0x5400_0043, // b.lo +2
        HVC,
        0xd69f_03e0, // eret
    ];
    // Where the exception from EL0 and the one from EL1 go.
    for at in [0x200, 0x400] {
        let base = (VECTORS - CODE + at) as usize / 4;
        program[base..base + handler.len()].copy_from_slice(&handler);
    }
    let mut translator = Translator::new().unwrap();
    let mut random = Random(0xf9);
    for case in 0..400 {
        let mut cpu = cpu(&mut random);
        cpu.sys.vbar = VECTORS;
        cpu.sys.elr = CODE + 0x100;
        cpu.sys.spsr = random.below(16) << 28;
        cpu.sys.cpacr = (case % 4) << 20;
        cpu.x[19] = 0;
        if case / 4 % 2 == 0 {
            cpu.pstate.el = 0;
            cpu.pstate.sp_sel = false;
            cpu.pc = CODE + 0x100;
        }
        compare_in(&program, cpu, &mut translator, &format!("case {case}"), true);
    }
}

/// What an interpreter run does when an interrupt is offered: it is taken as soon as PSTATE
/// allows, before the next instruction.
fn interpreted_with(program: &[u32], mut cpu: CpuState, pending: Vector, budget: u64) -> (CpuState, Ran) {
    let mut machine = machine_for(program, false);
    let mut mmu = Box::new(Mmu::new());
    let mut ran = Ran { step: Step::Next, instructions: 0, interrupted: false };
    while ran.instructions < budget {
        if !ran.interrupted && cpu.interrupt(pending) {
            ran.interrupted = true;
            break;
        }
        let came = step(&mut cpu, &mut mmu, &mut machine);
        ran.instructions += 1;
        if came != Step::Next {
            ran.step = came;
            break;
        }
    }
    cpu.monitor = None;
    (cpu, ran)
}

/// An interrupt that an instruction unmasks is taken right after it, the way the interpreter
/// takes it, whichever way the instruction unmasks it.
#[test]
fn an_interrupt_that_an_instruction_unmasks_is_taken_after_it() {
    const VECTORS: u64 = CODE + 0x1000;
    let programs: [&[u32]; 4] = [
        &[NOP, 0xd503_42ff, NOP, 0xd503_42df, NOP, HVC], // msr daifclr, #2; nop; msr daifset, #2
        &[NOP, 0xd51b_4220, NOP, HVC],                   // msr daif, x0, with x0 holding 0
        &[0xd503_42ff, 0xd503_42df, NOP, HVC],           // the unmask is the first instruction
        &[0xd69f_03e0, NOP, HVC],                        // eret, to EL0 with nothing masked
    ];
    let mut translator = Translator::new().unwrap();
    let mut random = Random(0x1d);
    for (which, program) in programs.into_iter().enumerate() {
        for case in 0..20 {
            let mut cpu = cpu(&mut random);
            cpu.sys.vbar = VECTORS;
            cpu.sys.elr = CODE + 0x100;
            cpu.sys.spsr = random.below(16) << 28;
            cpu.pstate.daif = if which == 3 { random.below(16) as u8 } else { 0xf };
            cpu.x[0] = 0;
            let vector = if case % 2 == 0 { Vector::Irq } else { Vector::Fiq };
            let (theirs, their_ran) = interpreted_with(program, cpu.clone(), vector, 50);
            let mut ours = machine_for(program, false);
            translator.ram.clear();
            translator.code_changed(None);
            translator.map(BASE, Arc::new(RamRange::new(ours.ram.clone(), BASE, SIZE as usize).unwrap()));
            let mut mmu = Box::new(Mmu::new());
            let mut ran = Ran { step: Step::Next, instructions: 0, interrupted: false };
            while ran.instructions < 50 && ran.step == Step::Next && !ran.interrupted {
                let more = translator.run(&mut cpu, &mut mmu, &mut ours, Some(vector), 50 - ran.instructions);
                assert!(more.instructions > 0 || more.interrupted, "program {which} case {case}: no progress");
                ran = Ran { step: more.step, instructions: ran.instructions + more.instructions, interrupted: more.interrupted };
            }
            cpu.monitor = None;
            let what = format!("program {which} case {case} {vector:?}");
            assert_eq!(cpu, theirs, "{what}");
            assert_eq!(
                (ran.step, ran.instructions, ran.interrupted),
                (their_ran.step, their_ran.instructions, their_ran.interrupted),
                "{what}"
            );
        }
    }
    assert!(translator.stats().translated > 0, "{:?}", translator.stats());
}

/// An `ERET` the runtime leaves to the interpreter (to EL1t here) is one instruction, whatever
/// the budget: one of 1 runs it, not the block's charge and the interpreter's.
#[test]
fn an_eret_left_to_the_interpreter_is_counted_once() {
    let mut translator = Translator::new().unwrap();
    let mut random = Random(0xe5);
    for (program, budget) in [(&[0xd69f_03e0u32][..], 1), (&[NOP, 0xd69f_03e0][..], 2), (&[NOP, 0xd69f_03e0][..], 1)] {
        let mut cpu = cpu(&mut random);
        cpu.sys.spsr = 0b00100;
        cpu.sys.elr = CODE + 0x100;
        let mut theirs = machine(program);
        let mut their_cpu = cpu.clone();
        let mut mmu = Box::new(Mmu::new());
        for _ in 0..budget {
            assert_eq!(step(&mut their_cpu, &mut mmu, &mut theirs), Step::Next);
        }
        let mut ours = machine(program);
        translator.ram.clear();
        translator.code_changed(None);
        translator.map(BASE, Arc::new(RamRange::new(ours.ram.clone(), BASE, SIZE as usize).unwrap()));
        let mut mmu = Box::new(Mmu::new());
        let ran = translator.run(&mut cpu, &mut mmu, &mut ours, None, budget);
        assert_eq!((ran.instructions, ran.step), (budget, Step::Next), "{program:x?} with {budget}");
        assert_eq!(cpu, their_cpu, "{program:x?} with {budget}");
    }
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

/// A program that sets up with `prelude`, then runs `body` and a countdown `rounds` times.
fn counted(prelude: &[u32], body: &[u32], rounds: u32) -> Vec<u32> {
    let mut program = vec![0xd280_0001 | (rounds << 5)]; // mov x1, #rounds
    program.extend_from_slice(prelude);
    program.extend_from_slice(body);
    program.push(0xd100_0421); // sub x1, x1, #1
    let back = -((body.len() + 1) as i32);
    program.push(0xb500_0001 | (((back as u32) & 0x7_ffff) << 5)); // cbnz x1, loop
    program.push(HVC);
    program
}

/// What one trip out of translated code costs, by way out: each program is the same loop with
/// one more thing in it, and the difference is divided by the trips. Not a check:
/// `cargo test --release -p simee-emu-a64run -- --ignored --nocapture cost_of_exits`
#[test]
#[ignore = "a measurement"]
fn cost_of_exits() {
    const ROUNDS: u32 = 60_000;
    const ADD: u32 = 0x9100_0400; // add x0, x0, #1
    // Two functions a page apart whose entries share a jump cache slot, so each call leaves it.
    let mut calls = counted(&[], &[0x9400_0000 | 1023, 0x9400_0000 | 1534], ROUNDS);
    calls.resize(1538, 0);
    (calls[1024], calls[1025], calls[1536], calls[1537]) = (ADD, 0xd65f_03c0, ADD, 0xd65f_03c0);
    // Strides through every page of the RAM: more than the TLB holds, so each load misses.
    let pages = counted(
        &[0xd2a0_07e4, 0xf29e_0004, 0xd2a8_0005], // x4 = 0x3ff000, x5 = 0x4000_0000
        &[
            0xf940_0062, // ldr x2, [x3]
            0x9140_0463, // add x3, x3, #1, lsl #12
            0x8a04_0063, // and x3, x3, x4
            0xaa05_0063, // orr x3, x3, x5
        ],
        ROUNDS,
    );
    let cases: Vec<(&str, Vec<u32>, f64)> = vec![
        ("nothing", counted(&[], &[ADD], ROUNDS), 0.0),
        ("mrs midr_el1", counted(&[], &[ADD, 0xd538_0002], ROUNDS), 1.0),
        ("ldxr", counted(&[], &[ADD, 0xc85f_7c62], ROUNDS), 1.0),
        ("two calls out of the jump cache", calls, 2.0),
        ("load missing the TLB", pages, 1.0),
    ];
    let mut base = 0.0;
    for (name, program, exits) in cases {
        let mut best = f64::MAX;
        for _ in 0..3 {
            let mut random = Random(9);
            let mut cpu = cpu(&mut random);
            cpu.x[3] = MIDDLE;
            let mut translator = Translator::new().unwrap();
            let mut machine = machine(&program);
            translator.map(BASE, Arc::new(RamRange::new(machine.ram.clone(), BASE, SIZE as usize).unwrap()));
            let mut mmu = Box::new(Mmu::new());
            let from = std::time::Instant::now();
            loop {
                if translator.run(&mut cpu, &mut mmu, &mut machine, None, 10_000_000).step != Step::Next {
                    break;
                }
            }
            best = best.min(from.elapsed().as_secs_f64() * 1e9 / f64::from(ROUNDS));
        }
        if base == 0.0 {
            base = best;
        }
        let per_exit = if exits > 0.0 { (best - base) / exits } else { 0.0 };
        println!("cost_of_exits: {name}: {best:.1} ns a round, {per_exit:.1} ns for each trip out");
    }
}
