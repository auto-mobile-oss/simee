//! `sibling` (#4456): AutoMobile's cases for `siblingNodes` (`ElementResolver.test.ts`,
//! `ElementResolver.review.test.ts`) over built frames, and what `sibling: true` means.

use serde_json::{Value, json};
use sim_a11y::wire::ObserveFrame;

use super::tests::{android, frame, node};
use super::*;

const CLICKABLE: [&str; 3] = ["clickable", "enabled", "visible_to_user"];
const IOS: &str = include_str!("../../../sim-core/testdata/observe/ios-settings-26.5.json");

fn query(v: Value) -> Query {
    Query::from_json(v.as_object().expect("object")).expect("query")
}

fn refused(v: Value) -> String {
    Query::from_json(v.as_object().expect("object")).expect_err("an error")
}

/// The id of what a tap on the selector acts on.
fn tapped(f: &ObserveFrame, v: Value) -> Option<&str> {
    resolve(f, &query(v), Intent::Tap).ok().map(|r| r.node.native["resource-id"].as_str().expect("an id"))
}

fn label(text: &str, at: [i32; 4]) -> Value {
    node("android.widget.TextView", json!({"resource-id": "label", "text": text}), at, vec![])
}

fn control(id: &str, text: &str, at: [i32; 4]) -> Value {
    node("android.widget.Button", json!({"resource-id": id, "text": text, "flags": CLICKABLE}), at, vec![])
}

fn field(id: &str, hint: &str, at: [i32; 4]) -> Value {
    let native = json!({"resource-id": id, "text": "555", "flags": ["clickable", "editable", "enabled", "visible_to_user"]});
    let mut n = node("android.widget.EditText", native, at, vec![]);
    n["hint"] = json!(hint);
    n
}

fn group(class: &str, id: &str, children: Vec<Value>) -> Value {
    node(class, json!({"resource-id": id}), [0, 0, 1000, 1000], children)
}

fn row(id: &str, children: Vec<Value>) -> Value {
    group("android.widget.LinearLayout", id, children)
}

#[test]
fn true_taps_the_clickable_element_beside_the_match() {
    let f = android(vec![
        row("r1", vec![label("First", [0, 0, 200, 40]), control("check1", "", [900, 0, 40, 40])]),
        row("r2", vec![label("Second", [0, 100, 200, 40]), control("check2", "", [900, 100, 40, 40])]),
    ]);
    assert_eq!(tapped(&f, json!({"text": "second", "sibling": true})), Some("check2"));
    assert_eq!(tapped(&f, json!({"textAny": ["Third", "Second"], "sibling": true})), Some("check2"));
    assert_eq!(tapped(&f, json!({"text": "Second", "sibling": false})), Some("label"));
    assert_eq!(tapped(&f, json!({"text": "Third", "sibling": true})), None);
    // The label's own row is climbed from an id as from a text.
    assert_eq!(tapped(&f, json!({"elementId": "label", "sibling": true})), Some("check1"));
}

#[test]
fn siblings_are_in_reading_order_whatever_their_size_and_index_counts_them() {
    let f = android(vec![row(
        "r",
        vec![label("Quantity", [0, 0, 200, 40]), control("minus", "-", [300, 0, 90, 90]), control("plus", "+", [500, 0, 10, 10])],
    )]);
    assert_eq!(tapped(&f, json!({"text": "Quantity", "sibling": true})), Some("minus"));
    assert_eq!(tapped(&f, json!({"text": "Quantity", "sibling": true, "index": 1})), Some("plus"));
    assert_eq!(tapped(&f, json!({"text": "Quantity", "sibling": true, "index": 2})), None);
    let unique = query(json!({"sibling": {"text": "Quantity"}, "selectionStrategy": "unique"}));
    assert!(matches!(resolve(&f, &unique, Intent::Tap), Err(Error::Ambiguous { count: 2, .. })));
}

#[test]
fn nothing_clickable_beside_the_match_is_no_element() {
    let f = android(vec![row("r", vec![label("Name", [0, 0, 200, 40]), label("Ada", [300, 0, 200, 40])])]);
    assert_eq!(resolve(&f, &query(json!({"text": "Name", "sibling": true})), Intent::Tap).expect_err("none"), Error::NotFound);
    // Named by its text it is found, and a tap still needs something clickable to hold it...
    assert_eq!(tapped(&f, json!({"text": "Ada", "sibling": {"text": "Name"}})), None);
    assert!(resolve(&f, &query(json!({"text": "Ada", "sibling": {"text": "Name"}})), Intent::Inspect).is_ok());
    // ...except inside a container, where it is tapped where it is.
    assert_eq!(tapped(&f, json!({"text": "Ada", "sibling": {"text": "Name"}, "container": {"elementId": "r"}})), Some("label"));
}

