//! Wakeups per second of each thread of a process, from sampled thread CPU.
//!
//! The counting is pure. A [`Table`] is one pass over a process's threads (tid, name, CPU time and,
//! where the reader has it, a context-switch count); the [`Tracker`] keeps the last
//! [`WINDOW_S`] seconds of them and says how often each thread woke. In an interval a thread woke
//! when its CPU time advanced (once), or by its exact switch delta when both samples carry one.
//! [`Tracker::groups`] collapses threads that differ only by a trailing index (`vcpu-0`, `vcpu-1`)
//! into one row, so a per-vCPU thread pool reads as a pool.
//!
//! Linux reads `/proc/<pid>/task/*/{comm,schedstat}` ([`Reader`]); where `schedstat` is missing
//! (a kernel without `CONFIG_SCHEDSTATS`-style accounting, or hidepid) it falls back to `stat`'s
//! utime + stime, which advances in clock ticks, so a thread that wakes for less than a tick each
//! time can read 0. The macOS libproc reader is not here ([`AVAILABLE`]); it would fill the same
//! [`Sample`]. A thread whose name changes under the same tid counts as a new thread.

use std::collections::{HashMap, VecDeque};

use serde::Serialize;

/// Whether this host's threads can be read.
pub const AVAILABLE: bool = cfg!(target_os = "linux");

/// Why no threads are read where [`AVAILABLE`] is false.
pub const UNAVAILABLE: &str = if cfg!(target_os = "macos") {
    "unavailable on macOS yet: the libproc thread reader is not written"
} else {
    "thread wakeups read /proc, which only Linux has"
};

/// How long a wakeup rate looks back.
pub const WINDOW_S: u64 = 10;

const NS: u64 = 1_000_000_000;

/// One thread at one instant.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sample {
    pub tid: i32,
    pub name: String,
    /// CPU time used so far, nanoseconds.
    pub cpu_ns: u64,
    /// Times the thread has been scheduled in so far, where the reader knows.
    pub switches: Option<u64>,
}

/// One pass over a process's threads.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Table {
    /// Monotonic nanoseconds.
    pub at_ns: u64,
    pub samples: Vec<Sample>,
}

/// One thread's wakeups over the window.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Rate {
    pub tid: i32,
    pub name: String,
    pub wakeups_per_s: f64,
}

/// Threads of one name (index stripped) over the window.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Group {
    pub name: String,
    pub threads: usize,
    /// The sum over the group's threads.
    pub wakeups_per_s: f64,
}

/// `vcpu-0`, `vcpu_1` and `vcpu 2` are all `vcpu`; a name that is only digits stays whole.
pub fn group_name(name: &str) -> &str {
    let trimmed = name.trim_end_matches(|c: char| c.is_ascii_digit());
    let trimmed = trimmed.trim_end_matches(['-', '_', ' ', '#', '/']);
    if trimmed.is_empty() { name } else { trimmed }
}

/// One thread's wakeups in one interval.
struct Interval {
    dt_ns: u64,
    wakeups: HashMap<i32, (String, u64)>,
}

/// Keeps the last [`WINDOW_S`] seconds of tables.
#[derive(Default)]
pub struct Tracker {
    last: Option<Table>,
    intervals: VecDeque<Interval>,
}

impl Tracker {
    pub fn new() -> Tracker {
        Tracker::default()
    }

    /// Takes the next pass. A table not newer than the last is ignored.
    pub fn push(&mut self, table: Table) {
        if let Some(prev) = &self.last {
            if table.at_ns <= prev.at_ns {
                return;
            }
            let before: HashMap<i32, &Sample> = prev.samples.iter().map(|s| (s.tid, s)).collect();
            let wakeups = table
                .samples
                .iter()
                .filter_map(|s| {
                    let p = before.get(&s.tid).filter(|p| p.name == s.name)?;
                    let n = match (p.switches, s.switches) {
                        (Some(a), Some(b)) => b.saturating_sub(a),
                        _ => u64::from(s.cpu_ns > p.cpu_ns),
                    };
                    Some((s.tid, (s.name.clone(), n)))
                })
                .collect();
            self.intervals.push_back(Interval { dt_ns: table.at_ns - prev.at_ns, wakeups });
            let mut span: u64 = self.intervals.iter().map(|i| i.dt_ns).sum();
            while span > WINDOW_S * NS && self.intervals.len() > 1 {
                span -= self.intervals.pop_front().map_or(0, |i| i.dt_ns);
            }
        }
        self.last = Some(table);
    }

