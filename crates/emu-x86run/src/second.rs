//! The second TLB: 4,096 entries in sets of 4, which the miss stub probes before it goes out to Rust.
//!
//! It is the one that knows: whatever is in a first table or a kept entry is in here too, so an
//! invalidation looks only here and [`Area`](crate::Area) empties the few slots that copy what it drops.
//!
//! An entry is 32 bytes: the read tag, the write tag, the host page with [`flag`]s in its low bits, and a mask. A tag is
//! the page's address with a *space* in its low 12 bits: a number that stands for a PCID until that PCID is
//! flushed, when it gets another. So a flushed process's entries stop matching at once, and are
//! replaced in time. The mask leaves the space out for a global page, but not bit 11, which no space has: it is set
//! in the write tag of an entry that may not be written. The stub's compare is
//! `(address | current space) ^ tag & mask == 0`.
//!
//! The set follows from the address, and in its lower half, the processes', from the space too: programs forked from
//! one parent, as Android's apps are, have the same addresses, and four ways would hold four of them.

use emu_x86walk::{Size, offset_mask};

use crate::Error;
use crate::sys::Mapping;

pub(crate) const SETS: usize = 1024;
pub(crate) const WAYS: usize = 4;
pub(crate) const SLOTS: usize = SETS * WAYS;
pub(crate) const PAGE_MASK: u64 = !0xfff;

/// Bits in the word with the host page. The first two are where `area::ACCESS_KERNEL` and `ACCESS_USER` are, 16 bits up.
pub(crate) mod flag {
    pub const KERNEL: u64 = 1 << 1;
    pub const USER: u64 = 1 << 2;
    pub const WRITABLE: u64 = 1 << 3;
    pub const GLOBAL: u64 = 1 << 4;
    pub const LARGE: u64 = 1 << 5;
    pub const HUGE: u64 = 1 << 6;
}

#[derive(Debug)]
pub(crate) struct Second {
    slots: Mapping,
    /// Each slot's physical page number. The low 32 bits: guest RAM ends below 16 TiB.
    frames: Box<[u32; SLOTS]>,
    /// How many 4 KiB pieces of 2 MiB and 1 GiB pages are cached, by [`filter`]. `invlpg` looks for pieces, through all of the
    /// table, only where there can be some.
    pieces: Box<[u16; FILTER]>,
    /// Entries for supervisor pages that aren't global.
    pub kernel_local: u32,
    /// Global entries in the lower half, which may be in any space's set.
    scattered: u32,
    turn: usize,
}

/// What is in a slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Slot {
    pub read: u64,
    pub write: u64,
    pub host: u64,
    pub mask: u64,
}

impl Slot {
    pub fn va(&self) -> u64 {
        self.read & PAGE_MASK
    }

    pub fn space(&self) -> u16 {
        (self.read & 0xfff) as u16
    }

    pub fn has(&self, flag: u64) -> bool {
        self.host & flag != 0
    }

    pub fn size(&self) -> Size {
        if self.has(flag::HUGE) {
            Size::Huge
        } else if self.has(flag::LARGE) {
            Size::Large
        } else {
            Size::Small
        }
    }

    /// `emu_x86walk::tlb::answers`, for a page of any size of which this is a piece.
    pub fn answers(&self, va: u64, space: u16) -> bool {
        (self.va() ^ va) & !offset_mask(self.size()) == 0 && (self.has(flag::GLOBAL) || self.space() == space)
    }
}

/// Spaces are 1 to 2,047.
pub(crate) const SPACES: u16 = 1 << 11;

/// The write tag of an entry that may not be written. It matches no address, page 0's included, under either mask: what is
/// looked for has a space in its low 12 bits, and so never bit 11.
const NO_WRITE: u64 = SPACES as u64;

/// The mask of a global entry: all but the space.
const GLOBAL_MASK: u64 = PAGE_MASK | NO_WRITE;

/// An empty slot. Its read tag matches nothing: no space is 0.
const EMPTY: Slot = Slot { read: 0, write: NO_WRITE, host: 0, mask: u64::MAX };

