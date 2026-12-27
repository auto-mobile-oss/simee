//! `perf_record_query` and `perf_record_compare` (#4120): questions asked of a stored trace record
//! without recording again. A record is named by its id and read from its own directory in the
//! performance store (`Records::artifact` takes one plain file name), never from a path the caller
//! supplies. The parsing and the queries are `sim_trace::query`'s; this file loads the record and
//! shapes the answer.
//!
//! - A Perfetto trace (an Android `trace` record) is read in-process, no `trace_processor_shell`.
//! - An Instruments `.trace` bundle (an iOS `ui_updates` record kept with `keep_trace`) is read
//!   through `xctrace export`, which needs a Mac with Xcode.
//! - A trace, or one table's export, over [`MAX_TRACE_BYTES`] is refused: it is read whole before it can be windowed.

use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::{Value, json};
use sim_core::perf::record::{self, Manifest};
use sim_core::perf::store::Store;
use sim_core::platform::Platform;
use sim_trace::perfetto;
use sim_trace::query::{self, Profile, Window};
use sim_trace::xctrace_profile as xp;

use crate::params::{err, need_str, str_param};
use crate::perf::{opt_f64, opt_i64};
use crate::xctrace::Xctrace;

pub(crate) const METHODS: &[&str] = &["perf_record_query", "perf_record_compare"];

/// The largest trace read: it is held in memory whole, then read into stacks.
pub(crate) const MAX_TRACE_BYTES: u64 = 256 * 1024 * 1024;

/// The refresh rate a frame budget uses when neither the caller nor the record names one.
const DEFAULT_REFRESH_HZ: f64 = 60.0;

const QUERIES: &str = "top, tree, hangs, window or frames";

/// A record's trace, read.
enum Loaded {
    Perfetto(Box<perfetto::Trace>),
    Instruments(Box<Profile>),
}

fn record(store: &Store, id: &str) -> Result<Manifest, String> {
    store.records().get(id).map_err(err)?.ok_or_else(|| format!("no performance record `{id}` (perf_records lists them)"))
}

/// The file of record `m` a query reads: the trace a `ui_updates` record kept (its
/// `summary.trace_file`, one plain file name beside its JSON answer), else the record's own artifact.
fn trace_path(store: &Store, m: &Manifest) -> Result<PathBuf, String> {
    let dir = store.records().dir(&m.device, &m.id).map_err(err)?;
    match m.summary.get("trace_file").and_then(Value::as_str) {
        Some(name) if record::valid_path(name) => Ok(dir.join(name)),
        Some(name) => Err(format!("record {}'s trace file `{name}` isn't a plain file name", m.id)),
        None if m.kind == "ui_updates" => Err(format!(
            "record {} kept no trace (its window was read without `keep_trace`): ui_updates {{keep_trace: true}} keeps the Instruments or AttributeGraph trace",
            m.id
        )),
        None => store.records().artifact(m).map_err(err),
    }
}

/// Reads record `m`'s trace: a Perfetto file, or an Instruments bundle through `tool`.
fn load(store: &Store, m: &Manifest, tool: &Xctrace, cap: u64) -> Result<Loaded, String> {
    let artifact = trace_path(store, m)?;
    let meta = std::fs::metadata(&artifact).map_err(|e| format!("record {}'s trace {} can't be read: {e}", m.id, artifact.display()))?;
    if meta.is_dir() {
        return instruments(&artifact, tool, m, cap).map(|p| Loaded::Instruments(Box::new(p)));
    }
    if artifact.extension().is_some_and(|e| e == "ag-trace") || m.format == "ag-trace" {
        return Err(format!(
            "record {} is an AttributeGraph trace (`.ag-trace`), which `ui_updates` summarizes; queries read Perfetto traces and Instruments recordings",
            m.id
        ));
    }
    if m.kind == "hprof" || m.kind == "memgraph" || m.kind == "mem_report" {
        return Err(format!("record {} is a {} record, not a trace (mem_artifact reads it)", m.id, m.kind));
    }
    if meta.len() > cap {
        return Err(format!(
            "record {}'s trace is {} MiB, over the {} MiB a query reads (it is read whole): open it with `perf_record_open`",
            m.id,
            meta.len() >> 20,
            cap >> 20
        ));
    }
    let bytes = std::fs::read(&artifact).map_err(|e| format!("{}: {e}", artifact.display()))?;
    let trace = perfetto::read(&bytes).map_err(|e| format!("record {}'s artifact isn't a Perfetto trace: {e}", m.id))?;
    Ok(Loaded::Perfetto(Box::new(trace)))
}

/// An Instruments bundle: `time-profile` and `potential-hangs`, else `swiftui-updates`.
fn instruments(bundle: &Path, tool: &Xctrace, m: &Manifest, cap: u64) -> Result<Profile, String> {
    let export = |schema: &str| {
        tool.export_bounded(bundle, schema, cap)
            .map_err(|e| format!("{e} (an Instruments recording is read with `xctrace export`, which needs Xcode on a Mac)"))
    };
    // A table `xctrace` can't export is absent; one over the cap is refused, not read as absent.
    fn table<T>(read: Result<String, String>, parse: fn(&str) -> Result<Vec<T>, String>) -> Result<Vec<T>, String> {
        match read.and_then(|xml| parse(&xml)) {
            Err(e) if Xctrace::is_over_cap(&e) => Err(e),
            r => Ok(r.unwrap_or_default()),
        }
    }
    let samples = table(export(xp::TIME_PROFILE), xp::time_profile)?;
    let hangs = table(export(xp::POTENTIAL_HANGS), xp::potential_hangs)?;
    let updates = if samples.is_empty() {
        let xml = export("swiftui-updates")?;
        xp::swiftui_updates(&sim_trace::xctrace::table(&xml, "swiftui-updates")?)
    } else {
        Vec::new()
    };
    if samples.is_empty() && updates.is_empty() {
        return Err(format!("record {}'s recording has no `time-profile` samples and no `swiftui-updates` rows to query", m.id));
    }
    Ok(Profile::from_xctrace(samples, updates, hangs))
}

