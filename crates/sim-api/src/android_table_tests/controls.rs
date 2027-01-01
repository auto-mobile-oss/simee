//! Run against `sim_android::testing`'s fake emulator, which is unix only.

use serde_json::Value;
use serde_json::json;
use sim_android::Android;
use sim_android::testing::{FakeEmulator, fake_emulator};

use crate::{Session, call_method as call};
use sim_api_android::android_controls::*;

struct Fixture {
    s: Session,
    root: sim_core::scratch::Scratch,
    emulator: FakeEmulator,
}

/// A session over a running AVD `phone` whose emulator is the fake.
fn fixture(tag: &str) -> Fixture {
    fixture_with(tag, fake_emulator)
}

/// [`fixture`] with the emulator `emulator` makes.
fn fixture_with(tag: &str, emulator: fn(&Android, &str) -> FakeEmulator) -> Fixture {
    let dir = sim_core::scratch::Scratch::short(&format!("sa-acontrols-{tag}"));
    let image = dir.join("sdk/system-images/android-36/google_apis/arm64-v8a");
    std::fs::create_dir_all(&image).expect("image dir");
    std::fs::write(image.join("system.img"), b"s").expect("system.img");
    std::fs::write(image.join("source.properties"), "AndroidVersion.ApiLevel=36\nSystemImage.TagId=google_apis\n").expect("props");
    let mut android = Android::new(emu_avd::Env { sdk_root: Some(dir.join("sdk")), avd_home: dir.join("avd") });
    android.running_dir = Some(dir.join("running"));
    android.create("phone", "system-images;android-36;google_apis;arm64-v8a", None).expect("create");
    let emulator = emulator(&android, "phone");
    Fixture { s: Session::with_android(android), root: dir, emulator }
}

fn run(f: &mut Fixture, method: &str, p: Value) -> Result<Value, String> {
    let mut p = p;
    p["device"] = json!("phone");
    p["platform"] = json!("android");
    call(&mut f.s, method, &p)
}

fn console(f: &Fixture) -> Vec<String> {
    std::mem::take(&mut *f.emulator.console.lock().expect("console"))
}

#[test]
fn help_lists_the_controls_for_android_only() {
    let help = call(&mut Session::default(), "help", &json!({"full": true})).expect("help");
    for method in METHODS {
        let row = help.as_array().and_then(|a| a.iter().find(|x| x["method"] == *method)).expect(method);
        // iOS shakes too, through UIKit's notification (#2486).
        let platforms = if *method == "shake" { json!(["android", "ios"]) } else { json!(["android"]) };
        assert_eq!(row["platforms"], platforms, "{method}");
    }
}

#[test]
fn battery_sets_level_and_charging_and_reads_it_back() {
    let mut f = fixture("battery");
    let read = run(&mut f, "battery", json!({})).expect("read");
    assert_eq!(read, json!({"level": 50, "ac": true, "status": "charging", "health": "good", "present": true}));
    assert_eq!(console(&f), ["power display"]);
    let out = run(&mut f, "battery", json!({"level": 15, "charging": false})).expect("set");
    assert_eq!(out, json!({"level": 15, "ac": false, "status": "discharging", "health": "good", "present": true}));
    assert_eq!(console(&f), ["power ac off", "power status discharging", "power capacity 15", "power display"]);
    let out = run(&mut f, "battery", json!({"status": "full", "health": "cold", "present": false})).expect("each");
    assert_eq!(out["status"], "full");
    assert_eq!(console(&f), ["power status full", "power health cold", "power present false", "power display"]);
}

