//! What the area's tables may not keep: pieces of large pages, the jumps into them, and entries that a miss was filled with.
#![cfg(all(target_os = "linux", target_arch = "x86_64"))]

mod rig;

use std::cell::RefCell;

use emu_x86cache::{Block, BlockId, PageId};
use emu_x86cpu::CodeMode;
use emu_x86gen::{Key, Point, area};
use emu_x86walk::tlb::{Entry, Flush, answers, drops};
use emu_x86walk::{Access, By, Operation, Size};
use rig::*;
use simee_emu_x86run::{Area, Blocks, Left};

const VA: u64 = 0x7f12_3456_7000;
/// A kernel's map of all memory, its text and a program.
const AREAS: [u64; 3] = [0xffff_8880_0000_0000, 0xffff_ffff_8000_0000, 0x5500_0000_0000];

fn random(seed: u64) -> impl FnMut(u64) -> u64 {
    let mut state = seed;
    move |n| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 11) % n
    }
}

/// The page that a load from `va` reaches, if any.
fn reached(rig: &mut Rig, load: Block, va: u64) -> Option<u64> {
    rig.area.state().gpr[1] = va;
    match rig.run(load) {
        Left::Interpret => Some(rig.area.registers().gpr[0] >> 16),
        Left::Miss { .. } => None,
        left => panic!("{left:?}"),
    }
}

/// Pieces of hundreds of pages of 2 MiB and 1 GiB, more than the tables hold, so that they come and go: an invalidation finds all that are
/// left of the one it is for, wherever they are, and nothing else.
#[test]
fn an_invalidation_finds_every_piece_among_hundreds_of_large_pages() {
    let mut rig = Rig::new();
    let (user, kernel) = (load(&mut rig, USER), load(&mut rig, KERNEL));
    let mut next = random(0x1234_5678_9abc_def1);
    let (mut gone, mut stayed) = (0, 0);
    for round in 0..150 {
        let mut pieces = Vec::new();
        for _ in 0..200 {
            // The pages of 1 GiB begin 16 GiB further up, which is past the end for the kernel's text.
            let (size, base) = if next(4) == 0 {
                (Size::Huge, AREAS[2 * next(2) as usize] + ((16 + next(4)) << 30))
            } else {
                (Size::Large, AREAS[next(3) as usize] + (next(300) << 21))
            };
            let supervisor = base >> 63 != 0;
            for _ in 0..1 + next(4) {
                let va = base + (next(512) << 12);
                let frame = (va >> 12) % 512 + 512 * next(7);
                // The rig wants a page of 1 GiB to begin at 0.
                let frame = if size == Size::Huge { (va >> 12) % 512 } else { frame };
                rig.insert(va, frame, 0, Kind { user: !supervisor, writable: true, global: supervisor && next(2) == 0, size });
                pieces.push((va, size));
            }
        }
        for _ in 0..10 {
            let (at, size) = pieces[next(pieces.len() as u64) as usize];
            let mask = emu_x86walk::offset_mask(size);
            // Any address in it will do.
            let va = at & !mask | next(mask + 1);
            let load = |va: u64| if va >> 63 != 0 { kernel } else { user };
            let others: Vec<_> = pieces.iter().filter(|(p, _)| (p ^ va) & !mask != 0).map(|(p, _)| *p).step_by(29).collect();
            let before: Vec<_> = others.iter().map(|p| reached(&mut rig, load(*p), *p)).collect();
            rig.area.flush(Flush::Page { va, pcid: 0 });
            for (piece, _) in pieces.iter().filter(|(p, _)| (p ^ va) & !mask == 0) {
                assert_eq!(reached(&mut rig, load(*piece), *piece), None, "round {round}: {piece:#x} after an invalidation of {va:#x}");
                gone += 1;
            }
            for (piece, was) in others.iter().zip(before) {
                assert_eq!(reached(&mut rig, load(*piece), *piece), was, "round {round}: {piece:#x} after an invalidation of {va:#x}");
                stayed += usize::from(was.is_some());
            }
        }
    }
    assert!(gone > 1_500 && stayed > 5_000, "{gone} {stayed}");
}

