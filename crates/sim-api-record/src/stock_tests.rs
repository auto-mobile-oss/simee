//! The stock path of `record_start` and `record_stop` (#3436) on a fake adb. The fake's `pull` writes
//! `crates/sim-camera/fixtures/clip-x264-64x48.mp4`: an encoded clip, not `screenrecord`'s own output
//! (a check on real files is #2452's). Time is a fake clock the tests move; nothing sleeps.

#![allow(clippy::unwrap_used)]

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};

use sim_core::device::DeviceState;
use sim_core::platform::Platform;
use sim_encode::EncoderConfig;
use sim_encode::pacing::Pacing;
use sim_encode::stream::{AccessUnit, Controls, Flow};
use sim_recording::recording::Manifest;

use super::*;
use crate::stream::{Clock, Media};

const CLIP: &[u8] = include_bytes!("../../sim-camera/fixtures/clip-x264-64x48.mp4");

struct FakeClock(Mutex<Instant>);

impl Clock for FakeClock {
    fn now(&self) -> Instant {
        *self.0.lock().unwrap()
    }
}

/// A host whose encoder never runs: the native path is never taken to the end.
struct NoMedia;

impl Media for NoMedia {
    fn available(&self) -> Result<(), String> {
        Ok(())
    }

    fn run(
        &self,
        _: &Target,
        _: &EncoderConfig,
        _: Pacing,
        _: &Controls,
        _: &mut dyn FnMut(AccessUnit) -> sim_encode::Result<Flow>,
    ) -> Result<(), String> {
        Err("no encoder on this host".into())
    }
}

/// What the fake adb was asked, and the device's clock (milliseconds, kept in step with the fake clock).
#[derive(Default)]
struct Adb {
    log: Mutex<Vec<String>>,
    now_ms: AtomicU64,
    started: Mutex<HashMap<String, u64>>,
    interrupted: Mutex<HashSet<String>>,
    /// A pull of a file whose name has this in it waits until it is cleared.
    hold_pull: Mutex<Option<String>>,
    /// A pull panics, as a bug in a stop would.
    panic_pull: std::sync::atomic::AtomicBool,
    /// A pull of a file whose name has this in it panics.
    panic_pull_of: Mutex<Option<String>>,
}

impl Adb {
    fn log(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }
}

struct FakeScreen(Arc<Adb>);

impl Screen for FakeScreen {
    fn spawn(&self, argv: &[String]) -> Result<Box<dyn Running>, String> {
        self.0.log.lock().unwrap().push(format!("spawn {}", argv.join(" ")));
        let remote = argv.last().unwrap().clone();
        self.0.started.lock().unwrap().insert(remote.clone(), self.0.now_ms.load(Ordering::SeqCst));
        Ok(Box::new(FakeRunning(self.0.clone(), remote)))
    }

    fn interrupt(&self, remote: &str) -> Result<(), String> {
        self.0.log.lock().unwrap().push(format!("interrupt {remote}"));
        self.0.interrupted.lock().unwrap().insert(remote.to_owned());
        Ok(())
    }

    fn pull(&self, remote: &str, local: &Path) -> Result<(), String> {
        assert!(!self.0.panic_pull.load(Ordering::SeqCst), "the fake pull panics");
        assert!(!self.0.panic_pull_of.lock().unwrap().as_deref().is_some_and(|p| remote.contains(p)), "the fake pull of one take panics");
        while self.0.hold_pull.lock().unwrap().as_deref().is_some_and(|h| remote.contains(h)) {
            std::thread::sleep(Duration::from_millis(5));
        }
        self.0.log.lock().unwrap().push(format!("pull {remote}"));
        fs::write(local, CLIP).map_err(|e| e.to_string())
    }

    fn remove(&self, remote: &str) {
        self.0.log.lock().unwrap().push(format!("rm {remote}"));
    }
}

/// `screenrecord`: ends at its time limit, or when interrupted.
struct FakeRunning(Arc<Adb>, String);

impl Running for FakeRunning {
    fn exited(&mut self) -> Result<bool, String> {
        let started = self.0.started.lock().unwrap()[&self.1];
        Ok(self.0.interrupted.lock().unwrap().contains(&self.1) || self.0.now_ms.load(Ordering::SeqCst) >= started + LIMIT_S * 1000)
    }

    fn wait(&mut self) {}
}

struct Rig {
    rec: Arc<Recorders>,
    adb: Arc<Adb>,
    clock: Arc<FakeClock>,
    _root: sim_core::scratch::Scratch,
}

impl Rig {
    fn new() -> Rig {
        Rig::on(None)
    }

    /// With `avd_dir` set, the device is an emulator whose AVD directory has no simee display socket.
    fn on(avd_dir: Option<PathBuf>) -> Rig {
        let root = sim_core::scratch::Scratch::new("simee-record-stock");
        let clock = Arc::new(FakeClock(Mutex::new(Instant::now())));
        let lookup = move |_: &Value, _: bool| -> Result<Target, String> {
            Ok(Target {
                platform: Platform::Android,
                udid: "emulator-5554".into(),
                name: "pixel".into(),
                state: DeviceState::Booted,
                avd_dir: avd_dir.clone(),
                screen: Some((1080, 2400)),
                set: None,
                external: false,
            })
        };
        let rec = Recorders::new(
            root.join("recordings"),
            clock.clone(),
            Arc::new(NoMedia),
            Arc::new(sim_encode::hub::Hubs::new()),
            Arc::new(lookup),
        );
        let adb = Arc::new(Adb::default());
        let shared = adb.clone();
        // The chain doesn't run ffmpeg until a stop cuts the files: the tests that stop use the host's (`with_ffmpeg`).
        rec.set_ffmpeg(|| Ok(PathBuf::from("ffmpeg")));
        rec.set_screens(Arc::new(move |_| Ok(Box::new(FakeScreen(shared.clone())))));
        Rig { rec, adb, clock, _root: root }
    }

