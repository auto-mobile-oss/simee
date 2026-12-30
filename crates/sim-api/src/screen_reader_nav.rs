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
//! Native: gestures through emu's display socket or the simulator's HID port, reads through the observe reader. Stock
//! on Android is the guest's `uinput` command, whose answer can't say where the focus went (`talkback_stock.rs`,
//! #5993); iOS has none: simctl sends no touches and reads no accessibility.

use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_a11y::act::Act;
use sim_a11y::ios_act::IosAct;
use sim_a11y::screen_reader::{self as sr, Gesture, Nav, Stop, Toward};
use sim_a11y::wire::ObserveFrame;
use sim_a11y::{Bounds, Role};
use sim_core::form_factor::FormFactor;
use sim_core::platform::Platform;
use sim_core::selector;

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
const SELECT_GAP: Duration = Duration::from_millis(500);
/// Between the double tap's taps.
const TAP_GAP: Duration = Duration::from_millis(60);
/// A one-finger swipe's length in time: a slower one explores by touch instead.
const FLICK_MS: u64 = 120;
/// A scroll's.
pub(crate) const SCROLL_MS: u64 = 300;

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
    request(platform, p)?;
    if platform == Platform::Ios && str_param(p, "backend") == Some("stock") {
        return Err(coded(code::UNSUPPORTED, NO_STOCK));
    }
    Ok(())
}

/// Why `backend: stock` can't move VoiceOver.
const NO_STOCK: &str = "screen_reader_nav has no stock path on iOS: simctl has no touch input and no accessibility readback; \
                        use backend native or auto";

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
/// and 27.2), so the double tap goes on the middle of what shows of the element, and nowhere when it has no box on
/// the screen. What may be over it isn't asked: the caller chose the gesture.
fn send(remote: &mut dyn Remote, reader: sr::Reader, gesture: Gesture, seen: &Seen) -> Result<Option<String>, String> {
    let (w, h) = size(&seen.frame)?;
    let mut at = (w / 2.0, h / 2.0);
    if reader == sr::Reader::VoiceOver && matches!(gesture, Gesture::DoubleTap | Gesture::DoubleTapHold { .. }) {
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

/// A node as a read showed it when the app refused an action on it (or when a selector found it): what a later read must
/// still show before a double tap. A key is a place among siblings, so a row put in above makes it another's; and a
/// refused action can run all the same and show late.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Refused {
    window: i64,
    key: String,
    look: Look,
    /// iOS: the element's identity.
    element: Option<String>,
}

/// What of a node must stay, and how many elements its window has.
#[derive(Clone, Debug, PartialEq)]
struct Look {
    role: Role,
    label: Option<String>,
    value: Option<String>,
    states: [Option<bool>; 4],
    bounds: Option<Bounds>,
    count: usize,
}

fn look(frame: &ObserveFrame, window: i64, key: &str) -> Option<Look> {
    let nodes = frame.windows.iter().find(|w| w.id == window)?.root.as_ref()?.walk();
    let n = nodes.iter().find(|n| n.key == key)?;
    Some(Look {
        role: n.role,
        label: n.label.clone(),
        value: n.value.clone(),
        states: [n.checked, n.selected, n.focused, n.enabled],
        bounds: n.bounds,
        count: nodes.len(),
    })
}

impl Refused {
    pub(crate) fn of(frame: &ObserveFrame, window: i64, key: &str, element: Option<&str>) -> Result<Self, String> {
        let look = look(frame, window, key).ok_or("the read after the refusal doesn't show the element")?;
        Ok(Self { window, key: key.to_owned(), look, element: element.map(str::to_owned) })
    }

    /// [`Refused::of`] from what the reader kept of the read after the refusal (`IosActed::refused_in`).
    #[cfg(any(target_os = "macos", test))]
    fn kept(refused_in: Option<&(Value, Option<String>)>, window: i64, key: &str) -> Result<Self, String> {
        let (frame, element) = refused_in.ok_or("the read after the refusal wasn't kept")?;
        Self::of(&ObserveFrame::from_value(frame)?, window, key, element.as_deref())
    }

    /// A point of it nothing covers in `seen`, `activation` first when the app gave one.
    fn point(&self, seen: &Seen, activation: Option<(f64, f64)>) -> Result<(i32, i32), String> {
        if seen.frame.platform == Platform::Ios.as_str() {
            return sim_a11y::ios_press::press_point_at(&seen.frame, self.window, &self.key, activation);
        }
        let (x, y) = selector::press_point(&seen.frame, self.window, &self.key)?;
        Ok((i32::try_from(x).map_err(|e| e.to_string())?, i32::try_from(y).map_err(|e| e.to_string())?))
    }

    fn focused(&self, seen: &Seen) -> bool {
        seen.stop.as_ref().is_some_and(|s| s.window == self.window && s.key == self.key)
    }

    /// Whether `seen` shows the element as it was; else why it can't be pressed.
    fn unchanged(&self, seen: &Seen) -> Result<(), String> {
        if look(&seen.frame, self.window, &self.key).as_ref() == Some(&self.look) {
            return Ok(());
        }
        Err("the element changed or moved after the app refused the action (it may have run anyway): observe again".into())
    }

    /// What it is that no gesture was sent, because of `why`, by the `last` read.
    fn left(&self, last: Option<&Seen>, why: String) -> Pressed {
        if last.is_some_and(|seen| self.unchanged(seen).is_ok()) { Pressed::Nothing(why) } else { Pressed::Unsure(why) }
    }

    /// [`Refused::unchanged`], and the reader's focus is on it. Where its window has another of its role
    /// and label (each row's "Delete"), its identity must be the same too; alone it doesn't count, since
    /// an app may rebuild an element that looks the same.
    fn still(&self, seen: &Seen) -> Result<(), String> {
        self.unchanged(seen)?;
        if !self.focused(seen) {
            return Err("the reader's focus left the element".into());
        }
        let element = seen.stop.as_ref().and_then(sr::Stop::element);
        let twins = seen.frame.windows.iter().filter(|w| w.id == self.window).flat_map(|w| w.root.iter()).flat_map(|r| r.walk());
        if self.element.as_deref() != element && twins.filter(|n| n.role == self.look.role && n.label == self.look.label).count() > 1 {
            return Err("another element with the same label took its place: observe again".into());
        }
        Ok(())
    }
}

/// What [`press`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Pressed {
    /// The gesture was sent, there.
    Sent((i32, i32)),
    /// Nothing was pressed, and why: a read showed the node as it was. The reader's focus may have moved.
    Nothing(String),
    /// The gesture wasn't sent, and why, but the node changed since or can't be read: an action the app refused may have
    /// run all the same.
    Unsure(String),
}

