//! `app_info {device, bundle_id}` (#2443): one installed app's version and build, install time,
//! SDK levels, debuggability, signing, entry points and deep links. Two backends (#2428):
//! Android's stock path is adb (`dumpsys package` and the base APK's signing block, read in three
//! small ranges); its native path (the APK read over emu's guest channel) doesn't exist yet. iOS's
//! native path finds the app's bundle container on the host by its metadata, its stock path asks
//! `xcrun simctl get_app_container`; both then read the same bundle ([`ios_bundle`]). The
//! parsing is `sim_core::app_info`'s, `apk_sign`'s and `codesign`'s. The iOS half is called only
//! on macOS (`ios.rs`) but builds and is tested everywhere.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::params::need_str;
use crate::prefs::plist::Plist;

/// Why Android has no native path yet: what `backend: native` answers.
pub(crate) const ANDROID_NATIVE_MISSING: &str =
    "app_info has no native path on Android yet (the APK read over emu's guest channel); use backend stock or auto";

/// The package `p` names (`bundle_id`, or `package` as `app_export` takes it).
pub(crate) fn package(p: &Value) -> Result<&str, String> {
    match p.get("bundle_id").and_then(Value::as_str) {
        Some(id) => Ok(id),
        None => p.get("package").and_then(Value::as_str).ok_or_else(|| "missing parameter `bundle_id`".to_owned()),
    }
}

/// Android's stock path: what adb reads, parsed.
pub(crate) fn android_stock(android: &sim_android::Android, d: &sim_android::Device, package: &str) -> Result<Value, String> {
    let sources = d.adb(android)?.app_sources(package)?;
    let pkg = sim_core::app_info::parse_dumpsys_package(&sources.dumpsys, package)
        .ok_or_else(|| format!("`dumpsys package {package}` has no section for it"))?;
    let signing = sources.signing_block.as_deref().map(sim_core::apk_sign::signers).unwrap_or_default();
    let mut v = sim_core::app_info::android_json(&pkg, Some(&signing));
    v["apk"] = json!(sources.base_apk);
    if let Some(why) = &sources.signing_error {
        v["signing"]["unavailable"] = json!(why);
    }
    Ok(v)
}

/// A property list value as JSON: data as base64, a date as seconds since 2001 (the plist epoch).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn plist_json(v: &Plist) -> Value {
    use base64::Engine as _;
    match v {
        Plist::Bool(b) => json!(b),
        Plist::Integer(n) => i64::try_from(*n).map_or_else(|_| json!(n.to_string()), |n| json!(n)),
        Plist::Real(r) | Plist::Date(r) => json!(r),
        Plist::Real32(r) => json!(f64::from(*r)),
        Plist::Data(d) => json!(base64::engine::general_purpose::STANDARD.encode(d)),
        Plist::String(s) => json!(s),
        Plist::Array(a) => Value::Array(a.iter().map(plist_json).collect()),
        Plist::Dict(entries) => Value::Object(entries.iter().map(|(k, v)| (k.clone(), plist_json(v))).collect()),
        Plist::Other { raw, .. } => json!(raw),
    }
}

/// An `Info.plist`, binary or XML, as JSON.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn info_plist(bytes: &[u8]) -> Result<Value, String> {
    if crate::prefs::plist::is_binary(bytes) {
        return crate::prefs::plist::decode(bytes).map(|p| plist_json(&p));
    }
    std::str::from_utf8(bytes).ok().and_then(sim_core::plist::xml_to_json).ok_or_else(|| "not a property list".to_owned())
}

/// The `.app` in a bundle container.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn app_in(container: &Path) -> Option<PathBuf> {
    std::fs::read_dir(container).ok()?.flatten().map(|e| e.path()).find(|p| p.extension().is_some_and(|e| e == "app"))
}

/// The most of an app's executable read: a signature sits in its load commands and at its tail,
/// and a real executable is far smaller.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
const MAX_EXECUTABLE: u64 = 512 << 20;

