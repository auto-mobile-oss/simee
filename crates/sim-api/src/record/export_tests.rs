//! `recording_export` on fixture recordings: the `har` format's file, its redaction, its range and
//! the refusals (an unknown format, `redact: false`, a recording without flows).

#![allow(clippy::unwrap_used)]

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::read_tests::{Rig, ms, write_track};

fn flow(t: i64, end: i64, url: &str, headers: Value) -> Value {
    json!({"t": ms(t), "end": ms(end), "method": "GET", "url": url, "status": 200, "bytes_in": 10, "bytes_out": 2, "headers": headers})
}

/// A recording with three flows carrying a secret in a header, a query value and the URL's userinfo.
fn fixture(rig: &Rig) -> String {
    let (id, dir) = rig.make();
    write_track(
        &dir.join("network/flows.jsonl"),
        &[
            flow(
                1_000,
                1_100,
                "https://api.test/v1?api_key=s3cr3t-key&page=2",
                json!({"authorization": "Bearer s3cr3t-token", "accept": "*/*"}),
            ),
            flow(2_000, 2_400, "https://api.test/v2", json!({"cookie": "sid=s3cr3t-cookie"})),
            flow(3_000, 3_050, "https://api.test/v3", json!({})),
        ],
    );
    id
}

fn out_path(rig: &Rig, name: &str) -> PathBuf {
    rig.rec.store.root().parent().unwrap().join(name)
}

fn export(rig: &Rig, id: &str, path: &Path, extra: Value) -> Result<Value, String> {
    let mut p = json!({"id": id, "format": "har", "path": path.to_str().unwrap()});
    p.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    rig.call("recording_export", p)
}

#[test]
fn a_har_export_has_the_flows_dated_by_the_recording_clock_and_no_secrets() {
    let rig = Rig::new();
    let id = fixture(&rig);
    let path = out_path(&rig, "out.har");
    let out = export(&rig, &id, &path, json!({})).unwrap();
    assert_eq!((out["format"].as_str(), out["redacted"].as_bool(), out["entries"].as_u64()), (Some("har"), Some(true), Some(3)));
    assert_eq!(out["warnings"], json!([]));
    let text = std::fs::read_to_string(&path).unwrap();
    assert_eq!(out["bytes"].as_u64(), Some(text.len() as u64));
    for secret in ["s3cr3t-key", "s3cr3t-token", "s3cr3t-cookie"] {
        assert!(!text.contains(secret), "{secret} leaked into the HAR");
    }
    let har: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(har["log"]["version"], "1.2");
    let entries = har["log"]["entries"].as_array().unwrap();
    assert_eq!(entries[0]["request"]["url"], "https://api.test/v1?api_key=[redacted]&page=2");
    assert_eq!(entries[0]["request"]["headers"][0], json!({"name": "accept", "value": "*/*"}));
    assert_eq!(entries[0]["request"]["headers"][1], json!({"name": "authorization", "value": "[redacted]"}));
    // The wall time of each entry is the manifest's origin (`make`: 2023-11-14T22:13:20Z) plus its `t`.
    let wall = |entry: &Value| entry["startedDateTime"].as_str().unwrap().to_owned();
    assert_eq!(wall(&entries[0]), "2023-11-14T22:13:21.000Z");
    assert_eq!(wall(&entries[1]), "2023-11-14T22:13:22.000Z");
    assert_eq!(har["log"]["_simee"]["redacted"], true);
    // The recording itself is untouched.
    assert_eq!(rig.call("recording", json!({"id": id})).unwrap()["id"], id);
}

#[test]
fn reveal_writes_the_flows_as_recorded() {
    let rig = Rig::new();
    let id = fixture(&rig);
    let path = out_path(&rig, "raw.har");
    let out = export(&rig, &id, &path, json!({"reveal": true})).unwrap();
    assert_eq!(out["redacted"], false);
    let text = std::fs::read_to_string(&path).unwrap();
    for secret in ["s3cr3t-key", "s3cr3t-token", "s3cr3t-cookie"] {
        assert!(text.contains(secret), "{secret}");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
    }
}

