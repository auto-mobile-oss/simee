//! Audio injected into the guest's capture stream (gRPC `injectAudio`): while an injection runs,
//! what the guest records is the injected audio instead of the host's input or silence.
//!
//! One injection at a time, as stock: [`Inject::claim`] refuses a second. The claim's owner
//! pushes frames at the client's rate into a [`Ring`]; the card's worker reads it at the guest's
//! rate when it completes a capture buffer. [`Claim::push`] paces the producer to real time with a
//! bounded lead, so a client that writes as fast as it can is held back (HTTP/2 flow control does
//! the rest) and a guest that isn't recording doesn't make it wait forever.
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::{Frame, Ring};

/// The most audio queued ahead of the guest: what stock buffers (about 300 ms).
pub const LEAD: Duration = Duration::from_millis(300);
/// The ring holds this much, so a burst over the lead isn't dropped.
const RING_SECONDS: usize = 2;

#[derive(Default)]
pub struct Inject {
    busy: AtomicBool,
    /// The running injection's ring and its generation (a new claim, a new reader).
    feed: Mutex<Option<(u64, Arc<Ring>)>>,
    generation: AtomicU64,
}

impl Inject {
    /// Starts an injection; None when one is running.
    pub fn claim(self: &Arc<Self>) -> Option<Claim> {
        if self.busy.swap(true, Ordering::AcqRel) {
            return None;
        }
        let generation = self.generation.fetch_add(1, Ordering::Relaxed) + 1;
        let ring = Arc::new(Ring::new(48_000 * RING_SECONDS, 0));
        *self.feed.lock().unwrap_or_else(|e| e.into_inner()) = Some((generation, ring.clone()));
        Some(Claim { inject: self.clone(), generation, ring, start: None, pushed: 0 })
    }

    /// The worker: the running injection's ring, if any. Never blocks (a busy lock reads as none
    /// for this buffer).
    pub fn current(&self) -> Option<(u64, Arc<Ring>)> {
        self.feed.try_lock().ok()?.clone()
    }

    pub fn is_busy(&self) -> bool {
        self.busy.load(Ordering::Acquire)
    }
}

/// A running injection; dropping it ends it (what is queued is discarded).
pub struct Claim {
    inject: Arc<Inject>,
    generation: u64,
    ring: Arc<Ring>,
    /// When the first frame went in, and frames pushed since (at the ring's current rate).
    start: Option<Instant>,
    pushed: u64,
}

impl Claim {
    /// Queues `frames` at `rate` Hz, first waiting until they are no more than [`LEAD`] ahead
    /// of real time since the first push. Returns the frames the ring took (the rest were
    /// dropped: the guest stopped reading and the ring is full).
    pub fn push(&mut self, rate: u32, frames: &[Frame]) -> usize {
        self.push_at(rate, frames, Instant::now(), std::thread::sleep)
    }

    /// [`push`](Self::push), its wait cut short when `cancel` is set (checked every
    /// [`CANCEL_SLICE`]): a call that ends mid-wait doesn't hold the claim through it. Returns
    /// None when canceled (nothing queued).
    pub fn push_cancellable(&mut self, rate: u32, frames: &[Frame], cancel: &AtomicBool) -> Option<usize> {
        let mut canceled = false;
        let n = self.push_at_or(rate, frames, Instant::now(), |wait| {
            canceled = !sleep_unless(wait, cancel);
            !canceled
        });
        (!canceled).then_some(n)
    }

    fn push_at(&mut self, rate: u32, frames: &[Frame], now: Instant, sleep: impl FnOnce(Duration)) -> usize {
        self.push_at_or(rate, frames, now, |d| {
            sleep(d);
            true
        })
    }

