//! Data processing on general registers.

use emu_a64cpu::{CpuState, Exception};
use emu_a64dec::{Args, Extend, Insn, Op, Reg, Shift};

use crate::{Done, Ran};

/// The low 32 bits of `value`, or all of it.
#[inline(always)]
pub(crate) const fn truncate(sf: bool, value: u64) -> u64 {
    if sf { value } else { value & 0xffff_ffff }
}

#[inline(always)]
pub(crate) fn read(cpu: &CpuState, sf: bool, r: Reg) -> u64 {
    let value = if r == Reg::SP { cpu.sp() } else { cpu.x.get(r.index()).copied().unwrap_or(0) };
    truncate(sf, value)
}

/// A 32-bit write clears the upper half.
#[inline(always)]
pub(crate) fn write(cpu: &mut CpuState, sf: bool, r: Reg, value: u64) {
    let value = truncate(sf, value);
    if r == Reg::SP {
        cpu.set_sp(value);
    } else if let Some(x) = cpu.x.get_mut(r.index()) {
        *x = value;
    }
}

/// The low `width` bits, 1 to 64.
const fn ones(width: u32) -> u64 {
    u64::MAX >> (64 - width)
}

/// `value`'s low `width` bits as a signed number.
const fn sign_extend(value: u64, width: u32) -> u64 {
    (((value << (64 - width)) as i64) >> (64 - width)) as u64
}

/// The sum and NZCV of `x + y + carry` at the width.
#[inline]
fn add_with_carry(sf: bool, x: u64, y: u64, carry: bool) -> (u64, u8) {
    let width = if sf { 64 } else { 32 };
    let (x, y) = (truncate(sf, x), truncate(sf, y));
    let wide = u128::from(x) + u128::from(y) + u128::from(carry);
    let result = truncate(sf, wide as u64);
    let top = 1u64 << (width - 1);
    let n = result & top != 0;
    let z = result == 0;
    let c = wide >> width != 0;
    let v = !(x ^ y) & (x ^ result) & top != 0;
    (result, (u8::from(n) << 3) | (u8::from(z) << 2) | (u8::from(c) << 1) | u8::from(v))
}

#[inline]
fn shifted(sf: bool, value: u64, shift: Shift, amount: u8) -> u64 {
    let width = if sf { 64 } else { 32 };
    let value = truncate(sf, value);
    let by = u32::from(amount) % width;
    let out = match shift {
        Shift::Lsl => value << by,
        Shift::Lsr => value >> by,
        Shift::Asr => (sign_extend(value, width) as i64 >> by) as u64,
        Shift::Ror if by == 0 => value,
        Shift::Ror => (value >> by) | (value << (width - by)),
    };
    truncate(sf, out)
}

/// An index or second source register, extended and shifted left.
#[inline]
pub(crate) fn extended(value: u64, extend: Extend, amount: u8) -> u64 {
    let value = match extend {
        Extend::Uxtb => value & 0xff,
        Extend::Uxth => value & 0xffff,
        Extend::Uxtw => value & 0xffff_ffff,
        Extend::Uxtx | Extend::Sxtx => value,
        Extend::Sxtb => sign_extend(value, 8),
        Extend::Sxth => sign_extend(value, 16),
        Extend::Sxtw => sign_extend(value, 32),
    };
    value << (amount & 63)
}

/// SBFM, BFM and UBFM: a field of `source` moved to bit 0, or from bit 0 up.
fn bitfield(op: Op, sf: bool, old: u64, source: u64, immr: u8, imms: u8) -> u64 {
    let size = if sf { 64 } else { 32 };
    let (r, s) = (u32::from(immr) % size, u32::from(imms) % size);
    let (width, from, to) = if s >= r { (s - r + 1, r, 0) } else { (s + 1, 0, size - r) };
    let field = ((source >> from) & ones(width)) << to;
    match op {
        Op::Sbfm => sign_extend(field, to + width),
        Op::Bfm => (old & !(ones(width) << to)) | field,
        _ => field,
    }
}

/// CRC32 of `count` bytes of `value` into `sum`, bit-reflected.
fn crc(polynomial: u32, sum: u32, value: u64, count: u32) -> u32 {
    let mut sum = sum;
    for byte in value.to_le_bytes().iter().take(count as usize) {
        sum ^= u32::from(*byte);
        for _ in 0..8 {
            sum = (sum >> 1) ^ (polynomial & 0u32.wrapping_sub(sum & 1));
        }
    }
    sum
}

