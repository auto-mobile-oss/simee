#![allow(clippy::unwrap_used)]

use std::cell::Cell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::atomic::AtomicBool;

use serde_json::{Value, json};
use sim_core::form_factor::FormFactor;

use super::run::{Clock, Outcome, PortError, Ports, RunOptions, StepPort, StepStatus, run};
use super::*;

#[derive(Default)]
struct Port {
    calls: Vec<String>,
    /// What `observe` answers.
    observe: Value,
}

impl StepPort for Port {
    fn call(&mut self, method: &str, _args: Value) -> Result<Value, PortError> {
        self.calls.push(method.to_string());
        Ok(if method == "observe" { self.observe.clone() } else { json!({"ok": true}) })
    }
}

#[derive(Default)]
struct Time(Rc<Cell<u64>>);

impl Clock for Time {
    fn now_ms(&mut self) -> u64 {
        self.0.get()
    }
    fn sleep_ms(&mut self, ms: u64) {
        self.0.set(self.0.get() + ms);
    }
}

fn facts(platform: PlanPlatform, ff: FormFactor) -> DeviceFacts {
    DeviceFacts { platform: Some(platform), form_factor: Some(ff), ..DeviceFacts::default() }
}

fn exec(yaml: &str, facts: DeviceFacts, observe: Value) -> (run::RunRecord, Vec<String>) {
    let plan = Plan::parse(yaml).unwrap();
    let steps = plan.map(None).unwrap();
    let opts = RunOptions { facts, requires: plan.requires.clone(), ..RunOptions::default() };
    let mut port = Port { observe, ..Port::default() };
    let rec =
        run(&steps, &opts, &mut Ports { default: &mut port, devices: BTreeMap::new() }, &mut Time::default(), &AtomicBool::new(false));
    (rec, port.calls)
}

const GROUP: &str = "name: t
steps:
  - tool: homeScreen
  - when:
      platform: ios
      formFactor: [tablet, foldable]
    steps:
      - tool: observe
      - tool: homeScreen
  - tool: observe
    when: { platform: android }
";

#[test]
fn a_when_group_flattens_into_guarded_steps() {
    let p = Plan::parse(GROUP).unwrap();
    assert_eq!(p.steps.len(), 4);
    assert!(p.steps[0].guards.is_empty());
    assert_eq!(p.steps[1].guards, p.steps[2].guards);
    let Guard::When(w) = &p.steps[1].guards[0] else { panic!("a when") };
    assert_eq!((w.platform.clone(), w.form_factor.clone()), (vec![PlanPlatform::Ios], vec![FormFactor::Tablet, FormFactor::Foldable]));
    assert_eq!(p.steps[3].guards.len(), 1);
}

#[test]
fn steps_under_a_false_condition_are_skipped_with_the_reason() {
    let (rec, calls) = exec(GROUP, facts(PlanPlatform::Ios, FormFactor::Phone), json!({}));
    assert_eq!(rec.outcome, Outcome::Passed);
    let status: Vec<_> = rec.steps.iter().map(|s| s.status).collect();
    assert_eq!(status, [StepStatus::Passed, StepStatus::Skipped, StepStatus::Skipped, StepStatus::Skipped]);
    assert_eq!(rec.steps[1].skip_reason.as_deref(), Some("`when` is false: the device is a phone, not a tablet or foldable"));
    assert_eq!(rec.steps[3].skip_reason.as_deref(), Some("`when` is false: the device is ios, not android"));
    assert_eq!(calls, ["button"], "a skipped step sends no call");
}

#[test]
fn steps_under_a_true_condition_run() {
    let (rec, calls) = exec(GROUP, facts(PlanPlatform::Ios, FormFactor::Tablet), json!({}));
    assert_eq!(calls.len(), 3);
    assert_eq!(rec.steps[3].status, StepStatus::Skipped);
    assert!(rec.steps[1].skip_reason.is_none());
    let (_, calls) = exec(GROUP, facts(PlanPlatform::Android, FormFactor::Phone), json!({}));
    assert_eq!(calls, ["button", "observe"]);
}

#[test]
fn an_unknown_fact_does_not_satisfy_a_condition() {
    let (rec, _) = exec(GROUP, DeviceFacts::default(), json!({}));
    assert_eq!(rec.steps[1].skip_reason.as_deref(), Some("`when` is false: the device's platform is unknown"));
}

