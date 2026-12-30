//! `plan_run`'s tests: a fake method table where `tap` succeeds and `observe` answers one frame.

use super::*;

const FRAME: &str = r#"{"wire": 1, "frame": "observe", "platform": "android", "epoch": "e", "seq": 1, "device_uptime_ms": 1, "source": "uiautomation", "read_ms": 1,
    "displays": [{"id": 0, "width": 1000, "height": 2000, "scale": 1.0, "rotation": 0}], "windows": [
    {"id": 1, "kind": "app", "bounds": {"x": 0, "y": 0, "width": 1000, "height": 2000}, "display": 0, "layer": 0, "active": true, "focused": true, "pip": false, "hash": "h",
     "root": {"key": "r", "role": "group", "bounds": {"x": 0, "y": 0, "width": 1000, "height": 2000}, "children": [
        {"key": "a", "role": "button", "label": "Settings", "bounds": {"x": 100, "y": 200, "width": 200, "height": 100}, "children": []},
        {"key": "b", "role": "list", "identifier": "list", "bounds": {"x": 0, "y": 1000, "width": 600, "height": 900}, "children": []}]}}]}"#;

#[derive(Default)]
pub(super) struct Fake {
    calls: Vec<(String, Value)>,
    /// Cancel this run when `tap` is called.
    cancel_on_tap: Option<String>,
    fail_tap: bool,
    /// What `observe` answers, when a test needs another screen than [`FRAME`].
    frame: Option<String>,
    /// How many reads answer `frame`; every one when unset.
    frame_reads: Option<usize>,
    /// Cancel this run through another process's file on the Nth `observe`.
    file_cancel_on_observe: Option<(String, PathBuf, usize)>,
    observes: usize,
    /// What each `observe` saw of the start bound (`waitFor` sets one): its remaining time.
    bounds: Vec<Option<Duration>>,
    /// An `observe` whose start bound reads canceled fails, as a UI server start that gave way does.
    fail_observe_when_canceled: bool,
    /// The first N taps fail with "tap refused".
    tap_failures: usize,
    /// `tap` number `.3` (from 1) cancels the run through the file in `.1` (run `.0`) and, as one
    /// whose own read gave way to the cancel, fails with `.2`.
    tap_cancels: Option<(String, PathBuf, String, usize)>,
    /// What `tap` saw of the start bound: its remaining time, when it ran under one.
    tap_bounds: Vec<Option<Duration>>,
}

impl Dispatch for Fake {
    fn call(&mut self, method: &str, args: &Value) -> Result<Value, String> {
        self.calls.push((method.to_owned(), args.clone()));
        match method {
            "tap" if self.fail_tap => Err("tap refused".into()),
            "tap" if self.calls.iter().filter(|(m, _)| m == "tap").count() <= self.tap_failures => Err("tap refused".into()),
            "tap" if self.tap_cancels.as_ref().is_some_and(|c| self.calls.iter().filter(|(m, _)| m == "tap").count() == c.3) => {
                let bound = sim_android::ui::start_bound();
                self.tap_bounds.push(bound.as_ref().map(|b| b.deadline.saturating_duration_since(std::time::Instant::now())));
                let (run, state, error, _) = self.tap_cancels.clone().expect("checked");
                cancel_as(&Some(state), &json!({"run": run}), std::process::id() + 1).expect("cancel from another process");
                if bound.is_some_and(|b| (b.canceled)()) {
                    return Err(error);
                }
                Ok(json!({"ok": true}))
            }
            "tap" => {
                if let Some(run) = &self.cancel_on_tap {
                    cancel(&None, &json!({"run": run})).expect("cancel while running");
                }
                Ok(json!({"ok": true}))
            }
            "observe" => {
                self.observes += 1;
                let bound = sim_android::ui::start_bound();
                self.bounds.push(bound.as_ref().map(|b| b.deadline.saturating_duration_since(std::time::Instant::now())));
                if let Some((run, state, n)) = &self.file_cancel_on_observe
                    && self.observes == *n
                {
                    let me = std::process::id() + 1;
                    cancel_as(&Some(state.clone()), &json!({"run": run}), me).expect("cancel from another process");
                }
                if self.fail_observe_when_canceled && bound.is_some_and(|b| (b.canceled)()) {
                    return Err("canceled while the UI server was starting".into());
                }
                let shown = self.frame.as_deref().filter(|_| self.frame_reads.is_none_or(|n| self.observes <= n));
                Ok(serde_json::from_str(shown.unwrap_or(FRAME)).expect("frame"))
            }
            "screenshot" => match args["path"].as_str() {
                Some(path) => std::fs::write(path, b"png").map(|()| json!({"path": path})).map_err(|e| e.to_string()),
                None => Err("fake: screenshot without a path".into()),
            },
            "unused_observe" => Ok(serde_json::from_str(FRAME).expect("frame")),
            "button" | "swipe" | "scroll" | "highlight" | "vehicle" => Ok(json!({})),
            other => Err(format!("fake: no method {other}")),
        }
    }

    fn platform(&mut self) -> Option<PlanPlatform> {
        Some(PlanPlatform::Android)
    }
}

impl Fake {
    /// Shows [`FRAME`] with `label` on its button.
    pub(super) fn show(&mut self, label: &str) {
        self.frame = Some(FRAME.replace("Settings", label));
    }

    /// The same for the first `n` reads; [`FRAME`] after them.
    pub(super) fn show_until(&mut self, label: &str, n: usize) {
        self.show(label);
        self.frame_reads = Some(n);
    }

    pub(super) fn called(&self, method: &str) -> bool {
        self.calls.iter().any(|(m, _)| m == method)
    }
}

fn request(run: &str, yaml: &str) -> Request {
    parse_request(&json!({"plan": yaml, "run": run})).expect("request")
}

fn go(f: &mut Fake, state: &Path, run: &str, yaml: &str) -> Value {
    execute(f, state, None, "A1", &json!({"device": "A1"}), None, request(run, yaml)).expect("run")
}

pub(super) fn dir(tag: &str) -> crate::PrivateStateDir {
    crate::private_state_dir(tag).expect("state dir")
}

const TWO: &str = "name: two\nsteps:\n  - tool: pressButton\n    button: home\n  - tool: tapOn\n    text: Settings\n";

#[test]
fn plan_run_two_steps_pass_with_timings_and_the_device_on_every_call() {
    let d = dir("plan-pass");
    let mut f = Fake::default();
    let rec = go(&mut f, d.path(), "pass_run", TWO);
    assert_eq!(rec["status"], "passed", "{rec}");
    let steps = rec["steps"].as_array().expect("steps");
    assert_eq!(steps.len(), 2);
    assert!(steps.iter().all(|s| s["status"] == "passed" && s["duration_ms"].is_u64() && s["attempts"] == 1));
    // The tapOn resolved against the frame to the center of "Settings".
    let tap = f.calls.iter().find(|(m, _)| m == "tap").expect("tap").1.clone();
    assert_eq!((tap["x"].as_i64(), tap["y"].as_i64(), tap["device"].as_str()), (Some(200), Some(250), Some("A1")));
    // plan_status answers the same record, from memory and, for a new process, from the file.
    let again = status(&Some(d.path().to_owned()), &json!({"run": "pass_run"})).expect("status");
    assert_eq!(again, rec);
    let file = read_file(&Some(d.path().to_owned()), "pass_run").expect("read").expect("file");
    assert_eq!(file, rec);
}

#[test]
fn plan_run_a_failing_expect_fails_and_saves_an_observe_capture() {
    let d = dir("plan-fail");
    let yaml =
        "name: f\nsteps:\n  - tool: observe\n    expect:\n      contains: nothing like this\n  - tool: pressButton\n    button: home\n";
    let mut f = Fake::default();
    let rec = go(&mut f, d.path(), "fail_run", yaml);
    assert_eq!(rec["status"], "failed", "{rec}");
    assert_eq!(rec["steps"].as_array().map(Vec::len), Some(1), "the run stops at the failed step");
    assert!(rec["error"].as_str().is_some_and(|e| e.contains("contain")));
    let file = rec["steps"][0]["capture_file"].as_str().expect("capture file");
    let saved: Value =
        serde_json::from_slice(&std::fs::read(plans_dir(d.path()).join("fail_run").join(file)).expect("capture")).expect("json");
    assert_eq!(saved["displays"][0]["width"], 1000);
}

#[test]
fn plan_run_screenshots_never_captures_nothing() {
    let d = dir("plan-never");
    let mut f = Fake { fail_tap: true, ..Fake::default() };
    let req = parse_request(&json!({"plan": TWO, "run": "never_run", "screenshots": "never"})).expect("request");
    let rec = execute(&mut f, d.path(), None, "A1", &json!({"device": "A1"}), None, req).expect("run");
    assert_eq!(rec["status"], "failed");
    assert!(rec["steps"][1].get("capture_file").is_none());
    assert_eq!(f.calls.iter().filter(|(m, _)| m == "observe").count(), 1, "only the tapOn's lookup");
}

#[test]
fn plan_cancel_during_step_one_ends_canceled_after_it() {
    let d = dir("plan-cancel");
    let yaml = "name: c\nsteps:\n  - tool: tapOn\n    text: Settings\n  - tool: pressButton\n    button: home\n";
    let mut f = Fake { cancel_on_tap: Some("cancel_run".into()), ..Fake::default() };
    let rec = go(&mut f, d.path(), "cancel_run", yaml);
    assert_eq!(rec["status"], "canceled", "{rec}");
    assert_eq!(rec["steps"].as_array().map(Vec::len), Some(1));
    // The tap went out, but the step was cut: a canceled step never reads as passed, and says so.
    assert_eq!(rec["steps"][0]["status"], "interrupted", "{rec}");
    assert!(rec["steps"][0]["error"].as_str().is_some_and(|e| e.contains("already sent")), "{rec}");
    assert!(!f.calls.iter().any(|(m, _)| m == "button"));
    // Finished: a cancel is refused, saying what it ended as.
    let e = cancel(&Some(d.path().to_owned()), &json!({"run": "cancel_run"})).expect_err("not running");
    assert!(e.contains("not running") && e.contains("canceled"), "{e}");
}

#[test]
fn plan_status_on_an_unknown_run_is_refused() {
    let d = dir("plan-unknown");
    let e = status(&Some(d.path().to_owned()), &json!({"run": "never_was"})).expect_err("unknown");
    assert!(e.contains("no run `never_was`"), "{e}");
    assert!(cancel(&Some(d.path().to_owned()), &json!({"run": "never_was"})).is_err());
    assert!(status(&Some(d.path().to_owned()), &json!({"run": "../etc"})).is_err(), "a run is not a path");
    assert!(status(&Some(d.path().to_owned()), &json!({})).is_err());
}

#[test]
fn plan_status_reads_a_record_file_without_a_live_run_as_interrupted() {
    let d = dir("plan-gone");
    // A process that is gone: no host has a pid this high.
    let rec = json!({"run": "gone_run", "status": "running", "pid": 2147483646, "started_ms": 1});
    write_atomic(&record_path(d.path(), "gone_run"), rec.to_string().as_bytes()).expect("write");
    let got = status(&Some(d.path().to_owned()), &json!({"run": "gone_run"})).expect("status");
    assert_eq!(got["status"], "interrupted");
    assert!(got["error"].as_str().is_some_and(|e| e.contains("never resumed")));
    // Never resumed: asking again, or cancelling, changes nothing.
    assert!(cancel(&Some(d.path().to_owned()), &json!({"run": "gone_run"})).is_err());
}

#[test]
fn plan_run_an_unmatched_selector_fails_the_step_and_names_it() {
    let d = dir("plan-nomatch");
    let yaml = "name: n\nsteps:\n  - tool: tapOn\n    text: Missing\n";
    let rec = go(&mut Fake::default(), d.path(), "nomatch_run", yaml);
    assert_eq!(rec["status"], "failed");
    let e = rec["steps"][0]["error"].as_str().expect("error");
    assert!(e.contains("no element matches") && e.contains("Missing"), "{e}");
}

#[test]
fn plan_run_wait_for_polls_until_the_timeout_and_a_swipe_fills_its_geometry() {
    let d = dir("plan-wait");
    let yaml = "name: w\nsteps:\n  - tool: observe\n    waitFor:\n      text: Settings\n      timeout: 1000\n  - tool: swipeOnScreen\n    direction: up\n";
    let mut f = Fake::default();
    let rec = go(&mut f, d.path(), "wait_run", yaml);
    assert_eq!(rec["status"], "passed", "{rec}");
    let swipe = f.calls.iter().find(|(m, _)| m == "swipe").expect("swipe").1.clone();
    assert_eq!(
        (swipe["x1"].as_i64(), swipe["y1"].as_i64(), swipe["x2"].as_i64(), swipe["y2"].as_i64()),
        (Some(500), Some(1800), Some(500), Some(200))
    );

    let miss = "name: w\nsteps:\n  - tool: observe\n    waitFor:\n      text: Nope\n      timeout: 300\n";
    let rec = go(&mut Fake::default(), d.path(), "wait_miss", miss);
    assert_eq!(rec["status"], "failed");
    assert!(rec["steps"][0]["error"].as_str().is_some_and(|e| e.contains("Nope") && e.contains("300 ms")));
}

#[test]
fn plan_run_refuses_a_second_run_with_a_name_in_use_and_bad_requests() {
    let d = dir("plan-dup");
    go(&mut Fake::default(), d.path(), "dup_run", TWO);
    let e = execute(&mut Fake::default(), d.path(), None, "A1", &json!({}), None, request("dup_run", TWO)).expect_err("duplicate");
    assert!(e.contains("exists"), "{e}");
    assert!(parse_request(&json!({"run": "x"})).is_err());
    assert!(parse_request(&json!({"plan": TWO, "run": "Bad-Name"})).is_err());
    assert!(parse_request(&json!({"plan": TWO, "screenshots": "always"})).is_err());
    assert!(parse_request(&json!({"plan": "/nonexistent/plan.yaml"})).is_err());
}

#[test]
fn plan_run_records_each_steps_duration_as_one_series_and_keeps_typed_text_out() {
    let d = dir("plan-perf");
    let store = Store::new(d.path().join("perf"));
    let yaml = "name: p\nsteps:\n  - tool: pressButton\n    button: home\n  - tool: pressButton\n    button: back\n";
    let rec = execute(&mut Fake::default(), d.path(), Some(&store), "A1", &json!({}), None, request("perf_run", yaml)).expect("run");
    assert_eq!(rec["status"], "passed");
    let metrics = store.metrics("A1").expect("metrics");
    assert!(metrics.contains_key("plan.perf_run.step_ms"), "{:?}", metrics.keys().collect::<Vec<_>>());
}

/// A clock that only counts: a poll's sleep costs nothing.
#[derive(Default)]
struct Ticks(u64, u64);

impl Clock for Ticks {
    fn now_ms(&mut self) -> u64 {
        self.0
    }

    fn sleep_ms(&mut self, ms: u64) {
        self.0 += ms;
        self.1 += 1;
    }
}

const LONG_WAIT: &str = "name: l\nsteps:\n  - tool: observe\n    waitFor:\n      text: NeverThere\n      timeout: 15000\n  - tool: pressButton\n    button: home\n";

#[test]
fn plan_cancel_from_another_process_stops_a_wait_for_and_ends_canceled() {
    let d = dir("plan-cancel-file");
    // The run's own pid is "another process" to the canceler: the fake cancels as pid + 1.
    let mut f = Fake { file_cancel_on_observe: Some(("file_run".into(), d.path().to_owned(), 3)), ..Fake::default() };
    let mut clock = Ticks::default();
    let rec =
        execute_on(&mut f, d.path(), None, "A1", &json!({"device": "A1"}), None, request("file_run", LONG_WAIT), &mut clock).expect("run");
    assert_eq!(rec["status"], "canceled", "{rec}");
    assert!(rec.get("error").is_none_or(Value::is_null), "{rec}");
    assert_eq!(clock.1, 3, "the cancel left during the third poll stops the fourth, not the 15 s timeout");
    assert!(!f.calls.iter().any(|(m, _)| m == "button"), "no step after the cancel");
    assert!(!cancel_path(d.path(), "file_run").exists(), "the request is removed with the final record");
}

