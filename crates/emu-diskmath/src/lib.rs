//! A virtual disk's range arithmetic: the offsets and lengths a guest picks in a virtio-blk
//! request, and the chunks and blocks the host splits them into. No I/O and no dependencies.
//!
//! `emu-vmm`'s `disk` and `virtio::blk` call these for every bound they check and every chunk
//! they slice. Charon and Aeneas translate this crate to Lean, and `verify/` proves, for every
//! input:
//!
//! - no function panics or overflows;
//! - [`range_end`] accepts a range exactly when it lies inside the disk;
//! - [`dwz_segment`] returns a byte range inside the disk's whole sectors, or the status the
//!   virtio spec asks for;
//! - [`piece`] names a slice inside one chunk that starts the range and makes progress, so the
//!   loops that copy a range chunk by chunk stay in bounds and end;
//! - [`aligned_interior`] returns block-aligned bounds inside the range, so a hole punched there
//!   never frees a byte outside it.
//!
//! Keep it inside the Rust that Aeneas translates (docs/verification.md "Writing a verified
//! crate"). `scripts/verify.sh` fails when a change here leaves the Lean model stale.
#![no_std]
// Aeneas has no model of `?` on `Option` (it would translate to unproved axioms), so the
// matches stay spelled out.
#![allow(clippy::question_mark, reason = "Aeneas translates a match; `?` on Option is an axiom there")]

/// Bytes per virtio-blk sector.
pub const SECTOR: u64 = 512;

/// The end of `len` bytes at `offset` on a disk of `size` bytes, or `None` when any of them lies
/// past the end (or the end overflows).
pub fn range_end(offset: u64, len: u64, size: u64) -> Option<u64> {
    match offset.checked_add(len) {
        Some(end) if end <= size => Some(end),
        _ => None,
    }
}

/// The byte offset of `sector`, or `None` past the end of the address space.
pub fn sector_offset(sector: u64) -> Option<u64> {
    sector.checked_mul(SECTOR)
}

/// Why a DISCARD or WRITE_ZEROES segment was refused: the virtio-blk status to answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SegError {
    /// `VIRTIO_BLK_S_IOERR`: the range is outside the disk or longer than the device allows.
    IoErr,
    /// `VIRTIO_BLK_S_UNSUPP`: a flag the request type does not allow.
    Unsupp,
}

/// One DISCARD or WRITE_ZEROES segment (`sector`, `num` sectors, `flags`) on a disk of
/// `capacity_sectors` whole sectors: its byte offset and length, or why it is refused.
/// `allowed_flags` are the flags the request type accepts; `max_sectors` is the longest segment
/// the device advertised.
pub fn dwz_segment(
    sector: u64,
    num: u32,
    flags: u32,
    allowed_flags: u32,
    max_sectors: u32,
    capacity_sectors: u64,
) -> Result<(u64, u64), SegError> {
    if flags & !allowed_flags != 0 {
        return Err(SegError::Unsupp);
    }
    if num > max_sectors {
        return Err(SegError::IoErr);
    }
    let end = match sector.checked_add(num as u64) {
        Some(end) => end,
        None => return Err(SegError::IoErr),
    };
    if end > capacity_sectors {
        return Err(SegError::IoErr);
    }
    let offset = match sector.checked_mul(SECTOR) {
        Some(offset) => offset,
        None => return Err(SegError::IoErr),
    };
    let len = match (num as u64).checked_mul(SECTOR) {
        Some(len) => len,
        None => return Err(SegError::IoErr),
    };
    match offset.checked_add(len) {
        Some(_) => Ok((offset, len)),
        None => Err(SegError::IoErr),
    }
}

/// The part of the range `[at, end)` that falls in the chunk holding `at`, for chunks of
/// `chunk` bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Piece {
    /// The chunk's first byte: `at` rounded down to a multiple of the chunk size.
    pub chunk: u64,
    /// Where the piece starts inside the chunk.
    pub start: u64,
    /// The piece's length: to the chunk's end or the range's, whichever comes first.
    pub len: u64,
}

/// The piece of `[at, end)` inside the chunk holding `at`; `None` for an empty range or a chunk
/// size of 0. A caller copies `chunk[start..start + len]` and moves `at` on by `len`.
pub fn piece(at: u64, end: u64, chunk: u64) -> Option<Piece> {
    if chunk == 0 || at >= end {
        return None;
    }
    let start = at % chunk;
    let room = chunk - start;
    let left = end - at;
    let len = if room < left { room } else { left };
    Some(Piece { chunk: at - start, start, len })
}

/// The block-aligned middle of `[offset, end)` for blocks of `block` bytes: `(first, last)` with
/// `offset <= first < last <= end`, both multiples of `block`, or `None` when no whole block
/// fits (or `block` is 0). A hole is punched over `[first, last)` and the edges are zeroed.
pub fn aligned_interior(offset: u64, end: u64, block: u64) -> Option<(u64, u64)> {
    if block == 0 || offset >= end {
        return None;
    }
    let rem = offset % block;
    let first = if rem == 0 {
        offset
    } else {
        match offset.checked_add(block - rem) {
            Some(first) => first,
            None => return None,
        }
    };
    let last = end - end % block;
    if first < last { Some((first, last)) } else { None }
}

#[cfg(test)]
mod tests;
