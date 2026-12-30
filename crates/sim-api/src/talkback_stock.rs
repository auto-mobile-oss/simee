//! `screen_reader_nav`'s stock path on Android (#5993): TalkBack's gestures through the guest's own `uinput` command, a
//! virtual touch screen for the time of the call.
//!
//! Not `adb shell input`: the events it injects skip the accessibility input filter, where TalkBack takes touches. On an
//! Android 16 emulator with TalkBack on, `input swipe` left the focus where it was and `input tap` pressed the
//! control under it, as with TalkBack off (so a stock tap needs no gesture of the reader's). `sendevent` on the
//! device's own touch screen is refused to the shell user. A `uinput` flick moved the focus when it had
//! one or two moves between its ends (20 of 20 on simee's emulator and on Google's); with four it did on simee's only, and
//! with six on neither, whatever the time. Its double tap never pressed, whatever the time between the taps (60 to 150 ms), so
//! `activate` has no stock path.
//!
//! No stock command says which element has the focus: `dumpsys accessibility` names its window only, and `uiautomator
//! dump` has no attribute for it and restarts TalkBack. So the answer says what was sent and that nothing confirms it.

use std::time::Duration;

use serde_json::{Value, json};
use sim_a11y::screen_reader::{Gesture, Reader, Toward};
use sim_android::apps::Adb;
use sim_core::rotation::Rotation;

use crate::observe::{code, coded};
use crate::screen_reader_nav::SCROLL_MS;

/// The virtual touch screen's size: it covers the display whatever that is.
const SIDE: u32 = 10_000;
/// How long the guest gets to find the new touch screen before it is touched.
const READY_MS: u64 = 1500;
/// Between two of a call's gestures, and after the last: TalkBack moves and speaks.
const REST_MS: u64 = 700;
/// Between two of a swipe's moves.
const STEP_MS: u64 = 20;
/// A flick's moves: TalkBack doesn't take one with many (above).
const FLICK_STEPS: u64 = 2;
/// Between two fingers, of the width.
const SPREAD: f64 = 0.2;

pub(crate) const UNCONFIRMED: &str = "no stock command says which element has TalkBack's focus, so whether it moved isn't confirmed: \
                                      use backend native, or observe";

/// A swipe: how many fingers, and where to.
type Swipe = (u32, Toward);

/// The swipe `gesture` is, or why it has no stock path, for the action named `action`.
pub(crate) fn check(gesture: Option<Gesture>, action: &str) -> Result<Swipe, String> {
    let why = match gesture {
        Some(Gesture::Swipe { fingers, toward }) => return Ok((fingers, toward)),
        Some(_) => {
            "is a double tap, which TalkBack doesn't take from the device's `uinput` command (tried on Android 16): use backend native with via action"
        }
        None => "is an accessibility action here, which no stock command performs: use backend native",
    };
    Err(coded(code::UNSUPPORTED, format!("`{action}` {why}")))
}

/// One finger's place, and what it does there.
#[derive(Clone, Copy, PartialEq)]
enum Finger {
    Down,
    Move,
    Up,
}

