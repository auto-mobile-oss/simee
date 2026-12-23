use serde_json::json;

use super::*;
use crate::ios_ax::{Reply, Screen, parse};
use crate::ios_wire::{Read, observe_frame};
use crate::wire::{Frame, ObserveFrame};

// The helper's captures: Settings with its search field being edited and the keyboard up (iOS
// 27.2), and Maps behind SpringBoard's location prompt (iOS 26.5, no keyboard).
const KEYBOARD: &str = include_str!("../testdata/a11y-axserver-keyboard-ios27.2.json");
const ALERT: &str = include_str!("../testdata/a11y-axserver-alert-ios26.5.json");

const IPHONE_17: Screen = Screen { scale: 3.0, width_px: 1206, height_px: 2622 };

fn ios_frame(capture: &str) -> Value {
    let Reply::Observation(o) = parse(capture.as_bytes(), IPHONE_17).expect("parses") else { panic!("not an observation") };
    let read = Read {
        device: "UDID-1",
        epoch: "00000000000000aa",
        seq: 1,
        captured_ns: 1,
        device_uptime_ms: 1,
        rotation: 0,
        rotation_error: None,
        turning: false,
        safe_area: None,
    };
    observe_frame(&o, IPHONE_17, &read)
}

#[test]
fn an_ios_frame_with_the_keyboard_up_says_shown_its_layout_and_return_key() {
    let v = ios_frame(KEYBOARD);
    let k = of_frame(&v);
    let window = v["windows"].as_array().expect("windows").iter().find(|w| w["kind"] == "keyboard").expect("a keyboard window");
    assert_eq!(
        k,
        Keyboard {
            shown: true,
            window: window["id"].as_i64(),
            layout: Some(Layout::Text),
            return_key: Some("search".into()),
            return_label: Some("search".into()),
        }
    );
    // The frame carries it, typed, and a receiver holding the frame derives the same.
    assert_eq!(v["keyboard"], json!(k));
    assert_eq!(ObserveFrame::from_value(&v).expect("typed").keyboard, Some(k.clone()));
    assert_eq!(Frame::new(&v).expect("held").keyboard(), k);
}

/// #4198: the captured keyboard's keys start at 1770 px, its predictions bar at 1638 px; the
/// keyboard window covers the whole screen, so its own box says nothing.
#[test]
fn an_ios_keyboards_top_is_its_assistant_bar_over_its_keys() {
    assert_eq!(top(&ios_frame(KEYBOARD)), Some(1638));
    assert_eq!(top(&ios_frame(ALERT)), None, "no keyboard");
    let mut v = ios_keys(&[("Q", None)]);
    v["windows"][0]["root"]["children"][0]["bounds"] = json!({"x": 0, "y": 1700, "width": 1206, "height": 922});
    assert_eq!(top(&v), Some(1700), "no assistant bar: the keyboard's own top");
    v["windows"][0]["root"]["children"][0]["bounds"] = json!({"x": 0, "y": 2754, "width": 1206, "height": 678});
    assert_eq!(top(&v), None, "hidden below the screen");
    assert_eq!(top(&android(Some(1), Some(ime_box()))), ime_box()["y"].as_i64(), "Android: the IME window's top");
}

#[test]
fn an_ios_frame_without_a_keyboard_says_hidden_and_nothing_else() {
    let v = ios_frame(ALERT);
    assert_eq!(of_frame(&v), Keyboard::default());
    assert_eq!(v["keyboard"], json!({"shown": false, "window": null, "type": null, "return_key": null, "return_label": null}));
}

/// An Android frame: an app window whose field `edit` has the focus with `input_type`, and the
/// IME's window when `ime` gives its box.
fn android(input_type: Option<u64>, ime: Option<Value>) -> Value {
    let mut native = json!({"class": "android.widget.EditText"});
    if let Some(t) = input_type {
        native["input_type"] = json!(t);
    }
    let field = json!({"key": "edit", "role": "text_field", "focused": true, "native": native, "children": []});
    let mut windows = vec![];
    if let Some(bounds) = ime {
        windows.push(json!({"id": 9, "kind": "keyboard", "app": "com.android.inputmethod.latin", "bounds": bounds,
            "root": {"key": "kb", "role": "group", "native": {}, "children": []}}));
    }
    windows.push(json!({"id": 3, "kind": "app", "app": "com.example", "bounds": {"x": 0, "y": 0, "width": 1080, "height": 2400},
        "root": {"key": "root", "role": "group", "native": {}, "children": [field]}}));
    json!({"platform": "android", "focus": {"window": 3, "node": "edit"}, "windows": windows})
}

