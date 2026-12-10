#![allow(clippy::unwrap_used)]

use serde_json::{Value, json};

use super::*;

const API36: &str = include_str!("../../../../sim-core/testdata/observe/android-settings-api36.json");
const IOS: &str = include_str!("../../../../sim-core/testdata/observe/ios-settings-26.5.json");
const IOS_SEARCH: &str = include_str!("../../../../sim-core/testdata/observe/ios-settings-26.5-search.json");

fn frame(v: &Value) -> ObserveFrame {
    ObserveFrame::from_value(v).unwrap()
}

fn load(s: &str) -> Value {
    serde_json::from_str(s).unwrap()
}

fn nodes_mut(n: &mut Value, f: &mut impl FnMut(&mut Value)) {
    f(n);
    if let Some(cs) = n["children"].as_array_mut() {
        for c in cs {
            nodes_mut(c, f);
        }
    }
}

fn roots(v: &mut Value) -> Vec<&mut Value> {
    v["windows"].as_array_mut().unwrap().iter_mut().map(|w| &mut w["root"]).collect()
}

/// What API 37 does to API 36's tree for these tests: every runtime key differs, an extra wrapper
/// sits under the root (ids shift by a level), and the search title's text is reworded.
/// Derived from the captured API 36 frame, not captured from an API 37 device.
fn api37() -> Value {
    let mut v = load(API36);
    for root in roots(&mut v) {
        let mut n = 0u64;
        nodes_mut(root, &mut |node| {
            n += 1;
            node["key"] = json!(format!("ffffffff{:08x}", 0x9000 + n));
            if node["identifier"] == "com.android.settings:id/search_bar_title" {
                node["label"] = json!("Search settings");
            }
        });
        let inner = root["children"].take();
        let mut wrapper = root.clone();
        wrapper["children"] = inner;
        wrapper["native"] = json!({ "class": "android.widget.FrameLayout" });
        root["children"] = json!([wrapper]);
    }
    v
}

#[test]
fn a_frame_matches_itself() {
    for s in [API36, IOS, IOS_SEARCH] {
        let f = frame(&load(s));
        let d = tree(&f, &f);
        assert!(d.is_empty(), "{d:?}");
        assert!(d.windows.iter().all(|w| w.matched > 0));
    }
}

#[test]
fn runtime_keys_are_not_used() {
    let mut v = load(API36);
    for root in roots(&mut v) {
        let mut n = 0;
        nodes_mut(root, &mut |node| {
            n += 1;
            node["key"] = json!(format!("{n:016x}"));
        });
    }
    assert!(tree(&frame(&load(API36)), &frame(&v)).is_empty());
}

#[test]
fn api36_against_api37_reports_the_wrapper_and_the_reworded_label_only() {
    let d = tree(&frame(&load(API36)), &frame(&api37()));
    assert!(d.windows_added.is_empty() && d.windows_missing.is_empty() && d.focus.is_none());
    let w = &d.windows[0];
    // The wrapper is the one new node; everything under it still matched.
    assert!(w.missing.is_empty(), "{w:?}");
    assert_eq!(w.added.len(), 1, "{w:?}");
    assert_eq!((w.added[0].node.id.as_str(), w.added[0].descendants), ("0.0", 0));
    assert!(w.moved.is_empty(), "{:?}", w.moved);
    assert_eq!(w.changed.len(), 1, "{:?}", w.changed);
    let c = &w.changed[0];
    assert_eq!(c.before.identifier.as_deref(), Some("com.android.settings:id/search_bar_title"));
    assert_eq!(
        c.fields,
        vec![FieldChange { field: "label", before: Some("Search Settings".into()), after: Some("Search settings".into()) }]
    );
}

#[test]
fn a_removed_subtree_is_one_missing_entry_and_an_added_one_is_added() {
    let mut v = load(API36);
    for root in roots(&mut v) {
        nodes_mut(root, &mut |node| {
            if node["identifier"] == "com.android.settings:id/search_action_bar" {
                node["children"] = json!([]);
            }
        });
    }
    let (full, cut) = (frame(&load(API36)), frame(&v));
    let missing = &tree(&full, &cut).windows[0].missing;
    assert_eq!(missing.len(), 2, "{missing:?}");
    let added = &tree(&cut, &full).windows[0].added;
    assert_eq!(added.len(), 2);
    assert!(added.iter().any(|u| u.node.identifier.as_deref() == Some("com.android.settings:id/search_bar_title")));
}

