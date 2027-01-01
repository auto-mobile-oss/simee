//! Which of native and translated user code an address space gets next (#6502). Data only, so it
//! builds and is tested on every host.
//!
//! Native code is far faster for code that computes, and a trap out of it (a system call, a first
//! touch of a page) costs a stop and a resume of the stub thread, which the translated code does
//! not pay: its guest system call is a function call. A thread that keeps trapping soon after it
//! resumes spends more on traps than native code saves, so it goes to the translator for a burst of
//! instructions, each burst longer while it keeps trapping at once after the return, and a stint that
//! lasts returns it to native code for good.
use std::time::Duration;

/// The first burst, in instructions: some system calls' worth of the guest's kernel.
const FIRST: u64 = 2_048;
/// The longest, so that a thread that turns to computing is native again within about a
/// millisecond of translated code or less.
const LONGEST: u64 = 32_768;
/// Short stints in a row before a burst: one trap at once after a resume is common.
const SHORT_RUN: u32 = 2;

/// How one native stint of an address space ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Stint {
    /// A system call or a fault: the thread trapped, of its own accord.
    Trap,
    /// An interrupt or the board: nothing about how the thread behaves.
    Other,
}

/// The upper bounds, in microseconds, of the lengths a stint is counted under for measuring: the last
/// counts every longer one.
pub(super) const BOUNDS: [u64; 5] = [10, 30, 100, 300, 1000];

/// Which of [`BOUNDS`]' lengths `took` falls under, the last being longer than all.
pub(super) fn bucket(took: Duration) -> usize {
    let micros = took.as_micros();
    BOUNDS.iter().position(|&b| micros < u128::from(b)).unwrap_or(BOUNDS.len())
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Hybrid {
    /// A stint shorter than this is the thread trapping at once. Zero: always native.
    short: Duration,
    run: u32,
    burst: u64,
}

impl Hybrid {
    pub(super) fn new(short: Duration) -> Hybrid {
        Hybrid { short, run: 0, burst: FIRST }
    }

    /// A stint of `took` ended as `how`: how many instructions the translator runs before the
    /// next one goes native, 0 for none.
    pub(super) fn ended(&mut self, took: Duration, how: Stint) -> u64 {
        if self.short.is_zero() || how == Stint::Other {
            return 0;
        }
        if took >= self.short {
            self.run = 0;
            self.burst = FIRST;
            return 0;
        }
        self.run += 1;
        if self.run < SHORT_RUN {
            return 0;
        }
        let burst = self.burst;
        self.burst = (burst * 2).min(LONGEST);
        burst
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHORT: Duration = Duration::from_micros(150);
    const QUICK: Duration = Duration::from_micros(40);
    const LONG: Duration = Duration::from_micros(900);

    #[test]
    fn a_thread_that_computes_stays_native() {
        let mut h = Hybrid::new(SHORT);
        for _ in 0..100 {
            assert_eq!(h.ended(LONG, Stint::Trap), 0);
        }
    }

    #[test]
    fn a_thread_that_traps_at_once_goes_to_the_translator_in_growing_bursts() {
        let mut h = Hybrid::new(SHORT);
        assert_eq!(h.ended(QUICK, Stint::Trap), 0, "one quick trap is common");
        let bursts: Vec<u64> = (0..12).map(|_| h.ended(QUICK, Stint::Trap)).collect();
        assert_eq!(bursts[0], FIRST);
        assert_eq!(bursts[1], 2 * FIRST);
        assert!(bursts.windows(2).all(|w| w[1] >= w[0]));
        assert_eq!(*bursts.last().unwrap(), LONGEST);
    }

    #[test]
    fn a_long_stint_returns_a_thread_to_native_code_and_the_first_burst() {
        let mut h = Hybrid::new(SHORT);
        for _ in 0..6 {
            h.ended(QUICK, Stint::Trap);
        }
        assert_eq!(h.ended(LONG, Stint::Trap), 0);
        assert_eq!(h.ended(QUICK, Stint::Trap), 0);
        assert_eq!(h.ended(QUICK, Stint::Trap), FIRST);
    }

    #[test]
    fn interrupts_say_nothing() {
        let mut h = Hybrid::new(SHORT);
        h.ended(QUICK, Stint::Trap);
        assert_eq!(h.ended(QUICK, Stint::Other), 0);
        assert_eq!(h.ended(QUICK, Stint::Trap), FIRST, "the interrupt neither broke the run nor made one");
    }

    #[test]
    fn stints_are_counted_by_length() {
        let us = Duration::from_micros;
        assert_eq!([0, 9, 10, 29, 99, 299, 999, 1000, 90_000].map(|n| bucket(us(n))), [0, 0, 1, 1, 2, 3, 4, 5, 5]);
    }

    #[test]
    fn zero_is_always_native() {
        let mut h = Hybrid::new(Duration::ZERO);
        for _ in 0..10 {
            assert_eq!(h.ended(Duration::ZERO, Stint::Trap), 0);
        }
    }
}
