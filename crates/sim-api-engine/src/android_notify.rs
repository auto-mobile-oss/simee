//! iOS's `push`, `notify` and `biometric` on Android devices (#419,
//! docs/research/android-notify-biometric.md), through `sim_android::notify`:
//!
//! - `push`: an FCM message (`{data, notification}`, FCM's own shape) delivered to the app's
//!   Firebase receiver as Play services delivers one, as root. An APNs payload is refused.
//! - `notify`: an `am broadcast` of `name` as the action, with typed `extras`, to every receiver
//!   or `bundle_id`'s. A broadcast has no state, so iOS's `state` is refused.
//! - `biometric`: the fingerprint sensor through the console's `finger touch`: `match` touches an
//!   enrolled finger (1, or `finger_id`), `nomatch` one that isn't; `enroll` drives Settings' flow
//!   (`android_fingerprint.rs`, #2473). `status` counts what is enrolled, and
//!   `unenroll` removes every finger with the screen lock (no shell command removes one). There
//!   is no face sensor, so `face` is refused with why.
//!
//! `reset_keychain` has no Android counterpart; the dispatcher refuses it with
//! [`UNSUPPORTED_WHY`].

use serde_json::{Map, Value, json};
use sim_android::notify::{Extra, FcmMessage, NOMATCH_FINGER};
use sim_android::{Android, Device};

use crate::params::{need_str, opt_bool, str_param};

/// The methods this module answers.
pub const METHODS: &[&str] = &["push", "notify", "biometric"];

/// iOS methods Android has no faithful counterpart for, and why: the dispatcher adds the reason to
/// its "isn't available on Android devices" error.
pub const UNSUPPORTED_WHY: &[(&str, &str)] = &[(
    "reset_keychain",
    "Android has no device-wide keychain: each app's KeyStore keys belong to its uid and go when the app is uninstalled, and the \
     credentials `locksettings clear` resets are the screen lock's",
)];

/// Answers one of [`METHODS`] for the running device `d`. Parameters are read before adb or the
/// console is used.
pub fn call(android: &Android, d: &Device, method: &str, p: &Value) -> Result<Value, String> {
    let null = |r: Result<(), String>| r.map(|()| Value::Null);
    match method {
        "push" => {
            let package = need_str(p, "bundle_id")?;
            let message = fcm_message(p.get("payload").ok_or("missing parameter `payload`")?)?;
            null(d.adb(android)?.push(package, &message))
        }
        "notify" => {
            let action = need_str(p, "name")?;
            if !matches!(p.get("state"), None | Some(Value::Null)) {
                return Err("`notify` takes `state` for iOS devices only (a Darwin notification's 64-bit state; an Android \
                            broadcast carries `extras` instead)"
                    .into());
            }
            let package = str_param(p, "bundle_id");
            let extras = match p.get("extras") {
                None | Some(Value::Null) => Vec::new(),
                Some(Value::Object(m)) => extras(m)?,
                Some(other) => return Err(format!("`extras` must be an object, not {other}")),
            };
            null(d.adb(android)?.broadcast(action, package, &extras))
        }
        _ => {
            let action = need_str(p, "action")?;
            if opt_bool(p, "face")?.unwrap_or(false) {
                return Err("an Android emulator has no face sensor: `biometric` drives its fingerprint sensor (leave out `face`)".into());
            }
            let finger = match p.get("finger_id") {
                None | Some(Value::Null) => None,
                Some(v) => Some(
                    v.as_u64().and_then(|n| u32::try_from(n).ok()).filter(|n| *n > 0).ok_or("finger_id must be an integer, at least 1")?,
                ),
            };
            match action {
                "match" | "nomatch" => {
                    let finger = finger.unwrap_or(if action == "match" { 1 } else { NOMATCH_FINGER });
                    d.finger_touch(finger)?;
                    // The touch is done: a count that can't be read is left out, not an error.
                    Ok(touched(action, finger, crate::android_fingerprint::enrolled(android, d).ok()))
                }
                // Settings' enroll flow driven to one more fingerprint (#2473).
                "enroll" => crate::android_fingerprint::enroll(android, d, p),
                // No shell command removes one finger: they all go with the lock (#4785).
                "unenroll" if finger.is_some() => Err("`unenroll` takes no `finger_id`: no shell command removes one fingerprint, \
                                                       so it removes them all"
                    .into()),
                "unenroll" => crate::android_fingerprint::unenroll(android, d, p),
                "status" => crate::android_fingerprint::status(android, d),
                other => Err(format!("unknown action `{other}` (match, nomatch, enroll, unenroll or status)")),
            }
        }
    }
}

