//! The two-backend parity harness (#2428): a method with a native and a stock path runs both ways
//! on one device, and the results must agree once the fields that legitimately differ
//! (`sim_api::backend::parity_ignored`) are left out. The device runs are `--ignored` and need a
//! device named in the environment:
//!
//! ```text
//! SIMEE_E2E_AVD=<avd> cargo nextest run -p simee --test parity_backend --run-ignored only
//! SIMEE_E2E_UDID=<udid> cargo nextest run -p simee --test parity_backend --run-ignored only
//! ```

use serde_json::{Value, json};
use std::sync::{Mutex, MutexGuard};

/// The device tests change state one device shares (the front app, the keyboard, screen sleep and
/// lock, the radios), so they run one at a time (#2946): this lock serializes them under plain
/// `cargo test -- --ignored`, and `.config/nextest.toml`'s `device` group does under nextest,
/// across the e2e binaries too (#3449).
static DEVICE: Mutex<()> = Mutex::new(());

/// Holds the device for one test; a test that panicked while holding it does not poison the rest.
fn device_lock() -> MutexGuard<'static, ()> {
    DEVICE.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// A device test whose platform's device isn't named: it says so and passes, as the e2e suites'
/// do, so one run with `--run-ignored all` covers the platform whose device is named (#3449).
fn skipped(var: &str, what: &str) {
    eprintln!("skipped: set {var} to {what}");
}

/// Closes Settings and its search (#3449): a search left open keeps Gboard up and a caret blinking,
/// so the screen never settles for the next test. The tests that open it call this when they are
/// done, and the ones that need a still Settings call it first too, in case one panicked.
fn close_settings(session: &mut sim_api::Session, avd: &str) {
    for app in ["com.google.android.settings.intelligence", "com.android.settings"] {
        sim_api::call_method(session, "terminate", &json!({"device": avd, "bundle_id": app})).ok();
    }
}

/// What one parity run found: each path's result and where they disagree.
struct Parity {
    native: Value,
    stock: Value,
    diffs: Vec<String>,
}

/// Runs `method` with `params` once with `backend: native` and once with `backend: stock`, in this
/// process, and compares the two results.
fn parity(method: &str, params: &Value) -> Parity {
    let mut session = sim_api::Session::default();
    let mut run = |backend: &str| {
        let mut p = params.clone();
        p["backend"] = json!(backend);
        sim_api::call_method(&mut session, method, &p).unwrap_or_else(|e| panic!("{method} with backend {backend}: {e}"))
    };
    let (native, stock) = (run("native"), run("stock"));
    assert_eq!(native["backend_used"], "native", "{method}: native ran");
    assert_eq!(stock["backend_used"], "stock", "{method}: stock ran");
    let diffs = sim_core::backend::parity_diff(&native, &stock, sim_api::backend::parity_ignored(method));
    Parity { native, stock, diffs }
}

/// A screenshot result's image, decoded.
fn image(result: &Value) -> sim_core::frame::Frame {
    use base64::Engine as _;
    let b64 = result["png"].as_str().expect("an inline PNG");
    let png = base64::engine::general_purpose::STANDARD.decode(b64).expect("base64");
    sim_core::frame::decode_png(&png).expect("a PNG")
}

/// `screenshot` both ways on `device`: the same size, and the same pixels but for what changed
/// between the two captures (a clock, a blinking caret).
fn screenshot_parity(device: &str) {
    let run = parity("screenshot", &json!({"device": device}));
    assert!(run.diffs.is_empty(), "native and stock disagree: {:?}", run.diffs);
    let (native, stock) = (image(&run.native), image(&run.stock));
    let differ = sim_core::backend::mean_pixel_difference(&native, &stock).expect("one size");
    eprintln!("screenshot parity on {device}: {}x{}, mean pixel difference {differ:.3}", native.width, native.height);
    assert!(differ < 4.0, "the two screenshots differ by {differ:.3} per channel on average");
    let mut session = sim_api::Session::default();
    let auto = sim_api::call_method(&mut session, "screenshot", &json!({"device": device})).expect("auto");
    assert_eq!(auto["backend_used"], "native", "auto prefers native");
    assert!(auto.get("fallback_reason").is_none(), "{:?}", auto.get("fallback_reason"));
}

#[test]
fn help_lists_screenshots_two_backends_on_each_platform() {
    let help = sim_api::call_method(&mut sim_api::Session::default(), "help", &json!({"full": true})).expect("help");
    let shot = help.as_array().expect("list").iter().find(|m| m["method"] == "screenshot").expect("screenshot").clone();
    for platform in ["android", "ios"] {
        assert_eq!(shot["backends"][platform], json!({"native": "all", "stock": "all"}), "{platform}");
    }
    let scroll = help.as_array().expect("list").iter().find(|m| m["method"] == "scroll").expect("scroll").clone();
    assert!(scroll.get("backends").is_none(), "one path, no backends: {scroll}");
}

#[test]
#[ignore = "needs a booted AVD in SIMEE_E2E_AVD"]
fn screenshot_native_and_stock_agree_on_android() {
    let _device = device_lock();
    let Some(avd) = std::env::var("SIMEE_E2E_AVD").ok().filter(|s| !s.is_empty()) else {
        return skipped("SIMEE_E2E_AVD", "a booted AVD");
    };
    screenshot_parity(&avd);
}

/// Keys as Android received them (#5656), under simee's emu or a stock emulator: `key`'s Back and
/// `button`'s Home each take Settings away, by every backend that runs here, and `type`, `select`
/// and `key` by usage change the text of Settings' search field. A stock emulator refuses the native
/// path (its console passes no key on), and `auto` falls back there.
#[test]
#[ignore = "needs a booted AVD (API 33+) in SIMEE_E2E_AVD"]
fn keys_reach_android_by_every_backend() {
    let _device = device_lock();
    let Some(avd) = std::env::var("SIMEE_E2E_AVD").ok().filter(|s| !s.is_empty()) else {
        return skipped("SIMEE_E2E_AVD", "a booted AVD");
    };
    const SETTINGS: &str = "com.android.settings";
    let mut session = sim_api::Session::default();
    // A search left open keeps its text, which would be typed after.
    close_settings(&mut session, &avd);
    let mut call = |method: &str, mut p: Value| {
        p["device"] = json!(avd);
        sim_api::call_method(&mut session, method, &p)
    };
    let until = |what: &str, done: &mut dyn FnMut() -> bool| {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
        while !done() {
            assert!(std::time::Instant::now() < deadline, "{what}");
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
    };
    let front = |call: &mut dyn FnMut(&str, Value) -> Result<Value, String>| {
        call("foreground", json!({})).map(|f| f["bundle_id"].as_str().unwrap_or_default().to_owned()).unwrap_or_default()
    };
    let mut ran = Vec::new();
    for (method, press) in [("key", json!({"android_keycode": "BACK"})), ("button", json!({"button": "home"}))] {
        for backend in ["auto", "native", "stock"] {
            call("terminate", json!({"bundle_id": SETTINGS})).ok();
            call("launch", json!({"bundle_id": SETTINGS})).expect("launch");
            until("Settings in front", &mut || front(&mut call) == SETTINGS);
            let mut p = press.clone();
            p["backend"] = json!(backend);
            match call(method, p) {
                // By a stock emulator, or for `key` below API 34.
                Err(e) if backend == "native" && (e.contains("stock emulator") || e.contains("needs OS version")) => {
                    ran.push(format!("{method} native refused"));
                }
                Err(e) => panic!("{method} {backend}: {e}"),
                Ok(out) => {
                    ran.push(format!("{method} {backend} by {}", out["backend_used"]));
                    until(&format!("{method} {backend} left Settings in front: {out}"), &mut || front(&mut call) != SETTINGS);
                }
            }
        }
    }
    eprintln!("{avd}: {ran:?}");

    // What the field holds after each call, read from the screen.
    let adb = |args: &str| {
        let android = sim_android::Android::default();
        let adb = android.device(&avd).and_then(|d| d.adb(&android)).expect("adb");
        adb.shell_unlisted(args, std::time::Duration::from_secs(20)).expect(args).1
    };
    let field = || {
        adb(
            "uiautomator dump /data/local/tmp/simee-keys.xml >/dev/null 2>&1; cat /data/local/tmp/simee-keys.xml; rm -f /data/local/tmp/simee-keys.xml",
        )
    };
    adb("am start -W -a android.settings.APP_SEARCH_SETTINGS");
    until("the search field", &mut || field().contains("class=\"android.widget.EditText\""));
    let mut holds = |method: &str, p: Value, text: &str| {
        let out = call(method, p.clone()).unwrap_or_else(|e| panic!("{method} {p}: {e}"));
        until(&format!("{text:?} after {method} {p} ({out})"), &mut || field().contains(&format!("text=\"{text}\"")));
    };
    // A capital typed before the select: its Shift must not cost the selection (#5853).
    holds("type", json!({"text": "Hello World"}), "Hello World");
    holds("select", json!({"extent": "left", "count": 3}), "Hello World");
    holds("type", json!({"text": "x"}), "Hello Wox");
    holds("key", json!({"usage": 0x2a}), "Hello Wo");
    // A second select extends the first.
    holds("select", json!({"extent": "left"}), "Hello Wo");
    holds("select", json!({"extent": "left"}), "Hello Wo");
    holds("type", json!({"text": "OK!"}), "Hello OK!");
    holds("select", json!({"extent": "line_start"}), "Hello OK!");
    holds("type", json!({"text": "b"}), "b");
    holds("type", json!({"text": "Wifi 5%s it's", "clear": true}), "Wifi 5%s it's");
    close_settings(&mut session, &avd);
}

/// An overlay display (#4101) shot and tapped both ways: one size, one picture. The overlay setting is
/// put back as it was found.
#[test]
#[ignore = "needs a booted AVD (API 34+) in SIMEE_E2E_AVD"]
fn an_overlay_displays_screenshot_and_tap_agree_on_android() {
    let _device = device_lock();
    let Some(avd) = std::env::var("SIMEE_E2E_AVD").ok().filter(|s| !s.is_empty()) else {
        return skipped("SIMEE_E2E_AVD", "a booted AVD");
    };
    const KEY: &str = "overlay_display_devices";
    let mut session = sim_api::Session::default();
    let mut call = |method: &str, p: Value| sim_api::call_method(&mut session, method, &p);
    let had = call("settings", json!({"device": avd, "action": "get", "namespace": "global", "key": KEY})).expect("get");
    call("settings", json!({"device": avd, "action": "put", "namespace": "global", "key": KEY, "value": "1280x720/213"})).expect("put");
    let display = json!({"device": avd, "display": "overlay"});
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while call("screen", display.clone()).is_err() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    let checked = std::panic::catch_unwind(|| {
        // The overlay's launcher draws its first frame after the display is there.
        std::thread::sleep(std::time::Duration::from_secs(3));
        let run = parity("screenshot", &display);
        assert!(run.diffs.is_empty(), "native and stock disagree: {:?}", run.diffs);
        let (native, stock) = (image(&run.native), image(&run.stock));
        assert_eq!((native.width, native.height), (1280, 720));
        let differ = sim_core::backend::mean_pixel_difference(&native, &stock).expect("one size");
        assert!(differ < 4.0, "the two screenshots differ by {differ:.3} per channel on average");
        eprintln!("overlay display parity on {avd}: mean pixel difference {differ:.3}");
        let tap = parity("tap", &json!({"device": avd, "display": "overlay", "x": 640, "y": 360}));
        assert!(tap.diffs.is_empty(), "native and stock disagree: {:?}", tap.diffs);
    });
    let back = match had["value"].as_str() {
        Some(value) => json!({"device": avd, "action": "put", "namespace": "global", "key": KEY, "value": value}),
        None => json!({"device": avd, "action": "delete", "namespace": "global", "key": KEY}),
    };
    call("settings", back).expect("the setting put back");
    if let Err(panic) = checked {
        std::panic::resume_unwind(panic);
    }
}

#[test]
#[ignore = "needs a booted simulator in SIMEE_E2E_UDID"]
fn screenshot_native_and_stock_agree_on_ios() {
    let _device = device_lock();
    let Some(udid) = std::env::var("SIMEE_E2E_UDID").ok().filter(|s| !s.is_empty()) else {
        return skipped("SIMEE_E2E_UDID", "a booted simulator");
    };
    screenshot_parity(&udid);
}

/// `settle {ready: "ui"}` both ways on a booted simulator (#2485): SpringBoard's screen is
/// readable by either path (native: a labeled SpringBoard button through the accessibility
/// helper; stock: `simctl bootstatus -b` and a `simctl io screenshot`), each answers `ui_s` within
/// its settle time, and the results agree but for the timings; auto prefers native.
#[test]
#[ignore = "needs a booted simulator in SIMEE_E2E_UDID"]
fn settle_ready_ui_native_and_stock_agree_on_ios() {
    let _device = device_lock();
    let Some(udid) = std::env::var("SIMEE_E2E_UDID").ok().filter(|s| !s.is_empty()) else {
        return skipped("SIMEE_E2E_UDID", "a booted simulator");
    };
    let params = json!({"device": udid, "ready": "ui", "window_s": 3, "timeout_s": 120});
    let run = parity("settle", &params);
    assert!(run.diffs.is_empty(), "native and stock disagree: {:?}", run.diffs);
    for r in [&run.native, &run.stock] {
        let (ui, settled) = (r["ui_s"].as_f64().expect("ui_s"), r["settle_s"].as_f64().expect("settle_s"));
        assert!(ui <= settled, "the UI wait comes first: {r}");
    }
    eprintln!("settle ready ui parity on {udid}: native {} / stock {}", run.native, run.stock);
    let auto = sim_api::call_method(&mut sim_api::Session::default(), "settle", &params).expect("auto");
    assert_eq!(auto["backend_used"], "native", "auto prefers native: {auto}");
}

/// `ui_updates {source: "uikit"}` both ways on an idle Settings screen (#741): CoreSimulator's
/// `log stream` and `simctl spawn`'s give the same result but for the window's length and its
/// record: the same shape, and next to no update cycles on a still screen.
#[test]
#[ignore = "needs a booted simulator in SIMEE_E2E_UDID"]
fn ui_updates_uikit_native_and_stock_agree_on_ios() {
    let _device = device_lock();
    let Some(udid) = std::env::var("SIMEE_E2E_UDID").ok().filter(|s| !s.is_empty()) else {
        return skipped("SIMEE_E2E_UDID", "a booted simulator");
    };
    let mut session = sim_api::Session::default();
    sim_api::call_method(&mut session, "launch", &json!({"device": udid, "bundle_id": "com.apple.Preferences"})).expect("launch");
    // Settings' launch animation, first layout and cell prefetching are over before either window
    // opens: 3 s after `launch` it still configures cells (about 15 to 25 update cycles in 2 s).
    std::thread::sleep(std::time::Duration::from_secs(8));
    let run = parity("ui_updates", &json!({"device": udid, "app": "com.apple.Preferences", "source": "uikit", "duration_s": 2}));
    eprintln!("ui_updates uikit parity on {udid}: native {} / stock {}", run.native, run.stock);
    // A still screen may still log a stray cycle or commit in one window and not the other (a
    // cursor, a timer): what is counted is compared as near 0, and the rest exactly.
    const COUNTED: &[&str] =
        &["frames", "passes", "updates", "update_ms", "instructions", "stalls", "nodes", "truncated", "per_frame", "limits"];
    let ignored: Vec<&str> = sim_api::backend::parity_ignored("ui_updates").iter().chain(COUNTED).copied().collect();
    let diffs = sim_core::backend::parity_diff(&run.native, &run.stock, &ignored);
    assert!(diffs.is_empty(), "native and stock disagree: {diffs:?}");
    let keys = |r: &Value| r.as_object().expect("an object").keys().cloned().collect::<Vec<_>>();
    assert_eq!(keys(&run.native), keys(&run.stock), "one shape");
    let shared = |r: &Value| r["limits"].as_array().expect("limits")[..4].to_vec();
    assert_eq!(shared(&run.native), shared(&run.stock), "the source's own limits");
    for r in [&run.native, &run.stock] {
        assert_eq!(r["framework"], "uikit", "{r}");
        for counted in ["updates", "frames"] {
            assert!(r[counted].as_u64().is_some_and(|n| n <= 3), "an idle screen has next to no {counted}: {r}");
        }
        assert_eq!(r["stream_dropped"], 0, "{r}");
    }
}

/// `app_info` both ways on an iOS simulator (#2443): the bundle native finds on the host and the
/// one `simctl get_app_container` names answer alike. The app is `SIMEE_E2E_APP`, else the first
/// installed app that isn't Apple's (system apps have no bundle container: native can't read
/// them).
#[test]
#[ignore = "needs a booted simulator in SIMEE_E2E_UDID with an app installed"]
fn app_info_native_and_stock_agree_on_ios() {
    let _device = device_lock();
    let Some(udid) = std::env::var("SIMEE_E2E_UDID").ok().filter(|s| !s.is_empty()) else {
        return skipped("SIMEE_E2E_UDID", "a booted simulator");
    };
    let app = std::env::var("SIMEE_E2E_APP").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| {
        let apps = sim_api::call_method(&mut sim_api::Session::default(), "apps", &json!({"device": udid})).expect("apps");
        let ids = apps.as_array().expect("list");
        let found = ids.iter().filter_map(Value::as_str).find(|id| !id.starts_with("com.apple."));
        found.expect("install an app first, or name one in SIMEE_E2E_APP").to_owned()
    });
    let run = parity("app_info", &json!({"device": udid, "bundle_id": app}));
    assert!(run.diffs.is_empty(), "native and stock disagree: {:?}", run.diffs);
    eprintln!("app_info parity on {udid} for {app}: {}", run.native);
}

