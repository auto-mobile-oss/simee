//! simee's readers over the committed recordings in `testdata/recordings/v1/` (#6294, #6295), which
//! `examples/make_corpus.rs` makes: the manifest, the frames, the sound, every track with and without its index,
//! the timeline's lanes, and the store. The tests that name [`NAMES`] are about the fold recordings; [`all`] is the
//! whole corpus. No ffmpeg: the example checks the pictures themselves when it makes them.

#![allow(clippy::unwrap_used)]

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;
use sim_core::duo;
use sim_core::fold::pixel_fold;
use simee_recording::recording::client::{self, ClientRow};
use simee_recording::recording::device_state::{DeviceStates, Display, Posture, Row, Screen};
use simee_recording::recording::events::{Event, Flow, LogLine, Sample};
use simee_recording::recording::track::{TrackReader, index_path, rebuild_index};
use simee_recording::recording::{Manifest, RecordingStore, State, VideoState, audio, perfetto_export, touch};
use simee_recording::timeline::lanes::{Data, PERF_METRICS};
use simee_recording::{fmp4_read, playback, webm};

const NAMES: [&str; 3] = ["fold-duo", "fold-duo-segments", "fold-pixel"];
const FRAMES: usize = 194;
/// The small ones, each a state or a form of docs/recording-format.md, and their frames.
const SMALL: [(&str, usize); 10] = [
    ("segments", 78),
    ("segments-init-change", 78),
    ("transcoding", 78),
    ("webm", 78),
    ("failed", 78),
    // The last segment has no whole line in the index.
    ("partial", 60),
    ("ring-save", 78),
    ("audio-pcm", 78),
    ("both-video-forms", 78),
    ("unknown-fields", 78),
];

/// Every recording of the corpus and how many frames it has.
fn all() -> impl Iterator<Item = (&'static str, usize)> {
    NAMES.map(|n| (n, FRAMES)).into_iter().chain(SMALL)
}

/// No recording is left out of the tests.
#[test]
fn the_corpus_is_what_the_tests_name() {
    let mut there: Vec<String> = fs::read_dir(dir("")).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    let mut named: Vec<String> = all().map(|(n, _)| n.to_owned()).collect();
    there.sort();
    named.sort();
    assert_eq!(there, named);
}

fn dir(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/recordings/v1").join(name)
}

fn manifest(name: &str) -> (Manifest, Value) {
    let bytes = fs::read(dir(name).join("manifest.json")).unwrap();
    (Manifest::parse(&bytes).unwrap(), serde_json::from_slice(&bytes).unwrap())
}

fn lines(path: &Path) -> Vec<Value> {
    let mut r = TrackReader::open(path).unwrap();
    let page = r.range(0, i64::MAX, usize::MAX, None).unwrap();
    // Only the last line can be cut short, by a recorder that died.
    let last = page.rows.len().saturating_sub(1);
    let read = page.rows.iter().enumerate().filter_map(|(i, r)| match r.parse() {
        Ok(v) => Some(v),
        Err(_) if i == last && path.starts_with(dir("partial")) => None,
        Err(e) => panic!("{}: line {i}: {e}", path.display()),
    });
    read.collect()
}

/// Every file of a recording, by its path in it.
fn files(at: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for e in fs::read_dir(at).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() { out.extend(files(&p)) } else { out.push(p) }
    }
    out.sort();
    out
}

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("simee-corpus-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    dir
}

fn copy(from: &Path, to: &Path) {
    for file in files(from) {
        let new = to.join(file.strip_prefix(from).unwrap());
        fs::create_dir_all(new.parent().unwrap()).unwrap();
        fs::write(&new, fs::read(&file).unwrap()).unwrap();
    }
}

