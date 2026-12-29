use serde_json::{Value, json};

use super::*;
use crate::act::Act;
use crate::wire::{Frame, ObserveFrame, Window};

/// `READ` on an API 36 emulator (720x1280, 320 dpi) showing Settings' main list.
const SETTINGS: &str = include_str!("../testdata/a11y-uiautomator-read-api36-settings.txt");
/// The same device in Settings' search, its field focused and showing its hint.
const SEARCH: &str = include_str!("../testdata/a11y-uiautomator-read-api36-search.txt");
/// A compressed API 34 dump with nothing before it.
const API34: &str = include_str!("../testdata/a11y-uiautomator-api34-settings.xml");

fn read() -> StockRead {
    StockRead { device: "emulator-5558".into(), epoch: "stock-0001".into(), seq: 3, captured_ns: 77, read_ms: 2024 }
}

fn frame_of(text: &str) -> Value {
    observe_frame(&split_read(text), &read()).expect("a frame")
}

fn nodes(frame: &Value) -> Vec<Value> {
    fn walk(n: &Value, out: &mut Vec<Value>) {
        out.push(n.clone());
        for c in n["children"].as_array().into_iter().flatten() {
            walk(c, out);
        }
    }
    let mut out = Vec::new();
    for w in frame["windows"].as_array().expect("windows") {
        walk(&w["root"], &mut out);
    }
    out
}

/// Older dumps: before API 34 a dump has no `hint`, `drawing-order` or `display-id`.
fn as_api_29_to_33(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = [" hint=\"", " drawing-order=\"", " display-id=\""].iter().filter_map(|a| rest.find(a)).min() {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        let open = after.find('"').expect("an attribute") + 1;
        let close = after[open..].find('"').expect("its end") + open + 1;
        rest = &after[close..];
    }
    out.push_str(rest);
    out
}

#[test]
fn the_read_splits_into_uptime_size_density_and_dump() {
    let p = split_read(SETTINGS);
    assert_eq!((p.uptime_ms, p.size, p.density), (Some(75_240), Some((720, 1280)), Some(320)));
    assert!(p.xml.starts_with("<?xml") && p.xml.contains("</hierarchy>"), "{}", &p.xml[..40]);
    let over = split_read(
        "1.5 3.0\nPhysical size: 1080x2400\nOverride size: 720x1600\nPhysical density: 420\nOverride density: 280\n<hierarchy/>",
    );
    assert_eq!((over.uptime_ms, over.size, over.density), (Some(1500), Some((720, 1600)), Some(280)), "an override is what shows");
    let bare = split_read(API34);
    assert_eq!((bare.uptime_ms, bare.size, bare.density), (None, None, None));
}

#[test]
fn a_dump_is_an_observe_frame_a_receiver_accepts() {
    let v = frame_of(SETTINGS);
    let frame = ObserveFrame::from_value(&v).expect("typed");
    Frame::new(&v).expect("hashes, focus and windows check out");
    assert_eq!((frame.wire, frame.frame.as_str(), frame.platform.as_str()), (1, "observe", "android"));
    assert_eq!((frame.device.as_str(), frame.epoch.as_str(), frame.seq, frame.captured_ns), ("emulator-5558", "stock-0001", 3, 77));
    assert_eq!((frame.source.as_str(), frame.read_ms, frame.device_uptime_ms), ("uiautomator", 2024, 75_240));
    assert_eq!(v["displays"], json!([{"id": 0, "width": 720, "height": 1280, "scale": 2.0, "rotation": 0}]));
    // What a dump can't give is left out, not made up.
    for absent in ["automation", "errors", "keyboard", "backend_used"] {
        assert!(v.get(absent).is_none(), "{absent}: {v}");
    }
    assert_eq!(frame.windows.len(), 1, "a dump is the active window");
    let w = &frame.windows[0];
    assert_eq!((w.kind.as_str(), w.app.as_deref(), w.pid, w.title.as_deref()), ("app", Some("com.android.settings"), None, None));
    assert_eq!((w.layer, w.active, w.focused, w.pip, w.display), (1, true, true, false, 0));
    assert_eq!(w.bounds, Bounds { x: 0, y: 0, width: 720, height: 1280 });
}

