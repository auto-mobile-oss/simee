//! `share_sheet` (#4100): the open share sheet's targets, one of them chosen by label or package, or
//! the sheet closed. `sim_core::share_sheet` reads the sheet from an observe frame; this is the method
//! around it, over the same seam `by_selector` uses: the screen by `observe`, and `tap`, `swipe`,
//! `global_action` and `act` sent as the calls they are.
//!
//! A choice follows AutoMobile's: a collapsed Android sheet is dragged open and its whole list looked
//! through before anything is tapped, so a label two targets have is refused wherever they are. Rows
//! with no list index (API 30) that say exactly the same on different pages count as one.

//!
//! With a screen reader on, the target gets the reader's own press, once (`reader_press`, #6161). TalkBack takes the drags,
//! so the sheet is opened and its list turned by their accessibility actions; VoiceOver takes the tap beside an iOS sheet
//! that closes it, so that dismissal is refused.

use serde_json::{Map, Value, json};
use sim_core::a11y::wire::ObserveFrame;
use sim_core::platform::Platform;
use sim_core::share_sheet::{By, ShareTarget, Sheet, activity_choices, detect_sheet, without_repeats};

use crate::by_selector::{Io, SHOWN, parsed};
use crate::observe::{code, coded};
use crate::params::str_param;
use crate::reader_press::{self, Press, Takes};

/// Pages of an Android sheet's list looked through, far more than a phone's apps fill.
const MAX_PAGES: usize = 12;
/// A list still animating after a swipe takes a tap as a touch that stops it (AutoMobile's measure).
const SETTLE_MS: u64 = 500;
/// How long a sheet may take to close.
const CLOSE_MS: u64 = 3000;
/// How long VoiceOver holds a target of an iOS sheet for the app, after the second it keeps to itself.
const HOLD_MS: u64 = 900;
const POLL_MS: u64 = 150;
/// Looks in a row that show no sheet before it counts as closed: the question which activity to open
/// comes up a moment after the sheet has gone.
const GONE_LOOKS: u32 = 4;

/// What the call asked for, checked.
#[derive(Debug, PartialEq)]
pub(crate) enum Request {
    List,
    Select(By),
    Dismiss,
}

impl Request {
    pub(crate) fn parse(p: &Value) -> Result<Request, String> {
        let named = |key: &str| match str_param(p, key).map(str::trim) {
            Some("") => Err(format!("`{key}` is empty")),
            s => Ok(s.map(str::to_owned)),
        };
        let by = match (named("label")?, named("bundle_id")?) {
            (Some(_), Some(_)) => return Err("give `label` or `bundle_id`, not both".into()),
            (Some(l), None) => Some(By::Label(l)),
            (None, Some(b)) => Some(By::App(b)),
            (None, None) => None,
        };
        match (str_param(p, "action"), by) {
            (Some("select"), Some(by)) => Ok(Request::Select(by)),
            (Some("select"), None) => Err("missing `label` or `bundle_id`: the target to select (list them with action list)".into()),
            (Some("list" | "dismiss"), Some(_)) => Err("`label` and `bundle_id` go with action select".into()),
            (Some("list"), None) => Ok(Request::List),
            (Some("dismiss"), None) => Ok(Request::Dismiss),
            (None, _) => Err("missing `action`: list, select or dismiss".into()),
            (Some(other), _) => Err(format!("`action` is list, select or dismiss, not `{other}`")),
        }
    }
}

struct Device<'a> {
    io: &'a mut dyn Io,
    platform: Platform,
    base: Map<String, Value>,
    /// The path that read the screen.
    path: Map<String, Value>,
    /// The activities the chooser asks to pick from, over the sheet, at the last look.
    choices: Vec<String>,
    /// The last look.
    frame: Option<ObserveFrame>,
    /// What an iOS sheet showed when VoiceOver's press went out.
    pressed_on: Option<Vec<ShareTarget>>,
}

