//! `record_track_append` and `recording_track_import` (#6296): on running takes of both paths (the
//! native one on fake media, the stock one on a `screenrecord` that never ends) and on finished
//! fixture recordings.

#![allow(clippy::unwrap_used)]

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use serde_json::{Value, json};
use sim_core::scratch::Scratch;
use sim_recording::recording::client::{self, ClientRow, MAX_CALL_BYTES, MAX_CALL_ROWS, MAX_TRACKS};
use sim_recording::recording::files::{Listed, Promise, Sealed};
use sim_recording::recording::track::{TrackReader, index_path};
use sim_recording::recording::{ClientTrack, Manifest, State};

use super::client_tracks::{APPEND, CLIENT_TRACK_METHODS, IMPORT, KEPT, client_dir, recount, sweep};
use super::stock::{Running, Screen};
use super::tests::CountingMedia;
use super::*;

const SECRET: &str = "hunter2-correct-horse";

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
    let udid = "pixel".to_owned();
    Ok(Target {
        platform: Platform::Android,
        name: udid.clone(),
        udid,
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
        let root = Scratch::new("simee-client-tracks");
        Rig { rec: recorders(&root), root }
    }

    fn call(&self, method: &str, p: Value) -> Result<Value, String> {
        self.rec.call(method, &p, &mut pixel)
    }

    fn start(&self, backend: &str) -> (String, PathBuf) {
        let started = self.call("record_start", json!({"device": "pixel", "backend": backend, "logs": false, "lease_s": 0})).unwrap();
        (started["id"].as_str().unwrap().to_owned(), PathBuf::from(started["dir"].as_str().unwrap()))
    }

    fn manifest(&self, id: &str) -> Manifest {
        self.rec.store.open("pixel", id).unwrap().manifest
    }

    /// A finished recording of 9 s, whose clock starts at mono 1 s and Unix 1.7e9 s.
    fn finished(&self) -> (String, PathBuf) {
        let device = Device { id: "pixel".into(), name: "pixel".into(), ..Device::default() };
        let clock = RecordingClock::start("CLOCK_MONOTONIC", 1_000_000_000, 1_700_000_000_000_000_000);
        let made = self.rec.store.create(device, Origin::default(), clock).unwrap();
        self.rec
            .store
            .update("pixel", &made.manifest.id, |m| {
                m.state = State::Complete;
                m.span.t1_ns = 9_000_000_000;
            })
            .unwrap();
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

fn point(title: &str) -> Value {
    json!({"kind": "point", "title": title})
}

fn rows(dir: &Path, track: &str) -> Vec<Value> {
    let mut r = TrackReader::open(&dir.join("client").join(format!("{track}.jsonl"))).unwrap();
    r.range(0, i64::MAX, 1_000_000, None).unwrap().rows.iter().map(|r| r.parse().unwrap()).collect()
}

fn titles(dir: &Path, track: &str) -> Vec<String> {
    rows(dir, track).iter().map(|r| r["title"].as_str().unwrap().to_owned()).collect()
}

/// The names in `client/`, hidden ones too.
fn files(dir: &Path) -> Vec<String> {
    let Ok(rd) = std::fs::read_dir(dir.join("client")) else { return Vec::new() };
    let mut names: Vec<String> = rd.map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    names.sort();
    names
}

/// Whether any file under `dir` holds `text`; the owner's socket and the locks (which Windows lets nobody else read) aside.
fn holds(dir: &Path, text: &str) -> bool {
    let found = |p: PathBuf| match p.extension().and_then(|e| e.to_str()) {
        Some("sock" | "lock") => false,
        _ if p.is_dir() => holds(&p, text),
        _ => std::fs::read(&p).unwrap().windows(text.len()).any(|w| w == text.as_bytes()),
    };
    std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()).any(found)
}

/// Makes every write of the recording's manifest fail, until the answer is dropped.
struct NoManifest(PathBuf);

impl NoManifest {
    fn of(dir: &Path) -> NoManifest {
        let tmp = dir.join(".manifest.json.tmp");
        std::fs::create_dir(&tmp).unwrap();
        NoManifest(tmp)
    }
}

impl Drop for NoManifest {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir(&self.0);
    }
}

#[test]
fn rows_are_on_disk_and_the_track_in_the_manifest_when_the_call_answers_on_both_paths() {
    for backend in ["native", "stock"] {
        let rig = Rig::new();
        let (id, dir) = rig.start(backend);
        let ask = json!({"id": id, "track": "agent", "label": "Agent", "color": "#FF8800", "rows": [
            {"kind": "span", "id": "s1", "title": "log in", "open": true},
            {"kind": "call", "title": "type", "args": {"text": SECRET}, "secret": ["/args/text"]},
        ]});
        let answer = rig.call(APPEND, ask).unwrap();
        let file = dir.join("client/agent.jsonl");
        let bytes = std::fs::metadata(&file).unwrap().len();
        assert_eq!(
            answer,
            json!({"id": id, "track": "agent", "written": 2, "moved": 0, "redacted_fields": 1, "count": 2, "bytes": bytes, "repeated": false}),
            "{backend}"
        );
        let answer = rig.call(APPEND, json!({"id": id, "track": "agent", "rows": [{"kind": "end", "id": "s1", "ok": true}]})).unwrap();
        assert_eq!((&answer["count"], &answer["bytes"]), (&json!(3), &json!(std::fs::metadata(&file).unwrap().len())));
        // The file's own is behind by the second call; a reader is told what is there.
        assert_eq!(rig.manifest(&id).tracks.client[0].count, 2);
        assert_eq!(rig.call("recording", json!({"id": id})).unwrap()["tracks"]["client"][0]["count"], 3);
        let mut m = rig.manifest(&id);
        recount(&dir, &mut m);
        let t = &m.tracks.client[0];
        assert_eq!((t.name.as_str(), t.file.as_str(), t.count, t.redacted_fields), ("agent", "client/agent.jsonl", 3, 1));
        assert_eq!((t.label.as_deref(), t.color.as_deref()), (Some("Agent"), Some("#ff8800")), "kept by a call without them");
        assert!(index_path(&file).is_file());
        assert!(!holds(&rig.root.join("recordings"), SECRET), "{backend}");
        let kinds: Vec<Value> = rows(&dir, "agent").iter().map(|r| r["kind"].clone()).collect();
        assert_eq!(kinds, ["span", "call", "end"]);
    }
}

