//! `install`, `uninstall`, `launch` and `terminate` on iOS with two paths (#2451, #2428):
//!
//! - native: CoreSimulator in process.
//! - stock: `xcrun simctl install`, `uninstall`, `launch` and `terminate`.
//!
//! Everything around the call (an identical build skipped, the app's data cleared, the
//! libraries a launch inserts and the watch on it, an app that is already gone) is the same on both.

use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};
use sim_core::already;
use sim_core::error_detail::{app_failure, coded};
use sim_core::platform::Platform;
use sim_coresim::{Device, SimCall};

use super::stock_settings::{native_check, simctl_within};
use super::{Session, booted_with_simctl, stock_app_records, terminate_found_nothing};
use crate::params::{err, need_str, opt_bool, pairs, strings};
use crate::refuse_early::{bundle_id, launch_flags};

/// How long `simctl install` may take: a large app on a loaded host copies for minutes.
const INSTALL_LIMIT: Duration = Duration::from_secs(600);
const LIMIT: Duration = Duration::from_secs(60);

fn simctl_terminate(d: &Device, bundle: &str) -> Result<(), String> {
    simctl_within(d, "terminate", &[Some("terminate"), None, Some(bundle)], LIMIT).map(drop)
}

fn install_failed(e: impl std::fmt::Display) -> String {
    app_failure("app_install_failed", e)
}

fn launch_failed(e: impl std::fmt::Display) -> String {
    app_failure("app_launch_failed", e)
}

/// `install` on iOS by the path `backend` asks for.
pub(super) fn install(s: &mut Session, p: &Value) -> Result<Value, String> {
    for key in ["paths", "downgrade", "grant_all", "test", "user", "bundle", "signing_sha256", "allow_destructive_recovery"] {
        if p.get(key).is_some_and(|v| !v.is_null() && *v != json!(false) && *v != json!([])) {
            return Err(format!("`install` takes `{key}` for Android devices only (an iOS device installs one .app: `path`)"));
        }
    }
    if p.get("existing").is_some_and(|v| !v.is_null()) {
        return reset_existing(s, p);
    }
    need_str(p, "path")?;
    crate::backend::run(
        "install",
        Platform::Ios,
        p,
        s,
        |_| None,
        (
            |s: &mut Session| native_check(s, p, SimCall::Install),
            |_: &mut Session, d: Device| {
                install_with(&d, p, |path| d.install(path).map_err(install_failed), |id| d.terminate(id).map_err(err))
            },
        ),
        (
            |s: &mut Session| booted_with_simctl(s, p),
            |_: &mut Session, d: Device| {
                let put = |path: &str| {
                    // simctl takes a path from its own directory, which is this process's.
                    if !Path::new(path).exists() {
                        return Err(coded("bad_request", format!("no such app bundle: {path}")));
                    }
                    simctl_within(&d, "install", &[Some("install"), None, Some(path)], INSTALL_LIMIT).map(drop).map_err(install_failed)
                };
                install_with(&d, p, put, |id| simctl_terminate(&d, id))
            },
        ),
    )
}

/// The app `install {existing, reset_data}` clears (#5513). Without `reset_data` there is nothing to do:
/// an iOS device has no other user to install an app from.
fn existing_app(p: &Value) -> Result<&str, String> {
    let id = need_str(p, "existing")?;
    if p.get("path").is_some_and(|v| !v.is_null()) {
        return Err("`existing` names an app the device already has: it takes no `path`".into());
    }
    if opt_bool(p, "if_changed")?.unwrap_or(false) {
        return Err("`if_changed` compares an app's files (`path`), which `existing` has none of".into());
    }
    if !opt_bool(p, "reset_data")?.unwrap_or(false) {
        return Err(
            "`existing` on an iOS device goes with `reset_data: true`, which clears that app's data (to install an app, give `path`)"
                .into(),
        );
    }
    Ok(id)
}

/// `install {existing, reset_data}`: an installed app's data cleared, by the path `backend` asks for.
fn reset_existing(s: &mut Session, p: &Value) -> Result<Value, String> {
    let id = existing_app(p)?;
    let missing = || coded("app_not_installed", format!("`{id}` isn't installed on this device: `apps` lists the bundle ids that are"));
    crate::backend::run(
        "install",
        Platform::Ios,
        p,
        s,
        |_| None,
        (
            |s: &mut Session| native_check(s, p, SimCall::Terminate),
            |_: &mut Session, d: Device| {
                if !d.installed_apps().map_err(err)?.iter().any(|a| a == id) {
                    return Err(missing());
                }
                crate::install_check::reset_ios(Path::new(&d.data_path()), id, |id| drop(d.terminate(id)))
            },
        ),
        (
            |s: &mut Session| booted_with_simctl(s, p),
            |_: &mut Session, d: Device| {
                if !stock_app_records(&d)?.iter().any(|a| a["CFBundleIdentifier"] == id) {
                    return Err(missing());
                }
                crate::install_check::reset_ios(Path::new(&d.data_path()), id, |id| drop(simctl_terminate(&d, id)))
            },
        ),
    )
}

