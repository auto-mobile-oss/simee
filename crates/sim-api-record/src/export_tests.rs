//! `recording_export` on fixture recordings: the `har` format's file, its redaction, its range and
//! the refusals (an unknown format, `redact: false`, a recording without flows).

#![allow(clippy::unwrap_used)]

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
#[cfg(unix)]
use sim_recording::recording::State;

use super::read_tests::{Rig, event, events_fixture, logs_fixture, ms, write_track};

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
fn a_recording_still_being_written_is_refused_and_one_whose_owner_died_is_not() {
    let rig = Rig::new();
    let (id, dir) = rig.make();
    write_track(&dir.join("network/flows.jsonl"), &[flow(1, 2, "https://api.test/", json!({}))]);
    let path = out_path(&rig, "live.har");
    rig.rec.store.update("pixel", &id, |m| m.state = State::Recording).unwrap();
    // Its owner holds the live lock.
    let lock = std::fs::OpenOptions::new().write(true).create(true).truncate(false).open(dir.join(super::take::LIVE_LOCK)).unwrap();
    lock.lock().unwrap();
    let e = export(&rig, &id, &path, json!({})).unwrap_err();
    assert!(e.contains("still being recorded") && e.contains("stop it"), "{e}");
    assert!(!path.exists());
    // Without an owner it is a crashed take, marked partial, and exports.
    drop(lock);
    // A child another test thread forked and hasn't yet exec'ed holds a copy of the descriptor, so
    // the lock looks taken until then: ask again rather than assume the drop released it.
    let start = std::time::Instant::now();
    let exported = loop {
        match export(&rig, &id, &path, json!({})) {
            Err(e) if e.contains("still being recorded") && start.elapsed() < std::time::Duration::from_secs(20) => {
                std::thread::sleep(std::time::Duration::from_millis(10))
            }
            other => break other.unwrap(),
        }
    };
    assert_eq!(exported["entries"], 1);
}

/// A recording with `n` one-second flows, one per second, the last of them long enough to reach
/// back over the whole track's start: flow `k` is `https://api.test/<k>`.
fn many(rig: &Rig, n: i64) -> String {
    let (id, dir) = rig.make();
    let rows: Vec<Value> = (0..n).map(|k| flow(k * 1_000, k * 1_000 + 500, &format!("https://api.test/{k}"), json!({}))).collect();
    write_track(&dir.join("network/flows.jsonl"), &rows);
    id
}

fn capped<T>(cap: usize, f: impl FnOnce() -> T) -> T {
    super::export::TEST_MAX_ROWS.with(|c| c.set(Some(cap)));
    let out = f();
    super::export::TEST_MAX_ROWS.with(|c| c.set(None));
    out
}

#[test]
fn a_track_over_the_row_cap_is_cut_and_says_so() {
    let rig = Rig::new();
    let id = many(&rig, 10);
    let out = capped(4, || export(&rig, &id, &out_path(&rig, "cut.har"), json!({}))).unwrap();
    assert_eq!(out["entries"], 4);
    assert!(out["warnings"][0].as_str().unwrap().starts_with("truncated:network: only the first 4 rows"), "{out}");
    let out = capped(10, || export(&rig, &id, &out_path(&rig, "fit.har"), json!({}))).unwrap();
    assert_eq!((out["entries"].as_u64(), out["warnings"].clone()), (Some(10), json!([])));
}

#[test]
fn the_cap_counts_only_rows_in_the_range() {
    let rig = Rig::new();
    let id = many(&rig, 10);
    // Flows 6..=8 are in the range, past a cap of 4 counted from the start of the file.
    let range = json!({"range": {"from_ns": ms(6_000), "to_ns": ms(9_000)}});
    let path = out_path(&rig, "late.har");
    let out = capped(4, || export(&rig, &id, &path, range)).unwrap();
    assert_eq!((out["entries"].as_u64(), out["warnings"].clone()), (Some(3), json!([])));
    let har: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(har["log"]["entries"][0]["request"]["url"], "https://api.test/6");
    // A range with more flows than the cap is still cut, and says so.
    let range = json!({"range": {"from_ns": ms(2_000), "to_ns": ms(9_000)}});
    let out = capped(4, || export(&rig, &id, &out_path(&rig, "wide.har"), range)).unwrap();
    assert_eq!(out["entries"], 4);
    assert!(out["warnings"][0].as_str().unwrap().contains("truncated:network"), "{out}");
}