/// The bytes of the executable `name` (the plist's own `CFBundleExecutable`, so untrusted) in
/// `app`. `None` for a name with a separator or `..`, anything but a regular file directly in the
/// bundle (a link, a FIFO or device), or one over [`MAX_EXECUTABLE`]; the read is capped too.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn read_executable(app: &Path, name: &str) -> Option<Vec<u8>> {
    use std::io::Read as _;
    if name.is_empty() || name.contains(['/', '\\', '\0']) || name.contains("..") {
        return None;
    }
    let path = app.join(name);
    if !std::fs::symlink_metadata(&path).ok()?.file_type().is_file() {
        return None;
    }
    let file = std::fs::File::open(&path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > MAX_EXECUTABLE {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(MAX_EXECUTABLE).read_to_end(&mut bytes).ok()?;
    Some(bytes)
}

/// The iOS answer for the app bundle at `app` (a `.app` directory on the host): its
/// `Info.plist`, its executable's signature and entitlements, and the bundle's modification time
/// as its install time. `bundle_id` is checked against the plist's.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn ios_bundle(app: &Path, bundle_id: &str) -> Result<Value, String> {
    let bytes = std::fs::read(app.join("Info.plist")).map_err(|e| format!("{}: no Info.plist: {e}", app.display()))?;
    let info = info_plist(&bytes).map_err(|e| format!("{}/Info.plist: {e}", app.display()))?;
    if let Some(id) = info["CFBundleIdentifier"].as_str()
        && id != bundle_id
    {
        return Err(format!("{} is `{id}`, not `{bundle_id}`", app.display()));
    }
    let exe = info["CFBundleExecutable"]
        .as_str()
        .map(str::to_owned)
        .or_else(|| Some(app.file_stem()?.to_string_lossy().into_owned()))
        .ok_or("no executable name")?;
    let sig = read_executable(app, &exe).and_then(|b| sim_core::codesign::read(&b));
    let installed = std::fs::metadata(app)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64);
    let mut v = sim_core::app_info::ios_json(&info, sig.as_ref(), installed);
    v["bundle_id"] = json!(bundle_id);
    Ok(v)
}

