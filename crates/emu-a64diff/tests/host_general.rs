//! The general instructions that name no address of their own: data processing, loads and stores in
//! every address form, ordered accesses, `CASP` and the other atomics. As in `host_fp.rs` the words
//! are random ones that decode, grouped by operation, shape and size; each group runs with its
//! operands, X0 to X7, NZCV and memory random. Registers, flags and memory have to match, both at
//! EL0.
//!
//! What the fields are limited to, because the two sides can't agree on more:
//! - registers are X0 to X7 and XZR, never SP, which the host's code needs;
//! - X1 is the base of every access and nothing else: its value is a host address there and a guest
//!   address here. X2 is the index register;
//! - an ordered or atomic access is aligned to its size. A host with FEAT_LSE2 allows more than the
//!   CPU offered, whose ID registers don't have it;
//! - no word the architecture leaves CONSTRAINED UNPREDICTABLE: a written-back base that is also
//!   transferred, a pair loaded into one register, "should be one" fields that aren't.
//!
//! Exclusives, branches, PC-relative and system instructions are in `host_flow.rs`, the integer
//! forms written as assembly in `host.rs`.
//!
//! `A64DIFF_ROUNDS` sets the runs for each group (default 200).
#![cfg(all(target_arch = "aarch64", unix))]
#![allow(unsafe_code)]

mod common;

use std::collections::{BTreeMap, BTreeSet};

use common::{BASE, CODE, Code, DATA, Guest, MEMORY, Random, TABLE, host_has, take_refused};
use emu_a64dec::{Addr, Args, Insn, Op, Reg, decode};
use emu_a64interp::{CpuState, Mmu, Step, step};

/// X0 to X7 and NZCV in its register position.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Registers {
    x: [u64; 8],
    nzcv: u64,
}

/// `br x17`, how the code comes back.
const BACK: u32 = 0xd61f_0220;

/// Runs the words at the start of the page, which end in [`BACK`].
fn run(code: &Code, r: &mut Registers) {
    // SAFETY: the page holds one data processing instruction, or one load or store whose base and
    // index the caller has pointed well inside its buffer, then `br x17` to the label after the
    // `br x10`. The instruction can write X0 to X7 and the flags, which are operands here.
    unsafe {
        core::arch::asm!(
            "adr x17, 2f",
            "msr nzcv, {flags}",
            "br x10",
            "2:",
            "mrs {flags}, nzcv",
            flags = inout(reg) r.nzcv,
            in("x10") code.address(0),
            out("x17") _,
            inout("x0") r.x[0], inout("x1") r.x[1], inout("x2") r.x[2], inout("x3") r.x[3],
            inout("x4") r.x[4], inout("x5") r.x[5], inout("x6") r.x[6], inout("x7") r.x[7],
            options(nostack),
        );
    }
}

fn kind(addr: Addr) -> String {
    match addr {
        Addr::Offset { .. } => "offset".into(),
        Addr::Pre { .. } => "pre".into(),
        Addr::Post { .. } => "post".into(),
        Addr::PostReg { .. } => "post register".into(),
        Addr::Index { extend, scaled, .. } => format!("index {extend:?} scaled={scaled}"),
        Addr::Literal { .. } => "literal".into(),
    }
}

/// The group of an instruction this test compares: the operation and what isn't an operand.
fn group(insn: &Insn) -> Option<String> {
    let shape = match insn.args {
        Args::Imm2 { sf, .. } | Args::MovWide { sf, .. } | Args::Bitfield { sf, .. } | Args::Extr { sf, .. } => format!("sf={sf}"),
        Args::Shifted { sf, shift, .. } => format!("sf={sf} {shift:?}"),
        Args::Extended { sf, extend, .. } => format!("sf={sf} {extend:?}"),
        Args::Regs { sf, .. } | Args::CondSelect { sf, .. } => format!("sf={sf}"),
        Args::CondCompare { sf, .. } | Args::CondCompareImm { sf, .. } => format!("sf={sf}"),
        Args::Mem { size, sf, vector: false, addr, .. } if !matches!(addr, Addr::Literal { .. }) => {
            format!("{size:?} sf={sf} {}", kind(addr))
        }
        Args::Pair { size, sf, vector: false, addr, .. } => format!("{size:?} sf={sf} {}", kind(addr)),
        Args::Prefetch { addr, .. } if !matches!(addr, Addr::Literal { .. }) => kind(addr),
        Args::Atomic { size, acquire, release, .. } => format!("{size:?} a={acquire} l={release}"),
        // LDAR and STLR need no monitor.
        Args::Exclusive { size, .. } if matches!(insn.op, Op::Ldar | Op::Stlr) => format!("{size:?}"),
        _ => return None,
    };
    Some(format!("{} {:?} {shape}", insn.op.name(), std::mem::discriminant(&insn.args)))
}

