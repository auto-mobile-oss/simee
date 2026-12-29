//! `push_readiness` (#5631): whether a push an app's backend sends can reach the app on this device,
//! as a list of checks. Each check stands alone: one that couldn't be read is `ok: null` with the
//! reason, and never counts as fine. Reading the device is `sim-api`'s; what it read is judged here.
//! docs/push.md says how to put each failing check right.

use serde_json::{Value, json};

pub use crate::broker::requirement::Host;
use crate::device::PrivacyState;
use crate::ios_notification_settings::{AlertStyle, Authorization, Settings};
use crate::notification_policy::{Channel, POST_PERMISSION};
use crate::support::Version;

mod gcm;

pub use gcm::{Connection, parse as parse_gcm, token_count_command};

/// Google Play services' package.
pub const PLAY_SERVICES: &str = "com.google.android.gms";
/// Its service that keeps the connection to Google's push service.
pub const GCM_SERVICE: &str = "com.google.android.gms/.gcm.GcmService";
/// The broadcast Play services hands a message to an app with.
pub const RECEIVE: &str = "com.google.android.c2dm.intent.RECEIVE";
/// The entitlement an iOS app needs for a device token.
pub const APS_ENVIRONMENT: &str = "aps-environment";

/// One check.
#[derive(Clone, Debug, PartialEq)]
pub struct Check {
    pub name: &'static str,
    /// `None`: it couldn't be read.
    pub ok: Option<bool>,
    pub value: Value,
    /// What to do about a failing check, or why it is unknown.
    pub hint: Option<String>,
}

impl Check {
    pub fn pass(name: &'static str, value: Value) -> Check {
        Check { name, ok: Some(true), value, hint: None }
    }

    pub fn fail(name: &'static str, value: Value, hint: impl Into<String>) -> Check {
        Check { name, ok: Some(false), value, hint: Some(hint.into()) }
    }

    pub fn unknown(name: &'static str, why: impl Into<String>) -> Check {
        Check { name, ok: None, value: Value::Null, hint: Some(why.into()) }
    }

    /// [`Check::pass`] where `ok`, else [`Check::fail`].
    fn of(name: &'static str, ok: bool, value: Value, hint: impl Into<String>) -> Check {
        if ok { Check::pass(name, value) } else { Check::fail(name, value, hint) }
    }

    fn to_json(&self) -> Value {
        json!({"name": self.name, "ok": self.ok, "value": self.value, "hint": self.hint})
    }
}

/// The method's answer. `ready` is true only when every check passed: a check nobody could read is
/// named in `unknown`, one that failed in `failing`, and either makes `ready` false.
pub fn answer(platform: &str, bundle_id: &str, checks: &[Check]) -> Value {
    let named = |ok: Option<bool>| checks.iter().filter(|c| c.ok == ok).map(|c| c.name).collect::<Vec<_>>();
    json!({
        "platform": platform,
        "bundle_id": bundle_id,
        "ready": !checks.is_empty() && checks.iter().all(|c| c.ok == Some(true)),
        "failing": named(Some(false)),
        "unknown": named(None),
        "checks": checks.iter().map(Check::to_json).collect::<Vec<_>>(),
    })
}

/// What was read of an Android device; an `Err` says why that read failed.
pub struct Android<'a> {
    pub package: &'a str,
    pub api: Result<u32, String>,
    /// `dumpsys package com.google.android.gms`.
    pub play_services: Result<String, String>,
    /// `dumpsys activity service` of [`GCM_SERVICE`].
    pub gcm: Result<String, String>,
    /// What [`token_count_command`] printed.
    pub tokens: Result<String, String>,
    /// `dumpsys package <package>`.
    pub app: Result<String, String>,
    /// Whether the app may post: the op, the permission and the app's importance together.
    pub posting: Result<bool, String>,
    pub channels: Result<Vec<Channel>, String>,
}

/// What `dumpsys package <package>` says of a package for user 0; `None` for a field it doesn't print.
#[derive(Default)]
struct UserState {
    installed: Option<bool>,
    enabled: Option<bool>,
    /// Force-stopped, or never launched since it was installed.
    stopped: Option<bool>,
}

