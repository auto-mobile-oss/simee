#![allow(clippy::unwrap_used)]
use serde_json::{Value, json};

use super::*;

fn contract() -> Value {
    let path = format!("{}/../../ondevice/test/fixtures/ime-commit-contract.json", env!("CARGO_MANIFEST_DIR"));
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn payload(kind: &str, pick: impl Fn(&Value) -> bool) -> Value {
    let path = format!("{}/testdata/ctrlproxy/payloads.json", env!("CARGO_MANIFEST_DIR"));
    let all: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    all.as_array().unwrap().iter().map(|p| &p["json"]).find(|j| j["type"] == kind && pick(j)).unwrap().clone()
}

fn encoded(r: &Request) -> Value {
    serde_json::from_str(&r.encode()).unwrap()
}

#[test]
fn constants_match_the_contract() {
    let h = &contract()["host"];
    assert_eq!(
        (h["baseMs"].as_u64(), h["perSegmentMs"].as_u64(), h["perCharMs"].as_u64(), h["capMs"].as_u64()),
        (Some(BASE_MS), Some(PER_SEGMENT_MS), Some(PER_CHAR_MS), Some(CAP_MS))
    );
}

#[test]
fn segments_follow_every_contract_case() {
    for c in contract()["segmentCases"].as_array().unwrap() {
        let text = c["text"].as_str().unwrap();
        assert_eq!(segment_count(text) as u64, c["segments"].as_u64().unwrap(), "{text:?}");
    }
}

#[test]
fn timeouts_follow_every_contract_case() {
    let cases = contract()["timeoutCases"].as_array().unwrap().clone();
    assert!(cases.len() >= 17);
    for c in cases {
        let text = c["text"].as_str().unwrap();
        assert_eq!(timeout_ms(text), c["hostTimeoutMs"].as_u64().unwrap(), "{text:?}");
    }
}

#[test]
fn a_long_text_is_capped() {
    assert_eq!(timeout_ms(&"x".repeat(10_000)), CAP_MS);
}

#[test]
fn timeout_counts_utf16_units() {
    // One emoji is two units, one grapheme.
    assert_eq!(timeout_ms("😀"), BASE_MS + 2 * PER_CHAR_MS);
}

#[test]
fn commit_carries_the_deadline_and_clears_a_field() {
    let r = commit_text("long text", Delivery::Type).unwrap();
    assert_eq!(encoded(&r), json!({"type": "request_commit_text", "text": "long text", "timeoutMs": timeout_ms("long text")}));
    let r = commit_text("", Delivery::ClearField).unwrap().with_id("clear-1");
    assert_eq!(
        encoded(&r),
        json!({"type": "request_commit_text", "requestId": "clear-1", "text": "", "timeoutMs": 10_000, "delivery": "clearField"})
    );
    let clear = payload("request_commit_text", |j| j["delivery"] == "clearField");
    assert_eq!(clear["delivery"], encoded(&r)["delivery"]);
}

#[test]
fn insert_with_preceding_state_matches_the_payload() {
    let opts = InsertOptions {
        preceding_state: Some(PrecedingState { text: "éx".into(), selection_start: 2, selection_end: 2 }),
        ..Default::default()
    };
    let r = insert_text("😀", &opts).unwrap();
    assert_eq!(encoded(&r), payload("request_insert_text", |j| j.get("precedingState").is_some()));
}

#[test]
fn insert_options_match_the_payloads() {
    let r = insert_text("t", &InsertOptions { expected_suffix: Some("ab".into()), ..Default::default() }).unwrap().with_id("id");
    assert_eq!(encoded(&r), payload("request_insert_text", |j| j.get("expectedSuffix").is_some()));
    let r = insert_text("t", &InsertOptions { accepts_caret_not_placed: true, ..Default::default() }).unwrap();
    assert_eq!(encoded(&r), payload("request_insert_text", |j| j.get("acceptsCaretNotPlaced").is_some()));
    let r = insert_text("Hello World", &InsertOptions::default()).unwrap().with_id("insert-1");
    assert_eq!(encoded(&r), payload("request_insert_text", |j| j["requestId"] == "insert-1"));
}

#[test]
fn keyboard_profile_requests() {
    let r = list_keyboard_profiles(&[1]).unwrap().with_id("profiles-1");
    assert_eq!(encoded(&r), payload("request_list_keyboard_profiles", |_| true));
    // No payloads.json entry for the setter: checked against its spec row (`profileId`).
    assert_eq!(encoded(&set_keyboard_profile("p1").unwrap()), json!({"type": "request_set_keyboard_profile", "profileId": "p1"}));
}
