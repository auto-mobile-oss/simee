//! Signals: Android's `sigaction`, `signal`, signal sets and masks over glibc, whose structures differ.
//!
//! Android's `sigset_t` is one word of 8 bytes (signal 1 in the lowest bit) and glibc's is 128 bytes, so glibc's set
//! functions would write 120 bytes of the library's object after it: the set functions are written here, as bionic's
//! `signal.cpp` has them. Android's `struct sigaction` is `sa_flags, sa_handler, sa_mask, sa_restorer` (32 bytes) and
//! glibc's is `sa_handler, sa_mask, sa_flags, sa_restorer` (152): the two are converted around glibc's `sigaction`.
//!
//! A handler is not wrapped. On x86-64 the kernel builds the frame that Android's handlers read (`siginfo_t` and
//! `ucontext_t`: the registers at the same offsets, and the saved mask in the first of its words), glibc's own restorer
//! returns from it, and so a library's handler is called by the kernel's frame with Android's number, as on a phone.
//! What the Mac needs a handler of its own for (a different frame and numbers, `src/bionic/signals.rs`) isn't needed.
//!
//! ART's signal chain: the functions called here are the process's `sigaction`, `sigprocmask` and the rest by the name
//! the dynamic linker resolves for a library, so when the Android runtime has its `libsigchain` first (as `dalvikvm`
//! links it) a library's handler is chained after ART's own, a fault that is ART's goes to it first, exactly as on
//! a phone; with no such library, glibc's are called.
//!
//! What is not the same as bionic:
//! - signals 32 and 33 are glibc's own (thread cancellation and `setuid` for all threads), which its `sigaction`
//!   refuses: a library that sets one ends the run naming it, and one that only asks is answered the default action. Bionic reserves 32 to 41 for itself too, and its
//!   `sigprocmask` leaves them as `reserved_signals.h` says (done here, with 32 and 33 left to glibc, which drops them).
//! - the restorer a library gives is not used: glibc has its own, and `sigaction` reads one back that is glibc's.
//! - a flag the table of bionic's headers doesn't have ends the run naming it.

use std::ffi::{c_int, c_void};

#[repr(C)]
struct GlibcAction {
    handler: usize,
    mask: [u64; 16],
    flags: c_int,
    restorer: usize,
}

unsafe extern "C" {
    #[link_name = "sigaction"]
    fn glibc_sigaction(n: c_int, new: *const GlibcAction, old: *mut GlibcAction) -> c_int;
    #[link_name = "sigprocmask"]
    fn glibc_sigprocmask(how: c_int, set: *const [u64; 16], old: *mut [u64; 16]) -> c_int;
    #[link_name = "sigtimedwait"]
    fn glibc_sigtimedwait(set: *const [u64; 16], info: *mut c_void, timeout: *const c_void) -> c_int;
    fn __errno_location() -> *mut c_int;
}

/// Android's `struct sigaction`.
#[repr(C)]
pub struct Action {
    flags: c_int,
    /// 0 is the default, 1 ignores.
    handler: usize,
    mask: u64,
    restorer: usize,
}

const EINVAL: c_int = 22;
const EINTR: c_int = 4;
const SA_RESTART: c_int = 0x1000_0000;
/// `SA_NOCLDSTOP`, `SA_NOCLDWAIT`, `SA_SIGINFO`, `SA_UNSUPPORTED`, `SA_EXPOSE_TAGBITS`, `SA_RESTORER`, `SA_ONSTACK`,
/// `SA_RESTART`, `SA_NODEFER` and `SA_RESETHAND`: the flags of bionic's headers, which are the kernel's.
const FLAGS: c_int = 1 | 2 | 4 | 0x400 | 0x800 | 0x0400_0000 | 0x0800_0000 | SA_RESTART | 0x4000_0000 | c_int::MIN;
const SIG_ERR: usize = usize::MAX;

/// Bionic's first real-time signal, where its reserved ones begin (`__SIGRTMIN`).
const RESERVED: c_int = 32;
const BLOCK: c_int = 0;
const UNBLOCK: c_int = 1;
const SETMASK: c_int = 2;

