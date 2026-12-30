//! String instructions: every prefix, direction and address size, and going on after a fault half way.

use super::*;
use rflags::{ARITHMETIC, CF, DF, ZF};

/// RSI at [`DATA`], RDI a page and a bit on, and `count` in RCX.
fn start(count: u64) -> (CpuState, Ram) {
    let mut s = long();
    (s.gpr[6], s.gpr[7], s.gpr[1]) = (DATA, DATA + 0x1800, count);
    let mut ram = Ram::default();
    let text: Vec<u8> = (0..0x1800u32).map(|i| (i * 7 + i / 256) as u8 | 1).collect();
    ram.poke(DATA, &text);
    (s, ram)
}

/// Runs until the instruction is done: how many times it said there was more.
fn finish(s: &mut CpuState, ram: &mut Ram, bytes: &[u8]) -> usize {
    let rip = s.rip;
    let mut repeats = 0;
    while run(s, ram, bytes).expect("no fault") == Step::Repeat {
        assert_eq!(s.rip, rip);
        repeats += 1;
    }
    assert_eq!(s.rip, rip + bytes.len() as u64);
    repeats
}

#[test]
fn many_elements_at_once_are_what_one_at_a_time_gives() {
    // The distance from source to destination, down to overlaps that make a pattern.
    for apart in [0x1800, 0x1000, 0x7ff, 64, 9, 8, 7, 3, 1, 0, u64::MAX, 0xffff_ffff_ffff_fff0] {
        for count in [0, 1, 2, 7, 600] {
            for flags in [0, DF] {
                for bytes in [&[0xf3, 0xa4][..], &[0xf3, 0x66, 0xa5], &[0xf3, 0x48, 0xa5], &[0xf3, 0xaa], &[0xf3, 0xab], &[0xf2, 0xa4]] {
                    let (mut s, mut one) = start(count);
                    s.gpr[0] = 0x8877_6655_4433_2211;
                    s.gpr[6] += 0x801;
                    s.gpr[7] = s.gpr[6].wrapping_add(apart);
                    s.rflags |= flags;
                    let mut many = one.clone();
                    many.plain = true;
                    let mut s2 = s.clone();
                    finish(&mut s, &mut one, bytes);
                    finish(&mut s2, &mut many, bytes);
                    assert_eq!((&s2, &many), (&s, &one), "{bytes:02x?} {apart:x} {count} {flags:x}");
                    assert_eq!(s.gpr[1], 0);
                }
            }
        }
    }
}

#[test]
fn a_page_at_a_time() {
    let (mut s, mut ram) = start(0x1800);
    ram.plain = true;
    ram.accesses.clear();
    let repeats = finish(&mut s, &mut ram, &[0xf3, 0xa4]);
    // 4 KiB pages from DATA, and from the middle of one: three pieces, a read and a write each.
    assert_eq!((repeats, ram.accesses.len()), (2, 6));
    assert!(ram.accesses.iter().all(|&(at, len)| at % 4096 + len as u64 <= 4096));
    // One element at a time also comes back, long before a page's end.
    let (mut s, mut ram) = start(0x1800);
    assert_eq!(finish(&mut s, &mut ram, &[0xf3, 0xa4]), 0x1800 / 128 - 1);
}

#[test]
fn a_misaligned_copy_goes_by_pages_too() {
    // rep movsq, rep movsd and rep stosq over 8 pages, with one or both ends across every page's end.
    for (bytes, size) in [(&[0xf3, 0x48, 0xa5][..], 8), (&[0xf3, 0xa5], 4), (&[0xf3, 0x48, 0xab], 8)] {
        for (from, to) in [(0x2_0004, 0x4_0000), (0x2_0000, 0x4_0002), (0x2_0004, 0x4_0002), (0x2_0001, 0x4_0001)] {
            let mut s = long();
            (s.gpr[0], s.gpr[1], s.gpr[6], s.gpr[7]) = (0x0102_0304_0506_0708, 0x8000 / size, from, to);
            let mut many = Ram { plain: true, ..Ram::default() };
            many.poke(from, &(0..0x8000u32).map(|i| (i * 7 + i / 256) as u8).collect::<Vec<_>>());
            let (mut s2, mut one) = (s.clone(), Ram { plain: false, ..many.clone() });
            finish(&mut s, &mut many, bytes);
            finish(&mut s2, &mut one, bytes);
            assert_eq!((&s, &many), (&s2, &one), "{bytes:02x?} {from:x} {to:x}");
            // At most two pieces and two single elements a page, with two accesses and two questions each.
            let calls = many.accesses.len() + many.asked;
            assert!(calls <= 9 * 4 * 4, "{bytes:02x?} {from:x} {to:x}: {calls} calls");
        }
    }
}

