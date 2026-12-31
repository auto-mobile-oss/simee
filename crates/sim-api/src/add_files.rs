//! `add_files` (#3047): documents (PDF, text, Office files, archives) from host files put where
//! the device's system file picker and Files app see them. The host files are checked here for
//! both platforms ([`host_documents`]) before a device is touched.
//!
//! Android: `add_media`'s pipeline (`android_media::place`) into `/sdcard/Download` or
//! `/sdcard/Documents`: a push under a safe name that replaces nothing, a media scan, then the
//! media store read until it lists each file by its exact path, so the Storage Access Framework's
//! picker (DocumentsUI) lists it. Two backends (#2428): stock scans and reads with the guest's
//! `content` command over adb's shell; native asks simee's guest agent (the provider's
//! `IContentProvider` call and query as shell, from API 30, the agent's floor).
//!
//! iOS: a copy into the Files app's "On My iPhone", the local File Provider's storage in the app
//! group container whose metadata names `group.com.apple.FileProvider.LocalStorage`, found at
//! runtime in the device's data directory, then a listing of that directory. simctl has no
//! command for the Files app, so iOS has no stock path.
//!
//! The formats, MIME types, locations and names are `sim_core::documents`'.

use std::collections::HashSet;
use std::io::Read;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use sim_android::{Android, Device};
use sim_core::content_provider::{self as cp, Request};
use sim_core::documents::{self as docs, Location};
use sim_core::media::{self, android as cmd};
use sim_core::platform::Platform;

use crate::android_content::Agent;
use crate::android_fault::Shell;
use crate::android_locale::{Clock, HostClock};
use crate::android_media::Target;
use crate::params::str_param;

/// The methods this module serves on Android.
pub(crate) const METHODS: [&str; 1] = ["add_files"];

/// One host file `add_files` was given, checked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HostDoc {
    pub path: PathBuf,
    pub format: &'static str,
    pub mime: &'static str,
}

/// Whether `p.any_type` asks for files that aren't documents too (#5589), which is iOS's alone.
fn any_type(p: &Value) -> Result<bool, String> {
    Ok(crate::params::opt_bool(p, "any_type")?.unwrap_or(false))
}

/// The files `p.paths` names, each an absolute path to a document (with `any_type`, to any file), checked on the host before
/// any device is touched: the first that isn't is an error naming it.
pub(crate) fn host_documents(p: &Value) -> Result<Vec<HostDoc>, String> {
    let paths = match p.get("paths") {
        Some(Value::Array(a)) => {
            a.iter().map(|v| v.as_str().ok_or("`paths` holds a value that isn't a string")).collect::<Result<Vec<_>, _>>()?
        }
        Some(Value::String(s)) => vec![s.as_str()],
        _ => return Err("missing `paths`: the host files to add, an array of absolute paths".into()),
    };
    if paths.is_empty() {
        return Err("`paths` is empty: name at least one document".into());
    }
    if paths.len() > docs::MAX_FILES {
        return Err(format!("`paths` names {} files; add at most {} in one call", paths.len(), docs::MAX_FILES));
    }
    let any = any_type(p)?;
    paths.into_iter().map(|path| host_document(Path::new(path), any)).collect()
}

fn host_document(path: &Path, any: bool) -> Result<HostDoc, String> {
    let shown = path.display();
    if !path.is_absolute() {
        return Err(format!("`{shown}` isn't an absolute path (the server's working directory isn't the caller's)"));
    }
    let meta = std::fs::metadata(path).map_err(|e| format!("`{shown}`: {e}"))?;
    if !meta.is_file() {
        return Err(format!("`{shown}` isn't a file"));
    }
    let mut head = Vec::with_capacity(docs::HEAD_BYTES);
    std::fs::File::open(path)
        .and_then(|f| f.take(docs::HEAD_BYTES as u64).read_to_end(&mut head))
        .map_err(|e| format!("reading `{shown}`: {e}"))?;
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let read = if any { docs::classify_any(&name, &head) } else { docs::classify(&name, &head).map(|f| (f.name(), f.mime())) };
    let (format, mime) = read.map_err(|e| format!("{e} ({shown})"))?;
    Ok(HostDoc { path: path.to_owned(), format, mime })
}

/// The location `p.location` names, `downloads` by default.
pub(crate) fn location(p: &Value) -> Result<Location, String> {
    Location::parse(str_param(p, "location"))
}