#[test]
fn battery_refuses_bad_parameters_before_the_console() {
    let mut f = fixture("batteryparams");
    for (p, says) in [
        (json!({"level": 101}), "level must be a whole percent, 0 to 100"),
        (json!({"level": -1}), "level must be a whole percent, 0 to 100"),
        (json!({"level": "50"}), "`level` must be a whole number"),
        (json!({"charging": true, "ac": false}), "give `charging` or `ac`, not both"),
        (json!({"charging": true, "status": "full"}), "give `charging` or `status`, not both"),
        (json!({"charging": "yes"}), "`charging` must be true or false"),
        (json!({"status": "empty"}), "unknown battery status `empty`"),
        (json!({"status": 3}), "`status` must be a string"),
        (json!({"health": "fine"}), "unknown battery health `fine`"),
    ] {
        let err = run(&mut f, "battery", p.clone()).expect_err(&p.to_string());
        assert!(err.contains(says), "{p}: {err}");
    }
    assert!(console(&f).is_empty());
}

#[test]
fn cellular_sets_signal_and_registration() {
    let mut f = fixture("cellular");
    assert_eq!(run(&mut f, "cellular", json!({})).expect("read"), json!({"voice": "home", "data": "home"}));
    let out = run(&mut f, "cellular", json!({"rssi": 4, "voice": "roaming", "data": "unregistered"})).expect("set");
    assert_eq!(out, json!({"voice": "roaming", "data": "unregistered", "rssi": 4}));
    assert_eq!(console(&f), ["gsm status", "gsm voice roaming", "gsm data unregistered", "gsm signal 4", "gsm status"]);
    for (p, says) in [
        (json!({"rssi": 32}), "rssi must be a whole number, 0 (no signal) to 31"),
        (json!({"rssi": 2.5}), "`rssi` must be a whole number"),
        (json!({"data": "gone"}), "unknown registration `gone`"),
        (json!({"voice": true}), "`voice` must be a string"),
    ] {
        let err = run(&mut f, "cellular", p.clone()).expect_err(&p.to_string());
        assert!(err.contains(says), "{p}: {err}");
    }
    assert!(console(&f).is_empty());
}

#[test]
fn memory_reads_the_host_and_guest_and_sizes_the_balloon() {
    use sim_android::testing::{FAKE_GUEST_TOTAL, FAKE_HOST_RSS};
    let mut f = fixture("memory");
    let read = run(&mut f, "memory", json!({})).expect("read");
    assert_eq!(read["host_rss_bytes"], json!(FAKE_HOST_RSS));
    assert_eq!(read["guest_ram_resident_bytes"], json!(sim_android::testing::FAKE_GUEST_RESIDENT));
    assert_eq!((read["balloon"].clone(), read["reporting"].clone()), (json!("active"), json!(true)));
    assert_eq!((read["balloon_bytes"].clone(), read["target_bytes"].clone()), (json!(0), json!(0)));
    assert_eq!(read["guest"]["total_bytes"], json!(FAKE_GUEST_TOTAL));
    assert_eq!(read["guest"]["free_bytes"], json!(1u64 << 30));
    let sized = run(&mut f, "memory", json!({"target_mib": 512})).expect("target");
    assert_eq!((sized["target_bytes"].clone(), sized["balloon_bytes"].clone()), (json!(512u64 << 20), json!(512u64 << 20)));
    assert_eq!(sized["guest"]["free_bytes"], json!(512u64 << 20), "what the balloon holds is no longer free");
    assert_eq!(sized["host_rss_bytes"], json!(FAKE_HOST_RSS - (512 << 20)));
    assert_eq!(run(&mut f, "memory", json!({"target_mib": 0})).expect("let go")["target_bytes"], json!(0));
    assert_eq!(console(&f), ["memory", "memory target 512", "memory target 0"]);
    let all = run(&mut f, "memory", json!({"target_mib": 2048})).expect_err("all of it");
    assert!(all.contains("give at most 1792 MiB"), "{all}");
    console(&f);
    for (p, says) in [
        (json!({"target_mib": -1}), "target_mib must be a whole number of MiB"),
        (json!({"target_mib": 1.5}), "`target_mib` must be a whole number"),
        (json!({"target_mib": "256"}), "`target_mib` must be a whole number"),
        (json!({"target_mib": 17_000_000}), "past the 16 TiB"),
    ] {
        let err = run(&mut f, "memory", p.clone()).expect_err(&p.to_string());
        assert!(err.contains(says), "{p}: {err}");
    }
    assert!(console(&f).is_empty(), "refused before the console");
}

