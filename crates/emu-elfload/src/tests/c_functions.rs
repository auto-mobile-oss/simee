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

fn one() -> std::sync::MutexGuard<'static, ()> {
    ONE.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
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
fn a_signal_glibc_keeps_for_itself_ends_the_run_naming_it() {
    if !ends("a_signal_glibc_keeps_for_itself_ends_the_run_naming_it", "sigaction: the signal 32") {
        return;
    }
    let new = Action { flags: SA_SIGINFO, handler: handler(), mask: 0, restorer: 0 };
    // SAFETY: as above.
    unsafe { f!(c"sigaction", Sigaction)(32, &new, std::ptr::null_mut()) };
    unreachable!("the run ends");
}
