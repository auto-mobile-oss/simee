//! POSIX semaphores, as bionic's `semaphore.cpp` (Android 16) has them, over the kernel's futex.
//!
//! Bionic's `sem_t` is 16 bytes, glibc's is 32 and its layout is glibc's own, so a library's object is never given to
//! glibc: the count is kept in the object's first word, in bionic's encoding (the value in the upper 31 bits, the
//! process-shared flag in the lowest, -1 for "waiters may sleep"), by the same steps. The three words after it are not
//! touched. Sleeping and waking are the `futex` system call, which is what bionic does and which glibc's semaphores do
//! too; nothing waits on a host object, so a process that shares the word (`pshared`) shares the semaphore.
//!
//! Not written here, as the table doesn't have them: `sem_clockwait`, `sem_timedwait_monotonic_np`, and `sem_open`,
//! `sem_close` and `sem_unlink`, which fail with `ENOSYS` on Android.

use std::ffi::{c_int, c_long};
use std::sync::atomic::{AtomicU32, Ordering};

unsafe extern "C" {
    fn syscall(number: c_long, ...) -> c_long;
    fn __errno_location() -> *mut c_int;
}

/// Android's `struct timespec` on x86-64.
#[repr(C)]
pub struct TimeSpec {
    seconds: i64,
    nanoseconds: i64,
}

const SYS_FUTEX: c_long = 202;
const FUTEX_WAKE: c_int = 1;
const FUTEX_WAIT_BITSET: c_int = 9;
const FUTEX_PRIVATE: c_int = 128;
const FUTEX_CLOCK_REALTIME: c_int = 256;
const FUTEX_BITSET_MATCH_ANY: u32 = u32::MAX;

const EAGAIN: c_int = 11;
const EINVAL: c_int = 22;
const EINTR: c_int = 4;
const EOVERFLOW: c_int = 75;
const ETIMEDOUT: c_int = 110;

/// `SEM_VALUE_MAX`.
const VALUE_MAX: i32 = 0x3fff_ffff;
const SHARED: u32 = 1;
const SHIFT: u32 = 1;
/// The value -1 as a count: what a thread that is going to sleep leaves.
const MINUS_ONE: u32 = !0 << SHIFT;
const ONE: u32 = 1 << SHIFT;

/// The count's value, signed.
fn value(count: u32) -> i32 {
    (count as i32) >> SHIFT
}

/// What a decrement leaves: the value less one, and the flag as it was.
fn decremented(count: u32) -> u32 {
    (count.wrapping_sub(ONE) & !SHARED) | count & SHARED
}

/// What an increment leaves: from a negative value to 1, else one more.
fn incremented(count: u32) -> u32 {
    let shared = count & SHARED;
    if value(count) < 0 { ONE | shared } else { (count.wrapping_add(ONE) & !SHARED) | shared }
}

fn set_errno(error: c_int) {
    // SAFETY: this thread's `errno`.
    unsafe { *__errno_location() = error };
}

/// Decrements unless the value is negative (or, for `try`, not above 0); the value it had.
fn decrement(count: &AtomicU32, must_be_positive: bool) -> i32 {
    let mut old = count.load(Ordering::Relaxed);
    loop {
        let v = value(old);
        if v < 0 || (must_be_positive && v == 0) {
            return v;
        }
        match count.compare_exchange_weak(old, decremented(old), Ordering::SeqCst, Ordering::Relaxed) {
            Ok(_) => return v,
            Err(now) => old = now,
        }
    }
}

/// Increments, never above `SEM_VALUE_MAX`; the value it had.
fn increment(count: &AtomicU32) -> i32 {
    let mut old = count.load(Ordering::Relaxed);
    loop {
        if value(old) == VALUE_MAX {
            return VALUE_MAX;
        }
        match count.compare_exchange_weak(old, incremented(old), Ordering::SeqCst, Ordering::Relaxed) {
            Ok(_) => return value(old),
            Err(now) => old = now,
        }
    }
}

/// Sleeps while the count is `expected`, until woken or the absolute time; `0` or the error number.
fn sleep(count: &AtomicU32, shared: u32, expected: u32, until: Option<(&TimeSpec, bool)>) -> c_int {
    let mut operation = FUTEX_WAIT_BITSET | if shared == 0 { FUTEX_PRIVATE } else { 0 };
    let mut time = std::ptr::null();
    if let Some((at, realtime)) = until {
        time = std::ptr::from_ref(at);
        if realtime {
            operation |= FUTEX_CLOCK_REALTIME;
        }
    }
    let saved = errno();
    // SAFETY: the futex call on a word that lives as long as the call does, with a time that is an `i64` pair.
    let result = unsafe { syscall(SYS_FUTEX, count.as_ptr(), operation, expected, time, 0usize, FUTEX_BITSET_MATCH_ANY) };
    if result == -1 {
        let error = errno();
        set_errno(saved);
        return error;
    }
    0
}

