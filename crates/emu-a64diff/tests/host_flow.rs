//! What needs more than one instruction or names addresses relative to itself, on the host and on
//! the interpreter: exclusives in their sequences, branches, `ADR`, `ADRP` and literal loads, the
//! system instructions EL0 may run, and those it may not, which both have to refuse.
//!
//! Left out, because the two sides can't agree: `SVC` and `BRK` (they reach the host's kernel),
//! the counters and `CNTFRQ_EL0`, `CTR_EL0`, `DCZID_EL0` and ID registers (each CPU's own), `WFI`
//! and `WFE`, the pointer authentication hints (NOPs here, the features of the host there), and a
//! store-exclusive to another address or size than the load's (CONSTRAINED UNPREDICTABLE).
//!
//! `A64DIFF_ROUNDS` sets the runs for each form (default 200).
#![cfg(all(target_arch = "aarch64", unix))]
#![allow(unsafe_code)]

mod common;

use common::{BASE, CODE, Code, DATA, Guest, PAGE, Random, TABLE, take_refused};
use emu_a64dec::{Addr, Args, Op, decode};
use emu_a64interp::{CpuState, Mmu, Step, step};

/// X0 to X7, NZCV in its register position, and X30.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Registers {
    x: [u64; 8],
    nzcv: u64,
    lr: u64,
}

/// `br x17`, how the code comes back.
const BACK: u32 = 0xd61f_0220;
/// The word in the page where the code under test is: the middle, for branches both ways.
const HERE: usize = PAGE / 8;

/// `movz x7, #value`.
const fn marker(value: u32) -> u32 {
    0xd280_0007 | (value << 5)
}

/// Runs from word [`HERE`] until the code branches to X17.
fn run(code: &Code, r: &mut Registers) {
    // SAFETY: the words at `HERE` are what this file puts there: they reach only the buffer whose
    // address the caller put in X1, stay in the page, and end in `br x17`, the label after the
    // `br x10`. X0 to X7, X30, the flags, FPCR (put back here) and FPSR are all they write.
    unsafe {
        core::arch::asm!(
            "mrs {fpcr}, fpcr",
            "mrs {fpsr}, fpsr",
            "adr x17, 2f",
            "msr nzcv, {flags}",
            "br x10",
            "2:",
            "mrs {flags}, nzcv",
            "msr fpcr, {fpcr}",
            "msr fpsr, {fpsr}",
            fpcr = out(reg) _,
            fpsr = out(reg) _,
            flags = inout(reg) r.nzcv,
            in("x10") code.address(HERE),
            out("x17") _,
            inout("x30") r.lr,
            inout("x0") r.x[0], inout("x1") r.x[1], inout("x2") r.x[2], inout("x3") r.x[3],
            inout("x4") r.x[4], inout("x5") r.x[5], inout("x6") r.x[6], inout("x7") r.x[7],
            options(nostack),
        );
    }
}

/// An EL0 CPU as Linux sets one up, about to run `pc`.
fn cpu(r: &Registers, pc: u64) -> CpuState {
    let mut cpu = CpuState::new(0);
    cpu.pc = pc;
    cpu.x[..8].copy_from_slice(&r.x);
    cpu.x[30] = r.lr;
    cpu.pstate.nzcv = (r.nzcv >> 28) as u8;
    cpu.pstate.el = 0;
    cpu.pstate.sp_sel = false;
    cpu.sys.tcr = 25 | (1 << 23);
    cpu.sys.ttbr0 = TABLE;
    cpu.sys.mair = 0xff;
    // Translation, `DC ZVA`, and cache maintenance by address at EL0.
    cpu.sys.sctlr |= 1 | (1 << 14) | (1 << 26);
    cpu.sys.cpacr = 3 << 20;
    cpu
}

fn registers(cpu: &CpuState) -> Registers {
    Registers { x: core::array::from_fn(|i| cpu.x[i]), nzcv: u64::from(cpu.pstate.nzcv) << 28, lr: cpu.x[30] }
}

fn random_registers(random: &mut Random) -> Registers {
    Registers { x: core::array::from_fn(|_| random.value()), nzcv: random.below(16) << 28, lr: random.next() }
}

