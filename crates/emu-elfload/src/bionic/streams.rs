//! Streams, what is written to them, and the log.

use std::ffi::{CStr, c_char, c_int, c_void};

use super::print::{render, wide};
use super::text::utf8;
use super::{errno, put, set_errno, variadic};
use crate::calls::{Arguments, Registers};
use crate::sys;

/// Android's first three streams were an array once, and a library built for Android 5 still says `&__sF[2]`. Later
/// ones read `stderr`, which holds the same address here.
#[repr(C, align(8))]
pub struct Streams([[u8; 152]; 3]);
pub static FIRST: Streams = Streams([[0; 152]; 3]);

#[repr(transparent)]
pub struct Stream(*const [u8; 152]);
// SAFETY: an address that nothing is read or written through.
unsafe impl Sync for Stream {}
pub static STDIN: Stream = Stream(&raw const FIRST.0[0]);
pub static STDOUT: Stream = Stream(&raw const FIRST.0[1]);
pub static STDERR: Stream = Stream(&raw const FIRST.0[2]);

/// The host's stream for a library's.
fn file(f: *mut c_void) -> *mut c_void {
    let first = &raw const FIRST as usize;
    match (f as usize).wrapping_sub(first) / 152 {
        // SAFETY: the host's variables, which nobody changes.
        0 => unsafe { sys::__stdinp },
        1 => unsafe { sys::__stdoutp },
        2 => unsafe { sys::__stderrp },
        _ => f,
    }
}

pub unsafe extern "C" fn fopen(path: *const c_char, mode: *const c_char) -> *mut c_void {
    // Only to be read: O_RDONLY, with O_CLOEXEC for an `e`.
    let how = unsafe { std::ffi::CStr::from_ptr(mode) }.to_bytes();
    if how.starts_with(b"r") && !how.contains(&b'+') {
        let flags = if how.contains(&b'e') { 0x8_0000 } else { 0 };
        if let Some(file) = unsafe { super::proc::open(path, flags) } {
            return if file < 0 { std::ptr::null_mut() } else { unsafe { fdopen(file, c"r".as_ptr()) } };
        }
    }
    let own = unsafe { super::fonts::file(path) };
    put(unsafe { sys::fopen(own.as_deref().map_or(path, std::ffi::CStr::as_ptr), mode) })
}
pub unsafe extern "C" fn fdopen(f: c_int, mode: *const c_char) -> *mut c_void {
    put(unsafe { sys::fdopen(f, mode) })
}
/// In `TMPDIR`, which Android sets to the app's cache folder. The file has no name once it is open.
pub extern "C" fn tmpfile() -> *mut c_void {
    unsafe extern "C" {
        fn mkstemp(name: *mut c_char) -> c_int;
    }
    unsafe {
        let folder = sys::getenv(c"TMPDIR".as_ptr());
        let folder = if folder.is_null() { c"/data/local/tmp" } else { std::ffi::CStr::from_ptr(folder) };
        let mut name = [folder.to_bytes(), b"/tmp.XXXXXXXXXX\0"].concat();
        let file = put(mkstemp(name.as_mut_ptr().cast()));
        if file < 0 {
            return std::ptr::null_mut();
        }
        sys::unlinkat(-2, name.as_ptr().cast(), 0);
        fdopen(file, c"w+".as_ptr())
    }
}
/// A name in `TMPDIR` that no file has, in the caller's `L_tmpnam` (1024) bytes, or in one that this function keeps for
/// a null `buffer` and the next call writes again. Null, with `ENAMETOOLONG` (the folder doesn't fit) or `EEXIST` (a
/// hundred names were taken), when there is no name.
pub unsafe extern "C" fn tmpnam(buffer: *mut c_char) -> *mut c_char {
    use std::os::unix::ffi::OsStrExt;
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicU64, Ordering};
    static KEPT: OnceLock<usize> = OnceLock::new();
    static COUNT: AtomicU64 = AtomicU64::new(0);
    let folder = std::env::var_os("TMPDIR");
    let Some(mut name) = crate::tmpname::template(folder.as_deref().map(OsStrExt::as_bytes)) else {
        set_errno(36);
        return std::ptr::null_mut();
    };
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64);
    let seed = nanos ^ u64::from(std::process::id()).rotate_left(40) ^ COUNT.fetch_add(1, Ordering::Relaxed).wrapping_mul(0x2545_f491);
    for attempt in 0..100 {
        crate::tmpname::fill(&mut name, seed.wrapping_add(attempt));
        let path = std::path::Path::new(std::ffi::OsStr::from_bytes(&name[..name.len() - 1]));
        if std::fs::symlink_metadata(path).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) {
            let to = if buffer.is_null() {
                *KEPT.get_or_init(|| Box::leak(Box::new([0u8; crate::tmpname::LENGTH])).as_mut_ptr() as usize) as *mut c_char
            } else {
                buffer
            };
            // SAFETY: the caller's `L_tmpnam` bytes, or the kept ones: the name and its NUL are at most that long.
            unsafe { std::ptr::copy_nonoverlapping(name.as_ptr().cast(), to, name.len()) };
            return to;
        }
    }
    set_errno(17);
    std::ptr::null_mut()
}
pub unsafe extern "C" fn fclose(f: *mut c_void) -> c_int {
    put(unsafe { sys::fclose(file(f)) })
}
pub unsafe extern "C" fn fflush(f: *mut c_void) -> c_int {
    // All of them, for null.
    put(unsafe { sys::fflush(if f.is_null() { f } else { file(f) }) })
}
pub unsafe extern "C" fn fileno(f: *mut c_void) -> c_int {
    put(unsafe { sys::fileno(file(f)) })
}
pub unsafe extern "C" fn ferror(f: *mut c_void) -> c_int {
    unsafe { sys::ferror(file(f)) }
}
pub unsafe extern "C" fn feof(f: *mut c_void) -> c_int {
    unsafe { sys::feof(file(f)) }
}