/// What `add_files` reports for a file on any platform: its host path, format and MIME type.
fn describe(f: &HostDoc) -> Value {
    json!({"path": f.path.display().to_string(), "format": f.format, "mime": f.mime})
}

// --- Android ---

/// The native path's device: files pushed and listed over adb as stock does, the media scan and
/// the media store read through simee's guest agent's provider calls.
struct AgentTarget<T, A> {
    adb: T,
    agent: A,
}

impl<T: Target, A: Agent> Shell for AgentTarget<T, A> {
    fn run(&self, argv: &[String]) -> Result<(String, Option<i32>), String> {
        self.adb.run(argv)
    }
}

impl<T: Target, A: Agent> Target for AgentTarget<T, A> {
    fn push(&self, local: &Path, remote: &str) -> Result<(), String> {
        self.adb.push(local, remote)
    }

    /// The provider's `scan_file` call (API 30+, the agent's floor). A provider that refuses it
    /// leaves the file to its index on close, as stock's refused call does.
    fn scan(&self, _api: u32, path: &str) -> Result<(String, bool), String> {
        let req = Request::parse(&json!({"action": "call", "uri": "content://media", "method": "scan_file", "arg": path}))?;
        let line = format!("{} scan_file {path}", req.agent_call());
        let taken = self.agent.request(&req.agent_request()).and_then(|reply| cp::agent_json(&req, &reply)).is_ok();
        Ok((line, taken))
    }

    fn row_id(&self, path: &str) -> Result<Option<u64>, String> {
        let req = Request::parse(&json!({
            "action": "query",
            "uri": cmd::FILES_URI,
            "projection": ["_id"],
            "where": cmd::data_clause(path),
        }))?;
        let reply = self.agent.request(&req.agent_request()).map_err(|e| format!("{}: {e}", req.agent_call()))?;
        let rows = cp::agent_json(&req, &reply)?;
        Ok(rows["rows"].get(0).and_then(|r| r["_id"].as_str()).and_then(|id| id.parse().ok()))
    }
}

/// Dispatches [`METHODS`] on Android through the declared backends.
pub(crate) fn call(android: &Android, d: &Device, _method: &str, p: &Value) -> Result<Value, String> {
    if any_type(p)? {
        return Err(
            "`any_type` is only for iOS's Files app: on Android `add_media` adds photos and videos, and `push_file` any file".into()
        );
    }
    // Checked on the host first, so a bad file is named on a stopped device too.
    let files = host_documents(p)?;
    let location = location(p)?;
    let replace = crate::android_media::replace(p)?;
    let known = d.avd.as_ref().and_then(|a| a.api_level());
    crate::backend::run(
        "add_files",
        Platform::Android,
        p,
        &mut (),
        |_| d.api_level(android),
        (
            |_: &mut ()| {
                let adb = d.adb(android)?;
                sim_android::settings_agent::available(android)?;
                let agent = crate::android_content::DeviceAgent { adb: adb.clone(), android };
                Ok(AgentTarget { adb, agent })
            },
            |_: &mut (), t| add(&t, known, &files, location, replace, &HostClock),
        ),
        (
            |_: &mut ()| {
                let adb = d.adb_stock(android)?;
                adb.binary()?;
                Ok(adb)
            },
            |_: &mut (), adb| add(&adb, known, &files, location, replace, &HostClock),
        ),
    )
}

/// Pushes `files` into `location`'s shared-storage directory, scans each and waits for the media
/// store to list them.
pub(crate) fn add(
    t: &impl Target,
    known: Option<u32>,
    files: &[HostDoc],
    location: Location,
    replace: bool,
    clock: &dyn Clock,
) -> Result<Value, String> {
    let api = crate::android_media::api_level(t, known)?;
    let dir = location.android_dir();
    let described: Vec<(&Path, Value)> = files.iter().map(|f| (f.path.as_path(), describe(f))).collect();
    let (added, commands) = crate::android_media::place(t, api, dir, &described, replace, clock)?;
    let note = crate::android_media::index_note(
        &added,
        format!("each file is in the media store under {dir}; the system file picker (ACTION_OPEN_DOCUMENT) lists it"),
    );
    Ok(json!({
        "added": added.iter().map(crate::android_media::entry).collect::<Vec<_>>(),
        "location": location.name(),
        "directory": dir,
        "commands": commands,
        "note": note,
    }))
}

