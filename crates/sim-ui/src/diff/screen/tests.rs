#![allow(clippy::unwrap_used)]

use serde_json::{Value, json};

use super::*;

const API36: &str = include_str!("../../../../sim-core/testdata/observe/android-settings-api36.json");
const IOS: &str = include_str!("../../../../sim-core/testdata/observe/ios-settings-26.5.json");
const IOS_SEARCH: &str = include_str!("../../../../sim-core/testdata/observe/ios-settings-26.5-search.json");

fn load(s: &str) -> Value {
    serde_json::from_str(s).unwrap()
}

fn frame(v: &Value) -> ObserveFrame {
    ObserveFrame::from_value(v).unwrap()
}

fn nodes_mut(n: &mut Value, f: &mut impl FnMut(&mut Value)) {
    f(n);
    if let Some(cs) = n["children"].as_array_mut() {
        for c in cs {
            nodes_mut(c, f);
        }
    }
}

fn run(a: &Value, b: &Value) -> ScreenDiff {
    screen(&frame(a), &frame(b), &Options::default())
}

/// The recycler view's rows, to scroll them.
fn rows(n: &mut Value) -> Option<&mut Vec<Value>> {
    if n["identifier"] == "com.android.settings:id/recycler_view" {
        return n["children"].as_array_mut();
    }
    n["children"].as_array_mut()?.iter_mut().find_map(rows)
}

/// Android settings after a scroll: the first row is gone and the rest read other data.
fn android_scrolled() -> Value {
    let mut v = load(API36);
    rows(&mut v["windows"][0]["root"]).unwrap().remove(0);
    nodes_mut(&mut v["windows"][0]["root"], &mut |n| {
        if n["role"] == "text" {
            n["label"] = json!("Other row");
        }
        if let Some(b) = n["bounds"].as_object_mut() {
            b["y"] = json!(b["y"].as_i64().unwrap() - 90);
        }
    });
    v
}

/// A modal dialog over the app: its own focused window with one button.
fn with_dialog(mut v: Value) -> Value {
    let mut dialog = v["windows"][0].clone();
    dialog["kind"] = json!("dialog");
    dialog["id"] = json!(99);
    dialog["layer"] = json!(dialog["layer"].as_i64().unwrap() + 1);
    dialog["focused"] = json!(true);
    dialog["title"] = json!(null);
    let mut ok = dialog["root"].clone();
    ok["role"] = json!("button");
    ok["label"] = json!("OK");
    ok["identifier"] = json!("alert.ok");
    ok["native"] = json!({});
    ok["children"] = json!([]);
    dialog["root"] = ok;
    v["windows"][0]["focused"] = json!(false);
    v["windows"].as_array_mut().unwrap().push(dialog);
    v
}

#[test]
fn a_frame_is_the_same_screen_as_itself() {
    for s in [API36, IOS, IOS_SEARCH] {
        let v = load(s);
        let d = run(&v, &v);
        assert!(d.same, "{d:?}");
        assert_eq!(d.score, 1.0);
        assert!(d.reasons.is_empty());
    }
}

#[test]
fn the_same_screen_scrolled_is_the_same_screen() {
    let d = run(&load(API36), &android_scrolled());
    assert!(d.same, "{d:?}");
    assert!(d.score > 0.9, "{d:?}");
}

#[test]
fn ios_with_a_row_scrolled_away_is_the_same_screen() {
    let mut v = load(IOS);
    nodes_mut(&mut v["windows"][0]["root"], &mut |n| {
        if let Some(cs) = n["children"].as_array_mut() {
            cs.retain(|c| {
                c["identifier"] != "com.apple.settings.accessibility"
                    && c["children"].as_array().is_none_or(|k| k.is_empty() || k[0]["identifier"] != "com.apple.settings.accessibility")
            });
        }
    });
    let d = run(&load(IOS), &v);
    assert!(d.same, "{d:?}");
}

#[test]
fn a_dialog_over_the_screen_is_a_different_screen() {
    for s in [API36, IOS] {
        let base = load(s);
        let d = run(&base, &with_dialog(base.clone()));
        assert!(!d.same, "{d:?}");
        assert!(d.score < DEFAULT_THRESHOLD, "{d:?}");
        assert!(d.reasons.iter().any(|r| r.contains("window opened: dialog")), "{d:?}");
        assert!(d.reasons.iter().any(|r| r.contains("focused window differs")), "{d:?}");
        // And the other way round: the dialog closing.
        let back = run(&with_dialog(base.clone()), &base);
        assert!(!back.same && back.reasons.iter().any(|r| r.contains("window closed: dialog")), "{back:?}");
    }
}

#[test]
fn android_settings_against_ios_settings_are_different_screens() {
    let d = run(&load(API36), &load(IOS));
    assert!(!d.same);
    assert_eq!(d.score, 0.0);
    assert_eq!(d.reasons, ["platform differs: android against ios"]);
}

#[test]
fn another_activity_in_the_same_app_is_a_different_screen_even_with_the_same_controls() {
    let mut other = load(API36);
    other["windows"][0]["title"] = json!("Network & internet");
    let d = run(&load(API36), &other);
    assert!(!d.same, "{d:?}");
    assert!(d.score >= DEFAULT_THRESHOLD, "only the name differs: {d:?}");
    assert_eq!(d.reasons, ["screen differs: Settings against Network & internet"]);
}

