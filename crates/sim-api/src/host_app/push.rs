//! `host_app_push` (#6468): the app a `host_app` run was given, on an emulator or simulator of the caller's choice.
//!
//! It boots the device when it is off, installs and opens the app, each through the method table, so leases, admission and
//! the physical-device refusals stay theirs. What can be known without the device running (the platform, the OS version,
//! the CPU libraries) is checked first, so nothing boots for an app it can't take. An app there with another signature is
//! refused: replacing it would mean uninstalling it, with its data.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use sim_api_core::Methods;
use sim_core::apk_check::{self, Apk, DeviceFacts};
use sim_core::device::{DeviceInfo, DeviceState};
use sim_core::platform::Platform;

use crate::params::{need_str, opt_bool, str_param};

pub(crate) const METHODS: &[&str] = &["host_app_push"];

pub(crate) fn is_method(method: &str) -> bool {
    METHODS.contains(&method)
}

/// The app to send, read on this host.
enum Kind {
    Android(Vec<Apk>),
    /// What is wrong with the app on an iOS version, if anything.
    Ios(CheckIos),
}

/// The bundle id of the .app at a path, when it runs on an iOS simulator of this version.
type CheckIos = fn(&Path, &str) -> Result<String, String>;

struct App {
    path: PathBuf,
    id: String,
    version: Option<String>,
    kind: Kind,
}

impl App {
    fn read(path: &str, ios: CheckIos) -> Result<App, String> {
        let path = std::path::absolute(path).map_err(|e| format!("{path}: {e}"))?;
        if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("app")) {
            // Any version: which ones it runs on is asked of each device.
            let id = ios(&path, NEWEST)?;
            return Ok(App { path, id, version: None, kind: Kind::Ios(ios) });
        }
        let apks = crate::apk_check::apks(&json!({"path": path}))?;
        let (_, manifest) =
            apk_check::subject(&apks).ok_or_else(|| format!("{}: its AndroidManifest.xml can't be read", path.display()))?;
        let version = manifest.version_name.as_ref().and_then(|v| v.as_ref().ok()).cloned();
        Ok(App { id: manifest.package.clone(), version, path, kind: Kind::Android(apks) })
    }

    fn platform(&self) -> Platform {
        match self.kind {
            Kind::Android(_) => Platform::Android,
            Kind::Ios(_) => Platform::Ios,
        }
    }

    /// Why `device` can't take it, from what is known with the device off.
    fn refused(&self, device: &DeviceInfo) -> Option<String> {
        if device.platform != self.platform() {
            return Some(format!("{} is an {} app and this is an {} device", self.id, self.platform().label(), device.platform.label()));
        }
        if device.physical {
            return Some("host_app_push is for emulators and simulators: a physical device isn't supported yet".into());
        }
        if !device.available {
            return Some("this device can't boot here: its system image or runtime is missing".into());
        }
        match &self.kind {
            Kind::Ios(check) => match ios_version(&device.runtime_id) {
                Some(version) => check(&self.path, &version).err(),
                None => Some("it isn't an iPhone or iPad simulator".into()),
            },
            Kind::Android(apks) => {
                let report = apk_check::check(apks, Some(&image_facts(&device.runtime_id)));
                let fatal = report.findings.iter().filter(|f| f.severity == apk_check::Severity::WillFail);
                let fatal: Vec<&str> = fatal.map(|f| f.message.as_str()).collect();
                (!fatal.is_empty()).then(|| fatal.join("; "))
            }
        }
    }
}

/// A version no app asks more than.
const NEWEST: &str = "999.0";

/// `26.5` of `com.apple.CoreSimulator.SimRuntime.iOS-26-5`; `None` for a watch, a TV or a headset.
fn ios_version(runtime_id: &str) -> Option<String> {
    Some(runtime_id.rsplit('.').next()?.strip_prefix("iOS-")?.replace('-', "."))
}

/// What an AVD's system image says with the device off: `system-images;android-36;google_apis;arm64-v8a`. An API level it
/// doesn't say (a preview's) stays unknown. Libraries for another CPU may run through a translator in the image, which only
/// the running device can say, so an x86_64 image's and an old one's CPUs are left to it.
fn image_facts(runtime_id: &str) -> DeviceFacts {
    let parts: Vec<&str> = runtime_id.split(';').collect();
    let api = parts.get(1).and_then(|p| p.strip_prefix("android-")?.split(['.', '-']).next()?.parse().ok());
    // Since API 34 no arm64 image runs 32-bit code.
    let abis = match (parts.get(3), api) {
        (Some(&"arm64-v8a"), Some(34..)) => vec!["arm64-v8a".to_owned()],
        _ => Vec::new(),
    };
    DeviceFacts { api, abis, page_size: None, installed: None }
}

/// The call's defaults: whether it only asks.
pub(crate) fn dry_run(p: &Value) -> Result<bool, String> {
    Ok(opt_bool(p, "dry_run")?.unwrap_or(false))
}

pub(crate) fn call(s: &mut dyn Methods, p: &Value) -> Result<Value, String> {
    push(s, p, check_ios)
}

