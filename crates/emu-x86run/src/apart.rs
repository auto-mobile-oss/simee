//! Whether the host's CPUs are apart in their counters. A guest that reads its TSC on one vCPU and then on another sees it go back where they are
//! apart by more than it takes to pass a word on, and Linux gives a TSC up for one cycle of that.
//!
//! It happens in virtual machines whose hypervisor gives each CPU an offset of its own. On GitHub's machines with an EPYC 7763 or 9V45 the CPUs were
//! up to 68 counts apart, where a word takes 50 to 100, and by how much changed every 15 to 30 seconds. So nothing here works out what
//! to add to which CPU: that would be wrong soon. It finds out whether this is such a host, and there [`crate::Counter::now`] waits.
//!
//! For each pair of CPUs two threads take a lock in turns, and each reads the counter after it read what the other's was. The difference is how far
//! the CPUs are apart, how long the word took, and whatever kept a thread from looking. The last is never less than nothing, so the least of
//! many is a limit that holds on a busy host too, only wider. Where nobody is apart both ways have the same.

/// A limit: a word from the first CPU was never at the second in fewer counts. They are numbers of the caller's.
pub(crate) type Least = (usize, usize, i64);

/// There and back differ by twice what the CPUs are apart. By this much and more isn't chance.
const UNEVEN: i64 = 20;
/// Counts of a word that nothing kept: a few times what it takes between two sockets.
const PROMPT: i64 = 5000;
/// So far below nothing a wait of [`emu_x86gen::APART`] counts isn't enough to be safe.
const TOO_FAR: i64 = -(emu_x86gen::APART as i64) / 2;

/// What the counters of a host are good for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Apart {
    /// They are the same, as far as is known.
    No,
    /// A wait makes up for it.
    Little,
    /// They can't be used.
    Much,
}

pub(crate) fn apart(least: &[Least]) -> Apart {
    if least.iter().any(|l| l.2 < TOO_FAR) {
        return Apart::Much;
    }
    let uneven = |&(from, to, there): &Least| {
        let back = least.iter().find(|l| (l.0, l.1) == (to, from)).map_or(i64::MAX, |l| l.2);
        there < 0 || there.max(back) < PROMPT && there.abs_diff(back) >= UNEVEN as u64
    };
    if least.iter().any(uneven) { Apart::Little } else { Apart::No }
}

