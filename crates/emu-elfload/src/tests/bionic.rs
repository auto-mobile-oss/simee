//! Android's C library as a library's compiled code sees it: by name, with Android's structures and numbers. While the
//! arguments fit the registers, a Rust function type calls as Android's compiler does.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::sync::atomic::{AtomicU32, Ordering};

use crate::bionic::{find, set_errno, users};
use crate::quad;
use crate::sys::TimeSpec;

/// The function of that name. `F` is what Android's headers say it is.
fn named<F: Copy>(name: &CStr) -> F {
    let at = find(name).unwrap_or_else(|| panic!("{name:?} isn't there"));
    assert_eq!(size_of::<F>(), size_of_val(&at));
    // SAFETY: `f!` below asks for function pointers alone, which are as large as an address.
    unsafe { std::mem::transmute_copy(&at) }
}

macro_rules! f {
    ($name:literal, fn($($t:ty),*) $(-> $r:ty)?) => { named::<unsafe extern "C" fn($($t),*) $(-> $r)?>($name) };
}

fn errno() -> c_int {
    // SAFETY: `__errno` answers the address of this thread's.
    unsafe { *f!(c"__errno", fn() -> *const c_int)() }
}

/// A buffer as a string.
fn text(b: &[u8]) -> &str {
    CStr::from_bytes_until_nul(b).unwrap().to_str().unwrap()
}

type Snprintf<A, B, C> = unsafe extern "C" fn(*mut u8, usize, *const c_char, A, B, C) -> c_int;

/// What `snprintf` makes of three arguments, and what it answers.
fn printed<A, B, C>(format: &CStr, a: A, b: B, c: C) -> (String, c_int) {
    let mut to = [0xaau8; 200];
    // SAFETY: `snprintf`, and the tests below give what their formats ask for.
    let n = unsafe {
        std::mem::transmute::<u64, Snprintf<A, B, C>>(find(c"snprintf").unwrap())(to.as_mut_ptr(), 200, format.as_ptr(), a, b, c)
    };
    (text(&to).into(), n)
}

#[test]
fn printf_takes_androids_arguments() {
    let said = |r: (String, c_int)| {
        assert_eq!(r.0.len() as c_int, r.1);
        r.0
    };
    assert_eq!(said(printed(c"%d %s %5.2f%%", -7i32, c"seven".as_ptr(), 2.345f64)), "-7 seven  2.35%");
    assert_eq!(said(printed(c"%hhd %hu %lx", 0x1ffi32, 0x1_ffffi32, u64::MAX)), "-1 65535 ffffffffffffffff");
    assert_eq!(said(printed(c"[%-*d|%c]", 5i32, 42i32, 66u32)), "[42   |B]");
    assert_eq!(said(printed(c"%c%ls%08.3e", 65u32, [0x20acu32, 0].as_ptr(), 1234.5f64)), "A€1.234e+03");
    // Two more than the registers hold: they are on the stack, eight bytes each on both sides here.
    let mut to = [0u8; 200];
    // SAFETY: seven whole numbers.
    unsafe {
        f!(c"snprintf", fn(*mut u8, usize, *const c_char, u64, u64, u64, u64, u64, u64, u64) -> c_int)(
            to.as_mut_ptr(),
            200,
            c"%lu %lu %lu %lu %lu %lu %lu".as_ptr(),
            1,
            2,
            3,
            4,
            5,
            6,
            7,
        )
    };
    assert_eq!(text(&to), "1 2 3 4 5 6 7");
    // Cut off, and nothing at all.
    // SAFETY: a buffer of ten bytes, of which four are given, and one of none.
    unsafe {
        let cut = f!(c"snprintf", fn(*mut u8, usize, *const c_char, u64) -> c_int);
        assert_eq!((cut(to.as_mut_ptr(), 4, c"%lu".as_ptr(), 123_456), text(&to)), (6, "123"));
        assert_eq!(cut(std::ptr::null_mut(), 0, c"%lu".as_ptr(), 123_456), 6);
    }
    // What a wide character isn't says so, with Android's number.
    let (before, n) = printed(c"ab%ls", [0x11_0000u32, 0].as_ptr(), 0u64, 0u64);
    assert_eq!((before.as_str(), n, errno()), ("ab", -1, 84));
}

