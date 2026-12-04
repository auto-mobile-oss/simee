//! When a stock-emulator lookup may reuse its last host-wide process scan (#256).
//!
//! A stock emulator run with `-read-only` writes no PID lock (#822), so an AVD that has run
//! (`multiinstance.lock`) with no live PID lock is looked for among every process on the host
//! ([`Probe::pids`](crate::Probe::pids)): a command line per PID, ~1300 of them on a busy Mac, on
//! every `devices` call and every call naming such an AVD. [`ScanMemo`] remembers which PIDs that
//! scan found to be qemu processes and hands them back instead of the host's whole table while
//! the scan is fresh: younger than its TTL, and taken under the same [`Signal`] (the AVDs looked
//! at and their lock files' presence and modification times).
//!
//! The memo only narrows which PIDs are looked at. The caller still checks each remembered PID
//! (alive, still a qemu for the AVD), so a stopped emulator is gone at the next lookup; only a
//! newly started `-read-only` one, which changes no lock file stock writes, waits for the TTL.
//! An emulator that writes its PID lock is read from the lock on every call, as before.
//!
//! The decisions are pure: the caller reads the clock and passes it in, and the lock files are
//! read by [`Signal::read`] alone.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

/// How long a host-wide scan is reused when nothing it depends on changed.
pub const SCAN_TTL: Duration = Duration::from_secs(2);

/// One AVD's lock files as a lookup saw them: the AVD's name and directory (a memo shared by
/// several AVD homes never mistakes one home's AVD for another's), and the modification time of its
/// `hardware-qemu.ini.lock` and `multiinstance.lock` (`None` where the file is missing).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LockStamp {
    pub name: String,
    pub dir: PathBuf,
    pub pid_lock: Option<SystemTime>,
    pub instance_lock: Option<SystemTime>,
}

impl LockStamp {
    /// AVD `name`'s lock files in its directory `dir`, read now (two `stat`s).
    pub fn read(name: &str, dir: &Path) -> LockStamp {
        let mtime = |file: &str| std::fs::metadata(dir.join(file)).and_then(|m| m.modified()).ok();
        LockStamp {
            name: name.to_owned(),
            dir: dir.to_owned(),
            pid_lock: mtime("hardware-qemu.ini.lock"),
            instance_lock: mtime("multiinstance.lock"),
        }
    }
}

/// What a scan depends on besides the clock: every AVD a lookup looked at, in order, with its
/// lock files. A different AVD set, or a lock file that appeared, went or was rewritten, makes
/// the last scan stale.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Signal(pub Vec<LockStamp>);

impl Signal {
    /// The signal for `avds` (name and directory), read now.
    pub fn read<'a>(avds: impl IntoIterator<Item = (&'a str, &'a Path)>) -> Signal {
        Signal(avds.into_iter().map(|(name, dir)| LockStamp::read(name, dir)).collect())
    }

    /// Whether `self` covers what `other` looks at: the same AVDs and lock files, or the AVDs
    /// `other` names alone (a lookup of one AVD is fresh against a listing that saw it unchanged).
    fn covers(&self, other: &Signal) -> bool {
        other.0.iter().all(|stamp| self.0.contains(stamp))
    }
}

/// What a lookup should do for its host-wide scan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Plan {
    /// Look at these PIDs only: the qemu processes the last scan found, still fresh.
    Reuse(Vec<i32>),
    /// List every PID on the host, then report what was found with [`ScanMemo::scanned`].
    Rescan,
}

#[derive(Debug)]
struct Last {
    at: Instant,
    signal: Signal,
    qemus: Vec<i32>,
}

/// The last host-wide scan's qemu PIDs, and when and under what [`Signal`] it was taken.
#[derive(Debug)]
pub struct ScanMemo {
    ttl: Duration,
    last: Option<Last>,
}

impl Default for ScanMemo {
    fn default() -> Self {
        ScanMemo::new(SCAN_TTL)
    }
}

