//! SSE, MMX and x87: everything around the operation. Which exception comes first, the memory operand, and
//! the instructions that only move bits, save state or change the x87 and MXCSR control registers. The arithmetic is
//! [`Env::vector`]'s. Written by piece 9.
//!
//! `CpuState::fpu` is an FXSAVE64 image, so its ST slots are relative to TOP and MM*n* is the x87's physical register
//! *n* (SDM 1, 9.2.2). FCS and FDS are 0 always, as on CPUs that no longer save them (CPUID.7.EBX bit 13).

use emu_x86cpu::{CpuState, Exception, Fpu, cr0, cr4, seg};
use emu_x86dec::{Insn, Mem, Op, Operand, Reg};

use crate::access::{
    RAX, address, by, finish, get, linear, misaligned, pair, probe_linear, read, read_linear, set, set_low, write, write_linear,
};
use crate::{Env, Ran};

/// Bits of the x87 status word: the exceptions, their summary, and B, which mirrors the summary (SDM 1, 8.1.3).
mod fsw {
    pub const IE: u16 = 1;
    pub const OE: u16 = 1 << 3;
    pub const UE: u16 = 1 << 4;
    pub const EXCEPTIONS: u16 = 0x3f;
    pub const ES: u16 = 1 << 7;
    pub const B: u16 = 1 << 15;
}

/// Offsets in the FXSAVE64 image.
const FCW: usize = 0;
const FSW: usize = 2;
const FTW: usize = 4;
const FOP: usize = 6;
const FIP: usize = 8;
const FDP: usize = 16;
const MXCSR: usize = 24;
const ST: usize = 32;
const XMM: usize = 160;
/// Where XMM8 starts, which only 64-bit mode saves and loads, and where XMM15 ends.
const XMM8: usize = 288;
const END: usize = 416;

/// The bits of MXCSR that may be set: all 16, DAZ included ([`Fpu::reset`]'s mask).
const MXCSR_BITS: u32 = 0xffff;

pub(crate) fn step<E: Env>(s: &mut CpuState, env: &mut E, insn: &Insn) -> Ran {
    let (_, code) = insn.opcode();
    let ran = match code[0] {
        0xd8..=0xdf => x87(s, env, insn),
        0x9b => wait(s),
        0x0f => {
            let is = |f: fn(Reg) -> bool| insn.operands().any(|o| matches!(o, Operand::Reg(r) if f(r)));
            // SSE instructions that may have no XMM register among their operands: cvtps2pi mm0, [rax].
            use Op::{Cvtpd2pi, Cvtps2pi, Cvtsd2si, Cvtss2si, Cvttpd2pi, Cvttps2pi, Cvttsd2si, Cvttss2si};
            let to_mmx = matches!(insn.op(), Cvtps2pi | Cvttps2pi | Cvtpd2pi | Cvttpd2pi);
            let converts = to_mmx || matches!(insn.op(), Cvtss2si | Cvttss2si | Cvtsd2si | Cvttsd2si);
            let (xmm, mmx) = (converts || is(|r| r.is_xmm()), is(|r| r.is_mm()) || insn.op() == Op::Emms);
            match insn.op() {
                Op::Fxsave | Op::Fxsave64 | Op::Fxrstor | Op::Fxrstor64 => fx(s, env, insn),
                Op::Ldmxcsr | Op::Stmxcsr => allowed(s, true, false).and_then(|()| mxcsr(s, env, insn)),
                _ if xmm || mmx => simd(s, env, insn, xmm, mmx),
                _ => return None,
            }
        }
        _ => return None,
    };
    finish(s, insn, ran)
}

/// What an SSE or MMX instruction checks before its operands (SDM 3A, tables 13-1 and 14-1; SDM 2A, 2.4 and 25.25.3).
fn allowed(s: &CpuState, sse: bool, mmx: bool) -> Result<(), Exception> {
    if s.cr0 & cr0::EM != 0 || sse && s.cr4 & cr4::OSFXSR == 0 {
        return Err(Exception::undefined());
    }
    if s.cr0 & cr0::TS != 0 {
        return Err(Exception::no_fpu());
    }
    if mmx { pending(s) } else { Ok(()) }
}

