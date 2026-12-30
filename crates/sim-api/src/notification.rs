//! `notification` (#2471): one notification found, tapped, dismissed or answered, or all of them
//! cleared; and `notifications` on iOS. AutoMobile's `systemTray`, with its rules: the tray is
//! opened for what needs it and put away again, a title or text matches whole before in part, and
//! what was dismissed is read back as gone.
//!
//! Everything goes through the other methods, by [`Io`], so a call runs wherever they do and the
//! caller's `backend` is theirs:
//!
//! - Android lists by `notifications` (the notification service), which needs no shade. The shell
//!   can't act on another app's notification (`cmd notification` only posts and snoozes), so a tap,
//!   a dismissal and a reply go through the shade: its rows by `observe`, then `act`. By the stock
//!   path the shade opens with `cmd statusbar`, and a row is swiped away: a dump lists no `dismiss`.
//! - iOS lists by `notifications` too: the device's own store (#5632), read on the host with nothing
//!   on the screen. Notification Center is opened to act, and [`ios_notifications::place`] says
//!   which of its rows a listed one is. Without the store, what it draws is all there is
//!   ([`list_drawn`], `ios_drawn`). `simctl` has neither, so there is no stock path.
//!
//! With a screen reader on (#6161), a row, a button and Send get the reader's own press (`reader_press`), and what was
//! pressed isn't pressed again for want of an effect. A drag, which the reader takes, is refused: so are an iOS dismissal
//! and a row that would have to be scrolled to there.

use serde_json::{Map, Value, json};
use sim_core::a11y::Bounds;
use sim_core::a11y::wire::{Node, ObserveFrame};
use sim_core::ios_cover_sheet::{self, CoverSheet};
use sim_core::ios_notifications::{self, Listed};
use sim_core::notification_feed::Cursor;
use sim_core::notification_tray::{self as tray, Item, TrayRow, Wanted};
use sim_core::platform::Platform;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::by_selector::{Io, parsed};
use crate::observe::{code, coded};
use crate::params::{app_param, opt_bool, opt_u64, str_param};
use crate::reader_press::{self, Press, Takes};

/// How long a match is waited for.
const TIMEOUT_MS: u64 = 5_000;
const MAX_TIMEOUT_MS: u64 = 60_000;
/// The same for `wait`: a push through a real service can take minutes on a device just booted.
const MAX_WAIT_MS: u64 = 300_000;
/// How often `wait` reads the list.
const WAIT_POLL_MS: u64 = 500;
/// How long the tray has to open, a row to go, a button to show.
const STEP_MS: u64 = 3_000;
/// How long the shade has to go by the reader's action before `cmd statusbar` closes it.
const CLOSE_MS: u64 = 1_000;
const POLL_MS: u64 = 150;
/// How long iOS may list a notification before Notification Center draws it; over 20 s were seen on a busy Mac.
const DRAWN_LATE_S: i64 = 60;
/// How long an iOS row has to open or go: a swipe or a tap that did nothing is made again every [`STEP_MS`].
const SETTLE_MS: u64 = 12_000;
/// How many times a tray is scrolled, or a group in it opened, for one row.
const MAX_MOVES: usize = 40;
/// How many times an iOS row is swiped away before the call gives up.
const SWIPES: usize = 4;
/// How many times opening an iOS stack may be refused, as it is while the list still moves.
const MAX_REFUSED: usize = 5;
/// How many times iOS is asked for Notification Center: a banner, which stays about 5 s, takes the
/// swipe for itself.
const OPENS: usize = 6;
/// How many banners are flicked away before one of those tries.
const MAX_BANNERS: usize = 40;
/// The most rows one iOS `clear_all` swipes away.
const MAX_CLEARED: usize = 100;
const REPLY: &str = "Reply";
/// How long VoiceOver's focus, and the button a press draws out, take to be in place.
const AIDE_MS: u64 = 400;
/// How long each tap of VoiceOver's double tap is held.
const TAP_MS: u64 = 40;
/// The most characters of a style's text an error names.
const MAX_NAMED: usize = 80;

// What a refused swipe was for.
const TO_DISMISS: &str = "a notification is dismissed with one: turn the reader off, or do it by hand";
const TO_REACH: &str = "a notification further down the list is reached with one: turn the reader off, or do it by hand";
const TO_VIEW: &str = "a notification that a hold doesn't open shows its buttons and its reply field only after one: turn the reader off, \
                       or answer it by hand";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Find,
    Wait,
    Tap,
    Dismiss,
    Reply,
    ClearAll,
}

impl Action {
    fn name(self) -> &'static str {
        match self {
            Action::Find => "find",
            Action::Wait => "wait",
            Action::Tap => "tap",
            Action::Dismiss => "dismiss",
            Action::Reply => "reply",
            Action::ClearAll => "clear_all",
        }
    }
}

/// A `notification` call, read; nothing touches the device.
#[derive(Clone, Debug)]
pub(crate) struct Request {
    action: Action,
    /// `app` is the call's `bundle_id`; for the rows iOS draws, its name once the device says it.
    wanted: Wanted,
    button: Option<String>,
    reply: Option<String>,
    /// What `wait` counts as there already; without one, what is there when it starts.
    cursor: Option<Cursor>,
    /// `wait` is for none to arrive.
    absent: bool,
    /// A locked iOS device is unlocked first.
    unlock: bool,
    timeout_ms: u64,
}

impl Request {
    pub(crate) fn parse(p: &Value) -> Result<Request, String> {
        let action = match str_param(p, "action").ok_or("missing `action`: find, tap, dismiss, reply or clear_all")? {
            "find" => Action::Find,
            "wait" => Action::Wait,
            "tap" => Action::Tap,
            "dismiss" => Action::Dismiss,
            "reply" => Action::Reply,
            "clear_all" => Action::ClearAll,
            other => return Err(format!("`action` is find, wait, tap, dismiss, reply or clear_all, not `{other}`")),
        };
        let given = |k: &str| str_param(p, k).filter(|v| !v.trim().is_empty()).map(str::to_owned);
        let app = app_param(p).map(str::to_owned);
        let wanted = Wanted { key: given("key"), app, title: given("title"), text: given("text"), contains: given("contains") };
        if !matches!(action, Action::ClearAll | Action::Wait) && wanted == Wanted::default() {
            return Err("give `key`, `bundle_id`, `title`, `text` or `contains`: which notification".into());
        }
        let (button, reply) = (given("button"), given("reply"));
        if button.is_some() && !matches!(action, Action::Tap | Action::Reply) {
            return Err("`button` is for tap and reply".into());
        }
        if reply.is_some() != (action == Action::Reply) {
            return Err(if reply.is_some() { "`reply` is for action reply" } else { "missing `reply`: the text to send" }.into());
        }
        let (cursor, absent) = (str_param(p, "cursor").map(Cursor::parse).transpose()?, opt_bool(p, "absent")?);
        if action != Action::Wait && (cursor.is_some() || absent.is_some()) {
            return Err("`cursor` and `absent` are for wait".into());
        }
        let unlock = opt_bool(p, "unlock")? == Some(true);
        if unlock && matches!(action, Action::Find | Action::Wait) {
            return Err("`unlock` is for tap, dismiss, reply and clear_all: find and wait read a locked device as it is".into());
        }
        let timeout_ms = opt_u64(p, "timeout_ms").unwrap_or(TIMEOUT_MS);
        let most = if action == Action::Wait { MAX_WAIT_MS } else { MAX_TIMEOUT_MS };
        if timeout_ms > most {
            return Err(format!("`timeout_ms` is at most {most} for {}", action.name()));
        }
        Ok(Request { action, wanted, button, reply, cursor, absent: absent == Some(true), unlock, timeout_ms })
    }
}

/// Whether `notifications`' `source` asks for the rows the screen draws.
pub(crate) fn from_screen(platform: Platform, p: &Value) -> Result<bool, String> {
    match (platform, str_param(p, "source")) {
        (_, None) | (Platform::Ios, Some("store")) => Ok(false),
        (Platform::Ios, Some("screen")) => Ok(true),
        (Platform::Ios, Some(other)) => Err(format!("`source` is store or screen, not `{other}`")),
        (Platform::Android, Some(_)) => Err("`source` is iOS's: Android's list is the notification service's".into()),
    }
}

/// Runs a `notification` call.
pub(crate) fn run(io: &mut dyn Io, platform: Platform, p: &Value, req: &Request) -> Result<Value, String> {
    let mut t = Tray::new(io, platform, p);
    let done = match platform {
        Platform::Android if req.unlock => return Err("`unlock` is iOS's: Android's shade opens over a lock screen".into()),
        _ if req.action == Action::Wait => t.wait(req),
        Platform::Android => t.android(req),
        Platform::Ios => t.ios(req),
    };
    let mut out = done?;
    out["action"] = json!(req.action.name());
    out["waited_ms"] = json!(t.waited_ms);
    Ok(t.answer(out))
}

