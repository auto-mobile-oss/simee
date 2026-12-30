use serde_json::json;

use super::*;
use crate::wire::{Message, ObserveFrame};

fn act(action: &str, args: Value) -> Result<Act, String> {
    Act::new(12, "ffffffff0000002a", action, &args)
}

#[test]
fn a_plain_action_sends_its_name_and_no_bundle() {
    let a = act("click", Value::Null).expect("click");
    assert_eq!(a.request(), json!({"op": "act", "window": 12, "key": "ffffffff0000002a", "action": "click", "bundle": []}));
    assert_eq!(act("scroll_forward", json!({})).expect("scroll").performs, "scroll_forward");
}

#[test]
fn expect_guards_the_node_by_what_observe_showed() {
    let a = act("click", Value::Null).expect("click").expecting(&json!({"label": "Battery", "identifier": null})).expect("expect");
    let r = a.request();
    assert_eq!(r["expect"], json!({"label": "Battery", "identifier": null}), "sent as given, null meaning none");
    let none = act("click", Value::Null).expect("click").expecting(&Value::Null).expect("no guard");
    assert!(none.request().get("expect").is_none(), "no guard sends no expect");
    let err = |v: Value| act("click", Value::Null).expect("click").expecting(&v).expect_err("refused");
    assert!(err(json!({})).contains("`expect` is empty"));
    assert!(err(json!({"text": "x"})).contains("no field `text`"));
    assert!(err(json!({"label": 3})).contains("`expect.label` must be a string or null"));
    assert!(err(json!("Battery")).contains("must be an object"));
    let e = err(json!("hunter2"));
    assert!(e.contains("not a string") && !e.contains("hunter2"), "a value is never echoed: {e}");
}

#[test]
fn set_text_sends_its_text_as_a_char_sequence() {
    let a = act("set_text", json!({"text": "wifi"})).expect("set_text");
    assert_eq!(a.bundle, [json!({"key": "ACTION_ARGUMENT_SET_TEXT_CHARSEQUENCE", "type": "chars", "value": "wifi"})]);
    // An empty text is a text.
    assert_eq!(act("set_text", json!({"text": ""})).expect("empty").bundle[0]["value"], "");
    assert!(act("set_text", json!({})).expect_err("no text").contains("needs `args.text`"));
    assert!(act("set_text", json!({"text": 3})).expect_err("a number").contains("must be a string"));
}

#[test]
fn clear_text_is_set_text_with_no_text() {
    let a = act("clear_text", Value::Null).expect("clear");
    assert_eq!((a.action.as_str(), a.performs.as_str()), ("clear_text", "set_text"));
    assert_eq!(a.request()["action"], "set_text");
    assert_eq!(a.bundle, [json!({"key": "ACTION_ARGUMENT_SET_TEXT_CHARSEQUENCE", "type": "chars", "value": ""})]);
    assert!(act("clear_text", json!({"text": "x"})).expect_err("args").contains("no argument `text`"));
}

#[test]
fn arguments_are_typed_and_checked() {
    let sel = act("set_selection", json!({"start": 0, "end": 4})).expect("selection");
    assert_eq!(sel.bundle[0], json!({"key": "ACTION_ARGUMENT_SELECTION_START_INT", "type": "int", "value": 0}));
    assert_eq!(sel.bundle[1]["value"], 4);
    assert!(act("set_selection", json!({"start": 0})).expect_err("no end").contains("args.end"));
    assert!(act("set_selection", json!({"start": 0.5, "end": 1})).expect_err("fraction").contains("whole number"));
    assert!(act("set_selection", json!({"start": 1_i64 << 40, "end": 1})).expect_err("huge").contains("32-bit"));
    let progress = act("set_progress", json!({"value": 0.25})).expect("progress");
    assert_eq!(progress.bundle[0]["type"], "float");
    // Granularity by name or by number; a direction by name.
    let word = act("next_at_movement_granularity", json!({"granularity": "word", "extend_selection": true})).expect("word");
    assert_eq!((word.bundle[0]["value"].clone(), word.bundle[1]["value"].clone()), (json!(2), json!(true)));
    assert_eq!(act("next_at_movement_granularity", json!({"granularity": 8})).expect("8").bundle[0]["value"], 8);
    assert!(act("next_at_movement_granularity", json!({"granularity": 3})).expect_err("3").contains("one of character"));
    assert_eq!(act("scroll_in_direction", json!({"direction": "down"})).expect("down").bundle[0]["value"], 130);
    // Optional arguments may be left out.
    assert!(act("press_and_hold", Value::Null).expect("hold").bundle.is_empty());
}