/// Every field `old` has, `new` has with the same value.
fn keeps(old: &Value, new: &Value, at: &str) {
    match (old, new) {
        (Value::Object(o), Value::Object(n)) => {
            for (k, v) in o {
                keeps(v, n.get(k).unwrap_or_else(|| panic!("{at}/{k} is lost")), &format!("{at}/{k}"));
            }
        }
        (Value::Array(o), Value::Array(n)) => {
            assert_eq!(o.len(), n.len(), "{at}");
            for (i, (o, n)) in o.iter().zip(n).enumerate() {
                keeps(o, n, &format!("{at}/{i}"));
            }
        }
        _ => assert_eq!(old, new, "{at}"),
    }
}

#[test]
fn the_manifest_reads_and_a_rewrite_keeps_every_field() {
    for (name, _) in all() {
        let (m, raw) = manifest(name);
        let state = if name == "partial" { State::Partial } else { State::Complete };
        assert_eq!((m.state, m.schema_version), (state, 1), "{name}");
        assert!(!m.warnings.iter().any(|w| w.starts_with("unreadable:")), "{name}: {:?}", m.warnings);
        keeps(&raw, &serde_json::from_slice(&m.to_bytes().unwrap()).unwrap(), name);
        assert_eq!(raw["synthetic"], true, "{name}");
    }
    let (m, raw) = manifest("unknown-fields");
    assert_eq!((m.extra["future"].clone(), m.video.unwrap().extra["future"].clone()), (raw["future"].clone(), "kept".into()));
}

#[test]
fn every_frame_is_indexed_at_its_time_and_the_webm_passes_the_transcodes_check() {
    for (name, frames) in all() {
        let (m, _) = manifest(name);
        let video = m.video.as_ref().unwrap();
        let index = playback::read_index(&dir(name), video).unwrap();
        assert_eq!(index.len(), frames, "{name}");
        // A take's first frame comes a little after its start.
        let first = if name == "ring-save" { 0 } else { 1 };
        // A WebM rounds to a millisecond, a segment down to a tick of 90 kHz; here a ring's own time was between two.
        let off = if dir(name).join("video").is_dir() { 22_223 } else { 511_112 };
        for (n, t) in (0u64..).zip(index.times()) {
            assert!(t.abs_diff((n + first) * 1_000_000_000 / 30) <= off, "{name}: frame {n} at {t}");
        }
        assert_eq!(video.state == VideoState::Webm, video.file.is_some(), "{name}");
        if video.state == VideoState::Webm {
            let file = fs::File::open(dir(name).join(video.file.as_ref().unwrap())).unwrap();
            let info = webm::parse(file).unwrap();
            let track = info.video.as_ref().unwrap();
            assert_eq!((track.width, track.height), (video.width, video.height), "{name}");
            assert_eq!(info.audio.is_some(), m.audio.is_some(), "{name}");
            let expect = webm::Expect { span_ns: m.span.t1_ns, offset_ns: video.offset_ns, frame_interval_ns: 33_333_333 };
            webm::check(&info, expect).unwrap();
        }
    }
}

/// A recording is found in any state its transcode can leave it in, and what is left over is the queue's to see.
#[test]
fn a_recording_at_rest_says_which_video_it_has() {
    let forms = |name: &str| (dir(name).join("video/index.jsonl").is_file(), dir(name).join("video.webm").is_file());
    let state = |name: &str| manifest(name).0.video.unwrap().state;
    for name in ["segments", "segments-init-change", "partial", "ring-save", "audio-pcm"] {
        assert_eq!((state(name), forms(name)), (VideoState::Segments, (true, false)), "{name}");
    }
    assert_eq!((state("transcoding"), forms("transcoding")), (VideoState::Transcoding, (true, false)));
    assert!(dir("transcoding").join("video.webm.part").is_file() && dir("transcoding").join("video.tmp").is_dir());
    assert_eq!((state("failed"), forms("failed")), (VideoState::Failed, (true, false)));
    assert!(manifest("failed").0.warnings[0].starts_with("transcode_failed:"));
    assert_eq!((state("webm"), forms("webm")), (VideoState::Webm, (false, true)));
    assert_eq!((state("both-video-forms"), forms("both-video-forms")), (VideoState::Webm, (true, true)));
    // Both forms have the same frames, to the millisecond.
    let (m, _) = manifest("both-video-forms");
    let video = m.video.unwrap();
    let segments = playback::read_index(&dir("both-video-forms"), &video).unwrap();
    let blocks = webm::video_frames(fs::File::open(dir("both-video-forms").join("video.webm")).unwrap()).unwrap();
    let from_webm = playback::webm_index(&blocks, video.offset_ns);
    assert_eq!(segments.len(), from_webm.len());
    assert!(segments.times().iter().zip(from_webm.times()).all(|(a, b)| a.abs_diff(*b) <= 600_000));
}

