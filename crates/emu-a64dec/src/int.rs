//! Data processing on general registers: with an immediate, and with registers.

use crate::{Args, Cond, Extend, Insn, Op, Reg, Shift, bit, bits, signed};

/// `ones` set bits rotated right by `r` in an element of `size` bits, repeated to 64.
fn replicate(ones: u32, r: u32, size: u32) -> u64 {
    let mask = u64::MAX >> (64 - size);
    let element = u64::MAX >> (64 - ones);
    let mut out = if r == 0 { element } else { ((element >> r) | (element << (size - r))) & mask };
    let mut have = size;
    while have < 64 {
        out |= out << have;
        have *= 2;
    }
    out
}

/// The logical instructions' bitmask immediate (N:immr:imms), for a register of `width` bits.
pub(crate) fn bitmask(n: u32, immr: u32, imms: u32, width: u32) -> Option<u64> {
    let combined = (n << 6) | (!imms & 63);
    let len = 31u32.checked_sub(combined.leading_zeros())?;
    let size = 1 << len;
    let s = imms & (size - 1);
    if len == 0 || size > width || s == size - 1 {
        return None;
    }
    Some(replicate(s + 1, immr & (size - 1), size) & (u64::MAX >> (64 - width)))
}

/// Bits 28:26 are 100.
pub(crate) fn immediate(w: u32) -> Option<Insn> {
    let sf = bit(w, 31);
    let (rd, rn) = (bits(w, 4, 0), bits(w, 9, 5));
    let opc = bits(w, 30, 29);
    Some(match bits(w, 25, 23) {
        0 | 1 => {
            let imm = signed((bits(w, 23, 5) << 2) | opc, 21);
            let (op, offset) = if sf { (Op::Adrp, imm << 12) } else { (Op::Adr, imm) };
            Insn::new(op, Args::Adr { rd: Reg::zr(rd), offset })
        }
        2 => {
            let (op, flags) = [(Op::Add, false), (Op::Adds, true), (Op::Sub, false), (Op::Subs, true)][opc as usize];
            let imm = u64::from(bits(w, 21, 10)) << if bit(w, 22) { 12 } else { 0 };
            let rd = if flags { Reg::zr(rd) } else { Reg::sp(rd) };
            Insn::new(op, Args::Imm2 { sf, rd, rn: Reg::sp(rn), imm })
        }
        // ADDG and SUBG are MTE's.
        3 => return None,
        4 => {
            let n = bits(w, 22, 22);
            if !sf && n != 0 {
                return None;
            }
            let imm = bitmask(n, bits(w, 21, 16), bits(w, 15, 10), if sf { 64 } else { 32 })?;
            let op = [Op::And, Op::Orr, Op::Eor, Op::Ands][opc as usize];
            let rd = if opc == 3 { Reg::zr(rd) } else { Reg::sp(rd) };
            Insn::new(op, Args::Imm2 { sf, rd, rn: Reg::zr(rn), imm })
        }
        5 => {
            let op = [Some(Op::Movn), None, Some(Op::Movz), Some(Op::Movk)][opc as usize]?;
            let shift = bits(w, 22, 21) * 16;
            if !sf && shift >= 32 {
                return None;
            }
            Insn::new(op, Args::MovWide { sf, rd: Reg::zr(rd), imm: bits(w, 20, 5) as u16, shift: shift as u8 })
        }
        6 => {
            let op = [Some(Op::Sbfm), Some(Op::Bfm), Some(Op::Ubfm), None][opc as usize]?;
            let (immr, imms) = (bits(w, 21, 16), bits(w, 15, 10));
            if bit(w, 22) != sf || (!sf && (immr | imms) >= 32) {
                return None;
            }
            Insn::new(op, Args::Bitfield { sf, rd: Reg::zr(rd), rn: Reg::zr(rn), immr: immr as u8, imms: imms as u8 })
        }
        _ => {
            let lsb = bits(w, 15, 10);
            if opc != 0 || bit(w, 21) || bit(w, 22) != sf || (!sf && lsb >= 32) {
                return None;
            }
            Insn::new(Op::Extr, Args::Extr { sf, rd: Reg::zr(rd), rn: Reg::zr(rn), rm: Reg::zr(bits(w, 20, 16)), lsb: lsb as u8 })
        }
    })
}