#[test]
fn nodes_are_keyed_by_path_in_pre_order_with_the_natives_shape() {
    let v = frame_of(SETTINGS);
    let all = nodes(&v);
    assert_eq!(all.len(), 57);
    for (i, n) in all.iter().enumerate() {
        assert_eq!(n["order"], i, "{n}");
        assert_eq!(n["key"], format!("p{}", n["id"].as_str().expect("id")), "a path key, as natively without a source id");
        assert!(n.get("heading").is_none(), "a dump has no heading flag: {n}");
        let flags = n["native"]["flags"].as_array().expect("flags");
        let shown = n["bounds"]["width"].as_i64() > Some(0) && n["bounds"]["height"].as_i64() > Some(0);
        assert_eq!(flags.contains(&json!("visible_to_user")), shown, "a row scrolled out has an empty box: {n}");
        for (k, field) in n.as_object().expect("node") {
            assert!(!field.is_null(), "nulls are left out as natively: {k} of {n}");
        }
    }
    let hidden: Vec<&Value> = all.iter().filter(|n| n["bounds"]["height"] == 0).collect();
    assert_eq!(hidden.len(), 5, "the row below the list's edge and its four children");
    assert_eq!(all[0]["key"], "p0");
    assert_eq!(all[1]["key"], "p0.0");
    let list = all.iter().find(|n| n["identifier"] == "com.android.settings:id/recycler_view").expect("the list");
    assert_eq!(list["role"], "list");
    assert_eq!(list["actions"], json!(["focus", "scroll_forward", "scroll_backward"]));
    assert_eq!(list["native"]["class"], "androidx.recyclerview.widget.RecyclerView");
    assert!(list["native"]["flags"].as_array().expect("flags").contains(&json!("scrollable")));
    let search = all.iter().find(|n| n["identifier"] == "com.android.settings:id/search_action_bar").expect("search bar");
    assert_eq!(search["actions"], json!(["focus", "click"]));
    assert_eq!(search["bounds"], json!({"x": 32, "y": 64, "width": 656, "height": 144}));
    assert!(search["native"]["drawing-order"].is_number(), "API 34+ dumps the drawing order: {search}");
    assert_eq!(v["focus"], Value::Null, "nothing focused on the list");
}

#[test]
fn a_focused_field_is_the_frames_focus_with_its_text_as_value() {
    let v = frame_of(SEARCH);
    Frame::new(&v).expect("valid");
    let window = v["windows"][0]["id"].clone();
    let all = nodes(&v);
    let field = all.iter().find(|n| n["role"] == "text_field").expect("the field");
    assert_eq!(v["focus"], json!({"window": window, "node": field["key"]}));
    assert_eq!((field["value"].as_str(), field["hint"].as_str()), (Some("Search settings"), Some("Search settings")));
    assert!(field.get("label").is_none(), "a field's text is its value: {field}");
    assert_eq!(field["actions"], json!(["click", "long_click", "set_text"]), "focused: no focus action");
    assert_eq!(field["native"]["text"], "Search settings");
    let back = all.iter().find(|n| n["label"] == "Back").expect("back");
    assert_eq!((back["role"].as_str(), back["native"]["desc"].as_str()), (Some("button"), Some("Back")));
}

#[test]
fn dumps_from_api_29_to_36_convert() {
    for (api, text) in [("29-33", as_api_29_to_33(SETTINGS)), ("36", SETTINGS.to_owned())] {
        let v = frame_of(&text);
        Frame::new(&v).unwrap_or_else(|e| panic!("API {api}: {e}"));
        assert_eq!(nodes(&v).len(), 57, "API {api}");
    }
    let old = frame_of(&as_api_29_to_33(SEARCH));
    let field = nodes(&old).into_iter().find(|n| n["role"] == "text_field").expect("field");
    assert!(field.get("hint").is_none() && field["native"].get("drawing-order").is_none(), "before API 34 a dump has neither: {field}");
    // A compressed API 34 dump with nothing before it: the display is its windows' box at 160 dpi.
    let v = frame_of(API34);
    Frame::new(&v).expect("valid");
    assert_eq!(v["displays"], json!([{"id": 0, "width": 1080, "height": 2400, "scale": 1.0, "rotation": 0}]));
    assert_eq!(v["device_uptime_ms"], 0);
}

