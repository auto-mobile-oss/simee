//! SSE, MMX and x87: that they are emitted as they are, and which are left to the interpreter.

use std::collections::BTreeSet;

use emu_x86dec::{Insn, Mode, Model, Op, Operand, decode};

use super::{block, user};
use crate::*;

/// Every one of them with registers 1 and 2, with REX's extra bits, and with [rbx] and [rbx + rcx*4 + 8].
pub(super) fn every(mut f: impl FnMut(&[u8], &Insn)) {
    let mut one = |bytes: &[u8]| {
        let mut padded = [0; 15];
        padded[..bytes.len()].copy_from_slice(bytes);
        let Ok(insn) = decode(&Model::ANDROID_SHA_AES, Mode::Bits64, &padded, user().pc) else { return };
        let vector = insn.operands().any(|o| matches!(o, Operand::Reg(r) if r.is_xmm() || r.is_mm()));
        if vector || matches!(insn.opcode().1[0], 0xd8..=0xdf) || matches!(insn.op(), Op::Ldmxcsr | Op::Stmxcsr | Op::Emms) {
            f(&padded[..insn.len()], &insn);
        }
    };
    let operands: [&[u8]; 4] = [&[0xca], &[0xd1], &[0x0b], &[0x4c, 0x8b, 8]];
    for prefix in [&[][..], &[0x66], &[0xf2], &[0xf3]] {
        for rex in [&[][..], &[0x48], &[0x4d], &[0x45]] {
            for map in [&[0x0f][..], &[0x0f, 0x38], &[0x0f, 0x3a]] {
                for op in 0..=255 {
                    for operand in operands {
                        one(&[prefix, rex, map, &[op], operand, &[3]].concat());
                    }
                    for digit in 0..8 {
                        one(&[prefix, rex, map, &[op, 0xc1 | digit << 3, 3]].concat());
                        one(&[prefix, rex, map, &[op, 0x03 | digit << 3, 3]].concat());
                    }
                }
            }
        }
    }
    for op in 0xd8..=0xdf {
        for modrm in 0..=255 {
            one(&[op, modrm, 0x8b, 1, 0, 0, 0]);
        }
    }
}

fn has_general(insn: &Insn) -> bool {
    insn.operands().any(|o| matches!(o, Operand::Reg(r) if r.is_gpr())) || insn.op() == Op::Fnstsw && insn.mem().is_none()
}

/// The ones the module's description names, and no others.
#[test]
fn all_but_a_few_are_translated() {
    let mut left = BTreeSet::new();
    let mut taken = BTreeSet::new();
    every(|bytes, insn| {
        if block(&user(), bytes).is_some() {
            taken.insert(format!("{:?}", insn.op()));
        } else {
            left.insert(format!("{:?}", insn.op()));
        }
    });
    let expect = ["Emms", "Fldenv", "Fnsave", "Fnstenv", "Frstor", "Maskmovdqu", "Maskmovq"];
    assert_eq!(left.iter().map(String::as_str).collect::<Vec<_>>(), expect);
    let new = ["Sha1rnds4", "Sha1nexte", "Sha1msg1", "Sha1msg2", "Sha256rnds2", "Sha256msg1", "Sha256msg2"];
    let aes = ["Aesenc", "Aesenclast", "Aesdec", "Aesdeclast", "Aesimc", "Aeskeygenassist"];
    assert!(new.iter().chain(&aes).chain(&["Pclmulqdq"]).all(|op| taken.contains(*op)), "{taken:?}");
    assert!(taken.len() > 300, "{} instructions: {taken:?}", taken.len());
}

/// A form on registers costs what it does without a translator, because it is the same bytes. What the block's end needs is behind it.
#[test]
fn register_forms_are_the_guests_own_bytes() {
    let mut count = 0;
    every(|bytes, insn| {
        if insn.mem().is_some() || has_general(insn) || matches!(insn.op(), Op::Emms) {
            return;
        }
        let (unit, _) = block(&user(), bytes).expect("a block");
        // One that raises an exception stores the flags it found first.
        let flags = [0x49, 0x89, 0xc3, 0x9f, 0x0f, 0x90, 0xc0];
        let x87 = matches!(insn.opcode().1[0], 0xd8..=0xdf) || insn.operands().any(|o| matches!(o, Operand::Reg(r) if r.is_mm()));
        let code = if x87 { unit.code.strip_prefix(&LOADED).expect("the x87 registers") } else { &unit.code[..] };
        assert!(!code.starts_with(&flags), "{bytes:02x?} saves flags that are the host's: {code:02x?}");
        assert!(code.starts_with(bytes), "{bytes:02x?} became {code:02x?}");
        count += 1;
    });
    assert!(count > 1000, "{count}");
}

/// call gs:[area::stub::X87]
const LOADED: [u8; 8] = [0x65, 0xff, 0x14, 0x25, 0xb0, 0xc8, 1, 0];

