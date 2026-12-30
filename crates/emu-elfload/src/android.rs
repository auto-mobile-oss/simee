//! The end of a process that calls what the host doesn't have.

use std::ffi::{CStr, c_char};

use crate::{sys, thunk};

/// Code that ends the process and names what `library` called.
pub fn stop(library: &CStr, kind: &'static CStr, name: &CStr) -> Vec<thunk::Unit> {
    thunk::call([library, kind, name].map(|s| s.as_ptr() as u64), missing as *const () as u64)
}

/// What a library reaches in place of what the host doesn't have. The three strings outlive the code that has their
/// addresses: that is what `stop`'s callers keep.
pub unsafe extern "C" fn missing(library: *const c_char, kind: *const c_char, name: *const c_char) -> ! {
    // SAFETY: `stop` was given all three as strings that live as long as the code it made.
    let [library, kind, name] = [library, kind, name].map(|s| unsafe { CStr::from_ptr(s) }.to_string_lossy());
    say!("{library} called {kind} {name}, which the host doesn't have");
    sys::end()
}
