use serde_json::{Value, json};

use super::super::ios_ax::{Reply, Screen as Panel, parse};
use super::super::ios_wire::{Read as Stamp, observe_frame};
use super::super::observe_view::{DisplaySel, ViewKey, view_frame};
use super::super::wire::Frame;
use super::*;

/// The settings-style screen: Settings' Accessibility page (iOS 27.2, recorded by the helper).
const SETTINGS: &str = include_str!("../testdata/a11y-axserver-accessibility-ios27.2.json");
/// The form: a sample app's sign-in page in a Safari view service's sheet (iOS 27.2, #3049).
const FORM: &str = include_str!("../testdata/a11y-axserver-webauth-ios27.2.json");
/// The modal: SpringBoard's location prompt over Maps (iOS 26.5).
const ALERT: &str = include_str!("../testdata/a11y-axserver-alert-ios26.5.json");
/// `simee observe` of iOS 26.5's Settings, and the same after a tap on its search field (both trimmed;
/// `automobile_fixture_tests.rs` says how).
const BEFORE: &str = include_str!("../../sim-core/testdata/observe/ios-settings-26.5.json");
const AFTER: &str = include_str!("../../sim-core/testdata/observe/ios-settings-26.5-search.json");

fn json_of_text(text: &str) -> Value {
    serde_json::from_str(text).expect("json")
}

/// A helper's recorded answer as the frame `observe` makes of it.
fn frame(recorded: &str) -> Value {
    let panel = Panel { scale: 3.0, width_px: 1206, height_px: 2622 };
    let Reply::Observation(o) = parse(recorded.as_bytes(), panel).expect("parses") else { panic!("not an observation") };
    let stamp = Stamp {
        device: "d",
        epoch: "e",
        seq: 1,
        captured_ns: 1,
        device_uptime_ms: 1,
        rotation: 0,
        rotation_error: None,
        turning: false,
        safe_area: None,
    };
    observe_frame(&o, panel, &stamp)
}

/// A frame's node as AutoMobile's.
fn automobile(n: &Value) -> Value {
    let mut out = json!({"$": n["$"]});
    if let Some(extras) = n.get("extras") {
        out["extras"] = extras.clone();
    }
    let kids: Vec<Value> = children(n).iter().map(automobile).collect();
    if !kids.is_empty() {
        out["node"] = json!(kids);
    }
    out
}

fn children(n: &Value) -> &[Value] {
    n["children"].as_array().map_or(&[], Vec::as_slice)
}

/// The nodes a window's root stands for: itself when AutoMobile keeps it, else what it holds.
fn top_nodes(root: &Value) -> &[Value] {
    if root.get("$").is_some() { std::slice::from_ref(root) } else { children(root) }
}

/// The view's nodes as AutoMobile's tree has them under the application.
fn tops(view: &Value) -> Vec<Value> {
    view["windows"].as_array().expect("windows").iter().flat_map(|w| top_nodes(&w["root"])).map(automobile).collect()
}

fn find<'a>(n: &'a Value, pred: &dyn Fn(&Value) -> bool) -> Option<&'a Value> {
    if pred(&n["$"]) { Some(n) } else { n["node"].as_array()?.iter().find_map(|c| find(c, pred)) }
}

fn named<'a>(tops: &'a [Value], class: &str, text: &str) -> &'a Value {
    tops.iter().find_map(|t| find(t, &|a| a["class"] == class && a["text"] == text)).unwrap_or_else(|| panic!("no {class} {text}"))
}

/// The recorded screens give what AutoMobile's own converter gives (`testdata/automobile-ios/provenance.jsonc`).
#[test]
fn recorded_screens_read_as_automobiles_converter_reads_them() {
    for (name, recorded, automobiles) in [
        ("settings", SETTINGS, include_str!("../testdata/automobile-ios/settings.json")),
        ("form", FORM, include_str!("../testdata/automobile-ios/form.json")),
        ("alert", ALERT, include_str!("../testdata/automobile-ios/alert.json")),
    ] {
        let raw = frame(recorded);
        let view = view(&raw).expect(name);
        Frame::new(&view).expect(name).verify().expect("a v1 frame whose hashes hold");
        assert_eq!(json!(tops(&view)), json_of_text(automobiles), "{name}");
        let count = |f: &Value| f.to_string().matches("\"key\":").count();
        assert!(count(&view) < count(&raw), "{name} is pruned");
    }
}

