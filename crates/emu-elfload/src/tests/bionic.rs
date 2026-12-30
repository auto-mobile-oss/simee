//! Android's C library as a library's compiled code sees it: by name, with Android's structures and numbers. While the
//! arguments fit the registers, a Rust function type calls as Android's compiler does.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use crate::bionic::signals::{Action, Stack};
use crate::bionic::{find, set_errno, users};
use crate::quad;
use crate::sys::{self, TimeSpec};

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

        // From the folder the process is in, which Android's -100 names.
        let (sub, moved) = (c(&dir.join("sub")), c(&dir.join("moved")));
        assert_eq!(f!(c"mkdirat", fn(c_int, *const c_char, u32) -> c_int)(-100, sub.as_ptr(), 0o700), 0);
        assert_eq!(f!(c"renameat", fn(c_int, *const c_char, c_int, *const c_char) -> c_int)(-100, sub.as_ptr(), -100, moved.as_ptr()), 0);
        assert_eq!(f!(c"rmdir", fn(*const c_char) -> c_int)(moved.as_ptr()), 0);
        assert_eq!(
            f!(c"linkat", fn(c_int, *const c_char, c_int, *const c_char, c_int) -> c_int)(-100, file.as_ptr(), -100, sub.as_ptr(), 0),
            0
        );
        let unlink = f!(c"unlink", fn(*const c_char) -> c_int);
        assert_eq!(unlink(sub.as_ptr()), 0);
        let mkfifo = f!(c"mkfifo", fn(*const c_char, u32) -> c_int);
        assert_eq!((mkfifo(sub.as_ptr(), 0o600), mkfifo(sub.as_ptr(), 0o600), errno()), (0, -1, 17));
        assert_eq!(f!(c"stat", fn(*const c_char, *mut u64) -> c_int)(sub.as_ptr(), s.as_mut_ptr()), 0);
        assert_eq!((s[2] as u32, unlink(sub.as_ptr())), (0o010_600, 0), "a pipe with a name");
        assert_eq!(f!(c"utime", fn(*const c_char, *const [i64; 2]) -> c_int)(file.as_ptr(), &[1000, 2000]), 0);
        assert_eq!(f!(c"stat", fn(*const c_char, *mut u64) -> c_int)(file.as_ptr(), s.as_mut_ptr()), 0);
        assert_eq!((s[9], s[11]), (1000, 2000));
        let mut to = [0u8; 8];
        let readlinkat = f!(c"readlinkat", fn(c_int, *const c_char, *mut u8, usize) -> isize);
        assert_eq!((readlinkat(-100, file.as_ptr(), to.as_mut_ptr(), 8), errno()), (-1, 22));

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
fn proc_tells_of_the_phone_and_the_process() {
    let read = |path: &CStr| {
        let mut all = Vec::new();
        // SAFETY: strings, and a buffer with its size.
        unsafe {
            let f = f!(c"fopen", fn(*const c_char, *const c_char) -> *mut c_void)(path.as_ptr(), c"re".as_ptr());
            assert!(!f.is_null(), "{path:?}");
            let mut line = [0u8; 4096];
            while !f!(c"fgets", fn(*mut u8, c_int, *mut c_void) -> *mut u8)(line.as_mut_ptr(), 4096, f).is_null() {
                all.push(text(&line).to_owned());
            }
            f!(c"fclose", fn(*mut c_void) -> c_int)(f);
        }
        all
    };
    assert_eq!(read(c"/proc/meminfo")[0], "MemTotal:        8388608 kB\n");
    // This function's code can be run and not written, and is in one mapping.
    let code = text as *const () as usize;
    let maps = read(&CString::new(format!("/proc/{}/maps", std::process::id())).unwrap());
    let here: Vec<_> = maps
        .iter()
        .filter(|l| {
            let (start, end) = l.split_once(' ').unwrap().0.split_once('-').unwrap();
            (usize::from_str_radix(start, 16).unwrap()..usize::from_str_radix(end, 16).unwrap()).contains(&code)
        })
        .collect();
    assert_eq!((here.len(), here[0].split(' ').nth(1).unwrap()), (1, "r-xp"));
    let sizes = read(c"/proc/self/smaps");
    assert!(
        sizes.iter().any(|l| l == "KernelPageSize:       16 kB\n")
            && sizes.iter().any(|l| l.starts_with("Rss: ") && !l.ends_with(" 0 kB\n"))
    );
    // SAFETY: strings.
    unsafe {
        let open = f!(c"open", fn(*const c_char, c_int, u32) -> c_int);
        assert_eq!((open(c"/proc/1/maps".as_ptr(), 0, 0), errno()), (-1, 2));
        assert_eq!((open(c"/proc/meminfo".as_ptr(), 1, 0), errno()), (-1, 2));
    }
}

