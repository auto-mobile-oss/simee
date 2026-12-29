//! The `_FORTIFY_SOURCE` entries bionic has that glibc doesn't (`fortify.cpp`, Android 16): each is told how large the
//! caller's buffer is, checks what the call would read or write against it, and calls the plain function. A call that
//! would go past the buffer ends the run, naming what it prevented in bionic's own words, before it reads or writes.
//! glibc's own `__memcpy_chk` and kin are the `same` rows of the table, and are not here.

use std::ffi::{c_char, c_int, c_void};

use super::stdio;
use crate::sys;

unsafe extern "C" {
    #[link_name = "write"]
    fn host_write(file: c_int, from: *const c_void, n: usize) -> isize;
    #[link_name = "pwrite"]
    fn host_pwrite(file: c_int, from: *const c_void, n: usize, offset: i64) -> isize;
    #[link_name = "pwrite64"]
    fn host_pwrite64(file: c_int, from: *const c_void, n: usize, offset: i64) -> isize;
    #[link_name = "sendto"]
    fn host_sendto(file: c_int, from: *const c_void, n: usize, flags: c_int, to: *const c_void, size: u32) -> isize;
    #[link_name = "memchr"]
    fn host_memchr(s: *const c_void, c: c_int, n: usize) -> *mut c_void;
    fn strnlen(s: *const c_char, n: usize) -> usize;
    #[link_name = "umask"]
    fn host_umask(mode: u32) -> u32;
}

/// bionic's `__fortify_fatal`: says what happened and ends the process.
fn fatal(what: std::fmt::Arguments<'_>) -> ! {
    say!("FORTIFY: {what}");
    sys::end()
}

fn check_buffer_access(function: &str, action: &str, claim: usize, actual: usize) {
    if claim > actual {
        fatal(format_args!("{function}: prevented {claim}-byte {action} {actual}-byte buffer"));
    }
}

fn check_count(function: &str, identifier: &str, value: usize) {
    if value > isize::MAX as usize {
        fatal(format_args!("{function}: {identifier} {value} > SSIZE_MAX"));
    }
}

/// The glibc `FD_SETSIZE`, which Android's is too.
const FD_SETSIZE: c_int = 1024;

fn check_fd_set(function: &str, file: c_int, set_size: usize) {
    if file < 0 {
        fatal(format_args!("{function}: file descriptor {file} < 0"));
    }
    if file >= FD_SETSIZE {
        fatal(format_args!("{function}: file descriptor {file} >= FD_SETSIZE {FD_SETSIZE}"));
    }
    if set_size < size_of::<[u64; 16]>() {
        fatal(format_args!("{function}: set size {set_size} is too small to be an fd_set"));
    }
}

/// The length of the text at `s`, which may not be past `s_len` bytes.
unsafe fn length(s: *const c_char) -> usize {
    // SAFETY: a string that ends.
    unsafe { std::ffi::CStr::from_ptr(s) }.to_bytes().len()
}

pub unsafe extern "C" fn strlen_chk(s: *const c_char, s_len: usize) -> usize {
    // SAFETY: a string that ends, as bionic's own reads it before it asks where.
    let n = unsafe { length(s) };
    if n >= s_len {
        fatal(format_args!("strlen: detected read past end of buffer"));
    }
    n
}

pub unsafe extern "C" fn strchr_chk(s: *const c_char, c: c_int, s_len: usize) -> *const c_char {
    let mut left = s_len;
    let mut p = s;
    loop {
        if left == 0 {
            fatal(format_args!("strchr: prevented read past end of buffer"));
        }
        // SAFETY: within the buffer the caller named.
        let b = unsafe { *p };
        if b == c as c_char {
            return p;
        }
        if b == 0 {
            return std::ptr::null();
        }
        // SAFETY: one byte on, which the next turn checks against the buffer.
        p = unsafe { p.add(1) };
        left -= 1;
    }
}

pub unsafe extern "C" fn strrchr_chk(s: *const c_char, c: c_int, s_len: usize) -> *const c_char {
    let (mut left, mut p, mut last) = (s_len, s, std::ptr::null());
    loop {
        if left == 0 {
            fatal(format_args!("strrchr: prevented read past end of buffer"));
        }
        // SAFETY: within the buffer the caller named.
        let b = unsafe { *p };
        if b == c as c_char {
            last = p;
        }
        if b == 0 {
            return last;
        }
        // SAFETY: one byte on, which the next turn checks against the buffer.
        p = unsafe { p.add(1) };
        left -= 1;
    }
}

pub unsafe extern "C" fn memchr_chk(s: *const c_void, c: c_int, n: usize, actual: usize) -> *mut c_void {
    check_buffer_access("memchr", "read from", n, actual);
    // SAFETY: `n` bytes, which fit.
    unsafe { host_memchr(s, c, n) }
}

/// BSD's `strlcpy`: copies what fits with an end, answers the length of the source.
unsafe fn strlcpy(to: *mut c_char, from: *const c_char, size: usize) -> usize {
    // SAFETY: a string that ends.
    let n = unsafe { length(from) };
    if size > 0 {
        let copy = n.min(size - 1);
        // SAFETY: `size` bytes at `to`, of which `copy + 1` are written.
        unsafe {
            std::ptr::copy_nonoverlapping(from, to, copy);
            *to.add(copy) = 0;
        }
    }
    n
}

