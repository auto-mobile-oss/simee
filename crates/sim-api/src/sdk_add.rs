//! `sdk_add` (#3892): adds the in-app SDK to an Android or iOS project. The detection and the plan
//! are `sim_core::sdk_add`'s, from the project's files; this reads them from disk, refuses to edit a
//! file with uncommitted changes, and writes the plan when `apply` is set. A dry run (the default)
//! answers with the diff and changes nothing; a second `apply` finds every piece there and writes
//! nothing. Nothing is committed. Reads and writes files only: no device, no stock tool.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{Value, json};
use sim_core::sdk_add::{self, Answer, Files, Options, Plan, Platform, Step};

use crate::params::{opt_bool, read_capped, str_param};

pub(crate) const METHODS: &[&str] = &["sdk_add"];

pub(crate) fn is_method(method: &str) -> bool {
    METHODS.contains(&method)
}

/// The most one project file may be.
const MAX_FILE_BYTES: u64 = 1 << 20;
/// The most the files read may add up to.
const MAX_TOTAL_BYTES: u64 = 64 << 20;
/// The most directory entries one call looks at.
const MAX_ENTRIES: usize = 100_000;

/// Directories no plan reads: build output, dependency checkouts and anything hidden.
fn skipped_dir(name: &str) -> bool {
    name.starts_with('.') || matches!(name, "build" | "Pods" | "node_modules" | "DerivedData" | "Carthage" | "out")
}

/// The files a plan looks at: Gradle build and settings files, the catalog, manifests, Kotlin, Java
/// and Swift sources, `Package.swift`, `project.yml` and each `project.pbxproj`.
fn wanted(name: &str) -> bool {
    matches!(
        name,
        "build.gradle"
            | "build.gradle.kts"
            | "settings.gradle"
            | "settings.gradle.kts"
            | "libs.versions.toml"
            | "AndroidManifest.xml"
            | "Package.swift"
            | "project.yml"
            | "project.pbxproj"
    ) || [".kt", ".java", ".swift"].iter().any(|e| name.ends_with(e))
}

/// The project's files, relative paths with `/`. Links are not followed; a file that isn't UTF-8 or is
/// over the cap is left out.
fn read_project(root: &Path) -> Result<Files, String> {
    let mut files = Files::new();
    let (mut seen, mut total) = (0usize, 0u64);
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries = std::fs::read_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        for e in entries.flatten() {
            seen += 1;
            if seen > MAX_ENTRIES {
                return Err(format!("{}: more than {MAX_ENTRIES} entries; name the project's own directory", root.display()));
            }
            let Ok(kind) = e.file_type() else { continue };
            let name = e.file_name();
            let Some(name) = name.to_str() else { continue };
            if kind.is_dir() {
                if !skipped_dir(name) {
                    stack.push(e.path());
                }
            } else if kind.is_file() && wanted(name) {
                let Ok(meta) = e.metadata() else { continue };
                total += meta.len();
                if meta.len() > MAX_FILE_BYTES {
                    continue;
                }
                if total > MAX_TOTAL_BYTES {
                    return Err(format!("{}: more than {MAX_TOTAL_BYTES} bytes of project files", root.display()));
                }
                let Ok(rel) = e.path().strip_prefix(root).map(|r| r.to_string_lossy().replace('\\', "/")) else { continue };
                if let Ok(bytes) = read_capped(&e.path().to_string_lossy(), MAX_FILE_BYTES, "sdk_add")
                    && let Ok(text) = String::from_utf8(bytes)
                {
                    files.insert(rel, text);
                }
            }
        }
    }
    Ok(files)
}

/// Whether git reports changes (staged, unstaged or untracked) on `rel` under `root`. Not a git
/// repository, or no git: no changes known, so false.
fn has_uncommitted_changes(root: &Path, rel: &str) -> bool {
    Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["status", "--porcelain", "--untracked-files=all", "--"])
        .arg(rel)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .is_ok_and(|o| o.status.success() && !o.stdout.iter().all(u8::is_ascii_whitespace))
}

/// The plan's files that exist and have uncommitted changes.
fn dirty(root: &Path, plan: &Plan) -> Vec<String> {
    plan.changes.iter().filter(|c| c.before.is_some() && has_uncommitted_changes(root, &c.path)).map(|c| c.path.clone()).collect()
}

fn platform_name(p: Platform) -> &'static str {
    match p {
        Platform::Android => "android",
        Platform::Ios => "ios",
    }
}

fn steps_json(steps: &[Step]) -> Value {
    steps.iter().map(|s| json!({"file": s.file, "place": s.place, "lines": s.lines})).collect()
}

