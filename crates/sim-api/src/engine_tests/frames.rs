//! `simee-api-engine`'s `frames::tests`: they call through the table (#2633).

mod of_source {
    #![allow(unused_imports)]
    pub(super) use sim_api_engine::frames::*;
    pub(super) use std::collections::HashMap;
    pub(super) use std::sync::{Arc, Mutex, OnceLock};
    pub(super) use std::time::{Duration, Instant};
    pub(super) use serde_json::{Value, json};
    pub(super) use sim_core::platform::Platform;
    pub(super) use sim_trace::frames::{AppFrames, DEFAULT_WINDOW_S, MAX_WINDOW_S, Rollup, SeriesSink};
    pub(super) use crate::params::str_param;
}
use of_source::*;

use sim_trace::frames::{AppFrameStats, Moving};

use crate::Session;

type Fake = fn(&sim_android::Android, &str) -> sim_android::testing::FakeEmulator;

/// A session over one AVD `phone` in a fresh SDK under /tmp (a unix socket's path must fit),
/// with `fake` standing in for its emulator.
fn phone(tag: &str, fake: Fake) -> (Session, sim_core::scratch::Scratch, sim_android::testing::FakeEmulator) {
    let root = sim_core::scratch::Scratch::short(&format!("sa-frames-{tag}"));
    // A self-hosted runner keeps /tmp: an earlier run whose process had this pid may have left
    // its SDK, AVDs and running-instance files here (#1256).
    let image = root.join("sdk/system-images/android-36/google_apis/arm64-v8a");
    std::fs::create_dir_all(&image).expect("image dir");
    std::fs::write(image.join("system.img"), b"s").expect("system.img");
    std::fs::write(image.join("source.properties"), "AndroidVersion.ApiLevel=36\nSystemImage.TagId=google_apis\n").expect("props");
    let mut android = sim_android::Android::new(emu_avd::Env { sdk_root: Some(root.join("sdk")), avd_home: root.join("avd") });
    android.running_dir = Some(root.join("running"));
    android.create("phone", "system-images;android-36;google_apis;arm64-v8a", None).expect("create");
    let emulator = fake(&android, "phone");
    let s = Session::with_android(android);
    // No simulators: a macOS host's own booted ones would be listed and have frame monitors
    // started on them by a pass (`record_into`), host state a test must not depend on.
    #[cfg(target_os = "macos")]
    let s = Session {
        ios: crate::ios::Session::with_opener(std::sync::Arc::new(|_| Err("no simulator service in this test".to_owned()))),
        ..s
    };
    (s, root, emulator)
}

