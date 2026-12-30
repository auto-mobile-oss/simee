//! Signals: Android's numbers, sets and handlers over the Mac's.
//!
//! A library's handler gets Android's number, `siginfo_t` and `ucontext_t`, and may change the registers it returns to.
//! ART's own handlers were there first and stay first, as Android's `libsigchain` has it: a fault outside a library's
//! code is ART's, which may throw a NullPointerException for it.

use std::cell::Cell;
use std::ffi::{c_int, c_long, c_void};
use std::io::Write as _;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use super::{errno, error, put, set_errno, unsupported};
use crate::sys::{self, SignalAction, SignalContext, SignalInfo, SignalStack};

/// The Mac's number for each of Android's, 0 for those it has none for (STKFLT and PWR).
const MACS: [u8; 32] =
    [0, 1, 2, 3, 4, 5, 6, 10, 8, 9, 30, 11, 31, 13, 14, 15, 0, 20, 19, 17, 18, 21, 22, 16, 24, 25, 26, 27, 28, 23, 0, 12];
const BUS: usize = 7;
const SEGV: usize = 11;

fn mac(n: c_int) -> Option<c_int> {
    let mac = usize::try_from(n).ok().and_then(|n| MACS.get(n)).copied().filter(|&m| m != 0);
    mac.map(c_int::from)
}
fn android(mac: c_int) -> usize {
    MACS.iter().position(|&m| c_int::from(m) == mac && m != 0).unwrap_or(0)
}

/// Android's `sigset_t`, signal 1 in its lowest bit. Those the Mac doesn't have never come.
fn set_to_mac(set: u64) -> u32 {
    (1..32).filter(|n| set >> (n - 1) & 1 != 0).filter_map(mac).fold(0, |all, m| all | 1 << (m - 1))
}
fn set_from_mac(set: u32) -> u64 {
    (1..32).filter(|&n| mac(n).is_some_and(|m| set >> (m - 1) & 1 != 0)).fold(0, |all, n| all | 1 << (n - 1))
}

pub unsafe extern "C" fn sigemptyset(set: *mut u64) -> c_int {
    unsafe { set.write(0) };
    0
}
pub unsafe extern "C" fn sigfillset(set: *mut u64) -> c_int {
    unsafe { set.write(u64::MAX) };
    0
}
fn bit(n: c_int) -> Option<u64> {
    if (1..=64).contains(&n) {
        return Some(1 << (n - 1));
    }
    set_errno(22);
    None
}
pub unsafe extern "C" fn sigaddset(set: *mut u64, n: c_int) -> c_int {
    let Some(bit) = bit(n) else { return -1 };
    unsafe { *set |= bit };
    0
}
pub unsafe extern "C" fn sigdelset(set: *mut u64, n: c_int) -> c_int {
    let Some(bit) = bit(n) else { return -1 };
    unsafe { *set &= !bit };
    0
}
pub unsafe extern "C" fn sigismember(set: *const u64, n: c_int) -> c_int {
    let Some(bit) = bit(n) else { return -1 };
    c_int::from(unsafe { *set } & bit != 0)
}

pub unsafe extern "C" fn pthread_sigmask(how: c_int, set: *const u64, before: *mut u64) -> c_int {
    if !set.is_null() && !(0..=2).contains(&how) {
        return 22;
    }
    let mut had = 0u32;
    let e = unsafe {
        let set = set.as_ref().map(|s| set_to_mac(*s));
        sys::pthread_sigmask(how + 1, set.as_ref().map_or(std::ptr::null(), std::ptr::from_ref), &mut had)
    };
    if e == 0 && !before.is_null() {
        unsafe { before.write(set_from_mac(had)) };
    }
    error(e)
}
pub unsafe extern "C" fn sigprocmask(how: c_int, set: *const u64, before: *mut u64) -> c_int {
    let e = unsafe { pthread_sigmask(how, set, before) };
    if e == 0 {
        return 0;
    }
    set_errno(e);
    -1
}
pub unsafe extern "C" fn sigwait(set: *const u64, to: *mut c_int) -> c_int {
    let set = set_to_mac(unsafe { *set });
    let mut n = 0;
    let e = unsafe { sys::sigwait(&set, &mut n) };
    if e == 0 {
        unsafe { to.write(android(n) as c_int) };
    }
    error(e)
}

/// Android's `struct sigaction`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Action {
    pub flags: c_int,
    /// 0 is the default, 1 ignores.
    pub handler: usize,
    pub mask: u64,
    pub restorer: usize,
}

