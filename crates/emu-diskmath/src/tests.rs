use super::*;

#[test]
fn range_end_is_the_bounds_check() {
    assert_eq!(range_end(0, 512, 512), Some(512));
    assert_eq!(range_end(1, 512, 512), None);
    assert_eq!(range_end(512, 0, 512), Some(512));
    assert_eq!(range_end(u64::MAX, 1, u64::MAX), None);
}

#[test]
fn sector_offset_overflows_to_none() {
    assert_eq!(sector_offset(3), Some(1536));
    assert_eq!(sector_offset(u64::MAX / 512 + 1), None);
}

#[test]
fn dwz_segment_checks_flags_then_range() {
    assert_eq!(dwz_segment(8, 8, 0, 0, 0x3f_ffff, 16), Ok((4096, 4096)));
    assert_eq!(dwz_segment(8, 9, 0, 0, 0x3f_ffff, 16), Err(SegError::IoErr));
    assert_eq!(dwz_segment(0, 1, 1, 0, 0x3f_ffff, 16), Err(SegError::Unsupp));
    assert_eq!(dwz_segment(0, 1, 1, 1, 0x3f_ffff, 16), Ok((0, 512)));
    assert_eq!(dwz_segment(0, 9, 0, 0, 8, 16), Err(SegError::IoErr));
    assert_eq!(dwz_segment(u64::MAX, 1, 0, 0, 8, u64::MAX), Err(SegError::IoErr));
    // A capacity no real disk has: the sectors fit, their bytes don't.
    assert_eq!(dwz_segment(u64::MAX / 512, 1, 0, 0, 8, u64::MAX), Err(SegError::IoErr));
}

#[test]
fn pieces_cover_a_range_in_order() {
    let (mut at, end) = (4000u64, 9000u64);
    let mut got = [(0u64, 0u64, 0u64); 3];
    let mut n = 0;
    while let Some(p) = piece(at, end, 4096) {
        assert!(p.start + p.len <= 4096 && p.len > 0 && p.chunk + p.start == at);
        got[n] = (p.chunk, p.start, p.len);
        n += 1;
        at += p.len;
    }
    assert_eq!((at, n), (end, 3));
    assert_eq!(got, [(0, 4000, 96), (4096, 0, 4096), (8192, 0, 808)]);
    assert_eq!(piece(5, 5, 4096), None);
    assert_eq!(piece(0, 5, 0), None);
}

#[test]
fn aligned_interior_stays_inside() {
    assert_eq!(aligned_interior(1000, 10_000, 4096), Some((4096, 8192)));
    assert_eq!(aligned_interior(4096, 8192, 4096), Some((4096, 8192)));
    assert_eq!(aligned_interior(1000, 5000, 4096), None);
    assert_eq!(aligned_interior(100, 200, 4096), None);
    assert_eq!(aligned_interior(u64::MAX - 10, u64::MAX, 4096), None);
    assert_eq!(aligned_interior(0, 10, 0), None);
}
