//! What a process asks about itself: its limits, its usage, its name, the system's properties.

use std::cell::RefCell;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::sync::atomic::{AtomicPtr, Ordering::Relaxed};

use super::{put, same_but_errno, set_errno, unsupported};
use crate::sys;

/// The Mac's number for each of Android's limits, 0 to 8: CPU, FSIZE, DATA, STACK, CORE, RSS, NPROC, NOFILE, MEMLOCK. AS is
/// RSS's on a Mac.
const LIMITS: [c_int; 10] = [0, 1, 2, 3, 4, 5, 7, 8, 6, 5];
const NO_LIMIT: u64 = i64::MAX as u64;

fn limit(n: c_int) -> Option<c_int> {
    let mac = usize::try_from(n).ok().and_then(|n| LIMITS.get(n)).copied();
    if mac.is_none() {
        set_errno(22);
    }
    mac
}
pub unsafe extern "C" fn getrlimit(n: c_int, to: *mut [u64; 2]) -> c_int {
    let Some(n) = limit(n) else { return -1 };
    let mut had = [0; 2];
    let r = put(unsafe { sys::getrlimit(n, &mut had) });
    if r == 0 {
        unsafe { to.write(had.map(|l| if l == NO_LIMIT { u64::MAX } else { l })) };
    }
    r
}
pub unsafe extern "C" fn setrlimit(n: c_int, new: *const [u64; 2]) -> c_int {
    let Some(n) = limit(n) else { return -1 };
    let new = unsafe { *new }.map(|l| l.min(NO_LIMIT));
    put(unsafe { sys::setrlimit(n, &new) })
}

/// The same numbers in the same places, but for the most memory it had, which Android counts in KiB.
pub unsafe extern "C" fn getrusage(who: c_int, to: *mut [i64; 18]) -> c_int {
    let mut had = [0i64; 18];
    let r = put(unsafe { sys::getrusage(who, &mut had) });
    if r == 0 {
        // A Mac's microseconds are half as wide.
        had[1] &= 0xffff_ffff;
        had[3] &= 0xffff_ffff;
        had[4] /= 1024;
        unsafe { to.write(had) };
    }
    r
}

pub unsafe extern "C" fn prctl(option: c_int, a: u64) -> c_int {
    match option {
        // Whether the process may be traced or dumped, and by whom, and the names of its memory: said and not used.
        3 => 1,
        4 | 0x5961_6d61 | 0x5356_4d41 => 0,
        // PR_SET_NAME, which cuts a name off where it has to end.
        15 => {
            let name = unsafe { CStr::from_ptr(a as *const c_char) }.to_bytes();
            let name = CString::new(&name[..name.len().min(15)]).unwrap_or_default();
            unsafe { super::threads::setname(sys::pthread_self(), name.as_ptr()) };
            0
        }
        // PR_GET_NAME, of 16 bytes
        16 => {
            unsafe { sys::pthread_getname_np(sys::pthread_self(), a as *mut c_char, 16) };
            0
        }
        // PR_GET_NO_NEW_PRIVS, PR_SET_NO_NEW_PRIVS, and PR_GET_SECCOMP: an app has a filter
        39 => 1,
        38 => 0,
        21 => 2,
        _ => unsupported("prctl", "the option", i64::from(option)),
    }
}

/// `struct prop_info`, for the one property there is.
pub static SDK: u32 = 36;
pub unsafe extern "C" fn property_find(name: *const c_char) -> *const u32 {
    if unsafe { CStr::from_ptr(name) } == super::SDK_NAME { &raw const SDK } else { std::ptr::null() }
}
type Told = unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char, u32);
pub unsafe extern "C" fn property_read(_property: *const u32, told: Told, cookie: *mut c_void) {
    unsafe { told(cookie, super::SDK_NAME.as_ptr(), super::SDK_VALUE.as_ptr(), 0) };
}

