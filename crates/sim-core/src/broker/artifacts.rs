//! A session's artifact directory (#4283): `session_open {artifacts: {dir, capture}}` names one
//! folder, everything the session produces lands under it, and `session_close` writes
//! `manifest.json` there.
//!
//! - [`Config`] is the parsed `artifacts` parameter: an absolute `dir` and what to `capture`.
//! - [`resolve`] turns a path relative to the directory into a real one, refusing `..`, absolute
//!   paths and any symlink on the way (a file can't be written outside `dir`).
//! - [`build`] walks the directory and lists its files with kind, MIME type, device, start time
//!   (the file's modification time) and SHA-256. Symlinks are listed nowhere and never followed.
//! - [`Manifest`] is versioned ([`VERSION`]); fields are only ever added.

use std::io::Read;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

/// The manifest's schema version.
pub const VERSION: u32 = 1;
/// The manifest's file name, directly under the directory.
pub const MANIFEST: &str = "manifest.json";

/// What a session captures without being asked per call.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Capture {
    Crashes,
    Logs,
    Recording,
}

/// The `artifacts` parameter of `session_open`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Config {
    pub dir: PathBuf,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capture: Vec<Capture>,
}

impl Config {
    /// Reads `{dir, capture?}`: `dir` is an absolute path without `..`, `capture` a list of
    /// `crashes`, `logs`, `recording` (repeats are dropped).
    pub fn from_json(v: &Value) -> Result<Config, String> {
        let obj = v.as_object().ok_or("`artifacts` must be {dir, capture?}")?;
        if let Some(k) = obj.keys().find(|k| !matches!(k.as_str(), "dir" | "capture")) {
            return Err(format!("`artifacts` has no `{k}`: it takes dir and capture"));
        }
        let dir = obj.get("dir").and_then(Value::as_str).filter(|d| !d.is_empty()).ok_or("`artifacts.dir` must be a path")?;
        let dir = PathBuf::from(dir);
        if !dir.is_absolute() {
            return Err(format!("`artifacts.dir` must be absolute, not {}", dir.display()));
        }
        if dir.components().any(|c| c == Component::ParentDir) {
            return Err("`artifacts.dir` must not contain `..`".into());
        }
        let mut capture = Vec::new();
        match obj.get("capture") {
            None | Some(Value::Null) => {}
            Some(Value::Array(items)) => {
                for item in items {
                    let c: Capture = serde_json::from_value(item.clone())
                        .map_err(|_| format!("`artifacts.capture` takes crashes, logs or recording, not {item}"))?;
                    if !capture.contains(&c) {
                        capture.push(c);
                    }
                }
            }
            Some(_) => return Err("`artifacts.capture` must be a list".into()),
        }
        Ok(Config { dir, capture })
    }
}

/// `rel` under `dir`, for a file about to be written. Refuses an absolute `rel`, `..`, and a
/// symlink in any existing component of the result, so the path stays inside `dir`.
pub fn resolve(dir: &Path, rel: &str) -> Result<PathBuf, String> {
    let rel_path = Path::new(rel);
    if rel.is_empty() || rel_path.is_absolute() || rel.starts_with(['/', '\\']) {
        return Err(format!("`{rel}` must be a path relative to the artifact directory"));
    }
    let mut out = dir.to_path_buf();
    if is_symlink(&out) {
        return Err(format!("the artifact directory {} is a symlink", dir.display()));
    }
    for c in rel_path.components() {
        match c {
            Component::Normal(part) => {
                out.push(part);
                if is_symlink(&out) {
                    return Err(format!("`{rel}` passes through a symlink; artifacts stay inside the directory"));
                }
            }
            Component::CurDir => {}
            _ => return Err(format!("`{rel}` must not leave the artifact directory (no `..`)")),
        }
    }
    if out == dir {
        return Err(format!("`{rel}` names the artifact directory itself"));
    }
    Ok(out)
}

fn is_symlink(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink())
}

