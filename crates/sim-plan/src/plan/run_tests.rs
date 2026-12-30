#![allow(clippy::unwrap_used)]

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;

use serde_json::json;

use super::*;
use crate::plan::Plan;

/// Time as a number the fake port moves: every port call takes 10 ms.
#[derive(Clone, Default)]
struct FakeClock(Rc<Cell<u64>>);

impl Clock for FakeClock {
    fn now_ms(&mut self) -> u64 {
        self.0.get()
    }
    fn sleep_ms(&mut self, ms: u64) {
        self.0.set(self.0.get() + ms);
    }
}

type Log = Rc<RefCell<Vec<(String, Value)>>>;

/// Answers `{"ok": true}` unless a rule fails the call: the `n`th call of a method (1-based, 0 for
/// every call) answers an error, or a given result.
struct FakePort {
    clock: FakeClock,
    log: Log,
    seen: BTreeMap<String, u32>,
    fail: Vec<(&'static str, u32, PortError)>,
    results: BTreeMap<&'static str, Value>,
    cancel_at: Option<(usize, Rc<AtomicBool>)>,
    /// Selectors a wait never finds: the wait takes its whole timeout, then fails.
    missing: Vec<Value>,
    /// What every wait answers instead, when set.
    wait_error: Option<PortError>,
    /// What the port was asked to resolve, in order.
    resolved: Vec<Resolve>,
}

impl FakePort {
    fn new(clock: &FakeClock, log: &Log) -> Self {
        FakePort {
            clock: clock.clone(),
            log: log.clone(),
            seen: BTreeMap::new(),
            fail: Vec::new(),
            results: BTreeMap::new(),
            cancel_at: None,
            missing: Vec::new(),
            wait_error: None,
            resolved: Vec::new(),
        }
    }
}

impl StepPort for FakePort {
    fn resolve(&mut self, resolve: &Resolve, _args: &mut Map<String, Value>) -> Result<(), PortError> {
        self.resolved.push(resolve.clone());
        let Resolve::Wait { selector, timeout_ms, .. } = resolve else { return Ok(()) };
        if let Some(e) = &self.wait_error {
            return Err(e.clone());
        }
        if self.missing.contains(&Value::Object(selector.clone())) {
            self.clock.0.set(self.clock.0.get() + timeout_ms);
            return Err(failed("no match"));
        }
        Ok(())
    }

    /// A search is one swipe of the method that finds the element at once.
    fn search(&mut self, method: &str, _resolve: &Resolve) -> Searched {
        Searched { outcome: self.call(method, json!({"lookFor": true})), swipes: 1 }
    }

    fn call(&mut self, method: &str, args: Value) -> Result<Value, PortError> {
        self.clock.0.set(self.clock.0.get() + 10);
        self.log.borrow_mut().push((method.to_string(), args));
        let n = self.seen.entry(method.to_string()).or_default();
        *n += 1;
        let n = *n;
        if let Some((at, flag)) = &self.cancel_at
            && self.log.borrow().len() == *at
        {
            flag.store(true, Ordering::SeqCst);
        }
        if let Some((_, _, e)) = self.fail.iter().find(|(m, k, _)| *m == method && (*k == 0 || *k == n)) {
            return Err(e.clone());
        }
        Ok(self.results.get(method).cloned().unwrap_or_else(|| json!({"ok": true})))
    }
}

fn failed(m: &str) -> PortError {
    PortError::Failed(m.to_string())
}

fn steps(yaml: &str) -> Vec<MappedStep> {
    Plan::parse(&format!("name: t\nsteps:\n{yaml}")).unwrap().map(None).unwrap()
}

fn exec(steps: &[MappedStep], opts: &RunOptions, port: &mut FakePort, clock: &FakeClock) -> RunRecord {
    let cancel = AtomicBool::new(false);
    let mut ports = Ports { default: port, devices: BTreeMap::new() };
    run(steps, opts, &mut ports, &mut clock.clone(), &cancel)
}

fn fixtures() -> (FakeClock, Log) {
    (FakeClock::default(), Log::default())
}

#[test]
fn the_whole_corpus_passes_when_every_call_succeeds() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/plan_corpus");
    let mut ran = 0;
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_none_or(|e| e != "yaml") {
            continue;
        }
        let text = std::fs::read_to_string(&path).unwrap();
        let plan = Plan::parse(&text).unwrap();
        // The plans with a tool simee has no method for stop at mapping, as their own test pins.
        let Ok(mapped) = plan.map(Some(crate::plan::PlanPlatform::Ios)) else { continue };
        let (clock, log) = fixtures();
        let mut port = FakePort::new(&clock, &log);
        // Every placeholder the plan names has a value.
        let params = text.split("${").skip(1).filter_map(|t| t.split_once('}')).map(|(n, _)| (n.to_owned(), "Ada".to_owned())).collect();
        let opts = RunOptions { secret_parameters: plan.secret_parameters.clone(), params, ..RunOptions::default() };
        // A step that expects to fail needs its call to fail: the fake refuses that one call.
        for (i, step) in mapped.iter().enumerate().filter(|(_, s)| s.expect_fail) {
            let method = step.calls[0].method;
            let nth = mapped[..=i].iter().flat_map(|s| &s.calls).filter(|c| c.method == method).count() as u32;
            port.fail.push((method, nth, failed("blocked")));
        }
        let mut device_ports: Vec<(String, FakePort)> =
            plan.devices.iter().map(|d| (d.label.clone(), FakePort::new(&clock, &log))).collect();
        let devices = device_ports.iter_mut().map(|(l, p)| (l.clone(), p as &mut dyn StepPort)).collect();
        let mut ports = Ports { default: &mut port, devices };
        let rec = run(&mapped, &opts, &mut ports, &mut clock.clone(), &AtomicBool::new(false));
        assert_eq!(rec.outcome, Outcome::Passed, "{}: {:?}", path.display(), rec.error);
        assert_eq!(rec.steps.len(), mapped.len(), "{}", path.display());
        ran += 1;
    }
    assert!(ran >= 20, "ran {ran} corpus plans");
}

#[test]
fn a_failing_step_with_retries_is_called_one_plus_retries_times() {
    let s = steps("  - tool: homeScreen\n    retries: 2\n");
    let (clock, log) = fixtures();
    let mut port = FakePort::new(&clock, &log);
    port.fail.push(("button", 0, failed("busy")));
    let opts = RunOptions { retry_delay_ms: 100, ..RunOptions::default() };
    let rec = exec(&s, &opts, &mut port, &clock);
    assert_eq!(log.borrow().len(), 3);
    assert_eq!((rec.outcome, rec.steps[0].attempts), (Outcome::Failed, 3));
    // Three calls of 10 ms and two waits of 100 ms.
    assert_eq!((rec.steps[0].start_ms, rec.steps[0].end_ms), (0, 230));
    assert!(rec.error.unwrap().contains("busy"));
}

