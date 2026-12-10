//! The Health page (#2382, part of #2501 and #2013): what `doctor` found on this host, by area,
//! each with its status and the fix the finding carries. A page of the left pane's bottom group
//! beside Tooling, shown in the stage's place ([`crate::placement`]).
//!
//! - **Data:** the `doctor` method on a worker thread of its own, like Tooling's, so the poll
//!   never waits on the probes (`adb version`, `xcodebuild`, free space). It reads when the page
//!   first shows, on Re-check, and after a fix ran. The parsing ([`Report::parse`]) is data, so
//!   every case is tested on every host without a window.
//! - **Layout:** findings grouped by area, in the order `doctor` lists them, each with a status
//!   icon and word (never color alone) and, when it carries one, one fix button.
//! - **Fixes:** a command is copied (a person runs it, it may need `sudo` or a restart), a doc
//!   opens in the browser, and an API method asks first on the confirmation sheet
//!   ([`crate::palette::confirm`]) and then runs with `confirm: true`, as the MCP confirmation
//!   does. `storage` only reads, so its button opens the Disk use section of Tooling instead.
//! - **First run:** the first time a read finds a warning or a failure the page opens by itself
//!   as a checklist ([`first_run`]) and `health_first_run_done` in the settings is set, so it
//!   happens once. A read that finds nothing wrong leaves the flag alone: a later launch that
//!   finds a problem still shows it. Never in a headless run, and only where the window has an
//!   API to read through ([`Health::connect`]).
//! - **Other hosts:** the page is read-only data on Linux and Windows too: whatever `doctor`
//!   reports there (the Windows SDK path, the Hypervisor Platform) is listed as it is.
//!   ffmpeg isn't a `doctor` finding yet, so it isn't listed (a follow-up).
//! - **Unavailable:** a `doctor` that fails (an older build, a scoped API) is said on the page
//!   with its reason and a Re-check, never an empty list.

use std::sync::mpsc;
use std::sync::{Arc, Mutex};

use rune::tok::{self, Theme, radius, type_};
use rune::{Color, El, Tx, col, el, row, text};
use serde_json::{Value, json};
use sim_api::Session;

use crate::debug::icon_button;
use crate::sidebar::{PaneId, header};
use crate::tools::{Does, Tool};
use crate::{Action, State, icons};

pub type Call = fn(&mut Session, &str, &Value) -> Result<Value, String>;

/// Where a doc fix's repository path is read: the project's docs on its main branch.
const DOCS_BASE: &str = "https://github.com/auto-mobile-oss/simee/blob/main/";

// ----- the report ---------------------------------------------------------------------------

/// How a finding stands, as `doctor` words it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Ok,
    Info,
    Warn,
    Fail,
}

impl Status {
    /// An unknown word reads as `Info`: a newer `doctor` never hides a finding.
    fn parse(word: &str) -> Status {
        match word {
            "ok" => Status::Ok,
            "warn" => Status::Warn,
            "fail" => Status::Fail,
            _ => Status::Info,
        }
    }

    fn word(self) -> &'static str {
        match self {
            Status::Ok => "OK",
            Status::Info => "Info",
            Status::Warn => "Warning",
            Status::Fail => "Failed",
        }
    }

    /// A warning or a failure.
    pub fn needs_attention(self) -> bool {
        matches!(self, Status::Warn | Status::Fail)
    }

    fn glyph(self) -> &'static rune::Icon {
        match self {
            Status::Ok => &icons::RECORD_DOT,
            Status::Info => &icons::SELECT,
            Status::Warn => &icons::ALERT,
            Status::Fail => &icons::CLOSE,
        }
    }

    fn color(self, t: Theme) -> Color {
        match self {
            Status::Ok => tok::accent(4, true),
            Status::Info => t.text_secondary,
            Status::Warn => tok::accent(3, true),
            Status::Fail => tok::accent(2, true),
        }
    }
}

/// One way to fix a finding.
#[derive(Clone, Debug, PartialEq)]
pub enum Fix {
    /// A command line to run by hand.
    Command(String),
    /// An API method with its parameters.
    Method { method: String, params: Value },
    /// A document of the repository, by path (`docs/android.md#quick-start`).
    Doc(String),
}

impl Fix {
    fn of(v: &Value) -> Option<Fix> {
        let s = |k: &str| v[k].as_str().filter(|s| !s.is_empty()).map(str::to_owned);
        match v["kind"].as_str()? {
            "command" => s("command").map(Fix::Command),
            "doc" => s("doc").map(Fix::Doc),
            "method" => Some(Fix::Method { method: s("method")?, params: v["params"].clone() }),
            _ => None,
        }
    }

    /// The button's words.
    pub fn label(&self) -> String {
        match self {
            Fix::Command(_) => "Copy command".into(),
            Fix::Doc(_) => "Open guide".into(),
            Fix::Method { method, .. } => match method.as_str() {
                "tooling_install" => "Install…".into(),
                "storage" => "Open disk use".into(),
                other => format!("Run {}…", other.replace('_', " ")),
            },
        }
    }

