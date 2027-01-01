use serde_json::{Value, json};

use super::super::tests::{android, node};
use super::*;

fn text(key: &str, says: &str, at: [i32; 4]) -> Value {
    let mut n = node("android.widget.TextView", json!({"text": says}), at, vec![]);
    n["key"] = json!(key);
    n
}

/// Whether each of the screens moved from the one before, and how many texts tick in the end.
fn moves(screens: Vec<Vec<Value>>) -> (Vec<bool>, usize) {
    let mut still = Still::default();
    let moved = screens.into_iter().map(|kids| still.moved(&android(kids))).collect();
    (moved, still.ticking())
}

#[test]
fn a_text_that_ticks_is_ignored_from_its_third_change_on_however_wide_it_gets() {
    let at = |i: i32| vec![text("t", &format!("{i}"), [100 - i, 100, 200 + 2 * i, 80]), text("title", "Laps", [0, 0, 300, 80])];
    assert_eq!(moves((0..6).map(at).collect()), (vec![true, true, true, false, false, false], 1));
    // Two changes and an end aren't a tick.
    assert_eq!(moves([0, 1, 2, 2].map(at).into()), (vec![true, true, true, false], 1));
}

#[test]
fn a_text_that_changes_now_and_then_moves_the_screen() {
    let at = |i: i32| vec![text("t", &format!("{}", i / 4), [100, 100, 200, 80])];
    let (moved, ticking) = moves((0..13).map(at).collect());
    assert_eq!((moved.iter().filter(|m| **m).count(), ticking), (4, 0), "the first read and each of three changes: {moved:?}");
}

#[test]
fn a_node_that_moves_comes_or_goes_beside_a_tick_moves_the_screen() {
    let tick = |i: i32| text("t", &format!("{i}"), [100, 100, 200, 80]);
    let screen = |i: i32, more: Vec<Value>| [vec![tick(i)], more].concat();
    let row = |y: i32| vec![text("row", "Row", [0, y, 300, 80])];
    let steps = vec![
        screen(0, vec![]),
        screen(1, vec![]),
        screen(2, vec![]),
        screen(3, vec![]),
        screen(4, row(500)),
        screen(5, row(480)),
        screen(6, vec![]),
    ];
    assert_eq!(moves(steps).0, [true, true, true, false, true, true, true]);
    // The ticking text itself, scrolled.
    let scrolled = (0..5).map(|i| vec![text("t", &format!("{i}"), [100, 100 + 40 * i, 200, 80])]).collect();
    assert_eq!(moves(scrolled), (vec![true; 5], 0));
}

#[test]
fn a_window_whose_elements_could_not_be_read_moves_nothing() {
    let one = android(vec![text("row", "Row", [0, 0, 300, 80])]);
    let mut two = one.clone();
    let mut unread = two.windows[0].clone();
    (unread.id, unread.root) = (7, None);
    two.windows.insert(0, unread);
    let mut still = Still::default();
    assert_eq!([&one, &two, &one].map(|f| still.moved(f)), [true, false, false]);
}