/// `if_changed` and `reset_data` (#3051) around `put`: an identical build skipped, the app's data cleared.
fn install_with(
    d: &Device,
    p: &Value,
    put: impl FnOnce(&str) -> Result<(), String>,
    stop: impl Fn(&str) -> Result<(), String>,
) -> Result<Value, String> {
    let path = need_str(p, "path")?;
    let Some(mut check) = crate::install_check::Ios::read(p, Path::new(path))? else { return put(path).map(|()| Value::Null) };
    let data = d.data_path();
    // Not running is nothing to stop.
    let terminate = |id: &str| drop(stop(id));
    if let Some(skipped) = check.skip(Path::new(&data), terminate)? {
        return Ok(skipped);
    }
    put(path)?;
    check.after(Path::new(&data), terminate)
}

/// `uninstall` on iOS by the path `backend` asks for. An app that isn't installed is already
/// uninstalled (#4205); a list that can't be read decides nothing.
pub(super) fn uninstall(s: &mut Session, p: &Value) -> Result<Value, String> {
    let bundle = bundle_id(p)?;
    for key in ["keep_data", "signing_sha256"] {
        if p.get(key).is_some_and(|v| !v.is_null() && *v != json!(false)) {
            return Err(format!("`uninstall` takes `{key}` for Android devices only"));
        }
    }
    crate::backend::run(
        "uninstall",
        Platform::Ios,
        p,
        s,
        |_| None,
        (
            |s: &mut Session| native_check(s, p, SimCall::Uninstall),
            |_: &mut Session, d: Device| {
                if d.installed_apps().is_ok_and(|apps| !apps.iter().any(|a| a == bundle)) {
                    return Ok(already::answer());
                }
                d.uninstall(bundle).map(|()| Value::Null).map_err(err)
            },
        ),
        (
            |s: &mut Session| booted_with_simctl(s, p),
            |_: &mut Session, d: Device| {
                // simctl answers success for an app that isn't there.
                if stock_app_records(&d).is_ok_and(|apps| !apps.iter().any(|a| a["CFBundleIdentifier"] == bundle)) {
                    return Ok(already::answer());
                }
                simctl_within(&d, "uninstall", &[Some("uninstall"), None, Some(bundle)], LIMIT).map(|_| Value::Null)
            },
        ),
    )
}

/// `terminate` on iOS by the path `backend` asks for; an app that isn't running is already terminated.
pub(super) fn terminate(s: &mut Session, p: &Value) -> Result<Value, String> {
    let bundle = bundle_id(p)?;
    let settled = |done: Result<(), String>| already::settle(done.map(|()| Value::Null), terminate_found_nothing);
    crate::backend::run(
        "terminate",
        Platform::Ios,
        p,
        s,
        |_| None,
        (|s: &mut Session| native_check(s, p, SimCall::Terminate), |_: &mut Session, d: Device| settled(d.terminate(bundle).map_err(err))),
        (|s: &mut Session| booted_with_simctl(s, p), |_: &mut Session, d: Device| settled(simctl_terminate(&d, bundle))),
    )
}

/// `launch` on iOS by the path `backend` asks for.
pub(super) fn launch(s: &mut Session, p: &Value) -> Result<Value, String> {
    bundle_id(p)?;
    launch_flags(p)?;
    crate::backend::run(
        "launch",
        Platform::Ios,
        p,
        s,
        |_| None,
        (
            |s: &mut Session| native_check(s, p, SimCall::Launch),
            |_: &mut Session, d: Device| launch_with(&d, p, |bundle, args, env, restart| super::launch_app(&d, bundle, args, env, restart)),
        ),
        (
            |s: &mut Session| booted_with_simctl(s, p),
            |_: &mut Session, d: Device| launch_with(&d, p, |bundle, args, env, restart| simctl_launch(&d, bundle, args, env, restart)),
        ),
    )
}

