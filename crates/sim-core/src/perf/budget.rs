//! Performance budgets and regression checks (#670) over the recorded series: what `perf_check`
//! evaluates, the same on both platforms.
//!
//! **A budget** is a small TOML or JSON document of rules, for an app (or any) and optionally a
//! form factor. A rule is a metric, a statistic ([`Stat`]), a comparison, a limit and a severity,
//! written as one line or as a table:
//!
//! ```text
//! frames.fps p50 >= 55 error            an absolute limit
//! frames.long per_min <= 3 warning
//! frames.interval_p95_ms <= 18          the statistic defaults to p50, the severity to error
//! mem.footprint growth <= 1.5x          growth is a ratio
//! startup.cold p50 <= 800 ms            a unit converts to the metric's (ms, s, KB..GiB, %)
//! cpu.pct p50 <= 1.2x baseline          a limit relative to a saved baseline's same statistic
//! ```
//!
//! **Two kinds of limit.** An absolute limit is a hard line, judged on the window alone (as a
//! Lighthouse CI assertion's `maxNumericValue` is). A baseline-relative limit (`1.2x baseline`) is a
//! regression check, and a breach needs two things, as Perfherder, the Chromium perf dashboard
//! and criterion.rs each require both a relative change and evidence it isn't noise: the value is
//! past `factor × baseline`, **and** its distance from the baseline is at least [`NOISE_SCORE`]
//! times the combined noise of the two windows (each one's [`Window::spread`], and the run-to-run
//! spread a baseline learns as runs are folded in). Short device sessions are too few independent
//! runs for a rank test (benchstat asks for 10 or more), so the noise gate is this t-like score.
//!
//! **Verdicts.** Each rule passes, warns (a `warning` rule breached), fails (an `error` rule
//! breached) or is `not_evaluated` with the reason: no samples in the window, a metric this
//! platform doesn't record, no (or an expired) baseline, a frame rate on a still screen ([`judged`]
//! leaves out the seconds nothing moved in). A rule is never passed silently. The
//! check fails when a breach reaches `fail_on` (`error` by default, `warning`, or `never`), and is
//! `not_evaluated` when no rule could be evaluated at all.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt;

use serde::Serialize;
use serde_json::{Map, Value};

use super::baseline::Baseline;
use super::stats::{Stat, Window, exact_over};
use super::tier::Agg;
use super::valid_metric;
use crate::form_factor::FormFactor;
use crate::platform::Platform;

/// A baseline-relative breach is real only when its distance from the baseline is at least this
/// many times the windows' combined noise (Perfherder's low-confidence boundary is |t| < 3).
pub const NOISE_SCORE: f64 = 3.0;

/// The tolerance of the regression rules a check makes from a baseline when no budget is given:
/// 10%, the Chromium perf dashboard's minimum relative change.
pub const DEFAULT_TOLERANCE: f64 = 0.10;

/// How a rule compares a value with its limit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum Op {
    #[serde(rename = "<=")]
    Le,
    #[serde(rename = "<")]
    Lt,
    #[serde(rename = ">=")]
    Ge,
    #[serde(rename = ">")]
    Gt,
}

impl Op {
    fn parse(s: &str) -> Option<Op> {
        Some(match s {
            "<=" => Op::Le,
            "<" => Op::Lt,
            ">=" => Op::Ge,
            ">" => Op::Gt,
            _ => return None,
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Op::Le => "<=",
            Op::Lt => "<",
            Op::Ge => ">=",
            Op::Gt => ">",
        }
    }

    /// Whether `value` keeps to `limit`.
    pub fn holds(self, value: f64, limit: f64) -> bool {
        match self {
            Op::Le => value <= limit,
            Op::Lt => value < limit,
            Op::Ge => value >= limit,
            Op::Gt => value > limit,
        }
    }
}

/// How much a breach of a rule matters.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Warning,
    Error,
}

impl Severity {
    fn parse(s: &str) -> Option<Severity> {
        match s.to_ascii_lowercase().as_str() {
            "warning" | "warn" => Some(Severity::Warning),
            "error" => Some(Severity::Error),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Severity::Warning => "warning",
            Severity::Error => "error",
        }
    }
}

/// Which breaches fail a check.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum FailOn {
    /// `error` rules' breaches (Lighthouse CI's `error` level: a non-zero exit).
    #[default]
    Error,
    /// Any breach.
    Warning,
    /// None: the check reports, and passes.
    Never,
}

impl FailOn {
    pub fn parse(s: &str) -> Option<FailOn> {
        match s.to_ascii_lowercase().as_str() {
            "error" => Some(FailOn::Error),
            "warning" | "warn" => Some(FailOn::Warning),
            "never" => Some(FailOn::Never),
            _ => None,
        }
    }

