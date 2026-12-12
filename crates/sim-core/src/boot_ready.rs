//! How far `boot` and `settle` wait on iOS (#2485): `ready: "booted"` (the default) answers once
//! the service reports the device booted and its display has a frame; `ready: "ui"` also waits
//! until SpringBoard's own screen can be read, which is what AutoMobile's `automationReady` level
//! assumes before its first observation. The native path reads it as `observe` does (the in-device
//! accessibility helper); the stock path waits for `simctl bootstatus` and a first `simctl io
//! screenshot`. This module holds the parameter, what a read must show, and the poll both paths
//! share; the device calls are `sim-api`'s.

use std::time::{Duration, Instant};

use serde_json::Value;
use sim_a11y::ios_ax::{Observation, SPRINGBOARD, WindowKind};
use sim_a11y::{A11yNode, Role};

use crate::idle::Clock;

/// How far a call waits.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Ready {
    /// The service says booted and the display has a frame.
    #[default]
    Booted,
    /// SpringBoard's screen can be read too.
    Ui,
}

impl Ready {
    pub const CHOICES: &'static str = "booted|ui";

    /// `ready` as given: absent or null is [`Ready::Booted`].
    pub fn parse(value: Option<&Value>) -> Result<Ready, String> {
        match value {
            None | Some(Value::Null) => Ok(Ready::Booted),
            Some(Value::String(s)) if s == "booted" => Ok(Ready::Booted),
            Some(Value::String(s)) if s == "ui" => Ok(Ready::Ui),
            Some(other) => Err(format!("ready must be one of {}, not {other}", Self::CHOICES)),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Ready::Booted => "booted",
            Ready::Ui => "ui",
        }
    }
}

/// What a read that counts as SpringBoard's screen showed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UiSeen {
    /// SpringBoard's windows read.
    pub windows: usize,
    /// Their buttons with a label (home screen and Dock icons, an alert's buttons).
    pub buttons: usize,
    /// The app in front, when its focused window was what read (SpringBoard behind it shows
    /// only its status bar).
    pub app: Option<String>,
}

/// Whether `o`, one read of the device's screen, shows SpringBoard readable: at least one of
/// SpringBoard's windows (its system windows, and its own alerts; not an app's) holds a labeled
/// button, something a tap can land on. The status bar's labels alone don't count: on iOS 27.2
/// they read before the home screen's icons do, and on 26.5 a tap sent before the icons read
/// didn't land while the first one after did (#2485). An app in front whose focused window holds
/// a labeled element counts too: SpringBoard is past its start, and its home screen isn't in the
/// tree while the app covers it. A window list with empty trees is a SpringBoard still starting.
/// The error says what was missing. A locked device shows labeled buttons of its own (flashlight,
/// camera) in SpringBoard's windows, so it reads as ready though home-screen taps won't land;
/// simulators don't boot locked, and a lock is out of this check's reach. System windows of
/// other processes that SpringBoard hosts (the widget renderer's) count as SpringBoard's.
pub fn springboard_readable(o: &Observation) -> Result<UiSeen, String> {
    let springboard: Vec<_> =
        o.windows.iter().filter(|w| w.kind == WindowKind::System || w.bundle_id.as_deref() == Some(SPRINGBOARD)).collect();
    let buttons: usize = springboard.iter().map(|w| labeled_buttons(&w.root)).sum();
    if buttons > 0 {
        return Ok(UiSeen { windows: springboard.len(), buttons, app: None });
    }
    // The focused window of an app, its own alert included (an `UIAlertController` is an Alert
    // window with the app's bundle id, and takes the focus from the app's other windows).
    let front =
        o.windows.iter().find(|w| matches!(w.kind, WindowKind::Application | WindowKind::Alert) && w.focused && labeled(&w.root) > 0);
    if let Some(w) = front {
        return Ok(UiSeen { windows: springboard.len(), buttons, app: Some(w.bundle_id.clone().unwrap_or_default()) });
    }
    let sb_error = o.errors.iter().find(|e| e.bundle_id.as_deref() == Some(SPRINGBOARD));
    Err(match (springboard.len(), sb_error) {
        (_, Some(e)) => format!("SpringBoard's read failed: {}", e.error),
        (0, None) => "no SpringBoard window yet".to_owned(),
        (n, None) => format!("SpringBoard's {n} window(s) hold no labeled button yet"),
    })
}

