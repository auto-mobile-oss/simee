//! Host signals that are the guest's faults: a division, an SSE or x87 exception. And three that are the runtime's own: the return
//! stack is full, a stack access through a kept entry that holds nothing, and one to a page that was taken away after an earlier access of its
//! block had checked for both. The last looks like a misaligned operand, so the interpreter gets that too.
//!
//! The handler runs on a stack of its own, since rsp is the return stack in translated code. It claims a
//! fault only when this thread is in translated code and RIP is in the code cache. Every other one goes to the
//! handler that was there before, as the renderer's libraries and Rust's own have theirs.
//!
//! It is async-signal-safe: it reads a thread-local that needs no initialization, the signal's context and
//! statics that were set before it was installed, stores to plain memory, and calls only `sigaction`,
//! `pthread_sigmask` and `raise` (signal-safety(7)).

use std::cell::{Cell, RefCell};
use std::ffi::{c_int, c_void};
use std::io;
use std::ops::Range;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicPtr, Ordering, compiler_fence};

use emu_x86cpu::{CpuState, Exception, cr4};

use crate::Error;
use crate::area::own;
use crate::enter::{self, reason};
use crate::sys::Mapping;

/// What the handler needs to know of the area whose code this thread runs.
#[derive(Debug)]
pub(crate) struct Here {
    /// The area's shared pages.
    pub state: *mut u8,
    /// The guard page below the return stack.
    pub low: Range<usize>,
    /// Where the return stack starts, empty.
    pub top: usize,
    /// The inaccessible page of an empty kept entry.
    pub kept: usize,
    /// Where translated code is.
    pub code: Range<usize>,
}

thread_local! {
    /// The area whose code this thread is running, or null. Constant, and nothing to drop, so that reading it in a
    /// signal handler does nothing but read it.
    static HERE: AtomicPtr<Here> = const { AtomicPtr::new(std::ptr::null_mut()) };
    static READY: Cell<bool> = const { Cell::new(false) };
    static STACK: RefCell<Option<AltStack>> = const { RefCell::new(None) };
}

/// Vectors, as the signal's context has them (SDM volume 3A, table 7-1).
mod trap {
    pub const DE: i64 = 0;
    pub const GP: i64 = 13;
    pub const PF: i64 = 14;
    pub const MF: i64 = 16;
    pub const XM: i64 = 19;
}

/// The handlers that were there before.
static BEFORE: [OnceLock<libc::sigaction>; 2] = [OnceLock::new(), OnceLock::new()];

fn slot(signal: c_int) -> usize {
    usize::from(signal == libc::SIGFPE)
}

/// Installs the handlers, once for the process. A program that installs its own later has to pass on what it
/// doesn't know, as this does.
pub(crate) fn install() -> Result<(), Error> {
    static DONE: OnceLock<Option<i32>> = OnceLock::new();
    let failed = DONE.get_or_init(|| {
        [libc::SIGSEGV, libc::SIGFPE].into_iter().find_map(|signal| install_one(signal).err()).map(|e| e.raw_os_error().unwrap_or(0))
    });
    match failed {
        None => Ok(()),
        Some(code) => Err(Error::Os("installing the translator's fault handler", io::Error::from_raw_os_error(*code))),
    }
}

fn install_one(signal: c_int) -> io::Result<()> {
    let check = |r: c_int| if r == 0 { Ok(()) } else { Err(io::Error::last_os_error()) };
    // SAFETY: a zeroed sigaction is a valid one (SIG_DFL, no flags, no mask). The calls get pointers to locals.
    unsafe {
        let mut before: libc::sigaction = std::mem::zeroed();
        check(libc::sigaction(signal, std::ptr::null(), &mut before))?;
        // Before the handler can run and look for it.
        let _ = BEFORE[slot(signal)].set(before);
        let mut ours: libc::sigaction = std::mem::zeroed();
        ours.sa_sigaction = on_fault as extern "C" fn(c_int, *mut libc::siginfo_t, *mut c_void) as usize;
        ours.sa_flags = libc::SA_SIGINFO | libc::SA_ONSTACK;
        libc::sigemptyset(&mut ours.sa_mask);
        check(libc::sigaction(signal, &ours, std::ptr::null_mut()))
    }
}

/// What a signal stack needs for this handler and one it passes a fault on to, besides the kernel's frame.
const ENOUGH: usize = 16 << 10;

/// The signal stack this module gave the thread, and the one that was there before.
struct AltStack {
    ours: Mapping,
    before: libc::stack_t,
}

