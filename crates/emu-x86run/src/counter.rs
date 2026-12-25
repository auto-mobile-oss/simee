//! The counter behind the guest's TSC: the host's own where it counts at one rate for ever, and a clock elsewhere.

use std::cell::Cell;
use std::sync::OnceLock;
use std::time::Instant;

use crate::apart::Apart;

/// A counter that never stops or changes its rate, the same on every thread.
///
/// Copies agree with each other, as every one in a process counts from the same start.
#[derive(Clone, Copy, Debug)]
pub struct Counter {
    /// `rdtsc` is it.
    hosts: bool,
    hz: u64,
    start: Instant,
    /// What to add to it, by the number of the CPU it was read on: [`crate::apart`]. `None` where the CPUs agree.
    apart: Option<&'static Table>,
}

/// For every number that [`CPU_NUMBER`] leaves. A CPU that wasn't there when they were compared has 0.
type Table = [u32; CPU_NUMBER as usize + 1];

/// The part of what RDTSCP gives in ECX that is the CPU's number. That is the kernel's to say (SDM volume 2B, "RDTSCP"), so it is looked at
/// on each CPU before it is relied on.
const CPU_NUMBER: u32 = emu_x86gen::area::CPU_NUMBER;

thread_local! {
    static STAND_IN: Cell<Option<Counter>> = const { Cell::new(None) };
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
        STAND_IN.get().unwrap_or_else(|| *ONE.get_or_init(|| Counter::measured(&|_| 0, true)))
    }

    /// For tests: a counter as on a host where each CPU's is ahead by `shift`, which is less than a million, for this thread's
    /// [`Counter::new`] from now on. It is put right as it would be there if `corrects`. False where this host's CPUs can't be compared.
    #[doc(hidden)]
    pub fn stand_in(shift: fn(usize) -> u32, corrects: bool) -> bool {
        let counter = Counter::measured(&shift, corrects);
        STAND_IN.set(Some(counter));
        counter.hosts
    }

    fn measured(shift: &(dyn Fn(usize) -> u32 + Sync), corrects: bool) -> Counter {
        let start = Instant::now();
        let clock = Counter { hosts: false, hz: 1_000_000_000, start, apart: None };
        if !tsc::is_steady() {
            return clock;
        }
        let (hz, cpus, apart) = tsc::measure(shift);
        let add = match apart {
            _ if hz == 0 => return clock,
            Apart::Unusable if corrects => return clock,
            Apart::By(add) if corrects => add,
            _ => vec![0; cpus.len()],
        };
        let mut table: Table = [0; CPU_NUMBER as usize + 1];
        for (&cpu, add) in cpus.iter().zip(add) {
            table[cpu] = add + shift(cpu);
        }
        if table.iter().all(|add| *add == 0) {
            return Counter { hosts: true, hz, start, apart: None };
        }
        // The CPU that it was read on has to be known at once.
        if !tsc::knows_its_cpu(&cpus) {
            return clock;
        }
        Counter { hosts: true, hz, start, apart: Some(Box::leak(Box::new(table))) }
    }

    /// Its value now, read after every load before it.
    pub fn now(&self) -> u64 {
        match self.apart {
            _ if !self.hosts => self.start.elapsed().as_nanos() as u64,
            None => tsc::read(),
            Some(table) => {
                let (counter, cpu) = tsc::read_with_cpu();
                counter.wrapping_add(table[(cpu & CPU_NUMBER) as usize].into())
            }
        }
    }

    /// Where translated code finds what to add to `rdtsc`, for [`emu_x86gen::area::APART`]: 32 bits for each CPU's number. `None` where that is
    /// nothing on any.
    pub fn apart(&self) -> Option<u64> {
        self.apart.map(|table| table.as_ptr() as u64)
    }

    /// How often it counts a second.
    pub fn hz(&self) -> u64 {
        self.hz
    }

    /// Whether it is what `rdtsc` answers, but for [`Counter::apart`], so that translated code may ask the CPU itself.
    pub fn is_hosts(&self) -> bool {
        self.hosts
    }
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub(crate) mod tsc {
    use std::arch::x86_64::{__cpuid, __rdtscp};
    use std::time::Duration;

    use crate::apart::{self, Apart};

    pub fn read() -> u64 {
        // First every load before it: RDTSCP waits for those, and the guest's is this (SDM volume 2B, "RDTSCP").
        // SAFETY: LFENCE is SSE2's, which every x86-64 CPU has.
        unsafe { std::arch::x86_64::_mm_lfence() };
        // SAFETY: every x86-64 CPU has RDTSC, and Linux lets programs run it unless one asked for otherwise
        // (prctl(2), PR_SET_TSC).
        unsafe { std::arch::x86_64::_rdtsc() }
    }

    /// The counter and what the kernel put in the CPU's `IA32_TSC_AUX`, both of one CPU: RDTSCP reads them at once.
    pub fn read_with_cpu() -> (u64, u32) {
        let mut aux = 0;
        // SAFETY: `knows_its_cpu` found that the CPUs have RDTSCP, and `aux` is a live word.
        let counter = unsafe { __rdtscp(&mut aux) };
        (counter, aux)
    }

    /// Whether RDTSCP says which of `cpus` it runs on, on each.
    pub fn knows_its_cpu(cpus: &[usize]) -> bool {
        // CPUID.80000001H:EDX bit 27 (SDM volume 2A, table 3-17).
        let has = __cpuid(0x8000_0000).eax >= 0x8000_0001 && __cpuid(0x8000_0001).edx & 1 << 27 != 0;
        let says = || cpus.iter().all(|&cpu| apart::pin(cpu) && (read_with_cpu().1 & super::CPU_NUMBER) as usize == cpu);
        has && std::thread::scope(|scope| scope.spawn(says).join().unwrap_or(false))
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

    /// Its rate, and how far apart the host's CPUs are, which is found out in the time that the rate takes.
    pub fn measure(shift: &(dyn Fn(usize) -> u32 + Sync)) -> (u64, Vec<usize>, Apart) {
        let (from, begin) = both();
        let cpus = apart::cpus();
        let apart = apart::corrections(cpus.len(), &apart::measure(&cpus, &|cpu| shift(cpu).into()));
        std::thread::sleep(Duration::from_millis(20).saturating_sub(Duration::from_nanos(clock().saturating_sub(begin))));
        let (to, end) = both();
        let ns = end.saturating_sub(begin).max(1);
        ((u128::from(to.wrapping_sub(from)) * 1_000_000_000 / u128::from(ns)) as u64, cpus, apart)
    }
}

#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
mod tsc {
    use crate::apart::{self, Apart};

    pub fn read() -> u64 {
        0
    }

    pub fn read_with_cpu() -> (u64, u32) {
        (0, 0)
    }

    pub fn knows_its_cpu(_: &[usize]) -> bool {
        false
    }

    pub fn is_steady() -> bool {
        false
    }

    pub fn measure(_: &(dyn Fn(usize) -> u32 + Sync)) -> (u64, Vec<usize>, Apart) {
        (0, Vec::new(), apart::corrections(0, &[]))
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
