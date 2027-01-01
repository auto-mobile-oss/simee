//! `recording_attach`, the automatic attach of perf records, and the perf window (#1045): on
//! fixture recordings (the clock starts at mono 1 s, Unix 1.7e9 s), and on a take fed samples.

#![allow(clippy::unwrap_used)]

use std::path::PathBuf;

use serde_json::{Value, json};
use sim_core::clock::{ClockMap, Snapshot};
use sim_core::perf::record::{Manifest as PerfRecord, Records};
use sim_core::perf::store::Store;
use sim_core::platform::Platform;
use sim_recording::recording::Manifest;
#[cfg(unix)]
use sim_recording::recording::{State, Video, VideoState};

use super::read_tests::Rig;
use super::*;
use super::{attach, perf_window};

const ORIGIN_UNIX_MS: i64 = 1_700_000_000_000;

fn records(rig: &Rig) -> Records {
    Records::new(rig.root.join("records"))
}

/// A perf record of `device` with an artifact `file` holding `bytes`, over `[t0, t1]` Unix ms.
fn record(rig: &Rig, device: &str, kind: &str, format: &str, file: &str, t0: i64, t1: i64) -> PerfRecord {
    let records = records(rig);
    let id = Records::new_id(kind, t0);
    let dir = records.create_dir(device, &id).unwrap();
    std::fs::write(dir.join(file), format!("artifact of {id}")).unwrap();
    records
        .commit(PerfRecord {
            id,
            kind: kind.into(),
            device: device.into(),
            platform: Platform::Android,
            app: None,
            t0,
            t1,
            tool: "simee".into(),
            tool_version: None,
            format: format.into(),
            bytes: 0,
            path: file.into(),
            open_with: None,
            summary: json!({}),
        })
        .unwrap()
}

/// #3305: `signposts stop` keeps a trace record; attached, its intervals are in the recording's export.
#[test]
fn an_attached_signpost_collection_is_drawn_in_the_perfetto_export() {
    use sim_core::signposts::{Collected, Interval, export};
    let rig = Rig::new();
    let (id, dir) = rig.make();
    rig.rec.store.update("pixel", &id, |m| m.span.t1_ns = 9_000_000_000).unwrap();
    let fetch = Interval {
        pid: 7,
        subsystem: "com.acme".into(),
        category: "net".into(),
        name: "fetch".into(),
        id: 1,
        begin_s: 3.0,
        end_s: 3.4,
        message: String::new(),
    };
    let trace = export::perfetto(&Collected { intervals: vec![fetch], ..Collected::default() }, 5.0);
    let commit = |file: &str, summary: Value| {
        let records = records(&rig);
        let id = Records::new_id("trace", ORIGIN_UNIX_MS + 1_000);
        std::fs::write(records.create_dir("pixel", &id).unwrap().join(file), &trace).unwrap();
        let (t0, t1) = (ORIGIN_UNIX_MS + 1_000, ORIGIN_UNIX_MS + 4_000);
        let made = PerfRecord {
            id,
            kind: "trace".into(),
            device: "pixel".into(),
            platform: Platform::Ios,
            app: None,
            t0,
            t1,
            tool: "simee".into(),
            tool_version: None,
            format: "perfetto-trace".into(),
            bytes: 0,
            path: file.into(),
            open_with: None,
            summary,
        };
        records.commit(made).unwrap()
    };
    let out = rig.root.join("out.pftrace");
    let export = || rig.call("recording_export", json!({"id": id, "format": "perfetto", "path": out.to_str().unwrap()})).unwrap();
    // Any other trace stays an attachment's bar.
    let other = commit("other.perfetto-trace", json!({}));
    rig.call("recording_attach", json!({"id": id, "record_id": other.id})).unwrap();
    assert_eq!(export()["rows"]["signposts"], 0);

    let mine = commit("signposts.perfetto-trace", json!({"source": "signposts"}));
    let attached = rig.call("recording_attach", json!({"id": id, "record_id": mine.id})).unwrap();
    assert_eq!(attached["attached"]["source"], "signposts");
    let m = manifest(&rig, &id);
    let fields = crate::format_tests::check_file(&rig.rec.store.dir(&m.device.id, &m.id).unwrap(), crate::format_tests::MANIFEST);
    assert!(fields.contains("attachments[].source"));
    let answer = export();
    assert_eq!((&answer["rows"]["signposts"], &answer["warnings"]), (&json!(1), &json!([crate::export_bundle::attachments_omitted(2)])));
    let merged = sim_core::perfetto::read(&std::fs::read(&out).unwrap()).unwrap();
    // The host's clock, as in the collection's own trace.
    assert!(merged.track_events.iter().any(|e| &*e.name == "fetch" && e.ts == 3_000_000_000), "{:?}", merged.track_events);

    let page = |more: Value| {
        let mut p = json!({"id": id, "track": "signposts"});
        p.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        rig.call("recording_events", p)
    };
    let all = page(json!({})).unwrap();
    assert_eq!((&all["next_cursor"], &all["redacted"], all.get("warnings")), (&json!(null), &json!(false), None));
    let row = &all["rows"][0];
    assert_eq!(
        (&row["name"], &row["category"], &row["pid"], row["end"].as_i64().unwrap() - row["t"].as_i64().unwrap()),
        (&json!("fetch"), &json!("com.acme:net"), &json!(7), 400_000_000)
    );
    assert_eq!(page(json!({"q": "ACME"})).unwrap()["rows"], all["rows"]);
    assert_eq!(page(json!({"q": "other"})).unwrap()["rows"], json!([]));
    assert_eq!(page(json!({"from_ns": row["end"]})).unwrap()["rows"], json!([]), "a row is at its start");

    std::fs::write(dir.join("attachments/signposts.perfetto-trace"), "not a trace").unwrap();
    assert!(page(json!({})).unwrap_err().starts_with("unreadable:signposts"));
    let answer = export();
    assert_eq!(answer["rows"]["signposts"], 0);
    assert!(answer["warnings"][0].as_str().unwrap().starts_with("unreadable:signposts"), "{answer}");
}

