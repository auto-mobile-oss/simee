//! `simee-api-engine`'s `android_state::tests`: they call through the table (#2633).

mod of_source {
    #![allow(unused_imports)]
    pub(super) use crate::params::{need_bool, opt_bool, str_param};
    pub(super) use serde_json::{Value, json};
    pub(super) use sim_android::state::{DemoStatusBar, Radio};
    pub(super) use sim_android::{Android, Device};
    pub(super) use sim_api_engine::android_state::*;
    pub(super) use sim_core::debug;
    pub(super) use sim_guest::input_check;
}

use serde_json::{Value, json};
use sim_android::state::{DemoStatusBar, Radio};
use sim_android::testing::{FakeAdb, FakeEmulator, fake_adb, fake_emulator};

use crate::session::Session;
use crate::table::call;
use sim_api_engine::android_state::demo_status_bar;

const NAMES: [&str; 6] = sim_api_engine::android_state::METHODS;

/// A session over AVD `phone` on an API 36 image, running (with the fake adb) unless
/// `running` is false. Keep the emulator: it answers the console for as long as it lives.
fn session(tag: &str, running: bool) -> (Session, sim_core::scratch::Scratch, FakeAdb, Option<FakeEmulator>) {
    // The erase test forgets a reset baseline: keep it away from the user's real state dir.
    crate::isolate_for_tests();
    let root = sim_core::scratch::Scratch::short(&format!("sa-state-{tag}"));
    let image = root.join("sdk/system-images/android-36/google_apis/arm64-v8a");
    std::fs::create_dir_all(&image).expect("image dir");
    std::fs::write(image.join("system.img"), b"s").expect("system.img");
    std::fs::write(image.join("source.properties"), "AndroidVersion.ApiLevel=36\nSystemImage.TagId=google_apis\n").expect("props");
    let mut android = sim_android::Android::new(emu_avd::Env { sdk_root: Some(root.join("sdk")), avd_home: root.join("avd") });
    android.running_dir = Some(root.join("running"));
    android.create("phone", "system-images;android-36;google_apis;arm64-v8a", None).expect("create");
    let adb = fake_adb(&android);
    let emulator = running.then(|| fake_emulator(&android, "phone"));
    (Session::with_android(android), root, adb, emulator)
}

fn run(s: &mut Session, method: &str, p: Value) -> Result<Value, String> {
    let mut p = p;
    p["device"] = json!("phone");
    p["platform"] = json!("android");
    call(s, method, &p)
}

fn shells(adb: &FakeAdb) -> Vec<String> {
    adb.calls().into_iter().map(|c| c.strip_prefix("shell ").map_or(c.clone(), str::to_owned)).collect()
}