/// Every slot of the second table is used, and an invalidation finds each way of a set.
#[test]
fn as_many_pages_as_the_second_table_holds_are_found_until_they_are_invalidated() {
    const PAGES: u64 = 8192;
    let mut rig = Rig::new();
    let (user, kernel) = (load(&mut rig, USER), load(&mut rig, KERNEL));
    let supervisor = Kind { user: false, ..USER_PAGE };
    for (load, base, kind) in
        [(user, 0x7f00_0000_0000, USER_PAGE), (kernel, 0xffff_8880_0000_0000, supervisor), (kernel, 0xffff_8880_0000_0000, KERNEL_PAGE)]
    {
        for pcid in [0, 5] {
            rig.area.flush(Flush::All);
            rig.area.select(pcid);
            let va = |page: u64| base + (page << 12);
            for page in 0..PAGES {
                rig.insert(va(page), page % 4096, pcid, kind);
            }
            for page in 0..PAGES {
                assert_eq!(reached(&mut rig, load, va(page)), Some(page % 4096), "{page:#x} of {kind:?}");
            }
            // The four pages of one set, in one order and in the other.
            for (n, set) in [0u64, 1, 1023, 1024, 2047].into_iter().enumerate() {
                for i in 0..4u64 {
                    let page = |i: u64| set + 2048 * if n % 2 == 0 { i } else { 3 - i };
                    rig.area.flush(Flush::Page { va: va(page(i)), pcid });
                    for other in 0..4 {
                        let there = (other > i).then_some(page(other) % 4096);
                        assert_eq!(reached(&mut rig, load, va(page(other))), there, "{other} of set {set}, after {i}");
                    }
                }
            }
            // A CR3 load that flushes, wherever they are.
            rig.area.flush(if pcid == 0 { Flush::NotGlobal } else { Flush::Pcid(pcid) });
            for page in (0..PAGES).filter(|p| ![0, 1, 1023, 1024, 2047].contains(&(p % 2048))) {
                assert_eq!(reached(&mut rig, load, va(page)), kind.global.then_some(page % 4096), "{page:#x} of {kind:?}");
            }
        }
    }
}

/// All pieces of one, whatever its process's entries are turned by, and none of its neighbors'.
#[test]
fn an_invalidation_finds_every_piece_of_a_large_page_under_every_space() {
    let mut rig = Rig::new();
    let load = load(&mut rig, USER);
    let large = Kind { size: Size::Large, ..USER_PAGE };
    for round in 0..40u64 {
        let base = 0x7f00_0000_0000 + ((round % 5) << 21);
        for page in 0..3 * 512 {
            rig.insert(base + (page << 12), page, 0, large);
        }
        rig.area.flush(Flush::Page { va: base + ((512 + 13 * round) << 12) + 0x123, pcid: 0 });
        for page in 0..3 * 512 {
            let there = (page / 512 != 1).then_some(page);
            assert_eq!(reached(&mut rig, load, base + (page << 12)), there, "{page:#x} in round {round}");
        }
        // Another space.
        rig.area.flush(Flush::Pcid(0));
    }
}

fn jump_to_rcx(rig: &mut Rig, mode: CodeMode) -> Block {
    let mut code = code!("mov r11, rcx", "mov r10d, 0x77777777", "jmp qword ptr gs:[{S}]"; S = area::stub::INDIRECT).to_vec();
    put_word(&mut code, mode.0);
    rig.simple(mode, &code)
}

