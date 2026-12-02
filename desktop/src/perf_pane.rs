//! The sidebar's Performance pane (#670): the device's recorded metrics as charts, the spans where
//! a budget rule was breached marked on them, and one pass/fail line from `perf_check`.
//!
//! - **The budget** is [`crate::settings::Settings::perf_budget`] (a `.toml` or `.json` file in
//!   `perf_check`'s format, docs/api.md "Budgets and regression checks"), else
//!   [`DEFAULT_BUDGET`]. The charts are the metrics its rules name, in their order.
//! - **The line** is `perf_check` over the last [`WINDOW_S`] seconds, read as `fail_on: error`
//!   reads it: a failed error rule fails, a breached warning rule passes with a warning, and a rule
//!   the platform can't evaluate says why. The pane asks with `fail_on: "never"` and applies the
//!   error rule itself, so a pane left open on a failing device doesn't write a `budget_breach`
//!   record every second; an explicit check (`simee perf check`, MCP) still records one.
//! - **The markers** are the budget's rules slid along the charts' last [`SPAN_S`] seconds in
//!   [`STEP_MS`] steps (`sim_core::perf::live::Head::breaches`, the verdicts `perf_check` gives),
//!   shaded on the chart of the rule's metric; `budget_breach` records an explicit check kept are
//!   ticks on the time axis.
//!
//! Cost: the pane asks at most once every [`INTERVAL`], one request at a time, and only while it
//! is on screen ([`crate::sidebar::loading`]: the selected pane, the sidebar open, the window
//! visible). The API calls, the budget's parsing, the breach scan and the charts' geometry all run
//! on the pane's own worker thread; the UI thread swaps in a finished [`Snapshot`], and each chart
//! is a `memo` of the snapshot's generation and the pane's width, so a frame that changes neither
//! builds nothing.

use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rune::tok::{self, Theme, radius, type_};
use rune::{Color, El, LineCap, Shape, Tx, canvas, col, el, memo, row, text};
use serde_json::{Value, json};
use sim_api::Session;
use sim_core::form_factor::FormFactor;
use sim_core::perf::budget::{Against, Document, Limit, Rule, Severity};
use sim_core::perf::live::Head;
use sim_core::perf::stats::Stat;
use sim_core::platform::Platform;

use crate::State;
use crate::sidebar::PaneId;

/// Seconds between checks while the pane shows.
pub const INTERVAL: f64 = 1.0;

/// The window `perf_check` judges for the line, and each step of the breach scan judges.
pub const WINDOW_S: i64 = 60;

/// What the charts show: the last five minutes.
pub const SPAN_S: i64 = 300;

/// How far the breach scan's window moves each step.
pub const STEP_MS: i64 = 1000;

/// The budget with no `perf_budget` set: the issue's frame rate and jank rules and a CPU ceiling.
pub const DEFAULT_BUDGET: &str =
    r#"rules = ["frames.fps p50 >= 55 error", "frames.long per_min <= 3 warning", "cpu.pct mean <= 80 warning"]"#;

/// A chart's height, in points.
const CHART_H: f32 = 56.0;

// ----- the snapshot -----------------------------------------------------------------------------

/// The line's verdict.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Verdict {
    Pass,
    /// Every error rule held; a warning rule was breached.
    Warn,
    Fail,
    /// No rule could be judged (no samples, or a metric the platform can't produce yet).
    NotEvaluated,
    /// The check itself failed: no store, a bad budget.
    Error,
}

/// The pass/fail line.
#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    pub verdict: Verdict,
    pub text: String,
    /// The counts and notes behind it, for the tooltip.
    pub help: String,
}

/// A stretch of a chart where a rule was breached, in the chart's 0-1 time axis.
#[derive(Clone, Debug, PartialEq)]
pub struct Band {
    pub x0: f32,
    pub x1: f32,
    pub severity: Severity,
    pub rule: String,
    /// When, as the pane says it: `4m 10s – 3m 20s ago`.
    pub when: String,
}