#[test]
fn memory_needs_an_emu_that_reports_it() {
    let mut f = fixture_with("memoryold", sim_android::testing::fake_old_emulator);
    let err = run(&mut f, "memory", json!({})).expect_err("old emu");
    assert!(err.contains("predates the memory report"), "{err}");
}

#[test]
fn phone_call_rings_answers_and_hangs_up() {
    let mut f = fixture("call");
    assert_eq!(run(&mut f, "phone_call", json!({})).expect("list"), json!([]));
    let ringing = run(&mut f, "phone_call", json!({"action": "incoming", "number": "+15551234567"})).expect("ring");
    assert_eq!(ringing, json!([{"direction": "inbound", "number": "+15551234567", "state": "incoming"}]));
    let held = run(&mut f, "phone_call", json!({"action": "hold", "number": "+15551234567"})).expect("hold");
    assert_eq!(held[0]["state"], "held");
    assert_eq!(run(&mut f, "phone_call", json!({"action": "cancel", "number": "+15551234567"})).expect("cancel"), json!([]));
    assert_eq!(
        console(&f),
        ["gsm list", "gsm call +15551234567", "gsm list", "gsm hold +15551234567", "gsm list", "gsm cancel +15551234567", "gsm list"]
    );
    let err = run(&mut f, "phone_call", json!({"action": "accept", "number": "123"})).expect_err("no call");
    assert!(err.contains("no current call to/from number '123'"), "{err}");
    console(&f);
    for (p, says) in [
        (json!({"action": "incoming"}), "missing string parameter `number`"),
        (json!({"action": "incoming", "number": "555-1234"}), "bad phone number `555-1234`"),
        (json!({"action": "dial", "number": "1"}), "unknown call action `dial`"),
        (json!({"action": "list", "number": "1"}), "`list` takes no `number`"),
    ] {
        let err = run(&mut f, "phone_call", p.clone()).expect_err(&p.to_string());
        assert!(err.contains(says), "{p}: {err}");
    }
    assert!(console(&f).is_empty());
}

#[test]
fn sms_delivers_one_line() {
    let mut f = fixture("sms");
    // No adb here: the SMS still goes, and the result says Messages' state wasn't read.
    let sent = run(&mut f, "sms", json!({"from": "+15551234567", "text": "Your code is 1234"})).expect("sent");
    assert_eq!(sent["messages_started"], json!(false));
    assert!(sent["messages_unchecked"].as_str().is_some_and(|w| w.contains("adb")), "{sent}");
    assert_eq!(console(&f), ["sms send +15551234567 Your code is 1234"]);
    for (p, says) in [
        (json!({"text": "hi"}), "missing string parameter `from`"),
        (json!({"from": "1"}), "missing string parameter `text`"),
        (json!({"from": "a b", "text": "hi"}), "bad SMS sender `a b`"),
        (json!({"from": "1", "text": "a\nb"}), "line break"),
    ] {
        let err = run(&mut f, "sms", p.clone()).expect_err(&p.to_string());
        assert!(err.contains(says), "{p}: {err}");
    }
    assert!(console(&f).is_empty());
}

/// A fixture with a fake adb beside its emulator.
fn sms_fixture(name: &str) -> (Fixture, sim_android::testing::FakeAdb) {
    let f = fixture(name);
    let adb =
        sim_android::testing::fake_adb(&Android::new(emu_avd::Env { sdk_root: Some(f.root.join("sdk")), avd_home: f.root.join("avd") }));
    (f, adb)
}

fn sms_ok(f: &mut Fixture, text: &str) -> Value {
    run(f, "sms", json!({"from": "+15551234567", "text": text})).expect(text)
}

