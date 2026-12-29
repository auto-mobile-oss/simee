//! `printf` and its kin (the wide `swprintf` and `vswprintf` too), and `strtold`: glibc's own do everything but what
//! Android's `long double` is. That is IEEE
//! binary128 where glibc's is the x87's 80 bits, so a `%Lf` can't go to glibc; `quad` writes it and reads it. The format
//! is looked through for those conversions alone, and every part of it before one goes to glibc with the same arguments.
//! A `va_list` of the System V convention is the same structure on both sides, so it is handed over as it is. Android's
//! `wchar_t` is 32 bits as glibc's is, so the wide formats go to glibc's `vfwprintf`, written into an `open_wmemstream`, the same way.
//!
//! What is read: bionic's `stdio.cpp` (`vsnprintf`, `swprintf`), `upstream-openbsd/lib/libc/stdio/vswprintf.c` and
//! `vfwprintf.cpp` (Android 16): `vswprintf` writes the whole text and cuts it to the room, which is `EOVERFLOW` and -1
//! when it did not fit, and `EINVAL` and -1 for no room at all.

use std::arch::x86_64::__m128i;
use std::ffi::{CStr, CString, c_char, c_int, c_void};

use crate::arch::variadic;
use crate::arch::x86_64::calls::{Arguments, Registers};
use crate::quad::{self, Spec};
use crate::sys;

unsafe extern "C" {
    #[link_name = "vsnprintf"]
    fn glibc_vsnprintf(to: *mut c_char, size: usize, format: *const c_char, list: *mut Arguments) -> c_int;
    #[link_name = "vfwprintf"]
    fn glibc_vfwprintf(file: *mut c_void, format: *const u32, list: *mut Arguments) -> c_int;
    fn open_wmemstream(text: *mut *mut u32, length: *mut usize) -> *mut c_void;
    fn fclose(file: *mut c_void) -> c_int;
    fn free(p: *mut c_void);
    fn fwrite(from: *const c_void, size: usize, n: usize, file: *mut c_void) -> usize;
    fn malloc(size: usize) -> *mut c_void;
    fn newlocale(mask: c_int, name: *const c_char, base: *mut c_void) -> *mut c_void;
    fn uselocale(locale: *mut c_void) -> *mut c_void;
    static stdout: *mut c_void;
}

/// Android's C locale is UTF-8 and glibc's is ASCII, which a `%ls` or a `%lc` would notice: a UTF-8 locale for the
/// thread while glibc writes, if the host has one. Making it may set `errno`, which a `%m` would then show: `saved` is what
/// the library had, put back before `f` runs.
fn with_utf8_in<T>(made: &std::sync::OnceLock<usize>, name: &CStr, saved: c_int, f: impl FnOnce() -> T) -> T {
    // LC_ALL_MASK is 0x1fbf.
    // SAFETY: a mask, a name of a locale, and none to start from.
    let utf8 = *made.get_or_init(|| unsafe { newlocale(0x1fbf, name.as_ptr(), std::ptr::null_mut()) } as usize);
    // SAFETY: this thread's errno.
    unsafe { *errno() = saved };
    if utf8 == 0 {
        return f();
    }
    // SAFETY: a locale that was made, for this thread alone, put back after.
    let before = unsafe { uselocale(utf8 as *mut c_void) };
    let done = f();
    // SAFETY: what the thread had.
    unsafe { uselocale(before) };
    done
}

fn with_utf8<T>(saved: c_int, f: impl FnOnce() -> T) -> T {
    static UTF8: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    with_utf8_in(&UTF8, c"C.UTF-8", saved, f)
}

/// A character of a format and of what is made of it: a byte, or a wide character.
pub trait Unit: Copy {
    fn from_ascii(c: u8) -> Self;
    /// This one if it is ASCII, else 0xff.
    fn ascii(self) -> u8;
    /// What glibc makes of `format` with the next arguments of `list`, which it takes: `None` when it fails. `saved` is
    /// the `errno` the library had.
    unsafe fn by_glibc(format: &[Self], list: &mut Arguments, saved: c_int) -> Option<Vec<Self>>;
}

