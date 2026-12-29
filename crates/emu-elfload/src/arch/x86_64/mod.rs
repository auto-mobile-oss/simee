//! x86-64: the entries in assembly, the variable arguments of the System V convention, and the code written at run time.

#[cfg(target_arch = "x86_64")]
pub mod calls;
#[cfg(target_arch = "x86_64")]
mod entries;
#[cfg(target_arch = "x86_64")]
pub(crate) use entries::{caller_address, native_entry, variadic};
#[forbid(unsafe_code)]
pub mod thunk;
