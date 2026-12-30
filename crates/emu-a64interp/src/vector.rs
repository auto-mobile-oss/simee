//! Advanced SIMD on integers: vectors and SIMD scalars, moves between lanes, and the dispatch to
//! `vector_float` and `crypto` (Arm ARM C7).

use emu_a64cpu::{CpuState, Exception};
use emu_a64dec::{Args, Insn, Op, Reg, Size};

use crate::float::{Float, fpsr, unsigned_recip_estimate, unsigned_rsqrt_estimate};
use crate::fp::{set_v, v};
use crate::{Done, Ran, crypto, integer, vector_float};

/// An element of `bits` bits at index `i`.
pub(crate) fn get(value: u128, i: u32, bits: u32) -> u64 {
    value.checked_shr(i.wrapping_mul(bits)).unwrap_or(0) as u64 & (u64::MAX >> (64 - bits))
}

pub(crate) fn put(value: &mut u128, i: u32, bits: u32, element: u64) {
    let at = i.wrapping_mul(bits);
    if at < 128 {
        let mask = u128::from(u64::MAX >> (64 - bits));
        *value = (*value & !(mask << at)) | ((u128::from(element) & mask) << at);
    }
}

/// The same element everywhere.
pub(crate) fn repeat(element: u64, bits: u32) -> u128 {
    let mut out = 0;
    for i in 0..128 / bits {
        put(&mut out, i, bits, element);
    }
    out
}

fn extend(value: u64, bits: u32, signed: bool) -> i128 {
    if signed { i128::from(((value << (64 - bits)) as i64) >> (64 - bits)) } else { i128::from(value) }
}

/// The element as a signed or an unsigned number.
fn number(value: u128, i: u32, bits: u32, signed: bool) -> i128 {
    extend(get(value, i, bits), bits, signed)
}

/// What a vector instruction works on.
#[derive(Clone, Copy)]
pub(crate) struct Operands {
    /// The element's width in bits.
    pub(crate) bits: u32,
    pub(crate) q: bool,
    pub(crate) scalar: bool,
    /// The destination before, and the sources.
    pub(crate) d: u128,
    pub(crate) n: u128,
    pub(crate) m: u128,
    pub(crate) a: u128,
}

impl Operands {
    /// The bits the instruction works on: a whole register or half of it.
    pub(crate) fn width(&self) -> u32 {
        if self.q { 128 } else { 64 }
    }

    /// How many elements it works on.
    pub(crate) fn count(&self) -> u32 {
        if self.scalar { 1 } else { self.width() / self.bits }
    }

    /// Each element of the result from its index.
    pub(crate) fn each(&self, mut f: impl FnMut(u32) -> u64) -> u128 {
        let mut out = 0;
        for i in 0..self.count() {
            put(&mut out, i, self.bits, f(i));
        }
        out
    }

    /// For widening and narrowing: how many wide elements, and where in the narrow register the
    /// elements are (`q` picks the upper half).
    pub(crate) fn halves(&self) -> (u32, u32) {
        if self.scalar {
            (1, 0)
        } else {
            let count = 64 / self.bits;
            (count, if self.q { count } else { 0 })
        }
    }

    /// Writes narrow results: the lower half, or with `q` the upper one beside what was below.
    pub(crate) fn narrow(&self, mut f: impl FnMut(u32) -> u64) -> u128 {
        let (count, _) = self.halves();
        let mut out = 0;
        for i in 0..count {
            put(&mut out, i, self.bits, f(i));
        }
        if self.q && !self.scalar { (self.d & u128::from(u64::MAX)) | out << 64 } else { out }
    }

    /// Writes elements of twice the width.
    pub(crate) fn widen(&self, mut f: impl FnMut(u32, u32) -> u64) -> u128 {
        let (count, part) = self.halves();
        let mut out = 0;
        for i in 0..count {
            put(&mut out, i, 2 * self.bits, f(i, i + part));
        }
        out
    }

    /// Pairs of neighbors: of the first source's elements, then the second's.
    pub(crate) fn pairs(&self, mut f: impl FnMut(u64, u64) -> u64) -> u128 {
        let count = self.count();
        let at = |i: u32| if i < count { get(self.n, i, self.bits) } else { get(self.m, i - count, self.bits) };
        if self.scalar {
            return u128::from(f(get(self.n, 0, self.bits), get(self.n, 1, self.bits)));
        }
        self.each(|i| f(at(2 * i), at(2 * i + 1)))
    }
}

