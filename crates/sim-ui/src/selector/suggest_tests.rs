use super::*;
use crate::selector::covered_tests::{SETTINGS, typed, with_dialog};
use crate::selector::tests::{android, button, frame, node};

const IOS_SEARCH: &str = include_str!("../../../sim-core/testdata/observe/ios-settings-26.5-search.json");
/// Android 16 observe frames, one per line: line 1 is a location permission prompt, 2 a browser with
/// the keyboard up, 3 Settings' Location screen.
const RECORDED: &str = include_str!("../../../sim-a11y/testdata/a11y-observe-android-api36.jsonl");

fn recorded(line: usize) -> ObserveFrame {
    frame(RECORDED.lines().nth(line).expect("line"))
}

/// `[type, label, confidence, method, params]` of each suggestion.
fn rows(frame: &ObserveFrame, limit: usize) -> Vec<Value> {
    suggest(frame, limit).iter().map(|s| json!([s["type"], s["label"], s["confidence"], s["method"], s["params"]])).collect()
}

fn tap(selector: Value) -> Value {
    json!({"selector": selector})
}

#[test]
fn an_android_list_screen_gives_its_search_bar_its_rows_and_its_lists() {
    let f = frame(SETTINGS);
    let (outer, list) = ("com.android.settings:id/main_content_scrollable_container", "com.android.settings:id/recycler_view");
    let want = vec![
        json!(["navigation", "Search Settings", 0.95, "tap", tap(json!({"elementId": "com.android.settings:id/search_action_bar"}))]),
        // A row has no text of its own: the first text in it names it.
        json!(["action", "Network & internet", 0.75, "tap", tap(json!({"text": "Network & internet"}))]),
        json!(["action", "Connected devices", 0.75, "tap", tap(json!({"text": "Connected devices"}))]),
        // A list with no text is labeled by its id.
        json!(["scroll", outer, 0.7, "swipe", {"direction": "up", "container": {"elementId": outer}}]),
        // This one offers only the way back.
        json!(["scroll", list, 0.7, "swipe", {"direction": "down", "container": {"elementId": list}}]),
    ];
    assert_eq!(rows(&f, MAX), want);
    assert_eq!(rows(&f, 2), want[..2], "the limit keeps the best");
    let nodes = f.windows[0].root.as_ref().expect("root").walk();
    let bar = nodes.iter().find(|n| n.identifier.as_deref() == Some("com.android.settings:id/search_action_bar")).expect("bar");
    let first = &suggest(&f, 1)[0];
    assert_eq!((&first["window"], &first["key"]), (&json!(1), &json!(bar.key)));
}

#[test]
fn a_switch_is_suggested_in_place_of_its_row_with_the_state_it_goes_to() {
    let got = rows(&recorded(3), MAX);
    assert_eq!(
        got[0],
        json!(["toggle", "Use location", 0.85, "tap", {"selector": {"elementId": "android:id/switch_widget"}, "ensure_checked": false}])
    );
    assert_eq!(got[1], json!(["action", "Navigate up", 0.8, "tap", tap(json!({"contentDescription": "Navigate up"}))]));
    let labels: Vec<&Value> = got.iter().map(|r| &r[1]).collect();
    assert_eq!(
        labels,
        [
            "Use location",
            "Navigate up",
            "See all",
            "App location permissions",
            "Location services",
            "com.android.settings:id/content_parent",
            "com.android.settings:id/recycler_view"
        ]
    );
}

#[test]
fn a_permission_prompt_gives_its_answers_and_not_its_backdrop() {
    let got = rows(&recorded(1), MAX);
    let id = |s: &str| json!({"elementId": format!("com.android.permissioncontroller:id/{s}")});
    assert_eq!(
        got,
        [
            // The radio that is on stays on.
            json!(["toggle", "Precise", 0.85, "tap", tap(id("permission_location_accuracy_radio_fine"))]),
            json!(["toggle", "Approximate", 0.85, "tap",
                   {"selector": id("permission_location_accuracy_radio_coarse"), "ensure_checked": true}]),
            json!(["action", "While using the app", 0.85, "tap", tap(id("permission_allow_foreground_only_button"))]),
            json!(["action", "Only this time", 0.85, "tap", tap(id("permission_allow_one_time_button"))]),
            json!(["action", "Don’t allow", 0.85, "tap", tap(id("permission_deny_button"))]),
        ]
    );
}

