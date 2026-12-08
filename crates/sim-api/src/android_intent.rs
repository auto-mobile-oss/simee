//! `intent` and `app_links` on Android (#2440): an intent sent with typed extras (`am start`,
//! `am broadcast`, `am startservice`) and a package's app links read, set, verified and reset
//! (`pm get-app-links`, `set-app-links`, `set-app-links-user-selection`, `verify-app-links`,
//! `reset-app-links`). Both are stock-path methods today (adb's shell, through simee's own adb
//! client where the device has one): the native path, `Context` and `DomainVerificationManager`
//! calls from an app_process server, is declared missing in `backend::DECLARED` and says so in
//! `help`. The command lines and the reading of what they print are `sim_core::intent`'s and
//! `sim_core::app_links`'.

use serde_json::{Value, json};
use sim_android::{Android, Device, apps::Adb};
use sim_core::app_links::{self, Call, Request};
use sim_core::intent::{Intent, parse_output};

/// The native path of `method`, which is missing: its check says so (`backend::DECLARED`'s
/// `Support::Missing` answers `native` and `auto` before this runs, so only `help` and the tests meet it).
#[allow(clippy::type_complexity)]
pub(crate) fn native(
    method: &'static str,
) -> (impl FnOnce(&mut ()) -> Result<(), String>, impl FnOnce(&mut (), ()) -> Result<Value, String>) {
    (move |_: &mut ()| Err(format!("`{method}` has no native path yet")), |_: &mut (), ()| Ok(Value::Null))
}

/// `intent`'s stock check: the request reads and the device has adb.
pub(crate) fn intent_check(d: &Device, android: &Android, p: &Value) -> Result<(Intent, Adb), String> {
    Ok((Intent::parse(p)?, d.adb(android)?))
}

/// `app_links`' stock check: the request reads and the device has adb.
pub(crate) fn links_check(d: &Device, android: &Android, p: &Value) -> Result<(Call, Adb), String> {
    Ok((Call::parse(p)?, d.adb(android)?))
}

/// Sends `intent` and reads what `am` printed.
pub(crate) fn send(adb: &Adb, intent: &Intent) -> Result<Value, String> {
    let command = intent.command();
    let limit = if intent.wait { adb.deadlines.start } else { adb.deadlines.query };
    let (_, out) = adb.shell_output(&command, limit)?;
    let outcome = parse_output(intent.kind, &out).map_err(|e| format!("`{command}`: {e}"))?;
    Ok(outcome.to_json(intent.kind, &command))
}

/// Runs one `pm` command; its refusal (it exits 0 for most) is an error naming it.
fn pm(adb: &Adb, command: &str) -> Result<String, String> {
    let (ok, out) = adb.shell_output(command, adb.deadlines.query)?;
    if let Some(why) = app_links::pm_error(&out) {
        return Err(format!("`{command}`: {why}"));
    }
    if !ok {
        return Err(format!("`{command}` failed: {}", out.trim()));
    }
    Ok(out)
}

/// Carries out `call` and answers with the package's app links as they read afterwards.
pub(crate) fn links(adb: &Adb, api: Option<u32>, call: &Call) -> Result<Value, String> {
    if let Some(api) = api.filter(|api| *api < app_links::MIN_API) {
        return Err(format!("app links need API {} or later (this device is API {api})", app_links::MIN_API));
    }
    let commands = call.commands();
    let mut ran = Vec::new();
    for c in &commands {
        let out = pm(adb, c)?;
        ran.push(c.clone());
        if matches!(call.request, Request::Get) {
            let report = app_links::parse_report(&out)?;
            return Ok(json!({"links": report.to_json(), "commands": ran}));
        }
    }
    // What a set, verify or reset left, as `pm` reports it.
    let read = Call { package: call.package.clone(), request: Request::Get, user: call.user }.commands().remove(0);
    let report = app_links::parse_report(&pm(adb, &read)?)?;
    ran.push(read);
    Ok(json!({"links": report.to_json(), "commands": ran}))
}
