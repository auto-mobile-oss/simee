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

const CLIP: &[u8] = include_bytes!("../../../sim-camera/fixtures/clip-x264-64x48.mp4");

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

#[test]
fn record_stock_chains_the_next_file_when_one_reaches_the_time_limit() {
    let rig = Rig::new();
    let (started, from) = rig.start(json!({"backend": "stock"}));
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
    let (started, from) = rig.start(json!({"backend": "stock"}));
    let id = started["id"].as_str().unwrap().to_owned();
    // The device's clock stalls (a frozen guest): the file doesn't end by itself.
    *rig.clock.0.lock().unwrap() = from + Duration::from_secs(LIMIT_S) + GRACE;
    rig.rec.reap();
    assert!(rig.adb.log().contains(&format!("interrupt {}", remote(&id, 0))));
}

#[test]
fn record_stock_stop_sends_sigint_then_pulls_and_reads_back() {
    let Some(rig) = with_ffmpeg() else { return };
    let (started, from) = rig.start(json!({"backend": "stock"}));
    let id = started["id"].as_str().unwrap().to_owned();
    rig.at(180, from);
    let stopped = rig.call("record_stop", json!({"id": id})).unwrap();
    assert_eq!(stopped["backend_used"], "stock");
    let log = rig.adb.log();
    let tail = &log[log.len() - 3..];
    assert_eq!(tail, [format!("interrupt {}", remote(&id, 1)), format!("pull {}", remote(&id, 1)), format!("rm {}", remote(&id, 1))]);
    let m: Manifest = serde_json::from_value(stopped).unwrap();
    assert_eq!(m.state, sim_recording::recording::State::Complete);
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
    assert!(rig.call("record_stop", json!({"device": "emulator-5554"})).is_err(), "by device it still stops nothing");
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
    let e = rig.call("record_stop", json!({"device": "pixel"})).unwrap_err();
    assert!(e.contains(&id), "stop by device names the stock take: {e}");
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
