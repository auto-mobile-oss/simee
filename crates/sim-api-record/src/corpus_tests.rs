//! The methods that read a recording, over every one of the committed corpus (#6294,
//! `crates/sim-recording/testdata/recordings/v1/`): its rows, a frame, and each export. What the files say is held in
//! `sim-recording`'s own `tests/corpus.rs`.

#![allow(clippy::unwrap_used)]

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use sim_core::frame::Frame;
use sim_recording::recording::tar::entries;
use sim_recording::recording::{ClientTrack, Manifest, VideoState};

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

pub(super) struct Entry {
    pub(super) name: String,
    pub(super) dir: PathBuf,
    pub(super) m: Manifest,
}

/// A store with the whole corpus in it.
pub(super) fn corpus() -> (Rig, Vec<Entry>) {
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
        for t in &m.tracks.client {
            let page = |reveal: bool| {
                let p = json!({"id": m.id, "track": "client", "source": t.name, "limit": 1000, "reveal": reveal});
                rig.call("recording_events", p).unwrap()
            };
            assert_eq!(page(false)["rows"].as_array().unwrap().len() as u64, t.count, "{name}: {}", t.name);
            assert!(!page(false).to_string().contains("not-marked"), "{name}: {}", t.name);
            assert_eq!(page(true).to_string().contains("not-marked"), t.name == "agent", "{name}: {}", t.name);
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

/// The inner screen black in the video's last frame of it, alone in its GOP, and in the last ten of the GOP before.
fn black_at_the_swap(init: &sim_recording::fmp4_read::Init, aus: &[Vec<u8>], keep: usize) -> Result<Vec<Frame>, String> {
    let mut frames = size_alone(init, aus, keep)?;
    for (n, frame) in frames.iter_mut().enumerate() {
        let lit = init.width != 480 || (aus.len() > 1 && aus.len() - keep + n < 20);
        frame.rgba.fill(if lit { 200 } else { 0 });
    }
    Ok(frames)
}

/// An iPhone Duo's screen goes black before the other takes over (#6349).
#[test]
fn a_closed_duos_inner_screen_is_its_last_frame_that_isnt_black() {
    let (rig, all) = corpus();
    *rig.rec.decode.lock().unwrap() = black_at_the_swap;
    let id = all.into_iter().find(|e| e.name == "fold-duo-segments").unwrap().m.id;
    let shown = |t: u64, display: &str| {
        let out = rig.call("recording_frame", json!({"id": id, "t_ns": t, "display": display})).unwrap();
        (out["display"].as_str().unwrap().to_owned(), out["t_ns"].as_u64().unwrap() / 1_000_000)
    };
    assert_eq!(shown(6_400_000_000, "inner"), ("inner".to_owned(), 5600), "twenty frames into the GOP from 4.967 s");
    assert_eq!(shown(5_970_000_000, "inner"), ("inner".to_owned(), 5966), "in use, and black");
}

/// A take's index has a segment's start as it was, the segment itself as whole 90 kHz ticks, up to 11 us
/// earlier; a ring save's index has the segment's, which needn't be a whole tick.
#[test]
fn a_frame_at_a_segments_start_is_that_segments_first() {
    let (rig, all) = corpus();
    *rig.rec.decode.lock().unwrap() = size_alone;
    let Entry { dir, m, .. } = all.into_iter().find(|e| e.name == "fold-duo-segments").unwrap();
    let shown = |t: u64, display: Option<&str>| {
        let out = rig.call("recording_frame", json!({"id": m.id, "t_ns": t, "display": display})).unwrap();
        (out["display"].as_str().unwrap().to_owned(), out["t_ns"].as_u64().unwrap())
    };
    const INDEX: &str = "\"t_ns\":1966666666";
    const SWAP: u64 = 1_966_655_555;
    let frames = sim_recording::playback::read_index(&dir, m.video.as_ref().unwrap()).unwrap();
    let first = frames.times().iter().position(|t| *t == SWAP).unwrap();
    let outer = ("outer".to_owned(), frames.times()[first - 1]);
    let path = dir.join("video/index.jsonl");
    let index = std::fs::read_to_string(&path).unwrap();
    assert!(index.contains(INDEX));
    for raw in [SWAP, SWAP + 1_234, SWAP + 11_111] {
        std::fs::write(&path, index.replace(INDEX, &format!("\"t_ns\":{raw}"))).unwrap();
        for display in [None, Some("inner")] {
            assert_eq!(shown(SWAP, display), ("inner".to_owned(), SWAP), "{raw}");
        }
        for before in [SWAP - 1, SWAP - 5_000] {
            assert_eq!((shown(before, None), shown(before, Some("outer"))), (outer.clone(), outer.clone()), "{raw}");
        }
        assert_eq!(shown(SWAP + 1_000_000, Some("outer")), outer, "{raw}");
    }
}

#[test]
fn every_export_takes_every_recording() {
    let (rig, all) = corpus();
    for Entry { name, m, .. } in &all {
        for format in ["har", "perfetto", "automobile_plan"] {
            let path = rig.root.join(format!("{name}.{format}"));
            let out = rig.call("recording_export", json!({"id": m.id, "format": format, "path": path.to_str()}));
            out.unwrap_or_else(|e| panic!("{name} as {format}: {e}"));
            let bytes = std::fs::read(&path).unwrap();
            assert!(!bytes.is_empty(), "{name} as {format}");
            let has = |text: &str| bytes.windows(text.len()).any(|w| w == text.as_bytes());
            let shown = format == "perfetto" && !m.tracks.client.is_empty();
            assert_eq!((has("client agent: Agent"), has("not-marked")), (shown, false), "{name} as {format}");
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

/// The bundle that the web player's tests read (`player/test/`) is what `recording_export` writes, byte for byte but for the
/// time in each header. `SIMEE_UPDATE_GOLDEN=1 cargo test -p simee-api-record the_players_bundle` writes it anew.
#[test]
fn the_players_bundle_is_what_the_export_writes() {
    const NAME: &str = "fold-duo-segments";
    let golden = Path::new(CORPUS).join(format!("../../bundles/{NAME}.tar"));
    let (rig, all) = corpus();
    let m = &all.iter().find(|e| e.name == NAME).unwrap().m;
    let path = rig.root.join("player.tar");
    rig.call("recording_export", json!({"id": m.id, "format": "bundle", "path": path.to_str()})).unwrap();
    let new = std::fs::read(&path).unwrap();
    if std::env::var_os("SIMEE_UPDATE_GOLDEN").is_some() {
        std::fs::write(&golden, &new).unwrap();
    }
    // The headers' places come from the files' sizes: the times, and the checksums over them, are blanked there alone.
    let timeless = |mut tar: Vec<u8>| {
        let mut at = 0;
        for (_, data) in entries(&tar).unwrap() {
            tar[at + 136..at + 156].fill(0);
            at += 512 + data.len().div_ceil(512) * 512;
        }
        tar
    };
    let same = timeless(std::fs::read(&golden).unwrap()) == timeless(new);
    assert!(same, "{} isn't what the export writes now: SIMEE_UPDATE_GOLDEN=1 writes it anew", golden.display());
}

/// The kinds of recording that the corpus hasn't got, made from those it has.
fn more_kinds(rig: &Rig, all: &mut Vec<Entry>) {
    let mut make = |name: &str, from: &str, tail: &str, change: &dyn Fn(&Path, &mut Manifest)| {
        let e = all.iter().find(|e| e.name == from).unwrap();
        let mut m = e.m.clone();
        m.id = format!("rec-20261201T090000-{tail}");
        let dir = rig.rec.store.dir(&m.device.id, &m.id).unwrap();
        copy(&e.dir, &dir);
        change(&dir, &mut m);
        std::fs::write(dir.join("manifest.json"), m.to_bytes().unwrap()).unwrap();
        all.push(Entry { name: name.into(), dir, m });
    };
    let pcm = Path::new(CORPUS).join("audio-pcm");
    let sound = Manifest::parse(&std::fs::read(pcm.join("manifest.json")).unwrap()).unwrap().audio;
    // The WebM was made, and its sound couldn't be.
    make("audio-kept", "both-video-forms", "a001", &|dir, m| {
        copy(&pcm.join("audio"), &dir.join("audio"));
        m.audio = sound.clone();
        m.warnings.push("audio_kept:no Opus encoder".into());
    });
    // A crash after the sound went into the WebM and before `audio/` went.
    make("audio-both", "webm", "a002", &|dir, _| copy(&pcm.join("audio"), &dir.join("audio")));
    // Killed before the manifest knew of its sound.
    make("audio-unsaid", "partial", "a003", &|dir, _| copy(&pcm.join("audio"), &dir.join("audio")));
    make("stock", "segments", "a004", &|dir, m| {
        m.video.as_mut().unwrap().extra.insert("backend".into(), "stock".into());
        (m.tracks.network, m.tracks.perf) = (None, None);
        std::fs::remove_dir_all(dir.join("network")).unwrap();
        std::fs::remove_dir_all(dir.join("perf")).unwrap();
    });
    // The commit's rename is done and its manifest isn't written: the segments are what counts.
    make("webm-not-said", "both-video-forms", "a005", &|_, m| m.video.as_mut().unwrap().state = VideoState::Segments);
    // One client's track was lost, another's entry names a file that isn't one, and a third names the events.
    make("client", "webm", "a006", &|dir, m| {
        std::fs::remove_file(dir.join("client/steps.jsonl")).unwrap();
        std::fs::write(dir.join("notes.jsonl"), "{\"t\":1,\"kind\":\"point\",\"title\":\"x\"}\n").unwrap();
        for file in ["notes.jsonl", "events.jsonl"] {
            m.tracks.client.push(ClientTrack { name: file.replace(".jsonl", ""), file: file.into(), ..Default::default() });
        }
    });
    // What the manifest names and the recording lost.
    make("lost", "audio-pcm", "a007", &|dir, m| {
        for gone in ["audio", "video", "perf", "network"] {
            std::fs::remove_dir_all(dir.join(gone)).unwrap();
        }
        m.tracks.network.as_mut().unwrap().dropped = 3;
        std::fs::create_dir_all(dir.join("notes/more")).unwrap();
        std::fs::write(dir.join("notes/more/a.txt"), "whoever put it here").unwrap();
    });
    // Killed before the manifest knew of its video.
    make("video-unsaid", "segments", "a009", &|_, m| m.video = None);
    // Rebuilt from their files, which `recover` finds without a manifest. The WebM has sound, and a rebuilt manifest
    // doesn't say so.
    make("rebuilt", "fold-duo-segments", "a008", &|_, _| {});
    make("rebuilt-webm", "webm", "a010", &|_, _| {});
    for e in all.iter_mut().filter(|e| e.name.starts_with("rebuilt")) {
        std::fs::remove_file(e.dir.join("manifest.json")).unwrap();
        rig.rec.store.recover(&e.m.device.id).unwrap();
        e.m = rig.rec.store.open(&e.m.device.id, &e.m.id).unwrap().manifest;
        assert_eq!(e.m.warnings[0], "manifest_rebuilt");
    }
}

/// Every file below `dir`, by its path in it.
fn files_in(dir: &Path) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut todo = vec![dir.to_owned()];
    while let Some(at) = todo.pop() {
        for e in std::fs::read_dir(at).unwrap() {
            let path = e.unwrap().path();
            if path.is_dir() {
                todo.push(path);
            } else {
                out.insert(path.strip_prefix(dir).unwrap().to_str().unwrap().replace('\\', "/"));
            }
        }
    }
    out
}

/// What docs/recording-format.md says a manifest names: files, and `video/` and `audio/` by their index.
fn named_files(m: &Manifest) -> Vec<String> {
    let t = &m.tracks;
    let mut out: Vec<String> = t.events.iter().map(|t| &t.file).cloned().collect();
    out.extend(t.logs.iter().map(|t| t.file.clone()));
    out.extend(t.network.iter().map(|t| t.file.clone()));
    out.extend(t.perf.iter().map(|t| t.file.clone()));
    out.extend(t.device_state.iter().map(|t| t.file.clone()));
    out.extend(t.client.iter().map(|t| t.file.clone()));
    out.extend(t.extra.values().filter_map(|t| Some(t.get("file")?.as_str()?.to_owned())));
    out.extend(m.attachments.iter().map(|a| a.path.clone()));
    let form = |state, webm: &str, dir: &str| if state == VideoState::Webm { webm.to_owned() } else { format!("{dir}/index.jsonl") };
    out.extend(m.video.iter().map(|v| form(v.state, v.file.as_deref().unwrap_or("no name"), "video")));
    out.extend(m.audio.iter().map(|a| form(a.state, "video.webm", "audio")));
    out
}

/// The client's tracks, by name.
fn client_rows(rig: &Rig, m: &Manifest, name: &str, reveal: bool) -> Vec<Value> {
    let page = rig.call("recording_events", json!({"id": m.id, "track": "client", "source": name, "limit": 1000, "reveal": reveal}));
    page.unwrap()["rows"].as_array().unwrap().clone()
}

/// Every page of a track, as simee's reader answers it.
fn all_rows(rig: &Rig, id: &str, track: &str, reveal: bool) -> Result<Vec<Value>, String> {
    let page = rig.call("recording_events", json!({"id": id, "track": track, "limit": 1000, "reveal": reveal}))?;
    assert!(page["next_cursor"].is_null(), "{page}");
    Ok(page["rows"].as_array().unwrap().clone())
}

/// A bundle and its recording agree, for every kind of recording (#6294): what the bundle's manifest names is in it,
/// what isn't in it is named with why, and simee's own reader finds the same in both.
#[test]
fn a_bundle_and_its_directory_agree() {
    let (rig, mut all) = corpus();
    more_kinds(&rig, &mut all);
    for (Entry { name, dir, m }, reveal) in all.iter().flat_map(|e| [(e, false), (e, true)]) {
        let at = format!("{name}, reveal: {reveal}");
        // Unpacked into a store of its own.
        let (away, tar) = (Rig::new(), rig.root.join(format!("{name}-{reveal}.tar")));
        let ask = json!({"id": m.id, "format": "bundle", "path": tar.to_str(), "reveal": reveal});
        let answer = rig.call("recording_export", ask).unwrap_or_else(|e| panic!("{at}: {e}"));
        let new = away.rec.store.dir(&m.device.id, &m.id).unwrap();
        for (path, data) in entries(&std::fs::read(&tar).unwrap()).unwrap() {
            let path = new.join(path.strip_prefix(&format!("{}/", m.id)).unwrap());
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, data).unwrap();
        }
        let read = away.rec.store.open(&m.device.id, &m.id).unwrap().manifest;

        // What it names is there.
        let (before, after) = (files_in(dir), files_in(&new));
        for file in named_files(&read) {
            assert!(after.contains(&file), "{at}: the manifest names {file}, which isn't in {after:?}");
        }
        // And what is there is named, the video and the sound too.
        let form = |state: Option<VideoState>| state.map(|s| s == VideoState::Webm);
        let (video, audio) = (form(read.video.as_ref().map(|v| v.state)), form(read.audio.as_ref().map(|a| a.state)));
        for file in &after {
            let named = match file.split('/').next().unwrap() {
                "manifest.json" => true,
                "video.webm" => video == Some(true),
                "video" => video == Some(false),
                "audio" => audio == Some(false),
                "attachments" => read.attachments.iter().any(|a| *file == a.path || file.starts_with(&format!("{}/", a.path))),
                _ => named_files(&read).contains(file),
            };
            assert!(named, "{at}: nothing names {file}");
        }
        // What isn't there is named, once, with why, and is really not there.
        let reasons = &read.redaction.extra.get("omitted_why").cloned().unwrap_or(json!({}));
        let omitted = &read.redaction.omitted;
        assert_eq!((&answer["omitted"], &answer["omitted_why"]), (&json!(omitted), reasons), "{at}");
        assert_eq!(reasons.as_object().unwrap().keys().collect::<BTreeSet<_>>(), omitted.iter().collect(), "{at}");
        let below = |file: &str, path: &str| file == path || file.starts_with(&format!("{path}/"));
        let own = |file: &str| {
            let name = file.rsplit('/').next().unwrap();
            name.starts_with('.') || [".idx", ".lock", ".part"].iter().any(|e| name.ends_with(e)) || file.starts_with("video.tmp/")
        };
        for file in before.difference(&after).filter(|f| !own(f)) {
            assert!(omitted.iter().any(|o| below(file, o)), "{at}: {file} is left out and not said in {omitted:?}");
        }
        for path in omitted {
            assert!(!after.iter().any(|f| below(f, path)), "{at}: {path} is said to be left out");
            let there = before.iter().any(|f| below(f, path));
            assert_eq!(reasons[path] == "missing", !there, "{at}: {path}: {}", reasons[path]);
            let duplicate = reasons[path] == "duplicate";
            assert!(!duplicate || path.starts_with("video") || path == "audio", "{at}: {path}");
        }
        for file in after.difference(&before) {
            assert_eq!(
                (name.as_str(), file.as_str()),
                ("lost", "network/flows.jsonl"),
                "{at}: only a track whose flows were all lost is new"
            );
        }
        // The bundle is itself in the format.
        if name != "unknown-fields" {
            super::format_tests::check(&new);
        }

        // Simee's reader finds the same rows, frames and sound. What the bundle redacted is what the reader redacts.
        for track in ["events", "logs", "network", "perf"] {
            let (old, new) = (all_rows(&rig, &m.id, track, reveal), all_rows(&away, &m.id, track, true));
            match (old, new) {
                (Ok(old), Ok(new)) => assert_eq!(old, new, "{at}: {track}"),
                // Flows that were all lost: the bundle says so with an empty track.
                (Err(_), Ok(new)) if name == "lost" && track == "network" => assert!(new.is_empty(), "{at}"),
                (old, new) => assert_eq!(old.is_err(), new.is_err(), "{at}: {track}: {old:?} and {new:?}"),
            }
        }
        for t in &read.tracks.client {
            let (old, new) = (client_rows(&rig, m, &t.name, reveal), client_rows(&away, &read, &t.name, true));
            assert_eq!((&old, new.len() as u64), (&new, t.count), "{at}: {}", t.name);
            assert_eq!(json!(new).to_string().contains("not-marked"), reveal && t.name == "agent", "{at}: {}", t.name);
        }
        for file in after.iter().filter(|f| ["video", "audio", "attachments"].iter().any(|d| f.starts_with(d))) {
            assert!(std::fs::read(dir.join(file)).unwrap() == std::fs::read(new.join(file)).unwrap(), "{at}: {file}");
        }
        assert_eq!(read.video.is_some(), name == "video-unsaid" || m.video.is_some() && name != "lost", "{at}");
        if let Some(video) = &read.video {
            let index = |dir: &Path, v| sim_recording::playback::read_index(dir, v).unwrap().times().to_vec();
            let said = m.video.as_ref().unwrap_or(video);
            let (old, new) = (index(dir, said), index(&new, video));
            // With both forms there, the reader takes the segments, whose times aren't cut to the WebM's milliseconds.
            let close = if omitted.iter().any(|o| o == "video") { 1_000_000 } else { 1 };
            assert_eq!(old.len(), new.len(), "{at}");
            assert!(old.iter().zip(&new).all(|(a, b)| a.abs_diff(*b) < close), "{at}: {old:?} and {new:?}");
        }
        let sound = |dir: &Path| sim_recording::recording::audio::read_index(dir).unwrap();
        if !omitted.iter().any(|o| o == "audio") {
            assert_eq!(sound(dir), sound(&new), "{at}");
        }

        let held = |dir: &Path| sim_recording::recording::device_state::DeviceStates::read(&dir.join("device_state.jsonl"));
        assert_eq!(held(dir).ok().map(|s| s.rows().to_vec()), held(&new).ok().map(|s| s.rows().to_vec()), "{at}");

        // The manifests differ in what was left out, and nothing else.
        let fold = |m: &Manifest| {
            let mut m = m.clone();
            m.redaction = Default::default();
            m.attachments.clear();
            if name == "client" {
                m.tracks.client.clear();
            }
            // A rebuilt manifest doesn't count what was marked secret, and the bundle does.
            m.tracks.client.iter_mut().for_each(|t| t.redacted_fields = 0);
            m.tracks.extra.retain(|_, v| v.get("file").is_none());
            // A recorder that was killed never counted.
            m.tracks.events.iter_mut().for_each(|t| t.count = 0);
            m.tracks.logs.iter_mut().for_each(|t| t.count = 0);
            m.tracks.network.iter_mut().for_each(|t| t.count = 0);
            // What the bundle found and the recording's manifest didn't say.
            if name == "audio-unsaid" || name == "rebuilt-webm" {
                m.audio = None;
            }
            if name == "partial" || name == "audio-unsaid" {
                m.tracks.perf = None;
            }
            if name == "video-unsaid" {
                m.video = None;
            }
            if name == "lost" {
                (m.video, m.audio, m.tracks.perf) = Default::default();
            }
            serde_json::to_value(&m).unwrap()
        };
        assert_eq!(fold(m), fold(&read), "{at}");
        assert_eq!(read.attachments.len(), if reveal { m.attachments.len() } else { 0 }, "{at}");

        let why = |path: &str| reasons.get(path).and_then(Value::as_str);
        match name.as_str() {
            "audio-pcm" | "audio-kept" | "audio-unsaid" => {
                assert!(after.contains("audio/seg-000000.pcm"), "{at}");
                assert!(answer["warnings"].as_array().unwrap().contains(&json!("audio_unredacted")), "{answer}");
            }
            "rebuilt-webm" => {
                assert_eq!(read.audio.as_ref().map(|a| (a.state, a.codec.as_str())), Some((VideoState::Webm, "opus")), "{at}");
                assert!(answer["warnings"].as_array().unwrap().contains(&json!("audio_unredacted")), "{answer}");
            }
            "audio-both" => assert_eq!(why("audio"), Some("duplicate")),
            "both-video-forms" => assert_eq!(why("video"), Some("duplicate")),
            "webm-not-said" => assert_eq!(why("video.webm"), Some("duplicate")),
            "client" => {
                let names: Vec<_> = read.tracks.client.iter().map(|t| t.name.as_str()).collect();
                assert_eq!(names, ["agent"], "{at}");
                assert_eq!((why("client/steps.jsonl"), why("notes.jsonl")), (Some("missing"), Some("unknown")));
                // Read as a client's, the events would show what was typed.
                let read = rig.call("recording_events", json!({"id": m.id, "track": "client", "source": "events"}));
                assert!(read.unwrap_err().contains("no client track `events`"), "{at}");
                let trace = rig.root.join("trace");
                rig.call("recording_export", json!({"id": m.id, "format": "perfetto", "path": trace.to_str()})).unwrap();
                assert!(!std::fs::read(&trace).unwrap().windows(5).any(|w| w == b"hello"), "{at}");
            }
            "unknown-fields" => assert_eq!(why("future/heart.jsonl"), Some("unknown")),
            "lost" => {
                let missing = ["audio", "video", "perf/samples.jsonl"].map(why);
                assert_eq!((missing, why("notes")), ([Some("missing"); 3], Some("unknown")));
                assert_eq!(read.tracks.network.as_ref().unwrap().dropped, 3, "{at}");
            }
            "fold-duo" if !reveal => assert_eq!(why("attachments/signposts.perfetto-trace"), Some("not_redactable")),
            "segments" | "webm" | "ring-save" | "stock" | "partial" | "transcoding" | "failed" => {
                assert!(omitted.is_empty(), "{omitted:?}")
            }
            _ => {}
        }
    }
}

/// A rebuilt manifest doesn't say that its WebM has sound: the export looks, names it, and warns that nothing redacted it.
#[test]
fn a_rebuilt_webm_recording_exports_with_its_sound_named_and_warned_of() {
    let (rig, mut all) = corpus();
    more_kinds(&rig, &mut all);
    let Entry { m, .. } = all.iter().find(|e| e.name == "rebuilt-webm").unwrap();
    assert!(m.audio.is_none() && m.video.is_some());
    let tar = rig.root.join("out.tar");
    let answer = rig.call("recording_export", json!({"id": m.id, "format": "bundle", "path": tar.to_str()})).unwrap();
    assert!(answer["warnings"].as_array().unwrap().contains(&json!("audio_unredacted")), "{answer}");
}
