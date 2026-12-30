//! Apple tooling and Xcode host logic above `sim-core` (#2640): which Xcode simee uses and the
//! host probe behind it, the Apple tooling inventory and check, guided setup, runtime staging, the
//! gates `tooling_stage`/`tooling_apply` apply, iOS cleanup, and the iOS golden registry. Pure
//! decisions plus the few file reads and locks they own; no FFI. Builds on every host (the
//! workspace builds for Windows too); the callers that run Apple's tools are macOS only.

pub mod apple_cleanup;
pub mod apple_setup;
pub mod apple_tooling;
#[cfg(any(test, feature = "testing"))]
pub mod fake_http;
#[cfg(test)]
mod fake_metadata;
#[cfg(any(test, feature = "testing"))]
pub mod fake_s3;
#[cfg(any(test, feature = "testing"))]
pub mod fake_xip;
pub mod ios_golden;
pub mod prebuilt;
pub mod project_pins;
pub mod project_xcode;
pub mod runtime_catalog;
pub mod runtime_fetch;
pub mod tooling_apply;
pub mod xcode;
pub mod xcode_download;
pub mod xcode_host;
pub mod xcode_install;
pub mod xcode_pkg;
pub mod xcode_prepare;
pub mod xcode_releases;
pub mod xcode_remove;
pub mod xcode_version;
pub mod xip;