fn user_state(dump: &str, package: &str) -> UserState {
    let head = format!("Package [{package}]");
    let mut lines = dump.lines().skip_while(|l| !l.trim_start().starts_with(&head)).skip(1);
    let Some(line) = lines.find(|l| l.trim_start().starts_with("User 0:")) else { return UserState::default() };
    let field = |k: &str| line.split_whitespace().find_map(|w| w.strip_prefix(k)?.strip_prefix('='));
    let flag = |k: &str| field(k).and_then(|v| v.parse::<bool>().ok());
    // PackageManager's COMPONENT_ENABLED_STATE_*: 0 default, 1 enabled, 2 disabled, 3 disabled by the user, 4 until used.
    let enabled = field("enabled").and_then(|v| v.parse::<u8>().ok()).map(|v| !matches!(v, 2..=4));
    UserState { installed: flag("installed"), enabled, stopped: flag("stopped") }
}

/// Whether `dump`, a whole `dumpsys package <package>`, has the package. An error when it says
/// neither: an empty or cut dump is no proof that a package is missing.
fn has_package(dump: &str, package: &str) -> Result<bool, String> {
    let head = format!("Package [{package}]");
    if dump.lines().any(|l| l.trim_start().starts_with(&head)) {
        return Ok(true);
    }
    match dump.contains("Unable to find package:") {
        true => Ok(false),
        false => Err(format!("`dumpsys package {package}` printed neither the package nor that there is none")),
    }
}

fn play_services(dump: &Result<String, String>) -> Check {
    const NAME: &str = "play_services";
    let dump = match dump {
        Ok(d) => d,
        Err(e) => return Check::unknown(NAME, format!("its package record couldn't be read: {e}")),
    };
    let missing = "this image has no Google Play services, so FCM can't reach it: use a google_apis or google_apis_playstore system image";
    match has_package(dump, PLAY_SERVICES) {
        Ok(true) => {}
        Ok(false) => return Check::fail(NAME, json!({"installed": false}), missing),
        Err(e) => return Check::unknown(NAME, e),
    }
    let version = json!(crate::app_info::parse_dumpsys_package(dump, PLAY_SERVICES).and_then(|p| p.version_name));
    let state = user_state(dump, PLAY_SERVICES);
    match (state.installed, state.enabled) {
        (Some(false), _) => Check::fail(NAME, json!({"installed": false, "version": version}), missing),
        (None, _) | (_, None) => {
            Check::unknown(NAME, "`dumpsys package com.google.android.gms` doesn't say whether it is installed and enabled for user 0")
        }
        (Some(true), Some(enabled)) => Check::of(
            NAME,
            enabled,
            json!({"installed": true, "enabled": enabled, "version": version}),
            "Google Play services is disabled: `adb shell pm enable com.google.android.gms`",
        ),
    }
}

/// Whether Android hands the app anything: a stopped app (force-stopped, or not launched since it
/// was installed) gets no broadcast until it is launched, and a disabled one gets none at all.
fn can_receive(state: &UserState) -> Check {
    const NAME: &str = "app_can_receive";
    let value = json!({"stopped": state.stopped, "enabled": state.enabled});
    match (state.enabled, state.stopped) {
        (Some(false), _) => Check::fail(NAME, value, "the app is disabled: `adb shell pm enable <package>`, then launch it"),
        (_, Some(true)) => {
            Check::fail(NAME, value, "the app is stopped (force-stopped, or never launched), so Android delivers no push to it: launch it")
        }
        (Some(true), Some(false)) => Check::pass(NAME, value),
        _ => Check { value, ..Check::unknown(NAME, "`dumpsys package` doesn't say whether the app is stopped and enabled for user 0") },
    }
}

