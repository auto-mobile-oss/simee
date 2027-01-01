#![allow(clippy::unwrap_used)]

use std::io::Write as _;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use sim_core::platform::Platform;
use sim_core::scratch::Scratch;

use super::*;
use crate::recording::audio::Writer;
use crate::recording::track::{TrackReader, TrackWriter};
use crate::recording::{Attachment, Audio, ClientTrack, Clock, Device, EventsTrack, LogTrack, Origin, OriginKind, PerfTrack, Video};

const DEV: &str = "pixel";
const RATE: u32 = 48_000;
const MS: u64 = 1_000_000;

/// A client that copies a recording by its listing, as docs/design/record-playback.md tells it to.
struct Follower {
    to: PathBuf,
    /// What was copied as growing: such a file is only ever added to.
    grown: BTreeSet<String>,
    /// Every path it was ever told of.
    told: BTreeSet<String>,
    versions: BTreeMap<String, u64>,
}

impl Follower {
    fn new(to: &Path) -> Follower {
        fs::create_dir_all(to).unwrap();
        Follower { to: to.to_owned(), grown: BTreeSet::new(), told: BTreeSet::new(), versions: BTreeMap::new() }
    }

    /// Copies what `listing` offers and isn't here yet; false when something changed under it, so that
    /// the listing is to be asked for again.
    fn copy(&mut self, from: &Path, listing: &Listing) -> bool {
        self.told.extend(listing.files.iter().map(|f| f.path.clone()));
        for gone in &listing.superseded {
            let path = self.to.join(&gone.path);
            let _ = if gone.path.ends_with('/') { fs::remove_dir_all(path) } else { fs::remove_file(path) };
        }
        listing.files.iter().all(|f| self.copy_one(from, f))
    }

    fn copy_one(&mut self, from: &Path, f: &Listed) -> bool {
        let (source, dest) = (from.join(&f.path), self.to.join(&f.path));
        fs::create_dir_all(dest.parent().unwrap()).unwrap();
        if self.versions.insert(f.path.clone(), f.version).is_some_and(|had| had != f.version) {
            let _ = fs::remove_file(&dest);
            self.grown.remove(&f.path);
        }
        let mine = fs::read(&dest).ok();
        if let (Some(mine), Promise::Sealed { sha256, .. }) = (&mine, &f.promise)
            && Sealed::of_bytes("", mine).sha256 == *sha256
        {
            return true;
        }
        let Ok(now) = fs::read(&source) else { return false };
        let new = match &f.promise {
            Promise::Growing => {
                self.grown.insert(f.path.clone());
                assert!(now.len() as u64 >= f.bytes, "{} got shorter than was promised", f.path);
                now[..f.bytes as usize].to_vec()
            }
            Promise::Provisional => now,
            Promise::Sealed { sha256, .. } => {
                // A manifest edited since is sealed again; no other file may differ from its line.
                let same = Sealed::of_bytes("", &now).sha256 == *sha256;
                assert!(same || f.kind == Kind::Manifest, "{} isn't what was sealed", f.path);
                if !same {
                    return false;
                }
                now
            }
        };
        if self.grown.contains(&f.path) {
            assert!(new.starts_with(&mine.unwrap_or_default()), "{} changed what it had promised", f.path);
        }
        fs::write(&dest, new).unwrap();
        true
    }
}

