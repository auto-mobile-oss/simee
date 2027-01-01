//! The resolver's tests: AutoMobile's cases (`ElementResolver`, `TextMatcher`, `selectionRank`) over
//! built frames and the frames recorded from a device.

use serde_json::{Map, Value, json};
use sim_a11y::wire::ObserveFrame;

use super::tests::{android, button, frame, node, nodes};
use super::*;

const ANDROID: &str = include_str!("../../../sim-core/testdata/observe/android-settings-api36.json");
const IOS: &str = include_str!("../../../sim-core/testdata/observe/ios-settings-26.5.json");
const PERMISSION: &str = include_str!("../../../sim-a11y/testdata/a11y-observe-android-api36-permission.json");

const CLICKABLE: [&str; 3] = ["clickable", "enabled", "visible_to_user"];

fn query(v: Value) -> Query {
    Query::from_json(v.as_object().expect("object")).expect("query")
}

fn find<'a>(f: &'a ObserveFrame, v: Value, intent: Intent) -> Result<Resolved<'a>, Error> {
    resolve(f, &query(v), intent)
}

fn text_of<'a>(r: &Resolved<'a>) -> Option<&'a str> {
    r.node.native.get("text").and_then(Value::as_str).or(r.node.label.as_deref())
}

// ---- Text: exact first, then contains, case and punctuation ignored --------------------------

#[test]
fn text_matches_ignoring_case_where_the_old_lookup_needed_the_exact_string() {
    let f = android(vec![button(json!({"text": "Network & internet"}), 0)]);
    assert_eq!(text_of(&find(&f, json!({"text": "network & INTERNET"}), Intent::Inspect).expect("found")), Some("Network & internet"));
    // `Query::legacy` is the old lookup: the same string, the same case.
    let strict = query(json!({"text": "network & INTERNET"})).legacy().expect("legacy");
    assert_eq!(resolve(&f, &strict, Intent::Inspect).expect_err("an error"), Error::NotFound);
    let same = query(json!({"text": "Network & internet"})).legacy().expect("legacy");
    assert!(resolve(&f, &same, Intent::Inspect).is_ok());
}

#[test]
fn an_exact_text_wins_over_longer_texts_that_contain_it() {
    let f = android(vec![button(json!({"text": "Wi-Fi settings"}), 0), button(json!({"text": "Wi-Fi"}), 50)]);
    let r = find(&f, json!({"text": "wi-fi"}), Intent::Inspect).expect("found");
    assert_eq!((r.mode, text_of(&r)), (Mode::Exact, Some("Wi-Fi")));
    assert_eq!(resolve_all(&f, &query(json!({"text": "wi-fi"})), Intent::Inspect).expect("all").len(), 1, "the exact tier alone");
}

#[test]
fn contains_is_the_fallback_when_nothing_is_exact() {
    let f = android(vec![button(json!({"text": "Wi-Fi settings"}), 0), button(json!({"text": "Bluetooth"}), 50)]);
    let r = find(&f, json!({"text": "wi-fi"}), Intent::Inspect).expect("found");
    assert_eq!((r.mode, text_of(&r)), (Mode::Contains, Some("Wi-Fi settings")));
}

#[test]
fn exact_text_names_the_exact_tier_and_skips_the_fallback() {
    let f = android(vec![button(json!({"text": "Wi-Fi settings"}), 0)]);
    assert_eq!(find(&f, json!({"text": "wi-fi", "exactText": true}), Intent::Inspect).expect_err("an error"), Error::NotFound);
    assert!(find(&f, json!({"text": "WI-FI SETTINGS", "exactText": true}), Intent::Inspect).is_ok(), "still case-insensitive");
    assert!(find(&f, json!({"text": "WI-FI SETTINGS", "exactText": true, "caseSensitive": true}), Intent::Inspect).is_err());
}

#[test]
fn case_sensitive_applies_to_both_tiers() {
    let f = android(vec![button(json!({"text": "Settings"}), 0)]);
    assert!(find(&f, json!({"text": "sett", "caseSensitive": true}), Intent::Inspect).is_err());
    assert!(find(&f, json!({"text": "Sett", "caseSensitive": true}), Intent::Inspect).is_ok());
}

#[test]
fn quotes_dashes_and_whitespace_are_normalized() {
    let f = frame(PERMISSION);
    // The dialog's button is `Don’t allow` with a typographic apostrophe.
    assert!(find(&f, json!({"text": "Don't allow"}), Intent::Inspect).is_ok());
    assert!(find(&f, json!({"text": "  don't   ALLOW "}), Intent::Inspect).is_ok());
    // The Settings row reads `Mobile, Wi‑Fi, hotspot` with a non-breaking hyphen.
    let f = frame(ANDROID);
    let r = find(&f, json!({"text": "wi-fi"}), Intent::Inspect).expect("found");
    assert_eq!(text_of(&r), Some("Mobile, Wi‑Fi, hotspot"));
    // The old lookup compares the strings as written.
    let strict = query(json!({"text": "Mobile, Wi-Fi, hotspot"})).legacy().expect("legacy");
    assert!(resolve(&f, &strict, Intent::Inspect).is_err());
}

#[test]
fn text_reads_the_content_description_and_the_value_too() {
    let f = android(vec![button(json!({"desc": "Navigate up"}), 0)]);
    assert!(find(&f, json!({"text": "navigate"}), Intent::Inspect).is_ok());
    let mut f = android(vec![button(json!({}), 0)]);
    f.windows[0].root.as_mut().expect("root").children[0].value = Some("hello@example.com".into());
    assert!(find(&f, json!({"text": "HELLO@example.com"}), Intent::Inspect).is_ok());
}

#[test]
fn content_description_reads_only_the_description() {
    let f = android(vec![button(json!({"text": "Search"}), 0), button(json!({"desc": "Search"}), 50)]);
    let r = find(&f, json!({"contentDescription": "search"}), Intent::Inspect).expect("found");
    assert_eq!(r.node.native["desc"], "Search");
    assert!(find(&f, json!({"contentDescription": "Searc"}), Intent::Inspect).is_ok(), "contains, as text does");
}

#[test]
fn text_any_matches_any_of_its_texts() {
    let f = android(vec![button(json!({"text": "Cancel"}), 0), button(json!({"text": "Allow"}), 50)]);
    let r = find(&f, json!({"textAny": ["Deny", "allow"]}), Intent::Inspect).expect("found");
    assert_eq!(text_of(&r), Some("Allow"));
}

#[test]
fn an_android_input_named_only_by_its_hint_is_found_when_no_text_matches() {
    let mut f =
        android(vec![button(json!({"flags": ["editable", "enabled", "visible_to_user"]}), 0), button(json!({"text": "Email me"}), 50)]);
    f.windows[0].root.as_mut().expect("root").children[0].hint = Some("Email address".into());
    // The text tier has a match: the hint stays out of it.
    let r = find(&f, json!({"text": "email"}), Intent::Inspect).expect("found");
    assert_eq!(text_of(&r), Some("Email me"));
    // With nothing else, the hint names the field.
    let r = find(&f, json!({"text": "email address"}), Intent::Inspect).expect("found");
    assert_eq!(r.node.hint.as_deref(), Some("Email address"));
}

#[test]
fn a_hint_names_only_an_input_field() {
    // A button's hint is not a placeholder.
    let mut f = android(vec![button(json!({}), 0), button(json!({"flags": ["editable", "enabled", "visible_to_user"]}), 50)]);
    let root = f.windows[0].root.as_mut().expect("root");
    root.children[0].hint = Some("Double tap to open".into());
    root.children[1].hint = Some("Double tap to edit".into());
    assert_eq!(find(&f, json!({"text": "double tap to open"}), Intent::Inspect).expect_err("a button"), Error::NotFound);
    assert!(find(&f, json!({"text": "double tap to edit"}), Intent::Inspect).is_ok());
    // A text-field role counts as an input.
    f.windows[0].root.as_mut().expect("root").children[0].role = sim_a11y::Role::TextField;
    assert!(find(&f, json!({"text": "double tap to open"}), Intent::Inspect).is_ok());
}

#[test]
fn an_ios_text_field_is_found_by_its_placeholder_and_a_button_by_nothing_but_its_label() {
    // #4494: iOS sends a text field's placeholder as its hint, and `""` for an empty label or value.
    let mut f = android(vec![button(json!({}), 0), button(json!({}), 50)]);
    f.platform = "ios".into();
    let root = f.windows[0].root.as_mut().expect("root");
    for n in &mut root.children {
        n.native.clear();
        n.value = Some(String::new());
        n.label = Some(String::new());
    }
    root.children[0].role = sim_a11y::Role::TextField;
    root.children[0].hint = Some("Search".into());
    root.children[1].role = sim_a11y::Role::Button;
    root.children[1].hint = Some("Double tap to open".into());
    let r = find(&f, json!({"text": "search"}), Intent::Inspect).expect("the placeholder");
    assert_eq!(r.node.role, sim_a11y::Role::TextField);
    assert_eq!(find(&f, json!({"text": "double tap to open"}), Intent::Inspect).expect_err("not an input"), Error::NotFound);
    // An empty string is no name, to the default lookup and to `exact`'s.
    assert!(matches!(find(&f, json!({"text": " "}), Intent::Inspect), Err(Error::Invalid(_))));
    let legacy = query(json!({"text": ""})).legacy().expect("legacy");
    assert_eq!(resolve(&f, &legacy, Intent::Inspect).expect_err("empty"), Error::NotFound);
}