#[test]
fn a_flow_that_starts_before_a_late_range_is_kept_without_counting_the_flows_before_it() {
    let rig = Rig::new();
    let (id, dir) = rig.make();
    let mut rows: Vec<Value> = (0..10).map(|k| flow(k * 1_000, k * 1_000 + 500, &format!("https://api.test/{k}"), json!({}))).collect();
    // Written last (completion order), started first, overlapping the range.
    rows.push(flow(100, 8_200, "https://api.test/long", json!({})));
    write_track(&dir.join("network/flows.jsonl"), &rows);
    let range = json!({"range": {"from_ns": ms(8_000), "to_ns": ms(9_000)}});
    let out = capped(2, || export(&rig, &id, &out_path(&rig, "long.har"), range)).unwrap();
    assert_eq!((out["entries"].as_u64(), out["warnings"].clone()), (Some(2), json!([])));
}

fn contains(haystack: &[u8], needle: &str) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle.as_bytes())
}

#[test]
fn a_perfetto_export_holds_no_secret_unless_revealed_and_opens_with_the_reader() {
    let rig = Rig::new();
    let id = logs_fixture(&rig);
    let dir = rig.dir_of(&id);
    write_track(
        &dir.join("events.jsonl"),
        &[
            event(ms(1), "type", json!({"text": "hunter2"})),
            event(ms(2), "launch", json!({"bundle_id": "com.app", "token": "tok-9"})),
            event(ms(3), "key", json!({"usage": 4})),
            event(ms(4), "sms", json!({"from": "+15550100", "text": "otp-482913"})),
            event(ms(5), "console", json!({"command": "sms send 555 otp-771155"})),
        ],
    );
    write_track(
        &dir.join("network/flows.jsonl"),
        &[json!({"t": ms(1), "end": ms(2), "method": "GET", "url": "https://api.test/v1?api_key=KEY123&page=2", "status": 200,
            "headers": {"Authorization": "Bearer sekrit", "Accept": "text/html"}})],
    );
    write_track(&dir.join("perf/samples.jsonl"), &[json!({"t": ms(1), "m": "cpu.pct", "v": 3.5})]);
    let out = rig.root.join("out.pftrace");
    let export = |extra: Value| {
        let mut p = json!({"id": id, "format": "perfetto", "path": out.to_str().unwrap()});
        p.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        rig.call("recording_export", p)
    };
    let secrets = ["hunter2", "tok-9", "KEY123", "sekrit", "otp-482913", "otp-771155"];

    let answer = export(json!({})).unwrap();
    let bytes = std::fs::read(&out).unwrap();
    assert_eq!((answer["redacted"].clone(), answer["bytes"].as_u64()), (json!(true), Some(bytes.len() as u64)));
    assert!(secrets.iter().all(|s| !contains(&bytes, s)), "a secret is in the redacted trace");
    // What the trace is for stays: the flow's slice with its URL, the launch's name.
    assert!(contains(&bytes, "GET https://api.test/v1?api_key=[redacted]&page=2") && contains(&bytes, "launch"));
    let trace = sim_trace::perfetto::read(&bytes).unwrap();
    let origin = 1_000_000_000;
    assert!(
        trace.track_events.iter().any(|e| e.ts == origin + ms(1) as u64 && &*e.name == "GET https://api.test/v1?api_key=[redacted]&page=2")
    );
    #[cfg(unix)]
    assert_eq!(std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(&out).unwrap().permissions()) & 0o777, 0o600);

    // `reveal` writes what was recorded; `redact: false` is refused.
    let answer = export(json!({"reveal": true})).unwrap();
    assert_eq!(answer["redacted"], false);
    let bytes = std::fs::read(&out).unwrap();
    // Flow headers aren't in the trace (the URL, its query secrets, typed text and arguments are).
    assert!(
        ["hunter2", "tok-9", "KEY123", "otp-482913"].iter().all(|s| contains(&bytes, s)),
        "revealed: the secrets in the trace are as recorded"
    );
    assert!(export(json!({"redact": false})).unwrap_err().contains("reveal"));
}

