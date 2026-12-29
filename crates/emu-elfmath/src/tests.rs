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

fn path() -> Layout<'static> {
    Layout::new(&PATH, FILE).expect("a real library")
}

#[test]
fn a_real_library_is_placed_and_its_tables_and_code_are_found() {
    let l = path();
    assert_eq!(l.span(), 0xc000);
    assert_eq!([5, 6, 4, 7].map(segment_kind), [Some(SegmentKind::Code), Some(SegmentKind::Variable), Some(SegmentKind::Constant), None]);
    // .rela.dyn, .rela.plt, .dynsym and .dynstr, and .dynamic, whose segment the file has elsewhere.
    for (at, size, offset) in
        [(0x598, 0x480, 0x598), (0xa18, 0xc0, 0xa18), (0x2f8, 0xf0, 0x2f8), (0x4d0, 0xc7, 0x4d0), (0x5cc0, 0x1c0, 0x1cc0)]
    {
        assert_eq!(l.part(at, size, 1).map(|p| (p.offset(), p.size())), Some((offset, size)));
    }
    // .data.rel.ro's first word, .got.plt's last, and .bss, which the file doesn't have.
    assert!([0x5b40, 0x5ed0, 0x9ed8].iter().all(|&at| l.slot(at).map(Slot::at) == Some(at)));
    assert_eq!(l.function(0x15b4).map(Function::at), Some(0x15b4), "JNI_OnLoad");
    assert_eq!(l.mapped(0x1_0000_0000, 0x1_0000_15b4).map(Function::at), Some(0x15b4));
    let fill = l.fill(1).map(|f| (f.part().offset(), f.part().size(), f.to()));
    assert_eq!((fill, l.fill(3)), (Some((0x1b40, 0x398, 0x5b40)), None));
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
    // Constants may lie beside code, but not beside variables, whatever is between.
    let constants = |vaddr| seg(0, 0x1000, vaddr, 0x1000, SegmentKind::Constant);
    assert_eq!(plan(&[code, constants(0x1000)], 0x2000), Some(0x4000));
    assert_eq!(plan(&[constants(0), data(0x1000)], 0x2000), None);
    assert_eq!(plan(&[code, constants(0x1000), data(0x2000)], 0x2000), None);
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
    let l = path();
    assert_eq!(l.slot(0x598), None, "a table");
    assert_eq!(l.slot(0x15b0), None, "code");
    assert_eq!(l.slot(0x5b38), None);
    assert!(l.slot(0x5ff8).is_some());
    assert_eq!(l.slot(0x6000), None, "past the segment");
    assert_eq!(l.slot(0x5b44), None, "misaligned");
}

#[test]
fn an_entry_point_is_whole_aligned_code_of_the_image() {
    let l = path();
    assert_eq!((l.function(0x15b6), l.function(0x5b40)), (None, None));
    // Zeros behind the file's code are no instructions.
    let cut = [seg(0, 0x1000, 0, 0x2000, SegmentKind::Code)];
    let l = Layout::new(&cut, 0x1000).expect("a cut library");
    assert_eq!([0xffc, 0x1000, 0x15b4].map(|at| l.function(at).is_some()), [true, false, false]);
    assert_eq!(l.mapped(0x1_0000_0000, 0x15b4), None, "never relocated");
    assert_eq!(l.mapped(0, 0x1_0000_15b4), None, "its low 32 bits are a function's");
}

#[test]
fn no_page_is_for_two_kinds() {
    let l = path();
    let pages = |p: Option<Pages>| p.map(|p| (p.start(), p.size(), p.kind()));
    assert_eq!(pages(l.pages(0)), Some((0, 0x4000, SegmentKind::Code)));
    assert_eq!(pages(l.pages(1)), Some((0x4000, 0x4000, SegmentKind::Variable)));
    // PT_GNU_RELRO as the file has it, longer than its segment.
    assert_eq!(pages(l.sealed(0x5b40, 0x4c0)), Some((0x4000, 0x4000, SegmentKind::Constant)));
    assert_eq!(l.sealed(0, 0x1000), None, "code stays code");
    assert_eq!(l.sealed(0x5b40, 0x4000), None, "into the next segment");
    assert_eq!((l.sealed(0x5b40, 0), l.sealed(u64::MAX, 9), l.sealed(0x5b40, u64::MAX)), (None, None, None));
}