impl Device<'_> {
    fn look(&mut self) -> Result<Option<Sheet>, String> {
        if self.io.canceled() {
            return Err("canceled: share_sheet was canceled".into());
        }
        let frame = reader_press::read(self.io)?;
        for k in ["backend_used", "fallback_reason"] {
            if let Some(v) = frame.get(k).filter(|v| !v.is_null()) {
                self.path.insert(k.into(), v.clone());
            }
        }
        let frame = parsed(&frame)?;
        self.choices = activity_choices(&frame);
        let sheet = detect_sheet(&frame);
        self.frame = Some(frame);
        Ok(sheet)
    }

    fn sheet(&mut self) -> Result<Sheet, String> {
        let sheet = self.look()?;
        sheet.ok_or_else(|| match self.choices.join("`, `") {
            c if c.is_empty() => "no share sheet is open: share something from the app first".to_owned(),
            c => format!("the share sheet asks which one to open (`{c}`): tap it, or dismiss"),
        })
    }

    fn send(&mut self, method: &str, args: Value) -> Result<Value, String> {
        let mut call = self.base.clone();
        if let Value::Object(args) = args {
            call.extend(args);
        }
        self.io.send(method, Value::Object(call))
    }

    fn drag(&mut self, x: i64, from: i64, to: i64) -> Result<(), String> {
        reader_press::by_touch("turn it off to look through the sheet", || {
            self.send("swipe", json!({"x1": x, "y1": from, "x2": x, "y2": to, "duration_ms": 350}))
        })?;
        self.io.sleep_ms(SETTLE_MS);
        Ok(())
    }

    /// What a drag does, by the accessibility action `action` of `node`.
    fn move_by_action(&mut self, (window, key): (i64, String), action: &str) -> Result<(), String> {
        let answer = self.send("act", json!({"window": window, "key": key, "action": action}))?;
        if answer.get("accepted") == Some(&json!(false)) {
            return Err(format!("TalkBack is on, and the share sheet didn't accept `{action}`: nothing was selected"));
        }
        // A whole page: longer than a drag's.
        self.io.sleep_ms(2 * SETTLE_MS);
        Ok(())
    }

    /// Moves the list by half its height: `true` when that showed other rows.
    fn page(&mut self, sheet: &mut Sheet, down: bool) -> Result<bool, String> {
        let Some(list) = sheet.list.filter(|l| l.height >= 40) else { return Ok(false) };
        let (x, y) = (i64::from(list.x) + i64::from(list.width) / 2, i64::from(list.y));
        let height = i64::from(list.height);
        let (upper, lower) = (y + height / 4, y + height * 3 / 4);
        if reader_press::last() == Takes::Yes {
            let (node, action) = if down { (sheet.forward.clone(), "scroll_forward") } else { (sheet.backward.clone(), "scroll_backward") };
            // Not offered at the list's end.
            let Some(node) = node else { return Ok(false) };
            self.move_by_action(node, action)?
        } else if down {
            self.drag(x, lower, upper)?
        } else {
            self.drag(x, upper, lower)?
        }
        let next = self.sheet()?;
        let moved = next.targets != sheet.targets;
        *sheet = next;
        Ok(moved)
    }

    /// `by`, with the app's own name when `sheet`'s rows don't say their packages, as API 36's don't.
    fn named(&mut self, by: &By, sheet: &Sheet) -> Result<By, String> {
        let By::App(id) = by else { return Ok(by.clone()) };
        if sheet.targets.iter().any(|t| t.app_id.is_some()) {
            return Ok(by.clone());
        }
        let apps = self.send("apps", json!({"type": "all", "search": id}))?;
        let app = apps["apps"].as_array().into_iter().flatten().find(|a| a["bundle_id"] == json!(id));
        let app = app.ok_or_else(|| format!("no app `{id}` is installed on the device"))?;
        match app["label"].as_str().filter(|l| !l.is_empty()) {
            Some(label) => Ok(By::AppNamed(id.clone(), label.to_owned())),
            None => Err(format!("this share sheet doesn't say its targets' packages, and the name of `{id}` can't be read: give `label`")),
        }
    }

    fn select_android(&mut self, by: &By) -> Result<ShareTarget, String> {
        let mut sheet = self.sheet()?;
        let by = &self.named(by, &sheet)?;
        let mut found = one_page(&sheet, by)?;
        let mut seen: Vec<String> = Vec::new();
        remember(&mut seen, &sheet);
        if let Some(node) = sheet.expander.clone().filter(|_| reader_press::last() == Takes::Yes) {
            self.move_by_action(node, "expand")?;
            sheet = self.sheet()?;
        } else if let Some(handle) = sheet.handle.filter(|_| sheet.collapsed) {
            // From its handle: a drag inside a collapsed sheet's short list snaps back.
            let from = i64::from(handle.y) + i64::from(handle.height) / 2;
            self.drag(i64::from(handle.x) + i64::from(handle.width) / 2, from, from / 4)?;
            sheet = self.sheet()?;
        }
        for page in 0.. {
            remember(&mut seen, &sheet);
            for t in one_page(&sheet, by)? {
                if !found.iter().any(|f| f.is(&t)) {
                    found.push(t);
                }
            }
            if page == MAX_PAGES || !self.page(&mut sheet, true)? {
                break;
            }
        }
        let found = only(without_repeats(found), by)?.ok_or_else(|| none(by, &seen))?;
        // The look through the list may have left the row behind.
        for _ in 0..=MAX_PAGES {
            if !one_page(&sheet, by)?.is_empty() {
                break;
            }
            if !self.page(&mut sheet, false)? {
                break;
            }
        }
        let at = one_page(&sheet, by)?.pop().ok_or_else(|| format!("{} was in the list and isn't there any more", name(by)))?;
        self.tap(&at)?;
        // The row as it was tapped, with what the first look knew of it.
        let asked = if let By::AppNamed(id, _) = by { Some(id.clone()) } else { None };
        Ok(ShareTarget { app_id: at.app_id.clone().or(found.app_id).or(asked), ..at })
    }

    fn select_ios(&mut self, by: &By) -> Result<ShareTarget, String> {
        let sheet = self.sheet()?;
        let pick = |s: &Sheet| only(s.matching(by), by);
        let mut seen = Vec::new();
        remember(&mut seen, &sheet);
        let mut t = pick(&sheet)?.ok_or_else(|| none(by, &seen))?;
        if t.off_screen {
            let (window, key) = t.node.clone();
            self.send("act", json!({"window": window, "key": key, "action": "show_on_screen"}))?;
            self.io.sleep_ms(SETTLE_MS);
            t = pick(&self.sheet()?)?.filter(|t| !t.off_screen).ok_or_else(|| format!("{} didn't scroll onto the screen", name(by)))?;
        }
        let voiceover = match reader_press::last() {
            Takes::No => false,
            Takes::Yes => true,
            Takes::Unknown => {
                self.io.reader_runs().map_err(|e| format!("{}: whether VoiceOver runs couldn't be read: {e}", sim_android::ui::NOT_SENT))?
            }
        };
        if voiceover {
            self.hold(&t)?;
        } else {
            self.tap(&t)?;
        }
        Ok(t)
    }

    /// Presses the iOS target `t` for VoiceOver: held, since the sheet's cells, drawn by another process, do nothing at its
    /// double tap (iOS 27.2: none of 10 pressed Copy, and 7 of 9 held ones did).
    fn hold(&mut self, t: &ShareTarget) -> Result<(), String> {
        let (window, key) = &t.node;
        let root = self.frame.iter().flat_map(|f| &f.windows).find(|w| w.id == *window).and_then(|w| w.root.as_ref());
        let n = root.and_then(|r| r.walk().into_iter().find(|n| n.key == *key)).ok_or("the target isn't in the read it was found in")?;
        let expect = json!({"label": n.label, "identifier": n.identifier});
        let call = json!({"window": window, "key": key, "action": "press_and_hold", "args": {"duration_ms": HOLD_MS}, "expect": expect});
        let shown = self.sheet()?.targets;
        let answer = self.send("act", call)?;
        reader_press::pressed_ios(&answer)?;
        self.pressed_on = Some(shown);
        Ok(())
    }

    /// An error when the sheet that VoiceOver's press left open is as it was: nothing says that the target was pressed.
    fn answered(&mut self, name: &str) -> Result<(), String> {
        let Some(before) = self.pressed_on.take() else { return Ok(()) };
        if self.look()?.is_none_or(|s| s.targets != before) {
            return Ok(());
        }
        Err(coded(
            code::AMBIGUOUS,
            format!(
                "VoiceOver is on, and its press of `{name}` was sent once, but the share sheet is still open and unchanged: it likely \
                 wasn't pressed. Look for what it does before sending it again"
            ),
        ))
    }

    /// Taps `t`, a row of the last look.
    fn tap(&mut self, t: &ShareTarget) -> Result<(), String> {
        let (x, y) = t.center();
        let press = self.frame.as_ref().map_or(Press::Unnamed, |f| Press::of(f, t.node.0, &t.node.1));
        press.run(|| self.send("tap", json!({"x": x, "y": y}))).map(drop)
    }

    /// Whether the sheet goes away within [`CLOSE_MS`]; it doesn't when it asks which activity to open.
    fn closes(&mut self) -> Result<bool, String> {
        let end = self.io.now_ms() + CLOSE_MS;
        let mut gone = 0;
        loop {
            gone = if self.look()?.is_none() { gone + 1 } else { 0 };
            if !self.choices.is_empty() {
                return Ok(false);
            }
            if gone == GONE_LOOKS {
                return Ok(true);
            }
            if gone == 0 && self.io.now_ms() >= end {
                return Ok(false);
            }
            self.io.sleep_ms(POLL_MS);
        }
    }
}

