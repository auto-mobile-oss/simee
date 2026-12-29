//! An app's lifecycle (#2442), on both platforms: `app_state`, `wait_for_app_state`,
//! `background_app` and `crash_app`, each a [`Request`] run over a platform's [`Lifecycle`]
//! (Android's in `android_app_state.rs`, iOS's in `ios/app_state.rs`). What the calls do in
//! order, and what they answer, is here once; the states, the polling policy and the signals are
//! `sim_core::app_state`'s.

use std::time::Duration;

use serde_json::{Value, json};
use sim_core::app_state::{self as app, Clock, CrashSignal, Poll, State, Want};

use crate::params::{need_str, opt_bool};

/// The four methods.
pub(crate) const METHODS: [&str; 4] = ["app_state", "wait_for_app_state", "background_app", "crash_app"];

/// One read of an app: its state, its pid and whether its process is suspended (`None`: the read
/// didn't say).
pub(crate) type Read = (State, Option<i32>, Option<bool>);

/// What a platform does for these calls, for one app on one device; its clock is the host's
/// outside tests.
pub(crate) trait Lifecycle: Clock {
    /// One read of the app's state.
    fn read(&mut self) -> Result<Read, String>;
    /// The pid of the app's running process (`None`: not running), read without asking which app
    /// is in front: `crash_app` needs only a pid (#3188). A full [`Lifecycle::read`] by default.
    fn running_pid(&mut self) -> Result<Option<i32>, String> {
        let (state, pid, _) = self.read()?;
        Ok(pid.filter(|_| state.running()))
    }
    /// Presses Home.
    fn home(&mut self) -> Result<(), String>;
    /// Kills the app's process, now that it is in the background (Android: `am kill`; iOS: SIGKILL).
    fn kill_backgrounded(&mut self, pid: i32) -> Result<(), String>;
    /// Sends `signal` to the app's process `pid`.
    fn signal(&mut self, pid: i32, signal: CrashSignal) -> Result<(), String>;
    /// The crash report of the app's process `pid`, if the device has one yet: Android's DropBox
    /// report's text, iOS's `.ips` path on the host.
    fn report_of(&mut self, pid: i32) -> Result<Option<String>, String>;
    /// What [`Lifecycle::kill_backgrounded`] runs, for a note when the app outlived it.
    fn kill_name(&self) -> &'static str;
}

/// One call, its parameters checked before anything reaches the device.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Request {
    State,
    Wait(Want, Duration),
    Background { kill: bool },
    Crash(CrashSignal, Duration),
}

impl Request {
    pub(crate) fn parse(method: &str, p: &Value) -> Result<Request, String> {
        need_str(p, "bundle_id")?;
        Ok(match method {
            "app_state" => Request::State,
            "wait_for_app_state" => {
                Request::Wait(Want::parse(need_str(p, "state")?)?, app::timeout(p, "timeout_ms", app::WAIT_DEFAULT, app::WAIT_MAX)?)
            }
            "background_app" => Request::Background { kill: opt_bool(p, "kill")?.unwrap_or(false) },
            "crash_app" => Request::Crash(CrashSignal::parse(p)?, app::timeout(p, "timeout_ms", app::CRASH_WAIT, app::CRASH_MAX)?),
            other => return Err(format!("`{other}` isn't an app lifecycle method")),
        })
    }

    /// Runs the call for `bundle_id` over `l`.
    pub(crate) fn run(self, l: &mut impl Lifecycle, bundle_id: &str) -> Result<Value, String> {
        match self {
            Request::State => {
                let (state, pid, suspended) = l.read()?;
                Ok(app::answer(bundle_id, state, pid, suspended))
            }
            Request::Wait(want, limit) => {
                let ((state, pid, suspended), matched, waited) = poll(l, limit, |r| want.matches(r.0))?;
                let mut answer = app::answer(bundle_id, state, pid, suspended);
                answer["matched"] = json!(matched);
                answer["waited_ms"] = json!(waited.as_millis() as u64);
                Ok(answer)
            }
            Request::Background { kill } => background(l, bundle_id, kill),
            Request::Crash(signal, limit) => crash(l, bundle_id, signal, limit),
        }
    }
}

/// Reads every [`app::INTERVAL`] until `done` holds or `limit` has passed.
fn poll(l: &mut impl Lifecycle, limit: Duration, done: impl Fn(&Read) -> bool) -> Result<(Read, bool, Duration), String> {
    app::wait(l, Poll { limit, interval: app::INTERVAL }, |l| l.read(), done)
}

