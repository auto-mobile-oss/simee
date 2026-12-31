//! The methods that read a recording, over every one of the committed corpus (#6294,
//! `crates/sim-recording/testdata/recordings/v1/`): its rows, a frame, and each export. What the files say is held in
//! `sim-recording`'s own `tests/corpus.rs`.

#![allow(clippy::unwrap_used)]

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use sim_core::frame::Frame;
use sim_recording::recording::tar::entries;
use sim_recording::recording::{Manifest, VideoState};

use super::read_tests::Rig;

const CORPUS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../sim-recording/testdata/recordings/v1");

fn copy(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let (path, new) = (e.as_ref().unwrap().path(), to.join(e.unwrap().file_name()));
        if path.is_dir() {
            copy(&path, &new);
        } else {
            std::fs::write(new, std::fs::read(path).unwrap()).unwrap();
        }
    }
}

struct Entry {
    name: String,
    dir: PathBuf,
    m: Manifest,
}

/// A store with the whole corpus in it.
fn corpus() -> (Rig, Vec<Entry>) {
    let rig = Rig::new();
    let mut all = Vec::new();
    for e in std::fs::read_dir(CORPUS).unwrap() {
        let from = e.unwrap().path();
        let m = Manifest::parse(&std::fs::read(from.join("manifest.json")).unwrap()).unwrap();
        let dir = rig.rec.store.dir(&m.device.id, &m.id).unwrap();
        copy(&from, &dir);
        all.push(Entry { name: from.file_name().unwrap().to_str().unwrap().to_owned(), dir, m });
    }
    assert!(all.len() >= 13);
    (rig, all)
}

#[test]
fn every_recording_lists_and_its_tracks_page() {
    let (rig, all) = corpus();
    let list = rig.call("recordings", json!({})).unwrap();
    assert_eq!(list["recordings"].as_array().unwrap().len(), all.len());
    for Entry { name, m, .. } in &all {
        for (track, count) in [
            ("events", m.tracks.events.as_ref().unwrap().count),
            ("logs", m.tracks.logs[0].count),
            ("network", m.tracks.network.as_ref().unwrap().count),
        ] {
            let page = rig.call("recording_events", json!({"id": m.id, "track": track, "limit": 1000})).unwrap();
            let rows = page["rows"].as_array().unwrap();
            assert!(rows.iter().all(|r| r["t"].is_u64()), "{name}: {track}");
            if name == "partial" {
                assert!(!rows.is_empty(), "{name}: {track}, whose count was never written");
            } else {
                assert_eq!(rows.len() as u64, count, "{name}: {track}");
            }
            let typed = rows.iter().any(|r| r.to_string().contains("hello"));
            assert!(!typed, "{name}: what was typed shows only with `reveal`");
        }
    }
}

/// The picture's size alone: what is under test is that the segments and their init are found.
fn size_alone(init: &sim_recording::fmp4_read::Init, _: &[Vec<u8>], keep: usize) -> Result<Vec<Frame>, String> {
    let frame = Frame { width: init.width, height: init.height, rgba: vec![7; (init.width * init.height * 4) as usize] };
    Ok(vec![frame; keep])
}

#[test]
fn a_frame_comes_from_every_recording_that_has_segments() {
    let (rig, all) = corpus();
    *rig.rec.decode.lock().unwrap() = size_alone;
    let mut read = 0;
    for Entry { name, dir, m } in all.iter().filter(|e| e.dir.join("video/index.jsonl").is_file()) {
        let video = m.video.as_ref().unwrap();
        let times = sim_recording::playback::read_index(dir, video).unwrap();
        for t in [times.times()[0], times.times()[times.len() - 1]] {
            let out = rig.call("recording_frame", json!({"id": m.id, "t_ns": t})).unwrap();
            assert_eq!((out["t_ns"].as_u64(), out["source"].as_str()), (Some(t), Some("segments")), "{name}");
        }
        read += 1;
    }
    assert_eq!(read, all.iter().filter(|e| e.name != "webm" && e.name != "fold-duo" && e.name != "fold-pixel").count());
}

