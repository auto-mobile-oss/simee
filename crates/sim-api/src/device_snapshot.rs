//! `device_snapshot` (#2511): a running device's state saved under a name and put back later, on
//! Android and iOS; AutoMobile's `deviceSnapshot`. `capture` saves each user app's binary and data
//! (the bundles `app_export` writes) and the device's settings (the rows `reset` captures) in
//! `<simee state>/snapshots/<platform>/<device>/<name>`; `restore` puts the settings that differ
//! back, imports the archives, and starts the app that was in front again. On a stock Android
//! emulator the whole machine is saved instead, by the emulator itself (`kind` vm). What to write
//! back is `sim_core::device_baseline`'s plan. Each platform supplies a [`Source`].

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use sim_core::device_baseline::{self as baseline, Baseline, Keep};
use sim_core::device_snapshot::{AppEntry, Kind, MANIFEST_VERSION, Manifest, archive_path, check_name, is_denied, vm_name};

use crate::device_reset::{Target, read_state};
use crate::params::{opt_bool, str_param};

const MANIFEST: &str = "manifest.json";

/// How long the stock emulator may take to save or load the machine: AutoMobile's default and cap.
const VM_TIMEOUT_S: u64 = 30;
const VM_TIMEOUT_MAX_S: u64 = 1800;

/// The device calls a snapshot needs beyond `reset`'s.
pub(crate) trait Source: Target {
    /// Android's API level, iOS's version.
    fn os(&self) -> Result<String, String>;
    /// Writes `app`'s bundle to `to`, with its binary when it is a user's app, and returns its version.
    fn export(&self, app: &str, binary: bool, to: &Path) -> Result<Option<String>, String>;
    /// Puts the app a bundle holds back.
    fn import(&self, from: &Path) -> Result<(), String>;
    /// The app in front, where the platform can start it again.
    fn front(&self) -> Option<String> {
        None
    }
    fn start(&self, _app: &str) -> Result<(), String> {
        Ok(())
    }
    /// Whether the machine itself can be saved: only the stock Android emulator can.
    fn has_vm(&self) -> bool {
        false
    }
    /// Saves, loads or deletes (`verb`) the whole machine as `name`; back once the device answers.
    fn vm(&self, _verb: &str, _name: &str, _timeout: Duration) -> Result<(), String> {
        Err("an iOS simulator has no snapshot of the whole machine: `kind` data saves its apps and settings".into())
    }
}

/// `device_snapshot`'s parameters.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Request {
    List,
    Capture(Capture),
    Restore { name: String, timeout: Duration },
    Delete { name: String, timeout: Duration },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Capture {
    name: Option<String>,
    /// `None`: every user app.
    apps: Option<Vec<String>>,
    app_data: bool,
    settings: bool,
    /// `None`: vm where the emulator can.
    kind: Option<Kind>,
    strict: bool,
    timeout: Duration,
}

