//! The calls `rustix` has no safe wrapper for: installing the filter, its listener's `ioctl`s, a
//! thread's own mount namespace, another process's limits, a TAP device, and closing what the launcher had open.
#![allow(unsafe_code)]

use std::io;
use std::os::fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd};

use crate::filter::Insn;

/// `struct seccomp_notif`: a call that waits.
#[derive(Debug, Clone, Copy, Default)]
#[repr(C)]
pub struct Call {
    pub id: u64,
    pub pid: u32,
    _flags: u32,
    pub nr: i32,
    _arch: u32,
    _ip: u64,
    pub args: [u64; 6],
}

/// `struct seccomp_notif_resp`.
#[repr(C)]
struct Response {
    id: u64,
    val: i64,
    error: i32,
    flags: u32,
}

/// `struct seccomp_notif_addfd`.
#[repr(C)]
struct AddFd {
    id: u64,
    flags: u32,
    srcfd: u32,
    newfd: u32,
    newfd_flags: u32,
}

const _: () = assert!(size_of::<Call>() == 80 && size_of::<Response>() == 24 && size_of::<AddFd>() == 24 && size_of::<Insn>() == 8);

const NOTIF_RECV: u64 = 0xc050_2100;
const NOTIF_SEND: u64 = 0xc018_2101;
const NOTIF_ID_VALID: u64 = 0x4008_2102;
const NOTIF_ADDFD: u64 = 0x4018_2103;

fn check(rc: i64) -> io::Result<i64> {
    if rc < 0 { Err(io::Error::last_os_error()) } else { Ok(rc) }
}

/// Installs `program` for this thread and what it starts, and returns the listener its calls wait on.
pub fn install(program: &[Insn]) -> io::Result<OwnedFd> {
    let len = u16::try_from(program.len()).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    let prog = libc::sock_fprog { len, filter: program.as_ptr().cast_mut().cast() };
    let install = |flags: libc::c_ulong| {
        // SAFETY: `prog` points at `len` instructions laid out as `struct sock_filter` (checked by size
        // above), which the kernel only reads, during the call.
        check(unsafe { libc::syscall(libc::SYS_seccomp, libc::SECCOMP_SET_MODE_FILTER, flags, &raw const prog) })
    };
    // Linux 5.19: once the supervisor has a call, only a fatal signal ends it. Without that a signal
    // makes the caller ask again, and it gets, say, its map twice.
    const WAIT_KILLABLE_RECV: libc::c_ulong = 1 << 5;
    let listener = libc::SECCOMP_FILTER_FLAG_NEW_LISTENER as libc::c_ulong;
    let fd = install(listener | WAIT_KILLABLE_RECV).or_else(|_| install(listener))?;
    // SAFETY: the kernel just made this descriptor for the caller, and nothing else owns it.
    Ok(unsafe { OwnedFd::from_raw_fd(fd as RawFd) })
}

/// The next call that waits.
pub fn receive(listener: BorrowedFd<'_>) -> io::Result<Call> {
    let mut call = Call::default();
    // SAFETY: the request's argument is a zeroed `struct seccomp_notif`, which `call` is laid out as.
    check(unsafe { libc::ioctl(listener.as_raw_fd(), NOTIF_RECV as _, &raw mut call) }.into())?;
    Ok(call)
}

/// Answers a call: `None` lets the kernel run it.
pub fn answer(listener: BorrowedFd<'_>, id: u64, answer: Option<Result<i64, i32>>) -> io::Result<()> {
    let mut r = Response { id, val: 0, error: 0, flags: 0 };
    match answer {
        None => r.flags = 1, // SECCOMP_USER_NOTIF_FLAG_CONTINUE
        Some(Ok(val)) => r.val = val,
        Some(Err(errno)) => r.error = -errno,
    }
    // SAFETY: the request's argument is a `struct seccomp_notif_resp`, which `r` is laid out as.
    check(unsafe { libc::ioctl(listener.as_raw_fd(), NOTIF_SEND as _, &raw mut r) }.into()).map(|_| ())
}

/// Whether the call still waits, so its pid is still its caller's.
pub fn still_waits(listener: BorrowedFd<'_>, id: u64) -> bool {
    // SAFETY: the request's argument is a 64-bit id the kernel only reads.
    unsafe { libc::ioctl(listener.as_raw_fd(), NOTIF_ID_VALID as _, &raw const id) == 0 }
}

