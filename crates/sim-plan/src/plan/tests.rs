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
    plan(steps).map(None).expect("maps")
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
        .map(None)
        .unwrap();
    assert_eq!((e[0].calls[0].method, &e[0].calls[0].args), ("clear_container", &args(json!({"bundle_id": "com.a"}))));
}

#[test]
fn a_plain_launch_does_not_restart() {
    let m = mapped("  - tool: launchApp\n    appId: com.a\n");
    assert_eq!(m[0].calls[0].args, json!({"bundle_id": "com.a", "restart": false}).as_object().unwrap().clone());
}

#[test]
fn a_selectors_matching_keys_go_with_it_beside_the_tool_or_beside_its_mapping() {
    let m = mapped(
        "  - tool: tapOn\n    text: Save\n    exactText: true\n    caseSensitive: true\n    index: 1\n  - tool: tapOn\n    selector:\n      text: Save\n    exactText: true\n  - tool: tapOn\n    className: android.widget.Button\n    match: exact\n  - tool: tapOn\n    selector:\n      text: Email\n    sibling: true\n    container:\n      elementId: list\n  - tool: tapOn\n    sibling:\n      text: Email\n    index: 1\n",
    );
    let sel = |i: usize| match &m[i].calls[0].resolve {
        Some(Resolve::Element { selector, .. }) => selector.clone(),
        other => panic!("not an element: {other:?}"),
    };
    assert_eq!(sel(0), json!({"text": "Save", "exactText": true, "caseSensitive": true, "index": 1}).as_object().unwrap().clone());
    assert_eq!(sel(1), json!({"text": "Save", "exactText": true}).as_object().unwrap().clone());
    assert_eq!(sel(2), json!({"className": "android.widget.Button", "match": "exact"}).as_object().unwrap().clone());
    assert_eq!(sel(3), json!({"text": "Email", "sibling": true, "container": {"elementId": "list"}}).as_object().unwrap().clone());
    assert_eq!(sel(4), json!({"sibling": {"text": "Email"}, "index": 1}).as_object().unwrap().clone());
    assert!(m.iter().all(|s| s.ignored.is_empty()), "nothing is dropped");
    // With no selector the keys are not a selector's: coordinates take no `index`.
    let m = mapped("  - tool: tapOn\n    x: 1\n    y: 2\n    index: 3\n");
    assert_eq!(m[0].ignored, ["index"]);
}

/// #4855: a misspelled selector key beside a good one used to be dropped, and the tap went elsewhere.
#[test]
fn a_tap_with_a_key_it_doesnt_know_is_refused_naming_it() {
    let plan = Plan::parse("name: t\nsteps:\n  - tool: tapOn\n    text: Save\n    indx: 2\n").expect("parses");
    let e = plan.map(None).expect_err("refused");
    assert!(e.line == 3 && e.to_string().contains("`indx`"), "{e}");
}

#[test]
fn tap_resolves_a_selector_or_takes_coordinates() {
    let m = mapped(
        "  - tool: tapOn\n    text: Save\n  - tool: tapOn\n    x: 10\n    y: 20\n  - tool: tapOn\n    selector:\n      textAny: [A, B]\n    action: longPress\n    duration: 700\n  - tool: tapOn\n    id: a\n    action: doubleTap\n",
    );
    assert!(matches!(&m[0].calls[0].resolve, Some(Resolve::Element { selector, .. }) if selector["text"] == "Save"));
    assert_eq!(m[1].calls[0].args, json!({"x": 10, "y": 20}).as_object().unwrap().clone());
    assert_eq!(m[1].calls[0].resolve, None);
    assert_eq!(m[2].calls[0].args["hold_ms"], 700);
    assert_eq!(m[3].calls.len(), 2);

    assert!(Plan::parse("name: t\nsteps:\n  - tool: tapOn\n").unwrap().map(None).unwrap_err().message.contains("selector"));
    assert!(Plan::parse("name: t\nsteps:\n  - tool: tapOn\n    x: 1\n    text: a\n").unwrap().map(None).is_err());
    let e = Plan::parse("name: t\nsteps:\n  - tool: tapOn\n    text: a\n    action: focus\n").unwrap().map(None).unwrap_err();
    assert!(matches!(e.kind, ErrorKind::Unsupported { .. }) && e.message.contains("focus"), "{e}");
}

#[test]
fn observe_waits_with_a_default_timeout() {
    let m = mapped(
        "  - tool: observe\n  - tool: observe\n    waitFor:\n      text: Hi\n      timeout: 20000\n  - tool: observe\n    waitFor:\n      id: x\n",
    );
    assert_eq!((m[0].calls[0].method, &m[0].calls[0].resolve), ("observe", &None));
    assert!(
        matches!(&m[1].calls[0].resolve, Some(Resolve::Wait { timeout_ms: 20000, selector, gone: false, shown: None }) if selector["text"] == "Hi")
    );
    assert!(matches!(&m[2].calls[0].resolve, Some(Resolve::Wait { timeout_ms: 5000, .. })));
}

