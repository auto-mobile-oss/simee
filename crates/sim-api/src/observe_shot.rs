//! `observe`'s and `watch`'s `screenshot: true` (#5507): the read, then at once a `screenshot` of the
//! main display. No reader hands over pixels with its tree, so the two are not one capture: the
//! picture says which frame it was taken for (`seq`), when simee had its pixels (`captured_ns`, on
//! the frame's clock) and how far that is from the frame's own (`skew_ms`).

use serde_json::{Map, Value, json};

use crate::Session;
use crate::params::opt_bool;

/// Whether an `observe` or `watch` call asked for the picture.
pub(crate) fn wanted(p: &Value) -> Result<bool, String> {
    let wanted = opt_bool(p, "screenshot")?.unwrap_or(false);
    if wanted && p["display"].as_i64().is_some_and(|id| id != 0) {
        return Err("`screenshot` is of the main display: leave it out for another `display`, and call `screenshot` for that one".into());
    }
    Ok(wanted)
}

pub(crate) fn call(
    s: &mut Session,
    method: &str,
    p: &Value,
    route: fn(&mut Session, &str, &Value) -> Result<Value, String>,
) -> Result<Value, String> {
    paired(method, p, |method, p| route(s, method, p))
}

fn paired(method: &str, p: &Value, mut route: impl FnMut(&str, &Value) -> Result<Value, String>) -> Result<Value, String> {
    let mut read = p.clone();
    if let Value::Object(o) = &mut read {
        o.remove("screenshot");
    }
    let mut out = route(method, &read)?;
    // A poll that saw no change has no frame to picture.
    let frame = if method == "watch" { out["frames"].as_array().and_then(|f| f.last()) } else { Some(&out) };
    let Some((seq, read_ns)) = frame.map(|f| (f["seq"].clone(), f["captured_ns"].as_u64())) else { return Ok(out) };
    let ask: Map<String, Value> =
        ["device", "platform", "set", "backend"].iter().filter_map(|k| p.get(*k).map(|v| ((*k).to_owned(), v.clone()))).collect();
    let mut shot = route("screenshot", &ask.into())?;
    let taken_ns = shot["captured_ns"].as_u64();
    shot["seq"] = seq;
    // Rounded up: 0 only when both have the same `captured_ns`.
    shot["skew_ms"] = json!(read_ns.zip(taken_ns).map(|(read, taken)| read.abs_diff(taken).div_ceil(1_000_000)));
    out["screenshot"] = shot;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(method: &str, p: Value, read: Value) -> (Value, Vec<(String, Value)>) {
        let mut calls = Vec::new();
        let out = paired(method, &p, |m, p| {
            calls.push((m.to_owned(), p.clone()));
            Ok(if m == "screenshot" { json!({"width": 2, "height": 1, "png": "iVBOR", "captured_ns": 7_500_000}) } else { read.clone() })
        });
        (out.expect("paired"), calls)
    }

    #[test]
    fn a_picture_names_its_frame_and_how_far_from_it_it_was_taken() {
        let p = json!({"device": "d", "screenshot": true, "view": "raw", "backend": "stock"});
        let (out, calls) = run("observe", p, json!({"seq": 4, "captured_ns": 5_000_000, "windows": []}));
        assert_eq!(out["screenshot"], json!({"width": 2, "height": 1, "png": "iVBOR", "captured_ns": 7_500_000, "seq": 4, "skew_ms": 3}));
        assert_eq!(calls[0], ("observe".to_owned(), json!({"device": "d", "view": "raw", "backend": "stock"})));
        assert_eq!(calls[1], ("screenshot".to_owned(), json!({"device": "d", "backend": "stock"})));
    }

    #[test]
    fn a_watch_pictures_its_last_frame_and_a_poll_without_one_takes_none() {
        let frames = json!({"cursor": "1:2", "frames": [{"seq": 1, "captured_ns": 1}, {"seq": 2, "captured_ns": 7_500_000}]});
        let (out, _) = run("watch", json!({"device": "d", "screenshot": true}), frames);
        assert_eq!((&out["screenshot"]["seq"], &out["screenshot"]["skew_ms"]), (&json!(2), &json!(0)));
        let still = json!({"cursor": "1:2", "frames": []});
        let (out, calls) = run("watch", json!({"device": "d", "screenshot": true}), still.clone());
        assert_eq!((out, calls.len()), (still, 1));
    }

    #[test]
    fn only_the_main_display_is_pictured() {
        assert_eq!(wanted(&json!({"display": 2})), Ok(false));
        assert_eq!(wanted(&json!({"screenshot": true, "display": 0})), Ok(true));
        assert!(wanted(&json!({"screenshot": true, "display": 2})).expect_err("another display").contains("main display"));
        assert!(wanted(&json!({"screenshot": "yes"})).is_err());
    }
}
