//! End-to-end tests against a real booted device. Skipped unless `SIMEE_E2E_UDID` names one:
//!
//! ```text
//! SIMEE_E2E_UDID=$(simee create e2e "iPhone 17" "iOS 26.5") && simee boot $SIMEE_E2E_UDID
//! SIMEE_E2E_UDID=... cargo nextest run -p simee --test e2e
//! ```

use std::process::{Command, Output};

// Tests run in parallel threads against one device. These take `front_app()` because they launch,
// terminate or press home on the shared front app (Settings, SpringBoard) or read what is in front:
// `input_and_app_commands_succeed`, `foreground_names_the_front_app`,
// `settle_ready_ui_reads_springboard_both_ways`, `act_runs_accessibility_actions_on_ios_nodes` and
// `wake_and_unlock_right_after_a_lock_stays_unlocked`.
// The rest touch no shared screen state. A panicking test poisons the lock; the next test ignores it.
static FRONT_APP: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn front_app() -> std::sync::MutexGuard<'static, ()> {
    FRONT_APP.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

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

mod replies;

/// `SIMEE_E2E_UDID=<udid> cargo nextest run -p simee --test e2e real_replies --no-capture` lists what answered.
#[test]
fn real_replies_fit_the_output_schemas() {
    let Some(udid) = udid() else { return };
    let _front = front_app();
    ok(&["launch", &udid, "com.apple.Preferences"]);
    let must = ["identity", "devices", "info", "observe", "foreground", "apps", "processes", "app_state", "farm_status", "host"];
    replies::fit_their_schemas(&udid, "com.apple.Preferences", &must);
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
    let _front = front_app();
    ok(&["button", &udid, "home"]);
    ok(&["tap", &udid, "10", "10"]);
    ok(&["swipe", &udid, "600", "1800", "600", "1200", "--duration", "200"]);
    let pid: i32 = ok(&["launch", &udid, "com.apple.Preferences"]).trim().parse().expect("pid");
    assert!(pid > 0);
    ok(&["terminate", &udid, "com.apple.Preferences"]);
    assert!(ok(&["apps", &udid, "--all"]).lines().any(|l| l == "com.apple.Preferences"));
    ok(&["location", &udid, "37.33", "-122.03"]);
    ok(&["button", &udid, "home"]);
}

