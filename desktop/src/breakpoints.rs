//! The Network pane's paused requests (#709): what the device's breakpoints hold now
//! (`network_paused`), listed above the requests table while inspection is on, each with
//! Continue, Drop and Edit. Edit opens a form on the held message: for a held request, its path
//! and headers on their way to the server, or an answer of its own (status, headers, body) that the
//! server never hears of; for a held response, its status, headers and body. Continue lets it go
//! with what the form says (`network_release {id, edit}`), or as it was when nothing changed.
//!
//! The form follows what `network_release` takes: a request's body can't be edited (the form says
//! so), and a held response's body isn't listed while it is held, so its Body field starts empty
//! and is sent only when something is typed. Headers are edited as `Name: value` lines and sent as
//! the change from what was held (`set_headers`, `remove_headers`), so a header nobody touched
//! goes on as the app or the server sent it, `[redacted]` credentials included. The framing
//! headers the proxy sets itself (length, transfer encoding, Host, connection) aren't shown.
//!
//! Drop: the proxy can't close a held exchange's connection, so Drop answers in its place, through
//! the same release: a held request gets a `502` the server never hears of, and a held response is
//! replaced by one.
//!
//! Releasing asks nothing first: the breakpoint was set to stop here, and each hold runs out
//! (`remaining_ms`) while a question waits.

use rune::tok::{self, Theme, radius, type_};
use rune::{El, TextEdit, col, row, text};
use serde_json::{Value, json};

use crate::requests::Streams;
use sim_netshape::capture::REDACTED;

/// What Drop answers with.
pub const DROPPED_STATUS: u16 = 502;
pub const DROPPED_BODY: &str = "Dropped at a simee breakpoint";

/// Why a request's body has no field.
pub const NO_REQUEST_BODY: &str = "The request's body can't be edited: it goes to the server as the app sent it.";

/// What the Body field of a held response means.
pub const RESPONSE_BODY_NOTE: &str =
    "The held response's body isn't shown while it is held: leave Body empty to keep the server's, or type one to send instead.";

/// What Drop does, in its tooltip.
const DROP_HELP: &str = "Drop: the app gets a 502 instead. A held request never reaches the server; a held response is replaced. \
     The proxy can't close the connection itself";

/// What Continue does, in its tooltip.
const CONTINUE_HELP: &str = "Continue: let it go on as it was";

/// Header fields the proxy frames the message with, which a release can't change (as
/// `sim_netshape::mock`'s rewrites refuse them): left out of the form.
const FRAMING: [&str; 5] = ["content-length", "transfer-encoding", "host", "connection", "upgrade"];

/// How many lines a headers or body field shows: at least, then at most before it scrolls.
const LINES: (usize, usize) = (2, 6);

/// The most height the form's fields take before they scroll, so its buttons stay in view.
const FIELDS_MAX_H: f32 = 300.0;

/// Which message a hold is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    /// The request, before the server hears of it.
    Request,
    /// The server's response, before the app gets it.
    Response,
}

/// One held request or response, as `network_paused` lists it.
#[derive(Clone, Debug, PartialEq)]
pub struct Hold {
    pub id: String,
    pub breakpoint: String,
    pub stage: Stage,
    pub method: String,
    pub host: String,
    pub path: String,
    pub request_headers: Vec<(String, String)>,
    /// A held response's status and headers.
    pub status: Option<u16>,
    pub response_headers: Vec<(String, String)>,
    /// How long it stays held before it goes on as it was, when it was listed.
    pub remaining_ms: u64,
}

fn pairs(v: &Value) -> Vec<(String, String)> {
    v.as_array()
        .map(|a| a.iter().filter_map(|p| Some((p[0].as_str()?.to_owned(), p[1].as_str()?.to_owned()))).collect())
        .unwrap_or_default()
}

impl Hold {
    /// One entry of `network_paused`'s `paused`, or none when it isn't one.
    pub fn parse(v: &Value) -> Option<Hold> {
        let stage = match v["stage"].as_str()? {
            "request" => Stage::Request,
            "response" => Stage::Response,
            _ => return None,
        };
        let s = |k: &str| v[k].as_str().unwrap_or_default().to_owned();
        Some(Hold {
            id: v["id"].as_str()?.to_owned(),
            breakpoint: s("breakpoint"),
            stage,
            method: s("method"),
            host: s("host"),
            path: s("path"),
            request_headers: pairs(&v["request_headers"]),
            status: v["status"].as_u64().and_then(|s| u16::try_from(s).ok()),
            response_headers: pairs(&v["response_headers"]),
            remaining_ms: v["remaining_ms"].as_u64().unwrap_or(0),
        })
    }