    fn call(&self, method: &str, p: Value) -> Result<Value, String> {
        let lookup = self.rec.lookup.clone();
        self.rec.call(method, &p, &mut |p, screen| lookup(p, screen))
    }

    /// Moves the device's clock and the process's to `s` seconds after the start, and ticks the chains.
    fn at(&self, s: u64, from: Instant) {
        self.adb.now_ms.store(s * 1000, Ordering::SeqCst);
        *self.clock.0.lock().unwrap() = from + Duration::from_secs(s);
        self.rec.reap();
    }

    fn start(&self, p: Value) -> (Value, Instant) {
        let from = *self.clock.0.lock().unwrap();
        (self.call("record_start", p).unwrap(), from)
    }
}

/// The rig with the host's ffmpeg for a stop, or none when the host has none (a Windows runner): such a test returns.
fn with_ffmpeg() -> Option<Rig> {
    host_ffmpeg().ok()?;
    let rig = Rig::new();
    rig.rec.set_ffmpeg(host_ffmpeg);
    Some(rig)
}

fn remote(id: &str, n: u32) -> String {
    remote_path(id, n)
}

#[test]
fn record_stock_runs_screenrecord_with_the_bitrate_size_and_limit() {
    let rig = Rig::new();
    let (started, _) = rig.start(json!({"backend": "stock", "video": {"bitrate": 4_000_000, "max_size": 1280}}));
    let id = started["id"].as_str().unwrap();
    assert_eq!(started["backend_used"], "stock");
    assert_eq!(
        rig.adb.log(),
        vec![format!("spawn screenrecord --bit-rate 4000000 --size 576x1280 --time-limit 180 /data/local/tmp/simee-rec-{id}-0.mp4")]
    );
    assert_eq!(started["state"], "recording");
    assert_eq!(started["segment_s"], 180);
}

/// A foldable's stock take has its two screens. Its video keeps one size through a fold, so which one shows isn't
/// said, though its shape is the outer one's here.
#[test]
fn a_foldables_stock_take_has_its_screens_and_names_no_picture() {
    let displays = |m: &Value| -> Vec<Value> {
        let all = m["device"]["displays"].as_array().cloned().unwrap_or_default();
        all.iter().map(|d| json!([d["name"], d["width"], d["height"]])).collect()
    };
    let foldable = |rig: &Rig| {
        let two = |_: &Target| crate::device_state::two_displays((640, 480), (2208, 1840));
        *rig.rec.device_displays.write().unwrap() = Arc::new(two);
    };
    let want = [json!(["outer", 640, 480]), json!(["inner", 2208, 1840])];
    let rig = Rig::new();
    foldable(&rig);
    let (started, _) = rig.start(json!({"backend": "stock"}));
    assert_eq!(displays(&rig.call("recording", json!({"id": started["id"]})).unwrap()), want);

    let Some(rig) = with_ffmpeg() else { return };
    foldable(&rig);
    let (started, _) = rig.start(json!({"backend": "stock"}));
    let m = rig.call("record_stop", json!({"id": started["id"]})).unwrap();
    assert_eq!((displays(&m), &m["video"]["pictures"]), (want.to_vec(), &Value::Null));
    let shot = rig.call("recording_frame", json!({"id": started["id"], "t_ns": 0, "display": "outer"}));
    assert!(shot.unwrap_err().contains("doesn't say which screen"));
}

/// The video's first frame is put at the clock's zero, so what is slow comes before it.
#[test]
fn a_stock_takes_clock_starts_after_its_screens_were_read() {
    let rig = Rig::new();
    let slow = |_: &Target| {
        crate::skip_ahead(60_000_000_000);
        Vec::new()
    };
    *rig.rec.device_displays.write().unwrap() = Arc::new(slow);
    let (started, _) = rig.start(json!({"backend": "stock"}));
    let status = rig.call("record_status", json!({"id": started["id"]})).unwrap();
    assert!(status["t_ns"].as_u64().unwrap() < 60_000_000_000, "{status}");
}

#[test]
fn record_stock_chains_the_next_file_when_one_reaches_the_time_limit() {
    let rig = Rig::new();
    let (started, from) = rig.start(json!({"backend": "stock", "lease_s": 0}));
    let id = started["id"].as_str().unwrap().to_owned();
    rig.at(179, from);
    assert_eq!(rig.adb.log().len(), 1, "nothing before the limit: {:?}", rig.adb.log());
    rig.at(180, from);
    let log = rig.adb.log();
    assert_eq!(
        &log[1..3],
        [format!("pull {}", remote(&id, 0)), format!("rm {}", remote(&id, 0))],
        "the finished file is pulled and removed"
    );
    assert!(log[3].starts_with("spawn screenrecord") && log[3].ends_with(&remote(&id, 1)), "the next file starts: {log:?}");
    rig.at(360, from);
    let log = rig.adb.log();
    assert!(log.iter().any(|l| l.starts_with("spawn") && l.ends_with(&remote(&id, 2))), "and again at the next limit: {log:?}");
}

#[test]
fn record_stock_interrupts_a_file_that_outlives_its_limit() {
    let rig = Rig::new();
    let (started, from) = rig.start(json!({"backend": "stock", "lease_s": 0}));
    let id = started["id"].as_str().unwrap().to_owned();
    // The device's clock stalls (a frozen guest): the file doesn't end by itself.
    *rig.clock.0.lock().unwrap() = from + Duration::from_secs(LIMIT_S) + GRACE;
    rig.rec.reap();
    assert!(rig.adb.log().contains(&format!("interrupt {}", remote(&id, 0))));
}

