//! `-verbose`'s launch timeline: one line per launch stage, with its offset from the process's
//! start (docs/android.md "Launch and warm-boot breakdown"; scripts/bench/android-boot-timeline.py
//! reads it). Off, a mark costs one atomic load.
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// When the process started, once `-verbose` asked for the timeline ([`timeline`]).
static LAUNCH: OnceLock<Instant> = OnceLock::new();

/// Turns the timeline on: each [`mark`] after this prints its offset from `launched`, the
/// process's start.
pub fn timeline(launched: Instant) {
    let _ = LAUNCH.set(launched);
}

/// Marks the launch stage `what` as done: `emu: launch +<ms> ms: <what>` on stderr once
/// [`timeline`] turned the timeline on, nothing otherwise.
pub fn mark(what: &str) {
    if let Some(launched) = LAUNCH.get() {
        eprintln!("{}", line(launched.elapsed(), what));
    }
}

/// One timeline line: the stage and its offset from the process's start, in whole ms.
pub fn line(since_launch: Duration, what: &str) -> String {
    format!("emu: launch +{} ms: {what}", since_launch.as_millis())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// scripts/bench/android-boot-timeline.py parses these lines: the stage after the offset.
    #[test]
    fn a_line_names_the_stage_after_its_offset_in_whole_ms() {
        assert_eq!(line(Duration::from_micros(1_234_567), "disks opened"), "emu: launch +1234 ms: disks opened");
        assert_eq!(line(Duration::ZERO, "main entered"), "emu: launch +0 ms: main entered");
    }
}
