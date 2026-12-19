use serde_json::{Value, json};

use super::*;

/// Recorded API 36 reads (720x1280): `[1]` a permission dialog, `[2]` Gboard over Settings.
const RECORDED: &str = include_str!("../testdata/a11y-observe-android-api36.jsonl");

const APP: i64 = 22;
const KEYBOARD: i64 = 15;
/// The app window's full-height content node (0, 48, 720x1184) and its navigation bar (0, 1232, 720x48).
const CONTENT: &str = "ffffffff00000060";
const NAV_BAR: &str = "ffffffff00000047";

fn read(i: usize) -> Value {
    serde_json::from_str(RECORDED.lines().nth(i).expect("a frame")).expect("json")
}

fn typed(v: &Value) -> ObserveFrame {
    ObserveFrame::from_value(v).expect("an observe frame")
}

/// Sets the bounds of node `key` in the window `window`.
fn place(frame: &mut Value, window: i64, key: &str, (x, y, wd, h): (i64, i64, i64, i64)) {
    fn go(n: &mut Value, key: &str, b: Value) {
        if n["key"] == key {
            n["bounds"] = b.clone();
        }
        for c in n["children"].as_array_mut().into_iter().flatten() {
            go(c, key, b.clone());
        }
    }
    let w = frame["windows"].as_array_mut().expect("windows").iter_mut().find(|w| w["id"] == window).expect("window");
    go(&mut w["root"], key, json!({"x": x, "y": y, "width": wd, "height": h}));
}

#[test]
fn a_node_clear_of_everything_taps_its_center() {
    let f = typed(&read(2));
    assert_eq!(press_point(&f, APP, CONTENT), Ok((360, 640)));
}

#[test]
fn a_field_half_under_the_keyboard_taps_the_part_above_it() {
    let mut v = read(2);
    // 600..800 on a keyboard that starts at 674: its center (700) is a key.
    place(&mut v, APP, CONTENT, (0, 600, 720, 200));
    let (x, y) = press_point(&typed(&v), APP, CONTENT).expect("a point");
    assert_eq!((x, y), (360, 637), "the middle of the part above the keyboard");
    assert!(y < 674);
}

#[test]
fn a_node_wholly_under_the_keyboard_is_covered_by_it() {
    let err = press_point(&typed(&read(2)), APP, NAV_BAR).expect_err("covered");
    let Blocked::Covered(c) = &err else { panic!("{err:?}") };
    assert_eq!((c.window, c.kind.as_str()), (KEYBOARD, "keyboard"));
    let why = err.reason();
    assert!(why.contains("keyboard window 15") && why.contains("nothing was sent"), "{why}");
}

#[test]
fn a_dialog_over_a_button_moves_the_tap_off_the_dialog() {
    let mut v = read(2);
    // The permission dialog's window (18, 58, 684x1115) drawn over the app and the keyboard.
    let dialog = read(1)["windows"][0].clone();
    v["windows"].as_array_mut().expect("windows").insert(0, dialog);
    let (x, y) = press_point(&typed(&v), APP, CONTENT).expect("a strip beside the dialog");
    let on_dialog = (18..702).contains(&x) && (58..1173).contains(&y);
    assert!(!on_dialog && y < 674, "({x}, {y}) is on the dialog or the keyboard");
    // The same node with the dialog removed isn't moved.
    assert_eq!(press_point(&typed(&read(2)), APP, CONTENT), Ok((360, 640)));
}

#[test]
fn a_node_wholly_under_a_dialog_names_the_dialog() {
    let mut v = read(1);
    let app = read(2)["windows"][1].clone();
    v["windows"].as_array_mut().expect("windows").push(app);
    place(&mut v, APP, CONTENT, (100, 200, 200, 100));
    let err = press_point(&typed(&v), APP, CONTENT).expect_err("covered");
    let Blocked::Covered(c) = &err else { panic!("{err:?}") };
    assert_eq!((c.window, c.kind.as_str()), (27, "alert"));
}

