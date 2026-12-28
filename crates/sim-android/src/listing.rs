//! Remembered stock-emulator lookups, so resolving a device costs a few file reads and one
//! process probe per running emulator (#256).
//!
//! A stock 37.x run with gRPC advertises itself in a `pid_<pid>.ini` (#927): that PID is checked
//! the same way (alive, a qemu for the AVD) and its advertised ports are taken as they are.
//!
//! Finding a stock emulator reads each AVD's `hardware-qemu.ini.lock` for a PID, checks that the
//! PID is alive (`kill(pid, 0)`), then asks the host for its command line (to tell a qemu for that
//! AVD from a program that reused the PID) and, when it has no `-port`, for its listening ports.
//! The host answers per PID from the kernel ([`crate::host::Native`]), so a first lookup costs
//! microseconds where a host-wide `ps` and `lsof` cost ~60 ms each.
//!
//! An emulator run with `-read-only` writes no PID lock (#822): an AVD that has run but has no
//! live PID lock is looked for among the host's qemu processes instead (the one case that lists
//! every PID; the AVD's lock file is never taken to test it, which could fail an emulator
//! starting then).
//!
//! A qemu's command line and console ports never change while it lives, so a kept connection
//! remembers them by PID *and start time*: a PID the kernel hands to another program later starts
//! later, so its entry no longer matches and is asked about again. An emulator is never listed
//! from memory alone: every call reads the locks and checks liveness, so a new emulator is seen
//! at once and a stopped or dead one never is.
//!
//! The read-only case's host-wide scan is remembered too ([`emu_avd::stock_scan`]): for
//! [`SCAN_TTL`](emu_avd::stock_scan::SCAN_TTL), and while no AVD's lock files change, a lookup
//! looks only at the qemu PIDs the last scan found (each still checked as above), so a call with
//! nothing changed lists no process table. A newly started `-read-only` emulator is listed once
//! the scan is that old; one that stops is gone at the next lookup.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

use emu_avd::stock_scan::{Plan, ScanMemo, Signal};
use emu_avd::{Env, Probe, Running};

/// What the host says about one process at a time.
pub trait Host: Send + Sync {
    /// When the process started, in any unit that differs between two processes that had the
    /// PID one after the other. `None` when it has gone, or when the host can't say (nothing is
    /// then remembered about it).
    fn start(&self, pid: i32) -> Option<u64>;
    /// Its command line; `None` when it has gone.
    fn args(&self, pid: i32) -> Option<String>;
    /// The TCP ports it listens on.
    fn listening(&self, pid: i32) -> Vec<u16>;
    /// Every PID on the host.
    fn pids(&self) -> Vec<i32>;
}

/// Whether a command line stays this process's for good: an emulator's qemu, by the program's own
/// name. A launcher that only names one (its script, an argument) may still exec into it, which
/// changes neither the PID nor the start time (#4949).
fn is_final(args: &str) -> bool {
    // The program's path may hold spaces, so it ends where the options (or `@NAME`) begin.
    let program = [" -", " @"].iter().filter_map(|o| args.find(o)).min().map_or(args, |end| &args[..end]);
    program.rsplit(['/', '\\']).next().is_some_and(|name| name.starts_with("qemu-system"))
}

/// A qemu process as last seen.
struct Seen {
    start: u64,
    args: String,
    /// Its listening ports, once they include a console and adb pair (a booting emulator may not
    /// listen yet, so an incomplete answer is asked again).
    listening: Option<Vec<u16>>,
}

/// What earlier lookups learned: qemu processes by PID, and the last host-wide scan.
#[derive(Default)]
struct Known {
    by_pid: HashMap<i32, Seen>,
    scan: ScanMemo,
}

/// The clock a scan's age is read on.
type Clock = Box<dyn Fn() -> Instant + Send + Sync>;

/// Stock emulators found by earlier lookups, shared by every clone of an [`crate::Android`] and,
/// through [`shared`], by every one made with [`crate::Android::new`].
pub struct StockCache {
    host: Arc<dyn Host>,
    known: Mutex<Known>,
    now: Clock,
}

/// The process's one cache over the real host: every connection and session of a server asks
/// through it, so a call on a new connection reuses what the last one learned (#256).
pub fn shared() -> Arc<StockCache> {
    static SHARED: std::sync::OnceLock<Arc<StockCache>> = std::sync::OnceLock::new();
    SHARED.get_or_init(|| Arc::new(StockCache::new(Arc::new(crate::host::Native)))).clone()
}