#[test]
fn a_settings_row_is_a_control_in_points_with_its_text_once() {
    let raw = frame(SETTINGS);
    let view = view(&raw).expect("view");
    let tops = tops(&view);
    let row = named(&tops, "UIButton", "VoiceOver, Off");
    let a = &row["$"];
    assert_eq!((&a["resource-id"], &a["view-id"]), (&json!("VOICEOVER_TITLE"), &json!("VOICEOVER_TITLE")));
    assert_eq!((&a["role"], &a["clickable"]), (&json!("button"), &json!("true")));
    assert_eq!(a["bounds"], json!({"left": 16, "top": 411, "right": 386, "bottom": 464}), "whole points, cut as the runner cuts them");
    assert_eq!(named(&tops, "UILabel", "Accessibility")["$"]["role"], "heading");
    assert_eq!(view["view"], json!({"name": "automobile", "display": 0, "api": null}));
    assert_eq!(view["primary_window"]["app"], "com.apple.Preferences");
    assert_eq!(view["screen_identity"], raw["screen_identity"]);
}

#[test]
fn a_form_keeps_an_empty_field_and_reads_it_once() {
    let tops = tops(&view(&frame(FORM)).expect("view"));
    let field = &named(&tops, "UITextField", "Username")["$"];
    assert_eq!((&field["value"], &field["hint-text"]), (&json!(""), &json!("Username")), "empty, not unreadable");
    assert_eq!(field["actions"], json!(["set_text", "clear_text"]));
    // The view service's own window has the page too: AutoMobile's tree is the host's.
    let text = json!(tops).to_string();
    assert_eq!(text.matches("\"Sign in\"").count(), 1, "{text}");
}

#[test]
fn a_system_alert_comes_after_the_app_without_the_rest_of_springboard() {
    let view = view(&frame(ALERT)).expect("view");
    let windows = view["windows"].as_array().expect("windows");
    let apps: Vec<&Value> = windows.iter().map(|w| &w["app"]).collect();
    assert_eq!(apps.last(), Some(&&json!("com.apple.springboard")));
    assert_eq!(apps.iter().filter(|a| **a == "com.apple.springboard").count(), 1, "the alert's window, not the home screen's");
    let alert = &children(&windows[windows.len() - 1]["root"]);
    assert_eq!((alert.len(), &alert[0]["$"]["class"]), (1, &json!("UIAlertController")));
    let texts = automobile(&alert[0]).to_string();
    assert!(texts.contains("Allow Once") && texts.contains("Don\u{2019}t Allow"), "{texts}");
    assert_eq!(view["primary_window"]["app"], "com.apple.Maps");
}

/// An alert of the app's own is read after the rest of its window, and a node with an identifier that
/// wraps things stays.
#[test]
fn an_apps_own_sheet_moves_behind_its_windows_nodes() {
    let node = |key: &str, kind: i64, label: Option<&str>, children: Vec<Value>| {
        json!({"key": key, "role": "group", "label": label, "enabled": true, "bounds": {"x": 0, "y": 0, "width": 300, "height": 300},
               "native": {"automation_type": kind}, "children": children})
    };
    let sheet = node("s", 5, Some("Delete?"), vec![node("d", 9, Some("Delete"), vec![])]);
    let root = node("w", 2, None, vec![node("v", 0, None, vec![sheet]), node("b", 9, Some("Edit"), vec![])]);
    let raw = json!({"wire": 1, "frame": "observe", "platform": "ios", "epoch": "e", "seq": 1, "device_uptime_ms": 1, "source": "axserver",
        "read_ms": 1, "displays": [{"id": 0, "width": 1206, "height": 2622, "scale": 3.0}], "focus": {"window": 1, "node": "v"},
        "windows": [{"id": 1, "kind": "app", "app": "com.example", "bounds": {"x": 0, "y": 0, "width": 1206, "height": 2622}, "display": 0,
                     "layer": 1, "active": true, "focused": true, "pip": false, "hash": "", "root": root}]});
    let view = view(&raw).expect("view");
    let kept = children(&view["windows"][0]["root"]);
    assert_eq!(kept.iter().map(|n| n["key"].as_str().expect("key")).collect::<Vec<_>>(), ["b", "s"]);
    assert_eq!((&kept[1]["$"]["class"], &kept[1]["id"], &kept[1]["order"]), (&json!("UIActionSheet"), &json!("0.1"), &json!(2)));
    assert_eq!(view["focus"], Value::Null, "its node gave way");
    // A window with an identifier is a node of AutoMobile's tree, beside its alert.
    let mut named = raw.clone();
    named["windows"][0]["root"]["identifier"] = json!("Main");
    let root = &super::view(&named).expect("view")["windows"][0]["root"];
    assert_eq!((&root["key"], root.get("$")), (&json!("am:root"), None));
    assert_eq!(children(root).iter().map(|n| n["key"].as_str().expect("key")).collect::<Vec<_>>(), ["w", "s"]);
    named["windows"][0]["root"]["children"] = json!([]);
    let alone = super::view(&named).expect("view");
    assert_eq!(alone["windows"][0]["root"]["$"]["resource-id"], "Main");
}

