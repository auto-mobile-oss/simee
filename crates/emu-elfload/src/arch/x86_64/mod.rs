//! x86-64: the entries in assembly, the variable arguments of the System V convention, and the code written at run time.

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub mod calls;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod entries;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub(crate) use entries::{caller_address, native_entry, variadic};
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[forbid(unsafe_code)]
pub mod thread_pointer;
#[forbid(unsafe_code)]
pub mod thunk;
