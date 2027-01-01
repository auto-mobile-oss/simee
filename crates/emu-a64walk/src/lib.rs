//! AArch64 stage 1 address translation for the EL1&0 regime of a software CPU: the translation table
//! walk with 4 KiB and 16 KiB granules over TTBR0 and TTBR1, block and page descriptors, permissions,
//! the access flag and the fault syndromes, and in [`tlb`] what each TLBI operation must drop. No
//! I/O and no dependencies.
//!
//! The guest writes every descriptor and register, and another vCPU may rewrite the tables during a
//! walk. Guest physical memory is reached only through [`Memory`]. Charon and Aeneas translate this
//! crate to Lean, and `verify/` proves:
//!
//! - no function here or in [`tlb`] panics or overflows, for any register, address, descriptor or
//!   memory;
//! - [`walk`] ends after at most one read per level, whatever another vCPU does meanwhile, and reads
//!   only descriptors for the address in tables a TTBR or a table descriptor it read names;
//! - [`allows`] is the manual's permission table;
//! - [`Translation::new`] sets a half's `unprivileged_faults` from TCR_EL1 bit 55 (E0PD0) and 56
//!   (E0PD1) and no other bit (`new_e0pd`); [`el0_blocked`] holds exactly for an unprivileged access
//!   to a half with it set (`el0_blocked_eq`); and when it holds, [`walk`] answers a level 0
//!   translation fault and reads nothing, in any memory (`walk_blocked`);
//! - after [`tlb::flush`], [`tlb::lookup`] finds no entry the operation drops, and every other entry
//!   is as it was.
//!
//! Not proved: that the page or fault [`walk`] answers is the one the tables state (the unit tests
//! check that on examples).
//!
//! Written from the Arm Architecture Reference Manual for A-profile (DDI 0487), chapter D8, "The
//! AArch64 Virtual Memory System Architecture", and the register descriptions of TCR_EL1, TTBR0_EL1,
//! SCTLR_EL1 and ESR_EL1.
//!
//! Not here: stage 2, EL2 and EL3 regimes, stage 1 disabled (SCTLR_EL1.M = 0, the caller's flat
//! map), big-endian walks, memory attributes beyond the index and shareability, and these features,
//! which a CPU that uses this crate must not report in its ID registers: the 64 KiB granule, 52-bit
//! addresses (LPA, LVA, LPA2), small translation tables (TTST), hardware access and dirty flags
//! (HAFDBS, so the walk never writes memory), hierarchical permission disables (HPDS), permission
//! indirection and overlays, PAN3, pointer authentication's TBID, BTI's guarded pages, and
//! range and outer shareable TLBI. (`FEAT_E0PD` is here: see [`el0_blocked`].)
//!
//! Where the manual leaves a choice to the implementation: a TG0 or TG1 naming a granule that isn't
//! here reads as 4 KiB, and a T0SZ or T1SZ outside 16 to 39 reads as the nearest of the two.
//!
//! Keep it inside the Rust that Aeneas translates (docs/verification.md "Writing a verified
//! crate"). `scripts/verify.sh` fails when a change here leaves the Lean model stale.
#![no_std]
#![forbid(unsafe_code)]

pub mod stale;
pub mod tlb;

/// Descriptor bits (D8.3, "Translation table descriptor formats").
pub const VALID: u64 = 1 << 0;
/// At levels 0 to 2, a table rather than a block. At level 3 it must be set.
pub const TABLE_OR_PAGE: u64 = 1 << 1;
/// AP\[1\]: EL0 has the data access that EL1 has.
pub const AP_EL0: u64 = 1 << 6;
/// AP\[2\]: read-only.
pub const AP_READ_ONLY: u64 = 1 << 7;
/// The access flag.
pub const AF: u64 = 1 << 10;
/// nG: the entry belongs to one ASID.
pub const NOT_GLOBAL: u64 = 1 << 11;
pub const PXN: u64 = 1 << 53;
pub const UXN: u64 = 1 << 54;
/// Table descriptor bits that limit every level below (D8.4, "hierarchical permissions").
pub const PXN_TABLE: u64 = 1 << 59;
pub const UXN_TABLE: u64 = 1 << 60;
/// APTable\[0\]: no EL0 data access below.
pub const AP_TABLE_NO_EL0: u64 = 1 << 61;
/// APTable\[1\]: no writes below.
pub const AP_TABLE_READ_ONLY: u64 = 1 << 62;
/// Bits 47:0, an address in a TTBR or a descriptor.
pub const ADDRESS: u64 = 0x0000_ffff_ffff_ffff;

