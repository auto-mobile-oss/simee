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

fn nodes(n: &mut A11yNode, f: &mut dyn FnMut(&mut A11yNode)) {
    f(n);
    for c in &mut n.children {
        nodes(c, f);
    }
}

/// The same screen after the user scrolled and the data refreshed: everything moved, every text
/// that isn't a title is new, and a list shows fewer rows.
fn scrolled(tree: &A11yNode) -> A11yNode {
    let mut t = tree.clone();
    nodes(&mut t, &mut |n| {
        if let Some(b) = &mut n.bounds {
            b.y -= 300;
        }
        if !is_title(n) && !is_tab_like(n) {
            n.label = n.label.as_ref().map(|l| format!("{l} (new)"));
            n.value = n.value.as_ref().map(|v| format!("{v} (new)"));
        }
        if scrolls(n) {
            let keep = n.children.len().div_ceil(2);
            n.children.truncate(keep);
        }
    });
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
