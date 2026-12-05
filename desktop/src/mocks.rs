//! The Network pane's mock editor (#708): the device's mock rules (`network_mocks`) listed under
//! the requests table, a form to create one from a captured request (status, headers, body, delay)
//! or edit one that is there, and Remove. Saving or removing is one rule's add, update or remove,
//! sent as the list it makes from the listing the editor read, with that listing as `expect`
//! (`network_mock`'s compare-and-set): rules another client changed since, or a listing that never
//! answered, can't be overwritten with a list built from a stale view. It changes what the
//! device's apps get and closes their open connections, so it asks first ([`apply_tool`]). A response a rule decided says so in the table and the detail
//! (`Request::mocked`).
//!
//! A rule is kept as the JSON the API gave, and the form changes only the fields it shows: a rule
//! with a query match or a rewrite (made with the CLI or a rules file) survives an edit here.

use rune::tok::{self, Theme, radius, type_};
use rune::{El, TextEdit, col, row, text};
use serde_json::{Value, json};

use crate::debug::DebugAction;
use crate::requests::{Request, Streams};

/// What the question says before a rule set goes live: it changes what the device's apps are
/// answered, and `network_mock`'s Danger class asks first.
pub const CHANGES_TRAFFIC: &str =
    "Matching requests from the device's apps get these answers instead of the server's, and their open connections close.";

/// The longest delay a rule takes (`network_mock`'s limit).
const MAX_DELAY_MS: u64 = 120_000;

/// How many lines a headers or body field shows: at least, then at most before it scrolls.
const LINES: (usize, usize) = (2, 6);

/// The most height the form's fields take before they scroll, so Save and Cancel under them stay
/// in view and the request table keeps its place (#1204).
const FIELDS_MAX_H: f32 = 300.0;

/// Headers a prefilled answer leaves out: the proxy sets the framing itself, a captured body is
/// already decoded, and the rest describe the one response the origin gave (when, how old, which
/// version), not what a rule should answer.
const FRAMING: [&str; 15] = [
    "content-length",
    "transfer-encoding",
    "content-encoding",
    "connection",
    "keep-alive",
    "proxy-connection",
    "te",
    "trailer",
    "upgrade",
    "content-range",
    "date",
    "age",
    "etag",
    "last-modified",
    "via",
];

/// Whether `file` is simee's own rules file (`inspect/mocks/<device>.json`, where `network_mock`
/// writes the rules it is given), which the editor saves to and so isn't a file to warn about.
fn is_own_file(file: &str) -> bool {
    let mut parts = std::path::Path::new(file).components().rev().skip(1);
    let dir = parts.next().and_then(|c| c.as_os_str().to_str());
    let parent = parts.next().and_then(|c| c.as_os_str().to_str());
    (parent, dir) == (Some("inspect"), Some("mocks"))
}

/// The mock rules of the device on the stage, and the form being filled.
#[derive(Default)]
pub struct Mocks {
    /// Whether the section is open under the table.
    pub open: bool,
    /// The rules the proxy follows, as it listed them.
    pub rules: Vec<Value>,
    /// Whether a listing has answered since the device was chosen and the last one didn't fail:
    /// until then `rules` is a guess, and Save and Remove stay dimmed.
    pub loaded: bool,
    /// The file they come from, when a rules file (not simee's own) is followed.
    pub file: Option<String>,
    /// Why the listing or the last save failed.
    pub error: Option<String>,
    /// Why the last save was refused when no form was open (Remove): kept until the next save,
    /// since the listing it asks for answers over `error`.
    pub refused: Option<String>,
    /// What the last save did.
    pub notice: Option<String>,
    pub editor: Option<Editor>,
    /// The next poll lists the rules again.
    stale: bool,
    /// The next poll sets these (the person said yes), against the listing they were built from.
    want_set: Option<(Vec<Value>, Vec<Value>)>,
}

impl Mocks {
    /// Opens or closes the section; opening lists the rules.
    pub fn toggle(&mut self) {
        self.open = !self.open;
        self.stale |= self.open;
    }

    /// Opens a blank form, or one filled from a captured request (the response it had).
    pub fn create(&mut self, from: Option<&Request>) {
        self.open = true;
        self.stale = true;
        self.editor = Some(from.map_or_else(Editor::blank, Editor::from_request));
    }

    /// Opens the form on rule `id`.
    pub fn edit(&mut self, id: &str) {
        if let Some(rule) = self.rules.iter().find(|r| rule_id(r) == id) {
            self.editor = Some(Editor::from_rule(rule));
        }
    }

