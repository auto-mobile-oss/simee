//! `recording_export {format: "bundle"}` (#1051) on a fixture recording with a secret in every
//! place the rules cover: what the archive holds, what it leaves out, and that a failed or
//! canceled export leaves nothing at `path`.

#![allow(clippy::unwrap_used)]

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use sim_recording::recording::tar::entries;
use sim_recording::recording::{Attachment, Audio, Manifest, Video, VideoState};

use super::export_bundle::{is_plain_file, plain_manifest};
use super::read_tests::{Rig, event, logs_fixture, ms, write_track};

/// The secrets the fixture holds outside its video: typed text, an argument, an SMS and a console
/// command, a log message, a query value and a header, and an attachment's contents.
const SECRETS: [&str; 8] = ["hunter2-typed", "tok-9", "otp-482913", "otp-771155", "hunter2", "KEY123", "sekrit", "attach-secret"];

/// Held by every test that sets [`super::export_bundle::AFTER_LIST`]: one slot, tests in parallel.
static HOOK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn hook_lock() -> std::sync::MutexGuard<'static, ()> {
    HOOK.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn fixture(rig: &Rig) -> (String, PathBuf) {
    let id = logs_fixture(rig);
    let dir = rig.rec.store.dir("pixel", &id).unwrap();
    write_track(
        &dir.join("events.jsonl"),
        &[
            event(ms(1), "type", json!({"text": "hunter2-typed"})),
            event(ms(2), "launch", json!({"bundle_id": "com.app", "token": "tok-9"})),
            event(ms(4), "sms", json!({"from": "+15550100", "text": "otp-482913"})),
            event(ms(5), "console", json!({"command": "sms send 555 otp-771155"})),
            event(ms(50), "tap", json!({"x": 1, "y": 2})),
        ],
    );
    write_track(
        &dir.join("network/flows.jsonl"),
        &[json!({"t": ms(1), "end": ms(2), "method": "GET", "url": "https://api.test/v1?api_key=KEY123&page=2", "status": 200,
            "headers": {"Authorization": "Bearer sekrit", "Accept": "text/html"}})],
    );
    write_track(
        &dir.join("perf/samples.jsonl"),
        &[json!({"t": ms(1), "m": "cpu.pct", "v": 3.5}), json!({"t": ms(60), "m": "cpu.pct", "v": 4.0})],
    );
    std::fs::create_dir_all(dir.join("video")).unwrap();
    std::fs::write(dir.join("video/init.mp4"), b"init-bytes").unwrap();
    std::fs::write(dir.join("video/seg-000000.m4s"), vec![9u8; 3000]).unwrap();
    std::fs::write(dir.join("video/index.jsonl"), "{\"seq\":0,\"t_ns\":0,\"end_ns\":2000000000}\n").unwrap();
    std::fs::create_dir_all(dir.join("attachments")).unwrap();
    std::fs::write(dir.join("attachments/app.perfetto-trace"), b"cmdline attach-secret").unwrap();
    rig.rec
        .store
        .update("pixel", &id, |m| {
            m.attachments.push(Attachment {
                name: "app.perfetto-trace".into(),
                path: "attachments/app.perfetto-trace".into(),
                kind: "perfetto".into(),
                ..Default::default()
            });
            m.tracks.events = Some(sim_recording::recording::EventsTrack { file: "events.jsonl".into(), count: 5, ..Default::default() });
            m.tracks.network =
                Some(sim_recording::recording::NetworkTrack { file: "network/flows.jsonl".into(), count: 1, ..Default::default() });
        })
        .unwrap();
    (id, dir)
}

fn export(rig: &Rig, id: &str, out: &Path, extra: Value) -> Result<Value, String> {
    let mut p = json!({"id": id, "format": "bundle", "path": out.to_str().unwrap()});
    p.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    rig.call("recording_export", p)
}

fn contains(haystack: &[u8], needle: &str) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle.as_bytes())
}

/// The archive's files by name, without the leading `<id>/`.
fn files(out: &Path, id: &str) -> Vec<(String, Vec<u8>)> {
    let bytes = std::fs::read(out).unwrap();
    entries(&bytes)
        .unwrap()
        .into_iter()
        .map(|(name, data)| (name.strip_prefix(&format!("{id}/")).unwrap_or_else(|| panic!("{name} is under the id")).to_owned(), data))
        .collect()
}

fn file<'a>(files: &'a [(String, Vec<u8>)], name: &str) -> &'a [u8] {
    &files.iter().find(|(n, _)| n == name).unwrap_or_else(|| panic!("no {name} in {:?}", files.iter().map(|f| &f.0).collect::<Vec<_>>())).1
}

fn rows(bytes: &[u8]) -> Vec<Value> {
    std::str::from_utf8(bytes).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect()
}

#[test]
fn a_bundle_holds_no_secret_outside_its_video_and_says_what_it_redacted_and_left_out() {
    let rig = Rig::new();
    let (id, dir) = fixture(&rig);
    let before = std::fs::read(dir.join("events.jsonl")).unwrap();
    let out = rig.root.join("out.tar");
    let answer = export(&rig, &id, &out, json!({})).unwrap();
    let bytes = std::fs::read(&out).unwrap();
    assert_eq!((answer["redacted"].as_bool(), answer["bytes"].as_u64()), (Some(true), Some(bytes.len() as u64)));
    assert!(answer["warnings"].as_array().unwrap().iter().any(|w| w == "video_unredacted"), "{answer}");
    for secret in SECRETS {
        assert!(!contains(&bytes, secret), "`{secret}` is in the redacted bundle");
    }
    let files = files(&out, &id);
    let names: Vec<&str> = files.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(
        names,
        [
            "manifest.json",
            "events.jsonl",
            "logs/logcat.jsonl",
            "logs/console.jsonl",
            "network/flows.jsonl",
            "perf/samples.jsonl",
            "video/index.jsonl",
            "video/init.mp4",
            "video/seg-000000.m4s"
        ]
    );
    assert_eq!(file(&files, "video/seg-000000.m4s"), vec![9u8; 3000].as_slice(), "the video is as it is");
    let m: Manifest = serde_json::from_slice(file(&files, "manifest.json")).unwrap();
    assert_eq!((m.redaction.state.as_str(), m.redaction.rules), ("redacted", sim_core::redact::RULES));
    assert_eq!(m.redaction.tracks, ["events", "logs", "network"]);
    assert_eq!(m.redaction.omitted, ["attachments/app.perfetto-trace"]);
    assert!(m.attachments.is_empty());
    assert_eq!(m.tracks.events.as_ref().unwrap().count, 5);
    // What the rows are for stays, `t` first.
    let events = file(&files, "events.jsonl");
    assert!(std::str::from_utf8(events).unwrap().lines().all(|l| l.starts_with("{\"t\":")));
    assert_eq!(rows(events)[1]["args"]["bundle_id"], "com.app");
    let flow = std::str::from_utf8(file(&files, "network/flows.jsonl")).unwrap();
    assert!(flow.starts_with(&format!("{{\"t\":{},\"end\":{}", ms(1), ms(2))) && flow.contains("api_key=[redacted]&page=2"), "{flow}");
    assert_eq!(rows(file(&files, "logs/logcat.jsonl"))[0]["msg"], "connected");
    // The recording is untouched.
    assert_eq!(std::fs::read(dir.join("events.jsonl")).unwrap(), before);
    assert_eq!(rig.call("recording", json!({"id": id, "reveal": true})).unwrap()["redaction"]["state"], "raw");
}