#[test]
fn a_repeated_batch_is_answered_as_before_and_written_once() {
    let rig = Rig::new();
    let (id, dir) = rig.start("stock");
    let ask = json!({"id": id, "track": "steps", "batch": "b1", "rows": [point("one")]});
    let mut first = rig.call(APPEND, ask.clone()).unwrap();
    rig.call(APPEND, json!({"id": id, "track": "steps", "batch": "b2", "rows": [point("two")]})).unwrap();
    // Long after, when its rows' time would be refused.
    skip_ahead(60_000_000_000);
    let again = rig.call(APPEND, ask).unwrap();
    first["repeated"] = json!(true);
    assert_eq!(again, first);
    assert_eq!(titles(&dir, "steps"), ["one", "two"]);
    let e = rig.call(APPEND, json!({"id": id, "track": "steps", "batch": "b1", "rows": [point("other")]})).unwrap_err();
    assert!(e.contains("other rows"), "{e}");
    // A batch that was refused isn't remembered.
    let late = json!({"id": id, "track": "steps", "batch": "b3", "rows": [{"kind": "end", "id": "x"}]});
    assert_eq!(rig.call(APPEND, late.clone()).unwrap_err(), rig.call(APPEND, late).unwrap_err());
}

#[test]
fn a_call_with_one_bad_row_writes_none_and_makes_no_track() {
    let rig = Rig::new();
    let (id, dir) = rig.start("stock");
    let bad = |p: Value, says: &str| {
        let mut ask = json!({"id": id, "track": "steps"});
        ask.as_object_mut().unwrap().extend(p.as_object().unwrap().clone());
        let e = rig.call(APPEND, ask).unwrap_err();
        assert!(e.contains(says), "{e}");
    };
    bad(json!({"rows": [point("fine"), {"kind": "point"}]}), "`rows[1]`");
    bad(json!({"rows": [point("fine"), {"kind": "end", "id": "x"}]}), "`rows[1]`");
    bad(json!({"rows": [point("fine"), {"kind": "point", "title": "x", "t_ns": 3_600_000_000_000u64}]}), "after the recording's now");
    bad(json!({"rows": []}), "1 to 1000");
    bad(json!({"rows": vec![point("x"); MAX_CALL_ROWS + 1]}), "not 1001");
    bad(json!({"rows": [{"kind": "point", "title": "x", "body": "b".repeat(MAX_CALL_BYTES as usize)}]}), "at most 1048576");
    bad(json!({"rows": "x"}), "`rows` must be a list");
    bad(json!({"track": "../../x", "rows": [point("x")]}), "`track` is 1 to 32");
    bad(json!({"track": 3, "rows": [point("x")]}), "track");
    bad(json!({"label": "a\nb", "rows": [point("x")]}), "`label`");
    bad(json!({"color": "red", "rows": [point("x")]}), "`color`");
    bad(json!({"batch": "", "rows": [point("x")]}), "`batch`");
    assert!(files(&dir).is_empty() && rig.manifest(&id).tracks.client.is_empty());
}

#[test]
fn a_recording_has_a_most_of_tracks() {
    let rig = Rig::new();
    let (id, dir) = rig.start("stock");
    let add = |n: usize| rig.call(APPEND, json!({"id": id, "track": format!("t{n}"), "rows": [point("x")]}));
    (0..MAX_TRACKS).for_each(|n| drop(add(n).unwrap()));
    assert!(add(MAX_TRACKS).unwrap_err().contains("at most 16 client tracks"));
    assert!(add(0).is_ok(), "one it has still grows");
    assert_eq!((rig.manifest(&id).tracks.client.len(), files(&dir).len()), (MAX_TRACKS, 2 * MAX_TRACKS));
}

/// Two clients on one track, each sending every call twice: each row is there once, in time order.
#[test]
fn two_clients_at_once_lose_and_repeat_nothing() {
    let rig = Rig::new();
    let (id, dir) = rig.start("stock");
    std::thread::scope(|scope| {
        for client in 0..4 {
            let (rig, id) = (&rig, &id);
            // Two of them send the same batches, as a client and its own retry do.
            let client = client / 2;
            scope.spawn(move || {
                for n in 0..25 {
                    let name = format!("{client}-{n}");
                    rig.call(APPEND, json!({"id": id, "track": "steps", "batch": name, "rows": [point(&name)]})).unwrap();
                }
            });
        }
    });
    let mut got = titles(&dir, "steps");
    let times: Vec<i64> = rows(&dir, "steps").iter().map(|r| r["t"].as_i64().unwrap()).collect();
    assert!(times.is_sorted());
    got.sort();
    got.dedup();
    assert_eq!((got.len(), times.len()), (50, 50));
}

#[test]
fn a_new_track_that_cannot_be_written_leaves_nothing_and_can_be_sent_again() {
    let rig = Rig::new();
    let (id, dir) = rig.start("stock");
    let ask = json!({"id": id, "track": "steps", "batch": "b", "rows": [point("one")]});
    let block = NoManifest::of(&dir);
    assert!(rig.call(APPEND, ask.clone()).unwrap_err().contains("weren't written"));
    assert!(files(&dir).is_empty(), "{:?}", files(&dir));
    drop(block);
    // The track file itself can't be made, nor what is there removed, until it can.
    std::fs::create_dir_all(dir.join("client/steps.jsonl")).unwrap();
    assert!(rig.call(APPEND, ask.clone()).unwrap_err().contains("weren't written"));
    assert!(rig.call(APPEND, ask.clone()).unwrap_err().contains("can't be removed yet"));
    assert!(rig.manifest(&id).tracks.client.is_empty());
    std::fs::remove_dir(dir.join("client/steps.jsonl")).unwrap();
    assert_eq!(rig.call(APPEND, ask).unwrap()["repeated"], false);
    assert_eq!(titles(&dir, "steps"), ["one"]);
}

