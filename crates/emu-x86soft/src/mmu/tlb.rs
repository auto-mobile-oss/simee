//! The interpreter's TLB.

use emu_x86interp::Flush;
use emu_x86walk::{Access, Page, Paging, Size, offset_mask};

use super::leaf::{Leaf, Needs};

/// How many pages of each size it holds: one way, by the low bits of the page's number.
const SMALL: usize = 1024;
const LARGE: usize = 64;
const HUGE: usize = 4;

/// How many numbers there are for whose a slot is: they are the low 12 bits of its tag.
const SPACES: u16 = 1 << 12;

/// A cached page. Four of them are a cache line.
#[derive(Clone, Copy)]
#[repr(align(16))]
struct Slot {
    /// The page's linear address, and whose it is: a [`Tlb::spaces`] number or [`Tlb::global`]. 0 is nobody's.
    tag: u64,
    leaf: Leaf,
}

const EMPTY: Slot = Slot { tag: 0, leaf: Leaf(0) };

/// The pages of one size.
#[repr(align(64))]
struct Pages<const N: usize>([Slot; N]);

impl<const N: usize> Pages<N> {
    fn slot(&mut self, size: Size, va: u64) -> &mut Slot {
        &mut self.0[(va >> offset_mask(size).count_ones()) as usize % N]
    }
}

struct Slots<const S: usize> {
    small: Pages<S>,
    large: Pages<LARGE>,
    huge: Pages<HUGE>,
}

/// The interpreter's TLB.
///
/// A page of 2 MiB or 1 GiB is one entry, in the table for its size: `invlpg` looks at one slot for each size, and has no pieces of a
/// larger page to search for.
///
/// Each PCID's entries carry a number that is given out once, so dropping all of them is giving the PCID another number. When the numbers
/// run out every entry goes, and they begin again. What may be answered, and what an instruction drops, are `emu_x86walk::tlb`'s rules.
pub(crate) struct Tlb<const S: usize = SMALL> {
    slots: Box<Slots<S>>,
    /// By PCID; one below `floor` is no number any more.
    spaces: Box<[u16; 4096]>,
    floor: u16,
    newest: u16,
    global: u16,
}

impl<const S: usize> Tlb<S> {
    pub fn new() -> Self {
        let slots = Slots { small: Pages([EMPTY; S]), large: Pages([EMPTY; LARGE]), huge: Pages([EMPTY; HUGE]) };
        Tlb { slots: Box::new(slots), spaces: Box::new([0; 4096]), floor: 2, newest: 1, global: 1 }
    }

    fn space(&mut self, pcid: u16) -> u16 {
        let space = self.spaces[usize::from(pcid & 0xfff)];
        if space >= self.floor { space } else { self.another(pcid) }
    }

    #[cold]
    fn another(&mut self, pcid: u16) -> u16 {
        if self.newest == SPACES - 1 {
            *self = Self::new();
        }
        self.newest += 1;
        self.spaces[usize::from(pcid & 0xfff)] = self.newest;
        self.newest
    }

    fn slot(&mut self, size: Size, va: u64) -> &mut Slot {
        match size {
            Size::Small => self.slots.small.slot(size, va),
            Size::Large => self.slots.large.slot(size, va),
            Size::Huge => self.slots.huge.slot(size, va),
        }
    }

    #[inline]
    fn leaf(&mut self, va: u64, pcid: u16) -> Option<(Leaf, Size)> {
        let (space, global) = (u64::from(self.space(pcid)), u64::from(self.global));
        for size in [Size::Small, Size::Large, Size::Huge] {
            let slot = self.slot(size, va);
            let whose = slot.tag ^ (va & !offset_mask(size));
            if whose == space || whose == global {
                return Some((slot.leaf, size));
            }
        }
        None
    }

    /// The page for `va`, if the access may use it as it is ([`Needs::of_a_page`]).
    ///
    /// Always inline: a call that returns the page through memory is a fifth of what a question costs.
    #[inline(always)]
    pub fn usable(&mut self, va: u64, pcid: u16, paging: &Paging, access: Access) -> Option<Page> {
        if let Some((leaf, size)) = self.leaf(va, pcid)
            && Needs::of_a_page(paging, access).met(leaf)
        {
            return Some(leaf.page(size));
        }
        None
    }

    #[cfg(test)]
    pub fn find(&mut self, va: u64, pcid: u16) -> Option<Page> {
        self.leaf(va, pcid).map(|(leaf, size)| leaf.page(size))
    }

    pub fn insert(&mut self, va: u64, pcid: u16, page: Page) {
        if page.size != Size::Small {
            // A smaller one for `va` would be found before it.
            self.drop_page(va, pcid, true);
        }
        // First: when the numbers begin again, the global pages have another one too.
        let space = self.space(pcid);
        let whose = if page.global { self.global } else { space };
        *self.slot(page.size, va) = Slot { tag: va & !offset_mask(page.size) | u64::from(whose), leaf: Leaf::new(page) };
    }

    pub fn flush(&mut self, what: Flush) {
        match what {
            Flush::Nothing => {}
            Flush::All if self.newest == SPACES - 1 => *self = Self::new(),
            Flush::All => {
                self.newest += 1;
                self.global = self.newest;
                self.floor = self.newest + 1;
            }
            Flush::NotGlobal => self.floor = self.newest + 1,
            Flush::Pcid(pcid) => self.spaces[usize::from(pcid & 0xfff)] = 0,
            Flush::Page { va, pcid } => self.drop_page(va, pcid, true),
            Flush::PageNotGlobal { va, pcid } => self.drop_page(va, pcid, false),
        }
    }

    fn drop_page(&mut self, va: u64, pcid: u16, global_too: bool) {
        let space = u64::from(self.space(pcid));
        let global = if global_too { u64::from(self.global) } else { space };
        for size in [Size::Small, Size::Large, Size::Huge] {
            let slot = self.slot(size, va);
            let whose = slot.tag ^ (va & !offset_mask(size));
            if whose == space || whose == global {
                *slot = EMPTY;
            }
        }
    }
}

#[cfg(test)]
pub(super) mod tests;