fn ime_box() -> Value {
    json!({"x": 0, "y": 1500, "width": 1080, "height": 900})
}

#[test]
fn an_android_layout_is_the_focused_fields_input_type() {
    for (input_type, layout) in [
        (0x1, Some(Layout::Text)),
        (0x81, Some(Layout::Text)), // a password is still a text keyboard
        (0x11, Some(Layout::Url)),
        (0x21, Some(Layout::Email)),
        (0xd1, Some(Layout::Email)),
        (0x2, Some(Layout::Number)),
        (0x12, Some(Layout::Number)), // a number password
        (0x2002, Some(Layout::Decimal)),
        (0x3, Some(Layout::Phone)),
        (0x4, Some(Layout::Datetime)),
        (0x5, None),
    ] {
        let k = of_frame(&android(Some(input_type), Some(ime_box())));
        assert_eq!((k.shown, k.window, k.layout), (true, Some(9), layout), "input type {input_type:#x}");
        assert_eq!((k.return_key, k.return_label), (None, None), "an IME that doesn't expose its keys");
    }
    let k = of_frame(&android(None, Some(ime_box())));
    assert_eq!((k.shown, k.layout), (true, None), "a field with no input type: shown, layout unknown");
}

#[test]
fn an_android_keyboard_is_shown_only_with_its_window_on_screen() {
    assert_eq!(of_frame(&android(Some(1), None)), Keyboard::default(), "no IME window");
    let empty = json!({"x": 0, "y": 2400, "width": 1080, "height": 0});
    assert_eq!(of_frame(&android(Some(1), Some(empty))), Keyboard::default(), "an IME window with no area");
    let mut no_focus = android(Some(0x21), Some(ime_box()));
    no_focus["focus"] = Value::Null;
    let k = of_frame(&no_focus);
    assert_eq!((k.shown, k.layout), (true, None), "shown, with no field to say the layout");
}

/// An iOS keyboard window holding these keys: `(label, identifier)`.
fn ios_keys(keys: &[(&str, Option<&str>)]) -> Value {
    let kids: Vec<Value> = keys
        .iter()
        .enumerate()
        .map(|(i, (label, id))| {
            json!({"key": format!("k{i}"), "role": "button", "label": label, "identifier": id,
                "native": {"automation_type": 20}, "children": []})
        })
        .collect();
    let keyboard = json!({"key": "kbd", "role": "group", "native": {"automation_type": 19},
        "bounds": {"x": 0, "y": 1770, "width": 1206, "height": 678}, "children": kids});
    json!({"platform": "ios", "focus": null, "windows": [
        {"id": 5, "kind": "keyboard", "bounds": {"x": 0, "y": 0, "width": 1206, "height": 2622},
         "root": {"key": "w", "role": "group", "native": {"automation_type": 2}, "children": [keyboard]}}
    ]})
}

#[test]
fn an_ios_layout_is_read_from_the_keys() {
    let text: Vec<(&str, Option<&str>)> = vec![("Q", None), ("W", None), ("numbers", Some("more")), ("return", Some("Return"))];
    let k = of_frame(&ios_keys(&text));
    assert_eq!((k.layout, k.return_key.as_deref(), k.return_label.as_deref()), (Some(Layout::Text), Some("return"), Some("return")));
    let mut email = text.clone();
    email.push(("@", None));
    assert_eq!(of_frame(&ios_keys(&email)).layout, Some(Layout::Email));
    let mut url = text.clone();
    url.push(("/", None));
    assert_eq!(of_frame(&ios_keys(&url)).layout, Some(Layout::Url));
    // The numbers plane of a text keyboard is still a text keyboard: it has the plane key, and its
    // `@` and `/` are on every text field's numbers plane.
    let plane: Vec<(&str, Option<&str>)> =
        vec![("1", None), ("2", None), ("-", None), ("/", None), ("@", None), ("letters", Some("more")), ("Go", Some("Go"))];
    let k = of_frame(&ios_keys(&plane));
    assert_eq!((k.layout, k.return_key.as_deref()), (Some(Layout::Text), Some("go")));
    let digits: Vec<(&str, Option<&str>)> = (0..10).map(|d| (["0", "1", "2", "3", "4", "5", "6", "7", "8", "9"][d], None)).collect();
    assert_eq!(of_frame(&ios_keys(&digits)).layout, Some(Layout::Number));
    let mut decimal = digits.clone();
    decimal.push((".", None));
    assert_eq!(of_frame(&ios_keys(&decimal)).layout, Some(Layout::Decimal));
    let mut phone = digits.clone();
    phone.push(("+*#", None));
    assert_eq!(of_frame(&ios_keys(&phone)).layout, Some(Layout::Phone), "a `+*#` key");
    // iOS 27.2's phone pad: its plane key is labeled `Shift`, translated; the number pad's place is blank.
    let mut phone = digits.clone();
    phone.push(("Umschalt", None));
    phone.push(("Löschen", None));
    assert_eq!(of_frame(&ios_keys(&phone)).layout, Some(Layout::Phone), "two keys besides the digits");
    let mut number = digits.clone();
    number.push(("Löschen", None));
    assert_eq!(of_frame(&ios_keys(&number)).layout, Some(Layout::Number), "delete alone");
    // A translated label: the identifier still names the kind.
    let k = of_frame(&ios_keys(&[("A", None), ("Suchen", Some("Search")), ("Notruf", Some("Emergency call"))]));
    assert_eq!((k.return_key.as_deref(), k.return_label.as_deref()), (Some("search"), Some("Suchen")));
}

