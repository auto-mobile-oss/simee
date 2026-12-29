use serde_json::{Value, json};

use super::*;

fn node(v: Value) -> Node {
    let mut full = json!({"key": "k", "role": "group", "children": []});
    for (k, v) in v.as_object().expect("an object") {
        full[k.as_str()] = v.clone();
    }
    serde_json::from_value(full).expect("a node")
}

fn frame(roots: &[(&str, bool, Value)]) -> ObserveFrame {
    let windows: Vec<Value> = roots
        .iter()
        .enumerate()
        .map(|(i, (kind, active, root))| {
            json!({"id": i, "kind": kind, "bounds": {"x": 0, "y": 0, "width": 100, "height": 100}, "display": 0, "layer": 0,
                "active": active, "focused": active, "pip": false, "hash": "h", "root": root})
        })
        .collect();
    let v = json!({"wire": 1, "frame": "observe", "platform": "android", "epoch": "e", "seq": 1, "device_uptime_ms": 0,
        "source": "test", "read_ms": 0, "displays": [], "windows": windows});
    ObserveFrame::from_value(&v).expect("a frame")
}

fn says(reader: Reader, v: Value) -> String {
    announcement(reader, &node(v)).text
}

#[test]
fn each_action_has_the_readers_own_gesture() {
    let name = |r, n| gesture(r, n).map(Gesture::name);
    for r in [Reader::TalkBack, Reader::VoiceOver] {
        assert_eq!(name(r, Nav::Next).as_deref(), Some("swipe_right"));
        assert_eq!(name(r, Nav::Previous).as_deref(), Some("swipe_left"));
        assert_eq!(name(r, Nav::Activate).as_deref(), Some("double_tap"));
    }
    assert_eq!(name(Reader::TalkBack, Nav::ScrollForward).as_deref(), Some("2_finger_swipe_up"));
    assert_eq!(name(Reader::VoiceOver, Nav::ScrollBackward).as_deref(), Some("3_finger_swipe_down"));
    assert_eq!(name(Reader::VoiceOver, Nav::First).as_deref(), Some("4_finger_tap_top"));
    assert_eq!(name(Reader::TalkBack, Nav::First), None);
    for n in Nav::ALL {
        assert_eq!(Nav::parse(n.as_str()), Ok(n));
    }
    assert!(Nav::parse("prev").expect_err("unknown").contains("next, previous, activate"));
}

#[test]
fn talkback_says_state_name_role_then_disabled_and_hint() {
    let t = |v| says(Reader::TalkBack, v);
    assert_eq!(t(json!({"role": "switch", "label": "Wi-Fi", "checked": true})), "On, Wi-Fi, Switch");
    assert_eq!(t(json!({"role": "checkbox", "label": "Agree", "checked": false})), "Not checked, Agree, Checkbox");
    assert_eq!(t(json!({"role": "button", "label": "Send", "enabled": false})), "Send, Button, Disabled");
    assert_eq!(t(json!({"role": "text", "label": "Account", "heading": true})), "Account, Heading");
    assert_eq!(t(json!({"role": "tab", "label": "Home", "selected": true})), "Selected, Home, Tab");
    assert_eq!(t(json!({"role": "text_field", "label": "Name", "value": "Ada", "hint": "Your name"})), "Ada, Name, Edit box, Your name");
    assert_eq!(t(json!({"role": "text_field", "hint": "Email"})), "Edit box, Email");
    // The node's own words for its state stand in for the framework's.
    assert_eq!(
        t(
            json!({"role": "switch", "label": "Wi-Fi", "value": "Connecting", "checked": true, "native": {"state_description": "Connecting"}})
        ),
        "Connecting, Wi-Fi, Switch"
    );
}

#[test]
fn a_container_with_no_words_says_what_the_nodes_below_it_do() {
    let row = json!({"role": "list_item", "native": {"flags": ["clickable"]}, "children": [
        {"key": "a", "role": "text", "label": "Bluetooth", "children": []},
        {"key": "g", "role": "group", "children": [{"key": "b", "role": "text", "label": "On", "children": []}]},
        {"key": "c", "role": "button", "label": "More", "native": {"flags": ["clickable"]}, "children": []},
        {"key": "d", "role": "text", "label": "Hidden", "visible": false, "children": []}]});
    assert_eq!(says(Reader::TalkBack, row.clone()), "Bluetooth, On", "not the button, a stop of its own, nor what isn't shown");
    assert_eq!(announcement(Reader::TalkBack, &node(row)).label.as_deref(), Some("Bluetooth, On"));
    assert!(announcement(Reader::TalkBack, &node(json!({}))).is_empty());
}

