use super::*;

const T0: Time = Time { ticks: 0, tsc: 0 };

fn at(ticks: u64) -> Time {
    Time { ticks, tsc: 0 }
}

/// xAPIC offsets.
const EOI: u16 = 0xb0;
const SVR: u16 = 0xf0;
const ESR: u16 = 0x280;
const ICR: u16 = 0x300;
const ICR_HIGH: u16 = 0x310;
const TIMER: u16 = 0x320;
const INITIAL: u16 = 0x380;
const CURRENT: u16 = 0x390;
const DIVIDE: u16 = 0x3e0;

/// An xAPIC-mode APIC the guest enabled, with spurious vector 0xff.
fn enabled(id: u32) -> Lapic {
    let mut a = Lapic::new(id, id == 0);
    assert!(a.mmio_write(SVR, 0x1ff, T0) == Effect::None);
    a
}

fn x2apic(id: u32) -> Lapic {
    let mut a = enabled(id);
    assert!(a.set_base(a.base | BASE_X2APIC, 40).is_ok());
    a
}

fn fixed(a: &mut Lapic, vector: u8, level: bool) {
    assert_eq!(a.accept(Delivery::Fixed, vector, level), Event::None);
}

/// What an EOI says, for the I/O APICs and for LINT0.
fn ended(vector: u8, broadcast: bool, lint0: bool) -> Ended {
    Ended { vector, broadcast, lint0 }
}

fn sent(e: Effect) -> Ipi {
    match e {
        Effect::Send(ipi) => ipi,
        other => panic!("no IPI: {other:?}"),
    }
}

#[test]
fn bits_name_every_vector() {
    for v in 0..=255u8 {
        let mut b = [0u32; 8];
        assert_eq!(bits::highest(&b), None);
        bits::set(&mut b, v);
        assert!(bits::test(&b, v));
        assert_eq!(b[usize::from(v / 32)], 1 << (v % 32));
        assert_eq!(bits::highest(&b), Some(v));
        for lower in 0..v {
            bits::set(&mut b, lower);
        }
        assert_eq!(bits::highest(&b), Some(v));
        bits::clear(&mut b, v);
        assert_eq!(bits::highest(&b), v.checked_sub(1));
    }
}

#[test]
fn reset_reads_as_the_manual_says() {
    let mut a = Lapic::new(3, false);
    for (offset, want) in [(0x20, 3 << 24), (0x30, VERSION), (0x80, 0), (0xa0, 0), (0xd0, 0), (0xe0, u32::MAX), (SVR, 0xff)] {
        assert_eq!(a.mmio_read(offset, T0), want, "{offset:#x}");
    }
    for offset in (0x320..=0x370).step_by(16) {
        assert_eq!(a.mmio_read(offset, T0), LVT_MASKED, "{offset:#x}");
    }
    assert_eq!(a.base, 0xfee0_0800);
    assert_eq!(Lapic::new(0, true).base, 0xfee0_0900);
}

#[test]
fn the_highest_class_above_the_processor_priority_is_delivered() {
    let mut a = enabled(0);
    fixed(&mut a, 0x41, false);
    fixed(&mut a, 0x45, false);
    assert_eq!(a.acknowledge(), Some(0x45));
    assert_eq!(a.ppr(), 0x40);
    // The same class waits; a higher one nests.
    assert_eq!(a.pending(), None);
    fixed(&mut a, 0x51, false);
    assert_eq!(a.acknowledge(), Some(0x51));
    assert_eq!(a.eoi(), Some(ended(0x51, false, false)), "edge: no broadcast");
    assert_eq!(a.pending(), None);
    a.eoi();
    assert_eq!(a.pending(), Some(0x41));
    a.set_cr8(4);
    assert_eq!(a.pending(), None);
    assert_eq!(a.acknowledge(), None);
    assert_eq!(a.spurious_vector(), 0xff);
    a.set_cr8(3);
    assert_eq!(a.pending(), Some(0x41));
}

