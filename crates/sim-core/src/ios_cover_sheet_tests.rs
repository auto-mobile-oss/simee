use serde_json::{Value, json};

use super::*;

/// AutoMobile's capture JSON (`class`, `resource-id`, `text`, nested `node`) as an observe node.
fn adapt(n: &Value) -> Value {
    let p = &n["$"];
    let kids: Vec<Value> = match &n["node"] {
        Value::Array(a) => a.iter().map(adapt).collect(),
        Value::Null => vec![],
        one => vec![adapt(one)],
    };
    let at = |i: usize| p["bounds"][i].as_i64().unwrap_or(0);
    let bounds = json!({"x": at(0), "y": at(1), "width": at(2) - at(0), "height": at(3) - at(1)});
    json!({
        "key": p["view-id"], "id": p["view-id"], "role": "group", "label": p["text"], "bounds": bounds,
        "identifier": p["resource-id"], "native": {"class": p["class"]}, "children": kids,
    })
}

fn frame(root: Value, platform: &str) -> ObserveFrame {
    ObserveFrame::from_value(&json!({
        "wire": 1, "frame": "observe", "platform": platform, "device": "U", "epoch": "00000000000000aa", "seq": 1,
        "captured_ns": 1, "device_uptime_ms": 1, "source": "test", "read_ms": 1, "displays": [],
        "windows": [{
            "id": 1, "kind": "system", "bounds": {"x": 0, "y": 0, "width": 402, "height": 874}, "display": 0, "layer": 0,
            "active": true, "focused": true, "pip": false, "hash": "h", "root": root,
        }],
    }))
    .expect("frame")
}

pub(crate) fn capture(json: &str) -> ObserveFrame {
    let v: Value = serde_json::from_str(json).expect("json");
    frame(adapt(&v["hierarchy"]["node"]), "ios")
}

fn nc(has_notifications: bool) -> Option<CoverSheet> {
    Some(CoverSheet::NotificationCenter { has_notifications })
}

#[test]
fn ios_cover_sheet_ios26_lock_screen_is_the_lock_screen() {
    let f = capture(include_str!("../testdata/ios-cover-sheet/ios26-lock-screen-hierarchy.json"));
    assert_eq!(detect(&f), Some(CoverSheet::LockScreen));
}

#[test]
fn ios_cover_sheet_ios26_empty_tray_has_no_notifications() {
    let f = capture(include_str!("../testdata/ios-cover-sheet/ios26-notification-center-empty-hierarchy.json"));
    assert_eq!(detect(&f), nc(false));
}

#[test]
fn ios_cover_sheet_ios26_listing_has_notifications() {
    let f = capture(include_str!("../testdata/ios-cover-sheet/ios26-notification-center-notifications-hierarchy.json"));
    assert_eq!(detect(&f), nc(true));
}

#[test]
fn ios_cover_sheet_ios27_capture_is_notification_center() {
    let f = capture(include_str!("../testdata/ios-cover-sheet/ios27-notification-center-hierarchy.json"));
    assert!(matches!(detect(&f), Some(CoverSheet::NotificationCenter { .. })));
}

fn n(id: &str, class: &str, kids: Vec<Value>) -> Value {
    json!({"key": id, "role": "group", "identifier": id, "native": {"class": class}, "children": kids})
}

#[test]
fn ios_cover_sheet_window_with_clock_is_the_tray() {
    let root = n("SBCoverSheetWindow", "UIWindow", vec![n("lockscreen-date-view", "UIView", vec![])]);
    assert_eq!(detect(&frame(root, "ios")), nc(false));
}

/// As iOS 26.5 draws a scrolled list: it has no name, and the clock is gone.
#[test]
fn ios_cover_sheet_window_with_a_cell_is_the_tray() {
    let cell = n("ListCell", "UIView", vec![n("NotificationShortLookView", "UIView", vec![])]);
    assert_eq!(detect(&frame(n("SBCoverSheetWindow", "UIWindow", vec![cell.clone()]), "ios")), nc(true));
    // A banner's row, in another window.
    assert_eq!(detect(&frame(n("SBBannerWindow", "UIWindow", vec![cell]), "ios")), None);
}

#[test]
fn ios_cover_sheet_window_without_clock_or_list_is_nothing() {
    assert_eq!(detect(&frame(n("SBCoverSheetWindow", "UIWindow", vec![]), "ios")), None);
}

#[test]
fn ios_cover_sheet_clock_outside_a_cover_sheet_window_is_nothing() {
    let bare = n("lockscreen-date-view", "UIView", vec![]);
    assert_eq!(detect(&frame(bare.clone(), "ios")), None);
    assert_eq!(detect(&frame(n("x", "UIWindow", vec![bare.clone()]), "ios")), None);
    assert_eq!(detect(&frame(n("SBCoverSheetWindow", "UIView", vec![bare]), "ios")), None);
}

#[test]
fn ios_cover_sheet_lock_indicator_beside_the_window_wins() {
    let sheet = n("SBCoverSheetWindow", "UIWindow", vec![n("combined-list-view", "UIView", vec![])]);
    let root = n("app", "XCUIApplication", vec![n("proud-lock", "UIView", vec![]), sheet]);
    assert_eq!(detect(&frame(root, "ios")), Some(CoverSheet::LockScreen));
}

/// simee's reader names the window by its class.
#[test]
fn ios_cover_sheet_window_by_its_class() {
    let root = n("", "SBCoverSheetWindow", vec![n("lockscreen-date-view", "UIView", vec![])]);
    assert_eq!(detect(&frame(root, "ios")), nc(false));
}

#[test]
fn ios_cover_sheet_a_hint_class_marks_notifications() {
    let list = n("combined-list-view", "UIView", vec![n("a", "NCNotificationShortLookView", vec![])]);
    let root = n("SBCoverSheetWindow", "UIWindow", vec![list]);
    assert_eq!(detect(&frame(root, "ios")), nc(true));
}

#[test]
fn ios_cover_sheet_android_frames_are_none() {
    let root = n("proud-lock", "UIView", vec![]);
    assert_eq!(detect(&frame(root, "android")), None);
}
