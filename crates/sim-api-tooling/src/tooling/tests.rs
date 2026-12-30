use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::*;

fn tmp(name: &str) -> sim_core::scratch::Scratch {
    let d = sim_core::scratch::Scratch::new(&format!("simee-tooling-{name}"));
    fs::create_dir_all(&d).expect("tmp");
    d
}

fn write(path: &Path, body: &str) {
    fs::create_dir_all(path.parent().expect("parent")).expect("dir");
    fs::write(path, body).expect("write");
}

const IMAGE_36: &str = "system-images/android-36/google_apis/arm64-v8a";
const IMAGE_35: &str = "system-images/android-35/default/arm64-v8a";

/// An SDK, two AVD homes (the second known only from the registry), a golden, an orphan and one
/// running emu: what a host with a few lanes has.
struct Fixture {
    root: sim_core::scratch::Scratch,
    sdk: PathBuf,
    home: PathBuf,
    lane: PathBuf,
    running: PathBuf,
}

impl Fixture {
    fn new(name: &str) -> Fixture {
        let root = tmp(name);
        let (sdk, home, lane, running) = (root.join("sdk"), root.join("avd"), root.join("lane-avd"), root.join("running"));
        // Images: one sdkmanager installed (package.xml), one emu -provision did.
        write(&sdk.join(IMAGE_36).join("system.img"), "system");
        write(&sdk.join(IMAGE_36).join("source.properties"), "Pkg.Revision=6\n");
        write(
            &sdk.join(IMAGE_36).join("package.xml"),
            "<r><localPackage path=\"system-images;android-36;google_apis;arm64-v8a\"><revision><major>6</major></revision></localPackage></r>",
        );
        write(&sdk.join(IMAGE_35).join("kernel-ranchu"), "kernel");
        write(&sdk.join(IMAGE_35).join("source.properties"), "Pkg.Revision=2\n");
        // A tag directory with no image is not an image.
        fs::create_dir_all(sdk.join("system-images/android-24/google_apis")).expect("empty tag");
        // simee's renderer, and the SDK's own emulator package, whose lib64 emu loads instead.
        let marker = emu_sdk::renderer::Marker { revision: "37.3.10".parse().expect("rev"), sha1: "ab".into(), url: "u".into() };
        let renderer = sdk.join("simee/renderer/37.3.10");
        write(&renderer.join(emu_sdk::renderer::MARKER), &marker.to_string());
        write(&renderer.join("lib64").join(emu_sdk::renderer::BACKEND), "lib");
        write(&sdk.join("emulator/source.properties"), "Pkg.Revision=38.0.0\n");
        write(&sdk.join("emulator/package.xml"), "<r/>");
        write(&sdk.join("emulator/lib64").join(emu_sdk::renderer::BACKEND), "lib");
        write(&sdk.join("platform-tools/source.properties"), "Pkg.Revision=37.0.3\n");
        write(&sdk.join(".downloads/repository2-3.xml"), "<x/>");
        write(&sdk.join(".downloads/emulator.zip.part"), "half");
        // The current home: one AVD on the 36 image, an orphan directory, a golden of that image.
        let pixel = home.join("pixel.avd");
        write(&home.join("pixel.ini"), &format!("path={}\n", pixel.display()));
        write(&pixel.join("config.ini"), &format!("image.sysdir.1={IMAGE_36}/\n"));
        fs::create_dir_all(home.join("gone.avd")).expect("orphan");
        let golden = home.join(".simee-golden/36_google_apis_arm64-v8a_abc");
        write(&golden.join("userdata.img"), "data");
        write(
            &golden.join("golden.ini"),
            &format!("disks=userdata.img:4\nimage=i\nshape=s\npackage={IMAGE_36}\nbuilt_unix=100\ncomplete=yes\n"),
        );
        // The lane's home: an AVD on the 35 image, and one whose image is gone.
        write(&lane.join("tv.ini"), &format!("path={}\n", lane.join("tv.avd").display()));
        write(&lane.join("tv.avd/config.ini"), &format!("image.sysdir.1={IMAGE_35}/\n"));
        write(&lane.join("old.ini"), &format!("path={}\n", lane.join("old.avd").display()));
        write(&lane.join("old.avd/config.ini"), "image.sysdir.1=system-images/android-21/default/arm64-v8a/\n");
        // pixel runs (this process stands in for its emu).
        write(
            &running.join(format!("pid_{}.ini", std::process::id())),
            &format!("avd.name=pixel\navd.dir={}\nport.serial=5554\nport.adb=5555\nemulator=simee\n", pixel.display()),
        );
        Fixture { root, sdk, home, lane, running }
    }

    fn scan(&self, sizes: bool) -> Scan {
        Scan {
            sdk_root: Some(self.sdk.clone()),
            homes: vec![
                Home { path: self.home.clone(), sources: vec!["env"] },
                Home { path: self.lane.clone(), sources: vec!["registry"] },
            ],
            running_dir: Some(self.running.clone()),
            sizes: sizes.into(),
            processes: Some(vec![(1, "launchd".into())]),
            args: |_| None,
            exe: |_| None,
            ffmpeg: sim_core::ffmpeg::Status::Missing { why: "ffmpeg isn't installed".into() },
        }
    }
}

fn items<'a>(v: &'a Value, kind: &str) -> Vec<&'a Value> {
    v["items"].as_array().expect("items").iter().filter(|i| i["kind"] == kind).collect()
}

fn item<'a>(v: &'a Value, kind: &str, id: &str) -> &'a Value {
    items(v, kind).into_iter().find(|i| i["id"] == id).unwrap_or_else(|| panic!("no {kind} {id} in {v:#}"))
}

#[test]
fn images_carry_references_use_and_who_installed_them() {
    let f = Fixture::new("images");
    let v = inventory(&f.scan(true), None).expect("inventory");
    assert_eq!(items(&v, "system_image").len(), 2, "the empty tag directory isn't an image");
    let i36 = item(&v, "system_image", "system-images;android-36;google_apis;arm64-v8a");
    assert_eq!(i36["revision"], "6");
    assert_eq!(i36["installed_by"], "sdkmanager");
    assert_eq!(i36["in_use"], true);
    assert_eq!(i36["in_use_by"], serde_json::json!(["emulator-5554"]));
    let refs: Vec<(&str, &str)> = i36["referenced_by"]
        .as_array()
        .expect("refs")
        .iter()
        .map(|r| (r["kind"].as_str().expect("k"), r["id"].as_str().expect("id")))
        .collect();
    assert_eq!(refs, [("avd", "pixel"), ("golden", "36_google_apis_arm64-v8a_abc")]);
    assert!(i36["bytes"].as_u64().expect("bytes") > 0 || cfg!(windows), "allocated bytes");

    let i35 = item(&v, "system_image", "system-images;android-35;default;arm64-v8a");
    assert_eq!(i35["installed_by"], "simee", "source.properties and no package.xml");
    assert_eq!(i35["in_use"], false);
    assert_eq!(i35["referenced_by"][0]["id"], "tv", "referenced from the registry's home");
    assert_eq!(i35["referenced_by"][0]["home"], serde_json::json!(f.lane));
}

