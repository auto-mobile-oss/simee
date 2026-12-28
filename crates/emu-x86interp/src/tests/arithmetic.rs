//! Arithmetic, logic, shifts and rotates: every pair of bytes against a model written bit by bit.

use super::*;
use rflags::{AF, ARITHMETIC, CF, OF, PF, SF, ZF};

/// Flags from their names' values.
fn flags(cf: bool, pf: bool, af: bool, zf: bool, sf: bool, of: bool) -> u64 {
    [(cf, CF), (pf, PF), (af, AF), (zf, ZF), (sf, SF), (of, OF)].into_iter().filter(|(on, _)| *on).map(|(_, bit)| bit).sum()
}

/// SF, ZF and PF of a byte, the long way.
fn plain(r: u8) -> u64 {
    let ones = (0..8).filter(|i| r & 1 << i != 0).count();
    flags(false, ones % 2 == 0, false, r == 0, r > 127, false)
}

/// Eight one-bit full adders. Subtraction adds the complement and turns the carries round.
fn adder(a: u8, b: u8, carry: bool) -> (u8, bool, bool, bool) {
    let (mut r, mut c, mut half, mut into_top) = (0, carry, false, false);
    for i in 0..8 {
        if i == 7 {
            into_top = c;
        }
        let (x, y) = (a >> i & 1 != 0, b >> i & 1 != 0);
        r |= u8::from(x ^ y ^ c) << i;
        c = x && y || x && c || y && c;
        if i == 3 {
            half = c;
        }
    }
    (r, c, half, c != into_top)
}

fn sum(a: u8, b: u8, carry: bool) -> (u8, u64) {
    let (r, c, half, of) = adder(a, b, carry);
    (r, plain(r) | flags(c, false, half, false, false, of))
}

fn difference(a: u8, b: u8, borrow: bool) -> (u8, u64) {
    let (r, c, half, of) = adder(a, !b, !borrow);
    (r, plain(r) | flags(!c, false, !half, false, false, of))
}

#[test]
fn every_pair_of_bytes() {
    // The opcode of `op al, cl`, and what it should give; the last says whether AL is written.
    type Model = fn(u8, u8, bool) -> (u8, u64);
    let cases: [(u8, Model, bool); 9] = [
        (0x00, |a, b, _| sum(a, b, false), true),
        (0x10, sum, true),
        (0x28, |a, b, _| difference(a, b, false), true),
        (0x18, difference, true),
        (0x38, |a, b, _| difference(a, b, false), false),
        (0x20, |a, b, _| (a & b, plain(a & b)), true),
        (0x08, |a, b, _| (a | b, plain(a | b)), true),
        (0x30, |a, b, _| (a ^ b, plain(a ^ b)), true),
        (0x84, |a, b, _| (a & b, plain(a & b)), false),
    ];
    let mut ram = Ram::default();
    for (opcode, model, writes) in cases {
        let start = long();
        // modrm: cl to al
        let insn = insn(&start, &[opcode, 0xc8]);
        for n in 0..1u32 << 17 {
            let (a, b, carry) = (n as u8, (n >> 8) as u8, n >> 16 != 0);
            let mut s = start.clone();
            s.gpr[0] = 0x1122_3344_5566_7700 | u64::from(a);
            s.gpr[1] = b.into();
            s.rflags = rflags::ONE | if carry { CF } else { 0 };
            step(&mut s, &mut ram, &insn).expect("no fault");
            let (r, flags) = model(a, b, carry);
            assert_eq!(s.gpr[0], 0x1122_3344_5566_7700 | u64::from(if writes { r } else { a }), "{opcode:x} {a:x} {b:x} {carry}");
            assert_eq!(s.rflags & ARITHMETIC, flags, "{opcode:x} {a:x} {b:x} {carry}");
        }
    }
}

/// One step of a shift or rotate of 8 bits: the opcode's extension, the value and CF. The value, CF, and OF
/// for a count of 1.
fn one_bit(which: u8, a: u8, cf: bool) -> (u8, bool, bool) {
    let (top, bottom) = (a & 0x80 != 0, a & 1 != 0);
    let left = |carry_in: bool| (a << 1 | u8::from(carry_in), top);
    let right = |carry_in: bool| (a >> 1 | u8::from(carry_in) << 7, bottom);
    let (r, out) = match which {
        0 => left(top),
        1 => right(bottom),
        2 => left(cf),
        3 => right(cf),
        5 => right(false),
        7 => right(top),
        _ => left(false),
    };
    (r, out, (r ^ a) & 0x80 != 0)
}

#[test]
fn every_shift_and_rotate_of_a_byte() {
    let mut ram = Ram::default();
    for which in 0..8u8 {
        let start = long();
        // op al, cl
        let insn = insn(&start, &[0xd2, 0xc0 | which << 3]);
        for n in 0..1u32 << 17 {
            let (a, count, carry) = (n as u8, (n >> 8) as u8, n >> 16 != 0);
            let mut s = start.clone();
            s.gpr[0] = a.into();
            s.gpr[1] = count.into();
            // The others on, to see that they stay where they should.
            let before = ARITHMETIC & !CF | if carry { CF } else { 0 };
            s.rflags = rflags::ONE | before;
            let undefined = crate::undefined_flags_in(&s, &insn);
            step(&mut s, &mut ram, &insn).expect("no fault");
            let count = count & 31;
            let (mut r, mut cf, mut of) = (a, carry, true);
            for _ in 0..count {
                (r, cf, of) = one_bit(which, r, cf);
            }
            let rotate = which < 4;
            let mut expected = if count == 0 {
                before
            } else if rotate {
                before & !(CF | OF)
            } else {
                plain(r)
            };
            if count != 0 {
                expected |= flags(cf, false, false, false, false, of);
            }
            let name = format!("/{which} {a:x} by {count}, CF {carry}");
            assert_eq!(s.gpr[0], u64::from(r), "{name}");
            assert_eq!((s.rflags ^ expected) & ARITHMETIC & !undefined, 0, "{name}: {:x} {expected:x}", s.rflags);
            // What is undefined stays.
            assert_eq!((s.rflags ^ before) & undefined, 0, "{name}");
            // And no more is called undefined than the manual does.
            let may = match count {
                0 => 0,
                1 if rotate => 0,
                1 => AF,
                _ if rotate => OF,
                8.. if which != 7 => AF | OF | CF,
                _ => AF | OF,
            };
            assert_eq!(undefined, may, "{name}");
        }
    }
}
