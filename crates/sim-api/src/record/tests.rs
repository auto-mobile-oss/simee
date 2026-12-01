//! The record methods on fake media (everywhere unix) and, in a Linux build with `openh264`, on
//! the real encoder and the synthetic device display of `simee-whep-tests`.

#![allow(clippy::unwrap_used)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use sim_core::device::DeviceState;
use sim_core::recording::{Manifest, State, VideoState};
use sim_encode::stream::{AccessUnit, Controls, Encoder, Flow, Source};
use sim_encode::{EncoderConfig, pacing::Pacing};

use super::*;
use crate::stream::Target;

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

pub(super) struct FakeClock(Mutex<Instant>);

impl FakeClock {
    fn advance(&self, by: Duration) {
        *self.0.lock().unwrap() += by;
    }
}

impl Clock for FakeClock {
    fn now(&self) -> Instant {
        *self.0.lock().unwrap()
    }
}

/// A fresh directory that goes away with the test.
struct Temp(PathBuf);

impl Temp {
    fn new() -> Temp {
        static N: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!("simee-record-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        std::fs::create_dir_all(&dir).unwrap();
        Temp(dir)
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A baseline SPS for a 96x160 picture, then a PPS.
const SPS: [u8; 8] = [0x67, 0x42, 0xc0, 0x1e, 0xda, 0x18, 0x56, 0x80];
const PPS: [u8; 4] = [0x68, 0xce, 0x3c, 0x80];

fn annexb(nals: &[&[u8]]) -> Vec<u8> {
    nals.iter().flat_map(|n| [&[0, 0, 0, 1][..], n].concat()).collect()
}

fn idr(tag: u8) -> Vec<u8> {
    annexb(&[&SPS, &PPS, &[0x65, 0x88, tag, 0, 7]])
}

fn delta(tag: u8) -> Vec<u8> {
    annexb(&[&[0x41, 0x9a, tag, 0x80]])
}

/// A frame every 8 ms in real time.
struct TickSource {
    next: Instant,
    newest: Option<u64>,
}

impl Source for TickSource {
    type Picture = u64;

    fn wait(&mut self, deadline: Instant) -> sim_encode::Result<Option<Instant>> {
        let at = self.next.min(deadline);
        std::thread::sleep(at.saturating_duration_since(Instant::now()));
        if self.next > deadline {
            return Ok(None);
        }
        self.newest = Some(self.newest.map_or(0, |n| n + 1));
        self.next += ms(8);
        Ok(Some(at))
    }

    fn picture(&mut self) -> sim_encode::Result<Option<&u64>> {
        Ok(self.newest.as_ref())
    }
}

/// Like a real encoder: an IDR when asked and every `interval` of its own accord.
struct CountingEncoder {
    encodes: Arc<AtomicUsize>,
    interval: Duration,
    last_key: Option<Duration>,
}

impl Encoder<u64> for CountingEncoder {
    fn encode(&mut self, picture: &u64, pts: Duration, keyframe: bool) -> sim_encode::Result<Vec<AccessUnit>> {
        self.encodes.fetch_add(1, Ordering::SeqCst);
        let keyframe = keyframe || self.last_key.is_none_or(|last| pts.saturating_sub(last) >= self.interval);
        if keyframe {
            self.last_key = Some(pts);
        }
        let data = if keyframe { idr(*picture as u8) } else { delta(*picture as u8) };
        Ok(vec![AccessUnit { data, pts, keyframe, heartbeat: false, encode_time: Duration::ZERO }])
    }

    fn set_bitrate(&mut self, _: u64) -> sim_encode::Result<()> {
        Ok(())
    }
}

/// `simee-encode`'s own loop on a fake source and encoder, counting loops and encodes.
#[derive(Default)]
pub(super) struct CountingMedia {
    runs: AtomicUsize,
    encodes: Arc<AtomicUsize>,
    configs: Mutex<Vec<EncoderConfig>>,
}

impl Media for CountingMedia {
    fn available(&self) -> Result<(), String> {
        Ok(())
    }

    fn run(
        &self,
        _: &Target,
        config: &EncoderConfig,
        pacing: Pacing,
        controls: &Controls,
        sink: &mut dyn FnMut(AccessUnit) -> sim_encode::Result<Flow>,
    ) -> Result<(), String> {
        self.runs.fetch_add(1, Ordering::SeqCst);
        self.configs.lock().unwrap().push(config.clone());
        let mut source = TickSource { next: Instant::now(), newest: None };
        let mut encoder = CountingEncoder { encodes: self.encodes.clone(), interval: config.keyframe_interval, last_key: None };
        sim_encode::stream::run(&mut source, &mut encoder, pacing, controls, sink).map(drop).map_err(|e| e.to_string())
    }
}

struct Rig {
    rec: Recorders,
    clock: Arc<FakeClock>,
    media: Arc<CountingMedia>,
    hubs: Arc<Hubs>,
    root: Temp,
}

impl Rig {
    fn new() -> Rig {
        let root = Temp::new();
        let clock = Arc::new(FakeClock(Mutex::new(Instant::now())));
        let media = Arc::new(CountingMedia::default());
        let hubs = Arc::new(Hubs::new());
        let rec = Recorders::new(root.0.join("recordings"), clock.clone(), media.clone(), hubs.clone());
        Rig { rec, clock, media, hubs, root }
    }

    fn call(&self, method: &str, p: Value) -> Result<Value, String> {
        self.rec.call(method, &p, &mut devices)
    }

    fn start(&self, p: Value) -> Value {
        self.call("record_start", p).expect("record_start")
    }

    fn manifest(&self, id: &str) -> Manifest {
        serde_json::from_value(self.call("recording", json!({"id": id})).expect("recording")).expect("a manifest")
    }

    #[cfg(unix)]
    fn store_update(&self, id: &str, change: impl FnOnce(&mut Manifest)) {
        self.rec.store.update("pixel", id, change).expect("update");
    }

    fn dir(&self, device: &str, id: &str) -> PathBuf {
        self.root.0.join("recordings").join(device).join(id)
    }
}

fn target(udid: &str, platform: Platform, state: DeviceState) -> Target {
    Target { platform, udid: udid.into(), name: udid.into(), state, avd_dir: None, screen: Some((96, 160)), set: None }
}

/// `pixel` (the default) is a booted Android device, `iphone` a booted iOS one, `off` isn't booted.
fn devices(p: &Value, _screen: bool) -> Result<Target, String> {
    match p["device"].as_str().unwrap_or("pixel") {
        "pixel" | "booted" => Ok(target("pixel", Platform::Android, DeviceState::Booted)),
        "iphone" => Ok(target("iphone", Platform::Ios, DeviceState::Booted)),
        "off" => Ok(target("off", Platform::Android, DeviceState::Shutdown)),
        other => Err(format!("no device matches `{other}`")),
    }
}

fn id_of(started: &Value) -> String {
    started["id"].as_str().expect("an id").to_owned()
}

// ---------------------------------------------------------------------------------------------
// A mini fMP4 reader: just what the tests check of a segment.

fn boxes(data: &[u8]) -> Vec<([u8; 4], &[u8], usize)> {
    let (mut at, mut out) = (0, Vec::new());
    while at + 8 <= data.len() {
        let len = u32::from_be_bytes(data[at..at + 4].try_into().unwrap()) as usize;
        assert!(len >= 8 && at + len <= data.len(), "box at {at} runs past the data");
        out.push((data[at + 4..at + 8].try_into().unwrap(), &data[at + 8..at + len], at));
        at += len;
    }
    assert_eq!(at, data.len(), "boxes cover the data");
    out
}

fn child<'a>(data: &'a [u8], kind: &[u8; 4]) -> &'a [u8] {
    boxes(data).into_iter().find(|b| &b.0 == kind).unwrap_or_else(|| panic!("no {}", String::from_utf8_lossy(kind))).1
}

fn u32_at(d: &[u8], at: usize) -> u32 {
    u32::from_be_bytes(d[at..at + 4].try_into().unwrap())
}

struct Seg {
    /// First sample's `tfdt`, in nanoseconds.
    tfdt_ns: u64,
    /// `(duration ticks, size, flags)` per sample.
    runs: Vec<(u32, u32, u32)>,
    mdat: Vec<u8>,
}

impl Seg {
    fn parse(media: &[u8]) -> Seg {
        let top = boxes(media);
        assert_eq!(top.iter().map(|b| b.0).collect::<Vec<_>>(), [*b"styp", *b"moof", *b"mdat"]);
        let traf = child(top[1].1, b"traf");
        let tfdt = child(traf, b"tfdt");
        let ticks = u64::from_be_bytes(tfdt[4..12].try_into().unwrap());
        let trun = child(traf, b"trun");
        let n = u32_at(trun, 4) as usize;
        let runs = (0..n).map(|i| (u32_at(trun, 12 + 12 * i), u32_at(trun, 16 + 12 * i), u32_at(trun, 20 + 12 * i))).collect();
        Seg { tfdt_ns: (u128::from(ticks) * 1_000_000_000 / 90_000) as u64, runs, mdat: top[2].1.to_vec() }
    }

