//! The x86 board's timers in numbers: how many ticks have passed, what a counter reads, whether a
//! comparator was passed and when to look next, for the HPET, the 8254 PIT and the ACPI PM timer. No
//! I/O, no clock and no dependencies.
//!
//! The guest sets every count, comparator and period to anything, at any time of a machine that may
//! run for years. `emu-vmm`'s `x86::hpet`, `x86::pit` and `x86::pm` hold the registers and compute
//! with what is here. Charon and Aeneas translate this crate to Lean, and `verify/` proves, for every
//! value:
//!
//! - no function panics, divides by zero or overflows;
//! - ticks never go backwards as time goes on ([`ns_to_ticks`]), and [`ticks_to_ns`] is the first
//!   moment that many have passed;
//! - a deadline is after now ([`hpet_deadline`], [`pit_deadline`]), so a timer thread that sleeps to
//!   it can't spin, and one of a period shorter than [`MIN_PERIOD_NS`] is at least that far off;
//! - a counter stays inside its width.
//!
//! Keep it inside the Rust that Aeneas translates (docs/verification.md "Writing a verified
//! crate"). `scripts/verify.sh` fails when a change here leaves the Lean model stale.
#![no_std]
// Aeneas has no model of `div_ceil` or `is_multiple_of`.
#![allow(clippy::manual_div_ceil, clippy::manual_is_multiple_of)]

/// Nanoseconds in a second.
pub const NS: u64 = 1_000_000_000;
/// The least time between two polls for a periodic timer. A guest can ask for a period of one tick,
/// 10 ns; one this short fires once for the periods that passed meanwhile. Linux asks the HPET and
/// the PIT for 1 ms at least.
pub const MIN_PERIOD_NS: u64 = 100_000;
/// The HPET's tick, 100 MHz.
pub const HPET_TICK_NS: u64 = 10;
/// The PM timer's width: 24 bits.
pub const PM_TIMER_COUNTS: u64 = 1 << 24;
/// What a PIT count of 0 means.
pub const PIT_FULL: u64 = 0x1_0000;

/// `a + b`, or the last value there is.
pub const fn add(a: u64, b: u64) -> u64 {
    if b > u64::MAX - a { u64::MAX } else { a + b }
}

/// How many whole ticks of a `hz` counter fit in `ns`.
pub const fn ns_to_ticks(ns: u64, hz: u64) -> u64 {
    let ticks = ns as u128 * hz as u128 / NS as u128;
    if ticks > u64::MAX as u128 { u64::MAX } else { ticks as u64 }
}

/// The first nanosecond at which `ticks` of a `hz` counter have passed. A counter at 0 Hz never
/// gets there.
pub const fn ticks_to_ns(ticks: u64, hz: u64) -> u64 {
    if hz == 0 {
        return u64::MAX;
    }
    let all = ticks as u128 * NS as u128;
    let whole = all / hz as u128;
    let ns = if all % hz as u128 == 0 { whole } else { whole + 1 };
    if ns > u64::MAX as u128 { u64::MAX } else { ns as u64 }
}

/// The PM timer after `ns`, at `hz`: 24 bits.
pub const fn pm_timer(ns: u64, hz: u64) -> u32 {
    (ns_to_ticks(ns, hz) % PM_TIMER_COUNTS) as u32
}

/// `v` in the width a comparator counts at: 32 bits for a `narrow` one, else 64.
pub const fn hpet_width(v: u64, narrow: bool) -> u64 {
    if narrow { v % 0x1_0000_0000 } else { v }
}

/// The HPET's main counter, `ns` after it read `start`.
pub const fn hpet_counter(start: u64, ns: u64) -> u64 {
    start.wrapping_add(ns / HPET_TICK_NS)
}

/// Whether the counter reached `cmp` on its way from `from`, not counting it, to `count`.
pub const fn hpet_passed(cmp: u64, from: u64, count: u64, narrow: bool) -> bool {
    let to_cmp = hpet_width(cmp.wrapping_sub(from), narrow);
    let to_count = hpet_width(count.wrapping_sub(from), narrow);
    to_cmp != 0 && to_cmp <= to_count
}

/// The comparator of a periodic timer that `count` passed: the first of its periods after `count`,
/// so any it missed fire as one. `cmp` itself without a period.
pub const fn hpet_next(cmp: u64, period: u64, count: u64, narrow: bool) -> u64 {
    let period = hpet_width(period, narrow);
    if period == 0 {
        return cmp;
    }
    let late = hpet_width(count.wrapping_sub(cmp), narrow);
    // From the count to the first multiple of the period past it.
    let ahead = period - late % period;
    hpet_width(count.wrapping_add(ahead), narrow)
}