impl Unit for u8 {
    fn from_ascii(c: u8) -> u8 {
        c
    }
    fn ascii(self) -> u8 {
        if self.is_ascii() { self } else { 0xff }
    }
    unsafe fn by_glibc(format: &[u8], list: &mut Arguments, saved: c_int) -> Option<Vec<u8>> {
        let format = CString::new(format).ok()?;
        let mut probe = *list;
        with_utf8(saved, || {
            // SAFETY: a format that ends and the arguments it asks for, which the caller's word is there.
            let n = unsafe { glibc_vsnprintf(std::ptr::null_mut(), 0, format.as_ptr(), &mut probe) };
            let n = usize::try_from(n).ok()?;
            let mut made = vec![0u8; n + 1];
            // The first call may have changed it, and a `%m` is what it was.
            // SAFETY: this thread's errno, and as above with room for what the first call counted.
            unsafe {
                *errno() = saved;
                glibc_vsnprintf(made.as_mut_ptr().cast(), n + 1, format.as_ptr(), list);
            }
            made.truncate(n);
            Some(made)
        })
    }
}

impl Unit for u32 {
    fn from_ascii(c: u8) -> u32 {
        u32::from(c)
    }
    fn ascii(self) -> u8 {
        u8::try_from(self).unwrap_or(0xff).ascii()
    }
    unsafe fn by_glibc(format: &[u32], list: &mut Arguments, saved: c_int) -> Option<Vec<u32>> {
        let format: Vec<u32> = format.iter().copied().chain([0]).collect();
        with_utf8(saved, || {
            // A stream that grows as it is written to: no size is guessed, and a -1 is glibc's own failure.
            let (mut text, mut length): (*mut u32, usize) = (std::ptr::null_mut(), 0);
            // SAFETY: a place for the stream's text and its length, which glibc fills when the stream is closed.
            let file = unsafe { open_wmemstream(&mut text, &mut length) };
            if file.is_null() {
                return None;
            }
            // SAFETY: this thread's errno, the stream just made, a format that ends, and the arguments it asks for.
            let n = unsafe {
                *errno() = saved;
                glibc_vfwprintf(file, format.as_ptr(), list)
            };
            // SAFETY: closing the stream makes `text` and `length` final; the text is glibc's `malloc`, which is freed.
            unsafe {
                fclose(file);
                let made = (n >= 0 && !text.is_null()).then(|| std::slice::from_raw_parts(text, length).to_vec());
                free(text.cast());
                made
            }
        })
    }
}

/// The flags of a conversion.
fn flags<T: Unit>(f: &[T], i: &mut usize, s: &mut Spec) {
    while let Some(c) = f.get(*i).map(|c| c.ascii()) {
        match c {
            b'-' => s.left = true,
            b'+' => s.plus = true,
            b' ' => s.space = true,
            b'#' => s.alternate = true,
            b'0' => s.zero = true,
            _ => break,
        }
        *i += 1;
    }
}

/// A conversion's width or precision: a number, or `*`, which may say its argument's place (`*2$`).
fn number<T: Unit>(f: &[T], i: &mut usize, star: &mut bool, numbered: &mut bool) -> usize {
    let at = |i: usize| f.get(i).map_or(0, |c| c.ascii());
    if at(*i) == b'*' {
        *i += 1;
        *star = true;
        let digits = (*i..f.len()).take_while(|&j| at(j).is_ascii_digit()).count();
        if digits > 0 && at(*i + digits) == b'$' {
            *i += digits + 1;
            *numbered = true;
        }
        return 0;
    }
    let mut n = 0usize;
    while at(*i).is_ascii_digit() {
        n = n.saturating_mul(10).saturating_add(usize::from(at(*i) - b'0'));
        *i += 1;
    }
    n.min(0x7fff_ffff)
}