    /// One line: the request, and at the response stage its status.
    pub fn summary(&self) -> String {
        match self.status {
            Some(s) => format!("{} {}{} → {s}", self.method, self.host, self.path),
            None => format!("{} {}{}", self.method, self.host, self.path),
        }
    }

    /// `24 s left`.
    pub fn remaining(&self) -> String {
        format!("{} s left", self.remaining_ms.div_ceil(1000))
    }
}

/// The edit Drop sends for a hold at `stage`: an answer the app gets instead.
pub fn dropped(stage: Stage) -> Value {
    let headers = json!([["content-type", "text/plain; charset=utf-8"], ["x-simee-breakpoint", "dropped"]]);
    match stage {
        Stage::Request => json!({"respond": {"status": DROPPED_STATUS, "headers": headers, "body": DROPPED_BODY}}),
        Stage::Response => json!({"rewrite_response": {"status": DROPPED_STATUS, "set_headers": headers, "body": DROPPED_BODY}}),
    }
}

/// What a held request's form does with it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Send it to the server, changed (`rewrite_request`).
    Forward,
    /// Answer it here; the server never hears of it (`respond`).
    Answer,
}

/// The form on one hold.
pub struct Editor {
    /// The hold it edits, as it was listed when the form opened.
    pub hold: Hold,
    pub mode: Mode,
    /// A forwarded request's path.
    pub path: TextEdit,
    /// The request's headers, `Name: value` a line (a forwarded request).
    pub request_headers: TextEdit,
    pub status: TextEdit,
    /// The response's headers: a held response's own, or an answer's.
    pub response_headers: TextEdit,
    pub body: TextEdit,
    /// Why Continue refused.
    pub error: Option<String>,
}

/// Whether the form shows header `name`.
fn editable(name: &str) -> bool {
    !name.starts_with(':') && !FRAMING.iter().any(|f| name.eq_ignore_ascii_case(f))
}

fn header_lines(h: &[(String, String)]) -> String {
    h.iter().filter(|(n, _)| editable(n)).map(|(n, v)| format!("{n}: {v}")).collect::<Vec<_>>().join("\n")
}

/// A header field name, as HTTP has them (RFC 9110's token).
fn token(name: &str) -> bool {
    !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
}

/// Header fields as `[name, value]` pairs.
type Fields = Vec<(String, String)>;

/// `Name: value` lines as fields, or why one isn't.
pub fn parse_headers(text: &str) -> Result<Fields, String> {
    let mut out = Vec::new();
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let (n, v) = line.split_once(':').ok_or_else(|| format!("Header `{line}` needs a colon: Name: value"))?;
        let n = n.trim();
        if n.is_empty() {
            return Err(format!("Header `{line}` has no name"));
        }
        if !token(n) {
            return Err(format!("`{n}` isn't a header name"));
        }
        if !editable(n) {
            return Err(format!("`{n}` is set by the proxy: leave it out"));
        }
        out.push((n.to_owned(), v.trim().to_owned()));
    }
    Ok(out)
}

/// The change from `was` to `now`: the fields to set (every value of each name whose values
/// changed, as the proxy replaces a name's fields with those set) and the names to remove.
pub fn header_diff(was: &[(String, String)], now: &[(String, String)]) -> Result<(Fields, Vec<String>), String> {
    let was: Vec<&(String, String)> = was.iter().filter(|(n, _)| editable(n)).collect();
    let values = |list: &[&(String, String)], name: &str| -> Vec<String> {
        list.iter().filter(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.clone()).collect()
    };
    let now_refs: Vec<&(String, String)> = now.iter().collect();
    let (mut set, mut remove): (Fields, Vec<String>) = (Vec::new(), Vec::new());
    let mut seen: Vec<String> = Vec::new();
    for (n, _) in now {
        let key = n.to_ascii_lowercase();
        if seen.contains(&key) {
            continue;
        }
        seen.push(key);
        let (old, new) = (values(&was, n), values(&now_refs, n));
        if old == new {
            continue;
        }
        if new.iter().any(|v| v == REDACTED) {
            return Err(format!("Type `{n}`'s value: {} stands for the one sent, and can't be sent with a change", REDACTED));
        }
        set.extend(new.into_iter().map(|v| (n.clone(), v)));
    }
    for (n, _) in &was {
        let key = n.to_ascii_lowercase();
        if !seen.contains(&key) && !remove.iter().any(|r: &String| r.eq_ignore_ascii_case(n)) {
            remove.push(n.clone());
        }
    }
    Ok((set, remove))
}