/// Nanoseconds from `ns` after the counter started until it reaches `cmp` from `count`: a whole
/// trip around when it is there now.
const fn hpet_wait(cmp: u64, count: u64, ns: u64, narrow: bool) -> u64 {
    let ticks = hpet_width(cmp.wrapping_sub(count), narrow);
    let into_tick = ns % HPET_TICK_NS;
    if ticks == 0 {
        // 2^32 ticks, or 2^64, which is past the last nanosecond.
        return if narrow { 0x1_0000_0000 * HPET_TICK_NS - into_tick } else { u64::MAX };
    }
    if ticks > u64::MAX / HPET_TICK_NS { u64::MAX } else { ticks * HPET_TICK_NS - into_tick }
}

/// When the HPET's counter, reading `count` at time `now`, `ns` after it started, next reaches
/// `cmp`. A `period` of 0 is a one-shot timer's.
pub const fn hpet_deadline(now: u64, ns: u64, cmp: u64, count: u64, period: u64, narrow: bool) -> u64 {
    let wait = hpet_wait(cmp, count, ns, narrow);
    let short = period != 0 && period < MIN_PERIOD_NS / HPET_TICK_NS && wait < MIN_PERIOD_NS;
    add(now, if short { MIN_PERIOD_NS } else { wait })
}

/// How a PIT channel counts.
#[derive(Clone, Copy)]
pub enum Pit {
    /// Mode 0: down past zero, its output high from there.
    Once,
    /// Mode 2: down to 1 and again, its output low for that last tick.
    Rate,
    /// Mode 3: by twos, its output high for the first half.
    Square,
}

/// A written count as it counts: 1 to 65536.
pub const fn pit_reload(count: u16) -> u64 {
    if count == 0 { PIT_FULL } else { count as u64 }
}

/// `reload`, or 1 for a 0 no [`pit_reload`] makes.
const fn at_least_one(reload: u64) -> u64 {
    if reload == 0 { 1 } else { reload }
}

/// Ticks to the end of a square wave's first half.
const fn first_half(reload: u64) -> u64 {
    reload / 2 + reload % 2
}

/// What a channel loaded with `reload` reads after `ticks`.
pub const fn pit_count(mode: Pit, reload: u64, ticks: u64) -> u16 {
    let r = at_least_one(reload);
    let v = match mode {
        Pit::Once => (r % PIT_FULL + PIT_FULL - ticks % PIT_FULL) % PIT_FULL,
        Pit::Rate => (r - ticks % r) % PIT_FULL,
        Pit::Square => {
            let half = first_half(r);
            let at = ticks % r;
            let step = if at < half { at } else { at - half };
            // Even counts only: twice what is left of the half, rounded down.
            (r / 2 - if step > r / 2 { r / 2 } else { step }) % 0x8000 * 2
        }
    };
    v as u16
}

/// The channel's output after `ticks`, its gate high.
pub const fn pit_out(mode: Pit, reload: u64, ticks: u64) -> bool {
    let r = at_least_one(reload);
    match mode {
        Pit::Once => ticks >= r,
        Pit::Rate => r == 1 || r - ticks % r != 1,
        Pit::Square => ticks % r < first_half(r),
    }
}

/// How often the channel's output rose in `ticks`: once at most for mode 0, else every `reload`.
pub const fn pit_periods(mode: Pit, reload: u64, ticks: u64) -> u64 {
    let r = at_least_one(reload);
    match mode {
        Pit::Once => {
            if ticks >= r {
                1
            } else {
                0
            }
        }
        Pit::Rate | Pit::Square => ticks / r,
    }
}

/// When a channel that has counted `base` ticks at time `since`, and on from there at `hz`, ends the
/// period after `fired` of them. `None` when it doesn't: mode 0 ends once.
pub const fn pit_deadline(mode: Pit, reload: u64, fired: u64, base: u64, since: u64, now: u64, hz: u64) -> Option<u64> {
    let r = at_least_one(reload);
    let (target, short) = match mode {
        Pit::Once => {
            if fired > 0 {
                return None;
            }
            (r, false)
        }
        Pit::Rate | Pit::Square => {
            let next = add(fired, 1);
            let end = if next > u64::MAX / r { u64::MAX } else { next * r };
            (end, ticks_to_ns(r, hz) < MIN_PERIOD_NS)
        }
    };
    let at = add(since, ticks_to_ns(target.saturating_sub(base), hz));
    let least = if short { add(now, MIN_PERIOD_NS) } else { now };
    Some(if at < least { least } else { at })
}

#[cfg(test)]
mod tests;