/// `notifications` on iOS from the screen, asked for or, for the reason `why`, for want of the
/// store: the rows Notification Center draws, top to bottom, which have no key.
pub(crate) fn list_drawn(io: &mut dyn Io, p: &Value, why: Option<&str>) -> Result<Value, String> {
    let mut wanted = Wanted { app: app_param(p).map(str::to_owned), ..Wanted::default() };
    let mut t = Tray::new(io, Platform::Ios, p);
    t.app_name(&mut wanted)?;
    let rows = t.inside(|t| {
        let mut all = Vec::new();
        for scrolled in 0..MAX_MOVES {
            let page = tray::tray_rows(&t.read()?);
            let before = all.len();
            tray::append_page(&mut all, page);
            if all.len() == before && scrolled > 0 {
                break;
            }
            match t.scroll_ios() {
                Err(e) if reader_press::was_taken(&e) => {
                    t.warning = Some(format!("only what shows is listed: {e}"));
                    break;
                }
                scrolled => scrolled?,
            }
        }
        Ok(all)
    })?;
    let rows: Vec<Value> = wanted.pick(&rows, TrayRow::item).into_iter().map(TrayRow::to_json).collect();
    let mut out = json!({"count": rows.len(), "notifications": rows, "source": "screen"});
    if let Some(why) = why {
        out["fallback_reason"] = json!(why);
    }
    Ok(t.answer(out))
}

fn text<'a>(n: &'a Value, field: &str) -> Option<&'a str> {
    n.get(field).and_then(Value::as_str)
}

fn item(n: &Value) -> Item<'_> {
    let mut drawn: Vec<&str> = ["big_text", "conversation_title", "subtitle"].into_iter().filter_map(|k| text(n, k)).collect();
    drawn.extend(list(n, "lines").filter_map(Value::as_str));
    drawn.extend(list(n, "entries").flat_map(|e| [text(e, "sender"), text(e, "text")]).flatten());
    Item { key: text(n, "key"), app: text(n, "bundle_id"), title: text(n, "title"), text: text(n, "text"), drawn }
}

fn list<'a>(n: &'a Value, field: &str) -> impl Iterator<Item = &'a Value> {
    n[field].as_array().into_iter().flatten()
}

/// What a row may show for `n`, title and text, most telling first: its style's content, which its
/// own title and text may leave out (#5637). A conversation shows its last message.
fn drawn_as(n: &Value) -> Vec<(Option<&str>, Option<&str>)> {
    let mut out = Vec::new();
    if let Some(last) = list(n, "entries").last() {
        let said = text(last, "text");
        out.extend([text(last, "sender"), text(n, "conversation_title")].into_iter().flatten().map(|t| (Some(t), said)));
    }
    let first = list(n, "lines").next().and_then(Value::as_str);
    out.extend([text(n, "big_text"), first].into_iter().flatten().map(|t| (text(n, "title"), Some(t))));
    out
}

/// What tells two listed notifications apart to a person looking at the shade.
fn reads_as(a: &Value, b: &Value) -> bool {
    ["title", "text", "big_text", "lines", "conversation_title", "entries"].iter().all(|k| a[k] == b[k])
}

/// Whether `row` is drawn where it was read.
fn stands(frame: &ObserveFrame, row: &TrayRow) -> bool {
    tray::laid_rows(frame).iter().any(|r| r.key == row.key && r.bounds == row.bounds && r.stacked == row.stacked && r.reads_as(row))
}

/// A notification in an error: its title, else its text.
fn called(title: Option<&str>, text: Option<&str>) -> String {
    format!("`{}`", title.or(text).unwrap_or("(no title)"))
}

/// [`called`] for a listed one, and what its style draws that neither says.
fn name(n: &Value) -> String {
    let (title, body) = (text(n, "title"), text(n, "text"));
    let own = called(title, body);
    let drawn = match list(n, "entries").last() {
        Some(e) => [text(e, "sender"), text(e, "text")].into_iter().flatten().collect::<Vec<_>>().join(": "),
        None => text(n, "big_text").or_else(|| list(n, "lines").next()?.as_str()).unwrap_or_default().to_owned(),
    };
    let said = |s: &str| title.is_some_and(|t| t.contains(s)) || body.is_some_and(|t| t.contains(s));
    if drawn.is_empty() || said(&drawn) || list(n, "entries").last().and_then(|e| text(e, "text")).is_some_and(said) {
        return own;
    }
    let short: String = drawn.chars().take(MAX_NAMED).collect();
    format!("{own} (`{short}{}`)", if short.len() < drawn.len() { "…" } else { "" })
}

struct Tray<'a> {
    io: &'a mut dyn Io,
    platform: Platform,
    /// The device's own parameters, for every call; Android's also takes `backend`.
    base: Map<String, Value>,
    backend: Option<Value>,
    start: u64,
    waited_ms: u64,
    path: Map<String, Value>,
    /// The frames are `uiautomator dump`s.
    stock: bool,
    warning: Option<String>,
    /// What the device said of a screen reader, asked once, for the reads that can't say.
    asked: Option<Takes>,
}

/// What an opened iOS notification answered with.
enum Opened {
    /// The button asked for: its window, key and label.
    Button(i64, String, Option<String>),
    /// The reply's field, with no button to press first.
    Field,
}

