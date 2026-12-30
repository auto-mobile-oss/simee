//! Memory a library maps, and locks and settings of its files, whose commands and structures have other numbers here.

use std::collections::BTreeMap;
use std::ffi::{c_int, c_long, c_short, c_void};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

use super::{put, same_but_errno, set_errno, unsupported};
use crate::sys;

const FAILED: *mut c_void = std::ptr::without_provenance_mut(usize::MAX);

same_but_errno! {
    fsync(file: c_int) -> c_int;
    pread(file: c_int, to: *mut c_void, size: usize, offset: i64) -> i64;
    pwrite(file: c_int, from: *const c_void, size: usize, offset: i64) -> i64;
}

/// Its result, with a failure's number put right. A mapping fails with -1, not null.
fn mapped(at: *mut c_void) -> *mut c_void {
    put(at.addr() as i64);
    at
}

/// Memory to write is never memory to run. A library that asks for both, to change code as it runs, is told EACCES, as
/// SELinux tells an app that may not.
fn protection(function: &str, p: c_int) -> Option<c_int> {
    if p & !7 != 0 {
        unsupported(function, "the protection", i64::from(p));
    }
    if p & 6 != 6 {
        return Some(p);
    }
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| say!("a library asked for memory it can both write and run ({function}): there is none here"));
    set_errno(13);
    None
}

pub unsafe extern "C" fn mmap(at: *mut c_void, size: usize, p: c_int, flags: c_int, file: c_int, offset: i64) -> *mut c_void {
    // Locked, filled at once, a stack's: hints. The rest have another number, or none.
    const FLAGS: [(c_int, c_int); 8] =
        [(1, 1), (2, 2), (0x10, 0x10), (0x20, 0x1000), (0x2000, 0), (0x4000, 0x40), (0x8000, 0), (0x2_0000, 0)];
    let left = FLAGS.iter().fold(flags, |left, f| left & !f.0);
    if left != 0 {
        unsupported("mmap", "the flags", i64::from(left));
    }
    let host = FLAGS.iter().filter(|f| flags & f.0 != 0).fold(0, |all, f| all | f.1);
    let file = if flags & 0x20 == 0 { file } else { -1 };
    if flags & 1 != 0 && file != -1 && p & !super::process::shared_protection(file) != 0 {
        super::set_errno(1);
        return FAILED;
    }
    let Some(p) = protection("mmap", p) else { return FAILED };
    let at = mapped(unsafe { sys::mmap(at, size, p, host, file, offset) });
    if at != FAILED {
        let kind = if flags & 1 != 0 { Some(Kind::Shared) } else { (file != -1).then_some(Kind::File) };
        others().set(at.addr() as u64, (at.addr() + size).next_multiple_of(PAGE) as u64, kind);
    }
    at
}

pub unsafe extern "C" fn munmap(at: *mut c_void, size: usize) -> c_int {
    // Before it is gone: afterwards another thread may be given the same addresses.
    if let Some(end) = at.addr().checked_add(size).and_then(|e| e.checked_next_multiple_of(PAGE)) {
        others().set(at.addr() as u64, end as u64, None);
    }
    put(unsafe { sys::munmap(at, size) })
}

const PAGE: usize = 0x4000;

/// What a mapping is, when it isn't memory of this process alone.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Shared,
    /// Private, and its pages come from a file.
    File,
}

/// The mappings a library made that aren't this process's own memory, by where they start, each with its end. A Mac tells
/// them apart no more once they were written to.
#[derive(Default)]
pub struct Others(BTreeMap<u64, (u64, Kind)>);

impl Others {
    const fn new() -> Others {
        Others(BTreeMap::new())
    }

    /// Those that reach into `start..end`, the last one first. None overlap.
    pub fn within(&self, start: u64, end: u64) -> impl Iterator<Item = (u64, u64, Kind)> + '_ {
        self.0.range(..end).rev().map(|(s, (e, k))| (*s, *e, *k)).take_while(move |o| o.1 > start)
    }

    /// What `start..end` is from now on; none is memory like any other.
    pub fn set(&mut self, start: u64, end: u64, kind: Option<Kind>) {
        if start >= end {
            return;
        }
        for (s, e, k) in self.within(start, end).collect::<Vec<_>>() {
            self.0.remove(&s);
            if s < start {
                self.0.insert(s, (start, k));
            }
            if e > end {
                self.0.insert(end, (e, k));
            }
        }
        if let Some(kind) = kind {
            self.0.insert(start, (end, kind));
        }
    }
}