#[test]
fn an_ios_keyboard_window_without_a_keyboard_on_screen_is_not_shown() {
    let mut v = ios_keys(&[("Q", None)]);
    v["windows"][0]["root"]["children"][0]["bounds"] = json!({"x": 0, "y": 1700, "width": 1206, "height": 922});
    assert!(of_frame(&v).shown, "the keyboard in the window's box");
    // Hidden by a hardware key on iOS 27.2: the keyboard stays in the window, below the screen.
    v["windows"][0]["root"]["children"][0]["bounds"] = json!({"x": 0, "y": 2754, "width": 1206, "height": 678});
    assert_eq!(of_frame(&v), Keyboard::default(), "below the screen");
    v["windows"][0]["root"]["children"] = json!([]);
    assert_eq!(of_frame(&v), Keyboard::default(), "torn down");
}

#[test]
fn a_receiver_derives_the_keyboard_and_a_diff_carries_it_when_it_changes() {
    let hidden = android(Some(0x21), None);
    let shown = android(Some(0x21), Some(ime_box()));
    let with_head = |mut v: Value, seq: u64| {
        v["wire"] = json!(1);
        v["frame"] = json!("observe");
        v["epoch"] = json!("e");
        v["seq"] = json!(seq);
        v["displays"] = json!([{"id": 0, "width": 1080, "height": 2400, "scale": 2.625, "rotation": 0}]);
        for w in v["windows"].as_array_mut().expect("windows") {
            w["display"] = json!(0);
            w["hash"] = json!(crate::wire::window_hash(w));
        }
        v
    };
    let mut a = Frame::new(&with_head(hidden, 1)).expect("a");
    assert_eq!(a.refresh_keyboard(), Some(Keyboard::default()), "a frame without the field takes it");
    assert_eq!(a.refresh_keyboard(), None, "then nothing changed");
    let mut b = Frame::new(&with_head(shown, 2)).expect("b");
    b.refresh_keyboard();
    let d = a.diff(&b);
    let expected = Keyboard { shown: true, window: Some(9), layout: Some(Layout::Email), return_key: None, return_label: None };
    assert_eq!(d.keyboard, Some(expected.clone()), "the diff says the keyboard came up");
    assert!(!d.is_empty());
    a.apply(&d).expect("applies");
    assert_eq!(a.to_value()["keyboard"], json!(expected), "and the receiver holds it");
    assert_eq!(a.refresh_keyboard(), None, "what it holds is what the windows show");
    assert_eq!(a.diff(&b).keyboard, None, "unchanged: absent");
}

/// An Android IME window holding Gboard's action key labeled `label`.
fn gboard(label: &str) -> Value {
    let mut v = android(Some(0x1), Some(ime_box()));
    v["windows"][0]["root"]["children"] = json!([
        {"key": "q", "role": "group", "label": "q", "identifier": "com.google.android.inputmethod.latin:id/key_pos_0_0", "native": {}, "children": []},
        {"key": "act", "role": "group", "label": label, "identifier": "com.google.android.inputmethod.latin:id/key_pos_ime_action", "native": {}, "children": []}
    ]);
    v
}

#[test]
fn gboards_action_key_is_the_android_return_key() {
    // As API 36's Google APIs image showed it on the settings search field (#2431).
    for (label, kind) in
        [("Search", Some("search")), ("Go", Some("go")), ("Enter", Some("return")), ("Done", Some("done")), ("Suchen", None)]
    {
        let k = of_frame(&gboard(label));
        assert_eq!((k.return_key.as_deref(), k.return_label.as_deref()), (kind, Some(label)), "{label}");
    }
}