/// The words TalkBack 16 logs as it lands on Settings' location row (its tree, cut down).
#[test]
fn a_row_that_holds_a_switch_says_its_state_and_role_too() {
    let row = |toggle: Value| {
        json!({"native": {"flags": ["clickable", "focusable"]}, "children": [
            {"key": "a", "role": "group", "children": [{"key": "b", "role": "text", "label": "Use location", "children": []}]}, toggle]})
    };
    let held = json!({"key": "c", "role": "switch", "checked": true, "children": [],
        "native": {"flags": ["checkable", "checked"], "state_description": "ON"}});
    let a = announcement(Reader::TalkBack, &node(row(held)));
    assert_eq!(a.text, "Use location, ON, Switch");
    assert_eq!((a.label.as_deref(), a.value.as_deref(), a.role), (Some("Use location"), Some("ON"), Some("Switch")));
    let plain = json!({"key": "c", "role": "checkbox", "checked": false, "children": [], "native": {"flags": ["checkable"]}});
    let a = announcement(Reader::TalkBack, &node(row(plain)));
    assert_eq!((a.text.as_str(), a.state, a.role), ("Use location, Not checked, Checkbox", Some("Not checked"), Some("Checkbox")));
    // A switch that is a stop of its own speaks for itself.
    let own = json!({"key": "c", "role": "switch", "checked": true, "children": [], "native": {"flags": ["checkable", "clickable"]}});
    let a = announcement(Reader::TalkBack, &node(row(own)));
    assert_eq!((a.text.as_str(), a.value, a.role), ("Use location", None, None));
}

#[test]
fn voiceover_says_label_value_trait_and_hint() {
    let v = |j| says(Reader::VoiceOver, j);
    assert_eq!(v(json!({"role": "switch", "label": "Wi-Fi", "value": "1", "checked": true})), "Wi-Fi, on, switch button");
    assert_eq!(
        v(json!({"role": "button", "label": "Send", "enabled": false, "native": {HINT: "Sends it"}})),
        "Send, dimmed, button, Sends it"
    );
    assert_eq!(v(json!({"role": "tab", "label": "Home", "selected": true})), "selected, Home, tab");
    assert_eq!(v(json!({"role": "slider", "label": "Volume", "value": "50%"})), "Volume, 50%, adjustable");
    assert_eq!(v(json!({"role": "text", "label": "Account", "heading": true})), "Account, heading");
    // An empty field reads its placeholder; a filled one its text.
    assert_eq!(v(json!({"role": "text_field", "label": "Name", "value": "", "hint": "Your name"})), "Name, Your name, text field");
    assert_eq!(v(json!({"role": "text_field", "label": "Name", "value": "Ada", "hint": "Your name"})), "Name, Ada, text field");
    let search = json!({"role": "text_field", "label": "Search", "hint": "Search", "native": {"traits": trait_bit::SEARCH_FIELD}});
    assert_eq!(v(search), "Search, search field", "a placeholder that is the label is said once");
}

#[test]
fn the_focus_is_the_flagged_node_and_a_move_is_another_key_or_label() {
    let root = |at: &str, label: &str, value: &str| {
        let n = |key: &str| {
            let flags = if key == at { json!(["focusable", FOCUS_FLAG]) } else { json!(["focusable"]) };
            json!({"key": key, "role": "button", "label": label, "value": value, "native": {"flags": flags}, "children": []})
        };
        json!({"key": "root", "role": "group", "children": [n("a"), n("b")]})
    };
    let at = |k: &str, l: &str, v: &str| {
        frame(&[("system", false, json!({"key": "s", "role": "group", "children": []})), ("app", true, root(k, l, v))])
    };
    let f = at("b", "Row", "1");
    let (w, n) = focused(&f).expect("focused");
    assert_eq!((w.id, n.key.as_str()), (1, "b"));
    assert_eq!(stop(&f), stop(&at("b", "Row", "2")), "a value that changes is no move");
    assert_ne!(stop(&f), stop(&at("a", "Row", "1")));
    assert_ne!(stop(&f), stop(&at("b", "Other row", "1")), "a recycled row");
    assert_eq!(stop(&at("none", "Row", "1")), None);
    // The content's signature is blind to the focus and sees a value.
    assert_eq!(signature(&f), signature(&at("a", "Row", "1")));
    assert_ne!(signature(&f), signature(&at("b", "Row", "2")));
    let bar = |label: &str| frame(&[("status_bar", false, json!({"key": "c", "role": "text", "label": label, "children": []}))]);
    assert_eq!(signature(&bar("9:41")), signature(&bar("9:42")), "the clock is no change");
    let v = describe(Reader::TalkBack, w, n);
    assert_eq!((&v["window"], &v["key"], &v["label"], &v["spoken_role"]), (&json!(1), &json!("b"), &json!("Row"), &json!("Button")));
}