const RESET: c_int = c_int::MIN;
/// Android's flags and the Mac's: NOCLDSTOP, NOCLDWAIT, SIGINFO, ONSTACK, RESTART, NODEFER, RESETHAND.
const FLAGS: [(c_int, c_int); 7] = [(1, 8), (2, 0x20), (4, 0x40), (0x0800_0000, 1), (0x1000_0000, 2), (0x4000_0000, 0x10), (RESET, 4)];
/// SA_RESTORER, which bionic sets for itself, and two that only say what a kernel can do (SA_UNSUPPORTED,
/// SA_EXPOSE_TAGBITS).
const IGNORED: c_int = 0x0400_0000 | 0x400 | 0x800;

/// What a library asked for one signal, read by the handler itself and so in single words.
struct Asked {
    handler: AtomicUsize,
    mask: AtomicU64,
    flags: AtomicU64,
}
static ASKED: [Asked; 65] = [const { Asked { handler: AtomicUsize::new(0), mask: AtomicU64::new(0), flags: AtomicU64::new(0) } }; 65];

/// What was there before a library asked, by the Mac's number: ART's, or the default.
struct Before {
    known: AtomicBool,
    handler: AtomicUsize,
    flags: AtomicU64,
}
static BEFORE: [Before; 32] =
    [const { Before { known: AtomicBool::new(false), handler: AtomicUsize::new(0), flags: AtomicU64::new(0) } }; 32];

/// Has the Mac's signal `n` come to `came`, or gives it back.
fn install(n: c_int, ours: bool, mask: u64, flags: c_int) -> c_int {
    let before = &BEFORE[n as usize];
    if !before.known.load(Ordering::Acquire) {
        let mut had = SignalAction::default();
        // SAFETY: only asks, with room for the answer.
        if unsafe { sys::sigaction(n, std::ptr::null(), &mut had) } != 0 {
            return -1;
        }
        before.handler.store(had.handler, Ordering::Relaxed);
        before.flags.store(u64::from(had.mask) << 32 | u64::from(had.flags as u32), Ordering::Relaxed);
        before.known.store(true, Ordering::Release);
    }
    let packed = before.flags.load(Ordering::Relaxed);
    let new = if ours {
        // SA_SIGINFO, always: `came` wants to know.
        let flags = FLAGS.iter().filter(|f| flags & f.0 != 0).fold(0x40, |all, f| all | f.1);
        SignalAction { handler: came as *const () as usize, mask: set_to_mac(mask), flags }
    } else {
        SignalAction { handler: before.handler.load(Ordering::Relaxed), mask: (packed >> 32) as u32, flags: packed as u32 as c_int }
    };
    // SAFETY: `came` is a handler of this kind, and what was there before is one still.
    unsafe { sys::sigaction(n, &new, std::ptr::null_mut()) }
}

pub unsafe extern "C" fn sigaction(n: c_int, new: *const Action, old: *mut Action) -> c_int {
    // One at a time; the handler itself takes no lock.
    static ASKING: Mutex<()> = Mutex::new(());
    // SIGKILL and SIGSTOP are nobody's to handle.
    if !(1..=64).contains(&n) || matches!(n, 9 | 19) && !new.is_null() {
        set_errno(22);
        return -1;
    }
    let _held = ASKING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let asked = &ASKED[n as usize];
    let had = Action {
        flags: asked.flags.load(Ordering::Relaxed) as u32 as c_int,
        handler: asked.handler.load(Ordering::Relaxed),
        mask: asked.mask.load(Ordering::Relaxed),
        restorer: 0,
    };
    if let Some(&a) = unsafe { new.as_ref() } {
        let left = a.flags & !FLAGS.iter().fold(IGNORED, |all, f| all | f.0);
        if left != 0 {
            unsupported("sigaction", "the flags", i64::from(left));
        }
        asked.mask.store(a.mask, Ordering::Relaxed);
        asked.flags.store(u64::from(a.flags as u32), Ordering::Relaxed);
        asked.handler.store(a.handler, Ordering::Release);
        // A page that may not be touched is SIGBUS on a Mac and SIGSEGV on Android.
        let also = if n as usize == SEGV { mac(BUS as c_int) } else { None };
        // One the Mac has no number for, a real-time one among them, never comes: what was asked is kept, and that is all.
        for number in [mac(n), also].into_iter().flatten() {
            let wanted = a.handler != 0 || number == 10 && [BUS, SEGV].iter().any(|&n| ASKED[n].handler.load(Ordering::Relaxed) != 0);
            if put(install(number, wanted, a.mask, a.flags)) != 0 {
                return -1;
            }
        }
    }
    if !old.is_null() {
        unsafe { old.write(had) };
    }
    0
}