#[test]
fn unknown_actions_arguments_and_shapes_are_refused() {
    assert!(act("tap", Value::Null).expect_err("tap").contains("unknown action `tap`"));
    assert!(act("click", json!({"x": 1})).expect_err("extra").contains("takes no argument `x` (its arguments: none)"));
    assert!(act("click", json!([1])).expect_err("array").contains("must be an object"));
    let e = act("click", json!("hunter2")).expect_err("string");
    assert!(e.contains("not a string") && !e.contains("hunter2"), "{e}");
    let e = act("set_text", json!({"text": 3})).expect_err("number");
    assert!(e.contains("not a number"), "{e}");
    assert!(Act::new(1, "", "click", &Value::Null).expect_err("empty key").contains("`key` is empty"));
    assert!(act("custom:", Value::Null).expect_err("bare custom").contains("label or numeric id"));
}

#[test]
fn custom_actions_go_by_label_or_id() {
    assert_eq!(act("custom:Archive", Value::Null).expect("label").request()["action"], "custom:Archive");
    assert_eq!(act("custom:2131230800", Value::Null).expect("id").performs, "custom:2131230800");
    assert!(act("custom:Archive", json!({"text": "x"})).is_err());
}

#[test]
fn global_actions_send_their_stable_ids() {
    let back = Global::new("back").expect("back");
    assert_eq!(back.request(), json!({"op": "global", "action": "back", "id": 1}));
    assert_eq!(Global::new("home").expect("home").id, 2);
    assert_eq!(Global::new("recents").expect("recents").id, 3);
    assert_eq!(Global::new("notifications").expect("notifications").id, 4);
    assert_eq!(Global::new("quick_settings").expect("qs").id, 5);
    assert_eq!(Global::new("power_dialog").expect("power").id, 6);
    assert_eq!(Global::new("lock_screen").expect("lock").id, 8);
    assert!(Global::new("crash").expect_err("unknown").contains("one of back, home, recents"));
}

#[test]
fn the_tables_have_no_duplicates() {
    let mut names: Vec<&str> = NODE_ACTIONS.iter().map(|(n, _)| *n).collect();
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), NODE_ACTIONS.len());
    let mut ids: Vec<i32> = GLOBAL_ACTIONS.iter().map(|(_, id, _)| *id).collect();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), GLOBAL_ACTIONS.len());
}

