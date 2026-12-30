use super::*;

#[test]
fn constants_match_their_formulas() {
    assert_eq!(MAX_TRANSFER, MAX_BUFFERS as u64 * PAGE);
    assert_eq!(CB_SIZES, CB_PTRS + 8 * MAX_BUFFERS as u64);
    assert_eq!(CB_END, CB_SIZES + 4 * MAX_BUFFERS as u64);
    const { assert!(CB_END <= PAGE, "the command page is one page") };
    const { assert!(MAX_TRANSFER <= i32::MAX as u64, "byte counts fit the i32 the device reports") };
}

#[test]
fn page_fits_refuses_a_wrapping_page() {
    assert!(page_fits(0));
    assert!(page_fits(u64::MAX - CB_END));
    assert!(!page_fits(u64::MAX - CB_END + 1));
    assert!(!page_fits(u64::MAX));
}

#[test]
fn buffer_count_caps() {
    assert_eq!(buffer_count(0), 0);
    assert_eq!(buffer_count(3), 3);
    assert_eq!(buffer_count(336), 336);
    assert_eq!(buffer_count(u32::MAX), MAX_BUFFERS);
}

#[test]
fn add_transfer_refuses_past_the_cap() {
    assert_eq!(add_transfer(0, 4096), Some(4096));
    assert_eq!(add_transfer(MAX_TRANSFER - 1, 1), Some(MAX_TRANSFER));
    assert_eq!(add_transfer(MAX_TRANSFER, 1), None);
    assert_eq!(add_transfer(0, u32::MAX), None, "one 4 GiB buffer");
    assert_eq!(add_transfer(u64::MAX, 0), None);
    let mut total = Some(0);
    for _ in 0..MAX_BUFFERS {
        total = total.and_then(|t| add_transfer(t, PAGE as u32));
    }
    assert_eq!(total, Some(MAX_TRANSFER), "336 full pages is the most a real command moves");
}

#[test]
fn offset_and_split() {
    assert_eq!(offset(10, 5), Some(15));
    assert_eq!(offset(u64::MAX - 5, 5), Some(u64::MAX));
    assert_eq!(offset(u64::MAX - 4, 5), None);
    assert_eq!(split(3, 10), (3, 0));
    assert_eq!(split(10, 10), (10, 0));
    assert_eq!(split(13, 10), (10, 3));
}

#[test]
fn signals() {
    assert_eq!(signal_batch(100, 3), 3);
    assert_eq!(signal_batch(2, 30), 2);
    assert_eq!(signal_batch(u32::MAX, u64::MAX), MAX_SIGNALED);
    assert_eq!(signal_slot(0x1000, 0), Some(0x1000));
    assert_eq!(signal_slot(0x1000, 63), Some(0x1000 + 8 * 63));
    assert_eq!(signal_slot(0x1000, 64), None);
    assert_eq!(signal_slot(u64::MAX - 8, 0), Some(u64::MAX - 8));
    assert_eq!(signal_slot(u64::MAX - 7, 0), None, "the entry would wrap");
}

#[test]
fn length_prefixed_frames() {
    assert_eq!(length_prefixed(4, 0, 10), Frame::Complete { end: 4 });
    assert_eq!(length_prefixed(9, 5, 10), Frame::Complete { end: 9 });
    assert_eq!(length_prefixed(8, 5, 10), Frame::Partial);
    assert_eq!(length_prefixed(1000, 11, 10), Frame::Refused);
    assert_eq!(length_prefixed(0, u32::MAX, u32::MAX), Frame::Partial);
    // A negative i32 prefix read as u32 is over any limit that fits an i32.
    assert_eq!(length_prefixed(100, (-1i32) as u32, 4096), Frame::Refused);
}

#[test]
fn hex4_parses_exactly_four_hex_digits() {
    assert_eq!(hex4(b'0', b'0', b'0', b'0'), Some(0));
    assert_eq!(hex4(b'0', b'0', b'1', b'7'), Some(0x17));
    assert_eq!(hex4(b'f', b'F', b'a', b'9'), Some(0xffa9));
    assert_eq!(hex4(b'+', b'f', b'f', b'f'), None, "from_str_radix would take a sign");
    assert_eq!(hex4(b'z', b'z', b'1', b'2'), None);
    assert_eq!(hex4(b'0', b'0', b'0', b' '), None);
    for b in 0..=255u8 {
        let want = (b as char).to_digit(16).unwrap_or(16);
        assert_eq!(hex_value(b), want, "{b}");
    }
}