fn manifest(rig: &Rig, id: &str) -> Manifest {
    serde_json::from_value(rig.call("recording", json!({"id": id, "reveal": true})).unwrap()).unwrap()
}

fn host_file(rig: &Rig, name: &str, body: &str) -> PathBuf {
    let path = rig.root.join(name);
    std::fs::write(&path, body).unwrap();
    path
}

#[cfg(unix)]
/// Makes the finished recording `id` look like one a process is writing now.
fn go_live(rig: &Rig, id: &str, dir: &std::path::Path) -> std::fs::File {
    rig.rec.store.update("pixel", id, |m| m.state = State::Recording).unwrap();
    take::hold_live(dir).unwrap()
}

#[test]
fn a_file_is_copied_in_under_its_own_name_with_the_whole_recording_as_its_range() {
    let rig = Rig::new();
    let (id, dir) = rig.make();
    rig.rec.store.update("pixel", &id, |m| m.span.t1_ns = 9_000_000_000).unwrap();
    let file = host_file(&rig, "trace.perfetto", "PERFETTO");
    let out = rig.call("recording_attach", json!({"id": id, "path": file, "kind": "perfetto"})).unwrap();
    let a = &out["attached"];
    assert_eq!((&a["name"], &a["path"], &a["kind"]), (&json!("trace.perfetto"), &json!("attachments/trace.perfetto"), &json!("perfetto")));
    assert_eq!((&a["t0_ns"], &a["t1_ns"]), (&json!(0), &json!(9_000_000_000u64)));
    assert_eq!(a.get("record_id"), None);
    assert_eq!(std::fs::read_to_string(dir.join("attachments/trace.perfetto")).unwrap(), "PERFETTO");
    assert_eq!((&out["attachment_count"], out.get("attachments")), (&json!(1), None));
    assert_eq!(manifest(&rig, &id).attachments.len(), 1, "the manifest has it");
    assert!(file.exists(), "the caller's file stays");
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = std::fs::metadata(dir.join("attachments/trace.perfetto")).unwrap();
        assert_eq!((meta.mode() & 0o777, meta.nlink()), (0o600, 1), "private, and a copy of a path");
    }
    // A range the caller gave, and a name.
    let again = rig
        .call("recording_attach", json!({"id": id, "path": file, "kind": "perfetto", "t0_ns": 2, "t1_ns": 5, "name": "mine.bin"}))
        .unwrap();
    assert_eq!(
        (&again["attached"]["name"], &again["attached"]["t0_ns"], &again["attached"]["t1_ns"]),
        (&json!("mine.bin"), &json!(2), &json!(5))
    );
    // The same file again takes the next free name; a name asked for that is taken is refused.
    let third = rig.call("recording_attach", json!({"id": id, "path": file, "kind": "perfetto"})).unwrap();
    assert_eq!(third["attached"]["name"], "trace-2.perfetto");
    assert_eq!(third["attachment_count"], 3);
    assert!(!third.to_string().contains("mine.bin"), "only its own: {third}");
    let err = rig.call("recording_attach", json!({"id": id, "path": file, "kind": "perfetto", "name": "mine.bin"})).unwrap_err();
    assert!(err.contains("already"), "{err}");
    assert_eq!(manifest(&rig, &id).attachments.len(), 3);
}

