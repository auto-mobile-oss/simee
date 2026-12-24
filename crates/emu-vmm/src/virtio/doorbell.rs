//! What a device's worker thread sleeps on. Rings coalesce: several before the worker runs wake it
//! once.
//!
//! On Linux it is an eventfd, which KVM can ring itself (`Doorbell::kernel_fd`, on Linux): a guest's store
//! to a queue's doorbell then wakes the worker without any other thread of emu's in between.
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

/// Wakeup for a device worker thread, one thread waiting on it at a time.
#[derive(Default)]
pub struct Doorbell {
    #[cfg(target_os = "linux")]
    event: event::Event,
    flag: Flag,
}

/// `$call` on the eventfd where there is one, else on the flag.
macro_rules! on {
    ($self:ident, $call:ident $args:tt) => {{
        #[cfg(target_os = "linux")]
        if let Some(e) = $self.event.open() {
            return e.$call $args;
        }
        $self.flag.$call $args
    }};
}

impl Doorbell {
    pub fn ring(&self) {
        on!(self, ring())
    }

    /// Ends the worker's wait, for this one and every later one until [`Doorbell::restart`].
    pub fn stop(&self) {
        on!(self, stop())
    }

    /// Ready for the next worker, once the one [`Doorbell::stop`] ended is gone. A ring it never
    /// took may still wake the next.
    pub fn restart(&self) {
        on!(self, restart())
    }

    /// Blocks until rung (true) or stopped (false).
    pub fn wait(&self) -> bool {
        on!(self, wait())
    }

    /// Blocks until rung (`Some(true)`), `timeout` passes (`Some(false)`) or stopped (`None`).
    pub fn wait_timeout(&self, timeout: Duration) -> Option<bool> {
        on!(self, wait_timeout(timeout))
    }

    /// The eventfd for the kernel to ring, if the host gave one.
    #[cfg(target_os = "linux")]
    pub fn kernel_fd(&self) -> Option<std::os::fd::BorrowedFd<'_>> {
        self.event.open().map(event::Open::fd)
    }

    /// How often the kernel rang it, of the rings the worker has taken.
    #[cfg(target_os = "linux")]
    pub fn kernel_rings(&self) -> u64 {
        self.event.open().map_or(0, event::Open::kernel_rings)
    }
}

/// A flag under a lock, where there is no eventfd.
#[derive(Default)]
struct Flag {
    state: Mutex<(bool, bool)>, // (pending, stop)
    cv: Condvar,
}

impl Flag {
    fn ring(&self) {
        let mut s = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if !s.0 {
            s.0 = true;
            self.cv.notify_one();
        }
    }

    fn stop(&self) {
        let mut s = self.state.lock().unwrap_or_else(|p| p.into_inner());
        s.1 = true;
        self.cv.notify_one();
    }

    fn restart(&self) {
        self.state.lock().unwrap_or_else(|p| p.into_inner()).1 = false;
    }

    /// Blocks until rung (true) or stopped (false).
    fn wait(&self) -> bool {
        let mut s = self.state.lock().unwrap_or_else(|p| p.into_inner());
        loop {
            if s.1 {
                return false;
            }
            if s.0 {
                s.0 = false;
                return true;
            }
            s = self.cv.wait(s).unwrap_or_else(|p| p.into_inner());
        }
    }

    /// Blocks until rung (`Some(true)`), `timeout` passes (`Some(false)`) or stopped (`None`).
    fn wait_timeout(&self, timeout: Duration) -> Option<bool> {
        let deadline = Instant::now() + timeout;
        let mut s = self.state.lock().unwrap_or_else(|p| p.into_inner());
        loop {
            if s.1 {
                return None;
            }
            if s.0 {
                s.0 = false;
                return Some(true);
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Some(false);
            }
            s = self.cv.wait_timeout(s, left).unwrap_or_else(|p| p.into_inner()).0;
        }
    }
}

#[cfg(target_os = "linux")]
mod event {
    use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::time::{Duration, Instant};

    use rustix::event::{EventfdFlags, PollFd, PollFlags, Timespec, eventfd, poll};
    use rustix::io::Errno;

    /// An eventfd, or nothing when the process has no descriptor left for one.
    pub(super) struct Event(Option<Open>);

    impl Default for Event {
        fn default() -> Event {
            Event(eventfd(0, EventfdFlags::CLOEXEC).ok().map(|fd| Open {
                fd,
                pending: AtomicBool::new(false),
                stopping: AtomicBool::new(false),
                taken: AtomicU64::new(0),
                own: AtomicU64::new(0),
            }))
        }
    }

    impl Event {
        pub(super) fn open(&self) -> Option<&Open> {
            self.0.as_ref()
        }
    }

