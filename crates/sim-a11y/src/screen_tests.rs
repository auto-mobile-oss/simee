use super::*;
use crate::{ax, uiautomator, wire};
use serde_json::Value;

const ANDROID_HOME: &str = include_str!("../../sim-core/testdata/observe/android-settings-api36.json");
const IOS_HOME: &str = include_str!("../../sim-core/testdata/observe/ios-settings-26.5.json");
const IOS_SEARCH: &str = include_str!("../../sim-core/testdata/observe/ios-settings-26.5-search.json");
const IOS_FORM: &str = include_str!("../testdata/a11y-ax-form-ios27.2.json");
const ANDROID_FORM: &str = include_str!("../testdata/a11y-uiautomator-api36-form.xml");
const ANDROID_SETTINGS34: &str = include_str!("../testdata/a11y-uiautomator-api34-settings.xml");

/// The app window's tree of a saved observe frame.
fn app_tree(frame: &str) -> A11yNode {
    let value: Value = serde_json::from_str(frame).expect("json");
    let f = wire::ObserveFrame::from_value(&value).expect("v1 frame");
    let root = f.windows.iter().find(|w| w.kind == "app").and_then(|w| w.root.as_ref()).expect("app window");
    serde_json::from_value(serde_json::to_value(root).expect("to value")).expect("A11yNode")
}

/// The same screen after the user scrolled to other rows: everything moved, the list shows its
/// second half, and every row there has another id and other text. Titles stay.
fn scrolled(tree: &A11yNode) -> A11yNode {
    fn go(n: &mut A11yNode, parent_class: Option<String>, in_scroll: bool) {
        let class = native_str(n, "class").map(str::to_string);
        if let Some(b) = &mut n.bounds {
            b.y -= 300;
        }
        let toolbar = parent_class.as_deref().is_some_and(|c| c.contains("Toolbar"));
        if in_scroll {
            n.identifier = n.identifier.as_ref().map(|i| format!("{i}_other"));
            n.label = n.label.as_ref().map(|l| format!("{l} (other)"));
            n.value = n.value.as_ref().map(|v| format!("{v} (other)"));
        } else if !is_title(n, None) && !is_tab_like(n) && !toolbar && n.heading != Some(true) {
            n.label = n.label.as_ref().map(|l| format!("{l} (new)"));
        }
        let inside = in_scroll || scrolls(n);
        if scrolls(n) {
            let drop = n.children.len() / 2;
            n.children.drain(..drop);
        }
        for c in &mut n.children {
            go(c, class.clone(), inside);
        }
    }
    let mut t = tree.clone();
    go(&mut t, None, false);
    t
}

/// The tree with its screen's title text replaced.
fn retitled(tree: &A11yNode, title: &str) -> A11yNode {
    fn go(n: &mut A11yNode, parent: Option<A11yNode>, title: &str) {
        if is_title(n, parent.as_ref()) {
            n.label = Some(title.into());
        }
        let me = n.without_children();
        for c in &mut n.children {
            go(c, Some(me.clone()), title);
        }
    }
    let mut t = tree.clone();
    go(&mut t, None, title);
    t
}

fn with_keyboard(tree: &A11yNode) -> A11yNode {
    let mut t = tree.clone();
    let mut kb = A11yNode::new(Role::Group);
    kb.native.insert("class".into(), "UIKeyboardImpl".into());
    let mut key = A11yNode::new(Role::Button);
    key.label = Some("q".into());
    kb.children.push(key);
    t.children.push(kb);
    t
}

fn ios_form() -> A11yNode {
    ax::convert(&serde_json::from_str(IOS_FORM).expect("ax json"), 3.0)
}

