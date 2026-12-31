//! `reset` (#2464): a device returned to its baseline between sessions, in place, on Android and
//! iOS. `action: capture` records what the device holds (its apps; on Android the settings
//! provider's system, secure and global tables; on iOS the appearance, text size, contrast, status bar,
//! accessibility and language rows of `ios/rows.rs`) in `<simee state>/baselines/<platform>/<id>.json`;
//! `action: apply` (never the default: no `action` reads `status`, #4207) reads it again and carries out `sim_core::device_baseline`'s plan:
//! apps installed since are uninstalled, the baseline apps' data cleared, changed settings rows
//! put back and added ones deleted, and on Android the files added to shared storage removed with
//! their media store rows (#5585, `sim_core::shared_files`). The AutoMobile driver and the apps `keep` names are left alone
//! with their settings rows (#3097; `keep_driver: false` resets the driver too). `status` shows the
//! plan without running it, `forget` drops the record, and deleting or erasing the device drops it
//! too ([`forget`]). A step that fails is reported (`failed`) and the rest still run; `clean` says
//! whether the device is back at its baseline. Each platform supplies a [`Target`].

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use sim_core::device_baseline::{self as baseline, Baseline, Keep, Plan, Rows, State};
use sim_core::error_detail::coded;
use sim_core::shared_files;

use crate::params::{opt_bool, str_param};

/// The device calls a reset needs.
pub(crate) trait Target {
    /// The apps a baseline holds (Android: third-party packages; iOS: every installed app).
    fn apps(&self) -> Result<BTreeSet<String>, String>;
    /// The settings namespaces this platform captures.
    fn namespaces(&self) -> &'static [&'static str];
    fn list(&self, namespace: &str) -> Result<Rows, String>;
    fn uninstall(&self, app: &str) -> Result<(), String>;
    /// Clears the app's data (and stops it).
    fn clear(&self, app: &str) -> Result<(), String>;
    fn put(&self, namespace: &str, key: &str, value: &str) -> Result<(), String>;
    fn delete(&self, namespace: &str, key: &str) -> Result<(), String>;
    /// The files in shared storage ([`shared_files`]); `None` on a platform that has none to compare.
    fn files(&self) -> Result<Option<BTreeSet<String>>, String> {
        Ok(None)
    }
    /// Removes these files and what the media store holds of them; what went wrong.
    fn remove_files(&self, _files: &[String]) -> Vec<String> {
        Vec::new()
    }
}

/// `<simee state>/baselines/<platform>`.
pub(crate) fn default_dir(platform: &str) -> Result<PathBuf, String> {
    crate::state_dir()
        .map(|d| d.join("baselines").join(platform))
        .ok_or_else(|| "no state directory: set HOME (LOCALAPPDATA on Windows) or SIMEE_STATE_DIR".to_owned())
}

fn record_path(dir: &Path, device: &str) -> Result<PathBuf, String> {
    baseline::file_name(device).map(|f| dir.join(f)).ok_or_else(|| format!("`{device}` can't name a baseline record"))
}

pub(crate) fn read_state(t: &dyn Target) -> Result<State, String> {
    let mut settings = BTreeMap::new();
    for ns in t.namespaces() {
        settings.insert((*ns).to_owned(), t.list(ns)?);
    }
    Ok(State { apps: t.apps()?, settings })
}

/// Whether `device` has a baseline on record under the state directory `state`; the device isn't asked.
pub(crate) fn recorded(state: &Path, platform: &str, device: &str) -> bool {
    record_path(&state.join("baselines").join(platform), device).is_ok_and(|p| p.is_file())
}

/// Whether the baseline on record holds no names of the files in shared storage, where it could: a reset then removes none.
pub(crate) fn lacks_files(state: &Path, platform: &str, device: &str) -> bool {
    platform == "android" && load(&state.join("baselines").join(platform), device).is_ok_and(|b| b.files.is_none())
}

/// `t`'s files, given a few seconds to appear: shared storage can be mounted a moment after the device answers.
fn files_once_mounted(t: &dyn Target) -> Result<Option<BTreeSet<String>>, String> {
    let mut files = t.files();
    for _ in 0..4 {
        if files.is_ok() {
            break;
        }
        std::thread::sleep(if cfg!(test) { Duration::ZERO } else { Duration::from_secs(1) });
        files = t.files();
    }
    files
}

fn load(dir: &Path, device: &str) -> Result<Baseline, String> {
    let path = record_path(dir, device)?;
    sweep(dir, STALE_TEMP);
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(coded(
                "no_baseline",
                format!("{device} has no baseline: `simee reset <device> capture` records one (API: `reset` with action `capture`)"),
            ));
        }
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))
}

/// A temporary file for `device`'s record no other capture uses: the process and a sequence number
/// this process never repeats, so two captures of one device at once (two threads of one server,
/// or two processes) each rename their own file.
fn temp_path(dir: &Path, device: &str) -> PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    dir.join(format!(".{device}.{}.{}.tmp", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed)))
}

/// How old a temporary record must be before [`sweep`] takes it for a crashed capture's: a capture
/// renames its own within milliseconds.
const STALE_TEMP: Duration = Duration::from_secs(5 * 60);

