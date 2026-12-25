//! The jump cache's two ways: which of a set's jumps are found, and what takes them away.
#![cfg(all(target_os = "linux", target_arch = "x86_64"))]

mod rig;

use emu_x86cache::{Block, PageId};
use emu_x86cpu::CodeMode;
use emu_x86gen::area;
use emu_x86walk::Size;
use emu_x86walk::tlb::Flush;
use rig::*;
use simee_emu_x86run::Left;

fn jump_to_rcx(rig: &mut Rig, mode: CodeMode) -> Block {
    let mut code = code!("mov r11, rcx", "mov r10d, 0x77777777", "jmp qword ptr gs:[{S}]"; S = area::stub::INDIRECT).to_vec();
    put_word(&mut code, mode.0);
    rig.simple(mode, &code)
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