#[test]
fn a_directory_is_copied_as_a_tree_and_a_link_inside_it_is_left_out() {
    let rig = Rig::new();
    let (id, dir) = rig.make();
    let bundle = rig.root.join("cap.trace");
    std::fs::create_dir_all(bundle.join("data")).unwrap();
    std::fs::write(bundle.join("data/run.bin"), "R").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink("/etc/hostname", bundle.join("leak")).unwrap();
    rig.call("recording_attach", json!({"id": id, "path": bundle, "kind": "xctrace"})).unwrap();
    assert_eq!(std::fs::read_to_string(dir.join("attachments/cap.trace/data/run.bin")).unwrap(), "R");
    assert!(!dir.join("attachments/cap.trace/leak").exists());
}

#[test]
fn a_name_that_could_leave_the_directory_is_refused_and_nothing_is_written() {
    let rig = Rig::new();
    let (id, dir) = rig.make();
    rig.rec.store.update("pixel", &id, |m| m.span.t1_ns = 9_000_000_000).unwrap();
    let file = host_file(&rig, "x.bin", "X");
    for bad in ["../x", "a/b", "..", ".hidden", "a\\b", ""] {
        let err = rig.call("recording_attach", json!({"id": id, "path": file, "kind": "other", "name": bad})).unwrap_err();
        assert!(err.contains("`name`"), "{bad:?}: {err}");
    }
    assert!(!dir.join("attachments").exists() || std::fs::read_dir(dir.join("attachments")).unwrap().next().is_none());
    assert!(!rig.root.join("recordings/pixel/x").exists() && !dir.join("../x").exists());
    assert!(manifest(&rig, &id).attachments.is_empty());
    // A bad kind, a missing file, a link, both sources, neither.
    for (p, want) in [
        (json!({"path": file, "kind": "Bad Kind"}), "`kind`"),
        (json!({"path": file}), "missing `kind`"),
        (json!({"path": rig.root.join("nope"), "kind": "other"}), "nope"),
        (json!({"path": file, "record_id": "r", "kind": "other"}), "not both"),
        (json!({"kind": "other"}), "`path`"),
        (json!({"path": file, "kind": "other", "t0_ns": 5, "t1_ns": 4}), "before"),
        (json!({"record_id": "nope-1", "kind": "other"}), "no perf record"),
    ] {
        let mut p = p;
        p["id"] = json!(id);
        let err = rig.call("recording_attach", p.clone()).unwrap_err();
        assert!(err.contains(want), "{p}: {err}");
    }
    #[cfg(unix)]
    {
        let link = rig.root.join("link");
        std::os::unix::fs::symlink(&file, &link).unwrap();
        assert!(rig.call("recording_attach", json!({"id": id, "path": link, "kind": "other"})).unwrap_err().contains("not a link"));
    }
    assert!(manifest(&rig, &id).attachments.is_empty(), "no refused call left an entry");
}

#[test]
fn a_perf_record_is_attached_with_its_range_mapped_through_the_clock_and_the_store_is_left_alone() {
    let rig = Rig::new();
    let (id, dir) = rig.make();
    rig.rec.store.update("pixel", &id, |m| m.span.t1_ns = 20_000_000_000).unwrap();
    let r = record(&rig, "pixel", "trace", "perfetto-trace", "capture.perfetto-trace", ORIGIN_UNIX_MS + 3_000, ORIGIN_UNIX_MS + 8_000);
    let index = std::fs::read(rig.root.join("records/index.jsonl")).unwrap();
    let out = rig.call("recording_attach", json!({"id": id, "record_id": r.id})).unwrap();
    let a = &out["attached"];
    assert_eq!(
        (&a["kind"], &a["t0_ns"], &a["t1_ns"], &a["record_id"]),
        (&json!("perfetto"), &json!(3_000_000_000u64), &json!(8_000_000_000u64), &json!(r.id))
    );
    assert_eq!(a["name"], "capture.perfetto-trace");
    let copy = dir.join("attachments/capture.perfetto-trace");
    assert_eq!(std::fs::read_to_string(&copy).unwrap(), format!("artifact of {}", r.id));
    // The perf store's own data is as it was; a deleted record leaves the recording's copy.
    assert_eq!(std::fs::read(rig.root.join("records/index.jsonl")).unwrap(), index);
    assert_eq!(records(&rig).get(&r.id).unwrap().unwrap(), r);
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        assert_eq!(std::fs::metadata(&copy).unwrap().nlink(), 2, "hard-linked on the same filesystem");
    }
    // Asked for twice, or by the automatic attach after it, it is the one attachment; a range given wins.
    let again = rig.call("recording_attach", json!({"id": id, "record_id": r.id, "t0_ns": 1})).unwrap();
    assert_eq!(again["attachment_count"], 1);
    records(&rig).delete(&r.id).unwrap();
    assert!(copy.exists());
}