/// Once in a block, before the first that needs them.
#[test]
fn a_block_that_uses_the_x87_registers_asks_for_them_once() {
    let asks = |code: &[u8]| {
        let (unit, _) = block(&user(), code).expect("a block");
        unit.code.windows(8).enumerate().filter(|(_, w)| **w == LOADED).map(|(n, _)| n).collect::<Vec<_>>()
    };
    // addps xmm0, xmm1; paddb mm0, mm1; paddb mm1, mm2; fadd st, st(1)
    assert_eq!(asks(&[0x0f, 0x58, 0xc1, 0x0f, 0xfc, 0xc1, 0x0f, 0xfc, 0xca, 0xd8, 0xc1]), [3]);
    // movq2dq xmm0, mm1; cvtpi2pd and cvtpi2ps xmm0, [rbx] use none.
    assert_eq!(asks(&[0xf3, 0x0f, 0xd6, 0xc1]), [0]);
    assert!(asks(&[0x66, 0x0f, 0x2a, 0x03]).is_empty() && asks(&[0x0f, 0x2a, 0x03]).is_empty() && asks(&[0x0f, 0x58, 0xc1]).is_empty());
}

/// The mode decides which of them fault before anything else, and the interpreter knows how.
#[test]
fn a_mode_that_forbids_them_has_no_blocks_of_them() {
    let with = |mode: CodeMode, bytes: &[u8]| block(&Key { mode, ..user() }, bytes).is_some();
    // addps xmm0, xmm1; paddb mm0, mm1; fadd st, st(1)
    let (sse, mmx, x87): (&[u8], &[u8], &[u8]) = (&[0x0f, 0x58, 0xc1], &[0x0f, 0xfc, 0xc1], &[0xd8, 0xc1]);
    let mode = super::USER.0;
    for (mode, expect) in [
        (mode, [true; 3]),
        (mode & !CodeMode::SSE, [false, true, true]),
        (mode | CodeMode::TS, [false; 3]),
        (mode | CodeMode::EM, [false; 3]),
    ] {
        assert_eq!([sse, mmx, x87].map(|b| with(CodeMode(mode), b)), expect, "{mode:x}");
    }
}

/// The manual has `fcomi` and its kind leave the flags at an exception that isn't masked: the ones before are still wanted.
#[test]
fn what_may_leave_the_flags_keeps_the_ones_before() {
    let mut held = BTreeSet::new();
    every(|bytes, insn| {
        if insn.may_keep_flags() {
            let shape = vector::shape(user().mode, insn, &alu::Raw::new(insn)).expect("a shape");
            assert_eq!(shape.flags, alu::Effect::Part, "{bytes:02x?}");
            held.insert(format!("{:?}", insn.op()));
        }
    });
    assert_eq!(held.iter().map(String::as_str).collect::<Vec<_>>(), ["Fcomi", "Fcomip", "Fucomi", "Fucomip"]);
}

/// Where a fault can come from there is a point at the instruction itself.
#[test]
fn what_can_fault_has_a_point() {
    // nop; the instruction
    let point = |bytes: &[u8]| {
        let (unit, _) = block(&user(), &[&[0x90], bytes].concat()).expect("a block");
        unit.points.iter().filter(|p| p.guest == 1 && unit.code[p.host as usize..].starts_with(&bytes[..1])).count()
    };
    // addps, cvttss2si eax; roundps; paddb mm0, mm1; fadd st, st(1)
    for bytes in
        [&[0x0f, 0x58, 0xc1][..], &[0xf3, 0x0f, 0x2c, 0xc1], &[0x66, 0x0f, 0x3a, 0x08, 0xc1, 0], &[0x0f, 0xfc, 0xc1], &[0xd8, 0xc1]]
    {
        assert_eq!(point(bytes), 1, "{bytes:02x?}");
    }
    // movaps xmm0, xmm1; pxor xmm0, xmm1; pshufd; fninit
    for bytes in [&[0x0f, 0x28, 0xc1][..], &[0x66, 0x0f, 0xef, 0xc1], &[0x66, 0x0f, 0x70, 0xc1, 0], &[0xdb, 0xe3]] {
        assert_eq!(point(bytes), 0, "{bytes:02x?}");
    }
    // pclmulqdq xmm0, [rbx] may be misaligned too.
    let clmul = block(&user(), &[0x66, 0x0f, 0x3a, 0x44, 0x03, 0]).expect("a block").0.points.len();
    assert_eq!(clmul, block(&user(), &[0x0f, 0x28, 0x03]).expect("a block").0.points.len());
    // movaps xmm0, [rbx] may be misaligned, movups can't.
    let aligned = block(&user(), &[0x0f, 0x28, 0x03]).expect("a block").0.points.len();
    let any = block(&user(), &[0x0f, 0x10, 0x03]).expect("a block").0.points.len();
    assert_eq!(aligned, any + 1);
}
