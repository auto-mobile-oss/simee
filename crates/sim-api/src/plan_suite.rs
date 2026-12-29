//! `plan_suite` and `plan_list` (#4118): a folder of AutoMobile plans run one after another on one
//! device, with one report and one verdict for CI.
//!
//! - `sim_plan::suite::discover` picks the files and their order (by relative path, so a run is
//!   the same on every host). Each plan is a `plan_run` of its own, named `<suite>_<nnn>`: its
//!   record and failure captures sit where `plan_status` reads them.
//! - A plan that fails doesn't stop the rest unless `fail_fast`; a plan that can't be read or
//!   mapped is an `error` result, and a plan that ends `canceled` stops the suite.
//! - The report is kept as `report.json` and `report.jsonl` (one line per plan, then a `summary`
//!   line) under `<state dir>/broker/plan-suites/<suite>/`, and `report` writes the lines to a
//!   path the caller names. Each failure carries the command that reruns it, with `secretParameters`
//!   left out.
//! - The suite's `status` is `failed` unless every plan passed or was skipped; the CLI's exit code
//!   follows it.

use std::path::{Path, PathBuf};
use std::time::Instant;

use serde_json::{Value, json};
use sim_core::perf::store::Store;
use sim_plan::plan::Plan;
use sim_plan::suite::{self, Entry, Result as Outcome};

use crate::params::str_param;
use crate::plan_run::{Dispatch, Live, execute, parse_request as parse_plan, plans_dir, valid_run, wall_ms, write_atomic};

pub(crate) const METHODS: &[&str] = &["plan_suite", "plan_list"];

pub(crate) fn is_method(method: &str) -> bool {
    METHODS.contains(&method)
}

/// A run id is `<suite>_<nnn>` and at most 48 characters.
const MAX_SUITE_ID: usize = 40;

/// A call's parameters, checked before anything runs.
pub(crate) struct SuiteRequest {
    dir: PathBuf,
    entries: Vec<Entry>,
    suite: String,
    params: Value,
    screenshots: Option<String>,
    exact: bool,
    fail_fast: bool,
    report: Option<PathBuf>,
    /// The call's `wait_settled`, `retry_if_no_change` and `system_alerts` as it gave them (#4465,
    /// #4471), handed to every plan as `plan_run` takes them: the wait after a tap by default, `false` for none.
    around: serde_json::Map<String, Value>,
}

fn flag(p: &Value, key: &str) -> Result<bool, String> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(b)) => Ok(*b),
        Some(_) => Err(format!("`{key}` is true or false")),
    }
}

/// The directory and the files in it: shared by `plan_list` and `plan_suite`.
fn listing(p: &Value) -> Result<(PathBuf, Vec<Entry>), String> {
    let dir = str_param(p, "dir").ok_or("give `dir`: a directory of plan files (absolute path)")?;
    let dir = Path::new(dir);
    if !dir.is_absolute() {
        return Err(format!("{}: give an absolute path", dir.display()));
    }
    let entries = suite::discover(dir, flag(p, "recursive")?, str_param(p, "filter"))?;
    Ok((dir.to_owned(), entries))
}