/// Adds a password for `account` to the first access group a program is entitled to.
#[cfg(target_os = "macos")]
const KEYCHAIN_ADDER: &str = r#"
#import <Foundation/Foundation.h>
#import <Security/Security.h>
int main(int argc, char **argv) {
    @autoreleasepool {
        NSDictionary *item = @{
            (__bridge id)kSecClass : (__bridge id)kSecClassGenericPassword,
            (__bridge id)kSecAttrAccount : @(argv[argc - 1]),
            (__bridge id)kSecAttrService : @"dev.simee.parity",
            (__bridge id)kSecValueData : [@"secret" dataUsingEncoding:NSUTF8StringEncoding],
        };
        return SecItemAdd((__bridge CFDictionaryRef)item, NULL) == errSecSuccess ? 0 : 1;
    }
}
"#;

/// `keychain_items` both ways on an iOS simulator (#2518): CoreSimulator's spawn and `simctl spawn` of
/// the same tool list an app's items alike, and each deletes the one it is told to. The app is
/// `SIMEE_E2E_APP`, else Safari; the test's own items go into its first access group and out again.
#[cfg(target_os = "macos")]
#[test]
#[ignore = "needs a booted simulator in SIMEE_E2E_UDID"]
fn keychain_items_native_and_stock_agree_on_ios() {
    let _device = device_lock();
    let Some(udid) = std::env::var("SIMEE_E2E_UDID").ok().filter(|s| !s.is_empty()) else {
        return skipped("SIMEE_E2E_UDID", "a booted simulator");
    };
    let app = std::env::var("SIMEE_E2E_APP").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "com.apple.mobilesafari".to_owned());
    let mut session = sim_api::Session::default();
    let mut call = |method: &str, p: Value| sim_api::call_method(&mut session, method, &p).unwrap_or_else(|e| panic!("{method}: {e}"));
    let groups = call("keychain_items", json!({"device": udid, "bundle_id": app}))["groups"].clone();
    let group = groups[0].as_str().expect("an app with a keychain access group").to_owned();
    let entitlements = sim_core::keychain::entitlements(std::slice::from_ref(&group));
    let flags = ["-framework", "Foundation", "-framework", "Security"];
    let adder =
        sim_netshape::entitled_tool(sim_netshape::Sdk::Ios, "keychain-parity-adder", KEYCHAIN_ADDER, &entitlements, &flags).expect("adder");
    let ours = json!({"device": udid, "bundle_id": app, "service": "dev.simee.parity"});
    let with = |extra: Value| {
        let mut p = ours.clone();
        p.as_object_mut().expect("object").extend(extra.as_object().expect("object").clone());
        p
    };
    call("keychain_items", with(json!({"action": "delete"})));
    for account in ["native", "stock"] {
        let ran = call("exec", json!({"device": udid, "program": adder, "args": [account]}));
        assert_eq!(ran["exit_code"], 0, "{ran}");
    }

    let run = parity("keychain_items", &json!({"device": udid, "bundle_id": app}));
    assert!(run.diffs.is_empty(), "native and stock disagree: {:?}", run.diffs);
    let run = parity("keychain_items", &ours);
    assert!(run.diffs.is_empty(), "native and stock disagree: {:?}", run.diffs);
    let items = run.native["items"].as_array().expect("items");
    assert_eq!(items.iter().map(|i| i["account"].as_str()).collect::<Vec<_>>(), [Some("native"), Some("stock")]);
    assert!(items.iter().all(|i| i["group"] == group.as_str() && i["class"] == "generic_password"), "{items:?}");
    assert!(!run.native.to_string().contains("secret"), "no secret is answered: {}", run.native);

    for backend in ["native", "stock"] {
        let gone = call("keychain_items", with(json!({"action": "delete", "account": backend, "backend": backend})));
        assert_eq!(gone["backend_used"], backend);
        assert_eq!(gone["deleted"].as_array().map(Vec::len), Some(1), "{gone}");
        assert_eq!(gone["deleted"][0]["account"], backend);
        let again = call("keychain_items", with(json!({"action": "delete", "account": backend, "backend": backend})));
        assert_eq!(again["deleted"], json!([]), "deleting it again finds nothing");
    }
    assert_eq!(call("keychain_items", ours.clone())["items"], json!([]));
}

/// `app_info` both ways on an AVD simee's emu runs (#2643): simee's own adb client and the `adb`
/// binary read the same `dumpsys package` and signing block. The app is `SIMEE_E2E_APP`, else
/// Settings; auto prefers native.
#[test]
#[ignore = "needs a booted AVD in SIMEE_E2E_AVD"]
fn app_info_native_and_stock_agree_on_android() {
    let _device = device_lock();
    let Some(avd) = std::env::var("SIMEE_E2E_AVD").ok().filter(|s| !s.is_empty()) else {
        return skipped("SIMEE_E2E_AVD", "a booted AVD");
    };
    let app = std::env::var("SIMEE_E2E_APP").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "com.android.settings".to_owned());
    let run = parity("app_info", &json!({"device": avd, "bundle_id": app}));
    assert!(run.diffs.is_empty(), "native and stock disagree: {:?}", run.diffs);
    assert!(run.native["signing"]["certificates"].as_array().is_some_and(|c| !c.is_empty()), "{}", run.native);
    let auto = sim_api::call_method(&mut sim_api::Session::default(), "app_info", &json!({"device": avd, "bundle_id": app})).expect("auto");
    assert_eq!(auto["backend_used"], "native", "auto prefers native: {auto}");
}

/// `wait_idle` both ways on a still screen (#2448): each answers, idle within its quiet period
/// and a poll, and the results agree but for how long each waited.
#[test]
#[ignore = "needs a booted AVD in SIMEE_E2E_AVD"]
fn wait_idle_native_and_stock_agree_on_android() {
    let _device = device_lock();
    let Some(avd) = std::env::var("SIMEE_E2E_AVD").ok().filter(|s| !s.is_empty()) else {
        return skipped("SIMEE_E2E_AVD", "a booted AVD");
    };
    // Settings in front and given time to settle, so the screen is still for both runs.
    let mut session = sim_api::Session::default();
    close_settings(&mut session, &avd);
    sim_api::call_method(&mut session, "launch", &json!({"device": avd, "bundle_id": "com.android.settings"})).expect("launch");
    sim_api::call_method(&mut session, "wait_idle", &json!({"device": avd, "quiet_ms": 2000, "timeout_ms": 20000})).expect("settled");
    let run = parity("wait_idle", &json!({"device": avd, "quiet_ms": 300}));
    assert!(run.diffs.is_empty(), "native and stock disagree: {:?}", run.diffs);
    for r in [&run.native, &run.stock] {
        let waited = r["waited_ms"].as_u64().expect("waited_ms");
        assert!((300..1000).contains(&waited), "{r}");
    }
}

/// `wait_idle {criterion: jank}` both ways on a still screen (#4556): the guest agent and adb name
/// the same app and both call it calm within the hold and a few reads.
#[test]
#[ignore = "needs a booted AVD in SIMEE_E2E_AVD"]
fn wait_idle_for_jank_native_and_stock_agree_on_android() {
    let _device = device_lock();
    let Some(avd) = std::env::var("SIMEE_E2E_AVD").ok().filter(|s| !s.is_empty()) else {
        return skipped("SIMEE_E2E_AVD", "a booted AVD");
    };
    let mut session = sim_api::Session::default();
    close_settings(&mut session, &avd);
    sim_api::call_method(&mut session, "launch", &json!({"device": avd, "bundle_id": "com.android.settings"})).expect("launch");
    sim_api::call_method(&mut session, "wait_idle", &json!({"device": avd, "quiet_ms": 2000, "timeout_ms": 20000})).expect("settled");
    let run = parity("wait_idle", &json!({"device": avd, "criterion": "jank"}));
    assert!(run.diffs.is_empty(), "native and stock disagree: {:?}", run.diffs);
    for r in [&run.native, &run.stock] {
        assert_eq!(r["bundle_id"], "com.android.settings", "{r}");
        assert!(r["polls"].as_u64().is_some_and(|n| n >= 1), "{r}");
    }
    eprintln!("jank parity on {avd}: native {}, stock {}", run.native, run.stock);
}

/// `display_profile` has one path until the guest channel's exists (#2484): `backend: stock` answers,
/// `native` says it is missing, and the same read comes back on `auto`.
#[test]
#[ignore = "needs a booted AVD in SIMEE_E2E_AVD"]
fn display_profile_stock_and_auto_agree_on_android() {
    let _device = device_lock();
    let Some(avd) = std::env::var("SIMEE_E2E_AVD").ok().filter(|s| !s.is_empty()) else {
        return skipped("SIMEE_E2E_AVD", "a booted AVD");
    };
    let call = |backend: &str| {
        sim_api::call_method(&mut sim_api::Session::default(), "display_profile", &json!({"device": avd, "backend": backend}))
    };
    let (stock, auto) = (call("stock").expect("stock"), call("auto").expect("auto"));
    for field in ["cutout", "nav_mode", "force_dark", "available"] {
        assert_eq!(stock[field], auto[field], "{field}");
    }
    assert!(call("native").is_err(), "no native path yet");
}

/// `connectivity` both ways on `device`: the same six readings and the same commands.
#[test]
#[ignore = "needs a booted AVD in SIMEE_E2E_AVD"]
fn connectivity_native_and_stock_agree_on_android() {
    let _device = device_lock();
    let Some(avd) = std::env::var("SIMEE_E2E_AVD").ok().filter(|s| !s.is_empty()) else {
        return skipped("SIMEE_E2E_AVD", "a booted AVD");
    };
    let run = parity("connectivity", &json!({"device": avd, "location": true, "airplane": false}));
    assert!(run.diffs.is_empty(), "native and stock disagree: {:?}", run.diffs);
    let read = parity("connectivity", &json!({"device": avd}));
    assert!(read.diffs.is_empty(), "native and stock read differently: {:?}", read.diffs);
}

/// `intent` both ways (#2617): the same broadcast (typed extras, one with a quote and a
/// semicolon) and the same start answer alike but for what each ran (`command`); a service that
/// doesn't exist is the same error by either path.
#[test]
#[ignore = "needs a booted AVD (API 30+) in SIMEE_E2E_AVD"]
fn intent_native_and_stock_agree_on_android() {
    let _device = device_lock();
    let Some(avd) = std::env::var("SIMEE_E2E_AVD").ok().filter(|s| !s.is_empty()) else {
        return skipped("SIMEE_E2E_AVD", "a booted AVD");
    };
    let ping = json!({"device": avd, "kind": "broadcast", "action": "com.example.simee.PING",
        "extras": {"s": "it's; x", "n": 3, "l": 5000000000i64, "a": [1, 2], "u": {"type": "uri", "value": "content://x/1"}}});
    let mut probe = ping.clone();
    probe["backend"] = json!("native");
    match sim_api::call_method(&mut sim_api::Session::default(), "intent", &probe) {
        // Below API 34: the receivers' result is read natively, so both paths answer alike.
        Ok(_) => {
            let broadcast = parity("intent", &ping);
            assert!(broadcast.diffs.is_empty(), "native and stock disagree: {:?}", broadcast.diffs);
        }
        // From API 34 native refuses a broadcast (the system drops its result for a caller with no app).
        Err(e) => assert!(e.contains("API 34"), "{e}"),
    }
    // Settings in front first, so both starts find it there and answer alike.
    let mut session = sim_api::Session::default();
    sim_api::call_method(&mut session, "launch", &json!({"device": avd, "bundle_id": "com.android.settings"})).expect("launch");
    let start = parity("intent", &json!({"device": avd, "component": "com.android.settings/.Settings"}));
    assert!(start.diffs.is_empty(), "native and stock disagree: {:?}", start.diffs);
    for backend in ["native", "stock"] {
        let gone = json!({"device": avd, "kind": "service", "component": "com.example.nope/.Gone", "backend": backend});
        let e = sim_api::call_method(&mut session, "intent", &gone).expect_err("no such service");
        assert!(e.ends_with("Error: Not found; no service started."), "{backend}: {e}");
    }
}