#[test]
fn record_stock_stop_sends_sigint_then_pulls_and_reads_back() {
    let Some(rig) = with_ffmpeg() else { return };
    let (started, from) = rig.start(json!({"backend": "stock", "lease_s": 0}));
    let id = started["id"].as_str().unwrap().to_owned();
    rig.at(180, from);
    let stopped = rig.call("record_stop", json!({"id": id})).unwrap();
    assert_eq!(stopped["backend_used"], "stock");
    let log = rig.adb.log();
    let tail = &log[log.len() - 3..];
    assert_eq!(tail, [format!("interrupt {}", remote(&id, 1)), format!("pull {}", remote(&id, 1)), format!("rm {}", remote(&id, 1))]);
    let m: Manifest = serde_json::from_value(stopped).unwrap();
    assert_eq!(m.state, sim_recording::recording::State::Complete);
    let dir = rig.rec.store.dir(&m.device.id, &m.id).unwrap();
    crate::format_tests::check(&dir);
    assert!(crate::format_tests::check_file(&dir, crate::format_tests::MANIFEST).contains("video.backend"));
    let video = m.video.unwrap();
    assert_eq!((video.width, video.height, video.codec.as_str()), (64, 48, "h264"));
    // Two clips on one timeline.
    let clip = write_video_span();
    assert!(m.span.t1_ns >= clip * 2 - 1_000_000 && m.span.t1_ns <= clip * 2 + 1_000_000, "{} vs 2 x {clip}", m.span.t1_ns);

    let status = rig.call("record_status", json!({"id": id})).unwrap();
    assert_eq!(status["state"], "complete");
    let frame = rig.call("recording_frame", json!({"id": id, "t_ns": clip + 100_000_000})).unwrap();
    assert_eq!(frame["source"], "segments");
    assert_eq!((frame["width"].as_u64(), frame["height"].as_u64()), (Some(64), Some(48)), "{frame}");
    // A finished recording stops again with the same answer, and on the same path.
    let again = rig.call("record_stop", json!({"id": id})).unwrap();
    assert_eq!(again["backend_used"], "stock");
    assert_eq!(again["state"], "complete");
}

