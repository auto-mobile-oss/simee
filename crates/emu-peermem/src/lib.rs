//! Whether a mapping fits the file behind it: a size rounded up to whole pages, and a range within
//! a bound. No I/O and no dependencies.
//!
//! `emu-vmm`'s `virtio::blob_window` calls both before it maps a blob's descriptor.
//! Charon and Aeneas translate this crate to Lean, and `verify/` proves, for every input:
//!
//! - no function panics or overflows;
//! - [`fits_file`] holds exactly when `offset + len` is within the bound;
//! - [`round_up`] is the least multiple of the page at or above its input, or `None` past 2^64.
//!
//! Keep it inside the Rust that Aeneas translates (docs/verification.md "Writing a verified
//! crate"). `scripts/verify.sh` fails when a change here leaves the Lean model stale.
#![no_std]

/// Whether `len` bytes at `offset` lie within the first `bound` bytes of a file.
pub fn fits_file(offset: u64, len: u64, bound: u64) -> bool {
    offset <= bound && len <= bound - offset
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
