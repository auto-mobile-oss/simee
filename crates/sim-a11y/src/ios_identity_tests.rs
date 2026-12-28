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
        turning: false,
        safe_area: None,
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
    // Safari's page, a Safari view controller and a text view: no title bar, tab, alert, focus or keyboard
    // in the foreground app's tree.
    for (name, capture) in [("web", WEB), ("safarivc", SAFARI_VC), ("textview", TEXTVIEW)] {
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
    // One name per alert, whichever rule matched: the runner's own (`UIAlertController`, `UIActionSheet`).
    for (t, class) in [(7, "UIAlertController"), (5, "UIActionSheet")] {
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

/// The recorded location prompt's capture, with `edit` applied to its processes: SpringBoard's alert
/// window (`SBAlertItemWindow`) and Maps' one window are the recorded ones.
fn alert_capture(edit: impl FnOnce(&mut Vec<Value>, Value)) -> Value {
    let mut capture: Value = serde_json::from_str(ALERT).expect("json");
    let processes = capture["processes"].as_array_mut().expect("processes");
    let springboard = processes.iter_mut().find(|p| p["bundle"] == "com.apple.springboard").expect("SpringBoard");
    let windows = springboard["tree"]["children"].as_array_mut().expect("windows");
    let at = windows.iter().position(|w| w["class"] == "SBAlertItemWindow").expect("the alert window");
    let alert = windows.remove(at);
    edit(processes, alert);
    captured(&capture.to_string())
}

fn app_process<'a>(processes: &'a mut [Value], bundle: &str) -> &'a mut Value {
    processes.iter_mut().find(|p| p["bundle"] == bundle).expect("process")
}

const PROMPT: &str = "Allow \u{201c}Maps\u{201d} to use your location?";