/// iOS's native check: the bundle container under the device's data directory whose metadata
/// names `bundle_id`. A system app has none (its bundle is in the runtime): stock finds those.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn ios_native_find(data_dir: &Path, p: &Value) -> Result<PathBuf, String> {
    let id = need_str(p, "bundle_id")?;
    let container = crate::db::find_container(&data_dir.join("Containers/Bundle/Application"), id)
        .ok_or_else(|| format!("`{id}` has no bundle container on this device (not installed, or a system app)"))?;
    app_in(&container).ok_or_else(|| format!("{}: no .app in the bundle container", container.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A device data directory under a fresh temp dir holding one bundle container (`UUID-1`)
    /// with `Demo.app`: (the data directory, the app).
    fn bundle(tag: &str, info: &Plist, exe: &[u8]) -> (PathBuf, PathBuf) {
        let data = std::env::temp_dir().join(format!("sim-api-app-info-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        let container = data.join("Containers/Bundle/Application/UUID-1");
        let app = container.join("Demo.app");
        std::fs::create_dir_all(&app).expect("dirs");
        std::fs::write(app.join("Info.plist"), crate::prefs::plist::encode(info).expect("encode")).expect("info");
        std::fs::write(app.join("Demo"), exe).expect("exe");
        let meta = Plist::Dict(vec![("MCMMetadataIdentifier".into(), Plist::String("com.example.demo".into()))]);
        std::fs::write(container.join(sim_bundle::app_ios::METADATA), crate::prefs::plist::encode(&meta).expect("meta")).expect("metadata");
        (data, app)
    }

    fn info() -> Plist {
        let s = |v: &str| Plist::String(v.into());
        Plist::Dict(vec![
            ("CFBundleIdentifier".into(), s("com.example.demo")),
            ("CFBundleExecutable".into(), s("Demo")),
            ("CFBundleShortVersionString".into(), s("1.2")),
            ("CFBundleVersion".into(), s("45")),
            (
                "CFBundleURLTypes".into(),
                Plist::Array(vec![Plist::Dict(vec![("CFBundleURLSchemes".into(), Plist::Array(vec![s("demo")]))])]),
            ),
        ])
    }

    #[test]
    fn a_bundle_on_the_host_answers_with_its_plist_and_signature() {
        use sim_core::codesign::testing::{code_directory, entitlements, macho, superblob};
        let ent = r#"<?xml version="1.0"?><plist version="1.0"><dict><key>get-task-allow</key><true/></dict></plist>"#;
        let exe = macho(&superblob(&[(0, code_directory("com.example.demo", None, 2)), (5, entitlements(ent))]), None);
        let (data, app_dir) = bundle("host", &info(), &exe);
        let app = ios_native_find(&data, &json!({"bundle_id": "com.example.demo"})).expect("found");
        assert_eq!(app, app_dir);
        let v = ios_bundle(&app, "com.example.demo").expect("answer");
        assert_eq!((v["version"].as_str(), v["build"].as_str()), (Some("1.2"), Some("45")));
        assert_eq!(v["deep_links"], json!(["demo://"]));
        assert_eq!(v["debuggable"], true);
        assert_eq!(v["signing"]["kind"], "adhoc");
        assert_eq!(v["signing"]["identifier"], "com.example.demo");
        assert!(v["install_time"].as_str().is_some_and(|t| t.ends_with('Z')), "{v}");
        let e = ios_bundle(&app, "com.other").expect_err("wrong app");
        assert!(e.contains("not `com.other`"), "{e}");
        let e = ios_native_find(&data, &json!({"bundle_id": "com.apple.mobilesafari"})).expect_err("system app");
        assert!(e.contains("system app"), "{e}");
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn an_xml_info_plist_and_an_unsigned_executable() {
        let (data, app) = bundle("xml", &info(), b"#!/bin/sh\n");
        std::fs::write(
            app.join("Info.plist"),
            r#"<?xml version="1.0"?><plist version="1.0"><dict><key>CFBundleIdentifier</key><string>com.example.demo</string>
            <key>CFBundleShortVersionString</key><string>2.0</string></dict></plist>"#,
        )
        .expect("xml");
        let v = ios_bundle(&app, "com.example.demo").expect("answer");
        assert_eq!(v["version"], "2.0");
        assert_eq!(v["signing"]["kind"], "unsigned");
        std::fs::write(app.join("Info.plist"), b"garbage").expect("bad");
        assert!(ios_bundle(&app, "com.example.demo").expect_err("bad plist").contains("Info.plist"));
        let _ = std::fs::remove_dir_all(&data);
    }

    #[cfg(unix)]
    #[test]
    fn a_hostile_executable_name_is_not_read() {
        use sim_core::codesign::testing::{code_directory, macho, superblob};
        let exe = macho(&superblob(&[(0, code_directory("com.example.demo", None, 2))]), None);
        let (data, app) = bundle("hostile", &info(), &exe);
        assert!(read_executable(&app, "Demo").is_some());
        for name in ["", "../Demo", "..", "a/../Demo", "/bin/sh", "sub/Demo", "Demo\0"] {
            assert!(read_executable(&app, name).is_none(), "{name:?}");
        }
        // A link out of the bundle, a link inside it, a FIFO, a directory.
        std::os::unix::fs::symlink("/dev/zero", app.join("zero")).expect("link");
        std::os::unix::fs::symlink(app.join("Demo"), app.join("inside")).expect("link");
        std::fs::create_dir(app.join("dir")).expect("dir");
        let fifo = app.join("fifo");
        assert!(std::process::Command::new("mkfifo").arg(&fifo).status().expect("mkfifo").success());
        for name in ["zero", "inside", "dir", "fifo", "missing"] {
            assert!(read_executable(&app, name).is_none(), "{name}");
        }
        // Through ios_bundle: a hostile name answers unsigned and returns at once.
        for name in ["zero", "fifo", "../../etc/passwd"] {
            let hostile = Plist::Dict(vec![
                ("CFBundleIdentifier".into(), Plist::String("com.example.demo".into())),
                ("CFBundleExecutable".into(), Plist::String(name.into())),
            ]);
            std::fs::write(app.join("Info.plist"), crate::prefs::plist::encode(&hostile).expect("encode")).expect("info");
            let v = ios_bundle(&app, "com.example.demo").expect("answer");
            assert_eq!(v["signing"]["kind"], "unsigned", "{name}");
        }
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn plist_values_as_json() {
        assert_eq!(plist_json(&Plist::Data(vec![0, 1, 2])), json!("AAEC"));
        assert_eq!(plist_json(&Plist::Integer(i128::from(u64::MAX))), json!(u64::MAX.to_string()));
        assert_eq!(package(&json!({"package": "a.b"})), Ok("a.b"));
        assert!(package(&json!({})).is_err());
    }
}