pub(crate) fn params(p: &Value) -> Result<Request, String> {
    let given = |k: &str| p.get(k).is_some_and(|v| !v.is_null());
    let action = str_param(p, "action").unwrap_or("list");
    let takes: &[&str] = match action {
        "list" => &[],
        "capture" => &["name", "apps", "app_data", "settings", "kind", "strict", "timeout_s", "root"],
        "restore" => &["name", "timeout_s", "root"],
        "delete" => &["name", "timeout_s"],
        other => return Err(format!("unknown action `{other}` (capture, restore, list or delete; no action lists)")),
    };
    // A client may send every advertised default: only a value that asks for something is refused.
    let default = [
        ("app_data", json!(true)),
        ("settings", json!(true)),
        ("kind", json!("auto")),
        ("strict", json!(false)),
        ("timeout_s", json!(VM_TIMEOUT_S)),
        ("root", json!(false)),
    ];
    for key in ["name", "apps", "app_data", "settings", "kind", "strict", "timeout_s", "root"] {
        let asks = given(key) && !default.iter().any(|(k, v)| *k == key && p[key] == *v);
        if asks && !takes.contains(&key) {
            return Err(format!("`{key}` doesn't apply to `{action}`"));
        }
    }
    opt_bool(p, "root")?;
    let name = match p.get("name").filter(|v| !v.is_null()) {
        None => None,
        Some(v) => Some(check_name(v.as_str().ok_or("`name` must be a string")?)?.to_owned()),
    };
    let timeout = match p.get("timeout_s").filter(|v| !v.is_null()) {
        None => VM_TIMEOUT_S,
        Some(v) => v
            .as_u64()
            .filter(|s| (1..=VM_TIMEOUT_MAX_S).contains(s))
            .ok_or_else(|| format!("`timeout_s` must be 1 to {VM_TIMEOUT_MAX_S} whole seconds"))?,
    };
    let timeout = Duration::from_secs(timeout);
    let named = || name.clone().ok_or_else(|| format!("missing parameter `name`: the snapshot to {action}"));
    Ok(match action {
        "list" => Request::List,
        "restore" => Request::Restore { name: named()?, timeout },
        "delete" => Request::Delete { name: named()?, timeout },
        _ => {
            let apps = match p.get("apps").filter(|v| !v.is_null()) {
                None => None,
                Some(Value::Array(items)) => {
                    let mut seen = BTreeSet::new();
                    let mut out = Vec::new();
                    for item in items {
                        let app = item
                            .as_str()
                            .map(str::trim)
                            .filter(|a| is_app_id(a))
                            .ok_or_else(|| format!("apps lists app ids, not {item}"))?;
                        if seen.insert(app) {
                            out.push(app.to_owned());
                        }
                    }
                    if out.is_empty() {
                        return Err("`apps` is empty: name at least one app, or give `app_data: false` for the settings alone".into());
                    }
                    Some(out)
                }
                Some(v) => return Err(format!("apps must be a list of app ids, not {v}")),
            };
            let app_data = opt_bool(p, "app_data")?.unwrap_or(true);
            let settings = opt_bool(p, "settings")?.unwrap_or(true);
            let kind = match str_param(p, "kind") {
                None | Some("auto") => None,
                Some("data") => Some(Kind::Data),
                Some("vm") => Some(Kind::Vm),
                Some(other) => return Err(format!("unknown kind `{other}` (auto, data or vm)")),
            };
            if apps.is_some() && !app_data {
                return Err("`apps` names apps to save, and `app_data: false` saves none".into());
            }
            if !app_data && !settings {
                return Err("`app_data: false` and `settings: false` together leave nothing to save".into());
            }
            Request::Capture(Capture { name, apps, app_data, settings, kind, strict: opt_bool(p, "strict")?.unwrap_or(false), timeout })
        }
    })
}

/// An app id that is safe as a file name.
fn is_app_id(id: &str) -> bool {
    !id.is_empty() && !id.starts_with(['.', '-']) && id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// `<simee state>/snapshots/<platform>`.
pub(crate) fn default_dir(platform: &str) -> Result<PathBuf, String> {
    crate::state_dir()
        .map(|d| d.join("snapshots").join(platform))
        .ok_or_else(|| "no state directory: set HOME (LOCALAPPDATA on Windows) or SIMEE_STATE_DIR".to_owned())
}

fn device_dir(dir: &Path, device: &str) -> Result<PathBuf, String> {
    // The same ids that may name a baseline record.
    baseline::file_name(device).map(|_| dir.join(device)).ok_or_else(|| format!("`{device}` can't name a snapshot directory"))
}

/// Drops a deleted device's snapshots, on both platforms (an id names one device).
pub(crate) fn forget(device: &str) {
    let Some(state) = crate::state_dir() else { return };
    for platform in ["android", "ios"] {
        let Ok(dir) = device_dir(&state.join("snapshots").join(platform), device) else { continue };
        if let Err(e) = std::fs::remove_dir_all(&dir)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            sim_core::serve_log::warn("sim_api", &format!("simee: can't remove {device}'s snapshots {}: {e}", dir.display()));
        }
    }
}

fn io(path: &Path) -> impl Fn(std::io::Error) -> String + '_ {
    move |e| format!("{}: {e}", path.display())
}

fn load(dir: &Path, device: &str, name: &str) -> Result<Manifest, String> {
    let path = dir.join(name).join(MANIFEST);
    match std::fs::read_to_string(&path) {
        Ok(text) => Manifest::parse(&text).map_err(|e| format!("{}: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let names: Vec<String> = manifests(dir).into_iter().map(|(n, _)| n).collect();
            let have = if names.is_empty() { "it has none".to_owned() } else { format!("it has {}", names.join(", ")) };
            Err(format!("{device} has no snapshot `{name}`: {have}"))
        }
        Err(e) => Err(io(&path)(e)),
    }
}

/// Every snapshot in a device's directory by name, unreadable ones with why.
fn manifests(dir: &Path) -> Vec<(String, Result<Manifest, String>)> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut out: Vec<_> = entries
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| check_name(n).is_ok())
        .map(|n| {
            let path = dir.join(&n).join(MANIFEST);
            let read = std::fs::read_to_string(&path).map_err(io(&path)).and_then(|t| Manifest::parse(&t));
            (n, read)
        })
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