/// GNU's, for C++, and POSIX's do the same but for a path that ends in `/`; both of bionic's are POSIX's.
fn part(path: *const c_char, of: fn(&[u8]) -> &[u8]) -> *mut c_char {
    thread_local!(static ANSWER: RefCell<CString> = RefCell::default());
    let path = if path.is_null() { b"" } else { unsafe { CStr::from_ptr(path) }.to_bytes() };
    let end = path.iter().rposition(|&b| b != b'/').map_or(path.len().min(1), |n| n + 1);
    let found = CString::new(of(&path[..end])).unwrap_or_default();
    let answer = ANSWER.try_with(|a| {
        *a.borrow_mut() = found;
        a.borrow().as_ptr().cast_mut()
    });
    answer.unwrap_or(std::ptr::null_mut())
}
pub unsafe extern "C" fn basename(path: *const c_char) -> *mut c_char {
    part(path, |p| match p {
        b"" => b".",
        b"/" => b"/",
        _ => p.rsplit(|&b| b == b'/').next().unwrap_or_default(),
    })
}
pub unsafe extern "C" fn dirname(path: *const c_char) -> *mut c_char {
    part(path, |p| {
        let Some(last) = p.iter().rposition(|&b| b == b'/') else { return b"." };
        let end = p[..last].iter().rposition(|&b| b != b'/').map_or(1, |n| n + 1);
        &p[..end]
    })
}

pub unsafe extern "C" fn memalign(align: usize, size: usize) -> *mut c_void {
    let mut at = std::ptr::null_mut();
    match unsafe { sys::posix_memalign(&mut at, align.next_power_of_two().max(16), size) } {
        0 => at,
        e => {
            set_errno(super::error(e));
            std::ptr::null_mut()
        }
    }
}
pub unsafe extern "C" fn aligned_alloc(align: usize, size: usize) -> *mut c_void {
    if !align.is_power_of_two() || !size.is_multiple_of(align) {
        set_errno(22);
        return std::ptr::null_mut();
    }
    unsafe { memalign(align, size) }
}

/// MS_ASYNC and MS_INVALIDATE have the same numbers.
pub unsafe extern "C" fn msync(at: *mut c_void, size: usize, flags: c_int) -> c_int {
    let flags = flags & 3 | if flags & 4 != 0 { 0x10 } else { 0 };
    put(unsafe { sys::msync(at, size, flags) })
}

/// A library finds the size of a page by asking for addresses that may be inside one, which a Mac answers and Linux doesn't.
pub unsafe extern "C" fn mincore(at: *mut c_void, size: usize, to: *mut c_char) -> c_int {
    let page = super::maps::getpagesize() as usize;
    if !at.addr().is_multiple_of(page) {
        set_errno(22);
        return -1;
    }
    let answer = put(unsafe { sys::mincore(at, size, to) });
    if answer == 0 {
        for i in 0..size.div_ceil(page) {
            // The other bits are a Mac's own.
            unsafe { *to.add(i) &= 1 };
        }
    }
    answer
}

/// Makes a file longer, or leaves it: what is reserved past its end isn't. Anything else is what some of Linux's file
/// systems don't do either.
pub unsafe extern "C" fn fallocate(file: c_int, mode: c_int, from: i64, size: i64) -> c_int {
    if from < 0 || size <= 0 {
        set_errno(22);
        return -1;
    }
    if !(0..=1).contains(&mode) {
        set_errno(95);
        return -1;
    }
    let is = unsafe { super::files::length(file) };
    let Some(is) = is else { return -1 };
    let end = from.saturating_add(size);
    if mode == 1 || end <= is { 0 } else { put(unsafe { sys::ftruncate(file, end) }) }
}
/// Answers the error's number.
pub unsafe extern "C" fn posix_fallocate(file: c_int, from: i64, size: i64) -> c_int {
    let before = super::errno();
    let r = unsafe { fallocate(file, 0, from, size) };
    let e = if r == 0 { 0 } else { super::errno() };
    set_errno(before);
    e
}
/// Hints about how a file will be read.
pub extern "C" fn posix_fadvise(_file: c_int, _from: i64, _size: i64, _advice: c_int) -> c_int {
    0
}
pub extern "C" fn readahead(_file: c_int, _from: i64, _size: usize) -> isize {
    0
}

