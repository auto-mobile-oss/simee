//! The whole path with a fake adb and a fake DHU (a shell script): `car_start`, the car display
//! on `screen`, `screenshot`, `tap` and `swipe`, `vehicle`, `car_stop`.

use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_android::testing::{FakeAdb, FakeEmulator, fake_adb, fake_emulator, write_script};

use crate::methods::{Session, call};

const FAKE_DHU: &str = r#"d="$(dirname "$0")"
echo "$*" > "$d/dhu.argv"
while read -r line; do
  echo "$line" >> "$d/dhu.lines"
  case "$line" in
"screenshot "*) cp "$d/shot.png" "${line#screenshot }";;
  esac
done
"#;

struct Fixture {
    s: Session,
    root: sim_core::scratch::Scratch,
    adb: FakeAdb,
    _emulator: FakeEmulator,
}

/// A running AVD `phone` with the fake adb; the DHU is installed only with `dhu`.
fn fixture(tag: &str, dhu: bool) -> Fixture {
    let root = sim_core::scratch::Scratch::short(&format!("sa-car-{tag}"));
    let image = root.join("sdk/system-images/android-36/google_apis/x86_64");
    std::fs::create_dir_all(&image).expect("image dir");
    std::fs::write(image.join("system.img"), b"s").expect("system.img");
    std::fs::write(image.join("source.properties"), "AndroidVersion.ApiLevel=36\nSystemImage.TagId=google_apis\n").expect("props");
    let mut android = sim_android::Android::new(emu_avd::Env { sdk_root: Some(root.join("sdk")), avd_home: root.join("avd") });
    android.running_dir = Some(root.join("running"));
    android.create("phone", "system-images;android-36;google_apis;x86_64", None).expect("create");
    let adb = fake_adb(&android);
    let emulator = fake_emulator(&android, "phone");
    if dhu {
        let auto = root.join("sdk/extras/google/auto");
        std::fs::create_dir_all(&auto).expect("auto dir");
        let png =
            sim_core::frame::encode_png(&sim_core::frame::Frame { width: 1280, height: 720, rgba: vec![5; 1280 * 720 * 4] }).expect("png");
        std::fs::write(auto.join("shot.png"), png).expect("png");
        write_script(&auto.join("desktop-head-unit"), FAKE_DHU);
        // A headless start on Linux runs the DHU on a private X server: a fake that reports a display.
        let xvfb = auto.join("Xvfb");
        write_script(&xvfb, "echo 321\nexec 1>/dev/null\nwhile :; do sleep 1; done\n");
        android.xserver = Some(sim_android::dhu::Xserver::Program(xvfb));
    }
    Fixture { s: Session::with_android(android), root, adb, _emulator: emulator }
}

fn run(f: &mut Fixture, method: &str, mut p: Value) -> Result<Value, String> {
    p["device"] = json!("phone");
    p["platform"] = json!("android");
    call(&mut f.s, method, &p)
}

