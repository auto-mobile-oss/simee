//! A TLB shootdown between vCPUs that each run on a host thread of their own (#6227): what one
//! vCPU's broadcast `TLBI` and `IC` ask of the others, and the wait its `DSB` makes until none can
//! run guest code with what was dropped.
//!
//! Each vCPU has a mailbox. The one that asks [`post`](Shootdown::post)s to every other and waits
//! until each is [`complete`](Shootdown::complete): the target either served it, between two of its
//! instructions, or is away, running no guest code, and serves it before it runs any again. A vCPU
//! that waits has to [`serve`](Shootdown::serve) its own mailbox meanwhile, or two that ask each
//! other never end.
//!
//! What is in a mailbox is the caller's, and it keeps it bounded: a target that is away for long is
//! posted to any number of times.
use std::mem;

#[cfg(loom)]
use loom::sync::atomic::{AtomicBool, AtomicU64, Ordering, fence};
#[cfg(loom)]
use loom::sync::{Mutex, MutexGuard};
#[cfg(not(loom))]
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering, fence};
#[cfg(not(loom))]
use std::sync::{Mutex, MutexGuard};

struct Mailbox<T> {
    inbox: Mutex<T>,
    /// How many times something was put in `inbox`, counted under its lock.
    posted: AtomicU64,
    /// How many of those its vCPU has applied.
    done: AtomicU64,
    /// Its vCPU runs no guest code.
    away: AtomicBool,
}

impl<T> Mailbox<T> {
    fn inbox(&self) -> MutexGuard<'_, T> {
        self.inbox.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// The mailboxes of a machine's vCPUs. Every vCPU starts away.
pub struct Shootdown<T> {
    mailboxes: Vec<Mailbox<T>>,
}

impl<T: Default> Shootdown<T> {
    pub fn new(vcpus: usize) -> Shootdown<T> {
        let mailbox = |_| Mailbox {
            inbox: Mutex::new(T::default()),
            posted: AtomicU64::new(0),
            done: AtomicU64::new(0),
            away: AtomicBool::new(true),
        };
        Shootdown { mailboxes: (0..vcpus).map(mailbox).collect() }
    }

    /// Asks vCPU `to` for what `add` puts in its mailbox, and says what to wait for. Whatever was
    /// written to guest memory before this is what `to` reads once it has served it.
    pub fn post(&self, to: usize, add: impl FnOnce(&mut T)) -> u64 {
        let mailbox = &self.mailboxes[to];
        let asked = {
            let mut inbox = mailbox.inbox();
            add(&mut inbox);
            mailbox.posted.fetch_add(1, Ordering::Release) + 1
        };
        // With `enter`'s: either this side sees that `to` is back, or `to` sees what was posted.
        fence(Ordering::SeqCst);
        asked
    }

    /// Whether vCPU `to` can run no guest code any more without having done what [`Shootdown::post`]
    /// returned `asked` for.
    pub fn complete(&self, to: usize, asked: u64) -> bool {
        let mailbox = &self.mailboxes[to];
        mailbox.done.load(Ordering::Acquire) >= asked || mailbox.away.load(Ordering::Acquire)
    }

    /// vCPU `me`, between two instructions of the guest's, does what it was asked: `apply` gets
    /// the mailbox's contents, which it leaves empty. Says whether there was anything.
    pub fn serve(&self, me: usize, apply: impl FnOnce(T)) -> bool {
        let mailbox = &self.mailboxes[me];
        let posted = mailbox.posted.load(Ordering::Acquire);
        if posted == mailbox.done.load(Ordering::Relaxed) {
            return false;
        }
        // At least what `posted` counts is in it.
        apply(mem::take(&mut *mailbox.inbox()));
        mailbox.done.store(posted, Ordering::Release);
        true
    }

    /// vCPU `me` stops running guest code: it waits for an interrupt, or is turned off.
    pub fn leave(&self, me: usize) {
        self.mailboxes[me].away.store(true, Ordering::Release);
    }

    /// vCPU `me` is about to run guest code again. It has to [`Shootdown::serve`] before it does.
    pub fn enter(&self, me: usize) {
        self.mailboxes[me].away.store(false, Ordering::Relaxed);
        fence(Ordering::SeqCst);
    }
}

#[cfg(all(test, not(loom)))]
mod tests {
    use super::*;

    #[test]
    fn a_vcpu_that_runs_is_waited_for_until_it_serves() {
        let shootdown = Shootdown::<Vec<u32>>::new(2);
        let asked = shootdown.post(1, |inbox| inbox.push(7));
        assert!(shootdown.complete(1, asked), "it is away");
        shootdown.enter(1);
        assert!(!shootdown.complete(1, asked));
        let again = shootdown.post(1, |inbox| inbox.push(8));
        let mut got = Vec::new();
        assert!(shootdown.serve(1, |inbox| got = inbox));
        assert_eq!(got, [7, 8]);
        assert!(shootdown.complete(1, asked) && shootdown.complete(1, again));
        assert!(!shootdown.serve(1, |_| panic!("nothing was asked")));
        let third = shootdown.post(1, |inbox| inbox.push(9));
        assert!(!shootdown.complete(1, third));
        shootdown.leave(1);
        assert!(shootdown.complete(1, third));
    }
}
