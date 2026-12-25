//! A vCPU's request word, and going to sleep on it without missing a request.
//!
//! The sleeper says that it sleeps ([`Doorbell::lie_down`]), looks at the word ([`Doorbell::look`]), and sleeps in the kernel
//! only if the word is still what it saw. Whoever sends sets its bits ([`Doorbell::set`]) and then asks whether the vCPU sleeps
//! ([`Doorbell::is_asleep`]); then it wakes it. All four are sequentially consistent. So either the sender finds the
//! vCPU asleep, or the word had the bits before the vCPU said so, and the look or the kernel's comparison finds them.
//!
//! The kernel compares after it has queued the thread, so a wake that comes between the two isn't lost either.

use std::sync::atomic::Ordering::SeqCst;
use std::sync::atomic::{AtomicBool, AtomicU32};

/// The two words behind it, wherever they are. `tear/src/x86smp.rs` takes the steps in every order.
#[derive(Clone, Copy, Debug)]
pub struct Doorbell<'a> {
    pub word: &'a AtomicU32,
    pub asleep: &'a AtomicBool,
    /// Bits that don't end a sleep.
    pub silent: u32,
}

impl Doorbell<'_> {
    /// Sets `bits`. What the caller stored before is seen by whoever takes them.
    pub fn set(&self, bits: u32) {
        self.word.fetch_or(bits, SeqCst);
    }

    /// After [`Doorbell::set`]: whether the vCPU has to be woken.
    pub fn is_asleep(&self) -> bool {
        self.asleep.load(SeqCst)
    }

    pub fn lie_down(&self) {
        self.asleep.store(true, SeqCst);
    }

    /// What the word has to be still when the vCPU goes to sleep. `None` if there is a request.
    pub fn look(&self) -> Option<u32> {
        let seen = self.word.load(SeqCst);
        (seen & !self.silent == 0).then_some(seen)
    }

    pub fn get_up(&self) {
        self.asleep.store(false, SeqCst);
    }

    /// Takes the bits, but for the silent ones.
    pub fn take(&self) -> u32 {
        self.word.fetch_and(self.silent, SeqCst) & !self.silent
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn silent_bits_stay_and_wake_nobody() {
        let (word, asleep) = (AtomicU32::new(0), AtomicBool::new(false));
        let bell = Doorbell { word: &word, asleep: &asleep, silent: 0x8000_0000 };
        bell.set(0x8000_0000);
        bell.lie_down();
        assert_eq!(bell.look(), Some(0x8000_0000));
        bell.set(5);
        assert!(bell.is_asleep());
        assert_eq!(bell.look(), None);
        bell.get_up();
        assert!(!bell.is_asleep());
        assert_eq!((bell.take(), bell.take(), word.load(SeqCst)), (5, 0, 0x8000_0000));
    }
}
