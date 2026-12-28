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
//! - iOS has no list but Notification Center itself, opened with simee's input and read by
//!   `observe`. `simctl` has neither, so there is no stock path.

use serde_json::{Map, Value, json};
use sim_core::a11y::wire::{Node, ObserveFrame};
use sim_core::ios_cover_sheet::{self, CoverSheet};
use sim_core::notification_feed::Cursor;
use sim_core::notification_tray::{self as tray, Item, TrayRow, Wanted};
use sim_core::platform::Platform;

use crate::by_selector::{Io, parsed};
use crate::params::{app_param, opt_bool, opt_u64, str_param};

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
/// How many times a tray is scrolled, or a group in it opened, for one row.
const MAX_MOVES: usize = 20;
/// How many times iOS is asked for Notification Center: a banner, which stays about 5 s, takes the
/// swipe for itself.
const OPENS: usize = 4;
/// The most rows one iOS `clear_all` swipes away.
const MAX_CLEARED: usize = 100;
const REPLY: &str = "Reply";
/// The most characters of a style's text an error names.
const MAX_NAMED: usize = 80;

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
    /// `app` is the call's `bundle_id`: on iOS, its name once the device says it.
    wanted: Wanted,
    button: Option<String>,
    reply: Option<String>,
    /// What `wait` counts as there already; without one, what is there when it starts.
    cursor: Option<Cursor>,
    /// `wait` is for none to arrive.
    absent: bool,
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
        let timeout_ms = opt_u64(p, "timeout_ms").unwrap_or(TIMEOUT_MS);
        let most = if action == Action::Wait { MAX_WAIT_MS } else { MAX_TIMEOUT_MS };
        if timeout_ms > most {
            return Err(format!("`timeout_ms` is at most {most} for {}", action.name()));
        }
        Ok(Request { action, wanted, button, reply, cursor, absent: absent == Some(true), timeout_ms })
    }
}

/// Runs a `notification` call.
pub(crate) fn run(io: &mut dyn Io, platform: Platform, p: &Value, req: &Request) -> Result<Value, String> {
    let mut req = req.clone();
    let mut t = Tray::new(io, platform, p);
    let done = match platform {
        Platform::Android => t.android(&req),
        Platform::Ios => {
            if req.action == Action::Wait {
                return Err(
                    "`wait` is Android's for now (#5630): iOS lists no notifications, and Notification Center covers the app while it is read; \
                     `find` waits for one that is shown there"
                        .into(),
                );
            }
            if req.wanted.key.is_some() {
                return Err("`key` is Android's: iOS names no notification; give `bundle_id`, `title`, `text` or `contains`".into());
            }
            t.app_name(&mut req.wanted)?;
            t.ios(&req)
        }
    };
    let mut out = done?;
    out["action"] = json!(req.action.name());
    out["waited_ms"] = json!(t.waited_ms);
    Ok(t.answer(out))
}

/// `notifications` on iOS: every row of Notification Center, top to bottom.
pub(crate) fn list_ios(io: &mut dyn Io, p: &Value) -> Result<Value, String> {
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
            t.scroll_ios()?;
        }
        Ok(all)
    })?;
    let rows: Vec<Value> = wanted.pick(&rows, TrayRow::item).into_iter().map(TrayRow::to_json).collect();
    Ok(t.answer(json!({"count": rows.len(), "notifications": rows})))
}

fn text<'a>(n: &'a Value, field: &str) -> Option<&'a str> {
    n.get(field).and_then(Value::as_str)
}