/// `launch` both ways (#2439): Settings' Wi-Fi activity by component, with an extra, a flag and
/// user 0, waited into the front: the same activity by either path (the pid is each start's own).
#[test]
#[ignore = "needs a booted AVD (API 30+) in SIMEE_E2E_AVD"]
fn launch_native_and_stock_agree_on_android() {
    let _device = device_lock();
    let Some(avd) = std::env::var("SIMEE_E2E_AVD").ok().filter(|s| !s.is_empty()) else {
        return skipped("SIMEE_E2E_AVD", "a booted AVD");
    };
    let wifi = json!({"device": avd, "bundle_id": "com.android.settings", "activity": "com.android.settings.Settings$WifiSettingsActivity",
        "extras": {"simee_parity": "it's; x"}, "flags": ["FLAG_ACTIVITY_CLEAR_TOP"], "user": 0, "wait_foreground": true});
    let run = parity("launch", &wifi);
    assert!(run.diffs.is_empty(), "native and stock disagree: {:?}", run.diffs);
    assert_eq!(run.native["activity"], "com.android.settings/com.android.settings.Settings$WifiSettingsActivity", "{}", run.native);
    assert!(run.native["pid"].as_i64().is_some_and(|p| p > 0) && run.stock["pid"].as_i64().is_some_and(|p| p > 0), "{}", run.stock);
}

/// `content` both ways (#2775): a settings row written through stock with a value whose brackets
/// don't match and that holds `, name=`, then read back by each path with and without a
/// projection, as the current user and as user 0: the same rows. A `call` (the settings
/// provider's GET_system) answers the same Bundle; a write by each path leaves the same row.
#[test]
#[ignore = "needs a booted AVD (API 30+) in SIMEE_E2E_AVD"]
fn content_native_and_stock_agree_on_android() {
    let _device = device_lock();
    let Some(avd) = std::env::var("SIMEE_E2E_AVD").ok().filter(|s| !s.is_empty()) else {
        return skipped("SIMEE_E2E_AVD", "a booted AVD");
    };
    let uri = "content://settings/system";
    let key = format!("simee_parity_content_{}", std::process::id());
    let selection = format!("name='{key}'");
    let mut session = sim_api::Session::default();
    let mut call = |p: Value| sim_api::call_method(&mut session, "content", &p);
    let insert = json!({"device": avd, "action": "insert", "uri": uri, "values": {"name": key, "value": "a [draft"}, "backend": "stock"});
    call(insert).expect("insert");
    for p in [
        json!({"device": avd, "action": "query", "uri": uri, "where": selection}),
        json!({"device": avd, "action": "query", "uri": uri, "where": selection, "projection": ["name", "value"], "user": "current"}),
        json!({"device": avd, "action": "query", "uri": uri, "where": selection, "user": 0}),
        json!({"device": avd, "action": "call", "uri": "content://settings", "method": "GET_system", "arg": key}),
    ] {
        let run = parity("content", &p);
        assert!(run.diffs.is_empty(), "native and stock disagree on {p}: {:?}", run.diffs);
        if p["action"] == "query" {
            assert_eq!(run.native["count"], 1, "{}", run.native);
            assert_eq!(run.native["rows"][0]["value"], "a [draft", "{}", run.native);
        }
        eprintln!("content parity on {avd}: {p} -> {}", run.native);
    }
    // A native write reads back the same through stock (the settings provider updates a row only
    // when the values name it).
    let update = json!({"device": avd, "action": "update", "uri": uri, "values": {"name": key, "value": "b, name=x"}, "where": selection, "backend": "native"});
    call(update).expect("native update");
    let read =
        parity("content", &json!({"device": avd, "action": "query", "uri": uri, "where": selection, "projection": ["name", "value"]}));
    assert!(read.diffs.is_empty(), "{:?}", read.diffs);
    assert_eq!(read.stock["rows"][0]["value"], "b, name=x");
    call(json!({"device": avd, "action": "delete", "uri": uri, "where": selection, "backend": "native"})).expect("native delete");
    let gone = parity("content", &json!({"device": avd, "action": "query", "uri": uri, "where": selection}));
    assert_eq!((gone.native["count"].as_u64(), gone.stock["count"].as_u64()), (Some(0), Some(0)));
    for backend in ["native", "stock"] {
        let e = call(json!({"device": avd, "action": "query", "uri": "content://com.example.simee.nope/x", "backend": backend}));
        assert!(e.is_err(), "{backend}: a provider that isn't there is an error: {e:?}");
    }
}

/// `settings` both ways (#2444): a key put by stock (a value with a quote, a semicolon and spaces)
/// reads the same by each path in each table, as the current user and as user 0, and lists the
/// same; a put and a delete by each path answer alike and leave the same state.
#[test]
#[ignore = "needs a booted AVD (API 30+) in SIMEE_E2E_AVD"]
fn settings_native_and_stock_agree_on_android() {
    let _device = device_lock();
    let Some(avd) = std::env::var("SIMEE_E2E_AVD").ok().filter(|s| !s.is_empty()) else {
        return skipped("SIMEE_E2E_AVD", "a booted AVD");
    };
    let key = format!("simee_parity_settings_{}", std::process::id());
    let mut session = sim_api::Session::default();
    for ns in ["system", "secure", "global"] {
        let value = format!("it's {ns}; a b");
        let put = json!({"device": avd, "action": "put", "namespace": ns, "key": key, "value": value, "backend": "stock"});
        sim_api::call_method(&mut session, "settings", &put).expect("stock put");
        for p in [
            json!({"device": avd, "action": "get", "namespace": ns, "key": key}),
            json!({"device": avd, "action": "get", "namespace": ns, "key": key, "user": "current"}),
            json!({"device": avd, "action": "get", "namespace": ns, "key": key, "user": 0}),
        ] {
            let run = parity("settings", &p);
            assert!(run.diffs.is_empty(), "native and stock disagree on {p}: {:?}", run.diffs);
            assert_eq!(run.native["value"], value.as_str(), "{}", run.native);
        }
        // The whole table, by each path: the key is there with the same value in both, and both
        // read the same rows but for any the system changed between the two reads.
        let list = parity("settings", &json!({"device": avd, "action": "list", "namespace": ns}));
        for r in [&list.native, &list.stock] {
            assert_eq!(r["settings"][&key], value.as_str(), "{ns}: {r}");
        }
        let moved: Vec<_> = list.diffs.iter().filter(|d| !d.starts_with("/settings/") && !d.starts_with("/count:")).collect();
        assert!(moved.is_empty(), "{ns}: the lists disagree beyond row values: {:?}", list.diffs);
        assert!(list.diffs.len() <= 4, "{ns}: more rows differ than the system changes between two reads: {:?}", list.diffs);
        // A put and a delete by each path: the same answer, the same state after.
        for backend in ["native", "stock"] {
            let again = format!("{value} by {backend}");
            let put = json!({"device": avd, "action": "put", "namespace": ns, "key": key, "value": again, "backend": backend});
            let r = sim_api::call_method(&mut session, "settings", &put).expect("put");
            assert_eq!((&r["value"], &r["backend_used"]), (&json!(again), &json!(backend)), "{r}");
            let read = parity("settings", &json!({"device": avd, "action": "get", "namespace": ns, "key": key}));
            assert!(read.diffs.is_empty() && read.stock["value"] == again.as_str(), "{ns} after a {backend} put: {:?}", read.diffs);
        }
        let del = |backend: &str| {
            let p = json!({"device": avd, "action": "delete", "namespace": ns, "key": key, "backend": backend});
            sim_api::call_method(&mut sim_api::Session::default(), "settings", &p).expect("delete")
        };
        let (first, second) = (del("native"), del("stock"));
        assert_eq!((&first["deleted"], &second["deleted"]), (&json!(true), &json!(false)), "{first} / {second}");
        let gone = parity("settings", &json!({"device": avd, "action": "get", "namespace": ns, "key": key}));
        assert!(gone.diffs.is_empty() && gone.native["value"].is_null(), "{ns}: {:?} {}", gone.diffs, gone.native);
    }
    let auto =
        sim_api::call_method(&mut session, "settings", &json!({"device": avd, "action": "list", "namespace": "global"})).expect("auto");
    assert_eq!(auto["backend_used"], "native", "auto prefers native from API 30");
}

/// `screen_awake` both ways (#2463): on, read and off leave the same two settings, `svc power
/// stayon` run by one path only, and each puts back what it replaced.
#[test]
#[ignore = "needs a booted AVD (API 30+) in SIMEE_E2E_AVD"]
fn screen_awake_native_and_stock_agree_on_android() {
    let _device = device_lock();
    let Some(avd) = std::env::var("SIMEE_E2E_AVD").ok().filter(|s| !s.is_empty()) else {
        return skipped("SIMEE_E2E_AVD", "a booted AVD");
    };
    let mut session = sim_api::Session::default();
    let mut awake = |on: Option<bool>, backend: &str| {
        let r = sim_api::call_method(&mut session, "screen_awake", &json!({"device": avd, "on": on, "backend": backend}))
            .unwrap_or_else(|e| panic!("screen_awake on {on:?} with {backend}: {e}"));
        assert_eq!(r["backend_used"], backend, "{r}");
        r
    };
    let state = |r: &Value| (r["on"].clone(), r["stay_on_while_plugged_in"].clone(), r["screen_timeout_ms"].clone());
    let before = state(&awake(None, "stock"));
    assert_eq!(state(&awake(None, "native")), before, "both read the same state");
    let mut held = Vec::new();
    for (set, other) in [("native", "stock"), ("stock", "native")] {
        let on = awake(Some(true), set);
        assert_eq!(on["prior"]["screen_timeout_ms"], before.2, "{on}");
        assert_eq!(state(&awake(None, other)), state(&on), "{other} reads what {set} set");
        held.push(state(&on));
        awake(Some(false), set);
        let after = state(&awake(None, other));
        assert_eq!((&after.1, &after.2), (&before.1, &before.2), "{set} put back what it replaced");
    }
    assert_eq!(held[0], held[1], "the same stay-on plugs and timeout");
}

/// `users` and `getprop` both ways (#2474): the same users (a second one created first, so the
/// list has more than user 0, and removed after) and the same properties, all and by name.
#[test]
#[ignore = "needs a booted AVD (API 30+) in SIMEE_E2E_AVD"]
fn users_and_getprop_native_and_stock_agree_on_android() {
    let _device = device_lock();
    let Some(avd) = std::env::var("SIMEE_E2E_AVD").ok().filter(|s| !s.is_empty()) else {
        return skipped("SIMEE_E2E_AVD", "a booted AVD");
    };
    let mut session = sim_api::Session::default();
    let mut exec = |program: &str, args: &[&str]| {
        let r = sim_api::call_method(&mut session, "exec", &json!({"device": avd, "program": program, "args": args})).expect("exec");
        r["stdout"].as_str().unwrap_or_default().to_owned()
    };
    let made = exec("pm", &["create-user", &format!("simee_parity_{}", std::process::id())]);
    let id: String = made.trim().rsplit(' ').next().unwrap_or_default().chars().filter(char::is_ascii_digit).collect();
    let run = parity("users", &json!({"device": avd}));
    exec("pm", &["remove-user", &id]);
    assert!(run.diffs.is_empty(), "native and stock disagree: {:?}", run.diffs);
    assert!(run.native["count"].as_u64().is_some_and(|n| n >= 2), "{}", run.native);
    // A service's state (`init.svc.*`) can change between the two reads: an on-demand daemon such
    // as artd starts and stops on its own, and the user made above starts it (#3449).
    for p in [json!({"device": avd}), json!({"device": avd, "keys": ["ro.build.version.sdk", "ro.simee.nope"]})] {
        let props = parity("getprop", &p);
        let diffs: Vec<_> = props.diffs.iter().filter(|d| !d.starts_with("/properties/init.svc")).collect();
        assert!(diffs.is_empty(), "native and stock disagree: {diffs:?}");
    }
}

/// `ime` both ways (#2770): the enabled and installed lists, the default and `current` read the
/// same by each path, as the current user and as user 0; then one change by each path, enabling,
/// setting and disabling another installed method, leaves the same state, and the default is put
/// back. An unknown id is an error on both.
#[test]
#[ignore = "needs a booted AVD (API 30+) in SIMEE_E2E_AVD"]
fn ime_native_and_stock_agree_on_android() {
    let _device = device_lock();
    let Some(avd) = std::env::var("SIMEE_E2E_AVD").ok().filter(|s| !s.is_empty()) else {
        return skipped("SIMEE_E2E_AVD", "a booted AVD");
    };
    let mut session = sim_api::Session::default();
    let mut call = |p: Value| sim_api::call_method(&mut session, "ime", &p);
    let listed = call(json!({"device": avd, "action": "list", "backend": "stock"})).expect("list");
    let was = listed["current"].as_str().expect("a default method").to_owned();
    for p in [
        json!({"device": avd}),
        json!({"device": avd, "action": "current"}),
        json!({"device": avd, "action": "list", "user": "current"}),
        json!({"device": avd, "action": "list", "user": 0}),
    ] {
        let run = parity("ime", &p);
        assert!(run.diffs.is_empty(), "native and stock disagree on {p}: {:?}\nnative {}\nstock {}", run.diffs, run.native, run.stock);
        eprintln!("ime parity on {avd}: {p} -> {}", run.native);
    }
    // One change by each path, both ways round, from the same state.
    let other = listed["installed"].as_array().and_then(|i| i.iter().filter_map(|m| m.as_str()).find(|m| *m != was)).map(str::to_owned);
    if let Some(other) = other {
        let was_enabled = listed["enabled"].as_array().is_some_and(|e| e.iter().any(|m| m == other.as_str()));
        for backend in ["native", "stock"] {
            let mut states = Vec::new();
            for (action, id) in [("enable", &other), ("set", &other), ("set", &was)] {
                let r = call(json!({"device": avd, "action": action, "id": id, "backend": backend}))
                    .unwrap_or_else(|e| panic!("{backend} {action}: {e}"));
                states.push((r["current"].clone(), r["enabled"].clone(), r["previous"].clone()));
            }
            if !was_enabled {
                call(json!({"device": avd, "action": "disable", "id": other, "backend": backend})).expect("disable");
            }
            assert_eq!(states[0].0, json!(was), "{backend}: enabling doesn't move the default");
            assert_eq!((&states[1].0, &states[1].2), (&json!(other), &json!(was)), "{backend}: set reports the default before it");
            assert_eq!(states[2].0, json!(was), "{backend}: put back");
            let after = parity("ime", &json!({"device": avd}));
            assert!(after.diffs.is_empty(), "{:?}", after.diffs);
            assert_eq!(after.native["enabled"], listed["enabled"], "{backend}: the enabled set is as it was");
        }
    }
    for backend in ["native", "stock"] {
        let e = call(json!({"device": avd, "action": "set", "id": "no.such/.Ime", "backend": backend}));
        assert!(e.is_err(), "{backend}: an unknown method is refused: {e:?}");
    }
    assert_eq!(call(json!({"device": avd})).expect("auto")["backend_used"], "native", "auto prefers native from API 30");
}