#[test]
fn the_first_sms_to_a_golden_clone_turns_messages_back_on_once() {
    let (mut f, adb) = sms_fixture("smsgolden");
    adb.golden_messages_off();
    let first = sms_ok(&mut f, "Your code is 1234");
    assert_eq!(first, json!({"messages_started": true}));
    assert_eq!(console(&f), ["sms send +15551234567 Your code is 1234"]);
    // Messages is on, holds the SMS role nobody held, and the golden's marker is gone.
    assert_eq!(adb.read("disabled").as_deref(), Some(""));
    assert_eq!(adb.read("sms.role").as_deref().map(str::trim), Some(emu_avd::golden::MESSAGES));
    assert!(!adb.golden_marker());
    let calls = adb.calls();
    let on = calls.iter().position(|c| c.contains(emu_avd::golden::MESSAGES_OFF_MARKER)).expect("checked");
    let up = calls.iter().position(|c| c.contains("pidof com.google.android.apps.messaging")).expect("waited for it");
    assert!(on < up, "on before the SMS, the wait after: {calls:?}");
    // A second SMS finds no marker: it changes nothing and waits for nothing.
    let second = sms_ok(&mut f, "again");
    assert_eq!(second, json!({"messages_started": false}));
    assert_eq!(console(&f), ["sms send +15551234567 again"]);
    assert!(!adb.calls().iter().skip(calls.len()).any(|c| c.contains("pidof")), "no wait the second time");
}

#[test]
fn sms_leaves_the_role_with_an_app_under_test_that_holds_it() {
    let (mut f, adb) = sms_fixture("smsheld");
    adb.golden_messages_off();
    // The developer made their app the SMS app before the first sms.
    adb.put("sms.role", b"com.example.sms\n");
    let sent = sms_ok(&mut f, "hi");
    assert_eq!(sent["messages_started"], json!(true), "{sent}");
    assert_eq!(adb.read("sms.role").as_deref(), Some("com.example.sms\n"), "the role stays");
    assert!(sent["messages_note"].as_str().is_some_and(|n| n.contains("com.example.sms")), "{sent}");
    assert!(!adb.golden_marker());
}

#[test]
fn sms_leaves_a_device_without_the_golden_marker_untouched() {
    let (mut f, adb) = sms_fixture("smsnomarker");
    // Messages is off, but not by a golden: the user, a test or the app under test turned it off.
    let off = format!("package:{}\n", emu_avd::golden::MESSAGES);
    adb.put("disabled", off.as_bytes());
    adb.put("sms.role", b"com.example.sms\n");
    assert_eq!(sms_ok(&mut f, "hi"), json!({"messages_started": false}));
    assert_eq!(adb.read("disabled"), Some(off), "Messages stays off");
    assert_eq!(adb.read("sms.role").as_deref(), Some("com.example.sms\n"), "the role stays");
    assert_eq!(console(&f), ["sms send +15551234567 hi"]);
}

#[test]
fn sms_on_api_28_has_no_role_to_give_and_says_so() {
    let (mut f, adb) = sms_fixture("sms28");
    adb.golden_messages_off();
    adb.put("sdk", b"28\n");
    let sent = sms_ok(&mut f, "hi");
    assert_eq!(sent["messages_started"], json!(true), "{sent}");
    assert!(sent["messages_note"].as_str().is_some_and(|n| n.contains("API 28")), "{sent}");
    assert!(sent.get("messages_unchecked").is_none(), "{sent}");
    assert_eq!(adb.read("disabled").as_deref(), Some(""), "Messages is on");
    assert_eq!(adb.read("sms.role"), None);
    assert!(!adb.golden_marker());
}