#[test]
fn reveal_bundles_the_secrets_and_the_attachments_and_still_warns_of_the_video() {
    let rig = Rig::new();
    let (id, _) = fixture(&rig);
    let out = rig.root.join("out.tar");
    let answer = export(&rig, &id, &out, json!({"reveal": true})).unwrap();
    assert_eq!(answer["redacted"], false);
    assert!(answer["warnings"].as_array().unwrap().iter().any(|w| w == "video_unredacted"), "{answer}");
    let bytes = std::fs::read(&out).unwrap();
    for secret in SECRETS {
        assert!(contains(&bytes, secret), "`{secret}` is in the revealed bundle as recorded");
    }
    let files = files(&out, &id);
    assert_eq!(file(&files, "attachments/app.perfetto-trace"), b"cmdline attach-secret");
    let m: Manifest = serde_json::from_slice(file(&files, "manifest.json")).unwrap();
    assert_eq!((m.redaction.state.as_str(), m.attachments.len()), ("raw", 1));
}

/// #6294: a range has the state it begins with, which is from before it.
#[test]
fn a_range_begins_with_how_the_device_was_held() {
    use sim_recording::recording::DeviceStateTrack;
    let rig = Rig::new();
    let (id, dir) = fixture(&rig);
    let held: Vec<Value> = [1, 2, 4, 90].iter().map(|t| json!({"t": ms(*t), "hinge": t})).collect();
    write_track(&dir.join("device_state.jsonl"), &held);
    let track = DeviceStateTrack { file: "device_state.jsonl".into(), count: 4, ..Default::default() };
    rig.rec.store.update("pixel", &id, |m| m.tracks.device_state = Some(track.clone())).unwrap();
    let out = rig.root.join("out.tar");
    let answer = export(&rig, &id, &out, json!({"range": {"from_ns": ms(3), "to_ns": ms(55)}})).unwrap();
    let files = files(&out, &id);
    assert_eq!(rows(file(&files, "device_state.jsonl")), held[1..3]);
    let m: Manifest = serde_json::from_slice(file(&files, "manifest.json")).unwrap();
    assert_eq!((m.tracks.device_state.unwrap().count, &answer["rows"]["device_state.jsonl"]), (2, &json!(2)));
}

/// #6294: the tracks a bundle hasn't got are named, in its manifest and in the answer, with why.
#[test]
fn a_bundle_names_the_tracks_it_has_not_got() {
    use sim_recording::recording::{ClientTrack, DeviceStateTrack};
    let rig = Rig::new();
    let (id, dir) = fixture(&rig);
    // simee's own list of the finished files is no part of the recording, and isn't said to be left out.
    std::fs::write(dir.join("files.jsonl"), "{}\n").unwrap();
    rig.rec
        .store
        .update("pixel", &id, |m| {
            m.tracks.client = vec![ClientTrack { name: "a".into(), file: "client/a.jsonl".into(), ..Default::default() }];
            m.tracks.device_state = Some(DeviceStateTrack { file: "device_state.jsonl".into(), ..Default::default() });
        })
        .unwrap();
    for reveal in [false, true] {
        let out = rig.root.join(format!("out-{reveal}.tar"));
        let answer = export(&rig, &id, &out, json!({"reveal": reveal})).unwrap();
        let files = files(&out, &id);
        let m: Manifest = serde_json::from_slice(file(&files, "manifest.json")).unwrap();
        for (name, why) in [("client/a.jsonl", "missing"), ("device_state.jsonl", "missing")] {
            assert_eq!((&answer["omitted_why"][name], &m.redaction.extra["omitted_why"][name]), (&json!(why), &json!(why)));
            assert!(m.redaction.omitted.iter().any(|o| o == name), "{:?}", m.redaction.omitted);
            assert!(answer["omitted"].as_array().unwrap().iter().any(|o| o == name), "{answer}");
            assert!(files.iter().all(|(n, _)| n != name));
        }
        assert!(m.tracks.client.is_empty() && m.tracks.device_state.is_none());
        assert!(files.iter().all(|(n, _)| n != "files.jsonl") && !answer["omitted"].to_string().contains("files.jsonl"), "{answer}");
    }
}

/// #6296: a client's rows are bounded and redacted, an open row and its end stay together, and the manifest
/// counts what is there.
#[test]
fn a_bundles_client_tracks_are_cut_whole_redacted_and_counted() {
    use sim_recording::recording::ClientTrack;
    let rig = Rig::new();
    let (id, dir) = fixture(&rig);
    let marked = json!({"t": ms(3), "kind": "call", "id": "c", "title": "log_in", "open": true,
        "args": {"password": "[redacted]", "token": "tok-args"}, "redacted": ["/args/password"]});
    write_track(
        &dir.join("client/a.jsonl"),
        &[
            json!({"t": ms(1), "kind": "point", "title": "before", "data": [1], "redacted": ["/body"]}),
            marked,
            json!({"t": ms(20), "kind": "log", "level": "info", "body": "password=pw-body at /Users/ann/x"}),
            json!({"t": ms(90), "kind": "end", "id": "c", "ok": true}),
            json!({"t": ms(95), "kind": "point", "title": "after"}),
        ],
    );
    let track = ClientTrack { name: "a".into(), file: "client/a.jsonl".into(), count: 5, redacted_fields: 2, ..Default::default() };
    // The same file named twice is one file of the bundle.
    rig.rec.store.update("pixel", &id, |m| m.tracks.client = vec![track.clone(), track]).unwrap();
    let ask = |name: &str, extra: Value| {
        let out = rig.root.join(name);
        let answer = export(&rig, &id, &out, extra).unwrap();
        let files = files(&out, &id);
        assert_eq!(files.iter().filter(|(n, _)| n == "client/a.jsonl").count(), 1);
        let m: Manifest = serde_json::from_slice(file(&files, "manifest.json")).unwrap();
        (answer, rows(file(&files, "client/a.jsonl")), m)
    };
    let (answer, rows, m) = ask("cut.tar", json!({"range": {"from_ns": ms(10), "to_ns": ms(30)}}));
    let kinds: Vec<_> = rows.iter().map(|r| r["kind"].as_str().unwrap()).collect();
    assert_eq!(kinds, ["call", "log", "end"], "the call began before the range and ends after it");
    assert_eq!(rows[0]["args"], json!({"password": "[redacted]", "token": "[redacted]"}));
    assert_eq!(rows[1]["body"], "password=[redacted] at ~/x");
    assert_eq!((m.tracks.client[0].count, m.tracks.client[0].redacted_fields, &answer["rows"]["client/a.jsonl"]), (3, 1, &json!(3)));
    assert!(m.redaction.tracks.iter().any(|t| t == "client"), "{:?}", m.redaction.tracks);
    let (_, rows, m) = ask("all.tar", json!({"reveal": true}));
    assert_eq!((rows.len(), m.tracks.client[0].redacted_fields, m.redaction.tracks.len()), (5, 2, 0));
    assert_eq!((&rows[1]["args"]["token"], &rows[2]["body"]), (&json!("tok-args"), &json!("password=pw-body at /Users/ann/x")));
}