/// The page's rows `by` names: at most one, since a second is a target of its own.
fn one_page(sheet: &Sheet, by: &By) -> Result<Vec<ShareTarget>, String> {
    let found = sheet.matching(by);
    only(found.clone(), by)?;
    Ok(found)
}

fn only(mut found: Vec<ShareTarget>, by: &By) -> Result<Option<ShareTarget>, String> {
    if found.len() > 1 {
        let which: Vec<String> = found.iter().map(|t| format!("`{}` of `{}`", t.label, t.app_id.as_deref().unwrap_or(&t.title))).collect();
        return Err(format!("{} names {} targets ({}): give one's own label or package", name(by), found.len(), which.join(", ")));
    }
    Ok(found.pop())
}

fn name(by: &By) -> String {
    match by {
        By::Label(l) => format!("label `{l}`"),
        By::App(a) | By::AppNamed(a, _) => format!("bundle_id `{a}`"),
    }
}

fn remember(seen: &mut Vec<String>, sheet: &Sheet) {
    for t in &sheet.targets {
        if !seen.contains(&t.label) {
            seen.push(t.label.clone());
        }
    }
}

fn none(by: &By, seen: &[String]) -> String {
    let shown: Vec<String> = seen.iter().take(SHOWN).map(|s| format!("`{s}`")).collect();
    let more = if seen.len() > SHOWN { format!(" and {} more", seen.len() - SHOWN) } else { String::new() };
    format!("no share target has {}: the sheet offers {}{more}", name(by), if shown.is_empty() { "none".into() } else { shown.join(", ") })
}

