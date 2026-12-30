//! When a booted device has settled, and how many to boot at once: pure logic over a device's
//! process tree and clocks, so it is tested on any host.
//!
//! A device has finished booting (the service's terminal boot status, a display surface) long
//! before it is quiet: a first boot migrates data and indexes for a minute or more, and every boot
//! starts a few hundred daemons. A farm wants the moment the device stops competing for the host,
//! so "settled" here is: the device's whole process tree (its `launchd_sim` and every descendant)
//! used less than [`Rule::cpu_pct`] percent of one core over the last [`Rule::window`], with
//! SpringBoard running. CPU is read as each process's accumulated CPU time, so a process that
//! exits doesn't make the tree look quieter than it was, and the figure is exact over the window
//! rather than a decaying `%cpu` average.
//!
//! The tree is read through [`Procs`] (libproc on macOS: the host's process table, then the CPU
//! time of the device's processes only), not from a host-wide `ps` listing. Each process's
//! CPU is split into background (maintenance and background QoS: darwinbg work, which runs on the
//! efficiency cores) and the rest; [`Rule::foreground`] (the default) judges a tree on the rest
//! only.
//!
//! An Android device's tree is the guest's own processes, read over adb (`sim_android::settle`),
//! judged by the same [`Rule`] and [`Settler`]. A [`Settler::traced`] wait keeps its samples, and
//! [`replay`] says what another rule would have answered over them: how a shorter window is
//! measured against late bursts before it becomes a default.

use std::collections::{HashMap, VecDeque};
use std::time::Duration;

/// One process's accumulated CPU time, seconds.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Cpu {
    pub total_s: f64,
    /// The part of `total_s` that ran at background QoS.
    pub background_s: f64,
}

/// One device's process tree at one moment.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Tree {
    /// Accumulated CPU by pid.
    pub cpu: HashMap<i32, Cpu>,
    /// Each process's name by pid, where it could be read.
    pub names: HashMap<i32, String>,
    /// Whether SpringBoard (the home screen and the process that answers touches) is running.
    pub springboard: bool,
}

impl Tree {
    pub fn procs(&self) -> usize {
        self.cpu.len()
    }
}

/// One row of the host's process table, as a tree walk needs it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Entry {
    pub pid: i32,
    pub ppid: i32,
    /// Whether the process is SpringBoard.
    pub springboard: bool,
}

/// What a tree walk reads about the host's processes.
pub trait Procs {
    /// The host's process table (cheap: no CPU figures).
    fn list(&mut self) -> Vec<Entry>;
    /// `pid`'s accumulated CPU; `None` when it has exited.
    fn cpu(&mut self, pid: i32) -> Option<Cpu>;
    /// `pid`'s name, for saying which process kept a device busy; `None` when it can't be read.
    fn name(&mut self, _pid: i32) -> Option<String> {
        None
    }
}

/// The tree under `root` (a device's `launchd_sim`), from one table and the CPU of the tree's
/// processes only: `None` when the root isn't running (the device shut down). A process that
/// exits during the walk is left out, as from a listing.
pub fn tree(procs: &mut impl Procs, root: i32) -> Option<Tree> {
    let rows = procs.list();
    rows.iter().find(|r| r.pid == root)?;
    let mut children: HashMap<i32, Vec<&Entry>> = HashMap::new();
    for r in &rows {
        children.entry(r.ppid).or_default().push(r);
    }
    let mut tree = Tree::default();
    tree.cpu.insert(root, procs.cpu(root)?);
    tree.names.extend(procs.name(root).map(|n| (root, n)));
    let mut todo = vec![root];
    while let Some(pid) = todo.pop() {
        for kid in children.get(&pid).into_iter().flatten() {
            if tree.cpu.contains_key(&kid.pid) {
                continue;
            }
            let Some(cpu) = procs.cpu(kid.pid) else { continue };
            tree.cpu.insert(kid.pid, cpu);
            tree.names.extend(procs.name(kid.pid).map(|n| (kid.pid, n)));
            tree.springboard |= kid.springboard;
            todo.push(kid.pid);
        }
    }
    Some(tree)
}

/// What counts as settled.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rule {
    /// The tree's CPU use, percent of one core, must stay under this…
    pub cpu_pct: f64,
    /// …over a window this long.
    pub window: Duration,
    /// Judge only the CPU that didn't run at background QoS: a device whose remaining work is
    /// background-priority daemons on the efficiency cores counts as settled.
    pub foreground: bool,
}