    fn fails(self, s: Severity) -> bool {
        match self {
            FailOn::Error => s == Severity::Error,
            FailOn::Warning => true,
            FailOn::Never => false,
        }
    }
}

/// A rule's limit.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Limit {
    /// A value in the statistic's unit.
    Value(f64),
    /// This many times the baseline's same statistic.
    Baseline(f64),
}

/// One rule of a budget.
#[derive(Clone, Debug, PartialEq)]
pub struct Rule {
    /// The rule as written (a table's, as its line would read).
    pub text: String,
    pub metric: String,
    pub stat: Stat,
    pub op: Op,
    pub limit: Limit,
    pub severity: Severity,
}

impl fmt::Display for Rule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}

/// The unit a metric is recorded in, when it is known: the shared metrics' ([`super::unit`]), then
/// by name (`_ms`, a signpost's `.ms`, `_s`, `_pct`, `startup.` in ms).
pub fn metric_unit(metric: &str) -> Option<&'static str> {
    super::unit(metric).or(if metric.ends_with("_ms") || metric.ends_with(".ms") || metric.starts_with("startup.") {
        Some("ms")
    } else if metric.ends_with("_s") {
        Some("s")
    } else if metric.ends_with("_pct") {
        Some("%")
    } else {
        None
    })
}

/// Whether a lower value of `metric` is better (`Some(true)`), a higher (`Some(false)`), or it
/// depends (`None`): what the regression rules made from a baseline compare in.
pub fn lower_is_better(metric: &str) -> Option<bool> {
    match metric {
        "frames.fps" => Some(false),
        "frames.idle_s" => None,
        m if m.starts_with("native.") => None,
        m if ["frames.", "cpu.", "mem.", "energy.", "startup."].iter().any(|p| m.starts_with(p))
            || m.ends_with("_ms")
            || m.ends_with(".ms") =>
        {
            Some(true)
        }
        _ => None,
    }
}

/// `limit`'s number and unit suffix (`800ms`, `1.5x`, `512 MiB`) converted to the unit `metric`'s
/// `stat` is in; `Err` when the suffix doesn't fit it.
fn scale(n: f64, suffix: &str, metric: &str, stat: Stat) -> Result<f64, String> {
    let unit = metric_unit(metric);
    let time = |to: &str, factor_ms: f64| match unit {
        Some("ms") => Ok(n * factor_ms),
        Some("s") => Ok(n * factor_ms / 1000.0),
        _ => Err(format!("`{n}{to}` is a time, and `{metric}` isn't recorded in ms or s")),
    };
    let bytes = |factor: f64| match unit {
        Some("bytes") => Ok(n * factor),
        _ => Err(format!("`{n}{suffix}` is a size, and `{metric}` isn't recorded in bytes")),
    };
    match suffix.to_ascii_lowercase().as_str() {
        "" => Ok(n),
        "x" if stat == Stat::Growth => Ok(n),
        "x" => Err(format!("`{n}x` is a ratio: it needs the `growth` statistic, or `baseline` after it")),
        "%" if unit.is_some_and(|u| u.contains('%')) => Ok(n),
        "%" => Err(format!("`{n}%` is a percentage, and `{metric}` isn't one")),
        _ if matches!(stat, Stat::Growth | Stat::Count) => Err(format!("`{stat}` has no unit: write the bare number, not `{n}{suffix}`")),
        "ms" => time("ms", 1.0),
        "s" => time("s", 1000.0),
        "b" => bytes(1.0),
        "kb" => bytes(1e3),
        "mb" => bytes(1e6),
        "gb" => bytes(1e9),
        "kib" => bytes(1024.0),
        "mib" => bytes(1024.0 * 1024.0),
        "gib" => bytes(1024.0 * 1024.0 * 1024.0),
        other => Err(format!("`{other}` isn't a unit a limit can have (x, %, ms, s, B, KB, MB, GB, KiB, MiB, GiB)")),
    }
}

/// A number and the letters glued to its end: `800ms` is `(800, "ms")`.
fn number(token: &str) -> Option<(f64, &str)> {
    let end = token.find(|c: char| !(c.is_ascii_digit() || matches!(c, '.' | '-' | '+' | 'e' | 'E'))).unwrap_or(token.len());
    let (num, rest) = token.split_at(end);
    num.parse::<f64>().ok().filter(|n| n.is_finite()).map(|n| (n, rest))
}