same_but_errno! {
    flock(file: c_int, how: c_int) -> c_int;
}
pub unsafe extern "C" fn property_copy(_property: *const u32, name: *mut c_char, value: *mut c_char) -> c_int {
    unsafe {
        if !name.is_null() {
            sys::strlcpy(name, super::SDK_NAME.as_ptr(), 32);
        }
        sys::strlcpy(value, super::SDK_VALUE.as_ptr(), 92);
    }
    super::SDK_VALUE.count_bytes() as c_int
}

/// Every thread has the same share here: Android's nice values are for a phone's, and a Mac's own are left alone.
pub extern "C" fn getpriority(_which: c_int, _who: u32) -> c_int {
    0
}
pub extern "C" fn setpriority(_which: c_int, _who: u32, _nice: c_int) -> c_int {
    0
}
/// SCHED_OTHER, whose one priority is 0.
pub unsafe extern "C" fn getschedparam(_thread: *mut c_void, policy: *mut c_int, priority: *mut c_int) -> c_int {
    unsafe {
        policy.write(0);
        priority.write(0);
    }
    0
}
/// An app may not have a real-time one: EPERM.
pub unsafe extern "C" fn setschedparam(_thread: *mut c_void, policy: c_int, _priority: *const c_int) -> c_int {
    if policy == 0 { 0 } else { 1 }
}
pub extern "C" fn getscheduler(_process: c_int) -> c_int {
    0
}
/// SCHED_FIFO and SCHED_RR have 1 to 99.
pub extern "C" fn priority_most(policy: c_int) -> c_int {
    if matches!(policy, 1 | 2) { 99 } else { 0 }
}
pub extern "C" fn priority_least(policy: c_int) -> c_int {
    c_int::from(matches!(policy, 1 | 2))
}

/// Each `ATrace_` function, whose one answer is whether a trace is being made.
pub extern "C" fn trace() -> bool {
    false
}

/// Its flags have the same numbers on both sides.
pub unsafe extern "C" fn fnmatch(pattern: *const c_char, name: *const c_char, flags: c_int) -> c_int {
    if flags & !0x1f != 0 {
        super::unsupported("fnmatch", "the flags", i64::from(flags));
    }
    unsafe { sys::fnmatch(pattern, name, flags) }
}
pub unsafe extern "C" fn usable(at: *const c_void) -> usize {
    if at.is_null() { 0 } else { unsafe { sys::malloc_size(at) } }
}
pub unsafe extern "C" fn memrchr(s: *const c_void, c: c_int, n: usize) -> *const c_void {
    let all = if n == 0 { &[] } else { unsafe { std::slice::from_raw_parts(s.cast::<u8>(), n) } };
    all.iter().rposition(|b| *b == c as u8).map_or(std::ptr::null(), |i| unsafe { s.byte_add(i) })
}
pub unsafe extern "C" fn perror(what: *const c_char) {
    let why = crate::errno::name(super::errno());
    let what = if what.is_null() { "".into() } else { unsafe { CStr::from_ptr(what) }.to_string_lossy() };
    say!("{what}{}{why}", if what.is_empty() { "" } else { ": " });
}
/// A wish of which processors to run on, which a Mac's system takes from no one.
pub extern "C" fn setaffinity(_process: c_int, _size: usize, _set: *const c_void) -> c_int {
    0
}
/// Where the variable `environ` is, which a library may read by itself.
pub fn environ() -> *mut *mut *mut c_char {
    unsafe { sys::_NSGetEnviron() }
}
/// Where the variable `__progname` is: what `getprogname` answers.
pub fn name() -> *mut *mut c_char {
    static NAME: AtomicPtr<c_char> = AtomicPtr::new(std::ptr::null_mut());
    // SAFETY: it takes nothing, and its answer stays for as long as the process.
    NAME.store(unsafe { sys::getprogname() }.cast_mut(), Relaxed);
    NAME.as_ptr()
}

/// Of the environment, what every phone's has: ART needs the host's own values, and a library looks for Android's files by them.
pub unsafe extern "C" fn getenv(name: *const c_char) -> *mut c_char {
    // SAFETY: a string, says the caller.
    let phones = match unsafe { CStr::from_ptr(name) }.to_bytes() {
        b"ANDROID_ROOT" => c"/system",
        b"ANDROID_DATA" => c"/data",
        // SAFETY: the same string.
        _ => return unsafe { sys::getenv(name) },
    };
    phones.as_ptr().cast_mut()
}