/// Puts `errno` right where a stream's function ended early for an error, not for the file's end.
unsafe fn checked<T>(r: T, early: bool, f: *mut c_void) -> T {
    if early && unsafe { sys::ferror(file(f)) } != 0 {
        put(-1);
    }
    r
}

pub unsafe extern "C" fn fgets(to: *mut c_char, size: c_int, f: *mut c_void) -> *mut c_char {
    let r = unsafe { sys::fgets(to, size, file(f)) };
    unsafe { checked(r, r.is_null(), f) }
}
pub unsafe extern "C" fn getc(f: *mut c_void) -> c_int {
    let r = unsafe { sys::getc(file(f)) };
    unsafe { checked(r, r == -1, f) }
}
pub unsafe extern "C" fn flockfile(f: *mut c_void) {
    unsafe { sys::flockfile(file(f)) }
}
pub unsafe extern "C" fn funlockfile(f: *mut c_void) {
    unsafe { sys::funlockfile(file(f)) }
}
pub unsafe extern "C" fn fread(to: *mut c_void, size: usize, count: usize, f: *mut c_void) -> usize {
    let r = unsafe { sys::fread(to, size, count, file(f)) };
    unsafe { checked(r, r < count, f) }
}
pub unsafe extern "C" fn fwrite(from: *const c_void, size: usize, count: usize, f: *mut c_void) -> usize {
    let r = unsafe { sys::fwrite(from, size, count, file(f)) };
    unsafe { checked(r, r < count, f) }
}
pub unsafe extern "C" fn fputc(c: c_int, f: *mut c_void) -> c_int {
    put(unsafe { sys::fputc(c, file(f)) })
}
pub unsafe extern "C" fn fputs(s: *const c_char, f: *mut c_void) -> c_int {
    put(unsafe { sys::fputs(s, file(f)) })
}
pub unsafe extern "C" fn puts(s: *const c_char) -> c_int {
    put(unsafe { sys::puts(s) })
}
pub unsafe extern "C" fn ungetc(c: c_int, f: *mut c_void) -> c_int {
    unsafe { sys::ungetc(c, file(f)) }
}
pub unsafe extern "C" fn fseeko(f: *mut c_void, offset: i64, whence: c_int) -> c_int {
    put(unsafe { sys::fseeko(file(f), offset, whence) })
}
pub unsafe extern "C" fn ftello(f: *mut c_void) -> i64 {
    put(unsafe { sys::ftello(file(f)) })
}
/// Android's BUFSIZ, 1024, is the Mac's.
pub unsafe extern "C" fn setbuf(f: *mut c_void, room: *mut c_char) {
    unsafe { sys::setvbuf(file(f), room, if room.is_null() { 2 } else { 0 }, 1024) };
}
/// The three ways to buffer have the same numbers.
pub unsafe extern "C" fn setvbuf(f: *mut c_void, room: *mut c_char, mode: c_int, size: usize) -> c_int {
    unsafe { sys::setvbuf(file(f), room, mode, size) }
}
/// A stream of the library's own functions, which are BSD's on both sides.
pub unsafe extern "C" fn funopen(
    cookie: *const c_void,
    read: *const c_void,
    write: *const c_void,
    seek: *const c_void,
    close: *const c_void,
) -> *mut c_void {
    put(unsafe { sys::funopen(cookie, read, write, seek, close) })
}
/// The Mac's own take the locale of the stream's first use.
pub unsafe extern "C" fn fputwc(c: u32, f: *mut c_void) -> u32 {
    unsafe { sys::fwide(file(f), 1) };
    if crate::wide::write(c).is_none() {
        set_errno(84);
        return u32::MAX;
    }
    put(unsafe { sys::fputwc_l(c as c_int, file(f), utf8()) }) as u32
}
pub unsafe extern "C" fn getwc(f: *mut c_void) -> u32 {
    let before = errno();
    set_errno(0);
    let c = unsafe { sys::getwc_l(file(f), utf8()) };
    if errno() == 0 {
        set_errno(before);
    } else if c == -1 {
        put(c);
    }
    c as u32
}
pub unsafe extern "C" fn ungetwc(c: u32, f: *mut c_void) -> u32 {
    unsafe { sys::ungetwc_l(c as c_int, file(f), utf8()) as u32 }
}