/// Random pages with code and invalidations against a list that follows `emu_x86walk::tlb` to the letter: a jump that finds a block goes to a
/// page the list still has.
#[test]
fn no_jump_goes_to_a_page_that_an_invalidation_dropped() {
    let mut rig = Rig::new();
    let jumps = [KERNEL, USER].map(|mode| jump_to_rcx(&mut rig, mode));
    let end = rig.simple(KERNEL, code!("call qword ptr gs:[{S}]"; S = area::stub::INTERPRET));
    // Entries are for the code memory it runs from.
    assert_eq!(rig.run(jumps[0]), Left::NoBlock { from: None });
    let mut next = random(0x9abc_def1_1234_5678);
    let mut live: Vec<(Entry, u64)> = Vec::new();
    let (mut pcid, mut found, mut lost, mut dropped) = (0, 0, 0, 0);
    for step in 0..90_000 {
        let base = AREAS[1 + next(2) as usize];
        let user = base >> 63 == 0;
        // Three of 1 GiB, each with a few of 2 MiB. What is 1 GiB apart has one set of the jump cache, which has two ways.
        let pc = base - (next(3) << 30) + (next(3) << 21) + ((next(4) * 73) << 12) + 0x40;
        match next(16) {
            0..5 => {
                let size = [Size::Small, Size::Small, Size::Small, Size::Large, Size::Large, Size::Huge][next(6) as usize];
                let mode = if user { USER } else { KERNEL };
                let (entry, _) = Kind { user, writable: false, global: next(3) == 0, size }.entry(pc, (pc >> 12) % (1 << 18), pcid);
                rig.area.set_page(&key(pc, mode), entry, PageId(1 + next(3) as u32));
                rig.area.set_jump(&key(pc, mode), end);
                live.push((entry, pc));
            }
            5..14 => {
                rig.area.state().gpr[1] = pc;
                match rig.run(jumps[usize::from(user)]) {
                    Left::Interpret => {
                        let known = live.iter().any(|(e, at)| *at == pc && answers(*e, pc, pcid));
                        assert!(known, "step {step}: a jump to {pc:#x} under PCID {pcid}, whose page was dropped");
                        found += 1;
                    }
                    Left::NoBlock { from: None } => lost += 1,
                    left => panic!("{left:?}"),
                }
            }
            _ => {
                let other = next(3) as u16;
                let what = match next(32) {
                    0 => Flush::All,
                    1 => Flush::NotGlobal,
                    2 => Flush::Pcid(other),
                    3..14 => Flush::Page { va: pc, pcid: other },
                    14..24 => Flush::PageNotGlobal { va: pc, pcid: other },
                    _ => {
                        pcid = other;
                        rig.area.select(pcid);
                        Flush::Nothing
                    }
                };
                rig.area.flush(what);
                let before = live.len();
                live.retain(|(e, _)| !drops(what, *e));
                dropped += before - live.len();
            }
        }
    }
    assert!(found > 3_000 && lost > 3_000 && dropped > 3_000, "{found} found, {lost} lost, {dropped} dropped");
}

/// Whatever takes a jump away finds it in either way of its set, and leaves the other when that one is another page's.
#[test]
fn both_ways_of_a_jump_caches_set_go_when_they_have_to() {
    let mut rig = Rig::new();
    let end = rig.simple(KERNEL, code!("call qword ptr gs:[{S}]"; S = area::stub::INTERPRET));
    let global = |mode: CodeMode| mode.cpl() != 3;
    for (mode, base) in [(USER, 0x40_0000), (USER, 0), (KERNEL, 0xffff_ffff_8100_7fc0), (KERNEL, 0xffff_ffff_8000_0800)] {
        let jump = jump_to_rcx(&mut rig, mode);
        assert!(matches!(rig.run(jump), Left::NoBlock { .. } | Left::Interpret));
        // One set, and three places in the table of page numbers.
        let pcs = [base, base + 0x1_0010, base + 0x2_0020];
        assert!(pcs.iter().all(|pc| area::jump_offset(*pc) == area::jump_offset(pcs[0])), "{pcs:x?}");
        let learn = |rig: &mut Rig, pc: u64, number: u32| {
            let kind = Kind { user: mode.cpl() == 3, writable: false, global: global(mode), size: Size::Small };
            rig.area.set_page(&key(pc, mode), kind.entry(pc, (pc >> 12) & 0xfff, 0).0, PageId(number));
            rig.area.set_jump(&key(pc, mode), end);
        };
        let goes = |rig: &mut Rig, pc: u64| {
            rig.area.state().gpr[1] = pc;
            rig.run(jump) == Left::Interpret
        };
        type Change<'a> = (&'a str, &'a dyn Fn(&mut Rig, u64), bool);
        let changes: [Change; 8] = [
            ("nothing", &|_, _| {}, true),
            ("invlpg", &|rig, pc| rig.area.flush(Flush::Page { va: pc, pcid: 0 }), true),
            (
                "another number",
                &|rig, pc| {
                    let kind = Kind { user: mode.cpl() == 3, writable: false, global: global(mode), size: Size::Small };
                    rig.area.set_page(&key(pc, mode), kind.entry(pc, (pc >> 12) & 0xfff, 0).0, PageId(9));
                },
                true,
            ),
            ("a full flush", &|rig, _| rig.area.flush(Flush::All), false),
            ("an order to forget", &|rig, _| rig.area.remote().forget(), false),
            // Global pages stay.
            ("a flush of the PCID", &|rig, _| rig.area.flush(Flush::Pcid(0)), global(mode)),
            ("a flush of what isn't global", &|rig, _| rig.area.flush(Flush::NotGlobal), global(mode)),
            // More processes than views, and back.
            ("a view taken over", &|rig, _| (0..9).rev().for_each(|pcid| rig.area.select(pcid)), global(mode)),
        ];
        for (what, change, other_stays) in changes {
            for which in 0..2 {
                rig.area.flush(Flush::All);
                learn(&mut rig, pcs[0], 1);
                learn(&mut rig, pcs[1], 2);
                assert!(goes(&mut rig, pcs[0]) && goes(&mut rig, pcs[1]), "{what}: two ways");
                assert!(!goes(&mut rig, pcs[2]));
                change(&mut rig, pcs[which]);
                let about_one = matches!(what, "invlpg" | "another number");
                assert_eq!(goes(&mut rig, pcs[which]), other_stays && !about_one, "{what}, of way {}", 1 - which);
                assert_eq!(goes(&mut rig, pcs[1 - which]), other_stays, "{what}, of the other way than {}", 1 - which);
            }
        }
        // Of three the oldest goes, unless there is an empty way.
        rig.area.flush(Flush::All);
        (0..3).for_each(|i| learn(&mut rig, pcs[i], i as u32 + 1));
        assert_eq!(pcs.map(|pc| goes(&mut rig, pc)), [false, true, true]);
        rig.area.flush(Flush::Page { va: pcs[2], pcid: 0 });
        learn(&mut rig, pcs[0], 1);
        assert_eq!(pcs.map(|pc| goes(&mut rig, pc)), [true, true, false]);
        // One that is there already takes no second way, wherever it is.
        learn(&mut rig, pcs[0], 1);
        assert_eq!(pcs.map(|pc| goes(&mut rig, pc)), [true, true, false]);
        learn(&mut rig, pcs[1], 2);
        assert_eq!(pcs.map(|pc| goes(&mut rig, pc)), [true, true, false]);
    }
}