/// The value as an integer of the width, and whether it had to be clamped.
fn clamp(value: i128, bits: u32, signed: bool) -> (u64, bool) {
    let (min, max) = if signed { (-(1i128 << (bits - 1)), (1i128 << (bits - 1)) - 1) } else { (0, (1i128 << bits) - 1) };
    let held = value.clamp(min, max);
    (held as u64, held != value)
}

/// `value << by`, or for a negative `by` a shift right that rounds when `round`. `value` has at
/// most 65 bits. A left shift beyond what a result can hold stays beyond it.
fn shift(value: i128, by: i32, round: bool) -> i128 {
    if by >= 64 {
        value.signum() << 100
    } else if by >= 0 {
        value << by
    } else if round {
        let by = by.unsigned_abs();
        if by > 100 { 0 } else { (value + (1 << (by - 1))) >> by }
    } else {
        value >> by.unsigned_abs().min(127)
    }
}

/// The carryless product.
fn polynomial(a: u64, b: u64) -> u128 {
    (0..64).filter(|i| (b >> i) & 1 != 0).fold(0, |out, i| out ^ (u128::from(a) << i))
}

/// Saturation sets `FPSR.QC`.
struct Saturation(bool);

impl Saturation {
    fn to(&mut self, value: i128, bits: u32, signed: bool) -> u64 {
        let (held, clamped) = clamp(value, bits, signed);
        self.0 |= clamped;
        held
    }
}

pub(crate) fn execute(cpu: &mut CpuState, insn: &Insn) -> Ran {
    use Op::*;
    let op = insn.op;
    if matches!(op, Tbl | Tbx) {
        return table(cpu, insn);
    }
    let (size, q, scalar, rd, rn, rm, ra, imm, rotate) = match insn.args {
        Args::Vec { size, q, scalar, rd, rn, rm, ra } => (size, q, scalar, rd, rn, rm, ra, None, 0),
        Args::VecImm { size, q, scalar, rd, rn, rm, imm } => (size, q, scalar, rd, rn, rm, 0, Some(imm), 0),
        Args::VecElem { size, q, scalar, rd, rn, rm, rotate, .. } => (size, q, scalar, rd, rn, rm, 0, None, rotate),
        Args::Lane { .. } => return lane(cpu, insn),
        _ => return Err(Exception::undefined()),
    };
    let bits = 8 * size.bytes();
    let mut o = Operands { bits, q, scalar, d: v(cpu, rd), n: v(cpu, rn), m: v(cpu, rm), a: v(cpu, ra) };
    if let Args::VecElem { index, .. } = insn.args {
        // The element, or group of elements, that the index names, in every place.
        let group = match op {
            Sdot | Udot | Usdot | Sudot | Bfdot => 32,
            Fcmla => 2 * bits,
            _ => bits,
        };
        o.m = repeat(get(o.m, u32::from(index), group.min(64)), group.min(64));
    }
    let mut float = Float::new(cpu.fp.fpcr);
    let out = if let Some(out) = vector_float::execute(&mut float, op, &o, imm, rotate) {
        out
    } else if let Some(out) = crypto::execute(op, &o, imm) {
        out
    } else {
        let mut saturation = Saturation(false);
        let out = match imm {
            Some(imm) => immediate(op, &o, imm, &mut saturation),
            None => registers(op, &o, &mut saturation),
        };
        if saturation.0 {
            float.flags |= fpsr::QC;
        }
        out.ok_or(Exception::undefined())?
    };
    cpu.fp.fpsr |= float.flags;
    set_v(cpu, rd, out);
    Ok(Done::Next)
}

