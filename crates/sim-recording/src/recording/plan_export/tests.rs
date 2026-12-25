#![allow(clippy::unwrap_used)]

use serde_json::{Value, json};

use super::*;
use sim_core::platform::Platform;

const MS: i64 = 1_000_000;

fn ev(t_ms: i64, d_ms: Option<i64>, kind: &str, args: Value) -> Event {
    Event { t: t_ms * MS, d_ns: d_ms.map(|d| d * MS), track: "input".into(), kind: kind.into(), src: "api".into(), args, ok: None }
}

fn opts(redacted: bool) -> Options {
    Options { name: "rec-1".into(), platform: Some(Platform::Android), form_factor: None, scale: 1.0, redacted }
}

#[test]
fn a_demo_maps_to_the_golden_plan() {
    let events = vec![
        ev(100, None, "tap", json!({"device": "d", "x": 540, "y": 1200})),
        ev(1000, Some(250), "swipe", json!({"x1": 100, "y1": 1500, "x2": 100, "y2": 500, "duration_ms": 250})),
        ev(1300, None, "type", json!({"text": "hello \"world\""})),
        ev(1400, None, "key", json!({"usage": 0x28})),
        ev(1500, None, "tap", json!({"x": 1, "y": 2, "hold_ms": 800})),
        ev(1600, None, "button", json!({"button": "back"})),
    ];
    let plan = build(&events, &opts(false)).unwrap();
    assert_eq!(
        plan.yaml,
        r##"# An AutoMobile test plan from a simee recording (auto-mobile 0.0.96 plan schema).
name: "rec-1"
description: "6 input steps of recording rec-1"
platform: android
steps:
  - tool: tapAt
    x: 540
    y: 1200
    label: "Tap at 540, 1200"
  # wait 900 ms
  - tool: swipeAt
    from: {x: 100, y: 1500}
    to: {x: 100, y: 500}
    durationMs: 250
    label: "Swipe from 100, 1500 to 100, 500"
  - tool: sendKeys
    commands: [{action: type, text: "hello \"world\"", operation: insert}]
    label: "Type text"
  - tool: sendKeys
    commands: [{action: key, key: "enter"}]
    label: "Press key enter"
  - tool: tapAt
    x: 1
    y: 2
    action: longPress
    durationMs: 800
    label: "Long press at 1, 2"
  - tool: pressButton
    button: back
    label: "Press back"
"##
    );
    assert_eq!((plan.steps, plan.withheld), (6, 0));
}

#[test]
fn a_swipe_without_a_duration_takes_its_span_clamped() {
    let swipe = |d| ev(0, Some(d), "swipe", json!({"x1": 0, "y1": 0, "x2": 1, "y2": 1}));
    assert!(build(&[swipe(420)], &opts(false)).unwrap().yaml.contains("durationMs: 420"));
    assert!(build(&[swipe(9000)], &opts(false)).unwrap().yaml.contains("durationMs: 3000"));
    assert!(build(&[swipe(0)], &opts(false)).unwrap().yaml.contains("durationMs: 1\n"));
}

#[test]
fn overlapping_events_keep_their_order_and_ties_stay_as_recorded() {
    let events = vec![
        ev(500, Some(300), "swipe", json!({"x1": 0, "y1": 0, "x2": 5, "y2": 5})),
        ev(200, None, "tap", json!({"x": 1, "y": 1})),
        ev(500, None, "tap", json!({"x": 2, "y": 2})),
        ev(600, None, "tap", json!({"x": 3, "y": 3})),
    ];
    let yaml = build(&events, &opts(false)).unwrap().yaml;
    let at = |s: &str| yaml.find(s).unwrap();
    assert!(at("Tap at 1, 1") < at("Swipe from") && at("Swipe from") < at("Tap at 2, 2") && at("Tap at 2, 2") < at("Tap at 3, 3"));
    // The swipe runs to 800 ms: the tap at 600 starts inside it, so no wait is written.
    assert!(!yaml.contains("# wait"), "{yaml}");
}

#[test]
fn ios_pixels_become_points() {
    let o = Options { platform: Some(Platform::Ios), scale: 3.0, ..opts(false) };
    let yaml = build(&[ev(0, None, "tap", json!({"x": 1170, "y": 100}))], &o).unwrap().yaml;
    assert!(yaml.contains("platform: ios") && yaml.contains("x: 390\n") && yaml.contains("y: 33.33\n"), "{yaml}");
}

