//! `simee-api-engine`'s `android_notify::tests`: they call through the table (#2633).

mod of_source {
    #![allow(unused_imports)]
    pub(super) use crate::params::{need_str, opt_bool, str_param};
    pub(super) use serde_json::{Map, Value, json};
    pub(super) use sim_android::notify::{Extra, FcmMessage, NOMATCH_FINGER};
    pub(super) use sim_android::{Android, Device};
    pub(super) use sim_api_engine::android_notify::*;
}
use of_source::*;

use serde_json::json;
use sim_android::testing::{FakeAdb, FakeEmulator, fake_adb, fake_emulator};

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
    let none = sim_api_engine::android_notify::touched("match", 1, Some(0));
    assert_eq!(none["enrolled_count"], json!(0));
    assert!(none["note"].as_str().expect("note").contains("no fingerprint is enrolled"), "{none}");
    assert_eq!(
        sim_api_engine::android_notify::touched("match", 2, Some(1)),
        json!({"action": "match", "finger_id": 2, "enrolled_count": 1})
    );
    assert_eq!(
        sim_api_engine::android_notify::touched("nomatch", 99, Some(0)),
        json!({"action": "nomatch", "finger_id": 99, "enrolled_count": 0})
    );
    assert_eq!(
        sim_api_engine::android_notify::touched("match", 1, None),
        json!({"action": "match", "finger_id": 1}),
        "a count that can't be read"
    );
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
