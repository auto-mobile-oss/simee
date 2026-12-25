//! What a vCPU's tables hold, so that to drop something, or everything, is to look where something is and nowhere else.
//!
//! All of it is the vCPU's own thread's and only Rust reads it: neither the stubs nor generated code do.
//!
//! No loop over a whole table is left here for wide registers to make faster. The one compare of several things at a time is
//! [`Owners::having`], in SSE2, which every x86-64 CPU has. It may use an xmm register as all Rust code of this crate may: the
//! guest's are stored before a stub goes out to Rust (`enter`'s label 95), the kernel keeps them around a signal handler, and
//! `Vector::run` has them only inside its assembly. Code that a stub called without storing them could not, and there is none.

use emu_x86gen::area;
use emu_x86walk::Size;

use crate::second::{PAGE_MASK, SLOTS, flag};

#[cfg(test)]
thread_local! {
    pub(crate) static PLANT: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}
#[cfg(test)]
pub(crate) fn planted(n: u32) -> bool {
    PLANT.get() == n
}
#[cfg(not(test))]
pub(crate) fn planted(_: u32) -> bool {
    false
}

const WORDS: usize = SLOTS / 64;
const _: () = assert!(SLOTS == area::PAGES && WORDS == 64);

/// Some of a table's 4,096 slots.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Slots {
    words: [u64; WORDS],
    /// Which words aren't 0.
    some: u64,
}

impl Slots {
    pub const NONE: Slots = Slots { words: [0; WORDS], some: 0 };

    pub fn is_empty(&self) -> bool {
        self.some == 0
    }

    pub fn add(&mut self, i: usize) {
        self.words[i / 64] |= 1 << (i % 64);
        self.some |= 1 << (i / 64);
    }

    pub fn remove(&mut self, i: usize) {
        self.words[i / 64] &= !(1 << (i % 64));
        if self.words[i / 64] == 0 && !planted(1) {
            self.some &= !(1 << (i / 64));
        }
    }

    /// The first from `from` on. The set may change between two calls.
    pub fn next(&self, from: usize) -> Option<usize> {
        if from >= SLOTS {
            return None;
        }
        let word = from / 64;
        let here = self.words[word] & u64::MAX << (from % 64);
        if here != 0 {
            return Some(word * 64 + here.trailing_zeros() as usize);
        }
        let later = self.some & (u64::MAX << word) << 1;
        (later != 0).then(|| {
            let word = later.trailing_zeros() as usize;
            word * 64 + self.words[word].trailing_zeros() as usize
        })
    }
}

/// How many 4 KiB pieces of 2 MiB and 1 GiB pages are cached, by a few bits of the page's number: `invlpg` looks for pieces, which can
/// be in any set, only where there can be some.
///
/// The halves of the address space are counted apart. A kernel has its own memory in large pages, at any time hundreds of them in
/// here, and nearly all it invalidates are a program's small ones: with one count for both, two of three looked for pieces that no
/// page had.
#[derive(Debug)]
pub(crate) struct Pieces {
    large: [u16; 2 * LARGE],
    huge: [u16; 2 * HUGE],
}

/// The counts for each half.
const LARGE: usize = 256;
const HUGE: usize = 32;

impl Pieces {
    pub const NONE: Pieces = Pieces { large: [0; 2 * LARGE], huge: [0; 2 * HUGE] };

    /// Counts the piece at `va` of a page of `size` in or out.
    pub fn count(&mut self, va: u64, size: Size, by: i16) {
        let n = match size {
            Size::Small => return,
            Size::Large => &mut self.large[place(va, 21, LARGE)],
            Size::Huge => &mut self.huge[place(va, 30, HUGE)],
        };
        *n = n.wrapping_add_signed(by);
    }

    /// Whether there may be pieces of a page that `va` is in.
    pub fn near(&self, va: u64) -> bool {
        self.large[place(va, 21, LARGE)] != 0 && !planted(3) || self.huge[place(va, 30, HUGE)] != 0 && !planted(2)
    }
}

/// Of `half` places for each half of the address space, the one for the page of 1 << `shift` bytes that `va` is in.
fn place(va: u64, shift: u32, half: usize) -> usize {
    (va >> shift) as usize % half + if va >> 63 == 0 { 0 } else { half }
}