#[test]
fn a_row_half_off_the_screen_taps_the_part_on_it() {
    let mut v = read(2);
    place(&mut v, APP, CONTENT, (-300, 100, 720, 100));
    assert_eq!(press_point(&typed(&v), APP, CONTENT), Ok((210, 150)));
    place(&mut v, APP, CONTENT, (900, 100, 720, 100));
    assert_eq!(press_point(&typed(&v), APP, CONTENT), Err(Blocked::OffScreen));
}

#[test]
fn an_overlay_window_covers_nothing_and_a_missing_node_is_gone() {
    let mut v = read(2);
    let mut overlay = v["windows"][1].clone();
    overlay["id"] = json!(99);
    overlay["kind"] = json!("overlay");
    v["windows"].as_array_mut().expect("windows").insert(0, overlay);
    let f = typed(&v);
    assert_eq!(press_point(&f, APP, CONTENT), Ok((360, 640)));
    assert_eq!(press_point(&f, APP, "nope"), Err(Blocked::Gone));
    assert_eq!(press_point(&f, 1234, CONTENT), Err(Blocked::Gone));
}

#[test]
fn subtracting_a_cut_leaves_the_pieces_around_it() {
    let r = Bounds { x: 0, y: 0, width: 10, height: 10 };
    assert_eq!(subtract(r, Bounds { x: 20, y: 20, width: 5, height: 5 }), vec![r]);
    assert!(subtract(r, Bounds { x: -1, y: -1, width: 12, height: 12 }).is_empty());
    let pieces = subtract(r, Bounds { x: 4, y: 4, width: 2, height: 2 });
    assert_eq!(pieces.iter().map(|b| b.width * b.height).sum::<i32>(), 96);
}

/// Window `w` of `v` as a copy with another id, kind and box (its root node keeps the box too).
fn window_like(v: &Value, w: usize, id: i64, kind: &str, b: (i64, i64, i64, i64)) -> Value {
    let mut c = v["windows"][w].clone();
    let bounds = json!({"x": b.0, "y": b.1, "width": b.2, "height": b.3});
    c["id"] = json!(id);
    c["kind"] = json!(kind);
    c["bounds"] = bounds.clone();
    c["root"]["bounds"] = bounds;
    c["root"]["children"] = json!([]);
    c
}

#[test]
fn system_bars_and_the_status_bar_let_a_tap_through() {
    let mut v = read(2);
    for (id, kind) in [(40, "system"), (41, "status_bar")] {
        let bar = window_like(&v, 1, id, kind, (0, 600, 720, 100));
        v["windows"].as_array_mut().expect("windows").insert(1, bar);
    }
    place(&mut v, APP, CONTENT, (0, 580, 720, 120));
    assert_eq!(press_point(&typed(&v), APP, CONTENT), Ok((360, 640)));
}

#[test]
fn the_empty_part_of_an_app_window_lets_a_tap_through_but_its_nodes_cover() {
    let mut v = read(2);
    // A full-screen app window above, holding one 100x100 node at (0, 0).
    let mut top = window_like(&v, 1, 50, "app", (0, 0, 720, 1280));
    top["root"]["children"] = json!([]);
    top["root"]["bounds"] = json!({"x": 0, "y": 0, "width": 100, "height": 100});
    v["windows"].as_array_mut().expect("windows").insert(1, top);
    place(&mut v, APP, CONTENT, (0, 0, 720, 200));
    // The center (360, 100) is clear of the node, so the tap isn't moved.
    assert_eq!(press_point(&typed(&v), APP, CONTENT), Ok((360, 100)));
    place(&mut v, APP, CONTENT, (0, 0, 100, 100));
    assert!(matches!(press_point(&typed(&v), APP, CONTENT), Err(Blocked::Covered(c)) if c.window == 50));
}

#[test]
fn the_error_names_the_window_over_the_nodes_center() {
    let mut v = read(2);
    // The keyboard (674..1280) and a dialog (18, 58, 684x1115) both reach the node; the dialog is on top.
    let dialog = read(1)["windows"][0].clone();
    v["windows"].as_array_mut().expect("windows").insert(0, dialog);
    let err = press_point(&typed(&v), APP, NAV_BAR).expect_err("covered");
    let Blocked::Covered(c) = &err else { panic!("{err:?}") };
    assert_eq!(c.window, KEYBOARD, "the nav bar (1232..1280) lies below the dialog, so only the keyboard holds its center");
}