#[test]
fn a_turned_display_swaps_wm_sizes_and_windows_keep_their_ids() {
    let turned = SETTINGS.replace("<hierarchy rotation=\"0\">", "<hierarchy rotation=\"1\">");
    let v = frame_of(&turned);
    assert_eq!((v["displays"][0]["width"].as_i64(), v["displays"][0]["height"].as_i64()), (Some(1280), Some(720)));
    assert_eq!(v["displays"][0]["rotation"], 1);
    let id = window_id(0, Some("com.android.settings"), "android.widget.FrameLayout");
    assert_eq!(frame_of(SETTINGS)["windows"][0]["id"], id, "the same window has the same id read to read");
    assert_eq!(v["windows"][0]["id"], id);
}

#[test]
fn window_kinds_follow_the_native_rules_where_a_dump_can() {
    let dump = |package: &str, id: &str| {
        format!(
            "<hierarchy rotation=\"0\"><node class=\"android.widget.FrameLayout\" package=\"{package}\" bounds=\"[0,0][100,100]\" \
             enabled=\"true\"><node class=\"android.widget.Button\" package=\"{package}\" resource-id=\"{id}\" clickable=\"true\" \
             bounds=\"[0,0][50,50]\"/></node><node class=\"android.widget.FrameLayout\" package=\"com.example\" bounds=\"[0,0][100,100]\"/></hierarchy>"
        )
    };
    let kinds = |text: &str| {
        let v = frame_of(text);
        Frame::new(&v).expect("valid");
        v["windows"].as_array().expect("windows").iter().map(|w| w["kind"].as_str().unwrap_or_default().to_owned()).collect::<Vec<_>>()
    };
    assert_eq!(kinds(&dump("com.example.app", "android:id/button1")), ["alert", "app"]);
    assert_eq!(
        kinds(&dump("com.google.android.permissioncontroller", "com.google.android.permissioncontroller:id/grant_dialog")),
        ["alert", "app"]
    );
    assert_eq!(kinds(&dump("com.android.systemui", "com.android.systemui:id/clock")), ["system", "app"]);
    // SystemUI's siblings are system windows too, as AutoMobile's prefix test has them (#4503): the
    // accessibility menu's overlay lets a tap through, it is no app window over the node.
    assert_eq!(kinds(&dump("com.android.systemui.accessibility.accessibilitymenu", "x:id/y")), ["system", "app"]);
    let v = frame_of(&dump("com.android.systemui", "x:id/y"));
    let active: Vec<bool> = v["windows"].as_array().expect("w").iter().map(|w| w["active"].as_bool().expect("bool")).collect();
    assert_eq!(active, [false, true], "no focus: the first app window is the active one");
    let shade = "<hierarchy rotation=\"0\"><node class=\"android.widget.FrameLayout\" package=\"com.android.systemui\" bounds=\"[0,0][100,100]\"/></hierarchy>";
    let only = &frame_of(shade)["windows"][0];
    assert_eq!((&only["kind"], &only["active"], &only["focused"]), (&json!("system"), &json!(true), &json!(true)), "the open shade");
    assert_eq!((v["windows"][0]["layer"].as_i64(), v["windows"][1]["layer"].as_i64()), (Some(2), Some(1)), "first listed on top");
    assert!(dialog_id("com.example:id/alertTitle") && !dialog_id("com.example:id/button1") && !dialog_id("button1"));
}

#[test]
fn a_dump_that_failed_leaves_what_uiautomator_said() {
    // API 36, a timer running on the screen (2026-12-25).
    let read = "611.19 2076.66\nPhysical size: 720x1280\nPhysical density: 320\nERROR: could not get idle state.\n";
    for tail in ["", "--simee-window-displays-- sdk=36\n--simee-window-displays-end--\n"] {
        let p = split_read(&format!("{read}{tail}"));
        assert_eq!(p.xml, "ERROR: could not get idle state.");
        assert_eq!((p.uptime_ms, p.size, p.density), (Some(611_190), Some((720, 1280)), Some(320)));
    }
}

