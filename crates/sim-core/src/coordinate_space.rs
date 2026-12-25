//! `coordinate_space` of `tap` and `swipe` (#4785): a point given as a part of the screen, AutoMobile's
//! `coordinateSpace`: `normalized` is 0 to 1 of the width and height, `percent` 0 to 100, and
//! `absolute` (the default) is pixels as they are.

use serde_json::{Value, json};

use crate::geometry::Size;

/// The largest value of a call's `coordinate_space`, or `None` for pixels.
pub fn scale(p: &Value) -> Result<Option<f64>, String> {
    match p.get("coordinate_space") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => match v.as_str() {
            Some("absolute") => Ok(None),
            Some("normalized") => Ok(Some(1.0)),
            Some("percent") => Ok(Some(100.0)),
            _ => Err(format!("`coordinate_space` must be absolute, normalized or percent, not {v}")),
        },
    }
}

/// `p` with each of its points' coordinates (`x`, `x1`, `x2`, then `y`...) turned from parts of
/// `max` into whole pixels of `screen`. The far edge is the last pixel, never one past it.
pub fn to_pixels(p: &Value, max: f64, screen: Size) -> Result<Value, String> {
    let mut out = p.clone();
    for (keys, size) in [(["x", "x1", "x2"], screen.width), (["y", "y1", "y2"], screen.height)] {
        for key in keys {
            let Some(v) = p.get(key).filter(|v| !v.is_null()) else { continue };
            let part =
                v.as_f64().filter(|n| (0.0..=max).contains(n)).ok_or_else(|| format!("`{key}` must be between 0 and {max}, not {v}"))?;
            out[key] = json!((part / max * size).round().clamp(0.0, (size - 1.0).max(0.0)));
        }
    }
    if let Some(o) = out.as_object_mut() {
        o.remove("coordinate_space");
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parts_of_the_screen_become_its_pixels() {
        let screen = Size { width: 1080.0, height: 2400.0 };
        let percent = json!({"device": "d", "x": 50, "y": 100, "coordinate_space": "percent"});
        assert_eq!(scale(&percent), Ok(Some(100.0)));
        assert_eq!(to_pixels(&percent, 100.0, screen), Ok(json!({"device": "d", "x": 540.0, "y": 2399.0})));
        let swipe = json!({"x1": 0.5, "y1": 0.75, "x2": 0, "y2": 0.25});
        assert_eq!(to_pixels(&swipe, 1.0, screen), Ok(json!({"x1": 540.0, "y1": 1800.0, "x2": 0.0, "y2": 600.0})));
        assert_eq!(to_pixels(&json!({"x": 50, "y": 0}), 1.0, screen), Err("`x` must be between 0 and 1, not 50".into()));
        assert!(to_pixels(&json!({"x": 1, "y": "a"}), 100.0, screen).expect_err("text").starts_with("`y` must be between"));
    }

    #[test]
    fn pixels_are_the_default_and_a_wrong_space_is_named() {
        for p in [json!({}), json!({"coordinate_space": null}), json!({"coordinate_space": "absolute"})] {
            assert_eq!(scale(&p), Ok(None), "{p}");
        }
        assert!(scale(&json!({"coordinate_space": "relative"})).expect_err("unknown").contains("absolute, normalized or percent"));
    }
}
