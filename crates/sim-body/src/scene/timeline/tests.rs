use super::*;

fn script(v: Value) -> Script {
    parse(&v).expect("script")
}

fn times(p: &Plan) -> Vec<(u64, usize)> {
    p.actions.iter().map(|a| (a.at_ms, a.step)).collect()
}

#[test]
fn steps_run_one_after_another_by_default() {
    let p = plan(
        &script(json!({"steps": [{"view": "front", "duration_ms": 500}, {"zoom": 1, "duration_ms": 250}, {"wait_ms": 100}, {"yaw": 90}]})),
        None,
    )
    .expect("plan");
    assert_eq!(times(&p), vec![(0, 0), (500, 1), (850, 3)]);
    assert_eq!(p.total_ms, 850 + u64::from(DEFAULT_STEP_MS));
    assert_eq!(p.actions[0].params, json!({"view": "front", "duration_ms": 500}));
}

#[test]
fn every_step_has_a_span_a_pause_included() {
    let p = plan(
        &script(json!({"steps": [{"view": "front", "duration_ms": 500}, {"wait_ms": 100}, {"yaw": 90, "with_previous": true, "duration_ms": 50}, {"zoom": 1, "at_ms": 10, "duration_ms": 20}]})),
        None,
    )
    .expect("plan");
    assert_eq!(p.spans, vec![(0, 500), (500, 600), (500, 550), (10, 30)]);
}

#[test]
fn a_step_with_previous_overlaps_and_at_ms_places_it() {
    let s = script(json!({"device": "d", "steps": [
        {"hinge": 180, "duration_ms": 2000},
        {"flip": true, "duration_ms": 1000, "with_previous": true},
        {"view": "side", "at_ms": 500, "duration_ms": 100},
    ]}));
    let p = plan(&s, None).expect("plan");
    assert_eq!(times(&p), vec![(0, 0), (0, 1), (500, 2)], "sorted by time, script order on a tie");
    assert_eq!(p.total_ms, 2000);
    assert_eq!(p.actions[1].params, json!({"flip": true, "device": "d", "duration_ms": 1000}));
    assert_eq!(p.devices(), vec!["d".to_owned()]);
}

#[test]
fn the_plan_is_the_same_every_time() {
    let s = demo("foldable_tour", &[]).expect("demo");
    assert_eq!(plan(&s, Some("d")), plan(&s, Some("d")));
}

#[test]
fn a_step_for_a_device_needs_one_from_the_step_the_script_or_the_call() {
    let s = script(json!({"steps": [{"flip": true}]}));
    assert!(plan(&s, None).expect_err("none").contains("step 1: `flip`, `spin` and `hinge` are for a device"));
    let p = plan(&s, Some("call")).expect("call's");
    assert_eq!(p.actions[0].params["device"], "call");
    let s = script(json!({"device": "script", "steps": [{"flip": true}, {"spin": 1, "device": "own"}]}));
    let p = plan(&s, Some("call")).expect("script's");
    assert_eq!(p.devices(), vec!["script".to_owned(), "own".to_owned()]);
    // Camera steps need no device.
    assert!(plan(&script(json!({"steps": [{"view": "back"}]})), None).is_ok());
}

#[test]
fn a_bad_script_says_which_step_and_why() {
    let bad = |v: Value| plan(&script(v), Some("d")).expect_err("bad");
    assert!(bad(json!({"steps": []})).contains("empty"));
    assert!(bad(json!({"steps": [{"view": "up"}]})).contains("step 1: unknown view `up`"));
    assert!(bad(json!({"steps": [{"view": "front"}, {"duration_ms": 10001, "yaw": 1}]})).contains("step 2: `duration_ms` 10001"));
    assert!(bad(json!({"steps": [{"hinge": 400}]})).contains("outside 0 to 360"));
    assert!(bad(json!({"steps": [{"at_ms": 5, "with_previous": true, "yaw": 1}]})).contains("both set"));
    assert!(bad(json!({"steps": [{"wait_ms": 5, "duration_ms": 5}]})).contains("both set"));
    assert!(bad(json!({"steps": [{"wait_ms": 5, "yaw": 1}]})).contains("a pause"));
    assert!(bad(json!({"steps": [{"at_ms": 700_000, "yaw": 1}]})).contains("runs past 600 s"));
    assert!(bad(json!({"steps": vec![json!({"yaw": 1}); MAX_STEPS + 1]})).contains("at most 256"));
    assert!(parse(&json!({"steps": [{"yawn": 1}]})).expect_err("unknown field").contains("yawn"));
}

