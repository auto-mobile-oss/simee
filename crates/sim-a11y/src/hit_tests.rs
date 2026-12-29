use super::super::act::hit_test;
use super::super::wire::ObserveFrame;

const SWIFTUI: &str = include_str!("../testdata/observe-ios27.2-swiftui-tabs.json");
const UIKIT: &str = include_str!("../testdata/observe-ios27.2-uikit-tabs.json");

fn frame(text: &str) -> ObserveFrame {
    ObserveFrame::from_value(&serde_json::from_str(text).expect("json")).expect("a frame")
}

/// What `hit_test` and `a11y_element` each answer at a point: the role and the label.
fn both(text: &str, x: i32, y: i32) -> [(crate::Role, Option<String>); 2] {
    let f = frame(text);
    let (w, n) = hit_test(&f, 0, x, y).expect("a node");
    let tree = w.root.as_ref().expect("a tree").to_a11y();
    let element = crate::hit(&tree, x, y).expect("an element").pop().expect("its last");
    [(n.role, n.label.clone()), (element.role, element.label.clone())]
}

/// #4852: a list under a floating toolbar, a tab bar with a glass layer over it and a title over a
/// section's background, read from the research samples on iOS 27.2.
#[test]
fn a_row_a_tab_and_a_heading_are_what_is_hit_not_the_views_laid_over_them() {
    use crate::Role::{Button, Heading};
    for (text, x, y, role, label) in [
        (SWIFTUI, 603, 582, Button, "One"),
        (SWIFTUI, 732, 2466, Button, "Other"),
        (SWIFTUI, 135, 420, Heading, "List"),
        (UIKIT, 732, 2466, Button, "Settings"),
    ] {
        let want = (role, Some(label.to_owned()));
        assert_eq!(both(text, x, y), [want.clone(), want], "({x}, {y})");
    }
}

/// Where no control is, the two still answer the same element: the topmost there.
#[test]
fn an_empty_part_of_the_screen_answers_the_same_element_in_both() {
    let [node, element] = both(SWIFTUI, 603, 1500);
    assert_eq!(node, element);
}

#[test]
fn a_view_of_no_size_does_not_hide_what_is_under_it() {
    // #5134: as the Home Screen's icons and Safari's toolbar buttons are on iOS.
    let mut v: serde_json::Value = serde_json::from_str(SWIFTUI).expect("json");
    let app = v["windows"].as_array_mut().expect("windows").iter_mut().find(|w| w["kind"] == "app").expect("app");
    let button = serde_json::json!({"key": "icon", "id": "9.0", "role": "button", "label": "Icon", "order": 900, "enabled": true,
        "bounds": {"x": 500, "y": 1400, "width": 200, "height": 200}, "actions": ["click"], "native": {}, "children": []});
    let wrapper = serde_json::json!({"key": "wrap", "id": "9", "role": "group", "label": "Wrapper", "order": 899, "enabled": true,
        "bounds": {"x": 0, "y": 0, "width": 0, "height": 0}, "actions": [], "native": {}, "children": [button]});
    app["root"]["children"].as_array_mut().expect("children").push(wrapper);
    let hit = |x, y| both(&v.to_string(), x, y).map(|n| n.1);
    assert_eq!(hit(603, 1500), [Some("Icon".to_owned()), Some("Icon".to_owned())]);
    // It has no pixel of its own.
    assert!(hit(0, 0).iter().all(|l| l.as_deref() != Some("Wrapper")));
}

/// An unfolded iPhone Duo's Settings (iOS 27.2, #3055): the page, as wide as the screen, is listed
/// after the sidebar drawn over its left part, so its empty list was what a sidebar row's pixel hit.
#[test]
fn a_split_views_sidebar_is_over_the_page_it_lies_on() {
    let node = |key: &str, role: &str, label: Option<&str>, class: &str, x: i32, width: i32, children: Vec<serde_json::Value>| {
        serde_json::json!({"key": key, "id": key, "role": role, "label": label, "order": 1, "enabled": true,
            "bounds": {"x": x, "y": 0, "width": width, "height": 2007}, "actions": [], "native": {"class": class}, "children": children})
    };
    let column = "_UISplitViewControllerAdaptiveColumnView";
    let split = |class: &str| {
        let row = node("row", "button", Some("Accessibility"), "Cell", 60, 840, vec![]);
        let about = node("about", "button", Some("About"), "Cell", 1020, 1581, vec![]);
        let sidebar = node("side", "group", None, class, 0, 960, vec![node("rows", "list", Some("Sidebar"), "List", 0, 960, vec![row])]);
        let page = node("page", "group", None, class, 0, 2853, vec![node("items", "list", None, "List", 0, 2853, vec![about])]);
        let mut v: serde_json::Value = serde_json::from_str(SWIFTUI).expect("json");
        v["displays"][0]["width"] = 2853.into();
        let app = v["windows"].as_array_mut().expect("windows").iter_mut().find(|w| w["kind"] == "app").expect("app");
        app["root"] = node("root", "group", None, "UIWindow", 0, 2853, vec![sidebar, page]);
        app["bounds"] = app["root"]["bounds"].clone();
        move |x| both(&v.to_string(), x, 800).map(|n| n.1)
    };
    let hit = split(column);
    assert_eq!(hit(480), [Some("Accessibility".to_owned()), Some("Accessibility".to_owned())]);
    assert_eq!(hit(1500), [Some("About".to_owned()), Some("About".to_owned())]);
    // Other views: the later is on top, as drawn.
    assert_eq!(split("UIView")(480), [None, None]);
}

/// A web page's dialog in Safari (iOS 27.2) is listed before the page it is drawn over, so the page
/// was what its OK button's pixel hit.
#[test]
fn a_web_pages_dialog_is_over_the_page() {
    let node = |key: &str, role: &str, label: Option<&str>, class: &str, y: i32, height: i32, children: Vec<serde_json::Value>| {
        serde_json::json!({"key": key, "id": key, "role": role, "label": label, "order": 1, "enabled": true,
            "bounds": {"x": 0, "y": y, "width": 1206, "height": height}, "actions": [], "native": {"class": class}, "children": children})
    };
    let hit = |class: &str| {
        let ok = node("ok", "button", Some("OK"), "UIButton", 1352, 99, vec![]);
        let dialog =
            node("dialog", "group", None, class, 0, 2622, vec![node("box", "group", None, "SFDialogContentView", 1034, 447, vec![ok])]);
        let page = node("page", "web", None, "WKScrollView", 0, 2622, vec![]);
        let mut v: serde_json::Value = serde_json::from_str(SWIFTUI).expect("json");
        let app = v["windows"].as_array_mut().expect("windows").iter_mut().find(|w| w["kind"] == "app").expect("app");
        app["root"] =
            node("root", "group", None, "UIWindow", 0, 2622, vec![node("view", "web", None, "_SFWebView", 0, 2622, vec![dialog, page])]);
        app["bounds"] = app["root"]["bounds"].clone();
        both(&v.to_string(), 600, 1400).map(|n| n.1)
    };
    assert_eq!(hit("SFDialogView"), [Some("OK".to_owned()), Some("OK".to_owned())]);
    // Any other view: the later is on top, as drawn.
    assert_eq!(hit("UIView"), [None, None]);
}