    /// The rules once rule `id` is gone.
    pub fn without(&self, id: &str) -> Vec<Value> {
        self.rules.iter().filter(|r| rule_id(r) != id).cloned().collect()
    }

    /// The rules once `rule` is in: it takes the place of the rule it replaces, else goes last.
    pub fn with(&self, rule: Value, replaces: Option<&str>) -> Vec<Value> {
        let (mut rules, mut placed) = (Vec::new(), false);
        for r in &self.rules {
            let name = rule_id(r);
            if Some(name) == replaces || name == rule_id(&rule) {
                if !placed {
                    rules.push(rule.clone());
                    placed = true;
                }
            } else {
                rules.push(r.clone());
            }
        }
        if !placed {
            rules.push(rule);
        }
        rules
    }

    /// Queues `rules` for the next poll (`network_mock`), refused there unless the proxy still
    /// follows `expect`, the listing they were built from.
    pub fn apply(&mut self, rules: Vec<Value>, expect: Vec<Value>) {
        self.notice = None;
        self.refused = None;
        self.want_set = Some((rules, expect));
    }

    /// Whether the window should list the rules now, once, while the section is open.
    pub fn take_list_request(&mut self) -> bool {
        std::mem::take(&mut self.stale) && self.open
    }

    /// The rules the window should set now, once.
    pub fn take_set_request(&mut self) -> Option<(Vec<Value>, Vec<Value>)> {
        self.want_set.take()
    }

    /// `network_mocks`' answer.
    pub fn listed(&mut self, v: &Value) {
        self.rules = v["rules"].as_array().cloned().unwrap_or_default();
        self.loaded = true;
        self.file = v["file"].as_str().filter(|f| !is_own_file(f)).map(str::to_owned);
        self.error = v["error"].as_str().map(str::to_owned);
    }

    /// `network_mock`'s answer: the form closes and the list is read again.
    pub fn applied(&mut self, v: &Value) {
        let n = v["rules"].as_u64().unwrap_or(0);
        self.notice = Some(format!("{n} mock rule{} set", if n == 1 { "" } else { "s" }));
        self.error = None;
        self.refused = None;
        self.editor = None;
        self.stale = true;
        // What was listed is what this save replaced.
        self.loaded = false;
    }

    /// Why a listing failed: what is shown is no basis for a change until one answers.
    pub fn failed(&mut self, e: String) {
        self.error = Some(e);
        self.loaded = false;
    }

    /// Why a save was refused (or failed): the form stays as typed, and the rules are listed
    /// again, since the likeliest cause is that they changed under it.
    pub fn set_failed(&mut self, e: String) {
        match self.editor.as_mut() {
            // On the form, where the next listing's answer doesn't clear it.
            Some(form) => form.error = Some(e),
            None => self.refused = Some(e),
        }
        self.loaded = false;
        self.stale = true;
    }
}

/// A rule's id.
fn rule_id(r: &Value) -> &str {
    r["id"].as_str().unwrap_or_default()
}

/// One line saying what a rule does: its match, then its answer.
pub fn summary(r: &Value) -> String {
    let m = &r["match"];
    let part = |k: &str| m[k].as_str().filter(|s| !s.is_empty());
    let target = format!("{} {}{}", part("method").unwrap_or("any"), part("host").unwrap_or("*"), part("path").unwrap_or("/*"));
    let does = if let Some(s) = r["respond"].get("status").and_then(Value::as_u64).or_else(|| r["respond"].is_object().then_some(200)) {
        format!("→ {s}")
    } else if r.get("rewrite_request").is_some() || r.get("rewrite_response").is_some() {
        "→ rewrite".to_owned()
    } else {
        String::new()
    };
    match r["delay_ms"].as_u64().filter(|d| *d > 0) {
        Some(d) => format!("{target} {does} · {d} ms"),
        None => format!("{target} {does}"),
    }
}

/// The form: one field per thing a rule says, over the rule it started from.
pub struct Editor {
    /// The rule being edited as the API had it (`{}` for a new one): what the form doesn't show stays.
    base: Value,
    /// The id the rule had, when it is an edit (an id typed over it renames it).
    pub replaces: Option<String>,
    pub id: TextEdit,
    pub method: TextEdit,
    pub host: TextEdit,
    pub path: TextEdit,
    pub status: TextEdit,
    pub delay: TextEdit,
    /// `Name: value`, a line each.
    pub headers: TextEdit,
    pub body: TextEdit,
    /// Why Save refused.
    pub error: Option<String>,
    /// A note on how the form was filled (a body that couldn't be copied).
    pub note: Option<String>,
}

