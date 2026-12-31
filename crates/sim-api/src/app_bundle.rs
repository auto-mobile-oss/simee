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
pub(crate) const METHODS: &[&str] = &["app_export", "app_import"];

/// `include`: a list of part names, or none for the default.
pub(crate) fn include_param(p: &Value, platform: Platform) -> Result<Include, String> {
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
pub(crate) fn prefs_note(p: &Value, m: &Manifest) -> Option<String> {
    let listed = |name: &str| p.get("include").and_then(Value::as_array).is_some_and(|l| l.iter().any(|v| v.as_str() == Some(name)));
    let has_data = m.app.as_ref().is_some_and(|a| a.part(sim_bundle::app::PartKind::Data).is_some());
    (listed("prefs") && has_data).then(|| "prefs: not a part of its own, the `data` part already holds the preferences".to_owned())
}

fn parts_json(info: &AppInfo) -> Value {
    serde_json::to_value(&info.parts).unwrap_or(Value::Null)
}

/// The answer to `app_export`.
pub(crate) fn export_json(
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
pub(crate) fn import_json(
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
pub(crate) fn android(android: &Android, d: &Device, method: &str, p: &Value) -> Result<Value, String> {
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
pub(crate) trait Control {
    fn install(&self, app: &Path) -> Result<(), String>;
    fn launch(&self, bundle_id: &str) -> Result<(), String>;
    fn terminate(&self, bundle_id: &str) -> Result<(), String>;
}

/// An iOS simulator's host side: containers' metadata and the app's `Info.plist` read with the
/// preference methods' plist decoder, the rest through [`Control`].
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) struct Files<'a>(pub &'a dyn Control);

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

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    struct Recorded(RefCell<Vec<String>>);

    impl Control for Recorded {
        fn install(&self, app: &Path) -> Result<(), String> {
            self.0.borrow_mut().push(format!("install {}", app.display()));
            Ok(())
        }
        fn launch(&self, id: &str) -> Result<(), String> {
            self.0.borrow_mut().push(format!("launch {id}"));
            Ok(())
        }
        fn terminate(&self, id: &str) -> Result<(), String> {
            self.0.borrow_mut().push(format!("terminate {id}"));
            Ok(())
        }
    }

    #[test]
    fn include_is_a_list_of_names_or_nothing() {
        assert_eq!(include_param(&json!({}), Platform::Android), Include::parse(None, Platform::Android));
        assert_eq!(include_param(&json!({"include": null}), Platform::Ios), Include::parse(None, Platform::Ios));
        let inc = include_param(&json!({"include": ["data", "prefs"]}), Platform::Android).expect("list");
        assert!(inc.data && !inc.binary);
        assert!(include_param(&json!({"include": "data"}), Platform::Ios).expect_err("string").contains("list of part names"));
        assert!(include_param(&json!({"include": [1]}), Platform::Ios).is_err());
        assert!(include_param(&json!({"include": ["keychain"]}), Platform::Ios).expect_err("keychain").contains("keychain database"));
    }

    #[test]
    fn prefs_beside_data_are_accounted_for_in_dropped() {
        use sim_bundle::app::{AppInfo, Part, PartKind};
        let m_with = |kinds: &[PartKind]| {
            let part = |kind| Part { kind, path: "p".into(), layout: sim_bundle::app::Layout::Tar, name: None, files: 0, bytes: 0 };
            let info = AppInfo {
                id: "com.example.demo".into(),
                version: None,
                build: None,
                parts: kinds.iter().map(|k| part(*k)).collect(),
                access: "host files".into(),
                uid: None,
            };
            let mut m = sim_bundle::app::manifest(
                Platform::Ios,
                sim_bundle::Device { name: "n".into(), form_factor: None },
                sim_bundle::Identity::Ios(sim_bundle::IosSimulator {
                    device_type: String::new(),
                    runtime: String::new(),
                    build: String::new(),
                    version: String::new(),
                    runtime_name: String::new(),
                }),
                info,
                Vec::new(),
                Vec::new(),
            );
            m.dropped.clear();
            m
        };
        let both = json!({"include": ["data", "prefs"]});
        let data = m_with(&[PartKind::Data]);
        let note = prefs_note(&both, &data).expect("prefs beside data is named");
        assert!(note.starts_with("prefs:") && note.contains("`data`"), "{note}");
        let out = export_json("U", "/t.tar", &data, &Default::default(), &[], Some(note)).expect("json");
        assert_eq!(out["dropped"].as_array().map(Vec::len), Some(1), "{out}");
        // Neighbors: prefs alone is a part, data alone says nothing, and no `include` says nothing.
        assert_eq!(prefs_note(&json!({"include": ["prefs"]}), &m_with(&[PartKind::Prefs])), None);
        assert_eq!(prefs_note(&json!({"include": ["data"]}), &data), None);
        assert_eq!(prefs_note(&json!({}), &data), None);
    }

    #[test]
    fn the_host_reads_a_containers_identifier_and_an_apps_version_from_plists() {
        let dir = sim_core::scratch::Scratch::new("sim-api-app-bundle");
        std::fs::create_dir_all(dir.join("Demo.app")).expect("dirs");
        use crate::prefs::plist::{Plist, encode};
        let dict = |pairs: &[(&str, &str)]| {
            encode(&Plist::Dict(pairs.iter().map(|(k, v)| ((*k).to_owned(), Plist::String((*v).to_owned()))).collect())).expect("encode")
        };
        std::fs::write(dir.join(METADATA), dict(&[("MCMMetadataIdentifier", "com.example.demo")])).expect("metadata");
        std::fs::write(dir.join("Demo.app/Info.plist"), dict(&[("CFBundleShortVersionString", "1.2"), ("CFBundleVersion", "45")]))
            .expect("info");
        let control = Recorded(RefCell::default());
        let host = Files(&control);
        assert_eq!(host.container_id(&dir).as_deref(), Some("com.example.demo"));
        assert_eq!(host.container_id(&dir.join("Demo.app")), None, "no metadata, no identifier");
        assert_eq!(host.version(&dir.join("Demo.app")), (Some("1.2".into()), Some("45".into())));
        assert_eq!(host.version(&dir), (None, None));
        host.ensure_data("U", "com.example.demo").expect("ensure");
        host.install("U", Path::new("/x/Demo.app")).expect("install");
        assert_eq!(*control.0.borrow(), vec!["launch com.example.demo", "terminate com.example.demo", "install /x/Demo.app"]);
    }

    #[cfg(unix)]
    mod android_tests {
        use serde_json::{Value, json};
        use sim_android::files::fake::{FakeFiles, Root, fake_files_adb};
        use sim_android::testing::{FakeEmulator, fake_emulator};

        use crate::session::Session;
        use crate::table::call;

        struct Fixture {
            s: Session,
            root: sim_core::scratch::Scratch,
            fake: FakeFiles,
            _emulator: FakeEmulator,
        }

        fn fixture(tag: &str, root: Root) -> Fixture {
            let dir = sim_core::scratch::Scratch::short(&format!("sa-appb-{tag}"));
            let image = dir.join("sdk/system-images/android-34/google_apis/x86_64");
            std::fs::create_dir_all(&image).expect("image dir");
            std::fs::write(image.join("system.img"), b"s").expect("system.img");
            std::fs::write(image.join("source.properties"), "AndroidVersion.ApiLevel=34\nSystemImage.TagId=google_apis\n").expect("props");
            let mut android = sim_android::Android::new(emu_avd::Env { sdk_root: Some(dir.join("sdk")), avd_home: dir.join("avd") });
            android.running_dir = Some(dir.join("running"));
            android.create("phone", "system-images;android-34;google_apis;x86_64", None).expect("create");
            let fake = fake_files_adb(&android, root);
            let _emulator = fake_emulator(&android, "phone");
            Fixture { s: Session::with_android(android), root: dir, fake, _emulator }
        }

        fn run(f: &mut Fixture, method: &str, p: Value) -> Result<Value, String> {
            let mut p = p;
            p["device"] = json!("phone");
            p["platform"] = json!("android");
            call(&mut f.s, method, &p)
        }

        #[test]
        fn help_lists_both_platforms_for_the_app_methods() {
            let help = call(&mut Session::default(), "help", &Value::Null).expect("help");
            for method in super::METHODS {
                let row = help.as_array().and_then(|a| a.iter().find(|x| x["method"] == *method)).expect(method);
                assert_eq!(row["platforms"], json!(["android", "ios"]), "{method}");
            }
        }

        #[test]
        fn an_app_round_trips_through_the_api_with_a_new_owner() {
            let mut f = fixture("roundtrip", Root::Su);
            let to = f.root.join("release.tar");
            let to = to.to_string_lossy().into_owned();
            // `package` is the Android spelling of `bundle_id`.
            let out = run(&mut f, "app_export", json!({"package": "com.example.release", "to": to, "include": ["binary", "data"]}))
                .expect("export");
            assert_eq!(out["bundle_id"], "com.example.release");
            assert_eq!(out["access"], "su");
            assert_eq!(out["version"], "1.2.3");
            let kinds: Vec<&Value> = out["parts"].as_array().expect("parts").iter().map(|p| &p["kind"]).collect();
            assert_eq!(kinds, vec!["binary", "data"]);
            assert!(out["secrets"].as_array().is_some_and(|s| !s.is_empty()), "the secrets inventory names the data part");

            // The device it goes to: another uid, the app not installed.
            std::fs::remove_dir_all(f.fake.on_device("data/app/~~Ef==")).expect("uninstall");
            std::fs::remove_file(f.fake.on_device("data/user/0/com.example.release/files/r.txt")).expect("wipe");
            f.fake.install_as("com.example.release");
            f.fake.set_owner("10300:10300:660");
            let back = run(&mut f, "app_import", json!({"from": to})).expect("import");
            assert_eq!(
                (back["applied"].clone(), back["installed"].clone(), back["uid"].clone()),
                (json!(["binary", "data"]), json!(true), json!(10300))
            );
            assert_eq!(std::fs::read(f.fake.on_device("data/user/0/com.example.release/files/r.txt")).expect("restored"), b"release");
            assert!(f.fake.chowns().iter().all(|c| c.starts_with("10300:10300 ")), "{:?}", f.fake.chowns());
        }

        #[test]
        fn what_the_call_cant_do_is_refused_before_adb_runs() {
            let mut f = fixture("refuse", Root::None);
            let to = f.root.join("x.tar").to_string_lossy().into_owned();
            let calls = |f: &Fixture| f.fake.calls().len();
            let before = calls(&f);
            let keychain = run(&mut f, "app_export", json!({"bundle_id": "com.example.app", "to": to, "include": ["keychain"]}))
                .expect_err("keychain");
            assert!(keychain.contains("no keychain"), "{keychain}");
            let kind =
                run(&mut f, "app_export", json!({"bundle_id": "com.example.app", "to": to, "include": "data"})).expect_err("not a list");
            assert!(kind.contains("`include` must be a list"), "{kind}");
            assert!(run(&mut f, "app_export", json!({"bundle_id": "com.example.app"})).expect_err("no to").contains("`to`"));
            assert!(run(&mut f, "app_import", json!({})).expect_err("no from").contains("`from`"));
            let missing = run(&mut f, "app_import", json!({"from": "/nonexistent/bundle.tar"})).expect_err("no bundle");
            assert!(missing.contains("bundle.tar"), "{missing}");
            assert_eq!(calls(&f), before, "no adb call was made: {:?}", f.fake.calls());
            // A release app on an image with no root says how to get access.
            let err = run(&mut f, "app_export", json!({"bundle_id": "com.example.release", "to": to})).expect_err("no root");
            assert!(err.contains("isn't debuggable") && err.contains("`root: true`"), "{err}");
            assert!(!std::path::Path::new(&to).exists());
        }
    }
}
