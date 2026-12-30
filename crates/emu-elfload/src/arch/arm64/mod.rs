//! arm64: the entries in assembly, the arguments Android passes differently from Apple, and the instructions written
//! at run time.

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub mod calls;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod entries;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub(crate) use entries::{caller_address, keeping_registers, native_entry, variadic};
#[forbid(unsafe_code)]
pub mod thunk;