#[test]
fn plan_run_removes_a_cancel_file_when_the_run_ends() {
    let d = dir("plan-cancel-late");
    let run = "late_run";
    let yaml = "name: p\nsteps:\n  - tool: pressButton\n    button: home\n";
    write_atomic(&cancel_path(d.path(), run), b"cancel").expect("write");
    // A request already there ends the run canceled; the file goes with the final record.
    let rec = go(&mut Fake::default(), d.path(), run, yaml);
    assert_ne!(rec["status"], "running");
    assert!(!cancel_path(d.path(), run).exists());
}

#[test]
fn plan_cancel_that_loses_the_race_with_the_run_ending_says_it_finished_and_leaves_no_file() {
    let d = dir("plan-cancel-race");
    let run = "race_run";
    let known = json!({"run": run, "status": "running", "pid": 7, "started_ms": 1});
    write_atomic(&record_path(d.path(), run), known.to_string().as_bytes()).expect("write");
    // The run ends after the cancel file is written and before the record is read again.
    let e = leave_cancel(d.path(), run, &known, || {
        let done = json!({"run": run, "status": "passed", "pid": 7, "started_ms": 1});
        write_atomic(&record_path(d.path(), run), done.to_string().as_bytes()).expect("finish");
    })
    .expect_err("finished");
    assert!(e.contains("already finished (passed)"), "{e}");
    assert!(!cancel_path(d.path(), run).exists());
    // Still running at the re-read: the request stands.
    write_atomic(&record_path(d.path(), "other_run"), known.to_string().as_bytes()).expect("write");
    let ok = leave_cancel(d.path(), "other_run", &known, || {}).expect("still running");
    assert_eq!(ok["canceled"], true);
    assert!(cancel_path(d.path(), "other_run").exists());
}
#[test]
fn plan_cancel_file_between_steps_ends_the_run_before_the_next_step() {
    let d = dir("plan-cancel-between");
    let yaml = "name: c\nsteps:\n  - tool: tapOn\n    text: Settings\n  - tool: pressButton\n    button: home\n";
    let run = "between_run";
    // The first step's tap leaves the file, as a second process would.
    struct Leaver(Fake, PathBuf);
    impl Dispatch for Leaver {
        fn call(&mut self, method: &str, args: &Value) -> Result<Value, String> {
            if method == "tap" {
                write_atomic(&self.1, b"cancel")?;
            }
            self.0.call(method, args)
        }

        fn platform(&mut self) -> Option<PlanPlatform> {
            self.0.platform()
        }
    }
    let mut l = Leaver(Fake::default(), cancel_path(d.path(), run));
    let rec = execute(&mut l, d.path(), None, "A1", &json!({"device": "A1"}), None, request(run, yaml)).expect("run");
    assert_eq!(rec["status"], "canceled", "{rec}");
    assert_eq!(rec["steps"].as_array().map(Vec::len), Some(1));
}

#[test]
fn plan_cancel_refuses_a_run_whose_process_is_gone_without_contradicting_itself() {
    let d = dir("plan-cancel-gone");
    let rec = json!({"run": "dead_run", "status": "running", "pid": 2147483646, "started_ms": 1});
    write_atomic(&record_path(d.path(), "dead_run"), rec.to_string().as_bytes()).expect("write");
    let e = cancel(&Some(d.path().to_owned()), &json!({"run": "dead_run"})).expect_err("gone");
    assert!(e.contains("not running (interrupted)"), "{e}");
    assert!(!e.contains("(running)"), "{e}");
    assert!(!cancel_path(d.path(), "dead_run").exists());
}

#[test]
fn plan_run_reports_each_expectation_and_an_expected_failure() {
    let d = dir("plan-expect");
    let yaml = "name: e\nsteps:\n  - tool: tapOn\n    text: Settings\n    expectations:\n      - type: elementVisible\n        selector:\n          text: Settings\n";
    let rec = go(&mut Fake::default(), d.path(), "expect_ok", yaml);
    assert_eq!(rec["status"], "passed", "{rec}");
    assert_eq!(rec["steps"][0]["expectations"], json!([{"label": "elementVisible text=\"Settings\"", "passed": true}]));
    assert!(rec["steps"][0].get("expected_failure").is_none());

    let miss = yaml.replace("          text: Settings\n", "          text: Nope\n");
    let miss = format!("{miss}        timeoutMs: 200\n");
    let rec = go(&mut Fake::default(), d.path(), "expect_miss", &miss);
    assert_eq!(rec["status"], "failed", "{rec}");
    assert_eq!(rec["steps"][0]["expectations"][0]["passed"], false);
    assert!(rec["steps"][0]["expectations"][0]["error"].as_str().is_some_and(|e| e.contains("Nope")));

    let fail = "name: f\nsteps:\n  - tool: tapOn\n    text: Settings\n    expectation: fail\n";
    let mut f = Fake { fail_tap: true, ..Fake::default() };
    let rec = go(&mut f, d.path(), "expect_fail", fail);
    assert_eq!(rec["status"], "passed", "{rec}");
    assert_eq!(rec["steps"][0]["status"], "passed");
    assert_eq!(rec["steps"][0]["expected_failure"], true);
    assert!(rec["steps"][0]["error"].as_str().is_some_and(|e| e.contains("tap refused")));
}

#[test]
fn plan_run_highlight_fills_the_shape_bounds_from_the_element_and_vehicle_sets_run_in_order() {
    let d = dir("plan-highlight");
    let yaml = "name: h\nsteps:\n  - tool: highlight\n    text: Settings\n  - tool: setDeviceState\n    deviceCondition:\n      vehicle:\n        motion: parked\n";
    let mut f = Fake::default();
    let rec = go(&mut f, d.path(), "highlight_run", yaml);
    assert_eq!(rec["status"], "passed", "{rec}");
    assert_eq!(
        f.calls.iter().find(|(m, _)| m == "highlight").expect("highlight").1["shapes"],
        json!([{"type": "hand_drawn_circle", "bounds": {"x": 100, "y": 200, "width": 200, "height": 100}}])
    );
    let props: Vec<_> =
        f.calls.iter().filter(|(m, _)| m == "vehicle").map(|(_, a)| a["property"].as_str().expect("property").to_owned()).collect();
    assert_eq!(props, ["GEAR_SELECTION", "PERF_VEHICLE_SPEED", "PARKING_BRAKE_ON"]);

    let miss = "name: h\nsteps:\n  - tool: highlight\n    text: Missing\n";
    let rec = go(&mut Fake::default(), d.path(), "highlight_miss", miss);
    assert_eq!(rec["status"], "failed");
}

#[test]
fn plan_run_skips_steps_under_a_false_when_and_a_plan_whose_requirement_is_unmet() {
    let d = dir("plan-skip");
    let yaml =
        "name: s\nsteps:\n  - tool: pressButton\n    button: home\n    when: { platform: ios }\n  - tool: pressButton\n    button: home\n";
    let mut f = Fake::default();
    let rec = go(&mut f, d.path(), "skip_when", yaml);
    assert_eq!(rec["status"], "passed", "{rec}");
    assert_eq!(rec["steps"][0]["status"], "skipped");
    assert!(rec["steps"][0]["skip_reason"].as_str().is_some_and(|r| r.contains("the device is android, not ios")), "{rec}");
    assert_eq!(f.calls.iter().filter(|(m, _)| m == "button").count(), 1);

    let needs = "name: n\nrequires: { platform: ios }\nsteps:\n  - tool: pressButton\n    button: home\n";
    let mut f = Fake::default();
    let rec = go(&mut f, d.path(), "skip_requires", needs);
    assert_eq!(rec["status"], "skipped", "{rec}");
    assert!(rec["error"].as_str().is_some_and(|e| e.contains("the plan requires platform ios, but the device is android")), "{rec}");
    assert!(f.calls.is_empty(), "a skipped plan sends nothing");
}

#[test]
fn plan_run_includes_come_from_the_plans_directory_and_inline_yaml_has_none() {
    let d = dir("plan-include");
    std::fs::write(d.path().join("login.yaml"), "name: login\nsteps:\n  - tool: pressButton\n    button: '${b}'\n").expect("write");
    std::fs::write(d.path().join("main.yaml"), "name: m\nsteps:\n  - include: login.yaml\n    params: { b: home }\n").expect("write");
    let req = parse_request(&json!({"plan": d.path().join("main.yaml").to_str().expect("utf-8"), "run": "inc_run"})).expect("request");
    let mut f = Fake::default();
    let rec = execute(&mut f, d.path(), None, "A1", &json!({"device": "A1"}), None, req).expect("run");
    assert_eq!(rec["status"], "passed", "{rec}");
    assert_eq!(rec["steps"][0]["source"], "login.yaml");
    assert_eq!(f.calls[0].1["button"], "home");

    let e = parse_request(&json!({"plan": "name: m\nsteps:\n  - include: login.yaml\n", "run": "x"})).err().expect("refused");
    assert!(e.contains("`include` needs `plan` to be a file path"), "{e}");

    // A relative path is refused, not resolved against the plan's own directory.
    let e = parse_request(&json!({"plan": "dir/plan.yaml", "run": "x"})).err().expect("refused");
    assert!(e.contains("give an absolute path"), "{e}");
}

/// #4389: the observe a `waitFor` polls with may start the UI server (minutes in software mode):
/// it runs under the step's remaining time, and a cancel that comes during it ends the run canceled.
#[test]
fn plan_run_wait_for_bounds_the_server_start_by_its_timeout_and_a_cancel() {
    let d = dir("plan-wait-bound");
    let mut f = Fake::default();
    let rec =
        go(&mut f, d.path(), "bound_run", "name: w\nsteps:\n  - tool: observe\n    waitFor:\n      text: Settings\n      timeout: 5000\n");
    assert_eq!(rec["status"], "passed", "{rec}");
    let left = f.bounds.first().copied().flatten().expect("the observe ran under a start bound");
    assert!(left > Duration::from_secs(3) && left <= Duration::from_secs(5), "{left:?}");

    let mut f = Fake {
        file_cancel_on_observe: Some(("bound_cancel".into(), d.path().to_owned(), 1)),
        fail_observe_when_canceled: true,
        ..Fake::default()
    };
    let mut clock = Ticks::default();
    let rec = execute_on(&mut f, d.path(), None, "A1", &json!({"device": "A1"}), None, request("bound_cancel", LONG_WAIT), &mut clock)
        .expect("run");
    assert_eq!(rec["status"], "canceled", "a cancel during the start is a cancel, not a failure: {rec}");
}

// ---- Element lookup follows AutoMobile's resolver (#4459, #4456) ------------------------------

/// A settings list: a clickable row holding a title and a summary, a "Save" button scrolled
/// off the screen above the visible one, and a label that nothing clickable holds.
const SCREEN: &str = r#"{"wire": 1, "frame": "observe", "platform": "android", "epoch": "e", "seq": 1, "device_uptime_ms": 1, "source": "uiautomation", "read_ms": 1,
    "displays": [{"id": 0, "width": 1000, "height": 2000, "scale": 1.0, "rotation": 0}], "windows": [
    {"id": 1, "kind": "app", "bounds": {"x": 0, "y": 0, "width": 1000, "height": 2000}, "display": 0, "layer": 0, "active": true, "focused": true, "pip": false, "hash": "h",
     "root": {"key": "r", "role": "group", "bounds": {"x": 0, "y": 0, "width": 1000, "height": 2000}, "native": {"flags": ["visible_to_user"]}, "children": [
        {"key": "row", "role": "group", "bounds": {"x": 0, "y": 100, "width": 1000, "height": 200}, "native": {"flags": ["clickable", "visible_to_user"]}, "children": [
            {"key": "title", "role": "text", "label": "Network & internet", "bounds": {"x": 100, "y": 120, "width": 400, "height": 60}, "native": {"text": "Network & internet", "flags": ["visible_to_user"]}, "children": []}]},
        {"key": "save-away", "role": "button", "label": "Save", "bounds": {"x": 0, "y": 3000, "width": 200, "height": 100}, "native": {"text": "Save", "flags": ["clickable"]}, "children": []},
        {"key": "save", "role": "button", "label": "Save", "bounds": {"x": 0, "y": 1000, "width": 200, "height": 100}, "native": {"text": "Save", "flags": ["clickable", "visible_to_user"]}, "children": []},
        {"key": "item12", "role": "text", "label": "Item 12", "bounds": {"x": 0, "y": 1200, "width": 200, "height": 40}, "native": {"text": "Item 12", "flags": ["visible_to_user"]}, "children": []}]}}]}"#;

fn tap_of(yaml: &str, exact: bool) -> (Value, Vec<(String, Value)>) {
    static N: AtomicU64 = AtomicU64::new(0);
    let d = dir("plan-lookup");
    let mut f = Fake { frame: Some(SCREEN.into()), ..Fake::default() };
    let run = format!("lookup_{}", N.fetch_add(1, Ordering::Relaxed));
    let req = parse_request(&json!({"plan": yaml, "run": run, "exact": exact})).expect("request");
    let rec = execute(&mut f, d.path(), None, "A1", &json!({"device": "A1"}), None, req).expect("run");
    (rec, f.calls)
}

fn tapped(calls: &[(String, Value)]) -> Option<(i64, i64)> {
    let t = &calls.iter().find(|(m, _)| m == "tap")?.1;
    Some((t["x"].as_i64()?, t["y"].as_i64()?))
}

#[test]
fn plan_run_a_text_matches_ignoring_case_and_by_contains_and_a_tap_goes_to_the_clickable_row() {
    // Before #4459 this needed the exact string "Network & internet", and tapped the title's own center.
    let (rec, calls) = tap_of("name: t\nsteps:\n  - tool: tapOn\n    text: network\n", false);
    assert_eq!(rec["status"], "passed", "{rec}");
    assert_eq!(tapped(&calls), Some((500, 200)), "the center of the row, not of the title (300, 150)");
}

#[test]
fn plan_run_exact_brings_back_the_exact_case_sensitive_lookup() {
    let yaml = "name: t\nsteps:\n  - tool: tapOn\n    text: network\n";
    let (rec, calls) = tap_of(yaml, true);
    assert_eq!(rec["status"], "failed", "{rec}");
    assert!(rec["steps"][0]["error"].as_str().is_some_and(|e| e.contains("no element matches")));
    assert_eq!(tapped(&calls), None);
    // And the exact string still finds it.
    let (rec, _) = tap_of("name: t\nsteps:\n  - tool: tapOn\n    text: Network & internet\n", true);
    assert_eq!(rec["status"], "passed", "{rec}");
}

#[test]
fn plan_run_a_steps_exact_text_and_case_sensitive_keys_are_obeyed() {
    let (rec, _) = tap_of("name: t\nsteps:\n  - tool: tapOn\n    text: network\n    exactText: true\n", false);
    assert_eq!(rec["status"], "failed", "no substring fallback: {rec}");
    let (rec, _) = tap_of("name: t\nsteps:\n  - tool: tapOn\n    text: NETWORK & INTERNET\n    exactText: true\n", false);
    assert_eq!(rec["status"], "passed", "exactText still ignores case: {rec}");
    let (rec, _) = tap_of("name: t\nsteps:\n  - tool: tapOn\n    text: NETWORK\n    caseSensitive: true\n", false);
    assert_eq!(rec["status"], "failed", "{rec}");
}

#[test]
fn plan_run_match_regex_and_a_selector_mapping_work() {
    let (rec, calls) = tap_of("name: t\nsteps:\n  - tool: tapOn\n    selector:\n      text: '^item \\d+$'\n      match: regex\n", false);
    assert_eq!(rec["status"], "passed", "{rec}");
    assert_eq!(tapped(&calls), Some((100, 1220)), "a label nothing clickable holds is tapped where it is");
}

#[test]
fn plan_run_skips_a_node_scrolled_off_screen() {
    let (rec, calls) = tap_of("name: t\nsteps:\n  - tool: tapOn\n    text: Save\n", false);
    assert_eq!(rec["status"], "passed", "{rec}");
    assert_eq!(tapped(&calls), Some((100, 1050)), "the visible Save, not the first in the tree (y 3000)");
}

#[test]
fn plan_run_an_unknown_selector_key_fails_the_step_naming_it() {
    let (rec, _) = tap_of("name: t\nsteps:\n  - tool: tapOn\n    selector:\n      text: Save\n      shade: red\n", false);
    assert_eq!(rec["status"], "failed", "{rec}");
    assert!(rec["steps"][0]["error"].as_str().is_some_and(|e| e.contains("shade")), "{rec}");
}