#[test]
fn text_buttons_links_and_gestures() {
    let m = mapped(
        "  - tool: inputText\n    text: hi\n    imeAction: go\n  - tool: pressButton\n    button: volume_up\n  - tool: homeScreen\n  - tool: openLink\n    url: 'a://b'\n  - tool: rotate\n    platform: ios\n    orientation: landscape\n  - tool: swipeOn\n    direction: up\n    lookFor:\n      text: x\n  - tool: scroll\n    direction: down\n  - tool: pinchOn\n    direction: in\n    scale: 0.3\n    duration: 400\n  - tool: auditAccessibility\n    auditType: contrast\n    wcagLevel: AA\n",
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
        matches!(&m[5].calls[0].resolve, Some(Resolve::Gesture { direction, look_for: Some(_), max_swipes: None, .. }) if direction == "up")
    );
    assert_eq!(m[7].calls[0].args, json!({"direction": "in", "scale": 0.3, "duration_ms": 400}).as_object().unwrap().clone());
    assert_eq!(m[8].ignored, vec!["wcagLevel".to_string()]);
}

fn gesture_of(step: &MappedStep) -> &Resolve {
    step.calls[0].resolve.as_ref().expect("a gesture resolves")
}

#[test]
fn look_for_limits_are_read_out_of_the_selector() {
    let m = mapped(
        "  - tool: swipeOn\n    direction: up\n    maxSwipes: 4\n    lookFor:\n      text: Privacy\n      maxTime: 9000\n      maxUnchangedSwipes: 3\n  - tool: scroll\n    direction: down\n    maxSwipes: 4\n    lookFor:\n      text: x\n      maxSwipes: 7\n  - tool: swipeOn\n    direction: up\n    lookFor:\n      elementId: a\n",
    );
    let Resolve::Gesture { look_for, max_swipes, max_time_ms, max_unchanged, .. } = gesture_of(&m[0]) else { panic!("a gesture") };
    assert_eq!(look_for.as_ref().expect("lookFor"), json!({"text": "Privacy"}).as_object().unwrap());
    assert_eq!((*max_swipes, *max_time_ms, *max_unchanged), (Some(4), Some(9000), Some(3)));
    // The limit written inside `lookFor` wins over the step's own.
    let Resolve::Gesture { max_swipes, .. } = gesture_of(&m[1]) else { panic!("a gesture") };
    assert_eq!(*max_swipes, Some(7));
    // AutoMobile's defaults are the runner's: no cap on swipes, 15 s, 2 unchanged.
    let Resolve::Gesture { max_swipes, max_time_ms, max_unchanged, .. } = gesture_of(&m[2]) else { panic!("a gesture") };
    assert_eq!((*max_swipes, *max_time_ms, *max_unchanged), (None, None, None));
}

#[test]
fn a_look_for_limit_that_is_not_a_count_names_the_key() {
    for bad in ["maxTime: 0", "maxTime: soon", "maxUnchangedSwipes: 0", "maxSwipes: -1"] {
        let p = plan(&format!("  - tool: swipeOn\n    direction: up\n    lookFor:\n      text: x\n      {bad}\n"));
        let e = p.map(None).expect_err(bad);
        assert!(e.message.contains(&format!("lookFor.{}", bad.split(':').next().unwrap())), "{bad}: {e}");
    }
}

#[test]
fn unsupported_steps_are_named_with_their_line() {
    for (tool, line) in [("barrier", 3), ("fooBar", 3)] {
        let e = Plan::parse(&format!("name: t\nsteps:\n  - tool: {tool}\n")).unwrap().map(None).unwrap_err();
        assert_eq!((e.line, &e.kind), (line, &ErrorKind::Unsupported { tool: tool.into() }), "{e}");
        assert!(e.message.contains(tool), "{e}");
    }
    let e = Plan::parse("name: t\nsteps:\n  - tool: observe\n  - tool: auditAccessibility\n    auditType: tapTargets\n")
        .unwrap()
        .map(None)
        .unwrap_err();
    assert!(e.line == 4 && e.message.contains("tapTargets"), "{e}");
    let e = Plan::parse("name: t\nsteps:\n  - tool: pressButton\n    button: search\n").unwrap().map(None).unwrap_err();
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
        let e = Plan::parse(&format!("name: t\nsteps:\n  - {step}\n")).unwrap().map(None).unwrap_err();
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
        match p.map(Some(PlanPlatform::Android)) {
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
        "ios-corpus-accessibility-combined-a11y-audit.yaml: auditAccessibility",
        "ios-corpus-accessibility-tap-targets-audit.yaml: auditAccessibility",
    ]
    .map(String::from)
    .to_vec()
}

fn map_err(yaml: &str) -> PlanError {
    Plan::parse(yaml).unwrap().map(None).unwrap_err()
}

fn args(v: serde_json::Value) -> serde_json::Map<String, serde_json::Value> {
    v.as_object().unwrap().clone()
}