fn is_the_prompt(id: &ScreenIdentity, bundle: &str) {
    assert_eq!(id.confidence, IdentityConfidence::High);
    assert_eq!(id.components.bundle_id.as_deref(), Some(bundle));
    assert_eq!(id.components.modal_class.as_deref(), Some("UIAlertController"), "one name for an alert, whichever rule matched");
    assert_eq!(id.components.modal_title.as_deref(), Some(PROMPT));
    assert_eq!(id.key, format!(r#"[["bundle","{bundle}"],["modalClass","UIAlertController"],["modalTitle","{PROMPT}"]]"#));
}

#[test]
fn a_springboard_alert_over_an_app_is_that_apps_modal_as_the_runner_appends_it() {
    // The recording itself: SpringBoard's alert window over Maps' one window (ElementLocator.swift:585-590).
    let frame = captured(ALERT);
    assert!(frame["windows"].as_array().expect("windows").iter().any(|w| w["kind"] == "alert" && w["app"] == "com.apple.springboard"));
    is_the_prompt(&who(&frame), "com.apple.Maps");
    assert_eq!(frame["screen_identity"]["components"]["bundle_id"], "com.apple.Maps");
}

#[test]
fn an_apps_own_alert_is_reported_whether_it_is_the_whole_window_or_a_second_one() {
    // The recorded alert view as the only window of an app: the window's kind is `alert`, not `app`.
    let alone = alert_capture(|processes, alert| {
        processes.retain(|p| p["bundle"] != "com.apple.Maps");
        let mut app = processes[0].clone();
        app["bundle"] = json!("com.example.app");
        app["role"] = json!("app");
        app["pid"] = json!(4242);
        app["tree"]["children"] = json!([alert]);
        processes.push(app);
    });
    let window = alone["windows"].as_array().expect("windows").iter().find(|w| w["app"] == "com.example.app").expect("the app's window");
    assert_eq!(window["kind"], "alert");
    is_the_prompt(&who(&alone), "com.example.app");
    // As a second window of an app that has a window of its own.
    let second = alert_capture(|processes, alert| {
        app_process(processes, "com.apple.Maps")["tree"]["children"].as_array_mut().expect("windows").push(alert);
    });
    assert_eq!(second["windows"].as_array().expect("windows").iter().filter(|w| w["app"] == "com.apple.Maps").count(), 2);
    is_the_prompt(&who(&second), "com.apple.Maps");
}

#[test]
fn an_alert_over_the_home_screen_is_springboards_own() {
    // No app in front: the runner's foreground is SpringBoard, and the alert is in its tree.
    let home = alert_capture(|processes, alert| {
        processes.retain(|p| p["bundle"] == "com.apple.springboard");
        processes[0]["tree"]["children"].as_array_mut().expect("windows").push(alert);
    });
    is_the_prompt(&who(&home), "com.apple.springboard");
    // The Home Screen with no alert has no signal.
    let bare = alert_capture(|processes, _| processes.retain(|p| p["bundle"] == "com.apple.springboard"));
    assert_eq!(identity(&bare), None);
}

fn window(app: &str, kind: &str, layer: i64, focused: bool, children: Vec<Value>) -> Value {
    json!({"id": layer, "kind": kind, "app": app, "display": 0, "layer": layer, "active": focused, "focused": focused,
           "root": {"role": "group", "native": {"base_class": "UIWindow"}, "children": children}})
}

fn frame_of(windows: Vec<Value>) -> Value {
    json!({"platform": "ios", "displays": [{"id": 0, "width": 1206, "height": 2622, "scale": 3.0}], "windows": windows})
}

#[test]
fn every_window_of_the_app_is_read_and_alerts_come_last() {
    let bar = |title: &str| node("UINavigationBar", None, vec![node("UILabel", Some(title), vec![])]);
    // An overlay window above the app's own (and first in the frame) with no title of its own
    // doesn't hide the title beneath it.
    let overlay = window("com.example.app", "app", 3, false, vec![node("UIView", Some("Toast"), vec![])]);
    let main = window("com.example.app", "app", 2, true, vec![bar("Inbox")]);
    assert_eq!(who(&frame_of(vec![overlay, main])).components.navigation_title.as_deref(), Some("Inbox"));
    // An alert's own field is read after the app's: the app's focused field names the screen.
    let field = |id: &str| json!({"role": "text_field", "identifier": id, "focused": true, "native": {"base_class": "UITextField"}, "children": []});
    let alert = json!({"label": "Sign in", "native": {"automation_type": 7}, "children": [field("alert.user")]});
    let before = window("com.example.app", "alert", 4, true, vec![alert]);
    let app = window("com.example.app", "app", 2, false, vec![field("app.search")]);
    let id = who(&frame_of(vec![before, app]));
    assert_eq!(id.components.focused_element_id.as_deref(), Some("app.search"));
    assert_eq!(id.components.modal_title.as_deref(), Some("Sign in"));
}

#[test]
fn a_view_service_in_front_is_keyed_by_its_host() {
    let remote = json!({"role": "group", "native": {"remote_app": "com.apple.SafariViewService"}, "children": []});
    let host = window("com.example.host", "app", 2, false, vec![remote]);
    let service = window("com.apple.SafariViewService", "app", 3, true, vec![node("UINavigationBar", Some("Example Domain"), vec![])]);
    let id = who(&frame_of(vec![service, host]));
    assert_eq!(id.components.bundle_id.as_deref(), Some("com.example.host"), "not the service");
    assert_eq!(id.components.navigation_title.as_deref(), Some("Example Domain"), "the service's windows are read");
    assert_eq!(id.key, r#"[["bundle","com.example.host"],["nav","Example Domain"]]"#);
    // The recording has that link: the host's tree names the service.
    let recorded = captured(SAFARI_VC);
    let hosted =
        recorded["windows"].as_array().expect("windows").iter().any(|w| {
            w["app"] == "dev.simee.remoteprobe" && w["root"].to_string().contains("\"remote_app\":\"com.apple.SafariViewService\"")
        });
    assert!(hosted, "the recorded host names its view service");
}

#[test]
fn the_first_focused_node_with_a_name_is_the_focus() {
    let anon = json!({"role": "group", "focused": true, "native": {}, "children": []});
    let named =
        json!({"role": "text_field", "focused": true, "identifier": "email", "native": {"base_class": "UITextField"}, "children": []});
    let id = who(&frame_of(vec![window("com.example.app", "app", 2, true, vec![anon, named])]));
    assert_eq!(id.components.focused_element_id.as_deref(), Some("email"));
    // A field with no identifier or label is named by its class.
    let plain = json!({"role": "text_field", "focused": true, "native": {"base_class": "UITextField"}, "children": []});
    assert_eq!(
        who(&frame_of(vec![window("com.example.app", "app", 2, true, vec![plain])])).components.focused_element_id.as_deref(),
        Some("UITextField")
    );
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

#[test]
fn an_element_of_the_sheet_type_is_a_sheet_even_on_an_alert_controllers_view() {
    // Type 5 on the view of an alert controller (`_UIAlertControllerView`): the sheet type is asked first.
    for class in ["_UIAlertControllerView", "_UIAlertControllerPhoneTVMacView", "UIAlertController"] {
        let sheet = json!({"label": "Share", "native": {"automation_type": 5, "class": class}, "children": []});
        assert_eq!(who(&app_frame(vec![sheet])).components.modal_class.as_deref(), Some("UIActionSheet"), "{class}");
        // Neighbor: the same view as an alert (type 7, or no type) stays an alert.
        for t in [json!(7), Value::Null] {
            let alert = json!({"label": "Sure?", "native": {"automation_type": t, "class": class}, "children": []});
            assert_eq!(who(&app_frame(vec![alert])).components.modal_class.as_deref(), Some("UIAlertController"), "{class}");
        }
    }
}

#[test]
fn a_prompt_over_an_app_whose_read_failed_is_keyed_to_that_app() {
    // The recorded prompt, but Maps' own read failed (an app just launched answers `AX 5`): the prompt is
    // still Maps', as `foreground` says.
    let failed = alert_capture(|processes, alert| {
        let maps = app_process(processes, "com.apple.Maps");
        let object = maps.as_object_mut().expect("process");
        object.remove("tree");
        object.insert("error".into(), json!("AX 5"));
        let springboard = app_process(processes, "com.apple.springboard");
        springboard["tree"]["children"].as_array_mut().expect("windows").push(alert);
    });
    assert!(failed["errors"].as_array().expect("errors").iter().any(|e| e["app"] == "com.apple.Maps"), "the read failed");
    is_the_prompt(&who(&failed), "com.apple.Maps");
    // Neighbor: with no failed read the same frame's prompt over SpringBoard's own home screen stays SpringBoard's.
    let home = alert_capture(|processes, alert| {
        processes.retain(|p| p["bundle"] == "com.apple.springboard");
        processes[0]["tree"]["children"].as_array_mut().expect("windows").push(alert);
    });
    is_the_prompt(&who(&home), "com.apple.springboard");
    // A failed read of a SpringBoard-hosted process (the widget renderer) is not an app in front.
    let mut widgets = alert_capture(|processes, alert| {
        processes.retain(|p| p["bundle"] == "com.apple.springboard");
        processes[0]["tree"]["children"].as_array_mut().expect("windows").push(alert);
    });
    widgets["errors"] = json!([{"pid": 9, "app": "com.apple.chrono.WidgetRenderer-Default", "error": "AX 5"}]);
    is_the_prompt(&who(&widgets), "com.apple.springboard");
}

#[test]
fn a_view_service_whose_host_cannot_be_found_is_keyed_by_the_service() {
    let service = window("com.apple.SafariViewService", "app", 3, true, vec![node("UINavigationBar", Some("Example Domain"), vec![])]);
    let stranger = window("com.example.other", "app", 2, false, vec![node("UINavigationBar", Some("Other"), vec![])]);
    let id = who(&frame_of(vec![service, stranger]));
    assert_eq!(id.components.bundle_id.as_deref(), Some("com.apple.SafariViewService"));
    assert_eq!(id.components.navigation_title.as_deref(), Some("Example Domain"), "only its own windows");
}

#[test]
fn an_apps_alert_window_is_read_after_its_other_windows() {
    let bar = |title: &str| node("UINavigationBar", None, vec![node("UILabel", Some(title), vec![])]);
    // The alert window is first in the frame (it is in front) and has a title of its own; the app's
    // own window is read first, as the app's own order has it.
    let alert = window("com.example.app", "alert", 4, true, vec![bar("Overlay")]);
    let app = window("com.example.app", "app", 2, false, vec![bar("Inbox")]);
    assert_eq!(who(&frame_of(vec![alert, app])).components.navigation_title.as_deref(), Some("Inbox"));
    // Neighbor: two app windows keep the frame's order.
    let front = window("com.example.app", "app", 3, true, vec![bar("Front")]);
    let back = window("com.example.app", "app", 2, false, vec![bar("Back")]);
    assert_eq!(who(&frame_of(vec![front, back])).components.navigation_title.as_deref(), Some("Front"));
}

/// A captured tree written as an outline (one node per line, two spaces a level: role, class, `type=N`,
/// `[bounds]`, then `label="…"`, `identifier="…"` and `selected=true`), as a frame's root node.
fn outline(text: &str) -> Value {
    fn member<'a>(line: &'a str, name: &str) -> Option<&'a str> {
        let rest = line.split_once(&format!(" {name}=\""))?.1;
        Some(&rest[..rest.find('"')?])
    }
    let mut stack: Vec<(usize, Value)> = Vec::new();
    // Attach every open node of depth `depth` or deeper to its parent; the root stays.
    let close = |stack: &mut Vec<(usize, Value)>, depth: usize| {
        while stack.len() > 1 && stack.last().is_some_and(|(d, _)| *d >= depth) {
            let (_, done) = stack.pop().expect("a node");
            stack.last_mut().expect("a parent").1["children"].as_array_mut().expect("children").push(done);
        }
    };
    for line in text.lines() {
        let depth = line.len() - line.trim_start().len();
        close(&mut stack, depth);
        let mut words = line.split_whitespace();
        let (role, class) = (words.next().expect("role"), words.next().expect("class"));
        let kind: i64 = line.split_once(" type=").and_then(|(_, t)| t.split(' ').next()?.parse().ok()).expect("type");
        let mut n = json!({"role": role, "native": {"class": class, "automation_type": kind}, "children": []});
        for name in ["label", "identifier"] {
            if let Some(v) = member(line, name) {
                n[name] = json!(v);
            }
        }
        if line.ends_with(" selected=true") {
            n["selected"] = json!(true);
        }
        stack.push((depth, n));
    }
    close(&mut stack, 1);
    stack.pop().expect("a root").1
}

const IPAD_TABS: &str = include_str!("../testdata/ios27.2-ipad-floating-tab-bar.outline");
const ACTION_SHEET: &str = include_str!("../testdata/ios27.2-action-sheet.outline");

/// The iPad frame with `tab` the selected one of its two floating tab items.
fn ipad_tabs(tab: &str) -> String {
    IPAD_TABS
        .lines()
        .map(|l| match (l.contains("_UIFloatingTabBarItem"), l.contains(&format!("label=\"{tab}\""))) {
            (true, true) if !l.ends_with(" selected=true") => format!("{l} selected=true"),
            (true, false) => l.trim_end_matches(" selected=true").to_owned(),
            _ => l.to_owned(),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn the_selected_item_of_the_ipads_floating_tab_bar_is_the_tab_and_a_bare_identifier_is_no_title() {
    // The navigation bar has only `identifier: "Home"`: AutoMobile reads a bar's text, never its resource id
    // (`textOf`, IosScreenIdentity.ts:72-74), so there is no title and the tab alone is the identity.
    for tab in ["Home", "Second"] {
        let id = who(&app_frame(vec![outline(&ipad_tabs(tab))]));
        assert_eq!(id.components.navigation_title, None, "{tab}");
        assert_eq!(id.components.selected_tab.as_deref(), Some(tab));
        assert_eq!(id.confidence, IdentityConfidence::Medium, "the existing rule for a selected tab");
        assert_eq!(id.key, format!(r#"[["bundle","com.example.app"],["tab","{tab}"]]"#));
    }
    // Neighbor: with no item selected there is no signal.
    assert_eq!(identity(&app_frame(vec![outline(&ipad_tabs("None"))])), None);
}

#[test]
fn a_selected_list_row_beside_the_floating_tab_bar_is_not_the_tab() {
    let row = "list_item UITableViewCell type=75 [0,300 1668x60] label=\"Row\" selected=true";
    let with_row = IPAD_TABS.replacen(
        "              group _UIFloatingBarContainerView",
        &format!("              {row}\n              group _UIFloatingBarContainerView"),
        1,
    );
    assert!(with_row.contains(row));
    // The row comes before the bar in the tree, and the bar's selection is still the tab.
    assert_eq!(who(&app_frame(vec![outline(&with_row)])).components.selected_tab.as_deref(), Some("Home"));
    // With nothing selected in the bar, the row alone is no tab and the frame has no identity.
    let only_row = ipad_tabs("None").replacen(
        "              group _UIFloatingBarContainerView",
        &format!("              {row}\n              group _UIFloatingBarContainerView"),
        1,
    );
    assert_eq!(identity(&app_frame(vec![outline(&only_row)])), None, "a row is no tab");
}

#[test]
fn a_real_action_sheet_is_named_as_the_alert_the_data_makes_it() {
    // iOS 27.2: `_UIAlertControllerPhoneTVMacView`, element type 3, as an alert's is; nothing in the tree
    // (class, type, layout, action views) tells them apart, so the name stays the alert's (#4617).
    let sheet = who(&app_frame(vec![outline(ACTION_SHEET)]));
    assert_eq!(sheet.components.modal_class.as_deref(), Some("UIAlertController"));
    assert_eq!(sheet.components.modal_title.as_deref(), Some("Fixture Sheet"));
    assert_eq!(sheet.confidence, IdentityConfidence::High);
    assert_eq!(sheet.key, r#"[["bundle","com.example.app"],["modalClass","UIAlertController"],["modalTitle","Fixture Sheet"]]"#);
    // The recorded alert's view has the same class and type.
    let alert = who(&captured(ALERT));
    assert_eq!(alert.components.modal_class, sheet.components.modal_class);
}