#[test]
fn sensor_sets_reads_and_lists() {
    let mut f = fixture("sensor");
    assert_eq!(run(&mut f, "sensor", json!({})).expect("list"), json!({"sensors": ["acceleration", "light"]}));
    assert_eq!(run(&mut f, "sensor", json!({"name": "light"})).expect("get"), json!({"name": "light", "values": [400.0]}));
    let set = run(&mut f, "sensor", json!({"name": "acceleration", "values": [1, 2.5, 3]})).expect("set");
    assert_eq!(set, json!({"name": "acceleration", "values": [1.0, 2.5, 3.0]}));
    assert_eq!(console(&f), ["sensor status", "sensor get light", "sensor set acceleration 1:2.5:3", "sensor get acceleration"]);
    for (p, says) in [
        (json!({"values": [1]}), "give the sensor's `name`"),
        (json!({"reset": true}), "`name` of the sensor to reset"),
        (json!({"name": "smell", "reset": true}), "unknown sensor `smell`"),
        (json!({"name": "light", "values": [1], "reset": true}), "not both"),
        (json!({"name": "smell"}), "unknown sensor `smell`"),
        (json!({"name": "light", "values": [1, 2]}), "takes 1 value, not 2"),
        (json!({"name": "light", "values": ["a"]}), "`values` must be a list of numbers"),
        (json!({"name": "light", "values": "1"}), "`values` must be a list of numbers"),
    ] {
        let err = run(&mut f, "sensor", p.clone()).expect_err(&p.to_string());
        assert!(err.contains(says), "{p}: {err}");
    }
    assert!(console(&f).is_empty());
    // #4750: back to what it read at boot, whatever it was set to.
    let reset = run(&mut f, "sensor", json!({"name": "acceleration", "reset": true})).expect("reset");
    assert_eq!(reset, json!({"name": "acceleration", "values": [0.0, 9.80665, 0.0]}));
    assert_eq!(console(&f), ["sensor set acceleration 0:9.80665:0", "sensor get acceleration"]);
}

#[test]
fn shake_swings_the_accelerometer_and_puts_it_back() {
    let mut f = fixture("shake");
    run(&mut f, "sensor", json!({"name": "acceleration", "values": [0, 9.5, 1]})).expect("rest");
    console(&f);
    assert_eq!(run(&mut f, "shake", json!({"duration_ms": 200, "intensity": 20})), Ok(json!({"backend_used": "native"})));
    assert_eq!(
        console(&f),
        [
            "sensor get acceleration",
            "sensor set acceleration 20:9.5:1",
            "sensor set acceleration -20:9.5:1",
            "sensor set acceleration 20:9.5:1",
            "sensor set acceleration -20:9.5:1",
            "sensor set acceleration 0:9.5:1",
        ]
    );
    for (p, says) in [
        (json!({"intensity": 0}), "shake intensity 0 must be above 0"),
        (json!({"intensity": "hard"}), "`intensity` must be a number"),
        (json!({"duration_ms": 60001}), "at most 60 s"),
        (json!({"duration_ms": -1}), "duration_ms must be a whole number"),
        // `backend` is iOS's (#2486): Android's shake has one path.
        (json!({"backend": "native"}), "`shake` on Android has one path and takes no `backend`"),
    ] {
        let err = run(&mut f, "shake", p.clone()).expect_err(&p.to_string());
        assert!(err.contains(says), "{p}: {err}");
    }
    assert!(console(&f).is_empty());
}

#[test]
fn a_canceled_shake_puts_the_accelerometer_back_and_returns_promptly() {
    let mut f = fixture("shakecancel");
    run(&mut f, "sensor", json!({"name": "acceleration", "values": [0, 9.5, 1]})).expect("rest");
    console(&f);
    let asked = std::cell::Cell::new(0);
    let hooks = crate::CallHooks {
        canceled: Box::new(move || {
            asked.set(asked.get() + 1);
            asked.get() > 3
        }),
        progress: Box::new(|_| {}),
    };
    let started = std::time::Instant::now();
    let err = crate::with_call_hooks(hooks, || run(&mut f, "shake", json!({"duration_ms": 60000, "intensity": 20}))).expect_err("canceled");
    assert!(err.starts_with("canceled"), "{err}");
    assert!(started.elapsed() < std::time::Duration::from_secs(2), "{:?}", started.elapsed());
    assert_eq!(
        console(&f),
        [
            "sensor get acceleration",
            "sensor set acceleration 20:9.5:1",
            "sensor set acceleration -20:9.5:1",
            "sensor set acceleration 20:9.5:1",
            "sensor set acceleration 0:9.5:1",
        ]
    );
}

