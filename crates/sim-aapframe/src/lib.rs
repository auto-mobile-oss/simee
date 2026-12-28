//! Android Auto's frame lengths and message reassembly bounds: where a frame ends, whether a first
//! frame's announced message size is admitted, and whether one more frame keeps a message inside
//! the size it announced. No I/O and no dependencies.
//!
//! The phone (or anything on the other end of the USB or TCP stream) writes every byte read here.
//! `sim-aap`'s `frame::FrameReader` and `frame::Assembler` call these before they slice a frame
//! or grow a message. Charon and Aeneas translate this crate to Lean, and `verify/` proves, for
//! every input:
//!
//! - no function panics or overflows;
//! - [`frame_end`] says a frame is complete exactly when its header and payload are buffered,
//!   and then where its payload starts and where it ends, inside the buffer;
//! - [`start`] admits a message exactly when it is at most [`MAX_MESSAGE`] bytes, keeps every
//!   unfinished message together within [`MAX_BUFFERED`], and its first frame fits it;
//! - [`more`], walked over a message's frames as the assembler walks them, never lets the bytes
//!   held pass the announced size, and completes the message exactly at that size.
//!
//! Keep it inside the Rust that Aeneas translates (docs/verification.md "Writing a verified
//! crate"). `scripts/verify.sh` fails when a change here leaves the Lean model stale.
#![no_std]

/// A frame's header: channel, flags and a 16-bit payload size.
pub const HEADER: u64 = 4;
/// The header of a first frame whose message continues: the 4 bytes and a 32-bit total size.
pub const HEADER_WITH_TOTAL: u64 = 8;
/// The largest message put back together: refuses a peer that announces more (video frames are
/// well under it).
pub const MAX_MESSAGE: u64 = 4 << 20;
/// The most the unfinished messages of all channels may announce together (a peer can open 256
/// channels, each under [`MAX_MESSAGE`]).
pub const MAX_BUFFERED: u64 = 8 << 20;

/// Whether a frame's flags say a total size follows the header: first but not last, a message
/// that continues in later frames.
pub fn has_total(flags: u8) -> bool {
    flags & 3 == 1
}

/// What a buffer starting with a frame's header says about the frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AapFrame {
    /// The frame isn't all here yet: wait for more.
    Partial,
    /// The frame is the first `end` bytes, its payload from `head` to `end`.
    Complete { head: u64, end: u64 },
}

/// The frame at the start of `buffered` bytes whose header has `flags` and payload `size`.
pub fn frame_end(buffered: u64, flags: u8, size: u16) -> AapFrame {
    let head = if has_total(flags) { HEADER_WITH_TOTAL } else { HEADER };
    let end = head + size as u64;
    if buffered < end { AapFrame::Partial } else { AapFrame::Complete { head, end } }
}

/// Where a message being put back together stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reassembly {
    /// The peer broke the protocol: too big, too much buffered, or more (or fewer) bytes than it
    /// announced. Drop the message.
    Refused,
    /// `have` bytes are held; more frames follow.
    Partial { have: u64 },
    /// The message has exactly its announced size.
    Complete,
}

/// A first frame with `first` payload bytes of a message announced as `total` bytes, while the
/// unfinished messages of other channels announced `announced` bytes together.
pub fn start(total: u32, first: u64, announced: u64) -> Reassembly {
    let total = total as u64;
    if total > MAX_MESSAGE {
        return Reassembly::Refused;
    }
    if announced > MAX_BUFFERED - total {
        return Reassembly::Refused;
    }
    if first > total {
        return Reassembly::Refused;
    }
    Reassembly::Partial { have: first }
}

/// `add` more payload bytes for a message holding `have` of its announced `total`, in its `last`
/// frame or not. Refused before the bytes are kept when they would pass `total`.
pub fn more(have: u64, add: u64, total: u64, last: bool) -> Reassembly {
    if have > total {
        return Reassembly::Refused;
    }
    if add > total - have {
        return Reassembly::Refused;
    }
    let have = have + add;
    if last { if have == total { Reassembly::Complete } else { Reassembly::Refused } } else { Reassembly::Partial { have } }
}

#[cfg(test)]
mod tests;
