//! `frames` and `frame_stats` (#665): the always-on frame monitor and an app's own frame report.
//!
//! **`frames`** (Tier A) reads a device's [`sim_trace::frames::FrameMonitor`] rollup: on Android emu's, over its
//! console (`frames stats`, [`sim_android::Device::frame_rollup`]), stamped as the guest posts;
//! on iOS this process's own, fed by the framebuffer's frame callback. An iOS monitor starts on
//! the first `frames` call for a device (the call then waits a second for frames to count) and
//! runs while the device stays booted and something reads it (`ios::IDLE`, two minutes): a parked thread that
//! looks at the device every 2 s, and a callback that records each frame. Neither reads pixels or
//! runs anything in the device.
//!
//! **`frame_stats`** (Tier B) runs only when called: Android's `dumpsys gfxinfo` for the
//! foreground app or `bundle_id`, kept for [`STATS_TTL`] so readers polling faster share one
//! shell. On iOS it is [`signposts`] (#676): Core Animation's `Commit` signposts from one
//! in-device `log stream`, started by the first call for a device and stopped after
//! [`signposts::IDLE`] without one; Instruments' hitches don't run on a simulator. `ui_updates`
//! reads that stream while it runs ([`signposts::join`], #2747) instead of starting a second one.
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
use sim_core::platform::Platform;
use sim_trace::frames::{AppFrames, DEFAULT_WINDOW_S, MAX_WINDOW_S, Rollup, SeriesSink};

use crate::params::str_param;

/// The methods this module answers.
pub const METHODS: &[&str] = &["frames", "frame_stats"];

/// How long an app's frame report is reused: Tier B polls at most this often per app.
pub const STATS_TTL: Duration = Duration::from_secs(5);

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
        sim_trace::frames::Jank::Smooth => "none",
        sim_trace::frames::Jank::Some => "some",
        sim_trace::frames::Jank::Bad => "bad",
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

/// `frame_stats` on iOS: the `refresh_hz` the display runs at (default 60).
pub fn refresh_hz(p: &Value) -> Result<f64, String> {
    match p.get("refresh_hz") {
        None | Some(Value::Null) => Ok(sim_trace::frames::DEFAULT_VSYNC_HZ),
        Some(v) => match v.as_f64() {
            Some(h) if (1.0..=240.0).contains(&h) => Ok(h),
            _ => Err(format!("`refresh_hz` must be a number in [1, 240], not {v}")),
        },
    }
}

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
                return app_stats_json(&d.info.udid, d.refresh_hz(), &stats?, Duration::ZERO, true);
            }
            let stats = cached(key, || d.adb(android)?.app_frame_stats(package, false))?;
            app_stats_json(&d.info.udid, d.refresh_hz(), &stats.0, stats.1, false)
        }
        other => Err(format!("`{other}` isn't a frames method")),
    }
}