fn errno() -> c_int {
    // SAFETY: this thread's `errno`.
    unsafe { *__errno_location() }
}

fn set_errno(error: c_int) {
    // SAFETY: this thread's `errno`.
    unsafe { *__errno_location() = error };
}

/// `sigaction(n, new, old)`; `new` and `old` may be the same object, or none.
pub unsafe extern "C" fn sigaction(n: c_int, new: *const Action, old: *mut Action) -> c_int {
    // Glibc keeps these two for itself and refuses them with `EINVAL`: that would be a wrong answer to a library that
    // sets one. A call that only asks is answered with the default action.
    if matches!(n, 32 | 33) {
        if !new.is_null() {
            super::unsupported("sigaction", "the signal", i64::from(n));
        }
        if !old.is_null() {
            // SAFETY: an action of Android's layout.
            unsafe { old.write(Action { flags: 0, handler: 0, mask: 0, restorer: 0 }) };
        }
        return 0;
    }
    let mut asked = GlibcAction { handler: 0, mask: [0; 16], flags: 0, restorer: 0 };
    // SAFETY: an action of Android's layout, or none.
    if let Some(new) = unsafe { new.as_ref() } {
        let left = new.flags & !FLAGS;
        if left != 0 {
            super::unsupported("sigaction", "the flags", i64::from(left));
        }
        asked = GlibcAction { handler: new.handler, mask: set(new.mask), flags: new.flags, restorer: 0 };
    }
    let mut had = GlibcAction { handler: 0, mask: [0; 16], flags: 0, restorer: 0 };
    // SAFETY: structures of glibc's layout, which the call fills or reads.
    let result = unsafe {
        glibc_sigaction(
            n,
            if new.is_null() { std::ptr::null() } else { &asked },
            if old.is_null() { std::ptr::null_mut() } else { &mut had },
        )
    };
    if result == 0 && !old.is_null() {
        // SAFETY: an action of Android's layout, 32 bytes.
        unsafe { old.write(Action { flags: had.flags, handler: had.handler, mask: had.mask[0], restorer: had.restorer }) };
    }
    result
}

/// `signal(n, handler)`: bionic's is `sigaction` with `SA_RESTART` and an empty mask; its answer is the old handler.
pub unsafe extern "C" fn signal(n: c_int, handler: usize) -> usize {
    let new = Action { flags: SA_RESTART, handler, mask: 0, restorer: 0 };
    let mut old = Action { flags: 0, handler: 0, mask: 0, restorer: 0 };
    // SAFETY: actions of Android's layout.
    if unsafe { sigaction(n, &new, &mut old) } == -1 { SIG_ERR } else { old.handler }
}

/// An Android set (one word) as glibc's: the other 120 bytes are zero.
fn set(word: u64) -> [u64; 16] {
    let mut all = [0; 16];
    all[0] = word;
    all
}

/// What bionic's `filter_reserved_signals` leaves of a set: its `__SIGRTMIN` is blocked whenever the set is, and 33 to
/// 41 never (one a set unblocks is added to it).
fn filtered(set: u64, how: c_int) -> u64 {
    let bit = |n: c_int| 1u64 << (n - 1);
    let others = (RESERVED + 1..=RESERVED + 9).fold(0, |all, n| all | bit(n));
    match how {
        UNBLOCK => (set & !bit(RESERVED)) | others,
        _ => (set | bit(RESERVED)) & !others,
    }
}

pub unsafe extern "C" fn sigprocmask(how: c_int, new: *const u64, old: *mut u64) -> c_int {
    // SAFETY: a set of one word, or none.
    let new = unsafe { new.as_ref() };
    // `how` is only checked when there is a set.
    if new.is_some() && !matches!(how, BLOCK | UNBLOCK | SETMASK) {
        set_errno(EINVAL);
        return -1;
    }
    let asked = new.map(|&word| set(filtered(word, how)));
    let mut had = [0u64; 16];
    // SAFETY: sets of glibc's size, which the call reads and fills.
    let result = unsafe {
        glibc_sigprocmask(
            how,
            asked.as_ref().map_or(std::ptr::null(), std::ptr::from_ref),
            if old.is_null() { std::ptr::null_mut() } else { &mut had },
        )
    };
    if result == 0 && !old.is_null() {
        // SAFETY: a set of one word.
        unsafe { old.write(had[0]) };
    }
    result
}

