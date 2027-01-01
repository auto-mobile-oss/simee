use serde_json::{Value, json};
use sim_a11y::wire::{Node, ObserveFrame};

use super::*;

const ANDROID: &str = include_str!("../../../sim-core/testdata/observe/android-settings-api36.json");
const IOS: &str = include_str!("../../../sim-core/testdata/observe/ios-settings-26.5.json");

pub(super) fn frame(json: &str) -> ObserveFrame {
    ObserveFrame::from_value(&serde_json::from_str(json).expect("json")).expect("frame")
}

/// A node as an observe frame carries it; `native` holds `class` and what else a case sets.
pub(super) fn node(class: &str, native: Value, bounds: [i32; 4], children: Vec<Value>) -> Value {
    let mut native = native.as_object().cloned().unwrap_or_default();
    native.insert("class".into(), json!(class));
    native.entry("flags").or_insert(json!(["enabled", "visible_to_user"]));
    json!({
        "key": "k", "id": "0", "role": "group", "order": 0, "native": native, "children": children,
        "bounds": {"x": bounds[0], "y": bounds[1], "width": bounds[2], "height": bounds[3]},
    })
}

pub(super) fn button(native: Value, y: i32) -> Value {
    node("android.widget.Button", native, [0, y, 100, 40], vec![])
}

pub(super) fn android(children: Vec<Value>) -> ObserveFrame {
    let root = node("android.widget.FrameLayout", json!({}), [0, 0, 1000, 1000], children);
    ObserveFrame::from_value(&json!({
        "wire": 1, "frame": "observe", "platform": "android", "epoch": "e", "seq": 1, "device_uptime_ms": 1,
        "source": "uiautomation", "read_ms": 1,
        "displays": [{"id": 0, "width": 1000, "height": 1000, "scale": 1.0, "rotation": 0}],
        "windows": [{"id": 1, "kind": "app", "bounds": {"x": 0, "y": 0, "width": 1000, "height": 1000}, "display": 0,
                     "layer": 0, "active": true, "focused": true, "pip": false, "hash": "h", "root": root}],
    }))
    .expect("frame")
}

pub(super) fn nodes(frame: &ObserveFrame) -> Vec<&Node> {
    frame.windows.iter().filter_map(|w| w.root.as_ref()).flat_map(Node::walk).collect()
}

pub(super) fn leaf(frame: &ObserveFrame, n: usize) -> &Node {
    nodes(frame)[n + 1]
}

#[test]
fn selector_prefers_the_resource_id() {
    let f =
        android(vec![button(json!({"resource-id": "app:id/ok", "text": "OK", "desc": "ok"}), 0), button(json!({"text": "Cancel"}), 50)]);
    let s = for_node(&f, leaf(&f, 0)).expect("selector");
    assert_eq!(s.to_json(), json!({"elementId": "app:id/ok"}));
}

#[test]
fn selector_uses_text_when_the_id_repeats() {
    let f = android(vec![
        button(json!({"resource-id": "app:id/row", "text": "Wi-Fi"}), 0),
        button(json!({"resource-id": "app:id/row", "text": "Bluetooth"}), 50),
    ]);
    assert_eq!(for_node(&f, leaf(&f, 1)).expect("selector").to_json(), json!({"text": "Bluetooth"}));
}

#[test]
fn selector_uses_the_description_when_the_text_repeats() {
    let f = android(vec![
        button(json!({"text": "More", "desc": "More: Wi-Fi"}), 0),
        button(json!({"text": "More", "desc": "More: Bluetooth"}), 50),
    ]);
    assert_eq!(for_node(&f, leaf(&f, 1)).expect("selector").to_json(), json!({"contentDescription": "More: Bluetooth"}));
}

#[test]
fn selector_text_also_matches_a_description_or_hint() {
    // `text: "Search"` finds the second button's description too, so the first can't use it.
    let f = android(vec![button(json!({"text": "Search"}), 0), button(json!({"desc": "Search"}), 50)]);
    let s = for_node(&f, leaf(&f, 0)).expect("selector");
    assert_ne!(s.to_json(), json!({"text": "Search"}));
    assert_eq!(for_node(&f, leaf(&f, 1)).expect("selector").to_json(), json!({"contentDescription": "Search"}));
}

