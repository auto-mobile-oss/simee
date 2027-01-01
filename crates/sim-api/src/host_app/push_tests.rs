use std::collections::BTreeMap;

use sim_core::apk_check::testing::apk;
use sim_core::axml::testing::Value as Attr;
use sim_core::scratch::Scratch;

use super::*;

const PIXEL: &str = "system-images;android-36;google_apis;arm64-v8a";
const IPHONE: &str = "com.apple.CoreSimulator.SimRuntime.iOS-26-5";

/// Devices that answer as told and keep what they were asked.
#[derive(Default)]
struct Fake {
    devices: Vec<Value>,
    answers: BTreeMap<&'static str, Result<Value, String>>,
    asked: Vec<(String, Value)>,
}

impl Fake {
    fn with(devices: &[(&str, Platform, &str, &str)]) -> Fake {
        let row = |&(id, platform, runtime, state): &(&str, Platform, &str, &str)| {
            json!({"udid": id, "name": format!("The {id}"), "state": state, "runtime_id": runtime, "device_type_id": "t", "available": true,
                "platform": platform, "form_factor": "phone", "sub_platform": null, "lease": null})
        };
        let answers = [
            ("apk_check", json!({"findings": [{"severity": "may_fail", "message": "maybe"}]})),
            ("launch", json!({"pid": 7, "activity": "com.example.app/.Main"})),
        ];
        Fake { devices: devices.iter().map(row).collect(), answers: answers.map(|(m, v)| (m, Ok(v))).into(), asked: Vec::new() }
    }

    /// The methods that reached a device.
    fn did(&self) -> Vec<&str> {
        self.asked.iter().map(|(m, _)| m.as_str()).filter(|m| *m != "devices").collect()
    }
}

impl Methods for Fake {
    fn call(&mut self, method: &str, p: &Value) -> Result<Value, String> {
        self.asked.push((method.to_owned(), p.clone()));
        if method == "devices" {
            return Ok(self.devices.iter().filter(|d| d["platform"] == p["platform"]).cloned().collect());
        }
        self.answers.get(method).cloned().unwrap_or(Ok(Value::Null))
    }

    fn resolve(&mut self, p: &Value) -> Result<(Platform, String), String> {
        let found = self.devices.iter().find(|d| d["udid"] == p["device"]).ok_or("no such device")?;
        let platform = if found["platform"] == "ios" { Platform::Ios } else { Platform::Android };
        Ok((platform, found["udid"].as_str().expect("an id").to_owned()))
    }
}

/// An app that runs on iOS 26 and later.
fn ios(path: &Path, version: &str) -> Result<String, String> {
    let major: u32 = version.split('.').next().and_then(|v| v.parse().ok()).expect("a version");
    if major < 26 {
        Err(format!("{}: it needs iOS 26 or newer, and this run is on iOS {version}", path.display()))
    } else {
        Ok("com.example.ios".into())
    }
}

/// An APK for API 30 and later, with a library for `abi`.
fn an_apk(dir: &Scratch, abi: &str) -> String {
    let attrs =
        [("package", Attr::Text("com.example.app")), ("android:versionCode", Attr::Int(7)), ("android:versionName", Attr::Text("1.2"))];
    let sdk = [("android:minSdkVersion", Attr::Int(30))];
    let manifest = [("manifest", &attrs[..]), ("uses-sdk", &sdk[..])];
    let library = format!("lib/{abi}/liba.so");
    let path = dir.join("app.apk");
    std::fs::write(&path, apk(&manifest, &[(&library, &sim_core::apk_check::testing::elf(&[1 << 14]), true)], Some(b"a certificate")))
        .expect("write");
    path.display().to_string()
}

fn run(f: &mut Fake, p: Value) -> Result<Value, String> {
    let answer = push(f, &p, ios)?;
    assert!(crate::outputs::conforms(&crate::output_schema("host_app_push").expect("schema"), &answer), "{answer}");
    Ok(answer)
}

#[test]
fn a_device_that_is_off_is_booted_and_one_that_is_on_is_not() {
    let d = Scratch::new("push");
    let app = an_apk(&d, "arm64-v8a");
    for (state, boots) in [("Shutdown", true), ("Booted", false)] {
        let mut f = Fake::with(&[("pixel", Platform::Android, PIXEL, state)]);
        let v = run(&mut f, json!({"app": app, "device": "pixel"})).expect("pushes");
        assert_eq!(
            v,
            json!({"device": "pixel", "name": "The pixel", "platform": "android", "bundle_id": "com.example.app", "booted": boots, "installed": true,
                "launched": true, "activity": "com.example.app/.Main"})
        );
        let all = ["boot", "apk_check", "install", "launch"];
        assert_eq!(f.did(), if boots { &all[..] } else { &all[1..] });
        let install = f.asked.iter().find(|(m, _)| m == "install").expect("installs");
        assert_eq!(install.1, json!({"device": "pixel", "path": app, "if_changed": true}));
    }
}

#[test]
fn an_ios_app_goes_to_a_simulator() {
    let mut f = Fake::with(&[("iphone", Platform::Ios, IPHONE, "Shutdown")]);
    f.answers.insert("launch", Ok(json!({"pid": 7})));
    let v = run(&mut f, json!({"app": "/b/Demo.app", "device": "iphone"})).expect("pushes");
    assert_eq!((&v["bundle_id"], &v["booted"], &v["activity"]), (&json!("com.example.ios"), &json!(true), &Value::Null));
    assert_eq!(f.did(), ["boot", "install", "launch"]);
    f.asked.clear();
    run(&mut f, json!({"app": "/b/Demo.app", "device": "iphone", "set": "/s"})).expect("pushes in a set");
    assert!(f.asked.iter().all(|(_, p)| p["set"] == "/s"), "{:?}", f.asked);
}