pub(crate) fn parse_request(p: &Value) -> Result<SuiteRequest, String> {
    let (dir, entries) = listing(p)?;
    if entries.is_empty() {
        let filter = str_param(p, "filter").map(|f| format!(" matching `{f}`")).unwrap_or_default();
        return Err(format!("{}: no plan files{filter} (a suite with nothing in it is not a pass)", dir.display()));
    }
    let suite = match str_param(p, "suite") {
        None => format!("suite_{}", wall_ms()),
        Some(s) if valid_run(s) && s.len() <= MAX_SUITE_ID => s.to_owned(),
        Some(s) => return Err(format!("`suite` is lowercase letters, digits and `_`, at most {MAX_SUITE_ID}: `{s}`")),
    };
    let report = match str_param(p, "report") {
        None => None,
        Some(r) if Path::new(r).is_absolute() => Some(PathBuf::from(r)),
        Some(r) => return Err(format!("`report` is an absolute path: `{r}`")),
    };
    let params = p.get("params").cloned().unwrap_or(Value::Null);
    // Checked once here, before any plan runs; each plan checks them again as `plan_run` does.
    crate::plan_run::around_of(p)?;
    let around = ["wait_settled", "retry_if_no_change", "system_alerts"]
        .iter()
        .filter_map(|k| p.get(*k).filter(|v| !v.is_null()).map(|v| ((*k).to_owned(), v.clone())))
        .collect();
    Ok(SuiteRequest {
        dir,
        entries,
        suite,
        params,
        screenshots: str_param(p, "screenshots").map(str::to_owned),
        exact: flag(p, "exact")?,
        fail_fast: flag(p, "fail_fast")?,
        report,
        around,
    })
}

pub(crate) fn call(s: &mut crate::methods::Session, method: &str, p: &Value) -> Result<Value, String> {
    match method {
        "plan_list" => list(p),
        "plan_suite" => {
            let state = crate::state_dir().ok_or("no state directory: set HOME (LOCALAPPDATA on Windows) or SIMEE_STATE_DIR")?;
            let req = parse_request(p)?;
            let mut device = serde_json::Map::new();
            for key in ["device", "platform", "set"] {
                if let Some(v) = p.get(key) {
                    device.insert(key.into(), v.clone());
                }
            }
            let owner = str_param(p, "owner").map(str::to_owned);
            let device_id = crate::methods::resolve(s, p).map(|(_, id)| id)?;
            let mut live = Live::new(s, Value::Object(device.clone()));
            let perf = crate::perf::host_store().ok();
            run_suite(&mut live, &state, perf.as_ref(), &device_id, &Value::Object(device), owner.as_deref(), req)
        }
        _ => Err(format!("{method} is not a plan suite method")),
    }
}

/// What is in the folder: each plan's relative path, name and step count, or the error that
/// reading it gives. Runs nothing.
fn list(p: &Value) -> Result<Value, String> {
    let (dir, entries) = listing(p)?;
    let plans: Vec<Value> = entries
        .iter()
        .map(|e| {
            let mut row = json!({"plan": e.rel, "path": e.path});
            match Plan::load(e.path.parent().unwrap_or(&dir), &e.path) {
                Ok(plan) => {
                    row["name"] = json!(plan.name);
                    row["steps"] = json!(plan.steps.len());
                }
                Err(err) => row["error"] = json!(err.to_string()),
            }
            row
        })
        .collect();
    Ok(json!({"dir": dir, "count": plans.len(), "plans": plans}))
}