#[test]
fn a_range_bounds_the_tracks_and_counts_what_is_left() {
    let rig = Rig::new();
    let (id, _) = fixture(&rig);
    let out = rig.root.join("out.tar");
    let answer = export(&rig, &id, &out, json!({"range": {"from_ns": ms(3), "to_ns": ms(55)}})).unwrap();
    let files = files(&out, &id);
    let events = rows(file(&files, "events.jsonl"));
    assert_eq!(events.iter().map(|e| e["type"].as_str().unwrap()).collect::<Vec<_>>(), ["sms", "console", "tap"]);
    assert!(rows(file(&files, "perf/samples.jsonl")).is_empty(), "both samples are outside");
    let m: Manifest = serde_json::from_slice(file(&files, "manifest.json")).unwrap();
    assert_eq!(m.tracks.events.as_ref().unwrap().count, 3);
    assert_eq!(m.tracks.network.as_ref().unwrap().count, 0, "the flow ended before the range");
    assert_eq!(answer["rows"]["events.jsonl"], 3);
}

/// What is beside `out` in its directory, other than `keep`.
fn litter(out: &Path, keep: &[&str]) -> Vec<String> {
    std::fs::read_dir(out.parent().unwrap())
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("out.tar") && !keep.contains(&n.as_str()))
        .collect()
}

#[test]
fn a_failed_export_leaves_nothing_at_its_path() {
    let rig = Rig::new();
    let (id, dir) = fixture(&rig);
    // An attachment outside the recording is refused, whatever the manifest says.
    rig.rec.store.update("pixel", &id, |m| m.attachments[0].path = "../app.perfetto-trace".into()).unwrap();
    assert!(dir.join("attachments/app.perfetto-trace").is_file());
    let out = rig.root.join("out.tar");
    let err = export(&rig, &id, &out, json!({"reveal": true})).unwrap_err();
    assert!(err.contains("app.perfetto-trace"), "{err}");
    assert!(!out.exists() && litter(&out, &[]).is_empty(), "{:?}", litter(&out, &[]));
}

/// Unpacks the bundle at `out` into a store of its own.
fn unpack(out: &Path, id: &str) -> (Rig, PathBuf) {
    let rig = Rig::new();
    let dir = rig.rec.store.dir("pixel", id).unwrap();
    for (name, data) in files(out, id) {
        let path = dir.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, data).unwrap();
    }
    (rig, dir)
}

fn manifest_in(out: &Path, id: &str) -> Manifest {
    serde_json::from_slice(file(&files(out, id), "manifest.json")).unwrap()
}

/// #6294: what can't be read isn't what the recording hasn't got. A link to itself can't be read by anyone, root included.
#[cfg(unix)]
#[test]
fn a_part_that_cannot_be_read_fails_the_export_and_is_not_said_to_be_missing() {
    for part in ["audio", "video", "video.webm", "events.jsonl", "device_state.jsonl"] {
        let rig = Rig::new();
        let (id, dir) = fixture(&rig);
        let path = dir.join(part);
        if path.is_dir() {
            std::fs::remove_dir_all(&path).unwrap();
        } else if path.exists() {
            std::fs::remove_file(&path).unwrap();
        }
        std::os::unix::fs::symlink(&path, &path).unwrap();
        let out = rig.root.join("out.tar");
        let err = export(&rig, &id, &out, json!({})).expect_err(part);
        assert!(err.contains(part), "{part}: {err}");
        assert!(!out.exists(), "{part}");
    }
}

#[cfg(unix)]
#[test]
fn a_directory_without_read_permission_fails_the_export() {
    use std::os::unix::fs::PermissionsExt as _;
    for part in ["audio", "video", "notes"] {
        let rig = Rig::new();
        let (id, dir) = fixture(&rig);
        std::fs::create_dir_all(dir.join(part)).unwrap();
        std::fs::write(dir.join(part).join("index.jsonl"), "{}\n").unwrap();
        let mode = |bits| std::fs::set_permissions(dir.join(part), std::fs::Permissions::from_mode(bits)).unwrap();
        mode(0o000);
        let root = std::fs::read_dir(dir.join(part)).is_ok();
        let result = export(&rig, &id, &rig.root.join("out.tar"), json!({}));
        mode(0o755);
        // Root reads it all the same.
        assert!(root || result.as_ref().is_err_and(|e| e.contains(part)), "{part}: {result:?}");
    }
}

/// #6294: a bundle of an unpacked bundle still says what the first one left out, and why.
#[test]
fn a_second_export_keeps_what_the_first_left_out() {
    let rig = Rig::new();
    let (id, dir) = fixture(&rig);
    std::fs::write(dir.join("notes.txt"), "x").unwrap();
    let out = rig.root.join("out.tar");
    export(&rig, &id, &out, json!({})).unwrap();
    let first = manifest_in(&out, &id).redaction;
    assert_eq!(first.omitted, ["attachments/app.perfetto-trace", "notes.txt"]);
    assert_eq!(first.extra["omitted_why"], json!({"attachments/app.perfetto-trace": "not_redactable", "notes.txt": "unknown"}));

    let (away, dir) = unpack(&out, &id);
    let again = away.root.join("again.tar");
    for reveal in [false, true] {
        let answer = export(&away, &id, &again, json!({"reveal": reveal})).unwrap();
        let second = manifest_in(&again, &id).redaction;
        assert_eq!((&second.omitted, &second.extra), (&first.omitted, &first.extra));
        assert_eq!((&answer["omitted"], &answer["omitted_why"]), (&json!(first.omitted), &first.extra["omitted_why"]));
    }

    // With something new left out, both are said.
    std::fs::write(dir.join("more.txt"), "x").unwrap();
    export(&away, &id, &again, json!({})).unwrap();
    let both = manifest_in(&again, &id).redaction;
    assert_eq!(both.omitted, ["more.txt", "attachments/app.perfetto-trace", "notes.txt"]);
    assert_eq!(both.extra["omitted_why"].as_object().unwrap().len(), 3);
    std::fs::remove_file(dir.join("more.txt")).unwrap();

    // What is in the bundle after all isn't left out, and no reason stays behind.
    let say = |omitted: &[&str], why: Option<Value>| {
        let mut m = Manifest::parse(&std::fs::read(dir.join("manifest.json")).unwrap()).unwrap();
        m.redaction.omitted = omitted.iter().map(|o| (*o).to_owned()).collect();
        m.redaction.extra.clear();
        m.redaction.extra.extend(why.map(|w| ("omitted_why".to_owned(), w)));
        std::fs::write(dir.join("manifest.json"), m.to_bytes().unwrap()).unwrap();
        export(&away, &id, &again, json!({})).unwrap();
        manifest_in(&again, &id).redaction
    };
    let none = say(&["events.jsonl", "video"], Some(json!({"events.jsonl": "missing", "video": "missing"})));
    assert!(none.omitted.is_empty() && none.extra.is_empty(), "{none:?}");
    // An older simee gave no reasons: none is made up.
    let old = say(&["attachments/a.hprof"], None);
    assert!(old.omitted == ["attachments/a.hprof"] && old.extra.is_empty(), "{old:?}");
}

