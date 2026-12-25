//! Integer arithmetic, logic, shifts, multiply and divide, bit tests, decimal adjustment and the flag
//! instructions. Written by piece 2.
//!
//! A flag the manual leaves undefined keeps its old value: [`crate::undefined_flags`] lists them.

use emu_x86cpu::{CpuState, Exception, rflags};
use emu_x86dec::{Insn, Op, Operand};

use crate::access::{
    RAX, RDX, address, finish, get, load, low, mask, modify, read, set, set_low, sign_bit, sign_extend, size_of, store, update,
};
use crate::{Env, Ran};

use rflags::{AF, ARITHMETIC, CF, OF, PF, SF, ZF};

/// A result, and the flags it gives: the value of [`ARITHMETIC`]'s bits, with the ones it leaves alone as they were.
type Outcome = (u64, u64);

pub(crate) fn step<E: Env>(s: &mut CpuState, env: &mut E, insn: &Insn) -> Ran {
    let op = insn.op();
    let ran = match op {
        Op::Add | Op::Adc | Op::Sub | Op::Sbb | Op::And | Op::Or | Op::Xor => two_operands(s, env, insn),
        Op::Cmp | Op::Test => compare(s, env, insn),
        Op::Inc | Op::Dec | Op::Neg | Op::Not => one_operand(s, env, insn),
        Op::Shl | Op::Sal | Op::Shr | Op::Sar | Op::Rol | Op::Ror | Op::Rcl | Op::Rcr => shift_or_rotate(s, env, insn),
        Op::Shld | Op::Shrd => double_shift(s, env, insn),
        Op::Mul | Op::Imul if insn.operand(1).is_none() => multiply_wide(s, env, insn),
        Op::Imul => multiply(s, env, insn),
        Op::Div | Op::Idiv => divide(s, env, insn),
        Op::Bt | Op::Bts | Op::Btr | Op::Btc => bit_test(s, env, insn),
        Op::Bsf | Op::Bsr => bit_scan(s, env, insn),
        Op::Popcnt => popcnt(s, env, insn),
        Op::Crc32 => crc32(s, env, insn),
        Op::Clc => put(s, CF, 0),
        Op::Stc => put(s, CF, CF),
        Op::Cmc => {
            s.rflags ^= CF;
            Ok(())
        }
        Op::Cld => put(s, rflags::DF, 0),
        Op::Std => put(s, rflags::DF, rflags::DF),
        // AH is SF ZF 0 AF 0 PF 1 CF: RFLAGS' low byte (SDM 2A, LAHF).
        Op::Lahf => {
            s.gpr[RAX] = s.gpr[RAX] & !0xff00 | (s.rflags & 0xff) << 8;
            Ok(())
        }
        Op::Sahf => {
            let ah = s.gpr[RAX] >> 8;
            put(s, SF | ZF | AF | PF | CF, ah)
        }
        // Not in Intel's manual; APM 3's opcode map has it: AL is all ones or zero by CF.
        Op::Salc => {
            set_low(s, RAX, 1, (s.rflags & CF).wrapping_neg());
            Ok(())
        }
        Op::Aaa | Op::Aas | Op::Daa | Op::Das => decimal(s, op),
        Op::Aam | Op::Aad => decimal_base(s, insn),
        _ => return None,
    };
    finish(s, insn, ran)
}

/// Sets the flags in `which` to their values in `value`.
fn put(s: &mut CpuState, which: u64, value: u64) -> Result<(), Exception> {
    s.rflags = s.rflags & !which | value & which;
    Ok(())
}

const fn when(flag: u64, on: bool) -> u64 {
    if on { flag } else { 0 }
}

/// SF, ZF and PF, which most instructions take from their result. PF is even parity of the low byte.
const fn of_result(value: u64, size: usize) -> u64 {
    when(SF, value & sign_bit(size) != 0) | when(ZF, value == 0) | when(PF, (value as u8).count_ones().is_multiple_of(2))
}

/// `a + b + carry`, all of `size` bytes, and its six flags.
pub(crate) const fn add(a: u64, b: u64, carry: u64, size: usize) -> Outcome {
    let r = a.wrapping_add(b).wrapping_add(carry) & mask(size);
    // The carry out of each bit: both ones, or one of them and a carry in, which left the sum's bit 0.
    let carries = a & b | (a | b) & !r;
    let top = sign_bit(size);
    let flags = when(CF, carries & top != 0) | when(AF, carries & 8 != 0) | when(OF, (a ^ r) & (b ^ r) & top != 0);
    (r, flags | of_result(r, size))
}

