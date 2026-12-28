//! The guest's TSC, and the local APIC timer's time ([`Source`]). A thread rings a vCPU in the guest when its timer is due
//! ([`Alarm`]).
//!
//! There is one counter for the machine: the host's TSC, or what the board's [`Clock`] says. A vCPU's TSC is that plus
//! its own offset (`CpuState::msr.tsc_offset`), and the crystal's ticks are that divided by the ratio CPUID leaf 15H
//! gives, so a guest that works out the timer's rate from its TSC finds no error.

use std::sync::atomic::Ordering::SeqCst;
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use emu_lapic::{Time, Wake};
use emu_x86cpu::{CRYSTAL_HZ, CpuModel};
use emu_x86run::Counter;

use crate::Clock;

/// No timer is set.
pub(crate) const NEVER: u64 = u64::MAX;
/// How long the board's own clock is trusted to go at its rate: it may be stopped, and go on, at any time.
const RECHECK: Duration = Duration::from_millis(1);
/// How long the host's counter is: its rate was measured, and it may go on while the host sleeps and an `Instant` doesn't.
const LONGEST: Duration = Duration::from_secs(1);

/// The machine's counter.
pub(crate) struct Source {
    clock: Arc<dyn Clock>,
    counter: Counter,
    hz: u64,
    /// Counts for each `per` ticks of the crystal.
    counts: u64,
    per: u64,
}

impl Source {
    pub fn new(clock: Arc<dyn Clock>, model: &CpuModel) -> Source {
        let counter = Counter::new();
        // Leaf 15H: the TSC is EBX / EAX times the crystal, whose rate is in ECX.
        let [per, counts, crystal, _] = model.cpuid(0x15, 0, 0, 1).map(u64::from);
        if per == 0 || counts == 0 || crystal == 0 {
            return Source { clock, counter, hz: counter.hz(), counts: counter.hz(), per: CRYSTAL_HZ.into() };
        }
        Source { clock, counter, hz: crystal * counts / per, counts, per }
    }

    /// How far the counter's rate is from the one CPUID gives, in millionths. 0 for a board's clock, which has no other.
    pub fn error(&self) -> u64 {
        if self.clock.now().is_some() {
            0
        } else {
            (u128::from(self.counter.hz().abs_diff(self.hz)) * 1_000_000 / u128::from(self.hz)) as u64
        }
    }

    /// Whether [`Source::now`] is what `rdtsc` answers on the host, now and later: [`Clock::now`] promises that it is always so or never.
    pub fn is_hosts(&self) -> bool {
        self.counter.is_hosts() && self.clock.now().is_none()
    }

    /// The counter. See [`Clock::now`] for when it goes back.
    pub fn now(&self) -> u64 {
        self.clock.now().unwrap_or_else(|| self.counter.now())
    }

    /// The local APIC's two clocks when the counter is at `raw`, for a vCPU with this TSC offset.
    pub fn at(&self, raw: u64, offset: u64) -> Time {
        Time { ticks: (u128::from(raw) * u128::from(self.per) / u128::from(self.counts)) as u64, tsc: raw.wrapping_add(offset) }
    }

    /// The first value of the counter at which a timer has expired. `raw` is its value now.
    pub fn when(&self, wake: Option<Wake>, raw: u64, offset: u64) -> u64 {
        match wake {
            None => NEVER,
            Some(Wake::Tsc(tsc)) => raw.saturating_add(tsc.saturating_sub(raw.wrapping_add(offset))),
            Some(Wake::Ticks(ticks)) => {
                let first = (u128::from(ticks) * u128::from(self.counts)).div_ceil(self.per.into());
                u64::try_from(first).unwrap_or(NEVER).max(raw)
            }
        }
    }

    /// How long to wait before looking again whether the counter is at `when`; `None` for [`NEVER`].
    pub fn until(&self, when: u64) -> Option<Duration> {
        if when == NEVER {
            return None;
        }
        let own = self.clock.now();
        let left = when.saturating_sub(own.unwrap_or_else(|| self.counter.now()));
        let ns = (u128::from(left) * 1_000_000_000).div_ceil(self.hz.into());
        let left = Duration::from_nanos(u64::try_from(ns).unwrap_or(u64::MAX));
        Some(left.min(if own.is_some() { RECHECK } else { LONGEST }))
    }