impl std::fmt::Debug for StockCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StockCache").field("pids", &self.lock().by_pid.len()).finish()
    }
}

impl StockCache {
    pub fn new(host: Arc<dyn Host>) -> StockCache {
        StockCache::with_clock(host, Box::new(Instant::now))
    }

    /// [`StockCache::new`] reading a scan's age on `now`.
    pub fn with_clock(host: Arc<dyn Host>, now: Clock) -> StockCache {
        StockCache { host, known: Mutex::default(), now }
    }

    /// The command line of process `pid` as the host says it (uncached: a blocker check is made
    /// once, right before a destructive step).
    pub fn host_args(&self, pid: i32) -> Option<String> {
        self.host.args(pid)
    }

    /// The AVDs the host's qemu processes run (`-avd <name>`), found with one pass over the process
    /// table whatever the number of AVDs: a stock emulator that advertises nothing is among them.
    /// Every process's command line is read (a launcher that execs into a qemu keeps its PID and
    /// start time, so a non-qemu is never remembered), and a qemu's is remembered by start time.
    /// A start time is asked for only of a remembered PID and of a qemu (on macOS it is a syscall
    /// of its own, and most of a host's processes are neither).
    pub fn qemu_avds(&self) -> Vec<String> {
        let mut known = self.lock();
        let mut names = Vec::new();
        for pid in self.host.pids() {
            let remembered = known.by_pid.get(&pid).and_then(|s| (self.host.start(pid) == Some(s.start)).then(|| s.args.clone()));
            let args = match remembered {
                Some(args) => args,
                None => {
                    let Some(args) = self.host.args(pid) else { continue };
                    if !args.contains("qemu") {
                        continue;
                    }
                    // Remembered only when the start time and command line are one process's:
                    // the same start before and after the line is read again.
                    if let Some(start) = self.host.start(pid)
                        && let Some(again) = self.host.args(pid)
                        && is_final(&again)
                        && self.host.start(pid) == Some(start)
                    {
                        known.by_pid.insert(pid, Seen { start, args: again, listening: None });
                    }
                    args
                }
            };
            if !args.contains("qemu") {
                continue;
            }
            let words: Vec<&str> = args.split_whitespace().collect();
            names.extend(words.windows(2).filter(|w| w[0] == "-avd").map(|w| w[1].to_owned()));
        }
        names.sort_unstable();
        names.dedup();
        names
    }

    fn lock(&self) -> MutexGuard<'_, Known> {
        self.known.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The stock emulators running among `avds` (name and directory, as [`Env::content_dir`]
    /// resolves them), given the `advertised` instances ([`emu_avd::running_instances_in`]): an AVD
    /// a simee `emu` advertised is left out, and a stock advertisement is checked first
    /// ([`Env::stock_instances_among_with`]). Asks the host only about a PID not seen at its
    /// current start time. Forgets emulators no lock or advertisement names any more.
    pub fn instances<'a>(&self, avds: impl IntoIterator<Item = (&'a str, &'a Path)>, advertised: &[Running]) -> Vec<Running> {
        self.scan(avds, advertised, true)
    }

    /// [`StockCache::instances`] for the one AVD `name`: its lock only.
    pub fn instance(&self, env: &Env, name: &str, advertised: &[Running]) -> Option<Running> {
        let dir = env.content_dir(name).ok()?;
        self.scan([(name, dir.as_path())], advertised, false).pop()
    }

