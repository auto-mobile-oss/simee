#![allow(clippy::unwrap_used)]

use super::*;
use serde_json::{Value, json};

fn node(role: &str, id: &str, label: &str, y: i64) -> Value {
    json!({"key": format!("{role}{id}{label}{y}"), "role": role, "identifier": id, "label": label,
        "bounds": {"x": 0, "y": y, "width": 100, "height": 50}, "children": []})
}

fn frame(children: Vec<Value>) -> ObserveFrame {
    let bounds = json!({"x": 0, "y": 0, "width": 1000, "height": 2000});
    let window = |id: i64, kind: &str, app: &str, root: Value| json!({"id": id, "kind": kind, "app": app, "bounds": bounds, "display": 0, "layer": id, "active": true, "focused": kind == "app", "pip": false, "hash": "h", "root": root});
    serde_json::from_value(json!({"wire": 1, "frame": "observe", "platform": "android", "epoch": "e", "seq": 1, "device_uptime_ms": 1,
        "source": "uiautomation", "read_ms": 1, "displays": [], "windows": [
            window(1, "app", "com.example", json!({"key": "r", "role": "group", "bounds": bounds, "children": children})),
            window(2, "status_bar", "com.android.systemui", node("text", "clock", "10:41", 0))]}))
    .expect("a frame")
}

fn screen(children: Vec<Value>) -> Screen {
    read(1, "tapOn", &frame(children), &str::to_owned)
}

fn none() -> Rules {
    Rules::default()
}

fn rules(list: Value) -> Rules {
    Screens { ignore: serde_json::from_value(list).expect("rules"), ..Screens::new("android") }.rules().expect("rules")
}

#[test]
fn a_screen_is_its_named_elements_without_bars_wrappers_or_what_is_off_screen() {
    let s = screen(vec![node("button", "pay", "Pay", 10), node("group", "", "", 20), node("text", "", "Far down", 5000)]);
    assert_eq!(s.windows, ["app com.example"]);
    assert_eq!(s.elements.len(), 1, "{:?}", s.elements);
    assert_eq!((s.elements[0].id.as_deref(), s.elements[0].text.as_deref()), (Some("pay"), Some("Pay")));
}

#[test]
fn the_same_elements_elsewhere_or_in_another_order_are_the_same_screen() {
    let a = screen(vec![node("button", "a", "One", 10), node("text", "", "Two", 100)]);
    let b = screen(vec![node("text", "", "Two", 300), node("button", "a", "One", 700)]);
    assert!(compare(&a, &b, &none()).is_empty());
}

#[test]
fn a_changed_text_a_missing_and_a_new_element_are_told_apart() {
    let a = screen(vec![node("button", "pay", "Buy", 10), node("text", "", "Total", 100)]);
    let b = screen(vec![node("button", "pay", "Pay", 10), node("text", "", "Sum", 100)]);
    let d = compare(&a, &b, &none());
    assert_eq!((d.changed.len(), d.missing.len(), d.unexpected.len()), (1, 1, 1));
    assert_eq!(
        d.message(),
        "expected the button \"Buy\" (`pay`), found the button \"Pay\" (`pay`); the text \"Total\" isn't there; the text \"Sum\" wasn't in the recording"
    );
}

#[test]
fn a_repeated_element_counts() {
    let row = |y| node("text", "row", "Same", y);
    let d = compare(&screen(vec![row(1), row(60), row(120)]), &screen(vec![row(1), row(60)]), &none());
    assert_eq!((d.missing.len(), d.unexpected.len(), d.changed.len()), (1, 0, 0));
}

#[test]
fn a_check_mark_and_a_disabled_button_are_differences() {
    let mut on = node("switch", "wifi", "Wi-Fi", 10);
    on["checked"] = json!(true);
    let mut off = on.clone();
    off["checked"] = json!(false);
    off["enabled"] = json!(false);
    let message = compare(&screen(vec![on]), &screen(vec![off]), &none()).message();
    assert!(message.contains("checked, found") && message.ends_with("not checked, disabled"), "{message}");
}

