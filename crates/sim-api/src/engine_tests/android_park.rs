//! `simee-api-engine`'s `android_park::tests`: they call through the table (#2633).

mod of_source {
    #![allow(unused_imports)]
    pub(super) use sim_api_engine::android_park::*;
    pub(super) use std::path::PathBuf;
    pub(super) use std::time::{Duration, Instant};
    pub(super) use serde_json::{Value, json};
    pub(super) use sim_android::{Android, Device};
    pub(super) use sim_core::device_system::ClockRequest;
    pub(super) use sim_core::park_emu::{self, ANDROID_DIR, MIN_STEP_MS, Record};
    pub(super) use sim_core::platform::Platform;
    pub(super) use crate::params::opt_bool;
    pub(super) use crate::park::{BOARD, Flight, Prior, ms};
}
use of_source::*;


#[test]
fn records_are_one_json_file_per_avd_and_any_sees_only_them() {
    let root = sim_core::scratch::Scratch::short("sim-api-android-park-records");
    let records = Records::at(root.join("android"));
    assert!(!records.any(), "no directory yet");
    let r = Record {
        avd: "spare-1".into(),
        pid: 7,
        since_s: 1_795_000_000,
        lead_ns: -5,
        wall_skew_ms: None,
        wall_skew_s: None,
        balloon_before_mib: None,
    };
    let lock = records.lock("spare-1").expect("lock");
    records.write(&r).expect("write");
    drop(lock);
    assert_eq!(records.read("spare-1").expect("read"), Some(r));
    assert!(records.any());
    records.remove("spare-1").expect("remove");
    assert_eq!(records.read("spare-1").expect("read"), None);
    // A lock file, a stray and a name that isn't an AVD's aren't records.
    std::fs::write(root.join("android/spare-2.json.lock"), b"").expect("lock file");
    std::fs::write(root.join("android/.hidden.json"), b"{}").expect("stray");
    assert!(!records.any());
    assert!(records.read("../x").is_err());
    std::fs::write(root.join("android/bad.json"), b"not json").expect("bad");
    assert!(records.read("bad").expect_err("unparsable").contains("bad.json"));
}

// The fake emulator and adb are Unix-only (a console on TCP, adb as a shell script).
#[cfg(unix)]
use sim_android::testing::{FakeEmulator, fake_adb, fake_emulator, fake_stock_emulator};

/// AVD `pk-<tag>` on an API 36 image, with the fake adb, and its park records under the scratch.
/// Each test's AVD has its own name: the board of calls in flight is the process's, and other
/// tests' calls name `phone`.
#[cfg(unix)]
fn rig(tag: &str) -> (Android, sim_core::scratch::Scratch, Records) {
    let root = sim_core::scratch::Scratch::short(&format!("sa-park-{tag}"));
    let image = root.join("sdk/system-images/android-36/google_apis/arm64-v8a");
    std::fs::create_dir_all(&image).expect("image dir");
    std::fs::write(image.join("system.img"), b"s").expect("system.img");
    std::fs::write(image.join("source.properties"), "AndroidVersion.ApiLevel=36\nSystemImage.TagId=google_apis\n").expect("props");
    let mut android = Android::new(emu_avd::Env { sdk_root: Some(root.join("sdk")), avd_home: root.join("avd") });
    android.running_dir = Some(root.join("running"));
    android.create(&format!("pk-{tag}"), "system-images;android-36;google_apis;arm64-v8a", None).expect("create");
    let _ = fake_adb(&android);
    let records = Records::at(root.join("parked/android"));
    (android, root, records)
}

#[cfg(unix)]
fn clock_commands(emu: &FakeEmulator) -> Vec<String> {
    emu.console.lock().expect("console").iter().filter(|c| c.starts_with("clock")).cloned().collect()
}

#[cfg(unix)]
fn unsettled(_: &Value) -> Result<Value, String> {
    Err("system_server used 40% of a core".into())
}

