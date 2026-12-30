#![allow(clippy::unwrap_used)]

use super::super::tests::{Fake, dir};
use super::super::*;
use super::*;

const PLAN: &str = "name: s\nsteps:\n  - tool: pressButton\n    button: home\n  - tool: tapOn\n    text: Settings\n";

/// Runs [`PLAN`] with the folder `screens` under `state`.
fn go(f: &mut Fake, state: &Path, run: &str, mode: &str) -> Result<Value, String> {
    go_with(f, state, run, mode, PLAN)
}

fn go_with(f: &mut Fake, state: &Path, run: &str, mode: &str, plan: &str) -> Result<Value, String> {
    let req = parse_request(
        &json!({"plan": plan, "run": run, "screens": state.join("screens"), "screens_mode": mode, "params": {"pw": "Settings"}}),
    )?;
    execute_on(f, state, None, "A1", &json!({"device": "A1"}), None, req, &mut Quick(0))
}

/// Time that passes only by waiting.
struct Quick(u64);

impl Clock for Quick {
    fn now_ms(&mut self) -> u64 {
        self.0
    }
    fn sleep_ms(&mut self, ms: u64) {
        self.0 += ms;
    }
}

fn showing(label: &str) -> Fake {
    let mut f = Fake::default();
    f.show(label);
    f
}

#[test]
fn a_written_folder_checks_clean_again_and_again() {
    let d = dir("screens-clean");
    let rec = go(&mut Fake::default(), d.path(), "write_clean", "write").expect("write");
    assert_eq!((rec["status"].as_str(), rec["screens"]["written"].as_u64()), (Some("passed"), Some(2)), "{rec}");
    let kept = load(&d.path().join("screens")).expect("reads").expect("there");
    assert_eq!(kept.steps.iter().map(|s| s.tool.as_str()).collect::<Vec<_>>(), ["pressButton", "tapOn"]);
    assert!(d.path().join("screens/step-002.png").is_file());
    for i in 0..10 {
        let rec = go(&mut Fake::default(), d.path(), &format!("check_clean_{i}"), "check").expect("check");
        assert_eq!((rec["status"].as_str(), rec["screens"]["compared"].as_u64()), (Some("passed"), Some(2)), "{rec}");
        assert!(rec.get("diverged_step").is_none());
    }
}

#[test]
fn a_changed_screen_fails_at_its_step_with_both_pictures_and_nothing_more_is_sent() {
    let d = dir("screens-differ");
    go(&mut Fake::default(), d.path(), "write_differ", "write").expect("write");
    let mut f = showing("Preferences");
    let rec = go(&mut f, d.path(), "check_differ", "check").expect("check");
    assert_eq!((rec["status"].as_str(), rec["diverged_step"].as_u64()), (Some("failed"), Some(1)), "{rec}");
    let error = rec["error"].as_str().expect("error");
    assert!(error.contains("step 1 `pressButton`") && error.contains("Settings") && error.contains("Preferences"), "{error}");
    let how = &rec["steps"][0]["divergence"];
    assert_eq!((how["missing"][0]["text"].as_str(), how["unexpected"][0]["text"].as_str()), (Some("Settings"), Some("Preferences")));
    for key in ["expected_screenshot", "found_screenshot"] {
        assert!(Path::new(how[key].as_str().expect(key)).is_file(), "{how}");
    }
    assert!(!f.called("tap"), "step 2 is not sent");
}

#[test]
fn a_screen_that_becomes_the_recorded_one_passes() {
    let d = dir("screens-late");
    go(&mut Fake::default(), d.path(), "write_late", "write").expect("write");
    let mut f = Fake::default();
    f.show_until("Loading", 3);
    let rec = go(&mut f, d.path(), "check_late", "check").expect("check");
    assert_eq!(rec["status"], "passed", "{rec}");
}

#[test]
fn an_ignore_rule_outlives_writing_the_screens_again() {
    let d = dir("screens-rule");
    let folder = d.path().join("screens");
    go(&mut Fake::default(), d.path(), "write_rule", "write").expect("write");
    let mut kept = load(&folder).expect("reads").expect("there");
    kept.ignore = serde_json::from_value(json!([{"role": "button", "text": "Settings|Preferences"}])).expect("rule");
    save(&folder, &kept).expect("saved");
    let rec = go(&mut Fake::default(), d.path(), "again_rule", "write").expect("write");
    assert_eq!(rec["status"], "passed", "{rec}");
    assert_eq!(load(&folder).expect("reads").expect("there").ignore.len(), 1);
    // The first step's screen passes under the rule; the second step then finds no `Settings` to tap.
    let rec = go(&mut showing("Preferences"), d.path(), "check_rule", "check").expect("check");
    assert!(rec.get("diverged_step").is_none(), "{rec}");
    assert_eq!((rec["screens"]["compared"].as_u64(), rec["status"].as_str()), (Some(1), Some("failed")));
}