/// Parses one rule line: `<metric> [<stat>] <op> <limit>[<unit>] [baseline] [<severity>]`.
pub fn parse_rule(line: &str) -> Result<Rule, String> {
    let text = line.split_whitespace().collect::<Vec<_>>().join(" ");
    let bad = |why: String| format!("budget rule `{text}`: {why}");
    let mut t = text.split(' ').peekable();
    let metric = t.next().filter(|m| !m.is_empty()).ok_or_else(|| bad("it is empty".into()))?;
    if !valid_metric(metric) {
        return Err(bad(format!("`{metric}` isn't a metric name")));
    }
    let stat = match t.peek() {
        Some(s) if Op::parse(s).is_none() => {
            let s = t.next().unwrap_or_default();
            Stat::parse(s).ok_or_else(|| {
                bad(format!("`{s}` isn't a statistic ({})", Stat::ALL.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")))
            })?
        }
        _ => Stat::P50,
    };
    let op = t.next().ok_or_else(|| bad("no comparison: <=, <, >= or >".into()))?;
    let op = Op::parse(op).ok_or_else(|| bad(format!("`{op}` isn't a comparison: <=, <, >= or >")))?;
    let limit = t.next().ok_or_else(|| bad("no limit after the comparison".into()))?;
    let (n, mut suffix) = number(limit).ok_or_else(|| bad(format!("`{limit}` isn't a number")))?;
    // A unit may be its own word (`800 ms`); `baseline` or a severity isn't one.
    if suffix.is_empty()
        && let Some(next) = t.peek()
        && !next.eq_ignore_ascii_case("baseline")
        && Severity::parse(next).is_none()
    {
        suffix = t.next().unwrap_or_default();
    }
    let relative = t.next_if(|w| w.eq_ignore_ascii_case("baseline")).is_some();
    let limit = if relative {
        if !suffix.eq_ignore_ascii_case("x") {
            return Err(bad(format!("a baseline limit is a factor, `{n}x baseline`, not `{n}{suffix} baseline`")));
        }
        if n <= 0.0 {
            return Err(bad(format!("a baseline factor is above 0, not {n}")));
        }
        Limit::Baseline(n)
    } else {
        Limit::Value(scale(n, suffix, metric, stat).map_err(bad)?)
    };
    let severity = match t.next() {
        Some(s) => Severity::parse(s).ok_or_else(|| bad(format!("`{s}` isn't a severity: error or warning")))?,
        None => Severity::Error,
    };
    if let Some(extra) = t.next() {
        return Err(bad(format!("`{extra}` after the severity")));
    }
    Ok(Rule { text: text.clone(), metric: metric.to_owned(), stat, op, limit, severity })
}

/// A rule written as a table: `{metric, stat?, op, limit, unit?, baseline?, severity?}`, where
/// `limit` is a number or a limit as a line has it (`"800 ms"`, `"1.2x baseline"`).
fn rule_of_table(t: &Map<String, Value>) -> Result<Rule, String> {
    const KEYS: [&str; 7] = ["metric", "stat", "op", "limit", "unit", "baseline", "severity"];
    if let Some(k) = t.keys().find(|k| !KEYS.contains(&k.as_str())) {
        return Err(format!("unknown key `{k}` in a budget rule ({})", KEYS.join(", ")));
    }
    let s = |k: &str| -> Result<Option<String>, String> {
        match t.get(k) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) => Ok(Some(s.clone())),
            Some(Value::Number(n)) if k == "limit" => Ok(Some(n.to_string())),
            Some(v) => Err(format!("a budget rule's `{k}` is a string{}, not {v}", if k == "limit" { " or a number" } else { "" })),
        }
    };
    let need = |k: &str| s(k)?.ok_or_else(|| format!("a budget rule needs `{k}`: {}", Value::Object(t.clone())));
    let mut line = vec![need("metric")?];
    line.extend(s("stat")?);
    line.push(need("op")?);
    line.push(need("limit")?);
    line.extend(s("unit")?);
    match t.get("baseline") {
        None | Some(Value::Null | Value::Bool(false)) => {}
        Some(Value::Bool(true)) => line.push("baseline".into()),
        Some(v) => return Err(format!("a budget rule's `baseline` is true or false, not {v}")),
    }
    line.extend(s("severity")?);
    parse_rule(&line.join(" "))
}

fn parse_rules(v: &Value) -> Result<Vec<Rule>, String> {
    match v {
        Value::Array(items) => items
            .iter()
            .map(|r| match r {
                Value::String(line) => parse_rule(line),
                Value::Object(t) => rule_of_table(t),
                other => Err(format!("a budget rule is a line or a table, not {other}")),
            })
            .collect(),
        Value::String(line) => Ok(vec![parse_rule(line)?]),
        other => Err(format!("`rules` is a list of rules, not {other}")),
    }
}

