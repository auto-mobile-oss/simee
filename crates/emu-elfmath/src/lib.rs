//! The arithmetic of loading an Android library (an ELF file for arm64) into a process that isn't
//! Android's, on a host with 16 KB pages (#5573): where its segments go, what a relocation may write,
//! which code may be called, and the instructions a loader rewrites. No I/O, no memory access and no
//! dependencies.
//!
//! The file's author writes every number and string read here, and the loader is about to write
//! memory and run code by them. The caller (`emu-elfload`) reads the file, asks these functions, and maps, writes and
//! jumps only by values of the types they answer with, which nothing else can make. Charon and Aeneas translate this crate to Lean, and `verify/` proves, for every input:
//!
//! - no function panics or overflows, and each one ends;
//! - [`Layout::new`] accepts only segments that lie inside the file and the image, in order, with no
//!   page shared by two segments of different kinds: no page has to be both writable and executable;
//! - what a [`Layout`] answers lies in one segment of the right kind: a relocation's [`Slot`] is
//!   aligned and on no page of code or constants, a [`Function`] and a [`Site`] are aligned
//!   instructions in code, a [`Part`] is inside the file, and [`Pages`] have no byte of another kind;
//! - every [`Site`] and the whole [`Room`] behind the image are in a branch's reach of each other;
//! - [`u32_at`] and [`u64_at`] read only what is there, and [`gnu_symbols`] ends;
//! - [`RelrWalk`] gives at most 63 addresses a word, each below 2^33;
//! - [`branch`] encodes a jump that lands on its target ([`branch_target`] reads it back);
//! - [`foreign`] names exactly the instructions that read or write `TPIDR_EL0` or call the kernel;
//! - for x86-64 libraries, [`plus`], [`pc32`], [`dtpoff`] and [`tpoff`] return a value only when it is exact in 64 or 32
//!   bits, and each returns one whenever it is exact and in range; [`kind`] names exactly the ten relocation types of
//!   Android's x86-64 libraries; [`header_ok`] accepts a file only for the machine asked for; [`slot32`], [`entry`] and
//!   [`mapped_entry`] answer only places inside a segment of the right kind (variables for a write, code for a call);
//! - [`arguments`] counts what a JNI signature passes in general and in floating-point registers.
//!
//! Keep it inside the Rust that Aeneas translates (docs/verification.md "Writing a verified
//! crate"). `scripts/verify.sh` fails when a change here leaves the Lean model stale.
#![no_std]
// Aeneas has no model of `is_multiple_of` or `div_ceil`.
#![allow(clippy::manual_is_multiple_of, clippy::manual_div_ceil)]
// Nor of `?`, `map` and `filter` on `Option`, or of `matches!`.
#![allow(clippy::question_mark, clippy::manual_map, clippy::manual_filter, clippy::match_like_matches_macro)]

mod arm64;
mod bytes;
mod image;
mod jni;
mod layout;
mod relocate;
mod x86_64;

pub use arm64::{Foreign, branch, branch_target, cache_type_read, foreign, thread_pointer_read};
pub use bytes::{gnu_symbols, hash_symbols, strings_end, u32_at, u64_at};
pub use image::{MAX_IMAGE, PAGE, Segment, SegmentKind, code, fits, kind_at, page_down, page_up, plan, segment_kind};
pub use jni::{Arguments, MOST_ARGUMENTS, Reader, arguments, in_registers, packed};
pub use layout::{Array, Fill, Function, Item, LARGEST, Layout, Pages, Part, REACH, Room, Site, Slot, Template, Words};
pub use relocate::{PackedWalk, RelrWalk, Unpacked};
pub use x86_64::{
    EM_AARCH64, EM_X86_64, Entry, Machine, RelocKind, Slot32, dtpoff, entry, header_ok, info_symbol, info_type, kind, machine_code,
    machine_of, mapped_entry, pc32, plus, slot32, tpoff, uses_symbol,
};

/// This crate's files, by name in `src/`.
#[cfg(feature = "source")]
pub const SOURCES: [(&str, &str); 8] = [
    ("lib.rs", include_str!("lib.rs")),
    ("arm64.rs", include_str!("arm64.rs")),
    ("bytes.rs", include_str!("bytes.rs")),
    ("image.rs", include_str!("image.rs")),
    ("jni.rs", include_str!("jni.rs")),
    ("layout.rs", include_str!("layout.rs")),
    ("relocate.rs", include_str!("relocate.rs")),
    ("x86_64.rs", include_str!("x86_64.rs")),
];

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_x86_64;
