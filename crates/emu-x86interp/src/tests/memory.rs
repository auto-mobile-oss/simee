//! Segments, canonical addresses, limits, the stack in every width, and wrapping.

use super::*;

const GP: Exception = Exception::protection(0);
const SS: Exception = Exception::stack(0);

#[test]
fn addresses_have_to_be_canonical() {
    let ram = Ram::default();
    let mut s = long();
    // The last qword below the hole, one byte further, in it, and just above.
    s.gpr[3] = 0x7fff_ffff_fff8;
    ok(&mut s.clone(), &mut Ram::default(), &[0x48, 0x8b, 0x03]);
    for at in [0x7fff_ffff_fff9, 0x8000_0000_0000, 0xffff_7fff_ffff_ffff] {
        s.gpr[3] = at;
        assert_eq!(fault(&s, &ram, &[0x48, 0x8b, 0x03]), GP);
        // [rbp] is the stack's, whatever is done to it, unless FS or GS says otherwise.
        s.gpr[5] = at;
        assert_eq!(fault(&s, &ram, &[0x48, 0x8b, 0x45, 0]), SS);
        assert_eq!(fault(&s, &ram, &[0x3e, 0x48, 0x8b, 0x45, 0]), SS);
        assert_eq!(fault(&s, &ram, &[0x64, 0x48, 0x8b, 0x45, 0]), GP);
        // push, pop, call, ret
        s.gpr[4] = at;
        for bytes in [&[0x50][..], &[0x58], &[0xe8, 0, 0, 0, 0], &[0xc3]] {
            // Below the first two there is room for a push.
            if at == 0xffff_7fff_ffff_ffff || matches!(bytes[0], 0x58 | 0xc3) {
                assert_eq!(fault(&s, &ram, bytes), SS, "{at:x} {bytes:02x?}");
            }
        }
    }
    s.gpr[3] = 0xffff_8000_0000_0000;
    ok(&mut s, &mut Ram::default(), &[0x48, 0x8b, 0x03]);
}

#[test]
fn only_fs_and_gs_have_a_base_in_64_bit_mode() {
    let mut ram = Ram::default();
    ram.poke(0x9010, &[0xaa]);
    ram.poke(0x10, &[0xbb]);
    let mut s = long();
    for segment in &mut s.seg {
        segment.base = 0x9000;
    }
    s.gpr[3] = 0x10;
    // mov al, [rbx], then with GS
    ok(&mut s, &mut ram, &[0x8a, 0x03]);
    assert_eq!(s.gpr[0], 0xbb);
    ok(&mut s, &mut ram, &[0x65, 0x8a, 0x03]);
    assert_eq!(s.gpr[0], 0xaa);
    // A 32-bit address is cut before the base is added.
    s.gpr[3] = 0x1_0000_0010;
    ok(&mut s, &mut ram, &[0x65, 0x67, 0x8a, 0x03]);
    assert_eq!(s.gpr[0], 0xaa);
    // lea has no segment.
    ok(&mut s, &mut ram, &[0x65, 0x48, 0x8d, 0x03]);
    assert_eq!(s.gpr[0], 0x1_0000_0010);
}

