//! The second TLB: 4,096 entries in sets of 4, which the miss stub probes before it goes out to Rust. Or 16,384, for a guest whose misses
//! mostly end in a walk ([`Second::is_too_small`]): programs that go all over tens of MiB. Not from the start, as others would only pay for
//! it, in the host's caches and wherever all of it is looked at.
//!
//! It is the one that knows: whatever is in a first table, a kept entry or a group's slot is in here too, so an
//! invalidation looks only here and [`Area`](crate::Area) empties the few slots that copy what it drops ([`Gone`]).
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
use crate::held::{Pieces, Slots, page_size};
use crate::sys::Mapping;

pub(crate) const SETS: usize = 1024;
/// Once it has grown.
pub(crate) const MOST_SETS: usize = 4096;
pub(crate) const WAYS: usize = 4;
const MOST_SLOTS: usize = MOST_SETS * WAYS;
/// So that a set is some bits of an address: a division would show in every change of process.
const _: () = assert!(SETS.is_power_of_two() && MOST_SETS.is_power_of_two());
/// So many entries are put out by others before it is asked whether the table is too small.
const WINDOW: u32 = 4096;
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
    /// Room for [`MOST_SETS`]. The host gives memory for what is used.
    slots: Mapping,
    /// [`SETS`] or [`MOST_SETS`].
    sets: usize,
    /// How many entries were put out by others since [`Second::is_too_small`] last looked, and the count of misses then.
    put_out: u32,
    misses: u64,
    /// Each slot's physical page number. The low 32 bits: guest RAM ends below 16 TiB.
    frames: Box<[u32]>,
    pieces: Pieces,
    /// The entries for supervisor pages that aren't global, and how many.
    pub locals: Locals,
    pub local: u32,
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
        page_size(self.host)
    }

    /// `emu_x86walk::tlb::answers`, for a page of any size of which this is a piece.
    pub fn answers(&self, va: u64, space: u16) -> bool {
        (self.va() ^ va) & !offset_mask(self.size()) == 0 && (self.has(flag::GLOBAL) || self.space() == space)
    }
}

/// What was taken away here, and is to be taken from everything that was copied from it: `Area::gone`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[must_use = "copies of it are still in the first tables, the kept entries and the groups' slots: `Area::gone`"]
pub(crate) enum Gone {
    Nothing,
    /// An entry, or its write tag.
    Entry(Slot),
    /// Every write tag.
    WriteTags,
    Everything,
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

/// Some of the slots, however many there are.
#[derive(Debug)]
pub(crate) struct Locals([Slots; MOST_SLOTS / Slots::ROOM]);

impl Locals {
    const NONE: Locals = Locals([Slots::NONE; MOST_SLOTS / Slots::ROOM]);

    fn add(&mut self, i: usize) {
        self.0[i / Slots::ROOM].add(i % Slots::ROOM);
    }

    fn remove(&mut self, i: usize) {
        self.0[i / Slots::ROOM].remove(i % Slots::ROOM);
    }

    /// The first from `from` on. The set may change between two calls.
    pub fn next(&self, from: usize) -> Option<usize> {
        (from / Slots::ROOM..self.0.len()).find_map(|n| {
            let first = n * Slots::ROOM;
            Some(first + self.0[n].next(from.saturating_sub(first))?)
        })
    }
}

/// In the lower half of the address space.
fn lower(va: u64) -> bool {
    va >> 63 == 0
}

impl Second {
    pub fn new() -> Result<Second, Error> {
        let slots = Mapping::zeroed(MOST_SLOTS * size_of::<[u64; 4]>())?;
        let frames = vec![0; MOST_SLOTS].into();
        let (pieces, locals) = (Pieces::NONE, Locals::NONE);
        let mut second = Second { slots, sets: SETS, put_out: 0, misses: 0, frames, pieces, locals, local: 0, scattered: 0, turn: 0 };
        // Nothing has a copy yet.
        let _ = second.clear(SETS);
        Ok(second)
    }

    pub fn ptr(&self) -> *mut u8 {
        self.slots.ptr()
    }

    pub fn sets(&self) -> usize {
        self.sets
    }

    pub fn slots(&self) -> usize {
        self.sets * WAYS
    }

    /// What `space` turns the set of a lower half address by: another set for each of as many spaces in a row as there are sets.
    pub fn turn_of(&self, space: u16) -> usize {
        (usize::from(space) * 613) & (self.sets - 1)
    }

    /// Where the page of `va` is cached for `space`. The miss stub does the same.
    pub fn set_of(&self, va: u64, space: u16) -> usize {
        let set = (va >> 12) as usize & (self.sets - 1);
        if lower(va) { set ^ self.turn_of(space) } else { set }
    }

