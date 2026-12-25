//! Generated code against a real CPU. What the generator leaves to the interpreter is listed here by name, and a case is
//! compared as far as the first of those; the list is checked on every host, the rest needs x86-64 Linux with `/dev/kvm`.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::collections::BTreeSet;

use emu_x86cpu::{CodeMode, rflags};
use emu_x86dec::{Form, Insn, Mem, Mode, Op, Operand, Reg};
use emu_x86gen::{HostCpu, Key, Unit, generate};
use simee_emu_x86diff::accesses::prefixes;
use simee_emu_x86diff::case::Case;
use simee_emu_x86diff::forms::{Group, forms, group, offered};
use simee_emu_x86diff::generate::Generator;
use simee_emu_x86diff::layout::PAGE;

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod engine;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod real;

/// The segment and system groups are the interpreter's.
const GROUPS: [Group; 4] = [Group::Integer, Group::Mmx, Group::X87, Group::Sse];

/// The forms of [`GROUPS`] the generator never takes.
const LEFT: &str = "
    Bswap_r16 Cld Clflush_m8 Emms Enterq_imm16_imm8 Enterw_imm16_imm8 Fldenv_m14byte Fldenv_m28byte Fnsave_m108byte
    Fnsave_m94byte Fnstenv_m14byte Fnstenv_m28byte Frstor_m108byte Frstor_m94byte Fxrstor64_m512byte Fxrstor_m512byte
    Fxsave64_m512byte Fxsave_m512byte Leavew Lodsb_AL_m8 Lodsd_EAX_m32 Lodsq_RAX_m64 Lodsw_AX_m16 Loop_rel8_64_ECX
    Loop_rel8_64_RCX Loope_rel8_64_ECX Loope_rel8_64_RCX Loopne_rel8_64_ECX Loopne_rel8_64_RCX Maskmovdqu_rDI_xmm_xmm
    Maskmovq_rDI_mm_mm Mov_AL_moffs8 Mov_AX_moffs16 Mov_EAX_moffs32 Mov_RAX_moffs64 Mov_moffs16_AX Mov_moffs32_EAX
    Mov_moffs64_RAX Mov_moffs8_AL Movsxd_r16_rm16 Pause Pop_r16 Pop_rm16 Popfw Push_imm16 Push_r16 Push_rm16 Pushfw
    Pushw_imm8 Rdrand_r16 Rdrand_r32 Rdrand_r64 Rdseed_r16 Rdseed_r32 Rdseed_r64 Std Ud0_r16_rm16 Ud0_r32_rm32 Ud0_r64_rm64
    Ud1_r16_rm16 Ud1_r32_rm32 Ud1_r64_rm64 Ud2 Wait Xlat_m8";