/// `app_ops` and `notification_policy` both ways (#2472) on one installed app
/// (`SIMEE_E2E_APPOPS_APP`, else Chrome): one op and the do-not-disturb, listener and posting
/// state read the same by each path; one change by each path, both ways round, from the same state,
/// leaves the same state, which is then put back. An unknown op is an error on both.
#[test]
#[ignore = "needs a booted AVD (API 30+) in SIMEE_E2E_AVD"]
fn app_ops_and_notification_policy_native_and_stock_agree_on_android() {
    let _device = device_lock();
    let Some(avd) = std::env::var("SIMEE_E2E_AVD").ok().filter(|s| !s.is_empty()) else {
        return skipped("SIMEE_E2E_AVD", "a booted AVD");
    };
    let app = std::env::var("SIMEE_E2E_APPOPS_APP").unwrap_or_else(|_| "com.android.chrome".into());
    let op = json!({"device": avd, "bundle_id": app, "op": "PICTURE_IN_PICTURE"});
    let policy = json!({"device": avd, "bundle_id": app});
    for p in [&op, &json!({"device": avd}), &policy] {
        let method = if p.get("op").is_some() { "app_ops" } else { "notification_policy" };
        let run = parity(method, p);
        assert!(run.diffs.is_empty(), "{method} {p}: {:?}\nnative {}\nstock {}", run.diffs, run.native, run.stock);
        eprintln!("{method} parity on {avd}: {p} -> {}", run.native);
    }
    let mut session = sim_api::Session::default();
    let mut call = |method: &str, p: &Value, extra: Value| {
        let mut p = p.clone();
        for (k, v) in extra.as_object().expect("object") {
            p[k] = v.clone();
        }
        sim_api::call_method(&mut session, method, &p)
    };
    let was = call("app_ops", &op, json!({"backend": "stock"})).expect("read")["mode"].as_str().expect("mode").to_owned();
    let to = if was == "ignore" { "allow" } else { "ignore" };
    for backend in ["native", "stock"] {
        let set = call("app_ops", &op, json!({"mode": to, "backend": backend})).unwrap_or_else(|e| panic!("{backend} set: {e}"));
        assert_eq!(
            (set["mode"].as_str(), set["previous_mode"].as_str(), set["changed"].as_bool()),
            (Some(to), Some(was.as_str()), Some(true))
        );
        let after = parity("app_ops", &op);
        assert!(after.diffs.is_empty() && after.native["mode"] == to, "{backend}: {:?} {}", after.diffs, after.native);
        call("app_ops", &op, json!({"mode": was, "backend": backend})).expect("put back");
        let e = call("app_ops", &op, json!({"op": "NO_SUCH_OP", "mode": "allow", "backend": backend})).expect_err("unknown op");
        assert!(e.contains("NO_SUCH_OP"), "{backend}: {e}");
    }
    // Posting turned off and back on by each path (API 33+: the runtime permission), read alike after each.
    let enabled = call("notification_policy", &policy, json!({"backend": "stock"})).expect("read")["notifications_enabled"].as_bool();
    if let Some(was) = enabled {
        for backend in ["native", "stock"] {
            let flipped = match call("notification_policy", &policy, json!({"enabled": !was, "backend": backend})) {
                Ok(flipped) => flipped,
                // Below API 33 the POST_NOTIFICATION op doesn't hold; both paths say so.
                Err(e) if e.contains("which Android has from API 33") => continue,
                Err(e) => panic!("{backend} flip: {e}"),
            };
            assert_eq!(flipped["notifications_enabled"], !was, "{backend}: {flipped}");
            let after = parity("notification_policy", &policy);
            assert!(after.diffs.is_empty(), "{backend}: {:?}", after.diffs);
            call("notification_policy", &policy, json!({"enabled": was, "backend": backend})).expect("put back");
        }
    }
    // Do-not-disturb access taken away or given by each path, read alike by both after, and put
    // back: read from `dumpsys notification`'s condition providers, which hold the grant on API 36
    // as on API 30 (#2932).
    let dnd_app = std::env::var("SIMEE_E2E_DND_APP").unwrap_or_else(|_| "com.google.android.dialer".into());
    let dnd = json!({"device": avd, "bundle_id": dnd_app});
    let has = |v: &Value| v["dnd_access"].as_array().is_some_and(|d| d.iter().any(|p| p == dnd_app.as_str()));
    let start = parity("notification_policy", &dnd);
    assert!(start.diffs.is_empty(), "{:?}", start.diffs);
    let had = has(&start.native);
    for backend in ["native", "stock"] {
        for on in [!had, had] {
            let set = call("notification_policy", &dnd, json!({"dnd_access": on, "backend": backend}))
                .unwrap_or_else(|e| panic!("{backend} dnd_access {on}: {e}"));
            assert_eq!(has(&set), on, "{backend}: {set}");
            let after = parity("notification_policy", &dnd);
            assert!(after.diffs.is_empty() && has(&after.native) == on, "{backend} dnd_access {on}: {:?} {}", after.diffs, after.native);
        }
    }
    let back = parity("notification_policy", &policy);
    assert!(back.diffs.is_empty(), "{:?}", back.diffs);
    assert_eq!(call("app_ops", &op, json!({})).expect("auto")["backend_used"], "native", "auto prefers native from API 30");
}

/// `notification_post` by each path and `notifications` read alike by both after each (#2471): a post
/// replaced under its tag at once, then a channel, its importance and buttons by the agent. The posts
/// are cleared.
#[test]
#[ignore = "needs a booted AVD (API 30+) in SIMEE_E2E_AVD"]
fn notification_post_native_and_stock_agree_on_android() {
    let _device = device_lock();
    let Some(avd) = std::env::var("SIMEE_E2E_AVD").ok().filter(|s| !s.is_empty()) else {
        return skipped("SIMEE_E2E_AVD", "a booted AVD");
    };
    let mut session = sim_api::Session::default();
    let mut call = |method: &str, mut p: Value| {
        p["device"] = json!(avd);
        sim_api::call_method(&mut session, method, &p)
    };
    let shell = json!({"device": avd, "bundle_id": "com.android.shell"});
    for backend in ["native", "stock"] {
        for text in ["one", "two", "three"] {
            let out = call("notification_post", json!({"text": text, "title": "Parity", "tag": "parity", "backend": backend}))
                .unwrap_or_else(|e| panic!("{backend} {text}: {e}"));
            assert_eq!((&out["notification"]["text"], &out["notification"]["channel"]), (&json!(text), &json!("shell_cmd")), "{out}");
        }
        let run = parity("notifications", &shell);
        assert!(run.diffs.is_empty(), "after {backend}: {:?}\nnative {}\nstock {}", run.diffs, run.native, run.stock);
    }
    let look = json!({"text": "Lunch?", "tag": "parity", "channel": "simee_parity", "importance": "high",
        "actions": [{"label": "Reply", "intent": {"action": "dev.simee.parity.REPLY", "kind": "broadcast"}},
            {"label": "Open", "intent": {"data": "https://example.com"}}]});
    let out = call("notification_post", look.clone()).expect("auto");
    let n = &out["notification"];
    assert_eq!((&out["backend_used"], &n["channel"], &n["importance"]), (&json!("native"), &json!("simee_parity"), &json!(4)), "{out}");
    assert_eq!(n["actions"], json!(["Reply", "Open"]), "{out}");
    let run = parity("notifications", &shell);
    assert!(run.diffs.is_empty(), "{:?}\nnative {}\nstock {}", run.diffs, run.native, run.stock);
    let mut stock = look;
    stock["backend"] = json!("stock");
    assert!(call("notification_post", stock).expect_err("no option for them").contains("has no option for a channel"));
    call("notification", json!({"action": "clear_all", "bundle_id": "com.android.shell"})).expect("cleared");
}

/// `app_links get` both ways (#2617): `DomainVerificationManager` and `pm get-app-links` read the
/// same report for a package with verified domains (`SIMEE_E2E_LINKS_APP`, else Google Messages,
/// which Google images carry), with and without a user's selections.
#[test]
#[ignore = "needs a booted AVD (API 33+) in SIMEE_E2E_AVD"]
fn app_links_native_and_stock_agree_on_android() {
    let _device = device_lock();
    let Some(avd) = std::env::var("SIMEE_E2E_AVD").ok().filter(|s| !s.is_empty()) else {
        return skipped("SIMEE_E2E_AVD", "a booted AVD");
    };
    let app = std::env::var("SIMEE_E2E_LINKS_APP").ok().filter(|s| !s.is_empty()).unwrap_or("com.google.android.apps.messaging".into());
    for p in
        [json!({"device": avd, "bundle_id": app, "action": "get"}), json!({"device": avd, "bundle_id": app, "action": "get", "user": 0})]
    {
        let run = parity("app_links", &p);
        assert!(run.diffs.is_empty(), "native and stock disagree on {p}: {:?}", run.diffs);
        assert!(run.native["links"]["domains"].as_array().is_some_and(|d| !d.is_empty()), "{app} declares app links: {}", run.native);
    }
}

/// `foreground` both ways on a booted simulator: the same front app, pid, lock and screen state
/// (the orientation and the App Switcher have no stock source and are left out).
#[test]
#[ignore = "needs a booted simulator in SIMEE_E2E_UDID"]
fn foreground_native_and_stock_agree_on_ios() {
    let _device = device_lock();
    let Some(udid) = std::env::var("SIMEE_E2E_UDID").ok().filter(|s| !s.is_empty()) else {
        return skipped("SIMEE_E2E_UDID", "a booted simulator");
    };
    let run = parity("foreground", &json!({"device": udid}));
    eprintln!("foreground parity on {udid}: native {} stock {}", run.native, run.stock);
    assert!(run.diffs.is_empty(), "native and stock disagree: {:?}", run.diffs);
    assert!(run.stock["bundle_id"].is_string(), "stock names the front app: {}", run.stock);
}

/// `foreground` both ways on a booted AVD (#2447): with Settings launched, the same resumed
/// activity, pid, task, user, lock, screen and rotation from simee's own adb client and from the
/// `adb` binary (both run one shell of dumpsys, so nothing is left out).
#[test]
#[ignore = "needs a booted AVD in SIMEE_E2E_AVD"]
fn foreground_native_and_stock_agree_on_android() {
    let _device = device_lock();
    let Some(avd) = std::env::var("SIMEE_E2E_AVD").ok().filter(|s| !s.is_empty()) else {
        return skipped("SIMEE_E2E_AVD", "a booted AVD");
    };
    sim_api::call_method(&mut sim_api::Session::default(), "launch", &json!({"device": avd, "bundle_id": "com.android.settings"}))
        .expect("launch Settings");
    let run = parity("foreground", &json!({"device": avd}));
    eprintln!("foreground parity on {avd}: native {} stock {}", run.native, run.stock);
    assert!(run.diffs.is_empty(), "native and stock disagree: {:?}", run.diffs);
    assert_eq!(run.native["bundle_id"], "com.android.settings", "{}", run.native);
    assert!(run.native["pid"].as_i64().is_some_and(|p| p > 0) && run.native["task_id"].is_i64(), "{}", run.native);
}

/// `tasks` both ways (#2483): Settings opened, the guest agent's dump of the activity service and
/// `adb shell dumpsys activity activities` give the same task list, Settings resumed in it.
#[test]
#[ignore = "needs a booted AVD in SIMEE_E2E_AVD"]
fn tasks_native_and_stock_agree_on_android() {
    let _device = device_lock();
    let Some(avd) = std::env::var("SIMEE_E2E_AVD").ok().filter(|s| !s.is_empty()) else {
        return skipped("SIMEE_E2E_AVD", "a booted AVD");
    };
    let mut session = sim_api::Session::default();
    sim_api::call_method(&mut session, "launch", &json!({"device": avd, "bundle_id": "com.android.settings", "wait_foreground": true}))
        .expect("launch Settings");
    let run = parity("tasks", &json!({"device": avd}));
    eprintln!("tasks parity on {avd}: {} tasks, resumed {}", run.native["count"], run.native["resumed_task"]);
    assert!(run.diffs.is_empty(), "native and stock disagree: {:?}", run.diffs);
    let resumed = run.native["tasks"].as_array().expect("tasks").iter().find(|t| t["resumed"] == true).cloned();
    assert_eq!(resumed.as_ref().map(|t| &t["package"]), Some(&json!("com.android.settings")), "{}", run.native);
    close_settings(&mut session, &avd);
}

/// `wake_and_unlock` both ways from a locked, asleep screen (#2450): `KEYCODE_SLEEP` locks the
/// AVD before each run, each path wakes and dismisses its swipe lock, and the two results agree
/// (the same steps, and the same launcher in front after). A third, already unlocked, does nothing.
#[test]
#[ignore = "needs a booted AVD with no secure lock in SIMEE_E2E_AVD"]
fn wake_and_unlock_native_and_stock_agree_on_android() {
    let _device = device_lock();
    let Some(avd) = std::env::var("SIMEE_E2E_AVD").ok().filter(|s| !s.is_empty()) else {
        return skipped("SIMEE_E2E_AVD", "a booted AVD");
    };
    let mut session = sim_api::Session::default();
    // A fresh AVD has its lock screen disabled, so SLEEP would not lock it: enable it for the test
    // and put the setting back after (#2946).
    let was_disabled = lock_screen_disabled(&mut session, &avd);
    set_lock_screen_disabled(&mut session, &avd, false);
    let _restore = RestoreLockScreen { avd: avd.clone(), disabled: was_disabled };
    let mut locked_run = |backend: &str| {
        sim_api::call_method(&mut session, "key", &json!({"device": avd, "android_keycode": "SLEEP", "backend": "stock"})).expect("sleep");
        std::thread::sleep(std::time::Duration::from_secs(2));
        let r = sim_api::call_method(&mut session, "wake_and_unlock", &json!({"device": avd, "backend": backend}))
            .unwrap_or_else(|e| panic!("{backend}: {e}"));
        assert_eq!(r["backend_used"], backend, "{r}");
        assert_eq!(r["unlocked"], true, "{r}");
        assert_eq!(r["was_locked"], true, "{r}");
        r
    };
    let (native, stock) = (locked_run("native"), locked_run("stock"));
    let diffs = sim_core::backend::parity_diff(&native, &stock, sim_api::backend::parity_ignored("wake_and_unlock"));
    assert!(diffs.is_empty(), "native and stock disagree: {diffs:?}\nnative {native}\nstock {stock}");
    let again = sim_api::call_method(&mut session, "wake_and_unlock", &json!({"device": avd})).expect("again");
    assert_eq!(again["steps"], json!([]), "an unlocked device is left alone: {again}");
}

/// Puts the lock-screen setting back when dropped, so a failed test leaves it as it found it.
struct RestoreLockScreen {
    avd: String,
    disabled: bool,
}

impl Drop for RestoreLockScreen {
    fn drop(&mut self) {
        set_lock_screen_disabled(&mut sim_api::Session::default(), &self.avd, self.disabled);
    }
}