/// TCR_EL1 bits (D24.2, "TCR_EL1").
pub const TCR_EPD0: u64 = 1 << 7;
pub const TCR_A1: u64 = 1 << 22;
pub const TCR_EPD1: u64 = 1 << 23;
pub const TCR_AS: u64 = 1 << 36;
pub const TCR_TBI0: u64 = 1 << 37;
pub const TCR_TBI1: u64 = 1 << 38;
/// E0PD0 and E0PD1 (`FEAT_E0PD`): unprivileged accesses to the half fault.
pub const TCR_E0PD0: u64 = 1 << 55;
pub const TCR_E0PD1: u64 = 1 << 56;
/// SCTLR_EL1.WXN: what is writable is never executable.
pub const SCTLR_WXN: u64 = 1 << 19;

/// Guest physical memory, as one vCPU's walk reaches it.
///
/// `&mut self` is the vCPU's own handle: other vCPUs may write the memory behind it at any time.
pub trait Memory {
    /// The 8-byte little-endian word at `address`, a multiple of 8, read in one access. `None` when
    /// no memory answers there.
    fn read(&mut self, address: u64) -> Option<u64>;
}

/// A translation granule.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Granule {
    /// 4 KiB.
    Small,
    /// 16 KiB.
    Medium,
}

/// The page offset's width.
pub fn granule_shift(granule: Granule) -> u32 {
    match granule {
        Granule::Small => 12,
        Granule::Medium => 14,
    }
}

/// The lowest address bit the table index of `level` (0 to 3) uses: a table is one granule of
/// 8-byte descriptors, so each level takes three bits fewer than the granule's width (D8.2). Any
/// `level` above 2 is level 3.
pub fn level_shift(granule: Granule, level: u8) -> u32 {
    let page = granule_shift(granule);
    let stride = page - 3;
    let above: u32 = if level == 0 {
        3
    } else if level == 1 {
        2
    } else if level == 2 {
        1
    } else {
        0
    };
    page + stride * above
}

/// What one TTBR and its TCR_EL1 fields say.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Half {
    pub ttbr: u64,
    pub granule: Granule,
    /// TxSZ, 16 to 39: the half's addresses are `64 - size` bits wide.
    pub size: u8,
    /// EPDx: a miss here is a translation fault, with no walk.
    pub disabled: bool,
    /// TBIx: the top byte of an address is not translated.
    pub top_byte_ignored: bool,
    /// E0PDx: an unprivileged access faults without a walk ([`el0_blocked`]).
    pub unprivileged_faults: bool,
}

/// The registers' part in a translation, with stage 1 enabled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Translation {
    /// The half for addresses with bit 55 clear.
    pub lower: Half,
    /// The half for addresses with bit 55 set.
    pub upper: Half,
    /// The output address size: the smaller of TCR_EL1.IPS and what the CPU implements.
    pub physical_bits: u8,
    /// SCTLR_EL1.WXN.
    pub write_never_execute: bool,
    /// PSTATE.PAN.
    pub privileged_access_never: bool,
    /// The current ASID.
    pub asid: u16,
}

/// TxSZ as this CPU reads it (D8.1, "input address size").
// `clamp` is `Ord`'s, which Aeneas has no model of.
#[allow(clippy::manual_clamp)]
fn region_size(field: u64) -> u8 {
    let size = (field & 0x3f) as u8;
    if size < 16 {
        16
    } else if size > 39 {
        39
    } else {
        size
    }
}