/// What `space` turns the set of a lower half address by: another set for each of 1,024 spaces in a row.
pub(crate) fn turn_of(space: u16) -> usize {
    usize::from(space) * 613 % SETS
}

/// Places in [`Second::pieces`]. A kernel's direct map alone has pieces of hundreds of large pages in here, and an `invlpg` of a page that
/// shares a place with one of them takes some microseconds.
const FILTER: usize = 4096;

/// The place of the page of `size` that `va` is in. Large pages lie side by side, and a multiplication by 2^64 over the golden ratio
/// keeps such numbers apart (Knuth, The Art of Computer Programming 3, 6.4).
fn filter(va: u64, size: Size) -> usize {
    let number = va >> offset_mask(size).count_ones() << 1 | u64::from(size == Size::Huge);
    (number.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> (64 - FILTER.ilog2())) as usize
}

/// Where the page of `va` is cached for `space`. The miss stub does the same.
pub(crate) fn set_of(va: u64, space: u16) -> usize {
    let set = (va >> 12) as usize % SETS;
    if lower(va) { set ^ turn_of(space) } else { set }
}

/// In the lower half of the address space.
fn lower(va: u64) -> bool {
    va >> 63 == 0
}

impl Second {
    pub fn new() -> Result<Second, Error> {
        let slots = Mapping::zeroed(SLOTS * size_of::<[u64; 4]>())?;
        let mut second =
            Second { slots, frames: Box::new([0; SLOTS]), pieces: Box::new([0; FILTER]), kernel_local: 0, scattered: 0, turn: 0 };
        second.clear();
        Ok(second)
    }

    pub fn ptr(&self) -> *mut u8 {
        self.slots.ptr()
    }

    fn at(&self, i: usize) -> *mut [u64; 4] {
        assert!(i < SLOTS);
        self.slots.ptr().cast::<[u64; 4]>().wrapping_add(i)
    }

    fn load(&self, i: usize) -> Slot {
        // SAFETY: slot `i` of the table. Its only other reader is the miss stub, on this same thread.
        let [read, write, host, mask] = unsafe { self.at(i).read() };
        Slot { read, write, host, mask }
    }

    fn store(&mut self, i: usize, s: Slot) {
        // SAFETY: as in `load`.
        unsafe { self.at(i).write([s.read, s.write, s.host, s.mask]) }
    }

    /// What is in slot `i`, if anything. An entry always says whose page it is.
    pub fn get(&self, i: usize) -> Option<Slot> {
        let s = self.load(i);
        (s.host != 0).then_some(s)
    }

    /// The slot in `set` for a new entry: a free one, or each in turn.
    pub fn victim(&mut self, set: usize) -> usize {
        let first = set * WAYS;
        (first..first + WAYS).find(|i| self.get(*i).is_none()).unwrap_or_else(|| {
            self.turn = (self.turn + 1) % WAYS;
            first + self.turn
        })
    }

    /// Fills slot `i`, which is empty.
    pub fn put(&mut self, i: usize, va: u64, space: u16, host: u64, flags: u64, frame: u64) {
        debug_assert!(self.get(i).is_none() && (1..SPACES).contains(&space) && set_of(va, space) == i / WAYS);
        let read = va & PAGE_MASK | u64::from(space);
        let write = if flags & flag::WRITABLE != 0 { read } else { NO_WRITE };
        let mask = if flags & flag::GLOBAL != 0 { GLOBAL_MASK } else { u64::MAX };
        let slot = Slot { read, write, host: host | flags, mask };
        self.store(i, slot);
        self.frames[i] = (frame >> 12) as u32;
        self.count(slot, 1);
    }

    pub fn remove(&mut self, i: usize) {
        if let Some(slot) = self.get(i) {
            self.count(slot, -1);
            self.store(i, EMPTY);
        }
    }

    fn count(&mut self, s: Slot, by: i16) {
        if s.size() != Size::Small {
            let n = &mut self.pieces[filter(s.va(), s.size())];
            *n = n.wrapping_add_signed(by);
        }
        if s.has(flag::KERNEL) && !s.has(flag::GLOBAL) {
            self.kernel_local = self.kernel_local.wrapping_add_signed(by.into());
        }
        if s.has(flag::GLOBAL) && lower(s.va()) {
            self.scattered = self.scattered.wrapping_add_signed(by.into());
        }
    }

