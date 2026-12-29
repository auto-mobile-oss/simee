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
        assert_eq!(sc(0x00), (limit(3) / 4).clamp(131_072, 6 << 20));
        // Constants of bionic's headers, where glibc's numbers 0x09, 0x26 and the rest mean other things.
        assert_eq!(
            [sc(0x09), sc(0x26), sc(0x47), sc(0x48), sc(0x4c), sc(0x64), sc(0x19)],
            [2048, 1024, 1024, 1024, 16384, 200_809, 200_809]
        );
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

// Signals. Android's numbers are Linux's, so SIGUSR1 is 10 and SIGUSR2 12 on both sides.

const SIGUSR1: c_int = 10;
const SIGUSR2: c_int = 12;
const SA_SIGINFO: c_int = 4;
const SA_RESTORER: c_int = 0x0400_0000;
const SA_RESTART: c_int = 0x1000_0000;
const SA_RESETHAND: c_int = i32::MIN;
const SIG_ERR: usize = usize::MAX;

/// Android's `struct sigaction` (x86-64): flags, handler, a one-word mask, restorer; 32 bytes, between guards.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Action {
    flags: c_int,
    handler: usize,
    mask: u64,
    restorer: usize,
}

#[repr(C, align(8))]
struct Between<T> {
    before: [u8; 64],
    value: T,
    after: [u8; 64],
}

impl<T> Between<T> {
    fn new(value: T) -> Self {
        Between { before: [GUARD; 64], value, after: [GUARD; 64] }
    }
    fn intact(&self) {
        assert_eq!((self.before, self.after), ([GUARD; 64], [GUARD; 64]), "something wrote outside the object");
    }
}

const _: () = assert!(size_of::<Action>() == 32);

/// The handler, as the address a library passes.
fn handler() -> usize {
    record as *const () as usize
}

/// Handlers and `CALLS` are the process's: one test of signals at a time.
static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn one() -> Quiet {
    let held = ONE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    Quiet::reset();
    Quiet { _held: held }
}

/// What a test leaves behind is put back, for the tests that run in this process after it: the default action of the two
/// signals, and the count.
struct Quiet {
    _held: std::sync::MutexGuard<'static, ()>,
}

impl Quiet {
    fn reset() {
        let none = Action { flags: 0, handler: 0, mask: 0, restorer: 0 };
        // SAFETY: the library's function, on an action of its layout.
        unsafe {
            for n in [SIGUSR1, SIGUSR2] {
                f!(c"sigaction", Sigaction)(n, &none, std::ptr::null_mut());
            }
        }
        CALLS.store(0, Ordering::SeqCst);
    }
}

impl Drop for Quiet {
    fn drop(&mut self) {
        Quiet::reset();
    }
}

type Sigaction = unsafe extern "C" fn(c_int, *const Action, *mut Action) -> c_int;
type Mask = unsafe extern "C" fn(c_int, *const u64, *mut u64) -> c_int;
type Signal = unsafe extern "C" fn(c_int, usize) -> usize;
type Raise = unsafe extern "C" fn(c_int) -> c_int;

static CALLS: AtomicU32 = AtomicU32::new(0);
static SEEN: [AtomicU32; 8] = [const { AtomicU32::new(0) }; 8];

/// What the handler saw: the number it got, `si_signo`, `si_code`, and in `ucontext_t` the program counter, the stack
/// pointer, and the mask in force inside the handler.
extern "C" fn record(n: c_int, info: *const [i32; 4], context: *const u8) {
    // SAFETY: the kernel's `siginfo_t` and `ucontext_t`, which Android's layouts are for x86-64: `uc_mcontext` at 40,
    // its `rsp` and `rip` at 15 and 16 of the registers; `uc_sigmask` at 296.
    unsafe {
        let (signo, code) = ((*info)[0], (*info)[2]);
        let (rsp, rip) = (context.add(40 + 15 * 8).cast::<u64>().read(), context.add(40 + 16 * 8).cast::<u64>().read());
        let saved = context.add(296).cast::<u64>().read();
        SEEN[0].store(n as u32, Ordering::SeqCst);
        SEEN[1].store(signo as u32, Ordering::SeqCst);
        SEEN[2].store(code as u32, Ordering::SeqCst);
        SEEN[3].store(u32::from(rsp != 0 && rip != 0), Ordering::SeqCst);
        SEEN[4].store(saved as u32, Ordering::SeqCst);
        let mut inside = 0u64;
        let mask = f!(c"pthread_sigmask", Mask);
        mask(0, std::ptr::null(), &mut inside);
        SEEN[5].store(inside as u32, Ordering::SeqCst);
    }
    CALLS.fetch_add(1, Ordering::SeqCst);
}

