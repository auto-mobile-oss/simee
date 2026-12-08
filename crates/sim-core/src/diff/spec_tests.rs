#![allow(clippy::unwrap_used)]

use super::spec::*;

const GOOD: &str = r#"
plan = "checkout.yaml"
baseline = "api36-phone"
repeat = 2
engines = ["tree", "pixels", "traffic"]
max_flaky_cells = 1

[app]
android = "app-debug.apk"
ios = "App.app"

[hold]
locale = "en-US"
appearance = "light"
animations = "off"
network_mock = "mocks.json"

[[cells]]
id = "api36-phone"
platform = "android"
image = "android-36/google_apis"

[[cells]]
id = "api37-target"
platform = "android"
image = "android-37/google_apis"
compat_enable = "target_sdk:37"

[[cells]]
id = "ios27"
platform = "ios"
runtime = "iOS-27-0"

[[cells]]
id = "ios26"
platform = "ios"
runtime = "iOS-26-0"
baseline = true

[[masks]]
text = '\d{1,2}:\d{2}'

[[masks]]
region = [0, 0, 100, 40]
cell = "ios27"
"#;

fn err(text: &str) -> SpecError {
    parse(text).expect_err("should be refused")
}

/// GOOD with one line replaced, so the error's line is known.
fn with(from: &str, to: &str) -> String {
    assert!(GOOD.contains(from), "{from}");
    GOOD.replacen(from, to, 1)
}

fn line_of(text: &str, needle: &str) -> usize {
    text.lines().position(|l| l.contains(needle)).unwrap() + 1
}

#[test]
fn parses_a_full_spec() {
    let s = parse(GOOD).unwrap();
    assert_eq!(s.cells.len(), 4);
    assert_eq!(s.repeat, 2);
    assert!(s.measures_noise());
    assert_eq!(s.engines, [Engine::Tree, Engine::Pixels, Engine::Traffic]);
    assert_eq!(s.plan, PlanSource::Plan("checkout.yaml".into()));
    assert_eq!(s.hold.appearance.as_deref(), Some("light"));
    assert_eq!(s.max_flaky_cells, Some(1));
    assert_eq!(s.cells[1].compat_enable.as_deref(), Some("target_sdk:37"));
    assert_eq!(s.masks.len(), 2);
    assert_eq!(s.masks_for("api36-phone").count(), 1);
    assert_eq!(s.masks_for("ios27").count(), 2);
}

#[test]
fn defaults() {
    let s =
        parse("recording = \"r1\"\n[app]\nandroid = \"a.apk\"\n[[cells]]\nid = \"a\"\nplatform = \"android\"\nimage = \"i\"\n").unwrap();
    assert_eq!(s.baseline, "a");
    assert_eq!(s.repeat, 1);
    assert!(!s.measures_noise());
    assert_eq!(s.engines, [Engine::Tree, Engine::Pixels]);
    assert_eq!(s.plan, PlanSource::Recording("r1".into()));
    assert_eq!(s.cells[0].requirement.form_factor, crate::form_factor::FormFactor::Phone);
    assert!(s.baseline_for("a").is_none());
}

#[test]
fn baselines_stay_on_the_cells_platform() {
    let s = parse(GOOD).unwrap();
    assert!(s.baseline_for("api36-phone").is_none());
    assert_eq!(s.baseline_for("api37-target").unwrap().id, "api36-phone");
    // The top-level baseline is Android: iOS cells use the marked iOS cell.
    assert_eq!(s.baseline_for("ios27").unwrap().id, "ios26");
    assert!(s.baseline_for("ios26").is_none());
    assert!(s.baseline_for("nope").is_none());
}

#[test]
fn unmarked_platform_uses_its_first_cell() {
    let s = parse(&GOOD.replace("baseline = true\n", "")).unwrap();
    assert_eq!(s.baseline_for("ios26").unwrap().id, "ios27");
    assert!(s.baseline_for("ios27").is_none());
}

#[test]
fn toml_syntax_errors_have_a_position() {
    let e = err("plan = \n");
    assert_eq!(e.line, 1);
    assert!(e.to_string().starts_with("line 1, column"), "{e}");
}

#[test]
fn unknown_keys_name_their_line_and_the_known_ones() {
    let t = with("repeat = 2", "repeat = 2\nrepeats = 3");
    let e = err(&t);
    assert_eq!(e.line, line_of(&t, "repeats"));
    assert!(e.message.contains("unknown spec key `repeats`") && e.message.contains("max_flaky_cells"), "{e}");

    let t = with("locale = \"en-US\"", "locale = \"en-US\"\nzone = \"x\"");
    assert_eq!(err(&t).line, line_of(&t, "zone"));
}

#[test]
fn cell_errors_point_at_the_cell() {
    let t = with("id = \"api37-target\"", "id = \"api36-phone\"");
    let e = err(&t);
    assert!(e.message.contains("used twice"), "{e}");
    assert_eq!(e.line, t.lines().enumerate().filter(|(_, l)| l.contains("id = \"api36-phone\"")).nth(1).unwrap().0 + 1);

    let t = with("id = \"api37-target\"", "id = \"API 37\"");
    assert!(err(&t).message.contains("lowercase"));

    let t = with("platform = \"ios\"\nruntime = \"iOS-27-0\"", "platform = \"ios\"\nimage = \"x\"");
    assert!(err(&t).message.contains("names a `runtime`"));

    let t = with("image = \"android-36/google_apis\"", "runtime = \"iOS-27-0\"");
    assert!(err(&t).message.contains("names an `image`"));

    let t = with("platform = \"ios\"\nruntime = \"iOS-27-0\"", "platform = \"ios\"");
    assert!(err(&t).message.contains("needs `runtime`"));

    let t = with("platform = \"android\"\nimage = \"android-37/google_apis\"", "platform = \"windows\"");
    let e = err(&t);
    assert_eq!(e.line, line_of(&t, "windows"));
}

