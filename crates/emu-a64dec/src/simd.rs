//! Advanced SIMD, on vectors and on scalars, and the cryptographic instructions.

use crate::{Args, Insn, Op, Size, bit, bits, fp};

/// The fields most of these share.
#[derive(Clone, Copy)]
struct Fields {
    w: u32,
    q: bool,
    u: bool,
    scalar: bool,
    size: u32,
    rm: u8,
    rn: u8,
    rd: u8,
}

impl Fields {
    /// `s` with U clear, `u` with it set.
    fn pick<T>(&self, s: T, u: T) -> T {
        if self.u { u } else { s }
    }

    fn element(&self) -> Size {
        Size::from_log2(self.size)
    }

    fn vec(&self, op: Op, size: Size) -> Option<Insn> {
        let Fields { q, scalar, rd, rn, rm, .. } = *self;
        Some(Insn::new(op, Args::Vec { size, q, scalar, rd, rn, rm, ra: 0 }))
    }

    /// A one source operation.
    fn unary(&self, op: Op, size: Size) -> Option<Insn> {
        Fields { rm: 0, ..*self }.vec(op, size)
    }

    fn imm(&self, op: Op, size: Size, imm: u64) -> Option<Insn> {
        let Fields { q, scalar, rd, rn, .. } = *self;
        Some(Insn::new(op, Args::VecImm { size, q, scalar, rd, rn, rm: 0, imm }))
    }

    /// A 64-bit element needs the whole register.
    fn whole_for_d(&self) -> bool {
        self.scalar || self.q || self.size != 3
    }
}

pub(crate) fn decode(w: u32) -> Option<Insn> {
    if bits(w, 31, 24) == 0xce {
        return sha3(w);
    }
    // Bit 28 with bit 30: on a scalar.
    let scalar = bit(w, 28);
    if bit(w, 31) || (scalar && !bit(w, 30)) {
        return None;
    }
    let f = Fields {
        w,
        q: bit(w, 30),
        u: bit(w, 29),
        scalar,
        size: bits(w, 23, 22),
        rm: bits(w, 20, 16) as u8,
        rn: bits(w, 9, 5) as u8,
        rd: bits(w, 4, 0) as u8,
    };
    // A scalar has no upper half; the SQDMULL family and narrowing keep Q clear.
    let f = if scalar { Fields { q: false, ..f } } else { f };
    if bit(w, 24) {
        if !bit(w, 10) {
            return by_element(f);
        }
        if bit(w, 23) {
            return None;
        }
        return match bits(w, 22, 19) {
            0 if !scalar => modified_immediate(f),
            0 => None,
            immh => shift(f, immh),
        };
    }
    if bit(w, 21) {
        return match (bits(w, 11, 10), bits(w, 20, 17)) {
            (1 | 3, _) => three_same(f, bits(w, 15, 11)),
            (0, _) => three_different(f),
            (2, 0) => two_register(f),
            (2, 8) if f.scalar => pairwise(f),
            (2, 8) => across(f),
            (2, 4) if !scalar => aes(f),
            (2, 4) => sha_two(f),
            // FP16's two register operations.
            (2, 12) if f.size & 1 == 1 => two_register_half(f),
            _ => None,
        };
    }
    if bit(w, 15) {
        return if bit(w, 10) { three_extra(f) } else { None };
    }
    if bit(w, 10) {
        return match f.size {
            0 => copy(f),
            // FP16's three register operations.
            1 | 3 if !bit(w, 14) => three_same_half(f),
            _ => None,
        };
    }
    if scalar {
        return if f.size == 0 && !f.u && bits(w, 11, 10) == 0 { sha_three(Fields { q: bit(w, 30), ..f }) } else { None };
    }
    if f.u {
        // EXT.
        let index = bits(w, 14, 11);
        if f.size != 0 || (!f.q && index >= 8) {
            return None;
        }
        let Fields { q, rd, rn, rm, .. } = f;
        return Some(Insn::new(Op::Ext, Args::VecImm { size: Size::B, q, scalar: false, rd, rn, rm, imm: u64::from(index) }));
    }
    match bits(w, 11, 10) {
        0 if f.size == 0 => {
            // TBL and TBX with 1 to 4 table registers.
            let op = if bit(w, 12) { Op::Tbx } else { Op::Tbl };
            let Fields { q, rd, rn, rm, .. } = f;
            let len = u64::from(bits(w, 14, 13)) + 1;
            Some(Insn::new(op, Args::VecImm { size: Size::B, q, scalar: false, rd, rn, rm, imm: len }))
        }
        2 => {
            let op = match bits(w, 14, 12) {
                1 => Op::Uzp1,
                2 => Op::Trn1,
                3 => Op::Zip1,
                5 => Op::Uzp2,
                6 => Op::Trn2,
                7 => Op::Zip2,
                _ => return None,
            };
            if !f.whole_for_d() {
                return None;
            }
            f.vec(op, f.element())
        }
        _ => None,
    }
}