#[test]
fn the_same_build_is_opened_without_an_install() {
    let d = Scratch::new("push");
    let mut f = Fake::with(&[("pixel", Platform::Android, PIXEL, "Booted")]);
    f.answers.insert("install", Ok(json!({"skipped": true, "reason": "the same build"})));
    let v = run(&mut f, json!({"app": an_apk(&d, "arm64-v8a"), "device": "pixel"})).expect("pushes");
    assert_eq!((&v["installed"], &v["launched"]), (&json!(false), &json!(true)));
}

#[test]
fn a_device_that_cant_take_the_app_is_never_booted() {
    let d = Scratch::new("push");
    let arm = an_apk(&d, "arm64-v8a");
    let other = Scratch::new("push-x86");
    let x86 = an_apk(&other, "x86_64");
    let old = "system-images;android-29;google_apis;arm64-v8a";
    let watch = "com.apple.CoreSimulator.SimRuntime.watchOS-12-0";
    for (app, platform, runtime, why) in [
        (arm.as_str(), Platform::Ios, IPHONE, "is an Android app"),
        ("/b/Demo.app", Platform::Android, PIXEL, "is an iOS app"),
        (&x86, Platform::Android, PIXEL, "x86_64"),
        (&arm, Platform::Android, old, "30"),
        ("/b/Demo.app", Platform::Ios, "com.apple.CoreSimulator.SimRuntime.iOS-18-6", "needs iOS 26"),
        ("/b/Demo.app", Platform::Ios, watch, "iPhone or iPad"),
    ] {
        let mut f = Fake::with(&[("d", platform, runtime, "Shutdown")]);
        let e = run(&mut f, json!({"app": app, "device": "d"})).expect_err(why);
        assert!(e.contains(why) && e.contains("The d"), "{why}: {e}");
        assert!(f.did().is_empty(), "{why}: {:?}", f.did());
    }
}

#[test]
fn another_signature_is_refused_before_the_install() {
    let d = Scratch::new("push");
    let mut f = Fake::with(&[("pixel", Platform::Android, PIXEL, "Booted")]);
    f.answers.insert("apk_check", Ok(json!({"findings": [{"severity": "will_fail", "message": "signed by another key"}]})));
    let e = run(&mut f, json!({"app": an_apk(&d, "arm64-v8a"), "device": "pixel"})).expect_err("refused");
    assert!(e.contains("signed by another key") && e.contains("Nothing was changed"), "{e}");
    assert_eq!(f.did(), ["apk_check"]);
}

#[test]
fn a_boot_that_asks_and_an_app_that_doesnt_open_say_where_it_stopped() {
    let d = Scratch::new("push");
    let app = an_apk(&d, "arm64-v8a");
    let mut f = Fake::with(&[("pixel", Platform::Android, PIXEL, "Shutdown")]);
    f.answers.insert("boot", Ok(json!({"question": {"question": "lower the memory?"}})));
    let e = run(&mut f, json!({"app": app, "device": "pixel"})).expect_err("asks");
    assert!(e.contains("didn't boot: lower the memory?"), "{e}");
    assert_eq!(f.did(), ["boot"]);
    let mut f = Fake::with(&[("pixel", Platform::Android, PIXEL, "Booted")]);
    f.answers.insert("launch", Err("no launcher activity".into()));
    let e = run(&mut f, json!({"app": app, "device": "pixel"})).expect_err("fails");
    assert!(e.contains("is installed on The pixel but didn't open: no launcher activity"), "{e}");
}

#[test]
fn a_dry_run_lists_the_devices_and_touches_none() {
    let d = Scratch::new("push");
    let app = an_apk(&d, "arm64-v8a");
    let old = "system-images;android-29;google_apis;arm64-v8a";
    let all = [
        ("pixel", Platform::Android, PIXEL, "Shutdown"),
        ("old", Platform::Android, old, "Booted"),
        ("iphone", Platform::Ios, IPHONE, "Booted"),
    ];
    let mut f = Fake::with(&all);
    let v = run(&mut f, json!({"app": app, "dry_run": true})).expect("lists");
    assert_eq!(v["app"], json!({"platform": "android", "bundle_id": "com.example.app", "version": "1.2"}));
    assert_eq!(v["devices"][0], json!({"device": "pixel", "name": "The pixel", "state": "Shutdown", "supported": true}));
    assert_eq!((&v["devices"][1]["supported"], v["devices"].as_array().map(Vec::len)), (&json!(false), Some(2)));
    assert!(v["devices"][1]["reason"].as_str().is_some_and(|r| r.contains("30")), "{v}");
    let v = run(&mut f, json!({"app": app, "device": "iphone", "dry_run": true})).expect("lists one");
    assert_eq!((v["devices"].as_array().map(Vec::len), &v["devices"][0]["supported"]), (Some(1), &json!(false)));
    assert!(f.did().is_empty());
}

#[test]
fn a_call_without_an_app_or_a_device_says_what_it_needs() {
    let mut f = Fake::default();
    assert!(run(&mut f, json!({"device": "pixel"})).expect_err("no app").contains("`app`"));
    assert!(run(&mut f, json!({"app": "/b/Demo.app"})).expect_err("no device").contains("dry_run"));
    assert!(run(&mut f, json!({"app": "/b/Demo.app", "device": "gone"})).expect_err("no such device").contains("no such device"));
}
