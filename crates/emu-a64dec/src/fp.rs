//! Scalar floating point. Advanced SIMD shares its part of the encoding space and is in `simd`.

use crate::{Args, Cond, Insn, Op, Size, bit, bits, simd};

/// Bits 27:25 are 111.
pub(crate) fn decode(w: u32) -> Option<Insn> {
    // FP has bit 28 set and bit 30 clear; with bit 30 it is SIMD on a scalar.
    if bit(w, 28) && !bit(w, 30) { scalar(w) } else { simd::decode(w) }
}

/// The precision a `type` field names.
fn precision(ty: u32) -> Option<Size> {
    match ty {
        0 => Some(Size::S),
        1 => Some(Size::D),
        3 => Some(Size::H),
        _ => None,
    }
}

/// An 8-bit floating point immediate as the bits of a number of precision `size`.
pub(crate) fn expand(imm8: u32, size: Size) -> u64 {
    let (exponent, fraction) = match size {
        Size::H => (5, 10),
        Size::S => (8, 23),
        _ => (11, 52),
    };
    let imm = u64::from(imm8);
    let sign = imm >> 7;
    let b6 = (imm >> 6) & 1;
    // NOT(b6), b6 repeated, then bits 5 and 4.
    let repeated = if b6 == 1 { (1u64 << (exponent - 3)) - 1 } else { 0 };
    let e = (b6 ^ 1) << (exponent - 1) | repeated << 2 | (imm >> 4) & 3;
    sign << (exponent + fraction) | e << fraction | (imm & 15) << (fraction - 4)
}

fn scalar(w: u32) -> Option<Insn> {
    let sf = bit(w, 31);
    let ty = bits(w, 23, 22);
    let (rm, rn, rd) = (bits(w, 20, 16) as u8, bits(w, 9, 5) as u8, bits(w, 4, 0) as u8);
    if bit(w, 29) {
        return None;
    }
    let cond = Cond(bits(w, 15, 12) as u8);
    if bit(w, 24) {
        // Three sources.
        let size = precision(ty)?;
        if sf {
            return None;
        }
        let op = [Op::Fmadd, Op::Fmsub, Op::Fnmadd, Op::Fnmsub][(bits(w, 21, 21) * 2 + bits(w, 15, 15)) as usize];
        return Some(Insn::new(op, Args::Fp { size, rd, rn, rm, ra: bits(w, 14, 10) as u8 }));
    }
    if !bit(w, 21) {
        return fixed(w);
    }
    if bits(w, 15, 10) == 0 {
        return integer(w);
    }
    if sf {
        return None;
    }
    let size = precision(ty)?;
    match bits(w, 11, 10) {
        1 => {
            let op = if bit(w, 4) { Op::Fccmpe } else { Op::Fccmp };
            Some(Insn::new(op, Args::FpCondCompare { size, rn, rm, nzcv: bits(w, 3, 0) as u8, cond }))
        }
        2 => {
            let op = [Op::Fmul, Op::Fdiv, Op::Fadd, Op::Fsub, Op::Fmax, Op::Fmin, Op::Fmaxnm, Op::Fminnm, Op::Fnmul]
                .get(bits(w, 15, 12) as usize)?;
            Some(Insn::new(*op, Args::Fp { size, rd, rn, rm, ra: 0 }))
        }
        3 => Some(Insn::new(Op::Fcsel, Args::FpSelect { size, rd, rn, rm, cond })),
        _ if bits(w, 14, 10) == 0b10000 => one_source(bits(w, 20, 15), size, rd, rn),
        _ if bits(w, 13, 10) == 0b1000 => {
            if bits(w, 15, 14) != 0 || bits(w, 2, 0) != 0 {
                return None;
            }
            let op = if bit(w, 4) { Op::Fcmpe } else { Op::Fcmp };
            let zero = bit(w, 3);
            Some(Insn::new(op, Args::FpCompare { size, rn, rm: if zero { 0 } else { rm }, zero }))
        }
        _ if bits(w, 12, 10) == 0b100 && rn == 0 => {
            Some(Insn::new(Op::Fmov, Args::FpImm { size, rd, bits: expand(bits(w, 20, 13), size) }))
        }
        _ => None,
    }
}

