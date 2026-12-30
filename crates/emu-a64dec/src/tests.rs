use crate::{Addr, Args, Cond, Extend, Feature, Flow, Op, Reg, Size, decode, int};

fn args(word: u32) -> Args {
    decode(word).expect("an instruction").args
}

#[test]
fn register_31_is_the_stack_pointer_or_zero() {
    // add sp, sp, #16
    assert_eq!(args(0x9100_43ff), Args::Imm2 { sf: true, rd: Reg::SP, rn: Reg::SP, imm: 16 });
    // adds xzr, sp, #16: a flag setting one writes the zero register.
    assert_eq!(args(0xb100_43ff), Args::Imm2 { sf: true, rd: Reg::ZR, rn: Reg::SP, imm: 16 });
    // add x0, xzr, x1
    assert!(matches!(args(0x8b01_03e0), Args::Shifted { rn: Reg::ZR, .. }));
}

#[test]
fn addresses_have_one_shape() {
    // ldr x1, [x2, w3, sxtw #3]
    let index = Addr::Index { rn: Reg::zr(2), rm: Reg::zr(3), extend: Extend::Sxtw, amount: 3, scaled: true };
    assert_eq!(args(0xf863_d841), Args::Mem { size: Size::D, sf: true, vector: false, rt: 1, addr: index });
    // stp x29, x30, [sp, #-32]!
    let pre = Addr::Pre { rn: Reg::SP, imm: -32 };
    assert_eq!(args(0xa9be_7bfd), Args::Pair { size: Size::D, sf: true, vector: false, rt: 29, rt2: 30, addr: pre });
}

#[test]
fn the_direction_of_a_move_is_its_operation() {
    let to = decode(0x1e26_0020).expect("fmov w0, s1");
    let from = decode(0x1e27_0020).expect("fmov s0, w1");
    assert_eq!((to.op, from.op), (Op::FmovToGeneral, Op::FmovFromGeneral));
}

#[test]
fn bitmask_immediates() {
    assert_eq!(int::bitmask(1, 0, 0, 64), Some(1));
    assert_eq!(int::bitmask(0, 0, 0b111100, 32), Some(0x5555_5555));
    assert_eq!(int::bitmask(0, 1, 0b111100, 64), Some(0xaaaa_aaaa_aaaa_aaaa));
    // All ones is not encodable, and neither is a 64-bit element in a 32-bit register.
    assert_eq!(int::bitmask(1, 0, 63, 64), None);
    assert_eq!(int::bitmask(1, 0, 0, 32), None);
}

#[test]
fn conditions() {
    // Z set: EQ and LE hold, NE and GT don't; 14 and 15 always.
    let held: [bool; 16] = core::array::from_fn(|c| Cond(c as u8).holds(0b0100));
    assert_eq!([held[0], held[1], held[12], held[13], held[14], held[15]], [true, false, false, true, true, true]);
}

#[test]
fn what_is_not_offered_is_undefined() {
    // SVE's add z0.b, p0/m, z0.b, z0.b; SME's fmopa; MTE's irg; a word of zeros but its immediate is UDF.
    for word in [0x0400_0000, 0x8080_6580, 0x9ac8_1095, 0xffff_ffff] {
        assert_eq!(decode(word), None, "{word:08x}");
    }
    assert_eq!(decode(0).map(|i| i.op), Some(Op::Udf));
}

#[test]
fn hints() {
    // A CPU does nothing for a hint it doesn't know.
    assert_eq!(decode(0xd503_201f).map(|i| i.op), Some(Op::Nop));
    assert_eq!(decode(0xd503_233f).map(|i| i.op), Some(Op::Paciasp));
    assert_eq!(args(0xd503_245f), Args::Imm { imm: 34 });
    assert_eq!(decode(0xd503_2fff).map(|i| i.op), Some(Op::Hint));
}

#[test]
fn flow_flags_and_features() {
    let insn = |word| decode(word).expect("an instruction");
    assert_eq!(insn(0xd65f_03c0).flow(), Flow::Return);
    assert_eq!(insn(0x9400_0000).flow(), Flow::Call);
    // subs x0, x0, #1 writes the flags, b.ne reads them.
    assert!(insn(0xf100_0400).writes_flags() && insn(0x54ff_ffe1).reads_flags());
    assert!(insn(0x1e21_2000).writes_flags() && !insn(0x8b01_0000).writes_flags());
    // add v0.4s is Armv8.0; fadd v0.8h needs FP16; ldaddal needs LSE.
    assert_eq!(insn(0x4ea1_8400).feature(), Feature::Simd);
    assert_eq!(insn(0x4e41_1400).feature(), Feature::Fp16);
    assert_eq!(insn(0xf8e1_0041).feature(), Feature::Lse);
}

#[test]
fn any_word_is_answered() {
    let mut state = 0x853c_49e6_748f_ea9bu64;
    for _ in 0..2_000_000 {
        state ^= state >> 12;
        state ^= state << 25;
        state ^= state >> 27;
        if let Some(insn) = decode((state.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 32) as u32) {
            let _ = (insn.flow(), insn.feature(), insn.writes_flags(), insn.reads_flags(), insn.op.name());
        }
    }
}
