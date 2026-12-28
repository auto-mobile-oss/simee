//! Long mode's address translation for a software x86-64 CPU: the 4-level and 5-level page walk
//! with 4 KiB, 2 MiB and 1 GiB pages, access rights, reserved bits, accessed and dirty bits and
//! page fault error codes, and in [`tlb`] what a TLB may answer and what each instruction must drop
//! from it. No I/O and no dependencies.
//!
//! The guest writes every table entry and control register, and another vCPU may rewrite the tables
//! during a walk. Guest physical memory is reached only through [`Memory`]. Charon and Aeneas
//! translate this crate to Lean, and `verify/` proves:
//!
//! - neither [`walk`] nor a function of [`tlb`] panics or overflows, for any register, address, entry
//!   or memory;
//! - [`walk`] ends after at most one read and one compare-and-swap per level, whatever another vCPU
//!   does meanwhile. It reads only entries for the address in tables CR3 or a present entry it read
//!   names, and only ever adds the accessed and dirty bits to an entry it read;
//! - in memory nobody else writes, it returns the translation or the fault the tables state;
//! - after [`tlb::flush`], [`tlb::lookup`] finds no entry the invalidation drops, and every other
//!   entry is as it was.
//!
//! Not proved: that a translation is right when another vCPU rewrites the tables during the walk
//! (what it wrote is then in the answer or not, as on hardware).
//!
//! Written from the Intel SDM volume 3A (325384-093, chapters 4 and 5) and the AMD APM volume 2
//! (24593 revision 3.38, chapter 5); "SDM" and "APM" below are those.
//!
//! Not here: 32-bit and PAE paging (the x86 machine enters the kernel in long mode), protection
//! keys, shadow stacks, linear-address masking and page memory types. A CPU that uses this crate
//! must not report PKU, PKS, CET_SS or LAM in CPUID.
//!
//! Keep it inside the Rust that Aeneas translates (docs/verification.md "Writing a verified
//! crate"). `scripts/verify.sh` fails when a change here leaves the Lean model stale.
#![no_std]

pub mod tlb;

/// Paging-structure entry bits (SDM 5.5.4, tables 5-14 to 5-20; APM 5.4.1).
pub const PRESENT: u64 = 1 << 0;
pub const WRITABLE: u64 = 1 << 1;
pub const USER: u64 = 1 << 2;
pub const ACCESSED: u64 = 1 << 5;
pub const DIRTY: u64 = 1 << 6;
/// Maps a page at level 2 or 3. In a level 1 entry the same bit is PAT.
pub const PAGE_SIZE: u64 = 1 << 7;
pub const GLOBAL: u64 = 1 << 8;
pub const NO_EXECUTE: u64 = 1 << 63;
/// Bits 51:12, a table's address in CR3 and in an entry.
pub const ADDRESS: u64 = 0x000f_ffff_ffff_f000;

/// Page fault error code bits (SDM 5.7, figure 5-12; APM 8.4.2).
pub const FAULT_PRESENT: u32 = 1 << 0;
pub const FAULT_WRITE: u32 = 1 << 1;
pub const FAULT_USER: u32 = 1 << 2;
pub const FAULT_RESERVED: u32 = 1 << 3;
pub const FAULT_FETCH: u32 = 1 << 4;

/// Control register, EFER and RFLAGS bits paging reads (SDM 5.1.3).
pub const CR0_WP: u64 = 1 << 16;
pub const CR0_PG: u64 = 1 << 31;
pub const CR4_PSE: u64 = 1 << 4;
pub const CR4_PAE: u64 = 1 << 5;
pub const CR4_PGE: u64 = 1 << 7;
pub const CR4_LA57: u64 = 1 << 12;
pub const CR4_PCIDE: u64 = 1 << 17;
pub const CR4_SMEP: u64 = 1 << 20;
pub const CR4_SMAP: u64 = 1 << 21;
pub const CR4_PKE: u64 = 1 << 22;
pub const EFER_NXE: u64 = 1 << 11;
pub const RFLAGS_AC: u64 = 1 << 18;

/// Guest physical memory, as one vCPU's walk reaches it.
///
/// `&mut self` is the vCPU's own handle: other vCPUs may write the memory behind it at any time.
pub trait Memory {
    /// The 8-byte little-endian word at `address`, a multiple of 8, read in one access. `None` when
    /// no memory answers there.
    fn read(&mut self, address: u64) -> Option<u64>;