/// The operations with an immediate: moves of a constant, compares with zero, byte extraction,
/// table lookup and shifts.
fn immediate(op: Op, o: &Operands, imm: u64, saturation: &mut Saturation) -> Option<u128> {
    use Op::*;
    let bits = o.bits;
    let whole = u128::MAX >> (128 - o.width());
    let by = imm as i32;
    Some(match op {
        Movi | Fmov => repeat(imm, bits) & whole,
        Mvni => !repeat(imm, bits) & whole,
        Orr => (o.d | repeat(imm, bits)) & whole,
        Bic => o.d & !repeat(imm, bits) & whole,
        Cmgt | Cmge | Cmeq | Cmle | Cmlt => o.each(|i| {
            let x = number(o.n, i, bits, true);
            let holds = match op {
                Cmgt => x > 0,
                Cmge => x >= 0,
                Cmeq => x == 0,
                Cmle => x <= 0,
                _ => x < 0,
            };
            0u64.wrapping_sub(u64::from(holds))
        }),
        Ext => {
            let from = 8 * (imm as u32 & 15);
            let low = (o.n & whole).checked_shr(from).unwrap_or(0);
            let high = (o.m & whole).checked_shl(o.width() - from.min(o.width())).unwrap_or(0);
            (low | high) & whole
        }
        Sshr | Ushr | Ssra | Usra | Srshr | Urshr | Srsra | Ursra => {
            let signed = matches!(op, Sshr | Ssra | Srshr | Srsra);
            let round = matches!(op, Srshr | Urshr | Srsra | Ursra);
            let add = matches!(op, Ssra | Usra | Srsra | Ursra);
            o.each(|i| {
                let x = shift(number(o.n, i, bits, signed), -by, round) as u64;
                if add { x.wrapping_add(get(o.d, i, bits)) } else { x }
            })
        }
        Shl => o.each(|i| shift(number(o.n, i, bits, false), by, false) as u64),
        Sli => o.each(|i| {
            let keep = !(u64::MAX.checked_shl(imm as u32).unwrap_or(0));
            (get(o.d, i, bits) & keep) | (shift(number(o.n, i, bits, false), by, false) as u64)
        }),
        Sri => o.each(|i| {
            let ones = u64::MAX >> (64 - bits);
            let moved = ones.checked_shr(imm as u32).unwrap_or(0);
            (get(o.d, i, bits) & !moved) | get(o.n, i, bits).checked_shr(imm as u32).unwrap_or(0)
        }),
        Sqshl | Uqshl | Sqshlu => {
            let from = op != Uqshl;
            let to = op == Sqshl;
            o.each(|i| saturation.to(shift(number(o.n, i, bits, from), by, false), bits, to))
        }
        Shrn | Rshrn | Sqshrn | Uqshrn | Sqrshrn | Uqrshrn | Sqshrun | Sqrshrun => {
            let signed = !matches!(op, Uqshrn | Uqrshrn | Shrn | Rshrn);
            let round = matches!(op, Rshrn | Sqrshrn | Uqrshrn | Sqrshrun);
            o.narrow(|i| {
                let x = shift(number(o.n, i, 2 * bits, signed), -by, round);
                match op {
                    Shrn | Rshrn => x as u64,
                    Sqshrn | Sqrshrn => saturation.to(x, bits, true),
                    _ => saturation.to(x, bits, false),
                }
            })
        }
        Sshll | Ushll => o.widen(|_, at| shift(number(o.n, at, bits, op == Sshll), by, false) as u64),
        _ => return None,
    })
}

