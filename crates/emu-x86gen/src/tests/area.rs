//! The layout of a vCPU's area.

use crate::*;

#[test]
fn the_areas_parts_do_not_overlap() {
    const { assert!(area::STATE + size_of::<emu_x86cpu::CpuState>() <= area::REQUEST && area::REQUEST.is_multiple_of(128)) };
    let (tlb, pages, jumps) = (512 * 32, 4 * area::PAGES, 16 * area::JUMPS);
    assert_eq!(area::KERNEL_TLB + tlb, area::KERNEL_PAGES);
    assert_eq!(area::KERNEL_PAGES + pages, area::KERNEL_JUMPS);
    assert_eq!(area::KERNEL_JUMPS + jumps, area::USER);
    assert_eq!(area::USER_TLB + tlb, area::USER_PAGES);
    assert_eq!(area::USER_PAGES + pages, area::USER_JUMPS);
    assert_eq!(area::USER_JUMPS + jumps, area::BOTH_TLB);
    assert_eq!(area::BOTH_TLB + tlb, area::LEN);
    const { assert!(area::REQUEST + 128 <= area::SAVED_FLAGS && area::SAVED_FLAGS + 2 <= area::SPILL) };
    assert_eq!(area::SPILL + 8 * area::SPILL_WORDS, area::STACK_ENTRY[0]);
    const { assert!(area::STACK_ENTRY[1] + 32 <= area::stub::MISS && area::stub::COMPARE + 8 <= area::RUNTIME) };
    assert_eq!(area::TLB_ENTRIES as usize * emu_x86math::ENTRY as usize, tlb);
    assert_eq!(area::USER % 4096, 0, "views are mapped by the page");
    assert_eq!(area::page_offset(u64::MAX) + 4, pages);
    assert_eq!((0..jumps as u64).map(area::jump_offset).max(), Some(jumps - 16 * area::JUMP_WAYS));
}

#[test]
fn an_access_names_the_pages_its_code_may_touch() {
    let mode = |cpl: u32, more: u32| CodeMode(2 | cpl << 2 | more);
    assert_eq!(area::access(mode(3, 0), 8, true, false), 8 | area::ACCESS_WRITE | area::ACCESS_USER);
    assert_eq!(area::access(mode(0, 0), 1, false, true), 1 | area::ACCESS_KERNEL | area::ACCESS_KEPT);
    assert_eq!(area::access(mode(0, CodeMode::USER_PAGES), 16, false, false), 16 | area::ACCESS_KERNEL | area::ACCESS_USER);
}

/// What dropping a page's jumps relies on.
#[test]
fn a_pages_jumps_are_in_entries_of_its_own() {
    for page in [0, 0x1000, 0x7f12_3456_7000, 0xffff_ffff_8123_4000, 0xffff_ffff_ffff_f000] {
        let first = area::jump_offset(page);
        let mut places: Vec<usize> = (0..4096).map(|i| area::jump_offset(page | i)).collect();
        assert!(places.iter().enumerate().all(|(i, at)| *at == first ^ area::jump_offset(i as u64)));
        // Addresses less than 16 bytes apart are in different sets, and those 16 bytes apart in all there are.
        for line in places.chunks(16) {
            assert!((0..16).all(|i| (0..i).all(|j| line[i] != line[j])));
        }
        let mut lines: Vec<usize> = places.iter().copied().step_by(16).collect();
        for all in [&mut places, &mut lines] {
            all.sort_unstable();
            all.dedup();
            assert_eq!(all.len(), area::JUMP_SETS_IN_PAGE);
        }
    }
}
