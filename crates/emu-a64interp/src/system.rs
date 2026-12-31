//! Hints, barriers, exception generating instructions, `MRS`, `MSR` and the system instructions, and
//! what EL0 may do of them (Arm ARM C5 and D24).

use emu_a64cpu::{Exception, id, reg, sctlr};
use emu_a64dec::{Args, Insn, Op, Reg};
use emu_a64walk::tlb::{self, Tlbi};

use crate::memory::fence;
use crate::mmu::Kind;
use crate::{Cx, Done, Env, Ran, Step, float, fp, integer};

pub(crate) fn execute<E: Env>(cx: &mut Cx<'_, E>, insn: &Insn) -> Ran {
    use Op::*;
    let el = cx.cpu.pstate.el;
    match (insn.op, insn.args) {
        (Svc, Args::Imm { imm }) => Err(Exception::supervisor_call(imm)),
        (Brk, Args::Imm { imm }) => Err(Exception::breakpoint(imm)),
        (Hvc, Args::Imm { imm }) if el == 1 => Ok(Done::Then(Step::Hypercall(imm as u16))),
        (Smc, Args::Imm { imm }) if el == 1 => Ok(Done::Then(Step::SecureCall(imm as u16))),
        (Wfi | Wfe, _) => {
            let event = insn.op == Wfe;
            let allowed = if event { sctlr::NTWE } else { sctlr::NTWI };
            if el == 0 && cx.cpu.sys.sctlr & allowed == 0 {
                return Err(Exception::wait(event));
            }
            Ok(Done::Then(if event { Step::WaitForEvent } else { Step::WaitForInterrupt }))
        }
        (Dmb | Isb | Sb, _) => {
            fence();
            Ok(Done::Next)
        }
        (Dsb, _) => {
            fence();
            cx.env.dsb();
            Ok(Done::Next)
        }
        (Clrex, _) => {
            cx.cpu.monitor = None;
            Ok(Done::Next)
        }
        // The pointer authentication and BTI hints are NOPs without the features.
        (
            Nop | Yield | Sev | Sevl | Hint | Bti | Csdb | Esb | Xpaclri | Pacia1716 | Pacib1716 | Autia1716 | Autib1716 | Paciaz | Paciasp
            | Pacibz | Pacibsp | Autiaz | Autiasp | Autibz | Autibsp,
            _,
        ) => Ok(Done::Next),
        (Mrs, Args::SysReg { reg: n, rt }) => {
            let value = read(cx, n, rt)?;
            integer::write(cx.cpu, true, rt, value);
            Ok(Done::Next)
        }
        (Msr, Args::SysReg { reg: n, rt }) => {
            let value = integer::read(cx.cpu, true, rt);
            write(cx, n, rt, value)?;
            Ok(Done::Next)
        }
        (MsrImm, Args::PState { op1, crm, op2 }) => {
            pstate(cx, op1, crm, op2)?;
            Ok(Done::Next)
        }
        (Sys, Args::Sys { op1, crn, crm, op2, rt }) => {
            sys(cx, op1, crn, crm, op2, rt)?;
            Ok(Done::Next)
        }
        // HVC and SMC at EL0, HLT, DCPS, UDF, SYSL and what else there is.
        _ => Err(Exception::undefined()),
    }
}

/// `MSR` to a field of PSTATE.
fn pstate<E: Env>(cx: &mut Cx<'_, E>, op1: u8, crm: u8, op2: u8) -> Result<(), Exception> {
    let el = cx.cpu.pstate.el;
    match (op1, op2) {
        (0, 4) if el == 1 => cx.cpu.pstate.pan = crm & 1 != 0,
        (0, 5) if el == 1 => cx.cpu.pstate.sp_sel = crm & 1 != 0,
        (3, 6 | 7) => {
            if el == 0 && cx.cpu.sys.sctlr & sctlr::UMA == 0 {
                return Err(Exception::system(reg::number(0, op1, 4, crm, op2), 31, false));
            }
            if op2 == 6 {
                cx.cpu.pstate.daif |= crm & 15;
            } else {
                cx.cpu.pstate.daif &= !crm & 15;
            }
        }
        _ => return Err(Exception::undefined()),
    }
    Ok(())
}

