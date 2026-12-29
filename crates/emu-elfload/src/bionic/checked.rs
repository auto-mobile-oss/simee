//! The functions a library built with `_FORTIFY_SOURCE` calls: the plain ones, told how large the caller's buffer is. One
//! that would leave it ends the run, as on Android, before it writes anything.

use std::ffi::{c_char, c_int, c_uint, c_void};

use super::{files, streams, text};
use crate::calls::Arguments;
use crate::sys;

/// Ends the run unless `needed` bytes fit in a buffer of `size`; one of unknown size has the largest number.
fn fits(function: &str, needed: usize, size: usize) {
    if needed > size {
        say!("FORTIFY: {function}: {needed} bytes for a buffer of {size}");
        sys::end()
    }
}

pub unsafe extern "C" fn memcpy(to: *mut c_void, from: *const c_void, n: usize, size: usize) -> *mut c_void {
    fits("memcpy", n, size);
    unsafe { sys::memcpy(to, from, n) }
}
pub unsafe extern "C" fn memmove(to: *mut c_void, from: *const c_void, n: usize, size: usize) -> *mut c_void {
    fits("memmove", n, size);
    unsafe { sys::memmove(to, from, n) }
}
pub unsafe extern "C" fn memset(to: *mut c_void, byte: c_int, n: usize, size: usize) -> *mut c_void {
    fits("memset", n, size);
    unsafe { sys::memset(to, byte, n) }
}
pub unsafe extern "C" fn strlen(s: *const c_char, size: usize) -> usize {
    let n = unsafe { sys::strlen(s) };
    fits("strlen", n + 1, size);
    n
}
pub unsafe extern "C" fn strchr(s: *const c_char, c: c_int, size: usize) -> *mut c_char {
    unsafe { strlen(s, size) };
    unsafe { sys::strchr(s, c) }
}
pub unsafe extern "C" fn strrchr(s: *const c_char, c: c_int, size: usize) -> *mut c_char {
    unsafe { strlen(s, size) };
    unsafe { sys::strrchr(s, c) }
}
pub unsafe extern "C" fn strcpy(to: *mut c_char, from: *const c_char, size: usize) -> *mut c_char {
    let n = unsafe { sys::strlen(from) } + 1;
    fits("strcpy", n, size);
    unsafe { sys::memcpy(to.cast(), from.cast(), n) }.cast()
}
pub unsafe extern "C" fn strcat(to: *mut c_char, from: *const c_char, size: usize) -> *mut c_char {
    let (at, n) = unsafe { (sys::strlen(to), sys::strlen(from) + 1) };
    fits("strcat", at + n, size);
    unsafe { sys::memcpy(to.add(at).cast(), from.cast(), n) };
    to
}
pub unsafe extern "C" fn strncpy(to: *mut c_char, from: *const c_char, n: usize, size: usize) -> *mut c_char {
    fits("strncpy", n, size);
    unsafe { sys::strncpy(to, from, n) }
}
/// Told how large the buffer it reads is, too.
pub unsafe extern "C" fn strncpy2(to: *mut c_char, from: *const c_char, n: usize, size: usize, from_size: usize) -> *mut c_char {
    fits("strncpy", n, size);
    let read = unsafe { sys::strnlen(from, n) };
    fits("strncpy", if read < n { read + 1 } else { n }, from_size);
    unsafe { sys::strncpy(to, from, n) }
}
pub unsafe extern "C" fn strlcpy(to: *mut c_char, from: *const c_char, n: usize, size: usize) -> usize {
    fits("strlcpy", n, size);
    unsafe { sys::strlcpy(to, from, n) }
}
pub unsafe extern "C" fn vsnprintf(to: *mut u8, n: usize, _flags: c_int, size: usize, format: *const c_char, a: &mut Arguments) -> c_int {
    fits("vsnprintf", n, size);
    unsafe { streams::vsnprintf(to, n, format, a) }
}
pub unsafe extern "C" fn read(file: c_int, to: *mut c_void, n: usize, size: usize) -> isize {
    fits("read", n, size);
    unsafe { files::read(file, to, n) }
}
pub unsafe extern "C" fn readlink(path: *const c_char, to: *mut c_char, n: usize, size: usize) -> i64 {
    fits("readlink", n, size);
    unsafe { files::readlink(path, to, n) }
}

/// `open` with no mode, which one that makes a file needs.
pub unsafe extern "C" fn open(path: *const c_char, flags: c_int) -> c_int {
    // O_CREAT, and O_TMPFILE without the O_DIRECTORY that is part of it
    if flags & 0x40 != 0 || flags & 0x40_0000 != 0 {
        say!("FORTIFY: open: it makes a file and has no mode");
        sys::end()
    }
    unsafe { files::open(path, flags, 0 as c_uint) }
}