/// Gives the caller a copy of `fd` and returns its number there.
pub fn give(listener: BorrowedFd<'_>, id: u64, fd: BorrowedFd<'_>, close_on_exec: bool) -> io::Result<i64> {
    let newfd_flags = if close_on_exec { libc::O_CLOEXEC as u32 } else { 0 };
    let a = AddFd { id, flags: 0, srcfd: fd.as_raw_fd() as u32, newfd: 0, newfd_flags };
    // SAFETY: the request's argument is a `struct seccomp_notif_addfd`, which `a` is laid out as.
    check(unsafe { libc::ioctl(listener.as_raw_fd(), NOTIF_ADDFD as _, &raw const a) }.into())
}

/// Gives this thread a root, a working directory and a umask of its own, which it needs before it
/// may enter another mount namespace.
pub fn own_directories() -> io::Result<()> {
    // SAFETY: only `CLONE_FS` is unshared, which leaves the descriptor table, the memory and so every
    // object Rust knows of shared as before.
    Ok(unsafe { rustix::thread::unshare_unsafe(rustix::thread::UnshareFlags::FS) }?)
}

/// Another process's limit, as `(current, maximum)`; sets it first when given a new one.
pub fn limit(pid: i32, which: u32, new: Option<(u64, u64)>) -> io::Result<(u64, u64)> {
    let new = new.map(|(cur, max)| [cur, max]);
    let mut old = [0u64; 2];
    // SAFETY: both pointers are null or name two 64-bit numbers, which `struct rlimit64` is.
    let rc =
        unsafe { libc::syscall(libc::SYS_prlimit64, pid, which, new.as_ref().map_or(std::ptr::null(), |n| n.as_ptr()), old.as_mut_ptr()) };
    check(rc)?;
    Ok((old[0], old[1]))
}

/// Takes the descriptor `number`, which this process was started with for this and nothing else.
pub fn inherited(number: RawFd) -> io::Result<OwnedFd> {
    // SAFETY: `fcntl(F_GETFD)` takes any number and only says whether it is open.
    check(unsafe { libc::fcntl(number, libc::F_GETFD) }.into())?;
    // SAFETY: it is open, and it came from the process that ran this one, so no object here owns it.
    Ok(unsafe { OwnedFd::from_raw_fd(number) })
}

/// Makes the TAP device `name` in this thread's network namespace and returns it: a frame a read or write, never
/// waiting. The device goes when the last copy of the descriptor does.
pub fn tap(name: &str) -> io::Result<OwnedFd> {
    /// `struct ifreq`, with the flags of its union.
    #[repr(C)]
    struct Request {
        name: [u8; libc::IFNAMSIZ],
        flags: u16,
        _rest: [u8; 22],
    }
    const _: () = assert!(size_of::<Request>() == 40);
    let mut request = Request { name: [0; libc::IFNAMSIZ], flags: (libc::IFF_TAP | libc::IFF_NO_PI) as u16, _rest: [0; 22] };
    // The last byte stays zero: it ends the name.
    let room = request.name.get_mut(..name.len()).filter(|r| r.len() < libc::IFNAMSIZ).ok_or(io::ErrorKind::InvalidInput)?;
    room.copy_from_slice(name.as_bytes());
    let flags = rustix::fs::OFlags::RDWR | rustix::fs::OFlags::NONBLOCK | rustix::fs::OFlags::CLOEXEC;
    let tun = rustix::fs::open("/dev/net/tun", flags, rustix::fs::Mode::empty())?;
    // SAFETY: TUNSETIFF reads and writes one `struct ifreq`, which `request` is as large as.
    check(unsafe { libc::ioctl(tun.as_raw_fd(), libc::TUNSETIFF as _, &raw mut request) }.into())?;
    Ok(tun)
}

/// Marks every descriptor but the first three to close when this process runs a program.
pub fn keep_only_stdio() -> io::Result<()> {
    // SAFETY: the flag only marks descriptors; none is closed while this process runs.
    check(unsafe { libc::syscall(libc::SYS_close_range, 3u32, u32::MAX, libc::CLOSE_RANGE_CLOEXEC) }).map(|_| ())
}