/// `tfdt_base_ns` takes a saved clip's own times to its start, and the index says the same ones.
#[test]
fn a_ring_saves_segments_keep_the_rings_time() {
    let (m, _) = manifest("ring-save");
    let video = m.video.as_ref().unwrap();
    assert!(video.tfdt_base_ns > 372_000_000_000 && video.offset_ns == 0);
    let index = fs::read_to_string(dir("ring-save").join("video/index.jsonl")).unwrap();
    let first: Value = serde_json::from_str(index.lines().next().unwrap()).unwrap();
    let times = playback::read_index(&dir("ring-save"), video).unwrap();
    assert_eq!((first["t_ns"].as_u64(), times.times()[0]), (Some(0), 0));
    let second: Value = serde_json::from_str(index.lines().nth(1).unwrap()).unwrap();
    assert!(times.times().contains(&second["t_ns"].as_u64().unwrap()), "a segment starts at a frame's time");
}

#[test]
fn a_turned_picture_has_an_init_segment_of_its_own() {
    let video = dir("segments-init-change").join("video");
    let index = fs::read_to_string(video.join("index.jsonl")).unwrap();
    let index: Vec<Value> = index.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    let named: Vec<_> = index.iter().map(|l| l["init"].as_str()).collect();
    assert_eq!(named, [None, Some("init-000001.mp4")]);
    let size = |name: &str| {
        let init = fmp4_read::read_init(&fs::read(video.join(name)).unwrap()).unwrap();
        (init.width, init.height)
    };
    assert_eq!((size("init.mp4"), size("init-000001.mp4")), ((108, 192), (192, 108)));
}

/// Sound as PCM: cut on the clock's two seconds, a gap where nothing came, and a line's own rate.
#[test]
fn the_pcm_is_laid_out_by_its_index() {
    let dir = dir("audio-pcm");
    let (m, _) = manifest("audio-pcm");
    let lines = audio::read_index(&dir).unwrap();
    let said: Vec<_> = lines.iter().map(|l| (l.t_ns / 1_000_000, l.samples, l.rate)).collect();
    assert_eq!(said, [(500, 12_000, 8_000), (2_000, 1_600, 8_000), (2_300, 4_800, 16_000)]);
    assert_eq!(audio::gaps(&lines), [(2_200_000_000, 2_300_000_000)]);
    let sound = m.audio.unwrap();
    assert_eq!((sound.state, sound.sample_rate, audio::output_rate(&lines)), (VideoState::Segments, Some(8_000), 8_000));
    let mut pcm = Vec::new();
    let done = audio::assemble(&dir, &lines, 8_000, 0, m.span.t1_ns, &mut pcm).unwrap();
    assert!(done.missing.is_empty());
    let frame = |ms: usize| pcm[ms * 8 * audio::FRAME_BYTES..][..2] != [0, 0];
    assert_eq!([100, 499, 501, 2_199, 2_250, 2_350].map(frame), [false, false, true, true, false, true]);
}

