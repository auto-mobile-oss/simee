//! `tooling_images` over a temporary SDK and AVD home, and over fake install lookups: no device,
//! no network, no archive.

use std::cell::RefCell;
use std::path::Path;

use emu_sdk::Sdk;
use emu_sdk::license::Terms;
use serde_json::{Value, json};

use super::*;
use crate::tooling::install::{How, InstallOptions, Resolved};

const ABI: &str = "arm64-v8a";

fn found(images: &[&str]) -> Found {
    Ok(Some((PathBuf::from("/p/simee.toml"), Project { images: images.iter().map(|s| (*s).to_owned()).collect(), ..Default::default() })))
}

fn opts(p: Value, project: &Found) -> Options {
    options(&p, ABI, project).expect("options")
}

#[test]
fn short_names_resolve_to_the_hosts_abi_and_a_bad_one_is_refused() {
    let o = opts(json!({"action": "install", "images": ["36", "36/play", "37.0/google_apis_ps16k"]}), &Ok(None));
    let packages: Vec<String> = o.images.iter().map(|(_, s)| s.package()).collect();
    assert_eq!(
        packages,
        [
            "system-images;android-36;google_apis;arm64-v8a",
            "system-images;android-36;google_apis_playstore;arm64-v8a",
            "system-images;android-37.0;google_apis_ps16k;arm64-v8a",
        ]
    );
    assert!(options(&json!({"action": "install", "images": ["36/../x"]}), ABI, &Ok(None)).is_err(), "an unknown short name");
    assert!(options(&json!({"action": "install", "images": "36"}), ABI, &Ok(None)).expect_err("a string").contains("list of short names"));
    assert!(options(&json!({"action": "wipe"}), ABI, &Ok(None)).expect_err("action").contains("list, install or remove"));
}

#[test]
fn install_takes_the_project_files_images_and_remove_needs_names() {
    let o = opts(json!({"action": "install"}), &found(&["36", "34/play"]));
    assert!(o.from_project && o.images.len() == 2 && !o.dry_run);
    let err = options(&json!({"action": "install"}), ABI, &Ok(None)).expect_err("nothing to install");
    assert!(err.contains("no project file"), "{err}");
    let bad: Found = Err("simee.toml: unknown key".into());
    assert!(options(&json!({"action": "install"}), ABI, &bad).expect_err("unreadable").contains("unknown key"));
    assert!(options(&json!({"action": "remove"}), ABI, &found(&["36"])).expect_err("remove names").contains("names what to remove"));
    assert!(opts(json!({"action": "remove", "images": ["36"]}), &Ok(None)).dry_run, "a remove is a dry run unless it says otherwise");
}

#[test]
fn what_changes_the_sdk_is_install_and_a_remove_run() {
    assert!(!changes(&json!({})) && !changes(&json!({"action": "list"})));
    assert!(changes(&json!({"action": "install"})) && !changes(&json!({"action": "install", "dry_run": true})));
    assert!(!changes(&json!({"action": "remove"})) && !changes(&json!({"action": "remove", "dry_run": true})));
    assert!(changes(&json!({"action": "remove", "dry_run": false})));
    assert!(installs(&json!({"action": "install"})) && !installs(&json!({"action": "remove"})));
}

fn download(path: &str) -> emu_sdk::Download {
    emu_sdk::Download {
        path: path.into(),
        revision: "1".parse().expect("revision"),
        api_level: None,
        tags: Vec::new(),
        channel: "stable".into(),
        url: "file:///nowhere.zip".into(),
        size: 1_000,
        sha1: "0".repeat(40),
    }
}

