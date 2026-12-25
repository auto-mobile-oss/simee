//! Results worked out by hand from the manual, a group at a time.

use super::*;
use rflags::{AF, ARITHMETIC, CF, DF, OF, PF, SF, ZF};

/// RAX, RCX or RDX after an instruction in 64-bit code.
#[track_caller]
fn gives(bytes: &[u8], gpr: [u64; 3], flags: u64, result: [u64; 3], flags_after: u64) {
    let s = after(bytes, gpr, flags);
    let got: [u64; 3] = [s.gpr[0], s.gpr[1], s.gpr[2]];
    assert_eq!((got, s.rflags & (ARITHMETIC | DF)), (result, flags_after), "{bytes:02x?} from {gpr:x?}: {got:x?} {:x}", s.rflags);
}

#[test]
fn registers_by_width() {
    const A: u64 = 0x1111_2222_3333_4444;
    const C: u64 = 0xaaaa_bbbb_cccc_dddd;
    // mov rax, rcx; eax, ecx; ax, cx; al, cl; ah, cl; al, ch
    gives(&[0x48, 0x89, 0xc8], [A, C, 0], 0, [C, C, 0], 0);
    gives(&[0x89, 0xc8], [A, C, 0], 0, [0xcccc_dddd, C, 0], 0);
    gives(&[0x66, 0x89, 0xc8], [A, C, 0], 0, [0x1111_2222_3333_dddd, C, 0], 0);
    gives(&[0x88, 0xc8], [A, C, 0], 0, [0x1111_2222_3333_44dd, C, 0], 0);
    gives(&[0x88, 0xcc], [A, C, 0], 0, [0x1111_2222_3333_dd44, C, 0], 0);
    gives(&[0x88, 0xe8], [A, 0x1200, 0], 0, [0x1111_2222_3333_4412, 0x1200, 0], 0);
    // mov spl, al: with REX it isn't AH.
    let s = after(&[0x40, 0x88, 0xc4], [0x7f, 0, 0], 0);
    assert_eq!(s.gpr[4], STACK | 0x7f);
    // Every register by its number, through mov rN, imm32.
    for n in 0..16u8 {
        let s = after(&[0x48 | n >> 3, 0xc7, 0xc0 | n & 7, n, 0, 0, 0x80], [0; 3], 0);
        assert_eq!(s.gpr[usize::from(n)], 0xffff_ffff_8000_0000 | u64::from(n));
    }
}

#[test]
fn extensions_and_swaps() {
    // movzx eax, cl; movsx eax, cl; movsx rax, cx; movsxd rax, ecx
    gives(&[0x0f, 0xb6, 0xc1], [u64::MAX, 0x80, 0], 0, [0x80, 0x80, 0], 0);
    gives(&[0x0f, 0xbe, 0xc1], [0, 0x80, 0], 0, [0xffff_ff80, 0x80, 0], 0);
    gives(&[0x48, 0x0f, 0xbf, 0xc1], [0, 0x8000, 0], 0, [0xffff_ffff_ffff_8000, 0x8000, 0], 0);
    gives(&[0x48, 0x63, 0xc1], [0, 0x8000_0000, 0], 0, [0xffff_ffff_8000_0000, 0x8000_0000, 0], 0);
    // cbw, cwde, cdqe, cwd, cdq, cqo
    gives(&[0x66, 0x98], [0x1_0080, 0, 0], 0, [0x1_ff80, 0, 0], 0);
    gives(&[0x98], [0x5_0000_8000, 0, 0], 0, [0xffff_8000, 0, 0], 0);
    gives(&[0x48, 0x98], [0x8000_0000, 0, 0], 0, [0xffff_ffff_8000_0000, 0, 0], 0);
    gives(&[0x66, 0x99], [0x8000, 0, 0x7_0000], 0, [0x8000, 0, 0x7_ffff], 0);
    gives(&[0x99], [0x8000_0000, 0, 7], 0, [0x8000_0000, 0, 0xffff_ffff], 0);
    gives(&[0x48, 0x99], [1 << 63, 0, 0], 0, [1 << 63, 0, u64::MAX], 0);
    // bswap eax, rax
    gives(&[0x0f, 0xc8], [0x9_1122_3344, 0, 0], 0, [0x4433_2211, 0, 0], 0);
    gives(&[0x48, 0x0f, 0xc8], [0x1122_3344_5566_7788, 0, 0], 0, [0x8877_6655_4433_2211, 0, 0], 0);
    // xchg eax, ecx clears both upper halves; nop (xchg eax, eax) doesn't, but its long form does.
    gives(&[0x87, 0xc8], [0x1_0000_0001, 0x2_0000_0002, 0], 0, [2, 1, 0], 0);
    gives(&[0x90], [0x1_0000_0001, 0, 0], 0, [0x1_0000_0001, 0, 0], 0);
    gives(&[0x87, 0xc0], [0x1_0000_0001, 0, 0], 0, [1, 0, 0], 0);
    // lea eax, [rcx + rcx*8 - 1]; lea ax, ...
    gives(&[0x8d, 0x44, 0xc9, 0xff], [0, 0x2000_0000, 0], 0, [0x1fff_ffff, 0x2000_0000, 0], 0);
    gives(&[0x66, 0x8d, 0x44, 0xc9, 0xff], [0x7_0000, 0x1000, 0], 0, [0x7_8fff, 0x1000, 0], 0);
}