    /// The first sample's NAL type (its length-prefixed first unit).
    fn first_nal(&self) -> u8 {
        self.mdat[4] & 0x1f
    }

    fn duration_ns(&self) -> u64 {
        self.runs.iter().map(|r| u64::from(r.0)).sum::<u64>() * 1_000_000_000 / 90_000
    }
}

fn index(dir: &Path) -> Vec<Value> {
    let text = std::fs::read_to_string(dir.join("video").join("index.jsonl")).expect("index.jsonl");
    text.lines().map(|l| serde_json::from_str(l).expect("an index line")).collect()
}

/// What a finished take's `video/` and manifest must say, whatever fed it. Returns the parsed
/// segments.
fn check_files(dir: &Path, m: &Manifest) -> Vec<Seg> {
    check_files_as(dir, m, State::Complete)
}

fn check_files_as(dir: &Path, m: &Manifest, state: State) -> Vec<Seg> {
    assert_eq!(m.state, state);
    let video = m.video.as_ref().expect("video");
    assert_eq!((video.state, video.codec.as_str()), (VideoState::Segments, "h264"));
    let init = std::fs::read(dir.join("video/init.mp4")).expect("init.mp4");
    assert_eq!(boxes(&init).iter().map(|b| b.0).collect::<Vec<_>>(), [*b"ftyp", *b"moov"]);
    let lines = index(dir);
    assert!(!lines.is_empty(), "at least one sealed segment");
    let mut bytes = init.len() as u64;
    let mut segs = Vec::new();
    for (n, line) in lines.iter().enumerate() {
        assert_eq!(line["seq"], n, "numbered in order");
        let media = std::fs::read(dir.join(format!("video/seg-{n:06}.m4s"))).expect("a segment per index line");
        assert_eq!(line["bytes"], media.len(), "segment {n}'s size is the index's");
        bytes += media.len() as u64;
        let seg = Seg::parse(&media);
        assert_eq!(seg.first_nal(), 5, "segment {n} starts at an IDR");
        assert_eq!(line["samples"], seg.runs.len(), "segment {n}'s sample count");
        assert_eq!(seg.runs[0].2, 0x0200_0000, "the first sample is flagged a sync sample");
        // The tfdt is in 90 kHz ticks: the index's nanoseconds round to one of them.
        assert!(
            line["t_ns"].as_u64().unwrap().abs_diff(seg.tfdt_ns) <= 11_112,
            "the index's start is the segment's tfdt: {line} against {}",
            seg.tfdt_ns
        );
        let keys = line["idr_t_ns"].as_array().unwrap();
        assert_eq!(keys[0], line["t_ns"]);
        assert_eq!(keys.len(), seg.runs.iter().filter(|r| r.2 == 0x0200_0000).count());
        segs.push(seg);
    }
    assert_eq!(std::fs::read_dir(dir.join("video")).unwrap().count(), lines.len() + 2, "init, index and one file per line");
    for pair in lines.windows(2) {
        assert_eq!(pair[0]["end_ns"], pair[1]["t_ns"], "segments are contiguous");
    }
    assert_eq!(video.bytes, bytes, "the manifest counts the video's bytes");
    assert_eq!(video.offset_ns, lines[0]["t_ns"], "offset_ns is the first sample's time");
    assert_eq!(m.span.t1_ns, lines.last().unwrap()["end_ns"], "the span ends where the last segment does");
    assert_eq!(video.tfdt_base_ns, 0);
    segs
}

/// What a loaded host may add to a timing the take can't help: a worker thread that wakes late.
const SCHEDULING: Duration = Duration::from_millis(50);

fn wait_until(what: &str, mut cond: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !cond() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(ms(10));
    }
}

