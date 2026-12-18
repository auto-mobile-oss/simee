use super::*;

#[test]
fn regions() {
    assert!(region_ok(0, 0x1000, 0x7f00_0000_0000));
    assert!(!region_ok(0, 0, 0x1000), "empty");
    assert!(!region_ok(u64::MAX - 0xfff, 0x1000, 0), "guest range wraps");
    assert!(!region_ok(0, 0x1000, u64::MAX), "frontend range wraps");
    assert!(region_ok(u64::MAX - 0x1000, 0x1000, 0));
}

#[test]
fn translate_takes_whole_ranges_only() {
    let (gpa, size, uaddr) = (0x4000_0000, 0x10_0000, 0x7f00_0000_0000);
    assert_eq!(translate(gpa, size, uaddr, uaddr, 16), Some(gpa));
    assert_eq!(translate(gpa, size, uaddr, uaddr + 0x1000, 0x100), Some(gpa + 0x1000));
    assert_eq!(translate(gpa, size, uaddr, uaddr + size - 16, 16), Some(gpa + size - 16), "ends at the region's end");
    assert_eq!(translate(gpa, size, uaddr, uaddr + size - 15, 16), None, "straddles the end");
    assert_eq!(translate(gpa, size, uaddr, uaddr + size, 0), Some(gpa + size));
    assert_eq!(translate(gpa, size, uaddr, uaddr - 1, 16), None, "before the region");
    assert_eq!(translate(u64::MAX - 8, 0x100, 0, 0x10, 1), None, "guest address wraps");
    assert_eq!(translate(u64::MAX - 0x20, 0x100, 0, 0x10, 0x20), None, "guest range wraps");
    assert_eq!(translate(0, u64::MAX, 1, u64::MAX, 2), None);
}

#[test]
fn ring_sizes() {
    assert_eq!(ring_lens(256), RingLens { desc: 4096, avail: 518, used: 2054 });
    assert_eq!(ring_lens(u16::MAX), RingLens { desc: 16 * 65535, avail: 6 + 2 * 65535, used: 6 + 8 * 65535 });
    assert_eq!(ring_lens(0), RingLens { desc: 0, avail: 6, used: 6 });
}

#[test]
fn bounds() {
    assert!(fits_file(0, 0x1000, 0x1000));
    assert!(!fits_file(1, 0x1000, 0x1000));
    assert!(!fits_file(u64::MAX, 2, u64::MAX), "would wrap");
    assert!(access(252, 4, 256));
    assert!(!access(253, 4, 256));
    assert!(!access(u64::MAX - 1, 4, 256));
}

#[test]
fn covered_spans() {
    // RAM below 4 GiB at fd offset 0, the rest from 4 GiB at fd offset 3.5 GiB.
    let (g, n, o) = (0x1_0000_0000, 0x4000_0000, 0xe000_0000);
    assert!(covered(g, n, o, g, n, o));
    assert!(covered(g, n, o, g + 0x1000, 0x1000, o + 0x1000));
    assert!(!covered(g, n, o, g + 0x1000, 0x1000, o), "another file offset");
    assert!(!covered(g, n, o, g + n - 0x1000, 0x2000, o + n - 0x1000), "runs past the span");
    assert!(!covered(g, n, o, g - 1, 2, o - 1), "starts before");
    assert!(!covered(g, n, o, g + 1, u64::MAX, o + 1));
}

#[test]
fn rounding() {
    assert_eq!(round_up(0, 4096), Some(0));
    assert_eq!(round_up(1, 4096), Some(4096));
    assert_eq!(round_up(4096, 4096), Some(4096));
    assert_eq!(round_up(16385, 16384), Some(32768));
    assert_eq!(round_up(u64::MAX, 4096), None);
    assert_eq!(round_up(u64::MAX - 4095, 4096), Some(u64::MAX - 4095));
    assert_eq!(round_up(5, 0), None);
    for x in [0u64, 1, 4095, 4096, 4097, 1 << 40] {
        assert_eq!(round_up(x, 4096), x.checked_next_multiple_of(4096));
    }
}
