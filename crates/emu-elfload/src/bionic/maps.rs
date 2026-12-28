//! Memory a library maps, and locks and settings of its files, whose commands and structures have other numbers here.

use std::ffi::{c_int, c_long, c_short, c_void};
use std::sync::atomic::{AtomicU32, Ordering};

use super::{put, same_but_errno, set_errno, unsupported};
use crate::sys;

const FAILED: *mut c_void = std::ptr::without_provenance_mut(usize::MAX);

same_but_errno! {
    munmap(at: *mut c_void, size: usize) -> c_int;
    fsync(file: c_int) -> c_int;
    dup(file: c_int) -> c_int;
    dup2(file: c_int, to: c_int) -> c_int;
    pread(file: c_int, to: *mut c_void, size: usize, offset: i64) -> i64;
    pwrite(file: c_int, from: *const c_void, size: usize, offset: i64) -> i64;
}

/// Its result, with a failure's number put right. A mapping fails with -1, not null.
fn mapped(at: *mut c_void) -> *mut c_void {
    put(at.addr() as i64);
    at
}

/// Memory to write is never memory to run: a library that writes its own code asks for that, and no one has needed it.
fn protection(function: &str, p: c_int) -> c_int {
    if p & !7 != 0 || p & 6 == 6 {
        unsupported(function, "the protection", i64::from(p));
    }
    p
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
    mapped(unsafe { sys::mmap(at, size, protection("mmap", p), host, file, offset) })
}

pub unsafe extern "C" fn mprotect(at: *mut c_void, size: usize, p: c_int) -> c_int {
    put(unsafe { sys::mprotect(at, size, protection("mprotect", p)) })
}

/// The host has none. "No memory" is an answer every caller has to expect.
pub extern "C" fn mremap(_at: *mut c_void, _size: usize, _new: usize, _flags: c_int, _to: *mut c_void) -> *mut c_void {
    set_errno(12);
    FAILED
}

/// Advice, which changes nothing a library can see, but for MADV_DONTNEED: Android's memory reads as zero after it.
pub extern "C" fn madvise(_at: *mut c_void, _size: usize, advice: c_int) -> c_int {
    match advice {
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

/// Variadic on Android, where that makes no difference to a caller with one more argument.
pub unsafe extern "C" fn fcntl(file: c_int, command: c_int, argument: c_long) -> c_int {
    let value = argument as c_int;
    let host = |command: c_int, value: c_int| put(unsafe { sys::fcntl(file, command, value) });
    match command {
        // F_DUPFD, F_GETFD, F_SETFD
        0..=2 => host(command, value),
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
        1030 => host(67, value),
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