// ---------------------------------------------------------------------------------------------

#[test]
fn a_take_of_five_seconds_leaves_segments_that_parse_back_and_start_at_idrs() {
    let rig = Rig::new();
    let origin = Instant::now();
    let started = rig.start(json!({"device": "pixel"}));
    let id = id_of(&started);
    assert_eq!(started["state"], "recording");
    assert_eq!(started["shared_encoder"], false, "it opened the encoder");
    assert_eq!(started["dir"].as_str().map(Path::new), Some(rig.dir("pixel", started["id"].as_str().unwrap()).as_path()));
    assert!(started["lease_token"].as_str().is_some_and(|t| t.len() == 32), "{started}");
    let t0 = Instant::now();
    // record_start returned after the init segment: it's on disk, and the manifest knows the video.
    let dir = rig.dir("pixel", &id);
    assert!(dir.join("video/init.mp4").is_file());
    let early = rig.manifest(&id);
    assert_eq!(early.state, State::Recording);
    let video = early.video.expect("video is real once the init is written");
    assert_eq!((video.width, video.height, video.state), (96, 160, VideoState::Segments));
    assert_eq!((video.fps_max, video.keyframe_interval_ms, video.max_size, video.max_size_requested), (30, 1000, 160, 1280));

    std::thread::sleep(ms(5000).saturating_sub(t0.elapsed()));
    // The wall time is up to the stop request: how long a loaded host takes to finish the files isn't the take's.
    let stop_at = Instant::now();
    let stopped = rig.call("record_stop", json!({"id": id})).expect("record_stop");
    let wall = stop_at - origin;
    let m: Manifest = serde_json::from_value(stopped).expect("record_stop answers the manifest");
    let segs = check_files(&dir, &m);
    assert_eq!(segs.len(), 3, "two sealed at an IDR after two seconds each, and the tail: {:?}", index(&dir));
    let lines = index(&dir);
    for line in &lines[..2] {
        let span = line["end_ns"].as_u64().unwrap() - line["t_ns"].as_u64().unwrap();
        assert!((1_900_000_000..=2_100_000_000).contains(&span), "a segment is two GOPs of a second: {line}");
    }
    // The whole take is within a frame or two of the wall time it ran.
    let shown = Duration::from_nanos(m.span.t1_ns);
    let frame = ms(1000 / 30);
    assert!(shown.abs_diff(wall) <= frame * 2 + SCHEDULING, "the take spans {shown:?} of a {wall:?} wall time");
    // Samples' own durations add up to the same span.
    let samples: u64 = segs.iter().map(Seg::duration_ns).sum();
    let started_at = Duration::from_nanos(m.video.as_ref().unwrap().offset_ns);
    assert!(
        Duration::from_nanos(samples).abs_diff(shown - started_at) <= frame * 3 + SCHEDULING,
        "{samples} ns of samples against {shown:?}"
    );
    assert!(m.warnings.is_empty(), "{:?}", m.warnings);
    assert_eq!(rig.media.runs.load(Ordering::SeqCst), 1);
}

#[test]
fn stopping_a_stopped_recording_changes_nothing_and_an_unknown_one_is_an_error() {
    let rig = Rig::new();
    let id = id_of(&rig.start(json!({})));
    let first = rig.call("record_stop", json!({"id": id})).unwrap();
    assert_eq!(first["state"], "complete");
    assert_eq!(rig.call("record_stop", json!({"id": id})).unwrap(), first);
    let err = rig.call("record_stop", json!({"id": "rec-20260101T000000-0000"})).unwrap_err();
    assert!(err.contains("no recording"), "{err}");
    assert!(rig.call("record_stop", json!({"id": "../x"})).unwrap_err().contains("isn't a recording id"));
}

#[test]
fn a_recording_another_process_is_writing_is_read_not_controlled() {
    let rig = Rig::new();
    let id = id_of(&rig.start(json!({})));
    // As seen from a process that doesn't hold the take: a registry of its own on the same files.
    let other = Recorders::new(rig.root.0.join("recordings"), rig.clock.clone(), rig.media.clone(), Arc::new(Hubs::new()));
    let call = |method: &str, p: Value| other.call(method, &p, &mut devices);
    let status = call("record_status", json!({"id": id})).unwrap();
    assert_eq!((status["state"].as_str(), status["elsewhere"].as_bool()), (Some("recording"), Some(true)), "{status}");
    let err = call("record_stop", json!({"id": id})).unwrap_err();
    assert!(err.contains("another process"), "{err}");
    assert!(call("record_mark", json!({"id": id, "label": "x"})).unwrap_err().contains("isn't running in this process"));
    assert!(call("recording_delete", json!({"id": id})).unwrap_err().contains("record_stop"), "a live manifest is never deleted");
    assert_eq!(call("recordings", json!({})).unwrap()["recordings"][0]["state"], "recording");
    assert_eq!(rig.call("record_stop", json!({"id": id})).unwrap()["state"], "complete");
}

#[test]
fn a_take_that_cannot_write_its_manifest_finishes_as_partial_and_can_be_deleted() {
    let rig = Rig::new();
    let id = id_of(&rig.start(json!({})));
    let take = rig.rec.take(&id).expect("running");
    std::thread::sleep(ms(1500));
    // The next tick's write fails, as on a full disk.
    take.fail_tick.store(true, Ordering::SeqCst);
    wait_until("the take to give up", || take.progress().ended);
    let status = rig.call("record_status", json!({"id": id})).unwrap();
    assert_eq!(status["state"], "finalizing", "the worker is over but nobody has stopped it: {status}");
    assert!(status["error"].as_str().is_some_and(|e| e.contains("injected write failure")), "{status}");
    let m: Manifest = serde_json::from_value(rig.call("record_stop", json!({"id": id})).unwrap()).unwrap();
    assert_eq!(m.state, State::Partial);
    assert!(m.warnings.iter().any(|w| w.starts_with("error:") && w.contains("injected")), "{:?}", m.warnings);
    // What was written is sealed and readable, and the subscription is gone: a new take opens its own encode.
    let segs = check_files_as(&rig.dir("pixel", &id), &m, State::Partial);
    assert!(!segs.is_empty());
    assert_eq!(rig.call("recording_delete", json!({"id": id})).unwrap(), json!({"deleted": id}));
    let again = rig.start(json!({}));
    assert_eq!(again["shared_encoder"], false, "nothing held the encoder");
    rig.rec.stop_all();
}