/// `simctl launch`: the environment goes as `SIMCTL_CHILD_` variables, the pid comes from `<bundle id>: <pid>`.
fn simctl_launch(d: &Device, bundle: &str, args: &[String], env: &[(String, String)], restart: bool) -> Result<i32, String> {
    let udid = d.udid();
    let env = super::past_boot(d, env)?;
    super::settle_home_press(&udid);
    let mut cmd = super::simctl_for(d);
    cmd.arg("launch").args(restart.then_some("--terminate-running-process")).arg(&udid).arg(bundle).args(args);
    cmd.envs(env.iter().map(|(k, v)| (format!("SIMCTL_CHILD_{k}"), v)));
    let out = crate::memtools::run_command(cmd, "simctl launch", LIMIT)?;
    if out.code != Some(0) {
        return Err(format!("simctl launch: {}", out.stderr.trim()));
    }
    let pid = launched_pid(&out.stdout, bundle).ok_or_else(|| format!("simctl launch named no pid: {}", out.stdout.trim()))?;
    crate::observe_ios::launched(&udid, pid);
    Ok(pid)
}

fn launched_pid(out: &str, bundle: &str) -> Option<i32> {
    out.lines().find_map(|l| l.strip_prefix(bundle)?.strip_prefix(": ")?.trim().parse().ok())
}

/// `start` launches the app with its arguments and environment and answers its pid.
fn launch_with(
    d: &Device,
    p: &Value,
    start: impl FnOnce(&str, &[String], &[(String, String)], bool) -> Result<i32, String>,
) -> Result<Value, String> {
    let bundle = bundle_id(p)?;
    super::refuse_being_updated(d, bundle).map_err(launch_failed)?;
    let launch = launch_flags(p)?;
    let mut env = pairs(p, "env");
    if launch.shaped {
        env.extend(super::shaper_env(d)?);
    }
    if launch.malloc_stack_logging {
        env.push(("MallocStackLogging".into(), "1".into()));
    }
    if launch.ui_trace {
        super::insert_library(&mut env, &super::ui_tracer(d)?)?;
    }
    let nav_reader = launch.nav_reader;
    if nav_reader {
        super::insert_library(&mut env, &super::nav_reader_lib(d)?)?;
    }
    super::add_app_shim(&mut env, crate::app_shim::launch_env(Path::new(&d.data_path()), bundle), || super::app_shim(d))?;
    let wait_alive = launch.wait_alive_ms;
    let pid = start(bundle, &strings(p, "args"), &env, launch.restart)
        .map_err(|e| launch_failed(sim_ios_guest::ios_error_text::launch_failed(bundle, &e, || super::is_installed(d, bundle))))?;
    // An app that dies at once still gets a pid from the service (#4203): watch it.
    let alive = || u32::try_from(pid).is_ok_and(crate::process_alive);
    let pause = |ms| std::thread::sleep(Duration::from_millis(ms));
    if let Some(after) = sim_guest::launch::watch_alive(wait_alive, alive, pause) {
        return Err(launch_failed(sim_guest::launch::exited_message(bundle, pid, after)));
    }
    if !nav_reader {
        return Ok(json!({"pid": pid}));
    }
    // Where the reader writes: the app's own TMPDIR, read off the process.
    let tmpdir = match sim_coresim::procs::procargs(pid) {
        None => Err("the app's arguments couldn't be read (it may have exited)"),
        Some(buf) => match sim_debug::process::ProcArgs::parse(&buf) {
            None => Err("the app's arguments couldn't be parsed"),
            Some(a) => a.var("TMPDIR").map(str::to_owned).ok_or("the app has no TMPDIR"),
        },
    };
    Ok(match tmpdir {
        Ok(t) => json!({"pid": pid, "nav_report": crate::nav_reader::report_path(&t, pid).display().to_string()}),
        Err(why) => json!({"pid": pid, "nav_report": null, "nav_report_error": why}),
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{existing_app, launched_pid};

    #[test]
    fn existing_clears_data_and_nothing_else() {
        assert_eq!(existing_app(&json!({"existing": "com.a", "reset_data": true})), Ok("com.a"));
        for (p, why) in [
            (json!({"existing": "com.a"}), "goes with `reset_data: true`"),
            (json!({"existing": "com.a", "reset_data": true, "path": "/a.app"}), "takes no `path`"),
            (json!({"existing": "com.a", "reset_data": true, "if_changed": true}), "has none of"),
            (json!({"existing": "com.a", "reset_data": "yes"}), "reset_data"),
            (json!({"existing": 3, "reset_data": true}), "existing"),
        ] {
            assert!(existing_app(&p).expect_err("refused").contains(why), "{p}");
        }
    }

    #[test]
    fn the_pid_a_launch_prints_follows_its_bundle_id() {
        assert_eq!(launched_pid("com.example.app: 4242\n", "com.example.app"), Some(4242));
        assert_eq!(launched_pid("com.example.app.two: 7\n", "com.example.app"), None);
        assert_eq!(launched_pid("", "com.example.app"), None);
    }
}
