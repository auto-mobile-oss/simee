//! Where this process's performance store is (`sim_core::perf`), which its recordings share: one place
//! for a process, whichever crate asks.

use std::path::PathBuf;
use std::sync::OnceLock;

use sim_core::perf::store::Store;

/// The host's store: the folder [`use_perf_dir`] gave this process, else the default root
/// ([`Store::default_root`]: `$SIMEE_PERF_DIR`, `$SIMEE_STATE_DIR/perf`, then the host's home).
pub fn host_store() -> Result<Store, String> {
    PERF_DIR.get().cloned().or_else(|| Store::default_root(|k| std::env::var(k).ok())).map(Store::new).ok_or_else(Store::no_default_root)
}

static PERF_DIR: OnceLock<PathBuf> = OnceLock::new();

/// Makes `dir` this process's performance store (and so where its recordings are), ahead of
/// `$SIMEE_PERF_DIR` and the home directory, as `simee-api`'s `use_state_dir` does for the state
/// directory: for tests, sim-api's and a front end's, which must neither read nor write the
/// user's store, nor need a `HOME` to run (#1580). The first call wins; a later one naming another
/// directory is an error naming the one in use.
pub fn use_perf_dir(dir: PathBuf) -> Result<(), PathBuf> {
    match PERF_DIR.set(dir) {
        Ok(()) => Ok(()),
        Err(dir) => match PERF_DIR.get() {
            Some(set) if *set == dir => Ok(()),
            Some(set) => Err(set.clone()),
            None => Err(dir),
        },
    }
}