impl Editor {
    fn blank() -> Editor {
        Editor {
            base: json!({}),
            replaces: None,
            id: TextEdit::new("mock-1"),
            method: TextEdit::new(""),
            host: TextEdit::new(""),
            path: TextEdit::new(""),
            status: TextEdit::new("200"),
            delay: TextEdit::new(""),
            headers: TextEdit::new(""),
            body: TextEdit::new(""),
            error: None,
            note: None,
        }
    }

    /// The form for an existing rule.
    pub fn from_rule(rule: &Value) -> Editor {
        let m = &rule["match"];
        let get = |v: &Value| TextEdit::new(v.as_str().unwrap_or_default());
        let headers = rule["respond"]["headers"]
            .as_array()
            .map(|h| h.iter().filter_map(|p| Some(format!("{}: {}", p[0].as_str()?, p[1].as_str()?))).collect::<Vec<_>>().join("\n"))
            .unwrap_or_default();
        let body = match &rule["respond"]["body"] {
            Value::Null => String::new(),
            Value::String(s) => s.clone(),
            other => other.to_string(),
        };
        let file_note = rule["respond"]
            .get("body_file")
            .map(|f| format!("The body is read from {}; a body typed here replaces it", f.as_str().unwrap_or("a file")));
        Editor {
            base: rule.clone(),
            replaces: Some(rule_id(rule).to_owned()),
            id: get(&rule["id"]),
            method: get(&m["method"]),
            host: get(&m["host"]),
            path: get(&m["path"]),
            status: TextEdit::new(rule["respond"]["status"].as_u64().unwrap_or(200).to_string()),
            delay: TextEdit::new(rule["delay_ms"].as_u64().filter(|d| *d > 0).map(|d| d.to_string()).unwrap_or_default()),
            headers: TextEdit::new(headers),
            body: TextEdit::new(body),
            error: None,
            note: file_note,
        }
    }

    /// The form for a rule that answers `r` as it was answered: its method, host and path (the
    /// query left out, so the rule fits any), status, headers and body.
    pub fn from_request(r: &Request) -> Editor {
        let path = r.path.as_deref().map(|p| p.split('?').next().unwrap_or(p).to_owned()).unwrap_or_default();
        let name = format!("mock-{}", r.seq().unwrap_or(r.id));
        let headers = r
            .response_headers
            .iter()
            .filter(|(n, v)| !FRAMING.contains(&n.to_ascii_lowercase().as_str()) && !n.starts_with(':') && v != "[redacted]")
            .map(|(n, v)| format!("{n}: {v}"))
            .collect::<Vec<_>>()
            .join("\n");
        let (body, note) = match r.response_body.as_ref() {
            // As captured, byte for byte: the Response tab's pretty-printing is for reading.
            Some(b) => match sim_core::http_body::decode_body(b.content_type.as_deref(), &b.bytes(), b.truncated) {
                Some(t) if !b.truncated => (t, None),
                Some(t) => (t, Some("The captured body was cut short: edit it before saving".to_owned())),
                None if sim_core::http_body::kind(b.content_type.as_deref()) == sim_core::http_body::Kind::Binary => {
                    (String::new(), Some("The captured body is binary: it isn't copied".to_owned()))
                }
                None => (String::new(), Some("The captured body isn't readable as text in its charset: it isn't copied".to_owned())),
            },
            None => (String::new(), Some("Select the request's Response tab first to copy its body".to_owned())),
        };
        let mut e = Editor::blank();
        e.id = TextEdit::new(name);
        e.method = TextEdit::new(r.method.clone());
        e.host = TextEdit::new(r.host.clone());
        e.path = TextEdit::new(path);
        e.status = TextEdit::new(r.status.filter(|s| *s > 0).unwrap_or(200).to_string());
        e.headers = TextEdit::new(headers);
        e.body = TextEdit::new(body);
        e.note = note;
        e
    }