fn divide(sf: bool, signed: bool, x: u64, y: u64) -> u64 {
    if y == 0 {
        0
    } else if !signed {
        x / y
    } else {
        let width = if sf { 64 } else { 32 };
        // The most negative number divided by -1 wraps to itself.
        (sign_extend(x, width) as i64).wrapping_div(sign_extend(y, width) as i64) as u64
    }
}

pub(crate) fn execute(cpu: &mut CpuState, insn: &Insn) -> Ran {
    use Op::*;
    let op = insn.op;
    match insn.args {
        Args::Adr { rd, offset } => {
            let base = if op == Adrp { cpu.pc & !0xfff } else { cpu.pc };
            write(cpu, true, rd, base.wrapping_add_signed(offset));
        }
        Args::Imm2 { sf, rd, rn, imm } => {
            let x = read(cpu, sf, rn);
            binary(cpu, op, sf, rd, x, imm)?;
        }
        Args::Shifted { sf, rd, rn, rm, shift, amount } => {
            let (x, y) = (read(cpu, sf, rn), shifted(sf, read(cpu, sf, rm), shift, amount));
            binary(cpu, op, sf, rd, x, y)?;
        }
        Args::Extended { sf, rd, rn, rm, extend, amount } => {
            let (x, y) = (read(cpu, sf, rn), extended(read(cpu, true, rm), extend, amount));
            binary(cpu, op, sf, rd, x, y)?;
        }
        Args::MovWide { sf, rd, imm, shift } => {
            let shift = u32::from(shift) % 64;
            let value = u64::from(imm) << shift;
            let value = match op {
                Movn => !value,
                Movk => (read(cpu, sf, rd) & !(0xffff << shift)) | value,
                _ => value,
            };
            write(cpu, sf, rd, value);
        }
        Args::Bitfield { sf, rd, rn, immr, imms } => {
            let value = bitfield(op, sf, read(cpu, sf, rd), read(cpu, sf, rn), immr, imms);
            write(cpu, sf, rd, value);
        }
        Args::Extr { sf, rd, rn, rm, lsb } => {
            let width = if sf { 64 } else { 32 };
            let lsb = u32::from(lsb) % width;
            let (high, low) = (read(cpu, sf, rn), read(cpu, sf, rm));
            let value = if lsb == 0 { low } else { (low >> lsb) | (high << (width - lsb)) };
            write(cpu, sf, rd, value);
        }
        Args::CondSelect { sf, rd, rn, rm, cond } => {
            let value = if cond.holds(cpu.pstate.nzcv) {
                read(cpu, sf, rn)
            } else {
                let other = read(cpu, sf, rm);
                match op {
                    Csinc => other.wrapping_add(1),
                    Csinv => !other,
                    Csneg => other.wrapping_neg(),
                    _ => other,
                }
            };
            write(cpu, sf, rd, value);
        }
        Args::CondCompare { sf, rn, rm, nzcv, cond } => {
            let y = read(cpu, sf, rm);
            compare(cpu, op, sf, rn, y, nzcv, cond.holds(cpu.pstate.nzcv));
        }
        Args::CondCompareImm { sf, rn, imm, nzcv, cond } => {
            compare(cpu, op, sf, rn, u64::from(imm), nzcv, cond.holds(cpu.pstate.nzcv));
        }
        Args::Regs { sf, rd, rn, rm, ra } => {
            let value = registers(cpu, op, sf, rn, rm, ra)?;
            write(cpu, sf, rd, value);
        }
        _ => return Err(Exception::undefined()),
    }
    Ok(Done::Next)
}

/// ADD, SUB and the logical operations, with their flags.
#[inline]
fn binary(cpu: &mut CpuState, op: Op, sf: bool, rd: Reg, x: u64, y: u64) -> Result<(), Exception> {
    use Op::*;
    let (value, flags) = match op {
        Add => (x.wrapping_add(y), None),
        Sub => (x.wrapping_sub(y), None),
        Adds => {
            let (value, flags) = add_with_carry(sf, x, y, false);
            (value, Some(flags))
        }
        Subs => {
            let (value, flags) = add_with_carry(sf, x, !y, true);
            (value, Some(flags))
        }
        And => (x & y, None),
        Bic => (x & !y, None),
        Orr => (x | y, None),
        Orn => (x | !y, None),
        Eor => (x ^ y, None),
        Eon => (x ^ !y, None),
        Ands | Bics => {
            let value = truncate(sf, if op == Ands { x & y } else { x & !y });
            let top = if sf { 63 } else { 31 };
            let flags = ((((value >> top) & 1) as u8) << 3) | (u8::from(value == 0) << 2);
            (value, Some(flags))
        }
        _ => return Err(Exception::undefined()),
    };
    if let Some(flags) = flags {
        cpu.pstate.nzcv = flags;
    }
    write(cpu, sf, rd, value);
    Ok(())
}

