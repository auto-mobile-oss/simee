//! `intent` and `app_links` on Android (#2440): an intent sent with typed extras and a package's
//! app links read, set, verified and reset. Two backends (#2428). Stock is adb's shell (through
//! simee's own adb client where the device has one): `am start|broadcast|startservice` and `pm
//! get-app-links|set-app-links|set-app-links-user-selection|verify-app-links|reset-app-links`.
//! Native (#2617) is simee's guest agent (`sim_android::settings_agent`, the one `settings` uses):
//! the intent as typed fields, sent through the binder calls `am` makes (from API 30), and
//! `DomainVerificationManager` for get and set (from API 31). Both answer the same shape; the
//! request, the command lines and the reading of each path's answer are `sim_core::intent`'s and
//! `sim_core::app_links`'.

use std::time::Duration;

use serde_json::{Value, json};
use sim_android::{Android, Device, apps::Adb};
use sim_core::app_links::{self, Call, Request};
use sim_core::intent::{Intent, agent_outcome, parse_output};
use sim_core::intent_query;

/// `intent`'s native check: the request reads, the device has adb, and this host can supply the
/// agent. Touches no device.
pub(crate) fn intent_native_check(d: &Device, android: &Android, p: &Value) -> Result<(Intent, Adb), String> {
    let intent = Intent::parse(p)?;
    if !intent.dry_run {
        broadcast_result_native(intent.kind, d.api_level(android))?;
    }
    let adb = d.adb(android)?;
    sim_android::settings_agent::available(android)?;
    Ok((intent, adb))
}

/// From API 34 the system drops an ordered broadcast's result for a caller with no app, so a
/// native broadcast would answer the enqueue status (0) before any receiver runs, where `am
/// broadcast` waits and reports the receivers' code. Refused there, so `auto` runs stock and says
/// why. An unknown level is let through: the agent's own reply still says what it got.
pub(crate) fn broadcast_result_native(kind: sim_core::intent::Kind, api: Option<u32>) -> Result<(), String> {
    if kind == sim_core::intent::Kind::Broadcast && api.is_some_and(|a| a >= 34) {
        return Err("a broadcast's receivers' result can't be read natively from API 34 (the system drops it for a \
                    caller with no app): stock `am broadcast` waits for them"
            .into());
    }
    Ok(())
}

/// How long an intent's answer may take: a launch waited for gets the start deadline.
fn intent_limit(adb: &Adb, intent: &Intent) -> Duration {
    if intent.wait { adb.deadlines.start } else { adb.deadlines.query }
}

/// An error for a broadcast to a package that isn't installed or a receiver that doesn't exist, which
/// Android answers as it does any other (#5133).
fn reaches_somebody(adb: &Adb, intent: &Intent) -> Result<(), String> {
    if intent.kind != sim_core::intent::Kind::Broadcast {
        return Ok(());
    }
    match (&intent.component, &intent.package) {
        (Some(component), _) => adb.receiver_exists(component, intent.user.as_ref()),
        (None, Some(package)) => adb.can_receive(sim_android::apps::package_name(package)?),
        (None, None) => Ok(()),
    }
}

/// Sends `intent` through the agent and reads its reply as `am`'s output is read.
pub(crate) fn send_native(adb: &Adb, android: &Android, intent: &Intent) -> Result<Value, String> {
    if intent.dry_run {
        let ask = |args: &Vec<String>| -> Result<String, String> {
            let request = json!({"op": "svc", "call": "shell", "service": "package", "args": args});
            let reply = adb.agent_request(&|| sim_android::settings_agent::local_dex(android), &request, adb.deadlines.query)?;
            Ok(reply["output"].as_str().ok_or_else(|| format!("the agent's reply has no output: {reply}"))?.to_owned())
        };
        let printed = intent_query::queries(intent)?.iter().map(ask).collect::<Result<Vec<_>, _>>()?;
        return intent_query::answer(intent, &printed);
    }
    reaches_somebody(adb, intent)?;
    let call = intent.agent_call();
    let reply = adb
        .agent_request(&|| sim_android::settings_agent::local_dex(android), &intent.agent_request(), intent_limit(adb, intent))
        .map_err(|e| format!("{call}: {e}"))?;
    let outcome = agent_outcome(intent.kind, &reply).map_err(|e| format!("{call}: {e}"))?;
    Ok(outcome.to_json(intent.kind, call))
}

/// `app_links`' native check: the request reads, the API has a native path for its action, the
/// device has adb, and this host can supply the agent. Touches no device.
pub(crate) fn links_native_check(d: &Device, android: &Android, p: &Value) -> Result<(Call, Value, Adb), String> {
    let call = Call::parse(p)?;
    let request = call.agent_request()?;
    let adb = d.adb(android)?;
    sim_android::settings_agent::available(android)?;
    Ok((call, request, adb))
}

/// Carries out `call` through the agent and answers with the package's app links as they read
/// afterwards, in the report `pm get-app-links` gives.
pub(crate) fn links_native(adb: &Adb, android: &Android, call: &Call, request: &Value) -> Result<Value, String> {
    let reply = adb
        .agent_request(&|| sim_android::settings_agent::local_dex(android), request, adb.deadlines.query)
        .map_err(|e| format!("DomainVerificationManager: {e}"))?;
    let report = app_links::Report::from_agent(call, &reply).map_err(|e| format!("DomainVerificationManager: {e}"))?;
    Ok(json!({"links": report.to_json(), "commands": call.agent_calls()}))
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
    if intent.dry_run {
        let ask = |args: &Vec<String>| adb.shell_output(&intent_query::line(args), adb.deadlines.query).map(|(_, out)| out);
        let printed = intent_query::queries(intent)?.iter().map(ask).collect::<Result<Vec<_>, _>>()?;
        return intent_query::answer(intent, &printed);
    }
    reaches_somebody(adb, intent)?;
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

#[cfg(test)]
mod broadcast_api_tests {
    use super::broadcast_result_native;
    use sim_core::intent::Kind;

    #[test]
    fn a_broadcast_is_stock_only_from_api_34() {
        assert!(broadcast_result_native(Kind::Broadcast, Some(34)).is_err());
        assert!(broadcast_result_native(Kind::Broadcast, Some(36)).is_err());
        assert!(broadcast_result_native(Kind::Broadcast, Some(33)).is_ok());
        assert!(broadcast_result_native(Kind::Broadcast, None).is_ok());
        assert!(broadcast_result_native(Kind::Start, Some(36)).is_ok());
    }
}
