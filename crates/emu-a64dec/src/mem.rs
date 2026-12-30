//! Loads and stores.

use crate::{Addr, Args, Insn, Op, Reg, Size, bit, bits, int, signed};

/// Bit 27 is 1 and bit 25 is 0.
pub(crate) fn decode(w: u32) -> Option<Insn> {
    match (bits(w, 29, 27), bit(w, 26)) {
        (0b001, false) if !bit(w, 24) => exclusive(w),
        (0b001, true) if !bit(w, 31) => structure(w),
        (0b011, _) if bits(w, 25, 24) == 0 => literal(w),
        (0b011, false) if bits(w, 25, 24) == 1 && !bit(w, 21) && bits(w, 11, 10) == 0 => rcpc(w),
        (0b101, _) => pair(w),
        (0b111, _) => single(w),
        _ => None,
    }
}

fn exclusive(w: u32) -> Option<Insn> {
    let size = Size::from_log2(bits(w, 31, 30));
    let (o2, load, o1, o0) = (bit(w, 23), bit(w, 22), bit(w, 21), bit(w, 15));
    let (rs, rt2, rn, rt) = (bits(w, 20, 16), bits(w, 14, 10), bits(w, 9, 5), bits(w, 4, 0));
    let (rs_, rt_, rn_) = (Reg::zr(rs), Reg::zr(rt), Reg::sp(rn));
    let make = |op, size, rs, rt2| Some(Insn::new(op, Args::Exclusive { size, rs, rt: rt_, rt2, rn: rn_ }));
    match (o2, o1) {
        (false, false) => {
            let op = match (load, o0) {
                (false, false) => Op::Stxr,
                (false, true) => Op::Stlxr,
                (true, false) => Op::Ldxr,
                (true, true) => Op::Ldaxr,
            };
            make(op, size, if load { Reg::ZR } else { rs_ }, Reg::ZR)
        }
        (false, true) if bit(w, 31) => {
            let op = match (load, o0) {
                (false, false) => Op::Stxp,
                (false, true) => Op::Stlxp,
                (true, false) => Op::Ldxp,
                (true, true) => Op::Ldaxp,
            };
            make(op, size, if load { Reg::ZR } else { rs_ }, Reg::zr(rt2))
        }
        (false, true) => {
            // CASP: two pairs of even and odd registers.
            if rt2 != 31 || rs & 1 != 0 || rt & 1 != 0 {
                return None;
            }
            let size = if bit(w, 30) { Size::D } else { Size::S };
            Some(Insn::new(Op::Casp, Args::Atomic { size, acquire: load, release: o0, rs: rs_, rt: rt_, rn: rn_ }))
        }
        (true, false) => {
            let op = match (load, o0) {
                (false, false) => Op::Stllr,
                (false, true) => Op::Stlr,
                (true, false) => Op::Ldlar,
                (true, true) => Op::Ldar,
            };
            make(op, size, Reg::ZR, Reg::ZR)
        }
        (true, true) => {
            (rt2 == 31).then_some(Insn::new(Op::Cas, Args::Atomic { size, acquire: load, release: o0, rs: rs_, rt: rt_, rn: rn_ }))
        }
    }
}

fn literal(w: u32) -> Option<Insn> {
    let addr = Addr::Literal { offset: signed(bits(w, 23, 5), 19) * 4 };
    let (opc, rt) = (bits(w, 31, 30), bits(w, 4, 0));
    let load = |op, size, sf, vector| Some(Insn::new(op, Args::Mem { size, sf, vector, rt: rt as u8, addr }));
    match (bit(w, 26), opc) {
        (false, 0) => load(Op::Ldr, Size::S, false, false),
        (false, 1) => load(Op::Ldr, Size::D, true, false),
        (false, 2) => load(Op::Ldrsw, Size::S, true, false),
        (false, _) => Some(Insn::new(Op::Prfm, Args::Prefetch { prfop: rt as u8, addr })),
        (true, 3) => None,
        (true, _) => load(Op::Ldr, Size::from_log2(2 + opc), false, true),
    }
}

/// LDAPUR and STLUR: RCpc with an unscaled offset.
fn rcpc(w: u32) -> Option<Insn> {
    let size = Size::from_log2(bits(w, 31, 30));
    let addr = Addr::Offset { rn: Reg::sp(bits(w, 9, 5)), imm: signed(bits(w, 20, 12), 9) };
    let (op, sf) = match (size, bits(w, 23, 22)) {
        (_, 0) => (Op::Stlur, size == Size::D),
        (_, 1) => (Op::Ldapur, size == Size::D),
        (Size::D, _) | (Size::S, 3) => return None,
        (_, opc) => (Op::Ldapurs, opc == 2),
    };
    Some(Insn::new(op, Args::Mem { size, sf, vector: false, rt: bits(w, 4, 0) as u8, addr }))
}

