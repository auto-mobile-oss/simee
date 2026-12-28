//! Every page that a vCPU has found since an instruction last dropped it, for `EMU_X86_CHECK`.
//!
//! A CPU may use a page until its `invlpg`, also when another CPU has changed its entry in memory by then (SDM 5.10.4.4). The interpreter
//! and generated code each have a TLB, and what one of them has pushed out the other may still have: then only one would find the change,
//! which looks like a mistake. So while blocks are checked both are told of the same pages. An entry that generated code keeps past its
//! invalidation isn't here any more, and is still found.

use std::collections::HashMap;

use emu_x86interp::Flush;
use emu_x86walk::tlb::{Entry, answers, drops, entry};
use emu_x86walk::{Page, Size, offset_mask};

const SIZES: [Size; 3] = [Size::Small, Size::Large, Size::Huge];

#[derive(Default)]
pub(crate) struct Known {
    /// By the page's linear address, for each of [`SIZES`]. One for each PCID, or a global one.
    pages: [HashMap<u64, Vec<Entry>>; 3],
}

impl Known {
    pub fn find(&self, va: u64, pcid: u16) -> Option<Page> {
        let at = |(pages, size): (&HashMap<u64, Vec<Entry>>, Size)| {
            pages.get(&(va & !offset_mask(size)))?.iter().find(|e| answers(**e, va, pcid)).map(|e| e.page)
        };
        self.pages.iter().zip(SIZES).find_map(at)
    }

    /// Whether another page answered for `va` until now. One without its dirty bit is no other.
    pub fn insert(&mut self, va: u64, pcid: u16, page: Page) -> bool {
        let mut other = false;
        for (pages, size) in self.pages.iter_mut().zip(SIZES) {
            if let Some(entries) = pages.get_mut(&(va & !offset_mask(size))) {
                entries.retain(|e| {
                    let goes = answers(*e, va, pcid) || page.global && size == page.size;
                    other |= goes && Page { dirty: page.dirty, ..e.page } != page;
                    !goes
                });
            }
        }
        let new = entry(va, pcid, page);
        self.pages[SIZES.iter().position(|s| *s == page.size).expect("one of them")].entry(new.base).or_default().push(new);
        other
    }

    pub fn flush(&mut self, what: Flush) {
        match what {
            Flush::Nothing => {}
            Flush::Page { va, .. } | Flush::PageNotGlobal { va, .. } => {
                for (pages, size) in self.pages.iter_mut().zip(SIZES) {
                    if let Some(entries) = pages.get_mut(&(va & !offset_mask(size))) {
                        entries.retain(|e| !drops(what, *e));
                    }
                }
            }
            Flush::All | Flush::NotGlobal | Flush::Pcid(_) => {
                for pages in &mut self.pages {
                    pages.retain(|_, entries| {
                        entries.retain(|e| !drops(what, *e));
                        !entries.is_empty()
                    });
                }
            }
        }
    }

    pub fn len(&self) -> usize {
        self.pages.iter().map(HashMap::len).sum()
    }
}

#[cfg(test)]
mod tests {
    use emu_x86walk::tlb;

    use super::*;

    /// It answers just when an entry is left that no instruction dropped, and with the newest.
    #[test]
    fn a_page_is_known_until_an_instruction_drops_it() {
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        let mut random = move |n: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 20) % n
        };
        let (mut known, mut all, mut hits) = (Known::default(), Vec::<Entry>::new(), 0);
        for step in 0..200_000u64 {
            let va = [0, 0x8000_0000, 0xffff_8000_0000_0000][random(3) as usize] + (random(2) << 21) + (random(3) << 12);
            let pcid = random(3) as u16;
            match random(24) {
                0 => {
                    let what = match random(8) {
                        0 => Flush::All,
                        1 => Flush::NotGlobal,
                        2 | 3 => Flush::Pcid(pcid),
                        4 | 5 => Flush::PageNotGlobal { va, pcid },
                        _ => tlb::invlpg(va, pcid),
                    };
                    known.flush(what);
                    all.retain(|e| !drops(what, *e));
                }
                1..=8 => {
                    let size = SIZES[random(5).saturating_sub(2) as usize];
                    let global = random(4) == 0;
                    let frame = (step << 12) & !offset_mask(size);
                    let page = Page { frame, size, writable: true, user: false, no_execute: false, global, dirty: true };
                    let other = all.iter().any(|e| answers(*e, va, pcid) && e.page != page);
                    assert!(known.insert(va, pcid, page) || !other, "step {step}: {va:#x} had another page");
                    all.retain(|e| !answers(*e, va, pcid) && !(global && *e == entry(va, e.pcid, e.page) && e.page.size == size));
                    all.push(entry(va, pcid, page));
                    assert_eq!(known.find(va, pcid), Some(page));
                }
                _ => {
                    let smallest = all.iter().filter(|e| answers(**e, va, pcid)).min_by_key(|e| offset_mask(e.page.size));
                    assert_eq!(known.find(va, pcid), smallest.map(|e| e.page), "step {step}: {va:#x} under {pcid}");
                    hits += u32::from(smallest.is_some());
                }
            }
        }
        assert!(hits > 10_000, "{hits}");
        known.flush(Flush::All);
        assert_eq!(known.len(), 0);
    }

    /// A first write finds the page again with its dirty bit set.
    #[test]
    fn a_page_that_got_dirty_is_the_same() {
        let clean = Page { frame: 0x5000, size: Size::Small, writable: true, user: false, no_execute: false, global: false, dirty: false };
        let mut known = Known::default();
        assert!(!known.insert(0x1000, 0, clean));
        assert!(!known.insert(0x1000, 0, Page { dirty: true, ..clean }));
        assert!(known.insert(0x1000, 0, Page { frame: 0x6000, ..clean }));
        assert_eq!(known.find(0x1000, 0).map(|p| p.frame), Some(0x6000));
    }
}