#[test]
fn a_dump_that_failed_says_what_uiautomator_printed() {
    let e =
        observe_frame(&split_read("90.1 1.0\nPhysical size: 720x1280\nPhysical density: 320\nKilled \n"), &read()).expect_err("no dump");
    assert!(e.contains("uiautomator printed no dump"), "{e}");
    assert!(observe_frame(&split_read("<hierarchy rotation=\"0\"><node"), &read()).is_err());
}

// ---- act through input ----------------------------------------------------------------------

fn settings() -> ObserveFrame {
    ObserveFrame::from_value(&frame_of(SETTINGS)).expect("typed")
}

fn key_of(frame: &ObserveFrame, identifier: &str) -> String {
    let root = frame.windows[0].root.as_ref().expect("root");
    root.walk().into_iter().find(|n| n.identifier.as_deref() == Some(identifier)).expect("node").key.clone()
}

fn act(frame: &ObserveFrame, key: &str, action: &str, args: Value) -> Act {
    Act::new(frame.windows[0].id, key, action, &args).expect("act")
}

#[test]
fn a_click_taps_the_nodes_center_and_a_long_click_holds_it() {
    let f = settings();
    let key = key_of(&f, "com.android.settings:id/search_action_bar");
    let click = plan(&f, &act(&f, &key, "click", Value::Null)).expect("plan");
    assert_eq!(click, StockInput { lines: vec!["input tap 360 136".into()], offered: true });
    assert_eq!(click.acted(), Acted { accepted: true, offered: Some(true), held: None });
    let long = plan(&f, &act(&f, &key, "long_click", Value::Null)).expect("plan");
    assert_eq!(
        long,
        StockInput { lines: vec!["input swipe 360 136 360 136 1000".into()], offered: false },
        "not long-clickable: tried anyway"
    );
}

#[test]
fn a_click_under_the_keyboard_taps_above_it_and_a_covered_node_is_refused() {
    let mut f = settings();
    let key = key_of(&f, "com.android.settings:id/recycler_view");
    let click = act(&f, &key, "click", Value::Null);
    let app = f.windows[0].clone();
    // Gboard over the lower half of the screen: the list [0,240][720,1232] has its center under it.
    let keyboard = Window { id: 15, kind: "keyboard".into(), bounds: Bounds { x: 0, y: 674, width: 720, height: 606 }, root: None, ..app };
    f.windows.insert(0, keyboard);
    assert_eq!(plan(&f, &click).expect("plan").lines, ["input tap 360 457"], "the middle of 240..674, not of the list");
    f.windows[0].bounds = Bounds { x: 0, y: 0, width: 720, height: 1280 };
    let e = plan(&f, &click).expect_err("covered");
    assert!(e.contains("covered") && e.contains("keyboard window 15"), "{e}");
}

#[test]
fn a_scroll_swipes_across_the_node() {
    let f = settings();
    let key = key_of(&f, "com.android.settings:id/recycler_view");
    // The list is [0,240][720,1232]: forward moves the finger up from three quarters to a quarter.
    let fwd = plan(&f, &act(&f, &key, "scroll_forward", Value::Null)).expect("plan");
    assert_eq!(fwd.lines, ["input swipe 360 984 360 488 300"]);
    let back = plan(&f, &act(&f, &key, "scroll_backward", Value::Null)).expect("plan");
    assert_eq!(back.lines, ["input swipe 360 488 360 984 300"]);
    assert!(fwd.offered && back.offered);
}

#[test]
fn a_scroll_swipes_inside_the_part_of_the_node_a_finger_reaches() {
    let mut f = settings();
    let key = key_of(&f, "com.android.settings:id/recycler_view");
    let (fwd, back) = (act(&f, &key, "scroll_forward", Value::Null), act(&f, &key, "scroll_backward", Value::Null));
    let app = f.windows[0].clone();
    // Gboard over the lower half: the list [0,240][720,1232] shows 240..674, so the swipe runs from three
    // quarters of that to a quarter of it, not through keys it would press.
    let keyboard = Window { id: 15, kind: "keyboard".into(), bounds: Bounds { x: 0, y: 674, width: 720, height: 606 }, root: None, ..app };
    f.windows.insert(0, keyboard);
    assert_eq!(plan(&f, &fwd).expect("plan").lines, ["input swipe 360 565 360 348 300"]);
    assert_eq!(plan(&f, &back).expect("plan").lines, ["input swipe 360 348 360 565 300"]);
}

