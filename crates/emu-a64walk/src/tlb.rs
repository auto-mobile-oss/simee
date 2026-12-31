//! What a TLB of the EL1&0 stage 1 regime may answer, and what each TLBI operation drops (D8.14,
//! "TLB maintenance"). The TLB is the caller's slice of slots; how it picks a slot is the caller's.
//!
//! An entry holds one page or block the walk answered, never a table descriptor, so the operations
//! that only drop last level entries (VALE1, VAALE1) drop what VAE1 and VAAE1 do, and the Inner
//! Shareable forms drop it on every vCPU. Call [`crate::in_range`] before [`lookup`]: the bits above
//! bit 55 are not part of an entry's address.

use super::{Page, offset_mask};

/// Address bits 55:0, what an entry and a TLBI operand compare.
pub const COMPARED: u64 = 0x00ff_ffff_ffff_ffff;

/// A cached page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Entry {
    /// The first address of the page, bits 55:0.
    pub base: u64,
    /// The ASID it was walked under; a global entry answers for every ASID.
    pub asid: u16,
    pub page: Page,
}

/// The entry to cache for the page `va` is in.
pub fn entry(va: u64, asid: u16, page: Page) -> Entry {
    Entry { base: va & COMPARED & !offset_mask(page.shift), asid, page }
}

/// What an operation drops.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tlbi {
    /// VMALLE1: everything.
    All,
    /// ASIDE1: an ASID's entries, not the global ones.
    Asid(u16),
    /// VAE1 and VALE1: what translates the address under the ASID, global entries too.
    Address { va: u64, asid: u16 },
    /// VAAE1 and VAALE1: what translates the address under any ASID.
    EveryAsid { va: u64 },
}

/// The address and ASID a TLBI by address names in its register: bits 43:0 are address bits 55:12,
/// and bits 63:48 the ASID, of which TCR_EL1.AS = 0 uses 8. The TTL hint is ignored.
pub fn operand(register: u64, sixteen: bool) -> (u64, u16) {
    let va = (register & 0x0000_0fff_ffff_ffff) << 12;
    (va, super::asid_of(register, sixteen))
}

/// How many operations a [`Batch`] keeps apart.
pub const BATCH: usize = 32;

/// Operations one vCPU's TLB instructions broadcast and another has still to make. A guest may run
/// any number of them before the `DSB` that completes them, so past [`BATCH`] the batch becomes
/// the one operation that drops everything, which is always allowed (D8.14: an implementation may
/// drop any entry at any time).
#[derive(Clone, Copy)]
pub struct Batch {
    pub items: [Tlbi; BATCH],
    /// How many of `items` are in it.
    pub len: usize,
}

impl Batch {
    pub const fn new() -> Batch {
        Batch { items: [Tlbi::All; BATCH], len: 0 }
    }

    /// Adds `what`. What the batch drops afterwards is all it dropped before and all `what` drops.
    pub fn push(&mut self, what: Tlbi) {
        if self.len == 1 && matches!(self.items[0], Tlbi::All) {
            return;
        }
        if matches!(what, Tlbi::All) || self.len >= BATCH {
            self.items[0] = Tlbi::All;
            self.len = 1;
        } else {
            self.items[self.len] = what;
            self.len += 1;
        }
    }
}

impl Default for Batch {
    fn default() -> Batch {
        Batch::new()
    }
}

/// Whether `va` is in the entry's page.
pub fn covers(held: Entry, va: u64) -> bool {
    va & COMPARED & !offset_mask(held.page.shift) == held.base
}

/// Whether the entry translates `va` under `asid`.
pub fn answers(held: Entry, va: u64, asid: u16) -> bool {
    covers(held, va) && (held.page.global || held.asid == asid)
}

/// Whether the operation drops the entry.
pub fn drops(what: Tlbi, held: Entry) -> bool {
    match what {
        Tlbi::All => true,
        Tlbi::Asid(asid) => !held.page.global && held.asid == asid,
        Tlbi::Address { va, asid } => answers(held, va, asid),
        Tlbi::EveryAsid { va } => covers(held, va),
    }
}

/// What the operation leaves in a slot.
// No closure: Aeneas has no model of one.
#[allow(clippy::manual_filter)]
pub fn keep(slot: Option<Entry>, what: Tlbi) -> Option<Entry> {
    match slot {
        None => None,
        Some(held) => {
            if drops(what, held) {
                None
            } else {
                Some(held)
            }
        }
    }
}

/// Drops from every slot what the operation drops.
pub fn flush(slots: &mut [Option<Entry>], what: Tlbi) {
    let mut i = 0;
    while i < slots.len() {
        slots[i] = keep(slots[i], what);
        i += 1;
    }
}

/// Whether a slot's entry translates `va` under `asid`.
pub fn hit(slot: Option<Entry>, va: u64, asid: u16) -> bool {
    match slot {
        None => false,
        Some(held) => answers(held, va, asid),
    }
}

/// An entry that translates `va` under `asid`, if a slot has one.
pub fn lookup(slots: &[Option<Entry>], va: u64, asid: u16) -> Option<Entry> {
    let mut i = 0;
    while i < slots.len() {
        if hit(slots[i], va, asid) {
            return slots[i];
        }
        i += 1;
    }
    None
}