fn others() -> MutexGuard<'static, Others> {
    static OTHERS: Mutex<Others> = Mutex::new(Others::new());
    OTHERS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// MADV_DONTNEED: memory of this process reads as zero from now on, and what others see too stays as it is.
unsafe fn unneeded(at: *mut c_void, size: usize) -> c_int {
    let start = at.addr();
    let Some(end) = start.checked_add(size).and_then(|e| e.checked_next_multiple_of(PAGE)).filter(|_| start.is_multiple_of(PAGE)) else {
        set_errno(22);
        return -1;
    };
    if start == end {
        return 0;
    }
    let mut kept: Vec<_> = others().within(start as u64, end as u64).collect();
    // Those would have the file's bytes again.
    let library = [start, end - 1].iter().any(|a| crate::loads::owner(*a as u64).is_some());
    if library || kept.iter().any(|k| k.2 == Kind::File) {
        unsupported("madvise", "MADV_DONTNEED for a file's pages, the advice", 4);
    }
    kept.reverse();
    let mut from = start;
    for (s, e, _) in kept {
        if unsafe { zero(from, (s as usize).max(from)) } != 0 {
            return -1;
        }
        from = (e as usize).min(end);
    }
    unsafe { zero(from, end) }
}

unsafe fn zero(start: usize, end: usize) -> c_int {
    if start == end {
        return 0;
    }
    let memory = std::ptr::with_exposed_provenance_mut(start);
    // MADV_ZERO, then MADV_FREE: a page of zeros the system may take back, and then it reads as zeros again.
    if unsafe { sys::madvise(memory, end - start, 11) } == 0 {
        unsafe { sys::madvise(memory, end - start, 5) };
        return 0;
    }
    // Memory that can't be written, or a system without MADV_ZERO: new memory in its place, protected as it was.
    let mut at = start;
    while at < end {
        let Some((from, to, p)) = sys::region(at).filter(|r| r.0 <= at) else {
            set_errno(12);
            return -1;
        };
        let to = to.min(end);
        debug_assert!(from <= at && at < to);
        // MAP_PRIVATE | MAP_FIXED | MAP_ANON
        let new = unsafe { sys::mmap(std::ptr::with_exposed_provenance_mut(at), to - at, p, 0x1012, -1, 0) };
        if mapped(new) == FAILED {
            return -1;
        }
        at = to;
    }
    0
}

pub unsafe extern "C" fn mprotect(at: *mut c_void, size: usize, p: c_int) -> c_int {
    let Some(p) = protection("mprotect", p) else { return -1 };
    put(unsafe { sys::mprotect(at, size, p) })
}

/// The host has none. "No memory" is an answer every caller has to expect.
pub extern "C" fn mremap(_at: *mut c_void, _size: usize, _new: usize, _flags: c_int, _to: *mut c_void) -> *mut c_void {
    set_errno(12);
    FAILED
}

/// Advice, which changes nothing a library can see, but for MADV_DONTNEED: Android's memory reads as zero after it.
pub unsafe extern "C" fn madvise(at: *mut c_void, size: usize, advice: c_int) -> c_int {
    match advice {
        4 => unsafe { unneeded(at, size) },
        // As the memory is used, MADV_WILLNEED, MADV_FREE, and about pages that may be merged, large or in a dump
        0..=3 | 8 | 12..=17 => 0,
        // What no kernel knows, which BoringSSL asks to see that it is told so, and memory a child process gets empty:
        // a kernel without it says the same.
        ..0 | 18 | 19 => {
            set_errno(22);
            -1
        }
        _ => unsupported("madvise", "the advice", i64::from(advice)),
    }
}

/// Android's `struct flock`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Lock {
    kind: c_short,
    from: c_short,
    start: i64,
    length: i64,
    owner: c_int,
}

/// Read, write, none.
const LOCKS: [c_short; 3] = [1, 3, 2];
/// O_APPEND and O_NONBLOCK: what F_SETFL can change.
const SETTINGS: [(c_int, c_int); 2] = [(0x400, 8), (0x800, 4)];

unsafe fn lock(file: c_int, command: c_int, l: *mut Lock) -> c_int {
    if l.is_null() {
        set_errno(14);
        return -1;
    }
    let asked = unsafe { *l };
    let Some(kind) = usize::try_from(asked.kind).ok().and_then(|k| LOCKS.get(k)) else {
        set_errno(22);
        return -1;
    };
    let mut host = sys::Lock { start: asked.start, length: asked.length, owner: 0, kind: *kind, from: asked.from };
    let r = put(unsafe { sys::fcntl(file, command + 2, &raw mut host) });
    // F_GETLK says who is in the way.
    if r == 0 && command == 5 {
        let kind = LOCKS.iter().position(|k| *k == host.kind).unwrap_or(2) as c_short;
        unsafe { *l = Lock { kind, from: host.from, start: host.start, length: host.length, owner: host.owner } };
    }
    r
}

