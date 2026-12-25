//! `xchg`, `xadd`, `cmpxchg`, `cmpxchg8b` and `cmpxchg16b`, with memory under `lock` or not. Written by piece 2.
//!
//! `add` to `xor`, `inc`, `dec`, `neg`, `not` and the bit tests take `lock` too: they are in `alu`, whose
//! read-modify-write is one access either way.

use emu_x86cpu::{CpuState, Exception, rflags, seg};
use emu_x86dec::{Insn, Op, Operand};

use crate::access::{RAX, RBX, RCX, RDX, address, finish, load, low, mask, modify, pair, set_low, size_of, store, update};
use crate::{Env, Ran, alu};

pub(crate) fn step<E: Env>(s: &mut CpuState, env: &mut E, insn: &Insn) -> Ran {
    let ran = match insn.op() {
        Op::Xchg => exchange(s, env, insn),
        Op::Xadd => exchange_add(s, env, insn),
        Op::Cmpxchg => compare_exchange(s, env, insn),
        Op::Cmpxchg8b | Op::Cmpxchg16b => compare_exchange_pair(s, env, insn),
        _ => return None,
    };
    finish(s, insn, ran)
}

/// Memory is swapped atomically with or without the prefix (SDM 11.1.2.1).
fn exchange<E: Env>(s: &mut CpuState, env: &mut E, insn: &Insn) -> Result<(), Exception> {
    // The one that may be memory comes first, whichever way round the form names them.
    let (a, b) = pair(insn);
    let (memory, register) = if matches!(b, Operand::Mem(_)) { (b, a) } else { (a, b) };
    let new = load(s, env, &register)?;
    let mut old = 0;
    modify(s, env, &memory, true, |value| {
        old = value;
        Some(new)
    })?;
    store(s, env, &register, old)
}

/// The register gets the old value first, so that `xadd rax, rax` leaves the sum (SDM 2B, XADD).
fn exchange_add<E: Env>(s: &mut CpuState, env: &mut E, insn: &Insn) -> Result<(), Exception> {
    let (to, register) = pair(insn);
    let size = size_of(&to);
    let more = load(s, env, &register)?;
    let (mut old, mut sum) = (0, (0, 0));
    let mut run = |value| {
        old = value;
        sum = alu::add(value, more, 0, size);
        sum.0
    };
    if let Operand::Reg(_) = to {
        run(load(s, env, &to)?);
        store(s, env, &register, old)?;
        store(s, env, &to, sum.0)?;
    } else {
        modify(s, env, &to, insn.lock(), |value| Some(run(value)))?;
        store(s, env, &register, old)?;
    }
    s.rflags = s.rflags & !rflags::ARITHMETIC | sum.1;
    Ok(())
}

/// The flags are those of comparing the accumulator with the destination. When they differ the CPU
/// writes back what it read; here nothing is written, which only a device could tell, but the access
/// faults as a write. A 32-bit register that differs keeps its upper half too, on Intel's CPUs and AMD's.
fn compare_exchange<E: Env>(s: &mut CpuState, env: &mut E, insn: &Insn) -> Result<(), Exception> {
    let (to, from) = pair(insn);
    let size = size_of(&to);
    let expected = low(s, RAX, size);
    let new = load(s, env, &from)?;
    let mut old = 0;
    if let Operand::Reg(_) = to {
        old = load(s, env, &to)?;
        if old == expected {
            store(s, env, &to, new)?;
        }
    } else {
        modify(s, env, &to, insn.lock(), |value| {
            old = value;
            (value == expected).then_some(new)
        })?;
    }
    if old != expected {
        set_low(s, RAX, size, old);
    }
    let (_, flags) = alu::sub(expected, old, 0, size);
    s.rflags = s.rflags & !rflags::ARITHMETIC | flags;
    Ok(())
}

/// CMPXCHG8B and CMPXCHG16B, on EDX:EAX and ECX:EBX or their 64-bit halves. Only ZF changes.
fn compare_exchange_pair<E: Env>(s: &mut CpuState, env: &mut E, insn: &Insn) -> Result<(), Exception> {
    let Some(Operand::Mem(mem)) = insn.operand(0) else { unreachable!("{:?} takes memory", insn.form()) };
    let half = if insn.op() == Op::Cmpxchg16b { 8 } else { 4 };
    let pair = |s: &CpuState, upper: usize, lower: usize| u128::from(low(s, upper, half)) << (half * 8) | u128::from(low(s, lower, half));
    let (expected, new) = (pair(s, RDX, RAX), pair(s, RCX, RBX));
    let (n, offset) = address(s, &mem);
    // The larger has to be aligned (SDM 2A, CMPXCHG16B), which comes before the address being canonical.
    let base = if n >= seg::FS { s.seg[n].base } else { 0 };
    if half == 8 && base.wrapping_add(offset) & 15 != 0 {
        return Err(Exception::protection(0));
    }
    let mut old = 0;
    update(s, env, (n, offset), half * 2, insn.lock(), &mut |value| {
        old = value;
        (value == expected).then_some(new)
    })?;
    if old == expected {
        s.rflags |= rflags::ZF;
    } else {
        s.rflags &= !rflags::ZF;
        set_low(s, RAX, half, old as u64 & mask(half));
        set_low(s, RDX, half, (old >> (half * 8)) as u64);
    }
    Ok(())
}