/// The general registers an instruction names, with where each field is.
fn fields(insn: &Insn) -> Vec<(u32, Reg)> {
    let (rd, rn, rm, ra) = (0, 5, 16, 10);
    let base = |addr: Addr| match addr {
        Addr::Offset { rn: r, .. } | Addr::Pre { rn: r, .. } | Addr::Post { rn: r, .. } => vec![(rn, r)],
        Addr::PostReg { rn: r, rm: m } | Addr::Index { rn: r, rm: m, .. } => vec![(rn, r), (rm, m)],
        Addr::Literal { .. } => vec![],
    };
    match insn.args {
        Args::Imm2 { rd: d, rn: n, .. } | Args::Bitfield { rd: d, rn: n, .. } => vec![(rd, d), (rn, n)],
        Args::MovWide { rd: d, .. } => vec![(rd, d)],
        Args::Extr { rd: d, rn: n, rm: m, .. }
        | Args::Shifted { rd: d, rn: n, rm: m, .. }
        | Args::Extended { rd: d, rn: n, rm: m, .. }
        | Args::CondSelect { rd: d, rn: n, rm: m, .. } => vec![(rd, d), (rn, n), (rm, m)],
        Args::Regs { rd: d, rn: n, rm: m, ra: a, .. } => vec![(rd, d), (rn, n), (rm, m), (ra, a)],
        Args::CondCompare { rn: n, rm: m, .. } => vec![(rn, n), (rm, m)],
        Args::CondCompareImm { rn: n, .. } => vec![(rn, n)],
        Args::Mem { rt, addr, .. } => [vec![(rd, Reg::zr(u32::from(rt)))], base(addr)].concat(),
        Args::Pair { rt, rt2, addr, .. } => [vec![(rd, Reg::zr(u32::from(rt))), (ra, Reg::zr(u32::from(rt2)))], base(addr)].concat(),
        Args::Prefetch { addr, .. } => base(addr),
        Args::Atomic { rs, rt, rn: n, .. } => vec![(rm, rs), (rd, rt), (rn, n)],
        Args::Exclusive { rt, rn: n, .. } => vec![(rd, rt), (rn, n)],
        _ => vec![],
    }
}

/// The word with its register fields made ones the harness loads, or `None` if it can't be.
fn fitted(word: u32) -> Option<u32> {
    let insn = decode(word)?;
    group(&insn)?;
    let is_memory =
        matches!(insn.args, Args::Mem { .. } | Args::Pair { .. } | Args::Prefetch { .. } | Args::Atomic { .. } | Args::Exclusive { .. });
    let mut out = word;
    let mut set = |at: u32, n: u32| out = (out & !(31 << at)) | (n << at);
    for (at, reg) in fields(&insn) {
        if is_memory && at == 5 {
            set(at, 1);
        } else if reg == Reg::ZR {
            // XZR, or a field that names no register and holds part of the operation.
        } else if reg == Reg::SP {
            return None;
        } else {
            let mut n = reg.index() as u32 & 7;
            if is_memory {
                if at == 16 && !matches!(insn.args, Args::Atomic { .. }) {
                    n = 2;
                } else if n == 1 {
                    n = 3;
                }
            }
            set(at, n);
        }
    }
    // LDAR and STLR: Rs and Rt2 should be ones.
    if matches!(insn.args, Args::Exclusive { .. }) {
        set(16, 31);
        set(10, 31);
    }
    let again = decode(out)?;
    if let Args::Pair { rt, rt2, .. } = again.args
        && rt == rt2
        && matches!(again.op, Op::Ldp | Op::Ldnp | Op::Ldpsw)
    {
        return None;
    }
    // CASP's pairs are even and odd registers, so X0 and X1 are one.
    if let Args::Atomic { rs, rt, .. } = again.args
        && again.op == Op::Casp
        && (rs.index() == 0 || rt.index() == 0 || rs == rt)
    {
        return None;
    }
    (group(&again) == group(&insn)).then_some(out)
}