/// One frame of touch events: every finger of `at` (fractions of the upright screen) doing the same.
fn frame(at: &[(f64, f64)], does: Finger, turn: Rotation) -> String {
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
    format!(r#"{{"id":1,"command":"inject","events":{}}}"#, json!(events))
}

fn delay(ms: u64) -> String {
    format!(r#"{{"id":1,"command":"delay","duration":{ms}}}"#)
}

/// The commands of one swipe on a screen turned `turn`.
fn strokes((fingers, toward): Swipe, turn: Rotation) -> Vec<String> {
    let (from, to) = match toward {
        Toward::Right => ((0.3, 0.5), (0.7, 0.5)),
        Toward::Left => ((0.7, 0.5), (0.3, 0.5)),
        Toward::Down => ((0.5, 0.3), (0.5, 0.7)),
        Toward::Up => ((0.5, 0.7), (0.5, 0.3)),
    };
    let steps = if fingers == 1 { FLICK_STEPS } else { SCROLL_MS / STEP_MS };
    let at = |step: u64| -> Vec<(f64, f64)> {
        let part = step as f64 / steps as f64;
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

/// The guest shell's script: one `uinput` that makes the touch screen, `swipe` `count` times, and is gone.
/// The guest ends it after `limit_s`, so one the host gave up on makes no more of them.
fn script(swipe: Swipe, count: u64, turn: Rotation, limit_s: u64) -> String {
    let abs = |(code, maximum): (u32, u32)| {
        format!(r#"{{"code":{code},"info":{{"value":0,"minimum":0,"maximum":{maximum},"fuzz":0,"flat":0,"resolution":0}}}}"#)
    };
    // UI_SET_EVBIT key and abs, UI_SET_KEYBIT BTN_TOUCH, UI_SET_ABSBIT, UI_SET_PROPBIT INPUT_PROP_DIRECT. Written out, since
    // `uinput` reads as it goes and refuses a `data` before its `type`, the order `json!` gives.
    let bits = r#"[{"type":100,"data":[1,3]},{"type":101,"data":[330]},{"type":103,"data":[47,53,54,57,58]},{"type":110,"data":[1]}]"#;
    let axes = [(47, 9), (53, SIDE - 1), (54, SIDE - 1), (57, 65535), (58, 255)].map(abs).join(",");
    let mut lines = vec![
        format!(
            r#"{{"id":1,"command":"register","name":"simee touch","vid":6353,"pid":43981,"bus":"usb","configuration":{bits},"abs_info":[{axes}]}}"#
        ),
        delay(READY_MS),
    ];
    for _ in 0..count {
        lines.extend(strokes(swipe, turn));
        lines.push(delay(REST_MS));
    }
    format!(
        "command -v uinput >/dev/null || {{ echo {MISSING}; exit 1; }}\ntimeout {limit_s} uinput - <<'SIMEE'\n{}\nSIMEE",
        lines.join("\n")
    )
}

/// What the script prints on a guest without the command.
const MISSING: &str = "simee-no-uinput";

/// Makes the swipe `count` times on the device `adb` reaches, and answers what was sent.
pub(crate) fn run(adb: &Adb, swipe: Swipe, action: &str, count: u64) -> Result<Value, String> {
    let gesture = Gesture::Swipe { fingers: swipe.0, toward: swipe.1 };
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
    let (ok, text) = adb.shell_output(&script(swipe, count, turn, guest_s), limit).map_err(|e| unsure(&e))?;
    sent(ok, &text, guest_s, unsure)?;
    let mut out = json!({
        "reader": Reader::TalkBack.as_str(), "action": action, "via": "gesture", "gesture": gesture.name(), "count": count, "sent": count,
        "moves": null, "moved": null, "focused": null, "focus_error": UNCONFIRMED,
    });
    if swipe.0 > 1 {
        out["changed"] = Value::Null;
    }
    Ok(out)
}

/// Whether a reader takes the touches of the device `adb` reaches.
pub(crate) fn explores(adb: &Adb) -> Result<bool, String> {
    let (_, state) = adb.shell_output("dumpsys accessibility", adb.deadlines.query)?;
    touch_exploration(&state).ok_or_else(|| UNREAD.to_owned())
}

const UNREAD: &str = "`dumpsys accessibility` doesn't say whether TalkBack takes touches";

/// The same from `dumpsys accessibility`; `None` when it doesn't say.
fn touch_exploration(dumpsys: &str) -> Option<bool> {
    let on = dumpsys.contains("touchExplorationEnabled=true");
    (on || dumpsys.contains("touchExplorationEnabled=false")).then_some(on)
}

/// Refuses a gesture that no reader would take, by `dumpsys accessibility`.
fn takes_touches(dumpsys: &str) -> Result<(), String> {
    match touch_exploration(dumpsys) {
        Some(true) => Ok(()),
        Some(false) => Err(
            "TalkBack is off, so nothing was sent: its gestures would be plain touches in the app. Turn it on with `accessibility {talkback: true}`"
                .to_owned(),
        ),
        None => Err(format!("{UNREAD}, so nothing was sent")),
    }
}

/// `uinput` prints nothing when all went well, and nothing when the guest's `timeout` stops it after `limit_s`.
fn sent(ok: bool, text: &str, limit_s: u64, unsure: impl Fn(&str) -> String) -> Result<(), String> {
    let text = text.trim();
    if text.contains(MISSING) {
        return Err(coded(code::UNSUPPORTED, "this device has no `uinput` command, the only stock one whose touches reach TalkBack"));
    }
    match text.lines().next() {
        None if ok => Ok(()),
        None => Err(unsure(&format!("it printed nothing, as when it is stopped at its time limit of {limit_s} s"))),
        Some(line) => Err(unsure(line)),
    }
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
        let right = (1, Toward::Right);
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
        let next = script((1, Toward::Right), 3, Rotation::Deg0, 9);
        assert_eq!((next.matches("register").count(), touched(&next).1), (1, 3));
        let (at, lifts) = touched(&script((2, Toward::Up), 1, Rotation::Deg0, 9));
        assert_eq!((&at[..2], lifts), ([(0, 4000, 7000), (1, 6000, 7000)].as_slice(), 2));
        assert_eq!(&at[at.len() - 2..], [(0, 4000, 3000), (1, 6000, 3000)]);
    }

    /// What `uinput` on Android 16 took: another order of the members failed, and a flick of more moves did nothing.
    #[test]
    fn the_script_is_the_one_that_moved_talkback() {
        let next = script((1, Toward::Right), 1, Rotation::Deg0, 9);
        let lines: Vec<&str> = next.lines().filter(|l| l.starts_with('{')).collect();
        assert!(lines.iter().all(|l| l.starts_with(r#"{"id":1,"command":""#)), "{next}");
        assert!(lines[0].contains(r#""configuration":[{"type":100,"data":[1,3]}"#), "{}", lines[0]);
        let lifted = lines.iter().position(|l| l.contains("[3,47,0,3,57,-1,1,330,0,0,0,0]")).expect("the lift");
        // The touch and two moves, 20 ms after each.
        let delays = lines[2..lifted].iter().filter(|l| **l == r#"{"id":1,"command":"delay","duration":20}"#).count();
        assert_eq!((lifted - 2, delays), (6, 3), "{next}");
    }

    #[test]
    fn only_swipes_have_a_stock_path() {
        assert_eq!(check(Some(Gesture::Swipe { fingers: 2, toward: Toward::Up }), "scroll_forward"), Ok((2, Toward::Up)));
        for (gesture, action, says) in
            [(None, "first", "accessibility action"), (Some(Gesture::DoubleTap), "activate", "use backend native with via action")]
        {
            let e = check(gesture, action).expect_err("no stock path");
            assert!(e.starts_with("unsupported: ") && e.contains(&format!("`{action}`")) && e.contains(says), "{e}");
        }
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
        assert_eq!(sent(true, "\n", 9, unsure), Ok(()));
        assert!(sent(false, "simee-no-uinput", 9, unsure).is_err_and(|e| e.starts_with("unsupported: ")));
        assert_eq!(sent(false, "Error: bad event\nat x", 9, unsure), Err("unsure: Error: bad event".into()));
        assert!(sent(false, "", 9, unsure).is_err_and(|e| e.starts_with("unsure: ") && e.contains("time limit of 9 s")));
    }
}