/// One budget: its rules, and what it applies to.
#[derive(Clone, Debug, PartialEq)]
pub struct Budget {
    /// The app it is for; `None` for any.
    pub app: Option<String>,
    /// The form factor it is for; `None` for any.
    pub form_factor: Option<FormFactor>,
    pub rules: Vec<Rule>,
}

impl Budget {
    fn applies(&self, app: Option<&str>, form_factor: Option<FormFactor>) -> bool {
        self.app.as_deref().is_none_or(|a| Some(a) == app) && self.form_factor.is_none_or(|f| Some(f) == form_factor)
    }

    fn describe(&self) -> String {
        match (&self.app, self.form_factor) {
            (None, None) => "any app".into(),
            (Some(a), None) => format!("app {a}"),
            (None, Some(f)) => format!("{} devices", f.as_str()),
            (Some(a), Some(f)) => format!("app {a} on {} devices", f.as_str()),
        }
    }
}

/// A budget document: one or more budgets.
#[derive(Clone, Debug, PartialEq)]
pub struct Document {
    pub budgets: Vec<Budget>,
}

fn budget_of_table(t: &Map<String, Value>) -> Result<Budget, String> {
    const KEYS: [&str; 5] = ["app", "form_factor", "rules", "name", "description"];
    if let Some(k) = t.keys().find(|k| !KEYS.contains(&k.as_str())) {
        return Err(format!("unknown key `{k}` in a budget ({})", KEYS.join(", ")));
    }
    let app = match t.get("app") {
        None | Some(Value::Null) => None,
        Some(Value::String(a)) if !a.is_empty() => Some(a.clone()),
        Some(v) => return Err(format!("a budget's `app` is an app id, not {v}")),
    };
    let form_factor = match t.get("form_factor") {
        None | Some(Value::Null) => None,
        Some(Value::String(f)) => Some(FormFactor::parse(f).ok_or_else(|| {
            format!("`{f}` isn't a form factor ({})", FormFactor::ALL.iter().map(|f| f.as_str()).collect::<Vec<_>>().join(", "))
        })?),
        Some(v) => return Err(format!("a budget's `form_factor` is a name, not {v}")),
    };
    let rules = parse_rules(t.get("rules").ok_or("a budget needs `rules`")?)?;
    Ok(Budget { app, form_factor, rules })
}

impl Document {
    /// A document as JSON: a budget (`{app?, form_factor?, rules}`), several (`{budgets: [...]}`,
    /// or `budget`, as TOML's `[[budget]]` reads), or a bare list of rules.
    pub fn from_value(v: &Value) -> Result<Document, String> {
        let budgets = match v {
            Value::Array(_) | Value::String(_) => vec![Budget { app: None, form_factor: None, rules: parse_rules(v)? }],
            Value::Object(t) => match t.get("budgets").or_else(|| t.get("budget")) {
                Some(list) => {
                    if let Some(k) = t.keys().find(|k| !["budgets", "budget", "name", "description"].contains(&k.as_str())) {
                        return Err(format!("`{k}` goes inside a budget of `budgets`, not beside it"));
                    }
                    match list {
                        Value::Array(items) => items
                            .iter()
                            .map(|b| b.as_object().ok_or(format!("a budget is a table, not {b}")).and_then(budget_of_table))
                            .collect::<Result<_, _>>()?,
                        Value::Object(b) => vec![budget_of_table(b)?],
                        other => return Err(format!("`budgets` is a list of budgets, not {other}")),
                    }
                }
                None => vec![budget_of_table(t)?],
            },
            other => return Err(format!("a budget is a table or a list of rules, not {other}")),
        };
        if budgets.iter().all(|b| b.rules.is_empty()) {
            return Err("the budget has no rules".into());
        }
        Ok(Document { budgets })
    }

    /// A document's text: JSON when it starts with `{` or `[`, else TOML.
    pub fn parse(text: &str) -> Result<Document, String> {
        let trimmed = text.trim_start();
        let v = if trimmed.starts_with('{') || trimmed.starts_with('[') && !trimmed.starts_with("[[") && !is_toml_table(trimmed) {
            serde_json::from_str(text).map_err(|e| format!("the budget isn't valid JSON: {e}"))?
        } else {
            toml_value(text)?
        };
        Document::from_value(&v)
    }