#[test]
fn rotate_on_android_sets_user_rotation_and_locks_it() {
    let p = |platform: &str, step: &str| Plan::parse(&format!("name: t\nplatform: {platform}\nsteps:\n  - tool: rotate\n{step}")).unwrap();
    let m = p("android", "    orientation: landscape\n").map(None).unwrap();
    assert_eq!((m[0].calls[0].method, &m[0].calls[0].args), ("rotate", &args(json!({"user_rotation": 1, "lock": true}))));
    let m = p("android", "    orientation: portrait\n    lockOrientation: false\n").map(None).unwrap();
    assert_eq!(m[0].calls[0].args, args(json!({"user_rotation": 0, "lock": false})));
    // A device's platform wins over the plan's.
    let m = Plan::parse(
        "name: t\nplatform: ios\ndevices:\n  - label: A\n    platform: android\nsteps:\n  - tool: rotate\n    device: A\n    orientation: portrait\n",
    )
    .unwrap()
    .map(None)
    .unwrap();
    assert_eq!(m[0].calls[0].args, args(json!({"user_rotation": 0, "lock": true})));
    // iOS keeps `orientation`.
    let m = p("ios", "    orientation: landscape\n").map(None).unwrap();
    assert_eq!(m[0].calls[0].args, args(json!({"orientation": "landscape"})));
    // With no platform the call shape can't be chosen.
    let e = map_err("name: t\nsteps:\n  - tool: rotate\n    orientation: landscape\n");
    assert_eq!(e.kind, ErrorKind::Unsupported { tool: "rotate".into() }, "{e}");
    assert!(e.message.contains("platform"), "{e}");
}

#[test]
fn tap_with_a_duration_and_no_action_is_a_long_press() {
    let m = mapped("  - tool: tapOn\n    text: X\n    duration: 1500\n  - tool: tapOn\n    text: X\n    duration: 0\n");
    assert_eq!(m[0].calls.len(), 1);
    assert_eq!(m[0].calls[0].args["hold_ms"], 1500);
    assert!(!m[1].calls[0].args.contains_key("hold_ms"));
    let e = map_err("name: t\nsteps:\n  - tool: tapOn\n    text: X\n    action: tap\n    duration: 1500\n");
    assert!(e.kind == ErrorKind::Invalid && e.message.contains("duration"), "{e}");
}

#[test]
fn swipe_gesture_type_decides_the_direction() {
    let m = mapped(
        "  - tool: swipeOn\n    direction: up\n    gestureType: scrollTowardsDirection\n  - tool: swipeOn\n    direction: up\n    gestureType: swipeFingerTowardsDirection\n  - tool: swipeOn\n    direction: up\n",
    );
    // Content scrolls up: the `scroll` method, whose direction is the content's.
    assert_eq!(m[0].calls[0].method, "scroll");
    assert!(matches!(&m[0].calls[0].resolve, Some(Resolve::Gesture { direction, .. }) if direction == "up"));
    assert!(m[0].ignored.is_empty(), "{:?}", m[0].ignored);
    assert_eq!((m[1].calls[0].method, m[2].calls[0].method), ("swipe", "swipe"));
    let e = map_err("name: t\nsteps:\n  - tool: swipeOn\n    direction: up\n    gestureType: fling\n");
    assert!(e.kind == ErrorKind::Invalid && e.message.contains("gestureType"), "{e}");
}

#[test]
fn input_text_replaces_except_on_ios() {
    let typed = |platform: &str| {
        let m = Plan::parse(&format!("name: t\n{platform}steps:\n  - tool: inputText\n    text: hi\n")).unwrap().map(None).unwrap();
        m[0].calls[0].args.clone()
    };
    assert_eq!(typed("platform: android\n"), args(json!({"text": "hi", "clear": true})));
    assert_eq!(typed(""), args(json!({"text": "hi", "clear": true})));
    assert_eq!(typed("platform: ios\n"), args(json!({"text": "hi"})));
    // The plan's own `clearText` wins.
    let m = mapped("  - tool: inputText\n    text: hi\n    clearText: false\n");
    assert_eq!(m[0].calls[0].args, args(json!({"text": "hi", "clear": false})));
}

#[test]
fn send_keys_and_legacy_aliases_map() {
    let m = Plan::parse(
        "name: t\nplatform: android\nsteps:\n  - tool: sendKeys\n    selector:\n      text: Search\n    commands:\n      - action: clear\n      - action: type\n        text: cats\n      - action: key\n        key: search\n  - tool: sendKeys\n    commands:\n      - action: type\n        text: a\n        operation: replace\n      - action: type\n        text: b\n  - tool: tapOnText\n    text: Go\n  - tool: openLink\n    link: 'a://b'\n  - tool: pressButton\n    button: recent\n  - command: observe\n",
    )
    .unwrap()
    .map(None)
    .unwrap();
    let methods: Vec<Vec<&str>> = m.iter().map(|s| s.calls.iter().map(|c| c.method).collect()).collect();
    assert_eq!(methods, [vec!["tap", "type", "key"], vec!["type", "type"], vec!["tap"], vec!["open_url"], vec!["button"], vec!["observe"]]);
    assert!(matches!(&m[0].calls[0].resolve, Some(Resolve::Element { selector, field: true, .. }) if selector["text"] == "Search"));
    assert_eq!(m[0].calls[1].args, args(json!({"text": "cats", "clear": true})));
    assert_eq!(m[0].calls[2].args["usage"], 0x28);
    assert_eq!(m[1].calls[0].args, args(json!({"text": "a", "clear": true})));
    assert_eq!(m[1].calls[1].args, args(json!({"text": "b"})));
    assert_eq!(m[3].calls[0].args["url"], "a://b");
    assert_eq!(m[4].calls[0].args["button"], "recents");
    let e = map_err("name: t\nsteps:\n  - tool: sendKeys\n    commands:\n      - action: clear\n");
    assert!(matches!(e.kind, ErrorKind::Unsupported { .. }) && e.message.contains("clear"), "{e}");
}