impl ScanMemo {
    /// A memo whose scans stay fresh for `ttl`.
    pub fn new(ttl: Duration) -> ScanMemo {
        ScanMemo { ttl, last: None }
    }

    /// Whether a lookup at `now` under `signal` may reuse the last scan. A clock that went
    /// backwards (`now` before the scan) counts as stale.
    pub fn plan(&self, now: Instant, signal: &Signal) -> Plan {
        match &self.last {
            Some(last) if last.signal.covers(signal) && now.checked_duration_since(last.at).is_some_and(|age| age < self.ttl) => {
                Plan::Reuse(last.qemus.clone())
            }
            _ => Plan::Rescan,
        }
    }

    /// A host-wide scan at `now` under `signal` found the qemu processes `qemus`.
    pub fn scanned(&mut self, now: Instant, signal: Signal, qemus: Vec<i32>) {
        self.last = Some(Last { at: now, signal, qemus });
    }

    /// A reused scan's PIDs that turned out not to be qemu processes any more (gone, or reused by
    /// another program) are dropped; the scan stays as old as it was.
    pub fn retain(&mut self, keep: impl Fn(i32) -> bool) {
        if let Some(last) = &mut self.last {
            last.qemus.retain(|&pid| keep(pid));
        }
    }

    /// Forgets the last scan: the next lookup that needs one scans the host.
    pub fn forget(&mut self) {
        self.last = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn stamp(name: &str, pid_lock: Option<u64>, instance_lock: Option<u64>) -> LockStamp {
        let t = |s: u64| SystemTime::UNIX_EPOCH + Duration::from_secs(s);
        LockStamp {
            name: name.into(),
            dir: PathBuf::from("/avd").join(name),
            pid_lock: pid_lock.map(t),
            instance_lock: instance_lock.map(t),
        }
    }

    /// A lookup the way the caller makes one: reuse when fresh, else scan `host` and report it.
    /// Returns the PIDs looked at.
    fn lookup(memo: &mut ScanMemo, now: Instant, signal: &Signal, host: &[i32], scans: &Cell<usize>) -> Vec<i32> {
        match memo.plan(now, signal) {
            Plan::Reuse(pids) => pids,
            Plan::Rescan => {
                scans.set(scans.get() + 1);
                memo.scanned(now, signal.clone(), host.to_vec());
                host.to_vec()
            }
        }
    }

    #[test]
    fn a_second_lookup_with_an_unchanged_signal_does_not_rescan() {
        let t0 = Instant::now();
        let signal = Signal(vec![stamp("a", None, Some(10)), stamp("b", None, None)]);
        let mut memo = ScanMemo::default();
        let scans = Cell::new(0);
        assert_eq!(lookup(&mut memo, t0, &signal, &[41, 42], &scans), [41, 42]);
        assert_eq!(scans.get(), 1);
        // The host changed, but nothing the memo watches did: the remembered PIDs are reused.
        assert_eq!(lookup(&mut memo, t0 + Duration::from_millis(500), &signal, &[41, 42, 43], &scans), [41, 42]);
        assert_eq!(lookup(&mut memo, t0 + SCAN_TTL - Duration::from_nanos(1), &signal, &[], &scans), [41, 42]);
        assert_eq!(scans.get(), 1);
    }

    #[test]
    fn a_scan_older_than_the_ttl_is_taken_again() {
        let t0 = Instant::now();
        let signal = Signal(vec![stamp("a", None, Some(10))]);
        let mut memo = ScanMemo::new(Duration::from_secs(1));
        let scans = Cell::new(0);
        lookup(&mut memo, t0, &signal, &[41], &scans);
        assert_eq!(lookup(&mut memo, t0 + Duration::from_secs(1), &signal, &[41, 43], &scans), [41, 43]);
        assert_eq!(scans.get(), 2);
        // The new scan is fresh from its own time.
        assert_eq!(lookup(&mut memo, t0 + Duration::from_millis(1500), &signal, &[], &scans), [41, 43]);
        assert_eq!(scans.get(), 2);
    }

    #[test]
    fn a_clock_that_went_backwards_rescans() {
        let t0 = Instant::now() + Duration::from_secs(60);
        let signal = Signal::default();
        let mut memo = ScanMemo::default();
        memo.scanned(t0, signal.clone(), vec![41]);
        assert_eq!(memo.plan(t0 - Duration::from_secs(1), &signal), Plan::Rescan);
    }

    #[test]
    fn a_lock_file_that_changes_rescans_at_once() {
        let t0 = Instant::now();
        let soon = t0 + Duration::from_millis(10);
        let mut memo = ScanMemo::default();
        let before = Signal(vec![stamp("a", None, Some(10)), stamp("b", Some(20), Some(20))]);
        memo.scanned(t0, before.clone(), vec![41]);
        assert_eq!(memo.plan(soon, &before), Plan::Reuse(vec![41]));
        for after in [
            // A PID lock appeared, was rewritten or went.
            Signal(vec![stamp("a", Some(11), Some(10)), stamp("b", Some(20), Some(20))]),
            Signal(vec![stamp("a", None, Some(10)), stamp("b", Some(21), Some(20))]),
            Signal(vec![stamp("a", None, Some(10)), stamp("b", None, Some(20))]),
            // The instance lock was rewritten, or an AVD ran for the first time.
            Signal(vec![stamp("a", None, Some(12)), stamp("b", Some(20), Some(20))]),
            // An AVD was added.
            Signal(vec![stamp("a", None, Some(10)), stamp("b", Some(20), Some(20)), stamp("c", None, None)]),
        ] {
            assert_eq!(memo.plan(soon, &after), Plan::Rescan, "{after:?}");
        }
    }

    #[test]
    fn a_lookup_of_one_avd_reuses_a_listing_that_saw_it_unchanged() {
        let t0 = Instant::now();
        let soon = t0 + Duration::from_millis(10);
        let mut memo = ScanMemo::default();
        memo.scanned(t0, Signal(vec![stamp("a", None, Some(10)), stamp("b", None, Some(20))]), vec![41]);
        assert_eq!(memo.plan(soon, &Signal(vec![stamp("b", None, Some(20))])), Plan::Reuse(vec![41]));
        assert_eq!(memo.plan(soon, &Signal(vec![stamp("b", None, Some(21))])), Plan::Rescan);
        assert_eq!(memo.plan(soon, &Signal(vec![stamp("c", None, Some(20))])), Plan::Rescan);
    }

    #[test]
    fn pids_that_stopped_being_qemus_are_dropped_and_forget_clears() {
        let t0 = Instant::now();
        let signal = Signal::default();
        let mut memo = ScanMemo::default();
        memo.scanned(t0, signal.clone(), vec![41, 42, 43]);
        memo.retain(|pid| pid != 42);
        assert_eq!(memo.plan(t0, &signal), Plan::Reuse(vec![41, 43]));
        // Retaining keeps the scan's age.
        assert_eq!(memo.plan(t0 + SCAN_TTL, &signal), Plan::Rescan);
        memo.forget();
        assert_eq!(memo.plan(t0, &signal), Plan::Rescan);
    }

    #[test]
    fn a_fresh_memo_rescans() {
        assert_eq!(ScanMemo::default().plan(Instant::now(), &Signal::default()), Plan::Rescan);
    }

    #[test]
    fn lock_stamps_are_read_from_the_avd_directory() {
        let dir = std::env::temp_dir().join(format!("emu-avd-stamp-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let none = LockStamp::read("a", &dir);
        assert_eq!(none, LockStamp { name: "a".into(), dir: dir.clone(), pid_lock: None, instance_lock: None });
        std::fs::write(dir.join("multiinstance.lock"), b"").expect("lock");
        let ran = LockStamp::read("a", &dir);
        assert!(ran.pid_lock.is_none() && ran.instance_lock.is_some());
        assert_ne!(Signal(vec![none]), Signal::read([("a", dir.as_path())]));
        std::fs::remove_dir_all(&dir).ok();
    }
}
