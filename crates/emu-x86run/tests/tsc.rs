//! Whether the host's CPUs count alike: a guest's TSC is theirs, and Linux gives up a TSC that it once sees go backwards from one CPU to
//! another.
#![cfg(all(target_os = "linux", target_arch = "x86_64"))]

use std::arch::asm;
use std::hint::spin_loop;
use std::sync::Barrier;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

/// Ways to read the counter.
#[derive(Clone, Copy, Debug)]
enum Read {
    /// It may be read before the instructions in front of it are done (SDM volume 2B, "RDTSC").
    Bare,
    /// After every load in front of it: what a guest's `rdtscp` is turned into.
    Fenced,
    /// The same by the CPU itself.
    Rdtscp,
}

impl Read {
    #[inline(always)]
    fn now(self) -> u64 {
        let (low, high): (u32, u32);
        // Each may touch memory as far as the compiler knows, so it stays where it is among the loads and stores.
        match self {
            // SAFETY: every x86-64 CPU has RDTSC, and Linux lets programs run it.
            Read::Bare => unsafe { asm!("rdtsc", out("eax") low, out("edx") high, options(nostack, preserves_flags)) },
            // SAFETY: as above, and LFENCE is SSE2's.
            Read::Fenced => unsafe { asm!("lfence", "rdtsc", out("eax") low, out("edx") high, options(nostack, preserves_flags)) },
            // SAFETY: every CPU these tests run on has RDTSCP.
            Read::Rdtscp => unsafe { asm!("rdtscp", out("eax") low, out("edx") high, out("ecx") _, options(nostack, preserves_flags)) },
        }
        u64::from(high) << 32 | u64::from(low)
    }
}

/// Keeps the calling thread on `cpu`. False when it may not run there.
fn pin(cpu: usize) -> bool {
    // SAFETY: a set of bits, for which zeros are a value.
    let mut set: libc::cpu_set_t = unsafe { std::mem::zeroed() };
    // SAFETY: `cpu` is below CPU_SETSIZE, as the tests look at the first 64.
    unsafe { libc::CPU_SET(cpu, &mut set) };
    // SAFETY: `set` is alive and as long as is said.
    unsafe { libc::sched_setaffinity(0, size_of_val(&set), &set) == 0 }
}

fn cpus() -> Vec<usize> {
    (0..64).filter(|&cpu| thread::spawn(move || pin(cpu)).join().expect("it only asks")).collect()
}

#[derive(Default)]
#[repr(align(128))]
struct Lock {
    held: AtomicU32,
    last: AtomicU64,
    /// Whose it was.
    by: AtomicU32,
}

/// Each time the counter was behind what the CPU before had read: from which CPU, to which, and how far.
type Behind = Vec<(usize, usize, u64)>;

/// The CPUs `on` read the counter in turns, under a lock, and look at what the one before read. Also how many reads there were.
fn under_a_lock(on: &[usize], read: Read, time: Duration) -> (u64, Behind) {
    let (lock, ready, stop) = (Lock::default(), Barrier::new(on.len() + 1), AtomicBool::new(false));
    thread::scope(|scope| {
        let threads: Vec<_> = on
            .iter()
            .map(|&cpu| {
                let (lock, ready, stop) = (&lock, &ready, &stop);
                scope.spawn(move || {
                    assert!(pin(cpu));
                    let (mut reads, mut behind) = (0, Behind::new());
                    ready.wait();
                    while !stop.load(Ordering::Relaxed) {
                        while lock.held.compare_exchange_weak(0, 1, Ordering::Acquire, Ordering::Relaxed).is_err() {
                            spin_loop();
                        }
                        let last = lock.last.load(Ordering::Relaxed);
                        let now = read.now();
                        lock.last.store(now, Ordering::Relaxed);
                        let by = lock.by.swap(cpu as u32, Ordering::Relaxed);
                        lock.held.store(0, Ordering::Release);
                        reads += 1;
                        if now < last {
                            behind.push((by as usize, cpu, last - now));
                        }
                    }
                    (reads, behind)
                })
            })
            .collect();
        ready.wait();
        thread::sleep(time);
        stop.store(true, Ordering::Relaxed);
        threads.into_iter().map(|t| t.join().expect("a reader")).fold((0, Behind::new()), |(reads, mut all), (more, behind)| {
            all.extend(behind);
            (reads + more, all)
        })
    })
}

#[derive(Default)]
#[repr(align(128))]
struct Word(AtomicU64);

impl Word {
    fn send(&self) {
        self.0.store(Read::Fenced.now(), Ordering::Release);
    }

    /// Waits for another value than `before`. It, and the counter here when it had come.
    fn take(&self, before: u64) -> (u64, u64) {
        loop {
            let sent = self.0.load(Ordering::Acquire);
            if sent != before {
                return (sent, Read::Fenced.now());
            }
        }
    }
}

/// Counts on `b` less those on `a` when a word passes from `a` to `b`, and from `b` to `a`: the least of many. With both counters alike, both
/// are how long a word takes. Half their difference is how far `b` is ahead of `a`.
fn one_way(a: usize, b: usize, rounds: u64) -> (i64, i64) {
    let (to_b, to_a, ready) = (Word::default(), Word::default(), Barrier::new(2));
    let side = |cpu: usize, from: &Word, to: &Word, first: bool| {
        assert!(pin(cpu));
        let (mut least, mut before) = (i64::MAX, 0);
        ready.wait();
        if first {
            to.send();
        }
        for round in 0..rounds {
            let (sent, now) = from.take(before);
            before = sent;
            least = least.min(now.wrapping_sub(sent) as i64);
            if !first || round + 1 < rounds {
                to.send();
            }
        }
        least
    };
    thread::scope(|scope| {
        let there = scope.spawn(|| side(b, &to_b, &to_a, false));
        let back = scope.spawn(|| side(a, &to_a, &to_b, true));
        (there.join().expect("b"), back.join().expect("a"))
    })
}

#[test]
#[ignore = "a measurement"]
fn how_far_the_hosts_cpus_are_apart() {
    let all = cpus();
    println!("CPUs {all:?}");
    let pairs: Vec<_> = all.iter().enumerate().flat_map(|(n, &a)| all[n + 1..].iter().map(move |&b| (a, b))).take(28).collect();
    let begin = Instant::now();
    // Again after a while: a VM's CPUs may have moved to other ones.
    for round in 0..3 {
        println!("round {round}, after {:.1} s", begin.elapsed().as_secs_f64());
        for &(a, b) in &pairs {
            let (there, back) = one_way(a, b, 500_000);
            println!("  {a} -> {b}: {there} cycles, back {back}: {b} is ahead by {:.1}", (there - back) as f64 / 2.0);
        }
        for read in [Read::Bare, Read::Fenced, Read::Rdtscp] {
            for on in pairs.iter().map(|&(a, b)| vec![a, b]).chain([all.clone()]) {
                let (reads, behind) = under_a_lock(&on, read, Duration::from_secs(1));
                let most = behind.iter().map(|b| b.2).max().unwrap_or(0);
                println!("  {read:?} on {on:?}: {} of {reads} went back, by {most} at most, first {:?}", behind.len(), behind.first());
            }
        }
    }
}
