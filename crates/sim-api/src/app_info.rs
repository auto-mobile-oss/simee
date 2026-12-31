//! `app_info {device, bundle_id}` (#2443): one installed app's version and build, install time,
//! SDK levels, debuggability, signing, entry points and deep links. Two backends (#2428):
//! Android's read the same things (`dumpsys package`, `pm path`, and the base APK's signing block
//! in three small `exec-out` ranges), native over simee's own adb client (no `adb` binary, no adb
//! server; only for a device simee's emu runs), stock through the `adb` binary. iOS's
//! native path finds the app's bundle container on the host by its metadata (a system app's bundle
//! in the runtime root by its `Info.plist`), its stock path asks
//! `xcrun simctl get_app_container`; both then read the same bundle ([`ios_bundle`]). The
//! parsing is `sim_core::app_info`'s, `apk_sign`'s and `codesign`'s. The iOS half is called only
//! on macOS (`ios.rs`) but builds and is tested everywhere.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::params::need_str;
use crate::prefs::plist::Plist;

/// The package `p` names (`bundle_id`, or `package` as `app_export` takes it).
pub(crate) fn package(p: &Value) -> Result<&str, String> {
    match p.get("bundle_id").and_then(Value::as_str) {
        Some(id) => Ok(id),
        None => p.get("package").and_then(Value::as_str).ok_or_else(|| "missing parameter `bundle_id`".to_owned()),
    }
}

/// Android's answer from what `adb` reads, parsed: either path's ([`sim_android::Device::adb_native`]
/// or [`sim_android::Device::adb_stock`]).
pub(crate) fn android(adb: &sim_android::apps::Adb, package: &str) -> Result<Value, String> {
    let sources = adb.app_sources(package)?;
    let pkg = sim_core::app_info::parse_dumpsys_package(&sources.dumpsys, package)
        .ok_or_else(|| format!("`dumpsys package {package}` has no section for it"))?;
    let mut signing = sources.signing_block.as_deref().map(sim_core::apk_sign::signers).unwrap_or_default();
    if signing.scheme.is_none() {
        signing = sim_core::apk_sign::v1_signers(&sources.v1_signatures);
    }
    // Which user is current matters only where there are several (a car, a work profile).
    let user = if pkg.users.len() > 1 { adb.users().ok().and_then(|(_, current)| current) } else { None };
    let mut v = sim_core::app_info::android_json(&pkg, Some(&signing), user);
    v["apk"] = json!(sources.base_apk);
    // As iOS's: UTC, where the device can say what its local time was (#4207).
    let local = [&pkg.first_install_time, &pkg.last_update_time].map(|t| t.as_deref().unwrap_or_default());
    for (key, ms) in ["install_time", "update_time"].into_iter().zip(adb.local_times_ms(&local)) {
        if let Some(ms) = ms {
            v[key] = json!(sim_core::clock::iso8601(ms));
        }
    }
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
pub(crate) fn info_plist(bytes: &[u8]) -> Result<Value, String> {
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

/// The executable `name` (the plist's own `CFBundleExecutable`, so untrusted) in `app`, opened,
/// and its size; or why not: a name with a separator or `..`, or anything but a regular file
/// directly in the bundle (a link, a FIFO or device). Any size opens, a large app's is over
/// 600 MB (#5636), so read it in pieces.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn open_executable(app: &Path, name: &str) -> Result<(std::fs::File, u64), String> {
    let why = |e: String| format!("{}: can't read its executable `{name}`: {e}", app.display());
    if name.is_empty() || name.contains(['/', '\\', '\0']) || name.contains("..") {
        return Err(why("not the name of a file in the bundle".into()));
    }
    let path = app.join(name);
    let regular = |m: std::fs::Metadata| if m.is_file() { Ok(m.len()) } else { Err(why("not a regular file".into())) };
    // Before it is opened: opening a FIFO waits, and a link may lead out of the bundle.
    regular(std::fs::symlink_metadata(&path).map_err(|e| why(e.to_string()))?)?;
    let file = std::fs::File::open(&path).map_err(|e| why(e.to_string()))?;
    let len = regular(file.metadata().map_err(|e| why(e.to_string()))?)?;
    Ok((file, len))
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
    let sig = open_executable(app, &exe).ok().and_then(|(mut file, _)| sim_core::codesign::read_from(&mut file));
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
/// names `bundle_id`. A system app has none (its bundle is in the runtime): [`ios_system_find`]
/// finds those.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn ios_native_find(data_dir: &Path, p: &Value) -> Result<PathBuf, String> {
    let id = need_str(p, "bundle_id")?;
    let container = crate::containers::find_container(&data_dir.join("Containers/Bundle/Application"), id)
        .ok_or_else(|| format!("`{id}` has no bundle container on this device (not installed, or a system app)"))?;
    app_in(&container).ok_or_else(|| format!("{}: no .app in the bundle container", container.display()))
}

/// The directories under a runtime root that hold system apps, in the order searched: the apps
/// (Settings, Safari, Maps) and the system's own (SpringBoard).
const SYSTEM_APP_DIRS: [&str; 2] = ["Applications", "System/Library/CoreServices"];

/// A system app's bundle: the `.app` directly in one of the runtime root's [`SYSTEM_APP_DIRS`]
/// whose `Info.plist` names `bundle_id` (where `simctl get_app_container` finds it too).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn ios_system_find(runtime_root: &Path, bundle_id: &str) -> Option<PathBuf> {
    SYSTEM_APP_DIRS.iter().find_map(|dir| {
        let mut apps: Vec<PathBuf> = std::fs::read_dir(runtime_root.join(dir))
            .ok()?
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|e| e == "app"))
            .collect();
        apps.sort();
        apps.into_iter().find(|app| {
            std::fs::read(app.join("Info.plist"))
                .ok()
                .and_then(|b| info_plist(&b).ok())
                .is_some_and(|info| info["CFBundleIdentifier"].as_str() == Some(bundle_id))
        })
    })
}