/// TCR_EL1.IPS, bits 34:32, in bits. The 52-bit and larger encodings give 48 here.
fn output_size(field: u64) -> u8 {
    let ips = field & 7;
    if ips == 0 {
        32
    } else if ips == 1 {
        36
    } else if ips == 2 {
        40
    } else if ips == 3 {
        42
    } else if ips == 4 {
        44
    } else {
        48
    }
}

/// The ASID in a TTBR or a TLBI operand, bits 63:48, of which TCR_EL1.AS = 0 uses 8.
pub fn asid_of(register: u64, sixteen: bool) -> u16 {
    let asid = (register >> 48) as u16;
    if sixteen { asid } else { asid & 0xff }
}

impl Translation {
    /// `physical_bits` is the CPU's ID_AA64MMFR0_EL1.PARange, in bits; `pan` is PSTATE.PAN.
    pub fn new(physical_bits: u8, tcr: u64, ttbr0: u64, ttbr1: u64, sctlr: u64, pan: bool) -> Translation {
        // TG0 and TG1 encode the granules differently (D24.2).
        let granule0 = if (tcr >> 14) & 3 == 2 { Granule::Medium } else { Granule::Small };
        let granule1 = if (tcr >> 30) & 3 == 1 { Granule::Medium } else { Granule::Small };
        let ips = output_size(tcr >> 32);
        let tagged = if tcr & TCR_A1 != 0 { ttbr1 } else { ttbr0 };
        Translation {
            lower: Half {
                ttbr: ttbr0,
                granule: granule0,
                size: region_size(tcr),
                disabled: tcr & TCR_EPD0 != 0,
                top_byte_ignored: tcr & TCR_TBI0 != 0,
                unprivileged_faults: tcr & TCR_E0PD0 != 0,
            },
            upper: Half {
                ttbr: ttbr1,
                granule: granule1,
                size: region_size(tcr >> 16),
                disabled: tcr & TCR_EPD1 != 0,
                top_byte_ignored: tcr & TCR_TBI1 != 0,
                unprivileged_faults: tcr & TCR_E0PD1 != 0,
            },
            physical_bits: if ips < physical_bits { ips } else { physical_bits },
            write_never_execute: sctlr & SCTLR_WXN != 0,
            privileged_access_never: pan,
            asid: asid_of(tagged, tcr & TCR_AS != 0),
        }
    }
}

/// What an access does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reach {
    Read,
    Write,
    /// A read and a write by one instruction (an atomic, a compare-and-swap).
    Atomic,
    Fetch,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Access {
    pub reach: Reach,
    /// Checked with EL0's permissions: made at EL0, or by LDTR and STTR at EL1.
    pub unprivileged: bool,
}

/// Why a translation faults.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cause {
    AddressSize,
    Translation,
    AccessFlag,
    Permission,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Abort {
    pub cause: Cause,
    /// The level of the descriptor at fault, 0 to 3; 0 also for a TTBR or an address out of range.
    pub level: u8,
    /// ESR_EL1.WnR: the fault is the write's.
    pub write: bool,
}

/// The fault status code, DFSC or IFSC, of a fault (D24.2, "ESR_EL1").
pub fn status(cause: Cause, level: u8) -> u8 {
    let base: u8 = match cause {
        Cause::AddressSize => 0x00,
        Cause::Translation => 0x04,
        Cause::AccessFlag => 0x08,
        Cause::Permission => 0x0c,
    };
    base | (level & 3)
}

/// The fault status code of a synchronous external abort on a walk, for [`Walked::NoMemory`].
pub fn external_status(level: u8) -> u8 {
    0x14 | (level & 3)
}

