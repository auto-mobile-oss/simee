//! The sidebar's Performance pane (#670, #664): the device's recorded metrics as charts over a
//! [`Range`], the spans where a budget rule was breached marked on them, every perf record in the
//! range as a marker that opens it, and one pass/fail line from `perf_check`.
//!
//! - **The budget** is [`crate::settings::Settings::perf_budget`] (a `.toml` or `.json` file in
//!   `perf_check`'s format, docs/api.md "Budgets and regression checks"), else
//!   [`DEFAULT_BUDGET`]. The charts are the metrics its rules name, in their order.
//! - **The line** is `perf_check` over the last [`WINDOW_S`] seconds, read as `fail_on: error`
//!   reads it: a failed error rule fails, a breached warning rule passes with a warning, and a rule
//!   the platform can't evaluate says why. The pane asks with `fail_on: "never"` and applies the
//!   error rule itself, so a pane left open on a failing device doesn't write a `budget_breach`
//!   record every second; an explicit check (`simee perf check`, MCP) still records one.
//! - **The range** is 1 m, 15 m (the default), 1 h or 24 h ([`Range`]). Up to 15 minutes the
//!   charts are the raw 1 s samples; past it they are the store's 10 s or 1 min points, so a day
//!   is 1,440 points a metric, not 86,400.
//! - **The bands** are the budget's rules slid along raw samples in [`STEP_MS`] steps
//!   (`sim_core::perf::live::Head::breaches`, the verdicts `perf_check` gives), shaded on the chart
//!   of the rule's metric. A rule judges 1 s samples, so past 15 minutes the scan reads the raw
//!   last [`SCAN_S`] seconds beside the chart's points: the bands cover the last 15 minutes of an
//!   hour or a day.
//! - **The records** are every record `perf_series` returns for the range (traces, heap dumps,
//!   hangs, audits, budget breaches…): a marker each at its span `[t0, t1]` in a lane under the
//!   charts, which opens the record in its tool (`perf_record_open`, as the recordings timeline
//!   does). `budget_breach` records are also ticks on the charts of the rules they breached.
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
use sim_core::perf::budget::{Against, Document, Limit, MIN_SAMPLES, Rule, STILL_METRIC, STILL_REASON, Severity, with_companions};
use sim_core::perf::live::Head;
use sim_core::perf::stats::Stat;
use sim_core::platform::Platform;

use crate::State;
use crate::sidebar::PaneId;

/// Seconds between checks while the pane shows.
pub const INTERVAL: f64 = 1.0;

/// The window `perf_check` judges for the line, and each step of the breach scan judges.
pub const WINDOW_S: i64 = 60;

/// How much raw history the breach scan reads past 15 minutes: the in-memory head's span.
pub const SCAN_S: i64 = 900;

/// How far the breach scan's window moves each step.
pub const STEP_MS: i64 = 1000;

/// The budget with no `perf_budget` set: the issue's frame rate and jank rules and a CPU ceiling.
pub const DEFAULT_BUDGET: &str =
    r#"rules = ["frames.fps p50 >= 55 error", "frames.long per_min <= 3 warning", "cpu.pct mean <= 80 warning"]"#;

/// A chart's height, in points.
const CHART_H: f32 = 56.0;

/// The records lane's height, and the narrowest a marker is drawn (an instant, or a short span on
/// a day's axis), in points.
const LANE_H: f32 = 16.0;
const MARK_W: f32 = 6.0;

// ----- the range --------------------------------------------------------------------------------

/// What the charts span: a dashboard's quick ranges.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Range {
    M1,
    #[default]
    M15,
    H1,
    H24,
}

impl Range {
    pub const ALL: [Range; 4] = [Range::M1, Range::M15, Range::H1, Range::H24];
    pub const DEFAULT: Range = Range::M15;

    pub const fn secs(self) -> i64 {
        match self {
            Range::M1 => 60,
            Range::M15 => 900,
            Range::H1 => 3600,
            Range::H24 => 86_400,
        }
    }

    /// The step the charts ask for: raw up to 15 minutes, then the 10 s and 1 min tiers.
    pub const fn step_s(self) -> i64 {
        match self {
            Range::M1 | Range::M15 => 1,
            Range::H1 => 10,
            Range::H24 => 60,
        }
    }