#[test]
fn a_bare_array_is_a_script() {
    let s = parse(&json!([{"view": "front"}])).expect("array");
    assert_eq!(s.steps.len(), 1);
}

#[test]
fn every_demo_plans_within_the_limits() {
    let row = ["a".to_owned(), "b".to_owned()];
    for name in DEMOS {
        let s = demo(name, &row).unwrap_or_else(|| panic!("{name}"));
        let p = plan(&s, Some("d")).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert!(p.total_ms > 2_000 && p.total_ms < 60_000, "{name}: {}", p.total_ms);
        assert!(p.actions.iter().all(|a| a.params["duration_ms"].as_u64().is_some_and(|d| d <= u64::from(MAX_STEP_MS))));
    }
    assert!(demo("Phone-Tour", &[]).is_some(), "names match with - or _, any case");
    assert_eq!(demo("nope", &[]), None);
}

#[test]
fn the_foldable_tour_flips_while_it_folds() {
    let p = plan(&demo("foldable_tour", &[]).expect("demo"), Some("d")).expect("plan");
    let flip = p.actions.iter().find(|a| a.params["flip"] == true).expect("flip");
    let fold = p.actions.iter().find(|a| a.params["hinge"] == 180.0).expect("fold");
    assert_eq!(flip.at_ms, fold.at_ms, "the flip starts with the fold");
    let hinges: Vec<f64> = p.actions.iter().filter_map(|a| a.params["hinge"].as_f64()).collect();
    assert_eq!(hinges, vec![0.0, 90.0, 180.0, 90.0, 0.0], "closed, tabletop, flat, and back");
}

#[test]
fn the_row_takes_each_device_in_turn() {
    let p = plan(&demo("row", &["a".into(), "b".into()]).expect("demo"), None).expect("plan");
    assert_eq!(p.devices(), vec!["a".to_owned(), "b".to_owned()]);
    let first_b = p.actions.iter().position(|a| a.params["device"] == "b").expect("b");
    assert!(p.actions[..first_b].iter().all(|a| a.params["device"] != "b"));
    assert!(plan(&demo("row", &[]).expect("demo"), None).is_ok(), "no devices: the camera only");
}

#[test]
fn a_step_carries_its_ease_to_the_call() {
    let p = plan(&script(json!([{"yaw": 90, "duration_ms": 800, "ease": "In-Cubic"}, {"zoom": 1}])), None).expect("plan");
    assert_eq!(p.actions[0].params, json!({"yaw": 90.0, "duration_ms": 800, "ease": "in_cubic"}), "by its canonical name");
    assert!(p.actions[1].params.get("ease").is_none(), "none named: the follower's own");
    let bad = |v: Value| plan(&script(v), Some("d")).expect_err("bad");
    assert!(bad(json!([{"yaw": 1}, {"yaw": 2, "ease": "bounce"}])).contains("step 2: unknown ease `bounce`"));
    assert!(bad(json!([{"wait_ms": 100, "ease": "linear"}])).contains("step 1: `ease` is for a change"));
}

#[test]
fn a_step_sets_the_studio_with_the_camera() {
    let p = plan(&script(json!([{"yaw": 30, "studio": {"key": 0.2, "rim": 3}, "duration_ms": 500}])), None).expect("plans");
    assert_eq!(p.actions.len(), 1);
    assert_eq!(p.actions[0].method, SCENE_SET);
    assert_eq!(p.actions[0].params["studio"], json!({"key": 0.2, "rim": 3}));
    assert_eq!(p.actions[0].params["duration_ms"], 500);
}