    fn glyph(&self) -> &'static rune::Icon {
        match self {
            Fix::Command(_) => &icons::COPY,
            Fix::Doc(_) => &icons::GLOBE,
            Fix::Method { method, .. } if method == "storage" => &icons::GAUGE,
            Fix::Method { .. } => &icons::WRENCH,
        }
    }
}

/// The browser address of a doc fix: the repository's docs on its main branch.
pub fn doc_url(doc: &str) -> String {
    format!("{DOCS_BASE}{}", doc.trim_start_matches('/'))
}

/// One row of the report.
#[derive(Clone, Debug, PartialEq)]
pub struct Finding {
    pub area: String,
    pub id: String,
    pub status: Status,
    pub finding: String,
    pub fix: Option<Fix>,
}

/// `doctor`'s answer, as the page reads it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Report {
    /// `mac_os`, `linux` or `windows`.
    pub os: String,
    pub findings: Vec<Finding>,
}

impl Report {
    /// Reads `doctor`'s answer; one with no `findings` list isn't a report.
    pub fn parse(v: &Value) -> Result<Report, String> {
        let list = v["findings"].as_array().ok_or("the host check answered with no findings")?;
        let text = |f: &Value, k: &str| f[k].as_str().unwrap_or_default().to_owned();
        let findings = list
            .iter()
            .map(|f| Finding {
                area: text(f, "area"),
                id: text(f, "id"),
                status: Status::parse(f["status"].as_str().unwrap_or_default()),
                finding: text(f, "finding"),
                fix: Fix::of(&f["fix"]),
            })
            .collect();
        Ok(Report { os: text(v, "os"), findings })
    }

    /// The findings by area, areas in the order `doctor` first names them.
    pub fn areas(&self) -> Vec<(&str, Vec<&Finding>)> {
        let mut out: Vec<(&str, Vec<&Finding>)> = Vec::new();
        for f in &self.findings {
            match out.iter_mut().find(|(a, _)| *a == f.area) {
                Some((_, rows)) => rows.push(f),
                None => out.push((&f.area, vec![f])),
            }
        }
        out
    }

    fn count(&self, status: Status) -> usize {
        self.findings.iter().filter(|f| f.status == status).count()
    }

    /// Whether any finding is a warning or a failure.
    pub fn needs_attention(&self) -> bool {
        self.findings.iter().any(|f| f.status.needs_attention())
    }

    /// `2 warnings, 1 failed, 9 OK`, or `Everything checks out`.
    pub fn summary(&self) -> String {
        let (fail, warn) = (self.count(Status::Fail), self.count(Status::Warn));
        if fail + warn == 0 {
            return "Everything checks out".into();
        }
        let mut parts = Vec::new();
        if fail > 0 {
            parts.push(format!("{fail} failed"));
        }
        if warn > 0 {
            parts.push(format!("{warn} warning{}", if warn == 1 { "" } else { "s" }));
        }
        parts.push(format!("{} OK", self.count(Status::Ok)));
        parts.join(", ")
    }
}

/// An area's name as the page says it.
pub fn area_name(area: &str) -> String {
    match area {
        "host" => "This host".into(),
        "android" => "Android".into(),
        "xcode" => "Xcode".into(),
        "disk" => "Disk space".into(),
        "ports" => "Ports".into(),
        other => {
            let mut c = other.chars();
            c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
        }
    }
}

// ----- the worker ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Doctor,
    Fix,
}

struct Job {
    kind: Kind,
    method: String,
    params: Value,
}

type Outcome = (Kind, Result<Value, String>);

struct Worker {
    jobs: mpsc::Sender<Job>,
    results: Arc<Mutex<Vec<Outcome>>>,
    /// The thread, which runs until `jobs` is dropped and its last job is done; tests join it.
    #[cfg_attr(not(test), allow(dead_code))]
    thread: std::thread::JoinHandle<()>,
}

impl Worker {
    fn spawn(call: Call, waker: rune::Waker) -> Option<Worker> {
        let (tx, rx) = mpsc::channel::<Job>();
        let results: Arc<Mutex<Vec<Outcome>>> = Arc::default();
        let out = results.clone();
        std::thread::Builder::new()
            .name("simee-health".into())
            .spawn(move || {
                let mut session = Session::default();
                for job in rx {
                    let result = call(&mut session, &job.method, &job.params);
                    if let Ok(mut r) = out.lock() {
                        r.push((job.kind, result));
                    }
                    waker();
                }
            })
            .ok()
            .map(|thread| Worker { jobs: tx, results, thread })
    }
}

/// What a press the confirmation sheet held back runs ([`Action::Health`]).
#[derive(Clone, Debug, PartialEq)]
pub enum Op {
    /// A method fix: its label for the status line, the method and its parameters.
    Fix { label: String, method: String, params: Value },
}

/// What one [`Health::tick`] did.
#[derive(Debug, Default, PartialEq)]
pub struct Tick {
    pub changed: bool,
    pub status: Option<String>,
    /// A `doctor` answer (or its failure) arrived.
    pub answered: bool,
}