    /// Stores `new` at `address` if it still holds `old`, atomically for every vCPU, and says
    /// whether it did. Memory that ignores writes says it did.
    fn compare_exchange(&mut self, address: u64, old: u64, new: u64) -> bool;
}

/// What an access does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operation {
    Read,
    /// A write, or the read of a read-modify-write.
    Write,
    Fetch,
}

/// Who makes an access (SDM 5.6.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum By {
    /// CPL 3.
    User,
    /// CPL 0 to 2.
    Supervisor,
    /// The CPU itself, at any CPL: the GDT, LDT, IDT and TSS. EFLAGS.AC doesn't lift SMAP for it.
    Implicit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Access {
    pub kind: Operation,
    pub by: By,
}

/// What this CPU reports in CPUID about paging (SDM 5.1.4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cpu {
    /// MAXPHYADDR; 52 or more reserves no address bit.
    pub physical_bits: u8,
    /// 1 GiB pages.
    pub huge_pages: bool,
}

/// The registers' part in a translation, in long mode with paging on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Paging {
    pub cpu: Cpu,
    /// CR3; only bits 51:12 are read here.
    pub cr3: u64,
    /// CR4.LA57: 5 levels.
    pub la57: bool,
    /// CR0.WP.
    pub write_protect: bool,
    /// EFER.NXE.
    pub no_execute: bool,
    pub smep: bool,
    pub smap: bool,
    /// CR4.PGE.
    pub global_pages: bool,
    /// EFLAGS.AC.
    pub alignment_check: bool,
}

impl Paging {
    pub fn new(cpu: Cpu, cr0: u64, cr3: u64, cr4: u64, efer: u64, rflags: u64) -> Paging {
        Paging {
            cpu,
            cr3,
            la57: cr4 & CR4_LA57 != 0,
            write_protect: cr0 & CR0_WP != 0,
            no_execute: efer & EFER_NXE != 0,
            smep: cr4 & CR4_SMEP != 0,
            smap: cr4 & CR4_SMAP != 0,
            global_pages: cr4 & CR4_PGE != 0,
            alignment_check: rflags & RFLAGS_AC != 0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Size {
    /// 4 KiB.
    Small,
    /// 2 MiB.
    Large,
    /// 1 GiB.
    Huge,
}

/// The page offset's bits in an address: the page's size less one.
pub fn offset_mask(size: Size) -> u64 {
    match size {
        Size::Small => 0xfff,
        Size::Large => 0x1f_ffff,
        Size::Huge => 0x3fff_ffff,
    }
}

/// A page and its access rights, as the tables state them: what SDM 5.10.2.2 lets a TLB hold.
/// Whether an access is allowed also depends on the registers: [`allows`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Page {
    /// The page's physical address.
    pub frame: u64,
    pub size: Size,
    /// R/W is 1 in every entry of the walk.
    pub writable: bool,
    /// U/S is 1 in every entry.
    pub user: bool,
    /// XD is 1 in any entry.
    pub no_execute: bool,
    /// G is 1 in the entry that maps the page, and CR4.PGE is set.
    pub global: bool,
    /// The dirty bit is set in the tables. A write through a page without it must walk again.
    pub dirty: bool,
}

/// The physical address `va` has in `page`.
pub fn physical(page: Page, va: u64) -> u64 {
    page.frame | (va & offset_mask(page.size))
}

/// Whether the bits a walk doesn't translate repeat the highest one it does: bits 63:47, or 63:56
/// with 5 levels, are all equal (SDM 4.5, APM 5.3.1).
pub fn is_canonical(va: u64, la57: bool) -> bool {
    if la57 {
        let top = va >> 56;
        top == 0 || top == 0xff
    } else {
        let top = va >> 47;
        top == 0 || top == 0x1_ffff
    }
}

/// Where a walk stands: the table to read next and the rights of the entries so far.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cursor {
    /// The table's physical address.
    pub table: u64,
    /// 5 for a PML5 down to 1 for a page table.
    pub level: u8,
    pub writable: bool,
    pub user: bool,
    pub no_execute: bool,
}

/// A walk's start: the table CR3 names (SDM 5.5.4).
pub fn root(paging: &Paging) -> Cursor {
    Cursor { table: paging.cr3 & ADDRESS, level: if paging.la57 { 5 } else { 4 }, writable: true, user: true, no_execute: false }
}

/// The address of the entry for `va` in the `level` table at `table`: nine bits of `va` pick one of
/// 512 entries (SDM 5.5.4). Any `level` above 4 is a PML5.
pub fn entry_address(table: u64, level: u8, va: u64) -> u64 {
    let number = if level <= 1 {
        va >> 12
    } else if level == 2 {
        va >> 21
    } else if level == 3 {
        va >> 30
    } else if level == 4 {
        va >> 39
    } else {
        va >> 48
    };
    table | ((number & 0x1ff) << 3)
}

/// What a table entry leads to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    NotPresent,
    /// Present, with a reserved bit set.
    Reserved,
    Table(Cursor),
    Page(Page),
}

