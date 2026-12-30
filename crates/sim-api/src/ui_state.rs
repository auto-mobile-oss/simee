//! `set_ui_state` (#4776): a form's fields, switches and pickers with the values they should have.
//! What already has its value is left alone; what is changed is read back.
//!
//! AutoMobile's `setUIState`, with its rules: the fields on screen go first, top to bottom; the rest
//! are scrolled to; the first field that can't be set ends the call, and those after it are
//! `not_attempted`. How a field is set depends on what its selector finds:
//!
//! - **`selected`** on a switch, checkbox or radio button: `tap`'s `ensure_checked`.
//! - **`value`** on a text field: `act`'s `set_text`, then a read of what it holds. A secure field
//!   shows bullets, so it is typed every time and its `verified` is null.
//! - **`value`** on a chip that opens a text field where it stands (the hour and minute of Material's
//!   time picker): it is tapped, and the field that opens is typed into.
//! - **`value`** on an iOS picker wheel: one row at a time, until the wheel names the value.
//! - **`value`** on anything else that takes a tap (a spinner, a menu): it is opened, and the choice
//!   with exactly that text is tapped.
//!
//! With a screen reader on, each of those taps is the reader's own press, sent once (`reader_press`, #6161); a field that
//! would have to be scrolled to is refused, since the reader takes the swipe.
//!
//! A selector may name a field by the caption before it, as people do: a filled Android field no
//! longer shows its hint, so the caption is what still names it on the next call.

use serde_json::{Map, Value, json};
use sim_android::ui::NOT_SENT;
use sim_core::a11y::Role;
use sim_core::a11y::wire::{Node, ObserveFrame};
use sim_core::platform::Platform;
use sim_core::selector::scroll_search::{Direction, Limits};
use sim_core::selector::{Query, Resolved};

use crate::by_selector::{Goal, Io, Target, ensure_checked, parsed, pick, scroll_to};
use crate::observe::code;
use crate::params::{opt_u64, str_param};
use crate::reader_press::{self, Press};

/// AutoMobile's result deadline.
const TIMEOUT_MS: u64 = 45_000;
const MAX_TIMEOUT_MS: u64 = 120_000;
const MAX_FIELDS: usize = 50;
/// AutoMobile's search budget for a field that isn't on screen.
const SEARCH_MS: u64 = 20_000;
/// How long a changed field has to show its value.
const SHOW_MS: u64 = 1_500;
/// How long an opened picker has to list its choices before they are scrolled for.
const OPEN_MS: u64 = 2_000;
/// How long a picker may take to open or close: until then a choice seen may still be moving.
const SETTLE_MS: u64 = 300;
const POLL_MS: u64 = 100;
/// A read that took this long needs no second one to say the screen is still.
const SLOW_READ_MS: u64 = 1_000;
/// What a search says when a screen reader takes its swipes.
const NO_SCROLL: &str = "scroll the element onto the screen first (`screen_reader_nav`), or turn the reader off";
/// The rows a wheel is turned one way at most.
const MAX_ROWS: u32 = 200;

/// What a field should be.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Want {
    Value(String),
    Selected(bool),
}

#[derive(Clone, Debug)]
struct Field {
    /// As the call gave it, for the answer.
    selector: Value,
    target: Target,
    want: Want,
}

/// A `set_ui_state` call, read; nothing touches the device.
#[derive(Clone, Debug)]
pub(crate) struct Request {
    fields: Vec<Field>,
    direction: Direction,
    timeout_ms: u64,
}

impl Request {
    pub(crate) fn parse(p: &Value) -> Result<Request, String> {
        let list = p.get("fields").and_then(Value::as_array).filter(|l| !l.is_empty());
        let list = list.ok_or("missing `fields`: a list of {selector, value} or {selector, selected}")?;
        if list.len() > MAX_FIELDS {
            return Err(format!("`fields` holds at most {MAX_FIELDS}"));
        }
        let fields = list.iter().enumerate().map(|(i, f)| Field::parse(f).map_err(|e| format!("`fields[{i}]`: {e}")));
        let fields = fields.collect::<Result<_, _>>()?;
        let direction = match str_param(p, "direction") {
            None | Some("down") => Direction::Down,
            Some("up") => Direction::Up,
            Some(other) => return Err(format!("`direction` is up or down, not `{other}`")),
        };
        let timeout_ms = opt_u64(p, "timeout_ms").unwrap_or(TIMEOUT_MS);
        if timeout_ms > MAX_TIMEOUT_MS {
            return Err(format!("`timeout_ms` is at most {MAX_TIMEOUT_MS}"));
        }
        Ok(Request { fields, direction, timeout_ms })
    }
}

