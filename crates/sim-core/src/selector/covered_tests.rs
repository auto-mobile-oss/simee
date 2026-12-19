//! A tap on a node a window covers (#4527), over a recorded Settings screen with a recorded
//! permission dialog drawn over its list: the raw frame, the same frame with the covered row
//! not marked visible (as a device may send it), and AutoMobile's view of it, which drops the row.

use serde_json::{Value, json};
use sim_a11y::observe_view::automobile;
use sim_a11y::wire::ObserveFrame;

use super::*;

const SETTINGS: &str = include_str!("../../testdata/observe/android-settings-api36.json");
const DIALOG: &str = include_str!("../../../sim-a11y/testdata/a11y-observe-android-api36-permission.json");

/// The Settings screen, and over it the permission dialog, stretched to the screen's width over the
/// band of the "Network & internet" row: the rows are as wide as the screen, so a narrower dialog
/// would leave their ends showing, and a taller one would cover "Connected devices" too.
fn with_dialog() -> Value {
    let mut raw: Value = serde_json::from_str(SETTINGS).expect("settings");
    let dialog: Value = serde_json::from_str(DIALOG).expect("dialog");
    let mut window = dialog["windows"][0].clone();
    window["layer"] = json!(1);
    let screen = json!({"x": 0, "y": 563, "width": 1080, "height": 206});
    window["bounds"] = screen.clone();
    window["root"]["bounds"] = screen;
    raw["windows"].as_array_mut().expect("windows").insert(0, window);
    raw["windows"][1]["active"] = json!(false);
    raw["windows"][1]["focused"] = json!(false);
    raw
}

fn typed(v: &Value) -> ObserveFrame {
    ObserveFrame::from_value(v).expect("frame")
}

/// Every node of window `window` named `text` loses `visible_to_user`, as a device may send a node
/// another window hides.
fn hide(raw: &mut Value, window: usize, text: &str) {
    fn walk(n: &mut Value, text: &str) {
        if n["native"]["text"] == text {
            n["native"]["flags"] = json!(["enabled", "important"]);
        }
        for c in n["children"].as_array_mut().into_iter().flatten() {
            walk(c, text);
        }
    }
    walk(&mut raw["windows"][window]["root"], text);
}

fn tap(frame: &ObserveFrame, v: Value) -> Result<Resolved<'_>, Error> {
    resolve(frame, &Query::from_json(v.as_object().expect("object")).expect("query"), Intent::Tap)
}

fn covered_by(e: Error) -> sim_a11y::android_press::Cover {
    match e {
        Error::Covered(c) => c,
        other => panic!("not covered: {other:?}"),
    }
}

fn names_the_dialog(c: &sim_a11y::android_press::Cover) {
    assert_eq!((c.window, c.kind.as_str()), (11, "alert"));
    assert_eq!(c.app.as_deref(), Some("com.google.android.permissioncontroller"));
    assert!(c.title.as_deref().is_some_and(|t| t.starts_with("Allow Camera")), "{c:?}");
}

#[test]
fn a_row_the_dialog_covers_is_found_and_its_tap_names_the_dialog() {
    // The frame holds both windows and marks the row visible: the resolver finds it, and the press says why not.
    let raw = with_dialog();
    let f = typed(&raw);
    let found = tap(&f, json!({"text": "Network & internet"})).expect("found");
    let why = found.tap_point(&f).expect_err("covered");
    assert!(why.contains("covered") && why.contains("alert window 11") && why.contains("Allow Camera"), "{why}");
}

#[test]
fn a_row_the_frame_does_not_mark_visible_is_covered_not_missing() {
    let mut raw = with_dialog();
    hide(&mut raw, 1, "Network & internet");
    let f = typed(&raw);
    let c = covered_by(tap(&f, json!({"text": "Network & internet"})).expect_err("refused"));
    names_the_dialog(&c);
    let said = Error::Covered(c).to_string();
    assert!(said.starts_with("the node is covered") && said.contains("com.google.android.permissioncontroller"), "{said}");
    // An id with a text takes the same road; the old lookup doesn't read the visibility flag, so it
    // finds the row and the press refuses it.
    names_the_dialog(&covered_by(tap(&f, json!({"id": "title", "text": "Network"})).expect_err("refused")));
    let old = Query::from_json_for(json!({"text": "Network & internet"}).as_object().expect("object"), true).expect("query");
    let old = resolve(&f, &old.legacy().expect("legacy"), Intent::Tap).expect("found");
    assert!(old.tap_point(&f).expect_err("covered").contains("alert window 11"));
}

#[test]
fn a_selector_that_names_nothing_is_still_no_element() {
    let mut raw = with_dialog();
    hide(&mut raw, 1, "Network & internet");
    let f = typed(&raw);
    assert_eq!(tap(&f, json!({"text": "No such row anywhere"})).expect_err("none"), Error::NotFound);
    assert_eq!(tap(&f, json!({"testTag": "no-such-tag"})).expect_err("none"), Error::NotFound);
    // A node the dialog doesn't cover is tapped as before; the dialog's own node too.
    assert!(tap(&f, json!({"text": "Connected devices"})).is_ok());
}

#[test]
fn a_look_never_answers_covered_and_an_index_past_the_last_is_not_found() {
    let mut raw = with_dialog();
    hide(&mut raw, 1, "Network & internet");
    let f = typed(&raw);
    let q = Query::from_json(json!({"text": "Network & internet"}).as_object().expect("object")).expect("query");
    assert_eq!(resolve(&f, &q, Intent::Inspect).expect_err("a look"), Error::NotFound, "waitFor keeps waiting");
    let visible = typed(&with_dialog());
    let past = Query::from_json(json!({"text": "Connected devices", "index": 5}).as_object().expect("object")).expect("query");
    assert_eq!(resolve(&visible, &past, Intent::Tap).expect_err("index"), Error::NotFound);
}

#[test]
fn the_view_that_dropped_the_covered_row_names_the_dialog() {
    let raw = with_dialog();
    let view = automobile(&raw, 0, Some(36)).expect("a view");
    let f = typed(&view);
    assert!(!f.covered.is_empty(), "the view records what it dropped: {}", view["covered"]);
    let named = |text: &str| {
        f.windows
            .iter()
            .flat_map(|w| w.root.iter().flat_map(|r| r.walk()))
            .any(|n| n.native.get("text").and_then(Value::as_str) == Some(text))
    };
    assert!(!named("Network & internet"), "the view dropped the covered row");
    names_the_dialog(&covered_by(tap(&f, json!({"text": "Network & internet"})).expect_err("refused")));
    assert_eq!(tap(&f, json!({"text": "No such row anywhere"})).expect_err("none"), Error::NotFound);
    assert!(tap(&f, json!({"text": "Connected devices"})).is_ok_and(|r| r.tap_point(&f).is_ok()), "a row the dialog doesn't cover");
}