/// What stands between EL0 and a register: nothing, a trap, or that EL0 has no such access.
fn check_el0<E: Env>(cx: &Cx<'_, E>, n: u16, rt: Reg, reading: bool) -> Result<(), Exception> {
    let (control, timers) = (cx.cpu.sys.sctlr, cx.cpu.sys.cntkctl);
    let allowed = match n {
        reg::NZCV | reg::FPCR | reg::FPSR | reg::TPIDR_EL0 => return Ok(()),
        reg::TPIDRRO_EL0 | reg::DCZID_EL0 if reading => return Ok(()),
        reg::CTR_EL0 if reading => control & sctlr::UCT != 0,
        reg::DAIF => control & sctlr::UMA != 0,
        // CNTKCTL_EL1: EL0PCTEN, EL0VCTEN, EL0VTEN, EL0PTEN.
        reg::CNTFRQ_EL0 if reading => timers & 3 != 0,
        reg::CNTPCT_EL0 if reading => timers & 1 != 0,
        reg::CNTVCT_EL0 if reading => timers & 2 != 0,
        reg::CNTV_TVAL_EL0 | reg::CNTV_CTL_EL0 | reg::CNTV_CVAL_EL0 => timers & (1 << 8) != 0,
        reg::CNTP_TVAL_EL0 | reg::CNTP_CTL_EL0 | reg::CNTP_CVAL_EL0 => timers & (1 << 9) != 0,
        _ => return Err(Exception::undefined()),
    };
    if allowed { Ok(()) } else { Err(Exception::system(n, rt.index() as u8, reading)) }
}

/// The index of a debug breakpoint or watchpoint register.
fn debug(n: u16) -> Option<(usize, usize)> {
    let (op0, op1, crn, crm, op2) = reg::fields(n);
    (op0 == 2 && op1 == 0 && crn == 0 && crm < 2 && op2 >= 4).then(|| (usize::from(crm), usize::from(op2 - 4)))
}

fn read<E: Env>(cx: &mut Cx<'_, E>, n: u16, rt: Reg) -> Result<u64, Exception> {
    let (_, op1, ..) = reg::fields(n);
    if cx.cpu.pstate.el == 0 {
        check_el0(cx, n, rt, true)?;
    } else if op1 > 3 {
        return Err(Exception::undefined());
    }
    if n == reg::FPCR || n == reg::FPSR {
        fp::check(cx.cpu)?;
    }
    if let Some(value) = id::read(n) {
        return Ok(value);
    }
    let cpu = &cx.cpu;
    let s = &cpu.sys;
    Ok(match n {
        reg::MIDR_EL1 => id::MIDR,
        // Bit 31 is RES1.
        reg::MPIDR_EL1 => (1 << 31) | cpu.affinity,
        reg::REVIDR_EL1 | reg::AIDR_EL1 | reg::CLIDR_EL1 | reg::CCSIDR_EL1 => 0,
        reg::CTR_EL0 => id::CTR,
        reg::DCZID_EL0 => {
            if cpu.pstate.el == 0 && s.sctlr & sctlr::DZE == 0 {
                id::DCZID | (1 << 4)
            } else {
                id::DCZID
            }
        }
        reg::SCTLR_EL1 => s.sctlr,
        reg::ACTLR_EL1 => s.actlr,
        reg::CPACR_EL1 => s.cpacr,
        reg::TTBR0_EL1 => s.ttbr0,
        reg::TTBR1_EL1 => s.ttbr1,
        reg::TCR_EL1 => s.tcr,
        reg::MAIR_EL1 => s.mair,
        reg::AMAIR_EL1 => s.amair,
        reg::VBAR_EL1 => s.vbar,
        reg::ESR_EL1 => s.esr,
        reg::FAR_EL1 => s.far,
        reg::AFSR0_EL1 => s.afsr0,
        reg::AFSR1_EL1 => s.afsr1,
        reg::ELR_EL1 => s.elr,
        reg::SPSR_EL1 => s.spsr,
        reg::PAR_EL1 => s.par,
        reg::CONTEXTIDR_EL1 => s.contextidr,
        reg::TPIDR_EL0 => s.tpidr_el0,
        reg::TPIDRRO_EL0 => s.tpidrro_el0,
        reg::TPIDR_EL1 => s.tpidr_el1,
        reg::CNTKCTL_EL1 => s.cntkctl,
        reg::CSSELR_EL1 => s.csselr,
        reg::MDSCR_EL1 => s.mdscr,
        reg::MDCCINT_EL1 => s.mdccint,
        reg::OSDLR_EL1 => s.osdlr,
        // OSLM says the lock is there; OSLK whether it is held.
        reg::OSLSR_EL1 => (1 << 3) | (u64::from(s.oslock) << 1),
        // SP_EL0 by name only while SP is SP_EL1.
        reg::SP_EL0 if cpu.pstate.sp_sel => cpu.sp_el0,
        reg::SPSEL => u64::from(cpu.pstate.sp_sel),
        reg::CURRENTEL => u64::from(cpu.pstate.el) << 2,
        reg::PAN => u64::from(cpu.pstate.pan) << 22,
        reg::NZCV => u64::from(cpu.pstate.nzcv) << 28,
        reg::FPCR => cpu.fp.fpcr,
        reg::FPSR => cpu.fp.fpsr,
        reg::DAIF => u64::from(cpu.pstate.daif) << 6,
        _ => match debug(n) {
            Some((i, which)) => s.debug[i][which],
            None => return cx.env.read_register(n).ok_or(Exception::undefined()),
        },
    })
}

