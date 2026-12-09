//! End-to-end tests against a real booted device. Skipped unless `SIMEE_E2E_UDID` names one:
//!
//! ```text
//! SIMEE_E2E_UDID=$(simee create e2e "iPhone 17" "iOS 26.5") && simee boot $SIMEE_E2E_UDID
//! SIMEE_E2E_UDID=... cargo nextest run -p simee --test e2e
//! ```

use std::process::{Command, Output};

fn udid() -> Option<String> {
    std::env::var("SIMEE_E2E_UDID").ok().filter(|s| !s.is_empty())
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
fn device_is_listed_as_booted_with_the_same_identity_simctl_reports() {
    let Some(udid) = udid() else { return };
    let ours: serde_json::Value = serde_json::from_str(&ok(&["list", "--json", "--booted"])).expect("json");
    let ours = ours.as_array().expect("array").iter().find(|d| d["udid"] == udid.as_str()).expect("listed").clone();
    let simctl = Command::new("xcrun").args(["simctl", "list", "-j", "devices"]).output().expect("simctl");
    let theirs: serde_json::Value = serde_json::from_slice(&simctl.stdout).expect("simctl json");
    let (runtime, device) = theirs["devices"]
        .as_object()
        .expect("devices")
        .iter()
        .find_map(|(rt, list)| list.as_array()?.iter().find(|d| d["udid"] == udid.as_str()).map(|d| (rt.clone(), d.clone())))
        .expect("simctl lists it");
    assert_eq!(ours["name"], device["name"]);
    assert_eq!(device["state"], "Booted");
    assert_eq!(ours["runtime_id"], runtime.as_str());
    assert_eq!(ours["device_type_id"], device["deviceTypeIdentifier"]);
}

#[test]
fn screenshot_matches_the_device_type_resolution() {
    let Some(udid) = udid() else { return };
    let dir = std::env::temp_dir().join(format!("simee-e2e-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("tmp");
    let path = dir.join("screen.png");
    ok(&["screenshot", &udid, path.to_str().expect("utf8")]);
    let decoder = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(&path).expect("png")));
    let info = decoder.read_info().expect("header").info().clone();
    let types: serde_json::Value = serde_json::from_str(&ok(&["device-types", "--json"])).expect("json");
    let list: serde_json::Value = serde_json::from_str(&ok(&["list", "--json"])).expect("json");
    let type_id = list.as_array().expect("array").iter().find(|d| d["udid"] == udid.as_str()).expect("listed")["device_type_id"].clone();
    let ty = types.as_array().expect("array").iter().find(|t| t["identifier"] == type_id).expect("type");
    let (w, h) = (ty["screen_width"].as_f64().expect("w") as u32, ty["screen_height"].as_f64().expect("h") as u32);
    assert!((info.width, info.height) == (w, h) || (info.width, info.height) == (h, w), "{}x{} vs {w}x{h}", info.width, info.height);
    std::fs::remove_dir_all(dir).ok();
}

#[test]
fn input_and_app_commands_succeed() {
    let Some(udid) = udid() else { return };
    ok(&["button", &udid, "home"]);
    ok(&["tap", &udid, "10", "10"]);
    ok(&["swipe", &udid, "600", "1800", "600", "1200", "--duration", "200"]);
    let pid: i32 = ok(&["launch", &udid, "com.apple.Preferences"]).trim().parse().expect("pid");
    assert!(pid > 0);
    ok(&["terminate", &udid, "com.apple.Preferences"]);
    assert!(ok(&["apps", &udid]).lines().any(|l| l == "com.apple.Preferences"));
    ok(&["location", &udid, "37.33", "-122.03"]);
    ok(&["button", &udid, "home"]);
}

/// `foreground` (#2447): Settings launched is in front with its pid, unlocked, the screen on and
/// the App Switcher down; home puts SpringBoard in front, natively and on the stock path.
#[test]
fn foreground_names_the_front_app() {
    let Some(udid) = udid() else { return };
    let json = |args: &[&str]| -> serde_json::Value { serde_json::from_str(&ok(args)).expect("json") };
    ok(&["launch", &udid, "com.apple.Preferences"]);
    std::thread::sleep(std::time::Duration::from_secs(2));
    let f = json(&["foreground", &udid, "--json"]);
    assert_eq!((f["bundle_id"].as_str(), f["backend_used"].as_str()), (Some("com.apple.Preferences"), Some("native")), "{f}");
    assert!(f["pid"].as_i64().is_some_and(|p| p > 0), "{f}");
    let t = serde_json::json!(true);
    let n = serde_json::json!(false);
    assert_eq!((&f["screen_on"], &f["locked"], &f["app_switcher"]), (&t, &n, &n), "{f}");
    assert!(f["orientation"].is_string(), "{f}");
    ok(&["button", &udid, "home"]);
    std::thread::sleep(std::time::Duration::from_secs(1));
    assert_eq!(json(&["foreground", &udid, "--json"])["bundle_id"], "com.apple.springboard");
    let stock = json(&["foreground", &udid, "--backend", "stock", "--json"]);
    assert_eq!((stock["bundle_id"].as_str(), stock["backend_used"].as_str()), (Some("com.apple.springboard"), Some("stock")), "{stock}");
}

/// `settle --ready ui` (#2485): SpringBoard's screen reads on a booted device by either path, the
/// UI wait before the quiet one, and `auto` reads it natively.
#[test]
fn settle_ready_ui_reads_springboard_both_ways() {
    let Some(udid) = udid() else { return };
    let words = |line: &str| -> std::collections::HashMap<String, String> {
        line.split_whitespace().filter_map(|w| w.split_once('=')).map(|(k, v)| (k.to_owned(), v.trim_matches('"').to_owned())).collect()
    };
    for backend in ["auto", "stock"] {
        let w = words(&ok(&["settle", &udid, "--timeout", "120", "--ready", "ui", "--backend", backend]));
        let ui: f64 = w.get("ui_s").expect("ui_s").parse().expect("number");
        let settled: f64 = w.get("settle_s").expect("settle_s").parse().expect("number");
        assert!(ui <= settled, "{backend}: {w:?}");
        let want = if backend == "auto" { "native" } else { "stock" };
        assert_eq!(w.get("backend_used").map(String::as_str), Some(want), "{w:?}");
    }
}

#[test]
fn unknown_device_fails_cleanly() {
    let out = sim(&["tap", "no-such-device", "1", "1"]);
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("no device matches"), "stderr: {stderr}");
}

