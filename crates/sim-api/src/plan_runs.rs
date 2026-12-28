//! `plan_runs` (#4777): the plan runs this host kept, with each plan's and step's times and pass
//! rate and what keeps failing. `plan_run` leaves a record per run; `sim_plan::history` counts them.

use std::path::Path;
use std::time::{Duration, SystemTime};

use serde_json::Value;
use sim_plan::history::{DAYS, Filter, LIMIT, LIMIT_MAX, STATUSES, history};

use crate::params::{opt_bool, str_param};
use crate::plan_run::{ended_with_its_process, plans_dir, wall_ms};

pub(crate) fn is_method(method: &str) -> bool {
    method == "plan_runs"
}

/// A whole number from 1 to `max`, or `default` when `key` isn't given.
fn count(p: &Value, key: &str, default: u64, max: u64) -> Result<u64, String> {
    match p.get(key).filter(|v| !v.is_null()) {
        None => Ok(default),
        Some(v) => v.as_u64().filter(|n| (1..=max).contains(n)).ok_or_else(|| format!("`{key}` is a whole number from 1 to {max}")),
    }
}

pub(crate) fn parse(p: &Value) -> Result<Filter, String> {
    let given = |key: &str| str_param(p, key).filter(|v| !v.is_empty()).map(str::to_owned);
    let status = given("status");
    if let Some(s) = status.as_deref().filter(|s| !STATUSES.contains(s)) {
        return Err(format!("`status` is one of {}, not `{s}`", STATUSES.join(", ")));
    }
    let oldest_first = match str_param(p, "order") {
        None | Some("desc") => false,
        Some("asc") => true,
        Some(o) => return Err(format!("`order` is desc (newest first) or asc, not `{o}`")),
    };
    Ok(Filter {
        plan: given("plan"),
        device: given("device"),
        status,
        days: count(p, "days", DAYS, 3650)?,
        latest: opt_bool(p, "latest")?.unwrap_or(false),
        oldest_first,
        limit: count(p, "limit", LIMIT as u64, LIMIT_MAX as u64)? as usize,
    })
}

/// Every record under `state` written in the last `days`; one that can't be read is left out.
fn records(state: &Path, days: u64) -> Vec<Value> {
    let oldest = SystemTime::now().checked_sub(Duration::from_secs(days * 24 * 60 * 60));
    let dirs = std::fs::read_dir(plans_dir(state)).into_iter().flatten().flatten();
    let paths = dirs.map(|d| d.path().join("record.json"));
    // A record is written at its run's end, so an older file is an older run.
    let recent = paths.filter(|p| std::fs::metadata(p).and_then(|m| m.modified()).is_ok_and(|at| oldest.is_none_or(|o| at >= o)));
    recent
        .filter_map(|p| serde_json::from_slice(&std::fs::read(p).ok()?).ok())
        .map(|mut r| {
            ended_with_its_process(&mut r);
            r
        })
        .collect()
}

pub(crate) fn call(p: &Value) -> Result<Value, String> {
    let filter = parse(p)?;
    let state = crate::state_dir().ok_or("no state directory: set HOME (LOCALAPPDATA on Windows) or SIMEE_STATE_DIR")?;
    Ok(answer(&state, &filter, p.get(crate::WITHIN)))
}

/// `within` ([`crate::WITHIN`]) leaves only its devices' runs, in the counts and totals too.
pub(crate) fn answer(state: &Path, filter: &Filter, within: Option<&Value>) -> Value {
    let mut kept = records(state, filter.days);
    if let Some(within) = within {
        kept.retain(|r| r["device"].is_string() && within["devices"].as_array().is_some_and(|ids| ids.contains(&r["device"])));
    }
    history(&kept, filter, wall_ms())
}

#[cfg(test)]
#[path = "plan_runs_tests.rs"]
mod tests;