#[test]
fn limits_and_types_outside_64_bit_mode() {
    let ram = Ram::default();
    let mut s = state(Mode::Bits32);
    let read: &[u8] = &[0x8b, 0x03];
    let write: &[u8] = &[0x89, 0x03];
    s.gpr[3] = 0xffd;
    s.seg[seg::DS].limit = 0x1000;
    ok(&mut s.clone(), &mut Ram::default(), read);
    s.gpr[3] = 0xffe;
    assert_eq!(fault(&s, &ram, read), GP);
    // Grows down: only above the limit, and up to 4 GiB with B, 64 KiB without.
    s.seg[seg::DS].attrs = 0xc097;
    assert_eq!(fault(&s, &ram, read), GP);
    s.gpr[3] = 0x1000;
    assert_eq!(fault(&s, &ram, read), GP);
    s.gpr[3] = 0x1001;
    ok(&mut s.clone(), &mut Ram::default(), read);
    s.gpr[3] = 0x1_0000;
    ok(&mut s.clone(), &mut Ram::default(), read);
    s.seg[seg::DS].attrs = 0x97;
    assert_eq!(fault(&s, &ram, read), GP);
    // Read-only data, not present, code that may be read, code that may not.
    s.seg[seg::DS].limit = u32::MAX;
    for (attrs, reads) in [(0xc091, true), (0xc013, false), (0xc09b, true), (0xc099, false)] {
        s.seg[seg::DS].attrs = attrs;
        assert_eq!(fault(&s, &ram, write), GP, "{attrs:x}");
        if reads {
            ok(&mut s.clone(), &mut Ram::default(), read);
        } else {
            assert_eq!(fault(&s, &ram, read), GP, "{attrs:x}");
        }
    }
    // The stack's own limit: push at 3 puts a byte below 0.
    s.gpr[4] = 3;
    assert_eq!(fault(&s, &ram, &[0x50]), SS);
    // A branch past CS's limit.
    s.seg[seg::CS].limit = 0x1fff;
    ok_to(&s, &[0xe9, 0xfa, 0x0f, 0, 0], 0x1fff);
    assert_eq!(fault(&s, &ram, &[0xe9, 0xfb, 0x0f, 0, 0]), GP);
    // Not taken, it goes nowhere.
    ok_to(&s, &[0x0f, 0x84, 0xfb, 0x0f, 0, 0], CODE + 6);
}

fn ok_to(s: &CpuState, bytes: &[u8], rip: u64) {
    let mut s = s.clone();
    assert_eq!(run(&mut s, &mut Ram::default(), bytes), Ok(Step::Next));
    assert_eq!(s.rip, rip);
}

#[test]
fn addresses_wrap_at_4_gib() {
    let mut s = state(Mode::Bits32);
    let mut ram = Ram::default();
    s.seg[seg::DS].base = 0xffff_f000;
    s.gpr[3] = 0xffe;
    s.gpr[0] = 0x4433_2211;
    // mov [ebx], eax; mov ecx, [ebx]; lock add [ebx], eax
    ok(&mut s, &mut ram, &[0x89, 0x03]);
    assert_eq!((ram.peek(0xffff_fffe, 2), ram.peek(0, 2), ram.peek(0x1_0000_0000, 2)), (0x2211, 0x4433, 0));
    ok(&mut s, &mut ram, &[0x8b, 0x0b]);
    assert_eq!(s.gpr[1], 0x4433_2211);
    ok(&mut s, &mut ram, &[0x01, 0x03]);
    assert_eq!((ram.peek(0xffff_fffe, 2), ram.peek(0, 2)), (0x4422, 0x8866));
    for at in [0xffff_ffff, 1] {
        let mut ram = ram.clone();
        ram.no_write.insert(at);
        assert_eq!(fault(&s, &ram, &[0x89, 0x03]).address, Some(at));
        assert_eq!(fault(&s, &ram, &[0x01, 0x03]).address, Some(at));
    }
}

#[test]
fn a_16_bit_stack_moves_sp_alone() {
    let mut s = state(Mode::Bits16);
    let mut ram = Ram::default();
    s.seg[seg::SS].base = 0x2_0000;
    s.gpr[4] = 0xabcd_0002;
    s.gpr[0] = 0x1234;
    ok(&mut s, &mut ram, &[0x50]);
    ok(&mut s, &mut ram, &[0x50]);
    assert_eq!(s.gpr[4], 0xabcd_fffe);
    assert_eq!((ram.peek(0x2_0000, 2), ram.peek(0x2_fffe, 2)), (0x1234, 0x1234));
    // pop ebx takes 4 bytes, across the end of the segment.
    assert_eq!(fault(&s, &ram, &[0x66, 0x5b]), SS);
    ok(&mut s, &mut ram, &[0x5b]);
    assert_eq!((s.gpr[3], s.gpr[4]), (0x1234, 0xabcd_0000));
}

