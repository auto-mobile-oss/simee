//! Parked devices' ledgers and the sweeper (#653): the part of `park` and `unpark` that isn't the
//! simulator's. The pure logic is `sim_core::park`; the iOS backend (`ios.rs`) signals the
//! processes.
//!
//! A ledger is `<simee state>/parked/<UDID>.json` ([`crate::state_dir`]), written under the file's
//! lock, so any simee process (the CLI, a server, the next server) can unpark what another
//! parked. While any ledger exists, a long-running process (`simee serve`, `simee mcp`) runs a
//! sweeper that stops the jobs `launchd_sim` starts in parked devices, every [`SWEEP_EVERY`].

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use sim_core::park::{Ledger, PARKED_DIR, ledger_file};

/// How often the sweeper stops new descendants of parked devices: `launchd_sim` started 2 jobs in
/// 60 minutes on iOS 27.2 (#474's research), each running until the next sweep.
pub(crate) const SWEEP_EVERY: Duration = Duration::from_secs(5);

/// Where ledgers live: `<simee state>/parked`.
pub(crate) fn default_dir() -> Result<PathBuf, String> {
    crate::state_dir().map(|d| d.join(PARKED_DIR)).ok_or_else(|| "no state directory: set HOME or SIMEE_STATE_DIR".to_owned())
}

/// The ledgers in one directory.
#[derive(Clone, Debug)]
pub(crate) struct Store {
    dir: PathBuf,
}

impl Store {
    pub(crate) fn at(dir: impl Into<PathBuf>) -> Store {
        Store { dir: dir.into() }
    }

    /// The store under simee's state directory.
    pub(crate) fn default_store() -> Result<Store, String> {
        default_dir().map(Store::at)
    }

    fn file(udid: &str) -> Result<String, String> {
        ledger_file(udid).ok_or_else(|| format!("`{udid}` is not a UDID"))
    }

    /// Holds `udid`'s ledger for this caller: a park, a sweep and an unpark of one device never
    /// interleave.
    pub(crate) fn lock(&self, udid: &str) -> Result<sim_android::StateLock, String> {
        sim_android::StateLock::take(&self.dir, &Store::file(udid)?)
    }