/// `screen_lock` both ways (#2473): each path sets a PIN, the guest accepts it (`locksettings
/// verify`), and each clears it with `old`; the two results agree. The guard leaves the AVD with no
/// lock credential even when the test fails part way.
#[test]
#[ignore = "needs a booted AVD with no secure lock in SIMEE_E2E_AVD"]
fn screen_lock_native_and_stock_agree_on_android() {
    const PIN: &str = "4821";
    let _device = device_lock();
    let Some(avd) = std::env::var("SIMEE_E2E_AVD").ok().filter(|s| !s.is_empty()) else {
        panic!("set SIMEE_E2E_AVD to a booted AVD");
    };
    let mut session = sim_api::Session::default();
    let _clear = ClearLockCredential { avd: avd.clone(), pin: PIN };
    let mut round = |backend: &str| {
        let call = |session: &mut sim_api::Session, extra: Value| {
            let mut p = json!({"device": avd, "backend": backend});
            p.as_object_mut().expect("object").extend(extra.as_object().expect("object").clone());
            sim_api::call_method(session, "screen_lock", &p).unwrap_or_else(|e| panic!("screen_lock with backend {backend}: {e}"))
        };
        let set = call(&mut session, json!({"pin": PIN}));
        assert_eq!(set["backend_used"], backend, "{set}");
        assert_eq!(set["lock"], "pin", "{set}");
        let verified = locksettings(&mut session, &avd, &["verify", "--old", PIN]);
        assert!(verified.to_lowercase().contains("verified successfully"), "{backend}: the PIN reads back: {verified}");
        let cleared = call(&mut session, json!({"none": true, "old": PIN}));
        assert_eq!(cleared["backend_used"], backend, "{cleared}");
        assert_eq!(cleared["lock"], "none", "{cleared}");
        (set, cleared)
    };
    let (native, stock) = (round("native"), round("stock"));
    for (name, n, s) in [("set", &native.0, &stock.0), ("clear", &native.1, &stock.1)] {
        let diffs = sim_core::backend::parity_diff(n, s, sim_api::backend::parity_ignored("screen_lock"));
        assert!(diffs.is_empty(), "{name}: native and stock disagree: {diffs:?}\nnative {n}\nstock {s}");
    }
    eprintln!("screen_lock parity on {avd}: native {} / {}, stock {} / {}", native.0, native.1, stock.0, stock.1);
}

/// Clears the lock credential when dropped (with the test's PIN as `old`, then with none), so a
/// failed test leaves the AVD with no secure lock.
struct ClearLockCredential {
    avd: String,
    pin: &'static str,
}

impl Drop for ClearLockCredential {
    fn drop(&mut self) {
        let mut session = sim_api::Session::default();
        locksettings(&mut session, &self.avd, &["clear", "--old", self.pin]);
        locksettings(&mut session, &self.avd, &["clear"]);
    }
}

/// `locksettings <args>` in the guest; its output.
fn locksettings(session: &mut sim_api::Session, avd: &str, args: &[&str]) -> String {
    let r = sim_api::call_method(session, "exec", &json!({"device": avd, "program": "locksettings", "args": args})).expect("locksettings");
    r["stdout"].as_str().unwrap_or_default().trim().to_string()
}

/// Whether the AVD's lock screen is disabled (`locksettings get-disabled`).
fn lock_screen_disabled(session: &mut sim_api::Session, avd: &str) -> bool {
    locksettings(session, avd, &["get-disabled"]) == "true"
}

fn set_lock_screen_disabled(session: &mut sim_api::Session, avd: &str, disabled: bool) {
    locksettings(session, avd, &["set-disabled", if disabled { "true" } else { "false" }]);
}

/// The clipboard in process and through `simctl` (#2535).
#[test]
#[ignore = "needs a booted simulator in SIMEE_E2E_UDID"]
fn clipboard_native_and_stock_agree_on_ios() {
    let _device = device_lock();
    let Some(udid) = std::env::var("SIMEE_E2E_UDID").ok().filter(|s| !s.is_empty()) else {
        return skipped("SIMEE_E2E_UDID", "a booted simulator");
    };
    let mut session = sim_api::Session::default();
    let mut set = |backend: &str, text: &str| {
        let p = json!({"device": udid, "text": text, "backend": backend});
        sim_api::call_method(&mut session, "clipboard_set", &p).unwrap_or_else(|e| panic!("{backend}: {e}"));
    };
    // What either path sets, both read (#2535).
    let long = "\u{e9}\u{2713}\n".repeat(100_000);
    for backend in ["native", "stock"] {
        for text in ["h\u{e9}llo \u{2713}\nline 2", "", long.as_str()] {
            set(backend, text);
            let run = parity("clipboard_get", &json!({"device": udid}));
            assert!(run.diffs.is_empty() && run.native["text"] == text, "set by {backend}: the two reads disagree");
        }
    }
    // A read right behind a write is answered: `clipboard_set` reads back what it set.
    for i in 0..100 {
        set("native", &format!("n{i}"));
    }
    assert_eq!(parity("clipboard_get", &json!({"device": udid})).native["text"], "n99");
}

/// `appearance` and `content_size` set by each path and read by both, and `location` and `push`
/// answering alike (#2451). The mode and size are put back.
#[test]
#[ignore = "needs a booted simulator in SIMEE_E2E_UDID"]
fn settings_native_and_stock_agree_on_ios() {
    let _device = device_lock();
    let Some(udid) = std::env::var("SIMEE_E2E_UDID").ok().filter(|s| !s.is_empty()) else {
        return skipped("SIMEE_E2E_UDID", "a booted simulator");
    };
    let mut session = sim_api::Session::default();
    let mut call = |method: &str, mut p: Value| {
        p["device"] = json!(udid);
        sim_api::call_method(&mut session, method, &p)
    };
    let mode = call("appearance", json!({})).expect("mode")["mode"].clone();
    let size = call("content_size", json!({})).expect("size")["size"].clone();
    for backend in ["native", "stock"] {
        for (method, key, values) in
            [("appearance", "mode", &["dark", "light"][..]), ("content_size", "size", sim_core::debug::CONTENT_SIZES)]
        {
            for value in values {
                call(method, json!({key: value, "backend": backend})).unwrap_or_else(|e| panic!("{backend} {method} {value}: {e}"));
                let run = parity(method, &json!({"device": udid}));
                assert!(run.diffs.is_empty() && run.native[key] == *value, "{value} set by {backend}: {} / {}", run.native, run.stock);
            }
        }
        assert_eq!(call("location", json!({"latitude": -33.8568, "longitude": 151.2153, "backend": backend})), Ok(Value::Null));
        assert_eq!(call("location", json!({"clear": true, "backend": backend})), Ok(Value::Null));
    }
    // An app that isn't there is refused in the same words by both.
    let refused = |backend: &str| json!({"bundle_id": "dev.simee.none", "payload": {"aps": {"alert": "hi"}}, "backend": backend});
    let (native, stock) = (call("push", refused("native")), call("push", refused("stock")));
    assert!(native.is_err() && native == stock, "{native:?} / {stock:?}");
    // `notification_post` is the same push (#2471): the same refusal, and to an app that takes one it says what it was.
    let post = |app: &str, backend: &str| json!({"bundle_id": app, "title": "simee", "text": "hi", "backend": backend});
    for backend in ["native", "stock"] {
        assert_eq!(call("notification_post", post("dev.simee.none", backend)), native, "{backend}");
        let sent = call("notification_post", post("com.apple.Preferences", backend)).unwrap_or_else(|e| panic!("{backend}: {e}"));
        assert_eq!((&sent["via"], &sent["backend_used"]), (&json!("push"), &json!(backend)), "{sent}");
    }
    call("content_size", json!({"size": size})).expect("size put back");
    call("appearance", json!({"mode": mode})).expect("mode put back");
}

/// `status_bar` set by each path and read by both, a half given alone kept over what is held,
/// `clear_status_bar`, and `open_url` answering alike (#2451). The overrides in place go.
#[test]
#[ignore = "needs a booted simulator in SIMEE_E2E_UDID"]
fn status_bar_native_and_stock_agree_on_ios() {
    let _device = device_lock();
    let Some(udid) = std::env::var("SIMEE_E2E_UDID").ok().filter(|s| !s.is_empty()) else {
        return skipped("SIMEE_E2E_UDID", "a booted simulator");
    };
    let mut session = sim_api::Session::default();
    let mut call = |method: &str, backend: &str, mut p: Value| {
        p["device"] = json!(udid);
        if !backend.is_empty() {
            p["backend"] = json!(backend);
        }
        sim_api::call_method(&mut session, method, &p).unwrap_or_else(|e| panic!("{method} {backend}: {e}"))
    };
    let read = || {
        let run = parity("status_bar", &json!({"device": udid, "read": true}));
        assert!(run.diffs.is_empty(), "native and stock disagree: {} / {}", run.native, run.stock);
        run.native["overrides"].clone()
    };
    let all = json!({
        "time": "9:41", "data_network": "5g-uwb", "wifi_mode": "searching", "wifi_bars": 2, "cellular_mode": "not-supported",
        "cellular_bars": 3, "operator": "A, B: c", "battery_state": "discharging", "battery_level": 55
    });
    for backend in ["native", "stock"] {
        call("clear_status_bar", backend, json!({}));
        assert_eq!(read(), json!({}), "{backend} clears");
        call("status_bar", backend, all.clone());
        assert_eq!(read(), all, "{backend} sets");
        call("status_bar", backend, json!({"wifi_bars": 1, "battery_state": "charged"}));
        let mut next = all.clone();
        (next["wifi_bars"], next["battery_state"]) = (json!(1), json!("charged"));
        assert_eq!(read(), next, "{backend} keeps the half not given");
    }
    call("clear_status_bar", "native", json!({}));
    let opened = ["native", "stock"].map(|backend| {
        let mut r = call("open_url", backend, json!({"url": "calshow:0"}));
        assert_eq!(r["backend_used"], backend);
        r["backend_used"].take();
        r
    });
    assert_eq!(opened[0], opened[1]);
    call("terminate", "", json!({"bundle_id": "com.apple.mobilecal"}));
}

/// `launch`, `terminate`, `uninstall` and `install` answer alike by both paths (#2451): a running Settings
/// stopped, one not running already so, an app that isn't there already uninstalled, a system app
/// kept, and a bundle that doesn't exist refused.
#[test]
#[ignore = "needs a booted simulator in SIMEE_E2E_UDID"]
fn app_calls_native_and_stock_agree_on_ios() {
    let _device = device_lock();
    let Some(udid) = std::env::var("SIMEE_E2E_UDID").ok().filter(|s| !s.is_empty()) else {
        return skipped("SIMEE_E2E_UDID", "a booted simulator");
    };
    const SETTINGS: &str = "com.apple.Preferences";
    let mut session = sim_api::Session::default();
    let mut answers = ["native", "stock"].map(|backend| {
        let mut call = |method: &str, mut p: Value| {
            p["device"] = json!(udid);
            sim_api::call_method(&mut session, method, &p)
        };
        let launched = call("launch", json!({"bundle_id": SETTINGS, "backend": backend})).expect("launch");
        assert!(launched["pid"].as_i64().is_some_and(|pid| pid > 0) && launched["backend_used"] == backend, "{launched}");
        assert!(call("launch", json!({"bundle_id": "dev.simee.none", "backend": backend})).is_err(), "{backend} launches no missing app");
        let stopped = call("terminate", json!({"bundle_id": SETTINGS, "backend": backend}));
        assert_eq!(stopped, Ok(Value::Null), "{backend} stops a running app");
        let again = call("terminate", json!({"bundle_id": SETTINGS, "backend": backend})).expect("again");
        let gone = call("uninstall", json!({"bundle_id": "dev.simee.none", "backend": backend})).expect("gone");
        assert_eq!((&again["already"], &gone["already"]), (&json!(true), &json!(true)), "{backend}: {again} {gone}");
        for (method, p) in [("uninstall", json!({"bundle_id": SETTINGS})), ("install", json!({"path": "/nowhere/None.app"}))] {
            let mut p = p.clone();
            p["backend"] = json!(backend);
            assert!(call(method, p).is_err(), "{backend} {method}");
        }
        [again, gone]
    });
    for answer in answers.iter_mut().flatten() {
        answer["backend_used"].take();
    }
    assert_eq!(answers[0], answers[1]);
}

/// `shutdown`, `erase` and `delete` by both paths (#2451), each on a simulator this makes and
/// deletes: the same answers and the same state after each, and the same refusals of a booted one.
#[test]
#[ignore = "makes and boots two simulators: set SIMEE_E2E_IOS_TYPE to a device type, such as iPhone 17"]
fn lifecycle_native_and_stock_agree_on_ios() {
    let _device = device_lock();
    let Some(device_type) = std::env::var("SIMEE_E2E_IOS_TYPE").ok().filter(|s| !s.is_empty()) else {
        return skipped("SIMEE_E2E_IOS_TYPE", "a device type");
    };
    fn call(method: &str, p: &Value) -> Result<Value, String> {
        sim_api::call_method(&mut sim_api::Session::default(), method, p)
    }
    /// Deletes the simulator however the test ends.
    struct Made(String);
    impl Drop for Made {
        fn drop(&mut self) {
            let _ = call("shutdown", &json!({"device": self.0}));
            let _ = call("delete", &json!({"device": self.0}));
        }
    }
    let answers = ["native", "stock"].map(|backend| {
        let name = format!("simee-parity-{backend}-{}", std::process::id());
        let made =
            call("create", &json!({"platform": "ios", "name": name, "device_type": device_type, "backend": backend})).expect("create");
        assert_eq!((&made["backend_used"], &made["name"]), (&json!(backend), &json!(name)), "{made}");
        let made = Made(made["udid"].as_str().expect("udid").to_owned());
        let on = json!({"device": made.0, "backend": backend});
        let state = || {
            let all = call("devices", &json!({"platform": "ios"})).expect("devices");
            let found = all.as_array().expect("array").iter().find(|d| d["udid"] == made.0.as_str()).map(|d| d["state"].clone());
            found.unwrap_or(Value::Null)
        };
        // A copy of the new simulator: itself, relocated, and shut down.
        let copy = call("clone", &json!({"device": made.0, "name": format!("{name}-copy"), "backend": backend})).expect("clone");
        let copied = Made(copy["udid"].as_str().expect("udid").to_owned());
        assert_ne!(copied.0, made.0);
        assert_eq!((&copy["backend_used"], copy["relocated"].is_object()), (&json!(backend), true), "{copy}");
        let copy = [&copy["state"], &copy["runtime_id"], &copy["device_type_id"]].map(Clone::clone);
        drop(copied);
        // Another copy, moved to a set of its own and back: a new UDID each time, and nothing left behind.
        let sets = std::env::temp_dir().join(format!("{name}-set"));
        let away = call("clone", &json!({"device": made.0, "name": format!("{name}-away"), "backend": backend})).expect("clone");
        let mut at = Made(away["udid"].as_str().expect("udid").to_owned());
        let home = std::path::PathBuf::from(std::env::var("HOME").expect("HOME")).join("Library/Developer/CoreSimulator/Devices");
        for (from, to) in [("", &sets), (sets.to_str().expect("text"), &home)] {
            let mut p = json!({"device": at.0, "to": to, "set": from, "backend": backend});
            let plan = call("relocate", &p).expect("plan");
            assert_eq!((&plan["executed"], &plan["blocked"]), (&json!(false), &Value::Null), "{plan}");
            (p["dry_run"], p["plan_token"]) = (json!(false), plan["plan_token"].clone());
            let moved = call("relocate", &p).unwrap_or_else(|e| panic!("{backend} relocate: {e}"));
            assert_eq!((&moved["backend_used"], &moved["previous_udid"]), (&json!(backend), &json!(at.0)), "{moved}");
            assert!(call("devices", &json!({"platform": "ios", "set": from})).expect("devices").to_string().find(&at.0).is_none());
            at.0 = moved["udid"].as_str().expect("udid").to_owned();
        }
        drop(at);
        std::fs::remove_dir_all(&sets).expect("the set made for the test");
        // Either path boots launchd with the environment asked for, and answers the same when the simulator already runs.
        let boot =
            json!({"device": made.0, "backend": backend, "env": {"SIMEE_PARITY": "booted here"}, "profile": "slim", "timeout_s": 240});
        let booted = call("boot", &boot).expect("boot");
        assert_eq!((&booted["backend_used"], &booted["was_booted"]), (&json!(backend), &json!(false)), "{booted}");
        assert_eq!(booted["profile"]["failed"], json!([]), "{booted}");
        // `launchctl getenv` in the device sees only what `setenv` added, not what launchd booted with.
        let getenv = std::process::Command::new("xcrun").args(["simctl", "getenv", &made.0, "SIMEE_PARITY"]).output().expect("simctl");
        assert_eq!(String::from_utf8_lossy(&getenv.stdout).trim(), "booted here", "{backend}: {getenv:?}");
        assert_eq!(call("boot", &boot).expect("boot again")["was_booted"], true);
        let disabled = booted["profile"]["disabled"].clone();
        let refused = ["erase", "delete"].map(|m| call(m, &on).is_err());
        let mut out = vec![json!(refused), json!(copy), disabled, state()];
        for method in ["shutdown", "shutdown", "erase", "delete"] {
            let mut answer = call(method, &on).unwrap_or_else(|e| panic!("{backend} {method}: {e}"));
            if let Some(o) = answer.as_object_mut() {
                assert_eq!(o.remove("backend_used"), Some(json!(backend)), "{method}");
            }
            out.extend([answer, state()]);
        }
        out
    });
    eprintln!("lifecycle parity: {:?}", answers[0]);
    assert_eq!(answers[0], answers[1]);
    assert_eq!(answers[0][0], json!([true, true]), "a booted simulator is neither erased nor deleted");
    assert_eq!(answers[0].last(), Some(&Value::Null), "deleted");
}

