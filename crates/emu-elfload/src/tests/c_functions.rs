//! Android's C functions on x86-64 Linux that glibc can't be given the library's objects for (semaphores, `sysconf`'s
//! numbers, signals), called by name as a library's code would call them, on objects of Android's size with guard bytes
//! around them: the answers, `errno`, and that nothing outside the object is written.

use std::ffi::{CStr, c_int};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use crate::bionic;

fn address(name: &CStr) -> usize {
    bionic::find(name).unwrap_or_else(|| panic!("{name:?} has no function")) as usize
}

macro_rules! f {
    ($name:expr, $t:ty) => {
        std::mem::transmute::<usize, $t>(address($name))
    };
}

fn errno() -> c_int {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

const EAGAIN: c_int = 11;
const EINVAL: c_int = 22;
const EOVERFLOW: c_int = 75;
const ETIMEDOUT: c_int = 110;
const GUARD: u8 = 0xa5;

/// Bionic's 16-byte `sem_t`, between bytes that a function that thinks it is glibc's 32 would overwrite.
#[repr(C, align(4))]
struct Guarded {
    before: [u8; 32],
    sem: [u32; 4],
    after: [u8; 32],
}

impl Guarded {
    fn new() -> Self {
        Guarded { before: [GUARD; 32], sem: [0xdead_beef; 4], after: [GUARD; 32] }
    }
    fn at(&mut self) -> *mut u32 {
        self.sem.as_mut_ptr()
    }
    fn intact(&self) {
        assert_eq!((self.before, self.after), ([GUARD; 32], [GUARD; 32]), "something wrote outside the object");
    }
}

type Init = unsafe extern "C" fn(*mut u32, c_int, u32) -> c_int;
type Op = unsafe extern "C" fn(*mut u32) -> c_int;
type Timed = unsafe extern "C" fn(*mut u32, *const [i64; 2]) -> c_int;
type Value = unsafe extern "C" fn(*mut u32, *mut c_int) -> c_int;

fn realtime_in(wait: Duration) -> [i64; 2] {
    let at = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap() + wait;
    [at.as_secs() as i64, i64::from(at.subsec_nanos())]
}

#[test]
fn a_semaphore_is_bionics_sixteen_bytes_and_counts() {
    let mut s = Guarded::new();
    // SAFETY: functions of the library, on an object of its size.
    unsafe {
        let init = f!(c"sem_init", Init);
        let (trywait, post, destroy) = (f!(c"sem_trywait", Op), f!(c"sem_post", Op), f!(c"sem_destroy", Op));
        let getvalue = f!(c"sem_getvalue", Value);
        assert_eq!(init(s.at(), 0, 2), 0);
        // Bionic keeps the value in the upper 31 bits of the first word, and the other three words are not its own.
        assert_eq!(s.sem[0], 2 << 1);
        let mut v = -7;
        assert_eq!((getvalue(s.at(), &mut v), v), (0, 2));
        assert_eq!([trywait(s.at()), trywait(s.at())], [0, 0]);
        assert_eq!((trywait(s.at()), errno()), (-1, EAGAIN));
        assert_eq!((getvalue(s.at(), &mut v), v), (0, 0));
        assert_eq!(post(s.at()), 0);
        assert_eq!((getvalue(s.at(), &mut v), v), (0, 1));
        assert_eq!(destroy(s.at()), 0);
        // A semaphore shared by processes has the low bit.
        assert_eq!(init(s.at(), 1, 5), 0);
        assert_eq!(s.sem[0], 5 << 1 | 1);
        assert_eq!(post(s.at()), 0);
        assert_eq!(s.sem[0], 6 << 1 | 1);
        // The most it counts to, and one more.
        assert_eq!((init(s.at(), 0, 0x4000_0000), errno()), (-1, EINVAL));
        assert_eq!(init(s.at(), 0, 0x3fff_ffff), 0);
        assert_eq!((post(s.at()), errno()), (-1, EOVERFLOW));
        assert_eq!((getvalue(s.at(), &mut v), v), (0, 0x3fff_ffff));
    }
    s.intact();
    assert_eq!(s.sem[1..], [0xdead_beef; 3], "the words after the count are the library's");
}

#[test]
fn a_timed_wait_takes_a_count_first_and_times_out_after_the_time() {
    let mut s = Guarded::new();
    // SAFETY: as above.
    unsafe {
        let (init, timedwait) = (f!(c"sem_init", Init), f!(c"sem_timedwait", Timed));
        let post = f!(c"sem_post", Op);
        assert_eq!(init(s.at(), 0, 1), 0);
        // POSIX: a count is taken before the time is looked at, so even an invalid or past time succeeds.
        assert_eq!(timedwait(s.at(), &[-1, 2_000_000_000]), 0);
        // With none, an invalid time is refused, and a time in the past is a timeout.
        assert_eq!((timedwait(s.at(), &[0, 1_000_000_000]), errno()), (-1, EINVAL));
        assert_eq!((timedwait(s.at(), &[0, -1]), errno()), (-1, EINVAL));
        assert_eq!((timedwait(s.at(), &[-1, 0]), errno()), (-1, ETIMEDOUT));
        let start = Instant::now();
        assert_eq!((timedwait(s.at(), &realtime_in(Duration::from_millis(80))), errno()), (-1, ETIMEDOUT));
        assert!(start.elapsed() >= Duration::from_millis(80), "{:?}", start.elapsed());
        assert!(start.elapsed() < Duration::from_secs(5));
        // A post that arrives before the time ends the wait.
        let at = s.at() as usize;
        let poster = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            post(at as *mut u32)
        });
        let start = Instant::now();
        assert_eq!(timedwait(s.at(), &realtime_in(Duration::from_secs(20))), 0);
        assert!(start.elapsed() < Duration::from_secs(10));
        assert_eq!(poster.join().unwrap(), 0);
    }
    s.intact();
}

