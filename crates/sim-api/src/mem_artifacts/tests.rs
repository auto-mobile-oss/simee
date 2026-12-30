use std::path::PathBuf;

use serde_json::{Value, json};

use super::*;

fn store(tag: &str) -> (sim_core::scratch::Scratch, Store) {
    let root = sim_core::scratch::Scratch::short(&format!("sa-memart-{tag}"));
    let store = Store::new(&root);
    (root, store)
}

fn report<'a>(device: &'a str, app: Option<&'a str>, text: &'a str) -> Report<'a> {
    Report { device, platform: Platform::Ios, app, tool: "leaks", pid: 77, text }
}

fn ids(v: &Value) -> Vec<String> {
    v["artifacts"].as_array().expect("artifacts").iter().map(|a| a["id"].as_str().expect("id").to_owned()).collect()
}

#[test]
fn a_kept_report_is_listed_with_its_device_app_kind_time_and_size() {
    let (_dir, s) = store("list");
    let a = keep_report(&s, &report("udid-1", Some("com.example.app"), "leaks report\n")).expect("keep");
    assert_eq!(
        (a["device"].as_str(), a["app"].as_str(), a["kind"].as_str(), a["tool"].as_str()),
        (Some("udid-1"), Some("com.example.app"), Some("mem_report"), Some("leaks"))
    );
    assert!(a["time"].as_i64().is_some_and(|t| t > 1_700_000_000_000));
    assert!(a["bytes"].as_u64().is_some_and(|b| b > 13), "the report and its manifest");
    assert_eq!(a["evicted"], json!([]));
    let listed = call_in(&s, "mem_artifacts", &json!({})).expect("list");
    assert_eq!(ids(&listed), [a["id"].as_str().expect("id")]);
    assert_eq!(listed["artifacts"][0]["path"], a["path"]);
    assert_eq!(listed["budget_bytes"], ma::DEFAULT_BUDGET_BYTES);
    std::fs::remove_dir_all(s.root()).ok();
}

#[test]
fn a_listing_filters_by_device_app_and_kind_and_refuses_an_unknown_kind() {
    let (_dir, s) = store("filter");
    let a = keep_report(&s, &report("d1", Some("com.a"), "a")).expect("a");
    let b = keep_report(&s, &report("d1", Some("com.b"), "b")).expect("b");
    let c = keep_report(&s, &report("d2", Some("com.a"), "c")).expect("c");
    let want = |p: Value| ids(&call_in(&s, "mem_artifacts", &p).expect("list"));
    let id = |v: &Value| v["id"].as_str().expect("id").to_owned();
    assert_eq!(want(json!({"device": "d1"})).len(), 2);
    assert_eq!(want(json!({"bundle_id": "com.a"})).len(), 2);
    assert_eq!(want(json!({"device": "d2", "bundle_id": "com.a"})), [id(&c)]);
    assert_eq!(want(json!({"device": "d1", "bundle_id": "com.b", "kind": "mem_report"})), [id(&b)]);
    assert!(want(json!({"kind": "hprof"})).is_empty());
    assert!(call_in(&s, "mem_artifacts", &json!({"kind": "trace"})).is_err_and(|e| e.contains("hprof, memgraph, mem_report")));
    let _ = a;
    std::fs::remove_dir_all(s.root()).ok();
}

#[test]
fn an_artifact_is_fetched_as_text_or_base64_or_by_path_when_big() {
    let (_dir, s) = store("fetch");
    let a = keep_report(&s, &report("d1", None, "Process: 77\n10 leaks\n")).expect("keep");
    let id = a["id"].as_str().expect("id");
    let got = call_in(&s, "mem_artifact", &json!({"id": id})).expect("fetch");
    assert_eq!(
        (got["text"].as_str(), got["truncated"].as_bool(), got["size"].as_u64()),
        (Some("Process: 77\n10 leaks\n"), Some(false), Some(21))
    );
    let cut = call_in(&s, "mem_artifact", &json!({"id": id, "max_bytes": 7})).expect("cut");
    assert_eq!((cut["text"].as_str(), cut["truncated"].as_bool()), (Some("Process"), Some(true)));
    let meta = call_in(&s, "mem_artifact", &json!({"id": id, "content": false})).expect("meta");
    assert!(meta.get("text").is_none() && meta["path"] == a["path"]);
    for bad in [json!({"id": id, "max_bytes": 0}), json!({"id": id, "max_bytes": 99_999_999_999u64})] {
        assert!(call_in(&s, "mem_artifact", &bad).is_err_and(|e| e.contains("`max_bytes`")), "{bad}");
    }
    assert!(call_in(&s, "mem_artifact", &json!({})).is_err());
    assert!(call_in(&s, "mem_artifact", &json!({"id": "nope"})).is_err_and(|e| e.contains("no memory artifact")));
    std::fs::remove_dir_all(s.root()).ok();
}

