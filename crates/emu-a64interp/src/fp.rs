//! The floating point and Advanced SIMD registers: `CPACR_EL1.FPEN`'s trap, where each instruction
//! goes, and the scalar floating point ones.

use emu_a64cpu::{CpuState, Exception, class};
use emu_a64dec::{Args, Insn, Op, Reg, Size};

use crate::float::{BFLOAT, DOUBLE, Float, Format, HALF, Rounding, SINGLE};
use crate::{Cx, Done, Env, Ran, integer, vector, vector_memory};

/// Whether floating point and Advanced SIMD trap where the CPU is. For a translator.
pub fn trapped(cpu: &CpuState) -> bool {
    match (cpu.sys.cpacr >> 20) & 3 {
        3 => false,
        1 => cpu.pstate.el == 0,
        _ => true,
    }
}

/// Everything here traps when `CPACR_EL1.FPEN` says so, `FPCR` and `FPSR` included: 0b01 traps EL0,
/// 0b11 nothing and the others EL0 and EL1 (Arm ARM D24.2, "CPACR_EL1"). The syndrome is that of a
/// trap from AArch64, with `CV` set and `COND` always.
pub(crate) fn check(cpu: &CpuState) -> Result<(), Exception> {
    if trapped(cpu) { Err(Exception::new(class::FP_ACCESS, (1 << 24) | (0xe << 20))) } else { Ok(()) }
}

pub(crate) fn execute<E: Env>(cx: &mut Cx<'_, E>, insn: &Insn) -> Ran {
    // Every instruction that comes here uses the registers.
    check(cx.cpu)?;
    match insn.args {
        Args::Mem { .. } | Args::Pair { .. } | Args::Structure { .. } => vector_memory::execute(cx, insn),
        Args::Fp { .. }
        | Args::FpCompare { .. }
        | Args::FpCondCompare { .. }
        | Args::FpSelect { .. }
        | Args::FpConvert { .. }
        | Args::FpImm { .. }
        | Args::FpInt { .. } => scalar(cx.cpu, insn),
        _ => vector::execute(cx.cpu, insn),
    }
}

/// The format of a precision.
pub(crate) fn format(size: Size) -> Format {
    match size {
        Size::H => HALF,
        Size::S => SINGLE,
        _ => DOUBLE,
    }
}

/// A V register.
pub(crate) fn v(cpu: &CpuState, n: u8) -> u128 {
    cpu.fp.v[usize::from(n & 31)]
}

pub(crate) fn set_v(cpu: &mut CpuState, n: u8, value: u128) {
    cpu.fp.v[usize::from(n & 31)] = value;
}

/// The operations on one value, shared with the vector forms.
pub(crate) fn unary(float: &mut Float, op: Op, f: Format, x: u64) -> Option<u64> {
    use Op::*;
    let mode = float.mode();
    Some(match op {
        Fmov => x,
        Fabs => f.abs(x),
        Fneg => f.neg(x),
        Fsqrt => float.sqrt(f, x),
        Frintn => float.round_integral(f, x, Rounding::TieEven, false),
        Frintp => float.round_integral(f, x, Rounding::PosInf, false),
        Frintm => float.round_integral(f, x, Rounding::NegInf, false),
        Frintz => float.round_integral(f, x, Rounding::Zero, false),
        Frinta => float.round_integral(f, x, Rounding::TieAway, false),
        Frintx => float.round_integral(f, x, mode, true),
        Frinti => float.round_integral(f, x, mode, false),
        Frint32z => float.round_within(f, x, Rounding::Zero, 32),
        Frint32x => float.round_within(f, x, mode, 32),
        Frint64z => float.round_within(f, x, Rounding::Zero, 64),
        Frint64x => float.round_within(f, x, mode, 64),
        Frecpe => float.recip(f, x),
        Frsqrte => float.rsqrt(f, x),
        Frecpx => float.recip_exponent(f, x),
        _ => return None,
    })
}

/// The operations on two values, shared with the vector forms.
pub(crate) fn binary(float: &mut Float, op: Op, f: Format, a: u64, b: u64) -> Option<u64> {
    use Op::*;
    Some(match op {
        Fadd | Faddp => float.add(f, a, b),
        Fsub => float.sub(f, a, b),
        Fmul => float.mul(f, a, b),
        Fnmul => f.neg(float.mul(f, a, b)),
        Fmulx => float.mulx(f, a, b),
        Fdiv => float.div(f, a, b),
        Fmax | Fmaxp | Fmaxv => float.max(f, a, b),
        Fmin | Fminp | Fminv => float.min(f, a, b),
        Fmaxnm | Fmaxnmp | Fmaxnmv => float.max_number(f, a, b),
        Fminnm | Fminnmp | Fminnmv => float.min_number(f, a, b),
        Fabd => f.abs(float.sub(f, a, b)),
        Frecps => float.recip_step(f, a, b),
        Frsqrts => float.rsqrt_step(f, a, b),
        _ => return None,
    })
}