#[test]
fn a_range_bounds_the_export_and_bad_calls_say_what_is_wrong() {
    let rig = Rig::new();
    let (id, _) = events_fixture(&rig);
    let out = rig.root.join("r.pftrace");
    let call = |extra: Value| {
        let mut p = json!({"id": id, "format": "perfetto", "path": out.to_str().unwrap()});
        p.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        rig.call("recording_export", p)
    };
    let whole = call(json!({})).unwrap()["bytes"].as_u64().unwrap();
    let part = call(json!({"range": {"from_ns": ms(10)}})).unwrap()["bytes"].as_u64().unwrap();
    assert!(part < whole, "{part} < {whole}");
    assert!(call(json!({"range": {"from_ns": 5, "to_ns": 5}})).unwrap_err().contains("before it starts"));
    assert!(call(json!({"range": 3})).unwrap_err().contains("range"));
    assert!(call(json!({"format": "csv"})).unwrap_err().contains("perfetto"));
    assert!(rig.call("recording_export", json!({"id": id, "format": "perfetto"})).unwrap_err().contains("path"));
    assert!(call(json!({"path": rig.root.to_str().unwrap()})).unwrap_err().contains("directory"));
    assert!(rig.call("recording_export", json!({"id": "rec-nope", "format": "perfetto", "path": out.to_str().unwrap()})).is_err());
    // A failed export leaves no half file next to the target.
    let tmp = rig.root.join("no/such/dir/x.pftrace");
    assert!(call(json!({"path": tmp.to_str().unwrap()})).is_err());
    assert!(!rig.root.join("no").exists());
}

#[test]
fn rows_that_are_not_json_never_count_toward_the_cap() {
    let rig = Rig::new();
    let (id, dir) = rig.make();
    let file = dir.join("network/flows.jsonl");
    let rows: Vec<Value> = (0..3).map(|k| flow(k * 1_000, k * 1_000 + 500, &format!("https://api.test/{k}"), json!({}))).collect();
    write_track(&file, &rows);
    // Overflow past the cap that is all garbage: a valid line shape for the index, not JSON.
    let mut text = std::fs::read_to_string(&file).unwrap();
    for k in 0..5 {
        text.push_str(&format!("{{\"t\":{},nope\n", ms(10_000 + k)));
    }
    std::fs::write(&file, text).unwrap();
    let out = capped(3, || export(&rig, &id, &out_path(&rig, "junk.har"), json!({}))).unwrap();
    assert_eq!((out["entries"].as_u64(), out["warnings"].clone()), (Some(3), json!([])));
}

#[test]
fn the_http_version_the_flow_recorded_is_written() {
    let rig = Rig::new();
    let (id, dir) = rig.make();
    let mut h2 = flow(1_000, 1_100, "https://api.test/h2", json!({}));
    h2["http_version"] = "h2".into();
    write_track(&dir.join("network/flows.jsonl"), &[h2, flow(2_000, 2_100, "https://api.test/old", json!({}))]);
    let path = out_path(&rig, "ver.har");
    export(&rig, &id, &path, json!({})).unwrap();
    let har: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let v = |i: usize| {
        (har["log"]["entries"][i]["request"]["httpVersion"].clone(), har["log"]["entries"][i]["response"]["httpVersion"].clone())
    };
    assert_eq!(v(0), (json!("h2"), json!("h2")));
    assert_eq!(v(1), (json!("HTTP/1.1"), json!("HTTP/1.1")));
}

#[test]
fn a_perfetto_export_counts_only_the_rows_in_the_range_against_the_cap() {
    let rig = Rig::new();
    let (id, _) = events_fixture(&rig);
    let out = rig.root.join("cap.pftrace");
    let call = |extra: Value| {
        let mut p = json!({"id": id, "format": "perfetto", "path": out.to_str().unwrap()});
        p.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        capped(5, || rig.call("recording_export", p)).unwrap()
    };
    // Events 20..=24 are at 10..=12 ms, past the first 5 rows of the file.
    let late = call(json!({"range": {"from_ns": ms(10)}}));
    assert_eq!((late["rows"]["events"].clone(), late["warnings"].clone()), (json!(5), json!([])));
    let all = call(json!({}));
    assert_eq!(all["rows"]["events"], 5);
    assert!(all["warnings"][0].as_str().unwrap().starts_with("truncated:events"), "{all}");
}

#[test]
fn one_overlap_rule_for_har_and_perfetto_keeps_instants_at_from_and_event_spans() {
    let rig = Rig::new();
    let (id, dir) = rig.make();
    write_track(
        &dir.join("network/flows.jsonl"),
        &[
            flow(1_000, 1_000, "https://api.test/at-from", json!({})),
            json!({"t": ms(1_500), "method": "GET", "url": "https://api.test/no-end", "headers": {}}),
            flow(500, 600, "https://api.test/before", json!({})),
        ],
    );
    // A swipe from 800 ms for 400 ms starts before the range and overlaps it.
    let mut swipe = event(ms(800), "swipe", json!({}));
    swipe["d"] = json!(ms(400));
    write_track(&dir.join("events.jsonl"), &[swipe, event(ms(100), "tap", json!({}))]);
    let range = json!({"range": {"from_ns": ms(1_000), "to_ns": ms(2_000)}});
    let har = export(&rig, &id, &out_path(&rig, "inst.har"), range.clone()).unwrap();
    assert_eq!(har["entries"], 2, "{har}");
    let mut p = json!({"id": id, "format": "perfetto", "path": out_path(&rig, "inst.pftrace").to_str().unwrap()});
    p.as_object_mut().unwrap().extend(range.as_object().unwrap().clone());
    let out = rig.call("recording_export", p).unwrap();
    assert_eq!((out["rows"]["events"].clone(), out["rows"]["flows"].clone()), (json!(1), json!(2)), "{out}");
}