impl Field {
    fn parse(f: &Value) -> Result<Field, String> {
        let o = f.as_object().ok_or("it is an object: {selector, value} or {selector, selected}")?;
        if let Some(k) = o.keys().find(|k| !matches!(k.as_str(), "selector" | "value" | "selected")) {
            return Err(format!("it takes no `{k}` (selector, value, selected)"));
        }
        let target = Target::of("selector", f)?.ok_or("missing `selector`, the field to set")?;
        let given = |k: &str| o.get(k).filter(|v| !v.is_null());
        let want = match (given("value"), given("selected")) {
            (Some(Value::String(v)), None) => Want::Value(v.clone()),
            (Some(_), None) => return Err("`value` is text".into()),
            (None, Some(Value::Bool(on))) => Want::Selected(*on),
            (None, Some(_)) => return Err("`selected` must be true or false".into()),
            _ => return Err("give `value` (a text field or a picker) or `selected` (a switch, checkbox or radio button)".into()),
        };
        Ok(Field { selector: o["selector"].clone(), target, want })
    }

    fn goal(&self) -> Goal {
        if matches!(self.want, Want::Value(_)) { Goal::Field } else { Goal::Tap }
    }
}

// ---- What a selector names -------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Text,
    Switch,
    Wheel,
    Menu,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Kind::Text => "text",
            Kind::Switch => "switch",
            Kind::Wheel => "wheel",
            Kind::Menu => "menu",
        }
    }
}

/// A read of the screen.
struct Screen {
    frame: ObserveFrame,
    /// The top of an iOS keyboard's keys: its window is the whole screen.
    keys: Option<i64>,
}

impl std::ops::Deref for Screen {
    type Target = ObserveFrame;

    fn deref(&self) -> &ObserveFrame {
        &self.frame
    }
}

/// A field found in a read: the node to act on, and where a tap on it lands.
#[derive(Clone, Copy, Debug)]
struct Spot<'a> {
    node: &'a Node,
    window: i64,
    kind: Kind,
    point: (i64, i64),
}

fn class(n: &Node) -> &str {
    n.native.get("class").and_then(Value::as_str).unwrap_or_default()
}

fn flag(n: &Node, name: &str) -> bool {
    n.native.get("flags").and_then(Value::as_array).is_some_and(|f| f.iter().any(|f| f == name))
}

fn clickable(n: &Node) -> bool {
    n.actions.iter().any(|a| a == "click")
}

/// What `n` itself is, by role; `None` for a node that is no field, or only a button.
fn itself(n: &Node) -> Option<Kind> {
    // XCTest's element type of a picker's column.
    const PICKER_WHEEL: i64 = 39;
    if n.role == Role::TextField {
        Some(Kind::Text)
    } else if n.native.get("automation_type").and_then(Value::as_i64) == Some(PICKER_WHEEL) {
        Some(Kind::Wheel)
    } else if class(n).ends_with("Spinner") {
        Some(Kind::Menu)
    } else {
        None
    }
}

/// Whether `n` is checkable and may still take text: focusable, and none of Android's own switches,
/// checkboxes or radio buttons. AutoMobile's rule (`FieldTypeDetector.acceptsTextIntent`).
fn text_chip(n: &Node) -> bool {
    const TOGGLES: [&str; 5] = ["Switch", "SwitchCompat", "SwitchMaterial", "ToggleButton", "CompoundButton"];
    let class = class(n);
    n.checked.is_some()
        && flag(n, "focusable")
        && !matches!(n.role, Role::Switch | Role::Checkbox | Role::Radio)
        && !TOGGLES.iter().any(|t| class.ends_with(t))
        && !["CheckBox", "RadioButton"].iter().any(|t| class.contains(t))
}