#[test]
fn when_reads_the_previous_steps_output_like_expect() {
    let yaml = "name: t
steps:
  - tool: observe
  - tool: observe
    when: { contains: 'Welcome back' }
  - tool: observe
    when: { notContains: 'Welcome back' }
";
    let (rec, calls) = exec(yaml, DeviceFacts::default(), json!({"title": "Welcome back"}));
    assert_eq!(calls, ["observe", "observe"]);
    assert_eq!(rec.steps[2].skip_reason.as_deref(), Some("`when` is false: the previous output contains `Welcome back`"));
    let (rec, _) = exec(yaml, DeviceFacts::default(), json!({"title": "Sign in"}));
    assert_eq!(rec.steps[1].skip_reason.as_deref(), Some("`when` is false: the previous output does not contain `Welcome back`"));
    assert_eq!(rec.steps[2].status, StepStatus::Passed);
}

#[test]
fn a_skipped_step_leaves_the_previous_output_alone() {
    let yaml = "name: t
steps:
  - tool: observe
  - tool: homeScreen
    when: { platform: watchos }
  - tool: homeScreen
    when: { contains: 'hello' }
";
    let (_, calls) = exec(yaml, facts(PlanPlatform::Ios, FormFactor::Phone), json!({"say": "hello"}));
    assert_eq!(calls, ["observe", "button"]);
}

#[test]
fn nested_groups_need_every_condition() {
    let yaml = "name: t
steps:
  - when: { platform: ios }
    steps:
      - when: { formFactor: tablet }
        steps:
          - tool: homeScreen
      - tool: observe
";
    let p = Plan::parse(yaml).unwrap();
    assert_eq!((p.steps[0].guards.len(), p.steps[1].guards.len()), (2, 1));
    let (_, calls) = exec(yaml, facts(PlanPlatform::Ios, FormFactor::Phone), json!({}));
    assert_eq!(calls, ["observe"]);
}

#[test]
fn bad_conditions_are_refused_where_they_are() {
    let bad = |when: &str| Plan::parse(&format!("name: t\nsteps:\n  - tool: homeScreen\n    when: {when}\n")).unwrap_err();
    assert!(bad("{ platform: symbian }").message.contains("android, ios"));
    assert!(bad("{ formFactor: toaster }").message.contains("phone"));
    assert!(bad("{ color: red }").message.contains("no `color` key"));
    assert!(bad("{}").message.contains("names a key"));
    assert!(bad("yes").message.contains("mapping"));
    assert_eq!(bad("{ platform: [] }").line, 3);
    let e = Plan::parse("name: t\nsteps:\n  - when: { platform: ios }\n    steps: []\n").unwrap_err();
    assert!(e.message.contains("empty"), "{e}");
    let e = Plan::parse("name: t\nsteps:\n  - when: { platform: ios }\n    steps:\n      - label: no tool\n").unwrap_err();
    assert!(e.message.contains("steps[1]") && e.message.contains("needs a `tool`"), "{e}");
}

#[test]
fn a_when_on_a_critical_section_step_guards_the_section() {
    let yaml = "name: t
devices: [a]
steps:
  - tool: criticalSection
    device: a
    when: { platform: android }
    lock: l
    deviceCount: 1
    steps:
      - tool: homeScreen
        device: a
        when: { formFactor: tablet }
";
    let p = Plan::parse(yaml).unwrap();
    assert_eq!(p.steps[0].guards.len(), 1);
    assert_eq!(p.steps[0].nested[0].guards.len(), 1);
    let (rec, calls) = exec(yaml, facts(PlanPlatform::Ios, FormFactor::Phone), json!({}));
    assert_eq!((rec.steps[0].status, calls.len()), (StepStatus::Skipped, 0));
    let (rec, calls) = exec(yaml, facts(PlanPlatform::Android, FormFactor::Phone), json!({}));
    assert_eq!(rec.outcome, Outcome::Passed);
    assert_eq!(calls.len(), 0, "the nested step is skipped on a phone");
    assert_eq!(rec.steps[0].section.as_ref().unwrap().steps[0].status, StepStatus::Skipped);
}

// ---- requires ---------------------------------------------------------------------------------

const REQUIRES: &str = "name: t
requires:
  platform: android
  form_factor: tablet
  os: { minimum: '14' }
steps:
  - tool: homeScreen
";

