//! The goldfish pipe's guest-controlled bounds: where a command page's fields lie, how many
//! buffers a command names and how many bytes they add up to, where a read's second slice goes,
//! where signaled pipes are written; and the pipe services' message framing (a little-endian
//! length prefix, or qemud's four hex digits). No I/O and no dependencies.
//!
//! The guest writes every value read here: the command page address, its buffer count, each
//! buffer's address and size, the signal buffer and count, and every byte of a pipe message.
//! `emu-vmm`'s `devices::goldfish_pipe` and the `pipe` services call these before they read or
//! write guest memory or slice a message. Charon and Aeneas translate this crate to Lean, and
//! `verify/` proves, for every input:
//!
//! - no function panics or overflows;
//! - [`page_fits`] holds exactly when the whole command page lies below 2^64, so every field
//!   address the device forms from it is exact;
//! - [`buffer_count`] is at most [`MAX_BUFFERS`], and [`add_transfer`] keeps a command's total at
//!   most [`MAX_TRANSFER`], refusing the buffer that would pass it, so the device never allocates
//!   more than that for one command and its byte counts fit the `i32` it reports;
//! - [`split`] cuts a read into two parts that add up to it, the first no longer than the queue's
//!   front slice; [`offset`] and [`signal_slot`] are exact or `None`, never wrapped;
//! - [`length_prefixed`] refuses exactly the lengths over the limit, and says a message is
//!   complete exactly when its prefix and body are buffered, ending at `4 + len`;
//! - [`hex4`] accepts exactly four hex digits and returns their value, below 2^16.
//!
//! Keep it inside the Rust that Aeneas translates (docs/verification.md "Writing a verified
//! crate"). `scripts/verify.sh` fails when a change here leaves the Lean model stale.
#![no_std]

/// The most buffers one command names: the guest driver pins at most this many pages per
/// transfer.
pub const MAX_BUFFERS: u32 = 336;
/// A guest page.
pub const PAGE: u64 = 4096;
/// The most bytes one command moves: [`MAX_BUFFERS`] pages, `336 * 4096` (a test checks it). The
/// guest driver pins at most that many pages per transfer, so a real command never asks for more.
pub const MAX_TRANSFER: u64 = 1_376_256;

/// The command's code (`i32`).
pub const CB_CMD: u64 = 0;
/// Where the device writes the command's status (`i32`).
pub const CB_STATUS: u64 = 8;
/// How many buffers the command names (`u32`).
pub const CB_BUFFERS_COUNT: u64 = 16;
/// Where the device writes how many bytes it moved (`i32`).
pub const CB_CONSUMED: u64 = 20;
/// The buffers' guest addresses, [`MAX_BUFFERS`] `u64`s.
pub const CB_PTRS: u64 = 24;
/// The buffers' sizes, [`MAX_BUFFERS`] `u32`s: `CB_PTRS + 8 * MAX_BUFFERS` (a test checks it).
pub const CB_SIZES: u64 = 2712;
/// One past the command page's last byte: `CB_SIZES + 4 * MAX_BUFFERS` (a test checks it).
pub const CB_END: u64 = 4056;

/// The most pipes one read of the signaled register reports.
pub const MAX_SIGNALED: u32 = 64;

/// The largest qemud message: four hex digits of length.
pub const QEMUD_MAX: u32 = 0xffff;

/// Whether the command page at guest address `cb` lies wholly below 2^64, so `cb + field` is exact
/// for every field up to [`CB_END`]. A page that would wrap is refused.
pub fn page_fits(cb: u64) -> bool {
    cb <= u64::MAX - CB_END
}

/// How many buffers a command names: the guest's count, at most [`MAX_BUFFERS`].
pub fn buffer_count(raw: u32) -> u32 {
    if raw < MAX_BUFFERS { raw } else { MAX_BUFFERS }
}

/// A command's running byte total after one more buffer of `len` bytes, or `None` when that passes
/// [`MAX_TRANSFER`]: the command is refused before anything is allocated or read.
pub fn add_transfer(total: u64, len: u32) -> Option<u64> {
    if total > MAX_TRANSFER {
        return None;
    }
    let len = len as u64;
    if len > MAX_TRANSFER - total { None } else { Some(total + len) }
}

/// `base + by`, or `None` where that passes 2^64: a guest address the device would otherwise wrap.
pub fn offset(base: u64, by: u64) -> Option<u64> {
    if base <= u64::MAX - by { Some(base + by) } else { None }
}

/// The bytes of a `n`-byte read that come from the queue's front slice of `front` bytes, and the
/// rest, from its back slice.
pub fn split(n: u64, front: u64) -> (u64, u64) {
    if n <= front { (n, 0) } else { (front, n - front) }
}

/// How many signaled pipes one read reports: the guest's count, the queue's length and
/// [`MAX_SIGNALED`], whichever is least.
pub fn signal_batch(count: u32, queued: u64) -> u32 {
    let c = if count < MAX_SIGNALED { count } else { MAX_SIGNALED };
    if (c as u64) <= queued { c } else { queued as u32 }
}

/// Where the `i`th signaled pipe's 8-byte entry goes in the guest's signal buffer at `base`, or
/// `None` past [`MAX_SIGNALED`] or where the entry would wrap.
pub fn signal_slot(base: u64, i: u32) -> Option<u64> {
    if i >= MAX_SIGNALED {
        return None;
    }
    let at = 8 * i as u64;
    if base <= u64::MAX - 8 - at { Some(base + at) } else { None }
}

/// What a buffer holding a length prefix says about its first message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Frame {
    /// The length is over the limit: not this protocol, or a guest to stop reading.
    Refused,
    /// The body isn't all here yet: wait for more.
    Partial,
    /// The message is the `4..end` bytes after the prefix; the next one starts at `end`.
    Complete { end: u64 },
}

/// The first message of a buffer of `buffered` bytes whose 4-byte prefix says `len`, with
/// messages over `max` bytes refused.
pub fn length_prefixed(buffered: u64, len: u32, max: u32) -> Frame {
    if len > max {
        return Frame::Refused;
    }
    let need = 4 + len as u64;
    if buffered < need { Frame::Partial } else { Frame::Complete { end: need } }
}

/// A hex digit's value (either case), or 16 for any other byte.
pub fn hex_value(b: u8) -> u32 {
    // Highest range first, so each test needs only its upper bound.
    if b >= b'a' {
        if b <= b'f' { (b - b'a') as u32 + 10 } else { 16 }
    } else if b >= b'A' {
        if b <= b'F' { (b - b'A') as u32 + 10 } else { 16 }
    } else if b >= b'0' {
        if b <= b'9' { (b - b'0') as u32 } else { 16 }
    } else {
        16
    }
}

/// The value of four hex digits, most significant first (qemud's length), or `None` when any
/// byte isn't one.
pub fn hex4(a: u8, b: u8, c: u8, d: u8) -> Option<u32> {
    let (a, b, c, d) = (hex_value(a), hex_value(b), hex_value(c), hex_value(d));
    if a < 16 && b < 16 && c < 16 && d < 16 { Some(a * 4096 + b * 256 + c * 16 + d) } else { None }
}

#[cfg(test)]
mod tests;
