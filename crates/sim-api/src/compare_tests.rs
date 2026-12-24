#![allow(clippy::unwrap_used)]

use std::path::{Path, PathBuf};

use sim_core::frame::encode_png;
use sim_core::scratch::Scratch;

use super::*;

const API36: &str = include_str!("../../sim-core/testdata/observe/android-settings-api36.json");

/// Answers from fixed frames and says what was asked.
#[derive(Default)]
pub(super) struct Fake {
    pub(super) shot: Option<Frame>,
    pub(super) frame: Option<Value>,
    pub(super) asked: Vec<(&'static str, Option<String>)>,
    pub(super) look: (Option<f64>, Option<String>),
}

impl Capture for Fake {
    fn shot(&mut self, device: Option<&str>) -> Result<Frame, String> {
        self.asked.push(("screenshot", device.map(str::to_owned)));
        self.shot.clone().ok_or_else(|| "no device".to_owned())
    }

    fn observe(&mut self, device: Option<&str>) -> Result<ObserveFrame, String> {
        self.asked.push(("observe", device.map(str::to_owned)));
        ObserveFrame::from_value(self.frame.as_ref().ok_or("no device")?)
    }

    fn look(&mut self, _: Option<&str>) -> (Option<f64>, Option<String>) {
        self.look.clone()
    }
}

fn call(method: &str, p: Value) -> Result<Value, String> {
    run(&mut Fake::default(), method, &p)
}

// The fixture images: 64x64, a glyph-like edge, text-like stripes, a blue button and a gray panel.

const WHITE: [u8; 4] = [255, 255, 255, 255];
const BLACK: [u8; 4] = [0, 0, 0, 255];
const BLUE: [u8; 4] = [30, 100, 220, 255];
pub(super) const GRAY: [u8; 4] = [120, 120, 120, 255];

fn fill(f: &mut Frame, x: u32, y: u32, w: u32, h: u32, c: [u8; 4]) {
    for yy in y..y + h {
        for xx in x..x + w {
            let i = ((yy * f.width + xx) * 4) as usize;
            f.rgba[i..i + 4].copy_from_slice(&c);
        }
    }
}

/// The screen: `edge` is the gray of every third row's anti-aliased glyph edge, `button_x` where the
/// button is, `panel` the panel's color.
pub(super) fn screen_image(edge: u8, button_x: u32, panel: [u8; 4]) -> Frame {
    let mut f = Frame { width: 64, height: 64, rgba: WHITE.iter().copied().cycle().take(64 * 64 * 4).collect() };
    for y in 0..24 {
        fill(&mut f, 0, y, 8 + y / 3, 1, BLACK);
        let shade = if y % 3 == 0 { edge } else { 128 };
        fill(&mut f, 8 + y / 3, y, 1, 1, [shade, shade, shade, 255]);
    }
    for y in (28..36).step_by(4) {
        fill(&mut f, 0, y, 64, 2, BLACK);
    }
    fill(&mut f, button_x, 44, 16, 12, BLUE);
    fill(&mut f, 44, 44, 16, 16, panel);
    f
}

/// Each fixture file and the image it holds.
fn fixtures() -> Vec<(&'static str, Frame)> {
    vec![
        ("screen.png", screen_image(128, 4, GRAY)),
        ("font_shift.png", screen_image(150, 4, GRAY)),
        ("moved_button.png", screen_image(128, 24, GRAY)),
        ("hue_shift.png", screen_image(128, 4, [150, 105, 120, 255])),
    ]
}

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/compare")
}

fn fixture(name: &str) -> String {
    fixture_dir().join(name).display().to_string()
}

/// The files under `tests/fixtures/compare` are what `fixtures` builds (`SIMEE_BLESS=1` rewrites them).
#[test]
fn the_fixture_pngs_are_current() {
    for (name, want) in fixtures() {
        let path = fixture_dir().join(name);
        if std::env::var_os("SIMEE_BLESS").is_some() {
            std::fs::create_dir_all(fixture_dir()).unwrap();
            std::fs::write(&path, encode_png(&want).unwrap()).unwrap();
        }
        let have = decode_png(&std::fs::read(&path).unwrap_or_else(|e| panic!("{name}: {e}: run with SIMEE_BLESS=1"))).unwrap();
        assert_eq!(have, want, "{name} is stale: run with SIMEE_BLESS=1");
    }
}

