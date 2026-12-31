//! The system calls, and nothing that knows why they are made.

use std::ffi::{CStr, c_char, c_int, c_long, c_ulong, c_void};

pub const NONE: c_int = 0;
pub const READ: c_int = 1;
pub const WRITE: c_int = 2;
pub const EXECUTE: c_int = 4;
pub const F_DUPFD_CLOEXEC: c_int = 67;
/// `dlopen`'s mode for a library of the host's own that the process keeps to itself: `RTLD_NOW` and `RTLD_LOCAL`.
pub const NOW_LOCAL: c_int = 0x2 | 0x4;
const PRIVATE_ANONYMOUS: c_int = 0x1002;

pub type Key = c_ulong;
pub type AtFork = Option<unsafe extern "C" fn()>;

/// `malloc_statistics_t`: how much memory is given out, and how much was taken for it.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Heap {
    pub blocks: u32,
    pub used: usize,
    pub most: usize,
    pub taken: usize,
}

/// `div_t` and `ldiv_t`: what `div` and `ldiv` answer.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Division<T> {
    pub whole: T,
    pub rest: T,
}

unsafe extern "C" {
    pub fn mmap(at: *mut c_void, size: usize, protection: c_int, flags: c_int, file: c_int, offset: i64) -> *mut c_void;
    pub fn munmap(at: *mut c_void, size: usize) -> c_int;
    pub fn madvise(at: *mut c_void, size: usize, advice: c_int) -> c_int;
    pub fn mprotect(at: *mut c_void, size: usize, protection: c_int) -> c_int;
    pub fn sys_icache_invalidate(at: *mut c_void, size: usize);
    pub fn pthread_key_create(key: *mut Key, end: Option<unsafe extern "C" fn(*mut c_void)>) -> c_int;
    pub fn pthread_getspecific(key: Key) -> *mut c_void;
    pub fn pthread_setspecific(key: Key, value: *const c_void) -> c_int;
    pub fn pthread_self() -> *mut c_void;
    pub fn pthread_atfork(before: AtFork, parent: AtFork, child: AtFork) -> c_int;
    pub fn arc4random_buf(to: *mut c_void, size: usize);
    pub fn _exit(code: c_int) -> !;
    // Given to a library as they are.
    pub fn atoi(s: *const c_char) -> c_int;
    pub fn malloc(size: usize) -> *mut c_void;
    pub fn free(at: *mut c_void);
}

/// New pages, zero, at an address of the system's choice.
pub fn map(size: usize, protection: c_int) -> Option<*mut u8> {
    // SAFETY: an anonymous mapping where the kernel likes touches nothing that exists.
    let at = unsafe { mmap(std::ptr::null_mut(), size, protection, PRIVATE_ANONYMOUS, -1, 0) };
    (at as isize != -1).then_some(at.cast())
}

/// The path an open file has (`F_GETPATH`), or `None` when `file` is none.
pub fn path_of(file: c_int) -> Option<std::ffi::CString> {
    let mut path = [0 as c_char; 1024];
    // SAFETY: F_GETPATH writes at most that many bytes, with their end.
    let done = unsafe { fcntl(file, 50, path.as_mut_ptr()) };
    // SAFETY: the path just written.
    (done == 0).then(|| unsafe { CStr::from_ptr(path.as_ptr()) }.to_owned())
}

/// Ends the process, and says why first.
pub fn end() -> ! {
    // SAFETY: takes no pointer and doesn't return.
    unsafe { _exit(97) }
}

/// `struct timespec`, the same on both.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TimeSpec {
    pub seconds: i64,
    pub nanoseconds: i64,
}

/// `struct stat`.
#[repr(C)]
#[derive(Debug)]
pub struct Stat {
    pub dev: i32,
    pub mode: u16,
    pub nlink: u16,
    pub ino: u64,
    pub uid: u32,
    pub gid: u32,
    pub rdev: i32,
    pub accessed: TimeSpec,
    pub modified: TimeSpec,
    pub changed: TimeSpec,
    pub created: TimeSpec,
    pub size: i64,
    pub blocks: i64,
    pub blksize: i32,
    unused: [i32; 7],
}
const _: () = assert!(size_of::<Stat>() == 144 && std::mem::offset_of!(Stat, size) == 96 && std::mem::offset_of!(Stat, accessed) == 32);

/// `struct statvfs`.
#[repr(C)]
#[derive(Debug)]
pub struct StatVfs {
    pub block: u64,
    pub fragment: u64,
    /// Blocks, free ones, those a user may have, and the same of files.
    pub counts: [u32; 6],
    pub id: u64,
    pub flags: u64,
    pub longest_name: u64,
}
const _: () = assert!(size_of::<StatVfs>() == 64 && std::mem::offset_of!(StatVfs, id) == 40);

/// `struct dirent`, of which an entry has only as much as its name needs.
#[repr(C)]
#[derive(Debug)]
pub struct Entry {
    pub ino: u64,
    pub offset: u64,
    length: u16,
    name_length: u16,
    pub kind: u8,
    pub name: [c_char; 1024],
}
const _: () = assert!(size_of::<Entry>() == 1048 && std::mem::offset_of!(Entry, name) == 21);