super::same_but_errno! {
    setenv(name: *const c_char, value: *const c_char, replace: c_int) -> c_int;
    unsetenv(name: *const c_char) -> c_int;
    putenv(given: *mut c_char) -> c_int;
    mkdtemp(name: *mut c_char) -> *mut c_char;
    mlock(at: *const c_void, size: usize) -> c_int;
    munlock(at: *const c_void, size: usize) -> c_int;
}
/// Two `struct timeval`s, whose second numbers are `long`s on Android and `int`s here. The kinds have the same numbers.
pub unsafe extern "C" fn setitimer(which: c_int, new: *const [[i64; 2]; 2], old: *mut [[i64; 2]; 2]) -> c_int {
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct Time(i64, i32);
    unsafe extern "C" {
        fn setitimer(which: c_int, new: *const [Time; 2], old: *mut [Time; 2]) -> c_int;
    }
    // One that is no count of microseconds stays one: -1.
    let new = unsafe { new.as_ref() }.map(|t| t.map(|[s, us]| Time(s, i32::try_from(us).unwrap_or(-1))));
    let mut was = [Time::default(); 2];
    let r = put(unsafe { setitimer(which, new.as_ref().map_or(std::ptr::null(), std::ptr::from_ref), &mut was) });
    if r == 0 && !old.is_null() {
        unsafe { *old = was.map(|Time(s, us)| [s, us.into()]) };
    }
    r
}
/// SIGALRM comes as any signal does, and what was left of an earlier one is the answer.
pub extern "C" fn alarm(seconds: u32) -> u32 {
    unsafe extern "C" {
        safe fn alarm(seconds: u32) -> u32;
    }
    alarm(seconds)
}
/// ENOSYS, what `fork` answers where there is none: a copy of this process would have its memory and none of its threads,
/// ART's included, and the sandbox starts nothing.
pub extern "C" fn fork() -> c_int {
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| say!("a library asked for a process of its own (fork): there is none here"));
    set_errno(38);
    -1
}

/// EACCES, as for a program an app may not start: the sandbox starts none.
pub unsafe extern "C" fn execve(path: *const c_char, _arguments: *const *const c_char, _environment: *const *const c_char) -> c_int {
    if unsafe { super::files::access(path, 0) } == 0 {
        say!("a library asked to become another program (exec): there is none here");
        set_errno(13);
    }
    -1
}
pub unsafe extern "C" fn execv(path: *const c_char, arguments: *const *const c_char) -> c_int {
    unsafe { execve(path, arguments, std::ptr::null()) }
}
/// `struct mallinfo`, as Android's allocator fills it: what was taken, twice, and what of it is free, twice, and in use.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct HeapUse {
    pub arena: usize,
    pub free_chunks: usize,
    pub small_free: usize,
    pub maps: usize,
    pub taken: usize,
    pub also_taken: usize,
    pub also_free: usize,
    pub used: usize,
    pub free: usize,
    pub top: usize,
}
pub extern "C" fn mallinfo() -> HeapUse {
    let mut h = sys::Heap::default();
    // SAFETY: null is every zone, and a place for the answer.
    unsafe { sys::malloc_zone_statistics(std::ptr::null_mut(), &mut h) };
    let free = h.taken.saturating_sub(h.used);
    HeapUse { taken: h.taken, also_taken: h.taken, also_free: free, used: h.used, free, ..HeapUse::default() }
}
pub extern "C" fn getcpu() -> c_int {
    let mut n = 0;
    // SAFETY: a place for one.
    let e = unsafe { sys::pthread_cpu_number_np(&mut n) };
    if e == 0 { n as c_int } else { 0 }
}

/// EPERM, as where a process may not be traced.
pub extern "C" fn ptrace(_request: c_int, _process: c_int, _at: *mut c_void, _data: *mut c_void) -> i64 {
    set_errno(1);
    -1
}

