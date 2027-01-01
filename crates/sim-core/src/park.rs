//! Parking a booted iOS simulator (#653): its `launchd_sim`'s descendants stopped with SIGSTOP, so
//! a settled spare costs the host about nothing, and continued with SIGCONT when it is needed
//! (#474's research, docs/farm.md "Parking spares").
//!
//! This is the pure part, over a [`Host`] (the process table and `kill(2)`; libproc in
//! `sim-api`, a fake table in the tests): the pass loop that stops the tree, the [`Ledger`] of
//! what was stopped, the same-process check made before every signal, the continue that also
//! recovers a descendant left in state T, the parked state read from the processes, and which
//! methods unpark the device first ([`before`]).
//!
//! The rules it keeps:
//!
//! - Only a descendant of the device's `launchd_sim` is ever signaled, never `launchd_sim`
//!   itself (CoreSimulatorService keeps answering only because it runs), never pid 1 or below,
//!   and never by name.
//! - A process is named by its pid and its start time. Each signal is sent only after a fresh
//!   read of that pid shows the same start time and a parent inside the tree.
//! - A process is recorded before it is stopped, so a crash between the two never leaves a stop
//!   nobody knows of.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

/// When a process started, seconds and microseconds since the Unix epoch (`proc_bsdinfo`'s
/// `pbi_start_tvsec` and `pbi_start_tvusec`). With the pid it names one process: a reused pid
/// starts later.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Start {
    pub s: u64,
    pub us: u64,
}

/// One row of the host's process table, as parking reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Row {
    pub pid: i32,
    pub ppid: i32,
    pub start: Start,
    /// In state T (`SSTOP`): stopped by a signal.
    pub stopped: bool,
}

/// A process a ledger names: its pid and start time.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Proc {
    pub pid: i32,
    pub start: Start,
}

impl From<&Row> for Proc {
    fn from(r: &Row) -> Proc {
        Proc { pid: r.pid, start: r.start }
    }
}

/// What a park stopped: kept in `<simee state>/parked/<udid>.json`, so any simee process, or the
/// next one, can continue them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ledger {
    pub udid: String,
    /// The device's `launchd_sim`, which is never stopped.
    pub root: Proc,
    /// When the device was parked, seconds since the Unix epoch.
    pub since_s: u64,
    /// Every process stopped, in the order it was recorded.
    pub stopped: Vec<Proc>,
}

impl Ledger {
    pub fn new(udid: &str, root: Proc, since_s: u64) -> Ledger {
        Ledger { udid: udid.to_owned(), root, since_s, stopped: Vec::new() }
    }

    /// Whether `p` (this pid with this start time) is recorded.
    pub fn has(&self, p: Proc) -> bool {
        self.stopped.contains(&p)
    }

    fn forget(&mut self, p: Proc) {
        self.stopped.retain(|x| *x != p);
    }
}

/// A signal parking sends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Signal {
    Stop,
    Cont,
}

/// Why a signal wasn't delivered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SignalError {
    /// The process exited first (ESRCH): counted as gone.
    Gone,
    /// Anything else (EPERM, say).
    Other(String),
}

/// The host's processes and their signals.
pub trait Host {
    /// The whole process table.
    fn table(&mut self) -> Vec<Row>;
    /// A fresh read of one process (`None`: it has exited).
    fn row(&mut self, pid: i32) -> Option<Row>;
    /// Sends `signal` to `pid`.
    fn signal(&mut self, pid: i32, signal: Signal) -> Result<(), SignalError>;
}

/// The most passes a park makes: each reads a fresh table and stops what is new in it, and a pass
/// that finds nothing new ends the park. Three were enough on iOS 27.2 (`launchd_sim` starts a few
/// jobs as their parents stop).
pub const MAX_PASSES: usize = 10;

/// `root`'s descendants in `table`, breadth first (`root` itself left out).
pub fn descendants(table: &[Row], root: i32) -> Vec<Row> {
    let mut kids: HashMap<i32, Vec<&Row>> = HashMap::new();
    for r in table {
        if r.pid != r.ppid {
            kids.entry(r.ppid).or_default().push(r);
        }
    }
    let mut out: Vec<Row> = Vec::new();
    let mut seen = HashSet::from([root]);
    let mut todo = vec![root];
    let mut i = 0;
    while i < todo.len() {
        for kid in kids.get(&todo[i]).into_iter().flatten() {
            // A pid reused while the table was read could show up twice: never loop on it.
            if seen.insert(kid.pid) {
                out.push(**kid);
                todo.push(kid.pid);
            }
        }
        i += 1;
    }
    out
}

