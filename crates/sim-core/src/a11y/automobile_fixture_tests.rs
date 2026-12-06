//! The compatibility fixtures of #2123: an observe frame captured from a running emulator, parsed
//! with the v1 types and projected into AutoMobile's node fields the way `docs/automobile-observe.md`
//! "Field mapping" states. AutoMobile's tests copy `testdata/observe/` and check the same fields.
//!
//! `android-settings-api36.json` is `simee observe` on an API 36 AVD showing Settings, with its app
//! window cut to the search bar and two rows (the tree's other siblings dropped, `id` and `order`
//! renumbered, the window hash recomputed). It holds no user data.

use serde_json::{Map, Value, json};

use super::*;

const ANDROID: &str = include_str!("../../testdata/observe/android-settings-api36.json");

/// Classes CtrlProxy leaves out of a node (`ViewHierarchyExtractor.kt:282-288`).
const OMITTED_CLASSES: [&str; 4] =
    ["android.view.View", "android.widget.FrameLayout", "android.widget.ScrollView", "android.widget.TextView"];

fn has_flag(node: &Node, flag: &str) -> bool {
    node.native.get("flags").and_then(Value::as_array).is_some_and(|f| f.iter().any(|v| v == flag))
}

fn native_str<'a>(node: &'a Node, name: &str) -> Option<&'a str> {
    node.native.get(name).and_then(Value::as_str)
}

/// An Android observe node as AutoMobile's flat node: pixels as they are, string booleans, `false`
/// left out except `enabled`.
fn android_node(node: &Node) -> Value {
    let mut m = Map::new();
    let mut set = |k: &str, v: Value| {
        m.insert(k.to_owned(), v);
    };
    if let Some(text) = native_str(node, "text") {
        let masked = if has_flag(node, "password") { "\u{2022}".repeat(text.chars().count()) } else { text.to_owned() };
        set("text", json!(masked));
    }
    if let Some(desc) = native_str(node, "desc") {
        set("content-desc", json!(desc));
    }
    if let Some(id) = native_str(node, "resource-id") {
        set("resource-id", json!(id));
    }
    if let Some(class) = native_str(node, "class").filter(|c| !OMITTED_CLASSES.contains(c)) {
        set("class", json!(class));
    }
    if let Some(b) = node.bounds {
        set("bounds", json!({"left": b.x, "top": b.y, "right": b.x + b.width, "bottom": b.y + b.height}));
    }
    for (field, flag) in [("clickable", "clickable"), ("scrollable", "scrollable"), ("focusable", "focusable")] {
        if has_flag(node, flag) {
            set(field, json!("true"));
        }
    }
    if node.enabled == Some(false) {
        set("enabled", json!("false"));
    }
    let kids: Vec<Value> = node.children.iter().map(android_node).collect();
    if !kids.is_empty() {
        set("node", Value::Array(kids));
    }
    Value::Object(m)
}

fn find<'a>(root: &'a Node, text: &str) -> &'a Node {
    root.walk().into_iter().find(|n| native_str(n, "text") == Some(text)).unwrap_or_else(|| panic!("no node with text {text}"))
}

fn frame() -> (Value, ObserveFrame) {
    let value: Value = serde_json::from_str(ANDROID).expect("fixture is JSON");
    let typed = ObserveFrame::from_value(&value).expect("fixture parses as v1");
    (value, typed)
}

#[test]
fn android_fixture_is_a_v1_frame_that_verifies() {
    let (value, f) = frame();
    assert_eq!((f.wire, f.frame.as_str(), f.platform.as_str(), f.source.as_str()), (1, "observe", "android", "uiautomation"));
    assert_eq!(f.displays.len(), 1);
    assert!((f.displays[0].scale - 2.625).abs() < 1e-9);
    let held = Frame::new(&value).expect("frame");
    held.verify().expect("every window hash matches what a receiver recomputes");
    assert_eq!(held.observe().expect("typed"), f);
    for w in &f.windows {
        for (i, n) in w.root.as_ref().expect("root").walk().iter().enumerate() {
            assert_eq!(n.order as usize, i, "order is the pre-order position");
        }
    }
}

#[test]
fn android_fixture_maps_to_automobile_fields() {
    let (_, f) = frame();
    let win = &f.windows[0];
    let root = win.root.as_ref().expect("root");
    assert_eq!((win.kind.as_str(), win.app.as_deref()), ("app", Some("com.android.settings")));
    // Window fields: id, displayId, packageName, type (app is 1).
    assert_eq!(win.display, f.displays[0].id);

    // text, resource-id and bounds (pixels: right = x + width) of a label.
    let search = android_node(find(root, "Search Settings"));
    assert_eq!(search["text"], "Search Settings");
    assert_eq!(search["resource-id"], "com.android.settings:id/search_bar_title");
    assert_eq!(search["bounds"], json!({"left": 189, "top": 143, "right": 578, "bottom": 214}));
    // TextView is one of the classes CtrlProxy leaves out; enabled true is left out; no false strings.
    assert!(search.get("class").is_none() && search.get("enabled").is_none() && search.get("node").is_none());

    // class is kept when it isn't one of the four; clickable and focusable are "true" strings.
    let all = root.walk();
    let card = all.iter().find(|n| native_str(n, "class") == Some("androidx.cardview.widget.CardView")).expect("card");
    assert_eq!(android_node(card)["class"], "androidx.cardview.widget.CardView");
    let bar = all.iter().find(|n| has_flag(n, "clickable") && n.children.len() == 2).expect("clickable search bar");
    let bar = android_node(bar);
    assert_eq!((&bar["clickable"], &bar["focusable"]), (&json!("true"), &json!("true")));
    assert!(bar.get("scrollable").is_none());

    // scrollable, and children under `node`.
    let lists = all.iter().filter(|n| has_flag(n, "scrollable")).count();
    assert!(lists >= 2, "the settings list and its recycler scroll");
    let list =
        android_node(all.iter().find(|n| native_str(n, "class") == Some("androidx.recyclerview.widget.RecyclerView")).expect("recycler"));
    assert_eq!(list["scrollable"], "true");
    assert_eq!(list["class"], "androidx.recyclerview.widget.RecyclerView");
    assert_eq!(list["node"].as_array().map(Vec::len), Some(2), "two rows kept");

    // Every projected boolean is the string "true", except enabled's "false".
    fn strings_ok(v: &Value) {
        let m = v.as_object().expect("node object");
        for k in ["clickable", "scrollable", "focusable", "enabled"] {
            if let Some(b) = m.get(k) {
                assert!(b == "true" || (k == "enabled" && b == "false"), "{k} is {b}");
            }
        }
        for c in m.get("node").and_then(Value::as_array).into_iter().flatten() {
            strings_ok(c);
        }
    }
    strings_ok(&android_node(root));
}

#[test]
fn password_text_is_masked() {
    let (_, f) = frame();
    let mut node = find(f.windows[0].root.as_ref().expect("root"), "Search Settings").clone();
    node.native.insert("flags".into(), json!(["password"]));
    assert_eq!(android_node(&node)["text"], "\u{2022}".repeat("Search Settings".chars().count()));
}