/// An unmasked x87 exception of an earlier instruction, which every x87 and MMX instruction raises but those that
/// exist to handle it (SDM 1, 8.3.12 and 8.6).
///
/// With CR0.NE clear the CPU would ask for an interrupt over FERR# instead, which only MS-DOS used (SDM 1, 8.7.2).
/// It is #MF here too.
fn pending(s: &CpuState) -> Result<(), Exception> {
    if word(&s.fpu, FSW) & fsw::ES != 0 { Err(Exception::x87()) } else { Ok(()) }
}

fn wait(s: &CpuState) -> Result<(), Exception> {
    if s.cr0 & (cr0::MP | cr0::TS) == cr0::MP | cr0::TS {
        return Err(Exception::no_fpu());
    }
    pending(s)
}

// ---- SSE and MMX

fn simd<E: Env>(s: &mut CpuState, env: &mut E, insn: &Insn, xmm: bool, mmx: bool) -> Result<(), Exception> {
    // CVTPI2PD from memory leaves the x87 alone, and touches no MM register (SDM 2A, CVTPI2PD).
    allowed(s, xmm, mmx)?;
    match insn.op() {
        Op::Emms => {
            set_top(&mut s.fpu, 0);
            s.fpu.0[FTW] = 0;
            Ok(())
        }
        Op::Maskmovq | Op::Maskmovdqu => masked(s, env, insn),
        op if is_move(op) => {
            moves(s, env, insn)?;
            // Even one that only reads an MM register (SDM 1, 9.5.1).
            if mmx {
                enter_mmx(&mut s.fpu);
            }
            Ok(())
        }
        _ => compute(s, env, insn),
    }
}

/// The instructions that only copy bits, whatever the size.
const fn is_move(op: Op) -> bool {
    matches!(
        op,
        Op::Movaps
            | Op::Movapd
            | Op::Movdqa
            | Op::Movups
            | Op::Movupd
            | Op::Movdqu
            | Op::Lddqu
            | Op::Movntdqa
            | Op::Movntps
            | Op::Movntpd
            | Op::Movntdq
            | Op::Movntq
            | Op::Movss
            | Op::Movsd
            | Op::Movlps
            | Op::Movlpd
            | Op::Movhps
            | Op::Movhpd
            | Op::Movhlps
            | Op::Movlhps
            | Op::Movd
            | Op::Movq
            | Op::Movq2dq
            | Op::Movdq2q
    )
}

fn moves<E: Env>(s: &mut CpuState, env: &mut E, insn: &Insn) -> Result<(), Exception> {
    let (to, from) = pair(insn);
    let value = match from {
        Operand::Reg(r) => register(s, r),
        Operand::Mem(m) => {
            let mut bytes = [0; 16];
            let size = usize::from(m.size);
            let at = operand(s, insn, &m, false)?;
            read_linear(s, env, at, by(s), &mut bytes[..size])?;
            u128::from_le_bytes(bytes)
        }
        other => unreachable!("{other:?} in a move"),
    };
    let to = match to {
        Operand::Mem(m) => {
            let value = if matches!(insn.op(), Op::Movhps | Op::Movhpd) { value >> 64 } else { value };
            let stored =
                operand(s, insn, &m, true).and_then(|at| write_linear(s, env, at, by(s), &value.to_le_bytes()[..usize::from(m.size)]));
            if matches!(from, Operand::Reg(r) if r.is_mm()) {
                // TOP is 0 by the time the store faults, and the tags are as they were, on the Intel CPU compared with.
                let tags = s.fpu.0[FTW];
                enter_mmx(&mut s.fpu);
                if stored.is_err() {
                    s.fpu.0[FTW] = tags;
                }
            }
            return stored;
        }
        Operand::Reg(r) => r,
        other => unreachable!("{other:?} in a move"),
    };
    const LOW: u128 = u64::MAX as u128;
    let loads = matches!(from, Operand::Mem(_));
    let old = register(s, to);
    let new = match insn.op() {
        Op::Movss if !loads => old & !0xffff_ffff | value & 0xffff_ffff,
        Op::Movsd if !loads => old & !LOW | value & LOW,
        Op::Movlps | Op::Movlpd => old & !LOW | value & LOW,
        Op::Movhps | Op::Movhpd | Op::Movlhps => old & LOW | value << 64,
        Op::Movhlps => old & !LOW | value >> 64,
        // From the low half of a register, and the rest is 0.
        Op::Movq | Op::Movdq2q | Op::Movq2dq => value & LOW,
        Op::Movd => value & 0xffff_ffff,
        _ => value,
    };
    if to.is_xmm() {
        set_xmm(&mut s.fpu, to.number(), new);
    } else if to.is_mm() {
        set_mm(&mut s.fpu, to.number(), new as u64);
    } else {
        set(s, to, new as u64);
    }
    Ok(())
}

