//! `screen_reader_nav` (#673): moves TalkBack or VoiceOver as its user does, with the reader's own
//! gestures through simee's touch input, and answers the element its focus is on and what it says.
//! What each action's gesture is, where the focus is in a frame and the words are
//! `sim_a11y::screen_reader`'s; this runs them on a device:
//!
//! - The reader must be running (`accessibility {talkback|voiceover: true}` turns it on), and its
//!   focus readable, before anything is sent: a swipe with it off would scroll the app.
//! - After a gesture the screen is read until the focus is on another element, for up to
//!   [`WITHIN`]. A focus that stays is the end of the screen, and the answer says it didn't move. A
//!   focus that can't be read is `focus_error`, never a guess.
//! - Activate is a double tap on Android. On iOS it is the accessibility activate action on the
//!   focused element, unless `via: gesture` asks for the double tap. An app that refuses the action
//!   (a plain UIKit button or switch does) gets the double tap when the caller named no way and a read after the
//!   refusal shows the element as it was, so one call activates once; the answer names the way that ran.
//!
//! Native only: gestures through emu's display socket or the simulator's HID port, reads through
//! the observe reader. The stock tools have no path: simctl sends no input, and nothing shows that
//! events adb's `input` injects reach TalkBack.

use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_a11y::act::Act;
use sim_a11y::ios_act::IosAct;
use sim_a11y::screen_reader::{self as sr, Gesture, Nav, Stop, Toward};
use sim_a11y::wire::ObserveFrame;
use sim_core::form_factor::FormFactor;
use sim_core::platform::Platform;

use crate::observe::{Reader, code, coded};
use crate::params::{opt_u64, str_param};

/// How long a gesture gets to show: the reader moves its focus, a list scrolls, a control answers.
const WITHIN: Duration = Duration::from_secs(2);
/// Between two reads while waiting.
const POLL: Duration = Duration::from_millis(100);
/// The most moves in one call.
const MAX_COUNT: u64 = 50;
/// Past this from one tap's start to the next, a reader takes a double tap for two taps (Android's
/// `ViewConfiguration.getDoubleTapTimeout` is 300 ms).
const DOUBLE_TAP: Duration = Duration::from_millis(300);
/// How long each tap of a double tap is held.
const TAP_HOLD_MS: u64 = 30;
/// From the tap that puts VoiceOver's focus on an element to the double tap: closer, the three read as
/// one gesture.
#[cfg(any(target_os = "macos", test))]
const SELECT_GAP: Duration = Duration::from_millis(500);
/// Between the double tap's taps.
const TAP_GAP: Duration = Duration::from_millis(60);
/// A one-finger swipe's length in time: a slower one explores by touch instead.
const FLICK_MS: u64 = 120;
/// A scroll's.
const SCROLL_MS: u64 = 300;

/// How an action is done.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Via {
    Gesture,
    Action,
}

impl Via {
    fn as_str(self) -> &'static str {
        match self {
            Via::Gesture => "gesture",
            Via::Action => "action",
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Request {
    reader: sr::Reader,
    nav: Nav,
    count: u64,
    via: Via,
    /// Whether a refused activate action is followed by the reader's gesture: iOS, no `via` given.
    falls_back: bool,
}

fn request(platform: Platform, p: &Value) -> Result<Request, String> {
    let reader = match platform {
        Platform::Android => sr::Reader::TalkBack,
        Platform::Ios => sr::Reader::VoiceOver,
    };
    let nav = Nav::parse(
        str_param(p, "action").ok_or("`action` is missing (next, previous, activate, scroll_forward, scroll_backward, first)")?,
    )?;
    let count = match p.get("count") {
        None | Some(Value::Null) => 1,
        Some(v) => opt_u64(p, "count").ok_or_else(|| format!("`count` takes a whole number, not {v}"))?,
    };
    if !(1..=MAX_COUNT).contains(&count) {
        return Err(format!("`count` is from 1 to {MAX_COUNT}, not {count}"));
    }
    if count > 1 && matches!(nav, Nav::Activate | Nav::First) {
        return Err(format!("`count` goes with next, previous and the scrolls: `{}` runs once", nav.as_str()));
    }
    let given = match p.get("via") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s == "gesture" => Some(Via::Gesture),
        Some(Value::String(s)) if s == "action" => Some(Via::Action),
        Some(v) => return Err(format!("`via` is gesture or action, not {v}")),
    };
    if given.is_some() && nav != Nav::Activate {
        return Err(format!("`via` goes with activate: `{}` has one way", nav.as_str()));
    }
    let via = given.unwrap_or(match (platform, nav) {
        (Platform::Ios, Nav::Activate) => Via::Action,
        _ if sr::gesture(reader, nav).is_none() => Via::Action,
        _ => Via::Gesture,
    });
    let falls_back = platform == Platform::Ios && nav == Nav::Activate && given.is_none();
    Ok(Request { reader, nav, count, via, falls_back })
}

/// What `screen_reader_nav` refuses for its parameters alone.
pub(crate) fn early(platform: Platform, p: &Value) -> Result<(), String> {
    request(platform, p).map(drop)
}

/// What an accessibility action came to.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Acted {
    Accepted,
    /// The app refused it, and a read after that shows the element as it was: nothing was done.
    Refused,
    /// The app refused it, and why it can't be said that nothing was done.
    Unsure(String),
}