#[test]
fn wide_arithmetic() {
    // add rax, rcx: carry out, zero; signed overflow
    gives(&[0x48, 0x01, 0xc8], [u64::MAX, 1, 0], 0, [0, 1, 0], CF | PF | AF | ZF);
    gives(&[0x48, 0x01, 0xc8], [i64::MAX as u64, 1, 0], CF, [1 << 63, 1, 0], PF | AF | SF | OF);
    // add eax, ecx sees 32 bits
    gives(&[0x01, 0xc8], [0xffff_ffff, 1, 0], 0, [0, 1, 0], CF | PF | AF | ZF);
    // adc rax, rcx with everything set: the carry out of a + b + 1 where b + 1 wraps
    gives(&[0x48, 0x11, 0xc8], [5, u64::MAX, 0], CF, [5, u64::MAX, 0], CF | PF | AF);
    // sbb rax, rcx the same way
    gives(&[0x48, 0x19, 0xc8], [5, u64::MAX, 0], CF, [5, u64::MAX, 0], CF | PF | AF);
    // cmp ax, cx: most negative less 1
    gives(&[0x66, 0x39, 0xc8], [0x8000, 1, 0], 0, [0x8000, 1, 0], PF | AF | OF);
    // sub eax, -1 (imm8)
    gives(&[0x83, 0xe8, 0xff], [0, 0, 0], 0, [1, 0, 0], CF | AF);
    // inc and dec leave CF
    gives(&[0xff, 0xc0], [0xffff_ffff, 0, 0], CF, [0, 0, 0], CF | PF | AF | ZF);
    gives(&[0x48, 0xff, 0xc8], [0, 0, 0], 0, [u64::MAX, 0, 0], PF | AF | SF);
    // neg of 0 and of the most negative; not has no flags
    gives(&[0xf7, 0xd8], [0, 0, 0], CF, [0, 0, 0], PF | ZF);
    gives(&[0xf7, 0xd8], [0x8000_0000, 0, 0], 0, [0x8000_0000, 0, 0], CF | PF | SF | OF);
    gives(&[0xf6, 0xd0], [0x10f, 0, 0], CF | OF, [0x1f0, 0, 0], CF | OF);
    // and clears CF and OF; AF, undefined, stays
    gives(&[0x48, 0x21, 0xc8], [0xf0, 0x0f, 0], CF | OF | AF, [0, 0x0f, 0], PF | ZF | AF);
}