#[test]
fn a_record_kind_and_a_range_the_caller_names_win_over_the_records() {
    let rig = Rig::new();
    let (id, _) = rig.make();
    rig.rec.store.update("pixel", &id, |m| m.span.t1_ns = 20_000_000_000).unwrap();
    let r = record(&rig, "pixel", "hang", "json", "hang.json", ORIGIN_UNIX_MS + 1_000, ORIGIN_UNIX_MS + 2_000);
    let out = rig.call("recording_attach", json!({"id": id, "record_id": r.id})).unwrap();
    assert_eq!(out["attached"]["kind"], "hang", "a record with no attachment kind of its own keeps its kind");
    let r2 = record(&rig, "pixel", "hprof", "hprof", "heap.hprof", ORIGIN_UNIX_MS + 1_000, ORIGIN_UNIX_MS + 2_000);
    let out = rig.call("recording_attach", json!({"id": id, "record_id": r2.id, "kind": "heap", "t1_ns": 7_000_000_000u64})).unwrap();
    let a = &out["attached"];
    assert_eq!((&a["kind"], &a["t0_ns"], &a["t1_ns"]), (&json!("heap"), &json!(1_000_000_000u64), &json!(7_000_000_000u64)));
}

#[cfg(unix)]
#[test]
fn a_record_committed_during_a_recording_is_attached_to_it_and_to_no_other() {
    let rig = Rig::new();
    let (id, dir) = rig.make();
    let _live = go_live(&rig, &id, &dir);
    let perf_root = rig.root.to_path_buf();
    let mine = record(&rig, "pixel", "trace", "perfetto-trace", "t.perfetto-trace", ORIGIN_UNIX_MS + 2_000, ORIGIN_UNIX_MS + 6_000);
    super::auto_attach(&perf_root, &mine);
    let m = manifest(&rig, &id);
    assert_eq!(m.attachments.len(), 1, "{:?}", m.attachments);
    let a = &m.attachments[0];
    assert_eq!(
        (a.kind.as_str(), a.record_id.as_deref(), a.t0_ns, a.t1_ns),
        ("perfetto", Some(mine.id.as_str()), 2_000_000_000, 6_000_000_000)
    );
    assert!(dir.join("attachments/t.perfetto-trace").is_file());
    // Committing the same record again (or the manual attach after it) adds nothing.
    super::auto_attach(&perf_root, &mine);
    assert_eq!(manifest(&rig, &id).attachments.len(), 1);

    // Another device's record isn't attached, a record that ended before the recording began isn't,
    // and neither is one the recording doesn't take in on its own (a hang).
    let other = record(&rig, "tablet", "trace", "perfetto-trace", "o.perfetto-trace", ORIGIN_UNIX_MS + 2_000, ORIGIN_UNIX_MS + 6_000);
    let before = record(&rig, "pixel", "trace", "perfetto-trace", "b.perfetto-trace", ORIGIN_UNIX_MS - 9_000, ORIGIN_UNIX_MS - 1_000);
    let hang = record(&rig, "pixel", "hang", "json", "h.json", ORIGIN_UNIX_MS + 2_000, ORIGIN_UNIX_MS + 3_000);
    for r in [&other, &before, &hang] {
        super::auto_attach(&perf_root, r);
    }
    assert_eq!(manifest(&rig, &id).attachments.len(), 1);
    assert!(!rig.root.join("recordings/tablet").exists(), "no recording was made up for the other device");
}

#[cfg(unix)]
#[test]
fn a_finished_recording_or_one_whose_writer_died_takes_nothing_in() {
    let rig = Rig::new();
    let (done, _) = rig.make();
    let r = record(&rig, "pixel", "hprof", "hprof", "heap.hprof", ORIGIN_UNIX_MS + 1_000, ORIGIN_UNIX_MS + 2_000);
    super::auto_attach(&rig.root, &r);
    assert!(manifest(&rig, &done).attachments.is_empty(), "complete");
    // `recording` in the manifest with no process holding it: a crash, not a live recording.
    rig.rec.store.update("pixel", &done, |m| m.state = State::Recording).unwrap();
    super::auto_attach(&rig.root, &r);
    assert!(manifest(&rig, &done).attachments.is_empty(), "dead");
}