/// `a - b - borrow`, all of `size` bytes, and its six flags.
pub(crate) const fn sub(a: u64, b: u64, borrow: u64, size: usize) -> Outcome {
    let r = a.wrapping_sub(b).wrapping_sub(borrow) & mask(size);
    let borrows = !a & b | (!a | b) & r;
    let top = sign_bit(size);
    let flags = when(CF, borrows & top != 0) | when(AF, borrows & 8 != 0) | when(OF, (a ^ b) & (a ^ r) & top != 0);
    (r, flags | of_result(r, size))
}

/// A logic instruction's flags: CF and OF 0, AF undefined.
const fn logic(r: u64, size: usize, old: u64) -> Outcome {
    (r, of_result(r, size) | old & AF)
}

/// The result and flags of `add` to `xor`, `cmp` and `test`.
fn compute(op: Op, a: u64, b: u64, size: usize, old: u64) -> Outcome {
    let carry = old & CF;
    match op {
        Op::Add => add(a, b, 0, size),
        Op::Adc => add(a, b, carry, size),
        Op::Sub | Op::Cmp => sub(a, b, 0, size),
        Op::Sbb => sub(a, b, carry, size),
        Op::And | Op::Test => logic(a & b, size, old),
        Op::Or => logic(a | b, size, old),
        Op::Xor => logic(a ^ b, size, old),
        _ => unreachable!("{op:?} has no two operands"),
    }
}

/// The operands of an instruction with two or more.
fn operands(insn: &Insn) -> (Operand, Operand) {
    insn.operand(0).zip(insn.operand(1)).unwrap_or_else(|| unreachable!("{:?} has two operands", insn.form()))
}

fn first(insn: &Insn) -> Operand {
    insn.operand(0).unwrap_or_else(|| unreachable!("{:?} has an operand", insn.form()))
}

/// Replaces `to` with what `f` makes of it and the flags; `None` changes neither.
fn replace<E: Env>(
    s: &mut CpuState,
    env: &mut E,
    to: &Operand,
    locked: bool,
    f: impl Fn(u64, u64) -> Option<Outcome>,
) -> Result<(), Exception> {
    let old = s.rflags;
    let mut flags = old;
    modify(s, env, to, locked, |value| {
        let result = f(value, old);
        flags = result.map_or(old, |(_, flags)| flags);
        result.map(|(value, _)| value)
    })?;
    put(s, ARITHMETIC, flags)
}

fn two_operands<E: Env>(s: &mut CpuState, env: &mut E, insn: &Insn) -> Result<(), Exception> {
    let (to, from) = operands(insn);
    let (op, size) = (insn.op(), size_of(&to));
    let b = load(s, env, &from)?;
    replace(s, env, &to, insn.lock(), |a, old| Some(compute(op, a, b, size, old)))
}

fn compare<E: Env>(s: &mut CpuState, env: &mut E, insn: &Insn) -> Result<(), Exception> {
    let (left, right) = operands(insn);
    // One of them at most is memory.
    let (a, b) = (load(s, env, &left)?, load(s, env, &right)?);
    let (_, flags) = compute(insn.op(), a, b, size_of(&left), s.rflags);
    put(s, ARITHMETIC, flags)
}

fn one_operand<E: Env>(s: &mut CpuState, env: &mut E, insn: &Insn) -> Result<(), Exception> {
    let to = first(insn);
    let (op, size) = (insn.op(), size_of(&to));
    replace(s, env, &to, insn.lock(), |a, old| {
        Some(match op {
            Op::Not => (!a & mask(size), old),
            Op::Neg => sub(0, a, 0, size),
            _ => {
                let (r, flags) = if op == Op::Inc { add(a, 1, 0, size) } else { sub(a, 1, 0, size) };
                // They leave CF alone.
                (r, flags & !CF | old & CF)
            }
        })
    })
}

/// A shift's or rotate's count: 5 bits of it, 6 for an 8-byte operand (SDM 2B, SAL).
pub(crate) const fn masked_count(count: u64, size: usize) -> u32 {
    (count & if size == 8 { 63 } else { 31 }) as u32
}

fn shift_or_rotate<E: Env>(s: &mut CpuState, env: &mut E, insn: &Insn) -> Result<(), Exception> {
    let (to, by) = operands(insn);
    let (op, size) = (insn.op(), size_of(&to));
    let count = masked_count(load(s, env, &by)?, size);
    replace(s, env, &to, insn.lock(), |a, old| (count != 0).then(|| shift(op, a, count, size, old)))
}

