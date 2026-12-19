//! `highlight` (#2525): shapes drawn over a device's frames on the host, on both platforms. The
//! method only keeps them, per device under `<state dir>/highlight/<device>.json` (private files)
//! with the moment they expire; the desktop, screenshots (opt-in), recordings and streams read
//! the file and draw them with `sim_core::highlight` over the frames they already have. The
//! device, its windows and its observe tree never change, and no device call happens.
//!
//! One path, simee's own host drawing: no stock tool draws over a device's frames, so
//! `backend: stock` answers `unsupported` and says what is missing.

use std::sync::Mutex;

use serde_json::{Value, json};
use sim_core::highlight::{self, MAX_SHAPES, Shape};
use sim_core::highlight_store::{Active, Store, now_ms};
use sim_core::platform::Platform;

use crate::methods::Session;
use crate::observe::{code, coded};
use crate::params::{opt_bool, opt_u64, str_param};

pub const METHODS: &[&str] = &["highlight"];

pub fn is_method(method: &str) -> bool {
    METHODS.contains(&method)
}

/// How long shapes stay when a call gives no `ttl_ms`.
pub const DEFAULT_TTL_MS: u64 = 5_000;
/// The longest `ttl_ms`: an hour.
pub const MAX_TTL_MS: u64 = 3_600_000;

/// Drops a deleted device's shapes.
pub(crate) fn forget(device: &str) {
    if let Ok(store) = store() {
        let _ = store.write(device, &Active::default());
    }
}

pub(crate) fn store() -> Result<Store, String> {
    crate::state_dir()
        .map(|d| Store::at(d.join("highlight")))
        .ok_or_else(|| "no state directory: set HOME (LOCALAPPDATA on Windows) or SIMEE_STATE_DIR".to_owned())
}

/// `screenshot` with `highlights: true` (#2525): the device's live shapes drawn over the full-size
/// screenshot in device pixels, then the call's `path`, `scale`, `max_size`, `format`, `quality` and
/// `simulate` applied as for any screenshot. `shoot` takes the screenshot (a call with those
/// parameters left out, so it returns the full-size PNG inline). With no live shapes the plain
/// screenshot is returned as it is; either way the result says `highlights` drawn.
/// Whether a `screenshot` call asked for the highlights.
pub(crate) fn wanted(p: &Value) -> Result<bool, String> {
    Ok(opt_bool(p, "highlights")?.unwrap_or(false))
}

pub(crate) fn screenshot(
    s: &mut Session,
    p: &Value,
    shoot: impl FnOnce(&mut Session, &Value) -> Result<Value, String>,
) -> Result<Value, String> {
    let (_, device) = crate::methods::resolve(s, p)?;
    let store = store()?;
    shot_with(&store, &device, now_ms(), p, |p| shoot(s, p))
}

fn shot_with(
    store: &Store,
    device: &str,
    now_ms: u64,
    p: &Value,
    shoot: impl FnOnce(&Value) -> Result<Value, String>,
) -> Result<Value, String> {
    let shapes = store.read(device, now_ms)?.shapes;
    // The inner call never carries `highlights`: dispatch would hand it straight back here.
    let mut inner = p.clone();
    if let Value::Object(o) = &mut inner {
        o.remove("highlights");
    }
    let mut out = if shapes.is_empty() {
        shoot(&inner)?
    } else {
        let mut plain = inner;
        if let Value::Object(o) = &mut plain {
            for k in ["path", "scale", "max_size", "format", "quality", "simulate", "severity"] {
                o.remove(k);
            }
        }
        let shape = crate::params::shot_shape(p)?;
        let mut shot = crate::params::inline_bytes(|| shoot(&plain))?;
        let png = shot["png"].as_str().ok_or("the screenshot has no PNG to draw on")?;
        let png = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, png).map_err(|e| e.to_string())?;
        let mut frame = sim_core::frame::decode_png(&png)?;
        let (width, height) = (frame.width, frame.height);
        let mut canvas = highlight::Canvas { width, height, pixels: &mut frame.rgba, order: highlight::Order::Rgba };
        highlight::draw(&mut canvas, &shapes, 1.0)?;
        let drawn = crate::params::shaped_result(&frame, &shape, p)?;
        // The drawn image replaces the PNG; what the call said about its path stays.
        if let (Value::Object(shot), Value::Object(drawn)) = (&mut shot, drawn) {
            shot.remove("png");
            shot.extend(drawn);
        }
        shot
    };
    out["highlights"] = json!(shapes.len());
    Ok(out)
}

/// What the platform's stock tool lacks (`backend: stock`'s answer).
fn no_stock_path(platform: Platform) -> String {
    let tool = match platform {
        Platform::Ios => "`simctl`",
        Platform::Android => "`adb`",
    };
    format!(
        "highlight has no stock path on {}: {tool} can't draw over a device's frames, and the stock tools show nothing of the host's \
         overlay; only simee's host drawing (the desktop, screenshots, recordings and streams) does",
        platform.as_str()
    )
}