    /// The rule the form says, or why it can't be one.
    pub fn rule(&self) -> Result<Value, String> {
        let id = self.id.text.trim();
        if id.is_empty() {
            return Err("Give the rule an id".into());
        }
        let status: u16 =
            self.status.text.trim().parse().ok().filter(|s| (100..=599).contains(s)).ok_or("Status is a number from 100 to 599")?;
        let delay: u64 = match self.delay.text.trim() {
            "" => 0,
            d => d.parse().ok().filter(|d| *d <= MAX_DELAY_MS).ok_or("Delay is milliseconds, up to 120000")?,
        };
        let mut headers = Vec::new();
        for line in self.headers.text.lines().map(str::trim).filter(|l| !l.is_empty()) {
            let (n, v) = line.split_once(':').ok_or_else(|| format!("Header `{line}` needs a colon: Name: value"))?;
            if n.trim().is_empty() {
                return Err(format!("Header `{line}` has no name"));
            }
            headers.push(json!([n.trim(), v.trim()]));
        }
        let mut rule = self.base.clone();
        let obj = rule.as_object_mut().ok_or("The rule isn't an object")?;
        obj.insert("id".into(), json!(id));
        let m = obj.entry("match").or_insert_with(|| json!({}));
        for (key, field) in [("method", &self.method), ("host", &self.host), ("path", &self.path)] {
            match field.text.trim() {
                "" => drop(m.as_object_mut().map(|o| o.remove(key))),
                v if key == "method" => drop(m.as_object_mut().map(|o| o.insert(key.into(), json!(v.to_ascii_uppercase())))),
                v => drop(m.as_object_mut().map(|o| o.insert(key.into(), json!(v)))),
            }
        }
        if m.as_object().is_some_and(|o| o.is_empty()) {
            obj.remove("match");
        }
        let respond = obj.entry("respond").or_insert_with(|| json!({}));
        if let Some(o) = respond.as_object_mut() {
            o.insert("status".into(), json!(status));
            o.insert("headers".into(), Value::Array(headers));
            if self.body.text.is_empty() {
                o.remove("body");
            } else {
                o.insert("body".into(), json!(self.body.text));
                o.remove("body_file");
            }
        }
        if delay > 0 {
            obj.insert("delay_ms".into(), json!(delay));
        } else {
            obj.remove("delay_ms");
        }
        Ok(rule)
    }
}

/// The question before a rule set goes live, with Yes setting `rules` if the proxy still follows
/// `expect` (`network_mock`).
pub fn apply_tool(about: String, rules: Vec<Value>, expect: Vec<Value>) -> crate::tools::Tool {
    let mut tool =
        crate::tools::Tool::new("network_mock", "mock-apply", "Set mock rules").about(about).acts(DebugAction::MockSet(rules, expect));
    (tool.destructive, tool.consequence) = (true, CHANGES_TRAFFIC);
    tool
}

/// What Remove's question says: the opposite of [`CHANGES_TRAFFIC`].
pub const REMOVES_ANSWERS: &str = "Requests this rule answered go to the server again, and the device's open connections close.";

/// The question before a rule is removed, with Yes setting `rules` (the list without it) if the
/// proxy still follows `expect`.
pub fn remove_tool(id: &str, rules: Vec<Value>, expect: Vec<Value>) -> crate::tools::Tool {
    let mut tool = apply_tool(format!("Remove mock rule {id}"), rules, expect);
    tool.consequence = REMOVES_ANSWERS;
    tool
}

/// A button that does nothing, and says why, while `why` has a reason.
fn gated_button<S: Streams>(key: &str, label: &str, why: Option<&'static str>, t: Theme, press: impl Fn(&mut S) + 'static) -> El {
    let Some(why) = why else { return button::<S>(key, label, t, press) };
    row()
        .key(key.to_owned())
        .role("button")
        .label(label.to_owned())
        .help(why.to_owned())
        .h(22.0)
        .px(8.0)
        .center_y()
        .radius(radius::SM)
        .fill(t.control_off)
        .child(text(label.to_owned()).font(type_::LABEL).color(t.text_secondary))
}

/// Why Save and Remove are dimmed before the rules have been listed.
const NOT_LISTED: &str = "The device's mock rules haven't been listed yet: a change made now could delete rules this window hasn't seen";

fn gate(m: &Mocks) -> Option<&'static str> {
    (!m.loaded).then_some(NOT_LISTED)
}

fn button<S: Streams>(key: &str, label: &str, t: Theme, press: impl Fn(&mut S) + 'static) -> El {
    row()
        .key(key.to_owned())
        .role("button")
        .label(label.to_owned())
        .h(22.0)
        .px(8.0)
        .center_y()
        .radius(radius::SM)
        .fill(t.control_off)
        .hover(t.hover)
        .on_press(press)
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
        .key(format!("mock-field-{key}"))
        .label(label.to_owned())
        .color(t.text)
        .w_full()
        .on_edit(move |s: &mut S| get(s.requests().mocks.editor.as_mut().expect("the form is open")));
    // A multi-line field is as tall as its text up to a few lines, then scrolls inside its own
    // box: its text never runs over the rows under it (#1204).
    let input = if lines { rune::auto_grow(input, LINES.0, LINES.1).key(format!("mock-scroll-{key}")) } else { input.single_line() };
    let boxed = col().key(format!("mock-box-{key}")).w_full().px(6.0).py(3.0).radius(radius::SM).fill(t.control_off).child(input);
    col().w_full().gap(2.0).child(text(label.to_owned()).font(type_::LABEL).color(t.text_secondary)).child(boxed)
}