#[test]
fn wide_shifts() {
    // shl rax, cl by 65 is by 1; shl eax, cl by 33 too, and by 32 it only clears the upper half
    gives(&[0x48, 0xd3, 0xe0], [1 << 63 | 1, 65, 0], 0, [2, 65, 0], CF | OF);
    gives(&[0xd3, 0xe0], [0x7_4000_0000, 33, 0], 0, [0x8000_0000, 33, 0], PF | SF | OF);
    gives(&[0xd3, 0xe0], [0x7_4000_0000, 32, 0], CF | ZF, [0x4000_0000, 32, 0], CF | ZF);
    // sar rax, 63; shr rax, 1
    gives(&[0x48, 0xc1, 0xf8, 63], [1 << 63 | 1 << 62, 0, 0], 0, [u64::MAX, 0, 0], CF | PF | SF);
    gives(&[0x48, 0xd1, 0xe8], [1 << 63 | 1, 0, 0], 0, [1 << 62, 0, 0], CF | PF | OF);
    // rol ax, 4; ror rax, 1; rcl rax, 1; rcr eax, 1
    gives(&[0x66, 0xc1, 0xc0, 4], [0x1234, 0, 0], ZF, [0x2341, 0, 0], ZF | CF);
    gives(&[0x48, 0xd1, 0xc8], [1, 0, 0], 0, [1 << 63, 0, 0], CF | OF);
    gives(&[0x48, 0xd1, 0xd0], [1 << 63, 0, 0], CF, [1, 0, 0], CF | OF);
    gives(&[0xd1, 0xd8], [2, 0, 0], CF, [0x8000_0001, 0, 0], OF);
    // rcr rax, 63 rotates 65 bits: CF goes to bit 1
    gives(&[0x48, 0xc1, 0xd8, 63], [0, 0, 0], CF, [2, 0, 0], 0);
    // rcl ax, 17 is a whole turn
    gives(&[0x66, 0xc1, 0xd0, 17], [0xabcd, 0, 0], CF, [0xabcd, 0, 0], CF);
    // shld rax, rcx, 8; shrd eax, ecx, 4; shld ax, cx, 16 is defined, 17 isn't
    gives(&[0x48, 0x0f, 0xa4, 0xc8, 8], [0x0123_4567_89ab_cdef, 0xfe << 56, 0], 0, [0x2345_6789_abcd_effe, 0xfe << 56, 0], CF);
    gives(&[0x0f, 0xac, 0xc8, 4], [0x18, 5, 0], 0, [0x5000_0001, 5, 0], CF);
    gives(&[0x66, 0x0f, 0xa4, 0xc8, 16], [0x8001, 0x1234, 0], 0, [0x1234, 0x1234, 0], CF);
    gives(&[0x66, 0x0f, 0xa4, 0xc8, 17], [0x8001, 0x1234, 0], ZF, [0x8001, 0x1234, 0], ZF);
}

#[test]
fn multiplication() {
    // mul cl, cx, rcx
    gives(&[0xf6, 0xe1], [0x7_00ff, 0xff, 9], 0, [0x7_fe01, 0xff, 9], CF | OF);
    gives(&[0x66, 0xf7, 0xe1], [2, 3, 9], CF | OF | ZF, [6, 3, 0], ZF);
    gives(&[0x48, 0xf7, 0xe1], [u64::MAX, u64::MAX, 0], 0, [1, u64::MAX, u64::MAX - 1], CF | OF);
    gives(&[0xf7, 0xe1], [0xffff_ffff, 2, u64::MAX], 0, [0xffff_fffe, 2, 1], CF | OF);
    // imul cl; rcx; eax, ecx; eax, ecx, -3; rax, rcx, imm32
    gives(&[0xf6, 0xe9], [0xff, 0xff, 0], CF | OF, [1, 0xff, 0], 0);
    gives(&[0xf6, 0xe9], [0x80, 0xff, 0], 0, [0x80, 0xff, 0], CF | OF);
    gives(&[0x48, 0xf7, 0xe9], [u64::MAX, 2, 0], CF | OF, [u64::MAX - 1, 2, u64::MAX], 0);
    gives(&[0x0f, 0xaf, 0xc1], [0x1_0000, 0x1_0000, 0], 0, [0, 0x1_0000, 0], CF | OF);
    gives(&[0x6b, 0xc1, 0xfd], [0, 5, 0], CF | OF, [0xffff_fff1, 5, 0], 0);
    gives(&[0x48, 0x69, 0xc1, 0, 0, 0, 0x80], [0, 2, 0], CF | OF, [0xffff_ffff_0000_0000, 2, 0], 0);
}

