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

/// #4503: a node the keyboard covers below and a dialog covers above is refused naming the window
/// over its center, and the reason doesn't claim that window covers all of it.
#[test]
fn a_node_covered_by_a_dialog_and_the_keyboard_says_which_window_not_how_much() {
    let mut v = read(2);
    // The permission dialog's window, cut to 0..680 (the keyboard starts at 674), drawn over the app and the keyboard.
    let mut dialog = read(1)["windows"][0].clone();
    dialog["bounds"] = json!({"x": 0, "y": 0, "width": 720, "height": 680});
    fn set(n: &mut Value, b: Value) {
        n["bounds"] = b.clone();
        for c in n["children"].as_array_mut().into_iter().flatten() {
            if c["bounds"]["width"] == 684 {
                set(c, b.clone());
            }
        }
    }
    set(&mut dialog["root"], json!({"x": 0, "y": 0, "width": 720, "height": 680}));
    v["windows"].as_array_mut().expect("windows").insert(0, dialog);
    place(&mut v, APP, CONTENT, (100, 600, 200, 200));
    let err = press_point(&typed(&v), APP, CONTENT).expect_err("covered");
    let Blocked::Covered(c) = &err else { panic!("{err:?}") };
    assert_eq!((c.window, c.kind.as_str()), (KEYBOARD, "keyboard"), "the window over the node's center");
    let why = err.reason();
    assert!(why.contains("covered by the keyboard window 15") && why.contains("nothing was sent"), "{why}");
    assert!(!why.contains("all of it"), "the dialog covers the rest: {why}");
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

/// The insets of the recorded API 36 emulator (720x1280, `testdata/dumpsys-window-displays-nocutout-api36.txt`
/// in sim-core): a 48 px status bar, a 48 px bottom bar and no cutout. `tappable_bottom` is 0 on
/// gesture navigation, as recorded, and the bar's 48 px on three-button navigation.
fn with_insets(v: &mut Value, tappable_bottom: i64) {
    let edges = |top: i64, bottom: i64, left: i64, right: i64| json!({"top": top, "bottom": bottom, "left": left, "right": right});
    v["displays"][0]["insets"] = json!({
        "source": "window-manager-dump",
        "units": "physical-pixels",
        "system_bars": {"visible": edges(48, 48, 0, 0), "stable": edges(48, 48, 0, 0)},
        "display_cutout": edges(0, 0, 0, 0),
        "display_cutout_info": {"classification": "none"},
        "system_gestures": edges(0, 0, 60, 60),
        "mandatory_system_gestures": edges(48, 64, 0, 0),
        "tappable_element": edges(48, tappable_bottom, 0, 0),
        "system_chrome": {"visibility": "visible", "status_bar": "visible", "navigation_bar": "visible"},
    });
}

/// The recorded Settings frame without its keyboard, so the bottom bar shows.
fn without_keyboard(v: &mut Value) {
    v["windows"].as_array_mut().expect("windows").retain(|w| w["kind"] != "keyboard");
}

#[test]
fn a_node_clear_of_the_bars_is_tapped_where_it_was_with_insets_too() {
    let mut v = read(2);
    with_insets(&mut v, 0);
    assert_eq!(press_point(&typed(&v), APP, CONTENT), Ok((360, 640)));
}

#[test]
fn a_node_whose_center_is_in_the_status_bar_is_tapped_below_it() {
    let mut v = read(2);
    with_insets(&mut v, 0);
    // 0..80: its center (40) is in the 48 px bar, the part below it (48..80) is not.
    place(&mut v, APP, CONTENT, (0, 0, 720, 80));
    assert_eq!(press_point(&typed(&v), APP, CONTENT), Ok((360, 64)));
    // Without the insets the same node is tapped at its center.
    let mut bare = read(2);
    place(&mut bare, APP, CONTENT, (0, 0, 720, 80));
    assert_eq!(press_point(&typed(&bare), APP, CONTENT), Ok((360, 40)));
}

#[test]
fn a_node_wholly_under_the_status_bar_is_refused_naming_it() {
    let mut v = read(2);
    with_insets(&mut v, 0);
    place(&mut v, APP, CONTENT, (100, 0, 200, 40));
    let err = press_point(&typed(&v), APP, CONTENT).expect_err("under the bar");
    assert_eq!(err, Blocked::UnderBar { bar: Bar::Status, at: (200, 20) });
    let why = err.reason();
    assert!(why.contains("under the status bar") && why.contains("(200, 20)") && why.contains("nothing was sent"), "{why}");
}

#[test]
fn a_three_button_bar_refuses_a_node_wholly_in_it_and_the_gesture_bar_does_not() {
    for (tappable, expected) in [(48, Err(Blocked::UnderBar { bar: Bar::Navigation, at: (360, 1256) })), (0, Ok((360, 1256)))] {
        let mut v = read(2);
        without_keyboard(&mut v);
        with_insets(&mut v, tappable);
        assert_eq!(press_point(&typed(&v), APP, NAV_BAR), expected, "tappable bottom {tappable}");
    }
}

#[test]
fn a_node_in_the_bottom_bar_and_above_it_is_tapped_above_the_three_button_bar() {
    let mut v = read(2);
    without_keyboard(&mut v);
    with_insets(&mut v, 48);
    // 1200..1280: its center (1240) is in the bar, which starts at 1232; the part above is 1200..1232.
    place(&mut v, APP, CONTENT, (0, 1200, 720, 80));
    assert_eq!(press_point(&typed(&v), APP, CONTENT), Ok((360, 1216)));
}

#[test]
fn a_hidden_bar_takes_nothing_and_system_windows_are_not_judged() {
    let mut v = read(2);
    with_insets(&mut v, 0);
    v["displays"][0]["insets"]["system_bars"]["visible"] = json!({"top": 0, "bottom": 0, "left": 0, "right": 0});
    place(&mut v, APP, CONTENT, (100, 0, 200, 40));
    assert_eq!(press_point(&typed(&v), APP, CONTENT), Ok((200, 20)), "an immersive app owns the whole screen");

    // SystemUI's own window lives in the bar band: its controls are tapped there.
    let mut v = read(2);
    with_insets(&mut v, 48);
    let bar = window_like(&v, 1, 41, "status_bar", (0, 0, 720, 48));
    v["windows"].as_array_mut().expect("windows").insert(1, bar);
    let key = v["windows"][1]["root"]["key"].as_str().expect("the root's key").to_owned();
    assert_eq!(press_point(&typed(&v), 41, &key), Ok((360, 24)));
}

/// #4571: AutoMobile's `isSystemUiPackage` is a prefix test, so SystemUI's sibling packages (the
/// accessibility menu's windows, `com.android.systemui.xr`...) own the bar band as SystemUI does.
#[test]
fn every_package_that_starts_with_systemui_is_left_unjudged() {
    for (package, expected) in [
        ("com.example.app", Err(Blocked::UnderBar { bar: Bar::Status, at: (200, 20) })),
        ("com.android.systemui", Ok((200, 20))),
        ("com.android.systemui.accessibility.accessibilitymenu", Ok((200, 20))),
        ("com.android.systemui.xr", Ok((200, 20))),
        // A package that only contains it, or ends with it, isn't SystemUI's.
        ("com.example.com.android.systemui", Err(Blocked::UnderBar { bar: Bar::Status, at: (200, 20) })),
        ("com.android", Err(Blocked::UnderBar { bar: Bar::Status, at: (200, 20) })),
    ] {
        let mut v = read(2);
        with_insets(&mut v, 0);
        place(&mut v, APP, CONTENT, (100, 0, 200, 40));
        let window = v["windows"].as_array_mut().expect("windows").iter_mut().find(|w| w["id"] == APP).expect("the app window");
        window["app"] = json!(package);
        assert_eq!(press_point(&typed(&v), APP, CONTENT), expected, "package {package}");
    }
}

#[test]
fn a_dialog_is_judged_unless_it_is_a_system_window() {
    for (origin, expected) in [
        (Some("app"), Err(Blocked::UnderBar { bar: Bar::Status, at: (200, 20) })),
        // A reader that doesn't say judges it as an app's.
        (None, Err(Blocked::UnderBar { bar: Bar::Status, at: (200, 20) })),
        (Some("system"), Ok((200, 20))),
    ] {
        let mut v = read(2);
        with_insets(&mut v, 0);
        place(&mut v, APP, CONTENT, (100, 0, 200, 40));
        let window = v["windows"].as_array_mut().expect("windows").iter_mut().find(|w| w["id"] == APP).expect("the app window");
        window["kind"] = json!("alert");
        if let Some(origin) = origin {
            window["origin"] = json!(origin);
        }
        assert_eq!(press_point(&typed(&v), APP, CONTENT), expected, "origin {origin:?}");
    }
}

#[test]
fn a_moved_tap_stays_off_a_window_over_the_node() {
    let mut v = read(2);
    with_insets(&mut v, 0);
    // The keyboard (674..1280) is over the bottom of the node; the status bar is over the top: the
    // clear part is the band between them, and the tap goes to the middle of it.
    place(&mut v, APP, CONTENT, (0, 0, 720, 1000));
    let (x, y) = press_point(&typed(&v), APP, CONTENT).expect("a point");
    assert_eq!(x, 360);
    assert!((48..674).contains(&y), "{y}");
}
