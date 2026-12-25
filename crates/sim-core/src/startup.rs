//! App-start timing (#166): what `startup_time` reads and decides, as pure logic.
//!
//! Android: `am start -W` prints `LaunchState` (COLD, WARM or HOT), `TotalTime` and `WaitTime`;
//! its `TotalTime` equals the `Displayed` line the activity manager logs, so the app's launch time
//! is that number ([`parse_am_start`]). A run whose `LaunchState` isn't the kind asked for is
//! rejected ([`Kind::matches`]), not averaged in.
//!
//! iOS has no such report. The launch time is the time from the launch call to the app's scene
//! becoming *content ready*: FrontBoard (in SpringBoard) logs `scene content state changed: ready`
//! for the app's scene once the app has committed its first frame to it, on every kind of start
//! ([`ready_args`], [`content_ready`]). The screen can't tell that apart: the system's launch
//! animation changes the screen from about 85 ms to about 580 ms whatever the app does (measured on
//! iOS 27.2 for a cold and a hot start), so the screen is read only for that animation
//! ([`FirstContent`]: its first change, `os_transition`, and the last change before the screen held
//! still for `settle`), and for the time to a still screen on a runtime that logs no content state.
//!
//! Both are summarized by [`Summary`] (median and nearest-rank p90).

use std::time::Duration;

/// Which start is timed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// No process: the app is stopped first and the start creates it. iOS: the device is not
    /// rebooted; the app's process is ended (if it runs) and gone before the start, and nothing of
    /// the app was launched in this call before the first start ([`Kind::launches_first`]).
    Cold,
    /// Android: the process lives but its activity is gone (after Back). iOS has no such state and
    /// no cache a simulator can drop for one app, so warm is cold after one untimed launch in this
    /// call (its files in the host's page cache): only the first start differs, as every later
    /// start of either kind follows the previous start's launch and terminate.
    Warm,
    /// The app is in the background and is brought forward (after Home): no process starts.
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

    /// iOS: whether the app's process is stopped before the timed launch (cold and warm).
    pub fn stops_process(self) -> bool {
        self != Kind::Hot
    }

    /// iOS: whether the app is launched once, untimed, before the first timed start (warm and
    /// hot; cold's first start is the first launch of the app in the call).
    pub fn launches_first(self) -> bool {
        self != Kind::Cold
    }

    /// iOS: whether the timed launch must find the process it left running, as a hot start does:
    /// a new pid means the system ended the backgrounded app and the start was not hot.
    pub fn keeps_process(self) -> bool {
        self == Kind::Hot
    }
}

/// What FrontBoard says an app's scene shows, from its `scene content state changed:` lines.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SceneContent {
    /// The scene has nothing (the app went to the background or ended).
    NotReady,
    /// The scene is being shown and the app has not committed a frame to it yet.
    Preparing,
    /// The app committed its first frame to the scene.
    Ready,
}

/// The message FrontBoard logs on a scene content change.
const CONTENT_STATE: &str = "scene content state changed: ";

/// The `log stream` predicate for FrontBoard's content-state lines of `bundle`'s scenes: a few lines
/// a launch. `None` for a bundle id with characters a bundle id can't have (it goes into the
/// predicate's quotes).
pub fn ready_predicate(bundle: &str) -> Option<String> {
    let valid = !bundle.is_empty() && bundle.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'));
    valid.then(|| {
        format!(
            "subsystem == \"com.apple.FrontBoard\" AND eventMessage CONTAINS \"{CONTENT_STATE}\" AND eventMessage CONTAINS \"sceneID:{bundle}-\""
        )
    })
}

/// The arguments of the in-device `log` that streams [`ready_predicate`]'s lines as JSON lines.
pub fn ready_args(bundle: &str) -> Option<Vec<String>> {
    let predicate = ready_predicate(bundle)?;
    Some(["stream", "--style", "ndjson", "--predicate"].iter().map(|a| (*a).to_owned()).chain([predicate]).collect())
}

/// One `log stream --style ndjson` line as a content-state change of one of `bundle`'s scenes and its
/// `machTimestamp` (host continuous-clock ticks). Other lines (the stream's banner, another app's
/// scene: `sceneID:<bundle>-<name>`, so `a.b` never matches `a.b.c`) are `None`.
pub fn content_state(line: &str, bundle: &str) -> Option<(SceneContent, u64)> {
    let v: serde_json::Value = serde_json::from_str(line.trim()).ok()?;
    let message = v["eventMessage"].as_str()?;
    if !message.contains(&format!("sceneID:{bundle}-")) {
        return None;
    }
    let state = match message.split(CONTENT_STATE).nth(1)?.trim() {
        "notReady" => SceneContent::NotReady,
        "preparing" => SceneContent::Preparing,
        "ready" => SceneContent::Ready,
        _ => return None,
    };
    Some((state, v["machTimestamp"].as_u64()?))
}