/// A block that takes another's place at an address is the one that is found, in either way.
#[test]
fn a_jump_goes_to_the_block_that_was_set_last() {
    let mut rig = Rig::new();
    let jump = jump_to_rcx(&mut rig, USER);
    // Of one set.
    let pcs = [0x40_0040u64, 0x41_0050];
    assert_eq!(area::jump_offset(pcs[0]), area::jump_offset(pcs[1]));
    let blocks: Vec<Block> = (1..=4u32)
        .map(|n| {
            let mut code = code!("mov eax, 0x77777777", "call qword ptr gs:[{S}]"; S = area::stub::INTERPRET).to_vec();
            put_word(&mut code, n);
            rig.simple(USER, &code)
        })
        .collect();
    assert_eq!(rig.run(jump), Left::NoBlock { from: None });
    let learn = |rig: &mut Rig, which: usize, block: usize| {
        let pc = pcs[which];
        rig.area.set_page(&key(pc, USER), USER_PAGE.entry(pc, (pc >> 12) & 0xfff, 0).0, PageId(which as u32 + 1));
        rig.area.set_jump(&key(pc, USER), blocks[block - 1]);
    };
    let found = |rig: &mut Rig, which: usize| {
        rig.area.state().gpr[1] = pcs[which];
        (rig.run(jump) == Left::Interpret).then(|| rig.area.registers().gpr[0])
    };
    learn(&mut rig, 0, 1);
    learn(&mut rig, 1, 2);
    // From the second way, and then in the first.
    for block in [3, 4] {
        learn(&mut rig, 0, block);
        assert_eq!([found(&mut rig, 0), found(&mut rig, 1)], [Some(block as u64), Some(2)]);
    }
    // With the first way empty and an older one in the second, which goes with its page.
    learn(&mut rig, 1, 2);
    rig.area.flush(Flush::Page { va: pcs[1], pcid: 0 });
    learn(&mut rig, 0, 1);
    assert_eq!([found(&mut rig, 0), found(&mut rig, 1)], [Some(1), None]);
    rig.area.flush(Flush::Page { va: pcs[0], pcid: 0 });
    assert_eq!([found(&mut rig, 0), found(&mut rig, 1)], [None, None]);
}