fn regions(out: &Value) -> &Vec<Value> {
    out["regions"].as_array().unwrap()
}

#[test]
fn identical_images_score_one_and_have_no_regions() {
    let out = call("screenshot_compare", json!({"a": fixture("screen.png"), "b": fixture("screen.png")})).unwrap();
    assert_eq!(out["same"], true);
    assert_eq!(out["score"], 1.0);
    assert_eq!(out["changed_pct"], 0.0);
    assert!(regions(&out).is_empty());
    assert_eq!((out["metric"].as_str(), out["width"].as_u64(), out["height"].as_u64()), (Some("pixel"), Some(64), Some(64)));
    assert_eq!(out["a"], fixture("screen.png"));
}

#[test]
fn an_anti_aliased_font_shift_reads_as_noise() {
    for metric in ["pixel", "delta_e"] {
        let out =
            call("screenshot_compare", json!({"a": fixture("screen.png"), "b": fixture("font_shift.png"), "metric": metric})).unwrap();
        assert_eq!(out["same"], true, "{metric}: {out}");
        assert!(regions(&out).iter().all(|r| r["kind"] == "noise"), "{metric}: {out}");
        assert_eq!(out["score"], 1.0, "{metric}");
    }
}

#[test]
fn a_moved_button_is_content_where_it_was_and_where_it_is_and_one_region_with_a_wider_gap() {
    let ask = |extra: Value| {
        let mut p = json!({"a": fixture("screen.png"), "b": fixture("moved_button.png")});
        p.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        call("screenshot_compare", p).unwrap()
    };
    // The button's old and new places are 4 pixels apart: two regions at the default gap.
    let out = ask(json!({}));
    assert_eq!(out["same"], false);
    let boxes: Vec<_> = regions(&out).iter().map(|r| (r["kind"].clone(), r["rect"].clone())).collect();
    assert_eq!(
        boxes,
        [
            (json!("content"), json!({"x": 4, "y": 44, "width": 16, "height": 12})),
            (json!("content"), json!({"x": 24, "y": 44, "width": 16, "height": 12})),
        ],
        "{out}"
    );
    assert!(regions(&out).iter().all(|r| r["ssim"].as_f64().unwrap() < 0.95), "{out}");
    assert!(out["score"].as_f64().unwrap() < 1.0);
    assert_eq!(out["changed_pct"], 9.375);
    // A gap that spans them is one region around the move.
    let merged = ask(json!({"gap": 8}));
    assert_eq!(regions(&merged).len(), 1, "{merged}");
    assert_eq!(regions(&merged)[0]["kind"], "content");
    assert_eq!(regions(&merged)[0]["rect"], json!({"x": 4, "y": 44, "width": 36, "height": 12}));
    assert_eq!(merged["same"], false);
}

#[test]
fn a_pure_hue_change_is_caught_by_delta_e_but_not_pixel() {
    let ask = |metric: Option<&str>| {
        let mut p = json!({"a": fixture("screen.png"), "b": fixture("hue_shift.png")});
        if let Some(m) = metric {
            p["metric"] = m.into();
        }
        call("screenshot_compare", p).unwrap()
    };
    for pixel in [ask(None), ask(Some("pixel"))] {
        assert_eq!((pixel["same"].clone(), pixel["score"].clone()), (json!(true), json!(1.0)), "{pixel}");
        assert!(regions(&pixel).is_empty());
    }
    let de = ask(Some("delta_e"));
    assert_eq!((de["same"].clone(), de["metric"].clone()), (json!(false), json!("delta_e")), "{de}");
    assert_eq!(regions(&de).len(), 1, "{de}");
    assert_eq!(regions(&de)[0]["kind"], "content");
    assert_eq!(regions(&de)[0]["rect"], json!({"x": 44, "y": 44, "width": 16, "height": 16}));
    assert_eq!(de["differing"], 256);
    // A looser step takes the same change for the same color.
    let loose =
        call("screenshot_compare", json!({"a": fixture("screen.png"), "b": fixture("hue_shift.png"), "metric": "delta_e", "delta_e": 60}))
            .unwrap();
    assert_eq!(loose["same"], true, "{loose}");
}