fn three_same(f: Fields, opcode: u32) -> Option<Insn> {
    if opcode >= 0b11000 {
        return three_same_float(f, opcode, f.size >> 1, Size::from_log2(2 + (f.size & 1)));
    }
    if opcode == 0b00011 {
        if f.scalar {
            return None;
        }
        let op = f.pick([Op::And, Op::Bic, Op::Orr, Op::Orn], [Op::Eor, Op::Bsl, Op::Bit, Op::Bif])[f.size as usize];
        return f.vec(op, Size::B);
    }
    let size = f.size;
    // Which sizes it has as a vector, and whether there is a scalar form and of which sizes.
    let (op, vector, scalar) = match opcode {
        0 => (f.pick(Op::Shadd, Op::Uhadd), size != 3, false),
        1 => (f.pick(Op::Sqadd, Op::Uqadd), true, true),
        2 => (f.pick(Op::Srhadd, Op::Urhadd), size != 3, false),
        4 => (f.pick(Op::Shsub, Op::Uhsub), size != 3, false),
        5 => (f.pick(Op::Sqsub, Op::Uqsub), true, true),
        6 => (f.pick(Op::Cmgt, Op::Cmhi), true, size == 3),
        7 => (f.pick(Op::Cmge, Op::Cmhs), true, size == 3),
        8 => (f.pick(Op::Sshl, Op::Ushl), true, size == 3),
        9 => (f.pick(Op::Sqshl, Op::Uqshl), true, true),
        10 => (f.pick(Op::Srshl, Op::Urshl), true, size == 3),
        11 => (f.pick(Op::Sqrshl, Op::Uqrshl), true, true),
        12 => (f.pick(Op::Smax, Op::Umax), size != 3, false),
        13 => (f.pick(Op::Smin, Op::Umin), size != 3, false),
        14 => (f.pick(Op::Sabd, Op::Uabd), size != 3, false),
        15 => (f.pick(Op::Saba, Op::Uaba), size != 3, false),
        16 => (f.pick(Op::Add, Op::Sub), true, size == 3),
        17 => (f.pick(Op::Cmtst, Op::Cmeq), true, size == 3),
        18 => (f.pick(Op::Mla, Op::Mls), size != 3, false),
        19 => (f.pick(Op::Mul, Op::Pmul), if f.u { size == 0 } else { size != 3 }, false),
        20 => (f.pick(Op::Smaxp, Op::Umaxp), size != 3, false),
        21 => (f.pick(Op::Sminp, Op::Uminp), size != 3, false),
        22 => (f.pick(Op::Sqdmulh, Op::Sqrdmulh), size == 1 || size == 2, size == 1 || size == 2),
        23 if !f.u => (Op::Addp, true, false),
        _ => return None,
    };
    if (f.scalar && !scalar) || (!f.scalar && (!vector || !f.whole_for_d())) {
        return None;
    }
    f.vec(op, f.element())
}

/// `a` is the top bit of the size field; `size` the element it works on.
fn three_same_float(f: Fields, opcode: u32, a: u32, size: Size) -> Option<Insn> {
    let half = size == Size::H;
    // FMLAL and FMLSL: half precision into single, encoded where the size would be.
    if !half && f.size & 1 == 0 {
        let op = match (f.u, a, opcode) {
            (false, 0, 0b11101) => Some(Op::Fmlal),
            (false, 1, 0b11101) => Some(Op::Fmlsl),
            (true, 0, 0b11001) => Some(Op::Fmlal2),
            (true, 1, 0b11001) => Some(Op::Fmlsl2),
            _ => None,
        };
        if let Some(op) = op {
            return if f.scalar { None } else { f.vec(op, Size::H) };
        }
    }
    let (op, scalar) = match (f.u, a, opcode & 7) {
        (false, 0, 0) => (Op::Fmaxnm, false),
        (false, 0, 1) => (Op::Fmla, false),
        (false, 0, 2) => (Op::Fadd, false),
        (false, 0, 3) => (Op::Fmulx, true),
        (false, 0, 4) => (Op::Fcmeq, true),
        (false, 0, 6) => (Op::Fmax, false),
        (false, 0, 7) => (Op::Frecps, true),
        (false, 1, 0) => (Op::Fminnm, false),
        (false, 1, 1) => (Op::Fmls, false),
        (false, 1, 2) => (Op::Fsub, false),
        (false, 1, 6) => (Op::Fmin, false),
        (false, 1, 7) => (Op::Frsqrts, true),
        (true, 0, 0) => (Op::Fmaxnmp, false),
        (true, 0, 2) => (Op::Faddp, false),
        (true, 0, 3) => (Op::Fmul, false),
        (true, 0, 4) => (Op::Fcmge, true),
        (true, 0, 5) => (Op::Facge, true),
        (true, 0, 6) => (Op::Fmaxp, false),
        (true, 0, 7) => (Op::Fdiv, false),
        (true, 1, 0) => (Op::Fminnmp, false),
        (true, 1, 2) => (Op::Fabd, true),
        (true, 1, 4) => (Op::Fcmgt, true),
        (true, 1, 5) => (Op::Facgt, true),
        (true, 1, 6) => (Op::Fminp, false),
        _ => return None,
    };
    if f.scalar && !scalar {
        return None;
    }
    if !f.scalar && size == Size::D && !f.q {
        return None;
    }
    f.vec(op, size)
}

