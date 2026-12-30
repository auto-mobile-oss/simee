use super::*;

const Q: u64 = 1000;

fn rated(ppm: u64) -> Schedule {
    Schedule { quantum: Q, guest_quantum: guest_quantum(Q, ppm), frozen: false, anchor_host: 100, anchor_guest: 5000 }
}

#[test]
fn guest_quantum_scales_and_never_reaches_zero() {
    assert_eq!(guest_quantum(Q, PPM), Q);
    assert_eq!(guest_quantum(Q, 2 * PPM), 2 * Q);
    assert_eq!(guest_quantum(Q, PPM / 4), Q / 4);
    assert_eq!(guest_quantum(1, 1), 1, "rounds down to 0, kept at 1");
    assert_eq!(guest_quantum(u64::MAX, u64::MAX), u64::MAX, "saturates");
}

#[test]
fn guest_time_never_goes_backwards_at_any_rate() {
    for ppm in [1_000, PPM / 4, PPM, 3 * PPM / 2, 1_000 * PPM] {
        let s = rated(ppm);
        let mut last = s.guest_at(0);
        for host in 0..5 * Q {
            let g = s.guest_at(host);
            assert!(g >= last, "{ppm} ppm at {host}");
            last = g;
        }
        assert_eq!(s.guest_at(100 + 3 * Q), 5000 + 3 * s.guest_quantum, "a quantum's worth per quantum");
    }
}

#[test]
fn a_slow_rate_holds_for_the_rest_of_each_quantum() {
    let s = rated(PPM / 4);
    assert!(!s.holds_at(100 + 249));
    assert!(s.holds_at(100 + 250));
    assert_eq!(s.next_change(100 + 10, false), Some(100 + 250));
    assert_eq!(s.next_change(100 + 300, false), Some(100 + Q));
    assert_eq!(s.next_change(100, true), None, "real time changes nothing");
}

#[test]
fn host_reaching_finds_the_first_host_time_at_the_guest_time() {
    for ppm in [PPM / 4, PPM, 3 * PPM] {
        let s = rated(ppm);
        for guest in [5000, 5001, 5000 + s.guest_quantum, 5000 + 7 * s.guest_quantum + 3] {
            let h = s.host_reaching(guest, 100).expect("running");
            assert!(s.guest_at(h) >= guest, "{ppm} ppm, {guest}");
            assert!(h == 100 || s.guest_at(h - 1) < guest, "{ppm} ppm, {guest}: the first");
        }
    }
    let frozen = Schedule { frozen: true, ..rated(PPM) };
    assert_eq!(frozen.host_reaching(6000, 100), None);
    let late = Schedule { anchor_host: u64::MAX - 10, ..rated(PPM) };
    assert_eq!(late.host_reaching(5000 + 50 * Q, u64::MAX - 10), Some(u64::MAX), "past the host counter: saturates");
}

#[test]
fn reanchor_and_release_keep_what_the_guest_read() {
    assert_eq!(reanchor(10, 7), 10);
    assert_eq!(reanchor(10, 12), 12);
    assert_eq!(10u64.wrapping_sub(release_offset(10, 50)), 50);
}