#[test]
fn help_lists_both_platforms_for_the_state_methods() {
    let help = call(&mut Session::default(), "help", &json!({"full": true})).expect("help");
    let platforms =
        |method: &str| help.as_array().and_then(|a| a.iter().find(|x| x["method"] == method)).expect(method)["platforms"].clone();
    for method in NAMES {
        assert_eq!(platforms(method), json!(["android", "ios"]), "{method}");
    }
    // The hardware keyboard's layout (#1244): iOS's, and the error says why.
    assert_eq!(platforms("keyboard_layout"), json!(["ios"]));
    let (mut s2, root2, _adb2, _emulator2) = session("kbdlayout", true);
    let e = run(&mut s2, "keyboard_layout", json!({"layout": "German"})).expect_err("ios only");
    assert!(e.starts_with("`keyboard_layout` isn't available on Android devices (it works on iOS): a physical keyboard's"), "{e}");
    std::fs::remove_dir_all(root2).ok();
    // Not settable from the host on Android: it stays iOS's, and its help says why.
    assert_eq!(platforms("keyboard_language"), json!(["ios"]));
    let (mut s, root, _adb, _emulator) = session("kbdlang", true);
    assert_eq!(
        run(&mut s, "keyboard_language", json!({"language": "fr_FR"})),
        Err("`keyboard_language` isn't available on Android devices (it works on iOS)".into())
    );
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn the_ios_status_bar_maps_onto_demo_mode() {
    let bar = demo_status_bar(&json!({
        "time": "9:41", "data_network": "lte-a", "wifi_mode": "active", "wifi_bars": 2,
        "cellular_mode": "active", "cellular_bars": 4, "battery_state": "discharging", "battery_level": 42,
    }));
    assert_eq!(
        bar,
        Ok(DemoStatusBar {
            clock: Some("0941".into()),
            wifi: Some(Radio::Up(3)),
            mobile: Some(Radio::Up(4)),
            datatype: Some("lte+"),
            battery: Some((42, false)),
            hide_notifications: None,
        })
    );
    let quiet = demo_status_bar(&json!({"hide_notifications": true})).expect("quiet");
    assert_eq!(quiet.commands().last().map(|c| c.ends_with(" notifications -e visible false")), Some(true));
    assert!(demo_status_bar(&json!({"hide_notifications": "yes"})).is_err());
    // iOS's defaults: 3 bars (Wi-Fi's full 3 is Android's 4), battery 100.
    let defaults = demo_status_bar(&json!({"wifi_mode": "active", "cellular_mode": "searching", "battery_state": "charged"}));
    assert_eq!(
        defaults,
        Ok(DemoStatusBar { wifi: Some(Radio::Up(4)), mobile: Some(Radio::Down), battery: Some((100, true)), ..Default::default() })
    );
    let off = demo_status_bar(&json!({"wifi_mode": "not-supported", "cellular_mode": "failed", "battery_state": "charging"}));
    assert_eq!(
        off,
        Ok(DemoStatusBar { wifi: Some(Radio::Hidden), mobile: Some(Radio::Down), battery: Some((100, true)), ..Default::default() })
    );
    for (network, datatype) in [
        ("hide", "none"),
        ("3g", "3g"),
        ("4g", "4g"),
        ("lte", "lte"),
        ("lte+", "lte+"),
        ("5g", "5g"),
        ("5g+", "5g+"),
        ("5g-uwb", "5g+"),
        ("5g-uc", "5g+"),
    ] {
        assert_eq!(demo_status_bar(&json!({"data_network": network})).map(|b| b.datatype), Ok(Some(datatype)), "{network}");
    }
    // Wi-Fi as the data network shows Wi-Fi, unless wifi_mode says otherwise.
    let wifi = demo_status_bar(&json!({"data_network": "wifi"})).expect("wifi");
    assert_eq!((wifi.wifi, wifi.datatype), (Some(Radio::Up(4)), None));
    assert!(demo_status_bar(&json!({"wifi_mode": "notSupported"})).is_ok(), "simctl's spelling");
    let hidden = demo_status_bar(&json!({"data_network": "wifi", "wifi_mode": "not-supported"})).expect("hidden");
    assert_eq!(hidden.wifi, Some(Radio::Hidden));
    // Bars and a level past iOS's range are refused, not clamped (#4191).
    let e = demo_status_bar(&json!({"wifi_mode": "active", "wifi_bars": 9})).expect_err("bars");
    assert!(e.contains("`wifi_bars` must be a whole number from 0 to 3"), "{e}");
    let e = demo_status_bar(&json!({"battery_state": "charged", "battery_level": 150})).expect_err("level");
    assert!(e.contains("`battery_level` must be a whole number from 0 to 100"), "{e}");
    // Bars without their mode are ignored, as on iOS.
    assert_eq!(demo_status_bar(&json!({"wifi_bars": 1, "cellular_bars": 1})), Ok(DemoStatusBar::default()));
}

#[test]
fn what_demo_mode_cant_show_is_refused() {
    assert_eq!(demo_status_bar(&json!({"wifi_mode": "on"})), Err("unknown wifi_mode `on`".into()));
    assert_eq!(demo_status_bar(&json!({"data_network": "6g"})), Err("unknown data_network `6g`".into()));
    assert_eq!(demo_status_bar(&json!({"battery_state": "full"})), Err("unknown battery_state `full`".into()));
    let op = demo_status_bar(&json!({"cellular_mode": "active", "operator": "Carrier"})).expect_err("operator");
    assert_eq!(op, "`status_bar` takes `operator` for iOS devices only (Android's demo-mode status bar shows no carrier name)");
    assert_eq!(demo_status_bar(&json!({"operator": ""})), Ok(DemoStatusBar::default()), "an empty one asks for nothing");
    let time = demo_status_bar(&json!({"time": "Tuesday"})).expect_err("no time of day");
    assert_eq!(time, "Android's demo-mode clock takes a time of day (HH:MM, or an ISO 8601 date and time), not `Tuesday`");
}

#[test]
fn the_state_methods_answer_as_on_ios() {
    let (mut s, root, adb, _emulator) = session("shapes", true);
    let bar = json!({"time": "09:41", "battery_state": "charged", "battery_level": 100});
    assert_eq!(run(&mut s, "status_bar", bar), Ok(Value::Null));
    assert_eq!(run(&mut s, "clear_status_bar", json!({})), Ok(Value::Null));
    // Each answer is what the method's published output schema accepts.
    for (method, on) in [("increase_contrast", true), ("hardware_keyboard", false)] {
        let answer = run(&mut s, method, json!({"on": on}));
        assert_eq!(answer, Ok(json!({"on": on, "backend_used": "stock"})), "{method}");
        let schema = crate::output_schema(method).expect("schema");
        assert!(crate::outputs::conforms(&schema, &answer.expect("answer")), "{method}: {schema}");
    }
    assert_eq!(run(&mut s, "memory_warning", json!({})), Ok(Value::Null));
    assert_eq!(run(&mut s, "memory_warning", json!({"bundle_id": "com.example.app"})), Ok(Value::Null));
    let demo = "am broadcast -a com.android.systemui.demo -e command";
    assert_eq!(
        shells(&adb),
        [
            format!(
                "settings put global sysui_demo_allowed 1 && {demo} enter && {demo} clock -e hhmm 0941 && {demo} battery -e level 100 -e plugged true"
            ),
            format!("{demo} exit"),
            // An API 36 guest has the color contrast too.
            "settings put secure high_text_contrast_enabled 1 && settings put secure contrast_level 1.0".into(),
            "settings put secure show_ime_with_hard_keyboard 1".into(),
            "dumpsys activity activities | grep -E 'topResumedActivity=|mResumedActivity:' || true".into(),
            "am send-trim-memory com.example.app RUNNING_CRITICAL".into(),
            "am send-trim-memory com.example.app RUNNING_CRITICAL".into(),
        ]
    );
    std::fs::remove_dir_all(root).ok();
}

/// #4751: a read answers whether demo mode is on, sets nothing, and goes with no value.
#[test]
fn a_status_bar_read_says_whether_demo_mode_is_on() {
    let (mut s, root, adb, _emulator) = session("barread", true);
    for on in [true, false] {
        adb.demo_mode(on);
        let answer = run(&mut s, "status_bar", json!({"read": true})).expect("read");
        assert_eq!(answer, json!({"overridden": on, "overrides": null}));
        assert!(crate::outputs::conforms(&crate::output_schema("status_bar").expect("schema"), &answer));
    }
    assert!(shells(&adb).iter().all(|c| c.starts_with("dumpsys ")), "{:?}", shells(&adb));
    let both = run(&mut s, "status_bar", json!({"read": true, "time": "09:41"})).expect_err("both");
    assert!(both.contains("leave out `time`"), "{both}");
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn parameters_are_read_before_adb_runs() {
    let (mut s, root, adb, _emulator) = session("params", true);
    for method in ["increase_contrast", "hardware_keyboard"] {
        assert_eq!(run(&mut s, method, json!({})), Err("missing boolean parameter `on`".into()), "{method}");
    }
    assert!(run(&mut s, "status_bar", json!({"time": "late"})).is_err());
    let bad = run(&mut s, "memory_warning", json!({"bundle_id": "com.example;reboot"})).expect_err("not a package");
    assert!(bad.contains("isn't a package name"), "{bad}");
    assert_eq!(adb.calls(), Vec::<String>::new(), "none reached adb");
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn erase_refuses_a_running_device_and_erases_a_shut_down_one() {
    let (mut s, root, _adb, emulator) = session("erase", true);
    let disks = emu_avd::state_dir(&root.join("avd/phone.avd"));
    std::fs::create_dir_all(&disks).expect("simee");
    std::fs::write(disks.join("userdata.img"), b"used").expect("userdata");
    let err = run(&mut s, "erase", json!({})).expect_err("running");
    assert!(err.ends_with("shut it down before erasing it"), "{err}");
    assert!(disks.join("userdata.img").exists(), "kept while it runs");
    drop(emulator);
    std::fs::remove_dir_all(root.join("running")).expect("no longer advertised");
    assert_eq!(run(&mut s, "erase", json!({})), Ok(Value::Null));
    assert!(!disks.join("userdata.img").exists(), "its user data is gone");
    assert!(root.join("avd/phone.avd/config.ini").is_file(), "the AVD stays");
    std::fs::remove_dir_all(root).ok();
}
