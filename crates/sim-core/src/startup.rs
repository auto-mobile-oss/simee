//! App-start timing (#166): what `startup_time` reads and decides, as pure logic.
//!
//! Android: `am start -W` prints `LaunchState` (COLD, WARM or HOT), `TotalTime` and `WaitTime`;
//! its `TotalTime` equals the `Displayed` line the activity manager logs, so the app's launch time
//! is that number ([`parse_am_start`]). A run whose `LaunchState` isn't the kind asked for is
//! rejected ([`Kind::matches`]), not averaged in.
//!
//! iOS has no such report. The launch time is the app's *first content*: the time from the launch
//! call until the screen shows what the app drew. The system's own launch animation presents a
//! frame about 150 ms in whatever the app does, so the first presented frame says nothing about
//! the app; [`FirstContent`] reports that transition apart (`os_transition`) and takes the app's
//! content as the last change before the screen held still for `settle`.
//!
//! Both are summarized by [`Summary`] (median and nearest-rank p90).

use std::time::Duration;

/// Which start is timed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// No process: the app is stopped first.
    Cold,
    /// The process lives but its activity is gone (Android: after Back).
    Warm,
    /// The app is in the background and is brought forward (Android: after Home).
    Hot,
}

impl Kind {
    pub fn parse(s: &str) -> Result<Kind, String> {
        match s {
            "cold" => Ok(Kind::Cold),
            "warm" => Ok(Kind::Warm),
            "hot" => Ok(Kind::Hot),
            other => Err(format!("`kind` is cold, warm or hot, not `{other}`")),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Kind::Cold => "cold",
            Kind::Warm => "warm",
            Kind::Hot => "hot",
        }
    }

    /// Whether `am start -W`'s `LaunchState` is this kind of start.
    pub fn matches(self, state: &str) -> bool {
        state.eq_ignore_ascii_case(self.name())
    }
}

/// What `am start -W` reported for one start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AmStart {
    /// `COLD`, `WARM` or `HOT`; `None` on an Android version that prints no `LaunchState`.
    pub state: Option<String>,
    /// `TotalTime`: the start to the first frame, as the logcat `Displayed` line gives it.
    pub total_ms: u64,
    /// `WaitTime`: that and the activity manager's own bookkeeping, as `am` waited for it.
    pub wait_ms: Option<u64>,
    /// `ThisTime`, on the versions that print it: the last activity's share.
    pub this_ms: Option<u64>,
}

/// The numbers in `am start -W`'s output. An `Error` line or a start that printed no `TotalTime`
/// (the activity never drew: `Status: timeout`, or a start that only fronted a task) is an error.
pub fn parse_am_start(out: &str) -> Result<AmStart, String> {
    let mut start = AmStart { state: None, total_ms: 0, wait_ms: None, this_ms: None };
    let mut total = None;
    for line in out.lines().map(str::trim) {
        if line.starts_with("Error") && !line.starts_with("Error type") {
            return Err(line.to_owned());
        }
        let Some((key, value)) = line.split_once(':') else { continue };
        let value = value.trim();
        match key {
            "LaunchState" => start.state = Some(value.to_owned()),
            "TotalTime" => total = value.parse().ok(),
            "WaitTime" => start.wait_ms = value.parse().ok(),
            "ThisTime" => start.this_ms = value.parse().ok(),
            "Status" if value != "ok" => return Err(format!("`am start -W` status `{value}`")),
            _ => {}
        }
    }
    start.total_ms = total.ok_or("`am start -W` printed no TotalTime (the activity drew no frame)")?;
    Ok(start)
}

/// The median and p90 of a set of runs, in milliseconds.
#[derive(Clone, Debug, PartialEq)]
pub struct Summary {
    pub runs: usize,
    pub median_ms: f64,
    /// Nearest rank: the smallest run that at least 90 % of the runs are at or below.
    pub p90_ms: f64,
    pub min_ms: f64,
    pub max_ms: f64,
}

