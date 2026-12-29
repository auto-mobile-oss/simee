use std::sync::Mutex;

use super::*;

fn target(id: &str) -> Target {
    Target { platform: Platform::Android, id: id.into(), name: id.to_uppercase() }
}

/// Stops a device as its name says: `slow…` never within a test, `bad…` with an error.
#[derive(Default)]
struct Fake {
    asked: Mutex<Vec<Value>>,
}

impl Stopper for Fake {
    fn shut_down(&self, device: &Target, params: &Value) -> Result<Value, String> {
        self.asked.lock().expect("asked").push(params.clone());
        match device.id.as_str() {
            id if id.starts_with("slow") => {
                std::thread::sleep(Duration::from_secs(60));
                Ok(Value::Null)
            }
            id if id.starts_with("bad") => Err("no".into()),
            id if id.starts_with("unsynced") => Ok(json!({"synced": false, "sync_error": "adb is gone"})),
            _ => Ok(Value::Null),
        }
    }

    fn writing(&self, device: &Target) -> bool {
        device.id == "slow-disk"
    }
}

fn states(rows: &[Value]) -> Vec<(&str, &str)> {
    rows.iter().map(|r| (r["udid"].as_str().unwrap_or(""), r["state"].as_str().unwrap_or(""))).collect()
}

#[test]
fn each_device_says_what_became_of_it_and_a_slow_one_holds_nobody_up() {
    let fake = Arc::new(Fake::default());
    let devices = ["slow-disk", "a", "bad", "unsynced", "slow"].map(target).to_vec();
    let mut said = Vec::new();
    let started = Instant::now();
    let rows = stop(&fake, devices, true, Duration::from_secs(2), &mut |r| said.push(r.clone()));
    assert!(started.elapsed() < Duration::from_secs(30), "it didn't wait for the slow ones: {:?}", started.elapsed());
    assert_eq!(
        states(&rows),
        [("slow-disk", "stopping"), ("a", "stopped"), ("bad", "failed"), ("unsynced", "stopped"), ("slow", "stopping")]
    );
    assert_eq!((&rows[0]["writing"], &rows[4]["writing"]), (&json!(true), &json!(false)));
    assert_eq!((&rows[2]["error"], &rows[3]["synced"], &rows[3]["sync_error"]), (&json!("no"), &json!(false), &json!("adb is gone")));
    assert!(rows[1]["ms"].is_u64() && rows[1].get("synced").is_none(), "{}", rows[1]);
    assert_eq!(said.len(), 5, "{said:?}");
    let asked = fake.asked.lock().expect("asked");
    assert!(asked.iter().all(|p| p.get("sync").is_none() && p["platform"] == "android"), "{asked:?}");
}

#[test]
fn no_sync_reaches_the_android_devices_only() {
    let fake = Arc::new(Fake::default());
    let phone = Target { platform: Platform::Ios, ..target("phone") };
    stop(&fake, vec![target("a"), phone], false, Duration::from_secs(30), &mut |_| {});
    let mut asked = fake.asked.lock().expect("asked").clone();
    asked.sort_by_key(|p| p["device"].as_str().map(str::to_owned));
    assert_eq!(asked, [json!({"device": "a", "platform": "android", "sync": false}), json!({"device": "phone", "platform": "ios"})]);
}

#[test]
fn held_devices_and_the_stock_emulators_are_left_and_named_unless_forced() {
    let row = |id: &str, state: &str| json!({"udid": id, "name": id, "platform": "android", "state": state, "runner": "simee"});
    let with = |mut r: Value, key: &str, v: Value| {
        r[key] = v;
        r
    };
    let rows = [
        row("free", "Booted"),
        row("off", "Shutdown"),
        row("leased", "Booted"),
        row("in-session", "Booted"),
        with(row("stock", "Booted"), "runner", json!("stock")),
        with(row("cable", "Booted"), "physical", json!(true)),
        with(row("hosted", "Booted"), "remote", json!(true)),
        json!({"udid": "ABCD", "name": "iPhone", "platform": "ios", "state": "Booting"}),
    ];
    let held = Held::of(&[("leased", "ci-7"), ("in-session", "session:s1")]);
    let sessions = [("in-session".to_owned(), "s1".to_owned())];
    let got = |held: &Held, force| -> Vec<(String, Option<String>)> {
        sort(&rows, held, &sessions, force).into_iter().map(|(t, why)| (t.id, why)).collect()
    };
    let left = |id: &str, why: &str| (id.to_owned(), Some(why.to_owned()));
    let goes = |id: &str| (id.to_owned(), None);
    assert_eq!(
        got(&held, false),
        [
            goes("free"),
            left("leased", "leased by ci-7"),
            left("in-session", "session s1 has it"),
            left("stock", "the stock emulator runs it"),
            goes("ABCD")
        ]
    );
    assert_eq!(got(&held, true), ["free", "leased", "in-session", "stock", "ABCD"].map(goes));
    // Nobody can say who holds what: nothing is taken for free.
    assert_eq!(got(&Held::unreadable(), false)[0], left("free", "who holds it can't be read"));
}