/// A device: its screen, its touch input, its accessibility actions and the time.
trait Remote {
    /// The screen, and why the reader's focus couldn't be read when it couldn't.
    fn read(&mut self) -> Result<(ObserveFrame, Option<String>), String>;
    /// Makes `gesture` on a display of `size` pixels, a double tap at `at`; a note when it may not
    /// have read as meant.
    fn gesture(&mut self, gesture: Gesture, size: (f64, f64), at: (f64, f64)) -> Result<Option<String>, String>;
    /// One tap at `at`, which moves VoiceOver's focus to what is there.
    #[cfg(any(target_os = "macos", test))]
    fn tap(&mut self, at: (f64, f64)) -> Result<(), String>;
    /// Performs `action` on the node `key` of `window`.
    fn act(&mut self, window: i64, key: &str, action: &str) -> Result<Acted, String>;
    fn now(&mut self) -> Duration;
    fn wait(&mut self, time: Duration);
}

/// One read, as far as the loop needs it.
struct Seen {
    frame: ObserveFrame,
    unread: Option<String>,
    stop: Option<Stop>,
    signature: u64,
}

fn see(remote: &mut dyn Remote) -> Result<Seen, String> {
    let (frame, unread) = remote.read()?;
    Ok(Seen { stop: sr::stop(&frame), signature: sr::signature(&frame), frame, unread })
}

/// Reads until `done` or [`WITHIN`] has passed; the last read, and whether it was `done`.
fn until(remote: &mut dyn Remote, mut done: impl FnMut(&Seen) -> bool) -> Result<(Seen, bool), String> {
    let end = remote.now() + WITHIN;
    loop {
        let seen = see(remote)?;
        if done(&seen) {
            return Ok((seen, true));
        }
        if remote.now() >= end {
            return Ok((seen, false));
        }
        remote.wait(POLL);
    }
}

/// Reads until two reads in a row agree on the screen and the focus, for up to [`WITHIN`].
fn still(remote: &mut dyn Remote, first: &Seen) -> Result<Seen, String> {
    let mut last = (first.signature, first.stop.clone());
    remote.wait(POLL);
    let (seen, _) = until(remote, |s| {
        let same = s.signature == last.0 && !sr::went(last.1.as_ref(), s.stop.as_ref(), false);
        last = (s.signature, s.stop.clone());
        same
    })?;
    Ok(seen)
}

fn size(frame: &ObserveFrame) -> Result<(f64, f64), String> {
    let d = frame.displays.first().filter(|d| d.width > 0 && d.height > 0).ok_or("the read says no display size to make a gesture on")?;
    Ok((f64::from(d.width), f64::from(d.height)))
}

/// Sends `gesture` on the screen `seen` shows. TalkBack takes a double tap anywhere. VoiceOver presses
/// where the finger was when the app refuses its activate action, not where its element is (iOS 26.5
/// and 27.2), so the double tap goes on the element, and nowhere when that has no box on the screen.
fn send(remote: &mut dyn Remote, reader: sr::Reader, gesture: Gesture, seen: &Seen) -> Result<Option<String>, String> {
    let (w, h) = size(&seen.frame)?;
    let mut at = (w / 2.0, h / 2.0);
    if (reader, gesture) == (sr::Reader::VoiceOver, Gesture::DoubleTap) {
        let (_, n) = sr::focused(&seen.frame).ok_or("no element has VoiceOver's focus to activate: move it with next or first")?;
        at = n
            .bounds
            .and_then(|b| {
                let middle = |start: i32, length: i32, end: f64| {
                    let (from, to) = (f64::from(start).max(0.0), (f64::from(start) + f64::from(length)).min(end));
                    (to > from).then_some((from + to) / 2.0)
                };
                Some((middle(b.x, b.width, w)?, middle(b.y, b.height, h)?))
            })
            .ok_or("VoiceOver's element isn't on the screen to double tap: scroll to it")?;
    }
    remote.gesture(gesture, (w, h), at)
}