#[test]
fn division() {
    // div cl: AL quotient, AH remainder
    gives(&[0xf6, 0xf1], [0x7_0000 | 1000, 7, 0], CF, [0x7_0000 | 6 << 8 | 142, 7, 0], CF);
    gives(&[0x48, 0xf7, 0xf1], [5, 1 << 63, 1], 0, [2, 1 << 63, 5], 0);
    // idiv ecx: -7 / 2 is -3 and leaves -1
    gives(&[0xf7, 0xf9], [0xffff_fff9, 2, 0xffff_ffff], 0, [0xffff_fffd, 2, 0xffff_ffff], 0);
    // The most negative quotient fits, one less doesn't.
    gives(&[0xf6, 0xf9], [0xff80, 1, 0], 0, [0x80, 1, 0], 0);
    let s = |rax: u64, rcx: u64, rdx: u64| {
        let mut s = long();
        (s.gpr[0], s.gpr[1], s.gpr[2]) = (rax, rcx, rdx);
        s
    };
    let ram = Ram::default();
    for (bytes, s) in [
        (&[0xf6, 0xf1][..], s(1, 0, 0)),
        (&[0xf6, 0xf1], s(0x100, 1, 0)),
        (&[0xf6, 0xf9], s(0xff7f, 1, 0)),
        (&[0xf6, 0xf9], s(0x80, 1, 0)),
        (&[0x48, 0xf7, 0xf1], s(0, 1, 1)),
        (&[0x48, 0xf7, 0xf9], s(1 << 63, u64::MAX, u64::MAX)),
        (&[0x48, 0xf7, 0xf9], s(0, u64::MAX, 1 << 63)),
        (&[0xf7, 0xf9], s(0, 0, 0)),
    ] {
        assert_eq!(fault(&s, &ram, bytes), Exception::divide(), "{bytes:02x?}");
    }
}

#[test]
fn bits() {
    // bt eax, ecx uses the count modulo 32; bts, btr, btc rax, imm
    gives(&[0x0f, 0xa3, 0xc8], [2, 33, 0], ZF, [2, 33, 0], ZF | CF);
    gives(&[0x48, 0x0f, 0xba, 0xe8, 63], [0, 0, 0], CF, [1 << 63, 0, 0], 0);
    gives(&[0x48, 0x0f, 0xba, 0xf0, 64], [1, 0, 0], 0, [0, 0, 0], CF);
    gives(&[0x48, 0x0f, 0xba, 0xf8, 1], [2, 0, 0], 0, [0, 0, 0], CF);
    // bsf, bsr rax, rcx; of 0 they leave the destination
    gives(&[0x48, 0x0f, 0xbc, 0xc1], [9, 0x5000, 0], ZF, [12, 0x5000, 0], 0);
    gives(&[0x48, 0x0f, 0xbd, 0xc1], [9, 0x5000, 0], 0, [14, 0x5000, 0], 0);
    gives(&[0x48, 0x0f, 0xbc, 0xc1], [9, 0, 0], 0, [9, 0, 0], ZF);
    // popcnt rax, rcx clears every flag but ZF
    gives(&[0xf3, 0x48, 0x0f, 0xb8, 0xc1], [0, 0xff00_0000_0000_0001, 0], ARITHMETIC, [9, 0xff00_0000_0000_0001, 0], 0);
    gives(&[0xf3, 0x48, 0x0f, 0xb8, 0xc1], [7, 0, 0], ARITHMETIC, [0, 0, 0], ZF);
}