/// ESR_EL1 for an instruction or data abort (D24.2): the exception class, IL set, and in the ISS
/// WnR and the fault status code. ISV is 0: the instruction's syndrome isn't given. `from_el0` is
/// the exception level the abort is taken from.
pub fn syndrome(status: u8, access: Access, write: bool, from_el0: bool) -> u32 {
    let fetch = match access.reach {
        Reach::Read => false,
        Reach::Write => false,
        Reach::Atomic => false,
        Reach::Fetch => true,
    };
    let class: u32 = if fetch {
        if from_el0 { 0x20 } else { 0x21 }
    } else if from_el0 {
        0x24
    } else {
        0x25
    };
    let written: u32 = if write { 1 << 6 } else { 0 };
    (class << 26) | (1 << 25) | written | ((status & 0x3f) as u32)
}

/// A page or block and its permissions, as the tables state them: what a TLB may hold. Whether an
/// access is allowed also depends on the registers: [`allows`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Page {
    /// The output address of the page or block.
    pub frame: u64,
    /// Its size is `1 << shift` bytes.
    pub shift: u32,
    /// The level of its descriptor.
    pub level: u8,
    /// EL0 has data access: AP\[1\], and no APTable\[0\] above.
    pub el0: bool,
    /// AP\[2\] or an APTable\[1\] above.
    pub read_only: bool,
    /// UXN or a UXNTable above.
    pub uxn: bool,
    /// PXN or a PXNTable above.
    pub pxn: bool,
    /// nG is 0: the entry answers for every ASID.
    pub global: bool,
    /// AttrIndx, the field of MAIR_EL1.
    pub attribute: u8,
    /// SH.
    pub shareability: u8,
}

/// The output address `va` has in `page`.
pub fn physical(page: Page, va: u64) -> u64 {
    page.frame | (va & offset_mask(page.shift))
}

/// The offset bits of a page of `1 << shift` bytes; all of them for a `shift` of 64 or more.
pub fn offset_mask(shift: u32) -> u64 {
    if shift >= 64 { u64::MAX } else { (1u64 << shift) - 1 }
}

/// The address bits the CPU doesn't have, 47:`physical_bits`.
pub fn address_beyond(physical_bits: u8) -> u64 {
    if physical_bits >= 48 { 0 } else { ADDRESS & !offset_mask(physical_bits as u32) }
}

/// The half of the address space `va` is in, by bit 55 (D8.1).
pub fn half(translation: &Translation, va: u64) -> Half {
    if va & (1 << 55) != 0 { translation.upper } else { translation.lower }
}

/// Whether the bits of `va` above the half's size all repeat bit 55: up to bit 63, or up to bit 55
/// when the top byte is ignored (D8.1, D8.9). An address out of range is a level 0 translation
/// fault, whatever a TLB holds.
pub fn in_range(translation: &Translation, va: u64) -> bool {
    let side = half(translation, va);
    let size = region_size(side.size as u64);
    let width = 64 - size as u32;
    let mask: u64 = if side.top_byte_ignored { offset_mask(56 - width) } else { u64::MAX >> width };
    let want: u64 = if va & (1 << 55) != 0 { mask } else { 0 };
    (va >> width) & mask == want
}

/// Whether `access` faults before any walk or TLB entry is looked at, by `TCR_EL1.E0PD0` or `E0PD1`
/// (`FEAT_E0PD`, D8.1): an unprivileged access (EL0's, or `LDTR` and `STTR`'s) to an address of the
/// half whose bit is set is a level 0 translation fault, whatever the tables hold. It is how a
/// kernel keeps its own half out of EL0's reach without unmapping it at every entry.
pub fn el0_blocked(translation: &Translation, va: u64, access: Access) -> bool {
    access.unprivileged && half(translation, va).unprivileged_faults
}

/// Where a walk stands: the table to read next and the limits of the table descriptors so far.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cursor {
    /// The table's output address.
    pub table: u64,
    /// 0 to 3.
    pub level: u8,
    /// The address bits that index this table.
    pub width: u32,
    pub granule: Granule,
    pub el0: bool,
    pub read_only: bool,
    pub uxn: bool,
    pub pxn: bool,
}

