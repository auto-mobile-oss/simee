//! The general instructions, grouped: every operation with its shape and sizes, one word each, and
//! words of the same group with other operands. The registers are X0 to X7 and XZR, X1 the base of
//! every access and X2 its index, never SP.
//!
//! What the fields are limited to, because two executors can't agree on more:
//! - an ordered or atomic access is aligned to its size: a CPU with FEAT_LSE2 allows more than the
//!   CPU offered, whose ID registers don't have it ([`crate::corpus::misaligned`] has the cases
//!   where both refuse);
//! - no word the architecture leaves CONSTRAINED UNPREDICTABLE: a written-back base that is also
//!   transferred, a pair loaded into one register, "should be one" fields that aren't.

use std::collections::BTreeMap;

use emu_a64dec::{Addr, Args, Insn, Op, Reg, decode};

use crate::exec::State;
use crate::guest::{BASE, DATA};
use crate::rng::Random;

pub fn kind(addr: Addr) -> String {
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
pub fn group(insn: &Insn) -> Option<String> {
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
pub fn fields(insn: &Insn) -> Vec<(u32, Reg)> {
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
pub fn fitted(word: u32) -> Option<u32> {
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
pub fn groups() -> BTreeMap<String, u32> {
    let mut found = BTreeMap::new();
    let mut add = |word: u32| {
        if let Some(word) = fitted(word)
            && let Some(name) = decode(word).and_then(|insn| group(&insn))
        {
            found.entry(name).or_insert(word);
        }
    };
    let corpus = include_str!("../../../emu-a64dec/tests/llvm.tsv");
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
pub fn vary(random: &mut Random, word: u32, name: &str) -> u32 {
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

/// The bytes of one access, and the offset from the base that the instruction adds before it.
pub fn access(insn: &Insn) -> (u64, i64) {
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
pub fn address(random: &mut Random, insn: &Insn, x: &mut [u64; 8]) {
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

/// Whether the instruction reads or writes memory at X1.
pub fn is_memory(insn: &Insn) -> bool {
    !fields(insn).is_empty()
        && matches!(insn.args, Args::Mem { .. } | Args::Pair { .. } | Args::Prefetch { .. } | Args::Atomic { .. } | Args::Exclusive { .. })
}

/// Random operands for `insn`: X0 to X7 and the flags, X1 and X2 pointing into `memory` (at
/// [`DATA`]) for what accesses it, and for a compare and swap, half the time the value it compares.
pub fn operands(random: &mut Random, insn: &Insn, memory: &[u8]) -> State {
    let mut state = State::new();
    state.x = core::array::from_fn(|_| random.value());
    state.nzcv = random.below(16) << 28;
    if is_memory(insn) {
        address(random, insn, &mut state.x);
        let at = state.x[1];
        compare_with_memory(random, insn, &mut state, memory, at);
    }
    state
}

/// For a compare and swap, half the time the register that holds what it compares gets what is at
/// the guest address `at` in `memory`, so that the swap happens.
pub fn compare_with_memory(random: &mut Random, insn: &Insn, state: &mut State, memory: &[u8], at: u64) {
    if let Args::Atomic { rs, .. } = insn.args
        && matches!(insn.op, Op::Cas | Op::Casp)
        && rs != Reg::ZR
        && random.below(2) == 0
        && let Some(at) = at.checked_sub(DATA).map(|at| at as usize)
        && at + 16 <= memory.len()
    {
        let held = |i: usize| u64::from_le_bytes(memory[at + i..at + i + 8].try_into().expect("8 bytes"));
        let (size, _) = access(insn);
        state.x[rs.index()] = held(0);
        if insn.op == Op::Casp {
            state.x[rs.index() + 1] = held(size as usize / 2);
            if size == 8 {
                state.x[rs.index()] &= 0xffff_ffff;
            }
        }
    }
}