/// ECHILD: a library can't start a process here, so it has none to wait for.
pub extern "C" fn waitpid(_process: c_int, _status: *mut c_int, _options: c_int) -> c_int {
    set_errno(10);
    -1
}
pub extern "C" fn wait(status: *mut c_int) -> c_int {
    waitpid(-1, status, 0)
}
/// Every processor, a bit for each.
pub unsafe extern "C" fn getaffinity(_process: c_int, size: usize, to: *mut u8) -> c_int {
    let many = std::thread::available_parallelism().map_or(1, usize::from);
    if size * 8 < many || !size.is_multiple_of(8) {
        set_errno(22);
        return -1;
    }
    let set = unsafe { std::slice::from_raw_parts_mut(to, size) };
    for (i, byte) in set.iter_mut().enumerate() {
        *byte = (0..8).filter(|bit| i * 8 + bit < many).fold(0, |all, bit| all | 1 << bit);
    }
    0
}
pub unsafe extern "C" fn cpu_count(size: usize, set: *const u8) -> c_int {
    unsafe { std::slice::from_raw_parts(set, size) }.iter().map(|b| b.count_ones() as c_int).sum()
}
pub unsafe extern "C" fn getparam(_process: c_int, to: *mut c_int) -> c_int {
    unsafe { to.write(0) };
    0
}
/// SCHED_OTHER, SCHED_BATCH and SCHED_IDLE are an app's to choose, a real-time one is not: EPERM.
pub unsafe extern "C" fn setscheduler(_process: c_int, policy: c_int, _priority: *const c_int) -> c_int {
    if matches!(policy, 0 | 3 | 5) {
        return 0;
    }
    set_errno(1);
    -1
}
/// It answers the error's number.
pub unsafe extern "C" fn clock_nanosleep(clock: c_int, flags: c_int, time: *const sys::TimeSpec, left: *mut sys::TimeSpec) -> c_int {
    let mut time = unsafe { *time };
    if flags & 1 != 0 {
        let mut now = sys::TimeSpec::default();
        if unsafe { super::threads::clock_gettime(clock, &mut now) } != 0 {
            return 22;
        }
        let wait = (time.seconds - now.seconds) * 1_000_000_000 + time.nanoseconds - now.nanoseconds;
        if wait <= 0 {
            return 0;
        }
        time = sys::TimeSpec { seconds: wait / 1_000_000_000, nanoseconds: wait % 1_000_000_000 };
    }
    let left = if flags & 1 == 0 { left } else { std::ptr::null_mut() };
    if unsafe { sys::nanosleep((&raw const time).cast(), left.cast()) } == 0 { 0 } else { super::error(super::errno()) }
}
/// A hint: POSIX_MADV_DONTNEED leaves what is there, unlike `madvise`'s.
pub extern "C" fn posix_madvise(_at: *mut c_void, _size: usize, advice: c_int) -> c_int {
    if (0..=4).contains(&advice) { 0 } else { 22 }
}
pub extern "C" fn api_level() -> c_int {
    SDK as c_int
}
pub unsafe extern "C" fn getrandom(to: *mut c_void, size: usize, _flags: u32) -> isize {
    unsafe { sys::arc4random_buf(to, size) };
    size as isize
}
pub unsafe extern "C" fn getentropy(to: *mut c_void, size: usize) -> c_int {
    if size > 256 {
        set_errno(5);
        return -1;
    }
    unsafe { sys::arc4random_buf(to, size) };
    0
}
/// A file of the app's that has no name any more: memory that can be mapped twice and given to another.
pub unsafe extern "C" fn memfd_create(_name: *const c_char, flags: u32) -> c_int {
    // MFD_CLOEXEC, and MFD_ALLOW_SEALING, whose seals `fcntl` refuses.
    if flags & !3 != 0 {
        set_errno(22);
        return -1;
    }
    let path = std::env::temp_dir().join("simee-memory-XXXXXX");
    let mut path = std::os::unix::ffi::OsStringExt::into_vec(path.into_os_string());
    path.push(0);
    unsafe {
        let file = super::files::mkstemp(path.as_mut_ptr().cast());
        if file >= 0 {
            super::files::unlink(path.as_ptr().cast());
            sys::fcntl(file, 2, 1 as c_int);
        }
        file
    }
}
pub unsafe extern "C" fn shared_create(name: *const c_char, size: usize) -> c_int {
    if size == 0 {
        set_errno(22);
        return -1;
    }
    let file = unsafe { memfd_create(name, 0) };
    if file >= 0 && unsafe { super::files::ftruncate(file, size as i64) } != 0 {
        unsafe { sys::close(file) };
        return -1;
    }
    file
}
pub unsafe extern "C" fn shared_size(file: c_int) -> usize {
    unsafe { super::files::length(file) }.map_or(0, |n| n as usize)
}
/// Shared memory that may no longer be mapped in every way: its file, and PROT_ bits that are left.
static LEFT: std::sync::Mutex<Vec<((i32, u64), c_int)>> = std::sync::Mutex::new(Vec::new());