#[test]
fn plan_run_wait_for_and_highlight_use_the_same_lookup() {
    let d = dir("plan-lookup-wait");
    let mut f = Fake { frame: Some(SCREEN.into()), ..Fake::default() };
    let yaml = "name: w\nsteps:\n  - tool: observe\n    waitFor:\n      text: NETWORK\n      timeout: 500\n  - tool: highlight\n    text: network\n";
    let rec = go(&mut f, d.path(), "wait_lookup", yaml);
    assert_eq!(rec["status"], "passed", "{rec}");
    let h = f.calls.iter().find(|(m, _)| m == "highlight").expect("highlight").1.clone();
    assert_eq!(
        h["shapes"][0]["bounds"],
        json!({"x": 100, "y": 120, "width": 400, "height": 60}),
        "a highlight circles the title it matched"
    );
}

#[test]
fn plan_run_exact_is_a_bool() {
    assert!(parse_request(&json!({"plan": TWO, "exact": "yes"})).is_err());
    assert!(parse_request(&json!({"plan": TWO, "exact": true})).is_ok());
}

#[test]
fn plan_run_exact_is_the_old_lookup_not_only_the_old_comparison() {
    // Where the default taps the visible Save and the row that holds a title, `exact` takes the
    // first equal node and taps its own center, as before #4459.
    let (rec, calls) = tap_of("name: t\nsteps:\n  - tool: tapOn\n    text: Save\n", true);
    assert_eq!(rec["status"], "failed", "{rec}");
    assert!(
        rec["steps"][0]["error"].as_str().is_some_and(|e| e.contains("no box on the screen")),
        "the first Save is the one below the screen, and the Android press (#4460) refuses it: {rec}"
    );
    assert_eq!(tapped(&calls), None);
    let (rec, calls) = tap_of("name: t\nsteps:\n  - tool: tapOn\n    text: Network & internet\n", true);
    assert_eq!(rec["status"], "passed", "{rec}");
    assert_eq!(tapped(&calls), Some((300, 150)), "the title's own center, not its clickable row (500, 200)");
    // The same plans without `exact`.
    let (_, calls) = tap_of("name: t\nsteps:\n  - tool: tapOn\n    text: Save\n", false);
    assert_eq!(tapped(&calls), Some((100, 1050)));
    let (_, calls) = tap_of("name: t\nsteps:\n  - tool: tapOn\n    text: Network & internet\n", false);
    assert_eq!(tapped(&calls), Some((500, 200)));
}

#[test]
fn plan_run_exact_refuses_what_the_old_lookup_could_not_do() {
    for (selector, named) in [
        ("text: Save\n      match: regex", "match: regex"),
        ("text: Save\n      match: contains", "match: contains"),
        ("text: Save\n      index: 1", "index"),
        ("text: Save\n      selectionStrategy: unique", "selectionStrategy"),
    ] {
        let yaml = format!("name: t\nsteps:\n  - tool: tapOn\n    selector:\n      {selector}\n");
        let (rec, calls) = tap_of(&yaml, true);
        assert_eq!(rec["status"], "failed", "{selector}: {rec}");
        assert!(rec["steps"][0]["error"].as_str().is_some_and(|e| e.contains(named) && e.contains("`exact`")), "{rec}");
        assert_eq!(tapped(&calls), None);
        // Without `exact` the same selector is a fine one (a regex of `Save`, the first of two, ...).
        let (rec, _) = tap_of(&yaml, false);
        assert!(rec["status"] == "passed" || selector.contains("index"), "{selector}: {rec}");
    }
}

#[test]
fn plan_run_wait_for_answers_an_ambiguous_selector_at_once() {
    let d = dir("plan-lookup-ambiguous");
    let mut f = Fake { frame: Some(SCREEN.into()), ..Fake::default() };
    // Two nodes' text contains `e`; the selector says there must be one.
    let yaml = "name: w\nsteps:\n  - tool: observe\n    waitFor:\n      text: e\n      match: contains\n      selectionStrategy: unique\n      timeout: 5000\n";
    let rec = go(&mut f, d.path(), "wait_ambiguous", yaml);
    assert_eq!(rec["status"], "failed", "{rec}");
    let e = rec["steps"][0]["error"].as_str().expect("error");
    assert!(e.contains("elements match") && !e.contains("5000 ms"), "{e}");
    assert_eq!(f.calls.iter().filter(|(m, _)| m == "observe").count(), 2, "one look for the wait, one capture of the failure");
}

/// Gboard over Settings, recorded on an API 36 emulator (720x1280).
const GBOARD: &str = include_str!("../../sim-a11y/testdata/a11y-observe-android-api36.jsonl");

/// The recorded frame with the app's content node tagged `field` (Compose's `test-tag`) and put at `bounds`.
fn gboard_frame(bounds: Value) -> Value {
    fn go(n: &mut Value, bounds: &Value) {
        if n["key"] == "ffffffff00000060" {
            n["native"]["test-tag"] = json!("field");
            n["bounds"] = bounds.clone();
        }
        for c in n["children"].as_array_mut().into_iter().flatten() {
            go(c, bounds);
        }
    }
    let mut frame: Value = serde_json::from_str(GBOARD.lines().nth(2).expect("frame")).expect("json");
    // Only the app's window (22): the keyboard's own tree has a node with the same key.
    for w in frame["windows"].as_array_mut().expect("windows").iter_mut().filter(|w| w["id"] == 22) {
        go(&mut w["root"], &bounds);
    }
    frame
}

fn field() -> Query {
    Query::from_json(json!({"testTag": "field"}).as_object().expect("object")).expect("query")
}

#[test]
fn tap_point_on_android_stays_off_the_keyboard() {
    // 600..800 on a keyboard from 674: the center (700) is a key, so the tap is the part above it.
    let frame = gboard_frame(json!({"x": 0, "y": 600, "width": 720, "height": 200}));
    assert_eq!(tap_point(&frame, &field(), Goal::Tap), Ok(Some((360, 637))));
    // A node clear of it keeps its center.
    let clear = gboard_frame(json!({"x": 0, "y": 100, "width": 720, "height": 200}));
    assert_eq!(tap_point(&clear, &field(), Goal::Tap), Ok(Some((360, 200))));
    let nothing = Query::from_json(json!({"testTag": "nothing"}).as_object().expect("object")).expect("query");
    assert_eq!(tap_point(&clear, &nothing, Goal::Tap), Ok(None));
}

#[test]
fn tap_point_on_a_node_the_keyboard_covers_names_it() {
    let frame = gboard_frame(json!({"x": 0, "y": 700, "width": 720, "height": 100}));
    let why = tap_point(&frame, &field(), Goal::Tap).expect_err("covered");
    assert!(why.contains("keyboard window 15"), "{why}");
}

#[test]
fn tap_point_on_a_row_a_dialog_covers_names_the_dialog_in_the_raw_frame_and_the_view() {
    // Settings under the permission dialog, stretched over the "Network & internet" row (#4527).
    let mut raw: Value = serde_json::from_str(include_str!("../../sim-core/testdata/observe/android-settings-api36.json")).expect("json");
    let dialog: Value =
        serde_json::from_str(include_str!("../../sim-a11y/testdata/a11y-observe-android-api36-permission.json")).expect("json");
    let mut window = dialog["windows"][0].clone();
    let band = json!({"x": 0, "y": 563, "width": 1080, "height": 206});
    (window["layer"], window["bounds"], window["root"]["bounds"]) = (json!(1), band.clone(), band);
    raw["windows"].as_array_mut().expect("windows").insert(0, window);
    let row = Query::from_json(json!({"text": "Network & internet"}).as_object().expect("object")).expect("query");
    let nothing = Query::from_json(json!({"text": "No such row"}).as_object().expect("object")).expect("query");
    let view = sim_core::a11y::observe_view::automobile(&raw, 0, Some(36)).expect("a view");
    for (frame, what) in [(&raw, "the raw frame"), (&view, "the view")] {
        let why = tap_point(frame, &row, Goal::Tap).expect_err(what);
        assert!(why.contains("covered") && why.contains("alert window 11"), "{what}: {why}");
        assert_eq!(tap_point(frame, &nothing, Goal::Tap), Ok(None), "{what}: a selector that names nothing is still no element");
    }
}

#[test]
fn tap_point_on_ios_is_refused_under_the_keyboard_too() {
    let mut frame = gboard_frame(json!({"x": 0, "y": 600, "width": 720, "height": 200}));
    frame["platform"] = json!("ios");
    let e = tap_point(&frame, &field(), Goal::Tap).expect_err("the keyboard would take the press (#5107)");
    assert!(e.contains("covered") && e.contains("keyboard"), "{e}");
}

// ---- `lookFor`: swipe or scroll until the element shows (#4461) -------------------------------

/// A device with a list of `Row n` rows under the screen's top: `swipe` and `scroll` move it, `observe`
/// shows the rows in view, as an Android or an iOS frame.
struct Scroller {
    ios: bool,
    rows: usize,
    offset: i64,
    calls: Vec<(String, Value)>,
    /// Cancel this run when the Nth swipe or scroll arrives.
    cancel_at: Option<(String, usize)>,
    /// Cancel this run during the Nth `observe`, which then fails as a UI server start that gave way does.
    cancel_in_observe: Option<(String, usize)>,
    /// The first N swipes or scrolls fail, as an injector that refuses them does.
    fail_swipes: usize,
    /// What a failed swipe says, when not the injector's refusal.
    fail_with: Option<String>,
    observes: usize,
    /// What each `observe` saw of the start bound: its remaining time.
    bounds: Vec<Option<Duration>>,
    /// What each swipe or scroll saw of the start bound: its remaining time.
    swipe_bounds: Vec<Option<Duration>>,
}

const LIST: (i64, i64, i64, i64) = (0, 200, 1000, 1200);
const ROW_H: i64 = 100;

impl Scroller {
    fn new(ios: bool, rows: usize) -> Scroller {
        Scroller {
            ios,
            rows,
            offset: 0,
            calls: vec![],
            cancel_at: None,
            cancel_in_observe: None,
            fail_swipes: 0,
            fail_with: None,
            observes: 0,
            bounds: vec![],
            swipe_bounds: vec![],
        }
    }

    fn frame(&self) -> Value {
        let (x, y, w, h) = LIST;
        let rows: Vec<Value> = (0..self.rows as i64)
            .filter_map(|i| {
                let top = y + i * ROW_H - self.offset;
                if top + ROW_H <= y || top >= y + h {
                    return None;
                }
                let b = json!({"x": x, "y": top, "width": w, "height": ROW_H});
                let text = format!("Row {i}");
                Some(if self.ios {
                    json!({"key": format!("row{i}"), "id": format!("0.{i}"), "role": "button", "label": text, "bounds": b, "children": []})
                } else {
                    json!({"key": format!("row{i}"), "id": format!("0.{i}"), "role": "button", "bounds": b, "children": [],
                           "native": {"class": "android.widget.TextView", "text": text, "flags": ["clickable", "enabled", "visible_to_user"]}})
                })
            })
            .collect();
        let list_bounds = json!({"x": x, "y": y, "width": w, "height": h});
        let list = if self.ios {
            json!({"key": "list", "id": "0", "role": "list", "bounds": list_bounds, "children": rows})
        } else {
            json!({"key": "list", "id": "0", "role": "list", "bounds": list_bounds, "children": rows,
                   "native": {"class": "androidx.recyclerview.widget.RecyclerView", "flags": ["scrollable", "enabled", "visible_to_user"]}})
        };
        json!({"wire": 1, "frame": "observe", "platform": if self.ios { "ios" } else { "android" }, "epoch": "e", "seq": 1,
               "device_uptime_ms": 1, "source": "uiautomation", "read_ms": 1,
               "displays": [{"id": 0, "width": 1000, "height": 2000, "scale": 1.0, "rotation": 0}],
               "windows": [{"id": 1, "kind": "app", "bounds": {"x": 0, "y": 0, "width": 1000, "height": 2000}, "display": 0, "layer": 0,
                            "active": true, "focused": true, "pip": false, "hash": "h",
                            "root": {"key": "r", "id": "r", "role": "group", "bounds": {"x": 0, "y": 0, "width": 1000, "height": 2000}, "children": [list]}}]})
    }

    fn max_offset(&self) -> i64 {
        (self.rows as i64 * ROW_H - LIST.3).max(0)
    }
}

impl Dispatch for Scroller {
    fn call(&mut self, method: &str, args: &Value) -> Result<Value, String> {
        self.calls.push((method.to_owned(), args.clone()));
        let n = |k: &str| args[k].as_i64().unwrap_or(0);
        match method {
            "observe" => {
                self.observes += 1;
                let bound = sim_android::ui::start_bound();
                self.bounds.push(bound.as_ref().map(|b| b.deadline.saturating_duration_since(std::time::Instant::now())));
                if let Some((run, at)) = &self.cancel_in_observe
                    && self.observes == *at
                {
                    cancel(&None, &json!({"run": run})).expect("cancel while running");
                    if bound.is_some_and(|b| (b.canceled)()) {
                        return Err("canceled while the UI server was starting".into());
                    }
                }
                Ok(self.frame())
            }
            "swipe" | "scroll" => {
                let bound = sim_android::ui::start_bound();
                self.swipe_bounds.push(bound.as_ref().map(|b| b.deadline.saturating_duration_since(std::time::Instant::now())));
                let sent = self.calls.iter().filter(|(m, _)| m == "swipe" || m == "scroll").count();
                if let Some((run, at)) = &self.cancel_at
                    && sent == *at
                {
                    cancel(&None, &json!({"run": run})).expect("cancel while running");
                }
                if sent <= self.fail_swipes {
                    return Err(self.fail_with.clone().unwrap_or_else(|| "the injector refused the swipe".into()));
                }
                // `swipe` moves the finger from (x1, y1) to (x2, y2); `scroll` moves the content by dy.
                let content = if method == "swipe" { n("y1") - n("y2") } else { n("dy") };
                self.offset = (self.offset + content).clamp(0, self.max_offset());
                Ok(json!({"ok": true}))
            }
            "tap" | "button" => Ok(json!({"ok": true})),
            other => Err(format!("fake: no method {other}")),
        }
    }

    fn platform(&mut self) -> Option<PlanPlatform> {
        Some(if self.ios { PlanPlatform::Ios } else { PlanPlatform::Android })
    }
}

fn scrolled(f: &mut Scroller, run: &str, yaml: &str) -> Value {
    let d = dir(run);
    let mut clock = Ticks::default();
    execute_on(f, d.path(), None, "A1", &json!({"device": "A1"}), None, request(run, yaml), &mut clock).expect("run")
}

fn sent(f: &Scroller) -> Vec<&(String, Value)> {
    f.calls.iter().filter(|(m, _)| m == "swipe" || m == "scroll").collect()
}

const LOOK_UP: &str =
    "name: s\nsteps:\n  - tool: swipeOn\n    direction: up\n    lookFor:\n      text: Row 25\n  - tool: tapOn\n    text: Row 25\n";

#[test]
fn plan_run_look_for_swipes_until_the_row_shows_and_the_next_step_taps_it_on_both_platforms() {
    for ios in [false, true] {
        let mut f = Scroller::new(ios, 40);
        let rec = scrolled(&mut f, if ios { "look_ios" } else { "look_android" }, LOOK_UP);
        assert_eq!(rec["status"], "passed", "ios={ios}: {rec}");
        // The list is 1200 px high; a swipe covers 75% of it: 900 px. Row 25 (2500 px down) shows at
        // offset 1400: two swipes.
        let swipes = sent(&f);
        assert_eq!(swipes.len(), 2, "ios={ios}: {swipes:?}");
        assert!(swipes.iter().all(|(m, a)| m == "swipe" && a["duration_ms"] == 600 && a["x1"] == a["x2"]), "{swipes:?}");
        assert_eq!((swipes[0].1["y1"].as_i64(), swipes[0].1["y2"].as_i64()), (Some(1250), Some(350)), "from the list's center, 900 px up");
        // No swipe is followed by a wait for a settled tree (AutoMobile settles after taps): the search waits on its own clock.
        assert!(swipes.iter().all(|(_, a)| a.get("wait_settled").is_none()), "ios={ios}: {swipes:?}");
        // One call on the record, with the swipes it took; the step after it taps the row where it is now.
        let calls = rec["steps"][0]["calls"].as_array().expect("calls");
        assert_eq!((calls.len(), calls[0]["method"].as_str(), calls[0]["args"]["swipes"].as_u64()), (1, Some("swipe"), Some(2)));
        assert_eq!(calls[0]["args"]["lookFor"], json!({"text": "Row 25"}));
        let tap = f.calls.iter().find(|(m, _)| m == "tap").expect("tap").1.clone();
        assert_eq!(tap["y"].as_i64(), Some(200 + 2500 - 1800 + 50), "ios={ios}: the row at offset 1800");
    }
}

