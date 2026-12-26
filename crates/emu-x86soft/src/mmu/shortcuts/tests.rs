use std::sync::Arc;

use emu_hvf::GuestRam;
use emu_x86walk::{By, Cpu, DIRTY, GLOBAL, NO_EXECUTE, Operation, Outcome, USER, WRITABLE, walk};

use super::super::tlb::tests::random_from;
use super::*;

const TOP: u64 = 0x1000;
/// The tables below the two that CR3 may name (or PML5s, whose entries lead to those), one after the other in each tree.
const TREES: [u64; 2] = [0x1_0000, 0x2_0000];
const LEAVES: [u64; 3] = [0x6000, 0x7000, 0x8000];

/// Random tables of four and five levels with pages of each size, changed at random, with the flushes that a guest must make: whatever a
/// shortcut finds, a walk from the root finds in the same tables, with nothing to write. A table of the last level takes effect at once,
/// with no flush.
#[test]
fn they_find_what_the_walk_does() {
    let [with, without] = [true, false].map(compare);
    assert!(with.0.iter().all(|n| *n > 5_000) && with.1 > 1_000, "{with:?}");
    assert!(without.0[1] > 5_000 && without.0[2] == 0, "{without:?}");
}

/// How many pages of each size they found, and how many the walk had to set a bit for.
fn compare(huge_pages: bool) -> ([u32; 3], u32) {
    let mut random = random_from(0x9e37_79b9_7f4a_7c15);
    let memory = Memory::new(Arc::new(GuestRam::new(0, 1 << 20).expect("RAM")));
    let word = |at: u64| &memory.words(at).expect("RAM")[at as usize / 8 % 512];
    let mut shortcuts = Shortcuts::new();
    let (mut found, mut left) = ([0; 3], 0);
    let (mut tree, mut la57, mut no_execute) = (TREES[0], false, true);
    for step in 0..300_000u64 {
        match random(100) {
            0 | 1 => tree = TREES[random(2) as usize],
            2 => la57 = !la57,
            3 => no_execute = random(3) != 0,
            _ => {}
        }
        // The entries at 0, 1 and 256 of the last directory: the first and the last share a slot.
        let (which, small) = ([0, 1, 256][random(3) as usize], random(4));
        let gib = random(2);
        // At times with a bit that no table is asked about, which makes it no address at all, or another entry of a PML5.
        let beyond = if random(16) == 0 { 1 << (48 + random(16)) } else { 0 };
        let va = beyond | gib << 30 | which << 21 | small << 12 | random(4096);
        let bits = |random: &mut dyn FnMut(u64) -> u64| {
            let ones = [PRESENT, WRITABLE, USER, ACCESSED, DIRTY, GLOBAL].map(|bit| if random(10) == 0 { 0 } else { bit });
            ones.iter().sum::<u64>() | if random(16) == 0 { NO_EXECUTE } else { 0 } | if random(40) == 0 { 1 << 51 } else { 0 }
        };
        let paging = Paging {
            cpu: Cpu { physical_bits: 40, huge_pages },
            cr3: if la57 { tree } else { tree + TOP },
            la57,
            write_protect: random(4) != 0,
            no_execute,
            smep: random(4) == 0,
            smap: random(4) == 0,
            global_pages: random(4) != 0,
            alignment_check: random(2) == 0,
        };
        let [pml4, pdpt] = [1, 2].map(|i| tree + i * TOP);
        let directory = tree + (3 + gib) * TOP;
        match random(14) {
            0..=2 => {
                let value = (0x4_0000 + (random(16) << 12)) | bits(&mut random);
                word(LEAVES[random(3) as usize] + small * 8).store(value, Ordering::Release);
            }
            3 => {
                let up = |random: &mut dyn FnMut(u64) -> u64| {
                    if random(12) == 0 { bits(random) } else { PRESENT | WRITABLE | USER | ACCESSED | (random(2) * GLOBAL) }
                };
                word(tree).store(pml4 | up(&mut random), Ordering::Release);
                word(pml4).store(pdpt | up(&mut random), Ordering::Release);
                let page = |random: &mut dyn FnMut(u64) -> u64, size: Size| {
                    let odd = if random(8) == 0 { 1 << (12 + random(18)) } else { 0 };
                    (random(8) << 30 | odd) & !(offset_mask(size) & !0x3f_f000) | PAGE_SIZE
                };
                let huge = random(5) == 0;
                let value = if huge { page(&mut random, Size::Huge) } else { directory };
                word(pdpt + gib * 8).store(value | up(&mut random), Ordering::Release);
                let value = if random(3) == 0 { page(&mut random, Size::Large) | DIRTY } else { LEAVES[random(3) as usize] };
                word(directory + which * 8).store(value | up(&mut random), Ordering::Release);
                shortcuts.forget();
            }
            _ => {
                let access = Access {
                    kind: [Operation::Read, Operation::Write, Operation::Fetch][random(3) as usize],
                    by: [By::Supervisor, By::User, By::Implicit][random(3) as usize],
                };
                let answer = shortcuts.find(&memory, &paging, va, access);
                let before = snapshot(&memory);
                let outcome = walk(&mut &memory, &paging, va, access);
                let same = before == snapshot(&memory);
                match (answer, outcome) {
                    // Each 2 MiB of a page of 1 GiB is kept by itself, so one may not know yet that a write to another set the dirty bit.
                    (Some(page), Outcome::Mapped(now)) => {
                        let known = Page { dirty: page.dirty || page.size == Size::Huge && now.dirty, ..page };
                        assert_eq!((known, true), (now, same), "step {step}: {access:?} to {va:#x} with {paging:?}");
                        found[page.size as usize] += 1;
                    }
                    (Some(page), _) => panic!("step {step}: {access:?} to {va:#x} with {paging:?} is {outcome:?} and not {page:?}"),
                    // Some bit was missing in the tables, and is there now.
                    (None, Outcome::Mapped(page)) => {
                        assert!(!same || page.size == Size::Huge, "step {step}: {access:?} to {va:#x} with {paging:?} needs no walk");
                        assert_eq!(shortcuts.find(&memory, &paging, va, access), Some(page), "step {step}");
                        left += 1;
                    }
                    _ => {}
                }
            }
        }
    }
    (found, left)
}

