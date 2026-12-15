#![allow(clippy::unwrap_used)]

use super::*;
use crate::nav_graph::Graph;

/// Device captures (docs/research/ios-screen-identity.md): the library's report of one scripted
/// run, by app, runtime and device language.
fn capture(name: &str) -> &'static str {
    match name {
        "playground-ios27.2-en" => include_str!("../../testdata/ios-screen/playground-ios27.2-en.jsonl"),
        "playground-ios27.2-de" => include_str!("../../testdata/ios-screen/playground-ios27.2-de.jsonl"),
        "playground-ios27.2-ja" => include_str!("../../testdata/ios-screen/playground-ios27.2-ja.jsonl"),
        "settings-ios27.2-en" => include_str!("../../testdata/ios-screen/settings-ios27.2-en.jsonl"),
        "settings-ios27.2-de" => include_str!("../../testdata/ios-screen/settings-ios27.2-de.jsonl"),
        "settings-ios27.2-ja" => include_str!("../../testdata/ios-screen/settings-ios27.2-ja.jsonl"),
        "settings-ios18.6-en" => include_str!("../../testdata/ios-screen/settings-ios18.6-en.jsonl"),
        "settings-ios18.6-de" => include_str!("../../testdata/ios-screen/settings-ios18.6-de.jsonl"),
        "settings-ios18.6-ja" => include_str!("../../testdata/ios-screen/settings-ios18.6-ja.jsonl"),
        "fixture-swiftui-ios27.2-ja" => include_str!("../../testdata/ios-screen/fixture-swiftui-ios27.2-ja.jsonl"),
        "fixture-swiftui-ios18.6-en" => include_str!("../../testdata/ios-screen/fixture-swiftui-ios18.6-en.jsonl"),
        "fixture-uikit-ios27.2-ja" => include_str!("../../testdata/ios-screen/fixture-uikit-ios27.2-ja.jsonl"),
        "fixture-uikit-ios18.6-en" => include_str!("../../testdata/ios-screen/fixture-uikit-ios18.6-en.jsonl"),
        other => panic!("no capture {other}"),
    }
}

fn readings(name: &str) -> Vec<Reading> {
    Reader::new().read_all(capture(name)).unwrap()
}

fn keys(name: &str) -> Vec<String> {
    readings(name).into_iter().map(|r| r.screen.key).collect()
}

fn states(name: &str) -> usize {
    capture(name).lines().filter(|l| l.contains("\"kind\":\"state\"")).count()
}

#[test]
fn the_playground_reads_one_screen_per_step_keyed_by_its_own_types() {
    let k = keys("playground-ios27.2-en");
    let alerts = "Playground.AlertsDemo";
    assert_eq!(
        k,
        [
            "Playground.DiscoverTab",
            "Playground.DemosTab",
            "Playground.ErrorTrackingDemo",
            "Playground.DemosTab",
            alerts,
            "Playground.AlertsDemo>alert",
            alerts,
            "Playground.SheetContent",
            alerts,
            "Playground.DemosTab",
            "Playground.FilesPickerProbeView",
            "Playground.SettingsTab",
            "Playground.DiscoverTab",
        ]
    );
    // 13 steps, 13 reports, 13 readings: a tab switch is one, not one per controller that appears.
    assert_eq!(states("playground-ios27.2-en"), 13);
    let r = readings("playground-ios27.2-en");
    // A tab's stack root takes the tab's own type from the root view's body.
    assert_eq!((r[1].screen.source, r[1].tab), (Source::Inherited, Some(Tab { index: 1, count: 4 })));
    assert_eq!(r[10].screen.source, Source::Tab, "the Files tab has no stack");
    assert_eq!((r[2].screen.source, r[2].screen.name.as_deref()), (Source::Content, Some("Error Tracking")));
    let stack: Vec<&str> = r[2].stack.iter().map(|s| s.key.as_str()).collect();
    assert_eq!(stack, ["Playground.DemosTab", "Playground.ErrorTrackingDemo"]);
    assert_eq!(r[3].stack[0].source, Source::Inherited, "a stack's root is its tab");
    let sheet = r[7].presented.as_ref().unwrap();
    assert_eq!((sheet.style.as_deref(), sheet.over.key.as_str()), (Some("form_sheet"), alerts));
    assert_eq!(r[5].presented.as_ref().unwrap().style.as_deref(), Some("alert"));
    assert!(r.iter().all(|r| r.screen.stable));
}

