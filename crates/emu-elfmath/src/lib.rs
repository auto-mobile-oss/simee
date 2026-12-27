//! The arithmetic of loading an Android library (an ELF file for arm64) into a process that isn't
//! Android's, on a host with 16 KB pages (#5573): where its segments go, what a relocation may write,
//! which code may be called, and the instructions a loader rewrites. No I/O, no memory access and no
//! dependencies.
//!
//! The file's author writes every number and string read here, and the loader is about to write
//! memory and run code by them. The caller reads the file, asks these functions, and maps, writes and jumps only where they
//! said yes. Charon and Aeneas translate this crate to Lean, and `verify/` proves, for every input:
//!
//! - no function panics or overflows, and each one ends;
//! - [`plan`] accepts only segments that lie inside the file and the image, in order, with no page
//!   shared by two segments of different kinds: no page has to be both writable and executable;
//! - [`kind_at`] names the kind of a segment that holds the whole range, so that a relocation
//!   ([`writes`]), a table ([`table`]) or an entry point ([`code`]) it accepts lies in one segment of
//!   the right kind;
//! - [`RelrWalk`] gives at most 63 addresses a word, each below 2^33;
//! - [`branch`] encodes a jump that lands on its target ([`branch_target`] reads it back);
//! - [`thread_pointer_read`] accepts only the 31 instructions that read `TPIDR_EL0` into a register;
//! - [`arguments`] counts what a JNI signature passes in general and in floating-point registers.
//!
//! Keep it inside the Rust that Aeneas translates (docs/verification.md "Writing a verified
//! crate"). `scripts/verify.sh` fails when a change here leaves the Lean model stale.
#![no_std]
// Aeneas has no model of `is_multiple_of` or `div_ceil`.
#![allow(clippy::manual_is_multiple_of, clippy::manual_div_ceil)]

mod arm64;
mod image;
mod jni;
mod relocate;

pub use arm64::{branch, branch_target, thread_pointer_read};
pub use image::{MAX_IMAGE, PAGE, Segment, SegmentKind, code, fits, kind_at, page_down, page_up, plan, segment_kind, table};
pub use jni::{Arguments, arguments, in_registers};
pub use relocate::{RelrWalk, entry, name, symbol, writes};

#[cfg(test)]
mod tests;