    /// Wakeups per second of each thread in the newest table (a thread that exited is gone),
    /// busiest first. Empty until two tables have been pushed.
    pub fn rates(&self) -> Vec<Rate> {
        let Some(last) = &self.last else { return Vec::new() };
        let span_ns: u64 = self.intervals.iter().map(|i| i.dt_ns).sum();
        if span_ns == 0 {
            return Vec::new();
        }
        let span_s = span_ns as f64 / NS as f64;
        let mut out: Vec<Rate> = last
            .samples
            .iter()
            .filter_map(|s| {
                let mut seen = false;
                let mut total = 0u64;
                for (name, n) in self.intervals.iter().filter_map(|i| i.wakeups.get(&s.tid)) {
                    if *name == s.name {
                        seen = true;
                        total += n;
                    }
                }
                seen.then(|| Rate { tid: s.tid, name: s.name.clone(), wakeups_per_s: total as f64 / span_s })
            })
            .collect();
        out.sort_by(|a, b| b.wakeups_per_s.total_cmp(&a.wakeups_per_s).then_with(|| a.tid.cmp(&b.tid)));
        out
    }

    /// [`Tracker::rates`] grouped by [`group_name`], busiest first.
    pub fn groups(&self) -> Vec<Group> {
        let mut by: HashMap<&str, Group> = HashMap::new();
        let rates = self.rates();
        for r in &rates {
            let name = group_name(&r.name);
            let g = by.entry(name).or_insert_with(|| Group { name: name.to_owned(), threads: 0, wakeups_per_s: 0.0 });
            g.threads += 1;
            g.wakeups_per_s += r.wakeups_per_s;
        }
        let mut out: Vec<Group> = by.into_values().collect();
        out.sort_by(|a, b| b.wakeups_per_s.total_cmp(&a.wakeups_per_s).then_with(|| a.name.cmp(&b.name)));
        out
    }
}

/// Parses `schedstat`: run time ns, wait time ns, timeslices.
pub fn parse_schedstat(text: &str) -> Option<(u64, u64)> {
    let mut f = text.split_ascii_whitespace();
    let run = f.next()?.parse().ok()?;
    let _wait: u64 = f.next()?.parse().ok()?;
    let slices = f.next()?.parse().ok()?;
    Some((run, slices))
}

/// Reads a process's threads without forking.
#[derive(Default)]
pub struct Reader {
    #[cfg(target_os = "linux")]
    began: Option<std::time::Instant>,
}

impl Reader {
    pub fn new() -> Reader {
        Reader::default()
    }

    /// One pass over `/proc/<pid>/task`; `None` where the process or `/proc` is missing.
    #[cfg(target_os = "linux")]
    pub fn read(&mut self, pid: i32) -> Option<Table> {
        let began = *self.began.get_or_insert_with(std::time::Instant::now);
        let at_ns = u64::try_from(began.elapsed().as_nanos()).unwrap_or(u64::MAX);
        let hz = rustix::param::clock_ticks_per_second().max(1);
        let dir = std::path::PathBuf::from(format!("/proc/{pid}/task"));
        let mut samples = Vec::new();
        for e in std::fs::read_dir(dir).ok()?.flatten() {
            let Some(tid) = e.file_name().to_str().and_then(|n| n.parse::<i32>().ok()) else { continue };
            let path = e.path();
            // A thread that exited since the listing is skipped.
            let Ok(comm) = std::fs::read_to_string(path.join("comm")) else { continue };
            let name = comm.trim_end_matches('\n').to_owned();
            let sched = std::fs::read_to_string(path.join("schedstat")).ok().and_then(|t| parse_schedstat(&t));
            let (cpu_ns, switches) = match sched {
                Some((run, slices)) => (run, Some(slices)),
                None => {
                    let Some(st) = std::fs::read_to_string(path.join("stat")).ok().and_then(|t| crate::hogs::parse_stat(&t)) else {
                        continue;
                    };
                    (st.cpu_ticks.saturating_mul(NS / hz), None)
                }
            };
            samples.push(Sample { tid, name, cpu_ns, switches });
        }
        Some(Table { at_ns, samples })
    }

