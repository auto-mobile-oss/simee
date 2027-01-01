//! Which user addresses TLBI operations have named since a copy of the translations was last
//! brought up to date, for a copy that is slow to look through: `emu-vmm`'s native stubs. A
//! [`Batch`](crate::tlb::Batch) that overflows becomes the operation that drops everything, which
//! costs a TLB little and such a copy all of its pages. Here a full set makes an address range
//! wider instead.
//!
//! What is recorded may be more than the operations dropped, never less: looking a page up again is
//! always allowed (D8.14). A range holds the addresses the operations named; the entry that
//! translates one may be a block around it, which the reader has to take into account. Only the
//! lower half (bit 55 clear) is recorded: it is the only one EL0 has pages in.

use crate::tlb::{COMPARED, Tlbi};

/// How many ranges are kept apart.
pub const SPANS: usize = 16;
/// Ranges of one ASID no further apart than this are one: a guest's range invalidation names every
/// page or every block in turn.
pub const GAP: u64 = 0x20_0000;
/// A range's ASID that stands for every ASID.
pub const EVERY: u32 = 0x1_0000;

/// The addresses from `first` to `last`, both in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    /// The ASID whose entries may have changed, or [`EVERY`].
    pub asid: u32,
    pub first: u64,
    pub last: u64,
}

#[derive(Clone, Copy, Debug)]
pub struct Stale {
    /// The first `len` are ranges.
    pub spans: [Span; SPANS],
    pub len: usize,
    /// Everything: then no range is kept.
    pub all: bool,
}

impl Stale {
    pub const fn new() -> Stale {
        Stale { spans: [Span { asid: 0, first: 0, last: 0 }; SPANS], len: 0, all: false }
    }

    pub fn is_empty(&self) -> bool {
        !self.all && self.len == 0
    }

    /// Records what `what` names. A global entry answers every ASID, so an operation by address
    /// also concerns the ASIDs it doesn't name: see [`concerns`].
    pub fn push(&mut self, what: Tlbi) {
        match what {
            Tlbi::All => {
                self.all = true;
                self.len = 0;
            }
            Tlbi::Asid(asid) => self.add(Span { asid: asid as u32, first: 0, last: COMPARED }),
            Tlbi::Address { va, asid } => self.add_address(asid as u32, va),
            Tlbi::EveryAsid { va } => self.add_address(EVERY, va),
        }
    }

    fn add_address(&mut self, asid: u32, va: u64) {
        if va & (1 << 55) == 0 {
            let va = va & COMPARED;
            self.add(Span { asid, first: va, last: va });
        }
    }

    /// Records the range: into one near it of the same ASID, else in a slot of its own, else into
    /// any of the same ASID, else into the first range, for every ASID.
    pub fn add(&mut self, span: Span) {
        if self.all {
            return;
        }
        let len = if self.len < SPANS { self.len } else { SPANS };
        let mut same = SPANS;
        let mut i = 0;
        while i < len {
            let held = self.spans[i];
            if held.asid == span.asid {
                if near(held, span) {
                    self.spans[i] = hull(held, span, span.asid);
                    return;
                }
                same = i;
            }
            i += 1;
        }
        if len < SPANS {
            self.spans[len] = span;
            self.len = len + 1;
        } else if same < SPANS {
            self.spans[same] = hull(self.spans[same], span, span.asid);
        } else {
            self.spans[0] = hull(self.spans[0], span, EVERY);
        }
    }

    /// Records all that `other` has.
    pub fn merge(&mut self, other: &Stale) {
        if other.all {
            self.push(Tlbi::All);
            return;
        }
        let mut i = 0;
        while i < other.len && i < SPANS {
            self.add(other.spans[i]);
            i += 1;
        }
    }
}

impl Default for Stale {
    fn default() -> Stale {
        Stale::new()
    }
}

/// Whether the ranges are no further apart than [`GAP`].
fn near(a: Span, b: Span) -> bool {
    (a.first <= b.last || a.first - b.last <= GAP) && (b.first <= a.last || b.first - a.last <= GAP)
}

/// The smallest range with both in it.
fn hull(a: Span, b: Span, asid: u32) -> Span {
    let first = if a.first < b.first { a.first } else { b.first };
    let last = if a.last > b.last { a.last } else { b.last };
    Span { asid, first, last }
}

/// Whether the range is of interest to an address space: its own ASID's or every ASID's, and any
/// at all when the space holds global pages.
pub fn concerns(span: Span, asid: u16, global: bool) -> bool {
    global || span.asid == EVERY || span.asid == asid as u32
}
