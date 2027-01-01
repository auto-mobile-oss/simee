//! End-to-end tests against a real running Android device (an AVD booted by simee). Skipped
//! unless `SIMEE_E2E_AVD` names one; needs an Apple silicon Mac:
//!
//! ```text
//! simee create e2e --platform android --system-image "system-images;android-36;google_apis;arm64-v8a"
//! simee boot e2e && SIMEE_E2E_AVD=e2e cargo nextest run -p simee --test e2e_android
//! ```

use std::process::{Command, Output};

// Tests run in parallel threads against one device. These take `front_app()` because they launch an
// app, press home or keys, or read what is in front, so they would race on the one screen:
// `a_host_screenshot_shows_the_app_that_was_opened`,
// `foreground_names_the_resumed_activity`, `launch_starts_a_named_activity_with_extras_and_waits_for_it`,
// `input_commands_succeed`, `wait_idle_returns_on_a_still_screen_and_waits_out_a_fling`,
// `intents_and_app_links_reach_the_guest`, `tasks_list_two_apps_back_stacks_and_window_modes` and
// `park_freezes_the_guest_and_unpark_steps_its_clock_back`.
// The ignored UI tests are run one at a time by name. A panicking test poisons the lock; the next ignores it.
static FRONT_APP: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn front_app() -> std::sync::MutexGuard<'static, ()> {
    FRONT_APP.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn avd() -> Option<String> {
    std::env::var("SIMEE_E2E_AVD").ok().filter(|s| !s.is_empty())
}

fn sim(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_simee")).args(args).output().expect("simee runs")
}