#[test]
fn a_call_that_may_have_run_is_not_sent_again_by_the_steps_retries() {
    let s = steps("  - tool: homeScreen\n    retries: 2\n");
    let (clock, log) = fixtures();
    let mut port = FakePort::new(&clock, &log);
    port.fail.push(("button", 0, failed("ambiguous: the press may or may not have landed")));
    let rec = exec(&s, &RunOptions::default(), &mut port, &clock);
    assert_eq!((log.borrow().len(), rec.outcome, rec.steps[0].attempts), (1, Outcome::Failed, 1));
}

#[test]
fn a_retry_that_succeeds_passes_the_step() {
    let s = steps("  - tool: homeScreen\n    retries: 2\n");
    let (clock, log) = fixtures();
    let mut port = FakePort::new(&clock, &log);
    port.fail.push(("button", 1, failed("flaky")));
    let rec = exec(&s, &RunOptions::default(), &mut port, &clock);
    assert_eq!((rec.outcome, rec.steps[0].status, rec.steps[0].attempts), (Outcome::Passed, StepStatus::Passed, 2));
}

#[test]
fn an_optional_failing_step_does_not_fail_the_run() {
    let s = steps("  - tool: homeScreen\n    optional: true\n  - tool: observe\n");
    let (clock, log) = fixtures();
    let mut port = FakePort::new(&clock, &log);
    port.fail.push(("button", 0, failed("no")));
    let opts = RunOptions { screenshots_on_failure: true, ..RunOptions::default() };
    let rec = exec(&s, &opts, &mut port, &clock);
    assert_eq!(rec.outcome, Outcome::Passed);
    assert_eq!(rec.steps.iter().map(|s| s.status).collect::<Vec<_>>(), [StepStatus::Skipped, StepStatus::Passed]);
    // No capture for a step the plan can do without.
    assert!(log.borrow().iter().all(|(m, _)| m != "screenshot"));
}

#[test]
fn a_failed_expect_fails_the_run_and_captures_one_screenshot() {
    let s = steps("  - tool: observe\n    expect:\n      contains: Welcome\n  - tool: homeScreen\n");
    let (clock, log) = fixtures();
    let mut port = FakePort::new(&clock, &log);
    port.results.insert("observe", json!({"text": "Login"}));
    let opts = RunOptions { screenshots_on_failure: true, ..RunOptions::default() };
    let rec = exec(&s, &opts, &mut port, &clock);
    assert_eq!(rec.outcome, Outcome::Failed);
    assert_eq!(rec.steps.len(), 1);
    assert_eq!(log.borrow().iter().filter(|(m, _)| m == "screenshot").count(), 1);
    assert_eq!(rec.steps[0].capture, Some(json!({"ok": true})));
    assert!(rec.error.unwrap().contains("contain `Welcome`"));
}

#[test]
fn expect_passes_on_a_match_and_not_contains_fails_on_one() {
    let s = steps("  - tool: observe\n    expect:\n      contains: Login\n      notContains: Error\n");
    let (clock, log) = fixtures();
    let mut port = FakePort::new(&clock, &log);
    port.results.insert("observe", json!({"text": "Login"}));
    assert_eq!(exec(&s, &RunOptions::default(), &mut port, &clock).outcome, Outcome::Passed);
    port.results.insert("observe", json!({"text": "Login Error"}));
    assert_eq!(exec(&s, &RunOptions::default(), &mut port, &clock).outcome, Outcome::Failed);
}

/// #5110: `expect` and `when` looked for the text `${user}` itself, so a `notContains` always held.
#[test]
fn placeholders_are_filled_in_expect_and_when() {
    let with = |user: &str| RunOptions { params: [("user".to_string(), user.to_string())].into(), ..RunOptions::default() };
    let (clock, log) = fixtures();
    let mut port = FakePort::new(&clock, &log);
    port.results.insert("observe", json!({"text": "Hello Ada"}));

    let has = steps("  - tool: observe\n    expect: { contains: 'Hello ${user}' }\n");
    assert_eq!(exec(&has, &with("Ada"), &mut port, &clock).outcome, Outcome::Passed);
    assert_eq!(exec(&has, &with("Bob"), &mut port, &clock).outcome, Outcome::Failed);
    let lacks = steps("  - tool: observe\n    expect: { notContains: '${user}' }\n");
    assert_eq!(exec(&lacks, &with("Ada"), &mut port, &clock).outcome, Outcome::Failed);
    assert_eq!(exec(&lacks, &with("Bob"), &mut port, &clock).outcome, Outcome::Passed);

    let mut second = |when: &str, user: &str| {
        let s = steps(&format!("  - tool: observe\n  - tool: homeScreen\n    when: {{ {when}: 'Hello ${{user}}' }}\n"));
        exec(&s, &with(user), &mut port, &clock).steps[1].status
    };
    assert_eq!((second("contains", "Ada"), second("contains", "Bob")), (StepStatus::Passed, StepStatus::Skipped));
    assert_eq!((second("notContains", "Ada"), second("notContains", "Bob")), (StepStatus::Skipped, StepStatus::Passed));
}

#[test]
fn a_placeholder_without_a_value_in_expect_or_when_fails_its_step() {
    for yaml in [
        "  - tool: homeScreen\n    expect: { contains: '${user}' }\n",
        "  - tool: homeScreen\n    expect: { notContains: '${user}' }\n",
        "  - tool: homeScreen\n    when: { contains: '${user}' }\n",
        "  - tool: homeScreen\n    when: { notContains: '${user}' }\n",
    ] {
        let (clock, log) = fixtures();
        let mut port = FakePort::new(&clock, &log);
        let rec = exec(&steps(yaml), &RunOptions::default(), &mut port, &clock);
        assert_eq!((rec.outcome, log.borrow().len()), (Outcome::Failed, 0), "{yaml}");
        assert!(format!("{rec:?}").contains("`${user}` has no value"), "{rec:?}");
    }
}

#[test]
fn observe_captures_when_asked() {
    let s = steps("  - tool: homeScreen\n");
    let (clock, log) = fixtures();
    let mut port = FakePort::new(&clock, &log);
    port.fail.push(("button", 0, failed("no")));
    let opts = RunOptions { screenshots_on_failure: true, capture: Capture::Observe, ..RunOptions::default() };
    exec(&s, &opts, &mut port, &clock);
    assert_eq!(log.borrow().last().unwrap().0, "observe");
}

#[test]
fn a_failed_capture_is_recorded_beside_the_step() {
    let s = steps("  - tool: homeScreen\n");
    let (clock, log) = fixtures();
    let mut port = FakePort::new(&clock, &log);
    port.fail.push(("button", 0, failed("no")));
    port.fail.push(("screenshot", 0, failed("display off")));
    let opts = RunOptions { screenshots_on_failure: true, ..RunOptions::default() };
    let rec = exec(&s, &opts, &mut port, &clock);
    assert_eq!((rec.outcome, rec.steps[0].capture_error.as_deref()), (Outcome::Failed, Some("display off")));
}