fn check_ios(path: &Path, version: &str) -> Result<String, String> {
    sim_hostapp::run::check_app(path, version).map(|app| app.bundle.id).map_err(|e| e.to_string())
}

fn push(s: &mut dyn Methods, p: &Value, ios: CheckIos) -> Result<Value, String> {
    let dry_run = dry_run(p)?;
    let path = need_str(p, "app")?;
    let named = str_param(p, "device");
    if named.is_none() && !dry_run {
        return Err(
            "`host_app_push` needs `device`: an emulator or simulator, by name or id (`dry_run: true` lists those that can take the app)"
                .into(),
        );
    }
    let set = str_param(p, "set");
    // The device before the app: a name that matches nothing is the first thing to say.
    let found = named.map(|name| one(s, name, set)).transpose()?;
    let app = App::read(path, ios)?;
    let devices = match found {
        Some(device) => vec![device],
        None => devices(s, app.platform(), set)?,
    };
    if dry_run {
        let about = json!({"platform": app.platform(), "bundle_id": app.id, "version": app.version});
        let devices: Vec<Value> = devices.iter().map(|d| row(&app, d)).collect();
        return Ok(json!({"dry_run": true, "app": about, "devices": devices}));
    }
    let device = devices.first().ok_or("no such device")?;
    if let Some(why) = app.refused(device) {
        return Err(format!("{} can't take this app: {why}", device.name));
    }
    send(s, &app, device, set)
}

/// The emulators or simulators of this computer; `set` is another iOS device set than the default.
fn devices(s: &mut dyn Methods, platform: Platform, set: Option<&str>) -> Result<Vec<DeviceInfo>, String> {
    let listed = s.call("devices", &in_set(platform, set, json!({"platform": platform, "brief": true})))?;
    serde_json::from_value(listed).map_err(|e| format!("devices: {e}"))
}

/// The device `name` names, whatever its platform.
fn one(s: &mut dyn Methods, name: &str, set: Option<&str>) -> Result<DeviceInfo, String> {
    let mut asked = json!({"device": name});
    if let Some(set) = set {
        asked["set"] = json!(set);
    }
    let (platform, id) = s.resolve(&asked)?;
    devices(s, platform, set)?.into_iter().find(|d| d.udid == id).ok_or_else(|| format!("no device matches `{name}`"))
}

fn in_set(platform: Platform, set: Option<&str>, mut p: Value) -> Value {
    if let (Platform::Ios, Some(set)) = (platform, set) {
        p["set"] = json!(set);
    }
    p
}

fn row(app: &App, d: &DeviceInfo) -> Value {
    let reason = app.refused(d);
    let mut row = json!({"device": d.udid, "name": d.name, "state": d.state, "supported": reason.is_none()});
    if let Some(reason) = reason {
        row["reason"] = json!(reason);
    }
    row
}

/// Boots the device when it is off, installs the app and opens it.
fn send(s: &mut dyn Methods, app: &App, device: &DeviceInfo, set: Option<&str>) -> Result<Value, String> {
    let (id, name) = (&device.udid, &device.name);
    let step = |n, what: String| crate::progress::call_step("push", n, 3, what);
    let on = |p: Value| in_set(device.platform, set, p);
    let boots = device.state != DeviceState::Booted;
    if boots {
        step(0, format!("booting {name}"));
        let booted = s.call("boot", &on(json!({"device": id}))).map_err(|e| format!("{name} didn't boot: {e}"))?;
        if booted["question"].is_object() {
            return Err(format!("{name} didn't boot: {}", booted["question"]["question"].as_str().unwrap_or("boot it first")));
        }
    }
    canceled()?;
    if matches!(app.kind, Kind::Android(_)) {
        // The device's own word on its CPUs, and the signature of the copy it has.
        let checked = s.call("apk_check", &json!({"device": id, "path": app.path}))?;
        let fatal = checked["findings"].as_array().into_iter().flatten().filter(|f| f["severity"] == "will_fail");
        let fatal: Vec<&str> = fatal.filter_map(|f| f["message"].as_str()).collect();
        if !fatal.is_empty() {
            return Err(format!("{name} can't take this app: {}. Nothing was changed on it", fatal.join("; ")));
        }
    }
    step(1, format!("installing {} on {name}", app.id));
    let installed = s.call("install", &on(json!({"device": id, "path": app.path, "if_changed": true})))?;
    canceled()?;
    step(2, format!("opening {} on {name}", app.id));
    let launched = s
        .call("launch", &on(json!({"device": id, "bundle_id": app.id})))
        .map_err(|e| format!("{} is installed on {name} but didn't open: {e}", app.id))?;
    let mut out = json!({
        "device": id,
        "name": name,
        "platform": app.platform(),
        "bundle_id": app.id,
        "booted": boots,
        "installed": installed["skipped"] != true,
        "launched": true,
    });
    if launched["activity"].is_string() {
        out["activity"] = launched["activity"].clone();
    }
    Ok(out)
}

fn canceled() -> Result<(), String> {
    if crate::progress::call_canceled() { Err("canceled: host_app_push stopped".into()) } else { Ok(()) }
}

#[cfg(test)]
#[path = "push_tests.rs"]
mod tests;