/// Every line of a track is its type, whatever else is in it, and `count` counts them.
#[test]
fn every_whole_line_reads_as_its_type() {
    fn read<T: serde::de::DeserializeOwned>(name: &str, file: &str) -> u64 {
        lines(&dir(name).join(file)).into_iter().map(|v| serde_json::from_value::<T>(v).unwrap()).collect::<Vec<_>>().len() as u64
    }
    for (name, _) in all() {
        let (m, _) = manifest(name);
        let t = &m.tracks;
        // A recorder that died never counted.
        let counted = |n: u64| if name == "partial" { 0 } else { n };
        let events = t.events.as_ref().unwrap();
        assert_eq!(counted(read::<Event>(name, &events.file)), events.count, "{name}");
        assert_eq!(counted(read::<LogLine>(name, &t.logs[0].file)), t.logs[0].count, "{name}");
        let network = t.network.as_ref().unwrap();
        assert_eq!(counted(read::<Flow>(name, &network.file)), network.count, "{name}");
        if let Some(perf) = &t.perf {
            assert!(read::<Sample>(name, &perf.file) > 0, "{name}");
        }
    }
    let clients = manifest("webm").0.tracks.client;
    let read: Vec<_> = clients.iter().map(|t| (t.name.as_str(), read::<ClientRow>("webm", &t.file) == t.count)).collect();
    assert_eq!(read, [("agent", true), ("steps", true)]);
    let events = lines(&dir("unknown-fields").join("events.jsonl"));
    assert!(events.iter().all(|e| e.get("future").is_some()) && events.iter().any(|e| e["track"] == "weather"));
    let heart = &manifest("unknown-fields").0.tracks.extra["heart"];
    assert_eq!(lines(&dir("unknown-fields").join(heart["file"].as_str().unwrap())).len(), 2);
}

/// What a program that drove the phone added: every kind of row, joined as a reader draws them, and nothing of the
/// value it marked secret.
#[test]
fn the_clients_tracks_join_and_hold_no_marked_secret() {
    let (m, _) = manifest("webm");
    let mut kinds = std::collections::BTreeSet::new();
    let mut spans = Vec::new();
    for track in &m.tracks.client {
        let rows: Vec<ClientRow> = lines(&dir("webm").join(&track.file)).into_iter().map(|v| serde_json::from_value(v).unwrap()).collect();
        assert_eq!(rows.iter().map(|r| r.redacted.len() as u64).sum::<u64>(), track.redacted_fields, "{}", track.name);
        assert!(rows.iter().any(|r| r.at.is_some()), "{}: one was written at another time than its own", track.name);
        kinds.extend(rows.iter().map(|r| r.kind.clone()));
        let text = fs::read_to_string(dir("webm").join(&track.file)).unwrap();
        assert!(!text.contains("open-sesame"), "{text}");
        let ms = |t: i64| t / 1_000_000;
        let joined = client::join(rows, m.span.t1_ns as i64);
        spans.extend(joined.into_iter().filter_map(|j| Some((j.row.title?, ms(j.t), ms(j.end?), j.unclosed))));
    }
    assert_eq!(kinds.iter().map(String::as_str).collect::<Vec<_>>(), ["call", "end", "log", "point", "span", "text"]);
    let spans: Vec<_> = spans.iter().map(|(title, from, to, open)| (title.as_str(), *from, *to, *open)).collect();
    assert_eq!(
        spans,
        [
            ("Save the settings", 150, 2_050, false),
            ("tap", 690, 715, false),
            ("type", 1_000, 1_040, false),
            ("get", 1_490, 1_600, false),
            ("Wait for the next task", 2_100, m.span.t1_ns as i64 / 1_000_000, true),
            ("1: open the app", 100, 400, false),
            ("2: save", 600, 2_100, false),
            ("type the password", 990, 1_050, false),
        ]
    );
}