const EXTENDS: [Extend; 8] =
    [Extend::Uxtb, Extend::Uxth, Extend::Uxtw, Extend::Uxtx, Extend::Sxtb, Extend::Sxth, Extend::Sxtw, Extend::Sxtx];
const SHIFTS: [Shift; 4] = [Shift::Lsl, Shift::Lsr, Shift::Asr, Shift::Ror];

pub(crate) const fn extend(option: u32) -> Extend {
    EXTENDS[(option & 7) as usize]
}

/// Bits 27:25 are 101.
pub(crate) fn register(w: u32) -> Option<Insn> {
    let sf = bit(w, 31);
    let (rd, rn, rm) = (bits(w, 4, 0), bits(w, 9, 5), bits(w, 20, 16));
    let zr = Reg::zr;
    let regs = |op, rd, rn, rm, ra| Some(Insn::new(op, Args::Regs { sf, rd, rn, rm, ra }));
    if !bit(w, 28) {
        let shift = SHIFTS[bits(w, 23, 22) as usize];
        let amount = bits(w, 15, 10);
        if !bit(w, 24) {
            // Logical, shifted register.
            let op = [[Op::And, Op::Bic], [Op::Orr, Op::Orn], [Op::Eor, Op::Eon], [Op::Ands, Op::Bics]][bits(w, 30, 29) as usize]
                [bits(w, 21, 21) as usize];
            if !sf && amount >= 32 {
                return None;
            }
            return Some(Insn::new(op, Args::Shifted { sf, rd: zr(rd), rn: zr(rn), rm: zr(rm), shift, amount: amount as u8 }));
        }
        let flags = bit(w, 29);
        let op = [Op::Add, Op::Adds, Op::Sub, Op::Subs][bits(w, 30, 29) as usize];
        if !bit(w, 21) {
            if shift == Shift::Ror || (!sf && amount >= 32) {
                return None;
            }
            return Some(Insn::new(op, Args::Shifted { sf, rd: zr(rd), rn: zr(rn), rm: zr(rm), shift, amount: amount as u8 }));
        }
        let amount = bits(w, 12, 10);
        if bits(w, 23, 22) != 0 || amount > 4 {
            return None;
        }
        let rd = if flags { zr(rd) } else { Reg::sp(rd) };
        let args = Args::Extended { sf, rd, rn: Reg::sp(rn), rm: zr(rm), extend: extend(bits(w, 15, 13)), amount: amount as u8 };
        return Some(Insn::new(op, args));
    }
    let s = bit(w, 29);
    let cond = Cond(bits(w, 15, 12) as u8);
    if bit(w, 24) {
        // Three sources.
        if bits(w, 30, 29) != 0 {
            return None;
        }
        let o0 = bit(w, 15);
        let op = match (bits(w, 23, 21), o0) {
            (0, false) => Op::Madd,
            (0, true) => Op::Msub,
            (1, false) if sf => Op::Smaddl,
            (1, true) if sf => Op::Smsubl,
            (2, false) if sf => Op::Smulh,
            (5, false) if sf => Op::Umaddl,
            (5, true) if sf => Op::Umsubl,
            (6, false) if sf => Op::Umulh,
            _ => return None,
        };
        let ra = bits(w, 14, 10);
        // SMULH and UMULH have no third source: the field should be 31 and a CPU ignores it.
        let ra = if matches!(op, Op::Smulh | Op::Umulh) { Reg::ZR } else { zr(ra) };
        return regs(op, zr(rd), zr(rn), zr(rm), ra);
    }
    match bits(w, 23, 21) {
        0 => {
            if bits(w, 15, 10) == 0 {
                let op = [Op::Adc, Op::Adcs, Op::Sbc, Op::Sbcs][bits(w, 30, 29) as usize];
                return regs(op, zr(rd), zr(rn), zr(rm), Reg::ZR);
            }
            if bits(w, 31, 29) == 0b101 && bits(w, 14, 10) == 1 && !bit(w, 4) {
                let args = Args::FlagInsert { rn: zr(rn), rotate: bits(w, 20, 15) as u8, mask: bits(w, 3, 0) as u8 };
                return Some(Insn::new(Op::Rmif, args));
            }
            if bits(w, 31, 29) == 0b001 && rm == 0 && !bit(w, 15) && bits(w, 13, 10) == 0b0010 && bits(w, 4, 0) == 0b01101 {
                let op = if bit(w, 14) { Op::Setf16 } else { Op::Setf8 };
                return regs(op, Reg::ZR, zr(rn), Reg::ZR, Reg::ZR);
            }
            None
        }
        2 => {
            if !s || bit(w, 10) || bit(w, 4) {
                return None;
            }
            let op = if bit(w, 30) { Op::Ccmp } else { Op::Ccmn };
            let nzcv = bits(w, 3, 0) as u8;
            let args = if bit(w, 11) {
                Args::CondCompareImm { sf, rn: zr(rn), imm: rm as u8, nzcv, cond }
            } else {
                Args::CondCompare { sf, rn: zr(rn), rm: zr(rm), nzcv, cond }
            };
            Some(Insn::new(op, args))
        }
        4 => {
            if s || bit(w, 11) {
                return None;
            }
            let op = [Op::Csel, Op::Csinc, Op::Csinv, Op::Csneg][(bits(w, 30, 30) * 2 + bits(w, 10, 10)) as usize];
            Some(Insn::new(op, Args::CondSelect { sf, rd: zr(rd), rn: zr(rn), rm: zr(rm), cond }))
        }
        6 if !bit(w, 30) => {
            if s {
                return None;
            }
            let opcode = bits(w, 15, 10);
            let op = match opcode {
                2 => Op::Udiv,
                3 => Op::Sdiv,
                8 => Op::Lslv,
                9 => Op::Lsrv,
                10 => Op::Asrv,
                11 => Op::Rorv,
                12 if sf => Op::Pacga,
                16..=23 => {
                    if sf != (opcode & 3 == 3) {
                        return None;
                    }
                    [Op::Crc32b, Op::Crc32h, Op::Crc32w, Op::Crc32x, Op::Crc32cb, Op::Crc32ch, Op::Crc32cw, Op::Crc32cx]
                        [(opcode - 16) as usize]
                }
                _ => return None,
            };
            let rm = if op == Op::Pacga { Reg::sp(rm) } else { zr(rm) };
            regs(op, zr(rd), zr(rn), rm, Reg::ZR)
        }
        6 => {
            if s {
                return None;
            }
            let opcode = bits(w, 15, 10);
            match (rm, opcode) {
                (0, 0..=5) => {
                    let op = match (opcode, sf) {
                        (0, _) => Op::Rbit,
                        (1, _) => Op::Rev16,
                        (2, false) => Op::Rev,
                        (2, true) => Op::Rev32,
                        (3, true) => Op::Rev,
                        (4, _) => Op::Clz,
                        (5, _) => Op::Cls,
                        _ => return None,
                    };
                    regs(op, zr(rd), zr(rn), Reg::ZR, Reg::ZR)
                }
                (1, 0..=7) if sf => {
                    let op = [Op::Pacia, Op::Pacib, Op::Pacda, Op::Pacdb, Op::Autia, Op::Autib, Op::Autda, Op::Autdb][opcode as usize];
                    regs(op, zr(rd), Reg::sp(rn), Reg::ZR, Reg::ZR)
                }
                (1, 8..=17) if sf && rn == 31 => {
                    let op = [
                        Op::Paciza,
                        Op::Pacizb,
                        Op::Pacdza,
                        Op::Pacdzb,
                        Op::Autiza,
                        Op::Autizb,
                        Op::Autdza,
                        Op::Autdzb,
                        Op::Xpaci,
                        Op::Xpacd,
                    ][(opcode - 8) as usize];
                    regs(op, zr(rd), Reg::ZR, Reg::ZR, Reg::ZR)
                }
                _ => None,
            }
        }
        _ => None,
    }
}
