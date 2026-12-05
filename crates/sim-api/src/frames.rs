//! `frames` and `frame_stats` (#665): the always-on frame monitor and an app's own frame report.
//!
//! **`frames`** (Tier A) reads a device's [`sim_core::frames::FrameMonitor`] rollup: on Android emu's, over its
//! console (`frames stats`, [`sim_android::Device::frame_rollup`]), stamped as the guest posts;
//! on iOS this process's own, fed by the framebuffer's frame callback. An iOS monitor starts on
//! the first `frames` call for a device (the call then waits a second for frames to count) and
//! runs while the device stays booted: a parked thread that looks at the device every 2 s, and a
//! callback that records each frame. Neither reads pixels or runs anything in the device.
//!
//! **`frame_stats`** (Tier B) runs only when called: Android's `dumpsys gfxinfo` for the
//! foreground app or `bundle_id`, kept for [`STATS_TTL`] so readers polling faster share one
//! shell. iOS has no per-app frame detail without Instruments (#676).
//!
//! **Series** (#664): [`install_series_sink`] is the seam the time-series store plugs into, and
//! [`record_series`] writes one pass of every booted device's last window to it; a store's
//! recorder calls it every interval, with the host's `host.load_per_cpu` beside each device's
//! samples ([`crate::StoreSink`] is the store's sink; `simee serve` installs it only when
//! `SIMEE_PERF_SAMPLE` asks, #1248). Until a sink is installed nothing polls.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_core::frames::{AppFrameStats, DEFAULT_WINDOW_S, MAX_WINDOW_S, Rollup, SeriesSink};
use sim_core::platform::Platform;

use crate::params::str_param;

/// The methods this module answers.
pub const METHODS: &[&str] = &["frames", "frame_stats"];

/// How long an app's frame report is reused: Tier B polls at most this often per app.
pub const STATS_TTL: Duration = Duration::from_secs(5);

/// Why iOS has no Tier B yet.
pub const IOS_STATS_UNAVAILABLE: &str = "per-app frame detail on iOS needs Instruments' hitches, not yet reachable without it (#676); `frames` has the device's rate and long frames";

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// `window_s`: in (0, [`MAX_WINDOW_S`]], by default [`DEFAULT_WINDOW_S`].
pub fn window(p: &Value) -> Result<f64, String> {
    match p.get("window_s") {
        None | Some(Value::Null) => Ok(DEFAULT_WINDOW_S),
        Some(v) => match v.as_f64() {
            Some(w) if w > 0.0 && w <= MAX_WINDOW_S => Ok(w),
            _ => Err(format!("`window_s` must be a number of seconds in (0, {MAX_WINDOW_S}], not {v}")),
        },
    }
}

/// A rollup as `frames` returns it: the device, its platform, where the frames were counted, and
/// the [`Rollup`]'s fields with the HUD's jank level.
pub fn rollup_json(device: &str, platform: Platform, source: &str, r: &Rollup) -> Value {
    let mut v = serde_json::to_value(r).unwrap_or(Value::Null);
    let jank = match r.jank() {
        sim_core::frames::Jank::Smooth => "none",
        sim_core::frames::Jank::Some => "some",
        sim_core::frames::Jank::Bad => "bad",
    };
    if let Value::Object(o) = &mut v {
        o.insert("device".into(), json!(device));
        o.insert("platform".into(), json!(platform));
        o.insert("source".into(), json!(source));
        o.insert("jank".into(), json!(jank));
    }
    v
}

/// What counted the frames, as `frames` reports it.
pub const ANDROID_SOURCE: &str = "emu: guest posts";
pub const IOS_SOURCE: &str = "framebuffer frame callback";