/// Every file under `dir` but the locks and the journal.
fn tree(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    fn add(dir: &Path, prefix: &str, out: &mut BTreeMap<String, Vec<u8>>) {
        for entry in fs::read_dir(dir).unwrap().map(Result::unwrap) {
            let path = format!("{prefix}{}", entry.file_name().to_str().unwrap());
            if entry.file_type().unwrap().is_dir() {
                add(&entry.path(), &format!("{path}/"), out);
            } else if !path.ends_with(".lock") && path != JOURNAL {
                out.insert(path, fs::read(entry.path()).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    add(dir, "", &mut out);
    out
}

/// One box of `bytes` bytes: as much of an fMP4 file as tells a whole one from a cut one.
fn a_box(kind: &[u8; 4], bytes: u32) -> Vec<u8> {
    let mut out = [&bytes.to_be_bytes()[..], kind].concat();
    out.resize(bytes as usize, 7);
    out
}

fn video(state: VideoState) -> Video {
    Video { state, codec: "h264".into(), ..Video::default() }
}

/// A take written by hand, a step at a time.
struct Take {
    store: RecordingStore,
    id: String,
    dir: PathBuf,
    events: Option<TrackWriter>,
    log: Option<TrackWriter>,
    perf: Option<TrackWriter>,
    audio: Option<Writer>,
    steps: u64,
}

impl Take {
    fn new(root: &Path) -> Take {
        let store = RecordingStore::new(root.join("recordings"));
        let device = Device { id: DEV.into(), name: DEV.into(), platform: Some(Platform::Android), ..Device::default() };
        let origin = Origin { kind: OriginKind::Manual, ..Origin::default() };
        let made = store.create(device, origin, Clock::start("CLOCK_MONOTONIC", 0, 1_795_000_000_000_000_000)).unwrap();
        let (id, dir) = (made.manifest.id, made.dir);
        fs::create_dir(dir.join("video")).unwrap();
        fs::write(dir.join("video/init.mp4"), a_box(b"moov", 12)).unwrap();
        fs::write(dir.join("live.lock"), b"").unwrap();
        let open = |file: &str| Some(TrackWriter::open(&dir.join(file)).unwrap());
        let (events, log, perf) = (open("events.jsonl"), open("logs/logcat.jsonl"), open(PERF));
        let audio = Some(Writer::create(&dir, 0, RATE).unwrap());
        store
            .update(DEV, &id, |m| {
                m.video = Some(video(VideoState::Segments));
                m.audio = Some(Audio { state: VideoState::Segments, codec: "pcm".into(), ..Audio::default() });
                m.tracks.events = Some(EventsTrack { file: "events.jsonl".into(), ..EventsTrack::default() });
                m.tracks.logs = vec![LogTrack { source: "logcat".into(), file: "logs/logcat.jsonl".into(), ..LogTrack::default() }];
                m.tracks.perf = Some(PerfTrack { file: PERF.into(), ..PerfTrack::default() });
            })
            .unwrap();
        Take { store, id, dir, events, log, perf, audio, steps: 0 }
    }

    /// Half a second of the recording: a few rows, a sound, and now and then a segment.
    fn step(&mut self) {
        let t = self.steps * 500 * MS;
        for i in 0..20 {
            let t = (t + i * MS) as i64;
            self.events.as_mut().unwrap().append(t, format!("{{\"t\":{t},\"track\":\"input\"}}").as_bytes()).unwrap();
            self.log.as_mut().unwrap().append(t, format!("{{\"t\":{t},\"msg\":\"line {i}\"}}").as_bytes()).unwrap();
        }
        self.perf.as_mut().unwrap().append(t as i64, format!("{{\"t\":{t},\"m\":\"cpu.pct\",\"v\":1.0}}").as_bytes()).unwrap();
        let audio = self.audio.as_mut().unwrap();
        audio.push(t, RATE, &vec![self.steps as i16; RATE as usize], false).unwrap();
        let closed = audio.take_closed();
        self.store.seal(DEV, &self.id, closed).unwrap();
        if self.steps % 4 == 3 {
            fs::write(self.dir.join(format!("video/seg-{:06}.m4s", self.steps / 4)), a_box(b"mdat", 5000)).unwrap();
            self.store.update(DEV, &self.id, |m| m.span.t1_ns = t).unwrap();
        }
        self.steps += 1;
    }

    /// A client's track of these rows, as the manifest names it.
    fn client(&self, name: &str, rows: &[u8]) -> PathBuf {
        let file = format!("client/{name}.jsonl");
        fs::create_dir_all(self.dir.join("client")).unwrap();
        fs::write(self.dir.join(&file), rows).unwrap();
        let entry = ClientTrack { name: name.into(), file: file.clone(), ..ClientTrack::default() };
        self.store.update(DEV, &self.id, |m| m.tracks.client.push(entry)).unwrap();
        self.dir.join(file)
    }

    fn attach(&self, name: &str, bytes: &[u8]) {
        attach(&self.store, &self.id, name, bytes);
    }

    /// The stop as the recorder does it: the tracks closed, the perf track replaced, the manifest
    /// complete, and one more write to it before the files may be called final.
    fn stop(&mut self) {
        let seals = self.finish();
        assert_eq!(self.store.settle(DEV, &self.id).unwrap(), Settled::Busy, "the take has more to write");
        self.store.update(DEV, &self.id, |m| m.warnings.push("late".into())).unwrap();
        drop(seals);
    }

    fn finish(&mut self) -> Unlocking {
        self.close_files();
        let seals = self.store.hold_seals(DEV, &self.id).unwrap().expect("nobody else holds it");
        self.store.update(DEV, &self.id, |m| m.state = State::Complete).unwrap();
        seals
    }

    fn close_files(&mut self) {
        drop((self.events.take(), self.log.take(), self.perf.take()));
        self.audio.take().unwrap().finish().unwrap();
        let path = self.dir.join(PERF);
        let filled = self.dir.join("perf/.fill/samples.jsonl");
        let mut w = TrackWriter::open(&filled).unwrap();
        for t in 0..self.steps * 2 {
            let t = t * 250 * MS;
            w.append(t as i64, format!("{{\"t\":{t},\"m\":\"mem.footprint\",\"v\":2.0}}").as_bytes()).unwrap();
        }
        drop(w);
        fs::remove_file(path.with_extension("idx")).unwrap();
        fs::rename(&filled, &path).unwrap();
        fs::rename(filled.with_extension("idx"), path.with_extension("idx")).unwrap();
        fs::remove_dir_all(self.dir.join("perf/.fill")).unwrap();
    }

    /// The transcode's commit up to its removals, which are [`Self::clear`].
    fn commit(&self) {
        self.rename_webm();
        self.store
            .update(DEV, &self.id, |m| {
                m.audio = Some(Audio::in_webm(m.audio.as_ref()));
                m.video = Some(Video { file: Some(WEBM.into()), ..video(VideoState::Webm) });
            })
            .unwrap();
    }

    fn rename_webm(&self) {
        fs::write(self.dir.join("video.webm.part"), vec![3; 40_000]).unwrap();
        fs::rename(self.dir.join("video.webm.part"), self.dir.join(WEBM)).unwrap();
    }

    fn clear(&self) {
        fs::remove_dir_all(self.dir.join("video")).unwrap();
        fs::remove_dir_all(self.dir.join("audio")).unwrap();
    }

    fn settle(&self) {
        assert_eq!(self.store.settle(DEV, &self.id).unwrap(), Settled::Done);
    }

    fn files(&self) -> Listing {
        self.store.files(DEV, &self.id).unwrap()
    }

    /// The recording is whole, and a copy made from the listing alone is the same bytes.
    fn check_copy(&self, to: &Path) -> Listing {
        let listing = self.files();
        assert!(listing.complete, "{listing:#?}");
        assert!(listing.files.iter().all(|f| matches!(f.promise, Promise::Sealed { .. })), "{listing:#?}");
        assert_eq!(listing.files.last().unwrap().kind, Kind::Manifest);
        let mut follower = Follower::new(to);
        assert!(follower.copy(&self.dir, &listing));
        let listed: Vec<String> = tree(to).into_keys().collect();
        let mut names: Vec<String> = listing.files.iter().map(|f| f.path.clone()).collect();
        names.sort();
        assert_eq!(listed, names);
        for (path, bytes) in tree(to) {
            assert!(fs::read(self.dir.join(&path)).unwrap() == bytes, "{path}");
        }
        listing
    }
}

fn attach(store: &RecordingStore, id: &str, name: &str, bytes: &[u8]) {
    let dir = store.dir(DEV, id).unwrap().join("attachments");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join(".a1.part"), bytes).unwrap();
    let seals = AttachmentSeals::read(&dir, ".a1.part").unwrap();
    store
        .update_sealing(DEV, id, |m| {
            fs::rename(dir.join(".a1.part"), dir.join(name)).unwrap();
            m.attachments.push(Attachment { name: name.into(), path: format!("attachments/{name}"), ..Attachment::default() });
            ((), Some(seals.named(name)))
        })
        .unwrap();
}

fn paths(listing: &Listing) -> Vec<&str> {
    listing.files.iter().map(|f| f.path.as_str()).collect()
}

fn promise<'a>(listing: &'a Listing, path: &str) -> &'a Promise {
    &listing.files.iter().find(|f| f.path == path).unwrap_or_else(|| panic!("no {path} in {:?}", paths(listing))).promise
}

/// The follower runs beside the take, its stop and its transcode, and ends with the same bytes.
#[test]
fn a_follower_copies_a_take_while_it_runs_and_ends_with_the_same_bytes() {
    let root = Scratch::new("files-follow");
    let mut take = Take::new(root.path());
    let (store, id, from) = (take.store.clone(), take.id.clone(), take.dir.clone());
    let copy = root.path().join("copy");
    let written = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let follower = scope.spawn(|| {
            let mut follower = Follower::new(&copy);
            let mut while_live = BTreeSet::new();
            loop {
                let last = written.load(Ordering::SeqCst);
                let listing = store.files(DEV, &id).unwrap();
                if listing.state.is_live() {
                    while_live.extend(listing.files.iter().map(|f| f.path.clone()));
                }
                let copied = follower.copy(&from, &listing);
                if last && copied {
                    assert!(listing.complete, "{listing:#?}");
                    return (follower, while_live);
                }
            }
        });
        for n in 0..40 {
            take.step();
            if n == 20 {
                take.attach("trace.perfetto", &[9; 3000]);
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        take.stop();
        take.settle();
        take.commit();
        take.clear();
        take.settle();
        take.attach("later.hprof", &[4; 100]);
        take.store.update(DEV, &take.id, |m| m.label = Some("kept".into())).unwrap();
        written.store(true, Ordering::SeqCst);
        let (follower, while_live) = follower.join().unwrap();
        for path in
            ["events.jsonl", "events.idx", "logs/logcat.jsonl", PERF, "audio/seg-000000.pcm", "attachments/trace.perfetto", MANIFEST]
        {
            assert!(while_live.contains(path), "{path} wasn't offered while it recorded: {while_live:?}");
        }
        assert!(!follower.told.iter().any(|p| p.starts_with("video/")), "{:?}", follower.told);
        assert!(follower.told.contains(WEBM));
    });
    assert!(tree(&copy) == tree(&take.dir), "{:?} {:?}", tree(&copy).keys(), tree(&take.dir).keys());
}

/// A copy that ends after any number of files opens as a partial recording, its rows readable.
#[test]
fn a_copy_cut_short_opens_as_partial() {
    let root = Scratch::new("files-cut");
    let mut take = Take::new(root.path());
    for _ in 0..12 {
        take.step();
    }
    let listing = take.files();
    let total = listing.files.len();
    assert!(total >= 7, "{listing:#?}");
    for kept in 1..=total {
        let elsewhere = RecordingStore::new(root.path().join(format!("copy-{kept}")));
        let to = elsewhere.dir(DEV, &take.id).unwrap();
        let mut follower = Follower::new(&to);
        let some = Listing { files: listing.files[..kept].to_vec(), ..listing.clone() };
        assert!(follower.copy(&take.dir, &some));
        let recovered = elsewhere.recover(DEV).unwrap();
        assert!(recovered.unreadable.is_empty(), "{recovered:?}");
        let m = elsewhere.open(DEV, &take.id).unwrap().manifest;
        assert_eq!(m.state, State::Partial, "{kept} files");
        // The manifest is offered too, so a whole pass has the device and the clock.
        assert_eq!(m.device.platform, (kept == total).then_some(Platform::Android));
        if paths(&some).contains(&"events.jsonl") {
            let rows = TrackReader::open(&to.join("events.jsonl")).unwrap().range(0, i64::MAX, 10_000, None).unwrap().rows;
            assert!(rows.len() > 20, "{} rows", rows.len());
            assert!(rows.iter().all(|r| r.parse::<Value>().is_ok()));
        }
        assert_eq!(elsewhere.settle(DEV, &take.id).unwrap(), Settled::Done);
    }
}

/// The process dies after any one step, and what a later one finds is made whole.
#[test]
fn a_crash_after_any_step_leaves_what_the_next_settle_completes() {
    type Crash = fn(&mut Take);
    let whole = |take: &mut Take| {
        drop(take.finish());
        take.settle();
        take.commit();
        take.clear();
        take.settle();
    };
    let journal = |take: &Take| take.dir.join(JOURNAL);
    let cut_lines = |path: &Path, drop_last: usize| {
        let text = fs::read_to_string(path).unwrap();
        let lines: Vec<&str> = text.split_inclusive('\n').collect();
        fs::write(path, lines[..lines.len() - drop_last].concat()).unwrap();
    };
    let steps: Vec<(&str, Crash)> = vec![
        ("recording, marked partial", |t| {
            t.close_files();
            t.store.update(DEV, &t.id, |m| (m.state, m.transcode_off) = (State::Partial, true)).unwrap();
        }),
        ("the manifest complete, nothing sealed", |t| {
            drop(t.finish());
            fs::remove_file(t.dir.join(JOURNAL)).unwrap();
            t.commit();
            t.clear();
        }),
        ("a segment closed, its line not written", |t| {
            let line = fs::read_to_string(t.dir.join(JOURNAL)).unwrap();
            fs::write(t.dir.join(JOURNAL), &line[..line.find('\n').unwrap() + 1]).unwrap();
            drop(t.finish());
            t.store.update(DEV, &t.id, |m| m.transcode_off = true).unwrap();
        }),
        ("a line written, its file lost", |t| {
            fs::remove_file(t.dir.join("audio/seg-000001.pcm")).unwrap();
            drop(t.finish());
            t.store.update(DEV, &t.id, |m| m.transcode_off = true).unwrap();
        }),
        ("a line written, its file cut short", |t| {
            fs::write(t.dir.join("audio/seg-000001.pcm"), b"short").unwrap();
            drop(t.finish());
            t.store.update(DEV, &t.id, |m| m.transcode_off = true).unwrap();
        }),
        ("a line torn", |t| {
            drop(t.finish());
            let text = fs::read(t.dir.join(JOURNAL)).unwrap();
            fs::write(t.dir.join(JOURNAL), &text[..text.len() - 20]).unwrap();
            t.store.update(DEV, &t.id, |m| m.transcode_off = true).unwrap();
        }),
        ("the WebM renamed, the manifest still transcoding; the transcode then fails", |t| {
            drop(t.finish());
            t.settle();
            t.rename_webm();
            t.store.update(DEV, &t.id, |m| m.video = Some(video(VideoState::Transcoding))).unwrap();
            t.settle();
            assert!(!t.files().complete && !paths(&t.files()).contains(&WEBM));
            t.store.update(DEV, &t.id, |m| m.video = Some(video(VideoState::Failed))).unwrap();
        }),
        ("the manifest says webm, the segments still there", |t| {
            drop(t.finish());
            t.settle();
            t.commit();
        }),
        ("the segments gone, the WebM not sealed", |t| {
            drop(t.finish());
            t.settle();
            t.commit();
            t.clear();
        }),
    ];
    let root = Scratch::new("files-crash");
    for (n, (what, crash)) in steps.into_iter().enumerate() {
        let base = root.path().join(n.to_string());
        let mut take = Take::new(&base);
        for _ in 0..12 {
            take.step();
        }
        crash(&mut take);
        let before = take.files();
        assert!(!before.complete, "{what}: {before:#?}");
        take.settle();
        let after = take.check_copy(&base.join("copy"));
        let webm = paths(&after).contains(&WEBM);
        let expected = |p: &str| if webm { !p.starts_with("video/") && !p.starts_with("audio/") } else { p != WEBM };
        let there: Vec<String> = tree(&take.dir).into_keys().filter(|p| expected(p)).collect();
        assert_eq!(tree(&base.join("copy")).into_keys().collect::<Vec<_>>(), there, "{what}");
    }

    // The WebM sealed and the manifest not, and a manifest changed with no line for it.
    let base = root.path().join("end");
    let mut take = Take::new(&base);
    take.step();
    whole(&mut take);
    assert!(take.files().complete);
    cut_lines(&journal(&take), 1);
    assert!(!take.files().complete);
    take.settle();
    take.check_copy(&base.join("a"));
    let lines = fs::read(journal(&take)).unwrap();
    take.store.update(DEV, &take.id, |m| m.keep = !m.keep).unwrap();
    assert!(take.files().complete, "an edit seals the manifest again");
    fs::write(journal(&take), lines).unwrap();
    assert!(!take.files().complete, "the line is another manifest's");
    take.settle();
    take.check_copy(&base.join("b"));

    // A power loss that took the end of a sealed file: it isn't offered as what its line says.
    fs::write(take.dir.join("events.jsonl"), b"").unwrap();
    let cut = take.files();
    assert!(!cut.complete && !paths(&cut).contains(&"events.jsonl"), "{cut:#?}");
    take.settle();
    let mended = take.check_copy(&base.join("c"));
    assert!(mended.files.iter().any(|f| f.path == "events.jsonl" && f.version > 0), "it isn't what was copied: {mended:#?}");
}

/// By what the file is, not by its name or its size: on Windows too. Then the one that took its place is opened.
#[test]
fn a_file_replaced_before_it_is_opened_is_looked_at_again() {
    let root = Scratch::new("files-replaced");
    let dir = root.path();
    let (read, n) = (|mut f: File| io::read_to_string(&mut f).unwrap(), std::cell::Cell::new(0));
    fs::write(dir.join("a.jsonl"), b"0\n").unwrap();
    let replace = |times: u32| {
        n.set(n.get() + 1);
        if n.get() <= times {
            fs::write(dir.join("b.jsonl"), format!("{}\n", n.get())).unwrap();
            // The one before stays, under another name: its number isn't given to the next.
            fs::rename(dir.join("a.jsonl"), dir.join(format!("was-{}.jsonl", n.get()))).unwrap();
            fs::rename(dir.join("b.jsonl"), dir.join("a.jsonl")).unwrap();
        }
    };
    assert_eq!(read(open_own_after(dir, "a.jsonl", || replace(3)).unwrap()), "3\n");
    assert_eq!(n.get(), 4, "three were replaced, and the fourth look held");
    // One that never holds still is refused in the end.
    n.set(0);
    assert_eq!(open_own_after(dir, "a.jsonl", || replace(u32::MAX)).unwrap_err().kind(), io::ErrorKind::InvalidInput);
    assert_eq!(n.get(), LOOKS);
}

/// A link put in between is followed by the open, and seen by the next look.
#[cfg(unix)]
#[test]
fn a_link_put_in_before_the_open_is_refused() {
    let root = Scratch::new("files-link-between");
    let (dir, outside) = (root.path().join("dir"), root.path().join("outside"));
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("a.jsonl"), b"ours\n").unwrap();
    fs::write(&outside, b"theirs\n").unwrap();
    let mut looks = 0;
    let link = || {
        looks += 1;
        fs::remove_file(dir.join("a.jsonl")).unwrap();
        sim_core::hostfs::symlink(&outside, &dir.join("a.jsonl")).unwrap();
    };
    assert_eq!(open_own_after(&dir, "a.jsonl", link).unwrap_err().kind(), io::ErrorKind::InvalidInput);
    assert_eq!(looks, 1);
}

