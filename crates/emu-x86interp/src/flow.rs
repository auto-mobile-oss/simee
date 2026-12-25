//! Jumps, calls, returns, `setcc`, `cmovcc` and `loop`, with `bound` and the undefined instructions. Written by piece 2.
//!
//! Far transfers, `int` and `iret` are piece 8's. A branch to where no code can be is #GP(0) of the branch.

use emu_x86cpu::{CpuState, Exception, rflags, vector};
use emu_x86dec::{Form, Insn, Op, Operand};

use crate::access::{
    RCX, Stack, address, finish, first, load, low, mask, modify, near, next_rip, read, set_low, sign_extend, size_of, store,
};
use crate::{Env, Ran, Step};

use rflags::{CF, OF, PF, SF, ZF};

pub(crate) fn step<E: Env>(s: &mut CpuState, env: &mut E, insn: &Insn) -> Ran {
    use Op::*;
    let taken = match insn.op() {
        Jmp => return jump(s, env, insn),
        Call => return call(s, env, insn),
        Ret => return Some(ret(s, env, insn)),
        Jo | Jno | Jb | Jae | Je | Jne | Jbe | Ja | Js | Jns | Jp | Jnp | Jl | Jge | Jle | Jg => holds(insn.op(), s.rflags),
        Jcxz => low(s, RCX, 2) == 0,
        Jecxz => low(s, RCX, 4) == 0,
        Jrcxz => s.gpr[RCX] == 0,
        Loop | Loope | Loopne => return Some(count_down(s, insn)),
        Seto | Setno | Setb | Setae | Sete | Setne | Setbe | Seta | Sets | Setns | Setp | Setnp | Setl | Setge | Setle | Setg => {
            let value = holds(insn.op(), s.rflags).into();
            let ran = store(s, env, &first(insn), value);
            return finish(s, insn, ran);
        }
        Cmovo | Cmovno | Cmovb | Cmovae | Cmove | Cmovne | Cmovbe | Cmova | Cmovs | Cmovns | Cmovp | Cmovnp | Cmovl | Cmovge | Cmovle
        | Cmovg => {
            let ran = conditional_move(s, env, insn);
            return finish(s, insn, ran);
        }
        Bound => {
            let ran = bound(s, env, insn);
            return finish(s, insn, ran);
        }
        Ud0 | Ud1 | Ud2 => return Some(Err(Exception::undefined())),
        _ => return None,
    };
    let to = if taken { target(s, insn) } else { Ok(next_rip(s, insn)) };
    Some(to.map(|to| go(s, to)))
}

/// Whether the condition in the name of a `jcc`, `setcc` or `cmovcc` holds (SDM 1, appendix B).
fn holds(op: Op, flags: u64) -> bool {
    use Op::*;
    let on = |flag: u64| flags & flag != 0;
    let less = on(SF) != on(OF);
    match op {
        Jo | Seto | Cmovo => on(OF),
        Jno | Setno | Cmovno => !on(OF),
        Jb | Setb | Cmovb => on(CF),
        Jae | Setae | Cmovae => !on(CF),
        Je | Sete | Cmove => on(ZF),
        Jne | Setne | Cmovne => !on(ZF),
        Jbe | Setbe | Cmovbe => on(CF | ZF),
        Ja | Seta | Cmova => !on(CF | ZF),
        Js | Sets | Cmovs => on(SF),
        Jns | Setns | Cmovns => !on(SF),
        Jp | Setp | Cmovp => on(PF),
        Jnp | Setnp | Cmovnp => !on(PF),
        Jl | Setl | Cmovl => less,
        Jge | Setge | Cmovge => !less,
        Jle | Setle | Cmovle => less || on(ZF),
        Jg | Setg | Cmovg => !less && !on(ZF),
        _ => unreachable!("{op:?} has no condition"),
    }
}

fn go(s: &mut CpuState, to: u64) -> Step {
    s.rip = to;
    Step::Next
}

/// The size of the instruction pointer a near branch loads: the operand size, which 64-bit mode fixes at 8.
fn pointer_size(insn: &Insn) -> usize {
    use Form::*;
    match insn.form() {
        // The operand's own size.
        Jmp_rm16 | Jmp_rm32 | Jmp_rm64 | Call_rm16 | Call_rm32 | Call_rm64 => size_of(&first(insn)),
        Retnw | Retnw_imm16 | Call_rel16 | Jmp_rel16 | Jmp_rel8_16 => 2,
        Retnd | Retnd_imm16 | Call_rel32_32 | Jmp_rel32_32 | Jmp_rel8_32 => 4,
        // A conditional branch's target comes from the decoder cut to its size.
        _ => 8,
    }
}

/// Where a relative branch would go, before anything checks it.
fn relative(insn: &Insn) -> u64 {
    match first(insn) {
        Operand::Near(to) => to,
        other => unreachable!("{:?} goes to {other:?}", insn.form()),
    }
}