#[test]
fn a_scrolled_tree_with_new_data_is_the_same_screen() {
    for tree in [
        app_tree(ANDROID_HOME),
        app_tree(IOS_HOME),
        ios_form(),
        uiautomator::parse(ANDROID_FORM).expect("dump"),
        uiautomator::parse(ANDROID_SETTINGS34).expect("dump"),
    ] {
        let (a, b) = (fingerprint(&tree), fingerprint(&scrolled(&tree)));
        assert_eq!(a.hash, b.hash);
        assert!(same_screen(&a, &b), "similarity {}", content_similarity(&a, &b));
    }
}

#[test]
fn the_keyboard_is_not_part_of_the_screen() {
    for tree in [app_tree(IOS_HOME), uiautomator::parse(ANDROID_FORM).expect("dump")] {
        assert_eq!(fingerprint(&tree), fingerprint(&with_keyboard(&tree)));
    }
}

#[test]
fn different_screens_do_not_match() {
    let trees = [
        ("android home", app_tree(ANDROID_HOME)),
        ("android settings 34", uiautomator::parse(ANDROID_SETTINGS34).expect("dump")),
        ("android form", uiautomator::parse(ANDROID_FORM).expect("dump")),
        ("ios home", app_tree(IOS_HOME)),
        ("ios search", app_tree(IOS_SEARCH)),
        ("ios form", ios_form()),
    ];
    for (i, (an, a)) in trees.iter().enumerate() {
        for (bn, b) in &trees[i + 1..] {
            assert!(!same_screen(&fingerprint(a), &fingerprint(b)), "{an} matched {bn}");
        }
    }
}

/// A layout with an AppCompat toolbar whose title is a `TextView` with no id.
fn toolbar_screen(title: &str) -> A11yNode {
    let mut bar = A11yNode::new(Role::Group);
    bar.native.insert("class".into(), "androidx.appcompat.widget.Toolbar".into());
    let mut text = A11yNode::new(Role::Text);
    text.label = Some(title.into());
    text.native.insert("class".into(), "android.widget.TextView".into());
    bar.children.push(text);
    let mut root = A11yNode::new(Role::Application);
    root.children.push(bar);
    root
}

#[test]
fn the_same_layout_with_another_title_is_another_screen() {
    for (tree, title) in [(app_tree(IOS_HOME), "Network"), (toolbar_screen("Inbox"), "Sent")] {
        let other = retitled(&tree, title);
        assert_ne!(fingerprint(&tree).hash, fingerprint(&other).hash);
        assert!(!same_screen(&fingerprint(&tree), &fingerprint(&other)));
        assert_eq!(name(&other, None).name, title);
    }
    assert_eq!(name(&toolbar_screen("Inbox"), None).source, NameSource::Title);
}

#[test]
fn a_selected_tab_inside_a_scrolling_bar_still_tells_screens_apart() {
    let bar = |on: usize| {
        let mut list = A11yNode::new(Role::ScrollView);
        for (i, l) in ["Photos", "Videos", "Albums"].iter().enumerate() {
            let mut t = A11yNode::new(Role::Tab);
            t.label = Some((*l).into());
            t.selected = Some(i == on);
            list.children.push(t);
        }
        let mut root = A11yNode::new(Role::Application);
        root.children.push(list);
        root
    };
    assert!(!same_screen(&fingerprint(&bar(0)), &fingerprint(&bar(1))));
    assert!(same_screen(&fingerprint(&bar(1)), &fingerprint(&bar(1))));
}

#[test]
fn rows_with_ids_per_row_do_not_split_a_screen() {
    let page = |ids: &[&str]| {
        let mut list = A11yNode::new(Role::List);
        for id in ids {
            let mut row = A11yNode::new(Role::Group);
            row.identifier = Some((*id).into());
            row.label = Some(format!("row {id}"));
            list.children.push(row);
        }
        let mut root = A11yNode::new(Role::Application);
        root.children.push(list);
        root
    };
    let (a, b) = (page(&["item_1", "item_2", "item_3"]), page(&["item_40", "item_41", "item_42"]));
    assert_eq!(fingerprint(&a), fingerprint(&b));
}