#[test]
fn a_mask_blanks_a_rectangle_in_both_images() {
    let masked = call(
        "screenshot_compare",
        json!({"a": fixture("screen.png"), "b": fixture("moved_button.png"), "mask": [{"x": 0, "y": 40, "width": 44, "height": 24}]}),
    )
    .unwrap();
    assert_eq!(masked["same"], true, "{masked}");
    assert_eq!(masked["masks"], json!([{"x": 0, "y": 40, "width": 44, "height": 24}]));
    assert_eq!(masked["compared"], 64 * 64 - 44 * 24);
}

#[test]
fn a_source_is_a_path_inline_data_or_a_device() {
    let dir = Scratch::new("compare-sources");
    let png = encode_png(&screen_image(128, 4, GRAY)).unwrap();
    let b64 = base64::engine::general_purpose::STANDARD.encode(&png);
    let out = call("screenshot_compare", json!({"a": format!("data:image/png;base64,{b64}"), "b": format!("base64:{b64}")})).unwrap();
    assert_eq!((out["same"].clone(), out["a"].clone(), out["b"].clone()), (json!(true), json!("inline"), json!("inline")), "{out}");

    let mut fake = Fake { shot: Some(screen_image(128, 24, GRAY)), ..Fake::default() };
    let p = json!({"a": fixture("screen.png"), "b": "device", "device": "Pixel_9"});
    let out = run(&mut fake, "screenshot_compare", &p).unwrap();
    assert_eq!((out["same"].clone(), out["b"].clone()), (json!(false), json!("device")), "{out}");
    // Two captures: each side of `device:<query>` asks its own device.
    let p = json!({"a": "device:one", "b": "device:two"});
    let out = run(&mut fake, "screenshot_compare", &p).unwrap();
    assert_eq!(out["same"], true);
    assert_eq!(
        fake.asked,
        [("screenshot", None), ("screenshot", Some("one".to_owned())), ("screenshot", Some("two".to_owned()))],
        "the call's own `device` is the fallback the real capture applies"
    );
    drop(dir);
}

#[test]
fn bad_input_is_refused_before_any_capture() {
    let mut fake = Fake { shot: Some(screen_image(128, 4, GRAY)), ..Fake::default() };
    let both = |extra: Value| {
        let mut p = json!({"a": "device", "b": "device"});
        p.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        p
    };
    for (extra, why) in [
        (json!({"metric": "lab"}), "unknown metric"),
        (json!({"threshold": 2}), "0 to 1"),
        (json!({"threshold": "high"}), "must be a number"),
        (json!({"delta_e": -1}), "`delta_e`"),
        (json!({"gap": 33}), "`gap`"),
        (json!({"gap": 1.5}), "whole number"),
        (json!({"mask": [{"x": 1}]}), "`mask`"),
        (json!({"mask_nodes": ["x"]}), "give that frame as `frame`"),
        (json!({"system_masks": "yes"}), "system_masks"),
    ] {
        let e = run(&mut fake, "screenshot_compare", &both(extra.clone())).expect_err(&extra.to_string());
        assert!(e.contains(why), "{extra}: {e}");
    }
    assert!(run(&mut fake, "screenshot_compare", &json!({"a": "device"})).expect_err("b").contains("`b`"));
    assert!(fake.asked.is_empty(), "{:?}", fake.asked);
}