/// #6294: sound that the manifest doesn't name is named in the bundle's, and one that can't be told is warned of.
#[test]
fn a_webm_that_cannot_be_read_as_one_is_warned_of_as_sound() {
    let rig = Rig::new();
    let (id, dir) = fixture(&rig);
    std::fs::remove_dir_all(dir.join("video")).unwrap();
    std::fs::write(dir.join("video.webm"), b"webm-bytes").unwrap();
    let out = rig.root.join("out.tar");
    let answer = export(&rig, &id, &out, json!({})).unwrap();
    assert!(answer["warnings"].as_array().unwrap().contains(&json!("audio_unredacted")), "{answer}");
    let m = manifest_in(&out, &id);
    assert_eq!((m.video.unwrap().state, m.audio), (VideoState::Webm, None));
}

/// #6294: a lost attachment is named, and the others are still exported.
#[test]
fn a_revealed_bundle_names_an_attachment_that_was_lost() {
    let rig = Rig::new();
    let (id, dir) = fixture(&rig);
    std::fs::write(dir.join("attachments/b.hprof"), b"heap").unwrap();
    let b = Attachment { name: "b.hprof".into(), path: "attachments/b.hprof".into(), kind: "hprof".into(), ..Default::default() };
    rig.rec.store.update("pixel", &id, |m| m.attachments.push(b.clone())).unwrap();
    std::fs::remove_file(dir.join("attachments/app.perfetto-trace")).unwrap();
    let out = rig.root.join("out.tar");
    let answer = export(&rig, &id, &out, json!({"reveal": true})).unwrap();
    assert_eq!(answer["omitted_why"], json!({"attachments/app.perfetto-trace": "missing"}));
    assert_eq!(file(&files(&out, &id), "attachments/b.hprof"), b"heap");
    let m = manifest_in(&out, &id);
    assert_eq!(m.attachments.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(), ["b.hprof"]);
}

/// #6294: only simee's own files of the video and the sound are taken, and what their index names and isn't there is said.
#[test]
fn other_files_beside_the_video_and_the_sound_stay_out_and_lost_segments_are_named() {
    let rig = Rig::new();
    let (id, dir) = fixture(&rig);
    std::fs::create_dir_all(dir.join("audio")).unwrap();
    std::fs::write(dir.join("audio/seg-000000.pcm"), [0u8; 8]).unwrap();
    std::fs::write(dir.join("audio/notes.txt"), "a stray secret").unwrap();
    std::fs::write(dir.join("video/notes.txt"), "a stray secret").unwrap();
    let lines = "{\"seq\":0,\"t_ns\":0}\n{\"seq\":1,\"t_ns\":1,\"init\":\"init-000001.mp4\"}\n{\"seq\":2,\"t_";
    std::fs::write(dir.join("video/index.jsonl"), lines).unwrap();
    let out = rig.root.join("out.tar");
    let answer = export(&rig, &id, &out, json!({"reveal": true})).unwrap();
    assert!(!contains(&std::fs::read(&out).unwrap(), "a stray secret"));
    let want = json!({
        "audio/index.jsonl": "missing", "audio/notes.txt": "unknown", "video/init-000001.mp4": "missing",
        "video/notes.txt": "unknown", "video/seg-000001.m4s": "missing",
    });
    assert_eq!(answer["omitted_why"], want);

    // The sound's index names a segment that was lost; then only the other file is left.
    std::fs::write(dir.join("audio/index.jsonl"), "{\"seq\":0,\"t_ns\":0,\"samples\":2}\n{\"seq\":1,\"t_ns\":1,\"samples\":2}\n").unwrap();
    let answer = export(&rig, &id, &out, json!({})).unwrap();
    assert_eq!(answer["omitted_why"]["audio/seg-000001.pcm"], "missing");
    std::fs::remove_file(dir.join("audio/index.jsonl")).unwrap();
    std::fs::remove_file(dir.join("audio/seg-000000.pcm")).unwrap();
    let pcm = Audio { state: VideoState::Segments, codec: "pcm".into(), ..Default::default() };
    rig.rec.store.update("pixel", &id, |m| m.audio = Some(pcm.clone())).unwrap();
    let why = &export(&rig, &id, &out, json!({})).unwrap()["omitted_why"];
    assert_eq!((&why["audio/index.jsonl"], &why["audio/notes.txt"], &why["audio"]), (&json!("missing"), &json!("unknown"), &Value::Null));
    assert_eq!(manifest_in(&out, &id).audio, None);
}

/// #6294: a newer simee's track may name a file the bundle has, and bodies aren't in a bundle.
#[test]
fn a_file_that_is_in_the_bundle_is_not_left_out_and_bodies_are() {
    let rig = Rig::new();
    let (id, dir) = fixture(&rig);
    std::fs::create_dir_all(dir.join("network/bodies")).unwrap();
    std::fs::write(dir.join("network/bodies/1"), "body").unwrap();
    rig.rec
        .store
        .update("pixel", &id, |m| {
            m.tracks.extra.insert("summary".into(), json!({"file": "events.jsonl", "lines": 5}));
            m.tracks.extra.insert("more".into(), json!([{"file": "events.jsonl"}, {"file": "more.jsonl"}]));
            m.tracks.network.as_mut().unwrap().bodies = true;
        })
        .unwrap();
    let out = rig.root.join("out.tar");
    let answer = export(&rig, &id, &out, json!({"reveal": true})).unwrap();
    assert_eq!(answer["omitted_why"], json!({"more.jsonl": "missing", "network/bodies": "unsupported"}));
    let m = manifest_in(&out, &id);
    assert_eq!(m.tracks.extra["summary"], json!({"file": "events.jsonl", "lines": 5}));
    assert_eq!(m.tracks.extra["more"], json!([{"file": "events.jsonl"}]));
    assert!(!m.tracks.network.unwrap().bodies);
}