/// The rows are down and the manifest names the track: the call succeeded, and a retry must not write them twice.
#[test]
fn a_manifest_that_cannot_be_written_later_costs_no_rows() {
    let rig = Rig::new();
    let (id, dir) = rig.start("native");
    let add = |n: &str, label: &str| {
        let secret = json!({"kind": "text", "role": "user", "title": n, "body": SECRET, "secret": ["/body"]});
        rig.call(APPEND, json!({"id": id, "track": "steps", "batch": n, "label": label, "rows": [secret]})).unwrap()
    };
    add("one", "A");
    let block = NoManifest::of(&dir);
    assert!(add("two", "A").get("warning").is_none(), "only its count is behind");
    assert!(add("three", "B")["warning"].as_str().unwrap().contains("not the track's label"));
    assert_eq!(add("three", "B")["repeated"], true);
    drop(block);
    assert!(add("four", "B").get("warning").is_none());
    assert_eq!(rig.manifest(&id).tracks.client[0].label.as_deref(), Some("B"));
    add("five", "B");
    rig.call("record_stop", json!({"id": id})).unwrap();
    let t = &rig.manifest(&id).tracks.client[0];
    assert_eq!((t.count, t.redacted_fields, titles(&dir, "steps").len()), (5, 5, 5));
}

/// A row's rows and nothing else: ten calls after the first leave the manifest as it was.
#[test]
fn a_call_does_not_rewrite_the_manifest_for_its_count() {
    let rig = Rig::new();
    let (id, dir) = rig.start("stock");
    let add = |more: Value| {
        let mut ask = json!({"id": id, "track": "steps", "rows": [point("x")]});
        ask.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        rig.call(APPEND, ask).unwrap()
    };
    add(json!({"label": "Steps"}));
    let first = std::fs::read(dir.join("manifest.json")).unwrap();
    (0..10).for_each(|_| drop(add(json!({"label": "Steps"}))));
    assert_eq!(std::fs::read(dir.join("manifest.json")).unwrap(), first);
    add(json!({"color": "#010203"}));
    let t = &rig.manifest(&id).tracks.client[0];
    assert_eq!((t.label.as_deref(), t.color.as_deref(), t.count), (Some("Steps"), Some("#010203"), 12));
}

/// Rows go in under the lock every other writer of the recording takes.
#[test]
fn a_call_waits_for_who_holds_the_manifest() {
    let rig = Rig::new();
    let (id, dir) = rig.start("stock");
    let ask = json!({"id": id, "track": "steps", "rows": [point("x")]});
    rig.call(APPEND, ask.clone()).unwrap();
    let done = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|scope| {
        rig.rec
            .store
            .update("pixel", &id, |_| {
                scope.spawn(|| {
                    rig.call(APPEND, ask.clone()).unwrap();
                    done.store(true, Ordering::SeqCst);
                });
                std::thread::sleep(Duration::from_millis(200));
                assert!(!done.load(Ordering::SeqCst) && titles(&dir, "steps").len() == 1);
            })
            .unwrap();
    });
    assert_eq!(titles(&dir, "steps").len(), 2);
}

/// A delete that is halfway: the manifest is gone, its lock isn't yet.
#[test]
fn a_call_fails_at_once_when_the_manifest_is_gone() {
    let rig = Rig::new();
    let (id, dir) = rig.start("stock");
    let ask = json!({"id": id, "track": "steps", "rows": [point("x")]});
    rig.call(APPEND, ask.clone()).unwrap();
    std::fs::remove_file(dir.join("manifest.json")).unwrap();
    let (rec, (said, answer)) = (rig.rec.clone(), std::sync::mpsc::channel());
    std::thread::spawn(move || said.send(rec.call(APPEND, &ask, &mut pixel)));
    let answer = answer.recv_timeout(Duration::from_secs(20)).expect("the call doesn't wait for itself");
    assert!(answer.unwrap_err().contains("weren't written"));
}

/// A write that failed after some of its bytes: they are cut off, and the track goes on whole.
#[test]
fn what_a_failed_write_left_is_cut_off() {
    let rig = Rig::new();
    let (id, dir) = rig.start("stock");
    let add = |n: &str| rig.call(APPEND, json!({"id": id, "track": "steps", "rows": [point(n)]}));
    let before = add("one").unwrap()["bytes"].as_u64().unwrap();
    let file = dir.join("client/steps.jsonl");
    rig.rec.client_tracks.fail_after(&id, "steps", b"{\"t\":0,\"kind\":\"point\",\"title\":\"half\"}\n{\"t\"");
    assert!(add("two").unwrap_err().contains("weren't written"));
    assert_eq!(std::fs::metadata(&file).unwrap().len(), before);
    add("three").unwrap();
    assert_eq!(titles(&dir, "steps"), ["one", "three"]);
}

fn listed(rig: &Rig, id: &str, path: &str) -> Listed {
    let listing = rig.rec.store.files("pixel", id).unwrap();
    listing.files.into_iter().find(|f| f.path == path).unwrap()
}

/// #6298: what a listing says of a live track is there for good: a call adds to it, one that failed adds
/// nothing, and rows that could only be cut off later make it another version.
#[test]
fn a_live_tracks_listing_only_grows_or_is_another_version() {
    let rig = Rig::new();
    let (id, dir) = rig.start("stock");
    let add = |n: &str| rig.call(APPEND, json!({"id": id, "track": "steps", "rows": [point(n)]}));
    let half = b"{\"t\":0,\"kind\":\"point\",\"title\":\"half\"}\n";
    let (path, file) = ("client/steps.jsonl", dir.join("client/steps.jsonl"));
    add("one").unwrap();
    let one = listed(&rig, &id, path);
    let copy = std::fs::read(&file).unwrap();
    assert_eq!((&one.promise, one.bytes), (&Promise::Growing, copy.len() as u64));
    rig.rec.client_tracks.fail_after(&id, "steps", half);
    add("two").unwrap_err();
    assert_eq!(listed(&rig, &id, path), one);
    add("three").unwrap();
    let three = listed(&rig, &id, path);
    assert!(three.bytes > one.bytes && three.version == one.version);
    assert!(std::fs::read(&file).unwrap().starts_with(&copy));

    rig.rec.client_tracks.tear(&id, &file, "steps", half);
    let torn = listed(&rig, &id, path);
    assert_eq!(torn.bytes, three.bytes + half.len() as u64, "it can't be told from a row");
    add("four").unwrap();
    assert!(listed(&rig, &id, path).version > torn.version);
    assert_eq!(titles(&dir, "steps"), ["one", "three", "four"]);
}