/// The checks of an Android device, in the order a push meets them.
pub fn android(r: &Android) -> Vec<Check> {
    let mut checks = vec![play_services(&r.play_services)];
    let gone = checks[0].ok == Some(false);
    let gcm = match &r.gcm {
        _ if gone => Err("Google Play services isn't there or is disabled (play_services)".to_owned()),
        Ok(dump) => gcm::parse(dump),
        Err(e) => Err(format!("Play services' push service couldn't be read: {e}")),
    };
    checks.push(match &gcm {
        Err(e) if gone => Check::fail("push_connection", Value::Null, e),
        Err(e) => Check::unknown("push_connection", e),
        Ok(g) => gcm::connection_check(g),
    });
    let app = r.app.as_ref().map_err(|e| format!("the app's package record couldn't be read: {e}")).and_then(|dump| {
        let there = has_package(dump, r.package)?;
        let state = user_state(dump, r.package);
        if there && state.installed.is_none() {
            return Err(format!("`dumpsys package {}` doesn't say whether it is installed for user 0", r.package));
        }
        Ok((dump, state))
    });
    let dump = match app {
        Ok((dump, state)) if state.installed == Some(true) => {
            checks.push(Check::pass("app_installed", json!(true)));
            checks.push(can_receive(&state));
            Ok(dump)
        }
        Ok(_) => {
            checks.push(Check::fail("app_installed", json!(false), format!("{} isn't installed: install it", r.package)));
            Err("the app isn't installed (app_installed)".to_owned())
        }
        Err(e) => {
            checks.push(Check::unknown("app_installed", e.clone()));
            Err(e)
        }
    };
    let dump = match dump {
        Ok(dump) => dump,
        Err(why) => {
            let rest = [
                "app_can_receive",
                "fcm_receiver",
                "fcm_registration",
                "notification_permission",
                "notifications_enabled",
                "notification_channels",
            ];
            checks.extend(rest.map(|name| Check::unknown(name, why.clone())));
            return checks;
        }
    };
    let receivers = crate::app_info::receivers_of(dump, r.package, RECEIVE);
    checks.push(Check::of(
        "fcm_receiver",
        !receivers.is_empty(),
        json!(receivers),
        format!("the app has no receiver for {RECEIVE}, which Play services delivers every FCM message to: add the Firebase Messaging SDK"),
    ));
    checks.push(gcm::registration_check(&r.tokens));
    checks.push(permission(&r.api, dump, r.package));
    checks.push(match &r.posting {
        Ok(on) => Check::of(
            "notifications_enabled",
            *on,
            json!(on),
            "the app's notifications are off: `notification_policy` with enabled: true, or the app's notification settings",
        ),
        Err(e) => Check::unknown("notifications_enabled", e),
    });
    checks.push(channels(&r.channels));
    checks
}

fn permission(api: &Result<u32, String>, dump: &str, package: &str) -> Check {
    const NAME: &str = "notification_permission";
    match api {
        Err(e) => return Check::unknown(NAME, format!("the device's API level couldn't be read: {e}")),
        Ok(api) if *api < crate::notification_policy::POST_PERMISSION_API => return Check::pass(NAME, json!("not_needed")),
        Ok(_) => {}
    }
    match crate::android_settings::parse_package(dump, package) {
        Err(e) => Check::unknown(NAME, e),
        Ok(pkg) => match pkg.granted.get(POST_PERMISSION) {
            Some(true) => Check::pass(NAME, json!("granted")),
            Some(false) => Check::fail(
                NAME,
                json!("denied"),
                "POST_NOTIFICATIONS isn't granted: allow the app's request, or `notification_policy` with enabled: true",
            ),
            None if pkg.requested.iter().any(|p| p == POST_PERMISSION) => {
                Check::unknown(NAME, "the app asks for POST_NOTIFICATIONS and `dumpsys package` doesn't say whether it is granted")
            }
            None if pkg.target_sdk.is_some_and(|t| t >= crate::notification_policy::POST_PERMISSION_API) => Check::fail(
                NAME,
                json!("not_requested"),
                "the app targets API 33 or later and its manifest doesn't ask for POST_NOTIFICATIONS, so it can show nothing: declare it (the Firebase SDK does)",
            ),
            // Android asks for it by itself when an app that targets API 32 or below makes its first channel.
            None => Check::unknown(NAME, "the app's manifest doesn't ask for POST_NOTIFICATIONS, so `dumpsys package` lists no grant"),
        },
    }
}

