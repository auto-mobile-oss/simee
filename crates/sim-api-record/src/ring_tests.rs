//! `record_ring` and `record_save` (#1049) on fake media: the hub's real loop on a fake source and
//! encoder (an IDR every second), cut by the take's own cutter into the ring.

#![allow(clippy::unwrap_used)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use sim_core::device::DeviceState;
use sim_recording::fmp4::TIMESCALE;
use sim_recording::fmp4_read::{read_init, read_segment};
use sim_recording::recording::{Manifest, OriginKind, State, VideoState};

use super::tests::CountingMedia;
use super::*;
use crate::stream::Target;

struct Rig {
    rec: Arc<Recorders>,
    root: sim_core::scratch::Scratch,
    /// The units [`Rig::run_for`] has fed the ring so far.
    fed: AtomicU64,
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.rec.stop_all();
    }
}

fn devices(p: &Value, _: bool) -> Result<Target, String> {
    let state = match p["device"].as_str().unwrap_or("pixel") {
        "pixel" => DeviceState::Booted,
        "off" => DeviceState::Shutdown,
        other => return Err(format!("no device matches `{other}`")),
    };
    let udid = p["device"].as_str().unwrap_or("pixel");
    Ok(Target {
        platform: Platform::Android,
        udid: udid.into(),
        name: udid.into(),
        state,
        avd_dir: None,
        screen: Some((96, 160)),
        set: None,
        external: false,
    })
}

impl Rig {
    fn new() -> Rig {
        let root = sim_core::scratch::Scratch::new("simee-record-ring");
        let rec = Recorders::new(
            root.join("recordings"),
            Arc::new(crate::stream::SystemClock),
            Arc::new(CountingMedia::default()),
            Arc::new(Hubs::new()),
            Arc::new(devices),
        );
        Rig { rec, root, fed: AtomicU64::new(0) }
    }

    #[cfg(unix)]
    fn other(&self) -> Arc<Recorders> {
        Recorders::new(
            self.root.join("recordings"),
            Arc::new(crate::stream::SystemClock),
            Arc::new(CountingMedia::default()),
            Arc::new(Hubs::new()),
            Arc::new(devices),
        )
    }

    fn call(&self, method: &str, p: Value) -> Result<Value, String> {
        self.rec.call(method, &p, &mut devices)
    }

    fn arm(&self, seconds: u64) -> Value {
        self.call("record_ring", json!({"device": "pixel", "seconds": seconds})).expect("record_ring")
    }

    /// Arms the ring with its logs, which are off unless asked.
    fn arm_logs(&self, seconds: u64) -> Value {
        self.call("record_ring", json!({"device": "pixel", "seconds": seconds, "logs": true})).expect("record_ring")
    }

    /// An idle ring on `pixel` (no encoder, no worker) armed with `p`: what the test feeds by hand
    /// is all it takes.
    fn arm_idle(&self, p: Value) -> Value {
        self.rec.insert_idle_ring("pixel");
        let mut p = p;
        p["device"] = json!("pixel");
        self.call("record_ring", p).expect("record_ring")
    }

    /// Feeds the ring `seconds` of 30 fps video by hand (an IDR every second), going on from what
    /// it was fed before, and moves the recorders' clock the same far, as if it had run that long.
    fn run_for(&self, seconds: u64) {
        let start = self.fed.fetch_add(seconds * 30, Ordering::SeqCst);
        for n in start..start + seconds * 30 {
            self.rec.ring_unit("pixel", numbered(n), n * 1_000_000_000 / 30).unwrap();
        }
        super::skip_ahead(seconds * 1_000_000_000);
    }

    /// Feeds the ring second by second (as [`Rig::run_for`]) until it holds `n` sealed segments.
    fn run_until_segments(&self, n: u64) {
        for _ in 0..60 {
            if self.call("record_ring", json!({"device": "pixel"})).unwrap()["segments"].as_u64().unwrap_or(0) >= n {
                return;
            }
            self.run_for(1);
        }
        panic!("no {n} segments after a minute of video");
    }

    fn manifest(&self, id: &str) -> Manifest {
        serde_json::from_value(self.call("recording", json!({"id": id})).unwrap()).unwrap()
    }
}

fn index(dir: &Path) -> Vec<Value> {
    let text = std::fs::read_to_string(dir.join("video/index.jsonl")).unwrap();
    text.lines().map(|l| serde_json::from_str(l).unwrap()).collect()
}

