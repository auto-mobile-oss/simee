//! The compatibility fixtures of #2123: an observe frame captured from a running emulator, parsed
//! with the v1 types and projected into AutoMobile's node fields the way `docs/automobile-observe.md`
//! "Field mapping" states. AutoMobile's tests copy `testdata/observe/` and check the same fields.
//!
//! `android-settings-api36.json` is `simee observe` on an API 36 AVD showing Settings, with its app
//! window cut to the search bar and two rows (the tree's other siblings dropped, `id` and `order`
//! renumbered, the window hash recomputed). It holds no user data.
//!
//! `ios-settings-26.5.json` is `simee observe` on an iPhone 17 (iOS 26.5, 3x) showing Settings, with
//! its app window cut to the title, two rows and the search field (the SpringBoard windows dropped,
//! `id` and `order` renumbered, the device and pid blanked, the hash recomputed).
//! `ios-settings-26.5-search.json` is the same device after a tap on the search field, trimmed the
//! same way, and `ios-settings-26.5-search.diff.json` is the diff from the first to the second:
//! `simee watch` produced the real pair (the keyboard window added, focus on the field), and the
//! trimmed diff is `Frame::diff` of the two trimmed frames, since the real one's hashes cover the
//! whole untrimmed window.

use serde_json::{Map, Value, json};

use super::*;

const ANDROID: &str = include_str!("../../sim-core/testdata/observe/android-settings-api36.json");
const IOS: &str = include_str!("../../sim-core/testdata/observe/ios-settings-26.5.json");
const IOS_AFTER: &str = include_str!("../../sim-core/testdata/observe/ios-settings-26.5-search.json");
const IOS_DIFF: &str = include_str!("../../sim-core/testdata/observe/ios-settings-26.5-search.diff.json");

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

// ---- iOS ----------------------------------------------------------------------------------------

/// AutoMobile's role name for simee's (`docs/automobile-observe.md` "Node fields").
fn am_role(node: &Node) -> Option<&'static str> {
    if node.heading == Some(true) {
        return Some("heading");
    }
    Some(match node.role {
        Role::TextField => "textfield",
        Role::ListItem => "listitem",
        Role::Text => "text",
        Role::Button => "button",
        Role::Image => "image",
        Role::Link => "link",
        Role::Switch => "switch",
        Role::Checkbox => "checkbox",
        Role::Radio => "radio",
        Role::Slider => "slider",
        Role::List => "list",
        Role::Tab => "tab",
        _ => return None,
    })
}

/// The UIKit class derived from the role (`ElementLocator+Optimization.swift:30-62`).
fn am_class(role: Role) -> Option<&'static str> {
    Some(match role {
        Role::Button => "UIButton",
        Role::Text | Role::Heading => "UILabel",
        Role::TextField => "UITextField",
        Role::Image => "UIImageView",
        _ => return None,
    })
}

/// An iOS observe node as AutoMobile's node: the label is `text`, bounds are points (pixels over
/// `scale`), booleans are `"true"` strings and `false` is left out.
fn ios_node(node: &Node, scale: f64) -> Value {
    let mut m = Map::new();
    let mut set = |k: &str, v: Value| {
        m.insert(k.to_owned(), v);
    };
    if let Some(label) = &node.label {
        set("text", json!(label));
    }
    if node.role == Role::TextField {
        set("value", json!(node.value.clone().unwrap_or_default()));
    }
    if let Some(hint) = &node.hint {
        set("hint-text", json!(hint));
    }
    if has_flag(node, "password") {
        set("password", json!("true"));
    }
    if let Some(id) = &node.identifier {
        set("resource-id", json!(id));
    }
    if let Some(class) = am_class(node.role) {
        set("class", json!(class));
    }
    if let Some(role) = am_role(node) {
        set("role", json!(role));
    }
    if let Some(b) = node.bounds.filter(|b| b.width > 0 && b.height > 0) {
        let pt = |px: i32| f64::from(px) / scale;
        set("bounds", json!({"left": pt(b.x), "top": pt(b.y), "right": pt(b.x + b.width), "bottom": pt(b.y + b.height)}));
    }
    if node.enabled != Some(false) && node.role.is_control() {
        set("clickable", json!("true"));
    }
    if matches!(node.role, Role::ScrollView | Role::List | Role::Web) {
        set("scrollable", json!("true"));
    }
    if matches!(node.role, Role::Switch | Role::Checkbox | Role::Radio) {
        set("checkable", json!("true"));
    }
    for (field, on) in [("focused", node.focused), ("selected", node.selected), ("checked", node.checked)] {
        if on == Some(true) {
            set(field, json!("true"));
        }
    }
    let kids: Vec<Value> = node.children.iter().map(|c| ios_node(c, scale)).collect();
    if !kids.is_empty() {
        set("node", Value::Array(kids));
    }
    Value::Object(m)
}

