//! App preferences and device links, below the method table (#3424).
//!
//! [`prefs`] (Android SharedPreferences and DataStore, iOS user defaults, the feed of changes) and
//! [`links`] (CoreSimulator's watch pairs, simee's link records, Wear OS) are two clusters of
//! `simee-api` that need the table for little: a method calls another through
//! `simee_api_core::Methods`, and what they reach in `simee-api`'s iOS backend or its `Session` is
//! a trait or a hook that `simee-api` fills in ([`links::PairHost`], [`links::records::RecordHost`],
//! [`prefs::Session::backend_in_set`]). They move together because `links` uses `prefs`' dates.
//! `simee-api` re-exports both, so its own paths and its callers' are unchanged.

#![forbid(unsafe_code)]

pub mod links;
mod per_set;
pub mod prefs;

#[cfg(target_os = "macos")]
pub use per_set::Opener;
pub use per_set::{MAX_SETS, PerSet};
