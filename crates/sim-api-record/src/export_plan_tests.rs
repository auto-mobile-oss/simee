//! `recording_export {format: "automobile_plan"}` (#1070) on a fixture recording.

#![allow(clippy::unwrap_used)]

use serde_json::{Value, json};

use super::read_tests::{Rig, event, ms, write_track};

fn export(rig: &Rig, id: &str, name: &str, extra: Value) -> Result<(Value, String), String> {
    let path = rig.rec.store.root().parent().unwrap().join(name);
    let mut p = json!({"id": id, "format": "automobile_plan", "path": path.to_str().unwrap()});
    p.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    let out = rig.call("recording_export", p)?;
    Ok((out, std::fs::read_to_string(&path).unwrap()))
}

fn fixture(rig: &Rig) -> String {
    let (id, dir) = rig.make();
    let mut marker = event(ms(50), "marker", json!({"label": "x"}));
    marker["track"] = json!("marker");
    write_track(
        &dir.join("events.jsonl"),
        &[
            marker,
            event(ms(100), "tap", json!({"x": 10, "y": 20})),
            event(ms(900), "type", json!({"text": "hunter2-s3cret"})),
            event(ms(1500), "key", json!({"usage": 0x28})),
            event(ms(2500), "tap", json!({"x": 30, "y": 40})),
        ],
    );
    id
}

#[test]
fn input_events_become_steps_with_typed_text_withheld_unless_revealed() {
    let rig = Rig::new();
    let id = fixture(&rig);
    let (out, text) = export(&rig, &id, "plan.yaml", json!({})).unwrap();
    assert_eq!((out["steps"].as_u64(), out["redacted"].as_bool()), (Some(4), Some(true)));
    assert!(out["warnings"][0].as_str().unwrap().starts_with("redacted_text"), "{out}");
    assert!(!text.contains("hunter2") && text.contains("${TYPED_TEXT_1}") && text.contains("${KEY_2}"), "{text}");
    assert!(text.contains("tool: tapAt") && !text.contains("marker"), "{text}");
    let (out, text) = export(&rig, &id, "plan-raw.yaml", json!({"reveal": true})).unwrap();
    assert_eq!(out["warnings"], json!([]));
    assert!(text.contains("hunter2-s3cret") && text.contains(r#"key: "enter""#), "{text}");
}

#[test]
fn a_range_keeps_the_steps_inside_it_and_an_empty_one_is_refused() {
    let rig = Rig::new();
    let id = fixture(&rig);
    let (out, text) = export(&rig, &id, "r.yaml", json!({"range": {"from_ns": ms(2000)}})).unwrap();
    assert_eq!(out["steps"], 1);
    assert!(text.contains("Tap at 30, 40") && !text.contains("Tap at 10, 20"), "{text}");
    let err = export(&rig, &id, "e.yaml", json!({"range": {"from_ns": ms(9000)}})).unwrap_err();
    assert!(err.contains("no taps, swipes"), "{err}");
    let (bare, _) = rig.make();
    assert!(export(&rig, &bare, "b.yaml", json!({})).unwrap_err().contains("no taps, swipes"));
}

/// A launch on the app track is the plan's first step (#4189): a replay starts in the app.
#[test]
fn an_app_launch_is_a_step() {
    let rig = Rig::new();
    let (id, dir) = rig.make();
    let mut launch = event(ms(10), "launch", json!({"device": "pixel", "bundle_id": "com.example"}));
    launch["track"] = json!("app");
    let mut install = event(ms(5), "install", json!({"path": "/x.apk"}));
    install["track"] = json!("app");
    write_track(&dir.join("events.jsonl"), &[install, launch, event(ms(100), "tap", json!({"x": 10, "y": 20}))]);
    let (out, text) = export(&rig, &id, "launch.yaml", json!({})).unwrap();
    assert_eq!(out["steps"], 2, "{out}");
    let launch_at = text.find("tool: launchApp").unwrap();
    assert!(launch_at < text.find("tool: tapAt").unwrap() && text.contains(r#"appId: "com.example""#), "{text}");
}