#[test]
fn a_run_that_fails_leaves_the_folder_as_it_was() {
    let d = dir("screens-failed");
    go(&mut Fake::default(), d.path(), "write_first", "write").expect("write");
    let before = std::fs::read_to_string(d.path().join("screens").join(FILE)).expect("file");
    let rec = go(&mut showing("Preferences"), d.path(), "write_failed", "write").expect("run");
    assert_eq!(rec["status"], "failed", "{rec}");
    assert_eq!(std::fs::read_to_string(d.path().join("screens").join(FILE)).expect("file"), before);
    assert!(d.path().join("screens/step-001.png").is_file());
}

#[test]
fn a_missing_folder_another_plan_s_or_another_platform_s_sends_nothing() {
    let d = dir("screens-refused");
    let mut f = Fake::default();
    assert!(go(&mut f, d.path(), "no_folder", "check").unwrap_err().contains("no screens.json there"));
    go(&mut Fake::default(), d.path(), "write_refused", "write").expect("write");
    let other = "name: o\nsteps:\n  - tool: tapOn\n    text: Settings\n  - tool: tapOn\n    text: Settings\n";
    assert!(go_with(&mut f, d.path(), "other_plan", "check", other).unwrap_err().contains("write the screens again"));
    let folder = d.path().join("screens");
    let mut kept = load(&folder).expect("reads").expect("there");
    kept.platform = "ios".into();
    save(&folder, &kept).expect("saved");
    assert!(go(&mut f, d.path(), "other_platform", "check").unwrap_err().contains("ios's"));
    assert!(!f.called("tap") && !f.called("button"));
}

#[test]
fn a_secret_stays_out_of_the_folder_and_a_plan_with_one_has_no_picture() {
    let d = dir("screens-secret");
    let plan = "name: s\nsecretParameters: [pw]\nsteps:\n  - tool: tapOn\n    text: ${pw}\n";
    let rec = go_with(&mut Fake::default(), d.path(), "write_secret", "write", plan).expect("write");
    assert_eq!(rec["status"], "passed", "{rec}");
    let text = std::fs::read_to_string(d.path().join("screens").join(FILE)).expect("file");
    assert!(!text.contains("Settings") && text.contains("[redacted]") && !text.contains("screenshot"), "{text}");
    let rec = go_with(&mut Fake::default(), d.path(), "check_secret", "check", plan).expect("check");
    assert_eq!(rec["status"], "passed", "{rec}");
}

#[test]
fn a_run_that_compared_nothing_is_no_pass() {
    let d = dir("screens-none");
    go(&mut Fake::default(), d.path(), "write_none", "write").expect("write");
    let skipped = "name: s\nsteps:\n  - when: { platform: ios }\n    steps:\n      - tool: pressButton\n        button: home\n      - tool: tapOn\n        text: Settings\n";
    let rec = go_with(&mut Fake::default(), d.path(), "check_none", "check", skipped).expect("check");
    assert_eq!(rec["status"], "failed", "{rec}");
    assert!(rec["error"].as_str().is_some_and(|e| e.contains("no step's screen was compared")), "{rec}");
}

#[test]
fn a_call_s_screens_are_checked_before_anything_runs() {
    let absolute = std::env::temp_dir().join("s");
    assert_eq!(parse(&json!({})), Ok(None));
    assert_eq!(parse(&json!({"screens": absolute})), Ok(Some(Ask { dir: absolute.clone(), mode: Mode::Check })));
    for (p, why) in [
        (json!({"screens": "s"}), "absolute path"),
        (json!({"screens": absolute, "screens_mode": "update"}), "not `update`"),
        (json!({"screens_mode": "write"}), "goes with `screens`"),
    ] {
        assert!(parse(&p).unwrap_err().contains(why), "{p}");
    }
}

#[test]
fn only_the_folder_s_own_pictures_are_read_or_removed() {
    for (name, own) in
        [("step-001.png", true), ("step-.png", false), ("../step-001.png", false), ("step-1/../../a.png", false), ("a.png", false)]
    {
        assert_eq!(is_picture(name), own, "{name}");
    }
}

#[test]
fn a_recorded_call_s_screen_is_kept_and_a_used_folder_is_refused() {
    let d = dir("screens-record");
    let folder = d.path().join("screens");
    let mut screens = begin(&folder, "android").expect("new");
    let mut f = Fake::default();
    let said = keep_call(&folder, &mut screens, 2, "tapOn", |m, a| f.call(m, &a)).expect("kept");
    assert_eq!(said, None);
    let kept = load(&folder).expect("reads").expect("there");
    assert_eq!((kept.steps[0].step, kept.steps[0].screenshot.as_deref()), (2, Some("step-002.png")));
    assert!(begin(&folder, "android").unwrap_err().contains("already"));
}

#[test]
fn a_screen_that_never_holds_still_is_kept_and_said() {
    let n = std::cell::Cell::new(0);
    let look = || {
        n.set(n.get() + 1);
        let element = sim_plan::screens::Element { role: "text".into(), text: Some(n.get().to_string()), ..Default::default() };
        Ok::<_, String>(Screen { step: 1, elements: vec![element], ..Screen::default() })
    };
    let (_, still) = steady(look, &Rules::default(), |_| Ok(())).expect("reads");
    assert!(!still);
}