/// `hold.json` and the journal are replaced whole while others read them without a lock: that is no damage.
#[test]
fn a_file_that_a_writer_keeps_replacing_reads_as_one_of_its_versions() {
    let root = Scratch::new("files-writer");
    let dir = root.path();
    let path = dir.join("hold.json");
    let version = |n: u32| format!("{{\"n\":{n}}}");
    fs::write(&path, version(0)).unwrap();
    let done = AtomicBool::new(false);
    std::thread::scope(|s| {
        let writer = s.spawn(|| {
            let mut n = 0;
            while !done.load(Ordering::SeqCst) {
                n += 1;
                // Windows may refuse a rename onto a file that is being read.
                let _ = replace_file(&path, version(n).as_bytes());
            }
            n
        });
        let read = || -> Result<(), String> {
            for _ in 0..3000 {
                match open_own(dir, "hold.json") {
                    Ok(f) => {
                        let text = io::read_to_string(f).map_err(|e| e.to_string())?;
                        serde_json::from_str::<Value>(&text).map_err(|e| format!("{text:?}: {e}"))?;
                    }
                    // Windows says so while the old file goes (`hostfs::retry_denied`).
                    Err(e) if cfg!(windows) && e.kind() == io::ErrorKind::PermissionDenied => {}
                    Err(e) => return Err(e.to_string()),
                }
            }
            Ok(())
        };
        let result = read();
        done.store(true, Ordering::SeqCst);
        assert!(writer.join().unwrap() > 0);
        result.unwrap();
    });
}

