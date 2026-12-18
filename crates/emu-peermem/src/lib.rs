//! What a vhost-user or vfio-user peer may say about memory: the regions of its memory table,
//! where a ring it names lies in guest memory, how a region of its RAM fd becomes guest RAM, and
//! which accesses to a device region it may make. No I/O and no dependencies.
//!
//! The peer (a frontend on a Unix socket) writes every value read here: region addresses, sizes
//! and fd offsets, ring addresses and sizes, region access offsets and counts. `emu-vmm`'s
//! `vhost_user` and `vfio_user` call these before they map memory, translate an address or touch a
//! region. Charon and Aeneas translate this crate to Lean, and `verify/` proves, for every input:
//!
//! - no function panics or overflows;
//! - [`region_ok`] accepts exactly the non-empty regions whose guest and frontend ranges both lie
//!   below 2^64;
//! - [`translate`] returns a guest address only when the whole range lies in the region, and then
//!   the address the range starts at, with the range's guest end below 2^64: a lookup never
//!   returns a region that holds only part of a ring, and never wraps;
//! - [`ring_lens`] are the split ring's sizes in bytes for a ring of `num` entries;
//! - [`fits_file`] and [`access`] hold exactly when `offset + len` is within the bound;
//!   [`covered`] exactly when a region lies inside a mapped span at the same file offset;
//! - [`round_up`] is the least multiple of the page at or above its input, or `None` past 2^64.
//!
//! Keep it inside the Rust that Aeneas translates (docs/verification.md "Writing a verified
//! crate"). `scripts/verify.sh` fails when a change here leaves the Lean model stale.
#![no_std]

/// Whether a memory table region of `size` bytes at guest address `gpa` and frontend address
/// `uaddr` is one this backend can use: not empty, and neither range passing 2^64.
pub fn region_ok(gpa: u64, size: u64, uaddr: u64) -> bool {
    size > 0 && gpa <= u64::MAX - size && uaddr <= u64::MAX - size
}

/// The guest address of the `len` bytes at frontend address `uaddr`, through the region of
/// `r_size` bytes at frontend address `r_uaddr` and guest address `r_gpa`: `None` unless all of
/// them lie in the region and their guest range lies below 2^64.
pub fn translate(r_gpa: u64, r_size: u64, r_uaddr: u64, uaddr: u64, len: u64) -> Option<u64> {
    if uaddr < r_uaddr {
        return None;
    }
    let off = uaddr - r_uaddr;
    if off > r_size || len > r_size - off {
        return None;
    }
    if r_gpa > u64::MAX - off {
        return None;
    }
    let gpa = r_gpa + off;
    if gpa > u64::MAX - len { None } else { Some(gpa) }
}

/// A split ring's three parts, in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RingLens {
    /// The descriptor table: 16 bytes per entry.
    pub desc: u64,
    /// The available ring: flags, index, an entry per descriptor, and the used event.
    pub avail: u64,
    /// The used ring: flags, index, 8 bytes per entry, and the avail event.
    pub used: u64,
}

/// The sizes of a ring of `num` entries (virtio 1.x, 2.7 "Split Virtqueues"), the event fields
/// included so a ring translated whole holds them too.
pub fn ring_lens(num: u16) -> RingLens {
    let n = num as u64;
    RingLens { desc: 16 * n, avail: 6 + 2 * n, used: 6 + 8 * n }
}

/// Whether `len` bytes at `offset` lie within the first `bound` bytes: an fd's pieces within the
/// file, an access within a device region.
pub fn fits_file(offset: u64, len: u64, bound: u64) -> bool {
    offset <= bound && len <= bound - offset
}

/// Whether a `count`-byte access at `offset` lies within a region of `size` bytes.
pub fn access(offset: u64, count: u64, size: u64) -> bool {
    fits_file(offset, count, size)
}

/// Whether a region of `size` bytes at guest address `gpa` and fd offset `offset` lies inside the
/// mapped span of `n` bytes at guest address `g` and fd offset `o`, at the same guest-to-file
/// offset: the same memory re-sliced, nothing new to map.
pub fn covered(g: u64, n: u64, o: u64, gpa: u64, size: u64, offset: u64) -> bool {
    if gpa < g || offset < o {
        return false;
    }
    let into = gpa - g;
    into <= n && size <= n - into && offset - o == into
}

/// `x` rounded up to a multiple of `page`, or `None` when `page` is 0 or the result would pass
/// 2^64.
pub fn round_up(x: u64, page: u64) -> Option<u64> {
    if page == 0 {
        return None;
    }
    let rem = x % page;
    if rem == 0 {
        return Some(x);
    }
    let add = page - rem;
    if x > u64::MAX - add { None } else { Some(x + add) }
}

#[cfg(test)]
mod tests;