/// Elements in `node`'s subtree with a non-empty label.
fn labeled(node: &A11yNode) -> usize {
    usize::from(has_label(node)) + node.children.iter().map(labeled).sum::<usize>()
}

fn has_label(node: &A11yNode) -> bool {
    node.label.as_deref().is_some_and(|l| !l.trim().is_empty())
}

/// Buttons in `node`'s subtree with a non-empty label.
fn labeled_buttons(node: &A11yNode) -> usize {
    let counts = node.role == Role::Button && has_label(node);
    usize::from(counts) + node.children.iter().map(labeled_buttons).sum::<usize>()
}

/// A poll that answered: what the last read found, after how long, in how many reads.
#[derive(Clone, Debug, PartialEq)]
pub struct Polled<T> {
    pub value: T,
    pub waited: Duration,
    pub reads: u32,
}

/// What one read of a [`poll_until`] found when it isn't an answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Miss {
    /// Not yet: read again.
    Again(String),
    /// Reading can't work at all (the tool or helper is missing): stop now.
    Stop(String),
}

/// How a [`poll_until`] ended without an answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PollEnd {
    /// The time ran out; the message is [`not_ready`]'s.
    TimedOut(String),
    /// A read said [`Miss::Stop`]; nothing was read, so the deadline wasn't the problem.
    Stopped(String),
}

/// Reads `look` every `every` until it answers `Ok`, says [`Miss::Stop`], or `deadline` has
/// passed (at least one read, whatever the time left). A timeout names how long it waited, how
/// many reads, and the last read's reason. The deadline is checked between reads: one read can
/// run past it (starting the in-device helper, a `simctl` screenshot).
pub fn poll_until<T>(
    deadline: Instant,
    every: Duration,
    clock: &mut impl Clock,
    mut look: impl FnMut() -> Result<T, Miss>,
) -> Result<Polled<T>, PollEnd> {
    let start = clock.now();
    let mut reads = 0u32;
    loop {
        reads += 1;
        let why = match look() {
            Ok(value) => return Ok(Polled { value, waited: clock.now().saturating_duration_since(start), reads }),
            Err(Miss::Stop(why)) => return Err(PollEnd::Stopped(why)),
            Err(Miss::Again(why)) => why,
        };
        let now = clock.now();
        let waited = now.saturating_duration_since(start);
        if now >= deadline {
            return Err(PollEnd::TimedOut(not_ready(waited, reads, &why)));
        }
        clock.sleep(every.min(deadline - now));
    }
}

/// [`poll_until`] where every miss is "not yet", and `timeout` counts from now.
pub fn poll<T>(
    timeout: Duration,
    every: Duration,
    clock: &mut impl Clock,
    mut look: impl FnMut() -> Result<T, String>,
) -> Result<Polled<T>, String> {
    let deadline = clock.now() + timeout;
    poll_until(deadline, every, clock, || look().map_err(Miss::Again)).map_err(|end| match end {
        PollEnd::TimedOut(m) | PollEnd::Stopped(m) => m,
    })
}

