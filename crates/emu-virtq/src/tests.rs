use super::*;

#[test]
fn zero_size_has_no_slots() {
    assert_eq!(avail_slot(0x1000, 3, 0), None);
    assert_eq!(used_elem(0x1000, 3, 0), None);
    assert_eq!(Walk::new(0, 0), Err(WalkError::BadIndex(0)));
}

#[test]
fn slots_wrap_inside_the_ring() {
    assert_eq!(avail_slot(0x1000, 9, 8), Some(0x1000 + 4 + 2));
    assert_eq!(used_elem(0x1000, 9, 8), Some(0x1000 + 4 + 8));
    // u16::MAX + 1 wraps to 0, the slot after u16::MAX's for a power-of-two size.
    assert_eq!(avail_slot(0, u16::MAX, 8), Some(4 + 7 * 2));
    assert_eq!(avail_slot(0, u16::MAX.wrapping_add(1), 8), Some(4));
}

#[test]
fn addresses_overflow_to_none() {
    assert_eq!(desc_addr(u64::MAX - 15, 1), None);
    assert_eq!(avail_slot(u64::MAX - 1, 0, 8), None);
    assert_eq!(used_elem(u64::MAX - 3, 0, 8), None);
    assert_eq!(used_event_addr(u64::MAX, 1), None);
    assert_eq!(avail_event_addr(u64::MAX, 1), None);
    assert_eq!(desc_addr(0x1000, u16::MAX), Some(0x1000 + 0xffff * 16));
}

#[test]
fn need_event_is_the_window() {
    for old in [0u16, 1, 0xfffe, 0xffff] {
        for step in 0u16..4 {
            let new = old.wrapping_add(step);
            for ev in 0u16..8 {
                let event = old.wrapping_add(ev).wrapping_sub(2);
                let d = event.wrapping_sub(old);
                let inside = d < step;
                assert_eq!(need_event(event, new, old), inside, "event {event} new {new} old {old}");
            }
        }
    }
}

#[test]
fn walk_stops_a_loop_after_size_reads() {
    let mut w = Walk::new(0, 4).expect("head");
    let mut reads = 0;
    let err = loop {
        match w.next_index() {
            Ok(i) => {
                assert!(i < 4);
                reads += 1;
            }
            Err(e) => break e,
        }
        // Every descriptor points back at 0.
        assert_eq!(w.follow(DESC_F_NEXT, 0), Ok(true));
    };
    assert_eq!((reads, err), (4, WalkError::LoopOrTooLong));
}

#[test]
fn walk_refuses_indices_outside_the_table() {
    assert_eq!(Walk::new(4, 4), Err(WalkError::BadIndex(4)));
    let mut w = Walk::new(3, 4).expect("head");
    assert_eq!(w.next_index(), Ok(3));
    assert_eq!(w.follow(DESC_F_NEXT, 4), Err(WalkError::BadIndex(4)));
    assert_eq!(w.follow(DESC_F_WRITE, 4), Ok(false));
    assert_eq!(w.budget(), 3);
}