#[test]
fn plan_run_look_for_on_a_scroll_step_scrolls_the_content_down() {
    let mut f = Scroller::new(false, 40);
    let yaml = "name: s\nsteps:\n  - tool: scroll\n    direction: down\n    lookFor:\n      text: Row 25\n";
    let rec = scrolled(&mut f, "look_scroll", yaml);
    assert_eq!(rec["status"], "passed", "{rec}");
    let swipes = sent(&f);
    assert!(swipes.iter().all(|(m, a)| m == "scroll" && a["dy"] == 900 && a["dx"] == 0 && a["x"] == 500 && a["y"] == 800), "{swipes:?}");
    assert_eq!(f.offset, 1800);
}

#[test]
fn plan_run_look_for_that_reaches_both_ends_fails_the_step_and_says_so() {
    let mut f = Scroller::new(true, 20);
    let yaml = "name: s\nsteps:\n  - tool: swipeOn\n    direction: up\n    lookFor:\n      text: Nowhere\n";
    let rec = scrolled(&mut f, "look_miss", yaml);
    assert_eq!(rec["status"], "failed", "{rec}");
    let e = rec["steps"][0]["error"].as_str().expect("error");
    assert!(e.contains("both directions (up and down;") && e.contains("Nowhere") && e.contains("not found"), "{e}");
    assert!(f.offset <= 800, "the way back ran too: {}", f.offset);
}

#[test]
fn plan_run_look_for_obeys_its_limits_and_placeholders() {
    // maxSwipes inside lookFor caps the swipes.
    let mut f = Scroller::new(false, 400);
    let yaml = "name: s\nsteps:\n  - tool: swipeOn\n    direction: up\n    lookFor:\n      text: Row 399\n      maxSwipes: 2\n";
    let rec = scrolled(&mut f, "look_cap", yaml);
    assert_eq!(rec["status"], "failed");
    assert_eq!(sent(&f).len(), 2);
    assert!(rec["steps"][0]["error"].as_str().is_some_and(|e| e.contains("maxSwipes=2")), "{rec}");
    // maxTime is read off the run's clock: this one pays 300 ms of sleeps per swipe.
    let mut f = Scroller::new(false, 400);
    let yaml = "name: s\nsteps:\n  - tool: swipeOn\n    direction: up\n    lookFor:\n      text: Row 399\n      maxTime: 1000\n";
    let rec = scrolled(&mut f, "look_time", yaml);
    assert_eq!(rec["status"], "failed");
    assert!(rec["steps"][0]["error"].as_str().is_some_and(|e| e.contains("maxTime=1000ms")), "{rec}");
    assert!((1..=6).contains(&sent(&f).len()), "the time ends it: {}", sent(&f).len());
    // A `${param}` names the row.
    let mut f = Scroller::new(false, 40);
    let yaml = "name: s\nsteps:\n  - tool: swipeOn\n    direction: up\n    lookFor:\n      text: ${row}\n";
    let req = parse_request(&json!({"plan": yaml, "run": "look_param", "params": {"row": "Row 12"}})).expect("request");
    let d = dir("look-param");
    let rec = execute_on(&mut f, d.path(), None, "A1", &json!({"device": "A1"}), None, req, &mut Ticks::default()).expect("run");
    assert_eq!(rec["status"], "passed", "{rec}");
    assert!(f.offset > 0);
}

#[test]
fn plan_run_look_for_stops_at_a_cancel_and_ends_the_run_canceled() {
    let mut f = Scroller::new(false, 400);
    f.cancel_at = Some(("look_cancel".into(), 3));
    let yaml = "name: s\nsteps:\n  - tool: swipeOn\n    direction: up\n    lookFor:\n      text: Row 399\n  - tool: pressButton\n    button: home\n";
    let rec = scrolled(&mut f, "look_cancel", yaml);
    assert_eq!(rec["status"], "canceled", "{rec}");
    assert_eq!(sent(&f).len(), 3, "no swipe after the cancel");
    assert!(!f.calls.iter().any(|(m, _)| m == "button"));
    assert!(rec.get("error").is_none_or(Value::is_null), "{rec}");
}

#[test]
fn plan_run_look_for_uses_its_own_container_and_exact_still_scrolls() {
    // A `container` the plan names must be on screen before the first swipe. `exact` brings back the
    // old comparison, and the row must still scroll into the container.
    let mut f = Scroller::new(false, 40);
    let yaml = "name: s\nsteps:\n  - tool: swipeOn\n    direction: up\n    container:\n      elementId: nothing\n    lookFor:\n      text: Row 25\n";
    let rec = scrolled(&mut f, "look_container", yaml);
    assert_eq!(rec["status"], "failed", "{rec}");
    assert!(sent(&f).is_empty(), "a container that isn't there fails before any swipe");
    assert!(rec["steps"][0]["error"].as_str().is_some_and(|e| e.contains("scroll container")), "{rec}");

    let d = dir("look-exact");
    let mut f = Scroller::new(false, 40);
    let req = parse_request(&json!({"plan": LOOK_UP, "run": "look_exact", "exact": true})).expect("request");
    let rec = execute_on(&mut f, d.path(), None, "A1", &json!({"device": "A1"}), None, req, &mut Ticks::default()).expect("run");
    assert_eq!(rec["status"], "passed", "{rec}");
    assert_eq!(sent(&f).len(), 2, "the old lookup sees Row 25 off screen from the start, but not within reach");
}

/// #4511: the observes behind a tap, a highlight or a gesture's container give way to a cancel while
/// they start the UI server, as a `waitFor`'s do.
#[test]
fn plan_run_a_tap_lookup_gives_way_to_a_cancel_while_the_ui_server_starts() {
    let d = dir("plan-tap-bound");
    let mut f = Fake {
        file_cancel_on_observe: Some(("tap_bound".into(), d.path().to_owned(), 1)),
        fail_observe_when_canceled: true,
        ..Fake::default()
    };
    let rec = go(&mut f, d.path(), "tap_bound", "name: t\nsteps:\n  - tool: tapOn\n    text: Settings\n");
    assert_eq!(rec["status"], "canceled", "{rec}");
    assert!(!f.calls.iter().any(|(m, _)| m == "tap"), "no tap after the cancel");
    assert!(f.bounds.first().is_some_and(Option::is_some), "the observe ran under a start bound");
}

/// #4511: the reads inside a tap (`act_around`'s alert check and settle wait) start the UI server
/// too. They run under the run's cancel; a cancel there ends the step canceled and says the tap was
/// not sent.
#[test]
fn plan_run_the_reads_inside_a_tap_give_way_to_a_cancel_and_say_the_tap_was_not_sent() {
    let d = dir("plan-tap-inner");
    let mut f = Fake {
        tap_cancels: Some((
            "tap_inner".into(),
            d.path().to_owned(),
            format!("{}: canceled before the gesture", sim_android::ui::NOT_SENT),
            1,
        )),
        ..Fake::default()
    };
    let rec = go(
        &mut f,
        d.path(),
        "tap_inner",
        "name: t\nsteps:\n  - tool: pressButton\n    button: home\n  - tool: tapOn\n    text: Settings\n",
    );
    assert_eq!(rec["status"], "canceled", "{rec}");
    let step = &rec["steps"][1];
    assert_ne!(step["status"], "passed", "{rec}");
    let error = step["error"].as_str().unwrap_or_default();
    assert!(error.contains("canceled during tap") && error.contains("it was not sent"), "{error}");
    assert_eq!(f.tap_bounds.len(), 1);
    assert!(f.tap_bounds[0].is_some(), "the tap's own reads ran under a start bound");
}

/// A cancel that is already in when the step starts sends nothing and says so.
#[test]
fn plan_run_a_cancel_before_a_tap_sends_nothing() {
    let d = dir("plan-tap-before");
    // The cancel comes during the lookup's observe, which still answers.
    let mut f = Fake { file_cancel_on_observe: Some(("tap_before".into(), d.path().to_owned(), 1)), ..Fake::default() };
    let rec = go(&mut f, d.path(), "tap_before", "name: t\nsteps:\n  - tool: tapOn\n    text: Settings\n");
    assert_eq!(rec["status"], "canceled", "{rec}");
    assert!(!f.calls.iter().any(|(m, _)| m == "tap"));
    assert!(rec["steps"][0]["error"].as_str().is_some_and(|e| e.contains("not sent")), "{rec}");
}

#[test]
fn plan_run_look_for_observes_under_its_max_time_and_a_cancel() {
    let mut f = Scroller::new(false, 400);
    let yaml = "name: s\nsteps:\n  - tool: swipeOn\n    direction: up\n    lookFor:\n      text: Row 399\n      maxTime: 8000\n      maxSwipes: 1\n";
    let rec = scrolled(&mut f, "look_bound", yaml);
    assert_eq!(rec["status"], "failed", "{rec}");
    let left = f.bounds.first().copied().flatten().expect("the first observe ran under a start bound");
    assert!(left > Duration::from_secs(5) && left <= Duration::from_secs(8), "{left:?}");

    let mut f = Scroller::new(false, 400);
    f.cancel_in_observe = Some(("look_cancel_observe".into(), 4));
    let yaml = "name: s\nsteps:\n  - tool: swipeOn\n    direction: up\n    lookFor:\n      text: Row 399\n  - tool: pressButton\n    button: home\n";
    let rec = scrolled(&mut f, "look_cancel_observe", yaml);
    assert_eq!(rec["status"], "canceled", "a cancel during the start is a cancel, not a failure: {rec}");
    assert!(!f.calls.iter().any(|(m, _)| m == "button"));
    assert!(sent(&f).len() <= 3, "{}", sent(&f).len());
}

#[test]
fn plan_run_look_for_a_cancel_during_a_refused_swipe_ends_the_run_canceled_not_interrupted() {
    let mut f = Scroller::new(false, 400);
    // The first swipe is refused (one is tolerated); the second is refused as the cancel arrives.
    f.fail_swipes = 2;
    f.cancel_at = Some(("look_cancel_swipe".into(), 2));
    let yaml = "name: s\nsteps:\n  - tool: swipeOn\n    direction: up\n    lookFor:\n      text: Row 399\n  - tool: pressButton\n    button: home\n";
    let rec = scrolled(&mut f, "look_cancel_swipe", yaml);
    assert_eq!(rec["status"], "canceled", "{rec}");
    assert!(!f.calls.iter().any(|(m, _)| m == "button"));
}

const LOOK_CANCEL: &str = "name: s\nsteps:\n  - tool: swipeOn\n    direction: up\n    lookFor:\n      text: Row 399\n";

/// What a canceled search's step says it did (the step's error).
fn cut_error(rec: &Value) -> String {
    assert_eq!(rec["status"], "canceled", "{rec}");
    rec["steps"][0]["error"].as_str().unwrap_or_else(|| panic!("{rec}")).to_owned()
}

#[test]
fn plan_run_look_for_canceled_before_any_swipe_says_nothing_was_sent_on_both_platforms() {
    for ios in [false, true] {
        let mut f = Scroller::new(ios, 400);
        f.cancel_in_observe = Some((format!("look_cancel_first{ios}"), 1));
        let e = cut_error(&scrolled(&mut f, &format!("look_cancel_first{ios}"), LOOK_CANCEL));
        assert!(e.contains("after 0 swipes: nothing was sent"), "ios {ios}: {e}");
        assert!(!e.contains("has scrolled"), "ios {ios}: {e}");
        assert!(sent(&f).is_empty());
    }
}

#[test]
fn plan_run_look_for_a_swipe_held_back_after_an_alert_press_keeps_the_button_and_the_error() {
    // Android only: the alert check around a gesture is Android's (`act_around`).
    let mut f = Scroller::new(false, 400);
    f.fail_swipes = 1;
    f.fail_with = Some(format!("{}: canceled before the gesture (the alert check had already pressed Allow)", sim_android::ui::NOT_SENT));
    f.cancel_at = Some(("look_cancel_alert".into(), 1));
    let e = cut_error(&scrolled(&mut f, "look_cancel_alert", LOOK_CANCEL));
    assert!(e.contains("after 0 swipes: nothing was sent"), "{e}");
    assert!(e.contains("pressed Allow"), "{e}");
    assert!(!e.contains("has scrolled"), "{e}");
}

#[test]
fn plan_run_look_for_a_swipe_that_failed_unsure_is_counted_as_may_have_landed_on_both_platforms() {
    for ios in [false, true] {
        let mut f = Scroller::new(ios, 400);
        f.fail_swipes = 1;
        f.fail_with = Some("adb: broken pipe".into());
        f.cancel_at = Some((format!("look_cancel_unsure{ios}"), 1));
        let e = cut_error(&scrolled(&mut f, &format!("look_cancel_unsure{ios}"), LOOK_CANCEL));
        assert!(e.contains("after 0 swipes; 1 may have landed: the screen may have scrolled"), "ios {ios}: {e}");
        assert!(e.contains("adb: broken pipe"), "ios {ios}: {e}");
        assert!(!e.contains("nothing was sent") && !e.contains("has scrolled"), "ios {ios}: {e}");
    }
}

#[test]
fn plan_run_look_for_canceled_after_answered_swipes_says_the_screen_has_scrolled() {
    for ios in [false, true] {
        let mut f = Scroller::new(ios, 400);
        f.cancel_at = Some((format!("look_cancel_after{ios}"), 3));
        let e = cut_error(&scrolled(&mut f, &format!("look_cancel_after{ios}"), LOOK_CANCEL));
        assert!(e.contains("after 3 swipes: the screen has scrolled"), "ios {ios}: {e}");
    }
}

#[test]
fn plan_run_look_for_that_fails_still_records_the_call_with_its_swipes() {
    let mut f = Scroller::new(true, 20);
    let yaml = "name: s\nsteps:\n  - tool: swipeOn\n    direction: up\n    lookFor:\n      text: Nowhere\n";
    let rec = scrolled(&mut f, "look_record_miss", yaml);
    assert_eq!(rec["status"], "failed", "{rec}");
    let calls = rec["steps"][0]["calls"].as_array().expect("calls");
    assert_eq!(calls.len(), 1, "{rec}");
    assert_eq!(calls[0]["args"]["swipes"].as_u64(), Some(sent(&f).len() as u64));
    assert!(calls[0]["args"]["swipes"].as_u64() > Some(0));
}

#[test]
fn plan_run_look_for_keeps_a_secret_parameter_out_of_the_record() {
    let mut f = Scroller::new(false, 40);
    let yaml = "name: s\nsecretParameters: [ROW]\nsteps:\n  - tool: swipeOn\n    direction: up\n    lookFor:\n      text: ${ROW}\n";
    let req = parse_request(&json!({"plan": yaml, "run": "look_secret", "params": {"ROW": "Row 12"}})).expect("request");
    let d = dir("look-secret");
    let rec = execute_on(&mut f, d.path(), None, "A1", &json!({"device": "A1"}), None, req, &mut Ticks::default()).expect("run");
    assert_eq!(rec["status"], "passed", "{rec}");
    assert!(!rec.to_string().contains("Row 12"), "the secret is in the record: {rec}");
    assert_eq!(rec["steps"][0]["calls"][0]["args"]["lookFor"], json!({"text": "[redacted]"}));
}

// ---- What an Android step that acts asks around its gesture (#4465, #4471) -------------------------

const ACTING: &str = "name: acting\nsteps:\n  - tool: tapOn\n    text: Settings\n  - tool: swipeOnScreen\n    direction: up\n  - tool: pressButton\n    button: home\n";

fn calls_of(f: &Fake, method: &str) -> Vec<Value> {
    f.calls.iter().filter(|(m, _)| m == method).map(|(_, a)| a.clone()).collect()
}

fn run_with(tag: &str, extra: Value) -> Fake {
    let d = dir(tag);
    let mut f = Fake::default();
    let mut p = json!({"plan": ACTING, "run": tag});
    p.as_object_mut().expect("object").extend(extra.as_object().expect("object").clone());
    let rec = execute(&mut f, d.path(), None, "A1", &json!({"device": "A1"}), None, parse_request(&p).expect("request")).expect("run");
    assert_eq!(rec["status"], "passed", "{rec}");
    f
}

