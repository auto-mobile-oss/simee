#![allow(clippy::unwrap_used)]

use std::path::PathBuf;

use serde_json::json;

use super::*;

fn plan(steps: &str) -> Plan {
    Plan::parse(&format!("name: t\nsteps:\n{steps}")).expect("valid plan")
}

fn err(yaml: &str) -> PlanError {
    Plan::parse(yaml).expect_err("invalid plan")
}

fn mapped(steps: &str) -> Vec<MappedStep> {
    plan(steps).map().expect("maps")
}

#[test]
fn parses_a_plan_with_params_and_top_level_keys() {
    let p = Plan::parse(
        "name: demo\ndescription: d\nplatform: android\nsteps:\n  - tool: launchApp\n    appId: top\n    params:\n      appId: wins\n      coldBoot: true\n    label: Launch\n    optional: true\n",
    )
    .unwrap();
    assert_eq!((p.name.as_str(), p.platform), ("demo", Some(PlanPlatform::Android)));
    let s = &p.steps[0];
    assert_eq!((s.tool.as_str(), s.label.as_deref(), s.optional), ("launchApp", Some("Launch"), true));
    assert_eq!(s.params["appId"], "wins");
    assert_eq!(s.at, Pos { line: 5, column: 5 });
}

#[test]
fn errors_carry_the_line_they_are_about() {
    let e = err("name: t\nsteps:\n  - tool: observe\n  - label: no tool\n");
    assert_eq!((e.line, &e.kind), (4, &ErrorKind::Invalid));
    assert!(e.message.contains("needs a `tool`"), "{e}");

    let e = err("name: t\nsteps:\n  - tool: observe\n    optional: maybe\n");
    assert_eq!(e.line, 3);

    let e = err("name: t\nflavor: x\nsteps:\n  - tool: observe\n");
    assert!(e.line == 2 && e.message.contains("flavor"), "{e}");

    let e = err("name: t\nsteps: []\n");
    assert_eq!(e.line, 2);

    let e = err("name: t\nmcpVersion: 1.2\nsteps:\n  - tool: observe\n");
    assert!(e.line == 2 && e.message.contains("major.minor.patch"), "{e}");

    let e = err("name: ' '\nsteps:\n  - tool: observe\n");
    assert_eq!(e.line, 1);
    assert!(err("name: t\nsteps: [").line > 0);
}

#[test]
fn devices_are_validated() {
    let ok = Plan::parse(
        "name: t\ndevices:\n  - A\n  - label: B\n    platform: ios\n    iosVersion: '18.0'\nsteps:\n  - tool: observe\n    device: B\n",
    )
    .unwrap();
    assert_eq!(ok.devices[1].platform, Some(PlanPlatform::Ios));
    assert_eq!(ok.steps[0].device.as_deref(), Some("B"));

    let e = err("name: t\ndevices:\n  - A\n  - A\nsteps:\n  - tool: observe\n");
    assert!(e.line == 4 && e.message.contains("twice"), "{e}");
    let e = err("name: t\ndevices:\n  - ' '\nsteps:\n  - tool: observe\n");
    assert_eq!(e.line, 3);
    let e = err("name: t\ndevices:\n  - label: B\nsteps:\n  - tool: observe\n");
    assert!(e.line == 3 && e.message.contains("platform"), "{e}");
    let e = err("name: t\ndevices:\n  - A\nsteps:\n  - tool: observe\n    device: C\n");
    assert!(e.line == 5 && e.message.contains("does not declare"), "{e}");
    let e = err("name: t\nsteps:\n  - tool: observe\n    device: A\n");
    assert!(e.message.contains("declares no `devices`"), "{e}");
}

#[test]
fn params_device_overrides_the_inline_one() {
    let p = Plan::parse("name: t\ndevices: [A, B]\nsteps:\n  - tool: observe\n    device: nope\n    params:\n      device: B\n").unwrap();
    assert_eq!(p.steps[0].device.as_deref(), Some("B"));
}

#[test]
fn expect_is_checked() {
    let p = plan("  - tool: getLogs\n    expect:\n      contains: ok\n");
    assert_eq!(p.steps[0].expect, Some(Expect { contains: Some("ok".into()), not_contains: None }));
    assert!(err("name: t\nsteps:\n  - tool: x\n    expect: {}\n").message.contains("`contains` or `notContains`"));
    assert!(err("name: t\nsteps:\n  - tool: x\n    expect:\n      like: a\n").message.contains("`like`"));
}