/// Kernel code between `stac` and `clac` has blocks of its own for the same addresses, in the same table.
#[test]
fn a_jump_finds_its_own_modes_block_in_either_way() {
    let mut rig = Rig::new();
    let jumps = [KERNEL, KERNEL_BOTH].map(|mode| (mode, jump_to_rcx(&mut rig, mode)));
    let blocks = [1u32, 2, 3].map(|n| {
        let mut code = code!("mov eax, 0x77777777", "call qword ptr gs:[{S}]"; S = area::stub::INTERPRET).to_vec();
        put_word(&mut code, n);
        rig.simple(KERNEL, &code)
    });
    // Of one set.
    let pcs = [0xffff_ffff_8100_0040u64, 0xffff_ffff_8101_0050];
    assert_eq!(area::jump_offset(pcs[0]), area::jump_offset(pcs[1]));
    assert_eq!(rig.run(jumps[0].1), Left::NoBlock { from: None });
    let learn = |rig: &mut Rig, which: usize, mode: CodeMode, block: Block| {
        let pc = pcs[which];
        rig.area.set_page(&key(pc, mode), KERNEL_PAGE.entry(pc, (pc >> 12) & 0xfff, 0).0, PageId(which as u32 + 1));
        rig.area.set_jump(&key(pc, mode), block);
    };
    let found = |rig: &mut Rig| {
        pcs.map(|pc| {
            jumps.map(|(_, jump)| {
                rig.area.state().gpr[1] = pc;
                (rig.run(jump) == Left::Interpret).then(|| rig.area.registers().gpr[0])
            })
        })
    };
    learn(&mut rig, 0, KERNEL, blocks[0]);
    assert_eq!(found(&mut rig), [[Some(1), None], [None, None]]);
    learn(&mut rig, 0, KERNEL_BOTH, blocks[1]);
    assert_eq!(found(&mut rig), [[Some(1), Some(2)], [None, None]]);
    // The older one goes, and the one in the second way is no other mode's.
    learn(&mut rig, 1, KERNEL, blocks[2]);
    assert_eq!(found(&mut rig), [[None, Some(2)], [Some(3), None]]);
    rig.area.flush(Flush::Page { va: pcs[0], pcid: 0 });
    assert_eq!(found(&mut rig), [[None, None], [Some(3), None]]);
}

/// The rig's blocks, with `fill` for their misses.
struct Filling<'a, F> {
    rig: &'a Table,
    fill: RefCell<F>,
}

impl<F: FnMut(&mut Area, u64)> Blocks for Filling<'_, F> {
    fn point(&self, host: u32) -> Option<(Key, Point)> {
        self.rig.point(host)
    }
    fn block(&self, host: u32) -> Option<BlockId> {
        self.rig.block(host)
    }
    fn fill(&self, area: &mut Area, _: u32, va: u64, _: Access) -> bool {
        (*self.fill.borrow_mut())(area, va);
        true
    }
}

/// Runs `block` with rcx = `va`, and answers how it left and how often a miss was filled.
fn run_filled(rig: &mut Rig, block: Block, va: u64, mut fill: impl FnMut(&mut Area, u64)) -> (Left, u32) {
    rig.area.state().gpr[1] = va;
    let mut asked = 0;
    let fill = |area: &mut Area, va| {
        asked += 1;
        fill(area, va);
    };
    let blocks = Filling { rig: &rig.blocks, fill: RefCell::new(fill) };
    (rig.area.run(&rig.code, &rig.memory, &blocks, block), asked)
}

/// Another vCPU makes a block from the page just after this one was allowed to write to it.
#[test]
fn a_page_whose_write_tag_goes_while_a_miss_is_filled_is_not_written() {
    let mut rig = Rig::new();
    let store = store(&mut rig, USER);
    let remote = rig.area.remote();
    let host = rig.memory.page(50 << 12).expect("RAM");
    let missed = Left::Miss { va: VA, access: Access { kind: Operation::Write, by: By::User } };
    for ordered in [true, false, true] {
        rig.area.flush(Flush::All);
        rig.area.state().gpr[0] = 7;
        put(&rig.ram, 50 << 12, 0);
        let left = run_filled(&mut rig, store, VA, |area, va| {
            area.insert(va, USER_PAGE.entry(va, 50, 0).0, host, true);
            if ordered {
                remote.clear_write_tags(50 << 12);
            }
        });
        assert_eq!(left, (if ordered { missed } else { Left::Interpret }, 1));
        assert_eq!(rig.ram.read_u64(50 << 12), Ok(if ordered { 0 } else { 7 }));
    }
}