/// `foreground` (#2447): Settings launched is in front with its pid, unlocked, the screen on and
/// the App Switcher down; home puts SpringBoard in front, natively and on the stock path.
#[test]
fn foreground_names_the_front_app() {
    let Some(udid) = udid() else { return };
    let _front = front_app();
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
    // While the app's window closes, the native read can name no app (null): wait for SpringBoard
    // (iOS 26.5's first run read null 1 s after home, #2447).
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let home = loop {
        let home = json(&["foreground", &udid, "--json"]);
        if home["bundle_id"] == "com.apple.springboard" || std::time::Instant::now() >= deadline {
            break home;
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    };
    assert_eq!(home["bundle_id"], "com.apple.springboard", "{home}");
    let stock = json(&["foreground", &udid, "--backend", "stock", "--json"]);
    assert_eq!((stock["bundle_id"].as_str(), stock["backend_used"].as_str()), (Some("com.apple.springboard"), Some("stock")), "{stock}");
}

/// The first read after a launch names the app launched, not the one it replaced (#4849): Settings
/// started cold over Safari, then read at once, while its accessibility server still loads.
#[test]
fn the_first_read_after_a_launch_names_the_launched_app() {
    let Some(udid) = udid() else { return };
    let _front = front_app();
    for round in 0..2 {
        ok(&["launch", &udid, "com.apple.mobilesafari"]);
        std::thread::sleep(std::time::Duration::from_secs(4));
        sim(&["terminate", &udid, "com.apple.Preferences"]);
        ok(&["launch", &udid, "com.apple.Preferences"]);
        let f: serde_json::Value = serde_json::from_str(&ok(&["foreground", &udid, "--json"])).expect("json");
        assert_eq!(f["bundle_id"], "com.apple.Preferences", "round {round}: {f}");
    }
}

/// An app launched straight after a home press comes to the front, the home screen in front before
/// the press or not: the press was acted on after the launch and hid the app (#4978).
#[test]
fn a_launch_right_after_a_home_press_shows_the_app() {
    let Some(udid) = udid() else { return };
    let _front = front_app();
    for round in 0..4 {
        sim(&["terminate", &udid, "com.apple.Preferences"]);
        if round % 2 == 1 {
            ok(&["launch", &udid, "com.apple.mobilesafari"]);
        }
        std::thread::sleep(std::time::Duration::from_secs(1));
        ok(&["button", &udid, "home"]);
        ok(&["launch", &udid, "com.apple.Preferences"]);
        std::thread::sleep(std::time::Duration::from_millis(1500));
        let f: serde_json::Value = serde_json::from_str(&ok(&["foreground", &udid, "--json"])).expect("json");
        assert_eq!(f["bundle_id"], "com.apple.Preferences", "round {round}: {f}");
        sim(&["terminate", &udid, "com.apple.mobilesafari"]);
    }
    // A link's app too.
    sim(&["terminate", &udid, "com.apple.Preferences"]);
    std::thread::sleep(std::time::Duration::from_secs(1));
    ok(&["button", &udid, "home"]);
    ok(&["open-url", &udid, "App-prefs:"]);
    std::thread::sleep(std::time::Duration::from_millis(1500));
    let f: serde_json::Value = serde_json::from_str(&ok(&["foreground", &udid, "--json"])).expect("json");
    assert_eq!(f["bundle_id"], "com.apple.Preferences", "{f}");
    // The wait after a press is not between the two that open the App Switcher.
    let r: serde_json::Value = serde_json::from_str(&ok(&["global-action", &udid, "recents"])).expect("json");
    assert_eq!(r["showing"], true, "{r}");
    ok(&["button", &udid, "home"]);
    for panel in ["notifications", "quick_settings"] {
        let r: serde_json::Value = serde_json::from_str(&ok(&["global-action", &udid, panel])).expect("json");
        assert_eq!(r["showing"], true, "{panel}: {r}");
        ok(&["button", &udid, "home"]);
    }
}

/// Refuses the system prompt over the screen, if there is one: once Maps may use the location
/// (`system_alert_answers_the_location_prompt_both_ways`), iOS 27 asks about its widgets too, some
/// time later and over whatever app is in front.
fn refuse_prompt(udid: &str) {
    let mut session = sim_api::Session::default();
    let read = sim_api::call_method(&mut session, "system_alert", &serde_json::json!({"device": udid})).expect("system_alert");
    if !read["alert"].is_null() {
        sim_api::call_method(&mut session, "system_alert", &serde_json::json!({"device": udid, "press": "deny"})).expect("refused");
    }
}

/// Text arrives as given under a German and a French keyboard, hardware keyboard connected or not,
/// and emptying the field doesn't close the app (#4851: French's Cmd+Q is US Cmd+A). The device keeps
/// both keyboards in its list, and ends on US English.
#[test]
fn text_arrives_as_given_on_other_keyboard_layouts() {
    let Some(udid) = udid() else { return };
    let _front = front_app();
    let field = |n: &serde_json::Value| n["role"] == "text_field" && on_screen(n);
    sim(&["terminate", &udid, "com.apple.Preferences"]);
    ok(&["launch", &udid, "com.apple.Preferences"]);
    let mut wrong = Vec::new();
    for language in ["de_DE", "fr_FR", "en_US"] {
        ok(&["keyboard-language", "--device", &udid, "--language", language]);
        for connected in ["false", "true"] {
            ok(&["hardware-keyboard", "--device", &udid, "--on", connected]);
            for text in ["yes zoo 42", "az;q!m@x"] {
                refuse_prompt(&udid);
                let (window, key, _) = wait_node(&udid, field).unwrap_or_else(|| panic!("no search field: {}", screen(&udid)));
                let acted = ok(&["act", &udid, &window.to_string(), &key, "set_text", "--text", text]);
                let acted: serde_json::Value = serde_json::from_str(&acted).expect("json");
                if acted["value"] != text {
                    wrong.push(format!("{language}, hardware keyboard {connected}: {text:?} became {acted}"));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// `settle --ready ui` (#2485): SpringBoard's screen reads on a booted device by either path, the
/// UI wait before the quiet one, and `auto` reads it natively.
#[test]
fn settle_ready_ui_reads_springboard_both_ways() {
    let Some(udid) = udid() else { return };
    let _front = front_app();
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

/// The window id and key of the first node an observe frame of `udid` shows that `matches`.
fn node_key(udid: &str, matches: impl Fn(&serde_json::Value) -> bool) -> Option<(i64, String, serde_json::Value)> {
    fn find<'a>(n: &'a serde_json::Value, matches: &dyn Fn(&serde_json::Value) -> bool) -> Option<&'a serde_json::Value> {
        if matches(n) {
            return Some(n);
        }
        n["children"].as_array()?.iter().find_map(|c| find(c, matches))
    }
    let frame: serde_json::Value = serde_json::from_str(&ok(&["observe", udid])).expect("json");
    frame["windows"].as_array()?.iter().find_map(|w| {
        let n = find(&w["root"], &matches)?;
        Some((w["id"].as_i64()?, n["key"].as_str()?.to_owned(), n.clone()))
    })
}

/// [`node_key`], read again for up to 10 s: an app just launched answers once its accessibility
/// server has loaded.
fn wait_node(udid: &str, matches: impl Fn(&serde_json::Value) -> bool) -> Option<(i64, String, serde_json::Value)> {
    let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let found = node_key(udid, &matches);
        if found.is_some() || std::time::Instant::now() >= until {
            return found;
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
}

/// What a failed wait saw: the app in front and each window's on-screen labels, for its message.
fn screen(udid: &str) -> String {
    fn labels(n: &serde_json::Value, out: &mut Vec<String>) {
        if let Some(label) = n["label"].as_str().filter(|_| on_screen(n)) {
            out.push(format!("{}:{label}", n["role"].as_str().unwrap_or("?")));
        }
        for c in n["children"].as_array().into_iter().flatten() {
            labels(c, out);
        }
    }
    let front = String::from_utf8_lossy(&sim(&["foreground", udid, "--json"]).stdout).trim().to_owned();
    let frame: serde_json::Value = serde_json::from_slice(&sim(&["observe", udid]).stdout).unwrap_or_default();
    let windows: Vec<String> = frame["windows"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|w| {
            let mut out = Vec::new();
            labels(&w["root"], &mut out);
            (!out.is_empty()).then(|| format!("{}: {}", w["app"].as_str().unwrap_or("?"), out.join(", ")))
        })
        .collect();
    format!("front {front}; errors {}; {}", frame["errors"], windows.join(" | "))
}

/// Whether an observe node's box is on an iPhone 17's screen (1206x2622 pixels).
fn on_screen(n: &serde_json::Value) -> bool {
    let b = &n["bounds"];
    let (x, y, w, h) = (b["x"].as_i64(), b["y"].as_i64(), b["width"].as_i64(), b["height"].as_i64());
    matches!((x, y, w, h), (Some(x), Some(y), Some(w), Some(h)) if w > 0 && h > 0 && x + w / 2 >= 0 && x + w / 2 < 1206 && y + h / 2 >= 0 && y + h / 2 < 2622)
}

/// `act` on the first on-screen node that `matches`, found again while the screen is still settling
/// (an app just launched rebuilds its tree, and a key read before that answers `stale`), for up to
/// 10 s.
fn act_until(udid: &str, matches: impl Fn(&serde_json::Value) -> bool, action: &str) -> serde_json::Value {
    let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let found = node_key(udid, |n| on_screen(n) && matches(n));
        if let Some((window, key, _)) = &found {
            let out = sim(&["act", udid, &window.to_string(), key, action]);
            let err = String::from_utf8_lossy(&out.stderr);
            // A refusal (`accepted: false`) prints its answer and exits 1 (#4190): the caller reads the answer.
            if out.status.success() || err.contains("act refused") {
                return serde_json::from_slice(&out.stdout).expect("json");
            }
            assert!(err.contains("stale"), "act {action}: {err}");
        }
        assert!(std::time::Instant::now() < until, "no node to {action}: {found:?}; {}", screen(udid));
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
}

/// [`act_until`] `action` on the node `from` matches, then wait for one `to` matches: the next page.
/// An accepted action can still go nowhere (a press that lands while the page is still moving), so
/// one whose page doesn't come is sent again, up to three times, while `from` is still on screen.
fn step(
    udid: &str,
    from: impl Fn(&serde_json::Value) -> bool,
    action: &str,
    to: impl Fn(&serde_json::Value) -> bool,
    what: &str,
) -> (serde_json::Value, (i64, String, serde_json::Value)) {
    for _ in 0..3 {
        let acted = act_until(udid, &from, action);
        assert_eq!(acted["accepted"], true, "{what}: {acted}");
        if let Some(arrived) = wait_node(udid, |n| on_screen(n) && to(n)) {
            return (acted, arrived);
        }
        if node_key(udid, |n| on_screen(n) && from(n)).is_none() {
            break;
        }
    }
    panic!("{what}: never arrived; {}", screen(udid))
}

/// `act` on iOS (#2429): Settings' General row by its key (`click`; `expect` guards it), the Text Size
/// slider stepped up and back (`increment`, `decrement`), back with `dismiss`, `stock` refused, a
/// stale key refused, and a custom action read off a home screen icon.
#[test]
fn act_runs_accessibility_actions_on_ios_nodes() {
    let Some(udid) = udid() else { return };
    let _front = front_app();
    let wait = || std::thread::sleep(std::time::Duration::from_millis(1500));
    let json = |args: &[&str]| -> serde_json::Value { serde_json::from_str(&ok(args)).expect("json") };
    sim(&["terminate", &udid, "com.apple.Preferences"]);
    ok(&["launch", &udid, "com.apple.Preferences"]);
    std::thread::sleep(std::time::Duration::from_secs(3));
    // iOS 27.2's Settings reopens on the page it was on: `dismiss` back to its root.
    let general = |n: &serde_json::Value| on_screen(n) && n["role"] == "button" && n["label"] == "General";
    // Three pages deep at most (Larger Text), and a back that lands while the page still moves can
    // go nowhere: room for each to be sent twice.
    for _ in 0..8 {
        if wait_node(&udid, general).is_some() {
            break;
        }
        act_until(&udid, |n| n["role"] == "button" && n["label"].is_string(), "dismiss");
        wait();
    }
    let (window, key, _) = wait_node(&udid, general).unwrap_or_else(|| panic!("General: {}", screen(&udid)));
    let stock = sim(&["act", &udid, &window.to_string(), &key, "click", "--backend", "stock"]);
    assert!(String::from_utf8_lossy(&stock.stderr).contains("unsupported"), "{stock:?}");
    let guarded = sim(&["act", &udid, &window.to_string(), &key, "click", "--expect", r#"{"label":"Privacy"}"#]);
    assert!(String::from_utf8_lossy(&guarded.stderr).contains("stale"), "expect guards the row: {guarded:?}");
    let (acted, _) = step(&udid, general, "click", |n| n["role"] == "button" && n["label"] == "About", "General opened");
    assert_eq!(acted["backend_used"], "native", "{acted}");
    wait();
    let gone = sim(&["act", &udid, &window.to_string(), &key, "click"]);
    assert!(String::from_utf8_lossy(&gone.stderr).contains("stale"), "{gone:?}");
    // `dismiss` (escape) goes back (a relaunch wouldn't: iOS 27.2's Settings reopens where it was).
    step(&udid, |n| n["role"] == "button" && n["label"] == "About", "dismiss", general, "back to the root");
    wait();
    // Accessibility > Display & Text Size > Larger Text, then its slider: each click is checked by
    // the next page's row. Any role: a row's button can carry its value too ("Larger Text, Off"),
    // where its text node is the label alone.
    let row = |label: &'static str| move |n: &serde_json::Value| n["label"] == label;
    step(&udid, row("Accessibility"), "click", row("Display & Text Size"), "Accessibility opened");
    wait();
    step(&udid, row("Display & Text Size"), "click", row("Larger Text"), "Display & Text Size opened");
    wait();
    step(&udid, row("Larger Text"), "click", |n| n["role"] == "slider" && n["label"].is_null(), "Larger Text opened");
    wait();
    let slider = |udid: &str| {
        wait_node(udid, |n| n["role"] == "slider" && n["label"].is_null())
            .unwrap_or_else(|| panic!("the text size slider: {}", screen(udid)))
    };
    let (window, key, before) = slider(&udid);
    let up = json(&["act", &udid, &window.to_string(), &key, "increment"]);
    assert_eq!((&up["accepted"], &up["via"]), (&serde_json::json!(true), &serde_json::json!("ax")), "{up}");
    wait();
    let (_, _, after) = slider(&udid);
    assert_ne!(before["value"], after["value"], "increment moved the slider");
    json(&["act", &udid, &window.to_string(), &key, "decrement"]);
    wait();
    assert_eq!(slider(&udid).2["value"], before["value"], "decrement moved it back");
    // SpringBoard's icons list custom actions.
    // A home press can be dropped while Settings is still animating: press again if no icon comes.
    let icon = |n: &serde_json::Value| on_screen(n) && n["role"] == "button" && n["label"] == "Settings";
    let mut found = None;
    for _ in 0..3 {
        ok(&["button", &udid, "home"]);
        wait();
        found = wait_node(&udid, icon);
        if found.is_some() {
            break;
        }
    }
    let (window, key, _) = found.unwrap_or_else(|| panic!("the Settings icon: {}", screen(&udid)));
    // The refusal is printed, then ends the command with exit 1 (#4190).
    let refused = sim(&["act", &udid, &window.to_string(), &key, "custom:no such action"]);
    assert_eq!(refused.status.code(), Some(1), "{refused:?}");
    assert!(String::from_utf8_lossy(&refused.stderr).contains("act refused"), "{refused:?}");
    let custom: serde_json::Value = serde_json::from_slice(&refused.stdout).expect("the answer is still printed");
    assert_eq!((&custom["accepted"], &custom["offered"]), (&serde_json::json!(false), &serde_json::json!(false)), "{custom}");
    assert!(custom["custom_actions"].as_array().is_some_and(|a| a.iter().any(|n| n == "Edit mode")), "{custom}");
    assert_eq!(json(&["global-action", &udid, "home"])["accepted"], true);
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

/// `logs` with `since` and `backend` (#2477): one `log show --start` through each path, a
/// `regex` keeping only matching lines, and Android's `buffer` refused.
#[test]
fn logs_since_reads_the_unified_log_by_either_backend() {
    let Some(udid) = udid() else { return };
    let mut session = sim_api::Session::default();
    let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).expect("clock").as_millis() as i64 - 30_000;
    for backend in ["native", "stock"] {
        let p = serde_json::json!({"device": udid, "since": since, "backend": backend, "regex": "SpringBoard|backboardd|com\\.apple"});
        let read = sim_api::call_method(&mut session, "logs", &p).expect("logs");
        assert_eq!(read["backend_used"], backend, "{read}");
        let lines = read["lines"].as_array().expect("lines");
        assert!(!lines.is_empty(), "{backend}: a booted device logs in 30 s");
    }
    let e = sim_api::call_method(&mut session, "logs", &serde_json::json!({"device": udid, "buffer": "crash"})).expect_err("buffer");
    assert!(e.contains("Android"), "{e}");
}

/// `privacy` (#2536): what one backend sets, both read back: granted, denied and not asked again.
#[test]
fn privacy_set_by_either_backend_reads_back_by_both() {
    let Some(udid) = udid() else { return };
    struct Restore<'a>(&'a str);
    impl Drop for Restore<'_> {
        fn drop(&mut self) {
            sim(&["privacy", self.0, "reset", "microphone", "com.apple.mobilesafari"]);
        }
    }
    let _restore = Restore(&udid);
    let mut session = sim_api::Session::default();
    let mut call = |action: &str, backend: &str| {
        let p = serde_json::json!({"device": udid, "bundle_id": "com.apple.mobilesafari", "service": "microphone", "action": action, "backend": backend});
        sim_api::call_method(&mut session, "privacy", &p).unwrap_or_else(|e| panic!("privacy {p}: {e}"))
    };
    for (sets, reads) in [("native", "stock"), ("stock", "native")] {
        for (action, state) in [("grant", "granted"), ("revoke", "denied"), ("reset", "not_determined")] {
            let set = call(action, sets);
            assert_eq!(set["backend_used"], sets, "{set}");
            for backend in [sets, reads] {
                let read = call("read", backend);
                assert_eq!(read["states"]["microphone"]["state"], state, "{action} by {sets}, read by {backend}: {read}");
            }
        }
    }
}

/// `privacy {service: notifications}` (#2470): each change reads back from SpringBoard's own file, by itself and in a
/// read of everything, for an app that isn't there yet; `simctl` can't change it.
#[test]
fn notification_authorization_is_changed_through_springboard_and_read_back() {
    let Some(udid) = udid() else { return };
    let app = "com.example.simee.e2e.notifications";
    let mut session = sim_api::Session::default();
    let mut call = |service: &str, action: &str, backend: &str| {
        let p = serde_json::json!({"device": udid, "bundle_id": app, "service": service, "action": action, "backend": backend});
        sim_api::call_method(&mut session, "privacy", &p)
    };
    for (action, state) in [("grant", "granted"), ("deny", "denied"), ("grant", "granted"), ("reset", "not_determined")] {
        let set = call("notifications", action, "native").unwrap_or_else(|e| panic!("{action}: {e}"));
        assert_eq!((&set["states"]["notifications"]["state"], &set["installed"]), (&state.into(), &false.into()), "{action}: {set}");
        for (service, backend) in [("notifications", "stock"), ("all", "native")] {
            let read = call(service, "read", backend).unwrap_or_else(|e| panic!("read {service}: {e}"));
            assert_eq!(read["states"]["notifications"]["state"], state, "{action}, read {service} by {backend}: {read}");
        }
    }
    let why = call("notifications", "grant", "stock").expect_err("simctl has no such service");
    assert!(why.contains("no service `notifications`"), "{why}");
}

/// A recording exported as MP4 (#2536): the file starts as an MP4 does and holds H.264.
#[test]
fn a_recording_exports_as_an_mp4() {
    let Some(udid) = udid() else { return };
    let mut session = sim_api::Session::default();
    let mut call =
        |method: &str, p: serde_json::Value| sim_api::call_method(&mut session, method, &p).unwrap_or_else(|e| panic!("{method} {p}: {e}"));
    let started = call("record_start", serde_json::json!({"device": udid}));
    let id = started["id"].as_str().expect("a recording id").to_owned();
    std::thread::sleep(std::time::Duration::from_secs(3));
    call("record_stop", serde_json::json!({"id": id}));
    let path = std::env::temp_dir().join(format!("simee-e2e-recording-{}.mp4", std::process::id()));
    let exported = sim_api::call_method(&mut session, "recording_export", &serde_json::json!({"id": id, "format": "mp4", "path": path}));
    let file = std::fs::read(&path);
    std::fs::remove_file(&path).ok();
    sim_api::call_method(&mut session, "recording_delete", &serde_json::json!({"id": id})).expect("deleted");
    let (exported, file) = (exported.expect("exported"), file.expect("the file"));
    assert_eq!(file.get(4..8), Some(&b"ftyp"[..]), "{exported}");
    let has = |name: &[u8]| file.windows(name.len()).any(|w| w == name);
    assert!(has(b"avc1") && has(b"moov"), "{exported}");
}

/// A page with one button that plays a 1 kHz tone for three seconds, served on a loopback port
/// until the test's process ends.
fn tone_page() -> String {
    use std::io::{Read, Write};
    const PAGE: &str = r#"<!doctype html><meta name=viewport content="width=device-width"><title>simee</title>
<button style="font-size:40px;width:90vw;height:40vh" onclick="var c=new AudioContext(),o=c.createOscillator();o.frequency.value=1000;
o.connect(c.destination);o.start();o.stop(c.currentTime+3)">Play tone</button>"#;
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("a port");
    let url = format!("http://{}/", listener.local_addr().expect("address"));
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let _ = stream.read(&mut [0; 4096]);
            let head = "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nConnection: close";
            let _ = write!(stream, "{head}\r\nContent-Length: {}\r\n\r\n{PAGE}", PAGE.len());
        }
    });
    url
}

/// A recording made with `audio` holds what an app played (#2536), and its MP4 has the sound beside
/// the picture as AAC. Safari plays the tone, on a tap: a page may not start a sound by itself.
#[test]
#[ignore = "needs macOS's permission to record audio, and ffmpeg; run with --ignored"]
fn a_recording_with_audio_exports_its_sound() {
    let Some(udid) = udid() else { return };
    let _front = front_app();
    let mut session = sim_api::Session::default();
    let mut call =
        |method: &str, p: serde_json::Value| sim_api::call_method(&mut session, method, &p).unwrap_or_else(|e| panic!("{method} {p}: {e}"));
    let button = serde_json::json!({"text": "Play tone"});
    call("open_url", serde_json::json!({"device": udid, "url": tone_page()}));
    call("wait_for", serde_json::json!({"device": udid, "for": "appear", "selector": button, "timeout_ms": 20_000}));
    let started = call("record_start", serde_json::json!({"device": udid, "audio": true, "logs": false}));
    let id = started["id"].as_str().expect("a recording id").to_owned();
    call("tap", serde_json::json!({"device": udid, "selector": button}));
    std::thread::sleep(std::time::Duration::from_secs(3));
    let stopped = call("record_stop", serde_json::json!({"id": id}));
    let path = std::env::temp_dir().join(format!("simee-e2e-audio-{}.mp4", std::process::id()));
    let exported = call("recording_export", serde_json::json!({"id": id, "format": "mp4", "path": path}));
    let file = std::fs::read(&path).expect("the file");
    std::fs::remove_file(&path).ok();
    call("recording_delete", serde_json::json!({"id": id}));
    call("terminate", serde_json::json!({"device": udid, "bundle_id": "com.apple.mobilesafari"}));
    assert_eq!((&stopped["warnings"], &exported["audio"]), (&serde_json::json!([]), &serde_json::json!(true)), "{stopped} {exported}");
    let has = |name: &[u8]| file.windows(name.len()).any(|w| w == name);
    assert!(has(b"avc1") && has(b"mp4a"), "{exported}");
}

/// A copy of a simulator that has been used is a device of its own, by either backend (#2536): its
/// apps' containers are under its own data directory, with what the template's apps had written,
/// and nothing it writes reaches the template. Makes, boots and deletes three simulators of
/// `SIMEE_E2E_UDID`'s type and runtime: minutes.
#[test]
#[ignore = "boots three new simulators; run with --ignored"]
fn a_clone_of_a_used_simulator_keeps_to_its_own_data() {
    const SAFARI: &str = "com.apple.mobilesafari";
    let Some(udid) = udid() else { return };
    let list: serde_json::Value = serde_json::from_str(&ok(&["list", "--json"])).expect("json");
    let me = list.as_array().expect("array").iter().find(|d| d["udid"] == udid.as_str()).expect("listed").clone();
    let (ty, rt) = (me["device_type_id"].as_str().expect("type"), me["runtime_id"].as_str().expect("runtime"));
    let prefix = std::env::var("SIMEE_E2E_PREFIX").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "e2e".into());
    let name = |role: &str| format!("{prefix}-{role}-{}", std::process::id());
    let template = ok(&["create", &name("template"), ty, rt]).trim().to_owned();
    let result = std::panic::catch_unwind(|| {
        ok(&["boot", &template]);
        ok(&["launch", &template, SAFARI]);
        let home = data_container(&template, SAFARI);
        std::fs::write(format!("{home}/Documents/simee-e2e"), "template").expect("written in the template");
        ok(&["shutdown", &template]);
        for backend in ["native", "stock"] {
            let p = serde_json::json!({"device": template, "name": name(backend), "backend": backend});
            let made = sim_api::call_method(&mut sim_api::Session::default(), "clone", &p).expect("clone");
            let clone = made["udid"].as_str().expect("udid").to_owned();
            ok(&["boot", &clone]);
            ok(&["launch", &clone, SAFARI]);
            let copied = data_container(&clone, SAFARI);
            assert!(copied.contains(&format!("/{clone}/data/Containers/Data/Application/")), "{backend}: {copied}");
            let note = format!("{copied}/Documents/simee-e2e");
            assert_eq!(std::fs::read_to_string(&note).expect("the template's file"), "template", "{backend}");
            std::fs::write(&note, backend).expect("written in the clone");
            let theirs = std::fs::read_to_string(format!("{home}/Documents/simee-e2e"));
            assert_eq!(theirs.expect("still there"), "template", "{backend}: a clone wrote into its template");
            ok(&["shutdown", &clone]);
        }
    });
    // By name: a clone that failed part way has no UDID here. `delete` refuses a booted device.
    for d in [template, name("native"), name("stock")] {
        let _ = sim(&["shutdown", &d]);
        let _ = sim(&["delete", &d]);
    }
    result.unwrap_or_else(|e| std::panic::resume_unwind(e));
}

/// An iPhone Duo's two rotate paths (#3055) agree: each orientation the relay names, asked for
/// through the relay and then through the sweep, leaves the lit screen showing it. Skipped on any
/// other device, and on a runtime without the hinge relay. The relay is tried first each time,
/// once a sweep's hold on SpringBoard's pose (`SWEEP_LOCK_S`) has passed.
#[test]
fn duo_rotate_paths_agree() {
    let Some(udid) = udid() else { return };
    let list: serde_json::Value = serde_json::from_str(&ok(&["list", "--json", "--booted"])).expect("json");
    let me = list.as_array().expect("array").iter().find(|d| d["udid"] == udid.as_str()).expect("listed").clone();
    if !me["device_type_id"].as_str().is_some_and(|t| t.ends_with("iPhone-Duo")) {
        return;
    }
    if sim_core::hinge_relay::refusal(me["runtime_id"].as_str().unwrap_or_default()).is_some() {
        return;
    }
    // "<orientation>\nvia <path> in <s>s, shows <orientation>"
    let shows = |via: &str, o: &str| -> (String, String) {
        let out = ok(&["rotate", &udid, "--orientation", o, "--via", via]);
        let line = out.lines().find(|l| l.starts_with("via ")).unwrap_or_else(|| panic!("no via line: {out}"));
        let path = line.split_whitespace().nth(1).unwrap_or_default().to_owned();
        (path, line.rsplit(' ').next().unwrap_or_default().to_owned())
    };
    for o in ["landscape-left", "portrait", "landscape-right", "portrait"] {
        std::thread::sleep(std::time::Duration::from_secs(sim_core::duo::SWEEP_LOCK_S));
        let relay = shows("relay", o);
        let sweep = shows("sweep", o);
        assert_eq!(relay, ("relay".to_owned(), o.to_owned()), "the relay turned to {o}");
        assert_eq!(sweep, ("sweep".to_owned(), o.to_owned()), "the sweep turned to {o}");
    }
}

/// `ctrlproxy` (#2458): CtrlProxy's XCTest runner installed, started, read and stopped by each
/// path. Needs the runner built (`scripts/ondevice-build.sh ios`) and its `.xctestrun` in
/// `SIMEE_E2E_CTRLPROXY_XCTESTRUN`; skipped without it. Native installs through CoreSimulator,
/// stock through `simctl install`; both start the runner with `xcodebuild test-without-building`
/// and read its `/health`, which names this device.
#[test]
fn ctrlproxy_installs_starts_reads_and_stops_the_runner_by_each_backend() {
    let Some(udid) = udid() else { return };
    let Some(xctestrun) = std::env::var("SIMEE_E2E_CTRLPROXY_XCTESTRUN").ok().filter(|s| !s.is_empty()) else {
        eprintln!("skipped: set SIMEE_E2E_CTRLPROXY_XCTESTRUN to the runner's .xctestrun");
        return;
    };
    let json = |args: &[&str]| -> serde_json::Value { serde_json::from_str(&ok(args)).expect("json") };
    for backend in ["native", "stock"] {
        let installed = json(&["ctrlproxy", &udid, "install", "--xctestrun", &xctestrun, "--backend", backend]);
        assert_eq!(installed["backend_used"], backend, "{installed}");
        let runner = installed["runner_bundle_id"].as_str().expect("runner id").to_owned();
        assert!(installed["installed"].as_array().expect("ids").iter().any(|id| id == runner.as_str()), "{installed}");
        let started = json(&["ctrlproxy", &udid, "start", "--xctestrun", &xctestrun, "--backend", backend]);
        assert_eq!((&started["running"], &started["backend_used"]), (&serde_json::json!(true), &serde_json::json!(backend)), "{started}");
        assert_eq!(started["device_id"].as_str().map(str::to_ascii_uppercase), Some(udid.to_ascii_uppercase()), "{started}");
        assert_eq!(started["adopted"], false, "{started}");
        let port = started["port"].as_u64().expect("port");
        let again = json(&["ctrlproxy", &udid, "start", "--xctestrun", &xctestrun, "--backend", backend]);
        assert_eq!(
            (&again["adopted"], &again["port"], &again["pid"]),
            (&serde_json::json!(true), &started["port"], &started["pid"]),
            "{again}"
        );
        let status = json(&["ctrlproxy", &udid, "status", "--backend", backend]);
        assert_eq!(
            (&status["running"], &status["installed"], status["port"].as_u64()),
            (&serde_json::json!(true), &serde_json::json!(true), Some(port)),
            "{status}"
        );
        let stopped = json(&["ctrlproxy", &udid, "stop", "--backend", backend]);
        assert_eq!(stopped["stopped"], true, "{stopped}");
        let after = json(&["ctrlproxy", &udid, "status", "--backend", backend]);
        assert_eq!((&after["running"], &after["pid"]), (&serde_json::json!(false), &serde_json::Value::Null), "{after}");
    }
}

/// The Playground fixture driven by plans (#2468, #2488), as `SimeePlanE2eTest` does on Android: one
/// that searches its list and opens what it finds, twice, and the control, whose second step names
/// an element that isn't there. Needs the app built (`scripts/ondevice-build.sh ios:fixtures`) and its
/// path in `SIMEE_E2E_IOS_PLAYGROUND`; skipped without it.
#[test]
fn a_plan_drives_the_playground_fixture_and_the_control_fails_at_its_step() {
    let Some(udid) = udid() else { return };
    let Some(app) = std::env::var("SIMEE_E2E_IOS_PLAYGROUND").ok().filter(|s| !s.is_empty()) else {
        eprintln!("skipped: set SIMEE_E2E_IOS_PLAYGROUND to Playground.app");
        return;
    };
    let _front = front_app();
    let plans = concat!(env!("CARGO_MANIFEST_DIR"), "/../../ondevice/ios/Playground/test-plans");
    let mut session = sim_api::Session::default();
    let mut call =
        |method: &str, p: serde_json::Value| sim_api::call_method(&mut session, method, &p).unwrap_or_else(|e| panic!("{method}: {e}"));
    call("install", serde_json::json!({"device": udid, "path": app}));
    let params = serde_json::json!({"query": "networking", "title": "Networking Best Practices", "duration": "12:55"});
    for _ in 0..2 {
        let run =
            call("plan_run", serde_json::json!({"device": udid, "plan": format!("{plans}/playground-discover.yaml"), "params": params}));
        assert_eq!(run["status"], "passed", "{run}");
        let steps = run["steps"].as_array().expect("steps");
        assert_eq!(steps.len(), 11, "{run}");
        assert!(steps.iter().all(|s| s["status"] == "passed"), "{run}");
    }
    let run = call("plan_run", serde_json::json!({"device": udid, "plan": format!("{plans}/playground-missing.yaml")}));
    assert_eq!(run["status"], "failed", "{run}");
    let steps: Vec<_> = run["steps"].as_array().expect("steps").iter().map(|s| (s["tool"].as_str(), s["status"].as_str())).collect();
    assert_eq!(steps, [(Some("launchApp"), Some("passed")), (Some("tapOn"), Some("failed"))], "{run}");
}

/// `app_info` on a system app (#3188): Settings lives under the runtime root, not in a bundle
/// container, and the native path finds it there with the same answer stock gives (the
/// `parity_ignored` fields left out).
#[test]
fn app_info_reads_a_system_app_natively_as_stock_does() {
    let Some(udid) = udid() else { return };
    let mut session = sim_api::Session::default();
    let read = |session: &mut sim_api::Session, backend: &str| -> serde_json::Value {
        let p = serde_json::json!({"device": udid, "bundle_id": "com.apple.Preferences", "backend": backend});
        let info = sim_api::call_method(session, "app_info", &p).unwrap_or_else(|e| panic!("app_info {backend}: {e}"));
        assert_eq!(info["backend_used"], backend, "{info}");
        info
    };
    let native = read(&mut session, "native");
    let stock = read(&mut session, "stock");
    let diffs = sim_core::backend::parity_diff(&native, &stock, sim_api::backend::parity_ignored("app_info"));
    assert!(diffs.is_empty(), "native and stock differ: {diffs:?}\nnative {native}\nstock {stock}");
}

/// `system_alert` on SpringBoard's location prompt (#2449), which Maps raises when it launches with
/// the permission not asked: read as a location alert, denied and then accepted by kind, and the
/// permission reads back as answered.
#[test]
fn system_alert_answers_the_location_prompt_both_ways() {
    let Some(udid) = udid() else { return };
    let _front = front_app();
    let mut session = sim_api::Session::default();
    let app = "com.apple.Maps";
    struct Restore<'a>(&'a str);
    impl Drop for Restore<'_> {
        fn drop(&mut self) {
            sim(&["terminate", self.0, "com.apple.Maps"]);
            sim(&["privacy", self.0, "reset", "location", "com.apple.Maps"]);
            sim(&["button", self.0, "home"]);
        }
    }
    // One an earlier run left would be answered in place of Maps' own.
    refuse_prompt(&udid);
    let _restore = Restore(&udid);
    let mut call =
        |method: &str, p: serde_json::Value| sim_api::call_method(&mut session, method, &p).unwrap_or_else(|e| panic!("{method} {p}: {e}"));
    for (press, state) in [("deny", "denied"), ("accept", "granted")] {
        call("terminate", serde_json::json!({"device": udid, "bundle_id": app}));
        call("privacy", serde_json::json!({"device": udid, "bundle_id": app, "service": "location", "action": "reset"}));
        call("launch", serde_json::json!({"device": udid, "bundle_id": app}));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        loop {
            let read = call("system_alert", serde_json::json!({"device": udid}));
            if read["alert"]["kind"] == "location" {
                break;
            }
            // Another prompt (contacts, notifications) can come first: refuse it.
            if read["alert"]["kind"] == "permission" {
                call("system_alert", serde_json::json!({"device": udid, "press": "deny"}));
            }
            assert!(std::time::Instant::now() < deadline, "no location prompt: {read}");
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
        let pressed = call("system_alert", serde_json::json!({"device": udid, "press": press}));
        assert_eq!(pressed["backend_used"], "native", "{pressed}");
        std::thread::sleep(std::time::Duration::from_secs(1));
        let after = call("system_alert", serde_json::json!({"device": udid}));
        assert_ne!(after["alert"]["kind"], "location", "the prompt was answered: {after}");
        let read = call("privacy", serde_json::json!({"device": udid, "bundle_id": app, "service": "location", "action": "read"}));
        assert_eq!(read["states"]["location"]["state"], state, "{press}: {read}");
    }
}

/// `add_media` by either backend answers what the Photos library took (#5590): the same file is a
/// new asset in each call, and a valid video in a codec the simulator can't read is said not to be there. That
/// video used to end the simee process: CoreSimulator throws for it.
#[test]
fn add_media_says_which_files_the_library_took() {
    let Some(udid) = udid() else { return };
    let mut session = sim_api::Session::default();
    let fixture = |name: &str| format!("{}/../../crates/sim-camera/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
    let (h264, vp9) = (fixture("clip-64x48.mp4"), fixture("clip-vp9-64x48.mp4"));
    let mut seen = std::collections::HashSet::new();
    for backend in ["native", "stock"] {
        let mut add = |paths: &[&String]| {
            let p = serde_json::json!({"device": udid, "paths": paths, "backend": backend});
            sim_api::call_method(&mut session, "add_media", &p)
        };
        let got = add(&[&vp9, &h264, &h264]).unwrap_or_else(|e| panic!("{backend}: {e}"));
        let indexed: Vec<_> = got["added"].as_array().expect("added").iter().map(|a| a["indexed"].clone()).collect();
        assert_eq!(indexed, [false, true, true], "{backend}: {got}");
        let id = got["added"][1]["asset_id"].as_str().expect("asset_id").to_owned();
        assert_eq!(got["added"][2]["asset_id"], id.as_str(), "{backend}: one path, one asset: {got}");
        assert!(id.ends_with("/L0/001") && seen.insert(id), "{backend}: a new asset: {got}");
        assert!(got["added"][0]["reason"].as_str().is_some_and(|r| r.contains("codec")), "{backend}: {got}");
        let e = add(&[&vp9]).expect_err("a call that adds nothing is an error");
        assert!(e.contains("No file was added"), "{backend}: {e}");
    }
}

/// `crash_app` right after `launch` (#3188): it needs only the app's pid, so the stock path no
/// longer fails when the front app can't be told yet. Five launches and crashes by stock, then
/// one native; each one crashed the pid it named, and the report it names, if any, still exists.
/// Maps' location is denied first: on a new device its first launch asks for it, and the alert
/// outlives the crashed app and covers the screen for the tests after this one.
#[test]
fn crash_app_crashes_an_app_right_after_launch_by_either_backend() {
    let Some(udid) = udid() else { return };
    let _front = front_app();
    let mut session = sim_api::Session::default();
    let app = "com.apple.Maps";
    // Puts Maps' location permission back to "not asked" and leaves SpringBoard in front, even
    // when an assertion below fails.
    struct Restore<'a>(&'a str);
    impl Drop for Restore<'_> {
        fn drop(&mut self) {
            sim(&["privacy", self.0, "reset", "location", "com.apple.Maps"]);
            sim(&["button", self.0, "home"]);
        }
    }
    let _restore = Restore(&udid);
    ok(&["privacy", &udid, "revoke", "location", app]);
    for backend in ["stock", "stock", "stock", "stock", "stock", "native"] {
        let launched = sim_api::call_method(&mut session, "launch", &serde_json::json!({"device": udid, "bundle_id": app}))
            .unwrap_or_else(|e| panic!("launch: {e}"));
        let p = serde_json::json!({"device": udid, "bundle_id": app, "backend": backend, "timeout_ms": 60_000});
        let c = sim_api::call_method(&mut session, "crash_app", &p).unwrap_or_else(|e| panic!("crash_app {backend}: {e}"));
        assert_eq!((&c["crashed"], &c["backend_used"]), (&serde_json::json!(true), &serde_json::json!(backend)), "{c}");
        assert!(c["pid"].as_i64().is_some_and(|p| p > 0), "{c}");
        if let Some(pid) = launched.get("pid").and_then(serde_json::Value::as_i64) {
            assert_eq!(c["pid"].as_i64(), Some(pid), "crashed the launched process: {c}");
        }
        if let Some(report) = c["report"].as_str() {
            assert!(std::path::Path::new(report).exists(), "{report} is gone: {c}");
        }
    }
}