#[test]
fn an_image_no_scanned_home_uses_says_so() {
    let f = Fixture::new("unref");
    let mut scan = f.scan(false);
    scan.homes.truncate(1);
    let v = inventory(&scan, Some("system_image")).expect("inventory");
    let i35 = item(&v, "system_image", "system-images;android-35;default;arm64-v8a");
    assert_eq!(i35["referenced_by"], serde_json::json!([]));
    assert!(i35["note"].as_str().expect("note").contains("no AVD or golden"));
}

#[test]
fn renderer_and_sdk_emulator_say_which_emu_loads() {
    let f = Fixture::new("renderer");
    let v = inventory(&f.scan(false), None).expect("inventory");
    assert_eq!(v["renderer_lib64"], serde_json::json!(f.sdk.join("emulator/lib64")));
    let r = item(&v, "renderer", "emulator;37.3.10");
    assert_eq!(r["loaded"], false);
    assert_eq!(r["managed"], true);
    assert_eq!(r["installed_by"], "simee");
    assert_eq!(r["in_use"], true, "a simee emu runs and may have it mapped");
    let n = r["note"].as_str().expect("note");
    assert!(n.contains("the SDK's emulator package, r38"), "{n}");
    let e = item(&v, "sdk_emulator", "emulator");
    assert_eq!(e["revision"], "38");
    assert_eq!(e["loaded"], true);
    assert_eq!(e["managed"], false, "sdkmanager's: listed, never managed");
    assert_eq!(e["in_use"], true);

    // Which source loads, and which are installed (#3098): Google's by default.
    let pin = emu_sdk::fork::pin().expect("pin").release;
    let src = &v["renderer_source"];
    assert_eq!(src["selected"], "prebuilt", "{src}");
    assert_eq!(src["installed"], serde_json::json!({"prebuilt": true, "fork": []}));
    assert_eq!(src["fork_pin"], pin.as_str());
    // A fork install of the pinned tag is listed; Google's still loads unless the setting says fork.
    let fork = emu_sdk::fork::dir(&f.sdk, &pin);
    write(&fork.join("lib64").join(emu_sdk::renderer::BACKEND), "fork backend");
    let marker = emu_sdk::fork::Marker {
        release: pin.clone(),
        asset: "a.tar.gz".into(),
        sha256: "ab".repeat(32),
        base: "sdk-package r38".into(),
        lavapipe: None,
    };
    write(&fork.join(emu_sdk::fork::MARKER), &marker.to_string());
    let v = inventory(&f.scan(false), None).expect("inventory");
    let src = &v["renderer_source"];
    assert_eq!(src["installed"]["fork"], serde_json::json!([pin]));
    // The source in force loads: the fork's on Linux and Apple silicon, Google's elsewhere, unless SIMEE_RENDERER_SOURCE says.
    let prefer = emu_sdk::fork::preference().to_string();
    assert_eq!((&src["selected"], &src["preference"]), (&serde_json::json!(prefer), &serde_json::json!(prefer)), "{src}");
    // Google's copy under the fork is the SDK package here, so simee's own isn't it.
    assert!(item(&v, "renderer", "emulator;37.3.10")["under_fork"].is_null());
    fs::rename(f.sdk.join("emulator"), f.sdk.join("emulator.off")).expect("mv");
    let v = inventory(&f.scan(false), None).expect("inventory");
    let r = item(&v, "renderer", "emulator;37.3.10");
    let fork_loads = prefer == "fork";
    assert_eq!((r["loaded"] == true, r["under_fork"] == true), (!fork_loads, fork_loads), "{r}");
    assert!(super::policy::renderer_in_force(r), "checked and updated either way: {r}");
    fs::rename(f.sdk.join("emulator.off"), f.sdk.join("emulator")).expect("mv");
    fs::remove_dir_all(emu_sdk::fork::root(&f.sdk)).expect("rm");

    // An older SDK package loses to simee's newer renderer, and says so.
    write(&f.sdk.join("emulator/source.properties"), "Pkg.Revision=37.2.13\n");
    let v = inventory(&f.scan(false), None).expect("inventory");
    assert_eq!(item(&v, "renderer", "emulator;37.3.10")["loaded"], true);
    assert_eq!(item(&v, "sdk_emulator", "emulator")["loaded"], false);

    // Without the SDK's package, simee's renderer is the one loaded.
    fs::remove_dir_all(f.sdk.join("emulator")).expect("rm");
    let v = inventory(&f.scan(false), None).expect("inventory");
    assert!(items(&v, "sdk_emulator").is_empty());
    assert_eq!(item(&v, "renderer", "emulator;37.3.10")["loaded"], true);
}

#[test]
fn a_bad_renderer_override_is_reported_while_the_lenient_choice_stays() {
    use super::renderer_override_error;
    let f = Fixture::new("renderer-override");
    let empty = f.sdk.join("not-a-renderer");
    fs::create_dir_all(&empty).expect("mkdir");
    assert_eq!(renderer_override_error(&f.sdk, None), None, "no override, no finding");
    let e = renderer_override_error(&f.sdk, Some((empty, "SIMEE_RENDERER"))).expect("a finding");
    assert!(e.contains("SIMEE_RENDERER") && e.contains("unset it"), "{e}");
    // The inventory still names what loads without the override.
    let v = inventory(&f.scan(false), None).expect("inventory");
    assert_eq!(v["renderer_lib64"], serde_json::json!(f.sdk.join("emulator/lib64")));
}