#[test]
fn a_selected_tab_tells_two_screens_apart() {
    let tab = |label: &str, selected: bool| {
        let mut t = A11yNode::new(Role::Tab);
        t.label = Some(label.into());
        t.selected = Some(selected);
        t
    };
    let screen = |on: usize| {
        let mut root = A11yNode::new(Role::Application);
        root.children = vec![tab("Home", on == 0), tab("Profile", on == 1)];
        root
    };
    let (home, profile) = (screen(0), screen(1));
    assert!(!same_screen(&fingerprint(&home), &fingerprint(&profile)));
    assert_eq!(name(&home, None).name, "Home");
    assert_eq!(name(&profile, None).source, NameSource::Tab);
}

#[test]
fn a_screen_is_named_from_its_title_tab_or_activity_and_always_inferred() {
    let ios = name(&app_tree(IOS_HOME), None);
    assert_eq!((ios.name.as_str(), ios.source), ("Settings", NameSource::Title));
    let android = name(&app_tree(ANDROID_HOME), Some("com.android.settings.Settings$HomeActivity"));
    assert_eq!((android.name.as_str(), android.source), ("Settings$HomeActivity", NameSource::Activity));
    assert!(android.confidence < ios.confidence);
    let none = name(&A11yNode::new(Role::Application), None);
    assert_eq!((none.source, none.confidence), (NameSource::None, 0.0));
    assert!([&ios, &android, &none].iter().all(|n| n.inferred));
}

/// A node with a native `pane_title` (and the label of a title bar's text, when given).
fn pane(title: &str, label: Option<&str>, children: Vec<A11yNode>) -> A11yNode {
    let mut n = A11yNode::new(if label.is_some() { Role::Heading } else { Role::Group });
    n.label = label.map(str::to_owned);
    n.native.insert("pane_title".into(), Value::String(title.to_owned()));
    n.children = children;
    n
}

#[test]
fn a_panes_title_names_the_screen_above_a_title_read_off_the_layout() {
    // The app says it is `Wi-Fi`; the layout shows a heading `Network`.
    let heading = {
        let mut h = A11yNode::new(Role::Heading);
        h.label = Some("Network".into());
        h
    };
    let mut root = A11yNode::new(Role::Application);
    root.children = vec![pane("  Wi-Fi ", None, vec![heading])];
    let n = name(&root, Some("com.example.MainActivity"));
    assert_eq!((n.name.as_str(), n.source, n.confidence, n.inferred), ("Wi-Fi", NameSource::PaneTitle, PANE_TITLE_CONFIDENCE, true));
    let title = name(&app_tree(IOS_HOME), None);
    assert!(n.confidence > title.confidence, "a pane title is the tier above a title");
    // A user's name still wins over it.
    let mut names = Names::default();
    let hash = fingerprint(&root).hash;
    names.rename(&hash, "Home");
    assert_eq!(names.resolve(&hash, n).source, NameSource::User);
}

#[test]
fn the_first_non_blank_pane_title_in_document_order_names_it_and_the_keyboards_never_does() {
    let mut keyboard = pane("Keyboard", None, vec![]);
    keyboard.native.insert("package".into(), Value::String("com.google.android.inputmethod.latin".into()));
    let mut root = A11yNode::new(Role::Application);
    root.children = vec![keyboard, pane("   ", None, vec![pane("Inner", None, vec![])]), pane("Later", None, vec![])];
    assert_eq!(name(&root, None).name, "Inner", "the keyboard's and a blank one are skipped; the first in order wins");
    let mut none = A11yNode::new(Role::Application);
    none.children = vec![pane("", None, vec![])];
    assert_eq!(name(&none, Some("a.b.Main")).source, NameSource::Activity, "an empty pane title names nothing");
}