#[cfg(unix)]
#[test]
fn an_attach_racing_the_transcode_commit_leaves_both() {
    let rig = Rig::new();
    let (id, dir) = rig.make();
    let _live = go_live(&rig, &id, &dir);
    rig.rec
        .store
        .update("pixel", &id, |m| m.video = Some(Video { state: VideoState::Transcoding, codec: "h264".into(), ..Video::default() }))
        .unwrap();
    let records: Vec<PerfRecord> = (0..8)
        .map(|i| record(&rig, "pixel", "hprof", "hprof", &format!("h{i}.hprof"), ORIGIN_UNIX_MS + 1_000, ORIGIN_UNIX_MS + 2_000))
        .collect();
    let (store, root) = (rig.rec.store.clone(), rig.root.to_path_buf());
    std::thread::scope(|s| {
        s.spawn(|| {
            for r in &records {
                super::auto_attach(&root, r);
            }
        });
        s.spawn(|| {
            std::thread::sleep(std::time::Duration::from_millis(2));
            store.update("pixel", &id, |m| m.video.as_mut().unwrap().state = VideoState::Webm).unwrap();
        });
    });
    let m = manifest(&rig, &id);
    assert_eq!(m.video.unwrap().state, VideoState::Webm, "the transcode's commit stands");
    assert_eq!(m.attachments.len(), 8, "and so does every attachment");
}

// ---------------------------------------------------------------------------------------------
// The perf window.

fn unix_target(p: &Value, _: bool) -> Result<crate::stream::Target, String> {
    assert!(p.get("device").is_none_or(|d| d == "pixel"));
    Ok(crate::stream::Target {
        platform: Platform::Android,
        udid: "pixel".into(),
        name: "pixel".into(),
        state: sim_core::device::DeviceState::Booted,
        avd_dir: None,
        screen: Some((96, 160)),
        set: None,
        external: false,
    })
}

/// A recorder over a fake encoder: its root, and the recording it started.
fn recording() -> (Rig, String) {
    let rig = Rig::new();
    let started = rig.rec.call("record_start", &json!({"lease_s": 0}), &mut unix_target).unwrap();
    let id = started["id"].as_str().unwrap().to_owned();
    (rig, id)
}

fn perf_rows(rig: &Rig, id: &str) -> Vec<Value> {
    let page = rig.rec.call("recording_events", &json!({"id": id, "track": "perf", "limit": 1000}), &mut unix_target).unwrap();
    page["rows"].as_array().unwrap().clone()
}

#[test]
fn samples_at_1_hz_for_ten_seconds_land_as_ten_rows_per_metric_at_the_right_times() {
    let (rig, id) = recording();
    let origin = manifest(&rig, &id).clock.origin_mono_ns;
    for i in 1..=10u64 {
        for (m, v) in [("frames.fps", 60.0 - i as f64), ("frames.long", i as f64)] {
            let fed = rig.rec.feed("pixel", "perf", origin + i * 1_000_000_000, json!({"m": m, "v": v}));
            assert_eq!(fed, Fed::Local(1));
        }
    }
    // Before the recording began is nobody's.
    rig.rec.feed("pixel", "perf", origin - 1, json!({"m": "frames.fps", "v": 1.0}));
    let live = manifest(&rig, &id);
    assert_eq!(live.tracks.perf.as_ref().map(|p| p.file.as_str()), Some("perf/samples.jsonl"), "named as soon as it has a row");
    let stopped = rig.call("record_stop", json!({"id": id})).unwrap();
    assert_eq!(stopped["state"], "complete");
    crate::format_tests::check(&rig.rec.store.dir(&live.device.id, &id).unwrap());
    let rows = perf_rows(&rig, &id);
    for metric in ["frames.fps", "frames.long"] {
        let mine: Vec<&Value> = rows.iter().filter(|r| r["m"] == metric).collect();
        assert_eq!(mine.len(), 10, "{metric}");
        let times: Vec<i64> = mine.iter().map(|r| r["t"].as_i64().unwrap()).collect();
        assert_eq!(times, (1..=10).map(|i| i * 1_000_000_000).collect::<Vec<i64>>());
    }
    assert_eq!(rows[0]["t"], 1_000_000_000);
    let m = manifest(&rig, &id);
    assert_eq!(m.tracks.perf.unwrap().metrics, ["frames.fps", "frames.long"]);
    // Nobody records `tablet`, and a sample of a metric the recording doesn't keep isn't written.
    assert_eq!(rig.rec.feed("tablet", "perf", origin, json!({"m": "frames.fps", "v": 1.0})), Fed::NoRecorder);
}

#[test]
fn the_frame_passes_sink_hands_a_recording_its_metrics_only() {
    let (rig, id) = recording();
    let sink = perf_window::Sink { recorders: Arc::downgrade(&rig.rec) };
    use sim_trace::frames::SeriesSink;
    sink.append(
        "pixel",
        0,
        &[("frames.fps", 59.5), ("frames.interval_p95_ms", 3.0), ("frames.long", 2.0), ("frames.idle_s", 0.0), ("frames.fps", f64::NAN)],
    );
    sink.append("tablet", 0, &[("frames.fps", 1.0)]);
    rig.call("record_stop", json!({"id": id})).unwrap();
    let rows = perf_rows(&rig, &id);
    let got: Vec<(&str, f64)> = rows.iter().map(|r| (r["m"].as_str().unwrap(), r["v"].as_f64().unwrap())).collect();
    assert_eq!(got, [("frames.fps", 59.5), ("frames.long", 2.0)]);
}