/// A `budget_breach` record on a chart's time axis.
#[derive(Clone, Debug, PartialEq)]
pub struct Mark {
    pub x: f32,
    pub id: String,
    pub help: String,
}

/// One metric's chart, as geometry in a unit square: x from the left edge (0, [`SPAN_S`] ago) to
/// the right (1, now), y from the bottom (0, `lo`) to the top (1, `hi`).
#[derive(Clone, Debug, PartialEq)]
pub struct Chart {
    pub metric: String,
    pub unit: Option<String>,
    /// The newest sample's value.
    pub last: Option<f64>,
    pub lo: f64,
    pub hi: f64,
    pub points: Vec<[f32; 2]>,
    /// The y of each rule limit drawn as a line (a limit in the metric's own unit).
    pub limits: Vec<(f32, Severity)>,
    pub bands: Vec<Band>,
    pub records: Vec<Mark>,
}

/// What the pane shows for one device, built on the worker.
#[derive(Clone, Debug, PartialEq)]
pub struct Snapshot {
    pub device: String,
    /// The budget's source, as the pane names it.
    pub budget: String,
    pub line: Line,
    pub charts: Vec<Chart>,
    /// Why there are no charts: the series couldn't be read.
    pub series_error: Option<String>,
}

/// The metrics a budget's rules name, once each, in the rules' order.
pub fn chart_metrics(rules: &[Rule]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for r in rules {
        if !out.contains(&r.metric) {
            out.push(r.metric.clone());
        }
    }
    out
}

fn fmt_num(v: f64) -> String {
    if v.fract() == 0.0 || v.abs() >= 100.0 { format!("{v:.0}") } else { format!("{v:.1}") }
}

/// A rule as the line names it, with its value against its limit when it has both.
fn judged(o: &Value) -> String {
    let rule = o["rule"].as_str().unwrap_or("?");
    match (o["value"].as_f64(), o["limit"].as_f64()) {
        (Some(v), Some(l)) => format!("{rule} ({} vs {})", fmt_num(v), fmt_num(l)),
        _ => rule.to_owned(),
    }
}

/// The line from a `perf_check` answer asked with `fail_on: "never"`, judged as `fail_on: error`.
pub fn line(check: &Result<Value, String>) -> Line {
    let v = match check {
        Ok(v) => v,
        Err(e) => return Line { verdict: Verdict::Error, text: format!("Can't check: {e}"), help: e.clone() },
    };
    let results: &[Value] = v["results"].as_array().map_or(&[], Vec::as_slice);
    let with = |verdict: &'static str| results.iter().filter(move |o| o["verdict"] == verdict);
    let (fails, warns, unjudged) = (with("fail").count(), with("warn").count(), with("not_evaluated").count());
    let passes = with("pass").count();
    let mut help = format!(
        "perf_check over the last {WINDOW_S} s, failing on error rules: {passes} passed, {warns} warned, {fails} failed, {unjudged} not evaluated"
    );
    for note in v["notes"].as_array().into_iter().flatten().filter_map(Value::as_str) {
        help.push('\n');
        help.push_str(note);
    }
    let unjudged_note = if unjudged > 0 && unjudged < results.len() { format!(" · {unjudged} not evaluated") } else { String::new() };
    let (verdict, text) = if fails > 0 {
        let bad: Vec<String> = with("fail").map(judged).collect();
        (Verdict::Fail, format!("Fail · {}{unjudged_note}", bad.join(", ")))
    } else if unjudged == results.len() {
        let why = results.iter().find_map(|o| o["reason"].as_str()).unwrap_or("the budget has no rules");
        (Verdict::NotEvaluated, format!("Not evaluated · {why}"))
    } else if warns > 0 {
        let bad: Vec<String> = with("warn").map(judged).collect();
        let n = if warns == 1 { "1 warning".to_owned() } else { format!("{warns} warnings") };
        (Verdict::Warn, format!("Pass with {n} · {}{unjudged_note}", bad.join(", ")))
    } else {
        (Verdict::Pass, format!("Pass · {passes} of {} rules{unjudged_note}", results.len()))
    };
    for o in results.iter().filter(|o| o["verdict"] == "not_evaluated") {
        if let Some(why) = o["reason"].as_str() {
            help.push_str(&format!("\n{}: {why}", o["rule"].as_str().unwrap_or("?")));
        }
    }
    Line { verdict, text, help }
}

