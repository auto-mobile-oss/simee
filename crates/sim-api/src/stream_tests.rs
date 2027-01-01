//! The stream methods under the real method table: the routing, the catalog and the docs, and a
//! lookup on a session with a fake Android backend. The rest of the module's tests are
//! `simee-api-stream`'s own.

use serde_json::json;
use sim_api_stream::{LEASE_TTL, METHODS, lookup};
use sim_core::platform::Platform;

use crate::methods::Session;

const URL: &str = "http://127.0.0.1:8889/sim/whip";

/// #409: an iOS device set the call can't use (a relative `SIMEE_IOS_DEVICE_SET`) fails only
/// what connects to the simulator service: an Android stream's device is still found.
#[test]
fn an_unusable_device_set_still_finds_an_android_device_to_stream() {
    crate::table::register_table();
    let root = sim_core::scratch::Scratch::short("sa-stream-set");
    let image = root.join("sdk/system-images/android-36/google_apis/arm64-v8a");
    std::fs::create_dir_all(&image).expect("image dir");
    std::fs::write(image.join("system.img"), b"s").expect("system.img");
    std::fs::write(image.join("source.properties"), "AndroidVersion.ApiLevel=36\nSystemImage.TagId=google_apis\n").expect("props");
    let mut android = sim_android::Android::new(emu_avd::Env { sdk_root: Some(root.join("sdk")), avd_home: root.join("avd") });
    android.running_dir = Some(root.join("running"));
    android.create("pixel", "system-images;android-36;google_apis;arm64-v8a", None).expect("create");
    let mut s = Session { fake_env_set: Some(Some("farm/sims".into())), ..Session::with_android(android) };
    let bad = crate::methods::environment_set(&s).expect_err("relative");
    s.ios.use_set(Err(bad.clone()));
    let target = lookup(&mut s, &json!({"device": "pixel"}), false).expect("the AVD");
    assert_eq!((target.platform, target.udid.as_str(), target.set), (Platform::Android, "pixel", None));
    // An iOS device can't be streamed from that set: the reason is the set's. (Off macOS
    // there are no iOS devices at all, so the lookup refuses for that reason instead.)
    let err = lookup(&mut s, &json!({"device": "409409A0-0000-4000-8000-000000000409"}), false).expect_err("iOS");
    if cfg!(target_os = "macos") {
        assert!(err.contains("absolute"), "{err}");
    }
}

#[test]
fn the_method_table_routes_the_stream_methods_here() {
    let mut s = Session::default();
    let err = crate::methods::call(&mut s, "stream_stop", &json!({"stream_id": "stream-0"})).expect_err("none");
    assert!(err.contains("no stream `stream-0`"), "{err}");
    let err = crate::methods::call(&mut s, "stream_start", &json!({"whip_url": URL, "audio": true})).expect_err("audio");
    assert!(err.contains("#265"), "{err}");
    assert!(crate::methods::call(&mut s, "streams", &json!({})).expect("streams").is_array());
    for m in METHODS {
        assert_eq!(crate::platforms(m), &Platform::ALL, "{m}");
        assert_eq!(crate::catalog::group(m), Some(crate::catalog::Group::Stream), "{m}");
        assert!(crate::output_schema(m).is_some() && crate::input_schema(m).is_some(), "{m}");
    }
    assert!(crate::catalog::open_world("stream_start") && crate::catalog::effect("stream_start").is_some_and(|e| e.destructive()));
    assert!(crate::catalog::effect("stream_status").is_some_and(|e| e.read_only()));
}

/// docs/streaming.md describes each stream method.
#[test]
fn the_docs_agree_with_the_table() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    if !root.join("crates/sim-api/Cargo.toml").is_file() {
        eprintln!("skipped: not in the simee workspace, so docs/ isn't here");
        return;
    }
    let streaming = std::fs::read_to_string(root.join("docs/streaming.md")).expect("docs/streaming.md");
    for m in METHODS {
        assert_eq!(crate::platforms(m), sim_core::platform::Platform::ALL, "{m} is on both platforms");
        assert!(streaming.contains(&format!("`{m}`")), "docs/streaming.md doesn't describe `{m}`");
    }
    assert!(streaming.contains(&format!("{} s", LEASE_TTL.as_secs())) && streaming.contains("`stream` toolset"));
}
