//! `app_ops` and `notification_policy` on Android (#2472): an app's app ops, and who may listen to
//! notifications, hold do-not-disturb access and post. Stock only (#2428): `appops`, `cmd
//! notification` and `settings` over the `adb` binary; the native path (the app_process server's
//! `AppOpsManager` and `NotificationManager`) is missing, so `backend::DECLARED` says so and `auto`
//! runs stock. `appops` and `cmd` exit 0 on failure, so each command's output is read for a
//! refusal. The commands and the reading of their output are `sim_core::app_ops`'s and
//! `sim_core::notification_policy`'s; every caller value reaches the shell single quoted.

use std::time::Duration;

use serde_json::{Value, json};
use sim_android::apps::Adb;
use sim_android::{Android, Device};
use sim_core::app_ops::{self as ops, Op};
use sim_core::notification_policy as np;
use sim_core::platform::Platform;

use crate::params::{app_param, opt_bool, str_param};

/// The methods this module serves.
pub(crate) const METHODS: [&str; 2] = ["app_ops", "notification_policy"];

const NATIVE_MISSING: &str =
    "this has no native path yet (AppOpsManager and NotificationManager from an app_process server); use backend stock or auto";

/// How long one command may take.
const LIMIT: Duration = Duration::from_secs(30);

/// The op a notification post is gated by (API 33+).
const POST_OP: &str = "POST_NOTIFICATION";

pub(crate) fn call(android: &Android, d: &Device, method: &str, p: &Value) -> Result<Value, String> {
    let api = d.api_level(android);
    match method {
        "app_ops" => crate::backend::run(
            "app_ops",
            Platform::Android,
            p,
            &mut (),
            |_| api,
            (|_: &mut ()| Err(NATIVE_MISSING.to_owned()), |_: &mut (), ()| Err(NATIVE_MISSING.to_owned())),
            (
                |_: &mut ()| Ok((ops_request(p)?, d.adb_stock(android)?)),
                |_: &mut (), (req, adb): (OpsRequest, Adb)| app_ops_stock(&adb, &req),
            ),
        ),
        "notification_policy" => crate::backend::run(
            "notification_policy",
            Platform::Android,
            p,
            &mut (),
            |_| api,
            (|_: &mut ()| Err(NATIVE_MISSING.to_owned()), |_: &mut (), ()| Err(NATIVE_MISSING.to_owned())),
            (
                |_: &mut ()| Ok((policy_request(p)?, d.adb_stock(android)?)),
                |_: &mut (), (req, adb): (PolicyRequest, Adb)| policy_stock(&adb, &req),
            ),
        ),
        other => Err(format!("{other} isn't an app ops method")),
    }
}

/// `command`'s output; a non-zero exit or a refusal in the text is the error.
fn run(adb: &Adb, command: &str, refusal: fn(&str) -> Option<String>) -> Result<String, String> {
    let (ok, out) = adb.shell_output(command, LIMIT)?;
    if let Some(why) = refusal(&out) {
        return Err(format!("`{command}` failed: {why}"));
    }
    if !ok {
        return Err(format!("`{command}` failed: {}", out.trim()));
    }
    Ok(out)
}

fn package(p: &Value) -> Result<Option<String>, String> {
    app_param(p).map(|n| sim_core::wear::package_name(n).map(str::to_owned)).transpose()
}

/// `app_ops`' parameters, checked before anything reaches the device.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct OpsRequest {
    package: String,
    op: Option<String>,
    mode: Option<String>,
}

pub(crate) fn ops_request(p: &Value) -> Result<OpsRequest, String> {
    let package = package(p)?.ok_or("missing `bundle_id` (the app's package)")?;
    let op = str_param(p, "op").map(|o| ops::op_name(o).map(str::to_owned)).transpose()?;
    let mode = str_param(p, "mode").map(|m| ops::mode_name(m).map(str::to_owned)).transpose()?;
    if mode.is_some() && op.is_none() {
        return Err("`mode` sets an op: give `op` too".into());
    }
    Ok(OpsRequest { package, op, mode })
}

fn read_ops(adb: &Adb, package: &str, op: Option<&str>) -> Result<Vec<Op>, String> {
    Ok(ops::parse(&run(adb, &ops::get_command(package, op), ops::refusal)?))
}

pub(crate) fn app_ops_stock(adb: &Adb, req: &OpsRequest) -> Result<Value, String> {
    let listed = |v: &[Op]| v.iter().map(Op::to_json).collect::<Vec<_>>();
    let mut out = json!({"bundle_id": req.package});
    let Some(op) = req.op.as_deref() else {
        let all = read_ops(adb, &req.package, None)?;
        out["ops"] = json!(listed(&all));
        return Ok(out);
    };
    let before = ops::mode_of(&read_ops(adb, &req.package, Some(op))?, op);
    out["op"] = json!(op);
    let Some(want) = req.mode.as_deref() else {
        out["mode"] = json!(before);
        return Ok(out);
    };
    run(adb, &ops::set_command(&req.package, op, want), ops::refusal)?;
    let now = read_ops(adb, &req.package, Some(op))?;
    let after = ops::mode_of(&now, op);
    if after != want {
        return Err(format!("`{op}` of {} reads {after} after setting it to {want}", req.package));
    }
    out["mode"] = json!(after);
    out["previous_mode"] = json!(before);
    out["changed"] = json!(before != want);
    Ok(out)
}