/// How long ago `ms` before now is, as the pane says it: `45s`, `3m 20s`.
fn ago(ms: i64) -> String {
    let s = (ms.max(0) + 500) / 1000;
    if s < 60 { format!("{s}s") } else { format!("{}m {:02}s", s / 60, s % 60) }
}

/// Whether a rule's limit is in its metric's own unit, so it can be drawn on the chart.
fn drawn_limit(r: &Rule) -> Option<f64> {
    match (r.stat, &r.limit) {
        (Stat::Mean | Stat::Min | Stat::Max | Stat::P50 | Stat::P90 | Stat::P95 | Stat::P99 | Stat::Last, Limit::Value(l)) => Some(*l),
        _ => None,
    }
}

impl Snapshot {
    /// A snapshot that says why the pane can't check.
    fn failed(device: &str, budget: String, why: String) -> Snapshot {
        Snapshot {
            device: device.to_owned(),
            budget,
            line: Line { verdict: Verdict::Error, text: format!("Can't check: {why}"), help: why },
            charts: Vec::new(),
            series_error: None,
        }
    }

    /// The pane's snapshot from a `perf_check` answer and a `perf_series` answer (over the last
    /// [`SPAN_S`] seconds, step 1 s) for `rules` on a `platform` device, at `now` (Unix ms).
    pub fn build(
        device: &str,
        budget: String,
        rules: &[Rule],
        platform: Platform,
        check: &Result<Value, String>,
        series: &Result<Value, String>,
        now: i64,
    ) -> Snapshot {
        let line = line(check);
        let (series, series_error) = match series {
            Ok(v) => (v, None),
            Err(e) => (&Value::Null, Some(e.clone())),
        };
        let to = series["to"].as_i64().unwrap_or(now);
        let from = to - SPAN_S * 1000;
        let x = |t: i64| ((t - from) as f64 / (SPAN_S * 1000) as f64).clamp(0.0, 1.0) as f32;
        // The head the breach scan slides along: the samples the charts show, plus a window before
        // them so the first step judges a full one.
        let mut head = Head::new((SPAN_S + WINDOW_S) * 1000);
        let listed: &[Value] = series["series"].as_array().map_or(&[], Vec::as_slice);
        let mut charts = Vec::new();
        for metric in chart_metrics(rules) {
            let s = listed.iter().find(|s| s["metric"] == metric.as_str());
            let pts: Vec<(i64, f64)> = s
                .and_then(|s| s["points"].as_array())
                .into_iter()
                .flatten()
                .filter_map(|p| Some((p["t"].as_i64()?, p["mean"].as_f64()?)))
                .filter(|(_, v)| v.is_finite())
                .collect();
            for &(t, v) in &pts {
                head.push(&metric, t, v);
            }
            let limits: Vec<(f64, Severity)> =
                rules.iter().filter(|r| r.metric == metric).filter_map(|r| Some((drawn_limit(r)?, r.severity))).collect();
            let values = pts.iter().map(|&(_, v)| v).chain(limits.iter().map(|&(l, _)| l));
            let (min, max) = values.fold((f64::INFINITY, f64::NEG_INFINITY), |(a, b), v| (a.min(v), b.max(v)));
            let lo = if min.is_finite() && min < 0.0 { min } else { 0.0 };
            let hi = if max.is_finite() { (max * 1.1).max(lo + 1.0) } else { lo + 1.0 };
            let y = |v: f64| ((v - lo) / (hi - lo)).clamp(0.0, 1.0) as f32;
            charts.push(Chart {
                unit: s.and_then(|s| s["unit"].as_str()).map(str::to_owned),
                last: pts.last().map(|&(_, v)| v),
                lo,
                hi,
                points: pts.iter().filter(|&&(t, _)| t >= from).map(|&(t, v)| [x(t), y(v)]).collect(),
                limits: limits.iter().map(|&(l, sev)| (y(l), sev)).collect(),
                bands: Vec::new(),
                records: Vec::new(),
                metric,
            });
        }
        let at = Against::new(platform, now);
        for span in head.breaches(rules, WINDOW_S * 1000, STEP_MS, at) {
            if span.to < from {
                continue;
            }
            if let Some(c) = charts.iter_mut().find(|c| c.metric == span.metric) {
                let when = format!("{} – {} ago", ago(to - span.from), ago(to - span.to));
                c.bands.push(Band { x0: x(span.from), x1: x(span.to), severity: span.severity, rule: span.rule, when });
            }
        }
        // The records an explicit check kept, on the chart of each metric they name.
        for r in series["records"].as_array().into_iter().flatten().filter(|r| r["kind"] == "budget_breach") {
            let (Some(id), Some(t1)) = (r["id"].as_str(), r["t1"].as_i64()) else { continue };
            let breached: Vec<&str> = r["summary"]["breached"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
            let help = format!("Budget breach record {id}: {}", if breached.is_empty() { "-".into() } else { breached.join(", ") });
            for c in charts.iter_mut().filter(|c| breached.iter().any(|b| b.split_whitespace().next() == Some(c.metric.as_str()))) {
                c.records.push(Mark { x: x(t1), id: id.to_owned(), help: help.clone() });
            }
        }
        Snapshot { device: device.to_owned(), budget, line, charts, series_error }
    }
}

// ----- the worker -------------------------------------------------------------------------------

/// One check for the worker: the device, what the check needs to know of it, and the budget file.
#[derive(Clone, Debug, PartialEq)]
pub struct Job {
    pub device: String,
    pub platform: Platform,
    pub form_factor: Option<FormFactor>,
    pub budget: Option<PathBuf>,
}

/// The API, as the pane calls it (a stand-in in tests).
pub type Call = fn(&mut Session, &str, &Value) -> Result<Value, String>;

/// The budget's name on the pane.
fn budget_name(path: Option<&Path>) -> String {
    path.map_or_else(|| "Default budget".to_owned(), |p| format!("Budget {}", p.display()))
}

/// Runs one check on the worker thread: the budget read and parsed, `perf_check` and
/// `perf_series` called, and the snapshot built.
pub fn run(call: Call, session: &mut Session, job: &Job, now: i64) -> Snapshot {
    let name = budget_name(job.budget.as_deref());
    let text = match &job.budget {
        Some(p) => match std::fs::read_to_string(p) {
            Ok(t) => t,
            Err(e) => return Snapshot::failed(&job.device, name, format!("can't read the budget {}: {e}", p.display())),
        },
        None => DEFAULT_BUDGET.to_owned(),
    };
    let rules = match Document::parse(&text).and_then(|d| d.rules_for(None, job.form_factor)) {
        Ok(r) => r,
        Err(e) => return Snapshot::failed(&job.device, name, e),
    };
    let mut p = json!({
        "device": job.device,
        "platform": job.platform.as_str(),
        "budget": text,
        "last_s": WINDOW_S,
        // Judged here as `error` would be; `never` keeps a pane left open from writing a breach
        // record every second.
        "fail_on": "never",
    });
    if let Some(f) = job.form_factor {
        p["form_factor"] = json!(f.as_str());
    }
    let check = call(session, "perf_check", &p);
    let series = call(
        session,
        "perf_series",
        &json!({"device": job.device, "metrics": chart_metrics(&rules), "last_s": SPAN_S + WINDOW_S, "step_s": 1}),
    );
    Snapshot::build(&job.device, name, &rules, job.platform, &check, &series, now)
}

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

struct Worker {
    jobs: mpsc::Sender<Job>,
    done: Arc<Mutex<Option<Snapshot>>>,
}

impl Worker {
    fn spawn(call: Call, waker: rune::Waker) -> Option<Worker> {
        let (tx, rx) = mpsc::channel::<Job>();
        let done: Arc<Mutex<Option<Snapshot>>> = Arc::default();
        let out = done.clone();
        let spawned = std::thread::Builder::new().name("simee-perf".into()).spawn(move || {
            let mut session = Session::default();
            for job in rx {
                let snap = run(call, &mut session, &job, now_ms());
                if let Ok(mut d) = out.lock() {
                    *d = Some(snap);
                }
                waker();
            }
        });
        spawned.ok().map(|_| Worker { jobs: tx, done })
    }
}

/// When to check: at most once every [`INTERVAL`], one at a time, only while the pane shows.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Pacer {
    asked: Option<f64>,
    in_flight: bool,
}