#[test]
fn ffmpeg_is_reported_found_or_missing_and_never_managed() {
    use sim_core::ffmpeg::{Origin, Report, Status};
    let f = Fixture::new("ffmpeg");
    let v = inventory(&f.scan(false), Some("ffmpeg")).expect("inventory");
    assert_eq!(items(&v, "ffmpeg").len(), 1);
    assert_eq!(items(&v, "renderer").len(), 0, "the kind filter holds");
    let i = item(&v, "ffmpeg", "ffmpeg");
    assert_eq!((i["found"].clone(), i["usable"].clone(), i["managed"].clone()), (false.into(), false.into(), false.into()));
    let note = i["note"].as_str().expect("note");
    assert!(note.contains("isn't installed") && note.contains("SIMEE_FFMPEG") && note.contains("kept as H.264"), "{note}");

    let report = |audio| Report {
        path: "/usr/bin/ffmpeg".into(),
        origin: Origin::Path,
        version: "7.1.1".into(),
        video: true,
        audio,
        sync: Some("-fps_mode"),
        unknown_options: Vec::new(),
    };
    let found = Scan { ffmpeg: Status::Found(report(Some("libopus"))), ..f.scan(false) };
    let i = item(&inventory(&found, Some("ffmpeg")).expect("inventory"), "ffmpeg", "ffmpeg").clone();
    assert_eq!(i["found"], true);
    assert_eq!(i["usable"], true);
    assert_eq!(i["revision"], "7.1.1");
    assert_eq!(i["path"], "/usr/bin/ffmpeg");
    assert_eq!(i["origin"], "path");
    assert_eq!(i["encoders"], serde_json::json!({"libvpx-vp9": true, "audio": "libopus"}));
    assert!(i.get("note").is_none());

    let lacking = Scan { ffmpeg: Status::Found(report(None)), ..f.scan(false) };
    let i = item(&inventory(&lacking, Some("ffmpeg")).expect("inventory"), "ffmpeg", "ffmpeg").clone();
    assert_eq!((i["found"].clone(), i["usable"].clone()), (true.into(), false.into()));
    assert!(i["note"].as_str().expect("note").contains("lacks libopus or opus"));

    // #1617: the encoders, but an ffmpeg too old for an option the transcode sets.
    let old = Report { sync: None, ..report(Some("libopus")) };
    let i = item(&inventory(&Scan { ffmpeg: Status::Found(old), ..f.scan(false) }, Some("ffmpeg")).expect("inventory"), "ffmpeg", "ffmpeg")
        .clone();
    assert_eq!(i["usable"], false);
    let note = i["note"].as_str().expect("note");
    assert!(note.contains("-fps_mode or -vsync") && note.contains("too old") && !note.contains("lacks"), "{note}");
}

#[test]
fn platform_tools_and_downloads() {
    let f = Fixture::new("tools");
    let v = inventory(&f.scan(false), None).expect("inventory");
    let pt = item(&v, "platform_tools", "platform-tools");
    assert_eq!(pt["revision"], "37.0.3");
    assert_eq!(pt["in_use"], false, "no adb among the processes");
    let d = item(&v, "downloads", ".downloads");
    assert_eq!(d["entries"], 2);
    assert_eq!(d["partial"], serde_json::json!(["emulator.zip.part"]));
}

#[test]
fn an_adb_server_from_platform_tools_puts_it_in_use() {
    let fx = Fixture::new("adb");
    let mut scan = fx.scan(false);
    let tools = |v: &Value| item(v, "platform_tools", "platform-tools").clone();
    // The server's argv[0] is the bare word `adb`: only its executable's path tells.
    scan.processes = Some(vec![(1, "launchd".into()), (900, "adb".into())]);
    scan.exe = |_| Some("/elsewhere/platform-tools/adb".into());
    assert_eq!(tools(&inventory(&scan, None).expect("inventory"))["in_use"], false, "another SDK's adb");
    scan.exe = |_| None;
    let t = tools(&inventory(&scan, None).expect("inventory"));
    assert_eq!(t["in_use"], Value::Null, "an adb whose path can't be read");
    assert!(t["note"].as_str().expect("note").contains("adb"), "{t:#}");
    thread_local!(static EXE: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) });
    EXE.with(|e| *e.borrow_mut() = fx.sdk.join("platform-tools").join("adb").display().to_string());
    scan.exe = |_| Some(EXE.with(|e| e.borrow().clone()));
    let t = tools(&inventory(&scan, None).expect("inventory"));
    assert_eq!(t["in_use"], true);
    assert_eq!(t["in_use_by"], serde_json::json!(["adb pid 900"]));
    #[cfg(unix)]
    {
        // Started through a symlink, as a package manager's `bin/adb` is.
        let link = fx.root.join("bin-adb");
        write(&fx.sdk.join("platform-tools/adb"), "");
        std::os::unix::fs::symlink(fx.sdk.join("platform-tools").join("adb"), &link).expect("link");
        EXE.with(|e| *e.borrow_mut() = link.display().to_string());
        assert_eq!(tools(&inventory(&scan, None).expect("inventory"))["in_use"], true, "a symlink to its adb");
    }
    scan.processes = None;
    assert_eq!(tools(&inventory(&scan, None).expect("inventory"))["in_use"], Value::Null, "no process listing");
}

#[test]
fn avds_orphans_and_goldens_in_every_home() {
    let f = Fixture::new("avds");
    let v = inventory(&f.scan(true), None).expect("inventory");
    let pixel = item(&v, "avd", "pixel");
    assert_eq!(pixel["in_use"], true);
    assert_eq!(pixel["image"], "system-images;android-36;google_apis;arm64-v8a");
    assert_eq!(pixel["home"], serde_json::json!(f.home));
    assert_eq!(pixel["managed"], false, "the user's own device");
    let tv = item(&v, "avd", "tv");
    assert_eq!(tv["in_use"], false);
    let old = item(&v, "avd", "old");
    assert_eq!(old["image"], Value::Null);
    assert!(old["note"].as_str().expect("note").contains("isn't installed"));
    // Whether its image is installed, as it boots: known missing in an SDK that is there.
    assert_eq!((pixel["image_installed"].clone(), old["image_installed"].clone()), (json!(true), json!(false)));

    let orphans = items(&v, "orphan_avd_dir");
    assert_eq!(orphans.len(), 1, "pixel.avd, tv.avd and old.avd have pointers: {orphans:#?}");
    assert_eq!(orphans[0]["id"], "gone.avd");
    assert_eq!(orphans[0]["empty"], true);
    assert_eq!(orphans[0]["in_use"], false);

    let g = item(&v, "golden", "36_google_apis_arm64-v8a_abc");
    assert_eq!(g["image"], "system-images;android-36;google_apis;arm64-v8a");
    assert_eq!(g["image_installed"], true);
    assert_eq!(g["in_use"], false);
    assert_eq!(g["last_used_unix"], 100);

    let homes = v["avd_homes"].as_array().expect("homes");
    assert_eq!(homes.len(), 2);
    assert_eq!(homes[1]["sources"], serde_json::json!(["registry"]));
    assert_eq!(homes[1]["exists"], true);
    assert_eq!(v["running"][0]["serial"], "emulator-5554");
}

