//! `ctrlproxy` on Android (#3324): CtrlProxy's APK (`scripts/ondevice-build.sh android`) installed,
//! its accessibility service enabled beside the ones already there, read back and taken off again.
//! The method row is the iOS runner's (#2458); Android's actions are install, enable, status and
//! remove. The steps are `sim_android::ctrlproxy::setup`, the readings `sim_guest::ctrlproxy::android`.
//!
//! Two paths (#2428), both adb's: native runs the shell and the install over simee's own adb client
//! (a device simee's emu runs), stock through the `adb` binary. The status probe's port forward is the
//! binary's on both; without one the probe says so and `answering` is false.

use std::path::Path;

use serde_json::{Value, json};
use sim_android::ctrlproxy::setup::{self, Report};
use sim_android::{Android, Device};
use sim_core::platform::Platform;
use sim_guest::ctrlproxy::android::{Action, State};

use crate::params::{need_str, str_param};

/// What a call asks for, checked before adb is looked for.
struct Request {
    action: Action,
    apk: Option<String>,
    port: Option<u16>,
    version: Option<String>,
}

fn parse(p: &Value) -> Result<Request, String> {
    let action = Action::parse(str_param(p, "action"))?;
    let apk = match action {
        Action::Install => Some(need_str(p, "apk").map_err(|_| {
            "`ctrlproxy {action: install}` needs `apk`: the APK from `scripts/ondevice-build.sh android` (its `android-apk` line, control-proxy-debug.apk)".to_owned()
        })?),
        _ => str_param(p, "apk"),
    };
    let port = match p.get("port").filter(|v| !v.is_null()) {
        None => None,
        Some(v) => {
            Some(v.as_u64().and_then(|n| u16::try_from(n).ok()).filter(|n| *n != 0).ok_or("`port` must be a host port from 1 to 65535")?)
        }
    };
    Ok(Request { action, apk: apk.map(str::to_owned), port, version: str_param(p, "version").map(str::to_owned) })
}

pub fn call(android: &Android, d: &Device, p: &Value) -> Result<Value, String> {
    let req = parse(p)?;
    crate::backend::run(
        "ctrlproxy",
        Platform::Android,
        p,
        &mut (),
        |_| None,
        (
            |_: &mut ()| d.adb_native(),
            // The status probe's forward runs the `adb` binary, which simee's own client has none of.
            |_: &mut (), adb| run(&adb, d.adb_stock(android).as_ref().unwrap_or(&adb), &req),
        ),
        (|_: &mut ()| d.adb_stock(android), |_: &mut (), adb| run(&adb, &adb, &req)),
    )
}

fn run(adb: &sim_android::apps::Adb, tunnel: &sim_android::apps::Adb, req: &Request) -> Result<Value, String> {
    match req.action {
        Action::Install => {
            let apk = req.apk.as_deref().ok_or("`apk` is missing")?;
            setup::install(adb, Path::new(apk))?;
            Ok(json!({"action": "install", "installed": true, "apk": apk}))
        }
        Action::Enable => {
            let e = setup::enable(adb)?;
            Ok(json!({"action": "enable", "enabled": true, "changed": e.changed, "services_before": e.before, "services": e.after}))
        }
        Action::Status => Ok(status_json(&setup::status(adb, tunnel, req.port, setup::PROBE)?, req.version.as_deref())),
        Action::Remove => {
            let r = setup::remove(adb)?;
            Ok(json!({"action": "remove", "disabled": r.disabled, "uninstalled": r.uninstalled, "services": r.services}))
        }
    }
}

fn status_json(r: &Report, expected: Option<&str>) -> Value {
    let state = r.status.state(expected);
    json!({
        "action": "status",
        "state": state.name(),
        "installed": r.status.installed,
        "version_name": r.status.version_name,
        "version_code": r.status.version_code,
        "version_mismatch": state == State::VersionMismatch,
        "enabled": r.status.enabled,
        "bound": r.status.bound,
        "answering": r.status.answering,
        "services": r.services,
        // The probe's own forward: a free host port each run, so parity leaves it out.
        "probe_port": r.port,
        "supported_commands": r.supported_commands,
        "probe_error": r.probe_error,
    })
}
