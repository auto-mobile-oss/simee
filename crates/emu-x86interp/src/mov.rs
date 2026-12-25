//! Moves, extensions, `lea`, the stack, and instructions that do nothing. Written by piece 2.
//!
//! Moves to segment, control and debug registers are piece 8's; reading a segment register's selector is here.

use std::sync::atomic::{Ordering, fence};

use emu_x86cpu::{CpuState, Exception, rflags, seg};
use emu_x86dec::{Form, Insn, Op, Operand, Reg};

use crate::access::{
    RAX, RBP, RBX, RCX, RDI, RDX, RSI, RSP, Stack, address, finish, get, load, low, mask, read, segment, set, set_low, sign_extend,
    size_of, store,
};
use crate::{Env, Ran};

pub(crate) fn step<E: Env>(s: &mut CpuState, env: &mut E, insn: &Insn) -> Ran {
    let ran = match insn.op() {
        Op::Mov => return mov(s, env, insn),
        Op::Push => push(s, env, insn),
        Op::Pop => return pop(s, env, insn),
        Op::Lea => lea(s, insn),
        Op::Movzx | Op::Movnti => {
            let (to, from) = two(insn);
            load(s, env, &from).and_then(|value| store(s, env, &to, value))
        }
        Op::Movsx | Op::Movsxd => {
            let (to, from) = two(insn);
            load(s, env, &from).and_then(|value| store(s, env, &to, sign_extend(value, size_of(&from))))
        }
        // CET's endbr32 and endbr64 decode as these: the guest isn't offered CET.
        Op::Nop | Op::Reservednop | Op::Pause => Ok(()),
        // Hints (SDM 2B, PREFETCHh): no fault, whatever the address.
        Op::Prefetchnta | Op::Prefetcht0 | Op::Prefetcht1 | Op::Prefetcht2 | Op::Prefetchw => Ok(()),
        // Checked as a load of one byte is (SDM 2A, CLFLUSH).
        Op::Clflush => {
            let mem = one(insn);
            load_byte(s, env, &mem)
        }
        Op::Lfence | Op::Mfence | Op::Sfence => {
            fence(Ordering::SeqCst);
            Ok(())
        }
        Op::Cbw => widen(s, 1, 2),
        Op::Cwde => widen(s, 2, 4),
        Op::Cdqe => widen(s, 4, 8),
        Op::Cwd => spread(s, 2),
        Op::Cdq => spread(s, 4),
        Op::Cqo => spread(s, 8),
        Op::Bswap => {
            if let Operand::Reg(r) = one(insn) {
                let value = get(s, r);
                match r.size() {
                    4 => set(s, r, (value as u32).swap_bytes().into()),
                    8 => set(s, r, value.swap_bytes()),
                    // Undefined for 16 bits: the register stays.
                    _ => {}
                }
            }
            Ok(())
        }
        Op::Xlatb => load(s, env, &one(insn)).map(|value| set_low(s, RAX, 1, value)),
        Op::Pusha => push_all(s, env, 2),
        Op::Pushad => push_all(s, env, 4),
        Op::Popa => pop_all(s, env, 2),
        Op::Popad => pop_all(s, env, 4),
        Op::Pushf => push_flags(s, env, 2),
        Op::Pushfd => push_flags(s, env, 4),
        Op::Pushfq => push_flags(s, env, 8),
        Op::Popf => pop_flags(s, env, 2),
        Op::Popfd => pop_flags(s, env, 4),
        Op::Popfq => pop_flags(s, env, 8),
        Op::Enter => enter(s, env, insn),
        Op::Leave => leave(s, env, insn),
        _ => return None,
    };
    finish(s, insn, ran)
}

/// The first operand of an instruction that has one.
fn one(insn: &Insn) -> Operand {
    insn.operand(0).unwrap_or_else(|| unreachable!("{:?} has an operand", insn.form()))
}

/// The first two operands of an instruction that has them: destination and source.
fn two(insn: &Insn) -> (Operand, Operand) {
    insn.operand(0).zip(insn.operand(1)).unwrap_or_else(|| unreachable!("{:?} has two operands", insn.form()))
}

