//! `screen_reader_nav`'s stock path on Android (#5993): TalkBack's gestures through the guest's own `uinput` command, a
//! virtual touch screen for the time of the call.
//!
//! Not `adb shell input`: the events it injects skip the accessibility input filter, where TalkBack takes touches. On an
//! Android 16 emulator with TalkBack on, `input swipe` left the focus where it was and `input tap` pressed the
//! control under it, as with TalkBack off (so the stock `tap` and `act` need nothing for it). `sendevent` on the
//! device's own touch screen is refused to the shell user. A `uinput` flick moved the focus.
//!
//! No stock command says which element has the focus: `dumpsys accessibility` names its window only, and `uiautomator
//! dump` has no attribute for it and restarts TalkBack. So the answer says what was sent and that nothing confirms it.

use std::time::Duration;

use serde_json::{Value, json};
use sim_a11y::screen_reader::{Gesture, Reader, Toward};
use sim_android::apps::Adb;
use sim_core::rotation::Rotation;

use crate::observe::{code, coded};
use crate::screen_reader_nav::{FLICK_MS, SCROLL_MS, TAP_GAP, TAP_HOLD_MS};

/// The virtual touch screen's size: it covers the display whatever that is.
const SIDE: u32 = 10_000;
/// How long the guest gets to find the new touch screen before it is touched.
const READY_MS: u64 = 1500;
/// Between two of a call's gestures, and after the last: TalkBack moves and speaks.
const REST_MS: u64 = 700;
/// Between two of a swipe's moves.
const STEP_MS: u64 = 20;
/// Between two fingers, of the width.
const SPREAD: f64 = 0.2;

pub(crate) const UNCONFIRMED: &str = "no stock command says which element has TalkBack's focus, so whether it moved isn't confirmed: \
                                      use backend native, or observe";

/// Why `gesture` has no stock path, for the action named `action`.
pub(crate) fn check(gesture: Option<Gesture>, action: &str) -> Result<Gesture, String> {
    gesture.ok_or_else(|| {
        coded(code::UNSUPPORTED, format!("`{action}` is an accessibility action here, which no stock command performs: use backend native"))
    })
}

/// One finger's place, and what it does there.
#[derive(Clone, Copy, PartialEq)]
enum Finger {
    Down,
    Move,
    Up,
}

/// One frame of touch events: every finger of `at` (fractions of the upright screen) doing the same.
fn frame(at: &[(f64, f64)], does: Finger, turn: Rotation) -> Value {
    let mut events: Vec<i64> = Vec::new();
    for (slot, (x, y)) in (0..).zip(at) {
        // ABS_MT_SLOT; then the tracking id, the point and the pressure.
        events.extend([3, 47, slot]);
        match does {
            Finger::Up => events.extend([3, 57, -1]),
            Finger::Down | Finger::Move => {
                if does == Finger::Down {
                    events.extend([3, 57, 100 + slot]);
                }
                let (x, y) = turn.upright_to_panel((x * f64::from(SIDE), y * f64::from(SIDE)), (SIDE, SIDE));
                let on = |v: f64| (v.round() as i64).clamp(0, i64::from(SIDE) - 1);
                events.extend([3, 53, on(x), 3, 54, on(y), 3, 58, 50]);
            }
        }
    }
    // BTN_TOUCH as the first finger lands and the last lifts, then SYN_REPORT.
    if does != Finger::Move {
        events.extend([1, 330, i64::from(does == Finger::Down)]);
    }
    events.extend([0, 0, 0]);
    json!({"id": 1, "command": "inject", "events": events})
}

fn delay(ms: u64) -> Value {
    json!({"id": 1, "command": "delay", "duration": ms})
}