#[test]
fn wide_printf_answers_an_error_when_there_is_no_room() {
    let swprintf = f!(c"swprintf", fn(*mut u32, usize, *const u32, *const c_char, u64) -> c_int);
    let format: Vec<u32> = "%s%lu\0".chars().map(u32::from).collect();
    let mut to = [0u32; 8];
    // SAFETY: a buffer of eight characters, and what the format asks for.
    unsafe {
        assert_eq!(swprintf(to.as_mut_ptr(), 8, format.as_ptr(), c"é€".as_ptr(), 12), 4);
        assert_eq!(to[..5], [0xe9, 0x20ac, 0x31, 0x32, 0]);
        assert_eq!((swprintf(to.as_mut_ptr(), 4, format.as_ptr(), c"é€".as_ptr(), 12), errno()), (-1, 75));
    }
}

#[test]
fn scanf_reads_a_long_double() {
    let sscanf = f!(c"sscanf", fn(*const c_char, *const c_char, *mut c_int, *mut u128, *mut u8) -> c_int);
    let (mut n, mut q, mut word) = (0, 0u128, [0u8; 8]);
    // SAFETY: a place for each.
    let found = unsafe { sscanf(c"12 -0.5 xyz".as_ptr(), c"%d %Lf %7[x-z]".as_ptr(), &mut n, &mut q, word.as_mut_ptr()) };
    assert_eq!((found, n, q, text(&word)), (3, 12, quad::of(-0.5), "xyz"));
    // SAFETY: as above.
    assert_eq!(unsafe { sscanf(c"12 z".as_ptr(), c"%d %Lf %7s".as_ptr(), &mut n, &mut q, word.as_mut_ptr()) }, 1);
    // SAFETY: as above.
    assert_eq!(unsafe { sscanf(c"".as_ptr(), c"%d".as_ptr(), &mut n, &mut q, word.as_mut_ptr()) }, -1);
}

#[test]
fn numbers_leave_errno_as_android_does() {
    let strtol = f!(c"strtol", fn(*const c_char, *mut *const c_char, c_int) -> i64);
    let set = |e| {
        // SAFETY: this thread's.
        unsafe { *f!(c"__errno", fn() -> *mut c_int)() = e }
    };
    // SAFETY: strings, and no place for the end.
    let read = |s: &CStr, base| unsafe { (strtol(s.as_ptr(), std::ptr::null_mut(), base), errno()) };
    set(5);
    assert_eq!((read(c"x", 10), read(c"-0x1f", 0)), ((0, 5), (-31, 5)));
    assert_eq!((read(c"9999999999999999999", 10), read(c"1", 99)), ((i64::MAX, 34), (0, 22)));
}

