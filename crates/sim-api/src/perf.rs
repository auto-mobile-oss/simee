//! `perf_*`: the performance store (`sim_core::perf`, #664) as methods: series by device, metric
//! and time range, the records that overlap them, and the retention. The store is
//! `$SIMEE_PERF_DIR` or `~/.simee/perf`. A device is named by its id in the store (a UDID or an
//! AVD name), not resolved against the running devices: history outlives a device.
//!
//! Times are Unix milliseconds everywhere: `from`, `to`, each point's `t`, a record's `t0`, `t1`.

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use sim_core::perf::record::{Filter, Manifest, Records};
use sim_core::perf::store::{Store, Window};
use sim_core::perf::tier::{self, Retention};
use sim_core::perf::{unit, valid_metric};
use sim_core::platform::Platform;

use crate::params::{err, need_str, str_param, strings};

pub const METHODS: &[&str] =
    &["perf_series", "perf_metrics", "perf_records", "perf_record", "perf_record_open", "perf_record_delete", "perf_retention"];

/// Points a series has when no `step_s` is given.
const DEFAULT_POINTS: i64 = 600;

/// The window a series covers when neither `from` nor `last_s` is given, in seconds.
const DEFAULT_LAST_S: i64 = 900;

pub fn is_method(method: &str) -> bool {
    METHODS.contains(&method)
}

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

/// The host's store: `$SIMEE_PERF_DIR`, else `~/.simee/perf`.
pub(crate) fn host_store() -> Result<Store, String> {
    Store::default_root(|k| std::env::var(k).ok())
        .map(Store::new)
        .ok_or_else(|| "no performance store: set SIMEE_PERF_DIR or HOME to an absolute path".to_owned())
}

/// Runs `method` on the host's store.
pub fn call(method: &str, p: &Value) -> Result<Value, String> {
    call_in(&host_store()?, method, p, now_ms(), &mut open_with_host)
}

/// The artifact's name in a `ui_updates` record's directory.
pub(crate) const UI_UPDATES_FILE: &str = "ui_updates.json";

/// Keeps one `ui_updates` window (`result`, in the shared shape of docs/api.md's `ui_updates`) as a
/// record of kind `ui_updates` in `store`, for every platform's source: `device` is its id in the
/// store, `app` is the result's `app`, `[t0, t1]` the window in Unix ms and `tool` what measured it
/// (`simee` for its own agents, `xctrace`). The result itself is the artifact (`ui_updates.json`,
/// with `record` its own id), and the manifest's `summary` holds its totals.
///
/// Sets `result["record"]` to the record's id. The measurement answers whatever the store does:
/// when there is no store, or it refuses the record (`records_gb`), `record` is null and a line of
/// `limits` says why.
pub(crate) fn keep_ui_updates(
    store: Result<Store, String>,
    device: &str,
    platform: Platform,
    tool: &str,
    (t0, t1): (i64, i64),
    result: &mut Value,
) {
    let kept = store.and_then(|store| {
        let id = Records::new_id("ui_updates", t0);
        result["record"] = json!(id);
        let bytes = serde_json::to_vec_pretty(result).map_err(err)?;
        let top: Vec<Value> = result["nodes"]
            .as_array()
            .map(|nodes| nodes.iter().take(3).map(|n| json!({"name": n["name"], "updates": n["updates"]})).collect())
            .unwrap_or_default();
        let manifest = Manifest {
            id,
            kind: "ui_updates".into(),
            device: device.to_owned(),
            platform,
            app: result["app"].as_str().map(str::to_owned),
            t0,
            t1: t1.max(t0),
            tool: tool.to_owned(),
            tool_version: Some(env!("CARGO_PKG_VERSION").to_owned()),
            format: "json".into(),
            bytes: 0,
            path: UI_UPDATES_FILE.into(),
            open_with: None,
            summary: json!({
                "framework": result["framework"], "source": result["source"], "duration_ms": result["duration_ms"],
                "updates": result["updates"], "skips": result["skips"], "frames": result["frames"], "exact": result["exact"],
                "top": top,
            }),
        };
        store.commit_artifact(manifest, &bytes).map(|m| m.id).map_err(err)
    });
    match kept {
        Ok(id) => result["record"] = json!(id),
        Err(why) => {
            result["record"] = Value::Null;
            let line = json!(format!("record: this window wasn't kept in the performance store: {why}"));
            match result["limits"].as_array_mut() {
                Some(limits) => limits.push(line),
                None => result["limits"] = json!([line]),
            }
        }
    }
}