#[test]
fn a_register_bit_number_reaches_outside_its_operand() {
    let mut ram = Ram::default();
    let mut s = long();
    s.gpr[3] = DATA;
    // bts [rbx], rax with bits 200 and -1; bts dword [rbx], eax with -33
    s.gpr[0] = 200;
    ok(&mut s, &mut ram, &[0x48, 0x0f, 0xab, 0x03]);
    assert_eq!(ram.peek(DATA + 24, 8), 1 << 8);
    s.gpr[0] = u64::MAX;
    ok(&mut s, &mut ram, &[0x48, 0x0f, 0xab, 0x03]);
    assert_eq!(ram.peek(DATA - 8, 8), 1 << 63);
    s.gpr[0] = 0xffff_ffdf;
    ok(&mut s, &mut ram, &[0x0f, 0xab, 0x03]);
    assert_eq!(ram.peek(DATA - 8, 4), 1 << 31);
    // With a 32-bit address the sum wraps; an immediate stays inside.
    s.gpr[3] = 0;
    ok(&mut s, &mut ram, &[0x67, 0x0f, 0xab, 0x03]);
    assert_eq!(ram.peek(0xffff_fff8, 4), 1 << 31);
    s.gpr[3] = DATA + 0x100;
    ok(&mut s, &mut ram, &[0x0f, 0xba, 0x2b, 33]);
    assert_eq!(ram.peek(DATA + 0x100, 8), 2);
}

#[test]
fn crc32() {
    // CRC-32C of "123456789" is E3069283H, a byte or eight at a time.
    let text = b"123456789";
    let mut s = long();
    let mut ram = Ram::default();
    s.gpr[0] = 0xffff_ffff_ffff_ffff;
    for byte in text {
        s.gpr[1] = u64::from(*byte) | 0x5500;
        ok(&mut s, &mut ram, &[0xf2, 0x0f, 0x38, 0xf0, 0xc1]);
    }
    assert_eq!(s.gpr[0], !0xe306_9283 & 0xffff_ffff);
    s.gpr[0] = 0xffff_ffff;
    s.gpr[1] = u64::from_le_bytes(*b"12345678");
    ok(&mut s, &mut ram, &[0xf2, 0x48, 0x0f, 0x38, 0xf1, 0xc1]);
    s.gpr[1] = b'9'.into();
    ok(&mut s, &mut ram, &[0xf2, 0x0f, 0x38, 0xf0, 0xc1]);
    assert_eq!(s.gpr[0], !0xe306_9283 & 0xffff_ffff);
}

#[test]
fn flag_instructions() {
    gives(&[0xf8], [0; 3], ARITHMETIC, [0; 3], ARITHMETIC & !CF);
    gives(&[0xf9], [0; 3], 0, [0; 3], CF);
    gives(&[0xf5], [0; 3], CF | ZF, [0; 3], ZF);
    gives(&[0xfd], [0; 3], 0, [0; 3], DF);
    gives(&[0xfc], [0; 3], DF | CF, [0; 3], CF);
    gives(&[0x9f], [0x1_0000, 0, 0], SF | CF | OF, [0x1_8300, 0, 0], SF | CF | OF);
    gives(&[0x9e], [0xff00, 0, 0], OF, [0xff00, 0, 0], ARITHMETIC);
    gives(&[0x9e], [0, 0, 0], ARITHMETIC, [0, 0, 0], OF);
}

/// AX and the flags after an instruction only 16- and 32-bit code has.
#[track_caller]
fn decimal(bytes: &[u8], ax: u64, flags: u64, result: u64, flags_after: u64) {
    let mut s = state(Mode::Bits32);
    s.gpr[0] = ax;
    s.rflags = rflags::ONE | flags;
    ok(&mut s, &mut Ram::default(), bytes);
    assert_eq!((s.gpr[0], s.rflags & ARITHMETIC), (result, flags_after), "{bytes:02x?} {ax:x}: {:x} {:x}", s.gpr[0], s.rflags);
}