#[test]
fn launch_maps_to_launch_and_clears_data_first() {
    let m = mapped("  - tool: launchApp\n    appId: com.a\n    coldBoot: true\n    clearAppData: true\n    flavor: x\n");
    let c = &m[0].calls;
    assert_eq!(c.len(), 2);
    assert_eq!(c[0].method, "clear_container");
    assert_eq!(c[0].args, json!({"path": "data/data/com.a", "pm_clear": true}).as_object().unwrap().clone());
    assert_eq!((c[1].method, &c[1].args), ("launch", json!({"bundle_id": "com.a", "restart": true}).as_object().unwrap()));
    assert_eq!(m[0].ignored, vec!["flavor".to_string()]);

    let e = Plan::parse("name: t\nplatform: ios\nsteps:\n  - tool: launchApp\n    appId: com.a\n    clearAppData: true\n")
        .unwrap()
        .map()
        .unwrap_err();
    assert_eq!((e.line, &e.kind), (4, &ErrorKind::Unsupported { tool: "launchApp".into() }));
}

#[test]
fn a_plain_launch_does_not_restart() {
    let m = mapped("  - tool: launchApp\n    appId: com.a\n");
    assert_eq!(m[0].calls[0].args, json!({"bundle_id": "com.a", "restart": false}).as_object().unwrap().clone());
}

#[test]
fn tap_resolves_a_selector_or_takes_coordinates() {
    let m = mapped(
        "  - tool: tapOn\n    text: Save\n  - tool: tapOn\n    x: 10\n    y: 20\n  - tool: tapOn\n    selector:\n      textAny: [A, B]\n    action: longPress\n    duration: 700\n  - tool: tapOn\n    id: a\n    action: doubleTap\n",
    );
    assert!(matches!(&m[0].calls[0].resolve, Some(Resolve::Element { selector }) if selector["text"] == "Save"));
    assert_eq!(m[1].calls[0].args, json!({"x": 10, "y": 20}).as_object().unwrap().clone());
    assert_eq!(m[1].calls[0].resolve, None);
    assert_eq!(m[2].calls[0].args["hold_ms"], 700);
    assert_eq!(m[3].calls.len(), 2);

    assert!(Plan::parse("name: t\nsteps:\n  - tool: tapOn\n").unwrap().map().unwrap_err().message.contains("selector"));
    assert!(Plan::parse("name: t\nsteps:\n  - tool: tapOn\n    x: 1\n    text: a\n").unwrap().map().is_err());
    let e = Plan::parse("name: t\nsteps:\n  - tool: tapOn\n    text: a\n    action: focus\n").unwrap().map().unwrap_err();
    assert!(matches!(e.kind, ErrorKind::Unsupported { .. }) && e.message.contains("focus"), "{e}");
}

#[test]
fn observe_waits_with_a_default_timeout() {
    let m = mapped(
        "  - tool: observe\n  - tool: observe\n    waitFor:\n      text: Hi\n      timeout: 20000\n  - tool: observe\n    waitFor:\n      id: x\n",
    );
    assert_eq!((m[0].calls[0].method, &m[0].calls[0].resolve), ("observe", &None));
    assert!(matches!(&m[1].calls[0].resolve, Some(Resolve::Wait { timeout_ms: 20000, selector }) if selector["text"] == "Hi"));
    assert!(matches!(&m[2].calls[0].resolve, Some(Resolve::Wait { timeout_ms: 5000, .. })));
}

#[test]
fn text_buttons_links_and_gestures() {
    let m = mapped(
        "  - tool: inputText\n    text: hi\n    imeAction: go\n  - tool: pressButton\n    button: volume_up\n  - tool: homeScreen\n  - tool: openLink\n    url: 'a://b'\n  - tool: rotate\n    orientation: landscape\n  - tool: swipeOn\n    direction: up\n    lookFor:\n      text: x\n  - tool: scroll\n    direction: down\n  - tool: pinchOn\n    direction: in\n    scale: 0.3\n    duration: 400\n  - tool: auditAccessibility\n    auditType: contrast\n    wcagLevel: AA\n",
    );
    let methods: Vec<Vec<&str>> = m.iter().map(|s| s.calls.iter().map(|c| c.method).collect()).collect();
    assert_eq!(
        methods,
        [
            vec!["type", "key"],
            vec!["button"],
            vec!["button"],
            vec!["open_url"],
            vec!["rotate"],
            vec!["swipe"],
            vec!["scroll"],
            vec!["pinch"],
            vec!["contrast_check"]
        ]
    );
    assert_eq!(m[0].calls[1].args["usage"], 0x28);
    assert_eq!(m[1].calls[0].args["button"], "volume-up");
    assert!(
        matches!(&m[5].calls[0].resolve, Some(Resolve::Gesture { direction, look_for: Some(_), max_swipes: 10, .. }) if direction == "up")
    );
    assert_eq!(m[7].calls[0].args, json!({"direction": "in", "scale": 0.3, "duration_ms": 400}).as_object().unwrap().clone());
    assert_eq!(m[8].ignored, vec!["wcagLevel".to_string()]);
}

