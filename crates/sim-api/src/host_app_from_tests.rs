//! `host_app {from_device}` over a fake Android device (an `adb` that answers from files) and a fake simulator's files.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use serde_json::{Value, json};
use sim_android::testing::{fake_adb, fake_emulator, write_script};
use sim_core::apple_runtime::Runtime;
use sim_core::platform::AppleOs;
use sim_core::scratch::Scratch;

use super::*;

const SHOP: &str = "com.example.shop";

/// The guest: `front` names the package in front, `pkg/<name>` is what the one shell says of a package, `files/` holds
/// the APKs and `said` their sizes and hashes.
const ADB: &str = r#"d=$(dirname "$0")/guest
shift 2
echo "$1 $2" >> "$d/log"
case "$2" in
  *"activity activities"*) printf '  mResumedActivity: ActivityRecord{1 u0 %s/.Main t1}\n' "$(cat "$d/front")";;
  "dumpsys package "*) p=${2#dumpsys package }; p=${p%%;*}
    if [ -f "$d/pkg/$p" ]; then cat "$d/pkg/$p"; else printf '@@simee-from:paths\n@@simee-from:home\ncom.launcher/.Home\n'; fi;;
  "pm list packages -3") printf 'package:com.example.shop\npackage:com.example.other\n';;
  "unzip -l "*) echo "  9  2026-01-01 00:00   lib/arm64-v8a/libx.so";;
  "stat -c %s "*) cat "$d/said";;
  "dd if="*) f=${2#*/app/}; f=${f%%\'*}; s=${2#*skip=}; s=${s%% *}; dd if="$d/files/$f" bs=4194304 skip="$s" count=1 2>/dev/null;;
  *) exit 0;;
esac
"#;

struct Fake {
    s: Session,
    root: Scratch,
    guest: PathBuf,
    _emulator: sim_android::testing::FakeEmulator,
    /// What `host_app` of the copy was asked.
    ran: Rc<RefCell<Vec<Value>>>,
    host: Result<(&'static str, u32), String>,
}

impl Fake {
    fn new(tag: &str) -> Fake {
        let root = Scratch::short(&format!("sa-from-{tag}"));
        let image = root.join("sdk/system-images/android-36/google_apis/x86_64");
        std::fs::create_dir_all(&image).expect("image dir");
        std::fs::write(image.join("system.img"), b"s").expect("system.img");
        std::fs::write(image.join("source.properties"), "AndroidVersion.ApiLevel=36\nSystemImage.TagId=google_apis\n").expect("props");
        let mut android = sim_android::Android::new(emu_avd::Env { sdk_root: Some(root.join("sdk")), avd_home: root.join("avd") });
        android.running_dir = Some(root.join("running"));
        android.create("phone", "system-images;android-36;google_apis;x86_64", None).expect("create");
        fake_adb(&android);
        let emulator = fake_emulator(&android, "phone");
        let tools = root.join("sdk/platform-tools");
        write_script(&tools.join("adb"), ADB);
        let guest = tools.join("guest");
        std::fs::create_dir_all(guest.join("pkg")).expect("guest");
        std::fs::create_dir_all(guest.join("files")).expect("guest");
        let s = Session::with_android(android);
        Fake { s, root, guest, _emulator: emulator, ran: Rc::default(), host: Ok(("x86_64", 36)) }
    }

    fn front(&self, package: &str) {
        std::fs::write(self.guest.join("front"), package).expect("front");
    }

    /// Installs `package` with `apks`, and `more` lines in its block.
    fn install(&self, package: &str, apks: &[(&str, &[u8])], more: &str) {
        let mut paths = String::new();
        let (mut sizes, mut hashes) = (String::new(), String::new());
        for (name, bytes) in apks {
            std::fs::write(self.guest.join("files").join(name), bytes).expect("apk");
            paths.push_str(&format!("package:/data/app/{name}\n"));
            sizes.push_str(&format!("{}\n", bytes.len()));
            hashes.push_str(&format!("{}  /data/app/{name}\n", pure::sha256(*bytes).expect("hash")));
        }
        let text = format!(
            "Packages:\n  Package [{package}] (1):\n    versionName=2.1\n{more}\n@@simee-from:paths\n{paths}@@simee-from:home\ncom.launcher/.Home\n"
        );
        std::fs::write(self.guest.join("pkg").join(package), text).expect("package");
        std::fs::write(self.guest.join("said"), format!("{sizes}{hashes}")).expect("said");
    }