/// The groups, each with one word of it: those of `emu-a64dec`'s corpus of one word per form, and
/// what random words add.
fn groups() -> BTreeMap<String, u32> {
    let mut found = BTreeMap::new();
    let mut add = |word: u32| {
        if let Some(word) = fitted(word)
            && let Some(name) = decode(word).and_then(|insn| group(&insn))
        {
            found.entry(name).or_insert(word);
        }
    };
    let corpus = include_str!("../../emu-a64dec/tests/llvm.tsv");
    for line in corpus.lines().filter(|l| !l.starts_with('#')) {
        add(u32::from_str_radix(line.split('\t').next().unwrap_or_default(), 16).expect("a word in hex"));
    }
    // The same every time.
    let mut random = Random(0x6231);
    for i in 0..4_000_000u32 {
        let raw = random.next() as u32;
        // Bits 28:26 are 100 or x101 for data processing, x1x0 for loads and stores.
        add(match i % 3 {
            0 => (raw & !0x1c00_0000) | 0x1000_0000,
            1 => (raw & !0x0e00_0000) | 0x0a00_0000,
            _ => (raw & !0x0e00_0000) | 0x0800_0000,
        });
    }
    found
}

/// A word of the same group with other operands.
fn vary(random: &mut Random, word: u32, name: &str) -> u32 {
    for _ in 0..16 {
        let mask = random.next() as u32 & 0x003f_ffff;
        let mask = if random.below(4) == 0 { mask & 0x001f_03ff } else { mask };
        let candidate = (word & !mask) | (random.next() as u32 & mask);
        let Some(candidate) = fitted(candidate) else { continue };
        if decode(candidate).and_then(|insn| group(&insn)).as_deref() == Some(name) {
            return candidate;
        }
    }
    word
}

fn interpret(mmu: &mut Mmu, guest: &mut Guest, r: &mut Registers) -> Step {
    let mut cpu = CpuState::new(0);
    cpu.pc = CODE;
    cpu.x[..8].copy_from_slice(&r.x);
    cpu.pstate.nzcv = (r.nzcv >> 28) as u8;
    cpu.pstate.el = 0;
    cpu.pstate.sp_sel = false;
    // 4 KiB pages, a 39-bit space from TTBR0, Normal memory.
    cpu.sys.tcr = 25 | (1 << 23);
    cpu.sys.ttbr0 = TABLE;
    cpu.sys.mair = 0xff;
    cpu.sys.sctlr |= 1;
    let ran = step(&mut cpu, mmu, guest);
    r.x.copy_from_slice(&cpu.x[..8]);
    r.nzcv = u64::from(cpu.pstate.nzcv) << 28;
    ran
}

/// The bytes of one access, and the offset from the base that the instruction adds before it.
fn access(insn: &Insn) -> (u64, i64) {
    let before = |addr| match addr {
        Addr::Offset { imm, .. } | Addr::Pre { imm, .. } => imm,
        _ => 0,
    };
    match insn.args {
        Args::Mem { size, addr, .. } => (u64::from(size.bytes()), before(addr)),
        Args::Exclusive { size, .. } => (u64::from(size.bytes()), 0),
        Args::Atomic { size, .. } => (u64::from(size.bytes()) * if insn.op == Op::Casp { 2 } else { 1 }, 0),
        _ => (1, 0),
    }
}

/// X1 and, for a register offset, X2.
fn address(random: &mut Random, insn: &Insn, x: &mut [u64; 8]) {
    let base = DATA + BASE as u64;
    let (size, offset) = access(insn);
    let ordered =
        matches!(insn.args, Args::Atomic { .. } | Args::Exclusive { .. }) || matches!(insn.op, Op::Ldapur | Op::Ldapurs | Op::Stlur);
    x[1] = if ordered {
        // The address the access is at is aligned to its size.
        (base + 16 * random.below(8) + size * random.below(16 / size)).wrapping_sub(offset as u64)
    } else {
        base + random.below(64)
    };
    if let Args::Mem { addr: Addr::Index { extend, .. }, .. } | Args::Prefetch { addr: Addr::Index { extend, .. }, .. } = insn.args {
        use emu_a64dec::Extend::*;
        let index = random.below(512) as i64 - 256;
        // A negative W index that is zero extended would leave the buffer; its upper half is noise.
        x[2] = match extend {
            Uxtw | Uxtb | Uxth => (index.unsigned_abs()) | (random.next() << 32),
            Sxtw => u64::from(index as u32) | (random.next() << 32),
            _ => index as u64,
        };
    }
}

