//! `recording_events` and `recording_frame` on fixture recordings: tracks written through
//! [`TrackWriter`], and H.264 segments muxed from fake access units (the decoder is injected, so
//! what is under test is which samples are asked for and what time comes back).

#![allow(clippy::unwrap_used)]

use std::cell::RefCell;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use sim_core::frame::Frame;
use sim_core::platform::Platform;
use sim_recording::fmp4::{Fmp4Muxer, Sample, TIMESCALE};
use sim_recording::fmp4_read::Init;
use sim_recording::recording::track::TrackWriter;
use sim_recording::recording::{Clock as RecordingClock, Device, LogTrack, Origin, OriginKind, State, Video, VideoState};

use super::tests::CountingMedia;
use super::*;

pub(super) struct Rig {
    pub(super) rec: Arc<Recorders>,
    pub(super) root: sim_core::scratch::Scratch,
}

impl Rig {
    pub(super) fn new() -> Rig {
        let root = sim_core::scratch::Scratch::new("simee-record-read");
        let rec = Recorders::new(
            root.join("recordings"),
            Arc::new(crate::stream::SystemClock),
            Arc::new(CountingMedia::default()),
            Arc::new(Hubs::new()),
            Arc::new(|_, _| Err("no device".into())),
        );
        Rig { rec, root }
    }

    /// A finished recording of device `pixel`: its id and directory.
    pub(super) fn make(&self) -> (String, PathBuf) {
        let clock = RecordingClock::start("CLOCK_MONOTONIC", 1_000_000_000, 1_700_000_000_000_000_000);
        let device = Device {
            id: "pixel".into(),
            name: "pixel".into(),
            platform: Some(Platform::Android),
            form_factor: None,
            sub_platform: None,
            runtime: None,
            screen: None,
            ..Default::default()
        };
        let made = self.rec.store.create(device, Origin { kind: OriginKind::Manual, reason: None, ..Default::default() }, clock).unwrap();
        let id = made.manifest.id.clone();
        self.rec.store.update("pixel", &id, |m| m.state = State::Complete).unwrap();
        (id, made.dir)
    }

    pub(super) fn call(&self, method: &str, p: Value) -> Result<Value, String> {
        self.rec.call(method, &p, &mut |_, _| Err("no device".into()))
    }

    fn events(&self, p: Value) -> Value {
        self.call("recording_events", p).unwrap()
    }
}

/// Writes `rows` (each with its `t`) as a track file.
pub(super) fn write_track(path: &Path, rows: &[Value]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut w = TrackWriter::open(path).unwrap();
    for row in rows {
        w.append(row["t"].as_i64().unwrap(), &serde_json::to_vec(row).unwrap()).unwrap();
    }
    w.flush().unwrap();
}

pub(super) fn ms(n: i64) -> i64 {
    n * 1_000_000
}

pub(super) fn event(t: i64, kind: &str, args: Value) -> Value {
    json!({"t": t, "track": "input", "type": kind, "src": "api", "args": args})
}

/// 25 events, two to a millisecond, so rows share times.
pub(super) fn events_fixture(rig: &Rig) -> (String, Vec<Value>) {
    let (id, dir) = rig.make();
    let rows: Vec<Value> = (0..25).map(|i| event(ms(i / 2), if i % 5 == 0 { "swipe" } else { "tap" }, json!({"n": i}))).collect();
    write_track(&dir.join("events.jsonl"), &rows);
    (id, rows)
}

fn rows_of(page: &Value) -> Vec<Value> {
    page["rows"].as_array().unwrap().clone()
}

#[test]
fn open_gives_a_reader_the_recordings_directory_and_manifest() {
    let rig = Rig::new();
    let (id, dir) = rig.make();
    let (opened, manifest) = rig.rec.open(&id).unwrap();
    assert_eq!((opened, manifest.id.as_str(), manifest.device.id.as_str()), (dir, id.as_str(), "pixel"));
    let err = rig.rec.open("20990101-000000").unwrap_err();
    assert!(err.contains("20990101-000000"), "{err}");
}

#[test]
fn forward_paging_returns_each_row_once_in_order() {
    let rig = Rig::new();
    let (id, all) = events_fixture(&rig);
    let (mut got, mut cursor, mut pages) = (Vec::new(), None, 0);
    loop {
        let page = rig.events(json!({"id": id, "track": "events", "limit": 7, "cursor": cursor}));
        got.extend(rows_of(&page));
        pages += 1;
        match page["next_cursor"].as_str() {
            Some(c) => cursor = Some(c.to_owned()),
            None => break,
        }
    }
    assert_eq!((got, pages), (all, 4));
}