/// A frame of an app window (`pane` its pane title, if any), a status bar that always says `Status bar`, and the keyboard.
fn frame_with_panes(pane_title: Option<&str>) -> ObserveFrame {
    let node = |key: &str, pane: Option<&str>, kids: Vec<Value>| {
        let mut native = serde_json::json!({"class": "android.view.View", "package": "com.example"});
        if let Some(p) = pane {
            native["pane_title"] = Value::String(p.into());
        }
        serde_json::json!({"key": key, "role": "group", "label": null, "bounds": {"x": 0, "y": 0, "width": 100, "height": 100},
                           "enabled": true, "actions": [], "native": native, "children": kids})
    };
    let window = |id: i64, kind: &str, app: &str, layer: i64, focused: bool, root: Value| {
        serde_json::json!({"id": id, "kind": kind, "app": app, "bounds": {"x": 0, "y": 0, "width": 100, "height": 100}, "display": 0,
                           "layer": layer, "active": focused, "focused": focused, "pip": false, "hash": "", "root": root})
    };
    let frame = serde_json::json!({
        "wire": 1, "frame": "observe", "platform": "android", "device": "d", "epoch": "e", "seq": 1, "captured_ns": 1,
        "device_uptime_ms": 1, "source": "uiautomation", "read_ms": 1, "focus": null,
        "displays": [{"id": 0, "width": 100, "height": 100, "scale": 1.0, "rotation": 0}],
        "windows": [
            window(9, "status_bar", "com.android.systemui", 3, false, node("s", Some("Status bar"), vec![])),
            window(2, "app", "com.other", 1, false, node("o", None, vec![])),
            window(1, "app", "com.example", 0, true, node("a", pane_title, vec![node("b", None, vec![])])),
        ],
    });
    ObserveFrame::from_value(&frame).expect("a frame")
}

#[test]
fn the_foreground_app_windows_pane_title_names_the_frames_screen_and_a_system_windows_never_does() {
    let mut frame = frame_with_panes(Some("Settings"));
    assert_eq!(foreground_app_window(&frame).map(|w| w.id), Some(1), "the focused app window, not the topmost");
    let n = name_frame(&frame, None).expect("a name");
    assert_eq!((n.name.as_str(), n.source), ("Settings", NameSource::PaneTitle));
    // The primary window says which app is in front when another app window is also there.
    frame.primary_window = Some(crate::wire::PrimaryWindow { window: 2, app: Some("com.other".into()) });
    assert_eq!(foreground_app_window(&frame).map(|w| w.id), Some(2));
    assert_eq!(name_frame(&frame, Some("com.other.Main")).expect("a name").source, NameSource::Activity, "that window has no pane title");
    // The app window with no pane title is not named by the status bar's.
    let plain = name_frame(&frame_with_panes(None), Some("com.example.Main")).expect("a name");
    assert_eq!((plain.name.as_str(), plain.source), ("Main", NameSource::Activity));
    // No application window, no name.
    let mut system_only = frame_with_panes(Some("Settings"));
    system_only.windows.retain(|w| w.kind != "app");
    assert!(name_frame(&system_only, None).is_none());
}

#[test]
fn a_rows_title_is_not_the_screens() {
    // Android's `android:id/title` is every settings row's: it must not name the screen.
    let n = name(&app_tree(ANDROID_HOME), None);
    assert_ne!(n.name, "Network & internet");
}

#[test]
fn a_users_name_wins_and_stays_inferred() {
    let tree = app_tree(IOS_HOME);
    let fp = fingerprint(&tree);
    let mut names = Names::default();
    assert_eq!(names.resolve(&fp.hash, name(&tree, None)).name, "Settings");
    names.rename(&fp.hash, "  Home  ");
    let n = names.resolve(&fp.hash, name(&tree, None));
    assert_eq!((n.name.as_str(), n.source, n.confidence, n.inferred), ("Home", NameSource::User, 1.0, true));
    names.rename(&fp.hash, "");
    assert_eq!(names.resolve(&fp.hash, name(&tree, None)).source, NameSource::Title);
}

