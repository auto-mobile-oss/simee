//! System instructions and registers, what EL0 may do, and what is handed outward.

use emu_a64cpu::{id, reg, sctlr};

use super::{Machine, run};
use crate::Step;

#[test]
fn what_a_kernel_reads_and_writes_at_entry() {
    let m = run(&[
        0xd5384241, // mrs x1, CurrentEL
        0xd5380002, // mrs x2, MIDR_EL1
        0xd53800a3, // mrs x3, MPIDR_EL1
        0xd5380404, // mrs x4, ID_AA64PFR0_EL1
        0xd5380605, // mrs x5, ID_AA64ISAR0_EL1
        0xd5380706, // mrs x6, ID_AA64MMFR0_EL1
        0xd53b0027, // mrs x7, CTR_EL0
        0xd2824688, // mov x8, #0x1234 ; =4660
        0xd518d088, // msr TPIDR_EL1, x8
        0xd538d089, // mrs x9, TPIDR_EL1
        0xd5184108, // msr SP_EL0, x8
        0xd50040bf, // msr SPSel, #0x0
        0x910003ea, // mov x10, sp
        0xd50041bf, // msr SPSel, #0x1
        0xd50343ff, // msr DAIFClr, #0x3
        0xd53b422b, // mrs x11, DAIF
        0xd500419f, // msr PAN, #0x1
        0xd538426c, // mrs x12, PAN
        0xd510025f, // msr MDSCR_EL1, xzr
        0xd510109f, // msr OSLAR_EL1, xzr
        0xd530118d, // mrs x13, OSLSR_EL1
        0xd51001a8, // msr DBGBCR1_EL1, x8
        0xd53001ae, // mrs x14, DBGBCR1_EL1
        0xd518c008, // msr VBAR_EL1, x8
        0xd538c00f, // mrs x15, VBAR_EL1
        0xd5033bbf, // dmb ish
        0xd5033f9f, // dsb sy
        0xd5033fdf, // isb
        0xd50330ff, // sb
        0xd503201f, // nop
        0xd503203f, // yield
        0xd50320bf, // sevl
        0xd503229f, // csdb
        0xd503245f, // bti c
        0xd503233f, // paciasp
        0xd50323bf, // autiasp
        0xd518cca8, // msr ICC_SRE_EL1, x8
        0xd538ccb0, // mrs x16, ICC_SRE_EL1
        0xd4000002, // hvc #0
    ]);
    let x = m.cpu.x;
    assert_eq!((x[1], x[2], x[3]), (4, id::MIDR, 1 << 31));
    assert_eq!((x[4], x[5], x[6], x[7]), (id::PFR0, id::ISAR0, id::MMFR0, id::CTR));
    assert_eq!((x[9], x[10], x[11], x[12]), (0x1234, 0x1234, 0x300, 1 << 22));
    assert_eq!((x[13], x[14], x[15], x[16]), (8, 0x1234, 0x1000, 0x1234));
    assert_eq!(m.ram.registers.get(&reg::number(3, 0, 12, 12, 5)), Some(&0x1234));
}

#[test]
fn a_register_nobody_has_is_undefined() {
    for code in [
        &[
            0xd53cd041, // mrs x1, TPIDR_EL2
        ],
        &[
            0xd53b9c01, // mrs x1, PMCR_EL0
        ],
        &[
            0xd5180401, // msr S3_0_C0_C4_0, x1
        ],
        &[
            0xdac123e0, // paciza x0
        ],
        &[
            0xd500401f, // cfinv
        ],
        &[
            0xd69f03e0, // eret
        ],
    ] {
        let mut m = Machine::new(code);
        // ERET is fine at EL1: run it at EL0.
        m.el0();
        m.go();
        assert_eq!(m.syndrome().map(|s| s.0), Some(0), "{code:x?}");
    }
}

#[test]
fn firmware_calls_and_waits_are_handed_out() {
    let mut m = Machine::new(&[
        0xd4000002, // hvc #0
        0xd4000043, // smc #0x2
        0xd503205f, // wfe
        0xd503207f, // wfi
    ]);
    for step in [Step::Hypercall(0), Step::SecureCall(2), Step::WaitForEvent, Step::WaitForInterrupt] {
        assert_eq!(m.step(), step);
    }
}

#[test]
fn el0_is_trapped_unless_let_in() {
    for (code, class) in [
        (
            &[
                0xd503207f, // wfi
            ],
            0x01,
        ),
        (
            &[
                0xd53b0021, // mrs x1, CTR_EL0
            ],
            0x18,
        ),
        (
            &[
                0xd50342df, // msr DAIFSet, #0x2
            ],
            0x18,
        ),
        (
            &[
                0xd50b7421, // dc zva, x1
            ],
            0x18,
        ),
        (
            &[
                0xd50b7521, // ic ivau, x1
            ],
            0x18,
        ),
        (
            &[
                0xd53be041, // mrs x1, CNTVCT_EL0
            ],
            0x18,
        ),
        (
            &[
                0xd4000002, // hvc #0
            ],
            0,
        ),
        (
            &[
                0xd5381001, // mrs x1, SCTLR_EL1
            ],
            0,
        ),
        (
            &[
                0xd5380601, // mrs x1, ID_AA64ISAR0_EL1
            ],
            0,
        ),
        (
            &[
                0xd508871f, // tlbi vmalle1
            ],
            0,
        ),
    ] {
        let mut m = Machine::new(code);
        m.el0();
        m.go();
        assert_eq!(m.syndrome().map(|s| s.0), Some(class), "{code:x?}");
    }
    let mut m = Machine::new(&[
        0xd53b0021, // mrs x1, CTR_EL0
        0xd53be042, // mrs x2, CNTVCT_EL0
        0xd51bd041, // msr TPIDR_EL0, x1
        0xd53bd063, // mrs x3, TPIDRRO_EL0
        0xd50b7524, // ic ivau, x4
        0xd4000001, // svc #0
    ]);
    m.el0();
    m.cpu.sys.sctlr |= sctlr::UCT | sctlr::UCI;
    m.cpu.sys.cntkctl = 2;
    m.ram.registers.insert(reg::CNTVCT_EL0, 99);
    m.go();
    assert_eq!(m.syndrome(), Some((0x15, 0)));
    assert_eq!((m.cpu.x[1], m.cpu.x[2]), (id::CTR, 99));
    assert_eq!(m.ram.code, [Some(0)]);
}

#[test]
fn floating_point_is_reported_and_changes_nothing() {
    for code in [
        &[
            0x1e622820, // fadd d0, d1, d2
        ],
        &[
            0x3dc00020, // ldr q0, [x1]
        ],
        &[
            0x4f00e420, // movi.16b v0, #0x1
        ],
        &[
            0xd53b4401, // mrs x1, FPCR
        ],
        &[
            0xd51b4421, // msr FPSR, x1
        ],
    ] {
        let mut m = Machine::new(code);
        let before = m.cpu.clone();
        assert_eq!(m.step(), Step::Unimplemented(code[0]));
        assert_eq!(m.cpu, before);
    }
}
