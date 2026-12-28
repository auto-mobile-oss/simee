//! The arithmetic simee's x86-64 translator rests on (docs/design/x86-translator.md): the code it
//! generates and its block cache are only as right as these few sums. No I/O and no dependencies.
//!
//! Who calls what (none of these crates exists yet):
//!
//! - `emu-x86gen` emits [`check`] as host instructions, with [`tlb_mask`] and [`check_limit`] as
//!   its constants; pads branches with [`align_padding`]; and re-exports [`Point`], [`FlagsAt`] and
//!   [`Term`] as its own.
//! - `emu-x86cache` keeps its code bits with [`line_mask`], stores each block's points with
//!   [`encode_point`] and reads them with [`find_point`], and places and evicts with [`Regions`] and each vCPU's [`Chunk`].
//! - `emu-x86run` fills TLB slots at [`tlb_offset`] with [`page_tag`], empties them with
//!   [`empty_tag`], and stores the displacements [`patch`] gives.
//!
//! The guest picks the addresses and sizes. Charon and Aeneas translate this crate to Lean, and
//! `verify/` proves that nothing panics or overflows, and:
//!
//! - [`check`] passes exactly when the whole access lies in the tagged page, and never on an empty
//!   slot, for every table size;
//! - [`line_mask`] has exactly the bits of the lines the range touches in its page;
//! - [`displacement()`] reaches its target, and is `None` only when 32 bits can't;
//! - [`next_point`] and [`find_point`] read back what [`encode_point`] wrote, and answer any other
//!   bytes with a point or an error;
//! - blocks [`Regions`] places never overlap, and an eviction drops exactly the oldest of them;
//! - chunks that [`Regions::chunk`] gives out never overlap or share a number, and stay inside a region; a block lies in its
//!   owner's [`Chunk`], and no two blocks overlap, whoever's they are.
//!
//! What stays outside the proofs: that the host instructions `emu-x86gen` emits compute [`check`].
//!
//! Keep it inside the Rust that Aeneas translates (docs/verification.md "Writing a verified
//! crate"). `scripts/verify.sh` fails when a change here leaves the Lean model stale.
#![no_std]
// Aeneas has no model of `is_multiple_of`, `div_ceil` or a range's `contains`: sums are spelled out.
#![allow(clippy::manual_is_multiple_of, clippy::manual_div_ceil, clippy::manual_range_contains)]

mod chunks;
mod displacement;
mod lines;
mod points;
mod regions;
mod tlb;

pub use chunks::{CHUNK, Chunk, Taken};
pub use displacement::{align_padding, displacement, patch};
pub use lines::{LINE, line_mask, page_piece};
pub use points::{Encoded, FlagsAt, Point, PointError, Previous, START, Term, encode_point, find_point, next_point};
pub use regions::{BLOCK_ALIGN, Placement, REGIONS, Regions};
pub use tlb::{ENTRY, INDEX_SHIFT, PAGE, check, check_limit, empty_tag, page_tag, tlb_mask, tlb_offset};

#[cfg(test)]
mod tests;
