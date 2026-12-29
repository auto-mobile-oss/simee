use super::*;

#[test]
fn bounds() {
    assert!(fits_file(0, 0x1000, 0x1000));
    assert!(!fits_file(1, 0x1000, 0x1000));
    assert!(!fits_file(u64::MAX, 2, u64::MAX), "would wrap");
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
