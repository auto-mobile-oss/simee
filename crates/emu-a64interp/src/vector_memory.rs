//! Loads and stores of the V registers: one, a pair, and the structures of `LD1` to `LD4` and
//! `ST1` to `ST4`.

use emu_a64cpu::Exception;
use emu_a64dec::{Addr, Args, Insn, Op, Reg};

use crate::fp::{set_v, v};
use crate::mmu::Kind;
use crate::vector::{put, repeat};
use crate::{Cx, Done, Env, Ran, integer};

/// The low `bytes` bytes.
fn low(value: u128, bytes: u32) -> u128 {
    value & (u128::MAX >> (128 - 8 * bytes))
}

fn writeback<E>(cx: &mut Cx<'_, E>, to: Option<(Reg, u64)>) {
    if let Some((rn, value)) = to {
        integer::write(cx.cpu, true, rn, value);
    }
}

pub(crate) fn execute<E: Env>(cx: &mut Cx<'_, E>, insn: &Insn) -> Ran {
    use Op::*;
    let store = matches!(insn.op, Str | Stur | Stp | Stnp | St1 | St2 | St3 | St4);
    let kind = if store { Kind::Write } else { Kind::Read };
    match insn.args {
        Args::Mem { size, rt, addr, .. } => {
            let target = cx.target(addr)?;
            let bytes = size.bytes();
            let span = cx.span(target.address, bytes as u8, kind, false, false)?;
            if store {
                cx.store(span, low(v(cx.cpu, rt), bytes))?;
            } else {
                let value = cx.load(span)?;
                set_v(cx.cpu, rt, value);
            }
            writeback(cx, target.writeback);
        }
        Args::Pair { size, rt, rt2, addr, .. } => {
            // Loading one register twice is CONSTRAINED UNPREDICTABLE: undefined, as Apple's CPUs
            // have it.
            if !store && rt == rt2 {
                return Err(Exception::undefined());
            }
            let target = cx.target(addr)?;
            let bytes = size.bytes();
            let first = cx.span(target.address, bytes as u8, kind, false, false)?;
            let second = cx.span(target.address.wrapping_add(u64::from(bytes)), bytes as u8, kind, false, false)?;
            if store {
                let (a, b) = (low(v(cx.cpu, rt), bytes), low(v(cx.cpu, rt2), bytes));
                cx.store(first, a)?;
                cx.store(second, b)?;
            } else {
                let (a, b) = (cx.load(first)?, cx.load(second)?);
                set_v(cx.cpu, rt, a);
                set_v(cx.cpu, rt2, b);
            }
            writeback(cx, target.writeback);
        }
        Args::Structure { .. } => return structure(cx, insn, store),
        _ => return Err(Exception::undefined()),
    }
    Ok(Done::Next)
}

/// Each element is its own access. A load changes no register until every element is read; a
/// store that faults may have written some.
fn structure<E: Env>(cx: &mut Cx<'_, E>, insn: &Insn, store: bool) -> Ran {
    use Op::*;
    let Args::Structure { size, q, rt, count, lane, addr } = insn.args else { return Err(Exception::undefined()) };
    let (step, replicate) = match insn.op {
        Ld1 | St1 => (1, false),
        Ld2 | St2 => (2, false),
        Ld3 | St3 => (3, false),
        Ld4 | St4 => (4, false),
        Ld1r => (1, true),
        Ld2r => (2, true),
        Ld3r => (3, true),
        Ld4r => (4, true),
        _ => return Err(Exception::undefined()),
    };
    let (rn, after) = match addr {
        Addr::Offset { rn, .. } => (rn, None),
        Addr::Post { rn, imm } => (rn, Some(imm as u64)),
        Addr::PostReg { rn, rm } => (rn, Some(integer::read(cx.cpu, true, rm))),
        _ => return Err(Exception::undefined()),
    };
    let base = cx.base(rn)?;
    let bytes = size.bytes();
    let bits = 8 * bytes;
    let count = u32::from(count.clamp(1, 4));
    // Which registers, how many structures of how many registers each, and which element.
    let elements = if lane.is_some() || replicate { 1 } else { (if q { 16 } else { 8 }) / bytes };
    let repeats = (count / step).max(1);
    let mut registers: [u128; 4] = core::array::from_fn(|i| v(cx.cpu, rt.wrapping_add(i as u8)));
    // A load of whole registers leaves nothing of what was there.
    if !store && lane.is_none() {
        registers = [0; 4];
    }
    let kind = if store { Kind::Write } else { Kind::Read };
    let mut address = base;
    for r in 0..repeats {
        for e in 0..elements {
            for s in 0..step {
                let register = ((r + s) % 4) as usize;
                let at = lane.map_or(e, u32::from);
                let span = cx.span(address, bytes as u8, kind, false, false)?;
                if store {
                    cx.store(span, low(registers[register] >> (at * bits), bytes))?;
                } else {
                    let value = cx.load(span)? as u64;
                    if replicate {
                        registers[register] = low(repeat(value, bits), if q { 16 } else { 8 });
                    } else {
                        put(&mut registers[register], at, bits, value);
                    }
                }
                address = address.wrapping_add(u64::from(bytes));
            }
        }
    }
    if !store {
        for (i, value) in registers.iter().enumerate().take(count as usize) {
            set_v(cx.cpu, rt.wrapping_add(i as u8), *value);
        }
    }
    if let Some(by) = after {
        integer::write(cx.cpu, true, rn, base.wrapping_add(by));
    }
    Ok(Done::Next)
}