fn form<S: Streams>(m: &Mocks, e: &Editor, t: Theme) -> El {
    let mut c = col().key("mock-fields").w_full().gap(4.0);
    if let Some(n) = &e.note {
        c = c.child(text(n.clone()).key("mock-form-note").font(type_::LABEL).color(t.text_secondary).wrap());
    }
    c = c
        .child(field::<S>("id", "Id", &e.id, false, |e| &mut e.id, t))
        .child(
            row()
                .w_full()
                .gap(6.0)
                .child(field::<S>("method", "Method (any)", &e.method, false, |e| &mut e.method, t).w(80.0))
                .child(field::<S>("host", "Host (any, * matches a run)", &e.host, false, |e| &mut e.host, t).grow(1.0).min_w(0.0)),
        )
        .child(field::<S>("path", "Path (any)", &e.path, false, |e| &mut e.path, t))
        .child(
            row()
                .w_full()
                .gap(6.0)
                .child(field::<S>("status", "Status", &e.status, false, |e| &mut e.status, t).w(80.0))
                .child(field::<S>("delay", "Delay in ms", &e.delay, false, |e| &mut e.delay, t).grow(1.0).min_w(0.0)),
        )
        .child(field::<S>("headers", "Response headers, Name: value a line", &e.headers, true, |e| &mut e.headers, t))
        .child(field::<S>("body", "Response body", &e.body, true, |e| &mut e.body, t));
    if let Some(err) = &e.error {
        c = c.child(text(err.clone()).key("mock-form-error").font(type_::LABEL).color(tok::accent(2, true)).wrap());
    }
    col()
        .key("mock-form")
        .w_full()
        .gap(4.0)
        .child(text("MOCK RULE").font(type_::SECTION).color(t.text_secondary))
        .child(c.shrink().max_h(FIELDS_MAX_H).scroll(rune::ScrollSpec { stick_bottom: false }))
        .child(
            row()
                .key("mock-form-actions")
                .w_full()
                .gap(6.0)
                .child(gated_button::<S>("mock-save", "Save", gate(m), t, move |s: &mut S| {
                    let mocks = &mut s.requests().mocks;
                    if !mocks.loaded {
                        return;
                    }
                    let Some(e) = mocks.editor.as_mut() else { return };
                    match e.rule() {
                        Ok(rule) => {
                            e.error = None;
                            let (replaces, name) = (e.replaces.clone(), rule_id(&rule).to_owned());
                            let set = mocks.with(rule, replaces.as_deref());
                            let (basis, was) = (mocks.rules.clone(), mocks.rules.len());
                            let about = format!(
                                "Set mock rule {name} ({} rule{} in all, was {was})",
                                set.len(),
                                if set.len() == 1 { "" } else { "s" }
                            );
                            s.ask_first(apply_tool(about, set, basis));
                        }
                        Err(why) => e.error = Some(why),
                    }
                }))
                .child(button::<S>("mock-cancel", "Cancel", t, |s: &mut S| s.requests().mocks.editor = None)),
        )
}