#[test]
fn a_secure_field_is_named_by_its_label_and_never_by_its_bullets() {
    // #4494: an iOS secure field's value is bullets and it carries the `password` flag; its label is
    // its name. Android's reader masks a password's text the same way.
    let mut f = android(vec![button(json!({"flags": ["password", "enabled", "visible_to_user"], "text": "••••"}), 0)]);
    f.platform = "ios".into();
    let n = &mut f.windows[0].root.as_mut().expect("root").children[0];
    n.role = sim_a11y::Role::TextField;
    n.label = Some("Password".into());
    n.value = Some("••••".into());
    assert!(find(&f, json!({"text": "password"}), Intent::Inspect).is_ok());
    assert!(find(&f, json!({"text": "••••"}), Intent::Inspect).is_err());
    let legacy = query(json!({"text": "Password"})).legacy().expect("legacy");
    assert!(resolve(&f, &legacy, Intent::Inspect).is_ok());
}

#[test]
fn the_legacy_lookup_never_matches_a_secure_fields_bullets() {
    // The same field as above, through the old lookup: its value and text are masked bullets.
    let mut f = android(vec![button(json!({"flags": ["password", "enabled", "visible_to_user"], "text": "••••"}), 0)]);
    f.platform = "ios".into();
    let n = &mut f.windows[0].root.as_mut().expect("root").children[0];
    n.role = sim_a11y::Role::TextField;
    n.label = Some("Password".into());
    n.value = Some("••••".into());
    let legacy = |t: &str| query(json!({"text": t})).legacy().expect("legacy");
    assert!(resolve(&f, &legacy("••••"), Intent::Inspect).is_err(), "bullets don't name it");
    assert!(resolve(&f, &legacy("Password"), Intent::Inspect).is_ok(), "its label still does");
    // Neighboring behavior: a field that isn't a password is still named by its value.
    let n = &mut f.windows[0].root.as_mut().expect("root").children[0];
    n.native.remove("flags");
    assert!(resolve(&f, &legacy("••••"), Intent::Inspect).is_ok());
}

#[test]
fn a_blank_text_is_refused() {
    let f = android(vec![button(json!({"text": "x"}), 0)]);
    assert!(matches!(find(&f, json!({"text": "   "}), Intent::Inspect), Err(Error::Invalid(_))));
}

#[test]
fn a_password_field_is_never_read() {
    let flags = json!(["enabled", "visible_to_user", "password"]);
    let f = android(vec![button(json!({"text": "••••", "flags": flags}), 0)]);
    assert!(find(&f, json!({"text": "••••"}), Intent::Inspect).is_err());
}

#[test]
fn the_status_bar_is_skipped_by_the_fallback_but_not_by_an_exact_text() {
    let chrome = |id: &str, desc: &str| node("android.view.View", json!({"resource-id": id, "desc": desc}), [0, 0, 100, 40], vec![]);
    let f = android(vec![
        chrome("com.android.systemui:id/battery", "Battery charging, 77 percent."),
        button(json!({"text": "Battery saver"}), 50),
    ]);
    let r = find(&f, json!({"text": "battery"}), Intent::Inspect).expect("found");
    assert_eq!(text_of(&r), Some("Battery saver"));
    // An explicit `contains` still reaches the chrome, and so does an exact label.
    assert_eq!(resolve_all(&f, &query(json!({"text": "battery", "match": "contains"})), Intent::Inspect).expect("all").len(), 2);
    assert!(find(&f, json!({"text": "Battery charging, 77 percent."}), Intent::Inspect).is_ok());
}

// ---- Regular expressions ---------------------------------------------------------------------

#[test]
fn regex_matches_ignoring_case_unless_asked() {
    let f = android(vec![button(json!({"text": "Item 12"}), 0), button(json!({"text": "Item 3"}), 50)]);
    let r = find(&f, json!({"text": r"^item \d{2}$", "match": "regex"}), Intent::Inspect).expect("found");
    assert_eq!(text_of(&r), Some("Item 12"));
    assert!(find(&f, json!({"text": r"^item \d{2}$", "match": "regex", "caseSensitive": true}), Intent::Inspect).is_err());
    assert_eq!(resolve_all(&f, &query(json!({"text": r"Item \d", "match": "regex"})), Intent::Inspect).expect("all").len(), 2);
}

#[test]
fn a_bad_regular_expression_names_itself() {
    let f = android(vec![button(json!({"text": "x"}), 0)]);
    let Err(Error::Invalid(m)) = find(&f, json!({"text": "(", "match": "regex"}), Intent::Inspect) else { panic!("expected Invalid") };
    assert!(m.contains('('), "{m}");
    assert!(matches!(find(&f, json!({"elementId": "a", "match": "regex"}), Intent::Inspect), Err(Error::Invalid(_))));
}

// ---- Ids -------------------------------------------------------------------------------------

#[test]
fn an_id_is_the_full_id_or_else_its_short_name() {
    let f = android(vec![
        button(json!({"resource-id": "app:id/save", "text": "A"}), 0),
        button(json!({"resource-id": "other:id/save", "text": "B"}), 50),
        button(json!({"resource-id": "app:id/cancel", "text": "C"}), 100),
    ]);
    assert_eq!(text_of(&find(&f, json!({"elementId": "other:id/save"}), Intent::Inspect).expect("full")), Some("B"));
    assert_eq!(resolve_all(&f, &query(json!({"id": "save"})), Intent::Inspect).expect("short").len(), 2);
    assert_eq!(text_of(&find(&f, json!({"resourceId": "cancel"}), Intent::Inspect).expect("short")), Some("C"));
    assert!(find(&f, json!({"elementId": "SAVE"}), Intent::Inspect).is_err(), "ids are case-sensitive");
    assert_eq!(resolve_all(&f, &query(json!({"elementId": "/SAVE", "match": "contains"})), Intent::Inspect).expect("contains").len(), 2);
}

#[test]
fn an_id_and_a_text_both_have_to_hold() {
    let f = android(vec![
        button(json!({"resource-id": "app:id/row", "text": "Wi-Fi"}), 0),
        button(json!({"resource-id": "app:id/row", "text": "Bluetooth"}), 50),
    ]);
    let r = find(&f, json!({"id": "row", "text": "blue"}), Intent::Inspect).expect("found");
    assert_eq!(text_of(&r), Some("Bluetooth"));
}

/// A button as the Android reader sends it: its identifier is its resource id.
fn android_button(native: Value, y: i32) -> Value {
    let mut b = button(native.clone(), y);
    if let Some(id) = native.get("resource-id") {
        b["identifier"] = id.clone();
    }
    b
}

fn y_of(f: &ObserveFrame, v: Value, exact: bool) -> Result<i32, Error> {
    let q = if exact { exact_query(v) } else { query(v) };
    resolve(f, &q, Intent::Inspect).map(|r| r.bounds.y)
}

#[test]
fn a_test_tag_wins_over_a_resource_id_on_another_node() {
    // AutoMobile's `matchTestTag`: the nodes that carry the tag first; the resource id only when none does.
    let f = android(vec![
        android_button(json!({"resource-id": "submit"}), 0),
        android_button(json!({"resource-id": "app:id/other", "test-tag": "submit"}), 50),
    ]);
    for exact in [false, true] {
        assert_eq!(y_of(&f, json!({"testTag": "submit"}), exact), Ok(50), "exact: {exact}");
    }
    assert_eq!(resolve_all(&f, &query(json!({"testTag": "submit"})), Intent::Inspect).expect("all").len(), 1, "the tag tier alone");
}

#[test]
fn a_resource_id_is_the_fallback_when_no_node_has_the_tag() {
    // Compose with `testTagsAsResourceId` reports the tag as the resource id alone.
    let f = android(vec![
        android_button(json!({"resource-id": "app:id/submit"}), 0),
        android_button(json!({"resource-id": "submit", "test-tag": "other"}), 50),
        android_button(json!({"resource-id": "submit"}), 100),
    ]);
    for exact in [false, true] {
        // Exactly: not the `:id/` short name, and not a node whose own tag says otherwise.
        assert_eq!(y_of(&f, json!({"testTag": "submit"}), exact), Ok(100), "exact: {exact}");
        assert_eq!(y_of(&f, json!({"testTag": "nothing"}), exact), Err(Error::NotFound), "exact: {exact}");
    }
}

#[test]
fn a_test_tag_ignores_match_and_case_and_is_never_skipped() {
    let f = android(vec![android_button(json!({"resource-id": "app:id/a", "test-tag": "Submit"}), 0)]);
    for exact in [false, true] {
        assert_eq!(y_of(&f, json!({"testTag": "Submit"}), exact), Ok(0));
        assert_eq!(y_of(&f, json!({"testTag": "submit"}), exact), Err(Error::NotFound), "case matters");
    }
    for mode in ["exact", "contains", "regex"] {
        assert_eq!(y_of(&f, json!({"testTag": "Submit", "match": mode}), false), Ok(0), "match {mode}");
        assert_eq!(y_of(&f, json!({"testTag": "Sub", "match": mode}), false), Err(Error::NotFound), "match {mode}");
    }
    assert_eq!(y_of(&f, json!({"testTag": "Submit", "caseSensitive": false}), false), Ok(0));
}

#[test]
fn an_ios_identifier_is_a_test_tag() {
    let mut f = android(vec![button(json!({}), 0), button(json!({}), 50)]);
    f.platform = "ios".into();
    f.windows[0].root.as_mut().expect("root").children[1].identifier = Some("tag_b".into());
    for exact in [false, true] {
        assert_eq!(y_of(&f, json!({"testTag": "tag_b"}), exact), Ok(50), "exact: {exact}");
    }
}

// ---- What counts ----------------------------------------------------------------------------

#[test]
fn off_screen_nodes_do_not_match() {
    let f = android(vec![button(json!({"text": "Save"}), 2000), button(json!({"text": "Save"}), 50)]);
    let r = find(&f, json!({"text": "Save"}), Intent::Inspect).expect("found");
    assert_eq!(r.bounds.y, 50, "the visible Save, not the first one in the tree");
    let only_below = android(vec![button(json!({"text": "Save"}), 2000)]);
    assert_eq!(find(&only_below, json!({"text": "Save"}), Intent::Inspect).expect_err("an error"), Error::NotFound);
    // A node whose reader says it isn't visible doesn't count either.
    let hidden = android(vec![button(json!({"text": "Save", "flags": ["enabled"]}), 0)]);
    assert!(find(&hidden, json!({"text": "Save"}), Intent::Inspect).is_err());
}

