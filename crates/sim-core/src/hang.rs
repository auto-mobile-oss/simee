//! Hang detection for an app's main thread (#184): pure stall logic, no I/O.
//!
//! The iOS watcher reads the main thread's scheduler state once a second (libproc, microseconds a
//! read) and hands each reading to a [`Detector`]. A main thread that is running and busy for
//! `threshold_ms` in a row is a stall suspect; the caller then captures the stack (`sample`). A
//! thread blocked on a lock or I/O looks idle, so this finds CPU-bound stalls only, as the
//! research on #184 measured on both platforms.

/// The share of a core, in thousandths, from which a running main thread counts as busy. The
/// scheduler's per-thread usage is a decaying average, so a thread that has just started to spin
/// reads well under 1000 for a moment; half a core is far above an idle app's 0 to 20.
pub const BUSY_PERMILLE: u32 = 500;

/// One reading of the main thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reading {
    /// Host monotonic milliseconds.
    pub at_ms: u64,
    /// The thread is on a CPU or runnable (not waiting).
    pub running: bool,
    /// Its scheduler CPU usage, thousandths of a core.
    pub cpu_permille: u32,
    /// A new frame reached the screen since the last reading, when the caller can tell. A busy
    /// thread that keeps presenting frames is animating, not hung.
    pub presenting: Option<bool>,
}

impl Reading {
    fn busy(&self) -> bool {
        self.running && self.cpu_permille >= BUSY_PERMILLE && self.presenting != Some(true)
    }
}

/// A stall found: the main thread has been busy since `since_ms`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hang {
    pub since_ms: u64,
    pub stalled_ms: u64,
}

/// Turns readings into at most one [`Hang`] per stall.
#[derive(Debug)]
pub struct Detector {
    threshold_ms: u64,
    busy_since: Option<u64>,
    fired: bool,
}

impl Detector {
    pub fn new(threshold_ms: u64) -> Detector {
        Detector { threshold_ms, busy_since: None, fired: false }
    }

    /// The reading's verdict: `Some` the first time a stall reaches the threshold. A reading that
    /// isn't busy ends the stall, so the next one can be reported.
    pub fn observe(&mut self, r: Reading) -> Option<Hang> {
        if !r.busy() {
            self.busy_since = None;
            self.fired = false;
            return None;
        }
        let since_ms = *self.busy_since.get_or_insert(r.at_ms);
        let stalled_ms = r.at_ms.saturating_sub(since_ms);
        if self.fired || stalled_ms < self.threshold_ms {
            return None;
        }
        self.fired = true;
        Some(Hang { since_ms, stalled_ms })
    }
}

/// The least a threshold may be: below it a normal frame's work would count.
pub const MIN_THRESHOLD_MS: u64 = 250;
/// The threshold when none is given.
pub const DEFAULT_THRESHOLD_MS: u64 = 2000;

/// `threshold_ms` as given (default [`DEFAULT_THRESHOLD_MS`]), or why it is refused.
pub fn threshold(given: Option<i64>) -> Result<u64, String> {
    match given {
        None => Ok(DEFAULT_THRESHOLD_MS),
        Some(ms) => u64::try_from(ms)
            .ok()
            .filter(|ms| *ms >= MIN_THRESHOLD_MS)
            .ok_or_else(|| format!("threshold_ms must be at least {MIN_THRESHOLD_MS}, got {ms}")),
    }
}