/// Where a relative branch goes.
fn target(s: &CpuState, insn: &Insn) -> Result<u64, Exception> {
    near(s, relative(insn), pointer_size(insn))
}

/// Where a near `jmp` or `call` would go, before [`near`] checks it; `None` for a far one.
fn destination<E: Env>(s: &CpuState, env: &mut E, insn: &Insn) -> Option<Result<u64, Exception>> {
    use Form::*;
    match insn.form() {
        Jmp_rm16 | Jmp_rm32 | Jmp_rm64 | Call_rm16 | Call_rm32 | Call_rm64 => Some(load(s, env, &first(insn))),
        Jmp_m1616 | Jmp_m1632 | Jmp_m1664 | Jmp_ptr1616 | Jmp_ptr1632 | Call_m1616 | Call_m1632 | Call_m1664 | Call_ptr1616
        | Call_ptr1632 => None,
        _ => Some(Ok(relative(insn))),
    }
}

fn jump<E: Env>(s: &mut CpuState, env: &mut E, insn: &Insn) -> Ran {
    Some(destination(s, env, insn)?.and_then(|to| near(s, to, pointer_size(insn))).map(|to| go(s, to)))
}

/// The stack's faults come before the #GP of a bad target (Intel's and AMD's CPUs, crates/emu-x86diff),
/// though the pseudocode has them the other way round.
fn call<E: Env>(s: &mut CpuState, env: &mut E, insn: &Insn) -> Ran {
    let to = destination(s, env, insn)?;
    let size = pointer_size(insn);
    Some(to.and_then(|to| {
        let mut stack = Stack::of(s);
        let to = match near(s, to, size) {
            Ok(to) => to,
            Err(bad) => return stack.probe_push(s, env, size).and(Err(bad)),
        };
        stack.push(s, env, size, next_rip(s, insn))?;
        stack.commit(s);
        Ok(go(s, to))
    }))
}

fn ret<E: Env>(s: &mut CpuState, env: &mut E, insn: &Insn) -> Result<Step, Exception> {
    let size = pointer_size(insn);
    let mut stack = Stack::of(s);
    let to = stack.pop(s, env, size)?;
    let to = near(s, to, size)?;
    if let Some(Operand::Imm(parameters)) = insn.operand(0) {
        stack.skip(parameters);
    }
    stack.commit(s);
    Ok(go(s, to))
}

/// LOOP, LOOPE and LOOPNE: the address size picks CX, ECX or RCX, and no flag changes.
fn count_down(s: &mut CpuState, insn: &Insn) -> Result<Step, Exception> {
    use Form::*;
    let size = match insn.form() {
        Loop_rel8_16_CX | Loop_rel8_32_CX | Loope_rel8_16_CX | Loope_rel8_32_CX | Loopne_rel8_16_CX | Loopne_rel8_32_CX => 2,
        Loop_rel8_64_RCX | Loope_rel8_64_RCX | Loopne_rel8_64_RCX => 8,
        _ => 4,
    };
    let left = low(s, RCX, size).wrapping_sub(1) & mask(size);
    let zero = s.rflags & ZF != 0;
    let taken = left != 0
        && match insn.op() {
            Op::Loope => zero,
            Op::Loopne => !zero,
            _ => true,
        };
    let to = if taken { target(s, insn)? } else { next_rip(s, insn) };
    set_low(s, RCX, size, left);
    Ok(go(s, to))
}

/// CMOVcc reads its source, and may fault on it, whatever the condition; and it clears the upper half
/// of a 4-byte destination it doesn't move to (SDM 2A, CMOVcc).
fn conditional_move<E: Env>(s: &mut CpuState, env: &mut E, insn: &Insn) -> Result<(), Exception> {
    let from = insn.operand(1).unwrap_or_else(|| unreachable!("{:?} has a source", insn.form()));
    let value = load(s, env, &from)?;
    let moves = holds(insn.op(), s.rflags);
    modify(s, env, &first(insn), false, |_| moves.then_some(value))
}

/// BOUND: #BR for a signed index outside the two bounds in memory, both of which are allowed.
fn bound<E: Env>(s: &mut CpuState, env: &mut E, insn: &Insn) -> Result<(), Exception> {
    let (index, Some(Operand::Mem(mem))) = (first(insn), insn.operand(1)) else { unreachable!("BOUND takes memory") };
    let size = size_of(&index);
    let index = load(s, env, &index)?;
    let (n, offset) = address(s, &mem);
    let after = offset.wrapping_add(size as u64) & mask(mem.addr_size.into());
    let (lower, upper) = (read(s, env, n, offset, size)?, read(s, env, n, after, size)?);
    let signed = |value: u64| sign_extend(value, size) as i64;
    if signed(index) < signed(lower) || signed(index) > signed(upper) {
        return Err(Exception { vector: vector::BR, code: None, address: None });
    }
    Ok(())
}