/// What [`press`] did.
#[cfg(any(target_os = "macos", test))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Pressed {
    /// The double tap was sent; a note when it may not have read as one.
    Sent(Option<String>),
    /// Nothing was pressed, and why. VoiceOver's focus may have moved.
    Nothing(String),
}

/// Presses the node `key` of `window` as VoiceOver's user does (#6046), at `at`, a point of the node
/// nothing covers: a tap puts VoiceOver's focus there when it is elsewhere (iOS has no accessibility
/// action for that), then a double tap. The focus comes first because a double tap is for the element
/// that has it: VoiceOver presses under the finger only when that one refuses. An error means the double
/// tap may have been sent.
#[cfg(any(target_os = "macos", test))]
fn press(remote: &mut dyn Remote, window: i64, key: &str, at: (i32, i32)) -> Result<Pressed, String> {
    let at = (f64::from(at.0), f64::from(at.1));
    match aim(remote, window, key, at) {
        Ok(size) => remote.gesture(Gesture::DoubleTap, size, at).map(Pressed::Sent),
        Err(why) => Ok(Pressed::Nothing(why)),
    }
}

/// Puts VoiceOver's focus on the node; the display's size, or why the focus isn't there.
#[cfg(any(target_os = "macos", test))]
fn aim(remote: &mut dyn Remote, window: i64, key: &str, at: (f64, f64)) -> Result<(f64, f64), String> {
    let there = |s: &Seen| s.stop.as_ref().is_some_and(|f| f.window == window && f.key == key);
    let bounds =
        |s: &Seen| s.frame.windows.iter().find(|w| w.id == window)?.root.as_ref()?.walk().into_iter().find(|n| n.key == key)?.bounds;
    let first = see(remote)?;
    let mut seen = None;
    if !there(&first) {
        if let Some(why) = &first.unread {
            return Err(format!("VoiceOver's focus can't be read: {why}"));
        }
        remote.tap(at)?;
        remote.wait(SELECT_GAP);
        let (now, reached) = until(remote, there)?;
        if !reached {
            let why = now.unread.map(|e| format!(": {e}")).unwrap_or_default();
            return Err(format!("VoiceOver's focus didn't reach the element within {} s{why}", WITHIN.as_secs()));
        }
        seen = Some(now);
    }
    let now = seen.as_ref().unwrap_or(&first);
    if bounds(now).is_none() || bounds(now) != bounds(&first) {
        return Err("the element moved as VoiceOver's focus reached it: observe again".into());
    }
    size(&now.frame)
}

/// [`press`] on the simulator `udid`.
#[cfg(target_os = "macos")]
pub(crate) fn press_ios(
    ios: &mut crate::ios::Session,
    reader: &mut dyn Reader,
    udid: &str,
    (window, key): (i64, &str),
    at: (i32, i32),
) -> Result<Pressed, String> {
    press(&mut Device { udid, set: None, reader, input: Input::Ios(ios), began: Instant::now() }, window, key, at)
}

/// An error once a gesture was sent, which says so: the reader may have moved.
fn after(sent: u64, e: &str) -> String {
    let s = if sent == 1 { "" } else { "s" };
    if sent == 0 { e.to_owned() } else { format!("{e} (after {sent} move{s} sent: the reader's focus may have changed)") }
}

fn focus_json(reader: sr::Reader, seen: &Seen) -> Value {
    sr::focused(&seen.frame).map_or(Value::Null, |(w, n)| sr::describe(reader, w, n))
}

