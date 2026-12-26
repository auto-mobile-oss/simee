//! Motion events the guest agent injects (#4785, `native/SimeeSettings.java`'s `motion`): what no
//! emulated device can send. Stock's images have no mouse, and the emulated pen reports no tilt.
//! The numbers are Android's `MotionEvent` and `InputDevice` constants.

use std::f64::consts::FRAC_PI_2;
use std::time::Duration;

use serde_json::{Value, json};

use crate::gesture::{Phase, Sample};
use crate::stylus::{PenPhase, PenSample};

const ACTION_DOWN: u32 = 0;
const ACTION_UP: u32 = 1;
const ACTION_MOVE: u32 = 2;
const ACTION_HOVER_MOVE: u32 = 7;
const TOOL_FINGER: u32 = 1;
const TOOL_STYLUS: u32 = 2;
const TOOL_MOUSE: u32 = 3;
const TOOL_ERASER: u32 = 4;
/// `SOURCE_STYLUS | SOURCE_TOUCHSCREEN`, what a pen on a touch screen reports.
const SOURCE_PEN: u32 = 0x5002;
const SOURCE_TOUCHSCREEN: u32 = 0x1002;
const SOURCE_MOUSE: u32 = 0x2002;
const BUTTON_STYLUS_PRIMARY: u32 = 0x20;

/// The longest tilted stroke, well inside the agent's reply limit.
pub const MAX_STROKE: Duration = Duration::from_secs(10);

/// A mouse moved to a point with no button held.
pub fn hover(x: f64, y: f64) -> Value {
    json!({"op": "motion", "tool": TOOL_MOUSE, "source": SOURCE_MOUSE, "buttons": 0, "tilt": 0,
        "events": [{"action": ACTION_HOVER_MOVE, "x": x, "y": y, "pressure": 0, "at_ms": 0}]})
}

/// A pen's tap or stroke (`samples`, spread over `duration`) tilted by `tilt` radians from upright.
/// The samples are a whole touch, down to up: the agent keeps no pen between calls.
pub fn tilted_pen(samples: &[PenSample], tilt: f64, duration: Duration) -> Result<Value, String> {
    if !(0.0..=FRAC_PI_2).contains(&tilt) {
        return Err(format!("`tilt` must be from 0 (upright) to {FRAC_PI_2:.4} radians (flat), not {tilt}"));
    }
    if duration > MAX_STROKE {
        return Err(format!("a stroke with `tilt` takes at most {} ms", MAX_STROKE.as_millis()));
    }
    let touch: Vec<&PenSample> = samples.iter().filter(|s| s.phase != PenPhase::Leave).collect();
    let (Some(first), Some(last)) = (touch.first(), touch.last()) else { return Err("`tilt` needs a tap or a stroke".into()) };
    if first.phase != PenPhase::Down || last.phase != PenPhase::Up {
        return Err("`tilt` goes with a tap or a stroke, not one phase of a touch".into());
    }
    let step = duration.as_millis() as u64;
    let steps = (touch.len() - 1) as u64;
    let events: Vec<Value> = touch
        .iter()
        .zip(0u64..)
        .map(|(s, i)| {
            let action = match s.phase {
                PenPhase::Down => ACTION_DOWN,
                PenPhase::Up => ACTION_UP,
                _ => ACTION_MOVE,
            };
            json!({"action": action, "x": s.x, "y": s.y, "pressure": f64::from(s.pressure.unwrap_or(255)) / 255.0, "at_ms": step * i / steps})
        })
        .collect();
    let tool = if first.eraser { TOOL_ERASER } else { TOOL_STYLUS };
    let buttons = if first.button { BUTTON_STYLUS_PRIMARY } else { 0 };
    Ok(json!({"op": "motion", "tool": tool, "source": SOURCE_PEN, "buttons": buttons, "tilt": tilt, "events": events}))
}

