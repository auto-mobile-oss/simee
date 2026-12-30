//! The file functions that can reach a phone's font by its path (`/system/fonts/Roboto-Regular.ttf`): a path that is
//! one is the file of that name in the folder `Natives.systemFonts` gave (`phone_files.rs`, the rule the Mac's loader
//! uses too), and any other path, with the same arguments, goes to glibc's function and gets its answer and its `errno`.
//!
//! Android's x86-64 and glibc's agree on every flag and structure these take, measured (`abi/names.tsv`: `#open`,
//! `#file`, `stat`), but for `O_LARGEFILE` (0x8000 on Android, 0 in glibc's header), which the kernel ignores on a 64-bit
//! open, so a flag goes through as it is. `open64`, `stat64` and the other 64-bit names are the same functions here.

use std::ffi::{c_char, c_int, c_uint, c_void};

use crate::phone_files;

type Path = *const c_char;
/// glibc's `struct stat`, which is Android's on x86-64: 144 bytes.
type Stat = *mut c_void;

unsafe extern "C" {
    #[link_name = "open"]
    fn host_open(path: Path, flags: c_int, ...) -> c_int;
    #[link_name = "openat"]
    fn host_openat(directory: c_int, path: Path, flags: c_int, ...) -> c_int;
    #[link_name = "__open_2"]
    fn host_open_2(path: Path, flags: c_int) -> c_int;
    #[link_name = "__openat_2"]
    fn host_openat_2(directory: c_int, path: Path, flags: c_int) -> c_int;
    #[link_name = "fopen"]
    fn host_fopen(path: Path, mode: Path) -> *mut c_void;
    #[link_name = "freopen"]
    fn host_freopen(path: Path, mode: Path, stream: *mut c_void) -> *mut c_void;
    #[link_name = "stat"]
    fn host_stat(path: Path, to: Stat) -> c_int;
    #[link_name = "lstat"]
    fn host_lstat(path: Path, to: Stat) -> c_int;
    #[link_name = "opendir"]
    fn host_opendir(path: Path) -> *mut c_void;
    #[link_name = "fstatat"]
    fn host_fstatat(directory: c_int, path: Path, to: Stat, flags: c_int) -> c_int;
    #[link_name = "access"]
    fn host_access(path: Path, mode: c_int) -> c_int;
    #[link_name = "faccessat"]
    fn host_faccessat(directory: c_int, path: Path, mode: c_int, flags: c_int) -> c_int;
    fn __errno_location() -> *mut c_int;
}

const O_CREAT: c_int = 0o100;
/// `O_TMPFILE` is `__O_TMPFILE | O_DIRECTORY`.
const O_TMPFILE: c_int = 0o20_000_000 | 0o200_000;

/// Runs `call` with the path that the phone's `path` stands for, or with `path` itself. The host's answer is kept as it
/// is: what the call set `errno` to is what the caller reads, whatever freeing the redirected path does.
unsafe fn with_path<R>(path: Path, call: impl FnOnce(Path) -> R) -> R {
    // SAFETY: a string that ends or null, as every function that takes a path is given.
    let Some(own) = (unsafe { phone_files::file(path) }) else { return call(path) };
    let answer = call(own.as_ptr());
    // SAFETY: this thread's `errno`.
    let kept = unsafe { *__errno_location() };
    drop(own);
    // SAFETY: as above.
    unsafe { *__errno_location() = kept };
    answer
}

/// Whether `open`'s caller gave a mode: only `O_CREAT` and `O_TMPFILE` read one.
fn takes_mode(flags: c_int) -> bool {
    flags & O_CREAT != 0 || flags & O_TMPFILE == O_TMPFILE
}

/// `open` and `open64`: variadic on Android, where the mode is there with `O_CREAT` or `O_TMPFILE` alone.
pub unsafe extern "C" fn open(path: Path, flags: c_int, mode: c_uint) -> c_int {
    // SAFETY: glibc's function with the caller's own arguments.
    unsafe { with_path(path, |p| if takes_mode(flags) { host_open(p, flags, mode) } else { host_open(p, flags) }) }
}

/// `opendir(path)`.
pub unsafe extern "C" fn opendir(path: Path) -> *mut c_void {
    // SAFETY: glibc's function with the caller's own argument.
    unsafe { with_path(path, |p| host_opendir(p)) }
}

/// `creat(path, mode)`: `open` with `O_WRONLY | O_CREAT | O_TRUNC`, which are the same numbers on Android and glibc.
pub unsafe extern "C" fn creat(path: Path, mode: c_uint) -> c_int {
    // SAFETY: as `open`.
    unsafe { open(path, 0o1101, mode) }
}