/// [`Summary`] of `runs`, `None` for none.
pub fn summarize(runs: &[f64]) -> Option<Summary> {
    if runs.is_empty() {
        return None;
    }
    let mut sorted = runs.to_vec();
    sorted.sort_by(f64::total_cmp);
    let n = sorted.len();
    let median_ms = if n % 2 == 1 { sorted[n / 2] } else { (sorted[n / 2 - 1] + sorted[n / 2]) / 2.0 };
    let rank = (n * 9).div_ceil(10).max(1);
    Some(Summary { runs: n, median_ms, p90_ms: sorted[rank - 1], min_ms: sorted[0], max_ms: sorted[n - 1] })
}

/// How long the screen must hold still, by default, for the content before it to count as the app's.
pub const SETTLE: Duration = Duration::from_millis(500);

/// Finds an iOS app's first content in the screen's content hashes over time since the launch call.
///
/// `base` is the screen before the launch. Each later hash that differs from the one before is a
/// change; the first is the OS's transition. The content is the last change before the screen
/// held still for `settle`: an app that draws nothing for longer than `settle` is read as having
/// drawn the launch screen, which `settle` (the call's `settle_ms`) is there to raise.
#[derive(Clone, Debug)]
pub struct FirstContent {
    settle: Duration,
    last: u64,
    transition: Option<Duration>,
    changed_at: Option<Duration>,
}

/// What [`FirstContent`] found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Content {
    /// The first change of the screen: the system's launch animation, not the app.
    pub os_transition: Duration,
    /// The last change before the stillness: the app's first content.
    pub first_content: Duration,
}

impl FirstContent {
    pub fn new(base: u64, settle: Duration) -> Self {
        FirstContent { settle, last: base, transition: None, changed_at: None }
    }

    /// The screen's hash `at` after the launch call (times don't go back). Answers once a change
    /// was followed by `settle` of stillness.
    pub fn sample(&mut self, at: Duration, hash: u64) -> Option<Content> {
        if hash != self.last {
            self.last = hash;
            self.transition.get_or_insert(at);
            self.changed_at = Some(at);
            return None;
        }
        let (transition, changed) = (self.transition?, self.changed_at?);
        (at.saturating_sub(changed) >= self.settle).then_some(Content { os_transition: transition, first_content: changed })
    }

