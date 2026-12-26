//! Host processes that starve the devices without belonging to one: a daemon that spins at a
//! fraction of a core or more, and a daemon that crashes and restarts in a loop.
//!
//! The classification is pure. A [`Table`] is one pass over the host's processes (pid, name, start
//! time, CPU time) with the processes of simee's devices and of simee itself already removed; the
//! [`Tracker`] keeps the last minute of them and says which processes are hogs. The sampler feeds
//! it from its 1 s ring, so a call to `host` never sleeps.
//!
//! A process is a hog when it
//! - stays at or over [`CPU_PCT`] of one core in each third of the last [`WINDOW_S`] seconds (a
//!   burst that ends inside the window fails the third it is absent from), or
//! - is a daemon (its parent is the init system, pid 1: launchd or systemd, which is what restarts
//!   a crashed one) and a singleton by name (one instance at a time) that was replaced by a new pid
//!   or start time at least [`MIN_RESPAWNS`] times in the last [`RESPAWN_WINDOW_S`] seconds, at
//!   [`RESPAWNS_PER_MIN`] or more per minute, the latest inside [`RESPAWN_FRESH_S`] seconds.
//!
//! Limits: a process that starts and exits between two 1 s samples is never seen, so a crash loop
//! faster than the sampling interval reads as no respawns; names are matched as the kernel keeps
//! them (Linux `comm`, 15 bytes; macOS `p_comm`, 16). Linux reads `/proc/<pid>/stat`; macOS reads
//! libproc's table and one `proc_pid_rusage` per process, and for another user's daemon its
//! coalition's CPU time (all through `sim-coresim`, no fork). A process whose CPU time this user may
//! read neither way is judged by respawns only. Windows reports none ([`AVAILABLE`]).

use std::collections::{HashMap, VecDeque};

use serde::Serialize;

use crate::usage::{self, Proc};

/// Whether this host's processes can be read for hogs.
pub const AVAILABLE: bool = cfg!(any(target_os = "linux", target_os = "macos"));

/// Why `host` reports no hogs where [`AVAILABLE`] is false.
pub const UNAVAILABLE: &str = "hogs read /proc (Linux) or libproc (macOS), which this host has neither of";

/// The CPU, as a percent of one core, a process must hold in each third of [`WINDOW_S`].
pub const CPU_PCT: f64 = 30.0;
/// The window a CPU hog must span.
pub const WINDOW_S: u64 = 30;
/// The window respawns are counted in.
pub const RESPAWN_WINDOW_S: u64 = 60;
/// Respawns per minute at which a daemon is a hog.
pub const RESPAWNS_PER_MIN: f64 = 4.0;
/// Fewest respawns in the window that make a hog (one restart is a restart, not a loop).
pub const MIN_RESPAWNS: usize = 3;
/// The newest respawn must be this recent, so a loop that stopped is not reported.
pub const RESPAWN_FRESH_S: u64 = 20;

const NS: u64 = 1_000_000_000;

/// One process.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub proc: Proc,
    /// When it started, in the host's own unit (it only has to differ for a reused pid).
    pub start: u64,
    /// CPU time used so far (user and system), nanoseconds; `None` when this user may not read it
    /// (macOS: another user's process that shares its coalition), so it is judged by respawns only.
    pub cpu_ns: Option<u64>,
}

/// One pass over the host's processes, devices excluded.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Table {
    /// Monotonic nanoseconds.
    pub at_ns: u64,
    /// Seconds since the Unix epoch, for `since`.
    pub wall_s: u64,
    rows: Vec<Row>,
}

impl Table {
    /// Host processes (devices excluded) whose CPU time this user may not read.
    pub fn unreadable(&self) -> usize {
        self.rows.iter().filter(|r| r.cpu_ns.is_none()).count()
    }
}

impl Table {
    /// Builds a table from every process, dropping the ones that belong to a device or to simee
    /// ([`usage::attribute`]'s rules), and the descendants of either.
    pub fn new(at_ns: u64, wall_s: u64, rows: Vec<Row>) -> Table {
        let procs: Vec<Proc> = rows.iter().map(|r| r.proc.clone()).collect();
        Table::outside(at_ns, wall_s, rows, &usage::attribute(&procs))
    }

    /// [`Table::new`] with the devices' processes and simee's already told apart.
    pub(crate) fn outside(at_ns: u64, wall_s: u64, rows: Vec<Row>, owned: &usage::Attribution) -> Table {
        let skip: std::collections::HashSet<i32> =
            owned.devices.iter().flat_map(|g| g.pids.iter()).chain(owned.simee.iter()).copied().collect();
        Table { at_ns, wall_s, rows: rows.into_iter().filter(|r| !skip.contains(&r.proc.pid)).collect() }
    }

    pub fn rows(&self) -> &[Row] {
        &self.rows
    }
}