#[test]
fn a_recording_without_samples_has_no_perf_track() {
    let (rig, id) = recording();
    rig.call("record_stop", json!({"id": id})).unwrap();
    assert!(manifest(&rig, &id).tracks.perf.is_none());
    assert!(!rig.rec.store.dir("pixel", &id).unwrap().join("perf").exists());
}

fn store_with(rig: &Rig, device: &str, samples: &[(&str, i64, f64)]) -> Store {
    let store = Store::with_clock(&rig.root, std::sync::Arc::new(|| ORIGIN_UNIX_MS + 10_000));
    let mut w = store.writer(device).unwrap();
    for (m, t, v) in samples {
        w.push(m, *t, *v).unwrap();
    }
    w.flush().unwrap();
    store
}

#[test]
fn at_stop_the_store_fills_what_the_sampler_missed_and_is_only_read() {
    let rig = Rig::new();
    let dir = rig.root.join("window");
    let live = |t: i64, m: &str, v: f64| json!({"t": t, "m": m, "v": v});
    super::read_tests::write_track(
        &dir.join("perf/samples.jsonl"),
        &[live(1_000_000_000, "frames.fps", 60.0), live(2_000_000_000, "frames.fps", 59.0), live(5_000_000_000, "frames.fps", 58.0)],
    );
    let t = |s: i64| ORIGIN_UNIX_MS + s * 1000;
    let store = store_with(
        &rig,
        "pixel",
        &[
            ("frames.fps", t(1), 1.0), // the sampler had it
            ("frames.fps", t(3), 57.0),
            ("frames.fps", t(4), 56.0),
            ("cpu.pct", t(1), 12.5),
            ("cpu.pct", t(2), 13.5),
            ("mem.footprint", t(3), 1e8),
            ("host.load_per_cpu", t(3), 0.5),
        ],
    );
    let series_before: Vec<_> = std::fs::read_dir(rig.root.join("series/pixel")).unwrap().map(|e| e.unwrap().file_name()).collect();
    let map = ClockMap { snapshots: vec![Snapshot { mono_ns: 1_000_000_000, unix_ns: ORIGIN_UNIX_MS as u64 * 1_000_000 }] };
    let track = perf_window::close(&dir, "pixel", &store, &map, 1_000_000_000, (ORIGIN_UNIX_MS, t(10))).unwrap().unwrap();
    assert_eq!(track.file, "perf/samples.jsonl");
    assert_eq!(track.metrics, ["frames.fps", "cpu.pct", "mem.footprint"]);
    let text = std::fs::read_to_string(dir.join("perf/samples.jsonl")).unwrap();
    let rows: Vec<(i64, String, f64)> = text
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .map(|r| (r["t"].as_i64().unwrap(), r["m"].as_str().unwrap().to_owned(), r["v"].as_f64().unwrap()))
        .collect();
    let s = 1_000_000_000;
    let want = [
        (s, "frames.fps", 60.0),
        (s, "cpu.pct", 12.5),
        (2 * s, "frames.fps", 59.0),
        (2 * s, "cpu.pct", 13.5),
        (3 * s, "frames.fps", 57.0),
        (3 * s, "mem.footprint", 1e8),
        (4 * s, "frames.fps", 56.0),
        (5 * s, "frames.fps", 58.0),
    ];
    let mut got = rows.clone();
    got.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
    let mut want: Vec<(i64, String, f64)> = want.iter().map(|(t, m, v)| (*t, (*m).to_owned(), *v)).collect();
    want.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
    assert_eq!(got, want);
    assert!(rows.windows(2).all(|w| w[0].0 <= w[1].0), "in time order, so the seek index holds");
    // The index was rewritten with the file: a reader finds the row at 4 s.
    let mut reader = sim_recording::recording::track::TrackReader::open(&dir.join("perf/samples.jsonl")).unwrap();
    assert_eq!(reader.range(4 * s, 4 * s + 1, 10, None).unwrap().rows.len(), 1);
    let series_after: Vec<_> = std::fs::read_dir(rig.root.join("series/pixel")).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(series_before, series_after, "the perf store's files are the ones it had");
    assert!(!dir.join("perf/.fill").exists());
}