/// The section under the table: the rules (each with Edit and Remove), New, and the form.
pub fn view<S: Streams>(m: &Mocks, t: Theme) -> El {
    let mut c = col().key("mocks").w_full().gap(4.0).child(
        row()
            .w_full()
            .gap(6.0)
            .center_y()
            .child(text("MOCK RULES").font(type_::SECTION).color(t.text_secondary).grow(1.0))
            .child(button::<S>("mock-new", "New", t, |s: &mut S| s.requests().mocks.create(None))),
    );
    if let Some(f) = &m.file {
        c = c.child(
            text(format!("Rules come from {f}; saving here replaces them with simee's own"))
                .key("mocks-file")
                .font(type_::LABEL)
                .color(t.text_secondary)
                .wrap_anywhere(),
        );
    }
    if let Some(e) = &m.refused {
        c = c.child(text(format!("Mock rules: {e}")).key("mocks-refused").font(type_::LABEL).color(tok::accent(2, true)).wrap());
    }
    if let Some(e) = &m.error {
        c = c.child(text(format!("Mock rules: {e}")).key("mocks-error").font(type_::LABEL).color(tok::accent(2, true)).wrap());
    }
    if let Some(n) = &m.notice {
        c = c.child(text(n.clone()).key("mocks-notice").font(type_::LABEL).color(t.text_secondary));
    }
    if m.rules.is_empty() {
        c = c.child(
            text("No mock rules: New, or Mock in a request's detail, makes one")
                .key("mocks-empty")
                .font(type_::LABEL)
                .color(t.text_secondary)
                .wrap(),
        );
    }
    for (i, r) in m.rules.iter().enumerate() {
        let id = rule_id(r).to_owned();
        let (edit_id, remove_id) = (id.clone(), id.clone());
        c = c.child(
            row()
                .key(format!("mock-rule-{i}"))
                .w_full()
                .gap(6.0)
                .center_y()
                .child(text(id.clone()).font(type_::MONO_CAPTION).color(t.text).w(90.0).min_w(0.0).truncate())
                .child(text(summary(r)).font(type_::MONO_CAPTION).color(t.text_secondary).grow(1.0).min_w(0.0).truncate())
                .child(button::<S>(&format!("mock-edit-{i}"), "Edit", t, move |s: &mut S| s.requests().mocks.edit(&edit_id)))
                .child(gated_button::<S>(&format!("mock-remove-{i}"), "Remove", gate(m), t, move |s: &mut S| {
                    let mocks = &s.requests().mocks;
                    if !mocks.loaded {
                        return;
                    }
                    let (set, basis) = (mocks.without(&remove_id), mocks.rules.clone());
                    s.ask_first(remove_tool(&remove_id, set, basis));
                })),
        );
    }
    if let Some(e) = &m.editor {
        c = c.child(form::<S>(m, e, t));
    }
    c
}

#[cfg(test)]
mod tests {
    use super::*;

    fn editor_from(rule: Value) -> Editor {
        Editor::from_rule(&rule)
    }

    #[test]
    fn a_form_makes_the_rule_the_api_takes() {
        let mut e = Editor::blank();
        e.id = TextEdit::new("feed");
        e.method = TextEdit::new("get");
        e.host = TextEdit::new("api.example.com");
        e.path = TextEdit::new("/v1/feed");
        e.status = TextEdit::new("503");
        e.delay = TextEdit::new("250");
        e.headers = TextEdit::new("Content-Type: application/json\n\n X-Mock :  yes ");
        e.body = TextEdit::new("{\"error\":true}");
        assert_eq!(
            e.rule().unwrap(),
            json!({
                "id": "feed",
                "match": {"method": "GET", "host": "api.example.com", "path": "/v1/feed"},
                "respond": {"status": 503, "headers": [["Content-Type", "application/json"], ["X-Mock", "yes"]], "body": "{\"error\":true}"},
                "delay_ms": 250,
            })
        );
    }

    #[test]
    fn a_form_refuses_what_the_api_would() {
        let bad = |f: &dyn Fn(&mut Editor)| {
            let mut e = Editor::blank();
            f(&mut e);
            e.rule().unwrap_err()
        };
        assert!(bad(&|e| e.id = TextEdit::new("  ")).contains("id"));
        assert!(bad(&|e| e.status = TextEdit::new("99")).contains("Status"));
        assert!(bad(&|e| e.status = TextEdit::new("ok")).contains("Status"));
        assert!(bad(&|e| e.delay = TextEdit::new("120001")).contains("Delay"));
        assert!(bad(&|e| e.headers = TextEdit::new("no colon here")).contains("colon"));
        assert!(bad(&|e| e.headers = TextEdit::new(": value")).contains("no name"));
    }

    #[test]
    fn editing_keeps_what_the_form_doesnt_show() {
        let rule = json!({
            "id": "slow",
            "match": {"host": "a.com", "query": [["page", "2"]], "headers": [["x-a", "b*"]]},
            "respond": {"status": 200, "body_file": "/tmp/b.json"},
            "delay_ms": 10,
        });
        let mut e = editor_from(rule);
        assert_eq!(e.replaces.as_deref(), Some("slow"));
        assert!(e.note.as_deref().unwrap().contains("/tmp/b.json"));
        e.status = TextEdit::new("201");
        e.delay = TextEdit::new("");
        let out = e.rule().unwrap();
        assert_eq!(out["match"]["query"], json!([["page", "2"]]));
        assert_eq!(out["match"]["headers"], json!([["x-a", "b*"]]));
        assert_eq!(out["respond"]["status"], 201);
        assert_eq!(out["respond"]["body_file"], "/tmp/b.json", "an empty body leaves the file");
        assert!(out.get("delay_ms").is_none(), "a cleared delay is gone");
        e.body = TextEdit::new("typed");
        let out = e.rule().unwrap();
        assert_eq!(out["respond"]["body"], "typed");
        assert!(out["respond"].get("body_file").is_none(), "a typed body replaces the file");
    }

