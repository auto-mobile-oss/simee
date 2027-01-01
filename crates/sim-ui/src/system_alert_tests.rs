use serde_json::{Value, json};

use super::*;
use sim_core::a11y::ios_ax::{Reply, Screen, parse};
use sim_core::a11y::ios_wire::{self, Read};

const ANDROID: &str = include_str!("../../sim-a11y/testdata/a11y-observe-android-api36.jsonl");
const IOS_ALERT: &str = include_str!("../../sim-a11y/testdata/a11y-axserver-alert-ios26.5.json");
const IOS_KEYBOARD: &str = include_str!("../../sim-a11y/testdata/a11y-axserver-keyboard-ios27.2.json");
const RESOLVER: &str = include_str!("../testdata/observe-resolver-api36.json");
const ANR_PENDING: &str = include_str!("../../sim-core/testdata/dumpsys-window-windows-anr-pending-api36.txt");
const ANR_FOCUSED: &str = include_str!("../../sim-core/testdata/dumpsys-window-windows-anr-focused-api36.txt");

fn node(key: &str, role: &str, label: Option<&str>, id: Option<&str>, children: Vec<Value>) -> Value {
    json!({"key": key, "role": role, "label": label, "identifier": id, "bounds": {"x": 0, "y": 0, "width": 10, "height": 10}, "children": children})
}

fn android_frame(kind: &str, title: Option<&str>, root: Value) -> ObserveFrame {
    let v = json!({"wire": 1, "frame": "observe", "platform": "android", "epoch": "e", "seq": 1, "device_uptime_ms": 1, "source": "uiautomation",
        "read_ms": 1, "displays": [], "windows": [{"id": 5, "kind": kind, "app": "android", "title": title, "bounds": {"x": 0, "y": 0, "width": 720, "height": 1280},
        "display": 0, "layer": 0, "active": true, "focused": true, "pip": false, "hash": "h", "root": root}]});
    ObserveFrame::from_value(&v).expect("frame")
}

fn permission_frame(buttons: &[(&str, &str)]) -> ObserveFrame {
    let pc = "com.android.permissioncontroller:id/";
    let mut kids = vec![node("m", "text", Some("Allow Maps to use your files?"), Some(&format!("{pc}permission_message")), vec![])];
    for (i, (id, label)) in buttons.iter().enumerate() {
        kids.push(node(&format!("b{i}"), "button", Some(label), Some(&format!("{pc}{id}")), vec![]));
    }
    android_frame("alert", None, node("r", "group", None, Some(&format!("{pc}grant_dialog")), kids))
}

fn aerr_frame(title: &str, with_wait: bool) -> ObserveFrame {
    let mut kids = vec![
        node("t", "text", Some("App isn't responding"), Some("android:id/alertTitle"), vec![]),
        node("c", "button", Some("Close app"), Some("android:id/aerr_close"), vec![]),
        node("i", "button", Some("App info"), Some("android:id/aerr_app_info"), vec![]),
    ];
    if with_wait {
        kids.push(node("w", "button", Some("Wait"), Some("android:id/aerr_wait"), vec![]));
    }
    android_frame("alert", Some(title), node("r", "group", None, None, kids))
}

fn ios(json: &str) -> ObserveFrame {
    let screen = Screen { scale: 3.0, width_px: 1206, height_px: 2622 };
    let Reply::Observation(o) = parse(json.as_bytes(), screen).expect("parses") else { panic!("not an observation") };
    let read = Read {
        device: "U",
        epoch: "00000000000000aa",
        seq: 1,
        captured_ns: 1,
        device_uptime_ms: 1,
        rotation: 0,
        rotation_error: None,
        turning: false,
        safe_area: None,
    };
    ObserveFrame::from_value(&ios_wire::observe_frame(&o, screen, &read)).expect("frame")
}

