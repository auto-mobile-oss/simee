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
//!
//! An explicit `backend: stock` is refused while TalkBack is on ([`refuse_stock`]).

use std::cell::{Cell, RefCell};

use serde_json::{Map, Value, json};
use sim_a11y::ios_act::MAX_HOLD_MS;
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

/// Refuses a `tap` or `type` for an element with an explicit `backend: stock` while TalkBack is on, before anything is read:
/// the stock read, `uiautomator dump`, restarts TalkBack, whose prompt may then cover the page, and the tap lands on that.
pub(crate) fn refuse_stock(s: &mut Session, platform: Platform, udid: &str, method: &str, p: &Value) -> Result<(), String> {
    stock_refusal(platform, method, p, || {
        let android = s.android.backend().clone();
        crate::talkback_stock::explores(&android.device(udid)?.adb(&android)?)
    })
}

/// [`refuse_stock`], with `on` asked only for a call that it is about.
fn stock_refusal(platform: Platform, method: &str, p: &Value, on: impl FnOnce() -> Result<bool, String>) -> Result<(), String> {
    if platform != Platform::Android || !matches!(method, "tap" | "type") || str_param(p, "backend") != Some("stock") {
        return Ok(());
    }
    match on() {
        Ok(false) => Ok(()),
        Ok(true) => Err(coded(
            code::UNSUPPORTED,
            format!(
                "`{method}` can't find its element by the stock path while TalkBack is on: `uiautomator dump` restarts TalkBack, which may \
                 put a prompt over the page. Nothing was sent: use backend auto or native"
            ),
        )),
        Err(e) => {
            Err(format!("{}: whether TalkBack is on, where backend stock can't be used, couldn't be read: {e}", sim_android::ui::NOT_SENT))
        }
    }
}

type Plain = fn(&mut Session, &str, &Value) -> Result<Value, String>;

/// Sends `method` by `plain`, a tap that is for an element by its reader's press instead.
pub(crate) fn send(s: &mut Session, method: &str, p: &Value, plain: Plain) -> Result<Value, String> {
    // Only the tap's: a recorded navigation graph reads the screen first, inside the same call.
    if method != "tap" {
        return plain(s, method, p);
    }
    let Some(aim) = take_aim() else { return plain(s, method, p) };
    let (platform, udid) = crate::methods::resolve(s, p)?;
    let android = (platform == Platform::Android).then(|| s.android.backend().clone());
    let touches = || match &android {
        Some(android) => android.device(&udid).is_ok_and(|d| d.check_display_input().is_ok()),
        None => true,
    };
    let runs = || match &android {
        Some(android) => crate::android_settings::talkback_runs(android, &android.device(&udid)?),
        None => crate::ios::voiceover_runs(&mut s.ios, p),
    };
    if !takes_it(aim.takes, touches, runs)? {
        return plain(s, method, p);
    }
    let acting = action(platform, &aim, p)?;
    let answer = plain(s, "act", &acting)?;
    let held = acting["action"] != "click";
    done(platform, &answer, || crate::screen_reader_nav::press_android(s, &udid, &aim.node, held))
}

/// Whether a reader takes the tap. Without simee's touch input (`touches`: a stock emulator, a phone) the tap is adb's
/// `input tap`, which goes past TalkBack to the app: it presses as it is. `runs` is asked where the read couldn't say.
fn takes_it(takes: Takes, touches: impl FnOnce() -> bool, runs: impl FnOnce() -> Result<bool, String>) -> Result<bool, String> {
    match takes {
        Takes::No => Ok(false),
        _ if !touches() => Ok(false),
        Takes::Yes => Ok(true),
        Takes::Unknown => runs().map_err(|e| format!("{}: whether a screen reader runs couldn't be read: {e}", sim_android::ui::NOT_SENT)),
    }
}

/// The `act` call that presses `aim` as the tap `p` would.
fn action(platform: Platform, aim: &Aim, p: &Value) -> Result<Value, String> {
    let mut call: Map<String, Value> = ["device", "platform", "set", "backend"]
        .into_iter()
        .filter_map(|k| p.get(k).filter(|v| !v.is_null()).map(|v| (k.to_owned(), v.clone())))
        .collect();
    let held = opt_u64(p, "hold_ms").filter(|ms| *ms >= LONG_PRESS_MS);
    if platform == Platform::Ios && held.is_some_and(|ms| ms > MAX_HOLD_MS) {
        return Err(format!("{}: with VoiceOver on, `hold_ms` is at most {MAX_HOLD_MS}", sim_android::ui::NOT_SENT));
    }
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
    Ok(Value::Object(call))
}

/// The tap's answer from `act`'s. `by_gesture` is Android's second way, for a node that refuses the action. A refused action
/// may have run all the same: only a node that a read shows as it was is `not sent`, any other is `ambiguous`.
fn done(platform: Platform, acted: &Value, by_gesture: impl FnOnce() -> Result<Pressed, String>) -> Result<Value, String> {
    let reader = if platform == Platform::Android { Reader::TalkBack } else { Reader::VoiceOver };
    let title = reader.title();
    let nothing = |why: &str| Err(format!("{}: {title} is on, where one tap only selects: {why}", sim_android::ui::NOT_SENT));
    let unsure = |why: &str| Err(coded(code::AMBIGUOUS, format!("{title} is on, and the element may or may not have been pressed: {why}")));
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
        let why = str_param(acted, "no_tap").unwrap_or("the app refused the action on the element");
        if acted.get("may_have_run") == Some(&json!(true)) {
            return unsure(why);
        }
        if platform == Platform::Ios {
            return nothing(why);
        }
        let refused = |why: &str| format!("the app refused the action on the element, and no gesture was sent: {why}");
        match by_gesture() {
            Ok(Pressed::Sent(_)) => {
                said["via"] = json!("gesture");
                said["gesture"] = json!("double_tap");
            }
            Ok(Pressed::Nothing(why)) => return nothing(&refused(&why)),
            Ok(Pressed::Unsure(why)) => return unsure(&refused(&why)),
            Err(e) => return unsure(&e),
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

/// The error of a tap whose action the app refused, with `pressed` after it: for the plan runner's tests.
#[cfg(test)]
pub(crate) fn refused_error(pressed: Pressed) -> String {
    done(Platform::Android, &json!({"accepted": false, "action": "click"}), || Ok(pressed)).expect_err("not pressed")
}

#[cfg(test)]
#[path = "reader_press_tests.rs"]
mod tests;
