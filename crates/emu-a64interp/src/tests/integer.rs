//! Data processing: results and flags of each group.

use super::{Machine, run};

#[test]
fn add_subtract_and_their_flags() {
    let m = run(&[
        0x92800001, // mov x1, #-0x1 ; =-1
        0xb1000422, // adds x2, x1, #0x1
        0xd53b4203, // mrs x3, NZCV
        0xd2f00004, // mov x4, #-0x8000000000000000 ; =-9223372036854775808
        0xf1000485, // subs x5, x4, #0x1
        0xd53b4206, // mrs x6, NZCV
        0x2b010027, // adds w7, w1, w1
        0xd28000a8, // mov x8, #0x5 ; =5
        0xcb010909, // sub x9, x8, x1, lsl #2
        0x8b21850a, // add x10, x8, w1, sxtb #1
        0xeb08011f, // cmp x8, x8
        0x9a08010b, // adc x11, x8, x8
        0xfa08010c, // sbcs x12, x8, x8
        0xd4000002, // hvc #0
    ]);
    let x = m.cpu.x;
    assert_eq!((x[2], x[3]), (0, 0b0110 << 28));
    assert_eq!((x[5], x[6]), (0x7fff_ffff_ffff_ffff, 0b0011 << 28));
    assert_eq!((x[7], x[9], x[10], x[11], x[12]), (0xffff_fffe, 9, 3, 11, 0));
}

#[test]
fn logic_moves_and_bitfields() {
    let m = run(&[
        0xd2a24681, // mov x1, #0x12340000 ; =305397760
        0xf28acf01, // movk x1, #0x5678
        0x12800002, // mov w2, #-0x1 ; =-1
        0x92401c23, // and x3, x1, #0xff
        0xaac18024, // orr x4, x1, x1, ror #32
        0x4a020025, // eor w5, w1, w2
        0x8a230026, // bic x6, x1, x3
        0xd3483c27, // ubfx x7, x1, #8, #8
        0x93431828, // sbfx x8, x1, #3, #4
        0xd3585c29, // lsl x9, x1, #40
        0x13077c4a, // asr w10, w2, #7
        0x9280000b, // mov x11, #-0x1 ; =-1
        0xb3781c6b, // bfi x11, x3, #8, #8
        0x93c2402c, // extr x12, x1, x2, #0x10
        0x93403c2d, // sxth x13, w1
        0x53040c2e, // lsl w14, w1, #28
        0xaa2103ef, // mvn x15, x1
        0x72010030, // ands w16, w1, #0x80000000
        0xd4000002, // hvc #0
    ]);
    let x = m.cpu.x;
    assert_eq!((x[1], x[2], x[3]), (0x1234_5678, 0xffff_ffff, 0x78));
    assert_eq!((x[4], x[5], x[6]), (0x1234_5678_1234_5678, 0xedcb_a987, 0x1234_5600));
    assert_eq!((x[7], x[8], x[9]), (0x56, u64::MAX, 0x3456_7800_0000_0000));
    assert_eq!((x[10], x[11], x[12]), (0xffff_ffff, 0xffff_ffff_ffff_78ff, 0x5678_0000_0000_ffff));
    assert_eq!((x[13], x[14], x[15], x[16]), (0x5678, 0x8000_0000, !0x1234_5678, 0));
    assert_eq!(m.cpu.pstate.nzcv, 0b0100);
}

#[test]
fn conditional_select_and_compare() {
    let m = run(&[
        0xd2800061, // mov x1, #0x3 ; =3
        0xd2800122, // mov x2, #0x9 ; =9
        0xeb02003f, // cmp x1, x2
        0x9a82b023, // csel x3, x1, x2, lt
        0x9a82a424, // csinc x4, x1, x2, ge
        0xda820025, // csinv x5, x1, x2, eq
        0xda828426, // csneg x6, x1, x2, hi
        0xfa43b820, // ccmp x1, #0x3, #0x0, lt
        0xd53b4207, // mrs x7, NZCV
        0xba420029, // ccmn x1, x2, #0x9, eq
        0xfa421025, // ccmp x1, x2, #0x5, ne
        0xd53b4208, // mrs x8, NZCV
        0xd4000002, // hvc #0
    ]);
    let x = m.cpu.x;
    assert_eq!((x[3], x[4], x[5], x[6]), (3, 10, !9, 9u64.wrapping_neg()));
    assert_eq!(x[7], 0b0110 << 28);
    // CCMN of an equal compare is 12 (no flags), then 3 - 9.
    assert_eq!(x[8], 0b1000 << 28);
}