fn errno() -> c_int {
    // SAFETY: this thread's `errno`.
    unsafe { *__errno_location() }
}

fn wake_all(count: &AtomicU32, shared: u32) {
    let operation = FUTEX_WAKE | if shared == 0 { FUTEX_PRIVATE } else { 0 };
    let saved = errno();
    // SAFETY: the futex call on a word that lives as long as the call does.
    unsafe { syscall(SYS_FUTEX, count.as_ptr(), operation, c_int::MAX, 0usize, 0usize, 0u32) };
    set_errno(saved);
}

/// The count of the library's `sem_t`.
///
/// # Safety
/// `s` is a `sem_t` of Android's layout: 16 bytes, 4-aligned, that lives as long as the call.
unsafe fn count<'a>(s: *mut u32) -> &'a AtomicU32 {
    // SAFETY: as said.
    unsafe { AtomicU32::from_ptr(s) }
}

pub unsafe extern "C" fn sem_init(s: *mut u32, pshared: c_int, initial: u32) -> c_int {
    if initial > VALUE_MAX as u32 {
        set_errno(EINVAL);
        return -1;
    }
    let shared = if pshared != 0 { SHARED } else { 0 };
    // SAFETY: a `sem_t`.
    unsafe { count(s) }.store((initial << SHIFT) | shared, Ordering::Relaxed);
    0
}

pub unsafe extern "C" fn sem_destroy(_s: *mut u32) -> c_int {
    0
}

pub unsafe extern "C" fn sem_getvalue(s: *mut u32, to: *mut c_int) -> c_int {
    // SAFETY: a `sem_t` and an `int`.
    unsafe { to.write(value(count(s).load(Ordering::SeqCst)).max(0)) };
    0
}

pub unsafe extern "C" fn sem_post(s: *mut u32) -> c_int {
    // SAFETY: a `sem_t`.
    let count = unsafe { count(s) };
    let shared = count.load(Ordering::Relaxed) & SHARED;
    let old = increment(count);
    if old < 0 {
        wake_all(count, shared);
    } else if old == VALUE_MAX {
        set_errno(EOVERFLOW);
        return -1;
    }
    0
}

pub unsafe extern "C" fn sem_trywait(s: *mut u32) -> c_int {
    // SAFETY: a `sem_t`.
    if decrement(unsafe { count(s) }, true) > 0 {
        return 0;
    }
    set_errno(EAGAIN);
    -1
}

pub unsafe extern "C" fn sem_wait(s: *mut u32) -> c_int {
    // SAFETY: a `sem_t`.
    let count = unsafe { count(s) };
    let shared = count.load(Ordering::Relaxed) & SHARED;
    loop {
        if decrement(count, false) > 0 {
            return 0;
        }
        // An app of Android 7 or later (the targets this runs) is told of a signal that interrupts the wait.
        if sleep(count, shared, shared | MINUS_ONE, None) == EINTR {
            set_errno(EINTR);
            return -1;
        }
    }
}

pub unsafe extern "C" fn sem_timedwait(s: *mut u32, until: *const TimeSpec) -> c_int {
    // SAFETY: a `sem_t`.
    let count = unsafe { count(s) };
    // POSIX: a count is taken before the time is looked at.
    if decrement(count, true) > 0 {
        return 0;
    }
    // Bionic reads the time without asking whether there is one, and so ends the app; an error is a kinder answer to a
    // bug no app of a phone has.
    // SAFETY: a `timespec`, or null.
    let Some(until) = (unsafe { until.as_ref() }) else {
        set_errno(EINVAL);
        return -1;
    };
    if !(0..1_000_000_000).contains(&until.nanoseconds) {
        set_errno(EINVAL);
        return -1;
    }
    if until.seconds < 0 {
        set_errno(ETIMEDOUT);
        return -1;
    }
    let shared = count.load(Ordering::Relaxed) & SHARED;
    loop {
        if decrement(count, false) > 0 {
            return 0;
        }
        match sleep(count, shared, shared | MINUS_ONE, Some((until, true))) {
            error @ (ETIMEDOUT | EINTR) => {
                set_errno(error);
                return -1;
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_are_bionics_encoding() {
        assert_eq!(value(3 << 1 | 1), 3);
        assert_eq!(value(MINUS_ONE), -1);
        assert_eq!(value(MINUS_ONE | SHARED), -1);
        assert_eq!(decremented(2 << 1 | 1), 1 << 1 | 1);
        // From 0 it goes to -1, and the flag stays.
        assert_eq!(decremented(0), MINUS_ONE);
        assert_eq!(decremented(SHARED), MINUS_ONE | SHARED);
        assert_eq!(incremented(MINUS_ONE), ONE);
        assert_eq!(incremented(MINUS_ONE | SHARED), ONE | SHARED);
        assert_eq!(incremented(1 << 1 | 1), 2 << 1 | 1);
    }
}