impl Pacer {
    pub fn due(&self, now: f64) -> bool {
        !self.in_flight && self.asked.is_none_or(|a| now - a >= INTERVAL)
    }

    pub fn ask(&mut self, now: f64) {
        self.asked = Some(now);
        self.in_flight = true;
    }

    pub fn landed(&mut self) {
        self.in_flight = false;
    }

    /// Seconds until the next check is due; `None` while one is out (the worker wakes the window).
    pub fn wake_in(&self, now: f64) -> Option<f64> {
        (!self.in_flight).then(|| self.asked.map_or(0.0, |a| (a + INTERVAL - now).max(0.0)))
    }
}

/// The device the pane would check now, borrowed from the window's state: nothing is copied
/// unless a check is sent.
#[derive(Clone, Copy, Debug)]
pub struct Want<'a> {
    pub device: &'a str,
    pub platform: Platform,
    pub form_factor: Option<FormFactor>,
    pub budget: Option<&'a Path>,
}

/// The pane's state: the last snapshot and its line to the API.
pub struct Perf {
    pub snapshot: Option<Snapshot>,
    /// Counts the snapshots that changed what the pane shows: the charts' memo version.
    pub generation: u64,
    /// The device the check out (or the last one) is for.
    asked_for: Option<String>,
    pacer: Pacer,
    call: Call,
    /// Set in a live window: headless scenes and tests never start the thread.
    waker: Option<rune::Waker>,
    worker: Option<Worker>,
    /// Checks sent, for tests.
    pub sent: u64,
}

