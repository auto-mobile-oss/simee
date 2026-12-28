//! The properties the Lean proofs of `x86_64.rs` state, on sampled inputs.

extern crate std;
use std::vec::Vec;

use super::*;

const fn seg(offset: u64, filesz: u64, vaddr: u64, memsz: u64, kind: SegmentKind) -> Segment {
    Segment { offset, filesz, vaddr, memsz, kind }
}

/// A library as `readelf -lW` shows an NDK x86-64 one: code, constants, then variables with a `.bss` behind them.
const SEGMENTS: [Segment; 3] = [
    seg(0, 0x1000, 0, 0x1000, SegmentKind::Code),
    seg(0x1000, 0x200, 0x1000, 0x200, SegmentKind::Constant),
    seg(0x2e00, 0x1f0, 0x4e00, 0x400, SegmentKind::Variable),
];

#[test]
fn only_the_machine_asked_for_is_accepted() {
    assert!(header_ok(Machine::X86_64, 2, 1, 1, 3, EM_X86_64));
    assert!(header_ok(Machine::Arm64, 2, 1, 1, 3, EM_AARCH64));
    assert!(!header_ok(Machine::Arm64, 2, 1, 1, 3, EM_X86_64));
    assert!(!header_ok(Machine::X86_64, 2, 1, 1, 3, EM_AARCH64));
    // 32 bits, big-endian, a version 2 file, an executable (2) or a relocatable (1).
    for (class, data, version, kind) in [(1, 1, 1, 3), (2, 2, 1, 3), (2, 1, 2, 3), (2, 1, 1, 2), (2, 1, 1, 1)] {
        assert!(!header_ok(Machine::X86_64, class, data, version, kind, EM_X86_64));
    }
    assert_eq!([62, 183, 3, 40].map(machine_of), [Some(Machine::X86_64), Some(Machine::Arm64), None, None]);
    assert_eq!([Machine::X86_64, Machine::Arm64].map(machine_code), [62, 183]);
}

#[test]
fn the_relocations_of_an_android_library_are_named_and_the_rest_refused() {
    let named: Vec<u32> = (0..64).filter(|&t| kind(t).is_some()).collect();
    assert_eq!(named, [0, 1, 2, 6, 7, 8, 16, 17, 18, 37]);
    assert_eq!(kind(8), Some(RelocKind::Relative));
    assert_eq!(kind(37), Some(RelocKind::Irelative));
    // COPY, R_X86_64_32, _32S, GOTPCREL, TLSDESC: not in a library, or not taken by bionic on x86-64.
    assert!([5, 10, 11, 9, 36].iter().all(|&t| kind(t).is_none()));
    assert!(kind(u32::MAX).is_none());
    assert!(
        [
            RelocKind::Abs64,
            RelocKind::GlobDat,
            RelocKind::JumpSlot,
            RelocKind::DtpMod64,
            RelocKind::DtpOff64,
            RelocKind::TpOff64,
            RelocKind::Pc32
        ]
        .into_iter()
        .all(uses_symbol)
    );
    assert!(![RelocKind::None, RelocKind::Relative, RelocKind::Irelative].into_iter().any(uses_symbol));
}

#[test]
fn info_splits_into_type_and_symbol() {
    assert_eq!((info_type(0x0000_0005_0000_0007), info_symbol(0x0000_0005_0000_0007)), (7, 5));
    assert_eq!((info_type(u64::MAX), info_symbol(u64::MAX)), (u32::MAX, u32::MAX));
    assert_eq!((info_type(8), info_symbol(8)), (8, 0));
}

#[test]
fn a_sum_with_a_signed_addend_is_exact_or_refused() {
    assert_eq!(plus(0x1000, 0x10), Some(0x1010));
    assert_eq!(plus(0x1000, -0x10), Some(0xff0));
    assert_eq!(plus(0x10, -0x11), None, "below 0");
    assert_eq!(plus(0, i64::MIN), None);
    assert_eq!(plus(1 << 63, i64::MIN), Some(0));
    assert_eq!(plus(u64::MAX, 1), None, "past 2^64");
    assert_eq!(plus(u64::MAX - 5, 5), Some(u64::MAX));
    assert_eq!(plus(u64::MAX, i64::MAX), None);
    assert_eq!(plus(u64::MAX, i64::MIN), Some(u64::MAX - (1 << 63)));
}

#[test]
fn a_distance_is_written_only_when_32_bits_hold_it() {
    assert_eq!(pc32(0x2000, 0, 0x1000), Some(0x1000));
    assert_eq!(pc32(0x1000, 0, 0x2000), Some(0xffff_f000), "backwards");
    assert_eq!(pc32(0x2000, -4, 0x2000), Some(0xffff_fffc), "the usual -4 of a call");
    assert_eq!(pc32(0x1000, 0, 0x1000), Some(0));
    // The farthest forward is 2^31 - 1, and the farthest back is -2^31.
    assert_eq!(pc32(0x7fff_ffff, 0, 0), Some(0x7fff_ffff));
    assert_eq!(pc32(0x8000_0000, 0, 0), None);
    assert_eq!(pc32(0, 0, 0x8000_0000), Some(0x8000_0000));
    assert_eq!(pc32(0, 0, 0x8000_0001), None);
    assert_eq!(pc32(u64::MAX, 1, 0), None, "the sum wraps");
    assert_eq!(pc32(0, -1, 0), None);
    // The value read back as a signed distance leads from the place to the target.
    for (target, addend, place) in [(0x4000_0000u64, 8i64, 0x1234_5670u64), (0x10, -3, 0x7000_0000), (u64::MAX - 100, 50, u64::MAX - 90)] {
        if let Some(w) = pc32(target, addend, place) {
            assert_eq!(place.wrapping_add(w as i32 as i64 as u64), target.wrapping_add(addend as u64));
        }
    }
}