#[test]
fn a_handler_gets_the_number_and_the_kernels_fields_and_the_old_action_reads_back() {
    let _one = one();
    let (new, mut old) = (
        Between::new(Action { flags: SA_SIGINFO | SA_RESTART, handler: handler(), mask: 1 << (SIGUSR2 - 1), restorer: 0 }),
        Between::new(Action { flags: 7, handler: 7, mask: 7, restorer: 7 }),
    );
    // SAFETY: the library's functions on objects of Android's layout.
    unsafe {
        let (sigaction, raise) = (f!(c"sigaction", Sigaction), f!(c"raise", Raise));
        assert_eq!(sigaction(SIGUSR1, &new.value, &mut old.value), 0);
        // What was there: the default, nothing asked, and all 32 bytes of it answered.
        assert_eq!((old.value.handler, old.value.mask, old.value.flags & !SA_RESTORER), (0, 0, 0));
        assert_eq!(raise(SIGUSR1), 0);
        assert_eq!(CALLS.load(Ordering::SeqCst), 1);
        let seen: Vec<u32> = SEEN.iter().map(|s| s.load(Ordering::SeqCst)).collect();
        assert_eq!(seen[..3], [SIGUSR1 as u32, SIGUSR1 as u32, (-6i32) as u32], "number, si_signo, SI_TKILL");
        assert_eq!(seen[3], 1, "the registers of the frame are there");
        assert_eq!(seen[4], 0, "the mask the thread had before the signal");
        // Inside, the signal itself and the action's mask are blocked.
        assert_eq!(u64::from(seen[5]), 1 << (SIGUSR1 - 1) | 1 << (SIGUSR2 - 1));
        // Read back, with nothing new: what was asked, and the restorer the host supplies.
        let mut again = Between::new(Action { flags: 0, handler: 0, mask: 0, restorer: 0 });
        assert_eq!(sigaction(SIGUSR1, std::ptr::null(), &mut again.value), 0);
        assert_eq!(
            (again.value.flags & !SA_RESTORER, again.value.handler, again.value.mask),
            (SA_SIGINFO | SA_RESTART, handler(), 1 << (SIGUSR2 - 1))
        );
        again.intact();
        // Put the old action back, as a library that saved it does: the default again.
        let mut last = Between::new(new.value);
        assert_eq!(sigaction(SIGUSR1, &old.value, &mut last.value), 0);
        assert_eq!(last.value.handler, handler());
        assert_eq!(sigaction(SIGUSR1, std::ptr::null(), &mut again.value), 0);
        assert_eq!(again.value.handler, 0);
        // A number that is none, and the two that can't be handled.
        for n in [0, 65, -1, 9, 19] {
            assert_eq!((sigaction(n, &new.value, std::ptr::null_mut()), errno()), (-1, EINVAL), "{n}");
        }
        new.intact();
        old.intact();
    }
}

