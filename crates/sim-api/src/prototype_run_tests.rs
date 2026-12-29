//! `prototype_run` (#4061) through the method table, with no device.

use serde_json::{Value, json};

use crate::methods::{Session, call as api};

fn spec() -> Value {
    json!({
        "id": "greeter",
        "window": {"placement": {"type": "fullscreen"}},
        "state": {"name": "", "said": "nothing"},
        "root": {"type": "column", "children": [
            {"type": "textField", "id": "name", "stateKey": "name", "label": "Name"},
            {"type": "text", "id": "said", "text": "Said {said}"},
            {"type": "button", "id": "hello", "label": "Hello", "onTap": [
                {"type": "setState", "key": "said", "value": "hello"},
                {"type": "emit", "name": "greeted"}
            ]}
        ]}
    })
}

fn run(steps: Value) -> Result<Value, String> {
    api(&mut Session::default(), "prototype_run", &json!({"spec": spec(), "steps": steps}))
}

fn text<'a>(out: &'a Value, id: &str) -> &'a Value {
    let nodes = out["screen"]["nodes"].as_array().expect("a list");
    &nodes.iter().find(|n| n["id"] == id).expect("the node")["text"]
}

#[test]
fn steps_change_the_screen_and_events_are_awaited() {
    let out =
        run(json!([{"type": {"node": "name", "text": "Jo"}}, {"tap": "hello"}, {"await_event": {"name": "greeted"}}, {"inspect": true}]))
            .expect("an answer");
    assert_eq!((&out["status"], &out["ok"], &out["id"]), (&json!("done"), &json!(true), &json!("greeter")));
    assert_eq!(out["steps"][2]["event"]["kind"], "emit");
    assert_eq!(out["steps"][3]["screen"], out["screen"]);
    assert_eq!(out["screen"]["state"], json!({"name": "Jo", "said": "hello"}));
    assert_eq!(text(&out, "said"), "Said hello");
}

#[test]
fn a_patch_changes_what_is_shown_and_the_clock_moves_only_by_steps() {
    let patch = json!([{"op": "replace", "path": "/state/said", "value": "bye"}]);
    let out = run(json!([{"patch": patch}, {"advance_ms": 250}])).expect("an answer");
    assert_eq!(text(&out, "said"), "Said bye");
    assert_eq!((&out["steps"][0]["clock_ms"], &out["screen"]["clock_ms"]), (&json!(0), &json!(250)));
}

#[test]
fn the_first_step_that_fails_ends_the_run_and_says_why() {
    let out = run(json!([{"tap": "nowhere"}, {"tap": "hello"}])).expect("an answer");
    assert_eq!((&out["status"], &out["ok"], out["steps"].as_array().expect("a list").len()), (&json!("step_failed"), &json!(false), 1));
    assert_eq!(out["error"], "step 1 (`tap`): no visible node `nowhere`");
    assert_eq!(out["failure"], out["error"], "the CLI exits nonzero on it");
    let out = run(json!([{"await_event": {"name": "greeted", "within_ms": 40}}])).expect("an answer");
    assert_eq!(out["steps"][0]["error"], "no such event within 40 ms of the prototype's clock");
}

#[test]
fn a_step_that_isnt_one_is_refused_before_any_runs() {
    for (step, why) in [
        (json!({"swipe": "hello"}), "no step `swipe`"),
        (json!({"tap": "hello", "inspect": true}), "an object with one key"),
        (json!({"type": {"node": "name"}}), "`type` is {node, text}"),
        (json!({"type": {"node": "name", "text": "a", "clear": true}}), "has no `clear`"),
        (json!({"await_event": {"within_ms": -1}}), "`within_ms` is a whole number"),
        (json!({"advance_ms": u64::MAX}), "at most"),
        (json!({"patch": {}}), "a list of ops"),
        (json!({"inspect": false}), "`inspect` is true"),
    ] {
        let e = run(json!([{"tap": "hello"}, step])).expect_err("refused");
        assert!(e.contains("step 2") && e.contains(why), "{step}: {e}");
    }
    let e = run(json!(vec![json!({"tap": "hello"}); super::MAX_STEPS + 1])).expect_err("refused");
    assert!(e.contains("at most 1000"), "{e}");
}

#[test]
fn an_invalid_spec_is_refused() {
    let e = api(&mut Session::default(), "prototype_run", &json!({"spec": {"id": 3}})).expect_err("refused");
    assert!(e.contains("invalid spec at"), "{e}");
}
