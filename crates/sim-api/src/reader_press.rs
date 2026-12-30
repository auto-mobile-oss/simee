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
//!
//! `set_ui_state`, `share_sheet` and `notification` tap elements they found themselves (#6161): each such tap goes through
//! [`Press`], which hands over the aim. What has no element, a drag or a tap beside a sheet, goes through [`by_touch`],
//! which refuses it while a reader takes the touches: a reader would take it as its own gesture.

use std::cell::{Cell, RefCell};

use serde_json::{Map, Value, json};
use sim_a11y::Role;
use sim_a11y::ios_act::MAX_HOLD_MS;
use sim_a11y::screen_reader::Reader;
use sim_a11y::wire::{Node, ObserveFrame};
use sim_core::platform::Platform;

use crate::Session;
use crate::by_selector::Io;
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
    /// What the touches sent now are for, when they are for no element ([`by_touch`]).
    static TOUCH: Cell<Option<&'static str>> = const { Cell::new(None) };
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

/// `observe`'s answer, with what it says of a reader in [`last`]. A stock read that stood in for the native one doesn't say:
/// a tap after it asks the device.
pub(crate) fn read(io: &mut dyn Io) -> Result<Value, String> {
    note(Takes::No);
    let frame = io.observe()?;
    if last() == Takes::No && frame.get("fallback_reason").is_some_and(|why| !why.is_null()) {
        note(Takes::Unknown);
    }
    Ok(frame)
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
        let n = if frame.platform == "ios" { spoken(frame, window, root, n).unwrap_or(n) } else { n };
        Some(Aim {
            window,
            key: n.key.clone(),
            expect: json!({"label": n.label, "identifier": n.identifier}),
            node: Refused::of(frame, window, &n.key, None).ok()?,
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

/// How a tap on an element that a method found goes out, from the read it was found in.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Press {
    /// No reader takes the touches: a tap.
    Touch,
    Aimed(Box<Aim>),
    /// One may, and the element can't be named for it.
    Unnamed,
}

impl Press {
    /// For the node `key` of `window` in `frame`, which this thread just read.
    pub(crate) fn of(frame: &ObserveFrame, window: i64, key: &str) -> Press {
        if last() == Takes::No {
            return Press::Touch;
        }
        let root = frame.windows.iter().find(|w| w.id == window).and_then(|w| w.root.as_ref());
        // A tap on Android goes to the view around a text that takes it; iOS's `act` finds that one itself.
        let owner = root.filter(|_| frame.platform == "android").and_then(|r| owner(r, key)).map_or(key, |n| &n.key);
        Aim::of(frame, window, owner).map_or(Press::Unnamed, |aim| Press::Aimed(Box::new(aim)))
    }

    /// Runs `f`, which makes the one tap.
    pub(crate) fn run<T>(self, f: impl FnOnce() -> T) -> T {
        match self {
            Press::Touch => with_aim(None, f),
            Press::Aimed(aim) => with_aim(Some(*aim), f),
            Press::Unnamed => by_touch("the element to press can't be named to it: observe, then try again", f),
        }
    }
}

/// The element VoiceOver has for `n`, under `root` of `window`, where that is another one, which alone takes its press (iOS 27.2,
/// SwiftUI's forms): a row's switch for the one drawn inside it, and for a row without a name of its own the one button in it,
/// where that lies under a tap on the row and says all the row does, as a picker's (`Theme, System` in the row `Theme`). A row
/// with any other button in it is pressed itself, which VoiceOver may refuse.
fn spoken<'a>(frame: &ObserveFrame, window: i64, root: &'a Node, n: &'a Node) -> Option<&'a Node> {
    let clicks = |n: &Node| n.actions.iter().any(|a| a == "click");
    let has = |around: &Node, key: &str| around.walk().iter().any(|n| n.key == key);
    if n.role == Role::Switch {
        // `walk` gives a node before what is in it: the outermost comes first.
        return root.walk().into_iter().find(|o| o.role == Role::Switch && clicks(o) && has(o, &n.key));
    }
    let named = |n: &Node| n.label.as_deref().is_some_and(|l| !l.trim().is_empty());
    if n.role != Role::ListItem || named(n) {
        return None;
    }
    let mut inside = n.walk().into_iter().filter(|c| c.key != n.key && clicks(c));
    let button = inside.next().filter(|c| c.role == Role::Button && named(c))?;
    let alone = inside.all(|c| has(button, &c.key));
    let said = format!(", {}, ", button.label.as_deref().unwrap_or_default());
    let says = |c: &Node| c.label.as_deref().is_some_and(|l| said.contains(&format!(", {}, ", l.trim())));
    let speaks = n.walk().into_iter().filter(|c| named(c) && !has(button, &c.key)).all(says);
    let (x, y) = sim_a11y::ios_press::press_point(frame, window, &n.key).ok()?;
    let over = button.bounds.is_some_and(|b| (b.x..b.x + b.width).contains(&x) && (b.y..b.y + b.height).contains(&y));
    (alone && speaks && over).then_some(button)
}

/// The node `key` under `n`, or the nearest one around it that takes a click when it takes none.
fn owner<'a>(n: &'a Node, key: &str) -> Option<&'a Node> {
    if n.key == key {
        return Some(n);
    }
    let clicks = |n: &Node| n.actions.iter().any(|a| a == "click");
    let found = n.children.iter().find_map(|c| owner(c, key))?;
    Some(if !clicks(found) && clicks(n) { n } else { found })
}