#[test]
#[cfg(unix)]
fn a_park_freezes_the_guest_clock_and_an_unpark_resumes_it() {
    let (android, _root, records) = rig("cycle");
    let n = "pk-cycle";
    let emu = fake_emulator(&android, n);
    emu.clock.lock().expect("clock").1 = -2_000_000_000;
    let d = android.device(n).expect(n);
    // Unsettled, it is refused and nothing is frozen; settled, the settle check is reported.
    let e = park_in(&records, &android, &d, &json!({}), unsettled).expect_err("unsettled");
    assert!(e.contains("isn't settled") && e.contains("40% of a core") && e.contains("force: true"), "{e}");
    assert!(clock_commands(&emu).is_empty());
    let r = park_in(&records, &android, &d, &json!({}), |p| {
        assert_eq!(p["timeout_s"], 30);
        Ok(json!({"settle_s": 1.5}))
    })
    .expect("park");
    assert_eq!((&r["device"], &r["frozen"], &r["settle_check_s"]), (&json!(n), &json!(true), &json!(1.5)), "{r}");
    assert_eq!(clock_commands(&emu), ["clock freeze"], "no record: nothing to ask first");
    let record = records.read(n).expect("read").expect("recorded");
    assert_eq!((record.pid, record.lead_ns), (std::process::id() as i32, -2_000_000_000));
    // Parked again: left as it is.
    let again = park_in(&records, &android, &d, &json!({}), unsettled).expect("again");
    assert_eq!(again["note"], "already parked");
    // 0.4 s frozen: below a wall clock step, so adb is asked only whether it answers.
    emu.clock.lock().expect("clock").1 = -2_400_000_000;
    let u = unpark_device(&records, &android, &d, true, Duration::from_secs(5)).expect("unpark");
    assert_eq!((&u["parked"], &u["frozen_ms"], &u["ready"]), (&json!(true), &json!(400), &json!(true)), "{u}");
    assert!(u["ready_ms"].is_number() && u.get("clock_stepped_ms").is_none() && u.get("stale_record").is_none(), "{u}");
    assert!(!emu.clock.lock().expect("clock").0, "running again");
    assert_eq!(records.read(n).expect("read"), None);
    // Not parked: nothing to resume.
    let u = unpark_device(&records, &android, &d, true, Duration::from_secs(5)).expect("unpark");
    assert_eq!((&u["parked"], &u["frozen_ms"], &u["ready_ms"]), (&json!(false), &Value::Null, &Value::Null), "{u}");
}

/// `balloon_mib` (#2719): the balloon is inflated before the freeze, so the parked guest holds
/// that much less of the host, and the unpark gives the prior target back.
#[test]
#[cfg(unix)]
fn a_park_with_balloon_mib_inflates_first_and_the_unpark_lets_it_go() {
    let (android, _root, records) = rig("balloon");
    let n = "pk-balloon";
    let emu = fake_emulator(&android, n);
    let d = android.device(n).expect(n);
    let memory = |emu: &FakeEmulator| -> Vec<String> {
        emu.console
            .lock()
            .expect("console")
            .iter()
            .filter(|c| c.starts_with("memory") || c.starts_with("clock freeze"))
            .cloned()
            .collect()
    };
    let r = park_in(&records, &android, &d, &json!({"force": true, "balloon_mib": 1024}), unsettled).expect("park");
    assert_eq!((&r["balloon"]["target_mib"], &r["balloon"]["balloon_bytes"]), (&json!(1024), &json!(1u64 << 30)), "{r}");
    let order = memory(&emu);
    let target = order.iter().position(|c| c == "memory target 1024").expect("target set");
    assert!(target < order.iter().position(|c| c == "clock freeze").expect("frozen"), "inflated before the freeze: {order:?}");
    assert_eq!(records.read(n).expect("read").expect("record").balloon_before_mib, Some(0));
    let u = unpark_device(&records, &android, &d, true, Duration::from_secs(5)).expect("unpark");
    assert_eq!(u["balloon_target_mib"], json!(0), "{u}");
    assert_eq!(memory(&emu).last().map(String::as_str), Some("memory target 0"));
    // Bad values are refused before anything is asked of the device.
    for bad in [json!("lots"), json!(-1)] {
        let e = park_in(&records, &android, &d, &json!({"force": true, "balloon_mib": bad}), unsettled).expect_err("bad");
        assert!(e.contains("balloon_mib"), "{e}");
    }
}