#[test]
fn selector_goes_inside_the_nearest_uniquely_identified_container() {
    let card = |id: &str, y: i32| {
        node("android.widget.LinearLayout", json!({"resource-id": id}), [0, y, 1000, 100], vec![button(json!({"text": "Delete"}), y)])
    };
    let f = android(vec![card("app:id/card_a", 0), card("app:id/card_b", 200)]);
    let s = for_node(&f, leaf(&f, 3)).expect("selector");
    assert_eq!(s.to_json(), json!({"text": "Delete", "container": {"elementId": "app:id/card_b"}}));
    assert_eq!(s.matches(&f).len(), 1);
    assert!(std::ptr::eq(s.matches(&f)[0], leaf(&f, 3)));
}

#[test]
fn selector_skips_a_container_that_is_not_unique() {
    // The rows share an id, so neither is a container; the list is, but its two "A" buttons repeat.
    let row = |y: i32, text: &str| {
        node("android.widget.LinearLayout", json!({"resource-id": "app:id/row"}), [0, y, 1000, 100], vec![button(json!({"text": text}), y)])
    };
    let list = node("android.widget.ListView", json!({"resource-id": "app:id/list"}), [0, 0, 1000, 400], vec![row(0, "A"), row(100, "A")]);
    let other = button(json!({"text": "A"}), 500);
    let f = android(vec![list, other]);
    let inside = for_node(&f, leaf(&f, 4)).expect("selector");
    assert_eq!(inside.to_json(), json!({"className": "android.widget.Button", "index": 1}));
    // The button outside the list can't use the list, and its text is on all three.
    let outside = for_node(&f, leaf(&f, 5)).expect("selector");
    assert_eq!(outside.to_json(), json!({"className": "android.widget.Button", "index": 2}));
}

#[test]
fn selector_falls_back_to_class_and_index() {
    let f = android(vec![button(json!({}), 0), button(json!({}), 50), button(json!({}), 100)]);
    let s = for_node(&f, leaf(&f, 2)).expect("selector");
    assert_eq!(s.to_json(), json!({"className": "android.widget.Button", "index": 2}));
}

#[test]
fn selector_class_alone_when_it_is_the_only_one() {
    let f = android(vec![button(json!({}), 0), node("android.widget.Switch", json!({}), [0, 50, 100, 40], vec![])]);
    assert_eq!(for_node(&f, leaf(&f, 1)).expect("selector").to_json(), json!({"className": "android.widget.Switch"}));
}

#[test]
fn selector_ignores_an_off_screen_duplicate() {
    let below = json!({"flags": ["enabled"]});
    let f = android(vec![button(json!({"text": "Save"}), 0), button(json!({"text": "Save", "flags": below["flags"]}), 50)]);
    assert_eq!(for_node(&f, leaf(&f, 0)).expect("selector").to_json(), json!({"text": "Save"}));
    // Past the display's edge counts as off screen too, whatever the flags say.
    let f = android(vec![button(json!({"text": "Save"}), 0), button(json!({"text": "Save"}), 2000)]);
    assert_eq!(for_node(&f, leaf(&f, 0)).expect("selector").to_json(), json!({"text": "Save"}));
    // And the off-screen node itself gets no selector.
    assert_eq!(for_node(&f, leaf(&f, 1)), None);
}

#[test]
fn selector_none_for_a_node_nothing_tells_apart() {
    let mut f = android(vec![]);
    let root = f.windows[0].root.as_mut().expect("root");
    root.native.remove("class");
    root.children.clear();
    let root = f.windows[0].root.as_ref().expect("root");
    assert_eq!(for_node(&f, root), None);
}

#[test]
fn selector_never_uses_a_masked_password() {
    let f = android(vec![button(json!({"text": "••••", "flags": ["enabled", "visible_to_user", "password"]}), 0), button(json!({}), 50)]);
    let s = for_node(&f, leaf(&f, 0)).expect("selector");
    assert!(matches!(s.field, Field::ClassName(_)), "{s:?}");
}