fn opt_i64(p: &Value, key: &str) -> Result<Option<i64>, String> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)).map(Some).ok_or(format!("`{key}` is a number")),
    }
}

/// A manifest with its directory and artifact path, as the methods return it.
fn record_json(store: &Store, m: &Manifest) -> Value {
    let mut v = serde_json::to_value(m).unwrap_or(Value::Null);
    if let (Ok(dir), Ok(artifact)) = (store.records().dir(&m.device, &m.id), store.records().artifact(m)) {
        v["dir"] = json!(dir);
        v["artifact"] = json!(artifact);
    }
    v
}

fn need_record(store: &Store, p: &Value) -> Result<Manifest, String> {
    let id = need_str(p, "id")?;
    store.records().get(id).map_err(err)?.ok_or_else(|| format!("no performance record `{id}` (perf_records lists them)"))
}

/// The commands that open `artifact` (a record's, `open_with` naming the tool) on the host `os`,
/// and a note for the caller when the tool can't take the file itself.
pub(crate) fn open_commands(open_with: Option<&str>, artifact: &Path, os: &str) -> (Vec<Vec<String>>, Option<&'static str>) {
    let path = artifact.display().to_string();
    let dir = artifact.parent().map_or(path.clone(), |d| d.display().to_string());
    let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    const PERFETTO: &str = "https://ui.perfetto.dev";
    const PERFETTO_NOTE: &str = "the Perfetto UI can't be handed a local file: drop the revealed trace onto it";
    match (os, open_with) {
        ("macos", Some("perfetto")) => (vec![s(&["open", PERFETTO]), s(&["open", "-R", &path])], Some(PERFETTO_NOTE)),
        ("macos", Some("instruments")) => (vec![s(&["open", "-a", "Instruments", &path])], None),
        ("macos", Some("xcode")) => (vec![s(&["open", "-a", "Xcode", &path])], None),
        ("macos", Some("android-studio")) => (vec![s(&["open", "-a", "Android Studio", &path])], None),
        ("macos", _) => (vec![s(&["open", &path])], None),
        ("windows", Some("perfetto")) => (vec![s(&["cmd", "/c", "start", "", PERFETTO]), s(&["explorer", &dir])], Some(PERFETTO_NOTE)),
        ("windows", _) => (vec![s(&["cmd", "/c", "start", "", &path])], None),
        (_, Some("perfetto")) => (vec![s(&["xdg-open", PERFETTO]), s(&["xdg-open", &dir])], Some(PERFETTO_NOTE)),
        _ => (vec![s(&["xdg-open", &path])], None),
    }
}

fn open_with_host(command: &[String]) -> Result<(), String> {
    let (program, args) = command.split_first().ok_or("nothing to run")?;
    let status = std::process::Command::new(program)
        .args(args)
        .stdin(std::process::Stdio::null())
        .status()
        .map_err(|e| format!("couldn't run {program}: {e}"))?;
    if status.success() { Ok(()) } else { Err(format!("`{}` exited with {status}", command.join(" "))) }
}