/// The space whose entries each of the eight views has; 0 for none. No two have the same but 0.
#[derive(Debug, Default)]
pub(crate) struct Owners(pub [u16; 8]);

impl Owners {
    /// The views that have `space`, a bit each.
    #[inline]
    pub fn having(&self, space: u16) -> u32 {
        use std::arch::x86_64::{_mm_cmpeq_epi16, _mm_movemask_epi8, _mm_packs_epi16, _mm_set_epi16, _mm_set1_epi16, _mm_setzero_si128};
        let [a, b, c, d, e, f, g, h] = self.0.map(|s| s as i16);
        // SAFETY: SSE2, which every x86-64 CPU has, on values.
        unsafe {
            let same = _mm_cmpeq_epi16(_mm_set_epi16(h, g, f, e, d, c, b, a), _mm_set1_epi16(space as i16));
            _mm_movemask_epi8(_mm_packs_epi16(same, _mm_setzero_si128())) as u32
        }
    }
}

/// The page numbers in one table and the jump cache beside it, with what an invalidation has to know about each.
///
/// Every jump in the jump cache is to a page that has a number here, and its place is one of the page's `lines`.
#[derive(Debug)]
pub(crate) struct CodePages {
    page: Box<[Numbered; area::PAGES]>,
    filled: Slots,
    /// Where pieces of 2 MiB pages have been since all was cleared, by a few bits of the page's number, the halves of the address
    /// space apart as in [`Pieces`].
    large: u64,
    /// There have been pieces of a 1 GiB page.
    huge: bool,
    /// Some have been global, and some not.
    global: bool,
    pub local: bool,
}

/// A page that has a number.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Numbered {
    /// The page, with its [`flag`]s in the low bits, or 0. The first page of memory has some flag set too.
    pub page: u64,
    /// Which cache lines of the jump cache may have jumps to it: a bit for each [`JUMPS_IN_LINE`] of its entries.
    lines: u64,
}

/// A jump cache's entries are 16 bytes.
pub(crate) const JUMPS_IN_LINE: usize = 4;
/// What of an address says which line of the jump cache, of those its page has, it is in.
const _: () = assert!(area::JUMPS_IN_PAGE == 64 * JUMPS_IN_LINE && area::jump_offset(0x3f) == 0x30 && area::jump_offset(0x40) == 0x40);

impl Numbered {
    /// Where the lines of the jump cache are that may have jumps to it.
    pub fn lines(self) -> impl Iterator<Item = usize> {
        let mut left = self.lines;
        std::iter::from_fn(move || {
            let line = (left != 0).then(|| u64::from(left.trailing_zeros()))?;
            left &= left - 1;
            // One page's addresses have the same bits changed, so a line's worth of them is a line.
            Some(area::jump_offset((self.page & PAGE_MASK) + 64 * line) & !(16 * JUMPS_IN_LINE - 1))
        })
    }
}

impl CodePages {
    pub fn new() -> CodePages {
        let page = Box::new([Numbered::default(); area::PAGES]);
        CodePages { page, filled: Slots::NONE, large: 0, huge: false, global: false, local: false }
    }

    pub fn at(&self, slot: usize) -> Numbered {
        self.page[slot]
    }

    /// Puts `page`, with its flags, in `slot`, whose jumps are gone.
    pub fn put(&mut self, slot: usize, page: u64) {
        self.page[slot] = Numbered { page, lines: 0 };
        self.filled.add(slot);
        match page_size(page) {
            Size::Small => {}
            Size::Large => self.large |= 1 << place(page, 21, 32),
            Size::Huge => self.huge = true,
        }
        let global = page & flag::GLOBAL != 0;
        self.global |= global && !planted(4);
        self.local |= !global && !planted(5);
    }

    /// Notes that the jump cache has an entry for `va` now. False, and then it may not, when its page has no number.
    pub fn note_jump(&mut self, va: u64) -> bool {
        let it = &mut self.page[area::page_offset(va) / 4];
        let here = it.page != 0 && (it.page ^ va) & PAGE_MASK == 0;
        if here {
            it.lines |= 1 << (va >> if planted(6) { 5 } else { 6 } & 63);
        }
        here
    }