/// Copies what was made to a buffer of `size`, cut off where it must be, and answers its whole length.
unsafe fn copy<T: Copy + Default>(made: Result<Vec<T>, Vec<T>>, to: *mut T, size: usize) -> c_int {
    let good = made.is_ok();
    let (Ok(made) | Err(made)) = made;
    if let Some(most) = size.checked_sub(1) {
        let n = made.len().min(most);
        unsafe {
            std::ptr::copy_nonoverlapping(made.as_ptr(), to, n);
            to.add(n).write(T::default());
        }
    }
    if good { made.len() as c_int } else { -1 }
}

unsafe fn print(to: *mut u8, size: usize, format: *const c_char, a: &mut Arguments) -> c_int {
    unsafe { copy(render(CStr::from_ptr(format).to_bytes(), a), to, size) }
}
unsafe fn print_wide(to: *mut u32, size: usize, format: *const u32, a: &mut Arguments) -> c_int {
    let n = unsafe { copy(render(wide(format), a), to, size) };
    if n >= 0 && n as usize >= size {
        set_errno(75);
        return -1;
    }
    n
}
unsafe fn print_new(to: *mut *mut c_char, format: *const c_char, a: &mut Arguments) -> c_int {
    let made = unsafe { render(CStr::from_ptr(format).to_bytes(), a) };
    let room = made.as_ref().map_or(std::ptr::null_mut(), |m| unsafe { sys::malloc(m.len() + 1) });
    unsafe { to.write(room.cast()) };
    if room.is_null() {
        return -1;
    }
    unsafe { copy(made, room.cast(), usize::MAX) }
}
unsafe fn print_to(f: *mut c_void, format: *const c_char, a: &mut Arguments) -> c_int {
    let made = unsafe { render(CStr::from_ptr(format).to_bytes(), a) };
    let good = made.is_ok();
    let (Ok(made) | Err(made)) = made;
    let n = unsafe { fwrite(made.as_ptr().cast(), 1, made.len(), f) };
    if good && n == made.len() { n as c_int } else { -1 }
}