/// Runs `method` on `store` at `now` (Unix ms); `run` runs a command that opens a record.
pub(crate) fn call_in(
    store: &Store,
    method: &str,
    p: &Value,
    now: i64,
    run: &mut dyn FnMut(&[String]) -> Result<(), String>,
) -> Result<Value, String> {
    match method {
        "perf_series" => {
            let device = need_str(p, "device")?;
            let metrics = strings(p, "metrics");
            if metrics.is_empty() {
                return Err("missing `metrics`: the metric names to read (perf_metrics lists a device's)".into());
            }
            if let Some(bad) = metrics.iter().find(|m| !valid_metric(m)) {
                return Err(format!("`{bad}` isn't a metric name"));
            }
            let to = opt_i64(p, "to")?.unwrap_or(now);
            let from = match (opt_i64(p, "from")?, opt_i64(p, "last_s")?) {
                (Some(f), _) => f,
                (None, last) => to - last.unwrap_or(DEFAULT_LAST_S).max(1) * 1000,
            };
            if from > to {
                return Err(format!("`from` ({from}) is after `to` ({to})"));
            }
            let step_ms = match opt_i64(p, "step_s")? {
                Some(s) if s < 1 => return Err("`step_s` is 1 or more".into()),
                Some(s) => s * 1000,
                None => tier::default_step_ms(to - from, DEFAULT_POINTS),
            };
            let mut series = Vec::new();
            for m in &metrics {
                let s = store.query(device, m, Window { from, to, step_ms }, now, &[]).map_err(err)?;
                // One shape for every tier: a raw sample is a point of count 1.
                let points: Vec<Value> = s.points.iter().map(|a| json!(a)).collect();
                series.push(json!({"metric": m, "unit": unit(m), "tier": s.tier, "step_ms": s.step_ms, "raw": s.raw, "points": points}));
            }
            let filter = Filter { device: Some(device), from: Some(from), to: Some(to), ..Filter::default() };
            let records: Vec<Value> = store.records().list(&filter).map_err(err)?.iter().map(|m| record_json(store, m)).collect();
            Ok(json!({"device": device, "from": from, "to": to, "series": series, "records": records}))
        }
        "perf_metrics" => {
            let devices = match str_param(p, "device") {
                Some(d) => vec![d.to_owned()],
                None => store.devices().map_err(err)?,
            };
            let all = store.records().all().map_err(err)?;
            let mut out = Vec::new();
            for d in devices {
                let metrics: Vec<Value> = store
                    .metrics(&d)
                    .map_err(err)?
                    .into_iter()
                    .map(|(m, tiers)| json!({"metric": m, "unit": unit(&m), "tiers": tiers}))
                    .collect();
                let records = all.iter().filter(|r| r.device == d).count();
                out.push(json!({"device": d, "metrics": metrics, "records": records}));
            }
            Ok(json!({"root": store.root(), "devices": out, "retention": store.retention()}))
        }
        "perf_records" => {
            let filter = Filter {
                device: str_param(p, "device"),
                kind: str_param(p, "kind"),
                app: str_param(p, "app"),
                from: opt_i64(p, "from")?,
                to: opt_i64(p, "to")?,
            };
            let records: Vec<Value> = store.records().list(&filter).map_err(err)?.iter().map(|m| record_json(store, m)).collect();
            Ok(json!({"records": records}))
        }
        "perf_record" => Ok(record_json(store, &need_record(store, p)?)),
        "perf_record_open" => {
            let m = need_record(store, p)?;
            let artifact = store.records().artifact(&m).map_err(err)?;
            if !artifact.exists() {
                return Err(format!("record {}'s artifact {} is gone", m.id, artifact.display()));
            }
            let (commands, note) = open_commands(m.open_with.as_deref(), &artifact, std::env::consts::OS);
            for c in &commands {
                run(c)?;
            }
            Ok(json!({"id": m.id, "artifact": artifact, "open_with": m.open_with, "commands": commands, "note": note}))
        }
        "perf_record_delete" => {
            let id = need_str(p, "id")?;
            match store.records().delete(id).map_err(err)? {
                Some(m) => Ok(json!({"deleted": m.id, "bytes": m.bytes})),
                None => Err(format!("no performance record `{id}` (perf_records lists them)")),
            }
        }
        "perf_retention" => {
            let old = store.retention();
            let int = |key: &str, was: u32| -> Result<u32, String> {
                opt_i64(p, key)?.map_or(Ok(was), |v| u32::try_from(v).map_err(|_| format!("`{key}` is 1 or more")))
            };
            let new = Retention {
                raw_h: int("raw_h", old.raw_h)?,
                mid_d: int("mid_d", old.mid_d)?,
                long_d: int("long_d", old.long_d)?,
                records_gb: p.get("records_gb").and_then(Value::as_f64).unwrap_or(old.records_gb),
            };
            if new == old {
                return Ok(json!({"root": store.root(), "retention": old, "changed": false}));
            }
            store.set_retention(&new).map_err(err)?;
            let pruned = store.prune(now).map_err(err)?;
            Ok(json!({"root": store.root(), "retention": new, "changed": true, "pruned": pruned}))
        }
        _ => Err(format!("unknown method `{method}`")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sim_core::perf::record::Manifest;
    use sim_core::platform::Platform;

    /// On the hour (2025-11-24 16:00 UTC).
    const T0: i64 = 1_764_000_000_000;

    struct Temp(Store);

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(self.0.root());
        }
    }

    /// A store whose clock reads two hours after `T0`, after every sample the tests push.
    fn store(name: &str) -> Temp {
        let dir = std::env::temp_dir().join(format!("simee-api-perf-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        Temp(Store::with_clock(dir, std::sync::Arc::new(|| T0 + 2 * 3_600_000)))
    }

    #[test]
    fn reading_history_never_unparks_a_device() {
        for m in METHODS {
            assert_eq!(sim_core::park::before(m), sim_core::park::Before::Nothing, "{m}: add it to park::NEVER");
        }
    }

    fn record(s: &Store, t0: i64, t1: i64, open_with: Option<&str>) -> Manifest {
        let id = sim_core::perf::record::Records::new_id("trace", t0);
        let dir = s.records().dir("pixel", &id).expect("dir");
        std::fs::create_dir_all(&dir).expect("mkdir");
        std::fs::write(dir.join("t.perfetto-trace"), b"trace").expect("artifact");
        s.records()
            .commit(Manifest {
                id,
                kind: "trace".into(),
                device: "pixel".into(),
                platform: Platform::Android,
                app: Some("com.example".into()),
                t0,
                t1,
                tool: "perfetto".into(),
                tool_version: None,
                format: "perfetto-trace".into(),
                bytes: 0,
                path: "t.perfetto-trace".into(),
                open_with: open_with.map(Into::into),
                summary: json!({}),
            })
            .expect("commit")
    }

    fn call(s: &Store, method: &str, p: Value, now: i64) -> Result<Value, String> {
        call_in(s, method, &p, now, &mut |_| Ok(()))
    }

    #[test]
    fn series_come_with_the_records_that_overlap_them() {
        let t = store("series");
        let s = &t.0;
        let mut w = s.writer("pixel").expect("writer");
        for i in 0..3700 {
            w.push("cpu.pct", T0 + i * 1000, (i % 10) as f64).expect("push");
            w.push("frames.fps", T0 + i * 1000, 60.0).expect("push");
        }
        w.flush().expect("flush");
        drop(w);
        let inside = record(s, T0 + 60_000, T0 + 70_000, Some("perfetto"));
        let _outside = record(s, T0 + 7_200_000, T0 + 7_300_000, None);
        let now = T0 + 3_700_000;
        let v = call(
            s,
            "perf_series",
            json!({"device": "pixel", "metrics": ["cpu.pct", "frames.fps"], "from": T0, "to": T0 + 119_999, "step_s": 1}),
            now,
        )
        .expect("series");
        let cpu = &v["series"][0];
        assert_eq!((cpu["tier"].as_str(), cpu["raw"].as_bool(), cpu["unit"].as_str()), (Some("raw"), Some(true), Some("% of a core")));
        assert_eq!(cpu["points"].as_array().map(Vec::len), Some(120));
        assert_eq!(cpu["points"][3], json!({"t": T0 + 3000, "min": 3.0, "max": 3.0, "mean": 3.0, "p95": 3.0, "count": 1}));
        assert_eq!(v["records"].as_array().map(|r| r.iter().map(|m| m["id"].clone()).collect::<Vec<_>>()), Some(vec![json!(inside.id)]));
        assert!(v["records"][0]["artifact"].as_str().is_some_and(|a| a.ends_with("t.perfetto-trace")));
        // The last hour at the default step (6 s): raw samples rolled up.
        let v = call(s, "perf_series", json!({"device": "pixel", "metrics": ["cpu.pct"], "last_s": 3600}), now).expect("last hour");
        assert_eq!((v["series"][0]["tier"].as_str(), v["series"][0]["step_ms"].as_i64()), (Some("raw"), Some(6000)));
        assert_eq!(v["series"][0]["points"][1]["count"], 6);
        // A 1 min step: the closed hour's 60 rollups, and the open hour's 100 s rolled up from raw.
        let v = call(s, "perf_series", json!({"device": "pixel", "metrics": ["cpu.pct"], "from": T0, "to": now, "step_s": 60}), now)
            .expect("1m");
        assert_eq!((v["series"][0]["tier"].as_str(), v["series"][0]["points"].as_array().map(Vec::len)), (Some("long"), Some(62)));
        for (p, want) in [
            (json!({"device": "pixel"}), "missing `metrics`"),
            (json!({"metrics": ["cpu.pct"]}), "missing"),
            (json!({"device": "pixel", "metrics": ["CPU"]}), "isn't a metric name"),
            (json!({"device": "pixel", "metrics": ["cpu.pct"], "from": 10, "to": 5}), "is after"),
            (json!({"device": "pixel", "metrics": ["cpu.pct"], "step_s": 0}), "1 or more"),
            (json!({"device": "../x", "metrics": ["cpu.pct"]}), "isn't a device id"),
        ] {
            let e = call(s, "perf_series", p.clone(), now).expect_err("refused");
            assert!(e.contains(want), "{p}: {e}");
        }
        let m = call(s, "perf_metrics", json!({}), now).expect("metrics");
        assert_eq!(m["devices"][0]["device"], "pixel");
        assert_eq!(m["devices"][0]["records"], 2);
        let tiers: Vec<&str> =
            m["devices"][0]["metrics"][0]["tiers"].as_array().expect("tiers").iter().filter_map(|t| t["tier"].as_str()).collect();
        assert_eq!(tiers, ["raw", "mid", "long"]);
        assert_eq!(m["retention"]["raw_h"], 24);
    }

    #[test]
    fn records_are_listed_opened_and_deleted() {
        let t = store("records");
        let s = &t.0;
        let a = record(s, 1_000, 2_000, Some("perfetto"));
        let b = record(s, 5_000, 6_000, None);
        let all = call(s, "perf_records", json!({}), 0).expect("all");
        assert_eq!(all["records"].as_array().map(Vec::len), Some(2));
        let later = call(s, "perf_records", json!({"device": "pixel", "from": 3_000}), 0).expect("later");
        assert_eq!(later["records"][0]["id"], json!(b.id));
        assert_eq!(call(s, "perf_records", json!({"kind": "hang"}), 0).expect("hang")["records"], json!([]));
        assert_eq!(call(s, "perf_record", json!({"id": a.id}), 0).expect("one")["summary"], json!({}));
        let mut ran = Vec::new();
        let opened = call_in(s, "perf_record_open", &json!({"id": a.id}), 0, &mut |c| {
            ran.push(c.to_vec());
            Ok(())
        })
        .expect("open");
        assert_eq!(opened["commands"].as_array().map(Vec::len), Some(ran.len()));
        assert!(ran.iter().flatten().any(|arg| arg.contains("ui.perfetto.dev")), "{ran:?}");
        let failed = call_in(s, "perf_record_open", &json!({"id": b.id}), 0, &mut |_| Err("no opener".into()));
        assert_eq!(failed, Err("no opener".into()));
        let gone = call(s, "perf_record_delete", json!({"id": a.id}), 0).expect("delete");
        assert_eq!(gone["deleted"], json!(a.id));
        for m in ["perf_record", "perf_record_open", "perf_record_delete"] {
            let e = call(s, m, json!({"id": a.id}), 0).expect_err(m);
            assert!(e.contains("no performance record"), "{m}: {e}");
        }
    }

    #[test]
    fn retention_reads_sets_and_prunes() {
        let t = store("retention");
        let s = &t.0;
        let v = call(s, "perf_retention", json!({}), 0).expect("read");
        assert_eq!((v["changed"].as_bool(), v["retention"]["long_d"].as_u64()), (Some(false), Some(90)));
        let old = record(s, 0, 10, None);
        let day = 86_400_000;
        let v = call(s, "perf_retention", json!({"long_d": 2, "records_gb": 1.5}), 3 * day).expect("set");
        assert_eq!(
            (v["changed"].as_bool(), v["retention"]["long_d"].as_u64(), v["retention"]["records_gb"].as_f64()),
            (Some(true), Some(2), Some(1.5))
        );
        assert_eq!(v["pruned"]["records"], 1, "{v}");
        assert!(s.records().get(&old.id).expect("get").is_none());
        assert_eq!(s.retention().long_d, 2);
        assert!(call(s, "perf_retention", json!({"raw_h": 0}), 0).is_err());
        assert!(call(s, "perf_retention", json!({"raw_h": -1}), 0).is_err());
    }

    #[test]
    fn each_tool_opens_its_record() {
        let path = Path::new("/r/pixel/x/t.trace");
        let (c, note) = open_commands(Some("instruments"), path, "macos");
        assert_eq!((c, note), (vec![vec!["open".to_owned(), "-a".into(), "Instruments".into(), "/r/pixel/x/t.trace".into()]], None));
        let (c, note) = open_commands(Some("perfetto"), path, "linux");
        assert_eq!(c[1], ["xdg-open", "/r/pixel/x"]);
        assert!(note.is_some());
        assert_eq!(open_commands(None, path, "linux").0, [["xdg-open", "/r/pixel/x/t.trace"]]);
        assert_eq!(open_commands(None, path, "windows").0[0][0], "cmd");
    }
}