    /// The rules for `app` on a `form_factor` device: every budget's that applies. `Err` names what
    /// the document has when none does.
    pub fn rules_for(&self, app: Option<&str>, form_factor: Option<FormFactor>) -> Result<Vec<Rule>, String> {
        let rules: Vec<Rule> = self.budgets.iter().filter(|b| b.applies(app, form_factor)).flat_map(|b| b.rules.clone()).collect();
        if rules.is_empty() {
            let has: Vec<String> = self.budgets.iter().map(Budget::describe).collect();
            let check = match (app, form_factor) {
                (None, None) => "a check that names no app or form factor".to_owned(),
                (Some(a), None) => format!("app {a}"),
                (None, Some(f)) => format!("a {} device", f.as_str()),
                (Some(a), Some(f)) => format!("app {a} on a {} device", f.as_str()),
            };
            return Err(format!(
                "no budget applies to {check}: the document has budgets for {}; pass the `app` or `form_factor` one is for",
                has.join("; ")
            ));
        }
        Ok(rules)
    }
}

/// Whether `text` (starting with `[`) is a TOML table header like `[budget]`, not a JSON array.
fn is_toml_table(text: &str) -> bool {
    let line = text.lines().next().unwrap_or_default().trim();
    line.len() > 2
        && line.ends_with(']')
        && line[1..line.len() - 1].chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

/// A TOML document as the JSON value it describes.
fn toml_value(text: &str) -> Result<Value, String> {
    use toml_edit::{Item, Value as T};
    fn value(v: &T) -> Value {
        match v {
            T::String(s) => Value::String(s.value().clone()),
            T::Integer(i) => Value::from(*i.value()),
            T::Float(f) => serde_json::Number::from_f64(*f.value()).map_or(Value::Null, Value::Number),
            T::Boolean(b) => Value::Bool(*b.value()),
            T::Datetime(d) => Value::String(d.value().to_string()),
            T::Array(a) => Value::Array(a.iter().map(value).collect()),
            T::InlineTable(t) => Value::Object(t.iter().map(|(k, v)| (k.to_owned(), value(v))).collect()),
        }
    }
    fn item(i: &Item) -> Value {
        match i {
            Item::None => Value::Null,
            Item::Value(v) => value(v),
            Item::Table(t) => Value::Object(t.iter().map(|(k, v)| (k.to_owned(), item(v))).collect()),
            Item::ArrayOfTables(a) => {
                Value::Array(a.iter().map(|t| Value::Object(t.iter().map(|(k, v)| (k.to_owned(), item(v))).collect())).collect())
            }
        }
    }
    let doc: toml_edit::DocumentMut = text.parse().map_err(|e| format!("the budget isn't valid TOML: {e}"))?;
    Ok(item(doc.as_item()))
}

/// The regression rules a check makes from `baseline` when no budget is given: each metric whose
/// better direction is known ([`lower_is_better`]), its p50 (a count's `per_min`) within
/// `tolerance` of the baseline's, at `error`.
pub fn regression_rules(baseline: &Baseline, tolerance: f64) -> Vec<Rule> {
    let mut rules = Vec::new();
    for metric in baseline.metrics.keys() {
        let Some(lower) = lower_is_better(metric) else { continue };
        let stat = if metric == "frames.long" { Stat::PerMin } else { Stat::P50 };
        let (op, factor) = if lower { (Op::Le, 1.0 + tolerance) } else { (Op::Ge, (1.0 - tolerance).max(0.0)) };
        let text = format!("{metric} {stat} {} {}x baseline error", op.as_str(), round(factor));
        rules.push(Rule { text, metric: metric.clone(), stat, op, limit: Limit::Baseline(factor), severity: Severity::Error });
    }
    rules
}

/// Whether `simee serve`'s sampler (`SIMEE_PERF_SAMPLE`) is what records `metric`: not a signpost
/// collection's intervals, a startup or an app's own metrics.
fn sampler_metric(metric: &str) -> bool {
    ["frames.", "cpu.", "mem.", "energy.", "host."].iter().any(|p| metric.starts_with(p))
}

/// `v` to 6 significant decimals, for text.
fn round(v: f64) -> f64 {
    (v * 1e6).round() / 1e6
}

/// Why `platform` can't record `metric`, if it can't: the other platform's `native.` detail.
pub fn gap(platform: Platform, metric: &str) -> Option<&'static str> {
    match platform {
        Platform::Ios if metric.starts_with("native.android.") => Some("an Android-only metric: iOS devices don't record it"),
        Platform::Android if metric.starts_with("native.ios.") => Some("an iOS-only metric: Android devices don't record it"),
        _ => None,
    }
}

/// A rule's verdict.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Pass,
    /// A `warning` rule breached.
    Warn,
    /// An `error` rule breached.
    Fail,
    NotEvaluated,
}