impl Default for Perf {
    fn default() -> Self {
        Self::with_call(sim_api::call_method)
    }
}

impl Perf {
    pub fn with_call(call: Call) -> Perf {
        Perf { snapshot: None, generation: 0, asked_for: None, pacer: Pacer::default(), call, waker: None, worker: None, sent: 0 }
    }

    /// Lets the pane reach the API; its thread starts at the first check, so a pane never shown
    /// never starts one.
    pub fn connect(&mut self, waker: rune::Waker) {
        self.waker = Some(waker);
    }

    /// Takes a snapshot in (on the UI thread): kept only if it is for the device the pane shows.
    /// Returns whether what the pane shows changed.
    pub fn apply(&mut self, snap: Snapshot) -> bool {
        if self.asked_for.as_deref() != Some(snap.device.as_str()) || self.snapshot.as_ref() == Some(&snap) {
            return false;
        }
        self.snapshot = Some(snap);
        self.generation += 1;
        true
    }

    /// One poll at `now`: takes in what the worker finished, and sends a check when one is due and
    /// the pane shows a device (`want`). Returns whether the pane changed, and the seconds until
    /// the next check, for a wake.
    pub fn tick(&mut self, now: f64, want: Option<Want<'_>>) -> (bool, Option<f64>) {
        let mut changed = false;
        let done = self.worker.as_ref().and_then(|w| w.done.lock().ok().and_then(|mut d| d.take()));
        if let Some(snap) = done {
            self.pacer.landed();
            changed |= self.apply(snap);
        }
        let Some(want) = want else { return (changed, None) };
        if self.asked_for.as_deref() != Some(want.device) {
            // Another device: its charts start empty, and its first check goes at once.
            changed |= self.snapshot.take().is_some();
            self.asked_for = Some(want.device.to_owned());
            self.pacer = Pacer { in_flight: self.pacer.in_flight, asked: None };
        }
        if self.pacer.due(now) {
            let job = Job {
                device: want.device.to_owned(),
                platform: want.platform,
                form_factor: want.form_factor,
                budget: want.budget.map(Path::to_path_buf),
            };
            if self.send(job) {
                self.pacer.ask(now);
            }
        }
        (changed, self.worker.as_ref().and_then(|_| self.pacer.wake_in(now)))
    }

