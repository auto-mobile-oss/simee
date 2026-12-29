//! Linux: the system calls, declared by hand, the error numbers, which Android shares, Android's C library over
//! glibc, and the thread-local variables of its libraries.

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[allow(clippy::undocumented_unsafe_blocks, reason = "compiled C code calls these; the module says what it promises, once for all")]
pub(crate) mod bionic;
#[forbid(unsafe_code)]
pub mod errno;
#[cfg(target_os = "linux")]
pub mod sys;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub(crate) mod thread;
