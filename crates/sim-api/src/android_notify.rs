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
pub(crate) const METHODS: &[&str] = &["push", "notify", "biometric"];

/// iOS methods Android has no faithful counterpart for, and why: the dispatcher adds the reason to
/// its "isn't available on Android devices" error.
pub(crate) const UNSUPPORTED_WHY: &[(&str, &str)] = &[(
    "reset_keychain",
    "Android has no device-wide keychain: each app's KeyStore keys belong to its uid and go when the app is uninstalled, and the \
     credentials `locksettings clear` resets are the screen lock's",
)];

/// Answers one of [`METHODS`] for the running device `d`. Parameters are read before adb or the
/// console is used.
pub(crate) fn call(android: &Android, d: &Device, method: &str, p: &Value) -> Result<Value, String> {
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
fn touched(action: &str, finger: u32, enrolled: Option<u64>) -> Value {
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

/// Run against `sim_android::testing`'s fake adb and emulator, which are unix only.
#[cfg(all(test, unix))]
mod tests {
    use serde_json::json;
    use sim_android::testing::{FakeAdb, FakeEmulator, fake_adb, fake_emulator};

    use super::*;
    use crate::{Session, call_method as call};

    struct Fixture {
        s: Session,
        _root: sim_core::scratch::Scratch,
        adb: FakeAdb,
        emulator: FakeEmulator,
    }

    /// A session over a running AVD `phone` whose adb is the fake.
    fn fixture(tag: &str) -> Fixture {
        let dir = sim_core::scratch::Scratch::short(&format!("sa-anotify-{tag}"));
        let image = dir.join("sdk/system-images/android-36/google_apis/arm64-v8a");
        std::fs::create_dir_all(&image).expect("image dir");
        std::fs::write(image.join("system.img"), b"s").expect("system.img");
        std::fs::write(image.join("source.properties"), "AndroidVersion.ApiLevel=36\nSystemImage.TagId=google_apis\n").expect("props");
        let mut android = Android::new(emu_avd::Env { sdk_root: Some(dir.join("sdk")), avd_home: dir.join("avd") });
        android.running_dir = Some(dir.join("running"));
        android.create("phone", "system-images;android-36;google_apis;arm64-v8a", None).expect("create");
        let adb = fake_adb(&android);
        let emulator = fake_emulator(&android, "phone");
        Fixture { s: Session::with_android(android), _root: dir, adb, emulator }
    }

    fn run(f: &mut Fixture, method: &str, p: Value) -> Result<Value, String> {
        let mut p = p;
        p["device"] = json!("phone");
        p["platform"] = json!("android");
        call(&mut f.s, method, &p)
    }

    #[test]
    fn help_lists_both_platforms_for_push_notify_and_biometric() {
        let help = call(&mut Session::default(), "help", &json!({"full": true})).expect("help");
        for method in METHODS {
            let row = help.as_array().and_then(|a| a.iter().find(|x| x["method"] == *method)).expect(method);
            assert_eq!(row["platforms"], json!(["android", "ios"]), "{method}");
        }
        let row = help.as_array().and_then(|a| a.iter().find(|x| x["method"] == "reset_keychain")).expect("reset_keychain");
        assert_eq!(row["platforms"], json!(["ios"]));
    }

    #[test]
    fn push_delivers_an_fcm_message_to_the_app() {
        let mut f = fixture("push");
        let payload = json!({"data": {"order": 42, "paid": true, "note": "x"}, "notification": {"title": "Hi", "body": "Sent"}});
        assert_eq!(run(&mut f, "push", json!({"bundle_id": "com.example.app", "payload": payload})), Ok(Value::Null));
        let calls = f.adb.calls();
        assert_eq!(calls.len(), 2, "{calls:?}");
        for extra in [
            "--es 'note' 'x'",
            "--es 'order' '42'",
            "--es 'paid' 'true'",
            "--es 'gcm.n.title' 'Hi'",
            "--es 'gcm.n.body' 'Sent'",
            "--es 'gcm.n.e' '1'",
        ] {
            assert!(calls[1].contains(extra), "{extra}: {}", calls[1]);
        }
    }

    #[test]
    fn push_refuses_what_isnt_an_fcm_message_before_adb_runs() {
        let mut f = fixture("pushparams");
        let app = "com.example.app";
        for (p, says) in [
            (json!({"payload": {"data": {"a": "b"}}}), "missing string parameter `bundle_id`"),
            (json!({"bundle_id": app}), "missing parameter `payload`"),
            (json!({"bundle_id": app, "payload": "hi"}), "`payload` must be an object"),
            (json!({"bundle_id": app, "payload": {"aps": {"alert": "hi"}}}), "`payload` is an APNs payload (`aps`), which is iOS's"),
            (json!({"bundle_id": app, "payload": {"priority": "high"}}), "`payload` has `priority`"),
            (json!({"bundle_id": app, "payload": {"data": []}}), "`payload.data` must be an object"),
            (json!({"bundle_id": app, "payload": {"data": {"a": {"b": 1}}}}), "`payload.data.a` must be a string, number or boolean"),
            (json!({"bundle_id": app, "payload": {"notification": {"title": 1}}}), "`payload.notification.title` must be a string"),
            (json!({"bundle_id": app, "payload": {"data": {"from": "x"}}}), "`from` is reserved by FCM"),
            (json!({"bundle_id": app, "payload": {}}), "needs `data` or `notification`"),
        ] {
            let err = run(&mut f, "push", p.clone()).expect_err(&p.to_string());
            assert!(err.contains(says), "{p}: {err}");
        }
        assert!(f.adb.calls().is_empty(), "{:?}", f.adb.calls());
    }

    #[test]
    fn notify_broadcasts_the_name_with_typed_extras() {
        let mut f = fixture("notify");
        let extras = json!({"s": "v", "n": null, "b": false, "i": 7, "l": 5_000_000_000_i64, "f": 1.5});
        assert_eq!(
            run(&mut f, "notify", json!({"name": "com.example.PING", "bundle_id": "com.example.app", "extras": extras})),
            Ok(Value::Null)
        );
        assert_eq!(run(&mut f, "notify", json!({"name": "com.example.PING"})), Ok(Value::Null));
        let err = run(&mut f, "notify", json!({"name": "android.intent.action.BOOT_COMPLETED"})).expect_err("protected");
        assert!(err.contains("Permission Denial"), "{err}");
        assert_eq!(
            f.adb.calls(),
            [
                "shell pm list packages com.example.app",
                "shell am broadcast -a 'com.example.PING' -p com.example.app --ez 'b' false --ef 'f' 1.5 --ei 'i' 7 --el 'l' 5000000000 --esn 'n' --es 's' 'v'",
                "shell am broadcast -a 'com.example.PING'",
                "shell am broadcast -a 'android.intent.action.BOOT_COMPLETED'",
            ]
        );
    }

    #[test]
    fn notify_refuses_ios_state_and_bad_extras_before_adb_runs() {
        let mut f = fixture("notifyparams");
        for (p, says) in [
            (json!({}), "missing string parameter `name`"),
            (json!({"name": "a.b", "state": 1}), "`notify` takes `state` for iOS devices only"),
            (json!({"name": "a.b", "extras": [1]}), "`extras` must be an object"),
            (json!({"name": "a.b", "extras": {"x": [1]}}), "extra `x` must be a string, number, boolean or null"),
            (json!({"name": "a.b", "extras": {"x": u64::MAX}}), "extra `x` is past a long's range"),
        ] {
            let err = run(&mut f, "notify", p.clone()).expect_err(&p.to_string());
            assert!(err.contains(says), "{p}: {err}");
        }
        assert!(f.adb.calls().is_empty(), "{:?}", f.adb.calls());
    }

    #[test]
    fn biometric_touches_the_fingerprint_sensor() {
        let mut f = fixture("finger");
        for (p, action, finger) in [
            (json!({"action": "match"}), "match", 1),
            (json!({"action": "match", "finger_id": 3, "face": false}), "match", 3),
            (json!({"action": "nomatch"}), "nomatch", 99),
        ] {
            let r = run(&mut f, "biometric", p).expect(action);
            assert_eq!((&r["action"], &r["finger_id"]), (&json!(action), &json!(finger)));
        }
        for (p, says) in [
            (json!({}), "missing string parameter `action`"),
            (json!({"action": "match", "face": true}), "no face sensor"),
            (json!({"action": "match", "finger_id": 0}), "finger_id must be an integer, at least 1"),
            (json!({"action": "match", "finger_id": "1"}), "`finger_id` must be a whole number"),
            // Enrollment confirms the screen lock first: its PIN is required, checked before adb runs.
            (json!({"action": "enroll"}), "`enroll` on Android needs `pin`"),
            (json!({"action": "enroll", "pin": "12"}), "`pin` must be 4 to 64 digits"),
            (json!({"action": "unenroll"}), "give `pin`"),
            (json!({"action": "unenroll", "pin": "1234", "finger_id": 1}), "takes no `finger_id`"),
            (json!({"action": "wave"}), "unknown action `wave`"),
        ] {
            let err = run(&mut f, "biometric", p.clone()).expect_err(&p.to_string());
            assert!(err.contains(says), "{p}: {err}");
        }
        assert_eq!(
            *f.emulator.console.lock().expect("console"),
            ["finger touch 1", "finger remove", "finger touch 3", "finger remove", "finger touch 99", "finger remove"]
        );
    }

    #[test]
    fn a_match_with_nothing_enrolled_says_so() {
        let none = super::touched("match", 1, Some(0));
        assert_eq!(none["enrolled_count"], json!(0));
        assert!(none["note"].as_str().expect("note").contains("no fingerprint is enrolled"), "{none}");
        assert_eq!(super::touched("match", 2, Some(1)), json!({"action": "match", "finger_id": 2, "enrolled_count": 1}));
        assert_eq!(super::touched("nomatch", 99, Some(0)), json!({"action": "nomatch", "finger_id": 99, "enrolled_count": 0}));
        assert_eq!(super::touched("match", 1, None), json!({"action": "match", "finger_id": 1}), "a count that can't be read");
    }

    #[test]
    fn reset_keychain_is_refused_on_android_with_why() {
        let mut f = fixture("keychain");
        let err = run(&mut f, "reset_keychain", json!({})).expect_err("unsupported");
        assert!(
            err.starts_with("`reset_keychain` isn't available on Android devices (it works on iOS): Android has no device-wide keychain"),
            "{err}"
        );
        assert!(f.adb.calls().is_empty());
    }
}
