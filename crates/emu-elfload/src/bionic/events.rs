//! Linux's files that say when something happens: `epoll`, `eventfd` and `timerfd`. Each is a kqueue here, which is a
//! file too: another kqueue, `poll` and `select` see one of them ready as they do on Linux.

use std::collections::BTreeMap;
use std::ffi::{c_int, c_short, c_void};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use super::{put, set_errno, unsupported};
use crate::sys::{self, TimeSpec};

const READ: c_short = -1;
const WRITE: c_short = -2;
const TIMER: c_short = -7;
const EXCEPT: c_short = -15;
const USER: c_short = -10;
const ADD: u16 = 1;
const DELETE: u16 = 2;
const DISABLE: u16 = 8;
const ONCE: u16 = 0x10;
const CLEAR: u16 = 0x20;
const FAILED: u16 = 0x4000;
const END: u16 = 0x8000;

/// `struct kevent`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Event {
    file: usize,
    kind: c_short,
    flags: u16,
    more: u32,
    data: isize,
    user: usize,
}

const IN: u32 = 1;
/// Data out of band, which only a socket has.
const URGENT: u32 = 2;
const OUT: u32 = 4;
const ERROR: u32 = 8;
const HANG_UP: u32 = 0x10;
const HALF_CLOSED: u32 = 0x2000;
const ONE_SHOT: u32 = 1 << 30;
const EDGE: u32 = 1 << 31;
/// Those, and the names that are the same on a Mac: EPOLLRDNORM, EPOLLWRNORM, and EPOLLEXCLUSIVE and EPOLLWAKEUP, hints.
const KNOWN: u32 = IN | URGENT | OUT | ERROR | HANG_UP | HALF_CLOSED | ONE_SHOT | EDGE | 0x40 | 0x100 | 3 << 28;

/// `struct epoll_event`, which is packed on x86 alone.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Told {
    pub events: u32,
    pub data: u64,
}

#[derive(Debug)]
struct Count {
    n: u64,
    /// EFD_SEMAPHORE: a read takes one.
    one_by_one: bool,
}
#[derive(Debug, Default)]
struct Alarm {
    clock: c_int,
    /// When it goes off next, on its clock, and how long after that again; 0 for never.
    next: i128,
    every: i128,
}
#[derive(Debug)]
enum What {
    Epoll(BTreeMap<c_int, Told>),
    Count(Count),
    Alarm(Alarm),
}
#[derive(Debug)]
struct Made {
    what: Mutex<What>,
    /// O_NONBLOCK, which a kqueue can't be told.
    at_once: std::sync::atomic::AtomicBool,
}

static FILES: Mutex<BTreeMap<c_int, Arc<Made>>> = Mutex::new(BTreeMap::new());
/// How many there are: most libraries have none, and read and close files all the time.
static MANY: AtomicUsize = AtomicUsize::new(0);

fn files<T>(f: impl FnOnce(&mut BTreeMap<c_int, Arc<Made>>) -> T) -> T {
    let mut all = FILES.lock().unwrap_or_else(PoisonError::into_inner);
    let answer = f(&mut all);
    MANY.store(all.len(), Ordering::Release);
    answer
}

/// What this file is, if one of these.
fn made(file: c_int) -> Option<Arc<Made>> {
    if MANY.load(Ordering::Acquire) == 0 {
        return None;
    }
    let found = files(|all| all.get(&file).cloned())?;
    // Java may have closed it, and another file may have its number.
    // SAFETY: nothing is changed and nothing is asked for.
    if unsafe { sys::kevent(file, std::ptr::null(), 0, std::ptr::null_mut(), 0, std::ptr::null()) } == 0 {
        return Some(found);
    }
    files(|all| all.remove(&file));
    None
}

fn new(what: What, at_once: bool) -> c_int {
    // SAFETY: takes nothing. A child never inherits a kqueue: O_CLOEXEC is always as if given.
    let file = put(unsafe { sys::kqueue() });
    if file >= 0 {
        files(|all| all.insert(file, Arc::new(Made { what: Mutex::new(what), at_once: at_once.into() })));
    }
    file
}

/// Tells the kqueue; the first of `changes` that fails is the answer's.
fn change(queue: c_int, changes: &[Event]) -> c_int {
    // SAFETY: as many as there are, and no room for an answer.
    put(unsafe { sys::kevent(queue, changes.as_ptr(), changes.len() as c_int, std::ptr::null_mut(), 0, std::ptr::null()) })
}

fn refuse(android: c_int) -> c_int {
    set_errno(android);
    -1
}

