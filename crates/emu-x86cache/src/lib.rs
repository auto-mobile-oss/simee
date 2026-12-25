//! The bookkeeping of simee's own CPU translator (#4827, docs/design/x86-translator.md sections 3, 4 and
//! 8): [`Cache`] knows the translated blocks, their links and the guest lines they came from, and
//! [`Grace`] which vCPUs may still be in one. No code is held or changed here: a [`Host`] does that, so the
//! Tear models can run it on its own.
//!
//! Not built yet: these are the signatures the pieces of the design's section 9 fill in, so that they
//! can be written at once. Lookups find nothing; everything that would have to remember something panics.

mod cache;
mod grace;
mod host;

pub use cache::{Block, BlockId, Cache, PageId, Refused, Removed, Settling, Source, Watched};
pub use grace::{Exclusive, Grace, Inside, Waiting};
pub use host::{Host, Patch};
