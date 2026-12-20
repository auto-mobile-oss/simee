use serde_json::json;

use super::*;

fn node(value: Option<&str>, placeholder: Option<&str>, focused: bool, kind: i64) -> Value {
    json!({
        "key": "k", "role": "text_field", "value": value, "focused": focused,
        "bounds": {"x": 100, "y": 200, "width": 400, "height": 60},
        "native": {"placeholder": placeholder, "automation_type": kind, "class": "UISearchBarTextField"},
        "children": [],
    })
}

fn field(text: &str, focused: bool, secure: bool) -> Field {
    Field { text: text.into(), secure, focused, center: (300, 230) }
}

#[test]
fn a_class_named_secure_text_field_is_secure_as_the_read_says() {
    // `ios_ax::is_secure` is the one rule (#4503): the field check and the read's masking agree.
    let mut n = node(Some("hunter2"), None, false, 49);
    n["native"]["class"] = json!("UIKit.UISecureTextField");
    assert!(Field::from_node(&n).expect("secure").secure);
}

#[test]
fn a_frame_node_is_read_as_a_field() {
    let f = Field::from_node(&node(Some("wifi"), Some("Search"), false, 49)).expect("field");
    assert_eq!(f, Field { text: "wifi".into(), secure: false, focused: false, center: (300, 230) });
    let empty = Field::from_node(&node(Some("Search"), Some("Search"), true, 49)).expect("field");
    assert_eq!(empty.text, "", "an empty field reads its placeholder out as its value");
    assert!(empty.focused);
    assert!(Field::from_node(&node(None, None, false, 50)).expect("secure").secure);
    // A web page's password input: automation type 0, the secure trait (iOS 27.2's traits).
    let mut web = node(Some("Password"), Some("Password"), false, 0);
    web["native"]["traits"] = json!(146_046_058_496_u64);
    assert!(Field::from_node(&web).expect("web secure").secure);
    web["native"]["traits"] = json!(146_046_058_496_u64 & !(1 << 24));
    assert!(!Field::from_node(&web).expect("web text").secure, "the text input beside it");
}

#[test]
fn only_a_text_field_with_a_box_is_edited() {
    let mut button = node(None, None, false, 9);
    button["role"] = json!("button");
    assert!(Field::from_node(&button).expect_err("button").contains("is a button, not a text field"));
    let mut offscreen = node(None, None, false, 49);
    offscreen["bounds"] = Value::Null;
    assert!(Field::from_node(&offscreen).expect_err("no box").contains("no box"));
    offscreen["bounds"] = json!({"x": 0, "y": 0, "width": 0, "height": 10});
    assert!(Field::from_node(&offscreen).expect_err("empty box").contains("empty"));
}

#[test]
fn set_focuses_empties_and_types() {
    let p = plan(Edit::Set, &field("old", false, false), "new").expect("plan");
    assert_eq!(p.steps, vec![Step::Focus, Step::Empty, Step::Type("new".into())]);
    assert_eq!(p.expected, Expected::Text("new".into()));
    // Focused and empty already: only the typing.
    let p = plan(Edit::Set, &field("", true, false), "new").expect("plan");
    assert_eq!(p.steps, vec![Step::Type("new".into())]);
    // An empty set is a clear.
    let p = plan(Edit::Set, &field("old", true, false), "").expect("plan");
    assert_eq!(p.steps, vec![Step::Empty]);
    assert_eq!(p.expected, Expected::Text(String::new()));
}

#[test]
fn append_moves_to_the_end_and_expects_both() {
    let p = plan(Edit::Append, &field("wi", false, false), "fi").expect("plan");
    assert_eq!(p.steps, vec![Step::Focus, Step::ToEnd, Step::Type("fi".into())]);
    assert_eq!(p.expected, Expected::Text("wifi".into()));
}

#[test]
fn clear_empties_only_what_holds_text() {
    let p = plan(Edit::Clear, &field("x", true, false), "").expect("plan");
    assert_eq!(p.steps, vec![Step::Empty]);
    let p = plan(Edit::Clear, &field("", true, false), "").expect("plan");
    assert!(p.steps.is_empty(), "nothing to do for an empty focused field");
    assert_eq!(p.expected, Expected::Text(String::new()));
}

#[test]
fn a_secure_field_is_compared_by_length_and_never_appended_to() {
    let p = plan(Edit::Set, &field("", false, true), "hunter2").expect("plan");
    assert_eq!(p.steps, vec![Step::Focus, Step::Empty, Step::Type("hunter2".into())], "a secure field is emptied even when it reads empty");
    assert_eq!(p.expected, Expected::Secure(7));
    assert!(p.expected.matches(&field("\u{2022}".repeat(7).as_str(), true, true)));
    assert!(!p.expected.matches(&field("\u{2022}".repeat(6).as_str(), true, true)));
    assert!(!p.expected.matches(&field("hunter2", true, true)), "a value that isn't bullets isn't a secure field's");
    assert!(plan(Edit::Append, &field("", true, true), "x").expect_err("refused").contains("secure"));
    assert_eq!(plan(Edit::Clear, &field("\u{2022}\u{2022}", true, true), "").expect("plan").expected, Expected::Secure(0));
}

