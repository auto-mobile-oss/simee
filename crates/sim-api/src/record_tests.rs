//! Recordings through this crate's table, catalog, dispatcher and wire; the rest of their tests are
//! `simee-api-record`'s.

#![allow(clippy::unwrap_used)]

#[cfg(unix)]
use serde_json::Value;
use serde_json::json;
use sim_api_record::Host;
use sim_core::platform::Platform;

use crate::record::{HOST, events};

/// `simee-api-record`'s tests run on a host of their own, which answers as this one does.
#[test]
fn the_host_answers_as_the_recording_tests_host_does() {
    use sim_core::backend::{Declared, Support};
    for method in ["record_start", "record_stop"] {
        assert_eq!(
            HOST.declared(method, Platform::Android),
            Declared { native: Support::All, stock: Support::All, mutating: true },
            "{method}"
        );
    }
    assert!(HOST.read_only("keyboard", &json!({"device": "pixel"})));
    for (method, p) in
        [("keyboard", json!({"hide": true})), ("tap", json!({"x": 1, "y": 1})), ("scroll", json!({})), ("type", json!({"text": "a"}))]
    {
        assert!(!HOST.read_only(method, &p), "{method} {p}");
    }
}

/// #6350: a request on `owner.sock` was looked up in the default device set, whatever set it named. Only a
/// Mac's session has a set.
#[cfg(target_os = "macos")]
#[test]
fn a_request_to_the_owner_is_looked_up_in_the_device_set_it_names() {
    crate::table::register_table();
    let set = |p: serde_json::Value| crate::record::session_for(&p).ios.set();
    assert_eq!(set(json!({"device": "phone", "set": "/nonexistent/private"})), Ok(Some("/nonexistent/private".to_owned())));
    assert_eq!(set(json!({"device": "phone", "set": ""})), Ok(None), "the default set");
    assert_eq!(set(json!({"device": "phone"})), crate::default_device_set(), "none named: this process's");
}

/// `owner.sock` on the real wire: a result, an error as it was said, and a second call on one connection.
#[cfg(unix)]
#[test]
fn the_owners_socket_speaks_the_apis_lines_both_ways() {
    crate::table::register_table();
    let dir = sim_core::scratch::Scratch::short("sa-owner");
    let socket = dir.join("o.sock");
    let listener = sim_api_core::transport::Listener::bind(&socket).unwrap();
    let server = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        HOST.serve(stream, &mut |method, p| match method {
            "record_status" => Ok(json!({"asked": p})),
            other => Err(format!("`{other}` isn't served on owner.sock")),
        });
    });
    let mut owner = HOST.connect(&socket).unwrap();
    assert_eq!(owner.call("record_status", &json!({"id": "r"})), Ok(json!({"asked": {"id": "r"}})));
    assert_eq!(owner.call("devices", &json!({})), Err("`devices` isn't served on owner.sock".to_owned()));
    assert_eq!(owner.call("record_status", &Value::Null), Ok(json!({"asked": null})));
    drop(owner);
    server.join().unwrap();
}

/// Every input method that acts has a track (#4189): one the catalog's input group gains without
/// a mapping here would vanish from recordings, plans and replays.
#[test]
fn every_input_method_that_acts_has_a_track() {
    use crate::catalog::{Effect, Group, effect, group};
    let missing: Vec<&str> = crate::METHODS
        .iter()
        .map(|(m, ..)| *m)
        .filter(|m| group(m) == Some(Group::Input) && effect(m) != Some(Effect::Read) && events::track_of(m).is_none())
        .collect();
    assert!(missing.is_empty(), "input methods with no events track: {missing:?}");
    for method in ["scroll", "pinch", "multi_touch", "drag_path", "drag_and_drop", "act", "global_action"] {
        assert_eq!(events::track_of(method), Some("input"), "{method}");
    }
    // A read in the input group stays out.
    assert_eq!(events::track_of("clipboard_get"), None);
}

#[test]
fn reveal_is_danger_and_nothing_else_is() {
    use crate::catalog::{Effect, call_effect};
    assert_eq!(call_effect("recording_events", &json!({"reveal": true})), Some(Effect::Danger));
    for read in [json!({}), json!({"reveal": false}), json!({"reveal": null})] {
        assert_eq!(call_effect("recording_events", &read), Some(Effect::Read), "{read}");
    }
    assert_eq!(call_effect("recording_frame", &json!({"t_ns": 1})), Some(Effect::Read));
    assert!(crate::reveals_secrets("recording_events", &json!({"reveal": true})));
    assert!(!crate::reveals_secrets("recording_frame", &json!({"reveal": true})));
}

/// The service manager kills a server that outlives its stop timeout: that has to cover the calls'
/// drain and then the wait for running stops, or the wait is cut short by the manager.
#[test]
fn the_service_stop_timeout_covers_the_drain_and_the_shutdown_wait() {
    let needed = crate::DRAIN + sim_api_record::SHUTDOWN_WAIT;
    assert!(std::time::Duration::from_secs(sim_core::host_service::STOP_TIMEOUT_S) > needed, "{needed:?}");
}

