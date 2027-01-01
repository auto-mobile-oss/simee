#![allow(clippy::unwrap_used)]

use sim_core::scratch::Scratch;

use super::super::shot_options;
use super::super::testing::{Fake, GRAY, for_each_node, screen_image, small_frame};
use super::*;

const PANEL: &str = "com.android.settings:id/recycler_view";

/// A device showing the fixture screen with the button at `button_x`, in the light theme.
fn device(button_x: u32) -> Fake {
    let mut frame = small_frame();
    frame["displays"][0]["width"] = json!(64);
    frame["displays"][0]["height"] = json!(64);
    // One element's text, where the button is drawn.
    let mut left = 1;
    for_each_node(&mut frame["windows"][0]["root"], &mut |n| {
        n["value"] = Value::Null;
        let label = n["identifier"] == PANEL && std::mem::take(&mut left) == 1;
        n["label"] = if label { json!(format!("at {button_x}")) } else { Value::Null };
    });
    Fake { shot: Some(screen_image(128, button_x, GRAY)), frame: Some(frame), look: (Some(1.0), Some("light".into())), ..Fake::default() }
}

struct Rig {
    store: Store,
    _dir: Scratch,
}

impl Rig {
    fn new() -> Rig {
        let dir = Scratch::new("simee-compare-baseline");
        Rig { store: Store::at(dir.join("baselines")), _dir: dir }
    }

    fn call(&self, on: &mut Fake, p: Value) -> Result<Value, String> {
        let mut p = p;
        p["baseline"] = json!("home");
        compare_in(&self.store, on, &p, &shot_options(&p)?)
    }
}

#[test]
fn a_recorded_screen_matches_itself_and_a_changed_one_is_drawn() {
    let rig = Rig::new();
    let none = rig.call(&mut device(4), json!({})).unwrap_err();
    assert!(none.contains("no baseline `home`") && none.contains("record_if_missing"), "{none}");

    let made = rig.call(&mut device(4), json!({"mode": "record_if_missing"})).unwrap();
    assert_eq!((&made["same"], &made["recorded"]), (&json!(true), &json!(true)), "{made}");
    assert_eq!(made["profile"]["theme"], "light");
    let same = rig.call(&mut device(4), json!({"mode": "record_if_missing"})).unwrap();
    assert_eq!((&same["same"], &same["recorded"], &same["diff_path"]), (&json!(true), &json!(false), &Value::Null), "{same}");
    assert_eq!(same["text_changes"], json!([]));

    // The button moved, and the text with it.
    let moved = rig.call(&mut device(24), json!({})).unwrap();
    assert_eq!(moved["same"], false, "{moved}");
    assert_eq!((&moved["text_changes"][0]["kind"], &moved["text_changes"][0]["was"]), (&json!("changed"), &json!("at 4")), "{moved}");
    let picture = std::path::PathBuf::from(moved["diff_path"].as_str().unwrap());
    let drawn = sim_core::frame::decode_png(&std::fs::read(&picture).unwrap()).unwrap();
    assert!(drawn.rgba.as_chunks::<4>().0.iter().any(|p| p[..3] == [220, 0, 0]), "the change is red");
    // Comparing the right screen again takes the stale picture away.
    rig.call(&mut device(4), json!({})).unwrap();
    assert!(!picture.exists());

    // `record` replaces it.
    rig.call(&mut device(24), json!({"mode": "record"})).unwrap();
    assert_eq!(rig.call(&mut device(24), json!({})).unwrap()["same"], true);
}

