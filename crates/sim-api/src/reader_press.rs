//! A `tap` for an element while a screen reader takes the touches (#6066): one tap would only put TalkBack's or
//! VoiceOver's focus on it, so the element is pressed as `act click` presses it.
//!
//! - A tap in pixels stays a tap. The caller that found an element for it (`by_selector`'s one tap, which `tap
//!   {selector}`, `ensure_checked` and `type {selector}` share, and `plan_run`) hands the element over as an [`Aim`]
//!   around the call ([`with_aim`]), as it does the screen it was found in (`act_around::with_found`).
//! - Whether a reader takes the touches is said by the read that found the element ([`note`], [`last`]): iOS's helper
//!   answers VoiceOver's switch with every read, simee's Android reader a touch-exploring service with each `observe`.
//!   With none there is no aim, so the tap goes out as ever: no other input, read or call.
//! - The press is sent once. An action the app took, or a gesture that was sent, is the answer's `screen_reader`, for which
//!   `retry_if_no_change` sends nothing again; one that may have landed is `ambiguous`; one that didn't go out is an
//!   error that says `not sent`.
//!
//! Android: the click action on the node, AutoMobile's way (`TalkBackTapStrategy`), and for a node that refuses it
//! TalkBack's focus and double tap (`screen_reader_nav::press_android`). iOS: `act click`, VoiceOver's double tap for an
//! app that refuses the action included (`ios::act_node`). A tap held for [`LONG_PRESS_MS`] or more is a long press:
//! `long_click`, or iOS's `press_and_hold`.

use std::cell::{Cell, RefCell};

use serde_json::{Map, Value, json};
use sim_a11y::screen_reader::Reader;
use sim_a11y::wire::ObserveFrame;
use sim_core::platform::Platform;

use crate::Session;
use crate::observe::{code, coded};
use crate::params::{opt_u64, str_param};
use crate::screen_reader_nav::{Pressed, Refused};

/// A press held this long is a long press (Android's `ViewConfiguration`, iOS's `UILongPressGestureRecognizer`).
const LONG_PRESS_MS: u64 = 500;

/// Whether a screen reader takes the touches.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Takes {
    /// None does, as far as the read says.
    #[default]
    No,
    Yes,
    /// The read couldn't tell.
    Unknown,
}

thread_local! {
    static LAST: Cell<Takes> = const { Cell::new(Takes::No) };
    static AIM: RefCell<Option<Aim>> = const { RefCell::new(None) };
}

/// What the read this thread just made of a device says.
pub(crate) fn note(takes: Takes) {
    LAST.set(takes);
}

/// [`note`] from an Android `observe`: the server's member is taken out of the frame.
pub(crate) fn note_android(frame: &mut Value) {
    let said = frame.as_object_mut().and_then(|o| o.remove("touch_exploration"));
    note(match said {
        None => Takes::No,
        Some(Value::Bool(on)) => [Takes::No, Takes::Yes][usize::from(on)],
        Some(_) => Takes::Unknown,
    });
}

/// What the last read on this thread said.
pub(crate) fn last() -> Takes {
    LAST.get()
}

/// The element a tap is for, as the read it was found in shows it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Aim {
    window: i64,
    key: String,
    /// What the node must still show (`act`'s `expect`).
    expect: Value,
    node: Refused,
    takes: Takes,
}

impl Aim {
    /// The node `key` of `window` in `frame`, which this thread just read; `None` when no reader takes the touches.
    pub(crate) fn of(frame: &ObserveFrame, window: i64, key: &str) -> Option<Aim> {
        let takes = last();
        if takes == Takes::No {
            return None;
        }
        let root = frame.windows.iter().find(|w| w.id == window)?.root.as_ref()?;
        let n = root.walk().into_iter().find(|n| n.key == key)?;
        Some(Aim {
            window,
            key: key.to_owned(),
            expect: json!({"label": n.label, "identifier": n.identifier}),
            node: Refused::of(frame, window, key, None).ok()?,
            takes,
        })
    }
}

/// Runs `f` with `aim` for the `tap` it makes (taken by that tap, or dropped with `f`).
pub(crate) fn with_aim<T>(aim: Option<Aim>, f: impl FnOnce() -> T) -> T {
    struct Restore(Option<Aim>);
    impl Drop for Restore {
        fn drop(&mut self) {
            AIM.set(self.0.take());
        }
    }
    let _restore = Restore(AIM.replace(aim));
    f()
}

pub(crate) fn take_aim() -> Option<Aim> {
    AIM.take()
}

/// Whether a tap's `answer` is a reader's press, which is never sent twice.
pub(crate) fn pressed_by(answer: &Value) -> bool {
    answer.get("screen_reader").is_some()
}