impl Default for Rule {
    /// 10 % of one core over 10 s, foreground CPU. A booted iPhone 17 (iOS 27.2) idles at 1-6 %
    /// with no client attached; its first boot runs at 100-500 % for a minute or more, a later
    /// boot for 10-20 s. After the storm what a device still runs is mostly background-QoS work
    /// on the efficiency cores, which doesn't hold up the next device's boot on the performance
    /// cores: judged on foreground CPU, four clones booted at once settled in 35 s instead of 90 s
    /// (docs/farm.md).
    fn default() -> Self {
        Rule { cpu_pct: 10.0, window: Duration::from_secs(10), foreground: true }
    }
}

/// The CPU threshold of an Android guest in software mode (an emulated CPU), percent of one core. The guest's
/// own CPU time is what the rule reads, and a guest whose CPU the host emulates takes several
/// times longer for the same work, so a booted, idle guest reads far above the 10 % that an
/// accelerated one idles under (#4389: 44 % of a core with the guest idle for 600 s).
pub const SOFTWARE_CPU_PCT: f64 = 60.0;

impl Rule {
    /// This rule for a guest in software mode: [`SOFTWARE_CPU_PCT`] replaces the threshold unless
    /// the caller set one (`explicit_cpu`) or it is already higher.
    pub fn for_software(self, explicit_cpu: bool) -> Rule {
        if explicit_cpu { self } else { Rule { cpu_pct: self.cpu_pct.max(SOFTWARE_CPU_PCT), ..self } }
    }
}

/// A tree's CPU over a window, percent of one core: all of it, and the background part.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Load {
    pub total_pct: f64,
    pub background_pct: f64,
}

impl Load {
    pub fn foreground_pct(self) -> f64 {
        (self.total_pct - self.background_pct).max(0.0)
    }

    /// The figure `rule` compares with its threshold.
    pub fn judged_pct(self, rule: &Rule) -> f64 {
        if rule.foreground { self.foreground_pct() } else { self.total_pct }
    }

    /// Whether this load is quiet enough for `rule`.
    pub fn quiet(self, rule: &Rule) -> bool {
        self.judged_pct(rule) < rule.cpu_pct
    }
}

/// One process's share of a settle window, percent of one core, by what the rule judges.
#[derive(Clone, Debug, PartialEq)]
pub struct Busy {
    pub pid: i32,
    /// `None` when no sample could read it.
    pub name: Option<String>,
    pub cpu_pct: f64,
}

/// The time between two samples and the CPU the tree used in it: all of it, and by process.
#[derive(Debug)]
struct Interval {
    dt: f64,
    used: Cpu,
    by: Vec<(i32, Cpu)>,
}

/// Watches one device's samples and says when it has settled.
#[derive(Debug)]
pub struct Settler {
    rule: Rule,
    last: Option<(f64, Tree)>,
    /// The intervals between samples, newest last, spanning at most the window.
    intervals: VecDeque<Interval>,
    /// The names of the processes seen, those that have exited since included.
    names: HashMap<i32, String>,
    /// CPU the tree used over the whole wait (see [`Settler::used`]).
    used: Cpu,
    /// Count the first sample's accumulated CPU as used: every process in it started with this
    /// boot.
    since_boot: bool,
    /// Every sample so far, when [`Settler::traced`]: what [`replay`] judges another rule by.
    trace: Option<Vec<Mark>>,
}

impl Settler {
    pub fn new(rule: Rule) -> Settler {
        Settler {
            rule,
            last: None,
            intervals: VecDeque::new(),
            names: HashMap::new(),
            used: Cpu::default(),
            since_boot: false,
            trace: None,
        }
    }

    /// A settler for a device this boot just started: [`Settler::used`] then counts the CPU
    /// its processes used before the first sample too.
    pub fn since_boot(rule: Rule) -> Settler {
        Settler { since_boot: true, ..Settler::new(rule) }
    }

    /// This settler, keeping every sample as a [`Mark`] (see [`Settler::trace`]).
    pub fn traced(self) -> Settler {
        Settler { trace: Some(Vec::new()), ..self }
    }

    /// The samples so far, oldest first, when [`Settler::traced`]; empty otherwise.
    pub fn trace(&self) -> &[Mark] {
        self.trace.as_deref().unwrap_or_default()
    }

