#![allow(clippy::unwrap_used)]

use serde_json::{Value, json};

use super::Direction::{Down, Left, Right, Up};
use super::*;

fn node(key: &str, x: i32, y: i32, w: i32, h: i32, focusable: bool) -> Value {
    json!({"key": key, "id": key, "role": "button", "bounds": {"x": x, "y": y, "width": w, "height": h},
        "focusable": focusable, "enabled": true, "children": []})
}

fn frame(nodes: Vec<Value>, focus: &str) -> ObserveFrame {
    let v = json!({
        "wire": 1, "frame": "observe", "platform": "android", "epoch": "e", "seq": 1,
        "device_uptime_ms": 0, "source": "test", "read_ms": 0, "displays": [],
        "focus": {"window": 1, "node": focus},
        "windows": [{"id": 1, "kind": "app", "bounds": {"x": 0, "y": 0, "width": 1000, "height": 1000},
            "display": 0, "layer": 0, "active": true, "focused": true, "pip": false, "hash": "h",
            "root": {"key": "root", "id": "root", "role": "group", "children": nodes}}]
    });
    ObserveFrame::from_value(&v).unwrap()
}

fn id(key: &str) -> NodeId {
    NodeId { window: 1, key: key.to_string() }
}

/// A 3-row, 4-column grid of 100-pixel cells: `r<row>c<col>`.
fn grid(focus: &str) -> ObserveFrame {
    let cells = (0..3).flat_map(|r| (0..4).map(move |c| node(&format!("r{r}c{c}"), c * 100, r * 100, 90, 90, true))).collect();
    frame(cells, focus)
}

#[test]
fn grid_plans_are_shortest() {
    let f = grid("r0c0");
    assert_eq!(plan(&f, &id("r0c0")).unwrap(), vec![]);
    assert_eq!(plan(&f, &id("r0c3")).unwrap(), vec![Right, Right, Right]);
    assert_eq!(plan(&f, &id("r2c0")).unwrap(), vec![Down, Down]);
    let p = plan(&f, &id("r2c3")).unwrap();
    assert_eq!(p.len(), 5);
    assert_eq!(p.iter().filter(|d| **d == Down).count(), 2);
    assert_eq!(plan(&grid("r2c3"), &id("r0c0")).unwrap().len(), 5);
    assert_eq!(plan(&grid("r1c2"), &id("r1c1")).unwrap(), vec![Left]);
}

#[test]
fn next_follows_the_grid_and_stops_at_edges() {
    let f = grid("r1c1");
    assert_eq!(next(&f, &id("r1c1"), Up), Some(id("r0c1")));
    assert_eq!(next(&f, &id("r1c1"), Down), Some(id("r2c1")));
    assert_eq!(next(&f, &id("r1c1"), Left), Some(id("r1c0")));
    assert_eq!(next(&f, &id("r1c1"), Right), Some(id("r1c2")));
    assert_eq!(next(&f, &id("r0c0"), Up), None);
    assert_eq!(next(&f, &id("r0c3"), Right), None);
}

#[test]
fn an_unfocusable_target_is_refused() {
    let mut nodes: Vec<Value> = (0..3).map(|i| node(&format!("a{i}"), 0, i * 100, 90, 90, true)).collect();
    nodes.push(node("label", 200, 0, 90, 90, false));
    let mut disabled = node("off", 200, 100, 90, 90, true);
    disabled["enabled"] = json!(false);
    nodes.push(disabled);
    let f = frame(nodes, "a0");
    assert_eq!(plan(&f, &id("label")), Err(PlanError::NotFocusable { target: id("label") }));
    assert_eq!(plan(&f, &id("off")), Err(PlanError::NotFocusable { target: id("off") }));
    assert_eq!(plan(&f, &id("missing")), Err(PlanError::UnknownTarget { target: id("missing") }));
}

#[test]
fn no_focus_has_no_plan() {
    let f = frame(vec![node("a", 0, 0, 90, 90, true)], "a");
    let mut v = serde_json::to_value(&f).unwrap();
    v["focus"] = Value::Null;
    let f = ObserveFrame::from_value(&v).unwrap();
    assert_eq!(plan(&f, &id("a")), Err(PlanError::NoFocus));
}

