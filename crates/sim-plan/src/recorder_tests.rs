#![allow(clippy::unwrap_used)]
use super::*;
use crate::plan::{Plan, Resolve, Space};

fn recorded(platform: PlanPlatform, calls: &[(&str, Value)]) -> Recorder {
    let mut r = Recorder::new(Some("a run".into()), platform);
    for (method, args) in calls {
        r.note(method, args.as_object().unwrap(), Some((1000, 2000)));
    }
    r
}

/// What `plan_run` makes of the recorded plan: each call's method, parameters and what it resolves.
fn replayed(r: &Recorder) -> Vec<(&'static str, Value, Option<Resolve>)> {
    let (_, yaml) = r.plan(None, "x").unwrap();
    let steps = Plan::parse(&yaml).unwrap_or_else(|e| panic!("{e}\n{yaml}")).map(None).unwrap_or_else(|e| panic!("{e}\n{yaml}"));
    for s in &steps {
        assert_eq!(s.ignored, Vec::<String>::new(), "{yaml}");
    }
    steps.into_iter().flat_map(|s| s.calls).map(|c| (c.method, Value::Object(c.args), c.resolve)).collect()
}

#[test]
fn a_recorded_plan_runs_the_same_calls() {
    let send = json!({"elementId": "send", "index": 1});
    let r = recorded(
        PlanPlatform::Android,
        &[
            ("launch", json!({"device": "phone", "bundle_id": "com.a", "owner": "me"})),
            ("type", json!({"device": "phone", "text": "it's: \"x\"\n# é", "selector": {"text": "Name"}, "clear": true})),
            ("tap", json!({"device": "phone", "selector": send, "search_ms": 9000, "hold_ms": 700})),
            ("key", json!({"android_keycode": "KEYCODE_ENTER"})),
            ("button", json!({"button": "volume-up"})),
            ("global_action", json!({"action": "back"})),
            ("scroll", json!({"direction": "down", "look_for": {"text": "End"}, "max_swipes": 4})),
            ("rotate", json!({"user_rotation": 1})),
            ("open_url", json!({"url": "https://a.test/?q=1&b=#c"})),
            ("terminate", json!({"bundle_id": "com.a"})),
        ],
    );
    assert_eq!((r.warnings(), r.calls(), r.steps()), (&[][..], 10, 12));
    let calls = replayed(&r);
    let at = |i: usize| (calls[i].0, &calls[i].1);
    assert_eq!(at(0), ("launch", &json!({"bundle_id": "com.a", "restart": true})));
    let name = json!({"text": "Name"});
    let wait = |i: usize, sel: &Value, ms: u64| {
        let Some(Resolve::Wait { selector, timeout_ms, .. }) = &calls[i].2 else { panic!("{:?}", calls[i]) };
        assert_eq!((&json!(selector), *timeout_ms), (sel, ms));
    };
    let element = |i: usize, sel: &Value| {
        let Some(Resolve::Element { selector, .. }) = &calls[i].2 else { panic!("{:?}", calls[i]) };
        assert_eq!((calls[i].0, &json!(selector)), ("tap", sel));
    };
    wait(1, &name, 5000);
    element(2, &name);
    assert_eq!(at(3), ("type", &json!({"text": "it's: \"x\"\n# é", "clear": true})));
    wait(4, &send, 9000);
    element(5, &send);
    assert_eq!(calls[5].1, json!({"hold_ms": 700}));
    assert_eq!(at(6), ("key", &json!({"usage": 0x28})));
    assert_eq!((at(7), at(8)), (("button", &json!({"button": "volume-up"})), ("button", &json!({"button": "back"}))));
    let Some(Resolve::Gesture { direction, look_for, max_swipes, .. }) = &calls[9].2 else { panic!("{:?}", calls[9]) };
    assert_eq!((calls[9].0, direction.as_str(), &json!(look_for), *max_swipes), ("scroll", "down", &json!({"text": "End"}), Some(4)));
    assert_eq!(at(10), ("rotate", &json!({"user_rotation": 1, "lock": true})));
    assert_eq!(at(11), ("open_url", &json!({"url": "https://a.test/?q=1&b=#c"})));
    assert_eq!(at(12), ("terminate", &json!({"bundle_id": "com.a"})));
}

#[test]
fn a_point_lands_on_the_same_part_of_another_screen() {
    let r = recorded(
        PlanPlatform::Ios,
        &[
            ("tap", json!({"x": 250, "y": 1000})),
            ("tap", json!({"x": 1000, "y": 0, "hold_ms": 900})),
            ("swipe", json!({"x1": 500, "y1": 1500, "x2": 500, "y2": 500, "duration_ms": 200})),
        ],
    );
    let calls = replayed(&r);
    assert_eq!(calls[0].1, json!({"x": 0.25, "y": 0.5}));
    assert_eq!(calls[1].1, json!({"x": 1.0, "y": 0.0, "hold_ms": 900}));
    assert_eq!(calls[2].1, json!({"x1": 0.5, "y1": 0.75, "x2": 0.5, "y2": 0.25, "duration_ms": 200}));
    assert!(calls.iter().all(|c| c.2 == Some(Resolve::Points { space: Space::Normalized })));

    let space = Space::Normalized;
    assert_eq!((space.pixel(0.25, 1206, 3.0), space.pixel(1.0, 1206, 3.0), space.pixel(0.0, 1206, 3.0)), (302, 1205, 0));
    assert_eq!((Space::Percent.pixel(50.0, 1206, 3.0), Space::Native.pixel(100.5, 1206, 3.0)), (603, 302));
}

