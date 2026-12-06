//! End-to-end tests against a real running Android device (an AVD booted by simee). Skipped
//! unless `SIMEE_E2E_AVD` names one; needs an Apple silicon Mac:
//!
//! ```text
//! simee create e2e --platform android --system-image "system-images;android-36;google_apis;arm64-v8a"
//! simee boot e2e && SIMEE_E2E_AVD=e2e cargo nextest run -p simee --test e2e_android
//! ```

use std::process::{Command, Output};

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

#[test]
fn input_commands_succeed() {
    let Some(avd) = avd() else { return };
    ok(&["button", &avd, "home"]);
    ok(&["tap", &avd, "10", "10"]);
    ok(&["swipe", &avd, "300", "900", "300", "300", "--duration", "200"]);
    ok(&["type", &avd, "Hello"]);
    ok(&["button", &avd, "back"]);
    ok(&["location", &avd, "37.33", "-122.03"]);
    assert!(ok(&["console", &avd, "ping"]).contains("I am alive"));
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
        lines.as_array().expect("a list of lines").iter().map(|l| l.as_str().expect("a line").to_owned()).collect::<Vec<_>>()
    };
    let first = read();
    assert!(!first.is_empty() && first.len() <= 50, "{first:?}");
    assert!(first.iter().any(|l| l.contains(" I ") || l.contains(" W ") || l.contains(" E ")), "threadtime lines: {first:?}");
    assert!(!read().is_empty());
}

/// `observe` and `watch` through simee's UiAutomation server (#2104), no APK installed: one read
/// has SystemUI and the launcher, the input method once a text field has focus, and a watch
/// pushes a diff after a tap. Ignored by default: it holds the device's one UiAutomation
/// connection while it runs, and stops the server at the end.
///
/// `SIMEE_E2E_AVD=<avd> cargo nextest run -p simee --test e2e_android --run-ignored all observe_and_watch`
#[test]
#[ignore = "needs a running AVD; holds UiAutomation while it runs"]
fn observe_and_watch_read_every_window() {
    use std::time::{Duration, Instant};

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
    let snap = client.observe().expect("observe");
    let warm = first.elapsed();
    let packages: Vec<&str> = snap.windows.iter().filter_map(|w| w.meta.pkg.as_deref()).collect();
    assert!(packages.contains(&"com.android.systemui"), "SystemUI's windows: {packages:?}");
    assert!(
        snap.windows.iter().any(|w| w.meta.kind == "application" && w.meta.pkg.as_deref().is_some_and(|p| p.contains("launcher"))),
        "the launcher: {packages:?}"
    );
    let tree = sim_core::a11y::wire::to_a11y(&snap);
    assert!(tree.count() > 20, "a whole screen's nodes, not {}", tree.count());
    eprintln!(
        "smoke: server start {cold:?} (reused: {}), observe {warm:?} round trip, {} ms on the guest, {} windows, {} nodes",
        server.reused,
        snap.head.ms,
        snap.windows.len(),
        tree.count()
    );

    // A text field with focus brings the input method's window: Settings' search opens with its
    // field focused. (Not the Google app's search: on a fresh image it answers no accessibility
    // queries, so every read of its window waits out the framework's 5 s timeout, for any client.)
    shell("am start -W -a android.settings.APP_SEARCH_SETTINGS");
    let deadline = Instant::now() + Duration::from_secs(15);
    let ime = loop {
        let s = client.observe().expect("observe");
        if let Some(id) = s.head.ime {
            break Some((id, s));
        }
        if Instant::now() >= deadline {
            break None;
        }
        std::thread::sleep(Duration::from_millis(300));
    };
    let (ime_id, with_ime) = ime.expect("the input method's window shows once a field has focus");
    assert!(with_ime.windows.iter().any(|w| w.meta.id == ime_id && w.meta.kind == "input_method"));
    assert!(with_ime.head.focus.input.is_some(), "input focus is on the field");

    // A watch pushes a diff after a tap.
    shell("input keyevent KEYCODE_HOME");
    std::thread::sleep(Duration::from_secs(1));
    let mut watch = adb.ui_connect().expect("connect").watch().expect("watch");
    while watch.next(Duration::from_millis(500)).expect("settle").is_some() {}
    // An app icon on the home screen: a clickable launcher node with a label.
    let home = sim_core::a11y::wire::to_a11y(&watch.screen().observation());
    let icon = sim_core::a11y::flatten(&home)
        .into_iter()
        .map(|f| f.node)
        .find(|n| {
            n.actions.iter().any(|a| a == "click")
                && n.label.is_some()
                && n.native.get("package").and_then(|p| p.as_str()).is_some_and(|p| p.contains("launcher"))
        })
        .expect("an app icon on the home screen");
    let (x, y) = icon.bounds.expect("bounds").center();
    let tapped = Instant::now();
    shell(&format!("input tap {x} {y}"));
    let diff = watch.next(Duration::from_secs(5)).expect("next").expect("a diff after the tap");
    eprintln!(
        "smoke: diff {:?} after tapping {:?}: {} nodes, {} dropped, {} windows",
        tapped.elapsed(),
        icon.label,
        diff.nodes.len(),
        diff.drop.len(),
        diff.windows.len()
    );
    drop(watch);
    drop(client);
    assert!(adb.ui_stop().expect("stop"), "the server was running");
}
