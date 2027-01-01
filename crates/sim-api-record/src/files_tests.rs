//! `recording_files`, `recording_hold` and `recording_release` (#6298), on takes of both paths and on
//! recordings written by hand.

#![allow(clippy::unwrap_used)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};

use sim_core::scratch::Scratch;
use sim_encode::pacing::Pacing;
use sim_encode::stream::{AccessUnit, Controls, Flow};
use sim_recording::recording::files::Sealed;
use sim_recording::recording::{Manifest, State, Video, VideoState};

use super::segments::Segmenter;
use super::stock::{Running, Screen};
use super::tests::CountingMedia;
use super::*;

/// The screen of a stock take that records until the test ends.
struct Endless;

impl Screen for Endless {
    fn spawn(&self, _: &[String]) -> Result<Box<dyn Running>, String> {
        Ok(Box::new(Endless))
    }
    fn interrupt(&self, _: &str) -> Result<(), String> {
        Ok(())
    }
    fn pull(&self, _: &str, _: &Path) -> Result<(), String> {
        Err("nothing to pull".into())
    }
    fn remove(&self, _: &str) {}
}

impl Running for Endless {
    fn exited(&mut self) -> Result<bool, String> {
        Ok(false)
    }
    fn wait(&mut self) {}
}

fn pixel(_: &Value, _: bool) -> Result<Target, String> {
    Ok(Target {
        platform: Platform::Android,
        name: "pixel".into(),
        udid: "pixel".into(),
        state: DeviceState::Booted,
        avd_dir: None,
        screen: Some((96, 160)),
        set: None,
        external: false,
    })
}

struct Rig {
    rec: Arc<Recorders>,
    root: Scratch,
}

impl Rig {
    fn new() -> Rig {
        Rig::with(CountingMedia::default())
    }

    fn with(media: impl Media + 'static) -> Rig {
        let root = Scratch::new("simee-recording-files");
        Rig { rec: recorders_with(&root, media), root }
    }

    fn call(&self, method: &str, p: Value) -> Result<Value, String> {
        self.rec.call(method, &p, &mut pixel)
    }

    fn files(&self, id: &str, since: u64) -> Value {
        self.call("recording_files", json!({"id": id, "since": since})).unwrap()
    }

    fn start(&self, p: Value) -> (Value, String, PathBuf) {
        let mut params = json!({"device": "pixel", "backend": "native", "logs": false, "lease_s": 0});
        params.as_object_mut().unwrap().extend(p.as_object().unwrap().clone());
        let started = self.call("record_start", params).unwrap();
        let (id, dir) = (started["id"].as_str().unwrap().to_owned(), PathBuf::from(started["dir"].as_str().unwrap()));
        (started, id, dir)
    }

    /// A recording with a manifest of `state` and no files: nobody records it.
    fn made(&self, state: State) -> (String, PathBuf) {
        let device = Device { id: "pixel".into(), name: "pixel".into(), ..Device::default() };
        let clock = RecordingClock::start("CLOCK_MONOTONIC", 1_000_000_000, 1_700_000_000_000_000_000);
        let made = self.rec.store.create(device, Origin::default(), clock).unwrap();
        self.rec.store.update("pixel", &made.manifest.id, |m| m.state = state).unwrap();
        (made.manifest.id, made.dir)
    }
}

fn recorders(root: &Scratch) -> Arc<Recorders> {
    recorders_with(root, CountingMedia::default())
}

fn recorders_with(root: &Path, media: impl Media + 'static) -> Arc<Recorders> {
    let rec = Recorders::new(
        root.join("recordings"),
        Arc::new(crate::stream::SystemClock),
        Arc::new(media),
        Arc::new(Hubs::new()),
        Arc::new(pixel),
    );
    rec.set_ffmpeg(|| Ok(PathBuf::from("ffmpeg")));
    rec.set_screens(Arc::new(|_| Ok(Box::new(Endless))));
    rec
}

fn paths(answer: &Value) -> Vec<&str> {
    answer["files"].as_array().unwrap().iter().map(|f| f["path"].as_str().unwrap()).collect()
}

fn sha256(bytes: &[u8]) -> String {
    Sealed::of_bytes("", bytes).sha256
}

/// The copy loop of docs/recording-format.md, "Copying a recording", from the answers alone.
struct Copy {
    from: PathBuf,
    to: PathBuf,
    cursor: u64,
    versions: BTreeMap<String, u64>,
}

impl Copy {
    fn new(from: &Path, to: &Path) -> Copy {
        Copy { from: from.to_owned(), to: to.to_owned(), cursor: 0, versions: BTreeMap::new() }
    }

    /// Takes one answer in; whether the copy is whole now.
    fn take(&mut self, answer: &Value) -> bool {
        for gone in answer["superseded"].as_array().unwrap() {
            let path = self.to.join(gone["path"].as_str().unwrap());
            let _ = if path.is_dir() { fs::remove_dir_all(path) } else { fs::remove_file(path) };
        }
        let mut whole = true;
        for f in answer["files"].as_array().unwrap() {
            let path = f["path"].as_str().unwrap();
            assert!(!path.starts_with('/') && !path.contains(".."), "{path}");
            let (to, version) = (self.to.join(path), f["version"].as_u64().unwrap());
            fs::create_dir_all(to.parent().unwrap()).unwrap();
            if self.versions.insert(path.to_owned(), version).is_some_and(|had| had != version) {
                let _ = fs::remove_file(&to);
            }
            let bytes = usize::try_from(f["bytes"].as_u64().unwrap()).unwrap();
            let source = fs::read(self.from.join(path)).unwrap();
            let had = fs::read(&to).unwrap_or_default();
            match f["promise"].as_str().unwrap() {
                "sealed" => {
                    // Only the manifest may be edited after its seal: the next answer has it.
                    if sha256(&source) != f["sha256"].as_str().unwrap() {
                        assert_eq!(path, "manifest.json");
                        whole = false;
                        continue;
                    }
                    assert_eq!(source.len(), bytes);
                    fs::write(&to, &source).unwrap();
                }
                "growing" => {
                    assert!(source[..bytes].starts_with(&had), "{path} changed what it had promised");
                    fs::write(&to, &source[..bytes]).unwrap();
                }
                other => {
                    assert_eq!(other, "provisional");
                    fs::write(&to, &source).unwrap();
                }
            }
        }
        self.cursor = answer["cursor"].as_u64().unwrap();
        whole && answer["final"] == json!(true)
    }
}