/// The page's state.
pub struct Health {
    /// `doctor`'s last answer, or why there is none.
    pub report: Option<Result<Report, String>>,
    /// A fix's failure, said above the list.
    pub error: Option<String>,
    /// The first-run checklist is showing ([`first_run`]) until its Done.
    pub first_run: bool,
    /// A call is out or queued.
    running: bool,
    queued: Vec<Job>,
    loaded: bool,
    call: Call,
    waker: Option<rune::Waker>,
    worker: Option<Worker>,
    /// The method fix in flight, for its status line.
    fixing: Option<String>,
}

impl Default for Health {
    fn default() -> Self {
        Health::with_call(sim_api::call_method)
    }
}

impl Health {
    pub fn with_call(call: Call) -> Health {
        Health {
            report: None,
            error: None,
            first_run: false,
            running: false,
            queued: Vec::new(),
            loaded: false,
            call,
            waker: None,
            worker: None,
            fixing: None,
        }
    }

    /// Lets the page reach the API; its thread starts at the first job.
    pub fn connect(&mut self, waker: rune::Waker) {
        self.waker = Some(waker);
    }

    /// Whether the window can read at all: there is an API to read through.
    pub fn connected(&self) -> bool {
        self.waker.is_some()
    }

    fn send(&mut self, job: Job) -> bool {
        if self.worker.is_none()
            && let Some(waker) = self.waker.clone()
        {
            self.worker = Worker::spawn(self.call, waker);
        }
        self.worker.as_ref().is_some_and(|w| w.jobs.send(job).is_ok())
    }

    /// Ends the worker after the job it is running, and waits for it: a test's calls end with the
    /// test, not in the next one's.
    #[cfg(test)]
    fn stop(&mut self) {
        if let Some(Worker { jobs, thread, .. }) = self.worker.take() {
            drop(jobs);
            thread.join().expect("the health worker");
        }
    }

    fn queue_read(&mut self) {
        if !self.queued.iter().any(|j| j.kind == Kind::Doctor) {
            self.queued.push(Job { kind: Kind::Doctor, method: "doctor".into(), params: json!({}) });
        }
    }

    /// Reads the host again (Re-check).
    pub fn refresh(&mut self) {
        self.error = None;
        self.queue_read();
    }

    /// Whether a call is queued or running.
    pub fn busy(&self) -> bool {
        self.running || !self.queued.is_empty()
    }

    /// The report, when there is one.
    pub fn listed(&self) -> Option<&Report> {
        self.report.as_ref().and_then(|r| r.as_ref().ok())
    }

    /// What a confirmed [`Op`] runs: the method with `confirm: true`, then the host read again.
    pub fn perform(&mut self, op: Op) {
        let Op::Fix { label, method, mut params } = op;
        self.error = None;
        if let Some(p) = params.as_object_mut() {
            p.insert("confirm".into(), json!(true));
        } else {
            params = json!({"confirm": true});
        }
        self.fixing = Some(label);
        self.queued.push(Job { kind: Kind::Fix, method, params });
    }

    /// One poll: applies what the worker finished, starts the next queued call (one at a time,
    /// in order), and on the first `want` reads the host.
    pub fn tick(&mut self, want: bool) -> Tick {
        let mut tick = Tick::default();
        if want && !self.loaded && self.connected() {
            self.loaded = true;
            self.queue_read();
        }
        let done: Vec<Outcome> = match &self.worker {
            Some(w) => w.results.lock().map(|mut r| std::mem::take(&mut *r)).unwrap_or_default(),
            None => Vec::new(),
        };
        for (kind, result) in done {
            self.running = false;
            tick.changed = true;
            match (kind, result) {
                (Kind::Doctor, result) => {
                    self.report = Some(result.and_then(|v| Report::parse(&v)));
                    tick.answered = true;
                }
                (Kind::Fix, Ok(_)) => {
                    let what = self.fixing.take().unwrap_or_else(|| "fix".into());
                    tick.status = Some(format!("{what}: done"));
                    self.queue_read();
                }
                (Kind::Fix, Err(e)) => {
                    let what = self.fixing.take().unwrap_or_else(|| "fix".into());
                    self.error = Some(format!("{what}: {e}"));
                    tick.status = Some(format!("{what}: {e}"));
                    self.queue_read();
                }
            }
        }
        if !self.running && !self.queued.is_empty() {
            let job = self.queued.remove(0);
            if self.send(job) {
                self.running = true;
            } else {
                self.error = Some("no API in this window".into());
                self.queued.clear();
            }
            tick.changed = true;
        }
        tick
    }
}

// ----- the window's side --------------------------------------------------------------------

/// Whether the page is on screen in a visible window.
pub fn showing(s: &State) -> bool {
    s.visible && crate::placement::open_page(s) == Some(PaneId::Health)
}

/// The main window's poll step; returns whether something on screen changed. Also the first
/// run's read: until the first-run flag is set the host is read once, shown or not.
pub fn poll(s: &mut State, tx: &mut Tx) -> bool {
    let pending = !s.prefs.current.health_first_run_done && !crate::headless();
    let tick = s.health.tick(showing(s) || pending);
    if let Some(line) = tick.status {
        s.status = Some(line);
    }
    let mut changed = tick.changed;
    if tick.answered && pending {
        changed |= first_run(s);
    }
    if s.health.busy() {
        tx.wake_after(std::time::Duration::from_millis(400));
    }
    changed
}

