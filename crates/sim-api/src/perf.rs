//! `perf_*`: the performance store (`sim_core::perf`, #664) as methods: series by device, metric
//! and time range, the records that overlap them, and the retention. The store is
//! `$SIMEE_PERF_DIR`, else `$SIMEE_STATE_DIR/perf`, else `~/.simee/perf` (`%LOCALAPPDATA%\simee\perf` on
//! Windows; [`Store::default_root`]). A device is named by its id in the store (a UDID or an
//! AVD name). A `device` given as a name, serial or UDID is resolved to that id first when it
//! resolves ([`resolve_device`]); one that doesn't stays literal: history outlives a device.
//!
//! Times are Unix milliseconds everywhere: `from`, `to`, each point's `t`, a record's `t0`, `t1`.
//!
//! `perf_check`, `perf_baseline` and `perf_baselines` (#670) hold a window to a budget
//! (`sim_core::perf::budget`) and to saved baselines (`sim_core::perf::baseline`); a check that
//! fails is kept as a `budget_breach` record over its window.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use sim_core::form_factor::FormFactor;
use sim_core::perf::baseline::{self, Baseline, MetricBaseline};
use sim_core::perf::budget::{self, Against, Document, FailOn, Series};
use sim_core::perf::record::{self, Filter, Manifest, Records};
use sim_core::perf::stats;
use sim_core::perf::store::{Store, Window};
use sim_core::perf::tier::{self, Retention};
use sim_core::perf::{unit, valid_metric};
use sim_core::platform::Platform;

use crate::params::{err, need_str, str_param, strings};

pub const METHODS: &[&str] = &[
    "perf_series",
    "perf_watch",
    "perf_metrics",
    "perf_records",
    "perf_record",
    "perf_record_open",
    "perf_record_delete",
    "perf_record_query",
    "perf_record_compare",
    "perf_retention",
    "perf_check",
    "perf_baseline",
    "perf_baselines",
    // The memory tools' kept dumps and reports, records of the same store (#686).
    "mem_artifacts",
    "mem_artifact",
    "mem_artifact_delete",
];

/// Points a series has when no `step_s` is given.
const DEFAULT_POINTS: i64 = 600;

/// The window a series covers when neither `from` nor `last_s` is given, in seconds.
const DEFAULT_LAST_S: i64 = 900;

/// At most this many points a metric for a check or a baseline: a day of raw samples, so every
/// window raw retention keeps is read sample by sample (exact statistics).
const CHECK_POINTS: i64 = 86_400;

pub fn is_method(method: &str) -> bool {
    METHODS.contains(&method)
}

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

/// The host's store: the folder [`use_perf_dir`] gave this process, else the default root
/// ([`Store::default_root`]: `$SIMEE_PERF_DIR`, `$SIMEE_STATE_DIR/perf`, then the host's home).
pub(crate) fn host_store() -> Result<Store, String> {
    PERF_DIR.get().cloned().or_else(|| Store::default_root(|k| std::env::var(k).ok())).map(Store::new).ok_or_else(Store::no_default_root)
}

static PERF_DIR: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();

/// Makes `dir` this process's performance store (and so where its recordings are), ahead of
/// `$SIMEE_PERF_DIR` and the home directory, as [`crate::use_state_dir`] does for the state
/// directory: for tests, sim-api's and a front end's, which must neither read nor write the
/// user's store, nor need a `HOME` to run (#1580). The first call wins; a later one naming another
/// directory is an error naming the one in use.
pub fn use_perf_dir(dir: std::path::PathBuf) -> Result<(), std::path::PathBuf> {
    match PERF_DIR.set(dir) {
        Ok(()) => Ok(()),
        Err(dir) => match PERF_DIR.get() {
            Some(set) if *set == dir => Ok(()),
            Some(set) => Err(set.clone()),
            None => Err(dir),
        },
    }
}

/// The perf store as the frame passes' sink (`crate::frames::install_series_sink`): the samples of
/// each device go to its one writer, opened on the first. A sample the store refuses (out of
/// order, a clock stepped back) is dropped: the next pass tries the next second.
pub struct StoreSink {
    store: Store,
    writers: std::sync::Mutex<std::collections::HashMap<String, sim_core::perf::store::Writer>>,
}

impl StoreSink {
    pub fn new(store: Store) -> StoreSink {
        StoreSink { store, writers: Default::default() }
    }

    /// A sink over the host's store.
    pub fn host() -> Result<StoreSink, String> {
        host_store().map(StoreSink::new)
    }
}

impl StoreSink {
    fn push_all<'a>(&self, device: &str, unix_ms: u64, samples: impl Iterator<Item = (&'a str, f64)>) {
        let mut writers = self.writers.lock().unwrap_or_else(|e| e.into_inner());
        if !writers.contains_key(device) {
            let Ok(w) = self.store.writer(device) else { return };
            writers.insert(device.to_owned(), w);
        }
        if let Some(w) = writers.get_mut(device) {
            for (metric, v) in samples {
                let _ = w.push(metric, unix_ms as i64, v);
            }
        }
    }
}

