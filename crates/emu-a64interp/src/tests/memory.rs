//! Loads and stores: every address form, pairs, sign extension, alignment and the stack check.

use emu_a64cpu::sctlr;

use super::{Machine, run};
use crate::Step;

#[test]
fn every_address_form() {
    let m = run(&[
        0xd2920001, // mov x1, #0x9000 ; =36864
        0x92800022, // mov x2, #-0x2 ; =-2
        0xf9000022, // str x2, [x1]
        0xb8008c22, // str w2, [x1, #0x8]!
        0x78004422, // strh w2, [x1], #0x4
        0x381ff022, // sturb w2, [x1, #-0x1]
        0xf85f4023, // ldur x3, [x1, #-0xc]
        0xf85fc024, // ldur x4, [x1, #-0x4]
        0x92800165, // mov x5, #-0xc ; =-12
        0xb8656826, // ldr w6, [x1, x5]
        0x3865c827, // ldrb w7, [x1, w5, sxtw]
        0x389f4028, // ldursb x8, [x1, #-0xc]
        0x78dfc029, // ldursh w9, [x1, #-0x4]
        0xb89f402a, // ldursw x10, [x1, #-0xc]
        0xd280002b, // mov x11, #0x1 ; =1
        0xd100302c, // sub x12, x1, #0xc
        0xf86b798c, // ldr x12, [x12, x11, lsl #3]
        0x580000ed, // ldr x13, 0x60 <ltmp0+0x60>
        0x980000ce, // ldrsw x14, 0x60 <ltmp0+0x60>
        0xb85f482f, // ldtr w15, [x1, #-0xc]
        0xf9800040, // prfm pldl1keep, [x2]
        0x995f4030, // ldapur w16, [x1, #-0xc]
        0xd4000002, // hvc #0
        0xd503201f, // nop
        0x80000001, // fmop4a za1.s, z0.s, z16.s
        0x11223344, // add w4, w26, #0x88c
    ]);
    let x = m.cpu.x;
    assert_eq!(x[1], 0x900c);
    assert_eq!((x[3], x[4]), (u64::MAX - 1, 0xfeff_fffe));
    assert_eq!((x[6], x[7], x[8], x[9]), (0xffff_fffe, 0xfe, u64::MAX - 1, 0xffff_fffe));
    assert_eq!((x[10], x[12]), (u64::MAX - 1, 0xfeff_fffe));
    assert_eq!((x[13], x[14]), (0x1122_3344_8000_0001, 0xffff_ffff_8000_0001));
    assert_eq!((x[15], x[16]), (0xffff_fffe, 0xffff_fffe));
}

#[test]
fn pairs_and_writeback() {
    let m = run(&[
        0xd2800021, // mov x1, #0x1 ; =1
        0x92800002, // mov x2, #-0x1 ; =-1
        0xa9be0be1, // stp x1, x2, [sp, #-0x20]!
        0x29020be1, // stp w1, w2, [sp, #0x10]
        0xa83f07e2, // stnp x2, x1, [sp, #-0x10]
        0xa94013e3, // ldp x3, x4, [sp]
        0x69421be5, // ldpsw x5, x6, [sp, #0x10]
        0x28c423e7, // ldp w7, w8, [sp], #0x20
        0xa87d2be9, // ldnp x9, x10, [sp, #-0x30]
        0xd4000002, // hvc #0
    ]);
    let x = m.cpu.x;
    assert_eq!((x[3], x[4], x[5], x[6]), (1, u64::MAX, 1, u64::MAX));
    assert_eq!((x[7], x[8], x[9], x[10]), (1, 0, u64::MAX, 1));
    assert_eq!(m.cpu.sp(), super::STACK);
}

#[test]
fn an_unaligned_access_is_right_unless_sctlr_or_the_memory_forbids_it() {
    let code: &[u32] = &[
        0xd5181001, // msr SCTLR_EL1, x1
        0xd2920002, // mov x2, #0x9000 ; =36864
        0xf8401043, // ldur x3, [x2, #0x1]
        0xd4000002, // hvc #0
    ];
    // Translation is off, so data is Device memory.
    let mut m = Machine::new(code);
    m.cpu.x[1] = sctlr::RESET;
    m.go();
    assert_eq!(m.syndrome(), Some((0x25, 0x21)));
    assert_eq!(m.cpu.sys.far, 0x9001);
}

#[test]
fn a_misaligned_stack_pointer_faults_when_checked() {
    let code: &[u32] = &[
        0xd2920101, // mov x1, #0x9008 ; =36872
        0x9100003f, // mov sp, x1
        0xf94003e2, // ldr x2, [sp]
        0xd4000002, // hvc #0
    ];
    let mut m = Machine::new(code);
    m.go();
    assert_eq!(m.last, Step::Hypercall(0));
    let mut m = Machine::new(code);
    m.cpu.sys.sctlr |= sctlr::SA;
    m.go();
    assert_eq!(m.syndrome(), Some((0x26, 0)));
}

#[test]
fn an_abort_leaves_the_registers() {
    let code: &[u32] = &[
        0xd2a00401, // mov x1, #0x200000 ; =2097152
        0xd28000a2, // mov x2, #0x5 ; =5
        0xf8408c22, // ldr x2, [x1, #0x8]!
        0xd4000002, // hvc #0
    ];
    let mut m = Machine::new(code);
    m.go();
    // Nothing answers: a synchronous external abort.
    assert_eq!(m.syndrome(), Some((0x25, 0x10)));
    assert_eq!((m.cpu.x[1], m.cpu.x[2], m.cpu.sys.far), (0x20_0000, 5, 0x20_0008));
}

#[test]
fn dc_zva_zeroes_a_block_of_normal_memory_only() {
    let code: &[u32] = &[
        0xd50b7421, // dc zva, x1
        0xd4000002, // hvc #0
    ];
    let mut m = Machine::new(code);
    m.cpu.x[1] = 0x9044;
    m.go();
    assert_eq!(m.syndrome(), Some((0x25, 0x21)));
    let m = run(&[
        0xd53b00e2, // mrs x2, DCZID_EL0
        0xd4000002, // hvc #0
    ]);
    assert_eq!(m.cpu.x[2], 4);
}