/// `struct flock`.
#[repr(C)]
#[derive(Debug)]
pub struct Lock {
    pub start: i64,
    pub length: i64,
    pub owner: c_int,
    pub kind: i16,
    pub from: i16,
}
const _: () = assert!(size_of::<Lock>() == 24);

/// `struct sigaction`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SignalAction {
    pub handler: usize,
    pub mask: u32,
    pub flags: c_int,
}
const _: () = assert!(size_of::<SignalAction>() == 16);

/// `stack_t`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SignalStack {
    pub at: usize,
    pub size: usize,
    pub flags: c_int,
}
const _: () = assert!(size_of::<SignalStack>() == 24);

/// `siginfo_t`.
#[repr(C)]
#[derive(Debug)]
pub struct SignalInfo {
    pub number: c_int,
    pub errno: c_int,
    pub code: c_int,
    pub pid: c_int,
    pub uid: u32,
    pub status: c_int,
    pub at: u64,
    rest: [u64; 9],
}
const _: () = assert!(size_of::<SignalInfo>() == 104 && std::mem::offset_of!(SignalInfo, at) == 24);

/// `ucontext_t`.
#[repr(C)]
#[derive(Debug)]
pub struct SignalContext {
    on_stack: c_int,
    pub mask: u32,
    stack: SignalStack,
    link: usize,
    size: usize,
    pub machine: *mut Machine,
}
const _: () = assert!(std::mem::offset_of!(SignalContext, machine) == 48);

/// `struct __darwin_mcontext64` on arm64.
#[repr(C, align(16))]
#[derive(Debug)]
pub struct Machine {
    pub fault: u64,
    pub syndrome: u32,
    exception: u32,
    /// x0 to x28, the frame pointer, the return address and the stack pointer.
    pub registers: [u64; 32],
    pub pc: u64,
    pub flags: u32,
    pad: u32,
    pub vectors: [u128; 32],
    pub vector_state: [u32; 2],
}
const _: () = assert!(std::mem::offset_of!(Machine, registers) == 16 && std::mem::offset_of!(Machine, vectors) == 288);

unsafe extern "C" {
    pub fn sigaction(n: c_int, new: *const SignalAction, old: *mut SignalAction) -> c_int;
    pub fn sigaltstack(new: *const SignalStack, old: *mut SignalStack) -> c_int;
    pub fn pthread_sigmask(how: c_int, set: *const u32, old: *mut u32) -> c_int;
    pub fn pthread_kill(thread: *mut c_void, n: c_int) -> c_int;
    pub fn kill(process: c_int, n: c_int) -> c_int;
    pub fn sigwait(set: *const u32, to: *mut c_int) -> c_int;
}

/// What `qsort` and `bsearch` compare with. It is the library's own code, which calls and is called as the host's is.
type Order = unsafe extern "C" fn(*const c_void, *const c_void) -> c_int;
type S = *const c_char;
type P = *mut c_void;

/// The address of `name` in the process, if some loaded object has it.
pub fn symbol(name: &std::ffi::CStr) -> Option<usize> {
    // `RTLD_DEFAULT`: the first object that has it.
    let any = std::ptr::without_provenance_mut(-2isize as usize);
    // SAFETY: a string that ends, and a handle `dlsym` has a name for.
    let at = unsafe { dlsym(any, name.as_ptr()) };
    (!at.is_null()).then_some(at as usize)
}

