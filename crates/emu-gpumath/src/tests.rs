use super::*;

#[test]
fn packed_and_padded_scanouts_are_accepted() {
    assert_eq!(scanout_layout(720, 1280, 0), Some(Layout { stride: 2880, len: 2880 * 1280 }));
    assert_eq!(scanout_layout(720, 1280, 3072), Some(Layout { stride: 3072, len: 3072 * 1280 }));
    assert_eq!(scanout_layout(0, 0, 0), Some(Layout { stride: 0, len: 0 }));
    assert_eq!(scanout_layout(MAX_SIDE, MAX_SIDE, 0), Some(Layout { stride: MAX_SIDE * 4, len: MAX_SCANOUT_BYTES }));
}

#[test]
fn guest_numbers_the_host_wont_hold_are_refused() {
    assert_eq!(scanout_layout(720, 1280, 2879), None, "a stride shorter than a row");
    assert_eq!(scanout_layout(MAX_SIDE + 1, 1, 0), None, "too wide");
    assert_eq!(scanout_layout(1, MAX_SIDE + 1, 0), None, "too tall");
    assert_eq!(scanout_layout(u32::MAX, u32::MAX, 0), None, "a packed row overflowing u32");
    assert_eq!(scanout_layout(1, MAX_SIDE, u32::MAX), None, "4 GiB rows");
    assert_eq!(scanout_layout(MAX_SIDE, MAX_SIDE, MAX_SIDE * 4 + 4), None, "past the cap");
}
