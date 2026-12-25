//! Faults that aren't the guest's reach the handler that was there before. In a program of its own, since the handler has to be
//! installed before the first area.
#![cfg(all(target_os = "linux", target_arch = "x86_64"))]

mod rig;

use std::arch::asm;
use std::ffi::{c_int, c_void};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use emu_x86gen::{FlagsAt, area};
use rig::*;
use simee_emu_x86run::Left;

static SEEN: AtomicU64 = AtomicU64::new(0);
static ADDRESS: AtomicUsize = AtomicUsize::new(0);
static BLOCKED: AtomicU64 = AtomicU64::new(0);

/// Notes the fault and goes on behind the instruction, which is 3 bytes long.
extern "C" fn before(signal: c_int, info: *mut libc::siginfo_t, context: *mut c_void) {
    SEEN.fetch_add(1 << (8 * u32::from(signal == libc::SIGFPE)), Ordering::SeqCst);
    // SAFETY: what the kernel passes to a handler with SA_SIGINFO.
    unsafe {
        ADDRESS.store((*info).si_addr() as usize, Ordering::SeqCst);
        (*context.cast::<libc::ucontext_t>()).uc_mcontext.gregs[libc::REG_RIP as usize] += 3;
        let mut mask: libc::sigset_t = std::mem::zeroed();
        libc::pthread_sigmask(libc::SIG_BLOCK, std::ptr::null(), &mut mask);
        BLOCKED.store(libc::sigismember(&mask, libc::SIGUSR2) as u64, Ordering::SeqCst);
    }
}

fn install() {
    // SAFETY: a handler of the form SA_SIGINFO says, with SIGUSR2 blocked while it runs.
    unsafe {
        let mut act: libc::sigaction = std::mem::zeroed();
        act.sa_sigaction = before as extern "C" fn(c_int, *mut libc::siginfo_t, *mut c_void) as usize;
        act.sa_flags = libc::SA_SIGINFO | libc::SA_ONSTACK;
        libc::sigaddset(&mut act.sa_mask, libc::SIGUSR2);
        for signal in [libc::SIGSEGV, libc::SIGFPE] {
            assert_eq!(libc::sigaction(signal, &act, std::ptr::null_mut()), 0);
        }
    }
}

fn load_from(address: usize) {
    // SAFETY: a load that faults, and that `before` skips. It is 3 bytes long.
    unsafe { asm!("mov rax, [rcx]", in("rcx") address, out("rax") _) };
}

#[test]
fn a_fault_that_is_not_the_guests_reaches_the_earlier_handler() {
    install();
    let mut rig = Rig::new();

    // Rust code, before anything was translated and after.
    load_from(0x10);
    assert_eq!((SEEN.swap(0, Ordering::SeqCst), ADDRESS.load(Ordering::SeqCst)), (1, 0x10));
    assert_eq!(BLOCKED.load(Ordering::SeqCst), 1, "with the signals blocked that it asked for");
    let ok = rig.simple(USER, code!("call qword ptr gs:[{S}]"; S = area::stub::INTERPRET));
    assert_eq!(rig.run(ok), Left::Interpret);
    load_from(0x20);
    assert_eq!((SEEN.swap(0, Ordering::SeqCst), ADDRESS.load(Ordering::SeqCst)), (1, 0x20));
    // SAFETY: a division by zero that `before` skips: `div rcx` is 3 bytes long.
    unsafe { asm!("div rcx", in("rcx") 0u64, inout("rax") 1u64 => _, inout("rdx") 0u64 => _) };
    assert_eq!(SEEN.swap(0, Ordering::SeqCst), 256);
    // An address that isn't canonical is #GP, with no address: as from a misaligned operand, but not in translated code.
    load_from(1 << 63);
    assert_eq!(SEEN.swap(0, Ordering::SeqCst), 1);

    // Translated code that reaches where no check sent it: a mistake, and not the guest's.
    let wild = rig.simple(USER, code!("mov r10d, 0x30", "mov r11, [r10]", "call qword ptr gs:[{S}]"; S = area::stub::INTERPRET));
    assert_eq!(rig.run(wild), Left::Interpret);
    assert_eq!((SEEN.swap(0, Ordering::SeqCst), ADDRESS.load(Ordering::SeqCst)), (1, 0x30));

    // And the guest's own don't get there.
    let div = rig.block(key(PC, USER), code!("xor ecx, ecx", "div rcx"), vec![point(0, 0, FlagsAt::Host)]);
    assert!(matches!(rig.run(div), Left::Exception(_)));
    assert_eq!(SEEN.load(Ordering::SeqCst), 0);

    // Another thread, which has no area.
    std::thread::spawn(|| load_from(0x40)).join().expect("the thread goes on");
    assert_eq!((SEEN.load(Ordering::SeqCst), ADDRESS.load(Ordering::SeqCst)), (1, 0x40));
}