/// One shift or rotate by a masked count that isn't 0.
fn shift(op: Op, a: u64, count: u32, size: usize, old: u64) -> Outcome {
    let bits = size as u32 * 8;
    let top = sign_bit(size);
    let bit = |value: u64, n: u32| value >> n & 1;
    let carry = old & CF;
    // The result, and CF.
    let (r, carry) = match op {
        Op::Shl | Op::Sal => ((a << count) & mask(size), if count < bits { bit(a, bits - count) } else { carry }),
        Op::Shr => (a >> count, if count < bits { bit(a, count - 1) } else { carry }),
        Op::Sar => {
            let wide = sign_extend(a, size) as i64;
            ((wide >> count) as u64 & mask(size), (wide >> (count - 1)) as u64 & 1)
        }
        Op::Rol => {
            let r = rotate_left(a.into(), count, bits) as u64;
            (r, r & 1)
        }
        Op::Ror => {
            let r = rotate_left(a.into(), bits - count % bits, bits) as u64;
            (r, bit(r, bits - 1))
        }
        // CF is one more bit above the operand's.
        Op::Rcl | Op::Rcr => {
            let left = count % (bits + 1);
            let left = if op == Op::Rcl { left } else { bits + 1 - left };
            let r = rotate_left(u128::from(a) | u128::from(carry) << bits, left, bits + 1);
            (r as u64 & mask(size), (r >> bits) as u64 & 1)
        }
        _ => unreachable!("{op:?} neither shifts nor rotates"),
    };
    // Defined for a count of 1 only.
    let overflow = match op {
        _ if count != 1 => old & OF,
        Op::Shl | Op::Sal | Op::Rol | Op::Rcl => when(OF, (r & top != 0) != (carry != 0)),
        Op::Shr => when(OF, a & top != 0),
        Op::Sar => 0,
        // ROR and RCR: the two highest bits differ.
        _ => when(OF, (r ^ r << 1) & top != 0),
    };
    let others = match op {
        Op::Shl | Op::Sal | Op::Shr | Op::Sar => of_result(r, size) | old & AF,
        _ => old & (SF | ZF | AF | PF),
    };
    (r, others | overflow | when(CF, carry != 0))
}

/// The low `bits` of `value`, rotated left by `count`, which may be `bits`.
const fn rotate_left(value: u128, count: u32, bits: u32) -> u128 {
    let count = count % bits;
    (value << count | value >> (bits - count)) & ((1 << bits) - 1)
}

/// SHLD and SHRD. A 16-bit operand with a count above 16 has an undefined result: it is left alone.
fn double_shift<E: Env>(s: &mut CpuState, env: &mut E, insn: &Insn) -> Result<(), Exception> {
    let (to, from) = operands(insn);
    let by = insn.operand(2).unwrap_or(Operand::Imm(0));
    let size = size_of(&to);
    let bits = size as u32 * 8;
    let count = masked_count(load(s, env, &by)?, size);
    let b = u128::from(load(s, env, &from)?);
    let left = insn.op() == Op::Shld;
    replace(s, env, &to, insn.lock(), |a, old| {
        if count == 0 || count > bits {
            return None;
        }
        let wide = u128::from(a);
        let (r, carry) = if left {
            ((wide << bits | b) >> (bits - count), a >> (bits - count) & 1)
        } else {
            ((b << bits | wide) >> count, a >> (count - 1) & 1)
        };
        let r = r as u64 & mask(size);
        let overflow = if count == 1 { when(OF, (a ^ r) & sign_bit(size) != 0) } else { old & OF };
        Some((r, of_result(r, size) | old & AF | overflow | when(CF, carry != 0)))
    })
}

/// MUL, and IMUL with one operand: twice as wide a product, in AX, or in the data register and the accumulator.
fn multiply_wide<E: Env>(s: &mut CpuState, env: &mut E, insn: &Insn) -> Result<(), Exception> {
    let from = first(insn);
    let size = size_of(&from);
    let (a, b) = (low(s, RAX, size), load(s, env, &from)?);
    // `more`: the upper half says something the lower doesn't.
    let (product, more) = if insn.op() == Op::Mul {
        let product = u128::from(a) * u128::from(b);
        (product, product >> (size * 8) != 0)
    } else {
        signed_product(a, b, size)
    };
    set_product(s, size, product as u64, (product >> (size * 8)) as u64);
    put(s, CF | OF, when(CF | OF, more))
}