    /// `udid`'s ledger, `None` when it isn't parked. A file that can't be parsed is an error: it
    /// may name stopped processes, so it is never dropped silently.
    pub(crate) fn read(&self, udid: &str) -> Result<Option<Ledger>, String> {
        let path = self.dir.join(Store::file(udid)?);
        match std::fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text).map(Some).map_err(|e| format!("{}: {e}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    }

    /// Saves `ledger` (take its [`Store::lock`] first).
    pub(crate) fn write(&self, ledger: &Ledger) -> Result<(), String> {
        let text = serde_json::to_string(ledger).map_err(|e| e.to_string())?;
        std::fs::create_dir_all(&self.dir).map_err(|e| format!("{}: {e}", self.dir.display()))?;
        sim_android::write_state_file(&self.dir, &Store::file(&ledger.udid)?, Some(&text))
    }

    /// Removes `udid`'s ledger (take its [`Store::lock`] first).
    pub(crate) fn remove(&self, udid: &str) -> Result<(), String> {
        sim_android::write_state_file(&self.dir, &Store::file(udid)?, None)
    }

    /// The UDIDs with a ledger.
    pub(crate) fn udids(&self) -> Vec<String> {
        let Ok(entries) = std::fs::read_dir(&self.dir) else { return Vec::new() };
        let mut out: Vec<String> = entries
            .flatten()
            .filter_map(|e| e.file_name().to_str().and_then(|n| n.strip_suffix(".json")).map(str::to_owned))
            .filter(|udid| ledger_file(udid).is_some())
            .collect();
        out.sort();
        out
    }

    /// Whether any device has a ledger: one directory read, the check every device method makes
    /// before it runs (no directory, the usual case, is one failed `open`).
    pub(crate) fn any(&self) -> bool {
        let Ok(entries) = std::fs::read_dir(&self.dir) else { return false };
        entries.flatten().any(|e| e.file_name().to_str().and_then(|n| n.strip_suffix(".json")).is_some_and(|u| ledger_file(u).is_some()))
    }

    #[cfg(test)]
    pub(crate) fn dir(&self) -> &std::path::Path {
        &self.dir
    }
}

/// Whether any device is parked, by its ledger.
pub(crate) fn any_parked() -> bool {
    Store::default_store().is_ok_and(|s| s.any())
}

/// Set by a long-running front end other than `simee serve` (`simee mcp`): this process outlives
/// each call, so it sweeps too.
static SWEEPS: AtomicBool = AtomicBool::new(false);
/// A sweeper thread is running in this process.
static SWEEPING: AtomicBool = AtomicBool::new(false);

/// Whether this process outlives its calls and so keeps parked devices stopped (`simee serve`,
/// `simee mcp`): a park made elsewhere (a CLI command) gets its own passes only.
pub(crate) fn sweeps() -> bool {
    crate::serving() || SWEEPS.load(Ordering::Relaxed)
}

/// This process keeps parked devices stopped while it runs (`simee mcp` calls it; `simee serve`
/// does so on its own), starting now if any device is parked.
pub fn sweep_parked() {
    SWEEPS.store(true, Ordering::Relaxed);
    start_sweeper();
}

/// Starts the sweeper unless it runs or nothing is parked; it ends when the last ledger is gone.
pub(crate) fn start_sweeper() {
    let Ok(store) = Store::default_store() else { return };
    if !store.any() || SWEEPING.swap(true, Ordering::AcqRel) {
        return;
    }
    let spawned = std::thread::Builder::new().name("simee-park-sweeper".into()).spawn(move || {
        loop {
            std::thread::sleep(SWEEP_EVERY);
            if !store.any() {
                SWEEPING.store(false, Ordering::Release);
                // A park between the check and the flag would find a sweeper running: look again.
                if !store.any() || SWEEPING.swap(true, Ordering::AcqRel) {
                    return;
                }
            }
            for udid in store.udids() {
                if let Err(e) = crate::ios::sweep_parked(&store, &udid) {
                    // Stdout is `simee mcp`'s protocol: say it on stderr.
                    eprintln!("simee: sweeping parked {udid}: {e}");
                }
            }
        }
    });
    if spawned.is_err() {
        SWEEPING.store(false, Ordering::Release);
    }
}

/// The note a park made where nothing sweeps carries.
pub(crate) const NO_SWEEPER: &str = "parked with one park's passes: no `simee serve` (or `simee mcp`) runs the sweeper here, so a job \
                                     launchd_sim starts while parked runs until the next park or unpark; park through a server to keep it stopped";

#[cfg(test)]
mod tests {
    use super::*;
    use sim_core::park::{Proc, Start};

    const UDID: &str = "8D3A5C4E-1B2F-4C6D-9E8F-0A1B2C3D4E5F";

    fn temp(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("simee-park-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn a_ledger_is_written_read_listed_and_removed() {
        let dir = temp("store");
        let store = Store::at(dir.join(PARKED_DIR));
        assert!(!store.any() && store.udids().is_empty(), "no directory yet");
        assert_eq!(store.read(UDID), Ok(None));
        let mut ledger = Ledger::new(UDID, Proc { pid: 10, start: Start { s: 1, us: 2 } }, 3);
        ledger.stopped.push(Proc { pid: 11, start: Start { s: 4, us: 5 } });
        {
            let _lock = store.lock(UDID).expect("lock");
            store.write(&ledger).expect("write");
        }
        assert!(store.any());
        assert_eq!(store.udids(), [UDID]);
        assert_eq!(store.read(&UDID.to_ascii_lowercase()), Ok(Some(ledger)));
        // A lock file, a temporary file and a stranger are never ledgers.
        std::fs::write(store.dir().join("notes.json"), "{}").expect("stranger");
        std::fs::write(store.dir().join(format!("{UDID}.json.lock")), "").expect("lock file");
        store.remove(UDID).expect("remove");
        assert!(!store.any() && store.udids().is_empty());
        store.remove(UDID).expect("removing twice is fine");
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_damaged_ledger_is_an_error_and_a_name_is_refused() {
        let dir = temp("damaged");
        let store = Store::at(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        std::fs::write(dir.join(format!("{UDID}.json")), "{not json").expect("write");
        assert!(store.read(UDID).is_err(), "never dropped silently");
        assert!(store.read("../../etc/passwd").is_err());
        assert!(store.lock("booted").is_err());
        std::fs::remove_dir_all(dir).ok();
    }
}
