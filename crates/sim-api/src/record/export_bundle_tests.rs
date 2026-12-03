//! `recording_export {format: "bundle"}` (#1051) on a fixture recording with a secret in every
//! place the rules cover: what the archive holds, what it leaves out, and that a failed or
//! canceled export leaves nothing at `path`.

#![allow(clippy::unwrap_used)]

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use sim_core::recording::tar::entries;
use sim_core::recording::{Attachment, Manifest};

use super::read_tests::{Rig, event, logs_fixture, ms, write_track};

/// The secrets the fixture holds outside its video: typed text, an argument, an SMS and a console
/// command, a log message, a query value and a header, and an attachment's contents.
const SECRETS: [&str; 8] = ["hunter2-typed", "tok-9", "otp-482913", "otp-771155", "hunter2", "KEY123", "sekrit", "attach-secret"];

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
            m.tracks.events = Some(sim_core::recording::EventsTrack { file: "events.jsonl".into(), count: 5 });
            m.tracks.network =
                Some(sim_core::recording::NetworkTrack { file: "network/flows.jsonl".into(), count: 1, ..Default::default() });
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
    assert_eq!(rig.call("recording", json!({"id": id})).unwrap()["redaction"]["state"], "raw");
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
    // An attachment the manifest names whose file is gone: a revealed bundle can't be whole.
    std::fs::remove_file(dir.join("attachments/app.perfetto-trace")).unwrap();
    let out = rig.root.join("out.tar");
    let err = export(&rig, &id, &out, json!({"reveal": true})).unwrap_err();
    assert!(err.contains("app.perfetto-trace"), "{err}");
    assert!(!out.exists() && litter(&out, &[]).is_empty(), "{:?}", litter(&out, &[]));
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
fn bundle_is_a_known_format_and_recording_export_has_its_own_format_enum() {
    let rig = Rig::new();
    let (id, _) = fixture(&rig);
    let err = rig.call("recording_export", json!({"id": id, "format": "zip", "path": rig.root.join("x").to_str().unwrap()})).unwrap_err();
    assert!(err.ends_with("(known: har, perfetto, automobile_plan, webm, bundle)"), "{err}");
    let schema = crate::schema::input_schema("recording_export").unwrap();
    assert_eq!(schema["properties"]["format"]["enum"], json!(["har", "perfetto", "automobile_plan", "webm", "bundle"]), "{schema}");
    let shot = crate::schema::input_schema("screenshot").unwrap();
    assert_eq!(shot["properties"]["format"]["enum"], json!(["png", "jpeg"]), "screenshot's `format` is its own");
}