fn ok(args: &[&str]) -> String {
    let out = sim(args);
    assert!(out.status.success(), "simee {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).into_owned()
}

mod replies;

/// `SIMEE_E2E_AVD=<avd> cargo nextest run -p simee --test e2e_android real_replies --no-capture` lists what answered.
#[test]
fn real_replies_fit_the_output_schemas() {
    let Some(avd) = avd() else { return };
    let _front = front_app();
    ok(&["launch", &avd, "com.android.settings"]);
    let must = ["identity", "devices", "info", "observe", "foreground", "apps", "processes", "app_state", "farm_status", "host"];
    replies::fit_their_schemas(&avd, "com.android.settings", &must);
}

#[test]
fn device_is_listed_as_a_booted_android_device() {
    let Some(avd) = avd() else { return };
    let list: serde_json::Value = serde_json::from_str(&ok(&["list", "--json", "--platform", "android"])).expect("json");
    let d = list.as_array().expect("array").iter().find(|d| d["udid"] == avd.as_str()).expect("listed").clone();
    assert_eq!((d["platform"].as_str(), d["state"].as_str()), (Some("android"), Some("Booted")));
    assert!(d["form_factor"].is_string(), "{d}");
}

#[test]
fn screenshot_matches_the_avd_screen() {
    let Some(avd) = avd() else { return };
    let dir = std::env::temp_dir().join(format!("simee-e2e-android-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("tmp");
    let path = dir.join("screen.png");
    ok(&["screenshot", &avd, path.to_str().expect("utf8")]);
    let decoder = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(&path).expect("png")));
    let info = decoder.read_info().expect("header").info().clone();
    assert!(info.width > 0 && info.height > 0);
    let devices: serde_json::Value = serde_json::from_str(&ok(&["list", "--json", "--platform", "android"])).expect("json");
    assert!(devices.as_array().is_some_and(|a| a.iter().any(|d| d["udid"] == avd.as_str())));
    std::fs::remove_dir_all(dir).ok();
}

/// #5153: a raw screenshot comes off the display socket and a PNG from emu's `screenshot` command;
/// a still screen gives the same pixels both ways (tried again when it changed in between).
#[test]
fn a_raw_screenshot_has_the_pixels_of_the_png() {
    let Some(avd) = avd() else { return };
    let _front = front_app();
    let dir = std::env::temp_dir().join(format!("simee-e2e-android-raw-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("tmp");
    let (png, raw) = (dir.join("screen.png"), dir.join("screen.rgba"));
    let same = (0..5).any(|_| {
        ok(&["screenshot", &avd, png.to_str().expect("utf8")]);
        ok(&["screenshot", &avd, raw.to_str().expect("utf8"), "--format", "raw"]);
        let png = sim_core::frame::decode_png(&std::fs::read(&png).expect("png")).expect("decodes");
        png.rgba == std::fs::read(&raw).expect("raw")
    });
    std::fs::remove_dir_all(dir).ok();
    assert!(same, "the two paths never gave the same pixels");
}

/// #4714: what emu shows follows the app in front. With a renderer that doesn't say which buffer it
/// posted last, the host's screenshot stays on an old frame while Android's own shows the new app.
#[test]
fn a_host_screenshot_shows_the_app_that_was_opened() {
    let Some(avd) = avd() else { return };
    let _front = front_app();
    let dir = std::env::temp_dir().join(format!("simee-e2e-android-host-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("tmp");
    let shot = |backend: &str| {
        let path = dir.join(format!("{backend}.png"));
        ok(&["screenshot", &avd, path.to_str().expect("utf8"), "--backend", backend]);
        sim_core::frame::decode_png(&std::fs::read(&path).expect("png")).expect("decodes")
    };
    // The share of pixels that differ by more than 8 in some color.
    let differ = |a: &sim_core::frame::Frame, b: &sim_core::frame::Frame| {
        assert_eq!((a.width, a.height), (b.width, b.height));
        let far = |(x, y): &(&[u8; 4], &[u8; 4])| x[..3].iter().zip(&y[..3]).any(|(x, y)| x.abs_diff(*y) > 8);
        let (a, b) = (a.rgba.as_chunks::<4>().0, b.rgba.as_chunks::<4>().0);
        a.iter().zip(b).filter(far).count() as f64 / a.len() as f64
    };
    // Tried again while the screen moves; a clock or a status icon may change in between.
    let settled = |what: &str| {
        let mut last = 1.0;
        for _ in 0..20 {
            let (host, guest) = (shot("native"), shot("stock"));
            last = differ(&host, &guest);
            if last <= 0.01 {
                return host;
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
        panic!("{what}: {:.1}% of the host's screenshot differs from Android's", last * 100.0);
    };
    ok(&["button", &avd, "home"]);
    let home = settled("home");
    ok(&["launch", &avd, "com.android.settings"]);
    let settings = settled("Settings");
    ok(&["button", &avd, "home"]);
    settled("home again");
    std::fs::remove_dir_all(&dir).ok();
    let changed = differ(&home, &settings);
    assert!(changed > 0.1, "Settings opened, and only {:.1}% of the screen changed", changed * 100.0);
}

/// `foreground` (#2447): Settings launched is in front, its process and task named, the screen on
/// and the device unlocked; home puts the launcher in front. auto runs native (dumpsys over simee's
/// own adb client), and stock (the `adb` binary) answers the same.
#[test]
fn foreground_names_the_resumed_activity() {
    let Some(avd) = avd() else { return };
    let _front = front_app();
    let json = |args: &[&str]| -> serde_json::Value { serde_json::from_str(&ok(args)).expect("json") };
    ok(&["launch", &avd, "com.android.settings"]);
    let f = json(&["foreground", &avd, "--json"]);
    assert_eq!((f["bundle_id"].as_str(), f["backend_used"].as_str()), (Some("com.android.settings"), Some("native")), "{f}");
    assert!(f["activity"].as_str().is_some_and(|a| a.starts_with("com.android.settings.")), "{f}");
    assert!(f["pid"].as_i64().is_some_and(|p| p > 0) && f["task_id"].is_i64(), "{f}");
    assert_eq!((&f["screen_on"], &f["locked"], &f["user"]), (&serde_json::json!(true), &serde_json::json!(false), &serde_json::json!(0)));
    assert!(f["rotation"].is_u64(), "{f}");
    let mut stock = json(&["foreground", &avd, "--backend", "stock", "--json"]);
    stock["backend_used"] = f["backend_used"].clone();
    assert_eq!(stock, f, "both paths read the same");
    ok(&["button", &avd, "home"]);
    let home = json(&["foreground", &avd, "--json"]);
    assert_ne!(home["bundle_id"], f["bundle_id"], "the launcher is in front: {home}");
}

/// `tasks` and `window_mode` (#2483): two apps opened, Settings with a second Wi-Fi activity on
/// its back stack, read the same on both paths (native, the guest agent's dump of the activity service, API
/// 30+; stock, `adb shell dumpsys activity activities`): each app is its own task, Settings' stack
/// runs root to top, and the app opened last is resumed. Then `window_mode` moves Settings to
/// freeform and back, and `tasks` reads each mode back.
#[test]
fn tasks_list_two_apps_back_stacks_and_window_modes() {
    let Some(avd) = avd() else { return };
    let _front = front_app();
    let json = |args: &[&str]| -> serde_json::Value { serde_json::from_str(&ok(args)).expect("json") };
    const SECOND: &str = "com.google.android.deskclock";
    for app in ["com.android.settings", SECOND] {
        ok(&["terminate", &avd, app]);
    }
    // `launch` starts a task afresh; a second start of the same activity through `intent` (as `am
    // start -n`, FLAG_ACTIVITY_NEW_TASK only) lands on top of it: a back stack two deep.
    let wifi = "com.android.settings/.Settings$WifiSettingsActivity";
    ok(&["launch", &avd, "com.android.settings", "--activity", wifi, "--wait-foreground"]);
    ok(&["intent", &avd, "--component", wifi, "--flag", "FLAG_ACTIVITY_NEW_TASK", "--wait"]);
    ok(&["launch", &avd, SECOND, "--wait-foreground"]);
    let read = |backend: &str| {
        let mut t = json(&["tasks", &avd, "--backend", backend]);
        assert_eq!(t["backend_used"], backend, "{t}");
        t.as_object_mut().expect("object").remove("backend_used");
        t
    };
    let (native, stock) = (read("native"), read("stock"));
    assert_eq!(native, stock, "both paths read the same tasks");
    let tasks = native["tasks"].as_array().expect("tasks").clone();
    let of = |package: &str| tasks.iter().find(|t| t["package"] == package).unwrap_or_else(|| panic!("no {package} task: {native}"));
    let (settings, second) = (of("com.android.settings"), of(SECOND));
    assert_ne!(settings["id"], second["id"], "two tasks: {native}");
    assert_eq!((native["resumed_task"].clone(), second["resumed"].clone()), (second["id"].clone(), serde_json::json!(true)), "{native}");
    let stack: Vec<&str> = settings["activities"].as_array().expect("stack").iter().filter_map(|a| a["component"].as_str()).collect();
    assert_eq!(stack, [wifi, wifi], "Settings' back stack, root first");
    assert_eq!(settings["top_activity"].as_str(), stack.last().copied(), "{settings}");

    let id = settings["id"].to_string();
    let moved = json(&["window-mode", &avd, "freeform", "--task", &id, "--bounds", "100,200,900,1000"]);
    assert_eq!(moved["windowing_mode"], "freeform", "{moved}");
    let now = json(&["tasks", &avd, "--backend", "native"]);
    let task = now["tasks"].as_array().expect("tasks").iter().find(|t| t["id"] == settings["id"]).cloned().expect("still there");
    assert_eq!((&task["mode"], &task["bounds"]), (&serde_json::json!("freeform"), &moved["bounds"]), "{now}");
    let back = json(&["window-mode", &avd, "fullscreen", "--task", &id]);
    assert_eq!(back["windowing_mode"], "fullscreen", "{back}");
    // Leave the shared AVD's freeform settings as they were: window_mode returns, not applies, them.
    for call in moved["restore"].as_array().into_iter().flatten() {
        let (ns, key) = (call["namespace"].as_str().expect("namespace"), call["key"].as_str().expect("key"));
        match call["value"].as_str() {
            Some(v) if call["action"] == "put" => ok(&["settings", &avd, "put", ns, key, v]),
            _ => ok(&["settings", &avd, "delete", ns, key]),
        };
    }
    for app in ["com.android.settings", SECOND] {
        ok(&["terminate", &avd, app]);
    }
}

/// `launch` with a component, an extra, a flag, a user and `wait_foreground` (#2439): Settings'
/// Wi-Fi activity is the one in front when it returns, by either backend.
#[test]
fn launch_starts_a_named_activity_with_extras_and_waits_for_it() {
    let Some(avd) = avd() else { return };
    let _front = front_app();
    let json = |args: &[&str]| -> serde_json::Value { serde_json::from_str(&ok(args)).expect("json") };
    for backend in ["stock", "native"] {
        let pid = ok(&[
            "launch",
            &avd,
            "com.android.settings",
            "--activity",
            "com.android.settings/.Settings$WifiSettingsActivity",
            "--extras",
            r#"{"simee_e2e": "it's; x", "n": 3}"#,
            "--flag",
            "FLAG_ACTIVITY_CLEAR_TOP",
            "--user",
            "0",
            "--wait-foreground",
            "--backend",
            backend,
        ]);
        assert!(pid.trim().parse::<i64>().is_ok_and(|p| p > 0), "{backend}: {pid}");
        let f = json(&["foreground", &avd, "--json"]);
        assert_eq!(f["bundle_id"].as_str(), Some("com.android.settings"), "{backend}: {f}");
        assert!(f["activity"].as_str().is_some_and(|a| a.contains("Wifi")), "{backend}: {f}");
    }
}

#[test]
fn input_commands_succeed() {
    let Some(avd) = avd() else { return };
    let _front = front_app();
    ok(&["button", &avd, "home"]);
    ok(&["tap", &avd, "10", "10"]);
    ok(&["swipe", &avd, "300", "900", "300", "300", "--duration", "200"]);
    ok(&["type", &avd, "Hello"]);
    ok(&["button", &avd, "back"]);
    ok(&["location", &avd, "37.33", "-122.03"]);
    assert!(ok(&["console", &avd, "ping"]).contains("I am alive"));
}

/// `wait_idle` (#2448) on both paths: a still screen is idle one quiet period after the call,
/// and a fling of Settings' list keeps it waiting until the list stops (the frames seen say so).
#[test]
fn wait_idle_returns_on_a_still_screen_and_waits_out_a_fling() {
    use std::time::Instant;
    let Some(avd) = avd() else { return };
    let _front = front_app();
    let mut session = sim_api::Session::default();
    let mut call = |method: &str, params: serde_json::Value| {
        let mut p = params;
        p["device"] = serde_json::json!(avd);
        sim_api::call_method(&mut session, method, &p).unwrap_or_else(|e| panic!("{method} {p}: {e}"))
    };
    // Settings draws twice after a launch, about a second apart (its home page's cards load late):
    // a 2 s quiet period outlasts the gap.
    call("launch", serde_json::json!({"bundle_id": "com.android.settings"}));
    call("wait_idle", serde_json::json!({"quiet_ms": 2000, "timeout_ms": 20000}));
    for backend in ["native", "stock"] {
        let start = Instant::now();
        let still = call("wait_idle", serde_json::json!({"backend": backend}));
        let wall = start.elapsed().as_millis();
        assert_eq!((still["backend_used"].as_str(), still["frames"].as_u64()), (Some(backend), Some(0)), "{still}");
        assert!(wall < 1000, "a still screen is idle after its 300 ms quiet period, not later: {wall} ms ({still})");
        call("swipe", serde_json::json!({"x1": 540, "y1": 1800, "x2": 540, "y2": 500, "duration_ms": 80}));
        let fling = call("wait_idle", serde_json::json!({"backend": backend}));
        assert!(fling["frames"].as_u64().is_some_and(|f| f > 0), "the fling's frames were seen: {fling}");
        assert!(fling["waited_ms"].as_u64().is_some_and(|w| w > 400), "waited for the list to stop: {fling}");
        call("wait_idle", serde_json::json!({"quiet_ms": 2000, "timeout_ms": 20000}));
    }
}

/// The settings provider (#2444) by each path: put, get, list and delete round-trip in each table,
/// as the default user and as `--user 0` and `current`; a write by one path reads back through the
/// other. Native is simee's settings agent (API 30+), stock adb's `settings`; auto runs native.
#[test]
fn settings_round_trip_in_each_namespace() {
    let Some(avd) = avd() else { return };
    let key = format!("simee_e2e_{}", std::process::id());
    let json = |args: &[&str]| -> serde_json::Value { serde_json::from_str(&ok(args)).expect("json") };
    for (backend, other) in [("stock", "native"), ("native", "stock")] {
        for ns in ["system", "secure", "global"] {
            let value = format!("{ns} {backend} value");
            let put = json(&["settings", &avd, "put", ns, &key, &value, "--backend", backend, "--json"]);
            assert_eq!((put["value"].as_str(), put["backend_used"].as_str()), (Some(value.as_str()), Some(backend)), "{put}");
            for user in ["0", "current"] {
                let got = ok(&["settings", &avd, "get", ns, &key, "--user", user, "--backend", backend]);
                assert_eq!(got.trim_end(), value, "{backend} {ns} as user {user}");
            }
            let across = ok(&["settings", &avd, "get", ns, &key, "--backend", other]);
            assert_eq!(across.trim_end(), value, "{other} reads what {backend} put in {ns}");
            let list = json(&["settings", &avd, "list", ns, "--backend", backend, "--json"]);
            assert_eq!(list["settings"][&key].as_str(), Some(value.as_str()), "{backend}: {ns} lists it");
            let del = json(&["settings", &avd, "delete", ns, &key, "--backend", backend, "--json"]);
            assert_eq!((&del["deleted"], &del["value"]), (&serde_json::json!(true), &serde_json::Value::Null), "{del}");
            assert_eq!(ok(&["settings", &avd, "get", ns, &key, "--backend", other]).trim_end(), "null", "{backend} deleted it");
        }
    }
    let auto = json(&["settings", &avd, "get", "global", &key, "--json"]);
    assert_eq!(auto["backend_used"], "native", "auto prefers native from API 30: {auto}");
}

/// `jobs` and `alarms` (#2513) on a real guest: the system's scheduled work lists and parses (a
/// booted guest has some jobs and alarms of its own), one app's list is a subset of it, running a
/// job that doesn't exist is an error rather than a success, and native is refused until it exists.
#[test]
fn jobs_and_alarms_list_what_the_guest_scheduled() {
    let Some(avd) = avd() else { return };
    let json = |args: &[&str]| -> serde_json::Value { serde_json::from_str(&ok(args)).expect("json") };
    let jobs = json(&["jobs", avd.as_str()]);
    assert_eq!(jobs["backend_used"], "stock", "{jobs}");
    let all = jobs["jobs"].as_array().expect("jobs");
    assert_eq!(jobs["count"].as_u64(), Some(all.len() as u64));
    if let Some(first) = all.first() {
        let package = first["package"].as_str().expect("package");
        let mine = json(&["jobs", avd.as_str(), "--bundle-id", package]);
        assert!(mine["jobs"].as_array().is_some_and(|j| !j.is_empty() && j.len() <= all.len()), "{mine}");
        let missing = sim(&["jobs", avd.as_str(), "--bundle-id", package, "--run", "2147483000", "--force"]);
        assert!(!missing.status.success(), "no such job id: {}", String::from_utf8_lossy(&missing.stdout));
    }
    let alarms = json(&["alarms", avd.as_str()]);
    assert_eq!(alarms["count"].as_u64(), Some(alarms["alarms"].as_array().expect("alarms").len() as u64), "{alarms}");
    for method in ["jobs", "alarms"] {
        assert!(!sim(&[method, avd.as_str(), "--backend", "native"]).status.success(), "no native path yet");
    }
}

/// `connectivity` (#2445) on a real guest, by each backend: toggles Wi-Fi, mobile data and
/// airplane mode, reads all six back, agrees with `network_state`, and puts everything back.
#[test]
fn connectivity_sets_and_reads_back_by_either_backend() {
    let Some(avd) = avd() else { return };
    let run = |args: &[&str]| -> serde_json::Value {
        let mut a = vec!["connectivity", avd.as_str(), "--json"];
        a.extend_from_slice(args);
        serde_json::from_str(&ok(&a)).expect("json")
    };
    let before = run(&[]);
    // Puts the radios back even when an assertion below fails, so a failure leaves no airplane
    // mode on for the tests after this one. Airplane mode first off, then the radios it took down.
    struct Restore<'a>(&'a str, &'a serde_json::Value);
    impl Drop for Restore<'_> {
        fn drop(&mut self) {
            for radio in ["airplane", "wifi", "data", "bluetooth", "nfc", "location"] {
                if let Some(was) = self.1[radio].as_bool() {
                    let flag = format!("--{radio}");
                    let value = if was { "true" } else { "false" };
                    sim(&["connectivity", self.0, flag.as_str(), value]);
                }
            }
        }
    }
    let _restore = Restore(avd.as_str(), &before);
    for backend in ["native", "stock"] {
        let on = run(&["--airplane", "true", "--backend", backend]);
        assert_eq!((on["airplane"].clone(), on["backend_used"].clone()), (true.into(), backend.into()), "{on}");
        let state = sim_api::call_method(&mut sim_api::Session::default(), "network_state", &serde_json::json!({"device": avd}))
            .expect("network_state");
        // `network_state` answers the shape `profile` (outputs.rs); airplane mode is its `offline`.
        assert_eq!(state["profile"]["offline"], true, "airplane mode reads as offline: {state}");
        let off = run(&["--airplane", "false", "--wifi", "true", "--backend", backend]);
        // simee's emulator has no Wi-Fi radio by default: the call says so, and Wi-Fi stays off.
        let radio = !off["warning"].as_str().is_some_and(|w| w.contains("no Wi-Fi radio"));
        assert_eq!((off["airplane"].clone(), off["wifi"].clone()), (false.into(), radio.into()), "{off}");
    }
}

/// `display_profile` (#2484) on a real guest: a cutout and navigation mode set and read back, a
/// persona's facets applied, force dark, `rotate`'s lock; then what was there is put back. Stock
/// only: `backend: native` is refused until the guest channel path exists.
#[test]
fn display_profile_sets_and_reads_back_over_stock() {
    let Some(avd) = avd() else { return };
    let run = |args: &[&str]| -> serde_json::Value {
        let mut a = vec!["display-profile", avd.as_str(), "--backend", "stock", "--json"];
        a.extend_from_slice(args);
        serde_json::from_str(&ok(&a)).expect("json")
    };
    let before = run(&[]);
    if before["cutout"].is_null() {
        return; // below API 29: no overlay categories
    }
    assert_eq!(before["backend_used"], "stock", "{before}");
    let tall = run(&["--cutout", "tall", "--force-dark", "true"]);
    assert_eq!((&tall["cutout"], &tall["force_dark"]), (&serde_json::json!("tall"), &serde_json::json!(true)), "{tall}");
    let one_ui = run(&["--oem", "samsung-oneui"]);
    assert_eq!((&one_ui["cutout"], &one_ui["nav_mode"]), (&serde_json::json!("hole"), &serde_json::json!("threebutton")), "{one_ui}");
    assert!(!sim(&["display-profile", &avd, "--cutout", "hole", "--backend", "native"]).status.success(), "no native path yet");
    let locked: serde_json::Value = serde_json::from_str(&ok(&["rotate", &avd, "--lock", "true", "--user-rotation", "1"])).expect("json");
    assert_eq!((&locked["locked"], &locked["user_rotation"]), (&serde_json::json!(true), &serde_json::json!(1)), "{locked}");
    ok(&["rotate", &avd, "--user-rotation", "0", "--lock", "false"]);
    run(&[
        "--cutout",
        before["cutout"].as_str().expect("cutout"),
        "--nav-mode",
        before["nav_mode"].as_str().expect("nav"),
        "--force-dark",
        "false",
    ]);
}

/// `system` and `clock` (#2446, #2661): each field is set and read back by each path, named
/// explicitly (auto runs native from API 30), the two paths read the same state, and the original
/// values are put back.
#[test]
fn system_and_clock_set_and_read_back() {
    let Some(avd) = avd() else { return };
    let json = |args: &[&str]| -> serde_json::Value { serde_json::from_str(&ok(args)).expect("json") };
    let before = json(&["system", &avd, "--json"]);
    let set = json(&[
        "system",
        &avd,
        "--dnd",
        "alarms",
        "--animation-scale",
        "0.5",
        "--brightness",
        "77",
        "--screen-timeout-ms",
        "120000",
        "--backend",
        "stock",
        "--json",
    ]);
    assert_eq!(
        (&set["dnd"], &set["animation_scale"], &set["brightness"], &set["screen_timeout_ms"], &set["backend_used"]),
        (
            &serde_json::json!("alarms"),
            &serde_json::json!(0.5),
            &serde_json::json!(77),
            &serde_json::json!(120_000),
            &serde_json::json!("stock")
        ),
        "{set}"
    );
    let off = json(&["system", &avd, "--dnd", "off", "--json"]);
    assert_eq!(off["dnd"], "off");
    let restore = |field: &str, key: &str| {
        if let Some(v) = before[key].as_f64() {
            ok(&["system", &avd, field, &v.to_string()]);
        }
    };
    restore("--animation-scale", "animation_scale");
    restore("--brightness", "brightness");
    restore("--screen-timeout-ms", "screen_timeout_ms");
    if let Some(dnd) = before["dnd"].as_str() {
        ok(&["system", &avd, "--dnd", dnd]);
    }
    // Stock's clock set (`cmd alarm set-time`, then `date -u`), named explicitly: auto is native.
    let read = json(&["clock", &avd, "--backend", "stock", "--json"]);
    let was = read["epoch_s"].as_i64().expect("epoch_s");
    let moved = json(&["clock", &avd, "--offset-s", "3600", "--backend", "stock", "--json"]);
    assert_eq!(moved["backend_used"], "stock", "{moved}");
    assert!((moved["epoch_s"].as_i64().expect("epoch_s") - (was + 3600)).abs() <= 10, "{moved}");
    let back = json(&["clock", &avd, "--time-s", &was.to_string(), "--backend", "stock", "--json"]);
    assert!((back["epoch_s"].as_i64().expect("epoch_s") - was).abs() <= 10, "{back}");

    // Native (#2661): the same changes through simee's guest agent, each read back by stock.
    let same = |a: &serde_json::Value, b: &serde_json::Value, ignore: &[&str], what: &str| {
        let diffs = sim_core::backend::parity_diff(a, b, ignore);
        assert!(diffs.is_empty(), "{what}: native and stock disagree: {diffs:?}\nnative {a}\nstock {b}");
    };
    let set = json(&[
        "system",
        &avd,
        "--dnd",
        "priority",
        "--animation-scale",
        "0.5",
        "--brightness",
        "66",
        "--screen-timeout-ms",
        "90000",
        "--backend",
        "native",
        "--json",
    ]);
    assert_eq!(
        (&set["dnd"], &set["animation_scale"], &set["brightness"], &set["screen_timeout_ms"], &set["backend_used"]),
        (
            &serde_json::json!("priority"),
            &serde_json::json!(0.5),
            &serde_json::json!(66),
            &serde_json::json!(90_000),
            &serde_json::json!("native")
        ),
        "{set}"
    );
    let read = |backend: &str| json(&["system", &avd, "--backend", backend, "--json"]);
    same(&read("native"), &read("stock"), &["backend_used"], "system");
    let clock_read = |backend: &str| json(&["clock", &avd, "--backend", backend, "--json"]);
    let (n, s) = (clock_read("native"), clock_read("stock"));
    same(&n, &s, &["backend_used", "epoch_s", "host_epoch_s", "skew_s"], "clock");
    assert!((n["skew_s"].as_i64().expect("skew") - s["skew_s"].as_i64().expect("skew")).abs() <= 10, "{n} {s}");
    let was = s["epoch_s"].as_i64().expect("epoch_s");
    let moved = json(&["clock", &avd, "--offset-s", "3600", "--backend", "native", "--json"]);
    assert_eq!(moved["backend_used"], "native");
    assert!((clock_read("stock")["epoch_s"].as_i64().expect("epoch_s") - (was + 3600)).abs() <= 10, "{moved}");
    ok(&["clock", &avd, "--time-s", &was.to_string(), "--backend", "native"]);
    assert_eq!(json(&["clock", &avd, "--json"])["backend_used"], "native", "auto prefers native from API 30");
    ok(&["system", &avd, "--dnd", "off", "--animation-scale", &before["animation_scale"].as_f64().unwrap_or(1.0).to_string()]);
    restore("--brightness", "brightness");
    restore("--screen-timeout-ms", "screen_timeout_ms");
    if let Some(dnd) = before["dnd"].as_str() {
        ok(&["system", &avd, "--dnd", dnd]);
    }
}

/// `content` (#2476, #2775) on a real guest, by each path: a query reads the settings provider's
/// rows, a failure `content` prints under exit 0 is an error, and a settings row inserted, updated
/// and deleted through the provider round-trips, as the current user too. Auto runs native (API
/// 30+), stock is adb's `content` command.
#[test]
fn content_queries_and_writes_a_provider() {
    let Some(avd) = avd() else { return };
    let json = |args: &[&str]| -> serde_json::Value { serde_json::from_str(&ok(args)).expect("json") };
    let key = format!("simee_e2e_content_{}", std::process::id());
    let uri = "content://settings/system";
    let q = |extra: &[&str]| {
        let mut args = vec!["content", avd.as_str(), "query", uri, "--projection", "name", "--projection", "value"];
        args.extend_from_slice(extra);
        args.push("--json");
        json(&args)
    };
    let selection = format!("name='{key}'");
    for backend in ["stock", "native"] {
        assert_eq!(q(&["--where", &selection, "--backend", backend])["count"], 0);
        let values = format!(r#"{{"name": "{key}", "value": "one"}}"#);
        let put = json(&["content", &avd, "insert", uri, "--values", &values, "--backend", backend, "--json"]);
        assert_eq!(put["backend_used"], backend, "{put}");
        assert_eq!(
            q(&["--where", &selection, "--user", "current", "--backend", backend])["rows"][0],
            serde_json::json!({"name": key, "value": "one"})
        );
        // The settings provider updates a row only when the values name it.
        let values = format!(r#"{{"name": "{key}", "value": "two"}}"#);
        ok(&["content", &avd, "update", uri, "--values", &values, "--where", &selection, "--backend", backend]);
        assert_eq!(q(&["--where", &selection, "--backend", backend])["rows"][0]["value"], "two");
        ok(&["content", &avd, "delete", uri, "--where", &selection, "--user", "current", "--backend", backend]);
        assert_eq!(q(&["--where", &selection, "--backend", backend])["count"], 0);
        let denied = sim(&["content", &avd, "query", "content://com.android.providers.settings.nope/x", "--backend", backend]);
        assert!(!denied.status.success(), "{backend}: a provider that isn't there is an error, not an empty result");
    }
    assert_eq!(q(&[])["backend_used"], "native", "auto prefers native from API 30");
}

/// `ime` (#2438, #2770) by each path: the installed methods are listed, the default is set to an
/// enabled one and read back with the previous one, another method is enabled, set and disabled
/// again (as the current user too), an unknown one is refused, and the original default is put
/// back. Auto runs native (API 30+); stock is adb's `ime`.
#[test]
fn ime_lists_and_sets_the_default() {
    let Some(avd) = avd() else { return };
    let json = |args: &[&str]| -> serde_json::Value { serde_json::from_str(&ok(args)).expect("json") };
    for backend in ["stock", "native"] {
        let list = json(&["ime", &avd, "list", "--backend", backend, "--json"]);
        assert_eq!(list["backend_used"], backend, "{list}");
        let Some(was) = list["current"].as_str().map(str::to_owned) else { return };
        assert!(list["installed"].as_array().is_some_and(|i| i.iter().any(|m| m == was.as_str())), "{list}");
        let set = json(&["ime", &avd, "set", &was, "--user", "current", "--backend", backend, "--json"]);
        assert_eq!((&set["current"], &set["previous"]), (&serde_json::json!(was), &serde_json::json!(was)), "{set}");
        assert!(
            !sim(&["ime", &avd, "set", "no.such/.Ime", "--backend", backend]).status.success(),
            "{backend}: an unknown method is refused"
        );
        // Another installed method: enabled, made the default, then put back and disabled again.
        let other = list["installed"].as_array().and_then(|i| i.iter().filter_map(|m| m.as_str()).find(|m| *m != was)).map(str::to_owned);
        if let Some(other) = other {
            let was_enabled = list["enabled"].as_array().is_some_and(|e| e.iter().any(|m| m == other.as_str()));
            let on = json(&["ime", &avd, "enable", &other, "--backend", backend, "--json"]);
            assert!(on["enabled"].as_array().is_some_and(|e| e.iter().any(|m| m == other.as_str())), "{on}");
            let to = json(&["ime", &avd, "set", &other, "--backend", backend, "--json"]);
            assert_eq!((&to["current"], &to["previous"]), (&serde_json::json!(other), &serde_json::json!(was)), "{to}");
            ok(&["ime", &avd, "set", &was, "--backend", backend]);
            if !was_enabled {
                let off = json(&["ime", &avd, "disable", &other, "--backend", backend, "--json"]);
                assert!(!off["enabled"].as_array().is_some_and(|e| e.iter().any(|m| m == other.as_str())), "{off}");
            }
        }
        assert_eq!(json(&["ime", &avd, "current", "--backend", backend, "--json"])["current"], serde_json::json!(was));
    }
    assert_eq!(json(&["ime", &avd, "--json"])["backend_used"], "native", "auto prefers native from API 30");
}

/// `app_ops` and `notification_policy` (#2472) by each path on one installed app
/// (`SIMEE_E2E_APPOPS_APP`, else Chrome, which Google images carry and which requests
/// POST_NOTIFICATIONS): an op set and read back then put back, do-not-disturb access granted and
/// taken away, and on API 33+ the app's posting turned off and back on; each read is the same by
/// both paths, and auto runs native (API 30+).
#[test]
fn app_ops_and_notification_policy_set_and_read_back() {
    let Some(avd) = avd() else { return };
    let app = std::env::var("SIMEE_E2E_APPOPS_APP").unwrap_or_else(|_| "com.android.chrome".into());
    let json = |args: &[&str]| -> serde_json::Value { serde_json::from_str(&ok(args)).expect("json") };
    let same = |a: &serde_json::Value, b: &serde_json::Value, what: &str| {
        let diffs = sim_core::backend::parity_diff(a, b, &[]);
        assert!(diffs.is_empty(), "{what}: native and stock disagree: {diffs:?}\nnative {a}\nstock {b}");
    };
    // An op Chrome keeps a package mode for (it requests no SYSTEM_ALERT_WINDOW, whose set an API 36
    // device ignores for it).
    const OP: &str = "PICTURE_IN_PICTURE";
    let read = |backend: &str| json(&["app-ops", &avd, &app, "--op", OP, "--backend", backend]);
    let (native, stock) = (read("native"), read("stock"));
    same(&native, &stock, "one op");
    let was = stock["mode"].as_str().expect("a mode").to_owned();
    // Every op, without each op's access times, which move between the two reads.
    let listed = |backend: &str| {
        let mut all = json(&["app-ops", &avd, &app, "--backend", backend]);
        for op in all["ops"].as_array_mut().expect("ops") {
            op["detail"] = serde_json::Value::Null;
        }
        all
    };
    same(&listed("native"), &listed("stock"), "every op");
    for backend in ["native", "stock"] {
        let to = if was == "ignore" { "allow" } else { "ignore" };
        let set = json(&["app-ops", &avd, &app, "--op", OP, "--mode", to, "--backend", backend]);
        assert_eq!(
            (&set["backend_used"], &set["mode"], &set["previous_mode"]),
            (&serde_json::json!(backend), &serde_json::json!(to), &serde_json::json!(was)),
            "{set}"
        );
        assert_eq!(read(if backend == "native" { "stock" } else { "native" })["mode"], to, "{backend}'s set reads back by the other path");
        let back = json(&["app-ops", &avd, &app, "--op", OP, "--mode", &was, "--backend", backend]);
        assert_eq!(back["mode"], was.as_str(), "{back}");
        assert!(
            !sim(&["app-ops", &avd, &app, "--op", "NO_SUCH_OP", "--mode", "allow", "--backend", backend]).status.success(),
            "{backend}: an op the device doesn't know is an error"
        );
    }
    let policy = |backend: &str, extra: &[&str]| {
        let mut args = vec!["notification-policy", &avd, "--bundle-id", &app, "--backend", backend];
        args.extend_from_slice(extra);
        json(&args)
    };
    let (native, stock) = (policy("native", &[]), policy("stock", &[]));
    same(&native, &stock, "the policy");
    let enabled = stock["notifications_enabled"].as_bool();
    // Do-not-disturb access, for an app that requests it (`SIMEE_E2E_DND_APP`, else the Phone app,
    // which an API 36 image grants it from the start): taken away or given by each path, read back
    // by the other, and put back. An API 36 image records the grant only in `dumpsys
    // notification`'s condition providers, which both paths read (#2932).
    let dnd_app = std::env::var("SIMEE_E2E_DND_APP").unwrap_or_else(|_| "com.google.android.dialer".into());
    let has_dnd = |v: &serde_json::Value| v["dnd_access"].as_array().is_some_and(|d| d.iter().any(|p| p == dnd_app.as_str()));
    let dnd_policy = |backend: &str, extra: &[&str]| {
        let mut args = vec!["notification-policy", &avd, "--bundle-id", &dnd_app, "--backend", backend];
        args.extend_from_slice(extra);
        json(&args)
    };
    let had = has_dnd(&dnd_policy("stock", &[]));
    assert_eq!(has_dnd(&dnd_policy("native", &[])), had, "both paths read the same do-not-disturb access");
    for backend in ["native", "stock"] {
        let other = if backend == "native" { "stock" } else { "native" };
        let flipped = dnd_policy(backend, &["--dnd-access", if had { "false" } else { "true" }]);
        assert_eq!(has_dnd(&flipped), !had, "{backend}: {flipped}");
        assert_eq!(has_dnd(&dnd_policy(other, &[])), !had, "{backend}'s change reads back by {other}");
        let back = dnd_policy(backend, &["--dnd-access", if had { "true" } else { "false" }]);
        assert_eq!(has_dnd(&back), had, "{backend}: {back}");
    }
    for backend in ["native", "stock"] {
        // Posting: the runtime permission from API 33. Below it the POST_NOTIFICATION op doesn't
        // hold (an API 30 image reads it back as default), and both paths say so alike.
        if let Some(was_enabled) = enabled {
            let flip = if was_enabled { "false" } else { "true" };
            let tried = sim(&["notification-policy", &avd, "--bundle-id", &app, "--enabled", flip, "--backend", backend]);
            if !tried.status.success() {
                let why = String::from_utf8_lossy(&tried.stderr).into_owned();
                assert!(why.contains("which Android has from API 33"), "{backend}: {why}");
                continue;
            }
            let flipped = policy(backend, &["--enabled", flip]);
            assert_eq!(flipped["notifications_enabled"], !was_enabled, "{flipped}");
            let back = policy(backend, &["--enabled", if was_enabled { "true" } else { "false" }]);
            assert_eq!(back["notifications_enabled"], was_enabled, "{back}");
        }
    }
    same(&policy("native", &[]), &policy("stock", &[]), "the policy put back");
    assert_eq!(json(&["app-ops", &avd, &app])["backend_used"], "native", "auto prefers native from API 30");
}

/// `users`, `getprop` and `exec --root` (#2474) by each path: a second user created with `pm
/// create-user` is listed by both, targeted by `settings --user`, and removed (gone, or listed
/// disabled while its removal finishes); the properties both
/// paths read agree with `getprop` run in the guest; a root `id -u` answers 0. auto prefers native.
#[test]
fn users_getprop_and_root_exec_by_either_backend() {
    let Some(avd) = avd() else { return };
    let json = |args: &[&str]| -> serde_json::Value { serde_json::from_str(&ok(args)).expect("json") };
    let name = format!("simee_e2e_{}", std::process::id());
    let made = ok(&["exec", &avd, "pm", "create-user", &name]);
    let id: String = made.trim().rsplit(' ').next().unwrap_or_default().chars().filter(char::is_ascii_digit).collect();
    let uid: u64 = id.parse().unwrap_or_else(|_| panic!("pm create-user printed {made}"));
    let mut seen = Vec::new();
    for backend in ["native", "stock"] {
        let users = json(&["users", &avd, "--backend", backend]);
        assert_eq!(users["backend_used"], backend, "{users}");
        let row = users["users"].as_array().and_then(|u| u.iter().find(|u| u["id"] == uid)).cloned();
        let row = row.unwrap_or_else(|| panic!("{backend} lists user {id}: {users}"));
        assert_eq!(
            (row["name"].as_str(), row["kind"].as_str(), &row["current"]),
            (Some(name.as_str()), Some("full"), &serde_json::json!(false)),
            "{row}"
        );
        assert_eq!(users["current"], 0, "{users}");
        seen.push(users);
    }
    assert_eq!(seen[0]["users"], seen[1]["users"], "native and stock list the same users");
    assert_eq!(json(&["users", &avd])["backend_used"], "native", "auto prefers native from API 30");
    // The new user targeted: a setting of its own, not user 0's.
    let key = format!("simee_e2e_user_{}", std::process::id());
    ok(&["settings", &avd, "put", "secure", &key, "theirs", "--user", &id]);
    assert_eq!(ok(&["settings", &avd, "get", "secure", &key, "--user", &id]).trim_end(), "theirs");
    assert_eq!(ok(&["settings", &avd, "get", "secure", &key, "--user", "0"]).trim_end(), "null");
    ok(&["exec", &avd, "pm", "remove-user", &id]);
    // Removal finishes in the background: until then (API 30) the user is listed disabled.
    let after = json(&["users", &avd]);
    let left = after["users"].as_array().and_then(|u| u.iter().find(|u| u["id"] == uid));
    assert!(left.is_none_or(|u| u["flag_names"].as_array().is_some_and(|f| f.iter().any(|f| f == "disabled"))), "{after}");

    let keys = ["ro.build.version.sdk", "ro.build.type", "ro.simee.nope"];
    let sdk = ok(&["exec", &avd, "getprop", "ro.build.version.sdk"]);
    for backend in ["native", "stock"] {
        let mut args = vec!["getprop", avd.as_str()];
        args.extend(keys);
        args.extend(["--backend", backend]);
        let props = json(&args);
        assert_eq!(props["backend_used"], backend, "{props}");
        assert_eq!(props["properties"]["ro.build.version.sdk"].as_str(), Some(sdk.trim()), "{props}");
        assert_eq!(props["missing"], serde_json::json!(["ro.simee.nope"]), "{props}");
        let all = json(&["getprop", &avd, "--backend", backend]);
        assert!(all["count"].as_u64().is_some_and(|n| n > 100), "{backend}: {}", all["count"]);
    }
    assert_eq!(ok(&["getprop", &avd, "ro.build.version.sdk", "--value"]).trim(), sdk.trim());
    // A Play Store image has no root: refused with the reason, never run as the shell user.
    if ok(&["getprop", &avd, "ro.build.type", "--value"]).trim() == "user" {
        let refused = sim(&["exec", &avd, "--root", "id", "-u"]);
        let why = String::from_utf8_lossy(&refused.stderr).into_owned();
        assert!(!refused.status.success() && refused.stdout.is_empty() && why.contains("ro.build.type=user"), "{why}");
        return;
    }
    assert_eq!(ok(&["exec", &avd, "--root", "id", "-u"]).trim(), "0");
}

/// The guest's logcat over the API's `logs` stream, for the device by name: what `adb logcat`
/// starts with (the device's last lines) comes back as lines, and a second read answers from the
/// same stream. The stream stops by itself when nobody reads it.
#[test]
fn logs_stream_reads_the_guests_logcat() {
    let Some(avd) = avd() else { return };
    let mut session = sim_api::Session::default();
    let mut read = || {
        let params = serde_json::json!({"device": avd, "stream": true, "last": "1d", "lines": 50});
        let lines = sim_api::call_method(&mut session, "logs", &params).expect("logs");
        lines["lines"].as_array().expect("a list of lines").iter().map(|l| l.as_str().expect("a line").to_owned()).collect::<Vec<_>>()
    };
    let first = read();
    assert!(!first.is_empty() && first.len() <= 50, "{first:?}");
    assert!(first.iter().any(|l| l.contains(" I ") || l.contains(" W ") || l.contains(" E ")), "threadtime lines: {first:?}");
    assert!(!read().is_empty());
}

/// `logs`' buffers, `since`, `regex` and `clear` (#2477), by each backend: a marker logged after
/// `since` is read back through the guest agent (native) and `adb logcat -d` (stock), the events
/// buffer reads through both, and a clear of the main buffer by each path empties it.
#[test]
fn logs_buffers_since_and_clear_by_either_backend() {
    let Some(avd) = avd() else { return };
    let mut session = sim_api::Session::default();
    let mut call = |p: serde_json::Value| sim_api::call_method(&mut session, "logs", &p);
    // The guest's clock, to the second: a `since` from the host's drops the marker when the guest
    // runs a few seconds behind (#3449).
    let now_ms = || {
        let r = sim_api::call_method(
            &mut sim_api::Session::default(),
            "exec",
            &serde_json::json!({"device": avd, "program": "date", "args": ["+%s"]}),
        )
        .expect("date");
        let s = r["stdout"].as_str().unwrap_or_default().trim().to_owned();
        s.parse::<i64>().unwrap_or_else(|e| panic!("the guest's date {s:?}: {e}")) * 1000
    };
    let lines = |v: &serde_json::Value| -> Vec<String> {
        v["lines"].as_array().expect("lines").iter().map(|l| l.as_str().expect("a line").to_owned()).collect()
    };
    let android = sim_android::Android::from_env();
    let api = android.device(&avd).ok().and_then(|d| d.api_level(&android)).expect("the AVD's API level");
    for backend in ["native", "stock"] {
        let since = now_ms() - 2_000;
        let marker = format!("simee-2477-{}-{backend}", std::process::id());
        let mut s2 = sim_api::Session::default();
        // Before API 31 logd keeps the entries of the last several seconds through a clear (both
        // paths, and plain `adb logcat -c`, seen on API 30): there the check is an older marker,
        // logged well before the clear, being gone.
        let old = format!("simee-2477-{}-{backend}-old", std::process::id());
        if api < 31 {
            let args = serde_json::json!(["-t", "SimeeE2e2477", "-p", "w", &old]);
            sim_api::call_method(&mut s2, "exec", &serde_json::json!({"device": avd, "program": "log", "args": args})).expect("log");
            std::thread::sleep(std::time::Duration::from_secs(15));
        }
        let logged = sim_api::call_method(
            &mut s2,
            "exec",
            &serde_json::json!({"device": avd, "program": "log", "args": ["-t", "SimeeE2e2477", "-p", "w", &marker]}),
        );
        logged.expect("log a marker");
        let p = serde_json::json!({"device": avd, "backend": backend, "buffer": "main", "since": since, "tag": "SimeeE2e2477", "min_level": "verbose", "regex": "simee-2477"});
        let read = call(p).expect("read");
        assert_eq!(read["backend_used"], backend, "{read}");
        assert_eq!(read["buffers"], serde_json::json!(["main"]));
        let got = lines(&read);
        assert!(got.iter().any(|l| l.ends_with(&marker) && l.contains(" W SimeeE2e2477")), "{backend}: {got:?}");
        assert!(got.iter().all(|l| l.contains("simee-2477")), "the regex keeps only the markers: {got:?}");
        let events =
            call(serde_json::json!({"device": avd, "backend": backend, "buffer": "events", "last": "1d", "lines": 20})).expect("events");
        assert!(!lines(&events).is_empty(), "{backend}: the events buffer has entries: {events}");
        assert!(sim_core::logcat::parse_line(&lines(&events)[0]).is_some(), "threadtime: {events}");
        let cleared = call(serde_json::json!({"device": avd, "backend": backend, "buffer": "main", "clear": true})).expect("clear");
        assert_eq!((cleared["cleared"].as_bool(), cleared["backend_used"].as_str()), (Some(true), Some(backend)), "{cleared}");
        let after = call(serde_json::json!({"device": avd, "backend": "stock", "buffer": "main", "since": since, "tag": "SimeeE2e2477"}))
            .expect("after");
        if api < 31 {
            assert!(!lines(&after).iter().any(|l| l.ends_with(&old)), "{backend}'s clear emptied main's older entries: {after}");
        } else {
            assert!(!lines(&after).iter().any(|l| l.ends_with(&marker)), "{backend}'s clear emptied main: {after}");
        }
    }
    let auto = call(serde_json::json!({"device": avd, "buffer": "crash"})).expect("auto");
    assert_eq!(auto["backend_used"], "native", "auto prefers native from API 30: {auto}");
    let plain = call(serde_json::json!({"device": avd, "lines": 5})).expect("plain");
    // One shape for every call (#4206).
    assert!(plain["cleared"] == false && (1..=5).contains(&lines(&plain).len()), "a plain read is the last lines: {plain}");
}

/// `observe` and `watch` through simee's UiAutomation server (#2104), no APK installed, in the
/// wire format v1 (`docs/observe.md`): one read has SystemUI and the launcher, every window's hash
/// recomputed here is the one the Java server sent, the keyboard shows once a text field has
/// focus, and a watch's diff after a tap applies and hashes the same. Ignored by default: it holds
/// the device's one UiAutomation connection while it runs, and stops the server at the end.
///
/// `SIMEE_E2E_AVD=<avd> cargo nextest run -p simee --test e2e_android --run-ignored all observe_and_watch`
#[test]
#[ignore = "needs a running AVD; holds UiAutomation while it runs"]
fn observe_and_watch_read_every_window() {
    use std::time::{Duration, Instant};

    use sim_a11y::wire::{Frame, ObserveFrame, window_hash};
    use sim_android::ui::Update;

    let Some(avd) = avd() else { return };
    let android = sim_android::Android::from_env();
    let adb = android.device(&avd).and_then(|d| d.adb(&android)).expect("adb for the device");
    let sdk = android.env.sdk_root.clone();
    let shell = |cmd: &str| Command::new(&adb.adb).args(["-s", &adb.serial, "shell", cmd]).output().expect("adb shell");
    shell("input keyevent KEYCODE_WAKEUP; wm dismiss-keyguard; input keyevent KEYCODE_HOME");
    std::thread::sleep(Duration::from_secs(1));

    let started = Instant::now();
    let server = adb.ui_start(sdk.as_deref()).expect("server starts");
    let cold = started.elapsed();
    let mut client = adb.ui_connect().expect("connect");
    let first = Instant::now();
    let raw = client.observe_value().expect("observe");
    let warm = first.elapsed();
    let snap = ObserveFrame::from_value(&raw).expect("a v1 observe frame");
    assert_eq!((snap.wire, snap.frame.as_str(), snap.platform.as_str(), snap.source.as_str()), (1, "observe", "android", "uiautomation"));
    assert_eq!(snap.device, adb.serial, "the host stamps the device");
    assert!(
        snap.captured_ns > 0 && snap.device_uptime_ms > 0 && snap.epoch.len() == 16,
        "{} {} {}",
        snap.captured_ns,
        snap.device_uptime_ms,
        snap.epoch
    );
    assert!(
        !snap.displays.is_empty() && snap.displays.iter().all(|d| d.scale > 0.0 && d.rotation.is_none_or(|r| r < 4)),
        "{:?}",
        snap.displays
    );
    // The Java server's hash of each window, recomputed here from the JSON it sent.
    for w in raw["windows"].as_array().expect("windows") {
        let sent = w["hash"].as_str().expect("a hash");
        assert_eq!(window_hash(w), sent, "window {}: the hash recomputed in Rust is the one the Java server sent", w["id"]);
    }
    Frame::new(&raw).expect("a frame").verify().expect("every window hashes as sent");
    let w0 = &raw["windows"][0];
    eprintln!("smoke: window {} hash sent {} recomputed {}", w0["id"], w0["hash"], window_hash(w0));
    let packages: Vec<&str> = snap.windows.iter().filter_map(|w| w.app.as_deref()).collect();
    assert!(packages.contains(&"com.android.systemui"), "SystemUI's windows: {packages:?}");
    assert!(
        snap.windows.iter().any(|w| w.kind == "app" && w.app.as_deref().is_some_and(|p| p.contains("launcher"))),
        "the launcher: {packages:?}"
    );
    let nodes: usize = snap.windows.iter().filter_map(|w| w.root.as_ref()).map(|r| r.walk().len()).sum();
    assert!(nodes > 20, "a whole screen's nodes, not {nodes}");
    let keyed =
        snap.windows.iter().filter_map(|w| w.root.as_ref()).flat_map(|r| r.walk()).filter(|n| n.key.starts_with("ffffffff")).count();
    assert!(keyed > 0, "views keyed by their source node id");
    eprintln!(
        "smoke: server start {cold:?} (reused: {}), observe {warm:?} round trip, {} ms on the guest, {} windows, {nodes} nodes, {} bytes",
        server.reused,
        snap.read_ms,
        snap.windows.len(),
        raw.to_string().len()
    );

    // A text field with focus brings the input method's window: Settings' search opens with its
    // field focused. (Not the Google app's search: on a fresh image it answers no accessibility
    // queries, so every read of its window waits out the framework's 5 s timeout, for any client.)
    shell("am start -W -a android.settings.APP_SEARCH_SETTINGS");
    let deadline = Instant::now() + Duration::from_secs(15);
    let keyboard = loop {
        let s = client.observe().expect("observe");
        if s.windows.iter().any(|w| w.kind == "keyboard") {
            break Some(s);
        }
        if Instant::now() >= deadline {
            break None;
        }
        std::thread::sleep(Duration::from_millis(300));
    };
    let with_ime = keyboard.expect("the keyboard's window shows once a field has focus");
    let focus = with_ime.focus.as_ref().expect("input focus is on the field");
    let focused = with_ime.windows.iter().find(|w| w.id == focus.window).and_then(|w| w.root.as_ref()).expect("the focus's window");
    assert!(focused.walk().iter().any(|n| n.key == focus.node && n.focused == Some(true)), "the focus names the focused node");

    // A watch's diff after a tap applies, and the frame it leads to hashes as the server said.
    shell("input keyevent KEYCODE_HOME");
    std::thread::sleep(Duration::from_secs(1));
    let mut watch = adb.ui_connect().expect("connect").watch().expect("watch");
    while watch.next(Duration::from_millis(500)).expect("settle").is_some() {}
    // An app icon on the home screen: a clickable launcher node with a label and no resource id,
    // Messages' where it is there. Not the first such node: on API 36 that is At a Glance's date
    // (`nexuslauncher:id/date`), which opens Calendar and, with no account, Google's sign-in over
    // it, left in front of the tests that follow (#3449).
    let home = watch.frame().observe().expect("typed");
    let icons: Vec<_> = home
        .windows
        .iter()
        .filter(|w| w.app.as_deref().is_some_and(|p| p.contains("launcher")))
        .filter_map(|w| w.root.as_ref())
        .flat_map(|r| r.walk())
        .filter(|n| n.actions.iter().any(|a| a == "click") && n.label.is_some() && n.identifier.is_none())
        .cloned()
        .collect();
    let icon = icons
        .iter()
        .find(|n| n.label.as_deref().is_some_and(|l| l.starts_with("Messages")))
        .or_else(|| icons.first())
        .cloned()
        .expect("an app icon on the home screen");
    let (x, y) = icon.bounds.expect("bounds").center();
    let tapped = Instant::now();
    shell(&format!("input tap {x} {y}"));
    // Transient UI events (#3048) may come first: an app's first launch announces a live region
    // (Messages on API 31: "Once you start a new conversation, ..."). They change no frame.
    let deadline = Instant::now() + Duration::from_secs(5);
    let diff = loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match watch.next(left).expect("next").expect("a diff after the tap") {
            Update::Diff(diff) => break diff,
            Update::Event(e) => eprintln!("smoke: an event before the diff: {:?} {:?}", e.kind, e.package),
            reset @ Update::Reset(_) => panic!("a diff, not a reset: {reset:?}"),
        }
    };
    watch.frame().verify().expect("the frame the diff leads to hashes as sent");
    let ops: usize = diff.windows.changed.iter().map(|c| c.ops.len()).sum();
    eprintln!(
        "smoke: diff {:?} after tapping {:?}: {} added, {} removed, {} changed ({ops} ops), hashes {:?}",
        tapped.elapsed(),
        icon.label,
        diff.windows.added.len(),
        diff.windows.removed.len(),
        diff.windows.changed.len(),
        diff.windows.changed.iter().map(|c| (c.id, c.hash.as_str())).collect::<Vec<_>>()
    );
    // A watch that stops gets nothing after `unwatched`, and its connection observes the screen now.
    let mut again = watch.stop().expect("unwatch");
    let after = again.observe().expect("observe after unwatch");
    assert!(after.seq > diff.seq, "a fresh read, not a frame left over from the watch");
    drop(again);
    drop(client);
    assert!(adb.ui_stop().expect("stop"), "the server was running");
    // Close what the tap opened, so the next test starts from the home screen.
    let front = sim_api::call_method(&mut sim_api::Session::default(), "foreground", &serde_json::json!({"device": avd}))
        .ok()
        .and_then(|f| f["bundle_id"].as_str().map(str::to_owned))
        .unwrap_or_default();
    if !front.is_empty() && !front.contains("launcher") {
        shell(&format!("am force-stop {front}"));
    }
    shell("input keyevent KEYCODE_HOME");
}

/// Node and global actions (#2115): Settings driven by node actions alone, through the simee CLI.
/// Scroll the home list and back, open search with a click, set text in its field, then go back
/// with a global action; a key the window no longer holds is refused as `stale`.
///
/// `SIMEE_E2E_AVD=<avd> cargo nextest run -p simee --test e2e_android --run-ignored all settings_by_node_actions`
#[test]
#[ignore = "needs a running API 36 AVD; holds UiAutomation while it runs"]
fn settings_by_node_actions() {
    let Some(avd) = avd() else { return };
    settings_by_node_actions_with(&avd, None);
}

/// The same walk on the stock path (#2432): every read is `uiautomator dump` and every action
/// `input` at the node's bounds, so the frames have path keys and say `source: uiautomator`; Back
/// is a key event, as no global action has a stock path. simee's reader is stopped first, since it
/// would hold the one UiAutomation connection a dump needs.
///
/// `SIMEE_E2E_AVD=<avd> cargo nextest run -p simee --test e2e_android --run-ignored all settings_by_node_actions_through_stock`
#[test]
#[ignore = "needs a running API 36 AVD; stops simee's UI reader"]
fn settings_by_node_actions_through_stock() {
    let Some(avd) = avd() else { return };
    assert!(sim(&["observe-stop", &avd]).status.success());
    settings_by_node_actions_with(&avd, Some("stock"));
}

/// [`settings_by_node_actions`] with `backend` on every `observe` and `act` (left out: `auto`).
fn settings_by_node_actions_with(avd: &str, backend: Option<&str>) {
    use serde_json::Value;
    use sim_a11y::wire::{Node, ObserveFrame};

    let avd = avd.to_owned();
    let stock = backend == Some("stock");
    let with_backend = |mut args: Vec<String>| {
        if let Some(b) = backend {
            args.extend(["--backend".to_owned(), b.to_owned()]);
        }
        args
    };
    let observe = || {
        let args = with_backend(vec!["observe".into(), avd.clone()]);
        let raw: Value = serde_json::from_str(&ok(&args.iter().map(String::as_str).collect::<Vec<_>>())).expect("JSON");
        assert_eq!(raw["backend_used"], if stock { "stock" } else { "native" }, "{}", raw["backend_used"]);
        let frame = ObserveFrame::from_value(&raw).expect("an observe frame");
        sim_a11y::wire::Frame::new(&raw).expect("a frame a receiver accepts");
        assert_eq!(frame.source, if stock { "uiautomator" } else { "uiautomation" });
        frame
    };
    // The first node of an app's window that `pick` takes, with its window id.
    let find = |frame: &ObserveFrame, app: &str, pick: &dyn Fn(&Node) -> bool| -> Option<(i64, Node)> {
        frame
            .windows
            .iter()
            .filter(|w| w.app.as_deref() == Some(app))
            .find_map(|w| w.root.as_ref().and_then(|r| r.walk().into_iter().find(|n| pick(n)).map(|n| (w.id, n.clone()))))
    };
    let act = |window: i64, key: &str, action: &[&str]| -> Value {
        let mut args = vec!["act".to_owned(), avd.clone(), window.to_string(), key.to_owned()];
        args.extend(action.iter().map(|a| (*a).to_owned()));
        let args = with_backend(args);
        let out: Value = serde_json::from_str(&ok(&args.iter().map(String::as_str).collect::<Vec<_>>())).expect("JSON");
        assert_eq!(out["backend_used"], if stock { "stock" } else { "native" }, "{out}");
        assert_eq!(out.get("via").and_then(Value::as_str), stock.then_some("input"), "{out}");
        out
    };
    let settle = || std::thread::sleep(std::time::Duration::from_millis(1500));
    let android = sim_android::Android::from_env();
    let adb = android.device(&avd).and_then(|d| d.adb(&android)).expect("adb for the device");
    let shell = |cmd: &str| Command::new(&adb.adb).args(["-s", &adb.serial, "shell", cmd]).output().expect("adb shell");
    shell("am force-stop com.android.settings; am force-stop com.google.android.settings.intelligence");
    shell("input keyevent KEYCODE_WAKEUP; wm dismiss-keyguard; am start -W -a android.settings.SETTINGS");
    let settings = "com.android.settings";
    // Settings' home, once its list is drawn.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    let home = loop {
        let f = observe();
        if find(&f, settings, &|n| n.label.as_deref() == Some("Battery")).is_some() || std::time::Instant::now() > deadline {
            break f;
        }
        settle();
    };
    let battery_y =
        |f: &ObserveFrame| find(f, settings, &|n| n.label.as_deref() == Some("Battery")).and_then(|(_, n)| n.bounds).map(|b| b.y);
    let (w, scroller) = find(&home, settings, &|n| n.actions.iter().any(|a| a == "scroll_forward")).expect("a scrollable list");
    let before = battery_y(&home);
    assert_eq!(act(w, &scroller.key, &["scroll_forward"])["accepted"], true);
    settle();
    let scrolled = observe();
    assert_ne!(battery_y(&scrolled), before, "the list moved");
    assert_eq!(act(w, &scroller.key, &["scroll_backward"])["accepted"], true);
    // Search: a click on the search bar, then text in its field.
    let (w, bar) =
        find(&home, settings, &|n| n.identifier.as_deref() == Some("com.android.settings:id/search_action_bar")).expect("search bar");
    assert_eq!(act(w, &bar.key, &["click"])["accepted"], true);
    settle();
    let search = observe();
    let (fw, field) = search
        .windows
        .iter()
        .find_map(|win| {
            win.root.as_ref()?.walk().into_iter().find(|n| n.actions.iter().any(|a| a == "set_text")).map(|n| (win.id, n.clone()))
        })
        .expect("a text field");
    assert_eq!(act(fw, &field.key, &["set_text", "--text", "wifi"])["accepted"], true);
    settle();
    let typed = observe();
    let value = typed
        .windows
        .iter()
        .find(|x| x.id == fw)
        .and_then(|x| x.root.as_ref())
        .and_then(|r| r.walk().into_iter().find(|n| n.key == field.key).and_then(|n| n.value.clone()));
    assert_eq!(value.as_deref(), Some("wifi"));
    // Back twice to Settings' home, then home: the search window and its keys are gone.
    for _ in 0..2 {
        if stock {
            assert!(shell("input keyevent KEYCODE_BACK").status.success());
        } else {
            let back: Value = serde_json::from_str(&ok(&["global-action", &avd, "back"])).expect("JSON");
            assert_eq!(back["accepted"], true);
        }
        settle();
    }
    let args = with_backend(vec!["act".into(), avd.clone(), fw.to_string(), field.key.clone(), "click".into()]);
    let gone = sim(&args.iter().map(String::as_str).collect::<Vec<_>>());
    assert!(!gone.status.success() && String::from_utf8_lossy(&gone.stderr).contains("stale: "), "{gone:?}");
    if stock {
        assert!(shell("input keyevent KEYCODE_HOME").status.success());
    } else {
        let home: Value = serde_json::from_str(&ok(&["global-action", &avd, "home"])).expect("JSON");
        assert_eq!(home["accepted"], true);
    }
    assert!(sim(&["observe-stop", &avd]).status.success());
}

/// #2130: a watch whose reader stalls while the screen changes in a burst. The server queues each
/// watcher's diffs on its own writer thread; one 16 diffs behind has them dropped and gets the
/// whole screen once it reads again (`docs/observe.md`, "Watching"). Nothing here may hang, other
/// readers must not be starved, and the frame the slow reader ends up holding must hash as sent
/// and be the screen the server reads now.
///
/// The adb forward and the socket buffers absorb a lot, so the burst is large (Settings scrolled
/// up and down on the guest, bursts repeated) and the test reports what it saw: diffs read, resets
/// read. It fails only when the watch hangs, errors, or ends on a frame that doesn't verify; the
/// overflow itself shows as a reset after the stall (`eprintln` says whether it did).
///
/// `SIMEE_E2E_AVD=<avd> cargo nextest run -p simee --test e2e_android --run-ignored all slow_watcher`
#[test]
#[ignore = "needs a running AVD; holds UiAutomation while it runs"]
fn a_slow_watcher_is_resynced_and_nothing_hangs() {
    use std::time::{Duration, Instant};

    use sim_android::ui::Update;

    let Some(avd) = avd() else { return };
    let android = sim_android::Android::from_env();
    let adb = android.device(&avd).and_then(|d| d.adb(&android)).expect("adb for the device");
    let sdk = android.env.sdk_root.clone();
    let shell = |cmd: &str| Command::new(&adb.adb).args(["-s", &adb.serial, "shell", cmd]).output().expect("adb shell");
    shell("input keyevent KEYCODE_WAKEUP; wm dismiss-keyguard; input keyevent KEYCODE_HOME");
    shell("am start -W -a android.settings.SETTINGS");
    std::thread::sleep(Duration::from_secs(1));
    adb.ui_start(sdk.as_deref()).expect("server starts");

    // A second, prompt watcher: the slow one must not hold it up.
    let mut prompt = adb.ui_connect().expect("connect").watch().expect("watch");
    let mut slow = adb.ui_connect().expect("connect").watch().expect("watch");
    while prompt.next(Duration::from_millis(500)).expect("settle").is_some() {}
    while slow.next(Duration::from_millis(500)).expect("settle").is_some() {}

    // The burst, while `slow` doesn't read. `prompt` reads as it goes (in the loop below).
    let burst = Instant::now();
    let script = "i=0; while [ $i -lt 400 ]; do input swipe 540 1900 540 500 40; input swipe 540 500 540 1900 40; i=$((i+1)); done";
    let mut guest = Command::new(&adb.adb).args(["-s", &adb.serial, "shell", script]).spawn().expect("burst");
    let mut prompt_diffs = 0usize;
    let mut prompt_resets = 0usize;
    while guest.try_wait().expect("wait").is_none() {
        match prompt.next(Duration::from_millis(200)).expect("the prompt watcher keeps reading") {
            Some(Update::Diff(_)) => prompt_diffs += 1,
            Some(Update::Reset(_)) => prompt_resets += 1,
            Some(Update::Event(_)) | None => {}
        }
    }
    let burst_took = burst.elapsed();
    std::thread::sleep(Duration::from_secs(1));

    // Now the slow reader reads everything the server kept for it.
    let drain = Instant::now();
    let (mut diffs, mut resets) = (0usize, 0usize);
    while let Some(u) = slow.next(Duration::from_secs(2)).expect("the slow watcher drains without an error") {
        match u {
            Update::Diff(_) => diffs += 1,
            Update::Reset(_) => resets += 1,
            Update::Event(_) => {}
        }
        assert!(drain.elapsed() < Duration::from_secs(120), "draining a slow watcher must end");
    }
    slow.frame().verify().expect("the frame the slow watcher ends on hashes as sent");
    eprintln!(
        "smoke: burst {burst_took:?}; prompt watcher {prompt_diffs} diffs {prompt_resets} resets; slow watcher read {diffs} diffs and {resets} resets in {:?} ({})",
        drain.elapsed(),
        if resets > 0 { "overflowed: dropped and resynced" } else { "no overflow: socket buffers held the burst" }
    );
    assert!(prompt_diffs > 0, "the prompt watcher saw the burst");

    // Both end on the screen the server reads now: the slow one after its reset caught up.
    let mut fresh = adb.ui_connect().expect("connect");
    let now = fresh.observe().expect("observe");
    let held = slow.frame().observe().expect("typed");
    assert_eq!(held.windows.len(), now.windows.len(), "the slow watcher's frame has the screen's windows");

    // Nothing leaked: the watches stop, and the server stops.
    drop(slow.stop().expect("unwatch"));
    drop(prompt.stop().expect("unwatch"));
    drop(fresh);
    assert!(adb.ui_stop().expect("stop"), "the server was running");
    shell("input keyevent KEYCODE_HOME");
}

#[test]
fn intents_and_app_links_reach_the_guest() {
    let Some(avd) = avd() else { return };
    let _front = front_app();
    let json = |args: &[&str]| -> serde_json::Value { serde_json::from_str(&ok(args)).expect("json") };
    // The apps the VIEW intents brought up, closed at the end (#3449).
    let mut browsers = Vec::new();
    // Each path (#2440 stock, #2617 native, the guest agent from API 30): the same answers.
    // From API 34 a broadcast's result can't be read natively: native refuses, auto runs stock.
    let auto = json(&["intent", &avd, "--kind", "broadcast", "--action", "com.example.simee.PING"]);
    let broadcast_native = auto["backend_used"] == "native";
    if !broadcast_native {
        assert!(auto["fallback_reason"].as_str().is_some_and(|r| r.contains("API 34")), "{auto}");
    }
    for backend in ["native", "stock"] {
        let args = [
            "intent",
            &avd,
            "--kind",
            "broadcast",
            "--action",
            "com.example.simee.PING",
            "--extras",
            r#"{"n": 3, "s": "it's; x", "a": [1, 2]}"#,
            "--backend",
            backend,
        ];
        if backend == "native" && !broadcast_native {
            let refused = sim(&args);
            assert!(!refused.status.success() && String::from_utf8_lossy(&refused.stderr).contains("API 34"), "{refused:?}");
        } else {
            let sent = json(&args);
            assert_eq!(
                (sent["kind"].as_str(), sent["result"].as_i64(), sent["backend_used"].as_str()),
                (Some("broadcast"), Some(0), Some(backend)),
                "{sent}"
            );
            assert_eq!(sent["intent"], "Intent { act=com.example.simee.PING flg=0x400000 (has extras) }", "{sent}");
        }
        let view =
            json(&["intent", &avd, "--action", "android.intent.action.VIEW", "--data", "https://example.com/", "--backend", backend]);
        assert!(view["intent"].as_str().is_some_and(|i| i.contains("example.com")), "{view}");
        browsers.push(settled_front(&avd));
        let refused = sim(&["intent", &avd, "--kind", "service", "--component", "com.example.nope/.Gone", "--backend", backend]);
        assert!(!refused.status.success(), "a service that doesn't exist is an error");
        assert!(String::from_utf8_lossy(&refused.stderr).contains("no service started"), "{refused:?}");
    }
    let auto = json(&["intent", &avd, "--component", "com.android.settings/.Settings"]);
    assert_eq!(auto["backend_used"], "native", "auto prefers the agent: {auto}");
    // Messages declares autoVerify domains on Google images; another image may lack it. App
    // links start at API 31, which both paths say on an older image.
    let messages = "com.google.android.apps.messaging";
    let installed = ok(&["apps", &avd, "--all"]).contains(messages);
    let old = String::from_utf8_lossy(&sim(&["app-links", &avd, messages, "get"]).stderr).contains("need API 31");
    if installed && !old {
        let native = json(&["app-links", &avd, messages, "get", "--user", "0", "--backend", "native"]);
        let stock = json(&["app-links", &avd, messages, "get", "--user", "0", "--backend", "stock"]);
        assert_eq!(native["links"], stock["links"], "both paths read the same links");
        assert!(native["links"]["domains"].as_array().is_some_and(|d| !d.is_empty()), "{native}");
        let sel = json(&["app-links", &avd, messages, "set", "--domain", "all", "--state", "unselected", "--user", "0"]);
        assert_eq!(sel["backend_used"], "stock", "a user's selection is pm's alone: {sel}");
        assert!(sel["fallback_reason"].as_str().is_some_and(|r| r.contains("UPDATE_DOMAIN_VERIFICATION_USER_SELECTION")), "{sel}");
    }
    browsers.sort();
    browsers.dedup();
    for app in browsers.iter().filter(|a| !a.is_empty() && !a.contains("launcher") && *a != "com.android.settings") {
        sim(&["terminate", &avd, app]);
    }
}

/// The app in front once its activity has stayed in front for a second (up to 10 s). A VIEW of a
/// web URL goes through Chrome's `IntentDispatcher`, which starts the browser's own activity a
/// moment after the intent returns: unwaited, that start landed on top of the next test's launch,
/// whose `am start -W` then waited out its 30 s (#3449).
fn settled_front(avd: &str) -> String {
    let front = || {
        let f: serde_json::Value = serde_json::from_str(&ok(&["foreground", avd, "--json"])).expect("json");
        (f["bundle_id"].as_str().unwrap_or_default().to_owned(), f["activity"].as_str().unwrap_or_default().to_owned())
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let mut last = front();
    while std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_secs(1));
        let now = front();
        if now == last {
            break;
        }
        last = now;
    }
    last.0
}

/// `screen_lock` and `biometric` `enroll` (#2473): a PIN set makes the lock secure (asleep and
/// woken, the keyguard is up and locked); `wake_and_unlock` with it unlocks; a fingerprint is
/// enrolled through Settings with it (an image with no sensor says so instead); `none` with the
/// PIN as `old` clears it, and a guard clears it if the test fails first. No result or error
/// carries the PIN.
#[test]
#[ignore = "needs a running API 36 AVD; locks its screen while it runs"]
fn screen_lock_pin_locks_enrolls_a_finger_and_clears() {
    let Some(avd) = avd() else { return };
    const PIN: &str = "4821";
    let json = |args: &[&str]| -> serde_json::Value { serde_json::from_str(&ok(args)).expect("json") };
    struct Clear<'a>(&'a str, bool);
    impl Drop for Clear<'_> {
        fn drop(&mut self) {
            if self.1 {
                sim(&["screen-lock", self.0, "--none", "--old", PIN]);
            }
        }
    }
    let set = json(&["screen-lock", &avd, "--pin", PIN, "--json"]);
    assert_eq!(set["lock"], "pin", "{set}");
    assert!(!set.to_string().contains(PIN), "the result holds the PIN: {set}");
    let mut guard = Clear(&avd, true);
    ok(&["button", &avd, "power"]);
    std::thread::sleep(std::time::Duration::from_secs(1));
    ok(&["button", &avd, "power"]);
    let f = json(&["foreground", &avd, "--json"]);
    assert_eq!(
        (&f["keyguard_showing"], &f["locked"], &f["secure"]),
        (&serde_json::json!(true), &serde_json::json!(true), &serde_json::json!(true)),
        "{f}"
    );
    let unlocked = json(&["wake-and-unlock", &avd, "--pin", PIN]);
    assert_eq!(unlocked["unlocked"], true, "{unlocked}");
    // The PIN goes on stdin (`--pin -`), never on the command line.
    let enrolled = {
        use std::io::Write;
        let mut child = Command::new(env!("CARGO_BIN_EXE_simee"))
            .args(["biometric", &avd, "enroll", "--pin", "-", "--finger-id", "2"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("simee runs");
        child.stdin.take().expect("stdin").write_all(format!("{PIN}\n").as_bytes()).expect("pin written");
        child.wait_with_output().expect("simee finishes")
    };
    let (out, err) = (String::from_utf8_lossy(&enrolled.stdout), String::from_utf8_lossy(&enrolled.stderr));
    assert!(!out.contains(PIN) && !err.contains(PIN), "the PIN was echoed: {out} {err}");
    if enrolled.status.success() {
        let e: serde_json::Value = serde_json::from_str(&out).expect("json");
        assert_eq!((e["enrolled"].as_bool(), e["finger_id"].as_u64()), (Some(true), Some(2)), "{e}");
        assert_eq!(e["enrolled_count"].as_u64(), e["enrolled_before"].as_u64().map(|n| n + 1), "{e}");
        assert!(e["touches"].as_u64().is_some_and(|t| t > 0) && e["pin_entries"] == 1, "{e}");
        // The enrolled finger matches now.
        ok(&["biometric", &avd, "match", "--finger-id", "2"]);
    } else {
        assert!(err.contains("no fingerprint sensor"), "enroll failed: {err}");
    }
    let cleared = json(&["screen-lock", &avd, "--none", "--old", PIN, "--json"]);
    assert_eq!(cleared["lock"], "none", "{cleared}");
    guard.1 = false;
    let f = json(&["foreground", &avd, "--json"]);
    assert_eq!(f["secure"], false, "{f}");
}

/// `push_file` / `pull_file` (#2475) on a real guest, by each backend: a multi-MiB binary file
/// round trips through shared storage and `/data/local/tmp` with its checksum intact, a missing
/// device file is refused, and an installed app's APKs (the base and any splits) come back as ZIPs.
#[test]
fn push_and_pull_files_round_trip_by_either_backend() {
    let Some(avd) = avd() else { return };
    let json = |args: &[&str]| -> serde_json::Value { serde_json::from_str(&ok(args)).expect("json") };
    let dir = std::env::temp_dir().join(format!("simee-e2e-files-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("tmp");
    // 3 MiB of a non-repeating byte pattern: any truncation or text mangling changes the bytes.
    let data: Vec<u8> = (0..3u32 << 20).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect();
    let src = dir.join("src.bin");
    std::fs::write(&src, &data).expect("write src");
    let src = src.to_str().expect("utf8").to_owned();
    for backend in ["native", "stock"] {
        for target in [format!("/sdcard/Download/simee-e2e-{backend}.bin"), format!("/data/local/tmp/simee-e2e-{backend}.bin")] {
            let pushed = json(&["push-file", &avd, &src, &target, "--backend", backend]);
            assert_eq!((pushed["bytes"].as_u64(), pushed["backend_used"].as_str()), (Some(data.len() as u64), Some(backend)), "{pushed}");
            assert_eq!(pushed["device_path"], target.as_str(), "{pushed}");
            let back = dir.join(format!("back-{backend}-{}.bin", target.contains("tmp")));
            let pulled = json(&["pull-file", &avd, &target, back.to_str().expect("utf8"), "--backend", backend]);
            assert_eq!((pulled["bytes"].as_u64(), pulled["backend_used"].as_str()), (Some(data.len() as u64), Some(backend)), "{pulled}");
            assert!(std::fs::read(&back).expect("pulled file") == data, "{backend} {target}: bytes differ");
            ok(&["exec", &avd, "rm", &target]);
        }
        let gone = dir.join("missing.bin");
        let out = sim(&["pull-file", &avd, "/sdcard/Download/simee-no-such-file", gone.to_str().expect("utf8"), "--backend", backend]);
        assert!(!out.status.success() && !gone.exists(), "{backend}: a missing device file is an error");
    }
    for package in ["com.android.settings", "com.google.android.gms"] {
        let out = dir.join(format!("apks-{package}"));
        let r = json(&["pull-file", &avd, package, out.to_str().expect("utf8"), "--apks"]);
        let apks = r["apks"].as_array().expect("apks");
        assert!(!apks.is_empty(), "{package}: {r}");
        for a in apks {
            let bytes = std::fs::read(a["host_path"].as_str().expect("host_path")).expect("apk");
            assert_eq!((bytes.len() as u64, &bytes[..2]), (a["bytes"].as_u64().expect("bytes"), &b"PK"[..]), "{a}");
        }
    }
    std::fs::remove_dir_all(dir).ok();
}

/// Settings' search field focused with the keyboard up, and the text it holds read back with
/// observe: `(window id, key)` and a reader of its value.
fn settings_search_field(avd: &str) -> (i64, String) {
    use serde_json::json;
    use sim_a11y::wire::ObserveFrame;

    let mut session = sim_api::Session::default();
    let mut call = |method: &str, p: serde_json::Value| sim_api::call_method(&mut session, method, &p);
    for app in ["com.android.settings", "com.google.android.settings.intelligence"] {
        call("terminate", json!({"device": avd, "bundle_id": app})).ok();
    }
    call("launch", json!({"device": avd, "bundle_id": "com.android.settings"})).expect("launch");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    let bar = loop {
        let frame = ObserveFrame::from_value(&call("observe", json!({"device": avd})).expect("observe")).expect("a frame");
        let found = frame.windows.iter().filter(|w| w.app.as_deref() == Some("com.android.settings")).find_map(|w| {
            let n = w
                .root
                .as_ref()?
                .walk()
                .into_iter()
                .find(|n| n.identifier.as_deref() == Some("com.android.settings:id/search_action_bar"))?;
            Some((w.id, n.key.clone()))
        });
        if let Some(f) = found {
            break f;
        }
        assert!(std::time::Instant::now() < deadline, "Settings' search bar never showed");
        std::thread::sleep(std::time::Duration::from_millis(500));
    };
    call("act", json!({"device": avd, "window": bar.0, "key": bar.1, "action": "click"})).expect("click the search bar");
    std::thread::sleep(std::time::Duration::from_millis(1500));
    let frame = ObserveFrame::from_value(&call("observe", json!({"device": avd})).expect("observe")).expect("a frame");
    frame
        .windows
        .iter()
        .find_map(|w| {
            let n = w.root.as_ref()?.walk().into_iter().find(|n| n.actions.iter().any(|a| a == "set_text"))?;
            Some((w.id, n.key.clone()))
        })
        .expect("the search field")
}

/// What the field `(window, key)` holds now, as observe reads it.
fn field_value(avd: &str, field: &(i64, String)) -> String {
    use serde_json::json;
    use sim_a11y::wire::ObserveFrame;

    let raw = sim_api::call_method(&mut sim_api::Session::default(), "observe", &json!({"device": avd})).expect("observe");
    let frame = ObserveFrame::from_value(&raw).expect("a frame");
    frame
        .windows
        .iter()
        .find(|w| w.id == field.0)
        .and_then(|w| w.root.as_ref())
        .and_then(|r| {
            r.walk()
                .into_iter()
                .find(|n| n.key == field.1)
                .map(|n| n.value.clone().filter(|v| Some(v) != n.hint.as_ref()).unwrap_or_default())
        })
        .unwrap_or_default()
}

/// Raw Android keycodes (#2437) on both backends, by their effect on the guest: keys typed into
/// Settings' search field land as text (native presses scan codes over the console, stock runs
/// `input keyevent`), DEL and a CTRL+A, DEL edit it, and BACK leaves the search page and HOME reaches the launcher.
///
/// `SIMEE_E2E_AVD=<avd> cargo nextest run -p simee --test e2e_android --run-ignored all raw_keycodes`
#[test]
#[ignore = "needs a running API 36 AVD; holds UiAutomation while it runs"]
fn raw_keycodes_type_and_navigate_on_both_backends() {
    use serde_json::json;

    let Some(avd) = avd() else { return };
    let mut session = sim_api::Session::default();
    let mut key = |code: serde_json::Value, backend: &str| {
        let r = sim_api::call_method(&mut session, "key", &json!({"device": avd, "android_keycode": code, "backend": backend}))
            .unwrap_or_else(|e| panic!("key {code} on {backend}: {e}"));
        assert_eq!(r["backend_used"], backend, "{r}");
        std::thread::sleep(std::time::Duration::from_millis(300));
    };
    let field = settings_search_field(&avd);
    assert_eq!(field_value(&avd, &field), "");
    for (code, backend) in [("W", "native"), ("KEYCODE_I", "native"), ("F", "stock"), ("KEYCODE_I", "stock")] {
        key(json!(code), backend);
    }
    let typed = field_value(&avd, &field);
    eprintln!("typed by raw keycodes on {avd}: {typed:?}");
    assert_eq!(typed, "wifi");
    key(json!("DEL"), "native");
    key(json!(67), "stock"); // KEYCODE_DEL by number
    assert_eq!(field_value(&avd, &field), "wi");
    // A combination: CTRL+A selects all, DEL removes it, on each path.
    for backend in ["native", "stock"] {
        key(json!("F"), backend);
        let r = sim_api::call_method(
            &mut sim_api::Session::default(),
            "key",
            &json!({"device": avd, "android_keycode": "A", "modifiers": ["CTRL"], "backend": backend}),
        )
        .expect("ctrl+a");
        assert_eq!(r["keys"], json!(["KEYCODE_CTRL_LEFT", "KEYCODE_A"]), "{r}");
        std::thread::sleep(std::time::Duration::from_millis(300));
        key(json!("DEL"), backend);
        assert_eq!(field_value(&avd, &field), "", "{backend}: select all and delete emptied the field");
        key(json!("W"), backend);
        key(json!("I"), backend);
    }
    // Navigation, per path: Settings is in front; HOME reaches the launcher.
    let front = |avd: &str| {
        let f = sim_api::call_method(&mut sim_api::Session::default(), "foreground", &json!({"device": avd})).expect("foreground");
        f["bundle_id"].as_str().unwrap_or_default().to_owned()
    };
    for backend in ["native", "stock"] {
        // The search page is in front (its own app): BACK puts the keyboard down, then leaves it
        // for Settings; HOME then reaches the launcher.
        settings_search_field(&avd);
        assert_eq!(front(&avd), "com.google.android.settings.intelligence");
        let mut backs = 0;
        while front(&avd) != "com.android.settings" {
            backs += 1;
            assert!(backs <= 3, "{backend}: BACK left the search page after {backs} presses");
            key(json!("BACK"), backend);
            std::thread::sleep(std::time::Duration::from_secs(1));
        }
        eprintln!("{backend}: {backs} BACK presses left the search page");
        key(json!("HOME"), backend);
        std::thread::sleep(std::time::Duration::from_secs(1));
        let now = front(&avd);
        assert!(now.contains("launcher"), "{backend}: HOME reached {now}");
    }
    assert!(sim(&["observe-stop", &avd]).status.success());
}

/// One `KeyEvent` of `dumpsys input`'s RecentQueue: what the guest's input dispatcher was handed.
#[derive(Debug, PartialEq)]
struct GuestKey {
    action: String,
    keycode: String,
    meta: u32,
    repeat: u32,
}

/// The key events the guest's dispatcher saw last (it keeps 10), oldest first. A press through
/// either backend lands here whatever app is in front, so it observes keys no app reacts to.
fn guest_keys(avd: &str) -> Vec<GuestKey> {
    let field = |line: &str, name: &str| -> String {
        let at = line.find(&format!("{name}=")).unwrap_or_else(|| panic!("no {name} in {line}")) + name.len() + 1;
        // A value runs to the next comma; `APP_SWITCH(187)` keeps its parentheses, and the last
        // field's closing one is the event's.
        let value = line[at..].split(',').next().unwrap_or_default();
        if name == "keyCode" { value } else { value.trim_end_matches(')') }.to_owned()
    };
    // Only the dispatcher's live RecentQueue: connection queues and an old ANR dump also print
    // KeyEvent lines, which would make "the last two keys" someone else's.
    let dump = ok(&["exec", avd, "dumpsys", "input"]);
    let mut lines = dump.lines().skip_while(|l| !l.trim_start().starts_with("RecentQueue:"));
    let header = lines.next().unwrap_or_else(|| panic!("no RecentQueue in dumpsys input:\n{dump}"));
    let depth = header.len() - header.trim_start().len();
    lines
        .take_while(|l| l.len() - l.trim_start().len() > depth)
        .filter(|l| l.trim_start().starts_with("KeyEvent(deviceId"))
        .map(|l| GuestKey {
            action: field(l, "action"),
            keycode: field(l, "keyCode"),
            meta: u32::from_str_radix(field(l, "metaState").trim_start_matches("0x"), 16).expect("metaState"),
            repeat: field(l, "repeatCount").parse().expect("repeatCount"),
        })
        .collect()
}

/// Raw Android keycodes (#2437) by their effect on the guest's input dispatcher, on both backends:
/// APP_SWITCH (by name) opens Overview, so the launcher takes the foreground from Settings;
/// MEDIA_PLAY_PAUSE by name and by number (85) is one DOWN and one UP; CTRL+A is a combination, the
/// A pressed with CTRL's meta state; a long press holds (repeat DOWNs, or Android's long-press
/// flag) for `hold_ms` and returns after it; a plain press repeats nothing.
#[test]
#[ignore = "needs a running API 36 AVD; injects keys the other input tests share a queue with"]
fn raw_keycodes_reach_the_guest_dispatcher_on_both_backends() {
    let Some(avd) = avd() else { return };
    let json = |args: &[&str]| -> serde_json::Value { serde_json::from_str(&ok(args)).expect("json") };
    let settle = || std::thread::sleep(std::time::Duration::from_millis(600));
    for backend in ["native", "stock"] {
        // APP_SWITCH, by name: Settings in front, Overview afterwards (the launcher hosts it).
        ok(&["launch", &avd, "com.android.settings"]);
        std::thread::sleep(std::time::Duration::from_secs(2));
        assert_eq!(json(&["foreground", &avd, "--json"])["bundle_id"], "com.android.settings", "{backend}");
        let r = json(&["key", &avd, "APP_SWITCH", "--backend", backend]);
        assert_eq!(
            (r["backend_used"].as_str(), &r["keycodes"], r["long_press"].as_bool()),
            (Some(backend), &serde_json::json!([187]), Some(false))
        );
        std::thread::sleep(std::time::Duration::from_secs(2));
        let front = json(&["foreground", &avd, "--json"])["bundle_id"].as_str().unwrap_or_default().to_owned();
        assert!(front.contains("launcher"), "{backend}: APP_SWITCH opened Overview, but {front} is in front");
        let seen = guest_keys(&avd);
        assert_eq!(
            seen.iter().rev().take(2).rev().map(|k| (k.keycode.as_str(), k.action.as_str())).collect::<Vec<_>>(),
            [("APP_SWITCH(187)", "DOWN"), ("APP_SWITCH(187)", "UP")],
            "{backend}: {seen:?}"
        );
        ok(&["key", &avd, "HOME", "--backend", backend]);
        settle();

        // MEDIA_PLAY_PAUSE by name, then by number with --keycode: one press each.
        for key in ["MEDIA_PLAY_PAUSE", "85"] {
            let mut args = vec!["key", avd.as_str(), key, "--backend", backend];
            if key == "85" {
                args.push("--keycode");
            }
            let r = json(&args);
            assert_eq!((&r["keycodes"], r["backend_used"].as_str()), (&serde_json::json!([85]), Some(backend)), "{r}");
            settle();
            let seen = guest_keys(&avd);
            let tail: Vec<_> = seen.iter().rev().take(2).rev().collect();
            assert_eq!(
                tail.iter().map(|k| (k.keycode.as_str(), k.action.as_str(), k.repeat)).collect::<Vec<_>>(),
                [("MEDIA_PLAY_PAUSE(85)", "DOWN", 0), ("MEDIA_PLAY_PAUSE(85)", "UP", 0)],
                "{backend} {key}: {seen:?}"
            );
        }

        // A combination: the A carries CTRL's meta state (0x1000 CTRL_ON), CTRL goes down first.
        let r = json(&["key", &avd, "CTRL+A", "--backend", backend]);
        assert_eq!(r["keys"], serde_json::json!(["KEYCODE_CTRL_LEFT", "KEYCODE_A"]), "{r}");
        settle();
        let seen = guest_keys(&avd);
        let ctrl_down = seen.iter().position(|k| k.keycode == "CTRL_LEFT(113)" && k.action == "DOWN").expect("CTRL down");
        let a_down = seen.iter().position(|k| k.keycode == "A(29)" && k.action == "DOWN").expect("A down");
        assert!(ctrl_down < a_down && seen[a_down].meta & 0x1000 != 0, "{backend}: {seen:?}");

        // A long press: held for hold_ms (the call returns after it), repeating while held.
        let started = std::time::Instant::now();
        let r = json(&["key", &avd, "MEDIA_NEXT", "--long-press", "--hold", "1500", "--backend", backend]);
        assert!(started.elapsed() >= std::time::Duration::from_millis(1400), "{backend}: returned after {:?}", started.elapsed());
        assert_eq!(
            (r["hold_ms"].as_u64(), r["long_press"].as_bool(), &r["keycodes"]),
            (Some(1500), Some(true), &serde_json::json!([87])),
            "{r}"
        );
        settle();
        let seen = guest_keys(&avd);
        let held = seen.iter().filter(|k| k.keycode == "MEDIA_NEXT(87)" && k.action == "DOWN").map(|k| k.repeat).max();
        assert!(held.is_some_and(|n| n > 0), "{backend}: a long press repeats its DOWN: {seen:?}");
        assert_eq!(seen.last().map(|k| (k.keycode.as_str(), k.action.as_str())), Some(("MEDIA_NEXT(87)", "UP")), "{backend}: {seen:?}");
        let plain = json(&["key", &avd, "MEDIA_NEXT", "--backend", backend]);
        assert_eq!(plain["long_press"], false, "{plain}");
        settle();
        let last = guest_keys(&avd);
        assert!(last.len() >= 2, "{backend}: the plain press reached the queue: {}", last.len());
        assert!(last.iter().rev().take(2).all(|k| k.repeat == 0), "{backend}: a plain press does not repeat");
    }
}

/// `park` and `unpark` (#2717) through the API on a real device under simee's emu: the park
/// freezes the guest clock and the device lists as parked; the unpark resumes it, waits for adb's
/// shell, and steps the wall clock by the frozen time, so the guest reads the same skew from the
/// host as before the park. Forced past the settle check so it runs on a busy test device.
#[test]
fn park_freezes_the_guest_and_unpark_steps_its_clock_back() {
    let Some(avd) = avd() else { return };
    let _front = front_app();
    let mut session = sim_api::Session::default();
    let mut call = |method: &str, params: serde_json::Value| {
        let mut p = params;
        // `devices` lists them all and takes no `device`.
        if method != "devices" {
            p["device"] = serde_json::json!(avd);
        }
        sim_api::call_method(&mut session, method, &p).unwrap_or_else(|e| panic!("{method} {p}: {e}"))
    };
    let skew = |c: &serde_json::Value| c["skew_s"].as_i64().unwrap_or_else(|| panic!("skew_s: {c}"));
    let before = skew(&call("clock", serde_json::json!({})));
    let parked = call("park", serde_json::json!({"force": true}));
    assert_eq!(parked["frozen"], true, "{parked}");
    let listed = call("devices", serde_json::json!({"platform": "android"}));
    let row = listed.as_array().and_then(|a| a.iter().find(|d| d["udid"] == avd.as_str())).unwrap_or_else(|| panic!("listed: {listed}"));
    assert_eq!(row["parked"], true, "a listing leaves it parked and says so: {row}");
    std::thread::sleep(std::time::Duration::from_secs(3));
    let u = call("unpark", serde_json::json!({}));
    assert_eq!((&u["parked"], &u["ready"]), (&serde_json::json!(true), &serde_json::json!(true)), "{u}");
    assert!(u["frozen_ms"].as_u64().is_some_and(|f| f >= 2_900), "frozen for the 3 s slept: {u}");
    assert!(u["clock_stepped_ms"].is_u64() && u.get("clock_error").is_none(), "a freeze over 1 s steps the clock: {u}");
    assert!(u["ready_ms"].as_f64().is_some_and(|ms| ms < 1_000.0), "usable in under 1 s: {u}");
    let after = skew(&call("clock", serde_json::json!({})));
    assert!((after - before).abs() <= 2, "the guest's skew from the host is back where it was: {before} s before, {after} s after");
    let listed = call("devices", serde_json::json!({"platform": "android"}));
    let row = listed.as_array().and_then(|a| a.iter().find(|d| d["udid"] == avd.as_str())).expect("listed");
    assert_ne!(row["parked"], true, "{row}");
}

/// `gym_check` (#2563) reliability: one device state, the same checks 20 times, must give the same
/// verdicts every time (a disagreement rate of 0), and the checks must pass where the state is what
/// they say and fail where it is not. Settings' home is in front, started afresh, with its first
/// entry ("Network & internet", on API 34 and 36 alike) on screen: API 36's home has no node whose
/// text is "Settings" (#3449), only "Search Settings"; the `db`
/// check reads Settings' own database as root when the image has it, or reports an `error` that
/// says why (a Play Store image has neither run-as for Settings nor root).
///
/// `SIMEE_E2E_AVD=<avd> cargo nextest run -p simee --test e2e_android --run-ignored all gym_check`
#[test]
#[ignore = "needs a running AVD; holds UiAutomation while it runs"]
fn gym_check_gives_one_verdict_for_one_state_20_times() {
    let Some(avd) = avd() else { return };
    let mut session = sim_api::Session::default();
    for app in ["com.google.android.settings.intelligence", "com.android.settings"] {
        sim_api::call_method(&mut session, "terminate", &serde_json::json!({"device": avd, "bundle_id": app})).ok();
    }
    ok(&["launch", &avd, "com.android.settings"]);
    sim_api::call_method(&mut session, "wait_idle", &serde_json::json!({"device": avd, "quiet_ms": 1000, "timeout_ms": 20000}))
        .expect("settled");
    let checks = serde_json::json!([
        {"foreground": {"bundle_id": "com.android.settings"}},
        {"observe": {"text": "Network & internet"}},
        {"foreground": {"bundle_id": "com.android.settings", "activity": "NoSuchActivity"}},
        {"observe": {"text": "no such text anywhere on this screen"}},
        {"answer": {"equals": "done"}},
        {"db": {"bundle_id": "com.android.settings", "path": "databases/settings_slices.db", "sql": "select count(*) from slice_metadata", "expect": 0}},
    ]);
    let mut first: Option<Vec<(String, String)>> = None;
    let mut disagreements = 0;
    for _ in 0..20 {
        let out = sim_api::call_method(&mut session, "gym_check", &serde_json::json!({"device": avd, "checks": checks, "answer": "done"}))
            .expect("gym_check");
        let verdicts: Vec<(String, String)> = out["results"]
            .as_array()
            .expect("results")
            .iter()
            .map(|r| (r["kind"].as_str().unwrap_or_default().to_owned(), r["status"].as_str().unwrap_or_default().to_owned()))
            .collect();
        let first = first.get_or_insert_with(|| verdicts.clone());
        if *first != verdicts {
            disagreements += 1;
        }
    }
    let first = first.expect("a first run");
    let status = |i: usize| first[i].1.as_str();
    assert_eq!((status(0), status(1), status(2), status(3), status(4)), ("pass", "pass", "fail", "fail", "pass"), "{first:?}");
    assert!(matches!(status(5), "pass" | "fail" | "error"), "{first:?}");
    assert_eq!(disagreements, 0, "the same state gave different verdicts in {disagreements} of 20 runs: {first:?}");
}

/// Whether any process on `avd` still sees one of simee's CA mounts (source `simee-ca`): the
/// system store's tmpfs or an APEX bind of it, in any mount namespace.
fn simee_ca_mounted(avd: &str) -> String {
    let script = "for C in /proc/[0-9]*; do grep -l '^simee-ca ' $C/mounts 2>/dev/null; done; echo end";
    let out = ok(&["exec", avd, "--root", "sh", "-c", script]);
    out.lines().filter(|l| *l != "end").collect::<Vec<_>>().join(" ")
}

/// `network_clear` with inspection on (#3188): five rounds of inspection on, an app started, then
/// `network_clear`, which turns inspection off, while apps keep coming to the front beside it (a
/// new one is a zygote child, which copies the APEX bind if zygote still has it). Each clear succeeds the
/// first time, and leaves no simee CA mount in any process.
///
/// `SIMEE_E2E_AVD=<avd> cargo nextest run -p simee --test e2e_android --run-ignored all network_clear_turns_inspection_off`
#[test]
#[ignore = "needs a running google_apis AVD; sets the guest's proxy and CA stores while it runs"]
fn network_clear_turns_inspection_off_every_time() {
    let Some(avd) = avd() else { return };
    let _front = front_app();
    let mut session = sim_api::Session::default();
    // A failure after inspection went on would leave the guest's global proxy pointed at a host
    // proxy that dies with this process, and the CA trusted: turn inspection off, clear the
    // proxy and distrust the CA, as `network_clear` does. A no-op once a round already cleared.
    struct Restore<'a>(&'a str);
    impl Drop for Restore<'_> {
        fn drop(&mut self) {
            let mut session = sim_api::Session::default();
            for method in ["network_inspect", "network_clear"] {
                let p = if method == "network_inspect" {
                    serde_json::json!({"device": self.0, "on": false})
                } else {
                    serde_json::json!({"device": self.0})
                };
                let _ = sim_api::call_method(&mut session, method, &p);
            }
        }
    }
    let _restore = Restore(&avd);
    let mut call = |method: &str, p: serde_json::Value| sim_api::call_method(&mut session, method, &p);
    for round in 1..=5 {
        call("network_inspect", serde_json::json!({"device": avd, "on": true})).unwrap_or_else(|e| panic!("round {round}: on: {e}"));
        call("launch", serde_json::json!({"device": avd, "bundle_id": "com.android.settings"}))
            .unwrap_or_else(|e| panic!("round {round}: launch: {e}"));
        // Apps come to the front while the clear walks the processes; one not running yet is a
        // zygote child forked with the bind, the race #3188 suspected. None is force-stopped: an
        // app's GPU process exiting can crash emu's renderer (gfxstream's process cleanup, found
        // by this test), which is not what this one checks.
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let churn = {
            let (avd, stop) = (avd.clone(), stop.clone());
            std::thread::spawn(move || {
                let apps = ["com.android.settings", "com.android.contacts", "com.google.android.deskclock", "com.android.dialer"];
                let mut n = 0;
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    let app = apps[n % apps.len()];
                    sim(&["exec", &avd, "monkey", "-p", app, "-c", "android.intent.category.LAUNCHER", "1"]);
                    n += 1;
                }
                n
            })
        };
        let started = std::time::Instant::now();
        let cleared = call("network_clear", serde_json::json!({"device": avd}));
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let starts = churn.join().expect("churn");
        eprintln!("round {round}: network_clear in {:?} with {starts} app launches beside it", started.elapsed());
        cleared.unwrap_or_else(|e| panic!("round {round}: network_clear: {e}"));
        let left = simee_ca_mounted(&avd);
        assert!(left.is_empty(), "round {round}: simee's CA is still mounted in {left}");
        let proxy = call("network_inspect", serde_json::json!({"device": avd, "on": false}));
        assert!(proxy.is_ok(), "round {round}: inspection is off already, and off again succeeds: {proxy:?}");
    }
    ok(&["button", &avd, "home"]);
}

/// `a11y_tree` while `observe` holds UiAutomation (#3188, #2114): a dump can't connect, so the
/// tree is read through simee's UI server (`source: uiautomation`), with AutoMobile's rules
/// (every window AutoMobile keeps, at least the dump's one); after `observe_stop` the dump reads
/// the screen again, and both reads have the same root package. Twice, so the two take turns.
///
/// `SIMEE_E2E_AVD=<avd> cargo nextest run -p simee --test e2e_android --run-ignored all a11y_tree_reads_through_observe`
#[test]
#[ignore = "needs a running AVD; holds UiAutomation while it runs"]
fn a11y_tree_reads_through_observe_and_by_dump_once_it_stops() {
    let Some(avd) = avd() else { return };
    // A failure while observe holds the connection would leave the server running for the tests
    // after this one: stop it, as the last step below does. A no-op once it stopped.
    struct Restore<'a>(&'a str);
    impl Drop for Restore<'_> {
        fn drop(&mut self) {
            let _ = sim_api::call_method(&mut sim_api::Session::default(), "observe_stop", &serde_json::json!({"device": self.0}));
        }
    }
    let _restore = Restore(&avd);
    let mut session = sim_api::Session::default();
    let mut call = |method: &str, p: serde_json::Value| sim_api::call_method(&mut session, method, &p);
    let tree = serde_json::json!({"device": avd, "max_nodes": 500});
    for round in 1..=2 {
        call("observe", serde_json::json!({"device": avd, "backend": "native"})).unwrap_or_else(|e| panic!("round {round}: observe: {e}"));
        let held = call("a11y_tree", tree.clone()).unwrap_or_else(|e| panic!("round {round}: a11y_tree while observing: {e}"));
        assert!(
            held["source"] == "uiautomation" && held["nodes"].as_u64() > Some(0),
            "round {round}: read through simee's UI server: {held}"
        );
        call("observe_stop", serde_json::json!({"device": avd})).unwrap_or_else(|e| panic!("round {round}: observe_stop: {e}"));
        let mut stock = tree.clone();
        stock["backend"] = serde_json::json!("stock");
        let read = call("a11y_tree", stock.clone()).unwrap_or_else(|e| panic!("round {round}: a11y_tree after observe_stop: {e}"));
        assert!(read["source"] == "uiautomator" && read["nodes"].as_u64() > Some(0), "round {round}: the dump reads the screen: {read}");
        let windows = |t: &serde_json::Value| t["tree"]["children"].as_array().map_or(0, Vec::len);
        assert_eq!(held["tree"]["native"]["package"], read["tree"]["native"]["package"], "round {round}: the same app as a dump");
        assert!(windows(&held) >= windows(&read), "round {round}: AutoMobile's windows include the dump's: {held}");
        // One read through the reader with none running leaves none behind: the dump after it works.
        let once = call("a11y_tree", tree.clone()).unwrap_or_else(|e| panic!("round {round}: a11y_tree with no reader running: {e}"));
        assert!(once["source"] == "uiautomation" && once["backend_used"] == "native", "round {round}: {once}");
        assert_eq!(once["tree"]["native"]["package"], held["tree"]["native"]["package"], "round {round}: the same app");
        assert_eq!(windows(&once), windows(&held), "round {round}: the windows observe's reader gives");
        let left = call("observe_stop", serde_json::json!({"device": avd})).unwrap_or_else(|e| panic!("round {round}: observe_stop: {e}"));
        assert_eq!(left["stopped"], false, "round {round}: nothing was left running: {left}");
        let after = call("a11y_tree", stock).unwrap_or_else(|e| panic!("round {round}: a dump after the native read: {e}"));
        assert!(after["source"] == "uiautomator" && after["backend_used"] == "stock", "round {round}: {after}");
    }
}

/// `backend: native` (#5160) doesn't take UiAutomation from a test that has it: with `uiautomator
/// events` connected the read fails and says who holds it, `uiautomator` keeps running, and the
/// read works once it has gone.
///
/// `SIMEE_E2E_AVD=<avd> cargo nextest run -p simee --test e2e_android --run-ignored all a_native_a11y_read_leaves`
#[test]
#[ignore = "needs a running AVD; holds UiAutomation while it runs"]
fn a_native_a11y_read_leaves_a_connected_test_alone() {
    use std::io::BufRead;
    let Some(avd) = avd() else { return };
    let android = sim_android::Android::from_env();
    let adb = android.device(&avd).and_then(|d| d.adb_stock(&android)).expect("adb");
    let shell = |cmd: &str| {
        let out = Command::new(&adb.adb).args(["-s", &adb.serial, "shell", cmd]).output().expect("adb shell");
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    };
    let mut session = sim_api::Session::default();
    let mut call = |method: &str, p: serde_json::Value| sim_api::call_method(&mut session, method, &p);
    call("observe_stop", serde_json::json!({"device": avd})).expect("no reader left running");
    let mut holder = Command::new(&adb.adb)
        .args(["-s", &adb.serial, "shell", "echo $$; exec uiautomator events"])
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("uiautomator events");
    let mut pid = String::new();
    std::io::BufReader::new(holder.stdout.take().expect("stdout")).read_line(&mut pid).expect("its pid");
    let pid: u32 = pid.trim().parse().expect("a pid");
    std::thread::sleep(std::time::Duration::from_secs(4));
    let native = serde_json::json!({"device": avd, "backend": "native", "max_nodes": 50});
    let held = call("a11y_tree", native.clone());
    // The default reads fall back to a dump, which must leave the holder alone too.
    let auto = call("a11y_tree", serde_json::json!({"device": avd, "max_nodes": 50}));
    let alive = shell(&format!("[ -d /proc/{pid} ] && echo yes"));
    shell(&format!("kill {pid}"));
    let _ = holder.wait();
    let why = held.expect_err("uiautomator has the connection");
    assert!(why.contains("uiautomator"), "it names the holder: {why}");
    let why = auto.expect_err("neither read can connect");
    assert!(why.contains("native failed") && why.contains("then stock failed"), "{why}");
    assert_eq!(alive, "yes", "uiautomator still runs: {why}");
    let read = call("a11y_tree", native).expect("once it has gone");
    assert_eq!(read["source"], "uiautomation", "{read}");
}

/// emu keeps running while apps stop and start (#3188's emu that stopped mid-run): ten rounds of
/// `kill {bundle_id}` (am force-stop) on Settings, then `launch` by each backend, the calls that
/// came last before it stopped, each waiting until Settings is in front (so it has drawn, and
/// its exit frees GPU memory). After every step the guest still answers. On the renderer of
/// #3878, an app's GPU process exiting can crash emu (gfxstream's guest-process cleanup in
/// MoltenVK's `vkFreeMemory`); this is the device check for it.
///
/// `SIMEE_E2E_AVD=<avd> cargo nextest run -p simee --test e2e_android --run-ignored all emu_keeps_running`
#[test]
#[ignore = "needs a running AVD; can stop emu on a renderer without #3878's fix"]
fn emu_keeps_running_while_apps_are_force_stopped_and_launched() {
    let Some(avd) = avd() else { return };
    let _front = front_app();
    // Leaves the launcher in front for the tests after this one, as the others that launch do.
    struct Restore<'a>(&'a str);
    impl Drop for Restore<'_> {
        fn drop(&mut self) {
            sim(&["button", self.0, "home"]);
        }
    }
    let _restore = Restore(&avd);
    let mut session = sim_api::Session::default();
    let mut call = |method: &str, p: serde_json::Value| sim_api::call_method(&mut session, method, &p);
    let app = "com.android.settings";
    for round in 1..=10 {
        for backend in ["native", "stock"] {
            let step = |what: &str| format!("round {round}, {backend}: {what}");
            call("kill", serde_json::json!({"device": avd, "bundle_id": app})).unwrap_or_else(|e| panic!("{}: {e}", step("kill")));
            let launched =
                call("launch", serde_json::json!({"device": avd, "bundle_id": app, "backend": backend, "wait_foreground": true}))
                    .unwrap_or_else(|e| panic!("{}: {e}", step("launch")));
            assert_eq!(launched["backend_used"], backend, "{}: {launched}", step("launch"));
            let alive = call("getprop", serde_json::json!({"device": avd, "keys": ["sys.boot_completed"]}))
                .unwrap_or_else(|e| panic!("{}: the guest stopped answering (see <avd>/simee/emu.log): {e}", step("getprop")));
            assert!(alive.to_string().contains('1'), "{}: {alive}", step("getprop"));
        }
    }
}