#[test]
fn a_scroll_of_a_node_reaching_past_the_display_swipes_inside_the_display() {
    // The same dump on a display 900 px tall: the list [0,240][720,1232] is in a window 1280 px
    // tall, which doesn't cut it, but only 240..900 of it is on the screen.
    let f = ObserveFrame::from_value(&frame_of(&SETTINGS.replace("Physical size: 720x1280", "Physical size: 720x900"))).expect("typed");
    let key = key_of(&f, "com.android.settings:id/recycler_view");
    let fwd = plan(&f, &act(&f, &key, "scroll_forward", Value::Null)).expect("plan");
    assert_eq!(fwd.lines, ["input swipe 360 735 360 405 300"]);
}

#[test]
fn set_text_taps_empties_and_types_and_clear_text_only_empties() {
    let f = ObserveFrame::from_value(&frame_of(SEARCH)).expect("typed");
    let key = key_of(&f, "com.google.android.settings.intelligence:id/open_search_view_edit_text");
    let set = plan(&f, &act(&f, &key, "set_text", json!({"text": "it's 100%sure"}))).expect("plan");
    assert_eq!(set.lines, ["input tap 408 120".to_owned(), r"input text 'it'\''s 100%'".into(), "input text 'sure'".into()]);
    assert!(set.offered);
    assert_eq!(set.script(), set.lines.join(" && "));
    let clear = plan(&f, &act(&f, &key, "clear_text", Value::Null)).expect("plan");
    assert_eq!(clear.lines, ["input tap 408 120".to_owned()], "the field shows its hint: nothing to delete");
    assert!(clear.offered, "clear_text is set_text with no text");
    let e = plan(&f, &act(&f, &key, "set_text", json!({"text": "café"}))).expect_err("not ASCII");
    assert!(e.starts_with("unsupported: ") && !e.contains("café"), "the text is never echoed: {e}");
    let e = plan(&f, &act(&f, &key, "set_text", json!({"text": "a\nb"}))).expect_err("a control character");
    assert!(e.contains("control character"), "{e}");
}

#[test]
fn set_text_deletes_what_a_field_holds_and_reaches_past_a_line_end() {
    let id = "com.google.android.settings.intelligence:id/open_search_view_edit_text";
    let with = |text: &str| {
        let raw =
            SEARCH.replace(&format!("text=\"Search settings\" resource-id=\"{id}\""), &format!("text=\"{text}\" resource-id=\"{id}\""));
        ObserveFrame::from_value(&frame_of(&raw)).expect("typed")
    };
    let f = with("abc");
    let held = plan(&f, &act(&f, &key_of(&f, id), "clear_text", Value::Null)).expect("plan");
    assert_eq!(held.lines[1], "input keyevent KEYCODE_MOVE_END KEYCODE_DEL KEYCODE_DEL KEYCODE_DEL");
    let f = with("a&#10;b");
    let multi = plan(&f, &act(&f, &key_of(&f, id), "clear_text", Value::Null)).expect("plan");
    assert_eq!(
        multi.lines[1],
        "input keyevent KEYCODE_MOVE_END KEYCODE_DEL KEYCODE_DEL KEYCODE_DEL KEYCODE_FORWARD_DEL KEYCODE_FORWARD_DEL KEYCODE_FORWARD_DEL"
    );
}

#[test]
fn a_gone_window_or_key_or_a_changed_node_is_stale_and_runs_nothing() {
    let f = settings();
    let key = key_of(&f, "com.android.settings:id/search_action_bar");
    let gone = Act::new(f.windows[0].id + 1, &key, "click", &Value::Null).expect("act");
    assert!(plan(&f, &gone).expect_err("stale").starts_with("stale: window "));
    assert!(plan(&f, &act(&f, "p9.9.9", "click", Value::Null)).expect_err("stale").starts_with("stale: window "));
    let changed = act(&f, &key, "click", Value::Null).expecting(&json!({"identifier": "com.android.settings:id/other"})).expect("expect");
    let e = plan(&f, &changed).expect_err("stale");
    assert!(e.starts_with("stale: ") && e.contains("identifier"), "{e}");
    let same =
        act(&f, &key, "click", Value::Null).expecting(&json!({"identifier": "com.android.settings:id/search_action_bar", "label": null}));
    assert!(plan(&f, &same.expect("expect")).is_ok());
}

