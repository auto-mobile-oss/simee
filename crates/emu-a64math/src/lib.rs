//! The arithmetic simee's arm64 translator rests on (docs/design/arm64-translator.md): the code it
//! generates is only as right as these few sums. No I/O and no dependencies.
//!
//! - `emu-a64gen` writes a branch's offset with [`branch26`], [`branch19`] and [`branch14`], and
//!   the software TLB's slots, empty tags and check with [`page_index`], [`empty_page`] and
//!   [`passes`], and the jump cache's with [`jump_index`] and [`empty_jump`].
//! - `emu-a64run` patches a link with [`branch26`] and fills a slot at [`page_index`].
//!
//! The guest picks the addresses and sizes. Charon and Aeneas translate this crate to Lean, and
//! `verify/` proves that nothing panics or overflows, and:
//!
//! - a branch field is accepted exactly for the offsets its bits hold, and [`unbranch26`] and the
//!   others read back what it wrote;
//! - [`passes`] accepts an access exactly when it lies in the page the slot's tag names, for a
//!   slot the address uses, and never accepts one on an empty slot;
//! - no jump cache entry that [`empty_jump`] names matches the address of its own slot.
//!
//! What stays outside the proofs: that the host instructions `emu-a64gen` emits compute [`passes`].
//!
//! Keep it inside the Rust that Aeneas translates (docs/verification.md "Writing a verified
//! crate"). `scripts/verify.sh` fails when a change here leaves the Lean model stale.
#![no_std]
// Aeneas has no model of `is_multiple_of`, `div_ceil` or a range's `contains`: sums are spelled out.
#![allow(clippy::manual_is_multiple_of, clippy::manual_div_ceil, clippy::manual_range_contains)]

mod field;
mod jumps;
mod tlb;

pub use field::{branch14, branch19, branch26, unbranch14, unbranch19, unbranch26};
pub use jumps::{JUMPS, empty_jump, jump_index};
pub use tlb::{PAGES, empty_page, page_index, passes};

#[cfg(test)]
mod tests;
