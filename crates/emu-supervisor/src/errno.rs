//! Linux's error numbers, the same on x86-64 and arm64: the answers this crate gives.

/// An error number as a system call answers it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Errno(pub i32);

impl Errno {
    pub const PERM: Errno = Errno(1);
    pub const NOENT: Errno = Errno(2);
    pub const IO: Errno = Errno(5);
    pub const NXIO: Errno = Errno(6);
    pub const TOO_BIG: Errno = Errno(7);
    pub const BADF: Errno = Errno(9);
    pub const NOMEM: Errno = Errno(12);
    pub const FAULT: Errno = Errno(14);
    pub const BUSY: Errno = Errno(16);
    pub const EXIST: Errno = Errno(17);
    pub const INVAL: Errno = Errno(22);
    pub const NOTTY: Errno = Errno(25);
    pub const NOSPC: Errno = Errno(28);
}

pub type Result<T> = std::result::Result<T, Errno>;

#[cfg(target_os = "linux")]
impl From<rustix::io::Errno> for Errno {
    fn from(e: rustix::io::Errno) -> Errno {
        Errno(e.raw_os_error())
    }
}

#[cfg(target_os = "linux")]
impl From<std::io::Error> for Errno {
    fn from(e: std::io::Error) -> Errno {
        e.raw_os_error().map_or(Errno::IO, Errno)
    }
}
