//! Exclusives, ordered accesses and the LSE atomics.

use super::{Machine, run};

#[test]
fn exclusives_succeed_once_and_fail_after_a_change() {
    let m = run(&[
        0xd2920001, // mov x1, #0x9000 ; =36864
        0xd28000a2, // mov x2, #0x5 ; =5
        0xf9000022, // str x2, [x1]
        0xc85ffc23, // ldaxr x3, [x1]
        0x91000463, // add x3, x3, #0x1
        0xc804fc23, // stlxr w4, x3, [x1]
        0xc8057c22, // stxr w5, x2, [x1]
        0xc85f7c26, // ldxr x6, [x1]
        0xf9000022, // str x2, [x1]
        0xc8077c23, // stxr w7, x3, [x1]
        0xc85f7c28, // ldxr x8, [x1]
        0xd5033f5f, // clrex
        0xc8097c23, // stxr w9, x3, [x1]
        0xc87f2c2a, // ldxp x10, x11, [x1]
        0xc82c0823, // stxp w12, x3, x2, [x1]
        0x887fb82d, // ldaxp w13, w14, [x1]
        0x085f7c2f, // ldxrb w15, [x1]
        0x48107c22, // stxrh w16, w2, [x1]
        0xf9400431, // ldr x17, [x1, #0x8]
        0xd4000002, // hvc #0
    ]);
    let x = m.cpu.x;
    assert_eq!((x[3], x[4], x[5]), (6, 0, 1));
    assert_eq!((x[6], x[7], x[9]), (6, 1, 1));
    assert_eq!((x[10], x[11], x[12]), (5, 0, 0));
    assert_eq!((x[13], x[14], x[15], x[16], x[17]), (6, 0, 6, 1, 5));
}

#[test]
fn ordered_and_compare_and_swap() {
    let m = run(&[
        0xd2920001, // mov x1, #0x9000 ; =36864
        0xd28000e2, // mov x2, #0x7 ; =7
        0xc89ffc22, // stlr x2, [x1]
        0xc8dffc23, // ldar x3, [x1]
        0xb8bfc024, // ldapr w4, [x1]
        0xd2800025, // mov x5, #0x1 ; =1
        0xd2800126, // mov x6, #0x9 ; =9
        0xc8a57c26, // cas x5, x6, [x1]
        0xd28000e7, // mov x7, #0x7 ; =7
        0xc8e7fc26, // casal x7, x6, [x1]
        0x08dffc28, // ldarb w8, [x1]
        0xd280012a, // mov x10, #0x9 ; =9
        0xd280000b, // mov x11, #0x0 ; =0
        0xd280004c, // mov x12, #0x2 ; =2
        0xd280006d, // mov x13, #0x3 ; =3
        0x482a7c2c, // casp x10, x11, x12, x13, [x1]
        0xa9403c2e, // ldp x14, x15, [x1]
        0xd4000002, // hvc #0
    ]);
    let x = m.cpu.x;
    assert_eq!((x[3], x[4], x[5], x[7], x[8]), (7, 7, 7, 7, 9));
    assert_eq!((x[10], x[11], x[14], x[15]), (9, 0, 2, 3));
}

#[test]
fn read_modify_write_returns_the_old_value() {
    let m = run(&[
        0xd2920001, // mov x1, #0x9000 ; =36864
        0x52801002, // mov w2, #0x80 ; =128
        0x39000022, // strb w2, [x1]
        0x52800023, // mov w3, #0x1 ; =1
        0x38230024, // ldaddb w3, w4, [x1]
        0x38234025, // ldsmaxb w3, w5, [x1]
        0x38e25026, // ldsminalb w2, w6, [x1]
        0x38236027, // ldumaxb w3, w7, [x1]
        0x38237028, // lduminb w3, w8, [x1]
        0x38223029, // ldsetb w2, w9, [x1]
        0x3823102a, // ldclrb w3, w10, [x1]
        0x3822202b, // ldeorb w2, w11, [x1]
        0x3822802c, // swpb w2, w12, [x1]
        0xf823003f, // stadd x3, [x1]
        0xf940002d, // ldr x13, [x1]
        0xd4000002, // hvc #0
    ]);
    let x = m.cpu.x;
    assert_eq!(&x[4..13], &[0x80, 0x81, 1, 0x80, 0x80, 1, 0x81, 0x80, 0]);
    assert_eq!(x[13], 0x81);
}

#[test]
fn an_atomic_needs_alignment() {
    let code: &[u32] = &[
        0xd2920081, // mov x1, #0x9004 ; =36868
        0xf8220023, // ldadd x2, x3, [x1]
        0xd4000002, // hvc #0
    ];
    let mut m = Machine::new(code);
    m.go();
    // WnR is set: the access is a write too.
    assert_eq!(m.syndrome(), Some((0x25, 0x21)));
    assert_eq!(m.cpu.sys.esr & (1 << 6), 1 << 6);
}
