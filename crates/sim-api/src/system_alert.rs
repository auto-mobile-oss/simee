//! `system_alert` (#3433): the system alert on top of the screen; here, of an Android device (an ANR or crash dialog, a
//! runtime permission prompt, any `AlertDialog`), read from an observe frame, and with `press` the
//! button `sim_core::system_alert::pick` chooses for `accept`, `deny` or a label. Detecting and
//! picking are `sim_core::system_alert`'s; this is the method around them. Two backends (#2428):
//!
//! - Native reads the device's UI reader's frame and presses with `act click` on the button's node.
//! - Stock reads `uiautomator dump` as an observe frame and taps the node's bounds with `input tap`.
//!
//! Both look first and refuse there, before anything is sent: a press with no alert showing, or one
//! `pick` refuses (no such button; an ANR of a system process answered with anything but Wait). A
//! refusal from a screen that was read doesn't fall back to the other path, which would read the
//! same screen. iOS's one path is `system_alert_ios.rs`.
//!
//! `system_alert_policy` (#4471) keeps a device's opt-in policy (`system_alert_policy.rs`), and
//! `act_around.rs` applies it around an action through [`read_alert`] and [`press_button`], which
//! go through `run`: both paths and the refusals are the method's own.

use serde_json::{Value, json};
use sim_a11y::act::Act;
use sim_a11y::wire::ObserveFrame;
use sim_core::platform::Platform;
use sim_core::system_alert::{self as alerts, Alert, Button, Press};

use crate::observe::{Automation, Reader, code, coded};

/// The methods this module serves.
pub(crate) const METHODS: &[&str] = &["system_alert", "system_alert_policy"];

pub(crate) fn is_method(method: &str) -> bool {
    METHODS.contains(&method)
}

/// What one read found, and what `press` made of it.
struct Look {
    alert: Option<Alert>,
    /// With `press`: the button to press, or why there is none. Kept as a refusal, not an error
    /// of the look, so `auto` doesn't hand a screen that was read to the other path.
    chosen: Option<Result<Button, String>>,
}

/// The alert in `frame` and, when `press` asks, the button that answers it.
fn look(frame: &Value, press: Option<&Press>) -> Result<Look, String> {
    let frame = ObserveFrame::from_value(frame).map_err(|e| coded(code::EXTRACT, e))?;
    let alert = alerts::detect(&frame);
    let chosen = press.map(|press| alerts::choose(alert.as_ref(), press));
    Ok(Look { alert, chosen })
}

/// The result: the alert as read (`null` when none) and, after a press, the button pressed.
fn answer(look: Look, pressed: Option<(&Button, &str)>) -> Value {
    let mut out = json!({"alert": look.alert});
    if let Some((button, via)) = pressed {
        out["pressed"] = json!(button);
        out["via"] = json!(via);
    }
    out
}

const STOCK_TAP: &str = "input tap";

/// How a chooser's app is pressed on the native path: [`call`] taps it after the run.
const TAP: &str = "tap";

/// What a path does with its look: refuses, reads, or presses.
fn finish(look: Look, via: &str, press: impl FnOnce(&Button) -> Result<sim_a11y::act::Acted, String>) -> Result<Value, String> {
    match &look.chosen {
        None => Ok(answer(look, None)),
        Some(Err(why)) => Err(why.clone()),
        Some(Ok(button)) => {
            let button = button.clone();
            if via != STOCK_TAP && look.alert.as_ref().is_some_and(|a| alerts::chooser_row(a, &button).is_some()) {
                return Ok(answer(look, Some((&button, TAP))));
            }
            let acted = press(&button)?;
            if !acted.accepted {
                return Err(format!("the alert's `{}` button didn't accept the press", button.label.as_deref().unwrap_or(&button.key)));
            }
            Ok(answer(look, Some((&button, via))))
        }
    }
}

fn click(button: &Button) -> Result<Act, String> {
    Act::new(button.window, &button.key, "click", &Value::Null)
}