/// What a file is, from its name: `(kind, mime)`. `kind` is one of `screenshot`, `recording`,
/// `log`, `crash`, `trace`, `report` or `file`.
pub fn classify(rel: &str) -> (&'static str, &'static str) {
    let lower = rel.to_ascii_lowercase();
    let name = lower.rsplit('/').next().unwrap_or(&lower);
    let ext = name.rsplit_once('.').map_or("", |(_, e)| e);
    let crashy = lower.split('/').any(|s| s.contains("crash") || s.contains("anr"));
    match ext {
        "png" => ("screenshot", "image/png"),
        "jpg" | "jpeg" => ("screenshot", "image/jpeg"),
        "mp4" => ("recording", "video/mp4"),
        "webm" => ("recording", "video/webm"),
        "ips" | "crash" | "tombstone" => ("crash", "text/plain"),
        "txt" | "log" if crashy => ("crash", "text/plain"),
        "log" | "txt" => ("log", "text/plain"),
        "json" if crashy => ("crash", "application/json"),
        "json" => ("report", "application/json"),
        "ndjson" | "jsonl" => ("log", "application/x-ndjson"),
        "perfetto-trace" | "pftrace" => ("trace", "application/octet-stream"),
        "hprof" => ("report", "application/octet-stream"),
        _ => ("file", "application/octet-stream"),
    }
}

/// One file of the folder.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct File {
    /// Relative to the directory, `/`-separated.
    pub path: String,
    pub kind: String,
    pub mime: String,
    pub device: String,
    /// The file's modification time, milliseconds since the Unix epoch.
    pub started_at: u64,
    pub bytes: u64,
    pub sha256: String,
}

/// `manifest.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub version: u32,
    pub session: String,
    pub device: String,
    pub opened_at: u64,
    pub closed_at: u64,
    pub files: Vec<File>,
    /// Crashes, ANRs and device losses seen during the session.
    pub incidents: Vec<Value>,
    /// What `capture` asked for and couldn't be had, or not in full.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

/// Lists the files under `dir` (not `manifest.json`, not symlinks), sorted by path.
pub fn build(dir: &Path, session: &str, device: &str, opened_at: u64, closed_at: u64, incidents: Vec<Value>) -> Result<Manifest, String> {
    let mut files = Vec::new();
    walk(dir, "", device, &mut files)?;
    files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(Manifest {
        version: VERSION,
        session: session.into(),
        device: device.into(),
        opened_at,
        closed_at,
        files,
        incidents,
        warnings: Vec::new(),
    })
}

fn walk(dir: &Path, prefix: &str, device: &str, out: &mut Vec<File>) -> Result<(), String> {
    let entries = std::fs::read_dir(dir).map_err(|e| format!("can't read {}: {e}", dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("can't read {}: {e}", dir.display()))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let rel = if prefix.is_empty() { name.clone() } else { format!("{prefix}/{name}") };
        let meta = std::fs::symlink_metadata(entry.path()).map_err(|e| format!("can't stat {rel}: {e}"))?;
        if meta.is_dir() {
            walk(&entry.path(), &rel, device, out)?;
        } else if meta.is_file() && rel != MANIFEST {
            let (kind, mime) = classify(&rel);
            let started_at =
                meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_millis() as u64);
            out.push(File {
                sha256: sha256_file(&entry.path()).map_err(|e| format!("can't read {rel}: {e}"))?,
                path: rel,
                kind: kind.into(),
                mime: mime.into(),
                device: device.into(),
                started_at,
                bytes: meta.len(),
            });
        }
    }
    Ok(())
}

