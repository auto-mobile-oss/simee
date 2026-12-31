//! `install {if_changed, reset_data}` (#3051) on the host: the build's identity read from its
//! files, the device's side read, `sim_core::install_identity`'s verdict, the per-device record of
//! what simee installed (Android) kept under the state directory with a file lock around each
//! read-modify-write, and the app's data cleared on request (`pm clear`; iOS: its data container
//! emptied, as `clear_container` empties one). `android.rs` and `ios.rs` call it around their
//! install.

use std::io::{Read as _, Seek as _, Write as _};
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use sim_core::install_identity::{self as identity, Installed, OnDevice, Record, Verdict};

use crate::params::opt_bool;

/// `if_changed` and `reset_data`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Options {
    pub if_changed: bool,
    pub reset_data: bool,
}

impl Options {
    pub(crate) fn read(p: &Value) -> Result<Self, String> {
        Ok(Self { if_changed: opt_bool(p, "if_changed")?.unwrap_or(false), reset_data: opt_bool(p, "reset_data")?.unwrap_or(false) })
    }

    fn any(self) -> bool {
        self.if_changed || self.reset_data
    }
}

/// The answer when the device already has the build.
fn skipped(bundle_id: &str, reason: &str, reset_data: bool) -> Value {
    json!({"skipped": true, "reason": reason, "bundle_id": bundle_id, "reset_data": reset_data})
}

/// `answer` (the install's) with what `if_changed` decided, as an object.
fn installed(answer: Value, bundle_id: &str, reason: Option<&str>, reset_data: bool) -> Value {
    let mut v = if answer.is_object() { answer } else { json!({}) };
    v["skipped"] = json!(false);
    if let Some(reason) = reason {
        v["reason"] = json!(reason);
    }
    v["bundle_id"] = json!(bundle_id);
    v["reset_data"] = json!(reset_data);
    v
}

/// Reads a whole file of a build, naming it in the error.
fn read(path: &Path) -> Result<Vec<u8>, String> {
    std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))
}

/// An Android build's package and digest: the package from the first APK's manifest, the digest
/// over every APK's SHA-256 in the order given (one file in memory at a time).
pub(crate) fn android_build(files: &[PathBuf]) -> Result<(String, String), String> {
    let mut package = None;
    let mut hashes = Vec::with_capacity(files.len());
    for (i, file) in files.iter().enumerate() {
        if file.extension().is_some_and(|e| e.eq_ignore_ascii_case("aab") || e.eq_ignore_ascii_case("apks")) {
            return Err("`if_changed` and `reset_data` take .apk files (an .aab or .apks installs the splits bundletool picks)".into());
        }
        let bytes = read(file)?;
        if i == 0 {
            package = identity::apk_package(&bytes);
        }
        hashes.push(identity::digest(&[("apk", &bytes)]));
    }
    let package = package.ok_or_else(|| {
        format!("{}: no package name in its AndroidManifest.xml", files.first().map_or_else(String::new, |f| f.display().to_string()))
    })?;
    sim_android::apps::package_name(&package)?;
    let parts: Vec<(&str, &[u8])> = hashes.iter().map(|h| ("apk", h.as_bytes())).collect();
    Ok((package, identity::digest(&parts)))
}

/// An iOS bundle's id and digest. A signed bundle's is its `Info.plist`, its executable and
/// `_CodeSignature/CodeResources` (which hashes every other file). An unsigned bundle has no seal
/// to stand for the rest, so its digest is every file's ([`every_file`]): a rebuild that changes
/// only a resource, a framework or `<App>.debug.dylib` is a new build.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn ios_build(app: &Path) -> Result<(String, String), String> {
    let plist = read(&app.join("Info.plist"))?;
    let info = crate::app_info::info_plist(&plist).map_err(|e| format!("{}/Info.plist: {e}", app.display()))?;
    let id = info["CFBundleIdentifier"].as_str().ok_or_else(|| format!("{}/Info.plist has no CFBundleIdentifier", app.display()))?;
    let exe = info["CFBundleExecutable"].as_str().ok_or_else(|| format!("{}/Info.plist has no CFBundleExecutable", app.display()))?;
    let (mut binary, len) = crate::app_info::open_executable(app, exe)?;
    let seal_path = app.join("_CodeSignature/CodeResources");
    let seal = match std::fs::read(&seal_path) {
        Ok(seal) => seal,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((id.to_owned(), every_file(app)?)),
        Err(e) => return Err(format!("{}: {e}", seal_path.display())),
    };
    let mut digest = identity::Hasher::default();
    digest.part("Info.plist", &plist);
    digest.part_from("executable", len, &mut binary).map_err(|e| format!("{}: {e}", app.join(exe).display()))?;
    digest.part("CodeResources", &seal);
    Ok((id.to_owned(), digest.finish()))
}