/// The child half of the crash test: records on fake media under the root it is given, says which
/// recording, and waits to be killed. A test of its own only when the parent starts it.
#[test]
fn a_child_recorder_for_the_crash_test() {
    let Some(root) = std::env::var_os("SIMEE_RECORD_CHILD_ROOT").map(PathBuf::from) else { return };
    let clock = Arc::new(FakeClock(Mutex::new(Instant::now())));
    let rec = Recorders::new(root.join("recordings"), clock, Arc::new(CountingMedia::default()), Arc::new(Hubs::new()));
    let started = rec.call("record_start", &json!({"lease_s": 0}), &mut devices).expect("start");
    std::fs::write(root.join("id.txt.tmp"), id_of(&started)).unwrap();
    std::fs::rename(root.join("id.txt.tmp"), root.join("id.txt")).unwrap();
    std::thread::sleep(Duration::from_secs(120));
}

#[cfg(unix)]
#[test]
fn a_recording_whose_process_was_killed_is_partial_and_can_be_stopped_and_deleted() {
    let rig = Rig::new();
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "record::tests::a_child_recorder_for_the_crash_test", "--nocapture", "--test-threads=1"])
        .env("SIMEE_RECORD_CHILD_ROOT", &rig.root.0)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("child");
    let id_file = rig.root.0.join("id.txt");
    wait_until("the child to record", || id_file.exists());
    let id = std::fs::read_to_string(&id_file).unwrap();
    // Alive: its recording is read, not controlled.
    let live = rig.call("record_status", json!({"id": id})).unwrap();
    assert_eq!((live["state"].as_str(), live["elsewhere"].as_bool()), (Some("recording"), Some(true)), "{live}");
    assert!(rig.call("record_stop", json!({"id": id})).unwrap_err().contains("another process"));
    assert!(rig.call("recording_delete", json!({"id": id})).is_err());
    std::thread::sleep(ms(2200));
    child.kill().expect("SIGKILL");
    child.wait().expect("reaped");
    // Dead: the next read marks it partial, and it can be stopped (a no-op) and deleted.
    let dead = rig.call("record_status", json!({"id": id})).unwrap();
    assert_eq!((dead["state"].as_str(), dead.get("elsewhere")), (Some("partial"), None), "{dead}");
    let m = rig.manifest(&id);
    assert_eq!(m.state, State::Partial);
    assert!(m.warnings.iter().any(|w| w.starts_with("crashed")), "{:?}", m.warnings);
    assert!(!index(&rig.dir("pixel", &id)).is_empty(), "the sealed segments are still there");
    assert_eq!(rig.call("record_stop", json!({"id": id})).unwrap()["state"], "partial");
    assert_eq!(rig.call("recording_delete", json!({"id": id})).unwrap(), json!({"deleted": id}));
}

#[cfg(unix)]
#[test]
fn starting_a_recording_recovers_the_ones_a_dead_process_left() {
    let rig = Rig::new();
    let id = id_of(&rig.start(json!({})));
    // A recording no process holds: the lock file is free and the manifest still says recording.
    rig.rec.take(&id).expect("running").request_stop();
    let dir = rig.dir("pixel", &id);
    wait_until("the take to end", || rig.rec.take(&id).is_none_or(|t| t.progress().ended));
    let other = Recorders::new(rig.root.0.join("recordings"), rig.clock.clone(), rig.media.clone(), Arc::new(Hubs::new()));
    rig.store_update(&id, |m| m.state = State::Recording);
    drop(rig.rec.takes().remove(&id));
    let started = other.call("record_start", &json!({}), &mut devices).unwrap();
    let recovered = serde_json::from_value::<Manifest>(other.call("recording", &json!({"id": id}), &mut devices).unwrap()).unwrap();
    assert_eq!(recovered.state, State::Partial, "{recovered:?} {dir:?}");
    other.call("record_stop", &json!({"id": id_of(&started)}), &mut devices).unwrap();
}

#[test]
fn only_the_token_renews_the_lease_and_a_lapse_ends_the_take() {
    let rig = Rig::new();
    let started = rig.start(json!({"lease_s": 10}));
    let (id, token) = (id_of(&started), started["lease_token"].as_str().unwrap().to_owned());
    assert_eq!(started["lease_s"], 10);
    rig.clock.advance(Duration::from_secs(8));
    // Reads: by id, by device, with a wrong token. None renews.
    let by_id = rig.call("record_status", json!({"id": id})).unwrap();
    assert_eq!(by_id["state"], "recording");
    assert!(by_id.to_string().find(&token).is_none(), "the token is never echoed");
    assert!(by_id["lease_expires_in_s"].as_f64().unwrap() <= 2.0, "{by_id}");
    let by_device = rig.call("record_status", json!({"device": "pixel"})).unwrap();
    assert_eq!((by_device["ring"].as_str(), by_device["takes"].as_array().map(Vec::len)), (Some("off"), Some(1)));
    let wrong = rig.call("record_status", json!({"id": id, "lease_token": "0".repeat(32)})).unwrap_err();
    assert!(wrong.contains("doesn't match"), "{wrong}");
    // The holder renews: 8 s more from the renewal is 16 s in, past the original 10.
    let renewed = rig.call("record_status", json!({"id": id, "lease_token": token})).unwrap();
    assert!(renewed["lease_expires_in_s"].as_f64().unwrap() > 9.0, "{renewed}");
    rig.clock.advance(Duration::from_secs(8));
    assert_eq!(rig.call("record_status", json!({"device": "pixel"})).unwrap()["takes"].as_array().unwrap().len(), 1, "still alive");
    // Nobody renews again: the next call past the lease finds it ended, finished and marked.
    rig.clock.advance(Duration::from_secs(3));
    let after = rig.call("record_status", json!({"id": id})).unwrap();
    assert_eq!(after["state"], "complete", "{after}");
    let m = rig.manifest(&id);
    assert!(m.warnings.iter().any(|w| w.starts_with("lease_lapsed")), "{:?}", m.warnings);
    check_files(&rig.dir("pixel", &id), &m);
}