/// Whether `root` is still the process the ledger names.
fn root_alive(host: &mut impl Host, root: Proc) -> bool {
    host.row(root.pid).is_some_and(|r| r.start == root.start)
}

/// The check made just before each signal: a fresh read of `p.pid` shows the same start time, and
/// a parent that is the root or one of the tree's processes (`tree`: the pids of the root's
/// descendants in this pass's table). Never the root, never pid 1 or below.
fn verified(host: &mut impl Host, p: Proc, root: Proc, tree: &HashSet<i32>) -> bool {
    if p.pid <= 1 || p.pid == root.pid {
        return false;
    }
    host.row(p.pid).is_some_and(|r| r.start == p.start && (r.ppid == root.pid || tree.contains(&r.ppid)))
}

/// What a park (or a sweep) did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Parked {
    /// Processes stopped by this call.
    pub stopped: usize,
    /// Passes made, the last one finding nothing new (unless [`MAX_PASSES`] ran out).
    pub passes: usize,
    /// Processes that exited between the listing and their signal.
    pub gone: usize,
    /// Signals that failed for another reason, with the pid.
    pub errors: Vec<String>,
}

/// Stops every descendant of `ledger.root` not recorded yet, pass after pass until one finds none
/// new (at most `max_passes`), recording each in `ledger` and calling `save` before the pass's
/// signals. A park and a sweep are this; a sweep of a ledger with nothing new makes one pass.
///
/// Fails when the root is no longer the recorded `launchd_sim` (the device shut down) or `save`
/// fails. A failure after this call has stopped anything rolls back: what this call stopped is
/// continued (a fresh read first, as for every signal) and dropped from `ledger`, which is saved
/// once more, so the ledger names what an earlier call stopped and nothing of this one. That save
/// may fail too (a full disk): the record then names processes that run again, which an unpark
/// skips or continues harmlessly, never a stop nobody knows of.
pub fn park<H: Host>(
    host: &mut H,
    ledger: &mut Ledger,
    max_passes: usize,
    mut save: impl FnMut(&Ledger) -> Result<(), String>,
) -> Result<Parked, String> {
    let mut mine: Vec<Proc> = Vec::new();
    match stop_passes(host, ledger, max_passes, &mut save, &mut mine) {
        Ok(parked) => Ok(parked),
        Err(e) if mine.is_empty() => Err(e),
        Err(e) => {
            let continued = roll_back(host, ledger, &mine);
            let saved = match save(ledger) {
                Ok(()) => String::new(),
                Err(again) => format!(" (and the record couldn't be saved again: {again})"),
            };
            Err(format!("{e}; continued {continued} of the {} processes this call had stopped{saved}", mine.len()))
        }
    }
}

/// Continues `mine` (what a failed park stopped), newest first, dropping each from `ledger`;
/// returns how many were continued. A process is signaled only when a fresh read shows its start
/// time and a parent in the root's tree; with the root gone, none is (they went with the device).
/// One that can't be continued but still runs under its pid and start time (reparented out of
/// the tree) stays recorded, so its stop is never one nobody knows of.
fn roll_back<H: Host>(host: &mut H, ledger: &mut Ledger, mine: &[Proc]) -> usize {
    let root = ledger.root;
    let alive = root_alive(host, root);
    let tree: HashSet<i32> = if alive { descendants(&host.table(), root.pid).iter().map(|r| r.pid).collect() } else { HashSet::new() };
    let mut continued = 0;
    for &p in mine.iter().rev() {
        if alive && verified(host, p, root, &tree) {
            match host.signal(p.pid, Signal::Cont) {
                Ok(()) => {
                    continued += 1;
                    ledger.forget(p);
                }
                Err(SignalError::Gone) => ledger.forget(p),
                // Still stopped: kept in the record.
                Err(SignalError::Other(_)) => {}
            }
        } else if host.row(p.pid).is_none_or(|r| r.start != p.start) {
            ledger.forget(p);
        }
    }
    continued
}