/// The entry's address bits this CPU doesn't have, 51:MAXPHYADDR (SDM 5.5.4).
pub fn address_beyond(physical_bits: u8) -> u64 {
    if physical_bits >= 52 { 0 } else { ADDRESS & !((1u64 << physical_bits) - 1) }
}

/// The size of the page a present entry at `level` maps, or `None` when it names another table
/// (SDM 5.5.4).
pub fn maps(level: u8, entry: u64) -> Option<Size> {
    if level <= 1 {
        Some(Size::Small)
    } else if entry & PAGE_SIZE == 0 {
        None
    } else if level == 2 {
        Some(Size::Large)
    } else {
        Some(Size::Huge)
    }
}

/// Whether a present entry at `level` sets a reserved bit. The list is SDM 5.5.4's: the address
/// bits past MAXPHYADDR; XD while EFER.NXE is 0; PS in a PML5E or PML4E, and in a PDPTE of a CPU
/// without 1 GiB pages; and in an entry that maps a large page, the address bits below it, but not
/// bit 12, which is PAT.
pub fn sets_reserved(paging: &Paging, level: u8, entry: u64) -> bool {
    if entry & address_beyond(paging.cpu.physical_bits) != 0 {
        return true;
    }
    if !paging.no_execute && entry & NO_EXECUTE != 0 {
        return true;
    }
    match maps(level, entry) {
        None => false,
        Some(Size::Small) => false,
        Some(Size::Large) => entry & 0x001f_e000 != 0,
        Some(Size::Huge) => level > 3 || !paging.cpu.huge_pages || entry & 0x3fff_e000 != 0,
    }
}

/// Follows one entry, read from the table `at` names. The rights of a walk are the AND of its R/W
/// and U/S bits and the OR of its XD bits (SDM 5.6.1 and 5.10.2.2, APM 5.6).
pub fn step(paging: &Paging, at: Cursor, entry: u64) -> Step {
    // Reserved bits aren't checked in an entry that isn't present (SDM 5.7).
    if entry & PRESENT == 0 {
        return Step::NotPresent;
    }
    if sets_reserved(paging, at.level, entry) {
        return Step::Reserved;
    }
    let writable = at.writable && entry & WRITABLE != 0;
    let user = at.user && entry & USER != 0;
    let no_execute = at.no_execute || entry & NO_EXECUTE != 0;
    match maps(at.level, entry) {
        Some(size) => Step::Page(Page {
            frame: entry & ADDRESS & !offset_mask(size),
            size,
            writable,
            user,
            no_execute,
            global: paging.global_pages && entry & GLOBAL != 0,
            dirty: entry & DIRTY != 0,
        }),
        // An entry at level 1 always maps a page, so `level` is at least 2.
        None => Step::Table(Cursor { table: entry & ADDRESS, level: at.level - 1, writable, user, no_execute }),
    }
}

/// Whether the registers let `access` use `page` (SDM 5.6.1, APM 5.6).
pub fn allows(paging: &Paging, page: Page, access: Access) -> bool {
    let supervisor = match access.by {
        By::User => false,
        By::Supervisor => true,
        By::Implicit => true,
    };
    // User mode never reaches a supervisor page.
    if !supervisor && !page.user {
        return false;
    }
    match access.kind {
        // SMEP: supervisor mode doesn't execute user pages.
        Operation::Fetch => !(supervisor && page.user && paging.smep) && !(paging.no_execute && page.no_execute),
        Operation::Read => !blocked_by_smap(paging, page, access.by),
        // Supervisor writes ignore R/W while CR0.WP is 0.
        Operation::Write => !blocked_by_smap(paging, page, access.by) && (page.writable || (supervisor && !paging.write_protect)),
    }
}