#[test]
fn general_instructions_match_the_host() {
    let (seed, rounds) = common::run_of("general instructions", 200);
    let groups = groups();
    let mut code = Code::new();
    common::catch_undefined();
    let mut random = Random(seed);
    let mut host_memory: Vec<u8> = (0..MEMORY).map(|_| random.next() as u8).collect();
    let mut guest = Guest::new(host_memory.clone());
    let mut mmu = Mmu::new();
    let window = BASE - 0x1_1000..BASE + 0x1_1000;

    let (mut ran, mut failures, mut left_out) = (0u64, Vec::new(), BTreeSet::new());
    for (name, &word) in &groups {
        let insn = decode(word).expect("grouped words decode");
        let offered = host_has(insn.feature());
        if !offered {
            left_out.insert(format!("{:?}", insn.feature()));
            continue;
        }
        let mut random = Random::of(seed, name);
        for _ in 0..rounds {
            let word = vary(&mut random, word, name);
            let insn = decode(word).expect("varied words decode");
            let is_memory = !fields(&insn).is_empty()
                && matches!(
                    insn.args,
                    Args::Mem { .. } | Args::Pair { .. } | Args::Prefetch { .. } | Args::Atomic { .. } | Args::Exclusive { .. }
                );
            code.set(0, &[word, BACK]);
            guest.words = vec![word];
            let mut before = Registers { x: core::array::from_fn(|_| random.value()), nzcv: random.below(16) << 28 };
            if is_memory {
                address(&mut random, &insn, &mut before.x);
                // A compare and swap that finds what it compares with, half the time.
                if let Args::Atomic { rs, .. } = insn.args
                    && matches!(insn.op, Op::Cas | Op::Casp)
                    && rs != Reg::ZR
                    && random.below(2) == 0
                {
                    let at = (before.x[1] - DATA) as usize;
                    let held = |i: usize| u64::from_le_bytes(host_memory[at + i..at + i + 8].try_into().expect("8 bytes"));
                    let (size, _) = access(&insn);
                    before.x[rs.index()] = held(0);
                    if insn.op == Op::Casp {
                        before.x[rs.index() + 1] = held(size as usize / 2);
                        if size == 8 {
                            before.x[rs.index()] &= 0xffff_ffff;
                        }
                    }
                }
            }
            let mut ours = before;
            let outcome = interpret(&mut mmu, &mut guest, &mut ours);
            let mut host = before;
            if is_memory {
                // The host's X1 points at the same place in its own copy.
                host.x[1] = (host_memory.as_mut_ptr() as u64).wrapping_add(before.x[1].wrapping_sub(DATA));
            }
            take_refused();
            run(&code, &mut host);
            let refused = take_refused();
            if is_memory {
                host.x[1] = DATA.wrapping_add(host.x[1].wrapping_sub(host_memory.as_ptr() as u64));
            }
            ran += 1;
            let memory_differs = is_memory && guest.memory[window.clone()] != host_memory[window.clone()];
            // What the host doesn't have, the interpreter must not either.
            let same = if refused {
                matches!(outcome, Step::Exception(e) if e.syndrome >> 26 == 0)
            } else {
                outcome == Step::Next && host == ours && !memory_differs
            };
            if !same {
                failures.push(format!(
                    "{name}: {word:08x} {insn:?}\n  refused by the host: {refused}, here {outcome:?}, memory differs: {memory_differs}\n  before {before:x?}\n  host   {host:x?}\n  ours   {ours:x?}\n"
                ));
                guest.memory.copy_from_slice(&host_memory);
                break;
            }
        }
    }
    println!("A64DIFF_SEED={seed}: {} groups, {ran} instructions compared; host lacks {left_out:?}", groups.len());
    assert!(
        failures.is_empty(),
        "A64DIFF_SEED={seed} A64DIFF_ROUNDS={rounds}: {} groups differ:\n{}",
        failures.len(),
        failures.iter().take(40).cloned().collect::<String>()
    );
    assert!(groups.len() > 300, "{}", groups.len());
}