/// `dup` and its relatives: the copy is the same thing.
pub fn copied(from: c_int, to: c_int) -> c_int {
    if to >= 0 && to != from {
        let one = made(from);
        if one.is_some() || MANY.load(Ordering::Acquire) != 0 {
            files(|all| match one {
                Some(one) => all.insert(to, one),
                None => all.remove(&to),
            });
        }
    }
    to
}

pub unsafe extern "C" fn close(file: c_int) -> c_int {
    if MANY.load(Ordering::Acquire) != 0 {
        files(|all| all.remove(&file));
    }
    // SAFETY: a number, whatever it names.
    put(unsafe { sys::close(file) })
}

/// F_GETFL and F_SETFL for one of these: O_RDWR, and O_NONBLOCK, which is all that can change.
pub fn settings(file: c_int, set: Option<c_int>) -> Option<c_int> {
    let made = made(file)?;
    Some(match set {
        None => 2 | if made.at_once.load(Ordering::Relaxed) { 0x800 } else { 0 },
        Some(flags) => {
            made.at_once.store(flags & 0x800 != 0, Ordering::Relaxed);
            0
        }
    })
}

pub extern "C" fn epoll_create1(flags: c_int) -> c_int {
    if flags & !0x8_0000 != 0 { refuse(22) } else { new(What::Epoll(BTreeMap::new()), false) }
}
pub extern "C" fn epoll_create(size: c_int) -> c_int {
    if size <= 0 { refuse(22) } else { epoll_create1(0) }
}

/// The filters for what is asked of a file. Asked for nothing, it isn't watched at all: Linux still tells its end then.
fn filters(file: c_int, asked: u32) -> Vec<Event> {
    let flags = ADD | if asked & EDGE == 0 { 0 } else { CLEAR };
    let mut all = Vec::new();
    for (wanted, kind) in [(asked & (IN | HALF_CLOSED | 0x40) != 0, READ), (asked & (OUT | 0x100) != 0, WRITE)] {
        if wanted {
            all.push(Event { file: file as usize, kind, flags, ..Event::default() });
        }
    }
    if asked & URGENT != 0 && is_socket(file) {
        // NOTE_OOB
        all.push(Event { file: file as usize, kind: EXCEPT, flags, more: 2, ..Event::default() });
    }
    all
}

fn forget(queue: c_int, file: c_int) {
    for kind in [READ, WRITE, EXCEPT] {
        let gone = Event { file: file as usize, kind, flags: DELETE, ..Event::default() };
        // SAFETY: one change; that there is none to delete is no failure.
        unsafe { sys::kevent(queue, &gone, 1, std::ptr::null_mut(), 0, std::ptr::null()) };
    }
}

/// Whether the queue still watches a file: closed, a file leaves it, and its number may come back.
fn watched(queue: c_int, file: c_int, asked: u32) -> bool {
    let all = filters(file, asked);
    // ENABLE alone changes nothing that is enabled, and fails for what isn't there.
    all.is_empty()
        || all.iter().any(|e| {
            let same = Event { flags: 4, ..*e };
            // SAFETY: one change.
            unsafe { sys::kevent(queue, &same, 1, std::ptr::null_mut(), 0, std::ptr::null()) == 0 }
        })
}

pub unsafe extern "C" fn epoll_ctl(queue: c_int, how: c_int, file: c_int, event: *const Told) -> c_int {
    let Some(one) = made(queue) else { return refuse(9) };
    let mut what = one.what.lock().unwrap_or_else(PoisonError::into_inner);
    let What::Epoll(all) = &mut *what else { return refuse(22) };
    let before = errno_kept(|| all.get(&file).is_some_and(|t| watched(queue, file, t.events)));
    match (how, before) {
        (1, true) => return refuse(17),
        (2 | 3, false) => {
            all.remove(&file);
            return refuse(2);
        }
        (2, true) => {
            all.remove(&file);
            errno_kept(|| forget(queue, file));
            return 0;
        }
        (1 | 3, _) => {}
        _ => return refuse(22),
    }
    // SAFETY: the caller's event, which these two need.
    let Some(event) = (unsafe { event.as_ref() }) else { return refuse(14) };
    if event.events & !KNOWN != 0 {
        unsupported("epoll_ctl", "the events", i64::from(event.events & !KNOWN));
    }
    if how == 1 {
        // Always ready, a file on a disk isn't one to wait for.
        let mut s = std::mem::MaybeUninit::<super::files::Stat>::uninit();
        // SAFETY: room for one, and read only when it was filled.
        let kind = unsafe { if super::files::fstat(file, s.as_mut_ptr()) != 0 { return -1 } else { s.assume_init().mode & 0o17_0000 } };
        if matches!(kind, 0o10_0000 | 0o4_0000) {
            return refuse(1);
        }
    }
    errno_kept(|| forget(queue, file));
    let filters = filters(file, event.events);
    if !filters.is_empty() && change(queue, &filters) != 0 {
        all.remove(&file);
        return -1;
    }
    all.insert(file, *event);
    0
}