#[test]
fn every_language_gives_the_same_keys() {
    for app in ["playground-ios27.2", "settings-ios27.2", "settings-ios18.6"] {
        let en = readings(&format!("{app}-en"));
        for lang in ["de", "ja"] {
            let other = readings(&format!("{app}-{lang}"));
            let stable =
                |r: &[Reading]| -> Vec<Option<String>> { r.iter().map(|x| x.screen.stable.then(|| x.screen.key.clone())).collect() };
            assert_eq!(stable(&en), stable(&other), "{app} en vs {lang}");
        }
    }
}

#[test]
fn settings_on_ios_18_names_its_uikit_panes_by_class() {
    let k = keys("settings-ios18.6-en");
    assert_eq!(
        k,
        [
            "SettingsApp.SettingsNavigationSplitView",
            "PSGGeneralController",
            "PSGAboutController",
            "PSGGeneralController",
            "SettingsApp.SettingsNavigationSplitView",
            "AccessibilitySettingsController",
            "SettingsApp.SettingsNavigationSplitView",
        ]
    );
    // The executable is `Preferences`; the module the hello lists is the app's own.
    let mut reader = Reader::new();
    reader.read_all(capture("settings-ios18.6-de")).unwrap();
    assert!(reader.modules().contains(&"SettingsApp".to_owned()));
    let de = readings("settings-ios18.6-de");
    assert_eq!((de[2].screen.key.as_str(), de[2].screen.name.as_deref()), ("PSGAboutController", Some("Info")));
}

#[test]
fn settings_on_ios_27_falls_back_to_titles_only_for_its_swiftui_panes() {
    let r = readings("settings-ios27.2-de");
    let seen: Vec<(&str, bool)> = r.iter().map(|x| (x.screen.key.as_str(), x.screen.stable)).collect();
    let split = "SettingsApp.SettingsNavigationSplitView";
    assert_eq!(
        seen,
        [
            (split, true),
            ("SettingsApp.SettingsNavigationSplitView>Allgemein", false),
            ("PSGAboutController", true),
            ("SettingsApp.SettingsNavigationSplitView>Allgemein", false),
            (split, true),
            ("AccessibilitySettingsController", true),
            (split, true),
        ]
    );
    assert_eq!(r[1].screen.source, Source::Title);
}

#[test]
fn a_value_pushed_destination_is_its_value_case() {
    for capture_name in ["fixture-swiftui-ios27.2-ja", "fixture-swiftui-ios18.6-en"] {
        let k = keys(capture_name);
        let (list, item) = ("ScreenIdSwiftUI.ListTab", "ScreenIdSwiftUI.Route.item");
        assert_eq!(
            k,
            [
                list,
                item,
                item,
                "ScreenIdSwiftUI.Route.untitled",
                item,
                list,
                "ScreenIdSwiftUI.SheetView",
                list,
                "ScreenIdSwiftUI.CoverView",
                list,
                "ScreenIdSwiftUI.OtherTab",
                list,
            ],
            "{capture_name}"
        );
        let r = readings(capture_name);
        // The same view pushed twice with different data: one key, two depths.
        assert_eq!((r[1].stack.len(), r[2].stack.len()), (2, 3));
        assert_eq!(r[3].screen.name, None, "the untitled screen has no name, and still a key");
        assert_eq!(r[8].presented.as_ref().unwrap().style.as_deref(), Some("over_full_screen"));
        assert_eq!(states(capture_name), r.len());
    }
}

#[test]
fn a_uikit_only_app_is_keyed_by_class_and_restoration_id() {
    for capture_name in ["fixture-uikit-ios27.2-ja", "fixture-uikit-ios18.6-en"] {
        let (home, detail) = ("ScreenIdUIKit.HomeViewController", "ScreenIdUIKit.DetailViewController");
        let settings = "ScreenIdUIKit.SettingsViewController";
        assert_eq!(
            keys(capture_name),
            [
                home,
                detail,
                detail,
                "UIViewController#plain-about",
                home,
                settings,
                home,
                detail,
                home,
                "ScreenIdUIKit.HomeViewController>alert",
                home,
                settings,
                home
            ],
            "{capture_name}"
        );
        let r = readings(capture_name);
        assert_eq!(r[5].presented.as_ref().unwrap().style.as_deref(), Some("page_sheet"));
        assert_eq!(r[7].presented.as_ref().unwrap().style.as_deref(), Some("full_screen"));
        assert_eq!(r[11].tab, Some(Tab { index: 1, count: 2 }));
        assert!(r.iter().all(|x| x.screen.source != Source::Title));
    }
}