    /// The same as a moment, for a wait.
    pub fn moment(&self, when: u64) -> Option<Instant> {
        self.until(when).and_then(|left| Instant::now().checked_add(left))
    }
}

/// The deadlines of the vCPUs that are in the guest. Translated code looks at its request word only, so somebody has to set a
/// bit there when the timer is due: one thread for all vCPUs, which sleeps until the first deadline.
///
/// A vCPU stores its deadline and then reads when the thread will wake; the thread stores that and then reads the
/// deadlines again. All of them are sequentially consistent, so one of the two sees the other's.
pub(crate) struct Alarm {
    /// By vCPU, as the machine's counter.
    deadlines: Box<[AtomicU64]>,
    planned: AtomicU64,
    stopping: AtomicBool,
    lock: Mutex<()>,
    changed: Condvar,
}

impl Alarm {
    pub fn new(cpus: usize) -> Alarm {
        Alarm {
            deadlines: (0..cpus).map(|_| AtomicU64::new(NEVER)).collect(),
            planned: AtomicU64::new(NEVER),
            stopping: AtomicBool::new(false),
            lock: Mutex::new(()),
            changed: Condvar::new(),
        }
    }

    /// Rings `cpu` once when the counter is at `when`, and not at the time set before.
    pub fn set(&self, cpu: usize, when: u64) {
        self.deadlines[cpu].store(when, SeqCst);
        if when < self.planned.load(SeqCst) {
            self.wake();
        }
    }

    pub fn stop(&self) {
        self.stopping.store(true, SeqCst);
        self.wake();
    }

    fn wake(&self) {
        // The thread plans and goes to sleep with the lock held, so it hears this.
        drop(self.lock());
        self.changed.notify_all();
    }

    fn lock(&self) -> MutexGuard<'_, ()> {
        self.lock.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The thread: returns after [`Alarm::stop`].
    pub fn run(&self, source: &Source, ring: &dyn Fn(usize)) {
        let mut lock = self.lock();
        while !self.stopping.load(SeqCst) {
            let first = self.deadlines.iter().map(|d| d.load(SeqCst)).min().unwrap_or(NEVER);
            self.planned.store(first, SeqCst);
            if self.deadlines.iter().any(|d| d.load(SeqCst) < first) {
                continue;
            }
            match source.until(first) {
                None => lock = self.changed.wait(lock).unwrap_or_else(PoisonError::into_inner),
                Some(left) if left.is_zero() => self.ring(source.now(), ring),
                Some(left) => lock = self.changed.wait_timeout(lock, left).unwrap_or_else(PoisonError::into_inner).0,
            }
        }
    }

