//! `act`'s node actions and `global_action` on an iOS device (#2429). The accessibility actions run
//! in the device's accessibility helper, through the observe reader that keeps it
//! (`observe_ios.rs`): the node is found in a fresh read as observe keys it and the action is
//! performed on its AX identity. What UIKit has no accessibility action for runs through simee's
//! HID input: `long_click` and `press_and_hold` are a press held on the node, and a `click` or
//! `focus` the app refuses (an element whose `accessibilityActivate` answers no) is a tap on it, so
//! `via: hid` means a second attempt. With VoiceOver on, where one tap only selects, that is
//! VoiceOver's double tap (`screen_reader_nav::press_ios`, #6046), or nothing; a held press is its double tap
//! with the second tap held (#6066).
//!
//! A press lands only where the node is on top in a fresh read (`sim_a11y::ios_act::press_point`: no
//! keyboard, alert, tab bar or other element over it); the tap after a refusal also needs the node
//! unchanged in a read after the refusal, since an action that answered a failure may still have run.
//! Otherwise nothing is pressed: a long press is
//! refused naming what covers the node, and a refused `click` answers `no_tap` with why. The
//! action numbers are sent only on the runtimes they were checked on
//! (`ios_act::runtime_refusal`). `global_action` runs through the HID input too: the App
//! Switcher, Notification Center and Control Center have no accessibility call a simulator process
//! may make ([`sim_a11y::ios_act::global`]). `simctl` has no element actions, so `backend: stock` answers
//! `unsupported`.

use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_a11y::ios_act::{self, Global, IosAct, Plan};
use sim_a11y::ios_ax::Observation;
use sim_a11y::screen_reader::Gesture;
use sim_core::form_factor::FormFactor;
use sim_core::platform::Platform;

use super::{Session, input};
use crate::observe::{IosActed, Reader, code, coded};
use crate::params::{need_str, str_param};
use crate::screen_reader_nav::{Pressed, press_ios};

/// Why `backend: stock` can't act on a node.
const NO_STOCK: &str = "act has no stock path on iOS: simctl has no accessibility actions; use backend native or auto";