fn status(text: &str) -> Result<u16, String> {
    text.trim().parse().ok().filter(|s| (200..=599).contains(s)).ok_or_else(|| "Status is a number from 200 to 599".to_owned())
}

impl Editor {
    /// The form on `hold`, filled with what it holds.
    pub fn new(hold: &Hold) -> Editor {
        let (status, response_headers) = match hold.stage {
            Stage::Request => ("200".to_owned(), String::new()),
            Stage::Response => (hold.status.unwrap_or(200).to_string(), header_lines(&hold.response_headers)),
        };
        Editor {
            hold: hold.clone(),
            mode: Mode::Forward,
            path: TextEdit::new(hold.path.clone()),
            request_headers: TextEdit::new(header_lines(&hold.request_headers)),
            status: TextEdit::new(status),
            response_headers: TextEdit::new(response_headers),
            body: TextEdit::new(""),
            error: None,
        }
    }

    /// `network_release`'s `edit` for what the form says: none when nothing changed, or why it
    /// can't be sent.
    pub fn edit(&self) -> Result<Option<Value>, String> {
        let h = &self.hold;
        match (h.stage, self.mode) {
            (Stage::Request, Mode::Forward) => {
                let mut rw = serde_json::Map::new();
                let path = self.path.text.trim();
                if path != h.path {
                    if !path.starts_with('/') || path.bytes().any(|b| b.is_ascii_whitespace() || b.is_ascii_control()) {
                        return Err("Path starts with / and holds no spaces".into());
                    }
                    rw.insert("path".into(), json!(path));
                }
                let (set, remove) = header_diff(&h.request_headers, &parse_headers(&self.request_headers.text)?)?;
                if !set.is_empty() {
                    rw.insert("set_headers".into(), json!(set));
                }
                if !remove.is_empty() {
                    rw.insert("remove_headers".into(), json!(remove));
                }
                Ok((!rw.is_empty()).then(|| json!({"rewrite_request": rw})))
            }
            (Stage::Request, Mode::Answer) => {
                let mut respond = json!({"status": status(&self.status.text)?});
                let headers = parse_headers(&self.response_headers.text)?;
                if headers.iter().any(|(_, v)| v == REDACTED) {
                    return Err(format!("{} isn't a value to answer with: type one", REDACTED));
                }
                if !headers.is_empty() {
                    respond["headers"] = json!(headers);
                }
                if !self.body.text.is_empty() {
                    respond["body"] = json!(self.body.text);
                }
                Ok(Some(json!({"respond": respond})))
            }
            (Stage::Response, _) => {
                let mut rw = serde_json::Map::new();
                let s = status(&self.status.text)?;
                if Some(s) != h.status {
                    rw.insert("status".into(), json!(s));
                }
                let (set, remove) = header_diff(&h.response_headers, &parse_headers(&self.response_headers.text)?)?;
                if !set.is_empty() {
                    rw.insert("set_headers".into(), json!(set));
                }
                if !remove.is_empty() {
                    rw.insert("remove_headers".into(), json!(remove));
                }
                if !self.body.text.is_empty() {
                    rw.insert("body".into(), json!(self.body.text));
                }
                Ok((!rw.is_empty()).then(|| json!({"rewrite_response": rw})))
            }
        }
    }
}

/// The device's paused requests and responses, and the form on one of them.
#[derive(Default)]
pub struct Paused {
    /// What is held, oldest first.
    pub holds: Vec<Hold>,
    /// How many breakpoints the proxy has.
    pub breakpoints: usize,
    /// Why the last listing failed.
    pub error: Option<String>,
    /// What the last release did, or why a hold being edited went.
    pub notice: Option<String>,
    pub editor: Option<Editor>,
    /// The hold a release was sent for, until it answers.
    pub releasing: Option<String>,
    /// The hold a drop was sent for (a 502 edit): its answer says "dropped", not "edited".
    dropping: Option<String>,
    /// The next poll lists what is held again.
    stale: bool,
    /// The next poll releases this hold, with this edit.
    want_release: Option<(String, Option<Value>)>,
}