#[test]
fn a_thread_local_offset_stays_in_its_block() {
    assert_eq!(dtpoff(0x10, 0, 0x40), Some(0x10));
    assert_eq!(dtpoff(0x10, 8, 0x40), Some(0x18));
    assert_eq!(dtpoff(0x40, 0, 0x40), Some(0x40), "one past the end, as C allows");
    assert_eq!(dtpoff(0x40, 1, 0x40), None);
    assert_eq!(dtpoff(0, -1, 0x40), None);
    assert_eq!(dtpoff(u64::MAX, 1, u64::MAX), None);
}

#[test]
fn a_distance_from_the_thread_pointer_is_negative_and_inside_the_area() {
    // A 0x100 byte area, the module's block at 0xc0 in it, and a variable 0x10 into the block.
    assert_eq!(tpoff(0xc0, 0x100, 0x10, 0), Some(0u64.wrapping_sub(0x30)));
    assert_eq!(tpoff(0xc0, 0x100, 0x10, -0x10), Some(0u64.wrapping_sub(0x40)));
    assert_eq!(tpoff(0xc0, 0x100, 0x40, 0), Some(0), "at the thread pointer");
    assert_eq!(tpoff(0xc0, 0x100, 0x41, 0), None, "above it");
    assert_eq!(tpoff(0, 0x100, 0, 0), Some(0u64.wrapping_sub(0x100)), "the area's first byte");
    assert_eq!(tpoff(0, 0x100, 0, -1), None, "below it");
    assert_eq!(tpoff(u64::MAX, 0x100, 1, 0), None);
    assert_eq!(tpoff(0, u64::MAX, u64::MAX, 0), Some(0));
}

#[test]
fn the_sum_is_exact_whatever_the_order_of_its_steps() {
    // start 0, value 0x10, addend -0x10: the area's first byte, though start + addend alone is below 0.
    assert_eq!(tpoff(0, 0x100, 0x10, -0x10), Some(0u64.wrapping_sub(0x100)));
    assert_eq!(tpoff(0, 0x100, 0x10, -0x11), None, "one below");
    // start + value passes 2^64 but the addend brings it back.
    assert_eq!(tpoff(u64::MAX, u64::MAX, 1, -2), Some(u64::MAX), "one byte below the thread pointer");
    assert_eq!(tpoff(u64::MAX, u64::MAX, 1, 0), None);
    // A negative addend that value can't cover is taken off start.
    assert_eq!(tpoff(0x20, 0x100, 0x10, -0x18), Some(0u64.wrapping_sub(0xe8)));
    assert_eq!(tpoff(0x20, 0x100, 0, i64::MIN), None);
    assert_eq!(tpoff(0, 0x100, 0x7fff_ffff_ffff_ffff, i64::MIN), None);
    assert_eq!(tpoff(0x100, 0x100, u64::MAX, i64::MIN), None, "far above");
    assert_eq!(tpoff(0x100, 0x100, 0x8000_0000_0000_0000, i64::MIN), Some(0), "value cancels i64::MIN, leaving start");
    assert_eq!(tpoff(1, 0x100, 0, 1), Some(0u64.wrapping_sub(0xfe)), "a positive addend");
}

#[test]
fn a_four_byte_write_is_aligned_and_in_a_variable() {
    assert_eq!(slot32(&SEGMENTS, 0x4e00).map(Slot32::at), Some(0x4e00));
    assert_eq!(slot32(&SEGMENTS, 0x51fc).map(Slot32::at), Some(0x51fc), "the last four bytes, which are .bss");
    assert_eq!(slot32(&SEGMENTS, 0x5200), None, "past the segment");
    assert_eq!(slot32(&SEGMENTS, 0x4e02), None, "misaligned");
    assert_eq!(slot32(&SEGMENTS, 0x100), None, "code");
    assert_eq!(slot32(&SEGMENTS, 0x1000), None, "constants");
    assert_eq!(slot32(&SEGMENTS, u64::MAX - 3), None);
    assert_eq!(slot32(&[], 0), None);
}

#[test]
fn a_call_enters_code_at_any_byte_the_file_has() {
    assert_eq!(entry(&SEGMENTS, 0x123).map(Entry::at), Some(0x123), "x86 instructions aren't aligned");
    assert_eq!(entry(&SEGMENTS, 0xfff).map(Entry::at), Some(0xfff));
    assert_eq!(entry(&SEGMENTS, 0x1000), None, "constants");
    assert_eq!(entry(&SEGMENTS, 0x4e00), None, "variables");
    assert_eq!(mapped_entry(&SEGMENTS, 0x7000_0000, 0x7000_0123).map(Entry::at), Some(0x123));
    assert_eq!(mapped_entry(&SEGMENTS, 0x7000_0000, 0x6fff_ffff), None, "below the image");
    // Code the file doesn't have: the zeros after its bytes in a segment with more room than file.
    let tail = [seg(0, 0x10, 0, 0x2000, SegmentKind::Code)];
    assert_eq!((entry(&tail, 0xf).is_some(), entry(&tail, 0x10).is_some()), (true, false));
}
