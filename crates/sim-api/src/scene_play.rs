//! `scene_play` (#254): a scripted run of the 3D scene. The plan is `sim_body::scene::timeline`'s,
//! a function of the script alone; this runs it: each planned call is a `scene_set` made at its
//! time on one clock started at the first call, so a script plays the same way twice and a slow
//! call doesn't push the ones after it. The desktop follows the scene and eases each change over
//! its `duration_ms` (and so does the studio light, #2157); a step's `environment` and `finish` are the
//! `environment` and `device_finish` calls, made at the step's start; a `hinge` step folds the guest through `scene_set`, as the window's hinge
//! drag does.
//!
//! The call runs until the script ends, so it is a task for a client that has them
//! (`tools::LONG_RUNNING`). Canceling it, or `scene_play {stop: true}` from another call, stops it
//! at the next step; the scene stays where it was. `scene_play {status: true}` says how far a run
//! is.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_body::scene::timeline::{self, Plan, Script};

use crate::methods::Session;
use crate::params::{opt_bool, str_param};

/// How often a wait looks at the stop flag, milliseconds.
const SLICE_MS: u64 = 25;

/// The run in progress: one per process, like the scene it drives.
#[derive(Clone, Debug, PartialEq)]
struct Run {
    /// Which run this is: a run that finds another's id in the record has been replaced and ends.
    id: u64,
    name: String,
    steps: usize,
    /// Steps whose calls have been made.
    done: usize,
    total_ms: u64,
    stop: bool,
}

static RUN: Mutex<Option<Run>> = Mutex::new(None);
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

fn run_lock() -> MutexGuard<'static, Option<Run>> {
    RUN.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub(crate) fn call(s: &mut Session, p: &Value) -> Result<Value, String> {
    if opt_bool(p, "status")?.unwrap_or(false) {
        return Ok(status());
    }
    if opt_bool(p, "stop")?.unwrap_or(false) {
        return Ok(stop());
    }
    let plan = plan_of(p)?;
    if opt_bool(p, "dry_run")?.unwrap_or(false) {
        // A dry run says what a real one would do, so a device it would refuse is refused here.
        for d in plan.devices() {
            let mut q = json!({"device": d});
            for k in ["platform", "set"] {
                if let Some(v) = p.get(k).filter(|v| !v.is_null()) {
                    q[k] = v.clone();
                }
            }
            let check = |s: &mut Session| {
                let (platform, id) = crate::methods::resolve(s, &q)?;
                crate::methods::ios_device_exists(s, platform, &id)?;
                crate::methods::ios_state_id(s, platform, &id).map(drop)
            };
            check(s).map_err(|e| format!("device `{d}`: {e}"))?;
        }
        return Ok(describe(&plan, "planned", 0));
    }
    let run_id;
    {
        let mut g = run_lock();
        if g.as_ref().is_some_and(|r| !r.stop) {
            return Err("a scene_play is running: `scene_play {stop: true}` ends it".into());
        }
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        run_id = id;
        *g = Some(Run { id, name: plan.name.clone(), steps: plan.steps, done: 0, total_ms: plan.total_ms, stop: false });
    }
    let out = play(s, &plan, p, run_id);
    // Only the run's own record: a newer run started after a `stop` keeps its.
    let mut g = run_lock();
    if g.as_ref().is_some_and(|r| r.id == run_id) {
        *g = None;
    }
    out
}

/// `status`: the run in progress, or none.
fn status() -> Value {
    match run_lock().as_ref() {
        None => json!({"running": false}),
        Some(r) => json!({"running": true, "name": r.name, "steps": r.steps, "done": r.done, "total_ms": r.total_ms, "stopping": r.stop}),
    }
}

/// `stop`: asks the run in progress to end at its next step.
fn stop() -> Value {
    let mut g = run_lock();
    match g.as_mut() {
        None => json!({"running": false, "stopped": false}),
        Some(r) => {
            r.stop = true;
            json!({"running": true, "stopped": true, "name": r.name})
        }
    }
}

