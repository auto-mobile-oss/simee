#![allow(clippy::unwrap_used)]

use serde_json::json;

use super::*;

fn golden_capabilities() -> Value {
    let text = include_str!("../../../testdata/sdk/msg-hello.jsonl");
    serde_json::from_str::<Value>(text.trim_end()).unwrap()["capabilities"].clone()
}

#[test]
fn the_golden_hello_declares_observation() {
    assert_eq!(declared(&golden_capabilities()), ["observation"]);
    assert!(declared(&json!({})).is_empty());
    assert!(declared(&json!({"capabilities": "x"})).is_empty());
}

#[test]
fn a_kind_every_sdk_answers_needs_no_capability() {
    let caps = golden_capabilities();
    for kind in ["capabilities", "screen_identity"] {
        assert_eq!(plan(kind, &json!({}), &caps, None).unwrap().kind.as_str(), kind);
    }
    assert!(plan("screen_identity", &json!({}), &json!({}), None).is_ok());
}

#[test]
fn a_kind_the_app_does_not_declare_is_refused_with_what_it_does() {
    let caps = golden_capabilities();
    let e = plan("trigger", &json!({"trigger": "biometric.success"}), &caps, None).unwrap_err();
    assert_eq!(e.code(), "capability_missing");
    assert_eq!(e.to_string(), "capability_missing: the app doesn't declare `trigger`, which `trigger` needs (it declares: observation)");
    let e = plan("trigger", &json!({"trigger": "x"}), &json!({}), None).unwrap_err();
    assert!(e.to_string().ends_with("(it declares: none)"), "{e}");
    assert!(plan("observation.snapshot", &json!({}), &caps, None).is_ok());
    assert!(plan("observation.action", &json!({"action": "refresh"}), &caps, None).is_ok());
}

#[test]
fn an_app_defined_kind_is_its_own_capability() {
    let caps = json!({"capabilities": [{"id": "checkout.fill", "version": 1}]});
    assert!(plan("checkout.fill", &json!({"x": 1}), &caps, None).is_ok());
    assert_eq!(plan("checkout.other", &json!({}), &caps, None).unwrap_err().code(), "capability_missing");
}

#[test]
fn a_bad_payload_or_kind_is_refused_naming_the_field_before_the_capability() {
    let e = plan("trigger", &json!({}), &json!({}), None).unwrap_err();
    assert_eq!(e.code(), "invalid_payload");
    assert!(e.to_string().contains("`trigger`"), "{e}");
    let e = plan("webview.action", &json!({"webview": "w"}), &json!({}), None).unwrap_err();
    assert!(e.to_string().contains("`action`"), "{e}");
    assert_eq!(plan("trigger", &json!("x"), &json!({}), None).unwrap_err().code(), "invalid_payload");
    assert_eq!(plan("storage.read", &json!({}), &json!({}), None).unwrap_err().code(), "invalid_payload");
    assert_eq!(plan("Bad Kind", &json!({}), &json!({}), None).unwrap_err().code(), "invalid_payload");
}

#[test]
fn the_deadline_defaults_to_ten_seconds_and_is_capped_at_the_channels_limit() {
    let caps = json!({});
    assert_eq!(plan("screen_identity", &json!({}), &caps, None).unwrap().deadline_ms, 10_000);
    assert_eq!(plan("screen_identity", &json!({}), &caps, Some(250)).unwrap().deadline_ms, 250);
    assert_eq!(plan("screen_identity", &json!({}), &caps, Some(600_000)).unwrap().deadline_ms, MAX_DEADLINE_MS);
    assert_eq!(plan("screen_identity", &json!({}), &caps, Some(0)).unwrap_err().code(), "invalid_payload");
}
