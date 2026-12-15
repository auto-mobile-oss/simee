use serde_json::json;
use sim_core::perf::record::{Manifest, Records};
use sim_core::scratch::Scratch;

use super::*;

const MS: u64 = 1_000_000;

fn varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8 & 0x7f) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

/// A length-delimited field `field` of `body`.
fn field(out: &mut Vec<u8>, field: u64, body: &[u8]) {
    varint(out, field << 3 | 2);
    varint(out, body.len() as u64);
    out.extend_from_slice(body);
}

fn int(out: &mut Vec<u8>, field: u64, v: u64) {
    varint(out, field << 3);
    varint(out, v);
}

/// A Perfetto trace of one ftrace bundle of print events `(ns, tid, line)`.
fn trace(events: &[(u64, u32, &str)]) -> Vec<u8> {
    let mut bundle = Vec::new();
    for &(ts, tid, line) in events {
        let mut print = Vec::new();
        field(&mut print, 2, format!("{line}\n").as_bytes());
        let mut event = Vec::new();
        int(&mut event, 1, ts);
        int(&mut event, 2, u64::from(tid));
        field(&mut event, 3, &print);
        field(&mut bundle, 2, &event);
    }
    let (mut packet, mut out) = (Vec::new(), Vec::new());
    field(&mut packet, 1, &bundle);
    field(&mut out, 1, &packet);
    out
}

struct Rig {
    store: Store,
    _dir: Scratch,
}

fn rig(name: &str) -> Rig {
    let dir = Scratch::new(&format!("simee-api-perfq-{name}"));
    Rig { store: Store::new(&*dir), _dir: dir }
}

impl Rig {
    /// Keeps `bytes` as the artifact `file` of a new record of `kind`.
    fn keep(&self, kind: &str, platform: Platform, t0: i64, file: &str, write: impl FnOnce(&std::path::Path)) -> String {
        let id = Records::new_id(kind, t0);
        let dir = self.store.records().dir("pixel", &id).expect("dir");
        std::fs::create_dir_all(&dir).expect("mkdir");
        write(&dir.join(file));
        self.store
            .records()
            .commit(Manifest {
                id: id.clone(),
                kind: kind.into(),
                device: "pixel".into(),
                platform,
                app: Some("com.example".into()),
                t0,
                t1: t0 + 1_000,
                tool: "perfetto".into(),
                tool_version: None,
                format: "perfetto-trace".into(),
                bytes: 0,
                path: file.into(),
                open_with: None,
                summary: json!({}),
            })
            .expect("commit");
        id
    }

    fn trace(&self, t0: i64, events: &[(u64, u32, &str)]) -> String {
        let events: Vec<(u64, u32, &str)> = events.iter().map(|&(t, tid, l)| (t * MS, tid, l)).collect();
        let bytes = trace(&events);
        self.keep("trace", Platform::Android, t0, "t.perfetto-trace", |p| std::fs::write(p, &bytes).expect("write"))
    }

    /// A `ui_updates` window kept the way the methods keep one: its JSON answer, and `raw` (a bundle
    /// directory or a file) moved in beside it, named in `summary.trace_file`.
    fn keep_window(&self, t0: i64, raw: Option<&str>, make: impl FnOnce(&std::path::Path)) -> String {
        // The store prunes a record older than its retention as it commits: keep it recent.
        let t0 = sim_core::perf::store::wall_ms() - 10_000 + t0;
        let scratch = self._dir.join(format!("raw-{t0}"));
        std::fs::create_dir_all(&scratch).expect("scratch");
        let raw = raw.map(|name| {
            let path = scratch.join(name);
            make(&path);
            crate::perf::RawTrace::new(path, scratch.clone())
        });
        let mut result = json!({"app": "com.example", "framework": "swiftui", "source": "instruments", "duration_ms": 1000,
            "updates": 1, "nodes": []});
        crate::perf::keep_ui_updates(
            Ok(Store::new(self.store.root())),
            "UDID-1",
            Platform::Ios,
            "xctrace",
            (t0, t0 + 1000),
            raw,
            &mut result,
        );
        result["record"].as_str().expect("kept").to_owned()
    }

    fn call(&self, method: &str, p: Value) -> Result<Value, String> {
        call_in(&self.store, method, &p, &Xctrace::default())
    }
}

/// Frames of 16 and 30 ms; 22 ms of the second in its own work; a 260 ms main-thread stall.
fn busy(rig: &Rig, t0: i64) -> String {
    rig.trace(
        t0,
        &[
            (0, 7, "B|7|Choreographer#doFrame 1"),
            (2, 7, "B|7|inflate"),
            (13, 7, "E|7"),
            (16, 7, "E|7"),
            (20, 7, "B|7|Choreographer#doFrame 2"),
            (22, 7, "B|7|Recomposer:recompose"),
            (30, 7, "E|7"),
            (50, 7, "E|7"),
            (100, 7, "B|7|Binder:transact"),
            (360, 7, "E|7"),
        ],
    )
}

