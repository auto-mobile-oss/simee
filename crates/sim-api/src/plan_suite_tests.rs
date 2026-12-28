//! `plan_suite`'s tests: a fake method table where `button home` passes and `button back` fails.

use super::*;
use sim_plan::plan::PlanPlatform;

#[derive(Default)]
struct Fake {
    calls: Vec<(String, Value)>,
}

impl Dispatch for Fake {
    fn call(&mut self, method: &str, args: &Value) -> Result<Value, String> {
        self.calls.push((method.to_owned(), args.clone()));
        match (method, args["button"].as_str()) {
            ("button", Some("back")) => Err("back refused".into()),
            ("button", _) | ("tap", _) => Ok(json!({})),
            (other, _) => Err(format!("fake: no method {other}")),
        }
    }

    fn platform(&mut self) -> Option<PlanPlatform> {
        Some(PlanPlatform::Android)
    }
}

fn plan(name: &str, button: &str) -> String {
    format!("name: {name}\nsteps:\n  - tool: pressButton\n    button: {button}\n")
}

/// A state directory and a `plans/` folder in it holding `files`.
fn setup(tag: &str, files: &[(&str, String)]) -> (crate::PrivateStateDir, PathBuf) {
    let state = crate::private_state_dir(tag).expect("state dir");
    let dir = state.path().join("plans");
    for (name, text) in files {
        let path = dir.join(name);
        std::fs::create_dir_all(path.parent().expect("ok")).expect("ok");
        std::fs::write(path, text).expect("ok");
    }
    std::fs::create_dir_all(&dir).expect("ok");
    (state, dir)
}

fn suite(f: &mut Fake, state: &Path, dir: &Path, extra: Value) -> Result<Value, String> {
    // Run ids are process-wide: threads of one test binary each need a suite of their own.
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut p = json!({"dir": dir, "suite": format!("ci{n}")});
    p.as_object_mut().expect("ok").extend(extra.as_object().cloned().unwrap_or_default());
    let req = parse_request(&p)?;
    run_suite(f, state, None, "A1", &json!({"device": "A1"}), None, req)
}

fn statuses(r: &Value) -> Vec<&str> {
    r["results"].as_array().expect("ok").iter().map(|x| x["status"].as_str().expect("ok")).collect()
}

#[test]
fn all_passing_or_skipped_is_a_pass_with_a_record_per_plan() {
    let skipped = "name: ios only\nrequires: { platform: ios }\nsteps:\n  - tool: pressButton\n    button: home\n".to_owned();
    let (state, dir) = setup("suite-pass", &[("a.yaml", plan("a", "home")), ("b.yaml", skipped), ("c.yml", plan("c", "home"))]);
    let mut f = Fake::default();
    let r = suite(&mut f, state.path(), &dir, json!({})).expect("suite");
    assert_eq!(r["status"], "passed", "{r}");
    assert_eq!(statuses(&r), ["passed", "skipped", "passed"]);
    assert_eq!(
        (r["total"].as_u64(), r["passed"].as_u64(), r["skipped"].as_u64(), r["failed"].as_u64()),
        (Some(3), Some(2), Some(1), Some(0))
    );
    let first = &r["results"][0];
    assert_eq!(
        (first["plan"].as_str(), first["name"].as_str(), first["run"].as_str()),
        (Some("a.yaml"), Some("a"), Some(format!("{}_001", r["suite"].as_str().expect("suite")).as_str()))
    );
    assert!(first["duration_ms"].is_u64());
    // The record path names a file `plan_status` reads.
    let record = Path::new(first["record"].as_str().expect("ok"));
    assert!(record.is_file(), "{record:?}");
    assert!(r["reruns"].as_array().expect("ok").is_empty());
}

#[test]
fn a_failing_plan_fails_the_suite_but_the_rest_still_run_with_a_rerun_command() {
    let (state, dir) = setup("suite-fail", &[("a.yaml", plan("a", "home")), ("b.yaml", plan("b", "back")), ("c.yaml", plan("c", "home"))]);
    let mut f = Fake::default();
    let r = suite(&mut f, state.path(), &dir, json!({})).expect("suite");
    assert_eq!(r["status"], "failed", "{r}");
    assert_eq!(statuses(&r), ["passed", "failed", "passed"]);
    let rerun = r["results"][1]["rerun"].as_str().expect("ok");
    assert_eq!(rerun, format!("simee plan-run A1 {}", suite::shell_quote(&dir.join("b.yaml").to_string_lossy())));
    assert_eq!(r["reruns"], json!([rerun]));
    assert!(r["results"][0].get("rerun").is_none());
}