fn pair(w: u32) -> Option<Insn> {
    let (opc, vector, mode, load) = (bits(w, 31, 30), bit(w, 26), bits(w, 25, 23), bit(w, 22));
    if mode > 3 || opc == 3 {
        return None;
    }
    let (size, sf, signed_) = match (vector, opc) {
        (true, _) => (Size::from_log2(2 + opc), false, false),
        (false, 0) => (Size::S, false, false),
        // LDPSW; the store is MTE's STGP.
        (false, 1) if load && mode != 0 => (Size::S, true, true),
        (false, 2) => (Size::D, true, false),
        _ => return None,
    };
    let imm = signed(bits(w, 21, 15), 7) * i64::from(size.bytes());
    let rn = Reg::sp(bits(w, 9, 5));
    let addr = match mode {
        1 => Addr::Post { rn, imm },
        3 => Addr::Pre { rn, imm },
        _ => Addr::Offset { rn, imm },
    };
    let op = match (mode, load) {
        (0, false) => Op::Stnp,
        (0, true) => Op::Ldnp,
        (_, false) => Op::Stp,
        (_, true) if signed_ => Op::Ldpsw,
        (_, true) => Op::Ldp,
    };
    let (rt, rt2) = (bits(w, 4, 0) as u8, bits(w, 14, 10) as u8);
    Some(Insn::new(op, Args::Pair { size, sf, vector, rt, rt2, addr }))
}

/// The operations with one register and an address.
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Unsigned,
    Unscaled,
    Indexed,
    Unprivileged,
}

fn single(w: u32) -> Option<Insn> {
    let rn = Reg::sp(bits(w, 9, 5));
    let imm9 = signed(bits(w, 20, 12), 9);
    let vector = bit(w, 26);
    let (size, opc) = (bits(w, 31, 30), bits(w, 23, 22));
    let scale = if vector && opc >= 2 { 4 } else { size };
    match bits(w, 25, 24) {
        1 => {
            let imm = i64::from(bits(w, 21, 10)) << scale;
            register_op(w, Kind::Unsigned, Addr::Offset { rn, imm })
        }
        0 if !bit(w, 21) => match bits(w, 11, 10) {
            0 => register_op(w, Kind::Unscaled, Addr::Offset { rn, imm: imm9 }),
            1 => register_op(w, Kind::Indexed, Addr::Post { rn, imm: imm9 }),
            2 if !vector => register_op(w, Kind::Unprivileged, Addr::Offset { rn, imm: imm9 }),
            3 => register_op(w, Kind::Indexed, Addr::Pre { rn, imm: imm9 }),
            _ => None,
        },
        0 => match bits(w, 11, 10) {
            0 if !vector => atomic(w),
            2 => {
                let option = bits(w, 15, 13);
                if option & 2 == 0 {
                    return None;
                }
                let scaled = bit(w, 12);
                let amount = if scaled { scale as u8 } else { 0 };
                let addr = Addr::Index { rn, rm: Reg::zr(bits(w, 20, 16)), extend: int::extend(option), amount, scaled };
                register_op(w, Kind::Unsigned, addr)
            }
            1 | 3 if !vector && size == 3 => {
                // LDRAA and LDRAB.
                let offset = signed(bits(w, 22, 22) << 9 | bits(w, 20, 12), 10) * 8;
                let addr = if bit(w, 11) { Addr::Pre { rn, imm: offset } } else { Addr::Offset { rn, imm: offset } };
                let op = if bit(w, 23) { Op::Ldrab } else { Op::Ldraa };
                Some(Insn::new(op, Args::Mem { size: Size::D, sf: true, vector: false, rt: bits(w, 4, 0) as u8, addr }))
            }
            _ => None,
        },
        _ => None,
    }
}