    /// Whether the screen changed at all.
    pub fn changed(&self) -> bool {
        self.transition.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const COLD: &str = "Starting: Intent { act=android.intent.action.MAIN cat=[android.intent.category.LAUNCHER] cmp=dev.rl13.hang/.MainActivity }\nStatus: ok\nLaunchState: COLD\nActivity: dev.rl13.hang/.MainActivity\nTotalTime: 522\nWaitTime: 522\nComplete\n";
    const HOT: &str = "Status: ok\nLaunchState: HOT\nActivity: dev.rl13.hang/.MainActivity\nTotalTime: 12\nWaitTime: 13\nComplete\n";
    const WARM_THIS: &str = "Status: ok\nLaunchState: WARM\nActivity: a/.M\nThisTime: 400\nTotalTime: 431\nWaitTime: 432\nComplete\n";

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn am_start_reports_are_read() {
        let cold = parse_am_start(COLD).expect("cold");
        assert_eq!((cold.state.as_deref(), cold.total_ms, cold.wait_ms, cold.this_ms), (Some("COLD"), 522, Some(522), None));
        assert_eq!(parse_am_start(HOT).expect("hot").total_ms, 12);
        let warm = parse_am_start(WARM_THIS).expect("warm");
        assert_eq!((warm.total_ms, warm.this_ms), (431, Some(400)));
    }

    #[test]
    fn am_start_failures_are_errors() {
        let gone = "Starting: Intent { }\nError type 3\nError: Activity class {a/b} does not exist.\n";
        assert_eq!(parse_am_start(gone), Err("Error: Activity class {a/b} does not exist.".into()));
        let timeout = "Status: timeout\nLaunchState: UNKNOWN (0)\nActivity: a/.M\nWaitTime: 30000\nComplete\n";
        assert!(parse_am_start(timeout).expect_err("timeout").contains("timeout"));
        let fronted = "Warning: Activity not started, its current task has been brought to the front\nStatus: ok\nLaunchState: UNKNOWN (0)\nComplete\n";
        assert!(parse_am_start(fronted).expect_err("no frame").contains("no TotalTime"));
        assert!(parse_am_start("").is_err());
    }

    #[test]
    fn kinds_parse_and_match_the_launch_state() {
        assert_eq!(Kind::parse("warm"), Ok(Kind::Warm));
        assert!(Kind::parse("lukewarm").expect_err("unknown").contains("cold, warm or hot"));
        assert!(Kind::Cold.matches("COLD") && Kind::Hot.matches("HOT") && Kind::Warm.matches("WARM"));
        assert!(!Kind::Cold.matches("WARM") && !Kind::Hot.matches("UNKNOWN (0)"));
    }

    #[test]
    fn summaries_use_the_median_and_nearest_rank() {
        assert_eq!(summarize(&[]), None);
        let one = summarize(&[7.0]).expect("one");
        assert_eq!((one.median_ms, one.p90_ms, one.runs), (7.0, 7.0, 1));
        let odd = summarize(&[300.0, 100.0, 200.0]).expect("odd");
        assert_eq!((odd.median_ms, odd.p90_ms, odd.min_ms, odd.max_ms), (200.0, 300.0, 100.0, 300.0));
        let even = summarize(&[4.0, 1.0, 3.0, 2.0]).expect("even");
        assert_eq!((even.median_ms, even.p90_ms), (2.5, 4.0));
        let ten: Vec<f64> = (1..=10).map(f64::from).collect();
        assert_eq!(summarize(&ten).expect("ten").p90_ms, 9.0, "9 of 10 runs are at or below it");
    }

    /// Feeds `(at_ms, hash)` samples every 20 ms from a list of changes.
    fn run(base: u64, changes: &[(u64, u64)], settle: Duration, until: u64) -> Option<Content> {
        let mut tracker = FirstContent::new(base, settle);
        let mut hash = base;
        for at in (0..=until).step_by(20) {
            if let Some((_, h)) = changes.iter().find(|(t, _)| *t == at) {
                hash = *h;
            }
            if let Some(found) = tracker.sample(ms(at), hash) {
                return Some(found);
            }
        }
        None
    }

    #[test]
    fn the_os_transition_is_not_the_apps_content() {
        // The launch animation at 140 ms, the app's teal at 540 ms, then still.
        let found = run(1, &[(140, 2), (540, 3)], SETTLE, 2000).expect("found");
        assert_eq!((found.os_transition, found.first_content), (ms(140), ms(540)));
        // The app's work moves its content 1:1 while the transition stays put.
        let slow = run(1, &[(140, 2), (2040, 3)], ms(2000), 6000).expect("found");
        assert_eq!((slow.os_transition, slow.first_content), (ms(140), ms(2040)));
    }

    #[test]
    fn a_screen_that_never_changes_or_never_settles_has_no_content() {
        assert_eq!(run(1, &[], SETTLE, 5000), None);
        let mut moving = FirstContent::new(0, SETTLE);
        assert!((0..100).all(|i| moving.sample(ms(i * 20), i + 1).is_none()), "changing every sample never holds still");
        assert!(moving.changed());
        assert!(!FirstContent::new(0, SETTLE).changed());
    }

    #[test]
    fn a_launch_screen_held_longer_than_settle_is_read_as_the_content() {
        // The limit `settle_ms` exists for: 1.5 s of startup work behind the default 500 ms settle.
        let early = run(1, &[(140, 2), (2040, 3)], SETTLE, 4000).expect("found");
        assert_eq!(early.first_content, ms(140));
    }
}