    /// Adds a sample taken at `t` seconds (any monotonic origin); true when the window read
    /// quiet with SpringBoard up: settled, or still settled. A caller that may not answer yet (a
    /// boot still running) keeps pushing, and the first true once it may is the settle.
    pub fn push(&mut self, t: f64, tree: Tree) -> bool {
        let springboard = tree.springboard;
        for (pid, name) in &tree.names {
            if self.names.get(pid) != Some(name) {
                self.names.insert(*pid, name.clone());
            }
        }
        let mut interval = Cpu::default();
        if let Some((t0, prev)) = self.last.take() {
            let dt = t - t0;
            if dt > 0.0 {
                // A process seen in both samples adds what it used since; a new one, all it has
                // used (it started in the interval, or was missed by the last walk).
                let mut used = Cpu::default();
                let mut by = Vec::new();
                for (pid, now) in &tree.cpu {
                    let before = prev.cpu.get(pid).copied().unwrap_or_default();
                    let its = Cpu {
                        total_s: (now.total_s - before.total_s).max(0.0),
                        background_s: (now.background_s - before.background_s).max(0.0),
                    };
                    used.total_s += its.total_s;
                    used.background_s += its.background_s;
                    if its.total_s > 0.0 {
                        by.push((*pid, its));
                    }
                }
                self.used.total_s += used.total_s;
                self.used.background_s += used.background_s;
                self.intervals.push_back(Interval { dt, used, by });
                interval = used;
            }
        } else if self.since_boot {
            for c in tree.cpu.values() {
                self.used.total_s += c.total_s;
                self.used.background_s += c.background_s;
            }
        }
        if let Some(trace) = &mut self.trace {
            trace.push(Mark { t, used: interval, springboard });
        }
        self.last = Some((t, tree));
        let window = self.rule.window.as_secs_f64();
        while self.intervals.len() > 1 && self.span() - self.intervals.front().map_or(0.0, |i| i.dt) >= window {
            self.intervals.pop_front();
        }
        springboard && self.full() && self.load().is_some_and(|l| l.quiet(&self.rule))
    }

    fn span(&self) -> f64 {
        self.intervals.iter().map(|i| i.dt).sum()
    }

    /// Whether the samples cover a whole window yet.
    fn full(&self) -> bool {
        self.span() >= self.rule.window.as_secs_f64()
    }

    /// The tree's CPU over the window so far.
    pub fn load(&self) -> Option<Load> {
        let span = self.span();
        (span > 0.0).then(|| {
            let total: f64 = self.intervals.iter().map(|i| i.used.total_s).sum();
            let background: f64 = self.intervals.iter().map(|i| i.used.background_s.min(i.used.total_s)).sum();
            Load { total_pct: 100.0 * total / span, background_pct: 100.0 * background / span }
        })
    }

    /// The `n` processes that used the most of the CPU the rule judges over the window so far,
    /// busiest first; those that used none are left out.
    pub fn busiest(&self, n: usize) -> Vec<Busy> {
        let span = self.span();
        if span <= 0.0 {
            return Vec::new();
        }
        let mut by: HashMap<i32, f64> = HashMap::new();
        for (pid, used) in self.intervals.iter().flat_map(|i| &i.by) {
            let judged = if self.rule.foreground { (used.total_s - used.background_s).max(0.0) } else { used.total_s };
            *by.entry(*pid).or_default() += judged;
        }
        let mut busy: Vec<(i32, f64)> = by.into_iter().filter(|(_, s)| *s > 0.0).collect();
        busy.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
        busy.truncate(n);
        busy.into_iter().map(|(pid, s)| Busy { pid, name: self.names.get(&pid).cloned(), cpu_pct: 100.0 * s / span }).collect()
    }

    /// The tree's CPU use over the window so far, percent of one core (all of it).
    pub fn cpu_pct(&self) -> Option<f64> {
        self.load().map(|l| l.total_pct)
    }

    /// CPU seconds the tree used over the whole wait (from the boot for [`Settler::since_boot`]),
    /// all of it and the background part: what the device cost the host until it settled. A
    /// process that started and exited between two samples is missed, so this is a floor.
    pub fn used(&self) -> Cpu {
        self.used
    }

    /// Processes in the last sample.
    pub fn procs(&self) -> usize {
        self.last.as_ref().map_or(0, |(_, t)| t.procs())
    }
}

/// One sample of a traced [`Settler`]: when it was taken, the CPU the tree used since the
/// previous one (none for the first), and whether SpringBoard was running.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Mark {
    pub t: f64,
    pub used: Cpu,
    pub springboard: bool,
}

/// What another rule would have answered over a traced wait (see [`replay`]).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Replay {
    /// When it would first have read settled (the trace's clock); `None`: not within the trace.
    pub settled_s: Option<f64>,
    /// When, after that, a whole window of its own length read busy again: a late burst the
    /// rule would have let through, a false settle. `None`: it held to the end of the trace.
    pub unsettled_s: Option<f64>,
}