/// A park that loses the race (another process parked the device while this one settled)
/// inflates nothing: it checks again under the lock before it touches the balloon.
#[test]
#[cfg(unix)]
fn a_park_that_loses_the_race_inflates_nothing() {
    let (android, _root, records) = rig("lost");
    let n = "pk-lost";
    let emu = fake_emulator(&android, n);
    let d = android.device(n).expect(n);
    let pid = emu_pid(&d).expect("pid");
    let r = park_in(&records, &android, &d, &json!({"balloon_mib": 512}), |_| {
        // The other process: records the park and freezes the guest, before this one locks.
        let lock = records.lock(n).expect("lock");
        records
            .write(&Record {
                avd: n.into(),
                pid,
                since_s: 1,
                lead_ns: 0,
                wall_skew_ms: None,
                wall_skew_s: None,
                balloon_before_mib: Some(0),
            })
            .expect("write");
        drop(lock);
        emu.clock.lock().expect("clock").0 = true;
        Ok(json!({"settle_s": 0.1}))
    })
    .expect("park");
    assert_eq!(r["note"], json!("already parked"), "{r}");
    let console = emu.console.lock().expect("console").clone();
    let targets: Vec<&str> = console.iter().filter(|c| c.starts_with("memory target")).map(String::as_str).collect();
    assert!(targets.is_empty(), "nothing inflated: {console:?}");
}

#[test]
#[cfg(unix)]
fn an_unpark_after_a_long_freeze_steps_the_wall_clock_or_says_why_not() {
    let (android, _root, records) = rig("step");
    let n = "pk-step";
    let emu = fake_emulator(&android, n);
    let d = android.device(n).expect(n);
    park_in(&records, &android, &d, &json!({"force": true}), unsettled).expect("forced park skips the settle check");
    emu.clock.lock().expect("clock").1 = -123_100_000_000;
    // The fake guest's `cmd alarm set-time` moves its fake `date`, so the step is set to host time
    // plus the skew recorded at the park (0) and read back.
    let u = unpark_device(&records, &android, &d, false, Duration::from_secs(5)).expect("unpark");
    assert_eq!((&u["parked"], &u["frozen_ms"], &u["clock_stepped_ms"]), (&json!(true), &json!(123_100), &json!(123_100)), "{u}");
    assert!(u.get("clock_error").is_none() && u.get("ready").is_none() && u["answer_ms"].is_number(), "{u}");
}

/// #3685: a park that starts while an unpark is between dropping the record and stepping the
/// guest's clock waits for the step, so it records the corrected skew, not the freeze's lag,
/// and the next unpark leaves the guest's clock on the host's.
#[test]
#[cfg(unix)]
fn a_park_right_after_an_unpark_records_the_stepped_clock() {
    let (android, _root, records) = rig("race");
    let n = "pk-race";
    let emu = fake_emulator(&android, n);
    let d = android.device(n).expect(n);
    let parked_at = crate::android_system::host_epoch_s();
    park_in(&records, &android, &d, &json!({"force": true}), unsettled).expect("park");
    // Frozen 30 s: the guest's wall clock lags the host's by as much until the unpark steps it.
    emu.clock.lock().expect("clock").1 = -30_000_000_000;
    fake_adb(&android).guest_clock_offset(-30);
    let reparked = std::thread::scope(|s| {
        let park = s.spawn(|| {
            // Parks as soon as the unpark has dropped the record, before its readiness wait.
            let until = Instant::now() + Duration::from_secs(30);
            while records.read(n).expect("read").is_some() && Instant::now() < until {
                std::thread::yield_now();
            }
            park_in(&records, &android, &d, &json!({"force": true}), unsettled)
        });
        let u = unpark_device(&records, &android, &d, true, Duration::from_secs(10)).expect("unpark");
        assert_eq!(u["clock_stepped_ms"], json!(30_000), "{u}");
        park.join().expect("park thread")
    });
    assert_eq!(reparked.expect("park")["frozen"], json!(true));
    // Within a loaded host's seconds of 0, as the auto-unpark test allows; never near -30 s.
    // The park runs while the unpark steps the clock, so a loaded Mac lags it by up to
    // 1.6 s (measured), which the millisecond skew shows: allow -5 s, here and after the next unpark.
    let slack = crate::android_system::host_epoch_s() - parked_at + 1;
    let record = records.read(n).expect("read").expect("parked again");
    assert!(record.wall_skew_ms.is_some_and(|s| (-5000..=slack * 1000).contains(&s)), "the lag was recorded: {record:?}");
    // Frozen another 30 s: the unpark sets host time plus that skew.
    emu.clock.lock().expect("clock").1 = -60_000_000_000;
    fake_adb(&android).guest_clock_offset(-30);
    let u = unpark_device(&records, &android, &d, true, Duration::from_secs(10)).expect("unpark");
    assert_eq!(u["clock_stepped_ms"], json!(30_000), "{u}");
    let skew = guest_skew_ms(&android, &d);
    assert!(skew.is_some_and(|s| (-5000..=(slack + 1) * 1000).contains(&s)), "the guest's clock was left behind: {skew:?}");
}

