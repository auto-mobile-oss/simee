//! Host CPUs whose counters are apart by more than it takes to pass a word on: a guest that looks at its TSC on one vCPU and then on another
//! would see it go back, and Linux gives a TSC up for one cycle of that. Virtual machines on an EPYC 7763 have been seen where a word from one
//! thread of a core was at the other 19 cycles before it was sent, and it takes 49.
//!
//! Two threads send each other the counter, for each pair of CPUs. What a word took by the two counters is their difference, how long it
//! really took, and whatever kept a thread from looking. The last is never less than nothing, so the least of many is a limit that holds on
//! a busy host too, only wider. A pair that never met has none, and nothing is done about it.

/// A limit: a word from the first CPU was never at the second in fewer counts. They are numbers of the caller's.
pub(crate) type Least = (usize, usize, i64);

/// Below this many counts a pair is too close to going back. A short measurement's least is a little above the real one, and an EPYC's
/// counter goes by 25 at a time: one that is busy has been seen to say 18 where it was -6.
const CLOSE: i64 = 32;
/// What a CPU that is too close gets. A word between two threads of a core takes 45 or more, so there is as much on the way back.
const ROOM: i64 = 40;
/// More than this isn't a small difference. Moving a thread to another CPU takes longer, so within it a thread's own time never goes back
/// either, whichever CPUs were measured.
const MOST: i64 = 1000;

/// What the counters of a host need.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Apart {
    /// Nothing.
    No,
    /// These to be added, by CPU.
    By(Vec<u32>),
    /// They can't be used.
    Unusable,
}

