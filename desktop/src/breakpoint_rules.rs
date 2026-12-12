//! The Network pane's breakpoint rules (#1866): the device's breakpoints (`network_paused`'s
//! `breakpoints`) listed under the toolbar, a form to make one (from scratch, or from a captured
//! request's method, host and path) or edit one that is there, and Remove. Saving or removing
//! sends the whole list it makes from the listing the editor read (`network_breakpoints {rules}`),
//! checked first as the proxy checks it (`sim_netshape::breakpoint::Breakpoints::new`). A change
//! lets go of whatever is held and closes the device's open connections, so it asks first
//! ([`apply_tool`]). What the rules hold shows in [`crate::breakpoints`]' paused view.
//!
//! A rule is kept as the JSON the API gave, and the form changes only the fields edited, as
//! [`crate::mocks`]' editor does.
//!
//! `network_breakpoints` has no compare-and-set (`network_mock`'s `expect`): Save and Remove wait
//! for a listing, and every answer lists again, but a client that changes the rules between the
//! listing and the save is overwritten.

use rune::tok::{self, Theme, radius, type_};
use rune::{El, TextEdit, col, row, text};
use serde_json::{Value, json};
use sim_netshape::breakpoint::{Breakpoint, Breakpoints, DEFAULT_TIMEOUT_MS, MAX_TIMEOUT_MS};

use crate::debug::DebugAction;
use crate::icons;
use crate::requests::{Request, Streams};

/// What the question says before a rule set goes live.
pub const HOLDS_TRAFFIC: &str = "Matching requests from the device's apps are held until you let them go or their timeout runs out. \
     Anything held now goes on as it was, and the device's open connections close.";

/// What Remove's question says.
pub const STOPS_HOLDING: &str =
    "Requests this breakpoint held go on unheld. Anything held now goes on as it was, and the device's open connections close.";

/// Why Save and Remove are dimmed before the rules have been listed.
const NOT_LISTED: &str =
    "The device's breakpoints haven't been listed yet: a change made now could delete breakpoints this window hasn't seen";

/// What the section says while the proxy isn't inspecting.
pub const NOT_INSPECTING: &str = "Breakpoints act on what inspection decrypts or watches: they apply once Inspect HTTPS is on";

/// How many lines a query or headers field shows: at least, then at most before it scrolls.
const LINES: (usize, usize) = (2, 6);

/// The most height the form's fields take before they scroll, so Save and Cancel stay in view.
const FIELDS_MAX_H: f32 = 300.0;

/// The device's breakpoints, and the form being filled.
#[derive(Default)]
pub struct BreakpointRules {
    /// Whether the section is open under the toolbar.
    pub open: bool,
    /// The breakpoints the proxy follows, as it listed them.
    pub rules: Vec<Value>,
    /// Whether a listing has answered since the device was chosen or the last change: until then
    /// `rules` is no basis for one, and Save and Remove stay dimmed.
    pub loaded: bool,
    /// Whether the proxy inspects, as the last listing said.
    pub inspecting: Option<bool>,
    /// Why the listing failed.
    pub error: Option<String>,
    /// Why the last change was refused when no form was open (Remove).
    pub refused: Option<String>,
    /// What the last change did.
    pub notice: Option<String>,
    pub editor: Option<Editor>,
    /// The next poll lists the rules again.
    stale: bool,
    /// The next poll sets these (the person said yes).
    want_set: Option<Vec<Value>>,
    /// The rules a pending confirmation was built from: Yes is refused if `rules` differ by then.
    asked_from: Option<Vec<Value>>,
}

impl BreakpointRules {
    /// Opens or closes the section; opening lists the rules.
    pub fn toggle(&mut self) {
        self.open = !self.open;
        self.stale |= self.open;
    }

    /// Opens a blank form, or one matching a captured request's method, host and path.
    pub fn create(&mut self, from: Option<&Request>) {
        self.open = true;
        self.stale = true;
        let mut e = Editor::blank(&self.rules);
        if let Some(r) = from {
            e.method = TextEdit::new(r.method.clone());
            e.host = TextEdit::new(r.host.clone());
            e.path = TextEdit::new(r.path.as_deref().map(|p| p.split('?').next().unwrap_or(p).to_owned()).unwrap_or_default());
        }
        self.editor = Some(e);
    }

