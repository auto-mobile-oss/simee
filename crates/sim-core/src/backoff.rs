//! Retry timing for something that fails and is tried again from a loop: each failure doubles the
//! wait before the next try, up to a cap, and a success starts over. The clock is the caller's, so
//! a test never sleeps. `simee serve`'s sampler uses it for an iOS frame monitor that won't start
//! (#1248): one that failed is not retried every second.
use std::time::{Duration, Instant};

/// The wait after the first failure.
pub const BASE: Duration = Duration::from_secs(5);
/// The longest wait between tries.
pub const MAX: Duration = Duration::from_secs(300);

/// One thing's retry state: no failures yet, so a try is due.
#[derive(Debug, Default, Clone)]
pub struct Backoff {
    failures: u32,
    retry_at: Option<Instant>,
}

impl Backoff {
    /// Whether a try may be made at `now`.
    pub fn due(&self, now: Instant) -> bool {
        self.retry_at.is_none_or(|at| now >= at)
    }

    /// A try failed at `now`: the next is due after the wait for this many failures in a row.
    pub fn failed(&mut self, now: Instant) {
        self.failures = self.failures.saturating_add(1);
        self.retry_at = Some(now + self.wait());
    }

    /// A try worked: the next failure waits [`BASE`] again.
    pub fn succeeded(&mut self) {
        *self = Self::default();
    }

    /// Failures in a row.
    pub fn failures(&self) -> u32 {
        self.failures
    }

    /// The wait the current failure count earns: [`BASE`] doubled per earlier failure, to [`MAX`].
    pub fn wait(&self) -> Duration {
        let doublings = self.failures.saturating_sub(1).min(16);
        BASE.saturating_mul(1 << doublings).min(MAX)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fresh_backoff_is_due() {
        assert!(Backoff::default().due(Instant::now()));
    }

    #[test]
    fn a_failure_waits_before_the_next_try_and_each_waits_longer() {
        let t0 = Instant::now();
        let mut b = Backoff::default();
        b.failed(t0);
        assert!(!b.due(t0));
        assert!(!b.due(t0 + BASE - Duration::from_millis(1)));
        assert!(b.due(t0 + BASE));
        b.failed(t0 + BASE);
        assert_eq!(b.wait(), BASE * 2);
        assert!(!b.due(t0 + BASE + BASE));
        assert!(b.due(t0 + BASE + BASE * 2));
        assert_eq!(b.failures(), 2);
    }

    #[test]
    fn the_wait_stops_growing_at_the_cap() {
        let mut b = Backoff::default();
        let t0 = Instant::now();
        for _ in 0..40 {
            b.failed(t0);
        }
        assert_eq!(b.wait(), MAX);
        assert!(b.due(t0 + MAX));
    }

    #[test]
    fn a_success_starts_over() {
        let t0 = Instant::now();
        let mut b = Backoff::default();
        b.failed(t0);
        b.failed(t0);
        b.succeeded();
        assert!(b.due(t0));
        b.failed(t0);
        assert_eq!(b.wait(), BASE);
    }
}