fn ios_alert(buttons: &[&str], message: &str) -> ObserveFrame {
    let kids: Vec<Value> = std::iter::once(node("m", "text", Some(message), None, vec![]))
        .chain(buttons.iter().enumerate().map(|(i, l)| node(&format!("b{i}"), "button", Some(l), None, vec![])))
        .collect();
    let mut f = android_frame("alert", None, node("r", "group", None, None, kids));
    f.platform = "ios".into();
    f
}

#[test]
fn system_alert_a_frame_without_an_alert_gives_none() {
    let frames: Vec<ObserveFrame> =
        ANDROID.lines().map(|l| ObserveFrame::from_value(&serde_json::from_str(l).expect("json")).expect("frame")).collect();
    assert!(detect(&frames[0]).is_none() && detect(&frames[2]).is_none() && detect(&frames[3]).is_none());
    assert!(detect(&ios(IOS_KEYBOARD)).is_none());
    assert!(detect_window_dump("WINDOW MANAGER WINDOWS\n  Window #0 Window{1 u0 StatusBar}:\n").is_none());
}

#[test]
fn system_alert_the_recorded_api_36_anr_windows_are_a_system_anr() {
    for dump in [ANR_PENDING, ANR_FOCUSED] {
        let a = detect_window_dump(dump).expect("anr");
        assert_eq!((a.kind, a.process.as_deref(), a.system_process), (Kind::Anr, Some("com.android.systemui"), true));
        assert!(pick(&a, &Press::Accept).is_err(), "a dump lists no buttons to press");
    }
}

#[test]
fn system_alert_the_recorded_location_prompt_is_a_location_alert() {
    let line = ANDROID.lines().nth(1).expect("frame 1");
    let frame = ObserveFrame::from_value(&serde_json::from_str(line).expect("json")).expect("frame");
    let a = detect(&frame).expect("alert");
    assert_eq!(a.kind, Kind::Location);
    assert_eq!(a.title.as_deref(), Some("Allow Camera to access this device’s location?"));
    let kinds: Vec<_> = a.buttons.iter().map(|b| (b.label.as_deref().unwrap_or(""), b.kind)).collect();
    assert_eq!(
        kinds,
        [("While using the app", ButtonKind::Allow), ("Only this time", ButtonKind::AllowOnce), ("Don’t allow", ButtonKind::Deny)]
    );
    assert_eq!(pick(&a, &Press::Accept).expect("accept").label.as_deref(), Some("While using the app"));
    assert_eq!(pick(&a, &Press::Deny).expect("deny").label.as_deref(), Some("Don’t allow"));
    assert_eq!(pick(&a, &Press::parse("only this time")).expect("label").kind, ButtonKind::AllowOnce);
}

#[test]
fn system_alert_android_permission_buttons_in_each_form() {
    let f = permission_frame(&[("permission_allow_button", "Allow"), ("permission_deny_button", "Don't allow")]);
    let a = detect(&f).expect("alert");
    assert_eq!(a.kind, Kind::Permission);
    assert_eq!(pick(&a, &Press::Accept).expect("accept").key, "b0");
    assert_eq!(pick(&a, &Press::Deny).expect("deny").key, "b1");

    let f = permission_frame(&[
        ("permission_allow_foreground_only_button", "Erlauben"),
        ("permission_allow_one_time_button", "Nur dieses Mal"),
        ("permission_deny_and_dont_ask_again_button", "Ablehnen"),
    ]);
    let a = detect(&f).expect("alert");
    let kinds: Vec<_> = a.buttons.iter().map(|b| b.kind).collect();
    assert_eq!(kinds, [ButtonKind::Allow, ButtonKind::AllowOnce, ButtonKind::Deny]);

    // Only "this time" to grant: accept falls back to it.
    let f = permission_frame(&[("permission_allow_one_time_button", "Only this time"), ("permission_deny_button", "Don't allow")]);
    assert_eq!(pick(&detect(&f).expect("alert"), &Press::Accept).expect("accept").key, "b0");
}