#[test]
fn the_answer_parses_as_acted() {
    assert_eq!(
        Message::parse(br#"{"t":"acted","accepted":true,"offered":false}"#),
        Ok(Message::Acted(Acted { accepted: true, offered: Some(false), held: None }))
    );
    assert_eq!(
        Message::parse(br#"{"t":"acted","accepted":false}"#),
        Ok(Message::Acted(Acted { accepted: false, offered: None, held: None }))
    );
    assert_eq!(
        Message::parse(br#"{"t":"error","code":"stale","msg":"no node `k` in window 3"}"#),
        Ok(Message::Error { code: "stale".into(), msg: "no node `k` in window 3".into() })
    );
}

fn node(key: &str, b: [i32; 4], flags: &[&str], children: Value) -> Value {
    json!({
        "key": key, "role": "group", "bounds": {"x": b[0], "y": b[1], "width": b[2], "height": b[3]},
        "actions": [], "native": {"flags": flags}, "children": children
    })
}

fn window(id: i64, layer: i64, b: [i32; 4], root: Value) -> Value {
    json!({
        "id": id, "kind": "app", "bounds": {"x": b[0], "y": b[1], "width": b[2], "height": b[3]}, "display": 0,
        "layer": layer, "active": true, "focused": true, "pip": false, "hash": "0", "root": root
    })
}

fn frame(windows: Vec<Value>) -> ObserveFrame {
    frame_on("android", windows)
}

fn frame_on(platform: &str, windows: Vec<Value>) -> ObserveFrame {
    ObserveFrame::from_value(&json!({
        "wire": 1, "frame": "observe", "platform": platform, "device": "d", "epoch": "e", "seq": 1, "captured_ns": 0,
        "device_uptime_ms": 0, "source": "uiautomation", "read_ms": 0, "displays": [], "focus": null, "windows": windows
    }))
    .expect("frame")
}

#[test]
fn hit_test_finds_the_deepest_visible_node_in_the_top_window() {
    let v = ["visible_to_user"];
    let app = window(
        1,
        1,
        [0, 0, 100, 200],
        node(
            "root",
            [0, 0, 100, 200],
            &v,
            json!([
                node("list", [0, 0, 100, 100], &v, json!([node("row", [0, 0, 100, 50], &v, json!([]))])),
                // Drawn after `list` and over it: on top.
                node("fab", [80, 80, 20, 20], &v, json!([])),
                // Not visible to the user: passed over.
                node("hidden", [0, 100, 100, 100], &[], json!([])),
            ]),
        ),
    );
    let keyboard = window(2, 5, [0, 150, 100, 50], node("kb", [0, 150, 100, 50], &v, json!([])));
    let f = frame(vec![app, keyboard]);
    let at = |x, y| hit_test(&f, 0, x, y).map(|(w, n)| (w.id, n.key.clone()));
    assert_eq!(at(10, 10), Some((1, "row".into())));
    assert_eq!(at(10, 70), Some((1, "list".into())));
    assert_eq!(at(90, 90), Some((1, "fab".into())));
    assert_eq!(at(10, 120), Some((1, "root".into())), "a hidden node isn't hit");
    assert_eq!(at(10, 160), Some((2, "kb".into())), "the higher layer is on top");
    assert_eq!(at(500, 10), None);
    assert_eq!(hit_test(&f, 1, 10, 10), None, "another display");
}

#[test]
fn hit_test_finds_an_ios_secure_field_whose_only_flag_is_password() {
    // #4508: an iOS reader sends `flags: ["password"]` for a secure field and no `visible_to_user`.
    let secure = |flags: &[&str]| {
        window(1, 1, [0, 0, 100, 200], node("root", [0, 0, 100, 200], &[], json!([node("pw", [10, 10, 80, 30], flags, json!([]))])))
    };
    let ios = frame_on("ios", vec![secure(&["password"])]);
    assert_eq!(hit_test(&ios, 0, 20, 20).map(|(_, n)| n.key.clone()), Some("pw".into()), "the field, not what is under it");
    assert_eq!(hit_test(&ios, 0, 20, 100).map(|(_, n)| n.key.clone()), Some("root".into()));
    // Neighboring behavior: Android's reader lists `visible_to_user`, and a node without it is passed over.
    let android = frame_on(
        "android",
        vec![window(
            1,
            1,
            [0, 0, 100, 200],
            node("root", [0, 0, 100, 200], &["visible_to_user"], json!([node("pw", [10, 10, 80, 30], &["password"], json!([]))])),
        )],
    );
    assert_eq!(
        hit_test(&android, 0, 20, 20).map(|(_, n)| n.key.clone()),
        Some("root".into()),
        "a flagged node without visible_to_user is hidden"
    );
}

/// #4749: iOS 27.2's Settings lays a floating bar's container over its whole window, after the list,
/// and a hit test of any row answered it, or the bar's empty views.
#[test]
fn an_ios_bar_container_over_the_window_is_not_what_is_hit() {
    let full = [0, 0, 100, 200];
    let page = |platform, class: &str| {
        let v = ["visible_to_user"];
        let bar = json!([node("host", [0, 10, 100, 190], &v, json!([node("field", [0, 180, 100, 20], &v, json!([]))]))]);
        let mut over = node("over", full, &v, bar);
        over["label"] = json!("Toolbar");
        over["native"]["class"] = json!(class);
        over["children"][0]["children"][0]["role"] = json!("text_field");
        let mut row = node("row", [0, 0, 100, 50], &v, json!([]));
        row["label"] = json!("Wi-Fi");
        let list = node("list", full, &v, json!([row]));
        frame_on(platform, vec![window(1, 1, full, node("root", full, &v, json!([list, over])))])
    };
    let hit = |f: &ObserveFrame, y| hit_test(f, 0, 10, y).map(|(_, n)| n.key.clone());
    let ios = page("ios", "_UIFloatingBarContainerView");
    assert_eq!(hit(&ios, 20), Some("row".into()));
    assert_eq!(hit(&ios, 190), Some("field".into()), "what is on the bar is hit");
    assert_eq!(hit(&ios, 100), Some("host".into()), "where nothing else is, as before");
    assert_eq!(hit(&page("ios", "UIView"), 20), Some("row".into()), "an empty view that says nothing, as `a11y_element` has it");
    assert_eq!(hit(&page("ios", "UIView"), 5), Some("row".into()), "a container as large as the window");
    assert_eq!(hit(&page("android", "_UIFloatingBarContainerView"), 5), Some("over".into()), "Android's order is what is hit");
}

/// iOS 27.2: the keyboard's window and its container are as large as the screen, and an element behind its
/// predictions starts above the keyboard. Every pixel of the app above the keys answered the container.
#[test]
fn an_ios_keyboards_window_is_hit_only_on_its_keyboard() {
    let full = [0, 0, 100, 200];
    let none = json!([]);
    let page = |platform| {
        let v = ["visible_to_user"];
        let mut key = node("key", [10, 150, 10, 10], &v, json!([]));
        key["label"] = json!("g");
        let mut host = node("host", [0, 120, 100, 80], &v, json!([node("behind", [0, 40, 100, 160], &v, none.clone()), key]));
        host["native"]["class"] = json!("UIInputSetHostView");
        let mut keyboard = window(2, 2, full, node("keys", full, &v, json!([node("container", full, &v, json!([host]))])));
        keyboard["kind"] = json!("keyboard");
        let mut ok = node("ok", [0, 50, 100, 20], &v, none.clone());
        ok["label"] = json!("OK");
        frame_on(platform, vec![keyboard, window(1, 1, full, node("root", full, &v, json!([ok])))])
    };
    let hit = |f: &ObserveFrame, x, y| hit_test(f, 0, x, y).map(|(_, n)| n.key.clone());
    let ios = page("ios");
    assert_eq!(hit(&ios, 15, 155), Some("key".into()));
    assert_eq!(hit(&ios, 50, 60), Some("ok".into()));
    assert_eq!(hit(&ios, 50, 10), Some("root".into()));
    assert_eq!(hit(&page("android"), 50, 60), Some("container".into()), "Android's order is what is hit");
}

#[test]
fn a_point_off_the_display_is_refused_and_one_on_it_is_not() {
    let mut f = frame(vec![]);
    f.displays = serde_json::from_value(json!([{"id": 0, "width": 100, "height": 200, "scale": 2.0, "rotation": 0}])).expect("displays");
    assert_eq!(check_point_on_display(&f, 0, 0, 0), Ok(()));
    assert_eq!(check_point_on_display(&f, 0, 99, 199), Ok(()), "the last pixel");
    for (x, y) in [(100, 0), (0, 200), (-1, 5), (99999, 99999)] {
        let e = check_point_on_display(&f, 0, x, y).expect_err("off screen");
        assert!(e.contains("outside display 0") && e.contains("100x200"), "{e}");
    }
    assert_eq!(check_point_on_display(&f, 7, 99999, 1), Ok(()), "a display the frame doesn't list has no size");
}

/// #4559: the hold goes out with the action and its answer comes back typed; a caller's lead is the
/// longest wait for the first event, and the whole hold fits the caller's budget.
#[test]
fn an_action_may_ask_the_server_to_hold_its_answer_until_the_screen_is_quiet() {
    let mut a = Act::new(12, "k", "click", &Value::Null).expect("click");
    a.quiet = Some(Quiet::within(200, 2500));
    assert_eq!(a.request()["quiet"], json!({"first_ms": 200, "quiet_ms": 50, "cap_ms": 500}));
    assert_eq!(Quiet::within(800, 2500), Quiet { first_ms: 800, quiet_ms: 50, cap_ms: 800 }, "a longer lead is waited for");
    assert_eq!(Quiet::within(200, 100), Quiet { first_ms: 100, quiet_ms: 50, cap_ms: 100 }, "never past the budget");
    assert_eq!(
        Message::parse(br#"{"t":"acted","accepted":true,"offered":true,"held":{"ms":80,"changed":true,"quiet":true}}"#),
        Ok(Message::Acted(Acted { accepted: true, offered: Some(true), held: Some(Held { ms: 80, changed: true, quiet: true }) }))
    );
}