impl Paused {
    /// Whether the section has anything to show.
    pub fn shown(&self) -> bool {
        !self.holds.is_empty() || self.editor.is_some() || self.notice.is_some() || self.error.is_some()
    }

    /// `network_paused`'s answer. A form whose hold has gone (it ran out, or was let go
    /// elsewhere) closes, and says so.
    pub fn listed(&mut self, v: &Value) {
        self.holds = v["paused"].as_array().map(|a| a.iter().filter_map(Hold::parse).collect()).unwrap_or_default();
        self.breakpoints = v["breakpoints"].as_array().map_or(0, Vec::len);
        self.error = None;
        if let Some(e) = &self.editor
            && !self.holds.iter().any(|h| h.id == e.hold.id)
        {
            self.notice = Some(format!("{} isn't held any more: it ran out or was let go, as it was", e.hold.id));
            self.editor = None;
        }
        if self.releasing.as_ref().is_some_and(|id| !self.holds.iter().any(|h| &h.id == id)) {
            self.releasing = None;
        }
    }

    /// Why a listing failed.
    pub fn failed(&mut self, e: String) {
        self.error = Some(e);
    }

    /// Inspection is off: nothing can be held.
    pub fn off(&mut self) {
        self.holds.clear();
        self.breakpoints = 0;
        self.editor = None;
        self.error = None;
        self.releasing = None;
        self.dropping = None;
        self.want_release = None;
    }

    /// Opens the form on hold `id`.
    pub fn edit(&mut self, id: &str) {
        if let Some(h) = self.holds.iter().find(|h| h.id == id) {
            self.editor = Some(Editor::new(h));
        }
    }

    /// Lets hold `id` go with `edit` (none: as it was) at the next poll.
    pub fn release(&mut self, id: &str, edit: Option<Value>) {
        self.notice = None;
        self.releasing = Some(id.to_owned());
        self.dropping = None;
        self.want_release = Some((id.to_owned(), edit));
    }

    /// Lets hold `id` go as it was.
    pub fn resume(&mut self, id: &str) {
        self.release(id, None);
    }

    /// Answers hold `id` with a 502 instead ([`dropped`]).
    pub fn drop_hold(&mut self, id: &str) {
        if let Some(stage) = self.holds.iter().find(|h| h.id == id).map(|h| h.stage) {
            self.release(id, Some(dropped(stage)));
            self.dropping = Some(id.to_owned());
        }
    }

    /// Continue on the form: its hold goes with what it says, or the form says why it can't.
    pub fn submit(&mut self) {
        let Some(e) = self.editor.as_mut() else { return };
        match e.edit() {
            Ok(edit) => {
                e.error = None;
                let id = e.hold.id.clone();
                self.release(&id, edit);
            }
            Err(why) => e.error = Some(why),
        }
    }

    /// The release the window should send now, once.
    pub fn take_release_request(&mut self) -> Option<(String, Option<Value>)> {
        self.want_release.take()
    }

    /// Whether the window should list what is held now, before its next turn.
    pub fn take_list_request(&mut self) -> bool {
        std::mem::take(&mut self.stale)
    }

    /// `network_release`'s answer: the form on it closes, and what is held is listed again.
    pub fn released(&mut self, v: &Value) {
        let id = v["released"].as_str().unwrap_or("the hold");
        let was_dropped = self.dropping.take().is_some_and(|d| d == id);
        let how = if was_dropped {
            "dropped"
        } else if v["edited"] == true {
            "edited"
        } else {
            "as it was"
        };
        self.notice = Some(format!("{id} let go, {how}"));
        if self.editor.as_ref().is_some_and(|e| e.hold.id == id) {
            self.editor = None;
        }
        self.holds.retain(|h| h.id != id);
        self.releasing = None;
        self.stale = true;
    }

    /// Why a release was refused: the form stays as typed, and what is held is listed again.
    pub fn release_failed(&mut self, e: String) {
        let id = self.releasing.take();
        match self.editor.as_mut().filter(|f| Some(&f.hold.id) == id.as_ref()) {
            Some(form) => form.error = Some(e),
            None => self.notice = Some(format!("Couldn't let it go: {e}")),
        }
        self.stale = true;
    }
}