impl sim_trace::frames::SeriesSink for StoreSink {
    fn append(&self, device: &str, unix_ms: u64, samples: &[(&'static str, f64)]) {
        self.push_all(device, unix_ms, samples.iter().map(|(m, v)| (*m, *v)));
    }

    fn append_named(&self, device: &str, unix_ms: u64, samples: &[(String, f64)]) {
        self.push_all(device, unix_ms, samples.iter().map(|(m, v)| (m.as_str(), *v)));
    }
}

/// The environment variable that turns the sampler on: the seconds between passes (`1` to
/// [`MAX_SAMPLE_S`], 10); `on` or `true` means [`DEFAULT_SAMPLE_S`]. Unset, empty, `0`, `off` or
/// `false` leave it off.
pub const SAMPLE_ENV: &str = "SIMEE_PERF_SAMPLE";

/// The interval `on` stands for: one pass a second, as the sampler first ran (#1233).
pub const DEFAULT_SAMPLE_S: u64 = 1;

/// The longest interval taken: a frame source answers over at most [`sim_trace::frames::MAX_WINDOW_S`],
/// so a pass further apart than that would leave gaps. A longer ask is this.
pub const MAX_SAMPLE_S: u64 = sim_trace::frames::MAX_WINDOW_S as u64;

/// The sampler's interval for `value` ([`SAMPLE_ENV`]'s), or `None` when it is off. An
/// unreadable value is an `Err` saying so, and leaves the sampler off.
pub(crate) fn sample_interval(value: Option<&str>) -> Result<Option<std::time::Duration>, String> {
    let v = value.map_or("", str::trim);
    match v.to_ascii_lowercase().as_str() {
        "" | "0" | "off" | "false" => Ok(None),
        "on" | "true" => Ok(Some(std::time::Duration::from_secs(DEFAULT_SAMPLE_S))),
        n => match n.parse::<u64>() {
            Ok(s) => Ok(Some(std::time::Duration::from_secs(s.min(MAX_SAMPLE_S)))),
            Err(_) => Err(format!("{SAMPLE_ENV}={v:?} is not a number of seconds, `on` or `off`; the performance sampler stays off")),
        },
    }
}

/// When `SIMEE_PERF_SAMPLE` asks (it is off otherwise: every pass lists the devices, opens a
/// console connection to each running emulator and wakes an iOS device's monitor, which a farm
/// that doesn't read the history shouldn't pay for, #1248), installs the host's store as the
/// series sink and runs a pass every interval on a thread of its own (#664, #855): each booted
/// device's frames over that interval, with the host's load over CPUs as `host.load_per_cpu`,
/// which `perf_check` reads to tell a window recorded under load. Only `simee serve` starts it.
/// No store (no `HOME`, no `SIMEE_PERF_DIR`) or a sink installed already is not an error: nothing
/// is recorded.
pub fn start_sampler() {
    let value = std::env::var(SAMPLE_ENV).ok();
    match sample_interval(value.as_deref()) {
        Ok(Some(every)) => {
            if value.as_deref().and_then(|v| v.trim().parse::<u64>().ok()).is_some_and(|n| n > MAX_SAMPLE_S) {
                sim_core::serve_log::warn(
                    "sim_api",
                    &format!(
                        "simee: {SAMPLE_ENV} is above {MAX_SAMPLE_S} s, the most a frame source reads back; sampling every {MAX_SAMPLE_S} s"
                    ),
                );
            }
            start_sampler_every(every)
        }
        Ok(None) => {}
        Err(e) => sim_core::serve_log::warn("sim_api", &format!("simee: {e}")),
    }
}

fn start_sampler_every(every: std::time::Duration) {
    let Ok(sink) = StoreSink::host() else { return };
    let sink = std::sync::Arc::new(sink);
    if !crate::frames::install_series_sink(sink.clone()) {
        return;
    }
    let _ = std::thread::Builder::new().name("simee-perf-sampler".into()).spawn(move || {
        let mut session = crate::methods::Session::default();
        let mut apps = crate::app_series::Sampler::default();
        loop {
            std::thread::sleep(every);
            let at = now_ms().max(0) as u64;
            crate::frames::record_series(&mut session, at, every.as_secs_f64());
            apps.record(&mut session, at, None, &*sink);
        }
    });
}

/// Runs `method` on the host's store.
pub fn call(method: &str, p: &Value) -> Result<Value, String> {
    let store = host_store()?;
    if method == "perf_watch" {
        return crate::perf_watch::call(&store, p);
    }
    call_with_load(&store, method, p, now_ms(), &mut open_with_host, &host_load)
}

/// `p` with its `device` replaced by what `resolve` makes of it (a name, UDID, AVD name or adb
/// serial to the id the store files it under). The store keys records by id, so a name never
/// matches them as given. History outlives devices: a `device` that doesn't resolve stays as
/// given and filters on that literal value.
pub(crate) fn resolve_device(p: &Value, resolve: &mut dyn FnMut(&str) -> Option<String>) -> Value {
    let mut p = p.clone();
    if let Some(d) = str_param(&p, "device")
        && let Some(id) = resolve(d)
    {
        p["device"] = json!(id);
    }
    p
}

/// The host's 1-minute load over its CPUs, now: what a check and a baseline record of the host.
fn host_load() -> Option<f64> {
    let s = sim_host::sample();
    s.load.map(|l| l.one / s.cpus.max(1) as f64)
}

/// `max_host_load`: the load over CPUs above which the host is loaded (default [`budget::LOADED_HOST`]).
fn max_host_load(p: &Value) -> Result<f64, String> {
    match opt_f64(p, "max_host_load")? {
        None => Ok(budget::LOADED_HOST),
        Some(m) if m.is_finite() && m > 0.0 => Ok(m),
        Some(m) => Err(format!("`max_host_load` is runnable tasks a CPU above 0, not {m}")),
    }
}

/// The host's load over `span` and where it came from: the peak of the `host.load_per_cpu` series a
/// sampler recorded beside the device's metrics (`"window"`), else the load now (`"now"`, which
/// fits a window checked right after it).
pub(crate) fn window_host_load(
    store: &Store,
    device: &str,
    span: (i64, i64),
    now: i64,
    load: &dyn Fn() -> Option<f64>,
) -> Result<(Option<f64>, &'static str), String> {
    let series = read_series(store, device, &[budget::HOST_LOAD_METRIC.to_owned()], span, now)?;
    let peak = series.get(budget::HOST_LOAD_METRIC).and_then(|(points, _)| budget::peak_load(points));
    Ok(match peak {
        Some(p) => (Some(p), "window"),
        None => (load(), "now"),
    })
}

fn opt_bool(p: &Value, key: &str) -> Result<bool, String> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(false),
        Some(v) => v.as_bool().ok_or(format!("`{key}` is true or false")),
    }
}

/// The artifact's name in a `ui_updates` record's directory.
pub(crate) const UI_UPDATES_FILE: &str = "ui_updates.json";

/// `keep_trace`: whether a `ui_updates` window keeps the raw trace it was read from with its record.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn keep_trace(p: &Value) -> Result<bool, String> {
    match p.get("keep_trace") {
        None | Some(Value::Null) => Ok(false),
        Some(v) => v.as_bool().ok_or_else(|| "keep_trace must be true or false".to_owned()),
    }
}

/// The raw trace a `ui_updates` window was read from (an `.ag-trace` file or an Instruments
/// `.trace` bundle), held until [`keep_ui_updates`] moves it into the window's record. Dropping it
/// removes `cleanup` (the trace itself, or the scratch directory it was recorded in) with whatever
/// wasn't moved.
#[derive(Debug)]
pub(crate) struct RawTrace {
    path: PathBuf,
    cleanup: PathBuf,
}

impl RawTrace {
    /// `path` is the trace; `cleanup` is removed (a file or a directory) when this drops.
    pub(crate) fn new(path: PathBuf, cleanup: PathBuf) -> RawTrace {
        RawTrace { path, cleanup }
    }

    /// The trace's file name in its record: `ui_updates.` and the trace's own extension.
    fn record_name(&self) -> String {
        let ext = self.path.extension().and_then(|e| e.to_str()).filter(|e| record::valid_path(e)).unwrap_or("trace");
        format!("ui_updates.{ext}")
    }
}

impl Drop for RawTrace {
    fn drop(&mut self) {
        if std::fs::remove_dir_all(&self.cleanup).is_err() {
            let _ = std::fs::remove_file(&self.cleanup);
        }
    }
}

/// Moves `from` (a file or a directory) to `to`: a rename, or a copy and a removal when the two
/// are on different volumes. A copy that fails leaves nothing at `to`.
fn move_path(from: &Path, to: &Path) -> std::io::Result<()> {
    fn copy(from: &Path, to: &Path) -> std::io::Result<()> {
        if std::fs::metadata(from)?.is_dir() {
            std::fs::create_dir(to)?;
            for entry in std::fs::read_dir(from)? {
                let entry = entry?;
                copy(&entry.path(), &to.join(entry.file_name()))?;
            }
            Ok(())
        } else {
            std::fs::copy(from, to).map(drop)
        }
    }
    if std::fs::rename(from, to).is_ok() {
        return Ok(());
    }
    match copy(from, to) {
        Ok(()) => {
            if std::fs::remove_dir_all(from).is_err() {
                let _ = std::fs::remove_file(from);
            }
            Ok(())
        }
        Err(e) => {
            if std::fs::remove_dir_all(to).is_err() {
                let _ = std::fs::remove_file(to);
            }
            Err(e)
        }
    }
}

/// Keeps one `ui_updates` window (`result`, in the shared shape of docs/api.md's `ui_updates`) as a
/// record of kind `ui_updates` in `store`, for every platform's source: `device` is its id in the
/// store, `app` is the result's `app`, `[t0, t1]` the window in Unix ms and `tool` what measured it
/// (`simee` for its own agents, `xctrace`). The result itself is the artifact (`ui_updates.json`,
/// with `record` its own id), and the manifest's `summary` holds its totals.
///
/// With `raw` (the call's `keep_trace`), the trace the window was read from is moved into the
/// record's directory as `ui_updates.<ext>`: the manifest's `summary.trace_file` names it and
/// `result["trace_file"]` is its path (null, with a line of `limits`, when it couldn't be moved).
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
    raw: Option<RawTrace>,
    result: &mut Value,
) {
    let mut limits: Vec<String> = Vec::new();
    if raw.is_some() {
        result["trace_file"] = Value::Null;
    }
    let kept = store.and_then(|store| {
        let id = Records::new_id("ui_updates", t0);
        result["record"] = json!(id);
        let mut trace_file = None;
        if let Some(raw) = &raw {
            let name = raw.record_name();
            let moved = store.records().create_dir(device, &id).and_then(|dir| {
                let to = dir.join(&name);
                move_path(&raw.path, &to).map(|()| to)
            });
            match moved {
                Ok(to) => {
                    result["trace_file"] = json!(to.to_string_lossy());
                    trace_file = Some(name);
                }
                Err(e) => limits.push(format!("trace_file: the trace wasn't kept with the record: {e}")),
            }
        }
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
                "top": top, "trace_file": trace_file,
            }),
        };
        let m = store.commit_artifact(manifest, &bytes).map_err(err)?;
        crate::record::auto_attach(store.root(), &m);
        Ok(m.id)
    });
    match kept {
        Ok(id) => result["record"] = json!(id),
        Err(why) => {
            result["record"] = Value::Null;
            if raw.is_some() {
                result["trace_file"] = Value::Null;
            }
            limits.push(format!("record: this window wasn't kept in the performance store: {why}"));
        }
    }
    for line in limits {
        match result["limits"].as_array_mut() {
            Some(all) => all.push(json!(line)),
            None => result["limits"] = json!([line]),
        }
    }
}

