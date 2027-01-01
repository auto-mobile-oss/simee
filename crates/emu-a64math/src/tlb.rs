//! The software TLB's slots and check, as generated code runs it:
//!
//! ```text
//! x16 = (va >> 12) & 255                       ; page_index
//! x16, x17 = the slot's tag and what to add
//! x16 = ((tag ^ va) + size - 1) >> 12          ; passes: zero when the access may use the slot
//! ```

/// Slots of a table.
pub const PAGES: u32 = 256;

/// The slot of a table for `address`.
pub fn page_index(address: u64) -> u32 {
    ((address >> 12) as u32) % PAGES
}

/// What an empty slot holds: a page that no access passes with ([`passes`]). Its bits 19:12 are
/// neither the slot's number, which the address has, nor the number's complement, with which the
/// comparison's sum could wrap round to a small one.
pub fn empty_page(slot: u32) -> u64 {
    let slot = slot % PAGES;
    let next = (slot + 1) % PAGES;
    let other = if next == PAGES - 1 - slot { (slot + 2) % PAGES } else { next };
    (other as u64) << 12
}

/// The comparison generated code makes of the page `tag` in `address`'s slot with an access of
/// `size` bytes.
pub fn passes(tag: u64, address: u64, size: u32) -> bool {
    ((tag ^ address).wrapping_add((size as u64).wrapping_sub(1)) >> 12) == 0
}