/// CtrlProxy on the device (#2456, #2457): `ctrlproxy` installs, enables, reads and removes the
/// APK the same way through both backends, and simee's own client reads the screen and acts
/// through the service it enabled.
///
/// `SIMEE_E2E_CTRLPROXY_APK=<control-proxy-debug.apk>` is `scripts/ondevice-build.sh android`'s:
/// `SIMEE_E2E_AVD=<avd> SIMEE_E2E_CTRLPROXY_APK=<apk> cargo nextest run -p simee --test e2e_android --run-ignored all ctrlproxy_installs`
#[test]
#[ignore = "needs a running AVD and the CtrlProxy APK; removes CtrlProxy from the device"]
fn ctrlproxy_installs_answers_and_goes_through_both_backends() {
    use sim_android::ctrlproxy::{Client, Timeouts};
    use sim_guest::ctrlproxy::Request;
    use std::time::{Duration, Instant};
    let Some(avd) = avd() else { return };
    let apk = std::env::var("SIMEE_E2E_CTRLPROXY_APK").expect("SIMEE_E2E_CTRLPROXY_APK names the APK");
    let mut session = sim_api::Session::default();
    let mut call = |backend: &str, action: &str| {
        let p = serde_json::json!({"device": avd, "backend": backend, "action": action, "apk": (action == "install").then_some(&apk)});
        sim_api::call_method(&mut session, "ctrlproxy", &p).unwrap_or_else(|e| panic!("{backend} {action}: {e}"))
    };
    // Bound and answering takes the service a moment after `enable`.
    let answering = |call: &mut dyn FnMut(&str, &str) -> serde_json::Value, backend: &str| {
        let begun = Instant::now();
        loop {
            let status = call(backend, "status");
            if status["answering"] == true || begun.elapsed() > Duration::from_secs(20) {
                return status;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    };
    let mut seen = Vec::new();
    for backend in ["native", "stock"] {
        call(backend, "install");
        assert_eq!(call(backend, "enable")["changed"], true, "{backend}");
        assert_eq!(call(backend, "enable")["changed"], false, "{backend}: twice changes nothing");
        let status = answering(&mut call, backend);
        assert_eq!(status["backend_used"], backend);
        seen.push(["state", "installed", "version_name", "enabled", "bound", "answering", "services"].map(|k| status[k].clone()));
        if backend == "stock" {
            let android = sim_android::Android::from_env();
            let adb = android.device(&avd).and_then(|d| d.adb_stock(&android)).expect("adb");
            let port = std::net::TcpListener::bind(("127.0.0.1", 0)).and_then(|l| l.local_addr()).expect("a free port").port();
            let mut client = Client::connect_forwarded(&adb, port, None, Timeouts::default()).expect("connects");
            let mut ask =
                |kind: &str, fields| client.call(Request::new(kind, fields).expect("valid")).unwrap_or_else(|e| panic!("{kind}: {e}"));
            let tree = ask("request_hierarchy", serde_json::json!({}));
            assert!(tree.body.values().any(|v| v.to_string().contains("com.")), "a screen: {tree:?}");
            ask("request_global_action", serde_json::json!({"action": "home"}));
            drop(client);
            let removed = Command::new("adb").args(["-s", &adb.serial, "forward", "--remove", &format!("tcp:{port}")]).status();
            assert!(removed.is_ok_and(|s| s.success()), "the forward is removed");
        }
        assert_eq!(call(backend, "remove")["uninstalled"], true, "{backend}");
        assert_eq!(call(backend, "status")["installed"], false, "{backend}");
    }
    assert_eq!(seen[0], seen[1], "both backends read the same status");
    assert_eq!(seen[0][5], true, "the service answers: {seen:?}");
}

/// `type` with `clear` replaces what a field holds while simee's reader runs (#4865): below Android 14
/// the old text used to stay.
///
/// `SIMEE_E2E_AVD=<avd> cargo nextest run -p simee --test e2e_android --run-ignored all type_with_clear`
#[test]
#[ignore = "needs a running AVD (API 30 for what it guards); holds UiAutomation while it runs"]
fn type_with_clear_replaces_the_text_while_the_reader_runs() {
    use serde_json::json;
    let Some(avd) = avd() else { return };
    let field = settings_search_field(&avd);
    let mut session = sim_api::Session::default();
    let mut call = |method: &str, p: serde_json::Value| sim_api::call_method(&mut session, method, &p);
    call("type", json!({"device": avd, "text": "old words"})).expect("type");
    call("observe", json!({"device": avd})).expect("the reader runs");
    let typed = call("type", json!({"device": avd, "text": "abc", "clear": true})).expect("type over it");
    assert_eq!(field_value(&avd, &field), "abc", "{typed}");
    call("button", json!({"device": avd, "button": "home"})).expect("home");
}

/// An app opens at once after `locale` changes the language (#4866), and one that is open keeps running: the
/// guest agent changes it as Settings does, with no framework restart (#5160).
///
/// `SIMEE_E2E_AVD=<avd> cargo nextest run -p simee --test e2e_android --run-ignored all launch_works_right_after`
#[test]
#[ignore = "changes the device's language twice; needs a running AVD"]
fn launch_works_right_after_a_language_change() {
    use serde_json::json;
    let Some(avd) = avd() else { return };
    let mut session = sim_api::Session::default();
    let mut call = |method: &str, p: serde_json::Value| sim_api::call_method(&mut session, method, &p);
    let android = sim_android::Android::from_env();
    let adb = android.device(&avd).and_then(|d| d.adb(&android)).expect("adb");
    let pid = || {
        let out = Command::new(&adb.adb).args(["-s", &adb.serial, "shell", "pidof com.android.settings"]).output().expect("adb shell");
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    // Read as the list of languages, set as one.
    let before = call("locale", json!({"device": avd, "setting": "language"})).expect("read")["value"][0].clone();
    // `backend: stock` restarts the framework as simee did before, and both come to the same languages.
    let mut german = Vec::new();
    for (value, backend) in [(json!("de-DE"), "auto"), (before.clone(), "auto"), (json!("de-DE"), "stock"), (before, "auto")] {
        call("launch", json!({"device": avd, "bundle_id": "com.android.settings"})).expect("launch");
        let running = pid();
        assert!(!running.trim().is_empty(), "Settings runs");
        let set =
            call("locale", json!({"device": avd, "setting": "language", "value": value, "backend": backend})).expect("set the language");
        assert_eq!(set["restarted"], backend == "stock", "{set}");
        assert_eq!(pid() == running, backend != "stock", "Settings keeps running unless the framework restarts: {set}");
        if value == "de-DE" {
            german.push(set["value"].clone());
        }
        let opened = call("launch", json!({"device": avd, "bundle_id": "com.android.settings"}));
        assert!(opened.is_ok(), "launch right after {set}: {opened:?}");
    }
    assert_eq!(german, [json!(["de-DE"]), json!(["de-DE"])], "native and stock agree");
    call("terminate", json!({"device": avd, "bundle_id": "com.android.settings"})).ok();
}

const PLAYGROUND: &str = "dev.jasonpearson.automobile.playground";

/// Runs `run` with a caller of API methods, the Playground's Notifications screen in front with nothing posted, and its
/// notifications allowed; puts the permission back and takes back what was posted. Skipped where the Playground isn't installed.
fn with_playground_notifications(run: impl FnOnce(&mut dyn FnMut(&str, serde_json::Value) -> serde_json::Value)) {
    use serde_json::{Value, json};
    let Some(avd) = avd() else { return };
    let _front = front_app();
    if !ok(&["apps", &avd]).contains(PLAYGROUND) {
        eprintln!("skipped: the Playground isn't installed (scripts/ondevice-build.sh android)");
        return;
    }
    struct Restore(String, bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            let mut session = sim_api::Session::default();
            let mut call = |method: &str, mut p: Value| {
                p["device"] = json!(self.0);
                sim_api::call_method(&mut session, method, &p)
            };
            let clear = json!({"elementId": format!("{PLAYGROUND}:id/notifications_clear")});
            call("open_url", json!({"url": "automobile://notifications", "bundle_id": PLAYGROUND})).ok();
            call("tap", json!({"selector": clear, "search_ms": 5000})).ok();
            call("notification", json!({"action": "dismiss", "title": "simee e2e", "text": "another app's", "timeout_ms": 0})).ok();
            call("terminate", json!({"bundle_id": PLAYGROUND})).ok();
            if !self.1 {
                call("notification_policy", json!({"bundle_id": PLAYGROUND, "enabled": false})).ok();
            }
            call("button", json!({"button": "home"})).ok();
        }
    }
    let mut session = sim_api::Session::default();
    let mut call = |method: &str, mut p: Value| {
        p["device"] = json!(avd);
        sim_api::call_method(&mut session, method, &p).unwrap_or_else(|e| panic!("{method} {p}: {e}"))
    };
    // Null below API 33, where an app may post from the start.
    let allowed = call("notification_policy", json!({"bundle_id": PLAYGROUND}))["notifications_enabled"] != json!(false);
    let _restore = Restore(avd.clone(), allowed);
    if !allowed {
        call("notification_policy", json!({"bundle_id": PLAYGROUND, "enabled": true}));
    }
    call("open_url", json!({"url": "automobile://notifications", "bundle_id": PLAYGROUND}));
    playground_press(&mut call, "clear");
    playground_shows(&mut call, "Posted: none");
    run(&mut call);
}

/// Taps the button of the Playground's Notifications screen whose id ends in `button`, once the screen has stopped moving: a
/// tap during the app's opening animation lands on another button.
fn playground_press(call: &mut dyn FnMut(&str, serde_json::Value) -> serde_json::Value, button: &str) {
    let selector = serde_json::json!({"elementId": format!("{PLAYGROUND}:id/notifications_{button}")});
    let still = call("wait_for", serde_json::json!({"selector": selector, "quiet_ms": 300, "timeout_ms": 10_000}));
    assert_eq!(still["matched"], true, "{button}: {still}");
    call("tap", serde_json::json!({"selector": selector}));
}

fn playground_shows(call: &mut dyn FnMut(&str, serde_json::Value) -> serde_json::Value, text: &str) {
    let seen = call("wait_for", serde_json::json!({"for": "text_equals", "text": text, "timeout_ms": 10_000}));
    assert_eq!(seen["matched"], true, "{text}: {seen}");
}

/// The Playground's notifications once there are `count` (a moment after a post, a tap or a reply), group headers aside.
fn playground_lists(call: &mut dyn FnMut(&str, serde_json::Value) -> serde_json::Value, count: usize) -> Vec<serde_json::Value> {
    let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let all = call("notifications", serde_json::json!({"bundle_id": PLAYGROUND}));
        let mut list = all["notifications"].as_array().expect("a list").clone();
        list.retain(|n| n["group_summary"] != true);
        if list.len() == count {
            return list;
        }
        assert!(std::time::Instant::now() < until, "expected {count}: {all}");
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
}

/// A one-to-one conversation (`MessagingStyle`, a long-lived shortcut, a Reply action), by `backend`: listed by its sender and
/// message, answered with the text the app then shows, opened by a tap, and dismissed.
fn a_conversation_is_driven(call: &mut dyn FnMut(&str, serde_json::Value) -> serde_json::Value, backend: &str) {
    use serde_json::json;
    playground_press(call, "post_message");
    let n = &playground_lists(call, 1)[0];
    assert_eq!((&n["title"], &n["text"], &n["conversation_title"]), (&json!("Ada"), &json!("Lunch at noon?"), &json!(null)), "{n}");
    assert_eq!((&n["actions"], &n["clearable"]), (&json!(["Reply"]), &json!(true)), "{n}");
    let ada = |action: &str| json!({"action": action, "bundle_id": PLAYGROUND, "title": "Ada", "backend": backend});
    let mut reply = ada("reply");
    reply["reply"] = json!("At noon");
    let sent = call("notification", reply);
    assert_eq!((&sent["button"], &sent["warning"]), (&json!("Reply"), &json!(null)), "{sent}");
    playground_shows(call, "Reply: At noon");
    // The app posted it again with the answer in it: still Ada's message.
    let n = &playground_lists(call, 1)[0];
    assert_eq!((&n["title"], &n["text"]), (&json!("Ada"), &json!("Lunch at noon?")), "{n}");
    call("notification", ada("tap"));
    playground_shows(call, "Opened: message");
    playground_lists(call, 0);
    playground_press(call, "post_message");
    let gone = call("notification", ada("dismiss"));
    assert_eq!(gone["notification"]["text"], "Lunch at noon?", "{gone}");
    playground_lists(call, 0);
}

/// `notifications`, `notification` and `notification_post` (#2471) on what the Playground posts: a plain notification, a
/// conversation, one with a title of its own (whose row doesn't read as the list does), and one with a bubble. `clear_all` for
/// one app leaves another's. Not checked here: that the conversations are in the shade's Conversations section and that the
/// bubble floats, which a person looks at (ondevice/android/FIXTURES.md).
///
/// `SIMEE_E2E_AVD=<avd> cargo nextest run -p simee --test e2e_android --run-ignored all playground_notifications_are`
#[test]
#[ignore = "needs a running AVD with the Playground installed; holds UiAutomation while it runs"]
fn playground_notifications_are_found_opened_answered_and_cleared() {
    use serde_json::json;
    with_playground_notifications(|call| {
        call("notification_post", json!({"tag": "simee_e2e", "title": "simee e2e", "text": "another app's"}));
        let mine = |action: &str, title: &str| json!({"action": action, "bundle_id": PLAYGROUND, "title": title});
        playground_press(call, "post_plain");
        let n = &playground_lists(call, 1)[0];
        assert_eq!((&n["title"], &n["text"], &n["actions"]), (&json!("Build finished"), &json!("All checks passed"), &json!([])), "{n}");
        let found = call("notification", mine("find", "build finished"));
        assert_eq!(found["notification"]["key"], n["key"], "{found}");
        call("notification", mine("tap", "Build finished"));
        playground_shows(call, "Opened: plain");
        playground_lists(call, 0);

        a_conversation_is_driven(call, "auto");

        playground_press(call, "post_group");
        let n = &playground_lists(call, 1)[0];
        assert_eq!(
            (&n["title"], &n["text"], &n["conversation_title"]),
            (&json!("Lunch club: Grace"), &json!("Booked a table"), &json!("Lunch club")),
            "{n}"
        );
        call("notification", mine("dismiss", "Lunch club: Grace"));
        playground_lists(call, 0);

        for button in ["post_plain", "post_message", "post_group"] {
            playground_press(call, button);
        }
        playground_lists(call, 3);
        let cleared = call("notification", json!({"action": "clear_all", "bundle_id": PLAYGROUND}));
        assert_eq!((cleared["cleared"].as_array().map(Vec::len), &cleared["kept"]), (Some(3), &json!(0)), "{cleared}");
        playground_lists(call, 0);
        call("notification", json!({"action": "find", "bundle_id": "com.android.shell", "title": "simee e2e"}));

        playground_press(call, "post_bubble");
        let n = &playground_lists(call, 1)[0];
        assert_eq!((&n["title"], &n["text"]), (&json!("Grace"), &json!("Pop this open")), "{n}");
    });
}

/// The conversation of the test above through adb alone: `cmd statusbar`, `uiautomator dump` and `input`.
///
/// `SIMEE_E2E_AVD=<avd> cargo nextest run -p simee --test e2e_android --run-ignored all a_playground_conversation`
#[test]
#[ignore = "needs a running AVD with the Playground installed; stops simee's UI reader"]
fn a_playground_conversation_is_answered_through_stock() {
    with_playground_notifications(|call| a_conversation_is_driven(call, "stock"));
}

/// `screen_reader_nav` (#5993) by each path, from the same element of Settings: the focus, read natively after each, lands on the
/// same one. The stock answer doesn't claim it. Turns TalkBack on and off, so it is run by name.
#[test]
#[ignore = "turns TalkBack on; run it by name"]
fn talkback_moves_the_same_way_by_both_paths() {
    let Some(avd) = avd() else { return };
    let _front = front_app();
    let nav = |action: &str, backend: &str| -> serde_json::Value {
        serde_json::from_str(&ok(&["screen-reader", action, &avd, "--backend", backend])).expect("json")
    };
    let focus = || -> serde_json::Value {
        // TalkBack moves a moment after the stock gesture.
        std::thread::sleep(std::time::Duration::from_secs(1));
        let frame: serde_json::Value = serde_json::from_str(&ok(&["observe", &avd, "--json"])).expect("json");
        frame["a11y_focus"].clone()
    };
    let off = sim(&["screen-reader", "next", &avd, "--backend", "stock"]);
    assert!(!off.status.success(), "with TalkBack off nothing is sent");
    ok(&["launch", &avd, "com.android.settings"]);
    ok(&["screen-reader", "on", &avd]);
    let mut landed = Vec::new();
    for backend in ["native", "stock"] {
        nav("first", "native");
        let start = focus();
        let next = nav("next", backend);
        assert_eq!((&next["backend_used"], &next["gesture"]), (&backend.into(), &"swipe_right".into()), "{next}");
        if backend == "stock" {
            assert!(next["moved"].is_null() && next["focused"].is_null() && next["focus_error"].is_string(), "{next}");
        }
        let there = focus();
        assert_ne!(start, there, "{backend} moved the focus");
        nav("prev", backend);
        assert_eq!(focus(), start, "{backend} moved it back");
        landed.push(there);
    }
    ok(&["screen-reader", "off", &avd]);
    assert_eq!(landed[0], landed[1], "both paths go to the same element");
}