fn button<S: Streams>(key: &str, label: &str, help: &str, t: Theme, press: impl Fn(&mut S) + 'static) -> El {
    row()
        .key(key.to_owned())
        .role("button")
        .label(label.to_owned())
        .help(help.to_owned())
        .h(22.0)
        .px(8.0)
        .center_y()
        .radius(radius::SM)
        .fill(t.control_off)
        .hover(t.hover)
        .on_press(press)
        .child(text(label.to_owned()).font(type_::LABEL).color(t.text))
}

/// One of the form's two modes for a held request: pressed while it is the one.
fn mode_button<S: Streams>(key: &str, label: &str, help: &str, on: bool, mode: Mode, t: Theme) -> El {
    row()
        .key(key.to_owned())
        .role("button")
        .label(label.to_owned())
        .help(help.to_owned())
        .checked(on)
        .h(22.0)
        .px(8.0)
        .center_y()
        .radius(radius::SM)
        .fill(if on { tok::accent(0, true) } else { t.control_off })
        .hover(t.hover)
        .on_press(move |s: &mut S| {
            if let Some(e) = s.requests().paused.editor.as_mut() {
                e.mode = mode;
                e.error = None;
            }
        })
        .child(text(label.to_owned()).font(type_::LABEL).color(t.text))
}

fn field<S: Streams>(
    key: &str,
    label: &str,
    edit: &TextEdit,
    lines: bool,
    get: impl for<'a> Fn(&'a mut Editor) -> &'a mut TextEdit + Copy + 'static,
    t: Theme,
) -> El {
    let input = rune::text_input(edit, type_::MONO_CAPTION)
        .key(format!("paused-field-{key}"))
        .label(label.to_owned())
        .color(t.text)
        .w_full()
        .on_edit(move |s: &mut S| get(s.requests().paused.editor.as_mut().expect("the form is open")));
    let input = if lines { rune::auto_grow(input, LINES.0, LINES.1).key(format!("paused-scroll-{key}")) } else { input.single_line() };
    let boxed = col().key(format!("paused-box-{key}")).w_full().px(6.0).py(3.0).radius(radius::SM).fill(t.control_off).child(input);
    col().w_full().gap(2.0).child(text(label.to_owned()).font(type_::LABEL).color(t.text_secondary)).child(boxed)
}

fn note(key: &str, line: &str, t: Theme) -> El {
    text(line.to_owned()).key(key.to_owned()).font(type_::LABEL).color(t.text_secondary).wrap()
}

fn form<S: Streams>(e: &Editor, t: Theme) -> El {
    let h = &e.hold;
    let what = match h.stage {
        Stage::Request => "request",
        Stage::Response => "response",
    };
    let mut c = col().key("paused-fields").w_full().gap(4.0);
    let answer = |c: El| {
        c.child(field::<S>("status", "Status", &e.status, false, |e| &mut e.status, t).w(80.0))
            .child(field::<S>(
                "response-headers",
                "Response headers, Name: value a line",
                &e.response_headers,
                true,
                |e| &mut e.response_headers,
                t,
            ))
            .child(field::<S>("body", "Response body", &e.body, true, |e| &mut e.body, t))
    };
    match (h.stage, e.mode) {
        (Stage::Request, mode) => {
            c = c.child(
                row()
                    .key("paused-modes")
                    .gap(4.0)
                    .child(mode_button::<S>(
                        "paused-mode-forward",
                        "Send to server",
                        "The server gets the request, with the path and headers below",
                        mode == Mode::Forward,
                        Mode::Forward,
                        t,
                    ))
                    .child(mode_button::<S>(
                        "paused-mode-answer",
                        "Answer here",
                        "The app gets the answer below; the server never hears of the request",
                        mode == Mode::Answer,
                        Mode::Answer,
                        t,
                    )),
            );
            c = match mode {
                Mode::Forward => c.child(field::<S>("path", "Path", &e.path, false, |e| &mut e.path, t)).child(field::<S>(
                    "request-headers",
                    "Request headers, Name: value a line",
                    &e.request_headers,
                    true,
                    |e| &mut e.request_headers,
                    t,
                )),
                Mode::Answer => answer(c),
            };
            c = c.child(note("paused-no-request-body", NO_REQUEST_BODY, t));
        }
        (Stage::Response, _) => {
            c = answer(c).child(note("paused-response-body-note", RESPONSE_BODY_NOTE, t));
        }
    }
    if let Some(err) = &e.error {
        c = c.child(text(err.clone()).key("paused-form-error").font(type_::LABEL).color(tok::accent(2, true)).wrap());
    }
    let id = h.id.clone();
    col()
        .key("paused-form")
        .w_full()
        .gap(4.0)
        .child(text(format!("EDIT {} · {what} held by {}", h.id, h.breakpoint)).font(type_::SECTION).color(t.text_secondary).truncate())
        .child(text(h.summary()).font(type_::MONO_CAPTION).color(t.text).wrap_anywhere())
        .child(c.shrink().max_h(FIELDS_MAX_H).scroll(rune::ScrollSpec { stick_bottom: false }))
        .child(
            row()
                .key("paused-form-actions")
                .w_full()
                .gap(6.0)
                .child(button::<S>(
                    "paused-send",
                    "Continue",
                    "Let it go with these edits (as it was, when nothing changed)",
                    t,
                    |s: &mut S| {
                        s.requests().paused.submit();
                    },
                ))
                .child(button::<S>("paused-form-drop", "Drop", DROP_HELP, t, move |s: &mut S| s.requests().paused.drop_hold(&id)))
                .child(button::<S>("paused-cancel", "Cancel", "Close the form; it stays held", t, |s: &mut S| {
                    s.requests().paused.editor = None;
                })),
        )
}