/// Why a global action iOS has no counterpart of can't run.
const NO_GLOBAL: &str = "iOS runs global_action home, recents (the App Switcher), notifications (Notification Center) and \
                         quick_settings (Control Center); it has no back or other global action";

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
    let runtime = s.device(&json!({"device": udid}))?.info().runtime_id;
    if let Some(why) = ios_act::platform_refusal(&runtime) {
        return Err(coded(code::UNSUPPORTED, why));
    }
    if !matches!(act.plan, Plan::Hold(_))
        && let Some(why) = ios_act::runtime_refusal(&runtime)
    {
        return Err(coded(code::UNSUPPORTED, why));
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
    let mut may_have_run = acted.may_have_run;
    let mut pressed = None;
    let mut gesture = None;
    let ask = |s: &mut Session| {
        let p = json!({"device": udid});
        let runs = super::voiceover_runs(s, &p)?;
        Ok((runs, if runs { super::voiceover_ignores_touches(s, &p)? } else { None }))
    };
    // VoiceOver's own press of the node, in place of a tap or a held one at `at`.
    let mut double_tap = |s: &mut Session, at: (i32, i32), with: Gesture| {
        let node = (act.window, act.press_key(acted.owner.as_ref()));
        let done = press_ios(s, &mut *reader, udid, node, acted.refused_in.as_ref(), at, with)
            .map_err(|e| coded(code::AMBIGUOUS, format!("VoiceOver's double tap on the element may or may not have pressed: {e}")))?;
        Ok::<_, String>(match done {
            Pressed::Nothing(why) => Pressed::Nothing(format!("{NOT_SENT}: {why}")),
            Pressed::Unsure(why) => Pressed::Unsure(format!("{NOT_SENT}: {why}")),
            sent => {
                gesture = Some(with);
                sent
            }
        })
    };
    let (accepted, via) = match (&act.plan, &acted.press) {
        (Plan::Hold(ms), Some(Ok(at))) => {
            let sent = match touch(acted.voiceover, || ask(s)) {
                Touch::Tap => tap(s, *at, Some(*ms)).map(|()| Pressed::Sent(*at))?,
                Touch::DoubleTap => double_tap(s, *at, Gesture::DoubleTapHold { ms: VOICEOVER_HOLD_MS + *ms })?,
                Touch::Nothing(why) => Pressed::Nothing(why),
            };
            match sent {
                Pressed::Sent(at) => {
                    pressed = Some(at);
                    (true, "hid")
                }
                // No action went before a long press: nothing can have run.
                Pressed::Nothing(why) | Pressed::Unsure(why) => {
                    no_tap = Some(why);
                    (false, "hid")
                }
            }
        }
        (Plan::Hold(_), Some(Err(why))) => return Err(why.clone()),
        (Plan::Hold(_), None) => return Err("the node has no point on the screen to press".into()),
        // The app refused the activation (or the focus): tap where a finger would, as XCUITest's
        // tap does, once a read after the refusal showed the node unchanged and on top there.
        (_, Some(Ok(at))) if act.taps_when_refused() && !acted.accepted => {
            let sent = match touch(acted.voiceover, || ask(s)) {
                Touch::Tap => tap(s, *at, None).map(|()| Pressed::Sent(*at))?,
                Touch::DoubleTap => double_tap(s, *at, Gesture::DoubleTap)?,
                Touch::Nothing(why) => Pressed::Nothing(why),
            };
            may_have_run = matches!(sent, Pressed::Unsure(_));
            match sent {
                Pressed::Nothing(why) | Pressed::Unsure(why) => {
                    no_tap = Some(why);
                    (false, "ax")
                }
                Pressed::Sent(at) => {
                    pressed = Some(at);
                    (true, "hid")
                }
            }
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
    if may_have_run {
        out["may_have_run"] = json!(true);
    }
    // Where simee's input pressed, in screen pixels: the node's center, or the point of its
    // visible part nearest it.
    if let Some((x, y)) = pressed {
        out["at"] = json!({"x": x, "y": y});
    }
    if let Some(gesture) = gesture {
        out["gesture"] = json!(gesture.name());
        out["note"] = json!("VoiceOver is on, so a tap put its focus on the element unless it was there, and its double tap was sent");
    }
    Ok(out)
}

const NOT_SENT: &str = "VoiceOver is on, where one tap only selects, and its double tap wasn't sent";

/// How long VoiceOver keeps the second tap of a double tap to itself before the app sees it held. On iOS 27.2 a second tap of
/// 0.8 s never reached the app, 1 s reached a button as a short press and 1.5 s as a long one (0.5 s).
const VOICEOVER_HOLD_MS: u64 = 1000;

/// How a held press, or a refused `click` or `focus`, is made.
#[derive(Debug, PartialEq)]
enum Touch {
    Tap,
    /// VoiceOver takes the touches: one tap would only select (#6046).
    DoubleTap,
    /// VoiceOver runs, or may, and a double tap can't be sent: why.
    Nothing(String),
}

/// Which it is. `switched_on` is what the read after the refusal said of VoiceOver, so with it off
/// nothing more is asked; else `ask` says whether it runs, and why it would leave touches to the app.
fn touch(switched_on: Option<bool>, ask: impl FnOnce() -> Result<(bool, Option<String>), String>) -> Touch {
    if switched_on == Some(false) {
        return Touch::Tap;
    }
    match ask() {
        Ok((false, _)) => Touch::Tap,
        Ok((true, None)) => Touch::DoubleTap,
        Ok((true, Some(why))) => Touch::Nothing(format!("{NOT_SENT}: {why}")),
        Err(e) => Touch::Nothing(format!("whether VoiceOver runs couldn't be read, so no tap was sent: {e}")),
    }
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

/// `global_action` on the iPhone or iPad `udid`, through simee's input ([`ios_act::global`]).
pub(crate) fn global(s: &mut Session, udid: &str, p: &Value) -> Result<Value, String> {
    let action = need_str(p, "action")?;
    let device = json!({"device": udid});
    let form = super::form_factor(s, &device)?;
    global_refusal(action, form)?;
    // Only Control Center is opened differently on an iPhone with a Home button, whose apps have
    // no bottom inset.
    let home_button = action == "quick_settings"
        && form == Some(FormFactor::Phone)
        && super::safe_area(s, &device)?.pointer("/insets/bottom").and_then(Value::as_f64) == Some(0.0);
    let mut showing = None;
    // Asked for again, a panel that is up already stays up.
    let up = |s: &Session| match action {
        "notifications" => reads(s, udid, sim_a11y::ios_ax::notification_center_open),
        "quick_settings" => reads(s, udid, sim_a11y::ios_ax::control_center_open),
        _ => reads(s, udid, |o| sim_core::foreground::app_switcher(o, form)),
    };
    match ios_act::global(action, home_button) {
        Some(Global::Home) => {
            input(s, "button", &json!({"device": udid, "button": "home"}))?;
            super::settle_one_shot_home(udid);
        }
        // Home twice closes an App Switcher that is already up.
        Some(Global::HomeTwice) if up(s) => showing = Some(true),
        Some(Global::HomeTwice) => {
            for _ in 0..2 {
                input(s, "button", &json!({"device": udid, "button": "home"}))?;
            }
            showing = Some(comes_up(SWITCHER_LIMIT, || up(s)));
        }
        Some(Global::Swipe { .. }) if up(s) => showing = Some(true),
        Some(Global::Swipe { edge, from, to }) => {
            let (w, h) = super::screen_size(s, &device)?;
            let at = |(x, y): (f64, f64)| (x * f64::from(w.saturating_sub(1)), y * f64::from(h.saturating_sub(1)));
            let ((x1, y1), (x2, y2)) = (at(from), at(to));
            let swipe = json!({"device": udid, "x1": x1, "y1": y1, "x2": x2, "y2": y2, "edge": edge, "duration_ms": 300});
            let mut shown = false;
            // The first swipe after a turn, a fold or a launch can go unheard (#6063).
            for _ in 0..PANEL_TRIES {
                input(s, "swipe", &swipe)?;
                shown = comes_up(PANEL_LIMIT, || up(s));
                if shown {
                    break;
                }
            }
            showing = Some(shown);
        }
        None => return Err(coded(code::UNSUPPORTED, format!("`{action}`: {NO_GLOBAL}"))),
    }
    let mut out = json!({"accepted": true, "action": action, "via": "hid"});
    // All but `home` are checked on the screen (#4752, #6063).
    if let Some(showing) = showing {
        out["showing"] = json!(showing);
        if !showing {
            out["warning"] = json!(if action == "recents" { NO_SWITCHER } else { NO_PANEL });
        }
    }
    Ok(out)
}

/// How long the App Switcher gets to come up after Home was pressed twice.
const SWITCHER_LIMIT: Duration = Duration::from_secs(4);
const SWITCHER_POLL: Duration = Duration::from_millis(150);
const NO_SWITCHER: &str =
    "the App Switcher didn't show a card within 4 s: no app is open to list, or the press wasn't taken; read the screen before going on";

/// How often Notification Center or Control Center is swiped for, and how long each swipe gets.
const PANEL_TRIES: usize = 2;
const PANEL_LIMIT: Duration = Duration::from_secs(2);
const NO_PANEL: &str =
    "it didn't come up after two swipes: the device is locked, or something on the screen took them; read the screen before going on";

/// Whether `up` is true within `limit`; it is asked at least once.
fn comes_up(limit: Duration, mut up: impl FnMut() -> bool) -> bool {
    let until = Instant::now() + limit;
    loop {
        if up() {
            return true;
        }
        if Instant::now() >= until {
            return false;
        }
        std::thread::sleep(SWITCHER_POLL);
    }
}

/// Whether `shows` holds for what is on the screen; a failed read counts as not.
fn reads(s: &Session, udid: &str, shows: impl Fn(&Observation) -> bool) -> bool {
    let read = s.set().and_then(|set| crate::observe_ios::on_screen(set, udid));
    read.is_ok_and(|o| shows(&o))
}

/// Why `action` doesn't run on a device of `form`: iOS has no such action, or the device is a
/// watch, a TV or a headset, where only the Home button is the same.
fn global_refusal(action: &str, form: Option<FormFactor>) -> Result<(), String> {
    if ios_act::global(action, false).is_none() {
        return Err(coded(code::UNSUPPORTED, format!("`{action}`: {NO_GLOBAL}")));
    }
    if action != "home" && !matches!(form, Some(FormFactor::Phone | FormFactor::Tablet | FormFactor::Foldable)) {
        return Err(coded(code::UNSUPPORTED, format!("`{action}` runs on an iPhone or iPad; other Apple devices run home only")));
    }
    Ok(())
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
    fn voiceover_makes_the_press_a_double_tap_and_costs_nothing_when_off() {
        assert_eq!(touch(Some(false), || panic!("asked though the read said it is off")), Touch::Tap);
        for said in [Some(true), None] {
            assert_eq!(touch(said, || Ok((true, None))), Touch::DoubleTap);
            assert_eq!(touch(said, || Ok((false, None))), Touch::Tap, "switched on, but it doesn't run");
            let ignored = touch(said, || Ok((true, Some("started another way".into()))));
            assert_eq!(ignored, Touch::Nothing(format!("{NOT_SENT}: started another way")));
            assert!(matches!(touch(said, || Err("no launchctl".into())), Touch::Nothing(why) if why.contains("no launchctl")));
        }
    }

    #[test]
    fn a_panel_gets_its_time_to_come_up() {
        let mut reads = 0;
        let up = comes_up(Duration::from_secs(5), || {
            reads += 1;
            reads == 3
        });
        assert_eq!((up, reads), (true, 3), "read until it is there, and no longer");
        let mut reads = 0;
        let never = comes_up(Duration::ZERO, || {
            reads += 1;
            false
        });
        assert_eq!((never, reads), (false, 1), "read once, however short the time");
    }

    #[test]
    fn a_global_action_runs_where_the_device_has_it() {
        for action in ios_act::GLOBALS {
            assert_eq!(global_refusal(action, Some(FormFactor::Phone)), Ok(()));
            assert_eq!(global_refusal(action, Some(FormFactor::Foldable)), Ok(()), "an iPhone Duo is an iPhone");
            assert_eq!(global_refusal(action, Some(FormFactor::Watch)).is_ok(), action == "home", "{action}");
        }
        assert!(global_refusal("back", Some(FormFactor::Phone)).expect_err("back").starts_with("unsupported: "));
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