#[test]
fn a_placeholder_max_swipes_is_refused_not_defaulted() {
    let e = map_err("name: t\nsteps:\n  - tool: swipeOn\n    direction: up\n    maxSwipes: ${n}\n");
    assert!(e.kind == ErrorKind::Invalid && e.message.contains("maxSwipes"), "{e}");
}

#[test]
fn container_aliases_scope_a_gesture() {
    let m = mapped(
        "  - tool: swipeOn\n    direction: up\n    containerElementId: list\n  - tool: swipeOn\n    direction: up\n    containerText: Feed\n",
    );
    assert!(matches!(&m[0].calls[0].resolve, Some(Resolve::Gesture { container: Some(c), .. }) if c["elementId"] == "list"));
    assert!(matches!(&m[1].calls[0].resolve, Some(Resolve::Gesture { container: Some(c), .. }) if c["text"] == "Feed"));
    assert!(m[0].ignored.is_empty() && m[1].ignored.is_empty());
}

#[test]
fn the_target_platform_is_the_fallback_for_rotate() {
    let yaml = "name: t\nsteps:\n  - tool: rotate\n    orientation: landscape\n";
    let p = Plan::parse(yaml).unwrap();
    let m = p.map(Some(PlanPlatform::Android)).unwrap();
    assert_eq!(m[0].calls[0].args, args(json!({"user_rotation": 1, "lock": true})));
    let m = p.map(Some(PlanPlatform::Ios)).unwrap();
    assert_eq!(m[0].calls[0].args, args(json!({"orientation": "landscape"})));
    // The plan's own platform wins over the target's.
    let m = Plan::parse(&format!("platform: ios\n{yaml}")).unwrap().map(Some(PlanPlatform::Android)).unwrap();
    assert_eq!(m[0].calls[0].args, args(json!({"orientation": "landscape"})));
    // `clearAppData` agrees: iOS names the app, Android its data dir, which is also the unknown platform's.
    let clear = Plan::parse("name: t\nsteps:\n  - tool: launchApp\n    appId: a.b\n    clearAppData: true\n").unwrap();
    let of = |p| clear.map(p).unwrap()[0].calls[0].args.clone();
    let android = args(json!({"path": "data/data/a.b", "pm_clear": true}));
    assert_eq!(of(Some(PlanPlatform::Ios)), args(json!({"bundle_id": "a.b"})));
    assert_eq!((of(Some(PlanPlatform::Android)), of(None)), (android.clone(), android));
}

#[test]
fn rotate_on_a_landscape_natural_android_device_uses_its_own_rotations() {
    let rot = |o: &str, landscape_natural: bool| {
        let yaml = format!("name: t\nplatform: android\nsteps:\n  - tool: rotate\n    orientation: {o}\n");
        let m = Plan::parse(&yaml).unwrap().map_for(Target { platform: None, landscape_natural }).unwrap();
        m[0].calls[0].args["user_rotation"].as_i64().unwrap()
    };
    for (o, phone, tablet) in
        [("portrait", 0, 1), ("landscape", 1, 0), ("landscape-left", 1, 0), ("portrait-upside-down", 2, 3), ("landscape-right", 3, 2)]
    {
        assert_eq!((rot(o, false), rot(o, true)), (phone, tablet), "{o}");
    }
}

/// The plan mapped with `params` given (#5124).
fn mapped_with(yaml: &str, params: &[(&str, &str)]) -> Result<Vec<MappedStep>, PlanError> {
    let mut p = Plan::parse(yaml)?;
    p.fill_typed(&params.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect());
    p.map(Some(PlanPlatform::Android))
}

#[test]
fn a_placeholder_alone_is_the_number_flag_or_word_of_its_parameter() {
    let yaml = "name: t\nsteps:\n  - tool: tapOn\n    x: ${x}\n    y: ${y}\n  - tool: tapOn\n    text: ${pin}\n    index: ${i}\n    duration: ${ms}\n  - tool: inputText\n    text: ${pin}\n    clearText: ${clear}\n  - tool: rotate\n    orientation: ${way}\n  - tool: homeScreen\n    expectations:\n      - type: textEquals\n        text: ${pin}\n        timeoutMs: ${ms}\n";
    let params = [("x", "120"), ("y", "30.5"), ("i", "2"), ("ms", "900"), ("clear", "false"), ("way", "landscape"), ("pin", "0042")];
    let m = mapped_with(yaml, &params).expect("maps");
    assert_eq!(m[0].calls[0].args, args(json!({"x": 120, "y": 30.5})));
    let Some(Resolve::Element { selector, .. }) = &m[1].calls[0].resolve else { panic!("an element") };
    // Text stays the placeholder until the step runs: `0042` is no number, and a secret stays out of the record.
    assert_eq!(selector, &args(json!({"text": "${pin}", "index": 2})));
    assert_eq!(m[1].calls[0].args["hold_ms"], json!(900));
    assert_eq!(m[2].calls[0].args, args(json!({"text": "${pin}", "clear": false})));
    assert_eq!(m[3].calls[0].args["user_rotation"], json!(1));
    assert_eq!(m[4].expectations[0]["timeoutMs"], json!(900));
    // The step's own keys.
    let late = "name: t\nsteps:\n  - tool: homeScreen\n    retries: ${n}\n    optional: ${o}\n  - tool: tapOn\n    text: X\n    sibling: ${o}\n  - tool: pressButton\n    button: ${b}\n";
    let m = mapped_with(late, &[("n", "2"), ("o", "true"), ("b", "back")]).expect("maps");
    assert_eq!((m[0].retries, m[0].optional), (2, true));
    for (n, o) in [("2", "maybe"), ("many", "true"), ("9999", "true")] {
        let e = mapped_with(late, &[("n", n), ("o", o), ("b", "back")]).expect_err("not of its type");
        assert!(e.message.contains("retries") || e.message.contains("optional"), "{e}");
    }
    // A value that is no number stays the placeholder, and is refused as before.
    let e = mapped_with("name: t\nsteps:\n  - tool: tapOn\n    text: X\n    duration: ${d}\n", &[("d", "long")]).expect_err("no number");
    assert!(e.message.contains("duration"), "{e}");
}