fn sha256_file(path: &Path) -> std::io::Result<String> {
    let mut f = std::fs::File::open(path)?;
    let mut h = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// Writes `manifest.json` under `dir` (whole or not at all) and returns its path.
pub fn write(dir: &Path, manifest: &Manifest) -> Result<PathBuf, String> {
    let path = resolve(dir, MANIFEST)?;
    let tmp = dir.join(format!(".{MANIFEST}.{}.tmp", std::process::id()));
    let text = serde_json::to_string_pretty(manifest).map_err(|e| e.to_string())?;
    std::fs::write(&tmp, text).and_then(|()| std::fs::rename(&tmp, &path)).map_err(|e| format!("can't write {}: {e}", path.display()))?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use serde_json::json;

    fn scratch(name: &str) -> crate::scratch::Scratch {
        crate::scratch::Scratch::new(&format!("simee-artifacts-{name}"))
    }

    #[test]
    fn config_parses_and_dedups() {
        // An absolute path on every host (`/tmp/a` has no drive on Windows).
        let dir = std::env::temp_dir().join("a");
        let c = Config::from_json(&json!({"dir": dir, "capture": ["crashes", "logs", "crashes"]})).unwrap();
        assert_eq!(c.capture, [Capture::Crashes, Capture::Logs]);
        assert_eq!(Config::from_json(&json!({"dir": dir})).unwrap().capture, []);
    }

    #[test]
    fn config_refuses_bad_input() {
        for bad in [
            json!("x"),
            json!({}),
            json!({"dir": "rel/dir"}),
            json!({"dir": "/a/../b"}),
            json!({"dir": "/a", "capture": ["video"]}),
            json!({"dir": "/a", "capture": "logs"}),
            json!({"dir": "/a", "extra": 1}),
        ] {
            assert!(Config::from_json(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn resolve_stays_inside() {
        let d = Path::new("/tmp/session");
        assert_eq!(resolve(d, "shots/a.png").unwrap(), d.join("shots/a.png"));
        assert_eq!(resolve(d, "./a.png").unwrap(), d.join("a.png"));
        for bad in ["", "/etc/passwd", "../x", "a/../../x", "a/..", ".", "\\x"] {
            assert!(resolve(d, bad).is_err(), "{bad}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn resolve_refuses_symlinks_out() {
        let d = scratch("symlink");
        let outside = scratch("symlink-outside");
        std::os::unix::fs::symlink(&outside, d.join("link")).unwrap();
        assert!(resolve(&d, "link/x.png").unwrap_err().contains("symlink"));
        std::os::unix::fs::symlink(outside.join("f"), d.join("leaf")).unwrap();
        assert!(resolve(&d, "leaf").is_err());
        assert!(resolve(&d, "fine/x.png").is_ok());
    }

    #[test]
    fn classify_kinds() {
        assert_eq!(classify("a/b.PNG"), ("screenshot", "image/png"));
        assert_eq!(classify("rec.mp4"), ("recording", "video/mp4"));
        assert_eq!(classify("logcat.txt"), ("log", "text/plain"));
        assert_eq!(classify("crashes/app.txt").0, "crash");
        assert_eq!(classify("Foo-2026.ips").0, "crash");
        assert_eq!(classify("blob").0, "file");
    }

    #[test]
    fn build_lists_files_with_digests_and_writes_manifest() {
        let d = scratch("build");
        std::fs::create_dir_all(d.join("crashes")).unwrap();
        std::fs::write(d.join("a.png"), b"abc").unwrap();
        std::fs::write(d.join("crashes/app.txt"), b"boom").unwrap();
        let m = build(&d, "s1", "emulator-5554", 1, 2, vec![json!({"kind": "crash"})]).unwrap();
        let paths: Vec<_> = m.files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, ["a.png", "crashes/app.txt"]);
        assert_eq!(m.files[0].sha256, "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert_eq!((m.files[0].bytes, m.files[0].kind.as_str(), m.files[1].kind.as_str()), (3, "screenshot", "crash"));
        let path = write(&d, &m).unwrap();
        assert_eq!(path, d.join(MANIFEST));
        // Rebuilding after the manifest exists doesn't list it.
        assert_eq!(build(&d, "s1", "emulator-5554", 1, 2, vec![]).unwrap().files.len(), 2);
        let back: Manifest = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        assert_eq!(back, m);
        assert_eq!(back.version, VERSION);
    }

    #[cfg(unix)]
    #[test]
    fn build_skips_symlinks() {
        let d = scratch("skip");
        let outside = scratch("skip-outside");
        std::fs::write(outside.join("secret"), b"x").unwrap();
        std::os::unix::fs::symlink(outside.join("secret"), d.join("l")).unwrap();
        std::os::unix::fs::symlink(&outside, d.join("ld")).unwrap();
        assert!(build(&d, "s", "d", 0, 0, vec![]).unwrap().files.is_empty());
    }
}