#[test]
fn cancel_during_step_three_ends_canceled_with_three_steps() {
    let s = steps("  - tool: homeScreen\n  - tool: homeScreen\n  - tool: homeScreen\n  - tool: homeScreen\n  - tool: homeScreen\n");
    let (clock, log) = fixtures();
    let flag = Rc::new(AtomicBool::new(false));
    let mut port = FakePort::new(&clock, &log);
    port.cancel_at = Some((3, flag.clone()));
    let mut ports = Ports { default: &mut port, devices: BTreeMap::new() };
    let mut c = clock.clone();
    let rec = run(&s, &RunOptions::default(), &mut ports, &mut c, &flag);
    assert_eq!(rec.outcome, Outcome::Canceled);
    assert_eq!(rec.steps.len(), 3);
    assert!(rec.steps.iter().all(|s| s.status == StepStatus::Passed));
    assert_eq!(log.borrow().len(), 3);
}

#[test]
fn a_run_canceled_before_it_starts_records_nothing() {
    let s = steps("  - tool: homeScreen\n");
    let (clock, log) = fixtures();
    let mut port = FakePort::new(&clock, &log);
    let mut ports = Ports { default: &mut port, devices: BTreeMap::new() };
    let rec = run(&s, &RunOptions::default(), &mut ports, &mut clock.clone(), &AtomicBool::new(true));
    assert_eq!((rec.outcome, rec.steps.len()), (Outcome::Canceled, 0));
}

#[test]
fn an_interruption_ends_the_run_without_retries() {
    let s = steps("  - tool: homeScreen\n    retries: 3\n    optional: true\n  - tool: observe\n");
    let (clock, log) = fixtures();
    let mut port = FakePort::new(&clock, &log);
    port.fail.push(("button", 0, PortError::Interrupted("lease lost".into())));
    let opts = RunOptions { screenshots_on_failure: true, ..RunOptions::default() };
    let rec = exec(&s, &opts, &mut port, &clock);
    assert_eq!((rec.outcome, rec.steps.len(), rec.steps[0].status), (Outcome::Interrupted, 1, StepStatus::Interrupted));
    assert_eq!(log.borrow().len(), 1);
}

#[test]
fn per_step_timings_come_from_the_clock() {
    // `launchApp` is one call; `inputText` is one; the clock moves 10 ms per call.
    let s = steps("  - tool: launchApp\n    appId: a\n  - tool: homeScreen\n  - tool: homeScreen\n");
    let (clock, log) = fixtures();
    clock.0.set(1_000);
    let mut port = FakePort::new(&clock, &log);
    let rec = exec(&s, &RunOptions::default(), &mut port, &clock);
    let times: Vec<_> = rec.steps.iter().map(|s| (s.start_ms, s.end_ms)).collect();
    assert_eq!(times, [(1_000, 1_010), (1_010, 1_020), (1_020, 1_030)]);
    assert_eq!((rec.start_ms, rec.end_ms), (1_000, 1_030));
}

#[test]
fn typed_text_and_secret_values_are_redacted_in_the_record() {
    let s = steps("  - tool: inputText\n    text: ${TOKEN}\n  - tool: openLink\n    url: https://x/?k=${TOKEN}\n");
    let (clock, log) = fixtures();
    let mut port = FakePort::new(&clock, &log);
    port.fail.push(("open_url", 0, failed("cannot open https://x/?k=hunter2")));
    let params = BTreeMap::from([("TOKEN".to_string(), "hunter2".to_string())]);
    let opts = RunOptions { params, secret_parameters: vec!["TOKEN".into()], ..RunOptions::default() };
    let rec = exec(&s, &opts, &mut port, &clock);
    // The port got the real values.
    assert_eq!(log.borrow()[0].1["text"], "hunter2");
    let text = format!("{rec:?}");
    assert!(!text.contains("hunter2"), "{text}");
    assert_eq!(rec.steps[0].calls[0].args["text"], REDACTED);
    assert_eq!(rec.steps[1].calls[0].args["url"], "https://x/?k=[redacted]");
}

#[test]
fn a_secret_that_is_a_number_by_the_time_it_is_sent_is_redacted() {
    // #5124: `x: ${N}` is a number in the call.
    let mut plan = Plan::parse("name: t\nsteps:\n  - tool: tapOn\n    x: ${N}\n    y: 7\n").expect("a plan");
    let params = BTreeMap::from([("N".to_string(), "4711".to_string())]);
    plan.fill_typed(&params);
    let s = plan.map(Some(crate::plan::PlanPlatform::Android)).expect("maps");
    let (clock, log) = fixtures();
    let mut port = FakePort::new(&clock, &log);
    let opts = RunOptions { params, secret_parameters: vec!["N".into()], ..RunOptions::default() };
    let rec = exec(&s, &opts, &mut port, &clock);
    assert_eq!(log.borrow()[0].1["x"], 4711);
    assert_eq!((&rec.steps[0].calls[0].args["x"], &rec.steps[0].calls[0].args["y"]), (&Value::from(REDACTED), &Value::from(7)));
}

#[test]
fn every_content_argument_is_redacted_from_the_record_by_the_shared_list() {
    // `inputText` with an IME action is a `type` call and a `key` call: the key's usage is a
    // character of typed text when a PIN is pressed key by key (#4625).
    let s = steps("  - tool: inputText\n    text: plain words\n    imeAction: go\n");
    let (clock, log) = fixtures();
    let mut port = FakePort::new(&clock, &log);
    let rec = exec(&s, &RunOptions::default(), &mut port, &clock);
    let calls = &rec.steps[0].calls;
    let key = calls.iter().find(|c| c.method == "key").expect("the IME action's key call");
    assert_eq!(key.args["usage"], REDACTED);
    let sent = log.borrow().iter().find(|(m, _)| m == "key").map(|(_, a)| a["usage"].clone()).expect("sent");
    assert!(sent.is_number(), "the port got the real usage: {sent}");
    // The record's arguments are the shared list's, so a method it names loses the same fields.
    let redactor = Redactor::new(&RunOptions::default());
    for (method, field) in [
        ("notification_post", "title"),
        ("notification_post", "text"),
        ("settings", "value"),
        ("intent", "extras"),
        ("audio_synthesize", "text"),
    ] {
        let args = json!({"device": "d", field: {"k": "hunter2-made-up"}});
        let out = redactor.call_args(method, &args);
        assert_eq!(out[field], REDACTED, "{method}.{field}");
        assert_eq!(out["device"], "d", "{method}: the rest stays");
    }
}

#[test]
fn typed_text_is_redacted_without_any_secret_parameter() {
    let s = steps("  - tool: inputText\n    text: plain words\n");
    let (clock, log) = fixtures();
    let mut port = FakePort::new(&clock, &log);
    let rec = exec(&s, &RunOptions::default(), &mut port, &clock);
    assert_eq!(rec.steps[0].calls[0].args["text"], REDACTED);
    assert_eq!(log.borrow()[0].1["text"], "plain words");
}

