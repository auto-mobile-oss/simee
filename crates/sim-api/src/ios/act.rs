//! `act`'s node actions and `global_action` on an iOS device (#2429). The accessibility actions run
//! in the device's accessibility helper, through the observe reader that keeps it
//! (`observe_ios.rs`): the node is found in a fresh read as observe keys it and the action is
//! performed on its AX identity. What UIKit has no accessibility action for runs through simee's
//! HID input: `long_click` and `press_and_hold` are a press held on the node, and a `click` or
//! `focus` the app refuses (an element whose `accessibilityActivate` answers no) is a tap on it, so
//! `via: hid` means a second attempt. A press lands only where the node is on top in a fresh read
//! (`sim_a11y::ios_act::press_point`: no keyboard, alert, tab bar or other element over it); the
//! tap after a refusal also needs the node unchanged in a read after the refusal, since an action
//! that answered a failure may still have run. Otherwise nothing is pressed: a long press is
//! refused naming what covers the node, and a refused `click` answers `no_tap` with why. The
//! action numbers are sent only on the runtimes they were checked on
//! (`ios_act::runtime_refusal`). `global_action` runs `home` (the Home button); iOS has no back,
//! and the App Switcher, Notification Center and Control Center have no accessibility call a
//! simulator process may make. `simctl` has no element actions, so `backend: stock` answers
//! `unsupported`.

use serde_json::{Value, json};
use sim_a11y::ios_act::{self, IosAct, Plan};
use sim_core::platform::Platform;

use super::{Session, input};
use crate::observe::{IosActed, Reader, code, coded};
use crate::params::{need_str, str_param};

/// Why `backend: stock` can't act on a node.
const NO_STOCK: &str = "act has no stock path on iOS: simctl has no accessibility actions; use backend native or auto";

/// The global actions iOS runs, and why the others it is asked for can't.
const GLOBAL_HOME: &str = "home";
const NO_GLOBAL: &str = "iOS runs global_action home only: iOS has no back, and the App Switcher, Notification Center and Control \
                         Center have no accessibility call a simulator process may make (swipe from the screen's edge instead)";

/// `act` on a node of the iOS device `udid` (every action but the text edits), read and performed
/// through `reader` (the session's iOS observe reader).
pub(crate) fn act_node(s: &mut Session, reader: &mut dyn Reader, udid: &str, p: &Value) -> Result<Value, String> {
    let act = IosAct::parse(p)?;
    if str_param(p, "backend") == Some("stock") {
        return Err(coded(code::UNSUPPORTED, NO_STOCK));
    }
    let mut ctx = (s, reader);
    crate::backend::run(
        "act",
        Platform::Ios,
        p,
        &mut ctx,
        |_| None,
        (|_| Ok(()), |(s, reader), ()| perform(s, &mut **reader, udid, &act)),
        (|_| Err(coded(code::UNSUPPORTED, NO_STOCK)), |_, ()| Err(coded(code::UNSUPPORTED, NO_STOCK))),
    )
}

fn perform(s: &mut Session, reader: &mut dyn Reader, udid: &str, act: &IosAct) -> Result<Value, String> {
    if !matches!(act.plan, Plan::Hold(_)) {
        let runtime = s.device(&json!({"device": udid}))?.info().runtime_id;
        if let Some(why) = ios_act::runtime_refusal(&runtime) {
            return Err(coded(code::UNSUPPORTED, why));
        }
    }
    let acted = reader.act_ios(udid, act)?;
    // simee's input: a failure once the press may have reached the device is `ambiguous`.
    let tap = |s: &mut Session, (x, y): (i32, i32), hold_ms: Option<u64>| {
        let mut p = json!({"device": udid, "x": x, "y": y});
        if let Some(ms) = hold_ms {
            p["hold_ms"] = json!(ms);
        }
        input(s, "tap", &p)
            .map(drop)
            .map_err(|e| coded(code::AMBIGUOUS, format!("the press at ({x}, {y}) may or may not have landed: {e}")))
    };
    let mut no_tap = None;
    let mut pressed = None;
    let (accepted, via) = match (&act.plan, &acted.press) {
        (Plan::Hold(ms), Some(Ok(at))) => {
            tap(s, *at, Some(*ms))?;
            pressed = Some(*at);
            (true, "hid")
        }
        (Plan::Hold(_), Some(Err(why))) => return Err(why.clone()),
        (Plan::Hold(_), None) => return Err("the node has no point on the screen to press".into()),
        // The app refused the activation (or the focus): tap where a finger would, as XCUITest's
        // tap does, once a read after the refusal showed the node unchanged and on top there.
        (_, Some(Ok(at))) if act.taps_when_refused() && !acted.accepted => {
            tap(s, *at, None)?;
            pressed = Some(*at);
            (true, "hid")
        }
        (_, Some(Err(why))) => {
            no_tap = Some(why.clone());
            (acted.accepted, "ax")
        }
        _ => (acted.accepted, "ax"),
    };
    let mut out = answer(act, &acted, accepted, via);
    if let Some(why) = no_tap {
        out["no_tap"] = json!(why);
    }
    // Where simee's input pressed, in screen pixels: the node's center, or the point of its
    // visible part nearest it.
    if let Some((x, y)) = pressed {
        out["at"] = json!({"x": x, "y": y});
    }
    Ok(out)
}