#[test]
fn a_placeholder_stands_bare_inside_braces_and_brackets() {
    let yaml = "name: t\nsteps:\n  - tool: tapOn\n    selector: {text: ${label}, index: ${i}}\n  - {tool: tapOn, textAny: [${label}, Hi ${name}!, \"${q}\"]}\n";
    let m = mapped_with(yaml, &[("i", "1")]).expect("maps");
    let sel = |i: usize| match &m[i].calls[0].resolve {
        Some(Resolve::Element { selector, .. }) => Value::Object(selector.clone()),
        other => panic!("not an element: {other:?}"),
    };
    assert_eq!(sel(0), json!({"text": "${label}", "index": 1}));
    assert_eq!(sel(1), json!({"textAny": ["${label}", "Hi ${name}!", "${q}"]}));
    assert_eq!((m[0].at.line, m[1].at.line), (3, 5));
    // One with another mistake is told of that one, not of its placeholder.
    let e = Plan::parse("name: t\nstepz: 1\nsteps:\n  - tool: tapOn\n    selector: {text: ${label}}\n").expect_err("an unknown key");
    assert!(e.message.contains("stepz"), "{e}");
    // A plan broken for another reason still says so, with no stand-in in the message.
    let e = Plan::parse("name: t\nsteps:\n  - tool: tapOn\n    selector: {text: ${label}\n").expect_err("unclosed");
    assert!(!e.message.contains('\u{E0F0}') && e.line > 0, "{e}");
}

#[test]
fn a_tap_looks_for_its_element_for_as_long_as_the_plan_says() {
    let ms = |extra: &str| match &mapped(&format!("  - tool: tapOn\n    text: Save\n{extra}"))[0].calls[0].resolve {
        Some(Resolve::Element { search_ms, .. }) => *search_ms,
        other => panic!("not an element: {other:?}"),
    };
    assert_eq!(ms(""), 1500, "AutoMobile's default");
    assert_eq!(ms("    searchUntil: {duration: 5000}\n"), 5000);
    assert_eq!((ms("    searchUntil: {duration: 1}\n"), ms("    searchUntil: {duration: 60000}\n")), (100, 12000));
    assert!(mapped("  - tool: tapOn\n    text: Save\n    searchUntil: {duration: 5000}\n")[0].ignored.is_empty());
    let twice = mapped("  - tool: tapOn\n    text: Save\n    action: doubleTap\n");
    assert!(matches!(&twice[0].calls[1].resolve, Some(Resolve::Element { search_ms: 0, .. })), "the second tap is inside the pair");
}

#[test]
fn a_placeholder_tap_duration_is_refused() {
    let e = map_err("name: t\nsteps:\n  - tool: tapOn\n    text: X\n    duration: ${d}\n");
    assert!(e.message.contains("duration"), "{e}");
}

#[test]
fn send_keys_reports_fields_it_does_not_use() {
    let m = mapped(
        "  - tool: sendKeys\n    commands:\n      - action: clear\n        count: 2\n      - action: type\n        text: hi\n        delay: 5\n      - action: key\n        key: done\n        text: no\n",
    );
    assert_eq!(m[0].ignored, ["commands[0].count", "commands[1].delay", "commands[2].text"]);
    let m = mapped("  - tool: sendKeys\n    commands:\n      - action: type\n        text: hi\n        operation: replace\n");
    assert!(m[0].ignored.is_empty());
}

#[test]
fn set_device_state_vehicle_motion_sets_gear_speed_and_parking_brake() {
    let motion = |m: &str| mapped(&format!("  - tool: setDeviceState\n    deviceCondition:\n      vehicle:\n        motion: {m}\n"));
    let sets = |m: &MappedStep| {
        m.calls
            .iter()
            .map(|c| (c.method, c.args["property"].as_str().unwrap().to_string(), c.args["value"].as_str().unwrap().to_string()))
            .collect::<Vec<_>>()
    };
    let want = |v: [(&str, &str); 3]| v.map(|(p, v)| ("vehicle", p.to_string(), v.to_string())).to_vec();
    let m = motion("driving");
    assert_eq!(sets(&m[0]), want([("GEAR_SELECTION", "8"), ("PERF_VEHICLE_SPEED", "10.0"), ("PARKING_BRAKE_ON", "0")]));
    assert!(m[0].ignored.is_empty() && m[0].calls.iter().all(|c| c.resolve.is_none()));
    assert_eq!(sets(&motion("parked")[0]), want([("GEAR_SELECTION", "4"), ("PERF_VEHICLE_SPEED", "0.0"), ("PARKING_BRAKE_ON", "1")]));
}

