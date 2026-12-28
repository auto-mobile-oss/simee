//! The address arithmetic of EROFS editing: where the superblock says the metadata and xattr areas
//! are, where an inode slot is, where inline data sits after its header and xattrs, which bytes of
//! which blocks a read or a write touches, and where a directory block's names go. No I/O and no
//! dependencies.
//!
//! The image is whatever its author left, and an editor reads it through a guest's or a peer's
//! hands. `emu-ext4`'s `erofs` calls these before it reads or stages a byte, so a superblock
//! field, an inode number, a size or a directory entry that names the wrong place is refused where
//! it would otherwise wrap, panic or reach another block. Charon and Aeneas translate this crate to
//! Lean, and `verify/` proves, for every input:
//!
//! - no function panics or overflows;
//! - [`layout`] accepts a superblock only when its blocks fit the image and its metadata starts
//!   inside it; the first block a new file takes is at or past the filesystem's end and the free
//!   range ends inside the image;
//! - [`inode_at`] gives `meta + 32 * nid` exactly when an inode header (up to 64 bytes) there ends
//!   inside the image, and [`new_nid`] is its inverse for the block a new inode is put in;
//! - [`read_range`] accepts a range exactly when all of it lies inside the image, and
//!   [`staged_piece`] gives, for each block a read spans, a slice inside both the read's buffer and
//!   that block;
//! - [`write_piece`] gives, at each step of a write, a non-empty slice inside one block that lies
//!   inside the image, that starts at the cursor and that stays within the bytes to write, and
//!   [`block_range`] names the first and last block of a range;
//! - [`alloc_range`] takes blocks only from `next` up to `end`, [`data_block`] only the blocks a
//!   new file's allocation holds, and [`new_inode`] only a header that fits its block;
//! - [`inline_tail`] gives a tail that lies inside one block, after the whole blocks that come
//!   before it;
//! - [`dir_step`] and [`dir_name_at`] keep a directory block's entries and names inside the block,
//!   and a name's 16-bit offset exact.
//!
//! Keep it inside the Rust that Aeneas translates (docs/verification.md "Writing a verified
//! crate"). `scripts/verify.sh` fails when a change here leaves the Lean model stale.
#![no_std]
// `?` on Option, `is_multiple_of` and `div_ceil` have no Aeneas model: the matches, `%` and `/` are
// spelled out.
#![allow(clippy::question_mark, clippy::manual_is_multiple_of, clippy::manual_div_ceil, clippy::manual_filter)]

/// The superblock's byte offset in the filesystem.
pub const SUPERBLOCK: u64 = 1024;
/// The superblock's bytes the editor reads and writes back.
pub const SUPERBLOCK_LEN: u64 = 128;
/// An inode number counts 32-byte slots from the metadata area's start.
pub const SLOT: u64 = 32;
/// The most an inode's header takes (the extended one's): what `inode_at` checks stays in the image.
pub const MAX_HEAD: u64 = 64;
/// A directory entry's length: nid (8), name offset (2), file type (1), a reserved byte.
pub const DIRENT: u64 = 12;

/// The block size for the superblock's `blkszbits`: 4 KiB to 64 KiB are edited.
pub fn block_size(bits: u8) -> Option<u64> {
    match bits {
        12 => Some(4096),
        13 => Some(8192),
        14 => Some(16384),
        15 => Some(32768),
        16 => Some(65536),
        _ => None,
    }
}

/// `x / block` rounded up (0 for a block of 0, which no caller has).
pub fn ceil_div(x: u64, block: u64) -> u64 {
    if block == 0 {
        return 0;
    }
    let q = x / block;
    if x % block == 0 { q } else { q + 1 }
}

/// What the superblock and the caller's free range make of an image, in bytes and blocks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Layout {
    pub block: u64,
    /// The metadata area's byte offset: inode `nid` is [`SLOT`] × nid past it.
    pub meta: u64,
    /// The shared extended attributes' area's byte offset.
    pub xattr_area: u64,
    /// The first block a new file takes, and the end (exclusive) of the free blocks.
    pub next: u64,
    pub end: u64,
}