#[test]
fn decimal_adjustment() {
    // 79 + 35 = AEH, adjusted to 114 (SDM 2A, DAA's example); 35 - 47 = EEH to 88 with a borrow (DAS's).
    decimal(&[0x27], 0xae, 0, 0x14, CF | AF | PF);
    decimal(&[0x2f], 0xee, CF | AF, 0x88, CF | AF | PF | SF);
    decimal(&[0x27], 0x09, 0, 0x09, PF);
    decimal(&[0x2f], 0x03, AF, 0xfd, CF | AF | SF);
    // aaa, aas
    decimal(&[0x37], 0x000b, 0, 0x0101, CF | AF);
    decimal(&[0x37], 0x0235, CF, 0x0205, 0);
    decimal(&[0x3f], 0x02fe, 0, 0x0108, CF | AF);
    // aam, aad; aam 0
    decimal(&[0xd4, 10], 63, 0, 0x0603, PF);
    decimal(&[0xd5, 10], 0x0603, 0, 63, PF);
    let s = state(Mode::Bits32);
    assert_eq!(fault(&s, &Ram::default(), &[0xd4, 0]), Exception::divide());
    // salc
    decimal(&[0xd6], 0x1234, CF, 0x12ff, CF);
}

#[test]
fn conditions() {
    // Every condition against every value of the flags it reads: setcc al, jcc, cmovcc.
    for cc in 0..16u8 {
        for bits in 0..32u64 {
            let f = |n: u32, flag: u64| if bits >> n & 1 != 0 { flag } else { 0 };
            let flags = f(0, CF) | f(1, PF) | f(2, ZF) | f(3, SF) | f(4, OF);
            let (cf, pf, zf, sf, of) = (bits & 1 != 0, bits & 2 != 0, bits & 4 != 0, bits & 8 != 0, bits & 16 != 0);
            let base = [of, cf, zf, cf || zf, sf, pf, sf != of, zf || sf != of][usize::from(cc / 2)];
            let holds = base != (cc % 2 == 1);
            assert_eq!(after(&[0x0f, 0x90 | cc, 0xc0], [0xffff, 0, 0], flags).gpr[0], 0xff00 | u64::from(holds), "set {cc:x} {flags:x}");
            let mut s = long();
            s.rflags = rflags::ONE | flags;
            assert_eq!(run(&mut s, &mut Ram::default(), &[0x70 | cc, 0x10]), Ok(Step::Next));
            assert_eq!(s.rip, CODE + 2 + if holds { 0x10 } else { 0 }, "j {cc:x} {flags:x}");
            // cmovcc eax, ecx clears the upper half either way.
            let moved = after(&[0x0f, 0x40 | cc, 0xc1], [0x7_0000_0001, 2, 0], flags).gpr[0];
            assert_eq!(moved, if holds { 2 } else { 1 }, "cmov {cc:x} {flags:x}");
        }
    }
}

#[test]
fn branches() {
    let mut ram = Ram::default();
    let go = |s: &CpuState, ram: &mut Ram, bytes: &[u8]| {
        let mut s = s.clone();
        assert_eq!(run(&mut s, ram, bytes), Ok(Step::Next), "{bytes:02x?}");
        s
    };
    let mut s = long();
    s.gpr[0] = 0x7777;
    s.gpr[3] = DATA;
    ram.poke(DATA, &[0x55, 0x55]);
    // jmp rax; jmp [rbx]; call rax; call -5 (to itself); ret; ret 0x10
    assert_eq!(go(&s, &mut ram, &[0xff, 0xe0]).rip, 0x7777);
    assert_eq!(go(&s, &mut ram, &[0xff, 0x23]).rip, 0x5555);
    let called = go(&s, &mut ram, &[0xff, 0xd0]);
    assert_eq!((called.rip, called.gpr[4], ram.peek(STACK - 8, 8)), (0x7777, STACK - 8, CODE + 2));
    let called = go(&s, &mut ram, &[0xe8, 0xfb, 0xff, 0xff, 0xff]);
    assert_eq!((called.rip, ram.peek(STACK - 8, 8)), (CODE, CODE + 5));
    let back = go(&called, &mut ram, &[0xc3]);
    assert_eq!((back.rip, back.gpr[4]), (CODE + 5, STACK));
    let back = go(&called, &mut ram, &[0xc2, 0x10, 0]);
    assert_eq!((back.rip, back.gpr[4]), (CODE + 5, STACK + 0x10));
    // To an address no code can have.
    s.gpr[0] = 1 << 47;
    ram.poke(STACK, &(1u64 << 47).to_le_bytes());
    for bytes in [&[0xff, 0xe0][..], &[0xff, 0xd0], &[0xc3]] {
        assert_eq!(fault(&s, &ram, bytes), Exception::protection(0), "{bytes:02x?}");
    }
    // 16-bit operands in 32-bit code cut EIP.
    let mut s = state(Mode::Bits32);
    s.rip = 0x12_3456;
    s.gpr[0] = 0xabcd_8000;
    assert_eq!(go(&s, &mut ram, &[0x66, 0xff, 0xe0]).rip, 0x8000);
    let called = go(&s, &mut ram, &[0x66, 0xe8, 0, 0]);
    assert_eq!((called.rip, called.gpr[4], ram.peek(STACK - 2, 2)), (0x345a, STACK - 2, 0x345a));
}