#[test]
fn a_blocked_signal_is_held_back_and_comes_when_it_is_unblocked() {
    let _one = one();
    let mut had = Between::new(0xffffu64);
    let mut now = Between::new(0u64);
    let one = 1u64 << (SIGUSR1 - 1);
    CALLS.store(0, Ordering::SeqCst);
    // SAFETY: as above.
    unsafe {
        let (sigaction, raise, sigprocmask) = (f!(c"sigaction", Sigaction), f!(c"raise", Raise), f!(c"sigprocmask", Mask));
        let pthread_sigmask = f!(c"pthread_sigmask", Mask);
        let new = Action { flags: SA_SIGINFO, handler: handler(), mask: 0, restorer: 0 };
        assert_eq!(sigaction(SIGUSR1, &new, std::ptr::null_mut()), 0);
        assert_eq!(sigprocmask(0, &one, &mut had.value), 0);
        assert_eq!(had.value, 0, "nothing was blocked");
        assert_eq!(raise(SIGUSR1), 0);
        assert_eq!(CALLS.load(Ordering::SeqCst), 0, "a blocked signal waits");
        assert_eq!(pthread_sigmask(0, std::ptr::null(), &mut now.value), 0);
        assert_eq!(now.value, one);
        // `how` is not looked at without a set, and is when there is one.
        assert_eq!(sigprocmask(77, std::ptr::null(), &mut now.value), 0);
        assert_eq!((sigprocmask(77, &one, std::ptr::null_mut()), errno()), (-1, EINVAL));
        // `pthread_sigmask` answers the error and leaves `errno`.
        *libc_errno() = 0;
        assert_eq!((pthread_sigmask(77, &one, std::ptr::null_mut()), errno()), (EINVAL, 0));
        assert_eq!(pthread_sigmask(1, &one, &mut had.value), 0);
        assert_eq!(had.value, one);
        assert_eq!(CALLS.load(Ordering::SeqCst), 1, "unblocking delivers it");
        // Set the mask outright.
        let two = 1u64 << (SIGUSR2 - 1);
        assert_eq!(pthread_sigmask(2, &two, std::ptr::null_mut()), 0);
        assert_eq!(pthread_sigmask(2, &0, &mut now.value), 0);
        assert_eq!(now.value, two);
    }
    had.intact();
    now.intact();
}

#[test]
fn bionic_does_not_let_a_library_block_what_it_reserves() {
    let mut now = Between::new(0u64);
    // Real-time signals 34 to 41 (bionic's 3 to 9 above its 32) stay unblocked, whatever the library asks.
    let asked: u64 = (34..=41).fold(1 << (SIGUSR1 - 1), |all, n| all | 1 << (n - 1));
    // SAFETY: as above.
    unsafe {
        let mask = f!(c"pthread_sigmask", Mask);
        assert_eq!(mask(2, &asked, std::ptr::null_mut()), 0);
        assert_eq!(mask(0, std::ptr::null(), &mut now.value), 0);
        assert_eq!(now.value, 1 << (SIGUSR1 - 1));
        // Unblocking one of them removes nothing and a block of it adds nothing.
        assert_eq!(mask(2, &0, std::ptr::null_mut()), 0);
    }
    now.intact();
}

#[test]
fn signal_is_sigaction_with_restart_and_answers_the_old_handler() {
    let _one = one();
    // SAFETY: as above.
    unsafe {
        let (signal, sigaction) = (f!(c"signal", Signal), f!(c"sigaction", Sigaction));
        assert_eq!(signal(SIGUSR2, handler()), 0, "the default");
        assert_eq!(signal(SIGUSR2, 1), handler());
        assert_eq!(signal(SIGUSR2, 0), 1, "ignored");
        let mut now = Between::new(Action { flags: 0, handler: 9, mask: 9, restorer: 9 });
        assert_eq!(signal(SIGUSR2, handler()), 0);
        assert_eq!(sigaction(SIGUSR2, std::ptr::null(), &mut now.value), 0);
        assert_eq!((now.value.flags & !SA_RESTORER, now.value.mask), (SA_RESTART, 0));
        now.intact();
        assert_eq!((signal(9, handler()), errno()), (SIG_ERR, EINVAL));
        assert_eq!((signal(0, handler()), errno()), (SIG_ERR, EINVAL));
    }
}