#[test]
fn the_stack_pointer_as_an_operand() {
    let mut s = long();
    let mut ram = Ram::default();
    // push rsp stores the old one.
    ok(&mut s, &mut ram, &[0x54]);
    assert_eq!((ram.peek(STACK - 8, 8), s.gpr[4]), (STACK, STACK - 8));
    // pop rsp ends as what was popped.
    ok(&mut s, &mut ram, &[0x5c]);
    assert_eq!(s.gpr[4], STACK);
    // push [rsp + 8] reads by the old one; pop [rsp + 8] writes by the new one.
    ram.poke(STACK, &[1]);
    ram.poke(STACK + 8, &[2]);
    ok(&mut s, &mut ram, &[0xff, 0x74, 0x24, 0x08]);
    assert_eq!(ram.peek(STACK - 8, 8), 2);
    ok(&mut s, &mut ram, &[0x8f, 0x44, 0x24, 0x08]);
    assert_eq!((ram.peek(STACK + 8, 8), s.gpr[4]), (2, STACK));
    // pop sp keeps the rest of the moved RSP.
    ram.poke(STACK, &[0x34, 0x12]);
    ok(&mut s, &mut ram, &[0x66, 0x5c]);
    assert_eq!(s.gpr[4], 0x1234);
}

#[test]
fn pushes_by_size() {
    let mut s = long();
    let mut ram = Ram { fill: 0xee, ..Ram::default() };
    // push -1 (imm8), pushw -2, push 0x80000000 sign-extended
    ok(&mut s, &mut ram, &[0x6a, 0xff]);
    assert_eq!((s.gpr[4], ram.peek(STACK - 8, 8)), (STACK - 8, u64::MAX));
    ok(&mut s, &mut ram, &[0x66, 0x6a, 0xfe]);
    assert_eq!((s.gpr[4], ram.peek(STACK - 10, 2)), (STACK - 10, 0xfffe));
    ok(&mut s, &mut ram, &[0x68, 0, 0, 0, 0x80]);
    assert_eq!((s.gpr[4], ram.peek(STACK - 18, 8)), (STACK - 18, 0xffff_ffff_8000_0000));
    // push fs
    ok(&mut s, &mut ram, &[0x0f, 0xa0]);
    assert_eq!((s.gpr[4], ram.peek(STACK - 26, 8)), (STACK - 26, 0x10));
    // In 32-bit code a selector's push leaves the upper half of its slot.
    let mut s = state(Mode::Bits32);
    ok(&mut s, &mut ram, &[0x1e]);
    assert_eq!((s.gpr[4], ram.peek(STACK - 4, 4)), (STACK - 4, 0xffff_0010));
}

#[test]
fn all_registers_at_once() {
    let mut s = state(Mode::Bits32);
    s.gpr[..8].copy_from_slice(&[1, 2, 3, 4, STACK, 6, 7, 8]);
    let before = s.clone();
    let mut ram = Ram::default();
    ok(&mut s, &mut ram, &[0x60]);
    let image: Vec<u64> = (0..8).map(|i| ram.peek(STACK - 32 + 4 * i, 4)).collect();
    assert_eq!((image, s.gpr[4]), (vec![8, 7, 6, STACK, 4, 3, 2, 1], STACK - 32));
    // POPA skips the stack pointer's image.
    ram.poke(STACK - 32 + 12, &[0x99, 0x99]);
    s.gpr[..4].fill(0);
    s.gpr[5..8].fill(0);
    ok(&mut s, &mut ram, &[0x61]);
    assert_eq!(s.gpr, before.gpr);
}

#[test]
fn frames() {
    let mut s = long();
    let mut ram = Ram::default();
    s.gpr[5] = 0x9000;
    ram.poke(0x9000 - 8, &[0x11]);
    ram.poke(0x9000 - 16, &[0x22]);
    let before = s.clone();
    // enter 0x20, 3
    ok(&mut s, &mut ram, &[0xc8, 0x20, 0, 3]);
    let frame = STACK - 8;
    assert_eq!((s.gpr[5], s.gpr[4]), (frame, frame - 24 - 0x20));
    let pushed: Vec<u64> = (0..4).map(|i| ram.peek(frame - 8 * i, 8)).collect();
    assert_eq!(pushed, [0x9000, 0x11, 0x22, frame]);
    ok(&mut s, &mut ram, &[0xc9]);
    assert_eq!(s.gpr, before.gpr);
    // The new stack pointer has to be writable, though nothing is written there.
    s.rip = CODE;
    let mut ram = Ram::default();
    ram.no_write.insert(frame - 0x1000);
    assert_eq!(fault(&s, &ram, &[0xc8, 0, 0x10, 0]).address, Some(frame - 0x1000));
}

