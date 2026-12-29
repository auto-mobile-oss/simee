//! `liblog`: an app's log lines go to the process's error output, as the Mac's do (`said`): the host's own log is not for
//! an app's lines. A line is `<letter> <tag>: <text>`, the letter Android's priority (V, D, I, W, E or F).

use std::borrow::Cow;
use std::ffi::{CStr, c_char, c_int};

use super::printf::render;
use crate::arch::variadic;
use crate::arch::x86_64::calls::{Arguments, Registers};
use crate::sys;

fn log(priority: c_int, tag: &str, text: &str) {
    let letter = usize::try_from(priority).ok().and_then(|p| b"  VDIWEF".get(p)).copied().map_or('?', char::from);
    crate::said::line(format_args!("{letter} {tag}: {text}"));
}

/// # Safety
/// Null, or a string that ends.
unsafe fn text<'a>(s: *const c_char) -> Cow<'a, str> {
    // SAFETY: the caller's word.
    if s.is_null() { "".into() } else { unsafe { CStr::from_ptr(s) }.to_string_lossy() }
}

/// A line made of `format` and the arguments after it. A format that can't be made leaves no line.
unsafe fn made(priority: c_int, tag: *const c_char, format: *const c_char, list: &mut Arguments) -> c_int {
    // SAFETY: a format that ends and the arguments it asks for, which the caller's word is there.
    unsafe {
        if let Some(line) = render(CStr::from_ptr(format).to_bytes(), list) {
            log(priority, &text(tag), &String::from_utf8_lossy(&line));
        }
    }
    1
}

/// `__android_log_write(priority, tag, text)`.
pub unsafe extern "C" fn write(priority: c_int, tag: *const c_char, line: *const c_char) -> c_int {
    // SAFETY: strings that end, or null.
    unsafe { log(priority, &text(tag), &text(line)) };
    1
}

/// `__android_log_buf_write(buffer, priority, tag, text)`: there is one log here.
pub unsafe extern "C" fn buf_write(_buffer: c_int, priority: c_int, tag: *const c_char, line: *const c_char) -> c_int {
    // SAFETY: as `write`'s.
    unsafe { write(priority, tag, line) }
}

/// `__android_log_vprint(priority, tag, format, args)`.
pub unsafe extern "C" fn vprint(priority: c_int, tag: *const c_char, format: *const c_char, list: &mut Arguments) -> c_int {
    // SAFETY: as `made`'s.
    unsafe { made(priority, tag, format, list) }
}

variadic! {
    print, print_with;
    assert, assert_with;
}

unsafe extern "C" fn print_with(r: &mut Registers, stack: *const u8) {
    let [priority, tag, format] = r.first();
    // SAFETY: the arguments of the call that got here.
    let answer = unsafe { made(priority as c_int, tag as *const c_char, format as *const c_char, &mut r.after(stack, 3)) };
    r.answer(i64::from(answer));
}

/// `__android_log_assert(condition, tag, format, ...)`: what failed (or null), a tag, and why with its arguments (or null).
/// It does not return.
unsafe extern "C" fn assert_with(r: &mut Registers, stack: *const u8) {
    let [what, tag, format] = r.first();
    let (what, tag, format) = (what as *const c_char, tag as *const c_char, format as *const c_char);
    // SAFETY: as the function says: strings that end, or null.
    unsafe {
        if format.is_null() {
            // liblog's: the condition when there is one, else a fixed text.
            let why = if what.is_null() { "Unspecified assertion failed".to_owned() } else { format!("Assertion failed: {}", text(what)) };
            log(7, &text(tag), &why);
        } else {
            made(7, tag, format, &mut r.after(stack, 3));
        }
    }
    say!("a library ended the process: an assertion failed, as its log says");
    sys::end()
}