/// What a saved clip's files must say: a recording that reads back through the store and the
/// fMP4 reader, starting at an IDR whose first sample maps to 0. Returns its index.
fn check_saved(rig: &Rig, saved: &Value) -> (Manifest, Vec<Value>) {
    let id = saved["id"].as_str().unwrap();
    let m = rig.manifest(id);
    assert_eq!((m.state, m.origin.kind, m.keep), (State::Complete, OriginKind::RingSave, false));
    let video = m.video.as_ref().unwrap();
    assert_eq!((video.state, video.offset_ns, video.tfdt_base_ns), (VideoState::Segments, 0, saved["tfdt_base_ns"].as_u64().unwrap()));
    assert!(m.clock.origin_mono_ns > 0);
    let dir = PathBuf::from(saved["dir"].as_str().unwrap());
    let init = read_init(&std::fs::read(dir.join("video/init.mp4")).unwrap()).unwrap();
    let lines = index(&dir);
    assert!(!lines.is_empty());
    assert_eq!(lines[0]["t_ns"], 0, "the saved clock starts at the oldest segment");
    let mut bytes = std::fs::metadata(dir.join("video/init.mp4")).unwrap().len();
    for (n, line) in lines.iter().enumerate() {
        assert_eq!(line["seq"], n);
        let media = std::fs::read(dir.join(format!("video/seg-{n:06}.m4s"))).unwrap();
        bytes += media.len() as u64;
        let seg = read_segment(&media).unwrap();
        assert!(seg.samples[0].keyframe, "segment {n} starts at an IDR");
        let first = seg.time_ns(0, init.timescale, video.tfdt_base_ns).unwrap();
        assert_eq!(first, line["t_ns"].as_u64().unwrap(), "segment {n}: the index's time is the sample's, rebased");
        assert_eq!(line["idr_t_ns"][0], line["t_ns"]);
    }
    for pair in lines.windows(2) {
        assert!(pair[0]["end_ns"].as_u64() <= pair[1]["t_ns"].as_u64(), "in order: {pair:?}");
    }
    assert_eq!(init.timescale, TIMESCALE);
    crate::format_tests::check_file(&dir, crate::format_tests::MANIFEST);
    crate::format_tests::check_file(&dir, crate::format_tests::SEGMENTS);
    assert_eq!(video.bytes, bytes);
    assert_eq!(m.span.t1_ns, lines.last().unwrap()["end_ns"].as_u64().unwrap());
    (m, lines)
}

#[test]
fn nothing_arms_a_ring_and_reading_one_that_is_off_says_so() {
    let rig = Rig::new();
    assert_eq!(rig.call("record_ring", json!({"device": "pixel"})).unwrap(), json!({"armed": false, "device": "pixel"}));
    assert_eq!(rig.call("record_status", json!({"device": "pixel"})).unwrap()["ring"], "off");
    assert!(rig.rec.owned().is_empty(), "a read makes no owner");
    assert_eq!(rig.call("record_ring", json!({"device": "pixel", "seconds": 0})).unwrap()["armed"], false);
}

#[test]
fn ring_parameters_are_checked() {
    let rig = Rig::new();
    let err = |p: Value| rig.call("record_ring", p).unwrap_err();
    assert!(err(json!({"device": "pixel", "seconds": 4})).contains("5 to 600"));
    assert!(err(json!({"device": "pixel", "seconds": 601})).contains("5 to 600"));
    assert!(err(json!({"device": "pixel", "seconds": 10, "bytes": 1000})).contains("at least"));
    assert!(err(json!({"device": "pixel", "bytes": 1 << 22})).contains("give `seconds`"));
    assert!(err(json!({"device": "off", "seconds": 10})).contains("isn't booted"));
    assert!(rig.rec.rings().is_empty());
}

#[test]
fn arming_twice_changes_nothing_resizing_keeps_the_ring_and_zero_disarms() {
    let rig = Rig::new();
    let armed = rig.arm(30);
    assert_eq!((armed["armed"].as_bool(), armed["seconds"].as_u64(), armed["bytes"].as_u64()), (Some(true), Some(30), Some(48 << 20)));
    assert_eq!(armed["owner"], std::process::id());
    let ring = rig.rec.ring_of("pixel").unwrap();
    let again = rig.arm(30);
    assert_eq!(again["seconds"], 30);
    assert!(Arc::ptr_eq(&ring, &rig.rec.ring_of("pixel").unwrap()), "the same ring");
    let resized = rig.call("record_ring", json!({"device": "pixel", "seconds": 10, "bytes": 2 << 20})).unwrap();
    assert_eq!((resized["seconds"].as_u64(), resized["bytes"].as_u64()), (Some(10), Some(2 << 20)));
    assert!(Arc::ptr_eq(&ring, &rig.rec.ring_of("pixel").unwrap()), "resized in place");
    // Seconds alone keep the bytes asked for before.
    assert_eq!(rig.arm(20)["bytes"], 2 << 20);
    let status = rig.call("record_status", json!({"device": "pixel"})).unwrap();
    assert_eq!((status["ring"]["armed"].as_bool(), status["ring"]["seconds"].as_u64()), (Some(true), Some(20)));
    assert!(rig.rec.owned().contains_key("pixel"), "the ring's process owns the device");
    assert_eq!(rig.call("record_ring", json!({"device": "pixel", "seconds": 0})).unwrap()["armed"], false);
    assert!(rig.rec.ring_of("pixel").is_none());
    assert!(rig.rec.owned().is_empty(), "and lets go of it with the ring");
}

#[test]
fn a_one_shot_process_is_refused_a_ring_but_may_read_one() {
    let rig = Rig::new();
    rig.rec.short_lived.store(true, Ordering::SeqCst);
    let err = rig.call("record_ring", json!({"device": "pixel", "seconds": 60})).unwrap_err();
    assert!(err.contains("long-lived") && err.contains("simee serve"), "{err}");
    assert!(rig.rec.owned().is_empty(), "it never became the owner");
    assert_eq!(rig.call("record_ring", json!({"device": "pixel"})).unwrap()["armed"], false);
}

