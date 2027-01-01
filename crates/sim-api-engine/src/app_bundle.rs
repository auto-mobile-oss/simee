//! `app_export` and `app_import` (#174): one app out of a device and into another, as a bundle
//! (`sim_bundle::app`). Android's files cross adb (`sim_android::files::app`); iOS's are the
//! simulator's containers on the host (`sim_bundle::app_ios`), so the iOS half is a [`Host`]:
//! the plist reads and the three calls only a running simulator answers.

use std::path::Path;

use serde_json::{Value, json};
use sim_android::files::Allow;
use sim_android::{Android, Device};
use sim_bundle::app::{AppInfo, Include};
use sim_bundle::app_ios::{Host, METADATA};
use sim_bundle::{Manifest, Reader, Summary};
use sim_core::platform::Platform;

use crate::params::{need_str, opt_bool};

/// The methods this module answers.
pub const METHODS: &[&str] = &["app_export", "app_import"];

/// `include`: a list of part names, or none for the default.
pub fn include_param(p: &Value, platform: Platform) -> Result<Include, String> {
    let items = match p.get("include") {
        None | Some(Value::Null) => None,
        Some(Value::Array(list)) => Some(
            list.iter().map(|v| v.as_str().map(str::to_owned).ok_or("`include` is a list of part names")).collect::<Result<Vec<_>, _>>()?,
        ),
        Some(_) => return Err("`include` is a list of part names (binary, data, prefs, external)".into()),
    };
    Include::parse(items.as_deref(), platform)
}

/// `prefs` asked for beside `data`: the data part holds the preferences, so no part of its own is
/// written, and the answer says so in `dropped` rather than leaving `prefs` unaccounted for.
pub fn prefs_note(p: &Value, m: &Manifest) -> Option<String> {
    let listed = |name: &str| p.get("include").and_then(Value::as_array).is_some_and(|l| l.iter().any(|v| v.as_str() == Some(name)));
    let has_data = m.app.as_ref().is_some_and(|a| a.part(sim_bundle::app::PartKind::Data).is_some());
    (listed("prefs") && has_data).then(|| "prefs: not a part of its own, the `data` part already holds the preferences".to_owned())
}

fn parts_json(info: &AppInfo) -> Value {
    serde_json::to_value(&info.parts).unwrap_or(Value::Null)
}

/// The answer to `app_export`.
pub fn export_json(
    device: &str,
    to: &str,
    m: &Manifest,
    summary: &Summary,
    left_out: &[String],
    note: Option<String>,
) -> Result<Value, String> {
    let info = m.app.as_ref().ok_or("the export wrote no app")?;
    let mut v = json!({
        "device": device,
        "bundle_id": info.id,
        "to": to,
        "version": info.version,
        "build": info.build,
        "access": info.access,
        "parts": parts_json(info),
        "summary": summary,
        "identity": m.identity,
        "secrets": m.secrets,
        "dropped": m.dropped.iter().cloned().chain(note).collect::<Vec<_>>(),
    });
    if !left_out.is_empty() {
        v["left_out"] = json!(left_out);
    }
    Ok(v)
}

/// The answer to `app_import`.
pub fn import_json(
    device: &str,
    from: &str,
    m: &Manifest,
    applied: &[String],
    skipped: &[String],
    installed: bool,
    uid: Option<u32>,
) -> Value {
    let info = m.app.as_ref();
    let mut v = json!({
        "device": device,
        "bundle_id": info.map(|i| i.id.as_str()),
        "from": from,
        "applied": applied,
        "skipped": skipped,
        "installed": installed,
        "exported_from": m.device.name,
        "version": info.and_then(|i| i.version.as_deref()),
        "build": info.and_then(|i| i.build.as_deref()),
    });
    if let Some(uid) = uid {
        v["uid"] = json!(uid);
    }
    v
}

/// Answers `app_export` or `app_import` for the running Android device `d`.
pub fn android(android: &Android, d: &Device, method: &str, p: &Value) -> Result<Value, String> {
    let adb = d.adb(android)?;
    // `root: true` lets the call run `adb root` (it restarts adbd, dropping the device's forwards).
    let allow = Allow { adb_root: opt_bool(p, "root")?.unwrap_or(false), pm_clear: false, offer_adb_root: true };
    if method == "app_export" {
        let (id, to) = (need_str(p, "bundle_id")?, need_str(p, "to")?);
        let include = include_param(p, Platform::Android)?;
        let source = sim_bundle::Device { name: d.info.name.clone(), form_factor: d.info.form_factor.map(|f| f.as_str().to_owned()) };
        let ex = adb.app_export(source, id, include, allow, Path::new(to), &sim_bundle::Options::default())?;
        return export_json(&d.info.udid, to, &ex.manifest, &ex.summary, &[], prefs_note(p, &ex.manifest));
    }
    let from = need_str(p, "from")?;
    let reader = Reader::open(Path::new(from)).map_err(|e| e.to_string())?;
    let done = adb.app_import(reader, allow)?;
    Ok(import_json(&d.info.udid, from, &done.manifest, &done.applied, &done.skipped, done.installed, done.uid))
}

/// The calls only a running simulator answers, so the host's reads are testable without one.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub trait Control {
    fn install(&self, app: &Path) -> Result<(), String>;
    fn launch(&self, bundle_id: &str) -> Result<(), String>;
    fn terminate(&self, bundle_id: &str) -> Result<(), String>;
}

/// An iOS simulator's host side: containers' metadata and the app's `Info.plist` read with the
/// preference methods' plist decoder, the rest through [`Control`].
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub struct Files<'a>(pub &'a dyn Control);

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn plist(path: &Path) -> Option<crate::prefs::plist::Plist> {
    crate::prefs::plist::decode(&std::fs::read(path).ok()?).ok()
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
impl Host for Files<'_> {
    fn container_id(&self, dir: &Path) -> Option<String> {
        plist(&dir.join(METADATA))?.get("MCMMetadataIdentifier")?.as_str().map(str::to_owned)
    }

    fn entitled_groups(&self, bundle: &Path) -> Vec<String> {
        crate::containers::groups_of(bundle)
    }

    fn version(&self, app: &Path) -> (Option<String>, Option<String>) {
        let Some(info) = plist(&app.join("Info.plist")) else { return (None, None) };
        let text = |key: &str| info.get(key).and_then(|v| v.as_str()).map(str::to_owned);
        (text("CFBundleShortVersionString"), text("CFBundleVersion"))
    }

    fn install(&self, _: &str, app: &Path) -> Result<(), String> {
        self.0.install(app)
    }

    fn ensure_data(&self, _: &str, bundle_id: &str) -> Result<(), String> {
        self.0.launch(bundle_id)?;
        self.0.terminate(bundle_id)
    }

    fn terminate(&self, _: &str, bundle_id: &str) -> Result<(), String> {
        self.0.terminate(bundle_id)
    }
}
