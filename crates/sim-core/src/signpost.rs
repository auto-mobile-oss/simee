//! Core Animation's `Commit` signposts: the frames an app drew, for `ui_updates` on iOS (#736).
//!
//! `log stream --signpost --style ndjson` in the device, filtered by [`PREDICATE`], has one line per
//! transaction commit of the app, about one a frame. A line's `machTimestamp` is mach *continuous*
//! time, which counts the host's sleep (on a Mac that had slept 20 h since boot, every stamp of a
//! host `log stream --signpost` matched `CLOCK_MONOTONIC_RAW` and none `CLOCK_UPTIME_RAW`, the two
//! 71,642 s apart). The trace's clock is the
//! host's uptime clock (`mach_absolute_time` in nanoseconds), so a [`StreamClock`] converts one to
//! the other: the host's [`Timebase`] (`mach_timebase_info`) for ticks to nanoseconds, then the
//! continuous clock's lead over the uptime one, read on the host at window time. The parser takes
//! the lines as text and the clock as data, so it runs on every host.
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
    stream_args(Some(&predicate(pid)))
}

/// The arguments of the in-device `log` that streams the signposts `predicate` keeps, as JSON lines.
/// With no predicate it passes no `--predicate`: an iOS 27.2 simulator's `log stream` returns
/// nothing for the literal `TRUEPREDICATE` (#4543).
pub fn stream_args(predicate: Option<&str>) -> Vec<String> {
    let mut args: Vec<String> = ["stream", "--signpost", "--style", "ndjson"].iter().map(|a| (*a).to_owned()).collect();
    if let Some(p) = predicate {
        args.extend(["--predicate".to_owned(), p.to_owned()]);
    }
    args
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

/// How a stream's `machTimestamp` (continuous ticks) becomes the trace's uptime clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StreamClock {
    pub timebase: Timebase,
    /// How far the continuous clock is ahead of the uptime clock, in nanoseconds: the host's sleep
    /// since boot (`sim_hostclock::continuous_offset_ns`). 0 on a host that never slept.
    pub slept_ns: u64,
}

impl StreamClock {
    /// `ticks` of the continuous clock as seconds on the uptime clock. A stamp from before the
    /// last sleep can come out negative: it is before every trace this boot can still take.
    pub fn seconds(self, ticks: u64) -> f64 {
        self.timebase.seconds(ticks) - self.slept_ns as f64 / 1e9
    }
}

/// When each `Commit` of `pid` (any process: `None`) happened, in seconds on the host's uptime
/// clock, in order. Lines that aren't JSON objects (`log`'s own banner), other signposts and other
/// processes are passed over.
pub fn commits(text: &str, pid: Option<u32>, clock: StreamClock) -> Vec<f64> {
    let mut found: Vec<f64> = text
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line.trim()).ok())
        .filter(|v| v["subsystem"] == "com.apple.coreanimation" && v["signpostName"] == "Commit")
        .filter(|v| pid.is_none_or(|pid| v["processID"].as_u64() == Some(u64::from(pid))))
        .filter_map(|v| v["machTimestamp"].as_u64())
        .map(|ticks| clock.seconds(ticks))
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
    const AWAKE: StreamClock = StreamClock { timebase: TB, slept_ns: 0 };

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
        let mine = commits(&text, Some(7), AWAKE);
        assert_eq!(mine.len(), 3);
        assert!(mine.windows(2).all(|w| w[0] < w[1]));
        assert!((mine[0] - 1.0).abs() < 1e-9 && (mine[2] - 2.0).abs() < 1e-9);
        assert_eq!(commits(&text, None, AWAKE).len(), 4);
        assert!(commits(&text, Some(9), AWAKE).is_empty());
    }

    /// After a sleep the stream's stamps run ahead of the trace's clock by the time slept: the
    /// offset moves them back onto it (this host's: 71,642 s ahead, an Apple silicon timebase).
    #[test]
    fn a_hosts_sleep_is_taken_off_the_streams_stamps() {
        let slept_ns = 71_642_615_561_542;
        let uptime_s = 192_762.5;
        let continuous_ticks = ((uptime_s * 1e9 + slept_ns as f64) * 3.0 / 125.0) as u64;
        let text = line(7, "Commit", "com.apple.coreanimation", continuous_ticks);
        let after_sleep = StreamClock { timebase: TB, slept_ns };
        let at = commits(&text, Some(7), after_sleep);
        assert_eq!(at.len(), 1);
        assert!((at[0] - uptime_s).abs() < 1e-3, "{}", at[0]);
        // Without it the commit lands 20 hours past the trace.
        assert!(commits(&text, Some(7), AWAKE)[0] - uptime_s > 71_000.0);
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