#[test]
fn install_runs_each_named_image_through_the_install_path() {
    let dir = sim_core::scratch::Scratch::new("simee-images-install");
    let sdk = Sdk::new(dir.join("sdk")).expect("sdk");
    let asked = RefCell::new(Vec::new());
    let resolve = |_: &str, io: &InstallOptions| -> Resolved {
        asked.borrow_mut().push(format!("{}/{}/{}", io.api.clone().unwrap_or_default(), io.tag, io.abi));
        Ok(Some((download(&emu_sdk::system_image_path(io.api.as_deref().unwrap_or(""), &io.tag, &io.abi)), How::Package)))
    };
    let have = |_: &str, io: &InstallOptions| (io.api.as_deref() == Some("35")).then(|| "have".to_owned());
    let v = InstallView {
        sdk: &sdk,
        state: &dir,
        free: &|_: &Path| Some(u64::MAX),
        minute: None,
        have: &have,
        resolve: &resolve,
        terms: &|_| Terms::android_sdk(),
        env_accepts: false,
    };
    let o = opts(json!({"action": "install", "images": ["36", "36/play", "35"], "dry_run": true, "confirm": true}), &Ok(None));
    let out = install(&v, &o).expect("install");
    assert_eq!(out["action"], "install");
    let statuses: Vec<(&str, &str)> = out["results"]
        .as_array()
        .expect("results")
        .iter()
        .map(|r| (r["image"].as_str().expect("i"), r["status"].as_str().expect("s")))
        .collect();
    assert_eq!(statuses, [("36", "would_install"), ("36/play", "would_install"), ("35", "have")]);
    assert_eq!(*asked.borrow(), [format!("36/google_apis/{ABI}"), format!("36/google_apis_playstore/{ABI}")]);
    assert_eq!(out["results"][1]["id"], "system-images;android-36;google_apis_playstore;arm64-v8a");
    // Without a yes the policy asks, as `tooling_install` does.
    let ask = install(&v, &opts(json!({"action": "install", "images": ["36"], "dry_run": false}), &Ok(None))).expect("install");
    assert_eq!(ask["needs_confirmation"], true);
    assert_eq!(ask["results"][0]["status"], "needs_confirmation");
}

#[cfg(unix)]
mod sdk_dir {
    use std::fs;
    use std::time::{Duration, SystemTime};

    use super::*;
    use crate::tooling::change::HostView;
    use crate::tooling::{Home, Scan, inventory};

    const IN_AVD: &str = "system-images;android-36;google_apis;arm64-v8a";

    struct World {
        root: sim_core::scratch::Scratch,
        sdk: Sdk,
        home: PathBuf,
        state: PathBuf,
    }

    fn write(path: &Path, body: &[u8]) {
        fs::create_dir_all(path.parent().expect("parent")).expect("dir");
        fs::write(path, body).expect("write");
    }

    impl World {
        fn new(name: &str) -> World {
            let root = sim_core::scratch::Scratch::new(&format!("simee-images-{name}"));
            let (sdk_dir, home, state) = (root.join("sdk"), root.join("avd"), root.join("state"));
            for dir in ["36/google_apis", "35/default", "34/google_apis_playstore"].map(|d| format!("system-images/android-{d}/arm64-v8a"))
            {
                write(&sdk_dir.join(&dir).join("system.img"), b"system");
                write(&sdk_dir.join(&dir).join("source.properties"), b"Pkg.Revision=3\n");
            }
            let pixel = home.join("pixel.avd");
            write(&home.join("pixel.ini"), format!("path={}\n", pixel.display()).as_bytes());
            write(&pixel.join("config.ini"), b"image.sysdir.1=system-images/android-36/google_apis/arm64-v8a/\n");
            let golden = home.join(".simee-golden/g1");
            write(&golden.join("userdata.img"), b"data");
            write(
                &golden.join("golden.ini"),
                b"disks=userdata.img:4\nimage=i\nshape=s\npackage=system-images/android-34/google_apis_playstore/arm64-v8a\nbuilt_unix=100\ncomplete=yes\n",
            );
            fs::create_dir_all(state.join("tooling")).expect("state");
            let mut sdk = Sdk::new(sdk_dir).expect("sdk");
            sdk.quiet = true;
            World { root, sdk, home, state }
        }

        fn scan(&self, sizes: bool) -> Scan {
            Scan {
                sdk_root: Some(self.sdk.root().to_path_buf()),
                homes: vec![Home { path: self.home.clone(), sources: vec!["env"] }],
                running_dir: Some(self.root.join("running")),
                sizes: sizes.into(),
                processes: Some(vec![(1, "launchd".into())]),
                args: |_| None,
                exe: |_| None,
                ffmpeg: sim_core::ffmpeg::Status::Missing { why: "ffmpeg isn't installed".into() },
            }
        }

        fn view(&self) -> CleanView<'_> {
            let scan = move |sizes| inventory(&self.scan(sizes), None).expect("inventory");
            CleanView {
                host: HostView {
                    sdk: &self.sdk,
                    avd_home: &self.state,
                    state: &self.state,
                    inventory: Box::new(move || scan(false)),
                    free: &|_| Some(100_000_000_000),
                    minute: Some(12 * 60),
                    poll: Duration::from_millis(1),
                    terms: |_, _| Terms::android_sdk(),
                    env_accepts: false,
                },
                sized: Box::new(move || scan(true)),
                running_dir: Some(self.root.join("running")),
                args: &|_| None,
                now: SystemTime::now(),
            }
        }