/// The image of `len` bytes whose superblock says blocks of `2^bits` bytes, `blocks` of them, the
/// metadata area at block `meta_blk` and the shared xattr area at `xattr_blk`, with new blocks to
/// come from the bytes `free_start..free_end`. Refused when the block size isn't edited, the
/// blocks pass the image's end or the metadata area starts at or past it. New blocks start at the
/// first block at or past both `free_start` and the filesystem's end, and end at the last block
/// boundary at or before both `free_end` and the image's end (the range may be empty).
pub fn layout(bits: u8, blocks: u32, meta_blk: u32, xattr_blk: u32, len: u64, free_start: u64, free_end: u64) -> Option<Layout> {
    let block = match block_size(bits) {
        Some(b) => b,
        None => return None,
    };
    // 32-bit counts of blocks of at most 64 KiB: under 2^48, no overflow.
    let fs_end = blocks as u64 * block;
    let meta = meta_blk as u64 * block;
    let xattr_area = xattr_blk as u64 * block;
    if fs_end > len {
        return None;
    }
    if meta >= len {
        return None;
    }
    let from = if free_start > fs_end { free_start } else { fs_end };
    let next = ceil_div(from, block);
    let top = if free_end < len { free_end } else { len };
    let end = top / block;
    Some(Layout { block, meta, xattr_area, next, end })
}

/// The byte offset of inode `nid`, whose header (up to [`MAX_HEAD`] bytes) must end inside an
/// image of `len` bytes when the metadata area starts at `meta`.
pub fn inode_at(nid: u64, meta: u64, len: u64) -> Option<u64> {
    let off = match nid.checked_mul(SLOT) {
        Some(o) => o,
        None => return None,
    };
    let at = match off.checked_add(meta) {
        Some(a) => a,
        None => return None,
    };
    match at.checked_add(MAX_HEAD) {
        Some(end) => {
            if end <= len {
                Some(at)
            } else {
                None
            }
        }
        None => None,
    }
}

/// The inode number of an inode put at the start of block `at`: its slot counted from `meta`.
/// Refused when the block starts before the metadata area, which no number reaches.
pub fn new_nid(at: u64, block: u64, meta: u64) -> Option<u64> {
    let off = match at.checked_mul(block) {
        Some(o) => o,
        None => return None,
    };
    if off < meta {
        return None;
    }
    let d = off - meta;
    if d % SLOT != 0 {
        return None;
    }
    Some(d / SLOT)
}

/// The end of the `n` bytes at `off`, when they all lie inside an image of `len` bytes.
pub fn read_range(off: u64, n: u64, len: u64) -> Option<u64> {
    match off.checked_add(n) {
        Some(end) => {
            if end <= len {
                Some(end)
            } else {
                None
            }
        }
        None => None,
    }
}

/// The first and last block (inclusive) of the `n` bytes at `off`, for `n` above 0 and blocks of
/// `block` bytes.
pub fn block_range(off: u64, n: u64, block: u64) -> Option<(u64, u64)> {
    if n == 0 || block == 0 {
        return None;
    }
    let last_byte = match off.checked_add(n - 1) {
        Some(e) => e,
        None => return None,
    };
    Some((off / block, last_byte / block))
}

/// Where a block's bytes meet a read: `len` bytes from byte `within` of the block go to byte `at`
/// of the read's buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReadPiece {
    pub at: u64,
    pub within: u64,
    pub len: u64,
}

/// The part of block `b` (blocks of `block` bytes) that the `n` bytes at `off` cover, or `None`
/// when it covers none of it: the bytes of an edited block that go over what was read.
pub fn staged_piece(b: u64, off: u64, n: u64, block: u64) -> Option<ReadPiece> {
    let start = match b.checked_mul(block) {
        Some(s) => s,
        None => return None,
    };
    let stop = match start.checked_add(block) {
        Some(s) => s,
        None => return None,
    };
    let read_end = match off.checked_add(n) {
        Some(e) => e,
        None => return None,
    };
    let from = if start > off { start } else { off };
    let to = if stop < read_end { stop } else { read_end };
    if to <= from {
        return None;
    }
    Some(ReadPiece { at: from - off, within: from - start, len: to - from })
}