/// `rule` replayed over `trace` (a [`Settler::traced`] wait's samples): where it would have
/// settled, and whether the device got busy again after that by its own measure. This is how a
/// shorter window is judged against the late bursts a real boot has (#2184): a trace taken with
/// the default rule replayed at 5 s says whether 5 s would have settled in a quiet gap. `open`
/// is when the wait could first answer (a boot's wait: once the boot and its profile returned;
/// 0 for one that may answer at once): it answers at the first quiet sample from then on, as the
/// live wait does, so `settled_s` is the settle time that window would have reported.
pub fn replay(trace: &[Mark], rule: Rule, open: f64) -> Replay {
    let mut s = Settler::new(rule);
    let mut acc = Cpu::default();
    let mut out = Replay::default();
    for m in trace {
        acc.total_s += m.used.total_s;
        acc.background_s += m.used.background_s;
        let quiet = s.push(m.t, Tree { cpu: [(1, acc)].into(), springboard: m.springboard, ..Tree::default() });
        match out.settled_s {
            None if quiet && m.t >= open => out.settled_s = Some(m.t),
            Some(_) if out.unsettled_s.is_none() && s.full() && !s.load().is_some_and(|l| l.quiet(&rule)) => {
                out.unsettled_s = Some(m.t);
            }
            _ => {}
        }
    }
    out
}

/// How often an iOS settle wait reads the device's process tree. A walk reads the host's process
/// table and the CPU of the device's few hundred processes (libproc, no spawn), so twice a second
/// costs little and a settle is reported within 0.5 s of the window going quiet instead of 1 s.
/// The window itself is unchanged: a late burst still has to leave a whole quiet window behind
/// it. A boot's wait samples from the boot call on, so the window can fill while the boot and the
/// profile run. An Android wait reads its tree over adb and keeps `Host`'s 1 s.
pub const IOS_SAMPLE_EVERY: Duration = Duration::from_millis(500);

/// How many devices `boot_many` boots at once by default on a host with `cpus` logical CPUs: a
/// boot storm keeps about four cores busy, so a quarter of the host's CPUs, at least 2.
pub fn default_concurrency(cpus: usize) -> usize {
    (cpus / 4).max(2)
}

