//! Floating point and Advanced SIMD, grouped like [`super::general`]: every operation with its
//! shape and size, one word each, other operands for the same group, and registers whose values are
//! at the edges of their formats. Loads and stores of V registers are here, with X1 as the base and
//! X2 the index.

use std::collections::BTreeMap;

use emu_a64dec::{Addr, Args, Feature, Insn, Op, decode};

use crate::exec::State;
use crate::guest::{BASE, DATA};
use crate::rng::Random;

pub trait Values {
    fn element(&mut self, bits: u32) -> u64;
    fn registers(&mut self, bits: Option<u32>) -> State;
}

impl Values for Random {
    /// A floating point number of `bits` bits, or an integer: the edges often.
    fn element(&mut self, bits: u32) -> u64 {
        let (exponent, fraction): (u32, u32) = match bits {
            16 => (5, 10),
            32 => (8, 23),
            _ => (11, 52),
        };
        let ones = u64::MAX >> (64 - bits);
        let max = (1u64 << exponent) - 1;
        let bias = max >> 1;
        let sign = self.below(2) << (bits - 1);
        let mantissa = match self.below(6) {
            0 => 0,
            1 => 1,
            2 => (1 << fraction) - 1,
            3 => 1 << (fraction - 1),
            // Few bits set: exact results and ties.
            4 => (self.next() & self.next() & self.next()) & ((1 << fraction) - 1),
            _ => self.next() & ((1 << fraction) - 1),
        };
        let e = match self.below(12) {
            0 => 0,
            1 => max,
            2 => 1,
            3 => max - 1,
            4 => bias,
            // Around the integer widths and the precisions.
            5 => (bias + [7, 8, 15, 16, 23, 24, 31, 32, 52, 53, 63, 64][self.below(12) as usize]).min(max - 1),
            6 => bias.saturating_sub(self.below(8)),
            // Where products and quotients leave the range.
            7 => (bias / 2 + self.below(9)).saturating_sub(4),
            8 => (bias + bias / 2 + self.below(9)).saturating_sub(4).min(max),
            9 => self.below(u64::from(fraction) + 4).min(max),
            _ => self.below(max + 1),
        };
        match self.below(8) {
            0 => self.next() & ones,
            1 => [0, 1, ones, 1 << (bits - 1), ones >> 1, (bits - 1) as u64, bits as u64][self.below(7) as usize],
            _ => sign | (e << fraction) | mantissa,
        }
    }

    fn registers(&mut self, bits: Option<u32>) -> State {
        let mut v = [0; 32];
        for r in &mut v {
            let width = match bits {
                Some(bits) if self.below(8) != 0 => bits,
                _ => [16, 32, 64][self.below(3) as usize],
            };
            let mut out = 0u128;
            for i in 0..128 / width {
                out |= u128::from(self.element(width)) << (i * width);
            }
            *r = out;
        }
        // Equal and opposite operands, for cancellation and comparisons.
        for _ in 0..4 {
            let (to, from) = (self.below(32) as usize, self.below(32) as usize);
            let flip = if self.below(2) == 0 { 0 } else { 0x8000_0000_0000_0000_8000_0000_0000_0000u128 };
            v[to] = v[from] ^ flip ^ u128::from(self.below(3));
        }
        let fpcr = match self.below(4) {
            0 => 0,
            // AHP, DN, FZ, RMode and FZ16.
            _ => self.next() & 0x07c8_0000,
        };
        let fpsr = if self.below(4) == 0 { self.next() & 0x0800_009f } else { 0 };
        let x = core::array::from_fn(|_| match self.below(4) {
            0 => self.element(32),
            1 => self.element(16),
            _ => self.element(64),
        });
        State { v, x, sp: DATA + BASE as u64, fpcr, fpsr, nzcv: self.below(16) << 28 }
    }
}

/// Whether this comparison is about the instruction: it uses the V registers, and needs no address
/// from the PC.
pub fn compared(insn: &Insn) -> bool {
    let feature = insn.feature();
    let vector = !matches!(
        feature,
        Feature::Base
            | Feature::Crc32
            | Feature::Lse
            | Feature::Lrcpc
            | Feature::Lrcpc2
            | Feature::Sb
            | Feature::Lor
            | Feature::PAuth
            | Feature::FlagM
            | Feature::FlagM2
    );
    vector && !matches!(insn.args, Args::Mem { addr: Addr::Literal { .. }, .. })
}

pub fn memory(insn: &Insn) -> bool {
    matches!(insn.args, Args::Mem { .. } | Args::Pair { .. } | Args::Structure { .. })
}

/// The operation, its shape and its sizes: a group of words that differ in operands only.
pub fn group(insn: &Insn) -> String {
    let shape = match insn.args {
        Args::Mem { size, addr, .. } => format!("mem {size:?} {}", kind(addr)),
        Args::Pair { size, addr, .. } => format!("pair {size:?} {}", kind(addr)),
        Args::Structure { size, q, count, lane, addr, .. } => {
            format!("structure {size:?} {count} q={} lane={} {}", q && lane.is_none(), lane.is_some(), kind(addr))
        }
        Args::Fp { size, .. } => format!("fp {size:?}"),
        Args::FpCompare { size, zero, .. } => format!("compare {size:?} zero={zero}"),
        Args::FpCondCompare { size, .. } => format!("conditional compare {size:?}"),
        Args::FpSelect { size, .. } => format!("select {size:?}"),
        Args::FpConvert { from, to, .. } => format!("{from:?} to {to:?}"),
        Args::FpImm { size, .. } => format!("immediate {size:?}"),
        Args::FpInt { sf, size, fbits, top, .. } => format!("general {size:?} sf={sf} fixed={} top={top}", fbits != 0),
        Args::Lane { size, q, sf, .. } => format!("lane {size:?} q={q} sf={sf}"),
        Args::Vec { size, q, scalar, .. } => format!("vector {size:?} q={q} scalar={scalar}"),
        Args::VecImm { size, q, scalar, .. } => format!("vector imm {size:?} q={q} scalar={scalar}"),
        Args::VecElem { size, q, scalar, .. } => format!("by element {size:?} q={q} scalar={scalar}"),
        _ => String::from("other"),
    };
    format!("{} {shape}", insn.op.name())
}