/// No name in the directory or the journal leads out of the recording, or is written through.
#[cfg(unix)]
#[test]
fn links_and_names_that_leave_the_recording_are_neither_listed_nor_followed() {
    use sim_core::hostfs::symlink;
    let root = Scratch::new("files-links");
    let mut take = Take::new(root.path());
    take.step();
    take.attach("a", b"a");
    let outside = root.path().join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("secret.jsonl"), b"{\"t\":1}\n").unwrap();
    symlink(&outside.join("secret.jsonl"), &take.dir.join("logs/linked.jsonl")).unwrap();
    symlink(&outside, &take.dir.join("client")).unwrap();
    symlink(&outside.join("secret.jsonl"), &take.dir.join("attachments/linked")).unwrap();
    let links = ["attachments/linked", "client", "logs/linked.jsonl"];
    let live = take.files();
    assert_eq!(live.skipped, links);
    assert!(!paths(&live).iter().any(|p| links.contains(p) || p.starts_with("client")), "{live:#?}");

    drop(take.finish());
    take.store.update(DEV, &take.id, |m| m.transcode_off = true).unwrap();
    take.settle();
    let sealed = take.check_copy(&root.path().join("copy"));
    assert_eq!(sealed.skipped, links);
    assert!(!paths(&sealed).iter().any(|p| links.contains(p) || p.starts_with("client")), "{sealed:#?}");

    // A journal naming files elsewhere is damaged: nothing in it counts, and it is started over.
    let journal = take.dir.join(JOURNAL);
    let sha = Sealed::of_bytes("", b"{\"t\":1}\n").sha256;
    for path in ["../../../outside/secret.jsonl", "/etc/passwd", "logs/../../x", "logs//x", "logs\\x", ""] {
        let line = json!({"seq": 100_000, "path": path, "kind": "log", "bytes": 8, "sha256": sha});
        let mut text = fs::read_to_string(&journal).unwrap();
        text.push_str(&format!("{line}\n"));
        fs::write(&journal, text).unwrap();
        let listing = take.files();
        assert!(!listing.complete && listing.files.iter().all(|f| !matches!(f.promise, Promise::Sealed { .. })), "{path:?}");
        take.settle();
        let listing = take.files();
        assert!(listing.complete && listing.cursor > 100_000, "{path:?}: {}", listing.cursor);
    }

    // The journal itself a link: replaced, and what it named isn't touched.
    fs::write(outside.join("theirs"), b"{\"seq\":5}\n").unwrap();
    fs::remove_file(&journal).unwrap();
    symlink(&outside.join("theirs"), &journal).unwrap();
    take.attach("b", b"b");
    take.settle();
    assert!(take.files().complete);
    assert_eq!(fs::read(outside.join("theirs")).unwrap(), b"{\"seq\":5}\n");
}

/// A journal that can't be written costs the recording nothing, and is made up for later.
#[test]
fn a_journal_that_cannot_be_written_stops_nothing_and_is_made_up_for() {
    let root = Scratch::new("files-unwritable");
    let mut take = Take::new(root.path());
    take.step();
    fs::create_dir(take.dir.join(JOURNAL)).unwrap();
    fs::write(take.dir.join(JOURNAL).join("in the way"), b"").unwrap();
    assert!(take.store.seal(DEV, &take.id, vec![Sealed::of_bytes("audio/seg-000000.pcm", b"")]).is_err());
    take.attach("a", b"a");
    drop(take.finish());
    take.store.update(DEV, &take.id, |m| m.transcode_off = true).unwrap();
    assert!(take.store.settle(DEV, &take.id).is_err());
    let listing = take.files();
    assert!(!listing.complete, "{listing:#?}");
    assert_eq!(take.store.open(DEV, &take.id).unwrap().manifest.attachments.len(), 1);
    fs::remove_dir_all(take.dir.join(JOURNAL)).unwrap();
    take.settle();
    take.check_copy(&root.path().join("copy"));
}