#[test]
fn images_of_different_sizes_say_how_to_scale_them() {
    let dir = Scratch::new("compare-size");
    let small = dir.join("small.png");
    std::fs::write(&small, encode_png(&Frame { width: 8, height: 8, rgba: vec![255; 8 * 8 * 4] }).unwrap()).unwrap();
    let e = call("screenshot_compare", json!({"a": fixture("screen.png"), "b": small.display().to_string()})).expect_err("sizes");
    assert!(e.contains("64x64 against 8x8") && e.contains("`scale`"), "{e}");
    let e = call("screenshot_compare", json!({"a": fixture("screen.png"), "b": "/nonexistent/x.png"})).expect_err("missing");
    assert!(e.contains("/nonexistent/x.png"), "{e}");
    let junk = dir.join("junk.png");
    std::fs::write(&junk, b"not a png").unwrap();
    let e = call("screenshot_compare", json!({"a": junk.display().to_string(), "b": fixture("screen.png")})).expect_err("junk");
    assert!(e.starts_with("`a`:"), "{e}");
    let e = call("screenshot_compare", json!({"a": "base64:!!", "b": fixture("screen.png")})).expect_err("base64");
    assert!(e.contains("not base64"), "{e}");
}

// An observe frame at the size of the fixture images: a status bar over the glyph block and a node
// where the panel is.
pub(super) fn small_frame() -> Value {
    let mut v: Value = serde_json::from_str(API36).unwrap();
    let mut bar = v["windows"][0].clone();
    bar["kind"] = json!("status_bar");
    bar["id"] = json!(90);
    bar["focused"] = json!(false);
    bar["bounds"] = json!({"x": 0, "y": 0, "width": 64, "height": 26});
    bar["root"] = Value::Null;
    v["windows"][0]["bounds"] = json!({"x": 0, "y": 0, "width": 64, "height": 64});
    // Only the root is on screen, and the panel is the list: the deepest node that holds the panel.
    for_each_node(&mut v["windows"][0]["root"], &mut |n| {
        n["bounds"] = json!({"x": -100, "y": -100, "width": 1, "height": 1});
    });
    v["windows"][0]["root"]["bounds"] = json!({"x": 0, "y": 0, "width": 64, "height": 64});
    for_each_node(&mut v["windows"][0]["root"], &mut |n| {
        if n["identifier"] == "com.android.settings:id/recycler_view" {
            n["bounds"] = json!({"x": 44, "y": 44, "width": 16, "height": 16});
            for c in n["children"].as_array_mut().unwrap() {
                for_each_node(c, &mut |d| d["bounds"] = json!({"x": -100, "y": -100, "width": 1, "height": 1}));
            }
        }
    });
    v["windows"].as_array_mut().unwrap().push(bar);
    v
}

pub(super) fn for_each_node(n: &mut Value, f: &mut impl FnMut(&mut Value)) {
    f(n);
    if let Some(cs) = n["children"].as_array_mut() {
        for c in cs {
            for_each_node(c, f);
        }
    }
}

