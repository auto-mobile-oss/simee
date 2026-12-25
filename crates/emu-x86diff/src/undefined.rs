//! What an instruction leaves undefined, which no comparison may look at. From SDM 2 (325383-093), each
//! instruction's "Flags Affected" unless noted.

use emu_x86cpu::rflags::{AF, CF, OF, PF, SF, ZF};
use emu_x86dec::{Insn, Op, Operand, Reg};

use crate::case::Case;

/// Which bits of the registers two correct CPUs may differ in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Undefined {
    pub flags: u64,
    /// By general register.
    pub gpr: [u64; 16],
}

const ALL: u64 = CF | PF | AF | ZF | SF | OF;

/// What `insn` leaves undefined. `cl` is CL before it, when that is known.
pub fn by(insn: &Insn, cl: Option<u8>) -> Undefined {
    let mut out = Undefined::default();
    let bits = match insn.operand(0) {
        Some(Operand::Reg(r)) => r.size() as u32 * 8,
        Some(Operand::Mem(m)) => u32::from(m.size) * 8,
        _ => 0,
    };
    // A shift's count after masking; `None` when only the run would tell.
    let count = || {
        let last = insn.operands().last();
        let raw = match last {
            Some(Operand::Imm(n)) => Some(n as u32),
            Some(Operand::Reg(Reg::CL)) => cl.map(u32::from),
            _ => None,
        };
        raw.map(|n| n & if bits == 64 { 63 } else { 31 })
    };
    match insn.op() {
        Op::And | Op::Or | Op::Xor | Op::Test => out.flags = AF,
        // "The CF flag [...] is undefined for SHL and SHR instructions where the count is greater than or
        // equal to the size (in bits) of the destination operand." OF is defined for a count of 1, AF
        // never but for 0, which affects nothing.
        Op::Sal | Op::Shl | Op::Shr | Op::Sar => {
            let count = count();
            let known = |f: fn(u32) -> bool| count.is_some_and(f);
            if !known(|n| n == 0) {
                out.flags |= AF;
            }
            if !known(|n| n <= 1) {
                out.flags |= OF;
            }
            if insn.op() != Op::Sar && count.is_none_or(|n| n >= bits) {
                out.flags |= CF;
            }
        }
        // "If the masked count is 1 [...] OF is defined, [...] otherwise undefined".
        Op::Rol | Op::Ror | Op::Rcl | Op::Rcr if count().is_none_or(|n| n > 1) => out.flags = OF,
        // A count above the operand size leaves the destination and every flag undefined.
        Op::Shld | Op::Shrd => {
            let count = count();
            if count != Some(0) {
                out.flags |= AF;
            }
            if count.is_none_or(|n| n > 1) {
                out.flags |= OF;
            }
            if count.is_none_or(|n| n > bits) {
                out.flags = ALL;
                forget(&mut out, insn, bits);
            }
        }
        Op::Mul | Op::Imul => out.flags = SF | ZF | AF | PF,
        Op::Div | Op::Idiv => out.flags = ALL,
        // The destination too when the source is 0.
        Op::Bsf | Op::Bsr => {
            out.flags = ALL & !ZF;
            forget(&mut out, insn, 64);
        }
        Op::Bt | Op::Bts | Op::Btr | Op::Btc => out.flags = OF | SF | AF | PF,
        Op::Aaa | Op::Aas => out.flags = OF | SF | ZF | PF,
        Op::Aam | Op::Aad => out.flags = OF | AF | CF,
        Op::Daa | Op::Das => out.flags = OF,
        // BSWAP: "When the BSWAP instruction references a 16-bit register, the result is undefined."
        Op::Bswap if bits == 16 => forget(&mut out, insn, 16),
        _ => {}
    }
    out
}

/// The destination's low `bits` are undefined, when it is a register.
fn forget(out: &mut Undefined, insn: &Insn, bits: u32) {
    if let Some(Operand::Reg(r)) = insn.operand(0) {
        out.gpr[r.number()] |= if bits >= 64 { u64::MAX } else { (1 << bits) - 1 };
    }
}

/// The flags `insn` gives a defined value whatever its operands. A shift by 0 changes none, so a shift
/// that might be by 0 isn't here.
fn defines(insn: &Insn, undefined: u64) -> u64 {
    let shift = matches!(insn.op(), Op::Sal | Op::Shl | Op::Shr | Op::Sar | Op::Rol | Op::Ror | Op::Rcl | Op::Rcr | Op::Shld | Op::Shrd);
    // `rep cmps` with a count of 0 changes no flag either.
    if shift || insn.rep() || insn.repne() {
        return 0;
    }
    let f = insn.flags();
    (f.written | f.cleared | f.set) & !undefined
}

/// What may differ when `case` ended at `rip`: 1 past the `int3` when `ran_out`, else the instruction that
/// faulted. After a branch only the registers would tell which instructions ran, so it is everything any
/// of them may have left.
pub fn after(case: &Case, rip: u64, ran_out: bool) -> Undefined {
    let end = if ran_out { rip.wrapping_sub(1) } else { rip };
    let insns = case.instructions();
    let mut now = Undefined::default();
    let mut left = Undefined::default();
    for (n, insn) in insns.iter().enumerate() {
        if insn.pc() == end {
            return now;
        }
        let new = by(insn, (n == 0).then_some(case.gpr[1] as u8));
        now.flags = now.flags & !defines(insn, new.flags) | new.flags;
        now.gpr.iter_mut().zip(new.gpr).for_each(|(a, b)| *a |= b);
        if insn.ends_block() {
            left.flags |= now.flags;
            left.gpr.iter_mut().zip(now.gpr).for_each(|(a, b)| *a |= b);
        }
    }
    if end == case.end() { now } else { left }
}