    /// Whether the charts are raw samples, so the breach scan reads them too.
    pub const fn raw(self) -> bool {
        self.step_s() == 1
    }

    pub fn label(self) -> &'static str {
        match self {
            Range::M1 => "1 m",
            Range::M15 => "15 m",
            Range::H1 => "1 h",
            Range::H24 => "24 h",
        }
    }

    /// Its key's suffix: `perf-range:15m`.
    pub fn id(self) -> &'static str {
        match self {
            Range::M1 => "1m",
            Range::M15 => "15m",
            Range::H1 => "1h",
            Range::H24 => "24h",
        }
    }

    /// As a sentence ends: `the last 15 minutes`.
    pub fn words(self) -> &'static str {
        match self {
            Range::M1 => "the last minute",
            Range::M15 => "the last 15 minutes",
            Range::H1 => "the last hour",
            Range::H24 => "the last 24 hours",
        }
    }
}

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

/// A perf record in the range, as a marker on the records lane: its span in the charts' 0-1 time
/// axis, clipped to it.
#[derive(Clone, Debug, PartialEq)]
pub struct Marker {
    pub id: String,
    /// One of `sim_core::perf::record::KINDS`.
    pub kind: String,
    pub x0: f32,
    pub x1: f32,
    /// What it is and when: `Trace, 4m 00s to 3m 00s ago`.
    pub label: String,
    /// Its id, app, tool and summary, and how to open it.
    pub help: String,
}

/// One metric's chart, as geometry in a unit square: x from the left edge (0, the range's start)
/// to the right (1, now), y from the bottom (0, `lo`) to the top (1, `hi`).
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
    /// Why this chart has no series to draw at all: nothing on this device can read the metric.
    pub unreadable: Option<String>,
}