#[test]
fn kind_filters_and_totals_add_up() {
    let f = Fixture::new("totals");
    let v = inventory(&f.scan(true), Some("avd")).expect("inventory");
    assert!(v["items"].as_array().expect("items").iter().all(|i| i["kind"] == "avd"));
    assert_eq!(v["totals"]["avd"]["count"], 3);
    let sum: u64 = v["items"].as_array().expect("items").iter().filter_map(|i| i["bytes"].as_u64()).sum();
    assert_eq!(v["bytes"], sum);
    assert_eq!(v["totals"]["avd"]["bytes"], sum);

    let v = inventory(&f.scan(false), None).expect("inventory");
    assert!(v.get("bytes").is_none(), "no sizes asked for");
    assert!(v["items"].as_array().expect("items").iter().all(|i| i.get("bytes").is_none()));

    assert!(kind_param(&serde_json::json!({"kind": "simulator"})).expect_err("unknown").contains("system_image"));
    assert_eq!(kind_param(&serde_json::json!({"kind": "xcode"})), Ok(Some("xcode")));
    assert_eq!(kind_param(&serde_json::json!({"kind": "golden"})), Ok(Some("golden")));
}

#[test]
fn no_sdk_still_scans_homes() {
    let f = Fixture::new("nosdk");
    let mut scan = f.scan(false);
    scan.sdk_root = None;
    let v = inventory(&scan, None).expect("inventory");
    assert!(v["note"].as_str().expect("note").contains("no Android SDK"));
    assert!(items(&v, "system_image").is_empty());
    assert_eq!(items(&v, "avd").len(), 3, "listed, each without an image");
}

#[test]
fn known_homes_puts_the_current_one_first_once() {
    let mut reg = registry::Registry::default();
    let cur = std::env::temp_dir().join("cur");
    let other = std::env::temp_dir().join("other");
    reg.note(registry::Kind::AvdHome, &other, 1);
    reg.note(registry::Kind::AvdHome, &cur, 1);
    let homes = known_homes(&cur, &[], reg);
    assert_eq!(homes, vec![Home { path: cur, sources: vec!["env", "registry"] }, Home { path: other, sources: vec!["registry"] }]);
}

#[test]
fn known_homes_adds_the_default_homes_after_the_current_one_each_once() {
    let mut reg = registry::Registry::default();
    let (cur, default, other) =
        (std::env::temp_dir().join("cur"), std::env::temp_dir().join("default"), std::env::temp_dir().join("other"));
    reg.note(registry::Kind::AvdHome, &default, 1);
    reg.note(registry::Kind::AvdHome, &other, 1);
    let homes = known_homes(&cur, &[default.clone(), cur.clone()], reg);
    assert_eq!(
        homes,
        vec![
            Home { path: cur, sources: vec!["env", "default"] },
            Home { path: default, sources: vec!["default", "registry"] },
            Home { path: other, sources: vec!["registry"] },
        ]
    );
}

#[test]
fn a_default_avd_home_keeps_the_image_its_avd_uses_when_the_env_names_another() {
    let f = Fixture::new("default-home");
    let elsewhere = f.root.join("elsewhere");
    fs::create_dir_all(&elsewhere).expect("empty home");
    let mut scan = f.scan(false);
    scan.homes = known_homes(&elsewhere, std::slice::from_ref(&f.home), Default::default());
    let v = inventory(&scan, Some("system_image")).expect("inventory");
    let i36 = item(&v, "system_image", "system-images;android-36;google_apis;arm64-v8a");
    assert_eq!(i36["referenced_by"][0]["id"], "pixel", "the default home's AVD is seen");
    let paths: Vec<&str> = v["avd_homes"].as_array().expect("homes").iter().filter_map(|h| h["path"].as_str()).collect();
    assert_eq!(paths, [elsewhere.to_str().expect("utf8"), f.home.to_str().expect("utf8")], "every scanned home is named");
    assert_eq!(v["avd_home_warnings"], serde_json::json!([]));
}

#[test]
fn the_default_homes_follow_every_variable_the_stock_tools_read() {
    let vars = |k: &str| match k {
        "ANDROID_EMULATOR_HOME" => Some(PathBuf::from("/emu")),
        "ANDROID_USER_HOME" => Some(PathBuf::from("/user")),
        "ANDROID_SDK_HOME" => Some(PathBuf::from("/sdkhome")),
        _ => None,
    };
    let homes = default_homes_with(&vars, Some(PathBuf::from("/h")));
    let want: Vec<PathBuf> = ["/emu/avd", "/user/avd", "/sdkhome/.android/avd", "/h/.android/avd"].iter().map(PathBuf::from).collect();
    assert_eq!(homes, want);
    assert_eq!(default_homes_with(&|_| None, None), Vec::<PathBuf>::new());
}

#[test]
fn an_image_an_android_user_home_avd_uses_is_kept_while_the_avd_home_names_another() {
    let f = Fixture::new("user-home");
    let user = f.root.join("user");
    // The AVD that uses the 35 image lives in $ANDROID_USER_HOME/avd.
    let avd_home = user.join("avd");
    write(&avd_home.join("tv.ini"), &format!("path={}\n", avd_home.join("tv.avd").display()));
    write(&avd_home.join("tv.avd/config.ini"), &format!("image.sysdir.1={IMAGE_35}/\n"));
    let elsewhere = f.root.join("elsewhere");
    fs::create_dir_all(&elsewhere).expect("env home");
    let u = user.clone();
    let defaults = default_homes_with(&move |k| (k == "ANDROID_USER_HOME").then(|| u.clone()), None);
    let mut scan = f.scan(false);
    scan.homes = known_homes(&elsewhere, &defaults, Default::default());
    let v = inventory(&scan, Some("system_image")).expect("inventory");
    let i35 = item(&v, "system_image", "system-images;android-35;default;arm64-v8a");
    assert_eq!(i35["referenced_by"][0]["id"], "tv");
}