#[test]
fn an_android_tap_waits_for_the_embedded_gate_and_a_swipe_waits_for_nothing() {
    let f = run_with("settle_default", json!({}));
    let wait = &calls_of(&f, "tap")[0]["wait_settled"];
    // AutoMobile's embedded gate after a tap: 1 s, half a second more while only text ticks.
    assert_eq!((wait["timeout_ms"].as_u64(), wait["tick_extension_ms"].as_u64()), (Some(1000), Some(500)), "{wait}");
    assert!(calls_of(&f, "swipe")[0].get("wait_settled").is_none(), "AutoMobile doesn't settle after a swipe");
    assert!(calls_of(&f, "button")[0].get("wait_settled").is_none());
    let tap = &calls_of(&f, "tap")[0];
    assert!(tap.get("retry_if_no_change").is_none() && tap.get("system_alerts").is_none());
}

#[test]
fn the_calls_settings_reach_the_steps_they_belong_to() {
    let f =
        run_with("settle_ask", json!({"wait_settled": {"timeout_ms": 2500}, "retry_if_no_change": true, "system_alerts": "allow_once"}));
    let tap = &calls_of(&f, "tap")[0];
    assert_eq!(
        (tap["wait_settled"]["timeout_ms"].clone(), tap["retry_if_no_change"].clone(), tap["system_alerts"].clone()),
        (json!(2500), json!(true), json!("allow_once"))
    );
    let swipe = &calls_of(&f, "swipe")[0];
    assert!(swipe.get("retry_if_no_change").is_none() && swipe.get("wait_settled").is_none(), "{swipe}");
    assert_eq!(swipe["system_alerts"], "allow_once", "the alert policy goes around every acting step");
    let button = &calls_of(&f, "button")[0];
    assert!(button["system_alerts"] == "allow_once" && button.get("wait_settled").is_none(), "{button}");
}

#[test]
fn wait_settled_false_or_timeout_zero_opts_out_of_the_wait() {
    for (tag, off) in [("settle_off_false", json!(false)), ("settle_off_zero", json!({"timeout_ms": 0}))] {
        let f = run_with(tag, json!({"wait_settled": off}));
        assert!(calls_of(&f, "tap")[0].get("wait_settled").is_none(), "{off}");
    }
}

#[test]
fn a_plans_wait_raises_to_three_seconds_and_no_more() {
    assert!(parse_request(&json!({"plan": ACTING, "wait_settled": {"timeout_ms": 3000}})).is_ok());
    let e = parse_request(&json!({"plan": ACTING, "wait_settled": {"timeout_ms": 3001}})).err().expect("over the cap");
    assert!(e.contains("at most 3000"), "{e}");
}

#[test]
fn bad_around_settings_are_refused_before_the_run_starts() {
    for bad in [
        json!({"wait_settled": "soon"}),
        json!({"wait_settled": {"poll_ms": 0}}),
        json!({"system_alerts": "always"}),
        json!({"retry_if_no_change": 1}),
    ] {
        let mut p = json!({"plan": ACTING, "run": "bad_around"});
        p.as_object_mut().expect("object").extend(bad.as_object().expect("object").clone());
        assert!(parse_request(&p).is_err(), "{bad}");
    }
}

#[test]
fn an_ios_step_is_asked_what_an_android_one_is() {
    struct Ios(Fake);
    impl Dispatch for Ios {
        fn call(&mut self, method: &str, args: &Value) -> Result<Value, String> {
            self.0.call(method, args)
        }
        fn platform(&mut self) -> Option<PlanPlatform> {
            Some(PlanPlatform::Ios)
        }
    }
    let d = dir("plan-settle-ios");
    let mut f = Ios(Fake::default());
    let req = parse_request(&json!({"plan": ACTING, "run": "settle_ios", "system_alerts": "allow"})).expect("request");
    execute(&mut f, d.path(), None, "A1", &json!({"device": "A1"}), None, req).expect("run");
    let tap = &calls_of(&f.0, "tap")[0];
    assert_eq!((&tap["wait_settled"]["timeout_ms"], &tap["system_alerts"]), (&json!(1000), &json!("allow")), "{tap}");
    let swipe = &calls_of(&f.0, "swipe")[0];
    assert!(swipe.get("wait_settled").is_none() && swipe["system_alerts"] == "allow", "{swipe}");
}

// ---- A double tap is one gesture ---------------------------------------------------------------------

const DOUBLE: &str =
    "name: double\nsteps:\n  - tool: tapOn\n    text: Settings\n    action: doubleTap\n  - tool: tapOn\n    text: Settings\n";

/// Android's double-tap window is 300 ms: the wait after the first tap alone would put the second
/// past it. Nothing is waited for or retried between the two; the wait comes after the second.
#[test]
fn a_double_taps_two_taps_go_out_with_no_wait_between_them() {
    let d = dir("plan-double");
    let mut f = Fake::default();
    let req = parse_request(&json!({"plan": DOUBLE, "run": "double_run", "system_alerts": "allow"})).expect("request");
    let rec = execute(&mut f, d.path(), None, "A1", &json!({"device": "A1"}), None, req).expect("run");
    assert_eq!(rec["status"], "passed", "{rec}");
    let taps = calls_of(&f, "tap");
    assert_eq!(taps.len(), 3, "two for the double tap, one for the next step");
    let first = taps[0].as_object().expect("args");
    assert!(
        ["wait_settled", "retry_if_no_change", "system_alerts"].iter().all(|k| !first.contains_key(*k)),
        "the first tap carries nothing to wait, read or retry: {first:?}"
    );
    let second = taps[1].as_object().expect("args");
    assert!(second.contains_key("wait_settled"), "the wait comes once, after the second tap: {second:?}");
    assert!(!second.contains_key("retry_if_no_change") && !second.contains_key("system_alerts"), "{second:?}");
    // Same place both times, and the next step's tap is an ordinary one with everything asked.
    assert_eq!((first["x"].clone(), first["y"].clone()), (second["x"].clone(), second["y"].clone()));
    let third = taps[2].as_object().expect("args");
    assert!(third.contains_key("wait_settled") && third.contains_key("system_alerts"), "{third:?}");
}

#[test]
fn a_double_tap_at_a_point_is_the_same() {
    let d = dir("plan-double-xy");
    let mut f = Fake::default();
    let yaml = "name: d\nsteps:\n  - tool: tapOn\n    x: 10\n    y: 20\n    action: doubleTap\n";
    let rec = execute(
        &mut f,
        d.path(),
        None,
        "A1",
        &json!({"device": "A1"}),
        None,
        parse_request(&json!({"plan": yaml, "run": "double_xy"})).expect("request"),
    )
    .expect("run");
    assert_eq!(rec["status"], "passed", "{rec}");
    let taps = calls_of(&f, "tap");
    assert_eq!(taps.len(), 2);
    assert!(taps[0].get("wait_settled").is_none() && taps[1].get("wait_settled").is_some(), "{taps:?}");
}

/// The other multi-call steps: a `sendKeys` taps its field once and then types, which is no tap sequence.
#[test]
fn a_tap_that_a_step_follows_with_a_non_tap_call_still_waits() {
    let d = dir("plan-sendkeys");
    let mut f = Fake { ..Fake::default() };
    let yaml = "name: k\nsteps:\n  - tool: sendKeys\n    text: Settings\n    commands:\n      - action: type\n        text: hi\n";
    let _ = execute(
        &mut f,
        d.path(),
        None,
        "A1",
        &json!({"device": "A1"}),
        None,
        parse_request(&json!({"plan": yaml, "run": "keys_run"})).expect("request"),
    );
    let taps = calls_of(&f, "tap");
    assert_eq!(taps.len(), 1, "{:?}", f.calls);
    assert!(taps[0].get("wait_settled").is_some(), "{taps:?}");
}

/// An error that doesn't say the gesture was held back (an `adb input` timeout, the connection
/// failing after the action was written) may follow a gesture that landed: the message says so and
/// tells the caller to observe, never "not sent".
#[test]
fn plan_run_a_cancel_with_an_error_that_may_follow_a_landed_gesture_says_it_may_have_been_sent() {
    for (tag, error) in [
        ("adb_timeout", "adb: `input tap 1 2` timed out after 15s".to_owned()),
        ("may_run", format!("{}: the connection failed after `tap` was sent", sim_android::ui::MAY_HAVE_RUN)),
    ] {
        let d = dir(tag);
        let mut f = Fake { tap_cancels: Some((tag.into(), d.path().to_owned(), error, 1)), ..Fake::default() };
        let rec = go(&mut f, d.path(), tag, "name: t\nsteps:\n  - tool: tapOn\n    text: Settings\n");
        assert_eq!(rec["status"], "canceled", "{rec}");
        let e = rec["steps"][0]["error"].as_str().unwrap_or_default();
        assert!(e.contains("may or may not have been sent") && e.contains("observe before retrying"), "{e}");
        assert!(!e.contains("it was not sent"), "{e}");
    }
}

/// The first attempt's tap and the first half of a double tap went out: the message of a cancel on
/// the next call says so, for the whole step.
#[test]
fn plan_run_a_cancel_reports_what_the_whole_step_already_sent() {
    let d = dir("plan-step-sent");
    let not_sent = format!("{}: canceled before the gesture", sim_android::ui::NOT_SENT);
    // A retry: the first attempt's tap failed (it may have landed), the second is canceled.
    let mut f =
        Fake { tap_failures: 1, tap_cancels: Some(("step_retry".into(), d.path().to_owned(), not_sent.clone(), 2)), ..Fake::default() };
    let rec = go(&mut f, d.path(), "step_retry", "name: t\nsteps:\n  - tool: tapOn\n    text: Settings\n    retries: 1\n");
    assert_eq!(rec["status"], "canceled", "{rec}");
    let e = rec["steps"][0]["error"].as_str().unwrap_or_default();
    assert!(e.contains("it was not sent") && e.contains("1 earlier call(s) of this step may have been sent"), "{e}");
    // A double tap: the first tap was answered, the second is canceled.
    let mut f = Fake { tap_cancels: Some(("step_double".into(), d.path().to_owned(), not_sent, 2)), ..Fake::default() };
    let rec = go(&mut f, d.path(), "step_double", "name: t\nsteps:\n  - tool: tapOn\n    text: Settings\n    action: doubleTap\n");
    assert_eq!(rec["status"], "canceled", "{rec}");
    let e = rec["steps"][0]["error"].as_str().unwrap_or_default();
    assert!(e.contains("1 earlier call(s) of this step were sent"), "{e}");
}

/// A cancel during the capture after a failed step leaves the step failed with its own error, and
/// the run `failed`.
#[test]
fn plan_run_a_cancel_during_the_failure_capture_keeps_the_failure() {
    let d = dir("plan-capture-cancel");
    // Observe 1 is the lookup (no such element: the step fails); the cancel comes in observe 2, the capture.
    let mut f = Fake {
        file_cancel_on_observe: Some(("capture_cancel".into(), d.path().to_owned(), 2)),
        fail_observe_when_canceled: true,
        ..Fake::default()
    };
    let rec = go(&mut f, d.path(), "capture_cancel", "name: t\nsteps:\n  - tool: highlight\n    text: Missing\n");
    assert_eq!(rec["steps"][0]["status"], "failed", "{rec}");
    assert!(rec["steps"][0]["error"].as_str().is_some_and(|e| e.contains("no element matches")), "{rec}");
    assert_eq!(rec["status"], "failed", "{rec}");
}

/// A search swipe's own reads end by the search's `maxTime`, like its observes do.
#[test]
fn plan_run_look_for_swipes_run_under_the_time_left() {
    let mut f = Scroller::new(false, 400);
    let yaml = "name: s\nsteps:\n  - tool: swipeOn\n    direction: up\n    lookFor:\n      text: Row 399\n      maxTime: 8000\n      maxSwipes: 2\n";
    let _ = scrolled(&mut f, "swipe_bound", yaml);
    let left = f.swipe_bounds.first().copied().flatten().expect("the swipe ran under a start bound");
    assert!(left > Duration::from_secs(4) && left <= Duration::from_secs(8), "{left:?}");
}

/// #4601: a plain `observe` step that a cancel cuts ends the run `canceled`, once, even with
/// `retries`; the failure capture's own cancel still leaves the run `failed`.
#[test]
fn plan_run_a_cancel_in_an_observe_step_ends_canceled_once_even_with_retries() {
    for (tag, retries) in [("obs_plain", ""), ("obs_retry", "    retries: 2\n")] {
        let d = dir(tag);
        let mut f = Fake {
            file_cancel_on_observe: Some((tag.into(), d.path().to_owned(), 1)),
            fail_observe_when_canceled: true,
            ..Fake::default()
        };
        let rec = go(&mut f, d.path(), tag, &format!("name: t\nsteps:\n  - tool: observe\n{retries}"));
        assert_eq!(rec["status"], "canceled", "{rec}");
        assert_eq!(rec["steps"][0]["status"], "interrupted", "{rec}");
        assert_eq!(f.observes, 1, "never attempted again: {rec}");
    }
}

/// A cancel in a retry's lookup says what the first attempt's tap may have done.
#[test]
fn plan_run_a_cancel_in_a_retry_lookup_mentions_the_earlier_tap() {
    let d = dir("retry-lookup");
    let mut f = Fake {
        tap_failures: 1,
        file_cancel_on_observe: Some(("retry_lookup".into(), d.path().to_owned(), 2)),
        fail_observe_when_canceled: true,
        ..Fake::default()
    };
    let rec = go(&mut f, d.path(), "retry_lookup", "name: t\nsteps:\n  - tool: tapOn\n    text: Settings\n    retries: 1\n");
    assert_eq!(rec["status"], "canceled", "{rec}");
    let e = rec["steps"][0]["error"].as_str().unwrap_or_default();
    assert!(e.contains("1 earlier call(s) of this step may have been sent"), "{e}");
}

// ---- preTapStability (#4561) -------------------------------------------------------------------------

/// A screen with a Save button at `y`, and a progress bar when `loading`.
fn save_at(y: i64, loading: bool) -> Value {
    let mut kids =
        vec![json!({"key": "save", "role": "button", "label": "Save", "bounds": {"x": 100, "y": y, "width": 200, "height": 100},
        "native": {"text": "Save", "resource-id": "app:id/save", "flags": ["clickable", "enabled", "visible_to_user"]}, "children": []})];
    if loading {
        kids.push(json!({"key": "spin", "role": "group", "bounds": {"x": 0, "y": 0, "width": 50, "height": 50},
            "native": {"class": "android.widget.ProgressBar", "flags": ["enabled", "visible_to_user"]}, "children": []}));
    }
    let mut frame: Value = serde_json::from_str(FRAME).expect("frame");
    frame["windows"][0]["root"]["children"] = Value::Array(kids);
    frame
}

/// A device whose screen changes read by read; the last frame stays. It sends what it was asked.
struct Shots {
    frames: Vec<Value>,
    observes: usize,
    calls: Vec<(String, Value)>,
    /// Cancel this run on the Nth `observe`.
    cancel_at: Option<(String, usize)>,
    platform: PlanPlatform,
    /// The first N taps fail.
    fail_taps: usize,
    /// What each tap was handed as the screen its target was found in (#4649).
    found: Vec<Option<crate::act_around::Found>>,
    /// Whether the reads say a screen reader takes the touches, and whether each tap had an element for it (#6066).
    reader: bool,
    aimed: Vec<bool>,
    tap_error: String,
}

impl Shots {
    fn new(frames: Vec<Value>) -> Shots {
        Shots {
            frames,
            observes: 0,
            calls: vec![],
            cancel_at: None,
            platform: PlanPlatform::Android,
            fail_taps: 0,
            found: vec![],
            reader: false,
            aimed: vec![],
            tap_error: "tap refused".into(),
        }
    }

    fn sent(&self, method: &str) -> Vec<&Value> {
        self.calls.iter().filter(|(m, _)| m == method).map(|(_, a)| a).collect()
    }
}

impl Dispatch for Shots {
    fn call(&mut self, method: &str, args: &Value) -> Result<Value, String> {
        self.calls.push((method.to_owned(), args.clone()));
        match method {
            "observe" => {
                self.observes += 1;
                if self.reader {
                    reader_press::note(Takes::Yes);
                }
                if let Some((run, n)) = &self.cancel_at
                    && self.observes == *n
                {
                    cancel(&None, &json!({"run": run})).expect("cancel while running");
                }
                Ok(self.frames[(self.observes - 1).min(self.frames.len() - 1)].clone())
            }
            "tap" => {
                self.found.push(crate::act_around::take_found());
                self.aimed.push(reader_press::take_aim().is_some());
                if self.calls.iter().filter(|(m, _)| m == "tap").count() <= self.fail_taps {
                    Err(self.tap_error.clone())
                } else {
                    Ok(json!({"ok": true}))
                }
            }
            "launch" | "swipe" => Ok(json!({"ok": true})),
            other => Err(format!("fake: no method {other}")),
        }
    }