/// `SIMEE_TEST_FULL_DISK`: a directory on a small file system of its own, which this fills (#5615).
#[test]
#[ignore = "fills the file system it is given: scripts/check-volumes.sh"]
fn a_really_full_disk_leaves_a_journal_that_goes_on() {
    let full = PathBuf::from(std::env::var_os("SIMEE_TEST_FULL_DISK").unwrap());
    let store = RecordingStore::new(full.join("recordings"));
    let clock = Clock::start("CLOCK_MONOTONIC", 0, 1_795_000_000_000_000_000);
    let made = store.create(Device { id: DEV.into(), ..Device::default() }, Origin::default(), clock).unwrap();
    let id = made.manifest.id;
    fs::create_dir(made.dir.join("audio")).unwrap();
    let mut seqs = 0u64;
    let mut segment = || {
        let path = format!("audio/seg-{seqs:06}.pcm");
        seqs += 1;
        Sealed::of_bytes(&path, b"")
    };
    // As they are before the disk fills: empty files, whose lines are what takes the space.
    let one = segment();
    fs::write(made.dir.join(&one.path), b"").unwrap();
    store.seal(DEV, &id, vec![one]).unwrap();
    let ballast = sim_core::scratch::Ballast::fill(&full, 1 << 20);
    let mut added = 1;
    let error = loop {
        match store.seal(DEV, &id, (0..50).map(|_| segment()).collect()) {
            Ok(()) => added += 50,
            Err(e) => break e,
        }
        assert!(added < 1_000_000, "it never filled");
    };
    assert_eq!(error.kind(), io::ErrorKind::StorageFull);
    let journal = Journal::read(&made.dir).unwrap();
    assert!(!journal.damaged);
    assert!(journal.sealed.len() >= added, "{} of {added} lines", journal.sealed.len());
    drop(ballast);
    store.seal(DEV, &id, vec![segment()]).unwrap();
    assert!(!Journal::read(&made.dir).unwrap().damaged);
    store.update(DEV, &id, |m| m.state = State::Partial).unwrap();
    assert_eq!(store.settle(DEV, &id).unwrap(), Settled::Done);
    let listing = store.files(DEV, &id).unwrap();
    assert!(listing.complete);
    assert_eq!(paths(&listing), ["audio/seg-000000.pcm", MANIFEST], "the lines without a file are taken back");
    store.delete(DEV, &id).unwrap();
}

/// A recording from before this change has no journal; the first settle gives it one.
#[test]
fn a_recording_from_before_the_journal_is_sealed_when_first_asked_for() {
    for (state, off, complete) in [
        (VideoState::Webm, false, true),
        (VideoState::Failed, false, true),
        (VideoState::Segments, true, true),
        (VideoState::Segments, false, false),
        (VideoState::Transcoding, false, false),
    ] {
        let root = Scratch::new("files-old");
        let mut take = Take::new(root.path());
        take.step();
        take.close_files();
        fs::create_dir_all(take.dir.join("attachments/trace.xctrace/.meta")).unwrap();
        fs::write(take.dir.join("attachments/trace.xctrace/.meta/a.part"), b"an attachment's own").unwrap();
        fs::create_dir(take.dir.join("stock")).unwrap();
        fs::write(take.dir.join("stock/0.mp4"), b"a work file").unwrap();
        if state == VideoState::Webm {
            take.commit();
            take.clear();
        }
        let set = |m: &mut Manifest| {
            m.state = State::Complete;
            m.transcode_off = off;
            m.video.as_mut().unwrap().state = state;
        };
        take.store.update(DEV, &take.id, set).unwrap();
        let _ = fs::remove_file(take.dir.join(JOURNAL));

        let first = take.files();
        assert!(!first.complete && first.cursor == 0, "{state:?}: {first:#?}");
        assert_eq!(*promise(&first, "events.jsonl"), Promise::Growing);
        take.settle();
        let listing = take.files();
        assert_eq!(listing.complete, complete, "{state:?} {off}: {listing:#?}");
        let names = paths(&listing);
        assert!(names.contains(&"attachments/trace.xctrace/.meta/a.part"), "{names:?}");
        assert!(!names.iter().any(|p| p.starts_with("stock") || p.ends_with(".lock") || *p == JOURNAL), "{names:?}");
        assert!(matches!(promise(&listing, PERF), Promise::Sealed { .. }));
        assert_eq!(names.contains(&"video/init.mp4"), complete && state != VideoState::Webm, "{state:?}: {names:?}");
        assert_eq!(names.contains(&WEBM), state == VideoState::Webm);
        if complete {
            take.check_copy(&root.path().join("copy"));
        } else {
            assert_eq!(*promise(&listing, MANIFEST), Promise::Provisional);
        }
        // Again: nothing to add.
        take.settle();
        assert_eq!(take.files(), listing);
    }
}

/// What a running recording promises, and doesn't.
#[test]
fn a_running_recording_says_what_it_can_and_no_more() {
    let root = Scratch::new("files-live");
    let mut take = Take::new(root.path());
    for _ in 0..12 {
        take.step();
    }
    // A row being written: its line isn't there yet.
    let events = take.dir.join("events.jsonl");
    let whole = fs::metadata(&events).unwrap().len();
    let mut torn = fs::read(&events).unwrap();
    torn.extend_from_slice(b"{\"t\":99");
    fs::write(&events, torn).unwrap();
    assert_eq!(take.store.settle(DEV, &take.id).unwrap(), Settled::Live);
    let live = take.files();
    let row = live.files.iter().find(|f| f.path == "events.jsonl").unwrap();
    assert_eq!((row.bytes, &row.promise, row.kind), (whole, &Promise::Growing, Kind::Track));
    assert_eq!(*promise(&live, "audio/index.jsonl"), Promise::Growing);
    assert!(matches!(promise(&live, "audio/seg-000001.pcm"), Promise::Sealed { .. }));
    assert_eq!((promise(&live, PERF), promise(&live, MANIFEST)), (&Promise::Provisional, &Promise::Provisional));
    let names = paths(&live);
    // The open segment, the video, and an index that goes with a file to be replaced.
    for not_yet in ["audio/seg-000003.pcm", "video/init.mp4", "video/seg-000000.m4s", "perf/samples.idx", "live.lock"] {
        assert!(!names.contains(&not_yet), "{not_yet}: {names:?}");
    }
}

/// Segments that nothing will replace are offered as they are sealed, and only then.
#[test]
fn a_running_recording_without_a_transcode_offers_its_sealed_segments() {
    let root = Scratch::new("files-live-video");
    let mut take = Take::new(root.path());
    for _ in 0..8 {
        take.step();
    }
    fs::write(take.dir.join("video/index.jsonl"), b"{\"seq\":0}\n{\"se").unwrap();
    let first = "video/seg-000000.m4s";
    take.store.seal(DEV, &take.id, vec![Sealed::of_bytes(first, &a_box(b"mdat", 5000))]).unwrap();
    let video = |take: &Take| paths(&take.files()).into_iter().filter(|p| p.starts_with("video/")).map(str::to_owned).collect::<Vec<_>>();
    assert_eq!(video(&take), [""; 0], "a transcode may replace them");
    take.store.update(DEV, &take.id, |m| m.transcode_off = true).unwrap();
    assert_eq!(video(&take), ["video/index.jsonl", first], "the others aren't sealed");
    let live = take.files();
    assert_eq!((promise(&live, "video/index.jsonl"), live.complete), (&Promise::Growing, false));
    assert!(take.store.open_listed(DEV, &take.id, first).unwrap().is_some());
    assert!(take.store.open_listed(DEV, &take.id, "video/seg-000001.m4s").unwrap().is_none());
}

/// A manifest made again doesn't know what the take was asked for; the journal knows what was promised.
#[test]
fn a_rebuilt_manifest_keeps_sealed_segments_from_a_transcode() {
    for (sealed, damaged) in [(false, false), (true, false), (true, true)] {
        let root = Scratch::new("files-rebuilt");
        let mut take = Take::new(root.path());
        for _ in 0..4 {
            take.step();
        }
        if sealed {
            take.store.seal(DEV, &take.id, vec![Sealed::of_bytes("video/seg-000000.m4s", &a_box(b"mdat", 5000))]).unwrap();
        }
        if damaged {
            let text = fs::read(take.dir.join(JOURNAL)).unwrap();
            fs::write(take.dir.join(JOURNAL), [b"garbage\n".to_vec(), text].concat()).unwrap();
        }
        fs::remove_file(take.dir.join(MANIFEST)).unwrap();
        assert_eq!(take.store.recover(DEV).unwrap().rebuilt, [take.id.clone()]);
        let m = take.store.open(DEV, &take.id).unwrap().manifest;
        assert_eq!((m.transcode_off, crate::recording::queue::is_pending(&m)), (sealed, !sealed), "{sealed} {damaged}");
    }
}