    /// `sleep` returns false to give up: nothing is queued then.
    fn push_at_or(&mut self, rate: u32, frames: &[Frame], now: Instant, sleep: impl FnOnce(Duration) -> bool) -> usize {
        if rate == 0 || frames.is_empty() {
            return 0;
        }
        if self.ring.rate() != rate {
            // A new rate restarts the clock: the queued frames' timing is the old rate's.
            self.ring.set_rate(rate);
            self.start = None;
            self.pushed = 0;
        }
        let start = *self.start.get_or_insert(now);
        let ahead = u128::from(self.pushed) * 1_000_000_000 / u128::from(rate);
        let due = start + Duration::from_nanos(u64::try_from(ahead).unwrap_or(u64::MAX));
        if let Some(wait) = due.checked_duration_since(now + LEAD)
            && !sleep(wait)
        {
            return 0;
        }
        self.pushed += frames.len() as u64;
        self.ring.push_all(frames)
    }

    /// Queues `frames` at `rate` Hz now, unpaced, for a producer that watches [`queued`](Self::queued)
    /// itself; returns the frames the ring took.
    pub fn queue(&mut self, rate: u32, frames: &[Frame]) -> usize {
        self.ring.set_rate(rate);
        self.ring.push_all(frames)
    }

    /// The frames queued and not yet read by the guest.
    pub fn queued(&self) -> usize {
        self.ring.len()
    }
}

/// How often a cancellable wait looks at its flag.
pub const CANCEL_SLICE: Duration = Duration::from_millis(10);

/// Sleeps `wait` in [`CANCEL_SLICE`]s; false as soon as `cancel` is set.
fn sleep_unless(wait: Duration, cancel: &AtomicBool) -> bool {
    let until = Instant::now() + wait;
    loop {
        if cancel.load(Ordering::Acquire) {
            return false;
        }
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return true;
        }
        std::thread::sleep(left.min(CANCEL_SLICE));
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        let mut feed = self.inject.feed.lock().unwrap_or_else(|e| e.into_inner());
        if feed.as_ref().is_some_and(|(g, _)| *g == self.generation) {
            *feed = None;
        }
        drop(feed);
        self.inject.busy.store(false, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_injection_at_a_time() {
        let inject = Arc::new(Inject::default());
        assert!(inject.current().is_none());
        let a = inject.claim().expect("first");
        assert!(inject.claim().is_none(), "busy");
        let (g, _) = inject.current().expect("feed");
        drop(a);
        assert!(inject.current().is_none() && !inject.is_busy());
        let _b = inject.claim().expect("again");
        assert_ne!(inject.current().map(|(g, _)| g), Some(g), "a new generation");
    }

    #[test]
    fn pushes_are_paced_to_real_time_with_a_lead() {
        let inject = Arc::new(Inject::default());
        let mut c = inject.claim().expect("claim");
        let t0 = Instant::now();
        let chunk = vec![[0.5f32, 0.5]; 160]; // 10 ms at 16 kHz
        let mut slept = Duration::ZERO;
        // 50 chunks (500 ms) at t0: the first 300 ms go in at once, the rest wait.
        for i in 0..50 {
            let mut waited = Duration::ZERO;
            assert_eq!(c.push_at(16_000, &chunk, t0, |d| waited = d), 160);
            let ahead = Duration::from_millis(10 * i);
            assert_eq!(waited, ahead.saturating_sub(LEAD), "chunk {i}");
            slept = slept.max(waited);
        }
        assert_eq!(slept, Duration::from_millis(190));
        assert_eq!(c.queued(), 8000);
        let (_, ring) = inject.current().expect("feed");
        assert_eq!((ring.rate(), ring.pop()), (16_000, Some([0.5, 0.5])));
        // A canceled wait queues nothing and returns at once.
        let cancel = AtomicBool::new(true);
        let t = Instant::now();
        assert_eq!(c.push_cancellable(16_000, &chunk, &cancel), None, "canceled");
        assert!(t.elapsed() < Duration::from_millis(100), "{:?}", t.elapsed());
        assert_eq!(c.queued(), 7999, "as before, less the one popped");
        // Another rate restarts the clock.
        let mut waited = None;
        c.push_at(48_000, &chunk, t0, |d| waited = Some(d));
        assert_eq!(waited, None);
    }
}
