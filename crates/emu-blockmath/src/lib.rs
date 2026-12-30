//! The block arithmetic of sparse images and ext4 filesystems: which zero runs a compaction may
//! punch, where a block's bit sits in a bitmap, which blocks a group holds, where a run of free
//! blocks starts, and whether an extent tree's leaf entry stays in order and inside the
//! filesystem. No I/O and no dependencies.
//!
//! A guest writes the disk images `emu-sparse` compacts, and an image's superblock, group
//! descriptors, bitmaps and extent trees are whatever its author (or a guest) left there.
//! `emu-sparse`'s `zero_runs` and `emu-ext4`'s formatter, reader and editor call these before
//! they punch a hole, set a bit or follow an extent. Charon and Aeneas translate this crate to
//! Lean, and `verify/` proves, for every input:
//!
//! - no function panics or overflows;
//! - [`scan_block`] and [`close_run`], walked over a file's blocks as `zero_runs` walks them,
//!   punch only bytes inside blocks found all zero, and only runs of at least
//!   [`MIN_RUN_BLOCKS`] blocks;
//! - [`bit`] names byte `i / 8` and mask `2^(i % 8)`, inside a bitmap of `n` bytes for every
//!   `i < 8n`, and two different blocks never share a bit;
//! - [`group_span`] gives a group inside the filesystem and no longer than a group;
//! - [`free_run`], walked over a group's bitmap as `alloc_blocks` walks it, finds a first block
//!   whose `n` blocks were all free, inside the group;
//! - [`leaf_run`] accepts an entry only after the previous one ends and, when it maps blocks,
//!   only inside the filesystem, so the runs a walk accepts never overlap.
//!
//! Keep it inside the Rust that Aeneas translates (docs/verification.md "Writing a verified
//! crate"). `scripts/verify.sh` fails when a change here leaves the Lean model stale.
#![no_std]

/// The block size zero runs are found and punched in (APFS's; also a page).
pub const BLOCK: u64 = 4096;

/// Zero runs shorter than this many blocks are left alone: each punch is a filesystem
/// transaction, and a run this short frees little.
pub const MIN_RUN_BLOCKS: u64 = 16;

/// What ending a zero run, or reading one more block, says to punch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Punch {
    /// Nothing to punch.
    Keep,
    /// Punch `len` bytes from `offset`.
    Hole { offset: u64, len: u64 },
}

/// A zero run from `start` ending at `end` (exclusive): a hole when it is at least
/// [`MIN_RUN_BLOCKS`] blocks long, otherwise nothing (and nothing when `end` is before `start`).
pub fn close_run(start: u64, end: u64) -> Punch {
    if end < start {
        return Punch::Keep;
    }
    let len = end - start;
    if len >= MIN_RUN_BLOCKS * BLOCK { Punch::Hole { offset: start, len } } else { Punch::Keep }
}

/// One more block at `at` in a scan whose open zero run (if any) started at `run`: the run after
/// it, and what to punch. A zero block opens a run or extends the open one; any other block closes
/// the open run ([`close_run`]).
pub fn scan_block(run: Option<u64>, at: u64, zero: bool) -> (Option<u64>, Punch) {
    match run {
        Some(start) => {
            if zero {
                (Some(start), Punch::Keep)
            } else {
                (None, close_run(start, at))
            }
        }
        None => {
            if zero {
                (Some(at), Punch::Keep)
            } else {
                (None, Punch::Keep)
            }
        }
    }
}

/// Where bit `i` of a bitmap is: the byte, and the mask within it (bit 0 is the low bit of byte 0,
/// as ext4's bitmaps number them).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bit {
    pub byte: u64,
    pub mask: u8,
}

/// Bit `i` of a bitmap.
pub fn bit(i: u64) -> Bit {
    Bit { byte: i / 8, mask: 1u8 << (i % 8) }
}

/// The blocks of one block group.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GroupSpan {
    /// The group starts at or past the filesystem's end (or past `u64::MAX`): it holds nothing.
    Past,
    /// The group's `count` blocks start at block `start`.
    Blocks { start: u64, count: u64 },
}

