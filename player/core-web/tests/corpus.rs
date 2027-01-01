//! The committed recordings through this crate as a page reads them, and `player/test/corpus.json`: what the native
//! build and the readers of files make of each. `player/test/built/core.test.mjs` compares the wasm module with it.
//!
//! `SIMEE_UPDATE_GOLDEN=1 cargo test -p simee-player-core-web --test corpus` writes the file anew.

#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use core_web::fault::Fault;
use core_web::recording::Recording;
use core_web::timeline::Timeline;
use core_web::video::Video;
use serde_json::{Value, json};
use sim_recording::recording::Manifest;
use sim_recording::recording::device_state::DeviceStates;
use sim_recording::{fmp4_read, playback, webm};

type Files = BTreeMap<String, Vec<u8>>;

const KINDS: [&str; 5] = ["missing", "format", "version", "limit", "changed"];

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../crates/sim-recording/testdata/recordings/v1")
}

fn names() -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(root()).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    names.sort();
    assert!(names.len() >= 13);
    names
}

fn files(name: &str) -> Files {
    fn walk(root: &Path, at: &Path, out: &mut Files) {
        for e in fs::read_dir(at).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                walk(root, &p, out);
            } else {
                let parts: Vec<_> = p.strip_prefix(root).unwrap().iter().map(|c| c.to_str().unwrap()).collect();
                out.insert(parts.join("/"), fs::read(&p).unwrap());
            }
        }
    }
    let mut out = Files::new();
    walk(&root().join(name), &root().join(name), &mut out);
    out
}

fn parsed(text: &str) -> Value {
    serde_json::from_str(text).unwrap()
}

/// FNV-1a of 32 bits: a few lines in JavaScript too.
struct Sum(u32);

impl Sum {
    fn new() -> Sum {
        Sum(0x811c_9dc5)
    }

    fn add(&mut self, bytes: &[u8]) {
        for b in bytes {
            self.0 = (self.0 ^ u32::from(*b)).wrapping_mul(0x0100_0193);
        }
    }

    fn of(bytes: &[u8]) -> u32 {
        let mut sum = Sum::new();
        sum.add(bytes);
        sum.0
    }
}

/// Reads the tracks, `piece` bytes at a time.
fn read(files: &Files, piece: usize) -> Result<Recording, Fault> {
    let mut r = Recording::new(&files["manifest.json"])?;
    for (i, file) in parsed(&r.files()).as_array().unwrap().iter().enumerate() {
        let Some(bytes) = files.get(file["path"].as_str().unwrap()) else { continue };
        for (n, part) in bytes.chunks(piece).enumerate() {
            r.feed(i, (n * piece) as u64, part)?;
        }
        r.end(i)?;
    }
    r.finish()?;
    Ok(r)
}

/// Fetches what there is more of, after an update too: every file is tried, and the first error is returned.
fn read_on(r: &mut Recording, files: &Files) -> Result<(), Fault> {
    let mut first = Ok(());
    for (i, file) in parsed(&r.files()).as_array().unwrap().iter().enumerate() {
        let Some(bytes) = files.get(file["path"].as_str().unwrap()) else { continue };
        let have = file["have"].as_u64().unwrap() as usize;
        let fed = r.feed(i, have as u64, bytes.get(have..).unwrap_or_default()).and_then(|()| r.end(i));
        first = first.and(fed);
    }
    first.and(r.finish())
}

/// Every lane and its rows.
fn all_rows(r: &Recording) -> Vec<String> {
    let mut out = vec![r.lanes()];
    for lane in parsed(&r.lanes()).as_array().unwrap() {
        let lane = lane["name"].as_str().unwrap();
        out.extend((0..r.count(lane).unwrap()).map(|i| r.row(lane, i).unwrap().unwrap()));
    }
    out
}

/// Fetches what a video needs.
fn fetch(v: &mut Video, files: &Files) -> Result<(), Fault> {
    for need in parsed(&v.need()).as_array().unwrap() {
        let name = need["file"].as_str().unwrap();
        let missing = || Fault { kind: "missing", file: Some(name.to_owned()), reason: name.to_owned() };
        let all = files.get(name).ok_or_else(missing)?;
        let start = need["start"].as_u64().unwrap();
        let end = need["end"].as_u64().map_or(all.len(), |e| all.len().min(e as usize));
        v.feed(name, start, &all[(start as usize).min(end)..end], all.len() as u64)?;
    }
    Ok(())
}

fn ask(v: &mut Video, files: &Files, question: impl Fn(&mut Video) -> Vec<f64>) -> Result<Vec<f64>, Fault> {
    for _ in 0..1_000 {
        let found = question(v);
        if !found.is_empty() || v.need() == "[]" {
            return Ok(found);
        }
        fetch(v, files)?;
    }
    panic!("it asks for ever");
}