// ---- Ranking and choosing --------------------------------------------------------------------

#[test]
fn a_tap_prefers_the_clickable_match_over_an_earlier_label() {
    let f = android(vec![button(json!({"text": "Save"}), 0), button(json!({"text": "Save", "flags": CLICKABLE}), 50)]);
    let tap = find(&f, json!({"text": "Save"}), Intent::Tap).expect("found");
    assert_eq!(tap.bounds.y, 50);
    // Looking is not tapping: the first in reading order.
    let look = find(&f, json!({"text": "Save"}), Intent::Inspect).expect("found");
    assert_eq!(look.bounds.y, 0);
}

#[test]
fn the_smaller_match_ranks_first_then_reading_order() {
    let big = node("android.widget.Button", json!({"text": "Go", "flags": CLICKABLE}), [0, 0, 400, 100], vec![]);
    let small = node("android.widget.Button", json!({"text": "Go", "flags": CLICKABLE}), [0, 200, 100, 40], vec![]);
    let same = node("android.widget.Button", json!({"text": "Go", "flags": CLICKABLE}), [0, 300, 100, 40], vec![]);
    let f = android(vec![big, small, same]);
    let all = resolve_all(&f, &query(json!({"text": "Go"})), Intent::Tap).expect("all");
    assert_eq!(all.iter().map(|r| r.bounds.y).collect::<Vec<_>>(), [200, 300, 0]);
    assert_eq!(find(&f, json!({"text": "Go", "index": 2}), Intent::Tap).expect("third").bounds.y, 0);
    assert_eq!(find(&f, json!({"text": "Go", "index": 3}), Intent::Tap).expect_err("an error"), Error::NotFound);
}

#[test]
fn the_topmost_window_ranks_first() {
    let mut f = android(vec![button(json!({"text": "OK", "flags": CLICKABLE}), 0)]);
    // A dialog window above the app's: windows are listed topmost first.
    let mut dialog = f.windows[0].clone();
    dialog.id = 2;
    dialog.root.as_mut().expect("root").children[0].bounds = Some(sim_a11y::Bounds { x: 0, y: 500, width: 300, height: 300 });
    f.windows.insert(0, dialog);
    let r = find(&f, json!({"text": "OK"}), Intent::Tap).expect("found");
    assert_eq!((r.window, r.bounds.y), (2, 500));
}

#[test]
fn unique_demands_exactly_one() {
    let f = android(vec![button(json!({"text": "Row"}), 0), button(json!({"text": "Row"}), 50)]);
    let Err(Error::Ambiguous { count, candidates }) = find(&f, json!({"text": "Row", "selectionStrategy": "unique"}), Intent::Inspect)
    else {
        panic!("expected Ambiguous")
    };
    assert_eq!((count, candidates.len()), (2, 2));
    assert!(find(&f, json!({"text": "Row", "selectionStrategy": "unique", "index": 1}), Intent::Inspect).is_ok(), "an index picks");
    let one = android(vec![button(json!({"text": "Row"}), 0)]);
    assert!(find(&one, json!({"text": "Row", "selectionStrategy": "unique"}), Intent::Inspect).is_ok());
}

// ---- Clickable ancestors ---------------------------------------------------------------------

#[test]
fn a_tap_on_a_label_goes_to_the_clickable_row_that_holds_it() {
    let f = frame(ANDROID);
    let look = find(&f, json!({"text": "Network & internet"}), Intent::Inspect).expect("found");
    assert_eq!((look.bounds.y, look.bounds.height), (605, 71), "the title");
    let tap = find(&f, json!({"text": "Network & internet"}), Intent::Tap).expect("found");
    assert!(tap.node.native["flags"].as_array().expect("flags").contains(&json!("clickable")), "the row");
    assert_eq!((tap.bounds.y, tap.bounds.height), (563, 206));
    assert_eq!(text_of(&Resolved { node: tap.matched, ..tap.clone() }), Some("Network & internet"), "the title is what matched");
    assert_eq!(tap.tap_point(&f), Ok((540, 666)));
}

#[test]
fn a_label_with_no_clickable_owner_is_tapped_where_it_is() {
    let f = android(vec![button(json!({"text": "Heading"}), 0)]);
    let r = find(&f, json!({"text": "Heading"}), Intent::Tap).expect("found");
    assert!(std::ptr::eq(r.node, r.matched));
}

#[test]
fn matches_that_share_a_clickable_owner_are_one_candidate() {
    let f = frame(ANDROID);
    // A row's title and its summary both match; a tap reaches the row once, a look finds both.
    let q = query(json!({"text": "^(Network & internet|Mobile, Wi-Fi, hotspot)$", "match": "regex"}));
    assert_eq!(resolve_all(&f, &q, Intent::Inspect).expect("all").len(), 2);
    let taps = resolve_all(&f, &q, Intent::Tap).expect("all");
    assert_eq!(taps.len(), 1);
    assert_eq!((taps[0].bounds.y, taps[0].bounds.height), (563, 206));
    let unique = Query { strategy: Strategy::Unique, ..q };
    assert!(resolve(&f, &unique, Intent::Tap).is_ok(), "two labels of one row are not ambiguous");
}

#[test]
fn ios_promotes_a_label_to_its_button() {
    let f = frame(IOS);
    let tap = find(&f, json!({"text": "general"}), Intent::Tap).expect("found");
    assert_eq!(tap.node.role, sim_a11y::Role::Button);
    assert_eq!((tap.bounds.y, tap.bounds.height), (1141, 156));
    let look = find(&f, json!({"text": "general"}), Intent::Inspect).expect("found");
    assert_eq!(look.node.role, sim_a11y::Role::Text, "the smaller of the two matches");
    // `Search` is a text field and an image: the field is what a tap does something to.
    let tap = find(&f, json!({"text": "Search"}), Intent::Tap).expect("found");
    assert_eq!(tap.node.role, sim_a11y::Role::TextField);
}

#[test]
fn a_permission_dialog_taps_the_button_not_the_message() {
    let f = frame(PERMISSION);
    // "allow" is in the message and in the buttons; only a button does something when tapped.
    let r = find(&f, json!({"text": "allow"}), Intent::Tap).expect("found");
    assert_eq!(r.node.native["resource-id"], "com.android.permissioncontroller:id/permission_deny_button");
    let r = find(&f, json!({"text": "While using the app"}), Intent::Tap).expect("found");
    assert_eq!(r.mode, Mode::Exact);
    assert_eq!(r.tap_point(&f), Ok((360, 797)));
}

// ---- Containers ------------------------------------------------------------------------------

#[test]
fn a_container_confines_the_search() {
    let card = |id: &str, y: i32| {
        node("android.widget.LinearLayout", json!({"resource-id": id}), [0, y, 1000, 100], vec![button(json!({"text": "Delete"}), y)])
    };
    let f = android(vec![card("app:id/card_a", 0), card("app:id/card_b", 200)]);
    let r = find(&f, json!({"text": "Delete", "container": {"elementId": "card_b"}}), Intent::Inspect).expect("found");
    assert_eq!(r.bounds.y, 200);
    assert_eq!(
        find(&f, json!({"text": "Delete", "container": {"elementId": "card_c"}}), Intent::Inspect).expect_err("an error"),
        Error::NotFound
    );
    // The container is the first of its matches unless the query says unique.
    let r = find(&f, json!({"text": "Delete", "container": {"elementId": "card"}}), Intent::Inspect);
    assert!(r.is_err(), "the short name `card` is neither `card_a` nor `card_b`");
    let r = find(&f, json!({"text": "Delete", "container": {"elementId": "card_", "match": "contains"}}), Intent::Inspect).expect("found");
    assert_eq!(r.bounds.y, 0);
    let strict = find(
        &f,
        json!({"text": "Delete", "selectionStrategy": "unique", "container": {"elementId": "card_", "match": "contains"}}),
        Intent::Inspect,
    );
    assert!(matches!(strict, Err(Error::Ambiguous { count: 2, .. })), "{strict:?}");
}

// ---- Reading a query -------------------------------------------------------------------------

#[test]
fn a_query_reads_the_keys_a_plan_writes() {
    let q = query(json!({"textAny": ["a", "b"], "caseSensitive": true, "match": "contains", "index": 2, "selectionStrategy": "unique"}));
    assert_eq!(q.text_any, ["a", "b"]);
    assert_eq!(q.matching, Matching { mode: Some(Mode::Contains), case_sensitive: true, verbatim: false, legacy: false });
    assert_eq!((q.index, q.strategy), (Some(2), Strategy::Unique));
    assert_eq!(query(json!({"text": "x", "exactText": true})).matching.mode, Some(Mode::Exact));
    assert_eq!(query(json!({"text": "x", "exactText": false})).matching.mode, None);
    assert_eq!(query(json!({"text": 5})).text.as_deref(), Some("5"), "a number is its text");
    assert_eq!(query(json!({"text": "x"})).legacy().expect("legacy").matching, Matching::legacy());
}

fn query_ok(v: Value) -> bool {
    Query::from_json(v.as_object().expect("object")).is_ok()
}