#[test]
fn paging_back_returns_each_row_once_newest_page_first_and_each_page_oldest_first() {
    let rig = Rig::new();
    let (id, all) = events_fixture(&rig);
    let (mut pages, mut cursor) = (Vec::new(), None);
    loop {
        let page = rig.events(json!({"id": id, "track": "events", "limit": 7, "reverse": true, "cursor": cursor}));
        pages.push(rows_of(&page));
        match page["next_cursor"].as_str() {
            Some(c) => cursor = Some(c.to_owned()),
            None => break,
        }
    }
    assert_eq!(pages.iter().map(Vec::len).collect::<Vec<_>>(), [7, 7, 7, 4]);
    assert_eq!(pages[0].last(), all.last(), "the first page ends at the newest row");
    let joined: Vec<Value> = pages.into_iter().rev().flatten().collect();
    assert_eq!(joined, all);
}

#[test]
fn a_page_can_start_from_the_playhead_either_way() {
    let rig = Rig::new();
    let (id, all) = events_fixture(&rig);
    // Rows at t = 5 ms and later, then the rows before 5 ms.
    let after = rows_of(&rig.events(json!({"id": id, "track": "events", "from_ns": ms(5), "limit": 1000})));
    assert_eq!(after, all[10..]);
    let before = rows_of(&rig.events(json!({"id": id, "track": "events", "to_ns": ms(5), "reverse": true, "limit": 3})));
    assert_eq!(before, all[7..10], "the newest three before the playhead, oldest first");
    let window = rows_of(&rig.events(json!({"id": id, "track": "events", "from_ns": ms(2), "to_ns": ms(4)})));
    assert_eq!(window, all[4..8], "from is inclusive and to is exclusive");
}

#[test]
fn a_search_over_a_long_track_stops_at_the_scan_limit_and_goes_on_from_its_cursor() {
    let rig = Rig::new();
    let (id, dir) = rig.make();
    // Past one read batch (256 rows), so the limit is hit in the middle of the second.
    let (max_scan, total) = (300, 310);
    let rows: Vec<Value> = (0..total).map(|i| event(i as i64, if i == total - 1 { "needle" } else { "tap" }, json!({}))).collect();
    write_track(&dir.join("events.jsonl"), &rows);
    for reverse in [false, true] {
        let mut want = rows.clone();
        if reverse {
            want.reverse();
        }
        let (mut found, mut cursor, mut calls) = (Vec::new(), None, 0);
        loop {
            let p = json!({"id": id, "track": "events", "q": "needle", "reverse": reverse, "cursor": cursor});
            let page = rig.rec.events_scanning(&p, max_scan).unwrap();
            calls += 1;
            found.extend(rows_of(&page));
            match page["next_cursor"].as_str() {
                Some(c) => cursor = Some(c.to_owned()),
                None => break,
            }
            assert!(calls < 10, "the cursor must advance");
        }
        assert_eq!(found, [rows[total - 1].clone()], "reverse {reverse}");
        assert_eq!(calls, 2, "one call stops at the limit, the next finishes (reverse {reverse})");
    }
}

#[test]
fn a_name_in_the_index_that_climbs_out_of_the_recording_is_refused() {
    let (rig, id) = video_rig(0);
    let dir = rig.rec.store.dir("pixel", &id).unwrap();
    for init in ["../../escape.mp4", "/etc/passwd", ""] {
        std::fs::write(dir.join("video/index.jsonl"), format!("{}\n", json!({"seq": 1, "t_ns": 0, "init": init}))).unwrap();
        let err = rig.call("recording_frame", json!({"id": id, "t_ns": 0})).unwrap_err();
        assert!(err.contains("isn't a file inside the recording"), "{init}: {err}");
    }
}