/// The product as signed numbers, and whether it needs more than `size` bytes.
const fn signed_product(a: u64, b: u64, size: usize) -> (u128, bool) {
    let product = sign_extend(a, size) as i64 as i128 * sign_extend(b, size) as i64 as i128;
    (product as u128, product != sign_extend(product as u64, size) as i64 as i128)
}

/// Stores the two halves of a double-width value: AH and AL for bytes, else the data register and the accumulator.
fn set_product(s: &mut CpuState, size: usize, lower: u64, upper: u64) {
    if size == 1 {
        set_low(s, RAX, 2, lower & 0xff | (upper & 0xff) << 8);
    } else {
        set_low(s, RAX, size, lower);
        set_low(s, RDX, size, upper);
    }
}

/// IMUL with two or three operands: the product cut to the operand size.
fn multiply<E: Env>(s: &mut CpuState, env: &mut E, insn: &Insn) -> Result<(), Exception> {
    let (to, left) = operands(insn);
    let right = insn.operand(2).unwrap_or(to);
    let (a, b) = (load(s, env, &left)?, load(s, env, &right)?);
    let (product, more) = signed_product(a, b, size_of(&to));
    store(s, env, &to, product as u64)?;
    put(s, CF | OF, when(CF | OF, more))
}

/// DIV and IDIV. #DE for a divisor of 0 and for a quotient that doesn't fit. Every flag is undefined.
fn divide<E: Env>(s: &mut CpuState, env: &mut E, insn: &Insn) -> Result<(), Exception> {
    let from = first(insn);
    let size = size_of(&from);
    let bits = size as u32 * 8;
    let divisor = load(s, env, &from)?;
    let dividend =
        if size == 1 { u128::from(low(s, RAX, 2)) } else { u128::from(low(s, RDX, size)) << bits | u128::from(low(s, RAX, size)) };
    if divisor == 0 {
        return Err(Exception::divide());
    }
    let (quotient, remainder) = if insn.op() == Op::Div {
        let divisor = u128::from(divisor);
        let quotient = dividend / divisor;
        if quotient > mask(size).into() {
            return Err(Exception::divide());
        }
        (quotient as u64, (dividend % divisor) as u64)
    } else {
        let unused = 128 - 2 * bits;
        let dividend = (dividend << unused) as i128 >> unused;
        let divisor = i128::from(sign_extend(divisor, size) as i64);
        // None for the most negative dividend by -1.
        let quotient = dividend.checked_div(divisor).ok_or(Exception::divide())?;
        if quotient != i128::from(sign_extend(quotient as u64, size) as i64) {
            return Err(Exception::divide());
        }
        (quotient as u64, (dividend % divisor) as u64)
    };
    set_product(s, size, quotient, remainder);
    Ok(())
}

/// BT, BTS, BTR and BTC. A register's bit number reaches outside a memory operand, either way; an
/// immediate's doesn't (SDM 2A, BT, and 3.1.1.9, `Bit(BitBase, BitOffset)`).
fn bit_test<E: Env>(s: &mut CpuState, env: &mut E, insn: &Insn) -> Result<(), Exception> {
    let (to, by) = operands(insn);
    let size = size_of(&to);
    let bits = size as u64 * 8;
    let number = load(s, env, &by)?;
    let bit = 1 << (number % bits);
    let op = insn.op();
    let change = |value: u64| match op {
        Op::Bts => Some(value | bit),
        Op::Btr => Some(value & !bit),
        Op::Btc => Some(value ^ bit),
        _ => None,
    };
    let old = match (&to, &by) {
        (Operand::Mem(mem), Operand::Reg(_)) => {
            let (n, offset) = address(s, mem);
            let units = sign_extend(number, size) as i64 >> bits.trailing_zeros();
            let offset = offset.wrapping_add((units as u64).wrapping_mul(size as u64)) & mask(mem.addr_size.into());
            if op == Op::Bt {
                read(s, env, n, offset, size)?
            } else {
                let mut seen = 0;
                update(s, env, (n, offset), size, insn.lock(), &mut |value| {
                    seen = value as u64;
                    change(seen).map(u128::from)
                })?;
                seen
            }
        }
        _ if op == Op::Bt => load(s, env, &to)?,
        _ => {
            let mut seen = 0;
            modify(s, env, &to, insn.lock(), |value| {
                seen = value;
                change(value)
            })?;
            seen
        }
    };
    put(s, CF, when(CF, old & bit != 0))
}