/// One rule's result.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Outcome {
    pub rule: String,
    pub metric: String,
    pub stat: &'static str,
    pub op: Op,
    pub severity: Severity,
    pub unit: Option<String>,
    /// The statistic over the window.
    pub value: Option<f64>,
    /// The limit it was held to (a baseline-relative one resolved).
    pub limit: Option<f64>,
    /// The baseline's same statistic, `value - baseline`, and that as a percentage of it.
    pub baseline: Option<f64>,
    pub delta: Option<f64>,
    pub delta_pct: Option<f64>,
    /// The combined noise (standard error) of the window and the baseline, and the distance from
    /// the baseline in those units: what a baseline-relative breach is held to ([`NOISE_SCORE`]).
    pub noise: Option<f64>,
    pub score: Option<f64>,
    /// Samples in the window, and whether the value is exact (raw samples) or read from rollups.
    pub samples: u64,
    pub exact: bool,
    pub verdict: Verdict,
    pub reason: Option<String>,
}

/// A window of each metric a check reads: its points (oldest first) and whether they are raw.
pub type Series = BTreeMap<String, (Vec<Agg>, bool)>;

/// A rule needs at least this many samples in its window, unless the check says otherwise: two a
/// chunk of [`stats::CHUNKS`](super::stats::CHUNKS), so the window's noise can be measured.
pub const MIN_SAMPLES: u64 = 10;

/// A host whose 1-minute load is over this many runnable tasks a CPU is loaded: its devices share
/// CPUs, and a slowdown can be the host's rather than the app's.
pub const LOADED_HOST: f64 = 1.0;

/// The host's 1-minute load over its CPUs, as a sampler records it beside a device's own metrics:
/// a check and a baseline take the peak over their window, not the load when they run.
pub const HOST_LOAD_METRIC: &str = "host.load_per_cpu";

/// The highest host load a window of [`HOST_LOAD_METRIC`] points holds, `None` when it holds none.
pub fn peak_load(points: &[super::tier::Agg]) -> Option<f64> {
    points.iter().map(|p| p.max).filter(|l| l.is_finite()).reduce(f64::max)
}

/// The frame rate, and the series a sampler records beside it that is 1 while the screen is still.
const FPS_METRIC: &str = "frames.fps";
pub const STILL_METRIC: &str = "frames.still";

/// How a reason about a still screen starts, for a front end that words it its own way.
pub const STILL_REASON: &str = "the screen was still";

/// `metrics` and what judging them reads too: the still series beside the frame rate.
pub fn with_companions(mut metrics: Vec<String>) -> Vec<String> {
    if metrics.iter().any(|m| m == FPS_METRIC) && !metrics.iter().any(|m| m == STILL_METRIC) {
        metrics.push(STILL_METRIC.to_owned());
    }
    metrics
}

/// `metric`'s points that can be judged, and how many samples were left out: a frame rate read while
/// nothing moved isn't one, so those are dropped where the series says the screen was still for the
/// whole of the point.
pub fn judged<'a>(series: &'a Series, metric: &str) -> (Cow<'a, [Agg]>, u64) {
    let points = series.get(metric).map_or(&[][..], |(p, _)| p.as_slice());
    let still = series.get(STILL_METRIC).map_or(&[][..], |(p, _)| p.as_slice());
    if metric != FPS_METRIC || still.is_empty() {
        return (Cow::Borrowed(points), 0);
    }
    let at_rest = |t: i64| still.binary_search_by_key(&t, |s| s.t).is_ok_and(|i| still[i].min >= 1.0);
    let (rest, moving): (Vec<Agg>, Vec<Agg>) = points.iter().partition(|p| at_rest(p.t));
    (Cow::Owned(moving), rest.iter().map(|p| u64::from(p.count)).sum())
}

/// What a check compares with, and how strict it is.
#[derive(Clone, Copy, Debug)]
pub struct Against<'a> {
    pub baseline: Option<&'a Baseline>,
    pub platform: Platform,
    /// The time the check runs at, Unix ms (a baseline past `expires` isn't trusted).
    pub now: i64,
    /// The app the check is for: a baseline recorded for another app isn't compared with.
    pub app: Option<&'a str>,
    /// Fewer samples than this in a rule's window make it `not_evaluated` ([`MIN_SAMPLES`]).
    pub min_samples: u64,
    /// Whether a statistic read from rollups' means (a window raw retention no longer keeps) may
    /// decide a verdict.
    pub allow_inexact: bool,
    /// The host's 1-minute load over its CPUs when the check runs, if known ([`LOADED_HOST`]).
    pub host_load: Option<f64>,
    /// The load over its CPUs above which the host is loaded ([`LOADED_HOST`] by default).
    pub max_host_load: f64,
}

impl<'a> Against<'a> {
    /// A check of a `platform` device at `now` with no baseline and the defaults.
    pub fn new(platform: Platform, now: i64) -> Against<'a> {
        Against {
            baseline: None,
            platform,
            now,
            app: None,
            min_samples: MIN_SAMPLES,
            allow_inexact: false,
            host_load: None,
            max_host_load: LOADED_HOST,
        }
    }
}

