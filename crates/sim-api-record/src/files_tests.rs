//! `recording_files`, `recording_hold` and `recording_release` (#6298), on takes of both paths and on
//! recordings written by hand.

#![allow(clippy::unwrap_used)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use sim_core::scratch::Scratch;
use sim_recording::recording::files::Sealed;
use sim_recording::recording::{State, Video, VideoState};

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
    })
}

struct Rig {
    rec: Arc<Recorders>,
    root: Scratch,
}

impl Rig {
    fn new() -> Rig {
        let root = Scratch::new("simee-recording-files");
        Rig { rec: recorders(&root), root }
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
    let rec = Recorders::new(
        root.join("recordings"),
        Arc::new(crate::stream::SystemClock),
        Arc::new(CountingMedia::default()),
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
        assert!(paths(&answer).iter().all(|p| !p.starts_with("video")), "the video comes once, in its final form: {answer}");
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
    for (folder, ext) in [("video", "m4s"), ("audio", "pcm")] {
        fs::create_dir(dir.join(folder)).unwrap();
        for n in 0..900 {
            fs::write(dir.join(format!("{folder}/seg-{n:06}.{ext}")), [0; 64]).unwrap();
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

/// A recording that a dead process left, with a segment of video. Without a worker its video waits
/// for ever, and `final` with it.
fn left_with_video(rig: &Rig) -> String {
    let (id, dir) = rig.made(State::Recording);
    fs::create_dir(dir.join("video")).unwrap();
    fs::write(dir.join("video/seg-000000.m4s"), b"segment").unwrap();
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