/// #5457: a feed's diffs lead from one view to the next, `$` with them.
#[test]
fn a_diff_of_two_views_gives_the_second() {
    let key = ViewKey { automobile: true, display: DisplaySel::Active };
    let of = |text: &str| view_frame(&Frame::new(&json_of_text(text)).expect("frame"), key, None).expect("view");
    let (before, after) = (of(BEFORE), of(AFTER));
    let diff = before.diff(&after);
    assert!(!diff.is_empty());
    let mut held = before.clone();
    held.apply(&diff).expect("applies");
    assert_eq!(held, after);
    held.verify().expect("hashes");
    let focused = |f: &Frame| tops(&f.to_value()).iter().any(|t| find(t, &|a| a["focused"] == "true").is_some());
    assert!(!focused(&before) && focused(&after), "the tap's focus is in `$`");
    // The same screen read again is no change of the view.
    assert!(after.diff(&of(AFTER)).is_empty());
}

#[test]
fn a_view_of_a_view_is_refused() {
    let once = view(&json_of_text(BEFORE)).expect("view");
    assert!(view(&once).expect_err("twice").contains("already the automobile view"));
}

// ---- AutoMobile's own cases ---------------------------------------------------------------------
// From `test/features/observe/ios/CtrlProxyStructure.test.ts` and `CtrlProxyHierarchy.test.ts`, over
// nodes in its converted shape.

/// A node of the converter from AutoMobile's shape.
fn am(v: Value) -> Am {
    let map = |name: &str| v.get(name).and_then(Value::as_object).cloned().unwrap_or_default();
    Am {
        node: Node::from_a11y_keyed(&crate::A11yNode::new(Role::Group), "n"),
        attrs: map("$"),
        extras: map("extras"),
        children: v.get("node").and_then(Value::as_array).into_iter().flatten().cloned().map(am).collect(),
    }
}

fn shape(n: &Am) -> Value {
    let mut out = json!({"$": n.attrs});
    if !n.extras.is_empty() {
        out["extras"] = json!(n.extras);
    }
    if !n.children.is_empty() {
        out["node"] = n.children.iter().map(shape).collect();
    }
    out
}

fn filtered(v: Value) -> Vec<Value> {
    filter(am(v), false).iter().map(shape).collect()
}

fn with(base: &Value, name: &str, value: Value) -> Value {
    let mut v = base.clone();
    v["$"][name] = value;
    v
}

#[test]
fn a_springboard_icon_drops_its_artwork() {
    let label =
        json!({"$": {"class": "UIView", "resource-id": "label-view", "bounds": {"left": 126, "top": 357, "right": 182, "bottom": 377}}});
    let mut whole = label.clone();
    whole["node"] = json!([{"$": {"class": "UIView"}, "node": [
        {"$": {"class": "UIImageView", "clickable": "true", "role": "image"}},
        {"$": {"class": "UIImageView", "clickable": "true"}},
    ]}]);
    let icon = json!({"class": "SBIconView", "text": "Photos", "clickable": "true", "role": "button"});
    let got = filtered(json!({"$": icon, "node": [{"$": {"class": "UIView"}, "node": [whole]}]}));
    assert_eq!(got, [json!({"$": icon, "node": [label]})]);
}

#[test]
fn a_label_that_repeats_its_controls_text_goes_unless_it_says_more() {
    let leaf = json!({"$": {"class": "UILabel", "role": "text", "text": " Parent "}});
    assert!(repeats("Parent", &am(leaf.clone())));
    let mut parent = leaf.clone();
    parent["node"] = json!([leaf]);
    let mut extras = leaf.clone();
    extras["extras"] = json!({"sdk": "value"});
    for kept in [
        parent,
        extras,
        with(&leaf, "class", json!("UIView")),
        with(&leaf, "role", json!("button")),
        with(&leaf, "text", json!("other")),
        with(&leaf, "actions", json!(["click"])),
        with(&leaf, "focused", json!("true")),
        with(&leaf, "clickable", json!("true")),
        with(&leaf, "value", json!("independent")),
        with(&leaf, "resource-id", json!("id")),
    ] {
        assert!(!repeats("Parent", &am(kept.clone())), "{kept}");
    }
}

