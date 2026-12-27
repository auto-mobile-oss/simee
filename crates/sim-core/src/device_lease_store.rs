//! The lease table shared by every simee process on a host (#3334): [`crate::device_lease::Leases`]
//! kept in a file under simee's state directory, read and written under an exclusive OS file lock
//! (flock on unix, `LockFileEx` on Windows), so a desktop, a `simee serve`, the CLI and an
//! in-process MCP server agree on who holds a device.
//!
//! The table is `leases.json` in the store's directory; `leases.lock` is the lock every access
//! holds (a separate file because a Windows lock is mandatory: nobody could read a locked file),
//! and an empty table is no file at all, so [`Store::is_vacant`] answers the common case with one
//! `stat`. Times in it are [`now_ms`], the wall clock every process shares: expiry stays
//! clock-based with no timer.
//!
//! A connection's lease ends with it, but a process that dies can't say so. Every process that
//! uses a store holds `procs/<id>.lock` (an exclusive lock, for as long as it runs) and numbers its
//! connections `<id><n>` ([`conn_id`]); the kernel drops the lock however the process ends, so a
//! connection whose process lock anyone can take belongs to nobody, and the next access ends its
//! lease and observations. That check can't be fooled by a reused pid, which a pid and start-time
//! comparison has to guard against. A lease with no connection (`persist`) is not tied to a process
//! and lasts to its ttl.

use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::device_lease::{ConnId, Leases, conn_id, conn_process};

const TABLE: &str = "leases.json";
const LOCK: &str = "leases.lock";
const PROCS: &str = "procs";

/// Milliseconds since the Unix epoch: the one clock every process on the host shares.
pub fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// This process's id in connection ids: its pid mixed with its start time, fixed for its life.
pub fn process_id() -> u32 {
    static ID: OnceLock<u32> = OnceLock::new();
    *ID.get_or_init(|| {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        let mixed = (u128::from(std::process::id()) << 64) ^ nanos.wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let id = (mixed ^ (mixed >> 32) ^ (mixed >> 64)) as u32;
        id.max(1)
    })
}

/// Connection `n` of this process.
pub fn connection(n: u32) -> ConnId {
    conn_id(process_id(), n)
}

/// Why [`Store::update`] failed.
#[derive(Debug)]
pub enum UpdateError {
    /// The table couldn't be locked or read: the closure never ran, so nothing changed.
    Unavailable(io::Error),
    /// The closure ran but its result couldn't be written back: other processes don't see it.
    Unwritten(io::Error),
}

impl std::fmt::Display for UpdateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            UpdateError::Unavailable(e) | UpdateError::Unwritten(e) => e.fmt(f),
        }
    }
}

/// A lease table in a directory.
pub struct Store {
    dir: PathBuf,
}

/// The liveness locks this process holds, by directory, for the life of the process (two stores
/// on one directory share one).
static ALIVE: Mutex<BTreeMap<PathBuf, File>> = Mutex::new(BTreeMap::new());

/// The directory's lock, held exclusively until it drops.
struct Locked(File);

impl Drop for Locked {
    fn drop(&mut self) {
        // An explicit unlock: a child spawned meanwhile holds a copy of the open file description.
        let _ = self.0.unlock();
    }
}