#[test]
fn loops() {
    let looped = |bytes: &[u8], rcx: u64, flags: u64| {
        let mut s = long();
        s.gpr[1] = rcx;
        s.rflags |= flags;
        assert_eq!(run(&mut s, &mut Ram::default(), bytes), Ok(Step::Next));
        (s.rip != CODE + bytes.len() as u64, s.gpr[1])
    };
    assert_eq!(looped(&[0xe2, 0x10], 2, 0), (true, 1));
    assert_eq!(looped(&[0xe2, 0x10], 1, 0), (false, 0));
    assert_eq!(looped(&[0xe2, 0x10], 0, 0), (true, u64::MAX));
    // loop with ecx
    assert_eq!(looped(&[0x67, 0xe2, 0x10], 0x5_0000_0000, 0), (true, 0xffff_ffff));
    // loope, loopne
    assert_eq!(looped(&[0xe1, 0x10], 2, ZF), (true, 1));
    assert_eq!(looped(&[0xe1, 0x10], 2, 0), (false, 1));
    assert_eq!(looped(&[0xe0, 0x10], 2, ZF), (false, 1));
    assert_eq!(looped(&[0xe0, 0x10], 2, 0), (true, 1));
    // jrcxz, jecxz
    assert_eq!(looped(&[0xe3, 0x10], 1 << 32, 0), (false, 1 << 32));
    assert_eq!(looped(&[0x67, 0xe3, 0x10], 1 << 32, 0), (true, 1 << 32));
}

#[test]
fn bound_and_undefined() {
    let mut s = state(Mode::Bits32);
    let mut ram = Ram::default();
    s.gpr[3] = DATA;
    // From -1 to 5, both allowed.
    ram.poke(DATA, &[0xff, 0xff, 0xff, 0xff, 5, 0, 0, 0]);
    for (index, inside) in [(0u32, true), (5, true), (6, false), (u32::MAX, true), (u32::MAX - 1, false)] {
        s.gpr[0] = index.into();
        if inside {
            ok(&mut s.clone(), &mut ram, &[0x62, 0x03]);
        } else {
            assert_eq!(fault(&s, &ram, &[0x62, 0x03]).vector, vector::BR, "{index:x}");
        }
    }
    for bytes in [&[0x0f, 0x0b][..], &[0x0f, 0xb9, 0xc0], &[0x0f, 0xff, 0xc0]] {
        assert_eq!(fault(&s, &ram, bytes), Exception::undefined());
    }
}