#[test]
fn processor_priority_is_the_higher_class() {
    for tpr in 0..=255u8 {
        assert_eq!(processor_priority(tpr, None), tpr);
        for v in 0..=255u8 {
            let p = processor_priority(tpr, Some(v));
            assert_eq!(p >> 4, (tpr >> 4).max(v >> 4));
            assert_eq!(p & 15, if tpr >> 4 >= v >> 4 { tpr & 15 } else { 0 });
        }
    }
}

#[test]
fn only_a_level_vector_is_broadcast_unless_suppressed() {
    let mut a = enabled(0);
    fixed(&mut a, 0x31, true);
    assert_eq!(a.acknowledge(), Some(0x31));
    assert_eq!(a.mmio_write(EOI, 0, T0), Effect::Eoi(ended(0x31, true, false)));
    assert_eq!(a.mmio_write(EOI, 0, T0), Effect::None, "nothing in service");
    // The trigger mode is the last one accepted.
    fixed(&mut a, 0x31, false);
    a.acknowledge();
    assert_eq!(a.eoi(), Some(ended(0x31, false, false)));
    a.mmio_write(SVR, 0x11ff, T0);
    fixed(&mut a, 0x31, true);
    a.acknowledge();
    assert_eq!(a.eoi(), Some(ended(0x31, false, false)));
    assert_eq!(a.isr, [0; 8]);
}

#[test]
fn software_disable_masks_the_lvt_and_holds_requests() {
    let mut a = enabled(0);
    a.mmio_write(0x350, 0x400, T0);
    assert_eq!(a.raise(Source::Lint0), Event::Nmi);
    fixed(&mut a, 0x41, false);
    a.mmio_write(SVR, 0xff, T0);
    assert_eq!(a.pending(), None);
    fixed(&mut a, 0x61, false);
    assert_eq!(a.raise(Source::Lint0), Event::None);
    a.mmio_write(0x350, 0x400, T0);
    assert_eq!(a.mmio_read(0x350, T0), 0x1_0400);
    assert_eq!(a.accept(Delivery::ExtInt, 0, false), Event::None);
    for (d, e) in [(Delivery::Nmi, Event::Nmi), (Delivery::Smi, Event::Smi), (Delivery::Init, Event::Init)] {
        assert_eq!(a.accept(d, 0, false), e);
    }
    assert_eq!(a.accept(Delivery::StartUp, 0x9a, false), Event::StartUp(0x9a));
    a.mmio_write(SVR, 0x1ff, T0);
    assert_eq!(a.mmio_read(0x350, T0), 0x1_0400, "the mask stays until written");
    assert_eq!(a.pending(), Some(0x41), "0x61 was dropped");
}

#[test]
fn a_disabled_apic_is_the_cpus_pins() {
    let mut a = enabled(1);
    assert!(a.set_base(BASE_ADDRESS, 40).is_ok());
    assert_eq!(a.raise(Source::Lint0), Event::ExtInt);
    assert_eq!(a.raise(Source::Lint1), Event::Nmi);
    assert_eq!(a.raise(Source::Thermal), Event::None);
    assert_eq!(a.accept(Delivery::Nmi, 0, false), Event::None);
    assert!(!a.is_destination(BROADCAST, false));
    assert_eq!(a.svr, 0xff, "reset");
}

#[test]
fn base_changes_follow_the_state_diagram() {
    let (off, x, x2, bad) =
        (BASE_ADDRESS, BASE_ADDRESS | BASE_ENABLE, BASE_ADDRESS | BASE_ENABLE | BASE_X2APIC, BASE_ADDRESS | BASE_X2APIC);
    for (from, to, ok) in [
        (off, off, true),
        (off, x, true),
        (off, x2, false),
        (x, off, true),
        (x, x, true),
        (x, x2, true),
        (x2, off, true),
        (x2, x, false),
        (x2, x2, true),
        (off, bad, false),
        (x, bad, false),
        (x2, bad, false),
    ] {
        let mut a = Lapic { base: from, ..Lapic::new(0, false) };
        assert_eq!(a.set_base(to, 40).is_ok(), ok, "{from:#x} to {to:#x}");
        assert_eq!(a.base, if ok { to } else { from });
    }
    let mut a = Lapic::new(0, false);
    for reserved in [1, 0x200, 1 << 40] {
        assert_eq!(a.set_base(x | reserved, 40), Err(Fault));
    }
    assert!(a.set_base(x | 1 << 51, 64).is_ok());
}

