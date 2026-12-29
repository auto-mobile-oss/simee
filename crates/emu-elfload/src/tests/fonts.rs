//! A library on x86-64 Linux that opens the phone's fonts by their paths: each file function of Android's C library
//! that can reach one, called by name as the library's code would call it, answers as the Mac's do, and anything
//! else is the host's own.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::os::unix::fs::PermissionsExt;

use crate::bionic;

fn address(name: &CStr) -> usize {
    bionic::find(name).unwrap_or_else(|| panic!("{name:?} has no function")) as usize
}

macro_rules! f {
    ($name:expr, $t:ty) => {
        std::mem::transmute::<usize, $t>(address($name))
    };
}

type Open = unsafe extern "C" fn(*const c_char, c_int, ...) -> c_int;
type OpenAt = unsafe extern "C" fn(c_int, *const c_char, c_int, ...) -> c_int;
type Stat = unsafe extern "C" fn(*const c_char, *mut [u64; 18]) -> c_int;
type StatAt = unsafe extern "C" fn(c_int, *const c_char, *mut [u64; 18], c_int) -> c_int;
type Fopen = unsafe extern "C" fn(*const c_char, *const c_char) -> *mut c_void;

type Opened = Box<dyn Fn(&CStr, c_int) -> c_int>;
type OpenedAt = Box<dyn Fn(c_int, &CStr, c_int) -> c_int>;

const AT_FDCWD: c_int = -100;
const ENOENT: c_int = 2;
const EINVAL: c_int = 22;
const R_OK: c_int = 4;

/// What a call answered, and its `errno`.
fn errno() -> c_int {
    // SAFETY: `__errno` answers the address of this thread's.
    unsafe { *f!(c"__errno", unsafe extern "C" fn() -> *const c_int)() }
}
fn clear_errno() {
    // SAFETY: as above.
    unsafe { *f!(c"__errno", unsafe extern "C" fn() -> *mut c_int)() = 0 };
}

/// A file's `st_mode` and `st_size` in glibc's `struct stat`, which is Android's on x86-64 (144 bytes).
fn shape(s: &[u64; 18]) -> (u32, u64) {
    ((s[3] & 0xffff_ffff) as u32, s[6])
}

/// The folder `Natives.systemFonts` is told: one for the whole process, as the loader keeps one.
fn folder() -> &'static std::path::Path {
    static FOLDER: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
    FOLDER.get_or_init(|| {
        let outer = std::env::temp_dir().join(format!("simee-linux-fonts-{}", std::process::id()));
        let fonts = outer.join("fonts");
        std::fs::create_dir_all(&fonts).unwrap();
        std::fs::write(fonts.join("fonts.xml"), "<familyset/>").unwrap();
        std::fs::write(fonts.join("Roboto-Regular.ttf"), "font").unwrap();
        // Next to the folder, where a path with `..` would reach.
        std::fs::write(outer.join("secret.txt"), "secret").unwrap();
        let named = CString::new(fonts.to_str().unwrap()).unwrap();
        crate::os::linux::bionic::java::Java_simee_host_Natives_systemFonts(
            super::java::env(),
            std::ptr::null_mut(),
            named.as_ptr().cast_mut().cast(),
        );
        fonts
    })
}