/// When `bundle`'s scene became ready after a launch at `launched_s`, in seconds after the launch:
/// the first `Ready` in `lines` stamped at or after the launch (the clock is `seconds`, ticks to
/// seconds on the launch's clock). A `Ready` from before the launch is an earlier start's.
pub fn content_ready<'a>(
    lines: impl IntoIterator<Item = &'a str>,
    bundle: &str,
    launched_s: f64,
    seconds: impl Fn(u64) -> f64,
) -> Option<f64> {
    lines
        .into_iter()
        .filter_map(|line| content_state(line, bundle))
        .filter(|(state, _)| *state == SceneContent::Ready)
        .map(|(_, ticks)| seconds(ticks) - launched_s)
        .filter(|after| *after >= 0.0)
        .reduce(f64::min)
}

/// What `am start -W` reported for one start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AmStart {
    /// `COLD`, `WARM` or `HOT`; `None` on an Android version that prints no `LaunchState`.
    pub state: Option<String>,
    /// `TotalTime`: the start to the first frame, as the logcat `Displayed` line gives it. `None`
    /// when `am` saw no first frame, as for an activity brought back before it had stopped.
    pub total_ms: Option<u64>,
    /// `WaitTime`: that and the activity manager's own bookkeeping, as `am` waited for it.
    pub wait_ms: Option<u64>,
    /// `ThisTime`, on the versions that print it: the last activity's share.
    pub this_ms: Option<u64>,
}

/// The numbers in `am start -W`'s output. An `Error` line or a `Status` other than `ok` (`timeout`:
/// the activity never drew) is an error.
pub fn parse_am_start(out: &str) -> Result<AmStart, String> {
    let mut start = AmStart { state: None, total_ms: None, wait_ms: None, this_ms: None };
    for line in out.lines().map(str::trim) {
        if line.starts_with("Error") && !line.starts_with("Error type") {
            return Err(line.to_owned());
        }
        let Some((key, value)) = line.split_once(':') else { continue };
        let value = value.trim();
        match key {
            "LaunchState" => start.state = Some(value.to_owned()),
            "TotalTime" => start.total_ms = value.parse().ok(),
            "WaitTime" => start.wait_ms = value.parse().ok(),
            "ThisTime" => start.this_ms = value.parse().ok(),
            "Status" if value != "ok" => return Err(format!("`am start -W` status `{value}`")),
            _ => {}
        }
    }
    if start.state.is_none() && start.total_ms.is_none() && start.wait_ms.is_none() {
        return Err("`am start -W` printed no report of the start".into());
    }
    Ok(start)
}

/// How `startup_time` compiles the app first (`cmd package compile -m <mode> -f`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Compile {
    /// The methods its profile names, as a device compiles an installed app in time.
    SpeedProfile,
    /// Every method.
    Speed,
    /// Nothing compiled ahead: checked only, then interpreted and JIT compiled.
    Verify,
}

impl Compile {
    pub fn parse(s: &str) -> Result<Compile, String> {
        match s {
            "speed-profile" => Ok(Compile::SpeedProfile),
            "speed" => Ok(Compile::Speed),
            "verify" => Ok(Compile::Verify),
            other => Err(format!("`compile` is speed-profile, speed or verify, not `{other}`")),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Compile::SpeedProfile => "speed-profile",
            Compile::Speed => "speed",
            Compile::Verify => "verify",
        }
    }
}

/// What Android's `startup_time` does beside starting the app.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Extras {
    pub compile: Option<Compile>,
    /// Drop the guest's page cache before each cold start (root).
    pub drop_caches: bool,
    /// Read when the app called `reportFullyDrawn`, too.
    pub fully_drawn: bool,
}

/// The time in the last `Fully drawn <package>/<activity>: +1s234ms` line of `log`, which the
/// activity manager logs when the app calls `reportFullyDrawn`; `None` when it has none.
pub fn parse_fully_drawn(log: &str, package: &str) -> Option<u64> {
    log.lines().rev().find_map(|line| {
        let ours = line.split_once("Fully drawn ")?.1.strip_prefix(package)?.strip_prefix('/')?;
        duration_ms(ours.rsplit_once(": +")?.1)
    })
}