fn three_same_half(f: Fields) -> Option<Insn> {
    let opcode = bits(f.w, 13, 11);
    three_same_float(Fields { size: 1, ..f }, 0b11000 | opcode, f.size >> 1, Size::H)
}

fn three_different(f: Fields) -> Option<Insn> {
    let opcode = bits(f.w, 15, 12);
    if f.scalar {
        let op = match opcode {
            9 => Op::Sqdmlal,
            11 => Op::Sqdmlsl,
            13 => Op::Sqdmull,
            _ => return None,
        };
        return if !f.u && (f.size == 1 || f.size == 2) { f.vec(op, f.element()) } else { None };
    }
    let op = match opcode {
        0 => f.pick(Op::Saddl, Op::Uaddl),
        1 => f.pick(Op::Saddw, Op::Uaddw),
        2 => f.pick(Op::Ssubl, Op::Usubl),
        3 => f.pick(Op::Ssubw, Op::Usubw),
        4 => f.pick(Op::Addhn, Op::Raddhn),
        5 => f.pick(Op::Sabal, Op::Uabal),
        6 => f.pick(Op::Subhn, Op::Rsubhn),
        7 => f.pick(Op::Sabdl, Op::Uabdl),
        8 => f.pick(Op::Smlal, Op::Umlal),
        9 if !f.u && (f.size == 1 || f.size == 2) => Op::Sqdmlal,
        10 => f.pick(Op::Smlsl, Op::Umlsl),
        11 if !f.u && (f.size == 1 || f.size == 2) => Op::Sqdmlsl,
        12 => f.pick(Op::Smull, Op::Umull),
        13 if !f.u && (f.size == 1 || f.size == 2) => Op::Sqdmull,
        // PMULL of bytes, or of one 64-bit element into 128 bits.
        14 if !f.u && (f.size == 0 || f.size == 3) => return f.vec(Op::Pmull, f.element()),
        _ => return None,
    };
    if f.size == 3 {
        return None;
    }
    f.vec(op, f.element())
}

/// The float size two register operations name: single or double.
fn single_or_double(f: &Fields) -> Size {
    Size::from_log2(2 + (f.size & 1))
}

