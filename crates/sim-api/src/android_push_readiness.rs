//! `push_readiness` on Android (#5631): what `sim_core::push_readiness` judges, read by
//! `dumpsys` and `appops` as the shell user, and in a debuggable app's own files by `run-as` (the
//! agent can't be the app, so the native path runs that line over simee's own adb client), never root. Two backends, as `app_ops` has them: the
//! same commands over the `adb` binary (stock) or through simee's guest agent (native, API 30+).
//! Every read stands alone: one that fails is an unknown check. Nothing is changed and nothing is
//! sent.

use std::time::Duration;

use serde_json::Value;
use sim_android::apps::Adb;
use sim_android::{Android, Device};
use sim_core::app_ops::{self as ops, Command};
use sim_core::notification_policy as np;
use sim_core::platform::Platform;
use sim_core::push_readiness as push;

use crate::android_app_ops::{Guest, POST_OP, api_level, dump_notification, native_check, read_ops, run, run_native};
use crate::android_ime::DeviceAgent;
use crate::params::app_param;

const TOKENS_LIMIT: Duration = Duration::from_secs(15);

/// The app asked about.
pub(crate) fn request(p: &Value) -> Result<String, String> {
    let id = app_param(p).ok_or("missing `bundle_id` (the app's package)")?;
    sim_core::wear::package_name(id).map(str::to_owned)
}

pub(crate) fn call(android: &Android, d: &Device, p: &Value) -> Result<Value, String> {
    let api = d.api_level(android);
    let asked_native = p.get("backend").and_then(Value::as_str) == Some("native");
    crate::backend::run(
        "push_readiness",
        Platform::Android,
        p,
        &mut (),
        |_| api,
        (
            |_: &mut ()| native_check(d, android, request(p)),
            |_: &mut (), (package, agent): (String, DeviceAgent)| {
                run_native(&agent, |g| {
                    let read = probe(g, &package, api, || token_count(d.adb_native()?, &package));
                    // A read the agent was refused may work over adb: `auto` asks there instead of leaving it unknown.
                    if g.refused() && !asked_native { Err("the agent was refused a read".to_owned()) } else { read }
                })
            },
        ),
        (
            |_: &mut ()| Ok((request(p)?, d.adb_stock(android)?)),
            |_: &mut (), (package, adb): (String, Adb)| probe(&adb, &package, api, || token_count(adb.clone(), &package)),
        ),
    )
}

/// How many FCM tokens the app stored, as the guest printed it. `run-as`'s refusal is an answer too.
fn token_count(adb: Adb, package: &str) -> Result<String, String> {
    adb.shell_output(&push::token_count_command(package), TOKENS_LIMIT).map(|(_, out)| out)
}

/// The checks on either path. An error only when the device answered none of the reads.
fn probe(g: &impl Guest, package: &str, api: Option<u32>, tokens: impl FnOnce() -> Result<String, String>) -> Result<Value, String> {
    let dump = |package: &str| run(g, &Command::DumpPackage { package: package.to_owned() }, |_| None);
    let api = api_level(g, api);
    let play_services = dump(push::PLAY_SERVICES);
    let gcm = run(g, &Command::DumpService { component: push::GCM_SERVICE.to_owned() }, |_| None);
    let app = dump(package);
    let notifications = dump_notification(g);
    if let (Err(e), Err(_), Err(_), Err(_)) = (&play_services, &gcm, &app, &notifications) {
        return Err(e.clone());
    }
    let permission = api.as_ref().is_ok_and(|a| *a >= np::POST_PERMISSION_API);
    let op = read_ops(g, package, Some(POST_OP));
    let posting = posting(op, app.as_ref(), notifications.as_ref(), permission, package);
    let checks = push::android(&push::Android {
        package,
        api,
        play_services,
        gcm,
        tokens: tokens(),
        channels: notifications.as_ref().map(|dump| np::parse_channels(dump, package)).map_err(Clone::clone),
        app,
        posting,
    });
    Ok(push::answer("android", package, &checks))
}

/// Whether the app may post, as `notification_policy` works it out.
fn posting(
    op: Result<Vec<ops::Op>, String>,
    app: Result<&String, &String>,
    notifications: Result<&String, &String>,
    permission: bool,
    package: &str,
) -> Result<bool, String> {
    let granted = match permission {
        true => sim_core::android_settings::parse_package(app?, package)?.granted.get(np::POST_PERMISSION).copied(),
        false => None,
    };
    let importance = np::app_importance(notifications?, package);
    Ok(np::posting_enabled(&ops::mode_of(&op?, POST_OP), granted, importance.as_deref()))
}