/// Group `group`'s blocks in a filesystem of `blocks` blocks whose groups of `per_group` blocks
/// start at `first_data_block`. The last group holds what is left, so `count` is at most
/// `per_group` and the group ends inside the filesystem.
pub fn group_span(first_data_block: u64, group: u64, per_group: u64, blocks: u64) -> GroupSpan {
    if first_data_block >= blocks {
        return GroupSpan::Past;
    }
    if per_group == 0 {
        return GroupSpan::Past;
    }
    if group > (blocks - first_data_block) / per_group {
        return GroupSpan::Past;
    }
    let start = first_data_block + group * per_group;
    if start >= blocks {
        return GroupSpan::Past;
    }
    let left = blocks - start;
    let count = if per_group < left { per_group } else { left };
    GroupSpan::Blocks { start, count }
}

/// The search for `n` free blocks in a row, after one more bitmap bit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FreeRun {
    /// Keep looking: `run` free blocks in a row end here.
    Counting { run: u64 },
    /// Blocks `first` to `first + n` (exclusive) are free.
    Found { first: u64 },
}

/// Block `i` of a group, free or not, after a run of `run` free blocks ending just before it, in a
/// search for `n` free blocks in a row. Walk `i` up from 0 with `run` starting at 0: `run` never
/// exceeds `i`, and a `run` above `i` (no such walk) starts the count again.
pub fn free_run(run: u64, i: u64, free: bool, n: u64) -> FreeRun {
    if !free {
        return FreeRun::Counting { run: 0 };
    }
    if run > i {
        return FreeRun::Counting { run: 0 };
    }
    // run <= i, so run + 1 overflows only when both are u64::MAX: no group has that many blocks.
    if run == u64::MAX {
        return FreeRun::Counting { run: 0 };
    }
    // The run is blocks i - run to i: it starts at i + 1 - n, counted without overflowing.
    if run + 1 == n { FreeRun::Found { first: i - run } } else { FreeRun::Counting { run: run + 1 } }
}

/// What an extent tree's leaf entry says, checked against the entries before it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeafRun {
    /// Empty, before the previous entry's end, or past the filesystem's end.
    Corrupt,
    /// Logical blocks `logical` to `logical + len` (exclusive) map to physical blocks from
    /// `physical`, or read as zeroes when `physical` is 0 (an unwritten extent).
    Run { logical: u64, physical: u64, len: u64 },
}

/// Lengths over this mark an unwritten extent, `raw - UNWRITTEN` blocks long.
pub const UNWRITTEN: u64 = 32768;

/// The block count a leaf entry's 16-bit length field says.
pub fn extent_len(raw_len: u16) -> u64 {
    let raw = raw_len as u64;
    if raw > UNWRITTEN { raw - UNWRITTEN } else { raw }
}

/// Whether a leaf entry's 16-bit length field marks an unwritten extent.
pub fn extent_unwritten(raw_len: u16) -> bool {
    raw_len as u64 > UNWRITTEN
}

/// The 48-bit physical block a leaf entry's two start fields say.
pub fn extent_start(start_hi: u16, start_lo: u32) -> u64 {
    start_hi as u64 * 4294967296 + start_lo as u64
}

/// A leaf entry (`logical`, `raw_len`, `start_hi`, `start_lo`) read after entries that end at
/// logical block `next` (0 for the first), in a filesystem of `blocks` blocks. Refused, as the
/// kernel refuses it, when it is empty, starts before `next` (out of order or overlapping) or
/// names blocks past the filesystem's end; unwritten extents are checked too, and read as
/// `physical` 0. The next entry's `next` is `logical + len`.
pub fn leaf_run(next: u64, logical: u32, raw_len: u16, start_hi: u16, start_lo: u32, blocks: u64) -> LeafRun {
    let len = extent_len(raw_len);
    let logical = logical as u64;
    if len == 0 {
        return LeafRun::Corrupt;
    }
    if logical < next {
        return LeafRun::Corrupt;
    }
    let start = extent_start(start_hi, start_lo);
    if start > blocks {
        return LeafRun::Corrupt;
    }
    if len > blocks - start {
        return LeafRun::Corrupt;
    }
    let physical = if extent_unwritten(raw_len) { 0 } else { start };
    LeafRun::Run { logical, physical, len }
}

#[cfg(test)]
mod tests;
