//! `coordinate_space` of `tap`, `swipe` (#4785), `pinch`, `multi_touch`, `drag_path` and `drag_and_drop`
//! (#5468): a point given as a part of the screen, AutoMobile's `coordinateSpace`: `normalized` is 0 to 1
//! of the width and height, `percent` 0 to 100, and `absolute` (the default) is pixels as they are.
//! Only points are in it: a distance (`distance_start`, `finger_spacing`, ...) is pixels in every space.

use serde_json::{Value, json};

use sim_core::geometry::Size;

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

/// `p` with each of its points' coordinates (`x`, `x1`, `x2`, then `y`..., in the call itself, in each
/// of `points` and in `from` and `to`) turned from parts of `max` into whole pixels of `screen`. The
/// far edge is the last pixel, never one past it.
pub fn to_pixels(p: &Value, max: f64, screen: Size) -> Result<Value, String> {
    let mut out = p.clone();
    point_to_pixels(&mut out, "", max, screen)?;
    for (i, point) in out.get_mut("points").and_then(Value::as_array_mut).into_iter().flatten().enumerate() {
        point_to_pixels(point, &format!("points[{i}]."), max, screen)?;
    }
    for end in ["from", "to"] {
        if let Some(point) = out.get_mut(end) {
            point_to_pixels(point, &format!("{end}."), max, screen)?;
        }
    }
    if let Some(o) = out.as_object_mut() {
        o.remove("coordinate_space");
    }
    Ok(out)
}

/// The coordinates of the object `o`, `at` naming it in an error. Anything but an object is left for the method to refuse.
fn point_to_pixels(o: &mut Value, at: &str, max: f64, screen: Size) -> Result<(), String> {
    let Some(o) = o.as_object_mut() else { return Ok(()) };
    for (keys, size) in [(["x", "x1", "x2"], screen.width), (["y", "y1", "y2"], screen.height)] {
        for key in keys {
            let Some(v) = o.get_mut(key).filter(|v| !v.is_null()) else { continue };
            let part = v
                .as_f64()
                .filter(|n| (0.0..=max).contains(n))
                .ok_or_else(|| format!("`{at}{key}` must be between 0 and {max}, not {v}"))?;
            *v = json!((part / max * size).round().clamp(0.0, (size - 1.0).max(0.0)));
        }
    }
    Ok(())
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

    /// #5468: on an Android phone's screen and an iPhone's; distances stay pixels.
    #[test]
    fn every_point_of_a_gesture_is_converted_and_no_distance() {
        for (width, height) in [(1080.0, 2400.0), (1206.0, 2622.0)] {
            let screen = Size { width, height };
            let pinch = json!({"x": 50, "y": 25, "distance_start": 80, "distance_end": 400, "coordinate_space": "percent"});
            assert_eq!(
                to_pixels(&pinch, 100.0, screen),
                Ok(json!({"x": width / 2.0, "y": (height / 4.0_f64).round(), "distance_start": 80, "distance_end": 400}))
            );
            let row = json!({"x": 0.5, "y": 1, "finger_spacing": 90, "distance": 300});
            assert_eq!(
                to_pixels(&row, 1.0, screen),
                Ok(json!({"x": width / 2.0, "y": height - 1.0, "finger_spacing": 90, "distance": 300}))
            );
            let path = json!({"points": [{"x": 0, "y": 0}, {"x": 1, "y": 0.5, "duration_ms": 150}]});
            assert_eq!(
                to_pixels(&path, 1.0, screen),
                Ok(json!({"points": [{"x": 0.0, "y": 0.0}, {"x": width - 1.0, "y": height / 2.0, "duration_ms": 150}]}))
            );
            let drag = json!({"from": {"text": "Milk"}, "to": {"x": 50, "y": 50}});
            assert_eq!(
                to_pixels(&drag, 100.0, screen),
                Ok(json!({"from": {"text": "Milk"}, "to": {"x": width / 2.0, "y": height / 2.0}})),
                "an element stays as it is"
            );
        }
        let screen = Size { width: 1080.0, height: 2400.0 };
        let path = json!({"points": [{"x": 0, "y": 0}, {"x": 3, "y": 0.5}]});
        assert_eq!(to_pixels(&path, 1.0, screen), Err("`points[1].x` must be between 0 and 1, not 3".into()));
        let drag = json!({"from": {"x": 1, "y": -1}, "to": {"x": 1, "y": 1}});
        assert_eq!(to_pixels(&drag, 100.0, screen), Err("`from.y` must be between 0 and 100, not -1".into()));
        assert_eq!(to_pixels(&json!({"points": "x"}), 1.0, screen), Ok(json!({"points": "x"})), "the method refuses it");
    }

    #[test]
    fn pixels_are_the_default_and_a_wrong_space_is_named() {
        for p in [json!({}), json!({"coordinate_space": null}), json!({"coordinate_space": "absolute"})] {
            assert_eq!(scale(&p), Ok(None), "{p}");
        }
        assert!(scale(&json!({"coordinate_space": "relative"})).expect_err("unknown").contains("absolute, normalized or percent"));
    }
}
