//! What the calls in a session leave in its artifact directory (#4283): a call that carries the
//! session's owner and names no `path` gets one under `session_open {artifacts: {dir}}`.
//!
//! - `recording_export` writes `recordings/<id>.<extension>`; `record_stop` leaves the recording's
//!   MP4 beside it and says so in `path`.
//! - `screenshot`'s image is `screenshots/<time>.png`: the reply keeps the image, for a client that
//!   looks at it, and names the file in `path`.
//! - `crash_reports` leaves each report under `crashes/`, once whoever asks how often, and `logs` its
//!   lines under `logs/`; their replies are lists of text and stay what they are.
//!
//! A file that can't be written never fails the call: a `warning` says so where the reply can.

use std::path::{Path, PathBuf};

use base64::Engine as _;
use serde_json::{Value, json};
use sim_core::broker::artifacts;

use super::{OWNER, State, Store, str_param};

/// The methods whose results land in the directory.
const METHODS: &[&str] = &["screenshot", "crash_reports", "logs", "record_stop", "recording_export"];

/// The artifact directory of the open session whose owner a call's `p` carries.
pub(crate) fn dir_of(p: &Value) -> Option<PathBuf> {
    let session = str_param(p, "owner")?.strip_prefix(OWNER)?;
    dir_in(&crate::state_dir()?, session)
}

pub(super) fn dir_in(state: &Path, session: &str) -> Option<PathBuf> {
    let records = Store::new(state).read().ok()?;
    records.into_iter().find(|r| r.session == session && r.state == State::Open)?.artifacts.map(|c| c.dir)
}

/// [`dir_of`] for a call whose result it would keep.
pub(crate) fn for_call(method: &str, p: &Value) -> Option<PathBuf> {
    (METHODS.contains(&method) && str_param(p, "path").is_none()).then(|| dir_of(p)).flatten()
}

/// Where a call in a session with artifacts leaves the output `name` (an MCP result kept as a file).
pub(crate) fn output(p: &Value, name: &str) -> Option<PathBuf> {
    place(&dir_of(p)?, &format!("outputs/{}", plain(name))).ok()
}

/// `rel` under `dir`, its folder made.
pub(super) fn place(dir: &Path, rel: &str) -> Result<PathBuf, String> {
    let path = artifacts::resolve(dir, rel)?;
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder).map_err(|e| format!("can't create {}: {e}", folder.display()))?;
    }
    Ok(path)
}

pub(super) fn write(dir: &Path, rel: &str, bytes: &[u8]) -> Result<PathBuf, String> {
    let path = place(dir, rel)?;
    std::fs::write(&path, bytes).map_err(|e| format!("can't write {}: {e}", path.display()))?;
    Ok(path)
}

/// `name` as one path component.
pub(super) fn plain(name: &str) -> String {
    let plain: String = name.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') { c } else { '_' }).collect();
    if plain.trim_matches('.').is_empty() { "unnamed".into() } else { plain }
}

/// `recording_export`'s parameters with the `path` the session gives it.
pub(crate) fn with_path(dir: &Path, method: &str, p: &Value) -> Result<Option<Value>, String> {
    if method != "recording_export" {
        return Ok(None);
    }
    let (Some(id), Some(format)) = (str_param(p, "id"), str_param(p, "format")) else { return Ok(None) };
    let ext = match format {
        "perfetto" => "perfetto-trace",
        "automobile_plan" => "yaml",
        "bundle" => "tar",
        other => other,
    };
    let mut p = p.clone();
    p["path"] = json!(place(dir, &format!("recordings/{}.{}", plain(id), plain(ext)))?);
    Ok(Some(p))
}

/// Leaves what a call answered in `dir`. `export` runs `recording_export`.
pub(crate) fn keep(dir: &Path, method: &str, result: Value, now_ms: u64, export: &mut dyn FnMut(&Value) -> Result<Value, String>) -> Value {
    let kept = match method {
        "screenshot" => screenshot(dir, &result, now_ms),
        "record_stop" => recording(dir, &result, export),
        "crash_reports" => reports(dir, &result).map(|()| None),
        "logs" => lines(dir, &result, now_ms).map(|()| None),
        _ => Ok(None),
    };
    match kept {
        Ok(None) => result,
        Ok(Some(path)) => {
            let mut result = result;
            result["path"] = json!(path);
            result
        }
        Err(e) => {
            sim_core::serve_log::warn("sim_api", &format!("simee: {method} in a session: {e}"));
            crate::methods::with_warning(result, &format!("not kept in the session's artifacts: {e}"))
        }
    }
}