#[test]
fn actions_input_cant_perform_are_refused_naming_the_ones_it_can() {
    let f = settings();
    let key = key_of(&f, "com.android.settings:id/search_action_bar");
    for action in ["accessibility_focus", "expand", "custom:Archive"] {
        let e = plan(&f, &act(&f, &key, action, Value::Null)).expect_err("refused");
        assert!(e.starts_with("unsupported: the stock path performs click, focus"), "{action}: {e}");
    }
}

#[test]
fn text_is_cut_where_input_would_read_a_space() {
    assert_eq!(text_chunks(""), Vec::<String>::new());
    assert_eq!(text_chunks("plain"), ["plain"]);
    assert_eq!(text_chunks("%s%s"), ["%", "s%", "s"]);
    assert_eq!(text_chunks("100%"), ["100%"]);
}

// ---- one alert read both ways (#2431) ------------------------------------------------------------

/// `READ` on an API 36 emulator (720x1280, 320 dpi) showing Camera's location prompt.
const PERMISSION: &str = include_str!("../testdata/a11y-uiautomator-read-api36-permission.txt");
/// simee's reader on the same screen a moment before (`simee observe --backend native`).
const PERMISSION_NATIVE: &str = include_str!("../testdata/a11y-observe-android-api36-permission.json");

/// What both paths give of a frame's windows: kind, app and box, and each node visible to the user
/// (a dump lists only those with a box) by its path among the visible ones, with its role,
/// identifier, label, box, the flags a dump has and a text field's value (a dump has no state
/// description, so another node's value is null there). Window ids and node keys are each path's
/// own.
fn shared(frame: &Value) -> Vec<Value> {
    const FLAGS: [&str; 10] =
        ["clickable", "long_clickable", "focusable", "focused", "scrollable", "checkable", "checked", "selected", "enabled", "password"];
    fn visible(n: &Value) -> bool {
        n["native"]["flags"].as_array().is_some_and(|f| f.iter().any(|x| x == "visible_to_user"))
    }
    fn walk(n: &Value, path: &str, out: &mut Vec<Value>) {
        let flags: Vec<&Value> = n["native"]["flags"].as_array().into_iter().flatten().filter(|f| FLAGS.iter().any(|x| *f == *x)).collect();
        let value = if n["role"] == "text_field" { n.get("value") } else { None };
        out.push(json!({"path": path, "role": n["role"], "identifier": n.get("identifier"), "label": n.get("label"),
            "value": value, "bounds": n.get("bounds"), "flags": flags}));
        for (i, c) in n["children"].as_array().into_iter().flatten().filter(|c| visible(c)).enumerate() {
            walk(c, &format!("{path}.{i}"), out);
        }
    }
    let mut out = Vec::new();
    for w in frame["windows"].as_array().expect("windows") {
        out.push(json!({"kind": w["kind"], "app": w["app"], "bounds": w["bounds"]}));
        walk(&w["root"], "0", &mut out);
    }
    out
}

#[test]
fn a_permission_prompt_reads_as_the_same_alert_both_ways() {
    let stock = frame_of(PERMISSION);
    Frame::new(&stock).expect("valid");
    let native: Value = serde_json::from_str(PERMISSION_NATIVE).expect("json");
    assert_eq!(native["source"], "uiautomation");
    let kinds = |f: &Value| f["windows"].as_array().expect("w").iter().map(|w| w["kind"].clone()).collect::<Vec<_>>();
    assert_eq!(kinds(&stock), [json!("alert")]);
    assert_eq!(kinds(&native), kinds(&stock));
    assert_eq!(native["displays"], stock["displays"], "the same display");
    let (n, s) = (shared(&native), shared(&stock));
    assert!(s.len() > 10, "the whole prompt: {}", s.len());
    for (a, b) in n.iter().zip(&s) {
        assert_eq!(a, b);
    }
    assert_eq!(n.len(), s.len());
    let all = nodes(&stock);
    let labels: Vec<&str> = all.iter().filter(|n| n["role"] == "button").filter_map(|n| n["label"].as_str()).collect();
    assert_eq!(labels, ["While using the app", "Only this time", "Don’t allow"]);
}