#[test]
fn icr_sends_what_it_says() {
    let mut a = enabled(0);
    a.mmio_write(ICR_HIGH, 0x0200_0000, T0);
    let init = sent(a.mmio_write(ICR, 0x4500, T0));
    assert_eq!(init, Ipi { delivery: Delivery::Init, vector: 0, target: Target::Apic { dest: 2, logical: false } });
    assert_eq!(a.mmio_write(ICR, 0x8500, T0), Effect::None, "INIT level de-assert");
    let sipi = sent(a.mmio_write(ICR, 0x4608, T0));
    assert_eq!((sipi.delivery, sipi.vector), (Delivery::StartUp, 8));
    let nmi = sent(a.mmio_write(ICR, 0xc_4400, T0));
    assert_eq!((nmi.delivery, nmi.target), (Delivery::Nmi, Target::AllButSelf));
    assert_eq!(sent(a.mmio_write(ICR, 0x4_4041, T0)).target, Target::Myself);
    assert_eq!(sent(a.mmio_write(ICR, 0x8_4041, T0)).target, Target::All);
    // Reserved modes, and a shorthand that includes the sender with anything but fixed.
    for icr in [0x4341, 0x4741, 0x4_4400, 0x8_4500, 0x8_4608, 0x4_4141] {
        assert_eq!(a.mmio_write(ICR, icr, T0), Effect::None, "{icr:#x}");
    }
    assert_eq!(a.mmio_read(ICR_HIGH, T0), 0x0200_0000);
    assert_eq!(a.mmio_read(ESR, T0), 0);
    a.mmio_write(ICR_HIGH, 0xff00_0000, T0);
    assert_eq!(sent(a.mmio_write(ICR, 0x4041, T0)).target, Target::Apic { dest: BROADCAST, logical: false });
    let mut b = x2apic(0);
    let ipi = sent(b.msr_write(0x830, 0x0001_0002_0000_0841, T0).expect("valid"));
    assert_eq!(ipi.target, Target::Apic { dest: 0x0001_0002, logical: true });
    assert_eq!(b.msr_read(0x830, T0), Ok(0x0001_0002_0000_0841));
}

#[test]
fn destinations_match_by_mode() {
    let mut a = enabled(5);
    assert!(a.is_destination(5, false) && !a.is_destination(4, false) && !a.is_destination(0x105, false));
    assert!(a.is_destination(message_destination(0xff), false) && a.is_destination(BROADCAST, true));
    a.mmio_write(0xd0, 0x2400_0000, T0);
    // Flat: any common bit.
    assert!(a.is_destination(0x04, true) && a.is_destination(0x30, true) && !a.is_destination(0x03, true));
    // Cluster 2, member 4.
    a.mmio_write(0xe0, 0, T0);
    assert_eq!(a.mmio_read(0xe0, T0), 0x0fff_ffff);
    assert!(a.is_destination(0x2c, true) && !a.is_destination(0x14, true) && !a.is_destination(0x23, true));

    let mut b = x2apic(0x123);
    assert_eq!(b.msr_read(0x802, T0), Ok(0x123));
    assert_eq!(b.msr_read(0x80d, T0), Ok(0x0012_0008));
    assert!(b.is_destination(0x123, false) && !b.is_destination(0x23, false) && b.is_destination(BROADCAST, false));
    assert!(b.is_destination(0x0012_000c, true) && !b.is_destination(0x0012_0004, true) && !b.is_destination(0x0011_0008, true));

    for sender in [false, true] {
        assert_eq!(b.is_target(Target::Myself, sender), sender);
        assert!(b.is_target(Target::All, sender));
        assert_eq!(b.is_target(Target::AllButSelf, sender), !sender);
        assert!(b.is_target(Target::Apic { dest: 0x123, logical: false }, sender));
    }
}