/// `notification_policy`'s parameters, checked before anything reaches the device.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct PolicyRequest {
    package: Option<String>,
    enabled: Option<bool>,
    dnd_access: Option<bool>,
    listener: Option<String>,
    listener_access: Option<bool>,
}

pub(crate) fn policy_request(p: &Value) -> Result<PolicyRequest, String> {
    let req = PolicyRequest {
        package: package(p)?,
        enabled: opt_bool(p, "enabled")?,
        dnd_access: opt_bool(p, "dnd_access")?,
        listener: str_param(p, "listener").map(|c| np::component(c).map(str::to_owned)).transpose()?,
        listener_access: opt_bool(p, "listener_access")?,
    };
    if (req.enabled.is_some() || req.dnd_access.is_some()) && req.package.is_none() {
        return Err("`enabled` and `dnd_access` are about one app: give `bundle_id`".into());
    }
    if req.listener_access.is_some() && req.listener.is_none() {
        return Err("`listener_access` needs `listener`, the component (package/class) to allow or disallow".into());
    }
    if req.listener.is_some() && req.listener_access.is_none() {
        return Err("`listener` needs `listener_access` (true to allow it, false to disallow it)".into());
    }
    Ok(req)
}

fn setting(adb: &Adb, key: &str) -> Result<Vec<String>, String> {
    Ok(np::parse_list(&run(adb, &np::read_setting_command(key), |_| None)?))
}

pub(crate) fn policy_stock(adb: &Adb, req: &PolicyRequest) -> Result<Value, String> {
    let mut changes = Vec::new();
    if let (Some(component), Some(allow)) = (&req.listener, req.listener_access) {
        run(adb, &np::listener_command(component, allow), np::refusal)?;
        let now = setting(adb, np::LISTENERS_SETTING)?;
        let stored = np::expand_component(component);
        if now.iter().any(|c| *c == stored || c == component) != allow {
            return Err(format!("{component} is {} the enabled listeners after the call", if allow { "not in" } else { "still in" }));
        }
        changes.push(json!({"listener": component, "allowed": allow}));
    }
    if let (Some(pkg), Some(allow)) = (&req.package, req.dnd_access) {
        run(adb, &np::dnd_command(pkg, allow), np::refusal)?;
        if setting(adb, np::POLICY_ACCESS_SETTING)?.iter().any(|c| c == pkg) != allow {
            return Err(format!("{pkg} {} do not disturb access after the call", if allow { "doesn't have" } else { "still has" }));
        }
        changes.push(json!({"dnd_access": allow, "bundle_id": pkg}));
    }
    if let (Some(pkg), Some(enabled)) = (&req.package, req.enabled) {
        let mode = if enabled { "allow" } else { "deny" };
        let o = OpsRequest { package: pkg.clone(), op: Some(POST_OP.into()), mode: Some(mode.into()) };
        app_ops_stock(adb, &o).map_err(|e| format!("{e} (an app's posting is the {POST_OP} app op, which Android has from API 33)"))?;
        changes.push(json!({"notifications_enabled": enabled, "bundle_id": pkg}));
    }
    let mut out = json!({
        "listeners": setting(adb, np::LISTENERS_SETTING)?,
        "dnd_access": setting(adb, np::POLICY_ACCESS_SETTING)?,
        "changes": changes,
    });
    if let Some(pkg) = &req.package {
        out["bundle_id"] = json!(pkg);
        // Below API 33 there is no such op, so the posting state is unknown rather than guessed.
        out["notifications_enabled"] = match read_ops(adb, pkg, Some(POST_OP)) {
            Ok(v) => match ops::mode_of(&v, POST_OP).as_str() {
                "ignore" | "deny" | "errored" => json!(false),
                _ => json!(true),
            },
            Err(_) => Value::Null,
        };
        let dump = run(adb, "dumpsys notification --noredact", |_| None).unwrap_or_default();
        out["channels"] = json!(np::parse_channels(&dump, pkg).iter().map(np::Channel::to_json).collect::<Vec<_>>());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_ops_parameters_are_checked_first() {
        let ok = ops_request(&json!({"bundle_id": "com.example.app", "op": "POST_NOTIFICATION", "mode": "deny"})).expect("ok");
        assert_eq!((ok.op.as_deref(), ok.mode.as_deref()), (Some("POST_NOTIFICATION"), Some("deny")));
        assert!(ops_request(&json!({})).is_err());
        assert!(ops_request(&json!({"bundle_id": "com.example.app", "mode": "allow"})).is_err());
        assert!(ops_request(&json!({"bundle_id": "com.example.app", "op": "X", "mode": "allow; reboot"})).is_err());
        assert!(ops_request(&json!({"bundle_id": "com.example.app", "op": "X;reboot"})).is_err());
        assert!(ops_request(&json!({"bundle_id": "x; reboot"})).is_err());
    }

    #[test]
    fn policy_parameters_are_checked_first() {
        assert!(policy_request(&json!({})).is_ok());
        assert!(policy_request(&json!({"enabled": true})).is_err());
        assert!(policy_request(&json!({"bundle_id": "com.example.app", "dnd_access": "yes"})).is_err());
        assert!(policy_request(&json!({"listener": "com.example.app/.S"})).is_err());
        assert!(policy_request(&json!({"listener_access": true})).is_err());
        assert!(policy_request(&json!({"listener": "com.example.app/.S;reboot", "listener_access": true})).is_err());
        assert!(policy_request(&json!({"listener": "com.example.app/.S", "listener_access": true})).is_ok());
    }
}
