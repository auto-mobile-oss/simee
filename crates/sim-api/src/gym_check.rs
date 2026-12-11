//! `gym_check` (#2563): a gym task's checks run against a device, read only. Each check kind reads
//! the state it names through an existing read method (`db_query`, `prefs_read`, `containers`
//! and `read`, `observe`, `foreground`, `logs`, `network_flows`), and `sim_core::gym::check` decides
//! the verdict and scores the set. Nothing here writes to a device, and a call that reads the same
//! state twice reads it once: `observe`, `foreground`, `network_flows` and `containers` are read at
//! most once per call, so the checks of one call agree with each other.
//!
//! A [`Reader`] stands for the device, so a test drives every kind with canned answers and asserts
//! which methods were asked for.

use std::collections::HashMap;

use serde_json::{Map, Value, json};
use sim_core::gym::check::{
    CheckResult, Score, Verdict, eval_answer, eval_db, eval_file, eval_foreground, eval_log, eval_network, eval_observe, eval_prefs,
};
use sim_core::gym::task::{Check, MAX_CHECKS, Params, Task};
use sim_core::platform::Platform;

use crate::methods::Session;
use crate::params::{opt_bool, opt_u64, str_param};

pub(crate) const METHODS: &[&str] = &["gym_check"];

pub(crate) fn is_method(method: &str) -> bool {
    METHODS.contains(&method)
}

/// The most a task file may be.
const MAX_TASK_BYTES: u64 = 1 << 20;

/// The methods a check reads through; every one is a read (`catalog::effect`, tested).
pub(crate) const READS: &[&str] = &["db_query", "prefs_read", "containers", "read", "observe", "foreground", "logs", "network_flows"];

/// What a device answers.
pub(crate) trait Reader {
    fn read(&mut self, method: &str, p: &Value) -> Result<Value, String>;

    /// Whether the device's UI reader is up before the call reads it; `None` when that can't be
    /// told, which is as good as "up": nobody stops a reader it may not have started.
    fn ui_reader_running(&mut self, _device: &Map<String, Value>) -> Option<bool> {
        None
    }

    /// Stops the UI reader (`observe_stop`), giving back what it holds: on Android the device's one
    /// UiAutomation connection.
    fn stop_ui_reader(&mut self, _device: &Map<String, Value>) -> Result<(), String> {
        Ok(())
    }
}

struct Live<'s>(&'s mut Session);

impl Reader for Live<'_> {
    fn read(&mut self, method: &str, p: &Value) -> Result<Value, String> {
        debug_assert!(READS.contains(&method), "{method} is not a read gym_check may make");
        crate::methods::call(self.0, method, p)
    }

    fn ui_reader_running(&mut self, device: &Map<String, Value>) -> Option<bool> {
        crate::methods::ui_reader_running(self.0, &Value::Object(device.clone()))
    }

    fn stop_ui_reader(&mut self, device: &Map<String, Value>) -> Result<(), String> {
        crate::methods::call(self.0, "observe_stop", &Value::Object(device.clone())).map(drop)
    }
}

/// Which of a task's check lists to run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Which {
    Success,
    Precondition,
}

impl Which {
    fn name(self) -> &'static str {
        match self {
            Which::Success => "success",
            Which::Precondition => "precondition",
        }
    }
}

/// A call's parameters, checked before anything is read.
#[derive(Debug)]
struct Request {
    task: Option<Task>,
    which: Which,
    checks: Vec<Check>,
    params: Params,
    answer: Option<String>,
    /// Unix ms: logs and flows from before it are not read.
    since: Option<u64>,
    root: bool,
}

/// The call's settings that read no file: which list, and whether `db` may fall back to root.
pub(crate) fn options(p: &Value) -> Result<(Which, bool), String> {
    let which = match str_param(p, "which") {
        None | Some("success") => Which::Success,
        Some("precondition") => Which::Precondition,
        Some(other) => return Err(format!("`which` is success or precondition, not `{other}`")),
    };
    Ok((which, opt_bool(p, "root")?.unwrap_or(true)))
}