/// What the format and its arguments make, or `None` when glibc fails.
///
/// # Safety
/// The arguments are those the format asks for.
pub unsafe fn render<T: Unit>(f: &[T], list: &mut Arguments) -> Option<Vec<T>> {
    let at = |i: usize| f.get(i).map_or(0, |c| c.ascii());
    // SAFETY: this thread's errno, which is what a `%m` shows.
    let saved = unsafe { *errno() };
    let (mut out, mut start, mut i) = (Vec::new(), 0, 0);
    // A numbered argument (`%1$d`) and a `long double` of this loader's can't be in one format: glibc would read the
    // 80-bit value from where the 128-bit one is.
    let (mut numbered, mut quads) = (false, false);
    while i < f.len() {
        if at(i) != b'%' {
            i += 1;
            continue;
        }
        let begin = i;
        i += 1;
        if at(i) == b'%' {
            i += 1;
            continue;
        }
        let mut s = Spec::default();
        flags(f, &mut i, &mut s);
        let (mut width_star, mut precision_star) = (false, false);
        s.width = number(f, &mut i, &mut width_star, &mut numbered);
        // `%n$`: the number is the argument's, and what follows is the conversion.
        if at(i) == b'$' {
            numbered = true;
            i += 1;
            s = Spec::default();
            flags(f, &mut i, &mut s);
            s.width = number(f, &mut i, &mut width_star, &mut numbered);
        }
        if numbered && quads {
            super::unsupported("printf", "a numbered argument in a format with a long double, at offset", begin as i64);
        }
        if at(i) == b'.' {
            i += 1;
            s.precision = Some(number(f, &mut i, &mut precision_star, &mut numbered));
            if numbered && quads {
                super::unsupported("printf", "a numbered argument in a format with a long double, at offset", begin as i64);
            }
        }
        let mut long_double = false;
        while f.get(i).is_some() {
            match at(i) {
                b'L' => long_double = true,
                b'h' | b'l' | b'j' | b'z' | b't' | b'q' => {}
                _ => break,
            }
            i += 1;
        }
        let letter = at(i);
        i += 1;
        if !(long_double && b"aAeEfFgG".contains(&letter)) {
            continue;
        }
        quads = true;
        if numbered {
            super::unsupported("printf", "a numbered argument in a format with a long double, at offset", begin as i64);
        }
        // What came before goes to glibc, with the arguments it uses; the arguments of this one are read here.
        out.extend(unsafe { T::by_glibc(&f[start..begin], list, saved) }?);
        if width_star {
            // SAFETY: the format says there is a number.
            let n = unsafe { list.whole() } as i32;
            s.left |= n < 0;
            s.width = n.unsigned_abs() as usize;
        }
        if precision_star {
            // A negative one is as none.
            // SAFETY: as above.
            s.precision = usize::try_from(unsafe { list.whole() } as i32).ok();
        }
        // SAFETY: the format says there is a `long double`.
        out.extend(quad::text(unsafe { list.quad() }, letter, s).bytes().map(T::from_ascii));
        start = i;
    }
    out.extend(unsafe { T::by_glibc(&f[start.min(f.len())..], list, saved) }?);
    Some(out)
}

/// `vsnprintf`: what the format makes, as much as `size` has room for and a zero; its length, or -1.
unsafe fn print(to: *mut c_char, size: usize, format: *const c_char, list: &mut Arguments) -> c_int {
    // SAFETY: a format that ends, and its arguments.
    let Some(made) = (unsafe { render(CStr::from_ptr(format).to_bytes(), list) }) else { return -1 };
    if size > 0 {
        let n = made.len().min(size - 1);
        // SAFETY: `size` bytes are the caller's, and `n` and the zero are within them.
        unsafe {
            std::ptr::copy_nonoverlapping(made.as_ptr(), to.cast(), n);
            to.add(n).write(0);
        }
    }
    c_int::try_from(made.len()).unwrap_or(-1)
}

unsafe fn print_to(file: *mut c_void, format: *const c_char, list: &mut Arguments) -> c_int {
    // SAFETY: a format that ends, and its arguments.
    let Some(made) = (unsafe { render(CStr::from_ptr(format).to_bytes(), list) }) else { return -1 };
    // SAFETY: the caller's `FILE`, glibc's or one of `__sF`, and bytes of ours.
    unsafe { fwrite(made.as_ptr().cast(), 1, made.len(), super::stdio::file(file)) };
    c_int::try_from(made.len()).unwrap_or(-1)
}

unsafe fn print_new(to: *mut *mut c_char, format: *const c_char, list: &mut Arguments) -> c_int {
    // SAFETY: a format that ends, and its arguments.
    let Some(made) = (unsafe { render(CStr::from_ptr(format).to_bytes(), list) }) else { return -1 };
    // SAFETY: glibc's `malloc`, as the caller's `free` is, and room for the text and its zero.
    unsafe {
        let at = malloc(made.len() + 1).cast::<u8>();
        if at.is_null() {
            return -1;
        }
        std::ptr::copy_nonoverlapping(made.as_ptr(), at, made.len());
        at.add(made.len()).write(0);
        to.write(at.cast());
    }
    c_int::try_from(made.len()).unwrap_or(-1)
}