/// The thread's signal stack.
fn signal_stack() -> libc::stack_t {
    let mut now = libc::stack_t { ss_sp: std::ptr::null_mut(), ss_flags: libc::SS_DISABLE, ss_size: 0 };
    // SAFETY: only asks, into a local.
    unsafe { libc::sigaltstack(std::ptr::null(), &mut now) };
    now
}

impl Drop for AltStack {
    fn drop(&mut self) {
        // Somebody may have set another since, or none, as Rust's own runtime does at a thread's end after it freed `before`.
        if signal_stack().ss_sp == self.ours.ptr().cast() {
            // SAFETY: takes the stack out of use before its mapping goes, for the one whose owner took none back. The
            // thread is ending, and not in a handler.
            unsafe { libc::sigaltstack(&self.before, std::ptr::null_mut()) };
        }
    }
}

/// Gives this thread a signal stack that is large enough, unless it has one, and [keeps away](keep_away) the signals
/// that wouldn't use it.
///
/// Rust's own is 8 KiB or little more, and the CPU's state on it alone can take most of that (AT_MINSIGSTKSZ). It is looked at
/// once: a smaller one that is set later is its owner's mistake.
///
/// And has it take the two signals: the kernel ends a program whose thread faults with the fault's signal blocked. A thread that
/// blocks them after its first run is mistaken too.
pub(crate) fn ready_thread() {
    if READY.get() {
        return;
    }
    keep_away();
    // SAFETY: a zeroed sigset_t is a valid one, and the calls get pointers to it. `install` put a handler for both.
    unsafe {
        let mut faults: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut faults);
        for signal in [libc::SIGSEGV, libc::SIGFPE] {
            libc::sigaddset(&mut faults, signal);
        }
        libc::pthread_sigmask(libc::SIG_UNBLOCK, &faults, std::ptr::null_mut());
    }
    STACK.with_borrow_mut(|stack| {
        // SAFETY: reads the auxiliary vector.
        let frame = unsafe { libc::getauxval(libc::AT_MINSIGSTKSZ) } as usize;
        let frame = frame.max(libc::MINSIGSTKSZ);
        let before = signal_stack();
        if before.ss_flags & libc::SS_DISABLE == 0 && before.ss_size >= frame + ENOUGH {
            READY.set(true);
            return;
        }
        let memory = Mapping::zeroed((frame + (64 << 10)).next_multiple_of(crate::sys::PAGE)).expect("a stack for signals");
        let new = libc::stack_t { ss_sp: memory.ptr().cast(), ss_flags: 0, ss_size: memory.len() };
        // SAFETY: the mapping stays until `AltStack` is dropped, which first takes it out of use.
        let r = unsafe { libc::sigaltstack(&new, std::ptr::null_mut()) };
        assert!(r == 0, "sigaltstack: {}", io::Error::last_os_error());
        *stack = Some(AltStack { ours: memory, before });
        READY.set(true);
    });
}

/// Blocks, on this thread, the signals whose handler runs on the stack rsp points at. In translated code that is the return
/// stack, which has 64 KiB at most and may be nearly full. Such a signal for the process goes to another thread.
///
/// The signals a thread raises itself, by what it executes, can't be blocked usefully (sigprocmask(2)): their handlers have to
/// ask for the signal stack, as Rust's and this module's do. So does a handler that is installed after this ran.
///
/// `emu-kvm`'s kick is a signal that this blocks: it can't get a vCPU of KVM's out of the guest any more. Whoever runs both on one
/// thread has to let it in around `KVM_RUN`, and only there, as `emu-x86diff`'s `Kvm::enter` does.
fn keep_away() {
    const OWN: [c_int; 7] = [libc::SIGSEGV, libc::SIGFPE, libc::SIGBUS, libc::SIGILL, libc::SIGTRAP, libc::SIGSYS, libc::SIGABRT];
    // SAFETY: a zeroed sigset_t and sigaction are valid ones, and every call gets pointers to locals. The C library refuses to
    // answer for the two signals it uses itself, which leaves those as they are.
    unsafe {
        let mut away: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut away);
        for signal in (1..=libc::SIGRTMAX()).filter(|s| !OWN.contains(s)) {
            let mut now: libc::sigaction = std::mem::zeroed();
            let known = libc::sigaction(signal, std::ptr::null(), &mut now) == 0;
            // Without a handler the kernel does what there is to do, on no stack of the thread's.
            if known && !matches!(now.sa_sigaction, libc::SIG_DFL | libc::SIG_IGN) && now.sa_flags & libc::SA_ONSTACK == 0 {
                libc::sigaddset(&mut away, signal);
            }
        }
        libc::pthread_sigmask(libc::SIG_BLOCK, &away, std::ptr::null_mut());
    }
}