/// bionic's, which starts interrupted calls again.
pub unsafe extern "C" fn signal(n: c_int, handler: usize) -> usize {
    let mut old = Action::default();
    let new = Action { flags: 0x1000_0000, handler, ..Action::default() };
    if unsafe { sigaction(n, &new, &mut old) } == 0 { old.handler } else { usize::MAX }
}

/// Where the libraries' code is, for a handler, which can take no lock: a start and an end each.
static CODE: [[AtomicU64; 2]; 1024] = [const { [AtomicU64::new(0), AtomicU64::new(0)] }; 1024];

/// From now on a fault in `start..end` is a library's.
pub fn is_code(start: u64, end: u64) {
    for place in &CODE {
        // The end first, so that a start is never seen without it.
        if place[1].compare_exchange(0, end, Ordering::AcqRel, Ordering::Relaxed).is_ok() {
            place[0].store(start, Ordering::Release);
            return;
        }
    }
}
fn in_code(at: u64) -> bool {
    CODE.iter().take_while(|p| p[1].load(Ordering::Acquire) != 0).any(|p| {
        let start = p[0].load(Ordering::Acquire);
        start != 0 && (start..p[1].load(Ordering::Relaxed)).contains(&at)
    })
}

/// Android's `siginfo_t`: number, errno, code, then who sent it or where the fault was.
#[repr(C, align(8))]
struct Info {
    numbers: [c_int; 4],
    rest: [u64; 14],
}

/// Android's `ucontext_t` for arm64. The registers of floating point follow those of `sigcontext`, in a record.
#[repr(C, align(16))]
struct Context {
    flags: u64,
    link: u64,
    stack: [u64; 3],
    mask: u64,
    unused: [u64; 16],
    fault: u64,
    /// x0 to x30, the stack pointer, the program counter and the flags.
    registers: [u64; 34],
    pad: u64,
    record: [u32; 4],
    vectors: [u128; 32],
    end: [u128; 223],
}
const _: () = assert!(size_of::<Info>() == 128 && std::mem::offset_of!(Info, rest) == 16);
const _: () =
    assert!(std::mem::offset_of!(Context, fault) == 176 && std::mem::offset_of!(Context, record) == 464 && size_of::<Context>() == 4560);

/// The number Android has for what came, and its code.
fn meaning(mac: c_int, code: c_int, syndrome: u32) -> (usize, c_int) {
    // Sent by a process: SI_USER, whose number is another.
    if matches!(code, 0 | 0x1_0001) {
        return (android(mac), 0);
    }
    match mac {
        // SEGV_ACCERR, but for an address that isn't aligned. A page past its file's end, which is SIGBUS on Android too,
        // can't be told from one that may not be touched.
        10 if syndrome & 0x3f != 0x21 => (SEGV, 2),
        // Floating point first on a Mac, whole numbers first on Android.
        8 => (8, [0, 3, 4, 5, 6, 7, 8, 1, 2].get(code as usize).copied().unwrap_or(code)),
        // The Mac sends it for nothing but an address that isn't there, whatever its code says.
        11 => (SEGV, 1),
        _ => (android(mac), code),
    }
}

/// Says where a library's code faulted, for the first few faults: what comes after it, a library's own handler or ART's,
/// knows nothing of these libraries. Takes no memory and no lock.
fn tell(number: usize, code: c_int, pc: u64, back: u64, at: u64) {
    static TOLD: AtomicU64 = AtomicU64::new(0);
    if TOLD.fetch_add(1, Ordering::Relaxed) >= 8 {
        return;
    }
    let mut line = std::io::Cursor::new([0u8; 512]);
    // A line that is too long is cut.
    let _ = write!(line, "loader: signal {number}, code {code}, address {at:#x}");
    for (what, address) in [("at", pc), ("called from", back)] {
        let _ = match crate::loads::owner_if_free(address) {
            Some(l) => {
                let name = l.library.path.to_bytes().rsplit(|b| *b == b'/').next().and_then(|n| std::str::from_utf8(n).ok());
                write!(line, ", {what} {}+{:#x}", name.unwrap_or("?"), address - l.library.exports.base)
            }
            None => write!(line, ", {what} {address:#x}"),
        };
    }
    let _ = writeln!(line);
    crate::said::bytes(&line.get_ref()[..line.position() as usize]);
}

