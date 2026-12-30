//! The length math of the frames the userspace network stack reads from the guest and writes to
//! it: IPv4 header and total lengths, a TCP header's data offset, a UDP datagram's length, and
//! IPv4 fragmentation. No I/O and no dependencies.
//!
//! The guest writes every header field read here, so every value may be anything. `emu-vmm`'s
//! `net::packet` calls these before it slices a frame, and for every fragment it builds. Charon
//! and Aeneas translate this crate to Lean, and `verify/` proves, for every input:
//!
//! - no function panics or overflows;
//! - [`ipv4_span`], [`ipv4_clamped`], [`udp_end`] and [`ip_payload_start`] return bounds inside the
//!   bytes there are, so the slices `net::packet` takes with them never panic, and
//!   [`ipv4_span`] and [`udp_end`] accept exactly the headers whose lengths are consistent;
//! - [`fragment`] takes at most [`FRAGMENT`] bytes from the offset, sets "more fragments" exactly
//!   when bytes remain, and writes the fragment's length and offset into their header fields
//!   without truncation for any datagram up to 64 KiB; walking a datagram with it takes
//!   [`fragments`] steps and covers every byte once;
//! - [`fold`] is the one's complement of the 16-bit one's complement sum of a 32-bit sum.
//!
//! Keep it inside the Rust that Aeneas translates (docs/verification.md "Writing a verified
//! crate"). `scripts/verify.sh` fails when a change here leaves the Lean model stale.
#![no_std]

/// An IPv4 header with no options.
pub const IP_HDR: usize = 20;
/// A UDP header.
pub const UDP_HDR: usize = 8;
/// A TCP header with no options.
pub const TCP_HDR: usize = 20;
/// The guest's MTU: no GSO, so no IP packet in either direction is larger.
pub const MTU: usize = 1500;
/// Payload bytes per fragment: what the MTU leaves after the IP header, rounded down to a
/// multiple of 8, `(MTU - IP_HDR) & !7` (a test checks it). Written as a number because `!7`
/// depends on the width of `usize`, which the Lean model leaves open.
pub const FRAGMENT: usize = 1480;

/// Where an IPv4 header ends and its packet ends, in a buffer of `len` bytes starting at the
/// header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    /// The header's length in bytes (`IHL * 4`), where the transport header starts.
    pub start: usize,
    /// The packet's end: its total length.
    pub end: usize,
}

/// The header length (`IHL * 4`) in an IPv4 header's first byte.
pub fn ihl_bytes(version_ihl: u8) -> usize {
    ((version_ihl & 0x0f) as usize) * 4
}

/// An IPv4 packet's header and total length, from its first byte (`version_ihl`) and total length
/// field, in `len` bytes: `None` unless it is version 4, `len` holds a whole minimal header, and
/// `IP_HDR <= start <= end <= len`.
pub fn ipv4_span(len: usize, version_ihl: u8, total_len: u16) -> Option<Span> {
    if len < IP_HDR || version_ihl >> 4 != 4 {
        return None;
    }
    let start = ihl_bytes(version_ihl);
    let end = total_len as usize;
    if start < IP_HDR || end < start || end > len {
        return None;
    }
    Some(Span { start, end })
}

/// The transport bytes of an IPv4 packet whose total length field may claim more than `len`:
/// the total clamped to `len`, and `None` when the header is shorter than [`IP_HDR`] or ends
/// past that.
pub fn ipv4_clamped(len: usize, version_ihl: u8, total_len: u16) -> Option<Span> {
    let start = ihl_bytes(version_ihl);
    let mut end = total_len as usize;
    if len < end {
        end = len;
    }
    if start < IP_HDR || end < start {
        return None;
    }
    Some(Span { start, end })
}

/// Whether a TCP segment of `l4_len` bytes, whose data offset byte (header byte 12) is
/// `data_offset`, has a whole header and no payload.
pub fn tcp_no_payload(l4_len: usize, data_offset: u8) -> bool {
    l4_len >= TCP_HDR && l4_len <= ((data_offset >> 4) as usize) * 4
}

/// The end of a UDP datagram's payload, from its length field, in `l4_len` transport bytes:
/// `None` unless `UDP_HDR <= udp_len <= l4_len`.
pub fn udp_end(l4_len: usize, udp_len: u16) -> Option<usize> {
    let end = udp_len as usize;
    if l4_len < UDP_HDR || end < UDP_HDR || end > l4_len {
        return None;
    }
    Some(end)
}

/// Where the IPv4 payload starts in `len` bytes an ICMP datagram socket returned, whose first byte
/// is `first`: Darwin includes the IP header, Linux doesn't. `None` when the header claims more
/// bytes than there are.
pub fn ip_payload_start(len: usize, first: u8) -> Option<usize> {
    if len == 0 || first >> 4 != 4 {
        return Some(0);
    }
    let start = ihl_bytes(first);
    if start > len {
        return None;
    }
    Some(start)
}

/// How many frames an `len`-byte IP payload takes: one at least, then one per [`FRAGMENT`].
pub fn fragments(len: usize) -> usize {
    let n = len / FRAGMENT;
    let n = if n * FRAGMENT == len { n } else { n + 1 };
    if n == 0 { 1 } else { n }
}

/// One fragment of an IPv4 payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fragment {
    /// The end of this fragment's bytes in the payload.
    pub end: usize,
    /// Whether bytes remain after it ("more fragments").
    pub more: bool,
    /// The fragment's IPv4 total length field: the header and its bytes.
    pub total_len: u16,
    /// The flags and fragment offset field: "more fragments" and the offset in 8-byte units.
    pub flags_offset: u16,
}

/// The fragment of an `len`-byte IP payload that starts at `offset`, which is at most `len`.
pub fn fragment(len: usize, offset: usize) -> Fragment {
    let end = if len - offset < FRAGMENT { len } else { offset + FRAGMENT };
    let more = end < len;
    let total_len = (IP_HDR + (end - offset)) as u16;
    let mf: u16 = if more { 0x2000 } else { 0 };
    let flags_offset = mf | ((offset / 8) as u16 & 0x1fff);
    Fragment { end, more, total_len, flags_offset }
}

/// The Internet checksum of a running 32-bit sum: the sum folded to 16 bits with end-around
/// carry, complemented. Two folds take any `u32` below 2^16.
pub fn fold(acc: u32) -> u16 {
    let a = (acc & 0xffff) + (acc >> 16);
    let a = (a & 0xffff) + (a >> 16);
    !(a as u16)
}

#[cfg(test)]
mod tests;