/// A finger's whole touch on the logical display `display` (#4101), paced as `samples` say.
pub fn finger(samples: &[Sample], display: u32) -> Result<Value, String> {
    let mut at = Duration::ZERO;
    let events: Vec<Value> = samples
        .iter()
        .map(|s| {
            at += s.delay;
            let action = match s.phase {
                Phase::Down => ACTION_DOWN,
                Phase::Move => ACTION_MOVE,
                Phase::Up => ACTION_UP,
            };
            json!({"action": action, "x": s.point.x, "y": s.point.y, "pressure": 1, "at_ms": at.as_millis() as u64})
        })
        .collect();
    if at > MAX_STROKE {
        return Err(format!("a touch on this display takes at most {} ms", MAX_STROKE.as_millis()));
    }
    Ok(
        json!({"op": "motion", "tool": TOOL_FINGER, "source": SOURCE_TOUCHSCREEN, "buttons": 0, "tilt": 0, "display": display, "events": events}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stylus;

    #[test]
    fn a_hover_is_one_mouse_move_with_no_button() {
        let r = hover(10.0, 20.5);
        assert_eq!((r["tool"].as_u64(), r["source"].as_u64(), r["buttons"].as_u64()), (Some(3), Some(0x2002), Some(0)));
        assert_eq!(r["events"], json!([{"action": 7, "x": 10.0, "y": 20.5, "pressure": 0, "at_ms": 0}]));
    }

    #[test]
    fn a_tilted_stroke_goes_down_moves_and_lifts_over_its_duration() {
        let samples = stylus::polyline(&[(0, 0), (100, 0)], 2, true, false);
        let r = tilted_pen(&samples, 0.5, Duration::from_millis(300)).expect("stroke");
        assert_eq!((r["tool"].as_u64(), r["buttons"].as_u64(), r["tilt"].as_f64()), (Some(2), Some(32), Some(0.5)));
        let events = r["events"].as_array().expect("events");
        let seen: Vec<(u64, u64, u64)> = events
            .iter()
            .map(|e| (e["action"].as_u64().expect("action"), e["x"].as_u64().expect("x"), e["at_ms"].as_u64().expect("time")))
            .collect();
        assert_eq!(seen, [(0, 0, 0), (2, 50, 100), (2, 100, 200), (1, 100, 300)]);
        assert_eq!(events[0]["pressure"], 1.0);
        let tap = tilted_pen(&stylus::tap(5, 6, false, true), 1.0, Duration::ZERO).expect("tap");
        assert_eq!((tap["tool"].as_u64(), tap["events"].as_array().map(Vec::len)), (Some(4), Some(2)));
    }

    #[test]
    fn a_tilt_out_of_range_or_with_half_a_touch_is_refused() {
        let tap = stylus::tap(1, 2, false, false);
        assert!(tilted_pen(&tap, 2.0, Duration::ZERO).expect_err("past flat").contains("radians"));
        assert!(tilted_pen(&tap, f64::NAN, Duration::ZERO).is_err());
        assert!(tilted_pen(&tap, 0.1, Duration::from_secs(11)).expect_err("long").contains("10000 ms"));
        let down = [PenSample::new(1, 2, PenPhase::Down)];
        assert!(tilted_pen(&down, 0.1, Duration::ZERO).expect_err("down").contains("tap or a stroke"));
    }

    #[test]
    fn a_finger_on_another_display_is_paced_by_its_samples() {
        let at = crate::geometry::Point::new;
        let swipe = crate::gesture::swipe(at(10.0, 200.0), at(10.0, 100.0), Duration::from_millis(300), Duration::from_millis(100), false);
        let r = finger(&swipe, 3).expect("swipe");
        assert_eq!((r["display"].as_u64(), r["tool"].as_u64(), r["source"].as_u64()), (Some(3), Some(1), Some(0x1002)));
        let events = r["events"].as_array().expect("events");
        let (first, last) = (&events[0], &events[events.len() - 1]);
        assert_eq!((first["action"].as_u64(), first["y"].as_f64(), first["at_ms"].as_u64()), (Some(0), Some(200.0), Some(0)));
        assert_eq!((last["action"].as_u64(), last["y"].as_f64()), (Some(1), Some(100.0)));
        assert!(events.windows(2).all(|w| w[0]["at_ms"].as_u64() <= w[1]["at_ms"].as_u64()), "{events:?}");
        assert!(finger(&crate::gesture::tap(at(1.0, 2.0), Duration::from_secs(11)), 3).expect_err("long").contains("10000 ms"));
    }
}