#[test]
fn one_call_finds_the_slowest_function_of_a_stored_trace() {
    let r = rig("top");
    let id = busy(&r, 1_000);
    let a = r.call("perf_record_query", json!({"id": id})).expect("top");
    assert_eq!((a["query"].as_str(), a["source"].as_str(), a["unit"].as_str()), (Some("top"), Some("perfetto"), Some("nanos")));
    let slowest = &a["functions"][0];
    assert_eq!((slowest["function"].as_str(), slowest["self_ms"].as_f64()), (Some("Binder:transact"), Some(260.0)));
    assert_eq!(a["id"], json!(id));
    // `limit` bounds the list, and says what it left out.
    let one = r.call("perf_record_query", json!({"id": id, "limit": 1})).expect("limit");
    assert_eq!((one["functions"].as_array().map(Vec::len), one["omitted"].as_u64()), (Some(1), Some(4)));
}

#[test]
fn the_other_queries_answer_from_the_same_record() {
    let r = rig("queries");
    let id = busy(&r, 1_000);
    let tree = r.call("perf_record_query", json!({"id": id, "query": "tree", "depth": 2})).expect("tree");
    assert_eq!(tree["roots"][0]["function"], json!("Binder:transact"));
    assert_eq!(tree["roots"].as_array().map(Vec::len), Some(3));
    let hangs = r.call("perf_record_query", json!({"id": id, "query": "hangs"})).expect("hangs");
    assert_eq!((hangs["hangs"][0]["label"].as_str(), hangs["hangs"][0]["duration_ms"].as_f64()), (Some("Binder:transact"), Some(260.0)));
    assert_eq!(hangs["hangs"][0]["stack"], json!(["Binder:transact"]));
    // A threshold above the stall finds none and says why.
    let none = r.call("perf_record_query", json!({"id": id, "query": "hangs", "hang_ms": 500})).expect("none");
    assert_eq!(none["hangs"], json!([]));
    assert!(none["unavailable"].as_str().is_some_and(|s| s.contains("main-thread")), "{none}");
    let w = r.call("perf_record_query", json!({"id": id, "query": "window", "from_ms": 90, "to_ms": 400})).expect("window");
    assert_eq!((w["samples"].as_u64(), w["hangs"].as_u64(), w["top"][0]["function"].as_str()), (Some(1), Some(1), Some("Binder:transact")));
    let frames = r.call("perf_record_query", json!({"id": id, "query": "frames"})).expect("frames");
    assert_eq!((frames["frames"].as_u64(), frames["late"].as_u64()), (Some(2), Some(1)));
    assert_eq!(frames["worst"][0]["cause"], json!("Recomposer:recompose"));
    assert!(frames["frame_timeline"]["unavailable"].as_str().is_some(), "{frames}");
    assert_eq!(frames["gc"]["collections"], json!(0));
    // 120 Hz makes the 16 ms first frame late as well.
    let fast = r.call("perf_record_query", json!({"id": id, "query": "frames", "refresh_hz": 120})).expect("120 Hz");
    assert_eq!(fast["late"], json!(2));
}

#[test]
fn a_comparison_names_what_changed_between_two_records() {
    let r = rig("compare");
    let before = r.trace(1_000, &[(0, 7, "B|7|work"), (10, 7, "B|7|decode"), (20, 7, "E|7"), (100, 7, "E|7")]);
    let after = r.trace(2_000, &[(0, 7, "B|7|work"), (10, 7, "B|7|decode"), (90, 7, "E|7"), (100, 7, "E|7")]);
    let c = r.call("perf_record_compare", json!({"id": before, "other": after})).expect("compare");
    assert_eq!((c["id"].as_str(), c["other"].as_str()), (Some(before.as_str()), Some(after.as_str())));
    let first = &c["changes"][0];
    // decode: 10 of 100 ms before, 80 of 100 after.
    assert_eq!(first["function"], json!("decode"));
    assert_eq!((first["a_pct"].as_f64(), first["b_pct"].as_f64(), first["delta_pct"].as_f64()), (Some(10.0), Some(80.0), Some(70.0)));
    assert_eq!((first["a_ms"].as_f64(), first["b_ms"].as_f64()), (Some(10.0), Some(80.0)));
    let work = &c["changes"][1];
    assert_eq!((work["function"].as_str(), work["delta_pct"].as_f64()), (Some("work"), Some(-70.0)));
    // A record against itself is an error to name, and two equal records differ in nothing.
    assert!(r.call("perf_record_compare", json!({"id": before, "other": before})).expect_err("same").contains("same record"));
    let twin = r.trace(3_000, &[(0, 7, "B|7|work"), (10, 7, "B|7|decode"), (20, 7, "E|7"), (100, 7, "E|7")]);
    assert_eq!(r.call("perf_record_compare", json!({"id": before, "other": twin})).expect("twin")["changes"], json!([]));
}