#[test]
fn motion_trace_records_the_motion_sensors_the_device_lists() {
    let mut f = fixture("tracerecord");
    let out = run(&mut f, "motion_trace", json!({"action": "record", "duration_ms": 100, "interval_ms": 20})).expect("record");
    assert_eq!(
        (out["sensors"].clone(), out["interval_ms"].clone(), out["duration_ms"].clone()),
        (json!(["acceleration"]), json!(20), json!(100))
    );
    // The accelerometer held still: one row, its first reading.
    let samples = out["samples"].as_array().expect("samples");
    assert_eq!(samples.len(), 1, "{samples:?}");
    assert_eq!((samples[0]["sensor"].clone(), samples[0]["values"].clone()), (json!("acceleration"), json!([0.0, 9.80665, 0.0])));
    let lines = console(&f);
    assert_eq!(lines[0], "sensor status");
    assert!(lines.len() >= 6 && lines[1..].iter().all(|l| l == "sensor get acceleration"), "{lines:?}");
    let named = run(&mut f, "motion_trace", json!({"action": "record", "sensors": ["light"], "duration_ms": 1})).expect("light");
    assert_eq!(named["samples"][0], json!({"t_ms": named["samples"][0]["t_ms"], "sensor": "light", "values": [400.0]}));
    assert!(!console(&f).contains(&"sensor status".to_owned()), "named sensors aren't listed first");
}

#[test]
fn a_recorded_trace_replays_at_its_times_and_puts_the_sensors_back() {
    let mut f = fixture("tracereplay");
    let trace = json!({"samples": [
        {"t_ms": 60, "sensor": "acceleration", "values": [-20, 9.8, 0]},
        {"t_ms": 0, "sensor": "acceleration", "values": [20, 9.8, 0]},
        {"t_ms": 30, "sensor": "acceleration", "values": [0, 9.8, 5]},
    ]});
    let started = std::time::Instant::now();
    let out = run(&mut f, "motion_trace", json!({"action": "replay", "trace": trace})).expect("replay");
    assert!(started.elapsed() >= std::time::Duration::from_millis(60), "paced to the last sample");
    assert_eq!(out, json!({"samples": 3, "sensors": ["acceleration"], "duration_ms": 60, "restored": true}));
    assert_eq!(
        console(&f),
        [
            "sensor get acceleration",
            "sensor set acceleration 20:9.8:0",
            "sensor set acceleration 0:9.8:5",
            "sensor set acceleration -20:9.8:0",
            "sensor set acceleration 0:9.80665:0",
        ]
    );
    let csv = "t_ms,sensor,x,y,z\n# a tilt\n0, acceleration, 1, 2, 3\n10,acceleration,4,5,6\n";
    let out = run(&mut f, "motion_trace", json!({"action": "replay", "csv": csv, "hold_last": true})).expect("csv");
    assert_eq!(out["restored"], false);
    assert_eq!(console(&f), ["sensor get acceleration", "sensor set acceleration 1:2:3", "sensor set acceleration 4:5:6"]);
    // record's own samples, alone, replay too.
    let samples = json!([{"t_ms": 0, "sensor": "acceleration", "values": [0, 9.80665, 0]}]);
    assert_eq!(run(&mut f, "motion_trace", json!({"action": "replay", "trace": samples})).expect("samples")["samples"], 1);
}