#[test]
fn lowest_priority_goes_by_the_processor_priority() {
    let mut a = enabled(0);
    assert_eq!(a.arbitration_priority(), Some(0));
    a.set_cr8(5);
    assert_eq!(a.arbitration_priority(), Some(0x50));
    assert_eq!(Lapic::new(1, false).arbitration_priority(), None);
}

#[test]
fn errors_are_latched_and_interrupt_once() {
    let mut a = enabled(0);
    a.mmio_write(0x370, 0xfe, T0);
    assert_eq!(a.mmio_write(ICR, 0x4005, T0), Effect::None);
    assert_eq!(a.acknowledge(), Some(0xfe));
    a.eoi();
    assert_eq!(a.mmio_read(ESR, T0), 0, "not latched yet");
    fixed(&mut a, 3, false);
    assert_eq!(a.irr, [0; 8], "not armed again, and vector 3 isn't requested");
    assert_eq!(a.mmio_read(0x40, T0), 0);
    a.mmio_write(ESR, 0, T0);
    assert_eq!(a.mmio_read(ESR, T0), ESR_SEND_VECTOR | ESR_RECEIVE_VECTOR | ESR_REGISTER);
    a.mmio_write(0x3f0, 0x41, T0);
    assert_eq!(a.pending(), Some(0xfe));
    a.mmio_write(ESR, 0, T0);
    assert_eq!(a.mmio_read(ESR, T0), ESR_REGISTER);
    a.mmio_write(ESR, 0, T0);
    assert_eq!(a.mmio_read(ESR, T0), 0);
}

#[test]
fn x2apic_faults_where_the_table_says() {
    let mut a = x2apic(0);
    let read = [0x802, 0x803, 0x808, 0x80a, 0x80d, 0x80f, 0x828, 0x830, 0x832, 0x833, 0x834, 0x835, 0x836, 0x837, 0x838, 0x839, 0x83e];
    let write = [0x808, 0x80b, 0x80f, 0x828, 0x830, 0x832, 0x833, 0x834, 0x835, 0x836, 0x837, 0x838, 0x83e, 0x83f];
    for msr in 0x7f0..0x910u32 {
        let words = (0x810..0x828).contains(&msr);
        assert_eq!(a.msr_read(msr, T0).is_ok(), read.contains(&msr) || words, "read {msr:#x}");
        let mut b = a;
        assert_eq!(b.msr_write(msr, 0, T0).is_ok(), write.contains(&msr), "write {msr:#x}");
        assert_eq!(a.msr_write(msr, 1 << 31 | 1 << 13 | 1 << 11, T0).is_ok(), msr == 0x838, "reserved bits of {msr:#x}");
        a.timer = Timer::reset();
    }
    assert_eq!(a.msr_write(0x80b, 1, T0), Err(Fault));
    assert_eq!(a.msr_write(0x808, 1 << 32, T0), Err(Fault));
    assert_eq!(a.msr_write(0x83f, 0x41, T0), Ok(Effect::None));
    assert_eq!(a.pending(), Some(0x41));
    a.msr_write(0x83f, 5, T0).expect("logged, not a fault");
    a.msr_write(0x828, 0, T0).expect("zero");
    assert_eq!(a.msr_read(0x828, T0), Ok(u64::from(ESR_SEND_VECTOR)));
    assert_eq!(a.mmio_read(0x30, T0), 0, "no page in x2APIC mode");
    assert_eq!(enabled(0).msr_read(0x803, T0), Err(Fault), "no MSRs in xAPIC mode");
}

#[test]
fn every_offset_is_safe_and_reads_back_only_its_writable_bits() {
    for offset in 0..=u16::MAX {
        let mut a = enabled(7);
        a.mmio_write(offset, u32::MAX, T0);
        let v = a.mmio_read(offset, T0);
        let want = match offset {
            0x20 => 7 << 24,
            0x30 => VERSION,
            0x80 | 0xa0 => 0xff,
            0xd0 | ICR_HIGH => 0xff00_0000,
            0xe0 | INITIAL => u32::MAX,
            SVR => regs::SVR,
            ICR => regs::ICR_LOW,
            TIMER => regs::LVT_TIMER,
            0x330 | 0x340 => regs::LVT_THERMAL,
            0x350 | 0x360 => regs::LVT_LINT,
            0x370 => regs::LVT_ERROR,
            CURRENT => 0,
            DIVIDE => 0b1011,
            _ => 0,
        };
        // PPR follows TPR, which this write didn't reach.
        let want = if offset == 0xa0 { 0 } else { want };
        assert_eq!(v, want, "{offset:#x}");
    }
}

