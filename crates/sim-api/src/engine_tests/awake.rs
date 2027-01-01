//! `simee-api-engine`'s `awake::tests`: they call through the table (#2633).

mod of_source {
    #![allow(unused_imports)]
    pub(super) use crate::params::{opt_bool, str_param};
    pub(super) use crate::session::Session;
    pub(super) use serde_json::{Value, json};
    pub(super) use sim_api_engine::awake::*;
    pub(super) use sim_core::platform::Platform;
    pub(super) use sim_guest::awake::{Ended, Ledger, Setting};
    pub(super) use std::collections::BTreeMap;
    pub(super) use std::sync::atomic::{AtomicBool, Ordering};
    pub(super) use std::sync::{Mutex, MutexGuard};
    pub(super) use std::time::Duration;
}
use of_source::*;

#[test]
fn appearance_takes_mode_or_follow_host_but_not_both() {
    let mut s = Session::default();
    let both = appearance(&mut s, Platform::Android, "x", "x", None, &json!({"mode": "dark", "follow_host": true}));
    assert_eq!(both.expect_err("both"), "`mode` and `follow_host` are alternatives: give one");
}

#[cfg(not(target_os = "macos"))]
#[test]
fn follow_host_is_unsupported_off_macos() {
    assert!(host_appearance().expect_err("unsupported").contains("macOS only"));
}

#[cfg(target_os = "macos")]
#[test]
fn the_host_appearance_reads_on_macos() {
    assert!(matches!(host_appearance(), Ok("light" | "dark")));
}

/// A lease ended by its ttl, then a new holder's `appearance` before the maintainer's tick:
/// the old lease's mode is put back first, so the tick undoes nothing, and the new holder's
/// release puts back what the device had.
#[cfg(unix)]
#[test]
fn a_new_lease_keeps_its_appearance_over_an_ended_leases_restore() {
    crate::table::register_table();
    use sim_android::testing::{fake_adb, fake_emulator};
    let dir = sim_core::scratch::Scratch::short("sa-awake-relet");
    let image = dir.join("sdk/system-images/android-36/google_apis/arm64-v8a");
    std::fs::create_dir_all(&image).expect("image dir");
    std::fs::write(image.join("system.img"), b"s").expect("system.img");
    std::fs::write(image.join("source.properties"), "AndroidVersion.ApiLevel=36\nSystemImage.TagId=google_apis\n").expect("props");
    let mut android = sim_android::Android::new(emu_avd::Env { sdk_root: Some(dir.join("sdk")), avd_home: dir.join("avd") });
    android.running_dir = Some(dir.join("running"));
    android.create("awake-relet", "system-images;android-36;google_apis;arm64-v8a", None).expect("create");
    let _adb = fake_adb(&android);
    let _emulator = fake_emulator(&android, "awake-relet");
    let night = dir.join("sdk/platform-tools/shims/night");
    let backend = android.clone();
    let mut s = Session::with_android(android);
    let key = crate::lease::device_key(&mut s, &json!({"device": "awake-relet", "platform": "android"})).expect("key");
    // Another test's `settle`, or the maintainer's with a session that doesn't know this
    // device, would end a's lease first and drop its prior.
    OWNED.lock().expect("owned").insert(key.clone(), std::thread::current().id());
    let mut run = |method: &str, p: Value| {
        let mut p = p;
        p["device"] = json!("awake-relet");
        p["platform"] = json!("android");
        crate::table::call(&mut s, method, &p)
    };
    run("device_lease", json!({"action": "acquire", "owner": "a", "ttl_s": 30})).expect("a acquires");
    // No mode and no follow_host reads the mode in force (#4207).
    assert_eq!(run("appearance", json!({"owner": "a"})).expect("read")["mode"], "light");
    run("appearance", json!({"mode": "dark", "owner": "a"})).expect("a's dark");
    assert_eq!(run("appearance", json!({"owner": "a"})).expect("read")["mode"], "dark");
    // Shorten the lease only after a's change is recorded, so a slow runner can't end it first.
    run("device_lease", json!({"action": "renew", "owner": "a", "ttl_s": 0.05})).expect("a renews");
    std::thread::sleep(Duration::from_millis(100));
    run("device_lease", json!({"action": "acquire", "owner": "b"})).expect("b acquires");
    assert_eq!(std::fs::read_to_string(&night).expect("night").trim(), "no", "b's acquire put back a's dark");
    run("appearance", json!({"mode": "dark", "owner": "b"})).expect("b's dark");
    // The maintainer's tick, reaching the same AVDs.
    let mut tick = Session::with_android(backend);
    log_failed(&settle_where(&mut tick, |k| k == key, crate::lease::holder));
    assert_eq!(std::fs::read_to_string(&night).expect("night").trim(), "yes", "b's dark was undone");
    let released = run("device_lease", json!({"action": "release", "owner": "b"})).expect("b releases");
    assert_eq!(released["restored"][0]["restored"], json!(["appearance"]), "{released}");
    assert_eq!(std::fs::read_to_string(&night).expect("night").trim(), "no");
}

/// A restore runs in the device set the change was made in, not the caller's (nor the
/// default), and leaves the caller's set as it was.
#[cfg(target_os = "macos")]
#[test]
fn a_restore_runs_in_the_devices_own_set() {
    let key = "awake-test-set";
    let dir = sim_core::scratch::Scratch::short("sa-awake-set");
    {
        let mut st = state();
        st.ledger.record(key, Setting::Appearance, Some("gone-owner"), "light");
        let set = Some(dir.to_string_lossy().into_owned());
        st.targets.insert(key.into(), Target { platform: Platform::Ios, id: "no-such-udid".into(), set });
    }
    let mut s = Session::default();
    s.ios.use_set(Err("the caller's set, not the device's".into()));
    let rows = settle_where(&mut s, |k| k == key, crate::lease::holder);
    let row = rows.iter().find(|r| r["device"] == key).expect("its row");
    assert!(!row["error"].as_str().unwrap_or_default().contains("the caller's set"), "{row}");
    assert_eq!(s.ios.set(), Err("the caller's set, not the device's".into()));
    state().targets.remove(key);
}

#[test]
fn an_ended_lease_with_an_unknown_device_reports_it_and_drops_the_priors() {
    let key = "awake-test-unknown";
    {
        let mut st = state();
        st.ledger.record(key, Setting::StayOn, Some("gone-owner"), "0");
        st.targets.remove(key);
    }
    let mut s = Session::default();
    let rows = settle_where(&mut s, |k| k == key, crate::lease::holder);
    let row = rows.iter().find(|r| r["device"] == key).expect("its row");
    assert_eq!(row["restored"], json!(["stay_on_while_plugged_in"]));
    assert!(row["error"].as_str().is_some_and(|e| e.contains("platform")), "{row}");
    assert!(!state().ledger.has(key, Setting::StayOn));
}