fn ios_find<'a>(root: &'a Node, label: &str, role: Role) -> &'a Node {
    root.walk().into_iter().find(|n| n.label.as_deref() == Some(label) && n.role == role).unwrap_or_else(|| panic!("no {role:?} {label}"))
}

fn ios_frame(text: &str) -> (Value, ObserveFrame) {
    let value: Value = serde_json::from_str(text).expect("fixture is JSON");
    let typed = ObserveFrame::from_value(&value).expect("fixture parses as v1");
    (value, typed)
}

#[test]
fn ios_fixture_is_a_v1_frame_that_verifies() {
    for text in [IOS, IOS_AFTER] {
        let (value, f) = ios_frame(text);
        assert_eq!((f.wire, f.frame.as_str(), f.platform.as_str(), f.source.as_str()), (1, "observe", "ios", "axserver"));
        assert_eq!(f.displays.len(), 1);
        assert!((f.displays[0].scale - 3.0).abs() < 1e-9);
        assert_eq!((f.displays[0].width, f.displays[0].height), (1206, 2622));
        let held = Frame::new(&value).expect("frame");
        held.verify().expect("every window hash matches what a receiver recomputes");
        assert_eq!(held.observe().expect("typed"), f);
        for w in &f.windows {
            for (i, n) in w.root.as_ref().expect("root").walk().iter().enumerate() {
                assert_eq!(n.order as usize, i, "order is the pre-order position");
            }
        }
    }
}

#[test]
fn ios_fixture_maps_to_automobile_fields() {
    let (_, f) = ios_frame(IOS);
    let scale = f.displays[0].scale;
    let win = &f.windows[0];
    let root = win.root.as_ref().expect("root");
    assert_eq!((win.kind.as_str(), win.app.as_deref()), ("app", Some("com.apple.Preferences")));

    // text is the label, resource-id the identifier, class comes from the role, role is AutoMobile's
    // name, bounds are points: 156 x 1110 at (48, 1141) pixels over 3.
    let general = ios_node(ios_find(root, "General", Role::Button), scale);
    assert_eq!(general["text"], "General");
    assert_eq!(general["resource-id"], "com.apple.settings.general");
    assert_eq!((&general["class"], &general["role"]), (&json!("UIButton"), &json!("button")));
    assert_eq!(general["bounds"], json!({"left": 16.0, "top": 1141.0 / 3.0, "right": 386.0, "bottom": 1297.0 / 3.0}));
    assert_eq!(general["clickable"], "true");
    assert!(general.get("enabled").is_none() && general.get("focusable").is_none() && general.get("content-desc").is_none());

    // The label is `text` for a text element, whose class is UILabel and role text; a heading says so.
    let label = ios_node(ios_find(root, "General", Role::Text), scale);
    assert_eq!((&label["class"], &label["role"], label.get("clickable")), (&json!("UILabel"), &json!("text"), None));
    let title = ios_node(ios_find(root, "Settings", Role::Heading), scale);
    assert_eq!((&title["role"], &title["class"]), (&json!("heading"), &json!("UILabel")));

    // A text field keeps its value, is textfield, and is clickable; rows are listitem and the list
    // scrolls.
    let field = ios_node(ios_find(root, "Search", Role::TextField), scale);
    assert_eq!((&field["role"], &field["class"], &field["value"]), (&json!("textfield"), &json!("UITextField"), &json!("Search")));
    assert_eq!(field["clickable"], "true");
    assert_eq!(field["bounds"]["left"], 33.0);
    let all = root.walk();
    let list = ios_node(all.iter().find(|n| n.role == Role::List).expect("list"), scale);
    assert_eq!((&list["scrollable"], &list["role"]), (&json!("true"), &json!("list")));
    let rows: Vec<&Value> = list["node"].as_array().expect("rows").iter().collect();
    assert_eq!((rows.len(), &rows[0]["role"]), (2, &json!("listitem")));
    assert_eq!(rows[0]["node"][0]["text"], "General", "children go under node");

    // Every projected boolean is the string "true"; false is left out.
    fn strings_ok(v: &Value) {
        let m = v.as_object().expect("node object");
        for k in ["clickable", "scrollable", "focused", "selected", "checked", "checkable"] {
            if let Some(b) = m.get(k) {
                assert_eq!(b, "true", "{k}");
            }
        }
        for c in m.get("node").and_then(Value::as_array).into_iter().flatten() {
            strings_ok(c);
        }
    }
    strings_ok(&ios_node(root, scale));
}

