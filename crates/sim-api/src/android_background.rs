//! `jobs` and `alarms` on Android (#2513): the work an app has scheduled, listed from `dumpsys
//! jobscheduler` and `dumpsys alarm`, WorkManager's work by worker class from its diagnostics in the
//! log, and one job run now with `cmd jobscheduler run`. The dumps'
//! parsing and the run's refusals (`cmd` exits 0 either way) are `sim_core::background_work`. The
//! stock path (adb) is the only one: the native path, the app_process server's `JobScheduler` and
//! `AlarmManager` reads, doesn't exist yet. AOSP has no shell command that fires a pending alarm,
//! so `alarms` only lists.

use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_android::{Android, Device};
use sim_core::background_work as work;
use sim_core::platform::Platform;

use crate::params::opt_bool;

/// The methods this module serves.
pub(crate) const METHODS: [&str; 2] = ["jobs", "alarms"];

/// Why neither method has a native path yet: what `backend: native` answers.
const NATIVE_MISSING: &str = "jobs and alarms have no native path on Android yet (the app_process server's JobScheduler and AlarmManager reads); use backend stock or auto";

/// How long to wait for an app's WorkManager to log its work.
const WORK_WAIT: Duration = Duration::from_secs(5);
/// Between two reads of the log. The rows come in one go, so two reads that agree have them all.
const WORK_POLL: Duration = Duration::from_millis(250);