#[rustfmt::skip]
unsafe extern "C" {
    pub fn __error() -> *mut c_int;
    pub fn calloc(n: usize, size: usize) -> P;
    pub fn realloc(at: P, size: usize) -> P;
    pub fn posix_memalign(to: *mut P, align: usize, size: usize) -> c_int;
    pub fn getenv(name: S) -> *mut c_char;
    pub fn isatty(file: c_int) -> c_int;
    pub fn getuid() -> u32;
    pub fn sysconf(name: c_int) -> c_long;
    fn sysctlbyname(name: S, to: P, size: *mut usize, from: P, from_size: usize) -> c_int;
    pub fn dladdr(address: *const c_void, to: P) -> c_int;
    // Memory and text.
    pub fn memchr(s: *const c_void, c: c_int, n: usize) -> P;
    pub fn memcmp(a: *const c_void, b: *const c_void, n: usize) -> c_int;
    pub fn memcpy(to: P, from: *const c_void, n: usize) -> P;
    pub fn memmove(to: P, from: *const c_void, n: usize) -> P;
    pub fn memset(to: P, c: c_int, n: usize) -> P;
    pub fn strcmp(a: S, b: S) -> c_int;
    pub fn strncmp(a: S, b: S, n: usize) -> c_int;
    pub fn strlen(s: S) -> usize;
    pub fn strstr(s: S, what: S) -> *mut c_char;
    pub fn strlcpy(to: *mut c_char, from: S, size: usize) -> usize;
    pub fn wcslen(s: *const u32) -> usize;
    pub fn wmemchr(s: *const u32, c: u32, n: usize) -> *mut u32;
    pub fn wmemcpy(to: *mut u32, from: *const u32, n: usize) -> *mut u32;
    pub fn wmemmove(to: *mut u32, from: *const u32, n: usize) -> *mut u32;
    pub fn wmemset(to: *mut u32, c: u32, n: usize) -> *mut u32;
    // Numbers.
    pub fn atan2(a: f64, b: f64) -> f64;
    pub fn cbrt(a: f64) -> f64;
    pub fn cos(a: f64) -> f64;
    pub fn erf(a: f64) -> f64;
    pub fn exp(a: f64) -> f64;
    pub fn fmod(a: f64, b: f64) -> f64;
    pub fn hypot(a: f64, b: f64) -> f64;
    pub fn log(a: f64) -> f64;
    pub fn log1p(a: f64) -> f64;
    pub fn pow(a: f64, b: f64) -> f64;
    pub fn sin(a: f64) -> f64;
    pub fn sinh(a: f64) -> f64;
    pub fn tan(a: f64) -> f64;
    pub fn tgamma(a: f64) -> f64;
    pub fn strtoll_l(s: S, end: *mut *mut c_char, base: c_int, l: P) -> i64;
    pub fn strtoull_l(s: S, end: *mut *mut c_char, base: c_int, l: P) -> u64;
    pub fn wcstoll_l(s: *const u32, end: *mut *mut u32, base: c_int, l: P) -> i64;
    pub fn wcstoull_l(s: *const u32, end: *mut *mut u32, base: c_int, l: P) -> u64;
    pub fn strtod_l(s: S, end: *mut *mut c_char, l: P) -> f64;
    pub fn strtof_l(s: S, end: *mut *mut c_char, l: P) -> f32;
    pub fn wcstod_l(s: *const u32, end: *mut *mut u32, l: P) -> f64;
    pub fn wcstof_l(s: *const u32, end: *mut *mut u32, l: P) -> f32;
    // Locales. A `wint_t` is an `int` here.
    pub fn newlocale(mask: c_int, name: S, base: P) -> P;
    pub fn iswalpha_l(c: c_int, l: P) -> c_int;
    pub fn iswalnum_l(c: c_int, l: P) -> c_int;
    pub fn iswblank_l(c: c_int, l: P) -> c_int;
    pub fn iswcntrl_l(c: c_int, l: P) -> c_int;
    pub fn iswdigit_l(c: c_int, l: P) -> c_int;
    pub fn iswlower_l(c: c_int, l: P) -> c_int;
    pub fn iswgraph_l(c: c_int, l: P) -> c_int;
    pub fn iswprint_l(c: c_int, l: P) -> c_int;
    pub fn iswpunct_l(c: c_int, l: P) -> c_int;
    pub fn iswspace_l(c: c_int, l: P) -> c_int;
    pub fn iswupper_l(c: c_int, l: P) -> c_int;
    pub fn iswxdigit_l(c: c_int, l: P) -> c_int;
    pub fn towlower_l(c: c_int, l: P) -> c_int;
    pub fn towupper_l(c: c_int, l: P) -> c_int;
    pub fn strftime_l(to: *mut c_char, size: usize, format: S, time: *const c_void, l: P) -> usize;
    // A `va_list` is the address of the arguments, eight bytes each.
    pub fn vsnprintf_l(to: *mut c_char, size: usize, l: P, format: S, list: P) -> c_int;
    pub fn vswprintf_l(to: *mut u32, size: usize, l: P, format: *const u32, list: P) -> c_int;
    pub fn vsscanf_l(text: S, l: P, format: S, list: P) -> c_int;
    pub fn vfscanf_l(f: P, l: P, format: S, list: P) -> c_int;
    pub fn freopen(path: S, mode: S, f: P) -> P;
    // The Mac's regex is the BSD one bionic's comes from: the same `regex_t` and `regmatch_t`, flags and error numbers.
    pub fn regcomp(preg: P, pattern: S, flags: c_int) -> c_int;
    pub fn regexec(preg: *const c_void, text: S, nmatch: usize, pmatch: P, flags: c_int) -> c_int;
    pub fn regerror(code: c_int, preg: *const c_void, to: *mut c_char, size: usize) -> usize;
    pub fn regfree(preg: P);
    // Streams.
    pub static __stdinp: P;
    pub static __stdoutp: P;
    pub static __stderrp: P;
    pub fn fopen(path: S, mode: S) -> P;
    pub fn fdopen(file: c_int, mode: S) -> P;
    pub fn fclose(f: P) -> c_int;
    pub fn fflush(f: P) -> c_int;
    pub fn fileno(f: P) -> c_int;
    pub fn ferror(f: P) -> c_int;
    pub fn feof(f: P) -> c_int;
    pub fn fgets(to: *mut c_char, size: c_int, f: P) -> *mut c_char;
    pub fn getc(f: P) -> c_int;
    pub fn fread(to: P, size: usize, n: usize, f: P) -> usize;
    pub fn fwrite(from: *const c_void, size: usize, n: usize, f: P) -> usize;
    pub fn fputc(c: c_int, f: P) -> c_int;
    pub fn fputs(s: S, f: P) -> c_int;
    pub fn puts(s: S) -> c_int;
    pub fn ungetc(c: c_int, f: P) -> c_int;
    pub fn fseeko(f: P, offset: i64, whence: c_int) -> c_int;
    pub fn ftello(f: P) -> i64;
    pub fn funopen(cookie: *const c_void, read: *const c_void, write: *const c_void, seek: *const c_void, close: *const c_void) -> P;
    pub fn setvbuf(f: P, room: *mut c_char, mode: c_int, size: usize) -> c_int;
    pub fn fwide(f: P, mode: c_int) -> c_int;
    pub fn fputwc_l(c: c_int, f: P, l: P) -> c_int;
    pub fn getwc_l(f: P, l: P) -> c_int;
    pub fn ungetwc_l(c: c_int, f: P, l: P) -> c_int;
    // Files.
    pub fn close(file: c_int) -> c_int;
    pub fn open(path: S, flags: c_int, ...) -> c_int;
    pub fn openat(directory: c_int, path: S, flags: c_int, ...) -> c_int;
    pub fn fcntl(file: c_int, command: c_int, ...) -> c_int;
    pub fn ioctl(file: c_int, request: c_ulong, ...) -> c_int;
    pub fn stat(path: S, to: *mut Stat) -> c_int;
    pub fn lstat(path: S, to: *mut Stat) -> c_int;
    pub fn fstat(file: c_int, to: *mut Stat) -> c_int;
    pub fn fstatat(directory: c_int, path: S, to: *mut Stat, flags: c_int) -> c_int;
    pub fn fstatvfs(file: c_int, to: *mut StatVfs) -> c_int;
    pub fn statvfs(path: S, to: *mut StatVfs) -> c_int;
    pub fn opendir(path: S) -> P;
    pub fn fdopendir(file: c_int) -> P;
    pub fn closedir(d: P) -> c_int;
    pub fn dirfd(d: P) -> c_int;
    pub fn readdir(d: P) -> *mut Entry;
    pub fn unlinkat(directory: c_int, path: S, flags: c_int) -> c_int;
    pub fn fchmodat(directory: c_int, path: S, mode: u16, flags: c_int) -> c_int;
    pub fn chmod(path: S, mode: u16) -> c_int;
    pub fn fchmod(file: c_int, mode: u16) -> c_int;
    pub fn mkdir(path: S, mode: u16) -> c_int;
    pub fn mkfifo(path: S, mode: u16) -> c_int;
    pub fn umask(mask: u16) -> u16;
    pub fn mkdirat(directory: c_int, path: S, mode: u16) -> c_int;
    pub fn renameat(from_directory: c_int, from: S, to_directory: c_int, to: S) -> c_int;
    pub fn readlinkat(directory: c_int, path: S, to: *mut c_char, size: usize) -> isize;
    pub fn feclearexcept(which: c_int) -> c_int;
    pub fn fetestexcept(which: c_int) -> c_int;
    pub fn feraiseexcept(which: c_int) -> c_int;
    pub fn fegetround() -> c_int;
    pub fn fesetround(how: c_int) -> c_int;
    pub fn linkat(from_directory: c_int, from: S, to_directory: c_int, to: S, flags: c_int) -> c_int;
    pub fn futimens(file: c_int, times: *const [TimeSpec; 2]) -> c_int;
    pub fn utimensat(directory: c_int, path: S, times: *const [TimeSpec; 2], flags: c_int) -> c_int;
    pub fn pread(file: c_int, to: P, size: usize, offset: i64) -> i64;
    pub fn read(file: c_int, to: P, size: usize) -> isize;
    pub fn write(file: c_int, from: *const c_void, size: usize) -> isize;
    pub fn lseek(file: c_int, offset: i64, whence: c_int) -> i64;
    pub fn access(path: S, mode: c_int) -> c_int;
    pub fn faccessat(directory: c_int, path: S, mode: c_int, flags: c_int) -> c_int;
    pub fn symlinkat(to: S, directory: c_int, path: S) -> c_int;
    pub fn ilogb(a: f64) -> c_int;
    pub fn ffs(a: c_int) -> c_int;
    pub fn pathconf(path: S, name: c_int) -> c_long;
    pub fn pipe(files: *mut c_int) -> c_int;
    pub fn realpath(path: S, to: *mut c_char) -> *mut c_char;
    // Time.
    pub fn nanosleep(time: *const TimeSpec, left: *mut TimeSpec) -> c_int;
    pub fn usleep(microseconds: u32) -> c_int;
    pub fn time(to: *mut i64) -> i64;
    pub fn gmtime(time: *const i64) -> P;
    pub fn clock_gettime(clock: c_int, to: *mut TimeSpec) -> c_int;
    pub fn clock_getres(clock: c_int, to: *mut TimeSpec) -> c_int;
    // Threads.
    pub fn pthread_create(to: *mut P, a: *const c_void, run: extern "C" fn(P) -> P, argument: P) -> c_int;
    pub fn pthread_join(thread: P, to: *mut P) -> c_int;
    pub fn pthread_detach(thread: P) -> c_int;
    pub fn pthread_exit(value: P) -> !;
    pub fn pthread_setname_np(name: S) -> c_int;
    pub fn pthread_threadid_np(thread: P, to: *mut u64) -> c_int;
    pub fn pthread_attr_init(a: P) -> c_int;
    pub fn pthread_attr_destroy(a: P) -> c_int;
    pub fn pthread_attr_setstacksize(a: P, size: usize) -> c_int;
    pub fn pthread_attr_setdetachstate(a: P, state: c_int) -> c_int;
    pub fn getxattr(path: *const c_char, name: *const c_char, to: P, size: usize, position: u32, options: c_int) -> isize;
    pub fn fgetxattr(file: c_int, name: *const c_char, to: P, size: usize, position: u32, options: c_int) -> isize;
    pub fn fsetxattr(file: c_int, name: *const c_char, from: *const c_void, size: usize, position: u32, options: c_int) -> c_int;
    pub fn listxattr(path: *const c_char, to: *mut c_char, size: usize, options: c_int) -> isize;
    pub fn setxattr(path: *const c_char, name: *const c_char, from: *const c_void, size: usize, position: u32, options: c_int) -> c_int;
    pub fn pthread_mutexattr_init(a: P) -> c_int;
    pub fn pthread_mutexattr_settype(a: P, kind: c_int) -> c_int;
    pub fn pthread_mutexattr_destroy(a: P) -> c_int;
    pub fn pthread_mutex_init(m: P, a: *const c_void) -> c_int;
    pub fn pthread_mutex_destroy(m: P) -> c_int;
    pub fn pthread_mutex_lock(m: P) -> c_int;
    pub fn pthread_mutex_trylock(m: P) -> c_int;
    pub fn pthread_mutex_unlock(m: P) -> c_int;
    pub fn pthread_cond_init(c: P, a: *const c_void) -> c_int;
    pub fn pthread_cond_destroy(c: P) -> c_int;
    pub fn pthread_cond_signal(c: P) -> c_int;
    pub fn pthread_cond_broadcast(c: P) -> c_int;
    pub fn pthread_cond_wait(c: P, m: P) -> c_int;
    pub fn pthread_cond_timedwait(c: P, m: P, until: *const TimeSpec) -> c_int;
    pub fn pthread_cond_timedwait_relative_np(c: P, m: P, left: *const TimeSpec) -> c_int;
    pub fn pthread_rwlock_init(l: P, a: *const c_void) -> c_int;
    pub fn pthread_rwlock_destroy(l: P) -> c_int;
    pub fn pthread_rwlock_rdlock(l: P) -> c_int;
    pub fn pthread_rwlock_wrlock(l: P) -> c_int;
    pub fn pthread_rwlock_tryrdlock(l: P) -> c_int;
    pub fn pthread_rwlock_trywrlock(l: P) -> c_int;
    pub fn pthread_rwlock_unlock(l: P) -> c_int;
    // What apps' libraries ask for besides C++'s runtime.
    pub fn acos(a: f64) -> f64;
    pub fn acosh(a: f64) -> f64;
    pub fn asin(a: f64) -> f64;
    pub fn asinh(a: f64) -> f64;
    pub fn atan(a: f64) -> f64;
    pub fn atanh(a: f64) -> f64;
    pub fn ceil(a: f64) -> f64;
    pub fn erff(a: f32) -> f32;
    pub fn frexp(a: f64, to: *mut c_int) -> f64;
    pub fn frexpf(a: f32, to: *mut c_int) -> f32;
    pub fn ldexp(a: f64, by: c_int) -> f64;
    pub fn ldexpf(a: f32, by: c_int) -> f32;
    pub fn lrint(a: f64) -> i64;
    pub fn lrintf(a: f32) -> i64;
    pub fn nan(s: S) -> f64;
    pub fn nanf(s: S) -> f32;
    pub fn nextafterf(a: f32, b: f32) -> f32;
    pub fn __sincos(a: f64, sin: *mut f64, cos: *mut f64);
    pub fn __sincosf(a: f32, sin: *mut f32, cos: *mut f32);
    pub fn tanhf(a: f32) -> f32;
    pub fn srand(seed: u32);
    pub fn getrlimit(n: c_int, to: *mut [u64; 2]) -> c_int;
    pub fn setrlimit(n: c_int, new: *const [u64; 2]) -> c_int;
    pub fn getrusage(who: c_int, to: *mut [i64; 18]) -> c_int;
    pub fn msync(at: P, size: usize, flags: c_int) -> c_int;
    pub fn mincore(at: P, size: usize, to: *mut c_char) -> c_int;
    pub fn ftruncate(file: c_int, size: i64) -> c_int;
    pub fn rewinddir(d: P);
    pub fn cosh(a: f64) -> f64;
    pub fn erfc(a: f64) -> f64;
    pub fn exp2(a: f64) -> f64;
    pub fn expm1(a: f64) -> f64;
    pub fn fabs(a: f64) -> f64;
    pub fn floor(a: f64) -> f64;
    pub fn lgamma(a: f64) -> f64;
    pub fn log10(a: f64) -> f64;
    pub fn log2(a: f64) -> f64;
    pub fn rint(a: f64) -> f64;
    pub fn round(a: f64) -> f64;
    pub fn sqrt(a: f64) -> f64;
    pub fn tanh(a: f64) -> f64;
    pub fn trunc(a: f64) -> f64;
    pub fn acosf(a: f32) -> f32;
    pub fn asinf(a: f32) -> f32;
    pub fn atanf(a: f32) -> f32;
    pub fn ceilf(a: f32) -> f32;
    pub fn cosf(a: f32) -> f32;
    pub fn exp2f(a: f32) -> f32;
    pub fn expf(a: f32) -> f32;
    pub fn expm1f(a: f32) -> f32;
    pub fn fabsf(a: f32) -> f32;
    pub fn floorf(a: f32) -> f32;
    pub fn log10f(a: f32) -> f32;
    pub fn log2f(a: f32) -> f32;
    pub fn logf(a: f32) -> f32;
    pub fn roundf(a: f32) -> f32;
    pub fn sinf(a: f32) -> f32;
    pub fn sqrtf(a: f32) -> f32;
    pub fn tanf(a: f32) -> f32;
    pub fn truncf(a: f32) -> f32;
    pub fn atan2f(a: f32, b: f32) -> f32;
    pub fn fmodf(a: f32, b: f32) -> f32;
    pub fn hypotf(a: f32, b: f32) -> f32;
    pub fn powf(a: f32, b: f32) -> f32;
    pub fn bsearch(key: *const c_void, base: *const c_void, n: usize, size: usize, order: Order) -> P;
    pub fn qsort(base: P, n: usize, size: usize, order: Order);
    pub fn lfind(key: *const c_void, base: *const c_void, n: *mut usize, size: usize, order: Order) -> P;
    pub fn tsearch(key: *const c_void, root: *mut P, order: Order) -> P;
    pub fn tfind(key: *const c_void, root: *const P, order: Order) -> P;
    pub fn tdelete(key: *const c_void, root: *mut P, order: Order) -> P;
    pub fn twalk(root: *const c_void, each: extern "C" fn(*const c_void, c_int, c_int));
    pub fn strtok(s: *mut c_char, by: S) -> *mut c_char;
    pub fn stpcpy(to: *mut c_char, from: S) -> *mut c_char;
    pub fn ctime(at: *const i64) -> *mut c_char;
    pub fn strsep(at: *mut *mut c_char, any: S) -> *mut c_char;
    pub fn strcasestr(text: S, part: S) -> *mut c_char;
    pub fn wcscmp(a: *const u32, b: *const u32) -> c_int;
    pub fn wcsncpy(to: *mut u32, from: *const u32, n: usize) -> *mut u32;
    pub fn wcslcpy(to: *mut u32, from: *const u32, size: usize) -> usize;
    pub fn wcslcat(to: *mut u32, from: *const u32, size: usize) -> usize;
    pub fn wcsstr(text: *const u32, part: *const u32) -> *mut u32;
    pub fn flockfile(f: P);
    pub fn funlockfile(f: P);
    pub fn wcschr(s: *const u32, c: u32) -> *mut u32;
    pub fn scalbn(x: f64, n: c_int) -> f64;
    pub fn scalbnf(x: f32, n: c_int) -> f32;
    pub fn sleep(seconds: u32) -> u32;
    pub fn strcasecmp(a: S, b: S) -> c_int;
    pub fn strncasecmp(a: S, b: S, n: usize) -> c_int;
    pub fn strcat(to: *mut c_char, from: S) -> *mut c_char;
    pub fn strncat(to: *mut c_char, from: S, n: usize) -> *mut c_char;
    pub fn strcpy(to: *mut c_char, from: S) -> *mut c_char;
    pub fn strncpy(to: *mut c_char, from: S, n: usize) -> *mut c_char;
    pub fn strchr(s: S, c: c_int) -> *mut c_char;
    pub fn strrchr(s: S, c: c_int) -> *mut c_char;
    pub fn strspn(s: S, these: S) -> usize;
    pub fn strcspn(s: S, these: S) -> usize;
    pub fn strpbrk(s: S, these: S) -> *mut c_char;
    pub fn strnlen(s: S, n: usize) -> usize;
    pub fn strtok_r(s: *mut c_char, these: S, at: *mut *mut c_char) -> *mut c_char;
    pub fn strdup(s: S) -> *mut c_char;
    pub fn strndup(s: S, n: usize) -> *mut c_char;
    pub fn memmem(s: *const c_void, n: usize, what: *const c_void, size: usize) -> P;
    pub fn getpid() -> c_int;
    pub fn getppid() -> c_int;
    pub fn geteuid() -> u32;
    pub fn getgid() -> u32;
    pub fn getegid() -> u32;
    pub fn sched_yield() -> c_int;
    // A `struct tm` is the same on both sides.
    pub fn mktime(t: P) -> i64;
    pub fn timegm(t: P) -> i64;
    pub fn localtime(time: *const i64) -> P;
    pub fn localtime_r(time: *const i64, to: P) -> P;
    pub fn gmtime_r(time: *const i64, to: P) -> P;
    pub fn tzset();
    pub fn difftime(a: i64, b: i64) -> f64;
    pub fn poll(files: P, n: u32, milliseconds: c_int) -> c_int;
    pub fn dup(file: c_int) -> c_int;
    pub fn dup2(file: c_int, to: c_int) -> c_int;
    // Given to a library as they are.
    pub fn nextafter(a: f64, b: f64) -> f64;
    pub fn modf(x: f64, whole: *mut f64) -> f64;
    pub fn modff(x: f32, whole: *mut f32) -> f32;
    pub fn remainder(a: f64, b: f64) -> f64;
    pub fn remainderf(a: f32, b: f32) -> f32;
    pub fn cbrtf(x: f32) -> f32;
    pub fn asinhf(x: f32) -> f32;
    pub fn acoshf(x: f32) -> f32;
    pub fn atanhf(x: f32) -> f32;
    pub fn sinhf(x: f32) -> f32;
    pub fn coshf(x: f32) -> f32;
    pub fn erfcf(x: f32) -> f32;
    pub fn log1pf(x: f32) -> f32;
    pub fn lgammaf(x: f32) -> f32;
    pub fn tgammaf(x: f32) -> f32;
    pub fn atol(s: S) -> c_long;
    pub fn atoll(s: S) -> c_long;
    pub fn atof(s: S) -> f64;
    pub fn div(a: c_int, b: c_int) -> Division<c_int>;
    pub fn ldiv(a: c_long, b: c_long) -> Division<c_long>;
    pub fn inet_ntoa(address: u32) -> *mut c_char;
    pub fn pthread_cpu_number_np(to: *mut usize) -> c_int;
    pub fn proc_pidinfo(process: c_int, what: c_int, which: u64, to: P, size: c_int) -> c_int;
    pub fn malloc_zone_statistics(zone: P, to: *mut Heap);
    pub fn imaxabs(n: i64) -> i64;
    pub fn arc4random() -> u32;
    pub fn arc4random_uniform(end: u32) -> u32;
    pub fn random() -> c_long;
    pub fn srandom(seed: u32);
    pub fn ctime_r(time: *const i64, to: *mut c_char) -> *mut c_char;
    pub fn strptime(s: S, format: S, to: P) -> *mut c_char;
    pub fn getprogname() -> S;
    pub fn clock() -> c_long;
    // A jmp_buf is larger on Android, and no code but these looks into it.
    pub fn setjmp(to: P) -> c_int;
    pub fn _setjmp(to: P) -> c_int;
    pub fn sigsetjmp(to: P, mask: c_int) -> c_int;
    pub fn longjmp(to: P, answer: c_int) -> !;
    pub fn _longjmp(to: P, answer: c_int) -> !;
    pub fn siglongjmp(to: P, answer: c_int) -> !;
    pub static timezone: c_long;
    pub static daylight: c_int;
    pub static tzname: [S; 2];
    pub static optarg: S;
    pub static optind: c_int;
    pub fn rewind(f: P);
    pub fn clearerr(f: P);
    pub fn getline(to: *mut *mut c_char, room: *mut usize, f: P) -> isize;
    pub fn select(n: c_int, read: P, write: P, other: P, left: P) -> c_int;
    pub fn getnameinfo(a: *const u8, size: u32, host: *mut c_char, hosts: u32, service: *mut c_char, services: u32, flags: c_int) -> c_int;
    pub fn strlcat(to: *mut c_char, from: S, size: usize) -> usize;
    pub fn dlopen(path: S, mode: c_int) -> P;
    pub fn dlsym(library: P, name: S) -> P;
    pub fn dlerror() -> S;
    pub fn kqueue() -> c_int;
    pub fn _NSGetEnviron() -> *mut *mut *mut c_char;
    pub fn pthread_getname_np(thread: P, to: *mut c_char, size: usize) -> c_int;
    pub fn kevent(
        queue: c_int,
        changes: *const crate::bionic::events::Event,
        n: c_int,
        to: *mut crate::bionic::events::Event,
        room: c_int,
        left: *const TimeSpec,
    ) -> c_int;
    pub fn socket(family: c_int, kind: c_int, protocol: c_int) -> c_int;
    pub fn socketpair(family: c_int, kind: c_int, protocol: c_int, to: *mut c_int) -> c_int;
    pub fn connect(file: c_int, to: *const c_void, size: u32) -> c_int;
    pub fn bind(file: c_int, to: *const c_void, size: u32) -> c_int;
    pub fn accept(file: c_int, to: P, size: *mut u32) -> c_int;
    pub fn getsockname(file: c_int, to: P, size: *mut u32) -> c_int;
    pub fn getpeername(file: c_int, to: P, size: *mut u32) -> c_int;
    pub fn setsockopt(file: c_int, level: c_int, name: c_int, value: *const c_void, size: u32) -> c_int;
    pub fn getsockopt(file: c_int, level: c_int, name: c_int, to: P, size: *mut u32) -> c_int;
    pub fn sendto(file: c_int, from: *const c_void, n: usize, flags: c_int, to: *const c_void, size: u32) -> isize;
    pub fn recvfrom(file: c_int, to: P, n: usize, flags: c_int, from: P, size: *mut u32) -> isize;
    pub fn sendmsg(file: c_int, m: *const Message, flags: c_int) -> isize;
    pub fn recvmsg(file: c_int, m: *mut Message, flags: c_int) -> isize;
    pub fn malloc_size(at: *const c_void) -> usize;
    pub fn pthread_get_stackaddr_np(thread: P) -> P;
    pub fn pthread_get_stacksize_np(thread: P) -> usize;
    pub fn fnmatch(pattern: S, name: S, flags: c_int) -> c_int;
    static mach_task_self_: u32;
    fn mach_vm_read_overwrite(task: u32, at: u64, size: u64, to: u64, read: *mut u64) -> c_int;
}

