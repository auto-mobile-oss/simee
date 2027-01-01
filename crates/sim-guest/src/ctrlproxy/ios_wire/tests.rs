#![allow(clippy::unwrap_used)]
use std::collections::BTreeSet;

use serde_json::{Value, json};

use super::*;
use crate::ctrlproxy::{Incoming, Kind};

fn snapshots() -> Vec<Value> {
    let text =
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../ondevice/test/fixtures/ios-ctrlproxy-request-snapshots.json"))
            .expect("ondevice/test/fixtures/ios-ctrlproxy-request-snapshots.json");
    serde_json::from_str::<Value>(&text).unwrap()["snapshots"].as_array().unwrap().clone()
}

fn runner() -> Value {
    serde_json::from_str(
        &std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../ondevice/test/fixtures/ios-contract/runner-responses.json"))
            .expect("ondevice/test/fixtures/ios-contract/runner-responses.json"),
    )
    .unwrap()
}

#[test]
fn every_snapshot_decodes_and_encodes_back_to_the_same_json() {
    let snaps = snapshots();
    assert_eq!(snaps.len(), 66);
    for s in &snaps {
        let wire = &s["wire"];
        let name = s["name"].as_str().unwrap();
        let req = decode_request(&wire.to_string()).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(req.kind, wire["type"].as_str().unwrap(), "{name}");
        // Two requests go out without an id; `correlated` says which.
        let id = request_spec(req.kind).unwrap().correlated.then_some("fixture-request-id");
        assert_eq!(req.request_id.as_deref(), id, "{name}");
        let back: Value = serde_json::from_str(&req.encode()).unwrap();
        assert_eq!(&back, wire, "{name}");
    }
}

#[test]
fn the_request_table_holds_the_runners_request_types_and_covers_every_snapshot() {
    assert_eq!(IOS_REQUESTS.len(), 66);
    let names: BTreeSet<_> = IOS_REQUESTS.iter().map(|s| s.name).collect();
    assert_eq!(names.len(), IOS_REQUESTS.len(), "a type twice");
    for s in snapshots() {
        let t = s["wire"]["type"].as_str().unwrap().to_owned();
        assert!(names.contains(t.as_str()), "{t} has a snapshot and no spec");
    }
    // The two the snapshots don't cover (`ResponseContractFixtureTests` and the Swift `RequestType`).
    for t in ["request_two_finger_swipe", "set_network_fault_rules"] {
        assert!(request_spec(t).is_some(), "{t}");
    }
    let uncorrelated: Vec<_> = IOS_REQUESTS.iter().filter(|s| !s.correlated).map(|s| s.name).collect();
    assert_eq!(uncorrelated, ["set_hierarchy_poll_interval", "set_network_mock_rules"]);
}

#[test]
fn an_unknown_request_type_is_refused() {
    assert_eq!(request("request_teleport", json!({})), Err(ProtocolError::UnknownRequest("request_teleport".into())));
    let wire = json!({"type": "request_teleport", "requestId": "r"}).to_string();
    assert_eq!(decode_request(&wire), Err(ProtocolError::UnknownRequest("request_teleport".into())));
    // Android's `request_hit_test` is not an iOS type.
    assert!(request("request_hit_test", json!({"x": 1, "y": 2})).is_err());
}

#[test]
fn a_missing_or_mistyped_required_field_is_refused() {
    assert_eq!(
        request("request_tap_coordinates", json!({"x": 1.5})),
        Err(ProtocolError::MissingField { message: "request_tap_coordinates".into(), field: "y" })
    );
    assert_eq!(
        request("request_tap_coordinates", json!({"x": "1", "y": 2})),
        Err(ProtocolError::WrongType { message: "request_tap_coordinates".into(), field: "x", want: Kind::Num })
    );
    // Sub-pixel coordinates are fine: the runner reads them as `Double`.
    let req = request("request_tap_coordinates", json!({"x": 12.5, "y": 25})).unwrap().with_id("r1");
    assert_eq!(decode_request(&req.encode()).unwrap(), req);
    assert!(matches!(decode_request("[]"), Err(ProtocolError::Malformed(_))));
    assert!(matches!(decode_request("{\"x\": 1}"), Err(ProtocolError::Malformed(_))));
}

#[test]
fn every_snapshot_carries_the_fields_its_spec_requires() {
    // The check `request` already ran; this one says which spec a snapshot is held to, so a table
    // that drops a requirement shows up as a changed list rather than a silent pass.
    for s in snapshots() {
        let spec = request_spec(s["wire"]["type"].as_str().unwrap()).unwrap();
        for (field, _) in spec.required {
            assert!(s["wire"].get(*field).is_some(), "{} lacks {field}", spec.name);
        }
    }
    let swipe = request_spec("request_swipe").unwrap();
    assert_eq!(swipe.required.iter().map(|r| r.0).collect::<Vec<_>>(), ["x1", "x2", "y1", "y2"]);
}