// A `va_list` comes as the address of one, which the caller doesn't use again.
pub unsafe extern "C" fn vsnprintf(to: *mut c_char, size: usize, format: *const c_char, list: &mut Arguments) -> c_int {
    unsafe { print(to, size, format, list) }
}
pub unsafe extern "C" fn vsprintf(to: *mut c_char, format: *const c_char, list: &mut Arguments) -> c_int {
    unsafe { print(to, usize::MAX, format, list) }
}
pub unsafe extern "C" fn vasprintf(to: *mut *mut c_char, format: *const c_char, list: &mut Arguments) -> c_int {
    unsafe { print_new(to, format, list) }
}
pub unsafe extern "C" fn vfprintf(file: *mut c_void, format: *const c_char, list: &mut Arguments) -> c_int {
    unsafe { print_to(file, format, list) }
}

/// `__vsnprintf_chk`: bionic's own check that the destination is as large as it says, then `vsnprintf`.
pub unsafe extern "C" fn vsnprintf_chk(
    to: *mut c_char,
    size: usize,
    _flags: c_int,
    to_size: usize,
    format: *const c_char,
    list: &mut Arguments,
) -> c_int {
    if size > to_size {
        say!("a library's vsnprintf was given a buffer of {to_size} bytes and said it had {size}");
        sys::end()
    }
    unsafe { print(to, size, format, list) }
}
/// `__vsprintf_chk`.
pub unsafe extern "C" fn vsprintf_chk(
    to: *mut c_char,
    _flags: c_int,
    to_size: usize,
    format: *const c_char,
    list: &mut Arguments,
) -> c_int {
    // SAFETY: a format that ends, and its arguments.
    let Some(made) = (unsafe { render(CStr::from_ptr(format).to_bytes(), list) }) else { return -1 };
    if made.len() >= to_size {
        say!("a library's sprintf wrote {} bytes into a buffer of {to_size}", made.len() + 1);
        sys::end()
    }
    // SAFETY: the length was checked against what the caller said it has.
    unsafe {
        std::ptr::copy_nonoverlapping(made.as_ptr(), to.cast(), made.len());
        to.add(made.len()).write(0);
    }
    c_int::try_from(made.len()).unwrap_or(-1)
}

/// `vprintf`: standard output.
pub unsafe extern "C" fn vprintf(format: *const c_char, list: &mut Arguments) -> c_int {
    // SAFETY: glibc's variable, a pointer to its standard output.
    let out = unsafe { stdout };
    unsafe { print_to(out, format, list) }
}

/// The characters before the zero.
unsafe fn wide<'a>(s: *const u32) -> &'a [u32] {
    // SAFETY: a wide string that ends.
    unsafe { std::slice::from_raw_parts(s, (0..).take_while(|&i| s.add(i).read() != 0).count()) }
}

/// `vswprintf(to, n, format, list)`: the text is made whole and cut to the `n - 1` characters and a zero that there is
/// room for. Text that did not fit is `EOVERFLOW` and -1, and no room at all `EINVAL` and -1.
pub unsafe extern "C" fn vswprintf(to: *mut u32, n: usize, format: *const u32, list: &mut Arguments) -> c_int {
    // SAFETY: this thread's errno.
    let set_errno = |e: c_int| unsafe { *errno() = e };
    if n == 0 {
        set_errno(22);
        return -1;
    }
    // SAFETY: a format that ends, and its arguments.
    let Some(made) = (unsafe { render(wide(format), list) }) else { return -1 };
    let kept = made.len().min(n - 1);
    // SAFETY: `n` characters are the caller's, and `kept` and the zero are within them.
    unsafe {
        std::ptr::copy_nonoverlapping(made.as_ptr(), to, kept);
        to.add(kept).write(0);
    }
    if made.len() >= n {
        set_errno(75);
        return -1;
    }
    c_int::try_from(made.len()).unwrap_or(-1)
}

variadic! {
    swprintf, swprintf_with;
    snprintf, snprintf_with;
    sprintf, sprintf_with;
    asprintf, asprintf_with;
    fprintf, fprintf_with;
    printf, printf_with;
}