/// [`park`]'s passes; `mine` collects what this call stopped.
fn stop_passes<H: Host>(
    host: &mut H,
    ledger: &mut Ledger,
    max_passes: usize,
    save: &mut impl FnMut(&Ledger) -> Result<(), String>,
    mine: &mut Vec<Proc>,
) -> Result<Parked, String> {
    let root = ledger.root;
    let mut out = Parked::default();
    // Refused or failed in this call: not tried again by its later passes.
    let mut passed_over: HashSet<Proc> = HashSet::new();
    for pass in 1..=max_passes.max(1) {
        out.passes = pass;
        if !root_alive(host, root) {
            return Err(format!("launchd_sim (pid {}) is no longer running: the device shut down", root.pid));
        }
        let rows = descendants(&host.table(), root.pid);
        let tree: HashSet<i32> = rows.iter().map(|r| r.pid).collect();
        let new: Vec<Proc> = rows.iter().map(Proc::from).filter(|p| !ledger.has(*p) && !passed_over.contains(p) && p.pid > 1).collect();
        if new.is_empty() {
            break;
        }
        // Recorded first: a crash between the save and a signal leaves a record of a process
        // that may run, never a stopped process with no record.
        ledger.stopped.extend(&new);
        if let Err(e) = save(ledger) {
            // Never signaled: not this ledger's to name.
            for &p in &new {
                ledger.forget(p);
            }
            return Err(e);
        }
        let mut dropped = false;
        for p in new {
            if !verified(host, p, root, &tree) {
                ledger.forget(p);
                passed_over.insert(p);
                dropped = true;
                continue;
            }
            match host.signal(p.pid, Signal::Stop) {
                Ok(()) => {
                    out.stopped += 1;
                    mine.push(p);
                }
                Err(SignalError::Gone) => {
                    ledger.forget(p);
                    dropped = true;
                    out.gone += 1;
                }
                Err(SignalError::Other(e)) => {
                    ledger.forget(p);
                    passed_over.insert(p);
                    dropped = true;
                    out.errors.push(format!("pid {}: {e}", p.pid));
                }
            }
        }
        if dropped {
            save(ledger)?;
        }
    }
    Ok(out)
}

/// What an unpark did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Unparked {
    /// Processes continued: the recorded ones, and [`Unparked::recovered`].
    pub continued: usize,
    /// Descendants found in state T with no record (a lost or older ledger), continued too.
    pub recovered: usize,
    /// Recorded processes that have exited, or whose pid now names another process.
    pub gone: usize,
    /// Recorded processes still running under the same pid and start time that are no longer in
    /// the tree (or whose root is gone): left alone, since only the tree is ever signaled.
    pub skipped: usize,
    /// Signals that failed for another reason, with the pid.
    pub errors: Vec<String>,
}

/// Continues each recorded process whose pid still has the recorded start time and sits in the
/// tree, then every descendant of the root still in state T. A root that is gone leaves nothing
/// to continue (the device shut down, and its processes with it).
pub fn unpark<H: Host>(host: &mut H, ledger: &Ledger) -> Unparked {
    let root = ledger.root;
    let mut out = Unparked::default();
    let alive = root_alive(host, root);
    let tree: HashSet<i32> = if alive { descendants(&host.table(), root.pid).iter().map(|r| r.pid).collect() } else { HashSet::new() };
    let mut done: HashSet<Proc> = HashSet::new();
    for &p in &ledger.stopped {
        match host.row(p.pid) {
            None => out.gone += 1,
            Some(r) if r.start != p.start => out.gone += 1,
            Some(_) if !alive || !verified(host, p, root, &tree) => out.skipped += 1,
            Some(_) => match host.signal(p.pid, Signal::Cont) {
                Ok(()) => {
                    out.continued += 1;
                    done.insert(p);
                }
                Err(SignalError::Gone) => out.gone += 1,
                Err(SignalError::Other(e)) => out.errors.push(format!("pid {}: {e}", p.pid)),
            },
        }
    }
    if !alive {
        return out;
    }
    // A fresh table: what the loop above continued has left state T by now.
    let rows = descendants(&host.table(), root.pid);
    let tree: HashSet<i32> = rows.iter().map(|r| r.pid).collect();
    for r in rows.iter().filter(|r| r.stopped) {
        let p = Proc::from(r);
        if done.contains(&p) || !verified(host, p, root, &tree) {
            continue;
        }
        match host.signal(p.pid, Signal::Cont) {
            Ok(()) => {
                out.continued += 1;
                out.recovered += 1;
            }
            Err(SignalError::Gone) => {}
            Err(SignalError::Other(e)) => out.errors.push(format!("pid {}: {e}", p.pid)),
        }
    }
    out
}

/// A device's tree as the process table shows it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct State {
    /// The root's descendants.
    pub procs: usize,
    /// How many of them are in state T.
    pub stopped: usize,
}

impl State {
    /// Whether the device is parked: most of its tree is stopped. A ledger whose processes all
    /// run again (continued by something else) is stale, and a stopped tree with no ledger is
    /// parked all the same.
    pub fn parked(self) -> bool {
        self.procs > 0 && self.stopped * 2 > self.procs
    }
}

/// `root`'s tree in `table`: how many descendants, and how many stopped.
pub fn state(table: &[Row], root: i32) -> State {
    let rows = descendants(table, root);
    State { procs: rows.len(), stopped: rows.iter().filter(|r| r.stopped).count() }
}

