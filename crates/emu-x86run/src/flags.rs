//! The guest's six arithmetic flags, put together from where a [`Point`](emu_x86gen::Point) says they are.

use emu_x86cpu::rflags;
use emu_x86gen::{FlagsAt, Term};

/// What `lahf` stores in AH: SF ZF AF PF CF, and bit 1.
const LOW: u64 = rflags::ARITHMETIC & 0xff;

/// RFLAGS bits from the form `lahf` and `seto al` leave in AX.
pub(crate) fn from_ax(ax: u16) -> u64 {
    (u64::from(ax >> 8) & LOW) | if ax & 1 != 0 { rflags::OF } else { 0 }
}

/// The form `add al, 0x7f` and `sahf` take.
pub(crate) fn to_ax(flags: u64) -> u16 {
    (((flags & LOW) | rflags::ONE) as u16) << 8 | u16::from(flags & rflags::OF != 0)
}

/// The flags at a point. `host` is the host's there, `saved` the area's, and `gpr` the guest's registers.
pub(crate) fn at(place: FlagsAt, host: u16, saved: u16, gpr: &[u64; 16]) -> u64 {
    let reg = |r: u8| gpr[usize::from(r & 15)];
    let term = |t: Term| match t {
        Term::Reg(r) => reg(r),
        Term::Imm(v) => v as i64 as u64,
    };
    match place {
        FlagsAt::Host => from_ax(host),
        FlagsAt::Saved => from_ax(saved),
        FlagsAt::Compare { a, b, size } => subtract(reg(a), term(b), size),
        FlagsAt::Test { a, b, size } => logic(reg(a) & term(b), size),
        FlagsAt::Added { result, term, size } => add(reg(result).wrapping_sub(term as i64 as u64), term as i64 as u64, size),
        FlagsAt::Logic { result, size } => logic(reg(result), size),
    }
}

fn mask(size: u8) -> u64 {
    u64::MAX >> (64 - 8 * u32::from(size))
}

fn bit(on: bool, flag: u64) -> u64 {
    if on { flag } else { 0 }
}

/// SF, ZF and PF, which only depend on the result (SDM volume 1, 3.4.3.1).
fn of_result(result: u64, size: u8) -> u64 {
    let result = result & mask(size);
    bit(result >> (8 * size - 1) != 0, rflags::SF)
        | bit(result == 0, rflags::ZF)
        | bit((result as u8).count_ones().is_multiple_of(2), rflags::PF)
}

/// AND, OR, XOR and TEST clear CF and OF. AF is undefined after them (SDM volume 2, AND); CPUs clear it.
fn logic(result: u64, size: u8) -> u64 {
    of_result(result, size)
}

fn add(a: u64, b: u64, size: u8) -> u64 {
    let (a, b) = (a & mask(size), b & mask(size));
    let sum = a.wrapping_add(b) & mask(size);
    let sign = 1 << (8 * size - 1);
    of_result(sum, size)
        | bit(sum < a, rflags::CF)
        | bit((a ^ b ^ sum) & 0x10 != 0, rflags::AF)
        | bit((a ^ sum) & (b ^ sum) & sign != 0, rflags::OF)
}

fn subtract(a: u64, b: u64, size: u8) -> u64 {
    let (a, b) = (a & mask(size), b & mask(size));
    let difference = a.wrapping_sub(b) & mask(size);
    let sign = 1 << (8 * size - 1);
    of_result(difference, size)
        | bit(a < b, rflags::CF)
        | bit((a ^ b ^ difference) & 0x10 != 0, rflags::AF)
        | bit((a ^ b) & (a ^ difference) & sign != 0, rflags::OF)
}

#[cfg(test)]
mod tests {
    use std::arch::asm;

    use super::*;

    const EDGES: [u64; 14] = [
        0,
        1,
        0x0f,
        0x10,
        0x7f,
        0x80,
        0xff,
        0x7fff,
        0x8000,
        0x7fff_ffff,
        0x8000_0000,
        0x7fff_ffff_ffff_ffff,
        0x8000_0000_0000_0000,
        u64::MAX,
    ];

