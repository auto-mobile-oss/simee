//! Trace and profile formats, below `simee-core` (which re-exports each module under its old
//! path): pure readers that need nothing else in `simee-core`, so the crate builds in parallel
//! with it.

pub mod agtrace;
pub mod androidmem;
pub mod art_trace;
pub mod capture;
pub mod choreographer;
pub mod compose_trace;
pub mod frames;
pub mod hprof;
pub mod launchd_profiles;
pub mod perfetto;
pub mod profile;
pub mod query;
pub mod swift_symbols;
pub mod xctrace;
pub mod xctrace_profile;
pub mod xctrace_stream;