    fn scan<'a>(&self, avds: impl IntoIterator<Item = (&'a str, &'a Path)>, advertised: &[Running], forget: bool) -> Vec<Running> {
        let mut known = self.lock();
        let avds: Vec<(&str, &Path)> = avds.into_iter().collect();
        let touched = std::cell::RefCell::new(HashSet::new());
        // Every PID whose command line was a qemu's in this lookup.
        let qemus = std::cell::RefCell::new(HashSet::new());
        let table = std::cell::RefCell::new(std::mem::take(&mut known.by_pid));
        let args = |pid: i32| {
            touched.borrow_mut().insert(pid);
            let start = self.host.start(pid);
            if let (Some(start), Some(s)) = (start, table.borrow().get(&pid))
                && s.start == start
            {
                qemus.borrow_mut().insert(pid);
                return Some(s.args.clone());
            }
            let a = self.host.args(pid)?;
            if a.contains("qemu") {
                qemus.borrow_mut().insert(pid);
            }
            // Only a qemu's command line is final (a launcher about to exec one is asked again),
            // and only when the PID kept its process while it was read.
            if is_final(&a)
                && let Some(start) = start
                && self.host.start(pid) == Some(start)
            {
                table.borrow_mut().insert(pid, Seen { start, args: a.clone(), listening: None });
            }
            Some(a)
        };
        let listening = |pid: i32| {
            let start = self.host.start(pid);
            let known = table.borrow().get(&pid).filter(|s| start == Some(s.start)).and_then(|s| s.listening.clone());
            if let Some(ports) = known {
                return ports;
            }
            let ports = self.host.listening(pid);
            if emu_avd::console_port_from_listening(&ports).is_some()
                && let Some(s) = table.borrow_mut().get_mut(&pid).filter(|s| start == Some(s.start))
            {
                s.listening = Some(ports.clone());
            }
            ports
        };
        // The host-wide scan, asked for only when an AVD needs it: the last one's qemu PIDs while
        // it is fresh, else every PID (and what it finds is remembered).
        let rescanned = std::cell::RefCell::new(None);
        let memo = std::cell::RefCell::new(std::mem::take(&mut known.scan));
        let pids = || {
            let now = (self.now)();
            let signal = Signal::read(avds.iter().copied());
            match memo.borrow().plan(now, &signal) {
                Plan::Reuse(pids) => pids,
                Plan::Rescan => {
                    *rescanned.borrow_mut() = Some((now, signal));
                    self.host.pids()
                }
            }
        };
        let found =
            Env::stock_instances_in_with(avds.iter().copied(), advertised, &Probe { args: &args, listening: &listening, pids: &pids });
        let qemus = qemus.into_inner();
        let mut memo = memo.into_inner();
        match rescanned.into_inner() {
            Some((at, signal)) => memo.scanned(at, signal, qemus.iter().copied().collect()),
            None => memo.retain(|pid| qemus.contains(&pid) || !touched.borrow().contains(&pid)),
        }
        known.scan = memo;
        known.by_pid = table.into_inner();
        if forget {
            let touched = touched.into_inner();
            known.by_pid.retain(|pid, _| touched.contains(pid));
        }
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

    /// What a fake process looks like to the host.
    #[derive(Clone)]
    struct Proc {
        start: u64,
        args: String,
        ports: Vec<u16>,
    }

    /// A host whose process table the test writes, counting how often it is asked.
    #[derive(Default)]
    struct FakeHost {
        procs: Mutex<BTreeMap<i32, Proc>>,
        /// Whether the host can't say when a process started.
        no_start: AtomicBool,
        /// Whether every `start` answer differs (a PID that changed process while it was read).
        shifting: AtomicBool,
        shifts: AtomicU64,
        starts: AtomicUsize,
        args: AtomicUsize,
        lsof: AtomicUsize,
        scans: AtomicUsize,
    }

    impl Host for FakeHost {
        fn start(&self, pid: i32) -> Option<u64> {
            self.starts.fetch_add(1, Ordering::SeqCst);
            let start = self.procs.lock().expect("procs").get(&pid)?.start;
            if self.no_start.load(Ordering::SeqCst) {
                return None;
            }
            Some(if self.shifting.load(Ordering::SeqCst) { start + 1000 * self.shifts.fetch_add(1, Ordering::SeqCst) } else { start })
        }
        fn args(&self, pid: i32) -> Option<String> {
            self.args.fetch_add(1, Ordering::SeqCst);
            self.procs.lock().expect("procs").get(&pid).map(|p| p.args.clone())
        }
        fn pids(&self) -> Vec<i32> {
            self.scans.fetch_add(1, Ordering::SeqCst);
            self.procs.lock().expect("procs").keys().copied().collect()
        }
        fn listening(&self, pid: i32) -> Vec<u16> {
            self.lsof.fetch_add(1, Ordering::SeqCst);
            self.procs.lock().expect("procs").get(&pid).map(|p| p.ports.clone()).unwrap_or_default()
        }
    }

