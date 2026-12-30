//! The trap of `CPACR_EL1`, `FPCR` and `FPSR`, and vector loads and stores. What the arithmetic
//! and the vector instructions compute is compared with a real CPU by `emu-a64diff`.

use emu_a64cpu::{id, reg};

use super::{Machine, run};
use crate::Step;

/// A machine whose floating point is on.
fn enabled(program: &[u32]) -> Machine {
    let mut m = Machine::new(program);
    m.cpu.sys.cpacr = 3 << 20;
    m
}

#[test]
fn cpacr_traps_everything_that_uses_the_registers() {
    for word in [
        0x1e622820, // fadd d0, d1, d2
        0x3dc00020, // ldr q0, [x1]
        0x4f00e420, // movi.16b v0, #0x1
        0xd53b4401, // mrs x1, FPCR
        0xd51b4421, // msr FPSR, x1
    ] {
        // FPEN 0 and 2 trap EL1 and EL0, 1 only EL0.
        for (fpen, el0, trapped) in [(0, false, true), (2, false, true), (1, false, false), (1, true, true), (3, true, false)] {
            let mut m = Machine::new(&[word]);
            m.cpu.sys.cpacr = fpen << 20;
            m.cpu.x[1] = 0x9000;
            if el0 {
                m.el0();
            }
            let before = m.cpu.clone();
            let step = m.step();
            if trapped {
                // Class 0x07, from AArch64: CV set, COND 0b1110.
                assert!(matches!(step, Step::Exception(e) if e.syndrome == 0x1fe0_0000), "{word:08x} {fpen}: {step:?}");
                assert_eq!(m.cpu.fp, before.fp);
                assert_eq!(m.cpu.sys.elr, before.pc);
            } else {
                assert_eq!(step, Step::Next, "{word:08x} {fpen}");
            }
        }
    }
}

#[test]
fn fpcr_and_fpsr_keep_the_bits_there_are() {
    let mut m = enabled(&[
        0xd51b4421, // msr FPSR, x1
        0xd51b4401, // msr FPCR, x1
        0xd53b4422, // mrs x2, FPSR
        0xd53b4401, // mrs x1, FPCR
        0xd4000002, // hvc #0
    ]);
    m.cpu.x[1] = u64::MAX;
    m.go();
    // AHP, DN, FZ, RMode and FZ16; QC, IDC and the five other cumulative flags.
    assert_eq!(m.cpu.x[1], 0x07c8_0000);
    assert_eq!(m.cpu.x[2], 0x0800_009f);
}

#[test]
fn flags_accumulate_and_the_default_nan_and_rounding_follow_fpcr() {
    let mut m = enabled(&[
        0x1e221820, // fdiv s0, s1, s2
    ]);
    m.cpu.fp.v[1] = u128::from(1.0f32.to_bits());
    m.cpu.fp.v[2] = u128::from(3.0f32.to_bits());
    // Round toward minus infinity.
    m.cpu.fp.fpcr = 2 << 22;
    m.cpu.fp.fpsr = 1;
    m.cpu.fp.v[0] = u128::MAX;
    assert_eq!(m.step(), Step::Next);
    assert_eq!(m.cpu.fp.v[0], 0x3eaa_aaaa);
    assert_eq!(m.cpu.fp.fpsr, 1 | (1 << 4), "inexact, added to what was there");
}

#[test]
fn half_precision_and_saturation() {
    let mut m = enabled(&[
        0x1ee22820, // fadd h0, h1, h2
        0x4e220c20, // sqadd.16b v0, v1, v2
    ]);
    m.cpu.fp.v[1] = 0x3c00;
    m.cpu.fp.v[2] = 0x4000;
    assert_eq!(m.step(), Step::Next);
    assert_eq!(m.cpu.fp.v[0], 0x4200);
    m.cpu.fp.v[1] = 0x7f;
    m.cpu.fp.v[2] = 0x01;
    assert_eq!(m.step(), Step::Next);
    assert_eq!((m.cpu.fp.v[0], m.cpu.fp.fpsr), (0x7f, 1 << 27));
}

#[test]
fn structures_are_interleaved_and_a_fault_changes_no_register() {
    let program = [
        0x4c400820, // ld4.4s { v0, v1, v2, v3 }, [x1]
        0x4c9f7020, // st1.16b { v0 }, [x1], #16
        0x9c000043, // ldr q3, 0x3c, at 0x1010
    ];
    let mut m = enabled(&program);
    for i in 0..8 {
        m.ram.poke(0x9000 + 8 * i, (2 * i) | (2 * i + 1) << 32);
    }
    m.cpu.x[1] = 0x9000;
    assert_eq!(m.step(), Step::Next);
    let words = |w: [u128; 4]| w[0] | w[1] << 32 | w[2] << 64 | w[3] << 96;
    for r in 0..4 {
        assert_eq!(m.cpu.fp.v[r], words(core::array::from_fn(|e| (4 * e + r) as u128)));
    }
    assert_eq!(m.step(), Step::Next);
    assert_eq!(m.cpu.x[1], 0x9010);
    assert_eq!((m.ram.peek(0x9000), m.ram.peek(0x9008)), (4 << 32, 8 | 12 << 32));
    m.ram.poke(0x1010, 0x1122);
    assert_eq!(m.step(), Step::Next);
    assert_eq!(m.cpu.fp.v[3], 0x1122);

    // The last 32 of the 64 bytes are past the end of memory.
    let mut m = enabled(&program);
    m.cpu.x[1] = 0x10_0000 - 32;
    m.cpu.fp.v = [7; 32];
    assert!(matches!(m.step(), Step::Exception(e) if e.syndrome >> 26 == 0x25));
    assert_eq!(m.cpu.fp.v, [7; 32]);
}

#[test]
fn the_id_registers_offer_floating_point_and_advanced_simd() {
    let m = run(&[
        0xd5380404, // mrs x4, ID_AA64PFR0_EL1
        0xd5380605, // mrs x5, ID_AA64ISAR0_EL1
        0xd4000002, // hvc #0
    ]);
    assert_eq!((m.cpu.x[4], m.cpu.x[5]), (id::PFR0, id::ISAR0));
    assert_eq!((id::PFR0 >> 16) & 0xff, 0x11);
    assert_eq!(id::read(reg::ID_AA64PFR0_EL1), Some(id::PFR0));
}
