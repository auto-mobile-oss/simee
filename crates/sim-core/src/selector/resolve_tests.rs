//! The resolver's tests: AutoMobile's cases (`ElementResolver`, `TextMatcher`, `selectionRank`) over
//! built frames and the frames recorded from a device.

use serde_json::{Map, Value, json};
use sim_a11y::wire::ObserveFrame;

use super::tests::{android, button, frame, node, nodes};
use super::*;

const ANDROID: &str = include_str!("../../testdata/observe/android-settings-api36.json");
const IOS: &str = include_str!("../../testdata/observe/ios-settings-26.5.json");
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
    // `Matching::exact()` is the old lookup: the same string, the same case.
    let strict = query(json!({"text": "network & INTERNET"})).with_matching(Matching::exact());
    assert_eq!(resolve(&f, &strict, Intent::Inspect).expect_err("an error"), Error::NotFound);
    let same = query(json!({"text": "Network & internet"})).with_matching(Matching::exact());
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
    // The verbatim comparison of `Matching::exact()` doesn't normalize.
    let strict = query(json!({"text": "Mobile, Wi-Fi, hotspot"})).with_matching(Matching::exact());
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
fn an_input_named_only_by_its_hint_is_found_when_no_text_matches() {
    let mut f = android(vec![button(json!({}), 0), button(json!({"text": "Email me"}), 50)]);
    f.windows[0].root.as_mut().expect("root").children[0].hint = Some("Email address".into());
    // The text tier has a match: the hint stays out of it.
    let r = find(&f, json!({"text": "email"}), Intent::Inspect).expect("found");
    assert_eq!(text_of(&r), Some("Email me"));
    // With nothing else, the hint names the field.
    let r = find(&f, json!({"text": "email address"}), Intent::Inspect).expect("found");
    assert_eq!(r.node.hint.as_deref(), Some("Email address"));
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

#[test]
fn a_test_tag_is_the_identifier_or_a_resource_id() {
    let mut f = android(vec![button(json!({"resource-id": "tag_a"}), 0), button(json!({}), 50)]);
    assert!(find(&f, json!({"testTag": "tag_a"}), Intent::Inspect).is_ok(), "Compose's resource id");
    f.windows[0].root.as_mut().expect("root").children[1].identifier = Some("tag_b".into());
    assert!(find(&f, json!({"testTag": "tag_b"}), Intent::Inspect).is_ok());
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
    assert_eq!(tap.tap_point(), (540, 666));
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
    let q = query(json!({"textAny": ["Network & internet", "Mobile, Wi-Fi, hotspot"]}));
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
    assert_eq!(r.tap_point(), (360, 797));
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
    assert_eq!(q.text, ["a", "b"]);
    assert_eq!(q.matching, Matching { mode: Some(Mode::Contains), case_sensitive: true, verbatim: false });
    assert_eq!((q.index, q.strategy), (Some(2), Strategy::Unique));
    assert_eq!(query(json!({"text": "x", "exactText": true})).matching.mode, Some(Mode::Exact));
    assert_eq!(query(json!({"text": "x", "exactText": false})).matching.mode, None);
    assert_eq!(query(json!({"text": 5})).text, ["5"], "a number is its text");
    assert_eq!(query(json!({"text": "x"})).with_matching(Matching::exact()).matching, Matching::exact());
}

#[test]
fn a_query_refuses_what_it_does_not_know() {
    let err = |v: Value| Query::from_json(v.as_object().expect("object")).expect_err("an error");
    assert!(err(json!({"text": "x", "shade": "red"})).contains("shade"));
    assert!(err(json!({"exactText": true})).contains("names an element"));
    assert!(err(json!({"text": "x", "contentDescription": "y"})).contains("not both"));
    assert!(err(json!({"text": "x", "sibling": {"text": "y"}})).contains("sibling"));
    assert!(err(json!({"text": "x", "selectionStrategy": "random"})).contains("random"));
    assert!(err(json!({"text": "x", "match": "fuzzy"})).contains("match"));
    assert!(err(json!({"text": "x", "index": -1})).contains("index"));
    assert!(err(json!({"textAny": "x"})).contains("textAny"));
    assert!(Query::from_json(&Map::new()).is_err());
}

#[test]
fn every_selector_for_node_gives_resolves_to_its_node() {
    // `for_node`'s selectors are in the plan's own vocabulary and the resolver finds the node.
    for json in [ANDROID, IOS] {
        let f = frame(json);
        let mut checked = 0;
        for n in nodes(&f) {
            let Some(s) = for_node(&f, n) else { continue };
            let q = Query::from_json(s.to_json().as_object().expect("object")).expect("a query");
            let r = resolve(&f, &q, Intent::Inspect).unwrap_or_else(|e| panic!("{} didn't resolve: {e}", s.to_json()));
            assert!(std::ptr::eq(r.node, n), "{} found another node", s.to_json());
            checked += 1;
        }
        assert!(checked > 0);
    }
}