/// Answers the error number, and leaves `errno` as it was.
pub unsafe extern "C" fn pthread_sigmask(how: c_int, new: *const u64, old: *mut u64) -> c_int {
    let kept = errno();
    // SAFETY: as `sigprocmask`.
    let result = if unsafe { sigprocmask(how, new, old) } == -1 { errno() } else { 0 };
    set_errno(kept);
    result
}

/// The bit of signal `n` of a set of one word, as bionic's `SigAddSet` and the others find it.
fn bit(set: *const u64, n: c_int) -> Option<u64> {
    if set.is_null() || !(1..=64).contains(&n) {
        set_errno(EINVAL);
        return None;
    }
    Some(1 << (n - 1))
}

pub unsafe extern "C" fn sigemptyset(set: *mut u64) -> c_int {
    if set.is_null() {
        set_errno(EINVAL);
        return -1;
    }
    // SAFETY: a set of one word.
    unsafe { set.write(0) };
    0
}

pub unsafe extern "C" fn sigfillset(set: *mut u64) -> c_int {
    if set.is_null() {
        set_errno(EINVAL);
        return -1;
    }
    // SAFETY: a set of one word.
    unsafe { set.write(u64::MAX) };
    0
}

pub unsafe extern "C" fn sigaddset(set: *mut u64, n: c_int) -> c_int {
    let Some(bit) = bit(set, n) else { return -1 };
    // SAFETY: a set of one word.
    unsafe { *set |= bit };
    0
}

pub unsafe extern "C" fn sigdelset(set: *mut u64, n: c_int) -> c_int {
    let Some(bit) = bit(set, n) else { return -1 };
    // SAFETY: a set of one word.
    unsafe { *set &= !bit };
    0
}

pub unsafe extern "C" fn sigismember(set: *const u64, n: c_int) -> c_int {
    let Some(bit) = bit(set, n) else { return -1 };
    // SAFETY: a set of one word.
    c_int::from(unsafe { *set } & bit != 0)
}

/// Waits for a signal of the set, which the thread has blocked: answers 0 and the number, or the error number.
pub unsafe extern "C" fn sigwait(set: *const u64, to: *mut c_int) -> c_int {
    let kept = errno();
    // SAFETY: a set of one word.
    let asked = set_of(unsafe { *set });
    let result = loop {
        // SAFETY: a set of glibc's size; no information and no time out are asked for.
        let n = unsafe { glibc_sigtimedwait(&asked, std::ptr::null_mut(), std::ptr::null()) };
        if n != -1 {
            // SAFETY: an `int`.
            unsafe { to.write(n) };
            break 0;
        }
        if errno() != EINTR {
            break errno();
        }
    };
    set_errno(kept);
    result
}

fn set_of(word: u64) -> [u64; 16] {
    set(filtered(word, SETMASK))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reserved_signals_are_filtered_as_bionic_does() {
        let bit = |n: c_int| 1u64 << (n - 1);
        // 32 is always blocked when a set blocks; 33 to 41 are never; others are as they were.
        assert_eq!(filtered(0, BLOCK), bit(32));
        assert_eq!(filtered(u64::MAX, SETMASK), !(0x1ff << 32));
        assert_eq!(filtered(bit(10) | bit(35), BLOCK), bit(10) | bit(32));
        // Unblocking: 32 stays blocked (it is not in the set to unblock), and 33 to 41 are unblocked.
        assert_eq!(filtered(bit(32) | bit(10), UNBLOCK), bit(10) | (0x1ff << 32));
    }

    #[test]
    fn a_set_is_one_word_in_glibcs_128_bytes() {
        let all = set(5);
        assert_eq!((all[0], all[1..].iter().sum::<u64>()), (5, 0));
        assert_eq!(size_of::<GlibcAction>(), 152);
        assert_eq!(size_of::<Action>(), 32);
    }
}