#[test]
fn system_alert_pick_by_label_is_whole_label_and_names_what_exists() {
    let a = detect(&permission_frame(&[("permission_allow_button", "Allow"), ("permission_deny_button", "Don’t allow")])).expect("alert");
    assert_eq!(pick(&a, &Press::parse("don't allow")).expect("curly apostrophe").key, "b1");
    let err = pick(&a, &Press::parse("allo")).expect_err("a prefix is not a label");
    assert!(err.contains("Allow") && err.contains("allo"), "{err}");
    assert_eq!(Press::parse(" Accept "), Press::Accept);
    assert_eq!(Press::parse("DENY"), Press::Deny);
}

#[test]
fn system_alert_an_app_anr_closes_on_deny_a_system_anr_never_does() {
    let a = detect(&aerr_frame("Application Not Responding: com.example.app", true)).expect("anr");
    assert_eq!((a.kind, a.system_process), (Kind::Anr, false));
    assert_eq!(pick(&a, &Press::Accept).expect("accept").label.as_deref(), Some("Wait"));
    assert_eq!(pick(&a, &Press::Deny).expect("deny").label.as_deref(), Some("Close app"));
    assert_eq!(pick(&a, &Press::parse("App info")).expect("label").kind, ButtonKind::Other);

    let a = detect(&aerr_frame("Application Not Responding: com.android.systemui", true)).expect("anr");
    assert!(a.system_process);
    for press in [Press::Accept, Press::Deny, Press::parse("wait")] {
        assert_eq!(pick(&a, &press).expect("wait").label.as_deref(), Some("Wait"), "{press:?}");
    }
    for press in [Press::parse("Close app"), Press::parse("App info")] {
        assert!(pick(&a, &press).is_err(), "{press:?}");
    }
}

#[test]
fn system_alert_a_crash_dialog_is_closed_either_way() {
    let a = detect(&aerr_frame("Application Error: com.example.app", false)).expect("crash");
    assert_eq!((a.kind, a.process.as_deref()), (Kind::Crash, Some("com.example.app")));
    for press in [Press::Accept, Press::Deny] {
        assert_eq!(pick(&a, &press).expect("close").label.as_deref(), Some("Close app"));
    }
    // With no title, the ids alone tell a crash from an ANR.
    assert_eq!(detect(&aerr_frame("", false)).expect("crash").kind, Kind::Crash);
    let anr = detect(&aerr_frame("", true)).expect("anr");
    assert_eq!((anr.kind, anr.system_process), (Kind::Anr, true), "an unnamed process is waited out");
    assert_eq!(pick(&anr, &Press::Deny).expect("wait").label.as_deref(), Some("Wait"));
}

#[test]
fn system_alert_an_anr_titled_by_its_visible_title_is_wait_only() {
    // Observe's window title is the accessibility one, with no WindowManager prefix.
    let a = detect(&aerr_frame("System UI isn't responding", true)).expect("anr");
    assert_eq!((a.kind, a.process.as_deref(), a.system_process), (Kind::Anr, None, true));
    for press in [Press::Accept, Press::Deny, Press::parse("wait")] {
        assert_eq!(pick(&a, &press).expect("wait").label.as_deref(), Some("Wait"), "{press:?}");
    }
    assert!(pick(&a, &Press::parse("Close app")).is_err());
}

#[test]
fn system_alert_a_plain_dialog_is_other_with_positive_and_negative() {
    let root = node(
        "r",
        "group",
        None,
        None,
        vec![
            node("t", "text", Some("Delete?"), Some("android:id/alertTitle"), vec![]),
            node("n", "button", Some("Cancel"), Some("android:id/button2"), vec![]),
            node("p", "button", Some("Delete"), Some("android:id/button1"), vec![]),
        ],
    );
    let a = detect(&android_frame("alert", None, root)).expect("alert");
    assert_eq!((a.kind, a.title.as_deref()), (Kind::Other, Some("Delete?")));
    assert_eq!(pick(&a, &Press::Accept).expect("accept").key, "p");
    assert_eq!(pick(&a, &Press::Deny).expect("deny").key, "n");
}

