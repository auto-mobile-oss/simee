//! One walk of the host's process table per sampler tick, shared by per-device usage
//! ([`crate::usage`]) and hogs ([`crate::hogs`]): libproc's table (pid, parent, short name), one
//! `proc_pid_rusage` per process this user may read, and the arguments of the few processes that
//! name a device (read once per process).
//!
//! Without root, `proc_pid_rusage` refuses other users' processes (root's daemons among them):
//! a pid that refused is remembered with its parent, name and unique id and not asked again
//! until it leaves the table, so the walk makes no failing call per such process per second.
//! Their CPU is read per launchd job instead: the kernel bills each job's processes to one
//! resource coalition and reports its CPU to any user ([`charge_jobs`]). Measured on macOS 26
//! as a normal user: `proc_pid_rusage`, `proc_pidinfo`'s task flavors, `task_name_for_pid`
//! and `processor_set_tasks` refuse a root process, and `sysctl kern.proc`'s `p_cpticks`,
//! `p_pctcpu` and `p_rtime` read 0 (`ps` and `top` see it because they are setuid root);
//! `proc_pidinfo`'s unique-id and coalition flavors and the coalition's resource usage answer.

use std::collections::HashMap;

use crate::usage::{Counters, Name, Proc};

/// One pass over the host's processes.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Walk {
    /// Monotonic nanoseconds (the clock start times are on).
    pub at_ns: u64,
    /// Seconds since the Unix epoch.
    pub wall_s: u64,
    /// The table, with the arguments of the processes that name a device.
    pub procs: Vec<Proc>,
    /// What was read of `procs[i]`.
    pub info: Vec<Info>,
    /// The host's CPU ticks (user, system, idle, nice).
    pub host_ticks: Option<[u32; 4]>,
}

/// What a walk read of one process.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Info {
    /// Its identity with the pid: the start time where its usage was read, else its unique id.
    pub start: u64,
    /// Its own counters; `None` when this user may not read them.
    pub counters: Option<Counters>,
    /// Its resource coalition (launchd job), read for the processes whose counters were refused.
    pub job: Option<u64>,
    /// CPU time, nanoseconds: its own, or its job's when it stands for a job ([`charge_jobs`]).
    pub cpu_ns: Option<u64>,
    /// `cpu_ns` is its job's, not its own.
    pub by_job: bool,
}

impl Walk {
    /// Processes whose CPU time could be read neither from them nor from their job.
    pub fn unreadable(&self) -> usize {
        self.info.iter().filter(|i| i.counters.is_none() && i.job.is_none()).count()
    }

    /// Jobs (resource coalitions) whose CPU time stands for processes this user may not read.
    pub fn jobs(&self) -> usize {
        self.info.iter().filter(|i| i.by_job).count()
    }
}

/// A process that refused `proc_pid_rusage`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Refusal {
    pub ppid: i32,
    pub name: Name,
    /// Its unique id ([`Info::start`]); 0 when that couldn't be read either.
    pub unique: u64,
    pub job: Option<u64>,
    /// The walk it was last in.
    seen: u64,
}

/// The pids that refused `proc_pid_rusage`, kept while they stay in the table.
#[derive(Default)]
pub struct Refused {
    by_pid: HashMap<i32, Refusal>,
    walk: u64,
}

impl Refused {
    /// Starts a walk: the pids not seen in it are forgotten at [`Refused::end`].
    pub fn begin(&mut self) {
        self.walk += 1;
    }

    /// `pid`'s refusal when it is still the same process: the same parent and name (a pid reused
    /// for another process is asked again; macOS hands pids out in sequence, so one isn't reused
    /// between two walks a second apart short of ~100,000 spawns).
    pub fn get(&mut self, pid: i32, ppid: i32, name: Name) -> Option<Refusal> {
        let walk = self.walk;
        let r = self.by_pid.get_mut(&pid)?;
        if r.ppid != ppid || r.name != name {
            self.by_pid.remove(&pid);
            return None;
        }
        r.seen = walk;
        Some(*r)
    }

    pub fn insert(&mut self, pid: i32, ppid: i32, name: Name, unique: u64, job: Option<u64>) -> Refusal {
        let r = Refusal { ppid, name, unique, job, seen: self.walk };
        self.by_pid.insert(pid, r);
        r
    }

    /// Ends a walk: forgets the pids that left the table.
    pub fn end(&mut self) {
        let walk = self.walk;
        self.by_pid.retain(|_, r| r.seen == walk);
    }

    pub fn len(&self) -> usize {
        self.by_pid.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_pid.is_empty()
    }
}

