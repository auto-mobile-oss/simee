//! What depends on the host's operating system: macOS and Linux. A module here declares its system's calls and says
//! how its error numbers map to Android's, and nothing else in the crate names a system call.

pub mod linux;
pub mod macos;
#[cfg(target_os = "linux")]
pub use linux as host;
#[cfg(target_os = "macos")]
pub use macos as host;