fn open(r: &Recording, files: &Files, form: &str) -> Result<Video, Fault> {
    let mut v = Video::new(r, Some(form))?;
    for _ in 0..100 {
        if v.open()? {
            return Ok(v);
        }
        fetch(&mut v, files)?;
    }
    panic!("it never opens");
}

/// `[frames, keyframes, sum]` of the video's frames: each its time, whether it is a keyframe, and its bytes.
fn frames(all: impl Iterator<Item = (u64, bool, Vec<u8>)>) -> Value {
    let (mut count, mut keys, mut sum) = (0, 0, Sum::new());
    for (t_ns, keyframe, bytes) in all {
        count += 1;
        keys += u32::from(keyframe);
        sum.add(format!("{t_ns} {} {}\n", u8::from(keyframe), bytes.len()).as_bytes());
        sum.add(&bytes);
    }
    json!([count, keys, sum.0])
}

/// The same by the readers of files.
fn frames_of_files(name: &str, files: &Files, form: &str) -> Value {
    let m = Manifest::parse(&files["manifest.json"]).unwrap();
    let video = m.video.as_ref().unwrap();
    if form == "webm" {
        let file = &files["video.webm"];
        let blocks = webm::video_blocks(std::io::Cursor::new(file)).unwrap();
        let index = playback::webm_index(&blocks.iter().map(|b| (b.pts_ns, b.keyframe)).collect::<Vec<_>>(), video.offset_ns);
        let data = |b: &webm::VideoBlock| file[b.offset as usize..][..b.len as usize].to_vec();
        return frames(blocks.iter().zip(index.times()).map(|(b, t)| (*t, b.keyframe, data(b))));
    }
    let index = playback::read_index(&root().join(name), video).unwrap();
    frames((0..index.len()).map(|i| {
        let f = index.get(i).unwrap();
        let playback::Loc::Segment { seq, sample } = f.loc else { panic!("{f:?}") };
        let media = &files[&format!("video/seg-{seq:06}.m4s")];
        let s = fmp4_read::read_segment(media).unwrap().samples[sample];
        (index.times()[i], f.keyframe, media[s.offset..s.offset + s.size].to_vec())
    }))
}

fn forms(files: &Files) -> Vec<&'static str> {
    [("video.webm", "webm"), ("video/index.jsonl", "segments")]
        .into_iter()
        .filter(|(f, _)| files.contains_key(*f))
        .map(|(_, form)| form)
        .collect()
}

fn walk(v: &mut Video, files: &Files) -> Result<Value, Fault> {
    let mut all = Vec::new();
    let mut next = ask(v, files, |v| v.frame_at(0))?;
    // Several frames may be at 0, and the last of them is on screen.
    if let Some(f) = next.get_mut(1) {
        *f = 0.0;
    }
    while !next.is_empty() {
        let (chunk, frame) = (next[0] as usize, next[1] as usize);
        let (offset, len) = (next[4] as usize, next[5] as usize);
        all.push((next[2] as u64, next[3] == 1.0, files[&v.file(chunk).unwrap()][offset..][..len].to_vec()));
        next = ask(v, files, |v| v.next(chunk, frame))?;
    }
    Ok(frames(all.into_iter()))
}

const WIDTH: f32 = 800.0;

/// What the wasm module must say too.
fn report(name: &str, files: &Files) -> Value {
    let r = read(files, usize::MAX).unwrap();
    let mut lanes = serde_json::Map::new();
    for lane in parsed(&r.lanes()).as_array().unwrap() {
        let lane = lane["name"].as_str().unwrap();
        let mut sum = Sum::new();
        let count = r.count(lane).unwrap();
        (0..count).for_each(|i| sum.add(r.row(lane, i).unwrap().unwrap().as_bytes()));
        if count > 0 {
            lanes.insert(lane.to_owned(), json!([count, sum.0]));
        }
    }
    let mut video = serde_json::Map::new();
    for form in forms(files) {
        let theirs = frames_of_files(name, files, form);
        let mut v = open(&r, files, form).unwrap();
        assert_eq!(walk(&mut v, files).unwrap(), theirs, "{name} {form}");
        video.insert(form.to_owned(), theirs);
    }
    // How the device was held, by the reader of the file.
    let file = root().join(name).join("device_state.jsonl");
    let states = if file.exists() { DeviceStates::read(&file).unwrap() } else { DeviceStates::default() };
    let duration = r.cursor().duration_ns();
    let mut held = Sum::new();
    for i in 0..=50 {
        let t = duration / 50 * i;
        let mine = r.state_at(t);
        assert_eq!(mine.get(1).copied().filter(|a| !a.is_nan()), states.at(t as i64).and_then(|s| s.state.angle), "{name} at {t}");
        mine.iter().for_each(|n| held.add(&n.to_le_bytes()));
    }
    let mut t = Timeline::new(&r, WIDTH);
    let (numbers, over) = (t.draw(&r), t.draw_over(&r, Some(100.0)));
    let bytes = |numbers: &[f32]| Sum::of(&numbers.iter().flat_map(|n| n.to_le_bytes()).collect::<Vec<_>>());
    let mut hits = Sum::new();
    for y in (0..t.height(&r) as u32).step_by(5) {
        for x in (0..WIDTH as u32).step_by(9) {
            hits.add(t.hit(&r, x as f32, y as f32).unwrap_or_default().as_bytes());
        }
    }
    json!({
        "info": Sum::of(r.info().as_bytes()), "durationNs": duration, "lanes": lanes, "video": video, "held": held.0,
        "drawing": [numbers.len(), bytes(&numbers)], "over": bytes(&over), "texts": Sum::of(t.texts().as_bytes()), "hits": hits.0,
    })
}