/// What a method does first when its device is parked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Before {
    /// Nothing: it doesn't reach a device's processes, or it names no single device.
    Nothing,
    /// Leave the device parked and answer from the host: the read works on a stopped device, and
    /// its result (an object) says `parked: true`.
    Answer,
    /// Continue the tree, without waiting for readiness: the method stops the device anyway.
    Continue,
    /// Continue the tree and wait until the device answers (`unpark`'s `ready`).
    Ready,
}

impl Before {
    /// Whether the method needs the device's processes running: it unparks first (or, in a call
    /// that mustn't unpark, is refused), and a `park` of its device waits until it is done.
    pub fn reaches(self) -> bool {
        matches!(self, Before::Continue | Before::Ready)
    }
}

/// Methods that never unpark: listings and the host, those that name no device or several, those
/// that name a stream or a capture by its id and no device (`stream_status`, `stream_stop`,
/// `audio_capture_stop`: host-side work, which the default `booted` would otherwise resolve to
/// the only booted simulator), and `park` and `unpark` themselves. `devices` and
/// `devices_usage` read a parked device as it is.
const NEVER: &[&str] = &[
    "help",
    "identity",
    "host",
    "devices_usage",
    "form_factors",
    "devices",
    "devices_partial",
    "runtimes",
    "runtimes_partial",
    "device_types",
    "create",
    "admission_check",
    "import",
    "boot_many",
    // Each device's own `shutdown` continues it.
    "shutdown_all",
    // Takes a shut-down AVD, which its home may not list any more (#5613).
    "relocate",
    // A device set's goldens (#1100): name no device; a golden is never booted, so never parked.
    "golden_ensure",
    "golden_list",
    "camera_sources",
    "streams",
    "stream_status",
    "stream_stop",
    // This process's traces and the store (#668).
    "traces",
    "trace_stop",
    "audio_capture_stop",
    "link",
    "unlink",
    "links",
    "link_status",
    "park",
    "unpark",
    // The 3D view's scene: state of this process, no device (#156).
    "scene_get",
    "scene_set",
    // The performance store (#664): files on the host, keyed by device id, never the device.
    "perf_series",
    "perf_watch",
    "perf_metrics",
    "perf_records",
    "perf_record",
    "perf_record_open",
    "perf_record_delete",
    "perf_record_query",
    "perf_record_compare",
    "perf_retention",
    "perf_check",
    "perf_baseline",
    "perf_baselines",
    "mem_artifacts",
    "mem_artifact",
    "mem_artifact_delete",
    // An APK's activity, on this host (#4487).
    "host_app",
    "host_app_runs",
    "host_app_stop",
    "host_app_setup",
    // Its boot, install and launch wake the device themselves (#6468).
    "host_app_push",
    // A Gradle module's or dex files' tests, on this host (#4486).
    "host_test",
    // Its installs, calls of their own, unpark each of its `devices` (#5475).
    "android_test",
    // A project's app, built on this host (#4784).
    "build_app",
    // The host's tools, disks, pools, sessions and plan records: none takes a `device`, so `booted` would
    // stand for one they never touch, waking it or keeping it from being parked (#4689).
    "doctor",
    "devtools",
    "farm_status",
    "ready",
    "farm_ceiling",
    "storage",
    "reclaim",
    "storage_mark",
    "tooling_inventory",
    "tooling_check",
    "tooling_policy",
    "tooling_pin",
    "tooling_sdk",
    "tooling_images",
    "tooling_install",
    "tooling_stage",
    "tooling_apply",
    "tooling_rollback",
    "tooling_cleanup",
    "tooling_setup_plan",
    "tooling_setup",
    "tooling_xcode",
    "pools",
    "pool_set",
    "pool_drain",
    "pool_delete",
    "device_incidents",
    "requirement_resolve",
    "session_status",
    "session_watch",
    "sessions",
    "session_heartbeat",
    "session_token",
    "plan_list",
    "plan_status",
    "plan_runs",
    "plan_cancel",
    "prototype_export",
    "prototype_run",
    "prototype_stamp",
    "record_calls",
    "demo_list",
];

/// Reads answered from the host, which work on a stopped device, so they leave it parked:
/// `info` (CoreSimulatorService, which keeps answering because `launchd_sim` runs; the MCP
/// server's confirmations and device policies call it on their own), `processes` (libproc reads
/// a stopped process), and `screen`, `screenshot` and `thumbnail` (the display's surface: its
/// last frame; a thumbnail's file is the host's).
const ANSWER: &[&str] = &["info", "processes", "screen", "screenshot", "thumbnail"];

/// Methods that stop or remove the device: continued first (a stopped process can't exit in
/// order), with no wait for readiness.
const CONTINUE_ONLY: &[&str] = &["shutdown", "erase", "delete"];