    /// Takes note that the jumps to the page in `slot` are gone.
    pub fn without_jumps(&mut self, slot: usize) -> Numbered {
        let was = self.page[slot];
        self.page[slot].lines = 0;
        was
    }

    /// Empties `slot`. What was in it.
    pub fn remove(&mut self, slot: usize) -> Numbered {
        self.filled.remove(slot);
        std::mem::take(&mut self.page[slot])
    }

    /// The first slot from `from` on that has a page.
    pub fn next(&self, from: usize) -> Option<usize> {
        self.filled.next(from)
    }

    /// After the last slot was emptied.
    pub fn emptied(&mut self) {
        debug_assert!(self.filled.is_empty());
        (self.large, self.huge, self.global, self.local) = (0, false, false, false);
    }

    /// The slots that can have pieces of the guest page `va` is in, where `global` pages go, and others if they are `mine`.
    pub fn candidates(&self, va: u64, mine: bool, global: bool) -> std::ops::Range<usize> {
        if self.filled.is_empty() || !(mine || global && self.global) {
            return 0..0;
        }
        if self.huge && !planted(8) {
            return 0..area::PAGES;
        }
        // Neighbors are side by side, so the pieces of a page are too.
        let pieces = if !planted(7) && self.large >> place(va, 21, 32) & 1 != 0 { 512 } else { 1 };
        let first = (area::page_offset(va) / 4) & !(pieces - 1);
        first..first + pieces
    }
}

/// The size of the guest page that one with these [`flag`]s is a piece of.
pub(crate) fn page_size(page: u64) -> Size {
    if page & flag::HUGE != 0 {
        Size::Huge
    } else if page & flag::LARGE != 0 {
        Size::Large
    } else {
        Size::Small
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slots_are_found_in_order() {
        let mut set = Slots::NONE;
        let mut plain = std::collections::BTreeSet::new();
        let mut x = 1u64;
        for round in 0..20_000 {
            x = x.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(0x1405_7b7e_f767_814f);
            // Few and then many, and the ends of words often.
            let i = (x >> 40) as usize % SLOTS;
            let i = match x >> 60 {
                0 => i & !63,
                1 => i | 63,
                _ => i,
            };
            if (x >> 33) % 20_000 > round {
                set.add(i);
                plain.insert(i);
            } else {
                set.remove(i);
                plain.remove(&i);
            }
            let from = (x >> 20) as usize % (SLOTS + 2);
            assert_eq!(set.next(from), plain.range(from..).next().copied());
            assert_eq!(set.is_empty(), plain.is_empty());
        }
        for i in 0..SLOTS {
            set.remove(i);
        }
        assert_eq!(set, Slots::NONE);
    }

    #[test]
    fn a_views_owner_is_found() {
        let owners = Owners([5, 0, 0x7ff, 7, 0, 0x8000, 1, 0xffff]);
        for space in 0..=u16::MAX {
            let plain = owners.0.iter().enumerate().fold(0, |all, (i, s)| all | u32::from(*s == space) << i);
            assert_eq!(owners.having(space), plain, "{space:#x}");
        }
    }

    #[test]
    fn pieces_are_counted_where_an_address_of_their_page_looks() {
        let mut p = Pieces::NONE;
        let kernel = 0xffff_8880_0000_0000u64;
        for (va, size) in [(0x7f12_3456_7000, Size::Large), (kernel | 0x1234_5000, Size::Huge), (kernel | 0x1f_f000, Size::Large)] {
            let mask = emu_x86walk::offset_mask(size);
            assert!(!p.near(va));
            p.count(va, size, 1);
            p.count(va ^ 0x3000, size, 1);
            assert!([va, va & !mask, va | mask].iter().all(|va| p.near(*va)));
            assert!(!p.near(va ^ 1 << 63), "the other half");
            p.count(va, size, -1);
            assert!(p.near(va));
            p.count(va ^ 0x3000, size, -1);
            assert!(!p.near(va));
        }
        p.count(0, Size::Small, 1);
        assert!(!p.near(0));
    }
}