/// What `match` and `nomatch` answer (#4207). With nothing enrolled a `match` can't match, which
/// isn't an error: Settings' enroll screen takes the same touch.
pub fn touched(action: &str, finger: u32, enrolled: Option<u64>) -> Value {
    let mut v = json!({"action": action, "finger_id": finger});
    if let Some(n) = enrolled {
        v["enrolled_count"] = json!(n);
        if n == 0 && action == "match" {
            v["note"] = json!("no fingerprint is enrolled, so no app or lock screen accepts this touch: `enroll` one first");
        }
    }
    v
}

/// `push`'s payload as an FCM message: `data` (flat; numbers and booleans become strings, as FCM
/// sends every value) and `notification` (string fields).
fn fcm_message(payload: &Value) -> Result<FcmMessage, String> {
    let Value::Object(top) = payload else {
        return Err(format!("`payload` must be an object, not {payload}"));
    };
    if top.contains_key("aps") {
        return Err("`payload` is an APNs payload (`aps`), which is iOS's: on Android give FCM's message, \
                    {\"data\": {...}, \"notification\": {\"title\": ..., \"body\": ...}}"
            .into());
    }
    if let Some(key) = top.keys().find(|k| !matches!(k.as_str(), "data" | "notification")) {
        return Err(format!("`payload` has `{key}`; an FCM message on Android takes `data` and `notification`"));
    }
    let section = |key: &str, numbers: bool| -> Result<Vec<(String, String)>, String> {
        match top.get(key) {
            None | Some(Value::Null) => Ok(Vec::new()),
            Some(Value::Object(m)) => m
                .iter()
                .map(|(k, v)| match v {
                    Value::String(s) => Ok((k.clone(), s.clone())),
                    Value::Number(_) | Value::Bool(_) if numbers => Ok((k.clone(), v.to_string())),
                    other => Err(format!(
                        "`payload.{key}.{k}` must be a {}, not {other}",
                        if numbers { "string, number or boolean" } else { "string" }
                    )),
                })
                .collect(),
            Some(other) => Err(format!("`payload.{key}` must be an object, not {other}")),
        }
    };
    Ok(FcmMessage { data: section("data", true)?, notification: section("notification", false)? })
}

/// `notify`'s extras, each by its JSON type: a string `--es`, null `--esn`, a boolean `--ez`, an
/// integer `--ei` (or `--el` past 32 bits), another number `--ef`.
fn extras(m: &Map<String, Value>) -> Result<Vec<(String, Extra)>, String> {
    m.iter()
        .map(|(k, v)| {
            let extra = match v {
                Value::String(s) => Extra::Str(s.clone()),
                Value::Null => Extra::Null,
                Value::Bool(b) => Extra::Bool(*b),
                Value::Number(n) => match (n.as_i64(), n.as_f64()) {
                    (Some(i), _) => i32::try_from(i).map_or(Extra::Long(i), Extra::Int),
                    (None, Some(_)) if n.is_u64() => return Err(format!("extra `{k}` is past a long's range")),
                    (None, Some(f)) => Extra::Float(f),
                    (None, None) => return Err(format!("extra `{k}` isn't a number a broadcast can carry")),
                },
                other => Err(format!("extra `{k}` must be a string, number, boolean or null, not {other}"))?,
            };
            Ok((k.clone(), extra))
        })
        .collect()
}
