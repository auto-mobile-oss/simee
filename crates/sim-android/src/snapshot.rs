//! A device snapshot on Android (#3479): the settings and the apps' data saved into a directory
//! and put back. The manifest, the settings parse and the restore plan are
//! `sim_core::device_snapshot`'s; this runs them: `settings list` per namespace and
//! [`Adb::app_export`] to capture, a fresh `settings list`, the plan's `settings put` and
//! `settings delete` calls and [`Adb::app_import`] to restore.
//!
//! The directory holds `manifest.json` and `apps/<package>.tar`, each archive's `blake3:` digest
//! recorded in its manifest entry and checked before a restore changes anything. A manifest from
//! a newer simee is refused before any adb call.

use std::fs;
use std::path::{Component, Path, PathBuf};

use sim_bundle::app::Include;
use sim_bundle::{Device, Options, Reader};
use sim_core::device_snapshot::{AppEntry, Manifest, SettingOp, parse_settings, restore_plan};
use sim_core::platform::Platform;
use sim_core::settings_provider::Namespace;

use crate::apps::Adb;
use crate::files::Allow;
use crate::files::app::parse_version;

/// The manifest's file name in a snapshot directory.
pub const MANIFEST_FILE: &str = "manifest.json";

const NAMESPACES: [Namespace; 3] = [Namespace::System, Namespace::Secure, Namespace::Global];

/// What a restore did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Restored {
    pub puts: usize,
    pub deletes: usize,
    /// The packages whose archives were imported.
    pub apps: Vec<String>,
}

/// An archive's path under the snapshot directory, refused when it isn't a plain relative path.
fn archive_path(dir: &Path, rel: &str) -> Result<PathBuf, String> {
    let path = Path::new(rel);
    if rel.is_empty() || !path.components().all(|c| matches!(c, Component::Normal(_))) {
        return Err(format!("the manifest names an archive at `{rel}`, which isn't inside the snapshot"));
    }
    Ok(dir.join(path))
}

fn digest_of(path: &Path) -> Result<String, String> {
    sim_bundle::hash_file(path).map(|h| format!("blake3:{h}")).map_err(|e| e.to_string())
}

impl Adb {
    /// Saves the device's settings and `apps`' APKs and data into `dir`, and returns the manifest
    /// it wrote there.
    pub fn snapshot_capture(
        &self,
        dir: &Path,
        name: &str,
        device: &str,
        apps: &[String],
        allow: Allow,
        time_ms: u64,
    ) -> Result<Manifest, String> {
        let os = self.api_level().map_err(|e| format!("reading the device's API level: {e}"))?;
        let mut manifest = Manifest::new(name, device, "android", &os.to_string(), time_ms);
        for ns in NAMESPACES {
            let out = self.settings(&["list".to_owned(), ns.as_str().to_owned()])?;
            manifest.capture_settings(ns, &out);
        }
        let apps_dir = dir.join("apps");
        fs::create_dir_all(&apps_dir).map_err(|e| format!("{}: {e}", apps_dir.display()))?;
        let include = Include::parse(None, Platform::Android)?;
        for package in apps {
            let rel = format!("apps/{package}.tar");
            let to = archive_path(dir, &rel)?;
            let source = Device { name: device.to_owned(), form_factor: None };
            self.app_export(source, package, include, allow, &to, &Options::default())?;
            let dump = self.shell(&format!("dumpsys package {package}"), self.deadlines.query).unwrap_or_default();
            manifest.apps.push(AppEntry {
                bundle_id: package.clone(),
                version_code: parse_version(&dump).1,
                archive: Some(rel),
                digest: Some(digest_of(&to)?),
            });
        }
        fs::write(dir.join(MANIFEST_FILE), manifest.to_json()).map_err(|e| format!("{}: {e}", dir.join(MANIFEST_FILE).display()))?;
        Ok(manifest)
    }

