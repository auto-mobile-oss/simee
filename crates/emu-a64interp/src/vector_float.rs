//! Advanced SIMD on floating point and BFloat16 numbers, the conversions among them.

use emu_a64dec::Op;

use crate::float::{BFLOAT, DOUBLE, Float, Format, HALF, Rounding, SINGLE, bfloat};
use crate::fp::{binary, conversion, unary};
use crate::vector::{Operands, get, put};

fn all(holds: bool) -> u64 {
    0u64.wrapping_sub(u64::from(holds))
}

/// The format of elements of a width.
fn format(bits: u32) -> Format {
    match bits {
        16 => HALF,
        32 => SINGLE,
        _ => DOUBLE,
    }
}

/// `Reduce`: the elements combined as a balanced tree, which NaNs can tell from a chain.
fn reduce(float: &mut Float, op: Op, f: Format, values: &[u64]) -> u64 {
    match values {
        [] => 0,
        [one] => *one,
        _ => {
            let (low, high) = values.split_at(values.len() / 2);
            let (a, b) = (reduce(float, op, f, low), reduce(float, op, f, high));
            binary(float, op, f, a, b).unwrap_or(0)
        }
    }
}

/// The instruction's result, or `None` when it isn't one of these. `imm` is a compare's zero, a
/// fixed point position or `FCMLA`'s rotation; `rotate` that of `FCMLA` by element.
pub(crate) fn execute(float: &mut Float, op: Op, o: &Operands, imm: Option<u64>, rotate: u16) -> Option<u128> {
    use Op::*;
    let bits = o.bits;
    let (d, n, m) = (o.d, o.n, o.m);
    Some(match op {
        Fadd | Fsub | Fmul | Fmulx | Fdiv | Fmax | Fmin | Fmaxnm | Fminnm | Fabd | Frecps | Frsqrts => {
            let f = format(bits);
            o.each(|i| binary(float, op, f, get(n, i, bits), get(m, i, bits)).unwrap_or(0))
        }
        Faddp | Fmaxp | Fminp | Fmaxnmp | Fminnmp => {
            let f = format(bits);
            o.pairs(|a, b| binary(float, op, f, a, b).unwrap_or(0))
        }
        Fmaxv | Fminv | Fmaxnmv | Fminnmv => {
            let mut values = [0; 8];
            let count = o.count().min(8) as usize;
            for (i, value) in values.iter_mut().enumerate().take(count) {
                *value = get(n, i as u32, bits);
            }
            u128::from(reduce(float, op, format(bits), &values[..count]))
        }
        Fmla | Fmls => {
            let f = format(bits);
            o.each(|i| {
                let a = get(n, i, bits);
                let a = if op == Fmls { f.neg(a) } else { a };
                float.mul_add(f, get(d, i, bits), a, get(m, i, bits))
            })
        }
        Fcmeq | Fcmge | Fcmgt | Fcmle | Fcmlt | Facge | Facgt => {
            let f = format(bits);
            o.each(|i| {
                let a = get(n, i, bits);
                let b = if imm.is_some() { 0 } else { get(m, i, bits) };
                all(match op {
                    Fcmeq => float.equal(f, a, b),
                    Fcmge => float.greater_or_equal(f, a, b),
                    Fcmgt => float.greater(f, a, b),
                    Fcmle => float.greater_or_equal(f, b, a),
                    Fcmlt => float.greater(f, b, a),
                    Facge => float.greater_or_equal(f, f.abs(a), f.abs(b)),
                    _ => float.greater(f, f.abs(a), f.abs(b)),
                })
            })
        }
        Fabs | Fneg | Fsqrt | Frintn | Frintp | Frintm | Frintz | Frinta | Frintx | Frinti | Frint32z | Frint32x | Frint64z | Frint64x
        | Frecpe | Frsqrte | Frecpx => {
            let f = format(bits);
            o.each(|i| unary(float, op, f, get(n, i, bits)).unwrap_or(0))
        }
        Scvtf | Ucvtf => {
            let f = format(bits);
            let fbits = imm.unwrap_or(0) as u32;
            o.each(|i| float.fixed_to_float(f, get(n, i, bits), fbits, bits, op == Ucvtf))
        }
        Fcvtns | Fcvtnu | Fcvtps | Fcvtpu | Fcvtms | Fcvtmu | Fcvtzs | Fcvtzu | Fcvtas | Fcvtau => {
            let f = format(bits);
            let fbits = imm.unwrap_or(0) as u32;
            let (rounding, unsigned) = conversion(op)?;
            o.each(|i| float.float_to_fixed(f, get(n, i, bits), fbits, bits, unsigned, rounding))
        }
        // `bits` is the narrow side.
        Fcvtl => {
            let (from, to) = (format(bits), format(2 * bits));
            let mode = float.mode();
            o.widen(|_, at| float.convert(from, to, get(n, at, bits), mode))
        }
        Fcvtn | Fcvtxn => {
            let (from, to) = (format(2 * bits), format(bits));
            let mode = if op == Fcvtxn { Rounding::Odd } else { float.mode() };
            o.narrow(|i| float.convert(from, to, get(n, i, 2 * bits), mode))
        }
        Bfcvtn => o.narrow(|i| float.convert_bfloat(get(n, i, 32))),
        // Half precision factors into single precision sums, from the lower or upper half of the
        // part of the register the instruction uses.
        Fmlal | Fmlsl | Fmlal2 | Fmlsl2 => {
            let lanes = o.width() / 32;
            let from = if matches!(op, Fmlal2 | Fmlsl2) { lanes } else { 0 };
            let mut out = 0;
            for i in 0..lanes {
                let a = get(n, from + i, 16);
                let a = if matches!(op, Fmlsl | Fmlsl2) { HALF.neg(a) } else { a };
                put(&mut out, i, 32, float.mul_add_long(get(d, i, 32), a, get(m, from + i, 16)));
            }
            out
        }
        Fcadd => {
            let f = format(bits);
            let turn = imm.unwrap_or(90);
            o.each(|i| {
                let other = get(m, i ^ 1, bits);
                // Rotated by 90: minus the imaginary part, plus the real one; by 270 the reverse.
                let other = if (i % 2 == 0) == (turn == 90) { f.neg(other) } else { other };
                float.add(f, get(n, i, bits), other)
            })
        }
        Fcmla => {
            let f = format(bits);
            let turn = imm.unwrap_or(u64::from(rotate));
            o.each(|i| {
                let (pair, imaginary) = (i & !1, i % 2);
                // Which part of the first source multiplies, and which of the second with what
                // sign.
                let a = get(n, pair + u32::from(turn == 90 || turn == 270), bits);
                let second = u32::from(turn == 90 || turn == 270) ^ imaginary;
                let b = get(m, pair + second, bits);
                let negate = match turn {
                    0 => false,
                    90 => imaginary == 0,
                    180 => true,
                    _ => imaginary == 1,
                };
                let b = if negate { f.neg(b) } else { b };
                float.mul_add(f, get(d, i, bits), a, b)
            })
        }
        Bfdot => {
            let mut out = 0;
            let pair = |value: u128, i: u32| [get(value, 2 * i, 16) as u16, get(value, 2 * i + 1, 16) as u16];
            for i in 0..o.width() / 32 {
                put(&mut out, i, 32, u64::from(bfloat::dot_add(get(d, i, 32) as u32, pair(n, i), pair(m, i))));
            }
            out
        }
        Bfmmla => {
            let mut out = 0;
            for i in 0..4 {
                let (row, column) = (4 * (i / 2), 4 * (i % 2));
                let sum = [0, 2].into_iter().fold(get(d, i, 32) as u32, |sum, k| {
                    let a = [get(n, row + k, 16) as u16, get(n, row + k + 1, 16) as u16];
                    let b = [get(m, column + k, 16) as u16, get(m, column + k + 1, 16) as u16];
                    bfloat::dot_add(sum, a, b)
                });
                put(&mut out, i, 32, u64::from(sum));
            }
            out
        }
        // The bottom or the top halfword of each word, as single precision.
        Bfmlalb | Bfmlalt => {
            let top = u32::from(op == Bfmlalt);
            let mut out = 0;
            for i in 0..4 {
                let widen = |value: u128| get(value, 2 * i + top, 16) << (SINGLE.fraction - BFLOAT.fraction);
                put(&mut out, i, 32, float.mul_add(SINGLE, get(d, i, 32), widen(n), widen(m)));
            }
            out
        }
        _ => return None,
    })
}