impl<'a> Tray<'a> {
    fn new(io: &'a mut dyn Io, platform: Platform, p: &Value) -> Tray<'a> {
        let own = if platform == Platform::Ios { "set" } else { "platform" };
        let given = |k: &str| p.get(k).filter(|v| !v.is_null()).cloned();
        let base = ["device", "platform", own].into_iter().filter_map(|k| Some((k.to_owned(), given(k)?))).collect();
        let start = io.now_ms();
        let backend = given("backend").filter(|_| platform == Platform::Android);
        Tray { io, platform, base, backend, start, waited_ms: 0, path: Map::new(), stock: false, warning: None, asked: None }
    }

    fn answer(self, mut out: Value) -> Value {
        if let Some(o) = out.as_object_mut() {
            o.extend(self.warning.map(|w| ("warning".to_owned(), json!(w))));
            o.extend(self.path);
        }
        out
    }

    // ---- Calls -------------------------------------------------------------------------------

    fn send(&mut self, method: &str, more: Value) -> Result<Value, String> {
        let mut call = self.base.clone();
        call.extend(more.as_object().cloned().unwrap_or_default());
        self.io.send(method, Value::Object(call))
    }

    /// [`Tray::send`] with the caller's `backend`.
    fn by_backend(&mut self, method: &str, mut more: Value) -> Result<Value, String> {
        if let Some(b) = &self.backend {
            more["backend"] = b.clone();
        }
        self.send(method, more)
    }

    fn note_path(&mut self, answer: &Value) {
        for k in ["backend_used", "fallback_reason"] {
            answer.get(k).and_then(|v| self.path.insert(k.into(), v.clone()));
        }
    }

    fn read(&mut self) -> Result<ObserveFrame, String> {
        let raw = reader_press::read(self.io)?;
        if reader_press::last() == Takes::Unknown {
            let io = &mut *self.io;
            reader_press::note(*self.asked.get_or_insert_with(|| match io.reader_runs() {
                Ok(true) => Takes::Yes,
                Ok(false) => Takes::No,
                Err(_) => Takes::Unknown,
            }));
        }
        self.note_path(&raw);
        let frame = parsed(&raw)?;
        self.stock = frame.source == "uiautomator";
        Ok(frame)
    }

    /// Asks until it answers, for `ms` and at least twice (a stock read takes seconds).
    fn until<T>(&mut self, ms: u64, mut ask: impl FnMut(&mut Self) -> Result<Option<T>, String>) -> Result<Option<T>, String> {
        let from = self.io.now_ms();
        let mut asked = 0;
        loop {
            if let Some(got) = ask(self)? {
                return Ok(Some(got));
            }
            asked += 1;
            if self.io.canceled() {
                return Err("canceled".into());
            }
            if self.io.now_ms().saturating_sub(from) >= ms && asked > 1 {
                return Ok(None);
            }
            self.io.sleep_ms(POLL_MS);
        }
    }

    fn act(&mut self, window: i64, key: &str, action: &str, args: Value) -> Result<(), String> {
        self.answered(json!({"window": window, "key": key, "action": action, "args": args}), action)
    }

    fn answered(&mut self, call: Value, action: &str) -> Result<(), String> {
        let answer = self.by_backend("act", call)?;
        if answer.get("accepted") != Some(&json!(false)) {
            return Ok(());
        }
        if self.platform == Platform::Ios && reader_on() {
            return reader_press::pressed_ios(&answer);
        }
        // The callers tap or press again.
        Err(format!("the notification didn't accept `{action}`"))
    }

    /// [`Tray::act`] on `row`. A screen reader's press isn't made again, so it names the row by what it says too: its key may be
    /// another row's by now, and then nothing is sent (`stale`).
    fn act_row(&mut self, row: &TrayRow, action: &str) -> Result<(), String> {
        let call = Self::on_row(row, action);
        self.answered(call, action)
    }

    fn on_row(row: &TrayRow, action: &str) -> Value {
        let mut call = json!({"window": row.window, "key": row.key, "action": action});
        if reader_on() {
            call["expect"] = json!({"label": row.label});
        }
        call
    }

    /// Taps where `at` is, for the node `key` of `window` in `frame`, the last read.
    fn tap_node(&mut self, frame: &ObserveFrame, window: i64, key: &str, at: (i32, i32)) -> Result<(), String> {
        Press::of(frame, window, key).run(|| self.by_backend("tap", json!({"x": at.0, "y": at.1}))).map(drop)
    }

    /// Clicks a node, or taps where it is when it takes no click of its own. With TalkBack on it is a tap for the node, which
    /// goes out as `tap {selector}`'s does: the click, then TalkBack's double tap for a node that refuses it.
    fn press(&mut self, frame: &ObserveFrame, window: i64, n: &Node) -> Result<(), String> {
        let clicks = tray::offers(n, "click");
        if clicks && !reader_on() {
            return self.act(window, &n.key, "click", json!({}));
        }
        let at = sim_core::a11y::android_press::press_point(frame, window, &n.key);
        // Its click needs no point: one under the shelf is pressed all the same.
        let at = at.or_else(|e| n.bounds.filter(|_| clicks).map(center).ok_or_else(|| e.reason()))?;
        self.tap_node(frame, window, &n.key, at)
    }

    fn touch(&mut self, frame: &ObserveFrame, row: &TrayRow) -> Result<(), String> {
        self.tap_node(frame, row.window, &row.key, center(row.bounds))
    }

    /// Drags from one point to another, slowly enough that a list doesn't fly.
    /// `refused` says what needs it, for a screen reader that takes it.
    fn drag(&mut self, refused: &'static str, from: (i32, i32), to: (i32, i32)) -> Result<(), String> {
        let call = json!({"x1": from.0, "y1": from.1, "x2": to.0, "y2": to.1, "duration_ms": 300});
        reader_press::by_touch(refused, || self.by_backend("swipe", call)).map(drop)
    }

    // ---- The tray ----------------------------------------------------------------------------

    fn open(&mut self) -> Result<bool, String> {
        let frame = self.read()?;
        Ok(match self.platform {
            Platform::Android => tray::shade_open(&frame),
            Platform::Ios => match ios_cover_sheet::detect(&frame) {
                Some(CoverSheet::LockScreen) => {
                    return Err("the device is locked, and a locked one has no Notification Center: `unlock: true` unlocks it first".into());
                }
                sheet => sheet.is_some(),
            },
        })
    }

    fn statusbar(&mut self, command: &str) -> Result<(), String> {
        self.send("exec", json!({"program": "cmd", "args": ["statusbar", command]})).map(drop)
    }

    /// Runs `work` with the tray open, and leaves it as it was.
    fn inside<T>(&mut self, work: impl FnOnce(&mut Self) -> Result<T, String>) -> Result<T, String> {
        if self.open()? {
            return work(self);
        }
        self.pull_down()?;
        let done = work(self);
        if let Err(e) = self.close() {
            self.warning = Some(format!("the notifications are still open: {e}"));
        }
        done
    }

    fn pull_down(&mut self) -> Result<(), String> {
        let mut opened = None;
        for tries in 0..if self.platform == Platform::Ios { OPENS } else { 1 } {
            if tries > 1 {
                self.flick_banners()?;
            }
            if self.stock {
                self.statusbar("expand-notifications")?;
            } else {
                self.send("global_action", json!({"action": "notifications"}))?;
            }
            opened = self.until(STEP_MS, |t| Ok(t.open()?.then_some(())))?;
            if opened.is_some() {
                break;
            }
        }
        opened.ok_or_else(|| {
            let why =
                if self.platform == Platform::Ios && reader_on() { " (VoiceOver is on, and may take the swipe for them)" } else { "" };
            format!("the notifications were asked for, but the screen doesn't show them{why}")
        })
    }

    /// Flicks away the banners that take the swipe Notification Center opens with, until none has
    /// come for two reads: where many wait, the next is a moment behind. The list keeps them all.
    fn flick_banners(&mut self) -> Result<(), String> {
        let mut quiet = 0;
        for _ in 0..MAX_BANNERS {
            let banner = tray::tray_rows(&self.read()?).first().map(|r| r.bounds);
            if let Some(b) = banner {
                quiet = 0;
                let x = b.x + b.width / 2;
                self.drag(
                    "a banner over the notifications is flicked away with one: turn the reader off, or do it by hand",
                    (x, b.y + b.height / 2),
                    (x, 1),
                )?;
            } else if quiet == 1 {
                break;
            } else {
                quiet += 1;
            }
            self.io.sleep_ms(4 * POLL_MS);
        }
        Ok(())
    }

    /// Puts the tray away, if it is still up: what was tapped may have closed it.
    fn close(&mut self) -> Result<(), String> {
        if !self.open()? {
            return self.gone();
        }
        let closed = |t: &mut Self, ms| t.until(ms, |t| Ok((!t.open()?).then_some(())));
        if self.platform == Platform::Ios {
            self.send("button", json!({"button": "home"}))?;
        } else {
            // The reader's action is API 31 and later: API 30 takes it and does nothing (#5745).
            let asked = !self.stock && self.send("global_action", json!({"action": "dismiss_notification_shade"})).is_ok();
            if asked && closed(self, CLOSE_MS)?.is_some() {
                return self.gone();
            }
            self.statusbar("collapse")?;
        }
        closed(self, STEP_MS)?.ok_or_else(|| "they were told to close".to_owned())?;
        self.gone()
    }

    /// Waits until Android's closed shade has slid away: until then it takes the next tap. A stock
    /// read is of the window under it, and takes longer than the shade does.
    fn gone(&mut self) -> Result<(), String> {
        if self.platform == Platform::Ios || self.stock {
            return Ok(());
        }
        let mut last = None;
        self.until(STEP_MS, |t| {
            let parts = tray::shade_parts(&t.read()?);
            let still = parts.is_empty() || last.as_ref() == Some(&parts);
            last = Some(parts);
            Ok(still.then_some(()))
        })
        .map(drop)
    }

    /// Types `reply` into the field `field` finds once it shows, and presses the button `send` finds.
    fn answer_in(&mut self, reply: &str, field: fn(&Node) -> bool, send: fn(&Node) -> bool) -> Result<(), String> {
        let shown = |t: &mut Self, is: fn(&Node) -> bool| {
            t.until(STEP_MS, |t| {
                let frame = t.read()?;
                Ok(find(&frame, is).map(|(window, n)| (window, n.clone(), frame.clone())))
            })
        };
        let (window, n, _) = shown(self, field)?.ok_or("the button opened no field to reply in")?;
        self.act(window, &n.key, "set_text", json!({"text": reply}))?;
        let (window, n, frame) = shown(self, send)?.ok_or("the reply is typed, but there is no Send button: nothing was sent")?;
        self.press(&frame, window, &n)
    }

    // ---- The list ----------------------------------------------------------------------------

    fn listed(&mut self) -> Result<Vec<Value>, String> {
        // iOS's store alone: the rows its tray draws have no keys.
        let answer = match self.platform {
            Platform::Android => self.by_backend("notifications", json!({}))?,
            Platform::Ios => self.send("notifications", json!({"backend": "native"}))?,
        };
        self.note_path(&answer);
        Ok(answer["notifications"].as_array().cloned().unwrap_or_default())
    }

    /// The notification asked for, waited for in the list.
    fn find(&mut self, req: &Request) -> Result<Value, String> {
        let mut seen = Vec::new();
        // A group's header repeats its notifications.
        let real = |n: &&Value| n["group_summary"] != json!(true) || req.wanted.key.is_some();
        let hit = self.until(req.timeout_ms, |t| {
            seen = t.listed()?;
            Ok(req.wanted.pick(&seen, item).into_iter().find(real).cloned())
        })?;
        self.waited_ms = self.io.now_ms().saturating_sub(self.start);
        hit.ok_or_else(|| {
            let names: Vec<_> = seen.iter().take(crate::by_selector::SHOWN).map(name).collect();
            format!("no notification matches after {} ms; the device lists {}", req.timeout_ms, list_or_none(&names))
        })
    }

    // ---- Android -----------------------------------------------------------------------------

    fn android(&mut self, req: &Request) -> Result<Value, String> {
        if req.action == Action::ClearAll {
            return self.clear_android(&req.wanted);
        }
        let hit = self.find(req)?;
        let mut out = json!({"notification": hit});
        if req.action == Action::Find {
            return Ok(out);
        }
        let button = req.button.as_deref().or((req.action == Action::Reply).then_some(REPLY));
        if let Some(b) = button {
            let labels: Vec<&str> = hit["actions"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
            let label = labels.iter().find(|l| tray::same(l, b));
            let label = label.ok_or_else(|| format!("the notification has no button `{b}`; its buttons: {}", list_or_none(&labels)))?;
            out["button"] = json!(label);
        }
        self.inside(|t| match (req.action, button) {
            (Action::Dismiss, _) => t.dismiss_android(&hit),
            (_, Some(b)) => {
                t.button_android(&hit, b)?;
                let Some(reply) = &req.reply else { return Ok(()) };
                let field = |n: &Node| tray::has_id(n, "remote_input_text");
                t.answer_in(reply, field, |n| tray::has_id(n, "remote_input_send"))
            }
            _ => {
                let (frame, window, key) = t.row_android(&hit)?;
                let n = node(&frame, window, &key)?;
                match tray::in_view(&frame, n).filter(|b| !tray::offers(n, "click") && Some(*b) != n.bounds) {
                    // Partly under the shelf: the middle of what isn't.
                    Some(b) => t.tap_node(&frame, window, &key, center(b)),
                    None => t.press(&frame, window, n),
                }
            }
        })?;
        Ok(out)
    }

    /// `wait` (#5630): the first match posted after the cursor, or with `absent` that none is until
    /// the time is up. One posted again counts as an arrival: a chat's next message has its key.
    fn wait(&mut self, req: &Request) -> Result<Value, String> {
        let mut then = req.cursor.clone();
        loop {
            let list = self.listed()?;
            let now = Cursor::of(&list);
            let from = then.get_or_insert_with(|| now.clone());
            let came: Vec<Value> = list.into_iter().filter(|n| from.arrival(n).is_some()).collect();
            // A group's header repeats its notifications.
            let real = |n: &&Value| n["group_summary"] != json!(true) || req.wanted.key.is_some();
            let hit =
                if req.wanted == Wanted::default() { came.iter().find(real) } else { req.wanted.pick(&came, item).into_iter().find(real) };
            self.waited_ms = self.io.now_ms().saturating_sub(self.start);
            match hit {
                Some(n) if req.absent => {
                    let app = text(n, "bundle_id").unwrap_or("an app");
                    return Err(format!(
                        "a notification arrived after {} ms: {} of {app}, key `{}`",
                        self.waited_ms,
                        name(n),
                        text(n, "key").unwrap_or("")
                    ));
                }
                Some(n) => return Ok(json!({"notification": n, "cursor": now.encode()})),
                None if self.waited_ms >= req.timeout_ms && req.absent => return Ok(json!({"absent": true, "cursor": now.encode()})),
                None if self.waited_ms >= req.timeout_ms => {
                    let names: Vec<_> = came.iter().take(crate::by_selector::SHOWN).map(name).collect();
                    let from = if req.cursor.is_some() { "the cursor" } else { "the call" };
                    let hint = if req.cursor.is_some() { "" } else { " (`find` takes one that was there; `cursor` says since when)" };
                    return Err(format!(
                        "no notification matched in {} ms; arrived since {from}: {}{hint}",
                        req.timeout_ms,
                        list_or_none(&names)
                    ));
                }
                None if self.io.canceled() => return Err("canceled".into()),
                None => self.io.sleep_ms(WAIT_POLL_MS.min(req.timeout_ms - self.waited_ms)),
            }
        }
    }

    /// The row of `n`, in the frame that shows it: its group opened, or the shade scrolled to it.
    fn row_android(&mut self, n: &Value) -> Result<(ObserveFrame, i64, String), String> {
        let all = self.listed()?;
        let alike = |same: fn(&Value, &Value) -> bool| all.iter().filter(move |o| same(o, n) && o["key"] != n["key"]);
        if alike(reads_as).any(|o| o["bundle_id"] != n["bundle_id"]) {
            return Err("another app's notification reads the same, and the shade can't tell them apart: dismiss that one first".into());
        }
        let own_title = !alike(|a, b| a["title"] == b["title"]).any(|o| o["group_summary"] != json!(true));
        // One of the app's that has the same title and text but draws something else: its row could
        // be taken for this one, so only what the style draws names it.
        let twin =
            alike(|a, b| a["title"] == b["title"] && a["text"] == b["text"] && !reads_as(a, b)).any(|o| o["group_summary"] != json!(true));
        let mut opened: Vec<String> = Vec::new();
        let mut last = Vec::new();
        // Whether the shade was scrolled for a row that lies under its shelf.
        let mut raised = false;
        for _ in 0..MAX_MOVES {
            let frame = self.read()?;
            let row = drawn_as(n).into_iter().find_map(|(title, text)| tray::shade_row(&frame, title, text, false));
            let row = row.or_else(|| tray::shade_row(&frame, text(n, "title"), text(n, "text"), own_title).filter(|_| !twin));
            // Its own group first; without a row, any group may hold it.
            let groups: Vec<&Node> = match row {
                Some(r) => r.group.into_iter().collect(),
                None => tray::shade_rows(&frame).into_iter().map(|r| r.node).collect(),
            };
            let closed = groups.into_iter().filter(|g| !opened.contains(&g.key)).find_map(|g| Some((g, tray::closed_group(g)?)));
            if let Some((group, expander)) = closed {
                opened.push(group.key.clone());
                let window = tray::shade_rows(&frame).iter().find(|r| r.node.key == group.key).map_or(0, |r| r.window);
                if tray::offers(expander, "expand") {
                    self.act(window, &expander.key, "expand", json!({}))?;
                } else {
                    self.press(&frame, window, expander)?;
                }
                self.io.sleep_ms(2 * POLL_MS);
                continue;
            }
            if let Some(r) = row {
                let (window, key) = (r.window, r.node.key.clone());
                if tray::in_view(&frame, r.node).is_none()
                    && !std::mem::replace(&mut raised, true)
                    && let Some((window, scroller)) = tray::shade_scroller(&frame)
                {
                    self.act(window, &scroller.key, "scroll_forward", json!({}))?;
                    self.io.sleep_ms(2 * POLL_MS);
                    continue;
                }
                return Ok((frame, window, key));
            }
            let shown: Vec<String> = tray::shade_rows(&frame).iter().map(|r| r.node.key.clone()).collect();
            let scroller = tray::shade_scroller(&frame).filter(|_| shown != last);
            let Some((window, scroller)) = scroller else { break };
            last = shown;
            self.act(window, &scroller.key, "scroll_forward", json!({}))?;
            self.io.sleep_ms(2 * POLL_MS);
        }
        Err(format!("the notification service lists {}, but the shade shows no row for it", name(n)))
    }

    fn button_android(&mut self, n: &Value, label: &str) -> Result<(), String> {
        for opened in [false, true] {
            let (frame, window, key) = self.row_android(n)?;
            let row = node(&frame, window, &key)?;
            if let Some(b) = tray::shade_button(row, label) {
                return self.press(&frame, window, b);
            }
            if opened {
                break;
            }
            // A row that isn't open shows no buttons.
            if tray::offers(row, "expand") {
                self.act(window, &key, "expand", json!({}))?;
            } else if let Some(b) = tray::own(row).into_iter().find(|n| tray::has_id(n, "expand_button")) {
                self.press(&frame, window, b)?;
            }
            self.io.sleep_ms(2 * POLL_MS);
        }
        Err(format!("the notification has a button `{label}`, but its row in the shade doesn't show it"))
    }

    /// Dismisses `n` and waits until the service no longer lists it.
    fn dismiss_android(&mut self, n: &Value) -> Result<(), String> {
        let title = name(n);
        let (frame, window, key) = self.row_android(n)?;
        let row = node(&frame, window, &key)?;
        // Two that read the same can go in either order.
        let count = |l: &[Value]| l.iter().filter(|o| reads_as(o, n) && o["bundle_id"] == n["bundle_id"]).count();
        let before = count(&self.listed()?);
        if tray::offers(row, "dismiss") {
            self.act(window, &key, "dismiss", json!({}))?;
        } else if !self.stock && n["clearable"] == json!(false) {
            return Err(format!("{title} can't be dismissed: its app keeps it there"));
        } else {
            let b = tray::in_view(&frame, row).ok_or("the notification's row has no place on the screen")?;
            let y = b.y + b.height / 2;
            self.drag(TO_DISMISS, (b.x + b.width / 10, y), (b.x + b.width * 9 / 10, y))?;
        }
        let gone = self.until(STEP_MS, |t| Ok((count(&t.listed()?) < before).then_some(())))?;
        gone.ok_or_else(|| {
            let why = if n["clearable"] == json!(false) { ": its app keeps it there" } else { "" };
            format!("{title} was dismissed, but the device still lists it{why}")
        })
    }

    fn clear_android(&mut self, wanted: &Wanted) -> Result<Value, String> {
        let all = self.listed()?;
        let (clear, keep): (Vec<&Value>, Vec<&Value>) =
            wanted.pick(&all, item).into_iter().filter(|n| n["group_summary"] != json!(true)).partition(|n| n["clearable"] != json!(false));
        let mut cleared = Vec::new();
        if !clear.is_empty() {
            self.inside(|t| {
                for n in &clear {
                    t.dismiss_android(n).map_err(|e| partly(e, cleared.len(), "notifications"))?;
                    cleared.push((*n).clone());
                }
                Ok(())
            })?;
        }
        Ok(json!({"cleared": cleared, "kept": keep.len()}))
    }

    // ---- iOS ---------------------------------------------------------------------------------

    /// A row names its app, so a bundle id becomes the name the device shows for it.
    fn app_name(&mut self, wanted: &mut Wanted) -> Result<(), String> {
        let Some(id) = wanted.app.take() else { return Ok(()) };
        let apps = self.send("apps", json!({"type": "all", "search": id}))?;
        let app = apps["apps"].as_array().into_iter().flatten().find(|a| a["bundle_id"] == json!(id));
        let label = app.ok_or_else(|| format!("`{id}` isn't installed"))?["label"].as_str();
        wanted.app = Some(label.ok_or_else(|| format!("`{id}` has no name to find in Notification Center"))?.to_owned());
        Ok(())
    }

    fn scroll_ios(&mut self) -> Result<(), String> {
        let frame = self.read()?;
        self.scroll(&frame, false, i32::MAX)
    }

    /// Scrolls Notification Center on, or `back`, by a drag of at most `by` pixels; it runs on after.
    fn scroll(&mut self, frame: &ObserveFrame, back: bool, by: i32) -> Result<(), String> {
        let screen = frame.displays.first().ok_or("the screen has no size")?;
        let (x, low) = (screen.width / 2, screen.height * 3 / 4);
        let high = low - by.min(screen.height * 11 / 20);
        if back {
            self.drag(TO_REACH, (x, high), (x, low))?
        } else {
            self.drag(TO_REACH, (x, low), (x, high))?
        }
        self.io.sleep_ms(2 * POLL_MS);
        Ok(())
    }

    /// Unlocks a locked device if the call says so. While Notification Center is up the lock state
    /// reads locked too, and a lit lock screen draws its rows as Notification Center does: neither
    /// needs an unlock to be acted on.
    fn unlocked(&mut self, req: &Request) -> Result<bool, String> {
        if self.send("foreground", json!({}))?["locked"] != json!(true) {
            return Ok(false);
        }
        if req.unlock {
            self.send("wake_and_unlock", json!({}))?;
            // The lock screen slides away, and looks like an open Notification Center meanwhile.
            self.until(STEP_MS, |t| Ok(ios_cover_sheet::detect(&t.read()?).is_none().then_some(())))?;
            return Ok(true);
        }
        match ios_cover_sheet::detect(&self.read()?) {
            Some(CoverSheet::NotificationCenter { .. }) => Ok(false),
            _ => Err("the device is locked: `unlock: true` unlocks it first (`find` and `notifications` read it as it is)".into()),
        }
    }

    fn ios(&mut self, req: &Request) -> Result<Value, String> {
        // A store that can't be read leaves what Notification Center draws, where nothing has a key.
        if let Err(e) = self.listed() {
            if req.wanted.key.is_some() {
                return Err(e);
            }
            self.path.extend([("fallback_reason".to_owned(), json!(e)), ("source".to_owned(), json!("screen"))]);
            return self.ios_drawn(req);
        }
        self.path.insert("source".into(), json!("store"));
        if req.action == Action::Find {
            return Ok(json!({"notification": self.find(req)?}));
        }
        let hit = if req.action == Action::ClearAll { None } else { Some(self.find(req)?) };
        let was_locked = self.unlocked(req)?;
        let mut out = self.inside(|t| {
            let Some(hit) = hit else {
                return Ok(json!({"cleared": t.clear_ios(&req.wanted)?, "kept": 0}));
            };
            let key = text(&hit, "key").unwrap_or_default().to_owned();
            let mut out = json!({"notification": hit});
            if req.action == Action::Dismiss {
                t.dismiss_keys(&[key], false)?;
                return Ok(out);
            }
            let (row, _) = t.aim(&[key], false)?;
            let button = req.button.as_deref().or((req.action == Action::Reply).then_some(REPLY));
            match button {
                None => t.tap_ios(&row)?,
                Some(b) => {
                    if let Some(said) = t.button_ios(&row, b, req.reply.is_some())? {
                        out["button"] = json!(said);
                    }
                    if let Some(reply) = &req.reply {
                        t.answer_ios(reply)?;
                    }
                }
            }
            Ok(out)
        })?;
        if was_locked {
            out["locked"] = json!(true);
        }
        Ok(out)
    }

    /// The row of one of `keys`, or with `whole` a stack that holds nothing else, on the screen: the
    /// list scrolled to it and its stack opened. Answers the keys the row holds.
    fn aim(&mut self, keys: &[String], whole: bool) -> Result<(TrayRow, Vec<String>), String> {
        let (mut refused, mut unfolds, mut closed) = (0, 0, 0);
        // The stacks pressed for a screen reader, and since when no row it can press holds one of `keys`.
        let mut pressed: Vec<TrayRow> = Vec::new();
        let mut missing: Option<u64> = None;
        let (mut last, mut same, mut turns, mut unsure, mut back) = (Vec::new(), 0, 0, false, false);
        for _ in 0..MAX_MOVES {
            // Read before the screen: a row drawn since then only fits no notification.
            let list = self.listed()?;
            let frame = self.read()?;
            if ios_cover_sheet::detect(&frame).is_none() {
                // Gone, as after an unlock: what is under it isn't scrolled.
                closed += 1;
                if closed == MAX_REFUSED {
                    return Err("Notification Center closed by itself".into());
                }
                self.pull_down()?;
                missing = None;
                last.clear();
                continue;
            }
            let height = frame.displays.first().ok_or("the screen has no size")?.height;
            let rows = tray::laid_rows(&frame);
            let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64);
            let shown: Vec<Listed<'_>> = list
                .iter()
                .map(|n| Listed {
                    bundle_id: text(n, "bundle_id").unwrap_or_default(),
                    thread: text(n, "thread").unwrap_or_default(),
                    app: text(n, "app"),
                    title: text(n, "title"),
                    text: text(n, "text"),
                    age: n["posted_ms"].as_i64().map(|at| (now - at) / 1000),
                })
                .collect();
            // A busy device draws one long after it lists it.
            let fresh = shown.iter().take_while(|n| n.age.is_some_and(|age| age < DRAWN_LATE_S)).count();
            // Rows are laid out a little above the screen too, so with none there the first is the list's.
            let top = rows.first().is_some_and(|r| r.bounds.y > height / 10);
            // The next row would show above the pile at the bottom edge.
            let end = rows.last().is_some_and(|r| r.bounds.y + r.bounds.height < height * 3 / 4);
            let places = ios_notifications::place(&rows, &shown, (top, end), fresh);
            // Newer than all that is drawn: above, where the list was open and scrolled.
            let newest = places.iter().flatten().min();
            if turns == 0
                && newest.is_some_and(|top| !list[*top..].iter().any(|n| text(n, "key").is_some_and(|k| keys.iter().any(|w| w == k))))
            {
                back = true;
            }
            let holds: Vec<Vec<String>> =
                places.into_iter().map(|can| can.into_iter().filter_map(|i| text(&list[i], "key").map(str::to_owned)).collect()).collect();
            // Pulled to its top the list folds up into the newest row low on the screen. A tap there
            // only unfolds it, and a whole scroll runs past the newest ones: a short one unfolds it.
            let shows = holds.iter().flatten().collect::<std::collections::BTreeSet<_>>().len();
            // A screen reader takes that scroll, and its press needs none.
            if !reader_on() && unfolds < 4 && rows.first().is_some_and(|r| r.bounds.y > height * 3 / 5) && shows < list.len() {
                unfolds += 1;
                self.scroll(&frame, false, height / 5)?;
                last.clear();
                continue;
            }
            let wanted = |i: &usize| holds[*i].iter().any(|k| keys.contains(k));
            let only = |i: &usize| wanted(i) && holds[*i].iter().all(|k| keys.contains(k)) && (whole || !rows[*i].stacked);
            let hit = (0..rows.len()).find(only);
            let next = hit.or_else(|| (0..rows.len()).find(|i| wanted(i) && rows[*i].stacked));
            unsure |= hit.is_none() && (0..rows.len()).any(|i| wanted(&i) && !rows[i].stacked);
            // Seen but out of reach: a shorter scroll, not to run past it.
            let mut by = i32::MAX;
            if let Some(i) = next {
                if tray::in_reach(&rows, i, height) {
                    // Only once the list stands still: a touch where the row was would hit another.
                    if rows != last {
                        last = rows;
                        self.io.sleep_ms(POLL_MS);
                        continue;
                    }
                    if hit.is_some() {
                        return Ok((rows[i].clone(), holds[i].clone()));
                    }
                    if reader_on() {
                        if pressed.iter().any(|r| r.reads_as(&rows[i])) {
                            return Err(unopened(&rows[i]));
                        }
                        pressed.push(rows[i].clone());
                        self.open_stack(&frame, &rows[i])?;
                        missing = None;
                        last.clear();
                        continue;
                    }
                    // A click opens a stack. One refused, as while the list still moves and always on
                    // iOS 26.5, becomes a touch once the row is seen to stand still again.
                    if refused == MAX_REFUSED {
                        return Err(format!("the stack of {} didn't open", called(rows[i].title.as_deref(), rows[i].text.as_deref())));
                    }
                    if refused > 0 {
                        self.touch(&frame, &rows[i])?;
                        refused += 1;
                    } else if self.act_row(&rows[i], "click").is_err() {
                        refused += 1;
                    }
                    self.io.sleep_ms(2 * POLL_MS);
                    last.clear();
                    continue;
                }
                back = rows[i].bounds.y < height / 10;
                by = if back { (height * 2 / 5 - rows[i].bounds.y) / 2 } else { height / 5 };
            }
            // A scroll is refused while a reader takes it: first the list gets the time to draw the row.
            if reader_on() && self.io.now_ms().saturating_sub(*missing.get_or_insert(self.io.now_ms())) < STEP_MS {
                if self.io.canceled() {
                    return Err("canceled".into());
                }
                last = rows;
                self.io.sleep_ms(2 * POLL_MS);
                continue;
            }
            // Once can be a scroll that did nothing.
            same = if !last.is_empty() && rows == last { same + 1 } else { 0 };
            // Down from the clock to the first row there is nothing more, and pulling there opens Search.
            let room = height / 4 - rows.first().map_or(height, |r| r.bounds.y);
            if same == 2 || (back && room < height / 20) {
                // One end reached: on to the other. One that came just before the list was opened may
                // have no row until it is opened again.
                if turns >= if unsure { 1 } else { 3 } {
                    break;
                }
                if turns == 1 {
                    self.close()?;
                    self.pull_down()?;
                    // Opened again, its stacks are closed.
                    pressed.clear();
                    missing = None;
                    (turns, same, back) = (2, 0, false);
                    last.clear();
                    continue;
                }
                (turns, same, back) = (turns + 1, 0, !back);
                last.clear();
                continue;
            }
            self.scroll(&frame, back, if back { by.min(room) } else { by })?;
            last = rows;
        }
        Err(if unsure {
            "another notification reads the same, and Notification Center doesn't show which is which: clear them all, or dismiss one by hand".into()
        } else {
            "the device lists the notification, but Notification Center shows no row for it".into()
        })
    }

    /// Dismisses the row that holds only `keys`, a stack too if `whole`, and answers when the device
    /// lists one of them no more. A row that moved before the swipe reached it is found again.
    fn dismiss_keys(&mut self, keys: &[String], whole: bool) -> Result<(), String> {
        let mut name = String::new();
        for _ in 0..SWIPES {
            let (row, held) = self.aim(keys, whole)?;
            if self.away(&row, &held)? {
                return Ok(());
            }
            name = called(row.title.as_deref(), row.text.as_deref());
            if reader_on() {
                return Err(format!("VoiceOver's `Clear` ran on {name}, but the device still lists it"));
            }
        }
        Err(format!("{name} was swiped away, but the device still lists it"))
    }

    /// Swipes the row that holds `keys` away; whether the device then lists one of them no more. A
    /// long swipe clears it, a shorter one draws out its Clear button, the last on the right, which
    /// slides shut again by itself. A row can hold fewer than `keys`: where a stack ends isn't always
    /// on the screen.
    fn away(&mut self, row: &TrayRow, keys: &[String]) -> Result<bool, String> {
        // In the row's own text: iOS may ask something under it.
        let (b, y) = (row.bounds, row.bounds.y + row.bounds.height / 3);
        let before = self.listed()?;
        let by_action = voiceover();
        if by_action {
            self.clear_row(row)?;
        } else {
            self.drag(TO_DISMISS, (b.x + b.width * 9 / 10, y), (b.x + b.width / 10, y))?;
        }
        let gone = |t: &mut Self| {
            let now = Cursor::of(&t.listed()?);
            if keys.iter().any(|k| !now.has(k)) {
                return Ok(true);
            }
            // Never a second swipe where the first may have hit another.
            match before.iter().find(|n| text(n, "key").is_some_and(|k| !now.has(k))) {
                Some(n) => {
                    Err(format!("another notification, {}, went while this one was dismissed", called(text(n, "title"), text(n, "text"))))
                }
                None => Ok(false),
            }
        };
        let done = self.until(STEP_MS, |t| {
            if gone(t)? {
                return Ok(Some(()));
            }
            if by_action {
                return Ok(None);
            }
            let frame = t.read()?;
            let clear = tray::drawn_out(&frame, row).last().map(|(window, n)| (*window, n.key.clone()));
            // Listed as before: the button is still this row's, no other that moved up.
            if let Some((window, key)) = clear
                && !gone(t)?
            {
                // Refused while the row still moves: pressed again on the next read.
                let _ = t.act(window, &key, "click", json!({}));
            }
            Ok(None)
        })?;
        Ok(done.is_some())
    }

    /// Dismisses every one `wanted` names that is there now, whole stacks at once where it can.
    fn clear_ios(&mut self, wanted: &Wanted) -> Result<Vec<Value>, String> {
        let all: Vec<Value> = wanted.pick(&self.listed()?, item).into_iter().cloned().collect();
        let mut left: Vec<String> = all.iter().filter_map(|n| text(n, "key").map(str::to_owned)).collect();
        while !left.is_empty() {
            let done = self.dismiss_keys(&left, true);
            done.map_err(|e| partly(e, all.len() - left.len(), "notifications"))?;
            // Its app may have taken others back meanwhile.
            let now = Cursor::of(&self.listed()?);
            left.retain(|k| now.has(k));
            self.io.sleep_ms(2 * POLL_MS);
        }
        Ok(all)
    }

    // ---- iOS by what it draws ----------------------------------------------------------------

    fn ios_drawn(&mut self, req: &Request) -> Result<Value, String> {
        let mut req = req.clone();
        self.app_name(&mut req.wanted)?;
        let req = &req;
        let was_locked = self.unlocked(req)?;
        let mut out = self.ios_rows(req)?;
        if was_locked {
            out["locked"] = json!(true);
        }
        Ok(out)
    }

    fn ios_rows(&mut self, req: &Request) -> Result<Value, String> {
        if req.action == Action::ClearAll {
            let cleared = self.inside(|t| t.clear_drawn(&req.wanted))?;
            return Ok(json!({"cleared": cleared.iter().map(TrayRow::to_json).collect::<Vec<_>>(), "kept": 0}));
        }
        let mut out = json!({});
        self.inside(|t| {
            let mut row = t.row_ios(req)?;
            out["notification"] = row.to_json();
            if req.action == Action::Find {
                return Ok(());
            }
            if row.stacked {
                row = t.unstack(&row)?;
            }
            let button = req.button.as_deref().or((req.action == Action::Reply).then_some(REPLY));
            match button {
                _ if req.action == Action::Dismiss => t.dismiss_ios(&row),
                None => t.tap_ios(&row),
                Some(b) => {
                    if let Some(said) = t.button_ios(&row, b, req.reply.is_some())? {
                        out["button"] = json!(said);
                    }
                    req.reply.as_deref().map_or(Ok(()), |reply| t.answer_ios(reply))
                }
            }
        })?;
        Ok(out)
    }

    /// The row asked for: waited for where the list opens, then looked for down it and in its stacks.
    fn row_ios(&mut self, req: &Request) -> Result<TrayRow, String> {
        let mut seen: Vec<TrayRow> = Vec::new();
        let hit = self.until(req.timeout_ms, |t| {
            seen = tray::tray_rows(&t.read()?);
            Ok(req.wanted.pick(&seen, TrayRow::item).first().map(|r| (*r).clone()))
        })?;
        self.waited_ms = self.io.now_ms().saturating_sub(self.start);
        if let Some(hit) = hit {
            if !reader_on() {
                return Ok(hit);
            }
            let moving = || format!("{} didn't stand still, so nothing was sent to it", called(hit.title.as_deref(), hit.text.as_deref()));
            return self.settled(req)?.ok_or_else(moving);
        }
        let mut page = seen.clone();
        let mut opened: Vec<TrayRow> = Vec::new();
        for _ in 0..MAX_MOVES {
            let stack = page.iter().find(|r| r.hides(&req.wanted) && !opened.iter().any(|o| o.reads_as(r)));
            if let Some(r) = stack.cloned() {
                self.act_row(&r, "click")?;
                opened.push(r);
                if reader_on() {
                    // No scroll follows that a reader wouldn't take: the stack's rows get the time to be drawn.
                    if let Some(hit) = self.settled(req)? {
                        return Ok(hit);
                    }
                } else {
                    self.io.sleep_ms(2 * POLL_MS);
                }
            } else {
                self.scroll_ios()?;
            }
            let next = tray::tray_rows(&self.read()?);
            if let Some(hit) = req.wanted.pick(&next, TrayRow::item).first().filter(|_| !reader_on()) {
                return Ok((*hit).clone());
            }
            if stack.is_none() && next.len() == page.len() && next.iter().zip(&page).all(|(a, b)| a.reads_as(b)) {
                break;
            }
            tray::append_page(&mut seen, next.clone());
            page = next;
        }
        let names: Vec<_> = seen.iter().take(crate::by_selector::SHOWN).map(|r| called(r.title.as_deref(), r.text.as_deref())).collect();
        Err(format!("no notification matches after {} ms; Notification Center shows {}", req.timeout_ms, list_or_none(&names)))
    }

    /// The row asked for once two reads in a row show the same rows: while a stack opens, a row's key can be another's a moment
    /// later. `None` when it doesn't show, or the list doesn't stand still.
    fn settled(&mut self, req: &Request) -> Result<Option<TrayRow>, String> {
        let mut last = None;
        self.until(STEP_MS, |t| {
            let rows = tray::tray_rows(&t.read()?);
            let still = last.as_ref() == Some(&rows);
            let hit = req.wanted.pick(&rows, TrayRow::item).first().map(|r| (*r).clone());
            last = Some(rows);
            Ok(hit.filter(|_| still))
        })
    }

    /// Presses the closed stack `row` of `frame` once, for a screen reader, and waits for it to open: a second press could open
    /// a notification.
    fn open_stack(&mut self, frame: &ObserveFrame, row: &TrayRow) -> Result<(), String> {
        let closed = |f: &ObserveFrame| tray::laid_rows(f).iter().filter(|r| r.stacked && r.reads_as(row)).count();
        let before = closed(frame);
        self.act_row(row, "click")?;
        self.until(STEP_MS, |t| Ok((closed(&t.read()?) < before).then_some(())))?.ok_or_else(|| unopened(row))
    }

    /// Opens the stack `row` tops: a tap on it opens the stack, not the notification.
    fn unstack(&mut self, row: &TrayRow) -> Result<TrayRow, String> {
        if let Err(e) = self.act_row(row, "click") {
            // The list was still being laid out when the row was read: the same row has another key now.
            // Any other failure was the reader's press, which may have opened the stack: a second would open the notification.
            if reader_on() && !e.starts_with(code::STALE) {
                return Err(e);
            }
            let frame = self.read()?;
            let again = tray::tray_rows(&frame).into_iter().find(|r| r.stacked && r.reads_as(row));
            let again = again.ok_or(e)?;
            self.touch(&frame, &again)?;
        }
        let alone = |r: &TrayRow| !r.stacked && r.title == row.title && r.text == row.text;
        let single = self.until(STEP_MS, |t| Ok(tray::tray_rows(&t.read()?).into_iter().find(alone)))?;
        single.ok_or_else(|| format!("the stack of {} didn't open", called(row.title.as_deref(), row.text.as_deref())))
    }

    /// Dismisses `row`, a stack whole, by the action VoiceOver's user picks for it: nothing is swiped.
    fn clear_row(&mut self, row: &TrayRow) -> Result<(), String> {
        let name = if row.stacked { "Clear All" } else { "Clear" };
        let answer = self.by_backend("act", Self::on_row(row, &format!("custom:{name}")))?;
        if answer["accepted"] == json!(true) {
            return Ok(());
        }
        let has: Vec<&str> = answer["custom_actions"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
        Err(coded(
            code::UNSUPPORTED,
            format!(
                "VoiceOver is on, where a dismissal is the notification's own `{name}` action, and {} didn't take it (its actions: {}): \
                 turn the reader off, or do it by hand",
                called(row.title.as_deref(), row.text.as_deref()),
                list_or_none(&has)
            ),
        ))
    }

    /// Puts VoiceOver's focus on the clock, and says whether there was one to put it on. A double tap is for the element
    /// with the focus, and only where that one takes none for what is under the finger: the Open button that a
    /// press draws out beside a row is no element of VoiceOver's (iOS 27.2).
    fn step_aside(&mut self) -> Result<bool, String> {
        let Some(at) = tray::clock(&self.read()?).map(center) else { return Ok(false) };
        self.by_backend("tap", json!({"x": at.0, "y": at.1}))?;
        self.io.sleep_ms(AIDE_MS);
        Ok(true)
    }

    /// VoiceOver's double tap at `at`, the Open button that a press drew out, with the focus on the clock ([`Tray::step_aside`]).
    fn double_tap(&mut self, at: (i32, i32)) -> Result<(), String> {
        for _ in 0..2 {
            self.by_backend("tap", json!({"x": at.0, "y": at.1, "hold_ms": TAP_MS}))?;
        }
        Ok(())
    }

    /// Opens the notification. iOS 27 answers a tap with an Open button beside the row, which slides
    /// shut again by itself: then the row is tapped once more.
    fn tap_ios(&mut self, row: &TrayRow) -> Result<(), String> {
        let aside = voiceover() && self.step_aside()?;
        self.act_row(row, "click")?;
        let mut tapped = self.io.now_ms();
        // With a reader on, the row and the Open button are each pressed once.
        let (once, mut opened) = (reader_on(), false);
        if aside {
            // The button slides out first. It is there for three seconds and a read can take one, so the read that finds it is
            // the one it is tapped by; only one that came later is read until it stands still.
            self.io.sleep_ms(AIDE_MS);
        }
        let mut before: Option<Option<(i32, i32)>> = None;
        let done = self.until(SETTLE_MS, |t| {
            let frame = t.read()?;
            if ios_cover_sheet::detect(&frame).is_none() {
                return Ok(Some(()));
            }
            let open = tray::drawn_out(&frame, row).first().and_then(|(w, n)| Some((*w, n.key.clone(), n.bounds?)));
            let open = open.filter(|_| !(once && opened));
            let at = open.as_ref().map(|(.., b)| center(*b));
            let slides = aside && before.replace(at).is_some_and(|was| was != at);
            let open = open.filter(|_| !slides);
            let due = !once && t.io.now_ms().saturating_sub(tapped) >= STEP_MS;
            if open.is_some() || (due && stands(&frame, row)) {
                if let Some((_, _, b)) = open.as_ref().filter(|_| aside) {
                    t.double_tap(center(*b))?;
                    opened = true;
                } else if let Some((window, key, b)) = open {
                    // By its place, which is quicker than by its key: it is there for a second or two,
                    // and once it has slid shut the same row is under the touch.
                    t.tap_node(&frame, window, &key, center(b))?;
                    opened = true;
                } else {
                    // Refused when it moved since the read.
                    let _ = t.act_row(row, "click");
                }
                tapped = t.io.now_ms();
                t.io.sleep_ms(2 * POLL_MS);
            }
            Ok(None)
        })?;
        done.ok_or_else(|| format!("{} was tapped, but Notification Center is still up", called(row.title.as_deref(), row.text.as_deref())))
    }

    /// Opens the row and presses the button that says `label`; answers its own label, or `None` where
    /// a reply's field opened by itself: iOS shows no button for a notification's only action when it
    /// takes text.
    fn button_ios(&mut self, row: &TrayRow, label: &str, replying: bool) -> Result<Option<String>, String> {
        let mut shown = Vec::new();
        self.act_row(row, "long_click")?;
        let mut hit = self.opened_ios(row, label, replying, &mut shown)?;
        // iOS 27 takes a hold in Notification Center for a tap, or for nothing: there a short swipe
        // draws out a View button, which opens the notification.
        if hit.is_none() && shown.is_empty() && self.view_ios(row)? {
            hit = self.opened_ios(row, label, replying, &mut shown)?;
        }
        match hit.ok_or_else(|| format!("the notification has no button `{label}`; it shows {}", list_or_none(&shown)))? {
            Opened::Field => Ok(None),
            Opened::Button(window, key, said) => {
                self.act(window, &key, "click", json!({}))?;
                Ok(Some(said.unwrap_or_else(|| label.to_owned())))
            }
        }
    }

    /// What of an opened notification answers `label`, once it shows; `shown` has its buttons. Gives
    /// up early on a row that a tap would have drawn aside.
    fn opened_ios(&mut self, row: &TrayRow, label: &str, replying: bool, shown: &mut Vec<String>) -> Result<Option<Opened>, String> {
        let found = self.until(STEP_MS, |t| {
            let frame = t.read()?;
            let buttons = tray::own_buttons(&frame);
            if let Some((w, n)) = buttons.iter().find(|(_, n)| tray::reads(n, label)) {
                return Ok(Some(Some(Opened::Button(*w, n.key.clone(), n.label.clone()))));
            }
            if replying && tray::reply_field(&frame).is_some() {
                return Ok(Some(Some(Opened::Field)));
            }
            *shown = buttons.iter().filter_map(|(_, n)| n.label.clone()).collect();
            Ok((shown.is_empty() && tray::drawn_out(&frame, row).iter().any(|(_, n)| tray::reads(n, "Open"))).then_some(None))
        })?;
        Ok(found.flatten())
    }

    /// Swipes the row a little aside and presses View; false where it has none.
    fn view_ios(&mut self, row: &TrayRow) -> Result<bool, String> {
        let (b, y) = (row.bounds, row.bounds.y + row.bounds.height / 2);
        for _ in 0..2 {
            self.drag(TO_VIEW, (b.x + b.width * 8 / 10, y), (b.x + b.width / 2, y))?;
            let pressed = self.until(STEP_MS, |t| {
                let frame = t.read()?;
                let view = tray::drawn_out(&frame, row).into_iter().find(|(_, n)| tray::reads(n, "View")).map(|(w, n)| (w, n.key.clone()));
                // Refused while the row still moves: pressed again on the next read.
                Ok(view.and_then(|(w, key)| t.act(w, &key, "click", json!({})).ok()).map(|_| ()))
            })?;
            if pressed.is_some() {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Types `reply` beside the Send button and presses it.
    fn answer_ios(&mut self, reply: &str) -> Result<(), String> {
        let field = self.until(STEP_MS, |t| Ok(tray::reply_field(&t.read()?).map(|(w, field, _)| (w, field.key.clone()))))?;
        let (window, key) = field.ok_or("the button opened no field to reply in")?;
        self.act(window, &key, "set_text", json!({"text": reply}))?;
        // The keyboard may leave once the text is in, and the field moves down with it. Its window
        // stays, unseen, over the button: a press by the button's key is refused as covered.
        let mut last = None;
        let at = self.until(STEP_MS, |t| {
            let frame = t.read()?;
            let send = tray::reply_field(&frame).and_then(|(w, _, send)| Some((w, send.key.clone(), send.bounds?)));
            let at = send.as_ref().map(|(.., b)| *b);
            let still = at.is_some() && at == last;
            last = at;
            Ok(send.filter(|_| still).map(|send| (frame, send)))
        })?;
        let (frame, (window, key, b)) = at.ok_or("the reply is typed, but there is no Send button: nothing was sent")?;
        self.tap_node(&frame, window, &key, center(b)).map_err(|e| format!("{e} (the reply is typed in its field)"))?;
        self.until(STEP_MS, |t| Ok(tray::reply_field(&t.read()?).is_none().then_some(())))?
            .ok_or_else(|| "Send was pressed, but the reply is still in its field".to_owned())
    }

    /// Swipes a row (or a whole stack) away: a long swipe clears it, a shorter one draws out its
    /// Clear button, the last on the right.
    fn dismiss_ios(&mut self, row: &TrayRow) -> Result<(), String> {
        let alike = |f: &ObserveFrame| tray::tray_rows(f).iter().filter(|r| r.reads_as(row)).count();
        let before = alike(&self.read()?);
        let (b, y) = (row.bounds, row.bounds.y + row.bounds.height / 2);
        let mut pressed = voiceover();
        if pressed {
            self.clear_row(row)?;
        } else {
            self.drag(TO_DISMISS, (b.x + b.width * 9 / 10, y), (b.x + b.width / 10, y))?;
        }
        let gone = self.until(STEP_MS, |t| {
            let frame = t.read()?;
            if alike(&frame) < before {
                return Ok(Some(()));
            }
            if let Some((window, n)) = tray::drawn_out(&frame, row).last().filter(|_| !pressed) {
                // Refused while the row still moves: pressed again on the next read.
                pressed = t.act(*window, &n.key, "click", json!({})).is_ok();
            }
            Ok(None)
        })?;
        gone.ok_or_else(|| {
            format!("{} was dismissed, but Notification Center still shows it", called(row.title.as_deref(), row.text.as_deref()))
        })
    }

    fn clear_drawn(&mut self, wanted: &Wanted) -> Result<Vec<TrayRow>, String> {
        let mut cleared: Vec<TrayRow> = Vec::new();
        let mut last = None;
        for _ in 0..MAX_CLEARED + MAX_MOVES {
            let page = tray::tray_rows(&self.read()?);
            let hit = wanted.pick(&page, TrayRow::item).first().map(|r| (*r).clone());
            // A stack may hold others than the one its top reads as.
            let shut = page.iter().find(|r| r.hides(wanted));
            if let Some(stack) = shut {
                self.unstack(stack)?;
            } else if let Some(row) = hit {
                match self.dismiss_ios(&row) {
                    // Another row has its key by now, and nothing was sent: it is looked for again.
                    Err(e) if reader_on() && e.starts_with(code::STALE) => {}
                    done => {
                        done.map_err(|e| partly(e, cleared.len(), "rows"))?;
                        cleared.push(row);
                    }
                }
                self.io.sleep_ms(2 * POLL_MS);
            } else if last.as_ref() == Some(&page) {
                return Ok(cleared);
            } else {
                last = Some(page);
                self.scroll_ios()?;
            }
        }
        Err(partly("there were more than one call clears".into(), cleared.len(), "rows"))
    }
}

/// Whether a screen reader takes the touches, or may: then nothing is pressed twice.
fn reader_on() -> bool {
    reader_press::last() != Takes::No
}

/// Whether VoiceOver takes them for sure, so that its own ways may be used.
fn voiceover() -> bool {
    reader_press::last() == Takes::Yes
}

/// A stack still closed after a screen reader's press.
fn unopened(row: &TrayRow) -> String {
    let stack = called(row.title.as_deref(), row.text.as_deref());
    format!("a screen reader is on, so the stack of {stack} was pressed once, and it isn't open")
}

fn center(b: Bounds) -> (i32, i32) {
    (b.x + b.width / 2, b.y + b.height / 2)
}

fn partly(e: String, cleared: usize, what: &str) -> String {
    if cleared == 0 { e } else { format!("{e} ({cleared} {what} had been cleared before it)") }
}

fn list_or_none<S: AsRef<str>>(names: &[S]) -> String {
    if names.is_empty() { "none".into() } else { names.iter().map(AsRef::as_ref).collect::<Vec<_>>().join(", ") }
}

fn find(frame: &ObserveFrame, is: impl Fn(&Node) -> bool) -> Option<(i64, &Node)> {
    frame.windows.iter().find_map(|w| w.root.iter().flat_map(Node::walk).find(|n| is(n)).map(|n| (w.id, n)))
}

fn node<'a>(frame: &'a ObserveFrame, window: i64, key: &str) -> Result<&'a Node, String> {
    let root = frame.windows.iter().find(|w| w.id == window).and_then(|w| w.root.as_ref());
    root.into_iter().flat_map(Node::walk).find(|n| n.key == key).ok_or_else(|| "the notification's row is gone".to_owned())
}

#[cfg(test)]
#[path = "notification_tests.rs"]
mod tests;