/// The commands of one `gesture` on a screen turned `turn`.
fn strokes(gesture: Gesture, turn: Rotation) -> Vec<Value> {
    let (fingers, from, to, ms) = match gesture {
        Gesture::Swipe { fingers, toward } => {
            let (from, to) = match toward {
                Toward::Right => ((0.3, 0.5), (0.7, 0.5)),
                Toward::Left => ((0.7, 0.5), (0.3, 0.5)),
                Toward::Down => ((0.5, 0.3), (0.5, 0.7)),
                Toward::Up => ((0.5, 0.7), (0.5, 0.3)),
            };
            (fingers, from, to, if fingers == 1 { FLICK_MS } else { SCROLL_MS })
        }
        // TalkBack takes these anywhere on the screen.
        Gesture::TopTap { fingers } => (fingers, (0.5, 0.25), (0.5, 0.25), 0),
        Gesture::DoubleTap | Gesture::DoubleTapHold { .. } => {
            let second = if let Gesture::DoubleTapHold { ms } = gesture { ms } else { TAP_HOLD_MS };
            let tap = |ms| [frame(&[(0.5, 0.5)], Finger::Down, turn), delay(ms), frame(&[(0.5, 0.5)], Finger::Up, turn)];
            let mut out = tap(TAP_HOLD_MS).to_vec();
            out.push(delay(TAP_GAP.as_millis() as u64));
            out.extend(tap(second));
            return out;
        }
    };
    let steps = ms / STEP_MS;
    let at = |step: u64| -> Vec<(f64, f64)> {
        let part = if steps == 0 { 0.0 } else { step as f64 / steps as f64 };
        let middle = f64::from(fingers.saturating_sub(1)) / 2.0;
        let x = from.0 + (to.0 - from.0) * part;
        (0..fingers).map(|f| (x + (f64::from(f) - middle) * SPREAD, from.1 + (to.1 - from.1) * part)).collect()
    };
    let mut out = vec![frame(&at(0), Finger::Down, turn), delay(STEP_MS)];
    for step in 1..=steps {
        out.extend([frame(&at(step), Finger::Move, turn), delay(STEP_MS)]);
    }
    out.push(frame(&at(steps), Finger::Up, turn));
    out
}

/// The guest shell's script: one `uinput` that makes the touch screen, `gesture` `count` times, and is gone.
/// The guest ends it after `limit_s`, so one the host gave up on makes no more of them.
fn script(gesture: Gesture, count: u64, turn: Rotation, limit_s: u64) -> String {
    let abs = |code: u32, maximum: u32| json!({"code": code, "info": {"value": 0, "minimum": 0, "maximum": maximum, "fuzz": 0, "flat": 0, "resolution": 0}});
    // UI_SET_EVBIT key and abs, UI_SET_KEYBIT BTN_TOUCH, UI_SET_ABSBIT, UI_SET_PROPBIT INPUT_PROP_DIRECT.
    let mut lines = vec![
        json!({"id": 1, "command": "register", "name": "simee touch", "vid": 6353, "pid": 43981, "bus": "usb",
            "configuration": [{"type": 100, "data": [1, 3]}, {"type": 101, "data": [330]}, {"type": 103, "data": [47, 53, 54, 57, 58]}, {"type": 110, "data": [1]}],
            "abs_info": [abs(47, 9), abs(53, SIDE - 1), abs(54, SIDE - 1), abs(57, 65535), abs(58, 255)]}),
        delay(READY_MS),
    ];
    for _ in 0..count {
        lines.extend(strokes(gesture, turn));
        lines.push(delay(REST_MS));
    }
    let lines: Vec<String> = lines.iter().map(Value::to_string).collect();
    format!(
        "command -v uinput >/dev/null || {{ echo {MISSING}; exit 1; }}\ntimeout {limit_s} uinput - <<'SIMEE'\n{}\nSIMEE",
        lines.join("\n")
    )
}

/// What the script prints on a guest without the command.
const MISSING: &str = "simee-no-uinput";

/// Makes `gesture` `count` times on the device `adb` reaches, and answers what was sent.
pub(crate) fn run(adb: &Adb, gesture: Gesture, action: &str, count: u64) -> Result<Value, String> {
    // With TalkBack off the gestures would be plain touches in the app.
    let (_, state) = adb.shell_output("dumpsys accessibility", adb.deadlines.query)?;
    takes_touches(&state)?;
    let turn = adb
        .window_state(adb.deadlines.query)
        .and_then(|w| w.rotation)
        .ok_or("the display's rotation can't be read, so nothing was sent: which way a swipe goes depends on it")?;
    let guest_s = 5 + (READY_MS + count * (REST_MS + 2 * SCROLL_MS)).div_ceil(1000);
    let limit = Duration::from_secs(guest_s) + adb.deadlines.query;
    let unsure = |why: &str| coded(code::AMBIGUOUS, format!("TalkBack's gesture may or may not have been made: `uinput` failed: {why}"));
    let (ok, text) = adb.shell_output(&script(gesture, count, turn, guest_s), limit).map_err(|e| unsure(&e))?;
    sent(ok, &text, unsure)?;
    let mut out = json!({
        "reader": Reader::TalkBack.as_str(), "action": action, "via": "gesture", "gesture": gesture.name(), "count": count, "sent": count,
        "moves": null, "moved": null, "focused": null, "focus_error": UNCONFIRMED,
    });
    if !matches!(gesture, Gesture::Swipe { fingers: 1, .. }) {
        out["changed"] = Value::Null;
    }
    Ok(out)
}