#[test]
fn a_handler_that_resets_itself_is_called_once() {
    let _one = one();
    CALLS.store(0, Ordering::SeqCst);
    // SAFETY: as above.
    unsafe {
        let (sigaction, raise) = (f!(c"sigaction", Sigaction), f!(c"raise", Raise));
        let new = Action { flags: SA_SIGINFO | SA_RESETHAND, handler: handler(), mask: 0, restorer: 0 };
        assert_eq!(sigaction(SIGUSR1, &new, std::ptr::null_mut()), 0);
        assert_eq!(raise(SIGUSR1), 0);
        assert_eq!(CALLS.load(Ordering::SeqCst), 1);
        let mut now = Action { flags: 1, handler: 1, mask: 1, restorer: 1 };
        assert_eq!(sigaction(SIGUSR1, std::ptr::null(), &mut now), 0);
        assert_eq!(now.handler, 0, "back to the default");
    }
}

type Set = unsafe extern "C" fn(*mut u64) -> c_int;
type SetAt = unsafe extern "C" fn(*mut u64, c_int) -> c_int;
type IsMember = unsafe extern "C" fn(*const u64, c_int) -> c_int;

/// Android's `sigset_t` is one word: glibc's functions would write 128 bytes.
#[test]
fn a_signal_set_is_eight_bytes() {
    let mut set = Between::new(0x1234u64);
    // SAFETY: as above.
    unsafe {
        let (empty, fill) = (f!(c"sigemptyset", Set), f!(c"sigfillset", Set));
        let (add, del, is) = (f!(c"sigaddset", SetAt), f!(c"sigdelset", SetAt), f!(c"sigismember", IsMember));
        assert_eq!(fill(&mut set.value), 0);
        assert_eq!(set.value, u64::MAX);
        assert_eq!(empty(&mut set.value), 0);
        assert_eq!(set.value, 0);
        assert_eq!([add(&mut set.value, 1), add(&mut set.value, 64), add(&mut set.value, 10)], [0, 0, 0]);
        assert_eq!(set.value, 1 | 1 << 63 | 1 << 9);
        assert_eq!([is(&set.value, 10), is(&set.value, 11), is(&set.value, 64)], [1, 0, 1]);
        assert_eq!(del(&mut set.value, 10), 0);
        assert_eq!(set.value, 1 | 1 << 63);
        for n in [0, 65, -3] {
            assert_eq!([add(&mut set.value, n), del(&mut set.value, n), is(&set.value, n)], [-1; 3]);
            assert_eq!(errno(), EINVAL);
        }
        assert_eq!((add(std::ptr::null_mut(), 1), errno()), (-1, EINVAL));
        assert_eq!((empty(std::ptr::null_mut()), errno()), (-1, EINVAL));
    }
    set.intact();
}

#[test]
fn sigwait_takes_a_blocked_signal_and_answers_its_number() {
    let _one = one();
    let one = 1u64 << (SIGUSR2 - 1);
    let mut got = -1;
    // SAFETY: as above.
    unsafe {
        let (mask, raise) = (f!(c"pthread_sigmask", Mask), f!(c"raise", Raise));
        let wait = f!(c"sigwait", unsafe extern "C" fn(*const u64, *mut c_int) -> c_int);
        assert_eq!(mask(0, &one, std::ptr::null_mut()), 0);
        assert_eq!(raise(SIGUSR2), 0);
        assert_eq!((wait(&one, &mut got), got), (0, SIGUSR2));
    }
}

/// Runs this test again in a process of its own, which must end the way a library that asks for what the host doesn't
/// do: with 97, naming `what`.
fn ends(test: &str, what: &str) -> bool {
    if std::env::var_os("SIMEE_CHILD").is_some() {
        return true;
    }
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &format!("tests::c_functions::{test}"), "--nocapture"])
        .env("SIMEE_CHILD", "1")
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.code() == Some(97) && said.contains(what), "{:?}: {said}", out.status);
    false
}

#[test]
fn a_flag_the_host_does_not_have_ends_the_run_naming_it() {
    if !ends("a_flag_the_host_does_not_have_ends_the_run_naming_it", "sigaction: the flags") {
        return;
    }
    let new = Action { flags: 0x0000_0200, handler: handler(), mask: 0, restorer: 0 };
    // SAFETY: as above.
    unsafe { f!(c"sigaction", Sigaction)(SIGUSR1, &new, std::ptr::null_mut()) };
    unreachable!("the run ends");
}