/// Whether an instruction could use what an earlier one left undefined: such a case has no right answer.
pub fn is_used(insns: &[Insn]) -> bool {
    let mut undefined = 0;
    let mut registers = false;
    for insn in insns {
        // `syscall` copies RFLAGS to R11.
        if undefined != 0 && (insn.flags().read & undefined != 0 || matches!(insn.op(), Op::Syscall | Op::Int | Op::Into)) || registers {
            return true;
        }
        let new = by(insn, None);
        undefined = undefined & !defines(insn, new.flags) | new.flags;
        registers |= new.gpr != [0; 16];
    }
    false
}

#[cfg(test)]
mod tests {
    use emu_x86dec::Mode;

    use super::*;

    fn case(code: &[u8]) -> Case {
        Case { code: code.to_vec(), ..Case::new(Mode::Bits64, false) }
    }

    fn flags(code: &[u8], cl: Option<u8>) -> u64 {
        by(&case(code).instructions()[0], cl).flags
    }

    #[test]
    fn a_shifts_flags_depend_on_its_count() {
        // shl eax, imm8
        assert_eq!(flags(&[0xc1, 0xe0, 0], None), 0);
        assert_eq!(flags(&[0xc1, 0xe0, 1], None), AF);
        assert_eq!(flags(&[0xc1, 0xe0, 31], None), AF | OF);
        assert_eq!(flags(&[0xc1, 0xe0, 32], None), 0, "masked to 0");
        // shl al, imm8 and sar al, imm8
        assert_eq!(flags(&[0xc0, 0xe0, 8], None), AF | OF | CF);
        assert_eq!(flags(&[0xc0, 0xf8, 8], None), AF | OF);
        // shl eax, cl
        assert_eq!(flags(&[0xd3, 0xe0], Some(1)), AF);
        assert_eq!(flags(&[0xd3, 0xe0], None), AF | OF | CF);
        // shl eax, 1 has no count byte but an operand that says 1.
        assert_eq!(flags(&[0xd1, 0xe0], None), AF);
        // rol eax, imm8
        assert_eq!(flags(&[0xc1, 0xc0, 1], None), 0);
        assert_eq!(flags(&[0xc1, 0xc0, 2], None), OF);
        // shld ax, cx, 17: the destination as well.
        let insn = case(&[0x66, 0x0f, 0xa4, 0xc8, 17]).instructions()[0];
        assert_eq!(by(&insn, None), Undefined { flags: ALL, gpr: std::array::from_fn(|n| if n == 0 { 0xffff } else { 0 }) });
    }

    /// iced's table agrees, wherever the answer doesn't depend on a count.
    #[test]
    fn the_table_is_the_decoders_where_no_count_matters() {
        for code in [
            &[0x21, 0xc8][..],
            &[0x85, 0xc8],
            &[0xf7, 0xe1],
            &[0x0f, 0xaf, 0xc1],
            &[0xf7, 0xf1],
            &[0xf7, 0xf9],
            &[0x0f, 0xbc, 0xc1],
            &[0x0f, 0xbd, 0xc1],
            &[0x0f, 0xa3, 0xc8],
            &[0x0f, 0xba, 0xe8, 1],
            &[0x01, 0xc8],
            &[0x0f, 0xb1, 0xc8],
        ] {
            let insn = case(code).instructions()[0];
            assert_eq!(by(&insn, None).flags, insn.flags().undefined, "{:?}", insn.form());
        }
        for code in [0x27, 0x2f, 0x37, 0x3f] {
            let insn = Case { code: vec![code], ..Case::new(Mode::Bits32, false) }.instructions()[0];
            assert_eq!(by(&insn, None).flags, insn.flags().undefined, "{:?}", insn.form());
        }
    }

    #[test]
    fn a_later_instruction_defines_flags_again_only_if_it_ran() {
        // and eax, ecx; add eax, ecx; mov eax, [0]
        let case = case(&[0x21, 0xc8, 0x01, 0xc8, 0x8b, 0x04, 0x25, 0, 0, 0, 0]);
        assert_eq!(after(&case, case.at, false).flags, 0);
        assert_eq!(after(&case, case.at + 2, false).flags, AF);
        assert_eq!(after(&case, case.at + 4, false).flags, 0);
        assert_eq!(after(&case, case.end() + 1, true).flags, 0);
        assert!(!is_used(&case.instructions()));
        // and eax, ecx; jz +0x40: where a branch went says nothing.
        let branch = self::case(&[0x21, 0xc8, 0x74, 0x40, 0x01, 0xc8]);
        assert_eq!(after(&branch, branch.at + 0x45, true).flags, AF);
        // and eax, ecx; lahf
        assert!(is_used(&self::case(&[0x21, 0xc8, 0x9f]).instructions()));
        // bsf eax, ecx; nop: what it left in eax might be used.
        assert!(is_used(&self::case(&[0x0f, 0xbc, 0xc1, 0x90]).instructions()));
    }
}