#[test]
fn a_missing_home_is_no_warning_but_one_that_cant_be_read_is() {
    let f = Fixture::new("home-warnings");
    let (named, default) = (f.root.join("no-such-env-home"), f.root.join("no-such-default"));
    let mut scan = f.scan(false);
    scan.homes = known_homes(&named, std::slice::from_ref(&default), Default::default());
    let v = inventory(&scan, Some("system_image")).expect("inventory");
    assert_eq!(v["avd_home_warnings"], serde_json::json!([]), "a directory that isn't there holds no AVDs");
    assert_eq!(v["avd_homes"][0]["exists"], false);
    // A home that is a file can't be listed (as an unmounted or permission-denied one can't).
    let file = f.root.join("not-a-dir");
    write(&file, "x");
    scan.homes = known_homes(&file, &[], Default::default());
    let v = inventory(&scan, Some("system_image")).expect("inventory");
    let warnings = v["avd_home_warnings"].as_array().expect("warnings");
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].as_str().expect("text").contains("not-a-dir"), "{warnings:?}");
}

/// `storage` calls an AVD orphaned only when its image is known to be missing (#1495): one that
/// boots from an absolute `image.sysdir` outside the SDK is installed, and one whose image path is
/// on a volume that isn't there can't be told.
#[test]
fn an_avds_image_installed_is_resolved_the_way_it_boots() {
    let f = Fixture::new("image-installed");
    let outside = f.root.join("elsewhere/images/arm64-v8a");
    write(&outside.join("system.img"), "system");
    write(&f.lane.join("ext.ini"), &format!("path={}\n", f.lane.join("ext.avd").display()));
    write(&f.lane.join("ext.avd/config.ini"), &format!("image.sysdir.1={}/\n", outside.display()));
    let unmounted = f.root.join("Volumes/Ext/images/arm64-v8a");
    write(&f.lane.join("vol.ini"), &format!("path={}\n", f.lane.join("vol.avd").display()));
    write(&f.lane.join("vol.avd/config.ini"), &format!("image.sysdir.1={}/\n", unmounted.display()));
    let v = inventory(&f.scan(false), Some("avd")).expect("inventory");
    assert_eq!(item(&v, "avd", "ext")["image_installed"], true);
    assert_eq!(item(&v, "avd", "vol")["image_installed"], Value::Null);
    assert_eq!(item(&v, "avd", "old")["image_installed"], false);
}

#[cfg(unix)]
#[test]
fn an_image_a_running_emulator_uses_is_in_use_from_a_home_nobody_scanned() {
    let f = Fixture::new("running-unknown");
    // A stock emulator from a custom ANDROID_AVD_HOME: no scanned home lists its AVD.
    let custom = f.root.join("custom-avd/studio.avd");
    // An image only that emulator uses.
    let image = "system-images/android-34/default/arm64-v8a";
    write(&f.sdk.join(image).join("system.img"), "system");
    write(&custom.join("config.ini"), &format!("image.sysdir.1={image}/\n"));
    // A live process stands in for the stock emulator (a dead pid's advertisement is ignored).
    let mut child = std::process::Command::new("sleep").arg("60").spawn().expect("sleep");
    write(
        &f.running.join(format!("pid_{}.ini", child.id())),
        &format!("avd.name=studio\navd.dir={}\nport.serial=5560\nport.adb=5561\n", custom.display()),
    );
    // Its PID is a qemu started for `studio`: the advertisement stands.
    let scan = Scan { args: |_| Some("qemu-system-aarch64-headless -avd studio -no-window".into()), ..f.scan(false) };
    let v = inventory(&scan, Some("system_image")).expect("inventory");
    let i35 = item(&v, "system_image", "system-images;android-34;default;arm64-v8a");
    assert_eq!(i35["in_use"], true);
    assert_eq!(i35["in_use_by"], serde_json::json!(["emulator-5560"]));
    assert_eq!(i35["referenced_by"][0]["kind"], "running_avd");
    assert_eq!(i35["referenced_by"][0]["id"], "studio");
    assert!(i35["note"].is_null(), "something uses it: {i35:#}");
    // The same file after a crash, its PID now another program's (or gone): nothing runs `studio`.
    for args in [
        (|_| Some("/usr/bin/vim notes.txt".into())) as fn(i32) -> Option<String>,
        |_| Some("qemu-system-aarch64 -avd other".into()),
        |_| None,
    ] {
        let v = inventory(&Scan { args, ..f.scan(false) }, None).expect("inventory");
        assert_eq!(v["running"].as_array().map(|r| r.iter().filter(|r| r["avd"] == "studio").count()), Some(0), "{v:#}");
        let i34 = item(&v, "system_image", "system-images;android-34;default;arm64-v8a");
        assert_ne!(i34["in_use"], true, "{i34:#}");
    }
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(unix)]
#[test]
fn a_stale_stock_advertisement_for_a_scanned_avd_does_not_mark_it_in_use() {
    let f = Fixture::new("stale-ad");
    let pixel = f.home.join("pixel.avd");
    // pixel's fixture advertisement is simee's; replace it with a stock one (no `emulator=simee`).
    write(
        &f.running.join(format!("pid_{}.ini", std::process::id())),
        &format!("avd.name=pixel\navd.dir={}\nport.serial=5554\nport.adb=5555\n", pixel.display()),
    );
    let in_use = |args: fn(i32) -> Option<String>| {
        let v = inventory(&Scan { args, ..f.scan(false) }, Some("avd")).expect("inventory");
        item(&v, "avd", "pixel")["in_use"].clone()
    };
    assert_eq!(in_use(|_| Some("qemu-system-aarch64-headless -avd pixel -port 5554".into())), true, "a live qemu for it");
    assert_eq!(in_use(|_| Some("/usr/bin/vim pixel".into())), false, "a reused pid");
    assert_eq!(in_use(|_| Some("qemu-system-aarch64 -avd pixel2".into())), false, "a qemu for another AVD");
    assert_eq!(in_use(|_| None), false, "a pid that has gone");
}