fn two_register(f: Fields) -> Option<Insn> {
    let opcode = bits(f.w, 16, 12);
    let size = f.size;
    let element = f.element();
    let float = single_or_double(&f);
    let a = size >> 1;
    // A double needs the whole register.
    let fits = f.scalar || f.q || size & 1 == 0;
    let vector_only = |op, ok: bool| if ok && !f.scalar { f.unary(op, element) } else { None };
    match opcode {
        0 => vector_only(f.pick(Op::Rev64, Op::Rev32), size < if f.u { 2 } else { 3 }),
        1 => vector_only(Op::Rev16, !f.u && size == 0),
        2 => vector_only(f.pick(Op::Saddlp, Op::Uaddlp), size != 3),
        3 if f.whole_for_d() => f.unary(f.pick(Op::Suqadd, Op::Usqadd), element),
        4 => vector_only(f.pick(Op::Cls, Op::Clz), size != 3),
        5 if !f.u => vector_only(Op::Cnt, size == 0),
        5 if size < 2 && !f.scalar => f.unary(if size == 0 { Op::Not } else { Op::Rbit }, Size::B),
        6 => vector_only(f.pick(Op::Sadalp, Op::Uadalp), size != 3),
        7 if f.whole_for_d() => f.unary(f.pick(Op::Sqabs, Op::Sqneg), element),
        8..=11 if f.whole_for_d() && (!f.scalar || size == 3) => {
            let op = match (opcode, f.u) {
                (8, false) => Op::Cmgt,
                (8, true) => Op::Cmge,
                (9, false) => Op::Cmeq,
                (9, true) => Op::Cmle,
                (10, false) => Op::Cmlt,
                (11, false) => Op::Abs,
                (11, true) => Op::Neg,
                _ => return None,
            };
            if opcode == 11 { f.unary(op, element) } else { f.imm(op, element, 0) }
        }
        18 if size != 3 => {
            if f.scalar {
                if f.u { f.unary(Op::Sqxtun, element) } else { None }
            } else {
                f.unary(f.pick(Op::Xtn, Op::Sqxtun), element)
            }
        }
        19 => vector_only(Op::Shll, f.u && size != 3),
        20 if size != 3 => f.unary(f.pick(Op::Sqxtn, Op::Uqxtn), element),
        22 if a == 0 && !f.scalar => match (f.u, size) {
            // To the narrower precision: `size` is the result's.
            (false, 0) => f.unary(Op::Fcvtn, Size::H),
            (false, _) => f.unary(Op::Fcvtn, Size::S),
            (true, 1) => f.unary(Op::Fcvtxn, Size::S),
            _ => None,
        },
        22 if f.scalar && f.u && size == 1 => f.unary(Op::Fcvtxn, Size::S),
        22 if !f.u && size == 2 && !f.scalar => f.unary(Op::Bfcvtn, Size::H),
        23 if a == 0 && !f.u && !f.scalar => f.unary(Op::Fcvtl, if size == 0 { Size::H } else { Size::S }),
        _ => {
            if opcode < 12 || !fits {
                return None;
            }
            float_two_register(f, opcode, a, float)
        }
    }
}

/// Opcodes 12 to 15 and 24 to 31, for single, double and (but for a few) half precision.
fn float_two_register(f: Fields, opcode: u32, a: u32, size: Size) -> Option<Insn> {
    let half = size == Size::H;
    // (operation, has a scalar form, has a vector form)
    let (op, scalar, vector) = match (opcode, a) {
        (12, 1) => (f.pick(Op::Fcmgt, Op::Fcmge), true, true),
        (13, 1) => (f.pick(Op::Fcmeq, Op::Fcmle), true, true),
        (14, 1) if !f.u => (Op::Fcmlt, true, true),
        (15, 1) => (f.pick(Op::Fabs, Op::Fneg), false, true),
        (24, 0) => (f.pick(Op::Frintn, Op::Frinta), false, true),
        (24, 1) if !f.u => (Op::Frintp, false, true),
        (25, 0) => (f.pick(Op::Frintm, Op::Frintx), false, true),
        (25, 1) => (f.pick(Op::Frintz, Op::Frinti), false, true),
        (26, 0) => (f.pick(Op::Fcvtns, Op::Fcvtnu), true, true),
        (26, 1) => (f.pick(Op::Fcvtps, Op::Fcvtpu), true, true),
        (27, 0) => (f.pick(Op::Fcvtms, Op::Fcvtmu), true, true),
        (27, 1) => (f.pick(Op::Fcvtzs, Op::Fcvtzu), true, true),
        (28, 0) => (f.pick(Op::Fcvtas, Op::Fcvtau), true, true),
        // Estimates of unsigned fixed point, in 32-bit elements.
        (28, 1) if size == Size::S => (f.pick(Op::Urecpe, Op::Ursqrte), false, true),
        (29, 0) => (f.pick(Op::Scvtf, Op::Ucvtf), true, true),
        (29, 1) => (f.pick(Op::Frecpe, Op::Frsqrte), true, true),
        (30, 0) if !half => (f.pick(Op::Frint32z, Op::Frint32x), false, true),
        (31, 0) if !half => (f.pick(Op::Frint64z, Op::Frint64x), false, true),
        (31, 1) if f.u => (Op::Fsqrt, false, true),
        (31, 1) => (Op::Frecpx, true, false),
        _ => return None,
    };
    if (f.scalar && !scalar) || (!f.scalar && !vector) {
        return None;
    }
    match opcode {
        12..=14 => f.imm(op, size, 0),
        _ => f.unary(op, size),
    }
}