#[test]
fn a_secret_named_by_a_placeholder_resolves_through_params_or_redacts_every_value() {
    let s = steps("  - tool: openLink\n    url: https://x/${A}/${B}\n");
    let run_with = |params: &[(&str, &str)]| {
        let (clock, log) = fixtures();
        let mut port = FakePort::new(&clock, &log);
        let opts = RunOptions {
            params: params.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            secret_parameters: vec!["${KEY}".into()],
            ..RunOptions::default()
        };
        exec(&s, &opts, &mut port, &clock).steps[0].calls[0].args["url"].clone()
    };
    // KEY names A: only A's value is secret.
    assert_eq!(run_with(&[("KEY", "A"), ("A", "aa"), ("B", "bb")]), "https://x/[redacted]/bb");
    // KEY is unanswered: nothing can be told apart, so every value goes.
    assert_eq!(run_with(&[("A", "aa"), ("B", "bb")]), "https://x/[redacted]/[redacted]");
}

#[test]
fn unknown_placeholders_stay_and_resolve_fills_the_arguments() {
    struct Filling(Log);
    impl StepPort for Filling {
        fn call(&mut self, method: &str, args: Value) -> Result<Value, PortError> {
            self.0.borrow_mut().push((method.to_string(), args));
            Ok(Value::Null)
        }
        fn resolve(&mut self, _: &Resolve, args: &mut Map<String, Value>) -> Result<(), PortError> {
            args.insert("x".into(), 5.into());
            Ok(())
        }
    }
    let s = steps("  - tool: tapOn\n    text: ${nope}\n");
    let log = Log::default();
    let mut port = Filling(log.clone());
    let mut ports = Ports { default: &mut port, devices: BTreeMap::new() };
    let rec = run(&s, &RunOptions::default(), &mut ports, &mut FakeClock::default(), &AtomicBool::new(false));
    // A name with no value fails the step before anything is sent (#4855).
    assert_eq!(rec.outcome, Outcome::Failed);
    assert!(log.borrow().is_empty());
    assert!(format!("{rec:?}").contains("`${nope}` has no value"), "{rec:?}");
    let with = RunOptions { params: [("nope".to_string(), "Login".to_string())].into(), ..RunOptions::default() };
    let rec = run(&s, &with, &mut ports, &mut FakeClock::default(), &AtomicBool::new(false));
    assert_eq!(rec.outcome, Outcome::Passed);
    assert_eq!(log.borrow()[0].1["x"], 5);
    // What isn't a parameter's name is text.
    assert_eq!(first_unfilled("a ${b c} ${} ${", &BTreeMap::new()), None);
    assert_eq!(fill("a ${nope} ${", &BTreeMap::new()), "a ${nope} ${");
}

#[test]
fn a_step_runs_on_its_devices_port() {
    let p = Plan::parse("name: t\ndevices: [A, B]\nsteps:\n  - tool: homeScreen\n    device: B\n  - tool: homeScreen\n  - tool: homeScreen\n    device: A\n").unwrap();
    let s = p.map(Some(crate::plan::PlanPlatform::Android)).unwrap();
    let (clock, log) = fixtures();
    let (log_a, log_b) = (Log::default(), Log::default());
    let (mut main, mut a, mut b) = (FakePort::new(&clock, &log), FakePort::new(&clock, &log_a), FakePort::new(&clock, &log_b));
    let mut ports =
        Ports { default: &mut main, devices: BTreeMap::from([("A".to_string(), &mut a as &mut dyn StepPort), ("B".to_string(), &mut b)]) };
    let rec = run(&s, &RunOptions::default(), &mut ports, &mut clock.clone(), &AtomicBool::new(false));
    assert_eq!(rec.outcome, Outcome::Passed);
    assert_eq!((log.borrow().len(), log_a.borrow().len(), log_b.borrow().len()), (1, 1, 1));
}

#[test]
fn a_device_with_no_port_fails_the_step() {
    let p = Plan::parse("name: t\ndevices: [A]\nsteps:\n  - tool: homeScreen\n    device: A\n").unwrap();
    let s = p.map(Some(crate::plan::PlanPlatform::Android)).unwrap();
    let (clock, log) = fixtures();
    let mut main = FakePort::new(&clock, &log);
    let rec = exec(&s, &RunOptions::default(), &mut main, &clock);
    assert_eq!(rec.outcome, Outcome::Failed);
    assert!(rec.error.unwrap().contains("no port for device `A`"));
    assert!(log.borrow().is_empty());
}

#[test]
fn retries_parse_and_are_bounded() {
    let s = steps("  - tool: observe\n    retries: 2\n");
    assert_eq!(s[0].retries, 2);
    let e = Plan::parse("name: t\nsteps:\n  - tool: observe\n    retries: 99\n").unwrap_err();
    assert!(e.message.contains("`retries`"), "{e}");
    assert!(Plan::parse("name: t\nsteps:\n  - tool: observe\n    retries: x\n").is_err());
    // `retries` is a step key, not a tool parameter the mapping would call ignored.
    assert!(s[0].ignored.is_empty());
}

#[test]
fn a_parameter_in_an_elements_selector_is_filled_before_the_port_looks_for_it() {
    let s = steps(
        "  - tool: tapOn\n    text: ${who}\n  - tool: observe\n    waitFor:\n      text: Hi ${who}\n      timeout: 700\n  - tool: highlight\n    text: ${who}\n",
    );
    let (clock, log) = fixtures();
    let mut port = FakePort::new(&clock, &log);
    let opts = RunOptions { params: [("who".to_string(), "Ada".to_string())].into(), ..RunOptions::default() };
    let rec = exec(&s, &opts, &mut port, &clock);
    assert_eq!(rec.outcome, Outcome::Passed, "{rec:?}");
    let ada = || json!({"text": "Ada"}).as_object().unwrap().clone();
    assert!(matches!(&port.resolved[0], Resolve::Element { selector, .. } if *selector == ada()), "{:?}", port.resolved);
    assert!(
        matches!(&port.resolved[1], Resolve::Wait { selector, timeout_ms: 700, .. } if selector["text"] == "Hi Ada"),
        "{:?}",
        port.resolved
    );
    assert!(matches!(&port.resolved[2], Resolve::ShapeBounds { selector } if *selector == ada()), "{:?}", port.resolved);
}

#[test]
fn a_secret_visible_in_a_failure_capture_is_redacted() {
    let s = steps("  - tool: inputText\n    text: ${TOKEN}\n  - tool: homeScreen\n");
    let (clock, log) = fixtures();
    let mut port = FakePort::new(&clock, &log);
    port.fail.push(("button", 0, failed("no")));
    port.results.insert("observe", json!({"fields": [{"text": "hunter2"}]}));
    let params = BTreeMap::from([("TOKEN".to_string(), "hunter2".to_string())]);
    let opts = RunOptions {
        params,
        secret_parameters: vec!["TOKEN".into()],
        screenshots_on_failure: true,
        capture: Capture::Observe,
        ..RunOptions::default()
    };
    let rec = exec(&s, &opts, &mut port, &clock);
    assert_eq!(rec.outcome, Outcome::Failed);
    assert_eq!(rec.steps[1].capture, Some(json!({"fields": [{"text": REDACTED}]})));
    assert!(!format!("{rec:?}").contains("hunter2"));
}

