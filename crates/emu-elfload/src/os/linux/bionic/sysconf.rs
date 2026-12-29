//! `sysconf` with bionic's numbers (`bits/sysconf.h`) and bionic's answers (`sysconf.cpp`, Android 16).
//!
//! glibc numbers its names otherwise (`_SC_PAGESIZE` is 30 there and 39 on Android), so a library's number is never
//! passed on. What bionic computes from the machine (the page size, the processors, the memory, the clock tick, the
//! caches) is asked of glibc under glibc's number for the same question, or of `getrlimit` as bionic does; what it
//! answers with a constant is the constant of its headers (`posix_limits.h`, `limits.h`), because glibc's values differ
//! (`_SC_ATEXIT_MAX`, `_SC_HOST_NAME_MAX`, `_SC_THREAD_KEYS_MAX`, ...). A number bionic has no case for answers -1 with
//! `EINVAL`, as it does.

use std::ffi::{c_int, c_long};

unsafe extern "C" {
    #[link_name = "sysconf"]
    fn glibc_sysconf(name: c_int) -> c_long;
    fn getrlimit(resource: c_int, to: *mut [u64; 2]) -> c_int;
    fn __errno_location() -> *mut c_int;
}

/// `_POSIX_VERSION`: what a feature that Android 16 has answers.
const V: i64 = 200_809;
/// A feature bionic doesn't have.
const NO: i64 = -1;

/// What a number of bionic's asks.
#[derive(Debug, PartialEq, Eq)]
enum Answer {
    /// A constant of bionic's headers.
    Constant(i64),
    /// The host's, under glibc's number.
    Host(c_int),
    /// `getrlimit`'s soft limit for a resource.
    Limit(c_int),
    /// The argument space: a quarter of the stack limit, at most 6 MB and at least `ARG_MAX`.
    Arguments,
}

/// glibc's numbers for the names bionic asks the machine for (`bits/confname.h` of glibc 2.35, measured).
const PAGE_SIZE: c_int = 30;
const CLOCK_TICK: c_int = 2;
const PROCESSORS_CONFIGURED: c_int = 83;
const PROCESSORS_ONLINE: c_int = 84;
const PHYSICAL_PAGES: c_int = 85;
const AVAILABLE_PAGES: c_int = 86;
/// glibc's `_SC_LEVEL1_ICACHE_SIZE`: its 15 cache names follow in bionic's order.
const CACHE: c_int = 185;
const RLIMIT_STACK: c_int = 3;
const RLIMIT_NPROC: c_int = 6;
const RLIMIT_NOFILE: c_int = 7;

fn answer(name: c_int) -> Option<Answer> {
    use Answer::{Arguments, Constant as K, Host, Limit};
    Some(match name {
        0x00 => Arguments,
        0x05 => Limit(RLIMIT_NPROC),
        0x06 => Host(CLOCK_TICK),
        0x0b => Limit(RLIMIT_NOFILE),
        0x27 | 0x28 => Host(PAGE_SIZE),
        0x60 => Host(PROCESSORS_CONFIGURED),
        0x61 => Host(PROCESSORS_ONLINE),
        0x62 => Host(PHYSICAL_PAGES),
        0x63 => Host(AVAILABLE_PAGES),
        0x8f..=0x9d => Host(CACHE + (name - 0x8f)),
        _ => K(constant(name)?),
    })
}