#[test]
fn a_table_is_bytes_of_the_file() {
    let l = path();
    assert_eq!(l.part(0x1b00, 0x41, 1), None, "past its segment");
    assert_eq!(l.part(0x9ed8, 1, 1), None, "the file has none of .bss");
    assert_eq!((l.part(0x598, 8, 0), l.part(0x59c, 8, 8)), (None, None));
    assert_eq!(l.rest(0x1b00, 4).map(|p| (p.offset(), p.size())), Some((0x1b00, 0x40)));
    assert_eq!((l.rest(0x1b40, 4), l.rest(0x1b01, 4)), (None, None));
    let a = l.array(0x5b40, 0x1f).expect("words in a segment");
    assert_eq!((a.count(), a.item(2).map(Item::at), a.item(3)), (3, Some(0x5b50), None));
    assert_eq!((l.array(0x5b44, 8), l.array(0x5ff8, 16)), (None, None));
}

#[test]
fn the_code_to_look_through_and_the_room_behind_it() {
    let l = path();
    let w = l.words(0x15b4, 0x10b).expect("code");
    assert_eq!((w.part().offset(), w.part().size(), w.count()), (0x15b4, 0x108, 0x42));
    assert_eq!((w.site(0x41).map(Site::at), w.site(0x42)), (Some(0x16b8), None));
    assert_eq!((l.words(0x15b6, 4), l.words(0x5b40, 4), l.words(0x1b3c, 8)), (None, None, None));
    let room = |count, each| l.room(0, count, each).map(|r| (r.at(), r.size()));
    assert_eq!((room(0, 68), room(1, 68), room(241, 68)), (Some((0xc000, 0)), Some((0xc000, 0x4000)), Some((0xc000, 0x8000))));
    assert_eq!((room(REACH / 64, 68), room(u64::MAX, 68), room(1, u64::MAX)), (None, None, None));
    let large = [seg(0, 4, 0, LARGEST, SegmentKind::Code)];
    let l = Layout::new(&large, 4).expect("1 GB");
    assert_eq!((l.room(0, 0, 68).is_some(), l.room(0, 1, 68)), (true, None));
    // What counts is how far the first instruction that branches is: 0x4000 of the reach are the room's own.
    let near = LARGEST - (REACH - 0x4000);
    assert_eq!(l.room(near, 1, 68).map(|r| (r.at(), r.size())), Some((LARGEST, 0x4000)));
    assert_eq!((l.room(near - 4, 1, 68), l.room(near, 241, 68), l.room(LARGEST + 4, 1, 68)), (None, None, None));
    assert!(Layout::new(&[seg(0, 4, 0, LARGEST + 1, SegmentKind::Code)], 4).is_none());
}

#[test]
fn thread_local_variables_start_from_bytes_of_the_file() {
    let l = path();
    let t = l.template(0x5b40, 0x20, 0x31, 64).expect("a template");
    assert_eq!((t.part().offset(), t.part().size(), t.size(), t.align()), (0x1b40, 0x20, 0x31, 64));
    assert_eq!(l.template(0x5b40, 0, 8, 0).map(Template::align), Some(1));
    assert!([3, 24, 2 * PAGE, u64::MAX].iter().all(|&a| l.template(0, 8, 8, a).is_none()), "alignments that are none");
    assert_eq!((l.template(0x5b48, 8, 8, 16), l.template(0x5b40, 9, 8, 8), l.template(0x5b40, 8, u64::MAX, 8)), (None, None, None));
}