#[test]
fn set_device_state_other_conditions_stay_unsupported_and_named() {
    for (cond, named) in [
        ("statusBar:\n        time: \"9:41\"", "statusBar"),
        ("vehicle:\n          nightMode: \"on\"", "vehicle.nightMode"),
        ("vehicle:\n          motion: unset", "motion: unset"),
        ("vehicle:\n          motion: parked\n          nightMode: \"on\"", "vehicle.nightMode"),
        ("vehicle:\n          motion: parked\n      statusBar:\n        wifiBars: 1", "statusBar"),
    ] {
        let e = map_err(&format!("name: t\nsteps:\n  - tool: setDeviceState\n    deviceCondition:\n      {cond}\n"));
        assert_eq!(e.kind, ErrorKind::Unsupported { tool: "setDeviceState".into() }, "{cond}: {e}");
        assert!(e.message.contains(named), "{e}");
    }
    for step in ["tool: setDeviceState", "tool: setDeviceState\n    deviceCondition:\n      vehicle:\n        motion: flying"] {
        assert_eq!(map_err(&format!("name: t\nsteps:\n  - {step}\n")).kind, ErrorKind::Invalid, "{step}");
    }
}

#[test]
fn highlight_by_selector_fills_a_circle_around_the_element() {
    let m = mapped("  - tool: highlight\n    action: tap\n    text: Displayed\n    timeoutMs: 3000\n");
    let c = &m[0].calls[0];
    assert_eq!(c.method, "highlight");
    assert_eq!(c.args, args(json!({"shapes": [{"type": "hand_drawn_circle"}]})));
    assert_eq!(c.resolve, Some(Resolve::ShapeBounds { selector: args(json!({"text": "Displayed"})) }));
    assert_eq!(m[0].ignored, vec!["action".to_string(), "timeoutMs".to_string()]);
}

#[test]
fn highlight_by_shape_needs_no_resolve_and_one_of_the_two() {
    let m = mapped("  - tool: highlight\n    shape:\n      bounds: {x: 1, y: 2, width: 3, height: 4}\n");
    let c = &m[0].calls[0];
    assert_eq!(c.args, args(json!({"shapes": [{"bounds": {"x": 1, "y": 2, "width": 3, "height": 4}, "type": "hand_drawn_circle"}]})));
    assert_eq!(c.resolve, None);
    for step in [
        "tool: highlight",
        "tool: highlight\n    text: A\n    shape: {bounds: {x: 1, y: 2, width: 3, height: 4}}",
        "tool: highlight\n    shape: 3",
    ] {
        assert_eq!(map_err(&format!("name: t\nsteps:\n  - {step}\n")).kind, ErrorKind::Invalid, "{step}");
    }
}

fn section_plan(body: &str) -> String {
    format!("name: t\ndevices: [A, B]\nsteps:\n{body}")
}

#[test]
fn a_critical_section_maps_its_lock_count_timeout_and_nested_steps() {
    let plan = Plan::parse(&section_plan(
        "  - tool: criticalSection\n    device: A\n    params:\n      lock: L\n      deviceCount: 2\n      timeout: 500\n      steps:\n        - tool: openLink\n          device: A\n          url: x\n        - tool: homeScreen\n          params: {device: A}\n  - tool: criticalSection\n    params: {device: B, lock: L, deviceCount: 2, steps: [{tool: observe, device: B}]}\n",
    ))
    .unwrap();
    // The nested steps keep their own lines.
    assert_eq!((plan.steps[0].nested[0].at.line, plan.steps[0].nested[1].at.line), (11, 14));
    let m = plan.map(None).unwrap();
    let s = m[0].section.as_ref().unwrap();
    assert_eq!((s.lock.as_str(), s.device_count, s.timeout_ms, s.steps.len()), ("L", 2, 500, 2));
    assert_eq!(s.steps[0].calls[0].method, "open_url");
    assert!(m[0].calls.is_empty() && m[0].ignored.is_empty(), "{:?}", m[0].ignored);
    let s = m[1].section.as_ref().unwrap();
    assert_eq!((s.timeout_ms, s.steps[0].calls[0].method), (30_000, "observe"));
}