/// One step of a write: `len` bytes at byte `within` of block `block`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WritePiece {
    pub block: u64,
    pub within: u64,
    pub len: u64,
}

/// The step of a write of `total` bytes at `off` that starts `pos` bytes in: the rest of the
/// block the cursor is in, or the rest of the data if that is shorter. Refused when `pos` is not
/// before `total`, the cursor wraps, or the block (all of it is read and staged) is not wholly
/// inside an image of `len` bytes.
pub fn write_piece(off: u64, pos: u64, total: u64, block: u64, len: u64) -> Option<WritePiece> {
    if block == 0 || pos >= total {
        return None;
    }
    let at = match off.checked_add(pos) {
        Some(a) => a,
        None => return None,
    };
    let b = at / block;
    let within = at % block;
    let room = block - within;
    let left = total - pos;
    let n = if room < left { room } else { left };
    let stop = match b.checked_add(1) {
        Some(s) => match s.checked_mul(block) {
            Some(e) => e,
            None => return None,
        },
        None => return None,
    };
    if stop > len {
        return None;
    }
    Some(WritePiece { block: b, within, len: n })
}

/// The end of the `n` blocks taken from block `next` when the free blocks end at `end`
/// (exclusive): the next `next`. Refused when they don't all fit.
pub fn alloc_range(next: u64, n: u64, end: u64) -> Option<u64> {
    match next.checked_add(n) {
        Some(e) => {
            if e <= end {
                Some(e)
            } else {
                None
            }
        }
        None => None,
    }
}

/// Data block `i` of a new file whose `1 + data_blocks` blocks start at `at` (the header's block,
/// then the data's): `None` unless `i < data_blocks`.
pub fn data_block(at: u64, i: u64, data_blocks: u64) -> Option<u64> {
    if i >= data_blocks {
        return None;
    }
    match at.checked_add(1) {
        Some(first) => first.checked_add(i),
        None => None,
    }
}

/// What a new file takes: its data inline after the header in the header's block, or in
/// `data_blocks` blocks of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NewInode {
    pub inline: bool,
    pub data_blocks: u64,
}

/// Where a new file's `data_len` bytes go after a header (with its xattrs) of `head_len` bytes in
/// a block of `block` bytes. Refused when the header alone doesn't fit its block.
pub fn new_inode(head_len: u64, data_len: u64, block: u64) -> Option<NewInode> {
    if head_len > block {
        return None;
    }
    // head_len <= block, so the sum is exact unless data_len is near 2^64: then it isn't inline.
    let inline = match head_len.checked_add(data_len) {
        Some(s) => s <= block,
        None => false,
    };
    let data_blocks = if inline { 0 } else { ceil_div(data_len, block) };
    Some(NewInode { inline, data_blocks })
}

/// An inode's header length from its `i_format`: 64 for the extended version (bit 0), else 32.
pub fn head_len(format: u16) -> u64 {
    if format & 1 != 0 { 64 } else { 32 }
}

/// The length of the xattr body after an inode's header, from `i_xattr_icount`: 0, or the 12-byte
/// header and `icount - 1` shared ids.
pub fn xattr_len(icount: u16) -> u64 {
    if icount == 0 { 0 } else { 12 + (icount as u64 - 1) * 4 }
}

/// Where inline data and the whole blocks before it are: `full` bytes in whole blocks at the
/// inode's `raw` block, then `len` bytes at `tail_at`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InlineTail {
    pub full: u64,
    pub tail_at: u64,
    pub len: u64,
}

/// The layout of `size` bytes of a `FLAT_INLINE` file whose inode (header and xattrs
/// `head + xattrs` bytes) is at `at`: whole blocks, then a tail that must lie inside one block.
/// Refused when the tail crosses a block or an offset wraps.
pub fn inline_tail(at: u64, head: u64, xattrs: u64, size: u64, block: u64) -> Option<InlineTail> {
    if block == 0 {
        return None;
    }
    let full = size / block * block;
    let len = size - full;
    let hx = match head.checked_add(xattrs) {
        Some(h) => h,
        None => return None,
    };
    let tail_at = match at.checked_add(hx) {
        Some(t) => t,
        None => return None,
    };
    // tail_at % block < block, so the room left in its block is exact (and the sum would not be).
    if len > block - tail_at % block {
        return None;
    }
    Some(InlineTail { full, tail_at, len })
}