    fn send(&mut self, job: Job) -> bool {
        if self.worker.is_none()
            && let Some(waker) = self.waker.clone()
        {
            self.worker = Worker::spawn(self.call, waker);
        }
        let sent = self.worker.as_ref().is_some_and(|w| w.jobs.send(job).is_ok());
        self.sent += u64::from(sent);
        sent
    }
}

/// The device the main window's pane checks: the selected one while the pane is on screen
/// ([`crate::sidebar::loading`]) and the device runs on the stage.
pub fn want(s: &State) -> Option<Want<'_>> {
    if crate::sidebar::loading(s) != Some(PaneId::Performance) || crate::sidebar::why_empty(s, PaneId::Performance).is_some() {
        return None;
    }
    let d = s.selected_info()?;
    Some(Want { device: &d.udid, platform: d.platform, form_factor: d.form_factor, budget: s.prefs.current.perf_budget.as_deref() })
}

/// Every poll of the main window. Returns whether the window should redraw.
pub fn poll(s: &mut State, t: f64, tx: &mut Tx) -> bool {
    // `want` borrows the state; the pane's own fields are taken out for the tick and put back.
    let mut perf = std::mem::take(&mut s.perf);
    let (changed, wake) = perf.tick(t, want(s));
    s.perf = perf;
    if let Some(secs) = wake {
        tx.wake_after(Duration::from_secs_f64(secs));
    }
    changed
}

// ----- view -------------------------------------------------------------------------------------

fn severity_color(s: Severity) -> Color {
    match s {
        Severity::Error => tok::accent(2, true),
        Severity::Warning => tok::accent(3, true),
    }
}

fn verdict_color(v: Verdict, t: Theme) -> Color {
    match v {
        Verdict::Pass => tok::accent(4, true),
        Verdict::Warn => tok::accent(3, true),
        Verdict::Fail | Verdict::Error => tok::accent(2, true),
        Verdict::NotEvaluated => t.text_secondary,
    }
}

/// The verdict line: a colored word's mark and the line, its counts and notes in the tooltip.
fn verdict_line(l: &Line, t: Theme) -> El {
    let color = verdict_color(l.verdict, t);
    row()
        .key("perf-verdict")
        .role("status")
        .label(l.text.clone())
        .help(l.help.clone())
        .w_full()
        .padding(8.0)
        .gap(8.0)
        .center_y()
        .radius(radius::MD)
        .fill(color.alpha(0.12))
        .child(el().size(8.0, 8.0).radius(4.0).fill(color))
        .child(text(l.text.clone()).key("perf-verdict-text").font(type_::BODY).color(t.text).wrap().grow(1.0).min_w(0.0))
}

/// A value with its unit, as a chart's heading says it.
fn with_unit(v: f64, unit: Option<&str>) -> String {
    match unit {
        Some(u) if !u.is_empty() => format!("{} {u}", fmt_num(v)),
        _ => fmt_num(v),
    }
}