#[test]
fn multiply_divide_shift_and_bit_operations() {
    let m = run(&[
        0x928000c1, // mov x1, #-0x7 ; =-7
        0xd2800042, // mov x2, #0x2 ; =2
        0x9ac20c23, // sdiv x3, x1, x2
        0x9ac20824, // udiv x4, x1, x2
        0x9adf0c25, // sdiv x5, x1, xzr
        0xd2f00006, // mov x6, #-0x8000000000000000 ; =-9223372036854775808
        0x92800007, // mov x7, #-0x1 ; =-1
        0x9ac70cc8, // sdiv x8, x6, x7
        0x9b020849, // madd x9, x2, x2, x2
        0x1b02884a, // msub w10, w2, w2, w2
        0x9b22082b, // smaddl x11, w1, w2, x2
        0x9ba27c2c, // umull x12, w1, w2
        0x9b427c2d, // smulh x13, x1, x2
        0x9bc27c2e, // umulh x14, x1, x2
        0xd280082f, // mov x15, #0x41 ; =65
        0x9acf2050, // lsl x16, x2, x15
        0x1acf2c51, // ror w17, w2, w15
        0x9acf28d3, // asr x19, x6, x15
        0x5ac00054, // rbit w20, w2
        0xdac01055, // clz x21, x2
        0x5ac01436, // cls w22, w1
        0xdac00cd7, // rev x23, x6
        0x5ac00438, // rev16 w24, w1
        0xdac008d9, // rev32 x25, x6
        0x9b22fc3a, // smnegl x26, w1, w2
        0x9ba2885b, // umsubl x27, w2, w2, x2
        0xd4000002, // hvc #0
    ]);
    let x = m.cpu.x;
    assert_eq!((x[3], x[4], x[5]), (-3i64 as u64, (-7i64 as u64) / 2, 0));
    assert_eq!((x[8], x[9], x[10]), (1 << 63, 6, 0xffff_fffe));
    assert_eq!((x[11], x[12]), (-12i64 as u64, 0xffff_fff9 * 2));
    assert_eq!((x[13], x[14]), (u64::MAX, 1));
    assert_eq!((x[16], x[17], x[19]), (4, 1, 0xc000_0000_0000_0000));
    assert_eq!((x[20], x[21], x[22]), (0x4000_0000, 62, 28));
    assert_eq!((x[23], x[24], x[25]), (0x80, 0xffff_f9ff, 0x80_0000_0000));
    assert_eq!((x[26], x[27]), (14, -2i64 as u64));
}

#[test]
fn crc32_and_pc_relative() {
    let m: Machine = run(&[
        0x12800001, // mov w1, #-0x1 ; =-1
        0x52864622, // mov w2, #0x3231 ; =12849
        0x72a68662, // movk w2, #0x3433, lsl #16
        0x1ac24823, // crc32w w3, w1, w2
        0x1ac25024, // crc32cb w4, w1, w2
        0x10000005, // adr x5, 0x14 <ltmp0+0x14>
        0x90000006, // adrp x6, 0x0 <ltmp0>
        0xd4000002, // hvc #0
    ]);
    let x = m.cpu.x;
    // CRC-32 of "1234" is 0x9be3e0a3 with the inversion after it, CRC-32C of "1" 0x90f599e3.
    assert_eq!((x[3], x[4]), (u64::from(!0x9be3_e0a3u32), u64::from(!0x90f5_99e3u32)));
    assert_eq!((x[5], x[6]), (super::CODE + 20, super::CODE));
}