    /// Puts the snapshot in `dir` back: the settings that differ from the device's now, then each
    /// app's archive. The manifest's version and every archive's digest are checked first, before
    /// the device is touched.
    pub fn snapshot_restore(&self, dir: &Path, allow: Allow) -> Result<Restored, String> {
        let path = dir.join(MANIFEST_FILE);
        let text = fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let manifest = Manifest::parse(&text)?;
        if manifest.platform != "android" {
            return Err(format!("the snapshot is a {} device's, not an Android one's", manifest.platform));
        }
        let mut archives = Vec::new();
        for app in &manifest.apps {
            let Some(rel) = &app.archive else { continue };
            let file = archive_path(dir, rel)?;
            let want = app.digest.as_deref().ok_or_else(|| format!("{}: the manifest records no digest for `{rel}`", app.bundle_id))?;
            let got = digest_of(&file)?;
            if got != want {
                return Err(format!(
                    "{}: `{rel}` is {got}, the manifest says {want}: the archive changed since the snapshot",
                    app.bundle_id
                ));
            }
            archives.push((app.bundle_id.clone(), file));
        }

        let mut current = std::collections::BTreeMap::new();
        for ns in NAMESPACES {
            current.insert(ns.as_str().to_owned(), parse_settings(&self.settings(&["list".to_owned(), ns.as_str().to_owned()])?));
        }
        let mut done = Restored::default();
        for op in restore_plan(&manifest.settings, &current) {
            let args: Vec<String> = match op {
                SettingOp::Put { namespace, key, value } => {
                    done.puts += 1;
                    vec!["put".into(), namespace.as_str().into(), key, value]
                }
                SettingOp::Delete { namespace, key } => {
                    done.deletes += 1;
                    vec!["delete".into(), namespace.as_str().into(), key]
                }
            };
            self.settings(&args)?;
        }
        for (package, file) in archives {
            let reader = Reader::open(&file).map_err(|e| format!("{package}: {e}"))?;
            self.app_import(reader, allow)?;
            done.apps.push(package);
        }
        Ok(done)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::collections::BTreeMap;

    use sim_core::settings_provider::command_line;

    use super::*;
    use crate::Android;
    use crate::files::fake::{FakeFiles, Root, fake_files_adb};
    use crate::testing::{FakeEmulator, fake_emulator};

    const NONE: Allow = Allow { adb_root: false, pm_clear: false, offer_adb_root: true };
    const RELEASE: &str = "com.example.release";

    struct Fixture {
        root: PathBuf,
        adb: Adb,
        fake: FakeFiles,
        _emulator: FakeEmulator,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn fixture(tag: &str) -> Fixture {
        let dir = PathBuf::from("/tmp").join(format!("sa-snap-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let image = dir.join("sdk/system-images/android-34/google_apis/arm64-v8a");
        fs::create_dir_all(&image).expect("image dir");
        fs::write(image.join("system.img"), b"s").expect("system.img");
        fs::write(image.join("source.properties"), "AndroidVersion.ApiLevel=34\nSystemImage.TagId=google_apis\n").expect("props");
        let mut android = Android::new(emu_avd::Env { sdk_root: Some(dir.join("sdk")), avd_home: dir.join("avd") });
        android.running_dir = Some(dir.join("running"));
        android.create("phone", "system-images;android-34;google_apis;arm64-v8a", None).expect("create");
        let fake = fake_files_adb(&android, Root::Su);
        let _emulator = fake_emulator(&android, "phone");
        let adb = android.device("phone").expect("device").adb(&android).expect("adb");
        for ns in ["system", "secure", "global"] {
            fake.set_settings(ns, &fixture_text(ns));
        }
        Fixture { root: dir, adb, fake, _emulator }
    }

    fn fixture_text(ns: &str) -> String {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("../sim-core/testdata/settings-list-{ns}-api36.txt"));
        fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
    }

    fn seed_app(f: &Fixture, text: &[u8]) {
        let data = f.fake.on_device("data/user/0/com.example.release/databases");
        fs::create_dir_all(&data).expect("dirs");
        fs::write(data.join("app.db"), text).expect("db");
    }

    fn db(f: &Fixture) -> Vec<u8> {
        fs::read(f.fake.on_device("data/user/0/com.example.release/databases/app.db")).expect("db")
    }

    fn change(f: &Fixture) {
        let mut system = f.fake.settings_rows("system");
        system.push_str("added_since=1\nadb_added=1\n");
        f.fake.set_settings("system", &system.replace("font_scale=1.0", "font_scale=2.0").replace("android_id=", "android_id=x"));
        let secure = f.fake.settings_rows("secure").replace("android_id=0000000000000000", "android_id=ffffffffffffffff");
        f.fake.set_settings("secure", &secure);
    }

    fn rows(f: &Fixture) -> BTreeMap<String, BTreeMap<String, String>> {
        ["system", "secure", "global"].iter().map(|ns| ((*ns).to_owned(), parse_settings(&f.fake.settings_rows(ns)))).collect()
    }

    fn writes(f: &Fixture) -> Vec<String> {
        f.fake.calls().into_iter().filter(|c| c.contains("settings put") || c.contains("settings delete")).collect()
    }

    #[test]
    fn capture_saves_the_three_namespaces_and_each_apps_digest() {
        let f = fixture("capture");
        seed_app(&f, b"SQLite format 3\0rows");
        let dir = f.root.join("snap");
        let m = f.adb.snapshot_capture(&dir, "clean", "emulator-5554", &[RELEASE.to_owned()], NONE, 1_700_000_000_000).expect("capture");
        let want: BTreeMap<String, BTreeMap<String, String>> =
            ["system", "secure", "global"].iter().map(|ns| ((*ns).to_owned(), parse_settings(&fixture_text(ns)))).collect();
        assert_eq!(m.settings, want);
        assert!(m.settings["secure"].contains_key("android_id"), "the fixture has a key restore must deny");
        let saved = Manifest::parse(&fs::read_to_string(dir.join(MANIFEST_FILE)).expect("manifest")).expect("parses");
        assert_eq!(saved, m);
        let app = &saved.apps[0];
        assert_eq!(
            (app.bundle_id.as_str(), app.archive.as_deref(), app.version_code.as_deref()),
            (RELEASE, Some("apps/com.example.release.tar"), Some("7"))
        );
        assert_eq!(app.digest, Some(digest_of(&dir.join("apps/com.example.release.tar")).expect("digest")));
        assert!(app.digest.as_deref().is_some_and(|d| d.starts_with("blake3:")));
    }

    #[test]
    fn restore_puts_and_deletes_what_the_plan_says_and_never_a_denied_key() {
        let f = fixture("restore");
        let dir = f.root.join("snap");
        let m = f.adb.snapshot_capture(&dir, "clean", "emulator-5554", &[], NONE, 0).expect("capture");
        change(&f);
        let plan = restore_plan(&m.settings, &rows(&f));
        assert!(plan.len() >= 2, "{plan:?}");
        let expected: Vec<String> = plan
            .iter()
            .map(|op| match op {
                SettingOp::Put { namespace, key, value } => {
                    format!("shell {}", command_line(&["put".into(), namespace.as_str().into(), key.clone(), value.clone()]))
                }
                SettingOp::Delete { namespace, key } => {
                    format!("shell {}", command_line(&["delete".into(), namespace.as_str().into(), key.clone()]))
                }
            })
            .collect();
        let before = writes(&f).len();
        let done = f.adb.snapshot_restore(&dir, NONE).expect("restore");
        assert_eq!(writes(&f)[before..], expected[..]);
        let puts = plan.iter().filter(|op| matches!(op, SettingOp::Put { .. })).count();
        assert_eq!((done.puts, done.deletes), (puts, plan.len() - puts));
        assert!(done.deletes >= 1 && done.puts >= 1);
        let calls = writes(&f).join("\n");
        assert!(!calls.contains("android_id") && !calls.contains("adb_added"), "{calls}");
        // Everything but the denied keys is back; those keep what the device has now.
        let now = rows(&f);
        assert!(restore_plan(&m.settings, &now).is_empty());
        assert_eq!(now["secure"]["android_id"], "ffffffffffffffff");
        assert_eq!(now["system"]["adb_added"], "1");
    }

    #[test]
    fn an_apps_archive_round_trips_and_a_changed_one_is_refused() {
        let f = fixture("apps");
        f.fake.install_as(RELEASE);
        seed_app(&f, b"SQLite format 3\0before");
        let dir = f.root.join("snap");
        f.adb.snapshot_capture(&dir, "clean", "emulator-5554", &[RELEASE.to_owned()], NONE, 0).expect("capture");
        seed_app(&f, b"SQLite format 3\0after!");
        change(&f);
        let done = f.adb.snapshot_restore(&dir, NONE).expect("restore");
        assert_eq!(done.apps, vec![RELEASE.to_owned()]);
        assert_eq!(db(&f), b"SQLite format 3\0before");

        // One byte of the archive changes: nothing on the device does.
        let archive = dir.join("apps/com.example.release.tar");
        let mut bytes = fs::read(&archive).expect("archive");
        *bytes.last_mut().expect("bytes") ^= 1;
        fs::write(&archive, bytes).expect("rewrite");
        seed_app(&f, b"SQLite format 3\0later!");
        change(&f);
        let puts = writes(&f).len();
        let err = f.adb.snapshot_restore(&dir, NONE).expect_err("refused");
        assert!(err.contains("changed since the snapshot") && err.contains("blake3:"), "{err}");
        assert_eq!(writes(&f).len(), puts, "no setting was written");
        assert_eq!(db(&f), b"SQLite format 3\0later!");
    }

    #[test]
    fn an_archive_outside_the_snapshot_is_refused() {
        let f = fixture("escape");
        let dir = f.root.join("snap");
        let mut m = f.adb.snapshot_capture(&dir, "clean", "emulator-5554", &[], NONE, 0).expect("capture");
        m.apps.push(AppEntry {
            bundle_id: RELEASE.into(),
            version_code: None,
            archive: Some("../x.tar".into()),
            digest: Some("blake3:00".into()),
        });
        fs::write(dir.join(MANIFEST_FILE), m.to_json()).expect("manifest");
        let err = f.adb.snapshot_restore(&dir, NONE).expect_err("refused");
        assert!(err.contains("isn't inside the snapshot"), "{err}");
    }

    #[test]
    fn a_newer_manifest_is_refused_before_any_adb_call() {
        let f = fixture("newer");
        let dir = f.root.join("snap");
        fs::create_dir_all(&dir).expect("dir");
        fs::write(dir.join(MANIFEST_FILE), r#"{"v":2,"name":"n","device":"d","platform":"android","os":"36","time_ms":0}"#)
            .expect("manifest");
        let err = f.adb.snapshot_restore(&dir, NONE).expect_err("refused");
        assert!(err.contains("version 2") && err.contains("newer"), "{err}");
        assert!(f.fake.calls().is_empty(), "{:?}", f.fake.calls());
    }
}