#[test]
fn system_alert_the_recorded_ios_location_prompt_is_a_location_alert() {
    let a = detect(&ios(IOS_ALERT)).expect("alert");
    assert_eq!(a.kind, Kind::Location, "{a:?}");
    assert!(pick(&a, &Press::Accept).is_ok() && pick(&a, &Press::Deny).is_ok(), "{a:?}");
    assert_eq!(pick(&a, &Press::Deny).expect("deny").label.as_deref().map(|l| l.contains("Allow")), Some(true), "Don't Allow");
}

#[test]
fn system_alert_ios_permission_forms() {
    let a = detect(&ios_alert(&["Don’t Allow", "Allow Once", "Allow While Using App"], "“Maps” would like to use your location."))
        .expect("alert");
    assert_eq!(a.kind, Kind::Location);
    assert_eq!(pick(&a, &Press::Accept).expect("accept").label.as_deref(), Some("Allow While Using App"));
    assert_eq!(pick(&a, &Press::Deny).expect("deny").label.as_deref(), Some("Don’t Allow"));

    let a = detect(&ios_alert(&["Don’t Allow", "OK"], "“App” Would Like to Access the Camera")).expect("alert");
    assert_eq!(a.kind, Kind::Permission);
    assert_eq!(pick(&a, &Press::Accept).expect("OK grants beside a refusal").label.as_deref(), Some("OK"));
    let a = detect(&ios_alert(&["Ask App Not to Track", "Allow"], "Allow “App” to track your activity?")).expect("tracking");
    assert_eq!((a.kind, pick(&a, &Press::Deny).expect("deny").key.as_str()), (Kind::Permission, "b0"));
    // An app's own alert has no refusal: nothing on it is a grant to a policy.
    for own in [["OK", "Cancel"], ["Allow", "Later"], ["Continue", "Back"]] {
        assert_eq!(detect(&ios_alert(&own, "Sync now?")).expect("alert").kind, Kind::Other, "{own:?}");
    }
    let a = detect(&ios_alert(&["Nicht erlauben", "Erlauben"], "Zugriff")).expect("alert");
    assert_eq!(pick(&a, &Press::Accept).expect("accept").key, "b1");

    let a = detect(&ios_alert(&["Cancel", "Delete"], "Sure?")).expect("alert");
    assert_eq!(a.kind, Kind::Other);
    assert!(pick(&a, &Press::Accept).is_err());
    assert_eq!(pick(&a, &Press::parse("Delete")).expect("label").key, "b1");
}

/// iOS 27.2's contacts prompt gives each button twice, one inside the other, and its accept button
/// says "Continue" (seen on Maps).
#[test]
fn system_alert_ios_staged_prompt_lists_each_button_once() {
    let mut f = ios_alert(&["Don’t Allow", "Continue"], "Allow “Maps” to access your contacts?");
    let root = f.windows[0].root.as_mut().expect("root");
    for (x, b) in root.children.iter_mut().skip(1).enumerate() {
        b.bounds = serde_json::from_value(json!({"x": x * 500, "y": 1646, "width": 420, "height": 144})).expect("bounds");
        let mut inner = b.clone();
        inner.key = format!("{}/button", b.key);
        b.children = vec![inner];
    }
    let a = detect(&f).expect("alert");
    let keys: Vec<_> = a.buttons.iter().map(|b| (b.key.as_str(), b.kind)).collect();
    assert_eq!((a.kind, keys), (Kind::Permission, vec![("b0", ButtonKind::Deny), ("b1", ButtonKind::Allow)]));
}

