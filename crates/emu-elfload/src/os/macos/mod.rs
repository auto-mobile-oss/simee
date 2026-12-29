//! macOS: the system calls, declared by hand, and the error numbers as Android has them.

#[forbid(unsafe_code)]
pub mod errno;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub mod sys;