#[test]
fn the_committed_recordings_read_as_their_files_do() {
    let mut all = serde_json::Map::new();
    for name in names() {
        let files = files(&name);
        all.insert(name.clone(), report(&name, &files));
        let pieces = read(&files, 7).unwrap();
        let whole = read(&files, usize::MAX).unwrap();
        assert_eq!((pieces.lanes(), pieces.files(), pieces.info()), (whole.lanes(), whole.files(), whole.info()), "{name}");
    }
    let lines: Vec<_> = all.iter().map(|(name, r)| format!("  {}: {r}", json!(name))).collect();
    let text = format!("{{\n{}\n}}\n", lines.join(",\n"));
    let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("../test/corpus.json");
    if std::env::var_os("SIMEE_UPDATE_GOLDEN").is_some() {
        fs::write(&file, &text).unwrap();
    }
    let committed = fs::read_to_string(&file).unwrap().replace("\r\n", "\n");
    assert!(committed == text, "player/test/corpus.json is of other recordings or another reader: SIMEE_UPDATE_GOLDEN=1 writes it anew");
}

/// Everything a page asks of a recording, whatever is in its files.
fn use_all(files: &Files) -> Result<(), Fault> {
    let mut r = Recording::new(&files["manifest.json"])?;
    for _ in 0..2 {
        for (i, file) in parsed(&r.files()).as_array().unwrap().iter().enumerate() {
            let Some(bytes) = files.get(file["path"].as_str().unwrap()) else { continue };
            let have = file["have"].as_u64().unwrap();
            r.feed(i, have, &bytes[have as usize..])?;
            r.end(i)?;
        }
        r.finish()?;
        let end = r.cursor().duration_ns();
        for lane in parsed(&r.lanes()).as_array().unwrap() {
            let lane = lane["name"].as_str().unwrap();
            for i in (0..r.count(lane)?).step_by(7) {
                parsed(&r.row(lane, i)?.unwrap());
            }
            r.nearest(lane, end)?;
        }
        let mut t = Timeline::new(&r, 300.0);
        for at in [0, end / 2, end, u64::MAX] {
            r.state_at(at);
            r.picture_at(at);
            r.glass_at("inner", at);
            r.seek(at);
            t.view_mut().zoom(1e3, 299.0);
            t.reveal(at);
            t.draw(&r);
            t.draw_over(&r, Some(3.0));
            (0..100).for_each(|y| drop(t.hit(&r, 150.0, y as f32 * 3.0)));
        }
        r.update(&files["manifest.json"])?;
    }
    for form in ["webm", "segments"] {
        let Ok(mut v) = open(&r, files, form) else { continue };
        if let Ok(f) = ask(&mut v, files, |v| v.frame_at(1_500_000_000))
            && !f.is_empty()
        {
            let _ = ask(&mut v, files, |v| v.keyframe_of(f[0] as usize, f[1] as usize));
            v.config(f[6] as usize);
            v.description(f[6] as usize);
        }
        walk(&mut v, files)?;
    }
    Ok(())
}

/// Numbers below another, the same ones at each run.
fn numbers() -> impl FnMut(usize) -> usize {
    let mut seed = 0x2545_f491_4f6c_dd1du64;
    move |n| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % n.max(1) as u64) as usize
    }
}

/// Cuts a file off, or writes something else in some places.
fn damage(bytes: &mut Vec<u8>, round: usize, below: &mut impl FnMut(usize) -> usize) {
    if round.is_multiple_of(3) {
        bytes.truncate(below(bytes.len()));
        return;
    }
    for _ in 0..=below(4) {
        let at = below(bytes.len());
        if let Some(b) = bytes.get_mut(at) {
            *b = below(256) as u8;
        }
    }
}