#[test]
fn lease_s_zero_is_no_lease() {
    let rig = Rig::new();
    let started = rig.start(json!({"lease_s": 0}));
    assert_eq!(started["lease_s"], Value::Null);
    rig.clock.advance(Duration::from_secs(86_400));
    let status = rig.call("record_status", json!({"id": id_of(&started)})).unwrap();
    assert_eq!(status["state"], "recording");
    assert!(status.get("lease_expires_in_s").is_none());
    rig.rec.stop_all();
    assert!(rig.call("record_start", json!({"lease_s": 86_401})).unwrap_err().contains("at most 86400"));
}

#[test]
fn a_running_recording_cannot_be_deleted_and_a_stopped_one_can() {
    let rig = Rig::new();
    let id = id_of(&rig.start(json!({})));
    let err = rig.call("recording_delete", json!({"id": id})).unwrap_err();
    assert!(err.contains("record_stop"), "{err}");
    assert!(rig.dir("pixel", &id).is_dir(), "refusing leaves it alone");
    rig.call("record_stop", json!({"id": id})).unwrap();
    assert_eq!(rig.call("recording_delete", json!({"id": id})).unwrap(), json!({"deleted": id}));
    assert!(!rig.dir("pixel", &id).exists());
    assert!(rig.call("recording", json!({"id": id})).unwrap_err().contains("no recording"));
    assert_eq!(rig.call("recordings", json!({})).unwrap()["recordings"], json!([]));
}

#[test]
fn a_marker_lands_in_the_events_with_its_time_and_in_the_manifest() {
    let rig = Rig::new();
    let id = id_of(&rig.start(json!({})));
    std::thread::sleep(ms(200));
    let first = rig.call("record_mark", json!({"id": id, "label": "login tapped"})).unwrap()["t_ns"].as_u64().unwrap();
    let both = rig.call("record_mark", json!({"device": "pixel", "label": "second"})).unwrap();
    let second = both["marked"][0]["t_ns"].as_u64().unwrap();
    assert!(second > first && first >= 200_000_000, "{first} {second}");
    assert_eq!(both["marked"][0]["id"], id);
    assert!(rig.call("record_mark", json!({"id": id, "label": " "})).is_err());
    assert!(rig.call("record_mark", json!({"id": id})).unwrap_err().contains("label"));
    assert!(rig.call("record_mark", json!({"device": "off", "label": "x"})).is_err());
    // On disk at once (a reader follows the writer), through the track reader.
    let events = rig.dir("pixel", &id).join("events.jsonl");
    let text = std::fs::read_to_string(&events).unwrap();
    let rows: Vec<Value> = text.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!(rows.len(), 2);
    assert_eq!(
        (rows[0]["track"].as_str(), rows[0]["type"].as_str(), rows[0]["args"]["label"].as_str()),
        (Some("marker"), Some("marker"), Some("login tapped"))
    );
    assert_eq!(rows[0]["t"], first);
    let page = sim_core::recording::track::TrackReader::open(&events).unwrap().range(0, i64::MAX, 10, None).unwrap();
    assert_eq!(page.rows.len(), 2);
    let m = rig.call("record_stop", json!({"id": id})).unwrap();
    assert_eq!((m["markers"].as_u64(), m["tracks"]["events"]["count"].as_u64()), (Some(2), Some(2)));
    let err = rig.call("record_mark", json!({"id": id, "label": "late"})).unwrap_err();
    assert!(err.contains("isn't running"), "{err}");
}

#[test]
fn recordings_page_newest_first_and_keep_is_set_through_recording() {
    let rig = Rig::new();
    let mut ids = Vec::new();
    for _ in 0..3 {
        let id = id_of(&rig.start(json!({})));
        rig.call("record_stop", json!({"id": id})).unwrap();
        ids.push(id);
        // Ids are named from the second: the next take starts in the next one.
        std::thread::sleep(ms(1100));
    }
    let all = rig.call("recordings", json!({})).unwrap();
    let listed: Vec<&str> = all["recordings"].as_array().unwrap().iter().map(|r| r["id"].as_str().unwrap()).collect();
    assert_eq!(listed, [&ids[2], &ids[1], &ids[0]]);
    assert_eq!(all["next_cursor"], Value::Null);
    let first = &all["recordings"][0];
    assert_eq!((first["device"].as_str(), first["state"].as_str(), first["keep"].as_bool()), (Some("pixel"), Some("complete"), Some(true)));
    assert_eq!(first["video"]["state"], "segments");
    let page = rig.call("recordings", json!({"limit": 2})).unwrap();
    assert_eq!(page["recordings"].as_array().unwrap().len(), 2);
    let rest = rig.call("recordings", json!({"limit": 2, "cursor": page["next_cursor"]})).unwrap();
    assert_eq!(rest["recordings"][0]["id"], json!(ids[0]));
    assert_eq!(rest["next_cursor"], Value::Null);
    assert_eq!(rig.call("recordings", json!({"device": "other"})).unwrap()["recordings"], json!([]));
    assert!(rig.call("recordings", json!({"device": "../x"})).is_err());
    assert!(rig.call("recordings", json!({"limit": 0})).is_err());
    let unpinned = rig.call("recording", json!({"id": ids[0], "keep": false})).unwrap();
    assert_eq!(unpinned["keep"], false);
    assert!(!rig.manifest(&ids[0]).keep);
    assert!(rig.manifest(&ids[1]).keep);
    let kept = rig.call("record_start", json!({"keep": false})).unwrap();
    assert!(!rig.manifest(&id_of(&kept)).keep, "a take can start unpinned");
    rig.rec.stop_all();
}

