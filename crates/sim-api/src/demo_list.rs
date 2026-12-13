//! `demo_list` (#3605): every demo clip under a `demos/` directory with its feature, duration and
//! needs, read and checked by `sim_core::demo` (the format, docs/demos.md). Reads files; touches
//! no device and renders nothing.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use sim_core::demo::{self, Entry};

use crate::params::{read_capped, str_param};

pub(crate) const METHODS: &[&str] = &["demo_list"];

pub(crate) fn is_method(method: &str) -> bool {
    METHODS.contains(&method)
}

/// The most a clip file or `docs/benchmarks.md` may be.
const MAX_FILE_BYTES: u64 = 4 << 20;

/// The most clips one call reads.
const MAX_CLIPS: usize = 1000;

fn read_text(path: &Path) -> Result<String, String> {
    let bytes = read_capped(&path.to_string_lossy(), MAX_FILE_BYTES, "demo_list")?;
    String::from_utf8(bytes).map_err(|_| format!("{}: not UTF-8", path.display()))
}

/// The `.yaml` files at `dir/<area>/<feature>.yaml`, as `(path relative to dir's parent, text)`.
fn read_clips(dir: &Path) -> Result<Vec<(String, String)>, String> {
    let name = dir.file_name().and_then(|n| n.to_str()).unwrap_or("demos");
    let mut files = Vec::new();
    let areas = std::fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    for area in areas.flatten().filter(|a| a.path().is_dir()) {
        let Some(area_name) = area.file_name().to_str().map(str::to_owned) else { continue };
        let Ok(inner) = std::fs::read_dir(area.path()) else { continue };
        for f in inner.flatten() {
            let path = f.path();
            let Some(file) = path.file_name().and_then(|n| n.to_str()) else { continue };
            if !file.ends_with(".yaml") || !path.is_file() {
                continue;
            }
            if files.len() >= MAX_CLIPS {
                return Err(format!("{}: more than {MAX_CLIPS} clips", dir.display()));
            }
            files.push((format!("{name}/{area_name}/{file}"), read_text(&path)?));
        }
    }
    Ok(files)
}

fn entry_json(e: &Entry) -> Value {
    match &e.clip {
        Ok(c) => json!({
            "path": e.path, "feature": c.feature, "title": c.title, "duration_s": c.duration_s,
            "needs": if c.needs.is_empty() { vec!["synthetic"] } else { c.needs.iter().map(|n| n.as_str()).collect() },
            "synthetic": c.synthetic(), "steps": c.steps.len(),
        }),
        Err(err) => json!({"path": e.path, "error": err.to_string()}),
    }
}

/// The clips of `dir`, checked against `benchmarks`.
pub(crate) fn list(dir: &Path, benchmarks: &Path) -> Result<Value, String> {
    let files = read_clips(dir)?;
    let md = read_text(benchmarks)?;
    let entries = demo::catalog(&files, &md);
    let invalid = entries.iter().filter(|e| e.clip.is_err()).count();
    Ok(json!({
        "dir": dir.display().to_string(), "benchmarks": benchmarks.display().to_string(),
        "clips": entries.iter().map(entry_json).collect::<Vec<_>>(), "invalid": invalid,
    }))
}

pub(crate) fn call(_s: &mut crate::methods::Session, method: &str, p: &Value) -> Result<Value, String> {
    if method != "demo_list" {
        return Err(format!("`{method}` is not a demo method"));
    }
    let dir = PathBuf::from(str_param(p, "dir").unwrap_or("demos"));
    let benchmarks = match str_param(p, "benchmarks") {
        Some(b) => PathBuf::from(b),
        None => dir.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new(".")).join("docs").join("benchmarks.md"),
    };
    list(&dir, &benchmarks)
}

#[cfg(test)]
#[path = "demo_list_tests.rs"]
mod tests;
