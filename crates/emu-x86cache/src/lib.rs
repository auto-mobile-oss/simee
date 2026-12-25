//! The bookkeeping of simee's own CPU translator (#4827, docs/design/x86-translator.md sections 3, 4 and
//! 8): [`Cache`] knows the translated blocks, their links and the guest lines they came from, and
//! [`Grace`] which vCPUs may still be in one. No code is held or changed here: a [`Host`] does that, so the
//! Tear models can run it on its own (`tear/src/x86cache.rs`).
//!
//! A vCPU's loop, in short:
//!
//! ```text
//! let Some(inside) = grace.enter(cpu) else { grace.park(cpu); continue };
//! // take the request bits, and do what they ask: forget the jump cache and the return stack
//! match cache.find(&inside, &key) {
//!     Some(block) => // link the exit it came from, run, and keep `inside` until it is out again
//!     None => {
//!         drop(inside);
//!         let source = cache.watch(frame, lines).clear(&cache, &grace, Some(cpu), host).wait(&cache, host);
//!         // read the bytes, generate
//!         match cache.publish(&source, &key, &unit, host) {
//!             Ok(_) => // once more
//!             Err(Refused::Full) => // evict, with grace.exclusive(..), and publish again
//!             Err(_) => // interpret an instruction
//!         }
//!     }
//! }
//! ```

mod books;
mod cache;
mod grace;
mod host;
mod lines;
mod table;

pub use cache::{Block, BlockId, Cache, PageId, Refused, Removed, Settling, Source, Watched};
#[cfg(feature = "tear")]
pub use grace::Claim;
pub use grace::{Exclusive, Grace, Inside, Waiting};
pub use host::{Host, Patch};

#[cfg(test)]
mod speed;
#[cfg(test)]
mod tests;
