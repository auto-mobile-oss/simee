//! The arithmetic against what it says, over every value where a range is small and over the
//! edges where it isn't. The proofs in `verify/` are for all of them.

#![allow(clippy::unwrap_used)]

use super::*;

#[test]
fn a_field_holds_exactly_its_range_and_reads_back() {
    for words in -0x3000..0x3000 {
        assert_eq!(branch14(words).is_some(), (-0x2000..0x2000).contains(&words), "{words}");
        if let Some(field) = branch14(words) {
            assert!(field < 1 << 14);
            assert_eq!(unbranch14(field), words);
        }
    }
    for words in (-0x5_0000..0x5_0000).step_by(7).chain([-0x4_0001, -0x4_0000, 0x3_ffff, 0x4_0000]) {
        assert_eq!(branch19(words).is_some(), (-0x4_0000..0x4_0000).contains(&words), "{words}");
        if let Some(field) = branch19(words) {
            assert!(field < 1 << 19);
            assert_eq!(unbranch19(field), words);
        }
    }
    for words in [i32::MIN, -0x200_0001, -0x200_0000, -1, 0, 1, 0x1ff_ffff, 0x200_0000, i32::MAX] {
        assert_eq!(branch26(words).is_some(), (-0x200_0000..0x200_0000).contains(&words), "{words}");
        if let Some(field) = branch26(words) {
            assert!(field < 1 << 26);
            assert_eq!(unbranch26(field), words);
        }
    }
}

#[test]
fn an_empty_slot_passes_no_access_that_uses_it() {
    for slot in 0..PAGES {
        let tag = empty_page(slot);
        for size in [1, 2, 4, 8, 16, 64, 4096] {
            for upper in [0, u64::MAX, tag, !tag] {
                for low in [0, 1, 0x800, 0xfc0, 0xff8, 0xfff] {
                    let address = (upper & !0xf_ffff) | (u64::from(slot) << 12) | low;
                    assert_eq!(page_index(address), slot);
                    assert!(!passes(tag, address, size), "slot {slot}, size {size}, address {address:#x}");
                }
            }
        }
    }
}

#[test]
fn a_page_passes_the_accesses_that_end_in_it() {
    for page in [0, 0x8_0000, 0x4012_7000, 0xffff_ffc0_0801_2000, 0xffff_ffff_ffff_f000u64] {
        for size in [1, 2, 4, 8, 16, 64, 4096] {
            for low in 0..4096u64 {
                assert_eq!(passes(page, page | low, size), low + u64::from(size) <= 4096, "{page:#x} {low:#x} {size}");
            }
            for other in [page ^ 0x10_0000, page ^ (1 << 63), !page & !0xfff] {
                if page_index(other) == page_index(page) {
                    assert!(!passes(page, other | 0xfff, size), "{page:#x} {other:#x} {size}");
                }
            }
        }
    }
}

#[test]
fn no_jump_cache_entry_matches_its_own_empty_address() {
    for entry in 0..JUMPS {
        assert_ne!(jump_index(empty_jump(entry)), entry);
        assert!(jump_index(empty_jump(entry)) < JUMPS);
    }
}
