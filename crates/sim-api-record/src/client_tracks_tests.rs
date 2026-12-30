//! `record_track_append` and `recording_track_import` (#6296): on running takes of both paths (the
//! native one on fake media, the stock one on a `screenrecord` that never ends) and on finished
//! fixture recordings.

#![allow(clippy::unwrap_used)]

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use sim_core::scratch::Scratch;
use sim_recording::recording::client::{ClientRow, MAX_CALL_BYTES, MAX_CALL_ROWS, MAX_TRACKS};
use sim_recording::recording::track::{TrackReader, index_path};
use sim_recording::recording::{Manifest, State};

use super::client_tracks::{APPEND, CLIENT_TRACK_METHODS, IMPORT};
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
fn rows_are_on_disk_and_in_the_manifest_when_the_call_answers_on_both_paths() {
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
        let m = rig.manifest(&id);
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
    bad(json!({"rows": "x"}), "`rows` is a list");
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
    assert_eq!((got.len(), times.len(), rig.manifest(&id).tracks.client[0].count), (50, 50, 50));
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
fn a_manifest_that_cannot_be_written_later_is_a_warning_and_its_counts_catch_up() {
    let rig = Rig::new();
    let (id, dir) = rig.start("stock");
    let add = |n: &str| {
        let secret = json!({"kind": "text", "role": "user", "title": n, "body": SECRET, "secret": ["/body"]});
        rig.call(APPEND, json!({"id": id, "track": "steps", "batch": n, "rows": [secret]})).unwrap()
    };
    add("one");
    let block = NoManifest::of(&dir);
    assert!(add("two")["warning"].as_str().unwrap().contains("behind"));
    assert_eq!(add("two")["repeated"], true);
    assert_eq!(rig.manifest(&id).tracks.client[0].count, 1);
    drop(block);
    assert!(add("three").get("warning").is_none());
    let t = &rig.manifest(&id).tracks.client[0];
    assert_eq!((t.count, t.redacted_fields, titles(&dir, "steps").len()), (3, 3, 3));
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
    // A stop that has begun to close the files: the take is still here, the state is not `recording`.
    rig.rec.store.update("pixel", &id, |m| m.state = State::Finalizing).unwrap();
    assert!(rig.call(APPEND, ask.clone()).unwrap_err().contains("has stopped"));
    let stopped = rig.call("record_stop", json!({"id": id})).unwrap();
    assert_eq!((&stopped["state"], &stopped["tracks"]["client"][0]["count"]), (&json!("complete"), &json!(1)));
    let e = rig.call(APPEND, ask).unwrap_err();
    assert!(e.contains("isn't running") && e.contains(IMPORT), "{e}");
    assert_eq!((titles(&dir, "steps").len(), rig.rec.client_tracks.len()), (1, 0));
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
    assert_eq!((titles(&dir, "steps").len(), other.client_tracks.len()), (1, 0));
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
    refused(json!({"rows": [{"kind": "point", "title": "x", "t_ns": 9_000_000_001u64}]}), "after the recording's end");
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

/// The next pull request puts these in the method table; until then nothing outside this crate calls them.
#[test]
fn the_two_methods_are_ready_for_the_table_and_not_in_it() {
    for (method, params, help) in CLIENT_TRACK_METHODS {
        assert!(!is_method(method) && !OWNER_ROUTED.contains(&method));
        for name in params.split(", ").flat_map(|p| p.split(" | ")).map(|p| p.trim_end_matches('?')) {
            assert!(help.contains(name), "{method}'s help doesn't say what `{name}` is");
        }
    }
}