/// The main thread's lines in a `sample` report: the `Thread_<n>` (or `Thread 0x…`) block whose
/// header names `com.apple.main-thread`, up to the next thread's block. Empty when there is none.
pub fn main_thread_stack(report: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    let mut inside = false;
    for line in report.lines() {
        let indent = line.len() - line.trim_start().len();
        let header = indent == 4 && line.trim_start().starts_with(|c: char| c.is_ascii_digit());
        if header {
            if inside {
                break;
            }
            inside = line.contains("com.apple.main-thread");
        } else if inside && indent < 4 && !line.trim().is_empty() {
            break; // the next section of the report
        }
        if inside {
            out.push(line.trim_end());
        }
    }
    out.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(at_ms: u64, running: bool, cpu: u32, presenting: Option<bool>) -> Reading {
        Reading { at_ms, running, cpu_permille: cpu, presenting }
    }

    #[test]
    fn a_busy_thread_is_a_hang_once_at_the_threshold() {
        let mut d = Detector::new(2000);
        assert_eq!(d.observe(r(0, true, 980, None)), None);
        assert_eq!(d.observe(r(1000, true, 990, None)), None);
        assert_eq!(d.observe(r(2000, true, 990, None)), Some(Hang { since_ms: 0, stalled_ms: 2000 }));
        // The same stall isn't reported again, however long it goes on.
        assert_eq!(d.observe(r(3000, true, 990, None)), None);
        assert_eq!(d.observe(r(9000, true, 990, None)), None);
    }

    #[test]
    fn a_stall_that_ended_can_be_followed_by_another() {
        let mut d = Detector::new(1000);
        d.observe(r(0, true, 900, None));
        assert!(d.observe(r(1000, true, 900, None)).is_some());
        assert_eq!(d.observe(r(2000, false, 0, None)), None);
        d.observe(r(3000, true, 900, None));
        assert_eq!(d.observe(r(4000, true, 900, None)), Some(Hang { since_ms: 3000, stalled_ms: 1000 }));
    }

    #[test]
    fn a_responsive_app_never_reports() {
        let mut d = Detector::new(1000);
        for t in 0..60 {
            let cpu = if t % 3 == 0 { 600 } else { 10 };
            assert_eq!(d.observe(r(t * 1000, t % 3 == 0, cpu, None)), None, "{t}");
        }
    }

    #[test]
    fn a_pause_in_the_busy_run_restarts_the_clock() {
        let mut d = Detector::new(2000);
        d.observe(r(0, true, 900, None));
        d.observe(r(1000, false, 5, None));
        assert_eq!(d.observe(r(2000, true, 900, None)), None);
        assert_eq!(d.observe(r(3000, true, 900, None)), None);
        assert!(d.observe(r(4000, true, 900, None)).is_some());
    }

    #[test]
    fn a_busy_thread_that_keeps_presenting_frames_is_animating() {
        let mut d = Detector::new(1000);
        for t in 0..10 {
            assert_eq!(d.observe(r(t * 1000, true, 990, Some(true))), None);
        }
        // The frames stop: the stall starts then, not before.
        d.observe(r(10_000, true, 990, Some(false)));
        assert_eq!(d.observe(r(11_000, true, 990, Some(false))), Some(Hang { since_ms: 10_000, stalled_ms: 1000 }));
    }

    #[test]
    fn a_running_thread_under_half_a_core_is_not_busy() {
        let mut d = Detector::new(1000);
        assert_eq!(d.observe(r(0, true, 499, None)), None);
        assert_eq!(d.observe(r(5000, true, 499, None)), None);
    }

    #[test]
    fn thresholds_have_a_floor_and_a_default() {
        assert_eq!(threshold(None), Ok(2000));
        assert_eq!(threshold(Some(250)), Ok(250));
        assert!(threshold(Some(100)).is_err());
        assert!(threshold(Some(-1)).is_err());
    }

    #[test]
    fn the_main_threads_block_is_cut_out_of_a_sample_report() {
        let report = "Analysis of sampling dev (pid 7) every 1 millisecond\nCall graph:\n    91 Thread_100   DispatchQueue_1: com.apple.main-thread  (serial)\n    + 91 start  (in dyld)\n    +   83 closure #1 in busy  (in dev)\n    91 Thread_101\n    + 91 mach_msg  (in libsystem_kernel)\n\nTotal number in stack\n";
        assert_eq!(
            main_thread_stack(report),
            "    91 Thread_100   DispatchQueue_1: com.apple.main-thread  (serial)\n    + 91 start  (in dyld)\n    +   83 closure #1 in busy  (in dev)"
        );
        assert_eq!(main_thread_stack("Call graph:\n    5 Thread_1\n    + 5 x\n"), "");
    }
}