/// The digest of every file under `dir`: each one's path relative to `dir` (`/`-separated, sorted)
/// with its contents' SHA-256, a link with its target (never followed), a piece of one file in
/// memory at a time.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn every_file(dir: &Path) -> Result<String, String> {
    let mut files = Vec::new();
    let mut pending = vec![(dir.to_path_buf(), String::new())];
    while let Some((at, rel)) = pending.pop() {
        for entry in std::fs::read_dir(&at).map_err(|e| format!("{}: {e}", at.display()))? {
            let entry = entry.map_err(|e| format!("{}: {e}", at.display()))?;
            let name = format!("{rel}{}", entry.file_name().to_string_lossy());
            let kind = entry.file_type().map_err(|e| format!("{}: {e}", entry.path().display()))?;
            if kind.is_dir() {
                pending.push((entry.path(), format!("{name}/")));
            } else if kind.is_symlink() {
                let target = std::fs::read_link(entry.path()).map_err(|e| format!("{}: {e}", entry.path().display()))?;
                files.push((format!("link {name}"), identity::digest(&[("target", target.to_string_lossy().as_bytes())])));
            } else {
                let named = |e: std::io::Error| format!("{}: {e}", entry.path().display());
                let mut file = std::fs::File::open(entry.path()).map_err(named)?;
                let mut digest = identity::Hasher::default();
                digest.part_from("file", file.metadata().map_err(named)?.len(), &mut file).map_err(named)?;
                files.push((format!("file {name}"), digest.finish()));
            }
        }
    }
    files.sort();
    let parts: Vec<(&str, &[u8])> = files.iter().map(|(name, hash)| (name.as_str(), hash.as_bytes())).collect();
    Ok(identity::digest(&parts))
}

/// The record file of `device`, under the state directory.
fn record_file(device: &str) -> Result<PathBuf, String> {
    let state = crate::state_dir().ok_or("no simee state directory (set SIMEE_STATE_DIR)")?;
    Ok(identity::record_path(&state, device))
}

/// The record at `path` of `package`, if any.
fn recorded(path: &Path, package: &str) -> Result<Option<Installed>, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    Ok(Record::parse(&text).apps.remove(package))
}

/// Records in the file at `path` that simee installed `entry` as `package`, under the file's lock,
/// so two installs on one device don't lose each other's entry.
fn record(path: &Path, package: &str, entry: Installed) -> Result<(), String> {
    let fail = |e: std::io::Error| format!("{}: {e}", path.display());
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(fail)?;
    }
    let mut file = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(path).map_err(fail)?;
    file.lock().map_err(fail)?;
    let mut text = String::new();
    file.read_to_string(&mut text).map_err(fail)?;
    let mut rec = Record::parse(&text);
    rec.apps.insert(package.to_owned(), entry);
    file.set_len(0).map_err(fail)?;
    file.rewind().map_err(fail)?;
    file.write_all(rec.to_text().as_bytes()).map_err(fail)
}

/// What the Android device has of `package` now: `None` when it isn't installed, else its marker
/// (`identity::android_marker`).
fn android_now(adb: &sim_android::apps::Adb, package: &str) -> Result<Option<Option<String>>, String> {
    let (_, text) = adb.shell_output(&format!("dumpsys package {package}"), adb.deadlines.query)?;
    Ok(identity::android_marker(&text, package))
}