#[test]
fn an_observe_frame_masks_the_status_bar_and_named_nodes_and_names_the_regions() {
    let dir = Scratch::new("compare-frame");
    let frame = dir.join("frame.json");
    std::fs::write(&frame, small_frame().to_string()).unwrap();
    let frame = frame.display().to_string();
    // A clock tick in the status bar: the glyph block redrawn.
    let mut ticked = screen_image(128, 4, GRAY);
    fill(&mut ticked, 2, 2, 10, 10, BLACK);
    let ticked_path = dir.join("ticked.png");
    std::fs::write(&ticked_path, encode_png(&ticked).unwrap()).unwrap();
    let ticked_path = ticked_path.display().to_string();

    let bare = call("screenshot_compare", json!({"a": fixture("screen.png"), "b": ticked_path})).unwrap();
    assert_eq!(bare["same"], false, "{bare}");
    let with = call("screenshot_compare", json!({"a": fixture("screen.png"), "b": ticked_path, "frame": frame})).unwrap();
    assert_eq!(with["same"], true, "the status bar is masked by default: {with}");
    assert_eq!(with["masks"], json!([{"x": 0, "y": 0, "width": 64, "height": 26}]));
    let off =
        call("screenshot_compare", json!({"a": fixture("screen.png"), "b": ticked_path, "frame": frame, "system_masks": false})).unwrap();
    assert_eq!(off["same"], false, "{off}");
    assert!(off["masks"].as_array().unwrap().is_empty());

    // The panel's node, masked by its identifier; unmasked, the region it holds is named by it.
    let named =
        call("screenshot_compare", json!({"a": fixture("screen.png"), "b": fixture("hue_shift.png"), "metric": "delta_e", "frame": frame}))
            .unwrap();
    assert_eq!(regions(&named).len(), 1, "{named}");
    assert_eq!(regions(&named)[0]["node"]["identifier"], "com.android.settings:id/recycler_view");
    let hidden = call(
        "screenshot_compare",
        json!({"a": fixture("screen.png"), "b": fixture("hue_shift.png"), "metric": "delta_e", "frame": frame,
               "mask_nodes": ["com.android.settings:id/recycler_view"]}),
    )
    .unwrap();
    assert_eq!(hidden["same"], true, "{hidden}");
    assert_eq!(hidden["masks"].as_array().unwrap().len(), 2, "the status bar and the node: {hidden}");

    // `frame: device` is a fresh observe.
    let mut fake = Fake { frame: Some(small_frame()), ..Fake::default() };
    let p = json!({"a": fixture("screen.png"), "b": ticked_path, "frame": "device:Pixel_9"});
    assert_eq!(run(&mut fake, "screenshot_compare", &p).unwrap()["same"], true);
    assert_eq!(fake.asked, [("observe", Some("Pixel_9".to_owned()))]);
}

// screen_compare: the observe fixtures, one screen scrolled and one with a dialog over it.

fn nodes_mut(n: &mut Value, f: &mut impl FnMut(&mut Value)) {
    for_each_node(n, f);
}

fn rows(n: &mut Value) -> Option<&mut Vec<Value>> {
    if n["identifier"] == "com.android.settings:id/recycler_view" {
        return n["children"].as_array_mut();
    }
    n["children"].as_array_mut()?.iter_mut().find_map(rows)
}