/// The operations on registers.
fn registers(op: Op, o: &Operands, saturation: &mut Saturation) -> Option<u128> {
    use Op::*;
    let bits = o.bits;
    let whole = u128::MAX >> (128 - o.width());
    let (d, n, m) = (o.d, o.n, o.m);
    let signed = matches!(
        op,
        Shadd
            | Sqadd
            | Srhadd
            | Shsub
            | Sqsub
            | Cmgt
            | Cmge
            | Sshl
            | Sqshl
            | Srshl
            | Sqrshl
            | Smax
            | Smin
            | Sabd
            | Saba
            | Smaxp
            | Sminp
            | Smaxv
            | Sminv
            | Saddlv
            | Saddlp
            | Sadalp
            | Saddl
            | Saddw
            | Ssubl
            | Ssubw
            | Sabal
            | Sabdl
            | Smlal
            | Smlsl
            | Smull
            | Sqdmlal
            | Sqdmlsl
            | Sqdmull
            | Sqdmulh
            | Sqrdmulh
            | Sqrdmlah
            | Sqrdmlsh
            | Addhn
            | Subhn
    );
    // The same element of each source.
    let binary = |f: &mut dyn FnMut(i128, i128, i128) -> u64| {
        o.each(|i| f(number(n, i, bits, signed), number(m, i, bits, signed), number(d, i, bits, signed)))
    };
    let unary = |f: &mut dyn FnMut(i128) -> u64| o.each(|i| f(number(n, i, bits, true)));
    let truth = |holds: bool| 0u64.wrapping_sub(u64::from(holds));
    Some(match op {
        And => n & m & whole,
        Bic => n & !m & whole,
        Orr => (n | m) & whole,
        Orn => (n | !m) & whole,
        Eor => (n ^ m) & whole,
        Bsl => (m ^ ((m ^ n) & d)) & whole,
        Bit => (d ^ ((d ^ n) & m)) & whole,
        Bif => (d ^ ((d ^ n) & !m)) & whole,
        Not => !n & whole,
        Add => binary(&mut |a, b, _| (a + b) as u64),
        Sub => binary(&mut |a, b, _| (a - b) as u64),
        Shadd | Uhadd => binary(&mut |a, b, _| ((a + b) >> 1) as u64),
        Shsub | Uhsub => binary(&mut |a, b, _| ((a - b) >> 1) as u64),
        Srhadd | Urhadd => binary(&mut |a, b, _| ((a + b + 1) >> 1) as u64),
        Sqadd | Uqadd => binary(&mut |a, b, _| saturation.to(a + b, bits, signed)),
        Sqsub | Uqsub => binary(&mut |a, b, _| saturation.to(a - b, bits, signed)),
        Suqadd => o.each(|i| saturation.to(number(d, i, bits, true) + number(n, i, bits, false), bits, true)),
        Usqadd => o.each(|i| saturation.to(number(d, i, bits, false) + number(n, i, bits, true), bits, false)),
        Cmgt => binary(&mut |a, b, _| truth(a > b)),
        Cmge => binary(&mut |a, b, _| truth(a >= b)),
        Cmhi => binary(&mut |a, b, _| truth(a > b)),
        Cmhs => binary(&mut |a, b, _| truth(a >= b)),
        Cmeq => binary(&mut |a, b, _| truth(a == b)),
        Cmtst => binary(&mut |a, b, _| truth(a & b != 0)),
        Sshl | Ushl | Sqshl | Uqshl | Srshl | Urshl | Sqrshl | Uqrshl => {
            let round = matches!(op, Srshl | Urshl | Sqrshl | Uqrshl);
            let saturates = matches!(op, Sqshl | Uqshl | Sqrshl | Uqrshl);
            binary(&mut |a, b, _| {
                // The shift is the second source's lowest byte, signed.
                let x = shift(a, i32::from(b as u8 as i8), round);
                if saturates { saturation.to(x, bits, signed) } else { x as u64 }
            })
        }
        Smax | Umax => binary(&mut |a, b, _| a.max(b) as u64),
        Smin | Umin => binary(&mut |a, b, _| a.min(b) as u64),
        Sabd | Uabd => binary(&mut |a, b, _| (a - b).unsigned_abs() as u64),
        Saba | Uaba => binary(&mut |a, b, c| (c + (a - b).abs()) as u64),
        Mul => binary(&mut |a, b, _| a.wrapping_mul(b) as u64),
        Mla => binary(&mut |a, b, c| c.wrapping_add(a.wrapping_mul(b)) as u64),
        Mls => binary(&mut |a, b, c| c.wrapping_sub(a.wrapping_mul(b)) as u64),
        Pmul => o.each(|i| polynomial(get(n, i, bits), get(m, i, bits)) as u64),
        Sqdmulh | Sqrdmulh => {
            let round = if op == Sqrdmulh { 1i128 << (bits - 1) } else { 0 };
            binary(&mut |a, b, _| saturation.to((2 * a * b + round) >> bits, bits, true))
        }
        Sqrdmlah | Sqrdmlsh => binary(&mut |a, b, c| {
            let product = if op == Sqrdmlah { 2 * a * b } else { -2 * a * b };
            saturation.to(((c << bits) + product + (1 << (bits - 1))) >> bits, bits, true)
        }),
        Abs => unary(&mut |x| x.unsigned_abs() as u64),
        Neg => unary(&mut |x| (-x) as u64),
        Sqabs => unary(&mut |x| saturation.to(x.abs(), bits, true)),
        Sqneg => unary(&mut |x| saturation.to(-x, bits, true)),
        Cnt => o.each(|i| u64::from(get(n, i, bits).count_ones())),
        Clz => o.each(|i| u64::from(get(n, i, bits).leading_zeros() - (64 - bits))),
        Cls => unary(&mut |x| {
            let differ = ((x ^ (x >> 1)) as u64) & (u64::MAX >> (64 - bits));
            u64::from(differ.leading_zeros() - (64 - bits)).saturating_sub(1)
        }),
        Rbit => o.each(|i| get(n, i, bits).reverse_bits() >> (64 - bits)),
        // The elements in reverse order within each group of 16, 32 or 64 bits.
        Rev16 | Rev32 | Rev64 => {
            let group = match op {
                Rev16 => 16,
                Rev32 => 32,
                _ => 64,
            };
            let each = group / bits.min(group);
            o.each(|i| get(n, i ^ (each - 1), bits))
        }
        Urecpe => o.each(|i| u64::from(unsigned_recip_estimate(get(n, i, bits) as u32))),
        Ursqrte => o.each(|i| u64::from(unsigned_rsqrt_estimate(get(n, i, bits) as u32))),
        Addp => o.pairs(|a, b| a.wrapping_add(b)),
        Smaxp | Umaxp | Sminp | Uminp => o.pairs(|a, b| {
            let (a, b) = (extend(a, bits, signed), extend(b, bits, signed));
            if matches!(op, Smaxp | Umaxp) { a.max(b) as u64 } else { a.min(b) as u64 }
        }),
        Addv | Saddlv | Uaddlv | Smaxv | Umaxv | Sminv | Uminv => {
            let all = (0..o.count()).map(|i| number(n, i, bits, signed));
            let (value, width) = match op {
                Addv => (all.sum::<i128>(), bits),
                Saddlv | Uaddlv => (all.sum::<i128>(), 2 * bits),
                Smaxv | Umaxv => (all.max().unwrap_or(0), bits),
                _ => (all.min().unwrap_or(0), bits),
            };
            u128::from(value as u64) & (u128::MAX >> (128 - width))
        }
        Saddlp | Uaddlp | Sadalp | Uadalp => {
            let mut out = 0;
            for i in 0..o.width() / (2 * bits) {
                let mut sum = number(n, 2 * i, bits, signed) + number(n, 2 * i + 1, bits, signed);
                if matches!(op, Sadalp | Uadalp) {
                    sum += i128::from(get(d, i, 2 * bits));
                }
                put(&mut out, i, 2 * bits, sum as u64);
            }
            out
        }
        Saddl | Uaddl | Ssubl | Usubl | Sabal | Uabal | Sabdl | Uabdl | Smlal | Umlal | Smlsl | Umlsl | Smull | Umull => {
            o.widen(|i, at| {
                let (a, b) = (number(n, at, bits, signed), number(m, at, bits, signed));
                let before = i128::from(get(d, i, 2 * bits));
                (match op {
                    Saddl | Uaddl => a + b,
                    Ssubl | Usubl => a - b,
                    Sabal | Uabal => before + (a - b).abs(),
                    Sabdl | Uabdl => (a - b).abs(),
                    Smlal | Umlal => before.wrapping_add(a.wrapping_mul(b)),
                    Smlsl | Umlsl => before.wrapping_sub(a.wrapping_mul(b)),
                    _ => a.wrapping_mul(b),
                }) as u64
            })
        }
        Sqdmull | Sqdmlal | Sqdmlsl => o.widen(|i, at| {
            let product = 2 * number(n, at, bits, true) * number(m, at, bits, true);
            let product = extend(saturation.to(product, 2 * bits, true), 2 * bits, true);
            let before = number(d, i, 2 * bits, true);
            match op {
                Sqdmull => product as u64,
                Sqdmlal => saturation.to(before + product, 2 * bits, true),
                _ => saturation.to(before - product, 2 * bits, true),
            }
        }),
        Saddw | Uaddw | Ssubw | Usubw => o.widen(|i, at| {
            let (a, b) = (get(n, i, 2 * bits), number(m, at, bits, signed) as u64);
            if matches!(op, Saddw | Uaddw) { a.wrapping_add(b) } else { a.wrapping_sub(b) }
        }),
        Addhn | Raddhn | Subhn | Rsubhn => o.narrow(|i| {
            let (a, b) = (get(n, i, 2 * bits), get(m, i, 2 * bits));
            let sum = if matches!(op, Addhn | Raddhn) { a.wrapping_add(b) } else { a.wrapping_sub(b) };
            let round = if matches!(op, Raddhn | Rsubhn) { 1 << (bits - 1) } else { 0 };
            (sum.wrapping_add(round) & (u64::MAX >> (64 - 2 * bits))) >> bits
        }),
        Xtn => o.narrow(|i| get(n, i, 2 * bits)),
        Sqxtn => o.narrow(|i| saturation.to(number(n, i, 2 * bits, true), bits, true)),
        Uqxtn => o.narrow(|i| saturation.to(number(n, i, 2 * bits, false), bits, false)),
        Sqxtun => o.narrow(|i| saturation.to(number(n, i, 2 * bits, true), bits, false)),
        Shll => o.widen(|_, at| get(n, at, bits) << bits),
        // PMULL of one 64-bit element, or of bytes into halfwords.
        Pmull if bits == 64 => polynomial(get(n, u32::from(o.q), 64), get(m, u32::from(o.q), 64)),
        Pmull => o.widen(|_, at| polynomial(get(n, at, bits), get(m, at, bits)) as u64),
        Sdot | Udot | Usdot | Sudot => {
            let (first, second) = (matches!(op, Sdot | Sudot), matches!(op, Sdot | Usdot));
            let mut out = 0;
            for i in 0..o.width() / 32 {
                let sum: i128 = (4 * i..4 * i + 4).map(|j| number(n, j, 8, first) * number(m, j, 8, second)).sum();
                put(&mut out, i, 32, (i128::from(get(d, i, 32)) + sum) as u64);
            }
            out
        }
        // Each 32-bit element of a 2x2 result from a row of 8 bytes and a column of 8.
        Smmla | Ummla | Usmmla => {
            let (first, second) = (op == Smmla, op != Ummla);
            let mut out = 0;
            for i in 0..4 {
                let (row, column) = (8 * (i / 2), 8 * (i % 2));
                let sum: i128 = (0..8).map(|k| number(n, row + k, 8, first) * number(m, column + k, 8, second)).sum();
                put(&mut out, i, 32, (i128::from(get(d, i, 32)) + sum) as u64);
            }
            out
        }
        Zip1 | Zip2 => {
            let half = o.count() / 2;
            let from = if op == Zip2 { half } else { 0 };
            o.each(|i| get(if i % 2 == 0 { n } else { m }, from + i / 2, bits))
        }
        Uzp1 | Uzp2 => {
            let count = o.count();
            o.each(|i| {
                let at = 2 * i + u32::from(op == Uzp2);
                if at < count { get(n, at, bits) } else { get(m, at - count, bits) }
            })
        }
        Trn1 | Trn2 => o.each(|i| get(if i % 2 == 0 { n } else { m }, (i & !1) + u32::from(op == Trn2), bits)),
        _ => return None,
    })
}