/// `install`'s Android half of `if_changed`/`reset_data`, read before the install runs.
pub(crate) struct Android {
    options: Options,
    package: String,
    digest: String,
    reason: Option<String>,
    /// A plain install (neither option): only its record is kept (#4203), so a later `if_changed`
    /// can skip. It never changes the answer or fails the install.
    record_only: bool,
}

impl Android {
    /// The build's identity when `if_changed` or `reset_data` is set (which refuse an `.aab` and
    /// another `user`); an `existing` package has no build, so it takes `reset_data` alone (#5513). With neither, the identity of an install simee can record
    /// (APKs of user 0 with a readable package), else `None`.
    pub(crate) fn read(p: &Value, files: &[PathBuf], existing: Option<&str>, user: bool) -> Result<Option<Self>, String> {
        let options = Options::read(p)?;
        if !options.any() {
            if existing.is_some() || user {
                return Ok(None);
            }
            return Ok(android_build(files).ok().map(|(package, digest)| Self {
                options: Options { if_changed: true, reset_data: false },
                package,
                digest,
                reason: None,
                record_only: true,
            }));
        }
        if existing.is_some() && options.if_changed {
            return Err("`if_changed` compares an app's files (`path`), which `existing` has none of".into());
        }
        if user {
            return Err("`if_changed` and `reset_data` act on user 0 (its install and its data): leave out `user`".into());
        }
        if let Some(package) = existing {
            return Ok(Some(Self { options, package: package.to_owned(), digest: String::new(), reason: None, record_only: false }));
        }
        let (package, digest) = android_build(files)?;
        Ok(Some(Self { options, package, digest, reason: None, record_only: false }))
    }

    /// The answer when the device already has this build (its data cleared first with
    /// `reset_data`), or `None` to install.
    pub(crate) fn skip(&mut self, adb: &sim_android::apps::Adb, device: &str) -> Result<Option<Value>, String> {
        if !self.options.if_changed || self.record_only {
            return Ok(None);
        }
        let now = android_now(adb, &self.package)?;
        let on_device = now.as_ref().map(|marker| OnDevice { digest: None, marker: marker.as_deref() });
        match identity::decide(&self.digest, on_device, recorded(&record_file(device)?, &self.package)?.as_ref()) {
            Verdict::Install(why) => {
                self.reason = Some(why);
                Ok(None)
            }
            Verdict::Skip(why) => {
                if self.options.reset_data {
                    self.reset(adb)?;
                }
                Ok(Some(skipped(&self.package, &why, self.options.reset_data)))
            }
        }
    }

    fn reset(&self, adb: &sim_android::apps::Adb) -> Result<(), String> {
        let allow = sim_android::files::Allow { adb_root: false, pm_clear: true, offer_adb_root: false };
        adb.clear_container(&format!("data/user/0/{}", self.package), allow)
    }

    /// After the install: the record of what was installed (with `if_changed`), the data cleared
    /// (with `reset_data`: `adb install -r` keeps it), and the answer.
    pub(crate) fn after(self, adb: &sim_android::apps::Adb, device: &str, answer: Value) -> Result<Value, String> {
        if self.options.if_changed {
            let recorded = android_now(adb, &self.package).and_then(|now| {
                record(&record_file(device)?, &self.package, Installed { digest: self.digest.clone(), marker: now.flatten() })
            });
            // A plain install already succeeded: a record that can't be kept costs only the next skip.
            if !self.record_only {
                recorded?;
            }
        }
        if self.record_only {
            return Ok(answer);
        }
        if self.options.reset_data {
            self.reset(adb)?;
        }
        Ok(installed(answer, &self.package, self.reason.as_deref(), self.options.reset_data))
    }
}

/// `install`'s iOS half of `if_changed`/`reset_data`: the bundle given against the one installed
/// under the device's data directory, read before the install runs.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) struct Ios {
    options: Options,
    pub(crate) bundle_id: String,
    digest: String,
    reason: Option<String>,
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
impl Ios {
    /// `None` when neither option is set.
    pub(crate) fn read(p: &Value, app: &Path) -> Result<Option<Self>, String> {
        let options = Options::read(p)?;
        if !options.any() {
            return Ok(None);
        }
        let (bundle_id, digest) = ios_build(app)?;
        Ok(Some(Self { options, bundle_id, digest, reason: None }))
    }

