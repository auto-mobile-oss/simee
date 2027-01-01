//! `simee-api-engine`'s `highlight::tests`: they call through the table (#2633).

mod of_source {
    #![allow(unused_imports)]
    pub(super) use crate::observe::{code, coded};
    pub(super) use crate::params::{opt_bool, opt_u64, str_param};
    pub(super) use crate::session::Session;
    pub(super) use serde_json::{Value, json};
    pub(super) use sim_api_engine::highlight::*;
    pub(super) use sim_core::highlight::{self, MAX_SHAPES, Shape};
    pub(super) use sim_core::highlight_store::{Active, Store, now_ms};
    pub(super) use sim_core::platform::Platform;
    pub(super) use std::sync::Mutex;
}
use of_source::*;

#[cfg(unix)]
use sim_core::hostfs::PermissionsExt as _;

fn temp(name: &str) -> crate::TestStore<Store> {
    crate::TestStore::new(&format!("highlight-api-{name}"), Store::at)
}

fn rect(x: i32) -> Value {
    json!({"type": "rect", "bounds": {"x": x, "y": 10, "width": 100, "height": 50}})
}

fn go(st: &Store, p: Value, now: u64) -> Result<Value, String> {
    run(st, Platform::Android, "A1", &p, now)
}

#[test]
fn stores_shapes_reads_them_back_and_they_end_at_their_ttl() {
    let st = temp("ttl");
    let set = go(&st, json!({"shapes": [rect(1), {"type": "label", "bounds": {"x": 5, "y": 5, "width": 90, "height": 20}, "text": "hi"}], "ttl_ms": 2000}), 1_000)
        .expect("set");
    assert_eq!((set["count"].as_u64(), set["ttl_ms"].as_u64(), set["expires_in_ms"].as_u64()), (Some(2), Some(2000), Some(2000)));
    assert_eq!(set["backend_used"], "native", "{set}");
    let read = go(&st, json!({}), 2_500).expect("read");
    assert_eq!((read["count"].as_u64(), read["expires_in_ms"].as_u64()), (Some(2), Some(500)));
    assert_eq!(read["shapes"], set["shapes"]);
    assert_eq!(go(&st, json!({}), 3_000).expect("ended")["count"], 0, "at its ttl the shapes are gone");
}

#[test]
fn a_read_says_the_ttl_the_shapes_were_set_with() {
    let st = temp("readttl");
    assert_eq!(go(&st, json!({}), 0).expect("empty")["ttl_ms"], DEFAULT_TTL_MS, "nothing set: the default");
    go(&st, json!({"shapes": [rect(1)], "ttl_ms": 60_000}), 1_000).expect("set");
    let read = go(&st, json!({}), 2_000).expect("read");
    assert_eq!((read["ttl_ms"].as_u64(), read["expires_in_ms"].as_u64()), (Some(60_000), Some(59_000)));
    let again = go(&st, json!({"shapes": [rect(2)]}), 3_000).expect("default ttl");
    assert_eq!(again["ttl_ms"], DEFAULT_TTL_MS, "a set without ttl_ms uses the default");
    assert_eq!(go(&st, json!({}), 3_500).expect("read")["ttl_ms"], DEFAULT_TTL_MS);
}

#[test]
fn a_new_list_replaces_append_adds_and_clear_removes() {
    let st = temp("modes");
    go(&st, json!({"shapes": [rect(1)]}), 0).expect("first");
    assert_eq!(go(&st, json!({"shapes": [rect(2)]}), 0).expect("replace")["shapes"][0]["bounds"]["x"], 2);
    assert_eq!(go(&st, json!({"shapes": [rect(3)], "append": true}), 0).expect("append")["count"], 2);
    assert_eq!(go(&st, json!({"clear": true}), 0).expect("clear")["count"], 0);
    assert_eq!(go(&st, json!({}), 0).expect("read")["count"], 0);
    go(&st, json!({"shapes": [rect(1)]}), 0).expect("again");
    assert_eq!(go(&st, json!({"shapes": []}), 0).expect("empty")["count"], 0, "an empty list clears");
    assert!(!st.dir().join("A1.json").exists(), "nothing is kept for no shapes");
}