/// The bits of [`shared_set_protection`] that are left for a file.
pub fn shared_protection(file: c_int) -> c_int {
    let left = LEFT.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if left.is_empty() {
        return 7;
    }
    let Some(which) = super::files::which(file) else { return 7 };
    left.iter().find(|l| l.0 == which).map_or(7, |l| l.1)
}
/// Ways to map it can only be taken away.
pub extern "C" fn shared_set_protection(file: c_int, protection: c_int) -> c_int {
    let Some(which) = super::files::which(file) else {
        set_errno(9);
        return -1;
    };
    if protection & !shared_protection(file) != 0 {
        set_errno(22);
        return -1;
    }
    let mut left = LEFT.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    left.retain(|l| l.0 != which);
    left.push((which, protection));
    0
}
/// ENOTTY: no file here is a terminal.
pub extern "C" fn no_terminal(_file: c_int) -> c_int {
    set_errno(25);
    -1
}
/// As `setpriority`.
pub extern "C" fn nice(_more: c_int) -> c_int {
    0
}
/// Android's `struct sysinfo`: seconds since the start, loads, then memory in units of one byte.
#[repr(C)]
pub struct SystemInfo {
    uptime: i64,
    loads: [u64; 3],
    memory: [u64; 6],
    processes: u16,
    high: [u64; 2],
    unit: u32,
}
/// The memory a phone of 8 GB has, half of it free, as the framework is told; no other process is counted.
pub unsafe extern "C" fn sysinfo(to: *mut SystemInfo) -> c_int {
    let mut now = sys::TimeSpec::default();
    // CLOCK_BOOTTIME.
    if unsafe { super::threads::clock_gettime(7, &mut now) } != 0 {
        return -1;
    }
    let memory = [8 << 30, 4 << 30, 0, 0, 0, 0];
    unsafe { to.write(SystemInfo { uptime: now.seconds, loads: [0; 3], memory, processes: 1, high: [0; 2], unit: 1 }) };
    0
}

/// Rounding, which the Mac numbers by the processor's bits: nearest, up, down, towards zero.
pub extern "C" fn fegetround() -> c_int {
    // SAFETY: it reads the processor's setting.
    unsafe { sys::fegetround() >> 22 & 3 }
}
pub extern "C" fn fesetround(how: c_int) -> c_int {
    if !(0..=3).contains(&how) {
        return -1;
    }
    // SAFETY: one of the four, for this thread.
    unsafe { sys::fesetround(how << 22) }
}

/// `APerformanceHintManager`, and the session it gives: an address each, that nothing is behind.
static HINTS: [u64; 2] = [0; 2];
pub extern "C" fn hints() -> *const u64 {
    &raw const HINTS[0]
}
pub extern "C" fn hint_session(_manager: *const u64, _threads: *const c_int, _count: usize, _target: i64) -> *const u64 {
    &raw const HINTS[1]
}
/// An emulator's: a millisecond.
pub extern "C" fn hint_rate(_manager: *const u64) -> i64 {
    1_000_000
}
pub extern "C" fn hinted(_session: *const u64, _nanoseconds: i64) -> c_int {
    0
}
pub extern "C" fn hint_over(_session: *const u64) {}