unsafe extern "C" fn snprintf_with(r: &mut Registers, stack: *const u8) {
    let [to, size, format] = r.first();
    let answer = unsafe { print(to as *mut c_char, size as usize, format as *const c_char, &mut r.after(stack, 3)) };
    r.answer(i64::from(answer));
}
unsafe extern "C" fn swprintf_with(r: &mut Registers, stack: *const u8) {
    let [to, n, format] = r.first();
    let answer = unsafe { vswprintf(to as *mut u32, n as usize, format as *const u32, &mut r.after(stack, 3)) };
    r.answer(i64::from(answer));
}
unsafe extern "C" fn sprintf_with(r: &mut Registers, stack: *const u8) {
    let [to, format] = r.first();
    let answer = unsafe { print(to as *mut c_char, usize::MAX, format as *const c_char, &mut r.after(stack, 2)) };
    r.answer(i64::from(answer));
}
unsafe extern "C" fn asprintf_with(r: &mut Registers, stack: *const u8) {
    let [to, format] = r.first();
    let answer = unsafe { print_new(to as *mut *mut c_char, format as *const c_char, &mut r.after(stack, 2)) };
    r.answer(i64::from(answer));
}
unsafe extern "C" fn fprintf_with(r: &mut Registers, stack: *const u8) {
    let [file, format] = r.first();
    let answer = unsafe { print_to(file as *mut c_void, format as *const c_char, &mut r.after(stack, 2)) };
    r.answer(i64::from(answer));
}
unsafe extern "C" fn printf_with(r: &mut Registers, stack: *const u8) {
    let [format] = r.first();
    // SAFETY: glibc's variable, a pointer to its standard output.
    let out = unsafe { stdout };
    let answer = unsafe { print_to(out, format as *const c_char, &mut r.after(stack, 1)) };
    r.answer(i64::from(answer));
}

/// `strtold`: a `long double` is answered in xmm0, as a vector of 128 bits is.
#[allow(improper_ctypes_definitions, reason = "Android returns a long double in xmm0, as this type is")]
pub unsafe extern "C" fn strtold(s: *const c_char, end: *mut *const c_char) -> __m128i {
    // SAFETY: a string that ends.
    let text = unsafe { CStr::from_ptr(s) }.to_bytes();
    let p = quad::parse(text);
    if p.range {
        // ERANGE has the same number on both.
        // SAFETY: this thread's errno.
        unsafe { *errno() = 34 };
    }
    // SAFETY: the caller's place for one, or none, and the text has that many characters.
    unsafe {
        if !end.is_null() {
            end.write(s.add(p.length));
        }
        std::mem::transmute::<u128, __m128i>(p.value)
    }
}

/// `strtold_l`: Android has the one locale, and its decimal point is `.`: the locale is not looked at.
#[allow(improper_ctypes_definitions, reason = "Android returns a long double in xmm0, as this type is")]
pub unsafe extern "C" fn strtold_l(s: *const c_char, end: *mut *const c_char, _locale: *mut c_void) -> __m128i {
    // SAFETY: as `strtold`.
    unsafe { strtold(s, end) }
}

/// `wcstold`: the text is read as `strtold` reads it, and no number has a character that isn't ASCII, so one that isn't
/// ends it.
#[allow(improper_ctypes_definitions, reason = "Android returns a long double in xmm0, as this type is")]
pub unsafe extern "C" fn wcstold(s: *const u32, end: *mut *const u32) -> __m128i {
    // SAFETY: a wide string that ends.
    let wide = unsafe { (0..).map(|i| s.add(i).read()).take_while(|&c| c != 0).collect::<Vec<u32>>() };
    let text: Vec<u8> = wide.iter().map(|&c| if c < 0x80 { c as u8 } else { 1 }).collect();
    let p = quad::parse(&text);
    if p.range {
        // SAFETY: this thread's errno.
        unsafe { *errno() = 34 };
    }
    // SAFETY: the caller's place for one, or none, and the text has that many characters.
    unsafe {
        if !end.is_null() {
            end.write(s.add(p.length));
        }
        std::mem::transmute::<u128, __m128i>(p.value)
    }
}

unsafe extern "C" {
    #[link_name = "__errno_location"]
    fn errno() -> *mut c_int;
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn making_the_locale_does_not_change_the_errno_a_percent_m_shows() {
        // A locale that no host has: `newlocale` fails and sets ENOENT (2), where the library had EBADF (9).
        // SAFETY: this thread's errno.
        unsafe { *errno() = 9 };
        let cell = std::sync::OnceLock::new();
        let seen = with_utf8_in(&cell, c"No.Such.Locale", 9, || unsafe { *errno() });
        assert_eq!(seen, 9);
        assert_eq!(cell.get(), Some(&0), "the failure was seen");
    }
}
