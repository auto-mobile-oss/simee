//! The layout of a vCPU's area.

use crate::*;

#[test]
fn the_areas_parts_do_not_overlap() {
    const { assert!(area::STATE + size_of::<emu_x86cpu::CpuState>() <= area::REQUEST) };
    let (tlb, jumps) = (512 * 32, 1024 * 16);
    assert_eq!(area::KERNEL_TLB + tlb, area::KERNEL_PAGES);
    assert_eq!(area::KERNEL_JUMPS + jumps, area::USER);
    assert_eq!(area::USER_TLB + tlb, area::USER_PAGES);
    assert_eq!(area::USER_JUMPS + jumps, area::BOTH_TLB);
    assert_eq!(area::BOTH_TLB + tlb, area::LEN);
    const { assert!(area::REQUEST + 4 <= area::SAVED_FLAGS && area::SAVED_FLAGS + 2 <= area::SPILL) };
    assert_eq!(area::SPILL + 8 * area::SPILL_WORDS, area::STACK_ENTRY[0]);
    const { assert!(area::STACK_ENTRY[1] + 32 <= area::stub::MISS && area::stub::LEAVE + 8 <= area::RUNTIME) };
    assert_eq!(area::TLB_ENTRIES as usize * emu_x86math::ENTRY as usize, tlb);
    assert_eq!(area::USER % 4096, 0, "views are mapped by the page");
    assert_eq!(area::page_offset(u64::MAX), 4092);
    assert_eq!(area::jump_offset(0x3fff) + 16, jumps);
}

#[test]
fn an_access_names_the_pages_its_code_may_touch() {
    let mode = |cpl: u32, more: u32| CodeMode(2 | cpl << 2 | more);
    assert_eq!(area::access(mode(3, 0), 8, true, false), 8 | area::ACCESS_WRITE | area::ACCESS_USER);
    assert_eq!(area::access(mode(0, 0), 1, false, true), 1 | area::ACCESS_KERNEL | area::ACCESS_KEPT);
    assert_eq!(area::access(mode(0, CodeMode::USER_PAGES), 16, false, false), 16 | area::ACCESS_KERNEL | area::ACCESS_USER);
}