#[test]
fn what_cannot_be_recorded_says_why_and_leaves_nothing_behind() {
    let rig = Rig::new();
    let nothing_left = |rig: &Rig| assert_eq!(rig.call("recordings", json!({})).unwrap()["recordings"], json!([]));
    let err = rig.call("record_start", json!({"device": "off"})).unwrap_err();
    assert!(err.contains("isn't booted"), "{err}");
    let err = rig.call("record_start", json!({"device": "nope"})).unwrap_err();
    assert!(err.contains("no device"), "{err}");
    if cfg!(not(target_os = "macos")) {
        let err = rig.call("record_start", json!({"device": "iphone"})).unwrap_err();
        assert!(err.starts_with("unsupported") && err.contains("iOS simulators run only on macOS"), "{err}");
    }
    for (bad, says) in [
        (json!({"video": "hd"}), "`video` is an object"),
        (json!({"video": {"codec": "vp9"}}), "`video` takes fps, max_size, bitrate and transcode, not `codec`"),
        (json!({"video": {"transcode": "best"}}), "size, fast or off"),
        (json!({"video": {"fps": "fast"}}), "whole number"),
        (json!({"video": {"fps": 0}}), "fps"),
        (json!({"keep": "yes"}), "keep"),
    ] {
        let err = rig.call("record_start", bad.clone()).unwrap_err();
        assert!(err.contains(says), "{bad}: {err}");
    }
    nothing_left(&rig);
    assert_eq!(rig.media.runs.load(Ordering::SeqCst), 0, "no encoder was started for any of it");
}

#[test]
fn a_recording_asking_for_other_encoder_settings_than_the_one_running_is_refused_with_what_runs() {
    let rig = Rig::new();
    let first = rig.start(json!({"video": {"fps": 24, "max_size": 640}}));
    assert_eq!((first["fps"].as_u64(), first["max_size"].as_u64()), (Some(24), Some(640)));
    let err = rig.call("record_start", json!({"video": {"max_size": 0}})).unwrap_err();
    assert!(err.contains("full size") && err.contains("24 fps") && err.contains("640"), "{err}");
    let err = rig.call("record_start", json!({"video": {"fps": 60}})).unwrap_err();
    assert!(err.contains("60 fps") && err.contains("24 fps"), "{err}");
    // Leaving them out joins and takes what is in force; the recorder's keyframe interval is the GOP.
    let second = rig.start(json!({}));
    assert_eq!(
        (second["shared_encoder"].as_bool(), second["fps"].as_u64(), second["max_size"].as_u64()),
        (Some(true), Some(24), Some(640))
    );
    assert_eq!(rig.media.runs.load(Ordering::SeqCst), 1, "two recordings, one encode");
    assert_eq!(rig.media.configs.lock().unwrap()[0].keyframe_interval, Duration::from_secs(1));
    assert_eq!(rig.call("recordings", json!({})).unwrap()["recordings"].as_array().unwrap().len(), 2, "the refused ones left no directory");
    let status = rig.call("record_status", json!({"device": "pixel"})).unwrap();
    assert_eq!(status["takes"].as_array().unwrap().len(), 2);
    rig.rec.stop_all();
}

// ---------------------------------------------------------------------------------------------
// One encode for a stream and a recording.

mod with_a_stream {
    use sim_rtc::{InputSession, PublisherConfig, PublisherEvent, Sent};

    use super::*;
    use crate::stream::{Connected, MakeInput, Publication, Streams, Whip};

    struct Counting(Arc<AtomicUsize>);

    struct FakePublication(Arc<AtomicUsize>);

    impl Publication for FakePublication {
        fn send(&mut self, access_unit: &[u8], _: Duration) -> sim_rtc::Result<Sent> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(Sent::Queued { packets: 1, keyframe: access_unit.get(4) == Some(&0x67) })
        }

        fn resource(&self) -> String {
            "http://127.0.0.1:8889/sim/whip/session-0".into()
        }

        fn close(self: Box<Self>) -> sim_rtc::Result<()> {
            Ok(())
        }
    }

    impl Whip for Counting {
        fn connect(
            &self,
            _: PublisherConfig,
            _: Option<InputSession>,
            _: Box<dyn FnMut(PublisherEvent) + Send>,
        ) -> sim_rtc::Result<Connected> {
            Ok(Connected { publication: Box::new(FakePublication(self.0.clone())), input_note: None })
        }
    }

    struct NoInput;

    impl crate::stream::DeviceInput for NoInput {
        fn call(&mut self, _: &str, _: &Value) -> Result<Value, String> {
            Ok(Value::Null)
        }
    }

    #[test]
    fn a_recording_beside_a_stream_adds_no_second_encode() {
        let rig = Rig::new();
        let sent = Arc::new(AtomicUsize::new(0));
        let make: MakeInput = Arc::new(|| Box::new(NoInput));
        let streams =
            Streams::new(rig.clock.clone(), rig.media.clone(), Arc::new(Counting(sent.clone())), make).with_hubs(rig.hubs.clone());
        let url = "http://127.0.0.1:8889/sim/whip";
        let stream = streams.call("stream_start", &json!({"whip_url": url}), &mut devices).expect("stream_start");
        assert_eq!(stream["shared"], false, "the stream opened the encoder");
        let started = rig.start(json!({}));
        assert_eq!(started["shared_encoder"], true, "{started}");
        let id = id_of(&started);
        std::thread::sleep(ms(2500));
        rig.call("record_stop", json!({"id": id})).unwrap();
        let m = rig.manifest(&id);
        assert!(m.video.as_ref().unwrap().shared_encoder, "the manifest says a stream's encoder fed it");
        let recorded = check_files(&rig.dir("pixel", &id), &m).iter().map(|s| s.runs.len()).sum::<usize>();
        // One loop ran, and each encoded picture reached the stream once: the recording took the same units.
        let encodes = rig.media.encodes.load(Ordering::SeqCst);
        assert_eq!(rig.media.runs.load(Ordering::SeqCst), 1, "one encode loop for both consumers");
        wait_until("the stream to have sent what was encoded", || sent.load(Ordering::SeqCst) == rig.media.encodes.load(Ordering::SeqCst));
        assert_eq!(sent.load(Ordering::SeqCst), rig.media.encodes.load(Ordering::SeqCst), "every encode is one unit for the stream");
        assert!(recorded > 0 && recorded <= encodes, "the recording holds {recorded} of the {encodes} encoded pictures");
        let stopped = streams.call("stream_stop", &json!({"stream_id": stream["stream_id"]}), &mut devices).expect("stream_stop");
        assert_eq!(stopped["state"], "ended");
    }
}

// ---------------------------------------------------------------------------------------------
// The segmenter on its own.

mod segmenter {
    use super::*;
    use crate::record::segments::Segmenter;

    fn unit(data: Vec<u8>, keyframe: bool, pts_ms: u64) -> Arc<AccessUnit> {
        Arc::new(AccessUnit { data, pts: ms(pts_ms), keyframe, heartbeat: false, encode_time: Duration::ZERO })
    }