/// The field a value goes to, from what the selector found: that node, the one field it holds, the
/// button it is, or the field its caption stands before.
fn field_of<'a>(frame: &'a ObserveFrame, found: &Resolved<'a>) -> Result<(&'a Node, Kind), String> {
    for n in [found.matched, found.node] {
        if let Some(kind) = itself(n) {
            return Ok((n, kind));
        }
    }
    let inside: Vec<_> = found.node.walk().into_iter().filter_map(|n| itself(n).map(|k| (n, k))).collect();
    match inside.as_slice() {
        [one] => return Ok(*one),
        [] => {}
        several => return Err(format!("it holds {} fields: name one of them", several.len())),
    }
    if clickable(found.node) {
        return Ok((found.node, Kind::Menu));
    }
    // A caption: the next thing on screen that says something is its field, or it is no caption.
    let root = frame.windows.iter().find(|w| w.id == found.window).and_then(|w| w.root.as_ref());
    let after = root.into_iter().flat_map(Node::walk).skip_while(|n| n.key != found.matched.key).skip(1);
    let says = |n: &&Node| itself(n).is_some() || n.label.as_deref().is_some_and(|l| !l.trim().is_empty()) || clickable(n);
    after
        .into_iter()
        .find(says)
        .and_then(|n| itself(n).map(|k| (n, k)))
        .ok_or_else(|| "it is not a text field or a picker, and stands before none".to_owned())
}

/// Where a tap on `n` lands, when it is on screen and clear of the keyboard and other windows.
fn point_on(frame: &Screen, window: i64, n: &Node) -> Option<(i64, i64)> {
    let point = sim_core::selector::press_point(frame, window, &n.key).ok()?;
    let keys = frame.platform != "android" && frame.keys.is_some_and(|top| point.1 >= top);
    (!keys).then_some(point)
}

/// Where `field` is in `frame`: `Ok(None)` when it isn't on screen, an error when it never can be set.
fn spot<'a>(frame: &'a Screen, field: &Field) -> Result<Option<Spot<'a>>, String> {
    use sim_core::selector::Error;
    let found = match pick(frame, &field.target.query, field.goal()) {
        Ok(found) => found,
        Err(e @ (Error::Invalid(_) | Error::Ambiguous { .. })) => return Err(e.to_string()),
        Err(_) => return Ok(None),
    };
    let (node, kind) = match field.want {
        Want::Selected(_) => (found.node, Kind::Switch),
        Want::Value(_) => field_of(frame, &found)?,
    };
    Ok(point_on(frame, found.window, node).map(|point| Spot { node, window: found.window, kind, point }))
}

// ---- What a field holds ----------------------------------------------------------------------

fn secure(n: &Node) -> bool {
    flag(n, "password")
}

/// A text field's own text: a hint shown in an empty one is not it.
fn text_in(n: &Node) -> &str {
    if flag(n, "showing_hint") { "" } else { n.value.as_deref().unwrap_or_default() }
}

/// Whether a menu that is closed shows `want` as its choice: its value, or a text in it.
fn shows_choice(n: &Node, want: &str) -> bool {
    let texts = |n: &Node| [n.value.clone(), n.label.clone()];
    n.value.as_deref() == Some(want) || n.walk().into_iter().skip(1).any(|c| texts(c).iter().flatten().any(|t| t == want))
}

/// How a field's text answers the value that was typed into it: `Some(true)` when the app only
/// formatted it (a phone number, grouped digits), AutoMobile's `normalized`.
fn matches(want: &str, holds: &str) -> Option<bool> {
    if want == holds {
        return Some(false);
    }
    let plain = unformatted(want);
    (!plain.is_empty() && plain == unformatted(holds)).then_some(true)
}

/// `s` without the formatting that can't change what it means, AutoMobile's rule (its
/// `formattedTextMatch.ts`): spaces, the commas between thousands, and the parentheses and dashes of a
/// phone number. A sign, a decimal point, letter case and any other punctuation stay: `15` is not `1.5`.
fn unformatted(s: &str) -> String {
    let phone = phone_like(s);
    let kept: Vec<char> = s.chars().filter(|c| !c.is_whitespace() && !(phone && (matches!(c, '(' | ')') || dash(*c)))).collect();
    let digit = |i: Option<usize>| i.and_then(|i| kept.get(i)).is_some_and(char::is_ascii_digit);
    let groups = |i: usize| digit(i.checked_sub(1)) && (1..=3).all(|n| digit(Some(i + n))) && !digit(Some(i + 4));
    kept.iter().enumerate().filter(|&(i, c)| !(*c == ',' && groups(i))).map(|(_, c)| c).collect()
}