pub fn kind(addr: Addr) -> &'static str {
    match addr {
        Addr::Offset { .. } => "offset",
        Addr::Pre { .. } => "pre",
        Addr::Post { .. } => "post",
        Addr::PostReg { .. } => "post register",
        Addr::Index { .. } => "index",
        Addr::Literal { .. } => "literal",
    }
}

/// The word with its general register fields made ones the harness loads (X0 to X7 or ZR; X1 as a
/// base, X2 as an offset).
pub fn fitted(word: u32) -> Option<u32> {
    let insn = decode(word)?;
    let field = |word: u32, at: u32, n: u32| (word & !(31 << at)) | (n << at);
    let low = |word: u32, at: u32| {
        let n = (word >> at) & 31;
        field(word, at, if n == 31 { 31 } else { n & 7 })
    };
    use Op::*;
    let out = match insn.args {
        Args::FpInt { .. } if matches!(insn.op, Scvtf | Ucvtf | FmovFromGeneral) => low(word, 5),
        Args::FpInt { .. } => low(word, 0),
        Args::Lane { .. } if matches!(insn.op, DupGeneral | InsGeneral) => low(word, 5),
        Args::Lane { .. } if matches!(insn.op, Smov | Umov) => low(word, 0),
        Args::Mem { addr, .. } | Args::Pair { addr, .. } | Args::Structure { addr, .. } => {
            let mut word = field(word, 5, 1);
            if matches!(addr, Addr::Index { .. } | Addr::PostReg { .. }) {
                word = field(word, 16, 2);
            }
            word
        }
        _ => word,
    };
    let again = decode(out)?;
    (group(&again) == group(&insn)).then_some(out)
}

/// The groups, each with one word of it: those of `emu-a64dec`'s corpus of one word per form, and
/// what random words add.
pub fn groups(random: &mut Random) -> BTreeMap<String, u32> {
    let mut found = BTreeMap::new();
    let mut add = |word: u32| {
        let Some(insn) = decode(word) else { return };
        if !compared(&insn) {
            return;
        }
        if let Some(word) = fitted(word) {
            found.entry(group(&insn)).or_insert(word);
        }
    };
    let corpus = include_str!("../../../emu-a64dec/tests/llvm.tsv");
    for line in corpus.lines().filter(|l| !l.starts_with('#')) {
        add(u32::from_str_radix(line.split('\t').next().unwrap_or_default(), 16).expect("a word in hex"));
    }
    for i in 0..4_000_000u32 {
        let raw = random.next() as u32;
        // Data processing has bits 27:25 = 111; loads and stores of vectors 27 and 26, not 25.
        add(if i % 3 == 0 { (raw | 0x0c00_0000) & !0x0200_0000 } else { raw | 0x0e00_0000 });
    }
    found
}

/// A word of the same group with other operands.
pub fn vary(random: &mut Random, word: u32, name: &str) -> u32 {
    for _ in 0..8 {
        let mut mask = random.next() as u32 & 0x001f_ffff;
        if random.below(2) == 0 {
            // Register fields only.
            mask &= 0x001f_03ff;
        }
        let mut candidate = (word & !mask) | (random.next() as u32 & mask);
        if random.below(8) == 0 {
            // The destination is also a source.
            candidate = (candidate & !31) | ((candidate >> 5) & 31);
        }
        let Some(candidate) = fitted(candidate) else { continue };
        if decode(candidate).is_some_and(|insn| compared(&insn) && group(&insn) == name) {
            return candidate;
        }
    }
    word
}

/// The width of the floating point elements an instruction reads, to give it such values.
pub fn element_bits(insn: &Insn) -> Option<u32> {
    let size = match insn.args {
        Args::Fp { size, .. } | Args::FpCompare { size, .. } | Args::FpCondCompare { size, .. } | Args::FpSelect { size, .. } => size,
        Args::FpConvert { from, .. } => from,
        Args::FpInt { size, .. } | Args::Vec { size, .. } | Args::VecImm { size, .. } | Args::VecElem { size, .. } => size,
        _ => return None,
    };
    let bits = 8 * size.bytes();
    match insn.op {
        Op::Fcvtn | Op::Fcvtxn => Some(2 * bits),
        Op::Fmlal | Op::Fmlsl | Op::Fmlal2 | Op::Fmlsl2 => Some(16),
        _ if (16..=64).contains(&bits) => Some(bits),
        _ => None,
    }
}

/// The flags CPUs disagree on. `FJCVTZS` of a denormal that `FPCR.FZ` flushes: an M3 Max clears Z
/// (inexact), as the interpreter does; the CPU of GitHub's macOS runners sets it.
pub fn either(insn: &Insn, before: &State) -> u64 {
    let Insn { op: Op::Fjcvtzs, args: Args::FpInt { rn, .. } } = *insn else { return 0 };
    let value = before.v[usize::from(rn)] as u64;
    let denormal = value << 1 != 0 && value << 1 >> 53 == 0;
    if denormal && before.fpcr & (1 << 24) != 0 { 1 << 30 } else { 0 }
}
