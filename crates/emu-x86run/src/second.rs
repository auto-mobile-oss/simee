//! The second TLB: 4,096 entries in sets of 4, which the miss stub probes before it goes out to Rust.
//!
//! It is the one that knows: whatever is in a first table or a kept entry is in here too, so an
//! invalidation looks only here and [`Area`](crate::Area) empties the few slots that copy what it drops.
//!
//! An entry is 32 bytes: the read tag, the write tag, the host page with [`flag`]s in its low bits, and a mask. A tag is
//! the page's address with a *space* in its low 12 bits: a number that stands for a PCID until that PCID is
//! flushed, when it gets another. So a flushed process's entries stop matching at once, and are
//! replaced in time. The mask leaves the space out for a global page. The stub's compare is
//! `(address | current space) ^ tag & mask == 0`.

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
    /// How many 4 KiB pieces of 2 MiB and 1 GiB pages are cached, by a few bits of the page's number.
    /// `invlpg` looks for pieces only where there can be some.
    large: [u16; 64],
    huge: [u16; 64],
    /// Entries for supervisor pages that aren't global.
    pub kernel_local: u32,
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

/// A tag that no address in set `set` matches, as `emu_x86math::empty_tag` has it for a first table: it
/// names a page of another set.
fn empty(set: usize) -> Slot {
    let tag = if set == 0 { u64::MAX } else { 0 };
    Slot { read: tag, write: tag, host: 0, mask: u64::MAX }
}

pub(crate) fn set_of(va: u64) -> usize {
    (va >> 12) as usize % SETS
}

impl Second {
    pub fn new() -> Result<Second, Error> {
        let slots = Mapping::zeroed(SLOTS * size_of::<[u64; 4]>())?;
        let mut second = Second { slots, frames: Box::new([0; SLOTS]), large: [0; 64], huge: [0; 64], kernel_local: 0, turn: 0 };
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
        debug_assert!(self.get(i).is_none() && set_of(va) == i / WAYS);
        let read = va & PAGE_MASK | u64::from(space);
        let write = if flags & flag::WRITABLE != 0 { read } else { empty(i / WAYS).write };
        let mask = if flags & flag::GLOBAL != 0 { PAGE_MASK } else { u64::MAX };
        let slot = Slot { read, write, host: host | flags, mask };
        self.store(i, slot);
        self.frames[i] = (frame >> 12) as u32;
        self.count(slot, 1);
    }

    pub fn remove(&mut self, i: usize) {
        if let Some(slot) = self.get(i) {
            self.count(slot, -1);
            self.store(i, empty(i / WAYS));
        }
    }

    fn count(&mut self, s: Slot, by: i16) {
        if s.has(flag::LARGE) {
            let n = &mut self.large[(s.va() >> 21) as usize % 64];
            *n = n.wrapping_add_signed(by);
        }
        if s.has(flag::HUGE) {
            let n = &mut self.huge[(s.va() >> 30) as usize % 64];
            *n = n.wrapping_add_signed(by);
        }
        if s.has(flag::KERNEL) && !s.has(flag::GLOBAL) {
            self.kernel_local = self.kernel_local.wrapping_add_signed(by.into());
        }
    }

    /// Whether there may be pieces of a larger page that `va` is in.
    pub fn may_have_pieces(&self, va: u64) -> bool {
        self.large[(va >> 21) as usize % 64] != 0 || self.huge[(va >> 30) as usize % 64] != 0
    }

    /// Takes the write tag of slot `i` away.
    pub fn make_read_only(&mut self, i: usize) {
        let mut slot = self.load(i);
        slot.write = empty(i / WAYS).write;
        slot.host &= !flag::WRITABLE;
        self.store(i, slot);
    }

    /// The writable slots for the physical page at `frame`, from slot `from` on.
    pub fn writable(&self, frame: u64, from: usize) -> Option<usize> {
        let frame = (frame >> 12) as u32;
        (from..SLOTS).find(|i| self.frames[*i] == frame && self.load(*i).has(flag::WRITABLE))
    }

    pub fn clear(&mut self) {
        for i in 0..SLOTS {
            self.store(i, empty(i / WAYS));
        }
        self.large = [0; 64];
        self.huge = [0; 64];
        self.kernel_local = 0;
    }
}
