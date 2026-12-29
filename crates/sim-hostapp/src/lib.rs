//! `host_app` for iOS (experimental, docs/design/host-app-ios.md): an app built for the simulator as one process on an Apple
//! silicon Mac, on the installed iOS runtime's own libraries, with no simulator booted.
//!
//! A run is four processes in one group: the launcher, which serves the GPU, the runtime's shader compiler, and the app, each in
//! a sandbox of its own. There is no way to run one without. [`sim_core::host_app_ios`] holds what is pure: the iOS versions this
//! was walked on, the checks of an app, the profiles and the results.
//!
//! - [`native`]: the launcher and the libraries put into the app and the compiler, built on this Mac by the user's Xcode.
//! - [`runtime`]: the installed iOS runtimes and where their libraries are.
//! - [`run`]: one run: the app checked, its folder made, the processes started and ended, the results read.
//!
//! Safe Rust throughout: what needs a private name or a Mach port is in `native/`, C and Objective-C that this crate carries as
//! source. No Apple file is in it.

pub mod native;
pub mod run;
pub mod runtime;

use std::path::PathBuf;

/// Why a run didn't start.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// This host can't do it, or its macOS or the iOS runtime hasn't got a name this needs; the text names it.
    #[error("not available: {0}")]
    Unavailable(String),
    /// Something isn't what a run needs; the text says what to do.
    #[error("{0}")]
    Setup(String),
    /// The sandbox didn't load or didn't hold.
    #[error("the app isn't started, because it can't be confined: {0}")]
    Unconfined(String),
    #[error("{}: {source}", path.display())]
    Io { path: PathBuf, source: std::io::Error },
}

impl Error {
    fn io(path: impl Into<PathBuf>) -> impl FnOnce(std::io::Error) -> Error {
        let path = path.into();
        move |source| Error::Io { path, source }
    }
}

impl From<emu_hostart::Error> for Error {
    fn from(e: emu_hostart::Error) -> Error {
        match e {
            emu_hostart::Error::Io { path, source } => Error::Io { path, source },
            other => Error::Setup(other.to_string()),
        }
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// Whether this host can run iOS apps at all. The one platform gate.
pub fn support() -> Result<()> {
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        Ok(())
    } else {
        Err(Error::Unavailable(
            "host_app runs iOS apps on Apple silicon Macs only: it uses the iOS simulator runtime's own libraries".into(),
        ))
    }
}