    fn feed(seg: &mut Segmenter, from_ms: u64, to_ms: u64, key_every_ms: u64) -> Vec<Value> {
        let mut out = Vec::new();
        for t in (from_ms..to_ms).step_by(100) {
            let key = (t - from_ms).is_multiple_of(key_every_ms);
            let data = if key { idr(t as u8) } else { delta(t as u8) };
            for line in seg.push(unit(data, key, t), t * 1_000_000).unwrap() {
                out.push(serde_json::to_value(line).unwrap());
            }
        }
        out
    }

    #[test]
    fn a_segment_is_cut_at_the_first_idr_after_two_gops_and_the_tail_is_sealed_at_the_end() {
        let temp = Temp::new();
        let (mut seg, size) = Segmenter::create(&temp.0, &unit(idr(0), true, 0)).unwrap();
        assert_eq!(size, (96, 160));
        let sealed = feed(&mut seg, 0, 5000, 1000);
        // IDRs at 0, 1, 2, ... s: cut at 2 s and 4 s.
        assert_eq!(
            sealed.iter().map(|l| (l["t_ns"].as_u64().unwrap(), l["end_ns"].as_u64().unwrap())).collect::<Vec<_>>(),
            [(0, 2_000_000_000), (2_000_000_000, 4_000_000_000)]
        );
        assert_eq!(sealed[0]["idr_t_ns"], json!([0, 1_000_000_000]));
        let end = seg.final_end(seg.last_t_ns().unwrap());
        assert_eq!(end, 5_000_000_000, "the last sample plus one frame gap");
        let tail = seg.seal(end).unwrap();
        assert_eq!(tail.len(), 1);
        assert_eq!((tail[0].t_ns, tail[0].end_ns, tail[0].samples), (4_000_000_000, 5_000_000_000, 10));
        assert_eq!(seg.sealed, 3);
        let lines = index(&temp.0);
        assert_eq!(lines.len(), 3);
    }

    #[test]
    fn units_before_the_first_idr_and_a_stray_keyframe_inside_a_segment() {
        let temp = Temp::new();
        let (mut seg, _) = Segmenter::create(&temp.0, &unit(idr(0), true, 0)).unwrap();
        // A delta frame with nothing to hang it on is dropped, not an error.
        assert!(seg.push(unit(delta(1), false, 0), 0).unwrap().is_empty());
        assert_eq!(seg.held(), 0);
        // An extra IDR at 300 ms (a viewer's PLI) stays inside the segment, which still cuts at 2 s.
        let mut sealed = feed(&mut seg, 0, 1000, 1000);
        sealed.extend(
            seg.push(unit(idr(9), true, 300), 300_000_000)
                .map(|l| l.into_iter().map(|l| serde_json::to_value(l).unwrap()).collect::<Vec<_>>())
                .unwrap(),
        );
        assert!(sealed.is_empty());
    }

    #[test]
    fn a_new_sps_cuts_the_segment_there_and_writes_a_new_init() {
        let temp = Temp::new();
        let (mut seg, _) = Segmenter::create(&temp.0, &unit(idr(0), true, 0)).unwrap();
        feed(&mut seg, 0, 900, 1000);
        // The encoder restarts with other parameter sets (a changed PPS) at an IDR 0.9 s in.
        let pps2: [u8; 4] = [0x68, 0xce, 0x3c, 0x81];
        let other = annexb(&[&SPS, &pps2, &[0x65, 0x88, 9, 0, 7]]);
        assert!(seg.push(unit(other, true, 900), 900_000_000).unwrap().is_empty());
        let lines = seg.seal(1_000_000_000).unwrap();
        assert_eq!(lines.len(), 2, "cut at the IDR with the new sets: {lines:?}");
        assert_eq!((lines[0].end_ns, lines[1].t_ns), (900_000_000, 900_000_000));
        assert_eq!(lines[0].init, None);
        assert_eq!(lines[1].init.as_deref(), Some("init-000001.mp4"));
        assert!(temp.0.join("video/init-000001.mp4").is_file());
    }

    #[test]
    fn a_first_unit_with_no_readable_parameter_sets_is_refused() {
        let temp = Temp::new();
        let err = Segmenter::create(&temp.0, &unit(annexb(&[&[0x65, 0x88, 0, 7]]), true, 0)).err().expect("refused");
        assert!(err.contains("no readable SPS"), "{err}");
    }
}

// ---------------------------------------------------------------------------------------------
// The real encoder on the synthetic device display (Linux, built with `openh264`).

#[cfg(all(target_os = "linux", feature = "openh264"))]
mod real_encoder {
    use sim_core::recording::track::TrackReader;
    use sim_whep_tests::display::{BLUE, FakeDisplay};

    use super::*;
    use crate::stream::{HostMedia, SystemClock};

    const FPS: u32 = 30;

    fn display() -> FakeDisplay {
        let display = FakeDisplay::start(160, 288, FPS, BLUE);
        display.set_animating(true);
        display
    }