#[test]
fn a_record_is_named_by_id_and_never_by_a_path() {
    let r = rig("ids");
    let id = busy(&r, 1_000);
    for bad in ["nope", "../../etc/passwd", "/etc/passwd", ""] {
        let e = r.call("perf_record_query", json!({"id": bad})).expect_err(bad);
        assert!(e.contains("no performance record") || e.contains("`id`"), "{bad}: {e}");
    }
    // A `path` is not a parameter: the record's own artifact answers.
    let a = r.call("perf_record_query", json!({"id": id, "path": "/etc/passwd"})).expect("ignored");
    assert_eq!(a["id"], json!(id));
    assert!(r.call("perf_record_compare", json!({"id": id, "other": "../x"})).is_err());
}

#[test]
fn bad_arguments_and_foreign_records_are_refused_with_a_reason() {
    let r = rig("refuse");
    let id = busy(&r, 1_000);
    let e = |p: Value| r.call("perf_record_query", p).expect_err("refused");
    assert!(e(json!({"id": id, "query": "flame"})).contains("top, tree, hangs, window or frames"));
    assert!(e(json!({"id": id, "limit": 0})).contains("`limit`"));
    assert!(e(json!({"id": id, "from_ms": 5, "to_ms": 5})).contains("before"));
    assert!(e(json!({"id": id, "from_ms": -1})).contains("0 or more"));
    assert!(e(json!({"id": id, "query": "frames", "refresh_hz": 0})).contains("refresh_hz"));
    let heap = r.keep("hprof", Platform::Android, 5_000, "h.hprof", |p| std::fs::write(p, b"JAVA PROFILE").expect("write"));
    assert!(e(json!({"id": heap})).contains("not a trace"));
    let junk = r.keep("trace", Platform::Android, 6_000, "j.perfetto-trace", |p| std::fs::write(p, b"not a trace at all").expect("write"));
    assert!(e(json!({"id": junk})).contains("isn't a Perfetto trace"));
    let ios = r.keep("trace", Platform::Ios, 7_000, "i.perfetto-trace", |p| {
        std::fs::write(p, trace(&[(MS, 7, "B|7|x"), (2 * MS, 7, "E|7")])).expect("write")
    });
    assert!(e(json!({"id": ios, "query": "frames"})).contains("Android"));
    let ag = r.keep_window(8_000, Some("graph.ag-trace"), |p| std::fs::write(p, b"ag").expect("write"));
    assert!(e(json!({"id": ag})).contains("AttributeGraph"));
    let none = r.keep_window(9_000, None, |_| {});
    assert!(e(json!({"id": none})).contains("keep_trace"));
}

#[test]
fn a_trace_over_the_cap_is_refused_before_it_is_read() {
    let r = rig("cap");
    let big = r.keep("trace", Platform::Android, 1_000, "big.perfetto-trace", |p| {
        std::fs::File::create(p).and_then(|f| f.set_len(MAX_TRACE_BYTES + 1)).expect("sparse file")
    });
    let e = r.call("perf_record_query", json!({"id": big})).expect_err("too big");
    assert!(e.contains("256 MiB") && e.contains("perf_record_open"), "{e}");
}

#[cfg(unix)]
mod instruments {
    use sim_android::testing::write_script;

    use super::*;

    const PROFILE: &str = include_str!("../../../sim-trace/testdata/xctrace-time-profile-synthetic.xml");
    const UPDATES: &str = include_str!("../../../sim-trace/testdata/xctrace-swiftui-updates-xcode27.2.xml");

    /// A stand-in `xctrace export` that serves the fixtures by the table the xpath names.
    fn fake(r: &Rig, with_profile: bool) -> Xctrace {
        let dir = r._dir.join("fake");
        std::fs::create_dir_all(&dir).expect("dir");
        std::fs::write(dir.join("profile.xml"), PROFILE).expect("fixture");
        std::fs::write(dir.join("updates.xml"), UPDATES).expect("fixture");
        let profile = if with_profile { "cp \"$here/profile.xml\" \"$out\"" } else { "echo no table >&2; exit 2" };
        let script = format!(
            r#"here="{here}"
out=""; schema=""; prev=""
for a in "$@"; do
  case "$prev" in --output) out="$a" ;; --xpath) schema="$a" ;; esac
  prev="$a"
done
case "$schema" in
  *time-profile*|*potential-hangs*) {profile} ;;
  *swiftui-updates*) cp "$here/updates.xml" "$out" ;;
  *) echo "no such table" >&2; exit 2 ;;