// Every key of an iOS keyboard, `[label, identifier]` in the order the helper read them, per field
// (Safari on a test page of `<input>`s, and Safari's address bar for web search), #2821. iOS 26.5
// leaves the space key unlabeled and orders the URL keyboard's keys differently.
const IOS_KEYS: [(&str, &str); 2] = [
    ("26.5", include_str!("../testdata/a11y-ios-keyboard-keys-ios26.5.json")),
    ("27.2", include_str!("../testdata/a11y-ios-keyboard-keys-ios27.2.json")),
];

fn captured_layouts(capture: &str) -> Vec<(String, Option<Layout>)> {
    let all: Map<String, Value> = serde_json::from_str(capture).expect("key lists");
    all.iter()
        .map(|(name, keys)| {
            let keys: Vec<(Option<String>, Option<String>)> = serde_json::from_value(keys.clone()).expect("keys");
            let kids: Vec<Value> = keys
                .iter()
                .enumerate()
                .map(|(i, (label, id))| {
                    json!({"key": format!("k{i}"), "role": "button", "label": label, "identifier": id,
                        "native": {"automation_type": 20}, "children": []})
                })
                .collect();
            let mut v = ios_keys(&[]);
            v["windows"][0]["root"]["children"][0]["children"] = json!(kids);
            (name.clone(), of_frame(&v).layout)
        })
        .collect()
}

#[test]
fn every_captured_ios_keyboard_reads_its_layout() {
    // A text keyboard's numbers plane is the same for every text field (and is what a
    // numbers-and-punctuation field shows): `text`, never `email` for its `@` or `url` for its `/`.
    let expected = [
        ("text", Layout::Text),
        ("text-123", Layout::Text),
        ("email", Layout::Email),
        ("email-123", Layout::Text),
        ("url", Layout::Url),
        ("url-123", Layout::Text),
        ("search", Layout::Text),
        ("search-123", Layout::Text),
        ("websearch", Layout::Text),
        ("password", Layout::Text),
        ("number", Layout::Text),
        ("numeric", Layout::Number),
        ("decimal", Layout::Decimal),
        ("tel", Layout::Phone),
        ("tel-shift", Layout::Phone),
    ];
    for (version, capture) in IOS_KEYS {
        let got = captured_layouts(capture);
        assert_eq!(got.len(), expected.len(), "iOS {version}: one expectation per capture");
        for (name, layout) in expected {
            let read = got.iter().find(|(n, _)| n == name).unwrap_or_else(|| panic!("iOS {version}: no capture {name}")).1;
            assert_eq!(read, Some(layout), "iOS {version} {name}");
        }
    }
}

/// The phone-pad rule (two keys besides the digits is a phone pad) assumes the number pad's blank
/// key, in the place of the phone pad's `Shift`, stays unlabeled (#2837). Pinned on every captured
/// runtime: a runtime that labels it fails here, and its capture is to be retaken (docs/ios-versions.md).
#[test]
fn the_number_pads_blank_key_stays_unlabeled_where_the_phone_pad_has_shift() {
    for (version, capture) in IOS_KEYS {
        let all: Map<String, Value> = serde_json::from_str(capture).expect("key lists");
        let keys = |name: &str| -> Vec<(Option<String>, Option<String>)> {
            serde_json::from_value(all[name].clone()).unwrap_or_else(|_| panic!("iOS {version}: no capture {name}"))
        };
        let tel = keys("tel");
        let slot = tel.iter().position(|(label, _)| label.as_deref() == Some("Shift")).expect("the phone pad's plane key");
        for name in ["numeric", "decimal"] {
            let pad = keys(name);
            assert_eq!(pad.len(), tel.len(), "iOS {version} {name}: same key count as the phone pad");
            if name == "numeric" {
                assert_eq!(pad[slot], (None, None), "iOS {version}: the number pad's blank key got a label; retake the captures");
            }
        }
        // And the rule still tells them apart with that key labeled: it would read a phone pad.
        let mut labeled = keys("numeric");
        labeled[slot].0 = Some("Blank".to_owned());
        let kids: Vec<Value> = labeled
            .iter()
            .enumerate()
            .map(|(i, (l, id))| json!({"key": format!("k{i}"), "role": "button", "label": l, "identifier": id, "native": {"automation_type": 20}, "children": []}))
            .collect();
        let mut v = ios_keys(&[]);
        v["windows"][0]["root"]["children"][0]["children"] = json!(kids);
        assert_eq!(of_frame(&v).layout, Some(Layout::Phone), "iOS {version}: a labeled blank key reads as a phone pad");
    }
}
