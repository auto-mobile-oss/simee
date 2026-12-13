//! Host tooling and storage, below the API's method table (#3425): `tooling_*` (the inventory of
//! what the Android and Apple tools take on this host, check, policy, pins, setup, install, stage,
//! apply, cleanup) and `storage`, `reclaim` and `storage_mark` (what devices, images, runtimes,
//! recordings and caches take, and the rule-driven cleanup of it), with the sizing walk they share
//! ([`sizer`]).
//!
//! The method table's `call` and `resolve` come through [`Methods`] and what the calling session
//! holds through [`Ctx`], which `simee-api`'s `Session` implements. `simee-api` re-exports the
//! modules, so no path in it or in a caller changed.

pub(crate) use sim_api_core::{params, progress};

use std::path::PathBuf;

use serde_json::Value;
pub use sim_api_core::Methods;
use sim_recording::recording::RecordingStore;

pub mod sizer;
pub mod storage;
pub mod storage_dedupe;
pub mod storage_leftovers;
pub mod storage_runtimes;
pub mod storage_trim;
pub mod tooling;

/// What these methods read of the session that calls them, besides the table ([`Methods`]): the
/// Android backend's environment, the host's processes and state directory (which a test
/// replaces), and what the recorder says of a recording.
pub trait Ctx: Methods {
    /// The Android backend's environment: the SDK and AVD homes this session works in.
    fn android_env(&mut self) -> emu_avd::Env;

    /// The state directory this session records in: the process's, or a fake one under test
    /// (`None` there records nothing).
    fn state_dir(&self) -> Option<PathBuf>;

    /// The processes the inventory lists instead of the host's `ps` (a test's): `Some(None)`: they
    /// can't be listed.
    fn fake_processes(&self) -> Option<Option<Vec<(i32, String)>>> {
        None
    }

    /// The host's recordings directory (`<perf store>/recordings`).
    fn recordings_root(&self) -> Result<PathBuf, String>;

    /// Whether some process is writing the recording `id` of `device`.
    fn has_live_owner(&self, store: &RecordingStore, device: &str, id: &str) -> bool;
}

/// The process's state directory, whatever session asks.
pub(crate) fn state_dir() -> Option<PathBuf> {
    sim_core::state_dir::state_dir()
}

/// The iOS device set the `device_set` parameter names when it is absent.
pub(crate) fn default_device_set() -> Result<Option<String>, String> {
    params::device_set(&Value::Null)
}
