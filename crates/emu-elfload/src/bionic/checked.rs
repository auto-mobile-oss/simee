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