/// A process as [`leaders`] sees it.
#[cfg(any(target_os = "macos", test))]
#[derive(Clone, Copy, Debug)]
pub(crate) struct Member {
    pub pid: i32,
    pub ppid: i32,
    pub coalition: u64,
    /// This user may read its CPU time.
    pub readable: bool,
}

/// The process each coalition's CPU time is reported under: the kernel tells any user how much a
/// coalition used, and launchd starts each daemon in its own, so this is what a root daemon's CPU
/// time is read from. The leader is the one launchd started, else the lowest pid. A coalition with
/// a readable process in it (a terminal with a `sudo` command) has none: its total would count that
/// process twice.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn leaders(members: impl IntoIterator<Item = Member>) -> HashMap<u64, i32> {
    let mut found: HashMap<u64, Option<(bool, i32)>> = HashMap::new();
    for m in members {
        let lead = found.entry(m.coalition).or_insert(Some((m.ppid != 1, m.pid)));
        *lead = lead.filter(|_| !m.readable).map(|l| l.min((m.ppid != 1, m.pid)));
    }
    found.into_iter().filter_map(|(id, lead)| Some((id, lead?.1))).collect()
}

/// A host process that is starving the devices.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Hog {
    pub process: String,
    pub pid: i32,
    /// Percent of one core over the last [`WINDOW_S`] seconds (or as long as it has been seen);
    /// absent when this user may not read its CPU time. On macOS another user's daemon counts with
    /// the processes it started, whose time the kernel gives as one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cpu_pct: Option<f64>,
    /// 0 when the process isn't respawning.
    pub respawns_per_min: f64,
    /// Unix seconds when it was first reported.
    pub since: u64,
    /// What a known offender is and the usual fix.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<&'static str>,
}

impl Hog {
    /// Why it is reported: spinning, respawning, or both.
    pub fn why(&self) -> String {
        let cpu = self.cpu_pct.unwrap_or_default();
        let spin = format!("{} (pid {}) is using {cpu:.0}% of a core", self.process, self.pid);
        let loop_ = format!("{} is respawning {:.0} times a minute", self.process, self.respawns_per_min);
        match (self.respawns_per_min > 0.0, cpu >= CPU_PCT) {
            (true, true) => format!("{loop_} and {spin}"),
            (true, false) => loop_,
            _ => spin,
        }
    }
}

/// The OS a hint is written for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Os {
    Linux,
    MacOs,
}

/// The OS this build runs on (hogs are read on Linux and macOS, so any other host shows none), whose hints [`hint_for`] gives.
pub const HOST_OS: Os = if cfg!(target_os = "macos") { Os::MacOs } else { Os::Linux };

/// A known offender: the names it runs as and the fix for each OS (`None`: no safe command there,
/// so the process is reported with no hint and doesn't hold the verdict).
struct Known {
    names: &'static [&'static str],
    linux: Option<&'static str>,
    macos: Option<&'static str>,
}

/// The hint table. A name that means something else on another OS gets `None` there: `mds` is
/// Spotlight on macOS and nothing simee knows on Linux. A `linux` hint names only `systemctl`
/// commands, a `macos` hint only macOS tools (`launchctl`, `mdutil`).
const KNOWN: &[Known] = &[
    Known {
        names: &["bluetoothd"],
        linux: Some(
            "bluetoothd crash-looping: it restarts when its controller doesn't answer. \
            Fix (admin): `sudo systemctl disable --now bluetooth.service` if the host doesn't need Bluetooth, \
            or read `journalctl -u bluetooth.service` for why it fails; simee can't stop a system service without root.",
        ),
        macos: Some(
            "bluetoothd crash-looping: it restarts when no Bluetooth controller answers. \
            Fix (admin): `sudo launchctl bootout system/com.apple.bluetoothd`, or run the host with Bluetooth on; \
            simee can't unload a system daemon without root.",
        ),
    },
    Known {
        names: &["WirelessRadioManagerd"],
        linux: None,
        macos: Some(
            "WirelessRadioManagerd spinning: it follows radio state changes. \
            Fix (admin): turn Wi-Fi and Bluetooth off in System Settings if the host doesn't need them, or reboot; \
            simee can't unload a system daemon without root.",
        ),
    },
    Known {
        names: &["mds", "mds_stores", "mdworker", "mdworker_shared"],
        linux: None,
        macos: Some(
            "Spotlight (mds/mdworker) indexing, often of a device's data directory. \
            Fix (admin): turn indexing off for that volume with `sudo mdutil -i off <volume>`; \
            simee can't change it without root.",
        ),
    },
];

/// The hint for a known offender on this host's OS.
pub fn hint_for(name: &str) -> Option<&'static str> {
    hint_for_os(HOST_OS, name)
}