#[test]
fn frames_reads_emus_monitor_over_its_console() {
    let (mut s, root, fake) = phone("read", sim_android::testing::fake_emulator);
    let r = crate::call_method(&mut s, "frames", &json!({"device": "phone", "window_s": 2})).expect("frames");
    assert_eq!(r["platform"], "android");
    assert_eq!(r["source"], ANDROID_SOURCE);
    assert_eq!(r["fps"], 59.8);
    assert_eq!(r["long"], 2);
    assert_eq!(r["jank"], "some");
    assert_eq!(r["idle"], false);
    assert_eq!(r["interval_p95_ms"], 17.2);
    assert!(fake.console.lock().expect("log").iter().any(|c| c == "frames stats 2"), "asked emu for the window");
    for bad in [json!(0), json!(11), json!("5")] {
        let e = crate::call_method(&mut s, "frames", &json!({"device": "phone", "window_s": bad})).expect_err("bad window");
        assert!(e.contains("window_s"), "{e}");
    }
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn an_emu_from_before_the_monitor_says_so() {
    let (mut s, root, _fake) = phone("old", sim_android::testing::fake_old_emulator);
    let e = crate::call_method(&mut s, "frames", &json!({"device": "phone"})).expect_err("no monitor");
    assert!(e.contains("predates the frame monitor"), "{e}");
    let _ = std::fs::remove_dir_all(root);
    let (mut s, root, _fake) = phone("stock", sim_android::testing::fake_stock_emulator);
    let e = crate::call_method(&mut s, "frames", &json!({"device": "phone"})).expect_err("stock");
    assert!(e.contains("needs simee's emu"), "{e}");
    let _ = std::fs::remove_dir_all(root);
}

/// One append: the device, when, and its samples.
type Append = (String, u64, Vec<(&'static str, f64)>);

/// Samples a [`SeriesSink`] got.
#[derive(Default)]
struct Recorded(Mutex<Vec<Append>>);

impl SeriesSink for Recorded {
    fn append(&self, device: &str, unix_ms: u64, samples: &[(&'static str, f64)]) {
        lock(&self.0).push((device.to_owned(), unix_ms, samples.to_vec()));
    }
}

#[test]
fn a_series_pass_writes_each_booted_devices_last_second() {
    let (mut s, root, fake) = phone("series", sim_android::testing::fake_emulator);
    // No sink installed in this process: nothing polls.
    assert_eq!(record_series(&mut s, 1, 1.0), 0);
    assert!(!fake.console.lock().expect("log").iter().any(|c| c.starts_with("frames stats")));
    let sink = Recorded::default();
    // Scoped to `phone`: a macOS host's booted simulators are never counted (#1258).
    let only = ["phone".to_owned()];
    assert_eq!(record_into(&mut s, 1_700_000_000_000, 1.0, Some(2.5), Some(&only), &sink), 1);
    let got = lock(&sink.0);
    let (device, at, samples) = &got[0];
    assert_eq!((device.as_str(), *at), ("phone", 1_700_000_000_000));
    let names: Vec<&str> = samples.iter().map(|(n, _)| *n).collect();
    let mut expected = sim_trace::frames::METRICS.to_vec();
    expected.push("host.load_per_cpu");
    assert_eq!(names, expected, "the host's load rides with each device's samples");
    assert_eq!(samples.last().map(|s| s.1), Some(2.5));
    assert_eq!(samples[0].1, 59.8);
    assert!(fake.console.lock().expect("log").iter().any(|c| c == "frames stats 1"), "a 1 s window per 1 s pass");
    drop(got);
    // The on-demand sampler's pass has the load too; a recording's window doesn't.
    let load = |sink: &Recorded| lock(&sink.0)[0].2.iter().any(|(n, _)| *n == "host.load_per_cpu");
    let (watched, recorded) = (Recorded::default(), Recorded::default());
    assert_eq!(record_device(&mut s, 1, 1.0, &only, &watched), 1);
    assert_eq!(record_devices(&mut s, 1, 1.0, &only, &recorded), 1);
    assert_eq!((load(&watched), load(&recorded)), (host_load().is_some(), false));
    assert!(record_into(&mut s, 1_700_000_010_000, 10.0, None, None, &sink) >= 1);
    assert!(fake.console.lock().expect("log").iter().any(|c| c == "frames stats 10"), "a pass reads its whole interval");
    let _ = std::fs::remove_dir_all(root);
}

/// The Performance pane's sampler listed the default set whatever set the window was limited to,
/// so its charts stayed empty there (#4022).
#[cfg(target_os = "macos")]
#[test]
fn a_pass_reads_the_device_set_of_its_process() {
    let asked = Arc::new(Mutex::new(Vec::new()));
    let seen = asked.clone();
    let mut s = Session {
        ios: crate::ios::Session::with_opener(Arc::new(move |set| {
            lock(&seen).push(set.map(str::to_owned));
            Err("no simulator service in this test".to_owned())
        })),
        ..Session::default()
    };
    s.ios.use_set(Ok(Some("/nonexistent/another-calls-set".into())));
    record_into(&mut s, 1, 1.0, None, Some(&["no-such-device".to_owned()]), &Recorded::default());
    assert_eq!(*lock(&asked), [crate::default_device_set().expect("set")]);
}

/// #6350: a recording's samples and `perf_watch`'s are read in their device's set, which a call named.
#[cfg(target_os = "macos")]
#[test]
fn a_pass_over_named_devices_reads_the_set_its_session_is_on() {
    let asked = Arc::new(Mutex::new(Vec::new()));
    let seen = asked.clone();
    let mut s = Session {
        ios: crate::ios::Session::with_opener(Arc::new(move |set| {
            lock(&seen).push(set.map(str::to_owned));
            Err("no simulator service in this test".to_owned())
        })),
        ..Session::default()
    };
    let private = Some("/nonexistent/a-calls-set".to_owned());
    s.ios.use_set(Ok(private.clone()));
    let only = ["no-such-device".to_owned()];
    record_devices(&mut s, 1, 1.0, &only, &Recorded::default());
    record_device(&mut s, 1, 1.0, &only, &Recorded::default());
    assert_eq!(*lock(&asked), [private.clone(), private]);
}

#[test]
fn a_pass_recorded_under_load_is_judged_loaded_when_checked_on_a_quiet_host() {
    let (mut s, root, _fake) = phone("series-load", sim_android::testing::fake_emulator);
    let store_dir = root.join("perf");
    let sink = crate::perf::StoreSink::new(sim_core::perf::store::Store::new(&store_dir));
    // A pass during a build (2.5 runnable tasks a CPU), then one on a calm host, a second apart.
    let t0 = 1_700_000_000_000u64;
    // Each pass writes `phone`'s one series; scoped to it, a macOS host's booted simulators
    // are neither counted nor watched (#1258).
    let only = ["phone".to_owned()];
    assert_eq!(record_into(&mut s, t0, 1.0, Some(2.5), Some(&only), &sink), 1);
    assert_eq!(record_into(&mut s, t0 + 1000, 1.0, Some(0.2), Some(&only), &sink), 1);
    drop(sink);
    let store = sim_core::perf::store::Store::new(&store_dir);
    let (t0, now) = (t0 as i64, t0 as i64 + 3_600_000);
    // Checked an hour later on a host that is quiet now: the window's own peak decides.
    let (peak, source) = crate::perf::window_host_load(&store, "phone", (t0, t0 + 1999), now, &|| Some(0.1)).expect("load");
    assert_eq!((peak, source), (Some(2.5), "window"));
    // The calm second alone is not loaded, even on a host that is busy now.
    let (calm, source) = crate::perf::window_host_load(&store, "phone", (t0 + 1000, t0 + 1999), now, &|| Some(3.0)).expect("load");
    assert_eq!((calm, source), (Some(0.2), "window"));
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn an_apps_report_is_read_at_most_once_per_ttl() {
    let key = || ("dev-ttl".to_owned(), Some("com.example".to_owned()));
    let reads = std::cell::Cell::new(0);
    let read = || {
        reads.set(reads.get() + 1);
        let stats = AppFrameStats { package: "com.example".into(), total_frames: 10, ..Default::default() };
        Ok(AppFrames { stats, moving: Moving { fps_moving: Some(59.9), moving_s: 2.0, idle_gaps: 3 } })
    };
    let (first, age) = cached(key(), read).expect("read");
    assert_eq!((first.stats.total_frames, age), (10, Duration::ZERO));
    let (again, _) = cached(key(), || -> Result<AppFrames, String> { panic!("read again within the TTL") }).expect("cached");
    assert_eq!(again, first);
    assert_eq!(reads.get(), 1);
    // Another app on the same device is read on its own.
    let e = cached(("dev-ttl".into(), None), || Err("no app is in the foreground".into())).expect_err("fails");
    assert!(e.contains("foreground"));
    // The failure is kept for the TTL too: no second read.
    let again = cached(("dev-ttl".into(), None), || panic!("a failed read ran again within the TTL")).expect_err("cached failure");
    assert_eq!(again, e);
    let v = app_stats_json("dev-ttl", Some(120.0), &first, Duration::from_millis(1200), false).expect("json");
    assert_eq!((v["total_frames"].as_u64(), v["fps_moving"].as_f64(), v["idle_gaps"].as_u64()), (Some(10), Some(59.9), Some(3)));
    assert_eq!(v["refresh_hz"].as_f64(), Some(120.0));
    assert_eq!((v["age_ms"].as_u64(), v["platform"].as_str()), (Some(1200), Some("android")));
    assert_eq!(v["reset"], json!(false));
    let v = app_stats_json("dev-ttl", None, &first, Duration::ZERO, true).expect("json");
    assert_eq!(v["refresh_hz"], Value::Null, "no AVD says it");
    assert_eq!(v["reset"], json!(true));
    assert!(v["source"].as_str().expect("source").contains("reset afterwards"));
}

#[test]
fn frames_is_a_read_only_observe_tool_on_both_platforms() {
    use crate::catalog::{Effect, Group, effect, group};
    for m in METHODS {
        assert_eq!(effect(m), Some(Effect::Read), "{m}");
        assert_eq!(group(m), Some(Group::Observe), "{m}");
        assert_eq!(crate::platforms(m), Platform::ALL, "{m}");
        assert!(!crate::catalog::CORE.contains(m), "{m}: outside core, the default tools/list keeps its budget");
    }
}