/// One chart, `w` points wide: the breach bands under the line, the limits as thin lines, the
/// series, and the records' ticks; each band named under it.
fn chart(c: &Chart, w: f32, t: Theme) -> El {
    let h = CHART_H;
    let px = |[x, y]: [f32; 2]| [x * w, 1.0 + (h - 2.0) * (1.0 - y)];
    let mut shape = Shape::new().view_box(w, h);
    for b in &c.bands {
        let (x0, x1) = (b.x0 * w, (b.x1 * w).max(b.x0 * w + 2.0));
        shape = shape.rect([x0, 0.0, x1 - x0, h], severity_color(b.severity).alpha(0.22));
    }
    for &(y, sev) in &c.limits {
        let [_, ly] = px([0.0, y]);
        shape = shape.line([0.0, ly], [w, ly], 1.0, LineCap::Butt, severity_color(sev).alpha(0.7));
    }
    match c.points.len() {
        0 => {}
        1 => {
            let [x, y] = px(c.points[0]);
            shape = shape.line([(x - 4.0).max(0.0), y], [x, y], 1.5, LineCap::Round, tok::accent(0, true));
        }
        _ => shape = shape.stroke(c.points.iter().map(|&p| px(p)).collect::<Vec<_>>(), 1.5, tok::accent(0, true)),
    }
    for m in &c.records {
        shape = shape.line([m.x * w, 0.0], [m.x * w, h], 1.5, LineCap::Butt, severity_color(Severity::Error));
    }
    let heading = match c.last {
        Some(v) => format!("{} · {}", c.metric, with_unit(v, c.unit.as_deref())),
        None => format!("{} · no samples in the last {} min", c.metric, SPAN_S / 60),
    };
    let mut help = format!("{}: {} to {} over the last {} min", c.metric, fmt_num(c.lo), fmt_num(c.hi), SPAN_S / 60);
    for b in &c.bands {
        help.push_str(&format!("\nBreached {}: {}", b.when, b.rule));
    }
    for m in &c.records {
        help.push_str(&format!("\n{}", m.help));
    }
    let mut out = col()
        .key(format!("perf-chart:{}", c.metric))
        .w_full()
        .gap(4.0)
        .child(text(heading).key(format!("perf-chart-heading:{}", c.metric)).font(type_::LABEL).color(t.text_secondary))
        .child(
            canvas(shape)
                .key(format!("perf-plot:{}", c.metric))
                .role("img")
                .label(format!("{} over the last {} minutes", c.metric, SPAN_S / 60))
                .help(help)
                .size(w, h)
                .radius(radius::SM)
                .fill(t.hover),
        );
    for (i, b) in c.bands.iter().enumerate() {
        out = out.child(
            row()
                .key(format!("perf-breach:{}:{i}", c.metric))
                .gap(6.0)
                .center_y()
                .child(el().size(6.0, 6.0).radius(3.0).fill(severity_color(b.severity)))
                .child(text(format!("{} · {}", b.when, b.rule)).font(type_::LABEL).color(t.text_secondary).wrap().grow(1.0).min_w(0.0)),
        );
    }
    for m in &c.records {
        out = out.child(text(m.help.clone()).key(format!("perf-record:{}", m.id)).font(type_::MONO_CAPTION).color(t.text_secondary).wrap());
    }
    out
}

/// The pane's body in the main window.
pub fn body(s: &State, t: Theme) -> El {
    if let Some(why) = crate::sidebar::why_empty(s, PaneId::Performance) {
        return crate::sidebar::no_device(PaneId::Performance, &why, t);
    }
    let mut c = col().key("panel-performance").w_full().gap(8.0).child(crate::sidebar::header(PaneId::Performance, Vec::new(), t));
    let Some(snap) = s.perf.snapshot.as_ref() else {
        return c.child(
            text("Reading the device's recorded performance…".to_owned())
                .key("perf-waiting")
                .font(type_::BODY)
                .color(t.text_secondary)
                .wrap(),
        );
    };
    c = c.child(verdict_line(&snap.line, t)).child(
        text(format!("{} · the last {WINDOW_S} s judged, {} min shown", snap.budget, SPAN_S / 60))
            .key("perf-budget")
            .font(type_::LABEL)
            .color(t.text_secondary)
            .wrap(),
    );
    if let Some(e) = &snap.series_error {
        c = c.child(text(format!("Can't read the series: {e}")).key("perf-series-error").font(type_::LABEL).color(t.text_secondary).wrap());
    }
    let w = crate::sidebar::pane_width(s).floor().max(40.0);
    let (generation, dark) = (s.perf.generation, s.dark);
    for chart_data in &snap.charts {
        c = c.child(memo(format!("perf-chart:{}", chart_data.metric), (generation, w.to_bits(), dark), || chart(chart_data, w, t)));
    }
    c
}

