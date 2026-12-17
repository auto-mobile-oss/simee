//! Memory artifacts (#686): the heap dumps and reports the memory tools keep, listed, fetched and
//! deleted by id. They are records of the performance store (`sim_core::perf`: a directory a
//! device and an id, 0700 directories, 0600 files, an index of manifests with the device, app,
//! kind, time and size); this module is their memory-specific front:
//!
//! - `mem_artifacts` lists them, newest first; `mem_artifact` fetches one (its text, or its bytes
//!   as base64 when small enough, else the host path to read); `mem_artifact_delete` removes one.
//! - `save: true` on `mem_leaks`, `mem_vmmap`, `mem_heap` (iOS) and `mem_meminfo` keeps the tool's
//!   report as the tool printed it ([`keep_report`]); iOS `mem_leaks {save}` also keeps the
//!   `.memgraph` of `leaks --outputGraph`; Android's `mem_heap` always keeps its hprof.
//! - Together they take at most [`budget`] bytes (`SIMEE_MEM_ARTIFACTS_GB`, 4 by default): adding
//!   one evicts the oldest ([`enforce`], with `sim_core::mem_artifacts::evict`).

use std::io::Read;
use std::path::Path;

use base64::Engine as _;
use serde_json::{Value, json};
use sim_core::mem_artifacts::{self as ma, Filter};
use sim_core::perf::record::{Manifest, Records};
use sim_core::perf::store::{Store, wall_ms};
use sim_core::platform::Platform;

use crate::params::{err, need_str, opt_bool, str_param};

/// The methods this module answers (the perf store's host methods: they need no device).
pub(crate) const METHODS: &[&str] = &["mem_artifacts", "mem_artifact", "mem_artifact_delete"];

/// The budget for all devices' memory artifacts. A malformed `SIMEE_MEM_ARTIFACTS_GB` falls back
/// to the default with a warning on stderr: a saved report must never turn into a failed call.
pub(crate) fn budget() -> u64 {
    ma::budget(std::env::var("SIMEE_MEM_ARTIFACTS_GB").ok().as_deref()).unwrap_or_else(|e| {
        sim_core::serve_log::warn("sim_api", &format!("simee: {e}; using the default budget"));
        ma::DEFAULT_BUDGET_BYTES
    })
}

/// Deletes the oldest memory artifacts beyond `budget` bytes, never `keep`. Returns the ids deleted.
pub(crate) fn enforce(store: &Store, budget: u64, keep: Option<&str>) -> Result<Vec<String>, String> {
    let records = store.records();
    let all = records.all().map_err(err)?;
    let gone = ma::evict(&all, budget, keep);
    for id in &gone {
        records.delete(id).map_err(err)?;
    }
    Ok(gone)
}

/// What a kept report is about.
pub(crate) struct Report<'a> {
    pub device: &'a str,
    pub platform: Platform,
    pub app: Option<&'a str>,
    /// The tool that printed it: `leaks`, `heap`, `vmmap`, `dumpsys meminfo`, ...
    pub tool: &'a str,
    pub pid: i64,
    pub text: &'a str,
}

/// Keeps `r`'s text as a `mem_report` record and evicts the oldest artifacts over the budget.
/// Returns the artifact as `mem_artifacts` lists it, with `evicted` the ids that made room.
pub(crate) fn keep_report(store: &Store, r: &Report<'_>) -> Result<Value, String> {
    let t0 = wall_ms();
    let id = Records::new_id("mem_report", t0);
    let m = Manifest {
        id: id.clone(),
        kind: "mem_report".into(),
        device: r.device.to_owned(),
        platform: r.platform,
        app: r.app.map(str::to_owned),
        t0,
        t1: t0,
        tool: r.tool.to_owned(),
        tool_version: None,
        format: "text".into(),
        bytes: 0,
        path: format!("{id}.txt"),
        open_with: None,
        summary: json!({"pid": r.pid}),
    };
    let m = store.commit_artifact(m, r.text.as_bytes()).map_err(|e| format!("can't keep the report: {e}"))?;
    finish(store, &m)
}

/// Where `leaks --outputGraph` writes a `.memgraph` of `device` to be kept: a new record's
/// directory (0700) and the file's name in it. [`keep_memgraph`] commits it, [`discard`] removes it.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))] // iOS only
pub(crate) fn memgraph_slot(store: &Store, device: &str) -> Result<(String, std::path::PathBuf), String> {
    let id = Records::new_id("memgraph", wall_ms());
    let dir = store.records().create_dir(device, &id).map_err(|e| format!("can't make a record for the memgraph: {e}"))?;
    Ok((id.clone(), dir.join(format!("{id}.memgraph"))))
}