#[test]
fn fail_fast_leaves_the_rest_not_run_and_still_fails() {
    let (state, dir) = setup("suite-fast", &[("a.yaml", plan("a", "back")), ("b.yaml", plan("b", "home"))]);
    let mut f = Fake::default();
    let r = suite(&mut f, state.path(), &dir, json!({"fail_fast": true})).expect("suite");
    assert_eq!(statuses(&r), ["failed", "not_run"]);
    assert_eq!((r["status"].as_str(), r["not_run"].as_u64()), (Some("failed"), Some(1)));
    assert_eq!(f.calls.iter().filter(|(m, _)| m == "button").count(), 1, "the second plan sent no call");
}

#[test]
fn an_unreadable_plan_is_an_error_result_and_the_rest_run() {
    let (state, dir) = setup("suite-bad", &[("a.yaml", "not: [a plan".to_owned()), ("b.yaml", plan("b", "home"))]);
    let mut f = Fake::default();
    let r = suite(&mut f, state.path(), &dir, json!({})).expect("suite");
    assert_eq!(statuses(&r), ["error", "passed"]);
    assert_eq!(r["status"], "failed");
    assert!(r["results"][0]["error"].as_str().is_some_and(|e| e.starts_with("plan:")), "{r}");
}

#[test]
fn filter_and_order_are_by_relative_path() {
    let (state, dir) = setup(
        "suite-filter",
        &[("z_smoke.yaml", plan("z", "home")), ("a_smoke.yaml", plan("a", "home")), ("full.yaml", plan("f", "back"))],
    );
    let mut f = Fake::default();
    let r = suite(&mut f, state.path(), &dir, json!({"filter": "smoke"})).expect("suite");
    let plans: Vec<_> = r["results"].as_array().expect("ok").iter().map(|x| x["plan"].as_str().expect("ok")).collect();
    assert_eq!(plans, ["a_smoke.yaml", "z_smoke.yaml"]);
    assert_eq!(r["status"], "passed");
}

#[test]
fn an_empty_selection_is_refused_not_a_pass() {
    let (state, dir) = setup("suite-empty", &[("a.yaml", plan("a", "home"))]);
    let e = parse_request(&json!({"dir": dir, "filter": "nothing"})).err().expect("refused");
    assert!(e.contains("no plan files matching `nothing`"), "{e}");
    drop(state);
}

#[test]
fn the_report_is_json_lines_in_the_state_dir_and_at_the_path_asked() {
    let (state, dir) = setup("suite-report", &[("a.yaml", plan("a", "home")), ("b.yaml", plan("b", "back"))]);
    let out = state.path().join("ci-report.jsonl");
    let mut f = Fake::default();
    let r = suite(&mut f, state.path(), &dir, json!({"report": out})).expect("suite");
    let text = std::fs::read_to_string(&out).expect("report");
    let lines: Vec<Value> = text.lines().map(|l| serde_json::from_str(l).expect("json line")).collect();
    assert_eq!(lines.len(), 3);
    assert_eq!((lines[0]["plan"].as_str(), lines[0]["status"].as_str()), (Some("a.yaml"), Some("passed")));
    assert_eq!((lines[1]["status"].as_str(), lines[1]["rerun"].is_string()), (Some("failed"), true));
    assert_eq!((lines[2]["summary"].as_bool(), lines[2]["status"].as_str()), (Some(true), Some("failed")));
    assert!(lines[2].get("results").is_none());
    let kept = state.path().join("broker/plan-suites").join(r["suite"].as_str().expect("suite")).join("report.json");
    let doc: Value = serde_json::from_slice(&std::fs::read(kept).expect("kept")).expect("ok");
    assert_eq!(doc["total"], r["total"]);
}

#[test]
fn secret_parameters_stay_out_of_the_rerun_command() {
    // Letters no path holds: the rerun command names a state directory with the process id in it.
    const SECRET: &str = "qzxjkv-secret";
    let text = "name: s\nsecretParameters: [pin]\nparameters: { pin: x, user: y }\nsteps:\n  - tool: pressButton\n    button: back\n";
    let (state, dir) = setup("suite-secret", &[("a.yaml", text.to_owned())]);
    let mut f = Fake::default();
    let r = suite(&mut f, state.path(), &dir, json!({"params": {"pin": SECRET, "user": "kim"}})).expect("suite");
    let rerun = r["results"][0]["rerun"].as_str().unwrap_or_default();
    assert!(!rerun.contains(SECRET) && !rerun.contains("pin="), "{r}");
    if r["results"][0]["status"] == "failed" {
        assert!(rerun.contains("--param user=kim"), "{rerun}");
    }
}

#[test]
fn plan_list_names_each_plan_and_its_read_error() {
    let (state, dir) =
        setup("suite-list", &[("a.yaml", plan("alpha", "home")), ("b.yaml", "oops: [".to_owned()), ("_frag.yaml", plan("f", "home"))]);
    let r = list(&json!({"dir": dir})).expect("list");
    assert_eq!(r["count"], 2);
    assert_eq!(
        (r["plans"][0]["plan"].as_str(), r["plans"][0]["name"].as_str(), r["plans"][0]["steps"].as_u64()),
        (Some("a.yaml"), Some("alpha"), Some(1))
    );
    assert!(r["plans"][1]["error"].is_string());
    drop(state);
}