fn screenshot(dir: &Path, result: &Value, now_ms: u64) -> Result<Option<PathBuf>, String> {
    // `raw` and `hash` are for a caller that compares pixels: no file.
    let Some((ext, data)) = ["png", "jpeg"].iter().find_map(|k| Some((*k, result.get(k)?.as_str()?))) else { return Ok(None) };
    let bytes = base64::engine::general_purpose::STANDARD.decode(data).map_err(|e| e.to_string())?;
    // Two in one millisecond are two files.
    let digest = digest(&bytes);
    write(dir, &format!("screenshots/{now_ms}-{digest}.{ext}"), &bytes).map(Some)
}

fn recording(dir: &Path, result: &Value, export: &mut dyn FnMut(&Value) -> Result<Value, String>) -> Result<Option<PathBuf>, String> {
    let Some(id) = str_param(result, "id") else { return Ok(None) };
    mp4(dir, id, export).map(Some)
}

/// The recording `id` as an MP4 in `dir`.
pub(super) fn mp4(dir: &Path, id: &str, export: &mut dyn FnMut(&Value) -> Result<Value, String>) -> Result<PathBuf, String> {
    let path = place(dir, &format!("recordings/{}.mp4", plain(id)))?;
    export(&json!({"id": id, "format": "mp4", "path": path})).map_err(|e| format!("recording_export {id}: {e}"))?;
    Ok(path)
}

fn digest(bytes: &[u8]) -> String {
    format!("{:016x}", sim_core::pipe::fnv1a(bytes))
}

/// Each report, named by what it says: iOS names host files (with `details` as an entry's `path`), which
/// keep their names, and Android has text (an entry's `report`).
fn reports(dir: &Path, result: &Value) -> Result<(), String> {
    // With `wait_ms` the list is under `reports`.
    for report in result.as_array().or_else(|| result["reports"].as_array()).into_iter().flatten() {
        let Some(report) = report.as_str().or_else(|| report["path"].as_str()).or_else(|| report["report"].as_str()) else { continue };
        let file = Path::new(report);
        match file.file_name().filter(|_| file.is_absolute() && !report.contains('\n')) {
            Some(name) => {
                let bytes = std::fs::read(file).map_err(|e| format!("can't read {report}: {e}"))?;
                write(dir, &format!("crashes/{}", plain(&name.to_string_lossy())), &bytes)?;
            }
            None => {
                write(dir, &format!("crashes/{}.txt", digest(report.as_bytes())), report.as_bytes())?;
            }
        }
    }
    Ok(())
}