/// #6298: rows put in the place of others are another version of the file, also when they are as long, and
/// the recording is whole again without anybody asking.
#[test]
fn an_import_in_a_tracks_place_is_another_version_and_is_sealed() {
    let rig = Rig::new();
    let (id, dir) = rig.finished();
    let ask = |title: &str| {
        let p = json!({"id": id, "track": "steps", "replace": true, "rows": [{"kind": "point", "title": title, "t_ns": 1}]});
        rig.call(IMPORT, p).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while !rig.rec.store.files("pixel", &id).unwrap().complete {
            assert!(std::time::Instant::now() < deadline, "it wasn't sealed");
            std::thread::sleep(Duration::from_millis(5));
        }
        listed(&rig, &id, "client/steps.jsonl")
    };
    let (a, b) = (ask("a"), ask("b"));
    assert_eq!(a.bytes, b.bytes);
    assert!(b.version > a.version);
    let Promise::Sealed { sha256, .. } = b.promise else { panic!("{b:?}") };
    let now = std::fs::read(dir.join("client/steps.jsonl")).unwrap();
    assert_eq!(sha256, Sealed::of_bytes("", &now).sha256);

    // A replacement that fails halfway leaves the old rows, and they are sealed again.
    let index = dir.join("client/steps.idx");
    std::fs::remove_file(&index).unwrap();
    std::fs::create_dir(&index).unwrap();
    let was = listed(&rig, &id, "client/steps.jsonl").version;
    let p = json!({"id": id, "track": "steps", "replace": true, "rows": [{"kind": "point", "title": "c", "t_ns": 1}]});
    assert!(rig.call(IMPORT, p).unwrap_err().contains("client/steps.jsonl"));
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while !rig.rec.store.files("pixel", &id).unwrap().complete {
        assert!(std::time::Instant::now() < deadline, "the old rows weren't sealed again");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(listed(&rig, &id, "client/steps.jsonl").version > was);
    assert_eq!(std::fs::read(dir.join("client/steps.jsonl")).unwrap(), now);
    std::fs::remove_dir(&index).unwrap();

    // Where that can't be said, the old rows stay.
    let journal = dir.join("files.jsonl");
    std::fs::remove_file(&journal).unwrap();
    std::fs::create_dir(&journal).unwrap();
    let p = json!({"id": id, "track": "steps", "replace": true, "rows": [{"kind": "point", "title": "c", "t_ns": 1}]});
    assert!(rig.call(IMPORT, p).unwrap_err().contains("files.jsonl"));
    assert_eq!(std::fs::read(dir.join("client/steps.jsonl")).unwrap(), now);
}

#[test]
fn a_client_folder_that_leads_elsewhere_is_not_written_through() {
    let rig = Rig::new();
    let (id, dir) = rig.start("stock");
    std::fs::write(dir.join("client"), "x").unwrap();
    let ask = json!({"id": id, "track": "steps", "rows": [point("x")]});
    assert!(rig.call(APPEND, ask.clone()).unwrap_err().contains("isn't a directory"));
    #[cfg(unix)]
    {
        let outside = rig.root.join("outside");
        std::fs::create_dir(&outside).unwrap();
        std::fs::remove_file(dir.join("client")).unwrap();
        std::os::unix::fs::symlink(&outside, dir.join("client")).unwrap();
        assert!(rig.call(APPEND, ask).unwrap_err().contains("isn't a directory"));
        assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0);
    }
}

#[test]
fn a_stopped_recording_takes_no_more_rows_and_lets_go_of_its_tracks() {
    let rig = Rig::new();
    let (id, dir) = rig.start("native");
    let ask = json!({"id": id, "track": "steps", "rows": [point("x")]});
    rig.call(APPEND, ask.clone()).unwrap();
    let e = rig.call(IMPORT, json!({"id": id, "track": "more", "rows": [point("x")]})).unwrap_err();
    assert!(e.contains("still running") && e.contains(APPEND), "{e}");
    rig.call(APPEND, ask.clone()).unwrap();
    // A stop that has begun to close the files: the take is still here, the state is not `recording`.
    rig.rec.store.update("pixel", &id, |m| m.state = State::Finalizing).unwrap();
    assert!(rig.call(APPEND, ask.clone()).unwrap_err().contains("has stopped"));
    let stopped = rig.call("record_stop", json!({"id": id})).unwrap();
    assert_eq!((&stopped["state"], &stopped["tracks"]["client"][0]["count"]), (&json!("complete"), &json!(2)));
    let e = rig.call(APPEND, ask).unwrap_err();
    assert!(e.contains("isn't running") && e.contains(IMPORT), "{e}");
    assert_eq!((titles(&dir, "steps").len(), rig.rec.client_tracks.len()), (2, (1, 0)), "its files are closed");
    for bad in [json!({"track": "a"}), json!({"id": "../x", "track": "a"}), json!({"id": "rec-20990101T000000-abcd", "track": "a"})] {
        assert!(rig.call(APPEND, bad.clone()).is_err() && rig.call(IMPORT, bad.clone()).is_err(), "{bad}");
    }
}

#[cfg(unix)]
#[test]
fn rows_sent_from_another_process_go_to_the_owner() {
    let rig = Rig::new();
    let (id, dir) = rig.start("stock");
    let other = recorders(&rig.root);
    let ask = json!({"id": id, "track": "steps", "batch": "b", "rows": [point("x")]});
    assert_eq!(other.call(APPEND, &ask, &mut pixel).unwrap()["repeated"], false);
    assert_eq!(rig.call(APPEND, ask).unwrap()["repeated"], true, "the owner knows the batch, whoever sent it");
    assert_eq!((titles(&dir, "steps").len(), other.client_tracks.len()), (1, (0, 0)));
}