#[test]
fn record_stock_with_the_transcode_off_is_final_as_segments() {
    let Some(rig) = with_ffmpeg() else { return };
    for (preset, off) in [("off", true), ("fast", false)] {
        let (started, _) = rig.start(json!({"backend": "stock", "lease_s": 0, "video": {"transcode": preset}}));
        let id = started["id"].as_str().unwrap();
        let m: Manifest = serde_json::from_value(rig.call("record_stop", json!({"id": id})).unwrap()).unwrap();
        assert_eq!((m.transcode_off, crate::transcode::is_pending(&m)), (off, !off), "{preset}");
        let files = || rig.call("recording_files", json!({"id": id})).unwrap();
        // Another thread may be sealing the files.
        let deadline = Instant::now() + Duration::from_secs(20);
        while off && files()["final"] == json!(false) {
            assert!(Instant::now() < deadline, "it never became final");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(files()["final"], json!(off), "{preset}");
    }
}

/// The fixture's duration on the recording's timeline, in nanoseconds: what one pulled file adds.
fn write_video_span() -> u64 {
    let scratch = sim_core::scratch::Scratch::new("simee-record-stock-span");
    let file = scratch.join("clip.mp4");
    fs::write(&file, CLIP).unwrap();
    let ffmpeg = host_ffmpeg().unwrap();
    write_video(&ffmpeg, &[file], &scratch.join("take")).unwrap_or_else(|e| panic!("{e}")).end_ns
}

#[test]
fn record_stock_auto_falls_back_on_an_emulator_with_no_simee_display_socket() {
    let avd = sim_core::scratch::Scratch::new("simee-record-stock-avd");
    let rig = Rig::on(Some(avd.to_path_buf()));
    let (started, _) = rig.start(json!({}));
    assert_eq!(started["backend_used"], "stock");
    assert!(started["fallback_reason"].as_str().unwrap().contains("display socket"), "{started}");
    let e = rig.call("record_start", json!({"backend": "native"})).unwrap_err();
    assert!(e.contains("display socket"), "{e}");
}

#[test]
fn record_stock_stops_on_the_path_that_started_it() {
    let Some(rig) = with_ffmpeg() else { return };
    let (started, _) = rig.start(json!({"backend": "stock"}));
    let id = started["id"].as_str().unwrap();
    let e = rig.call("record_stop", json!({"id": id, "backend": "native"})).unwrap_err();
    assert!(e.contains("made by the stock path"), "{e}");
    assert_eq!(rig.call("record_stop", json!({"id": id, "backend": "stock"})).unwrap()["backend_used"], "stock");
    let again = rig.call("record_stop", json!({"device": "emulator-5554"})).unwrap();
    assert_eq!(again["already"], true, "nothing left to stop by device: {again}");
}

#[test]
fn record_stock_without_ffmpeg_says_so() {
    let missing = sim_core::ffmpeg::status_with(sim_core::ffmpeg::locate_with(None, || None), |_, _| unreachable!("nothing to probe"));
    let e = ffmpeg_path(&missing).unwrap_err();
    assert!(e.contains("ffmpeg isn't installed") && e.contains("install ffmpeg"), "{e}");
}

#[test]
fn record_stock_argv_and_size() {
    assert_eq!(
        argv(2_500_000, Some((720, 1280)), "/data/local/tmp/x.mp4"),
        ["screenrecord", "--bit-rate", "2500000", "--size", "720x1280", "--time-limit", "180", "/data/local/tmp/x.mp4"]
    );
    assert_eq!(argv(1, None, "/x"), ["screenrecord", "--bit-rate", "1", "--time-limit", "180", "/x"]);
    assert_eq!(fit((1080, 2400), Some(1280)), (576, 1280));
    assert_eq!(fit((1080, 2400), Some(0)), (1080, 2400), "0 is full size");
    assert_eq!(fit((640, 480), Some(1280)), (640, 480), "never scaled up");
    assert_eq!(fit((801, 601), None), (800, 600), "each side even");
}

/// The adb binary itself: its argv, with a script for adb that logs what it is run with.
#[cfg(unix)]
#[test]
fn record_stock_runs_the_adb_binary_on_the_serial() {
    let dir = sim_core::scratch::Scratch::new("simee-record-stock-adb");
    let (script, log, clip) = (dir.join("adb"), dir.join("log"), dir.join("clip.mp4"));
    fs::write(&clip, CLIP).unwrap();
    sim_android::testing::write_script(
        &script,
        &format!("echo \"$*\" >> {log}\n[ \"$3\" = pull ] && cp {clip} \"$5\"\nexit 0\n", log = log.display(), clip = clip.display()),
    );
    let adb = sim_android::apps::Adb {
        adb: script,
        serial: "emulator-5554".into(),
        bundletool: None,
        pid_wait: Duration::ZERO,
        deadlines: sim_android::apps::Deadlines::default(),
        native: None,
    };
    let screen = AdbScreen(adb);
    let mut running = screen.spawn(&argv(2_500_000, Some((576, 1280)), "/data/local/tmp/simee-rec-a-0.mp4")).unwrap();
    running.wait();
    screen.interrupt("/data/local/tmp/simee-rec-a-0.mp4").unwrap();
    let out = dir.join("out.mp4");
    screen.pull("/data/local/tmp/simee-rec-a-0.mp4", &out).unwrap();
    assert_eq!(fs::read(&out).unwrap(), CLIP);
    let lines: Vec<String> = fs::read_to_string(&log).unwrap().lines().map(str::to_owned).collect();
    assert_eq!(
        lines[0],
        "-s emulator-5554 shell screenrecord --bit-rate 2500000 --size 576x1280 --time-limit 180 /data/local/tmp/simee-rec-a-0.mp4"
    );
    assert_eq!(lines[1], "-s emulator-5554 shell pkill -SIGINT -f '/data/local/tmp/simee-rec-a-0.mp4'");
    assert_eq!(lines[2], "-s emulator-5554 pull /data/local/tmp/simee-rec-a-0.mp4 ".to_owned() + &out.display().to_string());
}

/// A stock take is the device's like a native one (#4189): marked, read and named by id and by
/// device, and its events track keeps the calls on the device and the markers.
#[test]
fn record_stock_takes_answer_mark_status_and_stop_by_device() {
    let rig = Rig::new();
    let (started, _) = rig.start(json!({"backend": "stock", "device": "pixel"}));
    let id = started["id"].as_str().unwrap().to_owned();
    let by_id = rig.call("record_mark", json!({"id": id, "label": "first"})).unwrap();
    assert!(by_id["t_ns"].is_u64(), "{by_id}");
    let by_device = rig.call("record_mark", json!({"device": "pixel", "label": "second"})).unwrap();
    assert_eq!(by_device["marked"][0]["id"], json!(id), "{by_device}");
    let status = rig.call("record_status", json!({"device": "pixel"})).unwrap();
    let takes = status["takes"].as_array().unwrap();
    assert_eq!(takes.len(), 1, "{status}");
    assert_eq!(
        (takes[0]["id"].as_str(), takes[0]["backend"].as_str(), takes[0]["markers"].as_u64()),
        (Some(id.as_str()), Some("stock"), Some(2))
    );
    let one = rig.call("record_status", json!({"id": id})).unwrap();
    assert_eq!((one["state"].as_str(), one.get("elsewhere")), (Some("recording"), None), "a take of this process, not elsewhere: {one}");
    // A tap on the device reaches the take's events track.
    let fed = rig.rec.feed("emulator-5554", "events", sim_hostclock::mono_ns(), json!({"track": "input", "type": "tap", "args": {"x": 1}}));
    assert!(matches!(fed, super::super::Fed::Local(1)), "{fed:?}");
    let events = std::fs::read_to_string(rig.rec.store.dir("emulator-5554", &id).unwrap().join("events.jsonl")).unwrap();
    let kinds: Vec<String> =
        events.lines().map(|l| serde_json::from_str::<Value>(l).unwrap()["type"].as_str().unwrap().to_owned()).collect();
    assert_eq!(kinds, ["marker", "marker", "tap"], "{events}");
}

#[test]
fn record_stock_stop_counts_its_events_and_markers() {
    let Some(rig) = with_ffmpeg() else { return };
    let (started, from) = rig.start(json!({"backend": "stock"}));
    let id = started["id"].as_str().unwrap().to_owned();
    rig.call("record_mark", json!({"id": id, "label": "x"})).unwrap();
    rig.rec.feed("emulator-5554", "events", sim_hostclock::mono_ns(), json!({"track": "input", "type": "scroll", "args": {}}));
    rig.at(10, from);
    let m: Manifest = serde_json::from_value(rig.call("record_stop", json!({"id": id})).unwrap()).unwrap();
    assert_eq!((m.markers, m.tracks.events.map(|e| e.count)), (1, Some(2)));
    // Fed after the stop: dropped, not an error.
    let fed = rig.rec.feed("emulator-5554", "events", sim_hostclock::mono_ns(), json!({"type": "tap"}));
    assert!(matches!(fed, super::super::Fed::Local(0) | super::super::Fed::NoRecorder), "{fed:?}");
}

/// Waits for a lapsed take's stop, which runs on its own thread.
fn wait_stopped(rig: &Rig, id: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while rig.rec.is_stock_take(id) || rig.rec.read(id).is_ok_and(|(_, m)| m.state.is_live()) {
        assert!(Instant::now() < deadline, "the lapsed take was never stopped");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn ids_of(status: &Value) -> Vec<String> {
    status["takes"].as_array().unwrap().iter().map(|t| t["id"].as_str().unwrap().to_owned()).collect()
}

/// A stock take has the lease a native one has (#4189): `lease_s` (default 120) and a token that
/// only `record_status {id, lease_token}` renews; when it lapses the take is stopped and says why.
#[test]
fn record_stock_take_ends_when_its_lease_lapses() {
    let rig = Rig::new();
    let (started, from) = rig.start(json!({"backend": "stock", "lease_s": 30}));
    let id = started["id"].as_str().unwrap().to_owned();
    assert_eq!(started["lease_s"], 30, "{started}");
    assert!(started["lease_token"].as_str().is_some_and(|t| !t.is_empty()), "{started}");
    let status = rig.call("record_status", json!({"id": id})).unwrap();
    assert_eq!(status["lease_s"], 30, "{status}");
    rig.at(29, from);
    assert!(rig.rec.is_stock_take(&id), "still inside its lease");
    rig.at(31, from);
    wait_stopped(&rig, &id);
    assert!(rig.adb.log().contains(&format!("interrupt {}", remote(&id, 0))), "{:?}", rig.adb.log());
    let (_, m) = rig.rec.read(&id).unwrap();
    assert!(m.warnings.iter().any(|w| w.starts_with("lease_lapsed:")), "{:?}", m.warnings);
}

/// #6294: a manifest's warnings name no path of this host.
#[test]
fn record_stock_warnings_name_no_host_path_in_the_manifest() {
    let rig = Rig::new();
    rig.rec.set_log_sources(std::sync::Arc::new(|_| Err("/Users/somebody/sdk/adb: not found".into())));
    let (started, from) = rig.start(json!({"backend": "stock", "max_duration_s": 40}));
    let id = started["id"].as_str().unwrap().to_owned();
    rig.at(41, from);
    wait_stopped(&rig, &id);
    let (_, m) = rig.rec.read(&id).unwrap();
    assert!(m.warnings.contains(&"error: logs: <path>/adb: not found".to_owned()), "{:?}", m.warnings);
    assert!(m.warnings.iter().all(|w| !w.contains("somebody")), "{:?}", m.warnings);
}

#[test]
fn record_stock_take_ends_at_its_max_duration() {
    let rig = Rig::new();
    let (started, from) = rig.start(json!({"backend": "stock", "max_duration_s": 40}));
    let id = started["id"].as_str().unwrap().to_owned();
    assert_eq!((&started["max_duration_s"], &started["lease_s"]), (&json!(40), &Value::Null));
    rig.at(39, from);
    assert!(rig.rec.is_stock_take(&id), "not yet");
    rig.at(41, from);
    wait_stopped(&rig, &id);
    let (_, m) = rig.rec.read(&id).unwrap();
    assert!(m.warnings.iter().any(|w| w.starts_with("max_duration: ended after 40 s")), "{:?}", m.warnings);
}

#[test]
fn record_stock_status_with_its_token_renews_the_lease_and_without_it_does_not() {
    let rig = Rig::new();
    let (started, from) = rig.start(json!({"backend": "stock", "lease_s": 30}));
    let (id, token) = (started["id"].as_str().unwrap().to_owned(), started["lease_token"].as_str().unwrap().to_owned());
    rig.at(20, from);
    let e = rig.call("record_status", json!({"id": id, "lease_token": "nope"})).unwrap_err();
    assert!(e.contains("lease_token"), "{e}");
    // A poller without the token reads and renews nothing.
    rig.call("record_status", json!({"id": id})).unwrap();
    rig.at(31, from);
    wait_stopped(&rig, &id);
    let (started, from) = rig.start(json!({"backend": "stock", "lease_s": 30}));
    let (id, token2) = (started["id"].as_str().unwrap().to_owned(), started["lease_token"].as_str().unwrap().to_owned());
    assert_ne!(token, token2, "a token per take");
    rig.at(20, from);
    rig.call("record_status", json!({"id": id, "lease_token": token2})).unwrap();
    rig.at(40, from);
    assert!(rig.rec.is_stock_take(&id), "renewed at 20 s: lives to 50 s");
    rig.at(51, from);
    wait_stopped(&rig, &id);
}

/// Neighbors that don't change: the default lease is the native one's, and 0 is no lease.
#[test]
fn record_stock_default_lease_is_the_native_one_and_zero_is_none() {
    let rig = Rig::new();
    let (started, _) = rig.start(json!({"backend": "stock"}));
    assert_eq!(started["lease_s"], 120, "{started}");
    let (none, from) = rig.start(json!({"backend": "stock", "lease_s": 0}));
    assert!(none["lease_s"].is_null(), "{none}");
    let id = none["id"].as_str().unwrap();
    rig.at(100_000, from);
    assert!(rig.rec.is_stock_take(id), "no lease, no lapse");
}

/// A device names its newest take, in `record_mark` and `record_stop` alike (#4189).
#[test]
fn record_stock_by_device_marks_and_stops_the_newest_take() {
    let Some(rig) = with_ffmpeg() else { return };
    let (first, from) = rig.start(json!({"backend": "stock", "lease_s": 0}));
    std::thread::sleep(Duration::from_millis(5));
    let (second, _) = rig.start(json!({"backend": "stock", "lease_s": 0}));
    let (old, new) = (first["id"].as_str().unwrap().to_owned(), second["id"].as_str().unwrap().to_owned());
    let marked = rig.call("record_mark", json!({"device": "pixel", "label": "now"})).unwrap();
    let ids: Vec<&str> = marked["marked"].as_array().unwrap().iter().map(|m| m["id"].as_str().unwrap()).collect();
    assert_eq!(ids, [new.as_str()], "{marked}");
    assert_eq!(rig.rec.read(&old).unwrap().1.markers, 0);
    // Both are listed by a status by device.
    assert_eq!(ids_of(&rig.call("record_status", json!({"device": "pixel"})).unwrap()).len(), 2);
    rig.at(5, from);
    let stopped = rig.call("record_stop", json!({"device": "pixel"})).unwrap();
    assert_eq!(stopped["id"], json!(new), "{stopped}");
    assert!(rig.rec.is_stock_take(&old) && !rig.rec.is_stock_take(&new), "only the newest stopped");
}

/// A stock take reads the device's logs as a native take does (#4189).
#[cfg(unix)]
#[test]
fn record_stock_take_has_the_logs_track() {
    let Some(rig) = with_ffmpeg() else { return };
    let (started, fake) = super::super::tests::fake_sources(&rig.rec);
    let (take, from) = rig.start(json!({"backend": "stock", "lease_s": 0}));
    let id = take["id"].as_str().unwrap().to_owned();
    assert_eq!(started.load(Ordering::SeqCst), 1, "logs are on by default");
    assert_eq!(rig.rec.read(&id).unwrap().1.tracks.logs.len(), 1, "the track is named while it runs");
    {
        let guard = fake.lock().unwrap();
        guard.as_ref().unwrap().write(&format!("{}  10  11 E Crash: boom", super::super::tests::epoch_now()));
    }
    rig.at(5, from);
    let m: Manifest = serde_json::from_value(rig.call("record_stop", json!({"id": id})).unwrap()).unwrap();
    assert_eq!((m.tracks.logs.len(), m.tracks.logs[0].source.as_str(), m.tracks.logs[0].count), (1, "logcat", 1), "{:?}", m.tracks);
    assert!(fake.lock().unwrap().as_ref().unwrap().stopped.load(Ordering::SeqCst), "the stop ended the source");
    let raw = fs::read_to_string(rig.rec.store.dir("emulator-5554", &id).unwrap().join("logs/logcat.jsonl")).unwrap();
    assert!(raw.starts_with("{\"t\":") && raw.contains("boom"), "{raw}");
}

/// A source that goes on past its stop, and a reaper's tick that comes after it: the file was closed, and is
/// sealed by then (#6298).
#[cfg(unix)]
#[test]
fn record_stock_logs_take_no_line_after_the_stop() {
    let rig = Rig::new();
    let (reader, mut writer) = std::io::pipe().unwrap();
    let reader = Mutex::new(Some(reader));
    rig.rec.set_log_sources(Arc::new(move |_| {
        Ok(vec![LogSource {
            name: "logcat".into(),
            clock: "host-wall".into(),
            format: super::super::logs::Format::Logcat(sim_core::logline::LogcatFormat::Epoch),
            timebase: None,
            lines: Box::new(std::io::BufReader::new(reader.lock().unwrap().take().unwrap())),
            stop: Box::new(|| {}),
        }])
    }));
    let (started, from) = rig.start(json!({"backend": "stock"}));
    let id = started["id"].as_str().unwrap();
    let take = rig.rec.stock_take(id).unwrap();
    let file = rig.rec.store.dir("emulator-5554", id).unwrap().join("logs/logcat.jsonl");
    take.close_logs();
    let closed = fs::read(&file).unwrap();
    std::io::Write::write_all(&mut writer, format!("{}  10  11 E Crash: late\n", super::super::tests::epoch_now()).as_bytes()).unwrap();
    // Its end: the reader has staged the line by the time it is gone.
    drop(writer);
    std::thread::sleep(Duration::from_millis(200));
    take.tick(from);
    // What was still buffered is written as the file goes.
    drop(std::mem::take(&mut *take.logs.lock().unwrap()));
    assert_eq!(fs::read(&file).unwrap(), closed);
}

#[cfg(unix)]
#[test]
fn record_stock_without_logs_has_no_logs_track() {
    let rig = Rig::new();
    let (started, _) = super::super::tests::fake_sources(&rig.rec);
    let (take, _) = rig.start(json!({"backend": "stock", "logs": false}));
    assert_eq!(started.load(Ordering::SeqCst), 0);
    assert!(rig.rec.read(take["id"].as_str().unwrap()).unwrap().1.tracks.logs.is_empty());
}

/// A lapsed take's stop (its pull, its remux) runs on its own thread: the reaper returns, and
/// another take still restarts at its file limit meanwhile.
#[test]
fn record_stock_lapsed_take_stops_without_holding_up_the_reaper_or_other_takes() {
    let rig = Arc::new(Rig::new());
    let (a, from) = rig.start(json!({"backend": "stock", "lease_s": 30}));
    let (b, _) = rig.start(json!({"backend": "stock", "lease_s": 0}));
    let (a_id, b_id) = (a["id"].as_str().unwrap().to_owned(), b["id"].as_str().unwrap().to_owned());
    *rig.adb.hold_pull.lock().unwrap() = Some(a_id.clone());
    let (tx, rx) = std::sync::mpsc::channel();
    let r = rig.clone();
    std::thread::spawn(move || {
        r.at(31, from);
        r.at(180, from);
        tx.send(()).unwrap();
    });
    let finished = rx.recv_timeout(Duration::from_secs(10));
    let restarted = rig.adb.log().contains(&format!("spawn {}", argv(2_500_000, Some((576, 1280)), &remote(&b_id, 1)).join(" ")));
    // Let the held pull go either way, so no thread outlives the test.
    *rig.adb.hold_pull.lock().unwrap() = None;
    assert!(finished.is_ok(), "the reaper waited on the lapsed take's stop");
    assert!(restarted, "the other take restarted at its limit: {:?}", rig.adb.log());
    wait_stopped(&rig, &a_id);
}

/// A `record_stop {id}` that arrives while the lease's stop is still pulling waits for it and
/// answers its result: the take is neither "in another process" nor "made by the native path".
#[test]
fn record_stock_stop_by_id_during_a_lapse_stop_waits_for_it() {
    let Some(rig) = with_ffmpeg() else { return };
    let rig = Arc::new(rig);
    let (started, from) = rig.start(json!({"backend": "stock", "lease_s": 30}));
    let id = started["id"].as_str().unwrap().to_owned();
    *rig.adb.hold_pull.lock().unwrap() = Some(id.clone());
    rig.at(31, from);
    // The lapse stop has taken it out of the map and is held at its pull.
    let deadline = Instant::now() + Duration::from_secs(10);
    while rig.rec.stock_take(&id).is_some() {
        assert!(Instant::now() < deadline, "the lapse stop never began");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(rig.rec.is_stock_take(&id), "a take being stopped still reads as a stock take");
    let (r, stop_id) = (rig.clone(), id.clone());
    let caller = std::thread::spawn(move || {
        let plain = r.call("record_stop", json!({"id": stop_id}));
        let stock = r.call("record_stop", json!({"id": stop_id, "backend": "stock"}));
        (plain, stock)
    });
    std::thread::sleep(Duration::from_millis(100));
    assert!(!caller.is_finished(), "the stop waits for the one in flight");
    *rig.adb.hold_pull.lock().unwrap() = None;
    let (plain, stock) = caller.join().unwrap();
    for answer in [plain, stock] {
        let m: Manifest = serde_json::from_value(answer.unwrap()).unwrap();
        assert_eq!(m.id, id);
        assert!(!m.state.is_live(), "{:?}", m.state);
    }
}

/// A stop that panics leaves the being-stopped list: the take is not "running" for good, a waiter
/// gets an error, and the server's exit has nothing to wait for.
#[test]
fn record_stock_a_panic_in_a_stop_does_not_leave_the_take_stopping() {
    let rig = Rig::new();
    let (started, _) = rig.start(json!({"backend": "stock", "lease_s": 0}));
    let id = started["id"].as_str().unwrap().to_owned();
    rig.adb.panic_pull.store(true, Ordering::SeqCst);
    let stopped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| rig.rec.stop_stock(&id)));
    assert!(stopped.is_err(), "the stop panicked");
    assert!(!rig.rec.is_stock_take(&id), "a take whose stop panicked is not still being stopped");
    assert!(rig.rec.wait_for_stops(Duration::from_secs(30)), "nothing is left for the server's exit to wait for");
}

/// The server's exit waits for a lapse stop that is still running, and gives up at its bound.
#[test]
fn record_stock_shutdown_waits_for_a_running_stop_up_to_its_bound() {
    let rig = Rig::new();
    let (started, from) = rig.start(json!({"backend": "stock", "lease_s": 30}));
    let id = started["id"].as_str().unwrap().to_owned();
    *rig.adb.hold_pull.lock().unwrap() = Some(id.clone());
    rig.at(31, from);
    let deadline = Instant::now() + Duration::from_secs(10);
    while !rig.rec.is_stock_take(&id) || rig.rec.stock_take(&id).is_some() {
        assert!(Instant::now() < deadline, "the lapse stop never began");
        std::thread::sleep(Duration::from_millis(5));
    }
    // Held at its pull: a short bound runs out with the stop still running.
    assert!(!rig.rec.wait_for_stops(Duration::from_millis(100)), "the wait gave up at its bound");
    assert!(rig.rec.is_stock_take(&id), "the stop is still running");
    // Released, the wait returns once the stop is done, well inside a generous bound.
    let waiter = {
        let rec = rig.rec.clone();
        std::thread::spawn(move || rec.wait_for_stops(Duration::from_secs(120)))
    };
    std::thread::sleep(Duration::from_millis(50));
    assert!(!waiter.is_finished(), "the wait holds while the stop runs");
    *rig.adb.hold_pull.lock().unwrap() = None;
    assert!(waiter.join().unwrap(), "the wait ended when the stop finished");
    assert!(!rig.rec.is_stock_take(&id));
}

/// A stop outlasts the old 60 s shutdown wait (a stock stop was measured at 135 s and more).
#[test]
fn record_stock_shutdown_wait_covers_a_stop_that_takes_minutes() {
    assert!(SHUTDOWN_WAIT >= Duration::from_secs(240), "{SHUTDOWN_WAIT:?}");
}

/// A take handed to its lapse stop is not the newest one a device names: `record_mark` by device
/// goes to the take still running, and to none when the only one is lapsing.
#[test]
fn record_stock_a_lapsing_take_is_not_the_newest_on_its_device() {
    let rig = Rig::new();
    let (first, _) = rig.start(json!({"backend": "stock", "lease_s": 0}));
    std::thread::sleep(Duration::from_millis(5));
    let (second, _) = rig.start(json!({"backend": "stock", "lease_s": 0}));
    let (old, new) = (first["id"].as_str().unwrap().to_owned(), second["id"].as_str().unwrap().to_owned());
    rig.rec.stock_take(&new).unwrap().lapsing.store(true, Ordering::SeqCst);
    let marked = rig.call("record_mark", json!({"device": "pixel", "label": "now"})).unwrap();
    let ids: Vec<&str> = marked["marked"].as_array().unwrap().iter().map(|m| m["id"].as_str().unwrap()).collect();
    assert_eq!(ids, [old.as_str()], "{marked}");
    rig.rec.stock_take(&old).unwrap().lapsing.store(true, Ordering::SeqCst);
    let none = rig.call("record_mark", json!({"device": "pixel", "label": "now"}));
    assert!(none.is_err(), "no running take is left: {none:?}");
}

/// The server's exit stops every live take and waits for a lapse stop already running, together
/// and under one deadline: it returns when all are finished.
#[test]
fn record_stock_stop_all_finishes_live_takes_and_a_running_lapse_stop() {
    let Some(rig) = with_ffmpeg() else { return };
    let rig = Arc::new(rig);
    let (lapsing, from) = rig.start(json!({"backend": "stock", "lease_s": 30}));
    let (live, _) = rig.start(json!({"backend": "stock", "lease_s": 0}));
    let (lapsing, live) = (lapsing["id"].as_str().unwrap().to_owned(), live["id"].as_str().unwrap().to_owned());
    *rig.adb.hold_pull.lock().unwrap() = Some(lapsing.clone());
    rig.at(31, from);
    let deadline = Instant::now() + Duration::from_secs(10);
    while rig.rec.stock_take(&lapsing).is_some() {
        assert!(Instant::now() < deadline, "the lapse stop never began");
        std::thread::sleep(Duration::from_millis(5));
    }
    let r = rig.clone();
    let exit = std::thread::spawn(move || r.rec.stop_all_stock());
    std::thread::sleep(Duration::from_millis(100));
    assert!(!exit.is_finished(), "the exit waits for the lapse stop");
    *rig.adb.hold_pull.lock().unwrap() = None;
    exit.join().unwrap();
    assert!(!rig.rec.is_stock_take(&lapsing) && !rig.rec.is_stock_take(&live));
    assert!(!rig.rec.read(&live).unwrap().1.state.is_live(), "the live take was finished");
}

/// A stop that panics during the server's exit doesn't hold the exit for its whole bound, and a
/// second take stopping normally beside it is still finished and kept.
#[test]
fn record_stock_stop_all_returns_promptly_when_one_stop_panics() {
    let Some(rig) = with_ffmpeg() else { return };
    let rig = Arc::new(rig);
    let (bad, _) = rig.start(json!({"backend": "stock", "lease_s": 0}));
    let (good, _) = rig.start(json!({"backend": "stock", "lease_s": 0}));
    let (bad, good) = (bad["id"].as_str().unwrap().to_owned(), good["id"].as_str().unwrap().to_owned());
    *rig.adb.panic_pull_of.lock().unwrap() = Some(bad.clone());
    let r = rig.clone();
    let started = Instant::now();
    let exit = std::thread::spawn(move || r.rec.stop_all_stock());
    while !exit.is_finished() {
        assert!(started.elapsed() < Duration::from_secs(30), "the exit is still waiting on the panicked stop");
        std::thread::sleep(Duration::from_millis(5));
    }
    exit.join().unwrap();
    assert!(!rig.rec.is_stock_take(&bad) && !rig.rec.is_stock_take(&good), "no take is left stopping");
    assert!(!rig.rec.read(&good).unwrap().1.state.is_live(), "the normal take was finished");
    assert!(rig.rec.read(&good).is_ok(), "and kept");
}

/// A stock take without logs keeps its clock readings too (#6296): a row a live call would have taken
/// is taken after the stop, though the video is shorter, and one that is too late refuses no other.
#[test]
fn a_stock_takes_end_is_where_its_clock_stopped() {
    let Some(rig) = with_ffmpeg() else { return };
    let (started, _) = rig.start(json!({"backend": "stock", "lease_s": 0, "logs": false}));
    let id = started["id"].as_str().unwrap();
    crate::skip_ahead(60_000_000_000);
    let row = |t_ns: Value| json!({"kind": "point", "title": "x", "t_ns": t_ns});
    let live = rig.call("record_track_append", json!({"id": id, "track": "live", "rows": [row(Value::Null)]})).unwrap();
    assert_eq!((&live["written"], &live["moved"]), (&json!(1), &json!(0)));
    rig.call("record_stop", json!({"id": id})).unwrap();
    let (dir, m) = rig.rec.open(id).unwrap();
    let text = fs::read_to_string(dir.join("client/live.jsonl")).unwrap();
    let t = serde_json::from_str::<Value>(&text).unwrap()["t"].as_u64().unwrap();
    assert!(m.span.t1_ns < t, "the clip is shorter than the take");
    let ask = json!({"id": id, "track": "later", "rows": [row(json!(t)), row(json!(t + 3_600_000_000_000))]});
    let later = rig.call("recording_track_import", ask).unwrap();
    assert_eq!((&later["written"], &later["moved"], &later["skipped"]), (&json!(1), &json!(0), &json!(1)));
    // The same wall time, on the same clock.
    let unix_ms = m.clock.map().mono_to_wall(m.clock.origin_mono_ns + t).unwrap() / 1_000_000;
    let ask = json!({"id": id, "track": "wall", "clock": "unix_ms", "rows": [{"kind": "point", "title": "x", "t_ms": unix_ms}]});
    assert_eq!(rig.call("recording_track_import", ask).unwrap()["skipped"], 0);
}

/// The host sleeps: its monotonic clock stops and the wall clock goes on (#6296).
#[test]
fn a_stock_take_reads_its_clocks_again_after_a_sleep() {
    let rig = Rig::new();
    let (started, from) = rig.start(json!({"backend": "stock", "lease_s": 0, "logs": false}));
    let id = started["id"].as_str().unwrap();
    let read = || rig.rec.open(id).unwrap().1.clock.snapshots;
    rig.at(1, from);
    assert_eq!(read().len(), 1, "nothing to say");
    crate::sleep_wall(3_600_000_000_000);
    rig.at(2, from);
    let s = read();
    assert_eq!(s.len(), 2);
    let gap = |i: usize| s[i].unix_ns - s[i].mono_ns;
    assert!((gap(1) - gap(0)).abs_diff(3_600_000_000_000) < 1_000_000_000);
    crate::skip_ahead(SNAPSHOT_EVERY_NS);
    rig.at(3, from);
    assert_eq!(read().len(), 3, "and one a minute");
}