/// The first byte of a flat file's data: block `raw` of `block` bytes.
pub fn data_start(raw: u32, block: u64) -> Option<u64> {
    (raw as u64).checked_mul(block)
}

/// The offset of shared xattr `id` (4-byte units) in the area at `xattr_area`.
pub fn shared_xattr_at(xattr_area: u64, id: u32) -> Option<u64> {
    xattr_area.checked_add(id as u64 * 4)
}

/// The start of shared id `i` in an inode's xattr body of `body_len` bytes: the 12-byte header,
/// then 4 bytes each. Refused when it ends past the body.
pub fn shared_id(i: u64, body_len: u64) -> Option<u64> {
    if i > 0xFFFF {
        return None;
    }
    let at = 12 + i * 4;
    if at + 4 <= body_len { Some(at) } else { None }
}

/// The length of an inline xattr entry: its 4-byte header, name and value, padded to 4.
pub fn xattr_entry_len(name_len: u8, value_len: u16) -> u64 {
    (4 + name_len as u64 + value_len as u64 + 3) / 4 * 4
}

/// The end of the inline xattr entry at `at` in a body of `body_len` bytes whose header says
/// `name_len` and `value_len`; refused when it ends past the body.
pub fn inline_entry(at: u64, body_len: u64, name_len: u8, value_len: u16) -> Option<u64> {
    let end = match at.checked_add(xattr_entry_len(name_len, value_len)) {
        Some(e) => e,
        None => return None,
    };
    if end <= body_len { Some(end) } else { None }
}

/// The number of entries of a directory block of `blk_len` bytes whose first name is at `first`:
/// the entries are `first / 12` dirents, so `first` must be a multiple of 12 and inside the block.
pub fn dir_entries(first: u64, blk_len: u64) -> Option<u64> {
    if first < DIRENT || first % DIRENT != 0 || first >= blk_len {
        return None;
    }
    Some(first / DIRENT)
}

/// Whether a name running from `start` to `end` is inside a directory block of `blk_len` bytes
/// whose first name is at `first`: after the dirents, not backwards and not past the block.
pub fn dir_name_span(first: u64, start: u64, end: u64, blk_len: u64) -> bool {
    start >= first && start <= end && end <= blk_len
}

/// What adding one more entry to a directory block being packed does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirStep {
    /// The entry fits: the block now holds `used` bytes.
    Fits { used: u64 },
    /// It doesn't: start a new block, which then holds `used` bytes.
    NewBlock { used: u64 },
    /// The entry alone is bigger than a block.
    TooBig,
}

/// A directory block of `block` bytes holding `used` bytes of dirents and names, and one more
/// entry with a name of `name_len` bytes.
pub fn dir_step(used: u64, name_len: u64, block: u64) -> DirStep {
    let need = match name_len.checked_add(DIRENT) {
        Some(n) => n,
        None => return DirStep::TooBig,
    };
    if need > block {
        return DirStep::TooBig;
    }
    // need <= block, and used <= block is the caller's loop invariant: used + need < 2^17 + 2^17
    // unless the caller lied, which `checked_add` covers.
    match used.checked_add(need) {
        Some(u) => {
            if u <= block {
                DirStep::Fits { used: u }
            } else {
                DirStep::NewBlock { used: need }
            }
        }
        None => DirStep::NewBlock { used: need },
    }
}

/// The 16-bit offset to write for a name of `name_len` bytes put at `name_at` in a directory block
/// of `block` bytes: refused when the name ends past the block or the offset doesn't fit 16 bits.
pub fn dir_name_at(name_at: u64, name_len: u64, block: u64) -> Option<u16> {
    let end = match name_at.checked_add(name_len) {
        Some(e) => e,
        None => return None,
    };
    if end > block || name_at > 0xFFFF {
        return None;
    }
    Some(name_at as u16)
}

#[cfg(test)]
mod tests;