#[test]
fn an_import_gives_the_file_live_calls_gave() {
    let rig = Rig::new();
    let (id, dir) = rig.start("native");
    let rows = [
        json!({"t_ns": 1, "kind": "span", "id": "a", "title": "step", "open": true}),
        json!({"t_ns": 2, "kind": "call", "title": "tap", "d_ns": 5, "args": {"pin": SECRET}, "secret": ["/args/pin"]}),
        json!({"t_ns": 9, "kind": "end", "id": "a", "ok": true}),
    ];
    for row in &rows {
        rig.call(APPEND, json!({"id": id, "track": "live", "rows": [row]})).unwrap();
    }
    rig.call("record_stop", json!({"id": id})).unwrap();
    let shuffled = [&rows[2], &rows[0], &rows[1]];
    let answer = rig.call(IMPORT, json!({"id": id, "track": "later", "rows": shuffled})).unwrap();
    let read = |f: &str| std::fs::read(dir.join("client").join(f)).unwrap();
    assert_eq!(read("live.jsonl"), read("later.jsonl"));
    assert_eq!(read("live.idx"), read("later.idx"));
    assert_eq!((&answer["written"], &answer["redacted_fields"], &answer["replaced"]), (&json!(3), &json!(1), &json!(false)));
    let m = rig.manifest(&id);
    assert_eq!(
        (m.tracks.client[0].count, m.tracks.client[0].redacted_fields),
        (m.tracks.client[1].count, m.tracks.client[1].redacted_fields)
    );
    assert!(!holds(&rig.root.join("recordings"), SECRET));
}

#[test]
fn an_import_from_a_file_places_wall_times_and_leaves_the_file() {
    let rig = Rig::new();
    let (id, dir) = rig.finished();
    let path = rig.root.join("transcript.jsonl");
    let text = "{\"kind\":\"text\",\"role\":\"user\",\"body\":\"hi\",\"t_ms\":1700000002000}\n\n{\"kind\":\"point\",\"title\":\"start\",\"t_ms\":1700000000000}";
    std::fs::write(&path, text).unwrap();
    let ask = json!({"id": id, "track": "agent", "path": path, "clock": "unix_ms", "label": "Agent"});
    rig.call(IMPORT, ask).unwrap();
    let got: Vec<ClientRow> = rows(&dir, "agent").into_iter().map(|v| serde_json::from_value(v).unwrap()).collect();
    assert_eq!(got.iter().map(|r| (r.t, r.kind.as_str())).collect::<Vec<_>>(), [(0, "point"), (2_000_000_000, "text")]);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), text);

    let refused = |more: Value, says: &str| {
        let mut ask = json!({"id": id, "track": "other"});
        ask.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        let e = rig.call(IMPORT, ask).unwrap_err();
        assert!(e.contains(says), "{e}");
    };
    refused(json!({"path": path}), "line 1: ");
    refused(json!({"path": path, "clock": "wall"}), "`clock` is");
    refused(json!({"path": path, "rows": []}), "one of them");
    refused(json!({}), "one of them");
    refused(json!({"path": rig.root.join("none.jsonl")}), "none.jsonl");
    refused(json!({"path": rig.root.join("recordings")}), "a regular file");
    refused(json!({"rows": [{"kind": "point", "title": "x", "t_ns": 10_000_000_001u64}]}), "all 1 rows are after the recording's end");
    std::fs::write(&path, " \n\n").unwrap();
    refused(json!({"path": path}), "no rows");
    std::fs::File::create(&path).unwrap().set_len((64 << 20) + 1).unwrap();
    refused(json!({"path": path}), "over the 64 MiB");
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("transcript.jsonl", rig.root.join("link.jsonl")).unwrap();
        refused(json!({"path": rig.root.join("link.jsonl")}), "a regular file");
    }
    assert_eq!(files(&dir), ["agent.idx", "agent.jsonl"], "a refused import leaves nothing");
}

/// Rows of every kind, live and imported, have what docs/recording-format.md's tables name and nothing else.
#[test]
fn every_field_of_a_row_is_the_formats() {
    let call = json!({"kind": "call", "title": "tap", "id": "c", "parent": "s", "body": "b", "ok": false, "args": {"password": SECRET},
        "result": [1], "error": "e", "data": {"n": 1}, "secret": ["/args/password"]});
    let with = |extra: Value| {
        let mut row = call.clone();
        row.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        row
    };
    let rig = Rig::new();
    let (id, dir) = rig.finished();
    let rows = json!([
        {"kind": "span", "title": "step", "id": "s", "open": true, "t_ns": 1},
        {"kind": "text", "role": "assistant", "body": "hi", "t_ns": 2},
        {"kind": "log", "level": "info", "source": "app", "body": "b", "t_ns": 3},
        {"kind": "point", "title": "p", "t_ns": 4},
        {"kind": "end", "id": "s", "ok": true, "t_ns": 5},
        with(json!({"t_ns": 9_500_000_000u64, "d_ns": 7})),
    ]);
    rig.call(IMPORT, json!({"id": id, "track": "agent", "label": "Agent", "color": "#a0b1c2", "rows": rows})).unwrap();
    crate::format_tests::check(&dir);
    assert_eq!(crate::format_tests::check_file(&dir, "client/agent.jsonl"), crate::format_tests::client_fields());

    let (id, dir) = rig.start("native");
    rig.call(APPEND, json!({"id": id, "track": "agent", "rows": [with(json!({"open": true}))]})).unwrap();
    crate::format_tests::check_file(&dir, "client/agent.jsonl");
    crate::format_tests::check_file(&dir, crate::format_tests::MANIFEST);
}

#[test]
fn an_import_again_changes_nothing_and_other_rows_need_replace() {
    let rig = Rig::new();
    let (id, dir) = rig.finished();
    let row = |t: u64| json!({"kind": "point", "title": t.to_string(), "t_ns": t});
    let ask = |rows: Vec<Value>, more: Value| {
        let mut p = json!({"id": id, "track": "steps", "rows": rows});
        p.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        rig.call(IMPORT, p)
    };
    let first = ask(vec![row(1), row(2)], json!({"label": "Steps"})).unwrap();
    let again = ask(vec![row(1), row(2)], json!({"label": "Steps"})).unwrap();
    assert_eq!((&again["unchanged"], &again["written"], &again["bytes"]), (&json!(true), &json!(0), &first["bytes"]));
    for (rows, more) in [(vec![row(1), row(3)], json!({})), (vec![row(1)], json!({})), (vec![row(1), row(2)], json!({"label": "Other"}))] {
        assert!(ask(rows, more).unwrap_err().contains("`replace: true`"));
    }
    assert_eq!(titles(&dir, "steps"), ["1", "2"]);

    // A long track's index must not outlive it.
    let far = (0..5).map(|i| row(i * 1_500_000_000)).collect();
    assert_eq!(ask(far, json!({"replace": true})).unwrap()["replaced"], true);
    assert_eq!(ask(vec![row(7)], json!({"replace": true})).unwrap()["count"], 1);
    assert_eq!(std::fs::read(dir.join("client/steps.idx")).unwrap().len(), 16);
    let m = rig.manifest(&id);
    assert_eq!((m.tracks.client.len(), m.tracks.client[0].count, m.tracks.client[0].label.as_deref()), (1, 1, Some("Steps")));
    assert_eq!((titles(&dir, "steps"), files(&dir)), (vec!["7".to_owned()], vec!["steps.idx".into(), "steps.jsonl".into()]));
}

