//! What depends on the CPU: arm64 is the one built so far. A module here is written for its CPU's instructions and
//! registers, and nothing else in the crate names one.

pub mod arm64;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub(crate) use arm64::{caller_address, keeping_registers, native_entry, variadic};