pub extern "C" fn dup(file: c_int) -> c_int {
    super::events::copied(file, put(unsafe { sys::dup(file) }))
}
pub extern "C" fn dup2(file: c_int, to: c_int) -> c_int {
    super::events::copied(file, put(unsafe { sys::dup2(file, to) }))
}
/// Unlike `dup2`, it refuses a copy onto the same number, and knows one flag, O_CLOEXEC.
pub extern "C" fn dup3(file: c_int, to: c_int, flags: c_int) -> c_int {
    if file == to || flags & !0x8_0000 != 0 {
        set_errno(22);
        return -1;
    }
    let r = dup2(file, to);
    if r != -1 && flags != 0 {
        // SAFETY: FD_CLOEXEC, on the descriptor just made.
        unsafe { sys::fcntl(r, 2, 1) };
    }
    r
}

/// Variadic on Android, where that makes no difference to a caller with one more argument.
pub unsafe extern "C" fn fcntl(file: c_int, command: c_int, argument: c_long) -> c_int {
    let value = argument as c_int;
    let host = |command: c_int, value: c_int| put(unsafe { sys::fcntl(file, command, value) });
    match command {
        // F_DUPFD, F_GETFD, F_SETFD
        0 => super::events::copied(file, host(0, value)),
        1 | 2 => host(command, value),
        3 | 4 if let Some(answer) = super::events::settings(file, (command == 4).then_some(value)) => answer,
        // F_GETFL
        3 => match host(3, 0) {
            -1 => -1,
            flags => SETTINGS.iter().filter(|s| flags & s.1 != 0).fold(flags & 3, |all, s| all | s.0),
        },
        // F_SETFL, which passes over how a file was opened, and O_LARGEFILE
        4 => {
            let left = value & !(3 | 0x40 | 0x80 | 0x100 | 0x200 | 0x2_0000 | 0x8_0000 | 0x400 | 0x800);
            if left != 0 {
                unsupported("fcntl", "the flags", i64::from(left));
            }
            host(4, SETTINGS.iter().filter(|s| value & s.0 != 0).fold(0, |all, s| all | s.1))
        }
        5..=7 => unsafe { lock(file, command, std::ptr::with_exposed_provenance_mut(argument as usize)) },
        // F_DUPFD_CLOEXEC
        1030 => super::events::copied(file, host(67, value)),
        _ => unsupported("fcntl", "the command", i64::from(command)),
    }
}

/// `struct pollfd`, on both sides.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Poll {
    file: c_int,
    wanted: c_short,
    seen: c_short,
}

pub unsafe extern "C" fn poll(files: *mut Poll, n: u32, milliseconds: c_int) -> c_int {
    // POLLWRNORM is POLLOUT and POLLWRBAND another number; the rest are the same.
    let out = |e: c_short| e & 0xff | if e & 0x100 == 0 { 0 } else { 4 } | if e & 0x200 == 0 { 0 } else { 0x100 };
    let files: &mut [Poll] = if n == 0 { &mut [] } else { unsafe { std::slice::from_raw_parts_mut(files, n as usize) } };
    if let Some(f) = files.iter().find(|f| f.wanted & !0x3ff != 0) {
        unsupported("poll", "the events", i64::from(f.wanted));
    }
    let mut host: Vec<Poll> = files.iter().map(|f| Poll { wanted: out(f.wanted), ..*f }).collect();
    let r = put(unsafe { sys::poll(host.as_mut_ptr().cast(), n, milliseconds) });
    if r >= 0 {
        for (f, h) in files.iter_mut().zip(&host) {
            let normal = if h.seen & 4 != 0 { f.wanted & 0x104 } else { 0 };
            f.seen = h.seen & 0xfb | normal | if h.seen & 0x100 != 0 { 0x200 } else { 0 };
        }
    }
    r
}

pub extern "C" fn getpagesize() -> c_int {
    emu_elfmath::PAGE as c_int
}

/// `rand`, which starts from 1 on both sides and has no sequence anyone may count on.
pub extern "C" fn rand() -> c_int {
    static STATE: AtomicU32 = AtomicU32::new(1);
    let next = |s: u32| s.wrapping_mul(1_103_515_245).wrapping_add(12_345);
    let s = STATE.try_update(Ordering::Relaxed, Ordering::Relaxed, |s| Some(next(s))).unwrap_or_default();
    (next(s) >> 1) as c_int
}