#[test]
fn args_are_checked_per_edit() {
    assert_eq!(Edit::Set.text(&json!({"text": "a"})), Ok("a".into()));
    assert_eq!(Edit::Set.text(&json!({"text": ""})), Ok(String::new()));
    assert!(Edit::Append.text(&Value::Null).expect_err("missing").contains("args.text"));
    assert!(Edit::Set.text(&json!({"text": 3})).expect_err("number").contains("string"));
    assert!(Edit::Set.text(&json!({"start": 0, "text": "a"})).expect_err("extra").contains("`start`"));
    assert_eq!(Edit::Clear.text(&Value::Null), Ok(String::new()));
    assert!(Edit::Clear.text(&json!({"text": "a"})).expect_err("clear takes none").contains("none"));
    for a in Edit::ACTIONS {
        assert_eq!(Edit::parse(a).map(Edit::action), Some(a));
    }
    assert_eq!(Edit::parse("click"), None);
}

#[test]
fn the_chords_press_and_release_in_order() {
    let down = |usage| KeyEvent { usage, direction: Direction::Down };
    let up = |usage| KeyEvent { usage, direction: Direction::Up };
    assert_eq!(select_all_delete(), vec![down(0xe3), down(0x04), up(0x04), up(0xe3), down(0x2a), up(0x2a)]);
    assert_eq!(to_end(), vec![down(0xe3), down(0x51), up(0x51), up(0xe3)]);
    assert!(deletes("").is_empty());
    let d = deletes("h\u{e9}");
    assert_eq!(d.len(), 4 + 4, "to the end, then a Delete per character (not per byte)");
    assert_eq!(&d[4..], &[down(0x2a), up(0x2a), down(0x2a), up(0x2a)]);
    assert_eq!(deletes(&"x".repeat(MAX_DELETES + 10)).len(), 4 + 2 * MAX_DELETES);
}

#[test]
fn the_field_is_found_by_key_or_by_focus() {
    let mut moved = node(Some("wifi"), None, true, 49);
    moved["key"] = json!("search[0]");
    let frame = json!({
        "focus": {"window": 7, "node": "search[0]"},
        "windows": [
            {"id": 3, "root": {"key": "w", "role": "group", "children": [node(Some("a"), None, false, 49)]}},
            {"id": 7, "root": {"key": "w2", "role": "group", "children": [moved]}},
        ],
    });
    assert_eq!(find_node(&frame, 3, "k").and_then(|n| n["value"].as_str()), Some("a"));
    assert!(find_node(&frame, 3, "nope").is_none());
    assert!(find_node(&frame, 99, "k").is_none());
    let (w, k, f) = read_back(&frame, 3, "k").expect("by key");
    assert_eq!((w, k.as_str(), f.text.as_str()), (3, "k", "a"));
    let (w, k, f) = read_back(&frame, 3, "gone").expect("by focus");
    assert_eq!((w, k.as_str(), f.text.as_str()), (7, "search[0]", "wifi"));
    assert!(read_back(&json!({"focus": null, "windows": []}), 3, "k").is_none());
}

#[test]
fn every_secure_node_the_read_masks_is_secure_to_the_field_check() {
    // The table `sim-a11y`'s read tests use: a type, the private trait, or a class named `SecureTextField`
    // (#4503). One rule answers both, so the stricter one is the only one.
    let secure = [
        (50, 0_u64, None),
        (50, 0, Some("UITextField")),
        (0, 1 << 24, Some("WebAccessibilityObjectWrapper")),
        (49, 0, Some("UISecureTextField")),
        (49, 0, Some("UIKit.UISecureTextField")),
        (49, 0, Some("_UISecureTextField")),
        (0, 0, Some("SecureTextField")),
        (49, 0, Some("XCUIElementTypeSecureTextField")),
    ];
    for (kind, traits, class) in secure {
        let mut n = node(Some("hunter2"), None, false, kind);
        n["native"]["traits"] = json!(traits);
        n["native"]["class"] = json!(class);
        let f = Field::from_node(&n).expect("field");
        assert!(f.secure, "{kind} {traits} {class:?}");
    }
    for class in ["UITextField", "UISearchBarTextField", "WebAccessibilityObjectWrapper", "UITextView"] {
        let mut n = node(Some("hello"), None, false, 49);
        n["native"]["class"] = json!(class);
        assert!(!Field::from_node(&n).expect("field").secure, "{class}");
    }
}

#[test]
fn the_stock_ios_readers_secure_fields_are_secure_to_the_field_check() {
    // #4622: `xcui_debug` and the legacy AX reader give no traits or class, so they carry the type and flag.
    let xcui = "Element subtree:\n →Application, 0x1, pid: 7\n    Window, 0x2, {{0.0, 0.0}, {100.0, 200.0}}\n      SecureTextField, 0x3, {{1.0, 2.0}, {50.0, 20.0}}, value: 'zebra-Quartz-42'\n";
    let tree = crate::a11y::xcui_debug::parse(xcui).expect("parses");
    let ax = crate::a11y::ax::AxElement {
        role: "AXSecureTextField".into(),
        value: Some("zebra-Quartz-42".into()),
        frame: Some(crate::a11y::ax::AxFrame { x: 1.0, y: 2.0, width: 50.0, height: 20.0 }),
        ..Default::default()
    };
    for root in [tree, crate::a11y::ax::convert(&ax, 1.0)] {
        let json = serde_json::to_value(&root).expect("json");
        let field = [&json, &json["children"][0]["children"][0]].into_iter().find(|n| n["role"] == "text_field").expect("the field");
        assert!(Field::from_node(field).expect("field").secure, "{field}");
    }
}