    /// Whether a larger table would spare the guest walks. `misses` is how often the miss stub was called so far: once for a page that is
    /// here, and twice for one that isn't, as the access runs again after the walk. While more than two in five of those accesses put an
    /// entry out of a full set here, the guest uses more pages than there is room for: random loads in 32 MiB are at about a half, in 64 MiB at
    /// three in four. Others miss the first tables far more often than this one.
    pub fn is_too_small(&mut self, misses: u64) -> bool {
        if self.put_out < WINDOW {
            return false;
        }
        let since = misses.wrapping_sub(self.misses);
        let put_out = u64::from(self.put_out);
        let mostly = put_out * 5 > since.saturating_sub(put_out) * 2;
        (self.put_out, self.misses) = (0, misses);
        mostly && self.sets < MOST_SETS
    }

    fn at(&self, i: usize) -> *mut [u64; 4] {
        assert!(i < self.slots());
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

    /// Where the page of RAM is that slot `i` leads to.
    pub fn frame(&self, i: usize) -> u64 {
        u64::from(self.frames[i]) << 12
    }

    /// The slot in `set` for a new entry: a free one, or each in turn.
    pub fn victim(&mut self, set: usize) -> usize {
        let first = set * WAYS;
        (first..first + WAYS).find(|i| self.get(*i).is_none()).unwrap_or_else(|| {
            self.turn = (self.turn + 1) % WAYS;
            self.put_out = self.put_out.saturating_add(1);
            first + self.turn
        })
    }

    /// Fills slot `i`, which is empty.
    pub fn put(&mut self, i: usize, va: u64, space: u16, host: u64, flags: u64, frame: u64) {
        debug_assert!(self.get(i).is_none() && (1..SPACES).contains(&space) && self.set_of(va, space) == i / WAYS);
        let read = va & PAGE_MASK | u64::from(space);
        let write = if flags & flag::WRITABLE != 0 { read } else { NO_WRITE };
        let mask = if flags & flag::GLOBAL != 0 { GLOBAL_MASK } else { u64::MAX };
        let slot = Slot { read, write, host: host | flags, mask };
        self.store(i, slot);
        self.frames[i] = (frame >> 12) as u32;
        self.count(i, slot, 1);
    }

    pub fn remove(&mut self, i: usize) -> Gone {
        let Some(slot) = self.get(i) else { return Gone::Nothing };
        self.count(i, slot, -1);
        self.store(i, EMPTY);
        Gone::Entry(slot)
    }

    fn count(&mut self, i: usize, s: Slot, by: i16) {
        self.pieces.count(s.va(), s.size(), by);
        if s.has(flag::KERNEL) && !s.has(flag::GLOBAL) {
            self.local = self.local.wrapping_add_signed(by.into());
            if by > 0 { self.locals.add(i) } else { self.locals.remove(i) }
        }
        if s.has(flag::GLOBAL) && lower(s.va()) {
            self.scattered = self.scattered.wrapping_add_signed(by.into());
        }
    }

    /// The slots that can hold an entry for the page `va` is in under `space`: its set, or all when there may be pieces of a
    /// larger page or entries of other spaces.
    pub fn candidates(&self, va: u64, space: u16) -> std::ops::Range<usize> {
        if self.pieces.near(va) || lower(va) && self.scattered != 0 {
            return 0..self.slots();
        }
        let first = self.set_of(va, space) * WAYS;
        first..first + WAYS
    }

    /// Takes the write tag of slot `i` away.
    pub fn make_read_only(&mut self, i: usize) -> Gone {
        let slot = self.load(i);
        if !slot.has(flag::WRITABLE) {
            return Gone::Nothing;
        }
        self.store(i, Slot { write: NO_WRITE, host: slot.host & !flag::WRITABLE, ..slot });
        Gone::Entry(slot)
    }

    pub fn make_all_read_only(&mut self) -> Gone {
        for i in 0..self.slots() {
            // Each is a part of what this answers.
            let _ = self.make_read_only(i);
        }
        Gone::WriteTags
    }

    /// The writable slots for the physical page at `frame`, from slot `from` on.
    pub fn writable(&self, frame: u64, from: usize) -> Option<usize> {
        let frame = (frame >> 12) as u32;
        const AT_ONCE: usize = 64;
        let mut at = from;
        while at < self.slots() {
            let end = (at + AT_ONCE).min(self.slots());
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

    /// Empties it, and has `sets` sets from now on. The miss stub has to hear of that: `own::TURN` and `own::SETS`.
    pub fn clear(&mut self, sets: usize) -> Gone {
        assert!(sets == SETS || sets == MOST_SETS);
        self.sets = sets;
        self.put_out = 0;
        for i in 0..self.slots() {
            self.store(i, EMPTY);
        }
        self.pieces = Pieces::NONE;
        (self.locals, self.local) = (Locals::NONE, 0);
        self.scattered = 0;
        Gone::Everything
    }
}