/// A hyphen or a dash up to the en dash.
fn dash(c: char) -> bool {
    matches!(c, '-' | '\u{2010}'..='\u{2013}')
}

/// Seven digits or more with nothing but a leading `+`, spaces, parentheses and dashes between them. A
/// dash at either end is a sign, so `-1234567` is no phone number.
fn phone_like(s: &str) -> bool {
    let body = s.strip_prefix('+').unwrap_or(s);
    body.starts_with(|c: char| c.is_ascii_digit() || c == '(')
        && body.ends_with(|c: char| c.is_ascii_digit())
        && body.chars().all(|c| c.is_ascii_digit() || c.is_whitespace() || matches!(c, '(' | ')') || dash(c))
        && body.chars().filter(char::is_ascii_digit).count() >= 7
}

// ---- Setting one field -----------------------------------------------------------------------

/// What became of a field.
#[derive(Debug, Default)]
struct Done {
    kind: Option<Kind>,
    changed: bool,
    /// `None` when the field can't be read back.
    verified: Option<bool>,
    observed: Option<String>,
    normalized: bool,
    error: Option<String>,
}

impl Done {
    fn json(self, field: &Field) -> Value {
        let mut v = json!({"selector": field.selector, "kind": self.kind.map(Kind::name), "ok": self.error.is_none(),
            "changed": self.changed, "verified": self.verified});
        if let Some(o) = self.observed {
            v["observed"] = json!(o);
        }
        if self.normalized {
            v["normalized"] = json!(true);
        }
        if let Some(e) = self.error {
            v["error"] = json!(e);
        }
        v
    }
}

/// Where to tap, and how that goes out with a screen reader on.
#[derive(Clone, Debug)]
struct Place {
    point: (i64, i64),
    press: Press,
}

impl Place {
    /// The node `key` of `window` in `frame`, the last read.
    fn of(frame: &Screen, window: i64, key: &str, point: (i64, i64)) -> Place {
        Place { point, press: Press::of(frame, window, key) }
    }
}

struct Form<'a> {
    io: &'a mut dyn Io,
    platform: Platform,
    /// The parameters every gesture takes along: the device, its set, and on Android the backend.
    base: Map<String, Value>,
    req: &'a Request,
    start: u64,
    path: Map<String, Value>,
    /// The keyboard didn't go when it was told to.
    keyboard_stays: bool,
}

