//! `simee-api-engine`'s `app_bundle::tests`: they call through the table (#2633).

mod of_source {
    #![allow(unused_imports)]
    pub(super) use sim_api_engine::app_bundle::*;
    pub(super) use std::path::Path;
    pub(super) use serde_json::{Value, json};
    pub(super) use sim_android::files::Allow;
    pub(super) use sim_android::{Android, Device};
    pub(super) use sim_bundle::app::{AppInfo, Include};
    pub(super) use sim_bundle::app_ios::{Host, METADATA};
    pub(super) use sim_bundle::{Manifest, Reader, Summary};
    pub(super) use sim_core::platform::Platform;
    pub(super) use crate::params::{need_str, opt_bool};
}
use of_source::*;

use std::cell::RefCell;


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