#[test]
fn an_ended_highlights_file_goes_at_the_next_read_and_appends_dont_lose_shapes() {
    let st = temp("gc");
    go(&st, json!({"shapes": [rect(1)], "ttl_ms": 10}), 0).expect("set");
    assert!(st.dir().join("A1.json").exists());
    assert_eq!(go(&st, json!({}), 10).expect("read")["count"], 0);
    assert!(!st.dir().join("A1.json").exists(), "removed by the read");
    let st = std::sync::Arc::new(st);
    let threads: Vec<_> = (0..8)
        .map(|i| {
            let st = st.clone();
            std::thread::spawn(move || go(&st, json!({"shapes": [rect(i)], "append": true}), 0).expect("append"))
        })
        .collect();
    threads.into_iter().for_each(|t| drop(t.join()));
    assert_eq!(go(&st, json!({}), 0).expect("read")["count"], 8);
}

#[test]
fn a_bad_request_is_refused_and_changes_nothing() {
    let st = temp("bad");
    go(&st, json!({"shapes": [rect(1)]}), 0).expect("set");
    for bad in [
        json!({"shapes": [{"type": "star", "bounds": {"x": 0, "y": 0, "width": 1, "height": 1}}]}),
        json!({"shapes": [{"type": "rect", "bounds": {"x": 0, "y": 0, "width": 0, "height": 1}}]}),
        json!({"shapes": [rect(1)], "ttl_ms": 0}),
        json!({"shapes": [rect(1)], "ttl_ms": MAX_TTL_MS + 1}),
        json!({"shapes": [rect(1)], "clear": true}),
        json!({"shapes": vec![rect(1); MAX_SHAPES + 1]}),
        json!({"shapes": [rect(1)], "append": "yes"}),
    ] {
        go(&st, bad.clone(), 0).expect_err(&bad.to_string());
    }
    let full = go(&st, json!({"shapes": vec![rect(1); MAX_SHAPES], "append": true}), 0).expect_err("33 with the one kept");
    assert!(full.contains("at most"), "{full}");
    assert_eq!(go(&st, json!({}), 0).expect("read")["count"], 1, "the first request is still there");
    assert!(
        go(&st, json!({"shapes": [{"type": "rect", "bounds": {"x": 0, "y": 0, "width": 0, "height": 1}}]}), 0)
            .expect_err("size")
            .contains("shapes[0]")
    );
}

/// No stock tool draws over frames: `stock` is `unsupported` on both platforms, naming what is
/// missing, and nothing is read or kept; `native` and `auto` agree.
#[test]
fn backend_stock_answers_unsupported_and_keeps_nothing() {
    let st = temp("stock");
    for platform in Platform::ALL {
        let e = run(&st, platform, "A1", &json!({"shapes": [rect(1)], "backend": "stock"}), 0).expect_err("stock");
        assert!(e.starts_with("unsupported: highlight has no stock path"), "{e}");
        assert!(e.contains(if platform == Platform::Ios { "simctl" } else { "adb" }), "{e}");
        let native = run(&st, platform, "A1", &json!({"shapes": [rect(1)], "backend": "native"}), 0).expect("native");
        let auto = run(&st, platform, "A1", &json!({"shapes": [rect(1)]}), 0).expect("auto");
        assert_eq!((native["backend_used"].as_str(), auto["backend_used"].as_str()), (Some("native"), Some("native")));
        assert_eq!(native["shapes"], auto["shapes"]);
        run(&st, platform, "A1", &json!({"clear": true}), 0).expect("clear");
        let _ = run(&st, platform, "A1", &json!({"shapes": [rect(9)], "backend": "stock"}), 0);
        assert_eq!(run(&st, platform, "A1", &json!({}), 0).expect("read")["count"], 0, "a refused call keeps nothing");
    }
}

#[test]
fn the_store_is_private_per_device_and_a_device_id_is_checked() {
    let dir = sim_core::scratch::Scratch::new("simee-highlight-store");
    let st = Store::at(&dir);
    assert_eq!(st.read("A1", 0).expect("none"), Active::default());
    let shapes: Vec<Shape> = serde_json::from_value(json!([rect(1)])).expect("shapes");
    st.write("A1", &Active { shapes: shapes.clone(), expires_at_ms: 100 }).expect("write");
    assert_eq!(st.read("A1", 99).expect("live").shapes, shapes);
    assert_eq!(st.read("A2", 99).expect("other device").shapes, []);
    #[cfg(unix)]
    assert_eq!(std::fs::metadata(dir.join("A1.json")).expect("meta").permissions().mode() & 0o777, 0o600);
    assert_eq!(st.read("A1", 100).expect("expired"), Active::default());
    assert!(st.read("../x", 0).is_err() && st.write("a b", &Active::default()).is_err());
}