/// `wake_and_unlock` on a simulator (#2450): the lock button locks it, and the native path (Home,
/// a swipe up from the bottom edge) unlocks it; stock has no path, and a PIN is refused.
#[test]
#[ignore = "needs a booted simulator in SIMEE_E2E_UDID"]
fn wake_and_unlock_unlocks_a_simulator() {
    let _device = device_lock();
    let Some(udid) = std::env::var("SIMEE_E2E_UDID").ok().filter(|s| !s.is_empty()) else {
        return skipped("SIMEE_E2E_UDID", "a booted simulator");
    };
    let mut session = sim_api::Session::default();
    sim_api::call_method(&mut session, "button", &json!({"device": udid, "button": "lock"})).expect("lock");
    std::thread::sleep(std::time::Duration::from_secs(4));
    let r = sim_api::call_method(&mut session, "wake_and_unlock", &json!({"device": udid})).expect("unlock");
    eprintln!("wake_and_unlock on {udid}: {r}");
    assert_eq!((r["unlocked"].clone(), r["was_locked"].clone(), r["backend_used"].clone()), (json!(true), json!(true), json!("native")));
    assert_eq!(r["state"]["keyguard_showing"], false, "{r}");
    let stock = sim_api::call_method(&mut session, "wake_and_unlock", &json!({"device": udid, "backend": "stock"}));
    assert!(stock.is_err(), "iOS has no stock path: {stock:?}");
    assert!(sim_api::call_method(&mut session, "wake_and_unlock", &json!({"device": udid, "pin": "1234"})).is_err());
}

/// `keyboard` and `ime_action` both ways (#2436) on Google Messaging's new conversation, which a
/// Google APIs image opens with its recipient field focused and Gboard up: the same `shown` and
/// `return_key` (dumpsys names no window or label), the same refusal of an action the field's key
/// isn't, and each path's hide read back by the other. `type` is compared where native can tell:
/// a Compose field gives accessibility no `inputType`, so native's is null there. Gboard must show
/// its full keyboard: after a key from a keyboard device (`simee type` and `adb shell input`
/// inject them) it shows a toolbar with no action key exposed, and native's `return_key` is null
/// until Gboard's state is cleared (`pm clear com.google.android.inputmethod.latin`); the test
/// does that itself first, so it doesn't depend on test order.
#[test]
#[ignore = "needs a booted Google APIs AVD (API 30+) in SIMEE_E2E_AVD"]
fn keyboard_native_and_stock_agree_on_android() {
    let _device = device_lock();
    let Some(avd) = std::env::var("SIMEE_E2E_AVD").ok().filter(|s| !s.is_empty()) else {
        return skipped("SIMEE_E2E_AVD", "a booted AVD");
    };
    let mut session = sim_api::Session::default();
    // No Settings search left open by an earlier test: its keyboard would be read for Messaging's.
    close_settings(&mut session, &avd);
    let mut call = |method: &str, p: Value| sim_api::call_method(&mut session, method, &p);
    // Self-contained: earlier tests (`simee type`, `adb shell input`) leave Gboard in its
    // hardware-keyboard state, where native's `return_key` is null. Clear it, then enable and
    // select it again (a clear can drop the default method, and Messaging then shows no keyboard).
    // On API 36 a clear leaves Gboard unbound, and `ime set` with the id already selected changes
    // nothing (#3449): select another installed method first, so selecting Gboard binds it again.
    const GBOARD: &str = "com.google.android.inputmethod.latin";
    let ime = format!("{GBOARD}/com.android.inputmethod.latin.LatinIME");
    let listed = call("ime", json!({"device": avd, "action": "list", "backend": "stock"})).expect("ime list");
    let enabled = |id: &str| listed["enabled"].as_array().is_some_and(|e| e.iter().any(|m| m == id));
    let other = listed["installed"].as_array().and_then(|i| i.iter().filter_map(Value::as_str).find(|m| *m != ime)).map(str::to_owned);
    let mut argvs = vec![vec!["pm".to_owned(), "clear".to_owned(), GBOARD.to_owned()]];
    if let Some(other) = &other {
        argvs.push(vec!["ime".into(), "enable".into(), other.clone()]);
        argvs.push(vec!["ime".into(), "set".into(), other.clone()]);
    }
    argvs.push(vec!["ime".into(), "enable".into(), ime.clone()]);
    argvs.push(vec!["ime".into(), "set".into(), ime.clone()]);
    if let Some(other) = other.as_ref().filter(|o| !enabled(o)) {
        argvs.push(vec!["ime".into(), "disable".into(), other.clone()]);
    }
    for argv in &argvs {
        call("exec", json!({"device": avd, "program": argv[0], "args": &argv[1..]})).unwrap_or_else(|e| panic!("{argv:?}: {e}"));
    }
    call("terminate", json!({"device": avd, "bundle_id": "com.google.android.apps.messaging"})).ok();
    call("intent", json!({"device": avd, "action": "android.intent.action.SENDTO", "data": "smsto:"})).expect("compose");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while !call("keyboard", json!({"device": avd, "backend": "stock"})).expect("read")["shown"].as_bool().unwrap_or(false) {
        assert!(std::time::Instant::now() < deadline, "Messaging showed no keyboard");
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    let run = parity("keyboard", &json!({"device": avd}));
    eprintln!("keyboard parity on {avd}: native {} stock {}", run.native, run.stock);
    let diffs: Vec<_> = run.diffs.iter().filter(|d| !(d.starts_with("/type:") && run.native["type"].is_null())).collect();
    assert!(diffs.is_empty(), "native and stock disagree: {diffs:?}");
    assert_eq!((&run.native["shown"], &run.native["return_key"]), (&json!(true), &json!("done")), "{}", run.native);
    for backend in ["native", "stock"] {
        let e = call("ime_action", json!({"device": avd, "action": "send", "backend": backend})).expect_err("not the field's action");
        assert!(e.contains("`done`, not `send`"), "{backend}: {e}");
    }
    let hid = call("keyboard", json!({"device": avd, "hide": true, "backend": "native"})).expect("hide");
    assert_eq!((&hid["hidden"], &hid["shown"]), (&json!(true), &json!(false)), "{hid}");
    assert_eq!(call("keyboard", json!({"device": avd, "backend": "stock"})).expect("read")["shown"], false, "stock sees it gone");
    call("terminate", json!({"device": avd, "bundle_id": "com.google.android.apps.messaging"})).ok();
}

/// An app's lifecycle both ways (#2442): `launch`es the app, then `app_state` reads the same state
/// and pid both ways, a wait for `foreground` matches both ways, and each path's `crash_app`
/// (launched again before each) crashes it and finds the report naming the crashed pid.
fn app_lifecycle_parity(device: &str, app: &str) {
    let mut session = sim_api::Session::default();
    let mut call = |method: &str, p: Value| sim_api::call_method(&mut session, method, &p).unwrap_or_else(|e| panic!("{method}: {e}"));
    call("launch", json!({"device": device, "bundle_id": app}));
    let run = parity("app_state", &json!({"device": device, "bundle_id": app}));
    eprintln!("app_state parity on {device}: native {} stock {}", run.native, run.stock);
    assert!(run.diffs.is_empty(), "native and stock disagree: {:?}", run.diffs);
    assert_eq!(run.native["state"], "foreground", "{}", run.native);
    let run = parity("wait_for_app_state", &json!({"device": device, "bundle_id": app, "state": "foreground"}));
    assert!(run.diffs.is_empty(), "native and stock disagree: {:?}", run.diffs);
    assert_eq!(run.native["matched"], true, "{}", run.native);
    for backend in ["native", "stock"] {
        call("launch", json!({"device": device, "bundle_id": app}));
        // The longest wait: the host's ReportCrash took about two minutes on a loaded Mac (iOS 27.2).
        let crashed = call("crash_app", json!({"device": device, "bundle_id": app, "backend": backend, "timeout_ms": 180_000}));
        let first = crashed["report"].as_str().and_then(|r| r.lines().next()).unwrap_or("none");
        eprintln!("crash_app {backend} on {device}: pid {}, report {first}", crashed["pid"]);
        assert_eq!((&crashed["crashed"], &crashed["backend_used"]), (&json!(true), &json!(backend)), "{crashed}");
        assert!(crashed["report"].is_string(), "{backend} found the report: {crashed}");
    }
}

#[test]
#[ignore = "needs a booted AVD in SIMEE_E2E_AVD"]
fn app_lifecycle_native_and_stock_agree_on_android() {
    let _device = device_lock();
    let Some(avd) = std::env::var("SIMEE_E2E_AVD").ok().filter(|s| !s.is_empty()) else {
        return skipped("SIMEE_E2E_AVD", "a booted AVD");
    };
    let app = std::env::var("SIMEE_E2E_APP").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "com.google.android.deskclock".to_owned());
    app_lifecycle_parity(&avd, &app);
}

#[test]
#[ignore = "needs a booted simulator in SIMEE_E2E_UDID"]
fn app_lifecycle_native_and_stock_agree_on_ios() {
    let _device = device_lock();
    let Some(udid) = std::env::var("SIMEE_E2E_UDID").ok().filter(|s| !s.is_empty()) else {
        return skipped("SIMEE_E2E_UDID", "a booted simulator");
    };
    let app = std::env::var("SIMEE_E2E_APP").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "com.apple.reminders".to_owned());
    app_lifecycle_parity(&udid, &app);
}

/// The guest's Unix time now, in ms, to the second (`date +%s`): a `since` taken from the host's
/// clock drops every line when the guest runs a few seconds behind (#3449).
fn guest_now_ms(session: &mut sim_api::Session, avd: &str) -> i64 {
    let r = sim_api::call_method(session, "exec", &json!({"device": avd, "program": "date", "args": ["+%s"]})).expect("date");
    let s = r["stdout"].as_str().unwrap_or_default().trim();
    s.parse::<i64>().unwrap_or_else(|e| panic!("the guest's date {s:?}: {e}")) * 1000
}

/// The Unix time now, in ms.
fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).expect("clock").as_millis() as i64
}

/// `logs` both ways (#2477): a marker logged after `since` reads back as the same lines (the
/// guest agent's entries printed as logcat prints them), with an app filter and without, and the
/// events buffer's older entries match line for line.
#[test]
#[ignore = "needs a booted AVD (API 30+) in SIMEE_E2E_AVD"]
fn logs_native_and_stock_agree_on_android() {
    let _device = device_lock();
    let Some(avd) = std::env::var("SIMEE_E2E_AVD").ok().filter(|s| !s.is_empty()) else {
        return skipped("SIMEE_E2E_AVD", "a booted AVD");
    };
    let mut session = sim_api::Session::default();
    let since = guest_now_ms(&mut session, &avd) - 2_000;
    let marker = format!("simee-parity-logs-{}", std::process::id());
    for (priority, text) in [("i", format!("{marker} one")), ("e", format!("{marker} two\nand a second line"))] {
        let args = json!(["-t", "SimeeParity2477", "-p", priority, text]);
        sim_api::call_method(&mut session, "exec", &json!({"device": avd, "program": "log", "args": args})).expect("log");
    }
    for p in [
        json!({"device": avd, "buffer": "main", "since": since, "tag": "SimeeParity2477", "min_level": "verbose"}),
        json!({"device": avd, "buffer": "all", "since": since, "regex": marker}),
        json!({"device": avd, "buffer": "main", "since": since, "regex": marker, "bundle_id": "com.android.shell"}),
    ] {
        let run = parity("logs", &p);
        assert!(run.diffs.is_empty(), "native and stock disagree on {p}: {:?}\nnative {}\nstock {}", run.diffs, run.native, run.stock);
        eprintln!("logs parity on {avd}: {p} -> {}", run.native["lines"]);
    }
    // The second entry's two lines each carry its prefix; a regex keeps lines, so only its first.
    let both = parity("logs", &json!({"device": avd, "buffer": "main", "since": since, "tag": "SimeeParity2477"}));
    let lines = both.native["lines"].as_array().expect("lines");
    assert_eq!(lines.len(), 3, "two entries, the second of two lines: {}", both.native);
    assert!(lines[2].as_str().is_some_and(|l| l.ends_with("E SimeeParity2477: and a second line")), "{}", both.native);
    let matched = parity("logs", &json!({"device": avd, "buffer": "main", "since": since, "regex": marker}));
    assert_eq!(matched.native["lines"].as_array().map(Vec::len), Some(2), "{}", matched.native);
    // Events keep arriving: the entries both read before the native call match line for line.
    let p = json!({"device": avd, "buffer": "events", "since": guest_now_ms(&mut session, &avd) - 600_000, "lines": 100_000});
    let run = parity("logs", &p);
    let (native, stock) = (run.native["lines"].as_array().expect("lines"), run.stock["lines"].as_array().expect("lines"));
    let n = native.len().saturating_sub(20).min(stock.len());
    assert!(n > 0, "the events buffer has entries: {}", run.native);
    assert_eq!(native[..n], stock[..n], "events read alike");
    eprintln!("logs events parity on {avd}: {n} lines alike");
}