/// How an `FCVT*` to an integer rounds, and whether the integer is unsigned.
pub(crate) fn conversion(op: Op) -> Option<(Rounding, bool)> {
    use Op::*;
    Some(match op {
        Fcvtns => (Rounding::TieEven, false),
        Fcvtnu => (Rounding::TieEven, true),
        Fcvtps => (Rounding::PosInf, false),
        Fcvtpu => (Rounding::PosInf, true),
        Fcvtms => (Rounding::NegInf, false),
        Fcvtmu => (Rounding::NegInf, true),
        Fcvtzs => (Rounding::Zero, false),
        Fcvtzu => (Rounding::Zero, true),
        Fcvtas => (Rounding::TieAway, false),
        Fcvtau => (Rounding::TieAway, true),
        _ => return None,
    })
}

fn scalar(cpu: &mut CpuState, insn: &Insn) -> Ran {
    let mut float = Float::new(cpu.fp.fpcr);
    scalar_with(cpu, &mut float, insn)?;
    cpu.fp.fpsr |= float.flags;
    Ok(Done::Next)
}

/// Writes a scalar result, which clears the rest of the register.
fn result(cpu: &mut CpuState, rd: u8, f: Format, value: u64) {
    set_v(cpu, rd, u128::from(value) & (u128::MAX >> (128 - f.bits())));
}

fn scalar_with(cpu: &mut CpuState, float: &mut Float, insn: &Insn) -> Result<(), Exception> {
    use Op::*;
    let op = insn.op;
    let read = |cpu: &CpuState, n: u8, f: Format| (v(cpu, n) as u64) & (u64::MAX >> (64 - f.bits()));
    match insn.args {
        Args::Fp { size, rd, rn, rm, ra } => {
            let f = format(size);
            let (a, b, c) = (read(cpu, rn, f), read(cpu, rm, f), read(cpu, ra, f));
            let value = match op {
                Fmadd => float.mul_add(f, c, a, b),
                Fmsub => float.mul_add(f, c, f.neg(a), b),
                Fnmadd => float.mul_add(f, f.neg(c), f.neg(a), b),
                Fnmsub => float.mul_add(f, f.neg(c), a, b),
                _ => unary(float, op, f, a).or_else(|| binary(float, op, f, a, b)).ok_or(Exception::undefined())?,
            };
            result(cpu, rd, f, value);
        }
        Args::FpCompare { size, rn, rm, zero } => {
            let f = format(size);
            let other = if zero { 0 } else { read(cpu, rm, f) };
            cpu.pstate.nzcv = float.compare(f, read(cpu, rn, f), other, op == Fcmpe);
        }
        Args::FpCondCompare { size, rn, rm, nzcv, cond } => {
            let f = format(size);
            cpu.pstate.nzcv =
                if cond.holds(cpu.pstate.nzcv) { float.compare(f, read(cpu, rn, f), read(cpu, rm, f), op == Fccmpe) } else { nzcv & 15 };
        }
        Args::FpSelect { size, rd, rn, rm, cond } => {
            let f = format(size);
            let from = if cond.holds(cpu.pstate.nzcv) { rn } else { rm };
            let value = read(cpu, from, f);
            result(cpu, rd, f, value);
        }
        Args::FpConvert { from, to, rd, rn } => {
            if op == Bfcvt {
                let value = float.convert_bfloat(read(cpu, rn, SINGLE));
                result(cpu, rd, BFLOAT, value);
            } else {
                let (from, to) = (format(from), format(to));
                let mode = float.mode();
                let value = float.convert(from, to, read(cpu, rn, from), mode);
                result(cpu, rd, to, value);
            }
        }
        Args::FpImm { size, rd, bits } => result(cpu, rd, format(size), bits),
        Args::FpInt { sf, size, rd, rn, fbits, top } => {
            let f = format(size);
            let width = if sf { 64 } else { 32 };
            let general = Reg::zr(u32::from(rn));
            match op {
                Scvtf | Ucvtf => {
                    let x = integer::read(cpu, sf, general);
                    let value = float.fixed_to_float(f, x, u32::from(fbits), width, op == Ucvtf);
                    result(cpu, rd, f, value);
                }
                FmovFromGeneral => {
                    let x = integer::read(cpu, sf, general);
                    if top {
                        let low = v(cpu, rd) & u128::from(u64::MAX);
                        set_v(cpu, rd, u128::from(x) << 64 | low);
                    } else {
                        result(cpu, rd, f, x);
                    }
                }
                _ => {
                    let value = match op {
                        FmovToGeneral if top => (v(cpu, rn) >> 64) as u64,
                        FmovToGeneral => read(cpu, rn, f),
                        Fjcvtzs => {
                            let (value, exact) = float.javascript(read(cpu, rn, DOUBLE));
                            cpu.pstate.nzcv = if exact { 0b0100 } else { 0 };
                            u64::from(value)
                        }
                        _ => {
                            let (rounding, unsigned) = conversion(op).ok_or(Exception::undefined())?;
                            float.float_to_fixed(f, read(cpu, rn, f), u32::from(fbits), width, unsigned, rounding)
                        }
                    };
                    integer::write(cpu, sf, Reg::zr(u32::from(rd)), value);
                }
            }
        }
        _ => return Err(Exception::undefined()),
    }
    Ok(())
}