/// A 16x12 gray PNG result, as a screenshot answers it.
fn gray_shot(p: &Value) -> Result<Value, String> {
    let frame = sim_core::frame::Frame { width: 16, height: 12, rgba: [30, 30, 30, 255].repeat(16 * 12) };
    let png = sim_core::frame::encode_png(&frame)?;
    crate::params::shaped_png_result(16, 12, png, p).map(|mut v| {
        v["backend_used"] = json!("native");
        v
    })
}

fn red_pixels(result: &Value, key: &str) -> usize {
    let bytes = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, result[key].as_str().expect("image")).expect("base64");
    let frame = if key == "png" { sim_core::frame::decode_png(&bytes).expect("png") } else { panic!("only png here") };
    frame.rgba.chunks(4).filter(|px| px[0] > 150 && px[1] < 90).count()
}

#[test]
fn a_screenshot_with_highlights_has_the_live_shapes_drawn_and_without_them_it_is_plain() {
    let st = temp("shot");
    let outline = json!({"type": "rect", "bounds": {"x": 2, "y": 2, "width": 12, "height": 8}, "stroke_width": 2, "color": "#ff0000"});
    go(&st, json!({"shapes": [outline], "ttl_ms": 1000}), 0).expect("set");
    let drawn = shot_with(&st, "A1", 10, &json!({"highlights": true}), gray_shot).expect("drawn");
    assert_eq!((drawn["highlights"].as_u64(), drawn["backend_used"].as_str()), (Some(1), Some("native")), "{drawn}");
    assert!(red_pixels(&drawn, "png") > 20);
    assert_eq!(wanted(&json!({})), Ok(false), "off unless asked for");
    assert_eq!(wanted(&json!({"highlights": true})), Ok(true));
    assert!(wanted(&json!({"highlights": "yes"})).is_err());
    let ended = shot_with(&st, "A1", 1_000, &json!({"highlights": true}), gray_shot).expect("ended");
    assert_eq!((red_pixels(&ended, "png"), ended["highlights"].as_u64()), (0, Some(0)), "gone at its ttl");
    let other = shot_with(&st, "B2", 10, &json!({"highlights": true}), gray_shot).expect("other device");
    assert_eq!(other["highlights"].as_u64(), Some(0));
}

#[test]
fn highlights_are_drawn_before_the_screenshot_is_shaped_and_written() {
    let st = temp("shape");
    go(
        &st,
        json!({"shapes": [{"type": "rect", "bounds": {"x": 2, "y": 2, "width": 12, "height": 8}, "stroke_width": 2, "color": "#ff0000"}]}),
        0,
    )
    .expect("set");
    let file = std::env::temp_dir().join(format!("simee-highlight-shot-{}.png", std::process::id()));
    let p = json!({"highlights": true, "path": file.to_str().expect("utf8"), "scale": 0.5});
    let out = shot_with(&st, "A1", 0, &p, |q| {
        assert!(q.get("path").is_none() && q.get("scale").is_none(), "the inner call is the plain full-size one: {q}");
        gray_shot(q)
    })
    .expect("written");
    assert_eq!((out["path"].as_str(), out["width"].as_u64(), out["image_width"].as_u64()), (file.to_str(), Some(16), Some(8)));
    let frame = sim_core::frame::decode_png(&std::fs::read(&file).expect("file")).expect("png");
    let _ = std::fs::remove_file(&file);
    assert_eq!((frame.width, frame.height), (8, 6));
    assert!(frame.rgba.chunks(4).any(|px| px[0] > 100 && px[1] < 80), "the outline survived the shrink");
    assert!(
        shot_with(&st, "A1", 0, &json!({"highlights": true, "format": "jpeg", "quality": 0}), gray_shot).is_err(),
        "a bad image shape is refused"
    );
}

#[test]
fn a_highlights_screenshot_through_dispatch_does_not_recurse() {
    // On a host with no simulator service or emulator this fails; it must fail, not overflow the stack.
    let mut s = Session::default();
    let p = json!({"device": "00000000-0000-0000-0000-000000000000", "highlights": true});
    let _ = crate::table::call(&mut s, "screenshot", &p);
    let inner = std::cell::RefCell::new(None);
    let st = temp("inner");
    let _ = shot_with(&st, "A1", 0, &p, |q| {
        *inner.borrow_mut() = Some(q.clone());
        gray_shot(q)
    });
    assert!(inner.borrow().as_ref().is_some_and(|q| q.get("highlights").is_none()), "the inner call is plain");
}