#[test]
fn a_binary_artifact_is_base64_within_max_bytes_and_a_note_beyond() {
    let (_dir, s) = store("binary");
    let t0 = wall_ms();
    let id = Records::new_id("hprof", t0);
    let m = Manifest {
        id: id.clone(),
        kind: "hprof".into(),
        device: "d1".into(),
        platform: Platform::Android,
        app: Some("com.x".into()),
        t0,
        t1: t0,
        tool: "am dumpheap".into(),
        tool_version: None,
        format: "hprof".into(),
        bytes: 0,
        path: "a.hprof".into(),
        open_with: None,
        summary: Value::Null,
    };
    s.commit_artifact(m, &[1, 2, 3, 4]).expect("commit");
    let got = call_in(&s, "mem_artifact", &json!({"id": id})).expect("fetch");
    assert_eq!(got["base64"], "AQIDBA==");
    let big = call_in(&s, "mem_artifact", &json!({"id": id, "max_bytes": 2})).expect("big");
    assert!(big.get("base64").is_none() && big["note"].as_str().is_some_and(|n| n.contains("read it at `path`")), "{big}");
    std::fs::remove_dir_all(s.root()).ok();
}

#[test]
fn deleting_removes_the_file_and_only_memory_artifacts_can_be_named() {
    let (_dir, s) = store("delete");
    let a = keep_report(&s, &report("d1", None, "x")).expect("keep");
    let id = a["id"].as_str().expect("id");
    let path = PathBuf::from(a["path"].as_str().expect("path"));
    assert!(path.is_file());
    let gone = call_in(&s, "mem_artifact_delete", &json!({"id": id})).expect("delete");
    assert_eq!(gone["deleted"], id);
    assert!(!path.exists());
    assert!(call_in(&s, "mem_artifact_delete", &json!({"id": id})).is_err_and(|e| e.contains("no memory artifact")));
    assert_eq!(ids(&call_in(&s, "mem_artifacts", &json!({})).expect("list")), Vec::<String>::new());
    // A trace of the same store isn't a memory artifact: perf_record_delete is its method.
    let t0 = wall_ms();
    let tid = Records::new_id("trace", t0);
    let m = Manifest {
        id: tid.clone(),
        kind: "trace".into(),
        device: "d1".into(),
        platform: Platform::Ios,
        app: None,
        t0,
        t1: t0,
        tool: "xctrace".into(),
        tool_version: None,
        format: "xctrace".into(),
        bytes: 0,
        path: "t.trace".into(),
        open_with: None,
        summary: Value::Null,
    };
    s.commit_artifact(m, b"t").expect("trace");
    assert!(call_in(&s, "mem_artifact_delete", &json!({"id": tid})).is_err_and(|e| e.contains("not a memory artifact")));
    assert!(call_in(&s, "mem_artifact", &json!({"id": tid})).is_err());
    assert!(s.records().get(&tid).expect("get").is_some());
    std::fs::remove_dir_all(s.root()).ok();
}

#[test]
fn artifacts_are_owner_only() {
    let (_dir, s) = store("perm");
    let a = keep_report(&s, &report("d1", None, "secret heap contents")).expect("keep");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let path = PathBuf::from(a["path"].as_str().expect("path"));
        let mode = |p: &std::path::Path| std::fs::metadata(p).expect("meta").permissions().mode() & 0o777;
        assert_eq!(mode(&path), 0o600);
        assert_eq!(mode(path.parent().expect("dir")), 0o700);
        assert_eq!(mode(&path.parent().expect("dir").join("manifest.json")), 0o600);
    }
    let _ = a;
    std::fs::remove_dir_all(s.root()).ok();
}