#[test]
#[cfg(unix)]
fn a_record_of_another_emu_is_stale_and_unparks_nothing() {
    let (android, _root, records) = rig("stale");
    let n = "pk-stale";
    let emu = fake_emulator(&android, n);
    let d = android.device(n).expect(n);
    let lock = records.lock(n).expect("lock");
    records
        .write(&Record {
            avd: n.into(),
            pid: 1,
            since_s: 1,
            lead_ns: 0,
            wall_skew_ms: None,
            wall_skew_s: None,
            balloon_before_mib: None,
        })
        .expect("write");
    drop(lock);
    // A method that needs the device finds the record stale and drops it.
    assert_eq!(ensure_unparked_in(&records, &android, n, "tap", false, &|| Ok(())), Ok(Prior::Untouched));
    assert_eq!(records.read(n).expect("read"), None);
    let lock = records.lock(n).expect("lock");
    records
        .write(&Record {
            avd: n.into(),
            pid: 1,
            since_s: 1,
            lead_ns: 0,
            wall_skew_ms: None,
            wall_skew_s: None,
            balloon_before_mib: None,
        })
        .expect("write");
    drop(lock);
    let u = unpark_device(&records, &android, &d, true, Duration::from_secs(5)).expect("unpark");
    assert_eq!((&u["parked"], &u["stale_record"], &u["parked_s"]), (&json!(false), &json!(true), &Value::Null), "{u}");
    assert_eq!(clock_commands(&emu), ["clock status"]);
    assert_eq!(records.read(n).expect("read"), None);
}

#[test]
#[cfg(unix)]
fn a_call_on_a_parked_device_unparks_it_unless_the_host_answers() {
    let (android, _root, records) = rig("before");
    let n = "pk-before";
    let emu = fake_emulator(&android, n);
    let d = android.device(n).expect(n);
    park_in(&records, &android, &d, &json!({"force": true}), unsettled).expect("park");
    assert_eq!(ensure_unparked_in(&records, &android, n, "devices", false, &|| Ok(())), Ok(Prior::Untouched));
    assert_eq!(ensure_unparked_in(&records, &android, n, "info", true, &|| Ok(())), Ok(Prior::Parked));
    // A screenshot reads the host's frame on iOS; on Android it reaches adb or the guest.
    let e = ensure_unparked_in(&records, &android, n, "screenshot", true, &|| Ok(())).expect_err("passive");
    assert!(e.starts_with(&format!("{n} is parked, and `screenshot` needs it running")), "{e}");
    assert!(emu.clock.lock().expect("clock").0, "still frozen");
    assert_eq!(ensure_unparked_in(&records, &android, n, "tap", false, &|| Ok(())), Ok(Prior::Unparked { wait: true }));
    assert!(!emu.clock.lock().expect("clock").0, "resumed");
    assert_eq!(records.read(n).expect("read"), None);
    assert_eq!(parked_states_in(&records, std::slice::from_ref(&d)).get(n), Some(&(false, None)));
    // A shutdown continues it without waiting; `devices` says it was parked, and since when.
    park_in(&records, &android, &d, &json!({"force": true}), unsettled).expect("park");
    let since = records.read(n).expect("read").expect("record").since_s;
    assert_eq!(parked_states_in(&records, std::slice::from_ref(&d)).get(n), Some(&(true, Some(since))));
    assert_eq!(ensure_unparked_in(&records, &android, n, "shutdown", false, &|| Ok(())), Ok(Prior::Unparked { wait: false }));
}