    fn platform(&mut self) -> Option<PlanPlatform> {
        Some(self.platform)
    }
}

const STABLE: &str = "name: s\nsteps:\n  - tool: tapOn\n    text: Save\n    preTapStability: true\n";
const PLAIN: &str = "name: s\nsteps:\n  - tool: tapOn\n    text: Save\n";

fn holding(f: &mut Shots, run: &str, yaml: &str) -> Value {
    let d = dir(run);
    let req = parse_request(&json!({"plan": yaml, "run": run})).expect("request");
    execute_on(f, d.path(), None, "A1", &json!({"device": "A1"}), None, req, &mut Ticks::default()).expect("run")
}

#[test]
fn pre_tap_stability_taps_where_a_list_that_repopulated_settled() {
    // The step's own look finds Save at 200; the list repopulates and it sits at 600 from then on.
    let mut f = Shots::new(vec![save_at(200, false), save_at(600, false), save_at(600, false)]);
    let rec = holding(&mut f, "stable_moves", STABLE);
    assert_eq!(rec["status"], "passed", "{rec}");
    let tap = f.sent("tap")[0];
    assert_eq!(
        (tap["x"].as_i64(), tap["y"].as_i64()),
        (Some(200), Some(650)),
        "the center of where it settled, not where it was first seen"
    );
    assert_eq!(f.observes, 3);
}

#[test]
fn pre_tap_stability_never_taps_a_target_that_never_holds_or_vanishes() {
    // Drifting 40 px a read: no two reads agree. 150 ms a pause on a clock that only the pauses move.
    let drift: Vec<Value> = (0..400).map(|i| save_at(100 + 40 * i, false)).collect();
    let mut f = Shots::new(drift);
    let rec = holding(&mut f, "stable_drift", STABLE);
    assert_eq!(rec["status"], "failed", "{rec}");
    assert!(rec["steps"][0]["error"].as_str().is_some_and(|e| e.contains("stable bounds") && e.contains("selector")), "{rec}");
    assert!(f.sent("tap").is_empty(), "nothing is tapped on the first look's coordinates");
    // 2.5 s at 150 ms a pause, with the grace reads and the step's own look.
    assert!((10..=25).contains(&f.observes), "{}", f.observes);
    let mut gone = save_at(200, false);
    gone["windows"][0]["root"]["children"] = json!([]);
    let mut f = Shots::new(vec![save_at(200, false), gone]);
    let rec = holding(&mut f, "stable_gone", STABLE);
    assert_eq!(rec["status"], "failed", "{rec}");
    assert!(f.sent("tap").is_empty());
}

#[test]
fn pre_tap_stability_waits_longer_while_a_loading_indicator_shows() {
    let drift = |loading: bool| (0..400).map(|i| save_at(100 + 40 * i, loading)).collect::<Vec<_>>();
    let mut plain = Shots::new(drift(false));
    holding(&mut plain, "stable_plain", STABLE);
    let mut loading = Shots::new(drift(true));
    holding(&mut loading, "stable_loading", STABLE);
    assert!(loading.observes > 3 * plain.observes, "{} reads with the bar, {} without", loading.observes, plain.observes);
    assert!(loading.sent("tap").is_empty());
}

#[test]
fn pre_tap_stability_cancel_between_reads_sends_nothing_and_says_so() {
    let drift: Vec<Value> = (0..400).map(|i| save_at(100 + 40 * i, false)).collect();
    let mut f = Shots::new(drift);
    f.cancel_at = Some(("stable_cancel".into(), 3));
    let rec = holding(&mut f, "stable_cancel", &format!("{STABLE}  - tool: pressButton\n    button: home\n"));
    assert_eq!(rec["status"], "canceled", "{rec}");
    assert_eq!(f.observes, 3, "no read after the cancel");
    assert!(f.sent("tap").is_empty() && f.sent("button").is_empty(), "{:?}", f.calls);
    assert!(rec["steps"][0]["error"].as_str().is_some_and(|e| e.contains("nothing was sent")), "{rec}");
}

#[test]
fn pre_tap_stability_names_the_window_that_covers_the_target() {
    let settings: Value = serde_json::from_str(include_str!("../../sim-core/testdata/observe/android-settings-api36.json")).expect("json");
    let dialog: Value =
        serde_json::from_str(include_str!("../../sim-a11y/testdata/a11y-observe-android-api36-permission.json")).expect("json");
    let mut covered = settings.clone();
    let mut window = dialog["windows"][0].clone();
    let band = json!({"x": 0, "y": 563, "width": 1080, "height": 206});
    (window["layer"], window["bounds"], window["root"]["bounds"]) = (json!(1), band.clone(), band);
    covered["windows"].as_array_mut().expect("windows").insert(0, window);
    let mut f = Shots::new(vec![settings, covered]);
    let yaml = "name: c\nsteps:\n  - tool: tapOn\n    text: Network & internet\n    preTapStability: true\n";
    let rec = holding(&mut f, "stable_covered", yaml);
    assert_eq!(rec["status"], "failed", "{rec}");
    let error = rec["steps"][0]["error"].as_str().expect("error");
    assert!(error.contains("covered") && error.contains("alert window 11"), "{error}");
    assert!(f.sent("tap").is_empty());
}

#[test]
fn without_pre_tap_stability_the_calls_and_the_point_are_what_they_were() {
    for (i, yaml) in [PLAIN, "name: s\nsteps:\n  - tool: tapOn\n    text: Save\n    preTapStability: false\n"].into_iter().enumerate() {
        let mut f = Shots::new(vec![save_at(200, false), save_at(600, false)]);
        let rec = holding(&mut f, &format!("stable_off_{i}"), yaml);
        assert_eq!(rec["status"], "passed", "{rec}");
        let methods: Vec<&str> = f.calls.iter().map(|(m, _)| m.as_str()).collect();
        assert_eq!(methods, ["observe", "tap"], "one read, one tap");
        let tap = f.sent("tap")[0];
        assert_eq!((tap["x"].as_i64(), tap["y"].as_i64()), (Some(200), Some(250)));
    }
}

#[test]
fn pre_tap_stability_is_ignored_on_ios_and_the_tap_goes_as_before() {
    // The plan is mapped for the device's platform: iOS leaves the key unread.
    let mut f = Shots::new(vec![save_at(200, false), save_at(600, false)]);
    f.platform = PlanPlatform::Ios;
    let rec = holding(&mut f, "stable_ios", STABLE);
    assert_eq!(rec["status"], "passed", "{rec}");
    let methods: Vec<&str> = f.calls.iter().map(|(m, _)| m.as_str()).collect();
    assert_eq!(methods, ["observe", "tap"]);
    assert_eq!(f.sent("tap")[0]["y"].as_i64(), Some(250));
}

/// A device that answers no platform while the plan is mapped and iOS after: the run-time check.
struct LateIos(Shots, bool);

impl Dispatch for LateIos {
    fn call(&mut self, method: &str, args: &Value) -> Result<Value, String> {
        self.0.call(method, args)
    }

    fn platform(&mut self) -> Option<PlanPlatform> {
        std::mem::replace(&mut self.1, true).then_some(PlanPlatform::Ios)
    }
}

#[test]
fn pre_tap_stability_on_a_device_that_is_not_android_taps_as_before() {
    let mut f = LateIos(Shots::new(vec![save_at(200, false), save_at(600, false)]), false);
    let d = dir("stable_late_ios");
    let req = parse_request(&json!({"plan": STABLE, "run": "stable_late_ios"})).expect("request");
    let rec = execute_on(&mut f, d.path(), None, "A1", &json!({"device": "A1"}), None, req, &mut Ticks::default()).expect("run");
    assert_eq!(rec["status"], "passed", "{rec}");
    let methods: Vec<&str> = f.0.calls.iter().map(|(m, _)| m.as_str()).collect();
    assert_eq!(methods, ["observe", "tap"], "one read, as without the option");
    assert_eq!(f.0.sent("tap")[0]["y"].as_i64(), Some(250));
}

#[test]
fn pre_tap_stability_on_a_tap_at_a_point_is_ignored() {
    let mut f = Shots::new(vec![save_at(200, false)]);
    let yaml = "name: s\nsteps:\n  - tool: tapOn\n    x: 10\n    y: 20\n    preTapStability: true\n";
    let rec = holding(&mut f, "stable_xy", yaml);
    assert_eq!(rec["status"], "passed", "{rec}");
    assert_eq!((f.observes, f.sent("tap").len()), (0, 1));
}

#[test]
fn a_cancel_in_the_wait_of_a_retried_tap_does_not_say_nothing_was_sent_after_one_may_have_been() {
    let drift: Vec<Value> = (0..400).map(|i| save_at(100 + 40 * i, false)).collect();
    let mut stable = vec![save_at(200, false), save_at(600, false), save_at(600, false)];
    stable.extend(drift);
    let mut f = Shots::new(stable);
    f.fail_taps = 1;
    // The first attempt holds, taps and the tap fails (it may have landed); the second waits on a
    // drifting target and is canceled at its second read.
    f.cancel_at = Some(("stable_retry".into(), 5));
    let yaml = "name: s\nsteps:\n  - tool: tapOn\n    text: Save\n    preTapStability: true\n    retries: 1\n";
    let rec = holding(&mut f, "stable_retry", yaml);
    assert_eq!(rec["status"], "canceled", "{rec}");
    let error = rec["steps"][0]["error"].as_str().expect("error");
    assert!(error.contains("no tap was sent for this element") && error.contains("may have been sent"), "{error}");
    assert!(!error.contains("nothing was sent"), "{error}");
    assert_eq!(f.sent("tap").len(), 1);
}

#[test]
fn a_double_tap_waits_for_the_target_once_before_the_first_tap() {
    let yaml = "name: d\nsteps:\n  - tool: tapOn\n    text: Save\n    action: doubleTap\n    preTapStability: true\n";
    let mut f = Shots::new(vec![save_at(200, false), save_at(600, false), save_at(600, false)]);
    let rec = holding(&mut f, "stable_double", yaml);
    assert_eq!(rec["status"], "passed", "{rec}");
    let methods: Vec<&str> = f.calls.iter().map(|(m, _)| m.as_str()).collect();
    // The step's look and two reads for the first tap, one look for the second, none of them held up.
    assert_eq!(methods, ["observe", "observe", "observe", "tap", "observe", "tap"]);
}

// ---- ensureTap (#4630) -------------------------------------------------------------------------------

const ENSURE: &str = "name: e\nsteps:\n  - tool: tapOn\n    text: Save\n    ensureTap: true\n";

#[test]
fn ensure_tap_waits_for_a_target_that_moves_then_taps_it_with_the_retry_flag() {
    let mut f = Shots::new(vec![save_at(200, false), save_at(600, false), save_at(600, false)]);
    let rec = holding(&mut f, "ensure_moves", ENSURE);
    assert_eq!(rec["status"], "passed", "{rec}");
    let methods: Vec<&str> = f.calls.iter().map(|(m, _)| m.as_str()).collect();
    assert_eq!(methods, ["observe", "observe", "observe", "tap"], "the step's look, two agreeing reads, one tap");
    let tap = f.sent("tap")[0];
    assert_eq!((tap["x"].as_i64(), tap["y"].as_i64()), (Some(200), Some(650)), "where it settled");
    assert_eq!(tap["retry_if_no_change"], json!(true), "{tap}");
    assert!(rec["steps"][0]["ignored"].as_array().is_none_or(Vec::is_empty), "{rec}");
}

#[test]
fn ensure_tap_overrides_a_false_pre_tap_stability_or_retry_as_automobile_does() {
    let yaml =
        "name: e\nsteps:\n  - tool: tapOn\n    text: Save\n    ensureTap: true\n    preTapStability: false\n    retryIfNoChange: false\n";
    let mut f = Shots::new(vec![save_at(200, false), save_at(600, false), save_at(600, false)]);
    let rec = holding(&mut f, "ensure_over", yaml);
    assert_eq!(rec["status"], "passed", "{rec}");
    assert_eq!(f.observes, 3);
    assert_eq!(f.sent("tap")[0]["retry_if_no_change"], json!(true));
}

#[test]
fn ensure_tap_never_taps_a_target_that_never_holds() {
    let drift: Vec<Value> = (0..400).map(|i| save_at(100 + 40 * i, false)).collect();
    let mut f = Shots::new(drift);
    let rec = holding(&mut f, "ensure_drift", ENSURE);
    assert_eq!(rec["status"], "failed", "{rec}");
    assert!(f.sent("tap").is_empty());
}

#[test]
fn ensure_tap_false_sends_what_a_tapon_without_the_key_sends() {
    let yaml = "name: e\nsteps:\n  - tool: tapOn\n    text: Save\n    ensureTap: false\n";
    let mut sent = Vec::new();
    for (i, y) in [PLAIN, yaml].into_iter().enumerate() {
        let mut f = Shots::new(vec![save_at(200, false), save_at(600, false)]);
        let rec = holding(&mut f, &format!("ensure_off_{i}"), y);
        assert_eq!(rec["status"], "passed", "{rec}");
        sent.push(f.calls.clone());
    }
    assert_eq!(sent[0], sent[1]);
    let methods: Vec<&str> = sent[0].iter().map(|(m, _)| m.as_str()).collect();
    assert_eq!(methods, ["observe", "tap"]);
    assert!(sent[0][1].1.get("retry_if_no_change").is_none(), "{:?}", sent[0][1]);
}

#[test]
fn ensure_tap_on_ios_taps_as_before_with_no_retry_key() {
    let mut f = Shots::new(vec![save_at(200, false), save_at(600, false)]);
    f.platform = PlanPlatform::Ios;
    let rec = holding(&mut f, "ensure_ios", ENSURE);
    assert_eq!(rec["status"], "passed", "{rec}");
    let methods: Vec<&str> = f.calls.iter().map(|(m, _)| m.as_str()).collect();
    assert_eq!(methods, ["observe", "tap"]);
    assert!(f.sent("tap")[0].get("retry_if_no_change").is_none());
    // A device that is only found not to be Android when the step runs: the same.
    let mut f = LateIos(Shots::new(vec![save_at(200, false), save_at(600, false)]), false);
    let d = dir("ensure_late_ios");
    let req = parse_request(&json!({"plan": ENSURE, "run": "ensure_late_ios"})).expect("request");
    execute_on(&mut f, d.path(), None, "A1", &json!({"device": "A1"}), None, req, &mut Ticks::default()).expect("run");
    assert!(f.0.sent("tap")[0].get("retry_if_no_change").is_none());
    assert_eq!(f.0.observes, 1);
}

#[test]
fn ensure_tap_on_a_double_tap_retries_the_pair_and_never_one_tap() {
    let yaml = "name: d\nsteps:\n  - tool: tapOn\n    text: Save\n    action: doubleTap\n    ensureTap: true\n";
    // The screen never changes: after the pair's stability reads (the last is what the pair is judged against,
    // #4649, so no read before the pair), the two taps (the second with its own look), the judging read, and the
    // whole pair again.
    let mut f = Shots::new(vec![save_at(200, false), save_at(600, false), save_at(600, false)]);
    let rec = holding(&mut f, "ensure_double", yaml);
    assert_eq!(rec["status"], "passed", "{rec}");
    let methods: Vec<&str> = f.calls.iter().map(|(m, _)| m.as_str()).collect();
    assert_eq!(
        &methods[..10],
        ["observe", "observe", "observe", "tap", "observe", "tap", "observe", "tap", "tap", "observe"],
        "{methods:?}"
    );
    // `tap`'s own retry would send one tap again: neither call carries the key, and the first tap's wait is none.
    assert!(f.sent("tap").iter().all(|t| t.get("retry_if_no_change").is_none() && t.get("wait_settled").is_none()), "{:?}", f.sent("tap"));
    let taps = f.sent("tap");
    assert_eq!(taps.len(), 4);
    assert_eq!((taps[2], taps[3]), (taps[0], taps[1]), "the same pair, the same points");
}

