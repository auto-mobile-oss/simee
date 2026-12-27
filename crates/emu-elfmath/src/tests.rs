//! The properties the Lean proofs state, on sampled inputs and one real library.

extern crate std;
use std::vec::Vec;

use super::*;

const fn seg(offset: u64, filesz: u64, vaddr: u64, memsz: u64, kind: SegmentKind) -> Segment {
    Segment { offset, filesz, vaddr, memsz, kind }
}

/// `libandroidx.graphics.path.so` (arm64) as `llvm-readelf -lW` shows it.
const FILE: u64 = 9952;
const PATH: [Segment; 3] = [
    seg(0, 0x1b40, 0, 0x1b40, SegmentKind::Code),
    seg(0x1b40, 0x398, 0x5b40, 0x4c0, SegmentKind::Variable),
    seg(0x1ed8, 0, 0x9ed8, 0x10, SegmentKind::Variable),
];

#[test]
fn a_real_library_is_placed_and_its_tables_and_code_are_found() {
    assert_eq!(plan(&PATH, FILE), Some(0xc000));
    assert_eq!([5, 6, 4, 7].map(segment_kind), [Some(SegmentKind::Code), Some(SegmentKind::Variable), Some(SegmentKind::Constant), None]);
    // .rela.dyn, .rela.plt, .dynsym and .dynstr.
    for (at, len) in [(0x598, 0x480), (0xa18, 0xc0), (0x2f8, 0xf0), (0x4d0, 0xc7)] {
        assert!(table(&PATH, at, len));
    }
    // .data.rel.ro's first word, .got.plt's last, and .bss, which the file doesn't have.
    assert!([0x5b40, 0x5ed0, 0x9ed8].iter().all(|&at| writes(&PATH, at)));
    // JNI_OnLoad is symbol 9.
    assert_eq!(symbol(&PATH, 0x2f8, 9), Some(0x3d0));
    assert_eq!(entry(&PATH, 0x1_0000_0000, 0x1_0000_15b4), Some(0x15b4));
    assert_eq!(name(&PATH, 0x4d0, 0xc7, 0xc6), Some(0x596));
    assert_eq!(name(&PATH, 0x4d0, 0xc7, 0xc7), None);
}

#[test]
fn an_image_that_cannot_be_mapped_is_refused() {
    let code = seg(0, 0x1000, 0, 0x1000, SegmentKind::Code);
    let data = |vaddr| seg(0x1000, 0x1000, vaddr, 0x1000, SegmentKind::Variable);
    assert_eq!(plan(&[], 0), None);
    assert_eq!(plan(&[code, data(0x4000)], 0x2000), Some(0x8000));
    // Built for 4 KB pages: code and variables share a 16 KB one, where the later protection would win.
    assert_eq!(plan(&[code, data(0x1000)], 0x2000), None);
    assert_eq!(plan(&[code, data(0x3000)], 0x2000), None);
    // One kind may share a page, but not overlap.
    assert_eq!(plan(&[data(0), data(0x1000)], 0x2000), Some(0x4000));
    assert_eq!(plan(&[data(0), data(0xfff)], 0x2000), None);
    assert_eq!(plan(&[data(0x4000), code], 0x2000), None, "out of order");
    assert_eq!(plan(&[code, data(0x4000)], 0x1fff), None, "past the file");
    assert_eq!(plan(&[seg(0, 2, 0, 1, SegmentKind::Constant)], 9), None, "more bytes than room");
    assert_eq!(plan(&[seg(u64::MAX, 1, 0, 1, SegmentKind::Constant)], u64::MAX), None);
    assert_eq!(plan(&[seg(0, 1, u64::MAX, 1, SegmentKind::Constant)], 9), None);
    assert_eq!(plan(&[seg(0, 1, MAX_IMAGE - 1, 1, SegmentKind::Constant)], 9), Some(MAX_IMAGE));
}

/// A range whose end passes 2^64 looks small once added up: 2^64 - 16 and 32 make 16.
#[test]
fn a_range_that_wraps_is_in_nothing() {
    assert!(!fits(u64::MAX - 15, 32, 0xc000));
    assert_eq!(kind_at(&PATH, u64::MAX - 15, 32), None);
    assert_eq!(kind_at(&PATH, 8, u64::MAX - 3), None);
}