#[test]
fn asking_about_a_signal_glibc_keeps_for_itself_answers_the_default() {
    let mut old = Between::new(Action { flags: 7, handler: 7, mask: 7, restorer: 7 });
    // SAFETY: as above.
    unsafe {
        assert_eq!(f!(c"sigaction", Sigaction)(32, std::ptr::null(), &mut old.value), 0);
    }
    assert_eq!(old.value, Action { flags: 0, handler: 0, mask: 0, restorer: 0 });
    old.intact();
}

#[test]
fn a_signal_glibc_keeps_for_itself_ends_the_run_naming_it() {
    if !ends("a_signal_glibc_keeps_for_itself_ends_the_run_naming_it", "sigaction: the signal 32") {
        return;
    }
    let new = Action { flags: SA_SIGINFO, handler: handler(), mask: 0, restorer: 0 };
    // SAFETY: as above.
    unsafe { f!(c"sigaction", Sigaction)(32, &new, std::ptr::null_mut()) };
    unreachable!("the run ends");
}

// The `_FORTIFY_SOURCE` entries of bionic (`fortify.cpp`): the plain function when the buffer is large enough, and the
// end of the run, naming what was prevented, when it is not.

fn cstr(bytes: &[u8]) -> String {
    String::from_utf8_lossy(&bytes[..bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len())]).into_owned()
}

#[test]
fn the_checked_string_functions_answer_what_the_plain_ones_do_when_the_buffer_is_large_enough() {
    // SAFETY: the library's functions, on buffers of the sizes they are told.
    unsafe {
        let strlen = f!(c"__strlen_chk", unsafe extern "C" fn(*const u8, usize) -> usize);
        assert_eq!(strlen(c"abc".as_ptr().cast(), 4), 3);
        let strchr = f!(c"__strchr_chk", unsafe extern "C" fn(*const u8, c_int, usize) -> *const u8);
        let strrchr = f!(c"__strrchr_chk", unsafe extern "C" fn(*const u8, c_int, usize) -> *const u8);
        let s = b"abca\0";
        assert_eq!(strchr(s.as_ptr(), c_int::from(b'c'), 5), s.as_ptr().add(2));
        assert_eq!(strrchr(s.as_ptr(), c_int::from(b'a'), 5), s.as_ptr().add(3));
        assert!(strchr(s.as_ptr(), c_int::from(b'z'), 5).is_null() && strrchr(s.as_ptr(), c_int::from(b'z'), 5).is_null());
        // The search ends at the end of the text, so a length that is only the text and its end is enough.
        assert!(strchr(s.as_ptr(), c_int::from(b'z'), 5).is_null());
        // The end of the text is found by `strchr`, as the plain one does.
        assert_eq!(strchr(s.as_ptr(), 0, 5), s.as_ptr().add(4));
        let memchr = f!(c"__memchr_chk", unsafe extern "C" fn(*const u8, c_int, usize, usize) -> *const u8);
        assert_eq!(memchr(s.as_ptr(), c_int::from(b'c'), 4, 5), s.as_ptr().add(2));
        assert!(memchr(s.as_ptr(), c_int::from(b'z'), 0, 0).is_null());
    }
}