    #[test]
    fn rules_are_replaced_in_place_added_last_and_removed_by_id() {
        let mut m = Mocks::default();
        m.listed(&json!({"rules": [{"id": "a", "respond": {}}, {"id": "b", "respond": {}}], "file": null, "error": null}));
        let named = |id: &str| json!({"id": id, "respond": {"status": 404}});
        let ids = |v: Vec<Value>| v.iter().map(|r| rule_id(r).to_owned()).collect::<Vec<_>>();
        assert_eq!(ids(m.with(named("a"), Some("a"))), ["a", "b"]);
        assert_eq!(m.with(named("a"), Some("a"))[0]["respond"]["status"], 404);
        assert_eq!(ids(m.with(named("c"), None)), ["a", "b", "c"]);
        assert_eq!(ids(m.with(named("z"), Some("a"))), ["z", "b"], "a rename keeps the place");
        assert_eq!(ids(m.with(named("b"), Some("a"))), ["b"], "renaming onto another rule replaces it");
        assert_eq!(ids(m.without("a")), ["b"]);
    }

    #[test]
    fn listing_and_saving_ask_the_window_once() {
        let mut m = Mocks::default();
        assert!(!m.take_list_request(), "closed: nothing to list");
        m.toggle();
        assert!(m.take_list_request());
        assert!(!m.take_list_request());
        m.apply(vec![json!({"id": "a"})], vec![]);
        assert_eq!(m.take_set_request().map(|r| r.0.len()), Some(1));
        assert_eq!(m.take_set_request(), None);
        m.editor = Some(Editor::blank());
        m.applied(&json!({"rules": 1}));
        assert!(m.editor.is_none() && m.take_list_request(), "a save closes the form and lists again");
        assert_eq!(m.notice.as_deref(), Some("1 mock rule set"));
    }

    #[test]
    fn changes_wait_for_a_listing_and_a_refusal_lists_again() {
        let mut m = Mocks::default();
        assert!(!m.loaded, "nothing listed: no basis");
        m.listed(&json!({"rules": [{"id": "a"}]}));
        assert!(m.loaded);
        m.failed("proxy gone".into());
        assert!(!m.loaded && m.rules.len() == 1, "the rules shown stay, but are no basis");
        m.listed(&json!({"rules": []}));
        m.toggle();
        assert!(m.take_list_request());
        m.editor = Some(Editor::blank());
        m.apply(vec![json!({"id": "n"})], vec![]);
        assert_eq!(m.take_set_request(), Some((vec![json!({"id": "n"})], vec![])), "the basis goes with the list");
        m.set_failed("the mock rules changed since they were read".into());
        assert!(
            m.editor.as_ref().is_some_and(|f| f.error.as_deref().is_some_and(|e| e.contains("changed since"))),
            "the form keeps what was typed, and says why"
        );
        assert!(!m.loaded && m.take_list_request(), "the rules are listed again");
        m.listed(&json!({"rules": [{"id": "theirs"}]}));
        assert!(m.loaded && m.rules.len() == 1);
        m.applied(&json!({"rules": 2}));
        assert!(!m.loaded, "what was listed is what the save replaced");
    }

    #[test]
    fn a_refused_remove_keeps_its_error_through_the_listing_that_follows() {
        let mut m = Mocks::default();
        m.listed(&json!({"rules": [{"id": "a"}]}));
        m.apply(vec![], vec![json!({"id": "a"})]);
        m.set_failed("the mock rules changed since they were read".into());
        assert!(m.editor.is_none());
        m.listed(&json!({"rules": [{"id": "a"}, {"id": "b"}]}));
        assert!(m.refused.as_deref().is_some_and(|e| e.contains("changed since")), "the next poll cleared the refusal");
        m.apply(vec![], vec![]);
        assert!(m.refused.is_none(), "a new save clears it");
    }

    #[test]
    fn saving_asks_first_as_a_traffic_change() {
        let tool = apply_tool("x".into(), vec![], vec![]);
        assert!(tool.destructive);
        assert_eq!(tool.consequence, CHANGES_TRAFFIC);
        assert_eq!(tool.id, "network_mock");
    }

    #[test]
    fn a_summary_says_what_matches_and_what_answers() {
        let r = json!({"id": "a", "match": {"method": "GET", "host": "h.com", "path": "/x"}, "respond": {"status": 500}, "delay_ms": 30});
        assert_eq!(summary(&r), "GET h.com/x → 500 · 30 ms");
        assert_eq!(summary(&json!({"id": "b", "respond": {}})), "any */* → 200");
        assert_eq!(summary(&json!({"id": "c", "rewrite_request": {"path": "/y"}})), "any */* → rewrite");
    }