pub(crate) fn opt_i64(p: &Value, key: &str) -> Result<Option<i64>, String> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)).map(Some).ok_or(format!("`{key}` is a number")),
    }
}

pub(crate) fn opt_f64(p: &Value, key: &str) -> Result<Option<f64>, String> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v.as_f64().map(Some).ok_or(format!("`{key}` is a number")),
    }
}

/// `[from, to]`: `to` (default `now`), and `from`, or `last_s` (default 900) seconds before `to`.
fn window(p: &Value, now: i64) -> Result<(i64, i64), String> {
    let to = opt_i64(p, "to")?.unwrap_or(now);
    let from = match (opt_i64(p, "from")?, opt_i64(p, "last_s")?) {
        (Some(f), _) => f,
        (None, last) => to - last.unwrap_or(DEFAULT_LAST_S).max(1) * 1000,
    };
    if from > to {
        return Err(format!("`from` ({from}) is after `to` ({to})"));
    }
    Ok((from, to))
}

/// Each of `metrics`' points over `[from, to]`, sample by sample while raw retention keeps them.
fn read_series(store: &Store, device: &str, metrics: &[String], (from, to): (i64, i64), now: i64) -> Result<Series, String> {
    let step_ms = tier::default_step_ms(to - from, CHECK_POINTS);
    let mut out = Series::new();
    for m in metrics {
        let s = store.query(device, m, Window { from, to, step_ms }, now, &[]).map_err(err)?;
        out.insert(m.clone(), (s.points, s.raw));
    }
    Ok(out)
}

/// The device's platform: `platform`, else iOS for a simulator UDID and Android for an AVD name.
fn platform(p: &Value, device: &str) -> Result<Platform, String> {
    match str_param(p, "platform") {
        Some(s) => Platform::parse(s).ok_or_else(|| format!("`{s}` isn't a platform (ios, android)")),
        None if sim_core::device::is_udid(device) => Ok(Platform::Ios),
        None => Ok(Platform::Android),
    }
}

/// `budget`: a document (an object, or a list of rules), a `.toml` or `.json` file's path, or a
/// document's text.
fn budget_doc(v: &Value) -> Result<Document, String> {
    match v {
        Value::String(s) => {
            let lower = s.trim().to_ascii_lowercase();
            if !s.contains('\n') && (lower.ends_with(".toml") || lower.ends_with(".json")) {
                let text = std::fs::read_to_string(s.trim()).map_err(|e| format!("can't read the budget {s}: {e}"))?;
                Document::parse(&text).map_err(|e| format!("{s}: {e}"))
            } else {
                Document::parse(s)
            }
        }
        other => Document::from_value(other),
    }
}

/// `perf_check`'s `min_samples` (default [`budget::MIN_SAMPLES`]) and `allow_inexact`.
pub(crate) fn check_options(p: &Value) -> Result<(u64, bool), String> {
    let min_samples = match opt_i64(p, "min_samples")? {
        None => budget::MIN_SAMPLES,
        Some(n) => u64::try_from(n).ok().filter(|n| *n >= 1).ok_or("`min_samples` is 1 or more")?,
    };
    Ok((min_samples, opt_bool(p, "allow_inexact")?))
}

/// `perf_baseline`'s `ttl_d` (default [`baseline::DEFAULT_TTL_D`]) and `weight` (in (0, 1]).
pub(crate) fn baseline_options(p: &Value) -> Result<(u32, Option<f64>), String> {
    if p.get("weight").is_some_and(|w| !w.is_null()) && p.get("replace").and_then(Value::as_bool) == Some(true) {
        return Err("`weight` folds a window in and `replace` starts over: pass one".into());
    }
    let ttl_d = match opt_i64(p, "ttl_d")? {
        None => baseline::DEFAULT_TTL_D,
        Some(d) => u32::try_from(d).ok().filter(|d| *d >= 1).ok_or("`ttl_d` is 1 or more")?,
    };
    match opt_f64(p, "weight")? {
        Some(w) if !(w > 0.0 && w <= 1.0) => Err(format!("`weight` is in (0, 1], not {w}")),
        w => Ok((ttl_d, w)),
    }
}

/// A baseline as `perf_baselines` lists it: everything but each metric's statistics.
fn baseline_summary(b: &Baseline, now: i64) -> Value {
    json!({"name": b.name, "device": b.device, "app": b.app, "from": b.from, "to": b.to, "created": b.created,
        "updated": b.updated, "expires": b.expires, "expired": b.expired(now), "runs": b.runs,
        "metrics": b.metrics.keys().collect::<Vec<_>>()})
}

/// Keeps a failed check as a `budget_breach` record over its window: the report as `check.json`.
fn record_breach(
    store: &Store,
    device: &str,
    platform: Platform,
    app: Option<&str>,
    (t0, t1): (i64, i64),
    report: &Value,
) -> Result<Manifest, String> {
    let id = Records::new_id("budget_breach", t0);
    let dir = store.records().create_dir(device, &id).map_err(err)?;
    let body = serde_json::to_vec_pretty(report).map_err(err)?;
    let breached: Vec<&Value> = report["results"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|o| matches!(o["verdict"].as_str(), Some("fail" | "warn")))
        .map(|o| &o["rule"])
        .collect();
    let manifest = Manifest {
        id,
        kind: "budget_breach".into(),
        device: device.to_owned(),
        platform,
        app: app.map(str::to_owned),
        t0,
        t1,
        tool: "simee perf_check".into(),
        tool_version: Some(env!("CARGO_PKG_VERSION").into()),
        format: "json".into(),
        bytes: 0,
        path: "check.json".into(),
        open_with: None,
        summary: json!({"verdict": report["verdict"], "fail_on": report["fail_on"], "breached": breached,
            "baseline": report["baseline"]["name"], "counts": report["counts"]}),
    };
    // Private like the rest of the store (0600).
    let written = sim_core::perf::private_file().write(true).create_new(true).open(dir.join("check.json")).and_then(|mut f| {
        use std::io::Write as _;
        f.write_all(&body)
    });
    let committed = written.map_err(err).and_then(|()| store.commit_record(manifest).map_err(err));
    if let Ok(m) = &committed {
        crate::record::auto_attach(store.root(), m);
    }
    if committed.is_err() {
        // Nothing was committed, so the store doesn't list this directory: it goes.
        let _ = std::fs::remove_dir_all(&dir);
    }
    committed
}