#[test]
fn the_checked_copies_keep_to_the_buffer() {
    let mut to = Between::new([b'#'; 8]);
    // SAFETY: as above.
    unsafe {
        let lcpy = f!(c"__strlcpy_chk", unsafe extern "C" fn(*mut u8, *const u8, usize, usize) -> usize);
        let lcat = f!(c"__strlcat_chk", unsafe extern "C" fn(*mut u8, *const u8, usize, usize) -> usize);
        // The length of the source, and as much as fits with its end.
        assert_eq!(lcpy(to.value.as_mut_ptr(), c"hello".as_ptr().cast(), 3, 8), 5);
        assert_eq!(cstr(&to.value), "he");
        assert_eq!(to.value[3..], [b'#'; 5], "nothing after the end of the copy");
        assert_eq!(lcpy(to.value.as_mut_ptr(), c"hi".as_ptr().cast(), 8, 8), 2);
        assert_eq!(lcat(to.value.as_mut_ptr(), c"1234567".as_ptr().cast(), 8, 8), 9);
        assert_eq!(cstr(&to.value), "hi12345");
        // Nothing is written for a size of 0.
        assert_eq!(lcpy(to.value.as_mut_ptr(), c"x".as_ptr().cast(), 0, 8), 1);
        assert_eq!(cstr(&to.value), "hi12345");
        let ncpy2 = f!(c"__strncpy_chk2", unsafe extern "C" fn(*mut u8, *const u8, usize, usize, usize) -> *mut u8);
        let mut padded = Between::new([b'#'; 8]);
        assert_eq!(ncpy2(padded.value.as_mut_ptr(), c"ab".as_ptr().cast(), 5, 8, 3), padded.value.as_mut_ptr());
        assert_eq!(padded.value, *b"ab\0\0\0###", "the rest of `n` is zeros and no more");
        padded.intact();
    }
    to.intact();
}

#[test]
fn the_checked_writes_and_the_other_functions_are_the_plain_ones() {
    let mut files = [0 as c_int; 2];
    // SAFETY: as above, with a pipe and a socket pair of this process.
    unsafe {
        unsafe extern "C" {
            fn pipe(files: *mut c_int) -> c_int;
            fn socketpair(domain: c_int, kind: c_int, protocol: c_int, to: *mut c_int) -> c_int;
            fn read(file: c_int, to: *mut std::ffi::c_void, n: usize) -> isize;
            fn close(file: c_int) -> c_int;
            fn pread(file: c_int, to: *mut u8, n: usize, offset: i64) -> isize;
            fn tmpfile() -> *mut c_void;
            fn rewind(f: *mut c_void);
            fn umask(mode: u32) -> u32;
        }
        use std::ffi::c_void;
        assert_eq!(pipe(files.as_mut_ptr()), 0);
        let write = f!(c"__write_chk", unsafe extern "C" fn(c_int, *const u8, usize, usize) -> isize);
        assert_eq!(write(files[1], b"hello".as_ptr(), 5, 8), 5);
        let mut got = [0u8; 8];
        assert_eq!(read(files[0], got.as_mut_ptr().cast(), 8), 5);
        assert_eq!(&got[..5], b"hello");
        // Not a pipe: the error of the plain call, with its `errno`.
        assert_eq!((write(-1, b"x".as_ptr(), 1, 1), errno()), (-1, 9));
        close(files[0]);
        close(files[1]);
        let mut pair = [0 as c_int; 2];
        assert_eq!(socketpair(1, 1, 0, pair.as_mut_ptr()), 0);
        let sendto = f!(c"__sendto_chk", unsafe extern "C" fn(c_int, *const u8, usize, usize, c_int, *const u8, u32) -> isize);
        assert_eq!(sendto(pair[0], b"abc".as_ptr(), 3, 3, 0, std::ptr::null(), 0), 3);
        assert_eq!(read(pair[1], got.as_mut_ptr().cast(), 8), 3);
        // A file, written at an offset and read back through a stream.
        let file = tmpfile();
        assert!(!file.is_null());
        let fwrite = f!(c"__fwrite_chk", unsafe extern "C" fn(*const u8, usize, usize, *mut c_void, usize) -> usize);
        let fread = f!(c"__fread_chk", unsafe extern "C" fn(*mut u8, usize, usize, *mut c_void, usize) -> usize);
        assert_eq!(fwrite(b"abcdef".as_ptr(), 2, 3, file, 6), 3);
        rewind(file);
        let mut back = [0u8; 8];
        assert_eq!(fread(back.as_mut_ptr(), 3, 2, file, 8), 2);
        assert_eq!(&back[..6], b"abcdef");
        let pwrite = f!(c"__pwrite_chk", unsafe extern "C" fn(c_int, *const u8, usize, i64, usize) -> isize);
        let pwrite64 = f!(c"__pwrite64_chk", unsafe extern "C" fn(c_int, *const u8, usize, i64, usize) -> isize);
        let fileno = f!(c"fileno", unsafe extern "C" fn(*mut c_void) -> c_int);
        let fd = fileno(file);
        assert_eq!([pwrite(fd, b"XY".as_ptr(), 2, 1, 2), pwrite64(fd, b"Z".as_ptr(), 1, 5, 4)], [2, 1]);
        assert_eq!(pread(fd, back.as_mut_ptr(), 6, 0), 6);
        assert_eq!(&back[..6], b"aXYdeZ");
        // `umask` answers the mask before.
        let umask_chk = f!(c"__umask_chk", unsafe extern "C" fn(u32) -> u32);
        let before = umask(0o022);
        assert_eq!(umask_chk(0o077), 0o022);
        assert_eq!(umask_chk(before), 0o077);
        // A bit of an `fd_set` of 128 bytes.
        let mut set = Between::new([0u8; 128]);
        let (add, del, is) = (
            f!(c"__FD_SET_chk", unsafe extern "C" fn(c_int, *mut u8, usize)),
            f!(c"__FD_CLR_chk", unsafe extern "C" fn(c_int, *mut u8, usize)),
            f!(c"__FD_ISSET_chk", unsafe extern "C" fn(c_int, *const u8, usize) -> c_int),
        );
        add(3, set.value.as_mut_ptr(), 128);
        add(1023, set.value.as_mut_ptr(), 128);
        assert_eq!((set.value[0], set.value[127]), (8, 0x80));
        assert_eq!([is(3, set.value.as_ptr(), 128), is(4, set.value.as_ptr(), 128), is(1023, set.value.as_ptr(), 128)], [1, 0, 1]);
        del(3, set.value.as_mut_ptr(), 128);
        assert_eq!(set.value[0], 0);
        set.intact();
    }
}