    /// The CPU's own flags after `$op a, b`, and the result.
    macro_rules! cpu {
        ($op:literal, $a:expr, $b:expr, $size:expr) => {{
            let (mut a, flags): (u64, u64);
            // SAFETY: arithmetic on registers. The flags go through the stack, which asm! lets this use.
            unsafe {
                match $size {
                    1 => asm!(concat!($op, " {a:l}, {b:l}"), "pushfq", "pop {f}", a = inout(reg) $a => a, b = in(reg) $b, f = lateout(reg) flags),
                    2 => asm!(concat!($op, " {a:x}, {b:x}"), "pushfq", "pop {f}", a = inout(reg) $a => a, b = in(reg) $b, f = lateout(reg) flags),
                    4 => asm!(concat!($op, " {a:e}, {b:e}"), "pushfq", "pop {f}", a = inout(reg) $a => a, b = in(reg) $b, f = lateout(reg) flags),
                    _ => asm!(concat!($op, " {a}, {b}"), "pushfq", "pop {f}", a = inout(reg) $a => a, b = in(reg) $b, f = lateout(reg) flags),
                }
            }
            (a, flags & rflags::ARITHMETIC)
        }};
    }

    #[test]
    fn recomputed_flags_are_the_cpus() {
        let mut random = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = || {
            random ^= random << 13;
            random ^= random >> 7;
            random ^= random << 17;
            random
        };
        let mut pairs: Vec<(u64, u64)> = EDGES.iter().flat_map(|a| EDGES.iter().map(|b| (*a, *b))).collect();
        pairs.extend((0..2000).map(|_| (next(), next())));
        for (x, y) in pairs {
            for size in [1u8, 2, 4, 8] {
                let what = format!("{x:#x}, {y:#x}, {size} bytes");
                let mut gpr = [0; 16];
                (gpr[3], gpr[10]) = (x, y);
                let (_, cmp) = cpu!("cmp", x, y, size);
                assert_eq!(at(FlagsAt::Compare { a: 3, b: Term::Reg(10), size }, 0, 0, &gpr), cmp, "cmp {what}");
                let (_, test) = cpu!("test", x, y, size);
                assert_eq!(at(FlagsAt::Test { a: 3, b: Term::Reg(10), size }, 0, 0, &gpr) & !rflags::AF, test & !rflags::AF, "test {what}");

                let short = y as i32;
                let wide = short as i64 as u64;
                let (_, cmp) = cpu!("cmp", x, wide, size);
                assert_eq!(at(FlagsAt::Compare { a: 3, b: Term::Imm(short), size }, 0, 0, &gpr), cmp, "cmp with a constant {what}");
                let (sum, add) = cpu!("add", x, wide, size);
                gpr[3] = sum;
                assert_eq!(at(FlagsAt::Added { result: 3, term: short, size }, 0, 0, &gpr), add, "add {what}");
                let (result, xor) = cpu!("xor", x, y, size);
                gpr[3] = result;
                assert_eq!(at(FlagsAt::Logic { result: 3, size }, 0, 0, &gpr) & !rflags::AF, xor & !rflags::AF, "xor {what}");
            }
        }
    }

    #[test]
    fn ax_holds_every_combination() {
        for i in 0..64u64 {
            let bits = [rflags::CF, rflags::PF, rflags::AF, rflags::ZF, rflags::SF, rflags::OF];
            let flags = bits.iter().enumerate().filter(|(n, _)| (i >> n) & 1 != 0).map(|(_, b)| b).sum::<u64>();
            assert_eq!(from_ax(to_ax(flags)), flags);
            let back: u64;
            // SAFETY: registers, and the flags through the stack.
            unsafe { asm!("add al, 0x7f", "sahf", "pushfq", "pop {f}", f = lateout(reg) back, inout("rax") u64::from(to_ax(flags)) => _) };
            assert_eq!(back & rflags::ARITHMETIC, flags, "as the CPU loads them");
            assert_eq!(at(FlagsAt::Saved, 0, to_ax(flags), &[0; 16]), flags);
            assert_eq!(at(FlagsAt::Host, to_ax(flags), 0, &[0; 16]), flags);
        }
    }
}
