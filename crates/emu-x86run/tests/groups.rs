//! One check for several accesses (docs/design/x86-translator.md section 2): what happens between the first of them, which checks, and
//! the others, when another access of the block makes the vCPU's own Rust code run.
#![cfg(all(target_os = "linux", target_arch = "x86_64"))]

mod rig;

use std::sync::Arc;

use emu_x86cache::{Block, BlockId};
use emu_x86cpu::CodeMode;
use emu_x86dec::Model;
use emu_x86gen::{Counts, ExitKind, HostCpu, Key, Unit, generate_counting};
use emu_x86walk::tlb::Flush;
use rig::*;
use simee_emu_x86run::{Left, Memory};

/// The page of the group that is to lose it, and the one whose miss that happens in.
const VA: u64 = 0x7f12_3456_7000;
const OTHER: u64 = 0x7f12_3458_a000;
const FRAME: u64 = 40;
const OTHER_FRAME: u64 = 41;
/// Where the page is afterwards.
const NEW: u64 = 42;

/// Off rbx and rsi in turns: the third instruction is covered by the first, and the fourth by the second. Then the interpreter's.
struct Code {
    name: &'static str,
    bytes: &'static [u8],
    /// Where the third instruction is.
    third: u64,
    writes: bool,
}

const CODES: [Code; 4] = [
    // mov rax, [rbx]; mov rcx, [rsi]; mov rdx, [rbx + 8]; mov rdi, [rsi + 8]; hlt
    Code {
        name: "loads",
        bytes: &[0x48, 0x8b, 3, 0x48, 0x8b, 0x0e, 0x48, 0x8b, 0x53, 8, 0x48, 0x8b, 0x7e, 8, 0xf4],
        third: 6,
        writes: false,
    },
    // mov [rbx], rax; mov rcx, [rsi]; mov [rbx + 8], rdx; ..
    Code {
        name: "stores",
        bytes: &[0x48, 0x89, 3, 0x48, 0x8b, 0x0e, 0x48, 0x89, 0x53, 8, 0x48, 0x8b, 0x7e, 8, 0xf4],
        third: 6,
        writes: true,
    },
    // mov rax, [rbx]; mov rcx, [rsi]; mov [rbx + 8], rdx; ..
    Code {
        name: "a load, then a store",
        bytes: &[0x48, 0x8b, 3, 0x48, 0x8b, 0x0e, 0x48, 0x89, 0x53, 8, 0x48, 0x8b, 0x7e, 8, 0xf4],
        third: 6,
        writes: true,
    },
    // push rax; mov rcx, [rsi]; pop rdx; .., with rsp in place of rbx
    Code { name: "the stack", bytes: &[0x50, 0x48, 0x8b, 0x0e, 0x5a, 0x48, 0x8b, 0x7e, 8, 0xf4], third: 4, writes: true },
];

fn block(rig: &mut Rig, mode: CodeMode, source: &[u8], covered: u64) -> (Block, Unit) {
    let (mut unit, mut counts) = (Unit::default(), Counts::default());
    let key = key(PC, mode);
    generate_counting(HostCpu::default(), &Model::ANDROID, &key, Some(1), source, &mut unit, &mut counts).expect("a block");
    assert_eq!(counts.covered, covered);
    (rig.block(key, &unit.code, unit.points.clone()), unit)
}

/// Registers with a value each, and the two pages' addresses.
fn start(rig: &mut Rig) {
    let s = rig.area.state();
    s.gpr = std::array::from_fn(|n| 0x1111 * n as u64);
    (s.gpr[3], s.gpr[4], s.gpr[6]) = (VA, VA + 0x100, OTHER);
}

const PAGE: Kind = Kind { global: false, ..USER_PAGE };