/// `TBL` and `TBX`, which read up to four registers.
fn table(cpu: &mut CpuState, insn: &Insn) -> Ran {
    let Args::VecImm { q, rd, rn, rm, imm, .. } = insn.args else { return Err(Exception::undefined()) };
    let (index, mut out) = (v(cpu, rm), if insn.op == Op::Tbx { v(cpu, rd) } else { 0 });
    let count = if q { 16 } else { 8 };
    for i in 0..count {
        let at = get(index, i, 8) as u32;
        if u64::from(at) < 16 * imm {
            let register = v(cpu, rn.wrapping_add((at / 16) as u8));
            put(&mut out, i, 8, get(register, at % 16, 8));
        }
    }
    set_v(cpu, rd, out & (u128::MAX >> (128 - 8 * count)));
    Ok(Done::Next)
}

/// `DUP`, `INS`, `SMOV` and `UMOV`.
fn lane(cpu: &mut CpuState, insn: &Insn) -> Ran {
    use Op::*;
    let Args::Lane { size, q, sf, rd, rn, index, index2 } = insn.args else { return Err(Exception::undefined()) };
    let bits = 8 * size.bytes();
    let (index, index2) = (u32::from(index), u32::from(index2));
    let whole = u128::MAX >> (if q { 0 } else { 64 });
    let general = Reg::zr(u32::from(rn));
    match insn.op {
        Dup => {
            let value = repeat(get(v(cpu, rn), index, bits), bits) & whole;
            set_v(cpu, rd, value);
        }
        DupScalar => {
            let value = u128::from(get(v(cpu, rn), index, bits));
            set_v(cpu, rd, value);
        }
        DupGeneral => {
            let element = integer::read(cpu, size == Size::D, general) & (u64::MAX >> (64 - bits));
            set_v(cpu, rd, repeat(element, bits) & whole);
        }
        InsGeneral => {
            let element = integer::read(cpu, size == Size::D, general);
            let mut value = v(cpu, rd);
            put(&mut value, index, bits, element);
            set_v(cpu, rd, value);
        }
        InsElement => {
            let element = get(v(cpu, rn), index2, bits);
            let mut value = v(cpu, rd);
            put(&mut value, index, bits, element);
            set_v(cpu, rd, value);
        }
        Smov | Umov => {
            let element = get(v(cpu, rn), index, bits);
            let value = extend(element, bits, insn.op == Smov) as u64;
            integer::write(cpu, sf, Reg::zr(u32::from(rd)), value);
        }
        _ => return Err(Exception::undefined()),
    }
    Ok(Done::Next)
}