    impl FakeHost {
        /// Process `pid`, started at tick `start`, as a qemu for `avd`, with or without `-port`.
        fn qemu(&self, pid: u32, start: u64, avd: &str, port: Option<u16>) {
            let args = match port {
                Some(p) => format!("/sdk/emulator/qemu/darwin-aarch64/qemu-system-aarch64-headless -avd {avd} -port {p}"),
                None => format!("/sdk/emulator/qemu/darwin-aarch64/qemu-system-aarch64-headless -avd {avd} -no-window"),
            };
            self.procs.lock().expect("procs").insert(pid as i32, Proc { start, args, ports: Vec::new() });
        }
        fn other(&self, pid: u32, start: u64, args: &str) {
            self.procs.lock().expect("procs").insert(pid as i32, Proc { start, args: args.into(), ports: Vec::new() });
        }
        fn listen(&self, pid: u32, ports: &[u16]) {
            self.procs.lock().expect("procs").get_mut(&(pid as i32)).expect("process").ports = ports.to_vec();
        }
        /// (command lines, listening sockets) asked for.
        fn asked(&self) -> (usize, usize) {
            (self.args.load(Ordering::SeqCst), self.lsof.load(Ordering::SeqCst))
        }
    }

    struct Home(PathBuf);

    impl Drop for Home {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).ok();
        }
    }

    /// An AVD home with AVDs `names`, none running.
    fn home(tag: &str, names: &[&str]) -> (Home, Env) {
        let root = std::env::temp_dir().join(format!("sa-listing-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for name in names {
            let dir = root.join(format!("{name}.avd"));
            std::fs::create_dir_all(&dir).expect("avd dir");
            std::fs::write(root.join(format!("{name}.ini")), format!("path={}\n", dir.display())).expect("pointer");
        }
        let env = Env { sdk_root: None, avd_home: root.clone() };
        (Home(root), env)
    }

    /// Stock's lock: the qemu PID, then a NUL.
    fn lock(env: &Env, name: &str, pid: u32) {
        std::fs::write(env.avd_home.join(format!("{name}.avd/hardware-qemu.ini.lock")), format!("{pid}\0")).expect("lock");
    }

    fn unlock(env: &Env, name: &str) {
        std::fs::remove_file(env.avd_home.join(format!("{name}.avd/hardware-qemu.ini.lock"))).expect("unlock");
    }

    fn names(found: &[Running]) -> Vec<&str> {
        found.iter().map(|r| r.avd_name.as_str()).collect()
    }

    /// A process of our own that lives until killed, standing in for a qemu.
    fn process() -> std::process::Child {
        std::process::Command::new("sleep").arg("60").spawn().expect("sleep")
    }

    fn stop(mut child: std::process::Child) {
        child.kill().expect("kill");
        child.wait().expect("wait");
    }

    fn cache(host: &Arc<FakeHost>) -> StockCache {
        StockCache::new(host.clone())
    }

    fn all(stock: &StockCache, env: &Env, skip: &[Running]) -> Vec<Running> {
        stock.instances(avds(env).iter().map(|(n, d)| (n.as_str(), d.as_path())), skip)
    }

    fn avds(env: &Env) -> Vec<(String, PathBuf)> {
        env.list_avds().into_iter().filter_map(|n| Some((n.clone(), env.content_dir(&n).ok()?))).collect()
    }

    /// A cache on a clock the test moves (`tick` milliseconds after a fixed start).
    fn cache_at(host: &Arc<FakeHost>, tick: &Arc<AtomicU64>) -> StockCache {
        let t0 = std::time::Instant::now();
        let tick = tick.clone();
        StockCache::with_clock(host.clone(), Box::new(move || t0 + std::time::Duration::from_millis(tick.load(Ordering::SeqCst))))
    }

    #[test]
    fn androids_sharing_a_cache_share_one_host_scan() {
        let (_home, env) = home("shared", &["ro"]);
        std::fs::write(env.avd_home.join("ro.avd/multiinstance.lock"), b"").expect("lock");
        let host = Arc::new(FakeHost::default());
        host.qemu(900_001, 7, "ro", Some(5556));
        let stock = Arc::new(cache(&host));
        // One `Android` a connection, as a server makes them. Each reads advertisements from the
        // test's own directory, never the host's (a real emulator there would show up).
        let connect = |env: Env| {
            let mut android = crate::Android::with_stock(env.clone(), stock.clone());
            android.running_dir = Some(env.avd_home.join("running"));
            android
        };
        let first = connect(env.clone());
        let found = first.running();
        assert!(found.iter().any(|r| r.avd_name == "ro" && r.pid == 900_001), "{found:?}");
        assert_eq!(host.scans.load(Ordering::SeqCst), 1);
        for _ in 0..3 {
            let next = connect(env.clone());
            assert_eq!(next.running(), found);
        }
        assert_eq!(host.scans.load(Ordering::SeqCst), 1, "later connections reuse the scan");
        // A new emulator's lock is seen by the next call at once; a stopped one is gone.
        host.qemu(900_002, 8, "ro", Some(5558));
        host.procs.lock().expect("procs").remove(&900_001);
        assert!(connect(env).running().is_empty());
    }

    #[test]
    fn the_process_wide_cache_is_one_cache() {
        assert!(Arc::ptr_eq(&shared(), &shared()));
        assert!(Arc::ptr_eq(&crate::Android::default().stock, &crate::Android::from_env().stock));
    }

    #[test]
    fn a_read_only_scan_is_reused_until_it_is_stale_or_a_lock_file_changes() {
        let (_home, env) = home("scan", &["late", "ro"]);
        for name in ["late", "ro"] {
            std::fs::write(env.avd_home.join(format!("{name}.avd/multiinstance.lock")), b"").expect("lock");
        }
        let host = Arc::new(FakeHost::default());
        host.qemu(900_001, 7, "ro", Some(5556));
        for pid in 900_100..900_110 {
            host.other(pid, 9, "/usr/bin/vim notes.txt");
        }
        let tick = Arc::new(AtomicU64::new(0));
        let stock = cache_at(&host, &tick);
        let found = all(&stock, &env, &[]);
        assert_eq!(names(&found), ["ro"]);
        assert_eq!(host.scans.load(Ordering::SeqCst), 1);
        let asked = host.asked();

        // Nothing changed: the second listing and a lookup list no process table and read no
        // other program's command line.
        tick.store(500, Ordering::SeqCst);
        assert_eq!(all(&stock, &env, &[]), found);
        assert_eq!(stock.instance(&env, "ro", &[]), Some(found[0].clone()));
        assert_eq!(host.scans.load(Ordering::SeqCst), 1, "a fresh scan with an unchanged signal is reused");
        assert_eq!(host.asked(), asked, "the remembered qemu is known by its start time");

        // A read-only emulator started since writes no lock stock touches: it shows once the scan
        // is older than its TTL.
        host.qemu(900_002, 8, "late", Some(5558));
        tick.store(1000, Ordering::SeqCst);
        assert_eq!(names(&all(&stock, &env, &[])), ["ro"], "not yet: the scan is fresh");
        tick.store(1000 + emu_avd::stock_scan::SCAN_TTL.as_millis() as u64, Ordering::SeqCst);
        assert_eq!(names(&all(&stock, &env, &[])), ["late", "ro"]);
        assert_eq!(host.scans.load(Ordering::SeqCst), 2);

        // One that stops is gone at the next lookup, with no new scan.
        host.procs.lock().expect("procs").remove(&900_001);
        assert_eq!(names(&all(&stock, &env, &[])), ["late"]);
        assert_eq!(host.scans.load(Ordering::SeqCst), 2);

        // A lock file that changes makes the scan stale at once.
        host.qemu(900_003, 10, "ro", Some(5560));
        let file = std::fs::File::options().write(true).open(env.avd_home.join("ro.avd/multiinstance.lock")).expect("open");
        file.set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(5)).expect("mtime");
        assert_eq!(names(&all(&stock, &env, &[])), ["late", "ro"]);
        assert_eq!(host.scans.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn a_read_only_emulator_is_found_without_a_pid_lock_and_one_is_chosen_for_both_calls() {
        let (_home, env) = home("ro", &["ro", "idle", "fresh"]);
        for name in ["ro", "idle"] {
            std::fs::write(env.avd_home.join(format!("{name}.avd/multiinstance.lock")), b"").expect("lock");
        }
        let host = Arc::new(FakeHost::default());
        host.qemu(900_002, 8, "ro", Some(5558));
        host.qemu(900_001, 7, "ro", Some(5556));
        host.other(900_003, 9, "/usr/bin/vim notes.txt");
        let stock = cache(&host);
        let found = all(&stock, &env, &[]);
        assert_eq!(names(&found), ["ro"], "one instance per AVD; `idle` runs nothing, `fresh` never ran");
        assert_eq!((found[0].pid, found[0].console_port, found[0].adb_port), (900_001, 5556, 5557));
        assert_eq!(stock.instance(&env, "ro", &[]), Some(found[0].clone()), "a lookup picks the listed instance");
        assert_eq!(all(&stock, &env, &[]), found, "remembered");
        host.procs.lock().expect("procs").clear();
        assert!(all(&stock, &env, &[]).is_empty(), "a stopped emulator is gone");
    }

    #[test]
    fn a_known_emulator_is_listed_again_without_asking_the_host_about_it() {
        let (_home, env) = home("hit", &["a", "b", "idle"]);
        let (qa, qb) = (process(), process());
        lock(&env, "a", qa.id());
        lock(&env, "b", qb.id());
        let host = Arc::new(FakeHost::default());
        host.qemu(qa.id(), 100, "a", Some(5750));
        // `b` was started without `-port`: its listening sockets say.
        host.qemu(qb.id(), 200, "b", None);
        host.listen(qb.id(), &[5563, 5562, 51000]);
        let stock = cache(&host);
        let first = all(&stock, &env, &[]);
        assert_eq!(names(&first), ["a", "b"]);
        assert_eq!(host.asked(), (2, 1), "each process's command line once, and the one without -port its sockets");
        for _ in 0..3 {
            assert_eq!(all(&stock, &env, &[]), first);
        }
        assert_eq!(host.asked(), (2, 1), "known qemus are not asked about again");
        // One device: answered the same way, no host question either.
        let a = stock.instance(&env, "a", &[]).expect("a");
        assert_eq!((a.console_port, a.adb_port, a.pid), (5750, 5751, qa.id() as i32));
        assert_eq!(stock.instance(&env, "b", &[]).map(|r| r.console_port), Some(5562));
        assert_eq!(host.asked(), (2, 1));
        stop(qa);
        stop(qb);
    }

    #[test]
    fn an_emulator_that_stops_is_gone_at_the_next_lookup() {
        let (_home, env) = home("stop", &["a", "b"]);
        let (qa, qb) = (process(), process());
        lock(&env, "a", qa.id());
        lock(&env, "b", qb.id());
        let host = Arc::new(FakeHost::default());
        host.qemu(qa.id(), 100, "a", Some(5750));
        host.qemu(qb.id(), 200, "b", Some(5562));
        let stock = cache(&host);
        assert_eq!(names(&all(&stock, &env, &[])), ["a", "b"]);
        // `a` shuts down cleanly: its lock goes, then its process.
        unlock(&env, "a");
        stop(qa);
        assert_eq!(names(&all(&stock, &env, &[])), ["b"]);
        assert!(stock.instance(&env, "a", &[]).is_none());
        assert_eq!(stock.lock().by_pid.len(), 1, "what no lock names any more is forgotten");
        // `b` dies without removing its lock: a dead PID is never an emulator, listed or looked up.
        let pid_b = qb.id();
        stop(qb);
        assert!(stock.instance(&env, "b", &[]).is_none(), "a remembered emulator whose PID died");
        assert!(all(&stock, &env, &[]).is_empty());
        // A new emulator between calls is found by the next one.
        let qc = process();
        lock(&env, "a", qc.id());
        host.qemu(qc.id(), 300, "a", Some(5760));
        let found = all(&stock, &env, &[]);
        assert_eq!(names(&found), ["a"]);
        assert_eq!(found[0].console_port, 5760);
        assert_ne!(found[0].pid, pid_b as i32);
        stop(qc);
    }

    #[test]
    fn a_reused_pid_is_not_the_emulator_remembered_under_it() {
        let (_home, env) = home("reuse", &["a", "b"]);
        let q = process();
        lock(&env, "a", q.id());
        let host = Arc::new(FakeHost::default());
        host.qemu(q.id(), 100, "a", Some(5750));
        let stock = cache(&host);
        assert_eq!(names(&all(&stock, &env, &[])), ["a"]);
        // The emulator died without removing its lock and the kernel gave its PID to a vim: the
        // PID lives, with a later start, and is no qemu.
        host.other(q.id(), 900, "/usr/bin/vim notes.txt");
        assert!(all(&stock, &env, &[]).is_empty(), "same PID, new process");
        assert!(stock.instance(&env, "a", &[]).is_none());
        // Handed to a qemu of another AVD, or to one for this AVD on other ports: what that
        // process says, not what was remembered.
        host.qemu(q.id(), 950, "b", Some(5800));
        assert!(all(&stock, &env, &[]).is_empty(), "a qemu, but for b");
        host.qemu(q.id(), 990, "a", Some(5900));
        let found = all(&stock, &env, &[]);
        assert_eq!(found.first().map(|r| r.console_port), Some(5900), "the old ports are not remembered");
        stop(q);
    }

    #[test]
    fn the_qemu_pass_asks_a_non_qemu_only_for_its_command_line() {
        let host = Arc::new(FakeHost::default());
        host.other(10, 1, "/usr/bin/sleep 600");
        host.other(11, 2, "/bin/zsh -l");
        host.qemu(12, 3, "pixel", None);
        host.other(13, 4, "/usr/sbin/sshd -avd other");
        let cache = StockCache::new(host.clone());
        assert_eq!(cache.qemu_avds(), ["pixel"]);
        // macOS reads a start time with its own syscall: only a qemu's is needed, to remember it.
        // (Twice, around a second read of its line, so what is remembered is one process's.)
        assert_eq!(host.starts.load(Ordering::SeqCst), 2, "start times for the qemu alone");
        assert_eq!(host.args.load(Ordering::SeqCst), 5);
        assert_eq!(cache.qemu_avds(), ["pixel"]);
        assert_eq!(host.starts.load(Ordering::SeqCst), 3, "the remembered qemu's start, to match its entry");
        assert_eq!(host.args.load(Ordering::SeqCst), 8, "the remembered qemu's command line is not read again");
        // A PID that changed process is read again: a non-qemu now.
        host.other(12, 9, "/usr/bin/true");
        assert!(cache.qemu_avds().is_empty());
    }

    #[test]
    fn a_pid_that_is_not_a_qemu_for_the_avd_is_asked_about_every_time() {
        let (_home, env) = home("notqemu", &["a"]);
        let other = process();
        lock(&env, "a", other.id());
        let host = Arc::new(FakeHost::default());
        host.other(other.id(), 100, "/usr/bin/vim notes.txt");
        let stock = cache(&host);
        assert!(all(&stock, &env, &[]).is_empty());
        assert!(all(&stock, &env, &[]).is_empty());
        assert_eq!(host.asked().0, 2, "a non-qemu answer is not remembered");
        // A launcher that has since exec'd its qemu is found.
        host.qemu(other.id(), 101, "a", Some(5770));
        assert_eq!(names(&all(&stock, &env, &[])), ["a"]);
        stop(other);
    }

    /// #4949: exec keeps the PID and the start time, so a launcher's line mustn't be kept.
    #[test]
    fn a_launcher_that_names_qemu_is_asked_again_after_its_exec() {
        let (_home, env) = home("launcher", &["a"]);
        let q = process();
        lock(&env, "a", q.id());
        let host = Arc::new(FakeHost::default());
        host.other(q.id(), 100, "/bin/sh /opt/run-qemu.sh --log /tmp/qemu-system.log");
        let stock = cache(&host);
        assert!(all(&stock, &env, &[]).is_empty() && stock.qemu_avds().is_empty());
        host.qemu(q.id(), 100, "a", Some(5770));
        assert_eq!(names(&all(&stock, &env, &[])), ["a"], "the same start time, another line");
        assert_eq!(stock.qemu_avds(), ["a"]);
        stop(q);
    }

    #[test]
    fn a_qemus_own_program_name_makes_its_line_final() {
        for line in [
            "/sdk/emulator/qemu/darwin-aarch64/qemu-system-aarch64 -avd a",
            "/Users/me/My SDK/emulator/qemu/darwin-aarch64/qemu-system-aarch64-headless @a",
            r"C:\sdk\emulator\qemu\windows-x86_64\qemu-system-x86_64.exe -avd a",
        ] {
            assert!(is_final(line), "{line}");
        }
        for line in ["/bin/sh /opt/run-qemu.sh -avd a", "/sdk/emulator/emulator -avd qemu-system", "/opt/qemu-system/launch -avd a", ""] {
            assert!(!is_final(line), "{line}");
        }
    }

    #[test]
    fn nothing_is_remembered_about_a_process_whose_start_the_host_cannot_say() {
        let (_home, env) = home("nostart", &["a"]);
        let q = process();
        lock(&env, "a", q.id());
        let host = Arc::new(FakeHost::default());
        host.qemu(q.id(), 100, "a", Some(5750));
        host.no_start.store(true, Ordering::SeqCst);
        let stock = cache(&host);
        assert_eq!(names(&all(&stock, &env, &[])), ["a"]);
        assert_eq!(names(&all(&stock, &env, &[])), ["a"]);
        assert_eq!(host.asked().0, 2, "asked each time: without a start time a reused PID couldn't be told");
        assert!(stock.lock().by_pid.is_empty());
        // A PID that changes process between the two start reads isn't remembered either.
        host.no_start.store(false, Ordering::SeqCst);
        host.shifting.store(true, Ordering::SeqCst);
        assert_eq!(names(&all(&stock, &env, &[])), ["a"]);
        assert!(stock.lock().by_pid.is_empty());
        stop(q);
    }

    #[test]
    fn a_stock_37_advertisement_is_used_beside_a_36_style_lock() {
        let (home_dir, env) = home("ad37", &["new", "old"]);
        let running = home_dir.0.join("running");
        std::fs::create_dir_all(&running).expect("running dir");
        let (qn, qo) = (process(), process());
        // 37 with gRPC: `pid_<pid>.ini` as stock 37.2.13 writes it, no `-port` on its command line.
        std::fs::write(
            running.join(format!("pid_{}.ini", qn.id())),
            format!(
                "emulator.build=16740729\navd.id=new\nemulator.version=37.2.13.0\nport.serial=5760\nport.adb=5761\n\
                 avd.name=new\navd.dir={}\ngrpc.port=8760\n",
                env.avd_home.join("new.avd").display()
            ),
        )
        .expect("ad");
        // 36: the PID lock alone.
        lock(&env, "old", qo.id());
        let host = Arc::new(FakeHost::default());
        host.qemu(qn.id(), 1, "new", None);
        host.qemu(qo.id(), 2, "old", Some(5770));
        let stock = cache(&host);
        let advertised = emu_avd::running_instances_in(&running);
        let found = all(&stock, &env, &advertised);
        let got: Vec<(&str, u16, bool)> = found.iter().map(|r| (r.avd_name.as_str(), r.console_port, r.simee)).collect();
        assert_eq!(got, [("new", 5760, false), ("old", 5770, false)]);
        assert_eq!(host.asked().1, 0, "the advertisement gave the ports: no listening probe");
        // The advertised process exits: its file, left behind, lists nothing.
        let pid = qn.id();
        stop(qn);
        assert!(all(&stock, &env, &emu_avd::running_instances_in(&running)).iter().all(|r| r.pid != pid as i32));
        stop(qo);
    }

    #[test]
    fn ports_are_asked_again_until_a_console_and_adb_pair_listens() {
        let (_home, env) = home("ports", &["a"]);
        let q = process();
        lock(&env, "a", q.id());
        let host = Arc::new(FakeHost::default());
        host.qemu(q.id(), 100, "a", None);
        let stock = cache(&host);
        // Booting: nothing listens yet, so it isn't listed.
        assert!(all(&stock, &env, &[]).is_empty());
        host.listen(q.id(), &[5554, 5555]);
        assert_eq!(all(&stock, &env, &[]).first().map(|r| r.console_port), Some(5554));
        assert_eq!(host.asked(), (1, 2), "the command line was remembered, the empty ports were not");
        assert_eq!(all(&stock, &env, &[]).len(), 1);
        assert_eq!(host.asked(), (1, 2), "and now the ports are");
        stop(q);
    }

    #[test]
    fn the_listing_matches_an_unremembered_one() {
        let (_home, env) = home("same", &["a", "b", "dead", "idle", "simee"]);
        let (qa, qb, qs) = (process(), process(), process());
        lock(&env, "a", qa.id());
        lock(&env, "b", qb.id());
        lock(&env, "dead", 999_999_999);
        lock(&env, "simee", qs.id());
        let host = Arc::new(FakeHost::default());
        host.qemu(qa.id(), 1, "a", Some(5750));
        host.qemu(qb.id(), 2, "b", None);
        host.listen(qb.id(), &[5567, 5566]);
        host.qemu(qs.id(), 3, "simee", Some(5600));
        let skip = [Running { pid: 1, avd_name: "simee".into(), console_port: 5600, adb_port: 5601, avd_dir: None, simee: true }];
        let plain = env.stock_instances_among_with(
            &env.list_avds(),
            &skip,
            &Probe { args: &|pid| host.args(pid), listening: &|pid| host.listening(pid), pids: &|| host.pids() },
        );
        assert_eq!(names(&plain), ["a", "b"]);
        let stock = cache(&host);
        assert_eq!(all(&stock, &env, &skip), plain);
        assert_eq!(all(&stock, &env, &skip), plain, "remembered");
        assert!(stock.instance(&env, "simee", &skip).is_none(), "a skipped AVD is simee's");
        // Another AVD home's lookups never answer for this one.
        let other = Env { sdk_root: None, avd_home: Path::new("/nonexistent-avd-home").to_owned() };
        assert!(stock.instance(&other, "a", &[]).is_none());
        stop(qa);
        stop(qb);
        stop(qs);
    }
}