fn register_op(w: u32, kind: Kind, addr: Addr) -> Option<Insn> {
    let vector = bit(w, 26);
    let (size, opc, rt) = (bits(w, 31, 30), bits(w, 23, 22), bits(w, 4, 0) as u8);
    let pick = |plain, unscaled, unprivileged| match kind {
        Kind::Unscaled => unscaled,
        Kind::Unprivileged => unprivileged,
        _ => plain,
    };
    let make = |op, size, sf| Some(Insn::new(op, Args::Mem { size, sf, vector, rt, addr }));
    if vector {
        let size = match (size, opc >= 2) {
            (_, false) => Size::from_log2(size),
            (0, true) => Size::Q,
            _ => return None,
        };
        let op = if opc & 1 == 1 { pick(Op::Ldr, Op::Ldur, Op::Ldr) } else { pick(Op::Str, Op::Stur, Op::Str) };
        return make(op, size, false);
    }
    let size = Size::from_log2(size);
    match (size, opc) {
        (_, 0) => make(pick(Op::Str, Op::Stur, Op::Sttr), size, size == Size::D),
        (_, 1) => make(pick(Op::Ldr, Op::Ldur, Op::Ldtr), size, size == Size::D),
        (Size::D, 2) if matches!(kind, Kind::Unsigned | Kind::Unscaled) => {
            let op = pick(Op::Prfm, Op::Prfum, Op::Prfm);
            Some(Insn::new(op, Args::Prefetch { prfop: rt, addr }))
        }
        (Size::D, _) | (Size::S, 3) => None,
        (_, opc) => make(pick(Op::Ldrs, Op::Ldurs, Op::Ldtrs), size, opc == 2),
    }
}

fn atomic(w: u32) -> Option<Insn> {
    let size = Size::from_log2(bits(w, 31, 30));
    let (acquire, release, o3, opc) = (bit(w, 23), bit(w, 22), bit(w, 15), bits(w, 14, 12));
    let (rs, rn, rt) = (bits(w, 20, 16), Reg::sp(bits(w, 9, 5)), Reg::zr(bits(w, 4, 0)));
    let op = match (o3, opc) {
        (false, _) => [Op::Ldadd, Op::Ldclr, Op::Ldeor, Op::Ldset, Op::Ldsmax, Op::Ldsmin, Op::Ldumax, Op::Ldumin][opc as usize],
        (true, 0) => Op::Swp,
        (true, 4) if acquire && !release && rs == 31 => Op::Ldapr,
        _ => return None,
    };
    Some(Insn::new(op, Args::Atomic { size, acquire, release, rs: Reg::zr(rs), rt, rn }))
}

/// LD1 to LD4, ST1 to ST4, and LD1R to LD4R.
fn structure(w: u32) -> Option<Insn> {
    let (q, single, post, load) = (bit(w, 30), bit(w, 24), bit(w, 23), bit(w, 22));
    if bit(w, 29) || (!single && bit(w, 21)) {
        return None;
    }
    let (rm, rn, rt) = (bits(w, 20, 16), Reg::sp(bits(w, 9, 5)), bits(w, 4, 0) as u8);
    if !post && rm != 0 {
        return None;
    }
    let width = bits(w, 11, 10);
    let (count, selem, size, lane, replicate) = if single {
        let (scale, s, opcode) = (bits(w, 15, 14), bits(w, 12, 12), bits(w, 15, 13));
        let selem = ((opcode & 1) << 1 | bits(w, 21, 21)) as u8 + 1;
        let index = bits(w, 30, 30) << 3 | s << 2 | width;
        match scale {
            0 => (selem, selem, Size::B, Some(index), false),
            1 if width & 1 == 0 => (selem, selem, Size::H, Some(index >> 1), false),
            2 if width == 0 => (selem, selem, Size::S, Some(index >> 2), false),
            2 if width == 1 && s == 0 => (selem, selem, Size::D, Some(index >> 3), false),
            3 if load && s == 0 => (selem, selem, Size::from_log2(width), None, true),
            _ => return None,
        }
    } else {
        let (count, selem) = match bits(w, 15, 12) {
            0 => (4, 4),
            2 => (4, 1),
            4 => (3, 3),
            6 => (3, 1),
            7 => (1, 1),
            8 => (2, 2),
            10 => (2, 1),
            _ => return None,
        };
        if width == 3 && !q && selem != 1 {
            return None;
        }
        (count, selem, Size::from_log2(width), None, false)
    };
    let op = if replicate {
        [Op::Ld1r, Op::Ld2r, Op::Ld3r, Op::Ld4r][usize::from(selem - 1)]
    } else if load {
        [Op::Ld1, Op::Ld2, Op::Ld3, Op::Ld4][usize::from(selem - 1)]
    } else {
        [Op::St1, Op::St2, Op::St3, Op::St4][usize::from(selem - 1)]
    };
    let addr = match (post, rm) {
        (false, _) => Addr::Offset { rn, imm: 0 },
        (true, 31) => {
            // As many bytes as it moved.
            let each = if single { size.bytes() } else { if q { 16 } else { 8 } };
            Addr::Post { rn, imm: i64::from(u32::from(count) * each) }
        }
        (true, _) => Addr::PostReg { rn, rm: Reg::zr(rm) },
    };
    let lane = lane.map(|l| l as u8);
    Some(Insn::new(op, Args::Structure { size, q, rt, count, lane, addr }))
}