#[test]
fn redacted_content_is_a_placeholder_and_a_comment() {
    let events = vec![ev(0, None, "type", json!({"text": "[redacted (8 bytes)]"})), ev(10, None, "key", json!({"usage": "[redacted]"}))];
    let plan = build(&events, &opts(true)).unwrap();
    assert!(plan.yaml.contains(r#"text: "${TYPED_TEXT_1}""#) && plan.yaml.contains(r#"key: "${KEY_2}""#), "{}", plan.yaml);
    assert!(plan.yaml.contains("secretParameters:\n  - TYPED_TEXT_1\n  - KEY_2\nsteps:"), "{}", plan.yaml);
    assert!(plan.yaml.contains("# text withheld") && plan.yaml.contains("# key withheld"));
    assert!(!plan.yaml.contains("8 bytes") && plan.withheld == 2);
}

#[test]
fn what_has_no_step_is_counted_not_written() {
    let mut failed = ev(0, None, "tap", json!({"x": 1, "y": 1}));
    failed.ok = Some(false);
    let mut device = ev(1, None, "tap", json!({"x": 1, "y": 1}));
    device.track = "device".into();
    let events = vec![
        failed,
        device,
        ev(2, None, "touch", json!({"x": 1, "y": 1, "phase": "down"})),
        ev(3, None, "tap", json!({"x": 1, "y": 1, "display": "outer"})),
        ev(4, None, "key", json!({"usage": 0x3a})),
        ev(5, None, "swipe", json!({"x1": 0, "y1": 0, "x2": 1, "y2": 1, "edge": "top"})),
        ev(6, None, "tap", json!({"x": 9, "y": 9})),
    ];
    let plan = build(&events, &opts(false)).unwrap();
    assert_eq!(plan.steps, 1);
    assert_eq!(plan.skipped["tap:failed"], 1);
    assert_eq!(plan.skipped["touch"], 1);
    assert_eq!(plan.skipped["tap:display outer"], 1);
    assert_eq!(plan.skipped["key:no sendKeys name"], 1);
    assert_eq!(plan.skipped["swipe:edge"], 1);
    assert!(!plan.skipped.contains_key("tap"), "the device-track event isn't an input");
}

#[test]
fn an_empty_input_track_is_an_error_not_an_empty_plan() {
    let err = build(&[], &opts(false)).unwrap_err();
    assert!(err.contains("no taps, swipes"), "{err}");
    let only_touch = [ev(0, None, "touch", json!({}))];
    assert!(build(&only_touch, &opts(false)).unwrap_err().contains("left out: touch x1"));
}

#[test]
fn letters_and_named_keys_have_sendkeys_names() {
    assert_eq!(sim_core::keys::plan_key(0x04).as_deref(), Some("a"));
    assert_eq!(sim_core::keys::plan_key(0x1d).as_deref(), Some("z"));
    assert_eq!(sim_core::keys::plan_key(0x52).as_deref(), Some("arrow_up"));
    assert_eq!(sim_core::keys::plan_key(0x1e).as_deref(), Some("1"));
    assert_eq!(sim_core::keys::plan_key(0x65), None);
}

#[test]
fn apple_tv_watch_and_vision_recordings_name_their_own_platform() {
    use sim_core::form_factor::FormFactor;
    let tap = [ev(0, None, "tap", json!({"x": 1, "y": 1}))];
    let platform = |ff| {
        let o = Options { platform: Some(Platform::Ios), form_factor: Some(ff), scale: 1.0, ..opts(false) };
        build(&tap, &o).unwrap().yaml.lines().find(|l| l.starts_with("platform:")).unwrap().to_owned()
    };
    assert_eq!(platform(FormFactor::Tv), "platform: tvos");
    assert_eq!(platform(FormFactor::Watch), "platform: watchos");
    assert_eq!(platform(FormFactor::Vision), "platform: visionos");
    assert_eq!(platform(FormFactor::Phone), "platform: ios");
}

/// An app's launch and termination are steps (#4189): a replay without the launch starts wherever the device was.
#[test]
fn launches_and_terminations_on_the_app_track_are_steps() {
    let app = |t, kind: &str, args: Value| Event { track: "app".into(), ..ev(t, None, kind, args) };
    let events = vec![
        app(0, "launch", json!({"device": "d", "bundle_id": "com.example"})),
        ev(10, None, "tap", json!({"x": 5, "y": 6})),
        app(20, "launch", json!({"bundle_id": "com.example", "restart": true})),
        app(30, "terminate", json!({"bundle_id": "com.example"})),
        app(40, "install", json!({"path": "/x.apk"})),
        app(50, "launch", json!({})),
        ev(60, None, "scroll", json!({"direction": "down"})),
    ];
    let plan = build(&events, &opts(false)).unwrap();
    assert_eq!(plan.steps, 4);
    assert!(
        plan.yaml.contains(
            "  - tool: launchApp\n    appId: \"com.example\"\n    coldBoot: true\n    label: \"Launch com.example\"\n  - tool: tapAt"
        ),
        "{}",
        plan.yaml
    );
    assert!(plan.yaml.contains("appId: \"com.example\"\n    coldBoot: true"), "{}", plan.yaml);
    assert!(plan.yaml.contains("  - tool: terminateApp\n    appId: \"com.example\""), "{}", plan.yaml);
    assert_eq!(plan.skipped.get("launch:no bundle_id"), Some(&1));
    assert_eq!(plan.skipped.get("scroll"), Some(&1), "a scroll has no point-based step: counted");
    assert!(!plan.skipped.contains_key("install"), "other app events aren't the plan's");
    // A launch alone is a plan.
    assert_eq!(build(&events[..1], &opts(false)).unwrap().steps, 1);
}

#[test]
fn launch_restarts_by_default_so_the_step_cold_boots_unless_restart_is_false() {
    let app = |t, kind: &str, args: Value| Event { track: "app".into(), ..ev(t, None, kind, args) };
    let yaml = |args: Value| build(&[app(0, "launch", args)], &opts(false)).unwrap().yaml;
    assert!(yaml(json!({"bundle_id": "a"})).contains("coldBoot: true"), "absent restart restarts");
    assert!(yaml(json!({"bundle_id": "a", "restart": true})).contains("coldBoot: true"));
    assert!(!yaml(json!({"bundle_id": "a", "restart": false})).contains("coldBoot"), "restart:false only fronts");
}
