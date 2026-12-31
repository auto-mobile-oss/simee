//! Exclusives, ordered accesses, compare-and-swap and the other atomics (Arm ARM B2.9 and the
//! instructions' descriptions). Without FEAT_LSE2 each needs its address aligned to its size.

use emu_a64cpu::{Exception, Monitor};
use emu_a64dec::{Args, Insn, Op, Reg, Size};

use crate::memory::fence;
use crate::mmu::Kind;
use crate::{Cx, Done, Env, Ran, integer};

/// The register after `r`, for the pairs of `CASP`.
fn next(r: Reg) -> Reg {
    Reg::zr(r.index() as u32 + 1)
}

/// Two registers as one value of twice `size` bytes, or one.
fn pack<E: Env>(cx: &Cx<'_, E>, size: Size, first: Reg, second: Option<Reg>) -> u128 {
    let sf = size == Size::D;
    let mask = u128::MAX >> (128 - 8 * size.bytes().min(16));
    let low = u128::from(integer::read(cx.cpu, sf, first)) & mask;
    match second {
        None => low,
        Some(r) => low | ((u128::from(integer::read(cx.cpu, sf, r)) & mask) << (8 * size.bytes().min(8))),
    }
}

fn unpack<E: Env>(cx: &mut Cx<'_, E>, size: Size, value: u128, first: Reg, second: Option<Reg>) {
    let mask = u128::MAX >> (128 - 8 * size.bytes().min(16));
    integer::write(cx.cpu, true, first, (value & mask) as u64);
    if let Some(r) = second {
        integer::write(cx.cpu, true, r, ((value >> (8 * size.bytes().min(8))) & mask) as u64);
    }
}

pub(crate) fn execute<E: Env>(cx: &mut Cx<'_, E>, insn: &Insn) -> Ran {
    match insn.args {
        Args::Exclusive { size, rs, rt, rt2, rn } => exclusive(cx, insn.op, size, [rs, rt, rt2, rn]),
        Args::Atomic { size, acquire, release, rs, rt, rn } => atomic(cx, insn.op, size, acquire, release, [rs, rt, rn]),
        _ => Err(Exception::undefined()),
    }
}

fn exclusive<E: Env>(cx: &mut Cx<'_, E>, op: Op, size: Size, [rs, rt, rt2, rn]: [Reg; 4]) -> Ran {
    use Op::*;
    let pair = matches!(op, Ldxp | Ldaxp | Stxp | Stlxp);
    let load = matches!(op, Ldxr | Ldaxr | Ldxp | Ldaxp | Ldar);
    let exclusive = !matches!(op, Ldar | Stlr);
    let bytes = (size.bytes() * if pair { 2 } else { 1 }) as u8;
    let address = cx.base(rn)?;
    let second = pair.then_some(rt2);
    if load {
        let span = cx.span(address, bytes, Kind::Read, false, true)?;
        let value = cx.load(span)?;
        if exclusive {
            cx.cpu.monitor = Some(Monitor { address: span.first, size: bytes, value });
        }
        if !matches!(op, Ldxr | Ldxp) {
            fence();
        }
        unpack(cx, size, value, rt, second);
        return Ok(Done::Next);
    }
    let span = cx.span(address, bytes, Kind::Write, false, true)?;
    let value = pack(cx, size, rt, second);
    if !matches!(op, Stxr | Stxp) {
        fence();
    }
    if !exclusive {
        cx.store(span, value)?;
        // A later load-acquire is ordered after this store, and the host's plain store and fenced load aren't.
        fence();
        return Ok(Done::Next);
    }
    let held = cx.cpu.monitor.filter(|m| m.address == span.first && m.size == bytes);
    let stored = match held {
        Some(m) => cx.env.compare_exchange(span.first, bytes, m.value, value).ok_or_else(|| cx.external(address, Kind::Write))?,
        None => false,
    };
    cx.cpu.monitor = None;
    integer::write(cx.cpu, false, rs, u64::from(!stored));
    Ok(Done::Next)
}

/// The new value of a read-modify-write of `size`.
fn combine(op: Op, size: Size, old: u128, operand: u128) -> u128 {
    let unused = 128 - 8 * size.bytes().min(16);
    let signed = |v: u128| (v << unused) as i128;
    match op {
        Op::Ldadd => old.wrapping_add(operand) & (u128::MAX >> unused),
        Op::Ldclr => old & !operand,
        Op::Ldeor => old ^ operand,
        Op::Ldset => old | operand,
        Op::Ldsmax => {
            if signed(old) >= signed(operand) {
                old
            } else {
                operand
            }
        }
        Op::Ldsmin => {
            if signed(old) <= signed(operand) {
                old
            } else {
                operand
            }
        }
        Op::Ldumax => old.max(operand),
        Op::Ldumin => old.min(operand),
        // SWP.
        _ => operand,
    }
}

fn atomic<E: Env>(cx: &mut Cx<'_, E>, op: Op, size: Size, acquire: bool, release: bool, [rs, rt, rn]: [Reg; 3]) -> Ran {
    let pair = op == Op::Casp;
    let bytes = (size.bytes() * if pair { 2 } else { 1 }) as u8;
    let address = cx.base(rn)?;
    if op == Op::Ldapr {
        let span = cx.span(address, bytes, Kind::Read, false, true)?;
        let value = cx.load(span)?;
        fence();
        unpack(cx, size, value, rt, None);
        return Ok(Done::Next);
    }
    let span = cx.span(address, bytes, Kind::Atomic, false, true)?;
    let compare = matches!(op, Op::Cas | Op::Casp);
    let (operand, expected) = if compare {
        (pack(cx, size, rt, pair.then(|| next(rt))), pack(cx, size, rs, pair.then(|| next(rs))))
    } else {
        (pack(cx, size, rs, None), 0)
    };
    if release {
        fence();
    }
    let old = loop {
        let old = cx.load(span)?;
        if compare && old != expected {
            // A pair is read in two halves, which another vCPU may write in between: it is
            // answered only if the 16 bytes were those, which storing them back says.
            if bytes < 16 || cx.env.compare_exchange(span.first, bytes, old, old) != Some(false) {
                break old;
            }
            continue;
        }
        let new = if compare { operand } else { combine(op, size, old, operand) };
        match cx.env.compare_exchange(span.first, bytes, old, new) {
            Some(true) => break old,
            Some(false) => core::hint::spin_loop(),
            None => return Err(cx.external(address, Kind::Atomic)),
        }
    };
    if acquire {
        fence();
    }
    if compare {
        unpack(cx, size, old, rs, pair.then(|| next(rs)));
    } else {
        unpack(cx, size, old, rt, None);
    }
    Ok(Done::Next)
}