/// Opens the page as the first-run checklist when the host read found a warning or a failure
/// and it hasn't been shown before, and records that it was. Returns whether it opened.
pub fn first_run(s: &mut State) -> bool {
    if s.prefs.current.health_first_run_done || !s.health.listed().is_some_and(Report::needs_attention) {
        return false;
    }
    // A layout with no left pane (the grid) has no page to show: the flag stays unset.
    if !crate::placement::pages_in(s).contains(&PaneId::Health) {
        return false;
    }
    s.prefs.current.health_first_run_done = true;
    s.health.first_run = true;
    s.layouts.page = Some(PaneId::Health);
    true
}

/// Asks before a method fix runs: it changes the host.
fn ask(s: &mut State, label: &str, method: &str, params: &Value) {
    let mut tool = Tool::new("health-fix", "health-fix-sheet", label.to_owned())
        .about(format!("Run {method} on this host, as `simee {}` would", method.replace('_', "-")));
    tool.does = Does::Act(Action::Health(Op::Fix { label: label.to_owned(), method: method.to_owned(), params: params.clone() }));
    tool.destructive = true;
    tool.consequence = "It changes this host (it may download); the page checks the host again afterwards.";
    crate::palette::confirm(s, &tool);
}

/// A fix's press: copies a command, opens a doc, asks before a method runs.
fn press_fix(s: &mut State, tx: &mut Tx, fix: &Fix) {
    match fix {
        Fix::Command(command) => {
            tx.copy(command.clone());
            s.status = Some(format!("Copied: {command}"));
        }
        Fix::Doc(doc) => {
            if let Err(e) = tx.open_url(&doc_url(doc)) {
                s.status = Some(format!("couldn't open {doc}: {e:?}"));
            }
        }
        // Read-only: Disk use is a section of the Tooling page.
        Fix::Method { method, .. } if method == "storage" => {
            crate::sidebar::select(s, PaneId::Tooling, crate::panes::Cause::Button);
        }
        Fix::Method { method, params } => ask(s, &fix.label(), method, params),
    }
}

// ----- view ---------------------------------------------------------------------------------

fn button(key: String, fix: &Fix, t: Theme) -> El {
    let (label, glyph, f) = (fix.label(), fix.glyph(), fix.clone());
    row()
        .key(key)
        .role("button")
        .label(label.clone())
        .h(28.0)
        .px(10.0)
        .gap(6.0)
        .center_y()
        .radius(radius::SM)
        .fill(t.control_off)
        .hover(t.hover)
        .on_press(move |s: &mut State, tx: &mut Tx| press_fix(s, tx, &f))
        .child(rune::icon(glyph, 15.0).color(t.text))
        .child(text(label).font(type_::LABEL).color(t.text))
}

/// `nth` is how many findings of the same area and id came before: the real `doctor` lists one
/// id twice (a disk row for each volume), and element keys must be unique. The first keeps the
/// plain key, so a key doesn't move when a second row appears.
fn finding_row(f: &Finding, nth: usize, t: Theme) -> El {
    let id = if nth == 0 { format!("{}-{}", f.area, f.id) } else { format!("{}-{}-{}", f.area, f.id, nth + 1) };
    let mark = el()
        .key(format!("health-status-{id}"))
        .size(18.0, 18.0)
        .items_center()
        .justify_center()
        .a11y_hidden()
        .child(rune::icon(f.status.glyph(), 15.0).color(f.status.color(t)));
    let mut r = row()
        .key(format!("health-row-{id}"))
        .w_full()
        .gap(8.0)
        .py(4.0)
        .child(mark)
        .child(text(f.status.word()).font(type_::MONO_CAPTION).color(f.status.color(t)).w(52.0))
        .child(text(f.finding.clone()).key(format!("health-text-{id}")).font(type_::LABEL).color(t.text).wrap().grow(1.0).min_w(0.0));
    if let Some(fix) = &f.fix {
        r = r.child(button(format!("health-fix-{id}"), fix, t));
    }
    r
}

fn note(key: &str, line: String, color: Color) -> El {
    text(line).key(key.to_owned()).font(type_::LABEL).color(color).wrap()
}