/// A walk's start for `va`: the table its TTBR names, at the first level the region's size needs
/// (D8.2), or the cause of a level 0 fault. The first table may hold fewer descriptors than a
/// granule does, and the TTBR's bits below its size are ignored.
pub fn start(translation: &Translation, va: u64) -> Result<Cursor, Cause> {
    let side = half(translation, va);
    if !in_range(translation, va) || side.disabled {
        return Err(Cause::Translation);
    }
    if side.ttbr & address_beyond(translation.physical_bits) != 0 {
        return Err(Cause::AddressSize);
    }
    let input = 64 - region_size(side.size as u64) as u32;
    let level: u8 = if input > level_shift(side.granule, 0) {
        0
    } else if input > level_shift(side.granule, 1) {
        1
    } else if input > level_shift(side.granule, 2) {
        2
    } else {
        3
    };
    let width = input - level_shift(side.granule, level);
    let table = side.ttbr & ADDRESS & !offset_mask(width + 3);
    Ok(Cursor { table, level, width, granule: side.granule, el0: true, read_only: false, uxn: false, pxn: false })
}

/// The address of the descriptor for `va` in the table `at` names.
pub fn entry_address(at: Cursor, va: u64) -> u64 {
    let index = (va >> level_shift(at.granule, at.level)) & offset_mask(at.width);
    // A table is aligned to its size, so the two don't overlap.
    at.table | (index << 3)
}

/// What a descriptor leads to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Descriptor {
    Fault(Cause),
    Table(Cursor),
    Page(Page),
}

/// Whether a block descriptor is allowed at `level`: levels 1 and 2 with 4 KiB pages, level 2 with
/// 16 KiB pages (D8.3).
pub fn has_blocks(granule: Granule, level: u8) -> bool {
    match granule {
        Granule::Small => level == 1 || level == 2,
        Granule::Medium => level == 2,
    }
}

/// Whether a descriptor read at `at` is a table, a block or a page: bit 0 is set, and bit 1 too
/// unless the level has blocks. So 0b01 at level 3 is invalid, and a block at level 0, or at level 1
/// with 16 KiB pages.
pub fn valid(at: Cursor, entry: u64) -> bool {
    entry & VALID != 0 && (entry & TABLE_OR_PAGE != 0 || (at.level < 3 && has_blocks(at.granule, at.level)))
}

/// The next level's table, which a table descriptor read at `at`, a level below 3, names: its
/// limits add to the ones so far.
fn next_table(at: Cursor, entry: u64) -> Cursor {
    let shift = granule_shift(at.granule);
    Cursor {
        table: entry & ADDRESS & !offset_mask(shift),
        level: at.level + 1,
        width: shift - 3,
        granule: at.granule,
        el0: at.el0 && entry & AP_TABLE_NO_EL0 == 0,
        read_only: at.read_only || entry & AP_TABLE_READ_ONLY != 0,
        uxn: at.uxn || entry & UXN_TABLE != 0,
        pxn: at.pxn || entry & PXN_TABLE != 0,
    }
}

/// The page or block a descriptor read at `at` maps.
fn leaf(at: Cursor, entry: u64) -> Page {
    let shift = level_shift(at.granule, at.level);
    Page {
        frame: entry & ADDRESS & !offset_mask(shift),
        shift,
        level: at.level,
        el0: at.el0 && entry & AP_EL0 != 0,
        read_only: at.read_only || entry & AP_READ_ONLY != 0,
        uxn: at.uxn || entry & UXN != 0,
        pxn: at.pxn || entry & PXN != 0,
        global: entry & NOT_GLOBAL == 0,
        attribute: ((entry >> 2) & 7) as u8,
        shareability: ((entry >> 8) & 3) as u8,
    }
}

