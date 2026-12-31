//! Loads and stores of general registers that aren't exclusive or atomic.

use emu_a64cpu::{Exception, class, sctlr};
use emu_a64dec::{Addr, Args, Insn, Op, Reg, Size};

use crate::mmu::Kind;
use crate::{Cx, Done, Env, Ran, integer};

/// Where an access goes, and what the base register becomes.
pub(crate) struct Target {
    pub(crate) address: u64,
    pub(crate) writeback: Option<(Reg, u64)>,
}

impl<E: Env> Cx<'_, E> {
    /// The base register, with the stack pointer's alignment check (Arm ARM D1.3, "SP alignment
    /// checking").
    #[inline(always)]
    pub(crate) fn base(&self, rn: Reg) -> Result<u64, Exception> {
        let value = integer::read(self.cpu, true, rn);
        let check = if self.cpu.pstate.el == 0 { sctlr::SA0 } else { sctlr::SA };
        if rn == Reg::SP && self.cpu.sys.sctlr & check != 0 && value & 15 != 0 {
            return Err(Exception::new(class::SP_ALIGNMENT, 0));
        }
        Ok(value)
    }

    #[inline(always)]
    pub(crate) fn target(&self, addr: Addr) -> Result<Target, Exception> {
        let plain = |address| Target { address, writeback: None };
        Ok(match addr {
            Addr::Offset { rn, imm } => plain(self.base(rn)?.wrapping_add_signed(imm)),
            Addr::Pre { rn, imm } => {
                let address = self.base(rn)?.wrapping_add_signed(imm);
                Target { address, writeback: Some((rn, address)) }
            }
            Addr::Post { rn, imm } => {
                let address = self.base(rn)?;
                Target { address, writeback: Some((rn, address.wrapping_add_signed(imm))) }
            }
            Addr::Index { rn, rm, extend, amount, .. } => {
                let index = integer::extended(integer::read(self.cpu, true, rm), extend, amount);
                plain(self.base(rn)?.wrapping_add(index))
            }
            Addr::Literal { offset } => plain(self.cpu.pc.wrapping_add_signed(offset)),
            // Only the SIMD structure loads and stores have it.
            Addr::PostReg { .. } => return Err(Exception::undefined()),
        })
    }
}

/// A loaded value of `size`, extended to the register's width.
#[inline(always)]
fn widen(value: u128, size: Size, signed: bool, sf: bool) -> u64 {
    let unused = 64 - 8 * size.bytes().min(8);
    let value = value as u64;
    let value = if signed { ((value << unused) as i64 >> unused) as u64 } else { value };
    integer::truncate(sf, value)
}

pub(crate) fn execute<E: Env>(cx: &mut Cx<'_, E>, insn: &Insn) -> Ran {
    use Op::*;
    let op = insn.op;
    let unprivileged = matches!(op, Ldtr | Ldtrs | Sttr);
    let signed = matches!(op, Ldrs | Ldurs | Ldtrs | Ldapurs | Ldrsw | Ldpsw);
    let store = matches!(op, Str | Stur | Sttr | Stlur | Stp | Stnp);
    let kind = if store { Kind::Write } else { Kind::Read };
    match insn.args {
        // A prefetch is a hint: it never faults.
        Args::Prefetch { .. } => return Ok(Done::Next),
        Args::Mem { size, sf, vector: false, rt, addr } => {
            let target = cx.target(addr)?;
            // LDAPUR and STLUR are ordered, so aligned.
            let ordered = matches!(op, Ldapur | Ldapurs | Stlur);
            let span = cx.span(target.address, size.bytes() as u8, kind, unprivileged, ordered)?;
            let rt = Reg::zr(u32::from(rt));
            if store {
                let value = integer::read(cx.cpu, true, rt);
                if op == Stlur {
                    fence();
                }
                cx.store(span, u128::from(value))?;
                // As for STLR (`atomic.rs`).
                if op == Stlur {
                    fence();
                }
                writeback(cx, target.writeback);
            } else {
                let value = cx.load(span)?;
                if ordered {
                    fence();
                }
                writeback(cx, target.writeback);
                integer::write(cx.cpu, true, rt, widen(value, size, signed, sf));
            }
        }
        Args::Pair { size, sf, vector: false, rt, rt2, addr } => {
            let target = cx.target(addr)?;
            let bytes = size.bytes() as u8;
            // Each register is its own access.
            let first = cx.span(target.address, bytes, kind, false, false)?;
            let second = cx.span(target.address.wrapping_add(u64::from(bytes)), bytes, kind, false, false)?;
            let (rt, rt2) = (Reg::zr(u32::from(rt)), Reg::zr(u32::from(rt2)));
            if store {
                let (a, b) = (integer::read(cx.cpu, true, rt), integer::read(cx.cpu, true, rt2));
                cx.store(first, u128::from(a))?;
                cx.store(second, u128::from(b))?;
                writeback(cx, target.writeback);
            } else {
                let (a, b) = (cx.load(first)?, cx.load(second)?);
                writeback(cx, target.writeback);
                integer::write(cx.cpu, true, rt, widen(a, size, signed, sf));
                integer::write(cx.cpu, true, rt2, widen(b, size, signed, sf));
            }
        }
        // LDRAA and LDRAB are pointer authentication's, refused before here; vectors go to `vector_memory`.
        _ => return Err(Exception::undefined()),
    }
    Ok(Done::Next)
}

#[inline(always)]
fn writeback<E>(cx: &mut Cx<'_, E>, to: Option<(Reg, u64)>) {
    if let Some((rn, value)) = to {
        integer::write(cx.cpu, true, rn, value);
    }
}

/// The host's full barrier, for every guest barrier, acquire and release.
pub(crate) fn fence() {
    core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
}
