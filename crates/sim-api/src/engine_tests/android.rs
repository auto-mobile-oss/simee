//! `simee-api-engine`'s `android::tests`: they call through the table (#2633).

mod of_source {
    #![allow(unused_imports)]
    pub(super) use sim_api_engine::android::*;
    pub(super) use std::thread::sleep;
    pub(super) use std::time::Duration;
    pub(super) use serde_json::{Value, json};
    pub(super) use sim_android::Android;
    pub(super) use sim_core::backend::Requested;
    pub(super) use sim_core::error_detail::app_failure;
    pub(super) use sim_core::fold::StockPosture;
    pub(super) use sim_core::form_factor::Posture;
    pub(super) use sim_core::hid::Direction;
    pub(super) use sim_core::textedit::{self, Extent, TypeMode};
    pub(super) use sim_core::xr::XrCommand;
    pub(super) use crate::ime_typing::ImeTyping;
    pub(super) use crate::params::{
        button, image_result, need_f64, need_str, opt_bool, opt_u64, reading_json, scroll_params, shaped_png_result, shaped_screen_result,
        shot_path_ready, shot_shape, str_param, swipe_samples, swipe_samples_every, tap_samples, touch_sample, vehicle_area, vehicle_value,
    };
}

use std::thread::sleep;
use std::time::Duration;

use serde_json::{Value, json};
use sim_android::testing::{FakeAdb, FakeEmulator, fake_adb, fake_emulator};

use crate::session::Session;
use crate::table::call;

/// The default boot wait: 900 s in software mode, 300 s elsewhere, and a `timeout_s` always wins.
#[test]
fn the_boot_wait_defaults_by_mode_and_an_explicit_timeout_wins() {
    use sim_api_engine::android::{boot_many_options_in, boot_options};
    let wait = |p: Value, software| boot_options(&p, software).expect("options").0;
    assert_eq!(wait(json!({}), true), Duration::from_secs(900));
    assert_eq!(wait(json!({}), false), Duration::from_secs(300));
    assert_eq!(wait(json!({"timeout_s": 60}), true), Duration::from_secs(60));
    assert_eq!(wait(json!({"timeout_s": 2000}), false), Duration::from_secs(2000));
    let many = |p: Value, software| boot_many_options_in(&p, &emu_avd::STOCK_PORTS, software).expect("options").0;
    assert_eq!((many(json!({}), true), many(json!({}), false)), (Duration::from_secs(900), Duration::from_secs(300)));
    assert_eq!(many(json!({"timeout_s": 10}), true), Duration::from_secs(10));
}

/// `balloon` and `balloon_mib` on `boot`/`boot_many` (#2719): off by default, a target
/// implies the balloon, and contradictions or bad numbers are refused before anything starts.
#[test]
fn the_balloon_is_off_by_default_and_a_target_implies_it() {
    use sim_api_engine::android::{Balloon, balloon_options};
    assert_eq!(balloon_options(&json!({})), Ok(Balloon::default()));
    assert_eq!(balloon_options(&json!({})).expect("off").flags(), &[] as &[&str]);
    let on = balloon_options(&json!({"balloon": true})).expect("on");
    assert_eq!((on, on.flags()), (Balloon { on: true, target_mib: None }, &[sim_android::BALLOON_FLAG][..]));
    assert_eq!(balloon_options(&json!({"balloon_mib": 1024})), Ok(Balloon { on: true, target_mib: Some(1024) }));
    assert_eq!(balloon_options(&json!({"balloon": true, "balloon_mib": 0})), Ok(Balloon { on: true, target_mib: Some(0) }));
    assert_eq!(balloon_options(&json!({"balloon": null, "balloon_mib": null})), Ok(Balloon::default()));
    let e = balloon_options(&json!({"balloon": false, "balloon_mib": 512})).expect_err("contradiction");
    assert!(e.contains("balloon true"), "{e}");
    for bad in [json!(-1), json!(1.5), json!("1G")] {
        assert!(balloon_options(&json!({"balloon_mib": bad})).expect_err("bad").contains("whole number of MiB"));
    }
    assert!(balloon_options(&json!({"balloon_mib": u64::MAX})).expect_err("too big").contains("balloon_mib"));
    assert!(balloon_options(&json!({"balloon": "yes"})).is_err());
}

/// The holds `tap` and `button` use without `hold_ms` (#3015), and that `hold_ms` still wins.
#[test]
fn tap_and_button_hold_their_defaults_and_hold_ms_overrides_them() {
    assert_eq!((sim_api_engine::android::TAP_HOLD, sim_api_engine::android::BUTTON_HOLD), (Duration::from_millis(8), Duration::from_millis(8)));
    let tap_hold = |p: Value| {
        let samples = crate::params::tap_samples(&p, sim_api_engine::android::TAP_HOLD).expect("tap samples");
        (samples.len(), samples[1].delay)
    };
    assert_eq!(tap_hold(json!({"x": 5, "y": 6})), (2, sim_api_engine::android::TAP_HOLD), "no hold_ms: the default");
    assert_eq!(tap_hold(json!({"x": 5, "y": 6, "hold_ms": 600})), (2, Duration::from_millis(600)), "hold_ms wins");
    assert_eq!(tap_hold(json!({"x": 5, "y": 6, "hold_ms": 0})), (2, Duration::ZERO), "an explicit 0 is not the default");
    let button_hold = |p: Value| crate::params::button(&p, sim_api_engine::android::BUTTON_HOLD).expect("button").1;
    assert_eq!(button_hold(json!({"button": "back"})), sim_api_engine::android::BUTTON_HOLD, "no hold_ms: the default");
    assert_eq!(button_hold(json!({"button": "back", "hold_ms": 500})), Duration::from_millis(500), "hold_ms wins");
}

/// A boot_many caller as the spare phase sees it: the steps it was told, and a cancel that
/// comes once `cancel_after` steps were told.
struct Caller {
    steps: std::sync::Mutex<Vec<(String, String)>>,
    cancel_after: usize,
}

impl crate::progress::BootHook for Caller {
    fn start(&self, _: usize) -> Result<(), String> {
        Ok(())
    }
    fn launching(&self, _: usize) -> Result<(), String> {
        Ok(())
    }
    fn finished(&self, _: usize, _: &Value) {}
    fn step(&self, phase: &str, message: String) {
        self.steps.lock().expect("steps").push((phase.to_owned(), message));
    }
    fn canceled(&self) -> bool {
        self.steps.lock().expect("steps").len() >= self.cancel_after
    }
}

fn booted_spares() -> Vec<Value> {
    vec![json!({"device": "a", "boot_s": 4.0}), json!({"device": "b", "boot_s": 4.1}), json!({"device": "c", "boot_s": 4.2})]
}

#[test]
fn the_spare_phase_tells_each_settle_and_park_to_the_caller() {
    // #2717 review: boot_many's settle and park of spares told the caller nothing.
    let caller = Caller { steps: Default::default(), cancel_after: usize::MAX };
    let mut devices = booted_spares();
    let mut parked = Vec::new();
    let n = sim_api_engine::android::settle_and_park_spares(
        &mut devices,
        2,
        &caller,
        |_| Ok(json!({"settle_s": 9.0})),
        |u| {
            parked.push(u.to_owned());
            Ok(json!({"frozen": true}))
        },
    );
    assert_eq!((n, parked), (2, vec!["b".to_owned(), "c".to_owned()]));
    let steps = caller.steps.into_inner().expect("steps");
    let phases: Vec<&str> = steps.iter().map(|s| s.0.as_str()).collect();
    assert_eq!(phases, ["settling", "settling", "settling", "parking", "parking", "parking"], "{steps:?}");
    assert_eq!(steps[0].1, "settling 2 spares before parking them");
    assert!(steps[1..3].iter().all(|s| s.1.ends_with("settled in 9.0 s")), "{steps:?}");
    assert_eq!(steps[3].1, "parking 2 settled spares");
    assert_eq!((steps[4].1.as_str(), steps[5].1.as_str()), ("b parked", "c parked"));
}

#[test]
fn a_canceled_spare_phase_parks_nothing() {
    // #2717 review: a cancel while the spares settled still parked them after the caller left.
    for cancel_after in [0, 1, 3] {
        let caller = Caller { steps: Default::default(), cancel_after };
        let mut devices = booted_spares();
        let settled = std::sync::Mutex::new(0);
        let n = sim_api_engine::android::settle_and_park_spares(
            &mut devices,
            2,
            &caller,
            |_| {
                *settled.lock().expect("settled") += 1;
                Ok(json!({"settle_s": 9.0}))
            },
            |u| panic!("{u} parked after a cancel"),
        );
        assert_eq!(n, 0);
        for d in &devices[1..] {
            assert!(d["park_error"].as_str().is_some_and(|e| e.contains("canceled")), "{cancel_after}: {d}");
        }
        if cancel_after == 0 {
            assert_eq!(*settled.lock().expect("settled"), 0, "canceled before: nothing settles");
        }
        assert!(devices[0].get("park_error").is_none(), "not a spare");
    }
}

#[test]
fn boot_many_settles_the_spares_that_booted_before_parking_them() {
    let mut results = vec![
        json!({"device": "a", "boot_s": 4.0}),
        json!({"device": "b", "boot_s": 4.1}),
        json!({"device": "c", "error": "boot failed"}),
        json!({"device": "d", "boot_s": 4.2}),
    ];
    let asked = std::sync::Mutex::new(Vec::new());
    // The last three are spares: `c` never booted, so only `b` and `d` are settled.
    sim_api_engine::android::settle_spares(&mut results, 3, |u| {
        asked.lock().expect("asked").push(u.to_owned());
        if u == "d" { Err("device did not settle within 120s".into()) } else { Ok(json!({"settle_s": 12.5, "cpu_s": 3.0})) }
    });
    let mut asked = asked.into_inner().expect("asked");
    asked.sort();
    assert_eq!(asked, ["b", "d"]);
    assert!(results[0].get("settled").is_none(), "not a spare: left as booted");
    assert_eq!((&results[1]["settled"], &results[1]["settle_s"]), (&json!(true), &json!(12.5)));
    assert!(results[2].get("settled").is_none() && results[2]["error"] == "boot failed");
    assert_eq!(results[3]["settled"], false);
    assert_eq!(results[3]["settle_error"], "device did not settle within 120s");
    // The shared park step then parks only the settled spare.
    let mut parked = Vec::new();
    let n = crate::park::park_spares(&mut results, 3, |u| {
        parked.push(u.to_owned());
        Ok(json!({"frozen": true}))
    });
    assert_eq!((n, parked), (1, vec!["b".to_owned()]));
    assert_eq!(results[3]["park_error"], "not settled, so not parked");
}

#[test]
fn boot_many_starts_at_the_first_port_of_the_range_it_is_given() {
    let first = |p: Value, r: std::ops::RangeInclusive<u16>| sim_api_engine::android::boot_many_options_in(&p, &r, false).map(|o| o.1);
    assert_eq!(first(json!({}), emu_avd::STOCK_PORTS), Ok(5554));
    assert_eq!(first(json!({}), 5700..=5798), Ok(5700), "a configured range's first port is the default");
    assert_eq!(first(json!({"first_port": 5710}), 5700..=5798), Ok(5710));
    assert_eq!(
        first(json!({"first_port": 5554}), 5700..=5798),
        Err("first_port must be a console port from 5700 to 5798".to_string()),
        "the stock range doesn't apply once another is configured"
    );
}

/// A session over a running AVD `phone` whose adb is the fake. Keep the returned emulator:
/// it answers the console for as long as it lives.
fn session(tag: &str) -> (Session, sim_core::scratch::Scratch, FakeAdb, FakeEmulator) {
    session_with(tag, |_, _| {})
}

/// [`session`] with `setup` given the backend and the fake adb before the session takes them.
fn session_with(
    tag: &str,
    setup: impl FnOnce(&mut sim_android::Android, &FakeAdb),
) -> (Session, sim_core::scratch::Scratch, FakeAdb, FakeEmulator) {
    session_on("phone", tag, setup)
}

/// [`session_with`] on an AVD named `avd`: a test that holds a lease or what a lease's end puts
/// back needs its own, as both are kept by name for the whole process and Bazel runs every test in one.
fn session_on(
    avd: &str,
    tag: &str,
    setup: impl FnOnce(&mut sim_android::Android, &FakeAdb),
) -> (Session, sim_core::scratch::Scratch, FakeAdb, FakeEmulator) {
    let root = sim_core::scratch::Scratch::short(&format!("sa-app-{tag}"));
    let image = root.join("sdk/system-images/android-36/google_apis/x86_64");
    std::fs::create_dir_all(&image).expect("image dir");
    std::fs::write(image.join("system.img"), b"s").expect("system.img");
    std::fs::write(image.join("source.properties"), "AndroidVersion.ApiLevel=36\nSystemImage.TagId=google_apis\n").expect("props");
    let mut android = sim_android::Android::new(emu_avd::Env { sdk_root: Some(root.join("sdk")), avd_home: root.join("avd") });
    android.running_dir = Some(root.join("running"));
    android.create(avd, "system-images;android-36;google_apis;x86_64", None).expect("create");
    let adb = fake_adb(&android);
    let emulator = fake_emulator(&android, avd);
    setup(&mut android, &adb);
    (Session::with_android(android), root, adb, emulator)
}

/// #6025: in a new namespace nothing has made the iOS device set, and its Android devices are still found.
#[cfg(target_os = "macos")]
#[test]
fn an_android_device_is_found_while_the_ios_device_set_is_not_made() {
    let (mut s, root, _adb, _emulator) = session("unmade-set");
    let env = emu_avd::Env { sdk_root: Some(root.join("sdk")), avd_home: root.join("avd") };
    env.set_display_name("phone", "Work phone").expect("renamed");
    let state = root.join("state");
    let own = sim_core::namespace::device_set(&state).path;
    // As a call resolves it: macOS's `/tmp` is a link.
    let named = |set: &std::path::Path| crate::params::device_set_with(&json!({"set": set.to_str()}), None).expect("a set");
    let set = named(&own);
    (s.fake_env_set, s.fake_state_dir) = (Some(set.clone()), Some(state));
    s.ios.use_set(Ok(set));
    let mut resolved = |device: &str| crate::table::resolve(&mut s, &json!({"device": device}));
    for device in ["booted", "Work phone"] {
        assert_eq!(resolved(device), Ok((sim_core::platform::Platform::Android, "phone".to_owned())), "{device}");
    }
    let err = resolved("Another phone").expect_err("no such device");
    assert!(err.contains("doesn't exist"), "{err}");
    assert!(!own.exists());
    // Another set that isn't there was named by somebody: no Android device stands in for its simulators.
    let typo = named(&root.join("typo"));
    s.ios.use_set(Ok(typo.clone()));
    for device in ["booted", "Work phone"] {
        let err = crate::table::resolve(&mut s, &json!({"device": device})).expect_err("a mistyped set");
        assert!(err.contains("typo doesn't exist"), "{device}: {err}");
    }
    // Named by the environment, it is still nobody's own.
    s.fake_env_set = Some(typo);
    let err = crate::table::resolve(&mut s, &json!({"device": "booted"})).expect_err("a mistyped set");
    assert!(err.contains("typo doesn't exist"), "{err}");
}

/// [`session`] with a Wear OS AVD named `watch` beside the `phone`, both booted.
fn wear_session(tag: &str) -> (Session, sim_core::scratch::Scratch, FakeAdb, (FakeEmulator, FakeEmulator)) {
    let (mut s, root, adb, phone) = session_with(tag, |android, _| {
        let image = android.env.sdk_root.clone().expect("sdk").join("system-images/android-34/android-wear/x86_64");
        std::fs::create_dir_all(&image).expect("image dir");
        std::fs::write(image.join("system.img"), b"s").expect("system.img");
        std::fs::write(image.join("source.properties"), "AndroidVersion.ApiLevel=34\nSystemImage.TagId=android-wear\n").expect("props");
        android.create("watch", "system-images;android-34;android-wear;x86_64", None).expect("watch");
    });
    let watch = fake_emulator(s.android.backend(), "watch");
    (s, root, adb, (phone, watch))
}

/// [`session`] whose device has simee's settings agent running: a [`FakeSettingsAgent`] that
/// adb's next forward reaches, and a dex this host would push.
fn agent_session(tag: &str) -> (Session, sim_core::scratch::Scratch, FakeAdb, FakeEmulator, sim_android::testing::FakeSettingsAgent) {
    agent_session_on("phone", tag)
}

/// [`agent_session`] on an AVD named `avd` ([`session_on`]).
fn agent_session_on(
    avd: &str,
    tag: &str,
) -> (Session, sim_core::scratch::Scratch, FakeAdb, FakeEmulator, sim_android::testing::FakeSettingsAgent) {
    let agent = sim_android::testing::FakeSettingsAgent::start();
    let (s, root, adb, emulator) = session_on(avd, tag, |android, adb| {
        adb.forward_to(agent.port);
        let dex = android.env.avd_home.with_file_name("simee-settings.dex");
        std::fs::write(&dex, b"dex").expect("dex");
        android.settings_agent_dex = Some(dex);
    });
    (s, root, adb, emulator, agent)
}

fn run(s: &mut Session, method: &str, p: Value) -> Result<Value, String> {
    run_on("phone", s, method, p)
}

fn run_on(avd: &str, s: &mut Session, method: &str, p: Value) -> Result<Value, String> {
    let mut p = p;
    p["device"] = json!(avd);
    p["platform"] = json!("android");
    call(s, method, &p)
}

/// An image this host can't boot: x86_64 on Apple silicon and arm64 Linux, arm64 elsewhere.
fn foreign_abi() -> &'static str {
    if cfg!(target_arch = "aarch64") { "x86_64" } else { "arm64-v8a" }
}

/// Whether this host runs some Android image, so a refusal names the `emu -provision` that
/// fetches one: Apple silicon and arm64 Linux (arm64 guests), x86_64 Linux (x86_64 guests). An
/// Intel Mac runs none, so its refusal has no fix to name (#4312).
fn host_runs_an_image() -> bool {
    cfg!(any(
        all(any(target_os = "macos", target_os = "linux"), target_arch = "aarch64"),
        all(target_os = "linux", target_arch = "x86_64")
    ))
}

/// `err` refuses the foreign image, and names the fix where this host has one.
fn refuses(err: &str, what: &str, fix: &str) -> bool {
    err.contains(what) && (!host_runs_an_image() || err.contains(fix))
}

#[test]
fn create_and_boot_refuse_an_image_this_host_cant_run_before_starting_emu() {
    let root = sim_core::scratch::Scratch::short("sa-foreign");
    let abi = foreign_abi();
    let image = root.join(format!("sdk/system-images/android-36/google_apis/{abi}"));
    std::fs::create_dir_all(&image).expect("image dir");
    std::fs::write(image.join("system.img"), b"s").expect("system.img");
    std::fs::write(image.join("source.properties"), "AndroidVersion.ApiLevel=36\nSystemImage.TagId=google_apis\n").expect("props");
    let android = sim_android::Android::new(emu_avd::Env { sdk_root: Some(root.join("sdk")), avd_home: root.join("avd") });
    let mut s = Session::with_android(android.clone());
    s.android.check_guest = true;
    let id = format!("system-images;android-36;google_apis;{abi}");
    let err = call(&mut s, "create", &json!({"platform": "android", "name": "foreign", "system_image": id})).expect_err("refused");
    assert!(refuses(&err, "can't boot on this host", "emu -provision 36 -tag google_apis -abi"), "{err}");
    assert!(android.device("foreign").is_err(), "nothing was created");
    // An AVD that exists anyway (made by another tool) is refused at boot, before emu starts.
    android.create("foreign", &id, None).expect("made directly");
    let err = call(&mut s, "boot", &json!({"platform": "android", "device": "foreign"})).expect_err("refused");
    assert!(refuses(&err, "foreign can't boot on this host", "emu -provision 36"), "{err}");
    // `devices` (simee list) marks it unbootable here, with the same reason.
    let listed = call(&mut s, "devices", &json!({"platform": "android"})).expect("devices");
    let why = listed[0]["boot_blocker"].as_str().unwrap_or_default();
    assert!(if host_runs_an_image() { why.contains("emu -provision 36 -tag google_apis -abi") } else { !why.is_empty() }, "{listed}");
    // boot_many refuses it the same way, as that device's error, without launching emu.
    let out = call(&mut s, "boot_many", &json!({"platform": "android", "devices": ["foreign"], "settle": false})).expect("boot_many");
    let err = out["devices"][0]["error"].as_str().unwrap_or_default();
    assert!(refuses(err, "foreign can't boot on this host", "emu -provision 36"), "{out}");
    assert_eq!(out["failed"], 1, "{out}");
}

#[test]
fn boot_hardware_options_become_emu_flags_and_bad_ones_are_refused() {
    let hw = crate::android::boot_hw(
        &json!({"cold": true, "wipe_data": true, "gpu": "swiftshader_indirect", "memory_mb": 3072, "cores": 2}),
    )
    .expect("valid");
    assert_eq!(hw.flags(), ["-no-snapshot", "-wipe-data", "-gpu", "swiftshader_indirect", "-memory", "3072", "-cores", "2"]);
    assert!(crate::android::boot_hw(&json!({"cold": null, "gpu": null})).expect("nulls").is_default());
    for (p, want) in [
        (json!({"gpu": "vulkan"}), "unknown mode"),
        (json!({"gpu": 3}), "gpu must be"),
        (json!({"memory_mb": "2g"}), "memory_mb must be a whole number"),
        (json!({"cores": 0}), "cores"),
        (json!({"cold": "yes"}), "cold"),
    ] {
        assert!(crate::android::boot_hw(&p).expect_err("refused").contains(want), "{p}");
    }
    // iOS is told, not silently given an AVD's options.
    assert!(
        crate::android::reject_android_hw("boot", &json!({"cores": 2})).expect_err("ios").contains("`cores` for Android devices only")
    );
    assert!(crate::android::reject_android_hw("create", &json!({"lcd": "720x1280"})).is_err());
    assert!(crate::android::reject_android_hw("boot", &json!({"cold": false, "gpu": null})).is_ok());
}