#[test]
fn selector_on_ios_uses_identifier_then_label() {
    let mut f = android(vec![button(json!({}), 0), button(json!({}), 50)]);
    f.platform = "ios".into();
    let root = f.windows[0].root.as_mut().expect("root");
    root.children[0].identifier = Some("ok".into());
    root.children[0].label = Some("OK".into());
    root.children[1].label = Some("OK".into());
    root.children[0].native.clear();
    root.children[1].native.clear();
    let f = f;
    assert_eq!(for_node(&f, leaf(&f, 0)).expect("selector").to_json(), json!({"elementId": "ok"}));
    // Both labels are "OK", and the second has nothing else (and iOS nodes carry no class).
    assert_eq!(for_node(&f, leaf(&f, 1)), None);
}

/// Every selector `for_node` gives selects its node and no other.
fn assert_exact(frame: &ObserveFrame) -> usize {
    let mut made = 0;
    for n in nodes(frame) {
        let Some(s) = for_node(frame, n) else { continue };
        let m = s.matches(frame);
        assert_eq!(m.len(), 1, "{:?} selects {}", s.to_json(), m.len());
        assert!(std::ptr::eq(m[0], n), "{:?} selects another node", s.to_json());
        made += 1;
    }
    made
}

#[test]
fn selector_is_exact_over_the_recorded_android_frame() {
    let f = frame(ANDROID);
    assert!(assert_exact(&f) > 20);
    // `android:id/title` repeats per row: the text tells the rows apart.
    let title = nodes(&f).into_iter().find(|n| n.label.as_deref() == Some("Network & internet")).expect("row");
    assert_eq!(for_node(&f, title).expect("selector").to_json(), json!({"text": "Network & internet"}));
    // The search bar title's id is unique.
    let search =
        nodes(&f).into_iter().find(|n| n.identifier.as_deref() == Some("com.android.settings:id/search_bar_title")).expect("search");
    assert_eq!(for_node(&f, search).expect("selector").to_json(), json!({"elementId": "com.android.settings:id/search_bar_title"}));
}

#[test]
fn selector_is_exact_over_the_recorded_ios_frame() {
    let f = frame(IOS);
    assert!(assert_exact(&f) > 0);
}

#[test]
fn selector_path_finds_the_node() {
    let f = frame(ANDROID);
    let s = for_path(&f, 1, "0.0.0.0.0.0.0.0.1").expect("selector");
    assert_eq!(s.to_json(), json!({"elementId": "com.android.settings:id/search_bar_title"}));
    assert_eq!(for_path(&f, 9, "0"), None);
    assert_eq!(for_path(&f, 1, "9.9"), None);
}

/// `ElementSelectorTest.kt`'s cases: the copy form's precedence and shapes.
#[test]
fn selector_xpath_follows_the_desktop_cases() {
    let one = |native: Value| {
        let f = android(vec![node("android.widget.Button", native, [0, 0, 10, 10], vec![])]);
        xpath_for(leaf(&f, 0), false)
    };
    let all = json!({"resource-id": "com.app:id/submit", "text": "Submit", "desc": "Submit button"});
    assert_eq!(one(all), "//Button[@resource-id='com.app:id/submit']");
    assert_eq!(one(json!({"text": "Submit", "desc": "Submit button"})), "//Button[@text='Submit']");
    assert_eq!(one(json!({"desc": "Submit button"})), "//Button[@content-desc='Submit button']");
    let f = android(vec![node("android.view.View", json!({}), [0, 0, 10, 10], vec![])]);
    assert_eq!(xpath_for(leaf(&f, 0), false), "//View");
}

#[test]
fn selector_matches_lists_what_a_selector_selects() {
    let f = android(vec![button(json!({"text": "OK"}), 0), button(json!({"text": "OK"}), 50), button(json!({"text": "No"}), 100)]);
    let s = Selector::plain(Field::Text("OK".into()));
    assert_eq!(s.matches(&f).len(), 2);
    let second = Selector { index: Some(1), ..s };
    let m = second.matches(&f);
    assert_eq!(m.len(), 1);
    assert!(std::ptr::eq(m[0], leaf(&f, 1)));
    // AutoMobile's matching ignores case (#4459); `Matching::legacy()` is the way back.
    assert_eq!(Selector::plain(Field::Text("ok".into())).matches(&f).len(), 2);
}