fn lines(path: &Path, n: usize) -> Vec<String> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let text = std::fs::read_to_string(path).unwrap_or_default();
        let all: Vec<String> = text.lines().map(str::to_owned).collect();
        if all.len() >= n || Instant::now() > deadline {
            return all;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn the_methods_are_android_only_and_listed() {
    let help = call(&mut Session::default(), "help", &json!({"full": true})).expect("help");
    for method in ["car_start", "car_stop"] {
        let row = help.as_array().and_then(|a| a.iter().find(|x| x["method"] == method)).expect(method);
        assert_eq!(row["platforms"], json!(["android"]), "{method}");
    }
}

#[test]
fn car_start_says_what_is_missing() {
    let mut f = fixture("missing", false);
    let err = run(&mut f, "car_start", json!({})).expect_err("no DHU");
    assert!(err.contains("Desktop Head Unit isn't installed") && err.contains("emu -provision-dhu"), "{err}");
    std::fs::remove_dir_all(&f.root).ok();

    let mut f = fixture("missing2", true);
    let err = run(&mut f, "car_start", json!({})).expect_err("no Android Auto");
    assert!(err.contains("Android Auto isn't installed on phone") && err.contains("com.google.android.projection.gearhead"), "{err}");
    f.adb.android_auto(Some("5.2.1"));
    let err = run(&mut f, "car_start", json!({})).expect_err("too old");
    assert!(err.contains("Android Auto 5.2.1 on phone is too old") && err.contains("6.0 or newer"), "{err}");
    f.adb.android_auto(Some("14.2.640004-rc"));
    let err = run(&mut f, "car_start", json!({})).expect_err("no server");
    assert!(
        err.contains("no head unit server is running on phone") && err.contains("5277") && err.contains("Start head unit server"),
        "{err}"
    );
    assert!(!f.adb.calls().iter().any(|c| c.starts_with("forward")), "nothing is forwarded before the checks pass: {:?}", f.adb.calls());
    assert_eq!(run(&mut f, "car_stop", json!({})).expect_err("none"), "no head unit is running for this device (nothing to stop)");
    let err = run(&mut f, "screenshot", json!({"display": "car"})).expect_err("none");
    assert_eq!(err, "no head unit is running for this device: start one with `car_start`");
    std::fs::remove_dir_all(&f.root).ok();
}

#[test]
fn a_whole_session_with_a_fake_dhu() {
    sim_api_android::android_car::TEST_STARTUP.with(|t| t.set(Some(Duration::from_millis(50))));
    let mut f = fixture("whole", true);
    f.adb.android_auto(Some("14.2.640004-rc"));
    f.adb.head_unit_server(true);
    let started =
        run(&mut f, "car_start", json!({"input": "hybrid", "resolution": "800x480", "dpi": 200, "headless": true})).expect("start");
    let port = started["forward_port"].as_u64().expect("port");
    assert_eq!(
        (started["resolution"].as_str(), started["dpi"].as_u64(), started["input"].as_str(), started["headless"].as_bool()),
        (Some("800x480"), Some(200), Some("hybrid"), Some(true))
    );
    assert!(started["pid"].as_u64().is_some() && started["serial"].as_str().is_some_and(|s| s.starts_with("emulator-")), "{started}");
    // The phone's own console holds the redirect (#2336); adb's forward table is untouched.
    assert_eq!(started["forward"], "console_redir");
    assert!(started.get("redir_fallback").is_none(), "{started}");
    assert!(f._emulator.console.lock().expect("console").contains(&format!("redir add tcp:{port}:5277")));
    assert!(!f.adb.calls().iter().any(|c| c.starts_with("forward")), "{:?}", f.adb.calls());
    let auto = f.root.join("sdk/extras/google/auto");
    assert!(lines(&auto.join("dhu.argv"), 1)[0].starts_with(&format!("--adb={port} -i hybrid -c ")));
    assert!(run(&mut f, "car_start", json!({})).expect_err("twice").contains("already running"));

    // The car display is its own screen: its size, its PNG, its taps.
    assert_eq!(run(&mut f, "screen", json!({"display": "car"})), Ok(json!({"width": 800, "height": 480})));
    let shot = run(&mut f, "screenshot", json!({"display": "car"})).expect("screenshot");
    assert_eq!((shot["width"].as_u64(), shot["height"].as_u64()), (Some(1280), Some(720)));
    assert!(shot["png"].is_string(), "{shot}");
    let path = f.root.join("car.png");
    let shot = run(&mut f, "screenshot", json!({"display": "carplay", "path": path})).expect("to path");
    assert_eq!(shot["path"], json!(path));
    assert!(path.is_file());
    assert_eq!(run(&mut f, "tap", json!({"x": 400, "y": 240.4, "display": "car"})), Ok(Value::Null));
    assert_eq!(run(&mut f, "swipe", json!({"x1": 10, "y1": 20, "x2": 700, "y2": 20, "display": "car"})), Ok(Value::Null));
    let err = run(&mut f, "tap", json!({"x": 900, "y": 1, "display": "car"})).expect_err("off screen");
    assert!(err.contains("off the 800x480 car display"), "{err}");
    let err = run(&mut f, "tap", json!({"x": -1, "y": 1, "display": "car"})).expect_err("negative");
    assert!(err.contains("must be a pixel"), "{err}");
    let err = run(&mut f, "button", json!({"button": "home", "display": "car"})).expect_err("not a car method");
    assert!(err.contains("works with screen, screenshot, tap and swipe, not `button`"), "{err}");

    // `vehicle` goes to the DHU while it runs.
    for (property, value) in [("speed", json!(12.5)), ("gear", json!("drive")), ("night", json!(true)), ("parking-brake", json!(false))] {
        assert_eq!(run(&mut f, "vehicle", json!({"property": property, "value": value})), Ok(Value::Null), "{property}");
    }
    let err = run(&mut f, "vehicle", json!({"property": "fuel", "value": 1})).expect_err("unmapped");
    assert!(err.contains("speed, gear, night, parking-brake"), "{err}");
    assert!(run(&mut f, "vehicle", json!({})).expect_err("no property").contains("give the `property` to set"));
    assert!(run(&mut f, "vehicle", json!({"property": "speed"})).expect_err("no value").contains("can't read one"));

    let sent = lines(&auto.join("dhu.lines"), 8);
    assert!(sent[0].starts_with("screenshot ") && sent[1].starts_with("screenshot "), "{sent:?}");
    assert_eq!(sent[2..], ["tap 400 240", "swipe 10 20 700 20", "speed 12.5", "gear drive", "night", "parking_brake off"], "{sent:?}");

    let stopped = run(&mut f, "car_stop", json!({})).expect("stop");
    assert_eq!((stopped["was_running"].as_bool(), stopped["forward_removed"].as_bool()), (Some(true), Some(true)));
    assert!(f._emulator.console.lock().expect("console").contains(&format!("redir del tcp:{port}")));
    assert!(!f.adb.calls().iter().any(|c| c.starts_with("forward")), "{:?}", f.adb.calls());
    assert!(run(&mut f, "tap", json!({"x": 1, "y": 1, "display": "car"})).expect_err("stopped").contains("no head unit is running"));
    // Without a head unit, `vehicle` is the HAL's again (and a phone has none).
    assert!(run(&mut f, "vehicle", json!({"property": "speed", "value": 1})).expect_err("HAL").contains("vehicle HAL"));
    std::fs::remove_dir_all(&f.root).ok();
}
