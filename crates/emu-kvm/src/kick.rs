//! Forcing vCPU threads out of `KVM_RUN`: [`KickTable`] over real threads. The exit flag is the
//! vCPU's `kvm_run.immediate_exit`, and the signal makes the ioctl return `EINTR`
//! ([`crate::Exit::Interrupted`]).
//!
//! A thread hands its vCPU over while it runs ([`Kicks::register`]), so a kick never touches the
//! mapping of a vCPU that is gone or a thread that has exited (whose `pthread_t` may have been
//! reused).
use std::ops::Deref;
use std::ptr::NonNull;
use std::sync::Once;
use std::sync::atomic::AtomicU8;

use crate::kick_table::{KickTable, Target, answered};
use crate::{Exit, Result, Vcpu};

/// The signal that interrupts `KVM_RUN` (SIGRTMIN, as Firecracker uses; glibc reserves the
/// ones below it).
fn kick_signal() -> libc::c_int {
    vmm_sys_util::signal::SIGRTMIN()
}

extern "C" fn on_kick(_: libc::c_int, _: *mut libc::siginfo_t, _: *mut libc::c_void) {}

/// Installs the kick signal's (empty) handler once per process, without `SA_RESTART`, so the
/// signal interrupts `KVM_RUN` instead of killing the process.
fn install_handler() -> std::io::Result<()> {
    static HANDLER: Once = Once::new();
    let mut result = Ok(());
    HANDLER.call_once(|| {
        result =
            vmm_sys_util::signal::register_signal_handler(kick_signal(), on_kick).map_err(|e| std::io::Error::from_raw_os_error(e.errno()));
    });
    result
}

/// A thread, and the exit flag of the vCPU it runs.
struct Thread {
    id: libc::pthread_t,
    exit_flag: NonNull<AtomicU8>,
}

// SAFETY: a `pthread_t` may be signaled from any thread, and the flag is an atomic that outlives
// this value (`Thread::current`'s contract).
unsafe impl Send for Thread {}

impl Thread {
    /// The calling thread.
    ///
    /// # Safety
    ///
    /// The thread and the flag must outlive the value.
    unsafe fn current(exit_flag: NonNull<AtomicU8>) -> Thread {
        // SAFETY: pthread_self has no preconditions and returns the calling thread's handle.
        Thread { id: unsafe { libc::pthread_self() }, exit_flag }
    }
}

impl Target for Thread {
    fn exit_flag(&self) -> &AtomicU8 {
        // SAFETY: the flag outlives `self` (`Thread::current`'s contract), and everyone accesses it
        // atomically: this crate through this type, the kernel with a single one-byte read.
        unsafe { self.exit_flag.as_ref() }
    }

    fn signal(&self) {
        // SAFETY: the thread outlives `self` (`Thread::current`'s contract), so the handle refers to
        // a live thread; the signal has a handler installed (`Kicks::new`).
        unsafe { libc::pthread_kill(self.id, kick_signal()) };
    }
}

/// Every vCPU thread that runs, by index.
pub struct Kicks(KickTable<Thread>);

/// A vCPU the calling thread runs, which kicks reach until this drops.
pub struct Running<'a> {
    kicks: &'a Kicks,
    idx: usize,
    /// In `vcpu`'s mapping. Also keeps this value on its thread: a raw pointer isn't `Send`.
    exit_flag: NonNull<AtomicU8>,
    vcpu: Vcpu,
}

impl Kicks {
    /// For `cpus` vCPU threads.
    pub fn new(cpus: usize) -> std::io::Result<Kicks> {
        install_handler()?;
        Ok(Kicks(KickTable::new(cpus)))
    }

    /// The calling thread runs `vcpu` as number `idx` until the returned value drops (drop it
    /// before the thread ends). Check why it should stop after this and after every
    /// [`Exit::Interrupted`]: a kick from before isn't repeated.
    pub fn register(&self, idx: usize, mut vcpu: Vcpu) -> Running<'_> {
        let exit_flag = vcpu.exit_flag();
        // SAFETY: `Running` unregisters before it drops the vCPU, whose mapping holds the flag, and
        // it can't leave this thread.
        self.0.register(idx, unsafe { Thread::current(exit_flag) });
        Running { kicks: self, idx, exit_flag, vcpu }
    }

    /// Makes every registered vCPU's current or next [`Running::run`] return; returns how many
    /// there were. One kick is enough, and it waits for nobody: callable from any thread, a vCPU's
    /// own included.
    pub fn kick_running(&self) -> usize {
        self.0.kick_running()
    }
}

impl Running<'_> {
    /// [`Vcpu::run`], after which a kick that made it return has been answered.
    pub fn run(&mut self) -> Result<Exit<'_>> {
        let exit = self.vcpu.run()?;
        if matches!(exit, Exit::Interrupted) {
            // SAFETY: the flag is in the mapping of `self.vcpu`, and only accessed atomically.
            answered(unsafe { self.exit_flag.as_ref() });
        }
        Ok(exit)
    }

    /// [`Vcpu::set_registers`].
    #[cfg(target_arch = "x86_64")]
    pub fn set_registers(&mut self, r: &crate::Registers) -> Result<()> {
        self.vcpu.set_registers(r)
    }

    /// [`Vcpu::complete`].
    #[cfg(target_arch = "x86_64")]
    pub fn complete(&mut self) -> Result<()> {
        self.vcpu.complete()
    }
}

impl Deref for Running<'_> {
    type Target = Vcpu;

    fn deref(&self) -> &Vcpu {
        &self.vcpu
    }
}

impl Drop for Running<'_> {
    fn drop(&mut self) {
        self.kicks.0.unregister(self.idx);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;
    use std::sync::{Arc, Barrier};
    use std::time::{Duration, Instant};

    use super::*;

    /// A thread blocked in a syscall that doesn't restart (like `KVM_RUN`) is interrupted by a
    /// kick, with its flag set.
    #[test]
    fn a_kick_interrupts_a_blocked_thread() {
        install_handler().expect("handler");
        let table = Arc::new(KickTable::new(2));
        let ready = Arc::new(Barrier::new(2));
        let t = std::thread::spawn({
            let (table, ready) = (table.clone(), ready.clone());
            move || {
                let flag = AtomicU8::new(0);
                // SAFETY: unregistered below, before the flag drops and the thread ends.
                table.register(1, unsafe { Thread::current(NonNull::from(&flag)) });
                ready.wait();
                // pause(2) returns only when a signal is handled: EINTR, like KVM_RUN.
                // SAFETY: pause has no preconditions.
                let rc = unsafe { libc::pause() };
                let interrupted = rc == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR);
                table.unregister(1);
                (interrupted, flag.load(Ordering::SeqCst))
            }
        });
        ready.wait();
        let start = Instant::now();
        // pause has no flag to read, so the first signal can land before it: kick until it returns.
        while !t.is_finished() && start.elapsed() < Duration::from_secs(5) {
            table.kick_running();
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(t.join().expect("thread"), (true, 1), "pause returned EINTR, and the flag was set");
        assert_eq!(table.kick_running(), 0, "the thread unregistered as it ended");
    }
}