/// Runs the suite through `dispatch`, keeping its report under `state`.
pub(crate) fn run_suite(
    dispatch: &mut dyn Dispatch,
    state: &Path,
    perf: Option<&Store>,
    device_id: &str,
    device: &Value,
    owner: Option<&str>,
    req: SuiteRequest,
) -> Result<Value, String> {
    let started = wall_ms();
    let clock = Instant::now();
    let mut results: Vec<Value> = Vec::new();
    let mut outcomes: Vec<Outcome> = Vec::new();
    let mut stop: Option<&str> = None;
    for (i, entry) in req.entries.iter().enumerate() {
        let run = format!("{}_{:03}", req.suite, i + 1);
        let mut row = json!({"index": i + 1, "plan": entry.rel, "path": entry.path});
        if let Some(why) = stop {
            row["status"] = json!(Outcome::NotRun.name());
            row["error"] = json!(why);
            outcomes.push(Outcome::NotRun);
            results.push(row);
            continue;
        }
        let began = Instant::now();
        let mut args = json!({"plan": entry.path, "run": run, "params": req.params});
        if let Some(s) = &req.screenshots {
            args["screenshots"] = json!(s);
        }
        if req.exact {
            args["exact"] = json!(true);
        }
        if let Some(o) = args.as_object_mut() {
            o.extend(req.around.clone());
        }
        let mut secret: Option<Vec<String>> = None;
        let mut values: Vec<(String, String)> = Vec::new();
        let outcome = match parse_plan(&args) {
            Err(e) => {
                row["error"] = json!(e);
                Outcome::Error
            }
            Ok(plan_req) => {
                secret = Some(plan_req.plan.secret_parameters.clone());
                values = plan_req.params.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
                match execute(dispatch, state, perf, device_id, device, owner, plan_req) {
                    Err(e) => {
                        row["error"] = json!(e);
                        Outcome::Error
                    }
                    Ok(rec) => {
                        row["run"] = json!(run);
                        row["name"] = rec["plan"].clone();
                        row["record"] = json!(plans_dir(state).join(&run).join("record.json"));
                        if let Some(e) = rec.get("error").filter(|e| !e.is_null()) {
                            row["error"] = e.clone();
                        }
                        Outcome::from_status(rec["status"].as_str().unwrap_or("error"))
                    }
                }
            }
        };
        row["status"] = json!(outcome.name());
        row["duration_ms"] = json!(began.elapsed().as_millis() as u64);
        if outcome.is_failure() {
            // A plan that didn't parse has no secret list: leave every parameter out of its command.
            let params = if secret.is_some() { values.as_slice() } else { &[] };
            let mut rerun = suite::rerun_command(device_id, &entry.path, params, secret.as_deref().unwrap_or(&[]));
            if req.exact {
                rerun.push_str(" --exact");
            }
            row["rerun"] = json!(rerun);
        }
        if outcome == Outcome::Canceled {
            stop = Some("the suite stopped: a plan was canceled");
        } else if outcome.is_failure() && req.fail_fast {
            stop = Some("the suite stopped after a failure (fail_fast)");
        }
        outcomes.push(outcome);
        results.push(row);
    }
    let count = |o: Outcome| outcomes.iter().filter(|x| **x == o).count();
    let failed = outcomes.iter().any(|o| o.is_failure());
    let dir = plans_dir(state).parent().map(|b| b.join("plan-suites").join(&req.suite)).ok_or("no state directory")?;
    let mut doc = json!({
        "suite": req.suite, "device": device_id, "dir": req.dir,
        "status": if failed { "failed" } else { "passed" },
        "total": outcomes.len(), "passed": count(Outcome::Passed), "skipped": count(Outcome::Skipped),
        "failed": count(Outcome::Failed), "errors": count(Outcome::Error), "canceled": count(Outcome::Canceled),
        "interrupted": count(Outcome::Interrupted), "not_run": count(Outcome::NotRun),
        "started_ms": started, "duration_ms": clock.elapsed().as_millis() as u64,
        "reruns": results.iter().filter_map(|r| r["rerun"].as_str()).collect::<Vec<_>>(),
        "report": dir.join("report.jsonl"),
        "results": results,
    });
    let mut lines = String::new();
    for r in doc["results"].as_array().into_iter().flatten() {
        lines.push_str(&r.to_string());
        lines.push('\n');
    }
    let mut summary = doc.clone();
    if let Some(o) = summary.as_object_mut() {
        o.remove("results");
        o.insert("summary".into(), json!(true));
    }
    lines.push_str(&summary.to_string());
    lines.push('\n');
    // The report is the product: a write that fails is the call's error, not a silent miss.
    write_atomic(&dir.join("report.json"), doc.to_string().as_bytes())?;
    write_atomic(&dir.join("report.jsonl"), lines.as_bytes())?;
    if let Some(path) = &req.report {
        write_atomic(path, lines.as_bytes())?;
        doc["report"] = json!(path);
    }
    Ok(doc)
}

#[cfg(test)]
#[path = "plan_suite_tests.rs"]
mod tests;