/// A manifest with its directory and artifact path, as the methods return it.
pub(crate) fn record_json(store: &Store, m: &Manifest) -> Value {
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
#[cfg(test)]
pub(crate) fn call_in(
    store: &Store,
    method: &str,
    p: &Value,
    now: i64,
    run: &mut dyn FnMut(&[String]) -> Result<(), String>,
) -> Result<Value, String> {
    call_with_load(store, method, p, now, run, &|| None)
}

/// `call_in`, with `load` reading the host's 1-minute load over its CPUs (checks and baselines
/// record it).
pub(crate) fn call_with_load(
    store: &Store,
    method: &str,
    p: &Value,
    now: i64,
    run: &mut dyn FnMut(&[String]) -> Result<(), String>,
    load: &dyn Fn() -> Option<f64>,
) -> Result<Value, String> {
    match method {
        "perf_series" => {
            let device = need_str(p, "device")?;
            let app = str_param(p, "app");
            let metrics = strings(p, "metrics");
            if metrics.is_empty() {
                return Err("missing `metrics`: the metric names to read (perf_metrics lists a device's)".into());
            }
            if let Some(bad) = metrics.iter().find(|m| !valid_metric(m)) {
                return Err(format!("`{bad}` isn't a metric name"));
            }
            let (from, to) = window(p, now)?;
            let step_ms = match opt_i64(p, "step_s")? {
                Some(s) if s < 1 => return Err("`step_s` is 1 or more".into()),
                Some(s) => s * 1000,
                None => tier::default_step_ms(to - from, DEFAULT_POINTS),
            };
            let mut series = Vec::new();
            for m in &metrics {
                // An app's series is stored under its own name (`sim_core::app_usage::metric`).
                let stored = app.map_or_else(|| m.to_string(), |a| sim_core::app_usage::metric(a, m));
                let s = store.query(device, &stored, Window { from, to, step_ms }, now, &[]).map_err(err)?;
                // One shape for every tier: a raw sample is a point of count 1.
                let points: Vec<Value> = s.points.iter().map(|a| json!(a)).collect();
                series.push(json!({"metric": m, "unit": unit(m), "tier": s.tier, "step_ms": s.step_ms, "raw": s.raw, "points": points}));
            }
            let filter = Filter { device: Some(device), from: Some(from), to: Some(to), ..Filter::default() };
            let records: Vec<Value> = store.records().list(&filter).map_err(err)?.iter().map(|m| record_json(store, m)).collect();
            let mut answer = json!({"device": device, "from": from, "to": to, "series": series, "records": records});
            if let Some(a) = app {
                answer["app"] = json!(a);
            }
            Ok(answer)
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
        m if crate::mem_artifacts::METHODS.contains(&m) => crate::mem_artifacts::call_in(store, m, p),
        m if crate::perf_query::METHODS.contains(&m) => crate::perf_query::call_in(store, m, p, &crate::xctrace::Xctrace::default()),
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
        "perf_check" => {
            let device = need_str(p, "device")?;
            let app = str_param(p, "app");
            let platform = platform(p, device)?;
            let form_factor = match str_param(p, "form_factor") {
                Some(f) => Some(FormFactor::parse(f).ok_or_else(|| format!("`{f}` isn't a form factor"))?),
                None => None,
            };
            let fail_on = match str_param(p, "fail_on") {
                Some(f) => FailOn::parse(f).ok_or_else(|| format!("`fail_on` is error, warning or never, not `{f}`"))?,
                None => FailOn::default(),
            };
            let span = window(p, now)?;
            let saved = match str_param(p, "baseline") {
                Some(name) => Some(store.baselines().load(device, name).map_err(err)?.ok_or_else(|| {
                    format!("`{device}` has no baseline `{name}` (perf_baselines lists them; perf_baseline records one)")
                })?),
                None => None,
            };
            let (min_samples, allow_inexact) = check_options(p)?;
            let rules = match (p.get("budget").filter(|b| !b.is_null()), &saved) {
                (Some(_), _) if p.get("tolerance").is_some_and(|t| !t.is_null()) => {
                    return Err("`tolerance` is for a check against a baseline alone: with a `budget`, write the factor in its rules \
                                (`frames.fps p50 >= 0.9x baseline`)"
                        .into());
                }
                (Some(b), _) => budget_doc(b)?.rules_for(app, form_factor)?,
                (None, Some(b)) => {
                    let tolerance = opt_f64(p, "tolerance")?.unwrap_or(budget::DEFAULT_TOLERANCE);
                    if !(0.0..1.0).contains(&tolerance) {
                        return Err(format!("`tolerance` is a fraction in [0, 1), not {tolerance}"));
                    }
                    let rules = budget::regression_rules(b, tolerance);
                    if rules.is_empty() {
                        return Err(format!(
                            "baseline `{}` has no metric a regression check knows the better direction of: pass a `budget`",
                            b.name
                        ));
                    }
                    rules
                }
                (None, None) => {
                    return Err("missing `budget` or `baseline`: the rules to check, or a saved baseline to compare with".into());
                }
            };
            let mut metrics: Vec<String> = rules.iter().map(|r| r.metric.clone()).collect();
            metrics.sort();
            metrics.dedup();
            let series = read_series(store, device, &budget::with_companions(metrics), span, now)?;
            let max_load = max_host_load(p)?;
            let (host_load, load_source) = window_host_load(store, device, span, now, load)?;
            let at =
                Against { baseline: saved.as_ref(), platform, now, app, min_samples, allow_inexact, host_load, max_host_load: max_load };
            let report = budget::check(&rules, &series, at, fail_on);
            let mut v = serde_json::to_value(&report).map_err(err)?;
            v["device"] = json!(device);
            v["app"] = json!(app);
            v["platform"] = json!(platform);
            v["form_factor"] = json!(form_factor.map(FormFactor::as_str));
            v["from"] = json!(span.0);
            v["to"] = json!(span.1);
            v["baseline"] = saved.as_ref().map_or(Value::Null, |b| baseline_summary(b, now));
            v["host_load"] = json!(host_load);
            v["host_loaded"] = json!(budget::loaded(host_load, max_load));
            v["host_load_source"] = json!(load_source);
            v["max_host_load"] = json!(max_load);
            let mut notes = Vec::new();
            if budget::loaded(host_load, max_load) {
                notes.push(format!(
                    "the host was loaded ({:.2} runnable tasks a CPU, over `max_host_load` {max_load}): baseline rules weren't judged, and an absolute breach may be the host's",
                    host_load.unwrap_or(0.0)
                ));
            }
            if let Some(b) = saved.as_ref() {
                if let (None, Some(theirs)) = (app, b.app.as_deref()) {
                    notes.push(format!(
                        "baseline `{}` was recorded for app {theirs}, and the check names no `app`: whether it is the same app wasn't checked",
                        b.name
                    ));
                }
                if b.metrics.values().any(|m| m.exact.is_none()) {
                    notes.push(format!(
                        "baseline `{}` was recorded before baselines kept whether they were read from raw samples: its statistics are \
                         compared as if read the same way as this window; fold in a run with `weight` (or `replace: true`) to record it",
                        b.name
                    ));
                }
            }
            if let Some(b) = saved.as_ref().filter(|b| b.runs < 3) {
                notes.push(format!(
                    "baseline `{}` has {} run{}: its noise is what one window shows, not how runs differ; fold in 3 or more with perf_baseline's `weight`",
                    b.name,
                    b.runs,
                    if b.runs == 1 { "" } else { "s" }
                ));
            }
            v["notes"] = json!(notes);
            v["record"] = Value::Null;
            if report.verdict == budget::Verdict::Fail {
                match record_breach(store, device, platform, app, span, &v) {
                    Ok(m) => v["record"] = record_json(store, &m),
                    Err(e) => v["record_error"] = json!(format!("the breach wasn't recorded: {e}")),
                }
            }
            Ok(v)
        }
        "perf_baseline" => {
            let device = need_str(p, "device")?;
            let name = need_str(p, "name")?;
            if !baseline::valid_name(name) {
                return Err(format!("`{name}` isn't a baseline name: 1 to 64 letters, digits, `.`, `_` and `-`"));
            }
            let app = str_param(p, "app");
            let span = window(p, now)?;
            let (ttl_d, weight) = baseline_options(p)?;
            let mut metrics = strings(p, "metrics");
            if let Some(bad) = metrics.iter().find(|m| !valid_metric(m)) {
                return Err(format!("`{bad}` isn't a metric name"));
            }
            if metrics.is_empty() {
                metrics = store.metrics(device).map_err(err)?.into_keys().collect();
            }
            let series = read_series(store, device, &budget::with_companions(metrics.clone()), span, now)?;
            let replace = opt_bool(p, "replace")?;
            let mut run = Baseline::new(name, device, app, span, now, ttl_d);
            let max_load = max_host_load(p)?;
            run.host_load = window_host_load(store, device, span, now, load)?.0;
            for (m, (_, raw)) in series.iter().filter(|(m, _)| *m != budget::STILL_METRIC) {
                let (points, _) = budget::judged(&series, m);
                if let Some(mb) = MetricBaseline::of(&stats::Window::new(&points, *raw), budget::metric_unit(m)) {
                    run.metrics.insert(m.clone(), mb);
                }
            }
            if run.metrics.is_empty() {
                return Err(format!(
                    "no samples of {} on `{device}` between {} and {}: nothing to make a baseline of (perf_metrics lists what was recorded)",
                    if metrics.is_empty() { "any metric".to_owned() } else { metrics.join(", ") },
                    span.0,
                    span.1
                ));
            }
            let old = store.baselines().load(device, name).map_err(err)?;
            let (saved, merged) = match (&old, weight) {
                (Some(o), Some(w)) if !o.expired(now) => (o.merge(run, w), true),
                // One window would replace what the runs so far learned of their noise.
                (Some(o), None) if !o.expired(now) && !replace => {
                    return Err(format!(
                        "`{device}` already has baseline `{name}` ({} run{}): pass `weight` to fold this window in, or `replace: true` to start over",
                        o.runs,
                        if o.runs == 1 { "" } else { "s" }
                    ));
                }
                _ => (run, false),
            };
            store.baselines().save(&saved).map_err(err)?;
            let mut notes = Vec::new();
            if budget::loaded(saved.host_load, max_load) {
                notes.push(format!(
                    "{} recorded on a loaded host ({:.2} runnable tasks a CPU): checks won't judge regressions against `{name}` \
                     until it is recorded again on a quiet host with `replace: true`",
                    if merged { "a run folded in was" } else { "it was" },
                    saved.host_load.unwrap_or(0.0)
                ));
            }
            let mut v = serde_json::to_value(&saved).map_err(err)?;
            v["notes"] = json!(notes);
            v["expired"] = json!(false);
            v["merged"] = json!(merged);
            v["replaced"] = json!(old.is_some() && !merged);
            Ok(v)
        }
        "perf_baselines" => {
            let device = str_param(p, "device");
            match (device, str_param(p, "name")) {
                (Some(d), Some(name)) => {
                    let b = store.baselines().load(d, name).map_err(err)?.ok_or_else(|| format!("`{d}` has no baseline `{name}`"))?;
                    let mut v = serde_json::to_value(&b).map_err(err)?;
                    v["expired"] = json!(b.expired(now));
                    Ok(v)
                }
                (None, Some(_)) => Err("`name` needs `device`: a baseline belongs to one device".into()),
                (d, None) => {
                    let all = store.baselines().list(d).map_err(err)?;
                    Ok(json!({"baselines": all.iter().map(|b| baseline_summary(b, now)).collect::<Vec<_>>()}))
                }
            }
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

    struct Temp(Store, #[allow(dead_code)] sim_core::scratch::Scratch);

    /// A store whose clock reads two hours after `T0`, after every sample the tests push.
    fn store(name: &str) -> Temp {
        let dir = sim_core::scratch::Scratch::new(&format!("simee-api-perf-{name}"));
        Temp(Store::with_clock(&dir, std::sync::Arc::new(|| T0 + 2 * 3_600_000)), dir)
    }

    #[test]
    fn the_sampler_is_off_unless_asked_and_says_when_it_cannot_read_the_ask() {
        let secs = |v: Option<&str>| sample_interval(v).expect("readable").map(|d| d.as_secs());
        for off in [None, Some(""), Some("0"), Some("off"), Some("False"), Some("  ")] {
            assert_eq!(secs(off), None, "{off:?}");
        }
        assert_eq!(secs(Some("on")), Some(1));
        assert_eq!(secs(Some("TRUE")), Some(1));
        assert_eq!(secs(Some("10")), Some(10));
        assert_eq!(secs(Some(" 5 ")), Some(5));
        // A frame source reads at most 10 s back: a longer interval would leave gaps, so it is capped.
        assert_eq!(MAX_SAMPLE_S, 10);
        assert_eq!(secs(Some("60")), Some(MAX_SAMPLE_S));
        assert_eq!(secs(Some("999999")), Some(MAX_SAMPLE_S));
        let err = sample_interval(Some("fast")).expect_err("not a number");
        assert!(err.contains("SIMEE_PERF_SAMPLE") && err.contains("stays off"), "{err}");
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
    fn perf_series_with_an_app_reads_that_apps_series() {
        let t = store("appseries");
        let s = &t.0;
        let mut w = s.writer("pixel").expect("writer");
        for i in 0..10 {
            w.push("cpu.pct", T0 + i * 1000, 1.0).expect("push");
            w.push(&sim_core::app_usage::metric("Com.Example.App", "cpu.pct"), T0 + i * 1000, 40.0 + i as f64).expect("push");
        }
        w.flush().expect("flush");
        drop(w);
        let p = |app: Option<&str>| {
            let mut p = json!({"device": "pixel", "metrics": ["cpu.pct"], "from": T0, "to": T0 + 9_999, "step_s": 1});
            if let Some(a) = app {
                p["app"] = json!(a);
            }
            call(s, "perf_series", p, T0 + 10_000).expect("series")
        };
        let device = p(None);
        assert_eq!((device["series"][0]["points"][3]["mean"].as_f64(), device["app"].is_null()), (Some(1.0), true));
        let app = p(Some("Com.Example.App"));
        assert_eq!(app["series"][0]["metric"], "cpu.pct", "the answer names the metric asked for");
        assert_eq!((app["app"].as_str(), app["series"][0]["points"][3]["mean"].as_f64()), (Some("Com.Example.App"), Some(43.0)));
        assert_eq!(p(Some("com.other"))["series"][0]["points"].as_array().map(Vec::len), Some(0));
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
    fn a_device_name_finds_the_records_filed_under_its_id() {
        let t = store("names");
        let s = &t.0;
        record(s, 1_000, 2_000, None);
        // A fake resolver: the store's key is `pixel`; "Pixel 9" is its name, "emulator-5554" its serial.
        let fake = |q: &str| matches!(q, "Pixel 9" | "emulator-5554" | "pixel").then(|| "pixel".to_owned());
        let listed = |device: &str, method: &str| {
            let p = resolve_device(&json!({"device": device}), &mut |q| fake(q));
            let v = call(s, method, p, 0).expect(method);
            (v["records"].as_array().map(Vec::len), v["devices"].as_array().map(Vec::len))
        };
        for d in ["Pixel 9", "emulator-5554", "pixel"] {
            assert_eq!(listed(d, "perf_records").0, Some(1), "{d}");
            assert_eq!(listed(d, "perf_metrics").1, Some(1), "{d}");
        }
        // A device that doesn't resolve filters on the literal value, and a missing `device` stays missing.
        assert_eq!(listed("gone-device", "perf_records").0, Some(0));
        assert_eq!(resolve_device(&json!({"device": "gone-device"}), &mut |q| fake(q)), json!({"device": "gone-device"}));
        assert_eq!(resolve_device(&json!({"kind": "hang"}), &mut |_| panic!("no device")), json!({"kind": "hang"}));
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

    /// A minute of 1 Hz frame samples from `t0`: a smooth app (60 fps, 12 ms p95), or with the toggle
    /// that adds main-thread work on (about 43 fps, 30 ms, a long frame every 6 s).
    fn push_minute(w: &mut sim_core::perf::store::Writer, t0: i64, toggle: bool) {
        for i in 0..60 {
            let t = t0 + i * 1000;
            let wobble = (i % 7) as f64 / 6.0;
            w.push("frames.fps", t, if toggle { 40.0 + 6.0 * wobble } else { 59.0 + wobble }).expect("push");
            w.push("frames.interval_p95_ms", t, if toggle { 28.0 + 4.0 * wobble } else { 11.0 + 2.0 * wobble }).expect("push");
            w.push("frames.long", t, if toggle && i % 6 == 0 { 1.0 } else { 0.0 }).expect("push");
        }
    }

    /// A store holding `pixel`'s smooth minute at `T0` and its toggled minute at `T0 + 120 s`.
    fn toggled(name: &str) -> Temp {
        let t = store(name);
        let mut w = t.0.writer("pixel").expect("writer");
        push_minute(&mut w, T0, false);
        push_minute(&mut w, T0 + 120_000, true);
        w.flush().expect("flush");
        drop(w);
        t
    }

    const NOW: i64 = T0 + 3_600_000;
    const OFF: (i64, i64) = (T0, T0 + 59_999);
    const ON: (i64, i64) = (T0 + 120_000, T0 + 179_999);

    const BUDGET: &str = "rules = [\"frames.fps p50 >= 55 error\", \"frames.long per_min <= 3 warning\", \"frames.interval_p95_ms <= 18\"]";

    #[test]
    fn a_check_passes_the_smooth_window_and_records_the_failing_one() {
        let t = toggled("check");
        let s = &t.0;
        let off = call(s, "perf_check", json!({"device": "pixel", "budget": BUDGET, "from": OFF.0, "to": OFF.1}), NOW).expect("off");
        assert_eq!((off["verdict"].as_str(), off["passed"].as_bool()), (Some("pass"), Some(true)), "{off:#}");
        assert_eq!(off["counts"]["pass"], 3);
        assert_eq!((off["platform"].as_str(), off["record"].is_null()), (Some("android"), true));
        assert_eq!(off["results"][0]["samples"], 60);
        assert_eq!(off["results"][0]["exact"], true, "a minute is read sample by sample");

        let on = call(s, "perf_check", json!({"device": "pixel", "budget": BUDGET, "from": ON.0, "to": ON.1}), NOW).expect("on");
        assert_eq!((on["verdict"].as_str(), on["passed"].as_bool()), (Some("fail"), Some(false)), "{on:#}");
        let verdicts: Vec<&str> = on["results"].as_array().expect("results").iter().filter_map(|o| o["verdict"].as_str()).collect();
        assert_eq!(verdicts, ["fail", "warn", "fail"]);
        assert_eq!(on["results"][1]["value"], 10.0, "10 long frames in the minute");
        // The failure is a budget_breach record over the window, with the report beside it.
        let id = on["record"]["id"].as_str().expect("a breach record");
        let m = s.records().get(id).expect("get").expect("listed");
        assert_eq!((m.kind.as_str(), m.t0, m.t1, m.format.as_str()), ("budget_breach", ON.0, ON.1, "json"));
        assert_eq!(
            m.summary["breached"],
            json!(["frames.fps p50 >= 55 error", "frames.long per_min <= 3 warning", "frames.interval_p95_ms <= 18"])
        );
        let kept: Value = serde_json::from_slice(&std::fs::read(s.records().artifact(&m).expect("path")).expect("read")).expect("json");
        assert_eq!(kept["verdict"], "fail");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(s.records().artifact(&m).expect("path")).expect("meta").permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "the report is private like the rest of the store");
        }
        // perf_series over the window leads to it: the chart links the breach.
        let series =
            call(s, "perf_series", json!({"device": "pixel", "metrics": ["frames.fps"], "from": ON.0, "to": ON.1}), NOW).expect("series");
        assert_eq!(series["records"][0]["id"], json!(id));
        let off_series =
            call(s, "perf_series", json!({"device": "pixel", "metrics": ["frames.fps"], "from": OFF.0, "to": OFF.1}), NOW).expect("series");
        assert_eq!(off_series["records"], json!([]));

        // fail_on: never reports and passes; warning fails on the warning alone.
        let warn_only = json!({"device": "pixel", "budget": ["frames.long per_min <= 3 warning"], "from": ON.0, "to": ON.1});
        assert_eq!(call(s, "perf_check", warn_only.clone(), NOW).expect("error")["verdict"], "pass");
        let mut p = warn_only.clone();
        p["fail_on"] = json!("warning");
        assert_eq!(call(s, "perf_check", p, NOW).expect("warning")["verdict"], "fail");
        let mut p = json!({"device": "pixel", "budget": BUDGET, "from": ON.0, "to": ON.1, "fail_on": "never"});
        let never = call(s, "perf_check", p.take(), NOW).expect("never");
        assert_eq!((never["verdict"].as_str(), never["counts"]["fail"].as_u64()), (Some("pass"), Some(2)));
        assert!(never["record"].is_null());
    }

    #[test]
    fn a_budget_comes_inline_or_from_a_file_and_names_its_app() {
        let t = toggled("budget-file");
        let s = &t.0;
        let path = s.root().join("perf-budget.toml");
        std::fs::write(&path, format!("app = \"com.example\"\n{BUDGET}\n")).expect("budget file");
        let p = json!({"device": "pixel", "app": "com.example", "budget": path, "from": OFF.0, "to": OFF.1});
        let v = call(s, "perf_check", p, NOW).expect("file");
        assert_eq!((v["verdict"].as_str(), v["app"].as_str()), (Some("pass"), Some("com.example")));
        let json_budget = json!({"budgets": [{"app": "com.example", "rules": [{"metric": "frames.fps", "op": ">=", "limit": 55}]}]});
        let v =
            call(s, "perf_check", json!({"device": "pixel", "app": "com.example", "budget": json_budget, "from": ON.0, "to": ON.1}), NOW)
                .expect("object");
        assert_eq!(v["verdict"], "fail");
        // An iOS device is told by its UDID; a metric nothing recorded is not evaluated, with why.
        let udid = "8B529975-BB5F-4ED5-8309-0FF04764BAE6";
        let v = call(s, "perf_check", json!({"device": udid, "budget": BUDGET, "last_s": 60}), NOW).expect("ios");
        assert_eq!((v["platform"].as_str(), v["verdict"].as_str()), (Some("ios"), Some("not_evaluated")));
        assert!(v["results"][0]["reason"].as_str().is_some_and(|r| r.contains("no `frames.fps` samples")), "{v:#}");
        assert!(v["record"].is_null(), "nothing evaluated is no breach");
        for (p, want) in [
            (json!({"device": "pixel"}), "missing `budget` or `baseline`"),
            (json!({"budget": BUDGET}), "missing"),
            (json!({"device": "pixel", "budget": BUDGET, "fail_on": "sometimes"}), "`fail_on` is error, warning or never"),
            (json!({"device": "pixel", "budget": BUDGET, "from": 10, "to": 5}), "is after"),
            (json!({"device": "pixel", "budget": "rules = [\"frames.fps p50 => 55\"]"}), "isn't a comparison"),
            (json!({"device": "pixel", "budget": "/nope/perf-budget.toml"}), "can't read the budget"),
            (json!({"device": "pixel", "budget": path, "app": "com.other"}), "no budget applies"),
            (json!({"device": "pixel", "baseline": "main"}), "has no baseline `main`"),
            (json!({"device": "pixel", "budget": BUDGET, "platform": "symbian"}), "isn't a platform"),
            (json!({"device": "pixel", "budget": BUDGET, "form_factor": "toaster"}), "isn't a form factor"),
        ] {
            let e = call(s, "perf_check", p.clone(), NOW).expect_err("refused");
            assert!(e.contains(want), "{p}: {e}");
        }
    }

    #[test]
    fn baselines_are_recorded_listed_merged_and_compared_with() {
        let t = toggled("baseline");
        let s = &t.0;
        let b = call(s, "perf_baseline", json!({"device": "pixel", "name": "main", "from": OFF.0, "to": OFF.1, "ttl_d": 2}), NOW)
            .expect("baseline");
        assert_eq!((b["runs"].as_u64(), b["merged"].as_bool(), b["replaced"].as_bool()), (Some(1), Some(false), Some(false)));
        let metrics: Vec<&str> = b["metrics"].as_object().expect("metrics").keys().map(String::as_str).collect();
        assert_eq!(metrics, ["frames.fps", "frames.interval_p95_ms", "frames.long"], "every metric recorded");
        assert_eq!(b["metrics"]["frames.fps"]["samples"], 60);
        assert!(b["metrics"]["frames.fps"]["spread"]["p50"].is_number(), "{b:#}");

        // A baseline alone makes regression rules: the same window passes, the toggled one fails.
        let check = |from: i64, to: i64, now: i64| {
            call(s, "perf_check", json!({"device": "pixel", "baseline": "main", "from": from, "to": to}), now).expect("check")
        };
        let same = check(OFF.0, OFF.1, NOW);
        assert_eq!(same["verdict"], "pass", "{same:#}");
        assert_eq!(same["results"][0]["rule"], "frames.fps p50 >= 0.9x baseline error");
        assert_eq!(same["baseline"]["name"], "main");
        assert!(same["notes"][0].as_str().is_some_and(|n| n.contains("has 1 run") && n.contains("3 or more")), "{same:#}");
        assert_eq!(same["host_loaded"], false);
        let worse = check(ON.0, ON.1, NOW);
        assert_eq!(worse["verdict"], "fail", "{worse:#}");
        assert!(worse["results"][0]["delta_pct"].as_f64().is_some_and(|d| d < -20.0));
        // A budget and a baseline: the budget's rules, with the baseline's deltas.
        let both = call(s, "perf_check", json!({"device": "pixel", "budget": BUDGET, "baseline": "main", "from": ON.0, "to": ON.1}), NOW)
            .expect("both");
        assert!(both["results"][0]["delta"].as_f64().is_some_and(|d| d < -10.0), "{both:#}");

        // Listing, and one baseline's statistics.
        let list = call(s, "perf_baselines", json!({}), NOW).expect("list");
        assert_eq!(list["baselines"][0]["name"], "main");
        assert_eq!(list["baselines"][0]["expired"], false);
        assert!(list["baselines"][0].get("stats").is_none());
        let one = call(s, "perf_baselines", json!({"device": "pixel", "name": "main"}), NOW).expect("one");
        assert!(one["metrics"]["frames.fps"]["stats"]["p50"].as_f64().is_some_and(|v| v > 58.0));

        // Folding in the toggled run at weight 0.5 averages the two and widens the noise.
        let merged = call(s, "perf_baseline", json!({"device": "pixel", "name": "main", "from": ON.0, "to": ON.1, "weight": 0.5}), NOW)
            .expect("merge");
        assert_eq!((merged["runs"].as_u64(), merged["merged"].as_bool()), (Some(2), Some(true)));
        let p50 = merged["metrics"]["frames.fps"]["stats"]["p50"].as_f64().expect("p50");
        assert!((50.0..54.0).contains(&p50), "{p50}");
        assert!(merged["metrics"]["frames.fps"]["spread"]["p50"].as_f64().is_some_and(|e| e > 5.0));
        // Without a weight a recording replaces it.
        // Without a weight, one window doesn't silently replace what the runs learned: it takes `replace`.
        let again = json!({"device": "pixel", "name": "main", "from": OFF.0, "to": OFF.1, "ttl_d": 2});
        let e = call(s, "perf_baseline", again.clone(), NOW).expect_err("an existing baseline");
        assert!(e.contains("already has baseline `main` (2 runs)") && e.contains("`replace: true`"), "{e}");
        let mut p = again.clone();
        p["replace"] = json!(true);
        p["weight"] = json!(0.5);
        assert!(call(s, "perf_baseline", p, NOW).expect_err("both").contains("pass one"));
        let mut p = again;
        p["replace"] = json!(true);
        let replaced = call(s, "perf_baseline", p, NOW).expect("replace");
        assert_eq!((replaced["runs"].as_u64(), replaced["replaced"].as_bool()), (Some(1), Some(true)));

        // Two days on, the baseline has expired: its rules aren't evaluated, and nothing is recorded.
        let later = NOW + 2 * 86_400_000;
        let stale = check(ON.0, ON.1, later);
        assert_eq!(stale["verdict"], "not_evaluated", "{stale:#}");
        assert!(stale["results"][0]["reason"].as_str().is_some_and(|r| r.contains("expired")));
        assert_eq!(stale["baseline"]["expired"], true);

        for (p, want) in [
            (json!({"device": "pixel", "name": "../x"}), "isn't a baseline name"),
            (json!({"device": "pixel", "name": "x", "from": T0 - 600_000, "to": T0 - 1}), "no samples"),
            (json!({"device": "pixel", "name": "x", "weight": 0}), "`weight` is in (0, 1]"),
            (json!({"device": "pixel", "name": "x", "ttl_d": 0}), "`ttl_d` is 1 or more"),
            (json!({"device": "pixel", "name": "x", "metrics": ["CPU"]}), "isn't a metric name"),
        ] {
            let e = call(s, "perf_baseline", p.clone(), NOW).expect_err("refused");
            assert!(e.contains(want), "{p}: {e}");
        }
        assert!(call(s, "perf_baselines", json!({"name": "main"}), NOW).expect_err("no device").contains("needs `device`"));
        assert!(call(s, "perf_baselines", json!({"device": "pixel", "name": "x"}), NOW).expect_err("none").contains("no baseline"));
        let e = call(s, "perf_check", json!({"device": "pixel", "baseline": "main", "tolerance": 1.5}), NOW).expect_err("tolerance");
        assert!(e.contains("`tolerance` is a fraction"), "{e}");
    }

    #[test]
    fn a_loaded_host_judges_no_regression_and_says_so() {
        let t = toggled("loaded");
        let s = &t.0;
        let quiet = |p: Value| call_with_load(s, "perf_baseline", &p, NOW, &mut |_| Ok(()), &|| Some(0.3));
        let b = quiet(json!({"device": "pixel", "name": "main", "from": OFF.0, "to": OFF.1})).expect("baseline");
        assert_eq!(b["host_load"], 0.3, "the baseline keeps the host's load");
        let busy = |p: Value| call_with_load(s, "perf_check", &p, NOW, &mut |_| Ok(()), &|| Some(2.0));
        let v = busy(json!({"device": "pixel", "baseline": "main", "from": ON.0, "to": ON.1})).expect("check");
        assert_eq!(
            (v["verdict"].as_str(), v["host_loaded"].as_bool(), v["host_load"].as_f64()),
            (Some("not_evaluated"), Some(true), Some(2.0))
        );
        assert!(v["results"][0]["reason"].as_str().is_some_and(|r| r.contains("loaded")), "{v:#}");
        assert!(v["notes"][0].as_str().is_some_and(|n| n.contains("the host was loaded")), "{v:#}");
        assert!(v["record"].is_null(), "no breach recorded for the host's slowdown");
    }

    /// `loads` one a second from `t0` as the `host.load_per_cpu` series of `pixel`.
    fn push_load(s: &Store, t0: i64, loads: &[f64]) {
        let mut w = s.writer("pixel").expect("writer");
        for (i, l) in loads.iter().enumerate() {
            w.push(budget::HOST_LOAD_METRIC, t0 + i as i64 * 1000, *l).expect("push");
        }
        w.flush().expect("flush");
    }

    #[test]
    fn a_window_recorded_under_load_is_judged_loaded_when_checked_on_a_quiet_host() {
        use sim_trace::frames::SeriesSink;
        let t = toggled("recorded-load");
        let s = &t.0;
        // The sampler's own path writes the ON minute through a build (load 2.5 at one second) and
        // the OFF minute on a quiet host, a second apart per pass.
        let sink = StoreSink::new(s.clone());
        let pass = |from: i64, load_at: usize, peak: f64| {
            for i in 0..60usize {
                let load = if i == load_at { peak } else { 0.3 };
                sink.append("pixel-rec", (from + i as i64 * 1000) as u64, &[(budget::HOST_LOAD_METRIC, load)]);
            }
        };
        pass(OFF.0, 99, 0.0);
        pass(ON.0, 30, 2.5);
        let (peak, source) = window_host_load(s, "pixel-rec", ON, NOW, &|| Some(0.1)).expect("load");
        assert_eq!((peak, source), (Some(2.5), "window"), "recorded by the sink, read back later on a quiet host");
        let (calm, _) = window_host_load(s, "pixel-rec", OFF, NOW, &|| Some(3.0)).expect("load");
        assert_eq!(calm, Some(0.3));
    }

    #[test]
    fn the_hosts_load_is_the_windows_peak_not_the_load_at_the_call() {
        let t = toggled("window-load");
        let s = &t.0;
        // The smooth minute ran on a quiet host, the toggled one through a build that peaked at 2.5.
        push_load(s, OFF.0, &[0.2; 60]);
        let mut busy_minute = vec![0.4; 60];
        busy_minute[30] = 2.5;
        push_load(s, ON.0, &busy_minute);
        let at = |load: f64| move |p: Value| call_with_load(s, "perf_baseline", &p, NOW, &mut |_| Ok(()), &move || Some(load));
        let b = at(3.0)(json!({"device": "pixel", "name": "main", "from": OFF.0, "to": OFF.1})).expect("baseline");
        assert_eq!(b["host_load"], 0.2, "a quiet window on a host that is busy now: the window's load is kept");
        // Checked on a quiet host a minute later, the busy window is still judged as busy.
        let check = |load: f64, extra: Value| {
            let mut p = json!({"device": "pixel", "baseline": "main", "from": ON.0, "to": ON.1});
            p.as_object_mut().expect("object").extend(extra.as_object().expect("object").clone());
            call_with_load(s, "perf_check", &p, NOW, &mut |_| Ok(()), &move || Some(load)).expect("check")
        };
        let v = check(0.1, json!({}));
        assert_eq!(
            (v["verdict"].as_str(), v["host_load"].as_f64(), v["host_load_source"].as_str()),
            (Some("not_evaluated"), Some(2.5), Some("window"))
        );
        assert_eq!(v["max_host_load"], 1.0);
        // The clean window on a host that is busy at the call is judged: the window was quiet.
        let quiet = call_with_load(
            s,
            "perf_check",
            &json!({"device": "pixel", "budget": ["frames.fps p50 >= 55"], "from": OFF.0, "to": OFF.1}),
            NOW,
            &mut |_| Ok(()),
            &|| Some(3.0),
        )
        .expect("check");
        assert_eq!(
            (quiet["verdict"].as_str(), quiet["host_loaded"].as_bool(), quiet["host_load"].as_f64()),
            (Some("pass"), Some(false), Some(0.2))
        );
        // A dense farm raises the threshold, and the report says which applied.
        let farm = check(0.1, json!({"max_host_load": 3.0}));
        assert_eq!(
            (farm["verdict"].as_str(), farm["host_loaded"].as_bool(), farm["max_host_load"].as_f64()),
            (Some("fail"), Some(false), Some(3.0)),
            "{farm:#}"
        );
        // No series for the window: the load at the call, as before.
        let none = check(0.1, json!({"from": T0 + 500_000, "to": T0 + 600_000, "min_samples": 1}));
        assert_eq!((none["host_load"].as_f64(), none["host_load_source"].as_str()), (Some(0.1), Some("now")));
        let e = call(s, "perf_check", json!({"device": "pixel", "baseline": "main", "max_host_load": 0}), NOW).expect_err("zero");
        assert!(e.contains("`max_host_load`"), "{e}");
    }

    #[test]
    fn a_check_needs_enough_samples_and_no_stray_tolerance() {
        let t = store("few");
        let s = &t.0;
        let mut w = s.writer("pixel").expect("writer");
        for i in 0..3 {
            w.push("frames.fps", T0 + i * 1000, 40.0).expect("push");
        }
        w.flush().expect("flush");
        drop(w);
        let p = json!({"device": "pixel", "budget": ["frames.fps p50 >= 55"], "from": T0, "to": T0 + 10_000});
        let v = call(s, "perf_check", p.clone(), NOW).expect("check");
        assert_eq!(v["verdict"], "not_evaluated", "{v:#}");
        assert!(v["results"][0]["reason"].as_str().is_some_and(|r| r.contains("too few samples")));
        assert!(v["record"].is_null());
        let mut lowered = p.clone();
        lowered["min_samples"] = json!(3);
        assert_eq!(call(s, "perf_check", lowered, NOW).expect("lowered")["verdict"], "fail");
        let mut bad = p.clone();
        bad["min_samples"] = json!(0);
        assert!(call(s, "perf_check", bad, NOW).expect_err("zero").contains("`min_samples` is 1 or more"));
        let mut stray = p;
        stray["tolerance"] = json!(0.2);
        assert!(call(s, "perf_check", stray, NOW).expect_err("tolerance").contains("for a check against a baseline alone"));
    }

    #[test]
    fn a_loaded_run_warns_and_a_skipped_app_check_is_said() {
        let t = toggled("notes");
        let s = &t.0;
        let busy = |p: Value| call_with_load(s, "perf_baseline", &p, NOW, &mut |_| Ok(()), &|| Some(1.5));
        let b = busy(json!({"device": "pixel", "name": "main", "app": "com.a", "from": OFF.0, "to": OFF.1})).expect("baseline");
        assert!(b["notes"][0].as_str().is_some_and(|n| n.contains("loaded host (1.50") && n.contains("`replace: true`")), "{b:#}");
        let quiet = |p: Value| call_with_load(s, "perf_baseline", &p, NOW, &mut |_| Ok(()), &|| Some(0.2));
        let b =
            quiet(json!({"device": "pixel", "name": "main", "app": "com.a", "from": OFF.0, "to": OFF.1, "replace": true})).expect("again");
        assert_eq!(b["notes"], json!([]), "a quiet recording warns of nothing");
        let v = call(s, "perf_check", json!({"device": "pixel", "baseline": "main", "from": ON.0, "to": ON.1}), NOW).expect("check");
        let notes: Vec<&str> = v["notes"].as_array().expect("notes").iter().filter_map(Value::as_str).collect();
        assert!(notes.iter().any(|n| n.contains("recorded for app com.a") && n.contains("names no `app`")), "{notes:?}");
    }

    #[test]
    fn a_baseline_from_before_exactness_was_kept_is_judged_with_a_note() {
        let t = toggled("pre-exact");
        let s = &t.0;
        call(s, "perf_baseline", json!({"device": "pixel", "name": "main", "from": OFF.0, "to": OFF.1}), NOW).expect("baseline");
        // Rewrite it as #787 wrote baselines: no `exact`, no `host_load`.
        let path = s.root().join("baselines").join("pixel").join("main.json");
        let mut old: Value = serde_json::from_slice(&std::fs::read(&path).expect("read")).expect("json");
        old.as_object_mut().expect("baseline").remove("host_load");
        for m in old["metrics"].as_object_mut().expect("metrics").values_mut() {
            m.as_object_mut().expect("metric").remove("exact");
        }
        std::fs::write(&path, serde_json::to_vec(&old).expect("bytes")).expect("write");
        let v = call(s, "perf_check", json!({"device": "pixel", "baseline": "main", "from": ON.0, "to": ON.1}), NOW).expect("check");
        assert_eq!((v["verdict"].as_str(), v["counts"]["not_evaluated"].as_u64()), (Some("fail"), Some(0)), "{v:#}");
        assert!(
            v["notes"].as_array().expect("notes").iter().any(|n| n.as_str().is_some_and(|n| n.contains("before baselines kept"))),
            "{v:#}"
        );
        // Folding a run in records it.
        let b = call(s, "perf_baseline", json!({"device": "pixel", "name": "main", "from": OFF.0, "to": OFF.1, "weight": 0.5}), NOW)
            .expect("fold");
        assert_eq!(b["metrics"]["frames.fps"]["exact"], true);
    }

    /// docs/api.md's example budget and commands work as written (the CLI's are these calls).
    #[test]
    fn the_documented_example_runs() {
        let doc = std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/api.md")).expect("docs/api.md");
        let start = doc.find("```toml\n# perf-budget.toml").expect("the example budget") + "```toml\n".len();
        let budget = &doc[start..start + doc[start..].find("```").expect("its end")];
        assert!(doc.contains("simee perf check Pixel_9 --budget perf-budget.toml --baseline main --app com.example.app --last 60s"));
        let t = toggled("docs");
        let s = &t.0;
        call(s, "perf_baseline", json!({"device": "pixel", "name": "main", "from": OFF.0, "to": OFF.1}), NOW).expect("baseline");
        let p = json!({"device": "pixel", "budget": budget, "baseline": "main", "app": "com.example.app", "from": OFF.0, "to": OFF.1});
        let v = call(s, "perf_check", p, NOW).expect("the documented check");
        assert_eq!(v["verdict"], "pass", "{v:#}");
        let p = json!({"device": "pixel", "budget": budget, "baseline": "main", "app": "com.example.app", "from": ON.0, "to": ON.1});
        let v = call(s, "perf_check", p, NOW).expect("the documented check");
        assert_eq!(v["verdict"], "fail", "{v:#}");
        let fps: Vec<&str> = v["results"]
            .as_array()
            .expect("results")
            .iter()
            .filter(|o| o["metric"] == "frames.fps")
            .filter_map(|o| o["verdict"].as_str())
            .collect();
        assert_eq!(fps, ["fail", "fail"], "its absolute and its baseline fps rules");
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