#[test]
fn a_target_limits_the_comparison_to_one_element() {
    let rig = Rig::new();
    let made = rig.call(&mut device(4), json!({"mode": "record", "target": PANEL})).unwrap();
    assert_eq!(made["target"], json!({"x": 44, "y": 44, "width": 16, "height": 16}));
    // The button beside the panel moves: the panel is the same.
    let beside = rig.call(&mut device(24), json!({"target": PANEL})).unwrap();
    assert_eq!((&beside["same"], &beside["width"]), (&json!(true), &json!(16)), "{beside}");
    // The panel itself turns blue: the region is in the panel's pixels and named by its node.
    let mut blue = device(4);
    blue.shot = Some(screen_image(128, 4, [30, 100, 220, 255]));
    let r = rig.call(&mut blue, json!({"target": {"x": 44, "y": 44, "width": 16, "height": 16}})).unwrap();
    assert_eq!(r["same"], false, "{r}");
    assert_eq!((&r["regions"][0]["rect"]["x"], &r["regions"][0]["node"]["identifier"]), (&json!(0), &json!(PANEL)), "{r}");
    // Masked by name, nothing is left to compare.
    let e = rig.call(&mut blue, json!({"target": PANEL, "mask_nodes": [PANEL]})).unwrap_err();
    assert!(e.contains("nothing was compared"), "{e}");
    // `pixel_ratio` is the most that may differ.
    assert_eq!(rig.call(&mut blue, json!({"target": PANEL, "pixel_ratio": 1})).unwrap()["same"], true);

    let whole = rig.call(&mut device(4), json!({})).unwrap_err();
    assert!(whole.contains("changed size"), "{whole}");
    for (target, why) in [
        (json!("nope"), "no element `nope`"),
        (json!({"x": 99, "y": 0, "width": 5, "height": 5}), "off the screen"),
        (json!(3), "`target` is"),
    ] {
        let e = rig.call(&mut device(4), json!({"target": target})).unwrap_err();
        assert!(e.contains(why), "{e}");
    }
}

#[test]
fn another_kind_of_screen_has_its_own_baseline() {
    let rig = Rig::new();
    rig.call(&mut device(4), json!({"mode": "record"})).unwrap();
    let dark = || Fake { look: (Some(1.0), Some("dark".into())), ..device(4) };
    let e = rig.call(&mut dark(), json!({})).unwrap_err();
    assert!(e.contains("another kind of screen") && e.contains("theme light, not dark"), "{e}");
    assert_eq!(rig.call(&mut dark(), json!({"mode": "record_if_missing"})).unwrap()["recorded"], true);
    assert_eq!(rig.call(&mut device(4), json!({})).unwrap()["recorded"], false, "the light one is still there");
}

#[test]
fn what_cannot_be_right_is_refused_before_the_device_is_asked() {
    let rig = Rig::new();
    for (p, why) in [
        (json!({"mode": "keep"}), "unknown mode"),
        (json!({"a": "device"}), "`a` doesn't go"),
        (json!({"b": "/tmp/x.png"}), "the live screen"),
        (json!({"pixel_ratio": 2}), "pixel_ratio"),
    ] {
        let mut fake = device(4);
        let e = rig.call(&mut fake, p).unwrap_err();
        assert!(e.contains(why), "{e}");
        assert!(fake.asked.is_empty());
    }
    let mut fake = device(4);
    let p = json!({"baseline": "../home"});
    assert!(compare_in(&rig.store, &mut fake, &p, &shot_options(&p).unwrap()).is_err());
    assert!(fake.asked.is_empty());
    // A turn between the two reads can't be compared.
    let mut turned = device(4);
    turned.frame.as_mut().unwrap()["displays"][0]["width"] = json!(32);
    assert!(rig.call(&mut turned, json!({"mode": "record"})).unwrap_err().contains("try again"));
    let alone = super::super::run(&mut device(4), "screenshot_compare", &json!({"a": "device", "b": "device", "mode": "record"}));
    assert!(alone.unwrap_err().contains("goes with `baseline`"));
    assert!(records(&json!({"mode": "record"})) && !records(&json!({"mode": "compare"})) && !records(&json!({})));
}

#[test]
fn masks_over_all_of_it_are_refused_not_the_same() {
    let rig = Rig::new();
    rig.call(&mut device(4), json!({"mode": "record"})).unwrap();
    let e = rig.call(&mut device(30), json!({"mask": [{"x": 0, "y": 0, "width": 64, "height": 64}]})).unwrap_err();
    assert!(e.contains("nothing was compared"), "{e}");
}
