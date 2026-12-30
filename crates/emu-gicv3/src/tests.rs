// A test fails by panicking.
#![allow(clippy::unwrap_used, reason = "a test fails by panicking")]

use super::*;

const ISENABLER: u32 = 0x1_0100;
const WAKER: u32 = 0x14;

/// A distributor and one vCPU set up as a Linux guest does it: awake, everything in group 1,
/// priority 0xa0, the mask at 0xf0.
fn booted() -> (Distributor, Cpu) {
    let mut d = Distributor::new();
    let mut c = Cpu::new(0, 0, true);
    c.gicr_write(WAKER, 4, 0);
    c.gicr_write(0x1_0080, 4, u64::from(u32::MAX));
    d.write(0, 4, 0x12);
    for n in 0..8 {
        c.gicr_write(0x1_0400 + 4 * n, 4, 0xa0a0_a0a0);
    }
    for word in 1..=8 {
        d.write(0x80 + 4 * word, 4, u64::from(u32::MAX));
    }
    for intid in (32..INTID_LIMIT).step_by(4) {
        d.write(0x400 + intid, 4, 0xa0a0_a0a0);
    }
    for (reg, value) in [(IccReg::Sre, 7), (IccReg::Pmr, 0xf0), (IccReg::Ctlr, 0), (IccReg::Igrpen1, 1)] {
        assert_eq!(c.icc_write(&mut d, reg, value), Some(IccEffect::None));
    }
    (d, c)
}

fn iar(c: &mut Cpu, d: &mut Distributor) -> u64 {
    c.icc_read(d, IccReg::Iar1).unwrap()
}

fn eoi(c: &mut Cpu, d: &mut Distributor, intid: u64) {
    c.icc_write(d, IccReg::Eoir1, intid).unwrap();
}

fn enable(d: &mut Distributor, intid: u32) {
    d.write(0x100 + 4 * (intid / 32), 4, 1 << (intid % 32));
}

#[test]
fn what_a_guest_probes() {
    let (mut d, mut c) = booted();
    assert_eq!(d.read(0xffe8, 4) & 0xf0, 0x30);
    assert_eq!(c.gicr_read(0xffe8, 4) & 0xf0, 0x30);
    let typer = d.read(4, 4);
    assert_eq!(32 * ((typer & 31) + 1), u64::from(INTID_LIMIT));
    assert_eq!(d.read(0xc, 4), 0, "GICD_TYPER2");
    assert_eq!(d.read(0, 4), 0x52, "group 1, ARE and DS; RWP clear");
    assert_eq!(c.icc_read(&mut d, IccReg::Sre), Some(7));
    assert_eq!(c.icc_read(&mut d, IccReg::Ctlr).unwrap() >> 8 & 7, 4, "5 priority bits");
    let other = Cpu::new(3, 0x0100_0202, false);
    assert_eq!(other.gicr_read(8, 8), u64::from(other.affinity) << 32 | 3 << 8);
    assert_eq!(c.gicr_read(8, 8), 1 << 4);
    assert_eq!(c.gicr_read(0xc, 4), 0);
    assert_eq!(c.gicr_read(0, 4), 0, "no LPIs");
}

#[test]
fn waking_the_redistributor() {
    let mut c = Cpu::new(0, 0, true);
    assert_eq!(c.gicr_read(WAKER, 4), 6);
    c.gicr_write(WAKER, 4, 4);
    assert_eq!(c.gicr_read(WAKER, 4), 0);
}

#[test]
fn an_spi_is_taken_once_and_again_after_its_eoi_while_its_line_is_up() {
    let (mut d, mut c) = booted();
    d.set_line(91, true);
    assert_eq!(c.signal(&d), None, "not enabled");
    enable(&mut d, 91);
    assert_eq!(c.signal(&d), Some(Candidate { intid: 91, priority: 0xa0, group1: true }));
    assert_eq!(iar(&mut c, &mut d), 91);
    assert_eq!(c.running_priority(), 0xa0);
    assert_eq!(c.signal(&d), None, "active");
    assert_eq!(iar(&mut c, &mut d), 1023);
    eoi(&mut c, &mut d, 91);
    assert_eq!(c.running_priority(), 0xff);
    assert_eq!(iar(&mut c, &mut d), 91, "level still up");
    d.set_line(91, false);
    eoi(&mut c, &mut d, 91);
    assert_eq!(iar(&mut c, &mut d), 1023);
}

#[test]
fn an_edge_spi_is_latched() {
    let (mut d, mut c) = booted();
    enable(&mut d, 40);
    d.write(0xc00 + 4 * (40 / 16), 4, 2 << (2 * (40 % 16)));
    assert_eq!(d.read(0xc00 + 4 * (40 / 16), 4), 2 << (2 * (40 % 16)));
    d.set_line(40, true);
    d.set_line(40, false);
    assert_eq!(iar(&mut c, &mut d), 40);
    d.set_line(40, true);
    assert_eq!(iar(&mut c, &mut d), 1023, "active and pending");
    eoi(&mut c, &mut d, 40);
    assert_eq!(iar(&mut c, &mut d), 40);
    eoi(&mut c, &mut d, 40);
    assert_eq!(iar(&mut c, &mut d), 1023);
}