    fn lookup(display: &FakeDisplay) -> impl FnMut(&Value, bool) -> Result<Target, String> + '_ {
        move |_, _| {
            Ok(Target {
                avd_dir: Some(display.dir().to_owned()),
                screen: Some(display.size()),
                ..target("emulator-5554", Platform::Android, DeviceState::Booted)
            })
        }
    }

    fn recorders(root: &Temp, hubs: Arc<Hubs>) -> Recorders {
        Recorders::new(root.0.join("recordings"), Arc::new(SystemClock), Arc::new(HostMedia), hubs)
    }

    /// The SPS and PPS an init segment's `avcC` carries.
    fn parameter_sets(init: &[u8]) -> (Vec<u8>, Vec<u8>) {
        let at = init.windows(4).position(|w| w == b"avcC").expect("an avcC box") + 4;
        let avcc = &init[at..];
        let sps_len = usize::from(u16::from_be_bytes([avcc[6], avcc[7]]));
        let sps = avcc[8..8 + sps_len].to_vec();
        let pps_at = 8 + sps_len + 1;
        let pps_len = usize::from(u16::from_be_bytes([avcc[pps_at], avcc[pps_at + 1]]));
        (sps, avcc[pps_at + 2..pps_at + 2 + pps_len].to_vec())
    }

    #[test]
    fn five_seconds_of_the_display_record_to_decodable_segments_within_a_frame_of_the_wall_time() {
        let (display, root) = (display(), Temp::new());
        let rec = recorders(&root, Arc::new(Hubs::new()));
        let mut find = lookup(&display);
        let origin = Instant::now();
        let started = rec.call("record_start", &json!({}), &mut find).expect("record_start");
        let id = id_of(&started);
        let frames0 = display.frames_sent();
        wait_until("5 s of frames", || display.frames_sent() - frames0 >= u64::from(FPS) * 5);
        let stop_at = Instant::now();
        let m: Manifest = serde_json::from_value(rec.call("record_stop", &json!({"id": id}), &mut find).expect("record_stop")).unwrap();
        let wall = stop_at - origin;
        let frames = display.frames_sent() - frames0;
        let dir = root.0.join("recordings/emulator-5554").join(&id);
        let segs = check_files(&dir, &m);
        let video = m.video.as_ref().unwrap();
        assert_eq!((video.width, video.height), display.size());
        assert!(segs.len() >= 3, "5 s is two sealed segments and a tail: {:?}", index(&dir));
        // Every segment decodes from its own first sample with the init's parameter sets.
        let (sps, pps) = parameter_sets(&std::fs::read(dir.join("video/init.mp4")).unwrap());
        for (n, seg) in segs.iter().enumerate() {
            let len = u32_at(&seg.mdat, 0) as usize;
            let first = annexb(&[&sps, &pps, &seg.mdat[4..4 + len]]);
            let size = sim_encode::Decoder::new().expect("decoder").decode(&first).unwrap_or_else(|e| panic!("segment {n}: {e}"));
            assert_eq!(size, display.size(), "segment {n}");
        }
        // The span is the wall time the take ran within a frame (and the start's wait for the first IDR).
        let shown = Duration::from_nanos(m.span.t1_ns);
        let frame = ms(1000 / u64::from(FPS));
        assert!(shown.abs_diff(wall) <= frame * 2 + SCHEDULING, "the take spans {shown:?} of a {wall:?} wall time");
        // Frames in the segments are the frames the display drew in that time, give or take the ends.
        let samples: usize = segs.iter().map(|s| s.runs.len()).sum();
        assert!((samples as u64).abs_diff(frames) <= 6.max(frames / 10), "{samples} samples for {frames} frames drawn");
        assert!(m.warnings.is_empty(), "{:?}", m.warnings);
    }

    #[test]
    fn a_stream_and_a_recording_on_one_device_make_one_connection_and_one_encode() {
        use sim_rtc::{InputSession, PublisherConfig, PublisherEvent, Sent};

        use crate::stream::{Connected, MakeInput, Publication, Streams, Whip};

        struct Sink(Arc<AtomicUsize>);
        struct Pub(Arc<AtomicUsize>);

        impl Publication for Pub {
            fn send(&mut self, access_unit: &[u8], _: Duration) -> sim_rtc::Result<Sent> {
                self.0.fetch_add(1, Ordering::SeqCst);
                Ok(Sent::Queued { packets: 1, keyframe: access_unit.get(4) == Some(&0x67) })
            }

            fn resource(&self) -> String {
                "http://127.0.0.1:8889/sim/whip/s".into()
            }

            fn close(self: Box<Self>) -> sim_rtc::Result<()> {
                Ok(())
            }
        }

        impl Whip for Sink {
            fn connect(
                &self,
                _: PublisherConfig,
                _: Option<InputSession>,
                _: Box<dyn FnMut(PublisherEvent) + Send>,
            ) -> sim_rtc::Result<Connected> {
                Ok(Connected { publication: Box::new(Pub(self.0.clone())), input_note: None })
            }
        }

        struct NoInput;

        impl crate::stream::DeviceInput for NoInput {
            fn call(&mut self, _: &str, _: &Value) -> Result<Value, String> {
                Ok(Value::Null)
            }
        }

        let (display, root) = (display(), Temp::new());
        let hubs = Arc::new(Hubs::new());
        let rec = recorders(&root, hubs.clone());
        let sent = Arc::new(AtomicUsize::new(0));
        let make: MakeInput = Arc::new(|| Box::new(NoInput));
        let streams = Streams::new(Arc::new(SystemClock), Arc::new(HostMedia), Arc::new(Sink(sent.clone())), make).with_hubs(hubs);
        let mut find = lookup(&display);
        let stream = streams.call("stream_start", &json!({"whip_url": "http://127.0.0.1:8889/sim/whip"}), &mut find).expect("stream_start");
        assert_eq!(stream["shared"], false);
        let started = rec.call("record_start", &json!({}), &mut find).expect("record_start");
        assert_eq!(started["shared_encoder"], true, "{started}");
        let frames0 = display.frames_sent();
        wait_until("two seconds of frames", || display.frames_sent() - frames0 >= u64::from(FPS) * 2);
        let id = id_of(&started);
        let m: Manifest = serde_json::from_value(rec.call("record_stop", &json!({"id": id}), &mut find).unwrap()).unwrap();
        assert_eq!(display.connections(), 1, "the display was read once for both consumers");
        check_files(&root.0.join("recordings/emulator-5554").join(&id), &m);
        assert!(sent.load(Ordering::SeqCst) > 0, "the stream got units too");
        streams.call("stream_stop", &json!({"stream_id": stream["stream_id"]}), &mut find).expect("stream_stop");
    }

    #[test]
    fn a_marker_is_found_by_the_track_reader_at_its_time_while_the_take_runs() {
        let (display, root) = (display(), Temp::new());
        let rec = recorders(&root, Arc::new(Hubs::new()));
        let mut find = lookup(&display);
        let id = id_of(&rec.call("record_start", &json!({}), &mut find).expect("record_start"));
        let t = rec.call("record_mark", &json!({"id": id, "label": "here"}), &mut find).expect("mark")["t_ns"].as_i64().unwrap();
        let events = root.0.join("recordings/emulator-5554").join(&id).join("events.jsonl");
        let row = TrackReader::open(&events).unwrap().row_at(t).unwrap().expect("a row at the marker");
        assert_eq!(row.parse::<sim_core::recording::events::Event>().unwrap().args["label"], "here");
        rec.call("record_stop", &json!({"id": id}), &mut find).expect("record_stop");
    }
}
