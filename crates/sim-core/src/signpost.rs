//! Core Animation's `Commit` signposts: the frames an app drew, for `ui_updates` on iOS (#736).
//!
//! `log stream --signpost --style ndjson` in the device, filtered by [`PREDICATE`], has one line per
//! transaction commit of the app, about one a frame. A line's `machTimestamp` is mach absolute time;
//! the trace's clock is the host's uptime clock, which is the same count in nanoseconds, so a
//! [`Timebase`] (the host's, `mach_timebase_info`) converts one to the other. The parser takes the
//! lines as text and the timebase as data, so it runs on every host.
//!
//! The lines in the tests follow what the research note (docs/research/swiftui-updates.md) saw on
//! an iOS 27.2 simulator: `subsystem` `com.apple.coreanimation`, `signpostName` `Commit`, the
//! process in `processID`. They were written from that description, not recorded.

use serde_json::Value;

/// What the device's `log stream` is asked to keep: about 50 lines a second for an app.
pub const PREDICATE: &str = "subsystem == \"com.apple.coreanimation\" AND signpostName == \"Commit\"";

/// [`PREDICATE`] narrowed to one process, so the device's `log` drops every other app's commits.
pub fn predicate(pid: u32) -> String {
    format!("{PREDICATE} AND processID == {pid}")
}

/// The arguments of the in-device `log` that streams `pid`'s commits as JSON lines.
pub fn log_args(pid: u32) -> Vec<String> {
    ["stream", "--signpost", "--style", "ndjson", "--predicate"].iter().map(|a| (*a).to_owned()).chain([predicate(pid)]).collect()
}

/// Mach ticks to nanoseconds: `ticks * numer / denom` (24 MHz here: 125 / 3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Timebase {
    pub numer: u32,
    pub denom: u32,
}

impl Timebase {
    pub fn seconds(self, ticks: u64) -> f64 {
        if self.denom == 0 {
            return 0.0;
        }
        (ticks as f64) * f64::from(self.numer) / f64::from(self.denom) / 1e9
    }
}

/// When each `Commit` of `pid` (any process: `None`) happened, in seconds on the host's uptime
/// clock, in order. Lines that aren't JSON objects (`log`'s own banner), other signposts and other
/// processes are passed over.
pub fn commits(text: &str, pid: Option<u32>, timebase: Timebase) -> Vec<f64> {
    let mut found: Vec<f64> = text
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line.trim()).ok())
        .filter(|v| v["subsystem"] == "com.apple.coreanimation" && v["signpostName"] == "Commit")
        .filter(|v| pid.is_none_or(|pid| v["processID"].as_u64() == Some(u64::from(pid))))
        .filter_map(|v| v["machTimestamp"].as_u64())
        .map(|ticks| timebase.seconds(ticks))
        .collect();
    found.sort_by(f64::total_cmp);
    found
}

/// The index of the first of `commits` (sorted) at or after `t_s`: the commit a pass that began at
/// `t_s` belongs to. `None` when the window ended first.
pub fn next_commit(commits: &[f64], t_s: f64) -> Option<usize> {
    let at = commits.partition_point(|c| *c < t_s);
    (at < commits.len()).then_some(at)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TB: Timebase = Timebase { numer: 125, denom: 3 };

    fn line(pid: u32, name: &str, subsystem: &str, ticks: u64) -> String {
        format!(
            r#"{{"subsystem":"{subsystem}","category":"Transaction","signpostName":"{name}","signpostType":"event","processID":{pid},"machTimestamp":{ticks},"eventMessage":"1.0 seed=4"}}"#
        )
    }

    #[test]
    fn converts_mach_ticks_with_the_hosts_timebase() {
        // 24 MHz: 24,000,000 ticks are one second.
        assert!((TB.seconds(24_000_000) - 1.0).abs() < 1e-9);
        assert_eq!(Timebase { numer: 1, denom: 0 }.seconds(5), 0.0);
        assert!((Timebase { numer: 1, denom: 1 }.seconds(2_000_000_000) - 2.0).abs() < 1e-12);
    }

    #[test]
    fn keeps_the_apps_commits_in_order_and_nothing_else() {
        let text = [
            "Filtering the log data using \"subsystem == ...\"".to_owned(),
            line(7, "Commit", "com.apple.coreanimation", 48_000_000),
            line(7, "Commit", "com.apple.coreanimation", 24_000_000),
            line(8, "Commit", "com.apple.coreanimation", 36_000_000),
            line(7, "UpdateSequence", "com.apple.UIKit", 30_000_000),
            line(7, "Commit", "com.apple.coreanimation", 24_400_000),
            "{not json".to_owned(),
        ]
        .join("\n");
        let mine = commits(&text, Some(7), TB);
        assert_eq!(mine.len(), 3);
        assert!(mine.windows(2).all(|w| w[0] < w[1]));
        assert!((mine[0] - 1.0).abs() < 1e-9 && (mine[2] - 2.0).abs() < 1e-9);
        assert_eq!(commits(&text, None, TB).len(), 4);
        assert!(commits(&text, Some(9), TB).is_empty());
    }

    #[test]
    fn the_stream_asks_for_one_apps_commits() {
        assert_eq!(predicate(42), format!("{PREDICATE} AND processID == 42"));
        let args = log_args(42);
        assert_eq!(&args[..5], ["stream", "--signpost", "--style", "ndjson", "--predicate"]);
        assert_eq!(args[5], predicate(42));
    }

    #[test]
    fn a_pass_belongs_to_the_commit_that_follows_it() {
        let c = [1.0, 1.016, 1.033];
        assert_eq!(next_commit(&c, 0.5), Some(0));
        assert_eq!(next_commit(&c, 1.0), Some(0));
        assert_eq!(next_commit(&c, 1.001), Some(1));
        assert_eq!(next_commit(&c, 1.033), Some(2));
        assert_eq!(next_commit(&c, 1.034), None);
        assert_eq!(next_commit(&[], 1.0), None);
    }
}