/// The picture changes display at the first frame at or after the row that says so, there and back.
#[test]
fn the_pictures_follow_the_device_states_display() {
    for name in NAMES {
        let (m, raw) = manifest(name);
        let states = lines(&dir(name).join("device_state.jsonl"));
        let pictures = raw["video"]["pictures"].as_array().unwrap();
        let shown: Vec<_> = pictures.iter().map(|p| p["display"].as_str().unwrap()).collect();
        assert_eq!(shown, ["outer", "inner", "outer"], "{name}");
        let mut swaps = vec![0];
        swaps.extend(states.windows(2).filter(|w| w[0]["display"] != w[1]["display"]).map(|w| w[1]["t"].as_u64().unwrap()));
        assert_eq!(swaps.len(), 3, "{name}");
        for (p, swap) in pictures.iter().zip(swaps) {
            let t = p["t_ns"].as_u64().unwrap();
            assert!(t >= swap && t - swap <= 33_333_334, "{name}: {t} after {swap}");
            let Some(rect) = p.get("rect") else { continue };
            let n = |v: &Value, k: &str| v[k].as_u64().unwrap();
            assert_eq!((n(rect, "width"), n(rect, "height")), (n(p, "width"), n(p, "height")), "{name}: not scaled");
            let video = m.video.as_ref().unwrap();
            assert!(n(rect, "x") + n(rect, "width") <= video.width.into() && n(rect, "y") + n(rect, "height") <= video.height.into());
        }
        assert_eq!(pictures[0].get("rect").is_some(), name != "fold-duo-segments", "a segment holds the picture alone");
        // The encoder's one cap fits each picture on its own: the longest side is the cap, the other keeps the
        // screen's shape, rounded down to even.
        let cap = m.video.as_ref().unwrap().max_size_requested;
        for p in pictures {
            let screen = raw["device"]["displays"].as_array().unwrap().iter().find(|d| d["name"] == p["display"]).unwrap();
            let long = screen["width"].as_f64().unwrap().max(screen["height"].as_f64().unwrap());
            for side in ["width", "height"] {
                let fit = (screen[side].as_f64().unwrap() * f64::from(cap) / long) as u64 & !1;
                assert_eq!(p[side].as_u64().unwrap(), fit, "{name}: {side} of {p} from {screen}");
            }
        }
    }
}

/// `t_ns` is a frame's own time, so a reader finds a frame's picture without any room, and what simee works out
/// from the segments is what the manifest says.
#[test]
fn a_picture_begins_at_its_first_frame_exactly() {
    for name in ["fold-duo", "fold-duo-segments", "fold-pixel"] {
        let (m, _) = manifest(name);
        let video = m.video.as_ref().unwrap();
        let index = playback::read_index(&dir(name), video).unwrap();
        for p in &video.pictures {
            assert!(index.times().contains(&p.t_ns), "{name}: no frame at {}", p.t_ns);
        }
    }
    let (m, _) = manifest("fold-duo-segments");
    assert_eq!(playback::segment_pictures(&dir("fold-duo-segments"), &m).unwrap(), m.video.unwrap().pictures);
}

#[test]
fn a_segment_run_starts_with_an_init_of_its_own_picture_size() {
    let video = dir("fold-duo-segments").join("video");
    let (_, raw) = manifest("fold-duo-segments");
    let index = fs::read_to_string(video.join("index.jsonl")).unwrap();
    let index: Vec<Value> = index.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    let mut inits = vec![("init.mp4".to_owned(), index[0]["t_ns"].clone())];
    inits.extend(index.iter().filter_map(|l| Some((l["init"].as_str()?.to_owned(), l["t_ns"].clone()))));
    let pictures = raw["video"]["pictures"].as_array().unwrap();
    assert_eq!(inits.len(), pictures.len());
    for ((name, t), p) in inits.iter().zip(pictures) {
        let init = fmp4_read::read_init(&fs::read(video.join(name)).unwrap()).unwrap();
        assert_eq!((init.width, init.height), (p["width"].as_u64().unwrap() as u32, p["height"].as_u64().unwrap() as u32), "{name}");
        // The index has the frame's own time, the file and so the picture that time cut down to a tick of 90 kHz.
        let (own, in_file) = (t.as_u64().unwrap(), p["t_ns"].as_u64().unwrap());
        assert!(in_file <= own && own - in_file < 11_112, "{name}: {in_file} for {own}");
    }
}