#[test]
fn priorities_and_preemption() {
    let (mut d, mut c) = booted();
    for intid in [33, 34, 35] {
        enable(&mut d, intid);
    }
    d.write(0x400 + 34, 1, 0x80);
    d.write(0x400 + 35, 1, 0xf0);
    assert_eq!(d.read(0x400 + 34, 1), 0x80);
    d.write(0x200 + 4, 4, 0b1010);
    assert_eq!(c.signal(&d), Some(Candidate { intid: 33, priority: 0xa0, group1: true }), "35 is under the mask");
    assert_eq!(iar(&mut c, &mut d), 33);
    d.write(0x200 + 4, 4, 0b100);
    assert_eq!(iar(&mut c, &mut d), 34, "preempts");
    assert_eq!(c.running_priority(), 0x80);
    eoi(&mut c, &mut d, 34);
    assert_eq!(c.running_priority(), 0xa0);
    eoi(&mut c, &mut d, 33);
    assert_eq!(c.running_priority(), 0xff);
    assert_eq!(c.icc_read(&mut d, IccReg::Hppir1), Some(35));
    assert_eq!(iar(&mut c, &mut d), 1023);
    c.icc_write(&mut d, IccReg::Pmr, 0xff).unwrap();
    assert_eq!(c.icc_read(&mut d, IccReg::Pmr), Some(0xf8));
    assert_eq!(iar(&mut c, &mut d), 35);
}

#[test]
fn the_binary_point_stops_preemption_within_a_group_priority() {
    let (mut d, mut c) = booted();
    enable(&mut d, 33);
    enable(&mut d, 34);
    c.icc_write(&mut d, IccReg::Bpr1, 7).unwrap();
    d.write(0x400 + 34, 1, 0x90);
    d.write(0x204, 4, 0b10);
    assert_eq!(iar(&mut c, &mut d), 33);
    d.write(0x204, 4, 0b100);
    assert_eq!(iar(&mut c, &mut d), 1023);
    c.icc_write(&mut d, IccReg::Bpr1, 0).unwrap();
    assert_eq!(c.icc_read(&mut d, IccReg::Bpr1), Some(3));
    assert_eq!(c.running_priority(), 0x80, "the group priority it was taken with");
    eoi(&mut c, &mut d, 33);
    assert_eq!(iar(&mut c, &mut d), 34);
}

#[test]
fn split_priority_drop_and_deactivate() {
    let (mut d, mut c) = booted();
    c.icc_write(&mut d, IccReg::Ctlr, 2).unwrap();
    enable(&mut d, 33);
    d.set_line(33, true);
    assert_eq!(iar(&mut c, &mut d), 33);
    eoi(&mut c, &mut d, 33);
    assert_eq!(c.running_priority(), 0xff);
    assert_eq!(iar(&mut c, &mut d), 1023, "still active");
    assert_eq!(d.read(0x304, 4), 2);
    c.icc_write(&mut d, IccReg::Dir, 33).unwrap();
    assert_eq!(iar(&mut c, &mut d), 33);
}

#[test]
fn group0_is_an_fiq_and_the_other_iar_does_not_take_it() {
    let (mut d, mut c) = booted();
    d.write(0x84, 4, 0);
    d.write(0, 4, 3);
    c.icc_write(&mut d, IccReg::Igrpen0, 1).unwrap();
    enable(&mut d, 33);
    d.set_line(33, true);
    assert!(!c.signal(&d).unwrap().group1);
    assert_eq!(iar(&mut c, &mut d), 1023);
    assert_eq!(c.icc_read(&mut d, IccReg::Iar0), Some(33));
    eoi(&mut c, &mut d, 33);
    assert_eq!(c.running_priority(), 0xa0, "the other group's EOI is ignored");
    c.icc_write(&mut d, IccReg::Eoir0, 33).unwrap();
    assert_eq!(c.running_priority(), 0xff);
}

#[test]
fn an_spi_goes_where_its_route_says() {
    let (mut d, mut c) = booted();
    let mut other = c;
    other.affinity = 0x0102;
    enable(&mut d, 33);
    d.set_line(33, true);
    d.write(0x6000 + 8 * 33, 8, 0x0102);
    assert_eq!(c.signal(&d), None);
    assert_eq!(other.signal(&d).map(|x| x.intid), Some(33));
    d.write(0x6000 + 8 * 33, 4, 1 << 31);
    assert_eq!(d.read(0x6000 + 8 * 33, 8), 1 << 31);
    assert!(c.signal(&d).is_some() && other.signal(&d).is_some(), "any vCPU");
    assert_eq!(iar(&mut c, &mut d), 33);
    assert_eq!(other.signal(&d), None, "taken");
    d.write(0x6000 + 8 * 33 + 4, 4, 0xff);
    assert_eq!(d.read(0x6000 + 8 * 33 + 4, 4), 0xff);
    assert_eq!(crate::distributor::route_of(0x0100_0203), 0x01_0000_0203);
}