/// The constants, by bionic's number.
fn constant(name: c_int) -> Option<i64> {
    Some(match name {
        0x01 | 0x03 => 99,
        0x02 => 2048,
        0x04 => 1000,
        0x07 => 2,
        0x08 => 32,
        0x09 => 2048,
        0x0a => 65536,
        0x0c => 128,
        0x0d | 0x10 | 0x16 | 0x17 | 0x19 => V,
        // `_POSIX2_C_DEV`, `_POSIX2_FORT_DEV`, `_POSIX2_FORT_RUN`, `_POSIX2_LOCALEDEF`, `_POSIX2_SW_DEV`, `_POSIX2_UPE`.
        0x0e | 0x11..=0x15 => NO,
        0x18 => 1,
        0x1a => 255,
        // `FOPEN_MAX`, and `_POSIX_TZNAME_MAX`.
        0x1b => 20,
        0x1c => 6,
        // `_XOPEN_CRYPT` is missing; the others are `_XOPEN_ENH_I18N`, `_XOPEN_SHM`, `_XOPEN_VERSION`.
        0x1d => NO,
        0x1e | 0x1f => 1,
        0x20 => 700,
        0x22 | 0x23 => 1,
        0x24 => NO,
        0x25 => i64::MAX,
        0x26 => 1024,
        0x29 => 1,
        0x2e => 2,
        0x2f => 1,
        0x30 => 0,
        0x31 | 0x33 | 0x37 | 0x38 => 32,
        0x32 => 8,
        0x34 => 32,
        0x35 => 256,
        0x36 => 0x3fff_ffff,
        // Asynchronous I/O, message passing, prioritized I/O and shared memory objects are missing.
        0x39 | 0x3f | 0x40 | 0x44 => NO,
        0x3a..=0x3e | 0x41..=0x43 | 0x45 | 0x46 => V,
        0x47 | 0x48 => 1024,
        0x49 => 256,
        0x4a => 4,
        0x4b => 128,
        0x4c => 16384,
        // No specific limit on threads.
        0x4d => NO,
        0x4e => 32,
        0x4f..=0x52 | 0x55 => V,
        // Priority inheritance and protection are missing.
        0x53 | 0x54 => NO,
        0x64 | 0x6b..=0x6e | 0x70..=0x72 | 0x75 | 0x76 | 0x7a | 0x7b | 0x7f => V,
        // `_SC_2_PBS` and its five kin.
        0x65..=0x6a => NO,
        0x6f => 255,
        0x73 | 0x74 => 1,
        // Sporadic server, `_SC_SS_REPL_MAX`.
        0x77 | 0x78 => NO,
        0x79 => 8,
        // Robust priority inheritance and protection, the sporadic server of threads.
        0x7c..=0x7e => NO,
        // `_SC_TRACE` and its kin, typed memory objects.
        0x80..=0x88 => NO,
        0x89 | 0x8a | 0x8d | 0x8e => NO,
        0x8b | 0x8c => 1,
        0x9e => 65,
        _ => return None,
    })
}

/// The soft limit as the unsigned `rlim_t` it is: no limit is the largest number.
fn limit_unsigned(resource: c_int) -> u64 {
    let mut rl = [0u64; 2];
    // SAFETY: room for an `rlimit`.
    unsafe { getrlimit(resource, &mut rl) };
    rl[0]
}

/// A `long`, as bionic's `sysconf` returns it (no limit is -1).
fn limit(resource: c_int) -> i64 {
    limit_unsigned(resource) as i64
}

/// `_SC_ARG_MAX`: a quarter of the stack limit, at most 3/4 of `_STK_LIM` (6 MB) and at least `ARG_MAX`, done on the
/// unsigned limit as bionic does.
fn arguments(stack: u64) -> i64 {
    (stack / 4).clamp(131_072, 3 * 8 * 1024 * 1024 / 4) as i64
}

pub extern "C" fn sysconf(name: c_int) -> c_long {
    match answer(name) {
        Some(Answer::Constant(k)) => k,
        Some(Answer::Host(n)) => {
            // SAFETY: a number glibc knows.
            unsafe { glibc_sysconf(n) }
        }
        Some(Answer::Limit(resource)) => limit(resource),
        Some(Answer::Arguments) => arguments(limit_unsigned(RLIMIT_STACK)),
        None => {
            // SAFETY: this thread's `errno`.
            unsafe { *__errno_location() = 22 };
            -1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_argument_space_of_an_unlimited_stack_is_the_most() {
        assert_eq!(arguments(u64::MAX), 6 << 20);
        assert_eq!(arguments(8 << 20), 2 << 20);
        assert_eq!(arguments(0), 131_072);
    }

    #[test]
    fn every_name_of_bionics_header_has_an_answer_or_is_one_it_refuses() {
        // `bits/sysconf.h` numbers 0 to 0x55, 0x60 to 0x9e; bionic's `sysconf` has no case for these.
        let refused = [0x0f, 0x21, 0x2a, 0x2b, 0x2c, 0x2d];
        for n in (0..=0x55).chain(0x60..=0x9e) {
            assert_eq!(answer(n).is_none(), refused.contains(&n), "{n:#x}");
        }
        assert!(answer(0x56).is_none() && answer(0x5f).is_none() && answer(0x9f).is_none() && answer(-1).is_none());
    }
}