/// Recorded Settings with the recorded permission prompt listed over it, as a `--windows` dump
/// lists a dialog before the window under it (#4460).
fn settings_under_the_prompt() -> ObserveFrame {
    let open = "<hierarchy rotation=\"0\">";
    let inner = |t: &str| {
        let s = t.find(open).expect("hierarchy") + open.len();
        t[s..t.find("</hierarchy>").expect("end")].to_owned()
    };
    let text = SETTINGS.replacen(open, &format!("{open}{}", inner(PERMISSION)), 1);
    let f = ObserveFrame::from_value(&frame_of(&text)).expect("typed");
    assert_eq!(f.windows.iter().map(|w| w.kind.as_str()).collect::<Vec<_>>(), ["alert", "app"]);
    f
}

#[test]
fn a_recorded_dump_with_a_prompt_over_a_node_refuses_the_tap_and_names_the_prompt() {
    let f = settings_under_the_prompt();
    let under = f.windows[1].id;
    let key = f.windows[1]
        .root
        .as_ref()
        .expect("root")
        .walk()
        .into_iter()
        .find(|n| n.identifier.as_deref() == Some("com.android.settings:id/search_action_bar"))
        .expect("node")
        .key
        .clone();
    let a = Act::new(under, &key, "click", &Value::Null).expect("act");
    let e = plan(&f, &a).expect_err("covered");
    assert!(
        e.contains("covered") && e.contains("alert window") && e.contains("permissioncontroller") && e.contains("nothing was sent"),
        "{e}"
    );
    // An action the stock path can't perform is unsupported first, covered or not.
    let a = Act::new(under, &key, "dismiss", &Value::Null).expect("act");
    let e = plan(&f, &a).expect_err("unsupported");
    assert!(e.starts_with("unsupported:"), "{e}");
    // The same node with no prompt over it is tapped where it always was.
    let alone = settings();
    let k = key_of(&alone, "com.android.settings:id/search_action_bar");
    assert_eq!(plan(&alone, &act(&alone, &k, "click", Value::Null)).expect("plan").lines, ["input tap 360 136"]);
}

/// #4467: a password field's text is one `•` per character in the frame (as the native reader and
/// CtrlProxy send it), never the text; a field that isn't one keeps its text.
#[test]
fn a_password_fields_text_is_masked_in_the_stock_frame_and_tree() {
    let plain = SEARCH.replace("text=\"Search settings\"", "text=\"hunter2\"");
    let secret = plain.replace("password=\"false\"", "password=\"true\"");
    assert_ne!(plain, secret);
    let field = |text: &str| nodes(&frame_of(text)).into_iter().find(|n| n["role"] == "text_field").expect("field");
    let open = field(&plain);
    assert_eq!((open["value"].as_str(), open["native"]["text"].as_str()), (Some("hunter2"), Some("hunter2")));
    let masked = field(&secret);
    assert_eq!((masked["value"].as_str(), masked["native"]["text"].as_str()), (Some("•••••••"), Some("•••••••")));
    assert!(masked["native"]["flags"].as_array().expect("flags").contains(&json!("password")));
    assert!(!frame_of(&secret).to_string().contains("hunter2"), "the text is nowhere in the frame");
    let xml = &secret[secret.find("<hierarchy").expect("hierarchy")..];
    let tree = crate::uiautomator::parse(xml).expect("tree");
    assert!(!format!("{tree:?}").contains("hunter2"), "nor in the a11y_tree");
}

#[test]
fn a_masked_text_has_a_bullet_per_utf16_unit() {
    assert_eq!(crate::uiautomator::mask_password("ab"), "••");
    assert_eq!(crate::uiautomator::mask_password("😀"), "••", "a surrogate pair is two units, as the framework counts");
    assert_eq!(crate::uiautomator::mask_password(""), "");
}