fn channels(read: &Result<Vec<Channel>, String>) -> Check {
    const NAME: &str = "notification_channels";
    let all = match read {
        Ok(all) => all,
        Err(e) => return Check::unknown(NAME, e),
    };
    let blocked: Vec<&str> = all.iter().filter(|c| c.importance == Some(0)).map(|c| c.id.as_str()).collect();
    let unread: Vec<&str> = all.iter().filter(|c| c.importance.is_none()).map(|c| c.id.as_str()).collect();
    let value = json!({"channels": all.iter().map(Channel::to_json).collect::<Vec<_>>(), "blocked": blocked});
    if !blocked.is_empty() {
        let hint =
            format!("blocked, so nothing sent to them is shown: {}. Turn them on in the app's notification settings", blocked.join(", "));
        return Check::fail(NAME, value, hint);
    }
    if !unread.is_empty() {
        return Check { value, ..Check::unknown(NAME, format!("no importance could be read for: {}", unread.join(", "))) };
    }
    // None yet is fine: the Firebase SDK makes a fallback channel for a message that names none.
    Check::pass(NAME, value)
}

/// What was read for an iOS simulator; an `Err` says why that read failed.
pub struct Ios<'a> {
    pub bundle_id: &'a str,
    pub host: Host,
    /// `com.apple.CoreSimulator.SimRuntime.iOS-27-2`.
    pub runtime: &'a str,
    /// Whether it is installed; an `Err` where that couldn't be told.
    pub installed: Result<bool, String>,
    /// The executable's entitlements: the `__entitlements` section's, else the signature's.
    pub entitlements: Result<Value, String>,
    /// The lines of the device's log that say the system handed the app a device token.
    pub token_lines: Result<Vec<String>, String>,
    /// `Err` where they couldn't be read; an app that never asked reads as such.
    pub settings: Result<Authorization, String>,
}

/// The unified log's filter for [`Ios::token_lines`]: what usernotificationsd logs as it passes a
/// device token on to the app (the format string is in iOS 27.2's UserNotificationsServer). The
/// token isn't in it.
pub fn token_predicate(bundle_id: &str) -> String {
    let id = bundle_id.replace('\\', "\\\\").replace('"', "\\\"");
    format!("process == \"usernotificationsd\" AND eventMessage BEGINSWITH \"[{id}] Sending received device token\"")
}

/// The lines of `log show`'s output that are [`token_predicate`]'s; it prints the filter itself first.
pub fn token_lines(lines: Vec<String>, bundle_id: &str) -> Vec<String> {
    let mark = format!("[{bundle_id}] Sending received device token");
    lines.into_iter().filter(|l| l.contains(&mark) && !l.starts_with("Filtering the log data")).collect()
}

fn host(h: &Host) -> Check {
    const NAME: &str = "host";
    let needs = [(h.macos, Host::MACOS, "macOS"), (h.xcode, Host::XCODE, "Xcode")];
    let shown = |v: Option<Version>| v.map(|v| v.to_string());
    let value = json!({"apple_silicon": h.apple_silicon, "macos": shown(h.macos), "xcode": shown(h.xcode)});
    if let Some((_, need, what)) = needs.iter().find(|(have, need, _)| have.is_some_and(|have| have < *need)) {
        return Check::fail(NAME, value, format!("a simulator gets real pushes from {what} {}: update it", need.major));
    }
    if let Some((.., what)) = needs.iter().find(|(have, ..)| have.is_none()) {
        return Check { value, ..Check::unknown(NAME, format!("this host's {what} version couldn't be read")) };
    }
    if !h.apple_silicon {
        let why = "an Intel Mac needs a T2 chip for real pushes, and simee doesn't read whether this one has it";
        return Check { value, ..Check::unknown(NAME, why) };
    }
    Check::pass(NAME, value)
}

fn runtime(id: &str) -> Check {
    const NAME: &str = "runtime";
    let name = id.rsplit('.').next().unwrap_or(id);
    let need = crate::broker::requirement::REAL_PUSH_IOS;
    match name.strip_prefix("iOS-").and_then(|v| v.split('-').next()?.parse::<u64>().ok()) {
        Some(major) => {
            Check::of(NAME, major >= need, json!(name), format!("simulators get real pushes from iOS {need}: use a newer runtime"))
        }
        None => Check {
            value: json!(name),
            ..Check::unknown(NAME, format!("Apple documents real pushes in the simulator for iOS {need} and later only"))
        },
    }
}