/// What `method` does first when its device is parked.
pub fn before(method: &str) -> Before {
    if NEVER.contains(&method) {
        Before::Nothing
    } else if ANSWER.contains(&method) {
        Before::Answer
    } else if CONTINUE_ONLY.contains(&method) {
        Before::Continue
    } else {
        Before::Ready
    }
}

/// The ledger file of `udid` in the parked directory: `<UDID>.json`, the UDID upper-cased (as
/// CoreSimulator prints it). `None` for anything that isn't a UDID's shape, so no name can reach
/// outside the directory.
pub fn ledger_file(udid: &str) -> Option<String> {
    crate::device::is_udid(udid).then(|| format!("{}.json", udid.to_ascii_uppercase()))
}

/// The directory ledgers live in, under simee's state directory.
pub const PARKED_DIR: &str = "parked";

#[cfg(test)]
mod tests {
    use super::*;

    const ROOT: i32 = 100;
    const UDID: &str = "8D3A5C4E-1B2F-4C6D-9E8F-0A1B2C3D4E5F";

    fn start(pid: i32) -> Start {
        Start { s: 1_700_000_000 + pid as u64, us: 7 }
    }

    /// A fake host: a process table, what each signal did, and processes that appear when a pass
    /// stops their parent (as `launchd_sim` starts jobs while the tree stops).
    #[derive(Default)]
    struct Fake {
        rows: Vec<Row>,
        sent: Vec<(i32, Signal)>,
        /// Spawned into the table once this pid is stopped: (parent stopped, new row).
        spawns: Vec<(i32, Row)>,
        /// Pids that exit just before their signal reaches them.
        exit_on_signal: Vec<i32>,
        /// Pids whose signal fails with EPERM.
        refuse: Vec<i32>,
        /// Pids reused by another process just before their fresh read.
        reuse_before_row: Vec<i32>,
    }

    impl Fake {
        /// launchd (1), the device's launchd_sim, a tree under it, and processes of the host's
        /// own that share nothing with it.
        fn device() -> Fake {
            let row = |pid, ppid| Row { pid, ppid, start: start(pid), stopped: false };
            Fake {
                rows: vec![
                    row(1, 0),
                    row(ROOT, 1),
                    row(101, ROOT),
                    row(102, ROOT),
                    row(103, 101),
                    row(104, 103),
                    // Another device's tree and a host process.
                    row(200, 1),
                    row(201, 200),
                    row(300, 1),
                ],
                ..Fake::default()
            }
        }

        fn root() -> Proc {
            Proc { pid: ROOT, start: start(ROOT) }
        }

        fn get(&self, pid: i32) -> Option<&Row> {
            self.rows.iter().find(|r| r.pid == pid)
        }

        fn stopped(&self) -> Vec<i32> {
            let mut v: Vec<i32> = self.rows.iter().filter(|r| r.stopped).map(|r| r.pid).collect();
            v.sort();
            v
        }

        fn signaled(&self) -> HashSet<i32> {
            self.sent.iter().map(|(p, _)| *p).collect()
        }
    }

    impl Host for Fake {
        fn table(&mut self) -> Vec<Row> {
            self.rows.clone()
        }

        fn row(&mut self, pid: i32) -> Option<Row> {
            if let Some(i) = self.reuse_before_row.iter().position(|p| *p == pid) {
                self.reuse_before_row.remove(i);
                if let Some(r) = self.rows.iter_mut().find(|r| r.pid == pid) {
                    r.start.s += 1000;
                }
            }
            self.get(pid).copied()
        }

        fn signal(&mut self, pid: i32, signal: Signal) -> Result<(), SignalError> {
            self.sent.push((pid, signal));
            if self.refuse.contains(&pid) {
                return Err(SignalError::Other("Operation not permitted".into()));
            }
            if let Some(i) = self.exit_on_signal.iter().position(|p| *p == pid) {
                self.exit_on_signal.remove(i);
                self.rows.retain(|r| r.pid != pid);
                return Err(SignalError::Gone);
            }
            let Some(r) = self.rows.iter_mut().find(|r| r.pid == pid) else { return Err(SignalError::Gone) };
            r.stopped = signal == Signal::Stop;
            if signal == Signal::Stop {
                let spawned: Vec<Row> = self.spawns.iter().filter(|(parent, _)| *parent == pid).map(|(_, r)| *r).collect();
                self.spawns.retain(|(parent, _)| *parent != pid);
                self.rows.extend(spawned);
            }
            Ok(())
        }
    }

    fn ledger() -> Ledger {
        Ledger::new(UDID, Fake::root(), 1_800_000_000)
    }