/// `background_app`: Home when the app is in front, then a wait for it to leave the front; with
/// `kill`, the platform's kill of a backgrounded app and a wait for its process to go. An app
/// that isn't running is an error; one already behind another gets no Home.
fn background(l: &mut impl Lifecycle, bundle_id: &str, kill: bool) -> Result<Value, String> {
    let started = l.now();
    let (before, pid, _) = l.read()?;
    if !before.running() {
        return Err(format!("{bundle_id} isn't running; launch it first"));
    }
    if before == State::Foreground {
        l.home()?;
    }
    let (mut last, backgrounded, _) = poll(l, app::BACKGROUND_WAIT, |r| Want::Background.matches(r.0))?;
    if !backgrounded {
        return Err(format!("{bundle_id} was still {} {} ms after Home", last.0.as_str(), app::BACKGROUND_WAIT.as_millis()));
    }
    if kill {
        let pid = last.1.or(pid).ok_or_else(|| format!("{bundle_id}'s process has a name of its own; `terminate` stops it"))?;
        l.kill_backgrounded(pid)?;
        last = poll(l, app::BACKGROUND_WAIT, |r| r.0 == State::Terminated)?.0;
    }
    let (state, now_pid, suspended) = last;
    let mut answer = app::answer(bundle_id, state, now_pid, suspended);
    answer["was"] = json!(before.as_str());
    answer["pressed_home"] = json!(before == State::Foreground);
    answer["killed"] = json!(kill && state == State::Terminated);
    answer["waited_ms"] = json!((l.now() - started).as_millis() as u64);
    if kill && state != State::Terminated {
        answer["note"] = json!(format!(
            "{bundle_id} was still running {} ms after {}; `terminate` stops it",
            app::BACKGROUND_WAIT.as_millis(),
            l.kill_name()
        ));
    }
    Ok(answer)
}