impl Store {
    pub fn new(dir: impl Into<PathBuf>) -> Store {
        Store { dir: dir.into() }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Whether no table exists: nobody holds a lease or observes, as far as one `stat` says.
    pub fn is_vacant(&self) -> bool {
        matches!(fs::metadata(self.dir.join(TABLE)), Err(e) if e.kind() == io::ErrorKind::NotFound)
    }

    fn lock(&self) -> io::Result<Locked> {
        fs::create_dir_all(&self.dir)?;
        let f = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(self.dir.join(LOCK))?;
        f.lock()?;
        Ok(Locked(f))
    }

    /// Takes this process's liveness lock in `procs/`, once per directory. A process calls this
    /// before it puts a connection of its own ([`connection`]) in the table: one that never does
    /// (the CLI, an MCP call) leaves no file behind. The first call also removes the files of
    /// processes that exited without removing theirs.
    pub fn register(&self) -> io::Result<()> {
        let mut held = ALIVE.lock().unwrap_or_else(|e| e.into_inner());
        if held.contains_key(&self.dir) {
            return Ok(());
        }
        // Under the table's lock, as every check of a liveness file is: another process's sweep
        // can't remove this file between its creation and its lock.
        let _table = self.lock()?;
        let procs = self.dir.join(PROCS);
        fs::create_dir_all(&procs)?;
        let own = proc_name(process_id());
        for entry in fs::read_dir(&procs)?.flatten() {
            if entry.file_name().to_string_lossy() == own {
                continue;
            }
            if let Ok(f) = OpenOptions::new().read(true).open(entry.path())
                && f.try_lock().is_ok()
            {
                let _ = fs::remove_file(entry.path());
                let _ = f.unlock();
            }
        }
        let f = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(procs.join(&own))?;
        f.try_lock()
            .map_err(|e| io::Error::other(format!("this process's liveness lock in the lease directory couldn't be taken: {e}")))?;
        held.insert(self.dir.clone(), f);
        Ok(())
    }

    /// Whether the process of `conn` still runs. A process id with no lock file is gone; one whose
    /// lock can be taken exited without removing it, and its file is removed.
    fn runs(&self, conn: ConnId) -> bool {
        let process = conn_process(conn);
        if process == process_id() {
            return true;
        }
        let path = self.dir.join(PROCS).join(proc_name(process));
        let Ok(f) = OpenOptions::new().read(true).open(&path) else { return false };
        match f.try_lock() {
            Ok(()) => {
                let _ = fs::remove_file(&path);
                let _ = f.unlock();
                false
            }
            Err(TryLockError::WouldBlock) => true,
            // Can't tell: leave the lease alone.
            Err(TryLockError::Error(_)) => true,
        }
    }

    /// Runs `f` on the table with the lock held, after ending what dead processes held, and writes
    /// the table back when `f` (or that) changed it. A table that doesn't parse (an outside edit,
    /// a version this one can't read) is renamed to `leases.json.corrupt-<ms>`, with a note on
    /// stderr, and the table starts empty: the leases in it are not erased unseen.
    pub fn update<T>(&self, f: impl FnOnce(&mut Leases) -> T) -> Result<T, UpdateError> {
        let _held = self.lock().map_err(UpdateError::Unavailable)?;
        let path = self.dir.join(TABLE);
        let mut text = String::new();
        match File::open(&path) {
            Ok(mut file) => {
                file.read_to_string(&mut text).map_err(UpdateError::Unavailable)?;
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(UpdateError::Unavailable(e)),
        }
        let mut table = match serde_json::from_str::<Leases>(&text) {
            Ok(t) => t,
            Err(_) if text.is_empty() => Leases::new(),
            Err(e) => {
                let aside = self.dir.join(format!("{TABLE}.corrupt-{}", now_ms()));
                fs::rename(&path, &aside).map_err(UpdateError::Unavailable)?;
                crate::serve_log::warn(
                    "sim_core",
                    &format!(
                        "simee: the lease table {} doesn't parse ({e}); moved to {} and started empty",
                        path.display(),
                        aside.display()
                    ),
                );
                Leases::new()
            }
        };
        let before = table.clone();
        let mut known: HashMap<u32, bool> = HashMap::new();
        table.drop_where(|c| !*known.entry(conn_process(c)).or_insert_with(|| self.runs(c)));
        let out = f(&mut table);
        if table != before {
            self.write(&path, &table).map_err(UpdateError::Unwritten)?;
        }
        Ok(out)
    }

    fn write(&self, path: &Path, table: &Leases) -> io::Result<()> {
        if table.is_empty() {
            return match fs::remove_file(path) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            };
        }
        let tmp = self.dir.join(format!("{TABLE}.{}.tmp", process_id()));
        let mut f = File::create(&tmp)?;
        f.write_all(serde_json::to_string(table).map_err(io::Error::other)?.as_bytes())?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp, path)
    }
}