#[test]
fn an_import_whose_manifest_cannot_be_written_leaves_no_file() {
    let rig = Rig::new();
    let (id, dir) = rig.finished();
    let ask = json!({"id": id, "track": "steps", "rows": [{"kind": "point", "title": "x", "t_ns": 1}]});
    let block = NoManifest::of(&dir);
    assert!(rig.call(IMPORT, ask.clone()).unwrap_err().contains("weren't written"));
    assert!(files(&dir).is_empty(), "{:?}", files(&dir));
    drop(block);
    assert_eq!(rig.call(IMPORT, ask).unwrap()["unchanged"], false);
}

/// A client whose answer was lost asks again when the recording is over: the rows were written, and it is told so.
#[test]
fn a_batch_repeated_after_the_stop_gets_its_answer() {
    let rig = Rig::new();
    let (id, _) = rig.start("native");
    let ask = json!({"id": id, "track": "steps", "batch": "b", "label": "Steps", "rows": [point("x")]});
    let mut first = rig.call(APPEND, ask.clone()).unwrap();
    first["repeated"] = json!(true);
    let with = |key: &str, value: &str| {
        let mut other = ask.clone();
        other[key] = json!(value);
        rig.call(APPEND, other)
    };
    for stopped in [false, true] {
        if stopped {
            rig.call("record_stop", json!({"id": id})).unwrap();
        }
        assert_eq!(rig.call(APPEND, ask.clone()).unwrap(), first);
        for (key, value) in [("label", "Other"), ("label", ""), ("color", "#000000")] {
            assert!(with(key, value).unwrap_err().contains("used for other rows"), "{key} {value}");
        }
    }
    assert!(with("batch", "new").unwrap_err().contains("isn't running"));
    rig.call("recording_delete", json!({"id": id})).unwrap();
    assert!(rig.call(APPEND, ask).unwrap_err().contains("no recording"));
}

#[test]
fn only_the_last_recordings_batches_are_kept() {
    let live = client_tracks::Live::default();
    (10..30).for_each(|n| live.fail_after(&format!("rec-{n}"), "t", b""));
    live.keep(|id| id == "rec-10");
    assert_eq!(live.len().0, KEPT + 1);
    live.keep(|_| false);
    assert_eq!(live.len().0, KEPT, "the oldest went");
}

/// Nothing else ends such a recording: the rows are what says how many there are and how far it got.
#[test]
fn a_recording_whose_process_died_counts_its_rows_from_the_file() {
    let rig = Rig::new();
    let (id, dir) = rig.finished();
    std::fs::create_dir(dir.join("client")).unwrap();
    let rows = "{\"t\":5,\"kind\":\"point\"}\n{\"t\":10000000000,\"kind\":\"text\",\"redacted\":[\"/body\"]}\n{\"t\":11000000000";
    std::fs::write(dir.join("client/steps.jsonl"), rows).unwrap();
    rig.rec
        .store
        .update("pixel", &id, |m| {
            m.state = State::Recording;
            m.tracks.client.push(ClientTrack { name: "steps".into(), file: "client/steps.jsonl".into(), count: 1, ..Default::default() });
        })
        .unwrap();
    let m = rig.call("recording", json!({"id": id})).unwrap();
    let t = &m["tracks"]["client"][0];
    assert_eq!((&m["state"], &t["count"], &t["redacted_fields"]), (&json!("partial"), &json!(2), &json!(1)));
    let row = json!({"kind": "point", "title": "x", "t_ns": 10_000_000_000u64});
    let answer = rig.call(IMPORT, json!({"id": id, "track": "more", "rows": [row]})).unwrap();
    assert_eq!((&answer["moved"], &answer["skipped"]), (&json!(0), &json!(0)), "a live call had this time");
}

#[test]
fn a_deleted_recordings_folder_is_not_made_again() {
    let rig = Rig::new();
    let (id, dir) = rig.finished();
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(client_dir(&dir).is_err() && !dir.exists());
    let on = client::Timeline { map: Default::default(), origin_mono_ns: 0, end_ns: 9 };
    let row = client::check(&json!({"kind": "point", "title": "x", "t_ns": 1}), client::Stamps::Recording, client::Place::Rows(0));
    let batch = client::arrange([row], client::Stamps::Recording, &on).unwrap();
    let named = client_tracks::Named::parse(&json!({"track": "steps"})).unwrap();
    assert!(client_tracks::import(&rig.rec.store, "pixel", &id, &named, &batch, false).is_err());
    // Deleted but for its folder, as when the delete is in the middle: that goes too.
    std::fs::create_dir(&dir).unwrap();
    assert!(client_tracks::import(&rig.rec.store, "pixel", &id, &named, &batch, false).is_err());
    assert!(!dir.exists());
}

#[test]
fn what_a_crash_left_of_an_import_goes_at_the_next_start() {
    let rig = Rig::new();
    let (id, dir) = rig.finished();
    rig.call(IMPORT, json!({"id": id, "track": "steps", "rows": [{"kind": "point", "title": "x", "t_ns": 1}]})).unwrap();
    let hour_ago = std::time::SystemTime::now() - Duration::from_secs(3601);
    let old = std::fs::FileTimes::new().set_modified(hour_ago);
    for name in [".0a1b2c.jsonl", ".0a1b2c.idx", ".now.jsonl", ".note", "steps.jsonl"] {
        let file = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("client").join(name)).unwrap();
        if name != ".now.jsonl" {
            file.set_times(old).unwrap();
        }
    }
    rig.start("stock");
    assert_eq!(files(&dir), [".note", ".now.jsonl", "steps.idx", "steps.jsonl"], "one being written now stays");
    sweep(&rig.root.join("none"));
}