#[test]
fn repeating_with_32_bit_addresses_clears_the_upper_halves() {
    let high = 0xff << 32;
    // Which of RSI and RDI it does that to: movs, stos, lods, cmps, scas, as a Xeon 6975P-C did.
    for (op, from, to) in [(0xa4, true, true), (0xaa, false, true), (0xac, false, false), (0xa6, false, false), (0xae, false, false)] {
        let left = |used: bool, value: u64| if used { value } else { high | value };
        for prefix in [0xf2, 0xf3] {
            let bytes = [0x67, prefix, op];
            // A count of 0.
            let (mut s, mut ram) = start(high);
            (s.gpr[6], s.gpr[7]) = (high | 5, high | 6);
            ok(&mut s, &mut ram, &bytes);
            assert_eq!((s.gpr[1], s.gpr[6], s.gpr[7]), (0, left(from, 5), left(to, 6)), "{bytes:02x?}");
            assert!(ram.accesses.is_empty());
            // A first element that isn't there, and one that a trap follows.
            (s.gpr[1], s.gpr[6], s.gpr[7], s.rip) = (high | 3, high | DATA, high | DATA, CODE);
            let mut trapped = s.clone();
            ram.no_read.insert(DATA);
            ram.no_write.insert(DATA);
            assert_eq!(run(&mut s, &mut ram, &bytes).expect_err("a fault").address, Some(DATA));
            assert_eq!((s.gpr[1], s.gpr[6], s.gpr[7], s.rip), (3, left(from, DATA), left(to, DATA), CODE), "{bytes:02x?}");
            trapped.rflags |= rflags::TF;
            run(&mut trapped, &mut Ram::default(), &bytes).expect("no fault");
            assert_eq!(trapped.gpr[1], 2);
        }
    }
    // Without a prefix nothing changes before a fault; with 64-bit addresses nothing is cut.
    let (mut s, mut ram) = start(high);
    s.gpr[6] |= high;
    ram.no_read.insert(DATA);
    fault(&s, &ram, &[0x67, 0xac]);
    s.gpr[1] = 0;
    let gpr = s.gpr;
    ok(&mut s, &mut ram, &[0xf3, 0xa4]);
    assert_eq!(s.gpr, gpr);
}

#[test]
fn without_a_prefix_one_element() {
    let (mut s, mut ram) = start(9);
    ok(&mut s, &mut ram, &[0x48, 0xa5]);
    assert_eq!((s.gpr[1], s.gpr[6], s.gpr[7]), (9, DATA + 8, DATA + 0x1808));
    assert_eq!(ram.peek(DATA + 0x1800, 8), ram.peek(DATA, 8));
    // lodsd clears the upper half, lodsb keeps the rest; backwards.
    s.gpr[0] = u64::MAX;
    s.rflags |= DF;
    ok(&mut s, &mut ram, &[0xad]);
    assert_eq!((s.gpr[0], s.gpr[6]), (ram.peek(DATA + 8, 4), DATA + 4));
    s.gpr[0] = u64::MAX;
    ok(&mut s, &mut ram, &[0xac]);
    assert_eq!((s.gpr[0], s.gpr[6]), (u64::MAX << 8 | ram.peek(DATA + 4, 1), DATA + 3));
}