/// The handler the Mac calls.
unsafe extern "C" fn came(n: c_int, info: *mut SignalInfo, context: *mut SignalContext) {
    let kept = errno();
    // SAFETY: the kernel's own, for this call.
    let (seen, machine) = unsafe { (&*info, &mut *(*context).machine) };
    let (number, code) = meaning(n, seen.code, machine.syndrome);
    let asked = &ASKED[number];
    let handler = asked.handler.load(Ordering::Acquire);
    let before = &BEFORE[n as usize];
    let first = before.handler.load(Ordering::Relaxed);
    let sent = code == 0;
    if !sent && (in_code(machine.pc) || in_code(machine.registers[30])) {
        tell(number, code, machine.pc, machine.registers[30], seen.at);
    }
    let ours = handler > 1 && (first <= 1 || sent || in_code(machine.pc) || in_code(machine.registers[30]));
    if !ours {
        if handler == 1 && sent {
            return;
        }
        if first > 1 {
            // SAFETY: the handler that was there, of the kind its flags say; one with one argument ignores the others.
            unsafe {
                std::mem::transmute::<usize, unsafe extern "C" fn(c_int, *mut SignalInfo, *mut SignalContext)>(first)(n, info, context)
            };
        } else {
            // Its default is to end the process: it does, when the instruction runs again or the signal is sent again.
            // SAFETY: the default for a signal that is there.
            unsafe { sys::sigaction(n, &SignalAction::default(), std::ptr::null_mut()) };
            if sent {
                // SAFETY: to this thread, which has it blocked until this returns.
                unsafe { sys::pthread_kill(sys::pthread_self(), n) };
            }
        }
        return;
    }
    if asked.flags.load(Ordering::Relaxed) as u32 as c_int & RESET != 0 {
        asked.handler.store(0, Ordering::Release);
    }
    let mut told = Info { numbers: [number as c_int, 0, code, 0], rest: [0; 14] };
    told.rest[0] = if sent { u64::from(seen.pid as u32) | u64::from(seen.uid) << 32 } else { seen.at };
    // SAFETY: the context the kernel made, whose mask is a word.
    let blocked = unsafe { (*context).mask };
    let mut c = Context {
        flags: 0,
        link: 0,
        stack: [0; 3],
        mask: set_from_mac(blocked),
        unused: [0; 16],
        fault: machine.fault,
        registers: [0; 34],
        pad: 0,
        // FPSIMD_MAGIC, its size, FPSR and FPCR.
        record: [0x4650_8001, 528, machine.vector_state[0], machine.vector_state[1]],
        vectors: machine.vectors,
        end: [0; 223],
    };
    c.registers[..32].copy_from_slice(&machine.registers);
    (c.registers[32], c.registers[33]) = (machine.pc, u64::from(machine.flags));
    // SAFETY: what the library gave for this signal: a function that takes these three, or the first alone.
    unsafe {
        std::mem::transmute::<usize, unsafe extern "C" fn(c_int, *mut Info, *mut Context)>(handler)(number as c_int, &mut told, &mut c)
    };
    machine.registers.copy_from_slice(&c.registers[..32]);
    (machine.pc, machine.flags) = (c.registers[32], c.registers[33] as u32);
    machine.vectors = c.vectors;
    if c.mask != set_from_mac(blocked) {
        // SAFETY: as above.
        unsafe { (*context).mask = set_to_mac(c.mask) };
    }
    set_errno(kept);
}

/// Android's `stack_t`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stack {
    pub at: usize,
    pub flags: c_int,
    pub size: usize,
}

/// The least a Mac takes. Android's own SIGSTKSZ is half of it, so a smaller one is a larger one here, of this
/// thread's.
const LEAST: usize = 32768;