/// CCMP and CCMN.
fn compare(cpu: &mut CpuState, op: Op, sf: bool, rn: Reg, y: u64, nzcv: u8, holds: bool) {
    cpu.pstate.nzcv = if holds {
        let x = read(cpu, sf, rn);
        if op == Op::Ccmp { add_with_carry(sf, x, !y, true).1 } else { add_with_carry(sf, x, y, false).1 }
    } else {
        nzcv & 15
    };
}

/// The operations on one, two or three registers.
fn registers(cpu: &mut CpuState, op: Op, sf: bool, rn: Reg, rm: Reg, ra: Reg) -> Result<u64, Exception> {
    use Op::*;
    let width: u32 = if sf { 64 } else { 32 };
    let (x, y, a) = (read(cpu, sf, rn), read(cpu, sf, rm), read(cpu, sf, ra));
    // The sources of the widening multiplies are W registers.
    let signed = |r: u64| sign_extend(r, 32);
    let unsigned = |r: u64| r & 0xffff_ffff;
    let carry = cpu.pstate.nzcv & 2 != 0;
    Ok(match op {
        Adc => add_with_carry(sf, x, y, carry).0,
        Sbc => add_with_carry(sf, x, !y, carry).0,
        Adcs | Sbcs => {
            let (value, flags) = add_with_carry(sf, x, if op == Adcs { y } else { !y }, carry);
            cpu.pstate.nzcv = flags;
            value
        }
        Udiv => divide(sf, false, x, y),
        Sdiv => divide(sf, true, x, y),
        Lslv => shifted(sf, x, Shift::Lsl, (y % u64::from(width)) as u8),
        Lsrv => shifted(sf, x, Shift::Lsr, (y % u64::from(width)) as u8),
        Asrv => shifted(sf, x, Shift::Asr, (y % u64::from(width)) as u8),
        Rorv => shifted(sf, x, Shift::Ror, (y % u64::from(width)) as u8),
        Rbit => x.reverse_bits() >> (64 - width),
        // Bytes reversed in each halfword, word or the whole register.
        Rev16 => ((x & 0x00ff_00ff_00ff_00ff) << 8) | ((x >> 8) & 0x00ff_00ff_00ff_00ff),
        Rev32 => u64::from((x as u32).swap_bytes()) | (u64::from(((x >> 32) as u32).swap_bytes()) << 32),
        Rev => x.swap_bytes() >> (64 - width),
        Clz => u64::from(x.leading_zeros() - (64 - width)),
        Cls => {
            let differ = x ^ (sign_extend(x, width) as i64 >> 1) as u64;
            u64::from(truncate(sf, differ).leading_zeros() - (64 - width)).saturating_sub(1)
        }
        Madd => a.wrapping_add(x.wrapping_mul(y)),
        Msub => a.wrapping_sub(x.wrapping_mul(y)),
        Smaddl => a.wrapping_add(signed(x).wrapping_mul(signed(y))),
        Smsubl => a.wrapping_sub(signed(x).wrapping_mul(signed(y))),
        Umaddl => a.wrapping_add(unsigned(x).wrapping_mul(unsigned(y))),
        Umsubl => a.wrapping_sub(unsigned(x).wrapping_mul(unsigned(y))),
        Smulh => ((i128::from(x as i64) * i128::from(y as i64)) >> 64) as u64,
        Umulh => ((u128::from(x) * u128::from(y)) >> 64) as u64,
        Crc32b | Crc32h | Crc32w | Crc32x | Crc32cb | Crc32ch | Crc32cw | Crc32cx => {
            let polynomial = if matches!(op, Crc32b | Crc32h | Crc32w | Crc32x) { 0xedb8_8320 } else { 0x82f6_3b78 };
            let count = match op {
                Crc32b | Crc32cb => 1,
                Crc32h | Crc32ch => 2,
                Crc32w | Crc32cw => 4,
                _ => 8,
            };
            u64::from(crc(polynomial, read(cpu, false, rn) as u32, read(cpu, count == 8, rm), count))
        }
        _ => return Err(Exception::undefined()),
    })
}