#[test]
fn unknown_form_factors_are_listed() {
    // Every pair `Kind::new` knows today is supported; a name it doesn't know is listed.
    let t = with("platform = \"ios\"\nruntime = \"iOS-27-0\"", "platform = \"ios\"\nform_factor = \"toaster\"\nruntime = \"iOS-27-0\"");
    assert!(err(&t).message.contains("one of phone"));
}

#[test]
fn compat_is_android_only() {
    let t = with("runtime = \"iOS-27-0\"", "runtime = \"iOS-27-0\"\ncompat_enable = \"target_sdk:37\"");
    assert!(err(&t).message.contains("Android's"));
}

#[test]
fn a_cell_needs_its_apps_entry() {
    let t = with("android = \"app-debug.apk\"\n", "");
    assert!(err(&t).message.contains("no `android`"));
    assert!(
        err("plan = \"p\"\n[app]\n[[cells]]\nid=\"a\"\nplatform=\"android\"\nimage=\"i\"\n").message.contains("needs `android` or `ios`")
    );
}

#[test]
fn plan_or_recording_exactly_one() {
    assert!(err(&with("plan = \"checkout.yaml\"", "")).message.contains("`plan` or `recording`"));
    let e = err(&with("plan = \"checkout.yaml\"", "plan = \"a\"\nrecording = \"b\""));
    assert!(e.message.contains("not both"), "{e}");
}

#[test]
fn baseline_must_name_a_cell() {
    let t = with("baseline = \"api36-phone\"", "baseline = \"api99\"");
    let e = err(&t);
    assert_eq!(e.line, line_of(&t, "api99"));
    assert!(e.message.contains("api36-phone, api37-target"), "{e}");
}

#[test]
fn two_marked_baselines_on_one_platform() {
    let t = with("runtime = \"iOS-27-0\"", "runtime = \"iOS-27-0\"\nbaseline = true");
    assert!(err(&t).message.contains("2 cells are marked"));
}

#[test]
fn numbers_are_bounded() {
    for bad in ["repeat = 0", "repeat = 21", "repeat = \"2\"", "repeat = 1.5"] {
        let t = with("repeat = 2", bad);
        let e = err(&t);
        assert_eq!(e.line, line_of(&t, bad), "{bad}");
        assert!(e.message.contains("`repeat`"), "{e}");
    }
    assert!(err(&with("max_flaky_cells = 1", "max_flaky_cells = -1")).message.contains("max_flaky_cells"));
}

#[test]
fn hold_values_are_checked() {
    assert!(err(&with("appearance = \"light\"", "appearance = \"sepia\"")).message.contains("light, dark"));
    assert!(err(&with("animations = \"off\"", "animations = 0")).message.contains("string"));
    assert!(err(&with("locale = \"en-US\"", "locale = \"\"")).message.contains("empty"));
}

#[test]
fn engines_are_checked() {
    assert!(err(&with("\"traffic\"", "\"traffik\"")).message.contains("unknown engine `traffik`"));
    assert!(err(&with("\"traffic\"", "\"tree\"")).message.contains("twice"));
    assert!(err(&with("engines = [\"tree\", \"pixels\", \"traffic\"]", "engines = []")).message.contains("empty"));
}

#[test]
fn masks_are_checked() {
    let t = with("text = '\\d{1,2}:\\d{2}'", "text = '('");
    let e = err(&t);
    assert_eq!(e.line, line_of(&t, "text = '('"));
    assert!(e.message.contains("not a valid pattern"), "{e}");

    assert!(err(&with("region = [0, 0, 100, 40]", "region = [0, 0, 0, 40]")).message.contains("[x, y, width, height]"));
    assert!(err(&with("region = [0, 0, 100, 40]", "region = [0, 0, 100]")).message.contains("[x, y, width, height]"));
    assert!(err(&with("region = [0, 0, 100, 40]", "region = [0, 0, -1, 40]")).message.contains("[x, y, width, height]"));
    assert!(err(&with("cell = \"ios27\"", "cell = \"ghost\"")).message.contains("names no cell"));
    assert!(err(&with("region = [0, 0, 100, 40]", "")).message.contains("needs `text`, `node` or `region`"));
}

#[test]
fn a_mask_is_one_kind() {
    let t = with("region = [0, 0, 100, 40]", "region = [0, 0, 1, 1]\nnode = \"x\"");
    assert!(err(&t).message.contains("not node and region"), "{}", err(&t));
}

#[test]
fn spec_needs_cells_and_app() {
    assert!(err("plan = \"p\"\n[app]\nandroid = \"a\"\n").message.contains("at least one"));
    assert!(err("plan = \"p\"\n[[cells]]\nid=\"a\"\n").message.contains("[app]"));
}