/// A cursor from a journal that was lost still finds everything newer than it.
#[test]
fn a_segment_cut_short_is_never_sealed_and_a_lost_index_costs_no_whole_one() {
    let line = |seq: u32, init: &str| format!("{{\"seq\":{seq}{init}}}\n");
    let good = line(0, "") + &line(1, ",\"init\":\"init-000001.mp4\"");
    let (whole, cut) = (
        ["init-000001.mp4", "init.mp4", "seg-000000.m4s", "seg-000001.m4s", "seg-000003.m4s"],
        ["init-000002.mp4", "seg-000002.m4s", "seg-000004.m4s"],
    );
    // Once the recording has ended the segments' own boxes say which are whole, whatever is left of the index.
    let cases = [
        ("good", Some(good.clone())),
        ("torn at the end", Some(good.clone() + "{\"seq\":2,\"t")),
        ("naming a cut one", Some(good.clone() + &line(2, ",\"init\":\"init-000002.mp4\""))),
        ("damaged", Some(line(0, "") + "{\"seq\":1,{\"seq\":2}\n")),
        ("only the first line", Some(line(0, ""))),
        ("empty", Some(String::new())),
        ("NULs", Some("\0".repeat(good.len()))),
        ("missing", None),
    ];
    for (what, index) in cases {
        let root = Scratch::new("files-cut");
        let mut take = Take::new(root.path());
        take.step();
        let put = |name: &str, bytes: &[u8]| fs::write(take.dir.join("video").join(name), bytes).unwrap();
        put("init-000001.mp4", &a_box(b"moov", 12));
        put("seg-000000.m4s", &a_box(b"mdat", 50));
        put("seg-000001.m4s", &[a_box(b"moof", 20), a_box(b"mdat", 50)].concat());
        // Written whole, but for its line.
        put("seg-000003.m4s", &a_box(b"mdat", 50));
        put(cut[0], &a_box(b"moov", 12)[..7]);
        put(cut[1], &[a_box(b"moof", 20), a_box(b"mdat", 50)[..30].to_vec()].concat());
        put(cut[2], &[0; 50]);
        if let Some(index) = index {
            put("index.jsonl", index.as_bytes());
        }
        take.store.update(DEV, &take.id, |m| m.transcode_off = true).unwrap();
        let live = take.store.files(DEV, &take.id).unwrap();
        let sealed = live.files.iter().any(|f| f.path.starts_with("video/") && matches!(f.promise, Promise::Sealed { .. }));
        assert!(!sealed && live.skipped.is_empty(), "{what}: while it records only a seal lists one: {live:?}");
        take.store.update(DEV, &take.id, |m| m.state = State::Partial).unwrap();
        for settled in [false, true] {
            if settled {
                assert_eq!(take.store.settle(DEV, &take.id).unwrap(), Settled::Done);
            }
            let listing = take.store.files(DEV, &take.id).unwrap();
            let skipped = cut.map(|n| format!("video/{n}")).to_vec();
            assert_eq!((listing.complete, &listing.skipped), (settled, &skipped), "{what}");
            let want = whole.map(|n| format!("video/{n}")).to_vec();
            let listed: Vec<_> = paths(&listing).into_iter().filter(|p| p.starts_with("video/") && !p.ends_with(".jsonl")).collect();
            assert_eq!(listed, if settled { want } else { Vec::new() }, "{what}");
        }
    }
}

#[test]
fn a_damaged_journal_is_started_over_past_every_old_cursor() {
    let root = Scratch::new("files-damaged");
    let mut take = Take::new(root.path());
    for _ in 0..12 {
        take.step();
    }
    drop(take.finish());
    take.store.update(DEV, &take.id, |m| m.transcode_off = true).unwrap();
    take.settle();
    let old = take.files();
    let journal = take.dir.join(JOURNAL);
    let len = fs::metadata(&journal).unwrap().len() as usize;
    for damage in [vec![0; len], [b"garbage\n".to_vec(), fs::read(&journal).unwrap()].concat(), {
        let text = fs::read_to_string(&journal).unwrap();
        // The last line again: `seq` goes back.
        format!("{text}{}\n", text.lines().next().unwrap()).into_bytes()
    }] {
        fs::write(&journal, [damage, b"\n".to_vec()].concat()).unwrap();
        // An attachment meets it first, or the settle does.
        take.settle();
        let new = take.files();
        assert!(new.complete);
        assert_eq!(paths(&new), paths(&old));
        assert!(new.files.iter().all(|f| matches!(f.promise, Promise::Sealed { seq, .. } if seq > old.cursor)), "{new:#?}");
    }
}

/// A client's track may be replaced whole (#6296). Whatever the size of the new one, and whether the old
/// one was sealed or still offered as growing, a follower takes it for another file.
#[test]
fn a_replaced_track_is_another_version_and_never_a_longer_one() {
    let row = |n: u32| format!("{{\"t\":{n},\"kind\":\"point\"}}\n");
    let old = [row(1), row(2)].concat();
    for (what, new) in [("as long", [row(3), row(4)].concat()), ("longer", [row(3), row(4), row(5)].concat()), ("shorter", row(6))] {
        for sealed in [true, false] {
            let root = Scratch::new("files-replaced");
            let mut take = Take::new(root.path());
            take.step();
            let file = take.client("steps", old.as_bytes());
            fs::write(file.with_extension("idx"), [0; 16]).unwrap();
            let live = take.files();
            assert_eq!(*promise(&live, "client/steps.jsonl"), Promise::Growing);
            assert!(!paths(&live).contains(&"client/steps.idx"));
            let copy = root.path().join("copy");
            let mut follower = Follower::new(&copy);
            assert!(follower.copy(&take.dir, &live));
            drop(take.finish());
            take.store.update(DEV, &take.id, |m| m.transcode_off = true).unwrap();
            if sealed {
                take.settle();
                assert!(follower.copy(&take.dir, &take.files()));
            }
            let before = take.files();
            let version = |l: &Listing| l.files.iter().find(|f| f.path == "client/steps.jsonl").unwrap().version;

            // The same count of rows leaves the manifest's bytes as they were.
            let replace = |_: &mut Manifest| {
                withdraw(&take.dir, "client/steps.jsonl").unwrap();
                fs::write(take.dir.join("client/.new.jsonl"), &new).unwrap();
                fs::rename(take.dir.join("client/.new.jsonl"), &file).unwrap();
            };
            take.store.update(DEV, &take.id, replace).unwrap();
            let after = take.files();
            assert!(!after.complete, "{what}: {after:#?}");
            assert!(version(&after) > version(&before), "{what}");
            assert!(follower.copy(&take.dir, &after));
            assert_eq!(fs::read_to_string(copy.join("client/steps.jsonl")).unwrap(), new, "{what}, sealed: {sealed}");
            take.settle();
            let done = take.check_copy(&root.path().join("whole"));
            assert_eq!(version(&done), version(&after), "sealing it doesn't make it another file");
        }
    }
}