#[test]
fn ios_hint_and_password_project_as_automobile_fields() {
    let (_, f) = ios_frame(IOS);
    let root = f.windows[0].root.as_ref().expect("root");
    let mut field = ios_find(root, "Search", Role::TextField).clone();
    let plain = ios_node(&field, 3.0);
    assert!(plain.get("hint-text").is_none() && plain.get("password").is_none());
    // What `ios_ax` gives a secure field with a placeholder: hint set, `password` in native.flags.
    field.hint = Some("Password".into());
    field.native.insert("flags".into(), json!(["password"]));
    let secure = ios_node(&field, 3.0);
    assert_eq!((&secure["hint-text"], &secure["password"]), (&json!("Password"), &json!("true")));
}

#[test]
fn ios_focus_projects_as_a_true_string() {
    let (_, f) = ios_frame(IOS_AFTER);
    let app = f.windows.iter().find(|w| w.kind == "app").expect("app window");
    let field = ios_node(ios_find(app.root.as_ref().expect("root"), "Search", Role::TextField), 3.0);
    assert_eq!(field["focused"], "true");
}

#[test]
fn ios_diff_fixture_applies_and_verifies() {
    let (before, _) = ios_frame(IOS);
    let (after, after_typed) = ios_frame(IOS_AFTER);
    let diff: DiffFrame = serde_json::from_str(IOS_DIFF).expect("fixture parses as a v1 diff");
    assert_eq!((diff.wire, diff.frame.as_str(), diff.seq, diff.base_seq), (1, "diff", 2, 1));
    assert!(!diff.is_empty());
    // The keyboard window is added, the app window changes, and the keyboard is topmost.
    assert_eq!((diff.windows.added.len(), diff.windows.removed.len(), diff.windows.changed.len()), (1, 0, 1));
    assert_eq!(diff.order, Some(vec![2, 1]));
    assert_eq!(diff.focus.as_ref().and_then(Option::as_ref).map(|f| f.window), Some(1));

    let mut held = Frame::new(&before).expect("frame");
    held.verify().expect("start frame verifies");
    held.apply(&diff).expect("the diff applies; window hashes after it are the sender's");
    held.verify().expect("the result's hashes match a recompute");
    assert_eq!((held.seq(), held.order()), (2, &[2, 1][..]));
    assert_eq!(held, Frame::new(&after).expect("frame"), "applying the diff gives the second fixture");
    assert_eq!(held.observe().expect("typed"), after_typed);

    // The same diff onto a frame of another read is refused, and leaves the frame as it was.
    let mut again = held.clone();
    assert!(again.apply(&diff).is_err());
    assert_eq!(again, held);
}
