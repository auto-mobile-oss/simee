//! `notifications` and `notifications_watch` on a simulator (#5632, #5630): what the device keeps of
//! its delivered notifications, read from its data directory on the host. Nothing is opened on the
//! screen and a locked device answers too. `simctl` lists none, so there is no stock path.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};
use sim_core::device::DeviceState;
use sim_coresim::Device;
use sim_ios_guest::ios_notifications::{self as store, Delivered, PushRegistration};

use crate::params::app_param;

/// Times a read is tried: the device may be replacing the file.
const TRIES: usize = 3;
const AGAIN: Duration = Duration::from_millis(20);

/// The notifications of the device whose data directory is `data`, newest first.
pub(super) fn read(data: &Path) -> Result<Vec<Delivered>, String> {
    let folder = data.join(store::FOLDER);
    let index = folder.join(store::INDEX);
    let apps = parsed(&index, store::apps)?.ok_or_else(|| format!("{}: the device keeps no notifications there", index.display()))?;
    let mut all = Vec::new();
    for (bundle_id, name) in apps {
        let file = app_folder(&folder, &name)?.join(store::DELIVERED);
        all.extend(parsed(&file, |bytes| store::delivered(&bundle_id, bytes))?.unwrap_or_default());
    }
    store::sort(&mut all);
    Ok(all)
}

/// An app's folder in the store. The index is the device's: a name that is no folder's reaches no other file.
fn app_folder(folder: &Path, name: &str) -> Result<PathBuf, String> {
    if name.contains(['/', '\\']) || name == ".." {
        return Err(format!("{}: `{name}` is no folder's name", folder.join(store::INDEX).display()));
    }
    Ok(folder.join(name))
}

/// `bundle_id`'s registration for pushes on the device whose data directory is `data` (#5631); the
/// device may be shut down. An app with no folder or no file in it never asked for a token.
pub(super) fn push_registration(data: &Path, bundle_id: &str) -> Result<PushRegistration, String> {
    let folder = data.join(store::FOLDER);
    let index = folder.join(store::INDEX);
    // Without the index nothing says who asked: that is unknown, not "never".
    let apps = parsed(&index, store::apps)?.ok_or_else(|| format!("{}: the device keeps no registrations there", index.display()))?;
    let Some((_, name)) = apps.iter().find(|(id, _)| id == bundle_id) else { return Ok(PushRegistration::Never) };
    let file = app_folder(&folder, name)?.join(store::REGISTRATION);
    Ok(parsed(&file, store::registration)?.unwrap_or(PushRegistration::Never))
}

/// `path` as `parse` reads it; `None` where there is no such file: an app that never posted.
fn parsed<T, E: std::fmt::Display>(path: &Path, parse: impl Fn(&[u8]) -> Result<T, E>) -> Result<Option<T>, String> {
    let mut tries = 0;
    loop {
        tries += 1;
        let failed = match std::fs::read(path) {
            Ok(bytes) => match parse(&bytes) {
                Ok(t) => return Ok(Some(t)),
                Err(e) => e.to_string(),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => e.to_string(),
        };
        if tries == TRIES {
            return Err(format!("the device's notifications couldn't be read: {}: {failed}", path.display()));
        }
        std::thread::sleep(AGAIN);
    }
}

/// As `notifications` lists them, one app's with `only`.
fn listed(d: &Device, only: Option<&str>) -> Result<Vec<Value>, String> {
    if d.state() != DeviceState::Booted {
        return Err(format!("{} isn't booted; boot it first", d.info().name));
    }
    let mut all = read(Path::new(&d.data_path()))?;
    all.retain(|n| only.is_none_or(|app| n.bundle_id == app));
    // A device that won't say what its apps are called still has its notifications.
    let apps = if all.is_empty() { Vec::new() } else { d.installed_app_records().unwrap_or_default() };
    let name = |id: &str| {
        let app = apps.iter().find(|a| a.get("CFBundleIdentifier").is_some_and(|a| a == id))?;
        ["CFBundleDisplayName", "CFBundleName"].iter().find_map(|k| app.get(*k)).map(String::as_str).filter(|n| !n.is_empty())
    };
    Ok(all.iter().map(|n| n.to_json(name(&n.bundle_id))).collect())
}

pub(super) fn list(d: &Device, p: &Value) -> Result<Value, String> {
    let all = listed(d, app_param(p))?;
    Ok(json!({"count": all.len(), "notifications": all, "source": "store"}))
}

pub(super) fn watch(d: &Device, p: &Value) -> Result<Value, String> {
    let req = crate::android_app_ops::watch_of(p, app_param(p).map(str::to_owned))?;
    let mut out = crate::android_app_ops::watch_list(|| listed(d, None), &req, crate::android_app_ops::WATCH_POLL)?;
    out["source"] = json!("store");
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_devices_store_is_read_whole_and_newest_first() {
        let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../sim-ios-guest/testdata/ios-notifications/data");
        let all = read(&data).expect("a recorded store");
        assert!(all.len() > 3 && all.is_sorted_by(|a, b| a.posted_ms >= b.posted_ms), "{all:?}");
        let e = read(&data.join("nowhere")).expect_err("no store");
        assert!(e.contains("keeps no notifications there"), "{e}");
    }

    #[test]
    fn a_push_registration_is_the_apps_own() {
        let testdata = Path::new(env!("CARGO_MANIFEST_DIR")).join("../sim-core/testdata");
        let recorded = testdata.join("ios-notifications/data").join(store::FOLDER);
        let index = std::fs::read(recorded.join(store::INDEX)).expect("an index");
        let apps = store::apps(&index).expect("apps");
        let (app, name) = &apps[0];
        let data = sim_core::scratch::Scratch::new("simee-push-registration");
        assert!(push_registration(&data, app).is_err_and(|e| e.contains("keeps no registrations there")));
        let folder = data.join(store::FOLDER);
        std::fs::create_dir_all(folder.join(name)).expect("folder");
        std::fs::write(folder.join(store::INDEX), &index).expect("index");
        assert_eq!(push_registration(&data, app), Ok(PushRegistration::Never), "no file");
        let put = |file: &str| {
            std::fs::copy(testdata.join("ios-push-registration").join(file), folder.join(name).join(store::REGISTRATION)).expect("copy")
        };
        put("ios-27-2-asked.plist");
        assert_eq!(push_registration(&data, app), Ok(PushRegistration::Asked));
        put("ios-26-5-token.plist");
        assert_eq!(push_registration(&data, app), Ok(PushRegistration::Token));
        assert_eq!(push_registration(&data, "com.example.other"), Ok(PushRegistration::Never));
        std::fs::write(folder.join(name).join(store::REGISTRATION), b"half").expect("write");
        assert!(push_registration(&data, app).is_err(), "a file it can't read is unknown");
    }
}