#[test]
fn the_hinge_closes_opens_and_closes_again() {
    for name in NAMES {
        let states = lines(&dir(name).join("device_state.jsonl"));
        let angles: Vec<f64> = states.iter().map(|s| s["angle"].as_f64().unwrap()).collect();
        let top = angles.iter().position(|a| *a == 180.0).unwrap();
        assert!(angles[..=top].is_sorted() && angles[top..].is_sorted_by(|a, b| a >= b), "{name}: {angles:?}");
        assert_eq!((angles[0], angles[angles.len() - 1]), (0.0, 0.0), "{name}");
        assert!(states[0]["t"].as_i64().unwrap() > 0, "{name}: no device is read at the very start");
        let resting: Vec<_> = states.iter().filter(|s| s.get("moving").is_none()).map(|s| s["posture"].as_str().unwrap()).collect();
        assert_eq!(resting, ["closed", "open", "closed"], "{name}");
        if name == "fold-pixel" {
            // emu's own rule for which screen shows.
            let hinge = pixel_fold().hinge;
            for s in &states {
                assert_eq!(s["display"] == "outer", hinge.folded_at(s["angle"].as_f64().unwrap() as f32), "{s}");
            }
        }
    }
}

/// The track through simee's own reader: no line is skipped, a row is written back as it was, and between two rows of
/// a moving hinge the angle is on the line from one to the other.
#[test]
fn the_device_states_read_and_answer_for_any_time() {
    for name in NAMES {
        let (m, _) = manifest(name);
        let track = m.tracks.device_state.as_ref().unwrap();
        let raw = lines(&dir(name).join(&track.file));
        let states = DeviceStates::read(&dir(name).join(&track.file)).unwrap();
        let rows = states.rows();
        assert_eq!((rows.len(), rows.len() as u64), (raw.len(), track.count), "{name}");
        for (row, raw) in rows.iter().zip(&raw) {
            assert_eq!(&serde_json::to_value(row).unwrap(), raw, "{name}: a field the reader doesn't know");
            let s = &row.state;
            assert!(s.display != Some(Display::Unknown) && s.posture != Some(Posture::Unknown) && s.screen != Some(Screen::Unknown));
            assert_eq!(states.at(row.t).as_ref(), Some(row), "{name}");
        }
        assert_eq!(states.at(0).as_ref(), rows.first(), "{name}: before the first row it is the first");
        let mut between = 0;
        for w in rows.windows(2).filter(|w| w[0].state.moving) {
            let (from, to) = (w[0].state.angle.unwrap(), w[1].state.angle.unwrap());
            let half: Row = states.at(w[0].t + (w[1].t - w[0].t) / 2).unwrap();
            assert!((half.state.angle.unwrap() - (from + to) / 2.0).abs() < 0.01, "{name}: {half:?} between {from} and {to}");
            between += 1;
        }
        assert!(between > 2, "{name}: {between}");
        let end = states.at(m.span.t1_ns as i64).unwrap().state;
        assert_eq!((end.posture, end.display, end.moving), (Some(Posture::Closed), Some(Display::Outer), false), "{name}");
    }
}

/// What the recorder writes: an API call's own parameters, `device` among them, and the preset of a take that
/// waits for its transcode; SpringBoard's own words for a pose; no body where HTTP has none.
#[test]
fn the_rows_are_what_a_recorder_writes() {
    for name in NAMES {
        let (m, raw) = manifest(name);
        assert_eq!(m.video.as_ref().unwrap().transcode.as_ref().unwrap().preset, "size", "{name}");
        for e in lines(&dir(name).join("events.jsonl")) {
            let call = e["track"] != "marker" && e["src"] != "desktop";
            assert_eq!(e["args"]["device"], if call { raw["device"]["id"].clone() } else { Value::Null }, "{name}: {e}");
            assert_eq!(e["args"]["bundle_id"].is_string(), e["type"] == "launch", "{name}: {e}");
        }
        for f in lines(&dir(name).join("network/flows.jsonl")) {
            let empty = matches!(f["status"].as_u64(), None | Some(204 | 304));
            assert_eq!(f["bytes_in"] == 0, empty, "{name}: {f}");
        }
        if name != "fold-pixel" {
            for s in lines(&dir(name).join("device_state.jsonl")) {
                // SpringBoard logs no pose until the hinge moves; before that only the lit screen says how it is.
                let angle = s["angle"].as_f64().unwrap();
                let Some(said) = s["state"].as_str() else {
                    assert!(angle == 0.0 && s["t"].as_i64().unwrap() <= 1_000_000_000, "{s}");
                    assert_eq!(s["src"]["angle"] == "lit", s.get("moving").is_none(), "{s}");
                    continue;
                };
                // Both screens stay lit until the hinge has closed.
                assert!(
                    s["display"] == "inner" || angle < 80.0 && s["t"].as_i64().unwrap() < 3_000_000_000 || s.get("moving").is_none(),
                    "{s}"
                );
                assert_eq!(said == "openFlat", angle >= duo::OPENED_FROM, "{s}");
                assert_eq!(said == "fullyClosed", angle < duo::CLOSED_BELOW, "{s}");
            }
        }
    }
}