/// The settings screen after a scroll: the first row is gone and the rest read other data.
fn scrolled() -> Value {
    let mut v: Value = serde_json::from_str(API36).unwrap();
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
fn with_dialog() -> Value {
    let mut v: Value = serde_json::from_str(API36).unwrap();
    let mut dialog = v["windows"][0].clone();
    dialog["kind"] = json!("dialog");
    dialog["id"] = json!(99);
    dialog["layer"] = json!(dialog["layer"].as_i64().unwrap() + 1);
    dialog["focused"] = json!(true);
    dialog["title"] = Value::Null;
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

fn saved(dir: &Scratch, name: &str, v: &Value) -> String {
    let path = dir.join(name);
    std::fs::write(&path, v.to_string()).unwrap();
    path.display().to_string()
}

#[test]
fn a_scrolled_screen_is_the_same_screen_and_a_dialog_over_it_is_not() {
    let dir = Scratch::new("compare-screens");
    let base = saved(&dir, "base.json", &serde_json::from_str::<Value>(API36).unwrap());
    let same = call("screen_compare", json!({"a": base, "b": base})).unwrap();
    assert_eq!((same["same"].clone(), same["score"].clone(), same["reasons"].clone()), (json!(true), json!(1.0), json!([])), "{same}");

    let scroll = call("screen_compare", json!({"a": base, "b": saved(&dir, "scrolled.json", &scrolled())})).unwrap();
    assert_eq!(scroll["same"], true, "{scroll}");
    assert!(scroll["score"].as_f64().unwrap() > 0.9, "{scroll}");

    let dialog = call("screen_compare", json!({"a": base, "b": saved(&dir, "dialog.json", &with_dialog())})).unwrap();
    assert_eq!(dialog["same"], false, "{dialog}");
    assert!(dialog["score"].as_f64().unwrap() < scroll["score"].as_f64().unwrap(), "{dialog}");
    let reasons = dialog["reasons"].as_array().unwrap();
    assert!(reasons.iter().any(|r| r.as_str().unwrap().starts_with("window opened: dialog")), "{reasons:?}");
    assert_eq!((dialog["threshold"].clone(), dialog["keep_text"].clone()), (json!(0.75), json!(false)));
}

#[test]
fn keep_text_and_the_threshold_change_the_verdict_and_a_device_is_a_fresh_observe() {
    let dir = Scratch::new("compare-text");
    let base = saved(&dir, "base.json", &serde_json::from_str::<Value>(API36).unwrap());
    let mut renamed: Value = serde_json::from_str(API36).unwrap();
    nodes_mut(&mut renamed["windows"][0]["root"], &mut |n| {
        if n["actions"].as_array().is_some_and(|a| a.iter().any(|x| x == "click")) {
            n["label"] = json!("Renamed");
        }
    });
    let scroll = saved(&dir, "renamed.json", &renamed);
    // Other text on the same controls: the same screen, until the text is kept.
    let plain = call("screen_compare", json!({"a": base, "b": scroll})).unwrap();
    assert_eq!((plain["same"].clone(), plain["score"].clone()), (json!(true), json!(1.0)), "{plain}");
    let text = call("screen_compare", json!({"a": base, "b": scroll, "keep_text": true})).unwrap();
    assert_eq!(text["keep_text"], true);
    // The threshold is the score a pair must reach: just over the pair's own score is a different screen.
    let own = text["score"].as_f64().unwrap();
    assert!(own < 1.0, "{text}");
    let strict = call("screen_compare", json!({"a": base, "b": scroll, "keep_text": true, "threshold": (own + 0.01).min(1.0)})).unwrap();
    assert_eq!(strict["same"], false, "{strict}");
    assert!(!strict["reasons"].as_array().unwrap().is_empty());
    let lax = call("screen_compare", json!({"a": base, "b": scroll, "keep_text": true, "threshold": own - 0.01})).unwrap();
    assert_eq!(lax["same"], true, "{lax}");

    let mut fake = Fake { frame: Some(scrolled()), ..Fake::default() };
    let out = run(&mut fake, "screen_compare", &json!({"a": base, "b": "device"})).unwrap();
    assert_eq!((out["same"].clone(), out["b"].clone()), (json!(true), json!("device")), "{out}");
    assert_eq!(fake.asked, [("observe", None)]);
}

#[test]
fn screen_compare_refuses_what_is_not_an_observe_frame() {
    let dir = Scratch::new("compare-bad-frame");
    let junk = saved(&dir, "junk.json", &json!({"hello": 1}));
    let base = saved(&dir, "base.json", &serde_json::from_str::<Value>(API36).unwrap());
    let e = call("screen_compare", json!({"a": junk, "b": base})).expect_err("junk");
    assert!(e.starts_with("`a`:"), "{e}");
    let e = call("screen_compare", json!({"a": "base64:AAAA", "b": base})).expect_err("inline");
    assert!(e.contains("path or `device`"), "{e}");
    let e = call("screen_compare", json!({"a": base, "b": base, "threshold": 3})).expect_err("threshold");
    assert!(e.contains("0 to 1"), "{e}");
    assert!(call("screen_compare", json!({"a": base})).expect_err("b").contains("`b`"));
}

#[test]
fn the_options_default_to_the_engines() {
    let o = shot_options(&json!({})).unwrap();
    assert_eq!((o.metric, o.threshold, o.delta_e, o.gap, o.system_masks), (Metric::Pixel, 0.1, 2.3, 4, true));
    assert_eq!(screen_options(&json!({})).unwrap().threshold, 0.75);
    assert!(is_method("screen_compare") && is_method("screenshot_compare"));
}

#[test]
fn a_capture_asks_for_the_device_and_its_ios_device_set() {
    assert_eq!(capture_params(None, None), json!({}));
    assert_eq!(capture_params(Some("Pixel_9"), Some("farm")), json!({"device": "Pixel_9", "set": "farm"}));
}

/// A header that claims `width`x`height` and is followed by nothing: 33 bytes.
fn png_header(width: u32, height: u32) -> Vec<u8> {
    let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
    png.extend(width.to_be_bytes());
    png.extend(height.to_be_bytes());
    png.extend([8, 2, 0, 0, 0, 0, 0, 0, 0]);
    png
}

#[test]
fn a_png_whose_header_claims_a_huge_size_is_refused_before_it_is_decoded() {
    let dir = Scratch::new("compare-bomb");
    let bomb = png_header(100_000, 100_000);
    assert!(bomb.len() < 40);
    let path = dir.join("bomb.png");
    std::fs::write(&path, &bomb).unwrap();
    let e = call("screenshot_compare", json!({"a": path.display().to_string(), "b": fixture("screen.png")})).expect_err("bomb");
    assert!(e.starts_with("`a`:") && e.contains("100000x100000") && e.contains("pixels"), "{e}");
    let b64 = base64::engine::general_purpose::STANDARD.encode(&bomb);
    let e = call("screenshot_compare", json!({"a": fixture("screen.png"), "b": format!("base64:{b64}")})).expect_err("inline bomb");
    assert!(e.starts_with("`b`:") && e.contains("100000x100000"), "{e}");
    // Just inside the cap passes the header check (and then fails to decode: there is no image data).
    let e = decode_capped(&png_header(6_000, 6_000)).expect_err("no data");
    assert!(!e.contains("pixels are compared"), "{e}");
    assert!(decode_capped(&png_header(7_000, 6_000)).expect_err("over").contains("pixels are compared"));
    assert_eq!(decode_capped(b"nope").expect_err("not png"), "not a PNG");
}

#[test]
fn a_file_source_is_an_absolute_regular_file_within_the_cap() {
    for method in ["screenshot_compare", "screen_compare"] {
        let e = call(method, json!({"a": "relative/x.png", "b": fixture("screen.png")})).expect_err("relative");
        assert!(e.contains("relative/x.png: give an absolute path"), "{method}: {e}");
        let dir = Scratch::new("compare-dir");
        let e = call(method, json!({"a": dir.display().to_string(), "b": fixture("screen.png")})).expect_err("directory");
        assert!(e.contains("not a regular file"), "{method}: {e}");
        let big = dir.join("big.png");
        std::fs::File::create(&big).and_then(|f| f.set_len(MAX_SOURCE_BYTES + 1)).unwrap();
        let e = call(method, json!({"a": big.display().to_string(), "b": fixture("screen.png")})).expect_err("too big");
        assert!(e.contains("is more than") && e.contains("reads"), "{method}: {e}");
    }
}

/// `/dev/zero` passes any size check and never ends; a FIFO would block the open waiting for a writer.
#[cfg(unix)]
#[test]
fn a_device_or_fifo_is_refused_without_reading_it() {
    let dir = Scratch::new("compare-fifo");
    let fifo = dir.join("shot.png");
    assert!(std::process::Command::new("mkfifo").arg(&fifo).status().unwrap().success());
    for method in ["screenshot_compare", "screen_compare"] {
        let e = call(method, json!({"a": "/dev/zero", "b": fixture("screen.png")})).expect_err("device");
        assert!(e.contains("/dev/zero: not a regular file"), "{method}: {e}");
        let e = call(method, json!({"a": fifo.display().to_string(), "b": fixture("screen.png")})).expect_err("fifo");
        assert!(e.contains("not a regular file"), "{method}: {e}");
    }
}

#[test]
fn screen_compare_given_an_image_says_it_wants_an_observe_frame() {
    let dir = Scratch::new("compare-image-as-frame");
    let png = dir.path().join("shot.png");
    std::fs::write(&png, encode_png(&Frame { width: 2, height: 2, rgba: vec![255; 16] }).unwrap()).unwrap();
    let base = saved(&dir, "base.json", &serde_json::from_str::<Value>(API36).unwrap());
    let e = call("screen_compare", json!({"a": png.display().to_string(), "b": base})).unwrap_err();
    assert!(e.contains("`a`") && e.contains("is an image") && e.contains("screenshot_compare"), "{e}");
    assert!(!e.contains("expected value at line"), "{e}");
    // Neighbor: text that isn't JSON keeps the parser's reason, with the hint.
    let txt = dir.path().join("x.txt");
    std::fs::write(&txt, "not json").unwrap();
    let e = call("screen_compare", json!({"a": txt.display().to_string(), "b": base})).unwrap_err();
    assert!(e.contains("x.txt") && e.contains("expected") && e.contains("observe"), "{e}");
}

/// #4463: `observe` now reads trees 100 levels deep, so a frame saved from it is nested far past
/// serde_json's own limit of 128 JSON levels; `screen_compare` still reads it.
#[test]
fn a_saved_frame_one_hundred_levels_deep_is_read() {
    let dir = Scratch::new("compare-deep-frame");
    let mut v = small_frame();
    let chain = (0..95).fold(None::<Value>, |child, i| {
        Some(json!({"key": format!("deep{i}"), "role": "group", "bounds": {"x": -100, "y": -100, "width": 1, "height": 1},
                    "children": child.into_iter().collect::<Vec<_>>()}))
    });
    v["windows"][0]["root"]["children"].as_array_mut().unwrap().push(chain.unwrap());
    let text = v.to_string();
    assert!(serde_json::from_str::<Value>(&text).is_err(), "deeper than serde_json's own limit");
    let frame = dir.join("deep.json");
    std::fs::write(&frame, text).unwrap();
    let got =
        call("screenshot_compare", json!({"a": fixture("screen.png"), "b": fixture("screen.png"), "frame": frame.display().to_string()}))
            .unwrap();
    assert_eq!(got["same"], true, "{got}");
}

/// iOS draws its status bar, its gestures and its keyboard in windows as large as the screen.
#[test]
fn an_ios_system_window_masks_only_what_it_draws() {
    let window = |id: i64, kind: &str, root: Value| {
        json!({"id": id, "kind": kind, "app": "com.apple.springboard", "display": 0, "layer": id, "focused": false, "active": false, "pip": false,
            "hash": "", "bounds": {"x": 0, "y": 0, "width": 1206, "height": 2622}, "root": root})
    };
    let node = |key: &str, kind: i64, y: i32, height: i32, children: Value| {
        json!({"key": key, "id": key, "role": "group", "bounds": {"x": 0, "y": y, "width": 1206, "height": height},
            "native": {"automation_type": kind}, "children": children})
    };
    let mut frame = small_frame();
    frame["platform"] = json!("ios");
    frame["displays"] = json!([{"id": 0, "width": 1206, "height": 2622, "scale": 3.0, "rotation": 0, "safe_area":
        {"source": "measured", "insets": {"top": 186, "bottom": 102, "left": 0, "right": 0}}}]);
    frame["windows"] = json!([window(1, "app", Value::Null), window(2, "system", Value::Null), window(3, "status_bar", Value::Null)]);
    let masks = |frame: &Value| system_masks(&ObserveFrame::from_value(frame).unwrap());
    let bar = Bounds { x: 0, y: 0, width: 1206, height: 186 };
    assert_eq!(masks(&frame), [bar]);

    let keys = json!([node("keys", 19, 1_700, 922, json!([]))]);
    frame["windows"].as_array_mut().unwrap().push(window(4, "keyboard", node("root", 0, 0, 2622, keys)));
    assert_eq!(masks(&frame), [bar, Bounds { x: 0, y: 1_700, width: 1206, height: 922 }]);

    frame["displays"][0].as_object_mut().unwrap().remove("safe_area");
    assert_eq!(masks(&frame)[0].height, 262, "an unmeasured device: a tenth of the screen");
}