    /// The slots that can hold an entry for the page `va` is in under `space`: its set, or all when there may be pieces of a
    /// larger page or entries of other spaces.
    pub fn candidates(&self, va: u64, space: u16) -> std::ops::Range<usize> {
        let pieces = [Size::Large, Size::Huge].iter().any(|size| self.pieces[filter(va, *size)] != 0);
        if pieces || lower(va) && self.scattered != 0 {
            return 0..SLOTS;
        }
        let first = set_of(va, space) * WAYS;
        first..first + WAYS
    }

    /// Takes the write tag of slot `i` away.
    pub fn make_read_only(&mut self, i: usize) {
        let mut slot = self.load(i);
        slot.write = NO_WRITE;
        slot.host &= !flag::WRITABLE;
        self.store(i, slot);
    }

    pub fn make_all_read_only(&mut self) {
        for i in 0..SLOTS {
            if self.load(i).has(flag::WRITABLE) {
                self.make_read_only(i);
            }
        }
    }

    /// The writable slots for the physical page at `frame`, from slot `from` on.
    pub fn writable(&self, frame: u64, from: usize) -> Option<usize> {
        let frame = (frame >> 12) as u32;
        const AT_ONCE: usize = 64;
        let mut at = from;
        while at < SLOTS {
            let end = (at + AT_ONCE).min(SLOTS);
            // No early way out, so that the compiler can compare several at a time.
            if self.frames[at..end].iter().fold(false, |found, f| found | (*f == frame)) {
                let found = (at..end).find(|i| self.frames[*i] == frame && self.load(*i).has(flag::WRITABLE));
                if found.is_some() {
                    return found;
                }
            }
            at = end;
        }
        None
    }

    pub fn clear(&mut self) {
        for i in 0..SLOTS {
            self.store(i, EMPTY);
        }
        self.pieces.fill(0);
        self.kernel_local = 0;
        self.scattered = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// As a kernel fills it: pieces of a direct map's 2 MiB pages, one of each, and of a few of 1 GiB.
    #[test]
    fn an_invalidation_looks_everywhere_only_for_a_large_page_that_has_pieces() {
        let mut second = Second::new().expect("a table");
        let large = |n: u64| (0xffff_8880_0000_0000 + (n << 21) + ((n * 37 % 512) << 12), flag::LARGE);
        let huge = |n: u64| (0xffff_9000_0000_0000 + (n << 30) + ((n * 41) << 12), flag::HUGE);
        let pages: Vec<(u64, u64)> = (0..256).map(large).chain((0..4).map(huge)).collect();
        let mut slots = Vec::new();
        for &(va, size) in &pages {
            let slot = second.victim(set_of(va, 1));
            assert!(second.get(slot).is_none(), "each has a place");
            second.put(slot, va, 1, 0x7000_0000, flag::KERNEL | flag::GLOBAL | size, 0);
            slots.push(slot);
        }
        let everywhere = |second: &Second, va| second.candidates(va, 1).len() == SLOTS;
        for &(va, size) in &pages {
            let size = if size == flag::HUGE { Size::Huge } else { Size::Large };
            for at in [va & !offset_mask(size), va | offset_mask(size)] {
                assert!(everywhere(&second, at), "{at:#x}");
            }
        }
        // A program's pages, and the kernel's own small ones: 260 places of 4,096 are taken, and each address has two.
        for from in [0x7f12_3456_0000u64, 0xffff_c900_0000_0000] {
            let slow = (0..4096).filter(|n| everywhere(&second, from + n * 0x5_3000)).count();
            assert!(slow < 4096 / 4, "{slow} of 4096 from {from:#x} on");
        }
        for slot in slots {
            second.remove(slot);
        }
        assert!(second.pieces.iter().all(|n| *n == 0));
        assert!(pages.iter().all(|p| !everywhere(&second, p.0)));
    }
}