#[test]
fn the_first_stop_is_the_active_windows_first_element_that_speaks() {
    let stop = |key: &str, label: Option<&str>, more: Value| {
        let mut n = json!({"key": key, "role": "text", "label": label, "actions": ["accessibility_focus"],
            "bounds": {"x": 0, "y": 0, "width": 10, "height": 10}, "children": []});
        for (k, v) in more.as_object().expect("an object") {
            n[k.as_str()] = v.clone();
        }
        n
    };
    let list = json!({"key": "list", "role": "list", "label": "Messages", "actions": ["accessibility_focus"],
        "bounds": {"x": 0, "y": 0, "width": 10, "height": 10}, "children": [
            stop("empty", None, json!({})),
            stop("flat", Some("Flat"), json!({"bounds": {"x": 0, "y": 0, "width": 10, "height": 0}})),
            stop("hidden", Some("Hidden"), json!({"visible": false})),
            stop("title", Some("Inbox"), json!({})),
            stop("row", Some("A row"), json!({}))]});
    let f = frame(&[("app", false, stop("behind", Some("Behind"), json!({}))), ("app", true, list)]);
    assert_eq!(first_stop(&f).map(|(w, n)| (w.id, n.key.as_str())), Some((1, "title")));
    // The one that has the focus offers to clear it: it is still the first.
    let on = stop("title", Some("Inbox"), json!({"actions": ["clear_accessibility_focus"]}));
    let f = frame(&[("app", true, json!({"key": "g", "role": "group", "children": [on, stop("row", Some("A row"), json!({}))]}))]);
    assert_eq!(first_stop(&f).map(|(_, n)| n.key.as_str()), Some("title"));
    assert!(first_stop(&frame(&[("keyboard", true, stop("q", Some("q"), json!({})))])).is_none());
}

#[test]
fn an_identity_tells_a_moved_row_from_a_moved_focus() {
    let at = |key: &str, label: &str, element: Option<&str>| {
        let mut n = json!({"key": key, "role": "button", "label": label, "native": {"flags": [FOCUS_FLAG]}, "children": []});
        if let Some(e) = element {
            n["native"][ELEMENT] = json!(e);
        }
        stop(&frame(&[("app", true, n)]))
    };
    let moved = |a: &Option<Stop>, b: &Option<Stop>, changed| went(a.as_ref(), b.as_ref(), changed);
    let row = at("row[1]", "Row", Some("e1"));
    assert!(!moved(&row, &at("row[2]", "Row", Some("e1")), true), "a row put in above it moved its key, not the focus");
    assert!(moved(&row, &at("row[1]", "Row", Some("e2")), true), "a list of rows with one label scrolled under it");
    assert!(!moved(&row, &at("row[1]", "Row", Some("e2")), false), "rebuilt on a screen that didn't change");
    assert!(moved(&row, &at("row[2]", "Row", Some("e2")), false));
    // Android names no identity: the key and the label tell.
    let row = at("row[1]", "Row", None);
    assert!(!moved(&row, &at("row[1]", "Row", None), true));
    assert!(moved(&row, &at("row[1]", "Other", None), false) && moved(&None, &row, false) && !moved(&row, &None, true));
}

fn capture() -> (Observation, crate::ios_ax::Screen) {
    use crate::ios_ax::{Reply, Screen, parse};
    let capture = include_str!("../testdata/a11y-axserver-alert-ios26.5.json");
    let screen = Screen { scale: 3.0, width_px: 1206, height_px: 2622 };
    let Ok(Reply::Observation(o)) = parse(capture.as_bytes(), screen) else { panic!("an observation") };
    (o, screen)
}