fn two_register_half(f: Fields) -> Option<Insn> {
    let opcode = bits(f.w, 16, 12);
    if bits(f.w, 22, 17) != 0b111100 || !(12..=15).contains(&opcode) && opcode < 24 {
        return None;
    }
    float_two_register(f, opcode, f.size >> 1, Size::H)
}

fn across(f: Fields) -> Option<Insn> {
    let opcode = bits(f.w, 16, 12);
    let size = f.size;
    // A vector of two 32-bit elements isn't summed across.
    let integer = size != 3 && (f.q || size != 2);
    let op = match opcode {
        3 => f.pick(Op::Saddlv, Op::Uaddlv),
        10 => f.pick(Op::Smaxv, Op::Umaxv),
        26 => f.pick(Op::Sminv, Op::Uminv),
        27 if !f.u => Op::Addv,
        12 | 15 => {
            let max = size < 2;
            let op = match (opcode, max) {
                (12, true) => Op::Fmaxnmv,
                (12, false) => Op::Fminnmv,
                (_, true) => Op::Fmaxv,
                (_, false) => Op::Fminv,
            };
            // U clear is half precision, U set single.
            return if f.size & 1 == 0 && (!f.u || f.q) { f.unary(op, if f.u { Size::S } else { Size::H }) } else { None };
        }
        _ => return None,
    };
    if !integer {
        return None;
    }
    f.unary(op, f.element())
}

fn pairwise(f: Fields) -> Option<Insn> {
    let opcode = bits(f.w, 16, 12);
    let max = f.size < 2;
    if opcode == 27 {
        return if !f.u && f.size == 3 { f.unary(Op::Addp, Size::D) } else { None };
    }
    let op = match opcode {
        12 if max => Op::Fmaxnmp,
        12 => Op::Fminnmp,
        13 if max => Op::Faddp,
        15 if max => Op::Fmaxp,
        15 => Op::Fminp,
        _ => return None,
    };
    let size = match (f.u, f.size & 1) {
        (false, 0) => Size::H,
        (false, _) => return None,
        (true, sz) => Size::from_log2(2 + sz),
    };
    f.unary(op, size)
}

fn aes(f: Fields) -> Option<Insn> {
    let op = match (f.size, f.u, f.q, bits(f.w, 16, 12)) {
        (0, false, true, 4) => Op::Aese,
        (0, false, true, 5) => Op::Aesd,
        (0, false, true, 6) => Op::Aesmc,
        (0, false, true, 7) => Op::Aesimc,
        _ => return None,
    };
    f.unary(op, Size::B)
}

fn sha_two(f: Fields) -> Option<Insn> {
    let op = match (f.size, f.u, bits(f.w, 16, 12)) {
        (0, false, 0) => Op::Sha1h,
        (0, false, 1) => Op::Sha1su1,
        (0, false, 2) => Op::Sha256su0,
        _ => return None,
    };
    f.unary(op, Size::S)
}

fn sha_three(f: Fields) -> Option<Insn> {
    if bit(f.w, 15) || !f.q {
        return None;
    }
    let op = [Op::Sha1c, Op::Sha1p, Op::Sha1m, Op::Sha1su0, Op::Sha256h, Op::Sha256h2, Op::Sha256su1].get(bits(f.w, 14, 12) as usize)?;
    Fields { q: false, ..f }.vec(*op, Size::S)
}

/// SHA-3, SHA-512, SM3 and SM4: bits 31:24 are 0xCE.
fn sha3(w: u32) -> Option<Insn> {
    let (rm, rn, rd) = (bits(w, 20, 16) as u8, bits(w, 9, 5) as u8, bits(w, 4, 0) as u8);
    let ra = bits(w, 14, 10) as u8;
    let vec = |op, size, rm, ra| Some(Insn::new(op, Args::Vec { size, q: true, scalar: false, rd, rn, rm, ra }));
    match bits(w, 23, 21) {
        0 if !bit(w, 15) => vec(Op::Eor3, Size::B, rm, ra),
        1 if !bit(w, 15) => vec(Op::Bcax, Size::B, rm, ra),
        2 if !bit(w, 15) => vec(Op::Sm3ss1, Size::S, rm, ra),
        2 if bits(w, 15, 14) == 2 => {
            let op = [Op::Sm3tt1a, Op::Sm3tt1b, Op::Sm3tt2a, Op::Sm3tt2b][bits(w, 11, 10) as usize];
            let imm = u64::from(bits(w, 13, 12));
            Some(Insn::new(op, Args::VecImm { size: Size::S, q: true, scalar: false, rd, rn, rm, imm }))
        }
        3 if bits(w, 15, 12) == 0b1000 => {
            let (op, size) = match bits(w, 11, 10) {
                0 => (Op::Sha512h, Size::D),
                1 => (Op::Sha512h2, Size::D),
                2 => (Op::Sha512su1, Size::D),
                _ => (Op::Rax1, Size::D),
            };
            vec(op, size, rm, 0)
        }
        3 if bits(w, 15, 12) == 0b1100 => {
            let op = [Op::Sm3partw1, Op::Sm3partw2, Op::Sm4ekey].get(bits(w, 11, 10) as usize)?;
            vec(*op, Size::S, rm, 0)
        }
        4 => Some(Insn::new(Op::Xar, Args::VecImm { size: Size::D, q: true, scalar: false, rd, rn, rm, imm: u64::from(bits(w, 15, 10)) })),
        6 if rm == 0 && bits(w, 15, 12) == 0b1000 => match bits(w, 11, 10) {
            0 => vec(Op::Sha512su0, Size::D, 0, 0),
            1 => vec(Op::Sm4e, Size::S, 0, 0),
            _ => None,
        },
        _ => None,
    }
}