/// `crash_app`: `signal` to the app's process, a wait for it to go, then for the crash report
/// naming its pid, all within `limit`. An app that isn't running is an error; a report that
/// didn't come answers `report: null` with a note. Only pids are read until the end (#3188): an
/// app whose process is still there (or was started again) is read in full once, and answers
/// `state: "running"` when that read can't tell whether it is in front.
fn crash(l: &mut impl Lifecycle, bundle_id: &str, signal: CrashSignal, limit: Duration) -> Result<Value, String> {
    let started = l.now();
    let Some(pid) = l.running_pid()? else {
        return Err(format!("{bundle_id} isn't running; launch it first"));
    };
    l.signal(pid, signal)?;
    // A new process of the app (started again by the system) has another pid: the crashed one is gone.
    let gone = |now: &Option<i32>| now.is_none_or(|p| p != pid);
    let (now, crashed, _) = app::wait(l, Poll { limit, interval: app::INTERVAL }, |l| l.running_pid(), gone)?;
    let state = match now {
        None => State::Terminated.as_str(),
        Some(_) => l.read().map_or("running", |r| r.0.as_str()),
    };
    let left = limit.saturating_sub(l.now() - started);
    let (report, _, _) = app::wait(l, Poll { limit: left, interval: app::REPORT_INTERVAL }, |l| l.report_of(pid), Option::is_some)?;
    let mut answer = json!({
        "bundle_id": bundle_id,
        "pid": pid,
        "signal": signal.name(),
        "crashed": crashed,
        "state": state,
        "report": report,
        "waited_ms": (l.now() - started).as_millis() as u64,
    });
    if report.is_none() {
        answer["note"] =
            json!(format!("no crash report naming pid {pid} within {} ms; `crash_reports` lists what the device kept", limit.as_millis()));
    }
    Ok(answer)
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    /// A device whose app moves through scripted reads, on a clock that moves only when a wait sleeps.
    struct Fake {
        reads: Vec<Read>,
        at: usize,
        /// Whether a full read fails (iOS: the front app can't be told), pid reads still answering.
        front_fails: bool,
        log: Vec<String>,
        reports: Vec<Option<String>>,
        t0: Instant,
        elapsed: Duration,
    }

    impl Fake {
        fn new(reads: Vec<Read>) -> Fake {
            Fake { reads, at: 0, front_fails: false, log: Vec::new(), reports: Vec::new(), t0: Instant::now(), elapsed: Duration::ZERO }
        }
    }

    impl Lifecycle for Fake {
        fn read(&mut self) -> Result<Read, String> {
            let r = self.reads[self.at.min(self.reads.len() - 1)];
            self.at += 1;
            if self.front_fails && r.0.running() && r.2 != Some(true) {
                return Err("can't tell whether com.example.app is in front".into());
            }
            Ok(r)
        }
        fn running_pid(&mut self) -> Result<Option<i32>, String> {
            let r = self.reads[self.at.min(self.reads.len() - 1)];
            self.at += 1;
            Ok(r.1.filter(|_| r.0.running()))
        }
        fn home(&mut self) -> Result<(), String> {
            self.log.push("home".into());
            Ok(())
        }
        fn kill_backgrounded(&mut self, pid: i32) -> Result<(), String> {
            self.log.push(format!("kill {pid}"));
            Ok(())
        }
        fn signal(&mut self, pid: i32, signal: CrashSignal) -> Result<(), String> {
            self.log.push(format!("{} {pid}", signal.name()));
            Ok(())
        }
        fn report_of(&mut self, _: i32) -> Result<Option<String>, String> {
            Ok(if self.reports.is_empty() { None } else { self.reports.remove(0) })
        }
        fn kill_name(&self) -> &'static str {
            "`am kill`"
        }
    }

    impl Clock for Fake {
        fn sleep(&mut self, d: Duration) {
            self.elapsed += d;
        }
        fn now(&self) -> Instant {
            self.t0 + self.elapsed
        }
    }

    const FG: Read = (State::Foreground, Some(42), Some(false));
    const BG: Read = (State::Background, Some(42), Some(false));
    const SUS: Read = (State::Suspended, Some(42), Some(true));
    const GONE: Read = (State::Terminated, None, None);

    fn run(method: &str, p: Value, l: &mut Fake) -> Result<Value, String> {
        let mut p = p;
        p["bundle_id"] = json!("com.example.app");
        Request::parse(method, &p)?.run(l, "com.example.app")
    }

    #[test]
    fn parameters_are_checked_before_the_device() {
        let p = |v: Value| {
            let mut v = v;
            v["bundle_id"] = json!("a.b");
            v
        };
        assert_eq!(Request::parse("app_state", &p(json!({}))), Ok(Request::State));
        assert!(Request::parse("app_state", &json!({})).expect_err("bundle").contains("bundle_id"));
        assert_eq!(
            Request::parse("wait_for_app_state", &p(json!({"state": "background", "timeout_ms": 250}))),
            Ok(Request::Wait(Want::Background, Duration::from_millis(250)))
        );
        assert!(Request::parse("wait_for_app_state", &p(json!({}))).expect_err("no state").contains("state"));
        assert!(Request::parse("wait_for_app_state", &p(json!({"state": "asleep"}))).is_err());
        assert_eq!(Request::parse("background_app", &p(json!({"kill": true}))), Ok(Request::Background { kill: true }));
        assert!(Request::parse("background_app", &p(json!({"kill": "yes"}))).is_err());
        assert_eq!(Request::parse("crash_app", &p(json!({}))), Ok(Request::Crash(CrashSignal::Abrt, app::CRASH_WAIT)));
        assert!(Request::parse("crash_app", &p(json!({"signal": "KILL"}))).is_err());
    }

    #[test]
    fn app_state_answers_one_read() {
        let mut l = Fake::new(vec![SUS]);
        let got = run("app_state", json!({}), &mut l).expect("state");
        assert_eq!(got, json!({"bundle_id": "com.example.app", "state": "suspended", "running": true, "pid": 42, "suspended": true}));
    }

    #[test]
    fn a_wait_answers_when_the_state_comes_and_says_how_long() {
        let mut l = Fake::new(vec![FG, FG, BG]);
        let got = run("wait_for_app_state", json!({"state": "background"}), &mut l).expect("wait");
        assert_eq!((&got["state"], &got["matched"], &got["waited_ms"]), (&json!("background"), &json!(true), &json!(200)));
        // One that never comes answers the last read, unmatched, at the deadline.
        let mut l = Fake::new(vec![FG]);
        let got = run("wait_for_app_state", json!({"state": "terminated", "timeout_ms": 350}), &mut l).expect("wait");
        assert_eq!((&got["state"], &got["matched"], &got["waited_ms"]), (&json!("foreground"), &json!(false), &json!(350)));
    }

    #[test]
    fn background_presses_home_only_for_a_front_app_and_kills_once_it_is_behind() {
        let mut l = Fake::new(vec![FG, FG, SUS, GONE]);
        let got = run("background_app", json!({"kill": true}), &mut l).expect("background");
        assert_eq!(l.log, ["home", "kill 42"]);
        assert_eq!(
            (&got["state"], &got["was"], &got["pressed_home"], &got["killed"]),
            (&json!("terminated"), &json!("foreground"), &json!(true), &json!(true))
        );
        // Already behind another app: no Home, nothing killed without kill.
        let mut l = Fake::new(vec![BG]);
        let got = run("background_app", json!({}), &mut l).expect("background");
        assert!(l.log.is_empty(), "{:?}", l.log);
        assert_eq!((&got["state"], &got["pressed_home"], &got["killed"]), (&json!("background"), &json!(false), &json!(false)));
    }

    #[test]
    fn background_refuses_an_app_that_isnt_running_and_reports_one_that_stays_in_front() {
        let mut l = Fake::new(vec![GONE]);
        assert!(run("background_app", json!({}), &mut l).expect_err("not running").contains("isn't running"));
        assert!(l.log.is_empty());
        let mut l = Fake::new(vec![FG]);
        assert!(run("background_app", json!({}), &mut l).expect_err("stuck").contains("still foreground"));
    }

    #[test]
    fn a_kill_the_app_outlives_is_noted_not_claimed() {
        let mut l = Fake::new(vec![BG]);
        let got = run("background_app", json!({"kill": true}), &mut l).expect("background");
        assert_eq!((&got["killed"], &got["state"]), (&json!(false), &json!("background")));
        assert!(got["note"].as_str().expect("note").contains("`am kill`"));
    }

    #[test]
    fn crash_signals_the_pid_and_waits_for_its_report() {
        let mut l = Fake::new(vec![FG, FG, GONE]);
        l.reports = vec![None, None, Some("2026-12-09 10:00:02 data_app_native_crash com.example.app pid 42: signal 6".into())];
        let got = run("crash_app", json!({}), &mut l).expect("crash");
        assert_eq!(l.log, ["SIGABRT 42"]);
        assert_eq!(
            (&got["crashed"], &got["state"], &got["pid"], &got["signal"]),
            (&json!(true), &json!("terminated"), &json!(42), &json!("SIGABRT"))
        );
        assert!(got["report"].as_str().expect("report").contains("pid 42"));
        assert!(got.get("note").is_none());
    }

    #[test]
    fn a_restarted_app_still_counts_as_crashed_and_a_missing_report_is_noted() {
        let mut l = Fake::new(vec![BG, (State::Background, Some(77), Some(false))]);
        let got = run("crash_app", json!({"signal": "SEGV", "timeout_ms": 1000}), &mut l).expect("crash");
        assert_eq!(l.log, ["SIGSEGV 42"]);
        assert_eq!((&got["crashed"], &got["report"], &got["waited_ms"]), (&json!(true), &Value::Null, &json!(1000)));
        assert!(got["note"].as_str().expect("note").contains("pid 42"));
        let mut l = Fake::new(vec![GONE]);
        assert!(run("crash_app", json!({}), &mut l).expect_err("not running").contains("isn't running"));
    }

    #[test]
    fn crash_needs_no_front_read() {
        // Right after a launch, iOS can't always tell which app is in front: a crash still goes.
        let mut l = Fake::new(vec![FG, FG, GONE]);
        l.front_fails = true;
        l.reports = vec![None, Some("/host/DiagnosticReports/App-2026-12-11.ips".into())];
        assert!(l.read().is_err(), "a full read fails");
        l.at = 0;
        let got = run("crash_app", json!({}), &mut l).expect("crash");
        assert_eq!(l.log, ["SIGABRT 42"]);
        assert_eq!((&got["crashed"], &got["state"], &got["pid"]), (&json!(true), &json!("terminated"), &json!(42)));
        assert!(got["report"].as_str().is_some());
        // Started again under another pid: crashed, and running when the front can't be told.
        let mut l = Fake::new(vec![BG, (State::Background, Some(77), Some(false))]);
        l.front_fails = true;
        let got = run("crash_app", json!({"timeout_ms": 500}), &mut l).expect("crash");
        assert_eq!((&got["crashed"], &got["state"]), (&json!(true), &json!("running")));
        // A process that outlives the signal is not crashed, its state read in full when it can be.
        let mut l = Fake::new(vec![BG]);
        let got = run("crash_app", json!({"timeout_ms": 300}), &mut l).expect("crash");
        assert_eq!((&got["crashed"], &got["state"]), (&json!(false), &json!("background")));
    }
}