/// An import may run for over an hour (the host slept): another process that starts keeps off its files.
#[test]
fn the_files_of_an_import_that_runs_stay_however_old() {
    let rig = Rig::new();
    let (id, dir) = rig.finished();
    rig.call(IMPORT, json!({"id": id, "track": "steps", "rows": [{"kind": "point", "title": "x", "t_ns": 1}]})).unwrap();
    let client = dir.join("client");
    let part = client_tracks::Part::new(&client).unwrap();
    let hour_ago = std::fs::FileTimes::new().set_modified(std::time::SystemTime::now() - Duration::from_secs(3601));
    std::fs::write(&part.file, "{}\n").unwrap();
    std::fs::write(index_path(&part.file), "").unwrap();
    for name in files(&dir) {
        std::fs::OpenOptions::new().append(true).open(client.join(name)).unwrap().set_times(hour_ago).unwrap();
    }
    let running = files(&dir);
    assert_eq!(running.len(), 5, "{running:?}");
    sweep(&dir);
    assert_eq!(files(&dir), running);
    drop(part);
    assert_eq!(files(&dir), ["steps.idx", "steps.jsonl"], "a finished one leaves nothing");
    // A lock file whose process died holds nothing.
    for name in [".0a1b2c.lock", ".0a1b2c.jsonl"] {
        std::fs::File::create(client.join(name)).unwrap().set_times(hour_ago).unwrap();
    }
    sweep(&dir);
    assert_eq!(files(&dir), ["steps.idx", "steps.jsonl"]);
}

/// The manifest on disk is behind after a burst; who asks gets the true count, from the take and from the file.
#[test]
fn a_reader_of_a_running_recording_gets_the_true_count() {
    let rig = Rig::new();
    let (id, _dir) = rig.start("stock");
    for _ in 0..3 {
        let row = json!({"kind": "call", "title": "x", "args": {"pin": SECRET}, "secret": ["/args/pin"]});
        rig.call(APPEND, json!({"id": id, "track": "steps", "rows": [row]})).unwrap();
    }
    assert_eq!(rig.manifest(&id).tracks.client[0].count, 1, "on disk it waits for a later append");
    let shown = |rec: &Arc<Recorders>| {
        let m = rec.call("recording", &json!({"id": id}), &mut pixel).unwrap();
        let t = &m["tracks"]["client"][0];
        (t["count"].as_u64(), t["redacted_fields"].as_u64())
    };
    assert_eq!(shown(&rig.rec), (Some(3), Some(3)));
    assert_eq!(shown(&recorders(&rig.root)).0, Some(3), "in a process that doesn't record it");
    // Who only wants the device doesn't pay for the count.
    let m = recorders(&rig.root).call("recording", &json!({"id": id, UNCOUNTED: true}), &mut pixel).unwrap();
    assert_eq!((&m["device"]["id"], &m["tracks"]["client"][0]["count"]), (&json!("pixel"), &json!(1)));
}

#[test]
fn a_time_the_clock_jumped_over_is_counted_in_the_answer() {
    let rig = Rig::new();
    let (id, _) = rig.finished();
    let slept = sim_core::clock::Snapshot { mono_ns: 3_000_000_000, unix_ns: 1_700_003_600_000_000_000 };
    rig.rec
        .store
        .update("pixel", &id, |m| {
            m.clock.snapshots.push(slept);
        })
        .unwrap();
    let rows = [1_700_000_001_000u64, 1_700_000_100_000].map(|t| json!({"kind": "point", "title": "x", "t_ms": t}));
    let out = rig.call(IMPORT, json!({"id": id, "track": "steps", "clock": "unix_ms", "rows": rows})).unwrap();
    assert_eq!((&out["written"], &out["jumped"], &out["ambiguous"]), (&json!(2), &json!(1), &json!(0)));
}