/// The section above the requests table: each hold with Edit, Continue and Drop, and the form.
pub fn view<S: Streams>(p: &Paused, t: Theme) -> El {
    let title = match (p.holds.len(), p.breakpoints) {
        (0, _) => "PAUSED".to_owned(),
        (n, b) => format!("PAUSED ({n}) · {b} breakpoint{}", if b == 1 { "" } else { "s" }),
    };
    let mut c = col().key("paused").w_full().gap(4.0).child(text(title).font(type_::SECTION).color(t.text_secondary));
    if let Some(e) = &p.error {
        c = c.child(text(format!("Paused requests: {e}")).key("paused-error").font(type_::LABEL).color(tok::accent(2, true)).wrap());
    }
    if let Some(n) = &p.notice {
        c = c.child(note("paused-notice", n, t));
    }
    if p.holds.is_empty() && p.error.is_none() {
        c = c.child(note("paused-empty", "Nothing is held now", t));
    }
    for (i, h) in p.holds.iter().enumerate() {
        let stage = match h.stage {
            Stage::Request => "Request",
            Stage::Response => "Response",
        };
        let (edit_id, go_id, drop_id) = (h.id.clone(), h.id.clone(), h.id.clone());
        let busy = p.releasing.as_deref() == Some(h.id.as_str());
        let mut line = row()
            .key(format!("paused-hold-{i}"))
            .w_full()
            .gap(6.0)
            .center_y()
            .child(text(h.id.clone()).font(type_::MONO_CAPTION).color(t.text).w(28.0))
            .child(
                row().px(5.0).h(18.0).center_y().radius(radius::SM).fill(t.control_off).child(text(stage).font(type_::LABEL).color(t.text)),
            )
            .child(text(h.summary()).font(type_::MONO_CAPTION).color(t.text_secondary).grow(1.0).min_w(0.0).truncate())
            .child(text(if busy { "letting go…".to_owned() } else { h.remaining() }).font(type_::LABEL).color(t.text_secondary));
        if !busy {
            line = line
                .child(button::<S>(&format!("paused-edit-{i}"), "Edit", "Edit it before it goes on", t, move |s: &mut S| {
                    s.requests().paused.edit(&edit_id);
                }))
                .child(button::<S>(&format!("paused-continue-{i}"), "Continue", CONTINUE_HELP, t, move |s: &mut S| {
                    s.requests().paused.resume(&go_id);
                }))
                .child(button::<S>(&format!("paused-drop-{i}"), "Drop", DROP_HELP, t, move |s: &mut S| {
                    s.requests().paused.drop_hold(&drop_id);
                }));
        }
        c = c.child(line);
    }
    if let Some(e) = &p.editor {
        c = c.child(form::<S>(e, t));
    }
    c
}

#[cfg(test)]
mod tests {
    use super::*;