/// The two copies of memory, and what runs on them.
struct Machine {
    code: Code,
    host: &'static mut [u8],
    guest: Guest,
    mmu: Mmu,
}

impl Machine {
    fn new(random: &mut Random) -> Machine {
        common::catch_undefined();
        let host = common::host_memory(random);
        let guest = Guest::new(host.to_vec());
        Machine { code: Code::new(), host, guest, mmu: Mmu::new() }
    }

    /// Runs the straight line of `words` on both, from `before` with X1 pointing `at` into the
    /// memory, and says what differs. A host's store-exclusive may fail for no reason, so the host
    /// is run again while it did and the interpreter's didn't.
    fn line(&mut self, words: &[u32], mut before: Registers, at: usize) -> Result<(), String> {
        before.x[1] = DATA + at as u64;
        self.guest.words = words.to_vec();
        let mut cpu = cpu(&before, CODE);
        for (i, word) in words.iter().enumerate() {
            let outcome = step(&mut cpu, &mut self.mmu, &mut self.guest);
            if outcome != Step::Next {
                return Err(format!("word {i} {word:08x}: {outcome:?} from {before:x?}"));
            }
        }
        let ours = registers(&cpu);
        self.code.set(HERE, words);
        self.code.set(HERE + words.len(), &[BACK]);
        let mut host = before;
        for _ in 0..100 {
            host = before;
            host.x[1] = self.host.as_mut_ptr() as u64 + at as u64;
            take_refused();
            run(&self.code, &mut host);
            if take_refused() {
                return Err(format!("the host refused one of {words:08x?}"));
            }
            host.x[1] = DATA.wrapping_add(host.x[1].wrapping_sub(self.host.as_ptr() as u64));
            if host == ours {
                break;
            }
        }
        let memory = self.guest.memory != self.host;
        if host != ours || memory {
            self.guest.memory.copy_from_slice(self.host);
            return Err(format!("{words:08x?}: memory differs: {memory}\n  before {before:x?}\n  host   {host:x?}\n  ours   {ours:x?}"));
        }
        Ok(())
    }
}

#[test]
fn exclusives_match_the_host() {
    let (seed, rounds) = common::run_of("exclusives", 200);
    let mut machine = Machine::new(&mut Random(seed));
    const CLREX: u32 = 0xd503_3f5f;
    // LDXR, then STXR: size in bits 31:30, o0 (acquire or release) in bit 15, a pair in bit 21.
    let mut failures = Vec::new();
    let mut forms = 0;
    for size in 0..4u32 {
        for pair in [false, true] {
            if pair && size < 2 {
                continue;
            }
            for (acquire, release) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                forms += 1;
                let name = format!("size={size} pair={pair} acquire={acquire} release={release}");
                let mut random = Random::of(seed, &name);
                // Status in W0, the pointer in X1, loaded into X3 (and X4), stored from X5 (and X6).
                let rt2 = |r: u32| if pair { r } else { 31 };
                let load = 0x085f_0000 | (size << 30) | (u32::from(pair) << 21) | (acquire << 15) | (rt2(4) << 10) | (1 << 5) | 3;
                let store = 0x0800_0000 | (size << 30) | (u32::from(pair) << 21) | (release << 15) | (rt2(6) << 10) | (1 << 5) | 5;
                let bytes = (1usize << size) << u32::from(pair);
                for round in 0..rounds {
                    let at = BASE + 16 * random.below(8) as usize + bytes * random.below(16 / bytes as u64) as usize;
                    let words: Vec<u32> = match round % 5 {
                        // Between them nothing, a CLREX, or an instruction that leaves the monitor.
                        0 | 1 => vec![load, store],
                        2 => vec![load, CLREX, store],
                        3 => vec![load, 0x8b03_00a5, store], // add x5, x5, x3
                        // No load: the monitor is open and the store fails.
                        _ => vec![CLREX, store],
                    };
                    let before = random_registers(&mut random);
                    if let Err(e) = machine.line(&words, before, at) {
                        failures.push(format!("{name}: {e}\n"));
                        break;
                    }
                }
            }
        }
    }
    assert!(failures.is_empty(), "A64DIFF_SEED={seed} A64DIFF_ROUNDS={rounds}: {}", failures.concat());
    assert_eq!(forms, 24);
}