/// Whether `name` is a temporary record's ([`temp_path`]: `.<device>.<pid>.<seq>.tmp`).
fn is_temp_name(name: &str) -> bool {
    let Some(stem) = name.strip_prefix('.').and_then(|n| n.strip_suffix(".tmp")) else { return false };
    let mut parts = stem.rsplitn(3, '.');
    let numeric = |p: Option<&str>| p.is_some_and(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
    numeric(parts.next()) && numeric(parts.next()) && parts.next().is_some_and(|d| !d.is_empty())
}

/// Removes temporary records older than `age` that a capture left behind when its process died
/// between writing and renaming: run on each capture and load, one directory listing.
fn sweep(dir: &Path, age: Duration) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        if !entry.file_name().to_str().is_some_and(is_temp_name) {
            continue;
        }
        let stale = entry.metadata().and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|e| e >= age));
        if stale && let Err(e) = std::fs::remove_file(entry.path()) {
            sim_core::serve_log::warn("sim_api", &format!("simee: reset: can't remove the leftover {}: {e}", entry.path().display()));
        }
    }
}

/// Writes the record whole (a temporary file renamed over it), so a reader never sees half.
fn store(dir: &Path, b: &Baseline) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    sweep(dir, STALE_TEMP);
    let path = record_path(dir, &b.device)?;
    let tmp = temp_path(dir, &b.device);
    let text = serde_json::to_string_pretty(b).map_err(|e| e.to_string())?;
    std::fs::write(&tmp, text).map_err(|e| format!("{}: {e}", tmp.display()))?;
    if let Err(e) = std::fs::rename(&tmp, &path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("{}: {e}", path.display()));
    }
    Ok(path)
}

/// Drops `device`'s baselines on both platforms: called when the device is deleted or erased, so a
/// new device of the same id (an AVD made again under its name) or the erased one doesn't inherit a
/// record of what the old one held. Both platforms' records of that id go (an id names one device).
///
/// A record that is there but can't be removed is logged: the delete or erase stands, but a later
/// `reset` of a device with that id would apply the old record.
pub(crate) fn forget(device: &str) {
    if let Some(state) = crate::state_dir() {
        for failure in forget_in(&state, device) {
            sim_core::serve_log::warn("sim_api", &format!("simee: {failure}"));
        }
    }
}

/// Removes `device`'s records under `state`, and returns each one that is there but couldn't go.
fn forget_in(state: &Path, device: &str) -> Vec<String> {
    let mut failed = Vec::new();
    for platform in ["android", "ios"] {
        if let Ok(path) = record_path(&state.join("baselines").join(platform), device) {
            match std::fs::remove_file(&path) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                    failed.push(format!("can't forget {device}'s reset baseline {}: {e}", path.display()));
                }
                _ => {}
            }
        }
    }
    failed
}

pub(crate) fn keep_param(p: &Value) -> Result<Keep, String> {
    let apps = match p.get("keep").filter(|v| !v.is_null()) {
        None => BTreeSet::new(),
        Some(Value::Array(items)) => items
            .iter()
            .map(|v| v.as_str().map(str::to_owned).ok_or_else(|| format!("keep lists app ids, not {v}")))
            .collect::<Result<_, _>>()?,
        Some(v) => return Err(format!("keep must be a list of app ids, not {v}")),
    };
    Ok(Keep { apps, driver: opt_bool(p, "keep_driver")?.unwrap_or(true) })
}

fn ms(t: Instant) -> u64 {
    u64::try_from(t.elapsed().as_millis()).unwrap_or(u64::MAX)
}

fn plan_json(plan: &Plan) -> Value {
    json!({
        "uninstall": plan.uninstall,
        "clear": plan.clear,
        "missing": plan.missing,
        "put": plan.put,
        "delete": plan.delete,
        "ignored": plan.ignored,
        "kept": plan.kept_apps,
        "kept_rows": plan.kept_rows,
    })
}

/// Runs `reset`'s `action` on the device `t` reaches, recorded under `dir` as `device`.
pub(crate) fn run(t: &dyn Target, platform: &str, device: &str, dir: &Path, p: &Value) -> Result<Value, String> {
    let named = str_param(p, "action");
    let action = named.unwrap_or("status");
    let keep = keep_param(p)?;
    if (!keep.apps.is_empty() || p.get("keep_driver").is_some_and(|v| !v.is_null())) && action != "apply" && action != "status" {
        return Err("keep and keep_driver apply to `apply` and `status`".into());
    }
    let start = Instant::now();
    match action {
        "capture" => {
            let now = read_state(t)?;
            // A device whose shared storage can't be read still has a baseline; its files are then left alone.
            let (files, files_error) = match files_once_mounted(t) {
                Ok(files) => (files, None),
                Err(e) => (None, Some(e)),
            };
            let captured_unix = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
            let b = Baseline {
                platform: platform.to_owned(),
                device: device.to_owned(),
                captured_unix,
                apps: now.apps,
                settings: now.settings,
                files,
            };
            let path = store(dir, &b)?;
            let rows: usize = b.settings.values().map(BTreeMap::len).sum();
            let mut out = json!({
                "action": "capture", "device": device, "apps": b.apps.len(), "settings_rows": rows,
                "files": b.files.as_ref().map(BTreeSet::len), "record": path.display().to_string(), "capture_ms": ms(start),
            });
            if let Some(e) = files_error {
                out["files_error"] = json!(e);
            }
            Ok(out)
        }
        "status" => {
            let b = load(dir, device)?;
            let plan = baseline::plan(&b, &read_state(t)?, &keep);
            // Shared storage that can't be read hides neither the apps nor the settings.
            let (files, files_error) = match added_files(t, &b) {
                Ok(files) => (files, None),
                Err(e) => (None, Some(e)),
            };
            let mut steps = plan_json(&plan);
            steps["remove_files"] = json!(files.as_deref().map(on_sdcard));
            let at_baseline = plan.settings_and_apps_match() && files.is_none_or(|f| f.is_empty()) && files_error.is_none();
            let mut out = json!({
                "action": "status", "device": device, "captured_unix": b.captured_unix,
                "at_baseline": at_baseline, "plan": steps, "read_ms": ms(start),
            });
            if let Some(e) = files_error {
                out["files_error"] = json!(e);
            }
            if named.is_none() {
                out["default_action"] = json!(true);
                out["apply_with"] = json!(format!("simee reset {device} apply"));
            }
            Ok(out)
        }
        "forget" => {
            let path = record_path(dir, device)?;
            let forgot = match std::fs::remove_file(&path) {
                Ok(()) => true,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
                Err(e) => return Err(format!("{}: {e}", path.display())),
            };
            Ok(json!({"action": "forget", "device": device, "forgot": forgot}))
        }
        "apply" => apply(t, device, &load(dir, device)?, &keep, start),
        other => Err(format!("unknown action `{other}` (capture, apply, status or forget; no action reads status)")),
    }
}