type Plain = fn(&mut Session, &str, &Value) -> Result<Value, String>;

/// Sends `method` by `plain`, a tap that is for an element by its reader's press instead.
pub(crate) fn send(s: &mut Session, method: &str, p: &Value, plain: Plain) -> Result<Value, String> {
    // Not only for a tap: an aim is never left for a later call.
    let Some(aim) = take_aim().filter(|_| method == "tap") else { return plain(s, method, p) };
    let (platform, udid) = crate::methods::resolve(s, p)?;
    if aim.takes == Takes::Unknown && !runs(s, platform, &udid)? {
        return plain(s, method, p);
    }
    let answer = plain(s, "act", &action(platform, &aim, p))?;
    done(platform, &answer, || crate::screen_reader_nav::press_android(s, &udid, &aim.node))
}

/// Whether the reader runs, where the read couldn't say.
fn runs(s: &mut Session, platform: Platform, udid: &str) -> Result<bool, String> {
    if platform == Platform::Ios {
        // `act` asks for itself.
        return Ok(true);
    }
    let android = s.android.backend().clone();
    let d = android.device(udid)?;
    crate::android_settings::talkback_runs(&android, &d)
        .map_err(|e| format!("{}: whether TalkBack runs couldn't be read: {e}", sim_android::ui::NOT_SENT))
}

/// The `act` call that presses `aim` as the tap `p` would.
fn action(platform: Platform, aim: &Aim, p: &Value) -> Value {
    let mut call: Map<String, Value> = ["device", "platform", "set", "backend"]
        .into_iter()
        .filter_map(|k| p.get(k).filter(|v| !v.is_null()).map(|v| (k.to_owned(), v.clone())))
        .collect();
    let held = opt_u64(p, "hold_ms").filter(|ms| *ms >= LONG_PRESS_MS);
    let (name, args) = match (held, platform) {
        (None, _) => ("click", Value::Null),
        (Some(_), Platform::Android) => ("long_click", Value::Null),
        (Some(ms), Platform::Ios) => ("press_and_hold", json!({"duration_ms": ms})),
    };
    call.extend([
        ("window".to_owned(), json!(aim.window)),
        ("key".to_owned(), json!(aim.key)),
        ("action".to_owned(), json!(name)),
        ("expect".to_owned(), aim.expect.clone()),
    ]);
    if !args.is_null() {
        call.insert("args".into(), args);
    }
    Value::Object(call)
}

/// The tap's answer from `act`'s. `by_gesture` is Android's second way, for a node that refuses the click.
fn done(platform: Platform, acted: &Value, by_gesture: impl FnOnce() -> Result<Pressed, String>) -> Result<Value, String> {
    let reader = if platform == Platform::Android { Reader::TalkBack } else { Reader::VoiceOver };
    let title = reader.title();
    let nothing = |why: &str| Err(format!("{}: {title} is on, where one tap only selects: {why}", sim_android::ui::NOT_SENT));
    let gesture = acted.get("gesture").filter(|g| !g.is_null());
    let mut said = json!({"reader": reader.as_str(), "via": "action"});
    let accepted = acted.get("accepted") == Some(&json!(true));
    let mut out = Map::new();
    if accepted && gesture.is_none() && str_param(acted, "via") == Some("hid") {
        // The reader went off in between, and `act` tapped.
        return Ok(Value::Object(out));
    }
    if let Some(gesture) = gesture.filter(|_| accepted) {
        said["via"] = json!("gesture");
        said["gesture"] = gesture.clone();
    } else if !accepted {
        if let Some(why) = str_param(acted, "no_tap") {
            return nothing(why);
        }
        if platform == Platform::Ios || acted.get("action") != Some(&json!("click")) {
            return nothing("the app refused the action on the element");
        }
        match by_gesture() {
            Ok(Pressed::Sent(_)) => {
                said["via"] = json!("gesture");
                said["gesture"] = json!("double_tap");
            }
            Ok(Pressed::Nothing(why)) => return nothing(&format!("the app refused the click action, and no double tap was sent: {why}")),
            Err(e) => {
                return Err(coded(code::AMBIGUOUS, format!("{title}'s double tap on the element may or may not have pressed: {e}")));
            }
        }
    }
    out.insert("screen_reader".into(), said);
    for k in ["backend_used", "fallback_reason"] {
        if let Some(v) = acted.get(k) {
            out.insert(k.into(), v.clone());
        }
    }
    Ok(Value::Object(out))
}

#[cfg(test)]
#[path = "reader_press_tests.rs"]
mod tests;