/// What a recording is made of: every file but simee's own bookkeeping.
fn tree(root: &Path) -> BTreeMap<String, Vec<u8>> {
    fn add(root: &Path, dir: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        for entry in fs::read_dir(dir).unwrap().map(Result::unwrap) {
            let path = entry.path();
            let name = path.strip_prefix(root).unwrap().components().map(|c| c.as_os_str().to_str().unwrap()).collect::<Vec<_>>().join("/");
            if path.is_dir() {
                add(root, &path, out);
            } else if !name.ends_with(".lock") && !["files.jsonl", "hold.json"].contains(&name.as_str()) {
                out.insert(name, fs::read(&path).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    add(root, root, &mut out);
    out
}

#[test]
fn a_client_that_follows_a_take_ends_with_the_whole_recording() {
    let rig = Rig::new();
    let (_, id, dir) = rig.start(json!({"video": {"transcode": "off"}}));
    let to = rig.root.join("copy");
    let mut copy = Copy::new(&dir, &to);
    for n in 0..5 {
        rig.call("record_mark", json!({"id": id, "label": format!("m{n}")})).unwrap();
        let answer = rig.files(&id, copy.cursor);
        assert_eq!((&answer["state"], &answer["final"]), (&json!("recording"), &json!(false)), "{answer}");
        assert!(!copy.take(&answer));
    }
    let marks = fs::read_to_string(to.join("events.jsonl")).unwrap();
    assert!(marks.contains("m0") && marks.contains("m4"), "the events came while it recorded: {marks}");
    rig.call("record_stop", json!({"id": id})).unwrap();
    let done = Instant::now() + Duration::from_secs(20);
    while !copy.take(&rig.call("recording_files", json!({"id": id, "since": copy.cursor, "wait_ms": 2_000})).unwrap()) {
        assert!(Instant::now() < done, "it never became final");
    }
    assert_eq!(tree(&dir), tree(&to));
    assert!(tree(&to).keys().any(|p| p.starts_with("video/seg-")), "the segments are the final form without a transcode");
    // Nothing is left to tell, and a wait for more doesn't last.
    let asked = Instant::now();
    let again = rig.call("recording_files", json!({"id": id, "since": copy.cursor, "wait_ms": 30_000})).unwrap();
    assert!(asked.elapsed() < Duration::from_secs(10) && again["final"] == json!(true), "{again}");
    assert_eq!((&again["files"], &again["cursor"]), (&json!([]), &json!(copy.cursor)));
    assert_eq!(rig.call("record_status", json!({"id": id})).unwrap()["files_cursor"], json!(copy.cursor));
    assert_eq!(rig.call("recording", json!({"id": id})).unwrap()["files_cursor"], json!(copy.cursor));
    // An edit afterwards is news again.
    rig.call("recording", json!({"id": id, "label": "named"})).unwrap();
    let edited = rig.files(&id, copy.cursor);
    assert_eq!((paths(&edited), &edited["final"]), (vec!["manifest.json"], &json!(true)));
}

#[test]
fn it_is_not_final_until_the_video_is() {
    let rig = Rig::new();
    let (id, dir) = rig.made(State::Recording);
    fs::create_dir(dir.join("video")).unwrap();
    fs::write(dir.join("video/seg-000000.m4s"), b"segment").unwrap();
    fs::write(dir.join("events.jsonl"), b"{\"t\":1}\n").unwrap();
    let video = |state| Some(Video { state, codec: "h264".into(), ..Video::default() });
    rig.rec
        .store
        .update("pixel", &id, |m| {
            m.state = State::Complete;
            m.video = video(VideoState::Segments);
        })
        .unwrap();
    let waiting = rig.files(&id, 0);
    assert_eq!((paths(&waiting), &waiting["final"]), (vec!["events.jsonl", "manifest.json"], &json!(false)), "{waiting}");
    assert_eq!((&waiting["files"][0]["promise"], &waiting["files"][1]["promise"]), (&json!("sealed"), &json!("provisional")));
    let cursor = waiting["cursor"].as_u64().unwrap();
    // The transcode, in another process, while a call waits.
    let store = rig.rec.store.clone();
    let answer = std::thread::scope(|s| {
        s.spawn(|| {
            std::thread::sleep(Duration::from_millis(300));
            fs::write(dir.join("video.webm"), b"webm").unwrap();
            store.update("pixel", &id, |m| m.video = video(VideoState::Webm)).unwrap();
        });
        rig.call("recording_files", json!({"id": id, "since": cursor, "wait_ms": 30_000})).unwrap()
    });
    assert_eq!((paths(&answer), &answer["final"]), (vec!["video.webm", "manifest.json"], &json!(true)), "{answer}");
    assert_eq!(answer["files"][0]["sha256"], json!(sha256(b"webm")));
}

#[test]
fn a_wait_ends_with_another_process_seal_or_its_time() {
    let rig = Rig::new();
    let (_, id, dir) = rig.start(json!({}));
    let cursor = rig.files(&id, 0)["cursor"].as_u64().unwrap();
    let asked = Instant::now();
    let none = rig.call("recording_files", json!({"id": id, "since": cursor, "wait_ms": 400})).unwrap();
    assert!(asked.elapsed() >= Duration::from_millis(400), "{:?}", asked.elapsed());
    assert_eq!((&none["cursor"], &none["final"]), (&json!(cursor), &json!(false)));
    let other = recorders(&rig.root);
    let answer = std::thread::scope(|s| {
        s.spawn(|| {
            std::thread::sleep(Duration::from_millis(300));
            fs::create_dir_all(dir.join("attachments")).unwrap();
            fs::write(dir.join("attachments/a.txt"), b"hello").unwrap();
            other.store.seal("pixel", &id, vec![Sealed::of_bytes("attachments/a.txt", b"hello")]).unwrap();
        });
        rig.call("recording_files", json!({"id": id, "since": cursor, "wait_ms": 30_000})).unwrap()
    });
    assert!(paths(&answer).contains(&"attachments/a.txt"), "{answer}");
    assert!(answer["cursor"].as_u64().unwrap() > cursor);
    rig.rec.stop_all();
}

#[test]
fn a_dead_owners_recording_is_sealed_as_far_as_it_goes() {
    let rig = Rig::new();
    let (id, dir) = rig.made(State::Recording);
    fs::write(dir.join("events.jsonl"), b"{\"t\":1}\n{\"t\":2").unwrap();
    let answer = rig.files(&id, 0);
    assert_eq!((&answer["state"], &answer["final"]), (&json!("partial"), &json!(true)), "{answer}");
    assert_eq!(paths(&answer), ["events.jsonl", "manifest.json"]);
}

#[test]
fn a_listing_comes_in_pages_and_a_cursor_past_the_end_starts_over() {
    let rig = Rig::new();
    let (id, dir) = rig.made(State::Complete);
    fs::create_dir_all(dir.join("attachments/many")).unwrap();
    for n in 0..2_100 {
        fs::write(dir.join(format!("attachments/many/{n:04}")), b"x").unwrap();
    }
    let (mut cursor, mut told, mut pages) = (0, BTreeSet::new(), 0);
    loop {
        let answer = rig.files(&id, cursor);
        pages += 1;
        cursor = answer["cursor"].as_u64().unwrap();
        for path in paths(&answer) {
            assert!(told.insert(path.to_owned()), "{path} came twice");
        }
        assert!(answer["files"].as_array().unwrap().len() <= 1_000);
        // A full answer is never the last word, whatever the recording is.
        assert_ne!(answer["more"] == json!(true), answer["final"] == json!(true), "{}", answer["cursor"]);
        if answer["final"] == json!(true) {
            assert_eq!(paths(&answer).last(), Some(&"manifest.json"));
            break;
        }
    }
    assert_eq!((pages, told.len()), (3, 2_101));
    let reset = rig.files(&id, cursor + 1);
    assert_eq!((&reset["reset"], reset["files"].as_array().unwrap().len()), (&json!(true), 1_000));
    assert!(rig.files(&id, cursor).get("reset").is_none());
}

/// The files of 30 minutes: 900 segments, 900 pieces of sound, and the tracks.
#[test]
fn listing_thirty_minutes_takes_less_than_a_second() {
    let rig = Rig::new();
    let (id, dir) = rig.made(State::Recording);
    let piece = [b"\0\0\0\x40mdat".as_slice(), &[0; 56]].concat();
    for (folder, ext) in [("video", "m4s"), ("audio", "pcm")] {
        fs::create_dir(dir.join(folder)).unwrap();
        for n in 0..900 {
            fs::write(dir.join(format!("{folder}/seg-{n:06}.{ext}")), &piece).unwrap();
        }
    }
    let row = b"{\"t\":1,\"type\":\"tap\"}\n";
    fs::write(dir.join("events.jsonl"), row.repeat(100_000)).unwrap();
    rig.rec
        .store
        .update("pixel", &id, |m| {
            m.state = State::Complete;
            m.transcode_off = true;
            m.video = Some(Video { state: VideoState::Segments, codec: "h264".into(), ..Video::default() });
        })
        .unwrap();
    rig.files(&id, 0);
    // The quickest of a few: the host may be busy with something else.
    let quickest = (0..5)
        .map(|_| {
            let asked = Instant::now();
            let first = rig.files(&id, 0);
            let took = asked.elapsed();
            assert_eq!(first["files"].as_array().unwrap().len(), 1_000);
            took
        })
        .min()
        .unwrap();
    assert!(quickest < Duration::from_secs(1), "{quickest:?}");
}

#[test]
fn an_answer_names_no_place_on_the_host() {
    let rig = Rig::new();
    let (_, id, _) = rig.start(json!({"hold_s": 60}));
    let root = rig.root.path().to_str().unwrap();
    let listed = rig.files(&id, 0).to_string();
    assert!(!listed.contains(root) && !listed.contains("\"dir\""), "{listed}");
    let err = rig.call("recording_files", json!({"id": "rec-20260101T000000-abcd"})).unwrap_err();
    assert!(err.contains("no recording") && !err.contains(root), "{err}");
    let err = rig.call("recording_files", json!({"id": "../pixel"})).unwrap_err();
    assert!(err.contains("isn't a recording id"), "{err}");
    let err = rig.call("recording_files", json!({"id": id, "since": "x"})).unwrap_err();
    assert!(err.contains("`since` must be a whole number"), "{err}");
    rig.rec.stop_all();
}

#[test]
fn a_hold_from_the_start_counts_from_the_end_and_goes_with_its_release() {
    let rig = Rig::new();
    let (started, id, dir) = rig.start(json!({"hold_s": 600}));
    let hold = started["hold"]["hold"].as_str().unwrap().to_owned();
    assert_eq!(started["hold"], json!({"hold": hold, "label": null, "ttl_s": 600, "until_unix_ms": null}));
    let live = rig.call("record_status", json!({"id": id})).unwrap();
    // Everyone sees that it is held; the id, which lets go of it, is for whoever took it.
    assert_eq!(live["holds"], json!([{"label": null, "ttl_s": 600, "until_unix_ms": null}]));
    assert!(!live.to_string().contains(&hold) && !rig.files(&id, 0).to_string().contains(&hold));
    assert_eq!(rig.call("record_status", json!({"device": "pixel"})).unwrap()["takes"][0]["holds"], live["holds"]);
    rig.call("record_stop", json!({"id": id})).unwrap();
    let ended = rig.call("record_status", json!({"id": id})).unwrap();
    assert!(ended["holds"][0]["until_unix_ms"].as_u64().is_some_and(|ms| ms > 1_700_000_000_000), "{ended}");
    assert_eq!(rig.files(&id, 0)["holds"], ended["holds"]);

    let refused = rig.call("recording_delete", json!({"id": id})).unwrap_err();
    assert!(
        !refused.contains(&hold) && refused.contains("a program that gave no label until 20") && refused.contains("`force: true`"),
        "{refused}"
    );
    assert!(rig.call("recording_delete", json!({"id": id, "force": false})).is_err() && dir.exists());
    let released = rig.call("recording_release", json!({"id": id, "hold": hold})).unwrap();
    assert_eq!(released, json!({"id": id, "hold": hold, "released": true}));
    let again = rig.call("recording_release", json!({"id": id, "hold": hold})).unwrap();
    assert_eq!(again, json!({"id": id, "hold": hold, "released": false}));
    let free = rig.call("record_status", json!({"id": id})).unwrap();
    assert!(free.get("holds").is_none() && free.get("holds_expired").is_none(), "{free}");
    rig.call("recording_delete", json!({"id": id})).unwrap();
    assert!(!dir.exists());
}

#[test]
fn a_hold_is_renewed_by_its_id_and_force_deletes_a_held_recording() {
    let rig = Rig::new();
    let (id, dir) = rig.made(State::Complete);
    let held = rig.call("recording_hold", json!({"id": id, "label": "web player"})).unwrap();
    assert_eq!((&held["label"], &held["ttl_s"]), (&json!("web player"), &json!(3_600)));
    let renewed = rig.call("recording_hold", json!({"id": id, "hold": held["hold"], "ttl_s": 7_200})).unwrap();
    assert_eq!((&renewed["hold"], &renewed["label"], &renewed["ttl_s"]), (&held["hold"], &held["label"], &json!(7_200)));
    assert!(renewed["until_unix_ms"].as_u64() > held["until_unix_ms"].as_u64());
    assert_eq!(rig.files(&id, 0)["holds"].as_array().unwrap().len(), 1, "a renewal is no second hold");
    for (bad, says) in [
        (json!({"id": id, "ttl_s": 0}), "7 days"),
        (json!({"id": id, "ttl_s": 604_801}), "7 days"),
        (json!({"id": id, "hold": "hold-nope"}), "take a new one"),
        (json!({"id": "rec-20260101T000000-abcd"}), "no recording"),
    ] {
        let err = rig.call("recording_hold", bad.clone()).unwrap_err();
        assert!(err.contains(says), "{bad}: {err}");
    }
    rig.call("recording_delete", json!({"id": id, "force": true})).unwrap();
    assert!(!dir.exists());
}

#[test]
fn a_client_whose_hold_ran_out_is_told() {
    let rig = Rig::new();
    let (id, dir) = rig.made(State::Complete);
    let ran_out = json!({"active": [{"id": "hold-1", "label": "slow", "ttl_ms": 1_000, "start_unix_ms": 1_700_000_000_000_u64}]});
    fs::write(dir.join("hold.json"), ran_out.to_string()).unwrap();
    let listed = rig.files(&id, 0);
    let expired = json!([{"label": "slow", "ended_unix_ms": 1_700_000_001_000_u64}]);
    assert_eq!((&listed["holds_expired"], listed.get("holds")), (&expired, None));
    assert_eq!(rig.call("record_status", json!({"id": id})).unwrap()["holds_expired"], expired);
    let released = rig.call("recording_release", json!({"id": id, "hold": "hold-1"})).unwrap();
    assert_eq!(released, json!({"id": id, "hold": "hold-1", "released": false, "expired_unix_ms": 1_700_000_001_000_u64}));
    // Holds that can't be read are said to be so.
    fs::write(dir.join("hold.json"), b"{").unwrap();
    assert!(rig.files(&id, 0)["holds_error"].as_str().is_some_and(|e| e.contains("hold.json")));
}

#[test]
fn a_start_that_fails_leaves_no_held_recording() {
    let rig = Rig::new();
    let err = rig.call("record_start", json!({"device": "pixel", "hold_s": 0})).unwrap_err();
    assert!(err.contains("`hold_s`"), "{err}");
    let (_, id, _) = rig.start(json!({"video": {"fps": 24}}));
    let refused = json!({"device": "pixel", "backend": "native", "video": {"fps": 60}, "hold_s": 60});
    assert!(rig.call("record_start", refused).unwrap_err().contains("24 fps"));
    let listed = rig.call("recordings", json!({})).unwrap();
    assert_eq!(listed["recordings"].as_array().unwrap().iter().map(|r| r["id"].as_str().unwrap()).collect::<Vec<_>>(), [id]);
    rig.rec.stop_all();
}

/// The take lives in its owner; whoever copies it may be another process.
#[cfg(unix)]
#[test]
fn another_process_starts_lists_holds_and_deletes_through_the_same_calls() {
    let rig = Rig::new();
    let (_, first, _) = rig.start(json!({}));
    let other = recorders(&rig.root);
    let call = |method: &str, p: Value| other.call(method, &p, &mut pixel);
    let started = call("record_start", json!({"device": "pixel", "backend": "native", "logs": false, "hold_s": 60})).unwrap();
    let id = started["id"].as_str().unwrap();
    assert!(rig.rec.take(id).is_some() && other.take(id).is_none(), "it records in the owner");
    call("recording_hold", json!({"id": id, "label": "other"})).unwrap();
    assert_eq!(call("recording_files", json!({"id": id})).unwrap()["holds"].as_array().unwrap().len(), 2);
    assert_eq!(rig.call("record_status", json!({"id": id})).unwrap()["holds"][1]["label"], json!("other"));
    let running = call("recording_delete", json!({"id": id, "force": true})).unwrap_err();
    assert!(running.contains("stop it (record_stop)"), "force is for a held one, not a running one: {running}");
    call("record_stop", json!({"id": id})).unwrap();
    assert!(call("recording_delete", json!({"id": id})).unwrap_err().contains("`other` until"));
    call("recording_delete", json!({"id": id, "force": true})).unwrap();
    assert!(rig.call("recording_files", json!({"id": id})).unwrap_err().contains("no recording"));
    assert!(rig.rec.take(&first).is_some());
    rig.rec.stop_all();
}

#[test]
fn the_stock_path_takes_a_hold_too() {
    let rig = Rig::new();
    let (started, id, _) = rig.start(json!({"backend": "stock", "hold_s": 60}));
    assert_eq!(started["hold"]["ttl_s"], json!(60));
    let status = rig.call("record_status", json!({"id": id})).unwrap();
    assert_eq!((&status["holds"][0]["ttl_s"], status["files_cursor"].is_u64()), (&json!(60), true), "{status}");
    // It leaves no video, and stays for whoever holds it, but not for good.
    assert!(rig.rec.read(&id).unwrap().1.keep);
    let failed = rig.call("record_stop", json!({"id": id})).unwrap_err();
    assert!(failed.contains("nothing to pull") && failed.contains("It still exists, without a video"), "{failed}");
    assert_eq!(rig.files(&id, 0)["state"], json!("partial"));
    assert!(!rig.rec.read(&id).unwrap().1.keep, "nothing would ever prune it");
}

/// An encoder whose keyframes a test sends one by one, each at a time of its own on the recording's clock.
struct Scripted(Mutex<Receiver<AccessUnit>>);

impl Media for Scripted {
    fn available(&self) -> Result<(), String> {
        Ok(())
    }

    fn run(
        &self,
        _: &Target,
        _: &EncoderConfig,
        _: Pacing,
        controls: &Controls,
        sink: &mut dyn FnMut(AccessUnit) -> sim_encode::Result<Flow>,
    ) -> Result<(), String> {
        let units = self.0.lock().unwrap();
        while !controls.stopped() {
            if let Ok(unit) = units.recv_timeout(Duration::from_millis(5))
                && sink(unit).map_err(|e| e.to_string())? == Flow::Stop
            {
                break;
            }
        }
        Ok(())
    }
}

/// The SPS of a 96x160 picture, the shape of [`OUTER`], and of a 192x160 one, that of [`INNER`].
const SPS: [[u8; 8]; 2] = [[0x67, 0x42, 0xc0, 0x1e, 0xda, 0x18, 0x56, 0x80], [0x67, 0x42, 0xc0, 0x1e, 0xda, 0x0c, 0x15, 0x90]];
const OUTER: (u32, u32) = (1080, 1800);
const INNER: (u32, u32) = (2208, 1840);

/// A keyframe `s` seconds after the first one, of the foldable's inner screen or its outer.
fn keyframe(s: u64, inner: bool) -> AccessUnit {
    let nals: [&[u8]; 3] = [&SPS[usize::from(inner)], &[0x68, 0xce, 0x3c, 0x80], &[0x65, 0x88, s as u8, 0, 7]];
    let data = nals.iter().flat_map(|n| [&[0, 0, 0, 1][..], n].concat()).collect();
    AccessUnit { data, pts: Duration::from_secs(s), keyframe: true, heartbeat: false, encode_time: Duration::ZERO }
}

/// A running take of a foldable with `transcode`, whose first frame is there.
fn fold_take(transcode: &str) -> (Rig, Sender<AccessUnit>, String, PathBuf) {
    let (units, sent) = channel();
    let rig = Rig::with(Scripted(Mutex::new(sent)));
    *rig.rec.device_state_sources.write().unwrap() = Arc::new(|_: &Target, into: device_state::Readings| {
        into.displays(OUTER, INNER);
        Ok(Some(device_state::Source { name: "console".into(), stop: Box::new(|| ()) }))
    });
    units.send(keyframe(0, false)).unwrap();
    let (_, id, dir) = rig.start(json!({"video": {"transcode": transcode}}));
    (rig, units, id, dir)
}

/// The sealed files of `video/` in an answer, each with its checksum and version.
fn sealed_video(answer: &Value) -> BTreeMap<String, (String, u64)> {
    let files = answer["files"].as_array().unwrap().iter();
    let video = files.filter(|f| f["promise"] == "sealed" && f["path"].as_str().unwrap().starts_with("video/"));
    let entry = |f: &Value| (f["sha256"].as_str().unwrap().to_owned(), f["version"].as_u64().unwrap());
    video.map(|f| (f["path"].as_str().unwrap().to_owned(), entry(f))).collect()
}

fn names(sealed: &BTreeMap<String, (String, u64)>) -> Vec<&str> {
    sealed.keys().map(String::as_str).collect()
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// What was listed of the video is there with the same bytes, and `answer`, a listing of everything, says so.
fn check_kept(listed: &BTreeMap<String, (String, u64)>, answer: &Value, dir: &Path) {
    let now = sealed_video(answer);
    for (path, was) in listed {
        assert_eq!(now.get(path), Some(was), "{path}: {answer}");
        assert_eq!(sha256(&fs::read(dir.join(path)).unwrap()), was.0, "{path}");
    }
    assert_eq!(answer["superseded"], json!([]));
}

/// Closes three segments of a [`fold_take`]: two of the outer screen and, from the fourth second, one of the inner.
fn close_three(rig: &Rig, units: &Sender<AccessUnit>, id: &str) -> Value {
    for (s, inner) in [(1, false), (2, false), (3, true), (4, true)] {
        units.send(keyframe(s, inner)).unwrap();
    }
    wait_until("three segments", || sealed_video(&rig.files(id, 0)).contains_key("video/seg-000002.m4s"));
    rig.files(id, 0)
}

#[test]
fn without_a_transcode_each_segment_is_listed_as_it_closes_and_stays() {
    let (rig, units, id, dir) = fold_take("off");
    let to = rig.root.join("copy");
    let mut copy = Copy::new(&dir, &to);
    let first = rig.files(&id, 0);
    assert_eq!(names(&sealed_video(&first)), ["video/init.mp4"]);
    copy.take(&first);
    // A call that waits ends with the segment.
    let asked = Instant::now();
    let (later, mut told) = (units.clone(), sealed_video(&first));
    let answer = std::thread::scope(|s| {
        s.spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            (1..3).for_each(|n| later.send(keyframe(n, false)).unwrap());
        });
        rig.call("recording_files", json!({"id": id, "since": copy.cursor, "wait_ms": 30_000})).unwrap()
    });
    assert!(asked.elapsed() < Duration::from_secs(15), "{:?}", asked.elapsed());
    assert_eq!((&answer["state"], names(&sealed_video(&answer))), (&json!("recording"), vec!["video/seg-000000.m4s"]), "{answer}");
    told.extend(sealed_video(&answer));
    copy.take(&answer);
    // The device unfolds: another screen, another init segment, and the manifest says from when.
    for s in [3, 4] {
        units.send(keyframe(s, true)).unwrap();
    }
    wait_until("the inner screen's segment", || sealed_video(&rig.files(&id, 0)).len() == 5);
    let answer = rig.files(&id, copy.cursor);
    assert_eq!(names(&sealed_video(&answer)), ["video/init-000002.mp4", "video/seg-000001.m4s", "video/seg-000002.m4s"]);
    let index = answer["files"].as_array().unwrap().iter().find(|f| f["path"] == "video/index.jsonl").unwrap();
    assert_eq!((&index["promise"], &index["kind"]), (&json!("growing"), &json!("index")));
    told.extend(sealed_video(&answer));
    copy.take(&answer);
    // All a copy has by now: the order, the times and the screens.
    let lines = fs::read_to_string(to.join("video/index.jsonl")).unwrap();
    let lines: Vec<Value> = lines.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!(
        lines.iter().map(|l| (l["seq"].as_u64().unwrap(), l["init"].as_str())).collect::<Vec<_>>(),
        [(0, None), (1, None), (2, Some("init-000002.mp4"))]
    );
    let pictures = |manifest: &[u8]| Manifest::parse(manifest).unwrap().video.unwrap().pictures;
    let live = pictures(&fs::read(to.join("manifest.json")).unwrap());
    assert_eq!(live.iter().map(|p| (p.display.as_deref(), p.width)).collect::<Vec<_>>(), [(Some("outer"), 96), (Some("inner"), 192)]);
    let from = lines[2]["t_ns"].as_u64().unwrap();
    assert!(live[1].t_ns <= from && from - live[1].t_ns < 12_000, "{live:?} {from}");

    rig.call("record_stop", json!({"id": id})).unwrap();
    wait_until("the whole copy", || copy.take(&rig.files(&id, copy.cursor)));
    check_kept(&told, &rig.files(&id, 0), &dir);
    assert_eq!(tree(&dir), tree(&to));
    assert_eq!(pictures(&fs::read(dir.join("manifest.json")).unwrap()), live, "the stop says the same");
}

#[test]
fn with_a_transcode_no_segment_is_listed_while_it_records() {
    let (rig, units, id, dir) = fold_take("size");
    for s in 1..5 {
        units.send(keyframe(s, false)).unwrap();
    }
    wait_until("two segments", || rig.call("record_status", json!({"id": id})).unwrap()["video"]["segments"].as_u64() >= Some(2));
    let answer = rig.files(&id, 0);
    assert!(dir.join("video/seg-000001.m4s").is_file() && paths(&answer).iter().all(|p| !p.starts_with("video")), "{answer}");
    assert_eq!(answer["cursor"], json!(0), "nothing wakes a call that waits");
    assert!(rig.rec.read(&id).unwrap().1.video.unwrap().pictures.is_empty());
    rig.call("record_stop", json!({"id": id})).unwrap();
    assert!(paths(&rig.files(&id, 0)).iter().all(|p| !p.starts_with("video")), "a transcode will replace them");
}

/// Copies `from` as a dead process would have left it, its locks free.
fn as_it_is(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap().map(Result::unwrap) {
        let (path, to) = (entry.path(), to.join(entry.file_name()));
        if path.is_dir() {
            as_it_is(&path, &to);
        } else if !path.extension().is_some_and(|e| e == "tmp") {
            // Windows doesn't read a locked file.
            fs::write(to, fs::read(&path).unwrap_or_default()).unwrap();
        }
    }
}

#[test]
fn a_listed_segment_outlives_a_crash_a_lost_manifest_and_the_transcode_worker() {
    let (rig, units, id, dir) = fold_take("off");
    let listed = sealed_video(&close_three(&rig, &units, &id));
    assert_eq!(listed.len(), 5, "{listed:?}");
    for lost in [false, true] {
        let after = Rig::new();
        let left = after.rec.store.root().join("pixel").join(&id);
        as_it_is(&dir, &left);
        // It died inside the next segment and its index line.
        fs::write(left.join("video/seg-000003.m4s"), b"cut sh").unwrap();
        let mut index = fs::read(left.join("video/index.jsonl")).unwrap();
        index.extend_from_slice(b"{\"seq\":3,\"t_");
        fs::write(left.join("video/index.jsonl"), index).unwrap();
        if lost {
            fs::remove_file(left.join("manifest.json")).unwrap();
            assert_eq!(after.rec.store.recover("pixel").unwrap().rebuilt, std::slice::from_ref(&id));
        } else {
            // And before the manifest had that segment's picture.
            let cut = |m: &mut Manifest| m.video.as_mut().unwrap().pictures.truncate(1);
            after.rec.store.update("pixel", &id, cut).unwrap();
        }
        let workers = Arc::new(Mutex::new(0));
        let told = Arc::clone(&workers);
        after.rec.set_start_worker(Arc::new(move |_, _, _| *told.lock().unwrap() += 1));
        let answer = after.files(&id, 0);
        assert_eq!((&answer["state"], &answer["final"]), (&json!("partial"), &json!(true)), "{answer}");
        check_kept(&listed, &answer, &left);
        let seconds = paths(&answer).into_iter().filter(|p| p.contains("000003")).count();
        assert_eq!((seconds, &answer["skipped"]), (0, &json!(["video/seg-000003.m4s"])), "a part of a segment is none: {answer}");
        // Nothing queues it, and a worker that is started all the same finds nothing to do.
        let (_, m) = after.rec.read(&id).unwrap();
        assert!(m.transcode_off && !crate::transcode::is_pending(&m), "manifest lost: {lost}");
        assert_eq!((queue::pending(&after.rec.store).unwrap().len(), *workers.lock().unwrap()), (0, 0));
        let to = after.root.join("out.webm");
        assert!(after.call("recording_export", json!({"id": id, "format": "webm", "path": to})).is_err());
        check_kept(&listed, &after.files(&id, 0), &left);
        if !lost {
            let screens: Vec<_> = m.video.unwrap().pictures.into_iter().map(|p| p.display).collect();
            assert_eq!(screens, [Some("outer".to_owned()), Some("inner".to_owned())]);
        }
    }
    rig.rec.stop_all();
}

/// What `video/index.jsonl` says, each line of it: the segment and the init segment it brings.
fn index_of(dir: &Path) -> Vec<(u64, Option<String>)> {
    let text = fs::read_to_string(dir.join("video/index.jsonl")).unwrap();
    let lines = text.lines().map(|l| serde_json::from_str::<Value>(l).unwrap_or_else(|e| panic!("{e}: {text}")));
    lines.map(|l| (l["seq"].as_u64().unwrap(), l["init"].as_str().map(str::to_owned))).collect()
}

#[test]
fn a_segment_whose_write_fails_leaves_nothing_and_the_next_one_brings_its_init() {
    // The second segment's two writes succeed, and one of the third's is cut short: its init segment, itself
    // or its line in the index.
    for (writes, what) in [(2, "init-000002.mp4"), (3, "seg-000002.m4s"), (4, "index.jsonl")] {
        let root = Scratch::new("cut-segment");
        let unit = |s, inner| (Arc::new(keyframe(s, inner)), s * 1_000_000_000);
        let (seg, _) = Segmenter::create(root.path(), &unit(0, false).0).unwrap();
        let mut seg = seg.sealing();
        let mut push = |(unit, t)| seg.push(unit, t).map(|lines| lines.iter().map(|l| l.seq).collect::<Vec<_>>());
        assert_eq!(push(unit(0, false)), Ok(vec![]));
        assert_eq!(push(unit(1, false)), Ok(vec![]));
        assert_eq!(push(unit(2, false)), Ok(vec![0]));
        assert_eq!(push(unit(3, true)), Ok(vec![]));
        segments::fill_disk_after(writes);
        let failed = push(unit(4, true)).unwrap_err();
        assert!(failed.starts_with(what), "{failed}");
        assert_eq!(push(unit(5, true)), Ok(vec![1]), "the one before it is told of");
        assert_eq!(push(unit(6, true)), Ok(vec![3]));
        let lines = [(0, None), (1, None), (3, Some("init-000003.mp4".to_owned()))];
        assert_eq!(index_of(root.path()), lines, "{what}");
        let mut there: Vec<_> = fs::read_dir(root.path().join("video")).unwrap().map(|e| e.unwrap().file_name()).collect();
        there.sort();
        let whole = ["index.jsonl", "init-000003.mp4", "init.mp4", "seg-000000.m4s", "seg-000001.m4s", "seg-000003.m4s"];
        assert_eq!(there, whole, "{what}");
        let mut closed: Vec<_> = seg.take_closed().into_iter().map(|s| s.path).collect();
        closed.sort();
        assert_eq!(closed, whole[1..].iter().map(|n| format!("video/{n}")).collect::<Vec<_>>(), "{what}");
    }
}

#[test]
fn a_take_that_could_not_write_a_segment_lists_the_others_with_the_right_screen() {
    let (rig, units, id, dir) = fold_take("off");
    for s in [1, 2] {
        units.send(keyframe(s, false)).unwrap();
    }
    wait_until("one segment", || sealed_video(&rig.files(&id, 0)).contains_key("video/seg-000000.m4s"));
    // The first segment of the inner screen can't be written, and a part that can't be removed is in its place.
    fs::write(dir.join("video/seg-000002.m4s"), b"cut").unwrap();
    for s in [3, 4] {
        units.send(keyframe(s, true)).unwrap();
    }
    wait_until("the end", || rig.files(&id, 0)["final"] == true);
    let answer = rig.files(&id, 0);
    assert_eq!((&answer["state"], &answer["skipped"]), (&json!("partial"), &json!(["video/seg-000002.m4s"])), "{answer}");
    let left = ["video/init-000003.mp4", "video/init.mp4", "video/seg-000000.m4s", "video/seg-000001.m4s", "video/seg-000003.m4s"];
    let mut video: Vec<_> = paths(&answer).into_iter().filter(|p| p.starts_with("video/") && *p != "video/index.jsonl").collect();
    video.sort_unstable();
    assert_eq!(video, left);
    assert_eq!(index_of(&dir), [(0, None), (1, None), (3, Some("init-000003.mp4".to_owned()))]);
    let pictures = rig.rec.read(&id).unwrap().1.video.unwrap().pictures;
    assert_eq!(pictures.iter().map(|p| (p.display.as_deref(), p.width)).collect::<Vec<_>>(), [(Some("outer"), 96), (Some("inner"), 192)]);
}

#[test]
fn pictures_stay_when_the_segments_cannot_be_read_and_the_next_segment_completes_them() {
    let (rig, units, id, dir) = fold_take("off");
    let screens =
        || -> Vec<Option<String>> { rig.rec.read(&id).unwrap().1.video.unwrap().pictures.into_iter().map(|p| p.display).collect() };
    let (outer, inner) = (Some("outer".to_owned()), Some("inner".to_owned()));
    for s in [1, 2] {
        units.send(keyframe(s, false)).unwrap();
    }
    wait_until("the outer screen", || sealed_video(&rig.files(&id, 0)).contains_key("video/seg-000000.m4s"));
    assert_eq!(screens(), std::slice::from_ref(&outer));
    let (init, away) = (dir.join("video/init.mp4"), dir.join("away.mp4"));
    fs::rename(&init, &away).unwrap();
    for s in [3, 4] {
        units.send(keyframe(s, true)).unwrap();
    }
    wait_until("the inner screen", || sealed_video(&rig.files(&id, 0)).contains_key("video/seg-000002.m4s"));
    assert_eq!(screens(), std::slice::from_ref(&outer), "what was known is still true");
    fs::rename(&away, &init).unwrap();
    for s in [5, 6] {
        units.send(keyframe(s, true)).unwrap();
    }
    wait_until("one more", || sealed_video(&rig.files(&id, 0)).contains_key("video/seg-000003.m4s"));
    assert_eq!(screens(), [outer, inner]);
    rig.rec.stop_all();
}

/// A power loss can take the index, or a part of it, and not the segments.
#[test]
fn whatever_is_left_of_the_index_every_whole_segment_is_listed() {
    let (rig, units, id, dir) = fold_take("off");
    let listed = sealed_video(&close_three(&rig, &units, &id));
    for what in ["good", "missing", "empty", "NULs", "only the first line"] {
        for journal in [true, false] {
            let after = Rig::new();
            let left = after.rec.store.root().join("pixel").join(&id);
            as_it_is(&dir, &left);
            if !journal {
                fs::remove_file(left.join("files.jsonl")).unwrap();
            }
            let index = left.join("video/index.jsonl");
            let text = fs::read(&index).unwrap();
            match what {
                "missing" => fs::remove_file(&index).unwrap(),
                "empty" => fs::write(&index, b"").unwrap(),
                "NULs" => fs::write(&index, vec![0; text.len()]).unwrap(),
                "only the first line" => fs::write(&index, text.split_inclusive(|&b| b == b'\n').next().unwrap()).unwrap(),
                _ => {}
            }
            let answer = after.files(&id, 0);
            assert_eq!((&answer["final"], &answer["skipped"]), (&json!(true), &json!([])), "{what}, journal {journal}: {answer}");
            let now = sealed_video(&answer);
            for (path, (sha, _)) in &listed {
                assert_eq!(now.get(path).map(|f| &f.0), Some(sha), "{what}, journal {journal}: {path}");
            }
        }
    }
    rig.rec.stop_all();
}

/// The quota takes whole recordings, and none that runs.
#[test]
fn making_room_takes_no_segment_of_a_running_take() {
    let (rig, units, id, dir) = fold_take("off");
    rig.rec.store.update("pixel", &id, |m| m.keep = false).unwrap();
    let listed = sealed_video(&close_three(&rig, &units, &id));
    assert!(rig.rec.store.prune(0).unwrap().is_empty());
    rig.rec.store.sweep().unwrap();
    check_kept(&listed, &rig.files(&id, 0), &dir);
    rig.rec.stop_all();
}

/// A recording that a dead process left, with a segment of video. Without a worker its video waits
/// for ever, and `final` with it.
fn left_with_video(rig: &Rig) -> String {
    let (id, dir) = rig.made(State::Recording);
    fs::create_dir(dir.join("video")).unwrap();
    fs::write(dir.join("video/seg-000000.m4s"), b"\0\0\0\x0fmdatsegment").unwrap();
    rig.rec
        .store
        .update("pixel", &id, |m| m.video = Some(Video { state: VideoState::Segments, codec: "h264".into(), ..Video::default() }))
        .unwrap();
    id
}

#[test]
fn a_dead_owners_video_gets_a_transcode_worker_and_becomes_final() {
    let rig = Rig::new();
    let id = left_with_video(&rig);
    let started = Arc::new(Mutex::new(Vec::new()));
    let told = Arc::clone(&started);
    // As a worker on a host without ffmpeg.
    rig.rec.set_start_worker(Arc::new(move |store, id, long_lived| {
        told.lock().unwrap().push((id.to_owned(), long_lived));
        let none = || Err(crate::transcode::NoEnv { why: "no ffmpeg".into(), unanswered: false });
        assert_eq!(crate::transcode::drain_on(store, &|m| m.id == id, &none, &|| true).unwrap_err(), "no ffmpeg");
    }));
    let answer = rig.files(&id, 0);
    assert_eq!((&answer["state"], &answer["final"]), (&json!("partial"), &json!(true)), "{answer}");
    assert_eq!(paths(&answer), ["video/seg-000000.m4s", "manifest.json"]);
    let (_, m) = rig.rec.read(&id).unwrap();
    assert!(m.transcode_off && m.warnings.contains(&"transcode_off:no ffmpeg".to_owned()), "{:?}", m.warnings);
    assert_eq!(*started.lock().unwrap(), [(id, true)]);
}

#[test]
fn a_waiting_video_starts_one_worker_not_one_at_every_look() {
    let rig = Rig::new();
    let (id, second) = (left_with_video(&rig), left_with_video(&rig));
    let started = Arc::new(Mutex::new(0));
    let told = Arc::clone(&started);
    // One that finds the queue locked: the video goes on waiting.
    rig.rec.set_start_worker(Arc::new(move |_, _, _| *told.lock().unwrap() += 1));
    for _ in 0..3 {
        assert_eq!(rig.files(&id, 0)["final"], json!(false));
    }
    assert_eq!(*started.lock().unwrap(), 1);
    rig.files(&second, 0);
    assert_eq!(*started.lock().unwrap(), 2, "each recording has its own");
    // Much later the first may have been in vain.
    if let Some(before) = Instant::now().checked_sub(Duration::from_secs(61)) {
        rig.rec.worker_started.lock().unwrap().insert(id.clone(), before);
        rig.files(&id, 0);
        assert_eq!(*started.lock().unwrap(), 3);
    }
    // One that is recorded, or whose video is final, needs none.
    let (_, live, _) = rig.start(json!({}));
    rig.files(&live, 0);
    rig.rec.store.update("pixel", &id, |m| m.transcode_off = true).unwrap();
    rig.rec.worker_started.lock().unwrap().clear();
    assert_eq!(rig.files(&id, 0)["final"], json!(true));
    assert!(rig.rec.worker_started.lock().unwrap().is_empty());
    rig.rec.stop_all();
}

#[test]
fn a_call_whose_client_left_seals_nothing_more() {
    let rig = Rig::new();
    let (id, dir) = rig.made(State::Complete);
    fs::write(dir.join("events.jsonl"), b"{\"t\":1}\n").unwrap();
    let hooks = crate::progress::CallHooks { canceled: Box::new(|| true), progress: Box::new(|_| {}) };
    let p = json!({"id": id, "wait_ms": 30_000});
    let err = crate::progress::with_call_hooks(hooks, || rig.call("recording_files", p)).unwrap_err();
    assert!(err.contains("canceled"), "{err}");
    assert!(!dir.join("files.jsonl").exists(), "it was sealed for nobody");
}