#[test]
fn a_canceled_export_leaves_nothing_and_an_earlier_file_stays_as_it_was() {
    let rig = Rig::new();
    let (id, _) = fixture(&rig);
    let out = rig.root.join("out.tar");
    std::fs::write(&out, b"an earlier export").unwrap();
    let hooks = crate::progress::CallHooks { canceled: Box::new(|| true), progress: Box::new(|_| {}) };
    let err = crate::progress::with_call_hooks(hooks, || export(&rig, &id, &out, json!({}))).unwrap_err();
    assert!(err.contains("canceled"), "{err}");
    assert_eq!(std::fs::read(&out).unwrap(), b"an earlier export");
    assert!(litter(&out, &["out.tar"]).is_empty(), "{:?}", litter(&out, &["out.tar"]));
}

#[test]
fn bundle_is_a_known_format() {
    let rig = Rig::new();
    let (id, _) = fixture(&rig);
    let err = rig.call("recording_export", json!({"id": id, "format": "zip", "path": rig.root.join("x").to_str().unwrap()})).unwrap_err();
    assert!(err.ends_with("(known: har, perfetto, automobile_plan, webm, mp4, bundle)"), "{err}");
}

/// Gives the fixture's recording a directory attachment: a nested file, an empty directory, and
/// (on unix) a symlink to a file outside the recording and one to a directory outside it.
fn dir_attachment(rig: &Rig, id: &str, dir: &Path) {
    let trace = dir.join("attachments/app.trace");
    std::fs::create_dir_all(trace.join("corpus/run-1")).unwrap();
    std::fs::create_dir_all(trace.join("empty")).unwrap();
    std::fs::write(trace.join("form.template"), b"template").unwrap();
    std::fs::write(trace.join("corpus/run-1/data"), b"nested-bytes").unwrap();
    #[cfg(unix)]
    {
        let outside = rig.root.join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("secret"), b"outside-secret").unwrap();
        std::os::unix::fs::symlink(outside.join("secret"), trace.join("link-file")).unwrap();
        std::os::unix::fs::symlink(&outside, trace.join("link-dir")).unwrap();
    }
    rig.rec
        .store
        .update("pixel", id, |m| {
            m.attachments.push(Attachment {
                name: "app.trace".into(),
                path: "attachments/app.trace".into(),
                kind: "xctrace".into(),
                ..Default::default()
            });
        })
        .unwrap();
}

#[test]
fn a_directory_attachment_exports_with_relative_entries_and_follows_no_symlink() {
    let rig = Rig::new();
    let (id, dir) = fixture(&rig);
    dir_attachment(&rig, &id, &dir);
    let out = rig.root.join("out.tar");
    let answer = export(&rig, &id, &out, json!({"reveal": true})).unwrap();
    let bytes = std::fs::read(&out).unwrap();
    assert!(!contains(&bytes, "outside-secret"), "a symlink was followed out of the attachment");
    let files = files(&out, &id);
    let names: Vec<&str> = files.iter().map(|(n, _)| n.as_str()).filter(|n| n.starts_with("attachments/app.trace")).collect();
    assert_eq!(
        names,
        [
            "attachments/app.trace/",
            "attachments/app.trace/corpus/",
            "attachments/app.trace/corpus/run-1/",
            "attachments/app.trace/corpus/run-1/data",
            "attachments/app.trace/empty/",
            "attachments/app.trace/form.template",
        ]
    );
    assert_eq!(file(&files, "attachments/app.trace/corpus/run-1/data"), b"nested-bytes");
    assert!(file(&files, "attachments/app.trace/empty/").is_empty());
    assert!(files.iter().all(|(n, _)| !n.starts_with('/') && !n.split('/').any(|p| p == "..")), "paths are relative and safe");
    #[cfg(unix)]
    {
        let omitted = answer["omitted"].as_array().unwrap();
        assert_eq!(omitted, &[json!("attachments/app.trace/link-dir"), json!("attachments/app.trace/link-file")], "{answer}");
    }
    #[cfg(not(unix))]
    let _ = answer;
    // The plain file attachment is as before.
    assert_eq!(file(&files, "attachments/app.perfetto-trace"), b"cmdline attach-secret");
    // The host's tar reads it.
    let listing = std::process::Command::new("tar").arg("-tf").arg(&out).output();
    if let Some(o) = listing.ok().filter(|o| o.status.success()) {
        let text = String::from_utf8_lossy(&o.stdout);
        assert!(text.lines().any(|l| l.ends_with("app.trace/corpus/run-1/data")), "{text}");
    }
}

#[test]
fn without_reveal_a_directory_attachment_is_only_named_as_omitted() {
    let rig = Rig::new();
    let (id, dir) = fixture(&rig);
    dir_attachment(&rig, &id, &dir);
    let out = rig.root.join("out.tar");
    let answer = export(&rig, &id, &out, json!({})).unwrap();
    assert_eq!(answer["omitted"], json!(["attachments/app.perfetto-trace", "attachments/app.trace"]));
    assert!(files(&out, &id).iter().all(|(n, _)| !n.starts_with("attachments/")));
}

#[test]
fn a_transcode_commit_between_listing_and_archiving_gives_a_consistent_video_set() {
    let rig = Rig::new();
    let (id, dir) = fixture(&rig);
    std::fs::create_dir_all(dir.join("audio")).unwrap();
    std::fs::write(dir.join("audio/index.jsonl"), "{\"seq\":0,\"t_ns\":0,\"samples\":1}\n").unwrap();
    std::fs::write(dir.join("audio/seg-000000.pcm"), [0u8; 8]).unwrap();
    rig.rec
        .store
        .update("pixel", &id, |m| {
            m.video = Some(Video { state: VideoState::Segments, codec: "h264".into(), ..Default::default() });
            m.audio = Some(Audio { state: VideoState::Segments, codec: "pcm".into(), ..Default::default() });
        })
        .unwrap();
    let (store, hook_id) = (rig.rec.store.clone(), id.clone());
    let seen = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (hook_dir, hook_seen) = (dir.clone(), seen.clone());
    let _hook = hook_lock();
    // After the first listing (the segments and the PCM) the commit lands: video.webm in, video/ and audio/ gone.
    *super::export_bundle::AFTER_LIST.lock().unwrap() = Some((
        dir.clone(),
        Box::new(move |attempt| {
            hook_seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if attempt == 0 {
                std::fs::write(hook_dir.join("video.webm"), b"webm-bytes").unwrap();
                store
                    .update("pixel", &hook_id, |m| {
                        m.video = Some(Video {
                            state: VideoState::Webm,
                            codec: "vp9".into(),
                            file: Some("video.webm".into()),
                            ..Default::default()
                        });
                        m.audio = Some(Audio { state: VideoState::Webm, codec: "opus".into(), ..Default::default() });
                    })
                    .unwrap();
                std::fs::remove_dir_all(hook_dir.join("video")).unwrap();
                std::fs::remove_dir_all(hook_dir.join("audio")).unwrap();
            }
        }),
    ));
    let out = rig.root.join("out.tar");
    let result = export(&rig, &id, &out, json!({}));
    *super::export_bundle::AFTER_LIST.lock().unwrap() = None;
    result.unwrap();
    let files = files(&out, &id);
    let video: Vec<&str> = files.iter().map(|(n, _)| n.as_str()).filter(|n| n.starts_with("video")).collect();
    assert_eq!(video, ["video.webm"], "one consistent set, not the moved segments");
    let m: Manifest = serde_json::from_slice(file(&files, "manifest.json")).unwrap();
    assert_eq!((m.video.unwrap().state, m.audio.unwrap().state), (VideoState::Webm, VideoState::Webm), "and the manifest says so");
    assert!(!m.redaction.omitted.iter().any(|o| o == "audio"), "{:?}", m.redaction.omitted);
    assert_eq!(seen.load(std::sync::atomic::Ordering::SeqCst), 2, "listed again after the commit");
}

