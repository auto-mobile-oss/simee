#![allow(clippy::unwrap_used)]

//! The cases of AutoMobile's `FocusIdentity.test.ts` (commit `70ee1eb20e`) over the captured
//! Playground slider (`testdata/focus-identity/`, API 36 `android-tv` `tv_1080p`).

use serde_json::{Value, json};
use sim_a11y::Role;

use super::Direction::{Down, Left, Right, Up};
use super::*;

const BEFORE: &str = include_str!("../../testdata/focus-identity/playground-slider-settling-before.json");
const AFTER: &str = include_str!("../../testdata/focus-identity/playground-slider-settling-after.json");

/// AutoMobile's `Element` (a flat uiautomator-style object) as a node: `text`, `content-desc`
/// (`desc`), `class` and `range-info` (`range`) in `native`, `resource-id` as the identifier.
fn element(e: &Value) -> A11yNode {
    let mut node = A11yNode::new(Role::Group);
    let text = |k: &str| e.get(k).and_then(Value::as_str).map(str::to_string);
    node.identifier = text("resource-id");
    node.focused = Some(e.get("focused").is_some());
    for (from, to) in [("text", "text"), ("content-desc", "desc"), ("class", "class"), ("range-info", "range")] {
        if let Some(v) = text(from) {
            node.native.insert(to.into(), json!(v));
        }
    }
    let b = &e["bounds"];
    let n = |k: &str| i32::try_from(b[k].as_i64().unwrap()).unwrap();
    node.bounds = Some(Bounds { x: n("left"), y: n("top"), width: n("right") - n("left"), height: n("bottom") - n("top") });
    node
}

/// AutoMobile's `FocusScreen` JSON, `{focused, elements}`.
fn screen(json: &str) -> FocusScreen {
    let v: Value = serde_json::from_str(json).unwrap();
    FocusScreen { focused: Some(element(&v["focused"])), elements: v["elements"].as_array().unwrap().iter().map(element).collect() }
}

fn set_native(node: &mut A11yNode, key: &str, value: &str) {
    node.native.insert(key.into(), json!(value));
}

fn shift(node: &mut A11yNode, dx: i32, dy: i32, dw: i32, dh: i32) {
    let b = node.bounds.as_mut().unwrap();
    b.x += dx;
    b.y += dy;
    b.width += dw;
    b.height += dh;
}

/// One read of a one-slot control: nothing sits outside it, so only its label and, for a slider,
/// its `range` can change.
fn read(label: &str, range: Option<&str>) -> FocusScreen {
    let mut slot = A11yNode::new(Role::Text);
    slot.identifier = Some("slot".into());
    slot.bounds = Some(Bounds { x: 0, y: 400, width: 1920, height: 120 });
    set_native(&mut slot, "text", label);
    set_native(&mut slot, "class", "android.widget.TextView");
    if let Some(range) = range {
        set_native(&mut slot, "range", range);
    }
    FocusScreen { focused: Some(slot.clone()), elements: vec![slot] }
}

type Step<'a> = (&'a str, Option<Direction>, Option<&'a str>);

fn observe(steps: &[Step]) -> Vec<Observation> {
    let mut identity = FocusIdentity::new();
    steps.iter().map(|(label, pressed, range)| identity.observe(&read(label, *range), *pressed)).collect()
}

/// A slider step: the label and `range` both carry the value.
fn slider(value: u32) -> (String, String) {
    (format!("{value}%"), format!("current:{value}.0,min:0.0,max:100.0"))
}

fn slider_run(steps: &[(u32, Option<Direction>)]) -> Vec<Observation> {
    let mut identity = FocusIdentity::new();
    steps
        .iter()
        .map(|(value, pressed)| {
            let (label, range) = slider(*value);
            identity.observe(&read(&label, Some(&range)), *pressed)
        })
        .collect()
}

#[test]
fn a_label_changed_by_right_and_changed_back_by_left_is_an_in_place_toggle() {
    let ids = slider_run(&[(50, None), (51, Some(Right)), (50, Some(Left))]);
    assert_eq!(ids[2].change, Change::AdjustedInPlace);
    assert!(ids[2].key.starts_with("adjustable|"));
    assert_eq!(ids[2].replaces.as_deref(), Some(ids[1].key.as_str()));
}

#[test]
fn a_toggle_still_counts_when_a_refused_press_sits_between_the_two_changes() {
    let ids = slider_run(&[(50, None), (51, Some(Right)), (51, Some(Down)), (50, Some(Left))]);
    assert_eq!(ids[2].change, Change::Unchanged);
    assert_eq!(ids[3].change, Change::AdjustedInPlace);
}