#[test]
fn a_fault_half_way_stops_at_its_element() {
    for plain in [false, true] {
        for write in [false, true] {
            let (mut s, mut ram) = start(1000);
            ram.plain = plain;
            let whole = {
                let (mut s, mut ram) = (s.clone(), ram.clone());
                finish(&mut s, &mut ram, &[0xf3, 0x48, 0xa5]);
                (s, ram)
            };
            // In the middle of element 100.
            let bad = if write { DATA + 0x1800 } else { DATA } + 100 * 8 + 3;
            if write { &mut ram.no_write } else { &mut ram.no_read }.insert(bad);
            let error = run(&mut s, &mut ram, &[0xf3, 0x48, 0xa5]).expect_err("a fault");
            assert_eq!(error.address, Some(bad));
            assert_eq!((s.rip, s.gpr[1], s.gpr[6], s.gpr[7]), (CODE, 900, DATA + 800, DATA + 0x1800 + 800));
            assert_eq!(ram.peek(DATA + 0x1800 + 800, 8), 0);
            // The page is there now: it goes on.
            ram.no_read.clear();
            ram.no_write.clear();
            finish(&mut s, &mut ram, &[0xf3, 0x48, 0xa5]);
            assert_eq!((s, ram), whole);
        }
    }
}

#[test]
fn comparing() {
    let (mut s, mut ram) = start(100);
    let text: Vec<u8> = (0..100).map(|i| ram.peek(DATA + i, 1) as u8).collect();
    ram.poke(DATA + 0x1800, &text);
    let before = s.clone();
    // repe cmpsb to the end
    finish(&mut s, &mut ram, &[0xf3, 0xa6]);
    assert_eq!((s.gpr[1], s.gpr[6], s.rflags & ZF), (0, DATA + 100, ZF));
    // Element 40 is larger in RDI's: it stops after that one, with its flags.
    ram.poke(DATA + 0x1800 + 40, &[text[40] + 1]);
    let mut s = before.clone();
    finish(&mut s, &mut ram, &[0xf3, 0xa6]);
    assert_eq!((s.gpr[1], s.gpr[6], s.gpr[7]), (59, DATA + 41, DATA + 0x1800 + 41));
    assert_eq!(s.rflags & (CF | ZF), CF);
    // A fault on the way leaves the flags from before, but the registers where it is.
    let mut s = before.clone();
    s.rflags |= ARITHMETIC;
    ram.no_read.insert(DATA + 20);
    run(&mut s, &mut ram, &[0xf3, 0xa6]).expect_err("a fault");
    assert_eq!((s.gpr[1], s.rflags & ARITHMETIC), (80, ARITHMETIC));
    ram.no_read.clear();
    // repne scasb: a strlen, and one that finds nothing
    ram.poke(DATA + 33, &[0]);
    let mut s = before.clone();
    s.gpr[7] = DATA;
    s.gpr[1] = u64::MAX;
    finish(&mut s, &mut ram, &[0xf2, 0xae]);
    assert_eq!((!s.gpr[1] - 1, s.gpr[7], s.rflags & ZF), (33, DATA + 34, ZF));
    let mut s = before;
    s.gpr[7] = DATA;
    s.gpr[1] = 33;
    finish(&mut s, &mut ram, &[0xf2, 0xae]);
    assert_eq!((s.gpr[1], s.rflags & ZF), (0, 0));
}

#[test]
fn a_count_of_0_does_nothing() {
    for bytes in [&[0xf3, 0xa4][..], &[0xf3, 0xa6], &[0xf2, 0xae], &[0xf3, 0xac], &[0xf3, 0xab], &[0xf3, 0x6e]] {
        let (mut s, mut ram) = start(0);
        s.rflags |= ARITHMETIC;
        let mut expected = s.clone();
        expected.rip += bytes.len() as u64;
        assert_eq!(run(&mut s, &mut ram, bytes), Ok(Step::Next));
        assert_eq!(s, expected, "{bytes:02x?}");
        assert!(ram.accesses.is_empty());
    }
}