#[test]
#[cfg(unix)]
fn a_call_naming_the_device_any_way_is_busy_not_just_by_its_avd_name() {
    let (android, _root, _records) = rig("names");
    let n = "pk-names";
    let _emu = fake_emulator(&android, n);
    let d = android.device(n).expect(n);
    android.rename_avd(&d, "Pretty Spare").expect("rename");
    let flight =
        |q: &str| Flight { method: "tap".into(), query: q.into(), avd_home: android.avd_home().to_owned(), ..Flight::default() };
    let serial = d.running.as_ref().expect("running").serial();
    for q in [n, "booted", "Pretty Spare", serial.as_str()] {
        assert!(names(&android, &flight(q), n), "{q}");
    }
    for q in ["other-avd", "emulator-1", "A1B2C3D4-0000-0000-0000-000000000000"] {
        assert!(!names(&android, &flight(q), n), "{q}");
    }
    // An iOS call, and one of another AVD home, are on no device of this one (#5719).
    assert!(!names(&android, &Flight { platform: Some(Platform::Ios), ..flight("booted") }, n));
    assert!(names(&android, &Flight { platform: Some(Platform::Android), ..flight("booted") }, n));
    for q in [n, "booted"] {
        assert!(!names(&android, &Flight { avd_home: "/another/avd".into(), ..flight(q) }, n), "{q}");
    }
}

/// `booted` is the device it was when the call looked it up, not what it names once a park asks
/// (#5719): a second device boots while the call runs, and only its own one is busy.
#[test]
#[cfg(unix)]
fn a_call_on_the_booted_device_stays_its_own_after_another_boots() {
    let (android, _root, records) = rig("first");
    let (first, second) = ("pk-first", "pk-second");
    android.create(second, "system-images;android-36;google_apis;arm64-v8a", None).expect("create");
    let _one = fake_emulator(&android, first);
    let mut s = crate::session::Session::with_android(android.clone());
    let p = json!({"platform": "android"});
    let call = crate::park::board_call("logs", "booted", None, Some(Platform::Android), android.avd_home());
    assert_eq!(crate::table::resolve(&mut s, &p), Ok((Platform::Android, first.to_owned())));
    // A second device the call looks up isn't the one it is on.
    assert_eq!(crate::table::resolve(&mut s, &json!({"device": second})), Ok((Platform::Android, second.to_owned())));
    // Advertised under a process of its own: two fakes under this one's would share a file.
    let _two = sim_android::testing::fake_exiting_emulator(&android, second);
    assert!(android.device("booted").is_err(), "`booted` names neither now");
    let park = |avd: &str| park_in(&records, &android, &android.device(avd)?, &json!({"force": true}), unsettled);
    let busy = park(first).expect_err("its call would freeze");
    assert!(busy.contains("busy: `logs` running on it"), "{busy}");
    park(second).expect("no call is on it");
    drop(call);
    park(first).expect("the call is over");
}

#[test]
#[cfg(unix)]
fn an_auto_unpark_that_cant_step_the_clock_says_so_in_a_warning() {
    let (android, _root, records) = rig("warn");
    let n = "pk-warn";
    let emu = fake_emulator(&android, n);
    let d = android.device(n).expect(n);
    let parked_at = crate::android_system::host_epoch_s();
    park_in(&records, &android, &d, &json!({"force": true}), unsettled).expect("park");
    let mut record = records.read(n).expect("read").expect("record");
    // The fake's `date` prints whole seconds against the host's milliseconds, so 0 s of real
    // skew reads from -1 s, and each second a loaded host takes between the two reads adds
    // one: up to the seconds the park took, plus 1.
    let slack = crate::android_system::host_epoch_s() - parked_at + 1;
    assert!(
        record.wall_skew_ms.is_some_and(|s| (-5000..=slack * 1000).contains(&s)),
        "the fake guest's `date` reads the host's time (within {slack} s): {record:?}"
    );
    // A guest that is really 100 s ahead is told apart from that.
    fake_adb(&android).guest_clock_offset(100);
    let read_at = crate::android_system::host_epoch_s();
    let skew = guest_skew_ms(&android, &d);
    let slack = crate::android_system::host_epoch_s() - read_at + 1;
    assert!(skew.is_some_and(|s| (99_000..=(100 + slack) * 1000).contains(&s)), "a drifted guest clock shows its skew: {skew:?}");
    fake_adb(&android).guest_clock_offset(0);
    // A skew that puts host time plus it before 1970 can't be set: the unpark says so.
    record.wall_skew_ms = Some(-3_000_000_000_000);
    let lock = records.lock(n).expect("lock");
    records.write(&record).expect("write");
    drop(lock);
    emu.clock.lock().expect("clock").1 = -7_000_000_000;
    let prior = ensure_unparked_in(&records, &android, n, "tap", false, &|| Ok(())).expect("unparked");
    let Prior::UnparkedWith { wait: true, warning } = prior else { panic!("no warning: {prior:?}") };
    assert!(
        warning.starts_with("unparked, but ")
            && warning.contains("7000 ms behind and couldn't be stepped")
            && warning.contains("before 1970"),
        "{warning}"
    );
    assert_eq!(records.read(n).expect("read"), None);
    // A step that works has nothing to warn of.
    park_in(&records, &android, &d, &json!({"force": true}), unsettled).expect("park");
    // (A loaded host can still time a readiness probe out, which isn't what this checks.)
    match ensure_unparked_in(&records, &android, n, "tap", false, &|| Ok(())).expect("unparked") {
        Prior::Unparked { wait: true } => {}
        Prior::UnparkedWith { warning, .. } => assert!(!warning.contains("clock"), "{warning}"),
        other => panic!("{other:?}"),
    }
}