#[test]
fn a_save_without_a_ring_or_with_an_empty_one_says_so() {
    let rig = Rig::new();
    let err = rig.call("record_save", json!({"device": "pixel"})).unwrap_err();
    assert!(err.contains("no ring is armed"), "{err}");
    rig.rec.insert_idle_ring("pixel");
    let err = rig.rec.save(&json!({"device": "pixel"}), &mut devices).unwrap_err();
    assert!(err.contains("holds no video yet"), "{err}");
    assert!(rig.rec.store.list(None).unwrap().is_empty(), "nothing is left behind");
}

#[test]
fn a_save_is_a_valid_recording_that_starts_at_an_idr_with_the_tracks_rebased() {
    let rig = Rig::new();
    rig.rec.insert_idle_ring("pixel");
    rig.arm(5);
    // Before the window: it goes with the segments it belongs to.
    let early = super::mono_ns_now();
    rig.rec.feed("pixel", "events", early, json!({"kind": "tap", "src": "api"}));
    // Twelve seconds of video (an IDR every second), fed by hand with the clock moved to match,
    // until segments have been evicted after the early tap: the ring is full.
    rig.run_for(12);
    let r = rig.call("record_ring", json!({"device": "pixel"})).unwrap();
    assert!(r["evicted"].as_u64().unwrap() >= 2, "{r}");
    let mark = rig.call("record_mark", json!({"device": "pixel", "label": "bug"})).unwrap();
    assert!(mark["ring_t_ns"].as_u64().is_some(), "the ring keeps the marker: {mark}");
    let now = super::mono_ns_now();
    rig.rec.feed("pixel", "events", now, json!({"kind": "tap", "src": "api"}));
    // A flow that opened with the early tap, before the window kept, and is still open in it. (Not
    // `now - 30 s`: a host's monotonic clock can be younger than that.)
    rig.rec.feed("pixel", "network", early, json!({"dur_ns": now - early, "host": "example.com"}));
    // Flows are appended off the caller's thread.
    let deadline = Instant::now() + Duration::from_secs(10);
    while rig.call("record_ring", json!({"device": "pixel"})).unwrap()["lines"]["network"] != 1 {
        assert!(Instant::now() < deadline, "the flow reaches the ring");
        std::thread::sleep(Duration::from_millis(10));
    }
    let held = rig.call("record_ring", json!({"device": "pixel"})).unwrap();
    assert!(held["held_ns"].as_u64().unwrap() <= 7_000_000_000, "5 s plus at most one segment: {held}");
    let saved = rig.call("record_save", json!({"device": "pixel", "label": "after the crash"})).unwrap();
    let (m, lines) = check_saved(&rig, &saved);
    assert_eq!(m.origin.reason.as_deref(), Some("after the crash"));
    let span = m.span.t1_ns;
    // The window plus or minus one segment, and the open segment the save sealed apart.
    assert!((4_000_000_000..=10_000_000_000).contains(&span), "span {span}");
    assert!(lines.len() >= 2);
    assert_eq!(m.markers, 1);
    let dir = PathBuf::from(saved["dir"].as_str().unwrap());
    let events: Vec<Value> =
        std::fs::read_to_string(dir.join("events.jsonl")).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!(events.len(), 2, "the marker and the late tap; the early tap fell out of the window: {events:?}");
    // Rows run to the save: the last tap may follow the last frame by its encode.
    assert!(events.iter().all(|e| e["t"].as_u64().unwrap() <= span + 1_000_000_000), "{events:?}");
    assert_eq!(events[0]["track"], "marker");
    let flows = std::fs::read_to_string(dir.join("network/flows.jsonl")).unwrap();
    let flow: Value = serde_json::from_str(flows.trim()).unwrap();
    assert_eq!((flow["t"].as_u64(), flow["clipped"].as_bool(), flow["host"].as_str()), (Some(0), Some(true), Some("example.com")));
    assert_eq!(m.tracks.network.as_ref().unwrap().count, 1);
    // Capture goes on.
    let after = rig.call("record_ring", json!({"device": "pixel"})).unwrap();
    assert_eq!((after["armed"].as_bool(), after["saves"].as_u64()), (Some(true), Some(1)));
}

#[test]
fn two_saves_share_no_files_and_keep_is_asked_for() {
    let rig = Rig::new();
    rig.arm_idle(json!({"seconds": 10}));
    rig.run_until_segments(2);
    let a = rig.call("record_save", json!({"device": "pixel"})).unwrap();
    let b = rig.call("record_save", json!({"device": "pixel", "seconds": 1, "keep": true})).unwrap();
    assert_ne!(a["id"], b["id"]);
    assert_ne!(a["dir"], b["dir"]);
    let (ma, _) = check_saved(&rig, &a);
    let bid = b["id"].as_str().unwrap();
    assert!(rig.manifest(bid).keep, "keep: true pins it");
    assert!(rig.rec.store.update("pixel", bid, |m| m.keep = false).is_ok());
    let (mb, _) = check_saved(&rig, &b);
    assert!(mb.span.t1_ns <= ma.span.t1_ns + 4_000_000_000, "the last second's segments, plus the open one");
    rig.call("recording_delete", json!({"id": a["id"]})).unwrap();
    check_saved(&rig, &b);
}

