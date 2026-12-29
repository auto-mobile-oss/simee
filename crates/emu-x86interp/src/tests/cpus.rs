//! Where the manual leaves a choice or says something else: what a Xeon 6973P-C, an EPYC 7763, 9V74 and 9V45
//! all did with these cases (crates/emu-x86diff, `x86-diff run --with interpreter --groups integer`).

use super::*;

const GP: Exception = Exception::protection(0);
const SS: Exception = Exception::stack(0);

/// CPL 3, with alignment checked.
fn strict(mode: Mode) -> CpuState {
    let mut s = user(state(mode));
    s.cr0 |= cr0::AM;
    s.rflags |= rflags::AC;
    s
}

#[test]
fn alignment_is_checked_before_paging_and_after_the_segment() {
    let mut missing = Ram::default();
    missing.no_read.extend(1..16);
    missing.no_write.extend(1..16);
    let mut s = strict(Mode::Bits32);
    s.gpr[3] = 1;
    // mov eax, [ebx]; mov [ebx], eax; adc dword [ebx], -12; rcr dword [ebx], 1; push from ESP 5
    for bytes in [&[0x8b, 0x03][..], &[0x89, 0x03], &[0x81, 0x13, 0xf4, 0xff, 0xff, 0xff], &[0xd1, 0x1b]] {
        assert_eq!(fault(&s, &missing, bytes), Exception::alignment(), "{bytes:02x?}");
    }
    s.gpr[4] = 5;
    assert_eq!(fault(&s, &missing, &[0x50]), Exception::alignment());
    let mut s = strict(Mode::Bits64);
    s.gpr[3] = 0x8000_0000_0001;
    assert_eq!(fault(&s, &missing, &[0x8b, 0x03]), GP);
}

#[test]
fn an_access_across_the_top_of_memory_faults_at_its_first_page() {
    let mut ram = Ram::default();
    ram.no_write.extend([u64::MAX - 6, u64::MAX, 0]);
    let mut s = long();
    // mov [-1], eax; stosd at -1; push rax with RSP 1
    s.gpr[7] = u64::MAX;
    s.gpr[4] = 1;
    assert_eq!(fault(&s, &ram, &[0xa3, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff]).address, Some(u64::MAX));
    assert_eq!(fault(&s, &ram, &[0xab]).address, Some(u64::MAX));
    assert_eq!(fault(&s, &ram, &[0x50]).address, Some(u64::MAX - 6));
    // With the first page there, the second one's.
    ram.no_write = [0].into();
    assert_eq!(fault(&s, &ram, &[0xab]).address, Some(0));
}

#[test]
fn a_cmpxchg_that_fails_keeps_all_of_the_register() {
    let mut s = long();
    s.gpr[2] = 0xbc_0000_0011;
    // cmpxchg edx, esp
    ok(&mut s, &mut Ram::default(), &[0x0f, 0xb1, 0xe2]);
    assert_eq!((s.gpr[0], s.gpr[2]), (0x11, 0xbc_0000_0011));
    // It matches now: all 64 bits are written.
    ok(&mut s, &mut Ram::default(), &[0x0f, 0xb1, 0xe2]);
    assert_eq!(s.gpr[2], s.gpr[4] & 0xffff_ffff);
}

#[test]
fn a_call_finds_what_the_stack_has_against_it_before_its_target() {
    // 16-bit code, SP 1: call eax past CS's limit has no room for EIP.
    let mut s = state(Mode::Bits16);
    s.gpr[0] = 0x1_0000;
    s.gpr[4] = 1;
    s.seg[seg::SS].limit = 0xffff;
    s.seg[seg::CS].limit = 0xffff;
    assert_eq!(fault(&s, &Ram::default(), &[0x66, 0xff, 0xd0]), SS);
    s.gpr[4] = 0x100;
    assert_eq!(fault(&s, &Ram::default(), &[0x66, 0xff, 0xd0]), GP);
    // call rax to where no code can be, on a stack that isn't there.
    let mut s = long();
    s.gpr[0] = 0x8000_0000_0000;
    let mut ram = Ram::default();
    assert_eq!(fault(&s, &ram, &[0xff, 0xd0]), GP);
    ram.no_write.insert(s.gpr[4] - 8);
    assert_eq!(fault(&s, &ram, &[0xff, 0xd0]).address, Some(s.gpr[4] - 8));
}

#[test]
fn cmpxchg16b_checks_alignment_before_the_address() {
    let mut s = long();
    // cmpxchg16b [rbp]: #GP for the alignment, #SS for an aligned address that isn't canonical.
    s.gpr[5] = 0x8000_0000_0008;
    assert_eq!(fault(&s, &Ram::default(), &[0x48, 0x0f, 0xc7, 0x4d, 0]), GP);
    s.gpr[5] = 0x8000_0000_0000;
    assert_eq!(fault(&s, &Ram::default(), &[0x48, 0x0f, 0xc7, 0x4d, 0]), SS);
}
