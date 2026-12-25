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
use simee_emu_x86run::{Area, Blocks, Filled, Left};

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
    for step in 0..60_000 {
        let base = AREAS[1 + next(2) as usize];
        let user = base >> 63 == 0;
        // Two of 1 GiB, each with a few of 2 MiB.
        let pc = base + (next(2) << 30) + (next(3) << 21) + ((next(4) * 73) << 12) + 0x40;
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
    fn fill(&self, area: &mut Area, _: u32, va: u64, _: Access, _: Option<u16>) -> Filled {
        (*self.fill.borrow_mut())(area, va);
        Filled::Entry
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