fn item(n: &Value) -> Item<'_> {
    let mut drawn: Vec<&str> = ["big_text", "conversation_title"].into_iter().filter_map(|k| text(n, k)).collect();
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
        Tray { io, platform, base, backend, start, waited_ms: 0, path: Map::new(), stock: false, warning: None }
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
        let raw = self.io.observe()?;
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
        let answer = self.by_backend("act", json!({"window": window, "key": key, "action": action, "args": args}))?;
        if answer.get("accepted") == Some(&json!(false)) {
            return Err(format!("the notification didn't accept `{action}`"));
        }
        Ok(())
    }

    /// Clicks a node, or taps where it is when it takes no click of its own.
    fn press(&mut self, frame: &ObserveFrame, window: i64, n: &Node) -> Result<(), String> {
        if tray::offers(n, "click") {
            return self.act(window, &n.key, "click", json!({}));
        }
        let at = sim_core::a11y::android_press::press_point(frame, window, &n.key).map_err(|e| e.reason())?;
        self.by_backend("tap", json!({"x": at.0, "y": at.1})).map(drop)
    }

    /// Drags from one point to another, slowly enough that a list doesn't fly.
    fn drag(&mut self, from: (i32, i32), to: (i32, i32)) -> Result<(), String> {
        self.by_backend("swipe", json!({"x1": from.0, "y1": from.1, "x2": to.0, "y2": to.1, "duration_ms": 300})).map(drop)
    }

    // ---- The tray ----------------------------------------------------------------------------

    fn open(&mut self) -> Result<bool, String> {
        let frame = self.read()?;
        Ok(match self.platform {
            Platform::Android => tray::shade_open(&frame),
            Platform::Ios => match ios_cover_sheet::detect(&frame) {
                Some(CoverSheet::LockScreen) => {
                    return Err("the device is locked, and a locked one has no Notification Center: wake_and_unlock first".into());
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
        let mut opened = None;
        for _ in 0..if self.platform == Platform::Ios { OPENS } else { 1 } {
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
        opened.ok_or("the notifications were asked for, but the screen doesn't show them")?;
        let done = work(self);
        if let Err(e) = self.close() {
            self.warning = Some(format!("the notifications are still open: {e}"));
        }
        done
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

    // ---- Android -----------------------------------------------------------------------------

    fn listed(&mut self) -> Result<Vec<Value>, String> {
        let answer = self.by_backend("notifications", json!({}))?;
        self.note_path(&answer);
        Ok(answer["notifications"].as_array().cloned().unwrap_or_default())
    }

    fn android(&mut self, req: &Request) -> Result<Value, String> {
        match req.action {
            Action::ClearAll => return self.clear_android(&req.wanted),
            Action::Wait => return self.wait_android(req),
            _ => {}
        }
        let mut seen = Vec::new();
        // A group's header repeats its notifications.
        let real = |n: &&Value| n["group_summary"] != json!(true) || req.wanted.key.is_some();
        let hit = self.until(req.timeout_ms, |t| {
            seen = t.listed()?;
            Ok(req.wanted.pick(&seen, item).into_iter().find(real).cloned())
        })?;
        self.waited_ms = self.io.now_ms().saturating_sub(self.start);
        let hit = hit.ok_or_else(|| {
            let names: Vec<_> = seen.iter().take(crate::by_selector::SHOWN).map(name).collect();
            format!("no notification matches after {} ms; the device lists {}", req.timeout_ms, list_or_none(&names))
        })?;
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
                    Some(b) => t.by_backend("tap", json!({"x": b.x + b.width / 2, "y": b.y + b.height / 2})).map(drop),
                    None => t.press(&frame, window, n),
                }
            }
        })?;
        Ok(out)
    }

    /// `wait` (#5630): the first match posted after the cursor, or with `absent` that none is until
    /// the time is up. One posted again counts as an arrival: a chat's next message has its key.
    fn wait_android(&mut self, req: &Request) -> Result<Value, String> {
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
            self.drag((b.x + b.width / 10, y), (b.x + b.width * 9 / 10, y))?;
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
        let screen = frame.displays.first().ok_or("the screen has no size")?;
        let x = screen.width / 2;
        self.drag((x, screen.height * 3 / 4), (x, screen.height * 2 / 5))?;
        self.io.sleep_ms(2 * POLL_MS);
        Ok(())
    }

    fn ios(&mut self, req: &Request) -> Result<Value, String> {
        if req.action == Action::ClearAll {
            let cleared = self.inside(|t| t.clear_ios(&req.wanted))?;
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
            return Ok(hit);
        }
        let mut page = seen.clone();
        let mut opened: Vec<TrayRow> = Vec::new();
        for _ in 0..MAX_MOVES {
            let stack = page.iter().find(|r| r.hides(&req.wanted) && !opened.iter().any(|o| o.reads_as(r)));
            if let Some(r) = stack.cloned() {
                self.act(r.window, &r.key, "click", json!({}))?;
                self.io.sleep_ms(2 * POLL_MS);
                opened.push(r);
            } else {
                self.scroll_ios()?;
            }
            let next = tray::tray_rows(&self.read()?);
            if let Some(hit) = req.wanted.pick(&next, TrayRow::item).first() {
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

    /// Opens the stack `row` tops: a tap on it opens the stack, not the notification.
    fn unstack(&mut self, row: &TrayRow) -> Result<TrayRow, String> {
        if let Err(e) = self.act(row.window, &row.key, "click", json!({})) {
            // The list was still being laid out when the row was read: the same row has another key now.
            let again = tray::tray_rows(&self.read()?).into_iter().find(|r| r.stacked && r.reads_as(row));
            let again = again.ok_or(e)?;
            self.act(again.window, &again.key, "click", json!({}))?;
        }
        let alone = |r: &TrayRow| !r.stacked && r.title == row.title && r.text == row.text;
        let single = self.until(STEP_MS, |t| Ok(tray::tray_rows(&t.read()?).into_iter().find(alone)))?;
        single.ok_or_else(|| format!("the stack of {} didn't open", called(row.title.as_deref(), row.text.as_deref())))
    }

    /// Opens the notification. iOS 27 answers the first tap with an Open button beside the row.
    fn tap_ios(&mut self, row: &TrayRow) -> Result<(), String> {
        self.act(row.window, &row.key, "click", json!({}))?;
        for _ in 0..2 {
            let next = self.until(STEP_MS, |t| {
                let frame = t.read()?;
                if ios_cover_sheet::detect(&frame).is_none() {
                    return Ok(Some(None));
                }
                Ok(tray::drawn_out(&frame, row).first().map(|(w, n)| Some((*w, n.key.clone()))))
            })?;
            match next {
                Some(None) => return Ok(()),
                Some(Some((window, key))) => self.act(window, &key, "click", json!({}))?,
                None => break,
            }
            self.io.sleep_ms(2 * POLL_MS);
        }
        Err(format!("{} was tapped, but Notification Center is still up", called(row.title.as_deref(), row.text.as_deref())))
    }

    /// Opens the row and presses the button that says `label`; answers its own label, or `None` where
    /// a reply's field opened by itself: iOS shows no button for a notification's only action when it
    /// takes text.
    fn button_ios(&mut self, row: &TrayRow, label: &str, replying: bool) -> Result<Option<String>, String> {
        let mut shown = Vec::new();
        self.act(row.window, &row.key, "long_click", json!({}))?;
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
            self.drag((b.x + b.width * 8 / 10, y), (b.x + b.width / 2, y))?;
            let pressed = self.until(STEP_MS, |t| {
                let frame = t.read()?;
                let view = tray::drawn_out(&frame, row).into_iter().find(|(_, n)| tray::reads(n, "View")).map(|(w, n)| (w, n.key.clone()));
                // Refused while the row still moves: pressed again on the next read.
                Ok(view.filter(|(w, key)| t.act(*w, key, "click", json!({})).is_ok()).map(drop))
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
            let at = tray::reply_field(&t.read()?).and_then(|(_, _, send)| send.bounds);
            let still = at.is_some() && at == last;
            last = at;
            Ok(at.filter(|_| still))
        })?;
        let b = at.ok_or("the reply is typed, but there is no Send button: nothing was sent")?;
        self.by_backend("tap", json!({"x": b.x + b.width / 2, "y": b.y + b.height / 2}))?;
        self.until(STEP_MS, |t| Ok(tray::reply_field(&t.read()?).is_none().then_some(())))?
            .ok_or_else(|| "Send was pressed, but the reply is still in its field".to_owned())
    }

    /// Swipes a row (or a whole stack) away: a long swipe clears it, a shorter one draws out its
    /// Clear button, the last on the right.
    fn dismiss_ios(&mut self, row: &TrayRow) -> Result<(), String> {
        let alike = |f: &ObserveFrame| tray::tray_rows(f).iter().filter(|r| r.reads_as(row)).count();
        let before = alike(&self.read()?);
        let (b, y) = (row.bounds, row.bounds.y + row.bounds.height / 2);
        self.drag((b.x + b.width * 9 / 10, y), (b.x + b.width / 10, y))?;
        let mut pressed = false;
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
            format!("{} was swiped away, but Notification Center still shows it", called(row.title.as_deref(), row.text.as_deref()))
        })
    }

    fn clear_ios(&mut self, wanted: &Wanted) -> Result<Vec<TrayRow>, String> {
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
                self.dismiss_ios(&row).map_err(|e| partly(e, cleared.len(), "rows"))?;
                cleared.push(row);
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