    fn ring(&self, now: u64, ring: &dyn Fn(usize)) {
        for (cpu, deadline) in self.deadlines.iter().enumerate() {
            let when = deadline.load(SeqCst);
            // Unless the vCPU has set another meanwhile.
            if when <= now && when != NEVER && deadline.compare_exchange(when, NEVER, SeqCst, SeqCst).is_ok() {
                ring(cpu);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use super::*;

    struct Hosts;

    impl Clock for Hosts {
        fn now(&self) -> Option<u64> {
            None
        }
    }

    struct Hand(AtomicU64);

    impl Clock for Hand {
        fn now(&self) -> Option<u64> {
            Some(self.0.load(SeqCst))
        }
    }

    fn source(hz: u64) -> Source {
        Source::new(Arc::new(Hosts), &CpuModel::android(40, Some(hz)))
    }

    /// A sleep of the whole test process's shows as a late ring, never as an early one, so only early ones fail.
    #[test]
    fn a_timer_rings_once_and_not_before_its_time() {
        let hz = Counter::new().hz();
        let (source, alarm, rung) = (source(hz), Alarm::new(2), AtomicUsize::new(0));
        let due = [AtomicU64::new(0), AtomicU64::new(0)];
        std::thread::scope(|scope| {
            scope.spawn(|| {
                alarm.run(&source, &|cpu| {
                    assert!(source.now() >= due[cpu].load(SeqCst), "early");
                    rung.fetch_add(1, SeqCst);
                });
            });
            for i in 0..300usize {
                let cpu = i % 2;
                // The other's timer is far away, or not set: each time this one is the first.
                alarm.set(1 - cpu, if i % 3 == 0 { NEVER } else { source.now() + hz * 1000 });
                let when = source.now() + hz / 100_000 * (i as u64 % 7);
                due[cpu].store(when, SeqCst);
                alarm.set(cpu, when);
                while rung.load(SeqCst) == i {
                    std::thread::yield_now();
                }
                assert_eq!(rung.load(SeqCst), i + 1);
            }
            alarm.set(0, source.now() + hz / 1000);
            alarm.set(0, NEVER);
            std::thread::sleep(Duration::from_millis(5));
            assert_eq!(rung.load(SeqCst), 300, "taken back");
            alarm.stop();
        });
    }

    #[test]
    fn ticks_and_tsc_keep_the_ratio_cpuid_gives() {
        for hz in [1_000_000_000, 2_399_998_123, 3_792_874_000] {
            let s = source(hz);
            let [per, counts, crystal, _] = CpuModel::android(40, Some(hz)).cpuid(0x15, 0, 0, 1).map(u64::from);
            assert_eq!(crystal, u64::from(CRYSTAL_HZ));
            for raw in [0, 1, counts, 12_345_678_901_234, u64::MAX] {
                let t = s.at(raw, 5);
                assert_eq!(t.tsc, raw.wrapping_add(5));
                assert_eq!(u128::from(t.ticks), u128::from(raw) * u128::from(per) / u128::from(counts));
            }
        }
    }

    #[test]
    fn a_deadline_is_the_first_count_at_which_it_has_passed() {
        let s = source(2_399_998_123);
        let (raw, offset) = (1_000_000_007, 0u64.wrapping_sub(900_000_000));
        for ticks in [400_000u64, 416_667, 416_668, 999_999, 1 << 40] {
            let when = s.when(Some(Wake::Ticks(ticks)), raw, offset);
            assert!(s.at(when, offset).ticks >= ticks, "{ticks}");
            assert!(when == raw || s.at(when - 1, offset).ticks < ticks, "{ticks}");
        }
        for tsc in [1, 100_000_007, 100_000_008, 5_000_000_000] {
            let when = s.when(Some(Wake::Tsc(tsc)), raw, offset);
            assert!(s.at(when, offset).tsc >= tsc, "{tsc}");
            assert!(when == raw || s.at(when - 1, offset).tsc < tsc, "{tsc}");
        }
        assert_eq!(s.when(None, raw, offset), NEVER);
        assert_eq!(s.when(Some(Wake::Tsc(u64::MAX)), raw, 0), NEVER, "past the end of the counter");
        assert_eq!(s.when(Some(Wake::Ticks(u64::MAX)), raw, 0), NEVER);
    }

    #[test]
    fn a_boards_clock_is_looked_at_again() {
        let hand = Arc::new(Hand(AtomicU64::new(1000)));
        let s = Source::new(hand.clone(), &CpuModel::android(40, Some(1_000_000_000)));
        assert_eq!((s.now(), s.error()), (1000, 0));
        assert_eq!(s.until(1500), Some(Duration::from_nanos(500)));
        assert_eq!(s.until(u64::MAX - 1), Some(RECHECK));
        assert_eq!(s.until(NEVER), None);
        hand.0.store(2000, SeqCst);
        assert_eq!(s.until(1500), Some(Duration::ZERO));
    }

    #[test]
    fn a_long_wait_is_looked_at_again() {
        let s = source(1_000_000_000);
        assert_eq!(s.until(u64::MAX - 1), Some(LONGEST));
        // However long the host takes in between, no more than what was left is still left.
        let half = Duration::from_millis(500);
        assert!(s.until(s.now() + 500_000_000).is_some_and(|left| left <= half));
        let moment = s.moment(s.now() + 500_000_000).expect("a moment");
        assert!(moment <= Instant::now() + half);
        assert_eq!(s.until(NEVER), None);
    }

    #[test]
    fn a_rate_that_is_not_the_counters_is_seen() {
        let hz = Counter::new().hz();
        assert!(source(hz).error() < 100, "leaf 15H rounds");
        assert!(source(hz * 2).error() > 400_000);
        let none = Source::new(Arc::new(Hosts), &CpuModel::android(40, None));
        assert_eq!(none.error(), 0);
        assert_eq!(none.at(hz * 3, 0).ticks, 3 * u64::from(CRYSTAL_HZ));
    }
}