/// `tmpnam(buffer)`: a name in the app's temporary folder that no file has, in the caller's `L_tmpnam` (1024) bytes, or in
/// one that this function keeps for a null `buffer` and the next call writes again. Null, with `ENAMETOOLONG` (the folder
/// doesn't fit) or `EEXIST` (a hundred names were taken), when there is no name.
pub unsafe extern "C" fn tmpnam(buffer: *mut c_char) -> *mut c_char {
    use std::os::unix::ffi::OsStrExt;
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicU64, Ordering};
    static KEPT: OnceLock<usize> = OnceLock::new();
    static COUNT: AtomicU64 = AtomicU64::new(0);
    let folder = std::env::var_os("TMPDIR");
    let Some(mut name) = crate::tmpname::template(folder.as_deref().map(OsStrExt::as_bytes)) else {
        // SAFETY: this thread's `errno`.
        unsafe { *__errno_location() = 36 };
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
    // SAFETY: this thread's `errno`.
    unsafe { *__errno_location() = 17 };
    std::ptr::null_mut()
}

/// `openat` and `openat64`.
pub unsafe extern "C" fn openat(directory: c_int, path: Path, flags: c_int, mode: c_uint) -> c_int {
    // SAFETY: as `open`.
    unsafe {
        with_path(path, |p| if takes_mode(flags) { host_openat(directory, p, flags, mode) } else { host_openat(directory, p, flags) })
    }
}

/// Bionic's fortified `open` of a call with no mode: glibc's has the same check.
pub unsafe extern "C" fn open_2(path: Path, flags: c_int) -> c_int {
    // SAFETY: as `open`.
    unsafe { with_path(path, |p| host_open_2(p, flags)) }
}

pub unsafe extern "C" fn openat_2(directory: c_int, path: Path, flags: c_int) -> c_int {
    // SAFETY: as `open`.
    unsafe { with_path(path, |p| host_openat_2(directory, p, flags)) }
}

/// `fopen` and `fopen64`.
pub unsafe extern "C" fn fopen(path: Path, mode: Path) -> *mut c_void {
    // SAFETY: as `open`.
    unsafe { with_path(path, |p| host_fopen(p, mode)) }
}

/// `freopen`: the first three streams are this process's own, whose output simee reads, and they stay.
pub unsafe extern "C" fn freopen(path: Path, mode: Path, stream: *mut c_void) -> *mut c_void {
    if super::stdio::file(stream) != stream {
        let first = (&raw const super::stdio::FIRST) as i64;
        super::unsupported("freopen", "the standard stream", (stream as i64 - first) / 152);
    }
    // SAFETY: as `open`; a null `path` goes to glibc as it is.
    unsafe { with_path(path, |p| host_freopen(p, mode, stream)) }
}

pub unsafe extern "C" fn stat(path: Path, to: Stat) -> c_int {
    // SAFETY: as `open`; `to` is the caller's, of Android's `struct stat`, which is glibc's.
    unsafe { with_path(path, |p| host_stat(p, to)) }
}

pub unsafe extern "C" fn lstat(path: Path, to: Stat) -> c_int {
    // SAFETY: as `stat`.
    unsafe { with_path(path, |p| host_lstat(p, to)) }
}

pub unsafe extern "C" fn fstatat(directory: c_int, path: Path, to: Stat, flags: c_int) -> c_int {
    // SAFETY: as `stat`.
    unsafe { with_path(path, |p| host_fstatat(directory, p, to, flags)) }
}

pub unsafe extern "C" fn access(path: Path, mode: c_int) -> c_int {
    // SAFETY: as `open`.
    unsafe { with_path(path, |p| host_access(p, mode)) }
}

/// Android's `faccessat` refuses every flag and any mode but `R_OK`, `W_OK` and `X_OK`, as the Mac's does.
pub unsafe extern "C" fn faccessat(directory: c_int, path: Path, mode: c_int, flags: c_int) -> c_int {
    if flags != 0 || mode & !7 != 0 {
        // SAFETY: this thread's `errno`.
        unsafe { *__errno_location() = 22 };
        return -1;
    }
    // SAFETY: as `open`.
    unsafe { with_path(path, |p| host_faccessat(directory, p, mode, 0)) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_o_creat_and_o_tmpfile_take_a_mode() {
        assert_eq!(O_TMPFILE, 0o20_200_000);
        assert!(takes_mode(O_CREAT | 1));
        assert!(takes_mode(O_TMPFILE | 2));
        // O_DIRECTORY and O_CLOEXEC alone read none.
        assert!(!takes_mode(0o200_000 | 0o2_000_000));
        assert!(!takes_mode(0o200_000));
        assert!(!takes_mode(0));
    }
}