const VISIBLE: &str = "  - tool: homeScreen\n    expectations:\n      - type: elementVisible\n        selector:\n          testTag: done\n";

#[test]
fn a_visible_element_passes_its_expectation() {
    let s = steps(VISIBLE);
    let (clock, log) = fixtures();
    let mut port = FakePort::new(&clock, &log);
    let rec = exec(&s, &RunOptions::default(), &mut port, &clock);
    assert_eq!(rec.outcome, Outcome::Passed);
    let e = &rec.steps[0].expectations;
    assert_eq!((e.len(), e[0].passed, e[0].label.as_str()), (1, true, "elementVisible testTag=\"done\""));
}

#[test]
fn a_missing_element_fails_after_its_timeout_on_the_clock() {
    let s = steps(VISIBLE);
    let (clock, log) = fixtures();
    let mut port = FakePort::new(&clock, &log);
    port.missing.push(json!({"testTag": "done"}));
    let rec = exec(&s, &RunOptions::default(), &mut port, &clock);
    assert_eq!(rec.outcome, Outcome::Failed);
    // The call took 10 ms, the wait its default timeout.
    assert_eq!(rec.steps[0].end_ms, 10 + DEFAULT_EXPECTATION_TIMEOUT_MS);
    assert!(!rec.steps[0].expectations[0].passed);
    let err = rec.error.unwrap();
    assert!(err.contains("expectation 1/1") && err.contains("elementVisible") && err.contains("5000ms"), "{err}");
}

#[test]
fn an_expectation_takes_its_own_timeout() {
    let s = steps(&VISIBLE.replace(
        "    expectations:\n",
        "    expectations:\n      - type: elementVisible\n        timeoutMs: 300\n        selector:\n          text: a\n",
    ));
    let (clock, log) = fixtures();
    let mut port = FakePort::new(&clock, &log);
    port.missing.push(json!({"text": "a"}));
    let rec = exec(&s, &RunOptions::default(), &mut port, &clock);
    assert_eq!((rec.outcome, rec.steps[0].end_ms), (Outcome::Failed, 310));
}

/// AutoMobile warns about a type it doesn't evaluate and goes on.
#[test]
fn an_unsupported_expectation_type_is_recorded_and_the_step_goes_on() {
    let s = steps("  - tool: homeScreen\n    expectations:\n      - type: hasAccessibilityIssues\n");
    let (clock, log) = fixtures();
    let mut port = FakePort::new(&clock, &log);
    let rec = exec(&s, &RunOptions::default(), &mut port, &clock);
    assert_eq!(rec.outcome, Outcome::Passed);
    let e = &rec.steps[0].expectations[0];
    assert!(!e.passed && e.error.as_deref().is_some_and(|m| m.contains("was not evaluated")), "{e:?}");
}

/// AutoMobile's reader is YAML 1.2, where these words aren't booleans.
#[test]
fn a_word_yaml_1_1_took_for_a_boolean_is_text() {
    for word in ["No", "Yes", "On", "Off", "n", "y"] {
        let s = steps(&format!("  - tool: tapOn\n    text: {word}\n"));
        let Some(Resolve::Element { selector, .. }) = &s[0].calls[0].resolve else { panic!("{word}: {:?}", s[0]) };
        assert_eq!(selector["text"], *word);
    }
}