#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
const _: Least = (0, 0, 0);

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub(crate) use measure::{cpus, measure};

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod measure {
    use std::hint::spin_loop;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::thread;
    use std::time::{Duration, Instant};

    use super::{Least, PROMPT};
    use crate::counter::tsc;

    /// All pairs of so many CPUs. Of more, only the pairs in [`pairs`].
    const ALL_PAIRS: usize = 16;
    const MOST_PAIRS: usize = 400;
    /// Each pair has its turn three times: something else that runs on one of its CPUs is mostly gone by the next.
    const PASSES: usize = 3;
    /// How long all of it takes, unless that leaves a pair less than [`SHORTEST`] a turn.
    const LONG: Duration = Duration::from_millis(15);
    const SHORTEST: Duration = Duration::from_micros(50);
    const LONGEST: Duration = Duration::from_millis(1);
    /// So long at most again and again, while there are pairs of which nothing is known.
    const PATIENCE: Duration = Duration::from_millis(45);

    /// The CPUs this thread may run on.
    pub(crate) fn cpus() -> Vec<usize> {
        // SAFETY: a set of bits, for which zeros are a value.
        let mut set: libc::cpu_set_t = unsafe { std::mem::zeroed() };
        // SAFETY: `set` is alive and as long as is said. It fails where the kernel's sets are longer.
        if unsafe { libc::sched_getaffinity(0, size_of_val(&set), &mut set) } != 0 {
            return Vec::new();
        }
        // SAFETY: within the set.
        (0..libc::CPU_SETSIZE as usize).filter(|&cpu| unsafe { libc::CPU_ISSET(cpu, &set) }).collect()
    }

    /// Keeps this thread on `cpu`, one of [`cpus`]. False when it may not run there any more.
    fn pin(cpu: usize) -> bool {
        // SAFETY: a set of bits, for which zeros are a value.
        let mut set: libc::cpu_set_t = unsafe { std::mem::zeroed() };
        // SAFETY: `cpu` was in such a set.
        unsafe { libc::CPU_SET(cpu, &mut set) };
        // SAFETY: `set` is alive and as long as is said.
        unsafe { libc::sched_setaffinity(0, size_of_val(&set), &set) == 0 }
    }

    /// The other thread of a CPU's core, where the kernel says.
    fn sibling(cpu: usize) -> Option<usize> {
        let list = std::fs::read_to_string(format!("/sys/devices/system/cpu/cpu{cpu}/topology/thread_siblings_list")).ok()?;
        list.trim().split([',', '-']).filter_map(|n| n.parse().ok()).find(|&n: &usize| n != cpu)
    }

    /// Which CPUs to compare, as places in `cpus`: each with each, and on a large host the threads of each core, which are the closest, and then
    /// each CPU with the first.
    fn pairs(cpus: &[usize]) -> Vec<(usize, usize)> {
        if cpus.len() <= ALL_PAIRS {
            return (0..cpus.len()).flat_map(|a| (a + 1..cpus.len()).map(move |b| (a, b))).collect();
        }
        let place = |cpu: usize| cpus.binary_search(&cpu).ok();
        let cores = cpus.iter().enumerate().filter_map(|(a, &cpu)| sibling(cpu).and_then(place).filter(|&b| a < b).map(|b| (a, b)));
        cores.chain((1..cpus.len()).map(|b| (0, b))).take(MOST_PAIRS).collect()
    }

    /// What a pair passes on, in lines of its own: one trip brings all of it.
    #[derive(Default)]
    #[repr(align(128))]
    struct Turn {
        held: AtomicBool,
        counter: AtomicU64,
        /// Whose it is: 1 or 2, or 0 when there is none.
        whose: AtomicU64,
    }

    /// Takes turns until `end`, and says the least that the other's counter took to come here. Nobody waits for the other: a thread that comes
    /// late or not at all costs its pair this turn.
    fn play(turn: &Turn, me: u64, end: Instant) -> i64 {
        let mut least = i64::MAX;
        while Instant::now() < end {
            // The clock takes as long as a turn, so not each time.
            for _ in 0..64 {
                if turn.held.swap(true, Ordering::Acquire) {
                    spin_loop();
                    continue;
                }
                let (sent, whose) = (turn.counter.load(Ordering::Relaxed), turn.whose.load(Ordering::Relaxed));
                // Ordered after the loads, as a guest would have it.
                let now = tsc::read();
                turn.counter.store(now, Ordering::Relaxed);
                turn.whose.store(me, Ordering::Relaxed);
                turn.held.store(false, Ordering::Release);
                if whose != me && whose != 0 {
                    least = least.min(now.wrapping_sub(sent) as i64);
                }
                // Lets the other in.
                for _ in 0..4 {
                    spin_loop();
                }
            }
        }
        least
    }

    /// The limits between `cpus`.
    pub(crate) fn measure(cpus: &[usize]) -> Vec<Least> {
        let (pairs, begin) = (pairs(cpus), Instant::now());
        let mut least = Vec::new();
        while !pairs.is_empty() {
            once(cpus, &pairs, &mut least);
            // There and back, where how far they are apart cancels out.
            let known = |&(a, b): &(usize, usize)| {
                let way = |from, to| least.iter().find(|l: &&Least| (l.0, l.1) == (from, to)).map_or(PROMPT, |l| l.2);
                way(a, b).saturating_add(way(b, a)) < PROMPT
            };
            if begin.elapsed() >= PATIENCE || pairs.iter().all(known) {
                break;
            }
        }
        least
    }

    fn once(cpus: &[usize], pairs: &[(usize, usize)], least: &mut Vec<Least>) {
        let turns: Vec<Turn> = (0..PASSES * pairs.len()).map(|_| Turn::default()).collect();
        let slot = (LONG / turns.len() as u32).clamp(SHORTEST, LONGEST);
        // By the clock, so neither has to wait for the other to know whose turn it is.
        let start = Instant::now() + Duration::from_micros(200);
        let side = |first: bool| {
            let mut found = Vec::with_capacity(turns.len());
            for (n, turn) in turns.iter().enumerate() {
                let (a, b) = pairs[n % pairs.len()];
                let end = start + slot * (n as u32 + 1);
                let (from, to) = if first { (b, a) } else { (a, b) };
                // This thread was away for longer than the turn, or its CPU is gone.
                if Instant::now() >= end || !pin(cpus[to]) {
                    continue;
                }
                match play(turn, if first { 1 } else { 2 }, end) {
                    i64::MAX => {}
                    least => found.push((from, to, least)),
                }
            }
            found
        };
        // Threads of their own: the caller keeps the CPUs it may run on.
        let found = thread::scope(|scope| {
            let sides = [true, false].map(|first| thread::Builder::new().name("x86 TSC".into()).spawn_scoped(scope, move || side(first)));
            sides.into_iter().flatten().filter_map(|t| t.join().ok()).flatten().collect::<Vec<Least>>()
        });
        for (from, to, counts) in found {
            match least.iter_mut().find(|l| (l.0, l.1) == (from, to)) {
                Some(l) => l.2 = l.2.min(counts),
                None => least.push((from, to, counts)),
            }
        }
    }

    /// What is found after so short a time, on a host with nothing else to do and with more to do than it has CPUs.
    #[test]
    #[ignore = "a measurement"]
    fn how_near_the_limits_come() {
        let cpus = cpus();
        let stop = AtomicBool::new(false);
        for busy in [0, cpus.len(), 3 * cpus.len()] {
            thread::scope(|scope| {
                for _ in 0..busy {
                    scope.spawn(|| {
                        while !stop.load(Ordering::Relaxed) {
                            spin_loop();
                        }
                    });
                }
                for _ in 0..12 {
                    let begin = Instant::now();
                    let mut least = measure(&cpus);
                    let took = begin.elapsed().as_secs_f64() * 1000.0;
                    least.sort_unstable();
                    let limits: Vec<_> = least.iter().map(|l| format!("{}>{} {}", l.0, l.1, l.2)).collect();
                    println!("busy {busy}: {took:.1} ms, {:?}, {}", super::apart(&least), limits.join(", "));
                }
                stop.store(true, Ordering::Relaxed);
            });
            stop.store(false, Ordering::Relaxed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Limits as a host would give them: how long a word takes, and how far ahead each CPU is.
    fn host(takes: &[(usize, usize, i64)], ahead: &[i64]) -> Vec<Least> {
        takes.iter().flat_map(|&(a, b, t)| [(a, b, t + ahead[b] - ahead[a]), (b, a, t + ahead[a] - ahead[b])]).collect()
    }

    const FOUR: [(usize, usize, i64); 6] = [(0, 1, 52), (2, 3, 52), (0, 2, 98), (0, 3, 98), (1, 2, 98), (1, 3, 98)];

    #[test]
    fn a_host_whose_cpus_agree_is_left_alone() {
        assert_eq!(apart(&host(&FOUR, &[0; 4])), Apart::No);
        assert_eq!(apart(&host(&FOUR, &[0, 3, 0, 5])), Apart::No);
        assert_eq!(apart(&[]), Apart::No);
    }

    #[test]
    fn one_cpu_that_is_apart_is_enough() {
        // As two EPYC were, whose hypervisor had them at 5 and 141, and at 117 and -13, a while after they were still above nothing.
        assert_eq!(apart(&host(&FOUR, &[0, 0, 0, 12])), Apart::Little);
        assert_eq!(apart(&[(0, 1, 5), (1, 0, 141)]), Apart::Little);
        assert_eq!(apart(&[(0, 2, 117), (2, 0, -13)]), Apart::Little);
        assert_eq!(apart(&[(0, 2, -13)]), Apart::Little, "the way back never was looked at");
    }

    #[test]
    fn a_wait_that_is_too_short_is_none() {
        assert_eq!(apart(&host(&FOUR, &[0, 0, 0, 180])), Apart::Much);
        // The limits themselves, after the wait: as much again as the least it was off by.
        assert!(TOO_FAR + i64::from(emu_x86gen::APART) >= 32);
    }

    #[test]
    fn a_way_that_was_only_measured_while_busy_says_nothing() {
        assert_eq!(apart(&[(0, 1, 52), (1, 0, 2_300_000)]), Apart::No);
        assert_eq!(apart(&[(0, 1, 52)]), Apart::No);
        assert_eq!(apart(&[(0, 1, 2_300_000), (1, 0, 4_500_000)]), Apart::No);
    }
}