#[test]
fn a_performance_interrupt_masks_its_entry() {
    let mut a = enabled(0);
    a.mmio_write(0x340, 0x400, T0);
    assert_eq!(a.raise(Source::Performance), Event::Nmi);
    assert_eq!(a.raise(Source::Performance), Event::None);
}

#[test]
fn only_the_pins_deliver_init_and_the_8259s_vector() {
    let mut a = enabled(0);
    for (source, offset, pin) in
        [(Source::Thermal, 0x330, false), (Source::Performance, 0x340, false), (Source::Lint0, 0x350, true), (Source::Lint1, 0x360, true)]
    {
        for (mode, event) in [(0x500, Event::Init), (0x700, Event::ExtInt)] {
            a.mmio_write(offset, mode, T0);
            assert_eq!(a.raise(source), if pin { event } else { Event::None }, "{source:?} {mode:#x}");
        }
        for (mode, event) in [(0x200, Event::Smi), (0x400, Event::Nmi), (0x100, Event::None), (0x300, Event::None), (0x600, Event::None)] {
            a.mmio_write(offset, mode, T0);
            assert_eq!(a.raise(source), event, "{source:?} {mode:#x}");
        }
    }
    assert_eq!(a.irr, [0; 8]);
}

#[test]
fn level_lint0_waits_for_its_eoi() {
    let mut a = enabled(0);
    assert!(!a.lint0_is_open(), "masked");
    a.mmio_write(0x350, 0x8031, T0);
    assert!(a.lint0_is_open());
    assert_eq!(a.mmio_read(0x350, T0), 0x8031);
    a.raise(Source::Lint0);
    assert_eq!(a.mmio_read(0x350, T0), 0xc031, "remote IRR");
    assert_eq!(a.acknowledge(), Some(0x31));
    a.raise(Source::Lint0);
    assert_eq!(a.irr, [0; 8], "no second request before the EOI");
    // The guest can't write the bit, and another vector's EOI leaves it.
    a.mmio_write(0x350, 0x8031, T0);
    fixed(&mut a, 0x51, false);
    a.acknowledge();
    assert_eq!(a.eoi(), Some(ended(0x51, false, false)));
    assert_eq!(a.mmio_read(0x350, T0), 0xc031);
    assert_eq!(a.mmio_write(EOI, 0, T0), Effect::Eoi(ended(0x31, true, true)));
    assert_eq!(a.mmio_read(0x350, T0), 0x8031);
    a.raise(Source::Lint0);
    assert_eq!(a.pending(), Some(0x31), "the line is still up");
}

#[test]
fn lint0_hears_of_its_eoi_without_a_broadcast() {
    let mut a = enabled(0);
    a.mmio_write(SVR, 0x11ff, T0);
    a.mmio_write(0x350, 0x8031, T0);
    a.raise(Source::Lint0);
    a.acknowledge();
    assert_eq!(a.mmio_write(EOI, 0, T0), Effect::Eoi(ended(0x31, false, true)), "suppressed");
    // An edge interrupt on the same vector clears its TMR bit.
    a.mmio_write(SVR, 0x1ff, T0);
    a.raise(Source::Lint0);
    fixed(&mut a, 0x31, false);
    a.acknowledge();
    assert_eq!(a.eoi(), Some(ended(0x31, false, true)));
}

#[test]
fn a_new_lint0_vector_waits_for_the_old_ones_eoi() {
    let mut a = enabled(0);
    a.mmio_write(0x350, 0x8031, T0);
    a.raise(Source::Lint0);
    a.acknowledge();
    a.mmio_write(0x350, 0x8061, T0);
    a.raise(Source::Lint0);
    assert_eq!(a.pending(), None);
    assert_eq!(a.eoi(), Some(ended(0x31, true, true)));
    a.raise(Source::Lint0);
    assert_eq!(a.pending(), Some(0x61));
    // Turning the APIC off, or an INIT, forgets it.
    a.init();
    assert_eq!(a.mmio_read(0x350, T0), LVT_MASKED);
}