#[test]
fn q_is_a_case_insensitive_substring_and_pages_over_the_matches() {
    let rig = Rig::new();
    let (id, all) = events_fixture(&rig);
    let swipes: Vec<Value> = all.iter().filter(|r| r["type"] == "swipe").cloned().collect();
    assert_eq!(swipes.len(), 5);
    let first = rig.events(json!({"id": id, "track": "events", "q": "SWIPE", "limit": 2}));
    assert_eq!(rows_of(&first), swipes[..2]);
    let second = rig.events(json!({"id": id, "track": "events", "q": "sWiPe", "limit": 2, "cursor": first["next_cursor"]}));
    assert_eq!(rows_of(&second), swipes[2..4]);
    let last = rig.events(json!({"id": id, "track": "events", "q": "swipe", "limit": 2, "cursor": second["next_cursor"]}));
    assert_eq!((rows_of(&last), last["next_cursor"].clone()), (swipes[4..].to_vec(), Value::Null));
    // It searches the arguments too, and backwards.
    let by_arg = rig.events(json!({"id": id, "track": "events", "q": "\"n\":12", "reverse": true}));
    assert_eq!(rows_of(&by_arg), [all[12].clone()]);
}

pub(super) fn logs_fixture(rig: &Rig) -> String {
    let (id, dir) = rig.make();
    let line = |t: i64, tag: &str, msg: &str| json!({"t": t, "lvl": "I", "tag": tag, "pid": 7, "msg": msg});
    write_track(&dir.join("logs/logcat.jsonl"), &[line(ms(1), "Net", "connected"), line(ms(2), "Auth", "login password=hunter2 ok")]);
    write_track(&dir.join("logs/console.jsonl"), &[line(ms(1), "emu", "boot completed")]);
    rig.rec
        .store
        .update("pixel", &id, |m| {
            m.tracks.logs = ["logcat", "console"]
                .map(|s| LogTrack {
                    source: s.into(),
                    file: format!("logs/{s}.jsonl"),
                    count: 0,
                    clock: "host".into(),
                    ..Default::default()
                })
                .to_vec();
        })
        .unwrap();
    id
}

#[test]
fn logs_filter_by_source_and_say_which_when_there_are_several() {
    let rig = Rig::new();
    let id = logs_fixture(&rig);
    let err = rig.call("recording_events", json!({"id": id, "track": "logs"})).unwrap_err();
    assert!(err.contains("logcat, console") && err.contains("`source`"), "{err}");
    let logcat = rig.events(json!({"id": id, "track": "logs", "source": "logcat"}));
    assert_eq!((rows_of(&logcat).len(), logcat["source"].clone()), (2, json!("logcat")));
    let console = rig.events(json!({"id": id, "track": "logs", "source": "console", "q": "BOOT"}));
    assert_eq!(rows_of(&console)[0]["tag"], "emu");
    let none = rig.events(json!({"id": id, "track": "logs", "source": "console", "q": "connected"}));
    assert!(rows_of(&none).is_empty(), "q looks only in the chosen source");
    assert!(
        rig.call("recording_events", json!({"id": id, "track": "logs", "source": "nope"})).unwrap_err().contains("no log source `nope`")
    );
    assert!(
        rig.call("recording_events", json!({"id": id, "track": "events", "source": "logcat"}))
            .unwrap_err()
            .contains("`logs` and `client` tracks only")
    );
}

#[test]
fn secrets_are_redacted_unless_reveal_and_q_cannot_find_them() {
    let rig = Rig::new();
    let id = logs_fixture(&rig);
    let dir = rig.dir_of(&id);
    write_track(
        &dir.join("events.jsonl"),
        &[
            event(ms(1), "type", json!({"text": "hunter2"})),
            event(ms(2), "launch", json!({"bundle_id": "com.app", "token": "tok-9"})),
            event(ms(3), "key", json!({"usage": 4})),
        ],
    );
    write_track(
        &dir.join("network/flows.jsonl"),
        &[json!({"t": ms(1), "end": ms(2), "method": "GET", "url": "https://api.test/v1?api_key=KEY123&page=2", "status": 200,
            "headers": {"Authorization": "Bearer sekrit", "Accept": "text/html"}})],
    );
    let secrets = ["hunter2", "tok-9", "KEY123", "sekrit"];
    for (track, source) in [("events", None), ("logs", Some("logcat")), ("network", None)] {
        let page = rig.events(json!({"id": id, "track": track, "source": source}));
        let text = page.to_string();
        assert!(secrets.iter().all(|s| !text.contains(s)), "{track}: {text}");
        assert_eq!(page["redacted"], true);
        let revealed = rig.events(json!({"id": id, "track": track, "source": source, "reveal": true}));
        assert!(secrets.iter().any(|s| revealed.to_string().contains(s)), "{track} revealed: {revealed}");
        assert_eq!(revealed["redacted"], false);
    }
    // What stays: names, times, the harmless.
    let flow = &rows_of(&rig.events(json!({"id": id, "track": "network"})))[0];
    assert_eq!(
        (flow["headers"]["Accept"].clone(), flow["url"].as_str().unwrap()),
        (json!("text/html"), "https://api.test/v1?api_key=[redacted]&page=2")
    );
    // q searches the row as returned: the secret isn't there to find, unless revealed.
    for (track, source, secret) in [("events", None, "hunter2"), ("logs", Some("logcat"), "hunter2"), ("network", None, "KEY123")] {
        let found =
            |reveal: bool| rows_of(&rig.events(json!({"id": id, "track": track, "source": source, "q": secret, "reveal": reveal}))).len();
        assert_eq!((found(false), found(true)), (0, 1), "{track}: {secret}");
    }
}