    /// One pass over a process's threads; `None` where they can't be read (see [`UNAVAILABLE`]).
    #[cfg(not(target_os = "linux"))]
    pub fn read(&mut self, _pid: i32) -> Option<Table> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(tid: i32, name: &str, cpu_ns: u64) -> Sample {
        Sample { tid, name: name.to_owned(), cpu_ns, switches: None }
    }

    /// 100 tables 10 ms apart; `f(i)` gives the samples at step `i`.
    fn run(steps: u64, f: impl Fn(u64) -> Vec<Sample>) -> Tracker {
        let mut tr = Tracker::new();
        for i in 0..=steps {
            tr.push(Table { at_ns: i * 10_000_000, samples: f(i) });
        }
        tr
    }

    #[test]
    fn a_thread_advancing_in_half_the_intervals_reads_50_per_second() {
        let tr = run(100, |i| vec![s(1, "tick", (i / 2) * 1000), s(2, "idle", 5)]);
        let r = tr.rates();
        let tick = r.iter().find(|r| r.tid == 1).expect("ok");
        assert!((tick.wakeups_per_s - 50.0).abs() < 0.5, "{tick:?}");
        assert_eq!(r.iter().find(|r| r.tid == 2).expect("ok").wakeups_per_s, 0.0);
    }

    #[test]
    fn exact_switch_deltas_beat_the_cpu_heuristic() {
        let tr = run(100, |i| vec![Sample { tid: 1, name: "sw".into(), cpu_ns: 0, switches: Some(i * 3) }]);
        assert!((tr.rates()[0].wakeups_per_s - 300.0).abs() < 1.0);
    }