/// The files in shared storage that came since the capture; `None` where the baseline holds no files to compare with.
fn added_files(t: &dyn Target, b: &Baseline) -> Result<Option<Vec<String>>, String> {
    let Some(was) = &b.files else { return Ok(None) };
    Ok(t.files()?.map(|now| shared_files::added(was, &now)))
}

/// The files as paths on the device.
fn on_sdcard(files: &[String]) -> Vec<String> {
    files.iter().map(|f| format!("/sdcard/{f}")).collect()
}

/// Removes the files that came since the capture: those that went (`None`: none were compared), and each failure.
/// What is still there is read back, since `rm -f` says nothing of a file it couldn't name.
fn sweep_files(t: &dyn Target, b: &Baseline) -> (Option<Vec<String>>, Vec<Value>) {
    let failure = |target: &str, error: &str| json!({"step": "remove_file", "target": target, "error": error});
    let files = match added_files(t, b) {
        Ok(Some(files)) if !files.is_empty() => files,
        Ok(none) => return (none, Vec::new()),
        Err(e) => return (None, vec![failure("/sdcard", &e)]),
    };
    let errors = t.remove_files(&files);
    let mut failed: Vec<Value> = errors.iter().map(|e| failure("/sdcard", e)).collect();
    match t.files() {
        Ok(now) => {
            let now = now.unwrap_or_default();
            let (left, gone): (Vec<String>, Vec<String>) = files.into_iter().partition(|f| now.contains(f));
            failed.extend(on_sdcard(&left).iter().map(|f| failure(f, "still there after `rm`")));
            (Some(on_sdcard(&gone)), failed)
        }
        Err(e) => {
            failed.push(failure("/sdcard", &e));
            (None, failed)
        }
    }
}

fn apply(t: &dyn Target, device: &str, b: &Baseline, keep: &Keep, start: Instant) -> Result<Value, String> {
    let plan = baseline::plan(b, &read_state(t)?, keep);
    let read_ms = ms(start);
    let mut failed = Vec::new();
    let mut step = |what: &str, target: String, r: Result<(), String>| {
        let ok = r.is_ok();
        if let Err(error) = r {
            failed.push(json!({"step": what, "target": target, "error": error}));
        }
        ok
    };
    let apps = Instant::now();
    let mut uninstalled = plan.uninstall.clone();
    uninstalled.retain(|app| step("uninstall", app.clone(), t.uninstall(app)));
    let mut cleared = plan.clear.clone();
    cleared.retain(|app| step("clear", app.clone(), t.clear(app)));
    let apps_ms = ms(apps);
    let settings = Instant::now();
    for r in &plan.put {
        step("put", format!("{}/{}", r.namespace, r.key), t.put(&r.namespace, &r.key, &r.value));
    }
    for r in &plan.delete {
        step("delete", format!("{}/{}", r.namespace, r.key), t.delete(&r.namespace, &r.key));
    }
    let settings_ms = ms(settings);
    // After the apps, which could still write files until they were stopped.
    let files = Instant::now();
    let (files_removed, files_failed) = sweep_files(t, b);
    failed.extend(files_failed);
    let files_ms = ms(files);
    let clean = failed.is_empty() && plan.missing.is_empty();
    Ok(json!({
        "action": "apply", "device": device, "clean": clean,
        "uninstalled": uninstalled, "cleared": cleared, "files_removed": files_removed, "missing": plan.missing,
        "settings_put": plan.put.len(), "settings_deleted": plan.delete.len(), "ignored": plan.ignored,
        "kept": plan.kept_apps, "kept_rows": plan.kept_rows, "failed": failed,
        "read_ms": read_ms, "apps_ms": apps_ms, "settings_ms": settings_ms, "files_ms": files_ms, "reset_ms": ms(start),
    }))
}

/// Android: `pm` over adb for the apps, the settings provider (simee's agent where it runs, else
/// adb's `settings`) for the rows.
pub(crate) struct AndroidTarget<'a, P: crate::android_settings_provider::Provider> {
    pub adb: &'a sim_android::apps::Adb,
    pub settings: P,
}

const PM_LIMIT: std::time::Duration = std::time::Duration::from_secs(60);

fn request(namespace: &str) -> Result<sim_core::settings_provider::Request, String> {
    let ns = sim_core::settings_provider::Namespace::parse(namespace)?;
    Ok(sim_core::settings_provider::Request { namespace: ns, user: None, action: sim_core::settings_provider::Action::List })
}