#[test]
fn a_query_refuses_what_it_does_not_know() {
    let err = |v: Value| Query::from_json(v.as_object().expect("object")).expect_err("an error");
    assert!(err(json!({"text": "x", "shade": "red"})).contains("shade"));
    assert!(err(json!({"exactText": true})).contains("names an element"));
    assert!(err(json!({"text": "x", "contentDescription": "y"})).contains("not several"));
    // `exactText` goes with `text` (#4554): alone with a description or an id it would compare nothing.
    for sel in [json!({"contentDescription": "wi-fi", "exactText": true}), json!({"elementId": "a", "exactText": true})] {
        assert!(err(sel.clone()).contains("`exactText` goes with `text`"), "{sel}");
    }
    assert!(query_ok(json!({"contentDescription": "wi-fi", "exactText": false})));
    assert!(query_ok(json!({"textAny": ["a"], "exactText": true})), "textAny keeps its fallback and takes the flag");
    assert!(err(json!({"text": "x", "textAny": ["y"]})).contains("not several"), "text and textAny are not combined either");
    assert!(err(json!({"text": "x", "sibling": "y"})).contains("sibling"));
    assert!(err(json!({"text": "x", "selectionStrategy": "random"})).contains("random"));
    assert!(err(json!({"text": "x", "match": "fuzzy"})).contains("match"));
    assert!(err(json!({"text": "x", "index": -1})).contains("index"));
    assert!(err(json!({"textAny": "x"})).contains("textAny"));
    assert!(Query::from_json(&Map::new()).is_err());
}

#[test]
fn every_selector_for_node_gives_resolves_to_its_node_for_a_look_and_a_tap() {
    // `for_node`'s selectors are in the plan's own vocabulary: a look finds the node, and a tap
    // lands in the node (itself or the clickable owner that holds it).
    for json in [ANDROID, IOS, PERMISSION] {
        let f = frame(json);
        let mut checked = 0;
        for n in nodes(&f) {
            let Some(s) = for_node(&f, n) else { continue };
            let q = Query::from_json(s.to_json().as_object().expect("object")).expect("a query");
            let look = resolve(&f, &q, Intent::Inspect).unwrap_or_else(|e| panic!("{} didn't look up: {e}", s.to_json()));
            assert!(std::ptr::eq(look.node, n), "{} found another node", s.to_json());
            let tap = resolve(&f, &q, Intent::Tap).unwrap_or_else(|e| panic!("{} didn't tap: {e}", s.to_json()));
            assert!(tap.node.walk().into_iter().any(|x| std::ptr::eq(x, n)), "a tap on {} lands outside the node", s.to_json());
            checked += 1;
        }
        assert!(checked > 0);
    }
}

#[test]
fn a_class_and_index_selector_counts_the_same_for_a_look_and_a_tap() {
    // A label inside a clickable row, and a smaller label nothing clickable holds: a look ranks the
    // labels by area (the small one first), a tap ranks their owners (the row first).
    let text = |y: i32, w: i32| node("android.widget.TextView", json!({"text": "t"}), [0, y, w, 20], vec![]);
    let row = node("android.widget.FrameLayout", json!({"flags": CLICKABLE}), [0, 0, 400, 100], vec![text(0, 200)]);
    let f = android(vec![row, text(200, 100)]);
    for n in nodes(&f) {
        let Some(s) = for_node(&f, n) else { continue };
        let q = Query::from_json(s.to_json().as_object().expect("object")).expect("a query");
        assert!(std::ptr::eq(resolve(&f, &q, Intent::Inspect).expect("look").node, n), "{} looks elsewhere", s.to_json());
        let tap = resolve(&f, &q, Intent::Tap).expect("tap");
        assert!(tap.node.walk().into_iter().any(|x| std::ptr::eq(x, n)), "{} taps elsewhere", s.to_json());
    }
    // The first label gets none rather than an index that counts differently for a tap.
    let first = nodes(&f)[2];
    assert_eq!(first.native["text"], "t");
    assert!(for_node(&f, first).is_none_or(|s| s.index.is_none()), "{:?}", for_node(&f, first));
}

// ---- textAny: the first text that finds anything decides --------------------------------------

#[test]
fn text_any_tries_its_texts_in_order() {
    // `Next` is the smaller, earlier box. Pooled, it would win; AutoMobile resolves `Continue` first.
    let go = |t: &str, y: i32, w: i32, h: i32| node("android.widget.Button", json!({"text": t, "flags": CLICKABLE}), [0, y, w, h], vec![]);
    let f = android(vec![go("Next", 0, 50, 20), go("Continue", 100, 200, 80)]);
    let r = find(&f, json!({"textAny": ["Continue", "Next"]}), Intent::Tap).expect("found");
    assert_eq!(text_of(&r), Some("Continue"));
    let r = find(&f, json!({"textAny": ["Next", "Continue"]}), Intent::Tap).expect("found");
    assert_eq!(text_of(&r), Some("Next"));
    // A text nothing shows is skipped; and each text has its own exact-then-contains tiers.
    let r = find(&f, json!({"textAny": ["Missing", "next"]}), Intent::Tap).expect("found");
    assert_eq!(text_of(&r), Some("Next"));
    let f = android(vec![go("Continue now", 0, 50, 20), go("Next", 100, 200, 80)]);
    let r = find(&f, json!({"textAny": ["Continue", "Next"]}), Intent::Tap).expect("found");
    assert_eq!((text_of(&r), r.mode), (Some("Continue now"), Mode::Contains), "the first text, by contains, before the second, exact");
    assert_eq!(find(&f, json!({"textAny": ["Nope", "Never"]}), Intent::Tap).expect_err("nothing"), Error::NotFound);
}

// ---- The old lookup (`exact: true`) ----------------------------------------------------------

#[test]
fn the_old_lookup_takes_the_first_equal_node_with_no_ranking_promotion_or_screen_check() {
    // Where the default picks the visible, smaller, clickable node, the old lookup took the first.
    let f = android(vec![button(json!({"text": "Save"}), 2000), button(json!({"text": "Save", "flags": CLICKABLE}), 50)]);
    let new = find(&f, json!({"text": "Save"}), Intent::Tap).expect("found");
    assert_eq!(new.bounds.y, 50, "the default skips the node below the screen");
    let old = resolve(&f, &query(json!({"text": "Save"})).legacy().expect("legacy"), Intent::Tap).expect("found");
    assert_eq!(old.bounds.y, 2000, "the old lookup took the first in the tree, off screen or not");
    assert_eq!(old.mode, Mode::Exact);
    // No promotion: the title, not the row that holds it.
    let f = frame(ANDROID);
    let old = resolve(&f, &query(json!({"text": "Network & internet"})).legacy().expect("legacy"), Intent::Tap).expect("found");
    assert_eq!((old.bounds.y, old.bounds.height), (605, 71));
    assert!(std::ptr::eq(old.node, old.matched));
    let new = find(&f, json!({"text": "Network & internet"}), Intent::Tap).expect("found");
    assert_eq!((new.bounds.y, new.bounds.height), (563, 206));
}

#[test]
fn the_old_lookup_reads_the_old_fields() {
    let f = android(vec![button(json!({"desc": "Navigate up"}), 0), button(json!({"text": "Up", "resource-id": "app:id/up"}), 50)]);
    let legacy = |v: Value| resolve(&f, &query(v).legacy().expect("legacy"), Intent::Tap);
    // `text` never read the content description; `contentDescription` does.
    assert_eq!(legacy(json!({"text": "Navigate up"})).expect_err("not read"), Error::NotFound);
    assert!(find(&f, json!({"text": "Navigate up"}), Intent::Tap).is_ok(), "the default reads it");
    assert_eq!(legacy(json!({"contentDescription": "Navigate up"})).expect("found").bounds.y, 0);
    // Ids: the full id or the short name, as written; `textAny` any of its texts.
    assert_eq!(legacy(json!({"id": "up"})).expect("found").bounds.y, 50);
    assert_eq!(legacy(json!({"textAny": ["Down", "Up"]})).expect("found").bounds.y, 50);
    assert_eq!(legacy(json!({"id": "UP"})).expect_err("case"), Error::NotFound);
    // Every key has to hold.
    assert_eq!(legacy(json!({"text": "Up", "id": "other"})).expect_err("and"), Error::NotFound);
    // A node with no area was never a target.
    let mut empty = android(vec![button(json!({"text": "Zero"}), 0)]);
    empty.windows[0].root.as_mut().expect("root").children[0].bounds = Some(sim_a11y::Bounds { x: 0, y: 0, width: 0, height: 0 });
    assert!(resolve(&empty, &query(json!({"text": "Zero"})).legacy().expect("legacy"), Intent::Tap).is_err());
}

#[test]
fn the_old_lookup_refuses_what_it_could_not_do() {
    let refused = |v: Value| query(v).legacy().expect_err("refused");
    assert!(refused(json!({"text": "x", "match": "regex"})).contains("match: regex"));
    assert!(refused(json!({"text": "x", "match": "contains"})).contains("match: contains"));
    assert!(refused(json!({"text": "x", "index": 1})).contains("index"));
    let unique = refused(json!({"text": "x", "selectionStrategy": "unique"}));
    assert!(unique.contains("selectionStrategy: unique") && unique.contains("`first` is accepted"), "{unique}");
    assert!(refused(json!({"text": "x", "container": {"text": "y"}})).contains("container"));
    // `exactText` and `caseSensitive` agree with it.
    assert!(query(json!({"text": "x", "exactText": true, "caseSensitive": true})).legacy().is_ok());
    assert!(query(json!({"text": "x", "match": "exact"})).legacy().is_ok());
    // `selectionStrategy: first` is what it does anyway; only `unique` has no answer.
    assert!(query(json!({"text": "x", "selectionStrategy": "first"})).legacy().is_ok());
}

fn exact_query(v: Value) -> Query {
    Query::from_json_for(v.as_object().expect("object"), true).expect("query").legacy().expect("legacy")
}