/// A file replaced while a settle was reading it isn't sealed as what it was.
#[test]
fn a_file_replaced_while_it_was_read_isnt_sealed_as_the_old_one() {
    let root = Scratch::new("files-raced");
    let mut take = Take::new(root.path());
    take.step();
    take.client("steps", b"{\"t\":1}\n");
    drop(take.finish());
    let seen = Journal::read(&take.dir).unwrap();
    let read = ["client/steps.jsonl", "events.jsonl"].map(|p| seal_file(&take.dir, p).unwrap());
    take.store
        .update(DEV, &take.id, |_| {
            withdraw(&take.dir, "client/steps.jsonl").unwrap();
            fs::write(take.dir.join("client/steps.jsonl"), b"{\"t\":2}\n").unwrap();
        })
        .unwrap();
    assert!(!note_read(&take.dir, &seen, read.to_vec()).unwrap());
    let listing = take.files();
    assert_eq!(*promise(&listing, "client/steps.jsonl"), Promise::Growing);
    assert!(matches!(promise(&listing, "events.jsonl"), Promise::Sealed { .. }));
}

/// #6298: a settle that comes between a replacement's `withdraw` and its rename waits for the new file: it
/// would find the journal as it is after the one, and the file as it was before the other.
#[test]
fn a_settle_between_a_withdraw_and_its_rename_waits_for_the_new_file() {
    let root = Scratch::new("files-between");
    let mut take = Take::new(root.path());
    take.step();
    let file = take.client("steps", b"{\"t\":1}\n");
    drop(take.finish());
    take.store.update(DEV, &take.id, |m| m.video = Some(video(VideoState::Failed))).unwrap();
    take.settle();
    let (withdrawn, wait) = std::sync::mpsc::channel();
    std::thread::scope(|s| {
        s.spawn(|| {
            let replace = |_: &mut Manifest| {
                withdraw(&take.dir, "client/steps.jsonl").unwrap();
                withdrawn.send(()).unwrap();
                std::thread::sleep(std::time::Duration::from_millis(500));
                fs::write(&file, b"{\"t\":2}\n").unwrap();
            };
            take.store.update(DEV, &take.id, replace).unwrap();
        });
        wait.recv().unwrap();
        // The pass itself: `settle` would wait at its start for the same lock.
        settle_once(&take.dir).unwrap();
    });
    take.settle();
    let listing = take.files();
    assert!(listing.complete);
    let Promise::Sealed { sha256, .. } = promise(&listing, "client/steps.jsonl") else { panic!("{listing:#?}") };
    assert_eq!(*sha256, Sealed::of_bytes("", b"{\"t\":2}\n").sha256);
}

/// #6298: a file replaced after a pass was done with it, whose own settle found the seal lock taken, is
/// noticed also when the manifest is the same to the byte.
#[test]
fn a_file_replaced_behind_a_pass_makes_the_settle_go_on() {
    let root = Scratch::new("files-behind");
    let mut take = Take::new(root.path());
    take.step();
    let file = take.client("steps", b"{\"t\":1}\n");
    drop(take.finish());
    let pass = settle_once(&take.dir).unwrap().unwrap();
    assert!(pass.still_holds(&take.dir).unwrap());
    let replace = |_: &mut Manifest| {
        withdraw(&take.dir, "client/steps.jsonl").unwrap();
        fs::write(&file, b"{\"t\":2}\n").unwrap();
    };
    take.store.update(DEV, &take.id, replace).unwrap();
    assert_eq!(fs::read(take.dir.join(MANIFEST)).unwrap(), pass.manifest);
    assert!(!pass.still_holds(&take.dir).unwrap());
}

/// A row being written, or taken back after a full disk, is never counted: the length is read under the
/// lock a client's rows are written under.
#[test]
fn a_tracks_length_is_read_under_the_manifests_lock() {
    let root = Scratch::new("files-locked");
    let take = Take::new(root.path());
    let file = take.client("steps", b"{\"t\":1}\n");
    let (cut, stop) = (AtomicBool::new(false), AtomicBool::new(false));
    std::thread::scope(|scope| {
        scope.spawn(|| {
            while !stop.load(Ordering::SeqCst) {
                take.store
                    .update(DEV, &take.id, |_| {
                        fs::write(&file, b"{\"t\":1}\n{\"t\":2}\n").unwrap();
                        std::thread::sleep(std::time::Duration::from_millis(5));
                        File::options().write(true).open(&file).unwrap().set_len(8).unwrap();
                    })
                    .unwrap();
                cut.store(true, Ordering::SeqCst);
            }
        });
        let lengths: BTreeSet<u64> =
            (0..100).map(|_| take.files().files.iter().find(|f| f.path == "client/steps.jsonl").unwrap().bytes).collect();
        stop.store(true, Ordering::SeqCst);
        assert_eq!(lengths, BTreeSet::from([8]));
    });
    assert!(cut.load(Ordering::SeqCst));
}

/// A delete lets go of the lock with the manifest gone and the directory still there. Whoever waited for the
/// lock leaves nothing in it: a new file would keep the directory, and `recover` make a recording of it.
#[test]
fn a_seal_that_waited_for_a_delete_leaves_nothing_behind() {
    let root = Scratch::new("files-deleted");
    let mut take = Take::new(root.path());
    take.step();
    drop(take.finish());
    let seen = Journal::read(&take.dir).unwrap();
    let sealed = vec![seal_file(&take.dir, "events.jsonl").unwrap()];
    for entry in fs::read_dir(&take.dir).unwrap().map(Result::unwrap).filter(|e| e.file_name() != "manifest.lock") {
        if entry.file_type().unwrap().is_dir() {
            fs::remove_dir_all(entry.path()).unwrap();
        } else {
            fs::remove_file(entry.path()).unwrap();
        }
    }
    let gone = |r: io::Result<()>| assert_eq!(r.unwrap_err().kind(), io::ErrorKind::NotFound);
    gone(take.store.seal(DEV, &take.id, sealed.clone()));
    gone(note_read(&take.dir, &seen, sealed).map(drop));
    gone(take.store.settle(DEV, &take.id).map(drop));
    let left: Vec<_> = fs::read_dir(&take.dir).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(left, ["manifest.lock"]);
}

/// A client's rows whose manifest couldn't be written are taken back after the lock is let go: until the
/// manifest names the track, nobody is told of them.
#[test]
fn a_track_the_manifest_does_not_name_is_not_offered() {
    let root = Scratch::new("files-unnamed");
    let mut take = Take::new(root.path());
    take.step();
    take.client("steps", b"{\"t\":1}\n");
    fs::write(take.dir.join("client/other.jsonl"), b"{\"t\":1}\n").unwrap();
    let live = take.files();
    assert_eq!(*promise(&live, "client/steps.jsonl"), Promise::Growing);
    assert!(!paths(&live).contains(&"client/other.jsonl"), "{live:#?}");
}

/// #6298: a retry that got the sound in renames its WebM before it writes the manifest. A settle between
/// the two, or after a crash there, doesn't call the older manifest the recording's last.
#[test]
fn a_new_webm_with_the_older_manifest_is_not_complete() {
    let root = Scratch::new("files-swap");
    let mut take = Take::new(root.path());
    take.step();
    drop(take.finish());
    fs::write(take.dir.join(WEBM), b"no sound").unwrap();
    let says = |bytes: u64| {
        let change = |m: &mut Manifest| m.video = Some(Video { bytes, ..video(VideoState::Webm) });
        take.store.update(DEV, &take.id, change).unwrap();
    };
    says(8);
    take.settle();
    assert!(take.files().complete);
    let swap = |_: &mut Manifest| withdraw(&take.dir, WEBM).and_then(|()| fs::write(take.dir.join(WEBM), b"with sound"));
    take.store.update(DEV, &take.id, swap).unwrap().unwrap();
    take.settle();
    let between = take.files();
    assert!(!between.complete && *promise(&between, MANIFEST) == Promise::Provisional, "{between:#?}");
    says(10);
    take.settle();
    assert!(take.files().complete);
}