/// Marks this thread as in translated code while `run` runs.
pub(crate) fn guarded(here: &Here, run: impl FnOnce()) {
    HERE.with(|h| {
        // The handler runs on this thread, so the compiler is all that has to keep the order.
        compiler_fence(Ordering::SeqCst);
        h.store(std::ptr::from_ref(here).cast_mut(), Ordering::Relaxed);
        compiler_fence(Ordering::SeqCst);
        run();
        compiler_fence(Ordering::SeqCst);
        h.store(std::ptr::null_mut(), Ordering::Relaxed);
        compiler_fence(Ordering::SeqCst);
    });
}

extern "C" fn on_fault(signal: c_int, info: *mut libc::siginfo_t, context: *mut c_void) {
    // SAFETY: the kernel passes a ucontext_t to a handler with SA_SIGINFO, for this handler to change.
    let regs = unsafe { &mut (*context.cast::<libc::ucontext_t>()).uc_mcontext.gregs };
    // One that a program sent is nobody's fault, wherever it found the thread; its context has the trap number of an older one
    // (sigaction(2): a code of the kernel's is over 0).
    // SAFETY: and a siginfo_t.
    let sent = unsafe { (*info).si_code } <= 0;
    if sent || (!claim(signal, regs) && !crate::vector::claim(signal, regs)) {
        pass_on(signal, info, context);
    }
}

/// Handles a fault of translated code: afterwards the thread goes on in a stub that leaves. False for any other fault.
///
/// Never in translated code itself: this returns by a system call, so the CPU it returns on may have old bytes there
/// (`CodeMemory::entering`).
fn claim(signal: c_int, regs: &mut [i64; 23]) -> bool {
    let here = HERE.with(|h| h.load(Ordering::Relaxed));
    // SAFETY: `guarded` stored a reference that lives until it clears this, on this same thread.
    let Some(here) = (unsafe { here.as_ref() }) else { return false };
    let rip = regs[libc::REG_RIP as usize] as usize;
    if !here.code.contains(&rip) {
        return false;
    }
    let trap = regs[libc::REG_TRAPNO as usize];
    let why = match (signal, trap) {
        (libc::SIGSEGV, trap::PF) => {
            let address = regs[libc::REG_CR2 as usize] as usize;
            if here.low.contains(&address) {
                // A `call` with no room for its return address. It hasn't happened yet: start the stack over and run it
                // again. The calls that are forgotten return through a lookup.
                regs[libc::REG_RSP as usize] = here.top as i64;
                reason::FULL
            } else if (here.kept..here.kept + crate::sys::PAGE).contains(&address) {
                reason::KEPT
            } else {
                return false;
            }
        }
        // The access of a group whose page was taken away, or a misaligned operand: the interpreter knows which, and raises the second's #GP.
        (libc::SIGSEGV, trap::GP) => reason::KEPT,
        (libc::SIGFPE, trap::DE | trap::MF | trap::XM) => reason::FAULT,
        _ => return false,
    };
    let put = |at: usize, value: u64| {
        // SAFETY: the area's own fields, which nobody uses while its thread is here.
        unsafe { here.state.add(at).cast::<u64>().write(value) }
    };
    put(own::SITE, rip as u64);
    put(own::TRAP, trap as u64);
    // SAFETY: as above, 4 bytes.
    unsafe { here.state.add(own::REASON).cast::<u32>().write(why) };
    // Everything else stays as it is in the context: the stub stores it as the guest's.
    regs[libc::REG_RIP as usize] = enter::landing() as i64;
    true
}

/// The guest's exception for the host's vector `trap`.
pub(crate) fn exception(trap: u64, state: &CpuState) -> Exception {
    match trap as i64 {
        trap::DE => Exception::divide(),
        trap::MF => Exception::x87(),
        // SDM volume 3A, 7.15, interrupt 19: without OSXMMEXCPT it is an invalid opcode.
        trap::XM if state.cr4 & cr4::OSXMMEXCPT != 0 => Exception::simd(),
        trap::XM => Exception::undefined(),
        _ => unreachable!("the handler claims no other for the guest"),
    }
}