#[test]
fn hundreds_of_segments_are_archived_one_open_file_at_a_time() {
    let rig = Rig::new();
    let (id, dir) = fixture(&rig);
    // More than the 256 descriptors launchd gives a process: opening them all at once would fail.
    for n in 1..1500 {
        std::fs::write(dir.join(format!("video/seg-{n:06}.m4s")), [1u8]).unwrap();
    }
    let out = rig.root.join("out.tar");
    export(&rig, &id, &out, json!({})).unwrap();
    assert_eq!(files(&out, &id).iter().filter(|(n, _)| n.starts_with("video/seg-")).count(), 1500);
}

#[cfg(unix)]
#[test]
fn a_top_level_symlink_or_pipe_attachment_is_skipped_not_followed_or_waited_on() {
    let rig = Rig::new();
    let (id, dir) = fixture(&rig);
    let outside = rig.root.join("outside-file");
    std::fs::write(&outside, b"outside-secret").unwrap();
    std::os::unix::fs::symlink(&outside, dir.join("attachments/linked")).unwrap();
    let fifo = dir.join("attachments/pipe");
    assert!(std::process::Command::new("mkfifo").arg(&fifo).status().unwrap().success());
    rig.rec
        .store
        .update("pixel", &id, |m| {
            for n in ["linked", "pipe"] {
                m.attachments.push(Attachment { name: n.into(), path: format!("attachments/{n}"), kind: "x".into(), ..Default::default() });
            }
        })
        .unwrap();
    let out = rig.root.join("out.tar");
    let answer = export(&rig, &id, &out, json!({"reveal": true})).unwrap();
    assert!(!contains(&std::fs::read(&out).unwrap(), "outside-secret"));
    assert_eq!(answer["omitted"], json!(["attachments/linked", "attachments/pipe"]));
    let files = files(&out, &id);
    let m: Manifest = serde_json::from_slice(file(&files, "manifest.json")).unwrap();
    assert_eq!(m.redaction.omitted, ["attachments/linked", "attachments/pipe"], "the bundled manifest says so too");
}

#[test]
fn an_entry_whose_name_does_not_fit_ustar_is_omitted_not_a_failed_export() {
    let rig = Rig::new();
    let (id, dir) = fixture(&rig);
    let trace = dir.join("attachments/app.trace");
    std::fs::create_dir_all(&trace).unwrap();
    std::fs::write(trace.join("ok"), b"ok").unwrap();
    let long = "n".repeat(200);
    std::fs::write(trace.join(&long), b"too long").unwrap_or(());
    rig.rec
        .store
        .update("pixel", &id, |m| {
            m.attachments.push(Attachment {
                name: "app.trace".into(),
                path: "attachments/app.trace".into(),
                kind: "x".into(),
                ..Default::default()
            });
        })
        .unwrap();
    let out = rig.root.join("out.tar");
    let answer = export(&rig, &id, &out, json!({"reveal": true})).unwrap();
    let files = files(&out, &id);
    assert_eq!(file(&files, "attachments/app.trace/ok"), b"ok");
    if trace.join(&long).exists() {
        assert_eq!(answer["omitted"], json!([format!("attachments/app.trace/{long}")]));
    }
}

/// #1775: a directory inside an attachment swapped for a link to an outside directory after the
/// walk (the hook runs between the walk and the write) is never followed: the export fails, so no
/// outside byte reaches `path`, and nothing is left there.
#[cfg(unix)]
#[test]
fn a_directory_swapped_for_a_link_after_the_walk_is_not_followed() {
    let rig = Rig::new();
    let (id, dir) = fixture(&rig);
    dir_attachment(&rig, &id, &dir);
    // The outside directory mirrors the tree's names, so following the link would find a file.
    let decoy = rig.root.join("decoy");
    std::fs::create_dir_all(decoy.join("run-1")).unwrap();
    std::fs::write(decoy.join("run-1/data"), b"decoy-secret").unwrap();
    let _hook = hook_lock();
    let (hook_dir, hook_decoy) = (dir.clone(), decoy.clone());
    *super::export_bundle::AFTER_LIST.lock().unwrap() = Some((
        dir.clone(),
        Box::new(move |_| {
            let corpus = hook_dir.join("attachments/app.trace/corpus");
            std::fs::rename(&corpus, hook_dir.join("attachments/corpus.moved")).unwrap();
            std::os::unix::fs::symlink(&hook_decoy, &corpus).unwrap();
        }),
    ));
    let out = rig.root.join("out.tar");
    let result = export(&rig, &id, &out, json!({"reveal": true}));
    *super::export_bundle::AFTER_LIST.lock().unwrap() = None;
    let err = result.unwrap_err();
    assert!(err.contains("attachments/app.trace/corpus/run-1/data"), "{err}");
    assert!(!out.exists(), "a failed export leaves nothing at its path");
    let leaked = std::fs::read_dir(&rig.root)
        .unwrap()
        .flatten()
        .filter(|e| e.path() != decoy)
        .any(|e| e.file_type().is_ok_and(|t| t.is_file()) && contains(&std::fs::read(e.path()).unwrap_or_default(), "decoy-secret"));
    assert!(!leaked, "no file beside the output holds the outside bytes");
}

