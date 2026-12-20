use super::*;
use crate::ios_ax::{Reply, Screen, parse};
use crate::ios_wire::{Read, observe_frame};
use crate::wire::ObserveFrame;
use serde_json::json;

const IPHONE_17: Screen = Screen { scale: 3.0, width_px: 1206, height_px: 2622 };

fn captured(json: &str) -> Value {
    let Reply::Observation(o) = parse(json.as_bytes(), IPHONE_17).expect("parses") else { panic!("not an observation") };
    let read = Read {
        device: "UDID-1",
        epoch: "00000000000000aa",
        seq: 1,
        captured_ns: 1,
        device_uptime_ms: 1,
        rotation: 0,
        rotation_error: None,
    };
    observe_frame(&o, IPHONE_17, &read)
}

const KEYBOARD: &str = include_str!("../testdata/a11y-axserver-keyboard-ios27.2.json");
const ALERT: &str = include_str!("../testdata/a11y-axserver-alert-ios26.5.json");
const ACCESSIBILITY: &str = include_str!("../testdata/a11y-axserver-accessibility-ios27.2.json");
const SHARE: &str = include_str!("../testdata/a11y-axserver-share-ios27.2.json");
const SAFARI_VC: &str = include_str!("../testdata/a11y-axserver-safarivc-ios27.2.json");
const WEB: &str = include_str!("../testdata/a11y-axserver-web-ios27.2.json");
const TEXTVIEW: &str = include_str!("../testdata/a11y-axserver-textview-link-ios27.2.json");
/// iOS 26.5's Settings root, as the wire frame (no keyboard).
const SETTINGS: &str = include_str!("../../sim-core/testdata/observe/ios-settings-26.5.json");

fn who(frame: &Value) -> ScreenIdentity {
    identity(frame).expect("an identity")
}

/// A frame of one app window holding `children` under a window node.
fn app_frame(children: Vec<Value>) -> Value {
    json!({
        "platform": "ios",
        "displays": [{"id": 0, "width": 1206, "height": 2622, "scale": 3.0}],
        "windows": [{"id": 1, "kind": "app", "app": "com.example.app", "display": 0, "layer": 2, "active": true, "focused": true,
                     "bounds": {"x": 0, "y": 0, "width": 1206, "height": 2622},
                     "root": {"key": "w", "role": "group", "native": {"base_class": "UIWindow"}, "children": children}}],
    })
}

fn node(class: &str, label: Option<&str>, children: Vec<Value>) -> Value {
    json!({"role": "group", "label": label, "native": {"base_class": class}, "children": children})
}

