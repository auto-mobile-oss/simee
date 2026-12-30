//! Threads, clocks and the few system calls the C++ runtime makes itself.
//!
//! Android's objects are smaller than the Mac's, and start as zeros without a call, so each holds the address of a Mac
//! one made at its first use. Two threads may race for that: one address wins.

use std::ffi::{CStr, c_char, c_int, c_long, c_void};
use std::sync::atomic::{AtomicI32, AtomicPtr, AtomicU32, Ordering};
use std::sync::{Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use super::{error, set_errno, unsupported};
use emu_libset::{Destructor, Key};

use crate::sys::{self, TimeSpec};
use crate::thread;

/// A Mac object, as large as the largest kind of them.
type Host = [u64; 25];
type End = unsafe extern "C" fn(*mut c_void) -> c_int;

/// What says that an object was destroyed, in Android's own first word.
const DESTROYED: c_int = 0xffff;

/// Where an object of Android's holds the address: past its own word, at the next eight bytes.
unsafe fn cell<'a>(object: *mut c_void) -> &'a AtomicPtr<Host> {
    unsafe { AtomicPtr::from_ptr(((object as usize + 15) & !7) as *mut *mut Host) }
}

/// The Mac's object for one of Android's. `make` is given Android's first word, and the place.
unsafe fn host(object: *mut c_void, make: impl FnOnce(c_int, *mut c_void) -> c_int, end: End) -> *mut c_void {
    let cell = unsafe { cell(object) };
    let had = cell.load(Ordering::Acquire);
    if !had.is_null() {
        return had.cast();
    }
    let state = unsafe { AtomicI32::from_ptr(object.cast()) }.load(Ordering::Relaxed);
    if state == DESTROYED {
        unsupported("pthread", "an object that was destroyed,", object as i64);
    }
    let made = Box::into_raw(Box::new([0; 25]));
    if make(state, made.cast()) != 0 {
        unsupported("pthread", "another object: there is no memory for", 1);
    }
    match cell.compare_exchange(std::ptr::null_mut(), made, Ordering::AcqRel, Ordering::Acquire) {
        Ok(_) => made.cast(),
        Err(had) => {
            unsafe {
                end(made.cast());
                drop(Box::from_raw(made));
            }
            had.cast()
        }
    }
}
unsafe fn start(object: *mut c_void, state: c_int) -> c_int {
    unsafe {
        object.cast::<c_int>().write(state);
        cell(object).store(std::ptr::null_mut(), Ordering::Release);
    }
    0
}
unsafe fn destroy(object: *mut c_void, end: End) -> c_int {
    let cell = unsafe { cell(object) };
    let had = cell.load(Ordering::Acquire);
    if !had.is_null() {
        // One in use stays.
        let e = unsafe { end(had.cast()) };
        if e != 0 {
            return error(e);
        }
        cell.store(std::ptr::null_mut(), Ordering::Release);
        drop(unsafe { Box::from_raw(had) });
    }
    unsafe { object.cast::<c_int>().write(DESTROYED) };
    0
}

unsafe fn mutex(object: *mut c_void) -> *mut c_void {
    let make = |state: c_int, place| {
        // Normal, recursive, and one that checks; the Mac's numbers for the last two are the other way round.
        let kind = [0, 2, 1, 0][(state >> 14 & 3) as usize];
        let mut a = [0u64; 2];
        let a = a.as_mut_ptr().cast();
        unsafe {
            sys::pthread_mutexattr_init(a);
            sys::pthread_mutexattr_settype(a, kind);
            let e = sys::pthread_mutex_init(place, a);
            sys::pthread_mutexattr_destroy(a);
            e
        }
    };
    unsafe { host(object, make, sys::pthread_mutex_destroy) }
}
unsafe fn cond(object: *mut c_void) -> *mut c_void {
    unsafe { host(object, |_, place| sys::pthread_cond_init(place, std::ptr::null()), sys::pthread_cond_destroy) }
}
unsafe fn rwlock(object: *mut c_void) -> *mut c_void {
    unsafe { host(object, |_, place| sys::pthread_rwlock_init(place, std::ptr::null()), sys::pthread_rwlock_destroy) }
}

// The attributes of a mutex and of a condition: one word each.
pub unsafe extern "C" fn pair_init(a: *mut c_long) -> c_int {
    unsafe { a.write(0) };
    0
}
pub unsafe extern "C" fn pair_destroy(a: *mut c_long) -> c_int {
    unsafe { a.write(-1) };
    0
}
pub unsafe extern "C" fn mutexattr_settype(a: *mut c_long, kind: c_int) -> c_int {
    if !(0..=2).contains(&kind) {
        return 22;
    }
    unsafe { *a = *a & !15 | c_long::from(kind) };
    0
}
/// Shared by processes or not: the app is one process here, so either is the same.
pub unsafe extern "C" fn mutexattr_setpshared(_a: *mut c_long, shared: c_int) -> c_int {
    if (0..=1).contains(&shared) { 0 } else { 22 }
}
pub unsafe extern "C" fn condattr_setclock(a: *mut c_long, clock: c_int) -> c_int {
    if !(0..=1).contains(&clock) {
        return 22;
    }
    unsafe { *a = *a & !2 | c_long::from(clock) << 1 };
    0
}

/// The attributes given, of which only the bits in `known` are supported.
unsafe fn attributes(function: &str, a: *const c_long, known: c_long) -> c_int {
    let a = unsafe { a.as_ref() }.copied().unwrap_or(0);
    if a & !known != 0 { unsupported(function, "the attributes", a) } else { a as c_int }
}

pub unsafe extern "C" fn mutex_init(m: *mut c_void, a: *const c_long) -> c_int {
    unsafe { start(m, (attributes("pthread_mutex_init", a, 15) & 3) << 14) }
}
pub unsafe extern "C" fn mutex_destroy(m: *mut c_void) -> c_int {
    unsafe { destroy(m, sys::pthread_mutex_destroy) }
}
pub unsafe extern "C" fn mutex_lock(m: *mut c_void) -> c_int {
    error(unsafe { sys::pthread_mutex_lock(mutex(m)) })
}
pub unsafe extern "C" fn mutex_trylock(m: *mut c_void) -> c_int {
    error(unsafe { sys::pthread_mutex_trylock(mutex(m)) })
}
pub unsafe extern "C" fn mutex_unlock(m: *mut c_void) -> c_int {
    error(unsafe { sys::pthread_mutex_unlock(mutex(m)) })
}

/// The Mac's clock for one of Android's. Java's System.nanoTime() is CLOCK_MONOTONIC on a Mac, which goes on while the
/// machine sleeps; Android's stops.
fn clock(n: c_int) -> Option<c_int> {
    [0, 6, 12, 16, 4, 0, 6, 6].get(usize::try_from(n).ok()?).copied()
}
unsafe fn on_clock(n: c_int, to: *mut TimeSpec, ask: unsafe extern "C" fn(c_int, *mut TimeSpec) -> c_int) -> c_int {
    let Some(n) = clock(n) else {
        set_errno(22);
        return -1;
    };
    super::put(unsafe { ask(n, to) })
}
/// The time a thread of this process has run, by a clock's number that names it: `~tid << 3 | 6`, as Linux makes them.
fn ran(clock: c_int) -> Option<TimeSpec> {
    // PROC_PIDTHREADID64INFO
    const THREAD: c_int = 15;
    let asked = !(clock >> 3);
    if clock & 7 != 6 || asked < 0 {
        return None;
    }
    // SAFETY: takes nothing.
    let process = unsafe { sys::getpid() };
    let time = |id: u64| {
        // User and system time in nanoseconds, then what isn't needed.
        let mut had = [0u64; 14];
        // SAFETY: room for 112 bytes, its size.
        let n = unsafe { sys::proc_pidinfo(process, THREAD, id, had.as_mut_ptr().cast(), 112) };
        (n == 112).then(|| had[0] + had[1])
    };
    let here = mac_id();
    let found = if asked == 0 || asked == gettid() {
        time(here)
    } else if asked == process {
        time(MAIN.load(Ordering::Relaxed))
    } else {
        // The Mac's number, of which `gettid` answers the last 22 bits: one like this thread's, or some that came before.
        let like = here & !0x3f_ffff | asked as u64;
        [Some(like), like.checked_sub(1 << 22), like.checked_add(1 << 22)].into_iter().flatten().find_map(time)
    }?;
    Some(TimeSpec { seconds: (found / 1_000_000_000) as i64, nanoseconds: (found % 1_000_000_000) as i64 })
}
/// It answers an error's number.
pub unsafe extern "C" fn getcpuclockid(thread: *mut c_void, to: *mut c_int) -> c_int {
    let id = unsafe { gettid_of(thread) };
    if id < 0 {
        return 3;
    }
    unsafe { to.write(!id << 3 | 6) };
    0
}
pub unsafe extern "C" fn clock_gettime(n: c_int, to: *mut TimeSpec) -> c_int {
    if n < 0 {
        let Some(ran) = ran(n) else {
            set_errno(22);
            return -1;
        };
        unsafe { to.write(ran) };
        return 0;
    }
    unsafe { on_clock(n, to, sys::clock_gettime) }
}
pub unsafe extern "C" fn clock_getres(n: c_int, to: *mut TimeSpec) -> c_int {
    if n < 0 {
        let known = ran(n).is_some();
        if !known {
            set_errno(22);
        } else if let Some(to) = unsafe { to.as_mut() } {
            *to = TimeSpec { seconds: 0, nanoseconds: 1 };
        }
        return if known { 0 } else { -1 };
    }
    unsafe { on_clock(n, to, sys::clock_getres) }
}

pub unsafe extern "C" fn cond_init(c: *mut c_void, a: *const c_long) -> c_int {
    unsafe { start(c, attributes("pthread_cond_init", a, 2)) }
}
pub unsafe extern "C" fn cond_destroy(c: *mut c_void) -> c_int {
    unsafe { destroy(c, sys::pthread_cond_destroy) }
}
pub unsafe extern "C" fn cond_signal(c: *mut c_void) -> c_int {
    error(unsafe { sys::pthread_cond_signal(cond(c)) })
}
pub unsafe extern "C" fn cond_broadcast(c: *mut c_void) -> c_int {
    error(unsafe { sys::pthread_cond_broadcast(cond(c)) })
}
pub unsafe extern "C" fn cond_wait(c: *mut c_void, m: *mut c_void) -> c_int {
    error(unsafe { sys::pthread_cond_wait(cond(c), mutex(m)) })
}
pub unsafe extern "C" fn cond_clockwait(c: *mut c_void, m: *mut c_void, n: c_int, until: *const TimeSpec) -> c_int {
    let Some(until) = (unsafe { until.as_ref() }) else { return unsafe { cond_wait(c, m) } };
    if !(0..1_000_000_000).contains(&until.nanoseconds) {
        return 22;
    }
    if n == 0 {
        return error(unsafe { sys::pthread_cond_timedwait(cond(c), mutex(m), until) });
    }
    let mut now = TimeSpec::default();
    if unsafe { clock_gettime(n, &mut now) } != 0 {
        return 22;
    }
    let left = i128::from(until.seconds - now.seconds) * 1_000_000_000 + i128::from(until.nanoseconds - now.nanoseconds);
    if left <= 0 {
        return 110;
    }
    let left = TimeSpec { seconds: (left / 1_000_000_000) as i64, nanoseconds: (left % 1_000_000_000) as i64 };
    error(unsafe { sys::pthread_cond_timedwait_relative_np(cond(c), mutex(m), &left) })
}
pub unsafe extern "C" fn cond_timedwait(c: *mut c_void, m: *mut c_void, until: *const TimeSpec) -> c_int {
    let state = unsafe { *c.cast::<c_int>() };
    unsafe { cond_clockwait(c, m, state >> 1 & 1, until) }
}

pub unsafe extern "C" fn rwlock_init(l: *mut c_void, a: *const c_long) -> c_int {
    unsafe { start(l, attributes("pthread_rwlock_init", a, 0)) }
}
pub unsafe extern "C" fn rwlock_destroy(l: *mut c_void) -> c_int {
    unsafe { destroy(l, sys::pthread_rwlock_destroy) }
}
pub unsafe extern "C" fn rwlock_rdlock(l: *mut c_void) -> c_int {
    error(unsafe { sys::pthread_rwlock_rdlock(rwlock(l)) })
}
pub unsafe extern "C" fn rwlock_wrlock(l: *mut c_void) -> c_int {
    error(unsafe { sys::pthread_rwlock_wrlock(rwlock(l)) })
}
pub unsafe extern "C" fn rwlock_tryrdlock(l: *mut c_void) -> c_int {
    error(unsafe { sys::pthread_rwlock_tryrdlock(rwlock(l)) })
}
pub unsafe extern "C" fn rwlock_trywrlock(l: *mut c_void) -> c_int {
    error(unsafe { sys::pthread_rwlock_trywrlock(rwlock(l)) })
}
pub unsafe extern "C" fn rwlock_unlock(l: *mut c_void) -> c_int {
    error(unsafe { sys::pthread_rwlock_unlock(rwlock(l)) })
}

pub unsafe extern "C" fn once(once: *const AtomicI32, run: extern "C" fn()) -> c_int {
    static ENDED: (Mutex<()>, Condvar) = (Mutex::new(()), Condvar::new());
    let once = unsafe { &*once };
    if once.load(Ordering::Acquire) == 2 {
        return 0;
    }
    if once.compare_exchange(0, 1, Ordering::Acquire, Ordering::Acquire).is_ok() {
        run();
        let _held = ENDED.0.lock().unwrap_or_else(PoisonError::into_inner);
        once.store(2, Ordering::Release);
        ENDED.1.notify_all();
        return 0;
    }
    let mut held = ENDED.0.lock().unwrap_or_else(PoisonError::into_inner);
    while once.load(Ordering::Acquire) != 2 {
        held = ENDED.1.wait(held).unwrap_or_else(PoisonError::into_inner);
    }
    0
}

/// Android's keys have their top bit set, so that 0 is no key.
const KEY: u32 = 1 << 31;

fn key(k: u32) -> Option<Key> {
    (k & KEY != 0).then_some(Key(k & !KEY))
}

pub unsafe extern "C" fn key_create(to: *mut u32, end: Option<unsafe extern "C" fn(*mut c_void)>) -> c_int {
    let end = end.map(|f| Destructor(f as usize as u64));
    // EAGAIN.
    let Some(k) = thread::keys(|k| k.create(end)) else { return 11 };
    unsafe { to.write(k.0 | KEY) };
    0
}
pub extern "C" fn key_delete(k: u32) -> c_int {
    if key(k).is_some_and(|k| thread::keys(|all| all.delete(k))) { 0 } else { 22 }
}
pub extern "C" fn getspecific(k: u32) -> *mut c_void {
    key(k).map_or(0, |k| thread::with(|t, all| t.get(all, k))) as *mut c_void
}
pub extern "C" fn setspecific(k: u32, value: *const c_void) -> c_int {
    if key(k).is_some_and(|k| thread::with(|t, all| t.set(all, k, value as u64))) { 0 } else { 22 }
}

/// Android's `pthread_attr_t`.
#[repr(C)]
pub struct Attributes {
    flags: u32,
    stack: *mut c_void,
    stack_size: usize,
    guard_size: usize,
    policy: i32,
    priority: i32,
    unused: [u8; 16],
}
/// Android's own, less the signal stack. The Mac's default is half of it.
const STACK: usize = 1024 * 1024 - 16384;
const ATTRIBUTES: Attributes =
    Attributes { flags: 0, stack: std::ptr::null_mut(), stack_size: STACK, guard_size: 4096, policy: 0, priority: 0, unused: [0; 16] };

pub unsafe extern "C" fn attr_init(a: *mut Attributes) -> c_int {
    unsafe { a.write(ATTRIBUTES) };
    0
}
pub unsafe extern "C" fn attr_destroy(a: *mut Attributes) -> c_int {
    unsafe { a.write_bytes(0x42, 1) };
    0
}
pub unsafe extern "C" fn attr_setdetachstate(a: *mut Attributes, state: c_int) -> c_int {
    if !(0..=1).contains(&state) {
        return 22;
    }
    unsafe { (*a).flags = (*a).flags & !1 | state as u32 };
    0
}
pub unsafe extern "C" fn attr_setstacksize(a: *mut Attributes, size: usize) -> c_int {
    if size < 16384 {
        return 22;
    }
    unsafe { (*a).stack_size = size };
    0
}
/// Another thread's isn't known, as `setname` says.
pub unsafe extern "C" fn gettid_of(thread: *mut c_void) -> c_int {
    let mut id = 0;
    // The Mac says ESRCH for one that ended.
    if unsafe { sys::pthread_threadid_np(thread, &mut id) } == 0 { short(id) } else { -1 }
}
/// Kept as it is given, as bionic does; a thread here has no guard of this size.
pub unsafe extern "C" fn attr_setguardsize(a: *mut Attributes, size: usize) -> c_int {
    // SAFETY: the library's attributes.
    unsafe { (*a).guard_size = size };
    0
}
pub unsafe extern "C" fn attr_getguardsize(a: &Attributes, to: *mut usize) -> c_int {
    unsafe { to.write(a.guard_size) };
    0
}
/// PTHREAD_PRIO_NONE, or PTHREAD_PRIO_INHERIT, a wish: every thread has the same priority here.
pub extern "C" fn mutexattr_setprotocol(_a: *mut c_long, protocol: c_int) -> c_int {
    if (0..=1).contains(&protocol) { 0 } else { 22 }
}
pub unsafe extern "C" fn attr_getstacksize(a: &Attributes, to: *mut usize) -> c_int {
    unsafe { to.write(a.stack_size) };
    0
}
pub unsafe extern "C" fn attr_getstack(a: &Attributes, to: *mut *mut c_void, size: *mut usize) -> c_int {
    unsafe {
        to.write(a.stack);
        size.write(a.stack_size);
    }
    0
}
/// What a running thread has. Its stack is the Mac's, which says where it ends.
pub unsafe extern "C" fn getattr(thread: *mut c_void, to: *mut Attributes) -> c_int {
    unsafe {
        let size = sys::pthread_get_stacksize_np(thread);
        let stack = sys::pthread_get_stackaddr_np(thread).byte_sub(size);
        to.write(Attributes { stack, stack_size: size, ..ATTRIBUTES });
    }
    0
}
pub unsafe extern "C" fn create(
    to: *mut *mut c_void,
    given: *const Attributes,
    run: extern "C" fn(*mut c_void) -> *mut c_void,
    argument: *mut c_void,
) -> c_int {
    let given = unsafe { given.as_ref() }.unwrap_or(&ATTRIBUTES);
    if given.flags & !1 != 0 || !given.stack.is_null() || given.policy != 0 || given.priority != 0 {
        unsupported("pthread_create", "the attributes", i64::from(given.flags));
    }
    let Some(stack) = given.stack_size.checked_next_multiple_of(emu_elfmath::PAGE as usize) else { return 11 };
    let mut a = [0u64; 8];
    let a = a.as_mut_ptr().cast();
    unsafe {
        sys::pthread_attr_init(a);
        sys::pthread_attr_setstacksize(a, stack);
        sys::pthread_attr_setdetachstate(a, if given.flags & 1 == 0 { 1 } else { 2 });
        let e = sys::pthread_create(to, a, run, argument);
        sys::pthread_attr_destroy(a);
        error(e)
    }
}
pub unsafe extern "C" fn join(thread: *mut c_void, to: *mut *mut c_void) -> c_int {
    error(unsafe { sys::pthread_join(thread, to) })
}
/// The Mac names only the calling thread: another's isn't found, as when Android can't open its file in /proc.
pub unsafe extern "C" fn setname(thread: *mut c_void, name: *const c_char) -> c_int {
    if unsafe { CStr::from_ptr(name) }.count_bytes() > 15 {
        return 34;
    }
    if thread == unsafe { sys::pthread_self() } { error(unsafe { sys::pthread_setname_np(name) }) } else { 2 }
}
/// Before the keys' destructors, as on Android.
pub extern "C" fn thread_atexit(f: unsafe extern "C" fn(*mut c_void), argument: *mut c_void, _library: *const c_void) -> c_int {
    thread::with(|t, _| t.at_exit(Destructor(f as usize as u64), argument as u64));
    0
}
pub extern "C" fn equal(a: *mut c_void, b: *mut c_void) -> c_int {
    c_int::from(a == b)
}
/// The thread of the app's main Looper, as the Mac numbers it.
static MAIN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The number an app sees for the Mac's.
fn short(id: u64) -> c_int {
    // SAFETY: takes nothing.
    let process = unsafe { sys::getpid() };
    if id == MAIN.load(Ordering::Relaxed) {
        return process;
    }
    let short = (id & 0x3f_ffff) as c_int;
    if short == 0 || short == process { 1 } else { short }
}
fn mac_id() -> u64 {
    let mut id = 0;
    // SAFETY: this thread's own, and a place for one.
    unsafe { sys::pthread_threadid_np(std::ptr::null_mut(), &mut id) };
    id
}
pub(crate) fn this_is_main() {
    MAIN.store(mac_id(), Ordering::Relaxed);
}
/// The main thread's is the process's, and every one is below Linux's 2^22, as apps rely on; a Mac's grow without end.
/// Two alike would take 4 million threads between them.
pub extern "C" fn gettid() -> c_int {
    short(mac_id())
}
/// For `android.os.Process.myTid`.
#[cfg_attr(in_process, unsafe(no_mangle))]
#[allow(non_snake_case)]
pub extern "C" fn Java_simee_host_Natives_threadId(_e: crate::jni::Env, _class: crate::jni::Object) -> c_int {
    gettid()
}

/// Who sleeps on a futex: a word's address, a number for the sleeper, the bits it is woken for, and whether it was.
struct Sleeper {
    word: usize,
    id: u64,
    mask: u32,
    woken: bool,
}
#[derive(Default)]
struct Sleepers {
    all: Vec<Sleeper>,
    next: u64,
}
/// The sleepers of the words whose addresses end alike.
struct Bed(Mutex<Sleepers>, Condvar);
static BEDS: [Bed; 64] = [const { Bed(Mutex::new(Sleepers { all: Vec::new(), next: 0 }), Condvar::new()) }; 64];

/// Linux's futex: waiting while a word has a value, and waking who waits. A wait with bits (9) lasts until a time, which
/// is of the clock since the start or, with the operation's 256, of the wall's; the plain one (0) for a time.
pub(super) fn futex(word: &AtomicU32, operation: c_int, value: u32, left: Option<TimeSpec>, mask: u32) -> i64 {
    let at = std::ptr::from_ref(word) as usize;
    let Bed(sleepers, changed) = &BEDS[at >> 2 & 63];
    let kind = operation & !(128 | 256);
    // Only 9 may name the wall's clock here.
    if !(matches!(kind, 0 | 1) && operation & 256 == 0 || matches!(kind, 9 | 10)) {
        unsupported("futex", "the operation", i64::from(operation));
    }
    let mask = if kind >= 9 { mask } else { u32::MAX };
    if mask == 0 {
        set_errno(22);
        return -1;
    }
    let mut held = sleepers.lock().unwrap_or_else(PoisonError::into_inner);
    if matches!(kind, 1 | 10) {
        let most = usize::try_from(value as i32).unwrap_or(0);
        let mut woken = 0;
        for s in held.all.iter_mut().filter(|s| s.word == at && s.mask & mask != 0 && !s.woken).take(most) {
            s.woken = true;
            woken += 1;
        }
        changed.notify_all();
        return woken;
    }
    // Seen with the list held: who changes the word and then wakes finds this thread there.
    if word.load(Ordering::SeqCst) != value {
        set_errno(11);
        return -1;
    }
    let left = match left.map(|t| Some(Duration::new(u64::try_from(t.seconds).ok()?, u32::try_from(t.nanoseconds).ok()?))) {
        Some(None) => {
            set_errno(22);
            return -1;
        }
        left => left.flatten(),
    };
    let left = match left {
        Some(at) if kind == 9 => {
            let mut now = TimeSpec::default();
            // SAFETY: a place for one. Android's CLOCK_REALTIME is 0, and its CLOCK_MONOTONIC 1.
            unsafe { clock_gettime(c_int::from(operation & 256 == 0), &mut now) };
            let now = Duration::new(now.seconds.unsigned_abs(), u32::try_from(now.nanoseconds).unwrap_or(0));
            Some(at.saturating_sub(now))
        }
        left => left,
    };
    let until = left.and_then(|wait| Instant::now().checked_add(wait));
    let id = held.next;
    held.next += 1;
    held.all.push(Sleeper { word: at, id, mask, woken: false });
    loop {
        let woken = held.all.iter().any(|s| s.id == id && s.woken);
        let rest = until.map(|u| u.saturating_duration_since(Instant::now()));
        if woken || rest == Some(Duration::ZERO) {
            held.all.retain(|s| s.id != id);
            drop(held);
            if woken {
                return 0;
            }
            set_errno(110);
            return -1;
        }
        held = match rest {
            Some(rest) => changed.wait_timeout(held, rest).unwrap_or_else(PoisonError::into_inner).0,
            None => changed.wait(held).unwrap_or_else(PoisonError::into_inner),
        };
    }
}

/// The most a semaphore counts to.
const COUNT: u32 = 0x3fff_ffff;

/// Android's `sem_t` is 16 bytes, of which the count is the first four.
pub unsafe extern "C" fn sem_init(s: *mut AtomicU32, shared: c_int, count: u32) -> c_int {
    if shared != 0 {
        unsupported("sem_init", "one shared by processes,", i64::from(shared));
    }
    if count > COUNT {
        set_errno(22);
        return -1;
    }
    unsafe { s.cast::<[u32; 4]>().write([count, 0, 0, 0]) };
    0
}
pub unsafe extern "C" fn sem_destroy(_s: *mut AtomicU32) -> c_int {
    0
}
pub unsafe extern "C" fn sem_getvalue(s: *const AtomicU32, to: *mut c_int) -> c_int {
    unsafe { to.write((*s).load(Ordering::SeqCst) as c_int) };
    0
}
pub unsafe extern "C" fn sem_post(s: *const AtomicU32) -> c_int {
    let s = unsafe { &*s };
    if s.try_update(Ordering::SeqCst, Ordering::SeqCst, |n| (n < COUNT).then_some(n + 1)).is_err() {
        set_errno(75);
        return -1;
    }
    futex(s, 1, 1, None, 0);
    0
}
fn take(s: &AtomicU32) -> bool {
    s.try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1)).is_ok()
}
pub unsafe extern "C" fn sem_trywait(s: *const AtomicU32) -> c_int {
    if take(unsafe { &*s }) {
        return 0;
    }
    set_errno(11);
    -1
}
pub unsafe extern "C" fn sem_wait(s: *const AtomicU32) -> c_int {
    let s = unsafe { &*s };
    while !take(s) {
        futex(s, 0, 0, None, 0);
    }
    0
}
/// Until a time of the wall clock.
pub unsafe extern "C" fn sem_timedwait(s: *const AtomicU32, until: *const TimeSpec) -> c_int {
    let (s, until) = unsafe { (&*s, *until) };
    while !take(s) {
        if !(0..1_000_000_000).contains(&until.nanoseconds) {
            set_errno(22);
            return -1;
        }
        let mut now = TimeSpec::default();
        unsafe { sys::clock_gettime(0, &mut now) };
        let mut left = TimeSpec { seconds: until.seconds.saturating_sub(now.seconds), nanoseconds: until.nanoseconds - now.nanoseconds };
        if left.nanoseconds < 0 {
            left = TimeSpec { seconds: left.seconds.saturating_sub(1), nanoseconds: left.nanoseconds + 1_000_000_000 };
        }
        if left.seconds < 0 {
            set_errno(110);
            return -1;
        }
        futex(s, 0, 0, Some(left), 0);
    }
    0
}

