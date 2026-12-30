//! simee's readers over the committed fold recordings in `testdata/recordings/v1/` (#6295), which
//! `examples/make_corpus.rs` makes: the manifest, the frames, every track with and without its index, the
//! timeline's lanes, and the store. No ffmpeg: the example checks the pictures themselves when it makes them.

#![allow(clippy::unwrap_used)]

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;
use sim_core::duo;
use sim_core::fold::pixel_fold;
use simee_recording::recording::events::{Event, Flow, LogLine, Sample};
use simee_recording::recording::track::{TrackReader, index_path, rebuild_index};
use simee_recording::recording::{Manifest, RecordingStore, State, VideoState, perfetto_export, touch};
use simee_recording::timeline::lanes::{Data, PERF_METRICS};
use simee_recording::{fmp4_read, playback, webm};

const NAMES: [&str; 3] = ["fold-duo", "fold-duo-segments", "fold-pixel"];
const FRAMES: usize = 194;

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
    page.rows.iter().map(|r| r.parse().unwrap()).collect()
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

#[test]
fn the_manifest_reads_and_a_rewrite_keeps_every_field() {
    for name in NAMES {
        let (m, raw) = manifest(name);
        assert_eq!((m.state, m.schema_version), (State::Complete, 1), "{name}");
        let again: Value = serde_json::from_slice(&m.to_bytes().unwrap()).unwrap();
        for at in ["/video/pictures", "/tracks/device_state", "/device/displays", "/synthetic", "/attachments"] {
            assert!(raw.pointer(at).is_some(), "{name}: {at}");
            assert_eq!(again.pointer(at), raw.pointer(at), "{name}: {at}");
        }
    }
}

#[test]
fn every_frame_is_indexed_at_its_time_and_the_webm_passes_the_transcodes_check() {
    for name in NAMES {
        let (m, _) = manifest(name);
        let video = m.video.as_ref().unwrap();
        let index = playback::read_index(&dir(name), video).unwrap();
        assert_eq!(index.len(), FRAMES, "{name}");
        for (n, t) in (0u64..).zip(index.times()) {
            assert!(t.abs_diff((n + 1) * 1_000_000_000 / 30) <= 1_000_000, "{name}: frame {n} at {t}");
        }
        if video.state == VideoState::Webm {
            let file = fs::File::open(dir(name).join(video.file.as_ref().unwrap())).unwrap();
            let info = webm::parse(file).unwrap();
            let track = info.video.as_ref().unwrap();
            assert_eq!((track.width, track.height), (video.width, video.height), "{name}");
            let expect = webm::Expect { span_ns: m.span.t1_ns, offset_ns: video.offset_ns, frame_interval_ns: 33_333_333 };
            webm::check(&info, expect).unwrap();
        }
    }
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
        assert_eq!(*t, p["t_ns"], "{name}");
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
                let (angle, said) = (s["angle"].as_f64().unwrap(), s["state"].as_str().unwrap());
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

#[test]
fn a_track_reads_the_same_without_its_index_and_the_index_is_the_writers() {
    for name in NAMES {
        let tmp = temp(&format!("idx-{name}"));
        copy(&dir(name), &tmp);
        let tracks: Vec<PathBuf> =
            files(&tmp).into_iter().filter(|p| p.with_extension("idx").is_file() && p.extension().unwrap() == "jsonl").collect();
        assert_eq!(tracks.len(), 5, "{name}");
        for track in tracks {
            let with = lines(&track);
            let idx = fs::read(index_path(&track)).unwrap();
            fs::remove_file(index_path(&track)).unwrap();
            assert_eq!(lines(&track), with, "{}", track.display());
            rebuild_index(&track).unwrap();
            assert_eq!(fs::read(index_path(&track)).unwrap(), idx, "{}", track.display());
        }
        fs::remove_dir_all(&tmp).unwrap();
    }
}

#[test]
fn one_store_holds_them_all_and_a_recovery_leaves_them_alone() {
    let root = temp("store");
    let store = RecordingStore::new(root.clone());
    for name in NAMES {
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
    assert_eq!(ids.len(), NAMES.len(), "each has an id of its own");
    fs::remove_dir_all(&root).unwrap();
}

/// The repository is public: nothing of the host that made them is in a file, and they stay small.
#[test]
fn no_file_names_a_host_path_and_all_are_small() {
    let mut bytes = 0;
    for name in NAMES {
        for file in files(&dir(name)) {
            let data = fs::read(&file).unwrap();
            bytes += data.len();
            for path in ["/Users/", "/home/", "C:\\", "/private/", "/tmp/"] {
                assert!(!data.windows(path.len()).any(|w| w == path.as_bytes()), "{} holds {path}", file.display());
            }
        }
    }
    assert!(bytes < 600_000, "{bytes} bytes");
}