/// What was inserted last isn't always what the access may use.
#[test]
fn a_miss_filled_with_something_else_is_still_a_miss() {
    let mut rig = Rig::new();
    let (read, kernel, write) = (load(&mut rig, USER), load(&mut rig, KERNEL), store(&mut rig, USER));
    let host = rig.memory.page(50 << 12).expect("RAM");
    let supervisor = Kind { user: false, ..USER_PAGE };
    // (the block, the address inserted, the kind of page, its PCID, whether the block goes on)
    for (n, (block, at, kind, pcid, goes)) in [
        (read, VA, USER_PAGE, 0, true),
        (read, VA + 0x1000, USER_PAGE, 0, false),
        (read, VA, USER_PAGE, 5, false),
        // A global one is found under every PCID, where that one looks for it.
        (read, 0xffff_8880_0000_0000, Kind { global: true, ..USER_PAGE }, 5, true),
        (read, VA, supervisor, 0, false),
        (kernel, VA, supervisor, 0, true),
        (kernel, VA, USER_PAGE, 0, false),
        (write, VA, USER_PAGE, 0, true),
        (write, VA, Kind { writable: false, ..USER_PAGE }, 0, false),
    ]
    .into_iter()
    .enumerate()
    {
        rig.area.flush(Flush::All);
        let va = if kind.global { at } else { VA };
        let (left, asked) = run_filled(&mut rig, block, va, |area, _| area.insert(at, kind.entry(at, 50, pcid).0, host, kind.writable));
        assert_eq!((left == Left::Interpret, asked), (goes, 1), "{n}: {left:?}");
        // Nor did it get into a table where the next look finds it.
        assert_eq!(rig.run(block) == Left::Interpret, goes, "{n}");
    }
    // Nothing that was inserted is there any more.
    rig.area.flush(Flush::All);
    let (left, asked) = run_filled(&mut rig, read, VA, |area, va| {
        area.insert(va, USER_PAGE.entry(va, 50, 0).0, host, true);
        area.flush(Flush::Page { va, pcid: 0 });
    });
    assert!(matches!(left, Left::Miss { va: VA, .. }) && asked == 1, "{left:?}");
}

/// The copy that a filled miss makes in the first table is where the next access looks and where an invalidation does, in each of the three.
#[test]
fn a_filled_miss_is_copied_to_the_first_table_until_it_is_invalidated() {
    let mut rig = Rig::new();
    let host = rig.memory.page(50 << 12).expect("RAM");
    // The first and the last slot of a table too.
    for va in [VA, 0x7f00_0000_0000, 0x7f00_001f_f000] {
        for (mode, user) in [(USER, true), (KERNEL, false), (KERNEL_BOTH, true), (KERNEL_BOTH, false)] {
            let block = load(&mut rig, mode);
            let kind = Kind { user, ..USER_PAGE };
            for _ in 0..2 {
                let fill = |area: &mut Area, va| area.insert(va, kind.entry(va, 50, 0).0, host, true);
                assert_eq!(run_filled(&mut rig, block, va + 0x18, fill), (Left::Interpret, 1));
                assert_eq!(rig.area.registers().gpr[0], first_word(50) | 3, "the right word of it");
                let misses = rig.area.misses();
                assert_eq!(reached(&mut rig, block, va), Some(50));
                assert_eq!(rig.area.misses(), misses, "{mode:?}: the check in line passed");
                rig.area.flush(Flush::Page { va, pcid: 0 });
                assert_eq!(reached(&mut rig, block, va), None, "{mode:?}");
            }
        }
    }
}

/// A page that is read is no page to write to, in slot 0 as in the others.
#[test]
fn a_filled_read_allows_no_write() {
    let mut rig = Rig::new();
    let (read, write) = (load(&mut rig, USER), store(&mut rig, USER));
    let host = rig.memory.page(50 << 12).expect("RAM");
    for va in [VA, 0x7f00_0000_0000] {
        let fill = |area: &mut Area, va| area.insert(va, USER_PAGE.entry(va, 50, 0).0, host, false);
        assert_eq!(run_filled(&mut rig, read, va, fill), (Left::Interpret, 1));
        rig.area.state().gpr[1] = va;
        assert!(matches!(rig.run(write), Left::Miss { .. }));
        assert_eq!(reached(&mut rig, read, va), Some(50));
    }
}