pub unsafe extern "C" fn assert2(file: *const c_char, line: c_int, function: *const c_char, what: *const c_char) -> ! {
    let said = |s| unsafe { text::shown(s) };
    say!("{}:{line}: {}: assertion \"{}\" failed", said(file), said(function), said(what));
    sys::end()
}
pub unsafe extern "C" fn fread(to: *mut c_void, size: usize, count: usize, f: *mut c_void, room: usize) -> usize {
    fits("fread", size.saturating_mul(count), room);
    unsafe { streams::fread(to, size, count, f) }
}
pub unsafe extern "C" fn fwrite(from: *const c_void, size: usize, count: usize, f: *mut c_void, room: usize) -> usize {
    fits("fwrite", size.saturating_mul(count), room);
    unsafe { streams::fwrite(from, size, count, f) }
}
pub unsafe extern "C" fn pread(file: c_int, to: *mut c_void, n: usize, offset: i64, size: usize) -> i64 {
    fits("pread", n, size);
    unsafe { super::maps::pread(file, to, n, offset) }
}
pub unsafe extern "C" fn poll(files: *mut super::maps::Poll, n: u32, milliseconds: c_int, size: usize) -> c_int {
    fits("poll", (n as usize).saturating_mul(size_of::<super::maps::Poll>()), size);
    unsafe { super::maps::poll(files, n, milliseconds) }
}
pub unsafe extern "C" fn write(file: c_int, from: *const c_void, n: usize, size: usize) -> isize {
    fits("write", n, size);
    unsafe { files::write(file, from, n) }
}
pub unsafe extern "C" fn memchr(s: *const c_void, c: c_int, n: usize, size: usize) -> *mut c_void {
    fits("memchr", n, size);
    unsafe { sys::memchr(s, c, n) }
}
/// `openat` with no mode, which one that makes a file would need.
pub unsafe extern "C" fn openat(directory: c_int, path: *const c_char, flags: c_int) -> c_int {
    fits("openat: a mode for O_CREAT", usize::from(flags & 0x40 != 0), 0);
    unsafe { files::openat(directory, path, flags, 0) }
}
pub unsafe extern "C" fn pwrite(file: c_int, from: *const c_void, n: usize, offset: i64, size: usize) -> i64 {
    fits("pwrite", n, size);
    unsafe { super::maps::pwrite(file, from, n, offset) }
}
/// The text is made elsewhere first, and only one that fits is copied.
pub unsafe extern "C" fn vsprintf(to: *mut u8, _flags: c_int, size: usize, format: *const c_char, a: &mut Arguments) -> c_int {
    let mut made = std::ptr::null_mut();
    let n = unsafe { streams::vasprintf(&mut made, format, a) };
    if n >= 0 {
        fits("vsprintf", n as usize + 1, size);
        unsafe { sys::memcpy(to.cast(), made.cast(), n as usize + 1) };
        unsafe { sys::free(made.cast()) };
    }
    n
}

/// A bit of an `fd_set`, whose words are longer on Android and whose bits lie the same.
fn fd(function: &str, file: c_int, size: usize) -> (usize, u8) {
    fits(function, usize::try_from(file).map_or(usize::MAX, |f| f / 8 + 1), size.min(128));
    (file as usize / 8, 1 << (file % 8))
}
pub unsafe extern "C" fn fd_set(file: c_int, set: *mut u8, size: usize) {
    let (at, bit) = fd("FD_SET", file, size);
    unsafe { *set.add(at) |= bit };
}
pub unsafe extern "C" fn fd_clear(file: c_int, set: *mut u8, size: usize) {
    let (at, bit) = fd("FD_CLR", file, size);
    unsafe { *set.add(at) &= !bit };
}
pub unsafe extern "C" fn fd_is_set(file: c_int, set: *const u8, size: usize) -> c_int {
    let (at, bit) = fd("FD_ISSET", file, size);
    c_int::from(unsafe { *set.add(at) } & bit != 0)
}
pub unsafe extern "C" fn sendto(file: c_int, from: *const c_void, n: usize, room: usize, flags: c_int, to: *const u8, size: u32) -> isize {
    fits("sendto", n, room);
    unsafe { super::sockets::sendto(file, from, n, flags, to, size) }
}
pub unsafe extern "C" fn assert(file: *const c_char, line: c_int, what: *const c_char) -> ! {
    unsafe { assert2(file, line, c"".as_ptr(), what) }
}
pub unsafe extern "C" fn strncat(to: *mut c_char, from: *const c_char, n: usize, size: usize) -> *mut c_char {
    let (at, more) = unsafe { (sys::strlen(to), sys::strnlen(from, n)) };
    fits("strncat", at + more + 1, size);
    unsafe { sys::strncat(to, from, n) }
}
pub unsafe extern "C" fn strlcat(to: *mut c_char, from: *const c_char, n: usize, size: usize) -> usize {
    fits("strlcat", n, size);
    unsafe { sys::strlcat(to, from, n) }
}