#[test]
fn lint0_that_is_not_accepted_waits_for_nothing() {
    let mut a = enabled(0);
    a.mmio_write(0x350, 0x8005, T0);
    a.raise(Source::Lint0);
    assert_eq!(a.mmio_read(0x350, T0), 0x8005);
    a.mmio_write(ESR, 0, T0);
    assert_eq!(a.mmio_read(ESR, T0), ESR_RECEIVE_VECTOR);
    // Edge-triggered: every edge is a request.
    a.mmio_write(0x350, 0x31, T0);
    a.raise(Source::Lint0);
    assert_eq!(a.mmio_read(0x350, T0), 0x31);
    a.acknowledge();
    a.raise(Source::Lint0);
    assert_eq!(a.eoi(), Some(ended(0x31, false, false)));
    assert_eq!(a.pending(), Some(0x31));
    // LINT1 is edge only.
    a.acknowledge();
    a.eoi();
    a.mmio_write(0x360, 0x8041, T0);
    a.raise(Source::Lint1);
    assert_eq!(a.mmio_read(0x360, T0), 0x8041);
    a.acknowledge();
    assert_eq!(a.eoi(), Some(ended(0x41, false, false)));
}

#[test]
fn lowest_priority_is_reserved_in_the_x2apic_icr() {
    let mut a = enabled(0);
    assert_eq!(sent(a.mmio_write(ICR, 0x4141, T0)).delivery, Delivery::LowestPriority);
    let mut b = x2apic(0);
    assert_eq!(b.msr_write(0x830, 0x4141, T0), Ok(Effect::None));
    assert_eq!(b.msr_write(0x830, 0x4105, T0), Ok(Effect::None));
    b.msr_write(0x828, 0, T0).expect("zero");
    assert_eq!(b.msr_read(0x828, T0), Ok(0), "no error is logged for a reserved mode");
}

#[test]
fn divisors() {
    for (dcr, by) in [(0b0000, 2), (0b0001, 4), (0b0010, 8), (0b0011, 16), (0b1000, 32), (0b1001, 64), (0b1010, 128), (0b1011, 1)] {
        assert_eq!(timer::divisor(dcr), by);
    }
}

#[test]
fn a_one_shot_timer_expires_once() {
    let mut a = enabled(0);
    a.mmio_write(TIMER, 0x40, at(5));
    a.mmio_write(INITIAL, 10, at(100));
    assert_eq!(a.next_timer(), Some(Wake::Ticks(120)));
    assert_eq!(a.mmio_read(CURRENT, at(100)), 10);
    assert_eq!(a.mmio_read(CURRENT, at(119)), 1);
    assert_eq!(a.pending(), None);
    assert_eq!(a.mmio_read(CURRENT, at(120)), 0);
    assert_eq!(a.acknowledge(), Some(0x40));
    a.eoi();
    a.advance(at(10_000));
    assert_eq!(a.pending(), None);
    assert_eq!(a.next_timer(), None);
    a.mmio_write(INITIAL, 10, at(10_000));
    a.mmio_write(INITIAL, 0, at(10_001));
    a.advance(at(20_000));
    assert_eq!(a.pending(), None, "0 stops it");
}

#[test]
fn a_periodic_timer_keeps_its_phase() {
    let mut a = enabled(0);
    a.mmio_write(TIMER, 0x2_0040, T0);
    a.mmio_write(INITIAL, 10, at(100));
    for n in 1..5 {
        // Late by 7 ticks each time; the next one is still on the grid.
        a.advance(at(100 + 20 * n - 1));
        assert_eq!(a.pending(), None);
        a.advance(at(100 + 20 * n + 7));
        assert_eq!(a.acknowledge(), Some(0x40));
        a.eoi();
        assert_eq!(a.next_timer(), Some(Wake::Ticks(120 + 20 * n)));
        assert_eq!(a.mmio_read(CURRENT, at(100 + 20 * n + 7)), 7);
    }
    // Several periods late: once.
    a.advance(at(1000));
    assert_eq!(a.acknowledge(), Some(0x40));
    a.eoi();
    assert_eq!(a.pending(), None);
    assert_eq!(a.next_timer(), Some(Wake::Ticks(1020)));
}