#[test]
fn readings_feed_the_navigation_graph() {
    let mut g = Graph::default();
    for (i, r) in readings("playground-ios27.2-en").iter().enumerate() {
        g.apply(&r.to_navigation("dev.jasonpearson.automobile.Playground", 1_000 + i as i64));
    }
    assert_eq!(g.current.as_deref(), Some("Playground.DiscoverTab"));
    assert!(g.nodes.contains_key("Playground.ErrorTrackingDemo"));
    let Typed::Navigation { source, metadata, .. } = readings("playground-ios27.2-en")[2].to_navigation("a", 0) else {
        panic!("navigation")
    };
    let metadata = metadata.unwrap();
    assert_eq!((source.as_str(), metadata["name"].as_str(), metadata["key_source"].as_str()), (EVENT_SOURCE, "Error Tracking", "content"));
}

#[test]
fn a_repeated_state_and_a_title_change_are_not_new_screens() {
    let mut reader = Reader::new();
    let state = |seq: u64, title: &str| {
        format!(r#"{{"kind":"state","seq":{seq},"t":1.0,"root":{{"role":"root","class":"App.Home","nav_title":"{title}"}}}}"#)
    };
    assert!(reader.feed(&state(1, "Home")).unwrap().is_some());
    assert!(reader.feed(&state(2, "Home")).unwrap().is_none());
    assert!(reader.feed(&state(3, "Startseite")).unwrap().is_none());
    assert!(reader.feed("").unwrap().is_none());
}

#[test]
fn an_alert_over_a_sheet_is_the_screen_and_a_new_one() {
    let mut reader = Reader::new();
    let sheet = r#"{"kind":"state","seq":1,"t":1.0,"root":{"role":"root","class":"App.Home","presented":{"role":"presented","class":"App.Sheet","style":"page_sheet"}}}"#;
    let alert = r#"{"kind":"state","seq":2,"t":2.0,"root":{"role":"root","class":"App.Home","presented":{"role":"presented","class":"App.Sheet","style":"page_sheet","presented":{"role":"presented","class":"UIAlertController","style":"alert"}}}}"#;
    assert_eq!(reader.feed(sheet).unwrap().unwrap().screen.key, "App.Sheet");
    let r = reader.feed(alert).unwrap().expect("the alert is not the same screen as the sheet");
    assert_eq!(r.screen.key, "App.Sheet>alert");
    let p = r.presented.unwrap();
    assert_eq!((p.style.as_deref(), p.over.key.as_str()), (Some("alert"), "App.Sheet"));
}

#[test]
fn another_version_or_a_foreign_line_is_an_error() {
    let mut reader = Reader::new();
    let err = reader.feed(r#"{"kind":"hello","v":9,"modules":[]}"#).unwrap_err();
    assert!(err.contains("version 9") && err.contains("nav_reader"), "{err}");
    assert!(reader.feed("not json").unwrap_err().contains("not a navigation reader line"));
}

#[test]
fn kvo_subclasses_and_bare_uikit_classes() {
    let reader = Reader { modules: vec!["App".into()], ..Reader::default() };
    let node = |c: Controller| Node {
        role: "top".into(),
        index: Some(1),
        count: None,
        controller: c,
        style: None,
        stack: None,
        next: vec![],
        presented: None,
    };
    let kvo = Controller { class: "NSKVONotifying_PSGAboutController".into(), ..Controller::default() };
    assert_eq!(reader.identify(&kvo, &node(kvo.clone()), None).unwrap().key, "PSGAboutController");
    let nib = Controller { class: "UIViewController".into(), nib: Some("Welcome".into()), ..Controller::default() };
    assert_eq!(reader.identify(&nib, &node(nib.clone()), None).unwrap().key, "UIViewController@Welcome");
    let sb = Controller {
        class: "UITableViewController".into(),
        nib: Some("BYZ-38-t0r".into()),
        storyboard: Some("Main".into()),
        restoration_id: Some("list".into()),
        ..Controller::default()
    };
    assert_eq!(reader.identify(&sb, &node(sb.clone()), None).unwrap().key, "UITableViewController@Main#list");
    let private = Controller { class: "SettingsApp.(NavigationSplitViewProxyViewController in _D5FB2F10)".into(), ..Controller::default() };
    assert_eq!(reader.identify(&private, &node(private.clone()), None), None);
    let nav = Controller { class: "SwiftUI.UIKitNavigationController".into(), ..Controller::default() };
    assert_eq!(reader.identify(&nav, &node(nav.clone()), None), None, "containers aren't screens");
}

#[test]
fn app_types_prefer_the_reports_modules() {
    let reader = Reader { modules: vec!["App".into()], ..Reader::default() };
    let ty = "SwiftUI.ModifiedContent<Kit.Wrapper<App.Home>, SwiftUI.(Reader in $1ca5)<App.Theme>>";
    assert_eq!(reader.app_types(ty), ["App.Home", "App.Theme"]);
    // None of the app's modules: any module that isn't Apple's.
    assert_eq!(Reader::default().app_types(ty), ["Kit.Wrapper", "App.Home", "App.Theme"]);
    assert!(Reader::default().app_types("SwiftUI.ModifiedContent<Swift.Optional<SwiftUI.Text>, SwiftUI._Mod>").is_empty());
}

#[test]
fn tab_views_split_at_their_own_tuple() {
    let body = "SwiftUI.ModifiedContent<SwiftUI.TabView<App.Tab, SwiftUI.TupleView<(SwiftUI.ModifiedContent<App.A, SwiftUI.X<SwiftUI.TupleView<(App.Inner, App.Inner2)>>>, App.B)>>, App.M>";
    assert_eq!(
        tab_view_elements(body).unwrap(),
        ["SwiftUI.ModifiedContent<App.A, SwiftUI.X<SwiftUI.TupleView<(App.Inner, App.Inner2)>>>", "App.B"]
    );
    assert_eq!(tab_view_elements("SwiftUI.TabView<Swift.Int, App.Only>").unwrap(), ["App.Only"]);
    assert_eq!(tab_view_elements("SwiftUI.TabView<Swift.Int, SwiftUI.TupleContent<Pack{App.A, App.B}>>").unwrap(), ["App.A", "App.B"]);
    assert_eq!(tab_view_elements("App.NoTabs"), None);
    assert_eq!(tab_view_elements("SwiftUI.TabView<Swift.Int, App.Unclosed"), None);
}

#[test]
fn pushed_values_name_one_plain_type() {
    assert_eq!(pushed_value("X<SwiftUI.ParameterizedLazyView<App.Route, SwiftUI._ConditionalContent<App.A, App.B>>>"), Some("App.Route"));
    assert_eq!(pushed_value("X<SwiftUI.ParameterizedLazyView<Swift.Array<App.R>, App.A>>"), None);
    assert_eq!(pushed_value("App.Plain"), None);
}

fn report_line(seq: u64, class: &str) -> String {
    format!("{{\"kind\":\"state\",\"seq\":{seq},\"t\":1.0,\"root\":{{\"role\":\"root\",\"class\":\"{class}\"}}}}\n")
}

#[test]
fn a_second_hello_starts_a_fresh_history() {
    let hello = "{\"kind\":\"hello\",\"v\":1,\"modules\":[\"App\"]}\n";
    let body = "{\"kind\":\"body\",\"type\":\"App.Root\",\"body\":\"App.Body\"}\n";
    let text = format!("{hello}{body}{}{hello}{}", report_line(1, "App.Home"), report_line(1, "App.Home"));
    let mut reader = Reader::new();
    let got = reader.read_all(&text).unwrap();
    // The same screen in two processes is two readings: the second process's history starts empty.
    assert_eq!(got.len(), 2);
    assert!(reader.bodies.is_empty());
    assert_eq!(reader.modules(), ["App"]);
}

#[test]
fn a_final_line_without_a_newline_is_a_write_in_progress() {
    let text = format!("{}{}{{\"kind\":\"state\",\"seq\":3,\"t\":1.0,\"ro", report_line(1, "App.A"), report_line(2, "App.B"));
    let mut reader = Reader::new();
    assert_eq!(reader.read_all(&text).unwrap().len(), 2);
    assert_eq!(reader.skipped(), 0);
    // No newline at all: nothing is complete yet.
    assert!(Reader::new().read_all(report_line(1, "App.A").trim_end()).unwrap().is_empty());
}

#[test]
fn a_malformed_line_in_the_middle_is_skipped_and_counted() {
    let text = format!("{}garbage\n{{\"kind\":\"nope\"}}\n{}", report_line(1, "App.A"), report_line(2, "App.B"));
    let mut reader = Reader::new();
    let keys: Vec<String> = reader.read_all(&text).unwrap().into_iter().map(|r| r.screen.key).collect();
    assert_eq!(keys, ["App.A", "App.B"]);
    assert_eq!(reader.skipped(), 2);
    // A report of another version still fails.
    assert!(Reader::new().read_all("{\"kind\":\"hello\",\"v\":9}\n").is_err());
}

#[test]
fn the_size_cap_marker_is_reported() {
    let text = format!("{}{{\"kind\":\"full\",\"bytes\":8388608}}\n", report_line(1, "App.A"));
    let mut reader = Reader::new();
    assert_eq!(reader.read_all(&text).unwrap().len(), 1);
    assert!(reader.truncated());
    assert!(!Reader::new().truncated());
}