impl<P: crate::android_settings_provider::Provider> Target for AndroidTarget<'_, P> {
    fn apps(&self) -> Result<BTreeSet<String>, String> {
        Ok(self.adb.apps(false)?.into_iter().collect())
    }

    fn namespaces(&self) -> &'static [&'static str] {
        &baseline::ANDROID_NAMESPACES
    }

    fn list(&self, namespace: &str) -> Result<Rows, String> {
        self.settings.list(&request(namespace)?)
    }

    fn uninstall(&self, app: &str) -> Result<(), String> {
        self.adb.uninstall(app)
    }

    fn clear(&self, app: &str) -> Result<(), String> {
        let package = sim_android::apps::package_name(app)?;
        let (_, out) = self.adb.shell_output(&format!("pm clear {package}"), PM_LIMIT)?;
        if out.trim() == "Success" { Ok(()) } else { Err(format!("pm clear {package}: {}", out.trim())) }
    }

    fn put(&self, namespace: &str, key: &str, value: &str) -> Result<(), String> {
        self.apply(namespace, key, Some(value))?;
        self.settings.put(&request(namespace)?, key, value)
    }

    fn delete(&self, namespace: &str, key: &str) -> Result<(), String> {
        self.apply(namespace, key, None)?;
        self.settings.delete(&request(namespace)?, key).map(|_| ())
    }

    fn files(&self) -> Result<Option<BTreeSet<String>>, String> {
        let (ok, out) = self.adb.shell_output(&shared_files::list_command(), PM_LIMIT)?;
        shared_files::parse_list(ok, &out).map(Some)
    }

    fn remove_files(&self, files: &[String]) -> Vec<String> {
        let mut errors = Vec::new();
        for (remove, forget) in shared_files::remove_commands(files) {
            for command in [remove, forget] {
                match self.adb.shell_output(&command, PM_LIMIT) {
                    // `content` exits 0 for some failures and prints nothing when it worked.
                    Ok((ok, out)) if !ok || out.contains("Error") || out.contains("Exception") => errors.push(out.trim().to_owned()),
                    Ok(_) => {}
                    Err(e) => errors.push(e),
                }
            }
        }
        errors
    }
}

impl<P: crate::android_settings_provider::Provider> AndroidTarget<'_, P> {
    /// Tells the service that keeps its own copy of the row ([`baseline::android_apply`]); the row
    /// itself is still written after, so it reads exactly as the baseline did.
    fn apply(&self, namespace: &str, key: &str, value: Option<&str>) -> Result<(), String> {
        let Some(command) = baseline::android_apply(namespace, key, value) else { return Ok(()) };
        if key == "airplane_mode_on" {
            // Its command came with API 30: the adb client knows the older way.
            return self.adb.set_airplane_mode(value == Some("1")).map(drop);
        }
        let (ok, out) = self.adb.shell_output(&command, PM_LIMIT)?;
        // `cmd` and `svc` exit 0 for a subcommand the guest lacks.
        match sim_core::fault::refusal(&out) {
            Some(why) => Err(format!("`{command}`: {why}")),
            None if !ok => Err(format!("`{command}`: {}", out.trim())),
            None => Ok(()),
        }
    }
}

/// Empties an iOS app's data container under the device's data directory `data`: what its
/// top-level directories hold and any other file, keeping those directories and the container's
/// metadata, so the app finds a fresh install's layout. No container is nothing to clear.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn clear_ios_container(data: &Path, bundle_id: &str) -> Result<(), String> {
    let Some(container) = crate::containers::find_container(&data.join("Containers/Data/Application"), bundle_id) else { return Ok(()) };
    let entries = |dir: &Path| -> Result<Vec<std::fs::DirEntry>, String> {
        Ok(std::fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?.flatten().collect())
    };
    let remove = |entry: &std::fs::DirEntry| {
        let path = entry.path();
        // A link is removed, never followed.
        let gone = if entry.file_type().is_ok_and(|t| t.is_dir()) { std::fs::remove_dir_all(&path) } else { std::fs::remove_file(&path) };
        gone.map_err(|e| format!("{}: {e}", path.display()))
    };
    for top in entries(&container)? {
        if top.file_name() == ".com.apple.mobile_container_manager.metadata.plist" {
            continue;
        }
        if top.file_type().is_ok_and(|t| t.is_dir()) {
            for inner in entries(&top.path())? {
                remove(&inner)?;
            }
        } else {
            remove(&top)?;
        }
    }
    Ok(())
}

/// The identifiers of the apps whose bundle containers are in the device's data directory `data`:
/// the user's apps, not the runtime's.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn ios_user_apps(data: &Path) -> BTreeSet<String> {
    let Ok(dirs) = std::fs::read_dir(data.join("Containers/Bundle/Application")) else { return BTreeSet::new() };
    dirs.flatten().filter_map(|e| crate::containers::container_id(&e.path())).collect()
}

