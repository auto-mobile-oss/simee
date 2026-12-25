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
//!         drop(inside);
//!         let page = cache.page(&key);
//!         let source = cache.watch(frame, lines).clear(&cache, &grace, Some(cpu), host).wait(&cache, host);
//!         // read the bytes, generate, with the page's number
//!         let Some(inside) = grace.enter(cpu) else { /* as above */ };
//!         match cache.publish(&inside, &mut room, &source, &Made { key: &key, page, unit: &unit }, host) {
//!             Ok(_) => // once more
//!             Err(Refused::Full(seen)) => // go out, cache.evict(&grace.exclusive(..), seen, host), and publish again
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
mod table;
mod waited;

#[cfg(feature = "tear")]
pub use cache::Retiring;
pub use cache::{Block, BlockId, Cache, Evictions, Link, Linked, Made, PageId, Refused, Removed, Room, Settling, Source, Watched};
#[cfg(feature = "tear")]
pub use grace::Claim;
pub use grace::{Exclusive, Grace, Inside, Polled, Waiting};
pub use host::{Host, Patch};
pub use waited::{Timed, Took, Wait, waited};

#[cfg(test)]
mod speed;
#[cfg(test)]
mod stress;
#[cfg(test)]
mod tests;