/// The least to add to each of `cpus` counters, so that a word takes [`ROOM`] counts or more between any two.
pub(crate) fn corrections(cpus: usize, least: &[Least]) -> Apart {
    if least.iter().all(|l| l.2 >= CLOSE) {
        return Apart::No;
    }
    let mut room = ROOM;
    loop {
        // The second CPU has to be at least so far ahead: the longest way to it from any that needs nothing.
        let mut add = vec![0; cpus];
        for _ in 0..=cpus {
            let before = add.clone();
            for &(from, to, counts) in least {
                add[to] = add[to].max((add[from] + room).saturating_sub(counts));
            }
            if add == before {
                let add: Option<Vec<u32>> = add.into_iter().map(|a| (a <= MOST).then_some(a as u32)).collect();
                return add.map_or(Apart::Unusable, Apart::By);
            }
        }
        // There and back takes less than twice that.
        if room == 0 {
            // Less than nothing: the counters changed while they were compared.
            return Apart::Unusable;
        }
        room /= 2;
    }
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub(crate) use measure::{cpus, measure, pin};

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod measure {
    use std::hint::spin_loop;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::thread;
    use std::time::{Duration, Instant};

    use super::Least;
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
    /// Counts that nobody was kept from looking for: a few times what a word takes between two sockets.
    const PROMPT: i64 = 5000;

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
    pub(crate) fn pin(cpu: usize) -> bool {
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

    /// Which CPUs to compare, as places in `cpus`: each with each. On a large host the threads of each core, which are the closest, and then
    /// each CPU with the first. Two that are apart from that one in opposite directions, each by too little to matter, aren't found there.
    fn pairs(cpus: &[usize]) -> Vec<(usize, usize)> {
        if cpus.len() <= ALL_PAIRS {
            return (0..cpus.len()).flat_map(|a| (a + 1..cpus.len()).map(move |b| (a, b))).collect();
        }
        let place = |cpu: usize| cpus.binary_search(&cpu).ok();
        let cores = cpus.iter().enumerate().filter_map(|(a, &cpu)| sibling(cpu).and_then(place).filter(|&b| a < b).map(|b| (a, b)));
        cores.chain((1..cpus.len()).map(|b| (0, b))).take(MOST_PAIRS).collect()
    }

    /// The counter, sent to another CPU. In lines of its own.
    #[derive(Default)]
    #[repr(align(128))]
    struct Word(AtomicU64);

    #[derive(Default)]
    struct Turn {
        to_second: Word,
        to_first: Word,
    }

    /// Sends it back and forth until `end`, and says the least that one took to come here. Nobody waits for the other: a thread that comes late
    /// or not at all costs its pair this turn.
    fn play(from: &Word, to: &Word, begins: bool, end: Instant, read: impl Fn() -> u64) -> i64 {
        let (mut least, mut before) = (i64::MAX, 0);
        if begins {
            to.0.store(read(), Ordering::Release);
        }
        loop {
            // The clock takes as long as a turn, so not each time.
            for _ in 0..64 {
                let sent = from.0.load(Ordering::Acquire);
                if sent == before {
                    spin_loop();
                    continue;
                }
                // Read after the load that found it, so not before the other CPU read what it sent.
                least = least.min(read().wrapping_sub(sent) as i64);
                before = sent;
                to.0.store(read(), Ordering::Release);
            }
            if Instant::now() >= end {
                return least;
            }
        }
    }

    /// The limits between `cpus`, with `shift` added to each one's counter: for tests, as a host whose CPUs are apart can't be had.
    pub(crate) fn measure(cpus: &[usize], shift: &(dyn Fn(usize) -> u64 + Sync)) -> Vec<Least> {
        let pairs = pairs(cpus);
        if pairs.is_empty() {
            return Vec::new();
        }
        let mut least = Vec::new();
        let begin = Instant::now();
        loop {
            once(cpus, &pairs, shift, &mut least);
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

    fn once(cpus: &[usize], pairs: &[(usize, usize)], shift: &(dyn Fn(usize) -> u64 + Sync), least: &mut Vec<Least>) {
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
                let shift = shift(cpus[to]);
                let read = || tsc::read().wrapping_add(shift);
                let (here, there) = if first { (&turn.to_first, &turn.to_second) } else { (&turn.to_second, &turn.to_first) };
                match play(here, there, first, end, read) {
                    i64::MAX => {}
                    least => found.push((from, to, least)),
                }
            }
            found
        };
        // Threads of their own: the caller keeps the CPUs it may run on.
        let found = thread::scope(|scope| {
            let other = thread::Builder::new().name("x86 TSC".into()).spawn_scoped(scope, || side(false));
            let one = thread::Builder::new().name("x86 TSC".into()).spawn_scoped(scope, || side(true));
            [one, other].into_iter().flatten().filter_map(|t| t.join().ok()).flatten().collect::<Vec<Least>>()
        });
        for (from, to, counts) in found {
            match least.iter_mut().find(|l| (l.0, l.1) == (from, to)) {
                Some(l) => l.2 = l.2.min(counts),
                None => least.push((from, to, counts)),
            }
        }
    }

    /// How good the limits are after so short a time, on a host with nothing else to do and with more to do than it has CPUs.
    #[test]
    #[ignore = "a measurement"]
    fn how_near_the_limits_come() {
        let cpus = cpus();
        let stop = std::sync::atomic::AtomicBool::new(false);
        for busy in [0, cpus.len(), 3 * cpus.len()] {
            thread::scope(|scope| {
                for _ in 0..busy {
                    scope.spawn(|| {
                        while !stop.load(Ordering::Relaxed) {
                            spin_loop()
                        }
                    });
                }
                for shift in [(|_| 0) as fn(usize) -> u64, |cpu| 700 * (cpu as u64 % 2)] {
                    for _ in 0..6 {
                        let begin = Instant::now();
                        let mut least = measure(&cpus, &shift);
                        let took = begin.elapsed().as_secs_f64() * 1000.0;
                        least.sort_unstable();
                        let limits: Vec<_> = least.iter().map(|l| format!("{}>{} {}", l.0, l.1, l.2)).collect();
                        println!("busy {busy}: {took:.1} ms, {:?}, {}", super::corrections(cpus.len(), &least), limits.join(", "));
                    }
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

    const FOUR: [(usize, usize, i64); 6] = [(0, 1, 45), (2, 3, 45), (0, 2, 240), (0, 3, 240), (1, 2, 240), (1, 3, 240)];

    #[test]
    fn a_host_whose_cpus_agree_is_left_alone() {
        assert_eq!(corrections(4, &host(&FOUR, &[0; 4])), Apart::No);
        assert_eq!(corrections(4, &host(&FOUR, &[0, 13, 190, 200])), Apart::No, "apart by less than a word takes");
        assert_eq!(corrections(1, &[]), Apart::No);
    }

    #[test]
    fn a_cpu_that_is_behind_is_moved_by_no_more_than_it_needs() {
        // As a Xeon 8573C was, with 11 one way and 79 the other.
        assert_eq!(corrections(4, &host(&FOUR, &[0, 13, 6, 40])), Apart::By(vec![8, 0, 29, 0]));
        // It goes back by 4.
        assert_eq!(corrections(2, &[(0, 1, -4), (1, 0, 94)]), Apart::By(vec![0, 44]));
    }

    #[test]
    fn moving_one_moves_those_that_would_be_behind_it() {
        // 1 needs 60 more, which takes some of 2's room, which is 56 from it.
        let least = [(0, 1, -20), (1, 0, 200), (1, 2, 56), (2, 1, 60)];
        assert_eq!(corrections(3, &least), Apart::By(vec![0, 60, 44]));
    }

    #[test]
    fn every_pair_has_room_afterwards() {
        for seed in 0..2000u64 {
            let mut n = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
            let mut next = |below: i64| {
                n ^= n << 13;
                n ^= n >> 7;
                n ^= n << 17;
                (n >> 8) as i64 % below
            };
            let ahead: Vec<i64> = (0..6).map(|_| next(400)).collect();
            let takes: Vec<_> = (0..6).flat_map(|a| (a + 1..6).map(move |b| (a, b))).map(|(a, b)| (a, b, 45 + next(300))).collect();
            // A pair that wasn't measured, and one that was only when the host was busy.
            let mut least = host(&takes[1..], &ahead);
            least[3].2 += next(5000);
            let add = match corrections(6, &least) {
                Apart::No => vec![0; 6],
                Apart::By(add) => add,
                Apart::Unusable => panic!("{least:?}"),
            };
            for (from, to, counts) in least {
                assert!(counts + i64::from(add[to]) - i64::from(add[from]) >= CLOSE, "{from} to {to} of {add:?}");
            }
        }
    }

    #[test]
    fn a_pair_that_is_very_close_gets_the_half_there_is() {
        // 50 there and back, so 40 each way can't be had.
        assert_eq!(corrections(2, &[(0, 1, 2), (1, 0, 48)]), Apart::By(vec![0, 18]));
    }

    #[test]
    fn counters_that_make_no_sense_are_not_used() {
        assert_eq!(corrections(2, &[(0, 1, -50), (1, 0, 40)]), Apart::Unusable, "less than nothing there and back");
        assert_eq!(corrections(2, &[(0, 1, -5000), (1, 0, 5090)]), Apart::Unusable, "too far to be a small difference");
    }
}