    fn park_all(host: &mut Fake, ledger: &mut Ledger) -> (Parked, Vec<Ledger>) {
        let mut saves = Vec::new();
        let parked = park(host, ledger, MAX_PASSES, |l| {
            saves.push(l.clone());
            Ok(())
        })
        .expect("park");
        (parked, saves)
    }

    #[test]
    fn a_park_stops_every_descendant_and_nothing_else() {
        let mut host = Fake::device();
        let mut l = ledger();
        let (parked, saves) = park_all(&mut host, &mut l);
        assert_eq!(host.stopped(), [101, 102, 103, 104]);
        assert_eq!(parked, Parked { stopped: 4, passes: 2, gone: 0, errors: vec![] }, "the second pass finds nothing new");
        let signaled = host.signaled();
        for never in [1, ROOT, 200, 201, 300] {
            assert!(!signaled.contains(&never), "{never} was signaled");
        }
        assert_eq!(l.stopped.len(), 4);
        // Recorded before the first signal: the first save already names every process stopped.
        assert_eq!(saves.len(), 1);
        assert_eq!(saves[0].stopped.len(), 4);
        assert!(state(&host.rows, ROOT).parked());
    }

    #[test]
    fn passes_repeat_until_none_finds_a_new_process() {
        let mut host = Fake::device();
        // launchd_sim starts a job as the tree stops, and that job one more.
        host.spawns.push((104, Row { pid: 105, ppid: ROOT, start: start(105), stopped: false }));
        host.spawns.push((105, Row { pid: 106, ppid: 105, start: start(106), stopped: false }));
        let mut l = ledger();
        let (parked, _) = park_all(&mut host, &mut l);
        assert_eq!(host.stopped(), [101, 102, 103, 104, 105, 106]);
        assert_eq!((parked.stopped, parked.passes), (6, 4));
        // A sweep later finds nothing: one pass, no signal.
        let before = host.sent.len();
        let swept = park(&mut host, &mut l, 3, |_| Ok(())).expect("sweep");
        assert_eq!((swept.stopped, swept.passes, host.sent.len()), (0, 1, before));
        // A job started since is stopped by the next sweep.
        host.rows.push(Row { pid: 107, ppid: ROOT, start: start(107), stopped: false });
        let swept = park(&mut host, &mut l, 3, |_| Ok(())).expect("sweep");
        assert_eq!((swept.stopped, swept.passes), (1, 2));
        assert!(l.has(Proc { pid: 107, start: start(107) }));
    }

    #[test]
    fn the_max_passes_bound_a_tree_that_keeps_growing() {
        let mut host = Fake::device();
        for pid in 105..120 {
            host.spawns.push((pid - 1, Row { pid, ppid: ROOT, start: start(pid), stopped: false }));
        }
        let parked = park(&mut host, &mut ledger(), 3, |_| Ok(())).expect("park");
        assert_eq!(parked.passes, 3);
    }

    #[test]
    fn a_process_that_exits_first_is_gone_and_unrecorded() {
        let mut host = Fake::device();
        host.exit_on_signal.push(103);
        let mut l = ledger();
        let (parked, saves) = park_all(&mut host, &mut l);
        // 104 was checked against the pass's table, where its parent still was: stopped.
        assert_eq!((parked.gone, parked.stopped), (1, 3));
        assert!(!l.has(Proc { pid: 103, start: start(103) }));
        assert!(saves.len() >= 2, "the gone process is dropped from the record");
        assert!(parked.errors.is_empty());
    }

    #[test]
    fn a_failed_signal_is_reported_and_unrecorded() {
        let mut host = Fake::device();
        host.refuse.push(102);
        let mut l = ledger();
        let (parked, _) = park_all(&mut host, &mut l);
        assert_eq!(parked.errors, ["pid 102: Operation not permitted"]);
        assert!(!l.has(Proc { pid: 102, start: start(102) }));
        assert_eq!(parked.stopped, 3);
    }

    #[test]
    fn a_pid_reused_before_its_signal_is_never_signaled() {
        let mut host = Fake::device();
        // Between the table and the signal, 102 exits and its pid is another process's.
        host.reuse_before_row.push(102);
        let mut l = ledger();
        park(&mut host, &mut l, 1, |_| Ok(())).expect("park");
        assert!(!host.signaled().contains(&102));
        assert!(!l.has(Proc { pid: 102, start: start(102) }));
    }

    #[test]
    fn a_root_that_is_gone_or_another_process_stops_nothing() {
        let mut host = Fake::device();
        host.rows.retain(|r| r.pid != ROOT);
        assert!(park(&mut host, &mut ledger(), MAX_PASSES, |_| Ok(())).is_err());
        let mut host = Fake::device();
        host.rows.iter_mut().find(|r| r.pid == ROOT).expect("root").start.s += 5;
        assert!(park(&mut host, &mut ledger(), MAX_PASSES, |_| Ok(())).is_err());
        assert!(host.sent.is_empty());
    }

