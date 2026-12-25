//! The counter behind the guest's TSC: the host's own where it counts at one rate for ever, and a clock elsewhere.

use std::sync::OnceLock;
use std::time::Instant;

/// A counter that never stops or changes its rate, the same on every thread.
///
/// Copies agree with each other, as every one in a process counts from the same start.
#[derive(Clone, Copy, Debug)]
pub struct Counter {
    /// `rdtsc` is it.
    hosts: bool,
    hz: u64,
    start: Instant,
}

impl Default for Counter {
    fn default() -> Counter {
        Counter::new()
    }
}

impl Counter {
    /// Measures the host's counter the first time, for about 20 ms.
    pub fn new() -> Counter {
        static ONE: OnceLock<Counter> = OnceLock::new();
        *ONE.get_or_init(|| {
            let start = Instant::now();
            let steady = tsc::is_steady().then(tsc::measure).filter(|hz| *hz > 0);
            Counter { hosts: steady.is_some(), hz: steady.unwrap_or(1_000_000_000), start }
        })
    }

    /// Its value now.
    pub fn now(&self) -> u64 {
        if self.hosts { tsc::read() } else { self.start.elapsed().as_nanos() as u64 }
    }

    /// How often it counts a second.
    pub fn hz(&self) -> u64 {
        self.hz
    }

    /// Whether it is what `rdtsc` answers, so that translated code may ask the CPU itself.
    pub fn is_hosts(&self) -> bool {
        self.hosts
    }
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod tsc {
    use std::time::Duration;

    pub fn read() -> u64 {
        // First every load before it: RDTSCP waits for those, and the guest's is this (SDM volume 2B, "RDTSCP").
        // SAFETY: LFENCE is SSE2's, which every x86-64 CPU has.
        unsafe { std::arch::x86_64::_mm_lfence() };
        // SAFETY: every x86-64 CPU has RDTSC, and Linux lets programs run it unless one asked for otherwise
        // (prctl(2), PR_SET_TSC).
        unsafe { std::arch::x86_64::_rdtsc() }
    }

    /// Whether the kernel found that it counts at one rate, in every state the CPU sleeps in too. CPUID has a bit for both
    /// (SDM volume 3B, "Invariant TSC") that hypervisors often keep from their guests.
    pub fn is_steady() -> bool {
        let info = std::fs::read_to_string("/proc/cpuinfo").unwrap_or_default();
        let flags = info.lines().find(|l| l.starts_with("flags")).unwrap_or_default();
        ["constant_tsc", "nonstop_tsc"].iter().all(|f| flags.split_whitespace().any(|w| w == *f))
    }

    /// Nanoseconds at the rate the kernel gives its own counter. Not `Instant`: while the host's time daemon makes up for an error,
    /// that one goes faster or slower, and a rate measured then would be the guest's until it ends
    /// (clock_getres(2), `CLOCK_MONOTONIC_RAW`).
    fn clock() -> u64 {
        let mut now = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        // SAFETY: `now` is a live `timespec` that the call may write, and Linux has had this clock since 2.6.28, so it can't fail.
        unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC_RAW, &mut now) };
        now.tv_sec as u64 * 1_000_000_000 + now.tv_nsec as u64
    }

    /// The counter and the clock, read as close together as a few tries get.
    fn both() -> (u64, u64) {
        let one = || {
            let before = read();
            let clock = clock();
            let width = read().wrapping_sub(before);
            (width, before.wrapping_add(width / 2), clock)
        };
        let (_, counter, clock) = (0..20).map(|_| one()).min_by_key(|(width, ..)| *width).unwrap_or_else(one);
        (counter, clock)
    }

    pub fn measure() -> u64 {
        let (from, begin) = both();
        std::thread::sleep(Duration::from_millis(20));
        let (to, end) = both();
        let ns = end.saturating_sub(begin).max(1);
        (u128::from(to.wrapping_sub(from)) * 1_000_000_000 / u128::from(ns)) as u64
    }
}

#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
mod tsc {
    pub fn read() -> u64 {
        0
    }

    pub fn is_steady() -> bool {
        false
    }

    pub fn measure() -> u64 {
        0
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    #[test]
    fn it_counts_as_often_as_it_says() {
        let c = Counter::new();
        // A scheduler can keep the thread away between the two reads, so one good round of a few is enough.
        let good = (0..20).any(|_| {
            let (from, begin) = (c.now(), Instant::now());
            std::thread::sleep(Duration::from_millis(20));
            let (to, took) = (Counter::new().now(), begin.elapsed());
            let counted = (to - from) as f64 / c.hz() as f64;
            (counted / took.as_secs_f64() - 1.0).abs() < 0.002
        });
        assert!(good, "{c:?}");
    }
}
