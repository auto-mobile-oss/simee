//! Branches: taken and not, links and returns.

use super::run;

#[test]
fn loops_calls_and_returns() {
    let m = run(&[
        0xd2800140, // mov x0, #0xa ; =10
        0xd2800001, // mov x1, #0x0 ; =0
        0x8b000021, // add x1, x1, x0
        0xd1000400, // sub x0, x0, #0x1
        0xb5ffffc0, // cbnz x0, 0x8 <ltmp0+0x8>
        0x9400000a, // bl 0x3c <ltmp0+0x3c>
        0x10000123, // adr x3, 0x3c <ltmp0+0x3c>
        0xd63f0060, // blr x3
        0x36000061, // tbz w1, #0x0, 0x2c <ltmp0+0x2c>
        0xb7f80041, // tbnz x1, #0x3f, 0x2c <ltmp0+0x2c>
        0xb4000040, // cbz x0, 0x30 <ltmp0+0x30>
        0xd4200020, // brk #0x1
        0xf100dc3f, // cmp x1, #0x37
        0x54ffffc1, // b.ne 0x2c <ltmp0+0x2c>
        0x14000003, // b 0x44 <ltmp0+0x44>
        0x91000442, // add x2, x2, #0x1
        0xd65f03c0, // ret
        0x10000064, // adr x4, 0x50 <ltmp0+0x50>
        0xd61f0080, // br x4
        0xd4200040, // brk #0x2
        0xd40000e2, // hvc #0x7
    ]);
    assert_eq!((m.cpu.x[1], m.cpu.x[2]), (55, 2));
    assert_eq!(m.last, crate::Step::Hypercall(7));
}