fn profile(loaded: &Loaded, hang_ms: u64) -> Profile {
    match loaded {
        Loaded::Perfetto(t) => Profile::from_perfetto(t, hang_ms),
        Loaded::Instruments(p) => (**p).clone(),
    }
}

fn window(p: &Value) -> Result<Window, String> {
    Window::from_ms(opt_f64(p, "from_ms")?, opt_f64(p, "to_ms")?)
}

fn limit(p: &Value) -> Result<usize, String> {
    let n = opt_i64(p, "limit")?;
    if n.is_some_and(|n| n < 1) {
        return Err("`limit` is 1 or more".into());
    }
    Ok(query::clamp_limit(n.map(|n| n as u64)))
}

fn answer(m: &Manifest, query: &str, profile: Option<&Profile>, body: impl Serialize) -> Result<Value, String> {
    let mut v = serde_json::to_value(body).map_err(err)?;
    let Some(object) = v.as_object_mut() else { return Err("a query answered something other than an object".into()) };
    object.insert("id".into(), json!(m.id));
    object.insert("query".into(), json!(query));
    object.insert("device".into(), json!(m.device));
    if let Some(p) = profile {
        object.insert("source".into(), json!(p.source));
        object.entry("basis").or_insert(json!(p.basis));
        if p.truncated > 0 {
            object.insert(
                "truncated".into(),
                json!({"events": p.truncated, "note": format!("the trace has more than the {} events a query reads: the rest are left out", query::MAX_EVENTS)}),
            );
        }
    }
    Ok(v)
}

pub(crate) fn call_in(store: &Store, method: &str, p: &Value, tool: &Xctrace) -> Result<Value, String> {
    call_capped(store, method, p, tool, MAX_TRACE_BYTES)
}

/// [`call_in`] with the trace cap named, so a test can set one a small fixture exceeds.
fn call_capped(store: &Store, method: &str, p: &Value, tool: &Xctrace, cap: u64) -> Result<Value, String> {
    match method {
        "perf_record_query" => query_one(store, p, tool, cap),
        "perf_record_compare" => compare(store, p, tool, cap),
        _ => Err(format!("`{method}` isn't a record query")),
    }
}

fn query_one(store: &Store, p: &Value, tool: &Xctrace, cap: u64) -> Result<Value, String> {
    let m = record(store, need_str(p, "id")?)?;
    let which = str_param(p, "query").unwrap_or("top");
    let (w, n) = (window(p)?, limit(p)?);
    let hang_ms = match opt_i64(p, "hang_ms")? {
        Some(h) if h < 0 => return Err("`hang_ms` is 0 or more".into()),
        Some(h) => h as u64,
        None => query::DEFAULT_HANG_MS,
    };
    let loaded = load(store, &m, tool, cap)?;
    if which == "frames" {
        let Loaded::Perfetto(trace) = &loaded else {
            return Err("`frames` reads an Android Perfetto trace; this record is an Instruments recording".into());
        };
        if m.platform != Platform::Android {
            return Err(format!("`frames` is for Android traces; record {} is {:?}", m.id, m.platform));
        }
        let recorded = m.summary["frames"]["refresh_hz"].as_f64();
        let hz = opt_f64(p, "refresh_hz")?.or(recorded).unwrap_or(DEFAULT_REFRESH_HZ);
        if !(hz.is_finite() && hz > 0.0) {
            return Err("`refresh_hz` is above 0".into());
        }
        return answer(&m, which, None, query::android_frames(trace, hz, n));
    }
    let profile = profile(&loaded, hang_ms);
    match which {
        "top" => answer(&m, which, Some(&profile), query::top(&profile, w, n)),
        "tree" => {
            let depth = opt_i64(p, "depth")?.map_or(6, |d| d.clamp(1, query::MAX_DEPTH as i64) as usize);
            answer(&m, which, Some(&profile), query::tree(&profile, w, depth))
        }
        "hangs" => answer(&m, which, Some(&profile), query::hangs(&profile, w, n)),
        "window" => answer(&m, which, Some(&profile), query::window(&profile, w, n)),
        other => Err(format!("`{other}` isn't a query: {QUERIES}")),
    }
}

fn compare(store: &Store, p: &Value, tool: &Xctrace, cap: u64) -> Result<Value, String> {
    let (id, other) = (need_str(p, "id")?, need_str(p, "other")?);
    let (a, b) = (record(store, id)?, record(store, other)?);
    if a.id == b.id {
        return Err("`id` and `other` are the same record: name two".into());
    }
    let (w, n) = (window(p)?, limit(p)?);
    let pa = profile(&load(store, &a, tool, cap)?, query::DEFAULT_HANG_MS);
    let pb = profile(&load(store, &b, tool, cap)?, query::DEFAULT_HANG_MS);
    let mut v = answer(&a, "compare", None, query::compare(&pa, &pb, w, n))?;
    v["other"] = json!(b.id);
    if pa.truncated + pb.truncated > 0 {
        v["truncated"] = json!({"events": pa.truncated + pb.truncated});
    }
    Ok(v)
}

#[cfg(test)]
mod tests;
