//! Linux's system calls, for `syscall` and for a library's own `svc`: those that Android's C library, as it is here, has
//! a function for. Any other ends the run with its number.

use std::ffi::{c_int, c_long, c_void};
use std::sync::atomic::AtomicU32;

use super::signals::Action;
use super::{
    errno, events as v, files as f, maps as m, process as o, set_errno, signals as g, sockets as k, threads as p, unsupported, variadic,
};
use crate::calls::Registers;
use crate::sys::{self, TimeSpec};

/// The kernel's `struct sigaction`, whose members are in another order than the C library's.
#[repr(C)]
struct KernelAction {
    handler: usize,
    flags: u64,
    restorer: usize,
    mask: u64,
}

/// As a C function answers: -1, with the reason in `errno`.
unsafe fn call(number: u64, [a, b, c, d, e, more]: [u64; 6]) -> i64 {
    let (file, at, size) = (a as c_int, b as *mut c_void, c as usize);
    // SAFETY: what the library asks of the kernel is asked of the function that does the same, which checks as much.
    let answer = unsafe {
        match number {
            19 => v::eventfd(a as u32, b as c_int),
            20 => v::epoll_create1(file),
            21 => v::epoll_ctl(file, b as c_int, c as c_int, d as *const _),
            22 => v::epoll_pwait(file, at.cast(), c as c_int, d as c_int, e as *const _),
            23 => m::dup(file),
            24 => m::dup3(file, b as c_int, c as c_int),
            25 => m::fcntl(file, b as c_int, c as c_long),
            32 => o::flock(file, b as c_int),
            34 => f::mkdirat(file, at.cast(), c as u32),
            47 => o::fallocate(file, b as c_int, c as i64, d as i64),
            53 => f::fchmodat(file, at.cast(), c as u32, 0),
            56 => f::openat(file, at.cast(), c as c_int, d as u32),
            57 => v::close(file),
            59 => f::pipe2(a as *mut [c_int; 2], b as c_int),
            62 => return f::lseek(file, b as i64, c as c_int),
            63 => return f::read(file, at, size) as i64,
            64 => return f::write(file, at, size) as i64,
            66 => return writev(file, at, c as c_int) as i64,
            78 => return f::readlinkat(file, at.cast(), c as *mut _, d as usize) as i64,
            79 => f::fstatat(file, at.cast(), c as *mut _, d as c_int),
            80 => f::fstat(file, b as *mut _),
            85 => v::timerfd_create(file, b as c_int),
            86 => v::timerfd_settime(file, b as c_int, c as *const _, d as *mut _),
            87 => v::timerfd_gettime(file, at.cast()),
            88 => f::utimensat(file, at.cast(), c as *const _, d as c_int),
            93 | 94 => super::exit(file),
            98 => {
                // Who wakes gives no time: what is there is whatever the register held.
                let waits = matches!(b as c_int & !(128 | 256), 0 | 9);
                let left = if waits { (d as *const TimeSpec).as_ref().copied() } else { None };
                return p::futex(&*(a as *const AtomicU32), b as c_int, c as u32, left, more as u32);
            }
            101 => sys::nanosleep(a as *const _, b as *mut _),
            113 => p::clock_gettime(file, b as *mut _),
            // Its answer is the reason itself.
            115 => match o::clock_nanosleep(file, b as c_int, c as *const _, d as *mut _) {
                0 => 0,
                why => {
                    set_errno(why);
                    -1
                }
            },
            122 => o::setaffinity(file, b as usize, c as *const _),
            // How many bytes it filled: the kernel's own set has 64 processors.
            123 => {
                let r = o::getaffinity(file, b as usize, c as *mut u8);
                return if r == 0 { (b as i64).min(8) } else { r.into() };
            }
            124 => sys::sched_yield(),
            129 => g::kill(file, b as c_int),
            130 => g::tgkill(sys::getpid(), file, b as c_int),
            131 => g::tgkill(file, b as c_int, c as c_int),
            132 => g::sigaltstack(a as *const _, b as *mut _),
            134 => {
                let new = (b as *const KernelAction).as_ref();
                let new = new.map(|k| Action { flags: k.flags as c_int, handler: k.handler, mask: k.mask, restorer: k.restorer });
                let mut old = Action::default();
                let r = g::sigaction(file, new.as_ref().map_or(std::ptr::null(), std::ptr::from_ref), &mut old);
                if r == 0 && c != 0 {
                    let old =
                        KernelAction { handler: old.handler, flags: u64::from(old.flags as u32), restorer: old.restorer, mask: old.mask };
                    (c as *mut KernelAction).write(old);
                }
                r
            }
            // The C++ unwinder asks with an impossible `how` whether an address can be read.
            135 if b != 0 && !sys::readable(b) => {
                set_errno(14);
                -1
            }
            135 => g::sigprocmask(file, b as *const _, c as *mut _),
            167 => o::prctl(file, b),
            169 => f::gettimeofday(a as *mut _, b as *mut _),
            172 => sys::getpid(),
            173 => sys::getppid(),
            174 | 175 => sys::getuid() as c_int,
            176 | 177 => sys::getgid() as c_int,
            178 => p::gettid(),
            198 => k::socket(file, b as c_int, c as c_int),
            199 => k::socketpair(file, b as c_int, c as c_int, d as *mut _),
            200 => k::bind(file, at.cast(), c as u32),
            201 => k::listen(file, b as c_int),
            203 => k::connect(file, at.cast(), c as u32),
            206 => return k::sendto(file, at, size, d as c_int, e as *const _, more as u32) as i64,
            207 => return k::recvfrom(file, at, size, d as c_int, e as *mut _, more as *mut _) as i64,
            211 => return k::sendmsg(file, &*at.cast(), c as c_int) as i64,
            212 => return k::recvmsg(file, &mut *at.cast(), c as c_int) as i64,
            215 => m::munmap(a as *mut c_void, b as usize),
            222 => return m::mmap(a as *mut c_void, b as usize, c as c_int, d as c_int, e as c_int, more as i64) as i64,
            226 => m::mprotect(a as *mut c_void, b as usize, c as c_int),
            233 => m::madvise(a as *mut c_void, b as usize, c as c_int),
            29 => f::ioctl(file, b as u32, c as *mut c_int),
            35 => f::unlinkat(file, at.cast(), c as c_int),
            43 => f::statfs(a as *const _, b as *mut _),
            44 => f::fstatfs(file, b as *mut _),
            46 => f::ftruncate(file, b as i64),
            48 => f::faccessat(file, at.cast(), c as c_int, 0),
            52 => f::fchmod(file, b as u32),
            65 => return readv(file, at, c as c_int) as i64,
            67 => return m::pread(file, at, size, d as i64),
            68 => return m::pwrite(file, at, size, d as i64),
            82 | 83 => m::fsync(file),
            114 => p::clock_getres(file, b as *mut _),
            117 => return o::ptrace(file, b as c_int, c as *mut c_void, d as *mut c_void),
            160 => g::uname(a as *mut _),
            163 => o::getrlimit(file, b as *mut _),
            164 => o::setrlimit(file, b as *const _),
            165 => o::getrusage(file, b as *mut _),
            179 => o::sysinfo(a as *mut _),
            202 => k::accept(file, at.cast(), c as *mut _),
            204 => k::getsockname(file, at.cast(), c as *mut _),
            205 => k::getpeername(file, at.cast(), c as *mut _),
            208 => k::setsockopt(file, b as c_int, c as c_int, d as *const _, e as u32),
            209 => k::getsockopt(file, b as c_int, c as c_int, d as *mut _, e as *mut _),
            210 => k::shutdown(file, b as c_int),
            // clone, for a process; the C library makes every thread.
            220 if a & 0x100 == 0 => o::fork(),
            227 => o::msync(a as *mut c_void, b as usize, c as c_int),
            242 => k::accept4(file, at.cast(), c as *mut _, d as c_int),
            260 => o::waitpid(file, b as *mut _, c as c_int),
            279 => o::memfd_create(a as *const _, b as u32),
            232 => o::mincore(a as *mut c_void, b as usize, c as *mut _),
            // prlimit64, of this process alone.
            261 if file == 0 || file == sys::getpid() => {
                let was = if d == 0 { 0 } else { o::getrlimit(b as c_int, d as *mut _) };
                if was == 0 && c != 0 { o::setrlimit(b as c_int, c as *const _) } else { was }
            }
            276 if e == 0 => f::renameat(file, at.cast(), c as c_int, d as *const _),
            // getrandom
            278 => {
                sys::arc4random_buf(a as *mut c_void, b as usize);
                return b as i64;
            }
            _ => unsupported("syscall", "the number", number as i64),
        }
    };
    i64::from(answer)
}

variadic! {
    syscall, syscall_with;
}
unsafe extern "C" fn syscall_with(r: &mut Registers, _stack: *const u8) {
    let [number, a, b, c, d, e, f] = r.first();
    r.answer(unsafe { call(number, [a, b, c, d, e, f]) });
}

/// Its arguments and x8, the number; the answer is an address, a count, or the error's number below 0. `errno` is the
/// C library's, which a kernel doesn't touch.
unsafe extern "C" fn answer(r: &mut [u64; 18]) {
    let before = errno();
    let [a, b, c, d, e, f, _, _, number, ..] = *r;
    let answer = unsafe { call(number, [a, b, c, d, e, f]) };
    r[0] = if answer == -1 { i64::from(-errno()) } else { answer } as u64;
    set_errno(before);
}

crate::thread::keeping_registers! {
    /// Where a library's `svc` leads (`thunk::kernel`): as a kernel, it changes x0 alone.
    pub entry, answer
}

super::same_but_errno! {
    writev(file: c_int, parts: *const c_void, n: c_int) -> isize;
    readv(file: c_int, parts: *const c_void, n: c_int) -> isize;
}