#[test]
fn bad_calls_say_what_is_wrong() {
    let rig = Rig::new();
    let (id, _) = events_fixture(&rig);
    let err = |p: Value| rig.call("recording_events", p).unwrap_err();
    assert!(err(json!({"id": id})).contains("track"));
    assert!(err(json!({"id": id, "track": "video"})).contains("events, logs, network, perf, signposts or client"));
    assert!(err(json!({"id": id, "track": "events", "limit": 0})).contains("at least 1"));
    assert!(err(json!({"id": id, "track": "events", "cursor": "x"})).contains("<t_ns>:<line>"));
    assert!(err(json!({"id": id, "track": "network"})).contains("no network track"));
    assert!(err(json!({"id": id, "track": "logs"})).contains("no logs track"));
    assert!(err(json!({"id": id, "track": "signposts"})).contains("`signposts {action: stop}` while it records"));
    assert!(err(json!({"id": id, "track": "signposts", "source": "x"})).contains("`logs` and `client` tracks only"));
    assert!(err(json!({"id": "rec-20260101T000000-abcd", "track": "events"})).contains("no recording"));
    assert!(err(json!({"id": "../x", "track": "events"})).contains("isn't a recording id"));
    // A limit over the most is the most, not an error.
    assert!(rig.call("recording_events", json!({"id": id, "track": "events", "limit": 100000})).is_ok());
}

#[test]
fn a_torn_last_line_is_skipped_and_a_missing_events_file_is_empty() {
    let rig = Rig::new();
    let (id, dir) = rig.make();
    assert!(rows_of(&rig.events(json!({"id": id, "track": "events"}))).is_empty());
    write_track(&dir.join("events.jsonl"), &[event(ms(1), "tap", json!({}))]);
    let mut text = std::fs::read(dir.join("events.jsonl")).unwrap();
    text.extend_from_slice(b"{\"t\":2000000,\"type\":\"ta");
    std::fs::write(dir.join("events.jsonl"), text).unwrap();
    assert_eq!(rows_of(&rig.events(json!({"id": id, "track": "events"}))).len(), 1);
}

impl Rig {
    pub(super) fn dir_of(&self, id: &str) -> PathBuf {
        self.rec.store.dir("pixel", id).unwrap()
    }
}

// ---------------------------------------------------------------------------------------------
// recording_frame

const SPS: [u8; 8] = [0x67, 0x42, 0xc0, 0x1e, 0xda, 0x18, 0x56, 0x80];
const PPS: [u8; 4] = [0x68, 0xce, 0x3c, 0x80];

fn annexb(nals: &[&[u8]]) -> Vec<u8> {
    nals.iter().flat_map(|n| [&[0, 0, 0, 1][..], n].concat()).collect()
}

/// Sample `i` of the fixture video: 10 fps, an IDR every 10 samples, two GOPs to a segment, six
/// segments' worth cut to three; `i` is in the picture.
pub(super) const FRAMES: u64 = 60;
pub(super) const FRAME_NS: u64 = 100_000_000;
pub(super) const OFFSET_NS: u64 = 500_000_000;

fn access_unit(i: u64) -> Vec<u8> {
    if i.is_multiple_of(10) { annexb(&[&SPS, &PPS, &[0x65, 0x88, i as u8, 0, 7]]) } else { annexb(&[&[0x41, 0x9a, i as u8, 0x80]]) }
}

fn time_of(i: u64) -> u64 {
    OFFSET_NS + i * FRAME_NS
}