/// The fold with no device-state track: its screens' pixels alone say which picture is whose, and
/// `recording_frame {display}` finds each. The same video from `screenrecord` names none, since that fits both
/// screens into one size.
#[test]
fn a_folds_screens_name_its_pictures_unless_the_platforms_recorder_made_it() {
    let (rig, all) = corpus();
    *rig.rec.decode.lock().unwrap() = size_alone;
    let Entry { dir, m, .. } = all.into_iter().find(|e| e.name == "fold-duo-segments").unwrap();
    let named = |m: &Manifest| -> Vec<_> {
        let pictures = sim_recording::playback::segment_pictures(&dir, m).unwrap();
        pictures.into_iter().map(|p| (p.display, p.width)).collect()
    };
    let mut bare = m.clone();
    bare.tracks.device_state = None;
    let (outer, inner) = ((Some("outer".to_owned()), 328), (Some("inner".to_owned()), 480));
    assert_eq!(named(&bare), [outer.clone(), inner, outer]);
    let frame = |display: &str| rig.call("recording_frame", json!({"id": m.id, "t_ns": 5_000_000_000u64, "display": display}));
    std::fs::write(dir.join("manifest.json"), serde_json::to_vec(&bare).unwrap()).unwrap();
    for (display, width) in [("outer", 328), ("inner", 480)] {
        let out = frame(display).unwrap();
        assert_eq!((out["display"].as_str(), out["width"].as_u64()), (Some(display), Some(width)), "{out}");
    }
    bare.video.as_mut().unwrap().extra.insert("backend".into(), json!("stock"));
    assert_eq!(named(&bare), [(None, 328), (None, 480), (None, 328)]);
}

#[test]
fn every_export_takes_every_recording() {
    let (rig, all) = corpus();
    for Entry { name, m, .. } in &all {
        for format in ["har", "perfetto", "automobile_plan"] {
            let path = rig.root.join(format!("{name}.{format}"));
            let out = rig.call("recording_export", json!({"id": m.id, "format": format, "path": path.to_str()}));
            out.unwrap_or_else(|e| panic!("{name} as {format}: {e}"));
            assert!(std::fs::metadata(&path).unwrap().len() > 0, "{name} as {format}");
        }
    }
}

/// A bundle is a recording again: unpacked, its manifest and its rows read, with nothing of what was typed.
#[test]
fn a_bundle_of_every_recording_reads_as_a_recording() {
    let (rig, all) = corpus();
    for Entry { name, dir, m } in &all {
        let path = rig.root.join(format!("{name}.tar"));
        rig.call("recording_export", json!({"id": m.id, "format": "bundle", "path": path.to_str()})).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        let files = entries(&bytes).unwrap();
        let file = |rel: &str| files.iter().find(|(n, _)| *n == format!("{}/{rel}", m.id)).map(|(_, data)| &data[..]);
        let read = Manifest::parse(file("manifest.json").unwrap()).unwrap();
        assert_eq!((read.redaction.state.as_str(), &read.id), ("redacted", &m.id), "{name}");
        let events = &read.tracks.events.as_ref().unwrap();
        let rows: Vec<Value> = file(&events.file)
            .unwrap()
            .split(|b| *b == b'\n')
            .filter(|l| !l.is_empty())
            .map(|l| serde_json::from_slice(l).unwrap())
            .collect();
        assert_eq!(rows.len() as u64, events.count, "{name}: whole lines only, and counted");
        assert!(!files.iter().any(|(n, _)| n.ends_with(".idx")), "{name}: a reader makes its own");
        assert!(!file(&events.file).unwrap().windows(5).any(|w| w == b"hello"), "{name}: typed text left the host");
        // One form of the video, whichever the recording has.
        let video = m.video.as_ref().unwrap();
        assert_eq!(
            (file("video.webm").is_some(), file("video/index.jsonl").is_some()),
            {
                let webm = video.state == VideoState::Webm;
                (webm, !webm)
            },
            "{name}"
        );
        assert!(dir.is_dir());
        if name == "unknown-fields" {
            assert_eq!(read.extra["future"], m.extra["future"], "a field this version doesn't know goes along");
        }
    }
}
