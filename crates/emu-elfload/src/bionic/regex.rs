//! `regcomp`, `regexec`, `regerror` and `regfree`: the Mac's regular expressions are the BSD ones that bionic's come from,
//! with the same `regex_t` (32 bytes) and `regmatch_t` (16), flags, error numbers and texts. What differs is what the Mac
//! adds: its enhanced syntax (a flag bionic has no number for) and its own flags for `regexec`, so a flag that bionic
//! doesn't have is dropped before the call, and an object or a pattern that isn't there is `REG_INVARG`, not a crash.

use std::ffi::{c_char, c_int, c_void};

use crate::sys;

const REG_EXTENDED: c_int = 1;
const REG_NOSPEC: c_int = 0x10;
/// `REG_EXTENDED`, `REG_ICASE`, `REG_NOSUB`, `REG_NEWLINE`, `REG_NOSPEC` and `REG_PEND`.
const COMPILE: c_int = 0x3f;
/// `REG_NOTBOL`, `REG_NOTEOL` and `REG_STARTEND`.
const EXECUTE: c_int = 7;
const REG_INVARG: c_int = 16;

pub unsafe extern "C" fn regcomp(preg: *mut c_void, pattern: *const c_char, flags: c_int) -> c_int {
    if preg.is_null() || pattern.is_null() || flags & REG_NOSPEC != 0 && flags & REG_EXTENDED != 0 {
        return REG_INVARG;
    }
    // SAFETY: the library's `regex_t` and a pattern that ends.
    unsafe { sys::regcomp(preg, pattern, flags & COMPILE) }
}

pub unsafe extern "C" fn regexec(preg: *const c_void, text: *const c_char, nmatch: usize, pmatch: *mut c_void, flags: c_int) -> c_int {
    if preg.is_null() || text.is_null() || flags & 4 != 0 && pmatch.is_null() {
        return REG_INVARG;
    }
    // SAFETY: the library's compiled `regex_t`, a text that ends, and `nmatch` matches of bionic's size, which are the Mac's.
    unsafe { sys::regexec(preg, text, if pmatch.is_null() { 0 } else { nmatch }, pmatch, flags & EXECUTE) }
}

pub unsafe extern "C" fn regerror(code: c_int, preg: *const c_void, to: *mut c_char, size: usize) -> usize {
    // SAFETY: the library's `regex_t` or none, and `size` bytes of its own.
    unsafe { sys::regerror(code, preg, to, size) }
}

pub unsafe extern "C" fn regfree(preg: *mut c_void) {
    if !preg.is_null() {
        // SAFETY: the library's `regex_t`.
        unsafe { sys::regfree(preg) };
    }
}