/// `maskmovq` and `maskmovdqu`: the bytes whose mask byte has its top bit set go to DS:RDI. No alignment is asked for.
///
/// Whether a byte that isn't written can fault is the CPU's choice (SDM 2B, MASKMOVDQU). Here all do but those of a low
/// half with nothing to write, and a high half with nothing to write does before the low one, as on the Intel CPUs
/// compared with. The x87 is MMX's by then.
fn masked<E: Env>(s: &mut CpuState, env: &mut E, insn: &Insn) -> Result<(), Exception> {
    let (Some(Operand::Mem(m)), Some(Operand::Reg(data)), Some(Operand::Reg(mask))) = (insn.operand(0), insn.operand(1), insn.operand(2))
    else {
        unreachable!("the operands of {:?}", insn.form())
    };
    let (data, mask) = (register(s, data).to_le_bytes(), register(s, mask).to_le_bytes());
    let size = usize::from(m.size);
    if insn.op() == Op::Maskmovq {
        enter_mmx(&mut s.fpu);
    }
    let (n, offset) = address(s, &m);
    let chosen = |i: usize| mask[i] & 0x80 != 0;
    // Where each half of 8 bytes is.
    let mut halves = [None; 2];
    let order: &[usize] = match (size, (0..8).any(chosen), (8..16).any(|i| i < size && chosen(i))) {
        (8, ..) => &[0],
        (_, true, true) => &[0, 1],
        (_, true, false) => &[1, 0],
        (_, false, _) => &[1],
    };
    for &half in order {
        let at = linear(s, n, offset.wrapping_add(8 * half as u64) & wrap(&m), 8, true)?;
        if misaligned(s, at, 8) {
            return Err(Exception::alignment());
        }
        probe_linear(s, env, at, by(s), 8)?;
        halves[half] = Some(at);
    }
    for i in (0..size).filter(|&i| chosen(i)) {
        let at = halves[i / 8].expect("a half with a byte to store").wrapping_add(i as u64 % 8);
        write_linear(s, env, if s.is_64bit() { at } else { at & 0xffff_ffff }, by(s), &data[i..=i])?;
    }
    Ok(())
}

/// The offsets that the address size has.
const fn wrap(m: &Mem) -> u64 {
    u64::MAX >> (64 - 8 * m.addr_size as u32)
}

/// The linear address of an SSE, MMX or x87 operand of up to 16 bytes, or what is wrong with it but for paging.
fn operand(s: &CpuState, insn: &Insn, m: &Mem, write: bool) -> Result<u64, Exception> {
    let (n, offset) = address(s, m);
    let size = usize::from(m.size);
    if size == 16 {
        // #GP(0), whatever the segment and before what it has against the address (SDM 2A, 2.4: Exceptions Type 1, 2
        // and 4). One that needn't be aligned isn't checked at all.
        let base = if s.is_64bit() && n < seg::FS { 0 } else { s.seg[n].base };
        if must_align(insn.op()) && base.wrapping_add(offset) & 15 != 0 {
            return Err(Exception::protection(0));
        }
        return linear(s, n, offset, size, write);
    }
    let at = linear(s, n, offset, size, write)?;
    // An 80-bit operand is aligned at 8 bytes (SDM 3A, table 7-7).
    let natural = if size == 10 { 8 } else { size };
    if misaligned(s, at, natural) { Err(Exception::alignment()) } else { Ok(at) }
}

