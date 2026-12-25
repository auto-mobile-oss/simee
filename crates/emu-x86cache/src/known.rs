//! Page numbers that a vCPU keeps to itself. It asks for one whenever its jump cache has no way to a block, most often for
//! a page it asked about shortly before, and [`crate::Cache::page`] takes the lock each time.

use crate::PageId;

/// A power of 2.
const PAGES: usize = 256;
/// Of no page: numbers aren't 0.
const EMPTY: ((u64, u64), PageId) = ((0, 0), PageId(0));

/// The numbers a vCPU got from one [`crate::Cache`] ([`crate::Cache::page_known`]).
///
/// A page loses its number seldom, and then many do at once. The cache counts how often, and who sees another count forgets all. So
/// nobody goes on with a number that no block compares any more ([`PageId`]).
#[derive(Debug)]
pub struct Known {
    /// By the low bits of the virtual page: the page as [`crate::table::Packed::page`] has it, and its number.
    pages: Box<[((u64, u64), PageId); PAGES]>,
    losses: u64,
}

impl Default for Known {
    fn default() -> Known {
        Known { pages: Box::new([EMPTY; PAGES]), losses: 0 }
    }
}

impl Known {
    /// `losses` as counted before the questions that follow.
    pub(crate) fn start(&mut self, losses: u64) {
        if self.losses != losses {
            self.losses = losses;
            self.pages.fill(EMPTY);
        }
    }

    pub(crate) fn get(&self, page: (u64, u64)) -> Option<PageId> {
        let (of, id) = self.pages[page.0 as usize % PAGES];
        (of == page && id.0 != 0).then_some(id)
    }

    pub(crate) fn set(&mut self, page: (u64, u64), id: PageId) {
        self.pages[page.0 as usize % PAGES] = (page, id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Cache;
    use emu_x86cpu::CodeMode;
    use emu_x86gen::Key;

    fn key(page: u64) -> Key {
        Key { pc: page << 12 | 0x123, frame: (page % 7) << 12, mode: CodeMode(0x4e) }
    }

    #[test]
    fn a_number_is_of_its_page_alone() {
        let cache = Cache::new(1 << 20, 8, 1).expect("room");
        let mut known = Known::default();
        // The first is what an empty place holds. The next ones share its place, and the others share one.
        let keys = [
            Key { mode: CodeMode(0), ..key(0) },
            key(0),
            key(PAGES as u64),
            key(1),
            Key { frame: 0x5000, ..key(1) },
            Key { mode: CodeMode(0x4f), ..key(1) },
            Key { pc: key(1).pc + 5, ..key(1) },
        ];
        for _ in 0..3 {
            for k in &keys {
                let id = cache.page_known(&mut known, k);
                assert!(id.is_some_and(|id| id.0 != 0));
                assert_eq!((id, cache.page_known(&mut known, k)), (cache.page(k), id));
            }
        }
        assert_eq!(cache.page_known(&mut known, &keys[6]), cache.page(&keys[3]), "one page");
    }

    #[test]
    fn a_number_that_the_page_lost_is_forgotten() {
        let cache = Cache::new(1 << 20, 8, 1).expect("room");
        let mut known = Known::default();
        let old = cache.page_known(&mut known, &key(1));
        // So many pages that those without blocks lose theirs.
        (2..70_000).for_each(|n| assert!(cache.page(&key(n)).is_some()));
        let new = cache.page_known(&mut known, &key(1));
        assert_ne!(new, old);
        assert_eq!(new, cache.page(&key(1)));
    }
}
