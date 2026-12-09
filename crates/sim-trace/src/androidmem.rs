//! What an Android guest prints about one process's memory, as data: `/proc/<pid>/smaps` and
//! `smaps_rollup` ([`smaps`]), `dumpsys meminfo` ([`meminfo`]), `dumpsys meminfo --unreachable`
//! ([`mod@unreachable`]) and an ART heap dump's class histogram ([`crate::hprof`]). The parsers are
//! pure; `simee-android` runs the commands and `simee-api` shapes the answers like iOS's `mem_*`
//! results (docs/research/android-memory-tools.md).

pub mod malloc_debug;
pub mod meminfo;
pub mod native_heap;
pub mod smaps;
pub mod smaps_access;
pub mod unreachable;
