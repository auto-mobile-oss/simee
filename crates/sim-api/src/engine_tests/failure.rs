//! `simee-api-engine`'s `failure::tests`: they call through the table (#2633).

#![allow(clippy::unwrap_used)]
mod of_source {
    #![allow(unused_imports)]
    pub(super) use serde_json::{Value, json};
    pub(super) use sim_api_engine::failure::*;
}
use of_source::*;

fn failure(method: &str, p: Value, r: Value) -> Option<String> {
    mark(method, &p, r)["failure"].as_str().map(str::to_owned)
}

#[test]
fn wait_idle_fails_only_when_the_inputs_first_frame_never_came() {
    assert!(failure("wait_idle", json!({}), json!({"waited_ms": 300, "frames": 0, "first_frame_ms": null})).is_some());
    assert_eq!(failure("wait_idle", json!({}), json!({"waited_ms": 300, "frames": 2, "first_frame_ms": 40})), None);
    assert_eq!(failure("wait_idle", json!({}), json!({"waited_ms": 300, "frames": 2})), None);
}

#[test]
fn a_wait_that_didnt_match_fails_and_one_that_did_doesnt() {
    let p = json!({"bundle_id": "com.example", "state": "foreground"});
    let missed = failure("wait_for_app_state", p.clone(), json!({"state": "background", "matched": false, "waited_ms": 350}));
    assert_eq!(missed.as_deref(), Some("com.example wasn't foreground within 350 ms (it is background)"));
    assert_eq!(failure("wait_for_app_state", p, json!({"state": "foreground", "matched": true, "waited_ms": 90})), None);
    let missed =
        failure("wait_for", json!({}), json!({"for": "appear", "matched": false, "waited_ms": 400, "reason": "no element matches"}));
    assert_eq!(missed.as_deref(), Some("appear didn't come within 400 ms: no element matches"));
    assert_eq!(failure("wait_for", json!({}), json!({"for": "appear", "matched": true, "waited_ms": 4})), None);
    assert!(failure("audio_wait", json!({}), json!({"matched": false, "until": "tone", "waited_ms": 500})).is_some());
    assert_eq!(failure("audio_wait", json!({}), json!({"matched": true, "until": "tone", "waited_ms": 5})), None);
    assert!(failure("prototype", json!({}), json!({"id": "a", "event": null, "timed_out": true, "waited_ms": 9})).is_some());
    assert_eq!(failure("prototype", json!({}), json!({"id": "a", "event": {}, "timed_out": false, "waited_ms": 9})), None);
}

#[test]
fn a_plan_that_didnt_pass_fails_but_a_skipped_one_doesnt() {
    let failed = failure("plan_run", json!({}), json!({"status": "failed", "error": "step 2: no such element"}));
    assert_eq!(failed.as_deref(), Some("the plan failed: step 2: no such element"));
    assert!(failure("plan_run", json!({}), json!({"status": "canceled"})).is_some());
    assert_eq!(failure("plan_run", json!({}), json!({"status": "passed"})), None);
    assert_eq!(failure("plan_run", json!({}), json!({"status": "skipped", "error": "requires ios"})), None);
}

#[test]
fn a_compare_that_differs_fails() {
    assert!(failure("screenshot_compare", json!({}), json!({"same": false, "changed_pct": 4.2})).unwrap().contains("4.2%"));
    assert!(failure("screen_compare", json!({}), json!({"same": false, "reasons": ["a"]})).is_some());
    assert_eq!(failure("screenshot_compare", json!({}), json!({"same": true, "changed_pct": 0.0})), None);
}

#[test]
fn other_methods_and_lists_are_never_marked() {
    assert_eq!(failure("logs", json!({}), json!({"matched": false, "lines": []})), None);
    assert_eq!(mark("devices", &json!({}), json!([])), json!([]));
}

#[test]
fn a_method_s_own_failure_is_kept() {
    let r = mark("plan_run", &json!({}), json!({"status": "failed", "failure": "mine"}));
    assert_eq!(r["failure"], "mine");
}

#[test]
fn the_recording_note_is_off_unless_asked_and_names_the_running_take() {
    assert_eq!(hint_wanted(&json!({})), Ok(false));
    assert_eq!(hint_wanted(&json!({"recording_hint": true})), Ok(true));
    assert!(hint_wanted(&json!({"recording_hint": "yes"})).is_err());
    assert!(without_hint(&json!({"recording_hint": true, "device": "x"})).get(RECORDING_HINT).is_none());
    let status =
        json!({"takes": [{"id": "r1", "state": "finalizing", "t_ns": 1}, {"id": "r2", "state": "recording", "t_ns": 5_000_000_000u64}]});
    assert_eq!(note_recording(json!({"ok": 1}), &status)["recording"], json!({"id": "r2", "elapsed_ms": 5000}));
    assert_eq!(note_recording(json!({"ok": 1}), &json!({"takes": []})), json!({"ok": 1}));
}

#[test]
fn the_table_sets_it_on_a_real_call_and_a_bad_hint_is_refused() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/compare");
    let shot = |name: &str| dir.join(name).display().to_string();
    let mut s = crate::methods::Session::default();
    let call = |s: &mut crate::methods::Session, b: &str, extra: Value| {
        let mut p = json!({"a": shot("screen.png"), "b": shot(b)});
        p.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        crate::methods::call(s, "screenshot_compare", &p)
    };
    let same = call(&mut s, "screen.png", json!({})).expect("same");
    assert!(same.get("failure").is_none(), "{same}");
    let differs = call(&mut s, "moved_button.png", json!({"recording_hint": true})).expect("differs");
    assert!(differs["failure"].as_str().unwrap().starts_with("the images differ"), "{differs}");
    assert!(differs["same"] == json!(false) && differs.get("recording").is_none(), "existing fields stay: {differs}");
    assert!(call(&mut s, "screen.png", json!({"recording_hint": "yes"})).is_err());
}