#[test]
fn system_alert_every_row_of_the_paste_table_matches() {
    let rows: Vec<_> = paste_rows().collect();
    assert!(rows.len() >= 55, "{} rows", rows.len());
    for (locale, allow, deny) in rows {
        assert!(is_allow_paste_label(allow), "{locale}: {allow}");
        assert!(!is_allow_paste_label(deny), "{locale}: {deny} is a deny");
        let a = detect(&ios_alert(&[deny, allow], "App would like to paste from Other")).unwrap_or_else(|| panic!("{locale}"));
        assert_eq!(a.kind, Kind::Paste, "{locale}");
        assert_eq!(pick(&a, &Press::Accept).expect("accept").label.as_deref(), Some(allow), "{locale}");
        assert_eq!(pick(&a, &Press::Deny).expect("deny").label.as_deref(), Some(deny), "{locale}");
    }
}

#[test]
fn system_alert_paste_matching_is_exact() {
    assert!(is_allow_paste_label("  Allow Paste ") && is_allow_paste_label("Autoriser l'action Coller"), "trim and curly apostrophes");
    for not in ["Don't Allow Paste", "Allow", "Allow Pasteboard", "Paste", ""] {
        assert!(!is_allow_paste_label(not), "{not}");
    }
    // The other button of a paste prompt refuses it, whatever it says.
    let a = detect(&ios_alert(&["Never", "Allow Paste"], "m")).expect("paste");
    assert_eq!(pick(&a, &Press::Deny).expect("deny").label.as_deref(), Some("Never"));
}

/// An app's own alert is drawn in the app's window (seen on Reminders, iOS 27.2): the page behind it
/// lends it neither its title nor its buttons.
#[test]
fn system_alert_an_ios_apps_alert_leaves_the_page_behind_it_out() {
    let mut f = ios_alert(&["Back", "Search"], "Reminders");
    let mut view = node(
        "a",
        "group",
        Some("Enable iCloud Syncing?"),
        None,
        vec![
            node("t", "text", Some("Enable iCloud Syncing?"), None, vec![]),
            node("m2", "text", Some("To enjoy the latest features"), None, vec![]),
            node("n", "button", Some("Not Now"), None, vec![]),
            node("g", "button", Some("Go to Settings"), None, vec![]),
        ],
    );
    view["native"] = json!({"automation_type": 3, "class": "_UIAlertControllerPhoneTVMacView"});
    f.windows[0].root.as_mut().expect("root").children.push(serde_json::from_value(view).expect("node"));
    let a = detect(&f).expect("alert");
    let labels: Vec<_> = a.buttons.iter().filter_map(|b| b.label.as_deref()).collect();
    assert_eq!((a.title.as_deref(), labels), (Some("Enable iCloud Syncing?"), vec!["Not Now", "Go to Settings"]));
    assert_eq!((a.kind, a.message.as_deref()), (Kind::Other, Some("To enjoy the latest features")));
}

/// Reminders' contacts prompt says "locations" in its message (iOS 27.2), and its buttons name the
/// service and what they do in any language.
#[test]
fn system_alert_an_ios_privacy_prompt_is_read_by_its_button_ids() {
    let message = "Reminders uses Contacts for locations, like Home and Work";
    for labels in [["Don’t Allow", "Continue"], ["Ei", "Jatka"]] {
        let mut f = ios_alert(&labels, message);
        let kids = &mut f.windows[0].root.as_mut().expect("root").children;
        kids[1].identifier = Some("kTCCServiceAddressBook-deny-button".into());
        kids[2].identifier = Some("kTCCServiceAddressBook-learn-more-button".into());
        let a = detect(&f).expect("alert");
        let keys = (pick(&a, &Press::Accept).expect("accept").key.clone(), pick(&a, &Press::Deny).expect("deny").key.clone());
        assert_eq!((a.kind, keys), (Kind::Permission, ("b1".into(), "b0".into())), "{labels:?}");
    }
}