pub(crate) fn run(io: &mut dyn Io, platform: Platform, p: &Value, req: &Request) -> Result<Value, String> {
    if platform == Platform::Ios && matches!(req, Request::Select(By::App(_))) {
        return Err("an iOS share sheet doesn't say whose a target is: give `label` (action list shows them)".into());
    }
    let keys: &[&str] = if platform == Platform::Android { &["device", "platform", "backend"] } else { &["device", "platform", "set"] };
    let base = keys.iter().filter_map(|k| p.get(*k).filter(|v| !v.is_null()).map(|v| ((*k).to_owned(), v.clone()))).collect();
    let mut d = Device { io, platform, base, path: Map::new(), choices: Vec::new(), frame: None, pressed_on: None };
    let mut out = match req {
        Request::List => {
            let s = d.sheet()?;
            json!({"kind": s.kind, "targets": s.targets, "collapsed": s.collapsed})
        }
        Request::Select(by) => {
            let selected = if d.platform == Platform::Ios { d.select_ios(by)? } else { d.select_android(by)? };
            let closed = d.closes()?;
            if !closed {
                d.answered(&selected.label)?;
            }
            let mut out = json!({"selected": selected, "closed": closed});
            if !d.choices.is_empty() {
                out["choices"] = json!(d.choices);
            }
            out
        }
        Request::Dismiss => {
            if d.look()?.is_none() && !d.choices.is_empty() {
                // The list of activities is over the sheet, which is there again under it.
                d.send("global_action", json!({"action": "back"}))?;
                d.io.sleep_ms(SETTLE_MS);
            }
            let s = d.sheet()?;
            match (d.platform, s.outside) {
                (Platform::Ios, Some((x, y))) => {
                    reader_press::by_touch("close the sheet with its own button", || d.send("tap", json!({"x": x, "y": y})).map(drop))?
                }
                (Platform::Ios, None) => {
                    return Err("the share sheet leaves nothing outside it to tap: close it with its own button".into());
                }
                (Platform::Android, _) => d.send("global_action", json!({"action": "back"})).map(drop)?,
            }
            if !d.closes()? {
                return Err("the share sheet is still open after the dismissal".into());
            }
            json!({"kind": s.kind, "closed": true})
        }
    };
    if let Value::Object(o) = &mut out {
        o.append(&mut d.path);
    }
    Ok(out)
}

#[cfg(test)]
#[path = "share_sheet_tests.rs"]
mod tests;