    /// Opens a form that holds every request to a captured request's host, whatever the method and
    /// path (the row menu's Break on this host).
    pub fn create_for_host(&mut self, from: &Request) {
        self.create(Some(from));
        if let Some(e) = &mut self.editor {
            e.method = TextEdit::default();
            e.path = TextEdit::default();
        }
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
    /// An id another rule has is refused: it would silently replace that rule.
    pub fn with(&self, rule: Value, replaces: Option<&str>) -> Result<Vec<Value>, String> {
        let id = rule_id(&rule).to_owned();
        if Some(id.as_str()) != replaces && self.rules.iter().any(|r| rule_id(r) == id) {
            return Err(format!("A breakpoint with id `{id}` already exists: pick another id, or edit that one"));
        }
        let (mut rules, mut placed) = (Vec::new(), false);
        for r in &self.rules {
            if Some(rule_id(r)) == replaces {
                rules.push(rule.clone());
                placed = true;
            } else {
                rules.push(r.clone());
            }
        }
        if !placed {
            rules.push(rule);
        }
        Ok(rules)
    }

    /// Remembers the listing a confirmation is about to be built from.
    pub fn asking(&mut self) {
        self.asked_from = Some(self.rules.clone());
    }

    /// Queues `rules` for the next poll (`network_breakpoints`), unless the listing they were
    /// made from is gone: a stale list would undo what changed since.
    pub fn apply(&mut self, rules: Vec<Value>) {
        self.notice = None;
        self.refused = None;
        if self.asked_from.take().is_some_and(|from| from != self.rules) {
            self.refused = Some("The breakpoints changed while you were deciding: nothing was set, try again".into());
            return;
        }
        self.loaded = false;
        self.want_set = Some(rules);
    }

    /// Whether the window should list the rules now, once, while the section is open.
    pub fn take_list_request(&mut self) -> bool {
        std::mem::take(&mut self.stale) && self.open
    }

    /// The rules the window should set now, once.
    pub fn take_set_request(&mut self) -> Option<Vec<Value>> {
        self.want_set.take()
    }

    /// `network_paused`'s answer: its `breakpoints` and `inspecting`.
    pub fn listed(&mut self, v: &Value) {
        let Some(rules) = v["breakpoints"].as_array() else { return };
        self.rules = rules.clone();
        self.loaded = true;
        self.inspecting = v["inspecting"].as_bool();
        self.error = None;
    }

    /// `network_breakpoints`' answer: the form closes and the list is read again.
    pub fn applied(&mut self, v: &Value) {
        let n = v["rules"].as_u64().unwrap_or(0);
        self.notice = Some(format!("{n} breakpoint{} set", if n == 1 { "" } else { "s" }));
        self.inspecting = v["inspecting"].as_bool().or(self.inspecting);
        self.error = None;
        self.refused = None;
        self.editor = None;
        self.stale = true;
        self.loaded = false;
    }

    /// Why a listing failed: what is shown is no basis for a change until one answers.
    pub fn failed(&mut self, e: String) {
        if self.open {
            self.error = Some(e);
        }
        self.loaded = false;
    }

    /// Why a save was refused: the form stays as typed, and the rules are listed again.
    pub fn set_failed(&mut self, e: String) {
        match self.editor.as_mut() {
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

/// One line saying what a rule holds: the stage, the match, and the timeout when it isn't 30 s.
pub fn summary(r: &Value) -> String {
    let m = &r["match"];
    let part = |k: &str| m[k].as_str().filter(|s| !s.is_empty());
    let stage = if r["on"] == "response" { "response" } else { "request" };
    let mut line = format!("{stage} · {} {}{}", part("method").unwrap_or("any"), part("host").unwrap_or("*"), part("path").unwrap_or("/*"));
    let extra = m["query"].as_array().map_or(0, Vec::len) + m["headers"].as_array().map_or(0, Vec::len);
    if extra > 0 {
        line.push_str(&format!(" +{extra}"));
    }
    if let Some(ms) = r["timeout_ms"].as_u64().filter(|ms| *ms != DEFAULT_TIMEOUT_MS) {
        line.push_str(&format!(" · {} s", ms.div_ceil(1000)));
    }
    line
}

/// Which message a breakpoint holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum On {
    Request,
    Response,
}

/// The form: one field per thing a breakpoint says, over the rule it started from.
pub struct Editor {
    /// The rule being edited as the API had it (`{}` for a new one): what the form doesn't show stays.
    base: Value,
    /// The id the rule had, when it is an edit (an id typed over it renames it).
    pub replaces: Option<String>,
    pub id: TextEdit,
    pub on: On,
    pub method: TextEdit,
    pub host: TextEdit,
    pub path: TextEdit,
    /// `name=pattern`, a line each.
    pub query: TextEdit,
    /// `Name: pattern`, a line each.
    pub headers: TextEdit,
    /// Milliseconds; empty is the proxy's default.
    pub timeout: TextEdit,
    /// Why Save refused.
    pub error: Option<String>,
}

/// `[[name, value], …]` as lines joined by `sep`.
fn pair_lines(v: &Value, sep: &str) -> String {
    v.as_array()
        .map(|a| a.iter().filter_map(|p| Some(format!("{}{sep}{}", p[0].as_str()?, p[1].as_str()?))).collect::<Vec<_>>().join("\n"))
        .unwrap_or_default()
}

/// Lines split at `sep` into `[name, value]` pairs, or why a line isn't one.
fn parse_pairs(text: &str, sep: char, what: &str, shape: &str) -> Result<Vec<Value>, String> {
    let mut out = Vec::new();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let (n, v) = line.split_once(sep).ok_or_else(|| format!("{what} `{line}` needs a `{sep}`: {shape}"))?;
        if n.trim().is_empty() {
            return Err(format!("{what} `{line}` has no name"));
        }
        // The name is trimmed; the pattern keeps its own spaces, but for the one a header's
        // `Name: pattern` writes after the colon.
        let v = if sep == ':' { v.strip_prefix(' ').unwrap_or(v) } else { v };
        out.push(json!([n.trim(), v.trim_end_matches(['\r', '\n'])]));
    }
    Ok(out)
}

impl Editor {
    /// A new rule's form, named so it doesn't take an existing rule's place.
    fn blank(rules: &[Value]) -> Editor {
        let id = (1..).map(|n| format!("bp-{n}")).find(|id| !rules.iter().any(|r| rule_id(r) == id)).unwrap_or_default();
        Editor {
            base: json!({}),
            replaces: None,
            id: TextEdit::new(id),
            on: On::Request,
            method: TextEdit::new(""),
            host: TextEdit::new(""),
            path: TextEdit::new(""),
            query: TextEdit::new(""),
            headers: TextEdit::new(""),
            timeout: TextEdit::new(""),
            error: None,
        }
    }

    /// The form for an existing rule.
    pub fn from_rule(rule: &Value) -> Editor {
        let m = &rule["match"];
        let get = |v: &Value| TextEdit::new(v.as_str().unwrap_or_default());
        Editor {
            base: rule.clone(),
            replaces: Some(rule_id(rule).to_owned()),
            id: get(&rule["id"]),
            on: if rule["on"] == "response" { On::Response } else { On::Request },
            method: get(&m["method"]),
            host: get(&m["host"]),
            path: get(&m["path"]),
            query: TextEdit::new(pair_lines(&m["query"], "=")),
            headers: TextEdit::new(pair_lines(&m["headers"], ": ")),
            timeout: TextEdit::new(
                rule["timeout_ms"].as_u64().filter(|t| *t != DEFAULT_TIMEOUT_MS).map(|t| t.to_string()).unwrap_or_default(),
            ),
            error: None,
        }
    }

    /// The rule the form says, checked as the proxy checks one, or why it can't be one.
    pub fn rule(&self) -> Result<Value, String> {
        let id = self.id.text.trim();
        if id.is_empty() {
            return Err("Give the breakpoint an id".into());
        }
        let timeout: Option<u64> = match self.timeout.text.trim() {
            "" => None,
            t => Some(
                t.parse()
                    .ok()
                    .filter(|t| (1..=MAX_TIMEOUT_MS).contains(t))
                    .ok_or_else(|| format!("Timeout is milliseconds, 1 to {MAX_TIMEOUT_MS}"))?,
            ),
        };
        let query = parse_pairs(&self.query.text, '=', "Query parameter", "name=pattern")?;
        let headers = parse_pairs(&self.headers.text, ':', "Header", "Name: pattern")?;
        let mut rule = self.base.clone();
        let obj = rule.as_object_mut().ok_or("The breakpoint isn't an object")?;
        obj.insert("id".into(), json!(id));
        match self.on {
            On::Response => drop(obj.insert("on".into(), json!("response"))),
            On::Request => drop(obj.remove("on")),
        }
        let m = obj.entry("match").or_insert_with(|| json!({}));
        let Some(mo) = m.as_object_mut() else { return Err("The breakpoint's match isn't an object".into()) };
        for (key, field) in [("method", &self.method), ("host", &self.host), ("path", &self.path)] {
            match field.text.trim() {
                "" => drop(mo.remove(key)),
                v if key == "method" => drop(mo.insert(key.into(), json!(v.to_ascii_uppercase()))),
                v => drop(mo.insert(key.into(), json!(v))),
            }
        }
        for (key, list) in [("query", query), ("headers", headers)] {
            if list.is_empty() {
                mo.remove(key);
            } else {
                mo.insert(key.into(), Value::Array(list));
            }
        }
        if mo.is_empty() {
            obj.remove("match");
        }
        match timeout {
            Some(t) => drop(obj.insert("timeout_ms".into(), json!(t))),
            None => drop(obj.remove("timeout_ms")),
        }
        let parsed: Breakpoint = serde_json::from_value(rule.clone()).map_err(|e| format!("Not a breakpoint: {e}"))?;
        parsed.check()?;
        Ok(rule)
    }
}

/// Why `rules` can't be set, as the proxy would refuse them (ids unique, at most so many).
pub fn check_list(rules: &[Value]) -> Result<(), String> {
    let list: Vec<Breakpoint> =
        serde_json::from_value(Value::Array(rules.to_vec())).map_err(|e| format!("Not a list of breakpoints: {e}"))?;
    Breakpoints::new(list).map(drop)
}

/// The `network_breakpoints` parameters that set `rules`.
pub fn params(rules: &[Value]) -> Value {
    json!({"rules": rules})
}

/// The question before a rule set goes live, with Yes setting `rules` (`network_breakpoints`).
pub fn apply_tool(about: String, rules: Vec<Value>) -> crate::tools::Tool {
    let mut tool = crate::tools::Tool::new("network_breakpoints", "breakpoints-apply", "Set breakpoints")
        .about(about)
        .acts(DebugAction::BreakpointSet(rules));
    (tool.destructive, tool.consequence) = (true, HOLDS_TRAFFIC);
    tool
}

/// The question before a rule is removed, with Yes setting `rules` (the list without it).
pub fn remove_tool(id: &str, rules: Vec<Value>) -> crate::tools::Tool {
    let mut tool = apply_tool(format!("Remove breakpoint {id}"), rules);
    tool.consequence = STOPS_HOLDING;
    tool
}

/// The toggle beside the search: the section of breakpoint rules, with how many in its tooltip.
pub fn toggle_button<S: Streams>(b: &BreakpointRules, t: Theme) -> El {
    let help = match b.rules.len() {
        0 => "Breakpoints: list, add, edit and remove the rules that hold the device's requests or responses".to_owned(),
        n => format!("Breakpoints ({n}): list, add, edit and remove the rules that hold the device's requests or responses"),
    };
    crate::view::toggle_button("requests-breakpoints", &icons::PAUSE, "Breakpoints", b.open, None, t)
        .help(help)
        .h(24.0)
        .on_press(|s: &mut S| s.requests().breakpoint_rules.toggle())
}

fn gate(b: &BreakpointRules) -> Option<&'static str> {
    (!b.loaded).then_some(NOT_LISTED)
}

fn button<S: Streams>(key: &str, label: &str, why: Option<&'static str>, t: Theme, press: impl Fn(&mut S) + 'static) -> El {
    let b =
        row().key(key.to_owned()).role("button").label(label.to_owned()).h(22.0).px(8.0).center_y().radius(radius::SM).fill(t.control_off);
    match why {
        Some(why) => b.help(why.to_owned()).child(text(label.to_owned()).font(type_::LABEL).color(t.text_secondary)),
        None => b.hover(t.hover).on_press(press).child(text(label.to_owned()).font(type_::LABEL).color(t.text)),
    }
}

/// One of the two stages: pressed while it is the one.
fn on_button<S: Streams>(key: &str, label: &str, help: &str, on: bool, which: On, t: Theme) -> El {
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
            if let Some(e) = s.requests().breakpoint_rules.editor.as_mut() {
                e.on = which;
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
        .key(format!("bp-rule-field-{key}"))
        .label(label.to_owned())
        .color(t.text)
        .w_full()
        .on_edit(move |s: &mut S| get(s.requests().breakpoint_rules.editor.as_mut().expect("the form is open")));
    // A multi-line field grows to a few lines, then scrolls inside a viewport keyed for it, so
    // automation tells each field's scroll area apart.
    let input = if lines { rune::auto_grow(input, LINES.0, LINES.1).key(format!("bp-rule-scroll-{key}")) } else { input.single_line() };
    let boxed = col().key(format!("bp-rule-box-{key}")).w_full().px(6.0).py(3.0).radius(radius::SM).fill(t.control_off).child(input);
    col().w_full().gap(2.0).child(text(label.to_owned()).font(type_::LABEL).color(t.text_secondary)).child(boxed)
}

fn form<S: Streams>(b: &BreakpointRules, e: &Editor, t: Theme) -> El {
    let mut c = col()
        .key("bp-rule-fields")
        .w_full()
        .gap(4.0)
        .child(field::<S>("id", "Id", &e.id, false, |e| &mut e.id, t))
        .child(
            row()
                .key("bp-rule-on")
                .gap(4.0)
                .child(on_button::<S>(
                    "bp-rule-on-request",
                    "Hold the request",
                    "Hold a matching request before the server hears of it",
                    e.on == On::Request,
                    On::Request,
                    t,
                ))
                .child(on_button::<S>(
                    "bp-rule-on-response",
                    "Hold the response",
                    "Hold the server's response to a matching request before the app gets it",
                    e.on == On::Response,
                    On::Response,
                    t,
                )),
        )
        .child(
            row()
                .w_full()
                .gap(6.0)
                .child(field::<S>("method", "Method (any)", &e.method, false, |e| &mut e.method, t).w(80.0))
                .child(field::<S>("host", "Host (any, * matches a run)", &e.host, false, |e| &mut e.host, t).grow(1.0).min_w(0.0)),
        )
        .child(field::<S>("path", "Path (any, * matches a run)", &e.path, false, |e| &mut e.path, t))
        .child(field::<S>("query", "Query parameters, name=pattern a line", &e.query, true, |e| &mut e.query, t))
        .child(field::<S>("headers", "Request headers, Name: pattern a line", &e.headers, true, |e| &mut e.headers, t))
        .child(field::<S>("timeout", &format!("Timeout in ms (default {DEFAULT_TIMEOUT_MS})"), &e.timeout, false, |e| &mut e.timeout, t));
    if let Some(err) = &e.error {
        c = c.child(text(err.clone()).key("bp-rule-form-error").font(type_::LABEL).color(tok::accent(2, true)).wrap());
    }
    col()
        .key("bp-rule-form")
        .w_full()
        .gap(4.0)
        .child(text("BREAKPOINT").font(type_::SECTION).color(t.text_secondary))
        .child(c.shrink().max_h(FIELDS_MAX_H).scroll(rune::ScrollSpec { stick_bottom: false }))
        .child(
            row()
                .key("bp-rule-form-actions")
                .w_full()
                .gap(6.0)
                .child(button::<S>("bp-rule-save", "Save", gate(b), t, |s: &mut S| save(s)))
                .child(button::<S>("bp-rule-cancel", "Cancel", None, t, |s: &mut S| s.requests().breakpoint_rules.editor = None)),
        )
}

/// Save: the list the form makes, checked, then asked about; or the form says why not.
fn save<S: Streams>(s: &mut S) {
    let b = &mut s.requests().breakpoint_rules;
    if !b.loaded {
        return;
    }
    let Some(e) = b.editor.as_ref() else { return };
    let made = e.rule().and_then(|rule| {
        let name = rule_id(&rule).to_owned();
        let set = b.with(rule, e.replaces.as_deref())?;
        check_list(&set)?;
        Ok((name, set))
    });
    match made {
        Ok((name, set)) => {
            let was = b.rules.len();
            if let Some(e) = b.editor.as_mut() {
                e.error = None;
            }
            let about =
                format!("Set breakpoint {name} ({} breakpoint{} in all, was {was})", set.len(), if set.len() == 1 { "" } else { "s" });
            s.requests().breakpoint_rules.asking();
            s.ask_first(apply_tool(about, set));
        }
        Err(why) => {
            if let Some(e) = b.editor.as_mut() {
                e.error = Some(why);
            }
        }
    }
}

/// The section under the toolbar: the rules (each with Edit and Remove), New, and the form.
pub fn view<S: Streams>(b: &BreakpointRules, t: Theme) -> El {
    let mut c = col().key("bp-rules").w_full().gap(4.0).child(
        row()
            .w_full()
            .gap(6.0)
            .center_y()
            .child(text("BREAKPOINTS").font(type_::SECTION).color(t.text_secondary).grow(1.0))
            .child(button::<S>("bp-rule-new", "New", None, t, |s: &mut S| s.requests().breakpoint_rules.create(None))),
    );
    let line = |key: &str, s: String, color| text(s).key(key.to_owned()).font(type_::LABEL).color(color).wrap();
    if b.inspecting == Some(false) {
        c = c.child(line("bp-rules-not-inspecting", NOT_INSPECTING.to_owned(), t.text_secondary));
    }
    if let Some(e) = &b.refused {
        c = c.child(line("bp-rules-refused", format!("Breakpoints: {e}"), tok::accent(2, true)));
    }
    if let Some(e) = &b.error {
        c = c.child(line("bp-rules-error", format!("Breakpoints: {e}"), tok::accent(2, true)));
    }
    if let Some(n) = &b.notice {
        c = c.child(line("bp-rules-notice", n.clone(), t.text_secondary));
    }
    if b.rules.is_empty() {
        c = c.child(line("bp-rules-empty", "No breakpoints: New, or Break in a request's detail, makes one".to_owned(), t.text_secondary));
    }
    for (i, r) in b.rules.iter().enumerate() {
        let id = rule_id(r).to_owned();
        let (edit_id, remove_id) = (id.clone(), id.clone());
        c = c.child(
            row()
                .key(format!("bp-rule-{i}"))
                .w_full()
                .gap(6.0)
                .center_y()
                .child(text(id).font(type_::MONO_CAPTION).color(t.text).w(90.0).min_w(0.0).truncate())
                .child(text(summary(r)).font(type_::MONO_CAPTION).color(t.text_secondary).grow(1.0).min_w(0.0).truncate())
                .child(button::<S>(&format!("bp-rule-edit-{i}"), "Edit", None, t, move |s: &mut S| {
                    s.requests().breakpoint_rules.edit(&edit_id);
                }))
                .child(button::<S>(&format!("bp-rule-remove-{i}"), "Remove", gate(b), t, move |s: &mut S| {
                    let b = &s.requests().breakpoint_rules;
                    if !b.loaded {
                        return;
                    }
                    let set = b.without(&remove_id);
                    s.requests().breakpoint_rules.asking();
                    s.ask_first(remove_tool(&remove_id, set));
                })),
        );
    }
    if let Some(e) = &b.editor {
        c = c.child(form::<S>(b, e, t));
    }
    c
}

/// The listing the scenes and tests start from: two breakpoints, one on responses.
fn sample_listing() -> Value {
    json!({
        "paused": [],
        "breakpoints": [
            {"id": "pay", "match": {"method": "POST", "host": "api.example.com", "path": "/v1/pay"}},
            {"id": "me", "on": "response", "match": {"path": "/v1/me", "headers": [["authorization", "*"]]}, "timeout_ms": 60000},
        ],
        "inspecting": true,
    })
}

/// `network-breakpoints`: the section open with two breakpoints listed and the form filled from
/// the selected request.
pub(crate) fn network_breakpoints_scene(s: &mut crate::State) {
    crate::requests::network_inspected_scene(s);
    let st = &mut s.debug.requests;
    st.breakpoint_rules.listed(&sample_listing());
    let row = st.selection().cloned();
    st.breakpoint_rules.create(row.as_ref());
    let _ = st.breakpoint_rules.take_list_request();
}

/// `network-breakpoints-edit`: the form on the response breakpoint, its match headers in a
/// multi-line field.
pub(crate) fn network_breakpoints_edit_scene(s: &mut crate::State) {
    crate::requests::network_inspected_scene(s);
    let st = &mut s.debug.requests;
    st.breakpoint_rules.listed(&sample_listing());
    st.breakpoint_rules.open = true;
    st.breakpoint_rules.edit("me");
}

/// This module's headless scenes.
pub static SCENES: &[crate::Scene] =
    &[("network-breakpoints", network_breakpoints_scene), ("network-breakpoints-edit", network_breakpoints_edit_scene)];

#[cfg(test)]
mod tests {
    use super::*;

    fn listed() -> BreakpointRules {
        let mut b = BreakpointRules::default();
        b.listed(&sample_listing());
        b
    }

    #[test]
    fn a_form_makes_the_breakpoint_the_api_takes() {
        let mut e = Editor::blank(&[]);
        assert_eq!(e.id.text, "bp-1");
        e.on = On::Response;
        e.method = TextEdit::new("post");
        e.host = TextEdit::new("api.example.com");
        e.path = TextEdit::new("/v1/pay");
        e.query = TextEdit::new("page=2\n\n sort = * ");
        e.headers = TextEdit::new("Authorization: Bearer *\nx-a:1");
        e.timeout = TextEdit::new("45000");
        let rule = e.rule().unwrap();
        assert_eq!(
            rule,
            json!({
                "id": "bp-1",
                "on": "response",
                "match": {"method": "POST", "host": "api.example.com", "path": "/v1/pay",
                          "query": [["page", "2"], ["sort", " * "]], "headers": [["Authorization", "Bearer *"], ["x-a", "1"]]},
                "timeout_ms": 45000,
            })
        );
        // What the editor sends is exactly `network_breakpoints {rules}` with the list it makes.
        let b = listed();
        let set = b.with(rule.clone(), None).unwrap();
        assert_eq!(params(&set), json!({"rules": [b.rules[0].clone(), b.rules[1].clone(), rule]}));
        assert_eq!(check_list(&set), Ok(()));
    }

    #[test]
    fn a_blank_form_holds_every_request_by_default() {
        let e = Editor::blank(&[json!({"id": "bp-1"})]);
        assert_eq!(e.id.text, "bp-2", "a new id doesn't take an existing rule's place");
        assert_eq!(e.rule().unwrap(), json!({"id": "bp-2"}));
    }

    #[test]
    fn a_form_refuses_what_the_proxy_would() {
        let bad = |f: &dyn Fn(&mut Editor)| {
            let mut e = Editor::blank(&[]);
            f(&mut e);
            e.rule().unwrap_err()
        };
        assert!(bad(&|e| e.id = TextEdit::new(" ")).contains("id"));
        assert!(bad(&|e| e.timeout = TextEdit::new("0")).contains("Timeout"));
        assert!(bad(&|e| e.timeout = TextEdit::new("120001")).contains("Timeout"));
        assert!(bad(&|e| e.timeout = TextEdit::new("soon")).contains("Timeout"));
        assert!(bad(&|e| e.headers = TextEdit::new("no colon")).contains("needs a `:`"));
        assert!(bad(&|e| e.headers = TextEdit::new("bad name: x")).contains("isn't a header field"), "the proxy's own check");
        assert!(bad(&|e| e.query = TextEdit::new("=v")).contains("no name"));
        assert!(bad(&|e| e.id = TextEdit::new("x".repeat(129))).contains("128"));
        let b = listed();
        assert!(b.with(json!({"id": "pay"}), Some("me")).unwrap_err().contains("already exists"), "renaming onto another id");
        assert!(b.with(json!({"id": "pay"}), None).unwrap_err().contains("already exists"), "a new rule on a taken id");
        assert_eq!(b.rules.len(), 2, "nothing was replaced");
        assert!(check_list(&[json!({"id": "a"}), json!({"id": "a"})]).unwrap_err().contains("unique"));
    }

    #[test]
    fn editing_changes_only_the_fields_edited() {
        let rule = json!({"id": "me", "on": "response", "match": {"path": "/v1/me", "headers": [["authorization", "*"]]},
                          "timeout_ms": 60000});
        let mut e = Editor::from_rule(&rule);
        assert_eq!((e.replaces.as_deref(), e.on), (Some("me"), On::Response));
        assert_eq!((e.headers.text.as_str(), e.timeout.text.as_str()), ("authorization: *", "60000"));
        assert_eq!(e.rule().unwrap(), rule, "an untouched form gives the rule back");
        e.on = On::Request;
        e.headers = TextEdit::new("");
        e.timeout = TextEdit::new("");
        let out = e.rule().unwrap();
        assert_eq!(out, json!({"id": "me", "match": {"path": "/v1/me"}}));
        // A field the proxy doesn't know is refused here, as `network_breakpoints` would.
        let mut later = rule.clone();
        later["later_field"] = json!(true);
        assert!(Editor::from_rule(&later).rule().unwrap_err().contains("later_field"));
    }

    #[test]
    fn rules_are_replaced_in_place_added_last_and_removed_by_id() {
        let b = listed();
        let ids = |v: Vec<Value>| v.iter().map(|r| rule_id(r).to_owned()).collect::<Vec<_>>();
        assert_eq!(ids(b.with(json!({"id": "pay", "on": "response"}), Some("pay")).unwrap()), ["pay", "me"]);
        assert_eq!(ids(b.with(json!({"id": "new"}), None).unwrap()), ["pay", "me", "new"]);
        assert_eq!(ids(b.with(json!({"id": "renamed"}), Some("pay")).unwrap()), ["renamed", "me"]);
        assert_eq!(ids(b.without("pay")), ["me"]);
        assert_eq!(params(&b.without("pay"))["rules"].as_array().map(Vec::len), Some(1));
    }

    #[test]
    fn listing_and_setting_ask_the_window_once_and_a_set_waits_for_a_listing() {
        let mut b = BreakpointRules::default();
        assert!(!b.loaded && !b.take_list_request(), "closed: nothing to list");
        b.toggle();
        assert!(b.take_list_request() && !b.take_list_request());
        b.listed(&json!({"paused": []}));
        assert!(!b.loaded, "a listing without breakpoints isn't one");
        b.listed(&sample_listing());
        assert!(b.loaded && b.rules.len() == 2 && b.inspecting == Some(true));
        b.apply(vec![json!({"id": "a"})]);
        assert_eq!(b.take_set_request(), Some(vec![json!({"id": "a"})]));
        assert_eq!(b.take_set_request(), None);
        b.editor = Some(Editor::blank(&[]));
        b.applied(&json!({"rules": 1, "inspecting": true}));
        assert!(b.editor.is_none() && !b.loaded && b.take_list_request(), "a save closes the form and lists again");
        assert_eq!(b.notice.as_deref(), Some("1 breakpoint set"));
        b.editor = Some(Editor::blank(&[]));
        b.set_failed("refused".into());
        assert!(b.editor.as_ref().is_some_and(|e| e.error.as_deref() == Some("refused")), "the form keeps what was typed");
        b.editor = None;
        b.set_failed("gone".into());
        assert_eq!(b.refused.as_deref(), Some("gone"));
        b.failed("no proxy".into());
        assert!(!b.loaded && b.error.as_deref() == Some("no proxy"));
    }

    #[test]
    fn a_second_change_waits_for_the_first_to_answer() {
        let mut b = listed();
        let first = b.without("pay");
        b.apply(first);
        assert!(!b.loaded, "Save and Remove dim until the next listing");
        assert!(b.take_set_request().is_some());
        b.listed(&sample_listing());
        assert!(b.loaded);
    }

    #[test]
    fn a_confirmation_made_from_an_old_listing_is_refused() {
        let mut b = listed();
        let set = b.without("pay");
        b.asking();
        b.listed(&json!({"breakpoints": [{"id": "other"}], "inspecting": true}));
        b.apply(set.clone());
        assert_eq!(b.take_set_request(), None);
        assert!(b.refused.as_deref().is_some_and(|m| m.contains("changed")));
        b.asking();
        b.apply(vec![]);
        assert_eq!(b.take_set_request(), Some(vec![]), "an unchanged listing goes through");
    }

    #[test]
    fn pairs_keep_a_patterns_own_spaces() {
        let q = parse_pairs("a= x \n b=y", '=', "Query parameter", "name=pattern").unwrap();
        assert_eq!(q, [json!(["a", " x "]), json!(["b", "y"])]);
        let h = parse_pairs("A:  x ", ':', "Header", "Name: pattern").unwrap();
        assert_eq!(h, [json!(["A", " x "])]);
    }

    #[test]
    fn creating_from_a_request_matches_its_method_host_and_path() {
        let mut b = listed();
        let flow = sim_netshape::proxy::Flow {
            seq: 3,
            method: "GET".into(),
            host: "h.com".into(),
            path: Some("/x?q=1".into()),
            ..sim_netshape::proxy::Flow::default()
        };
        let mut st = crate::requests::Stream::default();
        st.merge_flows(std::slice::from_ref(&flow));
        let r = st.rows.iter().find(|r| r.host == "h.com").cloned().expect("the flow's row");
        b.create(Some(&r));
        let e = b.editor.as_ref().expect("form");
        assert_eq!(e.rule().unwrap(), json!({"id": "bp-1", "match": {"method": "GET", "host": "h.com", "path": "/x"}}));
        assert!(b.take_list_request(), "opening lists the rules");
    }

    #[test]
    fn changes_ask_first_as_traffic_changes() {
        let tool = apply_tool("x".into(), vec![]);
        assert!(tool.destructive && tool.id == "network_breakpoints");
        assert_eq!(tool.consequence, HOLDS_TRAFFIC);
        let tool = remove_tool("pay", vec![]);
        assert!(tool.about.contains("Remove breakpoint pay"));
        assert_eq!(tool.consequence, STOPS_HOLDING);
    }

    #[test]
    fn a_summary_says_the_stage_the_match_and_a_timeout() {
        let b = listed();
        assert_eq!(summary(&b.rules[0]), "request · POST api.example.com/v1/pay");
        assert_eq!(summary(&b.rules[1]), "response · any */v1/me +1 · 60 s");
        assert_eq!(summary(&json!({"id": "all"})), "request · any */*");
    }
}
