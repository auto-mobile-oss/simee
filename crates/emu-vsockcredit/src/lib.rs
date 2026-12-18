//! virtio-vsock's credit accounting (virtio 1.x, section 5.10.6.3), with no I/O and no
//! dependencies.
//!
//! Each side of a stream counts the bytes it sent (`tx_cnt`) and the bytes it handed on
//! (`fwd_cnt`) in wrapping 32-bit counters, and tells the other its buffer size (`buf_alloc`) and
//! `fwd_cnt` in every header. The guest sets its own counters, so every value here may be
//! anything. `emu-vmm`'s `virtio::vsock` calls these for every credit it computes, every packet
//! it sizes and every guest packet it admits. Charon and Aeneas translate this crate to Lean, and
//! `verify/` proves, for every input and across counter wraparound:
//!
//! - no function panics or overflows;
//! - [`tx_credit`] is what the guest's buffer has left, and a packet [`send_len`] sizes never
//!   takes the guest past its `buf_alloc`;
//! - [`rx_fits`] admits a guest packet exactly when it stays inside the credit the host
//!   advertised, so the host never buffers more than `buf_alloc` from one stream;
//! - [`forwarded`] never moves `fwd_cnt` backwards or past what was received.
//!
//! Keep it inside the Rust that Aeneas translates (docs/verification.md "Writing a verified
//! crate"). `scripts/verify.sh` fails when a change here leaves the Lean model stale.
#![no_std]

/// Bytes sent and not yet handed on by the receiver: `tx_cnt - fwd_cnt`, modulo 2^32.
pub fn in_flight(tx_cnt: u32, fwd_cnt: u32) -> u32 {
    tx_cnt.wrapping_sub(fwd_cnt)
}

/// Bytes the receiver can still take: its `buf_alloc` less what is in flight, or 0 when it
/// reports more in flight than its buffer (a `fwd_cnt` ahead of what was sent, or a buffer it
/// shrank).
pub fn tx_credit(buf_alloc: u32, fwd_cnt: u32, tx_cnt: u32) -> u32 {
    buf_alloc.saturating_sub(in_flight(tx_cnt, fwd_cnt))
}

/// The payload of the next packet: no more than what is waiting (`pending`), the receiver's
/// `credit`, the room in its buffer (`room`) or the largest packet (`max_pkt`).
pub fn send_len(pending: usize, credit: u32, room: usize, max_pkt: u32) -> u32 {
    let mut n = credit;
    if max_pkt < n {
        n = max_pkt;
    }
    if (pending as u64) < (n as u64) {
        n = pending as u32;
    }
    if (room as u64) < (n as u64) {
        n = room as u32;
    }
    n
}

/// Whether `len` more bytes from the guest stay inside the credit the host advertised: with
/// `rx_cnt` received and `advertised_fwd` the last `fwd_cnt` the guest heard, at most
/// `buf_alloc` may be in flight.
pub fn rx_fits(rx_cnt: u32, advertised_fwd: u32, len: u32, buf_alloc: u32) -> bool {
    in_flight(rx_cnt.wrapping_add(len), advertised_fwd) <= buf_alloc
}

/// The host's `fwd_cnt` once a handler holds `backlog` of the `rx_cnt` bytes received: everything
/// else was handed on. Never behind `fwd_cnt` and never past `rx_cnt`, whatever `backlog` a
/// handler reports.
pub fn forwarded(rx_cnt: u32, fwd_cnt: u32, backlog: u64) -> u32 {
    let held = in_flight(rx_cnt, fwd_cnt);
    let backlog = if backlog < held as u64 { backlog as u32 } else { held };
    rx_cnt.wrapping_sub(backlog)
}

#[cfg(test)]
mod tests;