/// The error of a poll that ran out of time.
pub fn not_ready(waited: Duration, reads: u32, why: &str) -> String {
    format!("the UI wasn't readable after {:.1} s ({reads} reads; last: {why})", waited.as_secs_f64())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use sim_a11y::ios_ax::{Reply, Screen, parse};

    fn observed(answer: Value) -> Observation {
        let screen = Screen { scale: 3.0, width_px: 1206, height_px: 2622 };
        match parse(answer.to_string().as_bytes(), screen).expect("parsed") {
            Reply::Observation(o) => o,
            Reply::Pong => panic!("pong"),
        }
    }

    fn springboard(tree: Value) -> Value {
        json!({"t": "observe", "v": 1, "processes": [{"pid": 77, "bundle": "com.apple.springboard", "role": "springboard", "tree": tree}]})
    }

    #[test]
    fn ready_parses_its_two_values_and_defaults_to_booted() {
        assert_eq!(Ready::parse(None), Ok(Ready::Booted));
        assert_eq!(Ready::parse(Some(&Value::Null)), Ok(Ready::Booted));
        assert_eq!(Ready::parse(Some(&json!("booted"))), Ok(Ready::Booted));
        assert_eq!(Ready::parse(Some(&json!("ui"))), Ok(Ready::Ui));
        assert!(Ready::parse(Some(&json!("UI"))).expect_err("case").contains("booted|ui"));
        assert!(Ready::parse(Some(&json!(true))).is_err());
        assert_eq!(Ready::Ui.as_str(), "ui");
    }

    #[test]
    fn a_home_screen_with_labeled_icons_is_readable() {
        // 9: XCUIElementTypeButton, as the helper reports an icon.
        let home = springboard(json!({"children": [{"class": "SBHomeScreenWindow", "frame": [0, 0, 402, 874], "children": [
            {"label": "Settings", "type": 9, "frame": [20, 100, 60, 60]},
            {"label": "Safari", "type": 9, "frame": [100, 100, 60, 60]},
            {"label": "  ", "type": 9}
        ]}]}));
        assert_eq!(springboard_readable(&observed(home)), Ok(UiSeen { windows: 1, buttons: 2, app: None }));
    }

    #[test]
    fn the_status_bar_alone_is_not_readable_yet() {
        // 48: XCUIElementTypeStaticText. The clock, signal and battery read before the icons.
        let bar = springboard(json!({"children": [{"class": "UIStatusBarWindow", "children": [
            {"label": "10:58 PM", "type": 48}, {"label": "Wi-Fi"}, {"label": "100% battery power"}
        ]}]}));
        assert!(springboard_readable(&observed(bar)).expect_err("status bar").contains("no labeled button"));
    }

    #[test]
    fn an_empty_or_failed_springboard_is_not_readable_yet() {
        let none = json!({"t": "observe", "v": 1, "processes": []});
        assert_eq!(springboard_readable(&observed(none)), Err("no SpringBoard window yet".into()));
        let empty = springboard(json!({"children": [{"class": "SBHomeScreenWindow", "children": [{"class": "UIView"}]}]}));
        assert!(springboard_readable(&observed(empty)).expect_err("empty").contains("no labeled button"));
        let failed = json!({"t": "observe", "v": 1, "processes": [
            {"pid": 77, "bundle": "com.apple.springboard", "role": "springboard", "error": "AX not ready"}]});
        assert_eq!(springboard_readable(&observed(failed)), Err("SpringBoard's read failed: AX not ready".into()));
    }

    #[test]
    fn an_app_in_front_over_the_status_bar_is_readable() {
        // The first app on screen takes the focus (`sim_a11y::ios_ax`'s `focus`).
        let front = json!({"t": "observe", "v": 1, "processes": [
            {"pid": 77, "bundle": "com.apple.springboard", "role": "springboard",
             "tree": {"children": [{"class": "UIStatusBarWindow", "children": [{"label": "11:29 PM", "type": 48}]}]}},
            {"pid": 90, "bundle": "com.apple.Preferences", "role": "app",
             "tree": {"children": [{"class": "UIWindow", "children": [{"label": "Accessibility"}]}]}}]});
        assert_eq!(springboard_readable(&observed(front)).map(|s| s.app), Ok(Some("com.apple.Preferences".into())));
    }

    #[test]
    fn an_apps_window_with_nothing_labeled_is_not_readable() {
        let app = json!({"t": "observe", "v": 1, "processes": [{"pid": 90, "bundle": "com.example.app", "role": "app",
            "tree": {"children": [{"class": "UIWindow", "children": [{"class": "UIView"}]}]}}]});
        assert_eq!(springboard_readable(&observed(app)), Err("no SpringBoard window yet".into()));
    }

    /// A test clock that moves only when slept on.
    struct Fake {
        at: Instant,
        slept: Vec<Duration>,
    }

    impl Clock for Fake {
        fn now(&self) -> Instant {
            self.at
        }
        fn sleep(&mut self, d: Duration) {
            self.at += d;
            self.slept.push(d);
        }
    }

    #[test]
    fn poll_answers_on_the_first_good_read_with_its_wait_and_count() {
        let mut clock = Fake { at: Instant::now(), slept: Vec::new() };
        let mut n = 0;
        let got = poll(Duration::from_secs(5), Duration::from_millis(250), &mut clock, || {
            n += 1;
            if n < 3 { Err(format!("read {n}")) } else { Ok(n) }
        });
        assert_eq!(got, Ok(Polled { value: 3, waited: Duration::from_millis(500), reads: 3 }));
    }

    #[test]
    fn poll_gives_up_at_its_timeout_naming_the_last_reason() {
        let mut clock = Fake { at: Instant::now(), slept: Vec::new() };
        let e = poll::<()>(Duration::from_millis(600), Duration::from_millis(250), &mut clock, || Err("no SpringBoard window yet".into()))
            .expect_err("timed out");
        assert_eq!(e, "the UI wasn't readable after 0.6 s (4 reads; last: no SpringBoard window yet)");
        // The last sleep is cut to the deadline, not a whole period past it.
        assert_eq!(clock.slept, [Duration::from_millis(250), Duration::from_millis(250), Duration::from_millis(100)]);
    }

    #[test]
    fn poll_until_stops_at_once_on_a_stop_and_times_out_at_the_deadline_not_after() {
        let mut clock = Fake { at: Instant::now(), slept: Vec::new() };
        let deadline = clock.at + Duration::from_millis(600);
        let mut n = 0;
        let end = poll_until::<()>(deadline, Duration::from_millis(250), &mut clock, || {
            n += 1;
            Err(if n == 2 { Miss::Stop("no helper".into()) } else { Miss::Again("x".into()) })
        });
        assert_eq!(end, Err(PollEnd::Stopped("no helper".into())));
        assert_eq!(n, 2);
        let mut clock = Fake { at: Instant::now(), slept: Vec::new() };
        let deadline = clock.at + Duration::from_millis(600);
        let end = poll_until::<()>(deadline, Duration::from_millis(250), &mut clock, || Err(Miss::Again("x".into())));
        assert!(matches!(end, Err(PollEnd::TimedOut(m)) if m.contains("0.6 s")));
        assert_eq!(clock.at, deadline);
    }

    #[test]
    fn an_apps_own_alert_and_a_widget_window_are_readable() {
        // An app's `UIAlertController`: an Alert window of the app, focused, over a bare status bar.
        let alert = json!({"t": "observe", "v": 1, "processes": [
            {"pid": 77, "bundle": "com.apple.springboard", "role": "springboard",
             "tree": {"children": [{"class": "UIStatusBarWindow", "children": [{"label": "11:29 PM", "type": 48}]}]}},
            {"pid": 90, "bundle": "com.example.app", "role": "app",
             "tree": {"children": [{"class": "_UIAlertControllerShimPresenterWindow", "children": [{"label": "OK", "type": 9}]}]}}]});
        let seen = springboard_readable(&observed(alert)).expect("alert");
        assert_eq!(seen.app, Some("com.example.app".into()));
        // The widget renderer's windows are System kind: a labeled button counts as SpringBoard's.
        let widget = json!({"t": "observe", "v": 1, "processes": [
            {"pid": 80, "bundle": "com.apple.chrono.WidgetRenderer", "role": "app",
             "tree": {"children": [{"class": "UIWindow", "children": [{"label": "Add", "type": 9}]}]}}]});
        assert!(springboard_readable(&observed(widget)).is_ok());
    }

    #[test]
    fn poll_reads_once_even_with_no_time_left() {
        let mut clock = Fake { at: Instant::now(), slept: Vec::new() };
        assert_eq!(poll(Duration::ZERO, Duration::from_millis(250), &mut clock, || Ok(1)).map(|p| p.reads), Ok(1));
        assert!(poll::<()>(Duration::ZERO, Duration::from_millis(250), &mut clock, || Err("x".into())).is_err());
    }
}