#[test]
fn unsupported_steps_are_named_with_their_line() {
    for (tool, line) in [("criticalSection", 3), ("highlight", 3), ("setDeviceState", 3), ("fooBar", 3)] {
        let e = Plan::parse(&format!("name: t\nsteps:\n  - tool: {tool}\n")).unwrap().map().unwrap_err();
        assert_eq!((e.line, &e.kind), (line, &ErrorKind::Unsupported { tool: tool.into() }), "{e}");
        assert!(e.message.contains(tool), "{e}");
    }
    let e = Plan::parse("name: t\nsteps:\n  - tool: observe\n  - tool: auditAccessibility\n    auditType: tapTargets\n")
        .unwrap()
        .map()
        .unwrap_err();
    assert!(e.line == 4 && e.message.contains("tapTargets"), "{e}");
    let e = Plan::parse("name: t\nsteps:\n  - tool: pressButton\n    button: search\n").unwrap().map().unwrap_err();
    assert!(matches!(e.kind, ErrorKind::Unsupported { .. }), "{e}");
}

#[test]
fn bad_arguments_of_a_known_tool_are_invalid_not_unsupported() {
    for step in [
        "tool: swipeOn\n    direction: sideways",
        "tool: terminateApp",
        "tool: openLink",
        "tool: inputText\n    text: [a]",
        "tool: pinchOn\n    scale: big",
    ] {
        let e = Plan::parse(&format!("name: t\nsteps:\n  - {step}\n")).unwrap().map().unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid, "{step}: {e}");
    }
}

#[test]
fn placeholders_stay_in_the_values() {
    let m = mapped("  - tool: inputText\n    text: ${plain}\n  - tool: tapOn\n    x: '${x}'\n    y: 3\n");
    assert_eq!(m[0].calls[0].args["text"], "${plain}");
    assert_eq!(m[1].calls[0].args["x"], "${x}");
}

fn corpus() -> Vec<(String, String)> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/plan_corpus");
    let mut out: Vec<_> = std::fs::read_dir(&dir)
        .expect("corpus dir")
        .map(|e| e.expect("entry").path())
        .filter(|p| p.extension().is_some_and(|e| e == "yaml"))
        .map(|p| (p.file_name().unwrap().to_string_lossy().into_owned(), std::fs::read_to_string(&p).expect("read fixture")))
        .collect();
    out.sort();
    out
}

/// Every plan in the corpus parses; each maps, or fails naming the unsupported tool the plan
/// really uses. `UNSUPPORTED` pins which, so a mapping that grows shows here.
#[test]
fn every_corpus_plan_parses_and_maps_or_names_its_unsupported_step() {
    let files = corpus();
    assert!(files.len() >= 30, "corpus has {} plans", files.len());
    let mut unsupported = Vec::new();
    let mut calls = 0;
    for (name, text) in &files {
        let p = Plan::parse(text).unwrap_or_else(|e| panic!("{name}: {e}"));
        match p.map() {
            Ok(steps) => calls += steps.iter().map(|s| s.calls.len()).sum::<usize>(),
            Err(e) => {
                let ErrorKind::Unsupported { tool } = &e.kind else { panic!("{name}: {e}") };
                let step = p.steps.iter().find(|s| s.at.line == e.line).unwrap_or_else(|| panic!("{name}: no step at line {}", e.line));
                assert_eq!(&step.tool, tool, "{name}: {e}");
                unsupported.push(format!("{name}: {tool}"));
            }
        }
    }
    assert!(calls > 100, "{calls} calls mapped");
    let expected = unsupported_in_corpus();
    assert_eq!(unsupported, expected, "unsupported plans changed:\n{}", unsupported.join("\n"));
}

fn unsupported_in_corpus() -> Vec<String> {
    [
        "automotive-garage-flow.yaml: setDeviceState",
        "ios-corpus-accessibility-combined-a11y-audit.yaml: auditAccessibility",
        "ios-corpus-accessibility-tap-targets-audit.yaml: auditAccessibility",
        "ios-corpus-dual-device-critical-section.yaml: criticalSection",
        "res-yaml-anchors-test.yaml: criticalSection",
        "slides-bug-repro.yaml: highlight",
    ]
    .map(String::from)
    .to_vec()
}