#[test]
fn a_dialog_hides_the_screen_under_it() {
    let f = typed(&with_dialog());
    let dialog = f.windows[0].id;
    let got = suggest(&f, MAX);
    assert!(!got.is_empty() && got.iter().all(|s| s["window"] == dialog), "{got:?}");
}

#[test]
fn the_keyboards_keys_are_not_suggested() {
    let f = recorded(2);
    let keyboard: Vec<i64> = f.windows.iter().filter(|w| w.kind == "keyboard").map(|w| w.id).collect();
    assert!(!keyboard.is_empty());
    let got = suggest(&f, MAX);
    assert!(!got.is_empty() && got.iter().all(|s| !keyboard.contains(&s["window"].as_i64().expect("window"))), "{got:?}");
}

#[test]
fn an_ios_screen_gives_its_buttons_once_and_its_field() {
    assert_eq!(
        rows(&frame(IOS_SEARCH), MAX),
        [
            json!(["action", "General", 0.85, "tap", tap(json!({"elementId": "com.apple.settings.general"}))]),
            json!(["action", "Accessibility", 0.85, "tap", tap(json!({"elementId": "com.apple.settings.accessibility"}))]),
            json!(["input", "Search", 0.85, "tap", tap(json!({"text": "Search"}))]),
            // The read lists this button twice.
            json!(["action", "Dictate", 0.85, "tap", tap(json!({"text": "Dictate"}))]),
            json!(["action", "Apps", 0.75, "tap", tap(json!({"text": "Apps"}))]),
            // Two lists as large as the screen, one swipe.
            json!(["scroll", null, 0.7, "swipe", {"direction": "up"}]),
        ]
    );
}

fn control(native: Value, y: i32) -> Value {
    let mut native = native;
    native["flags"] = json!(["enabled", "visible_to_user", "clickable"]);
    button(native, y)
}

#[test]
fn a_word_makes_a_control_navigation_only_when_it_is_whole() {
    for (native, kind) in [
        (json!({"text": "Next"}), "navigation"),
        (json!({"text": "Sign in"}), "navigation"),
        (json!({"desc": "More options"}), "navigation"),
        (json!({"text": "Go", "resource-id": "app:id/profile_button"}), "navigation"),
        (json!({"text": "Design system"}), "action"),
        (json!({"text": "Backup"}), "action"),
        (json!({"text": "Go", "resource-id": "com.android.settings:id/go"}), "action"),
    ] {
        let f = android(vec![control(native.clone(), 0)]);
        let got = suggest(&f, MAX);
        assert_eq!(got.len(), 1, "{native}");
        assert_eq!(got[0]["type"], kind, "{native}");
    }
}

#[test]
fn what_cant_be_pressed_or_named_is_left_out() {
    let mut disabled = control(json!({"text": "Save"}), 0);
    disabled["enabled"] = json!(false);
    let nameless = control(json!({}), 50);
    let backdrop = node(
        "android.view.View",
        json!({"flags": ["visible_to_user", "clickable"], "resource-id": "app:id/scrim"}),
        [0, 0, 1000, 1000],
        vec![],
    );
    let plain = button(json!({"text": "Only a text"}), 100);
    assert_eq!(suggest(&android(vec![disabled, nameless, backdrop, plain]), MAX), Vec::<Value>::new());
}

#[test]
fn the_second_of_two_equal_texts_is_named_by_its_place() {
    let f = android(vec![control(json!({"text": "Learn"}), 0), control(json!({"text": "Learn"}), 50)]);
    let selectors: Vec<Value> = suggest(&f, MAX).iter().map(|s| s["params"]["selector"].clone()).collect();
    assert_eq!(selectors, [json!({"text": "Learn"}), json!({"className": "android.widget.Button", "index": 1})]);
}

#[test]
fn a_sideways_list_is_swiped_sideways() {
    let row = node(
        "android.widget.HorizontalScrollView",
        json!({"flags": ["visible_to_user", "scrollable"], "resource-id": "app:id/row"}),
        [0, 0, 1000, 200],
        vec![],
    );
    assert_eq!(suggest(&android(vec![row]), MAX)[0]["params"], json!({"direction": "left", "container": {"elementId": "app:id/row"}}));
}
