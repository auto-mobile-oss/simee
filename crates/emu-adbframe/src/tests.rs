use super::*;

#[test]
fn magic() {
    let cnxn = u32::from_le_bytes(*b"CNXN");
    assert!(magic_ok(cnxn, !cnxn));
    assert!(!magic_ok(cnxn, cnxn));
    assert!(magic_ok(0, u32::MAX));
}

#[test]
fn frames() {
    assert_eq!(framed(24, HEADER, 0, 4096), Framing::Complete { end: 24 });
    assert_eq!(framed(23, HEADER, 0, 4096), Framing::Partial);
    assert_eq!(framed(100, HEADER, 76, 4096), Framing::Complete { end: 100 });
    assert_eq!(framed(99, HEADER, 76, 4096), Framing::Partial);
    assert_eq!(framed(1 << 20, HEADER, 4097, 4096), Framing::Refused);
    assert_eq!(framed(10, SHELL_HEADER, 5, u32::MAX), Framing::Complete { end: 10 });
    // A 32-bit usize would overflow at 5 + u32::MAX; u64 doesn't.
    assert_eq!(framed(u32::MAX as u64, SHELL_HEADER, u32::MAX, u32::MAX), Framing::Partial);
    assert_eq!(framed(u64::MAX, u32::MAX, u32::MAX, u32::MAX), Framing::Complete { end: 2 * u32::MAX as u64 });
}

#[test]
fn checksums() {
    let sum = b"host::\0".iter().fold(0u32, |s, &b| sum_byte(s, b));
    assert_eq!(sum, b"host::\0".iter().map(|&b| u32::from(b)).sum::<u32>());
    assert_eq!(sum_byte(u32::MAX, 1), 0, "wraps");
    assert!(checksum_ok(false, 1, 2));
    assert!(checksum_ok(true, 7, 7));
    assert!(!checksum_ok(true, 7, 8));
}