/// Nor is another file under its name taken for it, on Windows too.
#[test]
fn a_file_replaced_after_the_walk_fails_the_export() {
    let rig = Rig::new();
    let (id, dir) = fixture(&rig);
    let _hook = hook_lock();
    let hook_dir = dir.clone();
    *super::export_bundle::AFTER_LIST.lock().unwrap() = Some((
        dir.clone(),
        Box::new(move |_| {
            let file = hook_dir.join("attachments/app.perfetto-trace");
            std::fs::rename(&file, hook_dir.join("attachments/was")).unwrap();
            std::fs::write(&file, b"cmdline attach-secret").unwrap();
        }),
    ));
    let out = rig.root.join("out.tar");
    let result = export(&rig, &id, &out, json!({"reveal": true}));
    *super::export_bundle::AFTER_LIST.lock().unwrap() = None;
    let err = result.unwrap_err();
    assert!(err.contains("attachments/app.perfetto-trace"), "{err}");
    assert!(!out.exists());
}

/// The leaf itself swapped for a link to an outside file after the walk fails the same way.
#[cfg(unix)]
#[test]
fn a_file_swapped_for_a_link_after_the_walk_is_not_followed() {
    let rig = Rig::new();
    let (id, dir) = fixture(&rig);
    dir_attachment(&rig, &id, &dir);
    let decoy = rig.root.join("decoy-file");
    std::fs::write(&decoy, b"decoy-secret").unwrap();
    let _hook = hook_lock();
    let (hook_dir, hook_decoy) = (dir.clone(), decoy.clone());
    *super::export_bundle::AFTER_LIST.lock().unwrap() = Some((
        dir.clone(),
        Box::new(move |_| {
            let data = hook_dir.join("attachments/app.trace/corpus/run-1/data");
            std::fs::remove_file(&data).unwrap();
            std::os::unix::fs::symlink(&hook_decoy, &data).unwrap();
        }),
    ));
    let out = rig.root.join("out.tar");
    let result = export(&rig, &id, &out, json!({"reveal": true}));
    *super::export_bundle::AFTER_LIST.lock().unwrap() = None;
    let err = result.unwrap_err();
    assert!(err.contains("attachments/app.trace/corpus/run-1/data"), "{err}");
    assert!(!out.exists());
}

/// A redacted bundle names no home directory and no user (#4189): the host's home in an argument
/// (the CLI's iOS device set, an install's path), a log line, a flow's URL, a perf metric and the
/// manifest's warnings and label all leave as `~`; the attachments it can't redact are named.
#[test]
fn a_redacted_bundle_holds_no_home_directory_and_no_user_name_in_any_file() {
    let home = std::env::var("HOME").ok().filter(|h| h.len() > 1).unwrap_or_else(|| "/Users/zelda".into());
    let user = std::env::var("USER").ok().filter(|u| u.len() >= 3).unwrap_or_else(|| "zelda".into());
    let rig = Rig::new();
    let (id, dir) = fixture(&rig);
    // The baseline: what the fixture says with no home in it (a short user name may be a word in it).
    let plain = rig.root.join("plain.tar");
    export(&rig, &id, &plain, json!({})).unwrap();
    let user_in_baseline = files(&plain, &id).iter().any(|(_, data)| contains(data, &user));
    let set = format!("{home}/Library/Developer/simee/ios-set");
    write_track(
        &dir.join("events.jsonl"),
        &[
            event(ms(1), "tap", json!({"device": "pixel", "x": 1, "y": 2, "set": set})),
            event(ms(2), "install", json!({"device": "pixel", "path": format!("{home}/apps/x.apk")})),
            event(ms(3), "launch", json!({"device": "pixel", "bundle_id": "com.app", "env": {"DIR": format!("/Users/{user}/tmp")}})),
            event(ms(4), "key", json!({"device": "pixel", "usage": 4, "set": format!("/home/{user}/set")})),
            event(ms(5), "open_url", json!({"device": "pixel", "url": format!("file://{home}/page.html")})),
        ],
    );
    let log = json!({"t": ms(1), "lvl": "I", "tag": "Net", "pid": 7, "msg": format!("cache at {home}/Caches and /Users/{user}/tmp")});
    write_track(&dir.join("logs/logcat.jsonl"), &[log]);
    write_track(
        &dir.join("network/flows.jsonl"),
        &[json!({"t": ms(1), "end": ms(2), "method": "GET", "url": format!("file://{home}/x.json"), "status": 200, "headers": {}})],
    );
    write_track(&dir.join("perf/samples.jsonl"), &[json!({"t": ms(1), "m": format!("disk:{home}"), "v": 1.0})]);
    rig.rec
        .store
        .update("pixel", &id, |m| {
            m.warnings.push(format!("error: logs: {home}/simee/logs.jsonl: denied"));
            m.label = Some(format!("demo in {home}"));
        })
        .unwrap();
    let out = rig.root.join("out.tar");
    let answer = export(&rig, &id, &out, json!({})).unwrap();
    assert!(
        answer["warnings"].as_array().unwrap().iter().any(|w| w.as_str().unwrap().starts_with("attachments_omitted: 1 attachment")),
        "the attachment left out is said: {answer}"
    );
    assert_eq!(answer["omitted"], json!(["attachments/app.perfetto-trace"]));
    let files = files(&out, &id);
    assert!(files.len() >= 8, "{:?}", files.iter().map(|f| &f.0).collect::<Vec<_>>());
    // A Windows home as a JSON file holds it, its backslashes escaped.
    let escaped = home.replace('\\', r"\\");
    for (name, data) in &files {
        for path in [home.as_str(), &escaped, "/Users/", "/home/"] {
            assert!(!contains(data, path), "{name} holds `{path}`: {}", String::from_utf8_lossy(data));
        }
        assert!(user_in_baseline || !contains(data, &user), "{name} names the user: {}", String::from_utf8_lossy(data));
    }
    // The fixture's own rows are there too (a track is appended to): these are the ones with a home.
    let events = rows(file(&files, "events.jsonl"));
    let of = |kind: &str, arg: &str| events.iter().filter(|r| r["type"] == kind).find_map(|r| r["args"].get(arg).cloned());
    assert_eq!(of("tap", "set"), Some(json!("~/Library/Developer/simee/ios-set")), "what follows the home stays");
    assert_eq!(of("install", "path"), Some(json!("~/apps/x.apk")));
    let m: Manifest = serde_json::from_slice(file(&files, "manifest.json")).unwrap();
    assert_eq!(m.label.as_deref(), Some("demo in ~"));
    // With reveal the rows are as recorded.
    let raw = rig.root.join("raw.tar");
    export(&rig, &id, &raw, json!({"reveal": true})).unwrap();
    // Read back as JSON, not as bytes: a Windows home (`HOME` is set in Git Bash) has backslashes, escaped in the file.
    let raw = rows(file(&self::files(&raw, &id), "events.jsonl"));
    assert!(raw.iter().any(|r| r["type"] == "tap" && r["args"]["set"] == json!(set)), "{raw:?}");
}