/// The data container `simctl` resolves for `bundle_id` on `udid`.
fn data_container(udid: &str, bundle_id: &str) -> String {
    let out = Command::new("xcrun").args(["simctl", "get_app_container", udid, bundle_id, "data"]).output().expect("simctl");
    assert!(out.status.success(), "get_app_container {bundle_id}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// An import made while its source still exists resolves its apps' containers under its own data
/// directory, not the source's (#170: the bundle's LaunchServices database named the source's).
/// Makes, boots and deletes two devices of `SIMEE_E2E_UDID`'s type and runtime, named with
/// `SIMEE_E2E_PREFIX` (default `e2e`): minutes.
#[test]
#[ignore = "boots two new simulators; run with --ignored"]
fn an_import_resolves_app_containers_under_its_own_data_directory() {
    let Some(udid) = udid() else { return };
    let list: serde_json::Value = serde_json::from_str(&ok(&["list", "--json"])).expect("json");
    let me = list.as_array().expect("array").iter().find(|d| d["udid"] == udid.as_str()).expect("listed").clone();
    let (ty, rt) = (me["device_type_id"].as_str().expect("type"), me["runtime_id"].as_str().expect("runtime"));
    let prefix = std::env::var("SIMEE_E2E_PREFIX").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "e2e".into());
    let tag = std::process::id();
    let (src_name, imp_name) = (format!("{prefix}-src-{tag}"), format!("{prefix}-imp-{tag}"));
    let dir = std::env::temp_dir().join(format!("simee-e2e-import-{tag}"));
    std::fs::create_dir_all(&dir).expect("tmp");
    let bundle = dir.join("source.tar");
    let source = ok(&["create", &src_name, ty, rt]).trim().to_owned();
    let result = std::panic::catch_unwind(|| {
        ok(&["boot", &source]);
        ok(&["launch", &source, "com.apple.mobilesafari"]);
        ok(&["shutdown", &source]);
        ok(&["export", &source, bundle.to_str().expect("utf8")]);
        let import = ok(&["import", bundle.to_str().expect("utf8"), &imp_name]).trim().to_owned();
        ok(&["boot", &import]);
        ok(&["launch", &import, "com.apple.mobilesafari"]);
        let path = data_container(&import, "com.apple.mobilesafari");
        (import, path)
    });
    // By name: an import that failed part way has no UDID here. `delete` refuses a booted device.
    for d in [&source, &imp_name] {
        let _ = sim(&["shutdown", d]);
        let _ = sim(&["delete", d]);
    }
    std::fs::remove_dir_all(dir).ok();
    let (import, path) = result.unwrap_or_else(|e| std::panic::resume_unwind(e));
    assert!(path.contains(&format!("/{import}/data/Containers/Data/Application/")), "{path} is not under the import's data");
    assert!(!path.contains(&source), "{path} is under the source device");
}