#[test]
fn every_file_function_finds_a_font_by_its_phone_path() {
    let fonts = folder();
    let roboto = c"/system/fonts/Roboto-Regular.ttf";
    // SAFETY: strings and buffers of this test's, and functions called as Android's headers declare them.
    unsafe {
        for name in [c"open", c"open64", c"__open_2"] {
            let open: Opened = if name == c"__open_2" {
                let two = f!(name, unsafe extern "C" fn(*const c_char, c_int) -> c_int);
                Box::new(move |path, flags| two(path.as_ptr(), flags))
            } else {
                let open = f!(name, Open);
                Box::new(move |path, flags| open(path.as_ptr(), flags))
            };
            let file = open(roboto, 0);
            assert!(file >= 0, "{name:?}: errno {}", errno());
            let mut text = [0u8; 8];
            assert_eq!(f!(c"read", unsafe extern "C" fn(c_int, *mut u8, usize) -> isize)(file, text.as_mut_ptr(), 8), 4, "{name:?}");
            assert_eq!(&text[..4], b"font");
            f!(c"close", unsafe extern "C" fn(c_int) -> c_int)(file);
            let file = open(c"/system/etc/fonts.xml", 0);
            assert!(file >= 0, "{name:?}: fonts.xml");
            f!(c"close", unsafe extern "C" fn(c_int) -> c_int)(file);
            for path in
                [c"/system/fonts/None.ttf", c"/system/fonts/..", c"/system/fonts/../secret.txt", c"/system/fonts/sub/Roboto-Regular.ttf"]
            {
                clear_errno();
                assert_eq!((open(path, 0), errno()), (-1, ENOENT), "{name:?} {path:?}");
            }
        }
        for name in [c"openat", c"openat64", c"__openat_2"] {
            let at: OpenedAt = if name == c"__openat_2" {
                let two = f!(name, unsafe extern "C" fn(c_int, *const c_char, c_int) -> c_int);
                Box::new(move |directory, path, flags| two(directory, path.as_ptr(), flags))
            } else {
                let at = f!(name, OpenAt);
                Box::new(move |directory, path, flags| at(directory, path.as_ptr(), flags))
            };
            let file = at(AT_FDCWD, roboto, 0);
            assert!(file >= 0, "{name:?}: errno {}", errno());
            f!(c"close", unsafe extern "C" fn(c_int) -> c_int)(file);
            // A path of the phone's that is relative to a directory is that directory's own.
            let directory = std::fs::File::open(fonts).unwrap();
            let by = std::os::fd::AsRawFd::as_raw_fd(&directory);
            let file = at(by, c"Roboto-Regular.ttf", 0);
            assert!(file >= 0, "{name:?}: relative");
            f!(c"close", unsafe extern "C" fn(c_int) -> c_int)(file);
            clear_errno();
            assert_eq!((at(AT_FDCWD, c"/system/fonts/../secret.txt", 0), errno()), (-1, ENOENT), "{name:?}");
        }
        for name in [c"stat", c"stat64", c"lstat", c"lstat64"] {
            let stat = f!(name, Stat);
            let mut s = [0u64; 18];
            assert_eq!(stat(roboto.as_ptr(), &mut s), 0, "{name:?}");
            assert_eq!((shape(&s).0 & 0o170_000, shape(&s).1), (0o100_000, 4), "{name:?}");
            clear_errno();
            assert_eq!((stat(c"/system/fonts/../secret.txt".as_ptr(), &mut s), errno()), (-1, ENOENT), "{name:?}");
        }
        for name in [c"fstatat", c"fstatat64"] {
            let stat = f!(name, StatAt);
            let mut s = [0u64; 18];
            assert_eq!(stat(AT_FDCWD, c"/system/etc/fonts.xml".as_ptr(), &mut s, 0), 0, "{name:?}");
            assert_eq!(shape(&s).1, 12);
            clear_errno();
            assert_eq!((stat(AT_FDCWD, c"/system/fonts/None.ttf".as_ptr(), &mut s, 0), errno()), (-1, ENOENT), "{name:?}");
        }
        let access = f!(c"access", unsafe extern "C" fn(*const c_char, c_int) -> c_int);
        let faccessat = f!(c"faccessat", unsafe extern "C" fn(c_int, *const c_char, c_int, c_int) -> c_int);
        assert_eq!((access(roboto.as_ptr(), R_OK), faccessat(AT_FDCWD, roboto.as_ptr(), R_OK, 0)), (0, 0));
        clear_errno();
        assert_eq!((access(c"/system/fonts/None.ttf".as_ptr(), R_OK), errno()), (-1, ENOENT));
        // Android's `faccessat` takes no flag.
        clear_errno();
        assert_eq!((faccessat(AT_FDCWD, roboto.as_ptr(), R_OK, 0x200), errno()), (-1, EINVAL));
        for name in [c"fopen", c"fopen64"] {
            let fopen = f!(name, Fopen);
            let stream = fopen(c"/system/etc/fonts.xml".as_ptr(), c"re".as_ptr());
            assert!(!stream.is_null(), "{name:?}");
            f!(c"fclose", unsafe extern "C" fn(*mut c_void) -> c_int)(stream);
            clear_errno();
            assert_eq!((fopen(c"/system/fonts/None.ttf".as_ptr(), c"r".as_ptr()).is_null(), errno()), (true, ENOENT), "{name:?}");
        }
        let freopen = f!(c"freopen", unsafe extern "C" fn(*const c_char, *const c_char, *mut c_void) -> *mut c_void);
        let other = f!(c"fopen", Fopen)(c"/proc/self/exe".as_ptr(), c"r".as_ptr());
        let again = freopen(roboto.as_ptr(), c"r".as_ptr(), other);
        assert_eq!(again, other);
        let mut text = [0u8; 8];
        assert_eq!(f!(c"fread", unsafe extern "C" fn(*mut u8, usize, usize, *mut c_void) -> usize)(text.as_mut_ptr(), 1, 8, again), 4);
        f!(c"fclose", unsafe extern "C" fn(*mut c_void) -> c_int)(again);
    }
}