#[test]
fn the_match_is_in_the_anchors_nearest_row() {
    let f = android(vec![
        row("r1", vec![label("First", [0, 0, 200, 40]), control("remove", "one", [900, 0, 40, 40])]),
        row("r2", vec![row("in", vec![label("Second", [0, 100, 200, 40])]), control("remove", "two", [900, 100, 40, 40])]),
    ]);
    let q = query(json!({"elementId": "remove", "sibling": {"text": "Second"}}));
    assert_eq!(resolve(&f, &q, Intent::Tap).expect("found").node.native["text"], "two");
}

#[test]
fn a_clickable_row_that_holds_its_label_is_not_stepped_out_of() {
    // Both the row and the label carry the text; the row is climbed from the label.
    let make = |id: &str, y: i32| {
        let native = json!({"resource-id": id, "desc": "Email", "flags": CLICKABLE});
        node(
            "android.widget.LinearLayout",
            native,
            [0, y, 1000, 90],
            vec![label("Email", [0, y, 200, 40]), control("remove", id, [900, y, 40, 40])],
        )
    };
    let list = |id: &str, y: i32| group("androidx.recyclerview.widget.RecyclerView", id, vec![make(&format!("{id}-row"), y)]);
    let f = android(vec![list("list1", 0), list("list2", 200)]);
    let text = |v: Value| resolve(&f, &query(v), Intent::Tap).expect("found").node.native["text"].clone();
    assert_eq!(text(json!({"elementId": "remove", "sibling": {"text": "Email"}})), "list1-row");
    // The anchor's own container narrows the anchor.
    assert_eq!(text(json!({"elementId": "remove", "sibling": {"text": "Email", "container": {"elementId": "list2"}}})), "list2-row");
    assert_eq!(text(json!({"text": "Email", "sibling": true, "container": {"elementId": "list2"}})), "list2-row");
}

#[test]
fn a_list_ends_the_climb_and_a_nested_one_is_not_searched() {
    for class in ["androidx.recyclerview.widget.RecyclerView", "androidx.viewpager.widget.ViewPager", "XCUIElementTypeTable"] {
        let f = android(vec![group(
            class,
            "list",
            vec![row("r1", vec![label("First", [0, 0, 200, 40])]), row("r2", vec![control("remove", "", [900, 100, 40, 40])])],
        )]);
        assert_eq!(tapped(&f, json!({"elementId": "remove", "sibling": {"text": "First"}})), None, "{class}");
        assert_eq!(tapped(&f, json!({"text": "First", "sibling": true})), None, "{class}");
    }
    let f = android(vec![row(
        "r",
        vec![label("Header", [0, 0, 200, 40]), group("android.widget.GridView", "grid", vec![control("nested", "", [0, 100, 40, 40])])],
    )]);
    assert_eq!(tapped(&f, json!({"text": "Header", "sibling": true})), None);
}

#[test]
fn a_hint_is_tried_only_when_no_row_has_the_text() {
    let find = json!({"text": "Phone", "sibling": {"text": "Account"}});
    let account = || label("Account", [0, 0, 200, 40]);
    let hinted = || field("hint", "Phone", [300, 0, 200, 40]);
    let alone = android(vec![row("r", vec![account(), hinted()])]);
    assert_eq!(tapped(&alone, find.clone()), Some("hint"));
    // A higher row with the text itself wins over the nearer hint.
    let higher = android(vec![row("outer", vec![row("in", vec![account(), hinted()]), control("primary", "Phone", [0, 100, 90, 40])])]);
    assert_eq!(tapped(&higher, find.clone()), Some("primary"));
    // Another anchor's row has the text, so this one's hint doesn't stand in for it.
    let list = |rows| group("android.widget.ListView", "list", rows);
    let other = android(vec![list(vec![
        row("r1", vec![account(), hinted()]),
        row("r2", vec![account(), control("primary", "Phone", [0, 100, 90, 40])]),
    ])]);
    assert_eq!(tapped(&other, find), None);
}

#[test]
fn an_ios_row_gives_the_control_beside_its_label() {
    let f = frame(IOS);
    let r =
        resolve(&f, &query(json!({"elementId": "chevron.forward", "sibling": {"text": "Accessibility"}})), Intent::Inspect).expect("found");
    assert_eq!(r.bounds.y, 1357, "the chevron of the Accessibility row, not General's");
}

#[test]
fn true_refuses_what_automobile_refuses() {
    assert!(refused(json!({"text": "x", "sibling": true, "exactText": true})).contains("exactText"));
    assert!(refused(json!({"text": "x", "sibling": true, "selectionStrategy": "unique"})).contains("unique"));
    assert!(refused(json!({"testTag": "x", "sibling": true})).contains("sibling"));
    assert!(refused(json!({"sibling": true})).contains("names an element"));
    assert!(refused(json!({"text": "x", "sibling": {"shade": "red"}})).contains("shade"));
    assert!(query(json!({"text": "x", "sibling": true})).legacy().expect_err("no sibling there").contains("sibling"));
}