#[test]
fn system_instructions_match_the_host() {
    let (seed, rounds) = common::run_of("system instructions", 200);
    let mut machine = Machine::new(&mut Random(seed));
    // A write of a register and what reads it back.
    let forms: &[(&str, &[u32])] = &[
        ("nop", &[0xd503_201f]),
        ("yield", &[0xd503_203f]),
        ("sev; sevl", &[0xd503_209f, 0xd503_20bf]),
        ("csdb", &[0xd503_229f]),
        ("bti c", &[0xd503_245f]),
        ("dmb ish", &[0xd503_3bbf]),
        ("dsb sy", &[0xd503_3f9f]),
        ("isb", &[0xd503_3fdf]),
        ("clrex", &[0xd503_3f5f]),
        ("mrs x0, nzcv", &[0xd53b_4200]),
        ("msr nzcv, x3; mrs x0, nzcv", &[0xd51b_4203, 0xd53b_4200]),
        ("msr fpcr, x3; mrs x0, fpcr", &[0xd51b_4403, 0xd53b_4400]),
        ("msr fpsr, x3; mrs x0, fpsr", &[0xd51b_4423, 0xd53b_4420]),
        ("dc zva, x1", &[0xd50b_7421]),
        ("dc cvau, x1", &[0xd50b_7b21]),
        ("dc cvac, x1", &[0xd50b_7a21]),
        ("dc civac, x1", &[0xd50b_7e21]),
        ("ic ivau, x1", &[0xd50b_7521]),
    ];
    let zva: u64;
    // SAFETY: reads a register EL0 may read.
    unsafe { core::arch::asm!("mrs {}, dczid_el0", out(reg) zva, options(nomem, nostack)) };
    let mut failures = Vec::new();
    for (name, words) in forms {
        // The host's block is its own; the CPU offered has 64 bytes.
        if *name == "dc zva, x1" && zva & 0x1f != emu_a64cpu::id::DCZID & 0x1f {
            println!("left out: {name}, the host's block differs");
            continue;
        }
        let mut random = Random::of(seed, name);
        for _ in 0..rounds {
            let mut before = random_registers(&mut random);
            if name.contains("fpcr") {
                // What sticks on a host that has it and reads as zero on the CPU offered: FIZ, AH
                // and NEP (FEAT_AFP), EBF (FEAT_EBF16), and the trap enables IOE, DZE, OFE, UFE,
                // IXE and IDE (trapped floating point exceptions, which Apple's CPUs have some of).
                // And AArch32's Len and Stride, RES0 here, which a CPU may still keep.
                before.x[3] &= !0x0037_bf07;
            }
            if name.contains("fpsr") {
                // AArch32's N, Z, C and V, RES0 here: a CPU that runs AArch32 keeps them.
                before.x[3] &= !0xf000_0000;
            }
            let at = BASE + random.below(4096) as usize;
            if let Err(e) = machine.line(words, before, at) {
                failures.push(format!("{name}: {e}\n"));
                break;
            }
        }
    }
    assert!(failures.is_empty(), "A64DIFF_SEED={seed} A64DIFF_ROUNDS={rounds}: {}", failures.concat());
}

#[test]
fn what_el0_may_not_run_is_refused_by_both() {
    let mut machine = Machine::new(&mut Random(1));
    let forms: [(&str, u32); 10] = [
        ("udf #0", 0x0000_0000),
        ("hvc #0", 0xd400_0002),
        ("smc #0", 0xd400_0003),
        ("eret", 0xd69f_03e0),
        ("drps", 0xd6bf_03e0),
        ("mrs x0, sctlr_el1", 0xd538_1000),
        ("msr vbar_el1, x0", 0xd518_c000),
        ("msr daifset, #2", 0xd503_42df),
        ("tlbi vmalle1", 0xd508_871f),
        ("dc ivac, x1", 0xd508_7621),
    ];
    for (name, word) in forms {
        let before = Registers { x: [0, DATA, 0, 0, 0, 0, 0, 0], nzcv: 0, lr: 0 };
        machine.guest.words = vec![word];
        let mut cpu = cpu(&before, CODE);
        let ours = step(&mut cpu, &mut machine.mmu, &mut machine.guest);
        machine.code.set(HERE, &[word, BACK]);
        let mut host = before;
        host.x[1] = machine.host.as_mut_ptr() as u64;
        take_refused();
        run(&machine.code, &mut host);
        assert!(take_refused(), "{name}: the host ran it");
        assert!(matches!(ours, Step::Exception(_)), "{name}: {ours:?} here");
    }
}