/// Whether a host load (over its CPUs) is above `max`: a loaded host's.
pub fn loaded(host_load: Option<f64>, max: f64) -> bool {
    host_load.is_some_and(|l| l > max)
}

/// Evaluates `rule` over its metric's window in `series`.
pub fn evaluate(rule: &Rule, series: &Series, at: Against<'_>) -> Outcome {
    let raw = series.get(&rule.metric).is_none_or(|(_, r)| *r);
    let (points, still) = judged(series, &rule.metric);
    let w = Window::new(&points, raw);
    let value = w.stat(rule.stat);
    let mut o = Outcome {
        rule: rule.text.clone(),
        metric: rule.metric.clone(),
        stat: rule.stat.as_str(),
        op: rule.op,
        severity: rule.severity,
        unit: rule.stat.unit(metric_unit(&rule.metric)),
        value,
        limit: None,
        baseline: None,
        delta: None,
        delta_pct: None,
        noise: None,
        score: None,
        samples: w.samples(),
        exact: w.exact(rule.stat),
        verdict: Verdict::NotEvaluated,
        reason: None,
    };
    // The baseline's statistic and its noise, when there is a trusted one that compares like with
    // like: the same app, read the same way (raw samples or rollups' means).
    let base = match at.baseline {
        None => Err("the rule compares with a baseline: pass `baseline` (perf_baseline records one)".to_owned()),
        Some(b) if b.expired(at.now) => {
            Err(format!("baseline `{}` expired at {} (its TTL): record it again with perf_baseline", b.name, b.expires))
        }
        Some(b) if b.app.is_some() && at.app.is_some() && b.app.as_deref() != at.app => Err(format!(
            "baseline `{}` was recorded for app {}, and this check is for {}: compare an app with its own baseline",
            b.name,
            b.app.as_deref().unwrap_or_default(),
            at.app.unwrap_or_default()
        )),
        Some(b) => match b.metrics.get(&rule.metric).and_then(|m| m.stat(rule.stat).map(|v| (v, m.spread(rule.stat), m))) {
            // An unknown (a baseline from before exactness was kept) compares as read the same way.
            Some((_, _, m)) if m.exact.is_some_and(|e| exact_over(e, rule.stat) != w.exact(rule.stat)) => Err(format!(
                "baseline `{}`'s `{} {}` was read {} and this window's {}: they don't compare",
                b.name,
                rule.metric,
                rule.stat,
                if m.exact == Some(true) { "from raw samples" } else { "from rollups' means" },
                if w.exact(rule.stat) { "from raw samples" } else { "from rollups' means" }
            )),
            Some((v, spread, _)) => Ok((v, spread)),
            None => Err(format!("baseline `{}` has no `{} {}`", b.name, rule.metric, rule.stat)),
        },
    };
    if let (Ok((b, _)), Some(v)) = (&base, value) {
        o.baseline = Some(*b);
        o.delta = Some(v - b);
        o.delta_pct = (*b != 0.0).then(|| (v - b) / b.abs() * 100.0);
    }
    if still > 0 && w.samples() < at.min_samples.max(1) {
        o.reason = Some(format!(
            "{STILL_REASON} in {still} of {} `{}` samples: too little moved to judge a frame rate",
            still + w.samples(),
            rule.metric
        ));
        return o;
    }
    let Some(v) = value else {
        o.reason = Some(match gap(at.platform, &rule.metric) {
            Some(why) => format!("`{}`: {why}", rule.metric),
            None if w.samples() > 0 => format!("`{} {}` has no value here (growth from 0)", rule.metric, rule.stat),
            None if sampler_metric(&rule.metric) => format!(
                "no `{}` samples in the window: nothing recorded it. `simee serve` records the series only when it starts with \
                 SIMEE_PERF_SAMPLE=on (off by default); perf_metrics lists what was recorded",
                rule.metric
            ),
            None => format!("no `{}` samples in the window: nothing recorded it; perf_metrics lists what was", rule.metric),
        });
        return o;
    };
    // A baseline rule with no baseline to compare says so first.
    if let (Limit::Baseline(_), Err(why)) = (rule.limit, &base) {
        o.reason = Some(why.clone());
        return o;
    }
    // A few samples (a sampler that started just before `to`, an app launching) say nothing about
    // a run, and can't measure their own noise.
    if w.samples() < at.min_samples {
        o.reason =
            Some(format!("too few samples: {} of `{}` in the window, under {} (`min_samples`)", w.samples(), rule.metric, at.min_samples));
        return o;
    }
    if !w.exact(rule.stat) && !at.allow_inexact {
        o.reason = Some(format!(
            "`{} {}` would be read from rollups' means (the window is older than raw retention keeps), which understate a tail: \
             pass `allow_inexact` to judge it anyway",
            rule.metric, rule.stat
        ));
        return o;
    }
    let host_note = loaded(at.host_load, at.max_host_load).then(|| {
        format!(
            "the host was loaded (peak {:.2} runnable tasks a CPU over the window): a slowdown may be the host's",
            at.host_load.unwrap_or(0.0)
        )
    });
    let breach = match rule.limit {
        Limit::Value(limit) => {
            o.limit = Some(limit);
            let breach = !rule.op.holds(v, limit);
            if breach {
                o.reason = host_note;
            }
            breach
        }
        Limit::Baseline(factor) => {
            let (b, base_spread) = match base {
                Ok(found) => found,
                Err(why) => {
                    o.reason = Some(why);
                    return o;
                }
            };
            let limit = b * factor;
            o.limit = Some(limit);
            let baseline_load = at.baseline.and_then(|b| b.host_load);
            if loaded(at.host_load, at.max_host_load) || loaded(baseline_load, at.max_host_load) {
                let (when, l, fix) = if loaded(at.host_load, at.max_host_load) {
                    ("this check ran", at.host_load, "check again on a quieter host")
                } else {
                    ("the baseline was recorded", baseline_load, "record the baseline again on a quiet host with `replace: true`")
                };
                o.reason = Some(format!(
                    "the host was loaded ({:.2} runnable tasks a CPU) when {when}: a regression can't be told from the host's slowdown; {fix}",
                    l.unwrap_or(0.0)
                ));
                return o;
            }
            // Unknown noise isn't zero noise: without it no change can be told from noise.
            let (Some(base_spread), Some(own)) = (base_spread, w.spread(rule.stat)) else {
                o.reason = Some(format!(
                    "the noise of `{} {}` isn't known: it needs a level statistic and at least {} points in this window and the baseline's",
                    rule.metric,
                    rule.stat,
                    2 * super::stats::CHUNKS
                ));
                return o;
            };
            let noise = (base_spread.powi(2) + own.powi(2)).sqrt();
            let score = (noise > 0.0).then(|| (v - b).abs() / noise);
            o.noise = Some(noise);
            o.score = score;
            let past = !rule.op.holds(v, limit);
            match score {
                Some(s) if past && s < NOISE_SCORE => {
                    o.reason = Some(format!(
                        "past {} but within the noise: {:.2} from the baseline is {s:.1}x the noise, under {NOISE_SCORE}",
                        round(limit),
                        (v - b).abs()
                    ));
                    false
                }
                _ => past,
            }
        }
    };
    o.verdict = match (breach, rule.severity) {
        (false, _) => Verdict::Pass,
        (true, Severity::Warning) => Verdict::Warn,
        (true, Severity::Error) => Verdict::Fail,
    };
    o
}