    fn call(&mut self, p: Value) -> Result<Value, String> {
        let mut p = p;
        p["from_device"] = json!("phone");
        let ran = self.ran.clone();
        let host = self.host.clone();
        let hosts = Hosts {
            android: &move || host.clone(),
            ios: &|| Err("no iOS here".into()),
            runtimes: &|| Ok(Vec::new()),
            cache: Cache { root: self.root.join("cache"), limit: 1 << 30 },
            launch: &move |p| {
                ran.borrow_mut().push(p.clone());
                Ok(json!({"status": "done"}))
            },
        };
        run_with(&mut self.s, &hosts, &p)
    }

    /// The pieces read from the guest so far.
    fn reads(&self) -> usize {
        std::fs::read_to_string(self.guest.join("log")).unwrap_or_default().lines().filter(|l| l.contains(" dd if=")).count()
    }

    fn refused(&mut self, p: Value, holds: &str) {
        let mut dry = p.clone();
        dry["dry_run"] = json!(true);
        let answer = self.call(dry).expect("a dry run answers");
        assert_eq!(answer["supported"], false, "{answer}");
        assert!(answer["reason"].as_str().is_some_and(|r| r.contains(holds)), "{answer}");
        let error = self.call(p).expect_err("refused");
        assert!(error.contains(holds), "{error}");
        assert_eq!((self.reads(), self.ran.borrow().len()), (0, 0), "nothing is copied or run");
    }
}

fn native(abi: &str) -> String {
    format!("    primaryCpuAbi={abi}\n    versionCode=3 minSdk=24 targetSdk=36\n    flags=[ HAS_CODE ]")
}

#[test]
fn the_app_in_front_is_copied_once_and_run() {
    let mut f = Fake::new("front");
    // More than one piece.
    let apk = vec![7u8; (4 << 20) + 5];
    f.install(SHOP, &[("base.apk", &apk)], &native("x86_64"));
    f.front(SHOP);
    let dry = f.call(json!({"dry_run": true})).expect("dry run");
    assert_eq!(dry, json!({"supported": true, "from": {"device": "phone", "bundle_id": SHOP, "version": "2.1"}}));
    assert_eq!(f.reads(), 0);
    let first = f.call(json!({"steps": ["observe"]})).expect("run");
    let path = PathBuf::from(first["from"]["path"].as_str().expect("path"));
    assert_eq!(std::fs::read(&path).expect("the copy"), apk);
    assert_eq!((&first["from"]["copied"], &first["from"]["version"], &first["status"]), (&json!(true), &json!("2.1"), &json!("done")));
    assert_eq!(f.ran.borrow()[0], json!({"steps": ["observe"], "apk": path}));
    assert_eq!(f.reads(), 2);
    let second = f.call(json!({})).expect("again");
    assert_eq!((&second["from"]["copied"], second["from"]["path"].as_str()), (&json!(false), path.to_str()));
    assert_eq!(f.reads(), 2, "a second start copies nothing");
}

#[test]
fn a_named_app_with_splits_is_a_directory_and_another_build_is_copied_again() {
    let mut f = Fake::new("splits");
    f.install(SHOP, &[("base.apk", b"one"), ("split_config.x86_64.apk", b"libs")], &native("x86_64"));
    let first = f.call(json!({"bundle_id": SHOP})).expect("run");
    let dir = PathBuf::from(first["from"]["path"].as_str().expect("path"));
    assert!(dir.is_dir() && dir.join("base.apk").is_file() && dir.join("split_config.x86_64.apk").is_file(), "{first}");
    f.install(SHOP, &[("base.apk", b"two"), ("split_config.x86_64.apk", b"libs")], &native("x86_64"));
    let second = f.call(json!({"bundle_id": SHOP})).expect("run");
    assert_eq!(second["from"]["copied"], true);
    assert_ne!(second["from"]["path"], first["from"]["path"]);
}

#[test]
fn each_refusal_names_the_way_out_and_copies_nothing() {
    let mut f = Fake::new("refused");
    f.refused(json!({"bundle_id": "com.example.none"}), "isn't installed");
    f.front("com.launcher");
    f.refused(json!({}), "launcher");
    f.refused(json!({}), "com.example.other");
    f.install(SHOP, &[("base.apk", b"a")], &native("arm64-v8a"));
    f.refused(json!({"bundle_id": SHOP}), "this host's CPU runs x86_64");
    f.install(SHOP, &[("base.apk", b"a")], "    versionCode=3 minSdk=37 targetSdk=37");
    f.refused(json!({"bundle_id": SHOP}), "needs Android API 37");
    f.install("com.android.settings", &[("base.apk", b"a")], "    versionCode=3 minSdk=24\n    pkgFlags=[ SYSTEM HAS_CODE ]");
    f.refused(json!({"bundle_id": "com.android.settings"}), "system app");
    f.install(SHOP, &[("base.apk", b"a")], &native("x86_64"));
    f.host = Err("unsupported: host ART runs on Linux x86_64 and Apple silicon Macs only".into());
    f.refused(json!({"bundle_id": SHOP}), "Apple silicon Macs only");
}

#[test]
fn a_failed_read_and_a_wrong_call_are_errors_not_refusals() {
    let mut f = Fake::new("errors");
    std::fs::write(f.guest.join("pkg").join(SHOP), "error: device offline\n").expect("package");
    let error = f.call(json!({"bundle_id": SHOP, "dry_run": true})).expect_err("a failed read");
    assert!(error.contains("device offline"), "{error}");
    assert!(f.call(json!({"apk": "/a.apk"})).expect_err("both").contains("one of"));
    assert!(f.call(json!({"steps": ["fly"]})).is_err(), "a bad step is found before the device is read");
    assert!(f.call(json!({"bundle_id": "x; reboot"})).is_err());
    assert!(crate::host_app::call(&json!({"apk": "/a.apk", "dry_run": true})).expect_err("no device").contains("from_device"));
}

#[test]
fn a_canceled_copy_leaves_nothing() {
    let mut f = Fake::new("canceled");
    f.install(SHOP, &[("base.apk", b"abc")], &native("x86_64"));
    let seen = Rc::new(RefCell::new(Vec::new()));
    let (progress, canceled) = (seen.clone(), seen.clone());
    // Canceled as soon as the copy says how far it is.
    let hooks = sim_api_core::progress::CallHooks {
        canceled: Box::new(move || !canceled.borrow().is_empty()),
        progress: Box::new(move |p| {
            if p.phase == "copy" {
                progress.borrow_mut().push((p.done, p.total));
            }
        }),
    };
    let error = sim_api_core::progress::with_call_hooks(hooks, || f.call(json!({"bundle_id": SHOP}))).expect_err("canceled");
    assert!(error.contains("canceled"), "{error}");
    assert_eq!(*seen.borrow(), [(3, Some(3))]);
    assert_eq!(std::fs::read_dir(f.root.join("cache")).expect("cache").count(), 0);
}

/// A 64-bit arm64 Mach-O header for the iOS simulator.
fn program() -> Vec<u8> {
    let words: [u32; 14] = [0xfeed_facf, 0x0100_000c, 0, 2, 1, 24, 0, 0, 0x32, 24, 7, 0, 0, 0];
    words.iter().flat_map(|w| w.to_le_bytes()).collect()
}

fn simulator_app(at: &Path, id: &str) {
    std::fs::create_dir_all(at).expect("app");
    let plist = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><plist version=\"1.0\"><dict><key>CFBundleIdentifier</key><string>{id}</string>\
         <key>CFBundleExecutable</key><string>App</string><key>CFBundleShortVersionString</key><string>1.5</string></dict></plist>"
    );
    std::fs::write(at.join("Info.plist"), plist).expect("plist");
    std::fs::write(at.join("App"), program()).expect("program");
}

