//! Every form the decoder has, found by trying opcodes, against rules that hold for all of them.

use std::collections::HashSet;

use super::*;
use emu_x86dec::{Feature, Form, Op, Operand, Reg};
use rflags::{AF, ARITHMETIC, CF, OF, PF, SF, ZF};

const MODES: [Mode; 3] = [Mode::Bits16, Mode::Bits32, Mode::Bits64];

/// Calls `f` with one encoding of every form of `mode`, with and without memory and `lock`.
fn every(mode: Mode, mut f: impl FnMut(&[u8], &Insn)) {
    let mut seen = HashSet::new();
    let prefixes: &[&[u8]] = &[&[], &[0x66], &[0x67], &[0xf2], &[0xf3], &[0xf0], &[0x66, 0xf0], &[0x66, 0xf2], &[0x66, 0xf3]];
    let rex: &[&[u8]] = if mode == Mode::Bits64 { &[&[], &[0x48]] } else { &[&[]] };
    let maps: [&[u8]; 4] = [&[], &[0x0f], &[0x0f, 0x38], &[0x0f, 0x3a]];
    for prefix in prefixes {
        for rex in rex {
            for map in maps {
                for opcode in 0..=u8::MAX {
                    // Every register field, with [rbx] and with register 1.
                    for modrm in (0..8u8).flat_map(|reg| [reg << 3 | 3, reg << 3 | 0xc1]) {
                        let bytes = [prefix, *rex, map, &[opcode, modrm, 2, 0x40, 0, 0, 0, 0, 0, 0]].concat();
                        let Ok(insn) = decode(&Model::ANDROID_ALL, mode, &bytes, CODE) else { continue };
                        if seen.insert((insn.form(), insn.mem().map(|m| m.addr_size), insn.lock(), insn.rep(), insn.repne())) {
                            f(&bytes[..insn.len()], &insn);
                        }
                    }
                }
            }
        }
    }
}

/// Whether the integer core runs it; it does, if so.
fn integer(s: &mut CpuState, ram: &mut Ram, insn: &Insn) -> crate::Ran {
    crate::mov::step(s, ram, insn)
        .or_else(|| crate::alu::step(s, ram, insn))
        .or_else(|| crate::flow::step(s, ram, insn))
        .or_else(|| crate::string::step(s, ram, insn))
        .or_else(|| crate::atomic::step(s, ram, insn))
}

/// Forms for the system instructions' piece and the vector piece.
fn others(insn: &Insn) -> bool {
    use Op::*;
    let far = matches!(insn.operand(0), Some(Operand::Far { .. })) || matches!(insn.mem(), Some(m) if matches!(m.size, 6 | 10));
    let segment = |o: &Operand| matches!(o, Operand::Reg(r) if !r.is_gpr());
    let system = match insn.op() {
        Jmp | Call => far || matches!(insn.form(), Form::Jmp_m1616 | Form::Call_m1616),
        Mov => insn.operand(0).as_ref().is_some_and(segment) || matches!(insn.operand(1), Some(Operand::Reg(r)) if r.is_cr() || r.is_dr()),
        Pop => insn.operand(0).as_ref().is_some_and(segment),
        Arpl | Cli | Clts | Cpuid | Hlt | In | Int | Int1 | Int3 | Into | Invd | Invlpg | Invpcid | Iret | Iretd | Iretq | Lar | Lds
        | Les | Lfs | Lgdt | Lgs | Lidt | Lldt | Lmsw | Lsl | Lss | Ltr | Out | Rdfsbase | Rdgsbase | Rdmsr | Rdpmc | Rdrand | Rdseed
        | Rdtsc | Rdtscp | Retf | Rsm | Sgdt | Sidt | Sldt | Smsw | Stac | Clac | Sti | Str | Swapgs | Syscall | Sysenter | Sysexit
        | Sysexitq | Sysret | Sysretq | Verr | Verw | Wbinvd | Wrfsbase | Wrgsbase | Wrmsr => true,
        _ => false,
    };
    // `wait` is older than the x87's feature.
    let vector = insn.op() == Wait
        || insn.form().cpuid_features().iter().any(|f| {
            use Feature as F;
            matches!(
                f,
                F::FPU
                    | F::FPU287
                    | F::FPU387
                    | F::MMX
                    | F::FXSR
                    | F::SSE
                    | F::SSE2
                    | F::SSE3
                    | F::SSSE3
                    | F::SSE4_1
                    | F::SSE4_2
                    | F::SHA
                    | F::AES
                    | F::PCLMULQDQ
            )
        });
    system || vector
}

/// Registers that make every memory operand of [`every`] land in [`DATA`]'s page, and most divisions fit.
fn start(mode: Mode) -> CpuState {
    let mut s = state(mode);
    s.gpr = [0x11, 3, 0, DATA, STACK, DATA - 0x100, DATA + 0x200, DATA + 0x300, 8, 9, 10, 11, 12, 13, 14, 15];
    s
}

#[test]
fn every_form_belongs_to_somebody() {
    for mode in MODES {
        let mut ours = 0;
        every(mode, |bytes, insn| {
            if integer(&mut start(mode), &mut Ram::default(), insn).is_some() {
                ours += 1;
            } else {
                assert!(others(insn), "{mode:?} {bytes:02x?}: nobody runs {:?}", insn.form());
            }
        });
        assert!(ours > 500, "{mode:?}: only {ours} encodings are the integer core's");
    }
}