/// What takes a page away, or its write tag.
type Take = (&'static str, bool, fn(&mut Rig, Kind));

fn evict(rig: &mut Rig, kind: Kind) {
    // The same set of the second table, four ways, and whichever it takes first.
    for i in 1..=8 {
        rig.insert(VA + (i << 22), 100 + i, 0, kind);
    }
}

fn watch(rig: &mut Rig, _: Kind) {
    rig.area.remote().clear_write_tags(FRAME << 12);
}

const TAKES: [Take; 10] = [
    ("its place in the second table is needed", false, evict),
    ("invlpg", false, |rig, _| rig.area.flush(Flush::Page { va: VA, pcid: 0 })),
    ("invlpg that leaves global ones", false, |rig, _| rig.area.flush(Flush::PageNotGlobal { va: VA, pcid: 0 })),
    ("a flush of the PCID", false, |rig, _| rig.area.flush(Flush::Pcid(0))),
    ("a flush of what isn't global", false, |rig, _| rig.area.flush(Flush::NotGlobal)),
    ("a flush of everything", false, |rig, _| rig.area.flush(Flush::All)),
    ("another page is there", false, |rig, kind| rig.insert(VA, NEW, 0, kind)),
    ("memory was taken away", false, |rig, _| rig.memory = Arc::new(Memory::new(rig.ram.clone()))),
    ("its code is watched", true, watch),
    ("much code is watched", true, |rig, _| {
        for i in 0..200 {
            rig.area.remote().clear_write_tags((1000 + i) << 12);
        }
    }),
];

/// The first group has passed its check and the second one's misses. What takes the first one's page away meanwhile has the rest of its accesses
/// go nowhere: the interpreter gets the next one, before it has done anything.
#[test]
fn a_page_that_goes_between_two_accesses_isnt_used_again() {
    for (mode, kind) in [(USER, PAGE), (KERNEL, Kind { user: false, ..PAGE })] {
        for code in &CODES {
            for (what, only_writes, take) in TAKES.iter().filter(|t| code.writes || !t.1) {
                let mut rig = Rig::new();
                let (block, _) = block(&mut rig, mode, code.bytes, 2);
                // A watched page needn't be evicted first, and one that was is forgotten by the time it is watched.
                for evicted in [false, true].into_iter().filter(|e| !e || *only_writes) {
                    let said = format!("{}, {what}, evicted {evicted}, {mode:?}", code.name);
                    rig.area.flush(Flush::All);
                    rig.insert(VA, FRAME, 0, kind);
                    start(&mut rig);
                    let before = rig.area.unmade();
                    let Left::Miss { va: OTHER, .. } = rig.run(block) else { panic!("{said}: it needs the other page") };
                    if evicted {
                        evict(&mut rig, kind);
                    }
                    take(&mut rig, kind);
                    rig.insert(OTHER, OTHER_FRAME, 0, kind);
                    let words = [0, 8, 0xf8, 0x100, 0x108].map(|at| rig.ram.read_u64((FRAME << 12) + at));
                    assert_eq!(rig.resume(), Some(Left::Interpret), "{said}");
                    let s = rig.area.registers();
                    assert_eq!((s.rip, s.gpr[2], s.gpr[7]), (PC + code.third, 0x2222, 0x7777), "{said}");
                    assert_eq!(s.gpr[1], first_word(OTHER_FRAME), "{said}");
                    assert_eq!(rig.area.unmade(), before + 1, "{said}");
                    assert_eq!(words, [0, 8, 0xf8, 0x100, 0x108].map(|at| rig.ram.read_u64((FRAME << 12) + at)), "{said}");
                }
            }
        }
    }
}

/// The same in the miss of a string that a stub moves: it is an instruction of the block, and the group goes on behind it.
#[test]
fn a_page_that_goes_in_the_middle_of_a_string_isnt_used_again() {
    // mov rax, [rbx]; rep movsb; mov rdx, [rbx + 8]; hlt
    let source = [0x48, 0x8b, 3, 0xf3, 0xa4, 0x48, 0x8b, 0x53, 8, 0xf4];
    let nothing: Take = ("nothing", false, |_, _| {});
    for (what, _, take) in TAKES.iter().filter(|t| !t.1).chain([&nothing]) {
        let mut rig = Rig::new();
        let (block, _) = block(&mut rig, USER, &source, 1);
        rig.insert(VA, FRAME, 0, PAGE);
        start(&mut rig);
        let s = rig.area.state();
        (s.gpr[1], s.gpr[2], s.gpr[6], s.gpr[7]) = (5, 0x2222, VA + 0x20, OTHER + 0x20);
        assert!(matches!(rig.run(block), Left::Miss { va, .. } if va == OTHER + 0x20), "{what}");
        take(&mut rig, PAGE);
        rig.insert(OTHER, OTHER_FRAME, 0, PAGE);
        // The string needs its source again if that went.
        let mut left = rig.resume().expect("where the miss was");
        if let Left::Miss { va, .. } = left {
            assert_eq!(va, VA + 0x20, "{what}");
            rig.insert(VA, FRAME, 0, PAGE);
            left = rig.resume().expect("where the miss was");
        }
        assert_eq!(left, Left::Interpret, "{what}");
        let s = rig.area.registers();
        assert_eq!(s.gpr[1], 0, "{what}: the string is done");
        let (rip, loaded) = if *what == "nothing" { (PC + 9, first_word(FRAME) | 1) } else { (PC + 5, 0x2222) };
        assert_eq!((s.rip, s.gpr[2]), (rip, loaded), "{what}");
    }
}

/// What has nothing to do with the page leaves the group alone: a fault on the host for each miss would be dear.
#[test]
fn what_happens_to_other_pages_leaves_a_group_alone() {
    type Other = (&'static str, fn(&mut Rig));
    let others: [Other; 5] = [
        ("nothing", |_| {}),
        ("invlpg", |rig| rig.area.flush(Flush::Page { va: VA + 0x1000, pcid: 0 })),
        ("another process's", |rig| rig.area.flush(Flush::Pcid(3))),
        ("other pages", |rig| (1..300).for_each(|i| rig.insert(VA + (i << 12), 100 + i, 0, PAGE))),
        ("code elsewhere", |rig| rig.area.remote().clear_write_tags(7 << 12)),
    ];
    for code in &CODES {
        for (what, other) in others {
            let mut rig = Rig::new();
            let (block, _) = block(&mut rig, USER, code.bytes, 2);
            rig.insert(VA, FRAME, 0, PAGE);
            rig.insert(VA + 0x1000, 7, 0, PAGE);
            start(&mut rig);
            assert!(matches!(rig.run(block), Left::Miss { va: OTHER, .. }));
            other(&mut rig);
            rig.insert(OTHER, OTHER_FRAME, 0, PAGE);
            assert_eq!(rig.resume(), Some(Left::Interpret));
            let s = rig.area.registers();
            assert_eq!(s.rip, PC + code.bytes.len() as u64 - 1, "{}, {what}", code.name);
            assert_eq!((s.gpr[1], s.gpr[7]), (first_word(OTHER_FRAME), first_word(OTHER_FRAME) | 1));
            assert_eq!(rig.area.unmade(), 0, "{}, {what}", code.name);
        }
    }
}

/// As many groups at a time as there are slots, each on its page. One loses its page, in the miss of a fifth register's.
#[test]
fn each_of_four_groups_has_its_own_slot() {
    // rbx, rsi, rdi, r8, then r9 alone; then the four again, into r11 to r14.
    let bases = [(3, 0), (6, 0), (7, 0), (0, 1), (1, 1)];
    let mut source = Vec::new();
    // mov rax, [base]
    bases.iter().for_each(|(r, b)| source.extend([0x48 | b, 0x8b, *r]));
    // mov r11 + n, [base + 8]
    bases[..4].iter().zip(3u8..).for_each(|((r, b), n)| source.extend([0x4c | b, 0x8b, 0x40 | n << 3 | r, 8]));
    source.push(0xf4);
    let page = |n: u64| VA + 0x3000 * n;
    for lost in 0..4 {
        let mut rig = Rig::new();
        let (block, _) = block(&mut rig, USER, &source, 4);
        (0..4).for_each(|n| rig.insert(page(n), 60 + n, 0, PAGE));
        let s = rig.area.state();
        for (n, (r, b)) in bases.iter().enumerate() {
            s.gpr[usize::from(r | b << 3)] = page(n as u64);
        }
        assert!(matches!(rig.run(block), Left::Miss { va, .. } if va == page(4)));
        rig.area.flush(Flush::Page { va: page(lost), pcid: 0 });
        rig.insert(page(4), 64, 0, PAGE);
        assert_eq!(rig.resume(), Some(Left::Interpret));
        let s = rig.area.registers();
        assert_eq!(s.rip, PC + 15 + 4 * lost, "the interpreter has the one whose page went");
        for n in 0..lost {
            assert_eq!(s.gpr[11 + n as usize], first_word(60 + n) | 1);
        }
        assert_eq!(rig.area.unmade(), 1);
    }
}

/// The range ends in the next page, or may not be written: the block is left for the one without groups before anything has happened, and
/// the first access has asked for no more than it needs.
#[test]
fn a_check_that_can_not_pass_leaves_for_the_block_without_groups() {
    // add rdi, 1; mov rax, [rbx]; mov [rbx + 8], rdx; hlt
    let source = [0x48, 0x83, 0xc7, 1, 0x48, 0x8b, 3, 0x48, 0x89, 0x53, 8, 0xf4];
    for (at, kind) in [(VA + 0xff8, PAGE), (VA + 0xff1, PAGE), (VA, Kind { writable: false, ..PAGE })] {
        let mut rig = Rig::new();
        let (block, unit) = block(&mut rig, USER, &source, 1);
        let way = unit.exits.iter().position(|e| e.kind == ExitKind::Alone).expect("a way out") as u16;
        assert_eq!(unit.exits[usize::from(way)].target, PC + 4);
        start(&mut rig);
        rig.area.state().gpr[3] = at;
        let mut left = rig.run(block);
        if at == VA {
            // A read: the page needn't be one that may be written.
            let Left::Miss { va, access } = left else { panic!("{left:?}") };
            assert_eq!((va, access.kind), (VA, emu_x86walk::Operation::Read));
            rig.insert(VA, FRAME, 0, kind);
            left = rig.resume().expect("where the miss was");
        }
        assert_eq!(left, Left::Alone { from: Some((block.id, way)) });
        let s = rig.area.registers();
        assert_eq!((s.rip, s.gpr[7], s.gpr[0], s.gpr[3]), (PC + 4, 0x7778, 0, at));
        assert_eq!(rig.area.unmade(), 0);
        // The block for that place, whose key says so, has no group.
        let alone = Key { pc: PC + 4, ..key(PC, CodeMode(USER.0 | CodeMode::ALONE)) };
        let (mut unit, mut counts) = (Unit::default(), Counts::default());
        generate_counting(HostCpu::default(), &Model::ANDROID, &alone, Some(1), &source[4..], &mut unit, &mut counts).expect("a block");
        assert_eq!((counts.covered, counts.groups, unit.outer), (0, 0, None));
        assert!(unit.exits.iter().all(|e| e.kind != ExitKind::Alone));
        let without = rig.block(alone, &unit.code, unit.points.clone());
        rig.insert(VA, FRAME, 0, kind);
        rig.insert(VA + 0x1000, NEW, 0, PAGE);
        let left = rig.run(without);
        if at == VA {
            assert!(matches!(left, Left::Miss { va, access } if va == VA + 8 && access.kind == emu_x86walk::Operation::Write), "{left:?}");
        }
        assert_ne!(rig.area.registers().rip, PC + 4, "each access has its own check");
    }
}

/// A large page's pieces are apart on the host as they are in the guest, so one difference stands for all of them, and the loss of one takes
/// every group in it. That is dear, not wrong.
#[test]
fn pages_with_the_same_difference_go_together() {
    let source = [0x48, 0x8b, 3, 0x48, 0x8b, 0x0e, 0x48, 0x8b, 0x53, 8, 0x48, 0x8b, 0x7e, 8, 0xf4];
    let mut rig = Rig::new();
    let (block, _) = block(&mut rig, USER, &source, 2);
    for i in 0..4 {
        rig.insert(VA + (i << 12), FRAME + i, 0, PAGE);
    }
    start(&mut rig);
    assert!(matches!(rig.run(block), Left::Miss { va: OTHER, .. }));
    rig.area.flush(Flush::Page { va: VA + 0x2000, pcid: 0 });
    rig.insert(OTHER, OTHER_FRAME, 0, PAGE);
    assert_eq!(rig.resume(), Some(Left::Interpret));
    assert_eq!(rig.area.registers().rip, PC + 6);
}

/// Nothing leads to such a block but the exit of a group: the cache's own rule is in `emu-x86cache`.
#[test]
fn the_exit_names_its_block() {
    let mut rig = Rig::new();
    let source = [0x48, 0x8b, 3, 0x48, 0x8b, 0x43, 8, 0xf4];
    let first = block(&mut rig, USER, &source, 1).0;
    let second = block(&mut rig, USER, &source, 1).0;
    assert_eq!((first.id, second.id), (BlockId(0), BlockId(1)));
    start(&mut rig);
    rig.area.state().gpr[3] = VA + 0xffc;
    assert!(matches!(rig.run(second), Left::Alone { from: Some((BlockId(1), _)) }));
    assert!(matches!(rig.run(first), Left::Alone { from: Some((BlockId(0), _)) }));
}