pub fn body(s: &State, t: Theme) -> El {
    let m = &s.health;
    let refresh = icon_button("health-refresh", &icons::REFRESH, "Re-check", false, t, |s: &mut State| s.health.refresh());
    let trailing = vec![if m.busy() { refresh.disabled(true) } else { refresh }];
    let mut c = col().key("panel-health").w_full().gap(8.0).child(header(PaneId::Health, trailing, t));
    if let Some(e) = &m.error {
        c = c.child(note("health-error", e.clone(), tok::accent(2, s.dark)));
    }
    let report = match &m.report {
        None => return c.child(note("health-reading", "Checking this host…".into(), t.text_secondary)),
        Some(Err(why)) => {
            return c
                .child(note("health-unavailable", format!("The host check isn't available: {why}"), t.text_secondary))
                .child(icon_button("health-recheck", &icons::REFRESH, "Re-check", true, t, |s: &mut State| s.health.refresh()));
        }
        Some(Ok(r)) => r,
    };
    if m.first_run {
        c = c.child(first_run_banner(report, t));
    }
    c = c.child(note("health-summary", report.summary(), t.text_secondary));
    for (area, rows) in report.areas() {
        let mut g = col().key(format!("health-area-{area}")).w_full().gap(0.0).child(
            text(area_name(area)).key(format!("health-area-title-{area}")).font(type_::SECTION).color(t.text_secondary).padding(2.0),
        );
        for (i, f) in rows.iter().enumerate() {
            let nth = rows[..i].iter().filter(|r| r.id == f.id).count();
            g = g.child(finding_row(f, nth, t));
        }
        c = c.child(g);
    }
    c
}

/// The first run's checklist: what to do, and a Done that puts it away.
fn first_run_banner(report: &Report, t: Theme) -> El {
    let todo: Vec<&Finding> = report.findings.iter().filter(|f| f.status.needs_attention()).collect();
    let mut c = col()
        .key("health-first-run")
        .w_full()
        .gap(4.0)
        .padding(10.0)
        .radius(radius::SM)
        .fill(t.control_off)
        .child(text("Set up this host").font(type_::BODY).color(t.text))
        .child(note(
            "health-first-run-lede",
            format!(
                "simee checked this host and found {} to fix before every device works. Work down the list, then Re-check.",
                if todo.len() == 1 { "one thing".to_owned() } else { format!("{} things", todo.len()) }
            ),
            t.text_secondary,
        ));
    for (i, f) in todo.iter().enumerate() {
        c = c.child(note(&format!("health-first-run-{i}"), format!("{}. {}", i + 1, f.finding), t.text));
    }
    c.child(icon_button("health-first-run-done", &icons::CLOSE, "Done", true, t, |s: &mut State| s.health.first_run = false))
}

// ----- scenes -------------------------------------------------------------------------------

/// A Mac with a warning that has a method fix, a failure with a command fix, and a doc.
pub fn fixture_mac() -> Value {
    json!({"os": "mac_os", "findings": [
        {"area": "host", "id": "macos", "status": "ok", "finding": "macOS 27.1 on Apple silicon", "fix": null},
        {"area": "host", "id": "android", "status": "ok", "finding": "Android devices can run here (Hypervisor.framework)", "fix": null},
        {"area": "android", "id": "sdk", "status": "ok", "finding": "Android SDK at /Users/dev/Library/Android/sdk (chosen by the standard location)", "fix": null},
        {"area": "android", "id": "images", "status": "warn", "finding": "none of the 1 installed system images runs on this host (arm64-v8a)",
         "fix": {"kind": "method", "method": "tooling_install", "params": {"platform": "android", "api": 36, "abi": "arm64-v8a", "items": ["system-image"]}}},
        {"area": "android", "id": "sdk_warning", "status": "warn", "finding": "the SDK's cmdline-tools are older than the emulator needs",
         "fix": {"kind": "doc", "doc": "docs/android.md#quick-start"}},
        {"area": "xcode", "id": "license", "status": "fail", "finding": "the Xcode license isn't accepted: simulators won't boot",
         "fix": {"kind": "command", "command": "sudo xcodebuild -license accept"}},
        {"area": "disk", "id": "free_space", "status": "warn", "finding": "14.2 GiB free for devices (/Users/dev/.android/avd)",
         "fix": {"kind": "method", "method": "storage", "params": {}}},
        {"area": "ports", "id": "console_ports", "status": "ok", "finding": "emulator ports 5554 and 5555 are free", "fix": null},
    ]})
}

/// A Windows PC without the Hypervisor Platform.
pub fn fixture_windows() -> Value {
    json!({"os": "windows", "findings": [
        {"area": "host", "id": "windows", "status": "ok", "finding": "Windows 11 on x86_64", "fix": null},
        {"area": "host", "id": "android", "status": "fail", "finding": "the Windows Hypervisor Platform (WHPX) isn't installed: Android devices can't run",
         "fix": {"kind": "command", "command": "Enable-WindowsOptionalFeature -Online -FeatureName HypervisorPlatform   # as administrator, then restart"}},
        {"area": "android", "id": "sdk", "status": "ok", "finding": "Android SDK at C:\\Users\\dev\\AppData\\Local\\Android\\Sdk (chosen by the standard location)", "fix": null},
        {"area": "android", "id": "adb", "status": "ok", "finding": "adb 1.0.41 at C:\\Users\\dev\\AppData\\Local\\Android\\Sdk\\platform-tools\\adb.exe", "fix": null},
        {"area": "disk", "id": "free_space", "status": "ok", "finding": "212.0 GiB free for devices (C:\\Users\\dev\\.android\\avd)", "fix": null},
    ]})
}

/// The demo's answer: the Mac's.
pub fn demo(m: &mut Health) {
    m.report = Some(Report::parse(&fixture_mac()));
}