fn mov<E: Env>(s: &mut CpuState, env: &mut E, insn: &Insn) -> Ran {
    let (to, from) = two(insn);
    if matches!(to, Operand::Reg(r) if !r.is_gpr()) {
        return None;
    }
    let value = match from {
        Operand::Reg(r) if !r.is_gpr() => Ok(s.seg[segment(r)?].selector.into()),
        _ => load(s, env, &from),
    };
    let ran = value.and_then(|value| store(s, env, &to, value));
    finish(s, insn, ran)
}

fn lea(s: &mut CpuState, insn: &Insn) -> Result<(), Exception> {
    if let (Operand::Reg(to), Operand::Mem(mem)) = two(insn) {
        let (_, offset) = address(s, &mem);
        set(s, to, offset);
    }
    Ok(())
}

fn load_byte<E: Env>(s: &CpuState, env: &mut E, operand: &Operand) -> Result<(), Exception> {
    if let Operand::Mem(mem) = operand {
        let (n, offset) = address(s, mem);
        read(s, env, n, offset, 1)?;
    }
    Ok(())
}

/// CBW, CWDE and CDQE: the accumulator's low `from` bytes, sign-extended to `to`.
fn widen(s: &mut CpuState, from: usize, to: usize) -> Result<(), Exception> {
    let value = sign_extend(low(s, RAX, from), from);
    set_low(s, RAX, to, value);
    Ok(())
}

/// CWD, CDQ and CQO: the accumulator's sign in every bit of the data register.
fn spread(s: &mut CpuState, size: usize) -> Result<(), Exception> {
    let sign = sign_extend(low(s, RAX, size), size) as i64 >> 63;
    set_low(s, RDX, size, sign as u64);
    Ok(())
}

fn push<E: Env>(s: &mut CpuState, env: &mut E, insn: &Insn) -> Result<(), Exception> {
    let operand = one(insn);
    let mut stack = Stack::of(s);
    match operand {
        Operand::Reg(r) if let Some(n) = segment(r) => {
            let selector = s.seg[n].selector.into();
            match insn.form() {
                Form::Pushq_FS | Form::Pushq_GS => stack.push(s, env, 8, selector)?,
                // 4 bytes of stack, of which only 2 are written on every recent CPU (SDM 2B, PUSH).
                Form::Pushd_CS | Form::Pushd_DS | Form::Pushd_ES | Form::Pushd_FS | Form::Pushd_GS | Form::Pushd_SS => {
                    stack.skip(2u64.wrapping_neg());
                    stack.push(s, env, 2, selector)?;
                }
                _ => stack.push(s, env, 2, selector)?,
            }
        }
        Operand::Imm(value) => {
            let size = match insn.form() {
                Form::Push_imm16 | Form::Pushw_imm8 => 2,
                Form::Pushd_imm32 | Form::Pushd_imm8 => 4,
                _ => 8,
            };
            stack.push(s, env, size, value)?;
        }
        _ => {
            let value = load(s, env, &operand)?;
            stack.push(s, env, size_of(&operand), value)?;
        }
    }
    stack.commit(s);
    Ok(())
}

fn pop<E: Env>(s: &mut CpuState, env: &mut E, insn: &Insn) -> Ran {
    let to = one(insn);
    if matches!(to, Operand::Reg(r) if !r.is_gpr()) {
        return None;
    }
    let ran = pop_to(s, env, &to);
    finish(s, insn, ran)
}

/// RSP moves first: `pop rsp` then overwrites it, and `pop [rsp]` stores where it now points (SDM 2B, POP).
fn pop_to<E: Env>(s: &mut CpuState, env: &mut E, to: &Operand) -> Result<(), Exception> {
    let before = s.gpr[RSP];
    let mut stack = Stack::of(s);
    let value = stack.pop(s, env, size_of(to))?;
    stack.commit(s);
    let stored = store(s, env, to, value);
    if stored.is_err() {
        s.gpr[RSP] = before;
    }
    stored
}

/// In the order PUSHA pushes them; RSP's value is the one before.
const ALL: [usize; 8] = [RAX, RCX, RDX, RBX, RSP, RBP, RSI, RDI];

