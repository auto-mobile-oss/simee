use serde_json::json;
use sim_api_android::android_car_prepare::testing::{bundle, statuses};

/// The install goes through `backend::run` and the fake adb: stock ran `install-multiple` with
/// the picked files, and the answer says so.
#[cfg(unix)]
#[test]
fn the_install_runs_through_the_backend_seam() {
    use sim_android::testing::{fake_adb, fake_emulator};

    use crate::methods::{Session, call};

    let root = sim_core::scratch::Scratch::short("cp-seam");
    let image = root.join("sdk/system-images/android-36/google_apis/x86_64");
    std::fs::create_dir_all(&image).expect("image dir");
    std::fs::write(image.join("system.img"), b"s").expect("system.img");
    std::fs::write(image.join("source.properties"), "AndroidVersion.ApiLevel=36\nSystemImage.TagId=google_apis\n").expect("props");
    let mut android = sim_android::Android::new(emu_avd::Env { sdk_root: Some(root.join("sdk")), avd_home: root.join("avd") });
    android.running_dir = Some(root.join("running"));
    android.create("phone", "system-images;android-36;google_apis;x86_64", None).expect("create");
    let adb = fake_adb(&android);
    let _emulator = fake_emulator(&android, "phone");
    adb.android_auto(None);
    let mut s = Session::with_android(android);
    let (bundle, _) = bundle("cp-seam-apks", b"key", "14.3.0");
    let p = json!({"device": "phone", "platform": "android", "dir": bundle.to_string_lossy(), "abi": "arm64-v8a", "density": "xhdpi", "backend": "stock"});
    let out = call(&mut s, "car_prepare", &p).expect("prepare");
    assert_eq!(out["backend_used"], "stock", "{out}");
    assert_eq!(statuses(&out), [("signer".into(), "already-done".into()), ("install-splits".into(), "applied".into())]);
    let calls = adb.calls();
    assert!(
        calls.iter().any(|c| c.starts_with("install-multiple") && c.contains("base.apk") && c.contains("split_config.arm64_v8a.apk")),
        "{calls:?}"
    );
    let err = call(&mut s, "car_prepare", &json!({"device": "phone", "platform": "android"})).expect_err("no dir");
    assert!(err.contains("dir"), "{err}");
}