fn summary(m: &Manifest) -> Value {
    json!({
        "name": m.name, "kind": m.kind.as_str(), "os": m.os, "time_ms": m.time_ms, "foreground": m.foreground,
        "apps": m.apps.iter().map(|a| &a.bundle_id).collect::<Vec<_>>(),
        "settings_rows": m.settings.values().map(|r| r.len()).sum::<usize>(),
    })
}

/// The device's snapshots; needs no running device.
pub(crate) fn list(device: &str, dir: &Path) -> Result<Value, String> {
    let dir = device_dir(dir, device)?;
    let mut total = 0;
    let snapshots: Vec<Value> = manifests(&dir)
        .into_iter()
        .map(|(name, read)| {
            let bytes = crate::methods::path_bytes(&dir.join(&name));
            total += bytes;
            let mut v = read.as_ref().map_or_else(|e| json!({"name": name, "error": e}), summary);
            v["bytes"] = json!(bytes);
            v
        })
        .collect();
    Ok(
        json!({"action": "list", "device": device, "count": snapshots.len(), "total_bytes": total, "snapshots": snapshots, "dir": dir.display().to_string()}),
    )
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

fn ms(t: Instant) -> u64 {
    u64::try_from(t.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// Runs a request that needs the device `t` reaches; its snapshots are under `dir`.
pub(crate) fn run(t: &dyn Source, platform: &str, device: &str, dir: &Path, req: &Request) -> Result<Value, String> {
    match req {
        Request::List => list(device, dir),
        Request::Capture(c) => capture(t, platform, device, &device_dir(dir, device)?, c),
        Request::Restore { name, timeout } => restore(t, platform, device, &device_dir(dir, device)?, name, *timeout),
        Request::Delete { name, timeout } => {
            let dir = device_dir(dir, device)?;
            if is_vm(&dir, name) {
                t.vm("delete", &vm_name(name), *timeout)?;
            }
            delete_files(&dir, device, name)
        }
    }
}

/// Whether deleting `name` needs the device: only the emulator can drop a machine it saved.
pub(crate) fn delete_needs_device(dir: &Path, device: &str, name: &str) -> bool {
    device_dir(dir, device).is_ok_and(|d| is_vm(&d, name))
}

fn is_vm(dir: &Path, name: &str) -> bool {
    std::fs::read_to_string(dir.join(name).join(MANIFEST)).ok().and_then(|t| Manifest::parse(&t).ok()).is_some_and(|m| m.kind == Kind::Vm)
}

/// Deletes a snapshot whose files are all simee's; needs no running device.
pub(crate) fn delete(device: &str, dir: &Path, name: &str) -> Result<Value, String> {
    delete_files(&device_dir(dir, device)?, device, name)
}

fn delete_files(dir: &Path, device: &str, name: &str) -> Result<Value, String> {
    let path = dir.join(name);
    if !path.is_dir() {
        load(dir, device, name)?;
    }
    let bytes = crate::methods::path_bytes(&path);
    std::fs::remove_dir_all(&path).map_err(io(&path))?;
    Ok(json!({"action": "delete", "device": device, "name": name, "deleted": true, "bytes": bytes}))
}

/// A capture's directory until it is whole: removed unless [`Partial::publish`]ed, so a failed
/// capture leaves nothing and its name stays free.
struct Partial(PathBuf);

impl Partial {
    fn new(dir: &Path, name: &str) -> Result<Partial, String> {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        std::fs::create_dir_all(dir).map_err(io(dir))?;
        // A dot can't start a snapshot's name, so `list` never shows it.
        let tmp = dir.join(format!(".{name}.{}.{}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed)));
        std::fs::create_dir(&tmp).map_err(io(&tmp))?;
        Ok(Partial(tmp))
    }

    fn publish(self, to: &Path) -> Result<(), String> {
        std::fs::rename(&self.0, to).map_err(io(to))
    }
}

impl Drop for Partial {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// How old a capture's leftover directory must be before a later capture takes it for a dead process's.
const STALE: Duration = Duration::from_secs(24 * 60 * 60);

fn sweep(dir: &Path) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let partial = entry.file_name().to_str().is_some_and(|n| n.starts_with('.'));
        let stale = entry.metadata().and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|e| e >= STALE));
        if partial && stale {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

fn capture(t: &dyn Source, platform: &str, device: &str, dir: &Path, c: &Capture) -> Result<Value, String> {
    let start = Instant::now();
    let time_ms = now_ms();
    // The next free millisecond, should two captures land on one.
    let unnamed = || (time_ms..).map(|ms| format!("snapshot-{ms}")).find(|n| !dir.join(n).exists()).unwrap_or_default();
    let name = c.name.clone().unwrap_or_else(unnamed);
    let taken = |at: &Path| at.exists().then(|| format!("{device} already has a snapshot `{name}`: delete it first, or use another name"));
    let to = dir.join(&name);
    if let Some(why) = taken(&to) {
        return Err(why);
    }
    // An `apps` list asks for those apps alone, which a whole machine isn't.
    let kind = c.kind.unwrap_or(if t.has_vm() && c.apps.is_none() && c.app_data { Kind::Vm } else { Kind::Data });
    if kind == Kind::Vm && (c.apps.is_some() || !c.app_data) {
        return Err("`kind` vm saves the whole machine: `apps` and `app_data` don't apply to it".into());
    }
    sweep(dir);
    let partial = Partial::new(dir, &name)?;
    let installed = t.apps()?;
    let mut m = Manifest {
        v: MANIFEST_VERSION,
        name: name.clone(),
        device: device.to_owned(),
        platform: platform.to_owned(),
        os: t.os()?,
        kind,
        time_ms,
        apps: Vec::new(),
        installed: installed.iter().cloned().collect(),
        settings: Default::default(),
        foreground: t.front(),
    };
    let (mut failed, mut stopped) = (Vec::new(), BTreeSet::new());
    if kind == Kind::Vm {
        t.vm("save", &vm_name(&name), c.timeout)?;
    } else {
        if c.settings {
            m.settings = read_state(t)?.settings;
        }
        if c.app_data {
            // By default the driver of the automation itself is left out: putting it back would stop it.
            let all: Vec<String> = installed.iter().filter(|a| !baseline::is_automobile_driver(a)).cloned().collect();
            let wanted = c.apps.as_ref().unwrap_or(&all);
            std::fs::create_dir(partial.0.join("apps")).map_err(io(&partial.0))?;
            for app in wanted {
                let rel = format!("apps/{app}.tar");
                let file = archive_path(&partial.0, &rel)?;
                stopped.insert(app.clone());
                let saved = t.export(app, installed.contains(app), &file).and_then(|version| Ok((version, digest_of(&file)?)));
                match saved {
                    Ok((version, digest)) => m.apps.push(AppEntry { bundle_id: app.clone(), version, archive: rel, digest }),
                    Err(error) => {
                        let _ = std::fs::remove_file(&file);
                        failed.push(json!({"app": app, "error": error}));
                    }
                }
            }
            // Saving an app stops it, whether or not it worked: the one in front goes back there.
            let restart = m.foreground.as_ref().filter(|f| stopped.contains(*f)).map(|app| (app, t.start(app)));
            if !failed.is_empty() && (c.strict || m.apps.is_empty()) {
                let why: Vec<String> = failed
                    .iter()
                    .map(|f| format!("{}: {}", f["app"].as_str().unwrap_or("?"), f["error"].as_str().unwrap_or("?")))
                    .collect();
                return Err(format!(
                    "saved {} of {} apps, so nothing was kept{}: {}",
                    m.apps.len(),
                    wanted.len(),
                    if c.strict { " (`strict`)" } else { "; `app_data: false` saves the settings alone" },
                    why.join("; ")
                ));
            }
            if let Some((app, Err(error))) = restart {
                failed.push(json!({"app": app, "error": format!("not started again: {error}")}));
            }
        }
    }
    let manifest = partial.0.join(MANIFEST);
    std::fs::write(&manifest, m.to_json()).map_err(io(&manifest))?;
    // Another capture may have taken the name meanwhile; a rename onto a full directory fails too.
    if let Some(why) = taken(&to) {
        return Err(why);
    }
    partial.publish(&to)?;
    let mut out = summary(&m);
    out["action"] = json!("capture");
    out["device"] = json!(device);
    out["failed"] = json!(failed);
    out["bytes"] = json!(crate::methods::path_bytes(&to));
    out["dir"] = json!(to.display().to_string());
    out["capture_ms"] = json!(ms(start));
    Ok(out)
}

fn digest_of(path: &Path) -> Result<String, String> {
    sim_bundle::hash_file(path).map(|h| format!("blake3:{h}")).map_err(|e| e.to_string())
}

fn restore(t: &dyn Source, platform: &str, device: &str, dir: &Path, name: &str, timeout: Duration) -> Result<Value, String> {
    let start = Instant::now();
    let m = load(dir, device, name)?;
    if m.platform != platform {
        return Err(format!("the snapshot is of an {} device, not an {platform} one", m.platform));
    }
    let answer = |rest: Value| {
        let mut out = json!({"action": "restore", "device": device, "name": name, "kind": m.kind.as_str(), "restore_ms": ms(start)});
        if let (Some(out), Value::Object(rest)) = (out.as_object_mut(), rest) {
            out.extend(rest);
        }
        out
    };
    if m.kind == Kind::Vm {
        t.vm("load", &vm_name(name), timeout)?;
        return Ok(answer(json!({"clean": true, "failed": []})));
    }
    // Every archive is checked before the device is touched.
    let mut archives = Vec::new();
    for app in &m.apps {
        let file = archive_path(&dir.join(name), &app.archive)?;
        let got = digest_of(&file)?;
        if got != app.digest {
            return Err(format!(
                "{}: `{}` is {got}, the manifest says {}: the archive changed since the snapshot, and nothing was restored",
                app.bundle_id, app.archive, app.digest
            ));
        }
        archives.push((&app.bundle_id, file));
    }
    let was = Baseline {
        platform: platform.to_owned(),
        device: device.to_owned(),
        captured_unix: m.time_ms / 1000,
        apps: m.installed.iter().cloned().collect(),
        settings: m.settings.clone(),
    };
    let mut plan = baseline::plan(&was, &read_state(t)?, &Keep { apps: BTreeSet::new(), driver: true });
    plan.put.retain(|r| !is_denied(&r.key));
    plan.delete.retain(|r| !is_denied(&r.key));
    let mut failed = Vec::new();
    let mut step = |what: &str, target: String, r: Result<(), String>| match r {
        Ok(()) => true,
        Err(error) => {
            failed.push(json!({"step": what, "target": target, "error": error}));
            false
        }
    };
    let put = plan.put.iter().filter(|r| step("put", format!("{}/{}", r.namespace, r.key), t.put(&r.namespace, &r.key, &r.value))).count();
    let deleted =
        plan.delete.iter().filter(|r| step("delete", format!("{}/{}", r.namespace, r.key), t.delete(&r.namespace, &r.key))).count();
    let mut apps = Vec::new();
    for (app, file) in archives {
        if step("app", app.clone(), t.import(&file)) {
            apps.push(app);
        }
    }
    let foreground = m.foreground.as_ref().filter(|app| step("start", (*app).clone(), t.start(app)));
    // Neither saved nor there now: a snapshot of some of the apps can't bring them back.
    let missing: Vec<&String> = plan.missing.iter().filter(|a| !m.apps.iter().any(|s| s.bundle_id == **a)).collect();
    Ok(answer(json!({
        "clean": failed.is_empty(), "apps": apps, "settings_put": put, "settings_deleted": deleted, "foreground": foreground,
        "added": plan.uninstall, "missing": missing, "ignored": plan.ignored, "kept_rows": plan.kept_rows, "failed": failed,
    })))
}

/// Android: the apps' bundles over adb, the settings as `reset` reads and writes them, and the
/// stock emulator's console for the whole machine.
pub(crate) struct AndroidSource<'a, P: crate::android_settings_provider::Provider> {
    pub target: crate::device_reset::AndroidTarget<'a, P>,
    pub device: &'a sim_android::Device,
    pub allow: sim_android::files::Allow,
}

impl<P: crate::android_settings_provider::Provider> Target for AndroidSource<'_, P> {
    fn apps(&self) -> Result<BTreeSet<String>, String> {
        self.target.apps()
    }
    fn namespaces(&self) -> &'static [&'static str] {
        self.target.namespaces()
    }
    fn list(&self, namespace: &str) -> Result<baseline::Rows, String> {
        self.target.list(namespace)
    }
    fn uninstall(&self, app: &str) -> Result<(), String> {
        self.target.uninstall(app)
    }
    fn clear(&self, app: &str) -> Result<(), String> {
        self.target.clear(app)
    }
    fn put(&self, namespace: &str, key: &str, value: &str) -> Result<(), String> {
        self.target.put(namespace, key, value)
    }
    fn delete(&self, namespace: &str, key: &str) -> Result<(), String> {
        self.target.delete(namespace, key)
    }
}

const HOME_INTENT: &str = "-a android.intent.action.MAIN -c android.intent.category.HOME";

impl<P: crate::android_settings_provider::Provider> AndroidSource<'_, P> {
    /// Whether `app` is the home screen, which has no launcher activity of its own.
    fn is_home(&self, app: &str) -> bool {
        let resolve = format!("cmd package resolve-activity --brief {HOME_INTENT}");
        self.target
            .adb
            .shell_output(&resolve, Duration::from_secs(10))
            .is_ok_and(|(_, out)| out.lines().any(|l| l.trim().split_once('/').is_some_and(|(package, _)| package == app)))
    }
}

impl<P: crate::android_settings_provider::Provider> Source for AndroidSource<'_, P> {
    fn os(&self) -> Result<String, String> {
        self.target.adb.api_level().map(|l| l.to_string()).map_err(|e| format!("reading the device's API level: {e}"))
    }

    fn export(&self, app: &str, binary: bool, to: &Path) -> Result<Option<String>, String> {
        // Stopped first: a file that changes while it is read fails the export.
        let package = sim_android::apps::package_name(app)?;
        self.target.adb.terminate(package)?;
        let source = sim_bundle::Device {
            name: self.device.info.name.clone(),
            form_factor: self.device.info.form_factor.map(|f| f.as_str().to_owned()),
        };
        let include = sim_bundle::app::Include { binary, data: true, ..Default::default() };
        let ex = self.target.adb.app_export(source, package, include, self.allow, to, &sim_bundle::Options::default())?;
        Ok(ex.manifest.app.and_then(|a| a.version))
    }

    fn import(&self, from: &Path) -> Result<(), String> {
        let open = || sim_bundle::Reader::open(from).map_err(|e| e.to_string());
        let reader = open()?;
        let app = reader.manifest().app.as_ref().map(|a| a.id.clone());
        match self.target.adb.app_import(reader, self.allow) {
            // A newer or differently signed build was installed since; the snapshot replaces the
            // app's data whole, so nothing is kept by updating in place.
            Err(why) if why.contains("VERSION_DOWNGRADE") || why.contains("UPDATE_INCOMPATIBLE") => {
                self.target.adb.uninstall(app.as_deref().ok_or(why)?)?;
                self.target.adb.app_import(open()?, self.allow).map(drop)
            }
            other => other.map(drop),
        }
    }

    fn front(&self) -> Option<String> {
        let app = self.target.adb.foreground_package_if_any().ok().flatten()?;
        // A dialog or a screen with no launcher icon can't be started again by its app's name.
        (self.is_home(&app) || self.target.adb.launcher_activity(&app).is_ok()).then_some(app)
    }

    fn start(&self, app: &str) -> Result<(), String> {
        if self.is_home(app) {
            let (ok, out) = self.target.adb.shell_output(&format!("am start -W {HOME_INTENT}"), Duration::from_secs(20))?;
            return if ok && !out.contains("Error") { Ok(()) } else { Err(format!("showing the home screen: {}", out.trim())) };
        }
        self.target.adb.launch(app, true).map(drop)
    }

    fn has_vm(&self) -> bool {
        self.device.running.as_ref().is_some_and(|r| !r.simee)
    }

    fn vm(&self, verb: &str, name: &str, timeout: Duration) -> Result<(), String> {
        self.device.vm_snapshot(verb, name, timeout)?;
        if verb != "load" {
            return Ok(());
        }
        // A load drops adbd's connection: ready means it answers again.
        let deadline = Instant::now() + timeout;
        loop {
            match self.target.adb.shell_output("getprop sys.boot_completed", Duration::from_secs(5)) {
                Ok((_, out)) if out.trim() == "1" => return Ok(()),
                answer if Instant::now() >= deadline => {
                    let why = answer.err().unwrap_or_else(|| "it isn't booted".to_owned());
                    return Err(format!("the snapshot loaded, but adb didn't reach the device again: {why}"));
                }
                _ => std::thread::sleep(Duration::from_millis(200)),
            }
        }
    }
}

#[cfg(test)]
#[path = "device_snapshot_tests.rs"]
mod tests;