// A `va_list` comes as the address of one, which the caller doesn't use again.
pub unsafe extern "C" fn vsnprintf(to: *mut u8, size: usize, format: *const c_char, a: &mut Arguments) -> c_int {
    unsafe { print(to, size, format, a) }
}
pub unsafe extern "C" fn vsprintf(to: *mut u8, format: *const c_char, a: &mut Arguments) -> c_int {
    unsafe { print(to, usize::MAX, format, a) }
}
pub unsafe extern "C" fn vswprintf(to: *mut u32, size: usize, format: *const u32, a: &mut Arguments) -> c_int {
    unsafe { print_wide(to, size, format, a) }
}
pub unsafe extern "C" fn vasprintf(to: *mut *mut c_char, format: *const c_char, a: &mut Arguments) -> c_int {
    unsafe { print_new(to, format, a) }
}
pub unsafe extern "C" fn vfprintf(f: *mut c_void, format: *const c_char, a: &mut Arguments) -> c_int {
    unsafe { print_to(f, format, a) }
}

variadic! {
    snprintf, snprintf_with;
    sprintf, sprintf_with;
    asprintf, asprintf_with;
    fprintf, fprintf_with;
    printf, printf_with;
    swprintf, swprintf_with;
    sscanf, sscanf_with;
    fscanf, fscanf_with;
    log_print, log_print_with;
    log_assert, log_assert_with;
    syslog, syslog_with;
}

unsafe extern "C" fn snprintf_with(r: &mut Registers, stack: *const u8) {
    let [to, size, format] = r.first();
    r.answer(i64::from(unsafe { print(to as *mut u8, size as usize, format as *const c_char, &mut r.after(stack, 3)) }));
}
unsafe extern "C" fn sprintf_with(r: &mut Registers, stack: *const u8) {
    let [to, format] = r.first();
    r.answer(i64::from(unsafe { print(to as *mut u8, usize::MAX, format as *const c_char, &mut r.after(stack, 2)) }));
}
unsafe extern "C" fn asprintf_with(r: &mut Registers, stack: *const u8) {
    let [to, format] = r.first();
    r.answer(i64::from(unsafe { print_new(to as *mut *mut c_char, format as *const c_char, &mut r.after(stack, 2)) }));
}
unsafe extern "C" fn fprintf_with(r: &mut Registers, stack: *const u8) {
    let [f, format] = r.first();
    r.answer(i64::from(unsafe { print_to(f as *mut c_void, format as *const c_char, &mut r.after(stack, 2)) }));
}
unsafe extern "C" fn printf_with(r: &mut Registers, stack: *const u8) {
    let [format] = r.first();
    r.answer(i64::from(unsafe { print_to(STDOUT.0.cast_mut().cast(), format as *const c_char, &mut r.after(stack, 1)) }));
}
unsafe extern "C" fn swprintf_with(r: &mut Registers, stack: *const u8) {
    let [to, size, format] = r.first();
    r.answer(i64::from(unsafe { print_wide(to as *mut u32, size as usize, format as *const u32, &mut r.after(stack, 3)) }));
}
unsafe extern "C" fn sscanf_with(r: &mut Registers, stack: *const u8) {
    let [text, format] = r.first();
    r.answer(i64::from(unsafe { super::print::vsscanf(text as *const c_char, format as *const c_char, &r.after(stack, 2)) }));
}

pub unsafe extern "C" fn vfscanf(f: *mut c_void, format: *const c_char, list: *const Arguments) -> c_int {
    unsafe {
        let r = super::print::scan(None, format, list, |format, slots| sys::vfscanf_l(file(f), utf8(), format, slots));
        checked(r, r == -1, f)
    }
}
unsafe extern "C" fn fscanf_with(r: &mut Registers, stack: *const u8) {
    let [f, format] = r.first();
    r.answer(i64::from(unsafe { vfscanf(f as *mut c_void, format as *const c_char, &r.after(stack, 2)) }));
}
pub unsafe extern "C" fn vprintf(format: *const c_char, a: &mut Arguments) -> c_int {
    unsafe { print_to(STDOUT.0.cast_mut().cast(), format, a) }
}
/// The first three are this process's own, whose output simee reads: they stay.
pub unsafe extern "C" fn freopen(path: *const c_char, mode: *const c_char, f: *mut c_void) -> *mut c_void {
    if file(f) != f {
        super::unsupported("freopen", "the standard stream", (f as i64 - &raw const FIRST as i64) / 152);
    }
    let own = if path.is_null() { None } else { unsafe { super::fonts::file(path) } };
    put(unsafe { sys::freopen(own.as_deref().map_or(path, CStr::as_ptr), mode, f) })
}