#[test]
fn address_sizes_and_segments() {
    // addr32 rep movsb: the registers wrap at 32 bits and lose their upper halves.
    let (mut s, mut ram) = start(2 | 5 << 32);
    ram.plain = true;
    s.gpr[6] = 7 << 32 | 0xffff_ffff;
    ram.poke(0xffff_ffff, &[0xa1]);
    ram.poke(0, &[0xa2]);
    finish(&mut s, &mut ram, &[0x67, 0xf3, 0xa4]);
    assert_eq!((s.gpr[1], s.gpr[6], s.gpr[7]), (0, 1, DATA + 0x1802));
    assert_eq!(ram.peek(DATA + 0x1800, 2), 0xa2a1);
    // 16-bit code: SI and DI wrap at 64 KiB, and ES is always the destination's.
    let mut s = state(Mode::Bits16);
    s.seg[seg::ES].base = 0x2_0000;
    s.seg[seg::FS].base = 0x3_0000;
    (s.gpr[6], s.gpr[7], s.gpr[1]) = (0xfffe, 0x9_0000, 2);
    ram.poke(0x3_fffe, &[1, 2]);
    ram.poke(0x3_0000, &[3, 4]);
    finish(&mut s, &mut ram, &[0x64, 0xf3, 0xa5]);
    assert_eq!((ram.peek(0x2_0000, 4), s.gpr[6], s.gpr[7]), (0x0403_0201, 2, 0x9_0004));
    // Bulk moves stop where the segment does.
    let mut s = state(Mode::Bits32);
    (s.gpr[6], s.gpr[7], s.gpr[1]) = (DATA, 0x9000, 100);
    s.seg[seg::ES].limit = 0x9000 + 49;
    assert_eq!(run(&mut s, &mut ram, &[0xf3, 0xa4]), Err(Exception::protection(0)));
    assert_eq!((s.gpr[1], s.gpr[7]), (50, 0x9032));
}

#[test]
fn a_trap_flag_stops_after_every_iteration() {
    let (mut s, mut ram) = start(3);
    ram.plain = true;
    s.rflags |= rflags::TF;
    assert_eq!(finish(&mut s, &mut ram, &[0xf3, 0xa4]), 2);
}

#[test]
fn ports() {
    let (mut s, mut ram) = start(3);
    ram.port = 0xddcc_bbaa;
    s.gpr[2] = 0x3f8;
    // rep outsb, rep insd
    finish(&mut s, &mut ram, &[0xf3, 0x6e]);
    let sent: Vec<u8> = ram.ports.iter().flat_map(|(port, bytes)| [&port.to_le_bytes()[..], &bytes[..]].concat()).collect();
    let text = |i| ram.peek(DATA + i, 1) as u8;
    assert_eq!(sent, [0xf8, 3, text(0), 0xf8, 3, text(1), 0xf8, 3, text(2)]);
    s.gpr[1] = 2;
    finish(&mut s, &mut ram, &[0xf3, 0x6d]);
    assert_eq!(ram.peek(DATA + 0x1800, 8), 0xddcc_bbaa_ddcc_bbaa);

    // Above IOPL the TSS's map decides: a clear bit for each port.
    let mut s = user(s);
    s.gpr[1] = 1;
    s.tr.base = 0xa000;
    // Port 3F8H's bit is in byte 7FH of the map. The CPU reads the next one too, and it isn't there.
    s.tr.limit = 0x68 + 0x7f;
    ram.poke(0xa066, &[0x68, 0]);
    assert_eq!(fault(&s, &ram, &[0x6e]), Exception::protection(0));
    s.tr.limit += 1;
    ok(&mut s.clone(), &mut ram, &[0x6e]);
    ram.poke(0xa000 + 0x68 + 0x7f, &[1]);
    assert_eq!(fault(&s, &ram, &[0x6e]), Exception::protection(0));
    // The next port has its own bit; an access of 4 ports needs all of theirs.
    s.gpr[2] = 0x3f9;
    ok(&mut s.clone(), &mut ram, &[0x6e]);
    s.gpr[2] = 0x3f5;
    assert_eq!(fault(&s, &ram, &[0x6f]), Exception::protection(0));
    // A 16-bit TSS has no map.
    s.gpr[2] = 0x3f9;
    let attrs = std::mem::replace(&mut s.tr.attrs, 0x83);
    assert_eq!(fault(&s, &ram, &[0x6e]), Exception::protection(0));
    s.tr.attrs = attrs;
    s.rflags |= rflags::IOPL;
    s.tr.limit = 0;
    ok(&mut s, &mut ram, &[0x6e]);
}