/// A branch word of `op`'s form with its offset replaced: `bits` bits of words from bit `at`.
fn with_offset(word: u32, at: u32, bits: u32, offset: i64) -> u32 {
    let mask = ((1u32 << bits) - 1) << at;
    (word & !mask) | ((((offset / 4) as u32) << at) & mask)
}

/// The landing places are every 16 bytes to both sides of the branch.
const PADS: i64 = 8;

#[test]
fn branches_match_the_host() {
    let (seed, rounds) = common::run_of("branches", 200);
    let mut machine = Machine::new(&mut Random(seed));
    // Where the branch isn't taken.
    machine.code.set(HERE + 1, &[marker(0x100), BACK]);
    for k in (-PADS..=PADS).filter(|&k| k != 0) {
        machine.code.set((HERE as i64 + 4 * k) as usize, &[marker((0x100 + k) as u32), BACK]);
    }
    // One word of each form; the registers and offsets are filled in below.
    let forms: [(&str, u32); 9] = [
        ("b", 0x1400_0000),
        ("bl", 0x9400_0000),
        ("b.cond", 0x5400_0000),
        ("cbz", 0x3400_0000),
        ("cbnz", 0x3500_0000),
        ("tbz", 0x3600_0000),
        ("br", 0xd61f_0000),
        ("blr", 0xd63f_0000),
        ("ret", 0xd65f_0000),
    ];
    let tbnz = ("tbnz", 0x3700_0000);
    let mut failures = Vec::new();
    for (name, base) in forms.into_iter().chain([tbnz]) {
        let mut random = Random::of(seed, name);
        for _ in 0..rounds {
            let k = random.below(2 * PADS as u64) as i64 - PADS;
            let k = if k >= 0 { k + 1 } else { k };
            let offset = 16 * k;
            let mut before = random_registers(&mut random);
            // Zero often, for CBZ and TBZ.
            let rt = random.below(8) as u32;
            if random.below(3) == 0 {
                before.x[rt as usize] = 0;
            }
            let word = match name {
                "b" | "bl" => with_offset(base, 0, 26, offset),
                "b.cond" => with_offset(base | random.below(16) as u32, 5, 19, offset),
                "cbz" | "cbnz" => with_offset(base | rt | ((random.below(2) as u32) << 31), 5, 19, offset),
                "tbz" | "tbnz" => {
                    let bit = random.below(64) as u32;
                    with_offset(base | rt | ((bit & 31) << 19) | ((bit >> 5) << 31), 5, 14, offset)
                }
                _ => base | (rt << 5),
            };
            let register = matches!(name, "br" | "blr" | "ret");
            let insn = decode(word).expect("a branch");
            assert!(
                matches!(
                    insn.args,
                    Args::Branch { .. }
                        | Args::CondBranch { .. }
                        | Args::CompareBranch { .. }
                        | Args::TestBranch { .. }
                        | Args::BranchReg { .. }
                ),
                "{name} {word:08x} {insn:?}"
            );
            machine.code.set(HERE, &[word]);
            machine.guest.words = vec![word];

            let mut ours_before = before;
            if register {
                ours_before.x[rt as usize] = CODE.wrapping_add_signed(offset);
            }
            let mut cpu = cpu(&ours_before, CODE);
            let outcome = step(&mut cpu, &mut machine.mmu, &mut machine.guest);
            let mut ours = registers(&cpu);
            let landed = cpu.pc.wrapping_sub(CODE) as i64;

            let here = machine.code.address(HERE);
            let mut host = before;
            if register {
                host.x[rt as usize] = here.wrapping_add_signed(offset);
            }
            run(&machine.code, &mut host);
            // The pad says where the host went, in X7.
            let host_landed = match host.x[7].wrapping_sub(0x100) as i64 {
                0 => 4,
                k => 16 * k,
            };
            // Each side's own addresses, made relative. X7 is the pad's.
            let relative = |r: &mut Registers, at: u64, target: bool| {
                if register && target && rt != 7 {
                    r.x[rt as usize] = r.x[rt as usize].wrapping_sub(at);
                }
                if matches!(name, "bl" | "blr") {
                    r.lr = r.lr.wrapping_sub(at);
                }
                r.x[7] = 0;
            };
            relative(&mut ours, CODE, true);
            relative(&mut host, here, true);
            if outcome != Step::Next || landed != host_landed || ours != host {
                failures.push(format!("{name} {word:08x}: {outcome:?}, landed {landed} here and {host_landed} on the host\n  before {before:x?}\n  host {host:x?}\n  ours {ours:x?}\n"));
                break;
            }
        }
    }
    assert!(failures.is_empty(), "A64DIFF_SEED={seed} A64DIFF_ROUNDS={rounds}: {}", failures.concat());
}

