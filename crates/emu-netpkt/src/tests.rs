use super::*;

#[test]
fn ipv4_span_accepts_consistent_headers_only() {
    assert_eq!(ipv4_span(40, 0x45, 40), Some(Span { start: 20, end: 40 }));
    assert_eq!(ipv4_span(60, 0x46, 30), Some(Span { start: 24, end: 30 }));
    assert_eq!(ipv4_span(19, 0x45, 19), None, "shorter than a header");
    assert_eq!(ipv4_span(40, 0x65, 40), None, "IPv6");
    assert_eq!(ipv4_span(40, 0x44, 40), None, "IHL under 5");
    assert_eq!(ipv4_span(40, 0x45, 41), None, "total past the buffer");
    assert_eq!(ipv4_span(40, 0x46, 22), None, "total inside the header");
    assert_eq!(ipv4_span(80, 0x4f, 60), Some(Span { start: 60, end: 60 }));
}

#[test]
fn ipv4_clamped_clamps_the_total() {
    assert_eq!(ipv4_clamped(40, 0x45, 1000), Some(Span { start: 20, end: 40 }));
    assert_eq!(ipv4_clamped(40, 0x45, 30), Some(Span { start: 20, end: 30 }));
    assert_eq!(ipv4_clamped(40, 0x4f, 1000), None, "header past the bytes");
    assert_eq!(ipv4_clamped(40, 0x40, 40), None, "IHL 0");
}

#[test]
fn tcp_no_payload_needs_a_whole_header() {
    assert!(tcp_no_payload(20, 0x50));
    assert!(!tcp_no_payload(21, 0x50));
    assert!(tcp_no_payload(32, 0x80));
    assert!(!tcp_no_payload(19, 0xf0));
}

#[test]
fn udp_end_stays_inside_the_datagram() {
    assert_eq!(udp_end(20, 12), Some(12));
    assert_eq!(udp_end(20, 7), None);
    assert_eq!(udp_end(20, 21), None);
    assert_eq!(udp_end(7, 7), None);
    assert_eq!(udp_end(8, 8), Some(8));
}

#[test]
fn ip_payload_start_skips_an_ip_header_only() {
    assert_eq!(ip_payload_start(22, 0x45), Some(20));
    assert_eq!(ip_payload_start(2, 0x00), Some(0));
    assert_eq!(ip_payload_start(0, 0x45), Some(0));
    assert_eq!(ip_payload_start(10, 0x45), None);
}

#[test]
fn fragments_walk_the_payload() {
    for len in [0, 1, FRAGMENT - 1, FRAGMENT, FRAGMENT + 1, 8008, usize::from(u16::MAX)] {
        let (mut offset, mut n) = (0, 0);
        loop {
            let f = fragment(len, offset);
            assert!(f.end - offset <= FRAGMENT);
            assert_eq!(usize::from(f.total_len), IP_HDR + f.end - offset);
            assert_eq!(usize::from(f.flags_offset & 0x1fff) * 8, offset);
            assert_eq!(f.flags_offset & 0x2000 != 0, f.more);
            n += 1;
            offset = f.end;
            if !f.more {
                break;
            }
        }
        assert_eq!(offset, len);
        assert_eq!(n, fragments(len), "{len} bytes");
    }
}

#[test]
fn fold_matches_the_end_around_carry_loop() {
    for acc in [0, 1, 0xffff, 0x1_0000, 0x1_fffe, 0xffff_ffff, 0x1234_5678, 0xfffe_0001] {
        let mut a = acc;
        while a >> 16 != 0 {
            a = (a & 0xffff) + (a >> 16);
        }
        assert_eq!(fold(acc), !(a as u16), "{acc:#x}");
    }
}

#[test]
fn fragment_is_what_the_mtu_leaves_in_8_byte_units() {
    assert_eq!(FRAGMENT, (MTU - IP_HDR) & !7);
}