/// `logs` both ways on iOS (#2477): a marker sent to the unified log after `since` reads back as
/// the same lines through CoreSimulator's `log show` and `simctl spawn log show`.
#[test]
#[ignore = "needs a booted simulator in SIMEE_E2E_UDID"]
fn logs_native_and_stock_agree_on_ios() {
    let _device = device_lock();
    let Some(udid) = std::env::var("SIMEE_E2E_UDID").ok().filter(|s| !s.is_empty()) else {
        return skipped("SIMEE_E2E_UDID", "a booted simulator");
    };
    let since = now_ms() - 2_000;
    let marker = format!("simee-parity-logs-{}", std::process::id());
    let mut session = sim_api::Session::default();
    sim_api::call_method(&mut session, "exec", &json!({"device": udid, "program": "syslog", "args": ["-s", "-l", "error", marker]}))
        .expect("syslog");
    std::thread::sleep(std::time::Duration::from_secs(1));
    // `log` logs its own arguments, the predicate among them: a later read would see the earlier
    // one's, so the predicate names the sender too.
    let predicate = format!("process == \"syslog\" AND eventMessage CONTAINS \"{marker}\"");
    let p = json!({"device": udid, "since": since, "predicate": predicate, "regex": marker});
    let run = parity("logs", &p);
    assert!(run.diffs.is_empty(), "native and stock disagree on {p}: {:?}", run.diffs);
    let lines = run.native["lines"].as_array().expect("lines");
    assert!(lines.iter().any(|l| l.as_str().is_some_and(|l| l.contains(&marker))), "{}", run.native);
    eprintln!("logs parity on {udid}: {}", run.native["lines"]);
}

