//! What a TLB may answer and what must leave it (SDM 5.10, APM 5.5). An entry carries the PCID it
//! was cached under; a global one answers under every PCID.
//!
//! These rules work on any slice of slots, so a caller can keep a table of its own shape: an
//! invalidation goes over all of it. The walk caches nothing else, so there are no paging-structure
//! caches to invalidate. A TLB belongs to one vCPU: a shootdown is the guest's interrupt.
//!
//! The manuals let a CPU drop more than they ask. Where Intel and AMD differ, an instruction drops
//! what either asks.

use crate::{
    Access, CR0_PG, CR4_PAE, CR4_PCIDE, CR4_PGE, CR4_PKE, CR4_PSE, CR4_SMEP, Operation, Page, Paging, allows, is_canonical, offset_mask,
};

/// A cached translation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Entry {
    /// The page's linear address.
    pub base: u64,
    /// The PCID current when it was cached.
    pub pcid: u16,
    pub page: Page,
}

/// The entry to cache for `page`, which [`walk`](crate::walk) found for `va` under `pcid`.
pub fn entry(va: u64, pcid: u16, page: Page) -> Entry {
    Entry { base: va & !offset_mask(page.size), pcid, page }
}

/// Whether `va` is in the entry's page (SDM 5.10.2.1).
pub fn covers(entry: Entry, va: u64) -> bool {
    va & !offset_mask(entry.page.size) == entry.base
}

/// Whether the entry translates `va` under `pcid` (SDM 5.10.1 and 5.10.2.4).
pub fn answers(entry: Entry, va: u64, pcid: u16) -> bool {
    covers(entry, va) && (entry.page.global || entry.pcid == pcid)
}

/// Whether `access` may go through a cached page without a walk. When it may not, walk before
/// faulting: the tables may allow by now what the entry refuses (APM 5.5.3, "Use of Cached Entries
/// When Reporting a Page Fault Exception"), and a first write has to set the dirty bit (SDM 5.8).
pub fn usable(paging: &Paging, page: Page, access: Access) -> bool {
    let ready = match access.kind {
        Operation::Read => true,
        Operation::Write => page.dirty,
        Operation::Fetch => true,
    };
    ready && allows(paging, page, access)
}

/// The PCID in use: CR3's bits 11:0, or 0 while CR4.PCIDE is 0 (SDM 5.10.1).
pub fn current_pcid(cr3: u64, cr4: u64) -> u16 {
    if cr4 & CR4_PCIDE == 0 { 0 } else { (cr3 & 0xfff) as u16 }
}

/// The entries an instruction drops.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flush {
    Nothing,
    /// Every entry, global ones too.
    All,
    /// Every entry but global ones, under every PCID.
    NotGlobal,
    /// The entries of one PCID, except global ones.
    Pcid(u16),
    /// The entries for the page `va` is in, of any size: one PCID's, and global ones whichever
    /// PCID they were cached under.
    Page {
        va: u64,
        pcid: u16,
    },
    /// The same, except global ones.
    PageNotGlobal {
        va: u64,
        pcid: u16,
    },
}

/// Whether `what` drops `entry`.
pub fn drops(what: Flush, entry: Entry) -> bool {
    match what {
        Flush::Nothing => false,
        Flush::All => true,
        Flush::NotGlobal => !entry.page.global,
        Flush::Pcid(pcid) => !entry.page.global && entry.pcid == pcid,
        Flush::Page { va, pcid } => answers(entry, va, pcid),
        Flush::PageNotGlobal { va, pcid } => !entry.page.global && answers(entry, va, pcid),
    }
}

/// INVLPG of `va`, and what a page fault at `va` drops before it is delivered (SDM 5.10.4.1).
/// INVLPG doesn't fault on an address that isn't canonical, and nothing is cached for one
/// (SDM 4.5.4).
pub fn invlpg(va: u64, pcid: u16) -> Flush {
    Flush::Page { va, pcid }
}

/// INVPCID with the type in its register operand and the descriptor's two halves, or `None` for
/// #GP(0) (SDM volume 2A, INVPCID; SDM 4.5.4 and 5.10.4.1). `la57` is whether this CPU has 5-level
/// paging, on or not. The caller checks CPL and CPUID.
pub fn invpcid(kind: u64, low: u64, va: u64, cr4: u64, la57: bool) -> Option<Flush> {
    if kind > 3 || low > 0xfff {
        return None;
    }
    if kind == 2 {
        return Some(Flush::All);
    }
    if kind == 3 {
        return Some(Flush::NotGlobal);
    }
    if cr4 & CR4_PCIDE == 0 && low != 0 {
        return None;
    }
    let pcid = low as u16;
    if kind == 1 {
        return Some(Flush::Pcid(pcid));
    }
    if is_canonical(va, la57) { Some(Flush::PageNotGlobal { va, pcid }) } else { None }
}

/// MOV to CR3 of `source` (SDM 5.10.4.1, APM 5.5.1). Bit 63 keeps the new PCID's entries and isn't
/// stored in CR3; without CR4.PCIDE it is reserved, and the caller has raised #GP(0).
pub fn mov_cr3(source: u64, cr4: u64) -> Flush {
    if cr4 & CR4_PCIDE != 0 && source >> 63 != 0 { Flush::Nothing } else { Flush::Pcid(current_pcid(source, cr4)) }
}

/// MOV to CR4. Everything goes when PGE changes or PCIDE is cleared (SDM 5.10.4.1), when PAE or PSE
/// changes or PKE is set (APM 5.5.3), and when SMEP is set: SDM 5.10.4.1 asks that of the current
/// PCID only, and doesn't except global entries.
pub fn mov_cr4(old: u64, new: u64) -> Flush {
    let changed = old ^ new;
    if changed & (CR4_PGE | CR4_PAE | CR4_PSE) != 0 || changed & old & CR4_PCIDE != 0 || changed & new & (CR4_SMEP | CR4_PKE) != 0 {
        Flush::All
    } else {
        Flush::Nothing
    }
}

/// MOV to CR0. Everything goes when PG changes: SDM 5.10.4.1 asks it of clearing PG, APM 5.5.3 of
/// any change. WP needs nothing, since [`allows`] reads it at every access.
pub fn mov_cr0(old: u64, new: u64) -> Flush {
    if (old ^ new) & CR0_PG != 0 { Flush::All } else { Flush::Nothing }
}

/// `slot` after `what`: empty if it holds an entry `what` drops.
fn keep(slot: Option<Entry>, what: Flush) -> Option<Entry> {
    match slot {
        Some(entry) if !drops(what, entry) => slot,
        _ => None,
    }
}

/// Whether `slot` holds an entry that translates `va` under `pcid`.
fn hit(slot: Option<Entry>, va: u64, pcid: u16) -> bool {
    match slot {
        Some(entry) => answers(entry, va, pcid),
        None => false,
    }
}

/// Drops from `slots` what `what` drops.
pub fn flush(slots: &mut [Option<Entry>], what: Flush) {
    let mut i = 0;
    while i < slots.len() {
        slots[i] = keep(slots[i], what);
        i += 1;
    }
}

/// The first entry in `slots` that translates `va` under `pcid`. When several do, after the guest
/// changed a page's size without an invalidation, any may be used (SDM 5.10.2.3).
pub fn lookup(slots: &[Option<Entry>], va: u64, pcid: u16) -> Option<Entry> {
    let mut i = 0;
    while i < slots.len() {
        let slot = slots[i];
        if hit(slot, va, pcid) {
            return slot;
        }
        i += 1;
    }
    None
}