/// Whether the processor has a feature, by its name for `sysctl`.
pub fn feature(name: &CStr) -> bool {
    let (mut on, mut size) = (0 as c_int, size_of::<c_int>());
    // SAFETY: a name, and a place for an `int` with its size.
    let e = unsafe { sysctlbyname(name.as_ptr(), (&raw mut on).cast(), &mut size, std::ptr::null_mut(), 0) };
    e == 0 && on != 0
}

/// The start and end of the mapping that has `at`, or else of the next one, and how it is protected.
pub fn region(at: usize) -> Option<(usize, usize, c_int)> {
    resident(at).map(|(start, end, protection, _)| (start, end, protection))
}

/// As [`region`], and how many of its pages are in memory.
pub fn resident(at: usize) -> Option<(usize, usize, c_int, usize)> {
    unsafe extern "C" {
        fn mach_vm_region_recurse(task: u32, at: &mut u64, size: &mut u64, depth: &mut u32, to: *mut c_int, count: &mut u32) -> c_int;
    }
    // vm_region_submap_info_64: the first member is the protection, the seventh the pages. Any depth: the innermost.
    let (mut start, mut size, mut depth, mut to, mut count) = (at as u64, 0, 1000, [0; 32], 21);
    // SAFETY: room for more than the 21 numbers that are said to fit.
    let e = unsafe { mach_vm_region_recurse(mach_task_self_, &mut start, &mut size, &mut depth, to.as_mut_ptr(), &mut count) };
    (e == 0).then_some((start as usize, (start + size) as usize, to[0], to[6] as u32 as usize))
}

