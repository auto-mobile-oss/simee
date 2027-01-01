//! Android's runtime (ART) on the host, no emulator and no KVM (#4486): the launcher behind
//! `host_test`. It starts the pinned prebuilt `dalvikvm64` ([`sim_core::host_art`] builds the
//! command line) over a JUnit runner ([`runner`]) and the tests' own dex, as a child with a
//! recorded PID, a timeout that kills only that child and bounded output, and reads the runner's
//! results ([`sim_core::host_test`]). Nothing here fetches: `emu-sdk` provisions the runtime and
//! `sim-api` joins the two.
//!
//! - [`support`]: this host's runtime (Linux x86_64 and Apple silicon Macs have one). Everything
//!   here builds on every host; the others answer [`Error::Unsupported`] with the reason.
//! - [`runtime`]: an installed runtime directory, checked file by file.
//! - [`runner`]: the checked-in `SimeeRunner.dex` and where it is written.
//! - [`launch`]: one child process, its timeout and its bounded output.
//! - [`framework`]: an API 36 system image's boot jars and layoutlib's natives as a
//!   [`sim_core::host_art::Framework`], for tests that touch `android.*`.
//! - [`app`]: `host_app`'s program: the checked-in `HostApp.dex` and the native library it needs, built here on first use.
//! - `app_code`: the compiled code of an app of simee's own, from a recording like that (unix only).
//! - `boot_profile`: makes one, from a recording of a run of simee's own sample screen (unix only).
//! - `image`: boot images made on this machine, whole and unchanged or not used (unix only).
//! - [`feed`]: the steps of an app that stays, sent and answered while it runs.
//! - [`inputs`]: the input files checked: dex, or a jar or APK holding dex.
//! - [`mapped`]: jars whose dex ART maps instead of copying, and the vdex that says not to check each byte at each start.
//! - [`prepare`]: a Gradle module's tests made into those files, by the `test-dex.py` this crate carries.
//! - [`run`]: a test run: input files checked, classes listed and sharded over processes,
//!   shards run, results merged.
//!
//! Safe Rust throughout. The runner dex is a build product of `runner/SimeeRunner.java`
//! (`runner/build.sh`), and a test fails while the two disagree.

pub mod app;
#[cfg(unix)]
pub mod app_code;
#[cfg(unix)]
pub mod boot_profile;
#[cfg(unix)]
mod codecs;
pub mod feed;
pub mod framework;
#[cfg(unix)]
pub mod image;
pub mod inputs;
pub mod launch;
pub mod lock;
pub mod mapped;
pub mod prepare;
pub mod run;
pub mod runner;
pub mod runtime;
pub mod sandbox;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod sandbox_filter;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod sandbox_linux;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod sandbox_plan;
pub mod stubs;

use std::path::PathBuf;

/// Why a host test didn't run.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// This host can't run host ART at all; the text says why.
    #[error("unsupported: {0}")]
    Unsupported(String),
    /// The runtime or an input isn't what a run needs; the text says what to do.
    #[error("{0}")]
    Setup(String),
    /// Something outside ended a process of ours, which says nothing about what it was doing.
    #[error("{0}")]
    Killed(String),
    #[error("{}: {source}", path.display())]
    Io { path: PathBuf, source: std::io::Error },
}

impl Error {
    pub(crate) fn io(path: impl Into<PathBuf>) -> impl FnOnce(std::io::Error) -> Error {
        let path = path.into();
        move |source| Error::Io { path, source }
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// This host's runtime, or why it has none. The one platform gate.
pub fn support() -> Result<&'static sim_core::host_art::Build> {
    sim_core::host_art::build_for(std::env::consts::OS, std::env::consts::ARCH).map_err(Error::Unsupported)
}
