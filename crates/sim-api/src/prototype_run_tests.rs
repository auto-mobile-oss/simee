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

#[test]
fn a_point_and_a_screenshot_are_read_before_anything_runs() {
    for (step, why) in [
        (json!({"tap": {"x": 1}}), "{x, y}"),
        (json!({"tap": {"x": -1, "y": 2}}), "{x, y}"),
        (json!({"tap": 3}), "testTag"),
        (json!({"screenshot": "shot.png"}), "absolute"),
        (json!({"screenshot": false}), "absolute"),
    ] {
        let e = run(json!([{"tap": "plus"}, step])).expect_err("refused");
        assert!(e.contains("step 2") && e.contains(why), "{step}: {e}");
    }
    let e = api(&mut Session::default(), "prototype_run", &json!({"spec": spec(), "frame": "nokia"})).expect_err("refused");
    assert!(e.contains("no device frame `nokia`") && e.contains("pixel-9"), "{e}");
}

/// Width, height and the bytes of a PNG a `screenshot` step wrote.
fn png(path: &std::path::Path) -> (u32, u32, Vec<u8>) {
    let bytes = std::fs::read(path).expect("written");
    assert!(bytes.starts_with(b"\x89PNG\r\n\x1a\n"), "a PNG");
    let side = |at: usize| u32::from_be_bytes(bytes[at..at + 4].try_into().expect("four bytes"));
    (side(16), side(20), bytes)
}

/// The real thing, in the host's own Chromium: skipped where there is none, unless
/// `SIMEE_REQUIRE_CHROME` says there is one.
#[test]
fn a_screenshot_and_a_tap_by_coordinates_in_an_installed_browser() {
    if let Err(why) = crate::browser::find() {
        assert!(std::env::var_os("SIMEE_REQUIRE_CHROME").is_none_or(|v| v.is_empty()), "{why}");
        eprintln!("SKIP: {why}");
        return;
    }
    let spec = json!({
        "id": "seen",
        "window": { "placement": { "type": "fullscreen" } },
        "state": { "count": 0 },
        "root": { "type": "stack", "id": "nav", "start": "home", "screens": {
            "home": { "type": "column", "children": [
                { "type": "button", "testTag": "plus", "label": "Add one", "onTap": [{ "type": "increment", "key": "count" }] },
                { "type": "button", "label": "More", "onTap": [{ "type": "push", "stack": "nav", "screen": "more" }] },
                { "type": "text", "text": "Count {count}" }
            ] },
            "more": { "type": "column", "children": [
                { "type": "button", "label": "Back", "onTap": [{ "type": "pop", "stack": "nav" }] }
            ] }
        } }
    });
    let dir = std::env::temp_dir().join(format!("simee-prototype-shot-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("a directory");
    let shot = |name: &str| dir.join(name).to_str().expect("UTF-8").to_owned();
    // The first button is at the top left under the status bar, the second under it.
    let steps = json!([
        {"screenshot": shot("start.png")},
        {"tap": {"x": 30, "y": 72}},
        {"screenshot": shot("counted.png")},
        {"tap": {"x": 30, "y": 120}},
        {"screenshot": shot("more.png")},
        {"tap": {"x": 30, "y": 72}},
        {"screenshot": shot("back.png")},
        {"screenshot": true},
        {"tap": {"x": 400, "y": 800}},
    ]);
    let out = api(&mut Session::default(), "prototype_run", &json!({"spec": spec, "steps": steps})).expect("ran");
    let steps = out["steps"].as_array().expect("steps");
    // A run stops at the step that fails, so the count comes first, and the answer with that step's error is printed (#6303).
    assert!(steps.len() == 9 && steps[..8].iter().all(|s| s["ok"] == true), "{out:#}");
    assert!(steps[8]["error"].as_str().is_some_and(|e| e.contains("nothing under the tap")), "{out:#}");
    assert_eq!(out["screen"]["state"]["count"], 1);
    assert_eq!(out["screen"]["stacks"]["nav"], json!(["home"]));
    assert!(out["browser"].as_str().is_some_and(|b| !b.is_empty()), "{out:#}");
    let [start, counted, more, back] = ["start.png", "counted.png", "more.png", "back.png"].map(|n| png(&dir.join(n)));
    assert_eq!((start.0, start.1), (411, 923), "a Pixel 9's screen at one pixel a point");
    assert_ne!(start.2, counted.2, "the count is drawn");
    assert_ne!(counted.2, more.2, "the pushed screen is drawn");
    assert_ne!(more.2, back.2);
    assert!(steps[7]["screenshot"]["png"].as_str().is_some_and(|p| p.len() > 100), "without a path it comes back");
    std::fs::remove_dir_all(dir).ok();
}