#[test]
fn a_relocation_writes_only_variables() {
    assert!(!writes(&PATH, 0x598), "a table that was already checked");
    assert!(!writes(&PATH, 0x15b4), "code");
    assert!(!writes(&PATH, 0x5b3f));
    assert!(writes(&PATH, 0x5ff8));
    assert!(!writes(&PATH, 0x5ffc), "half of it past the segment");
    assert!(!table(&PATH, 0x5cc0, 0x1c0), "a table in a segment that is written");
}

#[test]
fn an_entry_point_is_whole_aligned_code_of_the_image() {
    assert!(!code(&PATH, 0x15b6));
    assert!(!code(&PATH, 0x5b40));
    assert_eq!(entry(&PATH, 0x1_0000_0000, 0x15b4), None, "never relocated");
    assert_eq!(entry(&PATH, 0, 0x1_0000_15b4), None, "its low 32 bits are a function's");
}

fn addresses(words: &[u64]) -> Option<Vec<u64>> {
    let (mut walk, mut out) = (RelrWalk::start(), Vec::new());
    for &w in words {
        if !walk.word(w) {
            return None;
        }
        while let Some(a) = walk.address() {
            out.push(a);
        }
    }
    Some(out)
}

#[test]
fn a_relr_table_gives_its_addresses() {
    assert_eq!(addresses(&[]), Some(Vec::new()));
    assert_eq!(addresses(&[0x5b40, 0b1011, 0b11]), Some(std::vec![0x5b40, 0x5b48, 0x5b58, 0x5b48 + 504]));
    let all = addresses(&[0x100, u64::MAX]).unwrap_or_default();
    assert_eq!((all.len(), all.last()), (64, Some(&(0x100 + 63 * 8))));
    assert_eq!(addresses(&[3]), None, "a bitmap with no address before it");
    assert_eq!(addresses(&[MAX_IMAGE + 2]), None);
    assert_eq!(addresses(&[MAX_IMAGE, 1, 1]), None);
}

#[test]
fn a_branch_lands_on_its_target() {
    let far = 1 << 27;
    for from in [0, 4, far, 0x1_0000_0000] {
        for to in [0, 4, far - 4, far, 0x1_0000_0000 - far, 0x1_0000_0000 + far - 4, 0x1_0000_0000 + far] {
            let near = if to >= from { to - from < far } else { from - to <= far };
            assert_eq!(branch(from, to).is_some(), near, "{from:#x} {to:#x}");
            if let Some(w) = branch(from, to) {
                assert_eq!(branch_target(from, w), Some(to));
            }
        }
    }
    assert_eq!(branch(0x1000, 0x1008), Some(0x1400_0002));
    assert_eq!(branch(0x1008, 0x1000), Some(0x17ff_fffe));
    assert_eq!((branch(2, 4), branch(4, 6)), (None, None));
    assert_eq!(branch_target(0x1000, 0x9400_0002), None, "bl");
}

#[test]
fn thread_pointer_reads_are_found() {
    // From the real library's text.
    assert_eq!((thread_pointer_read(0xd53b_d053), thread_pointer_read(0xd53b_d054)), (Some(19), Some(20)));
    assert_eq!(thread_pointer_read(0xd53b_d05e), Some(30));
    // `mrs xzr, TPIDR_EL0`: as `and x31, ..`, its replacement would set the stack pointer.
    assert_eq!(thread_pointer_read(0xd53b_d05f), None);
    assert_eq!((thread_pointer_read(0xd53b_d03f), thread_pointer_read(0xd53b_d060), thread_pointer_read(0)), (None, None, None));
}

#[test]
fn a_signature_says_what_goes_in_registers() {
    let count = |s: &str| arguments(s.as_bytes()).map(|a| (a.general, a.floating));
    assert_eq!(count("()V"), Some((0, 0)));
    assert_eq!(count("([FI[FFF)I"), Some((3, 2)));
    assert_eq!(count("(Landroid/graphics/Path;IF)J"), Some((2, 1)));
    assert_eq!(count("([[Ljava/lang/String;ZBCSJD)V"), Some((6, 1)));
    for bad in ["", "V", "(", "(I", "(L", "(Ljava/lang/String", "([", "([)V", "(V)V", "([", "(!)V"] {
        assert_eq!(count(bad), None, "{bad}");
    }
    assert!(in_registers(b"(IIIIII)V", 2) && !in_registers(b"(IIIIIII)V", 2));
    assert!(in_registers(b"(FFFFFFFF)V", 2) && !in_registers(b"(FFFFFFFFF)V", 2));
    assert!(!in_registers(b"()V", 9) && !in_registers(b"(", 0));
}
