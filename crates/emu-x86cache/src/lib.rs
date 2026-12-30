//! The bookkeeping of simee's own CPU translator (#4827, docs/design/x86-translator.md sections 3, 4 and
//! 8): [`Cache`] knows the translated blocks, their links and the guest lines they came from, and
//! [`Grace`] which vCPUs may still be in one. No code is held or changed here: a [`Host`] does that, so the
//! Tear models can run it on its own (`tear/src/x86cache.rs`).
//!
//! A vCPU's loop, in short:
//!
//! ```text
//! let Some(inside) = grace.enter(cpu) else { grace.park(cpu); continue };
//! // Here, and at every poll in translated code:
//! while request.load() != 0 {
//!     let bits = request.swap(0);
//!     // do what they ask: forget the jump cache and the return stack
//!     if inside.point() == Polled::Leave { drop(inside); /* and start over */ }
//! }
//! match cache.find(&inside, &key) {
//!     Some(block) => // link the exit it came from, run, and keep `inside` until it is out again
//!     None => {
//!         // `cache.copy` may have it already, from another address; else:
//!         drop(inside);
//!         let (watched, page) = cache.watch_for(&key, lines);
//!         let source = watched.clear(&cache, &grace, Some(cpu), host).wait(&cache, host);
//!         // read the bytes, generate, with the page's number
//!         match cache.publish(&source, &key, page, &unit, moves, host) {
//!             Ok(_) => // once more
//!             Err(Refused::Full(seen)) => // cache.evict(&grace.exclusive(..), seen, host), and publish again
//!             Err(_) => // interpret an instruction
//!         }
//!     }
//! }
//! ```
//!
//! `point` belongs after every swap, and the look at the word after every `point`: the `grace` module's "A poll" says why.

mod books;
mod cache;
mod grace;
mod host;
mod index;
mod lines;
mod once;
mod siblings;
mod table;
mod waited;

#[cfg(feature = "tear")]
pub use books::Sibling;
pub use cache::{Block, BlockId, Cache, Copied, Evictions, Link, Linked, PageId, Refused, Removed, Settling, Source, Watched, Way};
#[cfg(feature = "tear")]
pub use grace::Claim;
pub use grace::{Exclusive, Grace, Inside, Polled, Waiting};
pub use host::{CacheId, Host, NewCode, Patch};
pub use waited::{Timed, Took, Wait, waited};

#[cfg(test)]
mod speed;
#[cfg(test)]
mod tests;

pub use books::why_made;
