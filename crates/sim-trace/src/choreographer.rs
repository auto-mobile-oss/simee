//! Android frames from a Perfetto trace's `Choreographer#doFrame` slices (#668).
//!
//! The emulator's traces carry no FrameTimeline slices (`Actual Timeline` count 0 on an API 36
//! `google_apis` image, measured 2026-12-04), so a frame is the time the app's UI thread spent in
//! one `Choreographer#doFrame <n>` slice: from ftrace `print` events (`B|<pid>|<name>` and `E|<pid>`
//! from atrace) or from track events. That is the app's own work for the frame, not the time to
//! display: a frame is over budget when its work alone exceeds the refresh period. Read from
//! [`crate::perfetto::Trace`], so no `trace_processor_shell` is needed.

use std::collections::HashMap;

use crate::perfetto::{Phase, Trace};

/// The slice name every frame starts with (the frame number follows: `Choreographer#doFrame 4821`).
pub const DO_FRAME: &str = "Choreographer#doFrame";

/// One `doFrame` slice.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    /// Boot-clock nanoseconds.
    pub start: u64,
    pub end: u64,
    pub tid: Option<u32>,
    /// The frame number in the slice's name, when it has one.
    pub number: Option<u64>,
}

impl Frame {
    pub fn duration_ns(&self) -> u64 {
        self.end - self.start
    }
}

/// How a trace's frames came out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Summary {
    pub frames: usize,
    /// The frame period the counts below use, from the refresh rate.
    pub budget_ns: u64,
    /// Frames whose work took longer than `budget_ns`.
    pub over_budget: usize,
    pub p50_ns: u64,
    pub p95_ns: u64,
    pub worst: Option<Frame>,
}

/// An open slice: `Some(start, frame number)` when it is a frame, `None` for any other.
type Slice = Option<(u64, Option<u64>)>;

fn frame_number(name: &str) -> Option<u64> {
    name.strip_prefix(DO_FRAME)?.trim().parse().ok()
}

/// The `doFrame` slices of `trace`, of process `pid` when given, in start order. A slice the trace
/// cut short (no end) is left out.
pub fn frames(trace: &Trace, pid: Option<u32>) -> Vec<Frame> {
    let mut out = Vec::new();
    // Per thread, the open slices: whether each is a frame, and where it began.
    let mut open: HashMap<u32, Vec<Slice>> = HashMap::new();
    for p in &trace.prints {
        let mut parts = p.text.splitn(3, '|');
        match parts.next() {
            Some("B") => {
                let owner = parts.next().and_then(|s| s.parse::<u32>().ok());
                let name = parts.next().unwrap_or("");
                let mine = name.starts_with(DO_FRAME) && (pid.is_none() || owner == pid);
                open.entry(p.tid).or_default().push(mine.then(|| (p.ts, frame_number(name))));
            }
            Some("E") => {
                if let Some(Some((start, number))) = open.entry(p.tid).or_default().pop() {
                    out.push(Frame { start, end: p.ts, tid: Some(p.tid), number });
                }
            }
            _ => {}
        }
    }
    let mut tracks: HashMap<u64, Vec<Slice>> = HashMap::new();
    let mut thread: HashMap<u64, Option<u32>> = HashMap::new();
    for e in &trace.track_events {
        let stack = tracks.entry(e.track).or_default();
        match e.phase {
            Phase::Begin => {
                let mine = e.name.starts_with(DO_FRAME) && (pid.is_none() || e.pid == pid);
                stack.push(mine.then(|| (e.ts, frame_number(&e.name))));
                thread.insert(e.track, e.tid);
            }
            Phase::End => {
                if let Some(Some((start, number))) = stack.pop() {
                    out.push(Frame { start, end: e.ts, tid: thread.get(&e.track).copied().flatten().or(e.tid), number });
                }
            }
            Phase::Instant => {}
        }
    }
    out.retain(|f| f.end >= f.start);
    out.sort_by_key(|f| (f.start, f.end));
    out
}

/// The frame period at `refresh_hz` (60 when it is zero or not finite), in nanoseconds.
pub fn budget_ns(refresh_hz: f64) -> u64 {
    let hz = if refresh_hz.is_finite() && refresh_hz > 0.0 { refresh_hz } else { 60.0 };
    (1e9 / hz).round() as u64
}