#[test]
fn a_new_divider_goes_on_from_the_count() {
    let mut a = enabled(0);
    a.mmio_write(TIMER, 0x40, T0);
    a.mmio_write(INITIAL, 100, T0);
    a.mmio_write(DIVIDE, 0b1011, at(100));
    assert_eq!(a.mmio_read(CURRENT, at(100)), 50);
    assert_eq!(a.next_timer(), Some(Wake::Ticks(150)));
    a.mmio_write(DIVIDE, 0, at(150));
    assert_eq!(a.pending(), Some(0x40), "an expiry due at the write isn't lost");
}

#[test]
fn a_masked_timer_counts_but_does_not_interrupt() {
    let mut a = enabled(0);
    a.mmio_write(INITIAL, 10, T0);
    assert_eq!(a.mmio_read(CURRENT, at(10)), 5);
    assert_eq!(a.next_timer(), None);
    a.mmio_write(TIMER, 0x40, at(12));
    assert_eq!(a.next_timer(), Some(Wake::Ticks(20)));
    a.advance(at(20));
    assert_eq!(a.pending(), Some(0x40));
}

#[test]
fn the_tsc_deadline_fires_and_disarms() {
    let tsc = |tsc| Time { ticks: 0, tsc };
    let mut a = enabled(0);
    a.set_tsc_deadline(500, tsc(0));
    assert_eq!(a.tsc_deadline(tsc(0)), 0, "ignored in one-shot mode");
    a.mmio_write(INITIAL, 10, T0);
    a.mmio_write(TIMER, 0x4_0040, T0);
    a.mmio_write(INITIAL, 10, T0);
    assert_eq!(a.mmio_read(CURRENT, T0), 0);
    assert_eq!(a.next_timer(), None);
    a.set_tsc_deadline(500, tsc(0));
    assert_eq!(a.next_timer(), Some(Wake::Tsc(500)));
    a.advance(tsc(499));
    assert_eq!(a.pending(), None);
    a.advance(tsc(500));
    assert_eq!(a.acknowledge(), Some(0x40));
    a.eoi();
    assert_eq!(a.tsc_deadline(tsc(500)), 0);
    a.set_tsc_deadline(400, tsc(600));
    assert_eq!(a.acknowledge(), Some(0x40), "a past deadline fires at once");
    a.eoi();
    a.set_tsc_deadline(900, tsc(600));
    a.mmio_write(TIMER, 0x4_0041, tsc(600));
    assert_eq!(a.next_timer(), Some(Wake::Tsc(900)), "a new vector keeps it armed");
    a.mmio_write(TIMER, 0x41, tsc(600));
    assert_eq!(a.next_timer(), None, "leaving the mode disarms");
}

#[test]
fn times_at_the_ends_do_not_overflow() {
    let mut a = enabled(0);
    a.mmio_write(TIMER, 0x2_0040, T0);
    a.mmio_write(DIVIDE, 0b1010, T0);
    a.mmio_write(INITIAL, u32::MAX, at(u64::MAX));
    assert_eq!(a.next_timer(), Some(Wake::Ticks(u64::MAX)));
    assert_eq!(a.mmio_read(CURRENT, T0), u32::MAX, "time went back: the count holds");
    a.mmio_write(INITIAL, 1, T0);
    a.advance(at(u64::MAX));
    assert_eq!(a.pending(), Some(0x40));
    assert!(a.timer.start > u64::MAX - 128);
}

#[test]
fn init_keeps_the_id_and_the_mode() {
    let mut a = x2apic(9);
    fixed(&mut a, 0x41, false);
    a.set_cr8(3);
    let base = a.base;
    a.init();
    assert!(a == Lapic { base, ..Lapic::new(9, false) });
    assert_eq!(a.access(), Access::X2Apic);
    assert!(!a.is_enabled());
}