/// The Android backend's `frames` and `frame_stats`.
pub fn android(android: &sim_android::Android, d: &sim_android::Device, method: &str, p: &Value) -> Result<Value, String> {
    match method {
        "frames" => {
            let r = d.frame_rollup(window(p)?)?;
            Ok(rollup_json(&d.info.udid, Platform::Android, ANDROID_SOURCE, &r))
        }
        "frame_stats" => {
            let package = str_param(p, "bundle_id");
            let key = (d.info.udid.clone(), package.map(str::to_owned));
            if p.get("reset").and_then(Value::as_bool).unwrap_or(false) {
                // A reset changes what the next read says: read fresh, and drop what was shared.
                let stats = d.adb(android)?.app_frame_stats(package, true);
                lock(stats_cache()).retain(|(udid, _), _| *udid != d.info.udid);
                return app_stats_json(&d.info.udid, &stats?, Duration::ZERO, true);
            }
            let stats = cached(key, || d.adb(android)?.app_frame_stats(package, false))?;
            app_stats_json(&d.info.udid, &stats.0, stats.1, false)
        }
        other => Err(format!("`{other}` isn't a frames method")),
    }
}

fn app_stats_json(device: &str, s: &AppFrameStats, age: Duration, reset: bool) -> Result<Value, String> {
    let mut v = serde_json::to_value(s).map_err(|e| e.to_string())?;
    if let Value::Object(o) = &mut v {
        o.insert("device".into(), json!(device));
        o.insert("platform".into(), json!(Platform::Android));
        let source = if reset {
            "dumpsys gfxinfo (since the app's stats were last reset); reset afterwards, the next read starts from zero"
        } else {
            "dumpsys gfxinfo (since the app's stats were last reset)"
        };
        o.insert("source".into(), json!(source));
        o.insert("reset".into(), json!(reset));
        o.insert("age_ms".into(), json!(age.as_millis() as u64));
    }
    Ok(v)
}

type StatsKey = (String, Option<String>);
type StatsResult = Result<AppFrameStats, String>;

/// The last report (or failure) per (device, app asked for), and when it was read.
fn stats_cache() -> &'static Mutex<HashMap<StatsKey, (Instant, StatsResult)>> {
    static CACHE: OnceLock<Mutex<HashMap<StatsKey, (Instant, StatsResult)>>> = OnceLock::new();
    CACHE.get_or_init(Mutex::default)
}

/// The report for `key` if one was read within [`STATS_TTL`], else `read`'s (kept), with its age.
/// A failure (no app in the foreground, not running) is kept for the same time: clients poll, and
/// each read is two adb shells.
fn cached(key: StatsKey, read: impl FnOnce() -> StatsResult) -> Result<(AppFrameStats, Duration), String> {
    let now = Instant::now();
    if let Some((at, s)) = lock(stats_cache()).get(&key).filter(|(at, _)| now.duration_since(*at) < STATS_TTL) {
        return s.clone().map(|s| (s, now.duration_since(*at)));
    }
    let fresh = read();
    let mut cache = lock(stats_cache());
    cache.retain(|_, (at, _)| now.duration_since(*at) < STATS_TTL);
    cache.insert(key, (now, fresh.clone()));
    fresh.map(|s| (s, Duration::ZERO))
}

/// The store's sink (#664), once installed.
fn sink() -> &'static OnceLock<Arc<dyn SeriesSink>> {
    static SINK: OnceLock<Arc<dyn SeriesSink>> = OnceLock::new();
    &SINK
}

/// Installs the time-series store's sink (#664), once per process; false if one already was.
/// [`record_series`] writes to it.
pub fn install_series_sink(store: Arc<dyn SeriesSink>) -> bool {
    sink().set(store).is_ok()
}

/// One pass of the series: every booted device's last `window_s` seconds ([`Rollup::samples`])
/// to the installed sink, stamped `unix_ms`; the sampler's window is its interval (at most the
/// 10 s a frame source reads back, which caps the interval), so passes leave no gap. Returns the devices written, and nothing runs without a sink. A device that
/// can't be read (a stock emulator, one shutting down) is skipped; the next pass tries again.
pub fn record_series(s: &mut crate::Session, unix_ms: u64, window_s: f64) -> usize {
    let Some(sink) = sink().get().cloned() else { return 0 };
    record_into(s, unix_ms, window_s, host_load(), None, &*sink)
}

