//! The bookkeeping of simee's own CPU translator (#4827, docs/design/x86-translator.md sections 3, 4 and
//! 8): [`Cache`] knows the translated blocks, their links and the guest lines they came from, and
//! [`Grace`] which vCPUs may still be in one. No code is held or changed here: the caller applies the
//! [`Patch`]es this crate names, so the Tear models can run it on its own.
//!
//! Not built yet: these are the signatures the pieces of the design's section 9 fill in, so that they
//! can be written at once. Lookups find nothing; everything that would have to remember something panics.

mod cache;
mod grace;

pub use cache::{Block, BlockId, Cache, PageId, Patch};
pub use grace::{Exclusive, Grace};