/// `key {android_keycode}` both ways (#2437): the same answer (the keys and codes pressed), and the
/// same effect on the guest: a raw keycode typed into Settings' search field by each path leaves
/// the field holding the same text, and a CTRL+A, DEL combination on each empties it again.
#[test]
#[ignore = "needs a booted AVD (API 36) in SIMEE_E2E_AVD; holds UiAutomation while it runs"]
fn key_native_and_stock_agree_on_android() {
    let _device = device_lock();
    use sim_a11y::wire::ObserveFrame;

    let Some(avd) = std::env::var("SIMEE_E2E_AVD").ok().filter(|s| !s.is_empty()) else {
        return skipped("SIMEE_E2E_AVD", "a booted AVD");
    };
    let mut session = sim_api::Session::default();
    close_settings(&mut session, &avd);
    let mut call = |method: &str, p: Value| sim_api::call_method(&mut session, method, &p);
    call("launch", json!({"device": avd, "bundle_id": "com.android.settings"})).expect("launch");
    let frame = |call: &mut dyn FnMut(&str, Value) -> Result<Value, String>| {
        ObserveFrame::from_value(&call("observe", json!({"device": avd})).expect("observe")).expect("a frame")
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    let bar = loop {
        let f = frame(&mut call);
        let found = f.windows.iter().find_map(|w| {
            let n = w
                .root
                .as_ref()?
                .walk()
                .into_iter()
                .find(|n| n.identifier.as_deref() == Some("com.android.settings:id/search_action_bar"))?;
            Some((w.id, n.key.clone()))
        });
        if let Some(b) = found {
            break b;
        }
        assert!(std::time::Instant::now() < deadline, "Settings' search bar never showed");
        std::thread::sleep(std::time::Duration::from_millis(500));
    };
    call("act", json!({"device": avd, "window": bar.0, "key": bar.1, "action": "click"})).expect("click the search bar");
    std::thread::sleep(std::time::Duration::from_millis(1500));
    let field = frame(&mut call)
        .windows
        .iter()
        .find_map(|w| {
            let n = w.root.as_ref()?.walk().into_iter().find(|n| n.actions.iter().any(|a| a == "set_text"))?;
            Some((w.id, n.key.clone()))
        })
        .expect("the search field");
    let value = |call: &mut dyn FnMut(&str, Value) -> Result<Value, String>| {
        frame(call)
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
    };

    // A press lands a moment after `key` answers (native goes through the console): wait for the
    // field to hold `len` characters, up to 3 s, before reading it (#3449).
    let landed = |call: &mut dyn FnMut(&str, Value) -> Result<Value, String>, len: usize| {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        loop {
            let v = value(call);
            if v.chars().count() >= len || std::time::Instant::now() >= deadline {
                break v;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    };
    let mut after = Vec::new();
    for params in
        [json!({"android_keycode": "Q"}), json!({"android_keycode": "KEYCODE_Z"}), json!({"android_keycode": 8, "long_press": false})]
    {
        let mut p = params.clone();
        p["device"] = json!(avd);
        let (mut native_p, mut stock_p) = (p.clone(), p);
        native_p["backend"] = json!("native");
        stock_p["backend"] = json!("stock");
        let native = call("key", native_p).expect("native");
        let after_native = landed(&mut call, 2 * after.len() + 1);
        let stock = call("key", stock_p).expect("stock");
        let after_stock = landed(&mut call, 2 * after.len() + 2);
        assert_eq!((&native["backend_used"], &stock["backend_used"]), (&json!("native"), &json!("stock")));
        let diffs = sim_core::backend::parity_diff(&native, &stock, sim_api::backend::parity_ignored("key"));
        eprintln!("key {params} on {avd}: native {native} stock {stock}; field {after_native:?} then {after_stock:?}");
        assert!(diffs.is_empty(), "native and stock answer differently: {diffs:?}");
        after.push((after_native, after_stock));
    }
    // Each press adds one character per path: q q, z z, 1 1 (KEYCODE_1 is 8).
    let texts: Vec<_> = after.iter().flat_map(|(n, s)| [n.clone(), s.clone()]).collect();
    assert_eq!(texts, ["q", "qq", "qqz", "qqzz", "qqzz1", "qqzz11"], "each path typed what the other did");

    for backend in ["native", "stock"] {
        let r = call("key", json!({"device": avd, "android_keycode": "A", "modifiers": ["CTRL"], "backend": backend})).expect("ctrl+a");
        assert_eq!(r["keys"], json!(["KEYCODE_CTRL_LEFT", "KEYCODE_A"]), "{r}");
        std::thread::sleep(std::time::Duration::from_millis(300));
        call("key", json!({"device": avd, "android_keycode": "DEL", "backend": backend})).expect("del");
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert_eq!(value(&mut call), "", "{backend}: select all and delete emptied the field");
        call("key", json!({"device": avd, "android_keycode": "Q", "backend": backend})).expect("q");
        std::thread::sleep(std::time::Duration::from_millis(300));
    }
    call("observe_stop", json!({"device": avd})).expect("stop");
    close_settings(&mut session, &avd);
}

/// `key` rows for what the typing test above leaves out (#2437): the media and system keycodes by
/// name and number, a CTRL+A combination, and a long press (with and without `hold_ms`) answer the
/// same on both paths, field for field.
#[test]
#[ignore = "needs a booted AVD in SIMEE_E2E_AVD"]
fn key_combinations_and_long_presses_native_and_stock_agree_on_android() {
    let _device = device_lock();
    let Some(avd) = std::env::var("SIMEE_E2E_AVD").ok().filter(|s| !s.is_empty()) else {
        return skipped("SIMEE_E2E_AVD", "a booted AVD");
    };
    let rows = [
        json!({"android_keycode": "MEDIA_PLAY_PAUSE"}),
        json!({"android_keycode": 85}),
        json!({"android_keycode": "KEYCODE_VOLUME_UP"}),
        json!({"android_keycode": "KEYCODE_VOLUME_DOWN"}),
        json!({"android_keycode": "A", "modifiers": ["CTRL"]}),
        json!({"android_keycode": "A", "modifiers": ["CTRL", "SHIFT"]}),
        json!({"android_keycode": "MEDIA_NEXT", "long_press": true}),
        json!({"android_keycode": "MEDIA_NEXT", "long_press": true, "hold_ms": 1200}),
    ];
    for mut row in rows {
        row["device"] = json!(avd);
        let run = parity("key", &row);
        eprintln!("key {row} on {avd}: native {} stock {}", run.native, run.stock);
        assert!(run.diffs.is_empty(), "key {row}: native and stock answer differently: {:?}", run.diffs);
    }
}

/// The parts of an Android observe frame both paths give (#2432): each window's tree reduced to
/// the nodes visible to the user (a dump skips the rest), keyed by its path in that reduced tree,
/// with its role, identifier, label, value, bounds and the flags a dump has.
fn shared_nodes(frame: &Value, app: &str) -> Vec<Value> {
    const FLAGS: [&str; 10] =
        ["clickable", "long_clickable", "focusable", "focused", "scrollable", "checkable", "checked", "selected", "enabled", "password"];
    fn visible(n: &Value) -> bool {
        n["native"]["flags"].as_array().is_some_and(|f| f.iter().any(|x| x == "visible_to_user"))
    }
    fn walk(n: &Value, path: &str, out: &mut Vec<Value>) {
        let flags: Vec<&Value> = n["native"]["flags"].as_array().into_iter().flatten().filter(|f| FLAGS.iter().any(|x| *f == *x)).collect();
        out.push(json!({
            "path": path, "role": n["role"], "identifier": n.get("identifier"), "label": n.get("label"), "value": n.get("value"),
            "bounds": n.get("bounds"), "flags": flags, "class": n["native"]["class"],
        }));
        let kids = n["children"].as_array().into_iter().flatten().filter(|c| visible(c));
        for (i, c) in kids.enumerate() {
            walk(c, &format!("{path}.{i}"), out);
        }
    }
    let mut out = Vec::new();
    for w in frame["windows"].as_array().into_iter().flatten().filter(|w| w["app"] == app) {
        walk(&w["root"], "0", &mut out);
    }
    out
}

/// `observe` both ways on one screen (#2432): Settings' home read by simee's reader, then by
/// `uiautomator dump` once the reader let go of UiAutomation. The frames agree on the display, the
/// app window's box, and every visible node's place, role, identifier, label, value, bounds and
/// flags; the focus names the same node. Keys differ by design: a dump has no source node id, so
/// stock keys are paths (`docs/observe.md` "The stock path (Android)").
#[test]
#[ignore = "needs a booted AVD in SIMEE_E2E_AVD"]
fn observe_native_and_stock_agree_on_android() {
    let _device = device_lock();
    let Some(avd) = std::env::var("SIMEE_E2E_AVD").ok().filter(|s| !s.is_empty()) else {
        return skipped("SIMEE_E2E_AVD", "a booted AVD");
    };
    let mut session = sim_api::Session::default();
    // Settings' home, with no search left open over it (its caret never lets the
    // screen settle).
    close_settings(&mut session, &avd);
    let mut call = |method: &str, p: Value| sim_api::call_method(&mut session, method, &p);
    call("launch", json!({"device": avd, "bundle_id": "com.android.settings"})).expect("launch");
    call("wait_idle", json!({"device": avd, "quiet_ms": 2000, "timeout_ms": 20000})).expect("settled");
    let native = call("observe", json!({"device": avd, "backend": "native"})).expect("native");
    // While the reader holds UiAutomation, stock hands the connection over (#2114): it stops the
    // reader, dumps, and starts the reader again, which a11y_tree then reads through.
    let handed = call("observe", json!({"device": avd, "backend": "stock"})).expect("stock while the reader runs");
    assert_eq!((handed["backend_used"].as_str(), handed["source"].as_str()), (Some("stock"), Some("uiautomator")), "{handed}");
    let tree = call("a11y_tree", json!({"device": avd, "max_nodes": 1})).expect("a11y_tree");
    assert_eq!(tree["source"], "uiautomation", "{tree}");
    let stopped = call("observe_stop", json!({"device": avd})).expect("stop");
    assert_eq!(stopped["stopped"], true, "the reader runs again after the hand-off: {stopped}");
    let stock = call("observe", json!({"device": avd, "backend": "stock"})).expect("stock");
    assert_eq!((native["backend_used"].as_str(), stock["backend_used"].as_str()), (Some("native"), Some("stock")));
    assert_eq!((stock["source"].as_str(), stock["platform"].as_str()), (Some("uiautomator"), Some("android")));
    assert_eq!(native["displays"], stock["displays"], "the same display");
    let app = "com.android.settings";
    let window = |f: &Value| f["windows"].as_array().and_then(|w| w.iter().find(|w| w["app"] == app).cloned()).expect("Settings' window");
    assert_eq!(window(&native)["bounds"], window(&stock)["bounds"]);
    let (n, s) = (shared_nodes(&native, app), shared_nodes(&stock, app));
    eprintln!(
        "observe parity on {avd}: {} native windows, {} stock; {} visible nodes",
        native["windows"].as_array().map_or(0, Vec::len),
        stock["windows"].as_array().map_or(0, Vec::len),
        s.len()
    );
    assert!(s.len() > 10, "a real screen: {}", s.len());
    let diffs: Vec<String> = n.iter().zip(&s).filter(|(a, b)| a != b).map(|(a, b)| format!("native {a}\n stock {b}")).collect();
    let extra: Vec<&Value> = if n.len() > s.len() { n[s.len()..].iter().collect() } else { s[n.len()..].iter().collect() };
    assert!(
        diffs.is_empty() && n.len() == s.len(),
        "{} native, {} stock nodes; differ:\n{}\nonly in the longer: {extra:?}",
        n.len(),
        s.len(),
        diffs.join("\n")
    );
    // Every stock key is its path; the focus (none on this list) agrees.
    assert_eq!(native["focus"].is_null(), stock["focus"].is_null(), "native {} stock {}", native["focus"], stock["focus"]);
    let auto = call("observe", json!({"device": avd})).expect("auto");
    assert_eq!(auto["backend_used"], "native", "auto prefers the reader");
    call("observe_stop", json!({"device": avd})).expect("stop");
}

/// `a11y_tree` both ways on Settings' home (#5160): what a selector reads (role, label, value,
/// identifier, bounds) is in the reader's tree for every element of the dump that has a name and
/// shows on the screen. A row cut off at the list's edge is an empty box in the dump, which the
/// reader leaves out (docs/observe.md "The tree read through the reader"). The reader's tree has
/// more: the other windows, so ids and `total` differ by design.
#[test]
#[ignore = "needs a booted AVD in SIMEE_E2E_AVD"]
fn a11y_tree_native_has_every_named_element_of_stock_on_android() {
    let _device = device_lock();
    let Some(avd) = std::env::var("SIMEE_E2E_AVD").ok().filter(|s| !s.is_empty()) else {
        return skipped("SIMEE_E2E_AVD", "a booted AVD");
    };
    let mut session = sim_api::Session::default();
    close_settings(&mut session, &avd);
    let mut call = |method: &str, p: Value| sim_api::call_method(&mut session, method, &p);
    call("observe_stop", json!({"device": avd})).expect("no reader left running");
    call("launch", json!({"device": avd, "bundle_id": "com.android.settings"})).expect("launch");
    call("wait_idle", json!({"device": avd, "quiet_ms": 2000, "timeout_ms": 20000})).expect("settled");
    let mut read = |backend: &str| {
        let tree =
            call("a11y_tree", json!({"device": avd, "backend": backend, "flat": true, "app": "com.android.settings"})).expect(backend);
        assert_eq!(tree["backend_used"], backend, "{tree}");
        let named: Vec<Value> = tree["elements"]
            .as_array()
            .expect("elements")
            .iter()
            .filter(|e| ["label", "value", "identifier"].iter().any(|k| !e[*k].is_null()))
            .filter(|e| ["width", "height"].iter().all(|k| e["bounds"][*k].as_i64() > Some(0)))
            .map(|e| json!([e["role"], e["label"], e["value"], e["identifier"], e["bounds"]]))
            .collect();
        named
    };
    let (native, stock) = (read("native"), read("stock"));
    eprintln!("a11y_tree parity on {avd}: {} named elements native, {} stock", native.len(), stock.len());
    let missing: Vec<&Value> = stock.iter().filter(|e| !native.contains(e)).collect();
    assert!(stock.len() > 10 && missing.is_empty(), "{} of {} aren't in the reader's tree: {missing:#?}", missing.len(), stock.len());
}

/// The alert window in an observe frame, if one is up.
fn alert_window(frame: &Value) -> Option<Value> {
    frame["windows"].as_array()?.iter().find(|w| w["kind"] == "alert").cloned()
}

/// A system alert both ways (#2431, #2449): Camera's location prompt (its data cleared, so it asks
/// again) is an `alert` window of the permission controller in simee's reader and in `uiautomator
/// dump`, with the same box and buttons, and `system_alert` reads it alike on both paths once each
/// path's own window ids and node keys are left out. Stock's Don't allow answers it.
#[test]
#[ignore = "needs a booted AVD (API 36) in SIMEE_E2E_AVD with Camera (com.android.camera2) installed"]
fn system_alert_native_and_stock_agree_on_android() {
    let _device = device_lock();
    let Some(avd) = std::env::var("SIMEE_E2E_AVD").ok().filter(|s| !s.is_empty()) else {
        return skipped("SIMEE_E2E_AVD", "a booted AVD");
    };
    let mut session = sim_api::Session::default();
    let mut call = |method: &str, p: Value| sim_api::call_method(&mut session, method, &p);
    let camera = "com.android.camera2";
    let mut cleanup = DenyCameraPrompt { avd: avd.clone(), camera, answered: false };
    call("exec", json!({"device": avd, "program": "pm", "args": ["clear", camera]})).expect("pm clear");
    call("exec", json!({"device": avd, "program": "am", "args": ["start", "-a", "android.media.action.STILL_IMAGE_CAMERA"]}))
        .expect("camera");
    // Camera asks about photo locations first; its Next raises the prompt.
    let next = "com.android.camera2:id/confirm_button";
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    // The dialog slides in: it is read once its box has stopped moving.
    let mut last = None;
    let native = loop {
        let frame = call("observe", json!({"device": avd, "backend": "native"})).expect("observe");
        if let Some(alert) = alert_window(&frame) {
            if last.replace(alert["bounds"].clone()) == Some(alert["bounds"].clone()) {
                break frame;
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
            continue;
        }
        let f = sim_a11y::wire::ObserveFrame::from_value(&frame).expect("frame");
        let found = f.windows.iter().find_map(|w| {
            w.root.as_ref()?.walk().into_iter().find(|n| n.identifier.as_deref() == Some(next)).map(|n| (w.id, n.key.clone()))
        });
        if let Some((window, key)) = found {
            call("act", json!({"device": avd, "window": window, "key": key, "action": "click"})).expect("next");
        }
        assert!(std::time::Instant::now() < deadline, "no prompt came up: {frame}");
        std::thread::sleep(std::time::Duration::from_millis(500));
    };
    let read_native = call("system_alert", json!({"device": avd, "backend": "native"})).expect("native read");
    call("observe_stop", json!({"device": avd})).expect("stop");
    let stock = call("observe", json!({"device": avd, "backend": "stock"})).expect("stock");
    let read_stock = call("system_alert", json!({"device": avd, "backend": "stock"})).expect("stock read");
    let (n, s) = (alert_window(&native).expect("native alert"), alert_window(&stock).expect("stock alert"));
    for field in ["app", "bounds"] {
        assert_eq!(n[field], s[field], "{field}");
    }
    assert!(s["app"].as_str().is_some_and(|a| a.ends_with(".permissioncontroller")), "{}", s["app"]);
    let diffs = sim_core::backend::parity_diff(&read_native, &read_stock, sim_api::backend::parity_ignored("system_alert"));
    assert!(diffs.is_empty(), "system_alert disagrees: {diffs:?}\nnative {read_native}\nstock {read_stock}");
    assert_eq!(read_native["alert"]["kind"], "location", "{read_native}");
    eprintln!("system_alert parity on {avd}: {}", read_stock["alert"]);
    let denied = call("system_alert", json!({"device": avd, "press": "deny", "backend": "stock"})).expect("deny");
    assert_eq!(denied["via"], "input tap", "{denied}");
    std::thread::sleep(std::time::Duration::from_millis(1500));
    let after = call("observe", json!({"device": avd, "backend": "stock"})).expect("after");
    assert!(alert_window(&after).is_none(), "the prompt was answered: {after}");
    cleanup.answered = true;
    call("terminate", json!({"device": avd, "bundle_id": camera})).ok();
}

/// Answers Camera's pending permission prompt (stock `system_alert` press deny, errors ignored) and
/// force-stops Camera when dropped, so a failed test leaves no prompt over the guest. It does
/// nothing once the test has answered the prompt itself.
struct DenyCameraPrompt {
    avd: String,
    camera: &'static str,
    answered: bool,
}

impl Drop for DenyCameraPrompt {
    fn drop(&mut self) {
        if self.answered {
            return;
        }
        let mut session = sim_api::Session::default();
        let deny = json!({"device": self.avd, "press": "deny", "backend": "stock"});
        sim_api::call_method(&mut session, "system_alert", &deny).ok();
        let stop = json!({"device": self.avd, "program": "am", "args": ["force-stop", self.camera]});
        sim_api::call_method(&mut session, "exec", &stop).ok();
    }
}

/// `act` both ways (#2432): a click on Settings' search bar opens search, whether the reader
/// performs it or `input` taps the bar's center; both answer accepted and offered, and each path's
/// next read shows the search field.
#[test]
#[ignore = "needs a booted AVD in SIMEE_E2E_AVD"]
fn act_native_and_stock_agree_on_android() {
    let _device = device_lock();
    let Some(avd) = std::env::var("SIMEE_E2E_AVD").ok().filter(|s| !s.is_empty()) else {
        return skipped("SIMEE_E2E_AVD", "a booted AVD");
    };
    let mut session = sim_api::Session::default();
    let mut call = |method: &str, p: Value| sim_api::call_method(&mut session, method, &p);
    let bar = "com.android.settings:id/search_action_bar";
    let mut answers = Vec::new();
    for backend in ["native", "stock"] {
        call("observe_stop", json!({"device": avd})).expect("stop");
        // Out of any search left open (the keyboard, then the search), back to Settings' home.
        for _ in 0..2 {
            call("key", json!({"device": avd, "android_keycode": "BACK", "backend": "stock"})).expect("back");
            // Each Back is handled before the next call, so none lands on the launched Settings.
            std::thread::sleep(std::time::Duration::from_millis(700));
        }
        call("launch", json!({"device": avd, "bundle_id": "com.android.settings"})).expect("Settings");
        // Settings' home once its search bar is drawn, read by this path.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        let (window, key) = loop {
            let frame = call("observe", json!({"device": avd, "backend": backend})).expect("observe");
            let f = sim_a11y::wire::ObserveFrame::from_value(&frame).expect("frame");
            let found = f.windows.iter().find_map(|w| {
                w.root.as_ref()?.walk().into_iter().find(|n| n.identifier.as_deref() == Some(bar)).map(|n| (w.id, n.key.clone()))
            });
            match found {
                Some(found) => break found,
                None if std::time::Instant::now() < deadline => std::thread::sleep(std::time::Duration::from_millis(500)),
                None => panic!("{backend}: no search bar in {frame}"),
            }
        };
        let answer =
            call("act", json!({"device": avd, "window": window, "key": key, "action": "click", "backend": backend})).expect("click");
        assert_eq!(answer["backend_used"], backend, "{answer}");
        std::thread::sleep(std::time::Duration::from_millis(1500));
        let after = call("observe", json!({"device": avd, "backend": backend})).expect("observe");
        let field = after["windows"].as_array().into_iter().flatten().any(|w| {
            let mut stack = vec![&w["root"]];
            while let Some(n) = stack.pop() {
                if n["role"] == "text_field" {
                    return true;
                }
                stack.extend(n["children"].as_array().into_iter().flatten());
            }
            false
        });
        assert!(field, "{backend}: the click opened search");
        answers.push(answer);
    }
    let shared = |a: &Value| json!({"accepted": a["accepted"], "offered": a["offered"], "action": a["action"]});
    assert_eq!(shared(&answers[0]), shared(&answers[1]), "native {} stock {}", answers[0], answers[1]);
    assert_eq!(answers[1]["via"], "input");
    call("observe_stop", json!({"device": avd})).expect("stop");
    close_settings(&mut session, &avd);
}

/// `ctrlproxy` both ways on a simulator (#2458): the same apps installed, the same runner started
/// on the same port and serving the same device, the same status while it runs and after it stops.
/// Only what each start makes anew (xcodebuild's pid, the wait, the log file) is left out. Needs
/// the runner built (`scripts/ondevice-build.sh ios`) and its `.xctestrun` in
/// `SIMEE_E2E_CTRLPROXY_XCTESTRUN`.
#[test]
#[ignore = "needs a booted simulator in SIMEE_E2E_UDID and the runner's .xctestrun in SIMEE_E2E_CTRLPROXY_XCTESTRUN"]
fn ctrlproxy_native_and_stock_agree_on_ios() {
    let _device = device_lock();
    let Some(udid) = std::env::var("SIMEE_E2E_UDID").ok().filter(|s| !s.is_empty()) else {
        return skipped("SIMEE_E2E_UDID", "a booted simulator");
    };
    let Some(xctestrun) = std::env::var("SIMEE_E2E_CTRLPROXY_XCTESTRUN").ok().filter(|s| !s.is_empty()) else {
        panic!("set SIMEE_E2E_CTRLPROXY_XCTESTRUN to the runner's .xctestrun (scripts/ondevice-build.sh ios)");
    };
    let mut session = sim_api::Session::default();
    let mut call = |p: Value| sim_api::call_method(&mut session, "ctrlproxy", &p).unwrap_or_else(|e| panic!("ctrlproxy {p}: {e}"));
    let mut started = Vec::new();
    let mut running = Vec::new();
    let mut stopped = Vec::new();
    for backend in ["native", "stock"] {
        call(json!({"device": udid, "action": "install", "xctestrun": xctestrun, "backend": backend}));
        let start = call(json!({"device": udid, "action": "start", "xctestrun": xctestrun, "backend": backend}));
        assert_eq!((&start["running"], &start["backend_used"]), (&json!(true), &json!(backend)), "{start}");
        started.push(start);
        running.push(call(json!({"device": udid, "action": "status", "backend": backend})));
        let stop = call(json!({"device": udid, "action": "stop", "backend": backend}));
        assert_eq!(stop["stopped"], true, "{stop}");
        stopped.push(call(json!({"device": udid, "action": "status", "backend": backend})));
    }
    let ignored = sim_api::backend::parity_ignored("ctrlproxy");
    for (what, pair) in [("start", &started), ("status while running", &running), ("status after stop", &stopped)] {
        let diffs = sim_core::backend::parity_diff(&pair[0], &pair[1], ignored);
        assert!(diffs.is_empty(), "{what}: native and stock disagree: {diffs:?}\nnative {}\nstock {}", pair[0], pair[1]);
    }
    eprintln!("ctrlproxy parity on {udid}: start {}", started[0]);
}

/// `signposts` both ways on an iOS simulator (#3305): a collection of Settings' UIKit signposts
/// while it scrolls, started with `backend: native` and with `backend: stock`, finds the same
/// kinds of interval, UIKit's `UpdateSequence` among them, and each path's start says it ran.
#[test]
#[ignore = "needs a booted simulator in SIMEE_E2E_UDID"]
fn signposts_native_and_stock_agree_on_ios() {
    let _device = device_lock();
    let Some(udid) = std::env::var("SIMEE_E2E_UDID").ok().filter(|s| !s.is_empty()) else {
        return skipped("SIMEE_E2E_UDID", "a booted simulator");
    };
    let mut session = sim_api::Session::default();
    let mut call = |method: &str, p: Value| sim_api::call_method(&mut session, method, &p).unwrap_or_else(|e| panic!("{method}: {e}"));
    call("launch", json!({"device": udid, "bundle_id": "com.apple.Preferences"}));
    // A launch answers before the app has drawn, and a swipe over its blank first screen scrolls nothing.
    let drawn = call("wait_for", json!({"device": udid, "selector": {"text": "General"}, "timeout_ms": 30_000}));
    assert_eq!(drawn["matched"], true, "{drawn}");
    let mut kinds = Vec::new();
    for backend in ["native", "stock"] {
        let started = call(
            "signposts",
            json!({"device": udid, "action": "start", "bundle_id": "com.apple.Preferences", "subsystem": "com.apple.UIKit", "backend": backend}),
        );
        assert_eq!(started["backend_used"], backend, "{started}");
        for (from, to) in [(700, 250), (250, 700), (700, 250), (250, 700)] {
            call("swipe", json!({"device": udid, "x1": 200, "y1": from, "x2": 200, "y2": to, "duration_ms": 300}));
        }
        // The last swipe's deceleration ends before the collection does.
        call("wait_for", json!({"device": udid, "for": "stable", "timeout_ms": 10_000}));
        let stopped = call("signposts", json!({"device": udid, "action": "stop"}));
        let names: std::collections::BTreeSet<String> = stopped["kinds"]
            .as_array()
            .expect("kinds")
            .iter()
            // Not `UpdateCycle.Stalls`: whether an update stalls is the host's load, not the path's.
            .filter(|k| k["category"] == "UpdateCycle" || k["category"] == "ScrollView")
            .map(|k| format!("{}/{}", k["category"].as_str().unwrap_or(""), k["name"].as_str().unwrap_or("")))
            .collect();
        assert!(names.contains("UpdateCycle/UpdateSequence"), "{backend}: {stopped}");
        assert!(stopped["series"]["written"].as_u64() > Some(0), "{backend}: {stopped}");
        kinds.push(names);
    }
    assert_eq!(kinds[0], kinds[1], "native and stock found different kinds");
    eprintln!("signposts parity on {udid}: {:?}", kinds[0]);
}