/// A check's overall result.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Report {
    /// `pass`, `fail` (a breach reached `fail_on`) or `not_evaluated` (no rule could be).
    pub verdict: Verdict,
    pub passed: bool,
    pub fail_on: FailOn,
    /// How many rules had each verdict.
    pub counts: BTreeMap<&'static str, usize>,
    pub results: Vec<Outcome>,
}

/// Every rule's outcome, and the check's verdict under `fail_on`.
pub fn check(rules: &[Rule], series: &Series, at: Against<'_>, fail_on: FailOn) -> Report {
    let results: Vec<Outcome> = rules.iter().map(|r| evaluate(r, series, at)).collect();
    let mut counts: BTreeMap<&'static str, usize> = ["pass", "warn", "fail", "not_evaluated"].into_iter().map(|k| (k, 0)).collect();
    for o in &results {
        let k = match o.verdict {
            Verdict::Pass => "pass",
            Verdict::Warn => "warn",
            Verdict::Fail => "fail",
            Verdict::NotEvaluated => "not_evaluated",
        };
        *counts.entry(k).or_default() += 1;
    }
    let failed = results.iter().any(|o| matches!(o.verdict, Verdict::Warn | Verdict::Fail) && fail_on.fails(o.severity));
    let verdict = if failed {
        Verdict::Fail
    } else if results.iter().all(|o| o.verdict == Verdict::NotEvaluated) {
        Verdict::NotEvaluated
    } else {
        Verdict::Pass
    };
    Report { verdict, passed: verdict == Verdict::Pass, fail_on, counts, results }
}

#[cfg(test)]
#[path = "budget_tests.rs"]
mod tests;