/// Counts and percentiles over `frames` against the period at `refresh_hz`.
pub fn summarize(frames: &[Frame], refresh_hz: f64) -> Summary {
    let budget_ns = budget_ns(refresh_hz);
    let mut durations: Vec<u64> = frames.iter().map(Frame::duration_ns).collect();
    durations.sort_unstable();
    let at = |q: usize| {
        if durations.is_empty() { 0 } else { durations[((durations.len() - 1) * q).div_ceil(100)] }
    };
    Summary {
        frames: frames.len(),
        budget_ns,
        over_budget: durations.iter().filter(|d| **d > budget_ns).count(),
        p50_ns: at(50),
        p95_ns: at(95),
        worst: frames.iter().max_by_key(|f| (f.duration_ns(), std::cmp::Reverse(f.start))).cloned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::perfetto::testing::{prints, trace};
    use crate::perfetto::{TrackEvent, read};

    const MS: u64 = 1_000_000;

    /// An app's UI thread (pid 100) with three frames (one with a nested slice, two overlapping), a
    /// frame of another process, and a cut-off one.
    fn fixture() -> Trace {
        let lines = [
            (10 * MS, 100, "B|100|Choreographer#doFrame 11"),
            (12 * MS, 100, "B|100|RV Scroll"),
            (14 * MS, 100, "E|100"),
            (15 * MS, 100, "E|100"),
            (27 * MS, 100, "B|100|Choreographer#doFrame 12"),
            (60 * MS, 100, "E|100"),
            (44 * MS, 100, "B|100|Choreographer#doFrame 13"),
            (50 * MS, 100, "E|100"),
            (30 * MS, 200, "B|200|Choreographer#doFrame 7"),
            (45 * MS, 200, "E|200"),
            (70 * MS, 100, "B|100|Choreographer#doFrame 14"),
        ];
        let mut sorted = lines;
        sorted.sort_by_key(|l| l.0);
        read(&trace(&[prints(&sorted)])).expect("trace")
    }

    #[test]
    fn frames_come_from_print_slices_nested_slices_do_not_end_them() {
        let t = fixture();
        let all = frames(&t, Some(100));
        let got: Vec<(u64, u64, Option<u64>)> = all.iter().map(|f| (f.start / MS, f.end / MS, f.number)).collect();
        // 12 runs 27..60 on the same thread, interleaved with 13's 44..50: sorted by time they nest, so
        // the E at 50 closes 13 and the E at 60 closes 12.
        assert_eq!(got, [(10, 15, Some(11)), (27, 60, Some(12)), (44, 50, Some(13))]);
        assert_eq!(frames(&t, Some(200)).len(), 1);
        assert_eq!(frames(&t, None).len(), 4);
        assert_eq!(frames(&t, Some(999)).len(), 0);
    }

    #[test]
    fn summary_counts_over_budget_percentiles_and_the_worst() {
        let t = fixture();
        let s = summarize(&frames(&t, Some(100)), 60.0);
        assert_eq!((s.frames, s.budget_ns, s.over_budget), (3, 16_666_667, 1));
        assert_eq!(s.worst.as_ref().and_then(|f| f.number), Some(12));
        assert_eq!(s.p50_ns, 6 * MS);
        assert_eq!(s.p95_ns, 33 * MS);
        // At 120 Hz the budget is 8.3 ms; the 5 and 6 ms frames stay under it.
        assert_eq!(summarize(&frames(&t, Some(100)), 120.0).over_budget, 1);
        assert_eq!(budget_ns(0.0), budget_ns(60.0));
    }

    #[test]
    fn no_frames_is_an_empty_summary() {
        let s = summarize(&[], 60.0);
        assert_eq!((s.frames, s.over_budget, s.p50_ns, s.p95_ns, s.worst), (0, 0, 0, 0, None));
    }

    #[test]
    fn track_events_make_frames_too() {
        let ev = |ts, phase, name: &str| TrackEvent {
            ts,
            track: 5,
            pid: Some(100),
            tid: Some(100),
            phase,
            name: name.into(),
            categories: vec![],
            stack: vec![],
        };
        let t = Trace {
            track_events: vec![
                ev(MS, Phase::Begin, "Choreographer#doFrame 3"),
                ev(2 * MS, Phase::Begin, "draw"),
                ev(3 * MS, Phase::End, ""),
                ev(20 * MS, Phase::End, ""),
            ],
            ..Trace::default()
        };
        let f = frames(&t, Some(100));
        assert_eq!(f, [Frame { start: MS, end: 20 * MS, tid: Some(100), number: Some(3) }]);
    }
}