pub unsafe extern "C" fn strlcpy_chk(to: *mut c_char, from: *const c_char, size: usize, actual: usize) -> usize {
    check_buffer_access("strlcpy", "write into", size, actual);
    // SAFETY: as checked.
    unsafe { strlcpy(to, from, size) }
}

pub unsafe extern "C" fn strlcat_chk(to: *mut c_char, from: *const c_char, size: usize, actual: usize) -> usize {
    check_buffer_access("strlcat", "write into", size, actual);
    // BSD's: the length of what is there (at most `size`), and what fits after it with an end.
    // SAFETY: `size` bytes at `to`, which `strnlen` stays within, and a string that ends.
    unsafe {
        let have = strnlen(to, size);
        let n = length(from);
        if have == size {
            return size + n;
        }
        strlcpy(to.add(have), from, size - have);
        have + n
    }
}

/// `strncpy` that also checks what it reads against the source's buffer.
pub unsafe extern "C" fn strncpy_chk2(to: *mut c_char, from: *const c_char, n: usize, dst_len: usize, src_len: usize) -> *mut c_char {
    check_buffer_access("strncpy", "write into", n, dst_len);
    let mut at = 0;
    while at < n {
        if at >= src_len {
            fatal(format_args!("strncpy: detected read past end of {src_len}-byte buffer"));
        }
        // SAFETY: `n` bytes of `to`, and bytes of `from` that are within `src_len`.
        let b = unsafe { *from.add(at) };
        unsafe { *to.add(at) = b };
        at += 1;
        if b == 0 {
            // SAFETY: the rest of the `n` bytes of `to`.
            unsafe { std::ptr::write_bytes(to.add(at), 0, n - at) };
            break;
        }
    }
    to
}

pub unsafe extern "C" fn write_chk(file: c_int, from: *const c_void, n: usize, size: usize) -> isize {
    check_count("write", "count", n);
    check_buffer_access("write", "read from", n, size);
    // SAFETY: `n` bytes, which fit.
    unsafe { host_write(file, from, n) }
}

pub unsafe extern "C" fn pwrite_chk(file: c_int, from: *const c_void, n: usize, offset: i64, size: usize) -> isize {
    check_count("pwrite", "count", n);
    check_buffer_access("pwrite", "read from", n, size);
    // SAFETY: as above.
    unsafe { host_pwrite(file, from, n, offset) }
}

pub unsafe extern "C" fn pwrite64_chk(file: c_int, from: *const c_void, n: usize, offset: i64, size: usize) -> isize {
    check_count("pwrite64", "count", n);
    check_buffer_access("pwrite64", "read from", n, size);
    // SAFETY: as above.
    unsafe { host_pwrite64(file, from, n, offset) }
}

pub unsafe extern "C" fn sendto_chk(
    file: c_int,
    from: *const c_void,
    n: usize,
    size: usize,
    flags: c_int,
    to: *const c_void,
    to_size: u32,
) -> isize {
    check_buffer_access("sendto", "read from", n, size);
    // SAFETY: `n` bytes, which fit, and an address as the library gave it (the layouts agree).
    unsafe { host_sendto(file, from, n, flags, to, to_size) }
}

pub unsafe extern "C" fn fread_chk(to: *mut c_void, size: usize, count: usize, f: *mut c_void, room: usize) -> usize {
    // An overflow is for `fread` to refuse.
    if let Some(total) = size.checked_mul(count) {
        check_buffer_access("fread", "write into", total, room);
    }
    // SAFETY: as the library asked, the buffer being large enough.
    unsafe { stdio::fread(to, size, count, f) }
}

pub unsafe extern "C" fn fwrite_chk(from: *const c_void, size: usize, count: usize, f: *mut c_void, room: usize) -> usize {
    if let Some(total) = size.checked_mul(count) {
        check_buffer_access("fwrite", "read from", total, room);
    }
    // SAFETY: as above.
    unsafe { stdio::fwrite(from, size, count, f) }
}

pub unsafe extern "C" fn umask_chk(mode: u32) -> u32 {
    if mode & 0o777 != mode {
        fatal(format_args!("umask: called with invalid mask {mode:o}"));
    }
    // SAFETY: takes a number.
    unsafe { host_umask(mode) }
}

pub unsafe extern "C" fn fd_set_chk(file: c_int, set: *mut u8, size: usize) {
    check_fd_set("FD_SET", file, size);
    // SAFETY: a set of at least 128 bytes, and a descriptor below 1024.
    unsafe { *set.add(file as usize / 8) |= 1 << (file % 8) };
}

pub unsafe extern "C" fn fd_clr_chk(file: c_int, set: *mut u8, size: usize) {
    check_fd_set("FD_CLR", file, size);
    // SAFETY: as above.
    unsafe { *set.add(file as usize / 8) &= !(1 << (file % 8)) };
}

pub unsafe extern "C" fn fd_isset_chk(file: c_int, set: *const u8, size: usize) -> c_int {
    check_fd_set("FD_ISSET", file, size);
    // SAFETY: as above.
    c_int::from(unsafe { *set.add(file as usize / 8) } & (1 << (file % 8)) != 0)
}