#[test]
fn a_bad_critical_section_is_invalid_at_the_line_that_is_wrong() {
    let step = |params: &str| section_plan(&format!("  - tool: criticalSection\n    device: A\n    params:\n{params}"));
    let ok = "      lock: L\n      deviceCount: 1\n";
    let nested = |s: &str| step(&format!("{ok}      steps:\n        - tool: homeScreen\n          device: A\n{s}"));
    for (yaml, what) in [
        (step("      deviceCount: 1\n      steps: [{tool: homeScreen, device: A}]\n"), "lock"),
        (step("      lock: L\n      steps: [{tool: homeScreen, device: A}]\n"), "deviceCount"),
        (step("      lock: L\n      deviceCount: 0\n      steps: [{tool: homeScreen, device: A}]\n"), "deviceCount"),
        (step(&format!("{ok}      timeout: 0\n      steps: [{{tool: homeScreen, device: A}}]\n")), "timeout"),
        (step(ok), "steps"),
        (step(&format!("{ok}      steps: []\n")), "at least one"),
        (nested("        - tool: criticalSection\n          device: A\n"), "nested"),
        (nested("        - tool: barrier\n          device: A\n"), "nested"),
        (nested("        - tool: homeScreen\n          device: B\n"), "differs"),
        (nested("        - tool: homeScreen\n"), "needs a `device`"),
        (
            section_plan("  - tool: criticalSection\n    params: {lock: L, deviceCount: 1, steps: [{tool: homeScreen, device: A}]}\n"),
            "needs a `device`",
        ),
    ] {
        let e = map_err(&yaml);
        assert_eq!(e.kind, ErrorKind::Invalid, "{what}: {e}");
        assert!(e.message.contains(what), "{what}: {e}");
    }
    // A nested step is reported on its own line, not the section's.
    let e = map_err(&nested("        - tool: criticalSection\n          device: A\n"));
    assert_eq!(e.line, 12, "{e}");
    let e = map_err(&nested("        - tool: homeScreen\n          device: B\n"));
    assert_eq!(e.line, 12, "{e}");
    // A section is not retried.
    let e = map_err(&section_plan(&format!(
        "  - tool: criticalSection\n    device: A\n    retries: 1\n    params:\n{ok}      steps: [{{tool: homeScreen, device: A}}]\n"
    )));
    assert!(e.message.contains("retried"), "{e}");
}

/// The corpus predates `when`, `include` and `requires`: none of its plans uses them, and reading
/// them adds no guard, include or source to any step.
#[test]
fn corpus_plans_use_none_of_the_conditional_keys() {
    for (name, text) in corpus() {
        let p = Plan::parse(&text).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert!(p.requires.is_none(), "{name}");
        let plain =
            |s: &Step| s.include.is_none() && s.guards.is_empty() && s.source.is_none() && s.nested.iter().all(|n| n.guards.is_empty());
        assert!(p.steps.iter().all(plain), "{name}");
    }
}

#[test]
fn pre_tap_stability_marks_the_first_tap_of_a_tap_on_with_a_selector() {
    let m = mapped(
        "  - tool: tapOn\n    text: Save\n    preTapStability: true\n  - tool: tapOn\n    text: Save\n    action: doubleTap\n    preTapStability: true\n  - tool: tapOn\n    text: Save\n  - tool: tapOn\n    text: Save\n    preTapStability: false\n",
    );
    let stable = |s: usize, c: usize| match &m[s].calls[c].resolve {
        Some(Resolve::Element { stable, .. }) => *stable,
        other => panic!("not an element: {other:?}"),
    };
    assert_eq!((stable(0, 0), stable(1, 0), stable(1, 1), stable(2, 0), stable(3, 0)), (true, true, false, false, false));
    assert!(m[0].ignored.is_empty(), "the option is read, not ignored: {:?}", m[0].ignored);
}

#[test]
fn pre_tap_stability_is_left_unread_on_ios_and_on_a_tap_at_a_point() {
    let step = |head: &str, body: &str| {
        Plan::parse(&format!("name: t\n{head}steps:\n  - tool: tapOn\n{body}    preTapStability: true\n")).unwrap()
    };
    let xy = step("", "    x: 1\n    y: 2\n").map(None).unwrap();
    assert_eq!(xy[0].ignored, ["preTapStability"]);
    assert_eq!(xy[0].calls[0].resolve, None);
    let tap = step("", "    text: Save\n");
    // iOS, from the target or the plan: ignored, and the tap resolves as a plain one.
    for m in
        [tap.map(Some(PlanPlatform::Ios)).unwrap(), step("platform: ios\n", "    text: Save\n").map(Some(PlanPlatform::Android)).unwrap()]
    {
        assert_eq!(m[0].ignored, ["preTapStability"]);
        assert!(matches!(&m[0].calls[0].resolve, Some(Resolve::Element { stable: false, .. })));
    }
    // Android, or no platform known: read.
    for m in [tap.map(Some(PlanPlatform::Android)).unwrap(), tap.map(None).unwrap()] {
        assert!(m[0].ignored.is_empty());
        assert!(matches!(&m[0].calls[0].resolve, Some(Resolve::Element { stable: true, .. })));
    }
}

#[cfg(test)]
mod ensure_tap {
    use super::*;

    fn tap_with(extra: &str) -> Plan {
        Plan::parse(&format!("name: t\nsteps:\n  - tool: tapOn\n    text: Save\n{extra}")).unwrap()
    }