fn scene_with(s: &mut State, answer: &Value) {
    crate::sidebar::scene(s, PaneId::Health, false, true);
    s.health.report = Some(Report::parse(answer));
}

/// `health`: the host check with a warning, a failure and the fix each carries.
pub fn health_scene(s: &mut State) {
    scene_with(s, &fixture_mac());
}

/// `health-first-run`: the same read, the first time: the checklist above it.
pub fn first_run_scene(s: &mut State) {
    scene_with(s, &fixture_mac());
    s.health.first_run = true;
}

/// `health-windows`: a Windows host under the Windows look, read-only data as `doctor` reports it.
pub fn windows_scene(s: &mut State) {
    scene_with(s, &fixture_windows());
    s.settings_ui.look = crate::host_look::Look::Windows;
    s.settings_ui.frame = Some(crate::host_terms::Host::Windows);
}

/// The Health page's headless scenes (#2382).
pub static SCENES: &[crate::Scene] = &[("health", health_scene), ("health-first-run", first_run_scene), ("health-windows", windows_scene)];

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;
    use crate::registry::testing::{info, press, window};

    /// The calls the fake API got, in order; tests that read it take [`SERIAL`] first and stop
    /// their worker ([`Health::stop`]) before letting it go, so no call lands in the next list.
    static CALLS: Mutex<Vec<(String, Value)>> = Mutex::new(Vec::new());
    static SERIAL: Mutex<()> = Mutex::new(());

    fn all_ok_answer() -> Value {
        json!({"os": "linux", "findings": [
            {"area": "host", "id": "android", "status": "ok", "finding": "Android devices can run here (KVM)", "fix": null},
            {"area": "android", "id": "sdk", "status": "ok", "finding": "Android SDK at /opt/sdk", "fix": null},
            {"area": "ports", "id": "console_ports", "status": "info", "finding": "ports 5554 and 5555 are free", "fix": null},
        ]})
    }

    fn fake(_: &mut Session, method: &str, params: &Value) -> Result<Value, String> {
        CALLS.lock().expect("calls").push((method.to_owned(), params.clone()));
        match method {
            "doctor" => Ok(fixture_mac()),
            "tooling_install" => Ok(json!({"done": 1})),
            other => Err(format!("unexpected {other}")),
        }
    }

    fn live() -> Health {
        let mut m = Health::with_call(fake);
        m.connect(Arc::new(|| {}));
        m
    }

    fn until(m: &mut Health, want: bool, done: impl Fn(&Health) -> bool) {
        let end = Instant::now() + Duration::from_secs(10);
        while !done(m) {
            assert!(Instant::now() < end, "timed out");
            m.tick(want);
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn all_ok_scene(s: &mut State) {
        crate::sidebar::scene(s, PaneId::Health, false, true);
        s.health.report = Some(Report::parse(&all_ok_answer()));
    }

    fn unavailable_scene(s: &mut State) {
        crate::sidebar::scene(s, PaneId::Health, false, true);
        s.health.report = Some(Err("unknown method doctor".into()));
    }

    fn texts(rt: &rune::Runtime<State>, key: &str) -> String {
        info(rt, key).and_then(|e| e.text).unwrap_or_default()
    }

    fn keys(rt: &rune::Runtime<State>, prefix: &str) -> Vec<String> {
        rt.elements().into_iter().filter_map(|e| e.key).filter(|k| k.starts_with(prefix)).collect()
    }

    #[test]
    fn a_report_is_read_by_area_in_doctors_order_with_each_kind_of_fix() {
        let r = Report::parse(&fixture_mac()).expect("report");
        assert_eq!(r.os, "mac_os");
        let areas: Vec<&str> = r.areas().iter().map(|(a, _)| *a).collect();
        assert_eq!(areas, ["host", "android", "xcode", "disk", "ports"]);
        let fix = |id: &str| r.findings.iter().find(|f| f.id == id).and_then(|f| f.fix.clone());
        assert!(
            matches!(fix("images"), Some(Fix::Method { method, params }) if method == "tooling_install" && params["abi"] == "arm64-v8a")
        );
        assert_eq!(fix("license"), Some(Fix::Command("sudo xcodebuild -license accept".into())));
        assert_eq!(fix("sdk_warning"), Some(Fix::Doc("docs/android.md#quick-start".into())));
        assert_eq!(fix("sdk"), None);
        assert_eq!(r.summary(), "1 failed, 3 warnings, 4 OK");
        assert!(r.needs_attention());
        assert_eq!(area_name("xcode"), "Xcode");
        assert_eq!(area_name("network"), "Network", "a new area still gets a name");
    }

    #[test]
    fn a_newer_doctor_never_hides_a_finding_and_a_non_report_is_refused() {
        let r = Report::parse(&json!({"findings": [
            {"area": "host", "id": "x", "status": "mystery", "finding": "?", "fix": {"kind": "teleport"}},
            {"area": "host", "id": "y", "status": "ok", "finding": "!", "fix": {"kind": "command"}},
        ]}))
        .expect("report");
        assert_eq!(r.findings[0].status, Status::Info);
        assert_eq!((r.findings[0].fix.clone(), r.findings[1].fix.clone()), (None, None), "a fix it can't read is no button");
        assert!(Report::parse(&json!({"error": "nope"})).is_err());
        assert_eq!(Report::parse(&all_ok_answer()).expect("ok").summary(), "Everything checks out");
    }

    #[test]
    fn a_doc_fix_opens_the_projects_page() {
        assert_eq!(doc_url("docs/android.md#quick-start"), format!("{DOCS_BASE}docs/android.md#quick-start"));
        assert_eq!(doc_url("/docs/x.md"), doc_url("docs/x.md"));
        assert_eq!(Fix::Doc("d".into()).label(), "Open guide");
    }

    /// The real `doctor` reports the disk twice (devices, then downloads), both `free_space`.
    #[test]
    fn two_findings_with_one_id_get_distinct_keys() {
        fn twice(s: &mut State) {
            crate::sidebar::scene(s, PaneId::Health, false, true);
            let mut v = fixture_mac();
            let disk = v["findings"][6].clone();
            v["findings"].as_array_mut().expect("findings").insert(7, disk);
            s.health.report = Some(Report::parse(&v));
        }
        let mut rt = window(twice);
        rt.poll = None;
        let mut all: Vec<String> = rt.elements().into_iter().filter_map(|e| e.key).filter(|k| k.starts_with("health-")).collect();
        let n = all.len();
        all.sort();
        all.dedup();
        assert_eq!(all.len(), n, "every health key is unique");
        for key in ["health-row-disk-free_space", "health-row-disk-free_space-2", "health-fix-disk-free_space-2"] {
            assert!(info(&rt, key).is_some(), "{key}");
        }
        press(&mut rt, "health-fix-disk-free_space-2");
        assert_eq!(rt.state.layouts.page, Some(PaneId::Tooling), "the second row's button works");
    }

    #[test]
    fn all_ok_lists_every_area_with_no_fix_button_and_no_checklist() {
        let rt = window(all_ok_scene);
        assert_eq!(texts(&rt, "health-summary"), "Everything checks out");
        for key in ["health-area-host", "health-area-android", "health-area-ports", "health-status-host-android", "health-text-android-sdk"]
        {
            assert!(info(&rt, key).is_some(), "{key}");
        }
        assert!(keys(&rt, "health-fix-").is_empty(), "nothing to fix: {:?}", keys(&rt, "health-fix-"));
        assert!(info(&rt, "health-first-run").is_none());
        assert!(info(&rt, "panel-health").is_some());
    }

    #[test]
    fn a_warning_with_a_method_fix_asks_first_and_runs_it_confirmed() {
        let mut rt = window(crate::health::health_scene);
        // No poll: the window's own would run the action as soon as it is taken.
        rt.poll = None;
        assert_eq!(texts(&rt, "health-summary"), "1 failed, 3 warnings, 4 OK");
        press(&mut rt, "health-fix-android-images");
        assert!(info(&rt, "tool-confirm-sheet").is_some() && rt.state.actions.is_empty(), "asked, not run");
        press(&mut rt, "tool-confirm-cancel");
        assert!(rt.state.actions.is_empty() && !rt.state.health.busy(), "Cancel runs nothing");
        press(&mut rt, "health-fix-android-images");
        press(&mut rt, "tool-confirm-yes");
        let [Action::Health(op)] = rt.state.actions.as_slice() else { panic!("{:?}", rt.state.actions) };
        let op = op.clone();
        rt.state.health.perform(op);
        let job = rt.state.health.queued.last().expect("queued");
        assert_eq!((job.kind, job.method.as_str()), (Kind::Fix, "tooling_install"));
        assert_eq!(job.params["confirm"], json!(true), "the confirmation is passed on");
        assert_eq!((job.params["platform"].clone(), job.params["abi"].clone()), (json!("android"), json!("arm64-v8a")));
    }

    #[test]
    fn a_failure_with_a_command_fix_copies_the_command() {
        let mut rt = window(crate::health::health_scene);
        let clipboard = rune::clipboard::memory();
        rt.use_clipboard(&clipboard);
        press(&mut rt, "health-fix-xcode-license");
        assert_eq!(clipboard.content().map(|c| c.text().to_owned()).as_deref(), Some("sudo xcodebuild -license accept"));
        assert!(rt.state.status.as_deref().is_some_and(|s| s.contains("Copied")), "{:?}", rt.state.status);
        assert!(info(&rt, "tool-confirm-sheet").is_none(), "a command asks nothing: a person runs it");
    }

    #[test]
    fn a_read_only_method_fix_opens_disk_use_without_asking() {
        let mut rt = window(crate::health::health_scene);
        press(&mut rt, "health-fix-disk-free_space");
        assert!(info(&rt, "tool-confirm-sheet").is_none() && rt.state.actions.is_empty());
        assert_eq!(rt.state.layouts.page, Some(PaneId::Tooling));
    }

    #[test]
    fn a_doctor_that_is_unavailable_says_why_and_offers_a_recheck() {
        let mut rt = window(unavailable_scene);
        rt.poll = None;
        assert!(texts(&rt, "health-unavailable").contains("unknown method doctor"));
        assert!(keys(&rt, "health-area-").is_empty() && info(&rt, "health-summary").is_none(), "no empty list");
        press(&mut rt, "health-recheck");
        assert!(rt.state.health.busy(), "Re-check queues a read");
    }

    #[test]
    fn the_first_read_opens_the_checklist_once_and_only_for_a_problem() {
        let mut s = crate::init();
        s.health.report = Some(Report::parse(&all_ok_answer()));
        assert!(!first_run(&mut s) && !s.prefs.current.health_first_run_done, "nothing wrong: nothing shown, nothing recorded");
        s.health.report = Some(Err("down".into()));
        assert!(!first_run(&mut s) && !s.prefs.current.health_first_run_done, "no answer, no checklist");
        s.health.report = Some(Report::parse(&fixture_mac()));
        s.layout = crate::layouts::Layout::Grid;
        assert!(!first_run(&mut s) && !s.prefs.current.health_first_run_done, "the grid has no page to open");
        s.layout = crate::layouts::Layout::default();
        assert!(first_run(&mut s));
        assert_eq!((s.layouts.page, s.health.first_run, s.prefs.current.health_first_run_done), (Some(PaneId::Health), true, true));
        s.layouts.page = None;
        s.health.first_run = false;
        assert!(!first_run(&mut s) && s.layouts.page.is_none(), "once: a later read doesn't reopen it");
    }

    #[test]
    fn the_checklist_lists_what_needs_attention_and_done_puts_it_away() {
        let mut rt = window(crate::health::first_run_scene);
        assert!(info(&rt, "health-first-run").is_some());
        assert!(texts(&rt, "health-first-run-lede").contains("4 things"), "{}", texts(&rt, "health-first-run-lede"));
        assert!(texts(&rt, "health-first-run-3").contains("14.2 GiB free"));
        assert!(info(&rt, "health-first-run-4").is_none(), "only warnings and failures");
        press(&mut rt, "health-first-run-done");
        assert!(info(&rt, "health-first-run").is_none() && !rt.state.health.first_run);
    }

    #[test]
    fn windows_shows_what_doctor_reports_read_only_under_its_look() {
        let mut rt = window(crate::health::windows_scene);
        assert!(rt.state.settings_ui.look.is_windows());
        assert!(texts(&rt, "health-text-host-android").contains("WHPX"));
        assert!(texts(&rt, "health-text-android-sdk").contains("C:\\Users\\dev\\AppData\\Local\\Android\\Sdk"));
        assert_eq!(texts(&rt, "health-summary"), "1 failed, 4 OK");
        let clipboard = rune::clipboard::memory();
        rt.use_clipboard(&clipboard);
        press(&mut rt, "health-fix-host-android");
        assert!(clipboard.content().is_some_and(|c| c.text().starts_with("Enable-WindowsOptionalFeature")));
    }

    #[test]
    fn the_page_reads_through_the_worker_on_first_showing_and_again_after_a_fix() {
        let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        CALLS.lock().expect("calls").clear();
        let mut m = live();
        m.tick(false);
        assert!(!m.busy() && m.report.is_none(), "a page nobody wants reads nothing");
        until(&mut m, true, |m| m.listed().is_some());
        assert_eq!(m.listed().map(|r| r.findings.len()), Some(8));
        m.perform(Op::Fix { label: "Install…".into(), method: "tooling_install".into(), params: json!({"platform": "android"}) });
        let end = Instant::now() + Duration::from_secs(10);
        while CALLS.lock().expect("calls").len() < 3 {
            assert!(Instant::now() < end, "timed out");
            m.tick(true);
            std::thread::sleep(Duration::from_millis(5));
        }
        until(&mut m, true, |m| !m.busy());
        m.stop();
        let calls = CALLS.lock().expect("calls").clone();
        let order: Vec<&str> = calls.iter().map(|(m, _)| m.as_str()).collect();
        assert_eq!(order, ["doctor", "tooling_install", "doctor"], "the host is read again behind the fix");
        assert_eq!(calls[1].1["confirm"], json!(true));
    }

    #[test]
    fn a_failed_fix_says_so_and_a_failed_read_is_unavailable() {
        fn broken(_: &mut Session, method: &str, _: &Value) -> Result<Value, String> {
            Err(format!("{method} failed: no network"))
        }
        let mut m = Health::with_call(broken);
        m.connect(Arc::new(|| {}));
        until(&mut m, true, |m| m.report.is_some());
        assert!(matches!(&m.report, Some(Err(e)) if e.contains("doctor failed")));
        m.perform(Op::Fix { label: "Install…".into(), method: "tooling_install".into(), params: json!({}) });
        let mut status = None;
        let end = Instant::now() + Duration::from_secs(10);
        while status.is_none() {
            assert!(Instant::now() < end, "timed out");
            status = m.tick(true).status;
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(status.is_some_and(|s| s.contains("no network")) && m.error.is_some());
        m.stop();
    }

    #[test]
    fn nothing_reads_where_the_window_has_no_api() {
        let mut m = Health::with_call(fake);
        assert!(!m.tick(true).changed && !m.busy(), "not connected: no thread, no read");
    }
}