/// Two apps crash on one simulator (#5588): `crash_reports` keeps each one's report apart by
/// `bundle_id`, as paths and with `details`, and without it lists both.
#[test]
fn crash_reports_tells_two_crashed_apps_apart() {
    let Some(udid) = udid() else { return };
    let _front = front_app();
    let mut session = sim_api::Session::default();
    let mut call = |method: &str, mut p: serde_json::Value| {
        p["device"] = serde_json::json!(udid);
        sim_api::call_method(&mut session, method, &p).unwrap_or_else(|e| panic!("{method} {p}: {e}"))
    };
    let apps = ["com.apple.Preferences", "com.apple.mobilesafari"];
    let crashed = apps.map(|app| {
        call("launch", serde_json::json!({"bundle_id": app}));
        let c = call("crash_app", serde_json::json!({"bundle_id": app, "timeout_ms": 60_000}));
        (app, c["pid"].as_u64().expect("pid"))
    });
    let mut paths = Vec::new();
    for (app, pid) in crashed {
        // macOS files a report seconds after the crash, more on a loaded Mac.
        let waited = call("crash_reports", serde_json::json!({"bundle_id": app, "details": true, "wait_ms": 60_000}));
        assert_eq!(waited["pending"], false, "{app} {pid}: {waited}");
        assert!(waited["details"].as_array().is_some_and(|d| d.iter().any(|e| e["pid"] == pid)), "{app} {pid}: {waited}");
        let entries = call("crash_reports", serde_json::json!({"bundle_id": app, "details": true}));
        let entries = entries.as_array().expect("entries");
        assert!(entries.iter().all(|e| e["package"] == app), "{app}: {entries:?}");
        let ours = entries.iter().find(|e| e["pid"] == pid).unwrap_or_else(|| panic!("no report of {app} {pid}: {entries:?}"));
        for key in ["at", "tag", "process", "path"] {
            assert!(ours[key].is_string(), "{key}: {ours}");
        }
        let plain = call("crash_reports", serde_json::json!({"bundle_id": app}));
        let listed: Vec<_> = entries.iter().map(|e| e["path"].clone()).collect();
        assert_eq!(plain, serde_json::json!(listed), "both forms list the same reports");
        paths.push(ours["path"].clone());
    }
    let whole = call("crash_reports", serde_json::json!({}));
    let details = call("crash_reports", serde_json::json!({"details": true}));
    for path in &paths {
        assert!(whole.as_array().is_some_and(|w| w.contains(path)), "{path} in {whole}");
        assert!(details.as_array().is_some_and(|d| d.iter().any(|e| &e["path"] == path)), "{path} in {details}");
    }
}