// ----- scenes -----------------------------------------------------------------------------------

/// A fixture minute: frames at 60 fps, then a stretch of `slow` seconds at 40 fps ending
/// `quiet` seconds before now, with long frames in it; CPU steady at 35%.
fn fixture(now: i64, slow: i64, quiet: i64) -> Value {
    let from = now - SPAN_S * 1000;
    let slow_to = now - quiet * 1000;
    let slow_from = slow_to - slow * 1000;
    let mut fps = Vec::new();
    let mut long = Vec::new();
    let mut cpu = Vec::new();
    let mut t = from;
    while t <= now {
        let janky = t > slow_from && t <= slow_to;
        let p = |v: f64| json!({"t": t, "min": v, "max": v, "mean": v, "p95": v, "count": 1});
        fps.push(p(if janky { 40.0 } else { 60.0 }));
        long.push(p(if janky { 1.0 } else { 0.0 }));
        cpu.push(p(if janky { 72.0 } else { 35.0 }));
        t += 1000;
    }
    let series = json!({"device": "fixture", "from": from, "to": now, "records": [], "series": [
        {"metric": "frames.fps", "unit": "frames/s", "points": fps},
        {"metric": "frames.long", "unit": "frames", "points": long},
        {"metric": "cpu.pct", "unit": "%", "points": cpu},
    ]});
    series
}

/// The scene's snapshot: the fixture held to the default budget by the same code the worker runs,
/// with the check's answer as `perf_check` gives it for that window.
fn scene_snapshot(device: &str, breach: bool) -> Snapshot {
    let now = 1_796_000_000_000;
    let series = fixture(now, if breach { 120 } else { 0 }, 0);
    let rules = Document::parse(DEFAULT_BUDGET).and_then(|d| d.rules_for(None, None)).unwrap_or_default();
    let check = if breach {
        json!({"verdict": "pass", "results": [
            {"rule": "frames.fps p50 >= 55 error", "verdict": "fail", "value": 40.0, "limit": 55.0},
            {"rule": "frames.long per_min <= 3 warning", "verdict": "warn", "value": 60.0, "limit": 3.0},
            {"rule": "cpu.pct mean <= 80 warning", "verdict": "pass", "value": 72.0, "limit": 80.0},
        ], "notes": []})
    } else {
        json!({"verdict": "pass", "results": [
            {"rule": "frames.fps p50 >= 55 error", "verdict": "pass", "value": 60.0, "limit": 55.0},
            {"rule": "frames.long per_min <= 3 warning", "verdict": "pass", "value": 0.0, "limit": 3.0},
            {"rule": "cpu.pct mean <= 80 warning", "verdict": "pass", "value": 35.0, "limit": 80.0},
        ], "notes": []})
    };
    Snapshot::build(device, budget_name(None), &rules, Platform::Ios, &Ok(check), &Ok(series), now)
}

/// Puts a scene's snapshot in the pane, for the device the scene selects: the `pane-performance`
/// scenes' demo (a breach).
pub fn demo(s: &mut State) {
    put(s, true);
}

fn put(s: &mut State, breach: bool) {
    let device = s.selected.clone().unwrap_or_default();
    s.perf.asked_for = Some(device.clone());
    s.perf.apply(scene_snapshot(&device, breach));
}

fn show(s: &mut State, breach: bool) {
    crate::sidebar::scene(s, PaneId::Performance, false, true);
    put(s, breach);
}

/// `perf-breach`: the Performance pane failing its budget, the last two minutes at 40 fps marked on the
/// frame rate and long-frame charts.
pub fn breach_scene(s: &mut State) {
    show(s, true);
}

/// `perf-pass`: the same device passing every rule, no markers.
pub fn pass_scene(s: &mut State) {
    show(s, false);
}

#[cfg(test)]
mod tests;
