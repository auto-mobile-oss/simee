//! The system calls of Linux, declared by hand: the library links no crate. These are the calls the loader makes for
//! itself; the C functions a library gets are glibc's own (`bionic`).

use std::ffi::{CString, c_char, c_int, c_uint, c_void};

// The math library, which a library's `sin` and the rest are found in by name: it has to be in the process, which a
// linker leaves out of a program that calls none of it. A function of it that is held by a static is called by none and
// is enough for the linker to need the library.
#[link(name = "m")]
unsafe extern "C" {
    fn cos(x: f64) -> f64;
}
#[used]
static MATH_LIBRARY: unsafe extern "C" fn(f64) -> f64 = cos;

pub const NONE: c_int = 0;
pub const READ: c_int = 1;
pub const WRITE: c_int = 2;
pub const EXECUTE: c_int = 4;
/// `MAP_PRIVATE | MAP_ANONYMOUS`.
const PRIVATE_ANONYMOUS: c_int = 0x22;
pub const F_DUPFD_CLOEXEC: c_int = 1030;

/// `struct timespec`, Android's and glibc's.
#[repr(C)]
pub struct TimeSpec {
    pub seconds: i64,
    pub nanoseconds: i64,
}

/// glibc's `pthread_key_t`.
pub type Key = c_uint;
pub type AtFork = Option<unsafe extern "C" fn()>;

unsafe extern "C" {
    pub fn mmap(at: *mut c_void, size: usize, protection: c_int, flags: c_int, file: c_int, offset: i64) -> *mut c_void;
    pub fn munmap(at: *mut c_void, size: usize) -> c_int;
    pub fn mprotect(at: *mut c_void, size: usize, protection: c_int) -> c_int;
    pub fn pthread_key_create(key: *mut Key, end: Option<unsafe extern "C" fn(*mut c_void)>) -> c_int;
    pub fn pthread_getspecific(key: Key) -> *mut c_void;
    pub fn pthread_setspecific(key: Key, value: *const c_void) -> c_int;
    pub fn pthread_self() -> *mut c_void;
    pub fn gettid() -> c_int;
    pub fn clock_gettime(clock: c_int, to: *mut TimeSpec) -> c_int;
    pub fn free(at: *mut c_void);
    pub fn memcpy(to: *mut c_void, from: *const c_void, n: usize) -> *mut c_void;
    pub fn pthread_atfork(before: AtFork, parent: AtFork, child: AtFork) -> c_int;
    pub fn getrandom(to: *mut c_void, size: usize, flags: c_uint) -> isize;
    pub fn fcntl(file: c_int, command: c_int, ...) -> c_int;
    pub fn write(file: c_int, from: *const c_void, size: usize) -> isize;
    pub fn dup2(from: c_int, to: c_int) -> c_int;
    pub fn _exit(code: c_int) -> !;
    pub fn dlopen(path: *const std::ffi::c_char, mode: c_int) -> *mut c_void;
    pub fn dlsym(handle: *mut c_void, name: *const std::ffi::c_char) -> *mut c_void;
    pub fn dlerror() -> *const std::ffi::c_char;
    pub fn dladdr(address: *const c_void, to: *mut c_void) -> c_int;
    fn readlink(path: *const c_char, to: *mut c_char, size: usize) -> isize;
}

/// `dlopen`'s mode for a library of the host's own that the process keeps to itself: `RTLD_NOW`, and `RTLD_LOCAL` (glibc's 0).
pub const NOW_LOCAL: c_int = 0x2;

/// `dlsym`'s handle for "the first object that has it, in the order the process searched".
pub const RTLD_DEFAULT: *mut c_void = std::ptr::null_mut();

/// What `mprotect` to run asks of the processor's caches on arm64. An x86-64 processor keeps them coherent.
///
/// # Safety
/// Takes no pointer that it follows.
pub unsafe fn sys_icache_invalidate(_at: *mut c_void, _size: usize) {}

/// The alignment of what [`map`] answers: the loader's pages are 16 KB, as a Mac's are (`emu-elfmath`'s `PAGE`), and each
/// boundary of an image is a multiple of it from the image's start. A Linux page is 4 KB, so every such boundary is a
/// page's, and the image itself starts on one of the 16 KB so that what a library asks of its own alignment holds.
const ALIGN: usize = 16384;

/// New pages, zero, 16 KB aligned, at an address of the system's choice.
pub fn map(size: usize, protection: c_int) -> Option<*mut u8> {
    let room = size.checked_add(ALIGN)?;
    // SAFETY: an anonymous mapping where the kernel likes touches nothing that exists.
    let all = unsafe { mmap(std::ptr::null_mut(), room, protection, PRIVATE_ANONYMOUS, -1, 0) };
    if all as isize == -1 {
        return None;
    }
    let start = (all as usize).next_multiple_of(ALIGN);
    let (head, tail) = (start - all as usize, all as usize + room - (start + size));
    // SAFETY: the parts of the pages just made that are before and after what is kept, which nobody has.
    unsafe {
        if head > 0 {
            munmap(all, head);
        }
        if tail > 0 {
            munmap((start + size) as *mut c_void, tail);
        }
    }
    Some(start as *mut u8)
}

/// The path an open file has, or `None` when `file` is none.
pub fn path_of(file: c_int) -> Option<CString> {
    let link = CString::new(format!("/proc/self/fd/{file}")).ok()?;
    let mut path = vec![0u8; 4096];
    // SAFETY: a path that ends, and room for as many bytes as are said.
    let n = unsafe { readlink(link.as_ptr(), path.as_mut_ptr().cast(), path.len()) };
    path.truncate(usize::try_from(n).ok()?);
    CString::new(path).ok()
}

/// Ends the process, and says why first.
pub fn end() -> ! {
    // SAFETY: takes no pointer and doesn't return.
    unsafe { _exit(97) }
}

/// Eight random bytes for a thread's stack guard.
pub fn random(to: &mut [u8; 8]) {
    // SAFETY: a place for eight bytes. A short or failed read leaves the zeros, which is a guard as good as any
    // that a library can't read: it never writes it.
    unsafe { getrandom(to.as_mut_ptr().cast(), 8, 0) };
}

/// The address of `name` in the process, if some loaded object has it.
pub fn symbol(name: &std::ffi::CStr) -> Option<usize> {
    // SAFETY: a string that ends, and a handle `dlsym` has a name for.
    let at = unsafe { dlsym(RTLD_DEFAULT, name.as_ptr()) };
    (!at.is_null()).then_some(at as usize)
}