/// SQRDMLAH and what came after it with three registers.
fn three_extra(f: Fields) -> Option<Insn> {
    let opcode = bits(f.w, 14, 11);
    let size = f.size;
    let rdm = size == 1 || size == 2;
    if opcode < 2 {
        let op = if opcode == 0 { Op::Sqrdmlah } else { Op::Sqrdmlsh };
        return if f.u && rdm { f.vec(op, f.element()) } else { None };
    }
    if f.scalar {
        return None;
    }
    match (f.u, opcode) {
        (_, 2) if size == 2 => f.vec(if f.u { Op::Udot } else { Op::Sdot }, Size::B),
        (false, 3) if size == 2 => f.vec(Op::Usdot, Size::B),
        (_, 4) if size == 2 && f.q => f.vec(if f.u { Op::Ummla } else { Op::Smmla }, Size::B),
        (false, 5) if size == 2 && f.q => f.vec(Op::Usmmla, Size::B),
        (true, 8..=11) if size != 0 && f.whole_for_d() => {
            let Fields { q, rd, rn, rm, .. } = f;
            let imm = u64::from(opcode & 3) * 90;
            Some(Insn::new(Op::Fcmla, Args::VecImm { size: f.element(), q, scalar: false, rd, rn, rm, imm }))
        }
        (true, 12 | 14) if size != 0 && f.whole_for_d() => {
            let Fields { q, rd, rn, rm, .. } = f;
            let imm = if opcode == 12 { 90 } else { 270 };
            Some(Insn::new(Op::Fcadd, Args::VecImm { size: f.element(), q, scalar: false, rd, rn, rm, imm }))
        }
        (true, 13) if size == 1 && f.q => f.vec(Op::Bfmmla, Size::H),
        (true, 15) if size == 1 => f.vec(Op::Bfdot, Size::H),
        (true, 15) if size == 3 => f.vec(if f.q { Op::Bfmlalt } else { Op::Bfmlalb }, Size::H),
        _ => None,
    }
}

/// DUP, INS, SMOV and UMOV.
fn copy(f: Fields) -> Option<Insn> {
    let imm5 = bits(f.w, 20, 16);
    let imm4 = bits(f.w, 14, 11);
    let log2 = imm5.trailing_zeros();
    if log2 > 3 || bit(f.w, 15) {
        return None;
    }
    let size = Size::from_log2(log2);
    let index = (imm5 >> (log2 + 1)) as u8;
    let q = bit(f.w, 30);
    let Fields { rd, rn, .. } = f;
    let make = |op, sf, index, index2| Some(Insn::new(op, Args::Lane { size, q, sf, rd, rn, index, index2 }));
    if f.scalar {
        return if !f.u && imm4 == 0 {
            Some(Insn::new(Op::DupScalar, Args::Lane { size, q: false, sf: false, rd, rn, index, index2: 0 }))
        } else {
            None
        };
    }
    if f.u {
        return if q { make(Op::InsElement, false, index, (imm4 >> log2) as u8) } else { None };
    }
    match imm4 {
        0 if q || size != Size::D => make(Op::Dup, false, index, 0),
        1 if q || size != Size::D => make(Op::DupGeneral, size == Size::D, 0, 0),
        3 if q => make(Op::InsGeneral, size == Size::D, index, 0),
        5 if size != Size::D && (q || size != Size::S) => make(Op::Smov, q, index, 0),
        7 if (q && size == Size::D) || (!q && size != Size::D) => make(Op::Umov, q, index, 0),
        _ => None,
    }
}