/// What a call asks of `jobs`: list `package`'s jobs (or every app's) or its WorkManager work, or run one.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Jobs<'a> {
    List(Option<&'a str>, Option<u32>),
    Workers(&'a str),
    Run { package: &'a str, what: Named<'a>, namespace: Option<&'a str>, user: Option<u32>, force: bool },
}

/// The job to run: its id, or the worker it runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Named<'a> {
    Job(i64),
    Worker(&'a str),
}

/// The package a call names (`bundle_id`, or `package` as `app_info` takes it), checked.
fn package(p: &Value) -> Result<Option<&str>, String> {
    let name = ["bundle_id", "package"].iter().find_map(|k| p.get(k).and_then(Value::as_str));
    name.map(sim_core::background_work::package_arg).transpose()
}

pub(crate) fn parse_jobs(p: &Value) -> Result<Jobs<'_>, String> {
    let package = package(p)?;
    let given = |k: &str| p.get(k).filter(|v| !v.is_null());
    let force = opt_bool(p, "force")?;
    let user = match given("user") {
        None => None,
        Some(v) => Some(
            v.as_u64().and_then(|u| u32::try_from(u).ok()).ok_or_else(|| format!("`user` is an Android user id (an integer), not {v}"))?,
        ),
    };
    let namespace = given("namespace")
        .map(|v| work::namespace_arg(v.as_str().ok_or_else(|| format!("`namespace` must be a string, not {v}"))?))
        .transpose()?;
    let workers = opt_bool(p, "workers")?.unwrap_or(false);
    let what = match (given("run"), given("run_worker")) {
        (Some(_), Some(_)) => return Err("give `run` or `run_worker`, not both".to_owned()),
        (Some(run), None) => Named::Job(run.as_i64().ok_or_else(|| format!("`run` is a job id (an integer), not {run}"))?),
        (None, Some(worker)) => Named::Worker(
            worker
                .as_str()
                .filter(|w| !w.is_empty())
                .ok_or_else(|| format!("`run_worker` is a worker's class, tag or unique name, not {worker}"))?,
        ),
        (None, None) => {
            if force.is_some() || namespace.is_some() {
                return Err("`force` and `namespace` go with `run`: they say how a job runs, and which one".to_owned());
            }
            if workers {
                return Ok(Jobs::Workers(package.ok_or("`workers` needs `bundle_id`: it asks that app's WorkManager")?));
            }
            return Ok(Jobs::List(package, user));
        }
    };
    if workers {
        return Err("`workers` lists: give it without `run`".to_owned());
    }
    let package = package.ok_or("`run` needs `bundle_id`: a job belongs to an app")?;
    Ok(Jobs::Run { package, what, namespace, user, force: force.unwrap_or(false) })
}

fn parse_alarms(p: &Value) -> Result<Option<&str>, String> {
    if p.get("fire").is_some_and(|v| !v.is_null()) {
        return Err("alarms can't be fired: Android has no shell command that fires a pending alarm".to_owned());
    }
    package(p)
}

pub(crate) fn call(android: &Android, d: &Device, method: &str, p: &Value) -> Result<Value, String> {
    if method == "jobs" { jobs(android, d, p) } else { alarms(android, d, p) }
}

fn jobs(android: &Android, d: &Device, p: &Value) -> Result<Value, String> {
    let jobs = parse_jobs(p)?;
    crate::backend::run(
        "jobs",
        Platform::Android,
        p,
        &mut (),
        |_| None,
        (|_: &mut ()| Err::<(), String>(NATIVE_MISSING.to_owned()), |_: &mut (), ()| Err(NATIVE_MISSING.to_owned())),
        (|_: &mut ()| d.adb_stock(android), |_: &mut (), adb| jobs_on(&adb, &jobs)),
    )
}

fn alarms(android: &Android, d: &Device, p: &Value) -> Result<Value, String> {
    let package = parse_alarms(p)?;
    crate::backend::run(
        "alarms",
        Platform::Android,
        p,
        &mut (),
        |_| None,
        (|_: &mut ()| Err::<(), String>(NATIVE_MISSING.to_owned()), |_: &mut (), ()| Err(NATIVE_MISSING.to_owned())),
        (|_: &mut ()| d.adb_stock(android), |_: &mut (), adb| alarms_on(&adb, package)),
    )
}

fn jobs_on(adb: &sim_android::apps::Adb, what: &Jobs<'_>) -> Result<Value, String> {
    match *what {
        Jobs::List(package, user) => {
            let mut jobs = work::parse_jobs(&adb.dump_jobs(package)?, package);
            jobs.retain(|j| user.is_none_or(|u| j.user_id == u));
            // The names are a bonus: a log that can't be read leaves them out.
            if jobs.iter().any(|j| j.work_manager)
                && let Ok(logged) = adb.logged_work(None)
            {
                work::name_workers(&mut jobs, &logged);
            }
            Ok(json!({"package": package, "count": jobs.len(), "jobs": jobs}))
        }
        Jobs::Workers(package) => {
            let workers = workers(adb, package)?;
            Ok(json!({"package": package, "count": workers.len(), "workers": workers}))
        }
        Jobs::Run { package, what, namespace, user, force } => {
            let (job_id, worker) = match what {
                Named::Job(id) => (id, None),
                Named::Worker(name) => {
                    let known = workers(adb, package)?;
                    let (id, work) = work::worker_job(&known, name)?;
                    (id, Some(work.clone()))
                }
            };
            let mut jobs = work::parse_jobs(&adb.dump_jobs(Some(package))?, Some(package));
            // A worker's job is one of WorkManager's, whatever id the app gave a job of its own.
            jobs.retain(|j| worker.is_none() || j.work_manager);
            let job = work::target(&jobs, job_id, namespace, user)?;
            let out = adb.run_job(package, &job, force)?;
            let forced = work::parse_run(&out).map_err(|(_, why)| why)?;
            let mut r = json!({"ran": true, "package": package, "job_id": job_id, "forced": forced, "output": out.trim()});
            if let Some(ns) = &job.namespace {
                r["namespace"] = json!(ns);
            }
            if let Some(w) = worker {
                r["worker"] = json!(w);
            }
            Ok(r)
        }
    }
}

/// `package`'s WorkManager work: it is asked for, and read from the log once two reads agree.
fn workers(adb: &sim_android::apps::Adb, package: &str) -> Result<Vec<work::Work>, String> {
    let since = adb.ask_for_work(package)?;
    let deadline = Instant::now() + WORK_WAIT;
    let mut last = Vec::new();
    loop {
        let now = adb.logged_work(Some(&since))?;
        if !now.is_empty() && now == last {
            return Ok(now);
        }
        if Instant::now() >= deadline {
            return if now.is_empty() { Err(no_work(package)) } else { Ok(now) };
        }
        last = now;
        std::thread::sleep(WORK_POLL);
    }
}

fn no_work(package: &str) -> String {
    format!(
        "{package} logged no WorkManager work: it has none, isn't built with WorkManager 2.4 or later, or its DiagnosticsReceiver is off; `jobs` lists its jobs"
    )
}

fn alarms_on(adb: &sim_android::apps::Adb, package: Option<&str>) -> Result<Value, String> {
    let alarms = work::parse_alarms(&adb.dump_alarms()?, package);
    Ok(json!({"package": package, "count": alarms.len(), "alarms": alarms}))
}