/// Writes each changed file, creating directories for a new one. Every file is staged beside its
/// target first, so a failure before the renames leaves the project as it was.
fn write_plan(root: &Path, plan: &Plan) -> Result<Vec<String>, String> {
    let mut staged: Vec<(PathBuf, PathBuf)> = Vec::new();
    let cleanup = |staged: &[(PathBuf, PathBuf)]| staged.iter().for_each(|(tmp, _)| drop(std::fs::remove_file(tmp)));
    for c in &plan.changes {
        let target = root.join(&c.path);
        let staged_one = (|| {
            if let Some(dir) = target.parent() {
                std::fs::create_dir_all(dir)?;
            }
            let tmp = target.with_file_name(format!(".{}.simee-sdk-add", target.file_name().and_then(|n| n.to_str()).unwrap_or("file")));
            std::fs::write(&tmp, c.after())?;
            if let Ok(meta) = std::fs::metadata(&target) {
                std::fs::set_permissions(&tmp, meta.permissions())?;
            }
            Ok::<_, std::io::Error>(tmp)
        })();
        match staged_one {
            Ok(tmp) => staged.push((tmp, target)),
            Err(e) => {
                cleanup(&staged);
                return Err(format!("{}: {e}", c.path));
            }
        }
    }
    let mut written = Vec::new();
    for ((tmp, target), c) in staged.iter().zip(&plan.changes) {
        std::fs::rename(tmp, target).map_err(|e| {
            cleanup(&staged);
            format!("{}: {e}", c.path)
        })?;
        written.push(c.path.clone());
    }
    Ok(written)
}

fn parse_platform(p: &Value) -> Result<Option<Platform>, String> {
    match str_param(p, "platform") {
        None => Ok(None),
        Some("android") => Ok(Some(Platform::Android)),
        Some("ios") => Ok(Some(Platform::Ios)),
        Some(other) => Err(format!("`platform` is `android` or `ios`, not `{other}`")),
    }
}

/// The method's answer for the project at `root`.
pub(crate) fn add(root: &Path, opts: &Options, apply: bool, allow_dirty: bool) -> Result<Value, String> {
    let files = read_project(root)?;
    let root_shown = root.display().to_string();
    match sdk_add::plan(&files, opts) {
        Answer::Plan(plan) => {
            let dirty = dirty(root, &plan);
            if apply && !dirty.is_empty() && !allow_dirty {
                return Err(format!(
                    "{} has uncommitted changes; commit or stash {}, or pass `allow_dirty: true`. Nothing was written",
                    dirty.join(", "),
                    if dirty.len() == 1 { "it" } else { "them" }
                ));
            }
            let written = if apply { write_plan(root, &plan)? } else { Vec::new() };
            Ok(json!({
                "status": if apply { "applied" } else { "plan" },
                "applied": apply,
                "root": root_shown,
                "platform": platform_name(plan.platform),
                "module": plan.module,
                "changes": plan.changes.iter().map(|c| json!({"path": c.path, "created": c.before.is_none(), "diff": c.diff()})).collect::<Vec<_>>(),
                "written": written,
                "dirty": dirty,
                "manual": steps_json(&plan.manual),
                "warnings": plan.warnings,
            }))
        }
        Answer::AlreadyAdded(text) => {
            Ok(json!({"status": "already_added", "applied": false, "root": root_shown, "text": text, "written": []}))
        }
        Answer::Choose { reason, options } => {
            Ok(json!({"status": "choose", "applied": false, "root": root_shown, "reason": reason, "options": options, "written": []}))
        }
        Answer::Manual(m) => Ok(
            json!({"status": "manual", "applied": false, "root": root_shown, "reason": m.reason, "manual": steps_json(&m.steps), "written": []}),
        ),
        Answer::NoProject(text) => Ok(json!({"status": "no_project", "applied": false, "root": root_shown, "text": text, "written": []})),
    }
}

pub(crate) fn call(_s: &mut crate::methods::Session, method: &str, p: &Value) -> Result<Value, String> {
    if method != "sdk_add" {
        return Err(format!("`{method}` is not an sdk_add method"));
    }
    let given = str_param(p, "path").unwrap_or(".");
    let root = std::fs::canonicalize(given).map_err(|e| format!("{given}: {e}"))?;
    if !root.is_dir() {
        return Err(format!("{}: not a directory", root.display()));
    }
    let opts = Options { platform: parse_platform(p)?, module: str_param(p, "module").map(str::to_owned) };
    add(&root, &opts, opt_bool(p, "apply")?.unwrap_or(false), opt_bool(p, "allow_dirty")?.unwrap_or(false))
}

#[cfg(test)]
#[path = "sdk_add_tests.rs"]
mod tests;