#[test]
fn rounding_has_androids_numbers() {
    // SAFETY: they take whole numbers, and the last call puts back what was.
    unsafe {
        let (get, set) = (f!(c"fegetround", fn() -> c_int), f!(c"fesetround", fn(c_int) -> c_int));
        let third = |n: c_int| {
            assert_eq!((set(n), get()), (0, n));
            std::hint::black_box(-1f64) / std::hint::black_box(3f64)
        };
        let (near, up, down, zero) = (third(0), third(1), third(2), third(3));
        assert_eq!((up > down, zero, set(0), set(4)), (true, up, 0, -1));
        assert!(near == up || near == down);
        f!(c"feclearexcept", fn(c_int) -> c_int)(0x1f);
        std::hint::black_box(std::hint::black_box(1f64) / std::hint::black_box(0f64));
        // FE_DIVBYZERO.
        assert_eq!(f!(c"fetestexcept", fn(c_int) -> c_int)(0x1f), 2);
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
        // With bits, until a time: of the clock since the start, and of the wall's.
        assert_eq!((syscall(98, &word, 137, 7, &short, 0, 0), errno()), (-1, 22));
        let gettime = f!(c"clock_gettime", fn(c_int, *mut TimeSpec) -> c_int);
        for (clock, operation) in [(1, 137), (0, 137 | 256)] {
            assert_eq!((syscall(98, &word, operation, 7, &short, 0, 1), errno()), (-1, 110));
            let mut until = TimeSpec::default();
            assert_eq!(gettime(clock, &mut until), 0);
            until.seconds += 1;
            let began = std::time::Instant::now();
            assert_eq!((syscall(98, &word, operation, 7, &until, 0, u32::MAX), errno()), (-1, 110));
            assert!((900..5000).contains(&began.elapsed().as_millis()), "{:?}", began.elapsed());
        }
    }
    std::thread::scope(|t| {
        // SAFETY: as above.
        t.spawn(|| assert_eq!(unsafe { syscall(98, &word, 137, 7, std::ptr::null(), 0, 6) }, 0));
        // SAFETY: as above.
        let wake = |bits| unsafe { syscall(98, &word, 138, 9, std::ptr::without_provenance(8), 0, bits) };
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert_eq!(wake(1), 0);
        while wake(2) == 0 {
            std::thread::yield_now();
        }
    });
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
    assert_eq!((find(c"popen"), find(c"system"), find(c"")), (None, None, None));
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
        type Sorted =
            unsafe extern "C" fn(*const i32, *mut *mut c_void, extern "C" fn(*const c_void, *const c_void) -> c_int) -> *mut c_void;
        let (add, find, drop) = (named::<Sorted>(c"tsearch"), named::<Sorted>(c"tfind"), named::<Sorted>(c"tdelete"));
        let mut root = std::ptr::null_mut();
        // A node starts with the element it was made for.
        let first = add(&n[1], &mut root, order).cast::<*const i32>();
        assert_eq!((*first, add(&2, &mut root, order).cast()), (&raw const n[1], first), "one like it is there");
        add(&n[2], &mut root, order);
        assert_eq!((find(&3, &mut root, order).is_null(), find(&1, &mut root, order).is_null()), (false, true));
        drop(&n[2], &mut root, order);
        assert!(find(&3, &mut root, order).is_null());
        drop(&n[1], &mut root, order);
        assert!(root.is_null(), "an empty tree");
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

#[test]
fn a_semaphore_counts() {
    #[repr(C, align(8))]
    struct Semaphore([u32; 4]);
    let mut s = Semaphore([9; 4]);
    let at = (&raw mut s).cast::<c_void>() as usize;
    // SAFETY: a semaphore of Android's size, for as long as the threads run.
    unsafe {
        let call = |name: &CStr| named::<unsafe extern "C" fn(usize) -> c_int>(name)(at);
        assert_eq!((f!(c"sem_init", fn(usize, c_int, u32) -> c_int)(at, 0, u32::MAX), errno()), (-1, 22));
        assert_eq!(f!(c"sem_init", fn(usize, c_int, u32) -> c_int)(at, 0, 1), 0);
        assert_eq!((call(c"sem_trywait"), call(c"sem_trywait"), errno()), (0, -1, 11));
        let mut now = TimeSpec::default();
        f!(c"clock_gettime", fn(c_int, *mut TimeSpec) -> c_int)(0, &mut now);
        let timed = f!(c"sem_timedwait", fn(usize, *const TimeSpec) -> c_int);
        assert_eq!((timed(at, &now), errno()), (-1, 110), "past");
        now.nanoseconds = (now.nanoseconds + 20_000_000).min(999_999_999);
        assert_eq!((timed(at, &now), errno()), (-1, 110), "soon");
        std::thread::scope(|t| {
            for _ in 0..4 {
                t.spawn(|| (0..500).for_each(|_| assert_eq!(f!(c"sem_wait", fn(usize) -> c_int)(at), 0)));
                t.spawn(|| (0..500).for_each(|_| assert_eq!(f!(c"sem_post", fn(usize) -> c_int)(at), 0)));
            }
        });
        let mut count = 9;
        assert_eq!((f!(c"sem_getvalue", fn(usize, *mut c_int) -> c_int)(at, &mut count), count), (0, 0));
    }
}

static CAME: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
/// Says what it was given, and goes on after the instruction that faulted.
unsafe extern "C" fn noted(n: c_int, info: *const c_int, context: *mut u64) {
    // SAFETY: Android's siginfo_t and ucontext_t, whose registers start at byte 184.
    unsafe {
        CAME[0].store(n as u64, Ordering::SeqCst);
        CAME[1].store(*info.add(2) as u64, Ordering::SeqCst);
        CAME[2].store(*info.add(4).cast::<u64>(), Ordering::SeqCst);
        CAME[3].store(*context.add(22), Ordering::SeqCst);
        if *info.add(2) > 0 {
            *context.add(23 + 32) += 4;
        }
    }
}

/// In a process of its own, as a signal's handler is the whole process's.
#[test]
fn signals_are_androids() {
    const ALONE: &str = "SIMEE_TEST_SIGNALS";
    if std::env::var_os(ALONE).is_none() {
        let name = std::thread::current().name().unwrap_or_default().to_owned();
        let run = std::process::Command::new(std::env::current_exe().unwrap()).args(["--exact", &name]).env(ALONE, "1").output().unwrap();
        assert!(run.status.success(), "{:?}: {}", run.status, String::from_utf8_lossy(&[run.stdout, run.stderr].concat()));
        return;
    }
    let came = || CAME.each_ref().map(|c| c.swap(0, Ordering::SeqCst));
    // SAFETY: sets, a handler and an Android `struct sigaction` of this test's, and a fault the handler steps over.
    unsafe {
        let action = f!(c"sigaction", fn(c_int, *const Action, *mut Action) -> c_int);
        let (mut set, mut old) = (0u64, Action { flags: 7, handler: 7, mask: 7, restorer: 7 });
        f!(c"sigemptyset", fn(*mut u64) -> c_int)(&mut set);
        let (add, is) = (f!(c"sigaddset", fn(*mut u64, c_int) -> c_int), f!(c"sigismember", fn(*const u64, c_int) -> c_int));
        assert_eq!((add(&mut set, 10), add(&mut set, 65), is(&set, 10), is(&set, 12)), (0, -1, 1, 0));
        // SA_SIGINFO, SA_ONSTACK and SA_RESTART.
        let new = Action { flags: 0x1800_0004, handler: noted as *const () as usize, mask: 0, restorer: 0 };
        // SIGUSR1 is 10 on Android, and 10 is SIGBUS on a Mac.
        assert_eq!((action(10, &new, &mut old), old), (0, Action::default()));
        assert_eq!((action(10, std::ptr::null(), &mut old), old), (0, new));
        assert_eq!((action(9, &new, std::ptr::null_mut()), errno()), (-1, 22), "SIGKILL");
        let raise = f!(c"raise", fn(c_int) -> c_int);
        assert_eq!(raise(10), 0);
        let [n, code, sender, _] = came();
        assert_eq!((n, code, sender as u32), (10, 0, std::process::id()));
        // Blocked until it is let through.
        let mask = f!(c"pthread_sigmask", fn(c_int, *const u64, *mut u64) -> c_int);
        assert_eq!((mask(0, &set, std::ptr::null_mut()), raise(10), came()[0]), (0, 0, 0));
        let mut had = 0;
        assert_eq!((mask(1, &set, &mut had), had & set, came()[0]), (0, set, 10));
        // A page nobody may read is SIGSEGV with SEGV_ACCERR, and one that isn't there SEGV_MAPERR.
        assert_eq!(action(11, &new, std::ptr::null_mut()), 0);
        let page = sys::map(16384, sys::NONE).unwrap() as u64;
        crate::bionic::signals::is_code(load_word as *const () as u64, load_word as *const () as u64 + 64);
        load_word(page + 8);
        assert_eq!(came(), [11, 2, page + 8, page + 8]);
        sys::munmap(page as *mut c_void, 16384);
        load_word(page + 8);
        assert_eq!(came(), [11, 1, page + 8, page + 8]);
        let stack = f!(c"sigaltstack", fn(*const Stack, *mut Stack) -> c_int);
        // The one this thread has, of someone else who frees it, stays: Rust's runtime here, ART in an app.
        let (mut theirs, mut had) = (sys::SignalStack::default(), Stack::default());
        let host = |to: &mut sys::SignalStack| sys::sigaltstack(std::ptr::null(), to);
        assert_eq!((host(&mut theirs), theirs.flags), (0, 0), "{theirs:?}");
        let given = Stack { at: page as usize, flags: 0, size: 65536 };
        assert_eq!((stack(&given, &mut had), had.at, stack(std::ptr::null(), &mut had), had), (0, theirs.at, 0, given));
        let mut now = sys::SignalStack::default();
        assert_eq!((host(&mut now), now.at), (0, theirs.at));
        let none = sys::SignalStack { at: 0, size: 32768, flags: 4 };
        assert_eq!(sys::sigaltstack(&none, std::ptr::null_mut()), 0);
        assert_eq!(
            (
                stack(&Stack { at: page as usize, flags: 0, size: 16384 }, std::ptr::null_mut()),
                stack(std::ptr::null(), &mut had),
                had.flags
            ),
            (0, 0, 0)
        );
        assert!(had.size >= 32768, "a Mac takes none so small: {had:?}");
        assert_eq!(raise(10), 0);
        assert_eq!(came()[0], 10);
        assert_eq!(sys::sigaltstack(&theirs, std::ptr::null_mut()), 0);
    }
}

#[test]
fn a_block_that_cleans_up_does_it_when_asked() {
    extern "C" fn add(n: *mut c_void) {
        // SAFETY: the number below.
        unsafe { *n.cast::<i32>() += 1 };
    }
    let (mut block, mut n) = ([0usize; 3], 0i32);
    // SAFETY: a block of three pointers, as Android's, and a number of this test's.
    unsafe {
        let push = f!(c"__pthread_cleanup_push", fn(*mut [usize; 3], extern "C" fn(*mut c_void), *mut i32));
        let pop = f!(c"__pthread_cleanup_pop", fn(*mut [usize; 3], c_int));
        for (run, now) in [(0, 0), (1, 1)] {
            push(&mut block, add, &mut n);
            pop(&mut block, run);
            assert_eq!(n, now);
        }
    }
}

/// The order is Android's: the thread's variables, its cleanup blocks, the last first, then its keys. What the blocks point
/// to is on the thread's own stack.
#[test]
fn a_thread_that_exits_runs_its_cleanup_blocks() {
    static SEEN: std::sync::Mutex<Vec<i32>> = std::sync::Mutex::new(Vec::new());
    extern "C" fn saw(n: *mut c_void) {
        // SAFETY: a number of the thread's below.
        SEEN.lock().unwrap().push(unsafe { *n.cast::<i32>() });
    }
    extern "C" fn run(key: *mut c_void) -> *mut c_void {
        let (mut blocks, n) = ([[0usize; 3]; 3], [1i32, 2, 3, 4, 5]);
        // SAFETY: numbers and blocks that outlive the thread, whose stack they are on.
        unsafe {
            let push = f!(c"__pthread_cleanup_push", fn(*mut [usize; 3], extern "C" fn(*mut c_void), *const i32));
            f!(c"pthread_setspecific", fn(u32, *const i32) -> c_int)(*key.cast::<u32>(), &n[0]);
            f!(c"__cxa_thread_atexit_impl", fn(extern "C" fn(*mut c_void), *const i32, *mut c_void) -> c_int)(saw, &n[4], key);
            push(&mut blocks[0], saw, &n[1]);
            push(&mut blocks[1], saw, &n[2]);
            push(&mut blocks[2], saw, &n[3]);
            f!(c"__pthread_cleanup_pop", fn(*mut [usize; 3], c_int))(&mut blocks[2], 0);
            f!(c"pthread_exit", fn(usize))(77);
        }
        unreachable!("the thread ended")
    }
    // SAFETY: places for a thread, a key and a result, as Android's headers declare them.
    unsafe {
        let (mut thread, mut key, mut result) = (std::ptr::null_mut::<c_void>(), 0u32, 0usize);
        assert_eq!(f!(c"pthread_key_create", fn(*mut u32, extern "C" fn(*mut c_void)) -> c_int)(&mut key, saw), 0);
        let create =
            f!(c"pthread_create", fn(*mut *mut c_void, *const c_void, extern "C" fn(*mut c_void) -> *mut c_void, *mut u32) -> c_int);
        assert_eq!(create(&mut thread, std::ptr::null(), run, &mut key), 0);
        assert_eq!(f!(c"pthread_join", fn(*mut c_void, *mut usize) -> c_int)(thread, &mut result), 0);
        assert_eq!((result, &*SEEN.lock().unwrap()), (77, &vec![5, 3, 2, 1]));
    }
}

#[test]
fn wide_text_is_copied_and_compared() {
    fn w(s: &str) -> Vec<u32> {
        s.chars().map(u32::from).chain([0]).collect()
    }
    let compared = |name: &CStr, a: &str, b: &str, n: usize| {
        // SAFETY: strings that end, and a number that the one that takes none doesn't look at.
        unsafe { named::<unsafe extern "C" fn(*const u32, *const u32, usize) -> c_int>(name)(w(a).as_ptr(), w(b).as_ptr(), n).signum() }
    };
    assert_eq!([2, 3, 9].map(|n| compared(c"wcsncmp", "abc", "abx", n)), [0, -1, -1]);
    assert_eq!((compared(c"wcsncmp", "ab", "abc", 9), compared(c"wcsncmp", "b", "a", 0)), (-1, 0));
    assert_eq!((compared(c"wcscasecmp", "\u{c9}tude", "\u{e9}TUDE", 0), compared(c"wcscasecmp", "a", "B", 0)), (0, -1));
    assert_eq!((compared(c"wcsncasecmp", "ABc", "abx", 2), compared(c"wcsncasecmp", "ABd", "abC", 3)), (0, 1));
    // SAFETY: strings that end, and buffers of the sizes said.
    unsafe {
        // `wchar_t` has no sign.
        let top = [0x8000_0000u32, 0];
        assert!(f!(c"wcsncmp", fn(*const u32, *const u32, usize) -> c_int)(top.as_ptr(), w("a").as_ptr(), 1) > 0);
        let mut to = [9u32; 5];
        assert_eq!(
            (f!(c"wcslcpy", fn(*mut u32, *const u32, usize) -> usize)(to.as_mut_ptr(), w("ab").as_ptr(), 4), to),
            (2, [97, 98, 0, 9, 9])
        );
        assert_eq!(
            (f!(c"wcslcat", fn(*mut u32, *const u32, usize) -> usize)(to.as_mut_ptr(), w("cd").as_ptr(), 4), to),
            (4, [97, 98, 99, 0, 9])
        );
        f!(c"wcsncpy", fn(*mut u32, *const u32, usize) -> *mut u32)(to.as_mut_ptr(), w("z").as_ptr(), 4);
        assert_eq!(to, [122, 0, 0, 0, 9]);
        let text = w("host art");
        let found = f!(c"wcsstr", fn(*const u32, *const u32) -> *const u32);
        assert_eq!(
            (found(text.as_ptr(), w("art").as_ptr()).offset_from(text.as_ptr()), found(text.as_ptr(), w("x").as_ptr()).is_null()),
            (5, true)
        );
        let alnum = f!(c"iswalnum", fn(u32) -> c_int);
        assert_eq!([0x37, 0xe9, 0x20].map(|c| alnum(c) != 0), [true, true, false]);
        let wide = f!(c"mbstowcs", fn(*mut u32, *const c_char, usize) -> usize);
        assert_eq!((wide(to.as_mut_ptr(), c"a\u{20ac}".as_ptr(), 5), &to[..3]), (2, &[97, 0x20ac, 0][..]));
        assert_eq!(
            (wide(std::ptr::null_mut(), c"a\u{20ac}b".as_ptr(), 0), wide(to.as_mut_ptr(), c"\xe2\x82".as_ptr(), 5)),
            (3, usize::MAX)
        );
    }
}

#[test]
fn a_timer_is_set_and_read() {
    // The time the process runs, which no other test asks a signal for: an hour, then none.
    let hour = [[0i64, 0], [3600, 500_000]];
    let mut was = [[7i64; 2]; 2];
    // SAFETY: two pairs of numbers each.
    unsafe {
        let set = f!(c"setitimer", fn(c_int, *const [[i64; 2]; 2], *mut [[i64; 2]; 2]) -> c_int);
        assert_eq!((set(1, &hour, &mut was), was), (0, [[0; 2]; 2]));
        assert_eq!((set(1, &[[0; 2]; 2], &mut was), was[0], (3590..=3600).contains(&was[1][0])), (0, [0, 0], true));
        assert_eq!((set(9, &hour, std::ptr::null_mut()), errno()), (-1, 22));
    }
}

#[test]
fn a_temporary_file_has_no_name() {
    // SAFETY: a stream, and buffers of the sizes said.
    unsafe {
        let f = f!(c"tmpfile", fn() -> *mut c_void)();
        assert!(!f.is_null());
        assert!(f!(c"fputs", fn(*const c_char, *mut c_void) -> c_int)(c"kept".as_ptr(), f) >= 0);
        f!(c"rewind", fn(*mut c_void))(f);
        let mut read = [0u8; 8];
        assert_eq!(
            (f!(c"fread", fn(*mut u8, usize, usize, *mut c_void) -> usize)(read.as_mut_ptr(), 1, 8, f), &read[..4]),
            (4, &b"kept"[..])
        );
        assert_eq!(f!(c"fclose", fn(*mut c_void) -> c_int)(f), 0);
    }
}

#[test]
fn a_threads_number_is_a_small_one() {
    // SAFETY: they take nothing.
    let ids = || unsafe { (f!(c"gettid", fn() -> c_int)(), f!(c"getpid", fn() -> c_int)()) };
    let (thread, process) = ids();
    let none = std::ptr::null_mut();
    assert_eq!(crate::bionic::threads::Java_simee_host_Natives_threadId(crate::jni::Env::new(std::ptr::null()), none), thread);
    assert!((1..1 << 22).contains(&thread) && thread != process);
    assert_ne!(std::thread::spawn(ids).join().unwrap().0, thread);
    let main = std::thread::spawn(move || {
        crate::bionic::threads::this_is_main();
        ids()
    });
    assert_eq!(main.join().unwrap(), (process, process));
}

#[unsafe(naked)]
extern "C" fn load_word(at: u64) {
    std::arch::naked_asm!("ldr x0, [x0]", "ret")
}

#[test]
fn the_kernel_says_it_is_linux() {
    let mut names = [1u8; 390];
    // SAFETY: room for the six names.
    unsafe { assert_eq!(f!(c"uname", fn(*mut [u8; 390]) -> c_int)(&mut names), 0) };
    let name = |n: usize| CStr::from_bytes_until_nul(&names[65 * n..][..65]).unwrap().to_str().unwrap();
    assert_eq!((name(0), name(4)), ("Linux", "aarch64"));
    // SAFETY: takes a number.
    unsafe { assert_eq!((f!(c"inotify_init1", fn(c_int) -> c_int)(0), errno()), (-1, 38)) };
}

#[test]
fn a_process_asks_about_itself() {
    // SAFETY: buffers of Android's sizes, and paths that end.
    unsafe {
        let mut limit = [0u64; 2];
        let get = f!(c"getrlimit", fn(c_int, *mut [u64; 2]) -> c_int);
        assert_eq!(get(7, &mut limit), 0);
        assert!((1..1 << 32).contains(&limit[0]) || limit[0] == u64::MAX, "open files: {limit:?}");
        assert_eq!((get(99, &mut limit), errno()), (-1, 22));
        let mut usage = [0i64; 18];
        assert_eq!(f!(c"getrusage", fn(c_int, *mut [i64; 18]) -> c_int)(0, &mut usage), 0);
        assert!((1000..64 << 20).contains(&usage[4]), "KiB: {}", usage[4]);
        let part = |f: &CStr, path: &CStr| {
            let f = named::<unsafe extern "C" fn(*const c_char) -> *const c_char>(f);
            CStr::from_ptr(f(path.as_ptr())).to_str().unwrap().to_owned()
        };
        for (path, directory, name) in
            [(c"/a/b", "/a", "b"), (c"/a", "/", "a"), (c"a//b/", "a", "b"), (c"a", ".", "a"), (c"/", "/", "/"), (c"", ".", ".")]
        {
            assert_eq!((part(c"dirname", path), part(c"basename", path)), (directory.into(), name.into()), "{path:?}");
        }
        let (prctl, mut name) = (f!(c"prctl", fn(c_int, *mut c_char) -> c_int), [1 as c_char; 16]);
        assert_eq!((prctl(15, c"a name that is long".as_ptr().cast_mut()), prctl(16, name.as_mut_ptr())), (0, 0));
        assert_eq!(CStr::from_ptr(name.as_ptr()), c"a name that is ");
        let name = *(find(c"__progname").unwrap() as *const *const c_char);
        assert_eq!(CStr::from_ptr(name), CStr::from_ptr(f!(c"getprogname", fn() -> *const c_char)()));
        let environ = *(find(c"environ").unwrap() as *const *const *const c_char);
        let has = |i: usize| CStr::from_ptr(*environ.add(i)).to_bytes().starts_with(b"PATH=");
        assert!((0..).take_while(|i| !(*environ.add(*i)).is_null()).any(has));
        let find = f!(c"__system_property_find", fn(*const c_char) -> *const u32);
        assert!(!find(c"ro.build.version.sdk".as_ptr()).is_null() && find(c"ro.none".as_ptr()).is_null());
        let at = f!(c"memalign", fn(usize, usize) -> *mut c_void)(4096, 10);
        assert_eq!(at as usize % 4096, 0);
        f!(c"free", fn(*mut c_void))(at);
    }
}

#[test]
fn the_size_of_a_page_shows_in_what_the_kernel_refuses() {
    let syscall = f!(c"syscall", fn(i64, *mut c_void, usize, *mut u8) -> i64);
    // SAFETY: two pages of this test's own, and a byte for each.
    unsafe {
        let page = f!(c"getpagesize", fn() -> c_int)() as usize;
        let at = f!(c"memalign", fn(usize, usize) -> *mut c_void)(page, 2 * page);
        at.cast::<u8>().write_bytes(1, 2 * page);
        let mut there = [0xff; 2];
        assert_eq!(syscall(232, at, 2 * page, there.as_mut_ptr()), 0);
        assert_eq!(there, [1, 1]);
        assert_eq!((syscall(232, at.byte_add(page / 2), 1, there.as_mut_ptr()), errno()), (-1, 22));
        f!(c"free", fn(*mut c_void))(at);
    }
}

/// What a library in Go asks as it starts, without the C library.
#[test]
fn the_kernel_says_how_many_processors_there_are_and_sleeps() {
    let syscall = f!(c"syscall", fn(i64, i64, usize, *mut u8, *const u8) -> i64);
    let many = std::thread::available_parallelism().map_or(1, usize::from);
    // SAFETY: a set of 1024 processors, and times, all of this test's own.
    unsafe {
        let mut set = [0_u8; 128];
        assert_eq!(syscall(123, 0, 128, set.as_mut_ptr(), std::ptr::null()), 8);
        assert_eq!(set.iter().map(|b| b.count_ones() as usize).sum::<usize>(), many);
        assert_eq!((syscall(123, 0, 7, set.as_mut_ptr(), std::ptr::null()), errno()), (-1, 22));
        let time = TimeSpec { seconds: 0, nanoseconds: 2_000_000 };
        let began = std::time::Instant::now();
        assert_eq!(syscall(115, 1, 0, std::ptr::from_ref(&time).cast_mut().cast(), std::ptr::null()), 0);
        assert!(began.elapsed() >= std::time::Duration::from_millis(2));
        // RLIMIT_NOFILE, read, and set to what it is.
        let mut files = [0_u64; 2];
        assert_eq!(syscall(261, 0, 7, std::ptr::null_mut(), files.as_mut_ptr().cast()), 0);
        assert!(files[0] > 0 && files[0] <= files[1], "{files:?}");
        assert_eq!(syscall(261, 0, 7, files.as_mut_ptr().cast(), std::ptr::null()), 0);
        let none = TimeSpec { seconds: 0, nanoseconds: -1 };
        assert_eq!((syscall(115, 1, 0, std::ptr::from_ref(&none).cast_mut().cast(), std::ptr::null()), errno()), (-1, 22));
    }
}

#[test]
fn a_descriptor_is_copied_onto_another_number_only() {
    let dup3 = f!(c"dup3", fn(c_int, c_int, c_int) -> c_int);
    // SAFETY: descriptors of this test's own.
    unsafe {
        let (one, two) = (f!(c"dup", fn(c_int) -> c_int)(2), f!(c"dup", fn(c_int) -> c_int)(2));
        assert_eq!((dup3(one, one, 0), errno()), (-1, 22));
        assert_eq!((dup3(one, two, 1), errno()), (-1, 22));
        assert_eq!(dup3(one, two, 0x8_0000), two);
        let fcntl = f!(c"fcntl", fn(c_int, c_int, i64) -> c_int);
        assert_eq!(fcntl(two, 1, 0), 1, "FD_CLOEXEC");
        assert_eq!(dup3(one, two, 0), two);
        assert_eq!(fcntl(two, 1, 0), 0);
        for file in [one, two] {
            f!(c"close", fn(c_int) -> c_int)(file);
        }
    }
}

/// How Go's runtime interrupts its own threads.
#[test]
fn a_signal_goes_to_the_thread_it_names() {
    static CAME: AtomicU32 = AtomicU32::new(0);
    extern "C" fn came(_n: c_int) {
        // SAFETY: takes nothing.
        CAME.store(unsafe { f!(c"gettid", fn() -> u32)() }, Ordering::SeqCst);
    }
    let gettid = f!(c"gettid", fn() -> c_int);
    let tgkill = f!(c"tgkill", fn(c_int, c_int, c_int) -> c_int);
    let process = std::process::id() as c_int;
    // SAFETY: a handler that stores a number, for SIGURG, which nothing else here has.
    unsafe {
        f!(c"signal", fn(c_int, usize) -> usize)(23, came as *const () as usize);
        let (say, hear) = std::sync::mpsc::channel();
        let (done, wait) = std::sync::mpsc::channel::<()>();
        let other = std::thread::spawn(move || {
            say.send(gettid()).unwrap();
            let _ = wait.recv();
        });
        let id = hear.recv().unwrap();
        assert_ne!(id, gettid());
        assert_eq!(tgkill(process, id, 23), 0);
        let began = std::time::Instant::now();
        while CAME.load(Ordering::SeqCst) == 0 && began.elapsed().as_secs() < 10 {
            std::thread::yield_now();
        }
        assert_eq!(CAME.load(Ordering::SeqCst), id as u32);
        drop(done);
        other.join().unwrap();
        assert_eq!((tgkill(process, id, 23), errno()), (-1, 3), "it ended");
    }
}

#[test]
fn a_file_is_made_longer_never_shorter() {
    let path = std::env::temp_dir().join("simee-elfload-longer-XXXXXX");
    let path = CString::new(path.to_str().unwrap()).unwrap().into_raw();
    // SAFETY: a template that may be written, and a file of this test's.
    unsafe {
        let file = f!(c"mkstemp", fn(*mut c_char) -> c_int)(path);
        assert!(file >= 0, "{}", errno());
        let longer = f!(c"fallocate", fn(c_int, c_int, i64, i64) -> c_int);
        let end = || f!(c"lseek", fn(c_int, i64, c_int) -> i64)(file, 0, 2);
        assert_eq!((longer(file, 0, 10, 90), end()), (0, 100));
        assert_eq!((longer(file, 0, 0, 5), end()), (0, 100));
        assert_eq!((longer(file, 1, 0, 500), end()), (0, 100), "past the end alone");
        assert_eq!((longer(file, 3, 0, 5), errno()), (-1, 95), "a hole");
        assert_eq!(f!(c"posix_fallocate", fn(c_int, i64, i64) -> c_int)(file, -1, 5), 22);
        let parts = [(c"ab".as_ptr(), 2usize), (c"cde".as_ptr(), 3)];
        assert_eq!(f!(c"writev", fn(c_int, *const (*const c_char, usize), c_int) -> isize)(file, parts.as_ptr(), 2), 5);
        assert_eq!(f!(c"unlink", fn(*const c_char) -> c_int)(path), 0);
        drop(CString::from_raw(path));
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Told {
    events: u32,
    data: u64,
}

/// What an epoll says without waiting, in order of its data.
fn poll_now(queue: c_int) -> Vec<(u64, u32)> {
    let mut to = [Told::default(); 8];
    // SAFETY: room for eight.
    let n = unsafe { f!(c"epoll_wait", fn(c_int, *mut Told, c_int, c_int) -> c_int)(queue, to.as_mut_ptr(), 8, 0) };
    let mut all: Vec<_> = to[..n as usize].iter().map(|t| (t.data, t.events)).collect();
    all.sort_unstable();
    all
}

#[test]
fn an_epoll_says_what_is_ready() {
    // SAFETY: files and structures of this test's.
    unsafe {
        let make = f!(c"epoll_create1", fn(c_int) -> c_int);
        let tell = f!(c"epoll_ctl", fn(c_int, c_int, c_int, *const Told) -> c_int);
        let close = f!(c"close", fn(c_int) -> c_int);
        let write = f!(c"write", fn(c_int, *const c_void, usize) -> isize);
        let read = f!(c"read", fn(c_int, *mut c_void, usize) -> isize);
        let queue = make(0x8_0000);
        let (mut pipe, mut byte) = ([0 as c_int; 2], [0u8; 8]);
        assert_eq!(f!(c"pipe2", fn(*mut [c_int; 2], c_int) -> c_int)(&mut pipe, 0), 0);
        let event = |events, data| Told { events, data };
        assert_eq!((tell(queue, 3, pipe[0], &event(1, 7)), errno()), (-1, 2), "not there yet");
        assert_eq!(tell(queue, 1, pipe[0], &event(1, 7)), 0);
        assert_eq!((tell(queue, 1, pipe[0], &event(1, 7)), errno()), (-1, 17), "twice");
        assert_eq!(tell(queue, 1, pipe[1], &event(4, 8)), 0);
        assert_eq!(poll_now(queue), [(8, 4)]);
        write(pipe[1], c"a".as_ptr().cast(), 1);
        assert_eq!(poll_now(queue), [(7, 1), (8, 4)]);
        assert_eq!(poll_now(queue), [(7, 1), (8, 4)], "as long as it is so");
        // EPOLLONESHOT: silent until it is asked for again.
        assert_eq!(tell(queue, 3, pipe[0], &event(1 | 1 << 30, 9)), 0);
        assert_eq!(poll_now(queue), [(8, 4), (9, 1)]);
        assert_eq!(poll_now(queue), [(8, 4)]);
        assert_eq!(tell(queue, 3, pipe[0], &event(1 | 1 << 31, 9)), 0);
        assert_eq!(poll_now(queue), [(8, 4), (9, 1)], "EPOLLET: once for each change");
        assert_eq!(poll_now(queue), [(8, 4)]);
        assert_eq!(tell(queue, 2, pipe[1], std::ptr::null()), 0);
        assert_eq!((tell(queue, 2, pipe[1], std::ptr::null()), errno()), (-1, 2));
        assert_eq!(tell(queue, 3, pipe[0], &event(1, 9)), 0);
        read(pipe[0], byte.as_mut_ptr().cast(), 1);
        assert_eq!(poll_now(queue), []);
        close(pipe[1]);
        assert_eq!(poll_now(queue), [(9, 0x10)], "its writers are gone: EPOLLHUP");
        // A closed file leaves the epoll, and its number is another's.
        close(pipe[0]);
        let mut again = [0; 2];
        assert_eq!(f!(c"pipe2", fn(*mut [c_int; 2], c_int) -> c_int)(&mut again, 0), 0);
        assert_eq!(tell(queue, 1, again[0], &event(1, 3)), 0);
        let file = std::fs::File::open("/etc/hosts").unwrap();
        assert_eq!((tell(queue, 1, std::os::fd::AsRawFd::as_raw_fd(&file), &event(1, 3)), errno()), (-1, 1), "a disk's file");
        for f in [again[0], again[1], queue] {
            close(f);
        }
        assert_eq!((f!(c"epoll_wait", fn(c_int, *mut Told, c_int, c_int) -> c_int)(queue, &mut event(0, 0), 1, 0), errno()), (-1, 9));
    }
}

#[test]
fn an_epoll_says_that_a_socket_has_urgent_data() {
    use std::os::fd::AsRawFd;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let near = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let far = listener.accept().unwrap().0;
    // SAFETY: files and structures of this test's.
    unsafe {
        let tell = f!(c"epoll_ctl", fn(c_int, c_int, c_int, *const Told) -> c_int);
        let queue = f!(c"epoll_create1", fn(c_int) -> c_int)(0);
        // EPOLLIN, EPOLLPRI and EPOLLET, as Boost's Asio asks.
        assert_eq!(tell(queue, 1, near.as_raw_fd(), &Told { events: 3 | 1 << 31, data: 4 }), 0);
        // No other file has any, and asking is no mistake.
        let count = f!(c"eventfd", fn(u32, c_int) -> c_int)(0, 0x800);
        assert_eq!(tell(queue, 1, count, &Told { events: 3, data: 5 }), 0);
        assert_eq!(poll_now(queue), []);
        assert_eq!(f!(c"send", fn(c_int, *const c_void, usize, c_int) -> isize)(far.as_raw_fd(), c"!".as_ptr().cast(), 1, 1), 1, "MSG_OOB");
        let mut one = Told::default();
        assert_eq!(f!(c"epoll_wait", fn(c_int, *mut Told, c_int, c_int) -> c_int)(queue, &mut one, 1, 5000), 1);
        assert!(one.data == 4 && one.events & 2 == 2, "{one:?}");
        assert_eq!((tell(queue, 2, near.as_raw_fd(), std::ptr::null()), poll_now(queue)), (0, vec![]));
        for f in [count, queue] {
            f!(c"close", fn(c_int) -> c_int)(f);
        }
    }
}

#[test]
fn a_library_finds_the_phones_fonts() {
    let folder = std::env::temp_dir().join(format!("simee-fonts-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("fonts.xml"), "<familyset/>").unwrap();
    std::fs::write(folder.join("Roboto-Regular.ttf"), "font").unwrap();
    let named = CString::new(folder.to_str().unwrap()).unwrap();
    crate::bionic::fonts::Java_simee_host_Natives_systemFonts(super::java::env(), std::ptr::null_mut(), named.as_ptr().cast_mut().cast());
    // SAFETY: strings of this test's.
    unsafe {
        let access = f!(c"access", fn(*const c_char, c_int) -> c_int);
        let there = |path: &CStr| access(path.as_ptr(), 4) == 0;
        // Skia puts a font's path together from this one.
        let root = f!(c"getenv", fn(*const c_char) -> *const c_char)(c"ANDROID_ROOT".as_ptr());
        assert_eq!(CStr::from_ptr(root), c"/system");
        assert!(there(c"/system/etc/fonts.xml") && there(c"/system/fonts/Roboto-Regular.ttf"));
        assert!(!there(c"/system/fonts/../fonts.xml") && !there(c"/system/fonts/") && !there(c"/system/fonts/None.ttf"));
        let file = f!(c"open", fn(*const c_char, c_int) -> c_int)(c"/system/fonts/Roboto-Regular.ttf".as_ptr(), 0);
        let mut text = [0u8; 8];
        assert_eq!(f!(c"read", fn(c_int, *mut u8, usize) -> isize)(file, text.as_mut_ptr(), 8), 4);
        f!(c"close", fn(c_int) -> c_int)(file);
        let stream = f!(c"fopen", fn(*const c_char, *const c_char) -> *mut c_void)(c"/system/etc/fonts.xml".as_ptr(), c"re".as_ptr());
        assert!(!stream.is_null());
        f!(c"fclose", fn(*mut c_void) -> c_int)(stream);
    }
    std::fs::remove_dir_all(&folder).unwrap();
}

#[test]
fn an_eventfd_counts_and_a_timer_goes_off() {
    // SAFETY: files and structures of this test's.
    unsafe {
        let write = f!(c"eventfd_write", fn(c_int, u64) -> c_int);
        let read = f!(c"read", fn(c_int, *mut u64, usize) -> isize);
        let tell = f!(c"epoll_ctl", fn(c_int, c_int, c_int, *const Told) -> c_int);
        let queue = f!(c"epoll_create1", fn(c_int) -> c_int)(0);
        let (count, mut n) = (f!(c"eventfd", fn(u32, c_int) -> c_int)(0, 0x800), 0u64);
        assert_eq!(tell(queue, 1, count, &Told { events: 1, data: 5 }), 0);
        assert_eq!((read(count, &mut n, 8), errno(), poll_now(queue)), (-1, 11, vec![]));
        assert_eq!((write(count, 2), write(count, 3)), (0, 0));
        assert_eq!(poll_now(queue), [(5, 1)]);
        assert_eq!((read(count, &mut n, 8), n, poll_now(queue)), (8, 5, vec![]));
        assert_eq!((write(count, 1), poll_now(queue)), (0, vec![(5, 1)]), "again");
        // A copy is the same count.
        let copy = f!(c"dup", fn(c_int) -> c_int)(count);
        assert_eq!((read(copy, &mut n, 8), n, poll_now(queue)), (8, 1, vec![]));
        let one_by_one = f!(c"eventfd", fn(u32, c_int) -> c_int)(2, 0x801);
        let mut take = || (read(one_by_one, &mut n, 8), n);
        assert_eq!((take(), take(), take().0), ((8, 1), (8, 1), -1), "EFD_SEMAPHORE");
        let fcntl = f!(c"fcntl", fn(c_int, c_int, c_int) -> c_int);
        assert_eq!((fcntl(count, 3, 0), fcntl(count, 4, 0), fcntl(count, 3, 0)), (0x802, 0, 2));
        // A read that waits, for a thread that writes later.
        let writer = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(20));
            f!(c"eventfd_write", fn(c_int, u64) -> c_int)(count, 4)
        });
        assert_eq!((read(count, &mut n, 8), n, writer.join().unwrap()), (8, 4, 0));

        let timer = f!(c"timerfd_create", fn(c_int, c_int) -> c_int)(1, 0x8_0800);
        let set = f!(c"timerfd_settime", fn(c_int, c_int, *const [TimeSpec; 2], *mut [TimeSpec; 2]) -> c_int);
        let time = |milliseconds: i64| TimeSpec { seconds: 0, nanoseconds: milliseconds * 1_000_000 };
        assert_eq!(tell(queue, 1, timer, &Told { events: 1, data: 6 }), 0);
        assert_eq!((read(timer, &mut n, 8), errno()), (-1, 11), "not set");
        let mut old = [time(1); 2];
        assert_eq!((set(timer, 0, &[time(10), time(20)], &mut old), old), (0, [time(0); 2]));
        assert_eq!(poll_now(queue), []);
        let mut one = Told::default();
        let began = std::time::Instant::now();
        assert_eq!(f!(c"epoll_wait", fn(c_int, *mut Told, c_int, c_int) -> c_int)(queue, &mut one, 1, 5000), 1);
        assert!(one.data == 6 && began.elapsed().as_millis() >= 15, "{one:?} {:?}", began.elapsed());
        std::thread::sleep(std::time::Duration::from_millis(35));
        assert_eq!(read(timer, &mut n, 8), 8);
        assert!(n >= 4, "each 10 ms since: {n}");
        assert_eq!((set(timer, 0, &[time(0); 2], std::ptr::null_mut()), poll_now(queue)), (0, vec![]));
        for f in [timer, count, copy, one_by_one, queue] {
            f!(c"close", fn(c_int) -> c_int)(f);
        }
    }
}

#[test]
fn sockets_have_androids_addresses() {
    #[repr(C)]
    struct Message {
        name: *mut u8,
        name_size: u32,
        parts: *mut (*mut c_void, usize),
        parts_count: usize,
        control: *mut c_void,
        control_size: usize,
        flags: c_int,
    }
    // SAFETY: files and structures of this test's.
    unsafe {
        let (mut pair, mut size) = ([0 as c_int; 2], 128u32);
        assert_eq!(f!(c"socketpair", fn(c_int, c_int, c_int, *mut [c_int; 2]) -> c_int)(1, 1 | 0x800, 0, &mut pair), 0);
        let (mut byte, mut name) = ([0u8; 8], [9u8; 128]);
        let recv = f!(c"recv", fn(c_int, *mut c_void, usize, c_int) -> isize);
        assert_eq!((recv(pair[0], byte.as_mut_ptr().cast(), 8, 0), errno()), (-1, 11), "SOCK_NONBLOCK");
        assert_eq!(f!(c"getsockname", fn(c_int, *mut u8, *mut u32) -> c_int)(pair[0], name.as_mut_ptr(), &mut size), 0);
        assert_eq!((size, &name[..3]), (2, &[1, 0, 9][..]), "a family and nothing more");
        // A file sent along.
        let (mut text, mut control) = (*b"hi", [20u64, 1 | 1 << 32, 0]);
        control[2] = pair[0] as u64;
        let mut parts = (text.as_mut_ptr().cast::<c_void>(), 2usize);
        let mut m = Message {
            name: std::ptr::null_mut(),
            name_size: 0,
            parts: &mut parts,
            parts_count: 1,
            control: control.as_mut_ptr().cast(),
            control_size: 24,
            flags: 0,
        };
        assert_eq!(f!(c"sendmsg", fn(c_int, *const Message, c_int) -> isize)(pair[1], &m, 0x4000), 2);
        control = [0; 3];
        m.control = control.as_mut_ptr().cast();
        assert_eq!(f!(c"recvmsg", fn(c_int, *mut Message, c_int) -> isize)(pair[0], &mut m, 0x4000_0000), 2);
        assert_eq!((m.control_size, m.flags, control[0], control[1]), (20, 0, 20, 1 | 1 << 32));
        let (sent, mut kind, mut size) = (control[2] as c_int, 0 as c_int, 4u32);
        assert!(sent > 2 && sent != pair[0], "{sent}");
        let option = f!(c"getsockopt", fn(c_int, c_int, c_int, *mut c_int, *mut u32) -> c_int);
        assert_eq!((option(sent, 1, 3, &mut kind, &mut size), kind), (0, 1), "SO_TYPE");
        assert_eq!((option(sent, 1, 36, &mut kind, &mut size), errno()), (-1, 92), "SO_MARK, which it hasn't");

        let mut found = std::ptr::null_mut::<[u64; 6]>();
        let ask = f!(c"getaddrinfo", fn(*const c_char, *const c_char, *const c_void, *mut *mut [u64; 6]) -> c_int);
        assert_eq!(ask(c"example.com".as_ptr(), c"443".as_ptr(), std::ptr::null(), &mut found), 7, "no network to ask");
        assert_eq!(ask(c"10.0.2.2".as_ptr(), c"443".as_ptr(), std::ptr::null(), &mut found), 0);
        let one = *found;
        assert_eq!((one[0], one[1], one[2] as u32), (2 << 32, 1 | 6 << 32, 16), "family, socket type, protocol, size");
        let address = one[4] as *const u8;
        assert_eq!(std::slice::from_raw_parts(address, 8), [2, 0, 1, 187, 10, 0, 2, 2]);
        let net = f!(c"socket", fn(c_int, c_int, c_int) -> c_int)(10, 2, 0);
        assert!(net >= 0, "{}", errno());
        assert_eq!((f!(c"connect", fn(c_int, *const u8, u32) -> c_int)(net, address, 16), errno()), (-1, 101), "ENETUNREACH");
        f!(c"freeaddrinfo", fn(*mut [u64; 6]))(found);
        let mut text = [0 as c_char; 46];
        let mut six = [0u8; 16];
        assert_eq!(f!(c"inet_pton", fn(c_int, *const c_char, *mut u8) -> c_int)(10, c"fe80::1".as_ptr(), six.as_mut_ptr()), 1);
        f!(c"inet_ntop", fn(c_int, *const u8, *mut c_char, u32) -> *const c_char)(10, six.as_ptr(), text.as_mut_ptr(), 46);
        assert_eq!(CStr::from_ptr(text.as_ptr()), c"fe80::1");
        for f in [pair[0], pair[1], sent, net] {
            f!(c"close", fn(c_int) -> c_int)(f);
        }
    }
}

#[test]
fn the_only_network_interface_is_the_loopback_one() {
    #[repr(C)]
    struct Interface(*const Interface, *const c_char, u32, *const u8, *const u8, *const u8, *const c_void);
    let mut all = std::ptr::null::<Interface>();
    // SAFETY: Android's own structure, and what the function made is read before it is freed.
    unsafe {
        assert_eq!(f!(c"getifaddrs", fn(*mut *const Interface) -> c_int)(&mut all), 0);
        let index = f!(c"if_nametoindex", fn(*const c_char) -> u32);
        let (mut at, mut seen) = (all, Vec::new());
        while let Some(i) = at.as_ref() {
            assert_eq!((CStr::from_ptr(i.1), i.2, i.5.is_null(), i.6.is_null(), index(i.1)), (c"lo", 0x49, true, true, 1));
            seen.push((std::slice::from_raw_parts(i.3, 28).to_vec(), std::slice::from_raw_parts(i.4, 28).to_vec()));
            at = i.0;
        }
        assert_eq!((&seen[0].0[..8], &seen[0].1[..8]), (&[2, 0, 0, 0, 127, 0, 0, 1][..], &[2, 0, 0, 0, 255, 0, 0, 0][..]));
        assert_eq!(
            (&seen[1].0[..3], seen[1].0[8..24].iter().sum::<u8>(), seen[1].0[23], &seen[1].1[8..24]),
            (&[10, 0, 0][..], 1, 1, &[255; 16][..])
        );
        assert_eq!((seen.len(), index(c"en0".as_ptr()), errno()), (2, 0, 19));
        let (name, mut text) = (f!(c"if_indextoname", fn(u32, *mut c_char) -> *const c_char), [9 as c_char; 16]);
        assert_eq!((CStr::from_ptr(name(1, text.as_mut_ptr())), name(2, text.as_mut_ptr()).is_null(), errno()), (c"lo", true, 6));
        f!(c"freeifaddrs", fn(*const Interface))(all);
    }
}

#[test]
fn a_library_that_wraps_putenv_finds_androids() {
    static GIVEN: &CStr = c"SIMEE_GIVEN=a,b";
    // SAFETY: strings and streams of this test's; the one `putenv` keeps lives as long as the process.
    unsafe {
        assert_eq!(f!(c"putenv", fn(*const c_char) -> c_int)(GIVEN.as_ptr()), 0);
        let mut at = f!(c"getenv", fn(*const c_char) -> *mut c_char)(c"SIMEE_GIVEN".as_ptr());
        let mut text = *b"a,b\0";
        assert_eq!(CStr::from_ptr(at).to_bytes_with_nul(), text);
        at = text.as_mut_ptr().cast();
        let part = f!(c"strsep", fn(*mut *mut c_char, *const c_char) -> *mut c_char);
        let parts = [part(&mut at, c",".as_ptr()), part(&mut at, c",".as_ptr())].map(|p| CStr::from_ptr(p).to_owned());
        assert_eq!((parts, part(&mut at, c",".as_ptr()).is_null()), ([c"a".to_owned(), c"b".to_owned()], true));
        let within = c"Host ART";
        let found = f!(c"strcasestr", fn(*const c_char, *const c_char) -> *const c_char)(within.as_ptr(), c"art".as_ptr());
        assert_eq!(found.offset_from(within.as_ptr()), 5);
        let (a, b) = ([65u32, 0], [66u32, 0]);
        let compare = f!(c"wcscmp", fn(*const u32, *const u32) -> c_int);
        assert!(compare(a.as_ptr(), b.as_ptr()) < 0 && compare(a.as_ptr(), a.as_ptr()) == 0);
        assert_eq!(CStr::from_ptr(f!(c"ctime", fn(*const i64) -> *const c_char)(&0)).to_bytes().len(), 25);
        let out = find(c"stdout").expect("a stream") as *mut *mut c_void;
        f!(c"flockfile", fn(*mut c_void))(out.read());
        f!(c"funlockfile", fn(*mut c_void))(out.read());
    }
}

#[test]
fn a_looper_calls_back() {
    extern "C" fn came(file: c_int, events: c_int, data: *mut c_void) -> c_int {
        let mut n = 0u64;
        // SAFETY: the counter that the test gave.
        unsafe {
            f!(c"eventfd_read", fn(c_int, *mut u64) -> c_int)(file, &mut n);
            *data.cast::<u64>() += n * 10 + events as u64;
        }
        c_int::from(n < 3)
    }
    // SAFETY: files and structures of this test's.
    unsafe {
        let looper = f!(c"ALooper_prepare", fn(c_int) -> *const c_void)(0);
        assert_eq!(f!(c"ALooper_forThread", fn() -> *const c_void)(), looper);
        let add = f!(c"ALooper_addFd", fn(*const c_void, c_int, c_int, c_int, *const c_void, *mut c_void) -> c_int);
        let once = f!(c"ALooper_pollOnce", fn(c_int, *mut c_int, *mut c_int, *mut *mut c_void) -> c_int);
        let write = f!(c"eventfd_write", fn(c_int, u64) -> c_int);
        let none = std::ptr::null_mut();
        let poll = || once(0, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut());
        let (count, mut seen) = (f!(c"eventfd", fn(u32, c_int) -> c_int)(0, 0x800), 0u64);
        assert_eq!(add(looper, count, 0, 1, came as *const c_void, (&raw mut seen).cast()), 1);
        assert_eq!(poll(), -3, "ALOOPER_POLL_TIMEOUT");
        write(count, 2);
        assert_eq!((poll(), seen, poll()), (-2, 21, -3), "ALOOPER_POLL_CALLBACK");
        write(count, 3);
        assert_eq!((poll(), seen), (-2, 52));
        write(count, 3);
        assert_eq!((poll(), seen), (-3, 52), "its callback was through with it");
        f!(c"ALooper_wake", fn(*const c_void))(looper);
        assert_eq!((poll(), poll()), (-1, -3), "ALOOPER_POLL_WAKE");
        let (mut file, mut events, mut data) = (0, 0, none);
        assert_eq!(add(looper, count, 4, 1, std::ptr::null(), 0x77 as *mut c_void), 1);
        assert_eq!((once(-1, &mut file, &mut events, &mut data), file, events, data as usize), (4, count, 1, 0x77));
        let remove = f!(c"ALooper_removeFd", fn(*const c_void, c_int) -> c_int);
        assert_eq!((remove(looper, count), remove(looper, count), poll()), (1, 0, -3));
        // Asked of Java's thread after the file was taken out.
        crate::looper::Java_simee_host_Natives_ready(crate::jni::Env::new(std::ptr::null()), none, 1, 1);
        assert_eq!(seen, 52);
        f!(c"close", fn(c_int) -> c_int)(count);
    }
}

#[test]
fn what_large_apps_ask_for() {
    // SAFETY: functions of these types, with memory of this test's.
    unsafe {
        let key = *(find(c"AMEDIAFORMAT_KEY_TEMPORAL_LAYERING").unwrap() as *const *const c_char);
        assert_eq!(CStr::from_ptr(key), c"ts-schema");
        let id = |name: &CStr| **(find(name).unwrap() as *const *const [u32; 4]);
        assert!(id(c"SL_IID_PLAY") != id(c"SL_IID_ENGINE") && find(c"SL_IID_NONE").is_none());
        let mut set = [0u64; 16];
        f!(c"__FD_SET_chk", fn(c_int, *mut u64, usize))(65, set.as_mut_ptr(), 128);
        let is_set = f!(c"__FD_ISSET_chk", fn(c_int, *const u64, usize) -> c_int);
        assert_eq!((set[1], is_set(65, set.as_ptr(), 128), is_set(64, set.as_ptr(), 128)), (2, 1, 0));
        let affinity = f!(c"sched_getaffinity", fn(c_int, usize, *mut u64) -> c_int);
        assert_eq!(affinity(0, 128, set.as_mut_ptr()), 0);
        let count = f!(c"__sched_cpucount", fn(usize, *const u64) -> c_int)(128, set.as_ptr());
        assert_eq!(count as usize, std::thread::available_parallelism().unwrap().get());
        let memory = f!(c"ASharedMemory_create", fn(*const c_char, usize) -> c_int)(c"name".as_ptr(), 5000);
        assert!(memory >= 0, "{}", errno());
        assert_eq!(f!(c"ASharedMemory_getSize", fn(c_int) -> usize)(memory), 5000);
        f!(c"close", fn(c_int) -> c_int)(memory);
        assert_eq!((f!(c"waitpid", fn(c_int, *mut c_int, c_int) -> c_int)(-1, std::ptr::null_mut(), 0), errno()), (-1, 10));
        let mut buffer = [0u64; 32];
        assert_eq!(f!(c"sigsetjmp", fn(*mut u64, c_int) -> c_int)(buffer.as_mut_ptr(), 0), 0);
        assert!(buffer[24..].iter().all(|w| *w == 0), "a jmp_buf has room for the Mac's: {buffer:x?}");
        let mut time = TimeSpec::default();
        f!(c"clock_gettime", fn(c_int, *mut TimeSpec) -> c_int)(1, &mut time);
        let began = std::time::Instant::now();
        time.nanoseconds += 10_000_000;
        let sleep = f!(c"clock_nanosleep", fn(c_int, c_int, *const TimeSpec, *mut TimeSpec) -> c_int);
        assert_eq!(sleep(1, 1, &time, std::ptr::null_mut()), 0);
        assert!(began.elapsed().as_millis() >= 9, "until then: {:?}", began.elapsed());
    }
}

#[test]
fn what_a_mac_has_no_way_to_do_is_refused_as_android_does() {
    #[repr(C)]
    struct Action(c_int, usize, u64, usize);
    // SAFETY: functions of these types, with memory of this test's.
    unsafe {
        let map = f!(c"mmap", fn(*mut u8, usize, c_int, c_int, c_int, i64) -> *mut u8);
        assert_eq!((map(std::ptr::null_mut(), 16384, 7, 0x22, -1, 0).addr(), errno()), (usize::MAX, 13));
        let page = map(std::ptr::null_mut(), 16384, 3, 0x22, -1, 0);
        let protect = f!(c"mprotect", fn(*mut u8, usize, c_int) -> c_int);
        assert_eq!((protect(page, 16384, 7), errno()), (-1, 13));
        page.write(5);
        assert_eq!((protect(page, 16384, 5), page.read()), (0, 5));
        let sigaction = f!(c"sigaction", fn(c_int, *const Action, *mut Action) -> c_int);
        // SIGSTKFLT and a real-time one: kept, as nothing sends them.
        for n in [16, 50] {
            assert_eq!(sigaction(n, &Action(4, 0x1000, 1, 0), std::ptr::null_mut()), 0);
            let mut had = Action(0, 0, 0, 0);
            assert_eq!((sigaction(n, std::ptr::null(), &mut had), had.0, had.1, had.2), (0, 4, 0x1000, 1));
            assert_eq!(sigaction(n, &Action(0, 0, 0, 0), std::ptr::null_mut()), 0);
        }
        assert_eq!((sigaction(9, &Action(0, 0x1000, 0, 0), std::ptr::null_mut()), errno()), (-1, 22));
        assert_eq!((f!(c"fork", fn() -> c_int)(), errno()), (-1, 38));
        assert_eq!((f!(c"ptrace", fn(c_int, c_int, usize, usize) -> i64)(0, 0, 0, 0), errno()), (-1, 1));
        assert_eq!((sigaction(65, std::ptr::null(), std::ptr::null_mut()), errno()), (-1, 22));
    }
}

#[test]
fn memory_that_is_not_needed_reads_as_zero() {
    use crate::bionic::maps::{Kind, Others};
    const PAGE: usize = 0x4000;
    let mut o = Others::default();
    o.set(10, 50, Some(Kind::File));
    o.set(20, 30, Some(Kind::Shared));
    o.set(40, 60, None);
    o.set(5, 5, Some(Kind::Shared));
    let all: Vec<_> = o.within(0, 100).collect();
    assert_eq!(all, [(30, 40, Kind::File), (20, 30, Kind::Shared), (10, 20, Kind::File)]);
    assert_eq!((o.within(40, 100).count(), o.within(0, 10).count(), o.within(29, 31).count()), (0, 0, 2));

    // SAFETY: functions of these types, with memory of this test's.
    unsafe {
        let map = f!(c"mmap", fn(*mut u8, usize, c_int, c_int, c_int, i64) -> *mut u8);
        let advise = f!(c"madvise", fn(*mut u8, usize, c_int) -> c_int);
        let protect = f!(c"mprotect", fn(*mut u8, usize, c_int) -> c_int);
        let new = |flags| {
            let at = map(std::ptr::null_mut(), 4 * PAGE, 3, flags, -1, 0);
            at.write_bytes(7, 4 * PAGE);
            at
        };
        let first = |at: *mut u8| [0, 1, 2, 3].map(|n| at.add(n * PAGE).read());
        let at = new(0x22);
        // A size is rounded up to a page, and the pages beside it stay.
        assert_eq!((advise(at.add(PAGE), PAGE + 1, 4), first(at)), (0, [7, 0, 0, 7]));
        at.add(PAGE).write(9);
        assert_eq!(first(at), [7, 9, 0, 7]);
        // Memory that nobody may use, or only read.
        assert_eq!((protect(at, PAGE, 0), protect(at.add(PAGE), PAGE, 1)), (0, 0));
        assert_eq!(advise(at, 4 * PAGE, 4), 0);
        assert_eq!((protect(at, PAGE, 3), first(at)), (0, [0; 4]));
        // Shared with others: it stays.
        let shared = new(0x21);
        assert_eq!((advise(shared, 4 * PAGE, 4), first(shared)), (0, [7; 4]));
        assert_eq!((advise(at.add(1), PAGE, 4), errno()), (-1, 22));
        let unmap = f!(c"munmap", fn(*mut u8, usize) -> c_int);
        assert_eq!((unmap(at, 4 * PAGE), unmap(shared, 4 * PAGE)), (0, 0));
    }
}

#[test]
fn zlib_and_numbers_for_addresses() {
    // SAFETY: functions of these types, with memory of this test's.
    unsafe {
        let text = [7u8; 1000];
        let (mut small, mut n) = ([0u8; 100], 100u64);
        assert_eq!(f!(c"compress", fn(*mut u8, *mut u64, *const u8, u64) -> c_int)(small.as_mut_ptr(), &mut n, text.as_ptr(), 1000), 0);
        let (mut back, mut m) = ([0u8; 1000], 1000u64);
        assert_eq!(f!(c"uncompress", fn(*mut u8, *mut u64, *const u8, u64) -> c_int)(back.as_mut_ptr(), &mut m, small.as_ptr(), n), 0);
        assert!(back == text && find(c"gzprintf").is_none());
        // 10.0.2.15, port 80.
        let address: [u8; 16] = [2, 0, 0, 80, 10, 0, 2, 15, 0, 0, 0, 0, 0, 0, 0, 0];
        let (mut host, mut port) = ([0 as c_char; 64], [0 as c_char; 16]);
        let names = f!(c"getnameinfo", fn(*const u8, u32, *mut c_char, usize, *mut c_char, usize, c_int) -> c_int);
        assert_eq!(names(address.as_ptr(), 16, host.as_mut_ptr(), 64, port.as_mut_ptr(), 16, 0), 0);
        assert_eq!((CStr::from_ptr(host.as_ptr()), CStr::from_ptr(port.as_ptr())), (c"10.0.2.15", c"80"));
    }
}

/// The numbers here are what an Android 16 emulator answers.
#[test]
fn another_threads_time_is_told() {
    let getclock = f!(c"pthread_getcpuclockid", fn(*mut c_void, *mut c_int) -> c_int);
    let gettime = f!(c"clock_gettime", fn(c_int, *mut TimeSpec) -> c_int);
    let getres = f!(c"clock_getres", fn(c_int, *mut TimeSpec) -> c_int);
    let this = f!(c"pthread_self", fn() -> *mut c_void);
    let gettid = f!(c"gettid", fn() -> c_int);
    let gettid_of = f!(c"pthread_gettid_np", fn(*mut c_void) -> c_int);
    let (say, hear) = std::sync::mpsc::channel();
    let (end, over) = std::sync::mpsc::channel::<()>();
    let worker = std::thread::spawn(move || {
        let began = std::time::Instant::now();
        let mut n = 1u64;
        while began.elapsed().as_millis() < 60 {
            n = std::hint::black_box(n.wrapping_mul(3));
        }
        // SAFETY: functions of these types.
        say.send(unsafe { (this() as usize, gettid()) }).unwrap();
        over.recv().unwrap_err();
    });
    let (thread, id) = hear.recv().unwrap();
    let (mut clock, mut time) = (0, TimeSpec::default());
    // SAFETY: as above, a thread that is still there, and a place for each answer.
    unsafe {
        assert_eq!((getclock(thread as *mut c_void, &mut clock), gettid_of(thread as *mut c_void)), (0, id));
        assert_eq!(clock, !id << 3 | 6);
        assert_eq!(gettime(clock, &mut time), 0);
        assert!(time.seconds > 0 || time.nanoseconds > 1_000_000, "{time:?}");
        assert_eq!((getres(clock, &mut time), time), (0, TimeSpec { seconds: 0, nanoseconds: 1 }));
        assert_eq!((getclock(this(), &mut clock), gettime(clock, &mut time), clock), (0, 0, !gettid() << 3 | 6));
        assert_eq!((gettime(!3 << 3 | 6, &mut time), errno()), (-1, 22));
    }
    drop(end);
    worker.join().unwrap();
}

#[test]
fn a_stream_is_scanned_and_opened_again() {
    let path = std::env::temp_dir().join(format!("simee-elfload-scan-{}", std::process::id()));
    std::fs::write(&path, "12 abc 3.5 [x y] 0x1f 7\nsecond 9").unwrap();
    let name = CString::new(path.to_str().unwrap()).unwrap();
    let (mut a, mut b, mut e, mut w, mut z) = (0, 0, 0f64, [0u8; 20], [0u8; 20]);
    // SAFETY: functions of these types, with memory of this test's.
    unsafe {
        let f = f!(c"fopen", fn(*const c_char, *const c_char) -> *mut c_void)(name.as_ptr(), c"r".as_ptr());
        let all = f!(c"fscanf", fn(*mut c_void, *const c_char, *mut c_int, *mut u8, *mut f64, *mut u8, *mut c_int) -> c_int);
        let n = all(f, c"%d %19s %lf [%19[^]]] %x".as_ptr(), &mut a, w.as_mut_ptr(), &mut e, z.as_mut_ptr(), &mut b);
        assert_eq!((n, a, text(&w), e, text(&z), b), (5, 12, "abc", 3.5, "x y", 31));
        let one = f!(c"fscanf", fn(*mut c_void, *const c_char, *mut c_int) -> c_int);
        assert_eq!((one(f, c"%d".as_ptr(), &mut a), a), (1, 7));
        assert_eq!(one(f, c"%d".as_ptr(), &mut a), 0);
        assert_eq!((one(f, c" second %d".as_ptr(), &mut a), a), (1, 9));
        assert_eq!(one(f, c"%d".as_ptr(), &mut a), -1);
        let freopen = f!(c"freopen", fn(*const c_char, *const c_char, *mut c_void) -> *mut c_void);
        let f = freopen(name.as_ptr(), c"r".as_ptr(), f);
        assert_eq!((one(f, c"%d".as_ptr(), &mut a), a), (1, 12));
        assert_eq!((freopen(c"/none/x".as_ptr(), c"r".as_ptr(), f).is_null(), errno()), (true, 2));
    }
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn a_browsers_library_finds_the_rest() {
    /// `struct hostent`.
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Entry {
        name: *const c_char,
        aliases: *const *const c_char,
        family: c_int,
        length: c_int,
        addresses: *const *const [u8; 4],
    }
    // SAFETY: functions of these types, with memory of this test's.
    unsafe {
        let shared = f!(c"ASharedMemory_create", fn(*const c_char, usize) -> c_int)(c"x".as_ptr(), 4096);
        let keep = f!(c"ASharedMemory_setProt", fn(c_int, c_int) -> c_int);
        let mmap = f!(c"mmap", fn(*mut c_void, usize, c_int, c_int, c_int, i64) -> *mut c_void);
        let map = |p| mmap(std::ptr::null_mut(), 4096, p, 1, shared, 0).addr() as isize;
        assert!(map(3) > 0);
        assert_eq!(keep(shared, 1), 0);
        assert_eq!((map(3), errno()), (-1, 1));
        assert!(map(1) > 0);
        assert_eq!((keep(shared, 3), errno()), (-1, 22));
        assert_eq!((keep(9999, 1), errno()), (-1, 9));

        let find_host = f!(c"gethostbyname", fn(*const c_char) -> *const Entry);
        let e = *find_host(c"10.0.2.2".as_ptr());
        assert_eq!((CStr::from_ptr(e.name), e.family, e.length, **e.addresses), (c"10.0.2.2", 2, 4, [10, 0, 2, 2]));
        assert!((*e.aliases).is_null() && (*e.addresses.add(1)).is_null());
        let error = f!(c"__get_h_errno", fn() -> *mut c_int);
        assert_eq!((find_host(c"simee.invalid".as_ptr()).is_null(), *error()), (true, 1));
        assert!(find_host(c"::1".as_ptr()).is_null());
        let back = f!(c"gethostbyaddr", fn(*const [u8; 4], u32, c_int) -> *const Entry);
        assert_eq!(CStr::from_ptr((*back(&[127, 0, 0, 1], 4, 2)).name), c"localhost");
        assert!(back(&[4, 3, 2, 1], 4, 2).is_null());
        assert_eq!(CStr::from_ptr(f!(c"inet_ntoa", fn(u32) -> *const c_char)(0x0100_007f)), c"127.0.0.1");

        let toward = f!(c"nexttoward", fn(f64, std::arch::aarch64::uint64x2_t) -> f64);
        let q = |q: u128| std::mem::transmute::<u128, std::arch::aarch64::uint64x2_t>(q);
        let one = quad::of(1.0);
        assert_eq!([toward(1.0, q(one)), toward(1.0, q(one + 1)), toward(1.0, q(one - 1))], [1.0, 1.0f64.next_up(), 1.0f64.next_down()]);
        assert_eq!(toward(0.0, q(quad::of(-1.0))), -f64::from_bits(1));
        assert!(toward(1.0, q(quad::of(f64::NAN))).is_nan());

        let used = f!(c"mallinfo", fn() -> [usize; 10]);
        let before = used();
        let big = f!(c"malloc", fn(usize) -> *mut c_void)(5_000_000);
        let after = used();
        assert!(after[7] >= before[7] + 4_000_000 && after[4] >= after[7], "{before:?} {after:?}");
        f!(c"free", fn(*mut c_void))(big);
        let exec = f!(c"execv", fn(*const c_char, *const *const c_char) -> c_int);
        let none = [std::ptr::null()];
        assert_eq!((exec(c"/none/x".as_ptr(), none.as_ptr()), errno()), (-1, 2));
        assert_eq!((exec(c"/usr".as_ptr(), none.as_ptr()), errno()), (-1, 13));
        assert!((0..1024).contains(&f!(c"sched_getcpu", fn() -> c_int)()));

        let link = std::env::temp_dir().join(format!("simee-elfload-link-{}", std::process::id()));
        std::os::unix::fs::symlink("nowhere", &link).unwrap();
        let name = CString::new(link.to_str().unwrap()).unwrap();
        assert_eq!(f!(c"lutimes", fn(*const c_char, *const [[i64; 2]; 2]) -> c_int)(name.as_ptr(), &[[100, 5], [200, 6]]), 0);
        assert_eq!(std::os::unix::fs::MetadataExt::mtime(&std::fs::symlink_metadata(&link).unwrap()), 200);
        std::fs::remove_file(&link).unwrap();
    }
}

#[test]
fn a_double_as_a_long_double_keeps_its_place() {
    use std::cmp::Ordering::{Equal, Less};
    let all = [f64::NEG_INFINITY, f64::MIN, -1.5, -f64::MIN_POSITIVE, -f64::from_bits(3), -f64::from_bits(1), 0.0];
    let all: Vec<f64> = all.into_iter().chain(all.iter().rev().skip(1).map(|d| -d)).collect();
    for pair in all.windows(2) {
        assert_eq!(quad::order(quad::of(pair[0]), quad::of(pair[1])), Some(Less), "{pair:?}");
    }
    assert_eq!((quad::order(quad::of(-0.0), quad::of(0.0)), quad::order(quad::of(f64::NAN), 0)), (Some(Equal), None));
}

/// As an Android 16 emulator lists the same file.
#[test]
fn the_phones_fonts_are_listed_in_order() {
    use super::super::bionic::fonts::{axis_count, axis_tag, axis_value, collection, is_italic, listed, locale, path, weight};
    let xml = r#"<familyset version="23"><!-- <font weight="1">no.ttf</font> -->
      <family name="sans-serif">
        <font weight="100" style="normal">Roboto-Regular.ttf
          <axis tag="ital" stylevalue="0" />
          <axis tag="wght" stylevalue="100.5" />
        </font>
        <font weight="700" style="italic">Missing.ttf</font>
      </family>
      <alias name="arial" to="sans-serif" />
      <family lang="ja">
        <font weight="400" style="italic" index="2" postScriptName="NotoSansCJKjp-Regular">NotoSansCJK-Regular.ttc</font>
      </family>
    </familyset>"#;
    let fonts = listed(xml, |name| name != "Missing.ttf");
    assert_eq!(fonts.len(), 2, "{fonts:?}");
    // SAFETY: strings of the fonts', which are still there.
    let string = |s: *const c_char| (!s.is_null()).then(|| unsafe { CStr::from_ptr(s) }.to_str().unwrap().to_string());
    let [a, b] = &fonts[..] else { panic!("two") };
    assert_eq!(
        (string(path(a)), string(path(b))),
        (Some("/system/fonts/Roboto-Regular.ttf".into()), Some("/system/fonts/NotoSansCJK-Regular.ttc".into()))
    );
    assert_eq!((weight(a), is_italic(a), collection(a), string(locale(a)), axis_count(a)), (100, false, 0, None, 2));
    assert_eq!((axis_tag(a, 1).to_be_bytes(), axis_value(a, 1), axis_tag(a, 2)), (*b"wght", 100.5, 0));
    assert_eq!((weight(b), is_italic(b), collection(b), string(locale(b)), axis_count(b)), (400, true, 2, Some("ja".into()), 0));
}

/// `SIMEE_FONTS`: the folder of the image's fonts, `SIMEE_FONTS_LIST`: what a phone answers for each, a line each.
#[test]
#[ignore = "needs the image's fonts and a phone's list of them"]
fn the_images_fonts_are_the_phones() {
    use super::super::bionic::fonts::{axis_count, axis_tag, axis_value, collection, is_italic, listed, locale, path, weight};
    let folder = std::path::PathBuf::from(std::env::var("SIMEE_FONTS").expect("the folder"));
    let xml = std::fs::read_to_string(folder.join("fonts.xml")).expect("fonts.xml");
    // SAFETY: strings of the fonts', which are still there.
    let string = |s: *const c_char| if s.is_null() { "-".into() } else { unsafe { CStr::from_ptr(s) }.to_string_lossy().into_owned() };
    let lines: Vec<String> = listed(&xml, |name| folder.join(name).is_file())
        .iter()
        .map(|f| {
            let axes: Vec<String> = (0..axis_count(f) as u32)
                .map(|n| format!(" {}={}", String::from_utf8_lossy(&axis_tag(f, n).to_be_bytes()), axis_value(f, n)))
                .collect();
            format!(
                "{} w{} i{} c{} l{}{}",
                string(path(f)),
                weight(f),
                u8::from(is_italic(f)),
                collection(f),
                string(locale(f)),
                axes.concat()
            )
        })
        .collect();
    let phone = std::fs::read_to_string(std::env::var("SIMEE_FONTS_LIST").expect("the list")).expect("the list");
    let phone: Vec<&str> = phone.lines().filter(|l| l.starts_with("/system")).collect();
    let differs: Vec<_> = phone.iter().zip(&lines).filter(|(a, b)| *a != b).take(5).collect();
    assert!(differs.is_empty() && phone.len() == lines.len(), "{} and {}: {differs:#?}", phone.len(), lines.len());
}

/// Android's `regex_t`, with a word on each side that nobody may write.
#[repr(C)]
struct Regex {
    before: u64,
    magic: c_int,
    groups: usize,
    end: *const c_char,
    compiled: *mut c_void,
    after: u64,
}

/// A pattern's answer for a text: what `regcomp` or else `regexec` says, the number of groups, and five matches.
fn matched(pattern: &CStr, flags: c_int, text: &CStr, how: c_int, first: [i64; 2]) -> (c_int, usize, [[i64; 2]; 5]) {
    let mut own = Regex { before: 7, magic: 0, groups: 0, end: std::ptr::null(), compiled: std::ptr::null_mut(), after: 7 };
    let preg: *mut c_void = (&raw mut own.magic).cast();
    let mut found = [[9i64; 2]; 5];
    found[0] = first;
    // SAFETY: Android's functions, with its structures and strings that end.
    let answer = unsafe {
        let mut answer = f!(c"regcomp", fn(*mut c_void, *const c_char, c_int) -> c_int)(preg, pattern.as_ptr(), flags);
        if answer == 0 {
            answer = f!(c"regexec", fn(*const c_void, *const c_char, usize, *mut [i64; 2], c_int) -> c_int)(
                preg,
                text.as_ptr(),
                5,
                found.as_mut_ptr(),
                how,
            );
            f!(c"regfree", fn(*mut c_void))(preg);
        }
        answer
    };
    assert_eq!((own.before, own.after), (7, 7), "only its own 32 bytes are written");
    (answer, own.groups, found)
}

#[test]
fn regular_expressions_have_androids_structures_flags_and_errors() {
    const NONE: [i64; 2] = [-1, -1];
    let start = [0, 0];
    assert_eq!(matched(c"(b+)(x)?c", 1, c"aabbcd", 0, start), (0, 2, [[2, 5], [2, 4], NONE, NONE, NONE]));
    assert_eq!(matched(c"^B", 1, c"b", 0, start).0, 1, "REG_NOMATCH");
    assert_eq!(matched(c"^B", 1 | 2, c"b", 0, start).0, 0, "REG_ICASE");
    assert_eq!(matched(c"^b", 1, c"a\nb", 0, start).0, 1);
    assert_eq!(matched(c"^b", 1 | 8, c"a\nb", 0, start).0, 0, "REG_NEWLINE is 8");
    assert_eq!(matched(c"b", 1 | 4, c"ab", 0, start).2[1], [9, 9], "REG_NOSUB is 4: no match is written");
    assert_eq!(matched(c"^a", 1, c"a", 1, start).0, 1, "REG_NOTBOL");
    assert_eq!(matched(c"b", 1, c"abab", 4, [2, 4]).2[0], [3, 4], "REG_STARTEND counts from the string's start");
    assert_eq!(matched(c"(a", 1, c"", 0, start).0, 8, "REG_EPAREN");
    assert_eq!(matched(c"[a", 1, c"", 0, start).0, 7, "REG_EBRACK");
    assert_eq!(matched(c"a", 1 | 0x10, c"a", 0, start).0, 16, "REG_NOSPEC is for basic patterns");
    // SAFETY: as above; the nulls are the point, and the last buffer has three bytes.
    unsafe {
        let compile = f!(c"regcomp", fn(*mut c_void, *const c_char, c_int) -> c_int);
        assert_eq!(compile(std::ptr::null_mut(), c"a".as_ptr(), 1), 16);
        f!(c"regfree", fn(*mut c_void))(std::ptr::null_mut());
        let error = f!(c"regerror", fn(c_int, *const c_void, *mut u8, usize) -> usize);
        let mut to = [0xaau8; 100];
        let n = error(8, std::ptr::null(), to.as_mut_ptr(), 100);
        assert_eq!((text(&to), n), ("parentheses not balanced", 25));
        let mut small = [0xaau8; 4];
        assert_eq!((error(8, std::ptr::null(), small.as_mut_ptr(), 3), small), (25, *b"pa\0\xaa"));
    }
}

#[test]
fn wide_text_names_files_hosts_and_guards_are_androids() {
    // SAFETY: Android's functions, with strings that end and places as large as they are said to be.
    unsafe {
        let narrow = f!(c"wcstombs", fn(*mut u8, *const u32, usize) -> usize);
        let wide = [0x61u32, 0x20ac, 0x1f600, 0];
        let mut to = [0xaau8; 12];
        assert_eq!((narrow(to.as_mut_ptr(), wide.as_ptr(), 12), text(&to)), (8, "a€😀"));
        assert_eq!(narrow(std::ptr::null_mut(), wide.as_ptr(), 0), 8);
        let mut to = [0xaau8; 4];
        assert_eq!((narrow(to.as_mut_ptr(), wide.as_ptr(), 3), to), (1, [0x61, 0xaa, 0xaa, 0xaa]), "a character is whole or not there");
        // Android looks only at a character's size: half of a pair has bytes, and what is past four bytes hasn't.
        assert_eq!((narrow(to.as_mut_ptr(), [0xd800u32, 0].as_ptr(), 4), to), (3, [0xed, 0xa0, 0x80, 0]));
        assert_eq!((narrow(to.as_mut_ptr(), [0x20_0000u32, 0].as_ptr(), 4), errno()), (usize::MAX, 84));
        let graph = f!(c"iswgraph", fn(u32) -> c_int);
        assert_eq!([0x20, 0x21, 0x7f, 0xe9, 0x20ac, 0x3000].map(|c| graph(c) != 0), [false, true, false, true, true, false]);

        let name = f!(c"tmpnam", fn(*mut u8) -> *mut c_char);
        let mut own = [0u8; 1024];
        assert_eq!(name(own.as_mut_ptr()), own.as_mut_ptr().cast());
        let kept = CStr::from_ptr(name(std::ptr::null_mut())).to_str().unwrap().to_owned();
        assert_ne!(text(&own), kept);
        let folder = std::env::var("TMPDIR").unwrap_or("/data/local/tmp".into());
        assert!(kept.starts_with(&format!("{}/tmp.", folder.trim_end_matches('/'))), "{kept}");
        let path = CString::new(kept.clone()).unwrap();
        let file = f!(c"creat", fn(*const c_char, u32) -> c_int)(path.as_ptr(), 0o600);
        assert!(file >= 0);
        assert_eq!(f!(c"write", fn(c_int, *const c_void, usize) -> isize)(file, c"ab".as_ptr().cast(), 2), 2);
        assert_eq!(f!(c"close", fn(c_int) -> c_int)(file), 0);
        assert_eq!(std::fs::read(&kept).unwrap(), b"ab");
        std::fs::remove_file(&kept).unwrap();

        type Found = [*const c_void; 4];
        let host = f!(c"gethostbyname_r", fn(*const c_char, *mut Found, *mut u8, usize, *mut *const Found, *mut c_int) -> c_int);
        let (mut entry, mut buffer, mut to, mut why) = ([std::ptr::null(); 4], [0u8; 65], std::ptr::null(), 0);
        // From an odd address: what is in the buffer is aligned all the same.
        assert_eq!(host(c"10.1.2.3".as_ptr(), &mut entry, buffer.as_mut_ptr().add(1), 64, &mut to, &mut why), 0);
        assert!(std::ptr::eq(to, &entry));
        let addresses = entry[3].cast::<*const [u8; 4]>();
        assert!(addresses.is_aligned());
        assert_eq!((*addresses.read(), addresses.add(1).read().is_null()), ([10, 1, 2, 3], true));
        assert_eq!(CStr::from_ptr(entry[0].cast()), c"10.1.2.3");
        assert_eq!((host(c"10.1.2.3".as_ptr(), &mut entry, buffer.as_mut_ptr(), 8, &mut to, &mut why), to.is_null(), why), (34, true, -1));
        assert_eq!(host(std::ptr::null(), &mut entry, buffer.as_mut_ptr(), 64, &mut to, &mut why), 22);

        let mut attributes = [0u64; 7];
        let mut size = 0usize;
        assert_eq!(f!(c"pthread_attr_init", fn(*mut u64) -> c_int)(attributes.as_mut_ptr()), 0);
        assert_eq!(f!(c"pthread_attr_setguardsize", fn(*mut u64, usize) -> c_int)(attributes.as_mut_ptr(), 12345), 0);
        assert_eq!(f!(c"pthread_attr_getguardsize", fn(*const u64, *mut usize) -> c_int)(attributes.as_ptr(), &mut size), 0);
        assert_eq!(size, 12345);
    }
}
