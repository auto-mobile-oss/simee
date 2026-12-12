//! `jobs` and `alarms` on Android (#2513): the work an app has scheduled, listed from `dumpsys
//! jobscheduler` and `dumpsys alarm`, and one job run now with `cmd jobscheduler run`. The dumps'
//! parsing and the run's refusals (`cmd` exits 0 either way) are `sim_core::background_work`. The
//! stock path (adb) is the only one: the native path, the app_process server's `JobScheduler` and
//! `AlarmManager` reads, doesn't exist yet. AOSP has no shell command that fires a pending alarm,
//! so `alarms` only lists.

use serde_json::{Value, json};
use sim_android::{Android, Device};
use sim_core::background_work as work;
use sim_core::platform::Platform;

use crate::params::opt_bool;

/// The methods this module serves.
pub(crate) const METHODS: [&str; 2] = ["jobs", "alarms"];

/// Why neither method has a native path yet: what `backend: native` answers.
const NATIVE_MISSING: &str = "jobs and alarms have no native path on Android yet (the app_process server's JobScheduler and AlarmManager reads); use backend stock or auto";

/// What a call asks of `jobs`: list `package`'s jobs (or every app's), or run one.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Jobs<'a> {
    List(Option<&'a str>),
    Run { package: &'a str, job_id: i64, force: bool },
}

/// The package a call names (`bundle_id`, or `package` as `app_info` takes it), checked.
fn package(p: &Value) -> Result<Option<&str>, String> {
    let name = ["bundle_id", "package"].iter().find_map(|k| p.get(k).and_then(Value::as_str));
    name.map(sim_core::background_work::package_arg).transpose()
}

pub(crate) fn parse_jobs(p: &Value) -> Result<Jobs<'_>, String> {
    let package = package(p)?;
    let force = opt_bool(p, "force")?;
    let Some(run) = p.get("run").filter(|v| !v.is_null()) else {
        if force.is_some() {
            return Err("`force` goes with `run`: it runs a job whose constraints aren't met".to_owned());
        }
        return Ok(Jobs::List(package));
    };
    let job_id = run.as_i64().ok_or_else(|| format!("`run` is a job id (an integer), not {run}"))?;
    let package = package.ok_or("`run` needs `bundle_id`: a job id belongs to an app")?;
    Ok(Jobs::Run { package, job_id, force: force.unwrap_or(false) })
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
        Jobs::List(package) => {
            let jobs = work::parse_jobs(&adb.dump_jobs(package)?, package);
            Ok(json!({"package": package, "count": jobs.len(), "jobs": jobs}))
        }
        Jobs::Run { package, job_id, force } => {
            let out = adb.run_job(package, job_id, force)?;
            let forced = work::parse_run(&out).map_err(|(_, why)| why)?;
            Ok(json!({"ran": true, "package": package, "job_id": job_id, "forced": forced, "output": out.trim()}))
        }
    }
}

fn alarms_on(adb: &sim_android::apps::Adb, package: Option<&str>) -> Result<Value, String> {
    let alarms = work::parse_alarms(&adb.dump_alarms()?, package);
    Ok(json!({"package": package, "count": alarms.len(), "alarms": alarms}))
}