#[test]
fn what_a_plan_cannot_hold_is_said() {
    let mut r = recorded(
        PlanPlatform::Android,
        &[
            ("tap", json!({"selector": {"text": "Wi-Fi"}, "some_option": true})),
            ("tap", json!({"x": 1, "y": 1, "display": "car"})),
            ("swipe", json!({"edge": "left"})),
            ("scroll", json!({"x": 1, "y": 1, "dy": 300})),
            ("key", json!({"usage": 4, "modifiers": ["CTRL"]})),
            ("button", json!({"button": "apple-pay"})),
            ("wait_for", json!({"for": "disappear", "selector": {"text": "Loading"}})),
            ("location", json!({"lat": 1, "lon": 2})),
            ("type", json!({"text": "a".repeat(70_000)})),
        ],
    );
    r.note("tap", json!({"x": 1, "y": 1}).as_object().unwrap(), None);
    let w = r.warnings();
    let why = [
        "step 2 (tap) was recorded without `some_option`",
        "main display, not `car`",
        "swipe from an edge",
        "by `direction`",
        "no `modifiers`",
        "no name for `apple-pay`",
        "not for `disappear`",
        "location was not recorded (after step 2): a plan has no step for it",
        "larger than 65536 bytes",
        "size of the screen",
    ];
    assert_eq!((w.len(), r.steps(), r.calls()), (why.len(), 2, 1), "{w:#?}");
    for (w, why) in w.iter().zip(why) {
        assert!(w.contains(why), "{w} / {why}");
    }
    let none = recorded(PlanPlatform::Ios, &[("location", json!({}))]);
    let e = none.plan(None, "x").unwrap_err();
    assert!(e.contains("no call was recorded") && e.contains("location was not recorded"), "{e}");
}

#[test]
fn a_recording_stops_growing_and_says_so() {
    let mut r = Recorder::new(None, PlanPlatform::Ios);
    let home = json!({"button": "home"});
    for _ in 0..MAX_STEPS + 5 {
        r.note("button", home.as_object().unwrap(), None);
    }
    assert_eq!((r.steps(), r.warnings().len()), (MAX_STEPS, 1));
    assert_eq!(r.plan(None, "unnamed").unwrap().0, "unnamed");
    assert_eq!(r.plan(Some("mine"), "unnamed").unwrap().0, "mine");
}

#[test]
fn tap_at_and_swipe_at_say_what_they_lack() {
    let map =
        |step: &str| Plan::parse(&format!("name: a\nplatform: ios\nsteps:\n  - {step}\n")).unwrap().map(None).map(|s| s[0].calls.clone());
    let two = map("{tool: tapAt, x: 10, y: 20, action: doubleTap}").unwrap();
    assert_eq!((two.len(), &two[1].args["x"], &two[1].resolve), (2, &json!(10), &Some(Resolve::Points { space: Space::Native })));
    let held = map("{tool: tapAt, x: 50, y: 20, action: longPress, coordinateSpace: percent}").unwrap();
    assert_eq!(held[0].args["hold_ms"], 1000);
    for (step, why) in [
        ("{tool: tapAt, x: 10}", "needs `y`"),
        ("{tool: tapAt, x: 1.5, y: 0, coordinateSpace: normalized}", "`x` is 0 to 1"),
        ("{tool: tapAt, x: 1, y: 0, coordinateSpace: feet}", "absolute, normalized or percent"),
        ("{tool: tapAt, x: 1, y: 0, durationMs: 600}", "longPress"),
        ("{tool: tapAt, x: 1, y: 0, display: carPlay}", "main display"),
        ("{tool: swipeAt, from: {x: 1, y: 2}}", "needs `to`"),
        ("{tool: swipeAt, from: {x: 1}, to: {x: 1, y: 2}}", "needs `from.y`"),
    ] {
        let e = map(step).unwrap_err().to_string();
        assert!(e.contains(why), "{step}: {e}");
    }
}

#[test]
fn a_toggle_set_to_a_state_is_replayed_to_that_state() {
    let r = recorded(PlanPlatform::Ios, &[("tap", json!({"selector": {"text": "Wi-Fi"}, "ensure_checked": false}))]);
    assert!(r.warnings().is_empty(), "{:?}", r.warnings());
    assert!(matches!(&replayed(&r)[1].2, Some(Resolve::Element { checked: Some(false), .. })));
}

/// #5518: a plan file is written to be kept and shared.
#[test]
fn a_link_marked_secret_is_left_out_of_the_plan() {
    let link = json!({"url": "app://login/hunter2", "secret": true});
    let r = recorded(PlanPlatform::Android, &[("open_url", link), ("open_url", json!({"url": "app://home", "secret": false}))]);
    assert_eq!((r.calls(), r.warnings().len()), (1, 1));
    assert!(r.warnings()[0].contains("marked `secret`") && !r.warnings()[0].contains("hunter2"), "{:?}", r.warnings());
}