impl Request {
    fn parse(p: &Value) -> Result<Request, String> {
        let (which, root) = options(p)?;
        let task = match str_param(p, "task") {
            Some(path) => {
                let bytes = crate::params::read_capped(path, MAX_TASK_BYTES, "gym_check")?;
                let text = String::from_utf8(bytes).map_err(|_| format!("{path}: not UTF-8"))?;
                Some(Task::parse(&text).map_err(|e| format!("{path}: {e}"))?)
            }
            None => None,
        };
        let params = match (p.get("params"), opt_u64(p, "seed"), &task) {
            (Some(Value::Null) | None, None, _) => Params::default(),
            (Some(given), None, _) => Params::from_json(given).ok_or("`params` is an object of strings, as an episode recorded them")?,
            (Some(Value::Null) | None, Some(seed), Some(task)) => Params::generate(task, seed),
            (Some(Value::Null) | None, Some(_), None) => return Err("`seed` draws a task's parameters: give `task` too".into()),
            (Some(_), Some(_), _) => return Err("give `params` or `seed`, not both".into()),
        };
        let listed: Vec<Value> = match (&task, p.get("checks")) {
            (Some(_), Some(c)) if !c.is_null() => return Err("give `task` or `checks`, not both".into()),
            (Some(t), _) => {
                let list = if which == Which::Success { &t.success } else { &t.precondition };
                list.iter().map(Check::to_json).collect()
            }
            (None, Some(Value::Array(a))) => a.clone(),
            (None, Some(Value::Null) | None) => return Err("give `task` (a task file's absolute path) or `checks`".into()),
            (None, Some(_)) => return Err("`checks` is a list of {kind: {…}} objects".into()),
        };
        if listed.len() > MAX_CHECKS {
            return Err(format!("{} checks is more than gym_check runs ({MAX_CHECKS})", listed.len()));
        }
        // A task whose parameters were never drawn can't render its checks: the error names the
        // placeholder rather than comparing against its text.
        let checks = listed
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let rendered = params.render_value(c).map_err(|e| format!("check {i}: {e}; give `seed` or `params`"))?;
                Check::from_json(&rendered).map_err(|e| format!("check {i}: {e}"))
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Request { task, which, checks, params, answer: str_param(p, "answer").map(str::to_owned), since: opt_u64(p, "since"), root })
    }

    /// Whether any check reads the device.
    fn needs_device(&self) -> bool {
        self.checks.iter().any(|c| !matches!(c, Check::Answer(_) | Check::Judge(_)))
    }
}

pub(crate) fn call(s: &mut Session, method: &str, p: &Value) -> Result<Value, String> {
    if method != "gym_check" {
        return Err(format!("`{method}` is not a gym method"));
    }
    let req = Request::parse(p)?;
    let device = if req.needs_device() {
        let (platform, udid) = crate::methods::resolve(s, p)?;
        if let Some(t) = &req.task
            && !t.platforms.contains(&platform)
        {
            return Err(format!("task `{}` is for {}, not {}", t.id, platform_list(&t.platforms), platform.as_str()));
        }
        Some(Target { platform, base: base_params(&udid, p) })
    } else {
        None
    };
    Ok(run(&mut Live(s), device.as_ref(), &req))
}

fn platform_list(list: &[Platform]) -> String {
    list.iter().map(|p| p.as_str()).collect::<Vec<_>>().join(" and ")
}

/// The device every read names: its exact id, and the iOS set.
fn base_params(udid: &str, p: &Value) -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("device".into(), udid.into());
    if let Some(set) = str_param(p, "set") {
        m.insert("set".into(), set.into());
    }
    m
}

struct Target {
    platform: Platform,
    base: Map<String, Value>,
}

impl Target {
    fn with(&self, extra: Value) -> Value {
        let mut m = self.base.clone();
        if let Value::Object(e) = extra {
            m.extend(e);
        }
        Value::Object(m)
    }
}