#[test]
fn files_are_androids() {
    let dir = std::env::temp_dir().join(format!("simee-bionic-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let c = |s: &std::path::Path| CString::new(s.to_str().unwrap()).unwrap();
    let file = c(&dir.join("a"));
    // SAFETY: strings, and structures of Android's sizes.
    unsafe {
        let open = f!(c"open", fn(*const c_char, c_int, u32) -> c_int);
        // O_CREAT, O_EXCL, O_CLOEXEC and O_WRONLY.
        let fd = open(file.as_ptr(), 0x40 | 0x80 | 0x8_0000 | 1, 0o640);
        assert!(fd >= 0);
        assert_eq!(f!(c"write", fn(c_int, *const u8, usize) -> i64)(fd, b"hello".as_ptr(), 5), 5);
        let mut s = [0u64; 16];
        assert_eq!(f!(c"fstat", fn(c_int, *mut u64) -> c_int)(fd, s.as_mut_ptr()), 0);
        // The mode and the number of links share a word; the size is the seventh.
        assert_eq!((s[2] as u32 & 0o777, s[2] >> 32, s[6]), (0o640, 1, 5));
        assert_eq!((open(file.as_ptr(), 0x40 | 0x80, 0), errno()), (-1, 17));
        f!(c"close", fn(c_int) -> c_int)(fd);
        let openat = f!(c"openat", fn(c_int, *const c_char, c_int, u32) -> c_int);
        let back = openat(-100, file.as_ptr(), 0, 0);
        assert!(back >= 0);
        // SEEK_DATA is Android's 3.
        assert_eq!(f!(c"lseek", fn(c_int, i64, c_int) -> i64)(back, 0, 3), 0);
        f!(c"close", fn(c_int) -> c_int)(back);

        let d = f!(c"opendir", fn(*const c_char) -> *mut c_void)(c(&dir).as_ptr());
        let mut names = Vec::new();
        loop {
            let e = f!(c"readdir", fn(*mut c_void) -> *const u8)(d);
            if e.is_null() {
                break;
            }
            names.push((*e.add(18), CStr::from_ptr(e.add(19).cast()).to_str().unwrap().to_owned()));
        }
        names.sort();
        assert_eq!(names, [(4, ".".into()), (4, "..".into()), (8, "a".into())]);
        assert_eq!(f!(c"closedir", fn(*mut c_void) -> c_int)(d), 0);
        assert_eq!((f!(c"rmdir", fn(*const c_char) -> c_int)(c(&dir).as_ptr()), errno()), (-1, 39));
        assert_eq!(f!(c"unlinkat", fn(c_int, *const c_char, c_int) -> c_int)(-100, file.as_ptr(), 0), 0);
        assert_eq!(f!(c"unlinkat", fn(c_int, *const c_char, c_int) -> c_int)(-100, c(&dir).as_ptr(), 0x200), 0);
    }
}

#[test]
fn text_is_read_and_written_in_pieces() {
    // SAFETY: buffers with the sizes given, and no state of the caller's.
    unsafe {
        let mbsrtowcs = f!(c"mbsrtowcs", fn(*mut u32, *mut *const c_char, usize, *mut c_void) -> usize);
        let mut from = c"a€".as_ptr();
        let mut wide = [9u32; 4];
        assert_eq!(mbsrtowcs(std::ptr::null_mut(), &mut from, 0, std::ptr::null_mut()), 2);
        assert_eq!((mbsrtowcs(wide.as_mut_ptr(), &mut from, 4, std::ptr::null_mut()), wide, from.is_null()), (2, [97, 0x20ac, 0, 9], true));
        let wcsrtombs = f!(c"wcsrtombs", fn(*mut u8, *mut *const u32, usize, *mut c_void) -> usize);
        let (mut from, mut bytes) = (wide.as_ptr(), [9u8; 8]);
        // There is no room for all of the second.
        assert_eq!((wcsrtombs(bytes.as_mut_ptr(), &mut from, 3, std::ptr::null_mut()), bytes[1]), (1, 9));
        assert_eq!(from, &raw const wide[1]);
        assert_eq!((wcsrtombs(bytes.as_mut_ptr(), &mut from, 8, std::ptr::null_mut()), from.is_null()), (3, true));
        assert_eq!(text(&bytes), "€");
        let mbrtowc = f!(c"mbrtowc", fn(*mut u32, *const u8, usize, *mut c_void) -> usize);
        assert_eq!((mbrtowc(&mut wide[0], b"\xff".as_ptr(), 1, std::ptr::null_mut()), errno()), (usize::MAX, 84));
        // A locale is Android's own, and its functions are given it.
        let l = f!(c"newlocale", fn(c_int, *const c_char, *mut c_void) -> *mut c_void)(0x1fff, c"C".as_ptr(), std::ptr::null_mut());
        assert_ne!(f!(c"iswalpha_l", fn(u32, *mut c_void) -> c_int)(0xe9, l), 0);
        let most = f!(c"__ctype_get_mb_cur_max", fn() -> usize);
        let before = f!(c"uselocale", fn(*mut c_void) -> *mut c_void)(l);
        assert_eq!((most(), f!(c"uselocale", fn(*mut c_void) -> *mut c_void)(before), most()), (1, l, 4));
        f!(c"freelocale", fn(*mut c_void))(l);
    }
}

/// Room for one of Android's thread objects, as compiled code has it: zeros, aligned to four bytes.
#[repr(C, align(8))]
struct Object([u32; 15]);
struct Shared(Object, std::cell::Cell<u32>);
// SAFETY: the test's own mutex guards the count.
unsafe impl Sync for Shared {}

#[test]
fn a_mutex_needs_no_call_to_start() {
    for aligned in [0, 1] {
        let s = Shared(Object([0; 15]), std::cell::Cell::new(0));
        std::thread::scope(|t| {
            for _ in 0..8 {
                t.spawn(|| {
                    let s = &s;
                    let m = (&raw const s.0.0[aligned]).cast_mut().cast();
                    for _ in 0..2000 {
                        // SAFETY: an object of Android's size.
                        unsafe {
                            assert_eq!(f!(c"pthread_mutex_lock", fn(*mut c_void) -> c_int)(m), 0);
                            s.1.set(s.1.get() + 1);
                            assert_eq!(f!(c"pthread_mutex_unlock", fn(*mut c_void) -> c_int)(m), 0);
                        }
                    }
                });
            }
        });
        assert_eq!(s.1.get(), 16000);
    }
}

#[test]
fn a_condition_ends_at_its_time() {
    let (mut m, mut c, mut a) = (Object([0; 15]), Object([0; 15]), 0i64);
    let [m, c] = [&raw mut m.0, &raw mut c.0].map(<*mut _>::cast::<c_void>);
    // SAFETY: objects of Android's sizes.
    unsafe {
        f!(c"pthread_condattr_setclock", fn(*mut i64, c_int) -> c_int)(&mut a, 1);
        f!(c"pthread_cond_init", fn(*mut c_void, *const i64) -> c_int)(c, &a);
        let mut until = TimeSpec::default();
        f!(c"clock_gettime", fn(c_int, *mut TimeSpec) -> c_int)(1, &mut until);
        until.nanoseconds += 20_000_000;
        if until.nanoseconds >= 1_000_000_000 {
            until = TimeSpec { seconds: until.seconds + 1, nanoseconds: until.nanoseconds - 1_000_000_000 };
        }
        f!(c"pthread_mutex_lock", fn(*mut c_void) -> c_int)(m);
        // ETIMEDOUT is Android's 110, now and when the time is past.
        for _ in 0..2 {
            assert_eq!(f!(c"pthread_cond_timedwait", fn(*mut c_void, *mut c_void, *const TimeSpec) -> c_int)(c, m, &until), 110);
        }
        // It is held: EBUSY, and it can't be destroyed.
        assert_eq!(f!(c"pthread_mutex_trylock", fn(*mut c_void) -> c_int)(m), 16);
        assert_eq!(f!(c"pthread_mutex_unlock", fn(*mut c_void) -> c_int)(m), 0);
        assert_eq!(f!(c"pthread_mutex_destroy", fn(*mut c_void) -> c_int)(m), 0);
        assert_eq!(f!(c"pthread_cond_destroy", fn(*mut c_void) -> c_int)(c), 0);
    }
}

#[test]
fn a_futex_wakes_as_many_as_asked() {
    let syscall = f!(c"syscall", fn(i64, *const AtomicU32, c_int, u32, *const TimeSpec, u64, u32) -> i64);
    let word = AtomicU32::new(7);
    let none = std::ptr::null();
    // SAFETY: futexes on a word of this test's.
    unsafe {
        assert_eq!((syscall(98, &word, 128, 8, none, 0, 0), errno()), (-1, 11));
        let short = TimeSpec { seconds: 0, nanoseconds: 1_000_000 };
        assert_eq!((syscall(98, &word, 128, 7, &short, 0, 0), errno()), (-1, 110));
        let never = TimeSpec { seconds: -1, nanoseconds: 0 };
        assert_eq!((syscall(98, &word, 128, 7, &never, 0, 0), errno()), (-1, 22));
    }
    let woken = AtomicU32::new(0);
    std::thread::scope(|t| {
        for _ in 0..3 {
            t.spawn(|| {
                // SAFETY: as above.
                assert_eq!(unsafe { syscall(98, &word, 128, 7, std::ptr::null(), 0, 0) }, 0);
                woken.fetch_add(1, Ordering::SeqCst);
            });
        }
        let mut done = 0;
        while done < 3 {
            // SAFETY: as above.
            let n = unsafe { syscall(98, &word, 129, 1, none, 0, 0) };
            assert!(n <= 1);
            done += n;
            std::thread::yield_now();
        }
    });
    assert_eq!(woken.load(Ordering::SeqCst), 3);
}

#[test]
fn what_is_not_listed_is_missing() {
    assert_eq!((find(c"fork"), find(c"system"), find(c"")), (None, None, None));
    assert_eq!(find(c"stderr").is_some(), find(c"__sF").is_some());
}

#[test]
fn text_and_numbers_are_as_the_headers_say() {
    let (a, b) = (c"one,two;three", c",;");
    let mut to = [0u8; 32];
    // SAFETY: strings that end, and room for what is written.
    unsafe {
        assert_eq!(f!(c"strcspn", fn(*const c_char, *const c_char) -> usize)(a.as_ptr(), b.as_ptr()), 3);
        assert_eq!(f!(c"strcasecmp", fn(*const c_char, *const c_char) -> c_int)(c"ABC".as_ptr(), c"abc".as_ptr()), 0);
        f!(c"__strcpy_chk", fn(*mut u8, *const c_char, usize) -> *mut u8)(to.as_mut_ptr(), c"one".as_ptr(), 32);
        f!(c"__strcat_chk", fn(*mut u8, *const c_char, usize) -> *mut u8)(to.as_mut_ptr(), c"two".as_ptr(), 7);
        assert_eq!(text(&to), "onetwo");
        assert_eq!(f!(c"__strlen_chk", fn(*const u8, usize) -> usize)(to.as_ptr(), 7), 6);
        f!(c"__memset_chk", fn(*mut u8, c_int, usize, usize) -> *mut u8)(to.as_mut_ptr(), 0x41, 2, 2);
        assert_eq!(text(&to), "AAetwo");
        let is = |name: &CStr, c: c_int| named::<unsafe extern "C" fn(c_int) -> c_int>(name)(c);
        assert_eq!((is(c"isspace", 11), is(c"isspace", -1), is(c"isxdigit", 'g' as c_int), is(c"isalpha", 0xe9)), (1, 0, 0, 0));
        assert_eq!((is(c"toupper", 'z' as c_int), is(c"tolower", 'Z' as c_int), is(c"toupper", -1)), ('Z' as c_int, 'z' as c_int, -1));
        assert_eq!(f!(c"log2", fn(f64) -> f64)(8.0), 3.0);
        assert_eq!(f!(c"powf", fn(f32, f32) -> f32)(2.0, 10.0), 1024.0);
        extern "C" fn order(a: *const c_void, b: *const c_void) -> c_int {
            // SAFETY: elements of the array below.
            let (a, b) = unsafe { (*a.cast::<i32>(), *b.cast::<i32>()) };
            a.cmp(&b) as c_int
        }
        let mut n = [3, 1, 2];
        f!(c"qsort", fn(*mut i32, usize, usize, extern "C" fn(*const c_void, *const c_void) -> c_int))(n.as_mut_ptr(), 3, 4, order);
        assert_eq!(n, [1, 2, 3]);
        let mut now = [0i64; 2];
        assert_eq!(f!(c"gettimeofday", fn(*mut [i64; 2], *mut c_void) -> c_int)(&mut now, std::ptr::null_mut()), 0);
        assert!(now[0] > 1_700_000_000 && (0..1_000_000).contains(&now[1]), "{now:?}");
    }
}

#[test]
fn what_a_library_only_tries_is_refused_as_a_kernel_does() {
    // SAFETY: no memory is named, and a file that is this test's own.
    unsafe {
        let madvise = f!(c"madvise", fn(*mut c_void, usize, c_int) -> c_int);
        for advice in [-1, 18] {
            set_errno(0);
            assert_eq!((madvise(std::ptr::null_mut(), 0, advice), errno()), (-1, 22), "EINVAL to {advice}");
        }
        let mut features = 0;
        // F2FS_IOC_GET_FEATURES
        let ioctl = f!(c"ioctl", fn(c_int, u32, *mut c_int) -> c_int);
        assert_eq!((ioctl(0, 0x8004_f50c, &raw mut features), errno(), features), (-1, 25, 0), "ENOTTY");
        let sysconf = f!(c"sysconf", fn(c_int) -> i64);
        assert_eq!([0x09, 0x26, 0x47, 0x48, 0x4c, 0x64].map(|n| sysconf(n)), [2048, 1024, 1024, 1024, 16384, 200_809]);
    }
}

#[test]
fn a_file_is_mapped_locked_and_set_with_androids_numbers() {
    let path = std::env::temp_dir().join(format!("simee-elfload-maps-{}", std::process::id()));
    let name = CString::new(path.to_str().unwrap()).unwrap();
    type Fcntl = unsafe extern "C" fn(c_int, c_int, *mut c_void) -> c_int;
    let number = |n: usize| std::ptr::without_provenance_mut::<c_void>(n);
    // SAFETY: a file of this test's own, and structures of Android's layout.
    unsafe {
        // O_RDWR | O_CREAT | O_TRUNC
        let file = f!(c"open", fn(*const c_char, c_int, c_int) -> c_int)(name.as_ptr(), 0x242, 0o600);
        assert!(file >= 0);
        std::fs::remove_file(&path).unwrap();
        assert_eq!(f!(c"pwrite64", fn(c_int, *const u8, usize, i64) -> i64)(file, b"hello".as_ptr(), 5, 2), 5);
        type Map = unsafe extern "C" fn(*mut c_void, usize, c_int, c_int, c_int, i64) -> *mut u8;
        let map: Map = named(c"mmap");
        let none = std::ptr::null_mut();
        let at = map(none, 7, 1, 1, file, 0);
        assert_eq!(std::slice::from_raw_parts(at, 7), b"\0\0hello");
        assert_eq!(f!(c"munmap", fn(*mut u8, usize) -> c_int)(at, 7), 0);
        // MAP_PRIVATE | MAP_ANONYMOUS | MAP_NORESERVE | MAP_STACK, and no such file
        let room = map(none, 0x8000, 3, 0x2_4022, 99, 0);
        assert_eq!((*room, *room.add(0x7fff)), (0, 0));
        assert_eq!(f!(c"mprotect", fn(*mut u8, usize, c_int) -> c_int)(room, 0x4000, 1), 0);
        assert_eq!((map(none, 7, 1, 1, 99, 0).addr(), errno()), (usize::MAX, 9), "MAP_FAILED, EBADF");
        assert_eq!((f!(c"mremap", fn(*mut u8, usize, usize, c_int) -> *mut u8)(room, 1, 2, 1).addr(), errno()), (usize::MAX, 12));

        let fcntl: Fcntl = named(c"fcntl");
        // F_SETFL to O_APPEND | O_NONBLOCK, F_GETFL
        assert_eq!((fcntl(file, 4, number(0xc00)), fcntl(file, 3, none)), (0, 0xc02));
        // F_WRLCK of bytes 1 to 3; what it asks about, F_GETLK, isn't in its own way: F_UNLCK.
        let mut l = [1u64, 1, 3, 0];
        assert_eq!(fcntl(file, 6, l.as_mut_ptr().cast()), 0);
        assert_eq!(fcntl(file, 5, l.as_mut_ptr().cast()), 0);
        assert_eq!(l[0] as u16, 2);
        // F_DUPFD_CLOEXEC, F_GETFD
        let other = fcntl(file, 1030, number(50));
        assert!(other >= 50 && fcntl(other, 1, none) == 1);

        let mut ends = [0 as c_int; 2];
        assert_eq!(f!(c"pipe", fn(*mut c_int) -> c_int)(ends.as_mut_ptr()), 0);
        assert_eq!(sys_write(ends[1]), 1);
        // POLLIN | POLLRDNORM of one end, POLLOUT | POLLWRNORM of the other, and a file that isn't open
        let mut files = [(ends[0], 0x41i16, 0i16), (ends[1], 0x104, 0), (999, 1, 0)];
        assert_eq!(f!(c"poll", fn(*mut (c_int, i16, i16), u32, c_int) -> c_int)(files.as_mut_ptr(), 3, 0), 3);
        assert_eq!(files.map(|f| f.2), [0x41, 0x104, 0x20]);
        for f in [file, other, ends[0], ends[1]] {
            f!(c"close", fn(c_int) -> c_int)(f);
        }
    }
}

#[test]
fn a_write_past_a_buffer_ends_the_run() {
    if super::mac::ends("bionic::a_write_past_a_buffer_ends_the_run", "FORTIFY: strcat: 7 bytes for a buffer of 6") {
        let mut to = *b"one\0\0\0\0\0";
        // SAFETY: the buffer is larger than it says.
        unsafe { f!(c"__strcat_chk", fn(*mut u8, *const c_char, usize) -> *mut u8)(to.as_mut_ptr(), c"two".as_ptr(), 6) };
    }
}

#[test]
fn memory_is_not_both_written_and_run() {
    if super::mac::ends("bionic::memory_is_not_both_written_and_run", "mmap") {
        type Map = unsafe extern "C" fn(*mut c_void, usize, c_int, c_int, c_int, i64) -> *mut u8;
        // SAFETY: a new mapping. PROT_READ | PROT_WRITE | PROT_EXEC, MAP_PRIVATE | MAP_ANONYMOUS
        unsafe { named::<Map>(c"mmap")(std::ptr::null_mut(), 0x4000, 7, 0x22, -1, 0) };
    }
}

fn sys_write(file: c_int) -> isize {
    // SAFETY: one byte.
    unsafe { f!(c"write", fn(c_int, *const u8, usize) -> isize)(file, b"x".as_ptr(), 1) }
}

#[test]
fn users_and_groups_are_androids() {
    for (id, name) in [(0, "root"), (1000, "system"), (3003, "inet"), (10_000, "u0_a0"), (1_010_123, "u10_a123"), (19_999, "u0_a9999")] {
        assert_eq!((users::name(id).as_deref(), users::id(name)), (Some(name), Some(id)));
    }
    for id in [20, 501, 9000, 20_000, 99_999, 100_000] {
        assert_eq!(users::name(id), None, "{id}");
    }
    for name in ["", "u", "someone", "u0_a", "u_a1", "u0_a01", "u0_a10000", "u+0_a1", "u42950_a1", "u99999999999_a1", "u0_a4294967295"] {
        assert_eq!(users::id(name), None, "{name}");
    }

    type ById = unsafe extern "C" fn(u32, *mut users::User, *mut c_char, usize, *mut *mut users::User) -> c_int;
    let by_id: ById = named(c"getpwuid_r");
    let mut to = std::mem::MaybeUninit::<users::User>::uninit();
    let mut room = [1 as c_char; 32];
    // SAFETY: room for the structure and its texts, and pointers that a call has just written.
    unsafe {
        let mut found = std::ptr::dangling_mut();
        assert_eq!((by_id(501, to.as_mut_ptr(), room.as_mut_ptr(), 32, &raw mut found), found.is_null()), (0, true));
        // "u0_a7", "/data" and "/bin/sh" with their ends take 20 bytes.
        found = std::ptr::dangling_mut();
        assert_eq!((by_id(10_007, to.as_mut_ptr(), room.as_mut_ptr(), 19, &raw mut found), found.is_null()), (34, true), "ERANGE");
        assert!(room.iter().all(|c| *c == 1), "nothing is written");
        assert_eq!((by_id(10_007, to.as_mut_ptr(), room.as_mut_ptr(), 20, &raw mut found), found), (0, to.as_mut_ptr()));
        let words = found.cast::<*const c_char>();
        let text = |i: usize| CStr::from_ptr(*words.add(i)).to_str().unwrap();
        assert_eq!((text(0), text(4), text(5)), ("u0_a7", "/data", "/bin/sh"));
        assert_eq!(*words.add(2).cast::<[u32; 2]>(), [10_007; 2]);
        assert_eq!(room[20], 1);

        let group = f!(c"getgrnam", fn(*const c_char) -> *const *const c_char)(c"inet".as_ptr());
        assert_eq!((CStr::from_ptr(*group), *group.add(2).cast::<u32>()), (c"inet", 3003));
        let members = (*group.add(3)).cast::<*const c_char>();
        assert_eq!((CStr::from_ptr(*members), (*members.add(1)).is_null()), (c"inet", true));
        set_errno(0);
        assert!(f!(c"getpwnam", fn(*const c_char) -> *mut c_void)(c"nobody here".as_ptr()).is_null());
        assert_eq!(errno(), 2, "ENOENT");
    }
}

#[test]
fn a_files_attributes_have_androids_numbers() {
    let path = std::env::temp_dir().join(format!("simee-elfload-attributes-{}", std::process::id()));
    std::fs::write(&path, b"").unwrap();
    let link = path.with_extension("link");
    let _ = std::fs::remove_file(&link);
    std::os::unix::fs::symlink(&path, &link).unwrap();
    let [file, link_name] = [&path, &link].map(|p| CString::new(p.to_str().unwrap()).unwrap());
    let mut to = [0u8; 8];
    // SAFETY: files of this test's own, and room as large as is said.
    unsafe {
        let set = f!(c"lsetxattr", fn(*const c_char, *const c_char, *const u8, usize, c_int) -> c_int);
        let get = f!(c"getxattr", fn(*const c_char, *const c_char, *mut u8, usize) -> isize);
        let of_link = f!(c"lgetxattr", fn(*const c_char, *const c_char, *mut u8, usize) -> isize);
        // XATTR_CREATE, twice, then XATTR_REPLACE
        assert_eq!(set(file.as_ptr(), c"user.a".as_ptr(), b"one".as_ptr(), 3, 1), 0);
        assert_eq!((set(file.as_ptr(), c"user.a".as_ptr(), b"one".as_ptr(), 3, 1), errno()), (-1, 17), "EEXIST");
        assert_eq!(set(file.as_ptr(), c"user.a".as_ptr(), b"three".as_ptr(), 5, 2), 0);
        assert_eq!((set(file.as_ptr(), c"user.a".as_ptr(), b"".as_ptr(), 0, 4), errno()), (-1, 22), "EINVAL");
        assert_eq!((get(link_name.as_ptr(), c"user.a".as_ptr(), to.as_mut_ptr(), 8), &to[..5]), (5, &b"three"[..]));
        assert_eq!((of_link(link_name.as_ptr(), c"user.a".as_ptr(), to.as_mut_ptr(), 8), errno()), (-1, 61), "ENODATA");
        let mut names = [0u8; 256];
        let list = f!(c"llistxattr", fn(*const c_char, *mut u8, usize) -> isize);
        let n = list(file.as_ptr(), names.as_mut_ptr(), 256);
        assert!(names[..n as usize].split(|b| *b == 0).any(|n| n == b"user.a"));
    }
    // SAFETY: room for the structure, and the file of this test.
    unsafe {
        let mut fs = [0u64; 15];
        assert_eq!(f!(c"statfs", fn(*const c_char, *mut u64) -> c_int)(file.as_ptr(), fs.as_mut_ptr()), 0);
        let [kind, block, blocks, free, ..] = fs;
        assert!(kind == 0xef53 && block >= 512 && free <= blocks && fs[8] == 255, "{fs:?}");
        assert_eq!((f!(c"statfs", fn(*const c_char, *mut u64) -> c_int)(c"/sys/fs/selinux".as_ptr(), fs.as_mut_ptr()), errno()), (-1, 2));
    }
    std::fs::remove_file(&link).unwrap();
    std::fs::remove_file(&path).unwrap();
}