#[test]
#[cfg(unix)]
fn an_unparsable_record_is_reported_never_ignored() {
    let (android, _root, records) = rig("bad");
    let n = "pk-bad";
    let emu = fake_emulator(&android, n);
    let d = android.device(n).expect(n);
    let bad = |records: &Records| {
        let lock = records.lock(n).expect("lock");
        std::fs::write(records.dir.join(format!("{n}.json")), b"not json").expect("bad");
        drop(lock);
    };
    bad(&records);
    let e = park_in(&records, &android, &d, &json!({"force": true}), unsettled).expect_err("park");
    assert!(e.contains(&format!("{n}.json")), "{e}");
    assert!(clock_commands(&emu).is_empty(), "nothing frozen over a record it couldn't read");
    let e = ensure_unparked_in(&records, &android, n, "info", true, &|| Ok(())).expect_err("a read that can't unpark");
    assert!(e.contains("park record is unusable") && e.contains(&format!("{n}.json")), "{e}");
    // Anything that needs the device drops the record and says so.
    let prior = ensure_unparked_in(&records, &android, n, "tap", false, &|| Ok(())).expect("unparked");
    let Prior::UnparkedWith { warning, .. } = prior else { panic!("no warning: {prior:?}") };
    assert!(warning.contains("park record couldn't be read and was dropped"), "{warning}");
    assert_eq!(records.read(n).expect("read"), None);
    bad(&records);
    let u = unpark_device(&records, &android, &d, false, Duration::from_secs(5)).expect("unpark");
    assert!(u["record_error"].as_str().is_some_and(|e| e.contains("couldn't be read")), "{u}");
}

#[test]
#[cfg(unix)]
fn only_simee_emu_parks_a_booted_device() {
    let (android, _root, records) = rig("refuse");
    let n = "pk-refuse";
    let d = android.device(n).expect(n);
    let e = park_in(&records, &android, &d, &json!({"force": true}), unsettled).expect_err("not booted");
    assert!(e.contains("isn't booted"), "{e}");
    let _stock = fake_stock_emulator(&android, n);
    let d = android.device(n).expect(n);
    let e = park_in(&records, &android, &d, &json!({"force": true}), unsettled).expect_err("stock");
    assert!(e.contains("running under the stock emulator") && e.contains("needs simee's emu"), "{e}");
}

#[test]
fn options_default_to_a_checked_park_and_a_ready_unpark() {
    assert_eq!(park_options(&json!({})), Ok(false));
    assert_eq!(park_options(&json!({"force": true})), Ok(true));
    assert_eq!(unpark_options(&json!({})), Ok((true, READY_TIMEOUT)));
    assert_eq!(unpark_options(&json!({"ready": false, "ready_timeout_s": 5})), Ok((false, Duration::from_secs(5))));
    assert!(unpark_options(&json!({"ready_timeout_s": -1})).is_err());
}