#[test]
fn another_path_is_the_hosts_own() {
    folder();
    let dir = std::env::temp_dir().join(format!("simee-linux-fonts-other-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let there = dir.join("a.txt");
    std::fs::write(&there, "hello").unwrap();
    let path = CString::new(there.to_str().unwrap()).unwrap();
    let missing = CString::new(dir.join("none").to_str().unwrap()).unwrap();
    let made = CString::new(dir.join("made").to_str().unwrap()).unwrap();
    // SAFETY: strings and buffers of this test's.
    unsafe {
        let open = f!(c"open", Open);
        let file = open(path.as_ptr(), 0);
        assert!(file >= 0);
        let mut text = [0u8; 8];
        assert_eq!(f!(c"read", unsafe extern "C" fn(c_int, *mut u8, usize) -> isize)(file, text.as_mut_ptr(), 8), 5);
        f!(c"close", unsafe extern "C" fn(c_int) -> c_int)(file);
        clear_errno();
        assert_eq!((open(missing.as_ptr(), 0), errno()), (-1, ENOENT));
        // The mode is passed on with O_CREAT: Android's O_CREAT, O_WRONLY and O_EXCL are Linux's.
        let file = open(made.as_ptr(), 0x40 | 1 | 0x80, 0o600 as c_int);
        assert!(file >= 0);
        f!(c"close", unsafe extern "C" fn(c_int) -> c_int)(file);
        assert_eq!(std::fs::metadata(dir.join("made")).unwrap().permissions().mode() & 0o777, 0o600);
        clear_errno();
        assert_eq!((open(made.as_ptr(), 0x40 | 1 | 0x80, 0o600 as c_int), errno()), (-1, 17), "EEXIST");
        // O_TMPFILE (020200000) | O_WRONLY in a directory takes a mode too; a file system without it says so.
        let dir_c = CString::new(dir.to_str().unwrap()).unwrap();
        let file = open(dir_c.as_ptr(), 0o20_200_000 | 1, 0o600 as c_int);
        if file >= 0 {
            let mut s = [0u64; 18];
            assert_eq!(f!(c"fstat", unsafe extern "C" fn(c_int, *mut [u64; 18]) -> c_int)(file, &mut s), 0);
            assert_eq!(shape(&s).0 & 0o777, 0o600);
            f!(c"close", unsafe extern "C" fn(c_int) -> c_int)(file);
        } else {
            assert!([95, 21, 22].contains(&errno()), "O_TMPFILE: errno {}", errno());
        }
        let mut s = [0u64; 18];
        assert_eq!(f!(c"stat", Stat)(path.as_ptr(), &mut s), 0);
        assert_eq!(shape(&s).1, 5);
        clear_errno();
        assert_eq!((f!(c"lstat", Stat)(missing.as_ptr(), &mut s), errno()), (-1, ENOENT));
        let access = f!(c"access", unsafe extern "C" fn(*const c_char, c_int) -> c_int);
        assert_eq!(access(path.as_ptr(), R_OK), 0);
        clear_errno();
        assert_eq!((access(missing.as_ptr(), R_OK), errno()), (-1, ENOENT));
        let stream = f!(c"fopen", Fopen)(path.as_ptr(), c"r".as_ptr());
        assert!(!stream.is_null());
        f!(c"fclose", unsafe extern "C" fn(*mut c_void) -> c_int)(stream);
        // A path that only looks like the phone's: not below /system/fonts/.
        clear_errno();
        assert_eq!((open(c"/system/fonts".as_ptr(), 0), errno()), (-1, ENOENT));
        assert_eq!((open(c"/system/etc/other.xml".as_ptr(), 0), errno()), (-1, ENOENT));
        assert_eq!((open(c"".as_ptr(), 0), errno()), (-1, ENOENT));
    }
    std::fs::remove_dir_all(&dir).unwrap();
}
