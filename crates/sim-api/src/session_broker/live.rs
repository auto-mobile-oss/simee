//! What keeps a broker session (#5119), in files every simee process of the user reads: its last
//! call, its last heartbeat and whether a call is in flight. A session has a directory,
//! `<state dir>/broker/live/<session>/`:
//!
//! - `calls` is locked shared by every call in flight and dated at each one's start and end. The
//!   kernel drops a dead process's lock, so a crash leaves no call in flight, and no pid is compared.
//! - `heartbeat` is dated at each heartbeat.
//! - `lease` says how the device lease is kept, and is dated when it was last extended.
//! - `ending` is locked by whoever ends the session, so only one process resets its device.
//!
//! The dates are the files' modification times: a call costs a lock and two `futimens`, never a
//! write. A long call's process dates `calls` again at each of its scans, so after a crash the idle
//! window starts at most one scan (2 s) early.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::fs::{File, OpenOptions, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sim_core::broker::liveness::{MAX_ONE_SHOT_IDLE_MS, Rules, Seen};

const CALLS: &str = "calls";
const HEARTBEAT: &str = "heartbeat";
const LEASE: &str = "lease";
const ENDING: &str = "ending";

/// How long a call waits for a process that only looks whether the session's time is up. One that
/// holds `calls` longer is releasing the session.
const LOOK_WAIT: Duration = Duration::from_millis(250);
/// The longest a device lease can be asked for.
const MAX_LEASE_MS: u64 = 3_600_000;
/// The least time between two extensions of one device lease, each a synced write of the table.
const LEASE_PACE_MS: u64 = 60_000;

/// The calls in flight in this process, by the session's directory.
static IN_FLIGHT: Mutex<BTreeMap<PathBuf, u32>> = Mutex::new(BTreeMap::new());

thread_local! {
    /// How many sessions this thread is ending: the calls it makes for that carry the session's
    /// owner and aren't the client's.
    static ENDS: Cell<u32> = const { Cell::new(0) };
}

/// The device lease under a session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Lease {
    /// The device as the lease table keys it.
    pub device: String,
    pub owner: String,
    pub ttl_ms: u64,
    /// It is extended when it has less than this left.
    pub keep_ms: u64,
}

impl Lease {
    /// The lease lasts two idle windows, so one extended at a call outlives the window after it
    /// with no write for most calls. The device lease's own limit is an hour: under an idle window
    /// of an hour it can end up to a minute before the session does.
    pub fn new(device: &str, owner: &str, rules: Rules) -> Lease {
        // Never so short that a call would extend it each time.
        let ttl_ms = (2 * rules.idle_ms).clamp(2 * LEASE_PACE_MS, MAX_LEASE_MS);
        // The table keys a simulator by its lowercase UDID.
        let device = if sim_core::device::is_udid(device) { device.to_ascii_lowercase() } else { device.to_owned() };
        Lease { device, owner: owner.to_owned(), ttl_ms, keep_ms: rules.idle_ms.clamp(LEASE_PACE_MS, ttl_ms - LEASE_PACE_MS) }
    }

    pub fn ttl_s(&self) -> u64 {
        self.ttl_ms / 1000
    }
}

/// Extends a device lease ([`crate::lease::keep_session`], or a test's).
pub(super) type Keep<'a> = &'a dyn Fn(&Lease) -> Result<(), String>;

fn date(file: &File, ms: u64) -> io::Result<()> {
    file.set_modified(UNIX_EPOCH + Duration::from_millis(ms))
}

fn dated(path: &Path) -> Option<u64> {
    let at = std::fs::metadata(path).ok()?.modified().ok()?;
    at.duration_since(UNIX_EPOCH).ok().map(|d| d.as_millis() as u64)
}

fn open(path: &Path) -> io::Result<File> {
    OpenOptions::new().read(true).write(true).open(path)
}

fn in_flight() -> std::sync::MutexGuard<'static, BTreeMap<PathBuf, u32>> {
    IN_FLIGHT.lock().unwrap_or_else(|e| e.into_inner())
}

/// The sessions' directories.
pub(super) struct Live {
    dir: PathBuf,
}

impl Live {
    pub fn new(state: &Path) -> Live {
        Live { dir: state.join("broker").join("live") }
    }

    /// The session's directory; none for a name no session has (it comes from a caller's `owner`).
    fn of(&self, session: &str) -> Option<PathBuf> {
        let plain = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
        (!session.is_empty() && session.len() <= 64 && session.chars().all(plain)).then(|| self.dir.join(session))
    }

    /// Starts keeping a session whose last call and heartbeat were at `now`.
    pub fn start(&self, session: &str, lease: &Lease, now: u64) -> Result<(), String> {
        let dir = self.of(session).ok_or_else(|| format!("`{session}` can't name a session's files"))?;
        let make = || -> io::Result<()> {
            std::fs::create_dir_all(&dir)?;
            for name in [LEASE, HEARTBEAT, CALLS] {
                let mut file = File::create(dir.join(name))?;
                if name == LEASE {
                    io::Write::write_all(&mut file, serde_json::to_string(lease)?.as_bytes())?;
                }
                date(&file, now)?;
            }
            Ok(())
        };
        make().map_err(|e| format!("can't keep {}: {e}", dir.display()))
    }

    /// What was last seen of the session; none when it has no files.
    pub fn seen(&self, session: &str) -> Option<Seen> {
        let dir = self.of(session)?;
        Some(Seen { call_ms: dated(&dir.join(CALLS))?, heartbeat_ms: dated(&dir.join(HEARTBEAT))? })
    }