#[test]
fn with_no_samples_anywhere_there_is_no_track_and_with_only_the_store_there_is_one() {
    let rig = Rig::new();
    let dir = rig.root.join("empty");
    let map = ClockMap { snapshots: vec![Snapshot { mono_ns: 0, unix_ns: ORIGIN_UNIX_MS as u64 * 1_000_000 }] };
    let none = Store::new(&rig.root);
    assert_eq!(perf_window::close(&dir, "pixel", &none, &map, 0, (ORIGIN_UNIX_MS, ORIGIN_UNIX_MS + 5_000)).unwrap(), None);
    let store = store_with(&rig, "pixel", &[("cpu.pct", ORIGIN_UNIX_MS + 1_000, 7.0)]);
    let track = perf_window::close(&dir, "pixel", &store, &map, 0, (ORIGIN_UNIX_MS, ORIGIN_UNIX_MS + 5_000)).unwrap().unwrap();
    assert_eq!(track.metrics, ["cpu.pct"]);
    assert_eq!(std::fs::read_to_string(dir.join("perf/samples.jsonl")).unwrap().lines().count(), 1);
}

#[test]
fn a_copy_over_the_caps_is_refused_and_leaves_nothing_behind() {
    let rig = Rig::new();
    let (id, dir) = rig.make();
    // A sparse file over the byte cap: refused from its size, before a byte is read.
    let big = rig.root.join("big.bin");
    std::fs::File::create(&big).unwrap().set_len(attach::MAX_BYTES + 1).unwrap();
    let err = rig.call("recording_attach", json!({"id": id, "path": big, "kind": "other"})).unwrap_err();
    assert!(err.contains("over the 256 MiB"), "{err}");
    assert!(manifest(&rig, &id).attachments.is_empty());
    let left: Vec<_> =
        std::fs::read_dir(dir.join("attachments")).map(|rd| rd.map(|e| e.unwrap().file_name()).collect()).unwrap_or_default();
    assert!(left.is_empty(), "no part file stays: {left:?}");
}

#[test]
fn the_method_gives_a_copy_the_documented_caps() {
    assert_eq!(attach::copy_budget(), attach::Budget { bytes: attach::MAX_BYTES, entries: attach::MAX_ENTRIES });
}

#[test]
fn a_tree_over_the_entry_budget_is_refused_and_leaves_nothing_behind() {
    let rig = Rig::new();
    let tree = rig.root.join("many");
    std::fs::create_dir_all(&tree).unwrap();
    // The directory itself and five files: six entries against a budget of five.
    for i in 0..5 {
        std::fs::write(tree.join(format!("f{i}")), "").unwrap();
    }
    let dir = rig.root.join("attachments");
    let err = attach::make_part_within(&tree, &dir, false, attach::Budget { bytes: 1000, entries: 5 }).unwrap_err();
    assert!(err.contains("files and directories"), "{err}");
    let left: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert!(left.is_empty(), "no part file stays: {left:?}");
    // One more entry of allowance and the same tree goes in.
    attach::make_part_within(&tree, &dir, false, attach::Budget { bytes: 1000, entries: 6 }).unwrap();
}

#[test]
fn the_byte_allowance_bounds_the_read_not_the_size_first_seen() {
    let rig = Rig::new();
    let src = rig.root.join("grows.bin");
    std::fs::write(&src, vec![7u8; 4096]).unwrap();
    let mut budget = attach::Budget { bytes: 1000, entries: 5 };
    let err = attach::copy_file(&src, &rig.root.join("out"), &mut budget).unwrap_err();
    assert!(err.contains("over the"), "{err}");
    let mut budget = attach::Budget { bytes: 4096, entries: 5 };
    attach::copy_file(&src, &rig.root.join("out2"), &mut budget).unwrap();
    assert_eq!((budget.bytes, budget.entries), (0, 4));
}

#[cfg(unix)]
#[test]
fn a_source_that_is_a_link_is_not_opened() {
    let rig = Rig::new();
    let real = host_file(&rig, "real", "x");
    let link = rig.root.join("lnk");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    assert!(attach::open_plain(&link).unwrap_err().contains("not a link"));
    assert!(attach::open_plain(&real).is_ok());
}

/// By what they are, not by their names: on Windows too.
#[test]
fn a_file_or_directory_replaced_after_it_was_looked_at_is_another() {
    let rig = Rig::new();
    let file = host_file(&rig, "one", "same");
    let other = host_file(&rig, "two", "same");
    // The first stays, under another name: its number isn't given to the second.
    let swap = || {
        std::fs::rename(&file, rig.root.join("was")).unwrap();
        std::fs::rename(&other, &file).unwrap();
    };
    assert!(attach::open_plain_after(&file, swap).unwrap_err().contains("not a link"));
    assert!(attach::open_plain(&file).is_ok(), "the next look finds the new one");

    let (dir, new) = (rig.root.join("tree"), rig.root.join("new"));
    std::fs::create_dir(&dir).unwrap();
    std::fs::create_dir(&new).unwrap();
    let id = sim_core::hostfs::look(&dir).unwrap().1;
    assert!(attach::still_the_dir(&dir, id).unwrap());
    std::fs::rename(&dir, rig.root.join("tree-was")).unwrap();
    std::fs::rename(&new, &dir).unwrap();
    assert!(!attach::still_the_dir(&dir, id).unwrap());
}