    fn listing() -> Value {
        json!({
            "paused": [
                {"id": "p1", "breakpoint": "pay", "stage": "request", "method": "POST", "host": "api.example.com", "path": "/v1/pay",
                 "request_headers": [["content-type", "application/json"], ["authorization", "[redacted]"], ["content-length", "42"], ["x-a", "1"]],
                 "held_ms": 6000, "timeout_ms": 30000, "remaining_ms": 24000},
                {"id": "p2", "breakpoint": "me", "stage": "response", "method": "GET", "host": "api.example.com", "path": "/v1/me",
                 "request_headers": [], "status": 200,
                 "response_headers": [["content-type", "application/json"], ["set-cookie", "a=1"], ["set-cookie", "b=2"], ["transfer-encoding", "chunked"]],
                 "held_ms": 1000, "timeout_ms": 10000, "remaining_ms": 8500},
            ],
            "breakpoints": [{"id": "pay"}, {"id": "me"}],
            "inspecting": true,
        })
    }

    fn listed() -> Paused {
        let mut p = Paused::default();
        p.listed(&listing());
        p
    }

    #[test]
    fn a_listing_reads_each_hold() {
        let p = listed();
        assert_eq!(p.breakpoints, 2);
        assert_eq!(p.holds.len(), 2);
        let (a, b) = (&p.holds[0], &p.holds[1]);
        assert_eq!((a.id.as_str(), a.stage, a.status), ("p1", Stage::Request, None));
        assert_eq!((b.stage, b.status), (Stage::Response, Some(200)));
        assert_eq!(a.summary(), "POST api.example.com/v1/pay");
        assert_eq!(b.summary(), "GET api.example.com/v1/me → 200");
        assert_eq!((a.remaining(), b.remaining()), ("24 s left".to_owned(), "9 s left".to_owned()));
        assert!(Hold::parse(&json!({"id": "x", "stage": "sideways"})).is_none());
    }

    #[test]
    fn the_form_hides_framing_and_changes_nothing_until_edited() {
        let p = listed();
        let e = Editor::new(&p.holds[0]);
        assert!(!e.request_headers.text.contains("content-length"), "{}", e.request_headers.text);
        assert!(e.request_headers.text.contains("authorization: [redacted]"));
        assert_eq!(e.edit(), Ok(None), "an untouched request goes as it was");
        let e = Editor::new(&p.holds[1]);
        assert!(!e.response_headers.text.contains("transfer-encoding"));
        assert_eq!(e.status.text, "200");
        assert_eq!(e.body.text, "", "a held response's body isn't listed");
        assert_eq!(e.edit(), Ok(None), "an untouched response goes as it was");
    }

    #[test]
    fn a_forwarded_request_sends_only_what_changed() {
        let p = listed();
        let mut e = Editor::new(&p.holds[0]);
        e.path = TextEdit::new("/v2/pay");
        e.request_headers = TextEdit::new("content-type: text/plain\nauthorization: [redacted]\nx-new: yes");
        assert_eq!(
            e.edit(),
            Ok(Some(json!({"rewrite_request": {
                "path": "/v2/pay",
                "set_headers": [["content-type", "text/plain"], ["x-new", "yes"]],
                "remove_headers": ["x-a"],
            }})))
        );
        e.path = TextEdit::new("no slash");
        assert!(e.edit().unwrap_err().contains("Path"));
        e.path = TextEdit::new("/v1/pay");
        e.request_headers = TextEdit::new("authorization: [redacted]\nauthorization: Bearer x");
        assert!(e.edit().unwrap_err().contains("authorization"), "a changed redacted header needs its value typed");
    }

    #[test]
    fn an_answer_replaces_the_server() {
        let p = listed();
        let mut e = Editor::new(&p.holds[0]);
        e.mode = Mode::Answer;
        e.status = TextEdit::new("402");
        e.response_headers = TextEdit::new("Content-Type: application/json");
        e.body = TextEdit::new("{\"error\":\"card declined\"}");
        assert_eq!(
            e.edit(),
            Ok(Some(
                json!({"respond": {"status": 402, "headers": [["Content-Type", "application/json"]], "body": "{\"error\":\"card declined\"}"}})
            ))
        );
        e.status = TextEdit::new("101");
        assert!(e.edit().unwrap_err().contains("Status"));
    }