/// Presses `node` as `reader`'s user does (#6046, #6066): its focus goes on the node when it is elsewhere, then
/// `gesture`, a double tap whose second tap may be held. TalkBack's focus moves with an accessibility action, VoiceOver's
/// with a tap (iOS has no action for it). The focus comes first because a double tap is for the element that has
/// it: VoiceOver presses under the finger only when that one refuses. Each touch lands on a point of the node nothing
/// covers in the read right before it, while that read shows the node as it was; `at` is the point the app gave for
/// it, when it isn't the center. An error means a touch was sent that may have pressed something.
fn press(remote: &mut dyn Remote, reader: sr::Reader, node: &Refused, at: Option<(i32, i32)>, gesture: Gesture) -> Result<Pressed, String> {
    let title = reader.title();
    let part = |at: i32, from: i32, length: i32| f64::from(at - from) / f64::from((length - 1).max(1));
    let activation = at.zip(node.look.bounds).map(|((x, y), b)| (part(x, b.x, b.width), part(y, b.y, b.height)));
    let point = |s: &Seen| node.point(s, activation);
    let spot = |(x, y): (i32, i32)| (f64::from(x), f64::from(y));
    let nothing = |last: Option<&Seen>, why: String| Ok(node.left(last, why));
    let first = match see(remote) {
        Ok(first) => first,
        Err(why) => return nothing(None, why),
    };
    let ready = |s: &Seen| node.still(s).and_then(|()| Ok((size(&s.frame)?, point(s)?)));
    let aimed = if node.focused(&first) {
        ready(&first)
    } else {
        // A focus on an element the read left out moves too.
        let unread = first.unread.as_deref().filter(|why| *why != sr::LEFT_OUT);
        let clear = match unread {
            Some(why) => Err(format!("{title}'s focus can't be read: {why}")),
            None => node.unchanged(&first).and_then(|()| point(&first)),
        };
        let select = match clear {
            Ok(at) => at,
            Err(why) => return nothing(Some(&first), why),
        };
        // An action that moves the focus presses nothing, whatever comes of it; a tap may have reached the app.
        let taps = reader == sr::Reader::VoiceOver;
        let selecting = |last: Option<&Seen>, why: String| {
            let how = if taps { "tap" } else { "action" };
            let why = format!("after the {how} that puts {title}'s focus on the element, {why}");
            if taps { Err(why) } else { nothing(last, why) }
        };
        if taps {
            remote.tap(spot(select))?;
            remote.wait(SELECT_GAP);
        } else {
            match remote.act(node.window, &node.key, "accessibility_focus") {
                Ok(Acted::Accepted) => {}
                Ok(_) => return nothing(Some(&first), format!("{title}'s focus can't be put on the element")),
                Err(why) => return nothing(Some(&first), why),
            }
        }
        let (now, reached) = match until(remote, |s| node.focused(s)) {
            Ok(read) => read,
            Err(why) => return selecting(None, why),
        };
        // Without a move of the focus, the app may have had the tap: the reader not ready, or gone.
        if !sr::went(first.stop.as_ref(), now.stop.as_ref(), false) {
            let why = now.unread.as_ref().map(|e| format!(": {e}")).unwrap_or_default();
            return selecting(Some(&now), format!("the focus didn't move within {} s{why}", WITHIN.as_secs()));
        }
        let aimed = if reached { ready(&now) } else { Err(format!("{title}'s focus went to another element")) };
        match aimed {
            Err(why) if now.signature != first.signature => return selecting(Some(&now), format!("the screen changed: {why}")),
            Err(why) => return nothing(Some(&now), why),
            aimed => aimed,
        }
    };
    let (size, at) = match aimed {
        Ok(aimed) => aimed,
        Err(why) => return nothing(Some(&first), why),
    };
    match remote.gesture(gesture, size, spot(at))? {
        Some(slow) => Err(slow),
        None => Ok(Pressed::Sent(at)),
    }
}