#[test]
fn a_file_that_is_damaged_between_two_updates_costs_no_more_than_itself() {
    let mut below = numbers();
    let mut refused = 0;
    for name in ["fold-duo", "webm"] {
        let whole = files(name);
        let want = all_rows(&read(&whole, usize::MAX).unwrap());
        let paths: Vec<_> =
            whole.keys().filter(|p| p.ends_with(".json") || p.ends_with(".jsonl") || p.starts_with("att")).cloned().collect();
        for round in 0..200 {
            // Half of a file is there at first.
            let mut early = whole.clone();
            let cut = early.get_mut(&paths[below(paths.len())]).unwrap();
            if cut != &whole["manifest.json"] {
                cut.truncate(cut.len() / 2);
            }
            let mut r = Recording::new(&early["manifest.json"]).unwrap();
            read_on(&mut r, &early).unwrap();

            let mut damaged = whole.clone();
            let path = &paths[below(paths.len())];
            damage(damaged.get_mut(path).unwrap(), round, &mut below);
            let read = r.update(&damaged["manifest.json"]).and_then(|()| read_on(&mut r, &damaged));
            if let Err(fault) = read {
                assert!(KINDS.contains(&fault.kind) && !fault.reason.is_empty(), "{fault:?}");
                refused += 1;
            }
            all_rows(&r);
            Timeline::new(&r, 300.0).draw(&r);

            // And whole again: a page that starts each file anew has what a new one has.
            if r.update(&whole["manifest.json"]).is_err() {
                continue; // it is another recording's now
            }
            for (i, file) in parsed(&r.files()).as_array().unwrap().iter().enumerate() {
                r.feed(i, 0, &whole[file["path"].as_str().unwrap()]).unwrap();
                r.end(i).unwrap();
            }
            r.finish().unwrap();
            assert!(all_rows(&r) == want, "{name}, {path} at {round}");
        }
    }
    assert!(refused > 10, "{refused}");
}

#[test]
fn signposts_stay_until_their_trace_is_there_again() {
    let files = files("fold-duo");
    let mut r = read(&files, usize::MAX).unwrap();
    let rows = all_rows(&r);
    let at = |r: &Recording| {
        let listed = parsed(&r.files());
        listed.as_array().unwrap().iter().position(|f| f["path"].as_str().unwrap().starts_with("attachments/")).unwrap()
    };
    let i = at(&r);
    let trace = &files[parsed(&r.files())[i]["path"].as_str().unwrap()];
    let count = r.count("signposts").unwrap();
    assert!(count > 0);
    // Nothing of it, some of it, and some of it twice: how much of its start comes each time.
    for pieces in [&[][..], &[50], &[50, 20]] {
        r.update(&files["manifest.json"]).unwrap();
        for upto in pieces {
            r.feed(i, 0, &trace[..*upto]).unwrap();
        }
        r.finish().unwrap();
        assert!(all_rows(&r) == rows, "{pieces:?}");
    }
    r.update(&files["manifest.json"]).unwrap();
    r.feed(i, 0, &trace[..50]).unwrap();
    r.feed(i, 0, trace).unwrap();
    r.end(i).unwrap();
    r.finish().unwrap();
    assert!(all_rows(&r) == rows, "once, not twice");
    // It is something else now, and too large after an update as before one.
    r.update(&files["manifest.json"]).unwrap();
    r.feed(i, 0, b"nothing").unwrap();
    r.end(i).unwrap();
    r.finish().unwrap();
    assert_eq!((r.count("signposts"), &parsed(&r.files())[i]["problem"]["code"]), (Ok(0), &json!("format")));
    r.update(&files["manifest.json"]).unwrap();
    r.feed(i, 0, &vec![0; (32 << 20) + 1]).unwrap();
    r.end(i).unwrap();
    r.finish().unwrap();
    assert_eq!(parsed(&r.files())[i]["problem"]["code"], "limit");
    assert_eq!(r.count("input").unwrap(), read(&files, usize::MAX).unwrap().count("input").unwrap());
}

#[test]
fn damaged_recordings_are_faults_or_play_and_never_panic() {
    let mut below = numbers();
    let (start, mut refused) = (Instant::now(), 0);
    for name in ["fold-duo", "segments", "both-video-forms"] {
        let whole = files(name);
        let paths: Vec<_> = whole.keys().cloned().collect();
        for round in 0..300 {
            let mut files = whole.clone();
            damage(files.get_mut(&paths[below(paths.len())]).unwrap(), round, &mut below);
            if let Err(fault) = use_all(&files) {
                assert!(KINDS.contains(&fault.kind) && !fault.reason.is_empty(), "{fault:?}");
                refused += 1;
            }
        }
    }
    assert!(refused > 50, "{refused}");
    assert!(start.elapsed().as_secs() < 120, "{:?}", start.elapsed());
}