/// BSF and BSR. The destination is undefined for a source of 0: it is left alone, which is what APM 3 says it is.
fn bit_scan<E: Env>(s: &mut CpuState, env: &mut E, insn: &Insn) -> Result<(), Exception> {
    let (to, from) = operands(insn);
    let value = load(s, env, &from)?;
    if value != 0 {
        let found = if insn.op() == Op::Bsf { value.trailing_zeros() } else { 63 - value.leading_zeros() };
        store(s, env, &to, found.into())?;
    }
    put(s, ZF, when(ZF, value == 0))
}

fn popcnt<E: Env>(s: &mut CpuState, env: &mut E, insn: &Insn) -> Result<(), Exception> {
    let (to, from) = operands(insn);
    let value = load(s, env, &from)?;
    store(s, env, &to, value.count_ones().into())?;
    put(s, ARITHMETIC, when(ZF, value == 0))
}

/// What a byte does to a CRC with the polynomial 11EDC6F41H, both bit-reflected (SDM 2A, CRC32).
const CRC: [u32; 256] = {
    let mut table = [0; 256];
    let mut n = 0;
    while n < 256 {
        let mut value = n as u32;
        let mut bit = 0;
        while bit < 8 {
            value = value >> 1 ^ if value & 1 != 0 { 0x82f6_3b78 } else { 0 };
            bit += 1;
        }
        table[n] = value;
        n += 1;
    }
    table
};

fn crc32<E: Env>(s: &mut CpuState, env: &mut E, insn: &Insn) -> Result<(), Exception> {
    let (to, from) = operands(insn);
    let value = load(s, env, &from)?;
    if let Operand::Reg(r) = to {
        let bytes = &value.to_le_bytes()[..size_of(&from)];
        let crc = bytes.iter().fold(get(s, r) as u32, |crc, byte| crc >> 8 ^ CRC[usize::from(crc as u8 ^ byte)]);
        set(s, r, crc.into());
    }
    Ok(())
}

/// AAA, AAS, DAA and DAS (SDM 2A), which 64-bit mode doesn't have.
fn decimal(s: &mut CpuState, op: Op) -> Result<(), Exception> {
    let ax = low(s, RAX, 2);
    let al = ax & 0xff;
    let carry = s.rflags & CF != 0;
    let low_digit = al & 0xf > 9 || s.rflags & AF != 0;
    if matches!(op, Op::Aaa | Op::Aas) {
        let adjusted = match (low_digit, op) {
            (false, _) => ax,
            (true, Op::Aaa) => ax.wrapping_add(0x106),
            // AX - 6, then AH - 1.
            (true, _) => ax.wrapping_sub(0x106),
        };
        set_low(s, RAX, 2, adjusted & 0xff0f);
        return put(s, CF | AF, when(CF | AF, low_digit));
    }
    let high_digit = al > 0x99 || carry;
    let adjust = if low_digit { 6 } else { 0 } + if high_digit { 0x60 } else { 0 };
    let r = if op == Op::Daa { al.wrapping_add(adjust) } else { al.wrapping_sub(adjust) } & 0xff;
    set_low(s, RAX, 1, r);
    // DAS also carries when taking 6 from AL borrows. DAA's first step can't carry unless AL was above 99H.
    let carry = high_digit || op == Op::Das && low_digit && al < 6;
    put(s, ARITHMETIC & !OF, of_result(r, 1) | when(CF, carry) | when(AF, low_digit))
}

/// AAM and AAD: AL to two digits of a base and back. The base is the immediate, 10 as assemblers write it.
fn decimal_base(s: &mut CpuState, insn: &Insn) -> Result<(), Exception> {
    let Operand::Imm(base) = first(insn) else { unreachable!("AAM and AAD take an immediate") };
    let (al, ah) = (low(s, RAX, 1), low(s, RAX, 2) >> 8);
    let r = if insn.op() == Op::Aam {
        if base == 0 {
            return Err(Exception::divide());
        }
        set_low(s, RAX, 2, (al / base) << 8 | (al % base));
        al % base
    } else {
        let r = al.wrapping_add(ah.wrapping_mul(base)) & 0xff;
        set_low(s, RAX, 2, r);
        r
    };
    put(s, SF | ZF | PF, of_result(r, 1))
}
