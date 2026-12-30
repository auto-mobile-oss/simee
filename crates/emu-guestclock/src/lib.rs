//! The guest clock's schedule: guest counter time as a function of host counter time, frozen,
//! stepped, or run at a rate by quanta (`emu-proto`'s `guest_time` explains the model). No I/O
//! and no dependencies.
//!
//! `emu-proto`'s `GuestTime` keeps a [`Schedule`] and calls these for every reading, release and
//! deadline; `emu-vmm`'s `clock` programs the counter offset and holds vCPUs from them. Charon and
//! Aeneas translate this crate to Lean, and `verify/` proves, for every input:
//!
//! - no function panics or overflows (the schedule's sums wrap the way the guest's 64-bit
//!   counter does, and the deadlines saturate);
//! - [`guest_quantum`] is `quantum * rate`, at least 1;
//! - [`Schedule::guest_at`] never goes backwards as host time moves forward, short of the 64-bit
//!   counter wrapping;
//! - [`reanchor`] starts the next schedule no earlier than the guest already reached, so no
//!   freeze, rate change or step moves the counter back;
//! - [`release_offset`] makes the counter read exactly the schedule's time on release;
//! - [`Schedule::host_reaching`] and [`Schedule::next_change`] are never before `host`.
//!
//! Keep it inside the Rust that Aeneas translates (docs/verification.md "Writing a verified
//! crate"). `scripts/verify.sh` fails when a change here leaves the Lean model stale.
#![no_std]
// Aeneas has no model of `unwrap_or` or `saturating_mul` (they would translate to unproved
// axioms), so the match stays spelled out.
#![allow(clippy::manual_unwrap_or, reason = "Aeneas translates a match; Option combinators are axioms there")]

/// A rate of 1 in parts per million.
pub const PPM: u64 = 1_000_000;

/// Guest ticks per quantum at `rate_ppm`: `quantum * rate`, rounded down, at least 1 (and at most
/// `u64::MAX`).
pub fn guest_quantum(quantum: u64, rate_ppm: u64) -> u64 {
    let gq = (quantum as u128) * (rate_ppm as u128) / (PPM as u128);
    if gq == 0 {
        1
    } else if gq > u64::MAX as u128 {
        u64::MAX
    } else {
        gq as u64
    }
}

/// Guest time as a function of host time (both in counter ticks): guest time `anchor_guest` at
/// host time `anchor_host`, then, unless `frozen`, `guest_quantum` guest ticks per `quantum` host
/// ticks, run at the host's rate within each quantum (a fast rate jumps at the quantum's end, a
/// slow one holds for its rest).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Schedule {
    /// Host ticks per quantum, at least 1 (0 counts as 1).
    pub quantum: u64,
    /// Guest ticks per quantum ([`guest_quantum`]), at least 1 (0 counts as 1).
    pub guest_quantum: u64,
    pub frozen: bool,
    pub anchor_host: u64,
    pub anchor_guest: u64,
}

impl Schedule {
    fn q(&self) -> u64 {
        at_least_one(self.quantum)
    }

    fn gq(&self) -> u64 {
        at_least_one(self.guest_quantum)
    }

    /// Whole quanta since the anchor, and host ticks into the current one (none before it).
    pub fn position(&self, host: u64) -> (u64, u64) {
        let elapsed = host.saturating_sub(self.anchor_host);
        let q = self.q();
        (elapsed / q, elapsed % q)
    }

    /// The guest's counter at host time `host`.
    pub fn guest_at(&self, host: u64) -> u64 {
        if self.frozen {
            return self.anchor_guest;
        }
        let (k, within) = self.position(host);
        let gq = self.gq();
        let run = if within < gq { within } else { gq };
        self.anchor_guest.wrapping_add(k.wrapping_mul(gq)).wrapping_add(run)
    }

    /// Whether the schedule holds the guest at host time `host`: frozen, or in a slow rate's
    /// held part of a quantum.
    pub fn holds_at(&self, host: u64) -> bool {
        if self.frozen {
            return true;
        }
        let (_, within) = self.position(host);
        within >= self.gq()
    }

    /// The next host time after `host` at which a rated schedule does something (a jump, the
    /// start or end of a hold), saturating; `None` when frozen or at real time (`real`).
    pub fn next_change(&self, host: u64, real: bool) -> Option<u64> {
        if self.frozen || real {
            return None;
        }
        let (k, within) = self.position(host);
        let q = self.q();
        let start = self.anchor_host.saturating_add(saturating_mul(k, q));
        let at = start.saturating_add(next_step(q, self.gq(), within));
        Some(at_least(at, host))
    }

    /// The earliest host time at or after `host` when the guest's counter reaches `guest`
    /// (`u64::MAX` when that is past the host counter's range), or `None` while frozen.
    pub fn host_reaching(&self, guest: u64, host: u64) -> Option<u64> {
        if guest <= self.guest_at(host) {
            return Some(host);
        }
        if self.frozen {
            return None;
        }
        let m = guest.wrapping_sub(self.anchor_guest);
        let after = host_ticks_reaching(m, self.q(), self.gq());
        Some(at_least(self.anchor_host.saturating_add(after), host))
    }
}

/// `x`, or 1 for 0: a quantum of no ticks counts as one.
pub fn at_least_one(x: u64) -> u64 {
    if x == 0 { 1 } else { x }
}

/// `a * b`, or `u64::MAX` past it.
pub fn saturating_mul(a: u64, b: u64) -> u64 {
    match a.checked_mul(b) {
        Some(t) => t,
        None => u64::MAX,
    }
}

/// `t`, or `host` if that is later: no deadline before now.
pub fn at_least(t: u64, host: u64) -> u64 {
    if t < host { host } else { t }
}

/// Host ticks from a quantum's start to the schedule's next change, `within` ticks into it: a
/// slow rate's hold starts after `gq` ticks of running, everything else changes at the quantum's
/// end.
pub fn next_step(q: u64, gq: u64, within: u64) -> u64 {
    if gq < q && within < gq { gq } else { q }
}

/// Host ticks after the anchor at which a schedule of `q` host and `gq` guest ticks per quantum
/// (both at least 1) has added `m` guest ticks, or `u64::MAX` past the host counter's range.
pub fn host_ticks_reaching(m: u64, q: u64, gq: u64) -> u64 {
    let q = at_least_one(q);
    let gq = at_least_one(gq);
    let (k, rem) = (m / gq, m % gq);
    if rem == 0 && k > 0 && gq < q {
        // A whole number of guest quanta: a slow rate reached it at the end of the previous
        // quantum's run, not at the start of this quantum's.
        saturating_mul(k - 1, q).saturating_add(gq)
    } else if rem <= q {
        saturating_mul(k, q).saturating_add(rem)
    } else {
        saturating_mul(k.saturating_add(1), q)
    }
}

/// Where a new schedule starts in guest time: what the old one reached (`now`), or the counter's
/// value when the vCPUs were held (`floor`) if that is later.
pub fn reanchor(now: u64, floor: u64) -> u64 {
    if floor > now { floor } else { now }
}

/// The counter offset that makes the guest read `now` at host time `host` (the counter reads
/// `host - offset`, wrapping).
pub fn release_offset(host: u64, now: u64) -> u64 {
    host.wrapping_sub(now)
}

#[cfg(test)]
mod tests;