/// `app_info`'s native check on iOS: an installed app's bundle container, else a system app's
/// bundle in the runtime root (`None` when the runtime root is unknown).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn ios_app_find(data_dir: &Path, runtime_root: Option<&Path>, p: &Value) -> Result<PathBuf, String> {
    let id = need_str(p, "bundle_id")?;
    match ios_native_find(data_dir, p) {
        Ok(app) => Ok(app),
        Err(e) => runtime_root.and_then(|root| ios_system_find(root, id)).ok_or_else(|| match runtime_root {
            Some(_) => format!("`{id}` is not installed on this device: no bundle container and no system app with that ID"),
            None => e,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A device data directory under a fresh temp dir holding one bundle container (`UUID-1`)
    /// with `Demo.app`: (the data directory, the app).
    fn bundle(tag: &str, info: &Plist, exe: &[u8]) -> (sim_core::scratch::Scratch, PathBuf) {
        let data = sim_core::scratch::Scratch::new(&format!("sim-api-app-info-{tag}"));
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

    /// #5636: a large app's executable is over 512 MiB, its signature behind all of it. The file is
    /// sparse, so it takes no room.
    #[cfg(unix)] // elsewhere the file would fill the disk
    #[test]
    fn an_executable_over_512_mib_answers_with_its_signature() {
        use sim_core::codesign::testing::{code_directory, macho, superblob};
        use std::io::{Seek as _, Write as _};
        let blob = superblob(&[(0, code_directory("com.example.demo", None, 2))]);
        let mut exe = macho(&blob, None);
        // Its one load command says where the signature is.
        let far = 600u32 << 20;
        exe[40..44].copy_from_slice(&far.to_le_bytes());
        let (data, app) = bundle("large", &info(), &exe);
        let mut file = std::fs::OpenOptions::new().write(true).open(app.join("Demo")).expect("open");
        file.seek(std::io::SeekFrom::Start(far.into())).expect("seek");
        file.write_all(&blob).expect("signature");
        let v = ios_bundle(&app, "com.example.demo").expect("answer");
        assert_eq!((v["signing"]["kind"].as_str(), v["signing"]["identifier"].as_str()), (Some("adhoc"), Some("com.example.demo")), "{v}");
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
        assert!(open_executable(&app, "Demo").is_ok());
        for name in ["", "../Demo", "..", "a/../Demo", "/bin/sh", "sub/Demo", "Demo\0"] {
            assert!(open_executable(&app, name).is_err(), "{name:?}");
        }
        // A link out of the bundle, a link inside it, a FIFO, a directory.
        std::os::unix::fs::symlink("/dev/zero", app.join("zero")).expect("link");
        std::os::unix::fs::symlink(app.join("Demo"), app.join("inside")).expect("link");
        std::fs::create_dir(app.join("dir")).expect("dir");
        let fifo = app.join("fifo");
        assert!(std::process::Command::new("mkfifo").arg(&fifo).status().expect("mkfifo").success());
        for name in ["zero", "inside", "dir", "fifo", "missing"] {
            assert!(open_executable(&app, name).is_err(), "{name}");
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

    /// A runtime root holding `apps` (directory, `.app` name, bundle ID) with binary plists.
    fn runtime_root(tag: &str, apps: &[(&str, &str, &str)]) -> sim_core::scratch::Scratch {
        let root = sim_core::scratch::Scratch::new(&format!("sim-api-app-info-root-{tag}"));
        for (dir, name, id) in apps {
            let app = root.join(dir).join(name);
            std::fs::create_dir_all(&app).expect("dirs");
            let exe = name.trim_end_matches(".app");
            let info = Plist::Dict(vec![
                ("CFBundleIdentifier".into(), Plist::String((*id).into())),
                ("CFBundleExecutable".into(), Plist::String(exe.into())),
                ("CFBundleShortVersionString".into(), Plist::String("27.2".into())),
            ]);
            std::fs::write(app.join("Info.plist"), crate::prefs::plist::encode(&info).expect("encode")).expect("info");
            std::fs::write(app.join(exe), b"#!/bin/sh\n").expect("exe");
        }
        root
    }

    #[test]
    fn a_system_app_is_found_in_the_runtime_root() {
        let root = runtime_root(
            "system",
            &[
                ("Applications", "MobileSafari.app", "com.apple.mobilesafari"),
                ("Applications", "Preferences.app", "com.apple.Preferences"),
                ("Applications", "Broken.app", "unused"),
                ("System/Library/CoreServices", "SpringBoard.app", "com.apple.springboard"),
            ],
        );
        std::fs::write(root.join("Applications/Broken.app/Info.plist"), b"garbage").expect("bad plist");
        std::fs::create_dir_all(root.join("Applications/NoPlist.app")).expect("no plist");
        let (data, user_app) = bundle("system", &info(), b"#!/bin/sh\n");
        let find = |id: &str| ios_app_find(&data, Some(&root), &json!({"bundle_id": id}));
        // An installed app still answers from its bundle container.
        assert_eq!(find("com.example.demo").expect("user app"), user_app);
        // A system app answers from the runtime root, in either directory.
        let settings = find("com.apple.Preferences").expect("settings");
        assert_eq!(settings, root.join("Applications/Preferences.app"));
        assert_eq!(find("com.apple.springboard").expect("springboard"), root.join("System/Library/CoreServices/SpringBoard.app"));
        let v = ios_bundle(&settings, "com.apple.Preferences").expect("answer");
        assert_eq!((v["bundle_id"].as_str(), v["version"].as_str()), (Some("com.apple.Preferences"), Some("27.2")));
        assert_eq!(v["signing"]["kind"], "unsigned");
        // IDs match exactly, and an unknown one says it isn't installed.
        let e = find("com.apple.preferences").expect_err("case differs");
        assert!(e.contains("not installed"), "{e}");
        assert!(find("com.example.none").expect_err("absent").contains("no system app"));
        // Without a runtime root, the bundle container's own error.
        let e = ios_app_find(&data, None, &json!({"bundle_id": "com.apple.Preferences"})).expect_err("no root");
        assert!(e.contains("system app"), "{e}");
        assert!(ios_system_find(&root.join("missing"), "com.apple.Preferences").is_none());
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn plist_values_as_json() {
        assert_eq!(plist_json(&Plist::Data(vec![0, 1, 2])), json!("AAEC"));
        assert_eq!(plist_json(&Plist::Integer(i128::from(u64::MAX))), json!(u64::MAX.to_string()));
        assert_eq!(package(&json!({"package": "a.b"})), Ok("a.b"));
        assert!(package(&json!({})).is_err());
    }
}