#[test]
fn a_range_keeps_the_flows_that_overlap_it() {
    let rig = Rig::new();
    let id = fixture(&rig);
    let path = out_path(&rig, "range.har");
    let range = json!({"range": {"from_ns": ms(2_200), "to_ns": ms(3_000)}});
    let out = export(&rig, &id, &path, range).unwrap();
    assert_eq!((out["entries"].as_u64(), out["clipped"].as_u64(), out["skipped"].as_u64()), (Some(1), Some(1), Some(2)));
    let har: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let e = &har["log"]["entries"][0];
    assert_eq!(e["request"]["url"], "https://api.test/v2");
    assert_eq!(e["_simee"]["clipped"], true);
    assert_eq!(e["time"], 200.0);
    assert!(export(&rig, &id, &path, json!({"range": {"from_ns": 5, "to_ns": 5}})).unwrap_err().contains("before it starts"));
}

#[test]
fn the_refusals_say_what_to_do() {
    let rig = Rig::new();
    let id = fixture(&rig);
    let path = out_path(&rig, "no.har");
    let mut p = json!({"id": id, "format": "csv", "path": path.to_str().unwrap()});
    let e = rig.call("recording_export", p.clone()).unwrap_err();
    assert!(e.contains("unknown export format `csv`") && e.contains("har"), "{e}");
    p["format"] = "har".into();
    p["redact"] = false.into();
    assert!(rig.call("recording_export", p).unwrap_err().contains("reveal"));
    assert!(!path.exists());
    let (bare, _) = rig.make();
    assert!(export(&rig, &bare, &path, json!({})).unwrap_err().contains("no network track"));
    assert!(export(&rig, &id, rig.rec.store.root(), json!({})).unwrap_err().contains("directory"));
}

#[cfg(unix)]
#[test]
fn a_recording_still_being_written_is_refused() {
    use sim_core::recording::State;
    let rig = Rig::new();
    let id = fixture(&rig);
    let dir = rig.rec.store.dir("pixel", &id).unwrap();
    rig.rec.store.update("pixel", &id, |m| m.state = State::Recording).unwrap();
    // The live lock a take holds: without it the owner counts as dead and the recording as partial.
    let _live = super::take::hold_live(&dir).unwrap();
    let path = out_path(&rig, "live.har");
    let e = export(&rig, &id, &path, json!({})).unwrap_err();
    assert!(e.contains("still being recorded") && e.contains("record_stop"), "{e}");
    assert!(!path.exists());
    drop(_live);
    // Its owner gone, it reads as partial, and a partial recording exports as far as it goes.
    assert_eq!(export(&rig, &id, &path, json!({})).unwrap()["entries"], 3);
}

#[test]
fn reveal_false_and_redact_false_are_not_ways_to_secrets() {
    let rig = Rig::new();
    let id = fixture(&rig);
    let path = out_path(&rig, "redact.har");
    let e = export(&rig, &id, &path, json!({"redact": false})).unwrap_err();
    assert!(e.contains("reveal: true"), "{e}");
    assert!(!path.exists());
    let out = export(&rig, &id, &path, json!({"redact": true, "reveal": false})).unwrap();
    assert_eq!(out["redacted"], true);
    assert!(!std::fs::read_to_string(&path).unwrap().contains("s3cr3t"));
}

#[test]
fn rows_past_the_cap_are_cut_and_the_answer_says_so() {
    let rig = Rig::new();
    let (id, dir) = rig.make();
    let rows: Vec<Value> =
        (0..super::export::MAX_ROWS + 5).map(|i| flow(i as i64, i as i64 + 1, "https://api.test/x", json!({}))).collect();
    write_track(&dir.join("network/flows.jsonl"), &rows);
    let path = out_path(&rig, "big.har");
    let out = export(&rig, &id, &path, json!({})).unwrap();
    assert_eq!(out["entries"].as_u64(), Some(super::export::MAX_ROWS as u64));
    let warnings = out["warnings"].as_array().unwrap();
    assert!(warnings.len() == 1 && warnings[0].as_str().unwrap().contains("range"), "{warnings:?}");
}

#[test]
fn a_flows_own_http_version_is_written_and_a_clipped_start_shortens_the_wait() {
    let rig = Rig::new();
    let (id, dir) = rig.make();
    let mut f = flow(1_000, 1_400, "https://api.test/h2", json!({}));
    f["http_version"] = "h2".into();
    f["ttfb_ms"] = 300.0.into();
    write_track(&dir.join("network/flows.jsonl"), &[f]);
    let path = out_path(&rig, "h2.har");
    export(&rig, &id, &path, json!({"range": {"from_ns": ms(1_100)}})).unwrap();
    let har: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let e = &har["log"]["entries"][0];
    assert_eq!(e["request"]["httpVersion"], "h2");
    assert_eq!(e["timings"]["wait"], 200.0);
}