#[test]
fn numbers_and_symbol_counts_are_read_only_where_they_are() {
    let b = [1, 2, 3, 4, 5, 6, 7, 0x88, 9];
    assert_eq!((u32_at(&b, 0), u32_at(&b, 5), u32_at(&b, 6)), (Some(0x0403_0201), Some(0x0988_0706), None));
    assert_eq!((u64_at(&b, 0), u64_at(&b, 1), u64_at(&b, 2)), (Some(0x8807_0605_0403_0201), Some(0x0988_0706_0504_0302), None));
    assert_eq!((u32_at(&b, u64::MAX), u64_at(&b, u64::MAX - 3)), (None, None));
    let words = |w: &[u32]| w.iter().flat_map(|w| w.to_le_bytes()).collect::<Vec<u8>>();
    assert_eq!((hash_symbols(&words(&[1, 5])), hash_symbols(&words(&[1]))), (Some(5), None));
    // Two buckets, symbols from 3, one bloom word: chains start at 3 and 5, the last ends at 6.
    let gnu = [2, 3, 1, 0, 0, 0, 3, 5, 2, 1, 4, 7, 0];
    assert_eq!(gnu_symbols(&words(&gnu)), Some(7));
    assert_eq!(gnu_symbols(&words(&gnu[..11])), None, "a chain that doesn't end");
    assert_eq!(gnu_symbols(&words(&[1, 9, 0, 0, 0])), Some(9), "no symbol is defined");
    assert_eq!(gnu_symbols(&words(&[u32::MAX, 0, u32::MAX, 0, 0])), None);
    assert_eq!(gnu_symbols(&words(&[1, u32::MAX, 0, 0, u32::MAX, 1])), None);
    assert!(strings_end(b"\0a\0") && !strings_end(b"\0a") && !strings_end(b""));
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
fn instructions_that_are_not_the_hosts_are_named() {
    assert_eq!(foreign(0xd53b_d053), Some(Foreign::Read(19)));
    assert_eq!((foreign(0xd51b_d040), foreign(0xd51b_d05f)), (Some(Foreign::Write), Some(Foreign::Write)));
    assert_eq!((foreign(0xd400_0001), foreign(0xd41f_ffe1)), (Some(Foreign::Call), Some(Foreign::Call)));
    // mrs x9, CTR_EL0 and mrs x30, CTR_EL0.
    assert_eq!((foreign(0xd53b_0029), foreign(0xd53b_003e)), (Some(Foreign::Caches(9)), Some(Foreign::Caches(30))));
    // hvc, brk, mrs xzr, msr TPIDRRO_EL0, ret, mrs x31, CTR_EL0, mrs x0, DCZID_EL0.
    assert!(
        [0xd53b_003f, 0xd53b_00e0, 0xd400_0002, 0xd420_0000, 0xd53b_d05f, 0xd51b_d060, 0xd65f_03c0].iter().all(|&w| foreign(w).is_none())
    );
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

#[test]
fn arguments_are_read_one_by_one() {
    let sizes = |s: &str| {
        let mut r = Reader::start();
        let all: std::vec::Vec<u64> = s.bytes().skip(1).filter_map(|c| r.step(c)).collect();
        r.closed().then_some(all)
    };
    assert_eq!(sizes("(ZBCSIJFD[ILa/B;[[Lc/D;)V"), Some(std::vec![1, 1, 2, 2, 4, 8, 4, 8, 8, 8, 8]));
    assert_eq!((sizes("()I"), sizes("(I"), sizes("([)V"), sizes("(La)V")), (Some(std::vec![]), None, None, None));
}

#[test]
fn packed_as_apple_does() {
    let mut end = 0;
    let places = [1, 1, 2, 2, 4, 8, 4, 8].map(|size| {
        let at = packed(end, size).unwrap_or(99) * size;
        end = at + size;
        at
    });
    assert_eq!(places, [0, 1, 2, 4, 8, 16, 24, 32]);
    assert_eq!((packed(0, 0), packed(u64::MAX, 8)), (None, None));
}

/// `n` as signed LEB128.
fn leb(n: i64, to: &mut std::vec::Vec<u8>) {
    let mut n = n;
    loop {
        let (byte, rest) = (n as u8 & 127, n >> 7);
        if rest == 0 && byte < 64 || rest == -1 && byte >= 64 {
            return to.push(byte);
        }
        to.push(byte | 128);
        n = rest;
    }
}

#[test]
fn androids_packed_relocations_come_one_by_one() {
    let table = |numbers: &[i64]| {
        let mut t = std::vec::Vec::from(*b"APS2");
        numbers.iter().for_each(|&n| leb(n, &mut t));
        t
    };
    let read = |t: &[u8]| {
        let mut w = PackedWalk::start(t, 100)?;
        let mut all = std::vec::Vec::new();
        while w.left() != 0 {
            all.push(w.next(t).map(|r| (r.at, r.info, r.addend as i64))?);
        }
        Some(all)
    };
    // Three that share step and kind, with an addend each; an empty group; two with nothing shared and no addends; one
    // that shares its addend, which adds to the last, now 0.
    let numbers = [6, 0x1000, 3, 2 | 1 | 8, 8, 1027, 0x4000, 16, -32, 0, 0, 2, 0, 0x100, 1 << 32 | 1025, -8, 257, 1, 4 | 8, -5, 8, 1027];
    let t = table(&numbers);
    let expected = [
        (0x1008, 1027, 0x4000),
        (0x1010, 1027, 0x4010),
        (0x1018, 1027, 0x3ff0),
        (0x1118, 1 << 32 | 1025, 0),
        (0x1110, 257, 0),
        (0x1118, 1027, -5),
    ];
    assert_eq!(read(&t).as_deref(), Some(&expected[..]));
    for short in 0..t.len() {
        assert_eq!(read(&t[..short]), None, "{short} bytes");
    }
    assert_eq!(PackedWalk::start(&t, 5), None, "more than there is room for");
    assert_eq!(read(&table(&[-1, 0])), None, "2^64 - 1 of them");
    let mut long = std::vec::Vec::from(*b"APS2");
    long.extend([255; 10]);
    assert_eq!(read(&long), None, "a number that doesn't end");
    assert_eq!(read(&table(&[0, 0])), Some(std::vec![]));
}