/// Runs the test in a process of its own for each case, which must end with 97 and say `what`.
fn each_ends(test: &str, cases: &[(&str, &str)]) -> Option<usize> {
    if let Ok(case) = std::env::var("SIMEE_CASE") {
        return case.parse().ok();
    }
    for (n, (case, what)) in cases.iter().enumerate() {
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &format!("tests::c_functions::{test}"), "--nocapture"])
            .env("SIMEE_CASE", n.to_string())
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.code() == Some(97) && said.contains(what), "{case}: {:?}: {said}", out.status);
    }
    None
}

#[test]
fn a_call_that_would_go_past_its_buffer_ends_the_run_naming_what_it_prevented() {
    const CASES: [(&str, &str); 13] = [
        ("strlen", "FORTIFY: strlen: detected read past end of buffer"),
        ("strchr", "FORTIFY: strchr: prevented read past end of buffer"),
        ("strrchr", "FORTIFY: strrchr: prevented read past end of buffer"),
        ("strlcpy", "FORTIFY: strlcpy: prevented 9-byte write into 8-byte buffer"),
        ("strncpy2", "FORTIFY: strncpy: detected read past end of 3-byte buffer"),
        ("memchr", "FORTIFY: memchr: prevented 5-byte read from 4-byte buffer"),
        ("write", "FORTIFY: write: prevented 9-byte read from 8-byte buffer"),
        ("fd_set", "FORTIFY: FD_SET: file descriptor 1024 >= FD_SETSIZE 1024"),
        ("fd_clr", "FORTIFY: FD_CLR: file descriptor -1 < 0"),
        ("fd_isset", "FORTIFY: FD_ISSET: set size 64 is too small to be an fd_set"),
        ("umask", "FORTIFY: umask: called with invalid mask 1000"),
        ("fwrite", "FORTIFY: fwrite: prevented 12-byte read from 8-byte buffer"),
        ("pwrite", "FORTIFY: pwrite: count 18446744073709551615 > SSIZE_MAX"),
    ];
    let Some(case) = each_ends("a_call_that_would_go_past_its_buffer_ends_the_run_naming_what_it_prevented", &CASES) else { return };
    let mut room = [0u8; 16];
    let p = room.as_mut_ptr();
    // SAFETY: the library's functions, called with sizes that are too small: the call ends the process before it reads or writes.
    unsafe {
        match case {
            0 => drop(f!(c"__strlen_chk", unsafe extern "C" fn(*const u8, usize) -> usize)(c"abc".as_ptr().cast(), 3)),
            1 => drop(f!(c"__strchr_chk", unsafe extern "C" fn(*const u8, c_int, usize) -> *const u8)(c"abc".as_ptr().cast(), 122, 3)),
            2 => drop(f!(c"__strrchr_chk", unsafe extern "C" fn(*const u8, c_int, usize) -> *const u8)(c"abc".as_ptr().cast(), 122, 3)),
            3 => drop(f!(c"__strlcpy_chk", unsafe extern "C" fn(*mut u8, *const u8, usize, usize) -> usize)(p, c"x".as_ptr().cast(), 9, 8)),
            4 => drop(f!(c"__strncpy_chk2", unsafe extern "C" fn(*mut u8, *const u8, usize, usize, usize) -> *mut u8)(
                p,
                b"abcdef".as_ptr(),
                6,
                8,
                3,
            )),
            5 => drop(f!(c"__memchr_chk", unsafe extern "C" fn(*const u8, c_int, usize, usize) -> *const u8)(p, 1, 5, 4)),
            6 => drop(f!(c"__write_chk", unsafe extern "C" fn(c_int, *const u8, usize, usize) -> isize)(1, p, 9, 8)),
            7 => f!(c"__FD_SET_chk", unsafe extern "C" fn(c_int, *mut u8, usize))(1024, p, 128),
            8 => f!(c"__FD_CLR_chk", unsafe extern "C" fn(c_int, *mut u8, usize))(-1, p, 128),
            9 => drop(f!(c"__FD_ISSET_chk", unsafe extern "C" fn(c_int, *const u8, usize) -> c_int)(1, p, 64)),
            10 => drop(f!(c"__umask_chk", unsafe extern "C" fn(u32) -> u32)(0o1000)),
            11 => drop(f!(c"__fwrite_chk", unsafe extern "C" fn(*const u8, usize, usize, *mut u8, usize) -> usize)(
                p,
                4,
                3,
                std::ptr::null_mut(),
                8,
            )),
            _ => drop(f!(c"__pwrite_chk", unsafe extern "C" fn(c_int, *const u8, usize, i64, usize) -> isize)(1, p, usize::MAX, 0, 8)),
        }
    }
    unreachable!("the run ends");
}