    /// Notes a heartbeat; false when the session has no files.
    pub fn heartbeat(&self, session: &str, now: u64) -> bool {
        self.of(session).and_then(|d| open(&d.join(HEARTBEAT)).ok()).is_some_and(|f| date(&f, now).is_ok())
    }

    /// Notes a call in the session, in flight until the returned value drops. None for a session
    /// with no files (one that ended: the lease gate judges the call); refused while it is released.
    pub fn enter<'c>(&self, session: &str, clock: &'c dyn Fn() -> u64, keep: Keep<'_>) -> Result<Option<InCall<'c>>, String> {
        if ENDS.with(Cell::get) > 0 {
            return Ok(None);
        }
        let Some(dir) = self.of(session) else { return Ok(None) };
        let path = dir.join(CALLS);
        let Ok(file) = open(&path) else { return Ok(None) };
        let asked = Instant::now();
        loop {
            match file.try_lock_shared() {
                Ok(()) => break,
                Err(TryLockError::WouldBlock) if asked.elapsed() < LOOK_WAIT => std::thread::sleep(Duration::from_millis(5)),
                Err(TryLockError::WouldBlock) => return Err(released(session)),
                Err(TryLockError::Error(e)) => return Err(format!("can't lock {}: {e}", path.display())),
            }
        }
        // Released between the open and the lock: this is the lock of a file that is gone.
        if !path.exists() {
            return Err(released(session));
        }
        *in_flight().entry(dir.clone()).or_default() += 1;
        let call = InCall { file, dir, clock };
        let _ = date(&call.file, clock());
        tend(&call.dir, clock(), keep);
        Ok(Some(call))
    }

    /// Dates the calls this process has in flight, and extends their device leases.
    pub fn tend_calls(&self, now: u64, keep: Keep<'_>) {
        let dirs: Vec<PathBuf> = in_flight().keys().filter(|d| d.starts_with(&self.dir)).cloned().collect();
        for dir in dirs {
            let _ = open(&dir.join(CALLS)).and_then(|f| date(&f, now));
            tend(&dir, now, keep);
        }
    }

    /// The right to release a session whose time is up: none while a call is in flight in any
    /// process, or while another ends it. No call starts until it drops.
    pub fn claim(&self, session: &str) -> Option<Ending> {
        let mut ending = self.pause(session)?;
        let calls = open(&self.of(session)?.join(CALLS)).ok()?;
        calls.try_lock().ok()?;
        ending.0.push(calls);
        Some(ending)
    }

    /// Keeps others from ending a session while its lease is looked at; none when one is ending it.
    pub fn pause(&self, session: &str) -> Option<Ending> {
        let file = self.ending(session)?;
        file.try_lock().ok()?;
        Some(Ending::new(vec![file]))
    }

    /// The right to close a session its client is done with, whatever calls are in flight. Waits
    /// for a process that is releasing it.
    pub fn end(&self, session: &str) -> Ending {
        Ending::new(self.ending(session).into_iter().filter(|f| f.lock().is_ok()).collect())
    }

    fn ending(&self, session: &str) -> Option<File> {
        OpenOptions::new().create(true).truncate(false).write(true).open(self.of(session)?.join(ENDING)).ok()
    }

    /// Forgets a session that ended.
    pub fn remove(&self, session: &str) {
        if let Some(dir) = self.of(session) {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    /// Removes the files of sessions not in `open` that an unfinished end left. A session being
    /// opened has files before its record, so new ones are left alone.
    pub fn sweep(&self, open: &[&str], now: u64) {
        for entry in std::fs::read_dir(&self.dir).into_iter().flatten().flatten() {
            let name = entry.file_name();
            let old = dated(&entry.path()).is_some_and(|at| now.saturating_sub(at) > 2 * MAX_ONE_SHOT_IDLE_MS);
            if old && let Some(session) = name.to_str().filter(|n| !open.contains(n)) {
                self.remove(session);
            }
        }
    }
}

fn released(session: &str) -> String {
    format!("session_ended: session `{session}` is being released: open another with `session_open`")
}

/// Extends the session's device lease when it has too little left.
fn tend(dir: &Path, now: u64, keep: Keep<'_>) {
    let path = dir.join(LEASE);
    let Some(at) = dated(&path) else { return };
    let Some(lease) = std::fs::read(&path).ok().and_then(|text| serde_json::from_slice::<Lease>(&text).ok()) else { return };
    // Someone who took the device over keeps it: the call's own gate says so.
    if (at + lease.ttl_ms).saturating_sub(now) < lease.keep_ms && keep(&lease).is_ok() {
        let _ = open(&path).and_then(|f| date(&f, now));
    }
}

/// A call in flight. Its end starts the idle window again.
pub(crate) struct InCall<'c> {
    file: File,
    dir: PathBuf,
    clock: &'c dyn Fn() -> u64,
}

impl Drop for InCall<'_> {
    fn drop(&mut self) {
        let mut calls = in_flight();
        if let Some(n) = calls.get_mut(&self.dir) {
            *n -= 1;
            if *n == 0 {
                calls.remove(&self.dir);
            }
        }
        drop(calls);
        // Dated before the lock goes, so whoever takes it next sees the call's end.
        let _ = date(&self.file, (self.clock)());
        // An explicit unlock: a child spawned meanwhile holds a copy of the open file description.
        let _ = self.file.unlock();
    }
}

/// Ending a session: its locks, held until this drops.
pub(super) struct Ending(Vec<File>);

impl Ending {
    fn new(locks: Vec<File>) -> Ending {
        ENDS.with(|n| n.set(n.get() + 1));
        Ending(locks)
    }
}

impl Drop for Ending {
    fn drop(&mut self) {
        ENDS.with(|n| n.set(n.get() - 1));
        for file in &self.0 {
            let _ = file.unlock();
        }
    }
}