    /// A save that fails on its `n`th call (from 1), as a full disk would.
    fn failing_save(n: usize) -> impl FnMut(&Ledger) -> Result<(), String> {
        let mut saves = 0;
        move |_| {
            saves += 1;
            if saves == n { Err("disk full".into()) } else { Ok(()) }
        }
    }

    #[test]
    fn a_park_that_fails_after_stopping_continues_what_it_stopped() {
        // The second save (after a pass that dropped a refused process) fails.
        let mut host = Fake::device();
        host.refuse.push(102);
        let mut l = ledger();
        let err = park(&mut host, &mut l, MAX_PASSES, failing_save(2)).expect_err("the save failed");
        assert!(err.starts_with("disk full; continued 3 of the 3 processes this call had stopped"), "{err}");
        assert!(host.stopped().is_empty(), "nothing is left stopped: {:?}", host.stopped());
        assert!(l.stopped.is_empty(), "the ledger names nothing of this call");
        let continued: HashSet<i32> = host.sent.iter().filter(|(_, s)| *s == Signal::Cont).map(|(p, _)| *p).collect();
        assert_eq!(continued, HashSet::from([101, 103, 104]));

        // One reparented out of the tree before the roll-back can't be continued: it stays recorded.
        let mut host = Fake::device();
        let mut l = ledger();
        park_all(&mut host, &mut l);
        host.rows.iter_mut().find(|r| r.pid == 104).expect("104").ppid = 1;
        let mine = l.stopped.clone();
        assert_eq!(roll_back(&mut host, &mut l, &mine), 3);
        assert_eq!(l.stopped, [Proc { pid: 104, start: start(104) }]);
        assert_eq!(host.stopped(), [104]);

        // A later pass's save fails: the passes before it are continued too.
        let mut host = Fake::device();
        host.spawns.push((104, Row { pid: 105, ppid: ROOT, start: start(105), stopped: false }));
        let mut l = ledger();
        let err = park(&mut host, &mut l, MAX_PASSES, failing_save(2)).expect_err("the second pass's save failed");
        assert!(err.contains("continued 4 of the 4"), "{err}");
        assert!(host.stopped().is_empty() && l.stopped.is_empty());

        // A sweep's failure undoes only the sweep: an earlier park's stops stay stopped and recorded.
        let mut host = Fake::device();
        let mut l = ledger();
        park(&mut host, &mut l, 1, |_| Ok(())).expect("first park");
        host.rows.push(Row { pid: 107, ppid: ROOT, start: start(107), stopped: false });
        host.rows.push(Row { pid: 108, ppid: ROOT, start: start(108), stopped: false });
        host.exit_on_signal.push(107);
        let err = park(&mut host, &mut l, 3, failing_save(2)).expect_err("the sweep's save failed");
        assert!(err.contains("continued 1 of the 1"), "{err}");
        assert_eq!(host.stopped(), [101, 102, 103, 104]);
        assert_eq!(l.stopped.len(), 4);
    }

    #[test]
    fn a_failed_save_signals_nothing() {
        let mut host = Fake::device();
        assert_eq!(park(&mut host, &mut ledger(), MAX_PASSES, |_| Err("disk full".into())), Err("disk full".into()));
        assert!(host.sent.is_empty());
    }

    #[test]
    fn an_unpark_continues_what_was_stopped_and_recovers_strays() {
        let mut host = Fake::device();
        let mut l = ledger();
        park_all(&mut host, &mut l);
        // A descendant stopped with no record (a lost ledger), and a host process stopped by
        // someone else, outside the tree.
        host.rows.push(Row { pid: 108, ppid: 102, start: start(108), stopped: true });
        host.rows.iter_mut().find(|r| r.pid == 300).expect("300").stopped = true;
        host.sent.clear();
        let u = unpark(&mut host, &l);
        assert_eq!(u, Unparked { continued: 5, recovered: 1, gone: 0, skipped: 0, errors: vec![] });
        assert_eq!(host.stopped(), [300], "only the tree is continued");
        assert!(host.sent.iter().all(|(_, s)| *s == Signal::Cont));
        assert!(!state(&host.rows, ROOT).parked());
    }