fn is_socket(file: c_int) -> bool {
    let (mut kind, mut size) = (0 as c_int, 4u32);
    // SAFETY: SO_TYPE, an `int`. Only a socket has one.
    errno_kept(|| unsafe { sys::getsockopt(file, 0xffff, 0x1008, (&raw mut kind).cast(), &mut size) } == 0)
}

fn errno_kept<T>(f: impl FnOnce() -> T) -> T {
    let before = super::errno();
    let answer = f();
    set_errno(before);
    answer
}

/// What Linux says of a file for which the kqueue said this.
fn seen(e: &Event, asked: u32) -> u32 {
    if e.kind == EXCEPT {
        return if e.more & 2 != 0 { URGENT } else { 0 };
    }
    let (ready, normal) = if e.kind == READ { (IN, 0x40) } else { (OUT, 0x100) };
    let mut all = (ready | normal) & asked;
    if e.flags & END != 0 {
        all = match (e.kind, is_socket(e.file as c_int)) {
            (READ, true) => all | HALF_CLOSED & asked,
            // A pipe whose writers are gone, with or without something left to read.
            (READ, false) => HANG_UP | if e.data > 0 { all } else { 0 },
            (_, true) => all | HANG_UP,
            (_, false) => all | ERROR,
        };
        if e.more != 0 {
            all |= ERROR;
        }
    }
    all
}

pub unsafe extern "C" fn epoll_wait(queue: c_int, to: *mut Told, room: c_int, milliseconds: c_int) -> c_int {
    let left = TimeSpec { seconds: i64::from(milliseconds / 1000), nanoseconds: i64::from(milliseconds % 1000) * 1_000_000 };
    // SAFETY: the caller's.
    unsafe { wait(queue, to, room, (milliseconds >= 0).then_some(left)) }
}
/// A mask would have to be set and taken back with the wait: no library has needed one.
pub unsafe extern "C" fn epoll_pwait(queue: c_int, to: *mut Told, room: c_int, milliseconds: c_int, mask: *const u64) -> c_int {
    if !mask.is_null() {
        unsupported("epoll_pwait", "a mask", 1);
    }
    // SAFETY: the caller's.
    unsafe { epoll_wait(queue, to, room, milliseconds) }
}

unsafe fn wait(queue: c_int, to: *mut Told, room: c_int, left: Option<TimeSpec>) -> c_int {
    let Some(one) = made(queue) else { return refuse(9) };
    if room <= 0 || !matches!(*one.what.lock().unwrap_or_else(PoisonError::into_inner), What::Epoll(_)) {
        return refuse(22);
    }
    let end = left.map(|l| sys::now() + i128::from(l.seconds) * 1_000_000_000 + i128::from(l.nanoseconds));
    let mut came = vec![Event::default(); room.min(256) as usize];
    loop {
        let left = end.map(|e| span((e - sys::now()).max(0)));
        let until = left.as_ref().map_or(std::ptr::null(), std::ptr::from_ref);
        // SAFETY: as much room as is said.
        let n = put(unsafe { sys::kevent(queue, std::ptr::null(), 0, came.as_mut_ptr(), came.len() as c_int, until) });
        if n < 0 {
            return n;
        }
        let mut what = one.what.lock().unwrap_or_else(PoisonError::into_inner);
        let What::Epoll(all) = &mut *what else { return refuse(22) };
        let mut told: Vec<(c_int, Told)> = Vec::new();
        for e in came.iter().take(n as usize).filter(|e| e.flags & FAILED == 0) {
            let file = e.file as c_int;
            // Taken out by another thread since.
            let Some(asked) = all.get(&file) else { continue };
            let events = seen(e, asked.events);
            match told.iter_mut().find(|t| t.0 == file) {
                Some(t) => t.1.events |= events,
                None => told.push((file, Told { events, data: asked.data })),
            }
        }
        told.retain(|t| t.1.events != 0);
        for (file, _) in &told {
            let asked = all.get(file).map_or(0, |t| t.events);
            if asked & ONE_SHOT != 0 {
                // It stays known, for EPOLL_CTL_MOD, and silent.
                let still = filters(*file, asked).into_iter().map(|e| Event { flags: DISABLE, ..e }).collect::<Vec<_>>();
                errno_kept(|| change(queue, &still));
            }
        }
        if !told.is_empty() || n == 0 && end.is_some_and(|e| sys::now() >= e) {
            for (i, (_, t)) in told.iter().enumerate() {
                // SAFETY: at most one for each event, of which there were at most `room`.
                unsafe { to.add(i).write(*t) };
            }
            return told.len() as c_int;
        }
    }
}

