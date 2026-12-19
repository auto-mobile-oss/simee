//! `plan_run`'s tests: a fake method table where `tap` succeeds and `observe` answers one frame.

use super::*;

const FRAME: &str = r#"{"displays": [{"id": 0, "width": 1000, "height": 2000, "scale": 1.0, "rotation": 0}], "windows": [
    {"id": 1, "kind": "app", "root": {"key": "r", "role": "group", "bounds": {"x": 0, "y": 0, "width": 1000, "height": 2000}, "children": [
        {"key": "a", "role": "button", "label": "Settings", "bounds": {"x": 100, "y": 200, "width": 200, "height": 100}, "children": []},
        {"key": "b", "role": "list", "identifier": "list", "bounds": {"x": 0, "y": 1000, "width": 600, "height": 900}, "children": []}]}}]}"#;

#[derive(Default)]
struct Fake {
    calls: Vec<(String, Value)>,
    /// Cancel this run when `tap` is called.
    cancel_on_tap: Option<String>,
    fail_tap: bool,
    /// Cancel this run through another process's file on the Nth `observe`.
    file_cancel_on_observe: Option<(String, PathBuf, usize)>,
    observes: usize,
    /// What each `observe` saw of the start bound (`waitFor` sets one): its remaining time.
    bounds: Vec<Option<Duration>>,
    /// An `observe` whose start bound reads canceled fails, as a UI server start that gave way does.
    fail_observe_when_canceled: bool,
}

impl Dispatch for Fake {
    fn call(&mut self, method: &str, args: &Value) -> Result<Value, String> {
        self.calls.push((method.to_owned(), args.clone()));
        match method {
            "tap" if self.fail_tap => Err("tap refused".into()),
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
                Ok(serde_json::from_str(FRAME).expect("frame"))
            }
            "unused_observe" => Ok(serde_json::from_str(FRAME).expect("frame")),
            "button" | "swipe" | "scroll" | "highlight" | "vehicle" => Ok(json!({})),
            other => Err(format!("fake: no method {other}")),
        }
    }

    fn platform(&mut self) -> Option<PlanPlatform> {
        Some(PlanPlatform::Android)
    }
}

fn request(run: &str, yaml: &str) -> Request {
    parse_request(&json!({"plan": yaml, "run": run})).expect("request")
}

fn go(f: &mut Fake, state: &Path, run: &str, yaml: &str) -> Value {
    execute(f, state, None, "A1", &json!({"device": "A1"}), None, request(run, yaml)).expect("run")
}

fn dir(tag: &str) -> crate::PrivateStateDir {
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
    assert_eq!(rec["steps"][0]["status"], "passed");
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
        (Some(500), Some(1333), Some(500), Some(667))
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

/// Gboard over Settings, recorded on an API 36 emulator (720x1280).
const GBOARD: &str = include_str!("../../sim-a11y/testdata/a11y-observe-android-api36.jsonl");

/// The recorded frame with the app's content node named `field` and put at `bounds`.
fn gboard_frame(bounds: Value) -> Value {
    fn go(n: &mut Value, bounds: &Value) {
        if n["key"] == "ffffffff00000060" {
            n["identifier"] = json!("field");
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

fn field() -> Map<String, Value> {
    json!({"testTag": "field"}).as_object().cloned().expect("object")
}

#[test]
fn tap_point_on_android_stays_off_the_keyboard() {
    // 600..800 on a keyboard from 674: the center (700) is a key, so the tap is the part above it.
    let frame = gboard_frame(json!({"x": 0, "y": 600, "width": 720, "height": 200}));
    assert_eq!(find(&frame, &field()), Some((360, 700)), "the old center");
    assert_eq!(tap_point(&frame, &field()), Ok(Some((360, 637))));
    // A node clear of it keeps its center.
    let clear = gboard_frame(json!({"x": 0, "y": 100, "width": 720, "height": 200}));
    assert_eq!(tap_point(&clear, &field()), Ok(Some((360, 200))));
    assert_eq!(tap_point(&clear, &json!({"testTag": "nothing"}).as_object().cloned().expect("object")), Ok(None));
}

#[test]
fn tap_point_on_a_node_the_keyboard_covers_names_it() {
    let frame = gboard_frame(json!({"x": 0, "y": 700, "width": 720, "height": 100}));
    let why = tap_point(&frame, &field()).expect_err("covered");
    assert!(why.contains("keyboard window 15"), "{why}");
}

#[test]
fn tap_point_off_android_is_the_center() {
    let mut frame = gboard_frame(json!({"x": 0, "y": 600, "width": 720, "height": 200}));
    frame["platform"] = json!("ios");
    assert_eq!(tap_point(&frame, &field()), Ok(Some((360, 700))));
}