#[test]
fn a_label_that_comes_back_on_the_same_press_is_a_list_moving_not_a_toggle() {
    let ids = observe(&[("A", None, None), ("B", Some(Down), None), ("A", Some(Down), None), ("C", Some(Down), None)]);
    assert!(ids.iter().all(|id| id.change == Change::Moved));
    assert!(ids.iter().all(|id| id.replaces.is_none()));
    // Seen from the first read: A, B, A, C are keyed by their labels, so A repeats.
    let keys: BTreeSet<_> = ids.iter().map(|id| id.key.clone()).collect();
    assert_eq!(keys.len(), 3);
}

#[test]
fn a_one_slot_list_scrolled_down_and_back_up_is_focus_moving_not_a_toggle() {
    let ids =
        observe(&[("A", None, None), ("B", Some(Down), None), ("A", Some(Up), None), ("B", Some(Down), None), ("C", Some(Down), None)]);
    assert!(ids.iter().all(|id| id.change == Change::Moved));
    assert!(ids.iter().all(|id| !id.key.starts_with("adjustable|")));
    let keys: BTreeSet<_> = ids.iter().map(|id| id.key.clone()).collect();
    assert_eq!(keys.len(), 3);
}

#[test]
fn a_label_round_trip_whose_range_stays_put_is_not_a_toggle() {
    let range = Some("current:0.0,min:0.0,max:100.0");
    let ids = observe(&[("A", None, range), ("B", Some(Down), range), ("A", Some(Up), range)]);
    assert_eq!(ids[2].change, Change::Moved);
    assert!(!ids[2].key.starts_with("adjustable|"));
}

#[test]
fn a_label_round_trip_whose_range_does_not_come_back_is_not_a_toggle() {
    let (l50, r50) = slider(50);
    let (l51, r51) = slider(51);
    let ids =
        observe(&[(&l50, None, Some(&r50)), (&l51, Some(Right), Some(&r51)), ("50%", Some(Left), Some("current:52.0,min:0.0,max:100.0"))]);
    assert_eq!(ids[2].change, Change::Moved);
}

#[test]
fn nothing_changed_reads_unchanged_and_no_focus_resets() {
    let mut identity = FocusIdentity::new();
    assert_eq!(identity.observe(&read("A", None), None).change, Change::Moved);
    assert_eq!(identity.observe(&read("A", None), Some(Down)).change, Change::Unchanged);
    let none = identity.observe(&FocusScreen::default(), Some(Down));
    assert_eq!((none.key.as_str(), none.change), ("", Change::Unchanged));
    assert_eq!(identity.observe(&read("A", None), None).change, Change::Moved);
}

/// A slider with a readout and a fixed title: the readout shows the value, the title stays.
fn readout_screen(value: u32, readout_width: i32) -> FocusScreen {
    let mut slider = A11yNode::new(Role::Slider);
    slider.identifier = Some("slider".into());
    slider.bounds = Some(Bounds { x: 40, y: 200, width: 1800, height: 80 });
    set_native(&mut slider, "class", "android.widget.SeekBar");
    // The slider's label is what it holds: a child announcing the value.
    let mut announce = A11yNode::new(Role::Text);
    announce.bounds = slider.bounds;
    set_native(&mut announce, "desc", &format!("Slider with value {value} percent"));
    slider.children.push(announce);
    let mut title = A11yNode::new(Role::Text);
    title.bounds = Some(Bounds { x: 64, y: 100, width: 300, height: 48 });
    set_native(&mut title, "text", "Volume");
    let mut readout = A11yNode::new(Role::Text);
    readout.identifier = Some("readout".into());
    readout.bounds = Some(Bounds { x: 64, y: 150, width: readout_width, height: 48 });
    set_native(&mut readout, "text", &format!("Value: {value}%"));
    FocusScreen { focused: Some(slider.clone()), elements: vec![title, readout, slider] }
}

#[test]
fn a_value_readout_growing_a_pixel_wider_with_its_digits_does_not_move_the_screen() {
    let mut identity = FocusIdentity::new();
    identity.observe(&readout_screen(50, 293), None);
    let after = identity.observe(&readout_screen(49, 294), Some(Down));
    assert_eq!(after.change, Change::AdjustedInPlace);
    assert!(after.key.starts_with("adjustable|"));
}

#[test]
fn a_readout_that_moves_with_the_value_is_the_screen_moving() {
    let mut identity = FocusIdentity::new();
    identity.observe(&readout_screen(50, 293), None);
    let mut moved = readout_screen(49, 293);
    shift(&mut moved.elements[1], 0, 24, 0, 0);
    assert_eq!(identity.observe(&moved, Some(Down)).change, Change::Moved);
}

/// Two rows in fixed slots; a press scrolls the list so each slot shows the next item.
fn rows(top: &str, bottom: &str) -> FocusScreen {
    let row = |label: &str, y: i32| {
        let mut n = A11yNode::new(Role::Text);
        n.identifier = Some("row".into());
        n.bounds = Some(Bounds { x: 0, y, width: 1000, height: 100 });
        set_native(&mut n, "text", label);
        n
    };
    let (focused, other) = (row(top, 0), row(bottom, 100));
    FocusScreen { focused: Some(focused.clone()), elements: vec![focused, other] }
}