fn aps_environment(read: &Result<Value, String>) -> Check {
    const NAME: &str = "aps_environment";
    let add = "add the Push Notifications capability in Xcode and rebuild";
    match read {
        Err(e) => Check::unknown(NAME, format!("the app's entitlements couldn't be read: {e}")),
        Ok(v) => match v[APS_ENVIRONMENT].as_str() {
            Some(env @ "development") => Check::pass(NAME, json!(env)),
            Some(env @ "production") => Check::fail(
                NAME,
                json!(env),
                "a simulator works with APNs' sandbox, which is the `development` environment: build with a development aps-environment",
            ),
            Some(other) => Check::fail(NAME, json!(other), format!("aps-environment is `development` or `production`: {add}")),
            None => Check::fail(
                NAME,
                Value::Null,
                format!("the app has no aps-environment entitlement, so iOS gives it no device token: {add}"),
            ),
        },
    }
}

/// The checks of an iOS simulator, in the order a push meets them.
pub fn ios(r: &Ios) -> Vec<Check> {
    let mut checks = vec![host(&r.host), runtime(r.runtime)];
    let why = match &r.installed {
        Ok(true) => {
            checks.push(Check::pass("app_installed", json!(true)));
            None
        }
        Ok(false) => {
            checks.push(Check::fail("app_installed", json!(false), format!("{} isn't installed: install it", r.bundle_id)));
            Some("the app isn't installed (app_installed)".to_owned())
        }
        Err(e) => {
            checks.push(Check::unknown("app_installed", e));
            Some(e.clone())
        }
    };
    if let Some(why) = why {
        let rest = ["aps_environment", "apns_registration", "notification_authorization", "notification_settings"];
        checks.extend(rest.map(|name| Check::unknown(name, why.clone())));
        return checks;
    }
    checks.push(aps_environment(&r.entitlements));
    checks.push(match &r.token_lines {
        Err(e) => Check::unknown("apns_registration", format!("the device's log couldn't be read: {e}")),
        Ok(lines) if lines.is_empty() => Check::unknown(
            "apns_registration",
            "the device's recent log has no device token handed to the app, which doesn't show that it never registered: \
             launch the app so that it calls registerForRemoteNotifications, then ask again",
        ),
        Ok(lines) => Check::pass("apns_registration", json!({"token_deliveries": lines.len()})),
    });
    match &r.settings {
        Err(e) => {
            checks.push(Check::unknown("notification_authorization", e));
            checks.push(Check::unknown("notification_settings", e));
        }
        Ok(a) => {
            checks.push(authorization(a.state));
            checks.push(settings(a.settings.as_ref()));
        }
    }
    checks
}

fn authorization(state: PrivacyState) -> Check {
    const NAME: &str = "notification_authorization";
    let grant = "`privacy grant notifications` on this app allows it, as accepting its request does";
    let value = json!(state.as_str());
    match state {
        // Provisional: delivered quietly, to Notification Center alone, which the value says.
        PrivacyState::Granted | PrivacyState::Provisional | PrivacyState::Ephemeral => Check::pass(NAME, value),
        PrivacyState::Denied => Check::fail(NAME, value, format!("the app may not show notifications: {grant}")),
        PrivacyState::NotDetermined => Check::fail(NAME, value, format!("the app was never allowed to show notifications: {grant}")),
        other => Check { value, ..Check::unknown(NAME, format!("`{}` isn't a state of notifications", other.as_str())) },
    }
}

fn settings(read: Option<&Settings>) -> Check {
    const NAME: &str = "notification_settings";
    let Some(s) = read else {
        return Check::fail(NAME, Value::Null, "the device keeps none for the app, which never asked (notification_authorization)");
    };
    let value = json!({"alert": s.alert, "badge": s.badge, "sound": s.sound, "lock_screen": s.lock_screen,
        "notification_center": s.notification_center, "style": s.style.as_str()});
    let nowhere = s.style == AlertStyle::None && s.lock_screen != Some(true) && s.notification_center != Some(true);
    // Only an alert shows a push: a badge or a sound that is off, or never asked for, hides none.
    match s.alert {
        None => Check::fail(NAME, value, "the app never asked for alerts, so a push shows no text: ask for `.alert`"),
        Some(false) => Check::fail(NAME, value, "alerts are off for this app: turn them on in Settings > Notifications on the device"),
        Some(true) if nowhere => Check::fail(
            NAME,
            value,
            "banners, the lock screen and Notification Center are all off for this app: turn one on in Settings > Notifications",
        ),
        Some(true) => Check::pass(NAME, value),
    }
}

#[cfg(test)]
mod tests;