/// [`press`] on the simulator `udid` with `gesture`, for the node `key` of `window` that `refused_in`
/// (`IosActed::refused_in`) shows.
#[cfg(target_os = "macos")]
pub(crate) fn press_ios(
    ios: &mut crate::ios::Session,
    reader: &mut dyn Reader,
    udid: &str,
    (window, key): (i64, &str),
    refused_in: Option<&(Value, Option<String>)>,
    at: (i32, i32),
    gesture: Gesture,
) -> Result<Pressed, String> {
    let mut device = Device { udid, set: None, reader, input: Input::Ios(ios), began: Instant::now() };
    match Refused::kept(refused_in, window, key) {
        Ok(node) => press(&mut device, sr::Reader::VoiceOver, &node, Some(at), gesture),
        Err(why) => Ok(Pressed::Unsure(why)),
    }
}

/// [`press`] on the Android device `udid`, which has simee's touch input: TalkBack's double tap on `node`, whose click
/// action the app refused. A refused long press (`held`) has no second way: the node is only looked at again.
pub(crate) fn press_android(s: &mut crate::Session, udid: &str, node: &Refused, held: bool) -> Result<Pressed, String> {
    let reader = s.observe.reader(Platform::Android);
    let mut device = Device { udid, set: None, reader, input: Input::Android(&mut s.android), began: Instant::now() };
    if held {
        return Ok(held_again(&mut device, node));
    }
    press(&mut device, sr::Reader::TalkBack, node, None, Gesture::DoubleTap)
}

fn held_again(remote: &mut dyn Remote, node: &Refused) -> Pressed {
    match see(remote) {
        Ok(seen) => node.left(Some(&seen), "it has no other way to be held".into()),
        Err(why) => node.left(None, why),
    }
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
                        // The refused action may show late, and the screen may have moved on.
                        let was = Refused::of(&seen.frame, w.id, &n.key, seen.stop.as_ref().and_then(sr::Stop::element));
                        let now = see(remote)?;
                        let aimed = was.and_then(|was| was.still(&now).and_then(|()| Ok((size(&now.frame)?, was.point(&now, None)?))));
                        let (size, (x, y)) = aimed.map_err(|e| {
                            format!("{refused}, and no double tap was sent: {e} (`via: gesture` sends it without this check)")
                        })?;
                        notes.push(format!("{refused}, so {title}'s double tap was sent"));
                        let sent = remote.gesture(g, size, (f64::from(x), f64::from(y)));
                        notes.extend(sent.map_err(|e| format!("{refused}, then: {e}"))?);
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
        Gesture::DoubleTapHold { ms } => {
            let mut held = one_tap(at);
            held.1["hold_ms"] = json!(ms);
            vec![one_tap(at), held]
        }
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

/// The gesture `req` makes; `None` for an accessibility action.
fn gesture_of(req: &Request) -> Option<Gesture> {
    sr::gesture(req.reader, req.nav).filter(|_| req.via == Via::Gesture)
}

/// Whether the native path needs emu's display socket: an accessibility action makes no touch.
fn needs_display_input(platform: Platform, gesture: Option<Gesture>) -> bool {
    platform == Platform::Android && gesture.is_some()
}

/// Runs `screen_reader_nav` on the `platform` device `udid` (resolved by the dispatcher).
pub(crate) fn call(s: &mut crate::Session, platform: Platform, udid: &str, p: &Value) -> Result<Value, String> {
    early(platform, p)?;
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
    let gesture = gesture_of(&req);
    crate::backend::run(
        "screen_reader_nav",
        platform,
        p,
        s,
        |_| None,
        (
            |s: &mut crate::Session| {
                let android = needs_display_input(platform, gesture).then(|| s.android.backend().clone());
                android.map_or(Ok(()), |a| a.device(udid)?.check_display_input())
            },
            |s: &mut crate::Session, ()| {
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
            },
        ),
        (
            |s: &mut crate::Session| {
                let swipe = crate::talkback_stock::check(gesture, req.nav.as_str())?;
                let android = s.android.backend().clone();
                Ok((android.device(udid)?.adb(&android)?, swipe))
            },
            |_: &mut crate::Session, (adb, swipe)| crate::talkback_stock::run(&adb, swipe, req.nav.as_str(), req.count),
        ),
    )
}

#[cfg(test)]
#[path = "screen_reader_nav_tests.rs"]
mod tests;