#[test]
fn an_ios_view_controller_names_the_screen() {
    let mut a = load(IOS);
    nodes_mut(&mut a["windows"][0]["root"], &mut |n| {
        n["native"]["view_controller"] = json!("PSListController");
    });
    let mut b = a.clone();
    nodes_mut(&mut b["windows"][0]["root"], &mut |n| {
        n["native"]["view_controller"] = json!("PSGeneralController");
    });
    assert!(run(&a, &a).same);
    let d = run(&a, &b);
    assert!(!d.same && d.reasons[0].contains("PSListController against PSGeneralController"), "{d:?}");
}

/// The search frame with the keyboard window holding focus and the app's window not.
fn keyboard_focused(mut v: Value) -> Value {
    for w in v["windows"].as_array_mut().unwrap() {
        w["focused"] = json!(w["kind"] == "keyboard");
    }
    v
}

#[test]
fn the_keyboard_taking_focus_does_not_change_the_screen() {
    let search = load(IOS_SEARCH);
    assert!(search["windows"].as_array().unwrap().iter().any(|w| w["kind"] == "keyboard"));
    for typing in [search.clone(), keyboard_focused(search.clone())] {
        let d = run(&load(IOS), &typing);
        assert!(d.same, "{d:?}");
        assert!(d.reasons.is_empty(), "{d:?}");
        assert!(run(&typing, &load(IOS)).same);
    }
}

#[test]
fn a_system_window_taking_focus_does_not_change_the_screen() {
    let mut v = load(API36);
    let mut bar = v["windows"][0].clone();
    bar["kind"] = json!("system");
    bar["id"] = json!(50);
    bar["app"] = json!("com.android.systemui");
    bar["focused"] = json!(true);
    v["windows"][0]["focused"] = json!(false);
    v["windows"].as_array_mut().unwrap().push(bar);
    let d = run(&load(API36), &v);
    assert!(d.same, "{d:?}");
}

#[test]
fn android_activities_that_share_a_title_are_told_apart_by_their_controls_only() {
    // Observe gives Android no activity, so the title is all the context there is.
    let a = load(API36);
    let mut same_controls = a.clone();
    same_controls["windows"][0]["hash"] = json!("another");
    assert!(run(&a, &same_controls).same);
    let mut other = a.clone();
    nodes_mut(&mut other["windows"][0]["root"], &mut |n| {
        if n["identifier"] == "com.android.settings:id/search_action_bar" {
            n["identifier"] = json!("com.android.settings:id/other_bar");
        }
        if n["identifier"] == "com.android.settings:id/recycler_view" {
            n["children"] = json!([]);
        }
    });
    let d = run(&a, &other);
    assert!(!d.same, "{d:?}");
    assert!(d.reasons.iter().any(|r| r.contains("interactive elements differ")), "{d:?}");
}

#[test]
fn text_is_ignored_unless_asked_for() {
    let mut other = load(IOS);
    nodes_mut(&mut other["windows"][0]["root"], &mut |n| {
        if n["role"] == "button" || n["role"] == "heading" {
            n["label"] = json!(format!("{}!", n["label"].as_str().unwrap_or("")));
        }
    });
    let ignored = run(&load(IOS), &other);
    assert!(ignored.same);
    assert_eq!(ignored.score, 1.0);
    let kept = screen(&frame(&load(IOS)), &frame(&other), &Options { keep_text: true, ..Options::default() });
    assert!(!kept.same, "{kept:?}");
    assert!(kept.score < ignored.score);
}

#[test]
fn a_stricter_threshold_turns_a_partial_match_into_a_different_screen() {
    let mut v = load(IOS);
    nodes_mut(&mut v["windows"][0]["root"], &mut |n| {
        if let Some(cs) = n["children"].as_array_mut() {
            cs.retain(|c| {
                c["identifier"] != "com.apple.settings.accessibility"
                    && c["children"].as_array().is_none_or(|k| k.is_empty() || k[0]["identifier"] != "com.apple.settings.accessibility")
            });
        }
    });
    let loose = run(&load(IOS), &v);
    assert!(loose.same && loose.score < 1.0, "{loose:?}");
    let strict = screen(&frame(&load(IOS)), &frame(&v), &Options { threshold: 0.999, ..Options::default() });
    assert!(!strict.same, "{strict:?}");
    assert_eq!(strict.reasons, ["interactive elements differ: 0 new, 1 gone, 4 in common"]);
}

#[test]
fn two_frames_with_no_windows_are_the_same() {
    let mut v = load(API36);
    v["windows"] = json!([]);
    let d = run(&v, &v);
    assert!(d.same);
    assert_eq!(d.score, 1.0);
}

#[test]
fn the_result_serializes_with_the_documented_keys() {
    let v = load(API36);
    let j = serde_json::to_value(run(&v, &with_dialog(v.clone()))).unwrap();
    assert_eq!(j["same"], false);
    assert!(j["score"].is_number() && j["reasons"].is_array());
}