    #[test]
    fn a_thread_that_exits_mid_window_is_dropped() {
        let tr = run(100, |i| {
            let mut v = vec![s(1, "stay", i * 10)];
            if i < 50 {
                v.push(s(2, "gone", i * 10));
            }
            v
        });
        let r = tr.rates();
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].tid, 1);
    }

    #[test]
    fn a_reused_tid_under_a_new_name_is_a_new_thread() {
        let mut tr = Tracker::new();
        tr.push(Table { at_ns: 0, samples: vec![s(1, "a", 100)] });
        tr.push(Table { at_ns: NS, samples: vec![s(1, "b", 1)] });
        assert_eq!(tr.rates(), Vec::new());
    }

    #[test]
    fn vcpu_threads_group() {
        let tr = run(100, |i| (0..4).map(|n| s(10 + n, &format!("vcpu-{n}"), i * 5)).chain([s(1, "main", 0)]).collect());
        let g = tr.groups();
        assert_eq!(g[0].name, "vcpu");
        assert_eq!(g[0].threads, 4);
        assert!((g[0].wakeups_per_s - 400.0).abs() < 1.0);
        assert_eq!(g[1], Group { name: "main".into(), threads: 1, wakeups_per_s: 0.0 });
    }

    #[test]
    fn the_window_forgets_old_intervals() {
        let mut tr = Tracker::new();
        for t in 0..=30u64 {
            // Busy for the first 15 s, then parked.
            tr.push(Table { at_ns: t * NS, samples: vec![s(1, "x", t.min(15))] });
        }
        assert_eq!(tr.rates()[0].wakeups_per_s, 0.0);
    }

    #[test]
    fn nothing_before_two_tables_and_stale_tables_are_ignored() {
        let mut tr = Tracker::new();
        assert!(tr.rates().is_empty());
        tr.push(Table { at_ns: NS, samples: vec![s(1, "x", 1)] });
        assert!(tr.rates().is_empty());
        tr.push(Table { at_ns: NS, samples: vec![s(1, "x", 2)] });
        assert!(tr.rates().is_empty());
    }

    #[test]
    fn group_names() {
        assert_eq!(group_name("vcpu-3"), "vcpu");
        assert_eq!(group_name("worker_12"), "worker");
        assert_eq!(group_name("gpu"), "gpu");
        assert_eq!(group_name("123"), "123");
    }

    #[test]
    fn parses_schedstat() {
        assert_eq!(parse_schedstat("1500 300 7\n"), Some((1500, 7)));
        assert_eq!(parse_schedstat("1500"), None);
        assert_eq!(parse_schedstat("a b c"), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn reads_its_own_threads() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
        use std::time::Duration;

        let stop = Arc::new(AtomicBool::new(false));
        let st = stop.clone();
        let iterations = Arc::new(AtomicU64::new(0));
        let iters = iterations.clone();
        let sleeper = std::thread::Builder::new()
            .name("t-sleeper".into())
            .spawn(move || {
                while !st.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(10));
                    iters.fetch_add(1, Ordering::Relaxed);
                }
            })
            .expect("ok");
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let parked = std::thread::Builder::new()
            .name("t-parked".into())
            .spawn(move || {
                let _ = rx.recv();
            })
            .expect("ok");

        // Wait until the sleeper runs under its own name: a first table taken before that has no
        // such thread to compare against.
        let began = std::time::Instant::now();
        while iterations.load(Ordering::Relaxed) < 3 {
            assert!(began.elapsed() < Duration::from_secs(20), "the sleeper never ran");
            std::thread::sleep(Duration::from_millis(5));
        }

        let pid = i32::try_from(std::process::id()).expect("ok");
        let mut reader = Reader::new();
        let mut tr = Tracker::new();
        // What the sleeper did, counted by the sleeper itself, brackets what the tracker may say:
        // each table is read between two loads of the counter. Sample until the sleeper has run
        // enough that the comparison means something, however loaded the host is.
        let mut first = None;
        let mut last = None;
        for i in 0.. {
            let before = iterations.load(Ordering::Relaxed);
            let table = reader.read(pid).expect("/proc");
            let at_ns = table.at_ns;
            tr.push(table);
            let after = iterations.load(Ordering::Relaxed);
            first.get_or_insert((at_ns, after));
            last = Some((at_ns, before));
            let ran = last.map_or(0, |(_, b)| b).saturating_sub(first.map_or(0, |(_, a)| a));
            if (i >= 10 && ran >= 20) || began.elapsed() > Duration::from_secs(8) {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let ((t0, ran0), (t1, ran1)) = (first.expect("read"), last.expect("read"));
        let r = tr.rates();
        stop.store(true, Ordering::Relaxed);
        drop(tx);
        sleeper.join().expect("ok");
        parked.join().expect("ok");

        // Every iteration is a wakeup, counted before the iteration is: the wakeups between the
        // first table and the last are at least the iterations between the counter loads that
        // bracket them, less one for the one in flight when the first table was read.
        let span_s = (t1 - t0) as f64 / 1e9;
        let lower = ran1.saturating_sub(ran0).saturating_sub(1) as f64;
        let rate = |n: &str| r.iter().find(|r| r.name == n).unwrap_or_else(|| panic!("no {n} in {r:?}")).wakeups_per_s;
        let woke = rate("t-sleeper") * span_s;
        assert!(woke + 0.5 >= lower, "{r:?}: {woke:.1} wakeups over {span_s:.2} s, the sleeper iterated at least {lower}");
        assert!(rate("t-parked") < 2.0, "{r:?}");
    }
}