/// Each bit of `imm8` as a byte.
fn bytes_of(imm8: u32) -> u64 {
    (0..8).fold(0, |v, i| v | (u64::from((imm8 >> i) & 1) * 0xff) << (8 * i))
}

/// MOVI, MVNI, ORR and BIC with an immediate, and FMOV of a vector.
fn modified_immediate(f: Fields) -> Option<Insn> {
    let w = f.w;
    let imm8 = bits(w, 18, 16) << 5 | bits(w, 9, 5);
    let cmode = bits(w, 15, 12);
    let (op_, o2) = (f.u, bit(w, 11));
    let Fields { q, rd, .. } = f;
    let make = |op, size: Size, imm: u64| Some(Insn::new(op, Args::VecImm { size, q, scalar: false, rd, rn: 0, rm: 0, imm }));
    if o2 {
        // Only FMOV of half precision.
        return if cmode == 15 && !op_ { make(Op::Fmov, Size::H, fp::expand(imm8, Size::H)) } else { None };
    }
    let imm = u64::from(imm8);
    match cmode {
        0..=7 => {
            let op = if cmode & 1 == 0 { f.pick(Op::Movi, Op::Mvni) } else { f.pick(Op::Orr, Op::Bic) };
            make(op, Size::S, imm << (8 * (cmode >> 1)))
        }
        8..=11 => {
            let op = if cmode & 1 == 0 { f.pick(Op::Movi, Op::Mvni) } else { f.pick(Op::Orr, Op::Bic) };
            make(op, Size::H, imm << (8 * ((cmode >> 1) & 1)))
        }
        // "Shifting ones": the low bytes are filled with ones.
        12 => make(f.pick(Op::Movi, Op::Mvni), Size::S, imm << 8 | 0xff),
        13 => make(f.pick(Op::Movi, Op::Mvni), Size::S, imm << 16 | 0xffff),
        14 if !op_ => make(Op::Movi, Size::B, imm),
        14 => make(Op::Movi, Size::D, bytes_of(imm8)),
        _ if !op_ => make(Op::Fmov, Size::S, fp::expand(imm8, Size::S)),
        _ if q => make(Op::Fmov, Size::D, fp::expand(imm8, Size::D)),
        _ => None,
    }
}

/// Shift by immediate, and the fixed point conversions.
fn shift(f: Fields, immh: u32) -> Option<Insn> {
    let opcode = bits(f.w, 15, 11);
    let log2 = 31 - immh.leading_zeros();
    let esize = 8u32 << log2;
    let both = bits(f.w, 22, 16);
    let size = Size::from_log2(log2);
    let right = u64::from(2 * esize).wrapping_sub(u64::from(both));
    let left = u64::from(both - esize);
    // 64-bit elements need the whole register.
    let fits = f.scalar || f.q || log2 != 3;
    let d_only = !f.scalar || log2 == 3;
    let (op, amount) = match opcode {
        0 if d_only => (f.pick(Op::Sshr, Op::Ushr), right),
        2 if d_only => (f.pick(Op::Ssra, Op::Usra), right),
        4 if d_only => (f.pick(Op::Srshr, Op::Urshr), right),
        6 if d_only => (f.pick(Op::Srsra, Op::Ursra), right),
        8 if f.u && d_only => (Op::Sri, right),
        10 if d_only => (f.pick(Op::Shl, Op::Sli), left),
        12 if f.u => (Op::Sqshlu, left),
        14 => (f.pick(Op::Sqshl, Op::Uqshl), left),
        // The narrowing ones: `size` is the narrow one, which a scalar has too.
        16..=19 if log2 != 3 => {
            let op = match (opcode, f.u) {
                (16, false) => Op::Shrn,
                (16, true) => Op::Sqshrun,
                (17, false) => Op::Rshrn,
                (17, true) => Op::Sqrshrun,
                (18, false) => Op::Sqshrn,
                (18, true) => Op::Uqshrn,
                (19, false) => Op::Sqrshrn,
                _ => Op::Uqrshrn,
            };
            if f.scalar && matches!(op, Op::Shrn | Op::Rshrn) {
                return None;
            }
            return f.imm(op, size, right);
        }
        20 if !f.scalar && log2 != 3 => return f.imm(f.pick(Op::Sshll, Op::Ushll), size, left),
        28 if log2 != 0 => (f.pick(Op::Scvtf, Op::Ucvtf), right),
        31 if log2 != 0 => (f.pick(Op::Fcvtzs, Op::Fcvtzu), right),
        _ => return None,
    };
    if !fits {
        return None;
    }
    f.imm(op, size, amount)
}