/// Charges each launchd job's CPU (`job_cpu_ns(job)`, read once per job) to one of its processes
/// whose own counters were refused: its eldest child of launchd (pid 1), else its eldest, by
/// unique id. The others in the job get no CPU, so a job is never counted twice. A job any
/// readable process belongs to isn't known here; the processes this user may read are its own,
/// which launchd never puts in a root daemon's job.
pub fn charge_jobs(procs: &[Proc], info: &mut [Info], mut job_cpu_ns: impl FnMut(u64) -> Option<u64>) {
    let mut lead: HashMap<u64, usize> = HashMap::new();
    let rank = |i: usize| (procs[i].ppid != 1, info[i].start, procs[i].pid);
    for (i, inf) in info.iter().enumerate().take(procs.len()) {
        let (None, Some(job)) = (inf.counters, inf.job) else { continue };
        match lead.get(&job) {
            Some(&l) if rank(l) <= rank(i) => {}
            _ => {
                lead.insert(job, i);
            }
        }
    }
    for (job, i) in lead {
        if let Some(cpu) = job_cpu_ns(job) {
            info[i].cpu_ns = Some(cpu);
            info[i].by_job = true;
        }
    }
}

/// Walks the host's table (macOS: libproc, through `sim-coresim`).
#[derive(Default)]
pub struct Walker {
    /// The arguments, executable and app label of the processes that name a device or run under
    /// a simulator, by pid with their start time, so a process's are read once.
    #[cfg(target_os = "macos")]
    argv: HashMap<i32, (u64, Vec<String>, String, Option<String>)>,
    refused: Refused,
}

impl Walker {
    /// Pids remembered as refusing `proc_pid_rusage`.
    pub fn refused(&self) -> usize {
        self.refused.len()
    }

    /// One walk; `None` where the host's table can't be read this way (not macOS).
    #[cfg(target_os = "macos")]
    pub fn walk(&mut self) -> Option<Walk> {
        use std::time::{SystemTime, UNIX_EPOCH};

        use sim_coresim::procs;
        let at_ns = procs::now_ns();
        let wall_s = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let table = procs::list();
        // A simulator's own children are read for the app label they were started under (#666).
        let simulators: Vec<i32> = table.iter().filter(|r| r.name() == "launchd_sim").map(|r| r.pid).collect();
        let (mut procs_out, mut info) = (Vec::with_capacity(table.len()), Vec::with_capacity(table.len()));
        let mut kept = Vec::new();
        self.refused.begin();
        for row in &table {
            let name = Name::new(row.name());
            let mut inf = Info::default();
            if let Some(r) = self.refused.get(row.pid, row.ppid, name) {
                (inf.start, inf.job) = (r.unique, r.job);
            } else if let Some(u) = procs::usage(row.pid) {
                let c = counters_of(u);
                (inf.start, inf.counters, inf.cpu_ns) = (c.start_ns, Some(c), Some(c.cpu_ns));
            } else if procs::proc(row.pid).is_some() {
                // Still there, so refused, not exited. The kernel (pid 0) and launchd (pid 1) are
                // no launchd job: theirs is the system's own coalition, which bills more than them.
                let job = if row.pid > 1 { procs::coalition(row.pid) } else { None };
                let r = self.refused.insert(row.pid, row.ppid, name, procs::unique_id(row.pid).unwrap_or(0), job);
                (inf.start, inf.job) = (r.unique, r.job);
            }
            let (mut argv, mut exe, mut app) = (Vec::new(), String::new(), None);
            let device_child = simulators.contains(&row.ppid);
            if let Some(c) = inf.counters
                && (crate::usage::wants_argv(&name) || device_child)
            {
                (argv, exe, app) = match self.argv.get(&row.pid) {
                    Some((start, a, e, app)) if *start == c.start_ns => (a.clone(), e.clone(), app.clone()),
                    _ => {
                        let b = procs::procargs(row.pid);
                        // Only the processes that name a device keep their arguments.
                        let (a, e) = if crate::usage::wants_argv(&name) {
                            (
                                b.as_deref().map(crate::usage::argv_from_procargs).unwrap_or_default(),
                                b.as_deref().map(crate::usage::exe_from_procargs).unwrap_or_default(),
                            )
                        } else {
                            (Vec::new(), String::new())
                        };
                        let app = b.as_deref().filter(|_| device_child).and_then(sim_core::app_usage::app_of_procargs);
                        self.argv.insert(row.pid, (c.start_ns, a.clone(), e.clone(), app.clone()));
                        (a, e, app)
                    }
                };
                kept.push(row.pid);
            }
            procs_out.push(Proc { pid: row.pid, ppid: row.ppid, name, argv, exe, app });
            info.push(inf);
        }
        self.refused.end();
        self.argv.retain(|pid, _| kept.contains(pid));
        charge_jobs(&procs_out, &mut info, |job| procs::coalition_usage(job).map(|c| c.cpu_ns));
        Some(Walk { at_ns, wall_s, procs: procs_out, info, host_ticks: sim_coresim::host::cpu_ticks() })
    }

    /// One walk; `None` where the host's table can't be read this way (not macOS).
    #[cfg(not(target_os = "macos"))]
    pub fn walk(&mut self) -> Option<Walk> {
        None
    }
}