#[test]
fn strtold_l_and_wcstold_read_binary128_as_strtold_does() {
    use std::arch::x86_64::__m128i;
    // SAFETY: strings that end, and places for where they ended.
    unsafe {
        let strtold_l = f!(c"strtold_l", unsafe extern "C" fn(*const u8, *mut *const u8, *mut u8) -> __m128i);
        let mut end = std::ptr::null();
        let s = c"-2.5e0xyz";
        let bits: [u64; 2] = std::mem::transmute(strtold_l(s.as_ptr().cast(), &mut end, std::ptr::null_mut()));
        assert_eq!(bits, [0, 0xc000_4000_0000_0000]);
        assert_eq!(end.offset_from(s.as_ptr().cast()), 6);
        let wcstold = f!(c"wcstold", unsafe extern "C" fn(*const u32, *mut *const u32) -> __m128i);
        // Leading space, a number, and a character that no number has.
        let w: Vec<u32> = " 1.5\u{e9}".chars().map(|c| c as u32).chain([0]).collect();
        let mut wend = std::ptr::null();
        let bits: [u64; 2] = std::mem::transmute(wcstold(w.as_ptr(), &mut wend));
        assert_eq!(bits, [0, 0x3fff_8000_0000_0000]);
        assert_eq!(wend.offset_from(w.as_ptr()), 4, "in characters, not bytes");
        // Not a number: zero, and the end is the start.
        let w: Vec<u32> = "abc".chars().map(|c| c as u32).chain([0]).collect();
        let bits: [u64; 2] = std::mem::transmute(wcstold(w.as_ptr(), &mut wend));
        assert_eq!((bits, wend), ([0, 0], w.as_ptr()));
    }
}