/// Android's `TimeUtils.formatDuration` text (`523ms`, `1s234ms`, `2m3s4ms`) in ms, whatever
/// follows it on the line.
fn duration_ms(text: &str) -> Option<u64> {
    let (mut total, mut rest, mut any) = (0u64, text, false);
    loop {
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        let Ok(n) = rest[..digits].parse::<u64>() else { break };
        rest = &rest[digits..];
        let (unit, scale) = [("ms", 1), ("s", 1_000), ("m", 60_000), ("h", 3_600_000)].into_iter().find(|(u, _)| rest.starts_with(u))?;
        total = total.checked_add(n.checked_mul(scale)?)?;
        (rest, any) = (&rest[unit.len()..], true);
    }
    any.then_some(total)
}

/// Whether an activity of `package` is still on its way out in `dumpsys activity activities`' output
/// (paused, stopping), or in front: a start now brings it back without a first frame to time.
/// Each `Hist` line names an activity, and the first `state=` after it is that activity's.
pub fn leaving(dump: &str, package: &str) -> bool {
    let mut ours = false;
    for line in dump.lines().map(str::trim) {
        if line.starts_with("* Hist") {
            ours = line.split_whitespace().any(|w| w.strip_prefix(package).is_some_and(|rest| rest.starts_with('/')));
        } else if let Some(state) = line.strip_prefix("state=").filter(|_| ours) {
            ours = false;
            if !matches!(state.split_whitespace().next(), Some("STOPPED" | "DESTROYED")) {
                return true;
            }
        }
    }
    false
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
    fn a_fully_drawn_line_gives_the_apps_own_time() {
        let log = "12-24 19:01:02.003  612  640 I ActivityTaskManager: Fully drawn com.example.app/.Main: +1s234ms\n\
                   12-24 19:01:03.003  612  640 I ActivityTaskManager: Fully drawn com.example.app.beta/.Main: +7ms\n";
        assert_eq!(parse_fully_drawn(log, "com.example.app"), Some(1234));
        assert_eq!(parse_fully_drawn(log, "com.example.app.beta"), Some(7));
        assert_eq!(parse_fully_drawn(log, "com.example"), None, "not a prefix of another package");
        let two = "Fully drawn a.b/.M: +900ms\nFully drawn a.b/.M: +2m3s4ms (total +5s)\n";
        assert_eq!(parse_fully_drawn(two, "a.b"), Some(123_004), "the last one, without what follows");
        for bad in ["Fully drawn a.b/.M: +", "Fully drawn a.b/.M: +12", "Fully drawn a.b/.M: +99999999999999999h", "Displayed a.b/.M: +5ms"]
        {
            assert_eq!(parse_fully_drawn(bad, "a.b"), None, "{bad}");
        }
    }

    #[test]
    fn a_compile_mode_has_automobiles_names() {
        for name in ["speed-profile", "speed", "verify"] {
            assert_eq!(Compile::parse(name).map(Compile::name), Ok(name));
        }
        assert!(Compile::parse("everything").expect_err("mode").contains("speed-profile, speed or verify"));
    }

    #[test]
    fn am_start_reports_are_read() {
        let cold = parse_am_start(COLD).expect("cold");
        assert_eq!((cold.state.as_deref(), cold.total_ms, cold.wait_ms, cold.this_ms), (Some("COLD"), Some(522), Some(522), None));
        assert_eq!(parse_am_start(HOT).expect("hot").total_ms, Some(12));
        let warm = parse_am_start(WARM_THIS).expect("warm");
        assert_eq!((warm.total_ms, warm.this_ms), (Some(431), Some(400)));
    }

    #[test]
    fn am_start_failures_are_errors() {
        let gone = "Starting: Intent { }\nError type 3\nError: Activity class {a/b} does not exist.\n";
        assert_eq!(parse_am_start(gone), Err("Error: Activity class {a/b} does not exist.".into()));
        let timeout = "Status: timeout\nLaunchState: UNKNOWN (0)\nActivity: a/.M\nWaitTime: 30000\nComplete\n";
        assert!(parse_am_start(timeout).expect_err("timeout").contains("timeout"));
        let fronted = "Warning: Activity not started, its current task has been brought to the front\nStatus: ok\nLaunchState: UNKNOWN (0)\nComplete\n";
        assert_eq!(parse_am_start(fronted).expect("no frame, not a failure").total_ms, None);
        assert!(parse_am_start("").is_err());
    }

    #[test]
    fn an_app_is_leaving_until_its_own_activities_have_stopped() {
        // API 36, `dumpsys activity activities` 0.3 s after Home, cut to the lines read.
        let dump = |state: &str| {
            format!(
                "      * Hist  #1: ActivityRecord{{9351670 u0 com.google.android.apps.nexuslauncher/.NexusLauncherActivity t6}}\n        state=RESUMED delayedResume=false finishing=false\n    * Hist  #0: ActivityRecord{{160501875 u0 com.google.android.dialer/.extensions.GoogleDialtactsActivity t62}}\n      state={state} delayedResume=false finishing=false\n      mOtherState=1\n      state=PAUSED\n"
            )
        };
        assert!(leaving(&dump("PAUSED"), "com.google.android.dialer") && leaving(&dump("STOPPING"), "com.google.android.dialer"));
        assert!(!leaving(&dump("STOPPED"), "com.google.android.dialer"));
        assert!(!leaving(&dump("PAUSED"), "com.google.android"), "a prefix is another app");
        assert!(!leaving("", "com.google.android.dialer"), "no activity is left after Back");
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

    /// A FrontBoard line as an iOS 27.2 simulator's `log stream --style ndjson` printed it (fields
    /// trimmed to the ones read and a few beside them), for `bundle`'s default scene.
    fn frontboard(bundle: &str, state: &str, ticks: u64) -> String {
        format!(
            r#"{{"messageType":"Default","eventType":"logEvent","formatString":"[%{{public}}@] scene content state changed: %{{public}}@","subsystem":"com.apple.FrontBoard","category":"Scene","machTimestamp":{ticks},"timestamp":"2026-12-09 20:07:11.945619-0600","processID":96489,"eventMessage":"[(FBSceneManager):sceneID:{bundle}-default] scene content state changed: {state}"}}"#
        )
    }

    #[test]
    fn frontboard_content_states_are_read_for_the_apps_scenes_only() {
        let app = "com.apple.Preferences";
        assert_eq!(content_state(&frontboard(app, "ready", 15974801149990), app), Some((SceneContent::Ready, 15974801149990)));
        assert_eq!(content_state(&frontboard(app, "preparing", 7), app), Some((SceneContent::Preparing, 7)));
        assert_eq!(content_state(&frontboard(app, "notReady", 7), app), Some((SceneContent::NotReady, 7)));
        assert_eq!(content_state(&frontboard("com.apple.Preferences.extension", "ready", 7), app), None, "another bundle");
        assert_eq!(content_state(&frontboard(app, "sideways", 7), app), None);
        assert_eq!(content_state("Filtering the log data using \"subsystem == ...\"", app), None, "the banner");
        let no_stamp = frontboard(app, "ready", 7).replace("\"machTimestamp\":7,", "");
        assert_eq!(content_state(&no_stamp, app), None);
    }

    #[test]
    fn the_ready_mark_is_the_first_one_after_the_launch() {
        let app = "a.b";
        // Ticks are milliseconds here; the launch is at 1.000 s.
        let lines = [
            frontboard(app, "ready", 900),
            frontboard(app, "notReady", 950),
            frontboard(app, "preparing", 1180),
            frontboard(app, "ready", 1234),
            frontboard(app, "ready", 1400),
        ];
        let seconds = |ticks: u64| ticks as f64 / 1000.0;
        let ready = content_ready(lines.iter().map(String::as_str), app, 1.0, seconds).expect("ready");
        assert!((ready - 0.234).abs() < 1e-9, "the earlier start's ready mark is not this one's: {ready}");
        assert_eq!(content_ready(lines[..3].iter().map(String::as_str), app, 1.0, seconds), None, "not ready yet");
    }

    #[test]
    fn the_ready_stream_quotes_only_a_bundle_id() {
        let args = ready_args("com.example.app-1_x").expect("args");
        assert_eq!(&args[..4], ["stream", "--style", "ndjson", "--predicate"]);
        assert!(args[4].contains(r#"eventMessage CONTAINS "sceneID:com.example.app-1_x-""#), "{}", args[4]);
        for bad in ["", "a\" OR 1", "a b", "a\\b"] {
            assert_eq!(ready_predicate(bad), None, "{bad}");
        }
    }

    #[test]
    fn each_ios_kind_prepares_its_own_start() {
        // Cold: nothing of the app launched in this call before the first timed start, and the
        // device is never rebooted: the app's process is ended and the start creates it.
        assert!(Kind::Cold.stops_process() && !Kind::Cold.launches_first() && !Kind::Cold.keeps_process());
        // Warm: the same start, after one untimed launch in this call.
        assert!(Kind::Warm.stops_process() && Kind::Warm.launches_first() && !Kind::Warm.keeps_process());
        assert!(!Kind::Hot.stops_process() && Kind::Hot.launches_first() && Kind::Hot.keeps_process());
    }

    #[test]
    fn a_launch_screen_held_longer_than_settle_is_read_as_the_content() {
        // The limit `settle_ms` exists for: 1.5 s of startup work behind the default 500 ms settle.
        let early = run(1, &[(140, 2), (2040, 3)], SETTLE, 4000).expect("found");
        assert_eq!(early.first_content, ms(140));
    }
}