    #[test]
    fn an_unpark_never_signals_a_reused_pid_or_one_outside_the_tree() {
        let mut host = Fake::device();
        let mut l = ledger();
        park_all(&mut host, &mut l);
        // 101 exited and its pid now names another process; 102 exited; 104 was reparented out
        // of the tree (its stop kept), still the same process.
        let reused = host.rows.iter_mut().find(|r| r.pid == 101).expect("101");
        (reused.start.s, reused.stopped) = (reused.start.s + 99, false);
        host.rows.retain(|r| r.pid != 102);
        host.rows.iter_mut().find(|r| r.pid == 104).expect("104").ppid = 1;
        host.sent.clear();
        let u = unpark(&mut host, &l);
        assert_eq!((u.continued, u.gone, u.skipped), (1, 2, 1));
        assert_eq!(host.signaled(), HashSet::from([103]));
    }

    #[test]
    fn an_unpark_after_the_device_shut_down_signals_nothing() {
        let mut host = Fake::device();
        let mut l = ledger();
        park_all(&mut host, &mut l);
        host.rows.retain(|r| r.pid != ROOT);
        host.sent.clear();
        let u = unpark(&mut host, &l);
        assert!(host.sent.is_empty());
        assert_eq!(u.skipped, 4);
    }

    #[test]
    fn parked_is_read_from_the_process_states() {
        let mut host = Fake::device();
        assert_eq!(state(&host.rows, ROOT), State { procs: 4, stopped: 0 });
        assert!(!state(&host.rows, ROOT).parked());
        for pid in [101, 102, 103] {
            host.rows.iter_mut().find(|r| r.pid == pid).expect("pid").stopped = true;
        }
        assert!(state(&host.rows, ROOT).parked(), "3 of 4");
        host.rows.push(Row { pid: 109, ppid: ROOT, start: start(109), stopped: false });
        host.rows.push(Row { pid: 110, ppid: ROOT, start: start(110), stopped: false });
        assert!(!state(&host.rows, ROOT).parked(), "3 of 6 is not most");
        assert!(!state(&host.rows, 999).parked(), "no tree");
    }

    #[test]
    fn descendants_survive_a_cycle_and_leave_the_root_out() {
        let rows = [
            Row { pid: 5, ppid: 6, start: start(5), stopped: false },
            Row { pid: 6, ppid: 5, start: start(6), stopped: false },
            Row { pid: 7, ppid: 7, start: start(7), stopped: false },
        ];
        let d: Vec<i32> = descendants(&rows, 5).iter().map(|r| r.pid).collect();
        assert_eq!(d, [6]);
        assert!(descendants(&rows, 7).is_empty());
    }

    #[test]
    fn which_methods_unpark_first() {
        let never = [
            "devices",
            "devices_usage",
            "park",
            "unpark",
            "help",
            "create",
            "boot_many",
            "links",
            "streams",
            "stream_status",
            "stream_stop",
            "traces",
            "trace_stop",
            "audio_capture_stop",
            "perf_series",
            "perf_watch",
            "perf_metrics",
            "perf_records",
            "perf_record",
            "perf_record_open",
            "perf_record_delete",
            "perf_record_query",
            "perf_record_compare",
            "perf_retention",
            "perf_check",
            "perf_baseline",
            "perf_baselines",
            "mem_artifacts",
            "mem_artifact",
            "mem_artifact_delete",
        ];
        for m in never {
            assert_eq!(before(m), Before::Nothing, "{m}");
            assert!(!before(m).reaches(), "{m}");
        }
        // Answered from the host: the MCP server's own `info` calls never unpark.
        for m in ["info", "processes", "screen", "screenshot", "thumbnail"] {
            assert_eq!(before(m), Before::Answer, "{m}");
            assert!(!before(m).reaches(), "{m}");
        }
        for m in ["shutdown", "erase", "delete"] {
            assert_eq!(before(m), Before::Continue, "{m}");
            assert!(before(m).reaches(), "{m}");
        }
        for m in ["launch", "tap", "exec", "logs", "apps", "install", "uninstall", "settle", "prefs_read"] {
            assert_eq!(before(m), Before::Ready, "{m}");
            assert!(before(m).reaches(), "{m}");
        }
    }

    #[test]
    fn a_ledger_file_is_named_only_for_a_udid() {
        assert_eq!(ledger_file(&UDID.to_ascii_lowercase()).as_deref(), Some("8D3A5C4E-1B2F-4C6D-9E8F-0A1B2C3D4E5F.json"));
        assert_eq!(ledger_file("../etc"), None);
        assert_eq!(ledger_file("booted"), None);
    }

    #[test]
    fn a_ledger_round_trips_through_json() {
        let mut l = ledger();
        l.stopped.push(Proc { pid: 101, start: start(101) });
        let text = serde_json::to_string(&l).expect("json");
        assert_eq!(serde_json::from_str::<Ledger>(&text).expect("back"), l);
        assert!(text.contains("\"since_s\":1800000000"), "{text}");
    }
}
