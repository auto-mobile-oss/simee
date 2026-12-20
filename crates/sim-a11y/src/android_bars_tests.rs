use super::*;
use crate::wire::{CutoutInfo, EdgeInsets, SystemBarsInsets, SystemChrome};

/// AutoMobile's #10086 device run (1080x2400, a 136 px status bar, a 63 px bottom bar) and its
/// #18901 one (a 128 px status bar): `tappable` is the bar's height on three-button navigation and
/// 0 on gesture navigation.
const HEIGHT: i32 = 2400;

fn insets(top: i32, bottom: i32, tappable_bottom: i32) -> DisplayInsets {
    let edges = |top, bottom| EdgeInsets { top, bottom, left: 0, right: 0 };
    DisplayInsets {
        source: "window-manager-dump".into(),
        units: "physical-pixels".into(),
        system_bars: SystemBarsInsets { visible: edges(top, bottom), stable: edges(136, 63) },
        display_cutout: EdgeInsets::default(),
        display_cutout_info: CutoutInfo { classification: "none".into(), bounds: None },
        system_gestures: EdgeInsets::default(),
        mandatory_system_gestures: EdgeInsets::default(),
        tappable_element: edges(top, tappable_bottom),
        system_chrome: SystemChrome { visibility: "visible".into(), status_bar: "visible".into(), navigation_bar: "visible".into() },
    }
}

fn gesture() -> DisplayInsets {
    insets(136, 63, 0)
}

fn three_button() -> DisplayInsets {
    insets(136, 63, 63)
}

fn boxed(left: i32, top: i32, right: i32, bottom: i32) -> Bounds {
    Bounds::from_corners(left, top, right, bottom)
}

#[test]
fn a_control_wholly_in_the_status_bar_is_refused_and_the_bar_named() {
    assert_eq!(resolve(&gesture(), HEIGHT, boxed(330, 24, 410, 64), (370, 44)), Decision::Refuse(Bar::Status));
}

#[test]
fn a_control_wholly_in_a_three_button_bar_is_refused_and_a_gesture_bar_lets_it_through() {
    let under = boxed(621, 2340, 701, 2390);
    assert_eq!(resolve(&three_button(), HEIGHT, under, (661, 2365)), Decision::Refuse(Bar::Navigation));
    assert_eq!(resolve(&gesture(), HEIGHT, under, (661, 2365)), Decision::Proceed((661, 2365)), "the thin bar takes no touch");
}

#[test]
fn the_strip_above_the_navigation_bar_is_reachable_and_the_first_bar_row_is_not() {
    let reach = resolve(&three_button(), HEIGHT, boxed(578, 2336, 658, 2337), (618, 2336));
    assert_eq!(reach, Decision::Proceed((618, 2336)));
    let first = resolve(&three_button(), HEIGHT, boxed(578, 2337, 658, 2338), (618, 2337));
    assert_eq!(first, Decision::Refuse(Bar::Navigation));
}

#[test]
fn a_point_clear_of_the_bars_is_untouched() {
    assert_eq!(resolve(&three_button(), HEIGHT, boxed(460, 1150, 540, 1250), (500, 1200)), Decision::Proceed((500, 1200)));
    // The status bar's own last row is the first clear one.
    assert_eq!(resolve(&three_button(), HEIGHT, boxed(460, 136, 540, 200), (500, 136)), Decision::Proceed((500, 136)));
}

#[test]
fn a_control_straddling_a_bar_is_tapped_in_the_part_the_bar_leaves() {
    assert_eq!(resolve(&gesture(), HEIGHT, boxed(460, 100, 540, 200), (500, 100)), Decision::Proceed((500, 168)));
    assert_eq!(resolve(&gesture(), HEIGHT, boxed(460, 2300, 540, 2400), (500, 2350)), Decision::Proceed((500, 2318)));
    // The row the #10156 run reported, on either navigation mode.
    for mode in [gesture(), three_button()] {
        assert_eq!(resolve(&mode, HEIGHT, boxed(621, 2287, 701, 2400), (661, 2343)), Decision::Proceed((661, 2312)));
    }
}

#[test]
fn the_saved_prototype_button_under_a_128_px_status_bar_moves_below_it_and_is_refused_under_a_taller_one() {
    let button = boxed(0, 64, 236, 190);
    assert_eq!(resolve(&insets(128, 63, 0), HEIGHT, button, (118, 127)), Decision::Proceed((118, 159)));
    assert_eq!(resolve(&insets(200, 63, 0), HEIGHT, button, (118, 127)), Decision::Refuse(Bar::Status));
}

#[test]
fn hidden_bars_count_for_nothing() {
    let hidden = insets(0, 0, 0);
    assert_eq!(resolve(&hidden, HEIGHT, boxed(578, 2340, 658, 2380), (618, 2356)), Decision::Proceed((618, 2356)));
    assert_eq!(resolve(&hidden, HEIGHT, boxed(330, 24, 410, 64), (370, 44)), Decision::Proceed((370, 44)));
    assert_eq!(resolve(&three_button(), 0, boxed(0, 0, 1, 1), (0, 0)), Decision::Proceed((0, 0)), "no height, no band");
}