/// How long a settle wait may take by default with `concurrent` devices booting at once: 600 s,
/// and 150 s per device beyond four. Measured settle times under load were 250-537 s per device
/// (docs/farm.md), and K storms at once make each one longer.
pub fn default_settle_timeout(concurrent: usize) -> Duration {
    Duration::from_secs(600.max(150 * concurrent as u64))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A host's processes as a table: pid → (ppid, CPU, name).
    #[derive(Default)]
    struct Fake {
        procs: HashMap<i32, (i32, Cpu, &'static str)>,
        lists: usize,
        cpu_reads: usize,
    }

    impl Fake {
        fn with(mut self, pid: i32, ppid: i32, total_s: f64, name: &'static str) -> Fake {
            self.procs.insert(pid, (ppid, Cpu { total_s, background_s: 0.0 }, name));
            self
        }
    }

    impl Procs for Fake {
        fn list(&mut self) -> Vec<Entry> {
            self.lists += 1;
            self.procs.iter().map(|(&pid, p)| Entry { pid, ppid: p.0, springboard: p.2 == "SpringBoard" }).collect()
        }
        fn cpu(&mut self, pid: i32) -> Option<Cpu> {
            self.cpu_reads += 1;
            self.procs.get(&pid).map(|p| p.1)
        }
        fn name(&mut self, pid: i32) -> Option<String> {
            self.procs.get(&pid).map(|p| p.2.to_string())
        }
    }

    /// The host: launchd, a device's launchd_sim (100) with SpringBoard (110) and its child, a
    /// second device (300), and a host app.
    fn host(sb_cpu: f64) -> Fake {
        Fake::default()
            .with(1, 0, 60.0, "launchd")
            .with(100, 1, 1.0, "launchd_sim")
            .with(110, 100, sb_cpu, "SpringBoard")
            .with(111, 110, 0.5, "child")
            .with(300, 1, 1.0, "launchd_sim")
            .with(310, 300, 9.0, "SpringBoard")
            .with(200, 1, 9.0, "Unrelated")
    }

    #[test]
    fn software_mode_raises_the_default_threshold_only() {
        let r = Rule::default();
        assert_eq!(r.for_software(false).cpu_pct, SOFTWARE_CPU_PCT);
        assert_eq!(r.for_software(true), r, "an explicit threshold stands");
        assert_eq!(Rule { cpu_pct: 90.0, ..r }.for_software(false).cpu_pct, 90.0);
        // The 44 % an idle guest read in #4389 is busy by the default and quiet by the software one.
        let load = Load { total_pct: 44.0, background_pct: 0.0 };
        assert!(!load.quiet(&r) && load.quiet(&r.for_software(false)));
    }

    #[test]
    fn a_device_tree_is_its_launchd_sim_and_descendants() {
        let mut h = host(2.0);
        let tree = tree(&mut h, 100).expect("booted");
        assert_eq!(tree.procs(), 3, "launchd_sim, SpringBoard and its child; not another device or a host app");
        assert!(tree.springboard);
        assert_eq!(tree.cpu[&110].total_s, 2.0);
        assert_eq!(super::tree(&mut h, 999), None, "no root: not booted");
    }

    #[test]
    fn a_walk_reads_only_its_own_devices_processes() {
        // 2000 host processes under launchd, one device of 3: the walk touches the device's 3.
        let mut h = host(2.0);
        for pid in 1000..3000 {
            h = h.with(pid, 1, 0.1, "host");
        }
        tree(&mut h, 100).expect("booted");
        assert_eq!((h.lists, h.cpu_reads), (1, 3), "one table, and the CPU of the tree's processes only");
    }

    #[test]
    fn a_process_that_exits_mid_walk_and_a_cycle_are_left_out() {
        let mut h = host(2.0);
        // A child listed but gone when its CPU is read, and a (bogus) self-parent.
        h.procs.insert(112, (110, Cpu::default(), "gone"));
        h.procs.insert(100, (100, Cpu { total_s: 1.0, background_s: 0.0 }, "launchd_sim"));
        struct Gone(Fake);
        impl Procs for Gone {
            fn list(&mut self) -> Vec<Entry> {
                self.0.list()
            }
            fn cpu(&mut self, pid: i32) -> Option<Cpu> {
                if pid == 112 { None } else { self.0.cpu(pid) }
            }
        }
        let t = tree(&mut Gone(h), 100).expect("booted");
        assert_eq!(t.procs(), 3);
        assert!(!t.cpu.contains_key(&112));
    }

    fn sample(sb_cpu: f64) -> Tree {
        tree(&mut host(sb_cpu), 100).expect("tree")
    }

    #[test]
    fn a_busy_device_is_not_settled_and_a_quiet_one_is_after_the_window() {
        let mut s = Settler::new(Rule { cpu_pct: 10.0, window: Duration::from_secs(3), ..Rule::default() });
        // 50 % for 3 s, then 2 % (0.02 s of CPU per second).
        let mut cpu = 0.0;
        let mut settled_at = None;
        for t in 0..12 {
            cpu += if t <= 3 { 0.5 } else { 0.02 };
            if s.push(f64::from(t), sample(cpu)) && settled_at.is_none() {
                settled_at = Some(t);
            }
        }
        // The window is quiet once it no longer contains the busy intervals (the last ends at 3 s).
        assert_eq!(settled_at, Some(6));
        assert!(s.cpu_pct().is_some_and(|p| (p - 2.0).abs() < 0.01), "{:?}", s.cpu_pct());
        assert_eq!(s.procs(), 3);
    }

    /// Samples every [`IOS_SAMPLE_EVERY`] from 0 to `until` s of a tree whose SpringBoard uses
    /// `pct(t)` % of a core at time `t`; the first time it reads settled.
    fn settles_at(rule: Rule, until: f64, pct: impl Fn(f64) -> f64) -> Option<f64> {
        let mut s = Settler::new(rule);
        let step = IOS_SAMPLE_EVERY.as_secs_f64();
        let (mut cpu, mut t) = (0.0, 0.0);
        while t <= until {
            if s.push(t, sample(cpu)) {
                return Some(t);
            }
            cpu += pct(t) / 100.0 * step;
            t += step;
        }
        None
    }

    #[test]
    fn half_second_samples_settle_within_half_a_second_of_the_window() {
        // A boot storm (400 %) for the first 4 s, then 2 %: the 10 s window is quiet from 14 s,
        // read at 14 s (a 1 s sampler could only say so on a whole second).
        let at = settles_at(Rule::default(), 40.0, |t| if t < 4.0 { 400.0 } else { 2.0 });
        assert_eq!(at, Some(14.0));
    }

    #[test]
    fn a_late_burst_after_a_quiet_gap_is_not_a_false_settle_at_half_second_samples() {
        // The late companion bursts of the 2026-11-24 settle investigation: busy for 2 s, quiet
        // for 5 s, a 1 s burst at 400 % from 7 s, quiet again. The default 10 s window never
        // reads settled before a whole window after the burst, however often it is sampled.
        let pct = |t: f64| if t < 2.0 || (7.0..8.0).contains(&t) { 400.0 } else { 1.0 };
        let at = settles_at(Rule::default(), 60.0, pct).expect("settles after the burst");
        assert_eq!(at, 18.0, "a whole window after the burst, and no later");
        // A 5 s window, the shorter one #112 asks to measure, would have settled in the gap.
        let short = Rule { window: Duration::from_secs(5), ..Rule::default() };
        assert_eq!(settles_at(short, 60.0, pct), Some(7.0), "the 5 s gap reads settled with a 5 s window");
    }

    /// A traced settler fed every [`IOS_SAMPLE_EVERY`] from 0 to `until` s by `pct(t)`, as
    /// [`settles_at`] feeds one: its trace.
    fn traced(rule: Rule, until: f64, pct: impl Fn(f64) -> f64) -> Vec<Mark> {
        let mut s = Settler::since_boot(rule).traced();
        let step = IOS_SAMPLE_EVERY.as_secs_f64();
        let (mut cpu, mut t) = (0.0, 0.0);
        while t <= until {
            s.push(t, sample(cpu));
            cpu += pct(t) / 100.0 * step;
            t += step;
        }
        s.trace().to_vec()
    }

    /// Busy for 2 s, quiet for 5 s, a 1 s burst at 400 % from 7 s, quiet again: #112's late burst.
    fn late_burst(t: f64) -> f64 {
        if t < 2.0 || (7.0..8.0).contains(&t) { 400.0 } else { 1.0 }
    }

    #[test]
    fn a_trace_keeps_each_interval_and_replays_to_the_settlers_own_answer() {
        let rule = Rule::default();
        let trace = traced(rule, 30.0, late_burst);
        assert_eq!(trace.len(), 61, "every sample from 0 to 30 s");
        assert_eq!(trace[0], Mark { t: 0.0, used: Cpu::default(), springboard: true }, "the first sample has no interval");
        assert!((trace[1].used.total_s - 2.0).abs() < 1e-9, "400 % over 0.5 s: {:?}", trace[1]);
        let used: f64 = trace.iter().map(|m| m.used.total_s).sum();
        assert!((used - (8.0 + 4.0 + 0.01 * 27.0)).abs() < 1e-6, "{used}");
        // Replayed at its own rule, the trace settles where the live settler did.
        let own = replay(&trace, rule, 0.0);
        assert_eq!(own.settled_s, settles_at(rule, 30.0, late_burst));
        assert_eq!(own, Replay { settled_s: Some(18.0), unsettled_s: None });
        assert!(Settler::new(rule).trace().is_empty(), "an untraced settler keeps nothing");
    }

    #[test]
    fn a_late_burst_after_a_quiet_stretch_is_a_false_settle_at_a_short_window() {
        // At 5 s the window reads quiet in the gap (7 s), then a whole 5 s window reads busy as the
        // burst lands (7.5 s): the false settle a shorter default must not make.
        let trace = traced(Rule::default(), 30.0, late_burst);
        let five = replay(&trace, Rule { window: Duration::from_secs(5), ..Rule::default() }, 0.0);
        assert_eq!(five, Replay { settled_s: Some(7.0), unsettled_s: Some(7.5) });
        // 10 s never reads quiet before the burst, and holds after it.
        assert_eq!(replay(&trace, Rule::default(), 0.0).unsettled_s, None);
        // A burst after a gap longer than the window can't be told from a new start: a 5 s window
        // whose gap was 6 s settles in it too, and the replay says it came undone.
        let late = traced(Rule::default(), 30.0, |t| if t < 2.0 || (8.0..9.0).contains(&t) { 400.0 } else { 1.0 });
        let r = replay(&late, Rule { window: Duration::from_secs(5), ..Rule::default() }, 0.0);
        assert_eq!(r.settled_s, Some(7.0));
        assert_eq!(r.unsettled_s, Some(8.5));
    }

    #[test]
    fn a_replay_answers_no_earlier_than_its_wait_could() {
        // Quiet from 2 s: a 5 s window reads quiet at 7 s, but a wait whose boot returned at 9 s
        // answers at 9 s; one that opened at 7.2 s answers at the next sample.
        let quiet = traced(Rule::default(), 30.0, |t| if t < 2.0 { 400.0 } else { 1.0 });
        let five = Rule { window: Duration::from_secs(5), ..Rule::default() };
        assert_eq!(replay(&quiet, five, 9.0), Replay { settled_s: Some(9.0), unsettled_s: None });
        assert_eq!(replay(&quiet, five, 7.2).settled_s, Some(7.5));
        // #112's late burst lands while the boot still runs: the wait opening at 9 s sees it in
        // its window and waits it out, so there is no false settle to count.
        let late = traced(Rule::default(), 30.0, late_burst);
        assert_eq!(replay(&late, five, 9.0), Replay { settled_s: Some(13.0), unsettled_s: None });
        assert_eq!(replay(&late, five, 0.0), Replay { settled_s: Some(7.0), unsettled_s: Some(7.5) });
    }

    #[test]
    fn a_quiet_trace_replays_settled_and_holding_at_every_window() {
        let trace = traced(Rule::default(), 30.0, |t| if t < 2.0 { 400.0 } else { 1.0 });
        for (w, at) in [(3, 5.0), (5, 7.0), (10, 12.0)] {
            let r = replay(&trace, Rule { window: Duration::from_secs(w), ..Rule::default() }, 0.0);
            assert_eq!(r, Replay { settled_s: Some(at), unsettled_s: None }, "{w} s");
        }
        // No SpringBoard in the trace: never settled.
        let mut gone = trace.clone();
        gone.iter_mut().for_each(|m| m.springboard = false);
        assert_eq!(replay(&gone, Rule::default(), 0.0), Replay::default());
        assert_eq!(replay(&[], Rule::default(), 0.0), Replay::default());
    }

    #[test]
    fn exiting_processes_dont_make_a_tree_look_quiet() {
        let mut s = Settler::new(Rule { cpu_pct: 10.0, window: Duration::from_secs(2), ..Rule::default() });
        let busy = |t: f64| {
            let mut tree = sample(1.0);
            // A short-lived process each second that used 0.5 s and then is gone.
            tree.cpu.insert(1000 + t as i32, Cpu { total_s: 0.5, background_s: 0.0 });
            tree
        };
        for t in 0..6 {
            assert!(!s.push(f64::from(t), busy(f64::from(t))), "t={t}");
        }
        assert!(s.cpu_pct().is_some_and(|p| p >= 49.0), "{:?}", s.cpu_pct());
    }

    #[test]
    fn no_springboard_is_never_settled() {
        let mut s = Settler::new(Rule { cpu_pct: 10.0, window: Duration::from_secs(1), ..Rule::default() });
        let mut quiet = sample(1.0);
        quiet.springboard = false;
        for t in 0..5 {
            assert!(!s.push(f64::from(t), quiet.clone()));
        }
        assert!(s.push(5.0, sample(1.0)), "SpringBoard up and quiet");
    }

    #[test]
    fn the_busiest_processes_are_named_by_the_cpu_the_rule_judges() {
        // Over 10 s: diagnosticd 4 s, apsd 2 s, a background indexer 6 s (0.5 s of it not
        // background), and a helper that used 1 s and exited.
        let at = |t: f64| {
            let mut h =
                host(0.0).with(120, 100, 0.4 * t, "diagnosticd").with(121, 100, 0.2 * t, "apsd").with(122, 100, 0.6 * t, "mds_stores");
            if let Some(p) = h.procs.get_mut(&122) {
                p.1.background_s = 0.55 * t;
            }
            if t < 5.0 { h.with(123, 100, 0.25 * t, "helper") } else { h }
        };
        let run = |rule| {
            let mut s = Settler::new(rule);
            for t in 0..=10 {
                s.push(f64::from(t), tree(&mut at(f64::from(t)), 100).expect("tree"));
            }
            s
        };
        let rows = |s: &Settler, n| -> Vec<(i32, String, f64)> {
            s.busiest(n).into_iter().map(|b| (b.pid, b.name.unwrap_or_default(), b.cpu_pct.round())).collect()
        };
        let s = run(Rule::default());
        assert_eq!(
            rows(&s, 3),
            [(120, "diagnosticd".into(), 40.0), (121, "apsd".into(), 20.0), (123, "helper".into(), 10.0)],
            "foreground only, the exited helper still named"
        );
        assert_eq!(rows(&s, 9).len(), 4, "the idle ones are left out");
        let all = run(Rule { foreground: false, ..Rule::default() });
        assert_eq!(rows(&all, 1), [(122, "mds_stores".into(), 60.0)]);
        assert!(Settler::new(Rule::default()).busiest(3).is_empty(), "no samples");
    }

    /// A tree whose one daemon (pid 120) has used `fg` s of CPU at normal QoS and `bg` s at
    /// background QoS.
    fn split(fg: f64, bg: f64) -> Tree {
        let mut tree = sample(1.0);
        tree.cpu.insert(120, Cpu { total_s: fg + bg, background_s: bg });
        tree
    }

    /// Feeds a device that runs 5 % foreground and 40 % background for 20 s.
    fn background_heavy(rule: Rule) -> (Option<u32>, Settler) {
        let mut s = Settler::new(rule);
        let mut settled_at = None;
        for t in 0..20 {
            let t = f64::from(t);
            if s.push(t, split(0.05 * t, 0.4 * t)) && settled_at.is_none() {
                settled_at = Some(t as u32);
            }
        }
        (settled_at, s)
    }

    #[test]
    fn background_cpu_is_reported_apart_and_judged_only_when_asked() {
        let window = Duration::from_secs(3);
        let (all, s) = background_heavy(Rule { cpu_pct: 10.0, window, foreground: false });
        assert_eq!(all, None, "judged on all CPU, background work keeps the device unsettled");
        let load = s.load().expect("load");
        assert!((load.total_pct - 45.0).abs() < 0.01, "{load:?}");
        assert!((load.background_pct - 40.0).abs() < 0.01, "{load:?}");
        assert!((load.foreground_pct() - 5.0).abs() < 0.01, "{load:?}");
        let (fg, s) = background_heavy(Rule { cpu_pct: 10.0, window, foreground: true });
        assert_eq!(fg, Some(3), "only background work left: settled once the window is full");
        assert!(s.cpu_pct().is_some_and(|p| (p - 45.0).abs() < 0.01), "cpu_pct still reports all of it");
    }

    #[test]
    fn foreground_judging_still_waits_out_foreground_work() {
        let rule = Rule { cpu_pct: 10.0, window: Duration::from_secs(2), foreground: true };
        let mut s = Settler::new(rule);
        let (mut fg, mut bg) = (0.0, 0.0);
        let mut settled_at = None;
        for t in 0..10 {
            // 60 % foreground until 4 s, then 1 %; background 30 % throughout.
            fg += if t <= 4 { 0.6 } else { 0.01 };
            bg += 0.3;
            if s.push(f64::from(t), split(fg, bg)) && settled_at.is_none() {
                settled_at = Some(t);
            }
        }
        assert_eq!(settled_at, Some(6));
    }

    #[test]
    fn a_load_is_judged_by_the_rule() {
        let load = Load { total_pct: 30.0, background_pct: 25.0 };
        let all = Rule { foreground: false, ..Rule::default() };
        let fg = Rule::default();
        assert_eq!(load.judged_pct(&all), 30.0);
        assert_eq!(load.judged_pct(&fg), 5.0);
        assert!(!load.quiet(&all) && load.quiet(&fg));
        // Background never exceeds the total: a foreground figure is never negative.
        assert_eq!(Load { total_pct: 1.0, background_pct: 2.0 }.foreground_pct(), 0.0);
        assert!(Rule::default().foreground, "the default judges foreground CPU");
    }

    #[test]
    fn a_wait_reports_the_cpu_seconds_used_since_the_boot_or_its_first_sample() {
        // The tree has used 3.5 s by the first sample (launchd_sim 1, SpringBoard 2, child 0.5),
        // then SpringBoard 1 s a second for 4 s, half of it at background QoS.
        let feed = |mut s: Settler| {
            for t in 0..5 {
                let mut tree = sample(2.0 + f64::from(t));
                tree.cpu.insert(110, Cpu { total_s: 2.0 + f64::from(t), background_s: 0.5 * f64::from(t) });
                s.push(f64::from(t), tree);
            }
            s.used()
        };
        let rule = Rule { cpu_pct: 10.0, window: Duration::from_secs(2), ..Rule::default() };
        assert_eq!(feed(Settler::new(rule)), Cpu { total_s: 4.0, background_s: 2.0 }, "from the first sample");
        assert_eq!(feed(Settler::since_boot(rule)), Cpu { total_s: 7.5, background_s: 2.0 }, "the boot's CPU before it too");
    }

    #[test]
    fn the_settle_timeout_covers_loaded_hosts_and_grows_with_k() {
        assert_eq!(default_settle_timeout(1), Duration::from_secs(600));
        assert_eq!(default_settle_timeout(4), Duration::from_secs(600));
        assert_eq!(default_settle_timeout(8), Duration::from_secs(1200));
    }

    #[test]
    fn concurrency_defaults_to_a_quarter_of_the_cpus() {
        assert_eq!(default_concurrency(16), 4);
        assert_eq!(default_concurrency(4), 2);
        assert_eq!(default_concurrency(1), 2);
        assert_eq!(default_concurrency(64), 16);
    }
}