#[test]
fn ensure_tap_on_a_long_press_keeps_the_hold_and_asks_for_the_retry() {
    let yaml = "name: l\nsteps:\n  - tool: tapOn\n    text: Save\n    action: longPress\n    duration: 700\n    ensureTap: true\n";
    let mut f = Shots::new(vec![save_at(200, false), save_at(200, false), save_at(200, false)]);
    let rec = holding(&mut f, "ensure_long", yaml);
    assert_eq!(rec["status"], "passed", "{rec}");
    let tap = f.sent("tap")[0];
    assert_eq!((tap["hold_ms"].as_i64(), tap["retry_if_no_change"].clone()), (Some(700), json!(true)));
}

// ---- A double tap's retry as AutoMobile's (#4639), on a clock the test moves ------------------------------

/// The fake clock, in ms. A sleep past `cancel_at` cancels the run `run`.
#[derive(Clone, Default)]
struct Wall {
    now: std::rc::Rc<std::cell::Cell<u64>>,
    cancel: Option<(String, u64)>,
}

impl Clock for Wall {
    fn now_ms(&mut self) -> u64 {
        self.now.get()
    }

    fn sleep_ms(&mut self, ms: u64) {
        self.now.set(self.now.get() + ms);
        if let Some((run, at)) = &self.cancel
            && self.now.get() >= *at
        {
            cancel(&None, &json!({"run": run})).expect("cancel while running");
        }
    }
}

/// A device whose Save button is at 200 until `change_after` ms after the pair's second tap, then at `after`
/// (a button that moved, or gone: `None`), and whose reads take `read_cost` ms once the pair went out.
struct Timed {
    clock: Wall,
    change_after: Option<u64>,
    after: Option<i64>,
    read_cost: u64,
    calls: Vec<(String, Value)>,
    /// The time of each tap, and the answer limit each `observe` ran under.
    tap_at: Vec<u64>,
    limits: Vec<u64>,
    /// How long a tap call takes, in ms.
    tap_cost: u64,
    /// How long an `observe` takes between the two taps (the second tap's own lookup), in ms.
    look_cost: u64,
}

impl Timed {
    fn new(clock: &Wall, change_after: Option<u64>) -> Timed {
        Timed {
            clock: clock.clone(),
            change_after,
            after: Some(600),
            read_cost: 0,
            calls: vec![],
            tap_at: vec![],
            limits: vec![],
            tap_cost: 0,
            look_cost: 0,
        }
    }

    fn methods(&self) -> Vec<&str> {
        self.calls.iter().map(|(m, _)| m.as_str()).collect()
    }
}

impl Dispatch for Timed {
    fn call(&mut self, method: &str, args: &Value) -> Result<Value, String> {
        self.calls.push((method.to_owned(), args.clone()));
        let now = self.clock.now.get();
        match method {
            "tap" => {
                self.tap_at.push(now);
                self.clock.now.set(now + self.tap_cost);
                Ok(json!({"ok": true}))
            }
            "observe" => {
                let limit = sim_android::ui::answer_limit().as_millis() as u64;
                self.limits.push(limit);
                let cost = match self.tap_at.len() {
                    0 => 0,
                    1 => self.look_cost,
                    _ => self.read_cost,
                };
                self.clock.now.set(now + cost.min(limit));
                if cost > limit {
                    return Err(format!("the UI server didn't answer `observe` within {limit}ms"));
                }
                let now = self.clock.now.get();
                let changed = self.tap_at.get(1).zip(self.change_after).is_some_and(|(t, after)| now >= t + after);
                Ok(match (changed, self.after) {
                    (true, None) => {
                        let mut f = save_at(200, false);
                        f["windows"][0]["root"]["children"] = json!([]);
                        f
                    }
                    (true, Some(y)) => save_at(y, false),
                    (false, _) => save_at(200, false),
                })
            }
            other => Err(format!("fake: no method {other}")),
        }
    }

    fn platform(&mut self) -> Option<PlanPlatform> {
        Some(PlanPlatform::Android)
    }
}

/// `retryIfNoChange` alone on a `doubleTap`, with (the default) or without the wait, on `f`.
fn pair_run(f: &mut Timed, tag: &str, clock: &mut Wall, wait: bool) -> Value {
    let d = dir(tag);
    let yaml = "name: d\nsteps:\n  - tool: tapOn\n    text: Save\n    action: doubleTap\n    retryIfNoChange: true\n";
    let mut req = json!({"plan": yaml, "run": tag});
    if !wait {
        req["wait_settled"] = json!(false);
    }
    execute_on(f, d.path(), None, "A1", &json!({"device": "A1"}), None, parse_request(&req).expect("request"), clock).expect("run")
}

#[test]
fn a_double_tap_on_a_screen_that_changes_at_200_ms_is_not_retried() {
    for (wait, added) in [(false, 100 + 300), (true, 100 + 450)] {
        let mut clock = Wall::default();
        let mut f = Timed::new(&clock, Some(200));
        let rec = pair_run(&mut f, &format!("pair_200_{wait}"), &mut clock, wait);
        assert_eq!(rec["status"], "passed", "{rec}");
        assert_eq!(f.tap_at, [0, 100], "wait {wait}: the pair once, 100 ms apart");
        assert_eq!(clock.now.get(), added, "wait {wait}");
        // The look (the pair is judged against it, #4649), the second tap's look, the judging read (and the wait's second).
        let want: &[&str] = if wait {
            &["observe", "tap", "observe", "tap", "observe", "observe"]
        } else {
            &["observe", "tap", "observe", "tap", "observe"]
        };
        assert_eq!(f.methods(), want, "wait {wait}");
    }
}

/// One read at 300 ms is the whole judgment: a screen that changes at 400 ms is "unchanged", and the
/// pair is sent again, both taps, 100 ms after that read with nothing between them.
#[test]
fn a_double_tap_on_a_screen_that_changes_at_400_ms_is_retried_as_a_pair() {
    for (wait, added) in [(false, 600), (true, 600 + 200 + 150)] {
        let mut clock = Wall::default();
        let mut f = Timed::new(&clock, Some(400));
        let rec = pair_run(&mut f, &format!("pair_400_{wait}"), &mut clock, wait);
        assert_eq!(rec["status"], "passed", "{rec}");
        assert_eq!(f.tap_at, [0, 100, 500, 600], "wait {wait}: the pair again 100 ms after the read at 300, its taps 100 ms apart");
        assert_eq!(clock.now.get(), added, "wait {wait}");
        let m = f.methods();
        let again = m.iter().rposition(|x| *x == "tap").expect("tap");
        assert_eq!((m[again - 1], m[again]), ("tap", "tap"), "no read between the sent-again pair's two taps: {m:?}");
        // Neither tap of either pair asked for `tap`'s own retry, or waited by itself.
        assert!(
            f.calls
                .iter()
                .filter(|(m, _)| m == "tap")
                .all(|(_, a)| a.get("retry_if_no_change").is_none() && a.get("wait_settled").is_none())
        );
    }
}

#[test]
fn a_double_tap_on_a_screen_that_never_changes_is_retried_once() {
    for wait in [false, true] {
        let mut clock = Wall::default();
        let mut f = Timed::new(&clock, None);
        let rec = pair_run(&mut f, &format!("pair_never_{wait}"), &mut clock, wait);
        assert_eq!(rec["status"], "passed", "{rec}");
        assert_eq!(f.tap_at.len(), 4, "the pair twice and no more");
        assert_eq!(clock.now.get(), if wait { 950 } else { 600 });
    }
}

#[test]
fn a_double_tap_whose_judging_read_runs_out_is_not_retried_and_does_not_fail() {
    for wait in [false, true] {
        let mut clock = Wall::default();
        let mut f = Timed::new(&clock, None);
        f.read_cost = 15_000;
        let rec = pair_run(&mut f, &format!("pair_cut_{wait}"), &mut clock, wait);
        assert_eq!(rec["status"], "passed", "{rec}");
        assert_eq!(f.tap_at.len(), 2, "wait {wait}: it is unclear whether the screen changed");
        assert_eq!(clock.now.get(), 100 + 300 + 1500, "the read costs the 1500 ms it was given");
        // The look, the read before the pair and the second look have the reader's limit; the judging read 1500 ms.
        assert_eq!(f.limits.last(), Some(&1500), "{:?}", f.limits);
        assert_eq!(f.limits.iter().filter(|l| **l == 1500).count(), 1, "one bounded read, and none after it: {:?}", f.limits);
    }
}

/// The target is gone or has moved: the tree changed, so the pair isn't sent to where it was.
#[test]
fn a_double_tap_whose_target_is_gone_or_moved_is_not_retried() {
    for after in [None, Some(900)] {
        for wait in [false, true] {
            let mut clock = Wall::default();
            let mut f = Timed::new(&clock, Some(100));
            f.after = after;
            let rec = pair_run(&mut f, &format!("pair_gone_{}_{wait}", after.is_some()), &mut clock, wait);
            assert_eq!(rec["status"], "passed", "{rec}");
            assert_eq!(f.tap_at.len(), 2, "after {after:?}, wait {wait}");
        }
    }
}

#[test]
fn a_cancel_before_the_pair_is_sent_again_sends_nothing_more_and_says_the_pair_was_sent() {
    for wait in [false, true] {
        let tag = format!("pair_cancel_{wait}");
        let mut clock = Wall { cancel: Some((tag.clone(), 350)), ..Wall::default() };
        let mut f = Timed::new(&clock, None);
        let rec = pair_run(&mut f, &tag, &mut clock, wait);
        assert_eq!(rec["status"], "canceled", "{rec}");
        assert_eq!(f.tap_at.len(), 2, "wait {wait}: no tap after the cancel");
        let said = rec["steps"][0]["error"].as_str().or(rec["error"].as_str()).unwrap_or_default().to_owned();
        assert!(said.contains("already sent"), "{rec}");
    }
}

/// The first tap of a pair that fails, or its second, is a step that may have done something: no retry.
#[test]
fn a_double_tap_with_a_failed_tap_is_not_retried() {
    struct Refuse(Timed, usize);
    impl Dispatch for Refuse {
        fn call(&mut self, method: &str, args: &Value) -> Result<Value, String> {
            if method == "tap" && self.0.tap_at.len() + 1 == self.1 {
                self.0.tap_at.push(0);
                return Err("tap refused".into());
            }
            self.0.call(method, args)
        }
        fn platform(&mut self) -> Option<PlanPlatform> {
            Some(PlanPlatform::Android)
        }
    }
    for nth in [1, 2] {
        let mut clock = Wall::default();
        let mut f = Refuse(Timed::new(&clock, None), nth);
        let d = dir(&format!("pair_refused_{nth}"));
        let yaml = "name: d\nsteps:\n  - tool: tapOn\n    text: Save\n    action: doubleTap\n    retryIfNoChange: true\n";
        let req = parse_request(&json!({"plan": yaml, "run": format!("pair_refused_{nth}")})).expect("request");
        let rec = execute_on(&mut f, d.path(), None, "A1", &json!({"device": "A1"}), None, req, &mut clock).expect("run");
        assert_eq!(rec["status"], "failed", "{rec}");
        assert_eq!(f.0.tap_at.len(), nth, "nothing is sent after the tap that failed");
        assert_eq!(clock.now.get(), if nth == 1 { 0 } else { 100 }, "no judging, no wait (the gap before the second tap only)");
    }
}

/// `retryIfNoChange` alone is read on an Android `tapOn` with a selector, and ignored where AutoMobile
/// doesn't read it (a tap at a point); `ensureTap` is still the other way in.
#[test]
fn retry_if_no_change_alone_asks_a_single_tap_for_the_retry_on_android_only() {
    let by_selector = "name: r\nsteps:\n  - tool: tapOn\n    text: Save\n    retryIfNoChange: true\n";
    let mut f = Shots::new(vec![save_at(200, false)]);
    let rec = holding(&mut f, "retry_alone", by_selector);
    assert_eq!(rec["status"], "passed", "{rec}");
    assert_eq!(f.sent("tap")[0]["retry_if_no_change"], json!(true));
    assert!(rec["steps"][0]["ignored"].as_array().is_none_or(Vec::is_empty), "{rec}");
    // At a point: not read (the mapping's tests say it is listed as ignored).
    let at_point = "name: r\nsteps:\n  - tool: tapOn\n    x: 10\n    y: 20\n    retryIfNoChange: true\n";
    let mut f = Shots::new(vec![save_at(200, false)]);
    let rec = holding(&mut f, "retry_point", at_point);
    assert!(f.sent("tap")[0].get("retry_if_no_change").is_none());
    assert_eq!(rec["status"], "passed", "{rec}");
    // On iOS: the same.
    let mut f = Shots::new(vec![save_at(200, false)]);
    f.platform = PlanPlatform::Ios;
    let rec = holding(&mut f, "retry_ios", by_selector);
    assert!(f.sent("tap")[0].get("retry_if_no_change").is_none());
    assert_eq!(rec["status"], "passed", "{rec}");
}

/// #4655: the two taps of a double tap are more than 40 ms apart, or `GestureDetector` sees two single taps.
#[test]
fn the_two_taps_of_the_steps_first_pair_are_100_ms_apart_with_no_retry_asked() {
    let mut clock = Wall::default();
    let mut f = Timed::new(&clock, Some(10));
    let d = dir("pair_gap_first");
    let yaml = "name: d\nsteps:\n  - tool: tapOn\n    text: Save\n    action: doubleTap\n";
    let req = parse_request(&json!({"plan": yaml, "run": "pair_gap_first", "wait_settled": false})).expect("request");
    let rec = execute_on(&mut f, d.path(), None, "A1", &json!({"device": "A1"}), None, req, &mut clock).expect("run");
    assert_eq!(rec["status"], "passed", "{rec}");
    assert_eq!(f.tap_at, [0, 100]);
}

/// The gap is counted from the first tap's end, less what has passed since (the second tap's own lookup):
/// a lookup that took the whole gap leaves no wait, and a slow first call doesn't add to it.
#[test]
fn what_has_passed_since_the_first_tap_counts_toward_the_gap() {
    let yaml = "name: d\nsteps:\n  - tool: tapOn\n    text: Save\n    action: doubleTap\n";
    for (tap_cost, look_cost, second) in [(0, 150, 150), (0, 30, 100), (150, 0, 250), (40, 40, 140)] {
        let tag = format!("pair_gap_{tap_cost}_{look_cost}");
        let mut clock = Wall::default();
        let mut f = Timed::new(&clock, Some(10));
        (f.tap_cost, f.look_cost) = (tap_cost, look_cost);
        let d = dir(&tag);
        let req = parse_request(&json!({"plan": yaml, "run": tag, "wait_settled": false})).expect("request");
        execute_on(&mut f, d.path(), None, "A1", &json!({"device": "A1"}), None, req, &mut clock).expect("run");
        assert_eq!(f.tap_at, [0, second], "first call {tap_cost} ms, lookup {look_cost} ms");
    }
}

#[test]
fn a_cancel_between_the_two_taps_sends_no_second_tap() {
    for retry in [false, true] {
        let tag = format!("pair_gap_cancel_{retry}");
        // During the first pair's gap (a sleep reaching 50 ms).
        let mut clock = Wall { cancel: Some((tag.clone(), 50)), ..Wall::default() };
        let mut f = Timed::new(&clock, None);
        let d = dir(&tag);
        let yaml = format!(
            "name: d\nsteps:\n  - tool: tapOn\n    text: Save\n    action: doubleTap\n{}",
            if retry { "    retryIfNoChange: true\n" } else { "" }
        );
        let req = parse_request(&json!({"plan": yaml, "run": tag})).expect("request");
        let rec = execute_on(&mut f, d.path(), None, "A1", &json!({"device": "A1"}), None, req, &mut clock).expect("run");
        assert_eq!(rec["status"], "canceled", "{rec}");
        assert_eq!(f.tap_at.len(), 1, "retry {retry}: the second tap is not sent");
    }
    // During the gap of the pair sent again: its first tap went, its second didn't.
    let tag = "pair_gap_cancel_again";
    let mut clock = Wall { cancel: Some((tag.into(), 550)), ..Wall::default() };
    let mut f = Timed::new(&clock, None);
    let rec = pair_run(&mut f, tag, &mut clock, false);
    assert_eq!(rec["status"], "canceled", "{rec}");
    assert_eq!(f.tap_at, [0, 100, 500], "{rec}");
}

// ---- a tap is judged against the frame its target was found in (#4649) -----------------------------------

fn print_of(frame: &Value) -> u64 {
    sim_core::act_retry::fingerprint_of(frame).expect("a frame")
}