/// What `press` asks: none, or `accept`, `deny` or a label.
fn press_arg(p: &Value) -> Result<Option<Press>, String> {
    match p.get("press") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if !s.trim().is_empty() => Ok(Some(Press::parse(s))),
        Some(other) => Err(format!("`press` is `accept`, `deny` or a button's label, not {other}")),
    }
}

/// Sends another method on the session: the dispatcher.
type Send = fn(&mut crate::Session, &str, &Value) -> Result<Value, String>;

/// Runs `system_alert` or `system_alert_policy` on the device `udid` (resolved by the dispatcher).
pub(crate) fn call(s: &mut crate::Session, platform: Platform, udid: &str, method: &str, p: &Value, send: Send) -> Result<Value, String> {
    if method == "system_alert_policy" {
        return crate::system_alert_policy::call(udid, p);
    }
    let press = press_arg(p)?;
    if platform == Platform::Ios {
        return crate::system_alert_ios::call(s, udid, p, press.as_ref());
    }
    let reader = s.observe.reader(platform);
    let out = run(&mut *reader, platform, udid, p, press.as_ref())?;
    if out["via"] == TAP {
        let at = |k: &str, size: &str| {
            let b = &out["pressed"]["bounds"];
            b[k].as_i64().unwrap_or_default() + b[size].as_i64().unwrap_or_default() / 2
        };
        let tap = json!({"device": udid, "platform": platform, "x": at("x", "width"), "y": at("y", "height")});
        send(s, "tap", &tap)?;
    }
    Ok(out)
}

/// Both paths over a reader: the tests give it a fake one.
fn run(reader: &mut dyn Reader, platform: Platform, udid: &str, p: &Value, press: Option<&Press>) -> Result<Value, String> {
    let mut reader = reader;
    crate::backend::run(
        "system_alert",
        platform,
        p,
        &mut reader,
        |_| None,
        (|r| look(&r.observe(udid, Automation::Off)?, press), |r, found| finish(found, "act click", |b| r.act(udid, &click(b)?))),
        (|r| look(&r.observe_stock(udid)?, press), |r, found| finish(found, STOCK_TAP, |b| r.act_stock(udid, &click(b)?))),
    )
}

/// The alert showing now (`None` when there is none) and the path that read it: what the gate
/// reads by. `backend` is the call's, as `system_alert` takes it.
pub(crate) fn read_alert(
    reader: &mut dyn Reader,
    platform: Platform,
    udid: &str,
    backend: Option<&str>,
) -> Result<(Option<Alert>, String), String> {
    let p = backend.map_or_else(|| json!({}), |b| json!({"backend": b}));
    let out = run(reader, platform, udid, &p, None)?;
    let used = out["backend_used"].as_str().unwrap_or("native").to_owned();
    let alert = serde_json::from_value(out["alert"].clone()).map_err(|e| format!("an alert this client can't read: {e}"))?;
    Ok((alert, used))
}

/// Presses `button` of the alert read by path `backend` (a stock read's keys are its own, so the
/// press goes by the path that read it). Refused when the node doesn't take the press.
pub(crate) fn press_button(reader: &mut dyn Reader, platform: Platform, udid: &str, backend: &str, button: &Button) -> Result<(), String> {
    let p = json!({"backend": backend});
    let mut reader = reader;
    let accepted = |acted: sim_a11y::act::Acted| {
        if acted.accepted {
            Ok(json!({}))
        } else {
            Err(format!("the alert's `{}` button didn't accept the press", button.label.as_deref().unwrap_or(&button.key)))
        }
    };
    crate::backend::run(
        "system_alert",
        platform,
        &p,
        &mut reader,
        |_| None,
        (|_| Ok(()), |r, ()| accepted(r.act(udid, &click(button)?)?)),
        (|_| Ok(()), |r, ()| accepted(r.act_stock(udid, &click(button)?)?)),
    )
    .map(|_| ())
}

#[cfg(test)]
#[path = "system_alert_tests.rs"]
mod tests;