/// Reads kept for one call, so every check sees the same state.
#[derive(Default)]
struct Reads(HashMap<&'static str, Result<Value, String>>);

impl Reads {
    fn once(&mut self, r: &mut dyn Reader, t: &Target, method: &'static str, extra: Value) -> Result<Value, String> {
        self.0.entry(method).or_insert_with(|| r.read(method, &t.with(extra))).clone()
    }
}

fn run(r: &mut dyn Reader, target: Option<&Target>, req: &Request) -> Value {
    let mut reads = Reads::default();
    // An `observe` check starts the UI reader when it isn't up, and the reader holds the device's
    // UiAutomation connection until it is stopped. A reader this call started is stopped when the
    // checks are done, so the call leaves the device as it found it; one already up is left alone.
    let looks = target.is_some() && req.checks.iter().any(|c| matches!(c, Check::Observe(_)));
    let was_up = match target {
        Some(t) if looks => r.ui_reader_running(&t.base).unwrap_or(true),
        _ => true,
    };
    let results: Vec<CheckResult> = req
        .checks
        .iter()
        .enumerate()
        .map(|(i, c)| match (c, target) {
            (Check::Judge(_), _) => CheckResult::judge(i, c),
            (Check::Answer(a), _) => CheckResult::from_verdict(i, c, eval_answer(a, req.answer.as_deref())),
            (_, None) => CheckResult::error(i, c, "no device"),
            (_, Some(t)) => match check_one(r, t, &mut reads, req, c) {
                Ok((v, via)) => CheckResult { via: via.map(str::to_owned), ..CheckResult::from_verdict(i, c, v) },
                Err(why) => CheckResult::error(i, c, why),
            },
        })
        .collect();
    let mut released = None;
    if let Some(t) = target.filter(|_| looks && !was_up) {
        released = Some(r.stop_ui_reader(&t.base));
    }
    let score = Score::of(&results);
    let mut out = json!({
        "pass": score.pass, "score": score.score, "passed": score.passed, "failed": score.failed, "errors": score.errors,
        "total": score.total, "judged": score.judged, "which": req.which.name(),
        "task": req.task.as_ref().map(|t| t.id.as_str()), "params": req.params.to_json(),
        "results": results.iter().map(CheckResult::to_json).collect::<Vec<_>>(),
    });
    match released {
        Some(Ok(())) => out["reader_stopped"] = true.into(),
        Some(Err(e)) => out["warning"] = format!("the UI reader this call started could not be stopped: {e}").into(),
        None => {}
    }
    if let Some(t) = target {
        out["device"] = t.base["device"].clone();
        out["platform"] = t.platform.as_str().into();
    }
    out
}

/// One device check: read, then decide. `Err` is a state that couldn't be read.
fn check_one(
    r: &mut dyn Reader,
    t: &Target,
    reads: &mut Reads,
    req: &Request,
    c: &Check,
) -> Result<(Verdict, Option<&'static str>), String> {
    match c {
        Check::Db(d) => {
            let container = container_of(r, t, reads, &d.bundle_id)?;
            let mut q = json!({"bundle_id": d.bundle_id, "path": join(&container, &d.path)?, "sql": d.sql, "limit": 1000});
            if !d.params.is_empty() {
                q["params"] = d.params.iter().enumerate().map(|(i, v)| ((i + 1).to_string(), v.clone())).collect::<Map<_, _>>().into();
            }
            let (answer, via) = db_read(r, t, req.root, q)?;
            Ok((eval_db(d, &answer), via))
        }
        Check::Prefs(p) => {
            let mut q = json!({"bundle_id": p.bundle_id});
            if t.platform == Platform::Ios {
                // Through cfprefsd: what the app wrote and the disk hasn't seen yet.
                q["fresh"] = true.into();
            }
            Ok((eval_prefs(p, &r.read("prefs_read", &t.with(q))?), None))
        }
        Check::File(f) => {
            let container = container_of(r, t, reads, &f.bundle_id)?;
            let q = json!({"path": join(&container, &f.path)?});
            match r.read("read", &t.with(q)) {
                Ok(answer) => Ok((eval_file(f, &answer), None)),
                Err(e) if missing(&e) => {
                    Ok((Verdict { passed: false, detail: format!("{} doesn't exist ({e})", f.path), observed: Value::Null }, None))
                }
                Err(e) => Err(e),
            }
        }
        Check::Observe(o) => Ok((eval_observe(o, &reads.once(r, t, "observe", json!({}))?), None)),
        Check::Foreground(f) => Ok((eval_foreground(f, &reads.once(r, t, "foreground", json!({}))?), None)),
        Check::Log(l) => {
            let mut q = json!({});
            if let Some(since) = req.since {
                q["since"] = since.into();
            }
            Ok((eval_log(l, &r.read("logs", &t.with(q))?), None))
        }
        Check::Network(n) => {
            let flows = reads.once(r, t, "network_flows", json!({}))?;
            Ok((eval_network(n, &since(flows, req.since)), None))
        }
        Check::Answer(_) | Check::Judge(_) => Err("not a device check".into()),
    }
}

/// `flows` that started at or after `since` (Unix ms), all of them when there is none.
fn since(flows: Value, since: Option<u64>) -> Value {
    match (flows, since) {
        (Value::Array(a), Some(t)) => Value::Array(a.into_iter().filter(|f| f["started_ms"].as_u64().is_none_or(|ms| ms >= t)).collect()),
        (flows, _) => flows,
    }
}

/// An error that says the file isn't there: a failed check, not an unreadable state.
fn missing(error: &str) -> bool {
    let e = error.to_ascii_lowercase();
    e.contains("no such file") || e.contains("not found") || e.contains("does not exist")
}

/// `rel` under `container`, refusing a path that leaves it.
fn join(container: &str, rel: &str) -> Result<String, String> {
    let rel = rel.trim_start_matches('/');
    if rel.is_empty() || rel.split('/').any(|c| c == "..") {
        return Err(format!("`{rel}` isn't a path inside the app's container"));
    }
    Ok(format!("{}/{rel}", container.trim_end_matches('/')))
}

/// The app's data container as the file and database methods name paths: Android's is fixed
/// (`data/user/0/<package>`, which needs no read of its own), iOS's is in `containers`.
fn container_of(r: &mut dyn Reader, t: &Target, reads: &mut Reads, app: &str) -> Result<String, String> {
    if t.platform == Platform::Android {
        sim_android::apps::package_name(app)?;
        return Ok(format!("data/user/0/{app}"));
    }
    let all = reads.once(r, t, "containers", json!({}))?;
    all.as_array()
        .into_iter()
        .flatten()
        .find(|c| c["bundle_id"].as_str() == Some(app))
        .and_then(|c| c["data"].as_str())
        .map(str::to_owned)
        .ok_or_else(|| format!("`{app}` has no data container on this device: is it installed?"))
}

/// `db_query`, and on Android, when the app can't be reached as itself (a release build: no
/// `run-as`), the same query as root, which `root: false` turns off. Says `root` when it was.
fn db_read(r: &mut dyn Reader, t: &Target, root: bool, q: Value) -> Result<(Value, Option<&'static str>), String> {
    match r.read("db_query", &t.with(q.clone())) {
        Ok(v) => Ok((v, None)),
        Err(e) if root && t.platform == Platform::Android && run_as_refused(&e) => {
            let mut q = q;
            q["root"] = true.into();
            r.read("db_query", &t.with(q)).map(|v| (v, Some("root"))).map_err(|root_err| format!("{e}; as root: {root_err}"))
        }
        Err(e) => Err(e),
    }
}

/// `db`'s run-as refusals (`db::run_as_refusal`): the app isn't debuggable, or can't be run as.
fn run_as_refused(error: &str) -> bool {
    error.contains("isn't debuggable") || error.contains("can't run as")
}

#[cfg(test)]
#[path = "gym_check_tests.rs"]
mod tests;