fn push_all<E: Env>(s: &mut CpuState, env: &mut E, size: usize) -> Result<(), Exception> {
    let mut stack = Stack::of(s);
    for _ in ALL {
        stack.probe_push(s, env, size)?;
    }
    let mut stack = Stack::of(s);
    for n in ALL {
        stack.push(s, env, size, low(s, n, size))?;
    }
    stack.commit(s);
    Ok(())
}

fn pop_all<E: Env>(s: &mut CpuState, env: &mut E, size: usize) -> Result<(), Exception> {
    let mut stack = Stack::of(s);
    let mut values = [0; 8];
    for value in values.iter_mut().rev() {
        *value = stack.pop(s, env, size)?;
    }
    for (n, value) in ALL.into_iter().zip(values) {
        // The image's RSP is skipped.
        if n != RSP {
            set_low(s, n, size, value);
        }
    }
    stack.commit(s);
    Ok(())
}

fn push_flags<E: Env>(s: &mut CpuState, env: &mut E, size: usize) -> Result<(), Exception> {
    // Below IOPL 3 virtual-8086 mode may not (SDM 2B, PUSHF).
    if s.is_virtual_8086() && s.rflags & rflags::IOPL != rflags::IOPL {
        return Err(Exception::protection(0));
    }
    let mut stack = Stack::of(s);
    stack.push(s, env, size, s.rflags & !(rflags::VM | rflags::RF))?;
    stack.commit(s);
    Ok(())
}

fn pop_flags<E: Env>(s: &mut CpuState, env: &mut E, size: usize) -> Result<(), Exception> {
    let loaded = s.popf_mask(size as u8)?;
    let mut stack = Stack::of(s);
    let value = stack.pop(s, env, size)?;
    stack.commit(s);
    s.rflags = s.rflags & !(loaded | rflags::RF) | value & loaded;
    Ok(())
}

/// ENTER (SDM 2A; APM 3, whose text says that RBP is written by operand size and RSP by the stack's).
fn enter<E: Env>(s: &mut CpuState, env: &mut E, insn: &Insn) -> Result<(), Exception> {
    let (Operand::Imm(room), Operand::Imm(level)) = two(insn) else { unreachable!("ENTER takes two immediates") };
    let level = level & 31;
    let size = match insn.form() {
        Form::Enterw_imm16_imm8 => 2,
        Form::Enterd_imm16_imm8 => 4,
        _ => 8,
    };
    // The enclosing frames' pointers, which the frame before this one holds below its own.
    let mut outer = Stack::of(s);
    outer.sp = low(s, RBP, outer.width);

    // Everything that can fault, before anything is written. The last is the check of the new stack
    // pointer: a write there has to be possible.
    let (mut from, mut stack) = (outer, Stack::of(s));
    stack.probe_push(s, env, size)?;
    for _ in 1..level {
        from.skip((size as u64).wrapping_neg());
        read(s, env, seg::SS, from.sp, size)?;
        stack.probe_push(s, env, size)?;
    }
    if level > 0 {
        stack.probe_push(s, env, size)?;
    }
    stack.skip(room.wrapping_neg());
    let end = stack;
    stack.skip(size as u64);
    stack.probe_push(s, env, size)?;

    let (mut from, mut stack) = (outer, Stack::of(s));
    stack.push(s, env, size, low(s, RBP, size))?;
    // All of RSP, of which a 16-bit stack only moves the low half.
    let frame = s.gpr[RSP] & !mask(stack.width) | stack.sp;
    for _ in 1..level {
        from.skip((size as u64).wrapping_neg());
        let value = read(s, env, seg::SS, from.sp, size)?;
        stack.push(s, env, size, value)?;
    }
    if level > 0 {
        stack.push(s, env, size, frame)?;
    }
    end.commit(s);
    set_low(s, RBP, size, frame);
    Ok(())
}

fn leave<E: Env>(s: &mut CpuState, env: &mut E, insn: &Insn) -> Result<(), Exception> {
    let size = match insn.form() {
        Form::Leavew => 2,
        Form::Leaved => 4,
        _ => 8,
    };
    let mut stack = Stack::of(s);
    stack.sp = s.gpr[RBP] & mask(stack.width);
    let value = stack.pop(s, env, size)?;
    stack.commit(s);
    set_low(s, RBP, size, value);
    Ok(())
}