#[test]
fn a_fixed_slot_recycler_row_whose_neighbors_shift_is_focus_moving() {
    let mut identity = FocusIdentity::new();
    identity.observe(&rows("A", "B"), None);
    let after = identity.observe(&rows("B", "C"), Some(Down));
    assert_eq!((after.change, after.replaces), (Change::Moved, None));
}

#[test]
fn a_label_stem_ignores_signed_and_localized_digits() {
    let stem = |label: &str| {
        let mut n = A11yNode::new(Role::Text);
        set_native(&mut n, "text", label);
        label_stem(&n)
    };
    assert_eq!(stem("Balance -1"), stem("Balance 1"));
    assert_eq!(stem("Volume 49.5%"), stem("Volume 50%"));
    assert_eq!(stem("Volume \u{0665}\u{0660}"), stem("Volume 3"));
    assert_ne!(stem("Brightness"), stem("Volume"));
}

#[test]
fn focus_key_includes_the_label_and_what_the_control_holds() {
    let mut row = A11yNode::new(Role::Group);
    row.identifier = Some("row".into());
    row.bounds = Some(Bounds { x: 1, y: 2, width: 3, height: 4 });
    let mut inner = A11yNode::new(Role::Text);
    set_native(&mut inner, "text", "Movies");
    row.children.push(inner);
    assert_eq!(focus_key(&row), "row|||1,2,4,6|Movies|");
    set_native(&mut row, "text", "Row");
    assert_eq!(focus_key(&row), "row|Row||1,2,4,6|Movies|");
}

mod captured_playground_slider {
    use super::*;

    #[test]
    fn a_one_pixel_settle_shift_still_detects_the_sliders_own_value_change() {
        let (before, after) = (screen(BEFORE), screen(AFTER));
        assert!(changed_own_range(&own_range_of(&before).unwrap(), &after));
    }

    #[test]
    fn a_one_pixel_settle_shift_without_a_value_change_is_not_an_adjustment() {
        let (before, mut after) = (screen(BEFORE), screen(AFTER));
        let range = native_str(before.focused.as_ref().unwrap(), "range").to_string();
        set_native(after.focused.as_mut().unwrap(), "range", &range);
        // The same-bounds child that carries the merged semantics keeps the old range too.
        for e in after.elements.iter_mut().filter(|e| !native_str(e, "range").is_empty() && resource_id(e) == "slider_control") {
            set_native(e, "range", &range);
        }
        assert!(!changed_own_range(&own_range_of(&before).unwrap(), &after));
    }

    #[test]
    fn a_value_change_at_another_box_is_another_node() {
        for (name, dx, dy, dw, dh) in [
            ("a whole row", 0, 96, 0, 0),
            ("a different width", 0, 0, 1, 0),
            ("a different height", 0, 0, 0, 1),
            ("three pixels horizontally", 3, 0, 0, 0),
            ("three pixels vertically", 0, 3, 0, 0),
        ] {
            let (before, mut after) = (screen(BEFORE), screen(AFTER));
            let moved = after.focused.as_mut().unwrap();
            // The capture shifted by one pixel; start from the before box.
            moved.bounds = before.focused.as_ref().unwrap().bounds;
            shift(moved, dx, dy, dw, dh);
            assert!(!changed_own_range(&own_range_of(&before).unwrap(), &after), "{name}");
        }
    }

    #[test]
    fn a_two_pixel_settle_shift_on_both_axes_still_detects_an_adjustment() {
        let (before, mut after) = (screen(BEFORE), screen(AFTER));
        let moved = after.focused.as_mut().unwrap();
        moved.bounds = before.focused.as_ref().unwrap().bounds;
        shift(moved, 2, -2, 0, 0);
        assert!(changed_own_range(&own_range_of(&before).unwrap(), &after));
    }

    #[test]
    fn a_settle_shift_with_a_different_property_is_another_node() {
        for (key, value) in [("resource-id", "another_slider"), ("class", "another.SeekBar"), ("desc", "Brightness 49 percent")] {
            let (before, mut after) = (screen(BEFORE), screen(AFTER));
            let node = after.focused.as_mut().unwrap();
            if key == "resource-id" {
                node.identifier = Some(value.into());
            } else {
                set_native(node, key, value);
            }
            assert!(!changed_own_range(&own_range_of(&before).unwrap(), &after), "{key}");
        }
    }

    #[test]
    fn the_whole_capture_reads_as_the_slider_adjusting_in_place_only_with_evidence() {
        // Every box on the capture shifted a pixel with the settle, so the screen around focus
        // did not stay put: the identity rule alone reads it as moving, and `changed_own_range`
        // is what tells the adjustment (the case above).
        let mut identity = FocusIdentity::new();
        identity.observe(&screen(BEFORE), None);
        assert_eq!(identity.observe(&screen(AFTER), Some(Down)).change, Change::Moved);
    }
}