/// Whether the read-backs of two runs agree: the same files, by name, MIME type and whether the
/// media store listed each. What each path ran and the rows' ids differ by design.
#[cfg(test)]
fn read_back(r: &Value) -> Vec<(String, String, bool)> {
    let added = r["added"].as_array().cloned().unwrap_or_default();
    added
        .iter()
        .map(|a| (a["name"].as_str().unwrap_or("").to_owned(), a["mime"].as_str().unwrap_or("").to_owned(), a["indexed"] == true))
        .collect()
}

// --- iOS ---

/// Copies `p.paths` into "On My iPhone" of the device whose data directory is `data` (its
/// location's folder there), each under its own name or, when that is taken (ignoring case, as
/// APFS does by default), a numbered one, so nothing is replaced; then lists the folder to
/// confirm each.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))] // iOS only; tested on every host
pub(crate) fn ios(data: &Path, p: &Value) -> Result<Value, String> {
    crate::android_media::refuse_ios_replace(p)?;
    let files = host_documents(p)?;
    let location = location(p)?;
    let groups = data.join("Containers/Shared/AppGroup");
    let group = crate::containers::find_container(&groups, docs::IOS_LOCAL_STORAGE_GROUP).ok_or_else(|| {
        format!(
            "this device has no Files app storage (no app group container for {} under its data directory): boot it once so \
             the system creates it",
            docs::IOS_LOCAL_STORAGE_GROUP
        )
    })?;
    let mut dir = group.join(docs::IOS_STORAGE_DIR);
    if !location.ios_subdir().is_empty() {
        dir = dir.join(location.ios_subdir());
    }
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let mut taken = listing(&dir)?;
    let mut added: Vec<Value> = Vec::new();
    for f in &files {
        let fallback = f.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let name = media::unique_name(&docs::ios_name(&fallback), &mut taken);
        let target = dir.join(&name);
        copy_new(&f.path, &target).map_err(|e| {
            let done: Vec<&str> = added.iter().filter_map(|a| a["device_path"].as_str()).collect();
            if done.is_empty() { e } else { format!("{e} (already added: {})", done.join(", ")) }
        })?;
        let shown = target.display().to_string();
        let mut v = describe(f);
        v["name"] = json!(name);
        v["device_path"] = json!(shown);
        v["uri"] = json!(docs::file_uri(&shown));
        added.push(v);
    }
    // The read-back: the folder as the provider sees it now.
    let now = listing(&dir)?;
    for a in &mut added {
        let listed = a["name"].as_str().is_some_and(|n| now.contains(&n.to_ascii_lowercase()));
        a["listed"] = json!(listed);
    }
    let folder =
        if location.ios_subdir().is_empty() { "On My iPhone".to_owned() } else { format!("On My iPhone/{}", location.ios_subdir()) };
    Ok(json!({
        "added": added,
        "location": location.name(),
        "directory": dir.display().to_string(),
        // Measured on iOS 27.2: no refresh is needed; a Files app already showing the folder lists
        // a new file within about 10 s, a new folder within about 30 s.
        "note": format!(
            "each file is in the Files app's {folder} (the local File Provider's storage); the document picker lists it, \
             a picker already showing the folder within seconds"
        ),
    }))
}

/// The names in `dir`, in ASCII lowercase as [`media::unique_name`] compares them.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))] // iOS only; tested on every host
fn listing(dir: &Path) -> Result<HashSet<String>, String> {
    let entries = std::fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    Ok(entries.flatten().map(|e| e.file_name().to_string_lossy().to_ascii_lowercase()).collect())
}

/// Copies `from` to `to`, which must not exist yet: nothing already there is replaced.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))] // iOS only; tested on every host
fn copy_new(from: &Path, to: &Path) -> Result<(), String> {
    let mut out = std::fs::OpenOptions::new().write(true).create_new(true).open(to).map_err(|e| format!("{}: {e}", to.display()))?;
    let mut src = std::fs::File::open(from).map_err(|e| format!("{}: {e}", from.display()))?;
    let copied = std::io::copy(&mut src, &mut out).and_then(|_| out.sync_all());
    copied.map_err(|e| {
        // A half-written copy would show in the Files app: take it away.
        let _ = std::fs::remove_file(to);
        format!("copying {} to {}: {e}", from.display(), to.display())
    })
}

#[cfg(test)]
#[path = "add_files/tests.rs"]
mod tests;
