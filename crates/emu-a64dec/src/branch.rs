//! Branches, exception generating and system instructions.

use crate::{Args, Cond, Insn, Op, Reg, bit, bits, signed};

/// Bits 28:26 are 101.
pub(crate) fn decode(w: u32) -> Option<Insn> {
    let rt = bits(w, 4, 0);
    let imm19 = signed(bits(w, 23, 5), 19) * 4;
    if bits(w, 30, 26) == 0b00101 {
        let op = if bit(w, 31) { Op::Bl } else { Op::B };
        return Some(Insn::new(op, Args::Branch { offset: signed(bits(w, 25, 0), 26) * 4 }));
    }
    match bits(w, 30, 25) {
        0b011010 => {
            let op = if bit(w, 24) { Op::Cbnz } else { Op::Cbz };
            return Some(Insn::new(op, Args::CompareBranch { sf: bit(w, 31), rt: Reg::zr(rt), offset: imm19 }));
        }
        0b011011 => {
            let op = if bit(w, 24) { Op::Tbnz } else { Op::Tbz };
            let bit = (bits(w, 31, 31) << 5 | bits(w, 23, 19)) as u8;
            return Some(Insn::new(op, Args::TestBranch { rt: Reg::zr(rt), bit, offset: signed(bits(w, 18, 5), 14) * 4 }));
        }
        _ => {}
    }
    match bits(w, 31, 24) {
        0x54 if !bit(w, 4) => Some(Insn::new(Op::Bcond, Args::CondBranch { cond: Cond(bits(w, 3, 0) as u8), offset: imm19 })),
        0xd4 => exception(w),
        0xd5 if bits(w, 23, 22) == 0 => system(w),
        0xd6 | 0xd7 => register(w),
        _ => None,
    }
}

fn exception(w: u32) -> Option<Insn> {
    let op = match (bits(w, 23, 21), bits(w, 4, 0)) {
        (0, 1) => Op::Svc,
        (0, 2) => Op::Hvc,
        (0, 3) => Op::Smc,
        (1, 0) => Op::Brk,
        (2, 0) => Op::Hlt,
        (5, 1) => Op::Dcps1,
        (5, 2) => Op::Dcps2,
        (5, 3) => Op::Dcps3,
        _ => return None,
    };
    Some(Insn::new(op, Args::Imm { imm: bits(w, 20, 5) }))
}

fn system(w: u32) -> Option<Insn> {
    let load = bit(w, 21);
    let (op0, op1, crn, crm, op2) = (bits(w, 20, 19), bits(w, 18, 16), bits(w, 15, 12), bits(w, 11, 8), bits(w, 7, 5));
    let rt = bits(w, 4, 0);
    if op0 >= 2 {
        let op = if load { Op::Mrs } else { Op::Msr };
        return Some(Insn::new(op, Args::SysReg { reg: bits(w, 20, 5) as u16, rt: Reg::zr(rt) }));
    }
    if op0 == 1 {
        let op = if load { Op::Sysl } else { Op::Sys };
        let args = Args::Sys { op1: op1 as u8, crn: crn as u8, crm: crm as u8, op2: op2 as u8, rt: Reg::zr(rt) };
        return Some(Insn::new(op, args));
    }
    if load || rt != 31 {
        return None;
    }
    let none = |op| Some(Insn::new(op, Args::None));
    let imm = |op, imm| Some(Insn::new(op, Args::Imm { imm }));
    match (op1, crn) {
        // The hints: those a CPU doesn't know are NOPs.
        (3, 2) => {
            let n = crm << 3 | op2;
            let op = match n {
                0 => Op::Nop,
                1 => Op::Yield,
                2 => Op::Wfe,
                3 => Op::Wfi,
                4 => Op::Sev,
                5 => Op::Sevl,
                7 => Op::Xpaclri,
                8 => Op::Pacia1716,
                10 => Op::Pacib1716,
                12 => Op::Autia1716,
                14 => Op::Autib1716,
                16 => Op::Esb,
                20 => Op::Csdb,
                24 => Op::Paciaz,
                25 => Op::Paciasp,
                26 => Op::Pacibz,
                27 => Op::Pacibsp,
                28 => Op::Autiaz,
                29 => Op::Autiasp,
                30 => Op::Autibz,
                31 => Op::Autibsp,
                32 | 34 | 36 | 38 => Op::Bti,
                _ => Op::Hint,
            };
            match op {
                // BTI's targets: none, c, j, jc.
                Op::Bti | Op::Hint => imm(op, n),
                _ => none(op),
            }
        }
        (3, 3) => match op2 {
            2 => imm(Op::Clrex, crm),
            // DSB with a CRm of 0 or 4 are SSBB and PSSBB.
            4 => imm(Op::Dsb, crm),
            5 => imm(Op::Dmb, crm),
            6 => imm(Op::Isb, crm),
            7 if crm == 0 => none(Op::Sb),
            _ => None,
        },
        (_, 4) => match (op1, op2) {
            (0, 0) if crm == 0 => none(Op::Cfinv),
            (0, 1) if crm == 0 => none(Op::Xaflag),
            (0, 2) if crm == 0 => none(Op::Axflag),
            // UAO, PAN, SPSel, SSBS, DIT, DAIFSet, DAIFClr.
            (0, 3..=5) | (3, 1 | 2 | 6 | 7) => Some(Insn::new(Op::MsrImm, Args::PState { op1: op1 as u8, crm: crm as u8, op2: op2 as u8 })),
            _ => None,
        },
        _ => None,
    }
}

fn register(w: u32) -> Option<Insn> {
    let (opc, op2, op3, rn, op4) = (bits(w, 24, 21), bits(w, 20, 16), bits(w, 15, 10), bits(w, 9, 5), bits(w, 4, 0));
    if op2 != 31 {
        return None;
    }
    let to = |op, rn, rm| Some(Insn::new(op, Args::BranchReg { rn, rm }));
    let b = op3 == 3;
    match (opc, op3) {
        (0, 0) if op4 == 0 => to(Op::Br, Reg::zr(rn), Reg::ZR),
        (1, 0) if op4 == 0 => to(Op::Blr, Reg::zr(rn), Reg::ZR),
        (2, 0) if op4 == 0 => to(Op::Ret, Reg::zr(rn), Reg::ZR),
        (0, 2 | 3) if op4 == 31 => to(if b { Op::Brabz } else { Op::Braaz }, Reg::zr(rn), Reg::ZR),
        (1, 2 | 3) if op4 == 31 => to(if b { Op::Blrabz } else { Op::Blraaz }, Reg::zr(rn), Reg::ZR),
        (2, 2 | 3) if op4 == 31 && rn == 31 => to(if b { Op::Retab } else { Op::Retaa }, Reg::zr(30), Reg::SP),
        (4, 0) if rn == 31 && op4 == 0 => to(Op::Eret, Reg::ZR, Reg::ZR),
        (4, 2 | 3) if rn == 31 && op4 == 31 => to(if b { Op::Eretab } else { Op::Eretaa }, Reg::ZR, Reg::SP),
        (5, 0) if rn == 31 && op4 == 0 => to(Op::Drps, Reg::ZR, Reg::ZR),
        (8, 2 | 3) => to(if b { Op::Brab } else { Op::Braa }, Reg::zr(rn), Reg::sp(op4)),
        (9, 2 | 3) => to(if b { Op::Blrab } else { Op::Blraa }, Reg::zr(rn), Reg::sp(op4)),
        _ => None,
    }
}
