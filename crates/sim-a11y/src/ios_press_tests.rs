use serde_json::{Value, json};

use super::*;

/// A node of a frame; its key is its label, or its role.
fn node(role: &str, label: &str, b: [i32; 4], children: Vec<Value>) -> Value {
    json!({
        "key": if label.is_empty() { role } else { label }, "id": "0", "role": role, "label": (!label.is_empty()).then_some(label),
        "order": 0, "actions": [], "native": {}, "children": children,
        "bounds": {"x": b[0], "y": b[1], "width": b[2], "height": b[3]},
    })
}

fn window(id: i64, kind: &str, b: [i32; 4], root: Value) -> Value {
    json!({"id": id, "kind": kind, "pid": id, "bounds": {"x": b[0], "y": b[1], "width": b[2], "height": b[3]}, "display": 0,
           "layer": 0, "active": kind == "app", "focused": kind == "app", "pip": false, "hash": "h", "root": root})
}

fn frame(windows: Vec<Value>) -> ObserveFrame {
    ObserveFrame::from_value(&json!({
        "wire": 1, "frame": "observe", "platform": "ios", "epoch": "e", "seq": 1, "device_uptime_ms": 1,
        "source": "axserver", "read_ms": 1,
        "displays": [{"id": 0, "width": 400, "height": 800, "scale": 2.0, "rotation": 0}], "windows": windows,
    }))
    .expect("frame")
}

const FULL: [i32; 4] = [0, 0, 400, 800];

fn screen(children: Vec<Value>) -> Value {
    window(1, "app", FULL, node("application", "", FULL, children))
}

#[test]
fn a_clear_node_is_pressed_at_its_center() {
    let f = frame(vec![screen(vec![node("button", "OK", [100, 300, 100, 40], vec![])])]);
    assert_eq!(press_point(&f, 1, "OK"), Ok((150, 320)));
}

#[test]
fn a_row_half_out_of_its_list_is_pressed_in_the_part_that_shows() {
    let list = |y: i32| node("list", "", [0, 200, 400, 300], vec![node("button", "Row", [0, y, 400, 100], vec![])]);
    let f = frame(vec![screen(vec![node("button", "Header", [0, 100, 400, 100], vec![]), list(120)])]);
    let (_, y) = press_point(&f, 1, "Row").expect("a point");
    assert!((200..220).contains(&y), "in the list, not on the header above it: {y}");
    // Scrolled out of the list, no part of it shows.
    let f = frame(vec![screen(vec![list(50)])]);
    assert!(press_point(&f, 1, "Row").expect_err("hidden").contains("no box on the screen"));
}

#[test]
fn a_node_under_the_keyboard_is_refused_or_pressed_above_it() {
    let keys = || {
        let b = [0, 500, 400, 300];
        window(2, "keyboard", b, node("group", "", b, vec![node("button", "q", [0, 500, 400, 200], vec![])]))
    };
    let under = frame(vec![keys(), screen(vec![node("button", "Save", [100, 600, 100, 40], vec![])])]);
    let why = press_point(&under, 1, "Save").expect_err("covered");
    assert!(why.contains('q'), "names the key: {why}");
    let half = frame(vec![keys(), screen(vec![node("button", "Save", [100, 440, 100, 100], vec![])])]);
    let (_, y) = press_point(&half, 1, "Save").expect("a point");
    assert!((440..500).contains(&y), "{y}");
}

#[test]
fn a_node_under_an_alert_is_refused() {
    let b = [50, 300, 300, 200];
    let alert = window(3, "alert", b, node("group", "", b, vec![node("text", "Delete?", [60, 310, 280, 40], vec![])]));
    let f = frame(vec![alert, screen(vec![node("button", "Save", [100, 350, 100, 40], vec![])])]);
    assert!(press_point(&f, 1, "Save").expect_err("covered").contains("Delete?"));
}

#[test]
fn a_node_or_window_that_left_the_frame_says_so() {
    let f = frame(vec![screen(vec![])]);
    assert!(press_point(&f, 1, "Gone").expect_err("no node").contains("observe again"));
    assert!(press_point(&f, 9, "Gone").expect_err("no window").contains("observe again"));
}