/// Whether a 16-byte operand of `op` has to be aligned: all but those that say otherwise (SDM 1, 4.1.1 and 12.10.4).
const fn must_align(op: Op) -> bool {
    use Op::*;
    !matches!(op, Movups | Movupd | Movdqu | Lddqu | Pcmpestri | Pcmpestri64 | Pcmpestrm | Pcmpestrm64 | Pcmpistri | Pcmpistrm)
}

/// The operation on the CPU, with its memory operand read before it, or written after.
fn compute<E: Env>(s: &mut CpuState, env: &mut E, insn: &Insn) -> Result<(), Exception> {
    let Some(m) = insn.mem() else { return env.vector(s, insn, None) };
    let stores = matches!(insn.operand(0), Some(Operand::Mem(_))) && is_store(insn.op());
    let mut bytes = [0; 16];
    let bytes = &mut bytes[..usize::from(m.size)];
    if !stores {
        let at = operand(s, insn, &m, false)?;
        read_linear(s, env, at, by(s), bytes)?;
        return env.vector(s, insn, Some(bytes));
    }
    // An x87 store may move TOP, and has to be undone when memory refuses it.
    let before = s.fpu.clone();
    env.vector(s, insn, Some(bytes))?;
    if insn.opcode().1[0] != 0x0f && unmasked(&s.fpu) & (fsw::IE | fsw::OE | fsw::UE) != 0 {
        // Nothing is stored, whatever the address is; the next instruction raises it (SDM 1, 8.5.1, 8.5.4 and 8.5.5).
        return Ok(());
    }
    let stored = operand(s, insn, &m, true).and_then(|at| write_linear(s, env, at, by(s), bytes));
    stored.inspect_err(|_| s.fpu = before)
}

/// The instructions whose first operand, in memory, is written. An x87 instruction's only operand is its source otherwise.
const fn is_store(op: Op) -> bool {
    matches!(
        op,
        Op::Pextrb
            | Op::Pextrw
            | Op::Pextrd
            | Op::Pextrq
            | Op::Extractps
            | Op::Fst
            | Op::Fstp
            | Op::Fist
            | Op::Fistp
            | Op::Fisttp
            | Op::Fbstp
    )
}

fn mxcsr<E: Env>(s: &mut CpuState, env: &mut E, insn: &Insn) -> Result<(), Exception> {
    let m = memory(insn);
    let (n, offset) = address(s, &m);
    if insn.op() == Op::Stmxcsr {
        return write(s, env, n, offset, 4, s.fpu.mxcsr().into());
    }
    let new = read(s, env, n, offset, 4)? as u32;
    if new & !MXCSR_BITS != 0 {
        return Err(Exception::protection(0));
    }
    s.fpu.0[MXCSR..MXCSR + 4].copy_from_slice(&new.to_le_bytes());
    Ok(())
}