#[test]
fn the_old_lookup_combines_text_with_a_description_or_textany() {
    let f = android(vec![
        button(json!({"text": "Save", "desc": "Save draft"}), 0),
        button(json!({"text": "Save", "desc": "Save copy"}), 50),
        button(json!({"text": "Send", "desc": "Save copy"}), 100),
    ]);
    let y = |v: Value| resolve(&f, &exact_query(v), Intent::Inspect).map(|r| r.bounds.y);
    assert_eq!(y(json!({"text": "Save", "contentDescription": "Save copy"})), Ok(50), "both hold");
    assert_eq!(y(json!({"text": "Send", "contentDescription": "Save draft"})), Err(Error::NotFound), "and one failing is no match");
    // `text` is not dropped for `textAny`: each narrows the other.
    assert_eq!(y(json!({"text": "Save", "textAny": ["Nope", "Send"]})), Err(Error::NotFound));
    assert_eq!(y(json!({"text": "Send", "textAny": ["Nope", "Send"]})), Ok(100));
    assert_eq!(y(json!({"text": "Save", "textAny": ["Save", "Send"]})), Ok(0));
    // A container's selector is read the same way (`legacy` then refuses the container itself).
    let nested = json!({"text": "Save", "container": {"text": "x", "contentDescription": "y"}});
    assert!(Query::from_json_for(nested.as_object().expect("object"), true).is_ok());
    assert!(Query::from_json(nested.as_object().expect("object")).is_err());
    let both = json!({"text": "Save", "contentDescription": "Save copy"});
    assert!(Query::from_json_for(both.as_object().expect("object"), false).is_err());
    assert!(Query::from_json(both.as_object().expect("object")).is_err());
}

#[test]
fn exact_text_is_for_the_single_text_not_its_variants() {
    // AutoMobile's `exactText` skips the substring fallback of `text` alone (`selectPartialText`).
    let f = android(vec![button(json!({"text": "Wi-Fi settings"}), 0)]);
    assert_eq!(find(&f, json!({"text": "wi-fi", "exactText": true}), Intent::Inspect).expect_err("exact"), Error::NotFound);
    assert!(find(&f, json!({"textAny": ["wi-fi"], "exactText": true}), Intent::Inspect).is_ok(), "variants keep the fallback");
    assert_eq!(query(json!({"textAny": ["wi-fi"], "exactText": true})).matching.mode, None);
    assert_eq!(
        query(json!({"exactText": true, "text": "x", "match": "contains"})).matching.mode,
        Some(Mode::Contains),
        "`match` names the tier"
    );
}

// ---- Ranking, from AutoMobile's selectionRank.test.ts ------------------------------------------

#[test]
fn rank_tiers_decide_in_window_interactive_area_order_priority() {
    let b = |y: i32, w: i32, h: i32, clickable: bool| {
        let flags: &[&str] = if clickable { &CLICKABLE } else { &["enabled", "visible_to_user"] };
        node("android.widget.Button", json!({"text": "Go", "flags": flags}), [0, y, w, h], vec![])
    };
    let ys = |f: &ObserveFrame, intent| {
        resolve_all(f, &query(json!({"text": "Go"})), intent).expect("all").iter().map(|r| r.bounds.y).collect::<Vec<_>>()
    };
    // Interactive beats area and order for a tap; a look doesn't prefer it (`preferInteractive` off).
    let f = android(vec![b(0, 10, 10, false), b(100, 400, 400, true)]);
    assert_eq!(ys(&f, Intent::Tap), [100, 0]);
    assert_eq!(ys(&f, Intent::Inspect), [0, 100]);
    // Among equals, the smaller area wins over an earlier node, and reading order breaks a tie.
    let f = android(vec![b(0, 100, 100, true), b(200, 50, 50, true), b(300, 50, 50, true)]);
    assert_eq!(ys(&f, Intent::Tap), [200, 300, 0]);
    // The topmost window beats all of it (see `the_topmost_window_ranks_first`), and stays stable:
    let f = android(vec![b(0, 50, 50, true), b(100, 50, 50, true)]);
    assert_eq!(ys(&f, Intent::Tap), [0, 100], "equal ranks keep reading order");
}

// ---- The status bar, from AutoMobile's ResolverElementSelectorStatusBar.test.ts (#17198) -------

#[test]
fn the_status_bar_battery_is_not_what_a_text_selector_names() {
    // SystemUI's battery holds an unlabeled child that carries the description, as in the capture.
    let label = "Battery charging, 100 percent.";
    let chrome = || {
        node(
            "android.widget.LinearLayout",
            json!({"resource-id": "com.android.systemui:id/battery"}),
            [0, 0, 100, 40],
            vec![node("android.widget.ImageView", json!({"desc": label}), [0, 0, 50, 40], vec![])],
        )
    };
    let with_row = |text: &str| android(vec![chrome(), button(json!({"text": text}), 100)]);
    let none = android(vec![chrome(), button(json!({"text": "Security"}), 100)]);
    // `Battery` with only the status-bar icon containing it is not found.
    assert_eq!(find(&none, json!({"text": "Battery"}), Intent::Tap).expect_err("chrome"), Error::NotFound);
    assert!(resolve_all(&none, &query(json!({"text": "Battery"})), Intent::Tap).expect("all").is_empty());
    // An app row containing the text wins over the icon, and an exact app label is found.
    let saver = with_row("Battery saver");
    let r = find(&saver, json!({"text": "Battery"}), Intent::Tap).expect("found");
    assert_eq!(text_of(&r), Some("Battery saver"));
    let exact = with_row("Battery");
    let r = find(&exact, json!({"text": "Battery"}), Intent::Tap).expect("found");
    assert_eq!((text_of(&r), r.mode), (Some("Battery"), Mode::Exact));
    // The full label still resolves the icon, exactly; an explicit `contains` still reaches it.
    let r = find(&none, json!({"text": label}), Intent::Inspect).expect("found");
    assert_eq!((r.mode, r.node.native["desc"].as_str()), (Mode::Exact, Some(label)));
    assert!(find(&none, json!({"text": "Battery", "match": "contains"}), Intent::Inspect).is_ok());
}

#[test]
fn an_ios_secure_field_is_found_by_id_by_label_and_tapped() {
    // #4494: an iOS secure field has `password` as its only flag, and bullets for a value.
    let mut f = android(vec![button(json!({"flags": ["password"]}), 0), button(json!({}), 50)]);
    f.platform = "ios".into();
    let root = f.windows[0].root.as_mut().expect("root");
    root.children[1].native.clear();
    let field = &mut root.children[0];
    // A frame's keys are unique in a window, and a tap finds its node by key.
    field.key = "password".into();
    field.role = sim_a11y::Role::TextField;
    field.identifier = Some("login.password".into());
    field.label = Some("Password".into());
    field.value = Some("\u{2022}\u{2022}\u{2022}".into());
    field.actions = vec!["click".into()];
    for q in [json!({"elementId": "login.password"}), json!({"text": "password"}), json!({"testTag": "login.password"})] {
        let r = find(&f, q.clone(), Intent::Tap).unwrap_or_else(|e| panic!("{q}: {e}"));
        assert_eq!(r.node.identifier.as_deref(), Some("login.password"), "{q}");
        assert_eq!(r.tap_point(&f), Ok((50, 20)), "{q}");
    }
    // The bullets are not a name, and `exact` finds it by id as before.
    assert!(find(&f, json!({"text": "\u{2022}\u{2022}\u{2022}"}), Intent::Tap).is_err());
    assert!(resolve(&f, &query(json!({"elementId": "login.password"})).legacy().expect("legacy"), Intent::Tap).is_ok());
}

// ---- iOS: a label's control and a scroll view's clip (#4452, #4508) ----------------------------

/// An iOS node of a wire frame: its role, label, box and actions.
fn ios_node(role: &str, label: &str, b: [i32; 4], actions: &[&str], children: Vec<Value>) -> Value {
    json!({
        "key": format!("{role}-{label}-{}", b[1]), "id": "0", "role": role, "label": (!label.is_empty()).then_some(label), "order": 0,
        "actions": actions, "native": {}, "children": children,
        "bounds": {"x": b[0], "y": b[1], "width": b[2], "height": b[3]},
    })
}

fn ios_frame(children: Vec<Value>) -> ObserveFrame {
    let root = ios_node("application", "", [0, 0, 400, 800], &[], children);
    ObserveFrame::from_value(&json!({
        "wire": 1, "frame": "observe", "platform": "ios", "epoch": "e", "seq": 1, "device_uptime_ms": 1,
        "source": "axserver", "read_ms": 1,
        "displays": [{"id": 0, "width": 400, "height": 800, "scale": 2.0, "rotation": 0}],
        "windows": [{"id": 1, "kind": "app", "bounds": {"x": 0, "y": 0, "width": 400, "height": 800}, "display": 0,
                     "layer": 0, "active": true, "focused": true, "pip": false, "hash": "h", "root": root}],
    }))
    .expect("frame")
}

fn switch_row() -> Value {
    let mut switch = ios_node("switch", "", [300, 100, 60, 40], &[], vec![]);
    switch["checked"] = json!(false);
    ios_node("group", "", [0, 100, 400, 40], &[], vec![ios_node("text", "Airplane Mode", [20, 100, 200, 40], &[], vec![]), switch])
}

#[test]
fn an_ios_tap_on_a_label_goes_to_the_switch_it_labels() {
    let f = ios_frame(vec![switch_row()]);
    let tap = find(&f, json!({"text": "airplane mode"}), Intent::Tap).expect("found");
    assert_eq!((tap.node.role, tap.bounds.x), (sim_a11y::Role::Switch, 300), "the switch, not the text");
    assert_eq!(tap.matched.label.as_deref(), Some("Airplane Mode"), "found by the label it carries");
    assert_eq!(tap.tap_point(&f), Ok((330, 120)));
    // A look at the label is still the label, and a selector that names the label reaches the switch for a tap.
    let look = find(&f, json!({"text": "airplane mode"}), Intent::Inspect).expect("found");
    assert_eq!(look.node.role, sim_a11y::Role::Text);
}