/// An emulator can run a directory whose pointer is gone: an advertisement for it, a held lock, or
/// a stock emulator that may run it without a pid file keep it from reading idle.
#[cfg(unix)]
#[test]
fn an_orphan_directory_a_running_emulator_may_use_is_not_idle() {
    let f = Fixture::new("orphan-busy");
    let orphan = f.home.join("gone.avd");
    let state = |v: &Value| {
        let o = item(v, "orphan_avd_dir", "gone.avd");
        (o["in_use"].clone(), o["in_use_by"].clone())
    };
    let v = inventory(&f.scan(false), None).expect("inventory");
    assert_eq!(state(&v).0, false, "nothing runs it");

    // An advertisement for it (this process's parent stands in for its emu: alive, and the same
    // user's, which pid 1 isn't on a CI host).
    let ppid = std::os::unix::process::parent_id();
    write(
        &f.running.join(format!("pid_{ppid}.ini")),
        &format!("avd.name=gone\navd.dir={}\nport.serial=5556\nport.adb=5557\nemulator=simee\n", orphan.display()),
    );
    let v = inventory(&f.scan(false), None).expect("inventory");
    assert_eq!(state(&v), (serde_json::json!(true), serde_json::json!(["emulator-5556"])));
    fs::remove_file(f.running.join(format!("pid_{ppid}.ini"))).expect("rm");

    // A stock emulator running, which writes no pid file: unknown, never idle.
    let mut scan = f.scan(false);
    scan.processes = Some(vec![(1, "launchd".into()), (9, "/sdk/emulator/qemu/darwin-aarch64/qemu-system-aarch64".into())]);
    let v = inventory(&scan, None).expect("inventory");
    assert_eq!(state(&v).0, Value::Null);
    assert!(item(&v, "orphan_avd_dir", "gone.avd")["note"].as_str().expect("note").contains("stock emulator"));

    // Processes that can't be listed: unknown too.
    scan.processes = None;
    let v = inventory(&scan, None).expect("inventory");
    assert_eq!(state(&v).0, Value::Null);
}

#[test]
fn an_avd_directory_another_homes_pointer_names_is_not_an_orphan() {
    let f = Fixture::new("orphan-across");
    write(&f.lane.join("shared.ini"), &format!("path={}\n", f.home.join("gone.avd").display()));
    write(&f.home.join("gone.avd/config.ini"), &format!("image.sysdir.1={IMAGE_35}/\n"));
    let v = inventory(&f.scan(false), None).expect("inventory");
    assert!(items(&v, "orphan_avd_dir").is_empty(), "{:#?}", items(&v, "orphan_avd_dir"));
    assert_eq!(item(&v, "avd", "shared")["home"], serde_json::json!(f.lane));
}

#[test]
fn a_same_named_idle_avd_in_another_home_is_not_running() {
    let f = Fixture::new("same-name");
    write(&f.lane.join("pixel.ini"), &format!("path={}\n", f.lane.join("pixel.avd").display()));
    write(&f.lane.join("pixel.avd/config.ini"), &format!("image.sysdir.1={IMAGE_35}/\n"));
    let v = inventory(&f.scan(false), Some("avd")).expect("inventory");
    let pixels: Vec<&Value> = items(&v, "avd").into_iter().filter(|a| a["id"] == "pixel").collect();
    assert_eq!(pixels.len(), 2);
    for p in pixels {
        let running = p["home"] == serde_json::json!(f.home);
        assert_eq!(p["in_use"], running, "{p:#}");
    }
}

#[test]
fn a_running_stock_emulator_makes_idle_images_unknown() {
    let fx = Fixture::new("stock");
    let mut scan = fx.scan(false);
    scan.processes = Some(vec![(1, "launchd".into()), (4242, "/sdk/emulator/emulator".into())]);
    let r = inventory(&scan, Some("system_image")).expect("inventory");
    assert_eq!(r["stock_emulators_running"], true);
    let items = r["items"].as_array().expect("items");
    let idle = items.iter().filter(|i| i["in_use"] == Value::Null).collect::<Vec<_>>();
    assert!(!idle.is_empty(), "{r:#}");
    for i in idle {
        assert!(i["note"].as_str().expect("note").contains("stock emulator"), "{i:#}");
    }
    assert!(items.iter().any(|i| i["in_use"] == true), "claimed images stay in use");
    assert!(items.iter().all(|i| i["in_use"] != false), "no image claims idle while one may run");
}

#[test]
fn stock_emulator_processes_are_recognized() {
    assert!(is_stock_emulator("/Users/x/Library/Android/sdk/emulator/qemu/darwin-aarch64/qemu-system-aarch64"));
    assert!(is_stock_emulator("/sdk/emulator/emulator"));
    assert!(is_stock_emulator("qemu-system-x86_64"));
    assert!(!is_stock_emulator("/usr/bin/emu"));
    assert!(!is_stock_emulator("emulator-helper"));
}

#[test]
fn a_registry_note_names_the_error_and_the_kept_files() {
    assert_eq!(registry_note(None, &[]), None);
    let n = registry_note(Some("bad".into()), &["/s/registry.json.corrupt-5".into()]).expect("note");
    assert!(n.starts_with("bad; ") && n.contains("registry.json.corrupt-5"), "{n}");
}

fn running_at(pid: i32) -> Running {
    Running { pid, avd_name: "pixel".into(), console_port: 5554, adb_port: 5555, avd_dir: None, simee: true }
}

#[test]
fn ps_listings_parse_or_say_they_cant_be_read() {
    let ps = parse_processes("    1 /sbin/launchd\n  812 /sdk/emulator/emulator\n").expect("rows");
    assert_eq!(ps, vec![(1, "/sbin/launchd".to_owned()), (812, "/sdk/emulator/emulator".to_owned())]);
    assert_eq!(parse_processes(""), None);
    assert_eq!(parse_processes("ps: unrecognized option: x\nBusyBox v1.36\n"), None);
}

#[test]
fn an_unlistable_host_makes_idle_images_unknown_with_its_own_note() {
    assert_eq!(stock_emulator_among(None, &[]), None);
    let fx = Fixture::new("noproc");
    let mut scan = fx.scan(false);
    scan.processes = None;
    let r = inventory(&scan, Some("system_image")).expect("inventory");
    assert_eq!(r["stock_emulators_running"], Value::Null);
    let items = r["items"].as_array().expect("items");
    let unknown = items.iter().filter(|i| i["in_use"] == Value::Null).collect::<Vec<_>>();
    assert!(!unknown.is_empty(), "{r:#}");
    for i in unknown {
        assert!(i["note"].as_str().expect("note").contains("can't list processes"), "{i:#}");
    }
    assert!(items.iter().all(|i| i["in_use"] != false));
    assert!(items.iter().any(|i| i["in_use"] == true), "claimed images stay in use");
}