/// `fxsave` and `fxrstor` (SDM 2A). They raise no #MF, and with CR0.EM #NM, not #UD.
fn fx<E: Env>(s: &mut CpuState, env: &mut E, insn: &Insn) -> Result<(), Exception> {
    if s.cr0 & (cr0::EM | cr0::TS) != 0 {
        return Err(Exception::no_fpu());
    }
    let m = memory(insn);
    let (n, offset) = address(s, &m);
    let saves = matches!(insn.op(), Op::Fxsave | Op::Fxsave64);
    // The segment and the first byte, the alignment, the last byte, then the rest, on the Intel CPUs compared with.
    if linear(s, n, offset, 1, saves)? & 15 != 0 {
        return Err(Exception::protection(0));
    }
    last_byte(s, env, &m, saves)?;
    let at = linear(s, n, offset, 512, saves)?;
    // With REX.W the pointers are 64 bits; without, 32 and a selector.
    let wide = matches!(insn.op(), Op::Fxsave64 | Op::Fxrstor64);
    let len = if s.is_64bit() { END } else { XMM8 };
    let mut image = [0; END];
    let image = &mut image[..len];
    let narrow = |image: &mut [u8]| {
        image[FIP + 4..FDP].fill(0);
        image[FDP + 4..MXCSR].fill(0);
    };
    if saves {
        image.copy_from_slice(&s.fpu.0[..len]);
        image[MXCSR + 4..ST].copy_from_slice(&MXCSR_BITS.to_le_bytes());
        if !wide {
            narrow(image);
        }
        return write_linear(s, env, at, by(s), image);
    }
    read_linear(s, env, at, by(s), image)?;
    let new = u32::from_le_bytes([image[MXCSR], image[MXCSR + 1], image[MXCSR + 2], image[MXCSR + 3]]);
    if new & !MXCSR_BITS != 0 {
        return Err(Exception::protection(0));
    }
    if wide {
        // Pointers are canonical: a Xeon 6973P-C, whose linear addresses have 57 bits, copies the top one upwards.
        for at in [FIP, FDP] {
            let pointer = u64::from_le_bytes(std::array::from_fn(|i| image[at + i]));
            image[at..at + 8].copy_from_slice(&((pointer << 7) as i64 >> 7).to_le_bytes());
        }
    } else {
        narrow(image);
    }
    // The mask is the CPU's own.
    s.fpu.0[..MXCSR + 4].copy_from_slice(&image[..MXCSR + 4]);
    s.fpu.0[ST..len].copy_from_slice(&image[ST..]);
    s.fpu.0[FTW + 1] = 0;
    s.fpu.0[FOP + 1] &= 7;
    for i in 0..8 {
        s.fpu.0[ST + 16 * i + 10..ST + 16 * i + 16].fill(0);
    }
    let control = word(&s.fpu, FCW);
    set_control(&mut s.fpu, control);
    Ok(())
}

// ---- x87