/// iOS 27.2's Settings, Display & Text Size: the row is the switch, and over its text is a button of
/// the same label that a tap does nothing on (#4855).
#[test]
fn an_ios_tap_on_text_inside_a_switch_goes_to_the_switch() {
    let row = |inner: &str, label: &str| {
        let mut switch = ios_node("switch", "Show Borders", [20, 100, 360, 52], &["click"], vec![]);
        switch["checked"] = json!(false);
        switch["children"] = json!([ios_node(inner, label, [36, 112, 120, 28], &["click"], vec![])]);
        ios_frame(vec![switch])
    };
    let f = row("button", "Show Borders");
    for selector in [json!({"text": "Show Borders"}), json!({"text": "Show Borders", "selectionStrategy": "first"})] {
        let tap = find(&f, selector, Intent::Tap).expect("found");
        assert_eq!((tap.node.role, tap.tap_point(&f)), (sim_a11y::Role::Switch, Ok((200, 126))));
    }
    // A button in the row with a name of its own is what a tap on it means.
    let f = row("button", "Learn More");
    let other = find(&f, json!({"text": "Learn More"}), Intent::Tap).expect("found");
    assert_eq!(other.node.role, sim_a11y::Role::Button);
}

#[test]
fn an_ios_label_beside_a_labeled_switch_or_a_plain_label_stays_where_it_is() {
    // The switch names itself: the text is only text.
    let mut own = ios_node("switch", "Wi-Fi", [300, 100, 60, 40], &[], vec![]);
    own["checked"] = json!(true);
    let f = ios_frame(vec![ios_node(
        "group",
        "",
        [0, 100, 400, 40],
        &[],
        vec![ios_node("text", "Wi-Fi", [20, 100, 200, 40], &[], vec![]), own],
    )]);
    let tap = find(&f, json!({"text": "wi-fi"}), Intent::Tap).expect("found");
    assert_eq!(tap.node.role, sim_a11y::Role::Switch, "the switch names itself, and is what a tap reaches");
    // A label with no control after it is tapped where it is.
    let f = ios_frame(vec![ios_node("text", "Version 1.0", [20, 100, 200, 40], &[], vec![])]);
    let tap = find(&f, json!({"text": "version"}), Intent::Tap).expect("found");
    assert_eq!(tap.node.role, sim_a11y::Role::Text);
}

#[test]
fn an_android_label_before_a_switch_is_not_attributed_to_it() {
    let mut a = android(vec![
        node("android.widget.TextView", json!({"text": "Airplane Mode"}), [0, 0, 100, 40], vec![]),
        node("android.widget.Switch", json!({"flags": ["checkable", "enabled", "visible_to_user"]}), [100, 0, 60, 40], vec![]),
    ]);
    a.platform = "android".into();
    let tap = find(&a, json!({"text": "airplane mode"}), Intent::Tap).expect("found");
    assert_eq!(tap.node.native["class"], "android.widget.TextView", "Android keeps its ancestor rule");
}

fn rows_in_a_list() -> ObserveFrame {
    let row = |label: &str, y: i32| {
        ios_node("list_item", "", [0, y, 400, 100], &["click"], vec![ios_node("button", label, [0, y, 400, 100], &["click"], vec![])])
    };
    // The list shows y 200 to 500; "Above" was scrolled up out of it, "Edge" is half out, "Below" is out at the bottom.
    let list =
        ios_node("list", "", [0, 200, 400, 300], &[], vec![row("Above", 50), row("Edge", 150), row("Visible", 300), row("Below", 520)]);
    ios_frame(vec![list, row("Below", 600)])
}

#[test]
fn an_ios_row_scrolled_out_of_its_list_is_not_on_screen() {
    let f = rows_in_a_list();
    assert_eq!(find(&f, json!({"text": "Above"}), Intent::Tap).expect_err("scrolled out"), Error::NotFound);
    // Part of the row inside the list is on screen; so is a row of the same name below the list, outside it.
    assert!(find(&f, json!({"text": "Edge"}), Intent::Tap).is_ok());
    assert!(find(&f, json!({"text": "Visible"}), Intent::Tap).is_ok());
    let below = resolve_all(&f, &query(json!({"text": "Below"})), Intent::Tap).expect("found");
    assert_eq!(below.iter().map(|r| r.bounds.y).collect::<Vec<_>>(), vec![600], "the list's own 'Below' is clipped");
}

#[test]
fn an_ios_row_scrolled_away_does_not_make_a_selector_ambiguous_or_get_one() {
    let f = rows_in_a_list();
    let strict = Query { strategy: Strategy::Unique, ..query(json!({"text": "Below"})) };
    assert!(resolve(&f, &strict, Intent::Tap).is_ok(), "one of the two is on screen");
    let scrolled = nodes(&f).into_iter().find(|n| n.label.as_deref() == Some("Above")).expect("node");
    assert_eq!(for_node(&f, scrolled), None, "a node nobody can see has no selector");
}

#[test]
fn an_ios_scroll_view_clips_its_descendants_and_a_remote_view_is_not_clipped() {
    let item = |label: &str, y: i32| ios_node("button", label, [0, y, 400, 50], &["click"], vec![]);
    let mut remote = item("Remote", 0);
    remote["native"] = json!({"window_context": 7});
    let inner = ios_node("scroll_view", "", [0, 0, 400, 100], &[], vec![item("Inner out", 150), item("Inner in", 20)]);
    let outer = ios_node("scroll_view", "", [0, 100, 400, 100], &[], vec![inner, item("Outer in", 120)]);
    let f = ios_frame(vec![outer]);
    // The inner view's box (0..100) lies wholly above the outer's (100..200): nothing in it is drawn.
    for hidden in ["Inner out", "Inner in"] {
        assert!(find(&f, json!({"text": hidden}), Intent::Tap).is_err(), "{hidden}");
    }
    assert!(find(&f, json!({"text": "Outer in"}), Intent::Tap).is_ok());
    let mut hosted = ios_node("scroll_view", "", [0, 100, 400, 100], &[], vec![remote]);
    hosted["native"] = json!({"window_context": 3});
    let f = ios_frame(vec![hosted]);
    assert!(find(&f, json!({"text": "Remote"}), Intent::Tap).is_ok(), "another process's view starts unclipped");
}

#[test]
fn an_android_list_is_not_clipped_by_its_box() {
    // The Android reader gives a scrolled-away row an empty box; the clip is iOS's rule.
    let list = node("android.widget.ListView", json!({}), [0, 200, 400, 100], vec![button(json!({"text": "Far"}), 600)]);
    let f = android(vec![list]);
    assert!(find(&f, json!({"text": "Far"}), Intent::Tap).is_ok());
}

#[test]
fn a_recorded_settings_screen_sends_a_press_on_a_label_to_the_row_button_and_to_its_field() {
    use sim_a11y::ios_owner::{Why, owner_of};
    let f = frame(IOS);
    let root = f.windows[0].root.as_ref().expect("root").to_a11y();
    fn all(n: &sim_a11y::A11yNode) -> Vec<&sim_a11y::A11yNode> {
        std::iter::once(n).chain(n.children.iter().flat_map(all)).collect()
    }
    let all = all(&root);
    let owner_role = |label: &str, role: sim_a11y::Role| {
        let n = all.iter().find(|n| n.label.as_deref() == Some(label) && n.role == role).unwrap_or_else(|| panic!("{label} {role:?}"));
        owner_of(&root, n).map(|(o, why)| (o.role, o.label.clone(), why))
    };
    assert_eq!(owner_role("General", sim_a11y::Role::Text), Some((sim_a11y::Role::Button, Some("General".into()), Why::Ancestor)));
    assert_eq!(owner_role("Search", sim_a11y::Role::Image), Some((sim_a11y::Role::TextField, Some("Search".into()), Why::Ancestor)));
    // A heading with nothing around it that does anything, and a button, are their own.
    assert_eq!(owner_role("Settings", sim_a11y::Role::Heading), None);
    assert_eq!(owner_role("Dictate", sim_a11y::Role::Button), None);
}

// ---- Under the system bars (#4464) -----------------------------------------------------------

/// Insets as the recorded API 36 emulator reports them (a 48 px status bar and a 48 px bar at the
/// bottom, which takes touches when `tappable_bottom` is above 0), on the 1000x1000 test display.
fn with_bars(f: &mut ObserveFrame, tappable_bottom: i64) {
    let edges = |top: i64, bottom: i64| json!({"top": top, "bottom": bottom, "left": 0, "right": 0});
    f.displays[0].insets = Some(
        serde_json::from_value(json!({
            "source": "window-manager-dump", "units": "physical-pixels",
            "system_bars": {"visible": edges(48, 48), "stable": edges(48, 48)},
            "display_cutout": edges(0, 0), "display_cutout_info": {"classification": "none"},
            "system_gestures": edges(0, 0), "mandatory_system_gestures": edges(48, 64), "tappable_element": edges(48, tappable_bottom),
            "system_chrome": {"visibility": "visible", "status_bar": "visible", "navigation_bar": "visible"},
        }))
        .expect("insets"),
    );
}

/// A clickable button of its own key at row `y` (the 100x40 box of `button`).
fn key_button(text: &str, y: i32) -> Value {
    let mut n = button(json!({"text": text, "flags": CLICKABLE}), y);
    n["key"] = json!(text);
    n
}

#[test]
fn a_tap_on_a_button_under_the_status_bar_moves_below_it_and_a_wholly_covered_one_is_refused() {
    let mut f = android(vec![key_button("Half", 20), key_button("Under", 0), key_button("Clear", 500)]);
    // Without the insets the display says nothing of bars: the centers are tapped.
    let at = |f: &ObserveFrame, text: &str| find(f, json!({"text": text}), Intent::Tap).expect("found").tap_point(f);
    assert_eq!(at(&f, "Half"), Ok((50, 40)));
    with_bars(&mut f, 0);
    // 20..60: its center (40) is in the 48 px bar, the part below it is 48..60.
    assert_eq!(at(&f, "Half"), Ok((50, 54)));
    assert_eq!(at(&f, "Clear"), Ok((50, 520)));
    // 0..40 is wholly under the bar; the error names it and nothing is tapped.
    let why = at(&f, "Under").expect_err("under the status bar");
    assert!(why.contains("under the status bar") && why.contains("(50, 20)") && why.contains("nothing was sent"), "{why}");
}

