//! What the manual leaves undefined, for whoever compares this interpreter with a CPU: exactly what may differ. A random number
//! and whether there was one are in it too: no two runs agree on those.

use emu_x86cpu::{CpuState, rflags};
use emu_x86dec::{Form, Insn, Op, Operand};

use crate::access::{get, size_of};
use crate::alu::masked_count;

use rflags::{AF, CF, OF, PF, SF, ZF};

/// The flags an instruction of this form may leave undefined (SDM 2, "Flags Affected" of each). The
/// interpreter leaves them as they were, but for RDRAND's and RDSEED's CF, which is the host's. A form it doesn't
/// list, and any of SSE, MMX and x87, answers 0.
///
/// For shifts and rotates this is the most any count leaves; [`undefined_flags_in`] knows the count.
pub fn undefined_flags(form: Form) -> u64 {
    let bytes_or_words = |forms: &[Form]| forms.contains(&form);
    match form.mnemonic() {
        Op::And | Op::Or | Op::Xor | Op::Test => AF,
        // CF too, when the count reaches the operand's size: a masked count can't for 4 and 8 bytes.
        Op::Shl | Op::Sal | Op::Shr => {
            let narrow = bytes_or_words(&[
                Form::Shl_rm8_CL,
                Form::Shl_rm8_imm8,
                Form::Shl_rm16_CL,
                Form::Shl_rm16_imm8,
                Form::Sal_rm8_CL,
                Form::Sal_rm8_imm8,
                Form::Sal_rm16_CL,
                Form::Sal_rm16_imm8,
                Form::Shr_rm8_CL,
                Form::Shr_rm8_imm8,
                Form::Shr_rm16_CL,
                Form::Shr_rm16_imm8,
            ]);
            AF | if by_one(form) { 0 } else { OF } | if narrow { CF } else { 0 }
        }
        Op::Sar => AF | if by_one(form) { 0 } else { OF },
        Op::Rol | Op::Ror | Op::Rcl | Op::Rcr => {
            if by_one(form) {
                0
            } else {
                OF
            }
        }
        Op::Shld | Op::Shrd => {
            let word =
                bytes_or_words(&[Form::Shld_rm16_r16_CL, Form::Shld_rm16_r16_imm8, Form::Shrd_rm16_r16_CL, Form::Shrd_rm16_r16_imm8]);
            if word { rflags::ARITHMETIC } else { AF | OF }
        }
        Op::Mul | Op::Imul => SF | ZF | AF | PF,
        Op::Div | Op::Idiv => rflags::ARITHMETIC,
        Op::Bt | Op::Bts | Op::Btr | Op::Btc => OF | SF | AF | PF,
        Op::Bsf | Op::Bsr => CF | OF | SF | AF | PF,
        Op::Daa | Op::Das => OF,
        Op::Aaa | Op::Aas => OF | SF | ZF | PF,
        Op::Aam | Op::Aad => OF | AF | CF,
        Op::Rdrand | Op::Rdseed => CF,
        Op::Mov if moves_control(form) => rflags::ARITHMETIC,
        _ => 0,
    }
}

/// The flags `insn` leaves undefined when it runs in state `s`, which is the one before it.
pub fn undefined_flags_in(s: &CpuState, insn: &Insn) -> u64 {
    let most = undefined_flags(insn.form());
    let Some((count, bits)) = count(s, insn) else { return most };
    let double = matches!(insn.op(), Op::Shld | Op::Shrd);
    match count {
        0 => 0,
        1 => most & AF,
        // SHLD and SHRD by the operand's size are defined, and by more leave everything undefined.
        _ if double && count <= bits => AF | OF,
        _ if double => most,
        _ if count < bits => most & !CF,
        _ => most,
    }
}

/// Whether `insn`, run in state `s`, leaves its destination undefined. The interpreter leaves it as it was.
///
/// `bsf` and `bsr` of 0 (`source` is the value they scan), `shld` and `shrd` of 16 bits by more, and
/// `bswap` of 16 bits. And `rdrand` and `rdseed`, whose number it does write.
pub fn undefined_result(s: &CpuState, insn: &Insn, source: u64) -> bool {
    match insn.op() {
        Op::Bsf | Op::Bsr => source == 0,
        Op::Shld | Op::Shrd => count(s, insn).is_some_and(|(count, bits)| count > bits),
        Op::Bswap => insn.form() == Form::Bswap_r16,
        Op::Rdrand | Op::Rdseed => true,
        _ => false,
    }
}

/// `mov` to or from a control or debug register.
const fn moves_control(form: Form) -> bool {
    use Form::*;
    matches!(form, Mov_r32_cr | Mov_r64_cr | Mov_cr_r32 | Mov_cr_r64 | Mov_r32_dr | Mov_r64_dr | Mov_dr_r32 | Mov_dr_r64)
}

const fn by_one(form: Form) -> bool {
    use Form::*;
    matches!(
        form,
        Shl_rm8_1
            | Shl_rm16_1
            | Shl_rm32_1
            | Shl_rm64_1
            | Sal_rm8_1
            | Sal_rm16_1
            | Sal_rm32_1
            | Sal_rm64_1
            | Shr_rm8_1
            | Shr_rm16_1
            | Shr_rm32_1
            | Shr_rm64_1
            | Sar_rm8_1
            | Sar_rm16_1
            | Sar_rm32_1
            | Sar_rm64_1
            | Rol_rm8_1
            | Rol_rm16_1
            | Rol_rm32_1
            | Rol_rm64_1
            | Ror_rm8_1
            | Ror_rm16_1
            | Ror_rm32_1
            | Ror_rm64_1
            | Rcl_rm8_1
            | Rcl_rm16_1
            | Rcl_rm32_1
            | Rcl_rm64_1
            | Rcr_rm8_1
            | Rcr_rm16_1
            | Rcr_rm32_1
            | Rcr_rm64_1
    )
}

/// A shift's or rotate's masked count and its operand's size in bits.
fn count(s: &CpuState, insn: &Insn) -> Option<(u32, u32)> {
    let by = match insn.op() {
        Op::Shl | Op::Sal | Op::Shr | Op::Sar | Op::Rol | Op::Ror | Op::Rcl | Op::Rcr => insn.operand(1)?,
        Op::Shld | Op::Shrd => insn.operand(2)?,
        _ => return None,
    };
    let size = size_of(&insn.operand(0)?);
    let raw = match by {
        Operand::Imm(n) => n,
        Operand::Reg(r) => get(s, r),
        _ => return None,
    };
    Some((masked_count(raw, size), size as u32 * 8))
}