#[test]
fn flags_on_the_stack() {
    let mut s = long();
    let mut ram = Ram::default();
    s.rflags = rflags::ONE | rflags::CF | rflags::IF | rflags::RF | rflags::IOPL;
    ok(&mut s, &mut ram, &[0x9c]);
    assert_eq!(ram.peek(STACK - 8, 8), rflags::ONE | rflags::CF | rflags::IF | rflags::IOPL);
    assert_eq!(s.rflags & rflags::RF, 0, "every instruction ends RF");
    // At CPL 3 with IOPL 0 neither IF nor IOPL can change.
    let mut s = user(long());
    s.rflags = rflags::ONE | rflags::IF;
    ram.poke(STACK, &u64::MAX.to_le_bytes());
    ok(&mut s, &mut ram, &[0x9d]);
    let kept = rflags::RF | rflags::VM | rflags::VIF | rflags::VIP | rflags::IOPL;
    assert_eq!(s.rflags, rflags::DEFINED & !kept | rflags::ONE);
    // popfw leaves the upper half.
    s.rflags = rflags::ONE | rflags::AC;
    ram.poke(s.gpr[4], &[0, 0]);
    ok(&mut s, &mut ram, &[0x66, 0x9d]);
    assert_eq!(s.rflags, rflags::ONE | rflags::AC);
}

#[test]
fn the_hold_on_interrupts_lasts_one_instruction() {
    let mut s = long();
    s.blocked.after_sti = true;
    s.blocked.after_mov_ss = true;
    s.blocked.nmi = true;
    ok(&mut s, &mut Ram::default(), &[0x90]);
    assert!(!s.blocked.after_sti && !s.blocked.after_mov_ss && s.blocked.nmi);
}

#[test]
fn running_off_the_end_of_code() {
    // EIP goes on past 64 KiB in 16-bit code; a branch comes back.
    let mut s = state(Mode::Bits16);
    s.rip = 0xffff;
    assert_eq!(run(&mut s, &mut Ram::default(), &[0x90]), Ok(Step::Next));
    assert_eq!(s.rip, 0x1_0000);
    s.rip = 0xfffe;
    assert_eq!(run(&mut s, &mut Ram::default(), &[0xeb, 4]), Ok(Step::Next));
    assert_eq!(s.rip, 4);
    let mut s = state(Mode::Bits32);
    s.rip = 0xffff_ffff;
    assert_eq!(run(&mut s, &mut Ram::default(), &[0x90]), Ok(Step::Next));
    assert_eq!(s.rip, 0);
}

#[test]
fn pusha_by_the_edge_of_a_real_mode_stack() {
    let real = state(Mode::Bits16);
    let mut virtual_8086 = user(state(Mode::Bits16));
    virtual_8086.cr0 |= cr0::PE;
    virtual_8086.rflags |= rflags::VM;
    for mut s in [real, virtual_8086] {
        for bytes in [&[0x60][..], &[0x66, 0x60]] {
            // The upper half of ESP doesn't count: the stack is 16 bits wide.
            for sp in 0..=16 {
                s.gpr[4] = 0x7_0000 | sp;
                match sp {
                    7 | 9 | 11 | 13 | 15 => assert_eq!(fault(&s, &Ram::default(), bytes), GP, "{bytes:02x?} {sp}"),
                    1 | 3 | 5 => assert_eq!(fault(&s, &Ram::default(), bytes), SS, "{bytes:02x?} {sp}"),
                    0 | 4 | 8 | 12 | 16 => ok(&mut s.clone(), &mut Ram::default(), bytes),
                    // Words fit; doublewords cross the end.
                    _ if bytes.len() == 1 => ok(&mut s.clone(), &mut Ram::default(), bytes),
                    _ => assert_eq!(fault(&s, &Ram::default(), bytes), SS, "{bytes:02x?} {sp}"),
                }
            }
        }
    }
    // Protected mode has only the limit.
    let mut s = state(Mode::Bits32);
    s.seg[seg::SS] = Segment { attrs: 0x93, limit: 0xffff, ..s.seg[seg::SS] };
    s.gpr[4] = 7;
    assert_eq!(fault(&s, &Ram::default(), &[0x66, 0x60]), SS);
}