/// Removes a slot's directory when its memgraph wasn't written or kept.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))] // iOS only
pub(crate) fn discard(store: &Store, device: &str, id: &str) {
    if let Ok(dir) = store.records().dir(device, id) {
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// Keeps the `.memgraph` [`memgraph_slot`] named, once the tool has written it (made 0600).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))] // iOS only
pub(crate) fn keep_memgraph(store: &Store, id: &str, r: &Report<'_>) -> Result<Value, String> {
    let t0 = wall_ms();
    let file = format!("{id}.memgraph");
    let path = store.records().dir(r.device, id).map_err(err)?.join(&file);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).map_err(|e| format!("{}: {e}", path.display()))?;
    }
    #[cfg(not(unix))]
    let _ = path; // iOS only: the memgraph never exists off macOS
    let m = Manifest {
        id: id.to_owned(),
        kind: "memgraph".into(),
        device: r.device.to_owned(),
        platform: r.platform,
        app: r.app.map(str::to_owned),
        t0,
        t1: t0,
        tool: r.tool.to_owned(),
        tool_version: None,
        format: "memgraph".into(),
        bytes: 0,
        path: file,
        open_with: Some("xcode".into()),
        summary: json!({"pid": r.pid}),
    };
    let m = store.commit_record(m).map_err(|e| format!("can't keep the memgraph: {e}"))?;
    crate::record::auto_attach(store.root(), &m);
    finish(store, &m)
}

/// The view of the just-added `m`, after the budget is enforced.
pub(crate) fn finish(store: &Store, m: &Manifest) -> Result<Value, String> {
    let evicted = enforce(store, budget(), Some(&m.id))?;
    let path = store.records().artifact(m).map_err(err)?;
    let mut v = ma::view(m, &path);
    v["evicted"] = json!(evicted);
    Ok(v)
}

fn need_artifact(store: &Store, p: &Value) -> Result<Manifest, String> {
    let id = need_str(p, "id")?;
    match store.records().get(id).map_err(err)? {
        Some(m) if ma::is_memory(&m) => Ok(m),
        Some(m) => Err(format!("record `{id}` is a {} record, not a memory artifact (perf_record reads it)", m.kind)),
        None => Err(format!("no memory artifact `{id}` (mem_artifacts lists them)")),
    }
}

/// Answers one of [`METHODS`] from `store`.
pub(crate) fn call_in(store: &Store, method: &str, p: &Value) -> Result<Value, String> {
    let records = store.records();
    match method {
        "mem_artifacts" => {
            let all = records.all().map_err(err)?;
            let f = Filter {
                device: str_param(p, "device"),
                app: str_param(p, "bundle_id").or_else(|| str_param(p, "app")),
                kind: str_param(p, "kind"),
            };
            if let Some(k) = f.kind.filter(|k| !ma::KINDS.contains(k)) {
                return Err(format!("`kind` is one of {}, not `{k}`", ma::KINDS.join(", ")));
            }
            let listed = ma::list(&all, &f);
            let artifacts: Vec<Value> =
                listed.iter().map(|m| records.artifact(m).map(|path| ma::view(m, &path)).map_err(err)).collect::<Result<_, _>>()?;
            let total: u64 = all.iter().filter(|m| ma::is_memory(m)).map(|m| m.bytes).sum();
            Ok(json!({"artifacts": artifacts, "total_bytes": total, "budget_bytes": budget()}))
        }
        "mem_artifact" => {
            let m = need_artifact(store, p)?;
            let path = records.artifact(&m).map_err(err)?;
            let mut v = ma::view(&m, &path);
            let want = opt_bool(p, "content")?.unwrap_or(true);
            let max = match p.get("max_bytes") {
                None | Some(Value::Null) => ma::DEFAULT_FETCH_BYTES,
                Some(n) => n
                    .as_u64()
                    .filter(|n| (1..=ma::MAX_FETCH_BYTES).contains(n))
                    .ok_or_else(|| format!("`max_bytes` must be a whole number from 1 to {}, not {n}", ma::MAX_FETCH_BYTES))?,
            };
            if want {
                read_content(&mut v, &path, &m.format, max)?;
            }
            Ok(v)
        }
        "mem_artifact_delete" => {
            let m = need_artifact(store, p)?;
            records.delete(&m.id).map_err(err)?;
            Ok(json!({"deleted": m.id, "bytes": m.bytes}))
        }
        other => Err(format!("`{other}` isn't a memory artifact method")),
    }
}

/// Adds the artifact's content to `v`: text formats as `text` (the first `max` bytes), others as
/// `base64` when the whole file is within `max`, else `note` saying to read `path`.
fn read_content(v: &mut Value, path: &Path, format: &str, max: u64) -> Result<(), String> {
    let file = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let size = file.metadata().map_err(err)?.len();
    let mut bytes = Vec::new();
    file.take(max).read_to_end(&mut bytes).map_err(err)?;
    let truncated = size > max;
    v["size"] = size.into();
    v["truncated"] = truncated.into();
    if ma::is_text(format) {
        v["text"] = String::from_utf8_lossy(&bytes).into_owned().into();
    } else if truncated {
        v["note"] = format!("the file is {size} bytes, over max_bytes {max}: read it at `path`, or raise max_bytes").into();
    } else {
        v["base64"] = base64::engine::general_purpose::STANDARD.encode(&bytes).into();
    }
    Ok(())
}

#[cfg(test)]
mod tests;