/// `apps` without `all` on iOS (#4207): only the user's apps (those `ios_user_apps` found), the
/// runtime's system apps left out.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn user_apps_only(apps: Vec<String>, user: &BTreeSet<String>) -> Vec<String> {
    apps.into_iter().filter(|a| user.contains(a)).collect()
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    /// A device in memory: its apps and settings, and each call it took.
    #[derive(Default)]
    struct Fake {
        apps: RefCell<BTreeSet<String>>,
        settings: RefCell<BTreeMap<String, Rows>>,
        calls: RefCell<Vec<String>>,
        refuse_put: Option<&'static str>,
        /// Shared storage: `None` can't be read.
        files: RefCell<Option<BTreeSet<String>>>,
        /// A file `rm` leaves behind.
        stuck: Option<&'static str>,
    }

    impl Target for Fake {
        fn apps(&self) -> Result<BTreeSet<String>, String> {
            Ok(self.apps.borrow().clone())
        }
        fn namespaces(&self) -> &'static [&'static str] {
            &baseline::ANDROID_NAMESPACES
        }
        fn list(&self, ns: &str) -> Result<Rows, String> {
            Ok(self.settings.borrow().get(ns).cloned().unwrap_or_default())
        }
        fn uninstall(&self, app: &str) -> Result<(), String> {
            if app == "com.stuck" {
                return Err("DELETE_FAILED_INTERNAL_ERROR".into());
            }
            self.calls.borrow_mut().push(format!("uninstall {app}"));
            self.apps.borrow_mut().remove(app);
            Ok(())
        }
        fn clear(&self, app: &str) -> Result<(), String> {
            self.calls.borrow_mut().push(format!("clear {app}"));
            Ok(())
        }
        fn put(&self, ns: &str, key: &str, value: &str) -> Result<(), String> {
            if self.refuse_put == Some(key) {
                return Err(format!("{key} is read-only"));
            }
            self.calls.borrow_mut().push(format!("put {ns}/{key}={value}"));
            self.settings.borrow_mut().entry(ns.to_owned()).or_default().insert(key.to_owned(), Some(value.to_owned()));
            Ok(())
        }
        fn delete(&self, ns: &str, key: &str) -> Result<(), String> {
            self.calls.borrow_mut().push(format!("delete {ns}/{key}"));
            self.settings.borrow_mut().entry(ns.to_owned()).or_default().remove(key);
            Ok(())
        }
        fn files(&self) -> Result<Option<BTreeSet<String>>, String> {
            self.files.borrow().clone().map(Some).ok_or_else(|| "no /sdcard".into())
        }
        fn remove_files(&self, files: &[String]) -> Vec<String> {
            for f in files.iter().filter(|f| Some(f.as_str()) != self.stuck) {
                self.calls.borrow_mut().push(format!("rm {f}"));
                self.files.borrow_mut().as_mut().expect("files").remove(f);
            }
            Vec::new()
        }
    }

    fn device() -> Fake {
        let f = Fake::default();
        f.apps.borrow_mut().extend(["com.base".to_owned(), "com.driver".to_owned()]);
        f.settings.borrow_mut().insert("system".into(), Rows::from([("font_scale".to_owned(), Some("1.0".to_owned()))]));
        f
    }

    #[test]
    fn capture_then_apply_returns_the_device_to_its_baseline() {
        let dir = sim_core::scratch::Scratch::short("reset-apply");
        let f = device();
        let cap = run(&f, "android", "phone", &dir, &json!({"action": "capture"})).expect("capture");
        assert_eq!((cap["apps"].as_u64(), cap["settings_rows"].as_u64()), (Some(2), Some(1)), "{cap}");
        // A session installs an app and changes a setting.
        f.apps.borrow_mut().insert("com.session".into());
        f.settings.borrow_mut().get_mut("system").expect("system").insert("font_scale".into(), Some("1.3".into()));
        f.settings.borrow_mut().entry("global".into()).or_default().insert("added".into(), Some("1".into()));
        let status = run(&f, "android", "phone", &dir, &json!({"action": "status"})).expect("status");
        assert_eq!(status["at_baseline"], false, "{status}");
        assert!(f.calls.borrow().is_empty(), "status changes nothing");
        let out = run(&f, "android", "phone", &dir, &json!({"action": "apply", "keep": ["com.driver"]})).expect("apply");
        assert_eq!(out["clean"], true, "{out}");
        assert_eq!(*f.calls.borrow(), ["uninstall com.session", "clear com.base", "put system/font_scale=1.0", "delete global/added"]);
        let again = run(&f, "android", "phone", &dir, &json!({"action": "status"})).expect("status");
        assert_eq!(again["at_baseline"], true, "{again}");
    }

    /// Dark mode is the UI mode service's: a reset that only wrote its row back left it on (#2464).
    #[cfg(unix)]
    #[test]
    fn android_dark_mode_goes_back_through_its_service() {
        let root = sim_core::scratch::Scratch::short("reset-night");
        let image = root.join("sdk/system-images/android-36/google_apis/x86_64");
        std::fs::create_dir_all(&image).expect("image dir");
        std::fs::write(image.join("system.img"), b"s").expect("system.img");
        std::fs::write(image.join("source.properties"), "AndroidVersion.ApiLevel=36\nSystemImage.TagId=google_apis\n").expect("props");
        let mut android = sim_android::Android::new(emu_avd::Env { sdk_root: Some(root.join("sdk")), avd_home: root.join("avd") });
        android.running_dir = Some(root.join("running"));
        android.create("phone-night", "system-images;android-36;google_apis;x86_64", None).expect("create");
        let fake = sim_android::testing::fake_adb(&android);
        let _emulator = sim_android::testing::fake_emulator(&android, "phone-night");
        let adb = android.device("phone-night").expect("device").adb(&android).expect("adb");
        let t = AndroidTarget { adb: &adb, settings: crate::android_settings_provider::Stock(&adb) };
        t.put("secure", "ui_night_mode", "2").expect("dark");
        t.apply("secure", "ui_night_mode", None).expect("unset");
        t.put("global", "airplane_mode_on", "0").expect("airplane");
        t.put("system", "font_scale", "1.3").expect("a plain row");
        let ran: Vec<String> = fake.calls().into_iter().filter(|c| c.contains("shell cmd ")).collect();
        assert_eq!(ran, ["shell cmd uimode night yes", "shell cmd uimode night no", "shell cmd connectivity airplane-mode disable"]);
        let written = fake.calls().iter().filter(|c| c.contains("settings put")).count();
        assert_eq!(written, 3, "each row is written too: {:?}", fake.calls());
    }

    #[test]
    fn user_apps_only_drops_system_apps_and_keeps_order() {
        let user: BTreeSet<String> = ["com.b.app", "com.a.app"].map(String::from).into();
        let all = ["com.a.app", "com.apple.Maps", "com.b.app"].map(String::from).to_vec();
        assert_eq!(user_apps_only(all, &user), ["com.a.app", "com.b.app"]);
        assert!(user_apps_only(vec!["com.apple.Maps".into()], &BTreeSet::new()).is_empty());
    }

    #[test]
    fn no_action_reads_status_and_changes_nothing() {
        let dir = sim_core::scratch::Scratch::short("reset-default");
        let f = device();
        run(&f, "android", "phone", &dir, &json!({"action": "capture"})).expect("capture");
        f.apps.borrow_mut().insert("com.session".into());
        let out = run(&f, "android", "phone", &dir, &json!({})).expect("default");
        assert_eq!((&out["action"], &out["at_baseline"]), (&json!("status"), &json!(false)), "{out}");
        assert_eq!(out["apply_with"], "simee reset phone apply", "{out}");
        assert!(f.calls.borrow().is_empty(), "the default changes nothing: {:?}", f.calls.borrow());
        assert!(f.apps.borrow().contains("com.session"));
    }

    #[test]
    fn a_system_managed_row_is_ignored_and_leaves_the_device_clean() {
        let dir = sim_core::scratch::Scratch::short("reset-ignored");
        let f = device();
        run(&f, "android", "phone", &dir, &json!({"action": "capture"})).expect("capture");
        f.settings.borrow_mut().entry("system".into()).or_default().insert("system_locales".into(), Some("en-US".into()));
        let out = run(&f, "android", "phone", &dir, &json!({"action": "apply"})).expect("apply");
        assert_eq!((&out["clean"], &out["ignored"]), (&json!(true), &json!(["system/system_locales"])), "{out}");
        assert!(f.calls.borrow().iter().all(|c| !c.contains("system_locales")), "{:?}", f.calls.borrow());
    }

    /// #5585: what a session put in shared storage goes, what was there at the capture stays.
    #[test]
    fn files_added_since_the_capture_are_removed_and_listed() {
        let dir = sim_core::scratch::Scratch::short("reset-files");
        let mut f = device();
        *f.files.borrow_mut() = Some(["DCIM/mine.jpg".to_owned()].into());
        let cap = run(&f, "android", "phone", &dir, &json!({"action": "capture"})).expect("capture");
        assert_eq!(cap["files"], 1, "{cap}");
        f.files.borrow_mut().as_mut().expect("files").extend(["DCIM/simee/a.jpg".to_owned(), "Download/b.pdf".to_owned()]);
        let status = run(&f, "android", "phone", &dir, &json!({})).expect("status");
        assert_eq!(
            (&status["at_baseline"], &status["plan"]["remove_files"][1]),
            (&json!(false), &json!("/sdcard/Download/b.pdf")),
            "{status}"
        );
        assert!(f.calls.borrow().is_empty(), "status removes nothing");
        f.stuck = Some("Download/b.pdf");
        let out = run(&f, "android", "phone", &dir, &json!({"action": "apply"})).expect("apply");
        assert_eq!((&out["clean"], &out["files_removed"]), (&json!(false), &json!(["/sdcard/DCIM/simee/a.jpg"])), "{out}");
        assert_eq!(out["failed"][0]["target"], "/sdcard/Download/b.pdf", "{out}");
        f.stuck = None;
        let out = run(&f, "android", "phone", &dir, &json!({"action": "apply"})).expect("apply");
        assert_eq!((&out["clean"], &out["files_removed"]), (&json!(true), &json!(["/sdcard/Download/b.pdf"])), "{out}");
        assert_eq!(f.files.borrow().clone().expect("files"), ["DCIM/mine.jpg".to_owned()].into());
        assert_eq!(run(&f, "android", "phone", &dir, &json!({})).expect("status")["at_baseline"], true);
    }

    /// Files are never removed against a baseline that doesn't say which were there.
    #[test]
    fn a_baseline_without_files_removes_none() {
        let dir = sim_core::scratch::Scratch::short("reset-no-files");
        let f = device();
        let cap = run(&f, "android", "phone", &dir, &json!({"action": "capture"})).expect("capture");
        assert_eq!((&cap["files"], &cap["files_error"]), (&Value::Null, &json!("no /sdcard")), "{cap}");
        *f.files.borrow_mut() = Some(["DCIM/a.jpg".to_owned()].into());
        let out = run(&f, "android", "phone", &dir, &json!({"action": "apply"})).expect("apply");
        assert_eq!((&out["clean"], &out["files_removed"]), (&json!(true), &Value::Null), "{out}");
        assert!(f.calls.borrow().iter().all(|c| !c.starts_with("rm ")), "{:?}", f.calls.borrow());
        // And a listing that fails after a good capture is a failed step, not an empty one.
        run(&f, "android", "phone", &dir, &json!({"action": "capture"})).expect("capture");
        *f.files.borrow_mut() = None;
        let status = run(&f, "android", "phone", &dir, &json!({})).expect("status");
        assert_eq!((&status["at_baseline"], &status["files_error"]), (&json!(false), &json!("no /sdcard")), "{status}");
        let out = run(&f, "android", "phone", &dir, &json!({"action": "apply"})).expect("apply");
        assert_eq!((&out["clean"], &out["failed"][0]["step"]), (&json!(false), &json!("remove_file")), "{out}");
    }

    #[test]
    fn an_app_that_stays_is_not_listed_as_uninstalled() {
        let dir = sim_core::scratch::Scratch::short("reset-stuck");
        let f = device();
        run(&f, "android", "phone", &dir, &json!({"action": "capture"})).expect("capture");
        f.apps.borrow_mut().extend(["com.new".to_owned(), "com.stuck".to_owned()]);
        let out = run(&f, "android", "phone", &dir, &json!({"action": "apply"})).expect("apply");
        assert_eq!((&out["uninstalled"], &out["failed"][0]["target"]), (&json!(["com.new"]), &json!("com.stuck")), "{out}");
    }

    #[test]
    fn a_failed_step_is_reported_and_the_rest_still_run() {
        let dir = sim_core::scratch::Scratch::short("reset-fail");
        let mut f = device();
        run(&f, "android", "phone", &dir, &json!({"action": "capture"})).expect("capture");
        f.refuse_put = Some("font_scale");
        f.settings.borrow_mut().get_mut("system").expect("system").insert("font_scale".into(), Some("2".into()));
        f.apps.borrow_mut().remove("com.base");
        let out = run(&f, "android", "phone", &dir, &json!({"action": "apply"})).expect("apply");
        assert_eq!(out["clean"], false, "{out}");
        assert_eq!(out["missing"], json!(["com.base"]));
        assert_eq!(out["failed"][0]["target"], "system/font_scale", "{out}");
        assert_eq!(*f.calls.borrow(), ["clear com.driver"]);
    }

    #[test]
    fn apply_without_a_baseline_and_bad_parameters_are_refused_before_any_change() {
        let dir = sim_core::scratch::Scratch::short("reset-refuse");
        let f = device();
        let e = run(&f, "android", "phone", &dir, &json!({})).expect_err("no baseline");
        assert!(e.contains("capture"), "{e}");
        let e = run(&f, "android", "phone", &dir, &json!({"action": "rewind"})).expect_err("action");
        assert!(e.contains("capture, apply, status or forget"), "{e}");
        let e = run(&f, "android", "phone", &dir, &json!({"keep": "com.driver"})).expect_err("keep");
        assert!(e.contains("list"), "{e}");
        let e = run(&f, "android", "../x", &dir, &json!({"action": "capture"})).expect_err("id");
        assert!(e.contains("can't name"), "{e}");
        assert!(f.calls.borrow().is_empty());
        run(&f, "android", "phone", &dir, &json!({"action": "capture"})).expect("capture");
        assert_eq!(run(&f, "android", "phone", &dir, &json!({"action": "forget"})).expect("forget")["forgot"], true);
        assert_eq!(run(&f, "android", "phone", &dir, &json!({"action": "forget"})).expect("forget")["forgot"], false);
    }

    #[test]
    fn an_ios_data_container_is_emptied_but_keeps_its_layout_and_metadata() {
        let data = sim_core::scratch::Scratch::short("reset-ios");
        let c = data.join("Containers/Data/Application/AAAA");
        std::fs::create_dir_all(c.join("Documents/sub")).expect("dirs");
        std::fs::create_dir_all(c.join("Library/Preferences")).expect("dirs");
        std::fs::write(c.join("Documents/sub/f"), b"x").expect("f");
        std::fs::write(c.join("Library/Preferences/p.plist"), b"x").expect("p");
        std::fs::write(c.join("stray"), b"x").expect("stray");
        let meta = crate::prefs::plist::Plist::Dict(vec![(
            "MCMMetadataIdentifier".into(),
            crate::prefs::plist::Plist::String("com.example.demo".into()),
        )]);
        std::fs::write(c.join(".com.apple.mobile_container_manager.metadata.plist"), crate::prefs::plist::encode(&meta).expect("encode"))
            .expect("meta");
        clear_ios_container(&data, "com.example.demo").expect("clear");
        let mut left: Vec<_> = std::fs::read_dir(&c).expect("read").flatten().map(|e| e.file_name().into_string().expect("utf8")).collect();
        left.sort();
        assert_eq!(left, [".com.apple.mobile_container_manager.metadata.plist", "Documents", "Library"]);
        assert_eq!(std::fs::read_dir(c.join("Documents")).expect("docs").count(), 0);
        clear_ios_container(&data, "com.other").expect("no container is nothing to clear");
        // Only a bundle container in the device's data makes a user app.
        assert!(ios_user_apps(&data).is_empty());
        let bundle = data.join("Containers/Bundle/Application/BBBB");
        std::fs::create_dir_all(&bundle).expect("bundle");
        std::fs::copy(
            c.join(".com.apple.mobile_container_manager.metadata.plist"),
            bundle.join(".com.apple.mobile_container_manager.metadata.plist"),
        )
        .expect("meta");
        assert_eq!(ios_user_apps(&data).into_iter().collect::<Vec<_>>(), ["com.example.demo"]);
    }

    #[test]
    fn the_automobile_driver_survives_apply_unless_opted_out() {
        let dir = sim_core::scratch::Scratch::short("reset-driver");
        let driver = baseline::AUTOMOBILE_DRIVER;
        let f = device();
        run(&f, "android", "phone", &dir, &json!({"action": "capture"})).expect("capture");
        // AutoMobile installs its driver after the capture and enables its service.
        f.apps.borrow_mut().insert(driver.into());
        let service = format!("{driver}/{driver}.CtrlProxy");
        f.settings.borrow_mut().entry("secure".into()).or_default().insert("enabled_accessibility_services".into(), Some(service.clone()));
        let out = run(&f, "android", "phone", &dir, &json!({"action": "apply"})).expect("apply");
        assert_eq!((&out["clean"], &out["kept"]), (&json!(true), &json!([driver])), "{out}");
        assert_eq!(out["kept_rows"], json!(["secure/enabled_accessibility_services"]), "{out}");
        assert_eq!(*f.calls.borrow(), ["clear com.base", "clear com.driver"]);
        assert!(f.apps.borrow().contains(driver));
        let status = run(&f, "android", "phone", &dir, &json!({"action": "status"})).expect("status");
        assert_eq!(status["at_baseline"], true, "{status}");
        // keep_driver: false resets it like any other app.
        let out = run(&f, "android", "phone", &dir, &json!({"action": "apply", "keep_driver": false})).expect("apply");
        assert_eq!(out["uninstalled"], json!([driver]), "{out}");
        assert!(f.calls.borrow().iter().any(|c| c == "delete secure/enabled_accessibility_services"), "{:?}", f.calls.borrow());
        let e = run(&f, "android", "phone", &dir, &json!({"keep_driver": "no"})).expect_err("bool");
        assert!(e.contains("keep_driver"), "{e}");
    }

    #[test]
    fn two_captures_at_once_write_different_temporary_files() {
        let dir = sim_core::scratch::Scratch::short("reset-tmp");
        assert_ne!(temp_path(&dir, "phone"), temp_path(&dir, "phone"));
        // Both captures land whole, whichever renames last.
        std::thread::scope(|s| {
            for _ in 0..4 {
                s.spawn(|| run(&device(), "android", "phone", &dir, &json!({"action": "capture"})).expect("capture"));
            }
        });
        assert!(load(&dir, "phone").is_ok());
        let left: Vec<_> = std::fs::read_dir(&dir).expect("dir").flatten().map(|e| e.file_name()).collect();
        assert_eq!(left, [std::ffi::OsString::from("phone.json")], "no temporary file left");
    }

    #[test]
    fn a_deleted_or_erased_devices_baselines_are_forgotten() {
        let state = sim_core::scratch::Scratch::short("reset-forget");
        let f = device();
        for platform in ["android", "ios"] {
            run(&f, platform, "phone", &state.join("baselines").join(platform), &json!({"action": "capture"})).expect("capture");
        }
        run(&f, "android", "other", &state.join("baselines/android"), &json!({"action": "capture"})).expect("capture");
        forget_in(&state, "phone");
        for platform in ["android", "ios"] {
            assert!(load(&state.join("baselines").join(platform), "phone").is_err(), "{platform}");
        }
        assert!(load(&state.join("baselines/android"), "other").is_ok(), "another device's stays");
        // Nothing recorded, or an id that can't name a record, is nothing to forget.
        assert!(forget_in(&state, "phone").is_empty());
        assert!(forget_in(&state, "../x").is_empty());
        // A record that is there but can't be removed (here a directory in its place) is reported.
        std::fs::create_dir_all(state.join("baselines/ios/stuck.json")).expect("a directory where the record goes");
        let failed = forget_in(&state, "stuck");
        assert_eq!(failed.len(), 1, "{failed:?}");
        assert!(failed[0].starts_with("can't forget stuck's reset baseline ") && failed[0].contains("stuck.json"), "{failed:?}");
    }

    /// #3107 review: a capture whose process died between its write and its rename left a temporary
    /// record; the next capture or load removes it once it is old enough to be no live capture's.
    #[test]
    fn a_crashed_captures_temporary_record_is_swept() {
        let dir = sim_core::scratch::Scratch::short("reset-sweep");
        std::fs::create_dir_all(&dir).expect("dir");
        let old = std::time::SystemTime::now() - Duration::from_secs(3600);
        let stale = dir.join(".phone.123.0.tmp");
        let fresh = dir.join(".phone.124.0.tmp");
        let other = dir.join(".notes.tmp");
        for f in [&stale, &fresh, &other] {
            std::fs::write(f, b"{").expect("write");
        }
        for f in [&stale, &other] {
            std::fs::File::options().write(true).open(f).expect("open").set_modified(old).expect("age it");
        }
        assert!(load(&dir, "phone").is_err(), "no record yet");
        assert!(!stale.exists(), "the stale temporary record went with the load");
        assert!(fresh.exists(), "a recent one may be a live capture's");
        assert!(other.exists(), "a file not named like a temporary record stays");
        std::fs::File::options().write(true).open(&fresh).expect("open").set_modified(old).expect("age it");
        run(&device(), "android", "phone", &dir, &json!({"action": "capture"})).expect("capture");
        assert!(!fresh.exists(), "and with a capture");
        for (name, temp) in [
            (".phone.1.2.tmp", true),
            (".Pixel_9.API.36.77.0.tmp", true),
            (".phone.x.2.tmp", false),
            (".1.2.tmp", false),
            ("phone.1.2.tmp", false),
            (".phone.1.2.json", false),
        ] {
            assert_eq!(is_temp_name(name), temp, "{name}");
        }
    }
}