fn lines(dir: &Path, result: &Value, now_ms: u64) -> Result<(), String> {
    let lines = result.as_array().or_else(|| result["lines"].as_array());
    let text: Vec<&str> = lines.into_iter().flatten().filter_map(Value::as_str).collect();
    if text.is_empty() {
        return Ok(());
    }
    let text = text.join("\n") + "\n";
    write(dir, &format!("logs/{now_ms}-{}.log", digest(text.as_bytes())), text.as_bytes()).map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> sim_core::scratch::Scratch {
        sim_core::scratch::Scratch::new(&format!("simee-saved-{name}"))
    }

    fn no_export(_: &Value) -> Result<Value, String> {
        panic!("nothing to export")
    }

    fn files(dir: &Path) -> Vec<String> {
        let m = artifacts::build(dir, "s", "d", 0, 0, Vec::new()).expect("lists");
        m.files.into_iter().map(|f| f.path).collect()
    }

    #[test]
    fn a_screenshot_is_kept_and_still_answered() {
        let d = dir("shot");
        let out = keep(&d, "screenshot", json!({"width": 1, "png": "YWJj"}), 7, &mut no_export);
        let path = out["path"].as_str().expect("path");
        assert_eq!(std::fs::read(path).expect("file"), b"abc");
        assert!(Path::new(path).starts_with(d.join("screenshots")) && out["png"] == "YWJj", "{out}");
        assert_eq!(keep(&d, "screenshot", json!({"hash": "x"}), 7, &mut no_export), json!({"hash": "x"}));
        // What can't be kept is still answered.
        let gone = d.join("shot-file");
        std::fs::write(&gone, b"").expect("file");
        let out = keep(&gone, "screenshot", json!({"png": "YWJj"}), 7, &mut no_export);
        assert!(out["png"] == "YWJj" && out["warning"].as_str().is_some_and(|w| w.contains("not kept")), "{out}");
    }

    #[test]
    fn reports_and_logs_are_kept_and_their_replies_unchanged() {
        let d = dir("text");
        let ips = d.join("App-2026.ips");
        std::fs::write(&ips, b"{}").expect("report");
        let art = d.join("art");
        let out = json!(["12-26 data_app_crash com.a pid 3: boom\nat a.b", ips]);
        let drained = json!({"reports": out, "pending": false, "unreported": []});
        let other = d.join("Other-2026.ips");
        std::fs::write(&other, b"{}").expect("report");
        let details = json!([{"process": "Other", "path": other}, {"process": "com.a", "report": out[0]}, {"kind": "incomplete"}]);
        for out in [&out, &drained, &details] {
            assert_eq!(&keep(&art, "crash_reports", out.clone(), 7, &mut no_export), out);
        }
        assert_eq!(keep(&art, "logs", json!(["a", "b"]), 7, &mut no_export), json!(["a", "b"]));
        keep(&art, "logs", json!({"lines": ["c"], "backend_used": "stock"}), 7, &mut no_export);
        keep(&art, "logs", json!([]), 7, &mut no_export);
        let files = files(&art);
        assert_eq!(files.iter().filter(|f| f.starts_with("crashes/")).count(), 3, "each once: {files:?}");
        assert!(files.contains(&"crashes/App-2026.ips".to_owned()) && files.contains(&"crashes/Other-2026.ips".to_owned()));
        assert_eq!(files.iter().filter(|f| f.starts_with("logs/")).count(), 2, "{files:?}");
    }

    /// A client's rows are its recording's alone (#6296): a session keeps no copy of them.
    #[test]
    fn a_track_of_a_clients_own_is_not_kept() {
        let d = dir("client-track");
        let answer = json!({"id": "rec-1", "track": "agent", "written": 1, "redacted_fields": 1});
        for method in ["record_track_append", "recording_track_import"] {
            let p = json!({"id": "rec-1", "track": "agent", "rows": [{"kind": "point", "title": "hunter2", "secret": ["/title"]}]});
            assert_eq!(with_path(&d, method, &p), Ok(None));
            assert_eq!(keep(&d, method, answer.clone(), 1, &mut no_export), answer);
        }
        assert_eq!(files(&d), Vec::<String>::new());
    }

    #[test]
    fn recordings_are_exported_into_the_directory() {
        let d = dir("rec");
        let p = with_path(&d, "recording_export", &json!({"id": "rec-1", "format": "perfetto"})).expect("path").expect("one");
        assert_eq!(p["path"], json!(d.join("recordings").join("rec-1.perfetto-trace")));
        let p = with_path(&d, "recording_export", &json!({"id": "../../x", "format": "har"})).expect("path").expect("one");
        assert_eq!(p["path"], json!(d.join("recordings").join(".._.._x.har")), "inside, whatever the id");
        assert_eq!(with_path(&d, "screenshot", &json!({})).expect("none"), None);
        let mut asked = Vec::new();
        let out = keep(&d, "record_stop", json!({"id": "rec-1"}), 7, &mut |p| {
            asked.push(p.clone());
            Ok(json!({}))
        });
        assert_eq!(out["path"], json!(d.join("recordings").join("rec-1.mp4")));
        assert_eq!(asked, [json!({"id": "rec-1", "format": "mp4", "path": d.join("recordings").join("rec-1.mp4")})]);
        let out = keep(&d, "record_stop", json!({"id": "rec-1"}), 7, &mut |_| Err("no video".into()));
        assert!(out["warning"].as_str().is_some_and(|w| w.contains("no video")) && out.get("path").is_none(), "{out}");
        assert_eq!(keep(&d, "record_stop", json!({"already": true}), 7, &mut no_export), json!({"already": true}));
    }
}