/// SMAP: supervisor mode doesn't touch a user page's data, unless EFLAGS.AC is set and the access is
/// explicit (SDM 5.6.1, APM 5.6.6).
fn blocked_by_smap(paging: &Paging, page: Page, by: By) -> bool {
    match by {
        By::User => false,
        By::Supervisor => paging.smap && page.user && !paging.alignment_check,
        By::Implicit => paging.smap && page.user,
    }
}

/// The error code of a page fault `access` causes (SDM 5.7). `cause` is [`FAULT_PRESENT`] and
/// [`FAULT_RESERVED`] as they apply; the rest describes the access. The fetch bit is reported only
/// while SMEP or NXE is on.
pub fn fault_code(paging: &Paging, access: Access, cause: u32) -> u32 {
    let user = match access.by {
        By::User => FAULT_USER,
        By::Supervisor => 0,
        By::Implicit => 0,
    };
    let kind = match access.kind {
        Operation::Read => 0,
        Operation::Write => FAULT_WRITE,
        Operation::Fetch => {
            if paging.smep || paging.no_execute {
                FAULT_FETCH
            } else {
                0
            }
        }
    };
    cause | user | kind
}

/// How a walk ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The access may go ahead, to [`physical`]; the page may be cached.
    Mapped(Page),
    /// #GP(0), or #SS(0) for an access through SS (SDM 4.5.1).
    NotCanonical,
    /// #PF with this error code; the caller sets CR2 to the address.
    Fault(u32),
    /// The tables lead to this address, where no memory answers: the machine decides what a read
    /// there gives.
    NoMemory(u64),
    /// Another vCPU changed an entry before its accessed or dirty bit was set. Walk again: the
    /// caller loops, so it can stop for an interrupt.
    Again,
}

/// Translates `va` for `access`. An access that crosses a page needs a walk for each page.
///
/// Each entry the walk goes through gets its accessed bit, and the entry that maps the page its
/// dirty bit for a write, before the access happens (SDM 5.8, APM 5.4.2). Both are set with a
/// compare-and-swap against the entry that was checked, so a change by another vCPU is never lost
/// and never missed. An entry that isn't present or sets a reserved bit is left as it is, and so is
/// the last one when its rights refuse the access.
pub fn walk<M: Memory>(memory: &mut M, paging: &Paging, va: u64, access: Access) -> Outcome {
    if !is_canonical(va, paging.la57) {
        return Outcome::NotCanonical;
    }
    let mut at = root(paging);
    loop {
        let address = entry_address(at.table, at.level, va);
        let entry = match memory.read(address) {
            Some(entry) => entry,
            None => return Outcome::NoMemory(address),
        };
        match step(paging, at, entry) {
            Step::NotPresent => return Outcome::Fault(fault_code(paging, access, 0)),
            Step::Reserved => return Outcome::Fault(fault_code(paging, access, FAULT_PRESENT | FAULT_RESERVED)),
            Step::Table(next) => {
                if !mark(memory, address, entry, ACCESSED) {
                    return Outcome::Again;
                }
                at = next;
            }
            Step::Page(page) => return arrive(memory, paging, access, address, entry, page),
        }
    }
}

/// The end of a walk that found `page` in the `entry` at `address`.
fn arrive<M: Memory>(memory: &mut M, paging: &Paging, access: Access, address: u64, entry: u64, page: Page) -> Outcome {
    if !allows(paging, page, access) {
        return Outcome::Fault(fault_code(paging, access, FAULT_PRESENT));
    }
    let writes = match access.kind {
        Operation::Read => false,
        Operation::Write => true,
        Operation::Fetch => false,
    };
    let bits = if writes { ACCESSED | DIRTY } else { ACCESSED };
    if !mark(memory, address, entry, bits) {
        return Outcome::Again;
    }
    Outcome::Mapped(Page { dirty: page.dirty || writes, ..page })
}

/// Sets `bits` in the entry at `address`, if it still is `entry`; writes nothing when they are set.
fn mark<M: Memory>(memory: &mut M, address: u64, entry: u64, bits: u64) -> bool {
    if entry & bits == bits { true } else { memory.compare_exchange(address, entry, entry | bits) }
}

#[cfg(test)]
mod tests;