fn write<E: Env>(cx: &mut Cx<'_, E>, n: u16, rt: Reg, value: u64) -> Result<(), Exception> {
    let (_, op1, ..) = reg::fields(n);
    if cx.cpu.pstate.el == 0 {
        check_el0(cx, n, rt, false)?;
    } else if op1 > 3 {
        return Err(Exception::undefined());
    }
    // The ID space is read-only.
    if id::read(n).is_some() {
        return Err(Exception::undefined());
    }
    if n == reg::FPCR || n == reg::FPSR {
        fp::check(cx.cpu)?;
    }
    let cpu = &mut cx.cpu;
    match n {
        reg::SCTLR_EL1 => cpu.sys.sctlr = value,
        reg::ACTLR_EL1 => cpu.sys.actlr = value,
        reg::CPACR_EL1 => cpu.sys.cpacr = value,
        reg::TTBR0_EL1 => cpu.sys.ttbr0 = value,
        reg::TTBR1_EL1 => cpu.sys.ttbr1 = value,
        reg::TCR_EL1 => cpu.sys.tcr = value,
        reg::MAIR_EL1 => cpu.sys.mair = value,
        reg::AMAIR_EL1 => cpu.sys.amair = value,
        reg::VBAR_EL1 => cpu.sys.vbar = value & !0x7ff,
        reg::ESR_EL1 => cpu.sys.esr = value,
        reg::FAR_EL1 => cpu.sys.far = value,
        reg::AFSR0_EL1 => cpu.sys.afsr0 = value,
        reg::AFSR1_EL1 => cpu.sys.afsr1 = value,
        reg::ELR_EL1 => cpu.sys.elr = value,
        reg::SPSR_EL1 => cpu.sys.spsr = value,
        reg::PAR_EL1 => cpu.sys.par = value,
        reg::CONTEXTIDR_EL1 => cpu.sys.contextidr = value,
        reg::TPIDR_EL0 => cpu.sys.tpidr_el0 = value,
        reg::TPIDRRO_EL0 => cpu.sys.tpidrro_el0 = value,
        reg::TPIDR_EL1 => cpu.sys.tpidr_el1 = value,
        reg::CNTKCTL_EL1 => cpu.sys.cntkctl = value,
        reg::CSSELR_EL1 => cpu.sys.csselr = value,
        reg::MDSCR_EL1 => cpu.sys.mdscr = value,
        reg::MDCCINT_EL1 => cpu.sys.mdccint = value,
        reg::OSDLR_EL1 => cpu.sys.osdlr = value,
        reg::OSLAR_EL1 => cpu.sys.oslock = value & 1 != 0,
        reg::SP_EL0 if cpu.pstate.sp_sel => cpu.sp_el0 = value,
        reg::SPSEL => cpu.pstate.sp_sel = value & 1 != 0,
        reg::PAN => cpu.pstate.pan = value & (1 << 22) != 0,
        reg::NZCV => cpu.pstate.nzcv = ((value >> 28) & 15) as u8,
        reg::FPCR => cpu.fp.fpcr = value & float::fpcr::WRITABLE,
        reg::FPSR => cpu.fp.fpsr = value & float::fpsr::WRITABLE,
        reg::DAIF => cpu.pstate.daif = ((value >> 6) & 15) as u8,
        _ => match debug(n) {
            Some((i, which)) => cpu.sys.debug[i][which] = value,
            None => {
                if !cx.env.write_register(n, value) {
                    return Err(Exception::undefined());
                }
            }
        },
    }
    Ok(())
}