fn app_stats_json(device: &str, refresh_hz: Option<f64>, s: &AppFrames, age: Duration, reset: bool) -> Result<Value, String> {
    let mut v = serde_json::to_value(s).map_err(|e| e.to_string())?;
    if let Value::Object(o) = &mut v {
        o.insert("device".into(), json!(device));
        o.insert("platform".into(), json!(Platform::Android));
        o.insert("refresh_hz".into(), json!(refresh_hz));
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
type StatsResult = Result<AppFrames, String>;

/// The last report (or failure) per (device, app asked for), and when it was read.
fn stats_cache() -> &'static Mutex<HashMap<StatsKey, (Instant, StatsResult)>> {
    static CACHE: OnceLock<Mutex<HashMap<StatsKey, (Instant, StatsResult)>>> = OnceLock::new();
    CACHE.get_or_init(Mutex::default)
}

/// The report for `key` if one was read within [`STATS_TTL`], else `read`'s (kept), with its age.
/// A failure (no app in the foreground, not running) is kept for the same time: clients poll, and
/// each read is two adb shells.
fn cached(key: StatsKey, read: impl FnOnce() -> StatsResult) -> Result<(AppFrames, Duration), String> {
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

/// The installed sink, if any: the store's writers are its, so another writer of the same device
/// (`signposts`' rows, #3305) goes through it.
pub(crate) fn installed_sink() -> Option<Arc<dyn SeriesSink>> {
    sink().get().cloned()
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
/// and never the installed sink or the other devices. They are read in the iOS device set `s` is on.
pub(crate) fn record_devices(s: &mut crate::Session, unix_ms: u64, window_s: f64, only: &[String], sink: &dyn SeriesSink) -> usize {
    record_in_set(s, unix_ms, window_s, None, Some(only), sink)
}

/// One pass over `device` into `sink`, with the host's load as [`record_series`] records it: the
/// on-demand sampler's (`device_sampler`), whose samples `perf_watch` answers. It is read in the iOS
/// device set `s` is on.
pub(crate) fn record_device(s: &mut crate::Session, unix_ms: u64, window_s: f64, device: &[String; 1], sink: &dyn SeriesSink) -> usize {
    record_in_set(s, unix_ms, window_s, host_load(), Some(device), sink)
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
/// recorded with each device's samples; `only` limits it to those devices. The sampler of every device
/// takes no call that names a set, so it reads the process's own (`SIMEE_SET` in the desktop,
/// `SIMEE_IOS_DEVICE_SET`), as a call naming none does.
fn record_into(
    s: &mut crate::Session,
    unix_ms: u64,
    window_s: f64,
    load: Option<f64>,
    only: Option<&[String]>,
    sink: &dyn SeriesSink,
) -> usize {
    s.ios.use_set(crate::default_device_set());
    record_in_set(s, unix_ms, window_s, load, only, sink)
}

/// [`record_into`], in the iOS device set `s` is on.
fn record_in_set(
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
    use std::time::{Duration, Instant};

    use sim_trace::frames::{DEFAULT_VSYNC_HZ, FrameMonitor, Rollup, now_ns};

    use super::lock;

    /// How often a monitor's thread looks at whether its device is still booted.
    const CHECK: Duration = Duration::from_secs(2);
    /// How long a call that started a monitor waits for frames to count.
    pub const WARM_UP: Duration = Duration::from_secs(1);
    /// How long a monitor nobody reads keeps running (#4022): a hidden Performance pane's stops by
    /// itself, and one a sampler (a pass at most every 10 s) or a polling client reads goes on.
    pub const IDLE: Duration = Duration::from_secs(120);

    struct Watch {
        monitor: Arc<Mutex<FrameMonitor>>,
        alive: Arc<AtomicBool>,
        used: Used,
    }

    /// When a monitor was last read, shared with its thread.
    #[derive(Clone)]
    struct Used(Arc<Mutex<Instant>>);

    impl Used {
        fn new(now: Instant) -> Used {
            Used(Arc::new(Mutex::new(now)))
        }

        fn touch(&self, now: Instant) {
            *lock(&self.0) = now;
        }

        fn idle(&self, now: Instant) -> bool {
            now.saturating_duration_since(*lock(&self.0)) >= IDLE
        }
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
    /// when it boots again. A pass over `only` some devices says nothing of the others, which may be in
    /// another device set.
    pub fn forget_except(booted: &[String], only: Option<&[String]>) {
        lock(starts()).retain(|udid, start| start.in_flight || booted.contains(udid) || only.is_some_and(|o| !o.contains(udid)));
    }

    /// A running monitor's rollup, without starting one.
    pub fn running(udid: &str, window_s: f64) -> Option<Rollup> {
        let w = lock(watches());
        let watch = w.get(udid).filter(|w| w.alive.load(Ordering::Relaxed))?;
        watch.used.touch(Instant::now());
        Some(lock(&watch.monitor).rollup(now_ns(), window_s))
    }

    fn monitor(udid: &str, open: crate::ios::Opener, set: Option<String>) -> Result<(Arc<Mutex<FrameMonitor>>, bool), String> {
        if let Some(watch) = lock(watches()).get(udid).filter(|w| w.alive.load(Ordering::Relaxed)) {
            watch.used.touch(Instant::now());
            return Ok((watch.monitor.clone(), false));
        }
        // Register outside the shared lock (it waits up to 10 s): other devices' calls go on.
        let monitor = Arc::new(Mutex::new(FrameMonitor::new(DEFAULT_VSYNC_HZ, now_ns())));
        let alive = Arc::new(AtomicBool::new(true));
        let (tx, rx) = std::sync::mpsc::channel();
        let used = Used::new(Instant::now());
        let (m, a, u, id) = (monitor.clone(), alive.clone(), used.clone(), udid.to_owned());
        std::thread::Builder::new()
            .name(format!("frames-{udid}"))
            .spawn(move || watch(&id, &m, (&a, &u), &*open, set.as_deref(), &tx))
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
            watch.used.touch(Instant::now());
            return Ok((watch.monitor.clone(), false));
        }
        w.insert(udid.to_owned(), Watch { monitor: monitor.clone(), alive, used });
        Ok((monitor, true))
    }

    /// The monitor's thread: registers the frame callback, then holds it while the device stays
    /// booted and something reads it ([`IDLE`]). The service's objects stay on this thread.
    fn watch(
        udid: &str,
        monitor: &Arc<Mutex<FrameMonitor>>,
        (alive, used): (&AtomicBool, &Used),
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
        while alive.load(Ordering::Relaxed)
            && !used.idle(Instant::now())
            && sim_coresim::autoreleasepool(|| device.state()) == sim_core::device::DeviceState::Booted
        {
            std::thread::sleep(CHECK);
        }
        alive.store(false, Ordering::Relaxed);
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn a_monitor_goes_idle_once_nothing_reads_it() {
            let t = Instant::now();
            let used = Used::new(t);
            let thread = used.clone();
            assert!(!thread.idle(t + IDLE - Duration::from_millis(1)));
            assert!(thread.idle(t + IDLE));
            used.touch(t + IDLE);
            assert!(!thread.idle(t + IDLE + Duration::from_secs(10)), "a read keeps it for another IDLE");
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use sim_trace::frames::{AppFrameStats, Moving};

    use super::*;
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
}

/// iOS's `frame_stats` (#676): per-app frames from Core Animation's `Commit` signposts
/// ([`sim_core::hitches`]). The stream is one `log stream --signpost` in the device, filtered
/// there; it feeds a bounded [`Tap`](sim_core::hitches::Tap) per device and runs while calls
/// keep coming. Nothing here needs macOS: the caller opens the stream, so tests feed a reader.
pub mod signposts {
    use std::collections::HashMap;
    use std::io::{BufRead, BufReader, Read};
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::{Arc, Mutex, OnceLock, mpsc};
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    use serde_json::{Value, json};
    use sim_core::hitches::{Hitches, Tap, UNAVAILABLE};
    use sim_core::platform::Platform;

    use super::lock;

    /// How long a stream nobody asks about keeps running.
    pub const IDLE: Duration = Duration::from_secs(120);
    /// The most a call that started a stream waits for commits to arrive.
    pub const WARM_UP: Duration = Duration::from_secs(3);
    /// The window `frame_stats` reads when `window_s` isn't given.
    pub const DEFAULT_WINDOW_S: f64 = 10.0;
    /// What counted the frames, as `frame_stats` reports it.
    pub const SOURCE: &str = "Core Animation Commit signposts (device unified log)";

    /// A running `log stream`: its output, and how to stop it.
    pub struct Stream {
        pub reader: Box<dyn Read + Send>,
        pub stop: Box<dyn Fn() + Send + Sync>,
    }

    /// What a stream's pump, its idle watchdog and `stop_all` share.
    struct Ctl {
        alive: AtomicBool,
        /// Last call, ms since `epoch`.
        used_ms: AtomicU64,
        epoch: Instant,
        stopped: AtomicBool,
        stop: Box<dyn Fn() + Send + Sync>,
        /// Consumers that joined this stream (#2747), by id: each gets every line from now on.
        joined: Mutex<Vec<(u64, mpsc::Sender<String>)>>,
        next_join: AtomicU64,
    }

    impl Ctl {
        /// Marks the stream dead and stops it, once.
        fn stop(&self) {
            self.stop_locked(&mut lock(&self.joined));
        }

        /// [`Ctl::stop`] for a caller that holds the `joined` lock: it can decide and stop without
        /// a `join` landing in between (#3412).
        fn stop_locked(&self, joined: &mut Vec<(u64, mpsc::Sender<String>)>) {
            self.alive.store(false, Ordering::Relaxed);
            // Their readers end with the stream.
            joined.clear();
            if !self.stopped.swap(true, Ordering::AcqRel) {
                (self.stop)();
            }
        }

        fn idle_for(&self) -> Duration {
            self.epoch.elapsed().saturating_sub(Duration::from_millis(self.used_ms.load(Ordering::Relaxed)))
        }

        fn touch(&self) {
            self.used_ms.store(u64::try_from(self.epoch.elapsed().as_millis()).unwrap_or(u64::MAX), Ordering::Relaxed);
        }
    }

    struct Watch {
        tap: Arc<Mutex<Tap>>,
        ctl: Arc<Ctl>,
        started: Instant,
    }

    fn watches() -> &'static Mutex<HashMap<String, Watch>> {
        static WATCHES: OnceLock<Mutex<HashMap<String, Watch>>> = OnceLock::new();
        WATCHES.get_or_init(Mutex::default)
    }

    fn unix_ns() -> u64 {
        SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX))
    }

    /// Reads `reader` into `tap` until it ends (the stream was stopped, or the device's `log` exited).
    fn pump(reader: Box<dyn Read + Send>, tap: Arc<Mutex<Tap>>, ctl: Arc<Ctl>) {
        let mut reader = BufReader::new(reader);
        let mut line = String::new();
        loop {
            line.clear();
            if matches!(reader.read_line(&mut line), Ok(0) | Err(_)) {
                break;
            }
            // Every line to the consumers that joined (#2747); a gone one is dropped.
            {
                let mut joined = lock(&ctl.joined);
                if !joined.is_empty() {
                    joined.retain(|(_, tx)| tx.send(line.clone()).is_ok());
                }
            }
            // Only a signpost line is worth the lock.
            if line.contains("signpostEvent") {
                lock(&tap).push_line(&line);
            }
        }
        ctl.stop();
    }

    /// Stops the stream after `idle` without a call, whether or not the device logs anything:
    /// a quiet device sends no line for the pump to notice the time on.
    fn watchdog(ctl: Arc<Ctl>, idle: Duration) {
        let tick = (idle / 4).clamp(Duration::from_millis(10), Duration::from_secs(5));
        while ctl.alive.load(Ordering::Relaxed) {
            std::thread::sleep(tick);
            expire_if_idle(&ctl, idle);
        }
    }

    /// One look of the watchdog: stops the stream when it has gone `idle` unused and no consumer reads it.
    fn expire_if_idle(ctl: &Ctl, idle: Duration) {
        expire_if_idle_between(ctl, idle, || {});
    }

    /// [`expire_if_idle`], running `between` after the idle check and before the decision: where a
    /// `join` can land. The decision and the stop happen under the `joined` lock, so a join that
    /// lands there is seen and one that comes after finds the stream dead (#3412). Only the Tear
    /// model passes anything else.
    fn expire_if_idle_between(ctl: &Ctl, idle: Duration, between: impl FnOnce()) {
        if ctl.idle_for() >= idle {
            between();
            let mut joined = lock(&ctl.joined);
            // A consumer that joined is reading it: not idle.
            if joined.is_empty() {
                ctl.stop_locked(&mut joined);
            }
        }
    }

    /// What the Tear models (`tear/`) drive: `frame_stats` with the idle limit and no warm-up, and
    /// the watchdog's tick on its own, so the model controls time.
    #[cfg(feature = "tear")]
    pub mod tear {
        use super::*;

        /// `frame_stats_with` for app `dev.x` (pid 1) with no warm-up. The answer is the call's
        /// own: an error says no commit came, which is all that is asked of it here.
        pub fn frame_stats(udid: &str, idle: Duration, open: impl FnOnce() -> Result<Stream, String>) -> Result<Value, String> {
            frame_stats_with(udid, 1, "dev.x", 1.0, 60.0, idle, Duration::ZERO, open)
        }

        /// One look of the watchdog at `udid`'s stream, as if `idle` had passed unused; `between`
        /// runs after it decided to stop and before it does. `false` when no stream runs.
        pub fn watchdog_tick(udid: &str, idle: Duration, between: impl FnOnce()) -> bool {
            let Some(ctl) = lock(watches()).get(udid).map(|w| w.ctl.clone()) else { return false };
            expire_if_idle_between(&ctl, idle, between);
            true
        }
    }

    /// App `package` (process `pid`) on device `udid` over the last `window_s` seconds, as
    /// `frame_stats` returns it. `open` starts the device's stream when none runs; a call that
    /// started it waits up to [`WARM_UP`] (or `window_s`) for commits to come in, and says how much
    /// the stream has covered (`covered_s`, `streaming_s`).
    pub fn frame_stats(
        udid: &str,
        pid: u32,
        package: &str,
        window_s: f64,
        refresh_hz: f64,
        open: impl FnOnce() -> Result<Stream, String>,
    ) -> Result<Value, String> {
        frame_stats_with(udid, pid, package, window_s, refresh_hz, IDLE, WARM_UP, open)
    }

    #[allow(clippy::too_many_arguments)]
    fn frame_stats_with(
        udid: &str,
        pid: u32,
        package: &str,
        window_s: f64,
        refresh_hz: f64,
        idle: Duration,
        warm_up: Duration,
        open: impl FnOnce() -> Result<Stream, String>,
    ) -> Result<Value, String> {
        let (tap, ctl, started, fresh) = {
            let mut w = lock(watches());
            let running = w.get(udid).is_some_and(|w| w.ctl.alive.load(Ordering::Relaxed));
            if !running {
                let stream = open()?;
                // Simulator processes are host processes: the host's timebase measures their
                // `UpdateSequence` events (slow_ui_thread).
                let (numer, denom) = sim_hostclock::mach_timebase();
                let tap = Arc::new(Mutex::new(Tap::with_timebase(sim_core::signpost::Timebase { numer, denom })));
                let ctl = Arc::new(Ctl {
                    alive: AtomicBool::new(true),
                    used_ms: AtomicU64::new(0),
                    epoch: Instant::now(),
                    stopped: AtomicBool::new(false),
                    stop: stream.stop,
                    joined: Mutex::default(),
                    next_join: AtomicU64::new(0),
                });
                let (t, c) = (tap.clone(), ctl.clone());
                let reader = stream.reader;
                std::thread::Builder::new().name(format!("signposts-{udid}")).spawn(move || pump(reader, t, c)).map_err(|e| {
                    ctl.stop();
                    format!("can't read the device's signposts: {e}")
                })?;
                let c = ctl.clone();
                // Best effort: without it the stream still stops when its output ends.
                let _ = std::thread::Builder::new().name(format!("signposts-idle-{udid}")).spawn(move || watchdog(c, idle));
                w.insert(udid.to_owned(), Watch { tap, ctl, started: Instant::now() });
            }
            let watch = &w[udid];
            (watch.tap.clone(), watch.ctl.clone(), watch.started, !running)
        };
        ctl.touch();
        if fresh {
            std::thread::sleep(warm_up.min(Duration::from_secs_f64(window_s)));
        }
        let h = lock(&tap).hitches(pid, package, unix_ns(), window_s, refresh_hz).ok_or_else(|| {
            format!(
                "no Core Animation commits from {package} in the last {window_s} s: the app isn't drawing, or the stream has run only {:.1} s",
                started.elapsed().as_secs_f64()
            )
        })?;
        Ok(json(udid, pid, window_s, started.elapsed(), &h))
    }

    /// Joins the device's running signpost stream (#2747), if one runs: another reader of the
    /// same in-device `log`, so a second consumer doesn't start a second `log stream`.
    /// The joiner's reader starts with a line of its own, as `log` starts with its banner, and
    /// ends when its `stop` runs or the device's stream ends; it holds the stream past [`IDLE`].
    /// `None` when no stream runs for `udid`: the caller starts its own, narrower one.
    pub fn join(udid: &str) -> Option<Stream> {
        let ctl = {
            let w = lock(watches());
            let watch = w.get(udid).filter(|w| w.ctl.alive.load(Ordering::Relaxed))?;
            watch.ctl.clone()
        };
        let (tx, rx) = mpsc::channel();
        let id = ctl.next_join.fetch_add(1, Ordering::Relaxed);
        {
            let mut joined = lock(&ctl.joined);
            // Stopped between the look and now: nothing to join.
            if !ctl.alive.load(Ordering::Relaxed) {
                return None;
            }
            joined.push((id, tx));
        }
        ctl.touch();
        let stop = move || {
            lock(&ctl.joined).retain(|(i, _)| *i != id);
        };
        Some(Stream { reader: Box::new(Joined { lines: rx, pending: JOINED_BANNER.as_bytes().to_vec(), at: 0 }), stop: Box::new(stop) })
    }

    /// The first line a joiner reads: not a signpost.
    const JOINED_BANNER: &str = "Joined the device's running `log stream --signpost`\n";

    /// A joiner's end of the device's stream: the lines the pump sends it, as bytes.
    struct Joined {
        lines: mpsc::Receiver<String>,
        pending: Vec<u8>,
        at: usize,
    }

    impl Read for Joined {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            while self.at == self.pending.len() {
                match self.lines.recv() {
                    Ok(line) => {
                        self.pending = line.into_bytes();
                        self.at = 0;
                    }
                    Err(_) => return Ok(0),
                }
            }
            let n = buf.len().min(self.pending.len() - self.at);
            buf[..n].copy_from_slice(&self.pending[self.at..self.at + n]);
            self.at += n;
            Ok(n)
        }
    }

    /// Stops every device's stream (the shutdown of `simee serve` and `simee mcp`).
    pub fn stop_all() {
        stop_where(|_| true);
    }

    fn stop_where(which: impl Fn(&str) -> bool) {
        for (udid, w) in lock(watches()).iter() {
            if which(udid) {
                w.ctl.stop();
            }
        }
    }

    /// The result: Android's fields where the signposts give them, the rest named in `unavailable`.
    fn json(udid: &str, pid: u32, window_s: f64, streaming: Duration, h: &Hitches) -> Value {
        let mut v = serde_json::to_value(&h.stats).unwrap_or(Value::Null);
        if let Value::Object(o) = &mut v {
            for (field, _) in UNAVAILABLE {
                o.remove(*field);
            }
            let unavailable: serde_json::Map<String, Value> = UNAVAILABLE.iter().map(|(f, why)| ((*f).to_owned(), json!(why))).collect();
            o.insert("unavailable".into(), Value::Object(unavailable));
            o.insert("device".into(), json!(udid));
            o.insert("platform".into(), json!(Platform::Ios));
            o.insert("source".into(), json!(SOURCE));
            o.insert("pid".into(), json!(pid));
            o.insert("window_s".into(), json!(window_s));
            o.insert("covered_s".into(), json!(round(h.covered_s, 2)));
            o.insert("streaming_s".into(), json!(round(streaming.as_secs_f64(), 1)));
            o.insert("period_ms".into(), json!(round(h.period_ms, 2)));
            o.insert("hitch_ms".into(), json!(round(h.hitch_ms, 1)));
            o.insert("worst_ms".into(), json!(round(h.worst_ms, 1)));
            o.insert("fps_moving".into(), json!(h.moving.fps_moving));
            o.insert("moving_s".into(), json!(h.moving.moving_s));
            o.insert("idle_gaps".into(), json!(h.moving.idle_gaps));
            o.insert("refresh_hz".into(), json!(round(1000.0 / h.period_ms, 2)));
        }
        v
    }

    fn round(x: f64, places: i32) -> f64 {
        let k = 10f64.powi(places);
        (x * k).round() / k
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// A fake `log stream`: the fixture's lines re-stamped to end now, so they sit in the window.
        fn stream_of_now() -> Stream {
            stream_of_now_noting(Arc::new(AtomicBool::new(false)))
        }

        /// [`stream_of_now`], setting `drained` once the watch has taken in every line.
        fn stream_of_now_noting(drained: Arc<AtomicBool>) -> Stream {
            let fixture = include_str!("../../sim-core/testdata/hitches-commit-stall-synthetic.ndjson");
            let last = fixture.lines().filter_map(sim_core::hitches::parse).map(|s| s.t_ns).max().expect("commits");
            let shift = unix_ns().saturating_sub(last) as i128;
            let lines: Vec<String> = fixture
                .lines()
                .map(|l| match sim_core::hitches::parse(l) {
                    Some(s) => restamp(l, (i128::from(s.t_ns) + shift) as u64),
                    None => l.to_owned(),
                })
                .collect();
            held(lines.join("\n") + "\n", Arc::new(AtomicBool::new(false)), drained)
        }

        /// `frame_stats` of a fresh [`stream_of_now`] once the watch has taken in all of it. Not a
        /// warm-up of a fixed length: a loaded host can leave the reader's thread waiting past any.
        fn stats_of_now(udid: &str, package: &str) -> Result<Value, String> {
            let drained = Arc::new(AtomicBool::new(false));
            let flag = drained.clone();
            // Starts the stream; its answer depends on how far the reader got.
            let _ = frame_stats_with(udid, 4242, package, 30.0, 60.0, IDLE, Duration::ZERO, move || Ok(stream_of_now_noting(flag)));
            assert!(wait_for(&drained), "the watch read the whole stream");
            frame_stats_with(udid, 4242, package, 30.0, 60.0, IDLE, Duration::ZERO, || Err("opened twice".into()))
        }

        /// A stream that gives `text`, then stays open until stopped (as a device's `log` does),
        /// setting `stopped` when it is.
        fn held_noting(text: String, stopped: Arc<AtomicBool>) -> Stream {
            held(text, stopped, Arc::new(AtomicBool::new(false)))
        }

        /// [`held_noting`], setting `drained` when its reader comes back after the last line: the
        /// watch handles each line before it asks for more.
        fn held(text: String, stopped: Arc<AtomicBool>, drained: Arc<AtomicBool>) -> Stream {
            struct Held(std::io::Cursor<Vec<u8>>, std::sync::mpsc::Receiver<()>, Arc<AtomicBool>);
            impl Read for Held {
                fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                    match self.0.read(buf)? {
                        0 => {
                            self.2.store(true, Ordering::SeqCst);
                            let _ = self.1.recv();
                            Ok(0)
                        }
                        n => Ok(n),
                    }
                }
            }
            let (tx, rx) = std::sync::mpsc::channel();
            Stream {
                reader: Box::new(Held(std::io::Cursor::new(text.into_bytes()), rx, drained)),
                stop: Box::new(move || {
                    stopped.store(true, Ordering::SeqCst);
                    let _ = tx.send(());
                }),
            }
        }

        /// `l` with its `timestamp` at `ns` (UTC).
        fn restamp(l: &str, ns: u64) -> String {
            let mut v: Value = serde_json::from_str(l).expect("json");
            let (secs, us) = (ns / 1_000_000_000, (ns % 1_000_000_000) / 1000);
            let (days, rem) = (secs / 86_400, secs % 86_400);
            let (y, m, d) = civil(days as i64);
            v["timestamp"] = json!(format!("{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}.{us:06}+0000", rem / 3600, rem % 3600 / 60, rem % 60));
            v.to_string()
        }

        /// Days since 1970-01-01 as (year, month, day).
        fn civil(z: i64) -> (i64, i64, i64) {
            let z = z + 719_468;
            let era = z.div_euclid(146_097);
            let doe = z.rem_euclid(146_097);
            let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
            let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
            let mp = (5 * doy + 2) / 153;
            let d = doy - (153 * mp + 2) / 5 + 1;
            let m = if mp < 10 { mp + 3 } else { mp - 9 };
            (yoe + era * 400 + i64::from(m <= 2), m, d)
        }

        #[test]
        fn a_stream_of_commits_answers_with_androids_fields_and_names_the_rest() {
            let v = stats_of_now("udid-a", "dev.simee.stall").expect("stats");
            assert_eq!(v["package"], "dev.simee.stall");
            assert_eq!(v["platform"], "ios");
            assert_eq!(v["janky_frames"], 4);
            assert_eq!(v["missed_vsync"], 16);
            assert_eq!(v["slow_ui_thread"], 2);
            assert_eq!(v["idle_gaps"], 1);
            assert_eq!(v["refresh_hz"], 60.0);
            assert!(v["fps_moving"].as_f64().is_some_and(|f| f > 0.0), "{v}");
            for field in ["total_frames", "janky_pct", "p50_ms", "p90_ms", "p95_ms", "p99_ms", "hitch_ms", "worst_ms"] {
                assert!(v[field].is_number(), "{field}");
            }
            for field in ["deadline_missed", "high_input_latency", "slow_bitmap_uploads", "slow_draw_commands"] {
                assert!(v.get(field).is_none(), "{field} is not reported");
                assert!(v["unavailable"][field].as_str().is_some_and(|why| !why.is_empty()), "{field} says why");
            }
            // A second call reuses the stream: `open` isn't asked again.
            let again =
                frame_stats_with("udid-a", 4242, "dev.simee.stall", 30.0, 60.0, IDLE, Duration::ZERO, || Err("opened twice".into()));
            assert_eq!(again.expect("stats")["janky_frames"], 4);
        }

        #[test]
        fn an_app_with_no_commits_says_why_and_a_failed_open_is_the_error() {
            let none = frame_stats_with("udid-b", 1, "dev.x", 5.0, 60.0, IDLE, Duration::from_millis(50), || Ok(stream_of_now()));
            assert!(none.expect_err("no commits").contains("no Core Animation commits from dev.x"));
            let failed = frame_stats_with("udid-c", 1, "dev.x", 5.0, 60.0, IDLE, Duration::ZERO, || Err("log: no such program".into()));
            assert_eq!(failed.expect_err("open failed"), "log: no such program");
        }

        #[test]
        fn a_stream_that_ends_is_stopped_and_started_again() {
            let stopped = Arc::new(AtomicBool::new(false));
            let flag = stopped.clone();
            let open = move || {
                Ok(Stream {
                    reader: Box::new(std::io::Cursor::new(b"{}\n{}\n".to_vec())),
                    stop: Box::new(move || flag.store(true, Ordering::SeqCst)),
                })
            };
            // The fake's output ends at once, as a device that shut down: the watch is dead.
            let _ = frame_stats_with("udid-d", 1, "dev.x", 1.0, 60.0, IDLE, Duration::from_millis(100), open);
            assert!(wait_for(&stopped), "the stream was stopped when its output ended");
            let again = stats_of_now("udid-d", "dev.x");
            assert!(again.is_ok(), "a dead watch is replaced by a new stream");
        }

        fn wait_for(flag: &AtomicBool) -> bool {
            let until = Instant::now() + Duration::from_secs(5);
            while !flag.load(Ordering::SeqCst) && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(10));
            }
            flag.load(Ordering::SeqCst)
        }

        #[test]
        fn a_quiet_stream_nobody_asks_about_is_stopped_by_the_watchdog() {
            // A device that logs nothing: no line ever arrives for the pump to check the time on.
            let stopped = Arc::new(AtomicBool::new(false));
            let flag = stopped.clone();
            let _ = frame_stats_with("udid-e", 1, "dev.x", 1.0, 60.0, Duration::from_millis(100), Duration::from_millis(10), move || {
                Ok(held_noting(String::new(), flag))
            });
            assert!(wait_for(&stopped), "the idle stream was stopped");
            let again = stats_of_now("udid-e", "dev.x");
            assert!(again.is_ok(), "started again by the next call");
        }

        #[test]
        fn the_watchdog_leaves_a_stream_with_a_joiner_and_stops_one_without() {
            let stopped = Arc::new(AtomicBool::new(false));
            let flag = stopped.clone();
            let _ =
                frame_stats_with("udid-tick", 1, "dev.x", 1.0, 60.0, IDLE, Duration::ZERO, move || Ok(held_noting(String::new(), flag)));
            let joined = join("udid-tick").expect("a stream runs");
            let ctl = lock(watches()).get("udid-tick").map(|w| w.ctl.clone()).expect("watched");
            expire_if_idle_between(&ctl, Duration::ZERO, || {});
            assert!(!stopped.load(Ordering::SeqCst), "a joined stream isn't idle");
            (joined.stop)();
            expire_if_idle_between(&ctl, Duration::ZERO, || {});
            assert!(wait_for(&stopped), "without a joiner it is stopped");
        }

        #[test]
        fn a_join_landing_after_the_idle_check_is_not_stopped_under_the_joiner() {
            let stopped = Arc::new(AtomicBool::new(false));
            let flag = stopped.clone();
            let _ =
                frame_stats_with("udid-race", 1, "dev.x", 1.0, 60.0, IDLE, Duration::ZERO, move || Ok(held_noting(String::new(), flag)));
            let ctl = lock(watches()).get("udid-race").map(|w| w.ctl.clone()).expect("watched");
            let mut joined = None;
            expire_if_idle_between(&ctl, Duration::ZERO, || joined = join("udid-race"));
            let joined = joined.expect("the join landed in the watchdog's window");
            assert!(!stopped.load(Ordering::SeqCst) && ctl.alive.load(Ordering::Relaxed), "the stream the join got keeps running");
            (joined.stop)();
        }

        #[test]
        fn stopping_a_device_stops_its_stream() {
            let stopped = Arc::new(AtomicBool::new(false));
            let flag = stopped.clone();
            let _ = frame_stats_with("udid-f", 1, "dev.x", 1.0, 60.0, IDLE, Duration::from_millis(10), move || {
                Ok(held_noting(String::new(), flag))
            });
            assert!(!stopped.load(Ordering::SeqCst), "a stream in use runs");
            stop_where(|u| u == "udid-f");
            assert!(wait_for(&stopped), "stop_all's path called the stream's stop");
        }

        /// Everything `reader` gives until it ends, or what it had when `within` ran out.
        fn read_all(mut reader: Box<dyn Read + Send>, within: Duration) -> String {
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let mut text = String::new();
                let _ = reader.read_to_string(&mut text);
                let _ = tx.send(text);
            });
            rx.recv_timeout(within).unwrap_or_else(|_| "<still open>".into())
        }

        #[test]
        fn nothing_to_join_without_a_running_stream() {
            assert!(join("udid-g").is_none(), "no stream runs for udid-g");
        }

        #[test]
        fn a_second_consumer_joins_the_running_stream_instead_of_starting_one() {
            // The shared stream: a device `log` that is fed lines until it is stopped.
            let (feed, lines) = std::sync::mpsc::channel::<String>();
            struct Fed(std::sync::mpsc::Receiver<String>, Vec<u8>);
            impl Read for Fed {
                fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                    while self.1.is_empty() {
                        match self.0.recv() {
                            Ok(l) => self.1 = l.into_bytes(),
                            Err(_) => return Ok(0),
                        }
                    }
                    let n = buf.len().min(self.1.len());
                    buf[..n].copy_from_slice(&self.1[..n]);
                    self.1.drain(..n);
                    Ok(n)
                }
            }
            let stopped = Arc::new(AtomicBool::new(false));
            let flag = stopped.clone();
            let opened = std::sync::atomic::AtomicUsize::new(0);
            let _ = frame_stats_with("udid-h", 1, "dev.x", 1.0, 60.0, IDLE, Duration::from_millis(10), || {
                opened.fetch_add(1, Ordering::SeqCst);
                Ok(Stream { reader: Box::new(Fed(lines, Vec::new())), stop: Box::new(move || flag.store(true, Ordering::SeqCst)) })
            });
            let joined = join("udid-h").expect("udid-h's stream runs");
            feed.send("{\"signpostEvent\":\"event\",\"machTimestamp\":7}\n".into()).expect("feed");
            // The joiner stops once it has the line: its reader ends, and the device's stream runs on for frame_stats.
            let reader = BufReader::new(joined.reader);
            let (tx, got) = mpsc::channel();
            std::thread::spawn(move || reader.lines().map_while(Result::ok).try_for_each(|l| tx.send(l)));
            let within = Duration::from_secs(10);
            let first = got.recv_timeout(within).expect("a first line");
            assert!(!first.contains("machTimestamp"), "a first line that isn't a signpost: {first}");
            let line = got.recv_timeout(within).expect("the shared line");
            assert!(line.contains("\"machTimestamp\":7"), "the joiner saw the shared line: {line}");
            (joined.stop)();
            assert_eq!(got.recv_timeout(within), Err(mpsc::RecvTimeoutError::Disconnected), "the joiner's reader ends when it stops");
            assert!(!stopped.load(Ordering::SeqCst), "the shared stream runs on");
            assert_eq!(opened.load(Ordering::SeqCst), 1, "one in-device `log` for both consumers");
            stop_where(|u| u == "udid-h");
            assert!(wait_for(&stopped), "stop_all still stops it");
        }

        #[test]
        fn a_joined_stream_is_kept_past_idle_and_ends_with_the_shared_one() {
            let stopped = Arc::new(AtomicBool::new(false));
            let flag = stopped.clone();
            // An hour: the watchdog's own looks never come within the test, whatever the host's load.
            let _ = frame_stats_with("udid-i", 1, "dev.x", 1.0, 60.0, Duration::from_secs(3600), Duration::from_millis(10), move || {
                Ok(held_noting(String::new(), flag))
            });
            let ctl = lock(watches())["udid-i"].ctl.clone();
            let joined = join("udid-i").expect("udid-i's stream runs");
            // A look at an idle limit of nothing, with the stream long unused: the reader keeps it.
            expire_if_idle(&ctl, Duration::ZERO);
            assert!(!stopped.load(Ordering::SeqCst), "a stream with a reader attached isn't idle");
            // The device's stream ends: the joiner's reader ends with it, whatever the host's load.
            stop_where(|u| u == "udid-i");
            assert!(wait_for(&stopped), "stopped");
            let text = read_all(joined.reader, Duration::from_secs(60));
            assert_ne!(text, "<still open>", "the joiner's reader ends with the shared stream");
            // Its own stop, after the end, does nothing.
            (joined.stop)();
        }

        #[test]
        fn refresh_hz_is_checked() {
            assert_eq!(super::super::refresh_hz(&json!({})), Ok(60.0));
            assert_eq!(super::super::refresh_hz(&json!({"refresh_hz": 120})), Ok(120.0));
            assert!(super::super::refresh_hz(&json!({"refresh_hz": 0})).is_err());
            assert!(super::super::refresh_hz(&json!({"refresh_hz": "fast"})).is_err());
        }
    }
}