    #[test]
    fn a_response_edit_sets_status_headers_and_body() {
        let p = listed();
        let mut e = Editor::new(&p.holds[1]);
        e.status = TextEdit::new("500");
        e.response_headers = TextEdit::new("content-type: application/json\nset-cookie: a=1");
        e.body = TextEdit::new("oops");
        assert_eq!(
            e.edit(),
            Ok(Some(json!({"rewrite_response": {"status": 500, "set_headers": [["set-cookie", "a=1"]], "body": "oops"}}))),
            "set-cookie's values changed, so both are set as listed now"
        );
        e.response_headers = TextEdit::new("content-length: 3");
        assert!(e.edit().unwrap_err().contains("set by the proxy"));
        e.response_headers = TextEdit::new("bad name: x");
        assert!(e.edit().unwrap_err().contains("isn't a header name"));
        e.response_headers = TextEdit::new("no colon");
        assert!(e.edit().unwrap_err().contains("colon"));
    }

    #[test]
    fn drop_answers_in_the_holds_place() {
        let mut p = listed();
        p.drop_hold("p1");
        let (id, edit) = p.take_release_request().expect("a release");
        assert_eq!((id.as_str(), edit.as_ref().map(|e| e["respond"]["status"].clone())), ("p1", Some(json!(502))));
        p.drop_hold("p2");
        let (_, edit) = p.take_release_request().expect("a release");
        assert_eq!(edit.expect("an edit")["rewrite_response"]["body"], DROPPED_BODY);
        p.drop_hold("p9");
        assert_eq!(p.take_release_request(), None, "nothing held as p9: nothing to drop");
    }

    #[test]
    fn continue_releases_once_and_the_answer_lists_again() {
        let mut p = listed();
        p.resume("p1");
        assert_eq!(p.releasing.as_deref(), Some("p1"));
        assert_eq!(p.take_release_request(), Some(("p1".into(), None)));
        assert_eq!(p.take_release_request(), None);
        p.released(&json!({"released": "p1", "stage": "request", "edited": false}));
        assert_eq!(p.notice.as_deref(), Some("p1 let go, as it was"));
        assert!(p.releasing.is_none() && p.holds.len() == 1);
        assert!(p.take_list_request() && !p.take_list_request());
    }

    #[test]
    fn a_dropped_hold_says_dropped_and_an_edited_one_still_says_edited() {
        let mut p = listed();
        p.drop_hold("p1");
        assert!(p.take_release_request().is_some());
        p.released(&json!({"released": "p1", "edited": true}));
        assert_eq!(p.notice.as_deref(), Some("p1 let go, dropped"));
        p.release("p2", Some(json!({"rewrite_response": {"status": 503}})));
        p.released(&json!({"released": "p2", "edited": true}));
        assert_eq!(p.notice.as_deref(), Some("p2 let go, edited"));
    }

    #[test]
    fn the_form_submits_its_edit_or_says_why_not() {
        let mut p = listed();
        p.edit("p2");
        p.editor.as_mut().expect("form").status = TextEdit::new("nope");
        p.submit();
        assert!(p.editor.as_ref().and_then(|e| e.error.as_deref()).is_some_and(|e| e.contains("Status")));
        assert_eq!(p.take_release_request(), None);
        p.editor.as_mut().expect("form").status = TextEdit::new("503");
        p.submit();
        let (id, edit) = p.take_release_request().expect("released");
        assert_eq!((id.as_str(), edit), ("p2", Some(json!({"rewrite_response": {"status": 503}}))));
        p.release_failed("`p2` timed out".into());
        assert!(p.editor.as_ref().and_then(|e| e.error.as_deref()).is_some_and(|e| e.contains("timed out")), "the form keeps it");
        assert!(p.take_list_request());
        p.released(&json!({"released": "p2", "edited": true}));
        assert!(p.editor.is_none() && p.notice.as_deref() == Some("p2 let go, edited"));
    }

    #[test]
    fn a_form_whose_hold_ran_out_closes_and_says_so() {
        let mut p = listed();
        p.edit("p1");
        let mut later = listing();
        later["paused"].as_array_mut().expect("list").remove(0);
        p.listed(&later);
        assert!(p.editor.is_none());
        assert!(p.notice.as_deref().is_some_and(|n| n.starts_with("p1 isn't held")));
        p.off();
        assert!(p.holds.is_empty() && p.breakpoints == 0);
    }
}