fn runtime(version: &str, build: &str) -> Runtime {
    Runtime {
        image_id: String::new(),
        runtime_id: format!("com.apple.CoreSimulator.SimRuntime.iOS-{}", version.replace('.', "-")),
        os: Some(AppleOs::Ios),
        version: version.into(),
        build: build.into(),
        state: "Ready".into(),
        deletable: true,
        bytes: None,
        last_used_unix: None,
        supported_architectures: vec!["arm64".into()],
        mount_path: None,
        parent_mount_path: None,
        kind: None,
        path: None,
    }
}

#[test]
fn a_simulators_app_is_cloned_and_checked_against_its_ios() {
    let root = Scratch::new("sa-from-ios");
    let data = root.join("data");
    let container = data.join("Containers/Bundle/Application/AAAA");
    simulator_app(&container.join("Shop.app"), SHOP);
    use crate::prefs::plist::{Plist, encode};
    let metadata = Plist::Dict([("MCMMetadataIdentifier".to_owned(), Plist::String(SHOP.to_owned()))].into_iter().collect());
    std::fs::write(container.join(sim_bundle::app_ios::METADATA), encode(&metadata).expect("encode")).expect("metadata");
    simulator_app(&root.join("runtime/Applications/Settings.app"), "com.apple.Preferences");
    let runtimes = || Ok(vec![runtime("26.5", "23F77"), runtime("18.0", "22A000")]);
    let hosts = Hosts {
        android: &|| Err("no".into()),
        ios: &|| Ok(()),
        runtimes: &runtimes,
        cache: Cache { root: root.join("cache"), limit: 1 << 30 },
        launch: &|_| Ok(json!({})),
    };
    let source = |runtime_id: &str, front: Option<&'static str>| IosSource {
        device: "UDID",
        data: data.clone(),
        runtime_root: Some(root.join("runtime")),
        runtime_id: runtime_id.into(),
        front: Box::new(move || Ok(front.map(str::to_owned))),
        hosts: &hosts,
        wanted: None,
        force: false,
        read: None,
    };
    let walked = "com.apple.CoreSimulator.SimRuntime.iOS-26-5";
    let ask = |dry_run, bundle_id: Option<&str>| Request { from: "UDID".into(), bundle_id: bundle_id.map(str::to_owned), dry_run };
    let take_of = |mut from: IosSource<'_>, req: Request| take(&mut from, &hosts, &req, "UDID", json!({}));

    let dry = take_of(source(walked, Some(SHOP)), ask(true, None)).expect("dry run");
    assert_eq!(dry, json!({"supported": true, "from": {"device": "UDID", "bundle_id": SHOP, "version": "1.5"}}));
    let first = take_of(source(walked, Some(SHOP)), ask(false, None)).expect("run");
    let copy = PathBuf::from(first["from"]["path"].as_str().expect("path"));
    assert!(copy.starts_with(root.join("cache")) && copy.ends_with("app/Shop.app") && copy.join("App").is_file(), "{first}");
    assert_eq!(first["from"]["copied"], true);
    let second = take_of(source(walked, Some(SHOP)), ask(false, None)).expect("again");
    assert_eq!(second["from"]["copied"], false);

    let reason = |from: IosSource<'_>, id: Option<&str>| {
        let answer = take_of(from, ask(true, id)).expect("dry run");
        assert_eq!(answer["supported"], false, "{answer}");
        answer["reason"].as_str().unwrap_or_default().to_owned()
    };
    assert!(reason(source(walked, Some("com.apple.springboard")), None).contains("launcher"));
    assert!(reason(source(walked, None), None).contains("no app is in front"));
    assert!(reason(source(walked, None), Some("com.apple.Preferences")).contains("system app"));
    assert!(reason(source(walked, None), Some("com.example.none")).contains("isn't installed"));
    assert!(reason(source("com.apple.CoreSimulator.SimRuntime.iOS-18-0", None), Some(SHOP)).contains("hasn't been walked"));
    let mut from = source(walked, None);
    let mut p = json!({});
    from.look(SHOP).expect("read");
    from.run_params(&mut p, Path::new("/copy.app"));
    assert_eq!(p, json!({"app": "/copy.app", "runtime": "23F77"}));
}

#[test]
fn the_cache_lets_the_longest_unused_copies_go() {
    let root = Scratch::new("sa-from-cache");
    let cache = Cache { root: root.join("cache"), limit: 0 };
    let put = |key: &str| cache.entry(key, &|_| true, &|to| std::fs::write(to.join("f"), b"x").map_err(|e| e.to_string())).expect("put").1;
    assert!(put("a"));
    // Used more than an hour ago.
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(7200);
    std::fs::File::options().write(true).open(cache.root.join("a/used")).and_then(|f| f.set_modified(old)).expect("aged");
    assert!(put("b"));
    assert!(!cache.root.join("a").exists() && cache.root.join("b").exists(), "the one just made stays, over the limit or not");
}