#[test]
fn sgis() {
    let (mut d, mut c) = booted();
    let mut second = c;
    second.affinity = 0x0113;
    second.gicr_write(ISENABLER, 4, 0xffff);
    // INTID 5 to Aff1 1, range 1, bit 3.
    let value = 1 << 44 | 5 << 24 | 1 << 16 | 1 << 3;
    let Some(IccEffect::Send(s)) = c.icc_write(&mut d, IccReg::Sgi1r, value) else { panic!() };
    assert!(s.targets(second.affinity, false) && !s.targets(c.affinity, true));
    second.receive_sgi(s);
    assert_eq!(iar(&mut second, &mut d), 5);
    eoi(&mut second, &mut d, 5);
    assert_eq!(iar(&mut second, &mut d), 1023);
    let all = Sgi::decode(1 << 40, true);
    assert!(all.targets(second.affinity, false) && !all.targets(0, true));
    c.gicr_write(ISENABLER, 4, 0xffff);
    c.receive_sgi(Sgi::decode(0, false));
    assert_eq!(c.signal(&d), None, "SGI0R does not reach a group 1 SGI");
    assert_eq!(c.gicr_read(0x1_0c00, 4), 0xaaaa_aaaa, "SGIs are edge");
    c.gicr_write(0x1_0c00, 4, 0);
    assert_eq!(c.gicr_read(0x1_0c00, 4), 0xaaaa_aaaa);
}

#[test]
fn the_virtual_timer_raises_its_ppi() {
    let (mut d, mut c) = booted();
    c.gicr_write(ISENABLER, 4, 1 << VIRTUAL_TIMER_INTID);
    let mut t = GenericTimers::new(1000);
    let reg = |crm, op2| TimerReg::decode(3, 3, 14, crm, op2).unwrap();
    assert_eq!(t.read(reg(0, 0), 0, 24_000_000), 24_000_000);
    assert_eq!(t.read(reg(0, 2), 1500, 0), 500);
    assert!(t.write(reg(3, 0), 1500, 100));
    assert!(t.write(reg(3, 1), 1500, 1));
    assert_eq!(t.read(reg(3, 2), 1500, 0), 600);
    assert_eq!(t.read(reg(3, 0), 1550, 0), 50);
    assert_eq!(t.ticks_until_interrupt(1550), Some(50));
    c.update_timers(&t, 1599);
    assert_eq!(c.signal(&d), None);
    c.update_timers(&t, 1600);
    assert_eq!(t.read(reg(3, 1), 1600, 0), 5);
    assert_eq!(t.read(reg(3, 0), 1601, 0), u64::from(u32::MAX));
    assert_eq!(t.ticks_until_interrupt(1600), None);
    assert_eq!(iar(&mut c, &mut d), u64::from(VIRTUAL_TIMER_INTID));
    assert!(t.write(reg(3, 1), 1600, 3));
    c.update_timers(&t, 1600);
    eoi(&mut c, &mut d, u64::from(VIRTUAL_TIMER_INTID));
    assert_eq!(c.signal(&d), None, "masked");
    assert!(!t.write(reg(0, 1), 0, 0));
}

#[test]
fn a_tval_is_signed() {
    let mut t = Timer::new();
    t.write_tval(10, u32::MAX);
    assert_eq!(t.cval, 9);
    t.write_ctl(u32::MAX);
    assert_eq!((t.ctl, t.read_ctl(10), t.line(10)), (3, 7, false));
    let mut both = GenericTimers::new(0);
    both.virt = Timer { ctl: 1, cval: 30 };
    both.phys = Timer { ctl: 1, cval: 20 };
    assert_eq!(both.ticks_until_interrupt(10), Some(10));
}

#[test]
fn every_offset_size_and_register_of_a_booted_gic_is_total() {
    let (mut d, mut c) = booted();
    for offset in 0..0x2_0000 {
        for size in [0, 1, 4, 8] {
            d.read(offset, size);
            d.write(offset, size, u64::MAX);
            c.gicr_read(offset, size);
            c.gicr_write(offset, size, u64::MAX);
        }
    }
    d.read(u32::MAX, 8);
    d.write(u32::MAX, 8, u64::MAX);
    for crm in 0..16 {
        for op2 in 0..8 {
            for crn in [4, 12] {
                if let Some(reg) = IccReg::decode(3, 0, crn, crm, op2) {
                    c.icc_write(&mut d, reg, u64::MAX);
                    c.icc_read(&mut d, reg);
                }
            }
        }
    }
    for intid in 0..1100 {
        d.set_line(intid, true);
        c.set_ppi(intid, true);
        c.deactivate(&mut d, intid);
    }
}