/// Writes `video/` for the fixture: the samples at `time_of(i)` on the recording clock, `tfdt`
/// counting from `base_ns` earlier (a ring save's epoch).
pub(super) fn video_fixture(rig: &Rig, base_ns: u64) -> String {
    let (id, dir) = rig.make();
    let video = dir.join("video");
    std::fs::create_dir_all(&video).unwrap();
    let mut mux = Fmp4Muxer::new(96, 160, TIMESCALE);
    std::fs::write(video.join("init.mp4"), mux.init(&SPS, &PPS).unwrap()).unwrap();
    let mut index = String::new();
    for seq in 0..3u64 {
        let range = seq * 20..seq * 20 + 20;
        let aus: Vec<Vec<u8>> = range.clone().map(access_unit).collect();
        let samples: Vec<Sample<'_>> = range
            .clone()
            .zip(&aus)
            .map(|(i, au)| Sample { annexb: au, pts_ns: time_of(i) + base_ns, keyframe: i.is_multiple_of(10) })
            .collect();
        let made = mux.segment(&samples, seq as u32 + 1).unwrap();
        std::fs::write(video.join(format!("seg-{seq:06}.m4s")), &made.media).unwrap();
        let end = time_of(range.end);
        let idrs: Vec<u64> = range.clone().filter(|i| i.is_multiple_of(10)).map(time_of).collect();
        index += &format!(
            "{}\n",
            json!({"seq": seq, "t_ns": time_of(range.start), "end_ns": end, "bytes": made.media.len(), "idr_t_ns": idrs, "samples": 20})
        );
    }
    std::fs::write(video.join("index.jsonl"), index).unwrap();
    rig.rec
        .store
        .update("pixel", &id, |m| {
            m.video = Some(Video {
                state: VideoState::Segments,
                codec: "h264".into(),
                width: 96,
                height: 160,
                offset_ns: OFFSET_NS,
                tfdt_base_ns: base_ns,
                ..Default::default()
            });
        })
        .unwrap();
    id
}

thread_local! {
    /// The sizes of the GOPs the fake decoder was asked for, on this thread.
    static ASKED: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
}

/// The sample number in an access unit's last slice.
pub(super) fn tag(au: &[u8]) -> u8 {
    let at = au.windows(4).rposition(|w| w == [0, 0, 0, 1]).unwrap();
    au[at + 4 + 2]
}

/// Decodes to an 8x4 frame whose red is the sample's number and whose green is how many access
/// units this call was given.
pub(super) fn fake_decode(_: &Init, aus: &[Vec<u8>], keep: usize) -> Result<Vec<Frame>, String> {
    ASKED.with(|a| a.borrow_mut().push(aus.len()));
    Ok(aus[aus.len() - keep..]
        .iter()
        .map(|au| Frame { width: 8, height: 4, rgba: [tag(au), aus.len() as u8, 0, 255].repeat(32) })
        .collect())
}

struct Shown {
    sample: u8,
    gop_len: u8,
    t_ns: u64,
    asked: Vec<usize>,
}