#[test]
fn environment_and_finish_are_their_own_calls_at_the_steps_start() {
    let s = script(json!({"device": "d", "steps": [
        {"wait_ms": 300},
        {"environment": {"name": "forest"}, "finish": "#336699", "duration_ms": 200},
        {"studio": {"fill": 0}},
    ]}));
    let p = plan(&s, None).expect("plans");
    let got: Vec<(&str, u64)> = p.actions.iter().map(|a| (a.method, a.at_ms)).collect();
    assert_eq!(got, [(ENVIRONMENT, 300), (DEVICE_FINISH, 300), (SCENE_SET, 500)]);
    assert_eq!(p.actions[0].params, json!({"name": "forest", "device": "d"}));
    assert_eq!(p.actions[1].params, json!({"finish": "#336699", "device": "d"}));
    assert_eq!(p.total_ms, 1500);
}

#[test]
fn bad_light_and_look_steps_say_why() {
    let err = |v: Value| plan(&script(json!([v])), None).expect_err("refused");
    assert!(err(json!({"studio": {"key": 9}})).contains("step 1: `studio.key`"));
    assert!(err(json!({"studio": {}})).contains("changes nothing"));
    assert!(err(json!({"studio": {"glow": 1}})).contains("no `glow`"));
    assert!(err(json!({"environment": {"name": "x"}})).contains("for a device"));
    assert!(err(json!({"device": "d", "environment": 3})).contains("object"));
    assert!(err(json!({"device": "d", "environment": {"place": "forest"}})).contains("no `place`"));
    assert!(err(json!({"device": "d", "finish": {"finish": "red", "shade": 1}})).contains("no `shade`"));
    assert!(err(json!({"device": "d", "finish": {}})).contains("names a finish"));
    assert!(err(json!({"wait_ms": 5, "studio": {"key": 1}})).contains("pause"));
}

#[test]
fn a_step_carries_the_lens_and_a_focus_pull_is_a_step_over_its_duration() {
    let p = plan(
        &script(json!({"steps": [
            {"view": "face", "lens_mm": 50, "focus": "screen", "f_number": 4, "duration_ms": 0},
            {"focus_mm": 240, "f_number": 1.8, "duration_ms": 900, "ease": "out_cubic"},
        ]})),
        None,
    )
    .expect("plan");
    assert_eq!(p.actions[0].params, json!({"view": "face", "lens_mm": 50.0, "focus": "screen", "f_number": 4.0, "duration_ms": 0}));
    assert_eq!(p.actions[1].params, json!({"focus_mm": 240.0, "f_number": 1.8, "duration_ms": 900, "ease": "out_cubic"}));
    assert_eq!(p.total_ms, 900);
    for (bad, want) in [
        (json!({"focus": "sky"}), "unknown focus"),
        (json!({"focus": "screen", "focus_mm": 100}), "not both"),
        (json!({"focus_mm": -1}), "more than 0"),
    ] {
        let e = plan(&script(json!({"steps": [bad]})), None).expect_err("refused");
        assert!(e.contains(want), "{e}");
    }
}

#[test]
fn kinds_are_the_changes_a_step_has() {
    // serde names every field of a step when a key isn't one.
    let e = parse(&json!([{"nope": 1}])).expect_err("unknown key");
    let fields = e.split("expected one of ").nth(1).expect("lists the fields");
    let named: Vec<&str> = fields.split(", ").map(|f| f.trim_matches(|c| c == '`' || c == '\n')).collect();
    let timing = ["at_ms", "with_previous", "duration_ms", "ease", "wait_ms", "device"];
    let mut changes: Vec<&str> = named.iter().copied().filter(|f| !timing.contains(f)).collect();
    let mut kinds = KINDS.to_vec();
    changes.sort_unstable();
    kinds.sort_unstable();
    assert_eq!(changes, kinds, "{e}");
}