    pub(super) struct Open {
        /// Blocking: the worker sleeps in its read.
        fd: OwnedFd,
        /// A ring of ours the worker hasn't taken, so another needs no write. The worker clears it
        /// before it looks at its queues: a ring that finds it set is seen by that look.
        pending: AtomicBool,
        stopping: AtomicBool,
        /// Every ring the worker took, and how many of ours were written.
        taken: AtomicU64,
        own: AtomicU64,
    }

    impl Open {
        pub(super) fn fd(&self) -> BorrowedFd<'_> {
            self.fd.as_fd()
        }

        pub(super) fn kernel_rings(&self) -> u64 {
            self.taken.load(Ordering::Relaxed).saturating_sub(self.own.load(Ordering::Relaxed))
        }

        fn write(&self) {
            self.own.fetch_add(1, Ordering::Relaxed);
            // Blocks only at 2^64 - 2 rings not taken; EINTR can't come before it has written.
            let _ = rustix::io::write(&self.fd, &1u64.to_ne_bytes());
        }

        pub(super) fn ring(&self) {
            if !self.pending.swap(true, Ordering::AcqRel) {
                self.write();
            }
        }

        pub(super) fn stop(&self) {
            self.stopping.store(true, Ordering::Release);
            self.write();
        }

        pub(super) fn restart(&self) {
            self.stopping.store(false, Ordering::Release);
        }

        pub(super) fn wait(&self) -> bool {
            loop {
                if self.stopping.load(Ordering::Acquire) {
                    return false;
                }
                let mut n = [0u8; 8];
                match rustix::io::read(&self.fd, &mut n) {
                    Ok(_) => {
                        self.taken.fetch_add(u64::from_ne_bytes(n), Ordering::Relaxed);
                        self.pending.swap(false, Ordering::AcqRel);
                        return !self.stopping.load(Ordering::Acquire);
                    }
                    Err(Errno::INTR) => {}
                    Err(e) => {
                        eprintln!("emu: a device's doorbell broke, its worker stops: {e}");
                        return false;
                    }
                }
            }
        }

        pub(super) fn wait_timeout(&self, timeout: Duration) -> Option<bool> {
            let deadline = Instant::now() + timeout;
            loop {
                if self.stopping.load(Ordering::Acquire) {
                    return None;
                }
                let left = deadline.saturating_duration_since(Instant::now());
                let t = Timespec { tv_sec: left.as_secs() as _, tv_nsec: left.subsec_nanos() as _ };
                let mut fds = [PollFd::new(&self.fd, PollFlags::IN)];
                match poll(&mut fds, Some(&t)) {
                    // Only this thread reads it, so the read finds what the poll saw.
                    Ok(n) if n > 0 => return self.wait().then_some(true),
                    Ok(_) if left.is_zero() => return Some(false),
                    Ok(_) | Err(Errno::INTR) => {}
                    Err(e) => {
                        eprintln!("emu: a device's doorbell broke, its worker stops: {e}");
                        return None;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    #[test]
    fn a_stopped_bell_stays_stopped_until_restarted() {
        let d = Doorbell::default();
        d.ring();
        d.stop();
        assert!(!d.wait(), "stop wins over a ring");
        assert_eq!(d.wait_timeout(Duration::from_secs(10)), None);
        d.restart();
        d.ring();
        assert!(d.wait(), "the next worker is woken");
    }

    /// Four threads each publish and ring; the worker must have seen everything published once
    /// nobody rings any more. A lost wakeup hangs it.
    #[test]
    fn no_ring_is_lost_between_threads() {
        const EACH: u64 = 20_000;
        let (bell, work) = (Arc::new(Doorbell::default()), Arc::new(AtomicU64::new(0)));
        let ringers: Vec<_> = (0..4)
            .map(|_| {
                let (bell, work) = (bell.clone(), work.clone());
                std::thread::spawn(move || {
                    for _ in 0..EACH {
                        work.fetch_add(1, Ordering::Relaxed);
                        bell.ring();
                    }
                })
            })
            .collect();
        while work.load(Ordering::Relaxed) < 4 * EACH {
            assert_eq!(bell.wait_timeout(Duration::from_secs(10)), Some(true), "lost at {}", work.load(Ordering::Relaxed));
        }
        for r in ringers {
            r.join().expect("ringer");
        }
    }

    /// What KVM does with it: a write to the eventfd, ours or not.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_kernel_rings_it_too_and_is_counted() {
        let d = Doorbell::default();
        let fd = d.kernel_fd().expect("an eventfd");
        d.ring();
        d.ring();
        assert!(d.wait());
        assert_eq!(d.kernel_rings(), 0);
        for _ in 0..3 {
            rustix::io::write(fd, &1u64.to_ne_bytes()).expect("a ring from outside");
        }
        assert!(d.wait());
        assert_eq!(d.kernel_rings(), 3);
        assert_eq!(d.wait_timeout(Duration::from_millis(5)), Some(false), "taken as one");
    }
}