#[cfg(unix)]
#[test]
fn a_fifo_is_refused_at_once_not_opened() {
    let rig = Rig::new();
    let (id, dir) = rig.make();
    let fifo = rig.root.join("pipe");
    assert!(std::process::Command::new("mkfifo").arg(&fifo).status().unwrap().success());
    // A regression blocks in `open` for ever: the test times out instead of passing.
    let err = rig.call("recording_attach", json!({"id": id, "path": fifo, "kind": "perfetto"})).unwrap_err();
    assert!(err.contains("not a link, a pipe or a device"), "{err}");
    assert!(attach::open_plain(&fifo).is_err());
    assert!(manifest(&rig, &id).attachments.is_empty());
    let _ = dir;
}

#[test]
fn a_range_past_the_recording_is_cut_or_refused() {
    let rig = Rig::new();
    let (id, _) = rig.make();
    rig.rec.store.update("pixel", &id, |m| m.span.t1_ns = 9_000_000_000).unwrap();
    let file = host_file(&rig, "r.bin", "R");
    let out =
        rig.call("recording_attach", json!({"id": id, "path": file, "kind": "other", "t0_ns": 1, "t1_ns": 99_000_000_000u64})).unwrap();
    assert_eq!(out["attached"]["t1_ns"], 9_000_000_000u64);
    let err = rig.call("recording_attach", json!({"id": id, "path": file, "kind": "other", "t0_ns": 10_000_000_000u64})).unwrap_err();
    assert!(err.contains("after the end"), "{err}");
    assert_eq!(manifest(&rig, &id).attachments.len(), 1, "the refused one left no entry");
}

#[test]
fn a_stray_file_or_a_failed_attach_never_blocks_a_name() {
    let rig = Rig::new();
    let (id, dir) = rig.make();
    rig.rec.store.update("pixel", &id, |m| m.span.t1_ns = 9_000_000_000).unwrap();
    std::fs::create_dir_all(dir.join("attachments")).unwrap();
    std::fs::write(dir.join("attachments/t.bin"), "stray from a crash").unwrap();
    let file = host_file(&rig, "t.bin", "T");
    let out = rig.call("recording_attach", json!({"id": id, "path": file, "kind": "other"})).unwrap();
    assert_eq!(out["attached"]["name"], "t-2.bin", "the directory counts as taken");
    // A refusal under the lock (a start after the end) leaves neither the entry nor the file.
    let err = rig.call("recording_attach", json!({"id": id, "path": file, "kind": "other", "name": "u.bin", "t0_ns": 99_000_000_000u64}));
    assert!(err.is_err());
    assert!(!dir.join("attachments/u.bin").exists());
    let names: Vec<_> =
        std::fs::read_dir(dir.join("attachments")).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    assert!(names.iter().all(|n| !n.starts_with('.')), "no part file stays: {names:?}");
}

#[test]
fn a_rewritten_samples_file_reads_whole_with_or_without_its_index() {
    let rig = Rig::new();
    let path = rig.root.join("perf/samples.jsonl");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let rows: Vec<sim_recording::recording::events::Sample> =
        (0..50).map(|i| sim_recording::recording::events::Sample { t: i * 1_000_000_000, m: "frames.fps".into(), v: 60.0 }).collect();
    // An old pair whose index is for other data.
    super::read_tests::write_track(&path, &[json!({"t": 1, "m": "frames.fps", "v": 1.0})]);
    perf_window::rewrite(&path, &rows).unwrap();
    let mut r = sim_recording::recording::track::TrackReader::open(&path).unwrap();
    assert_eq!(r.count().unwrap(), 50);
    assert_eq!(r.range(40_000_000_000, i64::MAX, 100, None).unwrap().rows.len(), 10);
    // Without the index the data still reads: it is rebuilt by a scan, never read at stale offsets.
    std::fs::remove_file(sim_recording::recording::track::index_path(&path)).unwrap();
    let mut r = sim_recording::recording::track::TrackReader::open(&path).unwrap();
    assert_eq!(r.range(40_000_000_000, i64::MAX, 100, None).unwrap().rows.len(), 10);
    assert!(!path.parent().unwrap().join(".fill").exists());
}