    /// The installed bundle's digest, `None` when the app has no bundle container there.
    fn installed_digest(&self, data: &Path) -> Result<Option<String>, String> {
        let Ok(app) = crate::app_info::ios_native_find(data, &json!({"bundle_id": self.bundle_id})) else { return Ok(None) };
        ios_build(&app).map(|(_, digest)| Some(digest))
    }

    /// The skip's answer (after `terminate_and_clear` with `reset_data`), or `None` to install.
    pub(crate) fn skip(&mut self, data: &Path, terminate: impl Fn(&str)) -> Result<Option<Value>, String> {
        if !self.options.if_changed {
            return Ok(None);
        }
        let now = self.installed_digest(data)?;
        let on_device = now.as_deref().map(|d| OnDevice { digest: Some(d), marker: None });
        match identity::decide(&self.digest, on_device, None) {
            Verdict::Install(why) => {
                self.reason = Some(why);
                Ok(None)
            }
            Verdict::Skip(why) => {
                if self.options.reset_data {
                    terminate(&self.bundle_id);
                    clear_ios_data(data, &self.bundle_id)?;
                }
                Ok(Some(skipped(&self.bundle_id, &why, self.options.reset_data)))
            }
        }
    }

    /// After the install: the data cleared (with `reset_data`) and the answer.
    pub(crate) fn after(self, data: &Path, terminate: impl Fn(&str)) -> Result<Value, String> {
        if self.options.reset_data {
            terminate(&self.bundle_id);
            clear_ios_data(data, &self.bundle_id)?;
        }
        Ok(installed(Value::Null, &self.bundle_id, self.reason.as_deref(), self.options.reset_data))
    }
}

/// `install {existing, reset_data}` on iOS (#5513): the installed app stopped and its data cleared, nothing installed.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn reset_ios(data: &Path, bundle_id: &str, terminate: impl Fn(&str)) -> Result<Value, String> {
    terminate(bundle_id);
    clear_ios_data(data, bundle_id)?;
    Ok(installed(json!({"existing": bundle_id}), bundle_id, None, true))
}