fn span(nanoseconds: i128) -> TimeSpec {
    TimeSpec { seconds: (nanoseconds / 1_000_000_000) as i64, nanoseconds: (nanoseconds % 1_000_000_000) as i64 }
}
fn nanoseconds(t: TimeSpec) -> i128 {
    i128::from(t.seconds) * 1_000_000_000 + i128::from(t.nanoseconds)
}

/// Has the file ready to read, or not.
fn ready(file: c_int, on: bool) -> c_int {
    let event = |flags, more| Event { kind: USER, flags, more, ..Event::default() };
    // NOTE_TRIGGER
    if on { change(file, &[event(ADD, 0), event(0, 0x0100_0000)]) } else { errno_kept(|| change(file, &[event(DELETE, 0)])) }
}

pub extern "C" fn eventfd(n: u32, flags: c_int) -> c_int {
    if flags & !0x8_0801 != 0 {
        return refuse(22);
    }
    let file = new(What::Count(Count { n: n.into(), one_by_one: flags & 1 != 0 }), flags & 0x800 != 0);
    if file >= 0 && n != 0 {
        ready(file, true);
    }
    file
}

/// The next time after `now` that an alarm goes off, as a kqueue takes it.
fn arm(file: c_int, a: &Alarm) -> c_int {
    let timer = |flags, data| Event { file: 1, kind: TIMER, flags, more: 4, data, user: 0 };
    errno_kept(|| change(file, &[timer(DELETE, 0)]));
    if a.next == 0 {
        return 0;
    }
    let left = (a.next - clock(a.clock)).clamp(1, isize::MAX as i128) as isize;
    // NOTE_NSECONDS, and NOTE_MACH_CONTINUOUS_TIME for a clock that goes on while the Mac sleeps.
    let asleep = if matches!(a.clock, 7 | 9) { 0x80 } else { 0 };
    change(file, &[Event { more: 4 | asleep, ..timer(ADD | ONCE, left) }])
}
fn clock(n: c_int) -> i128 {
    let n = match n {
        8 => 0,
        9 => 7,
        n => n,
    };
    let mut now = TimeSpec::default();
    // SAFETY: room for one.
    unsafe { super::threads::clock_gettime(n, &mut now) };
    nanoseconds(now)
}

pub extern "C" fn timerfd_create(clock: c_int, flags: c_int) -> c_int {
    if flags & !0x8_0800 != 0 || !matches!(clock, 0 | 1 | 7 | 8 | 9) {
        return refuse(22);
    }
    new(What::Alarm(Alarm { clock, ..Alarm::default() }), flags & 0x800 != 0)
}

/// `struct itimerspec`: every, and first.
type Times = [TimeSpec; 2];

fn told(a: &Alarm) -> Times {
    let now = clock(a.clock);
    let left = match a.next {
        0 => 0,
        // One that goes off again and again is due at the next of its times, read or not.
        n if n <= now && a.every > 0 => a.every - (now - n) % a.every,
        n => (n - now).max(0),
    };
    [span(a.every), span(left)]
}

pub unsafe extern "C" fn timerfd_settime(file: c_int, flags: c_int, new: *const Times, old: *mut Times) -> c_int {
    let Some(one) = made(file) else { return refuse(9) };
    let mut what = one.what.lock().unwrap_or_else(PoisonError::into_inner);
    let What::Alarm(a) = &mut *what else { return refuse(22) };
    // SAFETY: the caller's.
    let Some([every, first]) = (unsafe { new.as_ref() }) else { return refuse(14) };
    let well = |t: &TimeSpec| t.seconds >= 0 && (0..1_000_000_000).contains(&t.nanoseconds);
    // TFD_TIMER_CANCEL_ON_SET, of a clock that is never set here.
    if flags & !3 != 0 || !well(every) || !well(first) {
        return refuse(22);
    }
    if !old.is_null() {
        // SAFETY: room for one, says the caller.
        unsafe { old.write(told(a)) };
    }
    let first = nanoseconds(*first);
    a.next = if first == 0 || flags & 1 != 0 { first } else { clock(a.clock) + first };
    a.every = nanoseconds(*every);
    arm(file, a)
}