impl Form<'_> {
    fn left(&mut self) -> u64 {
        self.req.timeout_ms.saturating_sub(self.io.now_ms().saturating_sub(self.start))
    }

    /// Why the call has to stop now, if it does.
    fn stop(&mut self) -> Option<String> {
        if self.io.canceled() {
            return Some("canceled".into());
        }
        (self.left() == 0).then(|| format!("the call's {} ms were up", self.req.timeout_ms))
    }

    fn read(&mut self) -> Result<Screen, String> {
        let raw = reader_press::read(self.io)?;
        for k in ["backend_used", "fallback_reason"] {
            raw.get(k).and_then(|v| self.path.insert(k.into(), v.clone()));
        }
        Ok(Screen { frame: parsed(&raw)?, keys: sim_a11y::keyboard::top(&raw) })
    }

    fn call(&self, more: Value) -> Map<String, Value> {
        let mut call = self.base.clone();
        if let Value::Object(more) = more {
            call.extend(more);
        }
        call
    }

    /// Reads until `ready` says something of the field at `key` (found again by its selector when
    /// the key is gone), for `ms`; the last word otherwise.
    fn read_back<T>(&mut self, field: &Field, window: i64, key: &str, ms: u64, ready: impl Fn(&Node) -> (T, bool)) -> Option<T> {
        let from = self.io.now_ms();
        let mut last = None;
        loop {
            // A read that failed says nothing of the field: the next one may.
            if let Ok(frame) = self.read() {
                let same = frame.windows.iter().filter(|w| w.id == window).filter_map(|w| w.root.as_ref());
                let same = same.flat_map(Node::walk).find(|n| n.key == key);
                if let Some(n) = same.or_else(|| spot(&frame, field).ok().flatten().map(|s| s.node)) {
                    let (said, done) = ready(n);
                    last = Some(said);
                    if done {
                        return last;
                    }
                }
            }
            if self.io.now_ms().saturating_sub(from) >= ms || self.stop().is_some() {
                return last;
            }
            self.io.sleep_ms(POLL_MS);
        }
    }

    fn act(&mut self, window: i64, key: &str, action: &str, args: Value) -> Result<Value, String> {
        let call = self.call(json!({"window": window, "key": key, "action": action, "args": args}));
        let answer = self.io.send("act", Value::Object(call))?;
        if answer.get("accepted") == Some(&json!(false)) {
            return Err(format!("the field didn't accept `{action}`"));
        }
        Ok(answer)
    }

    fn tap(&mut self, Place { point: (x, y), press }: Place) -> Result<(), String> {
        let call = self.call(json!({"x": x, "y": y}));
        press.run(|| self.io.send("tap", Value::Object(call))).map(drop)
    }

    fn switch(&mut self, field: &Field, on: bool, done: &mut Done) -> Result<(), String> {
        let answer = ensure_checked(self.io, self.base.clone(), &field.target, 0, on)?;
        done.changed = answer.get("skipped").is_none();
        done.verified = Some(true);
        Ok(())
    }

    fn text(&mut self, field: &Field, at: &Spot<'_>, want: &str, done: &mut Done) -> Result<(), String> {
        let secure = secure(at.node);
        // Only the very text counts as already there: one that differs, even in its formatting, is typed.
        if !secure && want == text_in(at.node) {
            done.verified = Some(true);
            return Ok(());
        }
        done.changed = true;
        let (action, args) = if want.is_empty() { ("clear_text", json!({})) } else { ("set_text", json!({"text": want})) };
        self.act(at.window, &at.node.key, action, args)?;
        if secure {
            return Ok(());
        }
        let holds = self.read_back(field, at.window, &at.node.key, SHOW_MS, |n| {
            let holds = text_in(n).to_owned();
            let right = matches(want, &holds).is_some();
            (holds, right)
        });
        // Gone from the screen (a field that submits itself): nothing says it is wrong.
        let Some(holds) = holds else { return Ok(()) };
        let right = matches(want, &holds);
        done.verified = Some(right.is_some());
        done.normalized = right == Some(true);
        if right != Some(false) {
            done.observed = Some(holds.clone());
        }
        right.map(drop).ok_or_else(|| format!("it was set, but it holds {holds:?}"))
    }

    /// Types into the field a chip opens in its own place when tapped.
    fn chip(&mut self, field: &Field, at: &Spot<'_>, before: &Screen, want: &str, done: &mut Done) -> Result<(), String> {
        self.tap(Place::of(before, at.window, &at.node.key, at.point))?;
        let from = self.io.now_ms();
        loop {
            self.io.sleep_ms(POLL_MS);
            if let Ok(frame) = self.read()
                && let Some(node) = opened_in(&frame, at)
            {
                done.kind = Some(Kind::Text);
                return self.text(field, &Spot { node, kind: Kind::Text, ..*at }, want, done);
            }
            if let Some(why) = self.stop() {
                return Err(format!("{why} with the field tapped"));
            }
            if self.io.now_ms().saturating_sub(from) >= OPEN_MS {
                return Err(format!("it was tapped, but no text field opened there for {want:?}; for a switch give `selected`"));
            }
        }
    }

    fn wheel(&mut self, field: &Field, at: &Spot<'_>, want: &str, done: &mut Done) -> Result<(), String> {
        let mut now = at.node.value.clone().unwrap_or_default();
        let mut seen = vec![now.clone()];
        'ways: for way in ["increment", "decrement"] {
            for _ in 0..MAX_ROWS {
                if now == want {
                    break 'ways;
                }
                if let Some(why) = self.stop() {
                    return Err(format!("{why} with the wheel on {now:?}"));
                }
                self.act(at.window, &at.node.key, way, json!({}))?;
                done.changed = true;
                let was = now.clone();
                let next = self.read_back(field, at.window, &at.node.key, SHOW_MS / 3, |n| {
                    let v = n.value.clone().unwrap_or_default();
                    let moved = v != was;
                    (v, moved)
                });
                now = next.ok_or("the wheel went off screen")?;
                // The end of the wheel, or, on one that goes round, where it began.
                if now == was || now != want && seen.contains(&now) && way == "increment" {
                    break;
                }
                if !seen.contains(&now) {
                    seen.push(now.clone());
                }
            }
        }
        done.verified = Some(now == want);
        if now == want {
            return Ok(());
        }
        seen.truncate(20);
        Err(format!("the wheel has no {want:?}: it is on {now:?}, and showed {}", seen.join(", ")))
    }

    fn menu(&mut self, field: &Field, at: &Spot<'_>, before: &Screen, want: &str, done: &mut Done) -> Result<(), String> {
        if shows_choice(at.node, want) {
            done.verified = Some(true);
            return Ok(());
        }
        let own: Vec<&str> = at.node.walk().into_iter().map(|n| n.key.as_str()).collect();
        self.tap(Place::of(before, at.window, &at.node.key, at.point))?;
        done.changed = true;
        let from = self.io.now_ms();
        let choice = loop {
            self.io.sleep_ms(SETTLE_MS);
            let waited = self.io.now_ms().saturating_sub(from);
            if let Ok(frame) = self.read()
                && let Some(place) = choice_in(&frame, before, &own, want, waited >= OPEN_MS / 2)
            {
                break Some(place);
            }
            if let Some(why) = self.stop() {
                return Err(format!("{why} with the picker open"));
            }
            if waited >= OPEN_MS {
                break None;
            }
        };
        let choice = match choice {
            Some(place) => place,
            None => self.scrolled_choice(want)?.ok_or_else(|| format!("it was opened, but no choice is {want:?}; it may still be open"))?,
        };
        self.tap(choice).map_err(|e| format!("{e} (the picker may still be open)"))?;
        let shows = self.read_back(field, at.window, &at.node.key, SHOW_MS, |n| {
            let right = shows_choice(n, want) || n.label.as_deref() == Some(want);
            (right, right)
        });
        done.verified = shows;
        if shows == Some(false) {
            return Err(format!("{want:?} was tapped, but the field doesn't show it"));
        }
        Ok(())
    }

    /// A choice further down a long list; an error when a screen reader takes the swipes that look for it.
    fn scrolled_choice(&mut self, want: &str) -> Result<Option<Place>, String> {
        let map = json!({"text": want, "match": "exact", "caseSensitive": true});
        let Some(query) = map.as_object().and_then(|m| Query::from_json(m).ok()) else { return Ok(None) };
        let limits = Limits { max_time_ms: self.left().min(SEARCH_MS), ..Limits::default() };
        let target = Target { query: query.clone(), name: format!("{want:?}") };
        match self.scroll_to(Direction::Down, target, limits) {
            // Not looked for: a swipe that a reader takes, or a check for one that failed.
            Err(e) if e.contains(NO_SCROLL) || e.contains(NOT_SENT) => {
                return Err(format!("it was opened, but {want:?} isn't among the choices on screen: {e}"));
            }
            Err(_) => return Ok(None),
            Ok(()) => {}
        }
        let Ok(frame) = self.read() else { return Ok(None) };
        let Ok(found) = pick(&frame, &query, Goal::Tap) else { return Ok(None) };
        Ok(point_on(&frame, found.window, found.node).map(|point| Place::of(&frame, found.window, &found.node.key, point)))
    }

    fn scroll_to(&mut self, direction: Direction, target: Target, limits: Limits) -> Result<(), String> {
        let (platform, call) = (self.platform, self.base.clone());
        reader_press::by_touch(NO_SCROLL, || scroll_to(self.io, platform, call, direction, target, limits))
    }

    /// Sets one field that is on screen.
    fn set(&mut self, field: &Field, at: &Spot<'_>, frame: &Screen) -> Done {
        let mut done = Done { kind: Some(at.kind), ..Done::default() };
        let set = match (&field.want, at.kind) {
            (Want::Selected(on), _) => self.switch(field, *on, &mut done),
            (Want::Value(v), Kind::Text) => self.text(field, at, v, &mut done),
            (Want::Value(v), Kind::Wheel) => self.wheel(field, at, v, &mut done),
            (Want::Value(v), _) if text_chip(at.node) && !on_or_off(v) => self.chip(field, at, frame, v, &mut done),
            (Want::Value(v), _) if at.node.checked.is_some() => Err(format!("it is a switch: give `selected`, not `value` ({v:?})")),
            (Want::Value(v), _) => self.menu(field, at, frame, v, &mut done),
        };
        done.error = set.err();
        // A press that may have landed may have changed it.
        done.changed |= done.error.as_ref().is_some_and(|e| e.starts_with(code::AMBIGUOUS));
        done
    }

    fn run(mut self) -> Result<Value, String> {
        let fields = &self.req.fields;
        let mut results: Vec<Option<Value>> = vec![None; fields.len()];
        let mut stopped = None;
        // Its error is the call's: with no reader there is nothing to set.
        let mut frame = self.read()?;
        while let Some(first) = results.iter().position(Option::is_none) {
            if let Some(why) = self.stop() {
                stopped = Some(why);
                break;
            }
            let mut here: Option<(usize, Spot<'_>)> = None;
            let mut failed = None;
            for (i, field) in fields.iter().enumerate().filter(|(i, _)| results[*i].is_none()) {
                match spot(&frame, field) {
                    Ok(Some(at)) if here.is_none_or(|(_, h)| at.point.1 < h.point.1) => here = Some((i, at)),
                    Ok(_) => {}
                    Err(e) => failed = failed.or(Some((i, Done { error: Some(e), ..Done::default() }))),
                }
            }
            let (i, done) = match (failed, here) {
                (Some(failed), _) => failed,
                (None, Some((i, at))) => (i, self.set(&fields[i], &at, &frame)),
                (None, None) => {
                    let unset: Vec<&Field> = fields.iter().zip(&results).filter(|(_, r)| r.is_none()).map(|(f, _)| f).collect();
                    // The keyboard of the field before may be all that covers this one (#5118).
                    if let Some(next) = self.without_keyboard(&frame, &unset)? {
                        frame = next;
                        continue;
                    }
                    match self.find(&fields[first]) {
                        Ok(()) => {
                            frame = self.read()?;
                            if matches!(spot(&frame, &fields[first]), Ok(None)) {
                                // Scrolled in, and behind the keyboard.
                                if let Some(next) = self.without_keyboard(&frame, &unset)? {
                                    frame = next;
                                    continue;
                                }
                                let e = "it was scrolled to, but nothing of it can be pressed".to_owned();
                                (first, Done { error: Some(e), ..Done::default() })
                            } else {
                                continue;
                            }
                        }
                        Err(e) => (first, Done { error: Some(e), ..Done::default() }),
                    }
                }
            };
            let ok = done.error.is_none();
            results[i] = Some(done.json(&fields[i]));
            if !ok {
                stopped = Some(format!("{} couldn't be set", fields[i].target.name));
                break;
            }
            if results.iter().any(Option::is_none) {
                // A keyboard or a menu may still be moving what is under it.
                frame = self.settled()?;
            }
        }
        let changed = results.iter().flatten().filter(|r| r["changed"] == json!(true)).count();
        let set = results.iter().all(|r| r.as_ref().is_some_and(|r| r["ok"] == json!(true)));
        let results = results.into_iter().zip(fields).map(|(r, f)| {
            r.unwrap_or_else(|| {
                let why = stopped.as_deref().unwrap_or("the call ended");
                let mut v = Done { error: Some(format!("not attempted: {why}")), ..Done::default() }.json(f);
                v["not_attempted"] = json!(true);
                v
            })
        });
        let mut o = Map::new();
        o.insert("set".into(), json!(set));
        o.insert("fields".into(), results.collect());
        o.insert("changed".into(), json!(changed));
        o.insert("waited_ms".into(), json!(self.io.now_ms().saturating_sub(self.start)));
        o.extend(self.path);
        Ok(Value::Object(o))
    }

    /// The screen with its keyboard put away; `None` when it isn't what covers one of `fields`, or
    /// didn't go. Android's only, as in AutoMobile: iOS's goes by connecting a hardware keyboard.
    fn without_keyboard(&mut self, frame: &Screen, fields: &[&Field]) -> Result<Option<Screen>, String> {
        // One that wouldn't go is not asked again.
        if self.keyboard_stays || frame.keys.is_none() || self.platform != Platform::Android {
            return Ok(None);
        }
        let mut bare = Screen { frame: frame.frame.clone(), keys: None };
        bare.frame.windows.retain(|w| w.kind != "keyboard");
        if !fields.iter().any(|f| matches!(spot(&bare, f), Ok(Some(_)))) {
            return Ok(None);
        }
        let call = self.call(json!({"hide": true}));
        self.keyboard_stays = true;
        if self.io.send("keyboard", Value::Object(call)).is_err() {
            return Ok(None);
        }
        let next = self.settled()?;
        self.keyboard_stays = next.keys.is_some();
        Ok((!self.keyboard_stays).then_some(next))
    }

    /// Reads until two reads in a row say the same, for a second.
    fn settled(&mut self) -> Result<Screen, String> {
        use sim_core::selector::scroll_search::fingerprint;
        let from = self.io.now_ms();
        let mut frame = self.read()?;
        // A dump takes seconds: whatever moved has stopped by its end.
        if self.io.now_ms().saturating_sub(from) >= SLOW_READ_MS {
            return Ok(frame);
        }
        for _ in 0..10 {
            self.io.sleep_ms(POLL_MS);
            let next = self.read()?;
            let same = fingerprint(&next) == fingerprint(&frame);
            frame = next;
            if same {
                break;
            }
        }
        Ok(frame)
    }

    fn find(&mut self, field: &Field) -> Result<(), String> {
        let limits = Limits { max_time_ms: self.left().min(SEARCH_MS), ..Limits::default() };
        self.scroll_to(self.req.direction, field.target.clone(), limits)
    }
}