/// Whether the eight bytes at an address can be read, without reading them here.
pub fn readable(at: u64) -> bool {
    let (mut to, mut n) = (0u64, 0u64);
    // SAFETY: the kernel copies them to `to`, or says why it can't.
    unsafe { mach_vm_read_overwrite(mach_task_self_, at, 8, &raw mut to as u64, &mut n) == 0 }
}

/// `struct msghdr`.
#[repr(C)]
#[derive(Debug)]
pub struct Message {
    pub name: P,
    pub name_size: u32,
    pub parts: P,
    pub parts_count: c_int,
    pub control: P,
    pub control_size: u32,
    pub flags: c_int,
}

/// Nanoseconds that never go back.
pub fn now() -> i128 {
    let mut t = TimeSpec::default();
    // SAFETY: room for one. CLOCK_MONOTONIC is 6 here.
    unsafe { clock_gettime(6, &mut t) };
    i128::from(t.seconds) * 1_000_000_000 + i128::from(t.nanoseconds)
}

/// This process's threads, one after another, until `f` has an answer. One that ends meanwhile is still a pointer that
/// `pthread_threadid_np` and `pthread_kill` look up first.
pub fn threads<T>(mut f: impl FnMut(P) -> Option<T>) -> Option<T> {
    #[allow(clashing_extern_declarations)]
    unsafe extern "C" {
        static mach_task_self_: u32;
        fn task_threads(task: u32, to: &mut *mut u32, n: &mut u32) -> c_int;
        fn pthread_from_mach_thread_np(thread: u32) -> P;
        fn mach_port_deallocate(task: u32, port: u32) -> c_int;
        fn vm_deallocate(task: u32, at: usize, size: usize) -> c_int;
    }
    let (mut list, mut n) = (std::ptr::null_mut(), 0);
    // SAFETY: this process's own threads: the list and a right to each are ours, and given back below.
    unsafe {
        if task_threads(mach_task_self_, &mut list, &mut n) != 0 {
            return None;
        }
        let mut found = None;
        for &port in std::slice::from_raw_parts(list, n as usize) {
            let thread = pthread_from_mach_thread_np(port);
            if found.is_none() && !thread.is_null() {
                found = f(thread);
            }
            mach_port_deallocate(mach_task_self_, port);
        }
        vm_deallocate(mach_task_self_, list as usize, n as usize * size_of::<u32>());
        found
    }
}