/// Empties the data container of `bundle_id` under the device's data directory `data`: what its
/// top-level directories (`Documents`, `Library`, `tmp`, `SystemData`) hold, and any other file,
/// keeping those directories and the container's metadata, so the app finds the layout a fresh
/// install gives it. No container is nothing to clear.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn clear_ios_data(data: &Path, bundle_id: &str) -> Result<(), String> {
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
        if top.file_name() == sim_bundle::app_ios::METADATA {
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

/// An APK-shaped file declaring `package`, with `extra` as another entry (tests here and in `android.rs`).
#[cfg(test)]
pub(crate) fn test_apk(package: &str, extra: &[u8]) -> Vec<u8> {
    // The smallest manifest `apk_package` reads: a UTF-8 pool and `<manifest package=…>`.
    let strings = ["manifest", "package", package];
    let mut data = Vec::new();
    let mut offsets = Vec::new();
    for s in strings {
        offsets.push(data.len() as u32);
        data.extend([s.len() as u8, s.len() as u8]);
        data.extend_from_slice(s.as_bytes());
        data.push(0);
    }
    while data.len() % 4 != 0 {
        data.push(0);
    }
    let start = 28 + 12u32;
    let mut pool = [1u16.to_le_bytes(), 28u16.to_le_bytes()].concat();
    pool.extend((start + data.len() as u32).to_le_bytes());
    for w in [3u32, 0, 1 << 8, start, 0] {
        pool.extend(w.to_le_bytes());
    }
    offsets.iter().for_each(|o| pool.extend(o.to_le_bytes()));
    pool.extend(&data);
    let mut el = [0x0102u16.to_le_bytes(), 16u16.to_le_bytes()].concat();
    el.extend(56u32.to_le_bytes());
    for w in [1u32, u32::MAX, u32::MAX, 0] {
        el.extend(w.to_le_bytes());
    }
    for h in [20u16, 20, 1, 0, 0, 0] {
        el.extend(h.to_le_bytes());
    }
    for w in [u32::MAX, 1, 2] {
        el.extend(w.to_le_bytes());
    }
    el.extend([8, 0, 0, 3]);
    el.extend(2u32.to_le_bytes());
    let mut xml = [3u16.to_le_bytes(), 8u16.to_le_bytes()].concat();
    xml.extend(((8 + pool.len() + el.len()) as u32).to_le_bytes());
    xml.extend(pool);
    xml.extend(el);
    sim_core::apk_sign::testing::zip(&[("AndroidManifest.xml", &xml, true), ("classes.dex", extra, false)])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_android_build_is_its_package_and_every_apks_bytes() {
        let dir = sim_core::scratch::Scratch::new("install-check");
        let (base, split) = (dir.path().join("base.apk"), dir.path().join("split.apk"));
        std::fs::write(&base, test_apk("com.example.app", b"one")).expect("base");
        std::fs::write(&split, b"split").expect("split");
        let (package, one) = android_build(std::slice::from_ref(&base)).expect("build");
        assert_eq!(package, "com.example.app");
        let (_, with_split) = android_build(&[base.clone(), split.clone()]).expect("splits");
        assert_ne!(one, with_split, "a split is part of the build");
        std::fs::write(&base, test_apk("com.example.app", b"two")).expect("rebuilt");
        assert_ne!(android_build(std::slice::from_ref(&base)).expect("rebuilt").1, one, "a rebuild with the same package");
        let aab = dir.path().join("app.aab");
        std::fs::write(&aab, b"x").expect("aab");
        assert!(android_build(&[aab]).expect_err("aab").contains(".apk"));
        assert!(android_build(&[split]).expect_err("no manifest").contains("no package name"));
    }

    #[test]
    fn an_ios_build_is_its_plist_executable_and_seal() {
        let dir = sim_core::scratch::Scratch::new("install-check-ios");
        let app = dir.path().join("Demo.app");
        std::fs::create_dir_all(app.join("_CodeSignature")).expect("dirs");
        let plist = r#"<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict>
            <key>CFBundleIdentifier</key><string>com.example.demo</string>
            <key>CFBundleExecutable</key><string>Demo</string></dict></plist>"#;
        std::fs::write(app.join("Info.plist"), plist).expect("plist");
        std::fs::write(app.join("Demo"), b"exe").expect("exe");
        let (id, unsigned) = ios_build(&app).expect("unsigned");
        assert_eq!(id, "com.example.demo");
        std::fs::write(app.join("_CodeSignature/CodeResources"), b"seal").expect("seal");
        let (_, sealed) = ios_build(&app).expect("sealed");
        assert_ne!(unsigned, sealed, "the seal names every other file");
        let whole = identity::digest(&[("Info.plist", plist.as_bytes()), ("executable", b"exe"), ("CodeResources", b"seal")]);
        assert_eq!(sealed, whole, "read in pieces or whole, the identity is the same, so records stay good");
        std::fs::write(app.join("Demo"), b"exe2").expect("rebuilt");
        assert_ne!(ios_build(&app).expect("rebuilt").1, sealed);
        std::fs::write(app.join("Demo"), b"exe").expect("back");
        assert_eq!(ios_build(&app).expect("same").1, sealed, "the same bytes are the same build");
        std::fs::remove_file(app.join("Demo")).expect("rm");
        assert!(ios_build(&app).expect_err("no executable").contains("executable"));
    }

    /// #5636: signed or not, an app with an executable over 512 MiB (sparse here) has an identity.
    #[cfg(unix)] // elsewhere the file would fill the disk
    #[test]
    fn an_ios_build_with_an_executable_over_512_mib_has_an_identity() {
        let dir = sim_core::scratch::Scratch::new("install-check-large");
        let app = dir.path().join("Demo.app");
        std::fs::create_dir_all(app.join("_CodeSignature")).expect("dirs");
        let plist = r#"<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict>
            <key>CFBundleIdentifier</key><string>com.example.demo</string>
            <key>CFBundleExecutable</key><string>Demo</string></dict></plist>"#;
        std::fs::write(app.join("Info.plist"), plist).expect("plist");
        std::fs::File::create(app.join("Demo")).and_then(|f| f.set_len((512 << 20) + 1)).expect("exe");
        let (id, unsigned) = ios_build(&app).expect("unsigned");
        std::fs::write(app.join("_CodeSignature/CodeResources"), b"seal").expect("seal");
        let (_, sealed) = ios_build(&app).expect("sealed");
        assert_eq!(id, "com.example.demo");
        assert_ne!(unsigned, sealed);
    }

    #[test]
    fn an_unsigned_ios_build_is_every_file_of_its_bundle() {
        let dir = sim_core::scratch::Scratch::new("install-check-unsigned");
        let app = dir.path().join("Demo.app");
        std::fs::create_dir_all(app.join("Frameworks/Lib.framework")).expect("dirs");
        let plist = r#"<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict>
            <key>CFBundleIdentifier</key><string>com.example.demo</string>
            <key>CFBundleExecutable</key><string>Demo</string></dict></plist>"#;
        std::fs::write(app.join("Info.plist"), plist).expect("plist");
        std::fs::write(app.join("Demo"), b"stub").expect("exe");
        std::fs::write(app.join("Demo.debug.dylib"), b"code").expect("dylib");
        std::fs::write(app.join("main.jsbundle"), b"js").expect("js");
        std::fs::write(app.join("Frameworks/Lib.framework/Lib"), b"lib").expect("lib");
        let (_, first) = ios_build(&app).expect("first");
        for (file, bytes) in [("Demo.debug.dylib", &b"code2"[..]), ("main.jsbundle", b"js2"), ("Frameworks/Lib.framework/Lib", b"lib2")] {
            std::fs::write(app.join(file), bytes).expect("changed");
            assert_ne!(ios_build(&app).expect("changed").1, first, "a change to {file} is a new build");
        }
        let (_, now) = ios_build(&app).expect("now");
        assert_eq!(ios_build(&app).expect("again").1, now, "the same files are the same build");
        std::fs::write(app.join("extra.png"), b"").expect("added");
        assert_ne!(ios_build(&app).expect("added").1, now, "an added file is a new build");
        std::fs::remove_file(app.join("extra.png")).expect("rm");
        std::fs::rename(app.join("main.jsbundle"), app.join("other.jsbundle")).expect("renamed");
        assert_ne!(ios_build(&app).expect("renamed").1, now, "a renamed file is a new build");
    }

    #[test]
    fn ios_skips_an_identical_installed_bundle_and_clears_its_data() {
        let dir = sim_core::scratch::Scratch::new("install-check-dev");
        let data = dir.path().join("data");
        let bundle = data.join("Containers/Bundle/Application/B1");
        let installed = bundle.join("Demo.app");
        let source = dir.path().join("Demo.app");
        let meta = |id: &str| {
            use crate::prefs::plist::Plist;
            crate::prefs::plist::encode(&Plist::Dict(vec![("MCMMetadataIdentifier".into(), Plist::String(id.into()))])).expect("plist")
        };
        for app in [&installed, &source] {
            std::fs::create_dir_all(app).expect("dirs");
            std::fs::write(
                app.join("Info.plist"),
                r#"<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict>
                <key>CFBundleIdentifier</key><string>com.example.demo</string>
                <key>CFBundleExecutable</key><string>Demo</string></dict></plist>"#,
            )
            .expect("plist");
            std::fs::write(app.join("Demo"), b"exe").expect("exe");
        }
        let container = data.join("Containers/Data/Application/D1");
        std::fs::create_dir_all(container.join("Documents")).expect("docs");
        std::fs::write(container.join("Documents/state"), b"x").expect("state");
        std::fs::write(bundle.join(sim_bundle::app_ios::METADATA), meta("com.example.demo")).expect("meta");
        std::fs::write(container.join(sim_bundle::app_ios::METADATA), meta("com.example.demo")).expect("meta");

        let terminated = std::cell::RefCell::new(Vec::new());
        let p = json!({"if_changed": true, "reset_data": true});
        let mut check = Ios::read(&p, &source).expect("read").expect("asked");
        let v = check.skip(&data, |id| terminated.borrow_mut().push(id.to_owned())).expect("skip").expect("skipped");
        assert_eq!(v["skipped"], true);
        assert_eq!(v["bundle_id"], "com.example.demo");
        assert!(!container.join("Documents/state").exists(), "the data was cleared");
        assert!(container.join("Documents").is_dir(), "its directories kept");
        assert!(container.join(sim_bundle::app_ios::METADATA).exists(), "the container kept");
        assert_eq!(*terminated.borrow(), ["com.example.demo"]);

        // By its id alone, with no build (#5513): another app's data stays.
        let other = data.join("Containers/Data/Application/D2");
        std::fs::create_dir_all(other.join("Documents")).expect("docs");
        std::fs::write(other.join("Documents/state"), b"x").expect("state");
        std::fs::write(other.join(sim_bundle::app_ios::METADATA), meta("com.example.demo2")).expect("meta");
        std::fs::write(container.join("Documents/state"), b"x").expect("state");
        let v = reset_ios(&data, "com.example.demo", |id| terminated.borrow_mut().push(id.to_owned())).expect("reset");
        assert_eq!(v, json!({"existing": "com.example.demo", "bundle_id": "com.example.demo", "skipped": false, "reset_data": true}));
        assert!(!container.join("Documents/state").exists() && container.join("Documents").is_dir());
        assert!(other.join("Documents/state").exists(), "one app's data only");
        assert_eq!(terminated.borrow().len(), 2);

        std::fs::write(source.join("Demo"), b"rebuilt").expect("rebuilt");
        let mut check = Ios::read(&json!({"if_changed": true}), &source).expect("read").expect("asked");
        assert_eq!(check.skip(&data, |_| {}).expect("check"), None, "a rebuild installs");
        let v = check.after(&data, |_| {}).expect("after");
        assert_eq!(v["skipped"], false);
        assert_eq!(v["reason"], "the installed build differs");
        assert_eq!(Ios::read(&json!({}), &source).expect("read").map(|c| c.bundle_id), None, "not asked, not read");
    }

    #[test]
    fn android_refuses_what_it_cant_identify() {
        let files = [PathBuf::from("/nonexistent/a.apk")];
        assert!(Android::read(&json!({}), &files, None, false).expect("not asked").is_none());
        let e = Android::read(&json!({"if_changed": true}), &[], Some("com.a"), false).err().expect("existing");
        assert!(e.contains("existing"), "{e}");
        let e = Android::read(&json!({"reset_data": true}), &files, None, true).err().expect("user");
        assert!(e.contains("user"), "{e}");
        let e = Android::read(&json!({"if_changed": true}), &files, None, true).err().expect("if_changed with user");
        assert!(e.contains("`user`"), "{e}");
        assert!(Android::read(&json!({"if_changed": "yes"}), &files, None, false).is_err(), "a bool");
    }

    #[test]
    fn a_record_keeps_every_apps_entry_and_replaces_one() {
        let dir = sim_core::scratch::Scratch::new("install-check-rec");
        let path = identity::record_path(dir.path(), "Pixel_API_36");
        let entry = |d: &str| Installed { digest: d.into(), marker: Some("t".into()) };
        assert_eq!(recorded(&path, "com.a").expect("no file"), None);
        record(&path, "com.a", entry("1")).expect("a");
        record(&path, "com.b", entry("2")).expect("b");
        record(&path, "com.a", entry("3")).expect("a again");
        assert_eq!(recorded(&path, "com.a").expect("a"), Some(entry("3")));
        assert_eq!(recorded(&path, "com.b").expect("b"), Some(entry("2")));
        assert_eq!(Record::parse(&std::fs::read_to_string(&path).expect("read")).apps.len(), 2);
    }
}