#[test]
fn a_tap_in_the_bottom_bar_is_refused_on_three_button_navigation_only() {
    for (tappable, tapped) in [(48, false), (0, true)] {
        let mut f = android(vec![key_button("Back", 960)]);
        with_bars(&mut f, tappable);
        let r = find(&f, json!({"text": "Back"}), Intent::Tap).expect("found").tap_point(&f);
        assert_eq!(r.is_ok(), tapped, "tappable bottom {tappable}: {r:?}");
        if !tapped {
            assert!(r.expect_err("refused").contains("navigation bar"));
        }
    }
}

// ---- iOS: rows the read lists twice (#4453, #4520) ---------------------------------------------

/// iOS 27.2's Settings > Accessibility read with automation mode off: every row twice (#3447).
const ACCESSIBILITY_27_2: &str = include_str!("../../../sim-a11y/testdata/a11y-axserver-accessibility-ios27.2.json");

fn twice_listed_settings() -> ObserveFrame {
    use sim_a11y::ios_ax::{Reply, Screen, parse};
    use sim_a11y::ios_wire::{Read, observe_frame};
    let screen = Screen { scale: 3.0, width_px: 1206, height_px: 2622 };
    let Reply::Observation(o) = parse(ACCESSIBILITY_27_2.as_bytes(), screen).expect("parses") else { panic!("not an observation") };
    let read = Read {
        device: "UDID-1",
        epoch: "e",
        seq: 1,
        captured_ns: 0,
        device_uptime_ms: 0,
        rotation: 0,
        rotation_error: None,
        turning: false,
        safe_area: None,
    };
    ObserveFrame::from_value(&observe_frame(&o, screen, &read)).expect("typed")
}

#[test]
fn a_unique_selector_resolves_on_a_row_ios_lists_twice() {
    let f = twice_listed_settings();
    let copies = nodes(&f).into_iter().filter(|n| n.native.contains_key("duplicate_of")).count();
    assert!(copies > 0, "the recorded read lists rows twice");
    for text in ["Display & Text Size", "Motion", "Spoken Content", "Face ID & Attention", "Control Nearby Devices"] {
        let strict = Query { strategy: Strategy::Unique, ..query(json!({"text": text})) };
        let r = resolve(&f, &strict, Intent::Tap).unwrap_or_else(|e| panic!("{text}: {e}"));
        assert!(!r.node.native.contains_key("duplicate_of"), "{text}: the original answers, not the copy");
        // What a look finds is the original's cell, its content and its text: nothing of the copy's.
        let all = resolve_all(&f, &query(json!({"text": text, "exactText": true})), Intent::Inspect).expect("all");
        assert_eq!(all.len(), 3, "{text}");
        assert!(all.iter().all(|r| !r.node.key.contains("/list[0]/button#")), "{text}: the list's own copy of the row");
    }
}

#[test]
fn a_copy_has_no_selector_and_the_original_does() {
    let f = twice_listed_settings();
    let all = nodes(&f);
    let copy = all.iter().find(|n| n.native.contains_key("duplicate_of")).expect("a copy");
    assert_eq!(for_node(&f, copy), None, "nobody can tap the copy");
    let original = all.iter().find(|n| Some(n.key.as_str()) == copy.native["duplicate_of"].as_str()).expect("its original");
    assert!(for_node(&f, original).is_some());
}

#[test]
fn a_unique_selector_still_refuses_two_rows_that_share_a_label() {
    // The pin beside the rule: only a cell and the content it names the same are one element.
    let named = |label: &str, id: &str, y: i32, children: Vec<Value>| {
        let mut n = ios_node("button", label, [0, y, 400, 50], &["click"], children);
        n["identifier"] = json!(id);
        n
    };
    let row = |y: i32| named("Mode", "MODE", y, vec![named("Mode", "MODE", y + 5, vec![])]);
    let strict = Query { strategy: Strategy::Unique, ..query(json!({"text": "Mode"})) };
    let one = ios_frame(vec![row(100)]);
    assert!(resolve(&one, &strict, Intent::Tap).is_ok(), "a cell and its content");
    let two = ios_frame(vec![row(100), row(300)]);
    assert!(matches!(resolve(&two, &strict, Intent::Tap), Err(Error::Ambiguous { count: 2, .. })), "two rows");
    let other = ios_frame(vec![named("Mode", "MODE", 100, vec![named("Mode", "OTHER", 105, vec![])])]);
    assert!(matches!(resolve(&other, &strict, Intent::Tap), Err(Error::Ambiguous { count: 2, .. })), "another identifier");
}

/// AutoMobile refuses these as two matches, so the one that answers names what was counted with it (#4580).
#[test]
fn a_unique_match_names_the_matches_counted_with_it() {
    let f = twice_listed_settings();
    let strict = Query { strategy: Strategy::Unique, ..query(json!({"text": "Motion"})) };
    let r = resolve(&f, &strict, Intent::Tap).expect("one row");
    assert_eq!(r.merged.len(), 1, "the button inside the cell");
    assert_eq!((&r.merged[0].label, &r.merged[0].identifier), (&r.node.label, &r.node.identifier));
    assert_ne!(r.merged[0].key, r.node.key);
    // A query that doesn't ask for the only match has nothing to say.
    for q in [query(json!({"text": "Motion"})), Query { index: Some(0), ..strict }] {
        assert!(resolve(&f, &q, Intent::Tap).expect("found").merged.is_empty());
    }
}

#[test]
fn a_unique_selector_folds_a_rows_text_for_a_look_and_a_container_too() {
    let f = twice_listed_settings();
    for text in ["Display & Text Size", "Motion", "Spoken Content"] {
        let strict = Query { strategy: Strategy::Unique, ..query(json!({"text": text})) };
        let look = resolve(&f, &strict, Intent::Inspect).unwrap_or_else(|e| panic!("{text}, a look: {e}"));
        assert!(!look.node.native.contains_key("duplicate_of"), "{text}");
        // The row is the whole element: its cell, which holds the content and the text.
        assert_eq!(look.node.native["class"], "Preferences.PSSpecifierContentConfigurationCell", "{text}");
        let inside = Query { strategy: Strategy::Unique, ..query(json!({"text": text, "container": {"text": text}})) };
        let tapped = resolve(&f, &inside, Intent::Tap).unwrap_or_else(|e| panic!("{text}, in its row: {e}"));
        assert!(!tapped.node.native.contains_key("duplicate_of"), "{text}");
    }
}

#[test]
fn a_unique_selector_still_refuses_two_rows_that_share_a_label_for_a_look() {
    let text = |label: &str, y: i32| ios_node("text", label, [0, y + 5, 300, 20], &[], vec![]);
    let row = |y: i32| {
        let mut cell = ios_node("button", "Mode", [0, y, 400, 50], &["click"], vec![text("Mode", y)]);
        cell["identifier"] = json!("MODE");
        cell
    };
    let strict = Query { strategy: Strategy::Unique, ..query(json!({"text": "Mode"})) };
    let one = ios_frame(vec![row(100)]);
    assert!(resolve(&one, &strict, Intent::Inspect).is_ok(), "a cell and its text");
    let two = ios_frame(vec![row(100), row(300)]);
    assert!(matches!(resolve(&two, &strict, Intent::Inspect), Err(Error::Ambiguous { count: 2, .. })), "two rows");
    let inside = |f: &ObserveFrame| {
        let q = Query { strategy: Strategy::Unique, ..query(json!({"text": "Mode", "container": {"text": "Mode"}})) };
        resolve(f, &q, Intent::Inspect).map(|r| r.node.key.clone())
    };
    assert!(inside(&one).is_ok(), "one row, as a container");
    assert!(matches!(inside(&two), Err(Error::Ambiguous { .. })), "two rows, as a container");
}

#[test]
fn an_android_node_nested_under_one_name_stays_ambiguous_for_unique() {
    // Only iOS nests a cell and its content as one element: here are two clickable nodes.
    let mut inner = button(json!({"text": "Mode", "flags": CLICKABLE}), 5);
    let mut outer = node("android.widget.Button", json!({"text": "Mode", "flags": CLICKABLE}), [0, 0, 200, 60], vec![]);
    for n in [&mut inner, &mut outer] {
        n["identifier"] = json!("app:id/mode");
        n["label"] = json!("Mode");
    }
    outer["children"] = json!([inner]);
    let f = android(vec![outer]);
    let strict = json!({"text": "Mode", "selectionStrategy": "unique"});
    assert!(matches!(find(&f, strict, Intent::Inspect), Err(Error::Ambiguous { count: 2, .. })));
}

#[test]
fn a_unique_selector_does_not_fold_controls_into_a_group_or_cell_of_the_same_label() {
    let button = |label: &str, y: i32| ios_node("button", label, [10, y, 100, 40], &["click"], vec![]);
    let strict = |text: &str| Query { strategy: Strategy::Unique, ..query(json!({"text": text})) };
    let ambiguous = |f: &ObserveFrame, text: &str, count: usize| {
        for intent in [Intent::Tap, Intent::Inspect] {
            let r = resolve(f, &strict(text), intent);
            assert!(matches!(r, Err(Error::Ambiguous { count: c, .. }) if c == count), "{text}, {intent:?}: {:?}", r.map(|r| r.bounds));
        }
    };
    // An alert's group carries its title, and a button can share it.
    let alert = ios_node("group", "Allow Once", [0, 300, 400, 300], &[], vec![button("Allow Once", 400), button("Don’t Allow", 500)]);
    ambiguous(&ios_frame(vec![alert]), "Allow Once", 2);
    // Two buttons of one label under a group of that label: a tap on the group lands between them.
    let group = ios_node("group", "Delete", [0, 300, 400, 300], &[], vec![button("Delete", 320), button("Delete", 500)]);
    ambiguous(&ios_frame(vec![group]), "Delete", 3);
    // A button inside a clickable cell is a control of its own (no identifier of the cell's).
    let cell = ios_node("button", "Delete", [0, 300, 400, 100], &["click"], vec![button("Delete", 320)]);
    ambiguous(&ios_frame(vec![cell]), "Delete", 2);
}