/// `act`'s answer: Android's `{accepted, offered, window, key, action}` plus `via`, the AX error
/// (when the helper ran an action), a custom action's names and `activate_link`'s link.
fn answer(act: &IosAct, acted: &IosActed, accepted: bool, via: &str) -> Value {
    let mut out = json!({
        "accepted": accepted, "offered": acted.offered, "window": act.window, "key": act.key, "action": act.action, "via": via,
    });
    if let Some(e) = acted.ax_error {
        out["ax_error"] = json!(e);
    }
    if let Some(names) = &acted.custom_actions {
        out["custom_actions"] = json!(names);
    }
    if let Plan::Link { .. } = act.plan {
        out["link"] = json!(acted.link);
    }
    // The press went to the control that owns the named node: say which (#4452).
    if let Some(o) = &acted.owner {
        out["promoted_to"] = json!({"key": o.key, "role": o.role, "label": o.label, "why": o.why});
    }
    out
}

/// `global_action` on the iOS device `udid`: `home` presses the Home button.
pub(crate) fn global(s: &mut Session, udid: &str, p: &Value) -> Result<Value, String> {
    let action = need_str(p, "action")?;
    if action != GLOBAL_HOME {
        return Err(coded(code::UNSUPPORTED, format!("`{action}`: {NO_GLOBAL}")));
    }
    input(s, "button", &json!({"device": udid, "button": "home"}))?;
    Ok(json!({"accepted": true, "action": action, "via": "hid"}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_answer_says_how_it_ran() {
        let act = IosAct::parse(&json!({"window": 3, "key": "k", "action": "activate_link", "args": {"text": "Terms"}})).expect("act");
        let acted = IosActed { accepted: true, offered: true, ax_error: Some(0), link: Some("Terms".into()), ..IosActed::default() };
        assert_eq!(
            answer(&act, &acted, true, "ax"),
            json!({"accepted": true, "offered": true, "window": 3, "key": "k", "action": "activate_link", "via": "ax", "ax_error": 0, "link": "Terms"})
        );
        let act = IosAct::parse(&json!({"window": 3, "key": "k", "action": "custom:Today"})).expect("custom");
        let acted = IosActed { offered: false, ax_error: Some(0), custom_actions: Some(vec!["Edit mode".into()]), ..IosActed::default() };
        assert_eq!(answer(&act, &acted, false, "ax")["custom_actions"], json!(["Edit mode"]));
    }

    #[test]
    fn a_press_that_went_to_a_control_says_which() {
        let act = IosAct::parse(&json!({"window": 3, "key": "text#1", "action": "click"})).expect("click");
        let owner = sim_a11y::ios_act::Promoted { key: "switch#2".into(), role: "switch", label: None, why: "label" };
        let acted = IosActed { accepted: true, offered: true, ax_error: Some(0), owner: Some(owner), ..IosActed::default() };
        let out = answer(&act, &acted, true, "ax");
        assert_eq!(out["key"], "text#1", "the key asked for");
        assert_eq!(out["promoted_to"], json!({"key": "switch#2", "role": "switch", "label": null, "why": "label"}));
        // Nothing promoted, nothing said.
        let acted = IosActed { accepted: true, offered: true, ax_error: Some(0), ..IosActed::default() };
        assert!(answer(&act, &acted, true, "ax").get("promoted_to").is_none());
    }
}
