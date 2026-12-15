//! `demo_list` (#3605): every demo clip under a clips directory with its feature, duration and
//! needs, read and checked by `sim_core::demo` (the format, docs/demos.md). Reads files; touches
//! no device and renders nothing.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use sim_core::demo;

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

/// A regular file or directory, not a link to one: a clips directory is the repository's own.
fn is_plain(path: &Path, dir: bool) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| if dir { m.is_dir() } else { m.is_file() })
}

/// A clip's path as shown, and its text or why it can't be read.
type Found = (String, Result<String, String>);

/// The `.yaml` files at `dir/<area>/<feature>.yaml` as `(path shown, text or why it can't be read)`.
/// Symbolic links are skipped, and an area that can't be read is one entry with its error. The
/// directory's own name is only part of the path shown.
fn read_clips(dir: &Path) -> Result<Vec<Found>, String> {
    let name = dir.file_name().and_then(|n| n.to_str()).unwrap_or("demos");
    let mut files = Vec::new();
    let areas = std::fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    for area in areas.flatten().filter(|a| is_plain(&a.path(), true)) {
        let Some(area_name) = area.file_name().to_str().map(str::to_owned) else { continue };
        let inner = match std::fs::read_dir(area.path()) {
            Ok(inner) => inner,
            Err(e) => {
                files.push((format!("{name}/{area_name}"), Err(format!("{}: {e}", area.path().display()))));
                continue;
            }
        };
        for f in inner.flatten() {
            let path = f.path();
            let Some(file) = path.file_name().and_then(|n| n.to_str()) else { continue };
            if !file.ends_with(".yaml") || !is_plain(&path, false) {
                continue;
            }
            if files.len() >= MAX_CLIPS {
                return Err(format!("{}: more than {MAX_CLIPS} clips", dir.display()));
            }
            files.push((format!("{name}/{area_name}/{file}"), read_text(&path)));
        }
    }
    Ok(files)
}

/// Each step's `action` is a method of the table (a device step) or a scene step (a scene step).
pub(crate) fn check_actions(clip: &demo::Clip) -> Result<(), demo::DemoError> {
    clip.check_actions(|a| crate::methods::METHODS.iter().any(|(name, ..)| *name == a), |a| sim_body::scene::timeline::KINDS.contains(&a))
}

fn entry_json(path: &str, clip: &Result<demo::Clip, String>) -> Value {
    match clip {
        Ok(c) => json!({
            "path": path, "feature": c.feature, "title": c.title, "duration_s": c.duration_s,
            "needs": if c.needs.is_empty() { vec!["synthetic"] } else { c.needs.iter().map(|n| n.as_str()).collect() },
            "synthetic": c.synthetic(), "steps": c.steps.len(),
        }),
        Err(e) => json!({"path": path, "error": e}),
    }
}

/// The clips of `dir`, checked against `benchmarks`. A clip that can't be read or fails a check is
/// listed with its error.
pub(crate) fn list(dir: &Path, benchmarks: &Path) -> Result<Value, String> {
    let files = read_clips(dir)?;
    let md = read_text(benchmarks)?;
    let mut entries: Vec<(String, Result<demo::Clip, String>)> = files
        .into_iter()
        .map(|(path, text)| {
            let clip = text.and_then(|t| {
                let clip = demo::catalog(&[(path.clone(), t)], &md).remove(0).clip.map_err(|e| e.to_string())?;
                check_actions(&clip).map_err(|e| e.to_string())?;
                Ok(clip)
            });
            (path, clip)
        })
        .collect();
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    let invalid = entries.iter().filter(|e| e.1.is_err()).count();
    Ok(json!({
        "dir": dir.display().to_string(), "benchmarks": benchmarks.display().to_string(),
        "clips": entries.iter().map(|(p, c)| entry_json(p, c)).collect::<Vec<_>>(), "invalid": invalid,
    }))
}

/// A path as the call's process sees it: relative ones are from its working directory.
fn absolute(p: &str) -> Result<PathBuf, String> {
    std::path::absolute(p).map_err(|e| format!("{p}: {e}"))
}

pub(crate) fn call(_s: &mut crate::methods::Session, method: &str, p: &Value) -> Result<Value, String> {
    if method != "demo_list" {
        return Err(format!("`{method}` is not a demo method"));
    }
    // Canonical, so a `..` ending names the directory it reaches and `docs/` is beside it.
    let dir = absolute(str_param(p, "dir").unwrap_or("demos"))?;
    let dir = std::fs::canonicalize(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let benchmarks = match str_param(p, "benchmarks") {
        Some(b) => absolute(b)?,
        None => dir
            .parent()
            .ok_or_else(|| format!("{}: has no parent to find docs/benchmarks.md beside", dir.display()))?
            .join("docs")
            .join("benchmarks.md"),
    };
    list(&dir, &benchmarks)
}

#[cfg(test)]
#[path = "demo_list_tests.rs"]
mod tests;