#[test]
fn simees_own_emulator_named_emulator_is_not_a_stock_one() {
    let procs = vec![(1, "launchd".to_owned()), (812, "/shim/emulator/emulator".to_owned())];
    assert_eq!(stock_emulator_among(Some(&procs), &[]), Some(true));
    assert_eq!(stock_emulator_among(Some(&procs), &[running_at(812)]), Some(false));
    assert_eq!(stock_emulator_among(Some(&procs), &[running_at(900)]), Some(true), "another pid's file excuses nothing");
    assert_eq!(stock_emulator_among(Some(&procs[..1]), &[]), Some(false));
}

#[test]
fn only_pure_tightening_of_the_policy_skips_a_person() {
    use serde_json::json;
    for p in [
        json!({"download": "auto"}),
        json!({"apply": "ask"}),
        json!({"window": "00:00-23:59"}),
        json!({"lock": "/l"}),
        json!({"snapshot_lock": true}),
        json!({"delete": 1}),
    ] {
        assert!(policy_loosens(&p), "{p}");
    }
    for p in [
        json!({}),
        json!({"download": null, "window": null}),
        json!({"apply": "never", "delete": "never"}),
        json!({"window": "none"}),
        json!({"snapshot_lock": false}),
    ] {
        assert!(!policy_loosens(&p), "{p}");
    }
    assert!(pin_loosens(&json!({"item": "x", "unpin": true})));
    assert!(!pin_loosens(&json!({"item": "x"})) && !pin_loosens(&json!({"unpin": false})));
}

/// `tooling_check` over recorded manifests (emu-sdk's testdata), cached so nothing is fetched:
/// platform-tools stable 37.0.3 (dev 38), google-xr stable 7 (dev 8).
mod check_tests {
    use serde_json::json;

    use super::*;

    const XR: &str = "system-images;android-34;google-xr;arm64-v8a";

    struct World {
        _root: sim_core::scratch::Scratch,
        sdk: PathBuf,
        state: PathBuf,
    }

    impl World {
        /// An SDK with platform-tools 37.0.1, the XR image at `xr` (marked from `xr_channel`) and
        /// an image no manifest lists. With `cached`, the manifests are in the download cache.
        fn new(name: &str, xr: &str, xr_channel: Option<&str>, cached: bool) -> World {
            let root = tmp(name);
            let (sdk, state) = (root.join("sdk"), root.join("state"));
            write(&sdk.join("platform-tools/source.properties"), "Pkg.Revision=37.0.1\n");
            let image = sdk.join("system-images/android-34/google-xr/arm64-v8a");
            write(&image.join("system.img"), "x");
            write(&image.join("source.properties"), &format!("Pkg.Revision={xr}\n"));
            if let Some(c) = xr_channel {
                emu_sdk::local::write_marker(&image, c, xr).expect("marker");
            }
            let other = sdk.join("system-images/android-99/default/arm64-v8a");
            write(&other.join("system.img"), "x");
            write(&other.join("source.properties"), "Pkg.Revision=3\n");
            fs::create_dir_all(&state).expect("state");
            if cached {
                let sdk_handle = emu_sdk::Sdk::new(&sdk).expect("sdk");
                let put = |url: &str, body: &str| write(&sdk_handle.cache_path(url), body);
                put(&emu_sdk::repository_url(), include_str!("../../../emu-sdk/testdata/repository2-3.xml"));
                put(
                    &emu_sdk::sites_url(),
                    r#"<common:site-list xmlns:sdk="http://schemas.android.com/sdk/android/addons-list/5" xmlns:common="http://schemas.android.com/repository/android/sites-common/1" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance"><site xsi:type="sdk:sysImgSiteType"><displayName>XR</displayName><url>sys-img/google_xr/sys-img2-3.xml</url></site></common:site-list>"#,
                );
                put(
                    &format!("{}sys-img/google_xr/sys-img2-3.xml", emu_sdk::repository_base()),
                    include_str!("../../../emu-sdk/testdata/sys-img-google_xr.xml"),
                );
            }
            World { _root: root, sdk, state }
        }

        fn check(&self, opts: &check::Options) -> Value {
            let scan = Scan {
                sdk_root: Some(self.sdk.clone()),
                homes: vec![],
                running_dir: None,
                sizes: Sizes::None,
                processes: None,
                args: emu_avd::process_args,
                exe: |_| None,
                ffmpeg: sim_core::ffmpeg::Status::Missing { why: "ffmpeg isn't installed".into() },
            };
            let inv = inventory(&scan, None).expect("inventory");
            check::run(Some(&self.sdk), &inv, opts, Some(&self.state)).expect("check")
        }
    }

    fn offline(channel: &'static str) -> check::Options {
        check::Options { channel, refresh: false, offline: true, platform: None }
    }

    fn status(r: &Value, id: &str) -> String {
        let i = r["items"].as_array().expect("items").iter().find(|i| i["id"] == id).unwrap_or_else(|| panic!("no {id} in {r}"));
        i["status"].as_str().expect("status").to_owned()
    }

    #[test]
    fn an_older_package_has_an_update_and_what_no_manifest_lists_is_unknown() {
        let w = World::new("check-basic", "7", None, true);
        let r = w.check(&offline("stable"));
        assert_eq!(status(&r, "platform-tools"), "update");
        assert_eq!(
            r["items"].as_array().expect("items").iter().find(|i| i["id"] == "platform-tools").expect("pt")["newest"]["revision"],
            "37.0.3"
        );
        assert_eq!(status(&r, XR), "up_to_date");
        assert_eq!(status(&r, "system-images;android-99;default;arm64-v8a"), "unknown");
        assert_eq!((r["updates"].clone(), r["stale"].clone()), (json!(1), json!(false)));
        // The SDK's own emulator package isn't listed.
        assert!(r["items"].as_array().expect("items").iter().all(|i| i["kind"] != "sdk_emulator"));
    }

    #[test]
    fn a_package_follows_its_install_channel_and_is_never_downgraded() {
        // Installed from dev (marker): current at 8, and an update when at 7.
        assert_eq!(status(&World::new("check-dev8", "8", Some("dev"), true).check(&offline("stable")), XR), "up_to_date");
        let r = World::new("check-dev7", "7", Some("dev"), true).check(&offline("stable"));
        assert_eq!(status(&r, XR), "update");
        // sdkmanager's dev r8, no marker, following stable: ahead of stable's 7.
        let r = World::new("check-ahead", "8", None, true).check(&offline("stable"));
        assert_eq!(status(&r, XR), "ahead");
        assert_eq!(r["updates"], 1, "only platform-tools");
    }