#[test]
fn rows_the_filter_refuses_are_still_counted_after_the_cap_is_hit() {
    let rig = Rig::new();
    let id = many(&rig, 10);
    // 4 kept of the first 6 overlapping flows (cap 4), the other 4 outside the range.
    let range = json!({"range": {"from_ns": ms(0), "to_ns": ms(6_000)}});
    let out = capped(4, || export(&rig, &id, &out_path(&rig, "ref.har"), range)).unwrap();
    assert_eq!(out["skipped"], 4, "{out}");
}

#[test]
fn replace_false_refuses_an_existing_file_and_leaves_it_alone() {
    let rig = Rig::new();
    let id = fixture(&rig);
    let path = out_path(&rig, "keep.har");
    std::fs::write(&path, "mine").unwrap();
    let e = export(&rig, &id, &path, json!({"replace": false})).unwrap_err();
    assert!(e.contains("already exists"), "{e}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "mine");
    // Nothing left beside it, and a free name still works.
    let free = out_path(&rig, "free.har");
    export(&rig, &id, &free, json!({"replace": false})).unwrap();
    assert!(std::fs::read_to_string(&free).unwrap().contains("entries"));
    let strays: Vec<_> = std::fs::read_dir(path.parent().unwrap())
        .unwrap()
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter(|n| n.ends_with(".tmp"))
        .collect();
    assert!(strays.is_empty(), "{strays:?}");
}

#[test]
fn replace_defaults_to_replacing_the_file() {
    let rig = Rig::new();
    let id = fixture(&rig);
    let path = out_path(&rig, "over.har");
    std::fs::write(&path, "old").unwrap();
    export(&rig, &id, &path, json!({})).unwrap();
    assert_ne!(std::fs::read_to_string(&path).unwrap(), "old");
}

#[test]
fn a_file_that_appears_while_writing_is_not_replaced() {
    let dir = sim_core::scratch::Scratch::new("simee-publish");
    std::fs::create_dir_all(&dir).unwrap();
    let (tmp, out) = (dir.join("a.tmp"), dir.join("a.har"));
    std::fs::write(&tmp, "new").unwrap();
    std::fs::write(&out, "theirs").unwrap();
    let e = sim_api_core::owner_files::publish(&tmp, &out, false).unwrap_err();
    assert_eq!(e.kind(), std::io::ErrorKind::AlreadyExists);
    assert_eq!(std::fs::read_to_string(&out).unwrap(), "theirs");
}

#[test]
fn two_concurrent_writers_to_one_path_leave_exactly_one_whole_file() {
    let dir = sim_core::scratch::Scratch::new("simee-race");
    std::fs::create_dir_all(&dir).unwrap();
    let out = dir.join("race.bin");
    for round in 0..20 {
        let _ = std::fs::remove_file(&out);
        let barrier = std::sync::Barrier::new(2);
        let results: Vec<(u8, Result<u64, String>)> = std::thread::scope(|s| {
            let hs: Vec<_> = b"ab"
                .iter()
                .copied()
                .map(|byte| {
                    let (out, barrier) = (&out, &barrier);
                    s.spawn(move || {
                        let data = vec![byte; 1 << 20];
                        barrier.wait();
                        (byte, sim_api_core::owner_files::write_bytes_owner_only(out, &data, false))
                    })
                })
                .collect();
            hs.into_iter().map(|h| h.join().unwrap()).collect()
        });
        let wins: Vec<_> = results.iter().filter(|(_, r)| r.is_ok()).collect();
        assert_eq!(wins.len(), 1, "round {round}: {results:?}");
        let loser = results.iter().find(|(_, r)| r.is_err()).unwrap();
        assert!(loser.1.as_ref().unwrap_err().contains("already exists"), "{loser:?}");
        let body = std::fs::read(&out).unwrap();
        assert!(body.len() == 1 << 20 && body.iter().all(|b| *b == wins[0].0), "round {round}: the winner's whole content");
    }
    let strays: Vec<_> =
        std::fs::read_dir(&dir).unwrap().filter_map(|e| e.ok()?.file_name().into_string().ok()).filter(|n| n.ends_with(".tmp")).collect();
    assert!(strays.is_empty(), "{strays:?}");
}