#[test]
fn a_tap_with_the_retry_is_handed_the_last_frame_the_stability_loop_read() {
    // Found at 200, settled at 600: the tap is judged against the screen at 600, not the one looked at first.
    let mut f = Shots::new(vec![save_at(200, false), save_at(600, false), save_at(600, false)]);
    let rec = holding(&mut f, "found_stable", ENSURE);
    assert_eq!(rec["status"], "passed", "{rec}");
    let found = f.found[0].expect("handed over");
    assert_eq!(found.print, print_of(&save_at(600, false)));
    assert_ne!(found.print, print_of(&save_at(200, false)));
    assert!(!found.stock, "a reader's frame");
    // And the read before the tap is gone: the look and the two reads are all there is.
    assert_eq!(f.observes, 3);
}

#[test]
fn a_tap_without_stability_is_handed_the_step_s_own_look() {
    let mut f = Shots::new(vec![save_at(200, false)]);
    let yaml = "name: r\nsteps:\n  - tool: tapOn\n    text: Save\n    retryIfNoChange: true\n";
    let rec = holding(&mut f, "found_look", yaml);
    assert_eq!(rec["status"], "passed", "{rec}");
    assert_eq!(f.found[0].map(|t| t.print), Some(print_of(&save_at(200, false))));
}

#[test]
fn a_tap_that_asks_no_retry_is_handed_nothing_and_neither_is_a_tap_at_a_point() {
    let mut f = Shots::new(vec![save_at(200, false)]);
    holding(&mut f, "found_none", PLAIN);
    assert_eq!(f.found, [None]);
    let mut f = Shots::new(vec![save_at(200, false)]);
    let at_point = "name: r\nsteps:\n  - tool: tapOn\n    x: 10\n    y: 20\n    retryIfNoChange: true\n";
    holding(&mut f, "found_point", at_point);
    assert_eq!(f.found, [None], "a point has no hierarchy it came from");
}

#[test]
fn a_frame_found_for_one_step_is_not_handed_to_the_next() {
    let yaml = "name: r\nsteps:\n  - tool: tapOn\n    text: Save\n    retryIfNoChange: true\n  - tool: tapOn\n    text: Save\n";
    let mut f = Shots::new(vec![save_at(200, false)]);
    holding(&mut f, "found_next", yaml);
    assert_eq!((f.found[0].is_some(), f.found[1]), (true, None));
}

/// A device row names its runtime, not a release: the release is the runtime's, as `session_open`
/// matches it, so one requirement picks a device and then runs on it (#2468).
#[cfg(unix)]
#[test]
fn a_plans_os_requirement_is_checked_against_the_devices_runtime() {
    let (mut s, _root) = crate::methods::tests::short_android_session("plan-os");
    let image = "system-images;android-36;google_apis;arm64-v8a";
    crate::methods::call(&mut s, "create", &json!({"platform": "android", "name": "pixel", "system_image": image})).expect("create");
    let facts = Live::new(&mut s, json!("pixel")).facts("pixel");
    assert_eq!(facts.os_version.as_deref(), Some("16"));
    let runtimes =
        json!([{"identifier": "ios-27-2", "name": "iOS 27.2", "version": "27.2", "build": "1", "available": true, "platform": "ios"}]);
    assert_eq!(release_of(&json!({"runtime_id": "ios-27-2"}), &runtimes).as_deref(), Some("27.2"));
    assert_eq!(release_of(&json!({"runtime_id": "gone"}), &runtimes), None);
    assert_eq!(release_of(&json!({}), &json!([{"name": "x"}])), None);
}

// ---- ensureChecked and ignored keys (#5109) ---------------------------------------------------------

#[test]
fn ensure_checked_goes_to_tap_with_the_selector_and_ignored_keys_are_in_the_record() {
    let yaml = "name: c\nsteps:\n  - tool: tapOn\n    text: Save\n    ensureChecked: true\n    preTapStability: true\n";
    let mut f = Shots::new(vec![save_at(200, false)]);
    let rec = holding(&mut f, "ensure_checked", yaml);
    assert_eq!(rec["status"], "passed", "{rec}");
    let tap = f.sent("tap")[0];
    assert_eq!((&tap["selector"], &tap["ensure_checked"], tap.get("x")), (&json!({"text": "Save"}), &json!(true), None), "{tap}");
    assert_eq!(rec["steps"][0]["ignored"], json!(["preTapStability"]), "{rec}");
}

#[test]
fn the_runs_retry_is_not_asked_of_a_tap_with_ensure_checked() {
    // `tap` refuses the two together: a second tap would flip the toggle back.
    let retry = |run: &str, key: &str| {
        let yaml = format!("name: c\nsteps:\n  - tool: tapOn\n    text: Save\n{key}");
        let mut f = Shots::new(vec![save_at(200, false)]);
        let d = dir(run);
        let req = parse_request(&json!({"plan": yaml, "run": run, "retry_if_no_change": true})).expect("request");
        let rec = execute_on(&mut f, d.path(), None, "A1", &json!({"device": "A1"}), None, req, &mut Ticks::default()).expect("run");
        assert_eq!(rec["status"], "passed", "{rec}");
        f.sent("tap")[0].get("retry_if_no_change").cloned()
    };
    assert_eq!(retry("retry_toggle", "    ensureChecked: true\n"), None);
    assert_eq!(retry("retry_plain", ""), Some(json!(true)), "any other tap is asked");
}

#[test]
fn send_keys_looks_its_field_up_as_type_does() {
    // A caption "Save" at 200, and a field of that hint at 600 (#5113).
    let mut frame = save_at(200, false);
    let kids = frame["windows"][0]["root"]["children"].as_array_mut().expect("children");
    let mut field = kids[0].clone();
    (field["key"], field["role"], field["label"], field["hint"]) = (json!("f"), json!("text_field"), Value::Null, json!("Save"));
    field["bounds"]["y"] = json!(600);
    field["native"]["text"] = Value::Null;
    field["native"]["hint"] = json!("Save");
    kids.push(field);
    let yaml = "name: k\nsteps:\n  - tool: sendKeys\n    text: Save\n    commands:\n      - action: type\n        text: hi\n";
    let mut f = Shots::new(vec![frame.clone()]);
    holding(&mut f, "send_keys_hint", yaml);
    assert_eq!(f.sent("tap")[0]["y"].as_i64(), Some(650), "the field");
    let mut f = Shots::new(vec![frame]);
    holding(&mut f, "tap_hint", PLAIN);
    assert_eq!(f.sent("tap")[0]["y"].as_i64(), Some(250), "a tap is the caption's");
}

#[test]
fn a_wait_for_absence_needs_a_read_of_the_app() {
    // The app's window comes back without its elements: nothing says "Save" is gone (#5111).
    let mut blank = save_at(200, false);
    blank["windows"][0]["root"] = Value::Null;
    let yaml = "name: a\nsteps:\n  - tool: observe\n    waitFor:\n      absent:\n        text: Save\n      timeout: 300\n";
    let rec = holding(&mut Shots::new(vec![blank]), "absent", yaml);
    assert_eq!(rec["status"], "failed", "{rec}");
    assert!(rec["steps"][0]["error"].as_str().is_some_and(|e| e.contains("not shown to be gone")), "{rec}");
}

// ---- The wait after a launch and a swipe (#4982) ----------------------------------------------------

/// `save_at` as the app `app` shows it.
fn save_in(app: &str, y: i64) -> Value {
    let mut frame = save_at(y, false);
    frame["windows"][0]["app"] = json!(app);
    frame
}

#[test]
fn a_launch_waits_for_the_apps_window_and_a_still_screen() {
    let yaml = "name: l\nsteps:\n  - tool: launchApp\n    appId: a.b\n  - tool: tapOn\n    text: Save\n";
    let mut f = Shots::new(vec![save_in("the.launcher", 200), save_in("a.b", 300), save_in("a.b", 600), save_in("a.b", 600)]);
    let rec = holding(&mut f, "launch_waits", yaml);
    assert_eq!(rec["status"], "passed", "{rec}");
    assert_eq!(f.sent("tap")[0]["y"].as_i64(), Some(650), "where it came to rest");
}

#[test]
fn a_swipe_waits_until_the_list_rests() {
    let yaml =
        "name: s\nsteps:\n  - tool: swipeAt\n    from: { x: 10, y: 900 }\n    to: { x: 10, y: 100 }\n  - tool: tapOn\n    text: Save\n";
    let moving = || vec![save_at(900, false), save_at(500, false), save_at(300, false), save_at(300, false)];
    let mut f = Shots::new(moving());
    assert_eq!(holding(&mut f, "swipe_waits", yaml)["status"], "passed");
    assert_eq!(f.sent("tap")[0]["y"].as_i64(), Some(350));
    // Turned off, the tap goes where the element was on the first read after the swipe's own.
    let mut f = Shots::new(moving());
    let d = dir("swipe_no_wait");
    let req = parse_request(&json!({"plan": yaml, "run": "swipe_no_wait", "wait_settled": false})).expect("request");
    let rec = execute_on(&mut f, d.path(), None, "A1", &json!({"device": "A1"}), None, req, &mut Ticks::default()).expect("run");
    assert_eq!((&rec["status"], f.sent("tap")[0]["y"].as_i64()), (&json!("passed"), Some(550)));
}

#[test]
fn an_app_that_never_shows_does_not_fail_its_launch() {
    let mut f = Shots::new(vec![save_in("another.app", 200)]);
    let mut clock = Ticks::default();
    let d = dir("launch_never_shows");
    let yaml = "name: l\nsteps:\n  - tool: launchApp\n    appId: a.b\n";
    let req = parse_request(&json!({"plan": yaml, "run": "launch_never_shows"})).expect("request");
    let rec = execute_on(&mut f, d.path(), None, "A1", &json!({"device": "A1"}), None, req, &mut clock).expect("run");
    assert_eq!(rec["status"], "passed", "{rec}");
    assert!((5000..8000).contains(&clock.0), "bounded: {} ms", clock.0);
}

#[test]
fn a_tap_waits_for_an_element_that_shows_a_moment_later() {
    // #5122: the screen before the last step's change has no Save.
    let mut empty = save_at(200, false);
    empty["windows"][0]["root"]["children"] = json!([]);
    for (yaml, passes) in [(PLAIN, true), ("name: s\nsteps:\n  - tool: tapOn\n    text: Save\n    searchUntil: {duration: 200}\n", false)] {
        let mut frames = vec![empty.clone(); 5];
        frames.push(save_at(200, false));
        let mut f = Shots::new(frames);
        let rec = holding(&mut f, if passes { "tap_waits" } else { "tap_gives_up" }, yaml);
        assert_eq!((rec["status"] == "passed", f.sent("tap").len()), (passes, usize::from(passes)), "{rec}");
    }
    // `tap` does its own looking for a toggle.
    let mut f = Shots::new(vec![save_at(200, false)]);
    holding(&mut f, "toggle_waits", "name: s\nsteps:\n  - tool: tapOn\n    text: Save\n    ensureChecked: true\n");
    assert_eq!(f.sent("tap")[0]["search_ms"], json!(1500));
}

#[test]
fn a_swipe_crosses_the_list_it_moves_or_the_screen_when_told() {
    // #5123: a list in the lower half, which the screen's center is not in.
    let mut frame = save_at(200, false);
    let list = json!({"key": "list", "role": "list", "bounds": {"x": 0, "y": 1200, "width": 1000, "height": 500}, "actions": [],
        "native": {"class": "androidx.recyclerview.widget.RecyclerView", "flags": ["scrollable", "enabled", "visible_to_user"]}, "children": []});
    frame["windows"][0]["root"]["children"].as_array_mut().expect("children").push(list);
    let ends = |run: &str, extra: &str| {
        let mut f = Shots::new(vec![frame.clone()]);
        let rec = holding(&mut f, run, &format!("name: s\nsteps:\n  - tool: swipeOn\n    direction: up\n{extra}"));
        assert_eq!(rec["status"], "passed", "{rec}");
        let s = f.sent("swipe")[0].clone();
        (s["x1"].as_i64(), s["y1"].as_i64(), s["y2"].as_i64())
    };
    assert_eq!(ends("swipe_list", ""), (Some(500), Some(1650), Some(1250)), "80% of the list");
    let screen = ends("swipe_screen", "    autoTarget: false\n");
    assert!(screen.1 > Some(1700) && screen.2 < Some(400), "{screen:?}");
}

#[test]
fn rotate_asks_which_way_the_device_is_built() {
    // #5121: portrait is a quarter turn of a tablet built landscape, whichever way it is held now.
    let yaml = "name: s\nsteps:\n  - tool: rotate\n    orientation: portrait\n";
    for (w, h, turned, side) in [(1000, 2000, 0, 0), (2000, 1000, 1, 0), (2000, 1000, 0, 1), (1000, 2000, 1, 1)] {
        let mut frame = save_at(200, false);
        (frame["displays"][0]["width"], frame["displays"][0]["height"]) = (json!(w), json!(h));
        frame["displays"][0]["rotation"] = json!(turned);
        let mut f = Shots::new(vec![frame]);
        holding(&mut f, &format!("rotate_{w}_{turned}"), yaml);
        assert_eq!(f.sent("rotate")[0]["user_rotation"], json!(side), "{w}x{h} turned {turned}");
    }
    // Read while it turned: the size alone doesn't say how it is held.
    let mut frame = save_at(200, false);
    (frame["displays"][0]["width"], frame["displays"][0]["height"]) = (json!(2000), json!(1000));
    frame["displays"][0].as_object_mut().expect("a display").remove("rotation");
    assert!(!built_landscape(&frame));
    let mut f = Shots::new(vec![save_at(200, false)]);
    holding(&mut f, "no_rotate", PLAIN);
    assert_eq!(f.observes, 1, "a plan that turns nothing reads nothing more");
}

#[test]
fn an_expected_text_is_the_one_shown_in_its_case() {
    // #5120: the button shows "Save".
    for (kind, text, passes) in
        [("textEquals", "Save", true), ("textEquals", "SAVE", false), ("textContains", "ave", true), ("textContains", "Saved", false)]
    {
        let yaml = format!(
            "name: s\nsteps:\n  - tool: tapOn\n    text: Save\n    expectations:\n      - type: {kind}\n        text: {text}\n        timeoutMs: 200\n"
        );
        let rec = holding(
            &mut Shots::new(vec![save_at(200, false)]),
            &format!("shown_{}_{}", kind.to_lowercase(), text.len() + usize::from(passes)),
            &yaml,
        );
        assert_eq!(rec["status"] == "passed", passes, "{kind} {text}: {rec}");
    }
}

/// #6066: the runner finds a tap's element itself, so it hands it over for a screen reader's press; a double tap's two taps
/// stay taps, since pressed one by one they would press twice.
#[test]
fn a_taps_element_goes_with_it_for_a_screen_readers_press() {
    let double = "name: s\nsteps:\n  - tool: tapOn\n    text: Save\n    action: doubleTap\n";
    for (name, yaml, want) in [("plain", PLAIN, vec![true]), ("stable", STABLE, vec![true]), ("double", double, vec![false, false])] {
        for reader in [true, false] {
            let mut f = Shots { reader, ..Shots::new(vec![save_at(200, false)]) };
            let rec = holding(&mut f, &format!("reader_{name}_{reader}"), yaml);
            assert_eq!(rec["status"], "passed", "{name}: {rec}");
            let want: Vec<bool> = want.iter().map(|w| *w && reader).collect();
            assert_eq!(f.aimed, want, "{name}, reader {reader}");
        }
    }
}

/// A step's `retries` press again only where the reader's press surely did nothing: the app refused the click, and the node
/// is as it was.
#[test]
fn retries_dont_press_again_when_a_refused_click_may_have_run() {
    use crate::screen_reader_nav::Pressed;
    let yaml = "name: s\nsteps:\n  - tool: tapOn\n    text: Save\n    retries: 2\n";
    for (name, pressed, taps, status) in [
        ("unsure", Pressed::Unsure("the element changed".into()), 1, "failed"),
        ("nothing", Pressed::Nothing("a banner is over it".into()), 2, "passed"),
    ] {
        let tap_error = reader_press::refused_error(pressed);
        let mut f = Shots { reader: true, fail_taps: 1, tap_error, ..Shots::new(vec![save_at(200, false)]) };
        let rec = holding(&mut f, &format!("refused_{name}"), yaml);
        assert_eq!((f.sent("tap").len(), rec["status"].as_str()), (taps, Some(status)), "{name}: {rec}");
    }
}
