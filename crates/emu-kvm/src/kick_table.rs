//! Which vCPU threads run, and how one is made to leave `KVM_RUN` without a kick ever being lost.
//!
//! A signal alone is lost if it lands after the thread last checked why it should leave but before
//! it entered `KVM_RUN`. So a kick first sets the vCPU's exit flag (`kvm_run.immediate_exit`), which
//! `KVM_RUN` reads as it enters, and then signals: a thread still outside comes straight back, and
//! one inside is interrupted. The vCPU's thread clears the flag ([`answered`]) before it looks at
//! why it was kicked, so whoever has a reason sets it before kicking.
//!
//! Pure, on every host; `Kicks` is this over real threads, and `tear/src/vcpu_stop.rs` models it.
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

/// A running vCPU's thread, as a kick reaches it.
pub trait Target {
    /// What the kernel reads as the thread enters `KVM_RUN`: nonzero returns at once.
    fn exit_flag(&self) -> &AtomicU8;
    /// Interrupts the thread if it is inside `KVM_RUN`.
    fn signal(&self);
}

/// The running vCPU threads, by index.
pub struct KickTable<T> {
    running: Mutex<Vec<Option<T>>>,
}

impl<T: Target> KickTable<T> {
    /// For `cpus` vCPU threads, none running yet.
    pub fn new(cpus: usize) -> KickTable<T> {
        KickTable { running: Mutex::new((0..cpus).map(|_| None).collect()) }
    }

    fn lock(&self) -> MutexGuard<'_, Vec<Option<T>>> {
        self.running.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Kicks reach vCPU `idx` through `target` from now on. One sent earlier didn't, so its thread
    /// looks at why it should leave after this and before it enters the guest.
    pub fn register(&self, idx: usize, target: T) {
        self.lock()[idx] = Some(target);
    }

    /// No kick is using vCPU `idx`'s target once this returns, and none will.
    pub fn unregister(&self, idx: usize) {
        self.lock()[idx] = None;
    }

    /// Makes every running vCPU leave the guest, or not enter it, once; returns how many there were.
    /// Waits for none of them, so a vCPU's own thread may call it.
    pub fn kick_running(&self) -> usize {
        let running = self.lock();
        for target in running.iter().flatten() {
            // The flag before the signal: one that went in just before the flag was set is inside
            // for the signal to interrupt.
            target.exit_flag().store(1, Ordering::SeqCst);
            target.signal();
        }
        running.iter().flatten().count()
    }
}

/// The vCPU's own thread is out of `KVM_RUN` and about to look at why.
pub fn answered(exit_flag: &AtomicU8) {
    // A swap, so that it sees everything written before the kick it takes back.
    exit_flag.swap(0, Ordering::SeqCst);
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    /// Counts the signals that came with the flag already set.
    #[derive(Clone, Default)]
    struct Fake(Arc<(AtomicU8, AtomicU8)>);

    impl Target for Fake {
        fn exit_flag(&self) -> &AtomicU8 {
            &self.0.0
        }

        fn signal(&self) {
            self.0.1.fetch_add(self.0.0.load(Ordering::SeqCst), Ordering::SeqCst);
        }
    }

    #[test]
    fn a_kick_sets_the_flag_then_signals_and_reaches_only_who_runs() {
        let table = KickTable::new(2);
        let (a, b) = (Fake::default(), Fake::default());
        let seen = |f: &Fake| (f.0.0.load(Ordering::SeqCst), f.0.1.load(Ordering::SeqCst));
        assert_eq!(table.kick_running(), 0, "nobody runs yet");
        table.register(0, a.clone());
        table.register(1, b.clone());
        assert_eq!(table.kick_running(), 2);
        assert_eq!((seen(&a), seen(&b)), ((1, 1), (1, 1)));
        answered(a.exit_flag());
        assert_eq!(seen(&a), (0, 1));
        table.unregister(1);
        assert_eq!(table.kick_running(), 1);
        assert_eq!((seen(&a), seen(&b)), ((1, 2), (1, 1)));
    }
}