fn x87<E: Env>(s: &mut CpuState, env: &mut E, insn: &Insn) -> Result<(), Exception> {
    if s.cr0 & (cr0::EM | cr0::TS) != 0 {
        return Err(Exception::no_fpu());
    }
    // The ones that a handler needs to get at the exception don't raise it (SDM 1, 8.6).
    use Op::{Fnclex, Fndisi, Fneni, Fninit, Fnsave, Fnsetpm, Fnstcw, Fnstenv, Fnstsw};
    if !matches!(insn.op(), Fninit | Fnclex | Fnstcw | Fnstsw | Fnstenv | Fnsave | Fneni | Fndisi | Fnsetpm) {
        pending(s)?;
    }
    match insn.op() {
        Op::Fninit => init(&mut s.fpu),
        Op::Fnclex => {
            let status = word(&s.fpu, FSW) & !(fsw::EXCEPTIONS | 1 << 6 | fsw::ES | fsw::B);
            set_word(&mut s.fpu, FSW, status);
        }
        // What they did on an 8087 and a 287 no later one does (SDM 3B, 24.18.6.6 and the notes around it).
        Op::Fneni | Op::Fndisi | Op::Fnsetpm => {}
        Op::Fnstcw | Op::Fnstsw => {
            let value = word(&s.fpu, if insn.op() == Op::Fnstcw { FCW } else { FSW });
            match insn.operand(0) {
                Some(Operand::Mem(m)) => {
                    let (n, offset) = address(s, &m);
                    write(s, env, n, offset, 2, value.into())?;
                }
                _ => set_low(s, RAX, 2, value.into()),
            }
        }
        Op::Fldcw => {
            let (n, offset) = address(s, &memory(insn));
            let value = read(s, env, n, offset, 2)? as u16;
            set_control(&mut s.fpu, value);
        }
        Op::Fnstenv | Op::Fnsave => {
            let m = memory(insn);
            let mut bytes = [0; 108];
            let bytes = &mut bytes[..usize::from(m.size)];
            let at = block(s, env, &m, true)?;
            let registers = save_environment(s, bytes);
            for (i, to) in bytes[registers..].as_chunks_mut::<10>().0.iter_mut().enumerate() {
                to.copy_from_slice(&s.fpu.0[ST + 16 * i..ST + 16 * i + 10]);
            }
            write_linear(s, env, at, by(s), bytes)?;
            if insn.op() == Op::Fnsave {
                init(&mut s.fpu);
            } else {
                // Every exception is masked after it (SDM 2A, FSTENV).
                let control = word(&s.fpu, FCW) | fsw::EXCEPTIONS;
                set_control(&mut s.fpu, control);
            }
        }
        Op::Fldenv | Op::Frstor => {
            let m = memory(insn);
            let mut bytes = [0; 108];
            let bytes = &mut bytes[..usize::from(m.size)];
            let at = block(s, env, &m, false)?;
            read_linear(s, env, at, by(s), bytes)?;
            let registers = load_environment(s, bytes);
            for (i, from) in bytes[registers..].as_chunks::<10>().0.iter().enumerate() {
                s.fpu.0[ST + 16 * i..ST + 16 * i + 10].copy_from_slice(from);
                s.fpu.0[ST + 16 * i + 10..ST + 16 * i + 16].fill(0);
            }
        }
        _ => {
            compute(s, env, insn)?;
            // Where the last instruction that isn't one of the above was. Its opcode and its operand only when it raised
            // an exception that isn't masked, as every CPU of the last ten years has it (SDM 1, 8.1.8 and 8.1.9.1).
            s.fpu.0[FIP..FIP + 8].copy_from_slice(&insn.pc().to_le_bytes());
            if unmasked(&s.fpu) == 0 {
                return Ok(());
            }
            let code = insn.opcode().1;
            set_word(&mut s.fpu, FOP, u16::from(code[0] & 7) << 8 | u16::from(code[1]));
            if let Some(m) = insn.mem() {
                let offset = address(s, &m).1;
                s.fpu.0[FDP..FDP + 8].copy_from_slice(&offset.to_le_bytes());
            }
        }
    }
    Ok(())
}

/// The state after `fninit` (SDM 2A, FINIT). The registers keep what is in them, and are empty.
fn init(fpu: &mut Fpu) {
    set_top(fpu, 0);
    fpu.0[..MXCSR].fill(0);
    set_word(fpu, FCW, 0x37f);
}

/// The linear address of an environment, or of one with the registers after it.
fn block<E: Env>(s: &CpuState, env: &mut E, m: &Mem, write: bool) -> Result<u64, Exception> {
    let (n, offset) = address(s, m);
    let size = usize::from(m.size);
    // The control word, then the last byte, then the rest, on the Intel CPUs compared with.
    let word = if is_small(size) { 2 } else { 4 };
    let at = linear(s, n, offset, word, write)?;
    if misaligned(s, at, word) {
        return Err(Exception::alignment());
    }
    look(s, env, at, word, write)?;
    last_byte(s, env, m, write)?;
    linear(s, n, offset, size, write)
}

/// What is wrong with the last byte of an operand of the x87's whole state. Its offset wraps at the address size.
fn last_byte<E: Env>(s: &CpuState, env: &mut E, m: &Mem, write: bool) -> Result<(), Exception> {
    let (n, offset) = address(s, m);
    let at = linear(s, n, offset.wrapping_add(u64::from(m.size) - 1) & wrap(m), 1, write)?;
    look(s, env, at, 1, write)
}

/// The page fault of up to 4 bytes, if they have one.
fn look<E: Env>(s: &CpuState, env: &mut E, at: u64, size: usize, write: bool) -> Result<(), Exception> {
    if write { probe_linear(s, env, at, by(s), size) } else { read_linear(s, env, at, by(s), &mut [0; 4][..size]) }
}