/// `SYS`: cache, TLB and address translation maintenance.
fn sys<E: Env>(cx: &mut Cx<'_, E>, op1: u8, crn: u8, crm: u8, op2: u8, rt: Reg) -> Result<(), Exception> {
    let number = reg::number(1, op1, crn, crm, op2);
    let value = integer::read(cx.cpu, true, rt);
    let el0 = cx.cpu.pstate.el == 0;
    let trap = Exception::system(number, rt.index() as u8, false);
    match (op1, crn, crm, op2) {
        // DC ZVA.
        (3, 7, 4, 1) => {
            if el0 && cx.cpu.sys.sctlr & sctlr::DZE == 0 {
                return Err(trap);
            }
            zero(cx, value)
        }
        // DC CVAC, CVAU and CIVAC, and IC IVAU: by address, for which reading is enough.
        (3, 7, 10 | 11 | 14, 1) | (3, 7, 5, 1) => {
            if el0 && cx.cpu.sys.sctlr & sctlr::UCI == 0 {
                return Err(trap);
            }
            let mapped = without_pan(cx, |cx| cx.resolve(value, Kind::Cache { write: false }, false))?;
            if crm == 5 {
                cx.env.invalidate_code(Some(mapped.address));
            }
            fence();
            Ok(())
        }
        _ if el0 => Err(Exception::undefined()),
        // DC IVAC, which needs write permission.
        (0, 7, 6, 1) => {
            without_pan(cx, |cx| cx.resolve(value, Kind::Cache { write: true }, false))?;
            Ok(())
        }
        // DC ISW, CSW and CISW: there is no cache.
        (0, 7, 6 | 10 | 14, 2) => Ok(()),
        // IC IALLUIS and IALLU.
        (0, 7, 1 | 5, 0) => {
            cx.env.invalidate_code(None);
            Ok(())
        }
        // AT S1E1R, S1E1W, S1E0R and S1E0W.
        (0, 7, 8, 0..=3) => {
            address_translation(cx, value, op2 & 1 != 0, op2 & 2 != 0);
            Ok(())
        }
        // TLBI, this vCPU's (CRm 7) or every one's (CRm 3).
        (0, 8, 3 | 7, _) => {
            let (va, asid) = tlb::operand(value, cx.cpu.sys.tcr & emu_a64walk::TCR_AS != 0);
            let what = match op2 {
                0 => Tlbi::All,
                1 | 5 => Tlbi::Address { va, asid },
                2 => Tlbi::Asid(asid),
                3 | 7 => Tlbi::EveryAsid { va },
                _ => return Err(Exception::undefined()),
            };
            cx.mmu.flush(what);
            cx.env.tlbi(what, crm == 3);
            Ok(())
        }
        _ => Err(Exception::undefined()),
    }
}

/// Runs `f` with PSTATE.PAN clear: PAN doesn't apply to cache maintenance by address (but for
/// `DC ZVA`, a store) or to `AT S1E1R` and `S1E1W` (Arm ARM D8.4, "Privileged Access Never").
fn without_pan<E: Env, T>(cx: &mut Cx<'_, E>, f: impl FnOnce(&mut Cx<'_, E>) -> T) -> T {
    let pan = cx.cpu.pstate.pan;
    cx.cpu.pstate.pan = false;
    let out = f(cx);
    cx.cpu.pstate.pan = pan;
    out
}

/// `DC ZVA`: zeroes the block the address is in.
fn zero<E: Env>(cx: &mut Cx<'_, E>, value: u64) -> Result<(), Exception> {
    let start = value & !(id::ZVA_BYTES - 1);
    let mapped = cx.resolve(start, Kind::Write, false).map_err(|mut e| {
        // FAR_EL1 is the address the instruction named.
        e.address = Some(value);
        e
    })?;
    // Device memory takes no DC ZVA.
    if mapped.device {
        return Err(cx.abort(value, 0x21, true, Kind::Write));
    }
    if !cx.env.write(mapped.address, &[0; id::ZVA_BYTES as usize]) {
        return Err(cx.external(value, Kind::Write));
    }
    Ok(())
}

/// `AT`: a translation, answered in `PAR_EL1` (Arm ARM D24.2, "PAR_EL1").
fn address_translation<E: Env>(cx: &mut Cx<'_, E>, va: u64, write: bool, unprivileged: bool) {
    let access = cx.access(if write { Kind::Write } else { Kind::Read }, unprivileged);
    // PAN doesn't apply without FEAT_PAN2.
    let found = without_pan(cx, |cx| cx.translate_page(va, access));
    // Bit 11 is RES1.
    cx.cpu.sys.par = match found {
        Ok(mapped) => {
            let attribute = mapped.page.map_or(0, |p| (cx.cpu.sys.mair >> (8 * u32::from(p.attribute & 7))) & 0xff);
            let shareability = mapped.page.map_or(0b10, |p| u64::from(p.shareability));
            (attribute << 56) | (mapped.address & 0x0000_ffff_ffff_f000) | (1 << 11) | (shareability << 7)
        }
        Err(fault) => (1 << 11) | (u64::from(fault.status & 0x3f) << 1) | 1,
    };
}
