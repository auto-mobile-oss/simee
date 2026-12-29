//! Linux: the system calls, declared by hand, and the error numbers, which Android shares.

#[forbid(unsafe_code)]
pub mod errno;
#[cfg(target_os = "linux")]
pub mod sys;