fn frame_at(rig: &Rig, id: &str, t_ns: u64) -> Shown {
    ASKED.with(|a| a.borrow_mut().clear());
    let path = rig.root.join("frame.png");
    let out = rig.call("recording_frame", json!({"id": id, "t_ns": t_ns, "path": path.to_str()})).unwrap();
    let frame = sim_core::frame::decode_png(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!((out["requested_t_ns"].as_u64(), out["source"].as_str()), (Some(t_ns), Some("segments")));
    Shown { sample: frame.rgba[0], gop_len: frame.rgba[1], t_ns: out["t_ns"].as_u64().unwrap(), asked: ASKED.with(|a| a.borrow().clone()) }
}

fn video_rig(base_ns: u64) -> (Rig, String) {
    let rig = Rig::new();
    *rig.rec.decode.lock().unwrap() = fake_decode;
    let id = video_fixture(&rig, base_ns);
    (rig, id)
}

#[test]
fn a_time_at_an_idr_shows_that_idr() {
    for base in [0, 400_000_000] {
        let (rig, id) = video_rig(base);
        let shown = frame_at(&rig, &id, time_of(10));
        assert_eq!((shown.sample, shown.t_ns, shown.asked), (10, time_of(10), vec![1]), "base {base}");
        // The first sample of a later segment, and its cut: sample 20 is segment 1's first.
        let shown = frame_at(&rig, &id, time_of(20));
        assert_eq!((shown.sample, shown.t_ns, shown.asked), (20, time_of(20), vec![1]), "base {base}");
    }
}

#[test]
fn a_time_mid_gop_decodes_from_the_idr_to_the_frame_at_or_before_it() {
    for base in [0, 400_000_000] {
        let (rig, id) = video_rig(base);
        let shown = frame_at(&rig, &id, time_of(14) + 37_000_000);
        assert_eq!((shown.sample, shown.t_ns, shown.asked, shown.gop_len), (14, time_of(14), vec![5], 5), "base {base}");
        // The last sample of a segment: the GOP is the one before the segment's end.
        let shown = frame_at(&rig, &id, time_of(39) + 1);
        assert_eq!((shown.sample, shown.asked), (39, vec![10]), "base {base}");
    }
}

/// A rebuilt manifest says 0 for what to take off a ring save's times, whatever it was.
#[test]
fn a_ring_save_whose_manifest_was_rebuilt_shows_the_frame_of_the_time() {
    let (rig, id) = video_rig(400_000_000_000);
    rig.rec.store.update("pixel", &id, |m| m.video.as_mut().unwrap().tfdt_base_ns = 0).unwrap();
    for i in [0, 14, 20, 39] {
        let shown = frame_at(&rig, &id, time_of(i));
        assert_eq!((u64::from(shown.sample), shown.t_ns), (i, time_of(i)));
    }
}

#[test]
fn a_time_before_the_first_frame_shows_the_first_and_after_the_last_shows_the_last() {
    let (rig, id) = video_rig(0);
    let first = frame_at(&rig, &id, 0);
    assert_eq!((first.sample, first.t_ns), (0, time_of(0)));
    let just_before = frame_at(&rig, &id, time_of(0) - 1);
    assert_eq!((just_before.sample, just_before.t_ns), (0, time_of(0)));
    let last = frame_at(&rig, &id, time_of(FRAMES) * 100);
    assert_eq!((last.sample, last.t_ns, last.asked), (59, time_of(59), vec![10]));
}

#[test]
fn stepping_through_a_gop_decodes_it_once() {
    let (rig, id) = video_rig(0);
    let a = frame_at(&rig, &id, time_of(14));
    assert_eq!(a.asked, vec![5]);
    for back in [13, 12, 10] {
        let shown = frame_at(&rig, &id, time_of(back));
        assert_eq!((shown.sample, shown.asked), (back as u8, vec![]), "sample {back} was decoded on the way to 14");
    }
    // Forward past what was kept decodes again, from the IDR.
    assert_eq!(frame_at(&rig, &id, time_of(15)).asked, vec![6]);
}

#[test]
fn the_frame_can_be_shrunk_like_a_screenshot() {
    let (rig, id) = video_rig(0);
    let out = rig.call("recording_frame", json!({"id": id, "t_ns": time_of(3), "max_size": 4, "format": "jpeg"})).unwrap();
    assert_eq!((out["image_width"].as_u64(), out["image_height"].as_u64(), out["format"].as_str()), (Some(4), Some(2), Some("jpeg")));
    assert!(out["jpeg"].as_str().is_some_and(|s| !s.is_empty()));
}

#[test]
fn a_decoder_this_host_lacks_answers_unsupported() {
    let rig = Rig::new();
    *rig.rec.decode.lock().unwrap() = |init, aus, keep| {
        super::frame::decode_with_ffmpeg(&sim_core::ffmpeg::Status::Missing { why: "ffmpeg isn't installed".into() }, init, aus, keep)
    };
    let id = video_fixture(&rig, 0);
    let err = rig.call("recording_frame", json!({"id": id, "t_ns": 0})).unwrap_err();
    assert!(err.starts_with("unsupported: ") && err.contains("install ffmpeg"), "{err}");
}

#[test]
fn bad_frame_calls_say_what_is_wrong() {
    let (rig, id) = video_rig(0);
    assert!(rig.call("recording_frame", json!({"id": id})).unwrap_err().contains("t_ns"));
    assert!(rig.call("recording_frame", json!({"id": id, "t_ns": -1})).unwrap_err().contains("whole number"));
    let (bare, _) = rig.make();
    assert!(rig.call("recording_frame", json!({"id": bare, "t_ns": 0})).unwrap_err().contains("no video"));
}

// ---------------------------------------------------------------------------------------------
// The same recording from its segments and from its WebM, on a real encoder and a real decoder.

#[cfg(all(target_os = "linux", feature = "openh264"))]
mod real {
    use std::io::Write as _;
    use std::process::{Command, Stdio};
    use std::time::Duration;

    use sim_encode::stream::AccessUnit;
    use sim_encode::{Encoder, EncoderConfig, OpenH264Encoder, Picture, PixelOrder};

    use super::*;
    use crate::segments::Segmenter;

    const W: u32 = 128;
    const H: u32 = 96;
    /// Frames of the clip, ten to a second: frame `n` is a flat gray of `n * 8`, its own counter.
    const N: u32 = 30;
    const INTERVAL_NS: u64 = 100_000_000;

    /// The host's ffmpeg with the VP9 and Opus encoders. Without one the test prints SKIP and
    /// passes, unless `SIMEE_REQUIRE_FFMPEG` is set (CI's `linux` job installs ffmpeg and sets it).
    fn ffmpeg_or_skip() -> Option<sim_core::ffmpeg::Report> {
        match sim_core::ffmpeg::status().require() {
            Ok(report) => Some(report.clone()),
            Err(why) => {
                assert!(std::env::var_os("SIMEE_REQUIRE_FFMPEG").is_none(), "SIMEE_REQUIRE_FFMPEG is set but ffmpeg isn't usable: {why}");
                eprintln!("SKIP: no ffmpeg with libvpx on this host: {why}");
                None
            }
        }
    }

    fn gray(n: u32) -> Vec<u8> {
        [(n * 8) as u8, (n * 8) as u8, (n * 8) as u8, 255].repeat((W * H) as usize)
    }

    /// The counter a decoded picture shows, from its center pixel.
    fn counter(png: &Path) -> u32 {
        let f = sim_core::frame::decode_png(&std::fs::read(png).unwrap()).unwrap();
        let at = ((H / 2 * W + W / 2) * 4) as usize;
        (u32::from(f.rgba[at]) + 4) / 8
    }

    /// A recording of the clip as H.264 segments and as `video.webm`, `offset` after the origin.
    fn clip(rig: &Rig, ffmpeg: &Path) -> (String, PathBuf) {
        let (id, dir) = rig.make();
        let config = EncoderConfig {
            fps: 10,
            max_size: None,
            bitrate_bps: 8_000_000,
            keyframe_interval: Duration::from_secs(60),
            ..EncoderConfig::default()
        };
        let mut encoder = OpenH264Encoder::new(config).unwrap();
        let mut segmenter = None;
        let mut last = 0;
        for n in 0..N {
            let picture = Picture::new(W, H, PixelOrder::Rgba, gray(n));
            let pts = Duration::from_nanos(u64::from(n) * INTERVAL_NS);
            for unit in encoder.encode(&picture, pts, n.is_multiple_of(10)).unwrap() {
                let t = OFFSET_NS + unit.pts.as_nanos() as u64;
                let unit: Arc<AccessUnit> = Arc::new(unit);
                let segmenter = match &mut segmenter {
                    Some(s) => s,
                    None => &mut segmenter.insert(Segmenter::create(&dir, &unit).unwrap().0),
                };
                segmenter.push(unit, t).unwrap();
                last = t;
            }
        }
        let mut segmenter: Segmenter = segmenter.unwrap();
        let end = segmenter.final_end(last);
        segmenter.seal(end).unwrap();
        // The WebM of the same pictures, its first at presentation time 0 (the manifest's offset).
        let mut child = Command::new(ffmpeg)
            .args(["-v", "error", "-y", "-f", "rawvideo", "-pix_fmt", "rgba", "-s", &format!("{W}x{H}"), "-r", "10", "-i", "pipe:0"])
            .args(["-c:v", "libvpx-vp9", "-g", "10", "-crf", "12", "-b:v", "0", "-pix_fmt", "yuv420p"])
            .arg(dir.join("video.webm"))
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        for n in 0..N {
            stdin.write_all(&gray(n)).unwrap();
        }
        drop(stdin);
        assert!(child.wait().unwrap().success());
        rig.rec
            .store
            .update("pixel", &id, |m| {
                m.video = Some(Video {
                    state: VideoState::Webm,
                    codec: "vp9".into(),
                    file: Some("video.webm".into()),
                    width: W,
                    height: H,
                    offset_ns: OFFSET_NS,
                    ..Default::default()
                });
            })
            .unwrap();
        (id, dir)
    }

    fn shot(rig: &Rig, id: &str, t_ns: u64) -> (u32, u64, String) {
        let path = rig.root.join(format!("real-{t_ns}.png"));
        let out = rig.call("recording_frame", json!({"id": id, "t_ns": t_ns, "path": path.to_str()})).unwrap();
        (counter(&path), out["t_ns"].as_u64().unwrap(), out["source"].as_str().unwrap().to_owned())
    }

    #[test]
    fn segments_and_webm_show_the_same_frame_within_one_frame_interval() {
        let Some(report) = ffmpeg_or_skip() else { return };
        let rig = Rig::new();
        let (id, dir) = clip(&rig, &report.path);
        let times = [
            ("an exact IDR", time_of(10)),
            ("mid-GOP", time_of(14) + 37_000_000),
            ("the last frame of a GOP", time_of(19) + 99_000_000),
            ("before the first frame", 0),
            ("after the last frame", time_of(N as u64) + 60_000_000_000),
        ];
        let mut from_segments = Vec::new();
        for (what, t) in times {
            from_segments.push((what, t, shot(&rig, &id, t)));
        }
        // The transcode replaces the segments: take them away and ask again.
        std::fs::rename(dir.join("video"), rig.root.join("video-moved")).unwrap();
        for (what, t, (n_seg, t_seg, source)) in from_segments {
            assert_eq!(source, "segments", "{what}");
            let (n_web, t_web, source) = shot(&rig, &id, t);
            assert_eq!(source, "webm", "{what}");
            assert!(t_seg.abs_diff(t_web) < INTERVAL_NS, "{what}: segments show t={t_seg}, the WebM t={t_web}");
            assert!(n_seg.abs_diff(n_web) <= 1, "{what}: segments show frame {n_seg}, the WebM {n_web}");
            // The frame shown is the one at or before the time asked, within one interval of it.
            let first = time_of(0);
            let want = t.clamp(first, time_of(N as u64 - 1));
            for (name, shown, n) in [("segments", t_seg, n_seg), ("webm", t_web, n_web)] {
                assert!(shown <= want.max(first) && want - shown < INTERVAL_NS, "{what}: {name} shows t={shown} for {t}");
                assert!(
                    u64::from(n) * INTERVAL_NS + OFFSET_NS <= shown + INTERVAL_NS / 2
                        && shown <= u64::from(n) * INTERVAL_NS + OFFSET_NS + INTERVAL_NS / 2,
                    "{what}: {name}'s picture is frame {n} but its time is {shown}"
                );
            }
        }
    }

    /// A time just before a frame's must show the frame before it, not one the decode window reaches.
    #[test]
    fn the_webm_never_shows_a_frame_after_the_time() {
        let Some(report) = ffmpeg_or_skip() else { return };
        let rig = Rig::new();
        let (id, dir) = clip(&rig, &report.path);
        std::fs::rename(dir.join("video"), rig.root.join("video-moved")).unwrap();
        for n in [3u64, 14, 15] {
            let asked = time_of(n) - 1_500_000;
            let (picture, shown, source) = shot(&rig, &id, asked);
            assert_eq!(source, "webm");
            assert!(shown <= asked, "frame {n}: t={shown} is after the time asked, {asked}");
            assert_eq!(u64::from(picture), n - 1, "a millisecond and a half before frame {n} shows the one before");
        }
    }

    /// Where there is no in-process decoder (macOS, a build without openh264) the host's ffmpeg decodes the GOP.
    #[test]
    fn ffmpeg_decodes_the_segments_too() {
        let Some(report) = ffmpeg_or_skip() else { return };
        let rig = Rig::new();
        let (id, _) = clip(&rig, &report.path);
        *rig.rec.decode.lock().unwrap() =
            |init, aus, keep| super::super::frame::decode_with_ffmpeg(&sim_core::ffmpeg::status(), init, aus, keep);
        // A GOP of five, the last two kept: stepping back to 13 then needs no second decode.
        let (n, t, source) = shot(&rig, &id, time_of(14) + 5);
        assert_eq!((n, t, source.as_str()), (14, time_of(14), "segments"));
        assert_eq!(shot(&rig, &id, time_of(13)).0, 13);
    }
}

#[test]
fn an_sms_body_leaves_recording_events_redacted_unless_revealed() {
    let rig = Rig::new();
    let (id, dir) = rig.make();
    write_track(&dir.join("events.jsonl"), &[event(ms(1), "sms", json!({"from": "+15550100", "text": "otp-482913"}))]);
    let page = rig.call("recording_events", json!({"id": id, "track": "events"})).unwrap().to_string();
    assert!(!page.contains("otp-482913") && page.contains("+15550100"), "{page}");
    let raw = rig.call("recording_events", json!({"id": id, "track": "events", "reveal": true})).unwrap().to_string();
    assert!(raw.contains("otp-482913"), "{raw}");
}