#[test]
fn exchanges() {
    let mut ram = Ram::default();
    let mut s = long();
    s.gpr[3] = DATA;
    s.gpr[1] = 5;
    ram.poke(DATA, &7u64.to_le_bytes());
    // xchg [rbx], rcx: locked without a prefix
    ok(&mut s, &mut ram, &[0x48, 0x87, 0x0b]);
    assert_eq!((s.gpr[1], ram.peek(DATA, 8), &ram.locked[..]), (7, 5, &[8][..]));
    // xadd [rbx], ecx, then with lock
    ok(&mut s, &mut ram, &[0x0f, 0xc1, 0x0b]);
    assert_eq!((s.gpr[1], ram.peek(DATA, 8), ram.locked.len()), (5, 12, 1));
    ok(&mut s, &mut ram, &[0xf0, 0x0f, 0xc1, 0x0b]);
    assert_eq!((s.gpr[1], ram.peek(DATA, 8), ram.locked.len()), (12, 17, 2));
    // xadd rax, rax doubles
    gives(&[0x48, 0x0f, 0xc1, 0xc0], [21, 0, 0], 0, [42, 0, 0], 0);
    // xadd al, cl
    gives(&[0x0f, 0xc0, 0xc8], [0xff, 1, 0], 0, [0, 0xff, 0], CF | PF | AF | ZF);
    // cmpxchg ecx, edx with EAX equal: RAX's upper half stays; and not equal: the flags of 1 - 2
    gives(&[0x0f, 0xb1, 0xd1], [0x9_0000_0002, 2, 3], 0, [0x9_0000_0002, 3, 3], PF | ZF);
    gives(&[0x0f, 0xb1, 0xd1], [0x9_0000_0001, 2, 3], 0, [2, 2, 3], CF | PF | AF | SF);
    // lock add, inc, bts are locked too; without the prefix they aren't
    ram.locked.clear();
    ok(&mut s, &mut ram, &[0xf0, 0x48, 0x83, 0x03, 1]);
    ok(&mut s, &mut ram, &[0xf0, 0xff, 0x03]);
    ok(&mut s, &mut ram, &[0xf0, 0x0f, 0xba, 0x2b, 8]);
    ok(&mut s, &mut ram, &[0x48, 0x83, 0x03, 1]);
    assert_eq!((ram.peek(DATA, 8), &ram.locked[..]), (17 + 2 + 0x100 + 1, &[8, 4, 4][..]));
}

#[test]
fn exchanges_of_pairs() {
    let mut ram = Ram::default();
    let mut s = long();
    s.gpr[6] = DATA;
    s.gpr[..4].copy_from_slice(&[1, 0x33, 2, 0x44]);
    ram.poke(DATA, &[1]);
    ram.poke(DATA + 8, &[2]);
    s.rflags |= CF | OF;
    // lock cmpxchg16b [rsi], which matches and stores RCX:RBX, and then doesn't
    ok(&mut s, &mut ram, &[0xf0, 0x48, 0x0f, 0xc7, 0x0e]);
    assert_eq!((ram.peek(DATA, 8), ram.peek(DATA + 8, 8), &ram.locked[..]), (0x44, 0x33, &[16][..]));
    assert_eq!(s.rflags & ARITHMETIC, CF | OF | ZF);
    ok(&mut s, &mut ram, &[0xf0, 0x48, 0x0f, 0xc7, 0x0e]);
    assert_eq!((s.gpr[0], s.gpr[2], s.rflags & ARITHMETIC), (0x44, 0x33, CF | OF));
    // cmpxchg8b on the same bytes: EDX:EAX gets the lower 8, and the upper halves go
    s.gpr[0] = u64::MAX;
    ok(&mut s, &mut ram, &[0x0f, 0xc7, 0x0e]);
    assert_eq!((s.gpr[0], s.gpr[2]), (0x44, 0));
    ok(&mut s, &mut ram, &[0x0f, 0xc7, 0x0e]);
    assert_eq!(ram.peek(DATA, 8), 0x33_0000_0044);
    // 16 bytes have to be aligned, whatever CR0.AM says.
    s.gpr[6] = DATA + 8;
    assert_eq!(fault(&s, &ram, &[0x48, 0x0f, 0xc7, 0x0e]), Exception::protection(0));
}

#[test]
fn table_lookup() {
    let mut ram = Ram::default();
    ram.poke(DATA + 0x80, &[0x5a]);
    let mut s = long();
    (s.gpr[0], s.gpr[3]) = (0x1180, DATA);
    ok(&mut s, &mut ram, &[0xd7]);
    assert_eq!(s.gpr[0], 0x115a);
}