#[test]
fn requires_is_the_session_open_requirement() {
    let p = Plan::parse(REQUIRES).unwrap();
    let r = p.requires.unwrap();
    assert_eq!((r.platform, r.form_factor), (sim_core::platform::Platform::Android, Some(FormFactor::Tablet)));
    // camelCase, as the rest of a plan writes it.
    let c = Plan::parse("name: t\nrequires: { platform: ios, formFactor: phone }\nsteps:\n  - tool: homeScreen\n").unwrap();
    assert_eq!(c.requires.unwrap().form_factor, Some(FormFactor::Phone));
    let e = Plan::parse("name: t\nrequires: { platform: ios, apps: [x] }\nsteps:\n  - tool: homeScreen\n").unwrap_err();
    assert_eq!(e.line, 2);
    assert!(e.message.contains("requires.apps"), "{e}");
    let e = Plan::parse("name: t\nrequires: { platform: symbian }\nsteps:\n  - tool: homeScreen\n").unwrap_err();
    assert!(e.message.starts_with("`requires`:"), "{e}");
    assert!(Plan::parse("name: t\nrequires: ios\nsteps:\n  - tool: homeScreen\n").is_err());
}

#[test]
fn an_unmet_requirement_skips_the_run_with_the_reason() {
    let met = DeviceFacts { os_version: Some("15.1".into()), ..facts(PlanPlatform::Android, FormFactor::Tablet) };
    let (rec, calls) = exec(REQUIRES, met, json!({}));
    assert_eq!((rec.outcome, calls.len()), (Outcome::Passed, 1));

    let cases = [
        (facts(PlanPlatform::Ios, FormFactor::Tablet), "platform android, but the device is ios"),
        (facts(PlanPlatform::Android, FormFactor::Phone), "form factor tablet, but the device is a phone"),
        (
            DeviceFacts { os_version: Some("13".into()), ..facts(PlanPlatform::Android, FormFactor::Tablet) },
            "an OS release 14 or later, but the device runs 13",
        ),
        (facts(PlanPlatform::Android, FormFactor::Tablet), "an OS release: the device's OS version is unknown"),
        (DeviceFacts::default(), "platform android: the device's platform is unknown"),
    ];
    for (f, why) in cases {
        let (rec, calls) = exec(REQUIRES, f, json!({}));
        assert_eq!(rec.outcome, Outcome::Skipped, "{why}");
        assert_eq!(rec.error.as_deref(), Some(format!("the plan requires {why}").as_str()));
        assert!(rec.steps.is_empty() && calls.is_empty());
    }
}

#[test]
fn requirement_checks_sub_platform_and_hardware() {
    let req = |json: Value| sim_core::broker::requirement::Requirement::from_json(&json).unwrap();
    let ipad = facts(PlanPlatform::Ios, FormFactor::Tablet);
    assert!(cond::check_requirement(&req(json!({"platform": "ios", "sub_platform": "ipados"})), &ipad).is_ok());
    let e = cond::check_requirement(&req(json!({"platform": "ios", "sub_platform": "watchos"})), &ipad).unwrap_err();
    assert_eq!(e, "sub-platform watchos, but the device is ipados");
    let tv = facts(PlanPlatform::Android, FormFactor::Tv);
    assert!(
        cond::check_requirement(&req(json!({"platform": "android", "sub_platform": "androidtv", "hardware": {"archetype": "tv"}})), &tv)
            .is_ok()
    );
    let e = cond::check_requirement(&req(json!({"platform": "android", "hardware": {"exact": "pixel_8"}})), &tv).unwrap_err();
    assert_eq!(e, "hardware pixel_8: the device's hardware is unknown");
    let pixel = DeviceFacts { hardware: Some("pixel_8".into()), ..tv };
    assert!(cond::check_requirement(&req(json!({"platform": "android", "hardware": {"exact": "pixel_8"}})), &pixel).is_ok());
    let check = |json: Value, on: &DeviceFacts| cond::check_requirement(&req(json), on);
    let of_family = json!({"platform": "android", "hardware": {"family": "pixel_pro"}});
    assert_eq!(check(of_family, &pixel).unwrap_err(), "hardware family pixel_pro, but the device is pixel_8");
    assert!(
        check(
            json!({"platform": "android", "hardware": {"family": "pixel"}, "os": {"api_level_min": 34}}),
            &DeviceFacts { api_level: Some(35), ..pixel.clone() }
        )
        .is_ok()
    );
    let level = json!({"platform": "android", "os": {"api_level": 34}});
    assert_eq!(check(level.clone(), &pixel).unwrap_err(), "API 34: the device's API level is unknown");
    assert_eq!(check(level, &DeviceFacts { api_level: Some(35), ..pixel }).unwrap_err(), "API 34, but the device is API 35");
    // tvOS is an iOS-family device.
    assert!(
        cond::check_requirement(&req(json!({"platform": "ios", "sub_platform": "tvos"})), &facts(PlanPlatform::Tvos, FormFactor::Tv))
            .is_ok()
    );
}