#[test]
fn the_ios_helpers_answer_names_the_element_or_why_it_cant() {
    let parse = |v: Value| parse_focus(v.to_string().as_bytes());
    let process =
        |pid: i32, elements: u64, answered: u64, e: i64| json!({"pid": pid, "elements": elements, "answered": answered, "ax_error": e});
    let answer = |ax: Value, late: bool, processes: &[Value]| {
        parse(json!({"t": "reader_focus", "ax": ax, "hint": "Opens it", "processes": processes, "late": late})).expect("an answer")
    };
    let (mut o, _) = capture();
    // An app in front of SpringBoard's plain windows.
    let (app, board) = (11, 22);
    o.windows.truncate(2);
    assert_eq!(o.windows.len(), 2);
    for (w, pid, kind) in [(0, app, WindowKind::Application), (1, board, WindowKind::System)] {
        o.windows[w].pid = pid;
        o.windows[w].kind = kind;
        o.windows[w].bundle_id = Some(format!("com.example.p{pid}"));
    }
    let said = answer(json!("{pid=1} {uid=2}"), false, &[process(app, 9, 4, -25205)]);
    assert_eq!((said.ax_id.as_deref(), said.hint.as_deref()), (Some("{pid=1} {uid=2}"), Some("Opens it")));
    assert_eq!(said.unread(&o), None, "found, whatever the others said");
    let none = answer(Value::Null, false, &[process(app, 9, 9, 0), process(board, 5, 5, 0)]);
    assert_eq!(none.unread(&o), None, "asked, and none has it");
    // SpringBoard answers no for each of its elements, and the app's all fail.
    let mixed = answer(Value::Null, false, &[process(board, 5, 5, 0), process(app, 9, 0, -25204)]);
    let why = mixed.unread(&o).expect("not the end of the screen");
    assert!(why.contains("9 of the 9 elements of com.example.p11") && why.contains("-25204"), "{why}");
    let one = answer(Value::Null, true, &[process(app, 9, 8, 0)]);
    assert!(one.unread(&o).is_some_and(|w| w.contains("1 of the 9") && w.contains("the time ran out")));
    let behind = answer(Value::Null, false, &[process(board, 5, 0, -25204), process(app, 9, 9, 0)]);
    assert_eq!(behind.unread(&o), None, "SpringBoard is behind the app");
    o.windows[1].kind = WindowKind::Alert;
    assert!(behind.unread(&o).is_some(), "but its alert is in front");
    o.windows.remove(0);
    o.windows[0].kind = WindowKind::System;
    assert!(behind.unread(&o).is_some(), "and so is the home screen");
    let refused = |v: Value| parse(v).expect_err("refused");
    assert!(refused(json!({"t": "reader_focus", "ax": null, "processes": []})).contains("no element"));
    assert!(refused(json!({"t": "reader_focus", "ax": null, "processes": [{"pid": 1}]})).contains("each process"));
    // A helper from before the op.
    assert!(refused(json!({"t": "error", "code": "bad_request", "message": "unknown op"})).contains("unknown op"));
    assert!(parse_focus(b"nope").is_err());
    let request: Value = serde_json::from_slice(&focus_request(Duration::from_secs(5))).expect("JSON");
    assert_eq!(request, json!({"op": "reader_focus", "timeout_ms": 5000}));
}

#[test]
fn an_ios_focus_is_marked_on_the_read_as_androids_is() {
    use crate::ios_wire::{Read, observe_frame};
    let (mut o, screen) = capture();
    fn button(n: &crate::A11yNode) -> Option<&crate::A11yNode> {
        if n.role == Role::Button && n.label.is_some() { Some(n) } else { n.children.iter().find_map(button) }
    }
    let (label, ax_id) = o
        .windows
        .iter()
        .find_map(|w| button(&w.root))
        .map(|n| (n.label.clone(), n.native["ax_id"].as_str().map(str::to_owned)))
        .expect("a button");
    assert!(!mark_focus(&mut o, &IosFocus::default()), "no element has it");
    assert!(!mark_focus(&mut o, &IosFocus { ax_id: Some("{pid=0} {uid=0}".into()), ..IosFocus::default() }), "not in the read");
    assert!(mark_focus(&mut o, &IosFocus { ax_id: ax_id.clone(), hint: Some("Lets it".into()), ..IosFocus::default() }));
    let read = Read {
        device: "UDID-1",
        epoch: "e",
        seq: 1,
        captured_ns: 1,
        device_uptime_ms: 1,
        rotation: 0,
        rotation_error: None,
        turning: false,
        safe_area: None,
    };
    let f = ObserveFrame::from_value(&observe_frame(&o, screen, &read)).expect("typed");
    let (_, n) = focused(&f).expect("the marked element in the frame");
    assert_eq!(n.label, label);
    assert_eq!(stop(&f).expect("a stop").element, ax_id, "the identity crosses into the frame with the mark");
    let a = announcement(Reader::VoiceOver, n);
    assert_eq!((a.role, a.hint.as_deref()), (Some("button"), Some("Lets it")));
}