/// Does what the handler before this one would have.
fn pass_on(signal: c_int, info: *mut libc::siginfo_t, context: *mut c_void) {
    let Some(before) = BEFORE[slot(signal)].get() else { return };
    // SAFETY: `info` is the kernel's.
    let sent = unsafe { (*info).si_code } <= 0;
    match before.sa_sigaction {
        libc::SIG_IGN if sent => {}
        libc::SIG_DFL | libc::SIG_IGN => {
            // The default action, with the fault's own address in the core dump: the instruction faults again after the
            // return. A signal somebody sent has to be sent again.
            // SAFETY: a zeroed sigaction is SIG_DFL's.
            unsafe {
                let default: libc::sigaction = std::mem::zeroed();
                libc::sigaction(signal, &default, std::ptr::null_mut());
                if sent {
                    libc::raise(signal);
                }
            }
        }
        handler => {
            // SAFETY: the handler that `sigaction` returned, called as its flags say, with the signals blocked that it
            // asked for. The mask goes back to the context's when this returns to the kernel.
            unsafe {
                libc::pthread_sigmask(libc::SIG_BLOCK, &before.sa_mask, std::ptr::null_mut());
                if before.sa_flags & libc::SA_SIGINFO != 0 {
                    let f: extern "C" fn(c_int, *mut libc::siginfo_t, *mut c_void) = std::mem::transmute(handler);
                    f(signal, info, context);
                } else {
                    let f: extern "C" fn(c_int) = std::mem::transmute(handler);
                    f(signal);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(stack: &libc::stack_t) {
        // SAFETY: a stack that the test's mapping keeps.
        assert_eq!(unsafe { libc::sigaltstack(stack, std::ptr::null_mut()) }, 0);
    }

    /// See `claim`.
    #[test]
    fn no_fault_of_translated_code_goes_back_into_it() {
        let mut state = vec![0u64; own::SITE.max(own::TRAP).max(own::REASON) / 8 + 1];
        let here = Here { state: state.as_mut_ptr().cast(), low: 0x1000..0x2000, top: 0x9000, kept: 0x20_0000, code: 0x10_0000..0x11_0000 };
        let site = 0x10_0040;
        for (signal, trap, address, why) in [
            (libc::SIGSEGV, trap::PF, 0x1ff8, reason::FULL),
            (libc::SIGSEGV, trap::PF, 0x20_0010, reason::KEPT),
            (libc::SIGSEGV, trap::GP, 0, reason::KEPT),
            (libc::SIGFPE, trap::DE, 0, reason::FAULT),
        ] {
            let mut regs = [0i64; 23];
            regs[libc::REG_RIP as usize] = site;
            regs[libc::REG_RSP as usize] = 0x2000;
            regs[libc::REG_TRAPNO as usize] = trap;
            regs[libc::REG_CR2 as usize] = address;
            guarded(&here, || assert!(claim(signal, &mut regs)));
            assert_eq!(regs[libc::REG_RIP as usize], enter::landing() as i64, "{why}");
            assert_eq!(regs[libc::REG_RSP as usize], if why == reason::FULL { 0x9000 } else { 0x2000 });
            // SAFETY: a word of `state`, as `claim` wrote it.
            assert_eq!(unsafe { here.state.add(own::REASON).cast::<u32>().read() }, why);
            assert_eq!(state[own::SITE / 8], site as u64);
        }
    }

    #[test]
    fn a_threads_own_signal_stack_is_kept_or_comes_back() {
        let old = signal_stack();
        let memory = Mapping::zeroed(1 << 20).expect("memory");
        let large = libc::stack_t { ss_sp: memory.ptr().cast(), ss_flags: 0, ss_size: 1 << 20 };
        set(&large);
        ready_thread();
        assert_eq!(signal_stack().ss_sp, large.ss_sp, "it is large enough");

        READY.set(false);
        // SAFETY: reads the auxiliary vector.
        let least = unsafe { libc::getauxval(libc::AT_MINSIGSTKSZ) } as usize;
        let small = libc::stack_t { ss_size: least.max(libc::MINSIGSTKSZ), ..large };
        set(&small);
        ready_thread();
        assert_ne!(signal_stack().ss_sp, small.ss_sp);
        assert!(signal_stack().ss_size > small.ss_size + ENOUGH);
        // What the thread's end does.
        STACK.take();
        assert_eq!((signal_stack().ss_sp, signal_stack().ss_size), (small.ss_sp, small.ss_size));

        // And one that was set later isn't taken away.
        READY.set(false);
        ready_thread();
        set(&large);
        STACK.take();
        assert_eq!((signal_stack().ss_sp, signal_stack().ss_size), (large.ss_sp, large.ss_size));
        set(&old);
    }
}