#[test]
fn a_node_that_shifts_past_the_tolerance_moved_and_one_inside_it_did_not() {
    let shift = |dy: i64| {
        let mut v = load(API36);
        for root in roots(&mut v) {
            nodes_mut(root, &mut |node| {
                if node["identifier"] == "com.android.settings:id/search_bar_title" {
                    let y = node["bounds"]["y"].as_i64().unwrap();
                    node["bounds"]["y"] = json!(y + dy);
                }
            });
        }
        frame(&v)
    };
    let base = frame(&load(API36));
    assert!(tree(&base, &shift(5)).is_empty());
    let d = tree(&base, &shift(300));
    let moved = &d.windows[0].moved;
    assert_eq!(moved.len(), 1);
    assert!(moved[0].dy > DEFAULT_MOVE_TOLERANCE && moved[0].dx == 0.0);
    assert!(tree_with(&base, &shift(300), 0.5).is_empty());
}

#[test]
fn state_changes_are_reported_per_field() {
    let mut v = load(IOS);
    for root in roots(&mut v) {
        nodes_mut(root, &mut |node| {
            if node["identifier"] == "com.apple.settings.general" {
                node["enabled"] = json!(false);
                node["value"] = json!("1");
            }
        });
    }
    let d = tree(&frame(&load(IOS)), &frame(&v));
    let c = &d.windows[0].changed;
    assert_eq!(c.len(), 1);
    let names: Vec<_> = c[0].fields.iter().map(|f| f.field).collect();
    assert_eq!(names, ["value", "enabled"]);
}

#[test]
fn ios_with_search_open_gains_a_keyboard_window_and_loses_focus_on_the_list() {
    let (a, b) = (frame(&load(IOS)), frame(&load(IOS_SEARCH)));
    let d = tree(&a, &b);
    assert_eq!(d.windows_added.len(), 1);
    assert_eq!(d.windows_added[0].kind, "keyboard");
    assert!(d.windows_missing.is_empty());
    assert!(d.focus.is_none(), "the app window stays focused: {:?}", d.focus);
    let back = tree(&b, &a);
    assert_eq!(back.windows_missing[0].kind, "keyboard");
    assert_eq!(back.windows.len(), 1);
}

#[test]
fn nodes_without_identifiers_match_by_unique_role_and_label_then_by_position() {
    // Three rows, two with the same text: the unique one anchors, its siblings pair by position.
    let tree_of = |labels: [&str; 3]| {
        let children: Vec<Value> = labels
            .iter()
            .enumerate()
            .map(|(i, l)| json!({ "key": format!("k{i}"), "id": format!("0.{i}"), "role": "text", "label": l, "bounds": { "x": 0, "y": 10 * i as i64, "width": 100, "height": 10 }, "children": [] }))
            .collect();
        let mut v = load(IOS);
        let w = &mut v["windows"][0];
        w["bounds"] = json!({ "x": 0, "y": 0, "width": 100, "height": 100 });
        w["root"] = json!({ "key": "r", "id": "0", "role": "group", "bounds": { "x": 0, "y": 0, "width": 100, "height": 100 }, "children": children });
        frame(&v)
    };
    let a = tree_of(["Wi-Fi", "Row", "Row"]);
    assert!(tree(&a, &tree_of(["Wi-Fi", "Row", "Row"])).is_empty());
    let d = tree(&a, &tree_of(["Wi-Fi", "Row", "Rows"]));
    assert_eq!(d.windows[0].changed.len(), 1);
    assert!(d.windows[0].added.is_empty() && d.windows[0].missing.is_empty());
}

#[test]
fn android_against_ios_reports_the_whole_window_as_missing_and_added() {
    let d = tree(&frame(&load(API36)), &frame(&load(IOS)));
    assert!(d.windows.is_empty());
    assert_eq!(d.windows_missing.len(), 1);
    assert_eq!(d.windows_added.len(), 1);
    let f = d.focus.unwrap();
    assert_eq!(f.0.unwrap().app.as_deref(), Some("com.android.settings"));
    assert_eq!(f.1.unwrap().app.as_deref(), Some("com.apple.Preferences"));
}

#[test]
fn a_node_far_outside_its_window_does_not_overflow() {
    let mut v = load(API36);
    v["windows"][0]["bounds"]["x"] = json!(-10);
    let mut far = v.clone();
    for root in roots(&mut far) {
        nodes_mut(root, &mut |node| {
            if node["identifier"] == "com.android.settings:id/search_bar_title" {
                node["bounds"]["x"] = json!(i32::MAX);
            }
        });
    }
    let d = tree(&frame(&v), &frame(&far));
    assert_eq!(d.windows[0].moved.len(), 1, "a huge shift is one move, not a panic or a wrap");
    assert!(d.windows[0].moved[0].dx > 0.0);
}