pub(crate) fn call(s: &mut Session, p: &Value) -> Result<Value, String> {
    let (platform, device) = crate::methods::resolve(s, p)?;
    let store = store()?;
    run(&store, platform, &device, p, now_ms())
}

/// One call against a store at `now_ms`; the dispatcher's body, apart from resolving the device.
///
/// With `shapes` it replaces what the device shows (`append: true` adds to it), every shape
/// ending `ttl_ms` from now; `clear: true` (or no shapes) removes them; with neither it reads.
pub(crate) fn run(store: &Store, platform: Platform, device: &str, p: &Value, now_ms: u64) -> Result<Value, String> {
    // One path (#2525): `backend: stock` is answered `unsupported` before anything is read or
    // kept; `auto` and `native` run it and say so (`backend_used`).
    if sim_core::backend::Requested::parse(str_param(p, "backend"))? == sim_core::backend::Requested::Stock {
        return Err(coded(code::UNSUPPORTED, no_stock_path(platform)));
    }
    let mut ctx = ();
    crate::backend::run(
        "highlight",
        platform,
        p,
        &mut ctx,
        |_| None,
        (|_| Ok(()), |_, ()| act(store, device, p, now_ms)),
        (|_| Err(no_stock_path(platform)), |_, ()| Err(no_stock_path(platform))),
    )
}

/// A call's switches: whether it clears, whether it adds to what shows, and how long shapes stay.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Options {
    clear: bool,
    append: bool,
    ttl_ms: u64,
}

pub(crate) fn options(p: &Value) -> Result<Options, String> {
    Ok(Options { clear: opt_bool(p, "clear")?.unwrap_or(false), append: opt_bool(p, "append")?.unwrap_or(false), ttl_ms: ttl_ms(p)? })
}

/// Held across a call's read and write, so two appends to a device in this process don't lose one.
static CALLS: Mutex<()> = Mutex::new(());

fn act(store: &Store, device: &str, p: &Value, now_ms: u64) -> Result<Value, String> {
    let _turn = CALLS.lock().unwrap_or_else(|e| e.into_inner());
    let Options { clear, append, ttl_ms: ttl } = options(p)?;
    let new: Option<Vec<Shape>> = match p.get("shapes").filter(|v| !v.is_null()) {
        Some(v) => Some(serde_json::from_value(v.clone()).map_err(|e| format!("shapes: {e}"))?),
        None => None,
    };
    if clear && new.as_ref().is_some_and(|s| !s.is_empty()) {
        return Err("`clear` removes the device's shapes: leave out `shapes`".to_owned());
    }
    let before = store.read(device, now_ms)?;
    // What the shapes were set with, for a read to say; a set or an append reports this call's.
    let mut shown_ttl = store.ttl_ms(device).filter(|_| !before.shapes.is_empty()).unwrap_or(DEFAULT_TTL_MS);
    let after = match new {
        // Nothing to change: read what shows.
        None if !clear => before,
        // `clear`, or an empty list.
        None => Active::default(),
        Some(shapes) => {
            let mut all = if append { before.shapes } else { Vec::new() };
            all.extend(shapes);
            highlight::check(&all)?;
            if all.len() > MAX_SHAPES {
                return Err(format!("at most {MAX_SHAPES} shapes, not {}", all.len()));
            }
            shown_ttl = ttl;
            Active { shapes: all, expires_at_ms: now_ms.saturating_add(ttl) }
        }
    };
    if p.get("shapes").is_some_and(|v| !v.is_null()) || clear {
        store.write_with_ttl(device, &after, Some(shown_ttl))?;
    }
    Ok(json!({
        "device": device,
        "count": after.shapes.len(),
        "shapes": after.shapes,
        "ttl_ms": shown_ttl,
        "expires_in_ms": after.expires_in_ms(now_ms),
    }))
}

/// `ttl_ms`: 1 to an hour, [`DEFAULT_TTL_MS`] when absent.
fn ttl_ms(p: &Value) -> Result<u64, String> {
    if p.get("ttl_ms").is_none_or(Value::is_null) {
        return Ok(DEFAULT_TTL_MS);
    }
    match opt_u64(p, "ttl_ms") {
        Some(t) if (1..=MAX_TTL_MS).contains(&t) => Ok(t),
        _ => Err(format!("ttl_ms must be a whole number of milliseconds from 1 to {MAX_TTL_MS}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
        let bytes =
            base64::Engine::decode(&base64::engine::general_purpose::STANDARD, result[key].as_str().expect("image")).expect("base64");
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
        go(&st, json!({"shapes": [{"type": "rect", "bounds": {"x": 2, "y": 2, "width": 12, "height": 8}, "stroke_width": 2, "color": "#ff0000"}]}), 0)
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
        let _ = crate::methods::call(&mut s, "screenshot", &p);
        let inner = std::cell::RefCell::new(None);
        let st = temp("inner");
        let _ = shot_with(&st, "A1", 0, &p, |q| {
            *inner.borrow_mut() = Some(q.clone());
            gray_shot(q)
        });
        assert!(inner.borrow().as_ref().is_some_and(|q| q.get("highlights").is_none()), "the inner call is plain");
    }
}