#[test]
fn pc_relative_instructions_match_the_host() {
    let (seed, rounds) = common::run_of("PC-relative instructions", 200);
    let mut machine = Machine::new(&mut Random(seed));
    // What the literal loads read: the page around the code, 0x800 bytes to each side.
    let around = 0x200;
    let mut random = Random(seed);
    let mut data: Vec<u32> = (0..2 * around).map(|_| random.next() as u32).collect();
    data[around] = 0;
    data[around + 1] = BACK;
    machine.code.set(HERE - around, &data);
    let guest_at = CODE + 0x1000;
    machine.guest.code = guest_at - 4 * around as u64;

    let forms: [(&str, u32); 6] = [
        ("adr", 0x1000_0000),
        ("adrp", 0x9000_0000),
        ("ldr w, literal", 0x1800_0000),
        ("ldr x, literal", 0x5800_0000),
        ("ldrsw, literal", 0x9800_0000),
        ("prfm, literal", 0xd800_0000),
    ];
    let mut failures = Vec::new();
    for (name, base) in forms {
        let mut random = Random::of(seed, name);
        let adr = name.starts_with("adr");
        for _ in 0..rounds {
            let rt = random.below(8) as u32;
            let word = if adr {
                base | rt | (random.next() as u32 & 0x60ff_ffe0)
            } else {
                // Clear of the two words of the code.
                let distance = 16 + 8 * random.below(200) as i64;
                let offset = if random.below(2) == 0 { distance } else { -distance };
                with_offset(base | rt, 5, 19, offset)
            };
            let insn = decode(word).expect("a PC-relative instruction");
            assert!(
                matches!(insn.args, Args::Adr { .. } | Args::Mem { addr: Addr::Literal { .. }, .. } | Args::Prefetch { .. }),
                "{name} {word:08x} {insn:?}"
            );
            data[around] = word;
            machine.code.set(HERE, &[word]);
            machine.guest.words.clone_from(&data);
            let before = random_registers(&mut random);
            // The same place in its 4 KiB page as on the host, for ADRP.
            let here = machine.code.address(HERE);
            let pc = guest_at + (here & 0xfff);
            machine.guest.code = pc - 4 * around as u64;
            let mut cpu = cpu(&before, pc);
            let outcome = step(&mut cpu, &mut machine.mmu, &mut machine.guest);
            let mut ours = registers(&cpu);
            let mut host = before;
            run(&machine.code, &mut host);
            if adr {
                let page = if insn.op == Op::Adrp { !0xfff } else { !0 };
                ours.x[rt as usize] = ours.x[rt as usize].wrapping_sub(pc & page);
                host.x[rt as usize] = host.x[rt as usize].wrapping_sub(here & page);
            }
            if outcome != Step::Next || ours != host {
                failures.push(format!("{name} {word:08x}: {outcome:?}\n  before {before:x?}\n  host {host:x?}\n  ours {ours:x?}\n"));
                break;
            }
        }
    }
    assert!(failures.is_empty(), "A64DIFF_SEED={seed} A64DIFF_ROUNDS={rounds}: {}", failures.concat());
}