/// `push rax` through the kept entry, as blocks have it.
fn push(rig: &mut Rig, mode: CodeMode) -> Block {
    macro_rules! push {
        ($entry:expr) => {
            code!(
                "lea r10, [rcx - 8]", "xor r10, gs:[{E}]", "cmp r10, 4088", "ja 801f", "add r10, gs:[{E} + 16]",
                "802:", "mov [r10], rax", "call qword ptr gs:[{INTERPRET}]",
                "801:", "lea r10, [rcx - 8]", "mov r11d, {W}", "call qword ptr gs:[{MISS}]", "add r10, r11", "jmp 802b";
                E = $entry, W = 0x7777_7777, MISS = area::stub::MISS, INTERPRET = area::stub::INTERPRET)
            .to_vec()
        };
    }
    let mut code = if mode.cpl() == 3 { push!(area::STACK_ENTRY[1]) } else { push!(area::STACK_ENTRY[0]) };
    put_word(&mut code, area::access(mode, 8, true, true));
    rig.simple(mode, &code)
}

#[test]
fn a_filled_miss_keeps_the_stack_for_code_of_its_own_kind_alone() {
    let mut rig = Rig::new();
    let (user, kernel, both) = (push(&mut rig, USER), push(&mut rig, KERNEL), push(&mut rig, KERNEL_BOTH));
    let host = rig.memory.page(50 << 12).expect("RAM");
    // (who misses, whose page, who finds it kept then)
    for (block, page_of_user, finds) in
        [(user, true, Some(user)), (kernel, false, Some(kernel)), (both, false, Some(kernel)), (both, true, None)]
    {
        rig.area.flush(Flush::All);
        let kind = Kind { user: page_of_user, ..USER_PAGE };
        let fill = |area: &mut Area, va| area.insert(va, kind.entry(va, 50, 0).0, host, true);
        assert_eq!(run_filled(&mut rig, block, VA + 0x1000, fill), (Left::Interpret, 1));
        let misses = rig.area.misses();
        if let Some(block) = finds {
            rig.area.state().gpr[0] = 0x1234;
            assert_eq!(rig.run(block), Left::Interpret);
            assert_eq!((rig.area.misses(), rig.ram.read_u64((50 << 12) + 0xff8)), (misses, Ok(0x1234)));
        } else {
            assert!(matches!(rig.run(kernel), Left::Miss { .. }), "a user page isn't kept for the kernel");
            let misses = rig.area.misses();
            assert_eq!(rig.run(user), Left::Interpret);
            assert_eq!(rig.area.misses(), misses + 1, "nor for the user, whose own stack it would displace");
        }
        rig.area.flush(Flush::Page { va: VA, pcid: 0 });
        assert!(matches!(rig.run(block), Left::Miss { .. }));
    }
}

/// The kept entry has one tag for reads and writes, so a page that may only be read isn't kept: a push would write to it.
#[test]
fn a_filled_pop_keeps_no_page_that_may_not_be_written() {
    let mut rig = Rig::new();
    // A pop whose check has failed.
    let mut code = code!(
        "lea r10, [rcx - 8]", "mov r11d, 0x77777777", "call qword ptr gs:[{MISS}]", "mov rax, [r10 + r11]", "call qword ptr gs:[{INTERPRET}]";
        MISS = area::stub::MISS, INTERPRET = area::stub::INTERPRET)
    .to_vec();
    put_word(&mut code, area::access(USER, 8, false, true));
    let (pop, push) = (rig.simple(USER, &code), push(&mut rig, USER));
    let host = rig.memory.page(50 << 12).expect("RAM");
    for writable in [false, true] {
        rig.area.flush(Flush::All);
        put(&rig.ram, (50 << 12) + 0xff8, 7);
        let fill = |area: &mut Area, va| area.insert(va, USER_PAGE.entry(va, 50, 0).0, host, writable);
        assert_eq!(run_filled(&mut rig, pop, VA + 0x1000, fill), (Left::Interpret, 1));
        assert_eq!(rig.area.registers().gpr[0], 7);
        rig.area.state().gpr[0] = 8;
        assert_eq!(rig.run(push) == Left::Interpret, writable);
        assert_eq!(rig.ram.read_u64((50 << 12) + 0xff8), Ok(if writable { 8 } else { 7 }));
    }
}