/// Why the generator leaves an instruction of [`GROUPS`] to the interpreter, if it does.
fn left(insn: &Insn) -> Option<&'static str> {
    static NAMES: std::sync::LazyLock<BTreeSet<&str>> = std::sync::LazyLock::new(|| LEFT.split_whitespace().collect());
    if NAMES.contains(format!("{:?}", insn.form()).as_str()) {
        return Some("a form that is the interpreter's");
    }
    let mem = insn.mem();
    let based = |m: &Mem| matches!(m.seg, Reg::FS | Reg::GS);
    let has = |f: fn(Reg) -> bool| insn.operands().any(|o| matches!(o, Operand::Reg(r) if f(r)));
    let high = has(|r| matches!(r, Reg::AH | Reg::BH | Reg::CH | Reg::DH));
    // Which bytes the bit is in isn't known before it runs.
    if let (Op::Bt | Op::Btc | Op::Btr | Op::Bts, Some(m), Some(Operand::Reg(_))) = (insn.op(), &mem, insn.operand(1)) {
        let fixed = m.base.is_none() && m.index.is_none();
        let left = m.size == 2 || m.addr_size == 4 || fixed && i32::try_from(m.disp as i64).is_err();
        return left.then_some("a bit by a register: of 16 bits, or not at a 64-bit address or a number of 31 bits");
    }
    match insn.op() {
        _ if matches!(insn.opcode().1, [0xa4 | 0xa5 | 0xaa | 0xab, ..])
            && (!insn.rep() && !insn.repne() || insn.operands().any(|o| matches!(o, Operand::Mem(m) if m.addr_size != 8 || based(&m)))) =>
        {
            Some("a movs or stos that isn't repeated, or not with 64-bit addresses that have no base")
        }
        _ if matches!(insn.opcode().1, [0xa6 | 0xa7 | 0xae | 0xaf, ..])
            && (!if insn.opcode().1[0] < 0xa8 { insn.rep() } else { insn.repne() }
                || insn.operands().any(|o| matches!(o, Operand::Mem(m) if m.addr_size != 8 || based(&m)))) =>
        {
            Some("a cmps without repe or a scas without repne, or not with 64-bit addresses that have no base")
        }
        Op::Call if has(|r| r == Reg::RSP) => Some("a call of the stack pointer"),
        Op::Pop if mem.is_some_and(|m| m.size == 2) => Some("a pop of 16 bits into memory"),
        Op::Cmpxchg if mem.is_some() && high => Some("a cmpxchg of memory with AH to DH"),
        _ if high && mem.is_some_and(|m| m.base == Some(Reg::RSP) && m.index.is_none() && !based(&m)) => {
            Some("one of AH to DH with an operand on the stack")
        }
        Op::Crc32 | Op::Movsx | Op::Movzx if high && has(|r| r.full_register() == Reg::RSP) => {
            Some("one of AH to DH into the stack pointer")
        }
        _ if insn.ends_block() && short(insn) => Some("a near branch with a 66 prefix"),
        _ if matches!(group(insn), Group::Mmx | Group::Sse)
            && [0xf2, 0xf3].iter().all(|p| prefixes(Mode::Bits64, insn.bytes()).0.contains(p)) =>
        {
            Some("a vector instruction with both repeat prefixes")
        }
        _ if mem.is_some_and(|m| m.base.is_none() && m.index.is_none() && based(&m) && i32::try_from(m.disp as i64).is_err()) => {
            Some("an address that adds the base of FS or GS to a number of more than 31 bits")
        }
        // At an address known when it is translated.
        op if mem.is_some_and(|m| {
            let within = if insn.lock() || op == Op::Xchg { 64 } else { PAGE };
            let fixed = m.base.is_none() && m.index.is_none() && !based(&m);
            fixed && m.disp % within + u64::from(m.size) > within
        }) =>
        {
            Some("an access across two pages, or a locked one across two cache lines")
        }
        _ => None,
    }
}

/// Whether a 66 prefix counts: REX.W overrides it (SDM 2A 2.2.1.2).
fn short(insn: &Insn) -> bool {
    let (before, rex) = prefixes(Mode::Bits64, insn.bytes());
    before.contains(&0x66) && rex.is_none_or(|b| b & 8 == 0)
}

/// Where a case starts in a mode the generator leaves to the interpreter: single-stepped, or with alignment checks.
fn other_mode(case: &Case) -> Option<&'static str> {
    let s = case.state(0);
    (s.rflags & rflags::TF != 0 || s.code_mode().has(CodeMode::ALIGN)).then_some("single steps and alignment checks are the interpreter's")
}

/// Whether the generator takes the instruction at `key`'s address.
fn knows(key: &Key, bytes: &[u8]) -> bool {
    generate(HostCpu::default(), &offered(), key, Some(1), bytes, &mut Unit::default()).is_ok()
}

/// What is listed is what the generator leaves, and nothing else.
#[test]
fn the_interpreters_instructions_are_the_ones_listed() {
    let generator = Generator::new(Mode::Bits64, &GROUPS);
    let mut seen = BTreeSet::new();
    let mut wrong = BTreeSet::new();
    for &form in forms(Mode::Bits64).keys() {
        for case in (0..200).filter_map(|seed| generator.case(form, seed)).filter(|c| other_mode(c).is_none()) {
            for insn in case.instructions().iter().filter(|i| GROUPS.contains(&group(i))) {
                let key = Key { pc: insn.pc(), frame: insn.pc() & !(PAGE - 1), mode: case.state(0).code_mode() };
                // One that crosses into the next page is the interpreter's wherever it is.
                let crosses = insn.next_pc() - key.frame > PAGE;
                let why = left(insn);
                if !crosses && knows(&key, insn.bytes()) != why.is_none() {
                    wrong.insert(format!("{:?} {:02x?} at {:#x}: {why:?}", insn.form(), insn.bytes(), insn.pc()));
                }
                seen.insert(format!("{:?}", insn.form()));
            }
        }
    }
    // One that this host's guest isn't offered can't be seen.
    let lacks = |name: &str| Form::values().any(|f| format!("{f:?}") == name && offered().missing(f).is_some());
    let gone: Vec<&str> = LEFT.split_whitespace().filter(|name| !seen.contains(*name) && !lacks(name)).collect();
    assert!(wrong.is_empty() && gone.is_empty(), "{wrong:#?}, and no such form: {gone:?}");
}