/// Follows one descriptor, read from the table `at` names. In the order of the manual's fault
/// priorities: an invalid descriptor, then an output address out of range, then a clear access flag.
pub fn step(translation: &Translation, at: Cursor, entry: u64) -> Descriptor {
    if !valid(at, entry) {
        Descriptor::Fault(Cause::Translation)
    } else if entry & address_beyond(translation.physical_bits) != 0 {
        Descriptor::Fault(Cause::AddressSize)
    } else if at.level < 3 && entry & TABLE_OR_PAGE != 0 {
        Descriptor::Table(next_table(at, entry))
    } else if entry & AF == 0 {
        Descriptor::Fault(Cause::AccessFlag)
    } else {
        Descriptor::Page(leaf(at, entry))
    }
}

/// Whether `access` may use `page` (D8.4, "Access permissions for instruction execution" and "for
/// data accesses", and D8.4's PAN). EL0 may execute a page it can't read. EL1 never executes a page
/// EL0 can write. With PAN, EL1's data accesses don't touch a page EL0 has data access to.
pub fn allows(translation: &Translation, page: Page, access: Access) -> bool {
    let writable = !page.read_only;
    let el0_writes = page.el0 && writable;
    let pan = translation.privileged_access_never && page.el0;
    match access.reach {
        Reach::Fetch => {
            if access.unprivileged {
                !page.uxn && !(translation.write_never_execute && el0_writes)
            } else {
                !page.pxn && !el0_writes && !(translation.write_never_execute && writable)
            }
        }
        Reach::Read => {
            if access.unprivileged {
                page.el0
            } else {
                !pan
            }
        }
        Reach::Write | Reach::Atomic => {
            if access.unprivileged {
                el0_writes
            } else {
                writable && !pan
            }
        }
    }
}

/// The abort of a fault before there is a page: WnR is set for a write, and clear for an atomic,
/// whose read faults the same way (D24.2, "WnR").
pub fn missing(cause: Cause, level: u8, access: Access) -> Abort {
    let write = match access.reach {
        Reach::Read => false,
        Reach::Write => true,
        Reach::Atomic => false,
        Reach::Fetch => false,
    };
    Abort { cause, level, write }
}

/// The permission fault of an access that [`allows`] refuses `page`: WnR is set for a write, and for
/// an atomic whose read would be allowed.
pub fn refused(translation: &Translation, page: Page, access: Access) -> Abort {
    let write = match access.reach {
        Reach::Read => false,
        Reach::Write => true,
        Reach::Atomic => allows(translation, page, Access { reach: Reach::Read, unprivileged: access.unprivileged }),
        Reach::Fetch => false,
    };
    Abort { cause: Cause::Permission, level: page.level, write }
}

/// How a walk ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Walked {
    /// The access may go ahead, to [`physical`]; the page may be cached.
    Mapped(Page),
    /// The caller sets FAR_EL1 to the address and ESR_EL1 to [`syndrome`].
    Fault(Abort),
    /// A table is at `address`, where no memory answers: the machine decides, usually a synchronous
    /// external abort with [`external_status`].
    NoMemory { address: u64, level: u8 },
}

/// Translates `va` for `access`. An access that crosses a page needs a walk for each page.
pub fn walk<M: Memory>(memory: &mut M, translation: &Translation, va: u64, access: Access) -> Walked {
    if el0_blocked(translation, va, access) {
        return Walked::Fault(missing(Cause::Translation, 0, access));
    }
    let mut at = match start(translation, va) {
        Ok(at) => at,
        Err(cause) => return Walked::Fault(missing(cause, 0, access)),
    };
    loop {
        let address = entry_address(at, va);
        let entry = match memory.read(address) {
            Some(entry) => entry,
            None => return Walked::NoMemory { address, level: at.level },
        };
        match step(translation, at, entry) {
            Descriptor::Fault(cause) => return Walked::Fault(missing(cause, at.level, access)),
            Descriptor::Table(next) => at = next,
            Descriptor::Page(page) => {
                if allows(translation, page, access) {
                    return Walked::Mapped(page);
                }
                return Walked::Fault(refused(translation, page, access));
            }
        }
    }
}

#[cfg(test)]
mod tests;