/// ART gives each of its threads one here, and at the thread's end frees whichever it finds. On Android it gives none, so
/// a library may well leave its own there. So ART's stays, a library's handlers run on it, and what the library gave is
/// only answered.
pub unsafe extern "C" fn sigaltstack(new: *const Stack, old: *mut Stack) -> c_int {
    thread_local! {
        static OWN: Cell<usize> = const { Cell::new(0) };
        /// What a library last had the kernel take, and what one gave while another's stayed.
        static TAKEN: Cell<usize> = const { Cell::new(0) };
        static GIVEN: Cell<Option<Stack>> = const { Cell::new(None) };
    }
    let mut had = SignalStack::default();
    let given = match unsafe { new.as_ref() } {
        None => None,
        Some(s) if s.flags & 2 != 0 => Some(SignalStack { at: 0, size: LEAST, flags: 4 }),
        Some(s) if s.flags != 0 => unsupported("sigaltstack", "the flags", i64::from(s.flags)),
        Some(s) if s.size < 2048 => {
            set_errno(12);
            return -1;
        }
        Some(s) if s.size < LEAST => {
            if OWN.get() == 0 {
                let Some(at) = sys::map(2 * LEAST, sys::READ | sys::WRITE) else {
                    set_errno(12);
                    return -1;
                };
                OWN.set(at as usize);
            }
            Some(SignalStack { at: OWN.get(), size: 2 * LEAST, flags: 0 })
        }
        Some(s) => Some(SignalStack { at: s.at, size: s.size, flags: 0 }),
    };
    // SAFETY: room for the answer.
    if unsafe { sys::sigaltstack(std::ptr::null(), &mut had) } == 0 && had.flags & 4 == 0 && had.at != TAKEN.get() {
        let on = had.flags & 1;
        let before = GIVEN.get().unwrap_or(Stack { at: had.at, flags: 0, size: had.size });
        if let Some(s) = unsafe { new.as_ref() } {
            if on != 0 {
                set_errno(1);
                return -1;
            }
            GIVEN.set(Some(*s));
        }
        if !old.is_null() {
            unsafe { old.write(Stack { flags: before.flags | on, ..before }) };
        }
        return 0;
    }
    GIVEN.set(None);
    // SAFETY: room for the answer, and a stack that is the library's or this thread's own.
    let r = put(unsafe { sys::sigaltstack(given.as_ref().map_or(std::ptr::null(), std::ptr::from_ref), &mut had) });
    if let (0, Some(s)) = (r, given) {
        TAKEN.set(s.at);
    }
    if r == 0 && !old.is_null() {
        let flags = had.flags & 1 | if had.flags & 4 != 0 { 2 } else { 0 };
        unsafe { old.write(Stack { at: had.at, flags, size: had.size }) };
    }
    r
}

pub extern "C" fn pthread_kill(thread: *mut c_void, n: c_int) -> c_int {
    if n == 0 {
        // SAFETY: a thread the library has, and no signal.
        return error(unsafe { sys::pthread_kill(thread, 0) });
    }
    let Some(n) = mac(n) else { return 22 };
    // SAFETY: a thread the library has.
    error(unsafe { sys::pthread_kill(thread, n) })
}
pub extern "C" fn raise(n: c_int) -> c_int {
    // SAFETY: this thread.
    let e = pthread_kill(unsafe { sys::pthread_self() }, n);
    if e == 0 {
        return 0;
    }
    set_errno(e);
    -1
}
/// To this process alone: nothing of an app's reaches another.
pub extern "C" fn kill(process: c_int, n: c_int) -> c_int {
    // SAFETY: takes nothing.
    if process != unsafe { sys::getpid() } {
        unsupported("kill", "the process", i64::from(process));
    }
    let Some(n) = (if n == 0 { Some(0) } else { mac(n) }) else {
        set_errno(22);
        return -1;
    };
    // SAFETY: this process.
    put(unsafe { sys::kill(process, n) })
}
pub extern "C" fn tgkill(process: c_int, thread: c_int, n: c_int) -> c_int {
    // SAFETY: takes nothing.
    if process != unsafe { sys::getpid() } {
        unsupported("tgkill", "the process", i64::from(process));
    }
    if thread != super::threads::gettid() {
        // SAFETY: `gettid_of` looks the thread up first. ESRCH when there is none of that number.
        let e = sys::threads(|t| (unsafe { super::threads::gettid_of(t) } == thread).then(|| pthread_kill(t, n))).unwrap_or(3);
        if e != 0 {
            set_errno(e);
            return -1;
        }
        return 0;
    }
    raise(n)
}

/// Android's `struct utsname`: six texts of 65 bytes.
pub unsafe extern "C" fn uname(to: *mut [u8; 390]) -> c_int {
    let to = unsafe { &mut *to };
    to.fill(0);
    for (text, at) in
        [&b"Linux"[..], b"localhost", b"6.12.0-simee", b"#1 SMP PREEMPT", b"aarch64", b"localdomain"].iter().zip(to.chunks_mut(65))
    {
        at[..text.len()].copy_from_slice(text);
    }
    0
}

/// Watching files (inotify), as a kernel built without it answers: ENOSYS, and no file of that kind.
pub extern "C" fn inotify_init() -> c_int {
    set_errno(38);
    -1
}
pub extern "C" fn inotify_none(_file: c_int, _more: c_long) -> c_int {
    set_errno(9);
    -1
}