#[test]
fn a_cap_overrun_is_unreachable_with_the_closest_node() {
    let nodes = (0..10).map(|i| node(&format!("n{i}"), 0, i * 100, 90, 90, true)).collect();
    let f = frame(nodes, "n0");
    assert_eq!(plan_with(&f, &id("n9"), &Options { max_presses: 9 }).unwrap().len(), 9);
    let err = plan_with(&f, &id("n9"), &Options { max_presses: 3 }).unwrap_err();
    assert_eq!(err, PlanError::Unreachable { closest: id("n3"), presses: vec![Down, Down, Down] });
}

#[test]
fn a_shadowed_node_is_unreachable_whatever_the_cap() {
    // Two nodes with one rectangle: the search always picks the first, so no press lands on the twin.
    let nodes = vec![node("a", 0, 0, 100, 100, true), node("first", 0, 200, 100, 100, true), node("twin", 0, 200, 100, 100, true)];
    let f = frame(nodes, "a");
    assert_eq!(plan(&f, &id("first")).unwrap(), vec![Down]);
    assert_eq!(plan(&f, &id("twin")), Err(PlanError::Unreachable { closest: id("first"), presses: vec![Down] }));
}

#[test]
fn rows_do_not_wrap_and_a_ragged_row_picks_by_beam_overlap() {
    // Row one: two cells. Row two: one wide cell under both, one cell far right.
    let f = frame(
        vec![
            node("a", 0, 0, 100, 100, true),
            node("b", 120, 0, 100, 100, true),
            node("wide", 0, 150, 240, 100, true),
            node("far", 400, 150, 100, 100, true),
        ],
        "b",
    );
    // No wrap: right at the end of the last column finds nothing, though a row sits below.
    assert_eq!(next(&f, &id("far"), Right), None);
    assert_eq!(next(&f, &id("far"), Left), Some(id("wide")));
    // Right from b: nothing shares its row to the right, so FocusFinder takes the one candidate beyond it.
    assert_eq!(next(&f, &id("b"), Right), Some(id("far")));
    // Down from b: `wide` overlaps b's beam, `far` doesn't, so `wide` wins though `far` is nearer in x.
    assert_eq!(next(&f, &id("b"), Down), Some(id("wide")));
    // Right from `wide` is `far`; the shortest plan skips the row below.
    assert_eq!(next(&f, &id("wide"), Right), Some(id("far")));
    assert_eq!(plan(&f, &id("far")).unwrap(), vec![Right]);
    assert_eq!(plan(&f, &id("wide")).unwrap(), vec![Down]);
    assert_eq!(plan(&f, &id("a")).unwrap(), vec![Left]);
}

#[test]
fn a_one_dimensional_list_uses_only_up_and_down() {
    let nodes = (0..6).map(|i| node(&format!("row{i}"), 0, i * 80, 300, 70, true)).collect();
    let f = frame(nodes, "row1");
    assert_eq!(plan(&f, &id("row4")).unwrap(), vec![Down, Down, Down]);
    assert_eq!(plan(&f, &id("row0")).unwrap(), vec![Up]);
    assert_eq!(next(&f, &id("row1"), Left), None);
    assert_eq!(next(&f, &id("row1"), Right), None);
}

#[test]
fn confirm_checks_who_holds_focus() {
    let f = grid("r1c1");
    assert!(confirm(&f, &id("r1c1")));
    assert!(!confirm(&f, &id("r1c2")));
}

#[test]
fn focus_falls_back_to_the_node_marked_focused() {
    let nodes = vec![node("a", 0, 0, 90, 90, true), node("b", 100, 0, 90, 90, true)];
    let mut v = serde_json::to_value(frame(nodes, "a")).unwrap();
    v["focus"] = Value::Null;
    v["windows"][0]["root"]["children"][1]["focused"] = json!(true);
    let f = ObserveFrame::from_value(&v).unwrap();
    assert_eq!(focused(&f), Some(id("b")));
    assert_eq!(plan(&f, &id("a")).unwrap(), vec![Left]);
}
