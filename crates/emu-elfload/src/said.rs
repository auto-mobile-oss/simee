//! What the loader says, on ART's own standard error: an app may point its own at a pipe it reads into the log, and a
//! phone's app does, whose standard error goes nowhere.

use std::ffi::c_int;
use std::fmt::Arguments;
use std::sync::atomic::{AtomicI32, Ordering};

use crate::sys;

/// Standard error as the process began with it, or 2 until [`keep`].
static KEPT: AtomicI32 = AtomicI32::new(2);

/// Holds on to standard error, before any code of the app's runs.
#[cfg_attr(
    not(all(target_os = "macos", target_arch = "aarch64")),
    allow(dead_code, reason = "`loads` calls it, and is not built here yet")
)]
pub fn keep() {
    const F_DUPFD_CLOEXEC: c_int = sys::F_DUPFD_CLOEXEC;
    // Above the numbers an app's own files get, some of which it may close unseen.
    // SAFETY: another number for an open file.
    let kept = unsafe { sys::fcntl(2, F_DUPFD_CLOEXEC, 200 as c_int) };
    if kept >= 0 {
        KEPT.store(kept, Ordering::Relaxed);
    }
}

/// One line, whole. It takes memory: a signal's handler calls [`bytes`].
pub fn line(text: Arguments<'_>) {
    bytes(format!("{text}\n").as_bytes());
}

/// Writes `b`, to the standard error of now when the app has closed the kept one.
pub fn bytes(b: &[u8]) {
    // SAFETY: the bytes given.
    unsafe {
        if sys::write(KEPT.load(Ordering::Relaxed), b.as_ptr().cast(), b.len()) < 0 {
            sys::write(2, b.as_ptr().cast(), b.len());
        }
    }
}