/// One pass over `only`'s devices (the booted ones among them) into `sink`, which is the
/// caller's own: the recordings' perf window (#1045) reads the devices it records, once a second,
/// and never the installed sink or the other devices.
pub(crate) fn record_devices(s: &mut crate::Session, unix_ms: u64, window_s: f64, only: &[String], sink: &dyn SeriesSink) -> usize {
    record_into(s, unix_ms, window_s, None, Some(only), sink)
}

/// The host's 1-minute load over its CPUs, now: what each device's pass records as
/// `host.load_per_cpu`, the series `perf_check` reads to tell a window recorded under load.
fn host_load() -> Option<f64> {
    let h = sim_host::sample();
    h.load.map(|l| l.one / h.cpus.max(1) as f64)
}

/// A sink that keeps the host's load over CPUs with every device's samples (none when the host
/// can't say), so Android's and iOS's passes both record `host.load_per_cpu`.
struct WithLoad<'a>(Option<f64>, &'a dyn SeriesSink);

impl SeriesSink for WithLoad<'_> {
    fn append(&self, device: &str, unix_ms: u64, samples: &[(&'static str, f64)]) {
        let mut all = samples.to_vec();
        all.extend(self.0.map(|l| (sim_core::perf::budget::HOST_LOAD_METRIC, l)));
        self.1.append(device, unix_ms, &all);
    }
}

/// A pass at `unix_ms` over the last `window_s` seconds; `load` is the host's load over CPUs,
/// recorded with each device's samples; `only` limits it to those devices.
fn record_into(
    s: &mut crate::Session,
    unix_ms: u64,
    window_s: f64,
    load: Option<f64>,
    only: Option<&[String]>,
    sink: &dyn SeriesSink,
) -> usize {
    let sink = &WithLoad(load, sink);
    let mut written = 0;
    let backend = s.android.backend().clone();
    for info in backend
        .devices()
        .into_iter()
        .filter(|d| d.state == sim_core::device::DeviceState::Booted && only.is_none_or(|o| o.contains(&d.udid)))
    {
        if let Ok(r) = backend.device(&info.udid).and_then(|d| d.frame_rollup(window_s)) {
            sink.append(&info.udid, unix_ms, &r.samples());
            written += 1;
        }
    }
    written + crate::ios::record_frames(&mut s.ios, unix_ms, window_s, only, sink)
}

/// The iOS frame monitors this process runs, one per device (macOS only).
#[cfg(target_os = "macos")]
pub mod ios {
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex, OnceLock};
    use std::time::Duration;

    use sim_core::frames::{DEFAULT_VSYNC_HZ, FrameMonitor, Rollup, now_ns};

    use super::lock;

    /// How often a monitor's thread looks at whether its device is still booted.
    const CHECK: Duration = Duration::from_secs(2);
    /// How long a call that started a monitor waits for frames to count.
    pub const WARM_UP: Duration = Duration::from_secs(1);

    struct Watch {
        monitor: Arc<Mutex<FrameMonitor>>,
        alive: Arc<AtomicBool>,
    }

    fn watches() -> &'static Mutex<HashMap<String, Watch>> {
        static WATCHES: OnceLock<Mutex<HashMap<String, Watch>>> = OnceLock::new();
        WATCHES.get_or_init(Mutex::default)
    }

    /// The UDIDs with a running monitor.
    pub fn watched() -> Vec<String> {
        let mut w = lock(watches());
        w.retain(|_, w| w.alive.load(Ordering::Relaxed));
        w.keys().cloned().collect()
    }

    /// Device `udid`'s rollup over `window_s`, starting its monitor (and waiting [`WARM_UP`]) if
    /// none runs. `open` connects to the device's set on the monitor's own thread.
    pub fn rollup(udid: &str, window_s: f64, open: crate::ios::Opener, set: Option<String>) -> Result<Rollup, String> {
        let (monitor, fresh) = monitor(udid, open, set)?;
        if fresh {
            std::thread::sleep(WARM_UP);
        }
        Ok(lock(&monitor).rollup(now_ns(), window_s))
    }

    /// What the sampler knows of a device whose monitor it is starting.
    #[derive(Default)]
    struct Start {
        backoff: sim_core::backoff::Backoff,
        in_flight: bool,
    }

    fn starts() -> &'static Mutex<HashMap<String, Start>> {
        static STARTS: OnceLock<Mutex<HashMap<String, Start>>> = OnceLock::new();
        STARTS.get_or_init(Mutex::default)
    }

    /// Starts device `udid`'s monitor if none runs, on a thread of its own: registering the frame
    /// callback can take up to 10 s, which the caller (the sampler's pass) never waits for. A start
    /// that fails is not tried again at once: each failure in a row doubles the wait
    /// ([`sim_core::backoff`]), and one start per device is in flight at a time (#1248).
    pub fn start_in_background(udid: &str, open: crate::ios::Opener, set: Option<String>) {
        {
            let mut s = lock(starts());
            let start = s.entry(udid.to_owned()).or_default();
            if start.in_flight || !start.backoff.due(std::time::Instant::now()) {
                return;
            }
            start.in_flight = true;
        }
        let id = udid.to_owned();
        let spawned = std::thread::Builder::new().name(format!("frames-start-{udid}")).spawn(move || {
            let started = monitor(&id, open, set).map(|_| ());
            finish_start(&id, started.is_ok());
        });
        if spawned.is_err() {
            finish_start(udid, false);
        }
    }

    fn finish_start(udid: &str, ok: bool) {
        if let Some(start) = lock(starts()).get_mut(udid) {
            start.in_flight = false;
            if ok {
                start.backoff.succeeded();
            } else {
                start.backoff.failed(std::time::Instant::now());
            }
        }
    }

    /// Forgets the start state of devices not in `booted`: a device that shut down starts afresh
    /// when it boots again.
    pub fn forget_except(booted: &[String]) {
        lock(starts()).retain(|udid, start| start.in_flight || booted.contains(udid));
    }

    /// A running monitor's rollup, without starting one.
    pub fn running(udid: &str, window_s: f64) -> Option<Rollup> {
        let w = lock(watches());
        let watch = w.get(udid).filter(|w| w.alive.load(Ordering::Relaxed))?;
        Some(lock(&watch.monitor).rollup(now_ns(), window_s))
    }

    fn monitor(udid: &str, open: crate::ios::Opener, set: Option<String>) -> Result<(Arc<Mutex<FrameMonitor>>, bool), String> {
        if let Some(watch) = lock(watches()).get(udid).filter(|w| w.alive.load(Ordering::Relaxed)) {
            return Ok((watch.monitor.clone(), false));
        }
        // Register outside the shared lock (it waits up to 10 s): other devices' calls go on.
        let monitor = Arc::new(Mutex::new(FrameMonitor::new(DEFAULT_VSYNC_HZ, now_ns())));
        let alive = Arc::new(AtomicBool::new(true));
        let (tx, rx) = std::sync::mpsc::channel();
        let (m, a, id) = (monitor.clone(), alive.clone(), udid.to_owned());
        std::thread::Builder::new()
            .name(format!("frames-{udid}"))
            .spawn(move || watch(&id, &m, &a, &*open, set.as_deref(), &tx))
            .map_err(|e| format!("frame monitor thread: {e}"))?;
        // The thread says whether the callback registered.
        match rx.recv_timeout(Duration::from_secs(10)) {
            Ok(Ok(())) => {}
            Ok(Err(e)) => return Err(e),
            Err(_) => return Err(format!("{udid}: the frame callback didn't register within 10 s")),
        }
        let mut w = lock(watches());
        if let Some(watch) = w.get(udid).filter(|w| w.alive.load(Ordering::Relaxed)) {
            // A concurrent call registered first: keep its monitor and stop ours.
            alive.store(false, Ordering::Relaxed);
            return Ok((watch.monitor.clone(), false));
        }
        w.insert(udid.to_owned(), Watch { monitor: monitor.clone(), alive });
        Ok((monitor, true))
    }

    /// The monitor's thread: registers the frame callback, then holds it while the device stays
    /// booted. The service's objects stay on this thread.
    fn watch(
        udid: &str,
        monitor: &Arc<Mutex<FrameMonitor>>,
        alive: &AtomicBool,
        open: &(dyn Fn(Option<&str>) -> Result<sim_coresim::Context, String> + Send + Sync),
        set: Option<&str>,
        ready: &std::sync::mpsc::Sender<Result<(), String>>,
    ) {
        let started = sim_coresim::autoreleasepool(|| -> Result<_, String> {
            let device = open(set)?.device(udid).map_err(|e| e.to_string())?;
            if device.state() != sim_core::device::DeviceState::Booted {
                return Err(format!("{} isn't booted", device.info().name));
            }
            let display = device.display().map_err(|e| e.to_string())?;
            let m = monitor.clone();
            // The callback runs on a service thread: one uncontended lock and a few stores.
            let watch = display.watch_frames(move || lock(&m).record(now_ns())).map_err(|e| format!("frame callback: {e}"))?;
            Ok((device, display, watch))
        });
        let (device, _display, _watch) = match started {
            Ok(held) => {
                let _ = ready.send(Ok(()));
                held
            }
            Err(e) => {
                alive.store(false, Ordering::Relaxed);
                let _ = ready.send(Err(e));
                return;
            }
        };
        while alive.load(Ordering::Relaxed) && sim_coresim::autoreleasepool(|| device.state()) == sim_core::device::DeviceState::Booted {
            std::thread::sleep(CHECK);
        }
        alive.store(false, Ordering::Relaxed);
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::Session;

    type Fake = fn(&sim_android::Android, &str) -> sim_android::testing::FakeEmulator;

    /// A session over one AVD `phone` in a fresh SDK under /tmp (a unix socket's path must fit),
    /// with `fake` standing in for its emulator.
    fn phone(tag: &str, fake: Fake) -> (Session, PathBuf, sim_android::testing::FakeEmulator) {
        let root = PathBuf::from("/tmp").join(format!("sa-frames-{tag}-{}", std::process::id()));
        // A self-hosted runner keeps /tmp: an earlier run whose process had this pid may have left
        // its SDK, AVDs and running-instance files here (#1256).
        let _ = std::fs::remove_dir_all(&root);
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
        let mut expected = sim_core::frames::METRICS.to_vec();
        expected.push("host.load_per_cpu");
        assert_eq!(names, expected, "the host's load rides with each device's samples");
        assert_eq!(samples.last().map(|s| s.1), Some(2.5));
        assert_eq!(samples[0].1, 59.8);
        assert!(fake.console.lock().expect("log").iter().any(|c| c == "frames stats 1"), "a 1 s window per 1 s pass");
        drop(got);
        assert!(record_into(&mut s, 1_700_000_010_000, 10.0, None, None, &sink) >= 1);
        assert!(fake.console.lock().expect("log").iter().any(|c| c == "frames stats 10"), "a pass reads its whole interval");
        let _ = std::fs::remove_dir_all(root);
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
            Ok(AppFrameStats { package: "com.example".into(), total_frames: 10, ..Default::default() })
        };
        let (first, age) = cached(key(), read).expect("read");
        assert_eq!((first.total_frames, age), (10, Duration::ZERO));
        let (again, _) = cached(key(), || -> Result<AppFrameStats, String> { panic!("read again within the TTL") }).expect("cached");
        assert_eq!(again, first);
        assert_eq!(reads.get(), 1);
        // Another app on the same device is read on its own.
        let e = cached(("dev-ttl".into(), None), || Err("no app is in the foreground".into())).expect_err("fails");
        assert!(e.contains("foreground"));
        // The failure is kept for the TTL too: no second read.
        let again = cached(("dev-ttl".into(), None), || panic!("a failed read ran again within the TTL")).expect_err("cached failure");
        assert_eq!(again, e);
        let v = app_stats_json("dev-ttl", &first, Duration::from_millis(1200), false).expect("json");
        assert_eq!((v["age_ms"].as_u64(), v["platform"].as_str()), (Some(1200), Some("android")));
        assert_eq!(v["reset"], json!(false));
        let v = app_stats_json("dev-ttl", &first, Duration::ZERO, true).expect("json");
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
}