#[test]
fn system_alert_the_app_chooser_lists_its_apps_and_enabled_buttons() {
    let mut v: Value = serde_json::from_str(RESOLVER).expect("json");
    let a = detect(&ObserveFrame::from_value(&v).expect("frame")).expect("a chooser");
    assert_eq!((a.kind, a.title.as_deref(), a.message.as_deref()), (Kind::Chooser, Some("Share"), None));
    let labels: Vec<&str> = a.buttons.iter().filter_map(|b| b.label.as_deref()).collect();
    assert_eq!(labels, ["Save", "Read aloud", "Chrome"], "the rest is under the bar, and Just once waits for an app");
    assert_eq!(chooser_row(&a, &a.buttons[2]), Some((360, 998)));
    // Chosen: the two buttons take a press, and accept is the one that changes no default.
    fn enable(n: &mut Value) {
        if n["identifier"].as_str().is_some_and(|i| i.starts_with("android:id/button_")) {
            n["enabled"] = json!(true);
        }
        n["children"].as_array_mut().into_iter().flatten().for_each(enable);
    }
    enable(&mut v["windows"][0]["root"]);
    let a = detect(&ObserveFrame::from_value(&v).expect("frame")).expect("a chooser");
    let accept = pick(&a, &Press::Accept).expect("Just once");
    assert_eq!(accept.id.as_deref(), Some("android:id/button_once"));
    assert_eq!(chooser_row(&a, &accept), None, "a button takes a click");
    assert!(pick(&a, &Press::Deny).is_err());
}

#[test]
fn system_alert_open_in_is_the_last_of_two_springboard_buttons() {
    let mut a = detect(&ios_alert(&["Abbrechen", "Öffnen"], "In „Form“ öffnen?")).expect("alert");
    assert!(open_in_button(&a).is_none(), "an app's own alert");
    a.process = Some("com.apple.springboard".into());
    a.kind = Kind::Other;
    assert_eq!(open_in_button(&a).and_then(|b| b.label.as_deref()), Some("Öffnen"));
    a.kind = Kind::Permission;
    assert!(open_in_button(&a).is_none());
}

/// The contacts prompt's second page (iOS 27.2), an app's whole screen (#4854): the last button
/// shares every contact, whatever it is called, and there is no refusal.
#[test]
fn the_contacts_prompts_second_page_is_an_alert_whose_last_button_grants() {
    for labels in [["Select Contacts", "Share All 6 Contacts"], ["Valitse yhteystiedot", "Jaa kaikki 6"]] {
        let mut f = ios_alert(&labels, "How do you want to share contacts?");
        f.windows[0].kind = "app".into();
        assert!(detect(&f).is_none(), "an app's own page");
        f.windows[0].app = Some("com.apple.ContactsUI.LimitedAccessPromptView".into());
        let kids = &mut f.windows[0].root.as_mut().expect("root").children;
        kids[1].bounds = Some(sim_core::a11y::Bounds { x: 105, y: 2135, width: 996, height: 153 });
        kids[2].bounds = Some(sim_core::a11y::Bounds { x: 105, y: 2336, width: 996, height: 153 });
        let a = detect(&f).expect("alert");
        assert_eq!((a.kind, a.title.as_deref()), (Kind::Permission, Some("How do you want to share contacts?")));
        assert_eq!(pick(&a, &Press::Accept).expect("accept").label.as_deref(), Some(labels[1]));
        assert!(pick(&a, &Press::Deny).is_err());
    }
}

/// #4858: iOS asks before it hands an app a link of the app's own scheme.
#[test]
fn system_alert_open_in_is_accepted_with_open_and_denied_with_cancel() {
    let a = detect(&ios_alert(&["Cancel", "Open"], "Open in “Maps”?")).expect("an alert");
    assert_eq!(pick(&a, &Press::Accept).expect("accept").label.as_deref(), Some("Open"));
    assert_eq!(pick(&a, &Press::Deny).expect("deny").label.as_deref(), Some("Cancel"));
    let e = pick(&a, &Press::Label("Later".into())).expect_err("no such button");
    assert!(e.contains("has no button labeled `Later`"), "{e}");
    // Three buttons, or others beside Open, ask something else.
    let other = detect(&ios_alert(&["Cancel", "Open", "Share"], "A file arrived")).expect("an alert");
    assert!(pick(&other, &Press::Accept).is_err());
}
