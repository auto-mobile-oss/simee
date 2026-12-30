//! adb's wire framing: whether a message header is one, where its payload ends, whether the
//! payload's checksum matches, and where a `shell,v2` or `sync:` packet ends. No I/O and no
//! dependencies.
//!
//! The device (or anything listening on its port) writes every byte read here. `emu-proto`'s
//! `adb_wire` decoders call these before they slice a payload or a packet. Charon and Aeneas
//! translate this crate to Lean, and `verify/` proves, for every input:
//!
//! - no function panics or overflows, on a 32-bit `usize` too (the website's wasm build);
//! - [`magic_ok`] holds exactly when the magic is the command's complement;
//! - [`framed`] refuses exactly the lengths over the maximum, and says a frame is complete exactly
//!   when its header and payload are buffered, ending at `header + len`, inside the buffer;
//! - [`sum_byte`] adds a byte modulo 2^32, so folding it over a payload gives adb's checksum, the
//!   sum of its bytes modulo 2^32; [`checksum_ok`] holds exactly when the sums match or checking
//!   is off.
//!
//! Keep it inside the Rust that Aeneas translates (docs/verification.md "Writing a verified
//! crate"). `scripts/verify.sh` fails when a change here leaves the Lean model stale.
#![no_std]

/// A message header: command, two arguments, payload length, payload checksum, magic.
pub const HEADER: u32 = 24;
/// A `shell,v2` packet's header: an id byte and a 32-bit length.
pub const SHELL_HEADER: u32 = 5;
/// A `sync:` reply's header: a 4-byte id and a 32-bit length.
pub const SYNC_HEADER: u32 = 8;

/// Whether a header's magic is its command's complement, as every adb message's is.
pub fn magic_ok(command: u32, magic: u32) -> bool {
    magic == command ^ 0xffff_ffff
}

/// What a buffer starting with a frame's header says about the frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Framing {
    /// The length is over the maximum: not this protocol, or a peer to stop reading.
    Refused,
    /// The payload isn't all here yet: wait for more.
    Partial,
    /// The frame is the first `end` bytes; the payload starts after the header.
    Complete { end: u64 },
}

/// The frame at the start of `buffered` bytes whose `header`-byte header says its payload is
/// `len` bytes, with payloads over `max` refused. Counted in `u64`, so `header + len` never
/// overflows a 32-bit `usize`.
pub fn framed(buffered: u64, header: u32, len: u32, max: u32) -> Framing {
    if len > max {
        return Framing::Refused;
    }
    let end = header as u64 + len as u64;
    if buffered < end { Framing::Partial } else { Framing::Complete { end } }
}

/// One more byte of adb's payload checksum: the running sum plus the byte, modulo 2^32.
pub fn sum_byte(sum: u32, b: u8) -> u32 {
    sum.wrapping_add(b as u32)
}

/// Whether a payload whose bytes sum to `got` passes a header that says `want`: always when the
/// peer's version skips checksums (`check` false), else exactly when they match.
pub fn checksum_ok(check: bool, want: u32, got: u32) -> bool {
    !check || want == got
}

#[cfg(test)]
mod tests;
