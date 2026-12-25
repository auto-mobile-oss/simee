//! `system_alert` on iOS (#4560, part of #2449): the alert on top of the screen (SpringBoard's
//! prompts, an app's own `UIAlertController`) read from the accessibility helper's frame, and its
//! button pressed as `act click` presses a node (`ios::act_node`: the accessibility action, or a
//! tap where the button is on top). Finding the alert and choosing the button are
//! `sim_core::system_alert`'s. No stock path: `simctl` neither reads nor presses an alert.
//! `act_around.rs`'s policy answers alerts through [`read`] and [`press`].

use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_a11y::wire::ObserveFrame;
use sim_core::platform::Platform;
use sim_core::system_alert::{self as alerts, Alert, Button, Press};

use crate::observe::{Automation, Reader, code, coded};

const NO_STOCK: &str = "system_alert has no stock path on iOS: simctl neither reads nor presses an alert; use backend native or auto";

const NEXT_STEP: &str = "this button only opens the prompt's second page, which decides access: call system_alert again in about a second to read it and answer it";

/// The alert showing now, `None` when there is none.
pub(crate) fn read(reader: &mut dyn Reader, udid: &str) -> Result<Option<Alert>, String> {
    // iOS answers no windows without its automation mode.
    let frame = reader.observe(udid, Automation::Default)?;
    Ok(alerts::detect(&ObserveFrame::from_value(&frame).map_err(|e| coded(code::EXTRACT, e))?))
}

/// Presses `button` of an alert just read: how it went (`ax` or `hid`).
pub(crate) fn press(ios: &mut crate::ios::Session, reader: &mut dyn Reader, udid: &str, button: &Button) -> Result<String, String> {
    let p = json!({"device": udid, "window": button.window, "key": button.key, "action": "click"});
    pressed(button, &crate::ios::act_node(ios, reader, udid, &p)?)
}

/// How `act` answered the press of `button`: refused unless the button took it.
fn pressed(button: &Button, acted: &Value) -> Result<String, String> {
    if acted["accepted"].as_bool() != Some(true) {
        let why = acted["no_tap"].as_str().map(|w| format!(": {w}")).unwrap_or_default();
        return Err(format!("the alert's `{}` button didn't accept the press{why}", button.label.as_deref().unwrap_or(&button.key)));
    }
    Ok(acted["via"].as_str().unwrap_or("ax").to_owned())
}

/// `system_alert` on the iOS device `udid`; `asked` is what `press` asks.
pub(crate) fn call(s: &mut crate::Session, udid: &str, p: &Value, asked: Option<&Press>) -> Result<Value, String> {
    crate::backend::run(
        "system_alert",
        Platform::Ios,
        p,
        s,
        |_| None,
        (
            |s: &mut crate::Session| {
                let alert = read(&mut *s.observe.ios, udid)?;
                let chosen = asked.map(|a| alerts::choose(alert.as_ref(), a));
                Ok((alert, chosen))
            },
            |s: &mut crate::Session, (alert, chosen)| match chosen {
                None => Ok(json!({"alert": alert})),
                Some(Err(why)) => Err(why),
                Some(Ok(button)) => {
                    let via = press(&mut s.ios, &mut *s.observe.ios, udid, &button)?;
                    let mut out = json!({"alert": alert, "pressed": button, "via": via});
                    if alerts::opens_next_step(&button) {
                        out["note"] = json!(NEXT_STEP);
                    }
                    Ok(out)
                }
            },
        ),
        (|_| Err::<(), _>(coded(code::UNSUPPORTED, NO_STOCK)), |_, ()| Err(coded(code::UNSUPPORTED, NO_STOCK))),
    )
}

/// How long SpringBoard gets to ask "Open in <app>?".
const ASKS_WITHIN: Duration = Duration::from_secs(4);
const EVERY: Duration = Duration::from_millis(250);

/// Presses Open on SpringBoard's "Open in <app>?" once it shows (`open_url`'s `accept_prompt`): the
/// prompt's title, or `None` when none came. An error when it is still up after the press.
pub(crate) fn accept_open_in(s: &mut crate::Session, udid: &str) -> Result<Option<String>, String> {
    let start = Instant::now();
    let mut pressed = None;
    loop {
        let alert = read(&mut *s.observe.ios, udid)?;
        let ask = alert.as_ref().and_then(|a| Some((a, alerts::open_in_button(a)?)));
        match (ask, &pressed) {
            (Some((a, open)), None) => {
                press(&mut s.ios, &mut *s.observe.ios, udid, open)?;
                pressed = Some(a.title.clone().unwrap_or_default());
            }
            (None, Some(_)) => return Ok(pressed),
            _ if start.elapsed() >= ASKS_WITHIN => {
                return if pressed.is_some() {
                    Err("the \"Open in\" prompt is still up after Open was pressed".to_owned())
                } else {
                    Ok(None)
                };
            }
            _ => {}
        }
        std::thread::sleep(EVERY);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_press_the_button_refused_is_an_error_naming_it() {
        let button: Button =
            serde_json::from_value(json!({"window": 1, "key": "k", "label": "Allow Once", "kind": "allow_once", "bounds": null}))
                .expect("button");
        assert_eq!(pressed(&button, &json!({"accepted": true, "via": "hid"})), Ok("hid".into()));
        let e = pressed(&button, &json!({"accepted": false, "via": "ax", "no_tap": "the keyboard covers it"})).expect_err("refused");
        assert!(e.contains("Allow Once") && e.contains("the keyboard covers it"), "{e}");
    }
}