/// Whether a reader takes the touches, from `dumpsys accessibility`.
fn takes_touches(dumpsys: &str) -> Result<(), String> {
    if dumpsys.contains("touchExplorationEnabled=true") {
        return Ok(());
    }
    Err(if dumpsys.contains("touchExplorationEnabled=") {
        "TalkBack is off, so nothing was sent: its gestures would be plain touches in the app. Turn it on with `accessibility {talkback: true}`".to_owned()
    } else {
        "`dumpsys accessibility` doesn't say whether TalkBack takes touches, so nothing was sent".to_owned()
    })
}

/// `uinput` prints nothing when all went well.
fn sent(ok: bool, text: &str, unsure: impl Fn(&str) -> String) -> Result<(), String> {
    let text = text.trim();
    if text.contains(MISSING) {
        return Err(coded(code::UNSUPPORTED, "this device has no `uinput` command, the only stock one whose touches reach TalkBack"));
    }
    if ok && text.is_empty() { Ok(()) } else { Err(unsure(text.lines().next().unwrap_or("it printed nothing"))) }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The points a script touches, in order, as `(slot, x, y)`, and how often a finger lifts.
    fn touched(script: &str) -> (Vec<(i64, i64, i64)>, usize) {
        let (mut at, mut lifts) = (Vec::new(), 0);
        for line in script.lines().filter(|l| l.contains("inject")) {
            let v: Value = serde_json::from_str(line).expect("a JSON line");
            let e: Vec<i64> = v["events"].as_array().expect("events").iter().filter_map(Value::as_i64).collect();
            let (mut slot, mut x) = (0, 0);
            for t in e.chunks(3) {
                match t {
                    [3, 47, s] => slot = *s,
                    [3, 53, v] => x = *v,
                    [3, 54, y] => at.push((slot, x, *y)),
                    [3, 57, -1] => lifts += 1,
                    _ => {}
                }
            }
        }
        (at, lifts)
    }

    #[test]
    fn a_flick_goes_the_way_the_upright_screen_shows_however_the_display_is_turned() {
        let right = Gesture::Swipe { fingers: 1, toward: Toward::Right };
        for (turn, from, to) in [(Rotation::Deg0, (3000, 5000), (7000, 5000)), (Rotation::Deg180, (7000, 5000), (3000, 5000))] {
            let (at, lifts) = touched(&script(right, 1, turn, 9));
            assert_eq!((at[0], at[at.len() - 1], lifts), ((0, from.0, from.1), (0, to.0, to.1), 1), "{turn:?}");
        }
        // Turned a quarter clockwise to show upright, the panel's top is the screen's right.
        for (turn, y) in [(Rotation::Deg90, -4000), (Rotation::Deg270, 4000)] {
            let (at, _) = touched(&script(right, 1, turn, 9));
            let (first, last) = (at[0], at[at.len() - 1]);
            assert!(first.1 == last.1 && last.2 - first.2 == y, "along the panel's height: {turn:?} {at:?}");
        }
    }

    #[test]
    fn a_count_is_one_touch_screen_and_a_scroll_two_fingers() {
        let next = script(Gesture::Swipe { fingers: 1, toward: Toward::Right }, 3, Rotation::Deg0, 9);
        assert_eq!((next.matches("register").count(), touched(&next).1), (1, 3));
        let (at, lifts) = touched(&script(Gesture::Swipe { fingers: 2, toward: Toward::Up }, 1, Rotation::Deg0, 9));
        assert_eq!((&at[..2], lifts), ([(0, 4000, 7000), (1, 6000, 7000)].as_slice(), 2));
        assert_eq!(&at[at.len() - 2..], [(0, 4000, 3000), (1, 6000, 3000)]);
        let (at, lifts) = touched(&script(Gesture::DoubleTap, 1, Rotation::Deg0, 9));
        assert_eq!((at, lifts), (vec![(0, 5000, 5000); 2], 2));
    }

    #[test]
    fn nothing_is_sent_with_the_reader_off_or_unread() {
        assert_eq!(takes_touches("User state[\n attributes:{id=0, touchExplorationEnabled=true, x=1}"), Ok(()));
        assert!(takes_touches("{id=0, touchExplorationEnabled=false}").is_err_and(|e| e.contains("TalkBack is off, so nothing was sent")));
        assert!(takes_touches("").is_err_and(|e| e.contains("doesn't say") && e.contains("nothing was sent")));
    }

    #[test]
    fn what_uinput_prints_is_read_as_what_was_sent() {
        let unsure = |why: &str| format!("unsure: {why}");
        assert_eq!(sent(true, "\n", unsure), Ok(()));
        assert!(sent(false, "simee-no-uinput", unsure).is_err_and(|e| e.starts_with("unsupported: ")));
        assert_eq!(sent(false, "Error: bad event\nat x", unsure), Err("unsure: Error: bad event".into()));
        assert!(check(None, "first").is_err_and(|e| e.starts_with("unsupported: ") && e.contains("`first`")));
    }
}
