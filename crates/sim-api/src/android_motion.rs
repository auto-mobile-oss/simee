//! `pointer` on Android, a mouse hover, and `stylus` with a `tilt` (#4785): what no emulated input
//! device sends, injected as shell by simee's guest agent (`native/SimeeSettings.java`'s `motion`,
//! API 30+). One path: Android's `input` command has neither. The requests are
//! `sim_core::motion_inject`'s.

use serde_json::Value;
use sim_android::{Android, Device};
use sim_core::pointer::PointerAction;

use crate::android_ime::{Agent, DeviceAgent};

/// `pointer`'s request on Android: a move with no button. A mouse click there is a touch, which
/// `tap` and `swipe` send.
pub(crate) fn hover_request(p: &Value) -> Result<Value, String> {
    let r = crate::params::pointer_request(p)?;
    if r.action != PointerAction::Move || r.drag_to.is_some() {
        return Err("Android's `pointer` only moves (a mouse hover, no button held): click with `tap`, drag with `swipe`".into());
    }
    Ok(sim_core::motion_inject::hover(r.at.x, r.at.y))
}

/// Sends `request` for `method`, its points checked against the screen first.
pub(crate) fn send(android: &Android, d: &Device, method: &str, request: &Value) -> Result<(), String> {
    on_screen(request, d.layout_size()?)?;
    let adb = d.adb(android)?;
    sim_android::settings_agent::available(android)?;
    DeviceAgent { adb, android }.request(request).map(drop).map_err(|e| format!("{method} through the guest agent: {e}"))
}

fn on_screen(request: &Value, (w, h): (u32, u32)) -> Result<(), String> {
    let inside = |v: &Value, size: u32| v.as_f64().is_some_and(|n| n >= 0.0 && n < f64::from(size));
    match request["events"].as_array().into_iter().flatten().find(|e| !inside(&e["x"], w) || !inside(&e["y"], h)) {
        Some(e) => Err(format!("({}, {}) is off the {w}x{h} screen", e["x"], e["y"])),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn android_takes_a_hover_and_says_what_to_use_for_the_rest() {
        let hover = hover_request(&json!({"x": 10, "y": 20, "action": "move", "button": "primary"})).expect("move");
        assert_eq!((hover["op"].as_str(), hover["events"][0]["x"].as_f64()), (Some("motion"), Some(10.0)));
        for p in [json!({"x": 1, "y": 2, "action": "click"}), json!({"x": 1, "y": 2, "to_x": 3, "to_y": 4})] {
            assert!(hover_request(&p).expect_err("a button").contains("click with `tap`"), "{p}");
        }
        assert_eq!(on_screen(&hover, (11, 21)), Ok(()));
        assert_eq!(on_screen(&hover, (10, 21)), Err("(10.0, 20.0) is off the 10x21 screen".into()));
    }
}