    #[test]
    fn with_no_manifests_nothing_reads_as_up_to_date() {
        let w = World::new("check-empty", "7", None, false);
        let r = w.check(&offline("stable"));
        assert!(r["items"].as_array().expect("items").iter().all(|i| i["status"] == "unknown"), "{r}");
        assert_eq!((r["stale"].clone(), r["updates"].clone()), (json!(true), json!(0)));
        assert!(r["stale_reason"].as_str().expect("reason").contains("no manifest could be read"));
        assert!(r["errors"].as_array().is_some_and(|e| !e.is_empty()));
    }

    #[test]
    fn the_result_is_kept_for_the_hint_and_a_pinned_update_isnt_hinted() {
        let w = World::new("check-hint", "7", None, true);
        assert!(check::due(&w.state) && check::hint(&w.state).is_none());
        w.check(&offline("stable"));
        assert!(!check::due(&w.state), "a check just ran: the daily one waits");
        assert_eq!(check::hint(&w.state).as_deref(), Some("1 tooling update available: `simee tooling check` lists them"));
        policy::pin(&w.state, &vec![("platform-tools".to_owned(), None)], Some("platform-tools"), false).expect("pin");
        let r = w.check(&offline("stable"));
        let pt = r["items"].as_array().expect("items").iter().find(|i| i["id"] == "platform-tools").expect("pt").clone();
        assert_eq!((pt["status"].clone(), pt["pinned"].clone()), (json!("update"), json!(true)));
        assert_eq!(check::hint(&w.state), None);
    }

    #[test]
    fn parameters_are_checked() {
        use check::{Options, options};
        assert_eq!(options(&json!({})).expect("defaults"), Options { channel: "stable", refresh: false, offline: false, platform: None });
        assert_eq!(
            options(&json!({"channel": "beta", "refresh": true})).expect("beta"),
            Options { channel: "beta", refresh: true, offline: false, platform: None }
        );
        assert!(options(&json!({"channel": "nightly"})).is_err());
        let e = options(&json!({"channel": "banana"})).expect_err("unknown channel");
        assert_eq!(e, "invalid argument: `channel` is one of stable, beta, dev, canary, not 'banana'");
        assert!(options(&json!({"refresh": true, "offline": true})).is_err());
        assert_eq!(options(&json!({"platform": "ios"})).expect("ios").platform, Some("ios"));
        assert_eq!(options(&json!({"platform": "android"})).expect("android").platform, Some("android"));
        assert!(options(&json!({"platform": "windows"})).is_err());
    }

    #[test]
    fn inventory_kinds_belong_to_their_platform() {
        use super::options;
        assert_eq!(options(&json!({})).expect("defaults"), (None, true, None));
        assert_eq!(options(&json!({"kind": "sim_runtime", "sizes": false})).expect("apple kind"), (Some("sim_runtime"), false, None));
        assert_eq!(options(&json!({"platform": "ios", "kind": "xcode"})).expect("ios"), (Some("xcode"), true, Some("ios")));
        assert!(options(&json!({"platform": "ios", "kind": "avd"})).expect_err("android kind").contains("Android's"));
        // ffmpeg is the host's, for iOS recordings too.
        assert_eq!(options(&json!({"platform": "ios", "kind": "ffmpeg"})).expect("ffmpeg"), (Some("ffmpeg"), true, Some("ios")));
        let v = ios_inventory(Some("ffmpeg"), Sizes::None).expect("ffmpeg alone answers on any host");
        assert_eq!((v["platform"].as_str(), v["items"].as_array().map(Vec::len)), (Some("ios"), Some(1)));
        assert_eq!(v["items"][0]["kind"], "ffmpeg");
        assert!(options(&json!({"platform": "android", "kind": "sim_device"})).expect_err("apple kind").contains("Apple's"));
        assert!(options(&json!({"kind": "simulator"})).expect_err("unknown").contains("sim_runtime"));
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn apples_half_says_it_needs_macos_elsewhere() {
        assert!(super::apple::inventory(None, Sizes::None).expect_err("not macOS").contains("macOS"));
        assert!(super::apple::check(true, None).expect_err("not macOS").contains("macOS"));
    }
}

#[test]
fn the_desktop_download_goes_through_the_download_class() {
    use sim_core::tooling_policy::Decision;
    let state = tmp("desktop-decision");
    assert_eq!(download_decision_in(&state, "simee-desktop", "0.4.0"), Decision::Ask(None));
    write(&state.join(policy::FILE), r#"{"policy": {"download": "never"}}"#);
    assert!(matches!(download_decision_in(&state, "simee-desktop", "0.4.0"), Decision::Refuse(w) if w.contains("`never`")));
    write(&state.join(policy::FILE), r#"{"pins": ["simee-desktop"]}"#);
    assert!(matches!(download_decision_in(&state, "simee-desktop", "0.4.0"), Decision::Refuse(w) if w.contains("pinned")));
    let lock = state.join("my.lock");
    write(&lock, r#"{"version": 1, "packages": [{"id": "simee-desktop", "revision": "0.4.0"}]}"#);
    write(&state.join(policy::FILE), &format!(r#"{{"policy": {{"download": "auto"}}, "lock": {:?}}}"#, lock.display().to_string()));
    assert_eq!(download_decision_in(&state, "simee-desktop", "0.4.0"), Decision::Allow);
    assert!(matches!(download_decision_in(&state, "simee-desktop", "0.5.0"), Decision::Ask(Some(_))));
    let _ = fs::remove_dir_all(&state);
}

#[test]
fn a_broken_policy_file_asks_with_why() {
    use sim_core::tooling_policy::Decision;
    let state = tmp("desktop-decision-broken");
    write(&state.join(policy::FILE), r#"{"policy": {"download": "never""#);
    match download_decision_in(&state, "simee-desktop", "0.4.0") {
        Decision::Ask(Some(note)) => assert!(note.contains("doesn't parse") && note.contains(policy::FILE), "{note}"),
        other => panic!("{other:?}"),
    }
    let _ = fs::remove_dir_all(&state);
}

#[test]
fn an_advertised_stock_emulator_counts_as_running_and_a_simee_one_does_not() {
    let stock = Running { simee: false, ..running_at(7) };
    assert_eq!(stock_running(Some(false), std::slice::from_ref(&stock)), Some(true), "it is identified, not unidentified");
    assert_eq!(stock_running(None, &[stock]), Some(true));
    assert_eq!(stock_running(Some(false), &[running_at(7)]), Some(false));
    assert_eq!(stock_running(None, &[running_at(7)]), None);
    assert_eq!(stock_running(Some(true), &[]), Some(true));
}