/// What the pane shows for one device, built on the worker.
#[derive(Clone, Debug, PartialEq)]
pub struct Snapshot {
    pub device: String,
    /// The budget's source, as the pane names it.
    pub budget: String,
    /// The range the charts span.
    pub range: Range,
    pub line: Line,
    pub charts: Vec<Chart>,
    /// Every record in the range, in time order.
    pub markers: Vec<Marker>,
    /// Why there are no charts (the series couldn't be read), or no breach bands on them (the
    /// raw samples a longer range scans couldn't be).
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

/// Whether a rule's result is held back only for want of samples (`perf_check`'s `min_samples`).
fn too_few(o: &Value) -> bool {
    o["verdict"] == "not_evaluated" && o["reason"].as_str().is_some_and(|r| r.starts_with("too few samples"))
}

/// Whether a rule is unjudged because nothing on the screen moved.
fn still(o: &Value) -> bool {
    o["verdict"] == "not_evaluated" && o["reason"].as_str().is_some_and(|r| r.starts_with(STILL_REASON))
}

/// Whether a rule is unjudged because nothing recorded its metric (the pane's sampler records
/// frames only, so CPU has no samples here).
fn unsampled(o: &Value) -> bool {
    o["verdict"] == "not_evaluated" && o["reason"].as_str().is_some_and(|r| r.contains("nothing recorded it"))
}

/// Why `metric` has nothing to draw, when the check says it can't be read here: the platform
/// doesn't record it, or the frame sampler is running (`sampled`: a `frames.` chart has points)
/// and this `frames.` metric never shows up. A metric the pane doesn't sample (CPU) is not
/// unreadable, only unrecorded; before any sample at all everything is only not recorded yet.
fn unreadable(check: &Result<Value, String>, metric: &str, sampled: bool) -> Option<String> {
    let v = check.as_ref().ok()?;
    let o =
        v["results"].as_array()?.iter().find(|o| o["metric"] == metric && o["verdict"] == "not_evaluated" && !too_few(o) && !still(o))?;
    let why = o["reason"].as_str()?;
    if why.contains("-only metric") {
        return Some(why.trim_start_matches(&format!("`{metric}`: ")).to_owned());
    }
    (sampled && metric.starts_with("frames.")).then(|| "this device reports no samples of it".to_owned())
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
    // A still screen is said as that; the other unjudged rules are counted.
    let at_rest = results.iter().filter(|o| still(o)).count();
    let mut unjudged_note = String::new();
    if at_rest > 0 {
        unjudged_note.push_str(" · still screen, frame rate not judged");
    }
    if unjudged > at_rest && unjudged < results.len() {
        unjudged_note.push_str(&format!(" · {} not evaluated", unjudged - at_rest));
    }
    let (verdict, text) = if fails > 0 {
        let bad: Vec<String> = with("fail").map(judged).collect();
        (Verdict::Fail, format!("Fail · {}{unjudged_note}", bad.join(", ")))
    } else if unjudged == results.len() {
        if results.iter().any(too_few) && results.iter().all(|o| too_few(o) || unsampled(o)) {
            // A sampler that just started: say how far it is, not that nothing was judged.
            let n = results.iter().filter_map(|o| o["samples"].as_u64()).max().unwrap_or(0);
            (Verdict::NotEvaluated, format!("Collecting… {n} of {MIN_SAMPLES} samples before the budget is judged"))
        } else {
            let why = results.iter().find_map(|o| o["reason"].as_str()).unwrap_or("the budget has no rules");
            (Verdict::NotEvaluated, format!("Not evaluated · {why}"))
        }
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

/// How long ago `ms` before now is, as the pane says it: `45s`, `3m 20s`, `1h 02m`.
fn ago(ms: i64) -> String {
    let s = (ms.max(0) + 500) / 1000;
    match s {
        0..60 => format!("{s}s"),
        60..3600 => format!("{}m {:02}s", s / 60, s % 60),
        _ => format!("{}h {:02}m", s / 3600, s % 3600 / 60),
    }
}

/// A record kind as the pane names it.
fn kind_name(kind: &str) -> &str {
    match kind {
        "trace" => "Trace",
        "hprof" => "Heap dump",
        "memgraph" => "Memory graph",
        "mem_report" => "Memory report",
        "long_frames" => "Long frames",
        "hang" => "Hang",
        "app_death" => "App death",
        "audit" => "Audit",
        "budget_breach" => "Budget breach",
        "ui_updates" => "UI updates",
        other => other,
    }
}

/// A record from `perf_series`' `records` as a marker on an axis from `from` to `to` (Unix ms);
/// `None` for one with no id or span, or wholly outside the axis.
fn marker(r: &Value, from: i64, to: i64) -> Option<Marker> {
    let (id, kind, t0) = (r["id"].as_str()?, r["kind"].as_str()?, r["t0"].as_i64()?);
    let t1 = r["t1"].as_i64().unwrap_or(t0).max(t0);
    if t1 < from || t0 > to {
        return None;
    }
    let x = |t: i64| ((t - from) as f64 / (to - from).max(1) as f64).clamp(0.0, 1.0) as f32;
    let when = if t1 == t0 { format!("{} ago", ago(to - t0)) } else { format!("{} to {} ago", ago(to - t0), ago(to - t1)) };
    let mut help = format!("{} {id}", kind_name(kind));
    for (key, word) in [("app", ""), ("tool", "by "), ("open_with", "opens in ")] {
        if let Some(v) = r[key].as_str() {
            help.push_str(&format!(" · {word}{v}"));
        }
    }
    help.push_str(&format!("\n{when}"));
    let breached: Vec<&str> = r["summary"]["breached"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    if !breached.is_empty() {
        help.push_str(&format!("\nBreached {}", breached.join(", ")));
    }
    help.push_str("\nClick to open it (perf_record_open)");
    Some(Marker { id: id.to_owned(), kind: kind.to_owned(), x0: x(t0), x1: x(t1), label: format!("{}, {when}", kind_name(kind)), help })
}

/// Whether a rule's limit is in its metric's own unit, so it can be drawn on the chart.
fn drawn_limit(r: &Rule) -> Option<f64> {
    match (r.stat, &r.limit) {
        (Stat::Mean | Stat::Min | Stat::Max | Stat::P50 | Stat::P90 | Stat::P95 | Stat::P99 | Stat::Last, Limit::Value(l)) => Some(*l),
        _ => None,
    }
}

/// What the worker's calls answered: `perf_check`, `perf_series` for the charts, and, for a range
/// past 15 minutes, `perf_series` over the raw last [`SCAN_S`] seconds for the breach scan.
#[derive(Clone, Debug)]
pub struct Answers {
    pub check: Result<Value, String>,
    pub series: Result<Value, String>,
    /// `None`: the charts are raw, and the scan reads them.
    pub scan: Option<Result<Value, String>>,
}

impl Answers {
    pub fn new(check: Result<Value, String>, series: Result<Value, String>) -> Answers {
        Answers { check, series, scan: None }
    }
}

/// A series' finite `(t, mean)` points for `metric` from a `perf_series` answer.
fn points(series: &Value, metric: &str) -> Vec<(i64, f64)> {
    let listed: &[Value] = series["series"].as_array().map_or(&[], Vec::as_slice);
    listed
        .iter()
        .find(|s| s["metric"] == metric)
        .and_then(|s| s["points"].as_array())
        .into_iter()
        .flatten()
        .filter_map(|p| Some((p["t"].as_i64()?, p["mean"].as_f64()?)))
        .filter(|(_, v)| v.is_finite())
        .collect()
}

impl Snapshot {
    /// A snapshot that says why the pane can't check.
    fn failed(device: &str, budget: String, why: String) -> Snapshot {
        Snapshot {
            device: device.to_owned(),
            budget,
            range: Range::DEFAULT,
            line: Line { verdict: Verdict::Error, text: format!("Can't check: {why}"), help: why },
            charts: Vec::new(),
            markers: Vec::new(),
            series_error: None,
        }
    }

    /// The pane's snapshot over `range` from the worker's `answers` for `rules` on a `platform`
    /// device, at `now` (Unix ms).
    pub fn build(device: &str, budget: String, rules: &[Rule], platform: Platform, range: Range, answers: &Answers, now: i64) -> Snapshot {
        let line = line(&answers.check);
        let (series, mut series_error) = match &answers.series {
            Ok(v) => (v, None),
            Err(e) => (&Value::Null, Some(e.clone())),
        };
        let span_ms = range.secs() * 1000;
        let to = series["to"].as_i64().unwrap_or(now);
        let from = to - span_ms;
        let x = |t: i64| ((t - from) as f64 / span_ms as f64).clamp(0.0, 1.0) as f32;
        // The raw samples the breach scan slides along: the charts' own when they are raw, else
        // the scan's answer; with a window before them so the first step judges a full one.
        let scan = match &answers.scan {
            None => Some(series),
            Some(Ok(v)) => Some(v),
            Some(Err(e)) => {
                series_error.get_or_insert_with(|| format!("the raw last {} min, so no breaches are marked: {e}", SCAN_S / 60));
                None
            }
        };
        let mut head = Head::new((range.secs().min(SCAN_S) + WINDOW_S) * 1000);
        let s_unit = |metric: &str| {
            series["series"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|s| s["metric"] == metric)
                .and_then(|s| s["unit"].as_str())
                .map(str::to_owned)
        };
        let mut charts = Vec::new();
        for metric in chart_metrics(rules) {
            let pts = points(series, &metric);
            for (t, v) in scan.map(|v| points(v, &metric)).unwrap_or_default() {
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
                unit: s_unit(&metric),
                last: pts.last().map(|&(_, v)| v),
                lo,
                hi,
                points: pts.iter().filter(|&&(t, _)| t >= from).map(|&(t, v)| [x(t), y(v)]).collect(),
                limits: limits.iter().map(|&(l, sev)| (y(l), sev)).collect(),
                bands: Vec::new(),
                records: Vec::new(),
                unreadable: None,
                metric,
            });
        }
        // Not a chart of its own: it says which of the frame rate's seconds nothing moved in.
        for (t, v) in scan.map(|v| points(v, STILL_METRIC)).unwrap_or_default() {
            head.push(STILL_METRIC, t, v);
        }
        let sampled = charts.iter().any(|c| c.metric.starts_with("frames.") && !c.points.is_empty());
        for c in charts.iter_mut().filter(|c| c.last.is_none()) {
            c.unreadable = unreadable(&answers.check, &c.metric, sampled);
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
        let mut markers: Vec<Marker> = series["records"].as_array().into_iter().flatten().filter_map(|r| marker(r, from, to)).collect();
        markers.sort_by(|a, b| a.x0.total_cmp(&b.x0).then(a.x1.total_cmp(&b.x1)));
        // Nothing sampled yet (the pane's own sampler is starting): say so, not "not evaluated".
        let line = if line.verdict == Verdict::NotEvaluated
            && series_error.is_none()
            && charts.iter().all(|c| c.points.is_empty() && c.unreadable.is_none())
        {
            Line { text: "Collecting…".to_owned(), ..line }
        } else {
            line
        };
        Snapshot { device: device.to_owned(), budget, range, line, charts, markers, series_error }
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
    pub range: Range,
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
    let (metrics, range) = (with_companions(chart_metrics(&rules)), job.range);
    let ask = |session: &mut Session, last_s: i64, step_s: i64| {
        call(session, "perf_series", &json!({"device": job.device, "metrics": metrics, "last_s": last_s, "step_s": step_s}))
    };
    let answers = if range.raw() {
        Answers::new(check, ask(session, range.secs() + WINDOW_S, 1))
    } else {
        let series = ask(session, range.secs(), range.step_s());
        Answers { check, series, scan: Some(ask(session, SCAN_S + WINDOW_S, 1)) }
    };
    Snapshot::build(&job.device, name, &rules, job.platform, range, &answers, now)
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

/// Starts sampling a device into the perf store (#4022); the handle stops it when dropped.
pub type Start = fn(&str) -> Box<dyn std::any::Any + Send>;

/// How long sampling goes on after the pane hides, so switching tabs and back doesn't restart it.
pub const LINGER: f64 = 5.0;

fn start_sampler(device: &str) -> Box<dyn std::any::Any + Send> {
    Box::new(sim_api::sample_device(device))
}

/// The device being sampled for the pane (one at a time), and since when the pane has hidden.
struct Sampling {
    device: String,
    _handle: Box<dyn std::any::Any + Send>,
    hidden: Option<f64>,
}

/// The pane's state: the last snapshot and its line to the API.
pub struct Perf {
    pub snapshot: Option<Snapshot>,
    /// What the charts span; the next check asks for it.
    pub range: Range,
    /// Counts the snapshots that changed what the pane shows: the charts' memo version.
    pub generation: u64,
    /// The device the check out (or the last one) is for.
    asked_for: Option<String>,
    pacer: Pacer,
    call: Call,
    /// Set in a live window: headless scenes and tests never start the thread.
    waker: Option<rune::Waker>,
    worker: Option<Worker>,
    start: Start,
    sampling: Option<Sampling>,
    /// Samplers started, for tests.
    pub sampled: u64,
    /// Checks sent, for tests.
    pub sent: u64,
}

impl Default for Perf {
    fn default() -> Self {
        let mut perf = Self::with_call(sim_api::call_method);
        perf.start = start_sampler;
        perf
    }
}

impl Perf {
    pub fn with_call(call: Call) -> Perf {
        Perf {
            snapshot: None,
            range: Range::DEFAULT,
            generation: 0,
            asked_for: None,
            pacer: Pacer::default(),
            call,
            waker: None,
            worker: None,
            start: |_| Box::new(()),
            sampling: None,
            sampled: 0,
            sent: 0,
        }
    }

    /// Replaces how sampling starts (tests count starts and drops).
    pub fn with_start(mut self, start: Start) -> Perf {
        self.start = start;
        self
    }

    /// The device being sampled for the pane, if any.
    pub fn sampling(&self) -> Option<&str> {
        self.sampling.as_ref().map(|s| s.device.as_str())
    }

    /// Keeps one device sampled while the pane shows it, moves the sampler when another is
    /// selected (dropping the old one stops it, and its late samples are not written), and stops it
    /// [`LINGER`] seconds after the pane hides. Only in a live window. Returns seconds until a
    /// stop is due.
    fn sample(&mut self, now: f64, device: Option<&str>) -> Option<f64> {
        self.waker.as_ref()?;
        match (device, self.sampling.as_mut()) {
            (Some(d), Some(s)) if s.device == d => s.hidden = None,
            (Some(d), _) => {
                self.sampling = None;
                self.sampling = Some(Sampling { device: d.to_owned(), _handle: (self.start)(d), hidden: None });
                self.sampled += 1;
            }
            (None, Some(s)) => {
                let since = *s.hidden.get_or_insert(now);
                if now - since >= LINGER {
                    self.sampling = None;
                } else {
                    return Some((since + LINGER - now).max(0.0));
                }
            }
            (None, None) => {}
        }
        None
    }

    /// Lets the pane reach the API; its thread starts at the first check, so a pane never shown
    /// never starts one.
    pub fn connect(&mut self, waker: rune::Waker) {
        self.waker = Some(waker);
    }

    /// Shows `range`: its charts start empty and are asked for at the next poll. Returns whether
    /// it changed.
    pub fn set_range(&mut self, range: Range) -> bool {
        if self.range == range {
            return false;
        }
        self.range = range;
        self.snapshot = None;
        self.generation += 1;
        self.pacer = Pacer { in_flight: self.pacer.in_flight, asked: None };
        true
    }

    /// Takes a snapshot in (on the UI thread): kept only if it is for the device and range the
    /// pane shows. Returns whether what the pane shows changed.
    pub fn apply(&mut self, snap: Snapshot) -> bool {
        if self.asked_for.as_deref() != Some(snap.device.as_str()) || snap.range != self.range || self.snapshot.as_ref() == Some(&snap) {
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
        let stop = self.sample(now, want.as_ref().map(|w| w.device));
        let Some(want) = want else { return (changed, stop) };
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
                range: self.range,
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

/// A record kind's marker color: captures, then problems, then checks.
fn kind_color(kind: &str) -> Color {
    match kind {
        "budget_breach" => severity_color(Severity::Error),
        "long_frames" | "hang" | "app_death" => severity_color(Severity::Warning),
        "audit" => tok::accent(4, true),
        _ => tok::accent(1, true),
    }
}

/// The range chips in the pane's header, the shown one filled.
fn range_chips(shown: Range, t: Theme) -> Vec<El> {
    Range::ALL
        .iter()
        .map(|&r| {
            let on = r == shown;
            row()
                .key(format!("perf-range:{}", r.id()))
                .role("button")
                .label(format!("Show {}", r.words()))
                .help(if on { format!("The charts show {}", r.words()) } else { format!("Show {}", r.words()) })
                .h(22.0)
                .px(6.0)
                .center_y()
                .radius(radius::SM)
                .fill(if on { tok::accent(0, true) } else { t.control_off })
                .hover(t.hover)
                .on_press(move |s: &mut State| {
                    s.perf.set_range(r);
                })
                .child(text(r.label().to_owned()).font(type_::LABEL).color(t.text))
        })
        .collect()
}

/// The records lane under the charts, `w` points wide on their time axis: a marker per record at
/// its span, each opening its record.
fn records_lane(markers: &[Marker], range: Range, w: f32, t: Theme) -> El {
    let heading = match markers.len() {
        0 => format!("No perf records in {}", range.words()),
        1 => format!("1 perf record in {}", range.words()),
        n => format!("{n} perf records in {}", range.words()),
    };
    let mut lane = el().key("perf-markers").role("group").label(heading.clone()).size(w, LANE_H).radius(radius::SM).fill(t.hover);
    for m in markers {
        let mw = ((m.x1 - m.x0) * w).max(MARK_W);
        let left = (m.x0 * w).min(w - mw).max(0.0);
        let id = m.id.clone();
        lane = lane.child(
            el().key(format!("perf-marker:{}", m.id))
                .role("button")
                .label(m.label.clone())
                .help(m.help.clone())
                .absolute(left, 2.0)
                .size(mw, LANE_H - 4.0)
                .radius(radius::SM)
                .fill(kind_color(&m.kind))
                .on_press(move |s: &mut State| crate::timeline::open_record(s, &id)),
        );
    }
    col()
        .key("perf-records")
        .w_full()
        .gap(4.0)
        .child(text(heading).key("perf-records-heading").font(type_::LABEL).color(t.text_secondary))
        .child(lane)
}

/// One chart over `range`, `w` points wide: the breach bands under the line, the limits as thin
/// lines, the series, and the breach records' ticks; each band named under it.
fn chart(c: &Chart, range: Range, w: f32, t: Theme) -> El {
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
    let heading = match (c.last, &c.unreadable) {
        (_, Some(why)) => format!("{} · can't read on this device: {why}", c.metric),
        (Some(v), _) => format!("{} · {}", c.metric, with_unit(v, c.unit.as_deref())),
        (None, None) => format!("{} · no samples in {}", c.metric, range.words()),
    };
    let mut help = format!("{}: {} to {} over {}", c.metric, fmt_num(c.lo), fmt_num(c.hi), range.words());
    if !range.raw() {
        help.push_str(&format!("\n{} s points; breaches scanned over the last {} min", range.step_s(), SCAN_S / 60));
    }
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
                .label(format!("{} over {}", c.metric, range.words()))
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
        return crate::sidebar::no_device_for(s, PaneId::Performance, &why, t);
    }
    let range = s.perf.range;
    let mut c =
        col().key("panel-performance").w_full().gap(8.0).child(crate::sidebar::header(PaneId::Performance, range_chips(range, t), t));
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
        text(format!("{} · the last {WINDOW_S} s judged, {} shown", snap.budget, range.words()))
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
        c = c.child(memo(format!("perf-chart:{}", chart_data.metric), (generation, w.to_bits(), dark), || {
            chart(chart_data, snap.range, w, t)
        }));
    }
    c.child(memo("perf-records", (generation, w.to_bits(), dark), || records_lane(&snap.markers, snap.range, w, t)))
}

// ----- scenes -----------------------------------------------------------------------------------

/// A fixture span of the default range: frames at 60 fps, then a stretch of `slow` seconds at 40 fps ending
/// `quiet` seconds before now, with long frames in it; CPU steady at 35%.
fn fixture(now: i64, slow: i64, quiet: i64) -> Value {
    let from = now - Range::DEFAULT.secs() * 1000;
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
/// with the check's answer as `perf_check` gives it for that window, and with `records` a record
/// of every kind.
fn scene_snapshot(device: &str, breach: bool, records: bool) -> Snapshot {
    let now = 1_796_000_000_000;
    let mut series = fixture(now, if breach { 120 } else { 0 }, 0);
    if records {
        series["records"] = records_fixture(now, Range::DEFAULT.secs());
    }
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
    Snapshot::build(device, budget_name(None), &rules, Platform::Ios, Range::DEFAULT, &Answers::new(Ok(check), Ok(series)), now)
}

/// When the records fixture's record of `kind` starts: the kinds spread along the last `span_s`
/// seconds in `KINDS`' order.
fn records_t0(now: i64, span_s: i64, kind: &str) -> i64 {
    let kinds = sim_core::perf::record::KINDS;
    let i = kinds.iter().position(|k| *k == kind).unwrap_or(0) as i64;
    now - span_s * 1000 + (i * 2 + 1) * span_s * 1000 / (kinds.len() as i64 * 2 + 1)
}

/// A record of every kind the store keeps, as `perf_series` lists them, spread along the last
/// `span_s` seconds; the captures and the breach last a while, the events are instants.
fn records_fixture(now: i64, span_s: i64) -> Value {
    let records: Vec<Value> = sim_core::perf::record::KINDS
        .iter()
        .map(|&kind| {
            let t0 = records_t0(now, span_s, kind);
            let t1 = if matches!(kind, "hang" | "app_death") { t0 } else { t0 + span_s * 1000 / 40 };
            let mut r = json!({"id": format!("{kind}-{t0}-a1b2c3"), "kind": kind, "device": "fixture", "app": "com.example.shop",
                "t0": t0, "t1": t1, "tool": "simee", "summary": {}});
            if kind == "trace" {
                r["open_with"] = json!("perfetto");
            }
            if kind == "budget_breach" {
                r["summary"] = json!({"breached": ["frames.fps p50 >= 55 error"]});
            }
            r
        })
        .collect();
    json!(records)
}

/// Puts a scene's snapshot in the pane, for the device the scene selects: the `pane-performance`
/// scenes' demo (a breach).
pub fn demo(s: &mut State) {
    put(s, true, false);
}

fn put(s: &mut State, breach: bool, records: bool) {
    let device = s.selected.clone().unwrap_or_default();
    s.perf.asked_for = Some(device.clone());
    s.perf.apply(scene_snapshot(&device, breach, records));
}

fn show(s: &mut State, breach: bool) {
    crate::sidebar::scene(s, PaneId::Performance, false, true);
    put(s, breach, false);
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

/// `perf-records`: the breaching device with a record of every kind in the range, each a marker
/// on the records lane under the charts.
pub fn records_scene(s: &mut State) {
    crate::sidebar::scene(s, PaneId::Performance, false, true);
    put(s, true, true);
}

/// The Performance pane's headless scenes (#670).
pub static SCENES: &[crate::Scene] = &[
    ("perf-breach", breach_scene),
    ("perf-pass", pass_scene),
    ("perf-records", records_scene),
    ("perf-records-light", |s| {
        records_scene(s);
        s.dark = false;
    }),
];

#[cfg(test)]
mod tests;
