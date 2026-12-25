use emu_x86walk::tlb::{self, answers, entry};

use super::*;

pub(in crate::mmu) fn random_from(mut state: u64) -> impl FnMut(u64) -> u64 {
    move |n| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 20) % n
    }
}

/// The slow table keeps every entry until an instruction drops it, so whatever the fast one answers has to be there. Often enough the
/// fast one has the entry as well, and it is always there right after it went in.
#[test]
fn it_answers_what_no_flush_dropped() {
    let mut random = random_from(0x9e37_79b9_7f4a_7c15);
    let (mut fast, mut slow, mut hits, mut asked) = (Tlb::new(), Vec::new(), [0; 3], [0; 3]);
    for step in 0..600_000u64 {
        // Pages of each size over each other, some that share a slot, and addresses that no page can have.
        let va = [0, 0x40_0000, 0x8000_0000, 0xffff_8000_0000_0000, 0x1000_0000_0000_0000][random(5) as usize]
            + (random(3) << 21)
            + (random(4) << 12)
            + (random(2) << 30)
            + random(2) * 0xfff;
        let pcid = [0, 1, 4095][random(3) as usize];
        match random(72) {
            0 => {
                let what = match random(12) {
                    0 => Flush::All,
                    1 => Flush::NotGlobal,
                    2 | 3 => Flush::Pcid(pcid),
                    4..=6 => Flush::PageNotGlobal { va, pcid },
                    7 => Flush::Nothing,
                    _ => Flush::Page { va, pcid },
                };
                fast.flush(what);
                tlb::flush(&mut slow, what);
                slow.retain(Option::is_some);
            }
            1..=24 if va >> 60 != 1 => {
                let size = [Size::Small, Size::Small, Size::Large, Size::Huge][random(4) as usize];
                let frame = (step << 12) & !offset_mask(size);
                let flag = |i: u64| step >> i & 1 != 0;
                let (writable, user, no_execute, dirty) = (flag(0), flag(1), flag(2), flag(3));
                let page = Page { frame, size, writable, user, no_execute, global: random(4) == 0, dirty };
                fast.insert(va, pcid, page);
                slow.push(Some(entry(va, pcid, page)));
                assert_eq!(fast.find(va, pcid), Some(page));
            }
            _ => {
                let found = fast.find(va, pcid);
                let known = |page: &Page| slow.iter().flatten().any(|e| answers(*e, va, pcid) && e.page == *page);
                assert!(found.as_ref().is_none_or(known), "step {step}: {va:#x} under {pcid} gave {found:x?}");
                for size in [Size::Small, Size::Large, Size::Huge] {
                    asked[size as usize] += u32::from(slow.iter().flatten().any(|e| answers(*e, va, pcid) && e.page.size == size));
                }
                hits[found.map_or(0, |p| p.size as usize)] += u32::from(found.is_some());
            }
        }
    }
    assert!(hits.iter().all(|n| *n > 10_000), "{hits:?} of {asked:?}");
}

/// The numbers of the address spaces run out after some thousand flushes, whichever way they are used up, and whatever goes in then.
#[test]
fn an_entry_goes_with_its_number_and_no_other_gets_it() {
    let mut random = random_from(0x1234_5678_9abc_def1);
    let page = Page { frame: 0, size: Size::Small, writable: true, user: true, no_execute: false, global: false, dirty: true };
    let global = Page { global: true, size: Size::Large, ..page };
    let mut tlb = Tlb::new();
    let mut kept = 0;
    for round in 1..8 * u64::from(SPACES) {
        let frame = round << 21;
        let small = Page { size: Size::Small, ..global };
        let mut left = vec![(0x7000, 1, page), (0x9000, 2, page), (0x40_0000, 2, global), (0xb000, 2, small)];
        while !left.is_empty() {
            let (va, pcid, page) = left.swap_remove(random(left.len() as u64) as usize);
            tlb.insert(va, pcid, Page { frame, ..page });
            assert_eq!(tlb.find(va, pcid), Some(Page { frame, ..page }), "round {round}");
        }
        assert_eq!((tlb.find(0x7000, 2), tlb.find(0x9000, 1)), (None, None));
        let what = [Flush::Pcid(1), Flush::NotGlobal, Flush::All][random(3) as usize];
        tlb.flush(what);
        assert_eq!(tlb.find(0x7000, 1), None, "round {round}");
        // Only some go, but none is an older one's.
        let [one, globals] = [matches!(what, Flush::Pcid(_)), what != Flush::All];
        for (va, pcid, stays) in [(0x9000, 2, one), (0x40_0000, 1, globals), (0xb000, 1, globals)] {
            let found = tlb.find(va, pcid).map(|page| page.frame);
            assert!(found.is_none() || stays && found == Some(frame), "round {round}: {va:#x} is {found:x?} after {what:?}");
            kept += u32::from(found.is_some());
        }
    }
    assert!(kept > 10_000, "{kept}");
}

/// The numbers begin again in the middle of an insert, and a global page goes in with the number that global pages have then.
#[test]
fn a_global_page_may_be_the_one_to_take_the_last_number() {
    let page = Page { frame: 0x5000, size: Size::Small, writable: true, user: true, no_execute: false, global: true, dirty: true };
    let mut tlb = Tlb::new();
    tlb.flush(Flush::All);
    let before = tlb.global;
    while tlb.newest < SPACES - 1 {
        tlb.flush(Flush::Pcid(1));
        tlb.space(1);
    }
    tlb.insert(0xb000, 2, page);
    assert_ne!(tlb.global, before, "they did begin again");
    assert_eq!([1, 2, 3].map(|pcid| tlb.find(0xb000, pcid)), [Some(page); 3]);
}

#[test]
fn a_flush_of_a_page_drops_it_whole_whatever_its_size() {
    let page = |size, global| Page { frame: 0, size, writable: true, user: true, no_execute: false, global, dirty: true };
    let mut tlb = Tlb::new();
    for (size, last) in [(Size::Small, 0xfff), (Size::Large, 0x1f_ffff), (Size::Huge, 0x3fff_ffff)] {
        for global in [false, true] {
            for at in [0, last] {
                tlb.insert(0x4000_0000, 3, page(size, global));
                assert!(tlb.find(0x4000_0000 + last, 3).is_some() && tlb.find(0x4000_0001 + last, 3).is_none());
                tlb.flush(Flush::Page { va: 0x4000_0000 + at, pcid: 4 });
                assert_eq!(tlb.find(0x4000_0000, 3).is_none(), global, "another PCID's stays");
                tlb.insert(0x4000_0000, 3, page(size, global));
                tlb.flush(Flush::PageNotGlobal { va: 0x4000_0000 + at, pcid: 3 });
                assert_eq!(tlb.find(0x4000_0000, 3).is_none(), !global);
                tlb.flush(Flush::Page { va: 0x4000_0000 + at, pcid: 3 });
                assert_eq!(tlb.find(0x4000_0000 + last, 3), None);
            }
        }
    }
}