#[test]
fn the_detector_settles_then_reports_moves_and_recognizes_a_return() {
    let (home, search) = (app_tree(IOS_HOME), app_tree(IOS_SEARCH));
    let mut d = Detector::new(2);
    assert_eq!(d.observe(&home, None), None, "one read is not settled");
    let first = d.observe(&home, None).expect("settled");
    assert!(first.new_screen && first.from == first.to);
    assert_eq!(d.observe(&scrolled(&home), None), None, "a scroll on the screen is no move");
    assert_eq!(d.observe(&scrolled(&home), None), None);
    // A glimpse of another screen between reads (an animation) doesn't count.
    assert_eq!(d.observe(&search, None), None);
    assert_eq!(d.observe(&home, None), None);
    assert_eq!(d.screens().len(), 1);
    d.observe(&search, None);
    let to_search = d.observe(&search, None).expect("moved");
    assert_eq!((to_search.from, to_search.to, to_search.new_screen), (0, 1, true));
    d.observe(&scrolled(&home), None);
    let back = d.observe(&scrolled(&home), None).expect("back");
    assert_eq!((back.from, back.to, back.new_screen), (1, 0, false));
    assert!(back.confidence >= SAME_SCREEN_SIMILARITY);
    assert_eq!((d.screens().len(), d.screens()[0].visits, d.current().map(|s| s.id)), (2, 2, Some(0)));
}

