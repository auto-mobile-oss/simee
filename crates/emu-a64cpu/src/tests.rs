//! Unit tests: entry and return, syndromes, and the ID registers.

use crate::{CpuState, Exception, Vector, id, reg, sctlr};

fn at_el0() -> CpuState {
    let mut s = CpuState::new(0);
    s.sys.vbar = 0x8000;
    s.pstate.el = 0;
    s.pstate.sp_sel = false;
    s.pstate.daif = 0;
    s.pstate.nzcv = 0b0110;
    s.sp_el0 = 0x1000;
    s.sp_el1 = 0x2000;
    s.pc = 0x4000;
    s
}

#[test]
fn a_supervisor_call_returns_past_itself() {
    let mut s = at_el0();
    s.take(Exception::supervisor_call(7));
    assert_eq!((s.pc, s.pstate.el, s.sp(), s.pstate.daif), (0x8400, 1, 0x2000, 0xf));
    assert_eq!((s.sys.elr, s.sys.esr), (0x4004, 0x5600_0007));
    assert!(!s.pstate.pan, "SPAN is set out of reset");
    s.exception_return();
    assert_eq!((s.pc, s.pstate.el, s.sp(), s.pstate.daif, s.pstate.nzcv), (0x4004, 0, 0x1000, 0, 0b0110));
}

#[test]
fn entry_offsets_follow_where_it_came_from() {
    for (el, sp_sel, offset) in [(0, false, 0x400), (1, false, 0), (1, true, 0x200)] {
        for (vector, extra) in [(Vector::Irq, 0x80), (Vector::Fiq, 0x100)] {
            let mut s = at_el0();
            (s.pstate.el, s.pstate.sp_sel) = (el, sp_sel);
            assert!(s.interrupt(vector));
            assert_eq!(s.pc, 0x8000 + offset + extra);
            assert_eq!(s.sys.elr, 0x4000);
            assert!(!s.interrupt(vector), "masked in the handler");
        }
    }
}

#[test]
fn pan_is_set_on_entry_without_span() {
    let mut s = at_el0();
    s.sys.sctlr &= !sctlr::SPAN;
    s.take(Exception::undefined().at(0x123));
    assert!(s.pstate.pan);
    assert_eq!(s.sys.far, 0x123);
}

#[test]
fn a_return_to_el2_is_illegal() {
    let mut s = CpuState::new(0);
    s.sys.spsr = 0b01001;
    s.sys.elr = 0x40;
    s.exception_return();
    assert!(s.pstate.il);
    assert_eq!((s.pstate.el, s.pc), (1, 0x40));
}

#[test]
fn a_return_ignores_a_tag_when_asked() {
    let mut s = at_el0();
    s.sys.tcr = emu_a64walk::TCR_TBI0;
    s.branch_to(0xab00_0000_0000_1000);
    assert_eq!(s.pc, 0x1000);
    s.branch_to(0x00ff_0000_0000_1000);
    assert_eq!(s.pc, 0x00ff_0000_0000_1000, "TBI1 is off");
}

#[test]
fn a_trapped_register_read_names_it() {
    let e = Exception::system(reg::CTR_EL0, 3, true);
    assert_eq!(e.syndrome, (0x18 << 26) | (1 << 25) | (3 << 20) | (1 << 17) | (3 << 14) | (3 << 5) | 1);
}

#[test]
fn only_what_is_built_is_offered() {
    let field = |n, at: u32| id::read(n).map(|v| (v >> at) & 0xf);
    // Floating point and Advanced SIMD with half precision; no SVE, EL2 or EL3.
    assert_eq!(field(reg::ID_AA64PFR0_EL1, 16), Some(1));
    assert_eq!(field(reg::ID_AA64PFR0_EL1, 20), Some(1));
    assert_eq!(field(reg::ID_AA64PFR0_EL1, 32), Some(0));
    assert_eq!(id::read(reg::ID_AA64PFR0_EL1).map(|v| (v >> 8) & 0xff), Some(0));
    // AES with PMULL, and no flag manipulation; no pointer authentication.
    assert_eq!(field(reg::ID_AA64ISAR0_EL1, 4), Some(2));
    assert_eq!(field(reg::ID_AA64ISAR0_EL1, 52), Some(0));
    assert_eq!(id::read(reg::ID_AA64ISAR1_EL1).map(|v| v & 0xfff), Some(0));
    // CSV3 (EL0's views hold no kernel page) and E0PD, which the walker has; nothing else of MMFR2.
    assert_eq!(field(reg::ID_AA64PFR0_EL1, 60), Some(1));
    assert_eq!(id::read(reg::ID_AA64MMFR2_EL1), Some(1 << 60));
    assert_eq!(id::read(reg::number(3, 0, 0, 7, 3)), Some(0));
    assert_eq!(id::read(reg::MIDR_EL1), None);
}
