use super::*;

/// Every state a pin can be in that matters to the rules, with a vector and a destination.
fn pins() -> impl Iterator<Item = Pin> {
    (0..64u64).map(|n| {
        let bit = |i: u64, mask: u64| if n >> i & 1 != 0 { mask } else { 0 };
        let entry = 0x0300_0000_0000_0041 | bit(0, MASKED) | bit(1, TRIGGER_LEVEL) | bit(2, REMOTE_IRR) | bit(3, DELIVERY_STATUS);
        Pin { entry, line: n >> 4 & 1 != 0, pending: n >> 5 & 1 != 0 }
    })
}

#[test]
fn every_index_names_a_register_or_nothing() {
    for index in 0..=u8::MAX {
        match register(index, 24) {
            Register::Id => assert_eq!(index, 0),
            Register::Version => assert_eq!(index, 1),
            Register::Arbitration => assert_eq!(index, 2),
            Register::Entry { pin, high } => {
                assert!(pin < 24);
                assert_eq!(0x10 + 2 * pin + u8::from(high), index);
            }
            Register::Reserved => assert!((3..0x10).contains(&index) || index >= 0x40),
        }
    }
}

#[test]
fn a_write_changes_its_half_and_never_the_read_only_bits() {
    for p in pins() {
        for v in [0, u32::MAX, 0x8041, 0x1_4055] {
            for high in [false, true] {
                let n = write_half(p, high, v);
                assert_eq!(n.entry & DELIVERY_STATUS, p.entry & DELIVERY_STATUS);
                assert!(!awaits_eoi(n.entry) || awaits_eoi(p.entry));
                let read_only = if high { 0 } else { (DELIVERY_STATUS | REMOTE_IRR) as u32 };
                assert_eq!(half(n.entry, high) & !read_only, v & !read_only);
                let kept = if high { !(REMOTE_IRR as u32) } else { u32::MAX };
                assert_eq!(half(n.entry, !high) & kept, half(p.entry, !high) & kept);
            }
        }
    }
}

#[test]
fn a_step_leaves_nothing_to_send() {
    for p in pins() {
        for s in [service(p), set_line(p, true), set_line(p, false)] {
            assert!(!service(s.pin).sends, "sent once");
            assert!(!s.sends || !is_masked(p.entry));
        }
        assert!(!is_masked(p.entry) || !eoi(p, 0x41).sends);
    }
}

#[test]
fn a_level_input_sends_again_after_its_eoi_while_raised() {
    let p = Pin { entry: TRIGGER_LEVEL | 0x41, line: false, pending: false };
    let s = set_line(p, true);
    assert!(s.sends && awaits_eoi(s.pin.entry));
    assert!(!set_line(s.pin, true).sends);
    assert!(!eoi(s.pin, 0x42).sends);
    let again = eoi(s.pin, 0x41);
    assert!(again.sends);
    let low = set_line(again.pin, false).pin;
    assert!(!eoi(low, 0x41).sends);
}