/// Every lane a player draws has something in it, and the counts are the manifest's.
#[test]
fn every_timeline_lane_has_rows() {
    for name in NAMES {
        let (m, raw) = manifest(name);
        let dir = dir(name);
        let span = m.span.t1_ns as i64;
        let mut d = Data::default();
        let track = m.tracks.events.as_ref().unwrap();
        let events: Vec<Event> = lines(&dir.join(&track.file)).into_iter().map(|v| serde_json::from_value(v).unwrap()).collect();
        assert_eq!(events.len() as u64, track.count, "{name}");
        assert!(events.iter().all(|e| (0..span).contains(&e.t) && e.t + e.d_ns.unwrap_or(0) <= span), "{name}");
        events.iter().for_each(|e| d.push_event(e));
        assert_eq!(events.iter().filter(|e| e.track == "marker").count() as u64, m.markers, "{name}");
        let kinds: Vec<_> = touch::gestures(&events).as_slice().iter().map(|g| g.kind).collect();
        assert_eq!(kinds, [touch::Kind::Tap, touch::Kind::Tap, touch::Kind::Swipe, touch::Kind::Swipe], "{name}");

        let log = &m.tracks.logs[0];
        let rows: Vec<LogLine> = lines(&dir.join(&log.file)).into_iter().map(|v| serde_json::from_value(v).unwrap()).collect();
        assert_eq!(rows.len() as u64, log.count, "{name}");
        rows.iter().for_each(|l| d.push_log(l.t, &l.lvl));
        let net = m.tracks.network.as_ref().unwrap();
        let flows: Vec<Flow> = lines(&dir.join(&net.file)).into_iter().map(|v| serde_json::from_value(v).unwrap()).collect();
        assert_eq!(flows.len() as u64, net.count, "{name}");
        flows.iter().for_each(|f| d.push_flow(f));
        for v in lines(&dir.join(&m.tracks.perf.as_ref().unwrap().file)) {
            d.push_sample(&serde_json::from_value::<Sample>(v).unwrap());
        }
        m.attachments.iter().for_each(|a| d.push_attachment(a));

        assert!(!d.input.is_empty() && !d.device.is_empty() && !d.app.is_empty() && !d.markers.is_empty(), "{name}");
        assert!(!d.logs.is_empty() && !d.log_errors.is_empty() && !d.flows.is_empty() && !d.attachments.is_empty(), "{name}");
        assert!(PERF_METRICS.iter().all(|k| d.perf.contains_key(*k)), "{name}");
        let trace = sim_core::perfetto::read(&fs::read(dir.join(&m.attachments[0].path)).unwrap()).unwrap();
        let signposts = perfetto_export::signposts(&trace, m.clock.origin_mono_ns);
        assert_eq!((signposts.len(), signposts[0].t, signposts[0].end), (3, 300_000_000, Some(720_000_000)), "{name}");
        let state = &raw["tracks"]["device_state"];
        assert_eq!(lines(&dir.join(state["file"].as_str().unwrap())).len() as u64, state["count"].as_u64().unwrap(), "{name}");
    }
}