fn proc_name(process: u32) -> String {
    format!("{process:08x}.lock")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scratch::Scratch;

    const D: &str = "device-1";

    #[test]
    fn two_stores_on_one_directory_share_one_table() {
        let dir = Scratch::new("lease-store-1");
        let (a, b) = (Store::new(dir.path()), Store::new(dir.path()));
        assert!(a.is_vacant());
        let now = now_ms();
        a.update(|t| t.acquire(D, "alice", None, 60_000, now)).expect("a").expect("acquire");
        assert!(!b.is_vacant());
        let refused = b.update(|t| t.acquire(D, "bob", None, 60_000, now)).expect("b").expect_err("held");
        assert!(refused.message(D).contains("`alice`"));
        assert_eq!(b.update(|t| t.status(D, now).holder.map(|h| h.owner)).expect("status"), Some("alice".into()));
        assert!(b.update(|t| t.release(D, "alice", now)).expect("release").expect("holder"));
        assert!(a.is_vacant(), "an empty table is no file");
    }

    #[test]
    fn a_lease_ends_at_its_ttl_for_every_store() {
        let dir = Scratch::new("lease-store-2");
        let (a, b) = (Store::new(dir.path()), Store::new(dir.path()));
        a.update(|t| t.acquire(D, "alice", None, 1_000, 10_000)).expect("a").expect("acquire");
        assert!(b.update(|t| t.acquire(D, "bob", None, 1_000, 10_500)).expect("b").is_err());
        assert!(b.update(|t| t.acquire(D, "bob", None, 1_000, 11_000)).expect("b").is_ok());
    }

    /// A process that died holding a lease bound to its connection loses it; its persist lease
    /// stays to the ttl. The "dead process" is an id nobody holds a lock for.
    #[test]
    fn a_dead_process_loses_its_connection_leases_and_keeps_its_persistent_ones() {
        let dir = Scratch::new("lease-store-3");
        let s = Store::new(dir.path());
        let ghost = conn_id(process_id().wrapping_add(1), 1);
        let now = now_ms();
        s.update(|t| {
            t.acquire("bound", "ghost", Some(ghost), 60_000, now).expect("bound");
            t.acquire("kept", "ghost", None, 60_000, now).expect("kept");
            t.observe("bound", ghost).expect("observe");
        })
        .expect("seed");
        let (bound, kept) = s.update(|t| (t.status("bound", now), t.status("kept", now))).expect("read");
        assert!(bound.holder.is_none() && bound.observers == 0, "{bound:?}");
        assert_eq!(kept.holder.map(|h| h.owner), Some("ghost".into()));
        // A live process's connection is kept.
        s.register().expect("register");
        let mine = connection(1);
        s.update(|t| t.acquire("mine", "me", Some(mine), 60_000, now)).expect("mine").expect("acquire");
        assert!(s.update(|t| t.status("mine", now).holder.is_some()).expect("read"));
    }

    #[test]
    fn a_corrupt_table_is_set_aside_not_erased_and_blocks_nothing() {
        let dir = Scratch::new("lease-store-4");
        let s = Store::new(dir.path());
        fs::write(dir.path().join(TABLE), "not json {").expect("write");
        assert!(s.update(|t| t.acquire(D, "alice", None, 1_000, now_ms())).expect("update").is_ok());
        let aside: Vec<_> = fs::read_dir(dir.path())
            .expect("dir")
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("leases.json.corrupt-"))
            .collect();
        assert_eq!(aside.len(), 1, "the unreadable table is kept");
        assert_eq!(fs::read_to_string(aside[0].path()).expect("read"), "not json {");
    }

    /// A process that never binds a connection leaves nothing in `procs/`; one that does sweeps the
    /// files of processes that are gone, and keeps its own.
    #[test]
    fn only_a_process_with_a_connection_registers_and_it_sweeps_stale_files() {
        let dir = Scratch::new("lease-store-6");
        let s = Store::new(dir.path());
        s.update(|t| t.acquire(D, "alice", None, 1_000, now_ms())).expect("update").expect("acquire");
        s.update(|t| t.release(D, "alice", now_ms())).expect("update").expect("release");
        assert!(!dir.path().join(PROCS).exists(), "a store used with no connection left a procs/ file");
        let procs = dir.path().join(PROCS);
        fs::create_dir_all(&procs).expect("procs");
        let ghost = conn_id(process_id().wrapping_add(7), 1);
        fs::write(procs.join(proc_name(conn_process(ghost))), "").expect("stale");
        s.register().expect("register");
        assert!(!procs.join(proc_name(conn_process(ghost))).exists(), "a dead process's file stays");
        assert!(procs.join(proc_name(process_id())).exists());
        s.register().expect("again");
    }

    /// A table that can't be written back says so: the caller must not report the change.
    #[cfg(unix)]
    #[test]
    fn a_failed_write_is_an_error_not_a_success() {
        use std::os::unix::fs::PermissionsExt;
        let dir = Scratch::new("lease-store-7");
        let s = Store::new(dir.path());
        s.update(|_| ()).expect("creates the lock file");
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o500)).expect("chmod");
        let r = s.update(|t| t.acquire(D, "alice", None, 1_000, now_ms()));
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).expect("chmod back");
        if fs::File::create(dir.path().join("probe")).is_ok() && r.is_ok() {
            return; // root ignores directory permissions: nothing to observe here
        }
        assert!(matches!(r, Err(UpdateError::Unwritten(_))), "{r:?}");
        assert!(s.is_vacant());
    }

    /// Processes of `registrants_racing_each_others_sweeps_all_end_up_registered`.
    #[test]
    fn registrant_child() {
        let (Ok(dir), Ok(n)) = (std::env::var("SIMEE_LEASE_REG_DIR"), std::env::var("SIMEE_LEASE_REG_N")) else { return };
        let dir = Path::new(&dir);
        while !dir.join("go").exists() {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        let result = match Store::new(dir).register() {
            Ok(()) => "ok".to_owned(),
            Err(e) => format!("err {e}"),
        };
        // Written under another name and renamed: the parent waits for `reg-N` to exist, and a
        // plain write creates it empty before it fills it.
        let partial = dir.join(format!("reg-{n}.partial"));
        fs::write(&partial, result).expect("result");
        fs::rename(&partial, dir.join(format!("reg-{n}"))).expect("publish the result");
        while !dir.join("done").exists() {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    /// Many processes register at once, each sweeping the others' files as it goes: every one ends
    /// with its liveness file in place and locked, none loses it to another's sweep.
    #[test]
    fn registrants_racing_each_others_sweeps_all_end_up_registered() {
        if std::env::var_os("SIMEE_LEASE_REG_DIR").is_some() {
            return;
        }
        let dir = Scratch::new("lease-store-8");
        let exe = std::env::current_exe().expect("exe");
        let mut children: Vec<_> = (0..12)
            .map(|n| {
                std::process::Command::new(&exe)
                    .args(["--exact", "device_lease_store::tests::registrant_child", "--test-threads=1"])
                    .env("SIMEE_LEASE_REG_DIR", dir.path())
                    .env("SIMEE_LEASE_REG_N", n.to_string())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .spawn()
                    .expect("spawn")
            })
            .collect();
        std::thread::sleep(std::time::Duration::from_millis(400));
        fs::write(dir.path().join("go"), "").expect("go");
        for n in 0..12 {
            let f = dir.path().join(format!("reg-{n}"));
            for _ in 0..4000 {
                if f.exists() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            assert_eq!(fs::read_to_string(&f).expect("a child never answered"), "ok");
        }
        let locked = fs::read_dir(dir.path().join(PROCS))
            .expect("procs")
            .flatten()
            .filter(|e| matches!(File::open(e.path()).expect("open").try_lock(), Err(TryLockError::WouldBlock)))
            .count();
        fs::write(dir.path().join("done"), "").expect("done");
        for c in &mut children {
            assert!(c.wait().expect("wait").success());
        }
        assert_eq!(locked, 12, "a registered process lost its liveness file");
    }

    /// Child processes of the contention test: each runs this test binary again and tries to take
    /// the one lease.
    #[test]
    fn contender_child() {
        let (Ok(dir), Ok(owner)) = (std::env::var("SIMEE_LEASE_TEST_DIR"), std::env::var("SIMEE_LEASE_TEST_OWNER")) else { return };
        let go = Path::new(&dir).join("go");
        while !go.exists() {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        let s = Store::new(&dir);
        let verdict = match s.update(|t| t.acquire(D, &owner, None, 60_000, now_ms())).expect("update") {
            Ok(_) => "won".to_owned(),
            Err(r) => format!("lost:{}", r.message(D)),
        };
        fs::write(Path::new(&dir).join(format!("result-{owner}")), verdict).expect("result");
    }

    /// Six processes race for one lease: exactly one wins, and the other five are refused naming it.
    #[test]
    fn processes_contending_for_one_lease_get_one_winner() {
        if std::env::var_os("SIMEE_LEASE_TEST_DIR").is_some() {
            return;
        }
        let dir = Scratch::new("lease-store-5");
        let exe = std::env::current_exe().expect("exe");
        let owners: Vec<String> = (0..6).map(|i| format!("owner{i}")).collect();
        let mut children: Vec<_> = owners
            .iter()
            .map(|o| {
                std::process::Command::new(&exe)
                    .args(["--exact", "device_lease_store::tests::contender_child", "--test-threads=1"])
                    .env("SIMEE_LEASE_TEST_DIR", dir.path())
                    .env("SIMEE_LEASE_TEST_OWNER", o)
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .spawn()
                    .expect("spawn")
            })
            .collect();
        std::thread::sleep(std::time::Duration::from_millis(300));
        fs::write(dir.path().join("go"), "").expect("go");
        for c in &mut children {
            assert!(c.wait().expect("wait").success());
        }
        let verdicts: Vec<(String, String)> =
            owners.iter().map(|o| (o.clone(), fs::read_to_string(dir.path().join(format!("result-{o}"))).expect("result"))).collect();
        let winners: Vec<&str> = verdicts.iter().filter(|(_, v)| v == "won").map(|(o, _)| o.as_str()).collect();
        assert_eq!(winners.len(), 1, "{verdicts:?}");
        for (_, v) in verdicts.iter().filter(|(_, v)| v != "won") {
            assert!(v.starts_with("lost:device_owned_by_other") && v.contains(&format!("`{}`", winners[0])), "{v}");
        }
        // The children have exited; a lease with no connection outlives its process, to its ttl.
        let s = Store::new(dir.path());
        let holder = s.update(|t| t.status(D, now_ms()).holder.map(|h| h.owner)).expect("status");
        assert_eq!(holder.as_deref(), Some(winners[0]));
    }

    /// The cost of a gated call (#3334): one `update` on a table of 8 leased devices, from 4
    /// threads, against the same check on an in-memory table. Run with
    /// `cargo test -p simee-core --release --lib device_lease_store::tests::gate_cost -- --ignored --nocapture`.
    #[test]
    #[ignore = "a measurement"]
    fn gate_cost() {
        use crate::device_lease::Caller;
        const CALLS: u32 = 2000;
        let dir = Scratch::new("lease-store-bench");
        let store = Store::new(dir.path());
        let now = now_ms();
        store
            .update(|t| {
                for i in 0..8 {
                    t.acquire(&format!("device-{i}"), "owner", None, 3_600_000, now).expect("acquire");
                }
            })
            .expect("seed");
        let gate =
            |t: &mut Leases, i: u32| t.check(&format!("device-{}", i % 8), Caller { conn: None, owner: Some("other") }, true, now).is_err();
        let mut memory = Leases::new();
        for i in 0..8 {
            memory.acquire(&format!("device-{i}"), "owner", None, 3_600_000, now).expect("acquire");
        }
        let t0 = std::time::Instant::now();
        for i in 0..CALLS * 4 {
            assert!(gate(&mut memory, i));
        }
        let memory_ns = t0.elapsed().as_nanos() / u128::from(CALLS * 4);
        let t0 = std::time::Instant::now();
        for i in 0..CALLS {
            assert!(store.update(|t| gate(t, i)).expect("update"));
        }
        let one_ns = t0.elapsed().as_nanos() / u128::from(CALLS);
        let t0 = std::time::Instant::now();
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    let store = Store::new(dir.path());
                    for i in 0..CALLS {
                        assert!(store.update(|t| gate(t, i)).expect("update"));
                    }
                });
            }
        });
        let four_ns = t0.elapsed().as_nanos() / u128::from(CALLS * 4);
        let empty = Scratch::new("lease-store-bench-empty");
        let vacant = Store::new(empty.path());
        let t0 = std::time::Instant::now();
        for _ in 0..CALLS * 4 {
            assert!(vacant.is_vacant());
        }
        let stat_ns = t0.elapsed().as_nanos() / u128::from(CALLS * 4);
        println!(
            "in memory {memory_ns} ns/call; no lease anywhere (stat) {stat_ns} ns/call; file table, 8 leased devices: 1 caller {one_ns} ns/call, 4 callers {four_ns} ns/call"
        );
    }
}