#[test]
fn the_oldest_artifacts_go_when_the_budget_is_over_and_the_new_one_stays() {
    let (_dir, s) = store("evict");
    let a = keep_report(&s, &report("d1", None, &"a".repeat(2000))).expect("a");
    std::thread::sleep(std::time::Duration::from_millis(5));
    let b = keep_report(&s, &report("d1", None, &"b".repeat(2000))).expect("b");
    std::thread::sleep(std::time::Duration::from_millis(5));
    let c = keep_report(&s, &report("d1", None, &"c".repeat(2000))).expect("c");
    let one = c["bytes"].as_u64().expect("bytes");
    // Room for two: the oldest goes, the newest stays, and what went is named.
    let gone = enforce(&s, one * 2 + 10, Some(c["id"].as_str().expect("id"))).expect("enforce");
    assert_eq!(gone, [a["id"].as_str().expect("id")]);
    assert_eq!(
        ids(&call_in(&s, "mem_artifacts", &json!({})).expect("list")),
        [c["id"].as_str().expect("id"), b["id"].as_str().expect("id")]
    );
    assert!(!PathBuf::from(a["path"].as_str().expect("path")).exists());
    // A budget of nothing keeps only the one just added.
    let gone = enforce(&s, 0, Some(c["id"].as_str().expect("id"))).expect("enforce");
    assert_eq!(gone, [b["id"].as_str().expect("id")]);
    assert_eq!(ids(&call_in(&s, "mem_artifacts", &json!({})).expect("list")), [c["id"].as_str().expect("id")]);
    std::fs::remove_dir_all(s.root()).ok();
}

#[test]
fn a_memgraph_slot_is_kept_once_the_tool_wrote_it_and_gone_when_not() {
    let (_dir, s) = store("graph");
    let (id, path) = memgraph_slot(&s, "d1").expect("slot");
    std::fs::write(&path, b"graph").expect("write");
    let v = keep_memgraph(&s, &id, &report("d1", Some("com.x"), "")).expect("keep");
    assert_eq!((v["kind"].as_str(), v["format"].as_str()), (Some("memgraph"), Some("memgraph")));
    let got = call_in(&s, "mem_artifact", &json!({"id": id})).expect("fetch");
    assert_eq!(got["base64"], "Z3JhcGg=");
    let (id2, path2) = memgraph_slot(&s, "d1").expect("slot");
    assert!(path2.parent().is_some_and(|d| d.is_dir()));
    discard(&s, "d1", &id2);
    assert!(!path2.parent().expect("dir").exists());
    std::fs::remove_dir_all(s.root()).ok();
}

#[cfg(unix)]
#[test]
fn a_kept_memgraph_is_attached_to_the_devices_live_recording() {
    use sim_recording::recording::{Clock as RecordingClock, Device, Origin, OriginKind, RecordingStore, State};
    let (_dir, s) = store("graph-attach");
    let recordings = RecordingStore::new(s.root().join("recordings"));
    let clock = RecordingClock::start("CLOCK_MONOTONIC", sim_hostclock::mono_ns(), wall_ms().unsigned_abs() * 1_000_000);
    let device = Device {
        id: "d1".into(),
        name: "d1".into(),
        platform: Some(Platform::Ios),
        form_factor: None,
        sub_platform: None,
        runtime: None,
        screen: None,
        ..Default::default()
    };
    let made = recordings.create(device, Origin { kind: OriginKind::Manual, reason: None, ..Default::default() }, clock).expect("create");
    let rid = made.manifest.id.clone();
    recordings.update("d1", &rid, |m| m.state = State::Recording).expect("recording");
    let _live = crate::record::hold_live_for_test(&recordings.dir("d1", &rid).expect("dir")).expect("live");
    let (id, path) = memgraph_slot(&s, "d1").expect("slot");
    std::fs::write(&path, b"graph").expect("write");
    keep_memgraph(&s, &id, &report("d1", Some("com.x"), "")).expect("keep");
    let m = recordings.open("d1", &rid).expect("open").manifest;
    assert_eq!(m.attachments.len(), 1, "{:?}", m.attachments);
    assert_eq!((m.attachments[0].kind.as_str(), m.attachments[0].record_id.as_deref()), ("memgraph", Some(id.as_str())));
    std::fs::remove_dir_all(s.root()).ok();
}
