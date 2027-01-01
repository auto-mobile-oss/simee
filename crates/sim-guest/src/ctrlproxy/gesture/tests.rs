#![allow(clippy::unwrap_used)]
use std::time::Duration;

use serde_json::Value;

use super::*;
use sim_core::geometry::Size;
use sim_core::multitouch::plan_drag_and_drop;

/// The JSON type of a value, so `100` and `100.0` (both numbers) agree.
fn class(v: &Value) -> &'static str {
    match v {
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Bool(_) => "bool",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
        Value::Null => "null",
    }
}

fn shape(v: &Value) -> Vec<(String, &'static str)> {
    let mut s: Vec<_> = v.as_object().unwrap().iter().filter(|(k, _)| *k != "requestId").map(|(k, v)| (k.clone(), class(v))).collect();
    s.sort();
    s
}

/// The `payloads.json` entry `id` (its `requestId`), from AutoMobile's Kotlin tests.
fn payload(id: &str) -> Value {
    let text = std::fs::read_to_string(format!("{}/testdata/ctrlproxy/payloads.json", env!("CARGO_MANIFEST_DIR"))).unwrap();
    let all: Vec<Value> = serde_json::from_str(&text).unwrap();
    all.into_iter().map(|p| p["json"].clone()).find(|j| j["requestId"] == id).unwrap_or_else(|| panic!("no payload {id}"))
}

/// Same field names, same types; the request's id is normalized away.
fn same_shape(r: &Request, id: &str) {
    let sent: Value = serde_json::from_str(&r.clone().with_id(id).encode()).unwrap();
    assert_eq!(shape(&sent), shape(&payload(id)), "{}", r.kind);
}

const P: fn(f64, f64) -> Point = Point::new;

#[test]
fn single_requests_match_the_kotlin_payloads() {
    same_shape(&tap(P(100.0, 200.0), false).unwrap(), "tap-1");
    same_shape(&tap(P(100.0, 200.0), true).unwrap(), "double");
    same_shape(&swipe(P(0.0, 100.0), P(0.0, 500.0), 400).unwrap(), "swipe-1");
    same_shape(&two_finger_swipe(P(0.5, 0.25), P(10.75, 20.125), 300, 50.0).unwrap(), "tfs-frac");
    same_shape(&drag(P(50.0, 50.0), P(150.0, 150.0), 800, 500).unwrap(), "drag-1");
    let pinch_plan = Pinch {
        center: P(540.0, 960.0),
        distance_start: 100.0,
        distance_end: 300.0,
        rotation_degrees: 45.0,
        duration: Duration::from_millis(500),
    };
    let req = pinch(&pinch_plan).unwrap();
    same_shape(&req, "pinch-1");
    assert_eq!(req.fields["duration"], 500);
}

#[test]
fn values_reach_the_fields() {
    let r = swipe(P(1.5, 2.0), P(3.0, 4.25), 250).unwrap();
    assert_eq!(r.kind, "request_swipe");
    assert_eq!((r.fields["x1"].as_f64(), r.fields["y2"].as_f64(), r.fields["duration"].as_u64()), (Some(1.5), Some(4.25), Some(250)));
    assert!(!tap(P(1.0, 2.0), false).unwrap().fields.contains_key("doubleTap"));
}

#[test]
fn drag_and_drop_sends_the_planned_phases() {
    let screen = Size::new(1080.0, 2400.0);
    let req = DragAndDropRequest {
        from: P(100.0, 200.0),
        to: P(500.0, 900.0),
        hold_ms: Some(700),
        duration_ms: Some(400),
        release_hold_ms: None,
    };
    let plan = plan_drag_and_drop(&req, screen).unwrap();
    let r = drag_and_drop(&req, &plan).unwrap();
    assert_eq!(r.kind, "request_drag");
    assert_eq!((r.fields["holdTime"].as_u64(), r.fields["duration"].as_u64()), (Some(700), Some(400)));
    assert_eq!((r.fields["x2"].as_f64(), r.fields["y2"].as_f64()), (Some(500.0), Some(900.0)));
}

#[test]
fn a_drag_path_of_n_points_is_one_start_n_minus_2_moves_and_one_end() {
    // `payloads.json` has no gesture start, move or end: `Request::new` checks them against `spec.rs`.
    for n in 2..8usize {
        let points: Vec<Point> = (0..n).map(|i| P(i as f64 * 10.0, 5.0)).collect();
        let reqs = drag_path("g-1", &points).unwrap();
        let kinds: Vec<&str> = reqs.iter().map(|r| r.kind).collect();
        assert_eq!(kinds.iter().filter(|k| **k == "request_gesture_start").count(), 1);
        assert_eq!(kinds.iter().filter(|k| **k == "request_gesture_move").count(), n - 2);
        assert_eq!(kinds.first(), Some(&"request_gesture_start"));
        assert_eq!(kinds.last(), Some(&"request_gesture_end"));
        assert!(reqs.iter().all(|r| r.fields["gestureId"] == "g-1"));
        for (r, p) in reqs.iter().zip(&points) {
            assert_eq!((r.fields["x"].as_f64(), r.fields["y"].as_f64()), (Some(p.x), Some(p.y)));
        }
    }
}

#[test]
fn a_drag_path_needs_two_points() {
    assert_eq!(drag_path("g", &[P(1.0, 1.0)]), Err(GestureError::TooFewPoints(1)));
    assert_eq!(drag_path("g", &[]), Err(GestureError::TooFewPoints(0)));
}

#[test]
fn three_to_five_fingers_are_not_available() {
    for fingers in 3..=5 {
        assert_eq!(
            multi_touch_unavailable(fingers).to_string(),
            format!("a {fingers}-finger multi_touch is not available through CtrlProxy")
        );
    }
}