// ---- The soft keyboard's own elements (#5106) --------------------------------------------------

/// Chrome's address bar with Gboard up, recorded on Android 16: the keyboard's window is on top.
fn typing() -> ObserveFrame {
    let recorded = include_str!("../../../sim-a11y/testdata/a11y-observe-android-api36.jsonl");
    frame(recorded.lines().nth(2).expect("the third frame"))
}

#[test]
fn a_text_finds_the_app_and_never_a_key_of_the_keyboard() {
    let f = typing();
    // Gboard has a key "d" and a "Settings" button; the app only contains the first.
    let r = find(&f, json!({"text": "d"}), Intent::Inspect).expect("in the app");
    assert_eq!((r.window, r.mode), (22, Mode::Contains), "{:?}", text_of(&r));
    assert_eq!(find(&f, json!({"text": "Clipboard"}), Intent::Inspect).expect_err("the keyboard's"), Error::NotFound);
    assert!(resolve_all(&f, &query(json!({"text": "Edit"})), Intent::Inspect).expect("found").iter().all(|r| r.window == 22));
}

#[test]
fn a_tap_on_a_text_only_a_key_has_says_so() {
    let f = typing();
    let e = find(&f, json!({"text": "Symbol keyboard"}), Intent::Tap).expect_err("a key");
    assert_eq!(e, Error::OnlyKey("Symbol keyboard".into()));
    assert!(e.to_string().contains("soft keyboard's key"), "{e}");
}

#[test]
fn an_id_or_a_container_in_the_keyboard_still_finds_its_keys() {
    let f = typing();
    let go = "com.google.android.inputmethod.latin:id/key_pos_ime_action";
    assert_eq!(find(&f, json!({"elementId": go}), Intent::Tap).expect("by id").window, 15);
    // The framework's own button in that window is not the keyboard app's.
    let back = find(&f, json!({"text": "Back", "exactText": true}), Intent::Inspect).expect("the back button");
    assert_eq!(back.node.native["resource-id"], "android:id/input_method_nav_back");
}

/// The iOS frame of `ios_frame` with a keyboard of the one key `key` over it.
fn ios_typing(children: Vec<Value>, key: &str) -> ObserveFrame {
    let mut v = serde_json::to_value(ios_frame(children)).expect("json");
    let b = json!({"x": 0, "y": 500, "width": 400, "height": 300});
    let root = ios_node("group", "", [0, 500, 400, 300], &[], vec![ios_node("button", key, [0, 500, 100, 50], &["click"], vec![])]);
    let keys = json!({"id": 2, "kind": "keyboard", "bounds": b, "display": 0, "layer": 9, "active": false, "focused": false,
                      "pip": false, "hash": "k", "root": root});
    v["windows"].as_array_mut().expect("windows").insert(0, keys);
    ObserveFrame::from_value(&v).expect("frame")
}

#[test]
fn an_ios_key_is_found_only_when_the_app_has_nothing() {
    let f = ios_typing(vec![ios_node("button", "Search the web", [0, 100, 400, 40], &["click"], vec![])], "search");
    assert_eq!(find(&f, json!({"text": "search"}), Intent::Tap).expect("the app's").window, 1);
    let f = ios_typing(vec![ios_node("button", "Cancel", [0, 100, 400, 40], &["click"], vec![])], "search");
    assert_eq!(find(&f, json!({"text": "search"}), Intent::Tap).expect("the key").window, 2);
}

// ---- Where an iOS tap lands (#5107) -------------------------------------------------------------

#[test]
fn an_ios_tap_stays_off_the_keyboard_and_out_of_the_clipped_part() {
    let f = rows_in_a_list();
    let edge = find(&f, json!({"text": "Edge"}), Intent::Tap).expect("found");
    let (_, y) = edge.tap_point(&f).expect("a point");
    assert!((200..250).contains(&y), "the row's box is y 150 to 250, the list starts at 200: {y}");
    let f = ios_typing(vec![ios_node("button", "Save", [0, 510, 90, 30], &["click"], vec![])], "q");
    let save = find(&f, json!({"text": "Save"}), Intent::Inspect).expect("found");
    assert!(save.tap_point(&f).expect_err("under the keyboard").contains('q'));
}

// ---- The main display (#5112) -------------------------------------------------------------------

#[test]
fn a_selector_looks_on_the_main_display_and_a_miss_names_the_other() {
    let mut f = android(vec![button(json!({"text": "Cancel", "flags": CLICKABLE}), 0)]);
    let mut other = android(vec![button(json!({"text": "Save", "flags": CLICKABLE}), 0)]).windows.remove(0);
    (other.id, other.display) = (2, 2);
    other.root.as_mut().expect("root").identifier = Some("dialog".into());
    // Topmost in the frame, as its display's window.
    f.windows.insert(0, other);
    let mut second = f.displays[0].clone();
    second.id = 2;
    f.displays.push(second);
    for q in [json!({"text": "Save"}), json!({"text": "save", "match": "exact"})] {
        assert_eq!(find(&f, q.clone(), Intent::Tap).expect_err("on display 2"), Error::OtherDisplay(2), "{q}");
        assert_eq!(find(&f, q, Intent::Inspect).expect_err("on display 2"), Error::NotFound);
    }
    let strict = query(json!({"text": "Save"})).legacy().expect("legacy");
    assert_eq!(resolve(&f, &strict, Intent::Tap).expect_err("on display 2"), Error::OtherDisplay(2));
    // The container is there too.
    let inside = json!({"text": "Save", "container": {"elementId": "dialog"}});
    assert_eq!(find(&f, inside, Intent::Tap).expect_err("on display 2"), Error::OtherDisplay(2));
    assert!(Error::OtherDisplay(2).to_string().contains("display 2"));
    assert_eq!(find(&f, json!({"text": "Nope"}), Intent::Tap).expect_err("nowhere"), Error::NotFound);
    let r = find(&f, json!({"text": "Cancel"}), Intent::Tap).expect("on the main display");
    assert_eq!(r.window, f.windows[1].id, "the window's place in the frame still counts the other display's");
    // A frame read from the other display alone is searched as it is.
    f.windows.truncate(1);
    f.displays.remove(0);
    assert!(find(&f, json!({"text": "Save"}), Intent::Tap).is_ok());
}

// ---- A container whose identifier iOS repeats (#5136) ---------------------------------------------

#[test]
fn a_container_id_repeated_inside_is_the_outermost() {
    let text = ios_node("text", "Title", [0, 100, 100, 40], &[], vec![]);
    let mut content = ios_node("group", "", [0, 100, 200, 80], &[], vec![text]);
    content["identifier"] = json!("cell");
    let turbo = ios_node("switch", "Turbo", [300, 100, 80, 40], &["click"], vec![]);
    let mut cell = ios_node("list_item", "", [0, 100, 400, 100], &["click"], vec![content, turbo]);
    cell["identifier"] = json!("cell");
    let f = ios_frame(vec![cell.clone()]);
    for strategy in ["first", "unique"] {
        let q = json!({"text": "Turbo", "container": {"elementId": "cell"}, "selectionStrategy": strategy});
        assert!(find(&f, q, Intent::Tap).is_ok(), "{strategy}");
    }
    // Two cells beside each other are two, and `unique` says so.
    let mut second = cell.clone();
    second["bounds"]["y"] = json!(300);
    second["children"][1]["label"] = json!("Boost");
    let f = ios_frame(vec![cell, second]);
    let q = json!({"text": "Boost", "container": {"elementId": "cell", "index": 1}});
    assert!(find(&f, q, Intent::Tap).is_ok(), "an index counts the cells, not what is in them");
    let q = json!({"text": "Turbo", "container": {"elementId": "cell"}, "selectionStrategy": "unique"});
    assert!(matches!(find(&f, q, Intent::Tap), Err(Error::Ambiguous { count: 2, .. })));
}

// ---- What an element shows (#5120) ----------------------------------------------------------------

#[test]
fn shown_text_is_its_own_and_not_a_description() {
    let icon = button(json!({"desc": "Total", "flags": CLICKABLE}), 0);
    let f = android(vec![icon, button(json!({"text": "TOTAL  due", "resource-id": "app:id/sum", "flags": CLICKABLE}), 100)]);
    let shows = |q: Option<Value>, want: &str, exact: bool| super::shows(&f, q.map(query).as_ref(), want, exact).expect("asked");
    assert!(shows(None, "TOTAL due", true), "whitespace is one space");
    assert!(!shows(None, "Total due", true), "another case");
    assert!(!shows(None, "TOTAL", true), "a part");
    assert!(shows(None, "total", false));
    assert!(shows(Some(json!({"elementId": "sum"})), "total", false));
    assert!(!shows(Some(json!({"elementId": "other"})), "total", false));
    // The icon's description is no text on the screen.
    let f = android(vec![button(json!({"desc": "Total", "flags": CLICKABLE}), 0)]);
    for exact in [true, false] {
        assert_eq!(super::shows(&f, None, "Total", exact), Ok(false));
    }
    // Gboard shows a "3" on a key, and the app none.
    assert_eq!(super::shows(&typing(), None, "3", true), Ok(false));
}