/// Whether an environment of this size, or with 80 bytes of registers, is the one with 16-bit fields.
const fn is_small(size: usize) -> bool {
    matches!(size, 14 | 94)
}

/// Real and virtual-8086 mode's format of the pointers: linear addresses, not selectors and offsets (SDM 1, 8.1.10).
fn linear_pointers(s: &CpuState) -> bool {
    s.cr0 & cr0::PE == 0 || s.is_virtual_8086()
}

/// Puts the environment at the start of `bytes` and says where it ends (SDM 1, figures 8-9 to 8-12).
fn save_environment(s: &CpuState, bytes: &mut [u8]) -> usize {
    let fpu = &s.fpu;
    let (ip, dp) = (dword(fpu, FIP), dword(fpu, FDP));
    let op = u32::from(word(fpu, FOP));
    let head = [word(fpu, FCW), word(fpu, FSW), full_tags(fpu)];
    if is_small(bytes.len()) {
        let tail = if linear_pointers(s) {
            [ip as u16, ((ip >> 16 & 0xf) << 12 | op) as u16, dp as u16, ((dp >> 16 & 0xf) << 12) as u16]
        } else {
            [ip as u16, 0, dp as u16, 0]
        };
        for (to, value) in bytes.as_chunks_mut::<2>().0.iter_mut().zip(head.into_iter().chain(tail)) {
            to.copy_from_slice(&value.to_le_bytes());
        }
        return 14;
    }
    // A CPU sets the bits that mean nothing.
    const UNUSED: u32 = 0xffff_0000;
    let tail = if linear_pointers(s) {
        [ip & 0xffff | UNUSED, ip >> 16 << 12 | op, dp & 0xffff | UNUSED, dp >> 16 << 12]
    } else {
        [ip, op << 16, dp, UNUSED]
    };
    for (to, value) in bytes.as_chunks_mut::<4>().0.iter_mut().zip(head.map(|v| u32::from(v) | UNUSED).into_iter().chain(tail)) {
        to.copy_from_slice(&value.to_le_bytes());
    }
    28
}

/// Loads the environment at the start of `bytes` and says where it ends. The registers stay where they are; what
/// ST(0) is changes.
fn load_environment(s: &mut CpuState, bytes: &[u8]) -> usize {
    let small = is_small(bytes.len());
    let field = |n: usize| {
        if small {
            u32::from(u16::from_le_bytes([bytes[2 * n], bytes[2 * n + 1]]))
        } else {
            u32::from_le_bytes([bytes[4 * n], bytes[4 * n + 1], bytes[4 * n + 2], bytes[4 * n + 3]])
        }
    };
    let [control, status, tags] = [0, 1, 2].map(|n| field(n) as u16);
    let [ip, ip_high, dp, dp_high] = [3, 4, 5, 6].map(field);
    let (ip, op, dp) = if linear_pointers(s) {
        let high = |v: u32| if small { (v >> 12 & 0xf) << 16 } else { v >> 12 << 16 };
        (ip & 0xffff | high(ip_high), ip_high & 0x7ff, dp & 0xffff | high(dp_high))
    } else {
        (ip, if small { 0 } else { ip_high >> 16 & 0x7ff }, dp)
    };
    let fpu = &mut s.fpu;
    set_top(fpu, status >> 11 & 7);
    set_word(fpu, FSW, status);
    set_control(fpu, control);
    // Of the two bits a register has, a CPU keeps only whether they say empty (SDM 2A, FXSAVE).
    fpu.0[FTW] = (0..8).fold(0, |all, n| all | u8::from(tags >> (2 * n) & 3 != 3) << n);
    set_word(fpu, FOP, op as u16);
    fpu.0[FIP..FIP + 8].copy_from_slice(&u64::from(ip).to_le_bytes());
    fpu.0[FDP..FDP + 8].copy_from_slice(&u64::from(dp).to_le_bytes());
    if small { 14 } else { 28 }
}