/// The log is this process's error output here: the Mac's own system log is not for an app's lines.
fn log(priority: c_int, tag: &str, text: &str) {
    let letter = usize::try_from(priority).ok().and_then(|p| b"  VDIWEF".get(p)).copied().map_or('?', char::from);
    crate::said::line(format_args!("{letter} {tag}: {text}"));
}
unsafe fn text<'a>(s: *const c_char) -> std::borrow::Cow<'a, str> {
    if s.is_null() { "".into() } else { unsafe { CStr::from_ptr(s) }.to_string_lossy() }
}
unsafe fn log_made(priority: c_int, tag: *const c_char, format: *const c_char, a: &mut Arguments) -> c_int {
    if let Ok(made) = unsafe { render(CStr::from_ptr(format).to_bytes(), a) } {
        log(priority, &unsafe { text(tag) }, &String::from_utf8_lossy(&made));
    }
    1
}
pub unsafe extern "C" fn log_write(priority: c_int, tag: *const c_char, line: *const c_char) -> c_int {
    unsafe { log(priority, &text(tag), &text(line)) };
    1
}
pub unsafe extern "C" fn log_vprint(priority: c_int, tag: *const c_char, format: *const c_char, a: &mut Arguments) -> c_int {
    unsafe { log_made(priority, tag, format, a) }
}
unsafe extern "C" fn log_print_with(r: &mut Registers, stack: *const u8) {
    let [priority, tag, format] = r.first();
    r.answer(i64::from(unsafe { log_made(priority as c_int, tag as *const c_char, format as *const c_char, &mut r.after(stack, 3)) }));
}
unsafe extern "C" fn syslog_with(r: &mut Registers, stack: *const u8) {
    let [priority, format] = r.first();
    unsafe { vsyslog(priority as c_int, format as *const c_char, &mut r.after(stack, 2)) };
}
pub unsafe extern "C" fn vsyslog(priority: c_int, format: *const c_char, a: &mut Arguments) {
    let priority = [7, 7, 6, 6, 5, 4, 4, 3][priority as usize & 7];
    unsafe { log_made(priority, c"syslog".as_ptr(), format, a) };
}
pub extern "C" fn openlog(_tag: *const c_char, _option: c_int, _facility: c_int) {}
pub extern "C" fn closelog() {}

pub unsafe extern "C" fn rewind(f: *mut c_void) {
    unsafe { sys::rewind(file(f)) }
}
pub unsafe extern "C" fn clearerr(f: *mut c_void) {
    unsafe { sys::clearerr(file(f)) }
}
pub unsafe extern "C" fn getline(to: *mut *mut c_char, room: *mut usize, f: *mut c_void) -> isize {
    unsafe { checked(sys::getline(to, room, file(f)), true, f) }
}
pub unsafe extern "C" fn putchar(c: c_int) -> c_int {
    unsafe { fputc(c, STDOUT.0.cast_mut().cast()) }
}
/// What failed, a tag, and why with its arguments, or null.
unsafe extern "C" fn log_assert_with(r: &mut Registers, stack: *const u8) {
    let [what, tag, format] = r.first();
    let (what, format) = (what as *const c_char, format as *const c_char);
    unsafe {
        if format.is_null() {
            // liblog's: the condition when there is one, else a fixed text.
            let why = if what.is_null() { "Unspecified assertion failed".to_owned() } else { format!("Assertion failed: {}", text(what)) };
            log(7, &text(tag as *const c_char), &why);
        } else {
            log_made(7, tag as *const c_char, format, &mut r.after(stack, 3));
        }
    }
    say!("a library ended the process: an assertion failed, as its log says");
    sys::end()
}
pub unsafe extern "C" fn log_buf_write(_buffer: c_int, priority: c_int, tag: *const c_char, line: *const c_char) -> c_int {
    unsafe { log_write(priority, tag, line) }
}