    fn element(m: &[MappedStep], call: usize) -> (bool, bool) {
        match &m[0].calls[call].resolve {
            Some(Resolve::Element { stable, retry, .. }) => (*stable, *retry),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn alone_it_turns_on_the_wait_and_the_retry_and_is_read() {
        let m = tap_with("    ensureTap: true\n").map(Some(PlanPlatform::Android)).unwrap();
        assert_eq!(element(&m, 0), (true, true));
        assert!(m[0].ignored.is_empty(), "{:?}", m[0].ignored);
    }

    #[test]
    fn it_wins_over_a_false_pre_tap_stability_or_retry_if_no_change() {
        let m = tap_with("    ensureTap: true\n    preTapStability: false\n    retryIfNoChange: false\n")
            .map(Some(PlanPlatform::Android))
            .unwrap();
        assert_eq!(element(&m, 0), (true, true));
        assert!(m[0].ignored.is_empty(), "{:?}", m[0].ignored);
    }

    #[test]
    fn false_is_as_absent_and_the_other_keys_stand() {
        let m = tap_with("    ensureTap: false\n").map(Some(PlanPlatform::Android)).unwrap();
        assert_eq!(element(&m, 0), (false, false));
        assert!(m[0].ignored.is_empty());
        let m = tap_with("    ensureTap: false\n    preTapStability: true\n").map(Some(PlanPlatform::Android)).unwrap();
        assert_eq!(element(&m, 0), (true, false));
    }

    #[test]
    fn a_non_boolean_is_an_error() {
        assert!(tap_with("    ensureTap: soon\n").map(None).is_err());
    }

    #[test]
    fn on_ios_it_is_ignored_with_its_companions() {
        let m = tap_with("    ensureTap: true\n    preTapStability: true\n").map(Some(PlanPlatform::Ios)).unwrap();
        assert_eq!(element(&m, 0), (false, false));
        assert_eq!(m[0].ignored, ["ensureTap", "preTapStability"]);
    }

    #[test]
    fn at_a_point_it_is_ignored() {
        let p = Plan::parse("name: t\nsteps:\n  - tool: tapOn\n    x: 1\n    y: 2\n    ensureTap: true\n").unwrap();
        let m = p.map(Some(PlanPlatform::Android)).unwrap();
        assert_eq!(m[0].ignored, ["ensureTap"]);
        assert_eq!(m[0].calls[0].resolve, None);
    }

    #[test]
    fn a_double_tap_waits_and_asks_for_the_retry_on_its_first_call_for_the_pair() {
        let m = tap_with("    action: doubleTap\n    ensureTap: true\n").map(Some(PlanPlatform::Android)).unwrap();
        assert_eq!((element(&m, 0), element(&m, 1)), ((true, true), (false, false)));
    }

    #[test]
    fn retry_if_no_change_alone_is_read_on_android_with_a_selector_as_written() {
        let android = Some(PlanPlatform::Android);
        let m = tap_with("    retryIfNoChange: true\n").map(android).unwrap();
        assert_eq!(element(&m, 0), (false, true));
        assert!(m[0].ignored.is_empty(), "{:?}", m[0].ignored);
        // `false` is as absent, and `ensureTap: false` leaves it as written.
        let m = tap_with("    retryIfNoChange: false\n").map(android).unwrap();
        assert_eq!(element(&m, 0), (false, false));
        assert!(m[0].ignored.is_empty());
        let m = tap_with("    ensureTap: false\n    retryIfNoChange: true\n").map(android).unwrap();
        assert_eq!(element(&m, 0), (false, true));
        // A double tap asks on its first call, for the pair.
        let m = tap_with("    action: doubleTap\n    retryIfNoChange: true\n").map(android).unwrap();
        assert_eq!((element(&m, 0), element(&m, 1)), ((false, true), (false, false)));
        assert!(tap_with("    retryIfNoChange: soon\n").map(android).is_err());
    }

    #[test]
    fn retry_if_no_change_is_ignored_on_ios_and_at_a_point() {
        let m = tap_with("    retryIfNoChange: true\n").map(Some(PlanPlatform::Ios)).unwrap();
        assert_eq!(element(&m, 0), (false, false));
        assert_eq!(m[0].ignored, ["retryIfNoChange"]);
        let p = Plan::parse("name: t\nsteps:\n  - tool: tapOn\n    x: 1\n    y: 2\n    retryIfNoChange: true\n").unwrap();
        let m = p.map(Some(PlanPlatform::Android)).unwrap();
        assert_eq!(m[0].ignored, ["retryIfNoChange"]);
        assert_eq!(m[0].calls[0].resolve, None);
    }

    #[test]
    fn a_long_press_keeps_the_retry() {
        let m = tap_with("    action: longPress\n    duration: 500\n    ensureTap: true\n").map(Some(PlanPlatform::Android)).unwrap();
        assert_eq!(element(&m, 0), (true, true));
    }
}

#[test]
fn ensure_checked_is_read_with_a_selector_and_leaves_the_retry_keys_unread() {
    let step = |body: &str| mapped(&format!("  - tool: tapOn\n{body}")).remove(0);
    let m = step("    text: Wi-Fi\n    ensureChecked: true\n    retryIfNoChange: true\n");
    assert!(matches!(&m.calls[0].resolve, Some(Resolve::Element { checked: Some(true), stable: false, retry: false, .. })));
    assert_eq!(m.ignored, ["retryIfNoChange"], "`tap` checks the toggle itself");
    let off = step("    text: Wi-Fi\n    ensureChecked: false\n");
    assert!(matches!(&off.calls[0].resolve, Some(Resolve::Element { checked: Some(false), .. })));
    // At a point there is no toggle to read.
    let xy = step("    x: 1\n    y: 2\n    ensureChecked: true\n");
    assert_eq!((xy.calls[0].resolve.is_none(), xy.ignored), (true, vec!["ensureChecked".to_owned()]));
}
