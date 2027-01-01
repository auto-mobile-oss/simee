//! The runs plans left behind (#4777): which there are, how long each plan and step takes and how
//! often it passes, and what keeps failing, as AutoMobile's `test-runs`, `test-timings` and
//! `failures` resources answer. Pure: the caller reads the records (`plan_run`'s `record.json`).

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value, json};
use sim_guest::failure_group::normalize_line;

pub const LIMIT: usize = 100;
pub const LIMIT_MAX: usize = 500;
/// How far back a listing goes when it doesn't say.
pub const DAYS: u64 = 30;

/// The states a run ends in, and `running`.
pub const STATUSES: &[&str] = &["running", "passed", "failed", "canceled", "interrupted", "skipped"];

const DAY_MS: u64 = 24 * 60 * 60 * 1000;

/// Which runs count, and which are listed.
#[derive(Clone, Debug, Default)]
pub struct Filter {
    pub plan: Option<String>,
    pub device: Option<String>,
    /// Lists only runs that ended so: the timings and failures still cover every run, or a pass
    /// rate would be of the passes alone.
    pub status: Option<String>,
    pub days: u64,
    /// Lists only each plan's newest run.
    pub latest: bool,
    pub oldest_first: bool,
    pub limit: usize,
}

/// Durations and ends of one plan, or of one of its steps.
#[derive(Default)]
struct Tally {
    /// Of the runs that passed: a failed one ends early or waits out its timeout.
    passed_ms: Vec<u64>,
    passed: u64,
    failed: u64,
    /// The newest run's, whatever it ended as: (started, duration, status).
    last: Option<(u64, u64, String)>,
}

impl Tally {
    fn add(&mut self, at: u64, ms: u64, status: &str) {
        match status {
            "passed" => {
                self.passed += 1;
                self.passed_ms.push(ms);
            }
            "failed" => self.failed += 1,
            _ => {}
        }
        if self.last.as_ref().is_none_or(|(then, ..)| at >= *then) {
            self.last = Some((at, ms, status.to_owned()));
        }
    }

    fn json(&self) -> Map<String, Value> {
        let n = self.passed_ms.len() as f64;
        let mean = self.passed_ms.iter().sum::<u64>() as f64 / n;
        let spread = (self.passed_ms.iter().map(|&ms| (ms as f64 - mean).powi(2)).sum::<f64>() / n).sqrt();
        let known = |x: f64| if n > 0.0 { json!(x.round() as u64) } else { Value::Null };
        let ended = self.passed + self.failed;
        let rate = if ended == 0 { Value::Null } else { json!((self.passed as f64 * 1000.0 / ended as f64).round() / 1000.0) };
        let (at, ms, status) = self.last.clone().unwrap_or_default();
        let Value::Object(m) = json!({"passed": self.passed, "failed": self.failed, "pass_rate": rate,
            "average_ms": known(mean), "deviation_ms": known(spread), "last_ms": ms, "last_status": status, "last_started_ms": at})
        else {
            unreachable!("an object")
        };
        m
    }
}

#[derive(Default)]
struct PlanTally {
    runs: u64,
    all: Tally,
    /// By place, tool and label, so an edited plan's new step isn't averaged with the old one.
    steps: BTreeMap<(u64, String, Option<String>), Tally>,
}

struct Failure {
    plan: String,
    tool: Option<String>,
    label: Option<String>,
    index: Option<u64>,
    error: String,
    count: u64,
    first: u64,
    last: (u64, String),
    devices: BTreeSet<String>,
}

fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or("")
}

fn started(v: &Value) -> u64 {
    v["started_ms"].as_u64().unwrap_or(0)
}

/// The step that ended a failed run: its last failed one.
fn culprit(run: &Value) -> Option<&Value> {
    run["steps"].as_array()?.iter().rev().find(|s| text(s, "status") == "failed")
}

/// One run as the list says it.
fn row(run: &Value) -> Value {
    let steps = run["steps"].as_array().map_or(0, Vec::len);
    let mut r = json!({"run": run["run"], "plan": run["plan"], "device": run["device"], "status": run["status"], "started_ms": started(run), "steps": steps});
    for key in ["ended_ms", "duration_ms", "error"] {
        if let Some(v) = run.get(key) {
            r[key] = v.clone();
        }
    }
    if text(run, "status") == "failed"
        && let Some(s) = culprit(run)
    {
        r["failed_step"] = json!({"index": s["index"], "tool": s["tool"]});
        if let Some(l) = s.get("label") {
            r["failed_step"]["label"] = l.clone();
        }
    }
    r
}