/// The hint for a known offender on `os`. `name` may be cut at the kernel's name limit (macOS
/// keeps 16 bytes, Linux 15), so a long name matches by prefix.
pub fn hint_for_os(os: Os, name: &str) -> Option<&'static str> {
    let is = |known: &str| name == known || (name.len() >= 15 && known.starts_with(name));
    let k = KNOWN.iter().find(|k| k.names.iter().any(|n| is(n)))?;
    match os {
        Os::Linux => k.linux,
        Os::MacOs => k.macos,
    }
}

/// A process's identity: a pid names one process only with its start time.
type Key = (i32, u64);

struct Hist {
    name: String,
    /// (monotonic ns, cpu ns), oldest first.
    samples: VecDeque<(u64, u64)>,
}

struct Single {
    key: Key,
    seen_ns: u64,
}

/// Classifies hogs over the tables it is fed. It forgets nothing a [`Table`] can't tell it: a
/// restart (the sampler parked) starts a new one.
#[derive(Default)]
pub struct Tracker {
    hist: HashMap<Key, Hist>,
    singles: HashMap<String, Single>,
    /// Monotonic times of each daemon's replacements.
    respawns: HashMap<String, VecDeque<u64>>,
    since: HashMap<String, u64>,
    hogs: Vec<Hog>,
    tables: u64,
    unreadable: usize,
}

impl Tracker {
    pub fn new() -> Tracker {
        Tracker::default()
    }

    /// Tables taken in so far.
    pub fn tables(&self) -> u64 {
        self.tables
    }

    /// Host processes whose CPU time the last table couldn't read (judged by respawns only).
    pub fn unreadable(&self) -> usize {
        self.unreadable
    }

    /// The hogs as of the last table, worst first.
    pub fn hogs(&self) -> &[Hog] {
        &self.hogs
    }

    pub fn update(&mut self, t: &Table) {
        self.tables += 1;
        self.unreadable = t.unreadable();
        self.track_cpu(t);
        self.track_respawns(t);
        self.classify(t);
    }

    fn track_cpu(&mut self, t: &Table) {
        let keep_from = t.at_ns.saturating_sub((WINDOW_S + 2) * NS);
        let mut live: std::collections::HashSet<Key> = std::collections::HashSet::new();
        for r in &t.rows {
            let Some(cpu_ns) = r.cpu_ns else { continue };
            let key = (r.proc.pid, r.start);
            live.insert(key);
            let h = self.hist.entry(key).or_insert_with(|| Hist { name: r.proc.name.clone(), samples: VecDeque::new() });
            if h.samples.back().is_some_and(|&(at, cpu)| t.at_ns <= at || cpu_ns < cpu) {
                // A clock that went back or a counter that did: start the process over.
                h.samples.clear();
            }
            h.samples.push_back((t.at_ns, cpu_ns));
            // Keep one sample at or before the window's start to measure from.
            while h.samples.get(1).is_some_and(|&(at, _)| at <= keep_from) {
                h.samples.pop_front();
            }
        }
        self.hist.retain(|k, _| live.contains(k));
    }

    fn track_respawns(&mut self, t: &Table) {
        let mut by_name: HashMap<&str, Vec<Key>> = HashMap::new();
        // Only the init system restarts a crashed daemon: a script that runs `gh` or `cut` every
        // few seconds also makes one new process at a time, but under its shell, not pid 1.
        for r in t.rows.iter().filter(|r| r.proc.ppid == 1) {
            by_name.entry(r.proc.name.as_str()).or_default().push((r.proc.pid, r.start));
        }
        let window = RESPAWN_WINDOW_S * NS;
        for (name, keys) in &by_name {
            match keys.as_slice() {
                [key] => {
                    if let Some(s) = self.singles.get(*name)
                        && s.key != *key
                        && t.at_ns.saturating_sub(s.seen_ns) <= window
                    {
                        self.respawns.entry((*name).to_owned()).or_default().push_back(t.at_ns);
                    }
                    self.singles.insert((*name).to_owned(), Single { key: *key, seen_ns: t.at_ns });
                }
                // Several at once: not a daemon, and what it replaced says nothing.
                _ => {
                    self.singles.remove(*name);
                    self.respawns.remove(*name);
                }
            }
        }
        // A daemon that is down keeps its place for the window, so a restart after a gap counts.
        self.singles.retain(|n, s| by_name.contains_key(n.as_str()) || t.at_ns.saturating_sub(s.seen_ns) <= window);
        for q in self.respawns.values_mut() {
            while q.front().is_some_and(|&at| t.at_ns.saturating_sub(at) > window) {
                q.pop_front();
            }
        }
        self.respawns.retain(|_, q| !q.is_empty());
    }