    /// A request answered with `body`, as the editor sees it once its bodies are loaded.
    fn answered(headers: &[(&str, &str)], body: Option<sim_netshape::capture::Body>) -> Request {
        use sim_netshape::proxy::Flow;
        let flow = Flow {
            seq: 7,
            method: "GET".into(),
            host: "h.com".into(),
            path: Some("/x?q=1".into()),
            status: Some(200),
            inspect: Some("decrypted".into()),
            response_headers: headers.iter().map(|(n, v)| ((*n).to_owned(), (*v).to_owned())).collect(),
            ..Flow::default()
        };
        let mut st = crate::requests::Stream::default();
        st.merge_flows(std::slice::from_ref(&flow));
        let id = st.selection().map_or_else(|| 0, |r| r.id);
        st.select(if id == 0 { 1 } else { id });
        let seq = st.selection().and_then(Request::seq).unwrap_or(7);
        st.attach_bodies(seq, Ok(Some(&Flow { response_body: body, ..flow })));
        st.selection().cloned().expect("selected")
    }

    fn body(content_type: &str, data: &str) -> sim_netshape::capture::Body {
        sim_netshape::capture::Body {
            content_type: Some(content_type.into()),
            size: data.len() as u64,
            encoding: "utf8".into(),
            data: data.into(),
            ..Default::default()
        }
    }

    #[test]
    fn a_json_body_is_copied_as_captured_not_pretty_printed() {
        let raw = r#"{"z":1,"a":[1,2]}"#;
        let e = Editor::from_request(&answered(&[], Some(body("application/json", raw))));
        assert_eq!(e.body.text, raw);
        assert_eq!(e.rule().unwrap()["respond"]["body"], raw);
    }

    #[test]
    fn a_rule_from_a_response_leaves_its_per_response_headers() {
        let hs = [
            ("Date", "Fri, 04 Dec 2026 10:00:00 GMT"),
            ("Content-Length", "17"),
            ("Transfer-Encoding", "chunked"),
            ("Connection", "close"),
            ("ETag", "\"abc\""),
            ("Last-Modified", "Thu, 03 Dec 2026 10:00:00 GMT"),
            ("Age", "12"),
            ("Content-Type", "application/json"),
            ("Cache-Control", "no-store"),
        ];
        let e = Editor::from_request(&answered(&hs, None));
        assert_eq!(e.headers.text, "Content-Type: application/json\nCache-Control: no-store");
    }

    #[test]
    fn html_is_text_and_only_real_binary_is_called_binary() {
        let html = Editor::from_request(&answered(&[], Some(body("text/html; charset=utf-8", "<p>hi</p>"))));
        assert_eq!((html.body.text.as_str(), html.note), ("<p>hi</p>", None));
        let mut bad = body("text/html", "");
        bad.encoding = "base64".into();
        bad.data = "/////w==".into();
        let e = Editor::from_request(&answered(&[], Some(bad)));
        assert!(e.body.text.is_empty() && e.note.as_deref().is_some_and(|n| !n.contains("binary")), "{:?}", e.note);
        let mut png = body("image/png", "");
        png.encoding = "base64".into();
        png.data = "iVBORw0KGgo=".into();
        let e = Editor::from_request(&answered(&[], Some(png)));
        assert!(e.note.as_deref().is_some_and(|n| n.contains("binary")));
    }

    #[test]
    fn simees_own_rules_file_is_not_warned_about() {
        let mut m = Mocks::default();
        m.listed(&json!({"rules": [], "file": "/home/u/.simee/inspect/mocks/DEV-1.json"}));
        assert_eq!(m.file, None);
        m.listed(&json!({"rules": [], "file": "/home/u/rules/mocks/DEV-1.json"}));
        assert_eq!(m.file.as_deref(), Some("/home/u/rules/mocks/DEV-1.json"), "another file named mocks");
        m.listed(&json!({"rules": [], "file": "/tmp/mine.json"}));
        assert!(m.file.is_some());
    }

    #[test]
    fn removing_asks_with_its_own_wording() {
        let tool = remove_tool("a", vec![], vec![json!({"id": "a"})]);
        assert!(tool.destructive && tool.about.contains("Remove mock rule a"));
        assert_eq!(tool.consequence, REMOVES_ANSWERS);
        assert_ne!(tool.consequence, CHANGES_TRAFFIC);
        assert!(!tool.question().contains("get these answers"));
        assert_eq!(tool.id, "network_mock");
    }
}