#[test]
fn the_time_limit_leaves_room_for_every_device_to_be_told() {
    assert_eq!(within(&json!({})), Ok(Duration::from_secs(90)));
    assert_eq!(within(&json!({"within_s": 10})), Ok(Duration::from_secs(10)));
    for bad in [json!(9), json!(3601), json!(1.5), json!("90")] {
        assert!(within(&json!({"within_s": bad})).expect_err("refused").contains("from 10 to 3600"), "{bad}");
    }
}

/// An SDK with one system image under `root`, and these AVDs.
#[cfg(unix)]
fn avds(root: &std::path::Path, names: &[&str]) -> sim_android::Android {
    let image = root.join("sdk/system-images/android-36/google_apis/x86_64");
    std::fs::create_dir_all(&image).expect("image dir");
    std::fs::write(image.join("system.img"), b"s").expect("system.img");
    std::fs::write(image.join("source.properties"), "AndroidVersion.ApiLevel=36\nSystemImage.TagId=google_apis\n").expect("props");
    let mut android = sim_android::Android::new(emu_avd::Env { sdk_root: Some(root.join("sdk")), avd_home: root.join("avd") });
    android.running_dir = Some(root.join("running"));
    for name in names {
        android.create(name, "system-images;android-36;google_apis;x86_64", None).expect("create");
    }
    android
}

/// Unix: the fake emulators' processes and adb are shell scripts.
#[cfg(unix)]
#[test]
fn every_booted_device_is_down_after_it_and_a_leased_one_is_not() {
    use sim_android::testing::{fake_adb, fake_exiting_emulator};
    let root = sim_core::scratch::Scratch::short("sa-all");
    let names = ["all-one", "all-two", "all-leased", "all-off"];
    let android = avds(&root, &names);
    let adb = fake_adb(&android);
    let _running = ["all-one", "all-two", "all-leased"].map(|n| fake_exiting_emulator(&android, n));
    crate::lease::act_in_test("acquire", "all-leased", "ci-7");
    let mut s = Session::with_android(android);
    let all = |s: &mut Session, force: bool| {
        crate::methods::call(s, "shutdown_all", &json!({"platform": "android", "force": force})).expect("shutdown_all")
    };
    let state = |r: &Value, id: &str| {
        r["devices"].as_array().into_iter().flatten().find(|d| d["udid"] == id).map(|d| d["state"].as_str().unwrap_or("").to_owned())
    };
    let first = all(&mut s, false);
    let got = names.map(|n| state(&first, n));
    crate::lease::act_in_test("release", "all-leased", "ci-7");
    assert_eq!(got.each_ref().map(Option::as_deref), [Some("stopped"), Some("stopped"), Some("left"), None], "{first}");
    assert_eq!((&first["stopped"], &first["left"], &first["ok"]), (&json!(2), &json!(1), &json!(true)), "{first}");
    assert_eq!(adb.calls().iter().filter(|c| *c == "shell sync").count(), 2, "{:?}", adb.calls());
    let second = all(&mut s, false);
    assert_eq!((&second["stopped"], state(&second, "all-one")), (&json!(1), None), "{second}");
    assert_eq!(all(&mut s, true)["devices"], json!([]));
}

/// `devices` answers that a set nothing has made has no devices (#6025); "nothing to stop" would be a
/// guess when the set is mistyped or its volume isn't mounted.
#[cfg(target_os = "macos")]
#[test]
fn a_device_set_that_is_not_there_is_refused() {
    let scratch = sim_core::scratch::Scratch::new("simee-shutdown-all-set");
    let set = scratch.join("typo");
    let refused = |env: Option<String>, p: Value| {
        let mut s = Session { fake_env_set: Some(env), fake_running: Some(Vec::new()), ..Session::default() };
        let err = call(&mut s, &p).expect_err("refused");
        assert!(err.contains("typo doesn't exist"), "{p}: {err}");
    };
    refused(Some(set.display().to_string()), json!({}));
    refused(None, json!({"platform": "ios", "set": set}));
    assert!(!set.exists());
}

/// A new namespace has no iOS device set: that is nothing to stop, and its Android devices are stopped
/// without a platform being named. Another set that isn't there is still refused, and stops nothing.
#[cfg(target_os = "macos")]
#[test]
fn a_namespace_without_a_device_set_has_its_android_devices_stopped() {
    use sim_android::testing::{fake_adb, fake_exiting_emulator};
    let root = sim_core::scratch::Scratch::short("sa-own");
    let android = avds(&root, &["own-one"]);
    let _adb = fake_adb(&android);
    let _running = fake_exiting_emulator(&android, "own-one");
    let state = root.join("state");
    let own = sim_core::namespace::device_set(&state).path.display().to_string();
    let mut s = Session { fake_env_set: Some(Some(own.clone())), fake_state_dir: Some(state.clone()), ..Session::with_android(android) };
    let typo = root.join("typo");
    let err = call(&mut s, &json!({"set": typo})).expect_err("named, and not there");
    assert!(err.contains("typo doesn't exist"), "{err}");
    // As the CLI sends it.
    let r = call(&mut s, &json!({"set": own})).expect("shutdown_all");
    assert_eq!(states(r["devices"].as_array().expect("devices")), [("own-one", "stopped")], "{r}");
    let r = call(&mut s, &json!({})).expect("nothing left");
    assert_eq!((&r["devices"], &r["ok"]), (&json!([]), &json!(true)));
    assert!(!state.join("ios-set.noindex").exists() && !typo.exists());
}