/// The tag word with two bits a register, from what is in them (SDM 1, 8.1.7).
fn full_tags(fpu: &Fpu) -> u16 {
    let top = usize::from(top(fpu));
    (0..8).fold(0, |all, n| {
        let at = ST + 16 * ((n + 8 - top) % 8);
        let mantissa = quad(fpu, at);
        let exponent = word(fpu, at + 8) & 0x7fff;
        let tag = if fpu.0[FTW] >> n & 1 == 0 {
            3
        } else if exponent == 0 && mantissa == 0 {
            1
        } else if exponent == 0 || exponent == 0x7fff || mantissa >> 63 == 0 {
            2
        } else {
            0
        };
        all | tag << (2 * n)
    })
}

// ---- The image

fn word(fpu: &Fpu, at: usize) -> u16 {
    u16::from_le_bytes([fpu.0[at], fpu.0[at + 1]])
}

fn set_word(fpu: &mut Fpu, at: usize, value: u16) {
    fpu.0[at..at + 2].copy_from_slice(&value.to_le_bytes());
}

fn quad(fpu: &Fpu, at: usize) -> u64 {
    u64::from(dword(fpu, at)) | u64::from(dword(fpu, at + 4)) << 32
}

fn dword(fpu: &Fpu, at: usize) -> u32 {
    u32::from(word(fpu, at)) | u32::from(word(fpu, at + 2)) << 16
}

/// The exceptions that are flagged and not masked.
fn unmasked(fpu: &Fpu) -> u16 {
    word(fpu, FSW) & !word(fpu, FCW) & fsw::EXCEPTIONS
}

/// Loads the control word. Bit 6 is always set, 7 and 13 to 15 never. What it unmasks is pending from then on
/// (SDM 2A, FLDCW).
fn set_control(fpu: &mut Fpu, value: u16) {
    set_word(fpu, FCW, value & 0x1f3f | 0x40);
    let status = word(fpu, FSW) & !(fsw::ES | fsw::B);
    set_word(fpu, FSW, if unmasked(fpu) != 0 { status | fsw::ES | fsw::B } else { status });
}

fn top(fpu: &Fpu) -> u16 {
    word(fpu, FSW) >> 11 & 7
}

/// Moves TOP. The image has ST(0) first, so every register changes its slot.
fn set_top(fpu: &mut Fpu, to: u16) {
    let from = top(fpu);
    fpu.0[ST..XMM].rotate_left(16 * usize::from(to.wrapping_sub(from) & 7));
    let status = word(fpu, FSW) & !(7 << 11) | to << 11;
    set_word(fpu, FSW, status);
}

/// What every MMX instruction but EMMS does to the x87: TOP is 0 and no register empty (SDM 1, 9.5.1).
fn enter_mmx(fpu: &mut Fpu) {
    set_top(fpu, 0);
    fpu.0[FTW] = 0xff;
}

/// A register of any kind, zero-extended.
fn register(s: &CpuState, r: Reg) -> u128 {
    if r.is_xmm() {
        let at = XMM + 16 * r.number();
        u128::from(quad(&s.fpu, at)) | u128::from(quad(&s.fpu, at + 8)) << 64
    } else if r.is_mm() {
        quad(&s.fpu, ST + 16 * ((r.number() + 8 - usize::from(top(&s.fpu))) % 8)).into()
    } else {
        get(s, r).into()
    }
}

fn set_xmm(fpu: &mut Fpu, n: usize, value: u128) {
    fpu.0[XMM + 16 * n..XMM + 16 * n + 16].copy_from_slice(&value.to_le_bytes());
}

/// Writes MM*n*, whose exponent and sign become ones.
fn set_mm(fpu: &mut Fpu, n: usize, value: u64) {
    enter_mmx(fpu);
    let at = ST + 16 * n;
    fpu.0[at..at + 8].copy_from_slice(&value.to_le_bytes());
    fpu.0[at + 8..at + 10].fill(0xff);
}

fn memory(insn: &Insn) -> Mem {
    insn.mem().unwrap_or_else(|| unreachable!("{:?} has a memory operand", insn.form()))
}