/// Every network, Wi-Fi, cellular and battery name `status_bar` takes puts the override in place that
/// `simctl status_bar override` puts there for the same name (#4850), as `simctl` lists them.
#[test]
fn status_bar_sets_what_simctl_sets_for_every_name() {
    let Some(udid) = udid() else { return };
    let simctl = |args: &[&str]| -> String {
        let out = Command::new("xcrun").args(["simctl", "status_bar", &udid]).args(args).output().expect("simctl");
        assert!(out.status.success(), "simctl status_bar {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    let names: [(&str, &str, &[&str]); 4] = [
        ("data_network", "--dataNetwork", &["hide", "wifi", "3g", "4g", "lte", "lte-a", "lte+", "5g", "5g+", "5g-uwb", "5g-uc"]),
        ("wifi_mode", "--wifiMode", &["searching", "failed", "active"]),
        ("cellular_mode", "--cellularMode", &["notSupported", "searching", "failed", "active"]),
        ("battery_state", "--batteryState", &["charging", "charged", "discharging"]),
    ];
    let mut wrong = Vec::new();
    for (param, flag, values) in names {
        for value in values {
            simctl(&["clear"]);
            ok(&["call", "--in-process", "status_bar", &serde_json::json!({"device": udid, param: value}).to_string()]);
            let ours = simctl(&["list"]);
            simctl(&["clear"]);
            simctl(&["override", flag, value]);
            let theirs = simctl(&["list"]);
            if ours != theirs {
                wrong.push(format!("{param} {value}:\nsimee {ours}\nsimctl {theirs}"));
            }
        }
    }
    simctl(&["clear"]);
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// `wake_and_unlock` with no wait after a lock leaves the device unlocked (#4853): it used to read
/// "unlocked" from a device about to lock.
#[test]
fn wake_and_unlock_right_after_a_lock_stays_unlocked() {
    let Some(udid) = udid() else { return };
    let _front = front_app();
    ok(&["button", &udid, "lock"]);
    let r = ok(&["call", "--in-process", "wake_and_unlock", &serde_json::json!({"device": udid}).to_string()]);
    let r: serde_json::Value = serde_json::from_str(&r).expect("json");
    assert_eq!((&r["unlocked"], &r["was_locked"]), (&serde_json::json!(true), &serde_json::json!(true)), "{r}");
    std::thread::sleep(std::time::Duration::from_secs(5));
    let f: serde_json::Value = serde_json::from_str(&ok(&["foreground", &udid, "--json"])).expect("json");
    assert_eq!((&f["locked"], &f["screen_on"]), (&serde_json::json!(false), &serde_json::json!(true)), "{f}");
}

/// `notifications` and `notification` (#2471) on what the Playground posts: a plain notification and a message (a
/// communication notification: a donated `INSendMessageIntent`, its sender's name and avatar, a Reply action). Each is listed,
/// found, opened by a tap and dismissed, the reply reaches the app, and `clear_all` for one app leaves another's. The first post
/// asks for the notification permission, which stays granted: iOS takes it back only with the app. Not checked here: that the
/// avatar is drawn, which a person looks at (ondevice/ios/FIXTURES.md).
///
/// `SIMEE_E2E_UDID=<udid> cargo nextest run -p simee --test e2e --run-ignored all playground_notifications_are`
#[test]
#[ignore = "needs a booted iPhone or iPad with the Playground installed, and grants it notifications"]
fn playground_notifications_are_found_opened_answered_and_cleared() {
    use serde_json::{Value, json};
    const APP: &str = "dev.jasonpearson.automobile.Playground";
    const OTHER: &str = "com.apple.MobileSMS";
    let Some(udid) = udid() else { return };
    let _front = front_app();
    if !ok(&["apps", &udid]).contains(APP) {
        eprintln!("skipped: the Playground isn't installed (scripts/ondevice-build.sh ios:fixtures)");
        return;
    }
    struct Restore(String);
    impl Drop for Restore {
        fn drop(&mut self) {
            let mut session = sim_api::Session::default();
            let mut call = |method: &str, mut p: Value| {
                p["device"] = json!(self.0);
                sim_api::call_method(&mut session, method, &p).ok()
            };
            call("launch", json!({"bundle_id": APP, "restart": false}));
            call("tap", json!({"selector": {"elementId": "notifications_clear"}, "search_ms": 3000}));
            call("terminate", json!({"bundle_id": APP}));
            call("notification", json!({"action": "dismiss", "bundle_id": OTHER, "title": "simee e2e", "timeout_ms": 0}));
            call("button", json!({"button": "home"}));
        }
    }
    let mut session = sim_api::Session::default();
    let mut call = |method: &str, mut p: Value| {
        p["device"] = json!(udid);
        sim_api::call_method(&mut session, method, &p).unwrap_or_else(|e| panic!("{method} {p}: {e}"))
    };
    let shows = |call: &mut dyn FnMut(&str, Value) -> Value, text: &str| {
        let seen = call("wait_for", json!({"for": "text_equals", "text": text, "timeout_ms": 10_000}));
        assert_eq!(seen["matched"], true, "{text}: {seen}");
    };
    // Notification Center is closed with Home, so the app comes back to the front for each post.
    let front = |call: &mut dyn FnMut(&str, Value) -> Value| call("launch", json!({"bundle_id": APP, "restart": false}));
    let post = |call: &mut dyn FnMut(&str, Value) -> Value, kind: &str| {
        front(call);
        call("tap", json!({"selector": {"elementId": format!("notifications_post_{kind}")}, "search_ms": 10_000}));
        shows(call, &format!("Posted: {kind}"));
    };
    let mine = |action: &str, title: &str| json!({"action": action, "bundle_id": APP, "title": title});
    let listed = |call: &mut dyn FnMut(&str, Value) -> Value| {
        call("notifications", json!({"bundle_id": APP}))["notifications"].as_array().expect("a list").clone()
    };

    let env = json!({"PLAYGROUND_INITIAL_TAB": "demos", "PLAYGROUND_DEEP_LINK": "notifications"});
    call("launch", json!({"bundle_id": APP, "restart": true, "env": env}));
    let _restore = Restore(udid.clone());
    // The app's first launch on a new simulator takes a while on a busy host.
    let up = call("wait_for", json!({"selector": {"elementId": "notifications_clear"}, "timeout_ms": 60_000}));
    assert_eq!(up["matched"], true, "{up}");
    call("tap", json!({"selector": {"elementId": "notifications_clear"}}));
    call("tap", json!({"selector": {"elementId": "notifications_post_plain"}, "search_ms": 10_000}));
    // So does the permission prompt.
    let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while call("wait_for", json!({"for": "text_equals", "text": "Posted: plain", "timeout_ms": 500}))["matched"] != true {
        if call("system_alert", json!({}))["alert"]["kind"] == "permission" {
            call("system_alert", json!({"press": "accept"}));
        }
        assert!(std::time::Instant::now() < until, "nothing was posted: {}", screen(&udid));
    }
    let list = listed(&mut call);
    assert_eq!((list.len(), &list[0]["title"], &list[0]["text"]), (1, &json!("Build finished"), &json!("All checks passed")), "{list:?}");
    call("notification", mine("tap", "Build finished"));
    shows(&mut call, "Opened: plain");

    post(&mut call, "message");
    let found = call("notification", mine("find", "Ada"));
    let n = &found["notification"];
    assert_eq!((&n["title"], &n["text"], &n["bundle_id"]), (&json!("Ada"), &json!("Lunch at noon?"), &json!(APP)), "{found}");
    let mut reply = mine("reply", "Ada");
    reply["reply"] = json!("At noon");
    let sent = call("notification", reply);
    // Its only action, so the field opens with no Reply button to press.
    assert_eq!(sent["notification"]["title"], "Ada", "{sent}");
    front(&mut call);
    shows(&mut call, "Reply: At noon");
    post(&mut call, "message");
    call("notification", mine("tap", "Ada"));
    shows(&mut call, "Opened: message");
    post(&mut call, "message");
    call("notification", mine("dismiss", "Ada"));
    assert_eq!(listed(&mut call), Vec::<Value>::new());

    call("notification_post", json!({"bundle_id": OTHER, "title": "simee e2e", "text": "another app's"}));
    post(&mut call, "plain");
    post(&mut call, "message");
    let cleared = call("notification", json!({"action": "clear_all", "bundle_id": APP}));
    assert_eq!(cleared["cleared"].as_array().map(Vec::len), Some(2), "{cleared}");
    assert_eq!(listed(&mut call), Vec::<Value>::new());
    call("notification", json!({"action": "find", "bundle_id": OTHER, "title": "simee e2e"}));
}

/// Keys (#5632), the feed and the wait (#5630) and a locked device (#5633), on pushes to an app every simulator has. Of
/// four that read the same in two threads, each dismissal takes the one its key names. Leaves none of its own.
///
/// `SIMEE_E2E_UDID=<udid> cargo test -p simee --test e2e -- --ignored --nocapture ios_notifications_are_told_apart`
#[test]
#[ignore = "needs a booted iPhone or iPad, and locks and unlocks it"]
fn ios_notifications_are_told_apart_by_key_and_listed_while_locked() {
    use serde_json::{Value, json};
    const APP: &str = "com.apple.MobileSMS";
    let Some(udid) = udid() else { return };
    let _front = front_app();
    let mut session = sim_api::Session::default();
    let mut try_call = |method: &str, mut p: Value| {
        p["device"] = json!(udid);
        sim_api::call_method(&mut session, method, &p)
    };
    let mut call = |method: &str, p: Value| try_call(method, p.clone()).unwrap_or_else(|e| panic!("{method} {p}: {e}"));
    const TITLE: &str = "simee e2e key";
    let clear = json!({"action": "clear_all", "bundle_id": APP, "title": TITLE, "unlock": true});
    call("notification", clear.clone());
    let push = |call: &mut dyn FnMut(&str, Value) -> Value, thread: &str| {
        let aps = json!({"alert": {"title": TITLE, "body": "Same"}, "thread-id": thread});
        call("push", json!({"bundle_id": APP, "payload": {"aps": aps}}));
    };
    let mine = |call: &mut dyn FnMut(&str, Value) -> Value| -> Vec<(String, String)> {
        let list = call("notifications", json!({"bundle_id": APP}));
        let of = |n: &Value, k: &str| n[k].as_str().unwrap_or_default().to_owned();
        let all = list["notifications"].as_array().expect("a list").iter();
        all.filter(|n| n["title"] == TITLE).map(|n| (of(n, "key"), of(n, "thread"))).collect()
    };
    let start = call("notifications_watch", json!({}))["cursor"].clone();
    for thread in ["a", "a", "b", "a"] {
        push(&mut call, thread);
    }
    let arrived = call("notification", json!({"action": "wait", "cursor": start, "title": TITLE}));
    assert_eq!(arrived["notification"]["text"], "Same", "{arrived}");
    // The third push may still be on its way to the store.
    let mut left = Vec::new();
    for _ in 0..20 {
        left = mine(&mut call);
        if left.len() == 4 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert_eq!((left.len(), &mine(&mut call)), (4, &left), "listed twice with the same keys");
    // The middle one of three in a stack, then the other thread's.
    for wanted in [left.iter().filter(|(_, thread)| thread == "a").nth(1).cloned(), left.iter().find(|(_, t)| t == "b").cloned()] {
        let wanted = wanted.expect("posted");
        call("notification", json!({"action": "dismiss", "key": wanted.0}));
        left.retain(|n| *n != wanted);
        assert_eq!(mine(&mut call), left, "only {} went", wanted.0);
    }

    call("button", json!({"button": "lock"}));
    let cursor = call("notifications_watch", json!({}))["cursor"].clone();
    push(&mut call, "a");
    let got = call("notifications_watch", json!({"cursor": cursor, "wait_ms": 5000}));
    assert_eq!((&got["added"][0]["title"], &got["added"][0]["again"]), (&json!(TITLE), &json!(false)), "{got}");
    let key = got["added"][0]["key"].clone();
    call("notification", json!({"action": "find", "key": key}));
    let out = call("notification", json!({"action": "dismiss", "key": key, "unlock": true}));
    assert_eq!(out["locked"], true, "{out}");
    assert_eq!(mine(&mut call), left);
    let out = call("notification", clear);
    assert_eq!((out["cleared"].as_array().map(Vec::len), mine(&mut call)), (Some(left.len()), Vec::new()), "{out}");
}