#[test]
fn threads_wait_and_a_post_wakes_each() {
    let s = Arc::new(std::sync::Mutex::new(Box::new(Guarded::new())));
    let at = s.lock().unwrap().at() as usize;
    // SAFETY: as above.
    let (wait, post, init) = unsafe { (f!(c"sem_wait", Op), f!(c"sem_post", Op), f!(c"sem_init", Init)) };
    // SAFETY: the object lives as long as `s`, which every thread holds.
    assert_eq!(unsafe { init(at as *mut u32, 0, 0) }, 0);
    let done = Arc::new(AtomicU32::new(0));
    let waiters: Vec<_> = (0..4)
        .map(|_| {
            let (s, done) = (s.clone(), done.clone());
            std::thread::spawn(move || {
                let _keep = s;
                // SAFETY: as above.
                assert_eq!(unsafe { wait(at as *mut u32) }, 0);
                done.fetch_add(1, Ordering::SeqCst);
            })
        })
        .collect();
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(done.load(Ordering::SeqCst), 0, "a wait on a count of 0 returned");
    for n in 1..=4 {
        // SAFETY: as above.
        assert_eq!(unsafe { post(at as *mut u32) }, 0);
        let start = Instant::now();
        while done.load(Ordering::SeqCst) < n {
            assert!(start.elapsed() < Duration::from_secs(10), "post {n} woke no one");
            std::thread::sleep(Duration::from_millis(2));
        }
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(done.load(Ordering::SeqCst), n, "one post lets one wait through");
    }
    for w in waiters {
        w.join().unwrap();
    }
    s.lock().unwrap().intact();
    let mut v = -1;
    // SAFETY: as above.
    unsafe { assert_eq!((f!(c"sem_getvalue", Value)(at as *mut u32, &mut v), v), (0, 0)) };
}

type Sysconf = unsafe extern "C" fn(c_int) -> i64;