/// A vector with one element of another.
fn by_element(f: Fields) -> Option<Insn> {
    let w = f.w;
    let opcode = bits(w, 15, 12);
    let (l, m, h) = (bits(w, 21, 21), bits(w, 20, 20), bits(w, 11, 11));
    let size = f.size;
    let make = |op, element: Size, index: u32, rm: u32, rotate: u16| {
        let Fields { q, scalar, rd, rn, .. } = f;
        Some(Insn::new(op, Args::VecElem { size: element, q, scalar, rd, rn, rm: rm as u8, index: index as u8, rotate }))
    };
    // Index and register by element size: 16-bit elements reach V0 to V15 only.
    let low = bits(w, 19, 16);
    let full = bits(w, 20, 16);
    let by_size = |element: Size| match element {
        Size::H => Some((h << 2 | l << 1 | m, low)),
        Size::S => Some((h << 1 | l, full)),
        Size::D if l == 0 => Some((h, full)),
        _ => None,
    };
    // Widening by half precision, and the dot products of four elements.
    let fml = match (f.u, opcode, size) {
        (false, 0, 2) => Some(Op::Fmlal),
        (false, 4, 2) => Some(Op::Fmlsl),
        (true, 8, 2) => Some(Op::Fmlal2),
        (true, 12, 2) => Some(Op::Fmlsl2),
        _ => None,
    };
    if let Some(op) = fml {
        if f.scalar {
            return None;
        }
        return make(op, Size::H, h << 2 | l << 1 | m, low, 0);
    }
    match (f.u, opcode) {
        // FMLA, FMLS, FMUL and FMULX.
        (false, 1 | 5 | 9) | (true, 9) => {
            let element = match size {
                0 => Size::H,
                2 => Size::S,
                3 => Size::D,
                _ => return None,
            };
            if element == Size::D && !f.scalar && !f.q {
                return None;
            }
            let op = match (f.u, opcode) {
                (false, 1) => Op::Fmla,
                (false, 5) => Op::Fmls,
                (false, _) => Op::Fmul,
                (true, _) => Op::Fmulx,
            };
            let (index, rm) = by_size(element)?;
            make(op, element, index, rm, 0)
        }
        // FCMLA: index pairs of real and imaginary parts.
        (true, 1 | 3 | 5 | 7) => {
            if f.scalar {
                return None;
            }
            let rotate = (opcode >> 1) as u16 * 90;
            match size {
                1 if f.q || h == 0 => make(Op::Fcmla, Size::H, h << 1 | l, full, rotate),
                2 if f.q && l == 0 => make(Op::Fcmla, Size::S, h, full, rotate),
                _ => None,
            }
        }
        // Dot products: the index names four bytes, or two half precision numbers.
        (_, 14) if size == 2 && !f.scalar => make(f.pick(Op::Sdot, Op::Udot), Size::B, h << 1 | l, full, 0),
        (false, 15) if !f.scalar => match size {
            0 => make(Op::Sudot, Size::B, h << 1 | l, full, 0),
            1 => make(Op::Bfdot, Size::H, h << 1 | l, full, 0),
            2 => make(Op::Usdot, Size::B, h << 1 | l, full, 0),
            _ => make(if f.q { Op::Bfmlalt } else { Op::Bfmlalb }, Size::H, h << 2 | l << 1 | m, low, 0),
        },
        _ => {
            if size != 1 && size != 2 {
                return None;
            }
            let element = f.element();
            // (operation, has a scalar form)
            let (op, scalar) = match (f.u, opcode) {
                (true, 0) => (Op::Mla, false),
                (_, 2) => (f.pick(Op::Smlal, Op::Umlal), false),
                (false, 3) => (Op::Sqdmlal, true),
                (true, 4) => (Op::Mls, false),
                (_, 6) => (f.pick(Op::Smlsl, Op::Umlsl), false),
                (false, 7) => (Op::Sqdmlsl, true),
                (false, 8) => (Op::Mul, false),
                (_, 10) => (f.pick(Op::Smull, Op::Umull), false),
                (false, 11) => (Op::Sqdmull, true),
                (false, 12) => (Op::Sqdmulh, true),
                (false, 13) => (Op::Sqrdmulh, true),
                (true, 13) => (Op::Sqrdmlah, true),
                (true, 15) => (Op::Sqrdmlsh, true),
                _ => return None,
            };
            if f.scalar && !scalar {
                return None;
            }
            let (index, rm) = by_size(element)?;
            make(op, element, index, rm, 0)
        }
    }
}