#[test]
fn repeated_scroll_bars_and_dictation_keys_are_one() {
    let key = |v: Value| noise_key(&am(v));
    let leaf = json!({"$": {"text": "Dictate"}});
    assert_eq!(key(leaf.clone()).as_deref(), Some(r#"["","Dictate","",null]"#));
    assert_eq!(key(json!({"$": {"text": "Horizontal scroll bar"}})).as_deref(), Some(r#"["","Horizontal scroll bar","",null]"#));
    for other in [with(&leaf, "actions", json!(["click"])), with(&leaf, "focused", json!("true")), with(&leaf, "text", json!("else"))] {
        assert_eq!(key(other.clone()), None, "{other}");
    }
    let dictate = json!({"$": {"class": "UIButton", "text": "Dictate", "role": "button", "clickable": "true"}});
    let focused = with(&dictate, "focused", json!("true"));
    let bar = json!({"$": {"class": "UIView", "text": "Vertical scroll bar, 1 page"}});
    let field = json!({"$": {"class": "UISearchBar", "text": "Search"}, "node": [dictate, dictate, focused, bar, bar]});
    assert_eq!(filtered(field)[0]["node"], json!([dictate, focused, bar]));
}

#[test]
fn a_wrapper_goes_and_what_says_something_stays() {
    let button = json!({"$": {"class": "UIButton", "text": "OK", "role": "button", "clickable": "true"}});
    let wrap = |attrs: Value| json!({"$": attrs, "node": [button]});
    assert_eq!(filtered(wrap(json!({"class": "UIView"}))), std::slice::from_ref(&button));
    for kept in [
        json!({"class": "UIView", "resource-id": "form"}),
        json!({"class": "UIView", "focused": "true"}),
        json!({"class": "UINavigationBar"}),
    ] {
        assert_eq!(filtered(wrap(kept.clone())), [wrap(kept)]);
    }
    // A leaf that says nothing goes; one with only a value, or an empty one with a role, stays.
    assert!(filtered(json!({"$": {"class": "UIView"}})).is_empty());
    assert!(filtered(json!({"$": {"class": "UINavigationBar"}})).is_empty());
    for kept in
        [json!({"$": {"class": "UITextField", "value": "typed"}}), json!({"$": {"class": "UITextField", "value": "", "role": "textfield"}})]
    {
        assert_eq!(filtered(kept.clone()), [kept]);
    }
    let bar = json!({"$": {"class": "UIView", "text": "Vertical scroll bar, 1 page"}});
    assert!(filtered(json!({"$": {"class": "UIView"}, "node": [bar, bar]})).is_empty(), "scroll bars alone go with their wrapper");
}

/// Ids are of the content: what is typed or moves doesn't change one, and likes are told apart.
#[test]
fn a_view_id_is_of_the_content_and_tells_likes_apart() {
    let row =
        |text: &str| json!({"$": {"class": "UITableViewCell", "role": "listitem"}, "node": [{"$": {"class": "UILabel", "text": text}}]});
    let ids = |v: Value| {
        let mut top = am(v);
        assign_view_ids(&mut [&mut top]);
        top.children.iter().map(|c| text(&c.attrs, "view-id").to_owned()).collect::<Vec<_>>()
    };
    let list = |rows: Vec<Value>| json!({"$": {"class": "UITableView"}, "node": rows});
    let one = ids(list(vec![row("Wi-Fi")]));
    assert!(one[0].len() == 19 && one[0].starts_with("s2-"), "{one:?}");
    let named = ids(list(vec![row("Wi-Fi"), row("Bluetooth")]));
    assert!(
        named[0].starts_with(&format!("{}~", one[0])) && named[1].starts_with(&format!("{}~", one[0])) && named[0] != named[1],
        "{named:?}"
    );
    assert_eq!(ids(list(vec![row("Bluetooth"), row("Wi-Fi")])), [named[1].clone(), named[0].clone()], "a row that moved keeps its id");
    assert_eq!(ids(list(vec![row("10:41"), row("9:05")])), [format!("{}-1", one[0]), format!("{}-2", one[0])], "only digits differ");
    let field = |typed: &str| json!({"$": {"class": "UITextField", "text": typed, "hint-text": "Name", "actions": ["set_text"]}});
    assert_eq!(ids(list(vec![field("a")])), ids(list(vec![field("b")])));
}