#[test]
fn expectations_wait_for_absence_and_for_text() {
    let s = steps(
        "  - tool: homeScreen\n    expectations:\n      - type: elementAbsent\n        selector: {text: Loading}\n      - type: textEquals\n        selector: {testTag: n}\n        text: '3'\n      - type: textContains\n        text: item\n",
    );
    let (clock, log) = fixtures();
    let mut port = FakePort::new(&clock, &log);
    assert_eq!(exec(&s, &RunOptions::default(), &mut port, &clock).outcome, Outcome::Passed);
    let shown = |text: &str, exact: bool| Some(Shown { text: text.into(), exact });
    let waits: Vec<(Value, bool, Option<Shown>)> = port
        .resolved
        .iter()
        .filter_map(|r| match r {
            Resolve::Wait { selector, gone, shown, .. } => Some((Value::Object(selector.clone()), *gone, shown.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(
        waits,
        [
            (json!({"text": "Loading"}), true, None),
            (json!({"testTag": "n"}), false, shown("3", true)),
            (json!({}), false, shown("item", false))
        ]
    );
    for bad in [
        "      - type: textEquals\n",
        "      - type: elementAbsent\n",
        "      - type: textEquals\n        selector: {text: a}\n        text: b\n",
    ] {
        let s = steps(&format!("  - tool: homeScreen\n    expectations:\n{bad}"));
        let (clock, log) = fixtures();
        let mut port = FakePort::new(&clock, &log);
        assert_eq!(exec(&s, &RunOptions::default(), &mut port, &clock).outcome, Outcome::Failed, "{bad}");
    }
}

#[test]
fn expectation_fail_inverts_a_failure_and_a_pass() {
    let s = steps("  - tool: homeScreen\n    expectation: fail\n  - tool: homeScreen\n");
    assert!(s[0].expect_fail && s[0].ignored.is_empty());
    let (clock, log) = fixtures();
    let mut port = FakePort::new(&clock, &log);
    port.fail.push(("button", 1, failed("blocked")));
    let rec = exec(&s, &RunOptions::default(), &mut port, &clock);
    assert_eq!(rec.outcome, Outcome::Passed);
    assert!(rec.steps[0].expected_failure && rec.steps[0].error.as_deref() == Some("blocked"));
    assert!(!rec.steps[1].expected_failure);

    let (clock, log) = fixtures();
    let mut port = FakePort::new(&clock, &log);
    let rec = exec(&s[..1], &RunOptions::default(), &mut port, &clock);
    assert_eq!(rec.outcome, Outcome::Failed);
    assert!(rec.error.unwrap().contains("expected to fail but passed"));
}

#[test]
fn expectation_fail_inverts_after_the_retries() {
    let s = steps("  - tool: homeScreen\n    expectation: fail\n    retries: 1\n");
    let (clock, log) = fixtures();
    let mut port = FakePort::new(&clock, &log);
    port.fail.push(("button", 0, failed("blocked")));
    let rec = exec(&s, &RunOptions::default(), &mut port, &clock);
    assert_eq!((rec.outcome, rec.steps[0].attempts), (Outcome::Passed, 2));
}

#[test]
fn an_interrupted_step_stays_interrupted_under_expectation_fail() {
    let s = steps("  - tool: homeScreen\n    expectation: fail\n");
    let (clock, log) = fixtures();
    let mut port = FakePort::new(&clock, &log);
    port.fail.push(("button", 0, PortError::Interrupted("gone".into())));
    let rec = exec(&s, &RunOptions::default(), &mut port, &clock);
    assert_eq!(rec.outcome, Outcome::Interrupted);
    assert!(!rec.steps[0].expected_failure);
}

#[test]
fn an_interrupted_wait_interrupts_the_run() {
    let s = steps(VISIBLE);
    let (clock, log) = fixtures();
    let mut port = FakePort::new(&clock, &log);
    port.wait_error = Some(PortError::Interrupted("lease lost".into()));
    let rec = exec(&s, &RunOptions::default(), &mut port, &clock);
    assert_eq!(rec.outcome, Outcome::Interrupted);
}

#[test]
fn a_secret_in_an_expectation_selector_is_redacted() {
    let s = steps(&VISIBLE.replace("done", "${PW}"));
    let (clock, log) = fixtures();
    let mut port = FakePort::new(&clock, &log);
    port.missing.push(json!({"testTag": "hunter2"}));
    let opts = RunOptions {
        params: BTreeMap::from([("PW".to_string(), "hunter2".to_string())]),
        secret_parameters: vec!["PW".to_string()],
        ..RunOptions::default()
    };
    let rec = exec(&s, &opts, &mut port, &clock);
    let text = format!("{rec:?}");
    assert!(!text.contains("hunter2") && text.contains(REDACTED), "{text}");
}

#[test]
fn an_unknown_expectation_value_is_a_parse_error() {
    assert!(Plan::parse("name: t\nsteps:\n  - tool: homeScreen\n    expectation: maybe\n").is_err());
}

// ---- criticalSection ----

/// Three ports on one clock and log: the default one and one per device.
struct Rig {
    clock: FakeClock,
    log: Log,
    default: FakePort,
    a: FakePort,
    b: FakePort,
}

impl Rig {
    fn new() -> Self {
        let (clock, log) = fixtures();
        Rig { default: FakePort::new(&clock, &log), a: FakePort::new(&clock, &log), b: FakePort::new(&clock, &log), clock, log }
    }

    fn run(&mut self, yaml: &str) -> RunRecord {
        let plan = Plan::parse(&format!("name: t\ndevices: [A, B]\nsteps:\n{yaml}")).unwrap();
        let mapped = plan.map(None).unwrap();
        let devices =
            BTreeMap::from([("A".to_string(), &mut self.a as &mut dyn StepPort), ("B".to_string(), &mut self.b as &mut dyn StepPort)]);
        let mut ports = Ports { default: &mut self.default, devices };
        run(&mapped, &RunOptions::default(), &mut ports, &mut self.clock.clone(), &AtomicBool::new(false))
    }

    /// The `url` of every `open_url` call, in order.
    fn urls(&self) -> Vec<String> {
        self.log.borrow().iter().filter(|(m, _)| m == "open_url").map(|(_, a)| a["url"].as_str().unwrap().to_string()).collect()
    }
}

/// A step that opens `url` on `device`: one 10 ms call.
fn open(device: &str, url: &str) -> String {
    format!("{{tool: openLink, device: {device}, url: {url}}}")
}

fn section(device: &str, lock: &str, count: u32, extra: &str, steps: &[String]) -> String {
    format!(
        "  - tool: criticalSection\n    device: {device}\n    params: {{lock: {lock}, deviceCount: {count}, {extra} steps: [{}]}}\n",
        steps.join(", ")
    )
}

fn plain(device: &str, url: &str) -> String {
    format!("  - {}\n", open(device, url))
}

fn sec(rec: &StepRecord) -> &SectionRecord {
    rec.section.as_ref().unwrap()
}

#[test]
fn a_section_waits_at_the_barrier_for_device_count_devices() {
    let mut rig = Rig::new();
    // A reaches the lock first in plan order, then B does other work, then B arrives.
    let plan =
        [section("A", "L", 2, "", &[open("A", "a-in")]), plain("B", "b-before"), section("B", "L", 2, "", &[open("B", "b-in")])].concat();
    let rec = rig.run(&plan);
    assert_eq!(rec.outcome, Outcome::Passed, "{:?}", rec.error);
    // A's section did not start until B arrived.
    assert_eq!(rig.urls(), ["b-before", "a-in", "b-in"]);
    let a = rec.steps.iter().find(|s| s.device.as_deref() == Some("A")).unwrap();
    // A arrived at 0; B's step took until 10; the lock came to A at once.
    assert_eq!((a.start_ms, sec(a).wait_ms, sec(a).hold_ms, sec(a).device_count), (0, 10, 10, 2));
    // B arrived at 10, waited for A's section to end.
    let b = rec.steps.iter().rev().find(|s| s.device.as_deref() == Some("B")).unwrap();
    assert_eq!((b.start_ms, sec(b).wait_ms, sec(b).hold_ms), (10, 10, 10));
    assert_eq!(sec(b).steps[0].calls[0].args["url"], "b-in");
}

#[test]
fn the_lock_admits_one_device_at_a_time_in_arrival_order() {
    let yaml = format!(
        "name: t\ndevices: [A, B, C]\nsteps:\n{}{}{}",
        section("B", "L", 3, "", &[open("B", "b1"), open("B", "b2")]),
        section("A", "L", 3, "", &[open("A", "a1"), open("A", "a2")]),
        section("C", "L", 3, "", &[open("C", "c1"), open("C", "c2")])
    );
    let mapped = Plan::parse(&yaml).unwrap().map(None).unwrap();
    let (clock, log) = fixtures();
    let (mut d, mut a, mut b, mut c) =
        (FakePort::new(&clock, &log), FakePort::new(&clock, &log), FakePort::new(&clock, &log), FakePort::new(&clock, &log));
    let devices = BTreeMap::from([
        ("A".to_string(), &mut a as &mut dyn StepPort),
        ("B".to_string(), &mut b as &mut dyn StepPort),
        ("C".to_string(), &mut c as &mut dyn StepPort),
    ]);
    let rec = run(&mapped, &RunOptions::default(), &mut Ports { default: &mut d, devices }, &mut clock.clone(), &AtomicBool::new(false));
    assert_eq!(rec.outcome, Outcome::Passed, "{:?}", rec.error);
    let urls: Vec<String> = log.borrow().iter().map(|(_, a)| a["url"].as_str().unwrap().to_string()).collect();
    // Arrival order B, A, C; each holder's steps are contiguous.
    assert_eq!(urls, ["b1", "b2", "a1", "a2", "c1", "c2"]);
    // The holds don't overlap: each device is admitted at or after the last one let go.
    let mut free_at = 0;
    for s in &rec.steps {
        let admitted = s.start_ms + sec(s).wait_ms;
        assert!(admitted >= free_at, "{s:?}");
        free_at = s.end_ms;
    }
}

#[test]
fn a_device_that_never_arrives_fails_the_waiting_track_at_its_timeout() {
    let mut rig = Rig::new();
    let plan = [plain("B", "b-only"), section("A", "L", 2, "timeout: 500,", &[open("A", "a-in")]), plain("A", "a-after")].concat();
    let rec = rig.run(&plan);
    assert_eq!(rec.outcome, Outcome::Failed);
    assert_eq!(rig.urls(), ["b-only"], "the section's steps never ran, and A's track ended");
    let a = rec.steps.iter().find(|s| s.tool == "criticalSection").unwrap();
    assert_eq!((a.status, sec(a).wait_ms, sec(a).hold_ms, sec(a).steps.len()), (StepStatus::Failed, 500, 0, 0));
    let error = a.error.as_deref().unwrap();
    assert!(error.contains("timed out") && error.contains("1/2") && error.contains("500ms"), "{error}");
    assert!(rec.error.as_deref().unwrap().starts_with("step 2 `criticalSection`"), "{:?}", rec.error);
}

#[test]
fn the_default_timeout_is_thirty_seconds() {
    let mut rig = Rig::new();
    let rec = rig.run(&section("A", "L", 2, "", &[open("A", "a-in")]));
    let a = &rec.steps[0];
    assert_eq!((rec.outcome, sec(a).wait_ms), (Outcome::Failed, 30_000));
    assert_eq!(rec.end_ms, 30_000);
}

#[test]
fn a_failure_inside_a_section_releases_the_lock_and_fails_only_that_track() {
    let mut rig = Rig::new();
    rig.a.fail.push(("open_url", 2, failed("device A is stuck")));
    let plan = [
        section("A", "L", 2, "", &[open("A", "a1"), open("A", "a2"), open("A", "a3")]),
        section("B", "L", 2, "", &[open("B", "b1")]),
        plain("A", "a-after"),
        plain("B", "b-after"),
    ]
    .concat();
    let rec = rig.run(&plan);
    assert_eq!(rec.outcome, Outcome::Failed);
    // a3 and A's later step never ran; B got the lock and went on.
    assert_eq!(rig.urls(), ["a1", "a2", "b1", "b-after"]);
    let a = &rec.steps[0];
    assert_eq!(a.status, StepStatus::Failed);
    assert_eq!(sec(a).steps.len(), 2, "the nested steps that ran");
    let error = a.error.as_deref().unwrap();
    assert!(error.contains("steps[2]") && error.contains("device A is stuck"), "{error}");
    let b = rec.steps.iter().find(|s| s.device.as_deref() == Some("B") && s.tool == "criticalSection").unwrap();
    assert_eq!(b.status, StepStatus::Passed);
    assert!(rec.error.as_deref().unwrap().contains("device A is stuck"), "{:?}", rec.error);
}

#[test]
fn an_optional_section_that_fails_is_skipped_and_the_track_goes_on() {
    let mut rig = Rig::new();
    rig.a.fail.push(("open_url", 1, failed("nope")));
    let plan = format!(
        "  - tool: criticalSection\n    device: A\n    optional: true\n    params: {{lock: L, deviceCount: 1, steps: [{}]}}\n{}",
        open("A", "a1"),
        plain("A", "a-after")
    );
    let rec = rig.run(&plan);
    assert_eq!(rec.outcome, Outcome::Passed, "{:?}", rec.error);
    assert_eq!((rec.steps[0].status, rig.urls()), (StepStatus::Skipped, vec!["a1".to_string(), "a-after".to_string()]));
}

#[test]
fn an_interruption_inside_a_section_ends_the_run() {
    let mut rig = Rig::new();
    rig.a.fail.push(("open_url", 1, PortError::Interrupted("device gone".into())));
    let plan = [section("A", "L", 2, "", &[open("A", "a1")]), section("B", "L", 2, "", &[open("B", "b1")])].concat();
    let rec = rig.run(&plan);
    assert_eq!(rec.outcome, Outcome::Interrupted);
    assert_eq!(rig.urls(), ["a1"]);
}

#[test]
fn a_lock_is_used_again_by_the_next_generation() {
    let mut rig = Rig::new();
    let plan = [
        section("A", "L", 2, "", &[open("A", "a1")]),
        section("B", "L", 2, "", &[open("B", "b1")]),
        section("A", "L", 2, "", &[open("A", "a2")]),
        section("B", "L", 2, "", &[open("B", "b2")]),
    ]
    .concat();
    let rec = rig.run(&plan);
    assert_eq!(rec.outcome, Outcome::Passed, "{:?}", rec.error);
    assert_eq!(rig.urls(), ["a1", "b1", "a2", "b2"]);
}

#[test]
fn a_cancel_before_a_turn_ends_a_waiting_run() {
    let mut rig = Rig::new();
    let plan = section("A", "L", 2, "", &[open("A", "a1")]);
    let mapped = Plan::parse(&format!("name: t\ndevices: [A, B]\nsteps:\n{plan}")).unwrap().map(None).unwrap();
    let devices = BTreeMap::from([("A".to_string(), &mut rig.a as &mut dyn StepPort), ("B".to_string(), &mut rig.b as &mut dyn StepPort)]);
    let cancel = AtomicBool::new(true);
    let rec = run(&mapped, &RunOptions::default(), &mut Ports { default: &mut rig.default, devices }, &mut rig.clock.clone(), &cancel);
    assert_eq!(rec.outcome, Outcome::Canceled);
    assert!(rec.steps.is_empty());
}

#[test]
fn the_corpus_section_plans_run() {
    for name in ["ios-corpus-dual-device-critical-section.yaml", "res-yaml-anchors-test.yaml"] {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/plan_corpus").join(name);
        let plan = Plan::parse(&std::fs::read_to_string(path).unwrap()).unwrap();
        let mapped = plan.map(Some(crate::plan::PlanPlatform::Ios)).unwrap();
        let (clock, log) = fixtures();
        let mut default = FakePort::new(&clock, &log);
        let mut device_ports: Vec<(String, FakePort)> =
            plan.devices.iter().map(|d| (d.label.clone(), FakePort::new(&clock, &log))).collect();
        let devices = device_ports.iter_mut().map(|(l, p)| (l.clone(), p as &mut dyn StepPort)).collect();
        let rec = run(
            &mapped,
            &RunOptions::default(),
            &mut Ports { default: &mut default, devices },
            &mut clock.clone(),
            &AtomicBool::new(false),
        );
        assert_eq!(rec.outcome, Outcome::Passed, "{name}: {:?}", rec.error);
        assert!(rec.steps.iter().any(|s| s.section.is_some()), "{name}");
    }
}

#[test]
fn a_cancel_during_a_barrier_wait_ends_the_run_within_one_slice() {
    use std::sync::Arc;
    /// Flips the cancel flag once a sleep has passed 1 s.
    struct CancelingClock(FakeClock, Arc<AtomicBool>);
    impl Clock for CancelingClock {
        fn now_ms(&mut self) -> u64 {
            self.0.now_ms()
        }
        fn sleep_ms(&mut self, ms: u64) {
            assert!(ms <= 250, "a sleep of {ms} ms outlasts the cancel check");
            self.0.sleep_ms(ms);
            if self.0.now_ms() >= 1_000 {
                self.1.store(true, Ordering::SeqCst);
            }
        }
    }
    let mut rig = Rig::new();
    let plan = Plan::parse(&format!("name: t\ndevices: [A, B]\nsteps:\n{}", section("A", "L", 2, "", &[open("A", "a-in")]))).unwrap();
    let mapped = plan.map(None).unwrap();
    let devices = BTreeMap::from([("A".to_string(), &mut rig.a as &mut dyn StepPort), ("B".to_string(), &mut rig.b as &mut dyn StepPort)]);
    let cancel = Arc::new(AtomicBool::new(false));
    let mut clock = CancelingClock(rig.clock.clone(), cancel.clone());
    let rec = run(&mapped, &RunOptions::default(), &mut Ports { default: &mut rig.default, devices }, &mut clock, &cancel);
    assert_eq!(rec.outcome, Outcome::Canceled);
    assert_eq!(rec.end_ms, 1_000, "the 30 s timeout was not waited out");
}

#[test]
fn an_optional_section_that_times_out_is_skipped_and_its_track_goes_on() {
    let mut rig = Rig::new();
    let plan = format!(
        "  - tool: criticalSection\n    device: A\n    optional: true\n    params: {{lock: L, deviceCount: 2, timeout: 500, steps: [{}]}}\n{}",
        open("A", "a-in"),
        plain("A", "a-after")
    );
    let rec = rig.run(&plan);
    assert_eq!(rec.outcome, Outcome::Passed, "{:?}", rec.error);
    assert_eq!(rec.error, None);
    assert_eq!(rec.steps[0].status, StepStatus::Skipped);
    assert_eq!(sec(&rec.steps[0]).wait_ms, 500);
    assert_eq!(rig.urls(), ["a-after"]);
}

#[test]
fn a_look_for_step_runs_through_the_ports_search_and_records_one_call() {
    struct Searching(Rc<RefCell<Vec<(String, Resolve)>>>);
    impl StepPort for Searching {
        fn call(&mut self, method: &str, _: Value) -> Result<Value, PortError> {
            panic!("the executor sent `{method}` itself");
        }
        fn search(&mut self, method: &str, resolve: &Resolve) -> Searched {
            self.0.borrow_mut().push((method.to_string(), resolve.clone()));
            Searched { outcome: Ok(json!({"found": true, "swipes": 3})), swipes: 3 }
        }
    }
    let s = steps(
        "  - tool: swipeOn\n    direction: ${way}\n    expect:\n      contains: '\"found\":true'\n    lookFor:\n      text: ${row}\n      maxTime: 5000\n",
    );
    let seen = Rc::default();
    let mut port = Searching(Rc::clone(&seen));
    let mut ports = Ports { default: &mut port, devices: BTreeMap::new() };
    let opts = RunOptions {
        params: [("way", "up"), ("row", "Row 9")].map(|(k, v)| (k.to_string(), v.to_string())).into(),
        ..RunOptions::default()
    };
    let rec = run(&s, &opts, &mut ports, &mut FakeClock::default(), &AtomicBool::new(false));
    assert_eq!(rec.outcome, Outcome::Passed, "{:?}", rec.error);
    // The port got the search with its placeholders filled; the record has the one call.
    let seen = seen.borrow();
    let (method, Resolve::Gesture { direction, look_for, max_time_ms, .. }) = &seen[0] else { panic!("a gesture") };
    assert_eq!((method.as_str(), direction.as_str(), *max_time_ms), ("swipe", "up", Some(5000)));
    assert_eq!(look_for.as_ref().unwrap()["text"], "Row 9");
    let calls = &rec.steps[0].calls;
    assert_eq!((calls.len(), calls[0].method.as_str(), calls[0].args["swipes"].clone()), (1, "swipe", json!(3)));
    assert_eq!(calls[0].args["lookFor"], json!({"text": "Row 9"}));
}

#[test]
fn a_port_that_cannot_search_fails_a_look_for_step_and_a_plain_swipe_still_goes() {
    let (clock, log) = fixtures();
    struct Plain(Log);
    impl StepPort for Plain {
        fn call(&mut self, method: &str, args: Value) -> Result<Value, PortError> {
            self.0.borrow_mut().push((method.to_string(), args));
            Ok(Value::Null)
        }
    }
    let s = steps("  - tool: swipeOn\n    direction: up\n    lookFor:\n      text: x\n");
    let mut port = Plain(log.clone());
    let mut ports = Ports { default: &mut port, devices: BTreeMap::new() };
    let rec = run(&s, &RunOptions::default(), &mut ports, &mut clock.clone(), &AtomicBool::new(false));
    assert_eq!(rec.outcome, Outcome::Failed);
    assert!(rec.steps[0].error.as_deref().is_some_and(|e| e.contains("can't run `lookFor`")), "{:?}", rec.steps[0].error);
    assert!(log.borrow().is_empty());
    // Without `lookFor`, a swipe is one call, as before.
    let s = steps("  - tool: swipeOn\n    direction: up\n");
    let mut ports = Ports { default: &mut port, devices: BTreeMap::new() };
    let rec = run(&s, &RunOptions::default(), &mut ports, &mut clock.clone(), &AtomicBool::new(false));
    assert_eq!(rec.outcome, Outcome::Passed);
    assert_eq!(log.borrow().len(), 1);
}

#[test]
fn a_look_for_search_that_fails_still_records_its_call_and_redacts_a_secret_in_it() {
    struct Missing;
    impl StepPort for Missing {
        fn call(&mut self, method: &str, _: Value) -> Result<Value, PortError> {
            panic!("the executor sent `{method}` itself");
        }
        fn search(&mut self, _: &str, _: &Resolve) -> Searched {
            Searched { outcome: Err(PortError::Failed("text hunter2 not found after 4 swipes".into())), swipes: 4 }
        }
    }
    let s = steps("  - tool: swipeOn\n    direction: up\n    lookFor:\n      text: ${PASSWORD}\n");
    let mut ports = Ports { default: &mut Missing, devices: BTreeMap::new() };
    let opts = RunOptions {
        params: [("PASSWORD".to_string(), "hunter2".to_string())].into(),
        secret_parameters: vec!["PASSWORD".into()],
        ..RunOptions::default()
    };
    let rec = run(&s, &opts, &mut ports, &mut FakeClock::default(), &AtomicBool::new(false));
    assert_eq!(rec.outcome, Outcome::Failed);
    // What was tried is on the record, with the secret out of the call and out of the error.
    let calls = &rec.steps[0].calls;
    assert_eq!((calls.len(), calls[0].args["swipes"].clone()), (1, json!(4)));
    assert_eq!(calls[0].args["lookFor"], json!({"text": REDACTED}));
    let error = rec.steps[0].error.clone().unwrap();
    assert!(error.contains("not found after 4 swipes") && !error.contains("hunter2"), "{error}");
    assert!(!format!("{rec:?}").contains("hunter2"), "the record never holds the secret");
}