#[test]
fn a_rule_leaves_out_a_text_but_not_its_element() {
    let a = screen(vec![node("text", "clock", "10:41", 10)]);
    let by_id = rules(json!([{"id": "clock"}]));
    assert!(compare(&a, &screen(vec![node("text", "clock", "11:02", 10)]), &by_id).is_empty());
    assert_eq!(compare(&a, &screen(vec![]), &by_id).missing.len(), 1);
    let by_text = rules(json!([{"text": "\\d+:\\d\\d"}]));
    assert!(compare(&a, &screen(vec![node("text", "clock", "9:00", 10)]), &by_text).is_empty());
    // The whole text has to match.
    assert!(!compare(&a, &screen(vec![node("text", "clock", "at 9:00", 10)]), &by_text).is_empty());
}

#[test]
fn a_rule_for_the_element_lets_it_come_and_go() {
    let ad = rules(json!([{"id": "banner", "element": true}]));
    assert!(compare(&screen(vec![node("text", "banner", "Sale", 10)]), &screen(vec![]), &ad).is_empty());
    assert!(compare(&screen(vec![]), &screen(vec![node("text", "banner", "Sale", 10)]), &ad).is_empty());
}

#[test]
fn another_app_s_window_is_a_difference() {
    let a = screen(vec![]);
    let mut b = a.clone();
    b.windows = vec!["alert com.android.permissioncontroller".into(), "app com.example".into()];
    assert_eq!(compare(&a, &b, &none()).message(), "the window `alert com.android.permissioncontroller` wasn't in the recording");
}

#[test]
fn texts_pass_through_the_redactor() {
    let s = read(1, "tapOn", &frame(vec![node("text", "", "code 1234", 10)]), &|t| t.replace("1234", "[redacted]"));
    assert_eq!(s.elements[0].text.as_deref(), Some("code [redacted]"));
}

#[test]
fn a_file_keeps_its_rules_and_is_refused_when_it_can_t_be_used() {
    let mut s = Screens::new("android");
    s.ignore = vec![Rule { id: Some("clock".into()), ..Rule::default() }];
    s.keep(Screen { step: 2, tool: "tapOn".into(), ..Screen::default() });
    s.keep(Screen { step: 1, tool: "launchApp".into(), ..Screen::default() });
    s.keep(Screen { step: 2, tool: "tapOn".into(), windows: vec!["app b".into()], ..Screen::default() });
    let back = Screens::parse(&serde_json::to_string(&s).unwrap()).expect("reads back");
    assert_eq!(back, s);
    assert_eq!(back.steps.iter().map(|s| s.step).collect::<Vec<_>>(), [1, 2]);
    assert_eq!(back.step(2).unwrap().windows, ["app b"]);
    let bad = |v: Value| Screens::parse(&v.to_string()).unwrap_err();
    assert!(bad(json!({"version": 2, "platform": "android", "steps": []})).contains("version 2"));
    assert!(bad(json!({"version": 1, "platform": "android", "steps": [], "ignore": [{}]})).contains("everything"));
    assert!(bad(json!({"version": 1, "platform": "android", "steps": [], "ignore": [{"text": "("}]})).contains("regular expression"));
}

#[test]
fn a_plan_edited_since_is_refused() {
    let mut s = Screens::new("ios");
    assert!(s.fits(&["tapOn"]).unwrap_err().contains("nothing to compare"));
    s.keep(Screen { step: 2, tool: "tapOn".into(), ..Screen::default() });
    assert_eq!(s.fits(&["launchApp", "tapOn", "swipeOn"]), Ok(()));
    assert!(s.fits(&["launchApp", "swipeOn"]).unwrap_err().contains("step 2 was `tapOn`"));
    assert!(s.fits(&["launchApp"]).unwrap_err().contains("the plan has 1 steps"));
}

#[test]
fn a_long_list_of_differences_is_cut() {
    let many: Vec<Value> = (0..9).map(|i| node("text", "", &format!("t{i}"), i * 60)).collect();
    assert!(compare(&screen(many), &screen(vec![]), &none()).message().ends_with("; and 6 more"));
}