fn run(remote: &mut dyn Remote, req: &Request) -> Result<Value, String> {
    let title = req.reader.title();
    let mut seen = see(remote)?;
    if let Some(why) = &seen.unread {
        return Err(coded(code::UNSUPPORTED, format!("{title}'s focus can't be read, so nothing was sent: {why}")));
    }
    let gesture = sr::gesture(req.reader, req.nav).filter(|_| req.via == Via::Gesture);
    let mut out = json!({
        "reader": req.reader.as_str(),
        "action": req.nav.as_str(),
        "via": req.via.as_str(),
        "gesture": gesture.map(Gesture::name),
        "count": req.count,
    });
    let mut notes: Vec<String> = Vec::new();
    let (mut sent, mut moves) = (0u64, 0u64);
    let mut visited: Vec<Value> = Vec::new();
    let mut changed = None;
    // Whether the last move put the focus on another element.
    let mut moved = false;
    // Whether the last move left the screen as it was.
    let mut same_screen = true;
    while sent < req.count {
        let before = (seen.stop.clone(), seen.signature);
        match gesture {
            Some(g) => notes.extend(send(remote, req.reader, g, &seen).map_err(|e| after(sent, &e))?),
            None => {
                let (target, action) = match req.nav {
                    Nav::First => (sr::first_stop(&seen.frame), "accessibility_focus"),
                    _ => (sr::focused(&seen.frame), "click"),
                };
                let Some((w, n)) = target else {
                    return Err(match req.nav {
                        Nav::First => format!("the active window shows no element {title} stops on"),
                        _ => format!("no element has {title}'s focus to activate: move it with next or first"),
                    });
                };
                if req.nav == Nav::First && seen.stop.as_ref().is_some_and(|s| s.window == w.id && s.key == n.key) {
                    notes.push(format!("{title}'s focus was on the first element already"));
                    break;
                }
                let refused = format!("the app refused the {action} action on {title}'s element");
                match remote.act(w.id, &n.key, action)? {
                    Acted::Accepted => {}
                    Acted::Refused if req.falls_back => {
                        let g = Gesture::DoubleTap;
                        notes.push(format!("{refused}, so {title}'s double tap was sent"));
                        notes.extend(send(remote, req.reader, g, &seen).map_err(|e| format!("{refused}, then: {e}"))?);
                        out["via"] = json!(Via::Gesture.as_str());
                        out["gesture"] = json!(g.name());
                    }
                    Acted::Refused if req.reader == sr::Reader::VoiceOver && req.nav == Nav::Activate => {
                        return Err(format!("{refused}: nothing was done (`via: gesture` sends the double tap)"));
                    }
                    Acted::Refused => return Err(format!("{refused}: nothing was done")),
                    Acted::Unsure(why) => return Err(format!("{refused}, and no double tap was sent: {why}")),
                }
            }
        }
        sent += 1;
        let elsewhere = |s: &Seen| sr::went(before.0.as_ref(), s.stop.as_ref(), s.signature != before.1);
        let fails = |e: String| after(sent, &e);
        match req.nav {
            Nav::Next | Nav::Previous | Nav::First => {
                (seen, moved) = until(remote, elsewhere).map_err(fails)?;
                same_screen = seen.signature == before.1;
                if !moved {
                    break;
                }
                moves += 1;
                visited.push(focus_json(req.reader, &seen));
            }
            Nav::Activate | Nav::ScrollForward | Nav::ScrollBackward => {
                let (now, did) = until(remote, |s| s.signature != before.1 || elsewhere(s)).map_err(fails)?;
                seen = if did { still(remote, &now).map_err(fails)? } else { now };
                moved = elsewhere(&seen);
                changed = Some(changed == Some(true) || did);
                if !did {
                    break;
                }
                moves += 1;
            }
        }
    }
    let focused = focus_json(req.reader, &seen);
    out["sent"] = json!(sent);
    out["moves"] = json!(moves);
    // Where the focus is now isn't known when it can't be read, so neither is whether it moved.
    out["moved"] = if seen.unread.is_some() { Value::Null } else { json!(moved) };
    if let Some(changed) = changed {
        out["changed"] = json!(changed);
    }
    let within = WITHIN.as_secs();
    if seen.unread.is_none() {
        match req.nav {
            Nav::Next | Nav::Previous if !moved && !same_screen => notes.push(format!(
                "{title}'s focus is still on the same element, as far as the screen tells, {within} s after move {sent}, but the \
                 screen changed: this may not be the end of it"
            )),
            Nav::Next | Nav::Previous if !moved => {
                let end = if req.nav == Nav::Next { "end" } else { "start" };
                notes.push(format!("{title}'s focus didn't move within {within} s of move {sent}: this is likely the {end} of the screen"));
            }
            Nav::First if !moved && sent > 0 => {
                notes.push(format!("{title}'s focus didn't move within {within} s: it may have been on the first element"))
            }
            Nav::ScrollForward | Nav::ScrollBackward if moves < sent => {
                notes.push(format!(
                    "the screen didn't change within {within} s of scroll {sent}: there may be nothing more to scroll that way"
                ));
            }
            Nav::Activate if moves < sent => {
                notes.push(format!("nothing on the screen changed within {within} s: the element may do nothing it shows"));
            }
            _ => {}
        }
        if focused.is_null() {
            notes.push(format!("no element on the screen has {title}'s focus now"));
        }
    }
    out["focused"] = focused;
    if visited.len() > 1 {
        out["visited"] = json!(visited);
    }
    if let Some(why) = seen.unread {
        out["focus_error"] = json!(why);
    }
    if !notes.is_empty() {
        out["note"] = json!(notes.join("; "));
    }
    Ok(out)
}