/// The rule of [`step`]: after an error everything is as before. Each byte an instruction touches is made to fault in turn.
#[test]
fn a_fault_at_any_byte_changes_nothing() {
    let mut faults = 0;
    for mode in MODES {
        for fill in [0, 1] {
            every(mode, |bytes, insn| {
                // Strings count their iterations as done: `strings` has them.
                if insn.rep() || insn.repne() {
                    return;
                }
                let s = start(mode);
                let empty = Ram { fill, ..Ram::default() };
                let (mut after, mut ram) = (s.clone(), empty.clone());
                let Some(ran) = integer(&mut after, &mut ram, insn) else { return };
                if ran.is_err() {
                    assert_eq!((&after, &ram), (&s, &empty), "{mode:?} {bytes:02x?} changed something before {ran:?}");
                }
                for (at, write) in ram.touched {
                    let mut ram = empty.clone();
                    if write { &mut ram.no_write } else { &mut ram.no_read }.insert(at);
                    let before = ram.clone();
                    let mut after = s.clone();
                    let error = integer(&mut after, &mut ram, insn).expect("the same instruction").expect_err("a fault");
                    assert_eq!((&after, &ram), (&s, &before), "{mode:?} {bytes:02x?} changed something before a fault at {at:x}");
                    assert_eq!(error.vector, vector::PF, "{mode:?} {bytes:02x?}");
                    faults += 1;
                }
            });
        }
    }
    assert!(faults > 5_000, "only {faults} faults");
}

/// #AC at CPL 3 for exactly the instructions that make a misaligned access, and nothing done.
#[test]
fn misaligned_data_raises_ac_when_it_is_checked() {
    for mode in [Mode::Bits32, Mode::Bits64] {
        let mut checks = 0;
        every(mode, |bytes, insn| {
            for off in 0..8 {
                let mut s = user(start(mode));
                s.gpr[3] += off;
                s.gpr[4] += off;
                s.gpr[5] += off;
                s.gpr[6] += off;
                s.rflags |= rflags::AC;
                let mut ram = Ram::default();
                let (mut after, mut checked) = (s.clone(), s.clone());
                let Some(ran) = integer(&mut after, &mut ram, insn) else { return };
                checked.cr0 |= cr0::AM;
                let before = checked.clone();
                let strict = integer(&mut checked, &mut Ram::default(), insn).expect("the same instruction");
                if ram.accesses.iter().any(|&(at, len)| !at.is_multiple_of(len as u64)) {
                    assert_eq!(strict, Err(Exception::alignment()), "{mode:?} {bytes:02x?} off by {off}");
                    assert_eq!(checked.gpr, before.gpr, "{mode:?} {bytes:02x?}");
                    checks += 1;
                } else {
                    assert_eq!(strict, ran, "{mode:?} {bytes:02x?} off by {off}");
                }
            }
        });
        assert!(checks > 1_000, "{mode:?}: only {checks}");
    }
}

/// The decoder's own table of flags, which nothing here reads, against what happens to them.
#[test]
fn flags_change_as_the_decoder_says() {
    for mode in MODES {
        every(mode, |bytes, insn| {
            for before in [0, ARITHMETIC, CF | ZF, SF | OF | PF, AF | CF] {
                for (a, c) in [(0x11, 3), (u64::MAX, 1), (0, 0), (0x8000_8080, 9)] {
                    let mut s = start(mode);
                    (s.gpr[0], s.gpr[1]) = (a, c);
                    s.rflags = rflags::ONE | before;
                    let (mut after, says) = (s.clone(), insn.flags());
                    let Some(Ok(_)) = integer(&mut after, &mut Ram { fill: 1, ..Ram::default() }, insn) else { continue };
                    // Count 0 is a case of its own, and POPF loads what it finds.
                    let count_zero = matches!(insn.operand(insn.operands().count().saturating_sub(1) as u32), Some(Operand::Reg(Reg::CL)))
                        && c & 31 == 0;
                    if matches!(insn.op(), Op::Popf | Op::Popfd | Op::Popfq) || count_zero {
                        continue;
                    }
                    let name = format!("{mode:?} {bytes:02x?} {:?} flags {before:x}", insn.form());
                    let undefined = crate::undefined_flags_in(&s, insn);
                    let may = says.written | says.cleared | says.set | says.undefined;
                    assert_eq!((after.rflags ^ s.rflags) & !may, 0, "{name}: changed more than {may:x}");
                    assert_eq!(after.rflags & says.cleared & !undefined, 0, "{name}: {:x} are 0 afterwards", says.cleared);
                    assert_eq!(!after.rflags & says.set, 0, "{name}: {:x} are 1 afterwards", says.set);
                    assert_eq!((after.rflags ^ s.rflags) & undefined, 0, "{name}: an undefined flag didn't stay");
                    assert_eq!(undefined & !may, 0, "{name}: {undefined:x} undefined, but never touched");
                    assert_eq!(undefined & !crate::undefined_flags(insn.form()), 0, "{name}: more than its form may");
                    if says.undefined & !undefined != 0 {
                        // Shifts by CL: the decoder doesn't know the count. Nothing else.
                        assert!(insn.operands().any(|o| o == Operand::Reg(Reg::CL)), "{name}: {:x} are undefined", says.undefined);
                    }
                }
            }
        });
    }
}