/// Of two `secret` lists a parser keeps one, and the other's value would be written: the text is refused.
#[test]
fn a_call_that_names_a_field_twice_is_refused_by_its_text() {
    let call = |row: &str| format!(r#"{{"method":"m","params":{{"id":"r","track":"t","rows":[{row}]}}}}"#);
    let twice = call(r#"{"kind":"call","title":"x","args":{"pin":"hunter2"},"secret":["/args/pin"],"secret":[]}"#);
    let escaped = call(r#"{"kind":"call","title":"hunter2","secret":["/title"],"s\u0065cret":[]}"#);
    for method in [APPEND, IMPORT] {
        for text in [&twice, &escaped] {
            let e = check_once(method, text.as_bytes()).unwrap_err();
            assert!(e.starts_with("`rows` must be ") && !e.contains("hunter2") && !e.contains("/args/pin"), "{e}");
        }
        check_once(method, call(r#"{"kind":"call","title":"x"},{"kind":"call","title":"x"}"#).as_bytes()).unwrap();
    }
    check_once("record_mark", twice.as_bytes()).unwrap();
}

#[test]
fn the_two_methods_are_in_the_table_and_an_append_goes_to_the_owner() {
    assert!(is_method(APPEND) && is_method(IMPORT));
    assert!(OWNER_ROUTED.contains(&APPEND) && !OWNER_ROUTED.contains(&IMPORT));
    for (_, params, help) in CLIENT_TRACK_METHODS {
        for name in params.split(", ").flat_map(|p| p.split(" | ")).map(|p| p.split(['?', '(']).next().unwrap()) {
            assert!(help.contains(name), "the help doesn't say what `{name}` is");
        }
    }
}

/// The rows come back a page at a time, by time and by text, while it records and after, redacted unless `reveal`.
#[test]
fn a_clients_rows_page_as_any_track_does() {
    let rig = Rig::new();
    let (id, _) = rig.start("stock");
    let read = |p: Value| {
        let mut all = json!({"id": id, "track": "client"});
        all.as_object_mut().unwrap().extend(p.as_object().unwrap().clone());
        rig.call("recording_events", all)
    };
    assert_eq!(read(json!({})).unwrap_err(), "the recording has no client track");
    let rows: Vec<Value> =
        (0..5).map(|n| json!({"kind": "point", "title": format!("step {n}"), "body": "token=tok-7", "t_ns": n})).collect();
    rig.call(APPEND, json!({"id": id, "track": "agent", "rows": rows})).unwrap();
    let page = read(json!({"limit": 2, "from_ns": 1})).unwrap();
    let titles =
        |page: &Value| page["rows"].as_array().unwrap().iter().map(|r| r["title"].as_str().unwrap().to_owned()).collect::<Vec<_>>();
    assert_eq!(
        (titles(&page), &page["source"], &page["redacted"]),
        (vec!["step 1".into(), "step 2".into()], &json!("agent"), &json!(true))
    );
    assert_eq!(page["rows"][0]["body"], "token=[redacted]");
    let next = read(json!({"limit": 9, "to_ns": 4, "cursor": page["next_cursor"]})).unwrap();
    assert_eq!((titles(&next), &next["next_cursor"]), (vec!["step 3".to_owned()], &Value::Null));
    // A search can't confirm a secret that isn't shown.
    assert_eq!(titles(&read(json!({"q": "STEP 4"})).unwrap()), ["step 4"]);
    assert!(titles(&read(json!({"q": "tok-7"})).unwrap()).is_empty());
    assert_eq!(titles(&read(json!({"q": "tok-7", "reveal": true})).unwrap()).len(), 5);

    rig.call(APPEND, json!({"id": id, "track": "steps", "rows": [{"kind": "point", "title": "one"}]})).unwrap();
    assert_eq!(read(json!({})).unwrap_err(), "the recording has several client tracks (agent, steps): pass `source`");
    assert_eq!(read(json!({"source": "x"})).unwrap_err(), "no client track `x` (it has agent, steps)");
    assert_eq!(titles(&read(json!({"source": "steps"})).unwrap()), ["one"]);
}

/// In a Perfetto trace a call that began before the range is joined to the end after it, and no secret is in it.
#[test]
fn a_perfetto_export_draws_a_clients_rows() {
    let rig = Rig::new();
    let (id, _) = rig.finished();
    let rows = json!([
        {"kind": "call", "id": "c", "title": "log_in", "open": true, "args": {"token": "tok-8"}, "t_ns": 1_000},
        {"kind": "point", "title": "early", "t_ns": 1_500},
        {"kind": "text", "role": "user", "body": "password=pw-8", "t_ns": 2_500},
        {"kind": "end", "id": "c", "error": "refused", "t_ns": 4_000},
    ]);
    rig.call(IMPORT, json!({"id": id, "track": "agent", "label": "Ann in /Users/ann", "rows": rows})).unwrap();
    for (reveal, range, count) in [(false, json!({"from_ns": 2_000, "to_ns": 3_000}), 2), (true, Value::Null, 3)] {
        let path = rig.root.join("trace");
        let p = json!({"id": id, "format": "perfetto", "path": path.to_str(), "range": range, "reveal": reveal});
        let answer = rig.call("recording_export", p).unwrap();
        assert_eq!((&answer["rows"]["client"], &answer["warnings"]), (&json!(count), &json!([])));
        let bytes = std::fs::read(&path).unwrap();
        let has = |text: &str| bytes.windows(text.len()).any(|w| w == text.as_bytes());
        assert!(has("log_in") && has("refused") && has("client agent: Ann in"), "reveal: {reveal}");
        assert_eq!([has("tok-8"), has("pw-8"), has("/Users/ann"), has("early")], [reveal; 4]);
        let trace = sim_core::perfetto::read(&bytes).unwrap();
        assert_eq!(trace.track_events.iter().filter(|e| e.phase == sim_core::perfetto::Phase::End).count(), 1);
    }
}

/// Ids that hold a secret still join a row to its own end, both rows' `data` are redacted, and so is the label.
#[test]
fn a_perfetto_export_joins_rows_whose_ids_are_redacted() {
    let rig = Rig::new();
    let (id, _) = rig.finished();
    let rows = json!([
        {"kind": "span", "id": "token:1", "title": "one", "open": true, "t_ns": 1_000, "data": {"token": "tok-a"}},
        {"kind": "span", "id": "token:2", "title": "two", "open": true, "t_ns": 2_000},
        {"kind": "end", "id": "token:2", "t_ns": 3_000},
        {"kind": "end", "id": "token:1", "t_ns": 7_000, "data": {"token": "tok-b"}},
    ]);
    rig.call(IMPORT, json!({"id": id, "track": "agent", "label": "run token=tok-c", "rows": rows})).unwrap();
    let export = |format: &str| {
        let path = rig.root.join(format);
        rig.call("recording_export", json!({"id": id, "format": format, "path": path.to_str()})).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        assert!(!bytes.windows(4).any(|w| w == b"tok-"), "{format}");
        bytes
    };
    export("bundle");
    let trace = sim_core::perfetto::read(&export("perfetto")).unwrap();
    let mut open = Vec::new();
    let mut spans = Vec::new();
    for e in &trace.track_events {
        match e.phase {
            sim_core::perfetto::Phase::Begin => open.push((e.name.to_string(), e.ts)),
            sim_core::perfetto::Phase::End => spans.extend(open.pop().map(|(name, from)| (name, e.ts - from))),
            _ => {}
        }
    }
    assert_eq!(spans, [("two".to_owned(), 1_000), ("one".to_owned(), 6_000)]);
}

/// A manifest made elsewhere can't have a client's rows read by a log's rules, which redact only a message.
#[test]
fn a_log_entry_that_names_a_clients_file_is_no_log() {
    use sim_recording::recording::LogTrack;
    let rig = Rig::new();
    let (id, _) = rig.finished();
    let rows = json!([{"kind": "point", "title": "token=tok-9", "t_ns": 1}]);
    rig.call(IMPORT, json!({"id": id, "track": "agent", "rows": rows})).unwrap();
    let odd = LogTrack { source: "odd".into(), file: "client/agent.jsonl".into(), ..Default::default() };
    rig.rec.store.update("pixel", &id, |m| m.tracks.logs.push(odd)).unwrap();
    let read = rig.call("recording_events", json!({"id": id, "track": "logs", "source": "odd"}));
    assert!(read.is_err(), "{read:?}");
    for format in ["bundle", "perfetto"] {
        let path = rig.root.join(format);
        rig.call("recording_export", json!({"id": id, "format": format, "path": path.to_str()})).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        let has = |text: &str| bytes.windows(text.len()).any(|w| w == text.as_bytes());
        assert!(has("token=[redacted]") && !has("tok-9") && !has("\"odd\"") && !has("logs odd"), "{format}");
    }
}