#[test]
fn motion_trace_refuses_bad_parameters_before_the_console() {
    let mut f = fixture("traceparams");
    let one = json!([{"t_ms": 0, "sensor": "acceleration", "values": [0, 0, 0]}]);
    for (p, says) in [
        (json!({}), "missing string parameter `action`"),
        (json!({"action": "play"}), "unknown motion_trace action `play`"),
        (json!({"action": "record", "duration_ms": 60001}), "at most 60 s"),
        (json!({"action": "record", "duration_ms": 0}), "above 0"),
        (json!({"action": "record", "interval_ms": 5}), "interval_ms must be a whole number from 10 to 1000"),
        (json!({"action": "record", "sensors": ["smell"]}), "unknown sensor `smell`"),
        (json!({"action": "record", "sensors": []}), "`sensors` is empty"),
        (json!({"action": "record", "sensors": "acceleration"}), "`sensors` must be a list"),
        (json!({"action": "record", "trace": one}), "`record` takes no `trace`"),
        (json!({"action": "replay"}), "needs a `trace`"),
        (json!({"action": "replay", "trace": one, "csv": "0,light,1"}), "not both"),
        (json!({"action": "replay", "trace": one, "duration_ms": 5}), "`replay` takes no `duration_ms`"),
        (json!({"action": "replay", "trace": []}), "no samples"),
        (json!({"action": "replay", "trace": {"rows": []}}), "has no `samples`"),
        (json!({"action": "replay", "trace": [{"t_ms": -1, "sensor": "light", "values": [1]}]}), "t_ms must be a whole number"),
        (json!({"action": "replay", "trace": [{"t_ms": 0, "sensor": "light", "values": [1, 2]}]}), "takes 1 value, not 2"),
        (json!({"action": "replay", "trace": [{"t_ms": 60001, "sensor": "light", "values": [1]}]}), "past the 60 s"),
        (json!({"action": "replay", "trace": "{nope"}), "`trace` isn't JSON"),
        (json!({"action": "replay", "trace": "/nonexistent/trace.json"}), "/nonexistent/trace.json"),
        (json!({"action": "replay", "csv": "0,light"}), "csv line 1 has no values"),
        (json!({"action": "replay", "csv": "soon,light,1\n"}), "t_ms `soon` isn't a whole number"),
        (json!({"action": "replay", "csv": "0,light,bright\n"}), "value `bright` isn't a number"),
        (json!({"action": "replay", "csv": "0,smell,1\n"}), "unknown sensor `smell`"),
    ] {
        let err = run(&mut f, "motion_trace", p.clone()).expect_err(&p.to_string());
        assert!(err.contains(says), "{p}: {err}");
    }
    assert!(console(&f).is_empty());
}

#[test]
fn a_canceled_replay_puts_the_sensors_back() {
    let mut f = fixture("tracecancel");
    let trace =
        json!([{"t_ms": 0, "sensor": "acceleration", "values": [1, 2, 3]}, {"t_ms": 59000, "sensor": "acceleration", "values": [4, 5, 6]}]);
    let asked = std::cell::Cell::new(0);
    let hooks = crate::CallHooks {
        canceled: Box::new(move || {
            asked.set(asked.get() + 1);
            asked.get() > 2
        }),
        progress: Box::new(|_| {}),
    };
    let started = std::time::Instant::now();
    let err =
        crate::with_call_hooks(hooks, || run(&mut f, "motion_trace", json!({"action": "replay", "trace": trace}))).expect_err("canceled");
    assert!(err.starts_with("canceled"), "{err}");
    assert!(started.elapsed() < std::time::Duration::from_secs(2), "{:?}", started.elapsed());
    assert_eq!(console(&f), ["sensor get acceleration", "sensor set acceleration 1:2:3", "sensor set acceleration 0:9.80665:0"]);
}

#[test]
fn sms_refuses_a_text_that_would_cross_the_consoles_line() {
    let mut f = fixture("smscap");
    let text = format!("{}kill", "a".repeat(4084));
    let err = run(&mut f, "sms", json!({"from": "1", "text": text})).expect_err("long");
    assert!(err.contains("over the 1024"), "{err}");
    assert!(run(&mut f, "sms", json!({"from": "1", "text": "a\u{0}kill"})).is_err());
    assert!(console(&f).is_empty());
}

#[test]
fn a_device_that_isnt_running_says_so() {
    let mut f = fixture("stopped");
    drop(std::fs::remove_dir_all(f.root.join("running")));
    for method in METHODS {
        let p = match *method {
            "sms" => json!({"from": "1", "text": "hi"}),
            "motion_trace" => json!({"action": "record"}),
            _ => json!({}),
        };
        let err = run(&mut f, method, p).expect_err(method);
        assert!(err.contains("isn't running") || err.contains("boot it first"), "{method}: {err}");
    }
}