#[test]
fn a_pane_title_is_the_screens_identity_ahead_of_its_fingerprint_and_part_of_the_fingerprint() {
    let mut app = A11yNode::new(Role::Application);
    app.native.insert("package".into(), Value::String("com.example".into()));
    app.children = vec![pane("Wi-Fi", None, vec![])];
    let who = identity(&app);
    assert_eq!(who.tier, IdentityTier::PaneTitle);
    assert_eq!(who.key, r#"[["package","com.example"],["paneTitle","Wi-Fi"]]"#, "AutoMobile's key");
    assert_eq!(who.confidence, PANE_TITLE_IDENTITY_CONFIDENCE);
    // The same layout under another pane title is another screen; without one the fingerprint identifies.
    let mut other = app.clone();
    other.children = vec![pane("Bluetooth", None, vec![])];
    assert_ne!(fingerprint(&app).hash, fingerprint(&other).hash);
    assert!(!same_screen(&fingerprint(&app), &fingerprint(&other)));
    assert_ne!(identity(&other).key, who.key);
    let plain = identity(&A11yNode::new(Role::Application));
    assert_eq!(plain.tier, IdentityTier::Fingerprint);
    assert!(plain.confidence < who.confidence);
    // A tree with no pane title keeps the fingerprint it had: the hash is unchanged by this tier.
    assert!(fingerprint(&app_tree(ANDROID_HOME)).pane_title.is_none());
    // The frame's own: the foreground app window's, not the status bar's.
    assert_eq!(identity_frame(&frame_with_panes(Some("Settings"))).map(|i| i.platform), Some(IdentityPlatform::Android));
    // AutoMobile has none without a pane title, where `identity` falls back to the fingerprint.
    assert_eq!(identity_frame(&frame_with_panes(None)), None);
    let id = identity_frame(&frame_with_panes(Some(" Settings "))).expect("an identity");
    assert_eq!(id.key, r#"[["package","com.example"],["paneTitle","Settings"]]"#);
    assert_eq!((id.source, id.confidence), (IdentitySource::Heuristic, IdentityConfidence::Medium), "AutoMobile's medium, in its word");
    assert_eq!(id.components.bundle_id.as_deref(), Some("com.example"));
}

#[test]
fn the_detector_tells_two_screens_apart_by_pane_title_and_keeps_each_ones_identity() {
    let screen = |title: &str| {
        let mut r = A11yNode::new(Role::Application);
        r.children = vec![pane(title, None, vec![])];
        r
    };
    let mut d = Detector::new(1);
    let first = d.observe(&screen("Wi-Fi"), None).expect("a screen");
    let second = d.observe(&screen("Bluetooth"), None).expect("another");
    assert!(first.new_screen && second.new_screen && first.to != second.to);
    assert_eq!(d.screens()[0].identity.tier, IdentityTier::PaneTitle);
    assert_ne!(d.screens()[0].identity.key, d.screens()[1].identity.key);
    assert_eq!(d.observe(&screen("Wi-Fi"), None).map(|t| (t.to, t.new_screen)), Some((first.to, false)), "a return is recognized");
}

// ---- The SDK's route (#4553) -----------------------------------------------------------------

fn route(destination: &str, arguments: &[(&str, &str)], metadata: &[(&str, &str)]) -> SdkRoute {
    let map = |m: &[(&str, &str)]| m.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect();
    SdkRoute { destination: destination.into(), arguments: map(arguments), metadata: map(metadata) }
}

/// AutoMobile's `deriveSdkNavigationScreenIdentity`.
#[test]
fn a_route_is_keyed_by_app_route_tab_presentation_and_arguments() {
    let id = |r: &SdkRoute| sdk_identity(IdentityPlatform::Android, "com.a", r);
    let plain = id(&route(" home ", &[], &[])).expect("named");
    assert_eq!((plain.source, plain.confidence), (IdentitySource::Sdk, IdentityConfidence::High));
    assert_eq!(plain.key, r#"[["bundle","com.a"],["route","home"]]"#);
    let all = route("item", &[("z", "1"), ("tab", "Shop"), ("id", "7"), ("empty", " ")], &[("modal", "sheet"), ("tab", "Other")]);
    let all = id(&all).expect("named");
    assert_eq!(
        all.key,
        r#"[["bundle","com.a"],["route","item"],["tab","Shop"],["presentation","sheet"],["argument","id","7"],["argument","z","1"]]"#
    );
    assert_eq!((all.components.selected_tab.as_deref(), all.components.presentation.as_deref()), (Some("Shop"), Some("sheet")));
    let switched = id(&route("Cart", &[], &[("type", "tab_switch")])).expect("named");
    assert_eq!(switched.components.selected_tab.as_deref(), Some("Cart"));
    assert_eq!(id(&route("  ", &[], &[])), None);
}

#[test]
fn the_sdks_route_goes_before_the_tree_and_an_ios_alert_before_the_route() {
    let mut f = serde_json::json!({"platform": "android", "primary_window": {"window": 1, "app": "com.a"}, "screen_identity": null});
    stamp_sdk_route(&mut f, |app| (app == "com.b").then(|| route("home", &[], &[])));
    assert!(f["screen_identity"].is_null(), "another app's route");
    stamp_sdk_route(&mut f, |app| (app == "com.a").then(|| route("home", &[], &[])));
    assert_eq!(f["screen_identity"]["components"], serde_json::json!({"bundle_id": "com.a", "navigation_route": "home"}));

    let window = serde_json::json!({"id": 1, "kind": "app", "app": "com.a", "display": 0, "layer": 0, "focused": true, "active": true,
        "bounds": {"x": 0, "y": 0, "width": 9, "height": 9}, "root": {"key": "a", "role": "group", "children": []}});
    let ios = |identity: serde_json::Value| {
        let mut f = serde_json::json!({"platform": "ios", "windows": [window], "screen_identity": identity});
        stamp_sdk_route(&mut f, |app| (app == "com.a").then(|| route("home", &[], &[])));
        f["screen_identity"]["source"].clone()
    };
    assert_eq!(ios(serde_json::Value::Null), "sdk");
    assert_eq!(ios(serde_json::json!({"source": "heuristic", "components": {"modal_class": "UIAlertController"}})), "heuristic");
}