/// #6298: a file nobody can read doesn't keep the recording open for ever: the listing names it, once, and
/// it is sealed when it can be read again.
#[cfg(unix)]
#[test]
fn a_file_that_cannot_be_read_is_named_and_not_waited_for() {
    use std::os::unix::fs::PermissionsExt as _;
    let chmod = |path: &Path, mode| fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    let root = Scratch::new("files-unreadable");
    let mut take = Take::new(root.path());
    take.step();
    drop(take.finish());
    take.store.update(DEV, &take.id, |m| m.video = Some(video(VideoState::Failed))).unwrap();
    let (audio, bad) = (take.dir.join("audio"), take.dir.join("audio/extra.pcm"));
    fs::write(&bad, b"sound").unwrap();
    chmod(&bad, 0);
    if File::open(&bad).is_ok() {
        return; // root reads everything
    }
    take.settle();
    let listing = take.files();
    assert!(listing.complete && !paths(&listing).contains(&"audio/extra.pcm"), "{listing:#?}");
    assert_eq!(listing.unreadable, ["audio/extra.pcm"]);
    take.settle();
    assert_eq!(take.files(), listing, "said once");

    chmod(&bad, 0o600);
    take.settle();
    let whole = take.files();
    assert!(whole.complete && whole.unreadable.is_empty() && whole.cursor > listing.cursor);
    assert!(matches!(promise(&whole, "audio/extra.pcm"), Promise::Sealed { .. }));

    chmod(&audio, 0);
    take.settle();
    let shut = take.files();
    chmod(&audio, 0o700);
    assert!(shut.complete, "{shut:#?}");
    assert_eq!(shut.unreadable, ["audio/"]);
    take.settle();
    assert_eq!(paths(&take.files()), paths(&whole));
}

fn read(opened: OpenedFile) -> Vec<u8> {
    let mut bytes = Vec::new();
    opened.file.take(opened.bytes).read_to_end(&mut bytes).unwrap();
    bytes
}

/// What a server opens for a player is what the listing names, no more of it, and with another tag once
/// it is another file.
#[test]
fn a_listed_file_opens_as_it_is_listed() {
    let root = Scratch::new("files-open");
    let mut take = Take::new(root.path());
    (0..6).for_each(|_| take.step());
    let open = |take: &Take, path: &str| take.store.open_listed(DEV, &take.id, path).unwrap();
    // While it records only what is sealed.
    let sound = "audio/seg-000000.pcm";
    assert!(matches!(promise(&take.store.files(DEV, &take.id).unwrap(), sound), Promise::Sealed { .. }));
    assert_eq!(read(open(&take, sound).unwrap()), fs::read(take.dir.join(sound)).unwrap());
    for path in ["events.jsonl", "manifest.json", "video/init.mp4", "live.lock", "../x", ""] {
        assert!(open(&take, path).is_none(), "{path}");
    }
    take.stop();
    // Not settled: a track is as long as its whole lines, and the manifest may be replaced.
    fs::OpenOptions::new().append(true).open(take.dir.join("events.jsonl")).unwrap().write_all(b"{\"t\":").unwrap();
    let rows = read(open(&take, "events.jsonl").unwrap());
    assert!(rows.ends_with(b"}\n") && rows.len() as u64 + 5 == fs::metadata(take.dir.join("events.jsonl")).unwrap().len());
    let before = open(&take, "manifest.json").unwrap();
    take.store.update(DEV, &take.id, |m| m.label = Some("a longer one".into())).unwrap();
    let after = open(&take, "manifest.json").unwrap();
    assert_ne!(before.tag, after.tag);
    assert_eq!(read(after), fs::read(take.dir.join("manifest.json")).unwrap());
    assert!(!read(before).windows(12).any(|w| w == b"a longer one"), "the one that was opened");
    // Sealed: its checksum. One that isn't what its line says is nobody's to read.
    take.settle();
    let Promise::Sealed { sha256, .. } = promise(&take.store.files(DEV, &take.id).unwrap(), sound).clone() else { panic!("sealed") };
    assert_eq!(open(&take, sound).unwrap().tag, sha256);
    fs::write(take.dir.join(sound), b"cut").unwrap();
    assert!(open(&take, sound).is_none());
    fs::remove_dir_all(&take.dir).unwrap();
    assert!(open(&take, "manifest.json").is_none(), "deleted");
}

/// A file put in another's place after the listing said what it is: the listing is read again.
#[test]
fn a_file_replaced_between_the_listing_and_the_open_is_the_new_one_or_none() {
    let root = Scratch::new("files-swap");
    let mut take = Take::new(root.path());
    (0..6).for_each(|_| take.step());
    take.stop();
    take.settle();
    let path = "logs/logcat.jsonl";
    let file = take.dir.join(path);
    // As long as the old one, so the size doesn't tell.
    let mut new = fs::read(&file).unwrap();
    let digit = new.iter().rposition(u8::is_ascii_digit).unwrap();
    new[digit] = if new[digit] == b'7' { b'8' } else { b'7' };
    let old = take.store.open_listed(DEV, &take.id, path).unwrap().unwrap();
    let mut swaps = 0;
    let mut swap = || {
        if swaps == 0 {
            withdraw(&take.dir, path).unwrap();
            fs::write(root.path().join("new"), &new).unwrap();
            fs::rename(root.path().join("new"), &file).unwrap();
        }
        swaps += 1;
    };
    let got = take.store.open_listed_after(DEV, &take.id, path, &mut swap).unwrap().unwrap();
    assert_ne!(got.tag, old.tag);
    assert_eq!((read(got), swaps), (new.clone(), 2));
    assert_ne!(read(old), new, "the one opened before");
    // Gone, or a link to a file elsewhere.
    #[cfg(unix)]
    {
        fs::write(root.path().join("elsewhere"), &new).unwrap();
        let mut link = || {
            let _ = fs::remove_file(&file);
            sim_core::hostfs::symlink(&root.path().join("elsewhere"), &file).unwrap();
        };
        assert!(take.store.open_listed_after(DEV, &take.id, path, &mut link).unwrap().is_none());
        fs::remove_file(&file).unwrap();
        fs::write(&file, &new).unwrap();
    }
    let mut remove = || drop(fs::remove_file(&file));
    assert!(take.store.open_listed_after(DEV, &take.id, path, &mut remove).unwrap().is_none());
}

/// What a request of a long recording's file costs, which lists it twice:
/// `cargo test --release -p simee-recording --lib -- --ignored --nocapture what_an_open_costs`.
#[test]
#[ignore = "a measurement"]
fn what_an_open_costs() {
    let root = Scratch::new("files-cost");
    let mut take = Take::new(root.path());
    take.step();
    take.stop();
    // An hour of segments, 4 s each.
    for (dir, ext) in [("video", "m4s"), ("audio", "pcm")] {
        fs::create_dir_all(take.dir.join(dir)).unwrap();
        (0..900).for_each(|n| fs::write(take.dir.join(format!("{dir}/seg-{n:06}.{ext}")), a_box(b"mdat", 8)).unwrap());
    }
    take.store.update(DEV, &take.id, |m| m.video = Some(video(VideoState::Failed))).unwrap();
    take.settle();
    let listed = take.store.files(DEV, &take.id).unwrap().files.len();
    let path = "audio/seg-000500.pcm";
    let mut times: Vec<_> = (0..200)
        .map(|_| {
            let begun = std::time::Instant::now();
            take.store.open_listed(DEV, &take.id, path).unwrap().unwrap();
            begun.elapsed()
        })
        .collect();
    times.sort();
    println!("{listed} files: median {:?}, p95 {:?}", times[100], times[190]);
}