fn one_source(opcode: u32, size: Size, rd: u8, rn: u8) -> Option<Insn> {
    let same = |op| Some(Insn::new(op, Args::Fp { size, rd, rn, rm: 0, ra: 0 }));
    let to = |to| (to != size).then_some(Insn::new(Op::Fcvt, Args::FpConvert { from: size, to, rd, rn }));
    match opcode {
        0 => same(Op::Fmov),
        1 => same(Op::Fabs),
        2 => same(Op::Fneg),
        3 => same(Op::Fsqrt),
        4 => to(Size::S),
        5 => to(Size::D),
        6 if size == Size::D => Some(Insn::new(Op::Bfcvt, Args::FpConvert { from: Size::S, to: Size::H, rd, rn })),
        7 => to(Size::H),
        8 => same(Op::Frintn),
        9 => same(Op::Frintp),
        10 => same(Op::Frintm),
        11 => same(Op::Frintz),
        12 => same(Op::Frinta),
        14 => same(Op::Frintx),
        15 => same(Op::Frinti),
        16 if size != Size::H => same(Op::Frint32z),
        17 if size != Size::H => same(Op::Frint32x),
        18 if size != Size::H => same(Op::Frint64z),
        19 if size != Size::H => same(Op::Frint64x),
        _ => None,
    }
}

/// Between floating point and fixed point in a general register.
fn fixed(w: u32) -> Option<Insn> {
    let sf = bit(w, 31);
    let size = precision(bits(w, 23, 22))?;
    let scale = bits(w, 15, 10);
    if !sf && scale < 32 {
        return None;
    }
    let op = match (bits(w, 20, 19), bits(w, 18, 16)) {
        (0, 2) => Op::Scvtf,
        (0, 3) => Op::Ucvtf,
        (3, 0) => Op::Fcvtzs,
        (3, 1) => Op::Fcvtzu,
        _ => return None,
    };
    let args = Args::FpInt { sf, size, rd: bits(w, 4, 0) as u8, rn: bits(w, 9, 5) as u8, fbits: (64 - scale) as u8, top: false };
    Some(Insn::new(op, args))
}

/// Between floating point and integers in a general register.
fn integer(w: u32) -> Option<Insn> {
    let sf = bit(w, 31);
    let (ty, rmode, opcode) = (bits(w, 23, 22), bits(w, 20, 19), bits(w, 18, 16));
    let (rn, rd) = (bits(w, 9, 5) as u8, bits(w, 4, 0) as u8);
    let make = |op, size, top| Some(Insn::new(op, Args::FpInt { sf, size, rd, rn, fbits: 0, top }));
    // The upper half of a 128-bit register.
    if ty == 2 {
        return match (sf, rmode, opcode) {
            (true, 1, 6) => make(Op::FmovToGeneral, Size::D, true),
            (true, 1, 7) => make(Op::FmovFromGeneral, Size::D, true),
            _ => None,
        };
    }
    let size = precision(ty)?;
    let op = match (rmode, opcode) {
        (0, 0) => Op::Fcvtns,
        (0, 1) => Op::Fcvtnu,
        (0, 2) => Op::Scvtf,
        (0, 3) => Op::Ucvtf,
        (0, 4) => Op::Fcvtas,
        (0, 5) => Op::Fcvtau,
        // A move takes a register of its own width, or half precision.
        (0, 6) if size == Size::H || sf == (size == Size::D) => Op::FmovToGeneral,
        (0, 7) if size == Size::H || sf == (size == Size::D) => Op::FmovFromGeneral,
        (1, 0) => Op::Fcvtps,
        (1, 1) => Op::Fcvtpu,
        (2, 0) => Op::Fcvtms,
        (2, 1) => Op::Fcvtmu,
        (3, 0) => Op::Fcvtzs,
        (3, 1) => Op::Fcvtzu,
        (3, 6) if !sf && size == Size::D => Op::Fjcvtzs,
        _ => return None,
    };
    make(op, size, false)
}