fn describe(plan: &Plan, state: &str, played: usize) -> Value {
    json!({
        "state": state, "name": plan.name, "steps": plan.steps, "calls": plan.actions.len(), "played": played,
        "total_ms": plan.total_ms, "devices": plan.devices(),
        "timeline": plan.actions.iter().map(|a| json!({"at_ms": a.at_ms, "step": a.step + 1, "method": a.method, "set": a.params})).collect::<Vec<_>>(),
    })
}

/// The call's plan: `demo` by name, or `script`; `device` is the default one, and the row demo
/// takes `devices` in turn.
pub(crate) fn plan_of(p: &Value) -> Result<Plan, String> {
    let device = str_param(p, "device");
    let script: Script = match (p.get("script").filter(|v| !v.is_null()), str_param(p, "demo")) {
        (Some(_), Some(_)) => return Err("give `script` or `demo`, not both".into()),
        (None, None) => return Err(format!("give a `script` or a `demo` ({})", timeline::DEMOS.join(", "))),
        (None, Some(name)) => {
            let devices: Vec<String> = match p.get("devices") {
                Some(Value::Array(a)) => a.iter().filter_map(|d| d.as_str().map(str::to_owned)).collect(),
                _ => device.map(str::to_owned).into_iter().collect(),
            };
            timeline::demo(name, &devices).ok_or_else(|| format!("unknown demo `{name}`; the demos are {}", timeline::DEMOS.join(", ")))?
        }
        (Some(v), None) => timeline::parse(&inline(v)?)?,
    };
    timeline::plan(&script, device)
}

/// A script given as JSON text is parsed; an object or array is the script.
fn inline(v: &Value) -> Result<Value, String> {
    match v {
        Value::String(t) => serde_json::from_str(t).map_err(|e| format!("script: not JSON: {e}")),
        other => Ok(other.clone()),
    }
}

/// Makes each planned call at its time on one clock.
fn play(s: &mut Session, plan: &Plan, p: &Value, id: u64) -> Result<Value, String> {
    let start = Instant::now();
    let mut played = 0;
    let mut last_step = None;
    for a in &plan.actions {
        if !wait_until(start, a.at_ms, id) {
            return Ok(describe(plan, "stopped", played));
        }
        let mut set = a.params.clone();
        for k in ["platform", "set"] {
            if let Some(v) = p.get(k).filter(|v| !v.is_null()) {
                set[k] = v.clone();
            }
        }
        crate::methods::dispatch(s, a.method, &set).map_err(|e| format!("step {}: {e}", a.step + 1))?;
        played += 1;
        if last_step != Some(a.step) {
            last_step = Some(a.step);
            if let Some(r) = run_lock().as_mut().filter(|r| r.id == id) {
                r.done = a.step + 1;
            }
            crate::progress::call_step("playing", a.step as u64 + 1, plan.steps as u64, format!("step {} of {}", a.step + 1, plan.steps));
        }
    }
    // The last change takes until the plan's end to show.
    if !wait_until(start, plan.total_ms, id) {
        return Ok(describe(plan, "stopped", played));
    }
    Ok(describe(plan, "finished", played))
}

/// Sleeps until `at_ms` after `start`; false when run `id` was stopped, replaced or canceled meanwhile.
fn wait_until(start: Instant, at_ms: u64, id: u64) -> bool {
    let due = start + Duration::from_millis(at_ms);
    loop {
        if crate::progress::call_canceled() || !run_lock().as_ref().is_some_and(|r| r.id == id && !r.stop) {
            return false;
        }
        let now = Instant::now();
        if now >= due {
            return true;
        }
        std::thread::sleep((due - now).min(Duration::from_millis(SLICE_MS)));
    }
}

#[cfg(test)]
mod tests;