    /// Percent of one core between `from` and `to` (monotonic ns) from a sample list.
    fn pct(samples: &VecDeque<(u64, u64)>, from: u64, to: u64) -> f64 {
        let at = |t: u64| samples.iter().rev().find(|&&(a, _)| a <= t).or(samples.front()).copied();
        match (at(from), at(to)) {
            (Some((a0, c0)), Some((a1, c1))) if a1 > a0 => c1.saturating_sub(c0) as f64 * 100.0 / (a1 - a0) as f64,
            _ => 0.0,
        }
    }

    fn classify(&mut self, t: &Table) {
        let window = WINDOW_S * NS;
        let mut found: HashMap<String, Hog> = HashMap::new();
        for (&(pid, _), h) in &self.hist {
            let (Some(&(first, _)), Some(&(last, _))) = (h.samples.front(), h.samples.back()) else { continue };
            // Seen for most of the window, so a young process is judged when it has the history.
            if last - first < window * 9 / 10 || last != t.at_ns {
                continue;
            }
            let start = last.saturating_sub(window);
            let third = (last - start) / 3;
            let steady = (0..3).all(|i| Tracker::pct(&h.samples, start + i * third, start + (i + 1) * third) >= CPU_PCT);
            if steady {
                let cpu_pct = Tracker::pct(&h.samples, start, last);
                let hog = Hog {
                    process: h.name.clone(),
                    pid,
                    cpu_pct: Some(cpu_pct),
                    respawns_per_min: 0.0,
                    since: t.wall_s,
                    hint: hint_for(&h.name),
                };
                match found.get(&h.name) {
                    Some(o) if o.cpu_pct.unwrap_or_default() >= cpu_pct => {}
                    _ => {
                        found.insert(h.name.clone(), hog);
                    }
                }
            }
        }
        for (name, q) in &self.respawns {
            let fresh = q.back().is_some_and(|&at| t.at_ns.saturating_sub(at) <= RESPAWN_FRESH_S * NS);
            if q.len() < MIN_RESPAWNS || !fresh {
                continue;
            }
            // Over the window, or over what has been watched when that is shorter (never under 15 s).
            let span_s = (RESPAWN_WINDOW_S as f64).min(((t.at_ns - q[0]) as f64 / NS as f64).max(15.0));
            let per_min = q.len() as f64 * 60.0 / span_s;
            if per_min < RESPAWNS_PER_MIN {
                continue;
            }
            let live = self.singles.get(name).map_or(0, |s| s.key.0);
            let cpu = self.singles.get(name).and_then(|s| self.hist.get(&s.key)).map(|h| {
                let (last, _) = h.samples.back().copied().unwrap_or_default();
                Tracker::pct(&h.samples, last.saturating_sub(window), last)
            });
            let hog = found.entry(name.clone()).or_insert_with(|| Hog {
                process: name.clone(),
                pid: live,
                cpu_pct: cpu,
                respawns_per_min: 0.0,
                since: t.wall_s,
                hint: hint_for(name),
            });
            hog.respawns_per_min = per_min;
            hog.pid = live;
        }
        // `since` is when the process first became a hog, kept while it stays one.
        self.since.retain(|n, _| found.contains_key(n));
        let mut hogs: Vec<Hog> = found
            .into_iter()
            .map(|(n, mut h)| {
                h.since = *self.since.entry(n).or_insert(h.since);
                h
            })
            .collect();
        hogs.sort_by(|a, b| {
            let cpu = |h: &Hog| h.cpu_pct.unwrap_or(-1.0);
            cpu(b).total_cmp(&cpu(a)).then(b.respawns_per_min.total_cmp(&a.respawns_per_min)).then(a.process.cmp(&b.process))
        });
        self.hogs = hogs;
    }
}

/// The fields of one `/proc/<pid>/stat` line that hogs need.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stat {
    pub pid: i32,
    pub name: String,
    pub ppid: i32,
    /// utime + stime, in clock ticks.
    pub cpu_ticks: u64,
    /// Start time since boot, in clock ticks.
    pub start_ticks: u64,
}

/// Parses `/proc/<pid>/stat`. The name sits in parentheses and may hold spaces and parentheses,
/// so the fields after it are read from the last `)`.
pub fn parse_stat(text: &str) -> Option<Stat> {
    let open = text.find('(')?;
    let close = text.rfind(')')?;
    let pid = text.get(..open)?.trim().parse().ok()?;
    let name = text.get(open + 1..close)?.to_owned();
    // After the name: state, ppid, … utime (field 14), stime (15), … starttime (22).
    let rest: Vec<&str> = text.get(close + 1..)?.split_ascii_whitespace().collect();
    let field = |n: usize| rest.get(n - 3)?.parse::<u64>().ok();
    Some(Stat { pid, name, ppid: i32::try_from(field(4)?).ok()?, cpu_ticks: field(14)?.checked_add(field(15)?)?, start_ticks: field(22)? })
}