esac
"#,
            here = dir.display()
        );
        write_script(&dir.join("xctrace"), &script);
        Xctrace { program: dir.join("xctrace").display().to_string(), prefix: Vec::new() }
    }

    fn bundle(r: &Rig, t0: i64) -> String {
        r.keep_window(t0, Some("swiftui.trace"), |p| std::fs::create_dir_all(p).expect("bundle"))
    }

    #[test]
    fn an_instruments_recording_answers_top_and_hangs_through_xctrace_export() {
        let r = rig("xctrace");
        let id = bundle(&r, 1_000);
        let tool = fake(&r, true);
        let top = call_in(&r.store, "perf_record_query", &json!({"id": id}), &tool).expect("top");
        assert_eq!((top["source"].as_str(), top["basis"].as_str()), (Some("xctrace"), Some("time profile")));
        assert_eq!(
            (top["functions"][0]["function"].as_str(), top["functions"][0]["self_ms"].as_f64()),
            (Some("-[Parser parse]"), Some(3.0))
        );
        let hangs = call_in(&r.store, "perf_record_query", &json!({"id": id, "query": "hangs"}), &tool).expect("hangs");
        assert_eq!((hangs["hangs"][0]["duration_ms"].as_f64(), hangs["hangs"][0]["stack_from"].as_str()), (Some(400.0), Some("samples")));
        let frames = call_in(&r.store, "perf_record_query", &json!({"id": id, "query": "frames"}), &tool).expect_err("android only");
        assert!(frames.contains("Android"), "{frames}");
    }

    #[test]
    fn without_a_time_profile_the_swiftui_view_bodies_are_the_functions() {
        let r = rig("swiftui");
        let id = bundle(&r, 1_000);
        let tool = fake(&r, false);
        let top = call_in(&r.store, "perf_record_query", &json!({"id": id, "limit": 3}), &tool).expect("top");
        assert_eq!(top["basis"], json!("swiftui view bodies"));
        assert_eq!(top["functions"].as_array().map(Vec::len), Some(3));
        let hangs = call_in(&r.store, "perf_record_query", &json!({"id": id, "query": "hangs"}), &tool).expect("hangs");
        assert!(hangs["unavailable"].as_str().is_some_and(|s| s.contains("potential-hangs")), "{hangs}");
    }

    #[test]
    fn a_host_without_xctrace_says_how_an_instruments_recording_is_read() {
        let r = rig("noxctrace");
        let id = bundle(&r, 1_000);
        let tool = Xctrace { program: "/nonexistent/xctrace".into(), prefix: Vec::new() };
        let e = call_in(&r.store, "perf_record_query", &json!({"id": id}), &tool).expect_err("no tool");
        assert!(e.contains("xctrace export") && e.contains("Mac"), "{e}");
    }

    #[test]
    fn an_export_over_the_cap_is_refused_before_it_is_read() {
        let r = rig("bigexport");
        let id = bundle(&r, 1_000);
        let m = record(&r.store, &id).expect("record");
        let bundle = trace_path(&r.store, &m).expect("bundle");
        assert!(bundle.is_dir(), "the bundle the window kept: {}", bundle.display());
        let e = fake(&r, true).export_bounded(&bundle, "time-profile", 10).expect_err("over 10 bytes");
        assert!(e.contains("over the 0 MiB"), "{e}");
        // The export's file is gone.
        let xml = std::fs::read_dir(bundle.parent().expect("dir"))
            .expect("ls")
            .filter_map(Result::ok)
            .any(|e| e.file_name().to_string_lossy().ends_with(".xml"));
        assert!(!xml, "no export left beside the bundle");
    }

    #[test]
    fn a_query_refuses_an_export_over_the_cap_instead_of_reading_it_as_empty() {
        let r = rig("capquery");
        let id = bundle(&r, 1_000);
        let tool = fake(&r, true);
        let e = call_capped(&r.store, "perf_record_query", &json!({"id": id}), &tool, 10).expect_err("over the cap");
        assert!(Xctrace::is_over_cap(&e) && e.contains("time-profile"), "{e}");
        // A cap the export fits answers as before.
        call_capped(&r.store, "perf_record_query", &json!({"id": id}), &tool, MAX_TRACE_BYTES).expect("under the cap");
    }

    #[test]
    fn two_instruments_recordings_compare_by_function() {
        let r = rig("xcompare");
        let (a, b) = (bundle(&r, 1_000), bundle(&r, 2_000));
        let c = call_in(&r.store, "perf_record_compare", &json!({"id": a, "other": b}), &fake(&r, true)).expect("compare");
        assert_eq!(c["changes"], json!([]), "the same recording differs in nothing");
        assert_eq!(c["a"]["source"], json!("xctrace"));
    }
}