#[test]
fn settings_names_itself_by_its_navigation_bar_title_with_high_confidence() {
    let frame: Value = serde_json::from_str(SETTINGS).expect("json");
    let id = who(&frame);
    assert_eq!((id.platform, id.source, id.confidence), (IdentityPlatform::Ios, IdentitySource::Heuristic, IdentityConfidence::High));
    assert_eq!(id.key, r#"[["bundle","com.apple.Preferences"],["nav","Settings"]]"#, "the reference's makeKey");
    assert_eq!(
        serde_json::to_value(&id.components).expect("json"),
        json!({"bundle_id": "com.apple.Preferences", "navigation_title": "Settings"})
    );
    // A pushed pane is another screen, with its own title: the key moves with it.
    let pane = who(&captured(ACCESSIBILITY));
    assert_eq!(pane.components.navigation_title.as_deref(), Some("Accessibility"));
    assert_ne!(pane.key, id.key);
    assert_eq!(
        who(&captured(include_str!("../testdata/a11y-axserver-links-ios27.2.json"))).components.navigation_title.as_deref(),
        Some("Privacy & Security")
    );
}

#[test]
fn a_focused_field_and_the_keyboard_are_medium_signals_and_the_frame_says_it_once() {
    let frame = captured(KEYBOARD);
    let id = who(&frame);
    assert_eq!(id.confidence, IdentityConfidence::Medium, "no navigation title: focus and keyboard only");
    assert_eq!(id.components.focused_element_id.as_deref(), Some("UISearchBarTextField"), "no identifier or label: the class");
    assert_eq!(id.components.keyboard_visible, Some(true));
    assert_eq!(id.key, r#"[["bundle","com.apple.Preferences"],["focus","UISearchBarTextField"],["keyboard","true"]]"#);
    // The frame carries exactly what the function says, in AutoMobile's shape.
    assert_eq!(frame["screen_identity"]["platform"], "ios");
    assert_eq!(frame["screen_identity"]["confidence"], "medium");
    assert_eq!(frame["screen_identity"]["components"]["keyboard_visible"], true);
    assert!(frame["screen_identity"].get("tier").is_none());
    // A receiver's typed frame reads it back.
    assert_eq!(ObserveFrame::from_value(&frame).expect("typed").screen_identity, Some(id));
}

#[test]
fn a_popover_is_a_high_confidence_modal_with_its_first_label() {
    let id = who(&captured(SHARE));
    assert_eq!(id.confidence, IdentityConfidence::High);
    assert_eq!(id.components.presentation.as_deref(), Some("popover"));
    assert!(id.components.modal_class.is_none(), "a popover has no alert class");
    assert_eq!(id.components.modal_title.as_deref(), Some("Options \u{fffc}"), "the first label beside the dismiss region");
    assert_eq!(
        id.key,
        "[[\"bundle\",\"com.apple.mobilesafari\"],[\"nav\",\"Options \u{fffc}\"],[\"modalTitle\",\"Options \u{fffc}\"],[\"presentation\",\"popover\"]]",
        "nav, then modalTitle, then presentation"
    );
}

#[test]
fn a_frame_with_no_usable_signal_says_null_not_a_guess() {
    // Safari's page, the app behind SpringBoard's prompt, a Safari view controller and a text view: no title bar, tab,
    // alert, focus or keyboard in the foreground app's tree.
    for (name, capture) in [("web", WEB), ("alert", ALERT), ("safarivc", SAFARI_VC), ("textview", TEXTVIEW)] {
        let frame = captured(capture);
        assert_eq!(identity(&frame), None, "{name}");
        assert!(frame.as_object().expect("frame").contains_key("screen_identity"), "{name}: present, as null");
        assert_eq!(frame["screen_identity"], Value::Null, "{name}");
    }
    // The bundle id alone is not a signal.
    assert_eq!(identity(&app_frame(vec![node("UIView", Some("Hello"), vec![])])), None);
    // No application window with a tree.
    assert_eq!(identity(&json!({"platform": "ios", "displays": [], "windows": []})), None);
}

#[test]
fn a_selected_tab_is_a_medium_signal_by_its_role_or_inside_a_tab_bar() {
    let button = |label: &str, selected: bool| json!({"role": "button", "label": label, "selected": selected, "native": {"base_class": "UITabBarButton"}, "children": []});
    let bar = node("UITabBar", None, vec![button("Home", false), button("Search", true)]);
    let id = who(&app_frame(vec![bar]));
    assert_eq!(id.confidence, IdentityConfidence::Medium);
    assert_eq!(id.components.selected_tab.as_deref(), Some("Search"));
    assert_eq!(id.key, r#"[["bundle","com.example.app"],["tab","Search"]]"#);
    // A selected button outside a tab bar is not a tab (Safari's selected segment) ...
    assert_eq!(identity(&app_frame(vec![button("Start Page", true)])), None);
    // ... but one with the tab role is, and with no label its identifier names it.
    let tab = json!({"role": "tab", "label": null, "identifier": "tab.profile", "selected": true, "native": {}, "children": []});
    assert_eq!(who(&app_frame(vec![tab])).components.selected_tab.as_deref(), Some("tab.profile"));
    // The tab bar is told by its element type too (22), as are its buttons (9).
    let typed = |t: i64, label: &str, selected: bool, kids: Vec<Value>| json!({"label": label, "selected": selected, "native": {"automation_type": t}, "children": kids});
    let bar = typed(22, "", false, vec![typed(9, "Library", true, vec![])]);
    assert_eq!(who(&app_frame(vec![bar])).components.selected_tab.as_deref(), Some("Library"));
}

#[test]
fn an_alert_or_sheet_is_a_high_confidence_modal_with_its_class_and_first_text() {
    let alert = node(
        "UIAlertController",
        None,
        vec![node("UILabel", Some(" Delete photo? "), vec![]), node("UILabel", Some("Cannot undo"), vec![])],
    );
    let id = who(&app_frame(vec![alert]));
    assert_eq!(id.confidence, IdentityConfidence::High);
    assert_eq!(id.components.modal_class.as_deref(), Some("UIAlertController"));
    assert_eq!(id.components.modal_title.as_deref(), Some("Delete photo?"), "trimmed, the first text");
    assert_eq!(id.key, r#"[["bundle","com.example.app"],["modalClass","UIAlertController"],["modalTitle","Delete photo?"]]"#);
    // The element types the XCTest tree names: an alert (7) and a sheet (5).
    for (t, class) in [(7, "XCUIElementTypeAlert"), (5, "XCUIElementTypeSheet")] {
        let modal = json!({"label": "Sure?", "native": {"automation_type": t}, "children": []});
        assert_eq!(who(&app_frame(vec![modal])).components.modal_class.as_deref(), Some(class));
    }
}

#[test]
fn the_navigation_title_is_the_first_title_text_under_the_bar_else_the_bars_own() {
    let bar = |label: Option<&str>, kids: Vec<Value>| node("UINavigationBar", label, kids);
    // A label first, whatever the bar says; an empty one is skipped for the next.
    let titled =
        bar(Some("Bar label"), vec![node("UILabel", Some("  "), vec![]), node("_UINavigationBarTitleControl", Some("Inbox"), vec![])]);
    assert_eq!(who(&app_frame(vec![titled])).components.navigation_title.as_deref(), Some("Inbox"));
    // No title text under it: the bar's own label.
    let own = bar(Some("Compose"), vec![node("UIButton", Some("Cancel"), vec![])]);
    assert_eq!(who(&app_frame(vec![own])).components.navigation_title.as_deref(), Some("Compose"));
    // A bar with neither is no signal; a later bar's title still counts.
    assert_eq!(identity(&app_frame(vec![bar(None, vec![])])), None);
    let two = vec![bar(None, vec![]), bar(None, vec![json!({"label": "Second", "native": {"automation_type": 48}, "children": []})])];
    assert_eq!(who(&app_frame(two)).components.navigation_title.as_deref(), Some("Second"));
}

#[test]
fn confidence_and_key_follow_the_references_order() {
    // Everything at once: high (a title), the key in makeKey's order.
    let alert = node("UIAlertController", None, vec![node("UILabel", Some("Oops"), vec![])]);
    let bar = node("UINavigationBar", None, vec![node("UILabel", Some("Cart"), vec![])]);
    let field = json!({"role": "text_field", "label": "Email", "identifier": "email", "focused": true, "native": {"base_class": "UITextField"}, "children": []});
    let tabs = node("UITabBar", None, vec![json!({"role": "tab", "label": "Shop", "selected": true, "native": {}, "children": []})]);
    let mut frame = app_frame(vec![bar, tabs, field, alert]);
    frame["keyboard"] = json!({"shown": true});
    let id = who(&frame);
    assert_eq!(id.confidence, IdentityConfidence::High);
    // The focus is the identifier, ahead of the label; the keyboard comes from the frame's own answer.
    assert_eq!(id.components.focused_element_id.as_deref(), Some("email"));
    assert_eq!(
        serde_json::from_str::<Vec<(String, String)>>(&id.key).expect("pairs").iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>(),
        ["bundle", "nav", "modalClass", "modalTitle", "tab", "focus"],
        "the keyboard in a hand-made frame has no window, so it isn't up"
    );
}

#[test]
fn only_the_foreground_app_window_is_read() {
    // Settings' keyboard capture has a second app window and SpringBoard's windows: the focused app window's tree is the one read.
    let frame = captured(KEYBOARD);
    assert_eq!(who(&frame).components.bundle_id.as_deref(), Some("com.apple.Preferences"));
    // A system alert (SpringBoard's) is not the app's tree.
    let alert = captured(ALERT);
    assert!(alert["windows"].as_array().expect("windows").iter().any(|w| w["kind"] == "alert"));
    assert_eq!(identity(&alert), None);
}

#[test]
fn a_watch_diff_says_the_identity_changed_and_a_receiver_applies_it() {
    use crate::wire::Frame;
    let settings = Frame::new(&captured(include_str!("../testdata/a11y-axserver-links-ios27.2.json"))).expect("frame");
    let pane = Frame::new(&captured(ACCESSIBILITY)).expect("frame");
    let d = settings.diff(&pane);
    let said = d.screen_identity.clone().expect("the identity moved").expect("to another one");
    assert_eq!(said.components.navigation_title.as_deref(), Some("Accessibility"));
    let mut held = settings.clone();
    held.apply(&d).expect("applies");
    assert_eq!(held.to_value()["screen_identity"], pane.to_value()["screen_identity"]);
    assert!(pane.diff(&pane).is_empty(), "the same screen says nothing");
    // Into a screen with no signal: null, present.
    let blank = Frame::new(&captured(WEB)).expect("frame");
    assert_eq!(pane.diff(&blank).screen_identity, Some(None));
}