/// Runs `f`, whose taps and drags are for no element: while a reader takes the touches each is refused, saying `instead`.
pub(crate) fn by_touch<T>(instead: &'static str, f: impl FnOnce() -> T) -> T {
    struct Restore(Option<&'static str>);
    impl Drop for Restore {
        fn drop(&mut self) {
            TOUCH.set(self.0);
        }
    }
    let _restore = Restore(TOUCH.replace(Some(instead)));
    f()
}

/// What a fake device's `send` does of [`send`]'s, for the callers' tests: the key of the element `method` is for, if any, or
/// the refusal of a touch that a reader takes.
#[cfg(test)]
pub(crate) fn sent_for(platform: Platform, method: &str) -> Result<Option<String>, String> {
    let aim = if method == "tap" { take_aim() } else { None };
    match TOUCH.get().filter(|_| aim.is_none() && last() != Takes::No && matches!(method, "tap" | "swipe" | "scroll")) {
        Some(instead) => Err(taken(platform, method, instead)),
        None => Ok(aim.map(|a| a.key)),
    }
}

pub(crate) fn take_aim() -> Option<Aim> {
    AIM.take()
}

/// Whether a tap's `answer` is a reader's press, which is never sent twice.
pub(crate) fn pressed_by(answer: &Value) -> bool {
    answer.get("screen_reader").is_some()
}

/// Refuses a call that presses an element ([`presses`]) with an explicit `backend: stock` while TalkBack is on, before anything is read:
/// the stock read, `uiautomator dump`, restarts TalkBack, whose prompt may then cover the page, and the tap lands on that.
pub(crate) fn refuse_stock(s: &mut Session, platform: Platform, udid: &str, method: &str, p: &Value) -> Result<(), String> {
    stock_refusal(platform, method, p, || {
        let android = s.android.backend().clone();
        crate::talkback_stock::explores(&android.device(udid)?.adb(&android)?)
    })
}

/// Whether the call finds elements on the screen and acts on them; `find`, `wait` and `list` only read.
fn presses(method: &str, p: &Value) -> bool {
    match method {
        "tap" | "type" | "set_ui_state" => true,
        "share_sheet" => str_param(p, "action") != Some("list"),
        "notification" => !matches!(str_param(p, "action"), Some("find" | "wait")),
        _ => false,
    }
}

/// [`refuse_stock`], with `on` asked only for a call that it is about.
fn stock_refusal(platform: Platform, method: &str, p: &Value, on: impl FnOnce() -> Result<bool, String>) -> Result<(), String> {
    if platform != Platform::Android || !presses(method, p) || str_param(p, "backend") != Some("stock") {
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

/// Sends `method` by `plain`, a tap that is for an element by its reader's press instead. A touch for no element
/// ([`by_touch`]) is refused where a reader would take it.
pub(crate) fn send(s: &mut Session, method: &str, p: &Value, plain: Plain) -> Result<Value, String> {
    // Only the tap's: a recorded navigation graph reads the screen first, inside the same call.
    let aim = if method == "tap" { take_aim() } else { None };
    let bare = TOUCH.get().filter(|_| aim.is_none() && matches!(method, "tap" | "swipe" | "scroll"));
    let takes = match (&aim, bare) {
        (Some(aim), _) => aim.takes,
        (None, Some(_)) => last(),
        (None, None) => Takes::No,
    };
    if takes == Takes::No {
        return plain(s, method, p);
    }
    let (platform, udid) = crate::methods::resolve(s, p)?;
    let android = (platform == Platform::Android).then(|| s.android.backend().clone());
    let touches = || match &android {
        Some(android) => android.device(&udid).is_ok_and(|d| d.check_display_input().is_ok()),
        None => true,
    };
    if !takes_it(takes, touches, || runs(s, platform, &udid, p))? {
        return plain(s, method, p);
    }
    let Some(aim) = aim else { return Err(taken(platform, method, bare.unwrap_or_default())) };
    let acting = action(platform, &aim, p)?;
    let answer = plain(s, "act", &acting)?;
    let held = acting["action"] != "click";
    done(platform, &answer, || crate::screen_reader_nav::press_android(s, &udid, &aim.node, held))
}

/// Whether the platform's reader runs on `udid`, the device that `p` names.
pub(crate) fn runs(s: &mut Session, platform: Platform, udid: &str, p: &Value) -> Result<bool, String> {
    if platform == Platform::Android {
        let android = s.android.backend().clone();
        return crate::android_settings::talkback_runs(&android, &android.device(udid)?);
    }
    crate::ios::voiceover_runs(&mut s.ios, p)
}

/// The refusal of a touch for no element.
fn taken(platform: Platform, method: &str, instead: &str) -> String {
    coded(
        code::UNSUPPORTED,
        format!("{} is on and takes a {method} for its own, so it wasn't sent: {instead}", reader_of(platform).title()),
    )
}

/// Whether `e` is [`taken`]'s.
pub(crate) fn was_taken(e: &str) -> bool {
    e.starts_with(code::UNSUPPORTED) && e.contains(" for its own, so it wasn't sent: ")
}

fn reader_of(platform: Platform) -> Reader {
    if platform == Platform::Android { Reader::TalkBack } else { Reader::VoiceOver }
}

/// Whether a reader takes the tap. Without simee's touch input (`touches`: a stock emulator, a phone) the tap is adb's
/// `input tap`, which goes past TalkBack to the app: it presses as it is. `runs` is asked where the read couldn't say.
pub(crate) fn takes_it(takes: Takes, touches: impl FnOnce() -> bool, runs: impl FnOnce() -> Result<bool, String>) -> Result<bool, String> {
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

/// Whether iOS's `act click`, which answered `acted` with VoiceOver on, pressed: an error says that it didn't, or may not
/// have (`act`'s text edits, which put the focus on their field so, and `notification`).
pub(crate) fn pressed_ios(acted: &Value) -> Result<(), String> {
    done(Platform::Ios, acted, || Ok(Pressed::Nothing("it has no other way to be pressed".into()))).map(drop)
}

/// The tap's answer from `act`'s. `by_gesture` is Android's second way, for a node that refuses the action. A refused action
/// may have run all the same: only a node that a read shows as it was is `not sent`, any other is `ambiguous`.
fn done(platform: Platform, acted: &Value, by_gesture: impl FnOnce() -> Result<Pressed, String>) -> Result<Value, String> {
    let reader = reader_of(platform);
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