/// No setting of one is known here, so there is nothing to fill in.
pub extern "C" fn rwlockattr_init(_a: *mut c_long) -> c_int {
    0
}

/// The two are a block of C, `pthread_cleanup_push(...); ... pthread_cleanup_pop(run);`, over a variable of the caller's for
/// Android's own list. The list here is the thread's: one that ends inside a block runs it at its end.
pub extern "C" fn cleanup_push(_variable: *mut c_void, call: extern "C" fn(*mut c_void), with: *mut c_void) {
    thread::with(|t, _| t.cleanup_push(Destructor(call as usize as u64), with as u64));
}
pub unsafe extern "C" fn cleanup_pop(_variable: *mut c_void, run: c_int) {
    let last = thread::with(|t, _| t.cleanup_pop());
    if let Some((call, with)) = last.filter(|_| run != 0) {
        // SAFETY: what `cleanup_push` was given.
        unsafe { std::mem::transmute::<usize, extern "C" fn(*mut c_void)>(call.0 as usize)(with as *mut c_void) };
    }
}
/// The Mac ends the thread on top of the caller's own stack, so what its cleanup blocks point to is still there when
/// [`thread`]'s end calls them: after the thread's local variables' destructors and before its keys', as on Android.
pub unsafe extern "C" fn exit(value: *mut c_void) -> ! {
    // The block that has them called, for a thread that asked for nothing yet.
    thread::with(|_, _| ());
    unsafe { sys::pthread_exit(value) }
}