/// The touch call for each step of `gesture` on a display of `w` by `h` pixels, a double tap at `at`:
/// the method and its parameters.
fn calls(gesture: Gesture, (w, h): (f64, f64), at: (f64, f64)) -> Vec<(&'static str, Value)> {
    let px = |v: f64| v.round() as i64;
    match gesture {
        Gesture::Swipe { fingers: 1, toward } => {
            let (near, far) = (0.3, 0.7);
            let (x1, y1, x2, y2) = match toward {
                Toward::Right => (near, 0.5, far, 0.5),
                Toward::Left => (far, 0.5, near, 0.5),
                Toward::Down => (0.5, near, 0.5, far),
                Toward::Up => (0.5, far, 0.5, near),
            };
            vec![("swipe", json!({"x1": px(w * x1), "y1": px(h * y1), "x2": px(w * x2), "y2": px(h * y2), "duration_ms": FLICK_MS}))]
        }
        Gesture::Swipe { fingers, toward } => {
            let (x, y, length) = match toward {
                Toward::Up => (0.5, 0.7, h),
                Toward::Down => (0.5, 0.3, h),
                Toward::Left => (0.6, 0.5, w),
                Toward::Right => (0.4, 0.5, w),
            };
            vec![(
                "multi_touch",
                json!({"action": "swipe", "fingers": fingers, "x": px(w * x), "y": px(h * y), "direction": toward.as_str(),
                    "distance": px(length * 0.4), "duration_ms": SCROLL_MS}),
            )]
        }
        Gesture::DoubleTap => vec![one_tap(at); 2],
        Gesture::TopTap { fingers } => {
            vec![("multi_touch", json!({"action": "tap", "fingers": fingers, "x": px(w / 2.0), "y": px(h / 4.0)}))]
        }
    }
}

fn one_tap((x, y): (f64, f64)) -> (&'static str, Value) {
    ("tap", json!({"x": x.round() as i64, "y": y.round() as i64, "hold_ms": TAP_HOLD_MS}))
}

/// The note on a double tap whose taps started `apart`, when that is too long for one.
fn slow_taps(apart: Duration) -> Option<String> {
    (apart > DOUBLE_TAP).then(|| {
        format!(
            "the two taps started {} ms apart, more than a double tap's {} ms: the reader may have taken them as two taps",
            apart.as_millis(),
            DOUBLE_TAP.as_millis()
        )
    })
}

/// Whose touch input a [`Device`] is driven by.
enum Input<'a> {
    Android(&'a mut crate::android::Session),
    Ios(&'a mut crate::ios::Session),
}

struct Device<'a> {
    udid: &'a str,
    set: Option<Value>,
    reader: &'a mut dyn Reader,
    input: Input<'a>,
    began: Instant,
}

impl Device<'_> {
    /// Sends one touch call of [`calls`].
    fn touch(&mut self, method: &str, mut p: Value) -> Result<(), String> {
        p["device"] = json!(self.udid);
        match &mut self.input {
            Input::Android(android) => {
                // adb's `input` is not a finger on the screen: never fall back to it.
                if method != "multi_touch" {
                    p["backend"] = json!("native");
                }
                crate::android::call(android, method, &p, self.udid)?;
            }
            Input::Ios(ios) => {
                if let Some(set) = &self.set {
                    p["set"] = set.clone();
                }
                crate::ios::call(ios, method, &p)?;
            }
        }
        Ok(())
    }
}