#[cfg(target_os = "macos")]
fn counters_of(u: sim_coresim::procs::Usage) -> Counters {
    Counters {
        start_ns: u.start_ns,
        cpu_ns: u.cpu_ns,
        child_cpu_ns: u.reaped_children_cpu_ns,
        resident_bytes: u.resident_bytes,
        footprint_bytes: u.footprint_bytes,
        disk_read_bytes: u.disk_read_bytes,
        disk_written_bytes: u.disk_written_bytes,
        energy_nj: u.energy_nj,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(pid: i32, ppid: i32, name: &str) -> Proc {
        Proc { pid, ppid, name: name.into(), ..Proc::default() }
    }

    #[test]
    fn a_refused_pid_is_remembered_until_it_leaves_the_table() {
        let mut r = Refused::default();
        let bt = Name::new("bluetoothd");
        r.begin();
        assert_eq!(r.get(640, 1, bt), None, "never asked yet");
        r.insert(640, 1, bt, 9001, Some(345));
        r.end();
        for _ in 0..3 {
            r.begin();
            let got = r.get(640, 1, bt).expect("not asked again while it runs");
            assert_eq!((got.unique, got.job), (9001, Some(345)));
            r.end();
        }
        // A walk it isn't in: forgotten, so a new process on that pid is asked.
        r.begin();
        r.end();
        assert!(r.is_empty());
        r.begin();
        assert_eq!(r.get(640, 1, bt), None);
    }

    #[test]
    fn a_reused_pid_is_asked_again() {
        let mut r = Refused::default();
        r.begin();
        r.insert(700, 1, Name::new("mds"), 1, None);
        r.end();
        r.begin();
        assert_eq!(r.get(700, 4242, Name::new("cc")), None, "another parent and name: another process");
        assert!(r.is_empty(), "and the old refusal is dropped");
        r.insert(700, 1, Name::new("mds"), 2, None);
        assert_eq!(r.get(700, 1, Name::new("mds_stores")), None, "another name alone");
    }

    #[test]
    fn a_job_is_charged_once_to_its_eldest_launchd_child() {
        let procs = [p(605, 1, "mds"), p(700, 605, "mdworker"), p(650, 1, "mds_stores"), p(640, 1, "bluetoothd"), p(900, 1, "mine")];
        let refused = |start, job| Info { start, job: Some(job), ..Info::default() };
        let mut info = [
            refused(20, 275),
            refused(10, 275), // the eldest, but not launchd's child
            refused(30, 275),
            refused(15, 345),
            Info { start: 5, counters: Some(Counters { cpu_ns: 7, ..Counters::default() }), cpu_ns: Some(7), ..Info::default() },
        ];
        let mut asked = Vec::new();
        charge_jobs(&procs, &mut info, |job| {
            asked.push(job);
            (job == 275).then_some(4_000)
        });
        asked.sort();
        assert_eq!(asked, [275, 345], "one read per job");
        let charged: Vec<(i32, Option<u64>, bool)> = procs.iter().zip(&info).map(|(p, i)| (p.pid, i.cpu_ns, i.by_job)).collect();
        assert_eq!(
            charged,
            [(605, Some(4_000), true), (700, None, false), (650, None, false), (640, None, false), (900, Some(7), false)],
            "mds stands for its job; bluetoothd's job couldn't be read; a readable process keeps its own"
        );
        let w = Walk { procs: procs.to_vec(), info: info.to_vec(), ..Walk::default() };
        assert_eq!((w.jobs(), w.unreadable()), (1, 0));
    }

    #[test]
    fn names_are_inline_and_cut_on_a_character_boundary() {
        assert_eq!(Name::new("WirelessRadioManagerd"), "WirelessRadioManagerd");
        let long = "é".repeat(20);
        let n = Name::new(&long);
        assert_eq!(n.len(), 30, "31 bytes would split a character");
        assert!(long.starts_with(n.as_str()));
        let mut m: HashMap<Name, u8> = HashMap::new();
        m.insert(Name::new("mds"), 1);
        assert_eq!(m.get("mds"), Some(&1), "looked up by its text");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_live_walk_remembers_refusals_and_reads_root_jobs() {
        let mut w = Walker::default();
        let a = w.walk().expect("libproc");
        let me = std::process::id() as i32;
        let i = a.procs.iter().position(|p| p.pid == me).expect("this test process");
        assert!(a.info[i].counters.is_some());
        let refused = w.refused();
        let b = w.walk().expect("libproc");
        assert!(w.refused().abs_diff(refused) < refused / 4 + 10, "{refused} then {}", w.refused());
        // Not root: launchd's root daemons refuse, and their jobs stand for them.
        if rustix::process::geteuid().is_root() {
            return;
        }
        assert!(refused > 0);
        assert!(b.jobs() > 0, "no root daemon's job was read");
    }
}