/// With its index, without it, and with the one a reader makes: the same lines. The writer's index is that one too,
/// but for the recorder that died, whose indexes are gone or cut short.
#[test]
fn a_track_reads_the_same_without_its_index_and_the_index_is_the_writers() {
    for (name, _) in all() {
        let tmp = temp(&format!("idx-{name}"));
        copy(&dir(name), &tmp);
        let segments = ["video/index.jsonl", "audio/index.jsonl"].map(|p| tmp.join(p));
        let tracks: Vec<PathBuf> =
            files(&tmp).into_iter().filter(|p| p.extension().is_some_and(|e| e == "jsonl") && !segments.contains(p)).collect();
        assert!(tracks.len() >= 3, "{name}");
        for track in tracks {
            let read = |track: &Path| {
                let mut r = TrackReader::open(track).unwrap();
                r.range(0, i64::MAX, usize::MAX, None).unwrap().rows.into_iter().map(|r| r.parse::<Value>().ok()).collect::<Vec<_>>()
            };
            let with = read(&track);
            assert!(with.iter().rev().skip(1).all(Option::is_some), "{}", track.display());
            let idx = fs::read(index_path(&track)).ok();
            let _ = fs::remove_file(index_path(&track));
            assert_eq!(read(&track), with, "{}", track.display());
            rebuild_index(&track).unwrap();
            assert_eq!(read(&track), with, "{}", track.display());
            if name != "partial" {
                assert_eq!(fs::read(index_path(&track)).ok(), idx, "{}", track.display());
            }
        }
        fs::remove_dir_all(&tmp).unwrap();
    }
}

#[test]
fn one_store_holds_them_all_and_a_recovery_leaves_them_alone() {
    let root = temp("store");
    let store = RecordingStore::new(root.clone());
    for (name, _) in all() {
        let (m, _) = manifest(name);
        let at = store.dir(&m.device.id, &m.id).unwrap();
        assert!(!at.exists(), "{name} has another's place");
        copy(&dir(name), &at);
        let report = store.recover(&m.device.id).unwrap();
        assert!(report.partial.is_empty() && report.rebuilt.is_empty() && report.unreadable.is_empty(), "{name}");
        assert_eq!(fs::read(at.join("manifest.json")).unwrap(), fs::read(dir(name).join("manifest.json")).unwrap(), "{name}");
    }
    let mut ids: Vec<String> = store.list(None).unwrap().into_iter().map(|m| m.id).collect();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), all().count(), "each has an id of its own");
    fs::remove_dir_all(&root).unwrap();
}

/// A recording of a version this simee doesn't know is refused by name, and nothing in it is touched.
#[test]
fn a_newer_version_is_refused_and_left_as_it_is() {
    let root = temp("newer");
    let store = RecordingStore::new(root.clone());
    let (m, mut raw) = manifest("webm");
    let at = store.dir(&m.device.id, &m.id).unwrap();
    copy(&dir("webm"), &at);
    raw["schema_version"] = 2.into();
    raw["state"] = "a word of version 2".into();
    let newer = serde_json::to_vec(&raw).unwrap();
    fs::write(at.join("manifest.json"), &newer).unwrap();
    let error = Manifest::parse(&newer).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::Unsupported);
    assert!(error.to_string().contains("schema_version 2") && error.to_string().contains("synthetic"), "{error}");
    let report = store.recover(&m.device.id).unwrap();
    assert_eq!((report.unreadable.len(), report.rebuilt.len(), report.partial.len()), (1, 0, 0));
    assert_eq!(fs::read(at.join("manifest.json")).unwrap(), newer);
    fs::remove_dir_all(&root).unwrap();
}

/// The repository is public: nothing of the host that made them is in a file, and they stay small.
#[test]
fn no_file_names_a_host_path_and_all_are_small() {
    let mut bytes = 0;
    for (name, _) in all() {
        for file in files(&dir(name)) {
            let data = fs::read(&file).unwrap();
            bytes += data.len();
            for path in ["/Users/", "/home/", "C:\\", "/private/", "/tmp/"] {
                assert!(!data.windows(path.len()).any(|w| w == path.as_bytes()), "{} holds {path}", file.display());
            }
        }
    }
    assert!(bytes < 1_000_000, "{bytes} bytes");
}