/// What `plan_runs` answers for the records `runs`, at `now` (Unix ms).
pub fn history(runs: &[Value], f: &Filter, now: u64) -> Value {
    let from = now.saturating_sub(f.days.saturating_mul(DAY_MS));
    let wanted = |r: &&Value| {
        started(r) >= from
            && f.plan.as_deref().is_none_or(|p| text(r, "plan") == p)
            && f.device.as_deref().is_none_or(|d| text(r, "device") == d)
    };
    let mut runs: Vec<&Value> = runs.iter().filter(wanted).collect();
    runs.sort_by(|a, b| (started(b), text(b, "run")).cmp(&(started(a), text(a, "run"))));

    let mut plans: BTreeMap<&str, PlanTally> = BTreeMap::new();
    let mut failures: BTreeMap<(String, String, String), Failure> = BTreeMap::new();
    for run in &runs {
        let (at, plan) = (started(run), text(run, "plan"));
        let tally = plans.entry(plan).or_default();
        tally.runs += 1;
        tally.all.add(at, run["duration_ms"].as_u64().unwrap_or(0), text(run, "status"));
        for s in run["steps"].as_array().into_iter().flatten() {
            let key = (s["index"].as_u64().unwrap_or(0), text(s, "tool").to_owned(), s["label"].as_str().map(str::to_owned));
            tally.steps.entry(key).or_default().add(at, s["duration_ms"].as_u64().unwrap_or(0), text(s, "status"));
        }
        if text(run, "status") == "failed" {
            let step = culprit(run);
            let error = step.map(|s| text(s, "error")).filter(|e| !e.is_empty()).unwrap_or_else(|| text(run, "error"));
            let tool = step.map(|s| text(s, "tool")).unwrap_or("");
            // The same thing going wrong at the same kind of step, whatever its numbers.
            let key = (plan.to_owned(), tool.to_owned(), normalize_line(error.lines().next().unwrap_or("")));
            // Newest first, so the first one seen says how it looks now.
            let g = failures.entry(key).or_insert_with(|| Failure {
                plan: plan.to_owned(),
                tool: step.map(|_| tool.to_owned()),
                label: step.and_then(|s| s["label"].as_str()).map(str::to_owned),
                index: step.and_then(|s| s["index"].as_u64()),
                error: error.to_owned(),
                count: 0,
                first: at,
                last: (at, text(run, "run").to_owned()),
                devices: BTreeSet::new(),
            });
            g.count += 1;
            g.first = at;
            g.devices.insert(text(run, "device").to_owned());
        }
    }

    let mut plans: Vec<Value> = plans
        .iter()
        .map(|(name, p)| {
            let steps = p.steps.iter().map(|((index, tool, label), t)| {
                let mut s = json!({"index": index, "tool": tool});
                if let Some(l) = label {
                    s["label"] = json!(l);
                }
                s.as_object_mut().expect("an object").extend(t.json());
                s
            });
            let mut v = json!({"plan": name, "runs": p.runs, "steps": steps.collect::<Vec<_>>()});
            v.as_object_mut().expect("an object").extend(p.all.json());
            v
        })
        .collect();
    plans.sort_by_key(|p| std::cmp::Reverse(p["last_started_ms"].as_u64()));

    let mut failures: Vec<Failure> = failures.into_values().collect();
    failures.sort_by_key(|g| std::cmp::Reverse((g.count, g.last.0)));
    let failures: Vec<Value> = failures
        .into_iter()
        .map(|g| {
            json!({"plan": g.plan, "tool": g.tool, "label": g.label, "index": g.index, "error": g.error, "count": g.count,
                "first_started_ms": g.first, "last_started_ms": g.last.0, "last_run": g.last.1, "devices": g.devices})
        })
        .collect();

    let mut seen = BTreeSet::new();
    let mut listed: Vec<&Value> = runs
        .iter()
        .copied()
        .filter(|r| !f.latest || seen.insert(text(r, "plan")))
        .filter(|r| f.status.as_deref().is_none_or(|s| text(r, "status") == s))
        .collect();
    if f.oldest_first {
        listed.reverse();
    }
    let total = listed.len();
    listed.truncate(f.limit);
    json!({"runs": listed.into_iter().map(row).collect::<Vec<_>>(), "total": total, "plans": plans, "failures": failures, "days": f.days})
}

#[cfg(test)]
#[path = "history_tests.rs"]
mod tests;