/// Whether pid 2 is the kernel's `kthreadd`, the parent of every kernel thread. Only the root PID
/// namespace has it at pid 2: inside a sandbox's own namespace the first child is pid 2, an ordinary
/// process, and its children aren't kernel threads.
#[cfg(target_os = "linux")]
fn kthreadd_is_pid_two() -> bool {
    std::fs::read_to_string("/proc/2/stat").ok().and_then(|t| parse_stat(&t)).is_some_and(|s| s.name == "kthreadd")
}

/// Whether a process is a kernel thread: `kthreadd` itself, or one of its children.
#[cfg(target_os = "linux")]
fn is_kernel_thread(pid: i32, ppid: i32, kthreadd: bool) -> bool {
    kthreadd && (pid == 2 || ppid == 2)
}

/// Reads the host's processes without forking.
#[derive(Default)]
pub struct Reader {
    #[cfg(target_os = "linux")]
    began: Option<std::time::Instant>,
    #[cfg(target_os = "macos")]
    pass: crate::pass::Reader,
}

impl Reader {
    /// One pass over `/proc`; `None` where the host has none.
    #[cfg(target_os = "linux")]
    pub fn read(&mut self) -> Option<Table> {
        use std::time::{SystemTime, UNIX_EPOCH};
        let began = *self.began.get_or_insert_with(std::time::Instant::now);
        let at_ns = u64::try_from(began.elapsed().as_nanos()).unwrap_or(u64::MAX);
        let wall_s = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let hz = rustix::param::clock_ticks_per_second().max(1);
        let kthreadd = kthreadd_is_pid_two();
        let mut rows = Vec::new();
        for e in std::fs::read_dir("/proc").ok()?.flatten() {
            let Some(pid) = e.file_name().to_str().and_then(|n| n.parse::<i32>().ok()) else { continue };
            // A process that exited since the listing is skipped.
            let Some(st) = std::fs::read_to_string(e.path().join("stat")).ok().and_then(|t| parse_stat(&t)) else { continue };
            // Kernel threads (children of kthreadd) belong to no one simee could ask.
            if is_kernel_thread(st.pid, st.ppid, kthreadd) {
                continue;
            }
            let argv = if usage::wants_argv(&st.name) {
                std::fs::read(e.path().join("cmdline"))
                    .map(|b| b.split(|&c| c == 0).filter(|a| !a.is_empty()).map(|a| String::from_utf8_lossy(a).into_owned()).collect())
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            let proc = Proc { pid, ppid: st.ppid, name: st.name, argv, ..Proc::default() };
            rows.push(Row { proc, start: st.start_ticks, cpu_ns: Some(st.cpu_ticks.saturating_mul(NS / hz)) });
        }
        Some(Table::new(at_ns, wall_s, rows))
    }

    /// One pass over libproc's table ([`crate::pass`]).
    #[cfg(target_os = "macos")]
    pub fn read(&mut self) -> Option<Table> {
        self.pass.everything().into_table()
    }

    /// One pass over the host's processes; `None` where they can't be read (see [`UNAVAILABLE`]).
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    pub fn read(&mut self) -> Option<Table> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(pid: i32, ppid: i32, name: &str, start: u64, cpu_s: f64) -> Row {
        Row { proc: Proc { pid, ppid, name: name.to_owned(), ..Proc::default() }, start, cpu_ns: Some((cpu_s * NS as f64) as u64) }
    }

    fn table(t_s: u64, rows: Vec<Row>) -> Table {
        Table::new(t_s * NS, 1_000_000 + t_s, rows)
    }

    /// Feeds one table per second for `secs`, `rows_at(t)` giving that second's processes.
    fn run(secs: u64, rows_at: impl Fn(u64) -> Vec<Row>) -> Tracker {
        let mut tr = Tracker::new();
        for t in 0..=secs {
            tr.update(&table(t, rows_at(t)));
        }
        tr
    }

    #[test]
    fn a_steady_spinner_is_reported_after_the_window() {
        // 60% of a core, from the start.
        let rows = |t: u64| vec![row(10, 1, "WirelessRadioManagerd", 5, t as f64 * 0.6), row(11, 1, "quiet", 6, t as f64 * 0.01)];
        let early = run(WINDOW_S / 2, rows);
        assert!(early.hogs().is_empty(), "judged before it has a window of history");
        let tr = run(WINDOW_S + 2, rows);
        let [h] = tr.hogs() else { panic!("{:?}", tr.hogs()) };
        assert_eq!((h.process.as_str(), h.pid), ("WirelessRadioManagerd", 10));
        assert!(h.cpu_pct.is_some_and(|c| (c - 60.0).abs() < 1.0), "{:?}", h.cpu_pct);
        assert_eq!(h.respawns_per_min, 0.0);
        assert_eq!(h.hint, hint_for("WirelessRadioManagerd"));
        assert!((1_000_027..=1_000_000 + WINDOW_S + 2).contains(&h.since), "{}", h.since);
    }

    #[test]
    fn since_holds_while_it_stays_a_hog() {
        let rows = |t: u64| vec![row(10, 1, "spin", 5, t as f64)];
        let mut tr = run(WINDOW_S, rows);
        let since = tr.hogs()[0].since;
        for t in WINDOW_S + 1..WINDOW_S + 10 {
            tr.update(&table(t, rows(t)));
        }
        assert_eq!(tr.hogs()[0].since, since);
    }

    #[test]
    fn a_short_burst_is_not_a_hog() {
        // Flat out for 8 s in the middle, idle around it.
        let cpu = |t: u64| (t.clamp(10, 18) - 10) as f64;
        let tr = run(WINDOW_S + 5, |t| vec![row(10, 1, "burst", 5, cpu(t))]);
        assert!(tr.hogs().is_empty(), "{:?}", tr.hogs());
        // And one that stops is dropped from the list.
        let mut tr = run(WINDOW_S + 2, |t| vec![row(10, 1, "spin", 5, t as f64)]);
        assert_eq!(tr.hogs().len(), 1);
        for t in WINDOW_S + 3..WINDOW_S + 20 {
            tr.update(&table(t, vec![row(10, 1, "spin", 5, (WINDOW_S + 2) as f64)]));
        }
        assert!(tr.hogs().is_empty(), "{:?}", tr.hogs());
    }

    #[test]
    fn a_busy_process_under_the_threshold_is_not_a_hog() {
        let tr = run(WINDOW_S + 5, |t| vec![row(10, 1, "warm", 5, t as f64 * 0.2)]);
        assert!(tr.hogs().is_empty());
    }

    #[test]
    fn a_respawning_daemon_is_reported_with_its_rate() {
        // A new pid every 5 s, each living on a little CPU.
        let rows = |t: u64| vec![row(100 + (t / 5) as i32, 1, "bluetoothd", 1000 + t / 5, 0.1), row(7, 1, "launchd", 1, t as f64 * 0.001)];
        let tr = run(40, rows);
        let [h] = tr.hogs() else { panic!("{:?}", tr.hogs()) };
        assert_eq!(h.process, "bluetoothd");
        assert!((h.respawns_per_min - 12.0).abs() < 3.0, "{}", h.respawns_per_min);
        assert_eq!(h.pid, 100 + 8);
        assert!(h.hint.is_some());
        assert!(h.why().contains("respawning"));
    }

    #[test]
    fn a_daemon_that_is_down_between_restarts_still_counts() {
        // Up for 3 s, gone for 2.
        let rows = |t: u64| if t % 5 < 3 { vec![row(100 + (t / 5) as i32, 1, "bluetoothd", t / 5, 0.0)] } else { vec![] };
        let tr = run(40, rows);
        assert_eq!(tr.hogs().len(), 1, "{:?}", tr.hogs());
    }

    #[test]
    fn one_restart_and_a_loop_that_stopped_are_not_hogs() {
        let one = run(40, |t| vec![row(if t < 20 { 100 } else { 101 }, 1, "mdworker", if t < 20 { 1 } else { 2 }, 0.0)]);
        assert!(one.hogs().is_empty());
        // Five restarts in the first 25 s, then steady for a minute.
        let ended = run(120, |t| {
            let gen_ = if t < 25 { t / 5 } else { 5 };
            vec![row(100 + gen_ as i32, 1, "bluetoothd", gen_, 0.0)]
        });
        assert!(ended.hogs().is_empty(), "{:?}", ended.hogs());
    }

    #[test]
    fn many_short_lived_instances_of_one_name_are_not_a_daemon_loop() {
        // A build runs a fresh `cc` or two every second: never one at a time.
        let tr = run(60, |t| vec![row(200 + t as i32 * 2, 1, "cc", t * 2, 0.0), row(201 + t as i32 * 2, 1, "cc", t * 2 + 1, 0.0)]);
        assert!(tr.hogs().is_empty());
    }

    #[test]
    fn a_reused_pid_with_a_new_start_time_is_a_new_process() {
        // Same pid, new start time every 5 s: a respawn, and its CPU never subtracts across it.
        let tr = run(40, |t| vec![row(100, 1, "bluetoothd", t / 5, (t % 5) as f64 * 0.1)]);
        assert_eq!(tr.hogs().len(), 1);
        assert!(tr.hogs()[0].cpu_pct.is_some_and(|c| c < CPU_PCT));
    }

    #[test]
    fn a_tool_a_script_runs_in_a_loop_is_not_a_respawning_daemon() {
        // `gh` started every 5 s by a polling shell (pid 40): new pids, one at a time, not init's.
        let tr = run(40, |t| vec![row(40, 1, "zsh", 1, 0.0), row(500 + (t / 5) as i32, 40, "gh", 100 + t / 5, 0.05)]);
        assert!(tr.hogs().is_empty(), "{:?}", tr.hogs());
    }

    /// A row whose CPU time this user may not read (macOS: a root daemon), with no start time.
    fn unreadable(pid: i32, name: &str) -> Row {
        Row { cpu_ns: None, ..row(pid, 1, name, 0, 0.0) }
    }

    #[test]
    fn an_unreadable_daemon_is_reported_by_its_respawns_with_no_cpu() {
        // A root bluetoothd replaced by a new pid every 5 s, which this user can't read the CPU of.
        let tr = run(40, |t| vec![unreadable(500 + (t / 5) as i32, "bluetoothd"), row(11, 1, "quiet", 6, t as f64 * 0.01)]);
        let [h] = tr.hogs() else { panic!("{:?}", tr.hogs()) };
        assert_eq!((h.process.as_str(), h.pid, h.cpu_pct), ("bluetoothd", 508, None));
        assert!(h.respawns_per_min >= RESPAWNS_PER_MIN, "{}", h.respawns_per_min);
        assert!(h.why().contains("respawning"), "{}", h.why());
        assert_eq!(tr.unreadable(), 1);
    }

    #[test]
    fn a_coalitions_cpu_goes_to_the_daemon_launchd_started() {
        let m = |pid, ppid, coalition, readable| Member { pid, ppid, coalition, readable };
        let all = [
            m(90, 95, 7, false), // a daemon's child with a lower pid than it
            m(95, 1, 7, false),
            m(120, 1, 8, false),
            m(300, 1, 9, true), // a terminal and the sudo it runs
            m(301, 300, 9, false),
            m(401, 400, 10, false), // a sudo first, then the terminal
            m(400, 1, 10, true),
        ];
        let mut found: Vec<(u64, i32)> = leaders(all).into_iter().collect();
        found.sort_unstable();
        assert_eq!(found, [(7, 95), (8, 120)]);
    }

    #[test]
    fn an_unreadable_steady_process_is_never_a_cpu_hog() {
        let tr = run(WINDOW_S + 5, |_| vec![unreadable(605, "mds"), unreadable(756, "WirelessRadioManagerd")]);
        assert!(tr.hogs().is_empty(), "{:?}", tr.hogs());
        assert_eq!(tr.unreadable(), 2);
    }

    #[test]
    fn a_devices_own_processes_are_never_hogs() {
        let mut emu = row(50, 1, "emu", 1, 0.0);
        emu.proc.argv = vec!["emu".into(), "-avd".into(), "pixel".into()];
        let rows = |t: u64| {
            let mut e = emu.clone();
            e.cpu_ns = Some(t * NS * 3 / 2);
            let mut child = row(51, 50, "worker", 2, t as f64 * 1.2);
            child.proc.ppid = 50;
            // The same name, respawning under the device.
            let respawn = row(60 + (t / 3) as i32, 50, "gfx", 100 + t / 3, 0.0);
            vec![e, child, respawn, row(900, 1, "host-spin", 3, t as f64)]
        };
        let tr = run(WINDOW_S + 5, rows);
        let names: Vec<&str> = tr.hogs().iter().map(|h| h.process.as_str()).collect();
        assert_eq!(names, ["host-spin"]);
    }

    #[test]
    fn simee_and_its_children_are_not_hogs_either() {
        let rows = |t: u64| vec![row(5, 1, "simee", 1, t as f64), row(6, 5, "helper", 2, t as f64)];
        assert!(run(WINDOW_S + 5, rows).hogs().is_empty());
    }

    #[test]
    fn the_worst_hog_is_first_and_a_respawning_spinner_is_one_entry() {
        let rows = |t: u64| {
            vec![row(10, 1, "mds", 1, t as f64 * 0.5), row(20 + (t / 5) as i32, 1, "bluetoothd", 50 + t / 5, t as f64 % 5.0 * 0.8)]
        };
        let tr = run(WINDOW_S + 10, rows);
        let names: Vec<&str> = tr.hogs().iter().map(|h| h.process.as_str()).collect();
        assert_eq!(names.len(), 2, "{names:?}");
        let bt = tr.hogs().iter().find(|h| h.process == "bluetoothd").expect("bluetoothd");
        assert!(bt.respawns_per_min > 0.0);
    }

    #[test]
    fn long_names_match_known_offenders_by_prefix() {
        let mac = |n| hint_for_os(Os::MacOs, n);
        assert!(mac("bluetoothd").is_some());
        assert!(mac("WirelessRadioMan").is_some(), "macOS keeps 16 bytes");
        assert!(mac("WirelessRadio").is_none());
        assert!(mac("mdworker_shared").is_some());
        assert!(mac("mds").is_some_and(|h| h.contains("mdutil -i off")));
        assert!(mac("rustc").is_none());
    }

    #[test]
    fn a_linux_hog_never_gets_a_macos_hint() {
        const MAC_ONLY: [&str; 4] = ["launchctl", "mdutil", ".metadata_never_index", "System Settings"];
        for k in KNOWN {
            for n in k.names {
                let h = hint_for_os(Os::Linux, n);
                assert!(h.is_none_or(|h| MAC_ONLY.iter().all(|m| !h.contains(m))), "{n}: {h:?}");
            }
        }
        // Names that are Spotlight and Apple's radio daemon on macOS are nothing known on Linux.
        for n in ["mds", "mdworker", "WirelessRadioManagerd"] {
            assert_eq!(hint_for_os(Os::Linux, n), None, "{n}");
        }
    }

    #[test]
    fn a_linux_bluetoothd_hint_is_a_systemctl_fix() {
        let h = hint_for_os(Os::Linux, "bluetoothd").expect("hint");
        assert!(h.contains("systemctl"), "{h}");
    }

    #[test]
    fn a_macos_hint_names_no_linux_tool_and_no_unverified_marker() {
        for k in KNOWN {
            if let Some(h) = k.macos {
                assert!(!h.contains("systemctl") && !h.contains("journalctl") && !h.contains(".metadata_never_index"), "{h}");
            }
        }
    }

    #[test]
    fn stat_lines_parse_with_awkward_names() {
        let line = "1234 (Web Content (x)) S 1 1234 1234 0 -1 4194560 100 0 0 0 150 50 0 0 20 0 4 0 987654 1000 100 18446744073709551615";
        let s = parse_stat(line).expect("parse");
        assert_eq!((s.pid, s.name.as_str(), s.ppid), (1234, "Web Content (x)", 1));
        assert_eq!((s.cpu_ticks, s.start_ticks), (200, 987_654));
        assert_eq!(parse_stat("garbage"), None);
        assert_eq!(parse_stat("1 (a) S 1"), None);
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn the_live_host_reads_its_processes() {
        let t = Reader::default().read().expect("/proc or libproc");
        let me = std::process::id() as i32;
        assert!(t.rows().iter().any(|r| r.proc.pid == me), "this test process is a host process");
    }

    /// Without root most daemons refuse `proc_pid_rusage`; their coalitions answer.
    #[cfg(target_os = "macos")]
    #[test]
    fn root_daemons_have_a_cpu_time_on_macos() {
        let mut r = Reader::default();
        let t = r.read().expect("libproc");
        let daemons: Vec<&Row> = t.rows().iter().filter(|r| r.proc.ppid == 1 && r.start == 0).collect();
        let read = daemons.iter().filter(|r| r.cpu_ns.is_some()).count();
        assert!(read * 2 >= daemons.len(), "{read} of {} daemons this user may not inspect", daemons.len());
        let logd = |t: &Table| t.rows().iter().find(|r| r.proc.name == "logd" && r.proc.ppid == 1).and_then(|r| r.cpu_ns);
        let (before, after) = (logd(&t), logd(&r.read().expect("libproc")));
        assert!(before.is_some() && after >= before, "logd used {before:?}, then {after:?}");
    }

    /// A sandbox's PID namespace has an ordinary process at pid 2 (the first child there), and its
    /// children must stay in the table: they are kernel threads only when pid 2 is `kthreadd`.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_child_of_pid_two_is_a_kernel_thread_only_when_pid_two_is_kthreadd() {
        assert!(is_kernel_thread(2, 0, true));
        assert!(is_kernel_thread(40, 2, true));
        assert!(!is_kernel_thread(2, 1, false));
        assert!(!is_kernel_thread(4321, 2, false));
        assert!(!is_kernel_thread(40, 1, true));
    }

    /// `cargo test -p simee-host --release -- --ignored --nocapture hogs_read_cost`
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    #[ignore = "a measurement"]
    fn hogs_read_cost() {
        let mut r = Reader::default();
        let (mut tr, n) = (Tracker::new(), 200);
        let t0 = std::time::Instant::now();
        let rows = (0..n).map(|_| r.read().expect("/proc or libproc").rows().len()).last().unwrap_or(0);
        println!("read: {:?} per pass over {rows} processes", t0.elapsed() / n);
        #[cfg(target_os = "macos")]
        println!("of {} in libproc's table (the rest this user may not read)", sim_coresim::procs::list().len());
        let t = r.read().expect("/proc or libproc");
        let t0 = std::time::Instant::now();
        for _ in 0..n {
            tr.update(&t);
        }
        println!("update: {:?} per table", t0.elapsed() / n);
    }
}