/// A value that means a switch's state, not text to type.
fn on_or_off(v: &str) -> bool {
    ["on", "off", "true", "false"].iter().any(|s| v.eq_ignore_ascii_case(s))
}

/// The text field with the focus where the chip `at` was.
fn opened_in<'a>(frame: &'a ObserveFrame, at: &Spot<'_>) -> Option<&'a Node> {
    let root = frame.windows.iter().find(|w| w.id == at.window)?.root.as_ref()?;
    let (x, y) = (i32::try_from(at.point.0).ok()?, i32::try_from(at.point.1).ok()?);
    root.walk().into_iter().find(|n| n.role == Role::TextField && flag(n, "focused") && n.bounds.is_some_and(|b| b.contains(x, y)))
}

/// Where to tap for the choice `want` of a picker just opened over `before`: what wasn't there
/// before and, once `any` is allowed, anything else that takes a tap and isn't the field itself.
fn choice_in(frame: &Screen, before: &Screen, own: &[&str], want: &str, any: bool) -> Option<Place> {
    let nodes = |f: &'_ ObserveFrame| -> Vec<(i64, String)> {
        f.windows
            .iter()
            .filter_map(|w| w.root.as_ref().map(|r| (w.id, r)))
            .flat_map(|(id, r)| r.walk().into_iter().map(move |n| (id, n.key.clone())))
            .collect()
    };
    let old = nodes(before);
    let mut fallback = None;
    // The window on top first.
    let mut windows: Vec<_> = frame.windows.iter().collect();
    windows.sort_by_key(|w| std::cmp::Reverse(w.layer));
    for w in windows {
        for n in w.root.iter().flat_map(Node::walk) {
            let says = [n.label.as_deref(), n.value.as_deref()].into_iter().flatten().any(|t| t.trim() == want.trim());
            if !says || own.contains(&n.key.as_str()) && old.iter().any(|(id, _)| *id == w.id) {
                continue;
            }
            let Some(point) = point_on(frame, w.id, n) else { continue };
            let place = || Place::of(frame, w.id, &n.key, point);
            if !old.iter().any(|(id, key)| *id == w.id && *key == n.key) {
                return Some(place());
            }
            if clickable(n) {
                fallback.get_or_insert_with(place);
            }
        }
    }
    fallback.filter(|_| any)
}

/// Sets every field of `req` through `io`.
pub(crate) fn run(io: &mut dyn Io, platform: Platform, p: &Value, req: &Request) -> Result<Value, String> {
    let keys: &[&str] = if platform == Platform::Android { &["device", "platform", "backend"] } else { &["device", "platform", "set"] };
    let base = keys.iter().filter_map(|k| p.get(*k).filter(|v| !v.is_null()).map(|v| ((*k).to_owned(), v.clone()))).collect();
    let start = io.now_ms();
    Form { io, platform, base, req, start, path: Map::new(), keyboard_stays: false }.run()
}

#[cfg(test)]
#[path = "ui_state_tests.rs"]
mod tests;
