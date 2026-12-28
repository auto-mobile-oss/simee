//! `display: overlay:<n>` and `display: virtual:<package>:<name>` on `screen`, `screenshot`, `tap`
//! and `swipe` (#4101): the displays an Android app creates and the developer overlay displays, by
//! the keys `observe` gives them. Each call reads `dumpsys display` for the display the key names
//! now, its id being new each time an app makes it.
//!
//! Native is simee's guest agent (`native/SimeeSettings.java`'s `motion` and `capture`, API 30+):
//! the emulated touch screen only reaches the built-in one. Stock is `adb shell input -d` and
//! `screencap -d`, which has no id for these displays before Android lists them in SurfaceFlinger.

use base64::Engine;
use serde_json::{Value, json};
use sim_android::{Android, Device};
use sim_core::display_inventory::{self as inventory, AppDisplay};
use sim_core::platform::Platform;

use crate::android_ime::{Agent, DeviceAgent};
use crate::params::{shaped_png_result, str_param};

/// The methods that take one of these displays.
const METHODS: &[&str] = &["screen", "screenshot", "tap", "swipe"];

/// The key `p`'s `display` gives, when it is one of these displays'.
pub(crate) fn named(p: &Value) -> Option<&str> {
    str_param(p, "display").filter(|name| inventory::is_app_display(name))
}

/// Refuses `method` for a display only [`METHODS`] take, before any device is touched.
pub(crate) fn takes(method: &str, name: &str) -> Result<(), String> {
    if METHODS.contains(&method) {
        return Ok(());
    }
    Err(format!("display={name} works with screen, screenshot, tap and swipe, not `{method}`"))
}

/// Runs `method` on the display `name` names.
pub(crate) fn call(android: &Android, d: &Device, method: &str, p: &Value, name: &str) -> Result<Value, String> {
    takes(method, name)?;
    let find = || -> Result<AppDisplay, String> {
        let adb = d.adb(android)?;
        let (_, dump) = adb.shell_output("dumpsys display", adb.deadlines.query)?;
        inventory::find_app_display(inventory::app_displays(&dump), name)
    };
    let agent = || -> Result<DeviceAgent<'_>, String> {
        sim_android::settings_agent::available(android)?;
        Ok(DeviceAgent { adb: d.adb(android)?, android })
    };
    match method {
        "screen" => {
            crate::backend::refuse_on_bypass(method, p, "on an app-created display")?;
            find().map(|on| json!({"width": on.size.width, "height": on.size.height}))
        }
        "screenshot" => {
            crate::android::screenshot_check(p)?;
            let on = find()?;
            crate::backend::run(
                "screenshot",
                Platform::Android,
                p,
                &mut (),
                |_| None,
                (|_: &mut ()| agent(), |_: &mut (), agent| capture(&agent, &on, p)),
                (
                    |_: &mut ()| stock_id(android, d, &on),
                    |_: &mut (), (adb, id): (sim_android::apps::Adb, u64)| {
                        let (w, h, png) = adb.screencap_png(Some(id))?;
                        shaped_png_result(w, h, png, p)
                    },
                ),
            )
        }
        // `takes` left tap and swipe.
        _ => {
            let (samples, stock) = if method == "tap" {
                crate::android::tap_request(p).map(|(samples, stock)| (samples, Ok(stock)))?
            } else {
                (crate::params::swipe_samples_every(p, d.touch_step())?, crate::android::swipe_stock_command(p))
            };
            let on = find()?;
            on_display(&on, &samples)?;
            crate::backend::run(
                method,
                Platform::Android,
                p,
                &mut (),
                |_| None,
                (
                    |_: &mut ()| Ok((sim_core::motion_inject::finger(&samples, on.id)?, agent()?)),
                    |_: &mut (), (touch, agent): (Value, DeviceAgent<'_>)| {
                        agent.request(&touch).map(|_| json!({})).map_err(|e| format!("{method} on {}: {e}", on.key))
                    },
                ),
                (
                    |_: &mut ()| Ok((d.adb(android)?, stock?)),
                    |_: &mut (), (adb, (command, lasting)): (sim_android::apps::Adb, (String, _))| {
                        adb.input(&sim_core::input::on_display(&command, on.id), lasting).map(|()| json!({}))
                    },
                ),
            )
        }
    }
}

/// Every point of a touch is on the display: `input` and the agent both drop one that isn't.
fn on_display(on: &AppDisplay, samples: &[sim_core::gesture::Sample]) -> Result<(), String> {
    let (w, h) = (f64::from(on.size.width), f64::from(on.size.height));
    samples.iter().try_for_each(|s| {
        sim_core::input_check::point_on_screen(s.point.x, s.point.y, w, h).map_err(|e| format!("display {}: {e}", on.key))
    })
}

/// The agent's picture of `on`, at the call's shape.
fn capture(agent: &impl Agent, on: &AppDisplay, p: &Value) -> Result<Value, String> {
    let asked = json!({"op": "capture", "display": on.id, "layer_stack": on.layer_stack, "width": on.size.width, "height": on.size.height});
    let said = |why: &dyn std::fmt::Display| format!("screenshot of {}: {why}", on.key);
    let reply = agent.request(&asked).map_err(|e| said(&e))?;
    let png = reply["png"].as_str().ok_or_else(|| said(&"the agent sent no picture"))?;
    let png = base64::engine::general_purpose::STANDARD.decode(png).map_err(|e| said(&e))?;
    let (w, h) = sim_core::frame::png_size(&png).ok_or_else(|| said(&"the agent sent no PNG"))?;
    shaped_png_result(w, h, png, p)
}

/// The stock path's `adb` and SurfaceFlinger's id for `on`.
fn stock_id(android: &Android, d: &Device, on: &AppDisplay) -> Result<(sim_android::apps::Adb, u64), String> {
    let adb = d.adb(android)?;
    adb.binary()?;
    let (_, listed) = adb.shell_output("dumpsys SurfaceFlinger --displays", adb.deadlines.query)?;
    let id = inventory::surface_flinger_id(&listed, on)
        .ok_or_else(|| format!("this Android's `screencap` has no id for {}: use backend native", on.key))?;
    Ok((adb, id))
}