#[test]
fn every_response_parses_and_its_type_is_known() {
    let r = runner();
    let known: BTreeSet<&str> = r["responseTypes"].as_array().unwrap().iter().map(|t| t.as_str().unwrap()).collect();
    assert_eq!((r["responses"].as_array().unwrap().len(), known.len()), (75, 63));
    for t in &known {
        assert!(response_spec(t).is_some(), "{t} is a response type with no spec");
    }
    for entry in r["responses"].as_array().unwrap() {
        let name = entry["name"].as_str().unwrap();
        let wire = &entry["wire"];
        let kind = wire["type"].as_str().unwrap();
        assert!(known.contains(kind) || kind == "error", "{name}: `{kind}` is not a response type");
        let text = wire.to_string();
        check_response(&text).unwrap_or_else(|e| panic!("{name}: {e}"));
        match Incoming::parse(&text).unwrap() {
            Incoming::Message { kind: k, request_id, .. } => {
                assert_eq!((k.as_str(), request_id.as_deref()), (kind, Some("fixture-request-id")), "{name}");
            }
            Incoming::Error { request_id, .. } => assert_eq!((kind, request_id.as_deref()), ("error", Some("fixture-request-id"))),
            other => panic!("{name}: {other:?}"),
        }
    }
}

#[test]
fn a_response_missing_a_field_it_always_has_is_reported() {
    assert_eq!(
        check_response(r#"{"type":"swipe_result","requestId":"r"}"#),
        Err(ProtocolError::MissingField { message: "swipe_result".into(), field: "success" })
    );
    // A type this build doesn't know passes.
    assert_eq!(check_response(r#"{"type":"from_the_future"}"#), Ok(()));
}

#[test]
fn every_command_error_maps_to_a_known_code_with_its_retry_class() {
    let r = runner();
    let errors = r["commandErrors"].as_array().unwrap();
    assert_eq!(errors.len(), 11);
    assert_eq!(COMMAND_ERRORS.len(), 11);
    for e in errors {
        let name = e["name"].as_str().unwrap();
        let spec = classify(e["error"].as_str().unwrap(), e["errorCode"].as_str()).unwrap_or_else(|| panic!("{name} has no spec"));
        assert_eq!(spec.name, name);
        assert_eq!(spec.wire_code, e["errorCode"].as_str(), "{name}");
    }
    let class = |n: &str| COMMAND_ERRORS.iter().find(|e| e.name == n).unwrap().retry;
    assert_eq!(class("deadline_completed_late"), RetryClass::Never);
    assert!(!class("deadline_completed_late").is_retryable());
    assert_eq!(class("deadline_not_started"), RetryClass::Safe);
    assert!(class("deadline_not_started").is_retryable());
    assert!(!class("gesture_bound_exceeded").is_retryable());
    assert_eq!(class("hierarchy_capture_failed"), RetryClass::Safe);
    assert_eq!(class("focus_query_failed"), RetryClass::AfterObserve);
    assert_eq!(class("springboard_icon_drag"), RetryClass::Permanent);
}

#[test]
fn an_error_reply_in_the_fixture_is_classified_through_the_wire() {
    let r = runner();
    let mut seen = BTreeSet::new();
    for entry in r["responses"].as_array().unwrap() {
        let Some(name) = entry["name"].as_str().unwrap().strip_prefix("error_") else { continue };
        let f = failure(&entry["wire"].to_string()).unwrap_or_else(|| panic!("{name} is a failure"));
        match name {
            // `success: false` with no error text or code: nothing says it didn't run.
            "success_false_without_error" => assert_eq!((f.code, f.retry), (None, RetryClass::Never)),
            _ => {
                assert_eq!(f.code, Some(name), "{name}");
                seen.insert(name.to_owned());
            }
        }
    }
    assert_eq!(seen.len(), 11);
    let late =
        failure(&json!({"type":"x_result","success":false,"error":"late","errorCode":"deadline_completed_late"}).to_string()).unwrap();
    assert!(!late.retry.is_retryable());
}

#[test]
fn runner_busy_says_how_long_to_wait() {
    let r = runner();
    let busy = r["responses"].as_array().unwrap().iter().find(|e| e["name"] == "runner_busy").unwrap();
    let f = failure(&busy["wire"].to_string()).unwrap();
    assert_eq!((f.code, f.retry), (Some("runner_busy"), RetryClass::WaitForRunner));
    let b = f.busy.clone().unwrap();
    assert_eq!(
        (b.blocking_command_type.as_str(), b.blocking_elapsed_ms, b.blocking_deadline_remaining_ms),
        ("request_activate_accessibility_link", 35000, -5000)
    );
    // Past its own deadline: no reason to wait longer.
    assert_eq!(f.retry_after(), Some(Duration::ZERO));
    let wire = json!({"type":"error","success":false,"error":"runner_busy","blockingCommandType":"request_swipe","blockingElapsedMs":100,"blockingDeadlineRemainingMs":4900});
    assert_eq!(failure(&wire.to_string()).unwrap().retry_after(), Some(Duration::from_millis(4900)));
}

#[test]
fn a_reply_that_succeeded_is_no_failure() {
    assert_eq!(failure(r#"{"type":"swipe_result","success":true}"#), None);
    assert_eq!(failure("not json"), None);
    // A reply that says it failed with text this build doesn't know isn't retried.
    let f = failure(r#"{"type":"swipe_result","success":false,"error":"something new"}"#).unwrap();
    assert_eq!((f.code, f.retry), (None, RetryClass::Never));
}
