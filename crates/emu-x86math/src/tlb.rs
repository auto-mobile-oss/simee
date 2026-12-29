//! The software TLB's check, as generated code runs it:
//!
//! ```text
//! r11 = (va >> INDEX_SHIFT) as u32 & mask      ; tlb_offset
//! r10 = va ^ [table + r11]                     ; the read or the write tag
//! if r10 > limit, take the slow path           ; check
//! host address = r10 + the slot's host page
//! ```

/// A guest page.
pub const PAGE: u64 = 4096;
/// A slot: read tag, write tag, host page, and what the walk said, 8 bytes each.
pub const ENTRY: u32 = 32;
/// What an address is shifted right by, so that its page number lands above a slot's 5 bits.
pub const INDEX_SHIFT: u32 = 7;

/// The mask of a table of `slots` slots, or `None` for a size the translator doesn't use: a power
/// of two from 256 to 2,048.
pub fn tlb_mask(slots: u32) -> Option<u32> {
    if slots == 256 || slots == 512 || slots == 1024 || slots == 2048 { Some((slots - 1) * ENTRY) } else { None }
}

/// The offset in the table of the slot `va`'s page uses, with the table's [`tlb_mask`].
pub fn tlb_offset(va: u64, mask: u32) -> u32 {
    (va >> INDEX_SHIFT) as u32 & mask
}

/// The tag of the page `va` is in.
pub fn page_tag(va: u64) -> u64 {
    va - va % PAGE
}

/// The tag of an empty slot, `slot` counted from 0. A tag always matches the page it names, so an
/// empty slot's names a page that uses another slot: all ones, the last page there is, in slot 0,
/// and 0, the first page, in every other. All ones everywhere would let an access to the last page
/// pass in the last slot. A table of zeros is empty but for slot 0.
///
/// An entry outside a table (the stack's) has no slot to rule its own page out, so it has no empty
/// tag: `verify/` proves that every tag passes some access.
pub fn empty_tag(slot: u32) -> u64 {
    if slot == 0 { u64::MAX } else { 0 }
}

/// What the check compares with for an access (or a group of them) of `size` bytes. `None` for no
/// bytes, or more than a page.
pub fn check_limit(size: u32) -> Option<u32> {
    if size == 0 || size > 4096 { None } else { Some(4096 - size) }
}

/// The check: `va`'s offset in its page when the access may use the slot with `tag`, and `None`
/// when it takes the slow path. `limit` is the access's [`check_limit`].
pub fn check(tag: u64, va: u64, limit: u32) -> Option<u32> {
    let x = va ^ tag;
    if x <= limit as u64 { Some(x as u32) } else { None }
}