        fn dir(&self, short: &str) -> PathBuf {
            self.sdk.root().join("system-images").join(short)
        }
    }

    fn row<'a>(out: &'a Value, image: &str) -> &'a Value {
        out["results"].as_array().expect("results").iter().find(|r| r["image"] == image).unwrap_or_else(|| panic!("{image} in {out:#}"))
    }

    #[test]
    fn list_names_each_image_what_uses_it_and_what_the_project_asks_for() {
        let w = World::new("list");
        let inv = inventory(&w.scan(true), Some("system_image")).expect("inventory");
        let out = list(&inv, ABI, &found(&["36", "33/play"]));
        let by = |name: &str| out["images"].as_array().expect("images").iter().find(|i| i["name"] == name).expect("image").clone();
        assert_eq!(by("36")["package"], IN_AVD);
        assert!(by("36")["used_by"].to_string().contains("pixel"), "{}", by("36"));
        assert_eq!(by("35/aosp")["used_by"], json!([]));
        assert!(by("34/play")["used_by"].to_string().contains("g1"), "{}", by("34/play"));
        assert_eq!(out["project"]["images"][0]["installed"], true);
        assert_eq!(out["project"]["images"][1]["installed"], false);
        assert_eq!(list(&inv, ABI, &Ok(None)).get("project"), None);
        assert!(list(&inv, ABI, &Err("bad file".into()))["project_error"].as_str().is_some());
    }

    #[test]
    fn remove_plans_first_and_names_what_holds_an_image() {
        let w = World::new("plan");
        let o = opts(json!({"action": "remove", "images": ["36", "35/aosp", "34/play", "33"]}), &Ok(None));
        let out = remove(&w.view(), &o).expect("plan");
        assert_eq!((out["dry_run"].clone(), out["executed"].clone()), (json!(true), json!(false)));
        assert_eq!(row(&out, "35/aosp")["status"], "would_remove");
        let in_avd = row(&out, "36");
        assert_eq!(in_avd["status"], "refused");
        assert!(in_avd["reason"].as_str().expect("why").contains("avd pixel"), "{in_avd}");
        let in_golden = row(&out, "34/play");
        assert_eq!(in_golden["status"], "refused");
        assert!(in_golden["reason"].as_str().expect("why").contains("golden g1"), "{in_golden}");
        assert_eq!(row(&out, "33")["status"], "not_installed");
        assert!(out["plan_token"].as_str().is_some_and(|t| !t.is_empty()));
        assert!(
            w.dir("android-35/default/arm64-v8a").is_dir() && w.dir("android-36/google_apis/arm64-v8a").is_dir(),
            "a plan deletes nothing"
        );
    }

    #[test]
    fn a_run_needs_a_reviewed_token_and_removes_only_what_the_plan_allowed() {
        let w = World::new("run");
        let names = ["36", "35/aosp"];
        let plan = remove(&w.view(), &opts(json!({"action": "remove", "images": names}), &Ok(None))).expect("plan");
        let token = plan["plan_token"].as_str().expect("token").to_owned();

        let err =
            remove(&w.view(), &opts(json!({"action": "remove", "images": names, "dry_run": false}), &Ok(None))).expect_err("no token");
        assert!(err.contains("plan_token"), "{err}");

        let run = |token: &str, confirm: bool| {
            let p = json!({"action": "remove", "images": names, "dry_run": false, "plan_token": token, "confirm": confirm});
            remove(&w.view(), &opts(p, &Ok(None))).expect("run")
        };
        let ask = run(&token, false);
        assert_eq!(row(&ask, "35/aosp")["status"], "needs_confirmation", "{ask:#}");
        assert!(w.dir("android-35/default/arm64-v8a").is_dir());

        let done = run(&token, true);
        assert_eq!(done["executed"], true, "{done:#}");
        assert_eq!((row(&done, "35/aosp")["status"].clone(), done["done"].clone()), (json!("deleted"), json!(1)));
        assert_eq!(row(&done, "36")["status"], "refused");
        assert!(!w.dir("android-35/default/arm64-v8a").exists());
        assert!(w.dir("android-36/google_apis/arm64-v8a").is_dir(), "the AVD's image stays");
    }

    #[test]
    fn a_stale_token_runs_nothing_and_returns_the_new_plan() {
        let w = World::new("stale");
        let p = |extra: Value| {
            let mut v = json!({"action": "remove", "images": ["35/aosp"]});
            v.as_object_mut().expect("object").extend(extra.as_object().expect("object").clone());
            opts(v, &Ok(None))
        };
        let stale = remove(&w.view(), &p(json!({"dry_run": false, "plan_token": "0000000000000000", "confirm": true}))).expect("replan");
        assert_eq!(stale["status"], "replanned");
        assert_eq!(stale["executed"], false);
        assert_eq!(row(&stale, "35/aosp")["status"], "would_remove");
        assert_ne!(stale["plan_token"], "0000000000000000");
        assert!(w.dir("android-35/default/arm64-v8a").is_dir());
        // Naming nothing removable is a no-op even with a token.
        let none = remove(&w.view(), &opts(json!({"action": "remove", "images": ["36"], "dry_run": false, "plan_token": "x"}), &Ok(None)))
            .expect("nothing");
        assert_eq!(none["done"], 0);
    }
    fn spare_image(w: &World, api: &str) {
        let dir = w.dir(&format!("android-{api}/default/arm64-v8a"));
        write(&dir.join("system.img"), b"system");
        write(&dir.join("source.properties"), b"Pkg.Revision=3\n");
    }

    fn reference(w: &World, name: &str, api: &str) {
        let avd = w.home.join(format!("{name}.avd"));
        write(&w.home.join(format!("{name}.ini")), format!("path={}\n", avd.display()).as_bytes());
        write(&avd.join("config.ini"), format!("image.sysdir.1=system-images/android-{api}/default/arm64-v8a/\n").as_bytes());
    }

    fn run_with(w: &World, names: &[&str], token: &str) -> Value {
        let p = json!({"action": "remove", "images": names, "dry_run": false, "plan_token": token, "confirm": true});
        remove(&w.view(), &opts(p, &Ok(None))).expect("run")
    }

    #[test]
    fn a_token_reviewed_for_one_image_cannot_remove_another() {
        let w = World::new("bound");
        spare_image(&w, "33");
        let plan = remove(&w.view(), &opts(json!({"action": "remove", "images": ["35/aosp"]}), &Ok(None))).expect("plan");
        let token = plan["plan_token"].as_str().expect("token");
        let other = run_with(&w, &["33/aosp"], token);
        assert_eq!(other["status"], "replanned", "{other:#}");
        assert_eq!(other["executed"], false);
        assert!(w.dir("android-33/default/arm64-v8a").is_dir() && w.dir("android-35/default/arm64-v8a").is_dir());
        // A bare `tooling_cleanup` token of the same plan doesn't work either.
        let bare = token.split_once('.').expect("bound").0;
        assert_eq!(run_with(&w, &["33/aosp"], bare)["status"], "replanned");
        assert!(w.dir("android-33/default/arm64-v8a").is_dir());
        // The images it was reviewed for still go.
        assert_eq!(run_with(&w, &["35/aosp"], token)["done"], 1);
    }

    #[test]
    fn an_image_an_avd_took_since_the_dry_run_is_not_removed() {
        let w = World::new("taken");
        let plan = remove(&w.view(), &opts(json!({"action": "remove", "images": ["35/aosp"]}), &Ok(None))).expect("plan");
        assert_eq!(row(&plan, "35/aosp")["status"], "would_remove");
        reference(&w, "late", "35");
        let out = run_with(&w, &["35/aosp"], plan["plan_token"].as_str().expect("token"));
        assert_eq!(row(&out, "35/aosp")["status"], "refused", "{out:#}");
        assert_eq!(out["done"], 0);
        assert!(w.dir("android-35/default/arm64-v8a").is_dir());
    }

    #[test]
    fn an_image_that_became_removable_since_the_dry_run_replans() {
        let w = World::new("freed");
        reference(&w, "early", "35");
        let plan = remove(&w.view(), &opts(json!({"action": "remove", "images": ["35/aosp"]}), &Ok(None))).expect("plan");
        assert_eq!(row(&plan, "35/aosp")["status"], "refused");
        fs::remove_file(w.home.join("early.ini")).expect("ini");
        fs::remove_dir_all(w.home.join("early.avd")).expect("avd");
        let out = run_with(&w, &["35/aosp"], plan["plan_token"].as_str().expect("token"));
        assert_eq!(out["status"], "replanned", "{out:#}");
        assert_eq!(row(&out, "35/aosp")["status"], "would_remove");
        assert!(w.dir("android-35/default/arm64-v8a").is_dir());
    }
}