/// The epochs come around after 2^21 flushes, and what was found in the first one is gone then.
#[test]
fn a_flush_drops_all_however_many_there_were() {
    const DIRECTORY: u64 = 0x3000;
    let memory = Memory::new(Arc::new(GuestRam::new(0, 1 << 20).expect("RAM")));
    let good = PRESENT | WRITABLE | USER | ACCESSED;
    let set = |at: u64, value: u64| memory.words(at).expect("RAM")[at as usize / 8 % 512].store(value | good, Ordering::Release);
    set(0x1000, 0x2000);
    set(0x2000, DIRECTORY);
    let paging = Paging::new(Cpu { physical_bits: 40, huge_pages: true }, 0, 0x1000, 0, 0, 0);
    let mut shortcuts = Shortcuts::new();
    // Flushes so many times, has the directory lead to another page, and answers with the one that is found.
    let mut frame = |flushes: u64, page: u64| {
        (0..flushes).for_each(|_| shortcuts.forget());
        set(DIRECTORY, page | PAGE_SIZE);
        shortcuts.find(&memory, &paging, 0x1234, Access { kind: Operation::Read, by: By::Supervisor }).map(|page| page.frame)
    };
    assert_eq!(frame(0, 0x20_0000), Some(0x20_0000));
    assert_eq!(frame(0, 0x40_0000), Some(0x20_0000), "as a CPU would, until a flush");
    for (n, flushes) in [1, EPOCH, EPOCH - 1, EPOCH + 1, 1, 2 * EPOCH].into_iter().enumerate() {
        let page = (n as u64 + 3) << 21;
        assert_eq!(frame(flushes, page), Some(page), "after {flushes} more");
    }
}

/// Every entry that `they_find_what_the_walk_does` has.
fn snapshot(memory: &Memory) -> Vec<u64> {
    let trees = TREES.iter().flat_map(|tree| (0..5).flat_map(move |i| [0, 1, 256].map(|n| tree + i * TOP + n * 8)));
    let leaves = LEAVES.iter().flat_map(|table| (0..4).map(move |i| table + i * 8));
    trees.chain(leaves).map(|at| memory.words(at).expect("RAM")[at as usize / 8 % 512].load(Ordering::Relaxed)).collect()
}