#[test]
fn bad_parameters_are_refused_before_anything_runs() {
    assert!(parse_request(&json!({})).err().expect("ok").contains("give `dir`"));
    assert!(parse_request(&json!({"dir": "rel/plans"})).err().expect("ok").contains("absolute"));
    let (state, dir) = setup("suite-args", &[("a.yaml", plan("a", "home"))]);
    assert!(parse_request(&json!({"dir": dir, "suite": "Bad Name"})).is_err());
    assert!(parse_request(&json!({"dir": dir, "fail_fast": "yes"})).is_err());
    assert!(parse_request(&json!({"dir": dir, "report": "relative.jsonl"})).is_err());
    drop(state);
}

fn tap_plan(name: &str) -> String {
    format!("name: {name}\nsteps:\n  - tool: tapOn\n    text: Settings\n  - tool: pressButton\n    button: home\n")
}

/// The same default and opt-out as `plan_run`'s (#4465): a tap step waits for AutoMobile's embedded
/// gate, `wait_settled: false` skips it, and the call's other settings reach every plan.
#[test]
fn a_suite_gives_every_plan_the_same_wait_default_and_opt_out_as_plan_run() {
    const FRAME: &str = r#"{"wire": 1, "frame": "observe", "platform": "android", "epoch": "e", "seq": 1, "device_uptime_ms": 1, "source": "uiautomation", "read_ms": 1,
        "displays": [{"id": 0, "width": 1000, "height": 2000, "scale": 1.0, "rotation": 0}], "windows": [
        {"id": 1, "kind": "app", "bounds": {"x": 0, "y": 0, "width": 1000, "height": 2000}, "display": 0, "layer": 0, "active": true, "focused": true, "pip": false, "hash": "h",
         "root": {"key": "r", "role": "group", "bounds": {"x": 0, "y": 0, "width": 1000, "height": 2000}, "children": [
            {"key": "a", "role": "button", "label": "Settings", "bounds": {"x": 100, "y": 200, "width": 200, "height": 100}, "children": []}]}}]}"#;
    struct Taps(Fake);
    impl Dispatch for Taps {
        fn call(&mut self, method: &str, args: &Value) -> Result<Value, String> {
            if method == "observe" {
                return Ok(serde_json::from_str(FRAME).expect("frame"));
            }
            self.0.call(method, args)
        }
        fn platform(&mut self) -> Option<PlanPlatform> {
            self.0.platform()
        }
    }
    let (state, dir) = setup("suite-settle", &[("a.yaml", tap_plan("a")), ("b.yaml", tap_plan("b"))]);
    let taps = |t: &Taps| t.0.calls.iter().filter(|(m, _)| m == "tap").map(|(_, a)| a.clone()).collect::<Vec<_>>();
    let run = |extra: Value| {
        let mut t = Taps(Fake::default());
        let mut p = json!({"dir": dir, "suite": format!("settle{}", extra.to_string().len())});
        p.as_object_mut().expect("ok").extend(extra.as_object().cloned().unwrap_or_default());
        let req = parse_request(&p).expect("request");
        let r = run_suite(&mut t, state.path(), None, "A1", &json!({"device": "A1"}), None, req).expect("suite");
        assert_eq!(r["status"], "passed", "{r}");
        taps(&t)
    };
    let default = run(json!({}));
    assert_eq!(default.len(), 2);
    assert!(
        default.iter().all(|t| t["wait_settled"]["timeout_ms"] == 1000 && t["wait_settled"]["tick_extension_ms"] == 500),
        "{default:?}"
    );
    let off = run(json!({"wait_settled": false, "x": 1}));
    assert!(off.iter().all(|t| t.get("wait_settled").is_none()), "{off:?}");
    let asked = run(json!({"wait_settled": {"timeout_ms": 2000}, "retry_if_no_change": true, "system_alerts": "deny", "y": 2}));
    assert!(
        asked.iter().all(|t| t["wait_settled"]["timeout_ms"] == 2000 && t["retry_if_no_change"] == true && t["system_alerts"] == "deny"),
        "{asked:?}"
    );
    // Bad settings are refused before any plan runs.
    for bad in [json!({"wait_settled": {"timeout_ms": 5000}}), json!({"system_alerts": "always"}), json!({"wait_settled": "soon"})] {
        let mut p = json!({"dir": dir});
        p.as_object_mut().expect("ok").extend(bad.as_object().cloned().unwrap_or_default());
        assert!(parse_request(&p).is_err(), "{bad}");
    }
}