unsafe extern "C" {
    fn getrlimit(resource: c_int, to: *mut [u64; 2]) -> c_int;
    fn sysconf(name: c_int) -> i64;
}

fn limit(resource: c_int) -> i64 {
    let mut rl = [0u64; 2];
    // SAFETY: room for `rlimit`.
    assert_eq!(unsafe { getrlimit(resource, &mut rl) }, 0);
    rl[0] as i64
}

/// Bionic's numbers (`bits/sysconf.h`), and the answers `sysconf.cpp` of Android 16 gives: the host's where it computes.
#[test]
fn sysconf_takes_bionics_numbers() {
    // SAFETY: the library's function and glibc's, called with numbers.
    unsafe {
        let sc = f!(c"sysconf", Sysconf);
        // What glibc's own numbers 30, 84 and 2 would be: the same questions, under bionic's numbers.
        assert_eq!([sc(0x27), sc(0x28)], [sysconf(30); 2]);
        assert_eq!(sc(0x27), 4096);
        assert_eq!([sc(0x60), sc(0x61)], [sysconf(83), sysconf(84)]);
        assert_eq!(sc(0x62), sysconf(85));
        assert!(sc(0x62) > 0 && sc(0x63) > 0);
        assert_eq!(sc(0x06), sysconf(2));
        assert_eq!(sc(0x0b), limit(7), "open files: RLIMIT_NOFILE");
        assert_eq!(sc(0x05), limit(6), "processes: RLIMIT_NPROC");
        // The most of a megabyte-sized stack's quarter and 128 KB, and at most 6 MB.
        assert_eq!(sc(0x00), (limit(3) / 4).min(6 << 20).max(131_072));
        // Constants of bionic's headers, where glibc's numbers 0x09, 0x26 and the rest mean other things.
        assert_eq!([sc(0x09), sc(0x26), sc(0x47), sc(0x48), sc(0x4c), sc(0x64), sc(0x19)], [2048, 1024, 1024, 1024, 16384, 200_809, 200_809]);
        assert_eq!([sc(0x0a), sc(0x0c), sc(0x49), sc(0x4e), sc(0x6f), sc(0x4b), sc(0x4a)], [65536, 128, 256, 32, 255, 128, 4]);
        assert_eq!([sc(0x1b), sc(0x25), sc(0x36), sc(0x34), sc(0x9e)], [20, i64::MAX, 0x3fff_ffff, 32, 65]);
        // A feature bionic doesn't have is -1 and leaves `errno`.
        assert_eq!([sc(0x3f), sc(0x53), sc(0x54), sc(0x44), sc(0x39), sc(0x4d)], [-1; 6]);
        assert_eq!([sc(0x8b), sc(0x8c), sc(0x89), sc(0x8a)], [1, 1, -1, -1]);
        // The cache sizes are asked of the host, whose numbers are 185 and up for what bionic calls 0x8f and up.
        for n in 0..15 {
            assert_eq!(sc(0x8f + n), sysconf(185 + n), "cache {n}");
        }
    }
}

#[test]
fn sysconf_refuses_a_number_bionic_has_no_answer_for() {
    // SAFETY: as above.
    unsafe {
        let sc = f!(c"sysconf", Sysconf);
        // bionic's `sysconf` has no case for these: -1 and EINVAL, which glibc's would answer.
        for n in [0x0f, 0x21, 0x2a, 0x2d, 0x56, 0x5f, 0x9f, 0x1000, -1] {
            *libc_errno() = 0;
            assert_eq!((sc(n), errno()), (-1, EINVAL), "{n:#x}");
        }
        // A valid -1 leaves errno alone.
        *libc_errno() = 0;
        assert_eq!((sc(0x3f), errno()), (-1, 0));
    }
}

unsafe extern "C" {
    #[link_name = "__errno_location"]
    fn libc_errno() -> *mut c_int;
}