pub unsafe extern "C" fn timerfd_gettime(file: c_int, to: *mut Times) -> c_int {
    let Some(one) = made(file) else { return refuse(9) };
    let what = one.what.lock().unwrap_or_else(PoisonError::into_inner);
    let What::Alarm(a) = &*what else { return refuse(22) };
    // SAFETY: room for one, says the caller.
    unsafe { to.write(told(a)) };
    0
}

/// `read` of one of these: eight bytes, how often it happened. `None` for any other file.
pub unsafe fn read(file: c_int, to: *mut c_void, size: usize) -> Option<isize> {
    let one = made(file)?;
    if size < 8 {
        return Some(refuse(22) as isize);
    }
    loop {
        let taken = {
            let mut what = one.what.lock().unwrap_or_else(PoisonError::into_inner);
            match &mut *what {
                What::Epoll(_) => return Some(refuse(22) as isize),
                What::Count(c) => {
                    let n = if c.one_by_one { c.n.min(1) } else { c.n };
                    c.n -= n;
                    if n != 0 && c.n == 0 {
                        ready(file, false);
                    }
                    n
                }
                What::Alarm(a) => {
                    let now = clock(a.clock);
                    if a.next == 0 || a.next > now {
                        0
                    } else {
                        let n = if a.every == 0 { 1 } else { 1 + (now - a.next) / a.every };
                        a.next = if a.every == 0 { 0 } else { a.next + n * a.every };
                        arm(file, a);
                        n as u64
                    }
                }
            }
        };
        if taken != 0 {
            // SAFETY: room for eight bytes.
            unsafe { to.cast::<u64>().write_unaligned(taken) };
            return Some(8);
        }
        if one.at_once.load(Ordering::Relaxed) {
            return Some(refuse(11) as isize);
        }
        // `struct pollfd`: the file, POLLIN, and what came.
        let mut wanted = (file, 1 as c_short, 0 as c_short);
        // SAFETY: one of them.
        if put(unsafe { sys::poll((&raw mut wanted).cast(), 1, -1) }) < 0 {
            return Some(-1);
        }
    }
}

/// `write` to one of these: an eventfd's count goes up by the eight bytes. `None` for any other file.
pub unsafe fn write(file: c_int, from: *const c_void, size: usize) -> Option<isize> {
    let one = made(file)?;
    let mut what = one.what.lock().unwrap_or_else(PoisonError::into_inner);
    let What::Count(c) = &mut *what else { return Some(refuse(22) as isize) };
    if size < 8 {
        return Some(refuse(22) as isize);
    }
    // SAFETY: eight bytes, says the caller.
    let more = unsafe { from.cast::<u64>().read_unaligned() };
    match c.n.checked_add(more) {
        None | Some(u64::MAX) if more == u64::MAX => return Some(refuse(22) as isize),
        // Linux waits here until someone reads: 2^64 events are a mistake, not a queue.
        None | Some(u64::MAX) => return Some(refuse(11) as isize),
        Some(n) => c.n = n,
    }
    if c.n != 0 && ready(file, true) != 0 {
        return Some(-1);
    }
    Some(8)
}

pub unsafe extern "C" fn eventfd_read(file: c_int, to: *mut u64) -> c_int {
    // SAFETY: room for one.
    if unsafe { super::files::read(file, to.cast(), 8) } == 8 { 0 } else { -1 }
}
pub unsafe extern "C" fn eventfd_write(file: c_int, n: u64) -> c_int {
    // SAFETY: eight bytes.
    if unsafe { super::files::write(file, (&raw const n).cast(), 8) } == 8 { 0 } else { -1 }
}

/// An `fd_set` and a `struct timeval` are the same on both sides, for a number of microseconds that is one.
pub unsafe extern "C" fn select(n: c_int, read: *mut c_void, write: *mut c_void, other: *mut c_void, left: *mut [i64; 2]) -> c_int {
    // SAFETY: the caller's.
    if unsafe { left.as_ref() }.is_some_and(|l| l[0] < 0 || !(0..1_000_000).contains(&l[1])) {
        return refuse(22);
    }
    // SAFETY: the caller's sets of as many bits as it says.
    put(unsafe { sys::select(n, read, write, other, left.cast()) })
}