impl Remote for Device<'_> {
    fn read(&mut self) -> Result<(ObserveFrame, Option<String>), String> {
        let (frame, unread) = self.reader.observe_reader(self.udid)?;
        let frame = ObserveFrame::from_value(&frame).map_err(|e| format!("the reader's frame can't be used: {e}"))?;
        Ok((frame, unread))
    }

    fn gesture(&mut self, gesture: Gesture, size: (f64, f64), at: (f64, f64)) -> Result<Option<String>, String> {
        let mut first = None;
        let mut note = None;
        for (method, p) in calls(gesture, size, at) {
            if let Some(started) = first {
                std::thread::sleep(TAP_GAP);
                note = slow_taps(Instant::now().duration_since(started));
            }
            first = Some(Instant::now());
            self.touch(method, p)?;
        }
        Ok(note)
    }

    #[cfg(any(target_os = "macos", test))]
    fn tap(&mut self, at: (f64, f64)) -> Result<(), String> {
        let (method, p) = one_tap(at);
        self.touch(method, p)
    }

    fn act(&mut self, window: i64, key: &str, action: &str) -> Result<Acted, String> {
        match self.input {
            Input::Android(_) => {
                let acted = self.reader.act(self.udid, &Act::new(window, key, action, &Value::Null)?)?;
                Ok(if acted.accepted { Acted::Accepted } else { Acted::Refused })
            }
            // `exact`: the element with the focus, not a control around it.
            Input::Ios(_) => {
                let act = IosAct::parse(&json!({"window": window, "key": key, "action": action, "args": {"exact": true}}))?;
                let acted = self.reader.act_ios(self.udid, &act)?;
                Ok(match acted.press {
                    _ if acted.accepted => Acted::Accepted,
                    // The point a tap would land on: there is one only while the element is as it was.
                    Some(Ok(_)) => Acted::Refused,
                    Some(Err(why)) => Acted::Unsure(why),
                    None => Acted::Unsure("the app's answer doesn't say whether it ran".into()),
                })
            }
        }
    }

    fn now(&mut self) -> Duration {
        self.began.elapsed()
    }

    fn wait(&mut self, time: Duration) {
        std::thread::sleep(time);
    }
}

/// The refusal for a device whose reader is off.
fn off(reader: sr::Reader) -> String {
    format!(
        "{} is off, so nothing was sent (its gestures would be plain touches): turn it on with `accessibility {{{}: true}}`",
        reader.title(),
        reader.as_str()
    )
}

/// Runs `screen_reader_nav` on the `platform` device `udid` (resolved by the dispatcher).
pub(crate) fn call(s: &mut crate::Session, platform: Platform, udid: &str, p: &Value) -> Result<Value, String> {
    let req = request(platform, p)?;
    let runs = match platform {
        Platform::Ios => {
            if let Some(form @ (FormFactor::Tv | FormFactor::Vision)) = crate::ios::form_factor(&mut s.ios, p)? {
                let which = if form == FormFactor::Tv { "an Apple TV" } else { "a Vision Pro" };
                return Err(coded(code::UNSUPPORTED, format!("`screen_reader_nav` makes touch gestures, which {which} has no screen for")));
            }
            if req.via == Via::Action
                && let Some(why) = crate::ios::action_refusal(&mut s.ios, p)?
            {
                return Err(coded(code::UNSUPPORTED, why));
            }
            let runs = crate::ios::voiceover_runs(&mut s.ios, p)?;
            if runs && let Some(why) = crate::ios::voiceover_ignores_touches(&mut s.ios, p)? {
                return Err(coded(code::UNSUPPORTED, why));
            }
            s.observe.ios.use_set(s.ios.set()?);
            runs
        }
        Platform::Android => {
            let android = s.android.backend().clone();
            crate::android_settings::talkback_runs(&android, &android.device(udid)?)?
        }
    };
    if !runs {
        return Err(off(req.reader));
    }
    let mut device = Device {
        udid,
        set: p.get("set").filter(|v| !v.is_null()).cloned(),
        reader: s.observe.reader(platform),
        input: match platform {
            Platform::Android => Input::Android(&mut s.android),
            Platform::Ios => Input::Ios(&mut s.ios),
        },
        began: Instant::now(),
    };
    run(&mut device, &req)
}

#[cfg(test)]
#[path = "screen_reader_nav_tests.rs"]
mod tests;