#[test]
fn saves_while_the_ring_is_written_are_each_consistent() {
    let rig = Rig::new();
    rig.arm_idle(json!({"seconds": 5}));
    rig.run_until_segments(1);
    // A writer feeds the ring as its worker would, 30 fps on the ring's clock, for as long as the
    // saves run. A fixed number of saves, each after the ring has taken units since the one
    // before: the count doesn't depend on how fast the host saves, and every save meets a ring
    // being written.
    let units = || rig.call("record_ring", json!({"device": "pixel"})).unwrap()["video"]["units"].as_u64().unwrap();
    const SAVES: u64 = 10;
    let done = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|scope| {
        let writer = scope.spawn(|| {
            let mut n = rig.fed.load(Ordering::SeqCst);
            while !done.load(Ordering::SeqCst) {
                rig.rec.ring_unit("pixel", numbered(n), n * 1_000_000_000 / 30).unwrap();
                n += 1;
                std::thread::sleep(Duration::from_micros(200));
            }
        });
        for _ in 0..SAVES {
            let before = units();
            let s = rig.call("record_save", json!({"device": "pixel"})).unwrap();
            check_saved(&rig, &s);
            let deadline = Instant::now() + Duration::from_secs(30);
            while units() <= before {
                assert!(Instant::now() < deadline, "the ring took no unit after unit {before}");
                assert!(!writer.is_finished(), "the writer stopped");
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        done.store(true, Ordering::SeqCst);
    });
    assert_eq!(rig.call("record_ring", json!({"device": "pixel"})).unwrap()["saves"], SAVES);
}

#[test]
fn record_stop_by_device_stops_the_take_and_leaves_the_ring() {
    let rig = Rig::new();
    rig.arm(10);
    let id = rig.call("record_start", json!({"device": "pixel"})).unwrap()["id"].as_str().unwrap().to_owned();
    let stopped = rig.call("record_stop", json!({"device": "pixel"})).unwrap();
    assert_eq!((stopped["id"].as_str(), stopped["state"].as_str()), (Some(id.as_str()), Some("complete")), "{stopped}");
    // With no take left, the stop is already done; the ring stays armed.
    let again = rig.call("record_stop", json!({"device": "pixel"})).unwrap();
    assert_eq!((again["already"].as_bool(), again["ring"].as_bool()), (Some(true), Some(true)), "{again}");
    assert!(rig.rec.owned().contains_key("pixel"), "the ring still holds the device after its take ends");
    assert!(rig.rec.ring_of("pixel").is_some());
}

#[test]
fn a_take_and_the_ring_share_one_encode() {
    let rig = Rig::new();
    rig.arm(10);
    let ring = || rig.call("record_ring", json!({"device": "pixel"})).unwrap()["video"]["shared_encoder"].clone();
    assert_eq!(ring(), false, "nothing else uses the ring's encoder yet");
    let take = rig.call("record_start", json!({"device": "pixel"})).unwrap();
    assert_eq!(take["shared_encoder"], true, "{take}");
    // #1814: the ring opened the encoder, and it says so once a take joins it.
    assert_eq!(ring(), true, "the ring's encoder now feeds the take too");
    rig.call("record_stop", json!({"id": take["id"]})).unwrap();
}

#[test]
fn admission_counts_the_rings_budget() {
    let rig = Rig::new();
    assert_eq!(rig.rec.ring_usage(), ring::RingUsage::default());
    rig.arm_idle(json!({"seconds": 10, "bytes": 8 << 20}));
    rig.run_until_segments(1);
    let usage = rig.rec.ring_usage();
    assert_eq!((usage.devices, usage.budget), (1, 8 << 20));
    assert!(usage.resident > 0 && usage.resident < usage.budget);
    assert_eq!(usage.reserved(), usage.budget - usage.resident);
}

#[cfg(unix)]
#[test]
fn a_ring_in_one_process_is_read_marked_and_saved_from_another() {
    let rig = Rig::new();
    rig.arm_idle(json!({"seconds": 10}));
    rig.run_until_segments(1);
    let other = rig.other();
    let call = |method: &str, p: Value| other.call(method, &p, &mut devices);
    assert_eq!(call("record_status", json!({"device": "pixel"})).unwrap()["ring"]["armed"], true);
    assert!(call("record_mark", json!({"device": "pixel", "label": "x"})).unwrap()["ring_t_ns"].is_u64());
    let saved = call("record_save", json!({"device": "pixel"})).unwrap();
    assert!(other.rings().is_empty(), "the ring is the owner's alone");
    let (m, _) = check_saved(&rig, &saved);
    assert_eq!(m.markers, 1);
    // A second arm from the other process resizes the owner's ring.
    assert_eq!(call("record_ring", json!({"device": "pixel", "seconds": 20})).unwrap()["seconds"], 20);
    assert_eq!(rig.rec.ring_of("pixel").unwrap().settings().seconds, 20);
}

/// A baseline SPS for a 96x160 picture, then a PPS (as `tests.rs`'s).
const SPS: [u8; 8] = [0x67, 0x42, 0xc0, 0x1e, 0xda, 0x18, 0x56, 0x80];
const PPS: [u8; 4] = [0x68, 0xce, 0x3c, 0x80];

/// Unit `n`: an IDR every 30, its number (mod 256) in the slice's third byte (what `fake_decode` paints).
fn numbered(n: u64) -> sim_encode::stream::AccessUnit {
    let tag = n as u8;
    let (idr, delta) = ([0x65, 0x88, tag, 0, 7], [0x41, 0x9a, tag, 0x80]);
    let nals: Vec<&[u8]> = if n.is_multiple_of(30) { vec![&SPS, &PPS, &idr] } else { vec![&delta] };
    let data = nals.iter().flat_map(|nal| [&[0, 0, 0, 1][..], nal].concat()).collect();
    sim_encode::stream::AccessUnit {
        data,
        pts: Duration::ZERO,
        keyframe: n.is_multiple_of(30),
        heartbeat: false,
        encode_time: Duration::ZERO,
    }
}

#[test]
fn a_save_of_a_ring_that_ran_ten_minutes_starts_at_zero_and_shows_each_frame_at_its_time() {
    let rig = Rig::new();
    *rig.rec.decode.lock().unwrap() = super::read_tests::fake_decode;
    rig.rec.insert_idle_ring("pixel");
    rig.call("record_ring", json!({"device": "pixel", "seconds": 5})).unwrap();
    // Ten minutes into the ring's clock, 360 frames at 30 fps: 12 s, of which the 5 s window keeps the last.
    const START: u64 = 600_000_000_000;
    let at = |n: u64| START + n * 1_000_000_000 / 30;
    for n in 0..360u64 {
        rig.rec.ring_unit("pixel", numbered(n), at(n)).unwrap();
    }
    let saved = rig.call("record_save", json!({"device": "pixel"})).unwrap();
    let (m, lines) = check_saved(&rig, &saved);
    let base = m.video.as_ref().unwrap().tfdt_base_ns;
    // The oldest retained segment starts at an IDR (a multiple of 30 frames) well past the ring's start.
    let first = (0..360).find(|&n| sim_recording::fmp4::tick_floor_ns(at(n), TIMESCALE) == base).expect("the base is a frame's time");
    assert_eq!(first % 30, 0, "the clip starts at an IDR, frame {first}");
    assert!(first >= 90, "older segments were evicted: frame {first}");
    assert_eq!(lines[0]["t_ns"], 0);
    let id = saved["id"].as_str().unwrap();
    let path = rig.root.join("frame.png");
    for n in [first, first + 1, first + 29, first + 30, 300, 359] {
        let t = sim_recording::fmp4::tick_floor_ns(at(n), TIMESCALE) - base;
        let out = rig.call("recording_frame", json!({"id": id, "t_ns": t, "path": path.to_str()})).unwrap();
        let frame = sim_core::frame::decode_png(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!((u64::from(frame.rgba[0]), out["t_ns"].as_u64()), (n % 256, Some(t)), "frame {n} at {t} ns");
    }
    // Time 0 is the oldest frame kept.
    rig.call("recording_frame", json!({"id": id, "t_ns": 0, "path": path.to_str()})).unwrap();
    assert_eq!(u64::from(sim_core::frame::decode_png(&std::fs::read(&path).unwrap()).unwrap().rgba[0]), first % 256);
}

/// Real H.264 from the host's ffmpeg as access units: `seconds` of a 320x240 test pattern at 30
/// fps, an IDR (with its SPS and PPS) every 30 frames. `None` when the ffmpeg can't make it.
#[cfg(unix)]
fn real_units(ffmpeg: &std::path::Path, dir: &Path, seconds: u32) -> Option<Vec<sim_encode::stream::AccessUnit>> {
    let out = dir.join("units.h264");
    let made = std::process::Command::new(ffmpeg)
        .args(["-y", "-loglevel", "error", "-f", "lavfi", "-i"])
        .arg(format!("testsrc=size=160x120:rate=30:duration={seconds}"))
        .args(["-c:v", "libx264", "-pix_fmt", "yuv420p", "-g", "30", "-bf", "0", "-x264-params", "repeat-headers=1:aud=1", "-f", "h264"])
        .arg(&out)
        .status();
    if !made.is_ok_and(|s| s.success()) {
        return None;
    }
    let data = std::fs::read(&out).ok()?;
    // NAL units by their start codes; an access unit delimiter (type 9) begins each unit.
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= data.len() {
        if data[i..i + 3] == [0, 0, 1] {
            starts.push(i + 3);
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut units: Vec<Vec<&[u8]>> = Vec::new();
    for (n, &s) in starts.iter().enumerate() {
        let mut end = starts.get(n + 1).map_or(data.len(), |&next| next - 3);
        // A four-byte start code leaves a zero on the previous NAL.
        while end > s && data[end - 1] == 0 && starts.get(n + 1).is_some() {
            end -= 1;
        }
        let nal = &data[s..end];
        match nal.first().map(|b| b & 0x1f) {
            Some(9) => units.push(Vec::new()),
            Some(_) => units.last_mut()?.push(nal),
            None => {}
        }
    }
    Some(
        units
            .into_iter()
            .map(|nals| sim_encode::stream::AccessUnit {
                keyframe: nals.iter().any(|n| n[0] & 0x1f == 5),
                data: nals.iter().flat_map(|nal| [&[0, 0, 0, 1][..], nal].concat()).collect(),
                pts: Duration::ZERO,
                heartbeat: false,
                encode_time: Duration::ZERO,
            })
            .collect(),
    )
}

/// A ring save's segments keep the ring's `tfdt` (ten minutes in here): its WebM still starts at
/// 0 and lasts the saved span, as the transcode's check demands. Runs the host's ffmpeg.
#[cfg(unix)]
#[test]
fn a_ring_saves_webm_starts_at_zero_and_has_the_saves_duration() {
    let status = sim_core::ffmpeg::status();
    let Ok(report) = status.require() else {
        eprintln!("SKIP: no ffmpeg with libvpx-vp9 and Opus ({})", status.require().unwrap_err());
        return;
    };
    let rig = Rig::new();
    let Some(units) = real_units(&report.path, &rig.root, 6) else {
        eprintln!("SKIP: this ffmpeg has no libx264 to make a source");
        return;
    };
    assert_eq!(units.len(), 180, "six seconds at 30 fps");
    rig.rec.insert_idle_ring("pixel");
    rig.call("record_ring", json!({"device": "pixel", "seconds": 5})).unwrap();
    const START: u64 = 600_000_000_000;
    for (n, unit) in units.into_iter().enumerate() {
        rig.rec.ring_unit("pixel", unit, START + n as u64 * 1_000_000_000 / 30).unwrap();
    }
    let saved = rig.call("record_save", json!({"device": "pixel"})).unwrap();
    let (m, _) = check_saved(&rig, &saved);
    let base = m.video.as_ref().unwrap().tfdt_base_ns;
    assert!(base >= START, "the segments' tfdt is the ring's, ten minutes in: {base}");
    let id = saved["id"].as_str().unwrap();
    let env = crate::transcode::Env {
        ffmpeg: report.clone(),
        wrappers: Vec::new(),
        busy: || false,
        busy_poll: std::time::Duration::from_millis(10),
        sync: crate::transcode::sync_path,
        verify: crate::transcode::verify,
        stop: || false,
    };
    let outcome = crate::transcode::run_job(&rig.rec.store, &env, "pixel", id).unwrap();
    let m = rig.manifest(id);
    assert_eq!(outcome, crate::transcode::Outcome::Committed, "{:?}", m.warnings);
    assert_eq!(m.video.as_ref().unwrap().state, VideoState::Webm);
    let dir = PathBuf::from(saved["dir"].as_str().unwrap());
    let info = sim_recording::webm::parse(std::io::BufReader::new(std::fs::File::open(dir.join("video.webm")).unwrap())).unwrap();
    assert_eq!(info.first_pts_ns, Some(0), "the WebM starts at the save's 0, not the ring's ten minutes");
    let last = info.last_pts_ns.unwrap();
    let span = m.span.t1_ns;
    assert!(last < span && last + 2 * 1_000_000_000 / 30 >= span, "the last frame ends the span: {last} of {span}");
}

impl Rig {
    fn with_limits(limits: sim_recording::recording::queue::Limits) -> Rig {
        let root = sim_core::scratch::Scratch::new("simee-record-ring");
        let rec = Recorders::with_limits(
            &crate::test_host::HOST,
            root.join("recordings"),
            Arc::new(crate::stream::SystemClock),
            Arc::new(CountingMedia::default()),
            Arc::new(Hubs::new()),
            Arc::new(devices),
            Ok(limits),
        );
        Rig { rec, root, fed: AtomicU64::new(0) }
    }

    /// The recording directories of `pixel` on disk.
    fn recording_dirs(&self) -> usize {
        let Ok(dirs) = std::fs::read_dir(self.root.join("recordings/pixel")) else { return 0 };
        dirs.filter(|e| e.as_ref().is_ok_and(|e| e.file_name().to_string_lossy().starts_with("rec-"))).count()
    }

    /// A finished recording of `pixel` with `bytes` of video in the given state.
    fn seed(&self, bytes: usize, video: VideoState) -> String {
        let device = Device { id: "pixel".into(), name: "pixel".into(), platform: Some(Platform::Android), ..Default::default() };
        let clock = RecordingClock::start("CLOCK_MONOTONIC", 1_000, 1_795_000_000_000_000_000);
        let r = self.rec.store.create(device, Origin { kind: OriginKind::Manual, reason: None, ..Default::default() }, clock).unwrap();
        std::fs::create_dir_all(r.dir.join("video")).unwrap();
        std::fs::write(r.dir.join("video/seg-0.m4s"), vec![0u8; bytes]).unwrap();
        let id = r.manifest.id.clone();
        self.rec
            .store
            .update("pixel", &id, |m| {
                m.state = State::Complete;
                m.keep = true;
                m.video = Some(sim_recording::recording::Video { state: video, codec: "h264".into(), ..Default::default() });
            })
            .unwrap();
        id
    }
}

#[test]
fn a_save_over_the_quota_is_refused_with_the_numbers_and_leaves_no_recording() {
    let rig = Rig::with_limits(sim_recording::recording::queue::Limits { quota: 2_048, backlog: 1 << 30 });
    rig.arm_idle(json!({"seconds": 10}));
    rig.run_until_segments(1);
    // Kept, so nothing can be pruned to make room.
    rig.seed(3_072, VideoState::Webm);
    let before = rig.recording_dirs();
    let err = rig.call("record_save", json!({"device": "pixel"})).unwrap_err();
    assert!(err.starts_with("quota: ") && err.ends_with(" KiB of 2.0 KiB; delete a recording or raise SIMEE_RECORDINGS_QUOTA"), "{err}");
    assert_eq!(rig.recording_dirs(), before, "no directory was left behind");
    assert_eq!(rig.call("record_ring", json!({"device": "pixel"})).unwrap()["saves"], 0);
}

#[test]
fn a_save_over_the_transcode_backlog_is_refused_and_leaves_no_recording() {
    let rig = Rig::with_limits(sim_recording::recording::queue::Limits { quota: 1 << 30, backlog: 4_096 });
    rig.arm_idle(json!({"seconds": 10}));
    rig.run_until_segments(1);
    rig.seed(3_000, VideoState::Segments);
    rig.seed(3_000, VideoState::Transcoding);
    let before = rig.recording_dirs();
    let err = rig.call("record_save", json!({"device": "pixel"})).unwrap_err();
    assert!(
        err.starts_with("transcode backlog: 2 recordings (") && err.ends_with("waiting; the worker runs at background priority"),
        "{err}"
    );
    assert_eq!(rig.recording_dirs(), before, "no directory was left behind");
}

#[cfg(unix)]
#[test]
fn a_ring_without_logs_starts_no_source_and_one_with_logs_saves_its_lines_rebased() {
    let rig = Rig::new();
    let (started, fake) = super::tests::fake_sources(&rig.rec);
    let armed = rig.arm_idle(json!({"seconds": 10, "logs": false}));
    assert_eq!(started.load(Ordering::SeqCst), 0, "logs: false starts no source");
    assert!(!armed["note"].as_str().unwrap_or("").contains("logs"), "{armed}");
    rig.run_until_segments(1);
    // Turning logs on in a resize starts the device's source.
    rig.call("record_ring", json!({"device": "pixel", "seconds": 10, "logs": true})).unwrap();
    assert_eq!(started.load(Ordering::SeqCst), 1);
    {
        let guard = fake.lock().unwrap();
        let fake = guard.as_ref().unwrap();
        let now = super::tests::epoch_now();
        fake.write(&format!("{now}  10  11 E Crash: boom"));
        fake.write(&format!("{now}  10  11 E Crash: \tat Foo.bar(Foo.java:1)"));
        fake.write(&format!("{now}  10  12 I Net: ok"));
        // The joiner holds the newest message until the next one starts: this one isn't saved.
        fake.write(&format!("{now}  10  13 I Tail: still open"));
    }
    rig.wait_for_lines("logs", 2);
    let saved = rig.call("record_save", json!({"device": "pixel"})).unwrap();
    let (m, _) = check_saved(&rig, &saved);
    let dir = PathBuf::from(saved["dir"].as_str().unwrap());
    let raw = std::fs::read_to_string(dir.join("logs/logcat.jsonl")).unwrap();
    let rows: Vec<Value> = raw.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!(rows.len(), 2, "{raw}");
    assert!(raw.lines().all(|l| l.starts_with("{\"t\":")), "t is the first key: {raw}");
    assert!(rows.iter().all(|r| r.get("source").is_none()), "the ring's tag is gone: {raw}");
    assert_eq!(rows[0]["msg"], "boom\n\tat Foo.bar(Foo.java:1)");
    assert_eq!(rows[1]["tag"], "Net");
    for row in &rows {
        // Rebased onto the saved clock, and up to the save (a line may follow the last frame).
        assert!(row["t"].as_u64().unwrap() <= m.span.t1_ns + 2_000_000_000, "{row} in {:?}", m.span);
    }
    let track = &m.tracks.logs;
    assert_eq!(track.len(), 1);
    assert_eq!(
        (track[0].source.as_str(), track[0].file.as_str(), track[0].count, track[0].clock.as_str()),
        ("logcat", "logs/logcat.jsonl", 2, "host-wall")
    );
    // Turning logs off stops the source.
    rig.call("record_ring", json!({"device": "pixel", "seconds": 10, "logs": false})).unwrap();
    assert!(fake.lock().unwrap().as_ref().unwrap().stopped.load(Ordering::SeqCst));
}

#[cfg(unix)]
#[test]
fn a_ring_armed_with_only_seconds_starts_no_log_source_and_reads_no_guest_pair() {
    let rig = Rig::new();
    let (started, _fake) = super::tests::fake_sources(&rig.rec);
    let asked = Arc::new(AtomicU64::new(0));
    let count = asked.clone();
    rig.rec.set_guest_pairs(Arc::new(move |_, _| {
        count.fetch_add(1, Ordering::SeqCst);
        Ok(None)
    }));
    let armed = rig.arm(10);
    assert_eq!(armed["logs"], false, "{armed}");
    assert_eq!(started.load(Ordering::SeqCst), 0, "logs are off unless asked");
    assert_eq!(asked.load(Ordering::SeqCst), 0, "no guest pair without logs");
    // A resize that doesn't name logs keeps them off.
    rig.call("record_ring", json!({"device": "pixel", "seconds": 20})).unwrap();
    assert_eq!(started.load(Ordering::SeqCst), 0);
}

/// #6350: as a take's, when it is armed and when a resize turns its logs on.
#[test]
fn a_rings_log_source_gets_the_device_set_of_its_device() {
    let rig = Rig::new();
    let asked = Arc::new(Mutex::new(Vec::new()));
    let seen = asked.clone();
    rig.rec.set_log_sources(Arc::new(move |t| {
        seen.lock().unwrap().push(t.set.clone());
        Ok(Vec::new())
    }));
    let mut find = |p: &Value, screen: bool| devices(p, screen).map(|t| Target { set: Some("/sets/private".into()), ..t });
    for logs in [true, false, true] {
        rig.rec.call("record_ring", &json!({"device": "pixel", "seconds": 10, "logs": logs}), &mut find).unwrap();
    }
    assert_eq!(*asked.lock().unwrap(), [Some("/sets/private".to_owned()), Some("/sets/private".to_owned())]);
}

#[test]
fn a_ring_with_logs_and_no_source_says_so() {
    let rig = Rig::new();
    let armed = rig.arm_logs(10);
    assert!(armed["note"].as_str().unwrap().contains("logs: no log source runs for this device"), "{armed}");
}

#[test]
fn a_ring_whose_guest_pair_cannot_be_read_says_so_and_a_pair_is_read_when_logs_start() {
    let rig = Rig::new();
    let asked = Arc::new(AtomicU64::new(0));
    let count = asked.clone();
    rig.rec.set_guest_pairs(Arc::new(move |_, _| {
        count.fetch_add(1, Ordering::SeqCst);
        Err("adb: no device".into())
    }));
    let armed = rig.arm_logs(10);
    assert_eq!(asked.load(Ordering::SeqCst), 1, "read as the logs start");
    assert!(armed["note"].as_str().unwrap().contains("error: guest clock: adb: no device"), "{armed}");
}

/// #6294: a clip's manifest keeps the ring's notes without this host's paths.
#[test]
fn a_saved_clips_warnings_name_no_host_path() {
    let rig = Rig::new();
    rig.rec.set_guest_pairs(Arc::new(|_, _| Err("/Users/somebody/adb: no device".into())));
    rig.arm_idle(json!({"seconds": 10, "logs": true}));
    rig.run_until_segments(2);
    let saved = rig.call("record_save", json!({"device": "pixel"})).unwrap();
    let warnings = rig.manifest(saved["id"].as_str().unwrap()).warnings;
    assert!(warnings.contains(&"error: guest clock: <path>/adb: no device".to_owned()), "{warnings:?}");
}

#[cfg(unix)]
impl Rig {
    /// Waits until the ring holds `n` lines of `track`, draining its log sources into it as the
    /// worker's 1 s tick would (an idle ring has no worker).
    fn wait_for_lines(&self, track: &str, n: u64) {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            self.rec.drain_ring_logs("pixel");
            if self.call("record_ring", json!({"device": "pixel"})).unwrap()["lines"][track].as_u64().unwrap_or(0) >= n {
                return;
            }
            assert!(Instant::now() < deadline, "timed out waiting for {n} {track} lines");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

/// The arm's race (#1043 review): a source started after the worker ended and closed the logs is
/// stopped at once, not left reading with no one to stop it.
#[cfg(unix)]
#[test]
fn a_log_source_started_after_the_worker_ended_is_stopped_not_kept() {
    let rig = Rig::new();
    rig.rec.insert_idle_ring("pixel");
    // `pump` ended: `run` closed the logs, then the arm's start_logs runs.
    rig.rec.end_ring_logs("pixel");
    let (reader, _writer) = std::io::pipe().unwrap();
    let stopped = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let seen = stopped.clone();
    rig.rec.start_ring_logs(
        "pixel",
        vec![super::logs::LogSource {
            name: "logcat".into(),
            clock: "host-wall".into(),
            format: super::logs::Format::Logcat(sim_core::logline::LogcatFormat::Epoch),
            timebase: None,
            lines: Box::new(std::io::BufReader::new(reader)),
            stop: Box::new(move || seen.store(true, Ordering::SeqCst)),
        }],
    );
    assert!(stopped.load(Ordering::SeqCst), "the late source was stopped");
    assert_eq!(rig.rec.ring_taps("pixel"), 0, "and not kept");
}