/// The manifest that a server shows says what the bundle's does, by the same rules (#6293).
#[test]
fn a_plain_manifest_is_redacted_as_the_bundles_is() {
    let rig = Rig::new();
    let (id, dir) = fixture(&rig);
    rig.rec
        .store
        .update("pixel", &id, |m| {
            m.warnings.push("error: logs: /Users/zelda/simee/logs.jsonl: denied".into());
            m.label = Some("token=abcdefghijklmnop in /home/zelda/x".into());
            m.tracks.extra.insert("newer".into(), json!({"file": "newer/a.jsonl", "label": "password=hunter2"}));
        })
        .unwrap();
    let raw = std::fs::read(dir.join("manifest.json")).unwrap();
    let shown = plain_manifest(&dir, &raw).unwrap();
    let out = rig.root.join("out.tar");
    export(&rig, &id, &out, json!({})).unwrap();
    let (shown_m, bundled) = (Manifest::parse(&shown).unwrap(), manifest_in(&out, &id));
    assert!(!contains(&shown, "zelda") && !contains(&shown, "hunter2"), "{}", String::from_utf8_lossy(&shown));
    assert_eq!((&shown_m.label, &shown_m.warnings, &shown_m.attachments), (&bundled.label, &bundled.warnings, &bundled.attachments));
    assert_eq!((&shown_m.redaction.state, shown_m.redaction.rules), (&bundled.redaction.state, bundled.redaction.rules));
    let names = |m: &Manifest| m.tracks.client.iter().map(|t| (t.file.clone(), t.label.clone())).collect::<Vec<_>>();
    assert_eq!(names(&shown_m), names(&bundled));
}

/// `recording` answers the manifest by those rules, and as recorded with `reveal`; the other methods that say what a
/// manifest does have no more in them.
#[test]
fn recording_answers_the_redacted_manifest_unless_revealed() {
    let rig = Rig::new();
    let (id, dir) = fixture(&rig);
    let raw = |m: &mut Manifest| {
        m.warnings.push("error: logs: /Users/zelda/simee/logs.jsonl: denied".into());
        m.label = Some("demo in /home/zelda/x".into());
        m.tracks.extra.insert("newer".into(), json!({"file": "newer/a.jsonl", "label": "password=hunter2"}));
        m.clone()
    };
    let recorded = rig.rec.store.update("pixel", &id, raw).unwrap();
    let ask = |method: &str, more: Value| {
        let mut p = json!({"id": id});
        p.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        rig.call(method, p).unwrap()
    };
    let shown = ask("recording", json!({}));
    let plain = plain_manifest(&dir, &std::fs::read(dir.join("manifest.json")).unwrap()).unwrap();
    let mut same = shown.clone();
    same.as_object_mut().unwrap().remove("files_cursor").expect("still there");
    assert_eq!(same, serde_json::from_slice::<Value>(&plain).unwrap());
    assert_eq!(
        (&shown["redaction"]["state"], &shown["attachments"], &shown["label"]),
        (&json!("redacted"), &json!([]), &json!("demo in ~/x"))
    );
    assert_eq!((&shown["id"], &shown["device"]["id"]), (&json!(id), &json!("pixel")), "what a caller goes on with");
    assert_eq!(ask("recording", json!({"reveal": false}))["redaction"]["state"], "redacted");
    // `keep` and `label` answer the same, and write the manifest as it was.
    assert_eq!(ask("recording", json!({"keep": true}))["attachments"], json!([]));

    let revealed = ask("recording", json!({"reveal": true}));
    let read: Manifest = serde_json::from_value(revealed).unwrap();
    assert_eq!((&read.label, &read.warnings, &read.attachments), (&recorded.label, &recorded.warnings, &recorded.attachments));
    assert_eq!((read.redaction.state.as_str(), read.tracks.extra.contains_key("newer"), read.attachments.len()), ("raw", true, 1));

    assert_eq!(ask("record_stop", json!({}))["redaction"]["state"], "redacted", "a stopped one again");
    for answer in [shown, ask("record_stop", json!({})), ask("record_status", json!({})), rig.call("recordings", json!({})).unwrap()] {
        let text = answer.to_string();
        assert!(!text.contains("zelda") && !text.contains("hunter2") && text.contains(&id), "{text}");
    }
    let err = rig.call("recording", json!({"id": id, "reveal": "yes"})).unwrap_err();
    assert!(err.contains("reveal"), "{err}");
}

/// The timeline as a trace has the attachments, and the device's name as recorded, only with `reveal`.
#[test]
fn a_perfetto_export_names_the_attachments_only_when_revealed() {
    let rig = Rig::new();
    let (id, _) = fixture(&rig);
    rig.rec.store.update("pixel", &id, |m| m.device.name = "copy of /Users/zelda/avd/pixel".into()).unwrap();
    let export = |reveal: bool| {
        let out = rig.root.join(format!("{reveal}.pftrace"));
        let answer =
            rig.call("recording_export", json!({"id": id, "format": "perfetto", "path": out.to_str().unwrap(), "reveal": reveal})).unwrap();
        (std::fs::read(out).unwrap(), answer["warnings"].to_string())
    };
    let (trace, warnings) = export(false);
    assert!(!contains(&trace, "app.perfetto-trace") && !contains(&trace, "zelda") && contains(&trace, "copy of ~/avd/pixel"));
    assert!(warnings.contains("attachments_omitted: 1 "), "{warnings}");
    let (trace, warnings) = export(true);
    assert!(contains(&trace, "app.perfetto-trace") && contains(&trace, "copy of /Users/zelda/avd/pixel"));
    assert!(!warnings.contains("attachments_omitted"), "{warnings}");
}

/// A running take says where its files are as it is, and has no other home directory.
#[test]
fn a_status_keeps_only_the_directory_whole() {
    let said =
        json!({"name": "a", "dir": "/Users/zelda/perf/rec-1", "warnings": ["gap: /Users/zelda/x"], "error": "/home/zelda/y: denied"});
    let shown = crate::status::without_home(said);
    assert_eq!(shown, json!({"name": "a", "dir": "/Users/zelda/perf/rec-1", "warnings": ["gap: ~/x"], "error": "~/y: denied"}));
}

#[test]
fn a_plain_file_is_one_that_simee_names_and_holds_no_text() {
    for plain in [
        "manifest.json",
        "video.webm",
        "video/index.jsonl",
        "video/init.mp4",
        "video/seg-000000.m4s",
        "audio/seg-000000.pcm",
        "perf/samples.jsonl",
        "device_state.jsonl",
    ] {
        assert!(is_plain_file(plain), "{plain}");
    }
    for held in [
        "events.jsonl",
        "events.idx",
        "logs/logcat.jsonl",
        "network/flows.jsonl",
        "client/agent.jsonl",
        "attachments/a.html",
        "video/notes.txt",
        "video/seg-1/x.m4s",
        "audio/seg-000000.m4s",
        "video",
        "new",
    ] {
        assert!(!is_plain_file(held), "{held}");
    }
}