/// `recording_export`'s `format` is its own, and so is `screenshot`'s.
#[test]
fn recording_export_has_its_own_format_enum() {
    let schema = crate::schema::input_schema("recording_export").unwrap();
    assert_eq!(schema["properties"]["format"]["enum"], json!(["har", "perfetto", "automobile_plan", "webm", "mp4", "bundle"]), "{schema}");
    let shot = crate::schema::input_schema("screenshot").unwrap();
    assert_eq!(shot["properties"]["format"]["enum"], json!(["png", "jpeg", "raw", "hash"]), "screenshot's `format` is its own");
}

/// One IDR, then nothing until the recording stops.
#[cfg(unix)]
struct OneFrame;

#[cfg(unix)]
impl crate::stream::Media for OneFrame {
    fn available(&self) -> Result<(), String> {
        Ok(())
    }

    fn run(
        &self,
        _: &crate::stream::Target,
        _: &sim_encode::EncoderConfig,
        _: sim_encode::pacing::Pacing,
        controls: &sim_encode::stream::Controls,
        sink: &mut dyn FnMut(sim_encode::stream::AccessUnit) -> sim_encode::Result<sim_encode::stream::Flow>,
    ) -> Result<(), String> {
        use std::time::Duration;
        // The SPS of a 96x160 picture, its PPS and a slice.
        const IDR: &[u8] = &[
            0, 0, 0, 1, 0x67, 0x42, 0xc0, 0x1e, 0xda, 0x18, 0x56, 0x80, 0, 0, 0, 1, 0x68, 0xce, 0x3c, 0x80, 0, 0, 0, 1, 0x65, 0x88, 1, 0, 7,
        ];
        let (pts, encode_time) = (Duration::ZERO, Duration::ZERO);
        let unit = sim_encode::stream::AccessUnit { data: IDR.to_vec(), pts, keyframe: true, heartbeat: false, encode_time };
        if sink(unit).map_err(|e| e.to_string())? == sim_encode::stream::Flow::Stop {
            return Ok(());
        }
        while !controls.stopped() {
            std::thread::sleep(Duration::from_millis(5));
        }
        Ok(())
    }
}

#[cfg(unix)]
/// The dispatcher itself: a real `tap` on a fake running device, with a fake take on it.
#[test]
fn the_dispatcher_writes_the_event_of_a_real_call_and_nothing_for_a_read_or_another_device() {
    crate::table::register_table();
    use std::sync::Arc;

    use sim_android::testing::fake_emulator;
    use sim_api_record::testing::Recording;
    use sim_core::device::DeviceState;
    use sim_core::form_factor::FormFactor;

    let root = sim_core::scratch::Scratch::short("sa-ev");
    let sdk = root.join("sdk/system-images/android-36/google_apis/arm64-v8a");
    std::fs::create_dir_all(&sdk).unwrap();
    std::fs::write(sdk.join("system.img"), b"s").unwrap();
    std::fs::write(sdk.join("source.properties"), "AndroidVersion.ApiLevel=36\nSystemImage.TagId=google_apis\n").unwrap();
    let env = emu_avd::Env { sdk_root: Some(root.join("sdk")), avd_home: root.join("avd") };
    let mut android = sim_android::Android::new(env);
    android.running_dir = Some(root.join("running"));
    android.create("fold", "system-images;android-36;google_apis;arm64-v8a", Some(FormFactor::Foldable)).unwrap();
    let _fake = fake_emulator(&android, "fold");
    let mut session = crate::methods::Session::with_android(android);

    let target = crate::stream::Target {
        platform: Platform::Android,
        udid: "fold".into(),
        name: "fold".into(),
        state: DeviceState::Booted,
        avd_dir: None,
        screen: Some((96, 160)),
        set: None,
        external: false,
    };
    let recordings = root.join("recordings");
    let recording = Recording::new(&HOST, recordings.clone(), Arc::new(OneFrame), target);
    let started = recording.call("record_start", &json!({})).unwrap();
    let id = started["id"].as_str().unwrap().to_owned();
    let call = |s: &mut crate::methods::Session, m: &str, p: Value| crate::methods::call(s, m, &p);
    call(&mut session, "tap", json!({"device": "fold", "x": 10, "y": 20})).unwrap();
    call(&mut session, "screen", json!({"device": "fold"})).unwrap();
    let failed = call(&mut session, "tap", json!({"device": "no-such-device", "x": 1, "y": 1}));
    assert!(failed.is_err());
    recording.call("record_stop", &json!({"id": id})).unwrap();
    let rows: Vec<Value> = std::fs::read_to_string(recordings.join("fold").join(&id).join("events.jsonl"))
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let seen: Vec<(&str, Option<bool>)> = rows.iter().map(|r| (r["type"].as_str().unwrap(), r["ok"].as_bool())).collect();
    assert_eq!(seen, [("tap", Some(true))], "the tap on the recorded device only: {rows:?}");
    assert_eq!(rows[0]["args"], json!({"device": "fold", "x": 10, "y": 20}));
}