#[test]
fn a_running_emulator_refuses_launch_options_and_boot_many_refuses_them_too() {
    let (mut s, root, _adb, _emulator) = session("hw-running");
    for p in
        [json!({"cold": true}), json!({"wipe_data": true}), json!({"gpu": "host"}), json!({"memory_mb": 2048}), json!({"cores": 2})]
    {
        let err = run(&mut s, "boot", p.clone()).expect_err("running");
        assert!(err.contains("phone is running") && err.contains("`shutdown` it first"), "{p}: {err}");
    }
    let err = call(&mut s, "boot_many", &json!({"devices": ["phone"], "platform": "android", "cores": 2})).expect_err("boot_many");
    assert!(err.contains("`boot_many` doesn't take `cores`"), "{err}");
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn create_writes_the_hardware_options_into_the_avds_config() {
    let root = sim_core::scratch::Scratch::short("sa-hw");
    let abi = sim_core::form_factor::host_abi();
    let image = root.join(format!("sdk/system-images/android-36/google_apis/{abi}"));
    std::fs::create_dir_all(&image).expect("image dir");
    std::fs::write(image.join("system.img"), b"s").expect("system.img");
    std::fs::write(image.join("source.properties"), "AndroidVersion.ApiLevel=36\nSystemImage.TagId=google_apis\n").expect("props");
    let android = sim_android::Android::new(emu_avd::Env { sdk_root: Some(root.join("sdk")), avd_home: root.join("avd") });
    let mut s = Session::with_android(android);
    let id = format!("system-images;android-36;google_apis;{abi}");
    let p = json!({"platform": "android", "name": "big", "system_image": id, "lcd": "1080x2400@420", "ram_mb": 4096,
        "heap_mb": 512, "cores": 6, "disk_mb": 8192});
    let big = call(&mut s, "create", &p).expect("create");
    assert!(big.get("device_picked").is_none(), "an lcd was given: {big}");
    let config = std::fs::read_to_string(root.join("avd/big.avd/config.ini")).expect("config.ini");
    for line in [
        "hw.lcd.width=1080",
        "hw.lcd.height=2400",
        "hw.lcd.density=420",
        "hw.ramSize=4096",
        "hw.cpu.ncore=6",
        "vm.heapSize=512",
        "disk.dataPartition.size=8192M",
    ] {
        assert_eq!(config.lines().filter(|l| *l == line).count(), 1, "{line} once in {config}");
    }
    assert_eq!(config.lines().filter(|l| l.starts_with("disk.dataPartition.size=")).count(), 1, "{config}");
    // A bad value creates nothing.
    let err =
        call(&mut s, "create", &json!({"platform": "android", "name": "bad", "system_image": id, "ram_mb": 1})).expect_err("range");
    assert!(err.contains("ram_mb") && !root.join("avd/bad.avd").exists(), "{err}");
    // Without options the defaults stand.
    let made = call(&mut s, "create", &json!({"platform": "android", "name": "plain", "system_image": id})).expect("plain");
    // No `device` and no `lcd`: the answer names the hardware it picked (#4207).
    let picked = made["device_picked"].as_str().unwrap_or_default();
    assert!(picked.contains(made["device_type_id"].as_str().unwrap_or("?")) && picked.contains("`device` was omitted"), "{made}");
    let plain = std::fs::read_to_string(root.join("avd/plain.avd/config.ini")).expect("config.ini");
    assert!(
        plain.contains("hw.ramSize=2048") && plain.contains("disk.dataPartition.size=4G") && !plain.contains("vm.heapSize"),
        "{plain}"
    );
}

/// The parameters a dispatch test calls a two-backend method with (beside `device`).
fn backend_params(method: &str) -> Value {
    match method {
        "screenshot" => json!({}),
        "settings" => json!({"action": "list", "namespace": "system"}),
        "system" | "clock" | "screen_awake" => json!({}),
        "ime" => json!({"action": "current"}),
        "content" => json!({"action": "query", "uri": "content://settings/system"}),
        "seed" => json!({"call_log": [{"number": "555", "type": "missed", "date": 5}]}),
        "key" => json!({"android_keycode": "CTRL+C"}),
        "tap" => json!({"x": 10, "y": 20}),
        "swipe" => json!({"x1": 10, "y1": 20, "x2": 300, "y2": 400, "duration_ms": 50}),
        "button" => json!({"button": "home"}),
        "foreground" => json!({}),
        "app_info" => json!({"bundle_id": "com.example.app"}),
        "tasks" | "users" | "getprop" => json!({}),
        "setprop" => json!({"key": "debug.simee.test", "value": "1"}),
        "wear" => json!({"ambient": "on"}),
        "app_ops" => json!({"bundle_id": "com.example.app", "op": "POST_NOTIFICATION"}),
        "notification_policy" | "push_readiness" => json!({"bundle_id": "com.example.app"}),
        "notifications" | "notifications_watch" => json!({}),
        "notification_post" => json!({"text": "hello", "tag": "probe"}),
        "notification" => json!({"action": "find", "title": "hello"}),
        "window_mode" => json!({"task": 12, "mode": "fullscreen"}),
        "wait_idle" => json!({"quiet_ms": 50}),
        "connectivity" | "display_profile" | "wake_and_unlock" => json!({}),
        "screen_lock" => json!({"none": true}),
        "haptics" => json!({"action": "read"}),
        "ble_peripheral" => json!({"action": "status"}),
        "keystore" => json!({"action": "list", "bundle_id": "com.example.app"}),
        "push_file" | "pull_file" => json!({"host_path": "/tmp/x", "device_path": "/sdcard/x"}),
        "app_compat" => json!({"action": "list"}),
        "intent" => json!({"kind": "service", "component": "com.example.app/.Sync"}),
        "launch" => json!({"bundle_id": "com.example.app"}),
        "app_links" => json!({"bundle_id": "com.example.app", "action": "get"}),
        "jobs" | "alarms" | "media_session" => json!({}),
        "highlight" => json!({}),
        "install" => json!({"existing": "com.example.app"}),
        "app_state" | "background_app" | "crash_app" => json!({"bundle_id": "com.example.app"}),
        "wait_for" => json!({"for": "stable"}),
        "navigate_to" => json!({"screen": "Home"}),
        "share_sheet" => json!({"action": "list"}),
        "set_ui_state" => json!({"fields": [{"selector": {"text": "Name"}, "value": "Ada"}]}),
        "wait_for_app_state" => json!({"bundle_id": "com.example.app", "state": "running", "timeout_ms": 0}),
        other => panic!("{other} declares two backends: give it parameters here"),
    }
}

/// `content`'s native path (#2775) through the dispatcher on a fake guest agent: a row inserted
/// as the current user reads back, updates and deletes, each result saying native ran and the
/// provider call it made; a provider that isn't there is an error.
#[test]
fn content_runs_natively_through_the_guest_agent() {
    let (mut s, root, _adb, _emulator, agent) = agent_session("content");
    let uri = "content://settings/system";
    let native = |s: &mut Session, p: Value| {
        let mut p = p;
        p["backend"] = json!("native");
        p["uri"] = json!(uri);
        run(s, "content", p)
    };
    let put = native(&mut s, json!({"action": "insert", "values": {"name": "k", "value": "one"}, "user": "current"})).expect("insert");
    assert_eq!((put["backend_used"].as_str(), put["output"].as_str()), (Some("native"), Some("")), "{put}");
    assert_eq!(put["command"], "IContentProvider.insert(content://settings/system)");
    let q = native(&mut s, json!({"action": "query", "projection": ["name", "value"], "where": "name='k'"})).expect("query");
    assert_eq!(q["rows"], json!([{"name": "k", "value": "one"}]), "{q}");
    native(&mut s, json!({"action": "update", "values": {"value": "two"}, "where": "name='k'"})).expect("update");
    let q = native(&mut s, json!({"action": "query", "where": "name='k'"})).expect("query");
    assert_eq!((q["rows"][0]["value"].as_str(), q["columns"].clone()), (Some("two"), json!(["name", "value"])), "{q}");
    native(&mut s, json!({"action": "delete", "where": "name='k'"})).expect("delete");
    assert_eq!(native(&mut s, json!({"action": "query"})).expect("query")["count"], 0);
    let asked = agent.requests.lock().expect("requests").clone();
    assert!(asked.iter().any(|r| r["op"] == "content" && r["user"] == -2), "user current reaches the agent as -2: {asked:?}");
    let mut gone = json!({"action": "query", "uri": "content://nope/x", "backend": "native"});
    gone["device"] = json!("phone");
    gone["platform"] = json!("android");
    let e = call(&mut s, "content", &gone).expect_err("no provider");
    assert!(e.contains("Could not find provider"), "{e}");
    let _ = std::fs::remove_dir_all(root);
}

/// A provider that refuses the agent's shell identity with a SecurityException acted on
/// nothing, so `auto` runs stock `content` for that write and says so (#2775); `native` alone
/// reports the refusal, and another native failure of a write still never falls back.
#[test]
fn content_falls_back_to_stock_when_the_provider_refuses_the_agent() {
    let (mut s, root, adb, _emulator, _agent) = agent_session("content-denied");
    let insert = json!({"action": "insert", "uri": "content://guarded/rows", "values": {"name": "k"}});
    let r = run(&mut s, "content", insert.clone()).expect("stock ran");
    assert_eq!(r["backend_used"], "stock", "{r}");
    let why = r["fallback_reason"].as_str().unwrap_or_default();
    assert!(why.starts_with("native failed: ") && why.contains("java.lang.SecurityException"), "{why}");
    assert!(adb.calls().iter().any(|c| c.contains("'content' 'insert' '--uri' 'content://guarded/rows'")), "{:?}", adb.calls());

    let mut only = insert;
    only["backend"] = json!("native");
    let e = run(&mut s, "content", only).expect_err("native alone");
    assert!(e.contains("SecurityException") && !e.contains('\u{0}'), "{e}");

    let gone = json!({"action": "insert", "uri": "content://nope/x", "values": {"name": "k"}});
    let e = run(&mut s, "content", gone).expect_err("no fallback");
    assert!(e.contains("Could not find provider"), "{e}");
    let _ = std::fs::remove_dir_all(root);
}

/// `ime`'s native path (#2770) through the dispatcher on a fake guest agent: the lists, an
/// enable, a set as the current user, a disable and a reset, each saying native ran and the
/// service command it made, with the same keys as stock; an unknown method is an error.
#[test]
fn ime_runs_natively_through_the_guest_agent() {
    let (mut s, root, _adb, _emulator, agent) = agent_session("ime");
    const LATIN: &str = "com.google.android.inputmethod.latin/com.android.inputmethod.latin.LatinIME";
    const CUSTOM: &str = "com.example.ime/.Service";
    let ime = |s: &mut Session, p: Value| {
        let mut p = p;
        p["backend"] = json!("native");
        run(s, "ime", p)
    };
    agent.rows.lock().expect("rows").insert((0, "secure".into(), "default_input_method".into()), LATIN.into());
    let l = ime(&mut s, json!({})).expect("list");
    assert_eq!(
        (l["backend_used"].as_str(), &l["installed"], &l["enabled"], &l["current"]),
        (Some("native"), &json!([LATIN, CUSTOM]), &json!([LATIN]), &json!(LATIN)),
        "{l}"
    );
    let on = ime(&mut s, json!({"action": "enable", "id": CUSTOM})).expect("enable");
    assert_eq!(
        (&on["enabled"], &on["commands"]),
        (&json!([LATIN, CUSTOM]), &json!([format!("input_method ime enable {CUSTOM}")])),
        "{on}"
    );
    let set = ime(&mut s, json!({"action": "set", "id": CUSTOM, "user": "current"})).expect("set");
    assert_eq!((&set["current"], &set["previous"]), (&json!(CUSTOM), &json!(LATIN)), "{set}");
    let asked = agent.requests.lock().expect("requests").clone();
    assert!(
        asked.iter().any(|r| r["op"] == "ime" && r["action"] == "set" && r["user"] == -2),
        "user current reaches the agent as -2: {asked:?}"
    );
    let off = ime(&mut s, json!({"action": "disable", "id": CUSTOM})).expect("disable");
    assert_eq!(off["enabled"], json!([LATIN]), "{off}");
    let reset = ime(&mut s, json!({"action": "reset"})).expect("reset");
    assert_eq!((&reset["current"], &reset["enabled"]), (&json!(LATIN), &json!([LATIN])), "{reset}");
    let e = ime(&mut s, json!({"action": "set", "id": "no.such/.Ime"})).expect_err("unknown");
    assert!(e.contains("Unknown input method") && e.contains("input_method ime set no.such/.Ime"), "{e}");
    let _ = std::fs::remove_dir_all(root);
}

/// A SecurityException from the agent acted on nothing, so `auto` runs stock `ime` for that
/// call and says so (#2770); `native` alone reports the refusal.
#[test]
fn ime_falls_back_to_stock_when_the_service_refuses_the_agent() {
    let (mut s, root, adb, _emulator, _agent) = agent_session("ime-denied");
    let denied = json!({"action": "set", "id": "com.example.guarded/.Ime"});
    // The fake guest has no `ime`, so stock fails too: the error says both paths ran, in order.
    let both = run(&mut s, "ime", denied.clone()).expect_err("the fake guest has no ime");
    assert!(
        both.starts_with("native failed: ime set: ") && both.contains("SecurityException") && both.contains("then stock failed"),
        "{both}"
    );
    assert!(adb.calls().iter().any(|c| c.contains("shell ime 'set' 'com.example.guarded/.Ime'")), "{:?}", adb.calls());
    let mut only = denied;
    only["backend"] = json!("native");
    let e = run(&mut s, "ime", only).expect_err("native alone");
    assert!(e.contains("SecurityException") && !e.contains('\u{0}'), "{e}");
    let _ = std::fs::remove_dir_all(root);
}

/// `app_compat` over the stock path on a fake guest (#2589): the target's changes are listed,
/// each is set, and the result says the app was stopped and which path ran.
#[test]
fn app_compat_expands_a_target_and_sets_each_change() {
    let (mut s, root, _adb, _emulator) = session("compat");
    let p = json!({"action": "enable", "bundle_id": "com.example.app", "change": "target_sdk:37", "backend": "stock"});
    let out = run(&mut s, "app_compat", p).expect("enable");
    assert_eq!(out["backend_used"], "stock", "{out}");
    assert_eq!(out["changes"][0]["name"], "LOCAL_NETWORK", "{out}");
    assert_eq!(out["changes"][0]["already"], false, "{out}");
    assert_eq!(out["changes"][0]["result"], "Enabled change 300 for com.example.app.", "{out}");
    assert_eq!(out["app_killed"], true);
    let listed =
        run(&mut s, "app_compat", json!({"action": "list", "bundle_id": "com.example.app", "backend": "stock"})).expect("list");
    assert_eq!(listed["changes"][1]["override"], true, "{listed}");
    assert!(listed["changes"][0]["override"].is_null(), "{listed}");
    let bad = run(&mut s, "app_compat", json!({"action": "enable", "bundle_id": "com.example.app"})).expect_err("no change");
    assert!(bad.contains("needs `change`"), "{bad}");
    let native = run(&mut s, "app_compat", json!({"action": "list", "backend": "native"})).expect_err("no adbd");
    assert!(native.contains("simee's own adb client"), "{native}");
    let _ = std::fs::remove_dir_all(root);
}

/// `widgets` through `call` and `backend::run` (#3050): stock lists from the fake adb's dump and
/// says so, and refuses `bind` and `remove` before any device work.
#[test]
fn widgets_run_through_the_backend_seam() {
    let (mut s, root, _adb, _emulator, _agent) = agent_session("widgets-call");
    let listed = run(&mut s, "widgets", json!({"action": "list", "backend": "stock"})).expect("stock list");
    assert_eq!(
        (listed["backend_used"].as_str(), listed["count"].as_u64(), listed["skipped"].as_u64()),
        (Some("stock"), Some(0), Some(0))
    );
    let bind = run(&mut s, "widgets", json!({"action": "bind", "provider": "com.example/com.example.W", "backend": "stock"}))
        .expect_err("no stock bind");
    assert!(bind.contains("no stock command"), "{bind}");
    let remove = run(&mut s, "widgets", json!({"action": "remove", "id": 3, "backend": "stock"})).expect_err("no stock remove");
    assert!(remove.contains("no stock command"), "{remove}");
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn privacy_runs_through_the_backend_seam() {
    let (mut s, root, _adb, _emulator, _agent) = agent_session("privacy-call");
    let p = |backend: &str| json!({"action": "read", "bundle_id": "com.example.app", "backend": backend});
    // Native isn't built: asked for, it says so; `auto` goes to stock, which reaches the guest.
    let native = run(&mut s, "privacy", p("native")).expect_err("no native path");
    assert!(native.contains("native") && native.contains("privacy"), "{native}");
    for backend in ["stock", "auto"] {
        let e = run(&mut s, "privacy", p(backend)).expect_err("the fake guest has no such package");
        assert!(e.contains("no package `com.example.app`"), "{backend}: {e}");
    }
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn prototype_has_one_path_and_stock_says_what_is_missing() {
    let (mut s, root, _adb, _emulator) = session_with("prototype-call", |_, _| {});
    let stock = run(&mut s, "prototype", json!({"action": "status", "backend": "stock"})).expect_err("no stock path");
    assert!(stock.contains("no stock path") && stock.contains("CtrlProxy"), "{stock}");
    // `status` answers from the host's records, so no connection is needed.
    for backend in ["native", "auto"] {
        let out = run(&mut s, "prototype", json!({"action": "status", "backend": backend})).expect("status");
        assert_eq!((out["backend_used"].as_str(), out["connected"].as_bool()), (Some("native"), Some(false)), "{backend}: {out}");
        assert_eq!(out["prototypes"], json!([]));
    }
    let _ = std::fs::remove_dir_all(root);
}

/// Every method that declares two backends on Android answers through `backend::run`, with each
/// path it declares: the result says which one ran (#2428).
///
/// Each method's runs spawn a fake adb apiece (5 s of them in all), so the methods are dealt
/// out to [`BACKEND_SHARDS`] tests that nextest runs side by side: every method is in exactly one.
fn every_declared_android_method_says_which_backend_ran(shard: usize) {
    let (mut s, root, _adb, _emulator, agent) = agent_session(&format!("backends{shard}"));
    for (method, platform, native, stock) in crate::backend::rows().collect::<Vec<_>>().iter().skip(shard).step_by(BACKEND_SHARDS) {
        // `app_ops` and `notification_policy` (#2472), and `tasks`' dump (#2483): the agent runs
        // their service commands on the fake guest; every other method's agent ops answer from
        // its own tables.
        if matches!(
            *method,
            "app_ops"
                | "notification_policy"
                | "notifications"
                | "notifications_watch"
                | "notification_post"
                | "push_readiness"
                | "tasks"
        ) {
            agent.shell_through(&root.join("sdk/platform-tools/adb"));
        } else {
            agent.shell_off();
        }
        // Their native path is simee's adb client, which the fake emulator doesn't run an adbd
        // for: `connectivity_answers_by_either_backend` and
        // `app_info_reads_dumpsys_and_the_signing_block` cover them (`getprop`'s, #2474, the
        // e2e and parity tests; `logs`' (#2477) answers lines, not an object, and
        // `android_logs/tests.rs` routes its backends); `display_profile` runs on a fake guest in
        // `android_display_profile.rs`, an app's lifecycle (#2442) in `android_app_state.rs`;
        // `wake_and_unlock` reads the keyguard with dumpsys, which the
        // fake adb's host sh lacks, and runs on a fake guest in `android_wake_unlock.rs`. `observe`
        // and `act` start the UI reader the shared fake adb can't run: `observe/tests.rs` covers
        // their backends on a fake reader (#2432). `add_files` pushes host files and waits for the media
        // store: `add_files/tests.rs` drives both paths on a fake guest and a fake agent.
        // `widgets` (#3050) reads with observe's reader on its native path:
        // `android_widgets.rs` drives both paths on a fake agent and a fake guest, and
        // `widgets_run_through_the_backend_seam` runs its stock path through `call`. `privacy`
        // reads `dumpsys package`, which the fake guest lacks: `privacy_runs_through_the_backend_seam`.
        if *platform != sim_core::platform::Platform::Android
            || matches!(
                *method,
                "connectivity"
                    // `android_media_session.rs` runs it on a fake player.
                    | "media_session"
                    | "app_info"
                    | "getprop"
                    // `android_users.rs` drives it on a fake guest.
                    | "setprop"
                    | "logs"
                    // Reads the same log, by the same paths: `stand_ins_lists_each_use_once_and_ordinary_apps_never`.
                    | "stand_ins"
                    | "display_profile"
                    | "screen_lock"
                    // Reads the configuration with `am get-config`, which the fake adb lacks: `android_locale.rs` drives both paths.
                    | "locale"
                    | "haptics"
                    // Runs `keystore_cli_v2` in the guest, which the shared fake lacks: `android_keystore.rs` drives both paths.
                    | "keystore"
                    // Needs a directory of APKs: `android_car_prepare.rs` runs it on a fake phone and through the fake adb.
                    | "car_prepare"
                    // Native only, over CtrlProxy's WebSocket: `prototype/tests.rs` drives it on a fake CtrlProxy.
                    | "prototype"
                    // The same connection: `ime_typing_tests.rs` drives it on a fake one.
                    | "keyboard_profiles"
                    // Native only, over the SDK channel: `sdk_request/tests.rs` drives them against a fake SDK.
                    | "sdk_request"
                    | "sdk_capabilities"
                    // `trace_tests.rs` records on a fake guest's perfetto by both paths (#668).
                    | "trace"
                    | "trace_start"
                    | "push_file"
                    | "pull_file"
                    | "wake_and_unlock"
                    // `app_list.rs` runs its native path on a fake agent, and `sim_core::app_list` reads stock's text.
                    | "apps"
                    | "observe"
                    | "act"
                    | "add_files"
                    // `content_seed.rs` drives it on a fake phone that keeps rows.
                    | "seed"
                    // `android_resources.rs` drives it on a fake phone that keeps packages and settings.
                    | "device_resources"
                    | "widgets"
                    // `android_ctrlproxy.rs` runs its stock path on a fake guest; its native one is simee's adb client.
                    | "ctrlproxy"
                    | "privacy"
                    // A watch's only (#3265): this session's device is a phone;
                    // `wear_runs_stock_and_reads_the_answers` drives it on a watch.
                    | "wear"
                    // Start an encoder on the device's frames or `screenrecord` in the guest, which the shared fake adb's host sh lacks:
                    // `record/stock_tests.rs` runs the stock path on a fake adb and `record/tests.rs` the native one.
                    | "record_start"
                    | "record_stop"
                    // The same with an APK: `host_app_tests.rs`.
                    | "host_app"
                    // Names no device and runs the files it is given: `host_test_tests.rs` drives both paths on a fake runtime and a fake `gradlew`.
                    | "host_test"
                    // Takes `devices` and two APKs: `android_test_tests.rs` runs a suite on fake guests.
                    | "android_test"
                    // Names no device: `build_app_tests.rs` drives it on a fake `gradlew`, `xcrun` and `bazel`.
                    | "build_app"
            )
            // Their native path is the UI reader, which the fake emulator doesn't run:
            // `keyboard_tests.rs` drives both paths on a fake reader and a fake guest.
            || matches!(*method, "keyboard" | "ime_action" | "focus_navigate" | "screen_reader_nav" | "system_alert" | "wait_for" | "set_ui_state" | "nav_graph" | "navigate_to" | "explore" | "notification" | "share_sheet")
            // The same reader: `each_accessibility_backend_says_which_reader_answered` runs the choice,
            // `sim_android::a11y`'s tests the reads, and `parity_backend.rs` both on a device.
            || matches!(*method, "a11y_tree" | "a11y_element" | "a11y_audit")
            // Reads the host's SDK channel, which no fake emulator opens: `sdk_events/tests.rs` runs it on a fake SDK.
            || crate::sdk_events::is_method(method)
            || crate::app_state::METHODS.contains(method)
        {
            continue;
        }
        // The fake emulators run no adbd, so a path that needs simee's own adb client can't run
        // here: `auto` falls back to stock (its native path is `android_compat.rs`' tests', and `sim_android::install`'s).
        let adbd = matches!(*method, "app_compat" | "install" | "foreground");
        let both = native.exists() && stock.exists() && !adbd;
        for (backend, ran, declared) in [
            ("native", "native", native.exists() && !adbd),
            ("stock", "stock", stock.exists()),
            ("auto", "native", both),
            ("auto", "stock", adbd),
        ] {
            if !declared {
                continue;
            }
            let mut p = backend_params(method);
            p["backend"] = json!(backend);
            let out = run(&mut s, method, p).unwrap_or_else(|e| panic!("{method} backend {backend}: {e}"));
            assert_eq!(out["backend_used"], ran, "{method} backend {backend}: {out}");
        }
    }
    let shot = run(&mut s, "screenshot", json!({"backend": "stock"})).expect("stock");
    assert_eq!((shot["width"].as_u64(), shot["height"].as_u64()), (Some(2), Some(1)), "{shot}");
    let _ = std::fs::remove_dir_all(root);
}

/// How many tests share [`every_declared_android_method_says_which_backend_ran`].
const BACKEND_SHARDS: usize = 4;

#[test]
fn every_declared_android_method_says_which_backend_ran_1_of_4() {
    every_declared_android_method_says_which_backend_ran(0);
}

#[test]
fn every_declared_android_method_says_which_backend_ran_2_of_4() {
    every_declared_android_method_says_which_backend_ran(1);
}

#[test]
fn every_declared_android_method_says_which_backend_ran_3_of_4() {
    every_declared_android_method_says_which_backend_ran(2);
}

#[test]
fn every_declared_android_method_says_which_backend_ran_4_of_4() {
    every_declared_android_method_says_which_backend_ran(3);
}

/// `app_ops` and `notification_policy` (#2472) over adb: reads, sets that read back, the
/// refusals `appops` and `cmd` print on a zero exit, and values that never reach a shell.
#[test]
fn app_ops_and_notification_policy_run_stock_and_read_back() {
    // No guest agent on this host (its dex is a file that isn't there), so auto runs stock
    // whether or not this host has built one.
    let (mut s, root, adb, _emulator) = session_with("appops", |android, _| {
        android.settings_agent_dex = Some(android.env.avd_home.with_file_name("no-such-agent.dex"));
    });
    let tools = root.join("sdk/platform-tools");
    let app = json!({"bundle_id": "com.example.app"});
    let with = |extra: Value| {
        let mut p = app.clone();
        for (k, v) in extra.as_object().expect("object") {
            p[k] = v.clone();
        }
        p
    };
    let out = run(&mut s, "app_ops", with(json!({}))).expect("none set");
    assert_eq!((out["backend_used"].as_str(), out["ops"].as_array().map(Vec::len)), (Some("stock"), Some(0)), "{out}");
    let out = run(&mut s, "app_ops", with(json!({"op": "SCHEDULE_EXACT_ALARM"}))).expect("read");
    assert_eq!(out["mode"], "default", "{out}");
    let out = run(&mut s, "app_ops", with(json!({"op": "SCHEDULE_EXACT_ALARM", "mode": "allow"}))).expect("set");
    assert_eq!((&out["mode"], &out["previous_mode"], &out["changed"]), (&json!("allow"), &json!("default"), &json!(true)), "{out}");
    let out = run(&mut s, "app_ops", with(json!({"op": "android:schedule_exact_alarm", "mode": "allow"}))).expect("again");
    assert_eq!(out["changed"], false, "{out}");
    let out = run(&mut s, "app_ops", with(json!({}))).expect("list");
    assert_eq!(out["ops"][0]["op"], "SCHEDULE_EXACT_ALARM", "{out}");
    assert_eq!(out["ops"][0]["mode"], "allow", "{out}");
    // `appops` exits 0 on an unknown op and on a missing app: both are errors.
    let e = run(&mut s, "app_ops", with(json!({"op": "NOPE", "mode": "allow"}))).expect_err("unknown op");
    assert!(e.contains("Unknown operation"), "{e}");
    let e = run(&mut s, "app_ops", json!({"bundle_id": "com.missing.app"})).expect_err("no app");
    assert!(e.contains("not found"), "{e}");
    // A set that doesn't read back is an error.
    std::fs::write(tools.join("appops.stuck"), "").expect("stuck");
    let e = run(&mut s, "app_ops", with(json!({"op": "WRITE_SETTINGS", "mode": "deny"}))).expect_err("stuck");
    assert!(e.contains("reads default after setting it to deny"), "{e}");
    let _ = std::fs::remove_file(tools.join("appops.stuck"));
    // This fake SDK can't build the guest agent: native asked for is refused before anything runs.
    let e = run(&mut s, "app_ops", with(json!({"backend": "native"}))).expect_err("no agent here");
    assert!(e.contains("settings agent"), "{e}");
    // Nothing hostile reaches a shell.
    for p in [json!({"bundle_id": "x; reboot"}), with(json!({"op": "A;reboot"})), with(json!({"op": "A", "mode": "allow;reboot"}))] {
        run(&mut s, "app_ops", p).expect_err("refused");
    }
    assert!(!adb.calls().iter().any(|c| c.contains("reboot")), "{:?}", adb.calls());

    // The policy: nothing set, then each setting read back.
    let out = run(&mut s, "notification_policy", with(json!({}))).expect("read");
    assert_eq!((&out["listeners"], &out["dnd_access"], &out["notifications_enabled"]), (&json!([]), &json!([]), &json!(true)), "{out}");
    assert_eq!(out["channels"], json!([{"id": "alerts", "name": "Alerts", "importance": 4}]), "{out}");
    let out = run(&mut s, "notification_policy", with(json!({"enabled": false, "dnd_access": true}))).expect("set");
    assert_eq!((&out["notifications_enabled"], &out["dnd_access"]), (&json!(false), &json!(["com.example.app"])), "{out}");
    assert_eq!(out["changes"].as_array().map(Vec::len), Some(2), "{out}");
    // API 36: the permission is what changes, and the uid's op (`Uid mode: …: ignore`) reads denied
    // although the package's op allows.
    let log = std::fs::read_to_string(tools.join("notif.log")).expect("log");
    assert!(log.contains("pm revoke 'com.example.app' 'android.permission.POST_NOTIFICATIONS'"), "{log}");
    std::fs::write(tools.join("appops.POST_NOTIFICATION"), "allow\n").expect("package op");
    let out = run(&mut s, "app_ops", with(json!({"op": "POST_NOTIFICATION"}))).expect("uid op");
    assert_eq!((&out["mode"], &out["scope"]), (&json!("ignore"), &json!("uid")), "{out}");
    // The full listing prints `Uid mode: ` once: the second uid op's line is unprefixed, and
    // only an op listed twice (or with access times) has a scope the text proves.
    std::fs::write(tools.join("uidops.RUN_IN_BACKGROUND"), "ignore\n").expect("second uid op");
    let out = run(&mut s, "app_ops", with(json!({}))).expect("both scopes");
    let listed: Vec<(&str, &str, Option<&str>)> = out["ops"]
        .as_array()
        .expect("ops")
        .iter()
        .map(|o| (o["op"].as_str().unwrap_or(""), o["mode"].as_str().unwrap_or(""), o["scope"].as_str()))
        .collect();
    assert_eq!(
        listed,
        [
            ("POST_NOTIFICATION", "ignore", Some("uid")),
            ("RUN_IN_BACKGROUND", "ignore", None),
            ("POST_NOTIFICATION", "allow", Some("package")),
            ("SCHEDULE_EXACT_ALARM", "allow", Some("package")),
        ],
        "{out}"
    );
    let _ = std::fs::remove_file(tools.join("uidops.RUN_IN_BACKGROUND"));
    // Setting the package's op can't change it while the uid's mode overrides it: the error says why.
    for mode in ["deny", "allow"] {
        let e = run(&mut s, "app_ops", with(json!({"op": "POST_NOTIFICATION", "mode": mode}))).expect_err("uid overrides");
        assert!(e.contains(&format!("reads ignore after setting it to {mode}")), "{e}");
        assert!(e.contains("uid-level mode (ignore) overrides the package mode"), "{e}");
        assert!(e.contains("notification_policy {enabled}"), "{e}");
    }
    let out = run(&mut s, "notification_policy", with(json!({}))).expect("denied for the uid");
    assert_eq!((&out["notifications_enabled"], &out["importance"]), (&json!(false), &json!("NONE")), "{out}");
    let out = run(&mut s, "notification_policy", with(json!({"enabled": true}))).expect("grant");
    assert_eq!((&out["notifications_enabled"], &out["importance"]), (&json!(true), &json!("DEFAULT")), "{out}");
    // Blocked in the notification settings (importance NONE): not enabled, although the
    // permission is granted and the op allows.
    std::fs::write(tools.join("notif.importance"), "NONE\n").expect("blocked");
    let out = run(&mut s, "notification_policy", with(json!({}))).expect("blocked");
    assert_eq!((&out["notifications_enabled"], &out["importance"]), (&json!(false), &json!("NONE")), "{out}");
    let _ = std::fs::remove_file(tools.join("notif.importance"));
    // A dump that fails says so instead of reading as no channels.
    std::fs::write(tools.join("notif.broken"), "").expect("broken");
    let out = run(&mut s, "notification_policy", with(json!({}))).expect("read");
    assert_eq!(out["channels"], Value::Null, "{out}");
    assert!(out["channels_error"].as_str().is_some_and(|e| e.contains("Can't find service")), "{out}");
    // Without the dump the app's importance is unknown, so whether it may post is too.
    assert_eq!(out["notifications_enabled"], Value::Null, "{out}");
    assert!(out["notifications_error"].as_str().is_some_and(|e| e.contains("Can't find service")), "{out}");
    // Do-not-disturb access is read back from the dump's condition providers (#2932), so a
    // change can't be read back without it.
    let e = run(&mut s, "notification_policy", with(json!({"dnd_access": false}))).expect_err("no read-back");
    assert!(e.contains("`dumpsys notification --noredact` failed: Can't find service"), "{e}");
    let _ = std::fs::remove_file(tools.join("notif.broken"));
    assert_eq!(run(&mut s, "notification_policy", with(json!({}))).expect("by the dump")["dnd_access"], json!([]));
    // A dump without that list: the secure setting is read, as an API 30 image keeps it.
    std::fs::write(tools.join("notif.dnd-setting"), "").expect("setting");
    for allow in [true, false] {
        let out = run(&mut s, "notification_policy", with(json!({"dnd_access": allow}))).expect("by the setting");
        assert_eq!(out["dnd_access"], if allow { json!(["com.example.app"]) } else { json!([]) }, "{out}");
    }
    let _ = std::fs::remove_file(tools.join("notif.dnd-setting"));
    let listener = json!({"listener": "com.example.app/.Svc$Inner", "listener_access": true});
    let out = run(&mut s, "notification_policy", listener).expect("allow listener");
    assert_eq!(out["listeners"], json!(["com.example.app/com.example.app.Svc$Inner"]), "{out}");
    let log = std::fs::read_to_string(tools.join("notif.log")).expect("log");
    assert!(log.contains("allow_listener 'com.example.app/com.example.app.Svc$Inner'"), "{log}");
    let out =
        run(&mut s, "notification_policy", json!({"listener": "com.example.app/.Svc$Inner", "listener_access": false})).expect("off");
    assert_eq!(out["listeners"], json!([]), "{out}");
    let e =
        run(&mut s, "notification_policy", json!({"listener": "com.example.app/.Gone", "listener_access": true})).expect_err("refused");
    assert!(e.contains("Unknown component"), "{e}");
    let e = run(&mut s, "notification_policy", json!({"enabled": true})).expect_err("needs an app");
    assert!(e.contains("bundle_id"), "{e}");
    let e = run(&mut s, "notification_policy", json!({"backend": "native"})).expect_err("no agent here");
    assert!(e.contains("settings agent"), "{e}");
    let _ = std::fs::remove_dir_all(root);
}

/// `system` and `clock`'s native path (#2661) through the dispatcher on a fake guest agent: the
/// settings and do-not-disturb set and read back through the agent, `auto` running it; the
/// clock read alike by both paths of one fake guest (#2428's parity), and a change by either
/// path read back by the other. The agent is sent the alarm service's words, never `date`.
#[test]
fn system_and_clock_run_natively_and_agree_with_stock() {
    let (mut s, root, _adb, _emulator, agent) = agent_session("sysclock-native");
    let p = json!({"dnd": "alarms", "animation_scale": 0.5, "brightness": 30, "screen_timeout_ms": 60000, "backend": "native"});
    let set = run(&mut s, "system", p).expect("set");
    assert_eq!(
        (&set["backend_used"], &set["dnd"], &set["animation_scale"], &set["brightness"], &set["screen_timeout_ms"]),
        (&json!("native"), &json!("alarms"), &json!(0.5), &json!(30), &json!(60000)),
        "{set}"
    );
    let read = run(&mut s, "system", json!({})).expect("read");
    assert_eq!((&read["backend_used"], &read["dnd"], &read["commands"]), (&json!("native"), &json!("alarms"), &json!([])), "{read}");
    let e = run(&mut s, "system", json!({"dnd": "quiet", "backend": "native"})).expect_err("unknown mode");
    assert!(e.contains("dnd"), "{e}");

    agent.shell_through(&root.join("sdk/platform-tools/adb"));
    // A read's `skew_s` is the guest's time against the host's seconds sampled before the guest
    // is asked (each ask spawns fake adb and shell processes), and a set lands on the guest's
    // time when it ran, not when the offset was read. So a loaded host moves a skew by the real
    // time the calls took; `slack` is 2 s plus all of it so far. What's asserted is the guest's
    // offset, not how fast the host is.
    let slack = std::cell::Cell::new(2i64);
    let timed = |f: &mut dyn FnMut() -> Value| {
        let started = std::time::Instant::now();
        let v = f();
        slack.set(slack.get() + started.elapsed().as_secs() as i64);
        v
    };
    let near = |v: &Value, want: i64| v["skew_s"].as_i64().is_some_and(|k| (k - want).abs() <= slack.get());
    let both = |s: &mut Session, p: Value| {
        let mut by = |backend: &str| {
            let mut p = p.clone();
            p["backend"] = json!(backend);
            run(s, "clock", p).unwrap_or_else(|e| panic!("clock {backend}: {e}"))
        };
        let (native, stock) = {
            let started = std::time::Instant::now();
            let pair = (by("native"), by("stock"));
            slack.set(slack.get() + started.elapsed().as_secs() as i64);
            pair
        };
        assert_eq!((native["backend_used"].as_str(), stock["backend_used"].as_str()), (Some("native"), Some("stock")));
        let diffs = sim_core::backend::parity_diff(&native, &stock, crate::backend::parity_ignored("clock"));
        assert!(diffs.is_empty(), "{diffs:?}\nnative {native}\nstock {stock}");
        let skew = |v: &Value| v["skew_s"].as_i64().expect("skew");
        assert!((skew(&native) - skew(&stock)).abs() <= slack.get(), "native {native}\nstock {stock}");
        native
    };
    let now = both(&mut s, json!({}));
    assert!(near(&now, 0), "{now}");
    let moved = timed(&mut || run(&mut s, "clock", json!({"offset_s": 3600, "backend": "native"})).expect("offset"));
    assert!(near(&moved, 3600), "{moved}");
    assert_eq!(moved["commands"].as_array().map(Vec::len), Some(1), "{moved}");
    let read = both(&mut s, json!({}));
    assert!(near(&read, 3600), "stock reads native's change: {read}");
    let back = timed(&mut || run(&mut s, "clock", json!({"offset_s": -3600, "backend": "stock"})).expect("back"));
    assert!(near(&back, 0), "{back}");
    let read = both(&mut s, json!({}));
    assert!(near(&read, 0), "native reads stock's change: {read}");
    let asked = agent.requests.lock().expect("requests").clone();
    assert!(asked.iter().any(|r| r["op"] == "svc" && r["service"] == "alarm" && r["args"][0] == "set-time"), "{asked:?}");
    let _ = std::fs::remove_dir_all(root);
}

/// `app_ops` and `notification_policy`'s native path (#2472) through the dispatcher: the guest
/// agent runs each step as the service's own command on the same fake device stock drives, so
/// every read agrees with stock's and every change by one path reads back by the other. The
/// agent is sent the stock command's words, never a shell line.
#[test]
fn app_ops_and_notification_policy_run_natively_and_agree_with_stock() {
    let (mut s, root, adb, _emulator, agent) = agent_session("appops-native");
    let tools = root.join("sdk/platform-tools");
    agent.shell_through(&tools.join("adb"));
    let app = |extra: Value| {
        let mut p = json!({"bundle_id": "com.example.app"});
        for (k, v) in extra.as_object().expect("object") {
            p[k] = v.clone();
        }
        p
    };
    let both = |s: &mut Session, method: &str, p: Value| {
        let mut by = |backend: &str| {
            let mut p = p.clone();
            p["backend"] = json!(backend);
            run(s, method, p).unwrap_or_else(|e| panic!("{method} {backend}: {e}"))
        };
        let (native, stock) = (by("native"), by("stock"));
        assert_eq!((native["backend_used"].as_str(), stock["backend_used"].as_str()), (Some("native"), Some("stock")));
        let diffs = sim_core::backend::parity_diff(&native, &stock, crate::backend::parity_ignored(method));
        assert!(diffs.is_empty(), "{method} {p}: {diffs:?}\nnative {native}\nstock {stock}");
        native
    };
    both(&mut s, "app_ops", app(json!({})));
    let set = |s: &mut Session, mode: &str, backend: &str| {
        run(s, "app_ops", app(json!({"op": "SCHEDULE_EXACT_ALARM", "mode": mode, "backend": backend}))).expect("set")
    };
    let out = set(&mut s, "allow", "native");
    assert_eq!((&out["mode"], &out["previous_mode"], &out["changed"]), (&json!("allow"), &json!("default"), &json!(true)), "{out}");
    assert_eq!(both(&mut s, "app_ops", app(json!({"op": "SCHEDULE_EXACT_ALARM"})))["mode"], "allow");
    let out = set(&mut s, "deny", "stock");
    assert_eq!(out["previous_mode"], "allow", "{out}");
    let listed = both(&mut s, "app_ops", app(json!({})));
    assert_eq!((&listed["ops"][0]["op"], &listed["ops"][0]["mode"]), (&json!("SCHEDULE_EXACT_ALARM"), &json!("deny")), "{listed}");
    // The agent got the command's words, unquoted.
    let asked = agent.requests.lock().expect("requests").clone();
    assert!(
        asked.iter().any(|r| r["op"] == "svc"
            && r["service"] == "appops"
            && r["args"] == json!(["set", "com.example.app", "SCHEDULE_EXACT_ALARM", "allow"])),
        "{asked:?}"
    );
    // A refusal printed on a zero exit is the same error on both paths.
    for backend in ["native", "stock"] {
        let e = run(&mut s, "app_ops", app(json!({"op": "NOPE", "mode": "allow", "backend": backend}))).expect_err("unknown op");
        assert!(e.contains("`appops get 'com.example.app' 'NOPE'` failed: Error: Unknown operation string: NOPE"), "{backend}: {e}");
    }

    // The policy: read alike, then each change by native, read back by both.
    both(&mut s, "notification_policy", app(json!({})));
    let out = run(&mut s, "notification_policy", app(json!({"enabled": false, "dnd_access": true, "backend": "native"}))).expect("set");
    assert_eq!((&out["notifications_enabled"], &out["dnd_access"]), (&json!(false), &json!(["com.example.app"])), "{out}");
    let read = both(&mut s, "notification_policy", app(json!({})));
    assert_eq!((&read["notifications_enabled"], &read["importance"]), (&json!(false), &json!("NONE")), "{read}");
    let log = std::fs::read_to_string(tools.join("notif.log")).expect("log");
    assert!(log.contains("pm revoke 'com.example.app' 'android.permission.POST_NOTIFICATIONS'"), "{log}");
    run(&mut s, "notification_policy", app(json!({"enabled": true, "dnd_access": false, "backend": "native"}))).expect("put back");
    let listener = json!({"listener": "com.example.app/.Svc$Inner", "listener_access": true, "backend": "native"});
    assert_eq!(
        run(&mut s, "notification_policy", listener).expect("listener")["listeners"],
        json!(["com.example.app/com.example.app.Svc$Inner"])
    );
    let read = both(&mut s, "notification_policy", app(json!({})));
    assert_eq!((&read["dnd_access"], &read["notifications_enabled"]), (&json!([]), &json!(true)), "{read}");
    let gone = json!({"listener": "com.example.app/.Gone", "listener_access": true, "backend": "native"});
    let e = run(&mut s, "notification_policy", gone).expect_err("refused");
    assert!(e.contains("Unknown component"), "{e}");
    // A dump that fails is reported, not read as no channels, on both paths.
    std::fs::write(tools.join("notif.broken"), "").expect("broken");
    let out = run(&mut s, "notification_policy", app(json!({"backend": "native"}))).expect("read");
    assert_eq!((&out["channels"], &out["notifications_enabled"]), (&Value::Null, &Value::Null), "{out}");
    assert!(out["channels_error"].as_str().is_some_and(|e| e.contains("Can't find service")), "{out}");
    let _ = std::fs::remove_file(tools.join("notif.broken"));
    // No auto call needed stock: the agent served every one.
    assert_eq!(run(&mut s, "app_ops", app(json!({}))).expect("auto")["backend_used"], "native");
    drop(adb);
    let _ = std::fs::remove_dir_all(root);
}

/// `notifications` and `notification_post` (#2471) by each path on the same fake device: a post
/// by one path is listed by the other, both read alike, and a `cmd` that prints an error on a
/// zero exit, or posts nothing, is an error.
#[test]
fn notifications_post_and_list_on_both_paths_and_agree() {
    let (mut s, root, adb, _emulator, agent) = agent_session("notifications");
    let tools = root.join("sdk/platform-tools");
    agent.shell_through(&tools.join("adb"));
    let both = |s: &mut Session, method: &str, p: Value| {
        let mut by = |backend: &str| {
            let mut p = p.clone();
            p["backend"] = json!(backend);
            run(s, method, p).unwrap_or_else(|e| panic!("{method} {backend}: {e}"))
        };
        let (native, stock) = (by("native"), by("stock"));
        assert_eq!((native["backend_used"].as_str(), stock["backend_used"].as_str()), (Some("native"), Some("stock")));
        let diffs = sim_core::backend::parity_diff(&native, &stock, crate::backend::parity_ignored(method));
        assert!(diffs.is_empty(), "{method} {p}: {diffs:?}\nnative {native}\nstock {stock}");
        native
    };
    let before = both(&mut s, "notifications", json!({}));
    assert_eq!(before["count"], 1, "{before}");
    assert_eq!((&before["notifications"][0]["title"], &before["notifications"][0]["actions"]), (&json!("Sync"), &json!(["Open"])));
    let post = |s: &mut Session, backend: &str, p: Value| {
        let mut p = p;
        p["backend"] = json!(backend);
        run(s, "notification_post", p)
    };
    let out = post(&mut s, "native", json!({"text": "Build ok", "title": "CI's done", "tag": "ci"})).expect("native post");
    assert_eq!(out["backend_used"], "native");
    assert_eq!((&out["notification"]["title"], &out["notification"]["text"]), (&json!("CI's done"), &json!("Build ok")), "{out}");
    assert_eq!((&out["notification"]["bundle_id"], &out["notification"]["tag"]), (&json!("com.android.shell"), &json!("ci")));
    let out = post(&mut s, "stock", json!({"text": "second"})).expect("stock post, default tag");
    assert_eq!((&out["tag"], &out["notification"]["title"]), (&json!("simee"), &Value::Null), "{out}");
    // Each path lists what the other posted; the same tag replaces.
    let all = both(&mut s, "notifications", json!({}));
    assert_eq!(all["count"], 3, "{all}");
    post(&mut s, "stock", json!({"text": "again", "tag": "ci"})).expect("replace");
    let shell = both(&mut s, "notifications", json!({"bundle_id": "com.android.shell"}));
    assert_eq!(shell["count"], 2, "{shell}");
    let other = both(&mut s, "notifications", json!({"bundle_id": "com.example.app"}));
    assert_eq!(other["count"], 1, "{other}");
    // The agent got the post's words unquoted.
    let asked = agent.requests.lock().expect("requests").clone();
    assert!(
        asked.iter().any(|r| r["service"] == "notification" && r["args"] == json!(["post", "-t", "CI's done", "ci", "Build ok"])),
        "{asked:?}"
    );
    // A channel and buttons go by the agent, `auto` included, and are listed by both paths; stock
    // says it can't, and a channel's importance is never raised.
    let look = json!({"text": "Lunch?", "tag": "chat", "channel": "alerts", "importance": "high",
        "actions": [{"label": "Reply", "intent": {"action": "a.REPLY", "kind": "broadcast"}}, {"label": "Open", "intent": {"data": "https://example.com"}}]});
    let out = post(&mut s, "auto", look.clone()).expect("a channel and buttons");
    assert_eq!((&out["backend_used"], &out["notification"]["channel"]), (&json!("native"), &json!("alerts")), "{out}");
    assert_eq!((&out["notification"]["importance"], &out["notification"]["actions"]), (&json!(4), &json!(["Reply", "Open"])), "{out}");
    assert_eq!(both(&mut s, "notifications", json!({"bundle_id": "com.android.shell"}))["count"], 3);
    let e = post(&mut s, "stock", look).expect_err("no option for them");
    assert_eq!(sim_core::error_detail::classify(&e).code, "unsupported", "{e}");
    let e = post(&mut s, "auto", json!({"text": "x", "channel": "quiet", "importance": "high"})).expect_err("a quiet channel");
    assert!(e.contains("`quiet` has importance low") && sim_core::error_detail::classify(&e).code == "bad_request", "{e}");
    // Bad arguments never reach the device; an error on a zero exit, and a post that isn't listed, are errors.
    for bad in [json!({}), json!({"text": "x", "tag": "a b"}), json!({"text": " "}), json!({"text": "x", "bundle_id": "a.b"})] {
        assert!(post(&mut s, "stock", bad).is_err());
    }
    std::fs::write(tools.join("notif.silent"), "").expect("silent");
    for backend in ["native", "stock"] {
        let e = post(&mut s, backend, json!({"text": "lost", "tag": "lost"})).expect_err("not listed");
        assert!(e.contains("lists no notification tagged lost"), "{backend}: {e}");
    }
    std::fs::write(tools.join("notif.nopost"), "").expect("nopost");
    for backend in ["native", "stock"] {
        let e = post(&mut s, backend, json!({"text": "x"})).expect_err("refused");
        assert!(e.contains("Error: notification service not ready"), "{backend}: {e}");
    }
    drop(adb);
    let _ = std::fs::remove_dir_all(root);
}

/// A SecurityException from the agent before anything changed is a refusal: `auto` runs stock
/// for that call and says why; `native` alone reports it (#2472).
#[test]
fn app_ops_fall_back_to_stock_when_a_service_refuses_the_agent() {
    let (mut s, root, adb, _emulator, agent) = agent_session("appops-denied");
    agent.shell_through(&root.join("sdk/platform-tools/adb"));
    let guarded = json!({"bundle_id": "com.example.guarded", "op": "WRITE_SETTINGS", "mode": "allow"});
    // The fake guest has no such app, so stock fails too: the error says both paths ran, in order.
    let e = run(&mut s, "app_ops", guarded.clone()).expect_err("no such app for stock either");
    assert!(e.starts_with("native failed: ") && e.contains("SecurityException") && e.contains("then stock failed"), "{e}");
    assert!(adb.calls().iter().any(|c| c.contains("shell appops get 'com.example.guarded' 'WRITE_SETTINGS'")), "{:?}", adb.calls());
    let mut only = guarded;
    only["backend"] = json!("native");
    let e = run(&mut s, "app_ops", only).expect_err("native alone");
    assert!(e.contains("cmd appops get: java.lang.SecurityException") && !e.contains('\u{0}'), "{e}");
    let _ = std::fs::remove_dir_all(root);
}

/// `settings` (#2444, #2603): stock runs `adb shell settings`; auto prefers the native agent
/// and, on a host that can't supply it (this fake SDK has no d8), falls back to stock and says
/// why; native asked for there is refused before anything reaches the device; a bad namespace
/// is refused before adb is asked.
/// `foreground` (#2447): both paths run one shell of dumpsys, native over simee's own adb
/// client and stock over the `adb` binary. This fake emulator runs no adbd, so auto falls back
/// to stock and says why, and native asked for fails without reaching the `adb` binary.
#[test]
fn foreground_reads_the_resumed_activity_and_keyguard_over_adb() {
    let (mut s, root, adb, _emulator) = session("foreground");
    let out = run(&mut s, "foreground", json!({})).expect("auto");
    assert_eq!(
        out,
        json!({
            "bundle_id": "com.android.settings", "pid": 1234, "activity": "com.android.settings.Settings", "task_id": 12,
            "user": 0, "screen_on": true, "locked": false, "keyguard_showing": false, "secure": false, "rotation": null,
            "orientation": null, "app_switcher": null, "backend_used": "stock",
            "fallback_reason": out["fallback_reason"],
        })
    );
    let why = out["fallback_reason"].as_str().unwrap_or_default();
    assert!(why.contains("adb") && !why.contains("no native path"), "auto tried simee's adb client first: {out}");
    let shells = || adb.calls().iter().filter(|c| c.starts_with("shell dumpsys -t 3 activity activities;")).count();
    assert_eq!(shells(), 1, "one shell");
    let stock = run(&mut s, "foreground", json!({"backend": "stock"})).expect("stock");
    assert_eq!((&stock["backend_used"], stock.get("fallback_reason")), (&json!("stock"), None), "{stock}");
    assert_eq!(stock["activity"], "com.android.settings.Settings", "{stock}");
    let e = run(&mut s, "foreground", json!({"backend": "native"})).expect_err("no adbd here");
    assert!(!e.contains("no native"), "native ran simee's adb client: {e}");
    assert_eq!(shells(), 2, "native never runs the adb binary");
    let _ = std::fs::remove_dir_all(root);
}

/// `settings` (#2444) has only a stock path: auto runs it and says why, native is refused, and
/// a bad namespace is refused before adb is asked.
#[test]
fn settings_runs_stock_and_auto_falls_back_when_the_agent_cant_be_supplied() {
    let (mut s, root, adb, _emulator) = agentless_session("settings");
    let list = run(&mut s, "settings", json!({"action": "list", "namespace": "global", "user": 0, "backend": "stock"})).expect("stock");
    assert_eq!(list["backend_used"], "stock", "{list}");
    assert_eq!((&list["count"], &list["user"], &list["settings"]["font_scale"]), (&json!(2), &json!(0), &json!("1.0")));
    assert!(adb.calls().contains(&"shell settings --user 0 list global".to_owned()), "{:?}", adb.calls());
    let list = run(&mut s, "settings", json!({"action": "list", "namespace": "global", "user": 0})).expect("auto");
    assert_eq!(list["backend_used"], "stock", "{list}");
    assert!(list["fallback_reason"].as_str().is_some_and(|r| r.contains("settings agent")), "{list}");
    let e = run(&mut s, "settings", json!({"action": "list", "namespace": "global", "backend": "native"})).expect_err("native");
    assert!(e.contains("settings agent"), "{e}");
    assert!(!adb.calls().iter().any(|c| c.contains("simee-settings")), "nothing reached the device: {:?}", adb.calls());
    let e = run(&mut s, "settings", json!({"action": "list", "namespace": "bogus"})).expect_err("namespace");
    assert!(e.contains("system|secure|global"), "{e}");
    let _ = std::fs::remove_dir_all(root);
}

/// `jobs` and `alarms` (#2513) over adb: the dumps parsed and limited to one app, a job run with
/// and without `force`, a refusal that exited 0 read as an error, and nothing unchecked reaching
/// the shell. `backend: native` is refused until it exists, and auto runs stock.
#[test]
fn jobs_and_alarms_list_and_run_scheduled_work() {
    let (mut s, root, adb, _emulator) = session("work");
    let tools = root.join("sdk/platform-tools");
    let none = run(&mut s, "jobs", json!({})).expect("nothing scheduled");
    assert_eq!((none["count"].as_u64(), none["backend_used"].as_str()), (Some(0), Some("stock")), "{none}");
    std::fs::write(
        tools.join("dumpsys.jobscheduler"),
        "  Registered 2 jobs:\n    JOB #u0a123/7: 1a2b3c4 com.example.app/.SyncJobService\n      Source: uid=u0a123 user=0 pkg=com.example.app\n      JobInfo:\n        PERIODIC: interval=+15m0s0ms flex=+5m0s0ms\n        Required constraints: CHARGING [0x1]\n        Unsatisfied constraints: CHARGING\n    JOB #u0a9/2: 5d6e7f8 com.other.app/.Job\n      Source: uid=u0a9 user=0 pkg=com.other.app\n  Pending queue:\n    Pending #0: 5d6e7f8 #u0a123/7 com.example.app/.SyncJobService\n",
    )
    .expect("jobs dump");
    std::fs::write(
        tools.join("dumpsys.alarm"),
        "  nowELAPSED=1000\n    ELAPSED_WAKEUP #0: Alarm{1f2e3d4 type 2 whenElapsed 61000 com.example.app}\n      tag=*walarm*:com.example.app.SYNC\n      operation=PendingIntent{a1b2c3d: PendingIntentRecord{e4f5 com.example.app broadcastIntent}}\n    RTC #1: Alarm{9 type 1 when 5 com.other.app}\n",
    )
    .expect("alarm dump");
    let all = run(&mut s, "jobs", json!({})).expect("every app's");
    assert_eq!(all["count"], 2, "{all}");
    let mine = run(&mut s, "jobs", json!({"bundle_id": "com.example.app"})).expect("one app's");
    assert_eq!(
        (mine["count"].as_u64(), mine["jobs"][0]["job_id"].as_i64(), mine["jobs"][0]["periodic"].as_bool()),
        (Some(1), Some(7), Some(true))
    );
    assert_eq!(mine["jobs"][0]["unsatisfied_constraints"], json!(["CHARGING"]));
    assert_eq!((mine["jobs"][0]["pending"].as_bool(), mine["jobs"][0]["running"].as_bool()), (Some(true), Some(false)), "{mine}");
    let system = run(&mut s, "jobs", json!({"bundle_id": "android"})).expect("a dotless system package is a package");
    assert_eq!(system["count"], 0, "{system}");
    let alarms = run(&mut s, "alarms", json!({"bundle_id": "com.example.app", "backend": "stock"})).expect("alarms");
    assert_eq!((alarms["count"].as_u64(), alarms["alarms"][0]["trigger_in_ms"].as_i64()), (Some(1), Some(60_000)), "{alarms}");
    assert_eq!(alarms["alarms"][0]["wakeup"], true);
    assert_eq!(run(&mut s, "alarms", json!({})).expect("alarms")["count"], json!(2));

    let ran = run(&mut s, "jobs", json!({"bundle_id": "com.example.app", "run": 7})).expect("run");
    assert_eq!(
        (ran["ran"].as_bool(), ran["forced"].as_bool(), ran["backend_used"].as_str()),
        (Some(true), Some(false), Some("stock")),
        "{ran}"
    );
    let forced = run(&mut s, "jobs", json!({"bundle_id": "com.example.app", "run": 8, "force": true})).expect("forced");
    assert_eq!(forced["forced"], true);
    let calls = adb.calls();
    assert!(calls.iter().any(|c| c == "shell cmd jobscheduler run com.example.app 7"), "{calls:?}");
    assert!(calls.iter().any(|c| c == "shell cmd jobscheduler run -f com.example.app 8"), "{calls:?}");

    let e = run(&mut s, "jobs", json!({"bundle_id": "com.example.app", "run": 9})).expect_err("exit 0 but refused");
    assert!(e.contains("force: true"), "{e}");
    let e = run(&mut s, "jobs", json!({"bundle_id": "com.missing.app", "run": 1})).expect_err("no package");
    assert!(e.contains("not installed"), "{e}");
    let e = run(&mut s, "jobs", json!({"run": 7})).expect_err("no app");
    assert!(e.contains("bundle_id"), "{e}");
    let e = run(&mut s, "jobs", json!({"force": true})).expect_err("nothing to force");
    assert!(e.contains("run"), "{e}");
    let e = run(&mut s, "jobs", json!({"bundle_id": "x; reboot", "run": 1})).expect_err("refused name");
    assert!(!adb.calls().iter().any(|c| c.contains("reboot")), "{e}");
    let e = run(&mut s, "jobs", json!({"bundle_id": "com.example.app", "run": "7"})).expect_err("not an id");
    assert!(e.contains("whole number"), "{e}");
    // An app's WorkManager answers through the log; its job is run in its namespace.
    std::fs::write(
        tools.join("dumpsys.jobscheduler"),
        "  Registered 1 jobs:\n  JOB androidx.work.systemjobscheduler:u0a123/7: 9404f21 @androidx.work.systemjobscheduler@com.example.app/androidx.work.impl.background.systemjob.SystemJobService\n    Source: uid=u0a123 user=0 pkg=com.example.app\n",
    )
    .expect("jobs dump");
    std::fs::write(
        tools.join("logcat.work"),
        "I/WM-DiagnosticsWrkr(10123: 70): a6f58c17-cc65-4c13-87c1-b9dab378dca6\t com.example.SyncWorker\t 7\t ENQUEUED\t null\t sync\t\n",
    )
    .expect("log");
    let named = run(&mut s, "jobs", json!({"bundle_id": "com.example.app"})).expect("list");
    assert_eq!(named["jobs"][0]["worker_class"], "com.example.SyncWorker", "{named}");
    let workers = run(&mut s, "jobs", json!({"bundle_id": "com.example.app", "workers": true})).expect("workers");
    assert_eq!((&workers["count"], &workers["workers"][0]["job_id"]), (&json!(1), &json!(7)), "{workers}");
    let ran =
        run(&mut s, "jobs", json!({"bundle_id": "com.example.app", "run_worker": "SyncWorker", "force": true})).expect("run worker");
    assert_eq!((&ran["job_id"], &ran["worker"]["state"], &ran["forced"]), (&json!(7), &json!("ENQUEUED"), &json!(true)), "{ran}");
    let calls = adb.calls();
    let want = "shell cmd jobscheduler run -f -n 'androidx.work.systemjobscheduler' com.example.app 7";
    assert!(calls.iter().any(|c| c == want), "{calls:?}");
    for (p, says) in [
        (json!({"workers": true}), "bundle_id"),
        (json!({"bundle_id": "com.example.app", "run": 7, "run_worker": "a"}), "not both"),
        (json!({"bundle_id": "com.example.app", "namespace": "a"}), "go with"),
        (json!({"bundle_id": "com.example.app", "run_worker": "Nope"}), "no WorkManager work named"),
    ] {
        let e = run(&mut s, "jobs", p).expect_err(says);
        assert!(e.contains(says), "{e}");
    }
    let e = run(&mut s, "alarms", json!({"fire": true})).expect_err("no fire");
    assert!(e.contains("can't be fired"), "{e}");
    for method in ["jobs", "alarms"] {
        let e = run(&mut s, method, json!({"backend": "native"})).expect_err("no native");
        assert!(e.contains("native"), "{e}");
    }
    let _ = std::fs::remove_dir_all(root);
}

/// `screen_awake`'s native path (#2463): the settings `svc power stayon` and the timeout are,
/// written and put back through the agent with no `svc`, which it can't run.
#[test]
fn screen_awake_native_writes_the_settings_through_the_agent() {
    let (mut s, root, adb, _emulator, agent) = agent_session_on("awake-native", "awake-native");
    let run = |s: &mut Session, method: &str, p: Value| run_on("awake-native", s, method, p);
    let key = crate::lease::device_key(&mut s, &json!({"device": "awake-native", "platform": "android"})).expect("key");
    crate::awake::own_key_for_test(&key);
    run(&mut s, "settings", json!({"action": "put", "namespace": "system", "key": "screen_off_timeout", "value": "60000"}))
        .expect("60 s");
    let on = run(&mut s, "screen_awake", json!({"on": true})).expect("on");
    assert_eq!((&on["backend_used"], &on["on"], &on["stay_on_while_plugged_in"]), (&json!("native"), &json!(true), &json!(15)), "{on}");
    assert_eq!(on["prior"], json!({"stay_on_while_plugged_in": 0, "screen_timeout_ms": 60000}), "{on}");
    let read = run(&mut s, "screen_awake", json!({"backend": "native"})).expect("read");
    assert_eq!((&read["on"], &read["screen_timeout_ms"]), (&json!(true), &json!(2_147_483_647)), "{read}");
    let off = run(&mut s, "screen_awake", json!({"on": false})).expect("off");
    assert_eq!(
        (&off["on"], &off["screen_timeout_ms"], &off["backend_used"]),
        (&json!(false), &json!(60000), &json!("native")),
        "{off}"
    );
    assert!(agent.requests.lock().expect("requests").iter().all(|r| r["op"] != "svc"), "settings only");
    assert!(!adb.calls().iter().any(|c| c.contains("svc power")), "{:?}", adb.calls());
    let _ = std::fs::remove_dir_all(root);
}

/// A server that exits puts back what its `screen_awake` replaced (#2463), with no lease and
/// under one that outlives it; the `appearance` of a lease that outlives it stays.
#[test]
fn an_exit_puts_back_screen_awake_whoever_holds_the_device() {
    let (mut s, root, adb, _emulator, _agent) = agent_session_on("awake-exit", "awake-exit");
    let run = |s: &mut Session, method: &str, p: Value| run_on("awake-exit", s, method, p);
    let key = crate::lease::device_key(&mut s, &json!({"device": "awake-exit", "platform": "android"})).expect("key");
    crate::awake::own_key_for_test(&key);
    let tools = root.join("sdk/platform-tools");
    std::fs::write(tools.join("screen_timeout"), "60000\n").expect("60 s");
    let row = |name: &str| std::fs::read_to_string(tools.join(name)).unwrap_or_default().trim().to_owned();
    for lease in [None, Some(json!({"action": "acquire", "owner": "o", "ttl_s": 600, "persist": true}))] {
        let owner = lease.as_ref().map(|_| "o");
        if let Some(lease) = lease {
            run(&mut s, "device_lease", lease).expect("lease");
            run(&mut s, "appearance", json!({"mode": "dark", "owner": owner})).expect("dark");
        }
        run(&mut s, "screen_awake", json!({"on": true, "backend": "stock", "owner": owner})).expect("on");
        assert_eq!((row("stay_on"), row("screen_timeout")), ("15".into(), "2147483647".into()));
        let rows = crate::awake::put_back_at_exit(&mut s, |k| k == key);
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert!(rows[0]["error"].is_null(), "{rows:?} {:?}", adb.calls());
        assert_eq!((row("stay_on"), row("screen_timeout")), ("0".into(), "60000".into()), "{owner:?}");
        assert!(crate::awake::put_back_at_exit(&mut s, |k| k == key).is_empty(), "once");
    }
    assert_eq!(row("shims/night"), "yes", "the lease goes on, and its appearance with it");
    run(&mut s, "device_lease", json!({"action": "release", "owner": "o"})).expect("release");
    let _ = std::fs::remove_dir_all(root);
}

/// `settings`' native path (#2603): each action goes to the settings agent as one request line
/// for the provider's user (`current` is -2), with no `adb shell settings`, and answers in the
/// same shape as stock; put and delete read the key back through it.
#[test]
fn settings_native_goes_through_the_agent_with_stocks_shape() {
    let (mut s, root, adb, _emulator, agent) = agent_session("settings-native");
    let put =
        run(&mut s, "settings", json!({"action": "put", "namespace": "secure", "key": "simee_t", "value": "a\nb", "user": "current"}))
            .expect("put");
    assert_eq!(put["backend_used"], "native", "auto prefers native: {put}");
    assert_eq!((&put["key"], &put["value"], &put["user"]), (&json!("simee_t"), &json!("a\nb"), &json!("current")), "{put}");
    let get =
        run(&mut s, "settings", json!({"action": "get", "namespace": "secure", "key": "simee_t", "backend": "native"})).expect("get");
    assert_eq!(get["value"], "a\nb", "{get}");
    let list = run(&mut s, "settings", json!({"action": "list", "namespace": "secure"})).expect("list");
    assert_eq!((&list["count"], &list["settings"]["simee_t"]), (&json!(1), &json!("a\nb")), "a multi-line value stays one row: {list}");
    let del = run(&mut s, "settings", json!({"action": "delete", "namespace": "secure", "key": "simee_t"})).expect("delete");
    assert_eq!((&del["value"], &del["deleted"]), (&Value::Null, &json!(true)), "{del}");
    let again = run(&mut s, "settings", json!({"action": "delete", "namespace": "secure", "key": "simee_t"})).expect("again");
    assert_eq!(again["deleted"], false, "{again}");
    let ops: Vec<String> =
        agent.requests.lock().expect("requests").iter().map(|r| format!("{} {} {}", r["op"], r["ns"], r["user"])).collect();
    assert_eq!(ops[..2], [r#""put" "secure" -2"#, r#""get" "secure" -2"#], "put, then its read-back, for the current user");
    assert_eq!(ops.len(), 8, "put+get, get, list, delete+get twice: {ops:?}");
    assert!(agent.requests.lock().expect("requests").iter().all(|r| r["v"] == sim_android::settings_agent::version()));
    assert!(!adb.calls().iter().any(|c| c.contains("settings ")), "no adb shell settings: {:?}", adb.calls());
    let _ = std::fs::remove_dir_all(root);
}

/// `connectivity` (#2445) answers through `backend::run` on the stock path (the fake adb's shell
/// has no `svc`, so every reading is null), names the path that ran, and refuses a bad toggle
/// before the device; the native path is simee's adb client, which the fake emulator runs no
/// adbd for, so it fails reaching the guest rather than answering from another path.
#[test]
fn connectivity_answers_by_either_backend() {
    let (mut s, root, _adb, _emulator) = session("connectivity");
    let out = run(&mut s, "connectivity", json!({"backend": "stock"})).expect("stock");
    assert_eq!(out["backend_used"], "stock", "{out}");
    assert_eq!(out["airplane"], Value::Null, "the fake guest has no settings: {out}");
    assert_eq!(out["commands"], json!([]));
    let e = run(&mut s, "connectivity", json!({"wifi": "on"})).expect_err("not a boolean");
    assert_eq!(e, "`wifi` must be true or false, not \"on\"");
    let e = run(&mut s, "connectivity", json!({"backend": "fast"})).expect_err("not a backend");
    assert!(e.contains("auto|native|stock") || e.contains("backend"), "{e}");
    let _ = std::fs::remove_dir_all(root);
}

/// [`session`] on a host that can't supply simee's guest agent (its dex is missing), so
/// `auto` runs stock and says why.
fn agentless_session(tag: &str) -> (Session, sim_core::scratch::Scratch, FakeAdb, FakeEmulator) {
    session_with(tag, |android, _| android.settings_agent_dex = Some(android.env.avd_home.with_file_name("no-such-agent.dex")))
}

/// `intent` (#2440): each kind's `am` command line reaches adb with every value quoted, the
/// answer reads what `am` printed, and an `am` error is an error. Where the host can't supply
/// the guest agent, native is refused before the device and auto runs stock and says why.
#[test]
fn intent_sends_start_broadcast_and_service_over_adb() {
    let (mut s, root, adb, _emulator) = agentless_session("intent");
    let sent = |needle: &str| adb.calls().into_iter().filter(|c| c.contains(needle)).collect::<Vec<_>>();
    let b = run(
        &mut s,
        "intent",
        json!({"kind": "broadcast", "action": "com.example.PING", "bundle_id": "com.example.app", "flags": ["RECEIVER_FOREGROUND"], "user": "all",
            "extras": {"s": "it's", "i": 3, "l": 5000000000i64, "b": true, "n": null, "f": 1.5, "u": {"type": "uri", "value": "content://x/1"},
                "a": [1, 2], "sa": ["x,y", "z"]}}),
    )
    .expect("broadcast");
    assert_eq!(
        (b["kind"].as_str(), b["result"].as_i64(), b["backend_used"].as_str()),
        (Some("broadcast"), Some(0), Some("stock")),
        "{b}"
    );
    let call = &sent("am broadcast")[0];
    for part in [
        "-a 'com.example.PING'",
        "-p 'com.example.app'",
        "--es 's' 'it'\\''s'",
        "--ei 'i' '3'",
        "--el 'l' '5000000000'",
        "--ez 'b' 'true'",
        "--esn 'n'",
        "--ef 'f' '1.5'",
        "--eu 'u' 'content://x/1'",
        "--eia 'a' '1,2'",
        "--esa 'sa' 'x\\,y,z'",
        "-f '268435456'",
        "--user 'all'",
    ] {
        assert!(call.contains(part), "{part} missing from {call}");
    }
    let start = run(&mut s, "intent", json!({"action": "android.intent.action.VIEW", "data": "https://example.com/"})).expect("start");
    assert_eq!(
        (start["kind"].as_str(), start["intent"].as_str().is_some_and(|i| i.contains("dat=https://example.com/"))),
        (Some("start"), true)
    );
    let wait = run(&mut s, "intent", json!({"component": "com.example.app/.MainActivity", "wait": true})).expect("wait");
    assert_eq!((wait["status"].as_str(), wait["total_time_ms"].as_u64()), (Some("ok"), Some(812)), "{wait}");
    let svc = run(&mut s, "intent", json!({"kind": "service", "component": "com.example.app/.Sync"})).expect("service");
    assert_eq!(svc["intent"], "Intent { cmp=com.example.app/.Sync }");

    // #4966: who would take a link, with nothing sent.
    let starts = sent("am start").len();
    let link = json!({"action": "android.intent.action.VIEW", "data": "https://two.example/", "dry_run": true});
    let dry = run(&mut s, "intent", link).expect("dry run");
    assert_eq!(
        (dry["handlers"].as_array().map(Vec::len), &dry["chooser"], &dry["backend_used"]),
        (Some(2), &json!(true), &json!("stock"))
    );
    assert_eq!(sent("am start").len(), starts, "a dry run starts nothing");
    let gone = run(&mut s, "intent", json!({"kind": "service", "component": "com.example.app/.Gone"})).expect_err("no service");
    assert!(gone.contains("no service started"), "{gone}");
    let denied = run(&mut s, "intent", json!({"kind": "broadcast", "action": "x.FAIL"})).expect_err("protected");
    assert!(denied.contains("Permission Denial"), "{denied}");
    let n = adb.calls().len();
    let e = run(&mut s, "intent", json!({"kind": "start"})).expect_err("names nothing");
    assert!(e.contains("names nothing"), "{e}");
    let e = run(&mut s, "intent", json!({"action": "a.B", "backend": "native"})).expect_err("no agent");
    assert!(e.contains("settings agent"), "{e}");
    assert_eq!(adb.calls().len(), n, "a refused call reached no device");
    let auto = run(&mut s, "intent", json!({"kind": "start", "action": "a.B", "backend": "auto"})).expect("auto");
    assert_eq!(auto["backend_used"], "stock");
    assert!(auto["fallback_reason"].as_str().is_some_and(|r| r.contains("settings agent")), "{auto}");
    let _ = std::fs::remove_dir_all(root);
}

/// `app_links` (#2440): get reads the report; set, verify and reset run their `pm` command and
/// answer the links as they read afterwards; a package `pm` doesn't know is an error.
#[test]
fn app_links_get_set_verify_and_reset_over_pm() {
    let (mut s, root, adb, _emulator) = agentless_session("applinks");
    let links = |out: &Value| out["links"].clone();
    let got = run(&mut s, "app_links", json!({"bundle_id": "com.example.app", "action": "get"})).expect("get");
    assert_eq!(links(&got)["domains"], json!([{"domain": "example.com", "state": "none"}]), "{got}");
    assert_eq!(links(&got)["users"][0]["link_handling_allowed"], json!(true));
    assert_eq!(got["backend_used"], "stock");

    let set = run(
        &mut s,
        "app_links",
        json!({"bundle_id": "com.example.app", "action": "set", "domains": ["example.com"], "state": "approved"}),
    )
    .expect("set");
    assert_eq!(links(&set)["domains"][0]["state"], "2", "{set}");
    assert!(
        adb.calls().iter().any(|c| c.contains("pm set-app-links --package 'com.example.app' 2 'example.com'")),
        "{:?}",
        adb.calls()
    );
    let sel = run(
        &mut s,
        "app_links",
        json!({"bundle_id": "com.example.app", "action": "set", "domains": ["example.com"], "state": "selected"}),
    )
    .expect("select");
    assert_eq!(links(&sel)["users"][0]["enabled"], json!(["example.com"]), "{sel}");
    let verify = run(&mut s, "app_links", json!({"bundle_id": "com.example.app", "action": "verify"})).expect("verify");
    assert_eq!(links(&verify)["domains"][0]["state"], "verified", "{verify}");
    let reset = run(&mut s, "app_links", json!({"bundle_id": "com.example.app", "action": "reset"})).expect("reset");
    assert_eq!(links(&reset)["domains"][0]["state"], "none", "{reset}");
    assert_eq!(links(&reset)["users"][0]["enabled"], json!(["none.example"]));

    let e = run(&mut s, "app_links", json!({"bundle_id": "com.nope", "action": "get"})).expect_err("unknown package");
    assert!(e.contains("unknown package"), "{e}");
    let e = run(&mut s, "app_links", json!({"bundle_id": "com.example.app", "action": "set"})).expect_err("state missing");
    assert!(e.contains("needs a `state`"), "{e}");
    let e =
        run(&mut s, "app_links", json!({"bundle_id": "com.example.app", "action": "get", "backend": "native"})).expect_err("no agent");
    assert!(e.contains("settings agent"), "{e}");
    let _ = std::fs::remove_dir_all(root);
}

/// `intent`'s native path (#2617): the intent goes to the guest agent as typed fields (no `am`
/// line, nothing quoted), answers in stock's shape with the call it made as its `command`,
/// and the agent's refusals read as `am`'s errors. `auto` prefers it.
#[test]
fn intent_native_goes_through_the_agent_with_stocks_shape() {
    let (mut s, root, adb, _emulator, agent) = agent_session("intent-native");
    // The fake device is API 36: a broadcast's receivers' result can't be read natively there,
    // so auto runs stock and says why, and native refuses before the device.
    let b = run(&mut s, "intent", json!({"kind": "broadcast", "action": "com.example.PING"})).expect("broadcast");
    assert_eq!(b["backend_used"], "stock", "{b}");
    assert!(b["fallback_reason"].as_str().is_some_and(|r| r.contains("API 34")), "{b}");
    let e = run(&mut s, "intent", json!({"kind": "broadcast", "action": "com.example.PING", "backend": "native"}))
        .expect_err("native broadcast on 36");
    assert!(e.contains("API 34"), "{e}");
    assert!(agent.requests.lock().expect("requests").is_empty(), "no broadcast reached the agent");
    let b = run(
        &mut s,
        "intent",
        json!({"kind": "service", "component": "com.example.app/.Sync", "extras": {"s": "it's; rm -rf /", "l": 5000000000i64}, "user": "all"}),
    )
    .expect("service");
    assert_eq!((b["backend_used"].as_str(), b["kind"].as_str()), (Some("native"), Some("service")), "{b}");
    let sent = agent.requests.lock().expect("requests")[0].clone();
    assert_eq!(
        (&sent["op"], &sent["user"], &sent["v"]),
        (&json!("intent"), &json!(-1), &json!(sim_android::settings_agent::version()))
    );
    assert!(
        sent["extras"].as_array().expect("extras").contains(&json!({"key": "s", "type": "string", "value": "it's; rm -rf /"})),
        "{sent}"
    );
    let wait = run(&mut s, "intent", json!({"component": "com.example.app/.Main", "wait": true, "backend": "native"})).expect("wait");
    assert_eq!(
        (wait["status"].as_str(), wait["launch_state"].as_str(), wait["total_time_ms"].as_u64(), wait["activity"].as_str()),
        (Some("ok"), Some("COLD"), Some(812), Some("com.example.app/.Main")),
        "{wait}"
    );
    let svc = run(&mut s, "intent", json!({"kind": "service", "component": "com.example.app/.Sync"})).expect("service");
    assert_eq!(svc["intent"], "Intent { cmp=com.example.app/.Sync }");
    let gone = run(&mut s, "intent", json!({"kind": "service", "component": "com.example.app/.Gone"})).expect_err("no service");
    assert!(gone.ends_with("Error: Not found; no service started."), "{gone}");
    let gone = run(&mut s, "intent", json!({"component": "com.example.app/.Gone"})).expect_err("no class");
    assert!(gone.contains("Activity class {com.example.app/.Gone} does not exist."), "{gone}");
    let n = adb.calls().iter().filter(|c| c.contains("am ")).count();
    assert_eq!(n, 1, "only the API 36 broadcast ran adb shell am: {:?}", adb.calls());
    // A dry run (#4966) asks the package service, and answers as stock does.
    agent.shell_through(&root.join("sdk/platform-tools/adb"));
    let ask = |s: &mut Session, backend: &str| {
        let link = json!({"action": "android.intent.action.VIEW", "data": "https://two.example/", "dry_run": true, "backend": backend});
        let mut v = run(s, "intent", link).expect("dry run");
        assert_eq!(v["backend_used"].take(), backend);
        v
    };
    assert_eq!(ask(&mut s, "native"), ask(&mut s, "stock"));
    let _ = std::fs::remove_dir_all(root);
}

/// `app_links`' native path (#2617): get reads `DomainVerificationManager` through the agent
/// into stock's report; set to verified goes there too; a user's selection (shell lacks its
/// permission), verify and reset fall back to stock under auto and are refused under native,
/// before the device.
#[test]
fn app_links_native_reads_through_the_agent_and_falls_back_for_pms_alone() {
    let (mut s, root, _adb, _emulator, agent) = agent_session("applinks-native");
    let got = run(&mut s, "app_links", json!({"bundle_id": "com.example.app", "action": "get", "user": 0})).expect("get");
    assert_eq!(got["backend_used"], "native", "{got}");
    assert_eq!(got["links"]["domains"], json!([{"domain": "example.com", "state": "verified"}]), "{got}");
    assert_eq!(
        got["links"]["users"],
        json!([{"user": 0, "link_handling_allowed": true, "enabled": [], "disabled": ["example.com", "none.example"]}]),
        "{got}"
    );
    assert_eq!(got["links"]["signatures"], json!(["1A:2B"]));
    let set = run(
        &mut s,
        "app_links",
        json!({"bundle_id": "com.example.app", "action": "set", "domains": ["example.com"], "state": "verified", "backend": "native"}),
    )
    .expect("verified");
    assert_eq!(set["commands"][0], "DomainVerificationManager.setDomainVerificationStatus", "{set}");
    let sel = run(
        &mut s,
        "app_links",
        json!({"bundle_id": "com.example.app", "action": "set", "domains": ["example.com"], "state": "selected"}),
    )
    .expect("selected");
    assert_eq!(sel["backend_used"], "stock", "{sel}");
    assert!(sel["fallback_reason"].as_str().is_some_and(|r| r.contains("UPDATE_DOMAIN_VERIFICATION_USER_SELECTION")), "{sel}");
    let n = agent.requests.lock().expect("requests").len();
    let e =
        run(&mut s, "app_links", json!({"bundle_id": "com.example.app", "action": "reset", "backend": "native"})).expect_err("pm only");
    assert!(e.contains("pm reset-app-links"), "{e}");
    assert_eq!(agent.requests.lock().expect("requests").len(), n, "refused before the device");
    let e = run(&mut s, "app_links", json!({"bundle_id": "com.nope", "action": "get", "backend": "native"})).expect_err("unknown");
    assert!(e.contains("unknown package com.nope"), "{e}");
    let _ = std::fs::remove_dir_all(root);
}

/// `install`'s options (#2441) on the stock path: each becomes its `adb install` flag, several
/// files `install-multiple`, `existing` `pm install-existing`; a refused downgrade says how to
/// allow it; what can't combine is refused before anything runs. `native` needs simee's own
/// adb client, which this session lacks (`SIMEE_ADB=binary`, as the fake pins): it is refused.
/// Both paths against one guest are [`install_agrees_on_both_backends`]; the native session
/// itself is tested in `sim_android::install` against a fake device.
#[test]
fn install_runs_by_either_backend() {
    let (mut s, root, adb, _emulator) = session("install-options");
    let (a, b, down) = (root.join("a.apk"), root.join("b.apk"), root.join("downgrade.apk"));
    for f in [&a, &b, &down] {
        std::fs::write(f, b"PK").expect("apk");
    }
    let out =
        run(&mut s, "install", json!({"path": a, "downgrade": true, "grant_all": true, "test": true, "user": 10, "backend": "stock"}))
            .expect("options");
    assert_eq!(out, json!({"installed": [a], "backend_used": "stock"}));
    let out = run(&mut s, "install", json!({"path": a, "paths": [b], "backend": "stock"})).expect("splits");
    assert_eq!(out["installed"], json!([a, b]));
    let out = run(&mut s, "install", json!({"existing": "com.example.app", "user": "10", "backend": "stock"})).expect("existing");
    assert_eq!(out, json!({"existing": "com.example.app", "user": "10", "backend_used": "stock"}));
    let calls = adb.calls();
    let tail = &calls[calls.len() - 3..];
    assert_eq!(tail[0], format!("install -r -d -g -t --user 10 {}", a.display()));
    assert_eq!(tail[1], format!("install-multiple -r {} {}", a.display(), b.display()));
    assert_eq!(tail[2], "shell pm install-existing --user 10 com.example.app");

    // One app's data cleared by its id, with no build (#5513).
    let out = run(&mut s, "install", json!({"existing": "com.example.app", "reset_data": true, "backend": "stock"})).expect("cleared");
    assert_eq!(
        (&out["existing"], &out["reset_data"], &out["skipped"]),
        (&json!("com.example.app"), &json!(true), &json!(false)),
        "{out}"
    );
    let calls = adb.calls();
    let at = |c: &str| calls.iter().rposition(|x| x == c).unwrap_or_else(|| panic!("{c}: {calls:?}"));
    assert!(at("shell pm install-existing com.example.app") < at("shell pm clear --user 0 com.example.app"));

    let e = run(&mut s, "install", json!({"path": down, "backend": "stock"})).expect_err("downgrade refused");
    assert!(e.contains("downgrade refused") && e.contains("`downgrade: true`"), "{e}");
    let e = run(&mut s, "install", json!({"path": a, "backend": "native"})).expect_err("no client");
    assert!(e.contains("no simee adb client"), "{e}");
    let before = adb.calls().len();
    for (p, why) in [
        (json!({"existing": "com.a.b", "path": a}), "takes no `path`"),
        (json!({"existing": "com.a.b", "grant_all": true}), "`user` only"),
        (json!({"existing": "com.a.b", "if_changed": true, "reset_data": true}), "has none of"),
        (json!({"existing": "com.a.b", "user": 10, "reset_data": true}), "user 0"),
        (json!({"path": a, "user": "me"}), "user id"),
        (json!({"path": a, "downgrade": "yes"}), "true or false"),
        (json!({"path": root.join("x.aab"), "paths": [a]}), "installs alone"),
        (json!({"path": root.join("x.apks"), "user": 10}), "every user"),
        (json!({"path": a, "bundle": {"modules": ["m"]}}), "takes an .aab or .apks"),
        (json!({"path": root.join("x.apks"), "bundle": {"local_testing": true}}), "take an .aab"),
        (json!({"path": a, "user": 10, "allow_destructive_recovery": true}), "every user"),
        (json!({"existing": "com.a.b", "signing_sha256": ["ab"]}), "SHA-256"),
        (json!({"path": a, "paths": "b.apk"}), "must be a list of strings"),
    ] {
        let e = run(&mut s, "install", p.clone()).expect_err("refused");
        assert!(e.contains(why), "{p}: {e}");
    }
    assert_eq!(adb.calls().len(), before, "nothing reached the device");
    std::fs::remove_dir_all(root).ok();
}

/// An APK of `com.example.app` that runs from API 35, with one arm64 library aligned for 4 KB pages.
fn checked_apk(cert: Option<&[u8]>) -> Vec<u8> {
    use sim_core::axml::testing::Value::{Int, Text};
    let manifest: &[(&str, &[_])] = &[
        ("manifest", &[("package", Text("com.example.app")), ("android:versionCode", Int(1))]),
        ("uses-sdk", &[("android:minSdkVersion", Int(35))]),
    ];
    let library = sim_core::apk_check::testing::elf(&[4096]);
    sim_core::apk_check::testing::apk(manifest, &[("lib/arm64-v8a/liba.so", &library, true)], cert)
}

/// `apk_check` (#5474) on the files alone and against a device: its properties, and the installed
/// copy's signer, which `app_info`'s reads give.
#[test]
fn apk_check_reads_the_files_and_the_device_when_named() {
    let (mut s, root, adb, _emulator) = session("apk-check");
    let tools = root.join("sdk/platform-tools");
    std::fs::write(tools.join("users.list"), "Users:\n\tUserInfo{0:Owner:c13} running\n").expect("one user");
    let apk = root.join("a.apk");
    std::fs::write(&apk, checked_apk(Some(b"cert"))).expect("apk");
    let codes = |v: &Value| -> Vec<String> {
        v["findings"].as_array().expect("findings").iter().map(|f| f["code"].as_str().expect("code").to_owned()).collect()
    };

    // No device is asked of, though one is running.
    let before = adb.calls().len();
    let out = crate::table::call(&mut crate::Session::default(), "apk_check", &json!({"path": apk})).expect("host");
    assert_eq!((out["verdict"].as_str(), codes(&out)), (Some("may_fail"), vec!["elf_not_16kb_aligned".to_owned()]), "{out}");
    assert_eq!((&out["device"], &out["package"], &out["failure"]), (&Value::Null, &json!("com.example.app"), &Value::Null));
    assert_eq!(out["not_checked"].as_array().map(Vec::len), Some(3), "{out}");
    assert_eq!(adb.calls().len(), before, "no adb");

    std::fs::write(tools.join("apk-check.facts"), "abis=arm64-v8a\napi=35\npage=4096\n").expect("facts");
    let out = run(&mut s, "apk_check", json!({"path": apk})).expect("device");
    assert_eq!((out["verdict"].as_str(), &out["not_checked"]), (Some("nothing_found"), &json!([])), "{out}");
    assert_eq!(out["device"], json!({"api": 35, "abis": ["arm64-v8a"], "page_size": 4096, "installed": false}));

    // An older x86 device that has the app with another key.
    std::fs::write(tools.join("apk-check.facts"), "abis=x86\napi=30\npage=4096\n").expect("facts");
    std::fs::write(tools.join("base.apk"), sim_core::apk_sign::testing::signed_apk(b"another")).expect("installed");
    let out = run(&mut s, "apk_check", json!({"path": apk})).expect("device");
    assert_eq!(codes(&out), ["no_matching_abi", "min_sdk_too_high", "installed_signer_mismatch"], "{out}");
    let failure = crate::failure::of("apk_check", &json!({}), &out).expect("it can't be installed");
    assert!(failure.contains("no_matching_abi"), "{failure}");

    std::fs::write(root.join("junk.apk"), b"PK").expect("junk");
    for (p, why) in [
        (json!({}), "`path`"),
        (json!({"path": root.join("a.aab")}), "bundletool"),
        (json!({"path": root.join("none.apk")}), "none.apk"),
        (json!({"path": root.join("junk.apk")}), "ZIP"),
    ] {
        let e = run(&mut s, "apk_check", p.clone()).expect_err("refused");
        assert!(e.contains(why), "{p}: {e}");
    }
    std::fs::remove_dir_all(root).ok();
}

/// A refused `install` carries what `apk_check` finds (#5474), and only then: a good install, a file
/// it can't read and an install that never reached the package manager answer as they did.
#[test]
fn a_refused_install_says_what_apk_check_finds() {
    let (mut s, root, adb, _emulator) = session("apk-check-install");
    let tools = root.join("sdk/platform-tools");
    std::fs::write(tools.join("apk-check.facts"), "abis=x86\napi=30\npage=4096\n").expect("facts");
    let (good, down) = (root.join("a.apk"), root.join("downgrade.apk"));
    for f in [&good, &down] {
        std::fs::write(f, checked_apk(None)).expect("apk");
    }
    let install = |s: &mut Session, path: &std::path::Path| run(s, "install", json!({"path": path, "backend": "stock"}));
    let e = install(&mut s, &down).expect_err("refused");
    let (refusal, found) = e.split_once("\napk_check: ").expect("findings");
    assert!(refusal.contains("downgrade refused"), "the package manager's error comes first: {e}");
    for code in ["no_matching_abi", "min_sdk_too_high", "unsigned"] {
        assert!(found.contains(&format!("({code}, {})", down.display())), "{code}: {e}");
    }
    assert!(!found.contains("16 KB"), "what shows only when the app runs isn't why: {e}");

    // The device doesn't say what it is: the files alone still tell.
    std::fs::remove_file(tools.join("apk-check.facts")).expect("rm");
    let e = install(&mut s, &down).expect_err("refused");
    assert!(e.contains("(unsigned, ") && !e.contains("no_matching_abi"), "{e}");

    std::fs::write(&down, b"PK").expect("damaged");
    let e = install(&mut s, &down).expect_err("refused");
    assert!(e.contains("downgrade refused") && !e.contains("apk_check"), "{e}");
    let asked = |adb: &FakeAdb| adb.calls().iter().filter(|c| c.contains("getconf")).count();
    let before = asked(&adb);
    assert_eq!(install(&mut s, &good).expect("installed")["installed"], json!([good]), "a finding never stops an install");
    let e = run(&mut s, "install", json!({"path": good, "backend": "native"})).expect_err("no client");
    assert!(!e.contains("apk_check"), "{e}");
    assert_eq!(asked(&adb), before, "neither asked the device anything");
    std::fs::remove_dir_all(root).ok();
}

/// The signing guard and the uninstall that gets past a refusal (#4780).
#[test]
fn install_checks_the_signer_and_recovers_only_when_told() {
    let (mut s, root, adb, _emulator) = session("install-guard");
    let tools = root.join("sdk/platform-tools");
    std::fs::write(
        tools.join("dumpsys.package"),
        "Packages:\n  Package [com.example.app] (a1b2c3d):\n    versionCode=1\n    User 0: ceDataInode=7 installed=true hidden=false\n",
    )
    .expect("dumpsys");
    std::fs::write(tools.join("base.apk"), sim_core::apk_sign::testing::signed_apk(b"cert")).expect("apk");
    let info = run(&mut s, "app_info", json!({"bundle_id": "com.example.app", "backend": "stock"})).expect("info");
    let mine = info["signing"]["certificates"][0]["sha256"].clone();
    let other = "00".repeat(32);
    let (apk, down) = (root.join("a.apk"), root.join("downgrade.apk"));
    for f in [&apk, &down] {
        std::fs::write(f, crate::install_check::test_apk("com.example.app", b"one")).expect("apk");
    }
    let changes = || adb.calls().into_iter().filter(|c| c.starts_with("install") || c.contains("pm uninstall")).collect::<Vec<_>>();

    let e = run(&mut s, "install", json!({"path": apk, "signing_sha256": [other], "backend": "stock"})).expect_err("another key");
    assert!(e.contains("is signed by") && e.contains(&other), "{e}");
    let e = run(&mut s, "uninstall", json!({"bundle_id": "com.example.app", "signing_sha256": [other]})).expect_err("another key");
    assert!(e.contains("left as it is"), "{e}");
    assert_eq!(changes(), Vec::<String>::new(), "nothing changed on the device");
    let out = run(&mut s, "install", json!({"path": apk, "signing_sha256": [mine], "backend": "stock"})).expect("its own key");
    assert_eq!(out["installed"], json!([apk]));
    assert_eq!(out.get("recovered"), None, "{out}");

    // A refused downgrade leaves the app alone unless the call allows the uninstall.
    let before = changes().len();
    run(&mut s, "install", json!({"path": down, "backend": "stock"})).expect_err("refused");
    assert_eq!(changes().len(), before + 1);
    let e = run(&mut s, "install", json!({"path": down, "allow_destructive_recovery": true, "backend": "stock"}))
        .expect_err("the fake refuses this file every time");
    assert!(e.contains("was uninstalled, with its data") && e.contains("INSTALL_FAILED_VERSION_DOWNGRADE"), "{e}");
    let ran = changes()[before + 1..].to_vec();
    assert_eq!(ran[1], "shell pm uninstall com.example.app", "{ran:?}");
    assert_eq!(ran.len(), 3, "install, uninstall, install: {ran:?}");

    let out = run(&mut s, "uninstall", json!({"bundle_id": "com.example.app", "keep_data": true})).expect("kept");
    assert_eq!(out, json!({"data_kept": true}));
    assert_eq!(changes().last().map(String::as_str), Some("shell pm uninstall -k com.example.app"));
    std::fs::remove_dir_all(root).ok();
}

/// `install` both ways against one guest (#4387): native streams the APK into `cmd package
/// install` over simee's adb client (the fake adbd hands the line to the fake adb script's
/// `install`, by the streamed bytes' name), stock runs `adb install -r`. They give the same
/// answer, say which path ran, and refuse a downgrade with the same explanation.
#[test]
fn install_agrees_on_both_backends() {
    let (mut s, root, adb, emulator) = session("install-both");
    // The fake emulator pins the binary because it serves no adbd; this one does. Pinned for
    // this thread only: other tests in the process pin the binary meanwhile.
    sim_android::adb::Mode::pin_thread(sim_android::adb::Mode::Auto);
    let script = root.join("sdk/platform-tools/adb");
    let adbd = emulator.adbd(move |cmd, adbd| {
        let Some(flags) = cmd.strip_prefix("cmd package install ") else { return (Vec::new(), b"unexpected".to_vec(), 1) };
        // The streamed APK names itself: its bytes are its file name.
        let name = adbd.streamed.lock().expect("streamed").last().map(|b| String::from_utf8_lossy(b).into_owned()).unwrap_or_default();
        let mut args: Vec<String> = vec!["install".into()];
        args.extend(flags.split(' ').take_while(|f| *f != "-S").map(String::from));
        args.push(name);
        let out = std::process::Command::new("/bin/sh").arg(&script).args(&args).output().expect("sh");
        (out.stdout, out.stderr, out.status.code().map_or(255, |c| c as u8))
    });
    let (a, down) = (root.join("a.apk"), root.join("downgrade.apk"));
    std::fs::write(&a, b"a.apk").expect("apk");
    std::fs::write(&down, b"downgrade.apk").expect("apk");
    let options = json!({"downgrade": true, "grant_all": true, "user": 10});
    let mut answers = Vec::new();
    for backend in ["native", "stock"] {
        let mut p = json!({"path": a, "backend": backend});
        p.as_object_mut().expect("object").extend(options.as_object().expect("object").clone());
        let mut out = run(&mut s, "install", p).unwrap_or_else(|e| panic!("{backend}: {e}"));
        assert_eq!(out["backend_used"], backend, "{out}");
        out.as_object_mut().expect("object").remove("backend_used");
        answers.push(out);
        let e = run(&mut s, "install", json!({"path": down, "backend": backend})).expect_err("downgrade refused");
        assert!(e.contains("downgrade refused: ") && e.ends_with("(INSTALL_FAILED_VERSION_DOWNGRADE)"), "{backend}: {e}");
    }
    assert_eq!(answers[0], answers[1]);
    assert_eq!(answers[0], json!({"installed": [a]}));
    // Each ran once by its own path, with the same flags: two streams, two `adb install`s.
    assert_eq!(*adbd.shells.lock().expect("shells"), ["cmd package install -r -d -g --user 10 -S 5", "cmd package install -r -S 13"]);
    let calls = adb.calls();
    assert!(calls.contains(&format!("install -r -d -g --user 10 {}", a.display())), "{calls:?}");
    assert!(adbd.files.lock().expect("files").is_empty(), "native pushed nothing");
    // `auto` prefers native.
    let out = run(&mut s, "install", json!({"path": a})).expect("auto");
    assert_eq!(out["backend_used"], "native", "{out}");
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn install_if_changed_skips_the_build_simee_installed_until_it_or_the_device_changes() {
    crate::isolate_for_tests();
    // Its own AVD: the record of what was installed is the device's, in the process's state directory.
    let (mut s, root, adb, _emulator) = session_on("install-if-changed", "install-if-changed", |_, _| {});
    let run = |s: &mut Session, method: &str, p: Value| run_on("install-if-changed", s, method, p);
    let tools = root.join("sdk/platform-tools");
    let dumpsys_for = |when: &str, user0: bool| {
        std::fs::write(
            tools.join("dumpsys.package"),
            format!(
                "Packages:\n  Package [com.example.app] (a1b2c3d):\n    versionCode=1\n    lastUpdateTime=2026-12-10 {when}\n    User 0: ceDataInode=7 installed={user0} hidden=false\n"
            ),
        )
        .expect("dumpsys")
    };
    let dumpsys = |when: &str| dumpsys_for(when, true);
    dumpsys("10:00:00");
    let apk = root.join("app.apk");
    std::fs::write(&apk, crate::install_check::test_apk("com.example.app", b"one")).expect("apk");
    let installs = || adb.calls().iter().filter(|c| c.starts_with("install ")).count();
    let p = json!({"path": apk, "if_changed": true, "backend": "stock"});

    let out = run(&mut s, "install", p.clone()).expect("first");
    assert_eq!((out["skipped"].as_bool(), out["bundle_id"].as_str()), (Some(false), Some("com.example.app")), "{out}");
    assert!(out["reason"].as_str().is_some_and(|r| r.contains("no record")), "{out}");
    assert_eq!(installs(), 1);
    let out = run(&mut s, "install", p.clone()).expect("second");
    assert_eq!(out["skipped"], true, "{out}");
    assert_eq!(installs(), 1, "the identical build isn't copied again");

    // `pm uninstall --user 0` keeps the package's section (installed=false): not a skip.
    dumpsys_for("10:00:00", false);
    let out = run(&mut s, "install", p.clone()).expect("uninstalled for user 0");
    assert!(out["reason"].as_str().is_some_and(|r| r.contains("isn't installed")), "{out}");
    assert_eq!(installs(), 2);
    dumpsys("10:00:00");
    // `user` with `if_changed` is refused before anything reaches the device.
    let e = run(&mut s, "install", json!({"path": apk, "if_changed": true, "user": "10", "backend": "stock"})).expect_err("user");
    assert!(e.contains("`user`"), "{e}");
    assert_eq!(installs(), 2);

    // An install from outside simee moves lastUpdateTime: the record no longer vouches.
    dumpsys("11:00:00");
    assert_eq!(run(&mut s, "install", p.clone()).expect("reinstalled")["skipped"], false);
    assert_eq!(installs(), 3);
    // A rebuild with the same package and version is installed.
    std::fs::write(&apk, crate::install_check::test_apk("com.example.app", b"two")).expect("rebuilt");
    let out = run(&mut s, "install", p.clone()).expect("rebuilt");
    assert!(out["reason"].as_str().is_some_and(|r| r.contains("differs")), "{out}");
    assert_eq!(installs(), 4);

    // reset_data clears the app's data on a skip too.
    let out = run(&mut s, "install", json!({"path": apk, "if_changed": true, "reset_data": true, "backend": "stock"})).expect("reset");
    assert_eq!((out["skipped"].as_bool(), out["reset_data"].as_bool()), (Some(true), Some(true)), "{out}");
    assert_eq!(installs(), 4);
    assert!(adb.calls().iter().any(|c| c == "shell pm clear --user 0 com.example.app"), "{:?}", adb.calls());

    // Without the options the answer is the install's own.
    assert_eq!(
        run(&mut s, "install", json!({"path": apk, "backend": "stock"})).expect("plain"),
        json!({"installed": [apk], "backend_used": "stock"})
    );

    // A plain install records the build too (#4203), so the next `if_changed` skips it; the
    // fake's dumpsys is fixed to this package, so this shares the test's record.
    let before = installs();
    let first = root.join("first.apk");
    std::fs::write(&first, crate::install_check::test_apk("com.example.app", b"three")).expect("first");
    run(&mut s, "install", json!({"path": first, "backend": "stock"})).expect("plain");
    let again = run(&mut s, "install", json!({"path": first, "if_changed": true, "backend": "stock"})).expect("if_changed");
    assert_eq!(again["skipped"], true, "{again}");
    assert_eq!(installs(), before + 1, "only the plain install copied");
    // Pin: a plain install of another build replaces the record.
    run(&mut s, "install", json!({"path": apk, "backend": "stock"})).expect("plain other");
    let out = run(&mut s, "install", json!({"path": first, "if_changed": true, "backend": "stock"})).expect("first again");
    assert_eq!(out["skipped"], false, "{out}");
    std::fs::remove_dir_all(root).ok();
}

/// `key {android_keycode}` (#2437): native presses the scan codes over the console, downs in
/// order and ups in reverse; stock runs `input keyevent|keycombination`; auto falls back to
/// stock for a key emu's keyboard lacks (META), before anything reached the device.
#[test]
fn key_presses_android_keycodes_by_either_path() {
    let (mut s, root, adb, emulator) = session("keycodes");
    let sent =
        || emulator.console.lock().expect("log").iter().filter(|l| l.starts_with("event send EV_KEY")).cloned().collect::<Vec<_>>();
    let out = run(&mut s, "key", json!({"android_keycode": "C", "modifiers": ["CTRL"], "backend": "native"})).expect("native");
    assert_eq!(
        out,
        json!({"keys": ["KEYCODE_CTRL_LEFT", "KEYCODE_C"], "keycodes": [113, 31], "long_press": false, "backend_used": "native"})
    );
    assert_eq!(sent(), ["event send EV_KEY:29:1", "event send EV_KEY:46:1", "event send EV_KEY:46:0", "event send EV_KEY:29:0"]);

    let stock = run(&mut s, "key", json!({"android_keycode": "CTRL+C", "backend": "stock"})).expect("stock");
    assert_eq!(sim_core::backend::parity_diff(&out, &stock, &[]), Vec::<String>::new(), "both paths answer alike");
    assert!(adb.calls().iter().any(|c| c == "shell input keycombination 113 31"), "{:?}", adb.calls());

    let meta = run(&mut s, "key", json!({"android_keycode": "META+A"})).expect("auto");
    assert_eq!(meta["backend_used"], "stock");
    assert!(meta["fallback_reason"].as_str().is_some_and(|r| r.contains("KEYCODE_META_LEFT has no key")), "{meta}");
    assert_eq!(sent().len(), 4, "nothing reached the console for META");
    let e = run(&mut s, "key", json!({"android_keycode": "META+A", "backend": "native"})).expect_err("no meta key");
    assert!(e.contains("META_LEFT"), "{e}");

    run(&mut s, "key", json!({"android_keycode": "KEYCODE_WAKEUP", "backend": "stock"})).expect("wakeup");
    run(&mut s, "key", json!({"android_keycode": 26, "long_press": true, "backend": "stock"})).expect("long press");
    let calls = adb.calls();
    assert!(
        calls.iter().any(|c| c == "shell input keyevent 224") && calls.iter().any(|c| c == "shell input keyevent --longpress 26"),
        "{calls:?}"
    );
    let held =
        run(&mut s, "key", json!({"android_keycode": "POWER", "long_press": true, "hold_ms": 20, "backend": "native"})).expect("held");
    assert_eq!((held["hold_ms"].as_u64(), held["long_press"].as_bool()), (Some(20), Some(true)), "{held}");
    assert_eq!(sent()[4..], ["event send EV_KEY:116:1", "event send EV_KEY:116:0"]);

    let e = run(&mut s, "key", json!({"usage": 40, "backend": "stock"})).expect_err("usage has one path");
    assert!(e.contains("by HID usage"), "{e}");
    let e = run(&mut s, "key", json!({"usage": 40, "hold_ms": 100})).expect_err("hold_ms with usage");
    assert!(e.contains("`hold_ms`") && e.contains("android_keycode"), "{e}");
    let e = run(&mut s, "key", json!({"usage": 40, "android_keycode": "ENTER"})).expect_err("both");
    assert!(e.contains("not both"), "{e}");
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn abis_are_read_over_adb_unless_the_guest_is_frozen_or_down() {
    let boom = || -> Result<(bool, String), String> { panic!("no adb shell for a frozen or stopped guest") };
    let parked = sim_api_engine::android::abis_value(true, true, boom);
    assert_eq!(parked["abis"], Value::Null);
    assert!(parked["abis_note"].as_str().expect("note").contains("unpark"), "{parked}");
    assert_eq!(sim_api_engine::android::abis_value(false, false, boom), json!({"abis": null}));
    let up = sim_api_engine::android::abis_value(true, false, || Ok((true, "x86_64,x86\n\n\n".into())));
    assert_eq!((&up["abis"]["supported"], &up["abis"]["native_bridge"]), (&json!(["x86_64", "x86"]), &json!(false)), "{up}");
    assert!(up["abis"]["note"].is_string());
    assert_eq!(sim_api_engine::android::abis_value(true, false, || Err("closed".into())), json!({"abis": null}));
}

/// `app_info` (#2443) over adb: `dumpsys package` and the base APK's signing block, read in
/// three ranges. Native (#2643) is simee's own adb client, which the fake emulator runs no adbd
/// for: `backend: native` fails reaching the guest rather than answering from another path,
/// and auto falls back to stock (a read) and says why.
#[test]
fn app_info_reads_dumpsys_and_the_signing_block() {
    let (mut s, root, adb, _emulator) = session("appinfo");
    let tools = root.join("sdk/platform-tools");
    std::fs::write(
        tools.join("dumpsys.package"),
        "Activity Resolver Table:\n  Non-Data Actions:\n      android.intent.action.MAIN:\n        8e1f2a3 com.example.app/.MainActivity filter 5a6b7c8\n          Action: \"android.intent.action.MAIN\"\n          Category: \"android.intent.category.LAUNCHER\"\n\nPackages:\n  Package [com.example.app] (a1b2c3d):\n    versionCode=42 minSdk=24 targetSdk=34\n    versionName=1.4.2\n    flags=[ DEBUGGABLE HAS_CODE ]\n    lastUpdateTime=2026-12-02 11:30:00\n",
    )
    .expect("dumpsys");
    std::fs::write(tools.join("base.apk"), sim_core::apk_sign::testing::signed_apk(b"cert")).expect("apk");
    let out = run(&mut s, "app_info", json!({"bundle_id": "com.example.app"})).expect("auto");
    assert_eq!(out["backend_used"], "stock", "{out}");
    assert!(out["fallback_reason"].is_string(), "auto tried native first: {out}");
    let auto = out;
    let out = run(&mut s, "app_info", json!({"bundle_id": "com.example.app", "backend": "stock"})).expect("stock");
    assert_eq!(out["backend_used"], "stock", "{out}");
    assert_eq!(out["signing"], auto["signing"]);
    assert_eq!((out["version"].as_str(), out["build"].as_str(), out["target_sdk"].as_u64()), (Some("1.4.2"), Some("42"), Some(34)));
    assert_eq!(out["debuggable"], true);
    assert_eq!((&out["install_time"], &out["update_time"]), (&Value::Null, &json!("2026-12-02T17:30:00.000Z")), "in UTC: {out}");
    assert_eq!(out["launcher_activities"], json!(["com.example.app/.MainActivity"]));
    assert_eq!(out["signing"]["scheme"], "v3");
    assert_eq!(out["signing"]["certificates"][0]["sha256"].as_str().map(str::len), Some(64));
    let reads = adb.calls().into_iter().filter(|c| c.starts_with("exec-out tail -c")).count();
    assert_eq!(reads, 6, "the end record, the footer and the block, by auto then stock: {:?}", adb.calls());

    // A read that adb cut short says so, instead of an app with no signature (#5894).
    std::fs::write(tools.join("apk-cut"), "").expect("cut");
    let out = run(&mut s, "app_info", json!({"bundle_id": "com.example.app", "backend": "stock"})).expect("cut");
    assert!(out["signing"]["unavailable"].as_str().is_some_and(|w| w.contains("gave 20 of 24 bytes")), "{out}");
    std::fs::remove_file(tools.join("apk-cut")).expect("whole again");

    // An APK signed with v1 alone (#2675): its PKCS#7 file names the signer.
    use sim_core::apk_sign::testing::{fake_cert, v1_apk};
    let (ca, leaf) = (fake_cert(1, "ca"), fake_cert(9, "leaf"));
    std::fs::write(tools.join("base.apk"), v1_apk(&[ca, leaf], 1)).expect("v1 apk");
    let out = run(&mut s, "app_info", json!({"bundle_id": "com.example.app", "backend": "stock"})).expect("v1");
    assert_eq!(out["signing"]["scheme"], "v1", "{out}");
    assert_eq!(out["signing"]["certificates"][0]["sha256"].as_str().map(str::len), Some(64), "{out}");
    assert_eq!(out["signing"]["certificates"].as_array().map(Vec::len), Some(1), "{out}");

    // An APK that isn't a readable ZIP degrades to empty signing with the reason.
    std::fs::write(tools.join("base.apk"), b"not a zip").expect("apk");
    let out = run(&mut s, "app_info", json!({"bundle_id": "com.example.app"})).expect("degraded");
    assert_eq!(out["version"], "1.4.2", "{out}");
    assert_eq!(out["signing"]["scheme"], Value::Null);
    assert_eq!(out["signing"]["certificates"], json!([]));
    assert!(out["signing"]["unavailable"].as_str().is_some_and(|w| w.contains("ZIP")), "{out}");

    let calls = adb.calls().len();
    run(&mut s, "app_info", json!({"bundle_id": "com.example.app", "backend": "native"})).expect_err("no adbd in the fake");
    assert_eq!(adb.calls().len(), calls, "native never runs the adb binary: {:?}", adb.calls());
    let e = run(&mut s, "app_info", json!({"bundle_id": "com.missing.app"})).expect_err("not installed");
    assert!(e.contains("isn't installed"), "{e}");
    let e = run(&mut s, "app_info", json!({"bundle_id": "x; reboot"})).expect_err("refused name");
    assert!(!adb.calls().iter().any(|c| c.contains("reboot")), "{e}");
    let _ = std::fs::remove_dir_all(root);
}

/// The dump of the fake guest's tasks with task 12 in `mode` at `bounds` (a `[l,t][r,b]` rect).
fn dump_with(mode: &str, bounds: &str) -> String {
    format!(
        "Display #0:\n  * Task{{4a1c2d3 #12 type=standard A=10164:com.example.app U=0 mode={mode} sz=1}}\n    bounds={bounds}\n    * Hist  #0: ActivityRecord{{9e8f7a6 u0 com.example.app/.MainActivity t12}}\n  topResumedActivity=ActivityRecord{{9e8f7a6 u0 com.example.app/.MainActivity t12}}\n"
    )
}

/// `wear` (#2523) over adb: ambient reads the power state back, the surfaces are broadcasts
/// whose answers are read, and a bad request never reaches the guest.
#[test]
fn wear_runs_stock_and_reads_the_answers() {
    crate::wear::settle_for_test(Duration::from_millis(300));
    let (mut s, root, adb, _emulators) = wear_session("wear");
    let tools = root.join("sdk/platform-tools");
    let watch = |s: &mut Session, method: &str, p: Value| {
        let mut p = p;
        p["device"] = json!("watch");
        p["platform"] = json!("android");
        call(s, method, &p)
    };
    // A phone is refused before any adb call.
    let before = adb.calls().len();
    let e = run(&mut s, "wear", json!({"ambient": "on"})).expect_err("a phone");
    assert!(e.contains("drives a Wear OS watch") && e.contains("phone"), "{e}");
    assert_eq!(adb.calls().len(), before, "no adb call: {:?}", adb.calls());
    let out = watch(&mut s, "wear", json!({"ambient": "on"})).expect("ambient on");
    assert_eq!(out["backend_used"], "stock", "{out}");
    assert_eq!(out["ambient"], json!({"requested": "on", "wakefulness": "Dozing", "reached": true}), "{out}");
    let out = watch(&mut s, "wear", json!({"ambient": "off"})).expect("ambient off");
    assert_eq!(out["ambient"]["wakefulness"], "Awake", "{out}");
    // A watch that stays awake: the call says it didn't reach ambient, not that it did.
    std::fs::write(tools.join("wear.stuck"), "").expect("stuck");
    std::fs::remove_file(tools.join("wear.wake")).expect("wake");
    let out = watch(&mut s, "wear", json!({"ambient": "on"})).expect("stuck");
    assert_eq!((out["ambient"]["reached"].as_bool(), out["ambient"]["wakefulness"].as_str()), (Some(false), Some("Awake")), "{out}");

    let out = watch(&mut s, "wear", json!({"surface": "tile", "id": "com.example.wear/.TileService"})).expect("tile");
    assert_eq!((out["surface"]["index"].as_u64(), out["surface"]["shown"].as_bool()), (Some(2), Some(true)), "{out}");
    let out = watch(&mut s, "wear", json!({"surface": "watch_face", "id": "com.example.face"})).expect("face");
    assert_eq!(out["surface"]["result"], 1, "{out}");
    let params = json!({"surface": "complication", "id": "com.p/.C", "slot": 0, "type": "short_text", "watch_face": "com.f/.F"});
    watch(&mut s, "wear", params.clone()).expect("complication");
    let log = std::fs::read_to_string(tools.join("wear.log")).expect("wear.log");
    for want in [
        "operation add-tile --ecn component 'com.example.wear/.TileService'",
        "show-tile --ei index 2",
        "set-watchface --es watchFaceId 'com.example.face'",
        "--ecn watchface 'com.f/.F' --ei slot 0 --ei type 3",
    ] {
        assert!(log.contains(want), "{want} in {log}");
    }

    std::fs::write(tools.join("wear.refuse"), "").expect("refuse");
    let e = watch(&mut s, "wear", params.clone()).expect_err("refused");
    assert!(e.contains("result=3") && e.contains("slot is required"), "{e}");
    let mut both = params.clone();
    both["ambient"] = json!("off");
    let e = watch(&mut s, "wear", both).expect_err("refused after ambient");
    assert!(e.contains("slot is required") && e.contains("requested off, wakefulness"), "{e}");
    std::fs::remove_file(tools.join("wear.refuse")).expect("rm");
    std::fs::write(tools.join("wear.old"), "").expect("old");
    let e = watch(&mut s, "wear", json!({"surface": "tile", "id": "com.example.wear/.T"})).expect_err("old");
    assert!(e.contains("no receiver"), "{e}");
    let before = adb.calls().len();
    let e = watch(&mut s, "wear", json!({"surface": "tile", "id": "com.a/.B; reboot"})).expect_err("bad id");
    assert!(e.contains("isn't a component"), "{e}");
    assert!(!adb.calls()[before..].iter().any(|c| c.contains("reboot") || c.contains("broadcast")), "{:?}", adb.calls());
    // What the watch has, and a change it took but ignored.
    std::fs::remove_file(tools.join("wear.old")).expect("rm");
    std::fs::write(
        tools.join("wear.faces"),
        "Wear Service API: watch_faces\nisFallbackWatchFace=false\nactiveWatchFaceComponent=WatchFaceId[com.example.face,null]\nfavoriteId=1\n  All Favorites in Database:\n    id=1 packageName=com.example.face className=_placeholder_\n      ComplicationInfo{mWatchFaceSlotId=11, mProviderComponent=ComponentInfo{com.p/com.p.C}, mDataType=3, mSlotEnabled=true}\n",
    )
    .expect("faces");
    let out = watch(&mut s, "wear", json!({"surface": "watch_face", "action": "list"})).expect("faces");
    assert_eq!(out["surface"]["active"]["package"], "com.example.face", "{out}");
    assert_eq!(out["surface"]["favorites"][0]["slots"][0], json!({"slot": 11, "type": 3, "provider": "com.p/com.p.C"}), "{out}");
    let out = watch(&mut s, "wear", json!({"surface": "watch_face", "id": "com.example.face"})).expect("face");
    assert_eq!(out["surface"]["applied"], true, "{out}");
    let e = watch(&mut s, "wear", json!({"surface": "watch_face", "id": "com.other.face"})).expect_err("ignored");
    assert!(e.contains("still shows com.example.face"), "{e}");
    let on_current = json!({"surface": "complication", "id": "com.p/com.p.C", "slot": 11, "type": "short_text"});
    assert_eq!(watch(&mut s, "wear", on_current).expect("the current face")["surface"]["applied"], true);
    let e = watch(&mut s, "wear", json!({"surface": "complication", "action": "remove", "slot": 11})).expect_err("still there");
    assert!(e.contains("isn't empty"), "{e}");
    watch(&mut s, "wear", json!({"surface": "tile", "action": "remove", "id": "com.example.wear/.TileService"})).expect("remove tile");
    watch(&mut s, "wear", json!({"surface": "tile", "index": 1})).expect("show by place");
    let log = std::fs::read_to_string(tools.join("wear.log")).expect("wear.log");
    for want in [
        "operation set-complication --ecn component 'com.p/com.p.C' --es watchFaceId 'com.example.face' --ei slot 11 --ei type 3",
        "unset-complication --ecn component 'com.p/com.p.C' --es watchFaceId 'com.example.face' --ei slot 11",
        "remove-tile --ecn component 'com.example.wear/.TileService'",
        "show-tile --ei index 1",
    ] {
        assert!(log.contains(want), "{want} in {log}");
    }
    // Nothing asked: the power state is read and nothing changes.
    let out = watch(&mut s, "wear", json!({})).expect("read");
    assert_eq!(out["ambient"], json!({"requested": null, "wakefulness": "Awake", "reached": null}), "{out}");
    let e = watch(&mut s, "wear", json!({"ambient": "on", "backend": "native"})).expect_err("no native");
    assert!(e.contains("native"), "{e}");
    let _ = std::fs::remove_dir_all(root);
}

/// `tasks` (#2483) on both paths: the guest agent's dump of the activity service reads as the
/// stock dump does, so native and stock answer alike, and `auto` takes native.
#[test]
fn tasks_read_the_same_list_through_the_agent_and_adb() {
    let (mut s, root, _adb, _emulator, agent) = agent_session("tasks-native");
    agent.shell_through(&root.join("sdk/platform-tools/adb"));
    let by = |s: &mut Session, backend: &str| {
        let mut out = run(s, "tasks", json!({"backend": backend})).unwrap_or_else(|e| panic!("tasks {backend}: {e}"));
        assert_eq!(out["backend_used"], backend, "{out}");
        out.as_object_mut().expect("object").remove("backend_used");
        out
    };
    let (native, stock) = (by(&mut s, "native"), by(&mut s, "stock"));
    assert_eq!(native, stock);
    assert_eq!((native["count"].as_u64(), native["resumed_task"].as_u64()), (Some(2), Some(12)), "{native}");
    let auto = run(&mut s, "tasks", json!({})).expect("auto");
    assert_eq!(auto["backend_used"], "native", "{auto}");
    let asked = agent.requests.lock().expect("requests").clone();
    assert!(asked.iter().any(|r| r["op"] == "svc" && r["service"] == "activity" && r["args"] == json!(["activities"])), "{asked:?}");
    // The agent's failure is native's error, and auto falls back to adb for a read.
    agent.shell_off();
    let e = run(&mut s, "tasks", json!({"backend": "native"})).expect_err("no guest");
    assert!(e.starts_with("tasks: ") && e.contains("dumpsys activity"), "{e}");
    let auto = run(&mut s, "tasks", json!({})).expect("auto falls back");
    assert_eq!((&auto["backend_used"], &auto["count"]), (&json!("stock"), &json!(2)), "{auto}");
    let _ = std::fs::remove_dir_all(root);
}

/// `tasks` and `window_mode` (#2483) over adb: the list parses, a mode change reads back, and
/// the paths the guest refuses or ignores say so.
#[test]
fn tasks_and_window_mode_run_stock_and_read_the_dump_back() {
    // The two commands that never take wait out the settle window: a short one still shows the
    // fake's instant answer (it reads on the first poll) and the refusals.
    crate::tasks::settle_for_test(Duration::from_millis(300));
    let (mut s, root, adb, _emulator) = session("windowmode");
    let tools = root.join("sdk/platform-tools");
    let out = run(&mut s, "tasks", json!({})).expect("tasks");
    assert_eq!(
        (out["backend_used"].as_str(), out["count"].as_u64(), out["resumed_task"].as_u64()),
        (Some("stock"), Some(2), Some(12)),
        "{out}"
    );
    assert_eq!(out["tasks"][0]["activities"][0]["component"], "com.example.app/.MainActivity");

    // Freeform: the settings go on, the start takes, the resize shows.
    std::fs::write(tools.join("activities.mode5"), dump_with("freeform", "[0,0][1080,2400]")).expect("mode5");
    std::fs::write(tools.join("activities.resized"), dump_with("freeform", "[100,200][700,900]")).expect("resized");
    let bounds = json!({"left": 100, "top": 200, "right": 700, "bottom": 900});
    let out =
        run(&mut s, "window_mode", json!({"bundle_id": "com.example.app", "mode": "freeform", "bounds": bounds})).expect("freeform");
    assert_eq!(
        (out["task"].as_u64(), out["windowing_mode"].as_str(), out["changed"].as_bool()),
        (Some(12), Some("freeform"), Some(true)),
        "{out}"
    );
    assert_eq!(out["bounds"], bounds);
    assert_eq!(out["settings_before"]["enable_freeform_support"], Value::Null, "{out}");
    assert_eq!(out["restore"][0], json!({"action": "delete", "namespace": "global", "key": "enable_freeform_support"}), "{out}");
    let log = std::fs::read_to_string(tools.join("wm.log")).expect("wm.log");
    assert!(log.contains("--windowingMode 5") && log.contains("am task resize 12 100 200 700 900"), "{log}");
    assert!(log.contains("settings put global enable_freeform_support 1"), "{log}");
    // Already there: nothing runs.
    let before = adb.calls().len();
    let out = run(&mut s, "window_mode", json!({"task": 12, "mode": "freeform", "bounds": bounds})).expect("again");
    assert_eq!(out["changed"], false);
    assert!(!adb.calls()[before..].iter().any(|c| c.contains("am start") || c.contains("settings put")), "{:?}", adb.calls());

    // Split: the module-prefixed command doesn't take on this image, the bare one does.
    std::fs::write(tools.join("activities.mode1"), dump_with("fullscreen", "[0,0][1080,2400]")).expect("mode1");
    std::fs::write(tools.join("activities.split"), dump_with("multi-window", "[0,1200][1080,2400]")).expect("split");
    let out = run(&mut s, "window_mode", json!({"task": 12, "mode": "split", "side": "bottom"})).expect("split");
    assert_eq!(out["windowing_mode"], "multi-window", "{out}");
    assert_eq!(out["attempts"][0]["outcome"], "not_reached", "{out}");
    assert!(out["method"].as_str().is_some_and(|m| m.ends_with("WMShell moveToSideStage 12 1")), "{out}");

    // An app that has no picture in picture stays out of it: the error says whose move it is.
    let e = run(&mut s, "window_mode", json!({"task": 12, "mode": "pip"})).expect_err("no picture in picture");
    assert!(e.contains("supportsPictureInPicture") && e.contains("in the background now"), "{e}");
    std::fs::write(tools.join("activities.dump"), dump_with("multi-window", "[0,1200][1080,2400]")).expect("split again");

    // A start `am` refuses on a zero exit is a failed attempt, and the call says so.
    std::fs::write(tools.join("wm.refuse"), "").expect("refuse");
    let e = run(&mut s, "window_mode", json!({"task": 12, "mode": "fullscreen"})).expect_err("refused");
    assert!(e.contains("didn't reach fullscreen") && e.contains("failed") && e.contains("Activity class"), "{e}");
    let e = run(&mut s, "window_mode", json!({"task": 99, "mode": "fullscreen"})).expect_err("no task");
    assert!(e.contains("no task 99"), "{e}");
    let e = run(&mut s, "window_mode", json!({"bundle_id": "com.missing.app", "mode": "fullscreen"})).expect_err("no app task");
    assert!(e.contains("has no task"), "{e}");
    let e = run(&mut s, "window_mode", json!({"bundle_id": "x; reboot", "mode": "fullscreen"})).expect_err("refused name");
    assert!(!adb.calls().iter().any(|c| c.contains("reboot")), "{e}");
    let e = run(&mut s, "window_mode", json!({"task": 12, "mode": "freeform", "backend": "native"})).expect_err("no native");
    assert!(e.contains("native"), "{e}");
    let _ = std::fs::remove_dir_all(root);
}

/// `users` and `getprop` (#2474) over adb: parsed, the current user marked, a `pm` that fails
/// on a zero exit an error, keys picked on this side, and no native path.
#[test]
fn users_and_getprop_run_stock_and_read_the_output() {
    let (mut s, root, adb, _emulator) = session("users");
    let tools = root.join("sdk/platform-tools");
    let out = run(&mut s, "users", json!({})).expect("users");
    assert_eq!(
        (out["backend_used"].as_str(), out["count"].as_u64(), out["current"].as_u64()),
        (Some("stock"), Some(2), Some(0)),
        "{out}"
    );
    assert_eq!((out["users"][1]["kind"].as_str(), out["users"][1]["running"].as_bool()), (Some("profile"), Some(false)), "{out}");
    assert_eq!(out["users"][0]["current"], true);
    std::fs::write(tools.join("users.current"), "10\n").expect("current");
    assert_eq!(run(&mut s, "users", json!({"backend": "stock"})).expect("stock")["users"][1]["current"], true);
    std::fs::write(tools.join("users.nocurrent"), "").expect("nocurrent");
    assert_eq!(run(&mut s, "users", json!({})).expect("no am")["current"], Value::Null);
    std::fs::write(tools.join("users.broken"), "").expect("broken");
    let e = run(&mut s, "users", json!({})).expect_err("pm failed on a zero exit");
    assert!(e.contains("listed no users") && e.contains("system server is dead"), "{e}");
    // No agent answers here (whether this host can build one or not): native fails, never
    // running `pm`.
    let pm = |adb: &FakeAdb| adb.calls().iter().filter(|c| c.contains("pm list users")).count();
    let before = pm(&adb);
    let e = run(&mut s, "users", json!({"backend": "native"})).expect_err("no agent here");
    assert!(!e.is_empty() && pm(&adb) == before, "native never runs `pm`: {e}");

    let all = run(&mut s, "getprop", json!({})).expect("getprop");
    assert_eq!((all["count"].as_u64(), all["properties"]["ro.build.version.sdk"].as_str()), (Some(5), Some("36")), "{all}");
    let some = run(&mut s, "getprop", json!({"keys": ["ro.build.type", "persist.sys.empty", "ro.nope"]})).expect("keys");
    assert_eq!(some["properties"], json!({"ro.build.type": "userdebug", "persist.sys.empty": "", "ro.nope": null}), "{some}");
    assert_eq!((some["missing"].clone(), some["backend_used"].as_str()), (json!(["ro.nope"]), Some("stock")), "{some}");
    // A key is a name: nothing with a space or a shell metacharacter's word break reaches adb.
    for keys in [json!(["ro.a; reboot"]), json!([""]), json!("ro.a"), json!([1])] {
        let e = run(&mut s, "getprop", json!({"keys": keys})).expect_err("refused");
        assert!(e.contains("keys"), "{e}");
    }
    assert!(!adb.calls().iter().any(|c| c.contains("reboot")), "{:?}", adb.calls());
    assert!(adb.calls().iter().all(|c| !c.contains("ro.nope")), "keys are picked here, not sent");
    // Native is simee's own adb client, which the fake has no adbd for: the binary never runs.
    let calls = adb.calls().len();
    run(&mut s, "getprop", json!({"backend": "native"})).expect_err("no adbd in the fake");
    assert_eq!(adb.calls().len(), calls, "native never runs the adb binary: {:?}", adb.calls());
    let _ = std::fs::remove_dir_all(root);
}

/// `users`' native path (#2474) through the dispatcher on a fake guest agent: the same result
/// as stock's `pm list users` but for which path ran, auto prefers it, and the agent was asked
/// once per call with no `pm` or `am` run.
#[test]
fn users_run_natively_through_the_guest_agent_and_match_stock() {
    let (mut s, root, adb, _emulator, agent) = agent_session("users-native");
    let native = run(&mut s, "users", json!({"backend": "native"})).expect("native");
    let stock = run(&mut s, "users", json!({"backend": "stock"})).expect("stock");
    assert_eq!((native["backend_used"].as_str(), stock["backend_used"].as_str()), (Some("native"), Some("stock")));
    assert!(sim_core::backend::parity_diff(&native, &stock, crate::backend::parity_ignored("users")).is_empty(), "{native} vs {stock}");
    assert_eq!(
        native["users"][1],
        json!({"id": 10, "name": "Work", "kind": "profile", "flags": 0x1030,
        "flag_names": ["initialized", "managed_profile", "profile"], "running": false, "current": false})
    );
    let pm = adb.calls().iter().filter(|c| c.contains("pm list users")).count();
    let auto = run(&mut s, "users", json!({})).expect("auto");
    assert_eq!((auto["backend_used"].as_str(), auto.get("fallback_reason")), (Some("native"), None), "{auto}");
    assert_eq!(adb.calls().iter().filter(|c| c.contains("pm list users")).count(), pm, "auto ran no `pm`");
    assert_eq!(agent.requests.lock().expect("requests").iter().filter(|r| r["op"] == "users").count(), 2);
    let _ = std::fs::remove_dir_all(root);
}

/// `exec {root: true}` (#2474): runs through `su 0` where the image has it, the stop line too;
/// on a user build it refuses and the program never runs as the shell user.
#[test]
fn exec_as_root_runs_through_su_and_refuses_a_user_build() {
    let (mut s, root, adb, _emulator) = session("execroot");
    let tools = root.join("sdk/platform-tools");
    let out = run(&mut s, "exec", json!({"program": "sh", "args": ["-c", "echo \"$1\"", "sh", "it's"], "root": true})).expect("root");
    assert_eq!((out["stdout"].as_str(), out["exit_code"].as_i64()), (Some("it's\n"), Some(0)), "{out}");
    let log = std::fs::read_to_string(tools.join("root.log")).expect("root.log");
    assert!(log.starts_with("su 0 sh -c 'r="), "{log}");
    assert!(adb.calls().iter().any(|c| c.contains("su 0 id -u")), "{:?}", adb.calls());
    // Without `root` the shell user runs it, and no su is involved.
    let _ = std::fs::remove_file(tools.join("root.log"));
    run(&mut s, "exec", json!({"program": "true"})).expect("shell");
    assert!(!tools.join("root.log").exists());
    // A user build: no su the shell may use.
    std::fs::write(tools.join("noroot"), "").expect("noroot");
    let before = adb.calls().len();
    let e = run(&mut s, "exec", json!({"program": "touch", "args": ["/tmp/simee-exec-root-ran"], "root": true})).expect_err("no root");
    assert!(
        e.contains("can't run a program as root") && e.contains("ro.build.type=user") && e.contains("not run as the shell user"),
        "{e}"
    );
    assert!(!adb.calls()[before..].iter().any(|c| c.contains("simee_start") || c.contains("touch")), "{:?}", adb.calls());
    let e = run(&mut s, "exec", json!({"program": "true", "root": "yes"})).expect_err("not a boolean");
    assert!(e.contains("`root` must be true or false"), "{e}");
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn the_head_units_screen_refuses_a_backend() {
    let (mut s, root, _adb, _emulator) = session("carbackend");
    let e = run(&mut s, "screenshot", json!({"display": "car", "backend": "stock"})).expect_err("one path");
    assert!(e.contains("display car") && e.contains("takes no `backend`"), "{e}");
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn help_lists_both_platforms_for_the_app_methods() {
    let help = call(&mut Session::default(), "help", &Value::Null).expect("help");
    for method in ["install", "uninstall", "launch", "terminate", "apps", "open_url", "logs"] {
        let row = help.as_array().and_then(|a| a.iter().find(|x| x["method"] == method)).expect(method);
        assert_eq!(row["platforms"], json!(["android", "ios"]), "{method}");
    }
}

#[test]
fn work_that_was_already_done_answers_already() {
    let (mut s, root, _adb, _emulator) = session_with("already", |android, _| {
        android.create("off", "system-images;android-36;google_apis;x86_64", None).expect("a second AVD, never booted");
    });
    let already = json!({"already": true});
    // Not running (`pidof` finds nothing) and not installed (`pm path` finds nothing).
    assert_eq!(run(&mut s, "terminate", json!({"bundle_id": "com.missing.app"})), Ok(already.clone()));
    assert_eq!(run(&mut s, "uninstall", json!({"bundle_id": "com.missing.app"})), Ok(already.clone()));
    // A second shutdown: the AVD has no emulator.
    let off = |s: &mut Session, method: &str| call(s, method, &json!({"device": "off", "platform": "android"}));
    assert_eq!(off(&mut s, "shutdown"), Ok(already));
    // Neighbors that must not change: work that was done answers as before, errors stay errors.
    assert_eq!(run(&mut s, "terminate", json!({"bundle_id": "com.example.app"})), Ok(Value::Null));
    assert_eq!(run(&mut s, "uninstall", json!({"bundle_id": "com.example.app"})), Ok(Value::Null));
    assert!(run(&mut s, "uninstall", json!({"bundle_id": "bad name"})).is_err());
    assert!(off(&mut s, "screenshot").expect_err("not running").contains("isn't running"));
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn a_shutdown_has_the_guest_write_its_files_first() {
    let synced = |adb: &FakeAdb| adb.calls().iter().filter(|c| *c == "shell sync").count();
    let rig = |tag: &str| {
        let (mut s, root, adb, emulator) = session_with(tag, |android, _| {
            android.create("dev", "system-images;android-36;google_apis;x86_64", None).expect("dev");
        });
        drop(emulator);
        let dev = sim_android::testing::fake_exiting_emulator(s.android.backend(), "dev");
        (s, root, adb, dev)
    };
    let stopped = |e: &FakeEmulator| e.console.lock().expect("console").iter().any(|l| l == "kill");
    let off = |s: &mut Session, extra: Value| {
        let mut p = json!({"device": "dev", "platform": "android"});
        p.as_object_mut().expect("params").extend(extra.as_object().cloned().unwrap_or_default());
        call(s, "shutdown", &p)
    };

    let (mut s, _root, adb, dev) = rig("syncs");
    assert_eq!(off(&mut s, json!({})), Ok(Value::Null));
    assert!(stopped(&dev) && synced(&adb) == 1, "{:?}", adb.calls());
    // Off already: nobody to ask.
    assert_eq!(off(&mut s, json!({})), Ok(json!({"already": true})));
    assert_eq!(synced(&adb), 1);

    let (mut s, _root, adb, dev) = rig("nosync");
    assert!(off(&mut s, json!({"sync": "no"})).expect_err("not a bool").contains("sync"));
    assert!(!stopped(&dev), "a bad parameter stops nothing");
    assert_eq!(off(&mut s, json!({"sync": false})), Ok(Value::Null));
    assert!(stopped(&dev) && synced(&adb) == 0, "{:?}", adb.calls());

    // adb can't reach it: it stops all the same, and the answer says what may be lost.
    let (mut s, _root, adb, dev) = rig("syncfail");
    adb.adb_error("error: device offline");
    let r = off(&mut s, json!({})).expect("stopped");
    assert!(stopped(&dev));
    assert_eq!(r["synced"], false, "{r}");
    assert!(r["sync_error"].as_str().is_some_and(|e| e.contains("offline")), "{r}");
}

#[test]
fn the_app_methods_answer_as_on_ios() {
    let (mut s, root, adb, _emulator) = session("shapes");
    let apk = root.join("app.apk");
    std::fs::write(&apk, b"PK").expect("apk");
    let installed = run(&mut s, "install", json!({"path": apk})).expect("install");
    assert_eq!((&installed["installed"], &installed["backend_used"]), (&json!([apk]), &json!("stock")), "{installed}");
    assert!(installed["fallback_reason"].as_str().is_some_and(|r| r.contains("adb client")), "{installed}");
    assert_eq!(
        run(&mut s, "launch", json!({"bundle_id": "com.example.app"})),
        Ok(json!({"pid": 4321, "activity": "com.example.app/.MainActivity"}))
    );
    assert_eq!(run(&mut s, "apps", json!({})), Ok(json!(["com.example.app", "com.example.zeta"])));
    assert_eq!(
        run(&mut s, "apps", json!({"all": true})),
        Ok(json!(["android", "com.android.settings", "com.example.app", "com.example.zeta"]))
    );
    // #3135: the app that received the URL is the resumed activity's package, read once.
    assert_eq!(
        run(&mut s, "open_url", json!({"url": "https://example.com/"})),
        Ok(json!({"url": "https://example.com/", "app": "com.example.app"}))
    );
    assert_eq!(run(&mut s, "terminate", json!({"bundle_id": "com.example.app"})), Ok(Value::Null));
    assert_eq!(run(&mut s, "uninstall", json!({"bundle_id": "com.example.app"})), Ok(Value::Null));
    let calls = adb.calls();
    assert_eq!(calls[0], format!("install -r {}", apk.display()));
    assert_eq!(calls[1], "shell getprop wrap.com.example.app", "a stale wrap property is looked for first");
    assert_eq!(
        calls[3],
        "shell am start -W -S -a android.intent.action.MAIN -c android.intent.category.LAUNCHER -n 'com.example.app/.MainActivity'"
    );
    assert_eq!(
        calls[4..],
        [
            "shell pidof -s com.example.app",
            "shell pm list packages -3",
            "shell pm list packages",
            "shell am start -a android.intent.action.VIEW -d 'https://example.com/'",
            "shell dumpsys activity activities | grep -E 'topResumedActivity=|mResumedActivity:' || true",
            "shell pidof -s com.example.app",
            "shell am force-stop com.example.app",
            "shell pm uninstall com.example.app",
        ]
    );
    let before = adb.calls().len();
    assert_eq!(run(&mut s, "terminate", json!({"bundle_id": "com.example.app", "user": 10})), Ok(Value::Null));
    assert_eq!(run(&mut s, "uninstall", json!({"bundle_id": "com.example.app", "user": "10"})), Ok(Value::Null));
    assert_eq!(
        adb.calls()[before..],
        [
            "shell pidof -s com.example.app",
            "shell am force-stop --user 10 com.example.app",
            "shell pm uninstall --user 10 com.example.app"
        ]
    );
    assert!(run(&mut s, "uninstall", json!({"bundle_id": "com.example.app", "user": "all"})).expect_err("all").contains("user id"));
    assert!(run(&mut s, "terminate", json!({"bundle_id": "com.example.app", "user": "bob"})).is_err());
    std::fs::remove_dir_all(root).ok();
}

/// `open_url` names the package the resumed activity belongs to after the open, read once with
/// no wait (#3135): a browser that took the URL is named, not the app that was in front.
#[test]
fn open_url_names_the_app_in_front_after_the_open_with_one_read() {
    let (mut s, root, adb, _emulator) = session("openurlapp");
    adb.put("foreground.switch", b"1 com.android.chrome");
    let opened = run(&mut s, "open_url", json!({"url": "https://example.com/"})).expect("open");
    assert_eq!(opened, json!({"url": "https://example.com/", "app": "com.android.chrome"}));
    let reads = adb.calls().iter().filter(|c| c.contains("topResumedActivity=")).count();
    assert_eq!(reads, 1, "no wait: one read after the open");
    run(&mut s, "open_url", json!({"url": "https://example.com/", "bundle_id": "com.example.app"})).expect("in one app");
    assert!(adb.calls().iter().any(|c| c.ends_with("-d 'https://example.com/' -p 'com.example.app'")), "{:?}", adb.calls());
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn rename_changes_the_display_name_and_keeps_the_id() {
    let (mut s, root, _adb, _emulator) = session("rename");
    s.android.backend().create("tablet", "system-images;android-36;google_apis;x86_64", None).expect("create");
    let config = root.join("avd/phone.avd/config.ini");
    let before = std::fs::read_to_string(&config).expect("config");
    let r = run(&mut s, "rename", json!({"name": "  Work Phone "})).expect("rename");
    assert_eq!((&r["device"], &r["name"], &r["previous"]), (&json!("phone"), &json!("Work Phone"), &json!("phone")));
    assert!(r["note"].as_str().is_some_and(|n| n.contains("running")), "a running AVD says so: {r}");
    // The id, the folder and the pointer stay; only the display name line differs.
    let after = std::fs::read_to_string(&config).expect("config");
    assert!(after.contains("AvdId=phone\n") && after.contains("avd.ini.displayname=Work Phone\n"), "{after}");
    assert_eq!(before.lines().count(), after.lines().count());
    assert!(root.join("avd/phone.ini").is_file() && root.join("avd/phone.avd").is_dir());
    // A rescan (a fresh backend over the same home) reads the new name under the same id.
    let fresh = sim_android::Android::new(emu_avd::Env { sdk_root: Some(root.join("sdk")), avd_home: root.join("avd") });
    let phone = fresh.devices().into_iter().find(|d| d.udid == "phone").expect("phone");
    assert_eq!(phone.name, "Work Phone");
    // Another name, ignoring case, is refused naming the device that has it.
    let mut p = json!({"device": "tablet", "name": "work PHONE", "platform": "android"});
    let err = call(&mut s, "rename", &p).expect_err("duplicate");
    assert!(err.contains("Work Phone") && err.contains("phone"), "{err}");
    // Renaming a device to its own name in another case is its own business.
    p["device"] = json!("phone");
    assert_eq!(call(&mut s, "rename", &p).expect("own name")["name"], "work PHONE");
    let settled = std::fs::read_to_string(&config).expect("config");
    for (bad, why) in [
        ("", "is empty"),
        ("   ", "is empty"),
        ("two\nlines", "control"),
        ("tab\there", "control"),
        ("zero\u{200b}width", "invisible"),
        ("bidi\u{202e}override", "invisible"),
        ("booted", "reserved"),
        ("BOOTED", "reserved"),
        ("tablet", "device's id"),
        ("TABLET", "device's id"),
        ("00000000-0000-0000-0000-000000000000", "UDID"),
        (&"x".repeat(101), "longer than 100"),
    ] {
        let e = run(&mut s, "rename", json!({"name": bad})).expect_err(bad);
        assert!(e.contains(why), "{bad:?} should fail with `{why}`: {e}");
    }
    // A refusal changes nothing, and leaves no temporary file.
    assert_eq!(std::fs::read_to_string(&config).expect("config"), settled);
    let strays = std::fs::read_dir(config.parent().expect("dir")).expect("ls").flatten();
    assert!(strays.into_iter().all(|e| !e.file_name().to_string_lossy().ends_with(".tmp")));
    assert_eq!(run(&mut s, "rename", json!({})).map_err(|e| e.contains("name")), Err(true), "name is required");
    std::fs::remove_dir_all(root).ok();
}

/// Two renames of different AVDs to one name, at the same moment, from threads that each hold
/// their own backend (as two connections or two processes do): the home's lock makes exactly
/// one pass the duplicate check. The lock is an flock on a file that stays, and each thread's
/// own descriptor contends for it as another process's would, so the test needs no subprocess.
#[test]
fn concurrent_renames_to_one_name_leave_one_winner() {
    let (mut s, root, _adb, _emulator) = session("rename-race");
    for id in ["tablet", "watch"] {
        s.android.backend().create(id, "system-images;android-36;google_apis;x86_64", None).expect("create");
    }
    let (home, sdk) = (root.join("avd"), root.join("sdk"));
    let backend = |home: &std::path::Path, sdk: &std::path::Path| {
        sim_android::Android::new(emu_avd::Env { sdk_root: Some(sdk.to_owned()), avd_home: home.to_owned() })
    };
    for round in 0..20 {
        let name = format!("Shared {round}");
        let gate = std::sync::Arc::new(std::sync::Barrier::new(2));
        let tries: Vec<_> = ["tablet", "watch"]
            .into_iter()
            .map(|id| {
                let (home, sdk, gate, name) = (home.clone(), sdk.clone(), gate.clone(), name.clone());
                std::thread::spawn(move || {
                    let android = backend(&home, &sdk);
                    let device = android.device(id).expect("device");
                    gate.wait();
                    android.rename_avd(&device, &name).map(|_| ())
                })
            })
            .collect();
        let results: Vec<_> = tries.into_iter().map(|t| t.join().expect("thread")).collect();
        assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1, "round {round}: {results:?}");
        let fresh = backend(&home, &sdk);
        assert_eq!(fresh.devices().into_iter().filter(|d| d.name == name).count(), 1, "round {round}");
        // The winner moves away, so the next round starts clean.
        for id in ["tablet", "watch"] {
            let device = fresh.device(id).expect("device");
            if device.info.name == name {
                fresh.rename_avd(&device, &format!("Done {round} {id}")).expect("rename away");
            }
        }
    }
    // The file stays after a release, so a take that gets the lock at once proves it is free.
    let _lock = sim_android::StateLock::take(&home, "simee-rename").expect("the lock is released");
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn launch_restarts_unless_restart_is_false() {
    let (mut s, root, adb, _emulator) = session("restart");
    run(&mut s, "launch", json!({"bundle_id": "com.example.app", "restart": false})).expect("front");
    run(&mut s, "launch", json!({"bundle_id": "com.example.app", "restart": null})).expect("default");
    let starts: Vec<String> = adb.calls().into_iter().filter(|c| c.starts_with("shell am start")).collect();
    assert!(starts[0].starts_with("shell am start -W -a "), "no -S when restart is false: {starts:?}");
    assert!(starts[1].starts_with("shell am start -W -S "), "-S by default, as iOS terminates first: {starts:?}");
    assert!(run(&mut s, "launch", json!({"bundle_id": "com.example.app", "restart": "no"})).is_err());
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn startup_time_reports_the_median_and_p90_of_am_start() {
    let (mut s, root, adb, _emulator) = session("startup");
    adb.put("start.times", b"300\n100\n200\n");
    let r = run(&mut s, "startup_time", json!({"bundle_id": "com.example.app", "runs": 3})).expect("timed");
    assert_eq!((r["kind"].as_str(), r["runs"].as_u64()), (Some("cold"), Some(3)));
    assert_eq!((r["median_ms"].as_f64(), r["p90_ms"].as_f64()), (Some(200.0), Some(300.0)));
    assert_eq!(r["samples_ms"], json!([300.0, 100.0, 200.0]));
    assert_eq!(r["activity"], "com.example.app/.MainActivity");
    assert!(r.get("discarded").is_none(), "{r}");
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn startup_time_checks_its_parameters_before_adb() {
    let (mut s, root, adb, _emulator) = session("startupargs");
    for (p, says) in [
        (json!({}), "bundle_id"),
        (json!({"bundle_id": "com.example.app", "kind": "tepid"}), "cold, warm or hot"),
        (json!({"bundle_id": "com.example.app", "runs": 0}), "1 to 50"),
        (json!({"bundle_id": "com.example.app", "settle_ms": 100}), "`startup_time` takes `settle_ms` for iOS devices only"),
    ] {
        let err = run(&mut s, "startup_time", p).expect_err(says);
        assert!(err.contains(says), "{err}");
    }
    assert!(adb.calls().is_empty(), "{:?}", adb.calls());
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn launch_refuses_what_only_ios_has() {
    let (mut s, root, adb, _emulator) = session("iosonly");
    for (key, value) in [("args", json!(["-x"])), ("env", json!({"A": "b"})), ("shaped", json!(true)), ("ui_trace", json!(true))] {
        let err = run(&mut s, "launch", json!({"bundle_id": "com.example.app", key: value})).expect_err(key);
        assert!(err.starts_with(&format!("`launch` takes `{key}` for iOS devices only")), "{err}");
    }
    // Asking for nothing is fine.
    run(&mut s, "launch", json!({"bundle_id": "com.example.app", "args": [], "env": {}, "shaped": false})).expect("empty");
    assert_eq!(adb.calls().len(), 4, "only the last call ran adb (its stale-wrap look, then the launch)");
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn launch_with_an_activity_builds_one_am_start() {
    let (mut s, root, adb, _emulator) = agentless_session("launchintent");
    let answer = run(&mut s, "launch", json!({"bundle_id": "com.example.app", "activity": ".MainActivity"})).expect("launch");
    assert_eq!((&answer["pid"], &answer["activity"]), (&json!(4321), &json!("com.example.app/.MainActivity")));
    let calls = adb.calls();
    assert!(calls.iter().any(|c| c == "shell am force-stop com.example.app"), "restart stops the app first: {calls:?}");
    let start = calls.iter().find(|c| c.contains("am start")).expect("an am start");
    assert!(start.contains("-W") && start.contains("-n 'com.example.app/.MainActivity'"), "{start}");
    assert!(!calls.iter().any(|c| c.contains("query-activities")), "a named activity needs no lookup: {calls:?}");
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn launch_with_an_intent_refuses_what_it_cannot_send() {
    let (mut s, root, adb, _emulator) = agentless_session("launchintentbad");
    for (extra, says) in [
        (json!({"activity": "com.other/.Main"}), "not com.example.app"),
        (json!({"activity": 3}), "`activity` must be a string"),
        (json!({"activity": ".Ma in"}), "component"),
        (json!({"wait_foreground": "yes"}), "`wait_foreground` must be true or false"),
        (json!({"activity": ".Main", "malloc_stack_logging": true}), "malloc_stack_logging"),
        (json!({"extras": [1]}), "must be an object"),
        (json!({"extras": {"k": "a\u{0}b"}}), "k"),
        (json!({"flags": ["NOT_A_FLAG"]}), "NOT_A_FLAG"),
        (json!({"user": true}), "user"),
        (json!({"backend": "fast"}), "auto|native|stock"),
        (json!({"activity": ".Main", "backend": "native"}), "agent"),
    ] {
        let mut p = json!({"bundle_id": "com.example.app"});
        for (k, v) in extra.as_object().expect("object") {
            p[k] = v.clone();
        }
        let err = run(&mut s, "launch", p).expect_err(says);
        assert!(err.contains(says), "{err}");
    }
    assert!(adb.calls().iter().all(|c| !c.contains("am start") && !c.contains("force-stop")), "{:?}", adb.calls());
    let gone = run(&mut s, "launch", json!({"bundle_id": "com.example.crash", "activity": ".Gone"})).expect_err("no class");
    assert!(gone.contains("does not exist"), "{gone}");
    std::fs::remove_dir_all(root).ok();
}

/// `launch`'s extras, flags and user (#2439) go into the one `am start -W` on the stock path;
/// a host without the guest agent runs stock on `auto` and says why.
#[test]
fn launch_sends_extras_flags_and_a_user_on_the_stock_path() {
    let (mut s, root, adb, _emulator) = agentless_session("launchextras");
    let answer = run(
        &mut s,
        "launch",
        json!({"bundle_id": "com.example.app", "activity": ".MainActivity", "extras": {"mode": "it's", "n": 3, "on": true},
            "flags": ["FLAG_ACTIVITY_CLEAR_TOP"], "user": 0}),
    )
    .expect("launch");
    assert_eq!((&answer["pid"], &answer["backend_used"]), (&json!(4321), &json!("stock")), "{answer}");
    assert!(answer["fallback_reason"].as_str().is_some_and(|r| r.contains("agent")), "{answer}");
    let calls = adb.calls();
    let start = calls.iter().find(|c| c.contains("am start")).expect("an am start");
    assert!(
        start.contains(
            "-n 'com.example.app/.MainActivity' --es 'mode' 'it'\\''s' --ei 'n' '3' --ez 'on' 'true' -f '67108864' --user '0'"
        ),
        "{start}"
    );
    // A launch that asks for none of them keeps its one path, which names none.
    let plain = run(&mut s, "launch", json!({"bundle_id": "com.example.app"})).expect("plain");
    assert_eq!(plain.get("backend_used"), None, "{plain}");
    std::fs::remove_dir_all(root).ok();
}

/// `launch`'s native path (#2439): the start goes to simee's guest agent as typed fields (the
/// call `intent`'s native path makes, waited for), with no `am start`; the stop before it and
/// the pid read after are adb's. `backend: stock` on the same device runs `am`.
#[test]
fn launch_goes_through_the_guest_agent_natively() {
    let (mut s, root, adb, _emulator, agent) = agent_session("launchnative");
    let answer = run(
        &mut s,
        "launch",
        json!({"bundle_id": "com.example.app", "activity": ".MainActivity", "extras": {"mode": "wifi"}, "flags": ["FLAG_ACTIVITY_CLEAR_TOP"],
            "user": 0}),
    )
    .expect("native");
    assert_eq!(
        (&answer["pid"], &answer["activity"], &answer["backend_used"]),
        (&json!(4321), &json!("com.example.app/.MainActivity"), &json!("native")),
        "{answer}"
    );
    let calls = adb.calls();
    assert!(calls.iter().any(|c| c == "shell am force-stop --user 0 com.example.app"), "the user asked for: {calls:?}");
    assert!(!calls.iter().any(|c| c.contains("am start")), "{calls:?}");
    let requests = agent.requests.lock().expect("requests").clone();
    let sent = requests.iter().find(|r| r["component"] == "com.example.app/.MainActivity").expect("the start reached the agent");
    assert_eq!((&sent["flags"], &sent["user"], &sent["wait"]), (&json!(0x0400_0000), &json!(0), &json!(true)), "{sent}");
    assert_eq!(sent["extras"][0]["key"], "mode", "{sent}");
    let stock =
        run(&mut s, "launch", json!({"bundle_id": "com.example.app", "activity": ".MainActivity", "backend": "stock"})).expect("stock");
    assert_eq!((&stock["activity"], &stock["backend_used"]), (&answer["activity"], &json!("stock")), "{stock}");
    assert!(adb.calls().iter().any(|c| c.contains("am start -W")), "{:?}", adb.calls());
    std::fs::remove_dir_all(root).ok();
}

/// A native start whose agent never came up started nothing (#2439): `auto` runs stock for the
/// launch, and says why. `backend: native` keeps the error.
#[test]
fn launch_runs_stock_when_the_agent_never_starts() {
    let (mut s, root, adb, _emulator) = session_with("launchagentdown", |android, adb| {
        // A listener that reads the request and closes: adb's forward to a guest with no agent.
        let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).expect("bind");
        adb.forward_to(listener.local_addr().expect("addr").port());
        std::thread::spawn(move || {
            for conn in listener.incoming().flatten() {
                let mut line = String::new();
                let _ = std::io::BufRead::read_line(&mut std::io::BufReader::new(&conn), &mut line);
            }
        });
        let dex = android.env.avd_home.with_file_name("simee-settings.dex");
        std::fs::write(&dex, b"dex").expect("dex");
        android.settings_agent_dex = Some(dex);
    });
    let p = json!({"bundle_id": "com.example.app", "activity": ".MainActivity"});
    let answer = run(&mut s, "launch", p.clone()).expect("auto falls back");
    assert_eq!(answer["backend_used"], "stock", "{answer}");
    assert!(answer["fallback_reason"].as_str().is_some_and(|r| r.contains("did not start")), "{answer}");
    assert!(adb.calls().iter().any(|c| c.contains("am start -W")), "{:?}", adb.calls());
    let mut native = p;
    native["backend"] = json!("native");
    let err = run(&mut s, "launch", native).expect_err("native keeps the error");
    assert!(err.contains("did not start"), "{err}");
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn launch_waits_for_the_app_to_come_to_the_front() {
    let (mut s, root, _adb, _emulator) = agentless_session("launchfront");
    // Settings runs (#3373: the fake's `pidof` knows no Settings, which waits out the pid wait).
    shell_answers(&root, "pidof -s com.android.settings", "1234\n");
    // The fake guest keeps Settings in front, so Settings is up at once.
    let answer = run(&mut s, "launch", json!({"bundle_id": "com.android.settings", "activity": ".Settings", "wait_foreground": true}))
        .expect("front");
    assert_eq!(answer["activity"], "com.android.settings/.Settings");
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn launch_with_malloc_stack_logging_sets_wrap_and_reports_whether_it_took() {
    let (mut s, root, adb, _emulator) = session("mallocstacks");
    let answer = run(&mut s, "launch", json!({"bundle_id": "com.example.app", "malloc_stack_logging": true})).expect("launch");
    assert_eq!((&answer["pid"], &answer["malloc_stack_logging"]), (&json!(4321), &json!(false)));
    assert!(answer["warnings"][0].as_str().is_some_and(|w| w.contains("libc_malloc_debug.so")), "{answer}");
    let calls = adb.calls();
    assert!(calls.iter().any(|c| c.contains("setprop wrap.com.example.app \"LIBC_DEBUG_MALLOC_OPTIONS=backtrace logwrapper\"")));
    assert!(calls.iter().any(|c| c.contains("am start -W -S ")), "{calls:?}");
    let err = run(&mut s, "launch", json!({"bundle_id": "com.example.app", "malloc_stack_logging": true, "restart": false}))
        .expect_err("needs a new process");
    assert!(err.contains("restart"), "{err}");
    adb.no_root();
    let err = run(&mut s, "launch", json!({"bundle_id": "com.example.app", "malloc_stack_logging": true})).expect_err("no root");
    assert!(err.contains("needs root"), "{err}");
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn processes_kill_and_exec_work_on_both_platforms() {
    let help = call(&mut Session::default(), "help", &Value::Null).expect("help");
    for method in ["processes", "kill", "exec"] {
        let row = help.as_array().and_then(|a| a.iter().find(|x| x["method"] == method)).expect(method);
        assert_eq!(row["platforms"], json!(["android", "ios"]), "{method}");
    }
}

#[test]
fn processes_answers_with_ios_rows_and_each_apps_package() {
    let (mut s, root, _adb, _emulator) = session("procs");
    let rows = run(&mut s, "processes", json!({})).expect("processes");
    let rows = rows.as_array().expect("rows");
    assert_eq!(
        rows[0],
        json!({"pid": 4321, "ppid": 310, "cpu": 7.9, "rss_kb": 120_332, "elapsed": "00:42", "name": "com.example.app",
            "path": "com.example.app", "package": "com.example.app"})
    );
    let sf = rows.iter().find(|r| r["pid"] == 520).expect("surfaceflinger");
    assert_eq!((&sf["path"], &sf["package"]), (&json!("/system/bin/surfaceflinger"), &Value::Null));
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn kill_signals_stops_an_app_and_guards_the_essential_processes() {
    let (mut s, root, adb, _emulator) = session("kill");
    assert_eq!(run(&mut s, "kill", json!({"pid": 4321})), Ok(Value::Null));
    assert_eq!(run(&mut s, "kill", json!({"pid": 4400, "signal": 9})), Ok(Value::Null));
    let err = run(&mut s, "kill", json!({"pid": 612})).expect_err("system_server");
    assert!(err.contains("system_server") && err.contains("force"), "{err}");
    assert_eq!(run(&mut s, "kill", json!({"pid": 612, "force": true})), Ok(Value::Null));
    // An app stop rather than a signal.
    assert_eq!(run(&mut s, "kill", json!({"bundle_id": "com.example.app"})), Ok(Value::Null));
    for signal in [json!("STOP"), json!(0)] {
        let err = run(&mut s, "kill", json!({"bundle_id": "com.example.app", "signal": signal})).expect_err("not a stop");
        assert!(err.contains("goes with `pid`"), "{err}");
    }
    let signals: Vec<String> = adb.calls().into_iter().filter(|c| !c.starts_with("shell ps ")).collect();
    assert_eq!(signals, ["shell kill -15 4321", "shell kill -9 4400", "shell kill -15 612", "shell am force-stop com.example.app"]);
    assert_eq!(
        run(&mut s, "kill", json!({"pid": 4321, "bundle_id": "com.example.app"})),
        Err("give `pid` or `bundle_id`, not both".into())
    );
    let err = run(&mut s, "kill", json!({})).expect_err("nothing to kill");
    assert!(
        err.starts_with("give `pid` (a signal) or `bundle_id` (an app stop) (on Android, `bundle_id` is the package name"),
        "{err}"
    );
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn kill_sends_the_signal_a_name_means_and_refuses_what_it_cannot_read() {
    let (mut s, root, adb, _emulator) = session("kill-names");
    for signal in ["SIGSTOP", "stop", "19"] {
        assert_eq!(run(&mut s, "kill", json!({"pid": 4321, "signal": signal})), Ok(Value::Null), "{signal}");
    }
    assert_eq!(run(&mut s, "kill", json!({"pid": 4321, "signal": "KILL"})), Ok(Value::Null));
    let err = run(&mut s, "kill", json!({"pid": 4321, "signal": "SIGNOPE"})).expect_err("unknown name");
    assert!(err.starts_with("unknown signal `SIGNOPE`"), "{err}");
    let signals: Vec<String> = adb.calls().into_iter().filter(|c| !c.starts_with("shell ps ")).collect();
    assert_eq!(signals, ["shell kill -19 4321", "shell kill -19 4321", "shell kill -19 4321", "shell kill -9 4321"]);
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn package_is_bundle_ids_android_alias() {
    let (mut s, root, adb, _emulator) = session("package");
    // `package`, as adb and the `mem_*` replies name it, reaches the app as `bundle_id` does.
    assert_eq!(
        run(&mut s, "launch", json!({"package": "com.example.app"})),
        Ok(json!({"pid": 4321, "activity": "com.example.app/.MainActivity"}))
    );
    assert_eq!(run(&mut s, "terminate", json!({"package": "com.example.app"})), Ok(Value::Null));
    assert_eq!(run(&mut s, "kill", json!({"package": "com.example.app"})), Ok(Value::Null));
    assert!(adb.calls().iter().filter(|c| *c == "shell am force-stop com.example.app").count() >= 2, "{:?}", adb.calls());
    // Both at once is refused, even when they agree.
    let both = json!({"package": "com.example.app", "bundle_id": "com.example.app"});
    assert_eq!(run(&mut s, "launch", both), Err("give `bundle_id` or `package` (its Android alias), not both".into()));
    // A null `package` is no `package`.
    assert_eq!(run(&mut s, "terminate", json!({"bundle_id": "com.example.app", "package": null})), Ok(Value::Null));
    // A missing `bundle_id` says what it is on Android, and names the key given instead.
    let err = run(&mut s, "launch", json!({})).expect_err("no app");
    assert_eq!(
        err,
        "missing string parameter `bundle_id` (on Android, `bundle_id` is the package name, e.g. com.android.settings; \
         `package` is accepted too)"
    );
    let err = run(&mut s, "mem_meminfo", json!({"app": "com.android.settings"})).expect_err("app isn't bundle_id");
    assert!(err.starts_with("give `bundle_id` or `pid`") && err.ends_with("; `app` isn't a parameter here)"), "{err}");
    // An error that names `bundle_id` when one was given is left as it is.
    let err = run(&mut s, "kill", json!({"pid": 4321, "package": "com.example.app"})).expect_err("both");
    assert_eq!(err, "give `pid` or `bundle_id`, not both");
    std::fs::remove_dir_all(root).ok();
}

/// The state directory emu writes `phone`'s console and logcat to, and its adb serial.
fn phone_logs(s: &mut Session) -> (std::path::PathBuf, String) {
    let d = s.android.backend().device("phone").expect("phone");
    let dir = emu_avd::state_dir(&d.avd.expect("avd").dir);
    std::fs::create_dir_all(&dir).expect("state dir");
    (dir, d.running.expect("running").serial())
}

/// The tests that stream share this process's streams and one serial: one runs at a time, from
/// none.
fn streaming() -> std::sync::MutexGuard<'static, ()> {
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let guard = ONE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    crate::android_logs::end_all();
    guard
}

/// The `lines` of an unrouted `logs` answer, which is the routed shape too.
fn lines_of(answer: Result<Value, String>) -> Result<Value, String> {
    answer.map(|a| a["lines"].clone())
}

#[test]
fn stand_ins_lists_each_use_once_and_ordinary_apps_never() {
    let (mut s, root, adb, _emulator) = session("standins");
    let start = |pid: u32, app: &str| {
        format!(
            "12-26 21:50:47.865   640   671 I ActivityManager: Start proc {pid}:{app}/u0a150 for next-top-activity {{{app}/{app}.MainActivity}}"
        )
    };
    let asks = |ms: u32| {
        format!(
            "12-26 21:50:49.{ms:03}  2414  2440 W GooglePlayServicesUtil: com.example.maps requires Google Play services, but they are missing."
        )
    };
    let lines = [start(2414, "com.example.maps"), start(2500, "com.example.plain"), asks(1), asks(2)];
    adb.guest_logcat(&lines.each_ref().map(String::as_str));
    let all = run(&mut s, "stand_ins", json!({"backend": "stock"})).expect("stand_ins");
    assert_eq!(all["backend_used"], "stock", "{all}");
    assert!(all.get("lines").is_none(), "{all}");
    let list = all["stand_ins"].as_array().expect("list");
    assert_eq!(list.len(), 1, "{all}");
    assert_eq!((&list[0]["app"], &list[0]["feature"]), (&json!("com.example.maps"), &json!("Google Play services")));
    assert_eq!(list[0]["evidence"], json!(lines[2]));
    assert!(list[0]["at"].as_str().is_some_and(|at| at.ends_with("12-26 21:50:49.001")), "{all}");
    let one = |s: &mut Session, app: &str| {
        run(s, "stand_ins", json!({"backend": "stock", "bundle_id": app})).expect("one")["stand_ins"].clone()
    };
    assert_eq!(one(&mut s, "com.example.maps").as_array().map(Vec::len), Some(1));
    assert_eq!(one(&mut s, "com.example.plain"), json!([]));
    assert!(run(&mut s, "stand_ins", json!({"bundle_id": "not a package"})).expect_err("bad").contains("package"));
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn logs_without_a_backend_answer_the_routed_shape() {
    let (mut s, root, _adb, _emulator) = session("logsshape");
    let (dir, _) = phone_logs(&mut s);
    std::fs::write(dir.join("logcat.txt"), "l1\nl2\n").expect("logcat");
    let out = run(&mut s, "logs", json!({"lines": 5})).expect("logs");
    assert_eq!(out["lines"], json!(["l1", "l2"]), "{out}");
    assert_eq!((&out["cleared"], &out["backend_used"]), (&json!(false), &json!("native")));
    assert_eq!(out["buffers"], json!(["main", "system", "crash"]));
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn logs_without_a_stream_read_what_emu_wrote_and_ask_adb_for_nothing() {
    let (mut s, root, adb, _emulator) = session("logsfile");
    let (dir, _) = phone_logs(&mut s);
    std::fs::write(dir.join("console.log"), "Kernel panic - not syncing\n").expect("console");
    std::fs::write(dir.join("logcat.txt"), (1..=9).map(|i| format!("l{i}\n")).collect::<String>()).expect("logcat");
    assert_eq!(
        lines_of(run(&mut s, "logs", json!({"lines": 8}))),
        Ok(json!(["Kernel panic - not syncing", "l3", "l4", "l5", "l6", "l7", "l8", "l9"]))
    );
    // `last` is read (and checked) but a file has no times to cut at.
    assert_eq!(lines_of(run(&mut s, "logs", json!({"lines": 2, "last": "1s"}))), Ok(json!(["l8", "l9"])));
    assert!(run(&mut s, "logs", json!({"last": "soon"})).is_err());
    assert!(run(&mut s, "logs", json!({"predicate": "x"})).expect_err("predicate").contains("iOS"));
    assert!(adb.calls().is_empty(), "{:?}", adb.calls());
    std::fs::remove_dir_all(root).ok();
}

/// #4754: an emu started without `-logcat-output` writes no logcat file, and `logs` answered its
/// absence, or what another boot left in it, as the running device's log.
#[test]
fn logs_ask_a_running_device_whose_emu_writes_no_logcat_file() {
    let (mut s, root, adb, _emulator) = session("logsnofile");
    let (dir, _) = phone_logs(&mut s);
    adb.guest_logcat(&["11-29 10:00:00.000 1 1 I live: now"]);
    let live = json!(["11-29 10:00:00.000 1 1 I live: now"]);
    let missing = run(&mut s, "logs", json!({})).expect("no file");
    assert_eq!((&missing["lines"], &missing["backend_used"]), (&live, &json!("stock")), "{missing}");
    let asked = adb.guest_logcat_args().expect("one logcat -d");
    assert!(asked.contains("0.001"), "from the start of the buffer: {asked}");
    // Another boot's file is there, and this emulator's command line names none.
    std::fs::write(dir.join("logcat.txt"), "11-28 09:00:00.000 1 1 I old: boot\n").expect("logcat");
    let ad = |flags: &str| {
        let running = root.join("running");
        let ini = std::fs::read_dir(&running).expect("running").next().expect("an advertisement").expect("entry").path();
        let text = std::fs::read_to_string(&ini).expect("ad");
        let kept: String = text.lines().filter(|l| !l.starts_with("cmdline=")).map(|l| format!("{l}\n")).collect();
        std::fs::write(&ini, format!("{kept}cmdline=\"/x/emu\" \"-avd\" \"phone\"{flags}\n")).expect("ad");
    };
    ad("");
    assert_eq!(lines_of(run(&mut s, "logs", json!({}))), Ok(live));
    ad(&format!(" \"-logcat-output\" \"{}\"", dir.join("logcat.txt").display()));
    assert_eq!(lines_of(run(&mut s, "logs", json!({}))), Ok(json!(["11-28 09:00:00.000 1 1 I old: boot"])), "its own file");
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn logs_with_a_stream_follow_the_devices_logcat_over_adb() {
    let _one = streaming();
    let (mut s, root, adb, _emulator) = session("logsstream");
    let (dir, serial) = phone_logs(&mut s);
    std::fs::write(dir.join("console.log"), "init: FATAL\n").expect("console");
    std::fs::write(dir.join("logcat.txt"), "11-29 09:00:00.000 1 1 I file: from the file\n").expect("logcat");
    adb.logcat(&serial, &["11-29 10:00:00.000 1 1 I live: one", "11-29 10:00:01.000 1 1 W live: two"]);
    let stream = |s: &mut Session| run(s, "logs", json!({"stream": true, "last": "1d", "lines": 20})).expect("logs")["lines"].clone();
    // The stream fills on its own thread, and its first call waits only for adb's first line:
    // on a loaded host a call can answer before the rest of the backlog (#762). Poll until
    // `word` has arrived, then return that answer.
    let until = |s: &mut Session, word: &str| {
        let start = std::time::Instant::now();
        loop {
            let lines = stream(s);
            if lines.as_array().is_some_and(|l| l.iter().any(|l| l.as_str().is_some_and(|l| l.contains(word)))) {
                return lines;
            }
            assert!(start.elapsed() < Duration::from_secs(5), "`{word}` reaches the stream: {lines}");
            sleep(Duration::from_millis(10));
        }
    };
    assert_eq!(
        until(&mut s, "two"),
        json!(["init: FATAL", "11-29 10:00:00.000 1 1 I live: one", "11-29 10:00:01.000 1 1 W live: two"]),
        "the console's critical lines, then the stream: not the file"
    );
    adb.logcat(&serial, &["11-29 10:00:02.000 1 1 E live: three"]);
    until(&mut s, "three");
    let started = adb.calls().iter().filter(|c| c.starts_with("logcat ")).count();
    assert_eq!(started, 1, "later calls answer from the one stream: {:?}", adb.calls());
    // `lines` caps what is answered, the console's share included.
    let two = run(&mut s, "logs", json!({"stream": true, "last": "1d", "lines": 2})).expect("two")["lines"].clone();
    assert_eq!(two.as_array().map(Vec::len), Some(2), "{two}");
    crate::android_logs::end_all();
    std::fs::remove_dir_all(root).ok();
}

/// A quitting front end calls `end_android_log_streams` (#2844): the `adb logcat` it started
/// is gone, killed and reaped, not left to outlive it.
#[test]
fn ending_the_log_streams_leaves_no_adb_logcat_running() {
    let _one = streaming();
    let (mut s, root, _adb, _emulator) = session("logsend");
    let (dir, _) = phone_logs(&mut s);
    std::fs::write(dir.join("logcat.txt"), "11-29 09:00:00.000 1 1 I file: kept\n").expect("logcat");
    let pidfile = root.join("logcat.pid");
    sim_android::testing::write_script(
        &root.join("sdk/platform-tools/adb"),
        &format!("echo $$ > {}\necho '11-29 10:00:00.000 1 1 I live: one'\nexec sleep 600\n", pidfile.display()),
    );
    run(&mut s, "logs", json!({"stream": true, "last": "1d"})).expect("logs");
    let start = std::time::Instant::now();
    let pid = loop {
        if let Some(pid) = std::fs::read_to_string(&pidfile).ok().and_then(|p| p.trim().parse::<u32>().ok()) {
            break pid;
        }
        assert!(start.elapsed() < Duration::from_secs(5), "the fake adb logcat starts");
        sleep(Duration::from_millis(10));
    };
    let alive = |pid: u32| {
        std::process::Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    };
    assert!(alive(pid), "streaming");
    crate::end_android_log_streams();
    assert!(!alive(pid), "`adb logcat` {pid} outlived the streams");
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn logs_with_a_stream_fall_back_to_the_files_when_adb_refuses_the_device() {
    let _one = streaming();
    let (mut s, root, _adb, _emulator) = session("logsnoadb");
    let (dir, _) = phone_logs(&mut s);
    std::fs::write(dir.join("logcat.txt"), "11-29 09:00:00.000 1 1 I file: kept\n").expect("logcat");
    // An adb that fails at once, as for a device it doesn't list (the host's own adb, when it
    // has one, isn't reached: the SDK's comes first).
    sim_android::testing::write_script(&root.join("sdk/platform-tools/adb"), "echo 'error: device offline' >&2\nexit 1\n");
    assert_eq!(lines_of(run(&mut s, "logs", json!({"stream": true}))), Ok(json!(["11-29 09:00:00.000 1 1 I file: kept"])));
    crate::android_logs::end_all();
    std::fs::remove_dir_all(root).ok();
}

/// A running device with no adb to reach it answers a filter from emu's file, as the
/// unfiltered answer does, and says what the file can't answer.
#[test]
fn logs_with_a_filter_fall_back_to_the_file_when_there_is_no_adb() {
    if std::process::Command::new("adb").arg("version").output().is_ok_and(|o| o.status.success()) {
        sim_core::serve_log::warn("sim_api", "SKIP: the host has adb on its PATH, which the device would be asked through");
        return;
    }
    let (mut s, root, _adb, _emulator) = session("logsfilternoadb");
    let (dir, _) = phone_logs(&mut s);
    std::fs::write(dir.join("logcat.txt"), "11-29 09:00:00.000 1 1 I file: kept\n11-29 09:00:01.000 1 1 W other: not\n")
        .expect("logcat");
    std::fs::remove_file(root.join("sdk/platform-tools/adb")).expect("no adb");
    assert_eq!(lines_of(run(&mut s, "logs", json!({"tag": "file"}))), Ok(json!(["11-29 09:00:00.000 1 1 I file: kept"])));
    let e = run(&mut s, "logs", json!({"min_level": "debug"})).expect_err("below info");
    assert!(e.starts_with("adb can't reach phone (adb not found"), "{e}");
    assert!(e.contains("info and up only"), "{e}");
    std::fs::remove_dir_all(root).ok();
}

/// A host's adb that doesn't know the device blocks on "waiting for device": the call is
/// answered from the AVD's files, not with no lines.
#[test]
fn logs_with_a_stream_fall_back_to_the_files_when_adb_stays_silent() {
    let _one = streaming();
    crate::android_logs::first_line_for_test(Duration::from_millis(50));
    let (mut s, root, _adb, _emulator) = session("logssilent");
    let (dir, _) = phone_logs(&mut s);
    std::fs::write(dir.join("logcat.txt"), "11-29 09:00:00.000 1 1 I file: kept\n").expect("logcat");
    sim_android::testing::write_script(&root.join("sdk/platform-tools/adb"), "exec sleep 30\n");
    // Every read, not only the one that started the stream: a window that polls would
    // otherwise be handed an empty log by its second read.
    for call in 1..=3 {
        assert_eq!(
            lines_of(run(&mut s, "logs", json!({"stream": true}))),
            Ok(json!(["11-29 09:00:00.000 1 1 I file: kept"])),
            "call {call}"
        );
    }
    crate::android_logs::end_all();
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn exec_runs_an_argv_with_a_timeout_and_a_cap() {
    let (mut s, root, _adb, _emulator) = session("exec");
    let out =
        run(&mut s, "exec", json!({"program": "sh", "args": ["-c", "echo \"$1\"; echo e >&2; exit 4", "sh", "a 'b'"]})).expect("exec");
    assert!(out["pid"].as_i64().is_some_and(|p| p > 0), "{out}");
    assert_eq!(
        (&out["stdout"], &out["stderr"], &out["exit_code"], &out["truncated"]),
        (&json!("a 'b'\n"), &json!("e\n"), &json!(4), &json!(false))
    );
    let env = run(&mut s, "exec", json!({"program": "sh", "args": ["-c", "echo $SIMEE_Y"], "env": {"SIMEE_Y": "z"}})).expect("env");
    assert_eq!(env["stdout"], "z\n");
    // #3373: each long-running program here lets go of adb's pipes once adb is stopped, so the
    // capture's grace for a process holding them isn't waited out: `yes` ends on its own
    // (well past the cap) and `sleep` writes nowhere.
    let capped = run(&mut s, "exec", json!({"program": "sh", "args": ["-c", "yes | head -c 4096"], "max_bytes": 10})).expect("capped");
    assert_eq!(
        (&capped["stdout"], &capped["truncated"], &capped["exit_code"]),
        (&json!("y\ny\ny\ny\ny\n"), &json!(true), &Value::Null)
    );
    // The one-second limit is expired the moment the program has started, not waited out.
    let started = root.join("sleep-started");
    let marker = started.clone();
    let _expire = sim_android::testing::expire_call_when(move || marker.exists());
    let script = format!("touch '{}'; exec sleep 5 >/dev/null 2>&1", started.display());
    let sleeps = json!({"program": "sh", "args": ["-c", script], "timeout_s": 1});
    let err = run(&mut s, "exec", sleeps).expect_err("timeout");
    assert!(err.starts_with("`sh` timed out after 1s"), "{err}");
    assert_eq!(run(&mut s, "exec", json!({})), Err("missing string parameter `program`".into()));
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn exec_refuses_parameters_it_cant_pass_through() {
    let (mut s, root, adb, _emulator) = session("execparams");
    for args in [json!(["a", 1]), json!("a"), json!([null])] {
        assert_eq!(
            run(&mut s, "exec", json!({"program": "echo", "args": args})),
            Err(format!("`args` must be a list of strings, not {args}"))
        );
    }
    for env in [json!({"A": 1}), json!(["A=1"])] {
        let e = run(&mut s, "exec", json!({"program": "echo", "env": env})).expect_err("env");
        assert!(e.starts_with("`env` must be an object"), "{e}");
    }
    for timeout in [u64::MAX, 86_401] {
        assert_eq!(
            run(&mut s, "exec", json!({"program": "true", "timeout_s": timeout})),
            Err("timeout_s must be at most 86400 (a day)".into())
        );
    }
    assert!(adb.calls().is_empty(), "{:?}", adb.calls());
    std::fs::remove_dir_all(root).ok();
}

fn help_row(method: &str) -> Value {
    let help = call(&mut Session::default(), "help", &Value::Null).expect("help");
    help.as_array().and_then(|a| a.iter().find(|x| x["method"] == method)).cloned().expect(method)
}

#[test]
fn audio_state_volume_and_mute_work_on_both_platforms() {
    for method in ["audio_state", "audio_volume", "audio_mute"] {
        let row = help_row(method);
        assert_eq!(row["platforms"], json!(["android", "ios"]), "{method}");
        // The iOS device set stays an iOS parameter (#409's form).
        assert!(row["params"].as_str().is_some_and(|p| p.contains("iOS: set?")), "{row}");
    }
}

#[test]
fn audio_route_stays_ios_only_and_says_why() {
    let row = help_row("audio_route");
    assert_eq!(row["platforms"], json!(["ios"]));
    assert!(row["doc"].as_str().unwrap_or_default().contains("Android: not available"), "{row}");
    let (mut s, root, adb, _emulator) = session("audioios");
    let err = run(&mut s, "audio_route", json!({"scope": "output", "uid": "default"})).expect_err("ios only");
    assert_eq!(err, "`audio_route` isn't available on Android devices (it works on iOS)");
    assert!(adb.calls().is_empty(), "{:?}", adb.calls());
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn audio_capture_records_what_the_guest_plays_through_emus_tap() {
    for method in ["audio_capture_start", "audio_capture_stop"] {
        assert_eq!(help_row(method)["platforms"], json!(["android", "ios"]), "{method}");
    }
    let (mut s, root, adb, emulator) = session("audiocap");
    // A file of simee's own: measured, then removed, and no path in the result.
    let started = run(&mut s, "audio_capture_start", json!({})).expect("start");
    assert_eq!(started, json!({"capture_id": "android-phone", "started": {"device": "phone", "path": null}}));
    let state = root.join("avd/phone.avd/simee");
    assert!(state.join("audio-capture").exists());
    let err = run(&mut s, "audio_capture_start", json!({})).expect_err("one per device");
    assert!(err.contains("already capturing"), "{err}");
    // The stop needs no device: the id names it.
    let stopped = call(&mut s, "audio_capture_stop", &json!({"capture_id": "android-phone"})).expect("stop");
    assert_eq!((&stopped["frames"], &stopped["sample_rate"], &stopped["channels"]), (&json!(24_000), &json!(48_000), &json!(2)));
    assert_eq!((&stopped["duration_ms"], &stopped["dropped_frames"], &stopped["path"]), (&json!(500), &json!(0), &Value::Null));
    assert_eq!(stopped["format"], json!("48000 Hz 2 ch s16"));
    let hz = stopped["peak_hz"].as_f64().expect("a tone");
    assert!((hz - sim_android::testing::FAKE_TONE_HZ).abs() < 2.0, "the guest's tone: {hz} Hz");
    assert!((stopped["peak"].as_f64().expect("peak") - 0.25).abs() < 1e-3, "{stopped}");
    assert!((stopped["dbfs"].as_f64().expect("dbfs") + 15.05).abs() < 0.1, "{stopped}");
    let left: Vec<_> = std::fs::read_dir(&state).expect("state").flatten().map(|e| e.file_name()).collect();
    assert!(!left.iter().any(|n| n.to_string_lossy().starts_with("capture-") || n == "audio-capture"), "{left:?}");
    let err = call(&mut s, "audio_capture_stop", &json!({"capture_id": "android-phone"})).expect_err("stopped");
    assert!(err.contains("no capture running"), "{err}");

    // A path the caller names is kept and reported.
    let path = root.join("tone.wav");
    let started = run(&mut s, "audio_capture_start", json!({"path": path})).expect("start");
    assert_eq!(started["started"]["path"], json!(path.display().to_string()));
    let stopped = call(&mut s, "audio_capture_stop", &json!({"capture_id": "android-phone"})).expect("stop");
    assert_eq!(stopped["path"], json!(path.display().to_string()));
    let pcm = sim_core::wav::parse(&std::fs::read(&path).expect("kept")).expect("a WAV");
    assert_eq!(pcm.frames(), 24_000);

    // Refused before the console: a relative path, a file that exists, a host mute, a path the console would split, an unknown id.
    let before = emulator.console.lock().expect("console").len();
    let err = run(&mut s, "audio_capture_start", json!({"mute": true})).expect_err("no host mute");
    assert!(err.contains("`mute` isn't available on Android"), "{err}");
    let err = run(&mut s, "audio_capture_start", json!({"path": "tone.wav"})).expect_err("relative");
    assert!(err.contains("must be absolute"), "{err}");
    let err = run(&mut s, "audio_capture_start", json!({"path": path})).expect_err("exists");
    assert!(err.contains("already exists"), "{err}");
    assert_eq!(std::fs::read(&path).expect("untouched").len(), 96_044, "the existing file is not truncated");
    let err = run(&mut s, "audio_capture_start", json!({"path": "/tmp/a b.wav"})).expect_err("whitespace");
    assert!(err.contains("whitespace"), "{err}");
    assert_eq!(emulator.console.lock().expect("console").len(), before, "nothing sent");
    let err = call(&mut s, "audio_capture_stop", &json!({"capture_id": "android-nope"})).expect_err("no such AVD");
    assert!(err.starts_with("capture `android-nope`: "), "{err}");
    assert!(adb.calls().is_empty(), "the tap needs no adb: {:?}", adb.calls());
    std::fs::remove_dir_all(root).ok();
}

/// #2520: the guest's microphone goes through emu's console, with no adb.
#[test]
fn mic_source_feeds_the_guests_microphone_through_emus_console() {
    assert_eq!(help_row("mic_source")["platforms"], json!(["android", "ios"]));
    let (mut s, root, adb, emulator) = session("micsource");
    let none = run(&mut s, "mic_source", json!({})).expect("read");
    assert_eq!((&none["source"], &none["state"], &none["loop"]), (&json!("off"), &json!("off"), &Value::Null));
    // A path with a space reaches emu whole.
    let wav = root.join("a tone.wav");
    std::fs::write(&wav, sim_core::wav::encode_s16(48_000, 1, &sim_core::wav::tone_s16(440.0, 48_000, 1, 0.1, 0.5))).expect("wav");
    let set =
        run(&mut s, "mic_source", json!({"source": "file", "path": wav, "gain": 2, "loop": false, "delay_ms": 100})).expect("set");
    assert_eq!(set["path"], json!(wav.display().to_string()));
    assert_eq!(
        (&set["gain"], &set["loop"], &set["delay_ms"], &set["heard_ms"]),
        (&json!(2.0), &json!(false), &json!(100), &json!(1500))
    );
    assert_eq!(run(&mut s, "mic_source", json!({})).expect("read"), set, "a read says the same");
    let before = emulator.console.lock().expect("console").len();
    for (p, why) in [
        (json!({"source": "file", "path": root.join("none.wav")}), "none.wav"),
        (json!({"source": "tone", "bundle_id": "com.example"}), "`bundle_id` isn't available on Android"),
        (json!({"gain": 1}), "`gain` needs `source`"),
    ] {
        let e = run(&mut s, "mic_source", p).expect_err("refused");
        assert!(e.contains(why), "{e}");
    }
    assert_eq!(emulator.console.lock().expect("console").len(), before, "nothing sent");
    assert_eq!(run(&mut s, "mic_source", json!({"source": "off"})).expect("off")["source"], "off");
    assert!(adb.calls().is_empty(), "{:?}", adb.calls());
    std::fs::remove_dir_all(root).ok();
}

/// #2524: a simulated BLE peripheral goes through emu's console, with no adb and no stock path.
#[test]
fn ble_peripheral_starts_changes_and_stops_through_emus_console() {
    assert_eq!(help_row("ble_peripheral")["platforms"], json!(["android"]));
    let (mut s, root, adb, emulator) = session("bleperipheral");
    let services = json!([{"uuid": "180F", "characteristics": [{"uuid": "2A19", "properties": ["read", "notify"], "value": "5a"}]}]);
    let start = json!({"action": "start", "name": "Front door lock", "services": services, "address": "F0:F1:F2:F3:F4:F5"});
    let mut stock = start.clone();
    stock["backend"] = json!("stock");
    let e = run(&mut s, "ble_peripheral", stock).expect_err("no stock path");
    assert!(e.starts_with("unsupported: ") && e.contains("no stock path"), "{e}");
    assert!(emulator.console.lock().expect("console").is_empty(), "nothing sent");
    let on = run(&mut s, "ble_peripheral", start).expect("start");
    assert_eq!((&on["state"], &on["name"], &on["services"]), (&json!("advertising"), &json!("Front door lock"), &services));
    assert_eq!((&on["address"], &on["backend_used"]), (&json!("F0:F1:F2:F3:F4:F5"), &json!("native")));
    let set = run(&mut s, "ble_peripheral", json!({"action": "set", "characteristic": "2a19", "value": "10"})).expect("set");
    assert_eq!(set["services"][0]["characteristics"][0]["value"], "10");
    assert_eq!(run(&mut s, "ble_peripheral", json!({"action": "status"})).expect("status"), set, "a read says the same");
    let off = run(&mut s, "ble_peripheral", json!({"action": "stop"})).expect("stop");
    assert_eq!((&off["state"], &off["name"], &off["services"]), (&json!("off"), &Value::Null, &json!([])));
    assert!(adb.calls().is_empty(), "{:?}", adb.calls());
    std::fs::remove_dir_all(root).ok();
}

/// `touch` (#4207): an unknown phase lists the valid ones and `select` refuses a count of 0; a
/// one-shot process takes an `up` whose `down` ran in another (the CLI's sequence); a `down`
/// then `up` still goes through. The refusal of an `up` with no `down` is `touch_check_if`'s.
#[test]
fn touch_up_needs_a_down_and_select_needs_a_count() {
    let (mut s, root, _adb, _emulator) = session("touch-checks");
    crate::pin_holds_on_thread(false);
    run(&mut s, "touch", json!({"x": 1, "y": 2, "phase": "up"})).expect("up alone: its down ran in another CLI process");
    let e = run(&mut s, "touch", json!({"x": 1, "y": 2, "phase": "wiggle"})).expect_err("phase");
    assert!(e.contains("`wiggle`") && e.contains("down, move, up"), "{e}");
    run(&mut s, "touch", json!({"x": 1, "y": 2, "phase": "down"})).expect("down");
    run(&mut s, "touch", json!({"x": 1, "y": 2, "phase": "up"})).expect("up after down");
    let e = run(&mut s, "select", json!({"extent": "left", "count": 0})).expect_err("count 0");
    assert!(e.contains("at least 1"), "{e}");
    std::fs::remove_dir_all(root).ok();
}

/// `wait_settled`, `retry_if_no_change` and `system_alerts` (#4465, #4471) through the dispatcher
/// on a fake emulator: the tap reaches the display socket (stock: `input`), the reads and the
/// alert's press go to the fake UI reader, and a call that asks nothing reads nothing.
#[test]
fn tap_and_swipe_wait_retry_and_answer_alerts_through_the_dispatcher() {
    let (mut s, root, adb, emulator) = session("around");
    let state = crate::engine_tests::act_around_file::state();
    s.observe.android = Box::new(crate::engine_tests::act_around_file::FakeReader(state.clone()));
    let log = || state.lock().expect("state").log.clone();
    let fast = json!({"lead_ms": 0, "poll_ms": 5, "timeout_ms": 400});

    let plain = run(&mut s, "tap", json!({"x": 10, "y": 20, "backend": "native"})).expect("plain tap");
    assert_eq!(plain, json!({"backend_used": "native"}));
    assert!(log().is_empty(), "a call that asks nothing reads nothing: {:?}", log());

    state.lock().expect("state").alert_up = true;
    let r = run(&mut s, "tap", json!({"x": 10, "y": 20, "backend": "native", "wait_settled": fast, "system_alerts": "allow"}))
        .expect("tap");
    assert_eq!(r["backend_used"], "native");
    assert_eq!(r["settle"]["settled"], true);
    assert_eq!(r["system_alerts"]["before"]["answered"][0]["button"], "While using the app");
    assert!(log().iter().any(|l| l == "act 27 ffffffff00000017 click"), "{:?}", log());
    assert!(!sim_android::testing::wait_for(&emulator.display, 2).is_empty(), "both taps reached the display socket");

    // Stock: the tap is `input`, the wait reads the dump; a swipe takes the alert policy but no wait (AutoMobile settles after taps).
    let r = run(&mut s, "tap", json!({"x": 3, "y": 4, "backend": "stock", "wait_settled": fast})).expect("tap");
    assert_eq!((r["backend_used"].as_str(), r["settle"]["via"].as_str()), (Some("stock"), Some("uiautomator")));
    let r = run(&mut s, "swipe", json!({"x1": 1, "y1": 2, "x2": 3, "y2": 4, "backend": "stock", "system_alerts": "report"}))
        .expect("swipe");
    assert_eq!(r["system_alerts"]["before"]["reads"], 1);
    assert!(adb.calls().iter().any(|c| c.starts_with("shell input touchscreen swipe 1 2 3 4")), "{:?}", adb.calls());
    let e = run(&mut s, "swipe", json!({"x1": 1, "y1": 2, "x2": 3, "y2": 4, "wait_settled": true})).expect_err("swipe takes no wait");
    assert!(e.contains("wait_settled"), "{e}");
    // A button takes the policy alone (#4785).
    let r = run(&mut s, "button", json!({"button": "back", "backend": "stock", "system_alerts": "report"})).expect("button");
    assert_eq!((r["backend_used"].as_str(), &r["system_alerts"]["after"]["reads"]), (Some("stock"), &json!(1)), "{r}");
    let e = run(&mut s, "button", json!({"button": "back", "wait_settled": true})).expect_err("button takes no wait");
    assert!(e.contains("wait_settled"), "{e}");

    // A tap that changed nothing is repeated once.
    let before = adb.calls().iter().filter(|c| c.starts_with("shell input touchscreen tap 7 8")).count();
    let r = run(&mut s, "tap", json!({"x": 7, "y": 8, "backend": "stock", "retry_if_no_change": true})).expect("tap");
    assert_eq!(r["retry"], json!({"judged": "unchanged", "retried": true}));
    let after = adb.calls().iter().filter(|c| c.starts_with("shell input touchscreen tap 7 8")).count();
    assert_eq!(after - before, 2, "{:?}", adb.calls());

    // The parameters are Android's: iOS-only combinations and bad values are refused.
    let e = run(&mut s, "tap", json!({"x": 1, "y": 2, "wait_settled": "soon"})).expect_err("bad value");
    assert!(e.contains("wait_settled"), "{e}");
    std::fs::remove_dir_all(root).ok();
}

/// `display: virtual:<package>:<name>` and `overlay` (#4101): the display found by its key each
/// time, driven by the guest agent or by `input -d` and `screencap -d`, and never by the
/// built-in screen's socket and console.
#[test]
fn an_apps_display_is_tapped_and_shot_by_either_path() {
    const PROBE: &str = "virtual:dev.simee.dispprobe:Second screen";
    let (mut s, root, adb, emulator, agent) = agent_session("appdisplay");
    adb.put("dumpsys.display", sim_api_engine::SOURCE_______SIM_CORE_TESTDATA_DISPLAY_INVENTORY_APP_DISPLAYS_API36_LOGICAL_DISPLAYS_TXT);
    let listed = sim_api_engine::SOURCE_______SIM_CORE_TESTDATA_DISPLAY_INVENTORY_APP_DISPLAYS_API36_SURFACEFLINGER_DISPLAYS_TXT;
    adb.put("dumpsys.sf-displays", listed);
    let last = || agent.requests.lock().expect("requests").last().cloned().expect("a request");

    let screen = run(&mut s, "screen", json!({"display": PROBE})).expect("screen");
    assert_eq!((&screen["width"], &screen["height"]), (&json!(800), &json!(480)));

    let native = run(&mut s, "tap", json!({"x": 700, "y": 40, "display": PROBE, "backend": "native"})).expect("native tap");
    let sent = last();
    assert_eq!((&sent["op"], &sent["display"], &sent["events"][0]["x"]), (&json!("motion"), &json!(2), &json!(700.0)));
    let stock = run(&mut s, "tap", json!({"x": 700, "y": 40, "display": PROBE, "backend": "stock"})).expect("stock tap");
    assert_eq!(sim_core::backend::parity_diff(&native, &stock, &[]), Vec::<String>::new());
    let across = json!({"x1": 10, "y1": 400, "x2": 10, "y2": 100, "duration_ms": 200, "display": "overlay", "backend": "stock"});
    run(&mut s, "swipe", across.clone()).expect("stock swipe");
    for want in ["shell input touchscreen -d 2 tap 700 40", "shell input touchscreen -d 3 swipe 10 400 10 100 200"] {
        assert!(adb.calls().iter().any(|c| c == want), "{want} in {:?}", adb.calls());
    }
    let mut native = across;
    native["backend"] = json!("native");
    native["settle"] = json!(true);
    run(&mut s, "swipe", native).expect("native swipe");
    assert_eq!(last()["display"], 3);
    assert!(emulator.display.lock().expect("lines").is_empty(), "the built-in screen was not touched");

    let native = run(&mut s, "screenshot", json!({"display": PROBE, "backend": "native"})).expect("native shot");
    assert_eq!((&last()["op"], &last()["layer_stack"], &last()["width"]), (&json!("capture"), &json!(2), &json!(800)));
    let stock = run(&mut s, "screenshot", json!({"display": PROBE, "backend": "stock"})).expect("stock shot");
    assert_eq!((native["width"].as_u64(), &native["png"]), (Some(2), &stock["png"]));
    assert!(adb.calls().iter().any(|c| c == "exec-out screencap -p -d 11529215046706542063"), "{:?}", adb.calls());

    let e = run(&mut s, "tap", json!({"x": 1, "y": 2, "display": "virtual:dev.simee.dispprobe:Third"})).expect_err("no such display");
    assert_eq!(e, format!("no display `virtual:dev.simee.dispprobe:Third`: the device has main, {PROBE}, overlay:1"));
    let e = run(&mut s, "tap", json!({"x": 801, "y": 2, "display": PROBE})).expect_err("off it");
    assert!(e.contains("800") && e.contains(PROBE), "{e}");
    let e = run(&mut s, "scroll", json!({"x": 1, "y": 2, "dy": 100, "display": "overlay:1"})).expect_err("scroll");
    assert!(e.contains("works with screen, screenshot, tap and swipe, not `scroll`"), "{e}");
    // Android 11's SurfaceFlinger lists no virtual display: stock says so, and auto runs native.
    adb.remove("dumpsys.sf-displays");
    let e = run(&mut s, "screenshot", json!({"display": PROBE, "backend": "stock"})).expect_err("no id");
    assert!(e.contains("use backend native"), "{e}");
    let shot = run(&mut s, "screenshot", json!({"display": PROBE})).expect("auto");
    assert_eq!(shot["backend_used"], "native");
    std::fs::remove_dir_all(root).ok();
}

/// `tap`, `swipe` and `button` (#2452): native plays the display socket and the console, stock
/// runs `adb shell input`; both answer alike. `auto` falls back to stock under the stock
/// emulator (no display socket) for touch, a failing `input` is an error though it exits 0, and
/// what `input` can't do is refused before the device.
#[test]
fn tap_swipe_and_button_run_by_either_path() {
    let (mut s, root, adb, emulator) = session("input");
    let tap = run(&mut s, "tap", json!({"x": 10, "y": 20, "backend": "native"})).expect("native tap");
    assert_eq!(tap, json!({"backend_used": "native"}));
    // The fake's socket thread records the line when it is scheduled, not before `tap` returns.
    assert!(!sim_android::testing::wait_for(&emulator.display, 1).is_empty(), "the touch reached the display socket");
    let stock = run(&mut s, "tap", json!({"x": 10.4, "y": 19.6, "backend": "stock"})).expect("stock tap");
    assert_eq!(sim_core::backend::parity_diff(&tap, &stock, &[]), Vec::<String>::new(), "both paths answer alike");
    run(&mut s, "tap", json!({"x": 5, "y": 6, "hold_ms": 600, "backend": "stock"})).expect("held");
    run(&mut s, "swipe", json!({"x1": 300, "y1": 900, "x2": 300, "y2": 300, "duration_ms": 200, "backend": "stock"})).expect("swipe");
    run(&mut s, "swipe", json!({"x1": 1, "y1": 2, "x2": 3, "y2": 4, "backend": "native"})).expect("native swipe");
    let calls = adb.calls();
    for want in [
        "shell input touchscreen tap 10 20",
        "shell input touchscreen swipe 5 6 5 6 600",
        "shell input touchscreen swipe 300 900 300 300 200",
    ] {
        assert!(calls.iter().any(|c| c == want), "{want} in {calls:?}");
    }

    let sent = || emulator.console.lock().expect("log").iter().filter(|l| l.starts_with("event send EV_KEY")).count();
    let before = sent();
    let home = run(&mut s, "button", json!({"button": "home", "backend": "native"})).expect("native button");
    assert_eq!(home, json!({"backend_used": "native"}));
    assert_eq!(sent(), before + 2, "down and up over the console");
    run(&mut s, "button", json!({"button": "volume-up", "backend": "stock"})).expect("stock button");
    run(&mut s, "button", json!({"button": "recents", "hold_ms": 500, "backend": "stock"})).expect("held button");
    let calls = adb.calls();
    assert!(calls.iter().any(|c| c == "shell input keyevent 24"), "{calls:?}");
    assert!(calls.iter().any(|c| c == "shell input keyevent --duration 500 187"), "{calls:?}");
    assert_eq!(sent(), before + 2, "stock never touched the console");

    // Refused before anything reaches adb: Apple-only buttons, `settle`, bad pixels.
    let n = adb.calls().len();
    let e = run(&mut s, "button", json!({"button": "siri", "backend": "stock"})).expect_err("no siri");
    assert!(e.contains("doesn't exist on Android"), "{e}");
    let e = run(&mut s, "swipe", json!({"x1": 1, "y1": 2, "x2": 3, "y2": 4, "settle": true, "backend": "stock"})).expect_err("settle");
    assert!(e.contains("settle"), "{e}");
    let e = run(&mut s, "tap", json!({"x": -4, "y": 2, "backend": "stock"})).expect_err("negative");
    assert!(e.contains("`x` must be a pixel"), "{e}");
    assert_eq!(adb.calls().len(), n);

    // `input` prints its failures and exits 0.
    adb.put("input.error", b"java.lang.SecurityException: Injecting input events requires INJECT_EVENTS\n");
    let e = run(&mut s, "tap", json!({"x": 1, "y": 2, "backend": "stock"})).expect_err("input failed");
    assert!(e.contains("INJECT_EVENTS"), "{e}");
    let _ = std::fs::remove_dir_all(root);
}

/// Under the stock emulator (no display socket) `auto` runs `tap` and `swipe` by adb and says
/// why; `native` is refused with the fix; `button` stays native (the stock console takes it).
#[test]
fn touch_and_keys_fall_back_to_adb_under_the_stock_emulator() {
    let root = sim_core::scratch::Scratch::short("sa-app-inputstock");
    let image = root.join("sdk/system-images/android-36/google_apis/x86_64");
    std::fs::create_dir_all(&image).expect("image dir");
    std::fs::write(image.join("system.img"), b"s").expect("system.img");
    std::fs::write(image.join("source.properties"), "AndroidVersion.ApiLevel=36\nSystemImage.TagId=google_apis\n").expect("props");
    let mut android = sim_android::Android::new(emu_avd::Env { sdk_root: Some(root.join("sdk")), avd_home: root.join("avd") });
    android.running_dir = Some(root.join("running"));
    android.create("phone", "system-images;android-36;google_apis;x86_64", None).expect("create");
    let adb = fake_adb(&android);
    let emulator = sim_android::testing::fake_stock_emulator(&android, "phone");
    let mut s = Session::with_android(android);
    let tap = run(&mut s, "tap", json!({"x": 7, "y": 8})).expect("auto");
    assert_eq!(tap["backend_used"], "stock", "{tap}");
    assert!(tap["fallback_reason"].as_str().is_some_and(|r| r.contains("needs simee's emu")), "{tap}");
    assert!(adb.calls().iter().any(|c| c == "shell input touchscreen tap 7 8"), "{:?}", adb.calls());
    let e = run(&mut s, "swipe", json!({"x1": 1, "y1": 2, "x2": 3, "y2": 4, "backend": "native"})).expect_err("no display socket");
    assert!(e.contains("needs simee's emu"), "{e}");
    // Its console answers OK to a key and passes none on (#5656), so `auto` presses with adb's
    // `input` and says why, `native` is refused, and a key by usage and text go the same way.
    for (method, p, call) in [
        ("key", json!({"android_keycode": "BACK"}), "shell input keyevent 4"),
        ("button", json!({"button": "home"}), "shell input keyevent 3"),
    ] {
        let out = run(&mut s, method, p.clone()).expect("auto");
        assert_eq!(out["backend_used"], "stock", "{out}");
        assert!(out["fallback_reason"].as_str().is_some_and(|r| r.contains("stock emulator")), "{out}");
        assert!(adb.calls().iter().any(|c| c == call), "{call}: {:?}", adb.calls());
        let mut native = p;
        native["backend"] = json!("native");
        assert!(run(&mut s, method, native).expect_err("native").contains("stock emulator"));
    }
    run(&mut s, "key", json!({"usage": 40})).expect("return");
    run(&mut s, "type", json!({"text": "hi"})).expect("type");
    let calls = adb.calls();
    assert!(calls.iter().any(|c| c == "shell input keyevent 66") && calls.iter().any(|c| c == "shell input text 'hi'"), "{calls:?}");
    assert!(!emulator.console.lock().expect("log").iter().any(|l| l.starts_with("event send")), "no key went to the console");

    // touch_latency (#2521) reads frames off emu's display socket: refused under the stock
    // emulator, and a bad parameter before that, each before the overlay's setting is touched.
    let before = adb.calls().len();
    let e = run(&mut s, "touch_latency", json!({"samples": 0})).expect_err("samples");
    assert!(e.contains("1 to 500"), "{e}");
    let e = run(&mut s, "touch_latency", json!({"gesture": "swipe"})).expect_err("no display socket");
    assert!(e.contains("needs simee's emu"), "{e}");
    assert!(!adb.calls()[before..].iter().any(|c| c.contains("settings")), "{:?}", adb.calls());
}

/// With TalkBack on, a stock tap for an element is refused before the dump that would restart TalkBack (#6066).
#[test]
fn a_stock_tap_for_an_element_reads_no_screen_while_talkback_is_on() {
    let (mut s, root, adb, _emulator) = session("readerstock");
    let state = root.join("sdk/platform-tools/dumpsys.accessibility");
    let hello = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes" ?><hierarchy rotation="0"><node index="0" text="Hello" resource-id="" class="android.widget.Button" package="com.example.app" content-desc="" clickable="true" enabled="true" bounds="[0,0][100,50]" /></hierarchy>"#;
    std::fs::write(root.join("sdk/platform-tools/uiautomator.xml"), hello).expect("screen");
    let mut go = |method: &str, said: &str| {
        std::fs::write(&state, said).expect("state");
        let before = adb.calls().len();
        let mut p = json!({"selector": {"text": "Hello"}, "backend": "stock"});
        if method == "type" {
            p["text"] = json!("a");
        }
        let out = run(&mut s, method, p);
        let calls = adb.calls().split_off(before);
        (out, calls.iter().any(|c| c.contains("uiautomator")), calls.iter().any(|c| c.contains("shell input")))
    };
    for method in ["tap", "type"] {
        let (out, read, sent) = go(method, "{id=0, touchExplorationEnabled=true}");
        let e = out.expect_err("TalkBack is on");
        assert!(e.starts_with("unsupported: ") && !read && !sent, "{method}: {e}");
        let (out, read, sent) = go(method, "");
        let e = out.expect_err("unread");
        assert!(e.starts_with(sim_android::ui::NOT_SENT) && !read && !sent, "{method}: {e}");
    }
    let (out, read, sent) = go("tap", "{id=0, touchExplorationEnabled=false}");
    assert!(out.is_ok() && read && sent, "as before with TalkBack off: {out:?}");
    // The methods that find their own elements (#6161).
    std::fs::write(&state, "{id=0, touchExplorationEnabled=true}").expect("state");
    for (method, p) in [
        ("set_ui_state", json!({"fields": [{"selector": {"text": "Hello"}, "value": "a"}], "backend": "stock"})),
        ("share_sheet", json!({"action": "select", "label": "Hello", "backend": "stock"})),
        ("notification", json!({"action": "tap", "title": "Hello", "backend": "stock"})),
    ] {
        let before = adb.calls().len();
        let e = run(&mut s, method, p).expect_err("TalkBack is on");
        assert!(e.starts_with("unsupported: ") && e.contains(method), "{e}");
        assert!(!adb.calls()[before..].iter().any(|c| c.contains("uiautomator") || c.contains("shell input")), "{method}");
    }
}

/// With TalkBack on, a swipe for no element is refused before it is sent, and a caller's own goes out (#6161).
#[test]
fn a_swipe_talkback_would_take_isnt_sent_for_a_method_that_counts_on_it() {
    use crate::reader_press::{Takes, by_touch, note, was_taken};
    let (mut s, _root, _adb, _emulator) = session("readerswipe");
    let swipe = json!({"x1": 10, "y1": 300, "x2": 10, "y2": 100, "duration_ms": 10, "backend": "native"});
    note(Takes::Yes);
    let e = by_touch("by hand", || run(&mut s, "swipe", swipe.clone())).expect_err("TalkBack takes it");
    assert!(was_taken(&e) && e.ends_with("by hand"), "{e}");
    run(&mut s, "swipe", swipe.clone()).expect("the caller's own");
    note(Takes::No);
    by_touch("by hand", || run(&mut s, "swipe", swipe)).expect("TalkBack is off");
}

/// A TV has no touch screen: `tap` and `swipe` refuse it with no `backend` too (`auto` must not
/// turn the refusal into an adb touch), before any adb call.
#[test]
fn touch_on_a_tv_is_refused_on_every_path() {
    let root = sim_core::scratch::Scratch::short("sa-app-inputtv");
    let image = root.join("sdk/system-images/android-34/android-tv/x86_64");
    std::fs::create_dir_all(&image).expect("image dir");
    std::fs::write(image.join("system.img"), b"s").expect("system.img");
    std::fs::write(image.join("source.properties"), "AndroidVersion.ApiLevel=34\nSystemImage.TagId=android-tv\n").expect("props");
    let mut android = sim_android::Android::new(emu_avd::Env { sdk_root: Some(root.join("sdk")), avd_home: root.join("avd") });
    android.running_dir = Some(root.join("running"));
    android.create("phone", "system-images;android-34;android-tv;x86_64", None).expect("create");
    let adb = fake_adb(&android);
    let _emulator = sim_android::testing::fake_stock_emulator(&android, "phone");
    let mut s = Session::with_android(android);
    let n = adb.calls().len();
    for backend in [None, Some("stock"), Some("native")] {
        for (method, p) in [("tap", json!({"x": 1, "y": 2})), ("swipe", json!({"x1": 1, "y1": 2, "x2": 3, "y2": 4}))] {
            let mut p = p;
            if let Some(b) = backend {
                p["backend"] = json!(b);
            }
            let e = run(&mut s, method, p).expect_err("no touch screen");
            assert!(e.contains("no touch screen"), "{method} {backend:?}: {e}");
        }
    }
    // A bad request is refused alike on every path, before the device.
    let e = run(&mut s, "tap", json!({"x": -1, "y": 2})).expect_err("negative");
    assert!(e.contains("`x` must be a pixel"), "{e}");
    assert_eq!(adb.calls().len(), n, "no adb call");
}

/// `wait_idle` (#2448): native counts emu's frames, stock the app's (every process summed);
/// under the stock emulator `auto` falls back to stock and says why; `native` there is refused.
#[test]
fn wait_idle_waits_on_either_count_and_falls_back_under_the_stock_emulator() {
    let (mut s, root, adb, _emulator) = session("idle");
    let native = run(&mut s, "wait_idle", json!({"quiet_ms": 40})).expect("native");
    assert_eq!((&native["backend_used"], &native["frames"]), (&json!("native"), &json!(0)), "{native}");
    assert!(native["waited_ms"].as_u64().is_some_and(|w| w >= 40), "{native}");
    assert!(native.get("bundle_id").is_none() && native.get("fallback_reason").is_none(), "{native}");
    let stock = run(&mut s, "wait_idle", json!({"quiet_ms": 40, "backend": "stock"})).expect("stock");
    assert_eq!((&stock["backend_used"], &stock["bundle_id"]), (&json!("stock"), &json!("com.example.app")), "{stock}");
    let calls = adb.calls();
    assert!(calls.iter().any(|c| c.contains("dumpsys gfxinfo com.example.app | grep -F 'Total frames rendered:'")), "{calls:?}");
    // A report that never comes is waited for to the timeout, then named.
    let e = run(&mut s, "wait_idle", json!({"quiet_ms": 40, "timeout_ms": 200, "backend": "stock", "bundle_id": "com.example.gone"}))
        .expect_err("no report");
    assert!(e.contains("com.example.gone has no frame report after 200 ms"), "{e}");
    assert!(
        run(&mut s, "wait_idle", json!({"quiet_ms": 400, "timeout_ms": 100})).expect_err("options").contains("shorter than quiet_ms")
    );
    std::fs::remove_dir_all(&root).ok();

    let root = sim_core::scratch::Scratch::short("sa-app-idlestock");
    let image = root.join("sdk/system-images/android-36/google_apis/x86_64");
    std::fs::create_dir_all(&image).expect("image dir");
    std::fs::write(image.join("system.img"), b"s").expect("system.img");
    std::fs::write(image.join("source.properties"), "AndroidVersion.ApiLevel=36\nSystemImage.TagId=google_apis\n").expect("props");
    let mut android = sim_android::Android::new(emu_avd::Env { sdk_root: Some(root.join("sdk")), avd_home: root.join("avd") });
    android.running_dir = Some(root.join("running"));
    android.create("phone", "system-images;android-36;google_apis;x86_64", None).expect("create");
    let _adb = fake_adb(&android);
    let _emulator = sim_android::testing::fake_stock_emulator(&android, "phone");
    let mut s = Session::with_android(android);
    let auto = run(&mut s, "wait_idle", json!({"quiet_ms": 40})).expect("auto");
    assert_eq!(auto["backend_used"], "stock", "{auto}");
    assert!(auto["fallback_reason"].as_str().is_some_and(|r| r.contains("needs simee's emu")), "{auto}");
    let e = run(&mut s, "wait_idle", json!({"quiet_ms": 40, "backend": "native"})).expect_err("no counter");
    assert!(e.contains("needs simee's emu"), "{e}");
}

/// `wait_idle {criterion: jank}` (#4477, #4556) on both paths: the guest agent's reports read as
/// adb's do, `auto` takes the agent, and falls back to adb when it can't answer.
#[test]
fn wait_idle_for_jank_reads_the_same_reports_through_the_agent_and_adb() {
    let (mut s, root, adb, _emulator, agent) = agent_session("idle-jank");
    agent.shell_through(&root.join("sdk/platform-tools/adb"));
    let jank = |more: Value| {
        let mut p = json!({"criterion": "jank", "quiet_ms": 20});
        p.as_object_mut().expect("object").extend(more.as_object().expect("object").clone());
        p
    };
    let native = run(&mut s, "wait_idle", jank(json!({"backend": "native"}))).expect("native");
    let stock = run(&mut s, "wait_idle", jank(json!({"backend": "stock"}))).expect("stock");
    for (r, backend) in [(&native, "native"), (&stock, "stock")] {
        assert_eq!(
            (&r["backend_used"], &r["bundle_id"], &r["criterion"]),
            (&json!(backend), &json!("com.example.app"), &json!("jank"))
        );
        assert!(r["polls"].as_u64().is_some_and(|n| n >= 1) && r["waited_ms"].as_u64().is_some_and(|w| w >= 20), "{r}");
    }
    let asked = agent.requests.lock().expect("requests").clone();
    let gfx: Vec<&Value> = asked.iter().filter(|r| r["service"] == "gfxinfo").map(|r| &r["args"]).collect();
    assert_eq!(gfx[0], &json!(["com.example.app", "reset"]), "zeroed before the first read: {gfx:?}");
    assert!(gfx.len() >= 2 && gfx[1..].iter().all(|a| **a == json!(["com.example.app"])), "{gfx:?}");
    // The names stock refuses, native does, and asks the guest nothing.
    let (before, calls) = (agent.requests.lock().expect("requests").len(), adb.calls().len());
    run(&mut s, "wait_idle", jank(json!({"backend": "native", "bundle_id": "com.x;reboot"}))).expect_err("a name");
    let asked = agent.requests.lock().expect("requests")[before..].to_vec();
    assert!(asked.iter().all(|r| r["op"] == "ping"), "{asked:?}");
    assert!(adb.calls()[calls..].iter().all(|c| !c.contains("reboot")), "{:?}", adb.calls());
    // Named by the caller, the app in front isn't asked for.
    let auto = run(&mut s, "wait_idle", jank(json!({"bundle_id": "com.example.app"}))).expect("auto");
    assert_eq!(auto["backend_used"], "native", "{auto}");
    let asked = agent.requests.lock().expect("requests")[before..].to_vec();
    assert!(asked.iter().all(|r| r["service"] != "activity"), "{asked:?}");
    agent.shell_off();
    run(&mut s, "wait_idle", jank(json!({"backend": "native"}))).expect_err("no guest");
    let auto = run(&mut s, "wait_idle", jank(json!({}))).expect("auto falls back");
    assert_eq!(auto["backend_used"], "stock", "{auto}");
    assert!(auto["fallback_reason"].is_string(), "{auto}");
    std::fs::remove_dir_all(root).ok();
}

/// `wait_idle`'s stock path (#2622) waits for an app that hasn't drawn yet (right after
/// `launch`) instead of failing, and follows another app coming to the front when no
/// `bundle_id` is given. The fake changes with the number of questions asked, not the clock.
#[test]
fn wait_idle_stock_waits_for_a_first_frame_and_follows_the_front_app() {
    let (mut s, root, adb, _emulator) = session("idlelate");
    // `late` has no report for two reads: the wait sees it appear, then reads it again.
    let late = run(&mut s, "wait_idle", json!({"quiet_ms": 40, "backend": "stock", "bundle_id": "com.example.late"}))
        .expect("waits for the first frame");
    assert_eq!(late["bundle_id"], "com.example.late", "{late}");
    assert!(late["frames"].as_u64().is_some_and(|f| f >= 1), "{late}");
    let asked = adb.calls().iter().filter(|c| c.contains("dumpsys gfxinfo com.example.late")).count();
    assert!(asked >= 4, "two reads with a report: {asked}");

    // The front app changes after the third question: followed, and counted as activity.
    adb.put("foreground.switch", b"3 com.example.other");
    let front = run(&mut s, "wait_idle", json!({"quiet_ms": 40, "backend": "stock"})).expect("follows the front app");
    assert_eq!(front["bundle_id"], "com.example.other", "{front}");
    assert!(front["frames"].as_u64().is_some_and(|f| f >= 1), "{front}");
    // Pinned to a `bundle_id`, a change in front is not followed.
    let pinned = run(&mut s, "wait_idle", json!({"quiet_ms": 40, "backend": "stock", "bundle_id": "com.example.app"})).expect("pinned");
    assert_eq!(pinned["bundle_id"], "com.example.app", "{pinned}");
    std::fs::remove_dir_all(root).ok();
}

/// `screenshot: true` answers with the still screen, as `screenshot` does, on both paths, and
/// the result keeps the wait's own backend stamp.
#[test]
fn wait_idle_with_a_screenshot_answers_the_still_screen_on_android() {
    let (mut s, root, _adb, _emulator) = session("idleshot");
    for backend in ["native", "stock"] {
        let r = run(&mut s, "wait_idle", json!({"quiet_ms": 40, "screenshot": true, "backend": backend})).expect(backend);
        assert_eq!(r["backend_used"], backend, "{r}");
        assert_eq!((r["width"].as_u64(), r["height"].as_u64()), (Some(2), Some(1)), "{backend}: {r}");
        assert!(r["waited_ms"].as_u64().is_some(), "{backend}: {r}");
    }
    let plain = run(&mut s, "wait_idle", json!({"quiet_ms": 40})).expect("plain");
    assert!(plain.get("width").is_none(), "{plain}");
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn audio_capture_needs_simees_emu() {
    let root = sim_core::scratch::Scratch::short("sa-app-audiostock");
    let image = root.join("sdk/system-images/android-36/google_apis/x86_64");
    std::fs::create_dir_all(&image).expect("image dir");
    std::fs::write(image.join("system.img"), b"s").expect("system.img");
    std::fs::write(image.join("source.properties"), "AndroidVersion.ApiLevel=36\nSystemImage.TagId=google_apis\n").expect("props");
    let mut android = sim_android::Android::new(emu_avd::Env { sdk_root: Some(root.join("sdk")), avd_home: root.join("avd") });
    android.running_dir = Some(root.join("running"));
    android.create("phone", "system-images;android-36;google_apis;x86_64", None).expect("create");
    let _emulator = sim_android::testing::fake_stock_emulator(&android, "phone");
    let mut s = Session::with_android(android);
    let err = run(&mut s, "audio_capture_start", json!({})).expect_err("stock");
    assert!(err.contains("needs simee's emu"), "{err}");
}

/// The iOS side is untouched: the same platforms and the same result shapes.
#[test]
fn the_ios_audio_methods_keep_their_shapes() {
    use crate::methods::platforms;
    use sim_core::platform::Platform;
    for method in ["audio_state", "audio_volume", "audio_route", "audio_capture_start", "audio_capture_stop", "audio_mute"] {
        assert!(platforms(method).contains(&Platform::Ios), "{method}");
    }
    let shape = |m: &str| {
        crate::outputs::OUTPUTS.iter().find(|(name, _)| *name == m).map(|(_, s)| s.split_whitespace().collect::<Vec<_>>().join(" "))
    };
    assert_eq!(shape("audio_state").as_deref(), Some("{settings: object|null, muted: boolean, host_devices: [object]|null}"));
    assert_eq!(shape("audio_volume").as_deref(), Some("null"));
    assert_eq!(shape("audio_mute").as_deref(), Some("{muted: boolean}"));
}

#[test]
fn audio_state_answers_in_the_ios_shape_from_dumpsys_audio() {
    let (mut s, root, adb, _emulator) = session("audiostate");
    let state = run(&mut s, "audio_state", json!({})).expect("audio_state");
    assert_eq!((&state["muted"], &state["host_devices"]), (&json!(false), &Value::Null), "{state}");
    let settings = &state["settings"];
    // The media stream's index 5 of 0..25, as audio_volume's level.
    assert_eq!(settings["volume"], json!(20), "{settings}");
    assert_eq!(settings["ringer_mode"], json!("VIBRATE"), "the external mode, what the user sees: {settings}");
    assert_eq!(settings["focus_owner"], json!("com.example.app"), "the top of the focus stack: {settings}");
    assert_eq!(
        settings["focus"][1],
        json!({"package": "com.example.app", "uid": 10190, "gain": "GAIN",
            "client": "android.media.AudioManager@6b7c8d9com.example.app.Player@1a2b3c"})
    );
    let streams = settings["streams"].as_array().expect("streams");
    assert_eq!(streams.iter().map(|s| s["stream"].clone()).collect::<Vec<_>>(), [json!("voice_call"), json!("ring"), json!("music")]);
    assert_eq!(streams[2], json!({"stream": "music", "volume": 5, "min": 0, "max": 25, "muted": false, "devices": ["speaker"]}));
    assert_eq!(adb.calls(), ["shell dumpsys audio"]);
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn audio_volume_scales_the_level_to_the_media_streams_range() {
    let (mut s, root, adb, _emulator) = session("audiovol");
    assert_eq!(run(&mut s, "audio_volume", json!({"level": 60})), Ok(Value::Null));
    assert_eq!(
        adb.calls(),
        [
            "shell cmd media_session volume --stream 3 --get",
            "shell cmd media_session volume --stream 3 --set 15 --get",
            "shell rm -f /data/local/tmp/simee-media-mute"
        ]
    );
    assert_eq!(run(&mut s, "audio_state", json!({})).expect("state")["settings"]["volume"], json!(60));
    // 100 is the stream's top index; a level over it is refused (#4192).
    assert_eq!(run(&mut s, "audio_volume", json!({"level": 100})), Ok(Value::Null));
    assert!(adb.calls().iter().any(|c| c.ends_with("--set 25 --get")), "{:?}", adb.calls());
    let before = adb.calls().len();
    assert!(run(&mut s, "audio_volume", json!({"level": 150})).expect_err("150").contains("0 to 100"));
    assert_eq!(adb.calls().len(), before, "refused before adb");
    assert_eq!(run(&mut s, "audio_volume", json!({"level": 0})), Ok(Value::Null));
    assert_eq!(run(&mut s, "audio_state", json!({})).expect("state")["settings"]["streams"][2]["volume"], json!(0));
    let before = adb.calls().len();
    assert_eq!(run(&mut s, "audio_volume", json!({})), Err("missing number parameter `level`".into()));
    assert_eq!(
        run(&mut s, "audio_volume", json!({"level": "loud"})),
        Err("`level` must be a whole number from 0 to 100, not \"loud\"".into())
    );
    assert_eq!(adb.calls().len(), before, "refused before adb");
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn audio_volume_uses_the_media_tool_on_older_images() {
    let (mut s, root, adb, _emulator) = session("audioold");
    adb.image("old-media");
    assert_eq!(run(&mut s, "audio_volume", json!({"level": 100})), Ok(Value::Null));
    let calls = adb.calls();
    assert_eq!(
        calls,
        [
            "shell cmd media_session volume --stream 3 --get",
            "shell media volume --stream 3 --get",
            "shell cmd media_session volume --stream 3 --set 25 --get",
            "shell media volume --stream 3 --set 25 --get",
            "shell rm -f /data/local/tmp/simee-media-mute",
        ]
    );
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn audio_mute_mutes_the_media_stream_and_reads_it_back() {
    let (mut s, root, adb, _emulator) = session("audiomute");
    assert_eq!(run(&mut s, "audio_mute", json!({"on": true})), Ok(json!({"muted": true})));
    assert_eq!(adb.calls(), ["shell getprop ro.build.version.sdk", "shell cmd audio adj-mute 3", "shell dumpsys audio"]);
    assert_eq!(run(&mut s, "audio_state", json!({})).expect("state")["muted"], json!(true));
    assert_eq!(run(&mut s, "audio_mute", json!({"on": false})), Ok(json!({"muted": false})));
    assert_eq!(run(&mut s, "audio_state", json!({})).expect("state")["muted"], json!(false));
    let before = adb.calls().len();
    assert_eq!(run(&mut s, "audio_mute", json!({})), Err("missing boolean parameter `on`".into()));
    assert_eq!(adb.calls().len(), before, "refused before adb");
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn audio_mute_on_api_34_sets_the_volume_to_0_and_restores_it() {
    let (mut s, root, adb, _emulator) = session("audio34");
    adb.image("api34");
    // API 34 refuses the shell's VolumeCtrl: the set goes again as root.
    assert_eq!(run(&mut s, "audio_volume", json!({"level": 40})), Ok(Value::Null));
    assert_eq!(
        adb.calls()[1..],
        [
            "shell cmd media_session volume --stream 3 --set 10 --get",
            "shell su 0 cmd media_session volume --stream 3 --set 10 --get",
            "shell rm -f /data/local/tmp/simee-media-mute"
        ]
    );
    let before = adb.calls().len();
    assert_eq!(run(&mut s, "audio_mute", json!({"on": true})), Ok(json!({"muted": true})));
    let calls = adb.calls()[before..].to_vec();
    assert!(!calls.iter().any(|c| c.contains("adj-mute")), "never sent a command API 34 ignores: {calls:?}");
    assert!(calls.contains(&"shell echo 10 > /data/local/tmp/simee-media-mute".to_owned()), "{calls:?}");
    assert!(calls.contains(&"shell su 0 cmd media_session volume --stream 3 --set 0 --get".to_owned()), "{calls:?}");
    let state = run(&mut s, "audio_state", json!({})).expect("state");
    assert_eq!((&state["muted"], &state["settings"]["volume"]), (&json!(true), &json!(0)));
    // Muting a muted stream keeps the volume it replaced.
    assert_eq!(run(&mut s, "audio_mute", json!({"on": true})), Ok(json!({"muted": true})));
    assert_eq!(run(&mut s, "audio_mute", json!({"on": false})), Ok(json!({"muted": false})));
    let state = run(&mut s, "audio_state", json!({})).expect("state");
    assert_eq!((&state["muted"], &state["settings"]["volume"]), (&json!(false), &json!(40)), "the volume came back");
    // Unmuting an unmuted stream changes nothing; one muted some other way gets the middle.
    let before = adb.calls().len();
    assert_eq!(run(&mut s, "audio_mute", json!({"on": false})), Ok(json!({"muted": false})));
    assert!(!adb.calls()[before..].iter().any(|c| c.contains("--set")), "{:?}", adb.calls());
    assert_eq!(run(&mut s, "audio_volume", json!({"level": 0})), Ok(Value::Null));
    assert_eq!(run(&mut s, "audio_mute", json!({"on": false})), Ok(json!({"muted": false})));
    assert_eq!(run(&mut s, "audio_state", json!({})).expect("state")["settings"]["volume"], json!(52));
    // A volume set while muted forgets the kept index: the unmute doesn't restore a stale one.
    assert_eq!(run(&mut s, "audio_volume", json!({"level": 40})), Ok(Value::Null));
    assert_eq!(run(&mut s, "audio_mute", json!({"on": true})), Ok(json!({"muted": true})));
    assert_eq!(run(&mut s, "audio_volume", json!({"level": 80})), Ok(Value::Null));
    assert!(adb.calls().iter().any(|c| c == "shell rm -f /data/local/tmp/simee-media-mute"), "{:?}", adb.calls());
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn audio_on_api_34_without_root_says_why_the_volume_stays() {
    let (mut s, root, adb, _emulator) = session("audio34noroot");
    adb.image("api34");
    adb.no_root();
    let err = run(&mut s, "audio_volume", json!({"level": 40})).expect_err("no root");
    assert!(err.contains("didn't change") && err.contains("no root shell"), "{err}");
    let err = run(&mut s, "audio_mute", json!({"on": true})).expect_err("no root");
    assert!(err.contains("no root shell"), "{err}");
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn a_volume_or_mute_that_does_not_apply_is_an_error() {
    let (mut s, root, adb, _emulator) = session("audionoapply");
    adb.image("fixed-volume");
    let err = run(&mut s, "audio_volume", json!({"level": 40})).expect_err("not applied");
    assert!(err.contains("didn't change"), "{err}");
    adb.image("mute-ignored");
    let err = run(&mut s, "audio_mute", json!({"on": true})).expect_err("not applied");
    assert!(err.contains("still not muted"), "{err}");
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn settle_profile_and_device_types_work_on_both_platforms() {
    let help = call(&mut Session::default(), "help", &Value::Null).expect("help");
    for method in ["settle", "profile", "device_types"] {
        let row = help.as_array().and_then(|a| a.iter().find(|x| x["method"] == method)).expect(method);
        assert_eq!(row["platforms"], json!(["android", "ios"]), "{method}");
    }
}

#[test]
fn settle_waits_for_a_quiet_guest_and_answers_in_the_ios_shape() {
    let (mut s, root, adb, _emulator) = quick_settle_session("settle");
    // The fake guest: system_server at 60% of a core over the first second, 2% after.
    let r = run(&mut s, "settle", json!({"window_s": 1, "cpu_pct": 10, "timeout_s": 30})).expect("settled");
    let mut keys: Vec<&str> = r.as_object().expect("object").keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(keys, ["background_cpu_pct", "background_cpu_s", "cpu_pct", "cpu_s", "foreground_cpu_pct", "procs", "settle_s"]);
    // init, system_server and System UI: the probe's own shell and cat are left out.
    assert_eq!(r["procs"], 3);
    assert_eq!((&r["cpu_pct"], &r["foreground_cpu_pct"], &r["background_cpu_pct"]), (&json!(2.0), &json!(2.0), &json!(0.0)));
    // 0.6 s then 0.02 s of system_server's CPU over the wait; nothing runs at a background QoS.
    assert_eq!((&r["cpu_s"], &r["background_cpu_s"]), (&json!(0.6), &json!(0.0)));
    assert!(r["settle_s"].as_f64().is_some_and(|t| t < 30.0), "{r}");
    let probes = adb.calls().iter().filter(|c| c.starts_with("shell echo @self")).count();
    assert_eq!(probes, 3, "busy, then one quiet window");
    std::fs::remove_dir_all(root).ok();
}

/// [`session`] whose `settle` probes follow each other at once: the fake guest's uptime moves
/// 1 s per probe (#3373).
fn quick_settle_session(tag: &str) -> (Session, sim_core::scratch::Scratch, FakeAdb, FakeEmulator) {
    session_with(tag, |android, _| android.settle_every = Some(Duration::from_millis(10)))
}

/// The session's fake adb, with `adb shell <line>` answering `out` (the rest still the
/// fake's). Once per session.
fn shell_answers(root: &std::path::Path, line: &str, out: &str) {
    let dir = root.join("sdk/platform-tools");
    std::fs::rename(dir.join("adb"), dir.join("adb.fake")).expect("move the fake");
    std::fs::write(dir.join("answer.txt"), out).expect("answer");
    let wrapper = format!(
        "d=\"$(dirname \"$0\")\"\ncase \"$*\" in\n  *\"shell {line}\") cat \"$d/answer.txt\";;\n  *) exec \"$d/adb.fake\" \"$@\";;\nesac\n"
    );
    sim_android::testing::write_script(&dir.join("adb"), &wrapper);
}

/// The settle session's fake adb, with `dumpsys window displays` answering `focus`.
fn focus_is(root: &std::path::Path, focus: &str) {
    shell_answers(root, "dumpsys window displays", focus);
}

#[test]
fn a_quiet_guest_with_an_anr_dialog_in_front_is_not_settled_and_says_whose() {
    let (mut s, root, _adb, _emulator) = quick_settle_session("settleanr");
    focus_is(
        &root,
        "  Display: mDisplayId=0 rootTasks=2\n  mCurrentFocus=Window{8f1c2a3 u0 Application Not Responding: com.android.systemui}\n",
    );
    let e = run(&mut s, "settle", json!({"window_s": 1, "cpu_pct": 10, "timeout_s": 30})).expect_err("an ANR dialog has focus");
    assert!(e.contains("com.android.systemui isn't responding"), "{e}");
    assert!(e.contains("\"Application Not Responding\" dialog has focus"), "{e}");
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn a_quiet_guest_with_the_launcher_in_front_still_settles() {
    let (mut s, root, _adb, _emulator) = quick_settle_session("settlefocus");
    focus_is(
        &root,
        "  Display: mDisplayId=0 rootTasks=2\n  mCurrentFocus=Window{4c2d1e0 u0 com.google.android.apps.nexuslauncher/com.google.android.apps.nexuslauncher.NexusLauncherActivity}\n",
    );
    let r = run(&mut s, "settle", json!({"window_s": 1, "cpu_pct": 10, "timeout_s": 30})).expect("settled");
    assert!(r["settle_s"].as_f64().is_some_and(|t| t < 30.0), "{r}");
    assert_eq!(r.as_object().expect("object").len(), 7, "no new keys: {r}");
    std::fs::remove_dir_all(root).ok();
}

/// #4389: a wait that runs out of time names the busiest process it saw, not just a percentage.
#[test]
fn a_settle_that_times_out_names_the_busiest_process() {
    let (mut s, root, _adb, _emulator) = quick_settle_session("settlebusy");
    let e = run(&mut s, "settle", json!({"window_s": 1, "cpu_pct": 0, "timeout_s": 1})).expect_err("never quiet under 0 %");
    assert!(e.starts_with("device did not settle within 1s"), "{e}");
    assert!(e.contains("; the busiest process was system_server (pid "), "{e}");
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn settle_checks_its_parameters_and_the_device() {
    let (mut s, root, adb, emulator) = session("settleparams");
    assert_eq!(run(&mut s, "settle", json!({"cpu_pct": -1})), Err("cpu_pct must be a number of % of a core, not -1".into()));
    assert_eq!(run(&mut s, "settle", json!({"window_s": 1.5})), Err("window_s must be whole seconds, not 1.5".into()));
    // `ready: "ui"` and its `backend` are iOS's (#2485), refused before anything runs.
    for method in ["settle", "boot"] {
        let ui = run(&mut s, method, json!({"ready": "ui"})).expect_err("ui");
        assert!(ui.contains("iOS devices only"), "{method}: {ui}");
        // Each one's `backend` is iOS's too.
        let backend = run(&mut s, method, json!({"backend": "stock"})).expect_err("backend");
        assert!(backend.contains("`backend` for iOS devices only"), "{method}: {backend}");
        assert!(backend.contains(if method == "boot" { "simctl boot" } else { "waits" }), "{method}: {backend}");
        assert!(run(&mut s, method, json!({"ready": "frame"})).expect_err("bad").contains("booted|ui"), "{method}");
    }
    assert!(adb.calls().is_empty(), "{:?}", adb.calls());
    // No longer advertised: the device is shut down.
    drop(emulator);
    std::fs::remove_dir_all(root.join("running")).ok();
    assert_eq!(run(&mut s, "settle", json!({})), Err("phone isn't booted".into()));
    assert_eq!(run(&mut s, "profile", json!({"name": "slim"})), Err("phone isn't booted".into()));
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn a_guest_counts_as_up_once_it_booted_with_the_framework_running() {
    let proc = |pid, name: &str| sim_android::settle::ProcCpu { pid, ppid: 1, name: name.into(), cpu_s: 2.5 };
    let sample = |boot_completed, procs| sim_android::settle::CpuSample { uptime_s: 9.0, boot_completed, procs };
    let up = sim_api_engine::android::settle_tree(&sample(true, vec![proc(1, "init"), proc(612, "system_server")]));
    assert!(up.springboard);
    assert_eq!(up.cpu[&612], crate::settle::Cpu { total_s: 2.5, background_s: 0.0 }, "no background split on Android");
    assert!(!sim_api_engine::android::settle_tree(&sample(false, vec![proc(612, "system_server")])).springboard, "still booting");
    assert!(!sim_api_engine::android::settle_tree(&sample(true, vec![proc(1, "init")])).springboard, "the framework restarting");
}

#[test]
fn the_slim_profile_turns_packages_off_and_undo_turns_them_on() {
    let (mut s, root, adb, _emulator) = session("profile");
    let restore = "com.google.android.apps.restore";
    let partner = "com.google.android.partnersetup";
    let applied = run(&mut s, "profile", json!({"name": "slim"})).expect("applied");
    assert_eq!(applied, json!({"name": "slim", "disabled": 2, "already": 0, "failed": [partner], "not_loaded": [restore]}));
    // Again: the two that are off are left alone, the refused one is asked again.
    let again = run(&mut s, "profile", json!({"name": "slim"})).expect("again");
    assert_eq!(again, json!({"name": "slim", "disabled": 2, "already": 2, "failed": [partner], "not_loaded": [restore]}));
    let calls = adb.calls();
    let changing = |calls: &[String]| -> Vec<String> {
        let line = |c: &String| {
            c.strip_prefix("shell ").and_then(|c| c.split_once("; echo @disabled; pm list packages -d; ")).map(|(l, _)| l.to_owned())
        };
        calls.iter().filter(|c| !c.starts_with("shell pm list")).filter_map(line).collect()
    };
    let waits = |calls: &[String]| calls.iter().filter(|c| c.starts_with(&format!("shell {}", sim_android::profile::FLUSH))).count();
    assert_eq!(
        changing(&calls),
        [
            format!(
                "pm disable-user --user 0 com.google.android.apps.turbo; pm disable-user --user 0 com.google.android.apps.wellbeing; pm disable-user --user 0 {partner}"
            ),
            format!("pm disable-user --user 0 {partner}"),
        ]
    );
    assert_eq!(waits(&calls), 2, "each change waits for the guest's write, with an agent or without: {calls:?}");
    let undone = run(&mut s, "profile", json!({"name": "slim", "undo": true})).expect("undone");
    assert_eq!(undone, json!({"name": "slim", "enabled": 3, "failed": []}));
    let calls = adb.calls();
    assert_eq!(
        changing(&calls).last().map(String::as_str),
        Some("pm enable --user 0 com.google.android.apps.turbo; pm enable --user 0 com.google.android.apps.wellbeing")
    );
    assert_eq!(waits(&calls), 3);
    assert_eq!(run(&mut s, "profile", json!({"name": "tiny"})), Err("unknown profile `tiny` (slim)".into()));
    assert_eq!(
        run(&mut s, "profile", json!({})),
        Err("`profile` lists the applied ones on iOS alone: name the one to turn off, or to undo (slim)".into())
    );
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn device_types_lists_the_android_hardware_in_the_ios_shape() {
    let types = call(&mut Session::default(), "device_types", &json!({"platform": "android"})).expect("types");
    let types = types.as_array().expect("array");
    assert_eq!(types.len(), 9);
    let fold = types.iter().find(|t| t["identifier"] == "pixel_fold").expect("pixel_fold");
    assert_eq!(
        fold,
        &json!({"identifier": "pixel_fold", "name": "Pixel Fold", "model": "pixel_fold", "product_family": "Android",
            "screen_width": 2208.0, "screen_height": 1840.0, "screen_scale": 2.625, "platform": "android", "form_factor": "foldable",
            "families": ["pixel_fold"]})
    );
    let families: std::collections::BTreeSet<&str> = types.iter().filter_map(|t| t["form_factor"].as_str()).collect();
    assert_eq!(families, ["auto", "foldable", "phone", "tablet", "tv", "vision", "watch"].into_iter().collect());
}

/// Each `backend` asks its own reader, and `auto` says when a dump stood in and why.
#[test]
fn each_accessibility_backend_says_which_reader_answered() {
    use sim_api_engine::android::{FellBack, Requested, a11y_by};
    let asked = std::cell::Cell::new(None);
    let read = |r, _: &FellBack| {
        asked.set(Some(r));
        Ok(json!({}))
    };
    for (backend, want, used) in
        [("native", Requested::Native, "native"), ("stock", Requested::Stock, "stock"), ("auto", Requested::Auto, "native")]
    {
        for method in ["a11y_tree", "a11y_element", "a11y_audit"] {
            let out = a11y_by(method, &json!({"backend": backend}), read);
            assert_eq!((asked.take(), out), (Some(want), Ok(json!({"backend_used": used}))), "{method} backend {backend}");
        }
    }
    let dumped = a11y_by("a11y_tree", &json!({}), |_, why| {
        why.replace(Some("native failed: held".into()));
        Ok(json!({}))
    });
    assert_eq!(dumped, Ok(json!({"backend_used": "stock", "fallback_reason": "native failed: held"})));
    assert!(a11y_by("a11y_tree", &json!({"backend": "adb"}), read).is_err() && asked.take().is_none());
}

#[test]
fn failures_reach_the_caller() {
    let (mut s, root, _adb, _emulator) = session("fail");
    // Not installed is already uninstalled (#4205), no longer `DELETE_FAILED_INTERNAL_ERROR`.
    assert_eq!(run(&mut s, "uninstall", json!({"bundle_id": "com.missing.app"})), Ok(json!({"already": true})));
    let err = run(&mut s, "launch", json!({"bundle_id": "com.missing.app"})).expect_err("no launcher");
    assert!(err.starts_with("app_not_installed: `com.missing.app` isn't installed"), "{err}");
    let err = run(&mut s, "install", json!({"path": root.join("absent.apk")})).expect_err("absent");
    assert!(err.ends_with("isn't a file"), "{err}");
    let err = run(&mut s, "open_url", json!({"url": "nowhere://x"})).expect_err("no handler");
    assert!(err.contains("Activity not started"), "{err}");
    for (method, param) in
        [("install", "path"), ("uninstall", "bundle_id"), ("launch", "bundle_id"), ("terminate", "bundle_id"), ("open_url", "url")]
    {
        let err = run(&mut s, method, json!({})).expect_err(method);
        assert!(err.starts_with(&format!("missing string parameter `{param}`")), "{method}: {err}");
    }
    std::fs::remove_dir_all(root).ok();
}
