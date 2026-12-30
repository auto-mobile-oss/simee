//! Wide characters of Android's C library on x86-64 Linux: `iswgraph` and `wcstombs`. Android's characters are UTF-8 in
//! every locale and glibc's `C` locale is ASCII, so what a character is, is asked of a `C.UTF-8` locale, and what its
//! bytes are is `wide.rs`'s, the rule the Mac's loader uses too.

use std::ffi::{c_char, c_int, c_void};
use std::sync::OnceLock;

use crate::wide;

unsafe extern "C" {
    fn newlocale(mask: c_int, name: *const c_char, base: *mut c_void) -> *mut c_void;
    fn iswgraph_l(c: u32, locale: *mut c_void) -> c_int;
    fn __errno_location() -> *mut c_int;
}

/// `LC_CTYPE_MASK`.
const CTYPE: c_int = 1;
const EILSEQ: c_int = 84;

/// glibc's `C.UTF-8`, or null where the host has none.
fn utf8() -> *mut c_void {
    static LOCALE: OnceLock<usize> = OnceLock::new();
    *LOCALE.get_or_init(|| {
        // SAFETY: names of locales, and no base to change.
        [c"C.UTF-8", c"C.utf8"]
            .iter()
            .map(|n| unsafe { newlocale(CTYPE, n.as_ptr(), std::ptr::null_mut()) } as usize)
            .find(|&l| l != 0)
            .unwrap_or(0)
    }) as *mut c_void
}

/// Whether a character has a glyph and isn't a space. Where the host has no `C.UTF-8`, what Rust knows of characters
/// stands in: a control or a space isn't one, and nothing past Unicode is.
fn graph(c: u32) -> bool {
    if c < 0x80 {
        return (0x21..0x7f).contains(&c);
    }
    let locale = utf8();
    if !locale.is_null() {
        // SAFETY: takes any number, and a locale that `newlocale` made and nobody frees.
        return unsafe { iswgraph_l(c, locale) } != 0;
    }
    char::from_u32(c).is_some_and(|c| !c.is_control() && !c.is_whitespace())
}

/// `iswgraph(c)`, and `iswgraph_l(c, locale)`: the locale of the call changes nothing, as on the Mac.
pub extern "C" fn iswgraph(c: u32, _locale: *mut c_void) -> c_int {
    c_int::from(graph(c))
}

/// `wcstombs(to, from, room)`: bionic's is `wcsrtombs` with a state of its own. It counts the bytes of the characters
/// that fit whole (a null `to` has all of them counted), leaves the end NUL out of the count, and answers `-1` with
/// `EILSEQ` for a character that has no bytes.
pub unsafe extern "C" fn wcstombs(to: *mut u8, from: *const u32, room: usize) -> usize {
    if !to.is_null() && room == 0 {
        return 0;
    }
    let mut n = 0usize;
    for i in 0.. {
        // SAFETY: a string that ends in a NUL, and this stops there.
        let c = unsafe { from.add(i).read() };
        let Some((bytes, size)) = wide::write(c) else {
            // SAFETY: this thread's errno.
            unsafe { *__errno_location() = EILSEQ };
            return usize::MAX;
        };
        if c == 0 {
            if !to.is_null() && n < room {
                // SAFETY: inside `room` bytes.
                unsafe { to.add(n).write(0) };
            }
            break;
        }
        if !to.is_null() {
            if room - n < size {
                break;
            }
            // SAFETY: `size` bytes that fit in what is left of `room`.
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), to.add(n), size) };
        }
        n += size;
    }
    n
}
