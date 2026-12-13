//! iOS `tooling_cleanup` over fake device directories and a hand-made inventory: the plan, its
//! token, and what each check keeps out. No simulator, no Xcode; `simctl` is a recording closure.
#![cfg(unix)]

use std::cell::RefCell;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use super::super::cleanup::options;
use super::*;

type Delete = Box<dyn Fn(&str) -> Result<(), String>>;

struct World {
    root: sim_core::scratch::Scratch,
    state: PathBuf,
    inventory: RefCell<Value>,
    deleted: Rc<RefCell<Vec<String>>>,
    delete: Delete,
    project: RefCell<Result<sim_apple_tooling::project_pins::ProjectPins, String>>,
}

fn write(path: &Path, bytes: usize) {
    fs::create_dir_all(path.parent().expect("parent")).expect("dir");
    fs::write(path, vec![7u8; bytes]).expect("write");
}

impl World {
    fn new(name: &str) -> World {
        let root = sim_core::scratch::Scratch::new(&format!("simee-cleanup-ios-{name}"));
        let state = root.join("state");
        fs::create_dir_all(&state).expect("state");
        let deleted = Rc::new(RefCell::new(Vec::new()));
        let log = Rc::clone(&deleted);
        let delete = Box::new(move |id: &str| {
            log.borrow_mut().push(id.to_owned());
            Ok(())
        });
        let w = World { root, state, inventory: RefCell::new(json!({})), deleted, delete, project: RefCell::new(Ok(Default::default())) };
        // One device with an app: caches, tmp and a document that must stay.
        let app = w.device("U1").join("data/Containers/Data/Application/APP1");
        write(&app.join("Library/Caches/blob"), 40_000);
        write(&app.join("Library/Caches/sub/inner"), 20_000);
        write(&app.join("tmp/scratch"), 10_000);
        write(&app.join("Documents/notes.txt"), 5_000);
        write(&app.join("Library/Preferences/p.plist"), 100);
        w.set(json!([
            device("U1", &w.device("U1"), false),
            runtime("rt-free", "img-free", json!([]), false),
            runtime("rt-used", "img-used", json!([{"kind": "sim_device", "id": "U1", "set": "/s"}]), false),
            runtime("rt-sdk", "img-sdk", json!([{"kind": "sdk", "id": "iphoneos27.2", "xcode": "Xcode 27.2.0"}]), false),
            json!({"kind": "xcode", "id": "Xcode 27.2.0"}),
        ]));
        w
    }

    fn device(&self, udid: &str) -> PathBuf {
        self.root.join("devices").join(udid)
    }

    fn set(&self, items: Value) {
        *self.inventory.borrow_mut() = json!({"items": items, "device_sets": []});
    }

    fn view(&self) -> AppleView<'_> {
        AppleView {
            state: &self.state,
            inventory: Box::new(|_| Ok(self.inventory.borrow().clone())),
            delete_runtime: &self.delete,
            minute: None,
            now: SystemTime::now(),
            project: self.project.borrow().clone(),
        }
    }
}

fn device(udid: &str, path: &Path, booted: bool) -> Value {
    json!({"kind": "sim_device", "id": udid, "name": "iPhone", "path": path, "in_use": booted, "in_use_by": [], "referenced_by": []})
}

fn runtime(id: &str, image: &str, referenced_by: Value, booted: bool) -> Value {
    json!({"kind": "sim_runtime", "id": id, "image_id": image, "managed": true, "in_use": booted, "in_use_by": [],
           "referenced_by": referenced_by, "bytes": 5_000_000_000u64})
}

fn opts(p: Value) -> Options {
    let mut p = p;
    p["platform"] = json!("ios");
    options(&p).expect("options")
}

fn ids<'a>(v: &'a Value, key: &str) -> Vec<(&'a str, &'a str)> {
    v[key].as_array().expect(key).iter().map(|c| (c["kind"].as_str().unwrap_or(""), c["id"].as_str().unwrap_or(""))).collect()
}

fn statuses(v: &Value) -> Vec<(&str, &str)> {
    v["results"].as_array().expect("results").iter().map(|r| (r["id"].as_str().unwrap_or(""), r["status"].as_str().unwrap_or(""))).collect()
}

#[test]
fn the_plan_offers_caches_and_the_unused_runtime_and_changes_nothing() {
    let w = World::new("plan");
    let plan = cleanup(&w.view(), &opts(json!({}))).expect("plan");
    assert_eq!(plan["platform"], "ios");
    assert_eq!(plan["executed"], false);
    assert_eq!(ids(&plan, "candidates"), [("sim_cache", "U1"), ("sim_runtime", "rt-free")]);
    let kept = ids(&plan, "kept");
    assert!(kept.contains(&("sim_runtime", "rt-used")) && kept.contains(&("sim_runtime", "rt-sdk")), "{kept:?}");
    assert_eq!(plan["runtime_bytes"], 5_000_000_000u64);
    assert!(plan["cache_bytes"].as_u64().expect("bytes") > 0);
    assert!(w.deleted.borrow().is_empty());
    assert!(w.device("U1").join("data/Containers/Data/Application/APP1/Library/Caches/blob").exists());
}

#[test]
fn running_it_clears_the_caches_and_keeps_everything_else() {
    let w = World::new("run");
    let reviewed = cleanup(&w.view(), &opts(json!({}))).expect("plan")["plan_token"].as_str().expect("token").to_owned();
    let out = cleanup(&w.view(), &opts(json!({"dry_run": false, "plan_token": reviewed, "confirm": true}))).expect("run");
    assert_eq!(statuses(&out), [("U1", "cleared"), ("rt-free", "deleted")]);
    assert_eq!(out["done"], 2);
    assert!(out["freed_bytes"].as_u64().expect("freed") >= 70_000);
    let app = w.device("U1").join("data/Containers/Data/Application/APP1");
    assert!(app.join("Library/Caches").is_dir() && app.join("tmp").is_dir(), "the directories stay");
    assert_eq!(fs::read_dir(app.join("Library/Caches")).expect("dir").count(), 0);
    assert_eq!(fs::read_dir(app.join("tmp")).expect("dir").count(), 0);
    assert!(app.join("Documents/notes.txt").exists() && app.join("Library/Preferences/p.plist").exists());
    assert_eq!(*w.deleted.borrow(), ["img-free"]);
}

#[test]
fn nothing_runs_without_the_token_or_the_confirmation() {
    let w = World::new("gate");
    assert!(cleanup(&w.view(), &opts(json!({"dry_run": false}))).is_err(), "no token");
    let stale = cleanup(&w.view(), &opts(json!({"dry_run": false, "plan_token": "0000000000000000"}))).expect("replanned");
    assert_eq!(stale["status"], "replanned");
    let token = stale["plan_token"].as_str().expect("token").to_owned();
    let asked = cleanup(&w.view(), &opts(json!({"dry_run": false, "plan_token": token}))).expect("asked");
    assert_eq!(asked["needs_confirmation"], true);
    assert_eq!(statuses(&asked), [("U1", "needs_confirmation"), ("rt-free", "needs_confirmation")]);
    assert!(w.deleted.borrow().is_empty());
    assert!(w.device("U1").join("data/Containers/Data/Application/APP1/Library/Caches/blob").exists());
}

#[test]
fn a_device_that_boots_after_the_plan_keeps_its_caches() {
    let w = World::new("booted");
    let token = cleanup(&w.view(), &opts(json!({}))).expect("plan")["plan_token"].as_str().expect("token").to_owned();
    let mut items = w.inventory.borrow()["items"].clone();
    items[0] = device("U1", &w.device("U1"), true);
    items[1] = runtime("rt-free", "img-free", json!([{"kind": "sim_device", "id": "U2", "set": "/s"}]), false);
    w.set(items);
    let out = cleanup(&w.view(), &opts(json!({"dry_run": false, "plan_token": token, "confirm": true}))).expect("run");
    assert_eq!(statuses(&out), [("U1", "busy"), ("rt-free", "skipped")]);
    assert!(w.deleted.borrow().is_empty());
    assert!(w.device("U1").join("data/Containers/Data/Application/APP1/Library/Caches/blob").exists());
}

#[test]
fn a_cache_directory_that_is_a_symlink_is_never_followed() {
    let w = World::new("symlink");
    let outside = w.root.join("outside");
    write(&outside.join("precious"), 100);
    let app = w.device("U1").join("data/Containers/Data/Application/APP2");
    fs::create_dir_all(app.join("Library")).expect("dir");
    std::os::unix::fs::symlink(&outside, app.join("Library/Caches")).expect("link");
    let token = cleanup(&w.view(), &opts(json!({}))).expect("plan")["plan_token"].as_str().expect("token").to_owned();
    cleanup(&w.view(), &opts(json!({"dry_run": false, "plan_token": token, "confirm": true}))).expect("run");
    assert!(outside.join("precious").exists());
}

#[test]
fn runtimes_stay_when_nothing_says_what_needs_them() {
    let w = World::new("blind");
    let mut inv = w.inventory.borrow().clone();
    inv["errors"] = json!(["Xcode 27.2.0: simctl runtime match list: no answer"]);
    *w.inventory.borrow_mut() = inv;
    let plan = cleanup(&w.view(), &opts(json!({}))).expect("plan");
    assert_eq!(ids(&plan, "candidates"), [("sim_cache", "U1")]);
}

#[test]
fn a_young_device_or_runtime_waits_for_older_than_days() {
    let w = World::new("young");
    let now = unix_now();
    let mut items = w.inventory.borrow()["items"].clone();
    items[0]["last_used_unix"] = json!(now);
    items[1]["last_used_unix"] = json!(now - 90 * 86_400);
    w.set(items);
    let plan = cleanup(&w.view(), &opts(json!({"older_than_days": 30}))).expect("plan");
    assert_eq!(ids(&plan, "candidates"), [("sim_runtime", "rt-free")]);
}

fn unix_now() -> u64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or(Duration::ZERO).as_secs()
}

#[test]
fn a_plan_names_only_what_was_reviewed_and_only_works_for_ios() {
    let w = World::new("only");
    let token = cleanup(&w.view(), &opts(json!({}))).expect("plan")["plan_token"].as_str().expect("token").to_owned();
    let out = cleanup(&w.view(), &opts(json!({"dry_run": false, "plan_token": token, "confirm": true, "only": ["rt-free"]}))).expect("run");
    assert_eq!(statuses(&out), [("rt-free", "deleted")]);
    let android = Options { ios: false, ..opts(json!({})) };
    assert_ne!(android.canonical(), opts(json!({})).canonical(), "the token binds the platform");
}

#[test]
fn a_pinned_device_never_appears_in_the_plan() {
    let w = World::new("pin");
    fs::write(w.state.join(super::super::policy::FILE), json!({"pins": ["U1"]}).to_string()).expect("state file");
    let plan = cleanup(&w.view(), &opts(json!({}))).expect("plan");
    assert_eq!(ids(&plan, "candidates"), [("sim_runtime", "rt-free")]);
    assert!(
        plan["kept"].as_array().expect("kept").iter().any(|k| k["id"] == "U1" && k["why"].as_str().is_some_and(|w| w.contains("pinned")))
    );
}

#[test]
fn a_runtime_pinned_by_its_build_is_kept() {
    let w = World::new("pin-build");
    let mut items = w.inventory.borrow()["items"].clone();
    items[1]["platform"] = json!("tvos");
    items[1]["revision"] = json!("24K150");
    w.set(items);
    super::super::policy::pin(&w.state, &Vec::new(), Some("tvos:24K150"), false).expect("pin");
    let plan = cleanup(&w.view(), &opts(json!({}))).expect("plan");
    assert_eq!(ids(&plan, "candidates"), [("sim_cache", "U1")]);
    let kept = plan["kept"].as_array().expect("kept");
    assert!(kept.iter().any(|k| k["id"] == "rt-free" && k["why"].as_str().is_some_and(|w| w.contains("tvos:24K150 is pinned"))), "{plan}");
}

#[test]
fn a_golden_is_never_planned_nor_its_caches_cleared() {
    let w = World::new("golden");
    // The same device listed as a golden (#1100): idle, full caches, its runtime used by nothing else.
    let mut golden = device("U1", &w.device("U1"), false);
    golden["kind"] = json!("ios_golden");
    golden["golden"] = json!({"runtime_build": "24B8117", "valid": true});
    w.set(json!([
        golden,
        runtime("rt-used", "img-used", json!([{"kind": "ios_golden", "id": "U1", "set": "/s"}]), false),
        json!({"kind": "xcode", "id": "Xcode 27.2.0"})
    ]));
    let plan = cleanup(&w.view(), &opts(json!({"older_than_days": 0}))).expect("plan");
    assert_eq!(ids(&plan, "candidates"), [] as [(&str, &str); 0]);
    let kept = ids(&plan, "kept");
    assert!(kept.contains(&("ios_golden", "U1")) && kept.contains(&("sim_runtime", "rt-used")), "{kept:?}");
    assert!(w.device("U1").join("data/Containers/Data/Application/APP1/Library/Caches/blob").exists());
}

#[test]
fn a_runtime_the_project_pins_is_kept_from_the_plan_and_the_run() {
    let w = World::new("pinned");
    let mut items = w.inventory.borrow()["items"].clone();
    for i in items.as_array_mut().expect("items") {
        if i["id"] == "rt-free" {
            i["platform"] = json!("ios");
            i["version"] = json!("18.6");
            i["revision"] = json!("22G86");
        }
    }
    *w.inventory.borrow_mut() = json!({"items": items, "device_sets": []});
    let token = cleanup(&w.view(), &opts(json!({}))).expect("plan")["plan_token"].as_str().expect("token").to_owned();
    // The pin lands between the plan and the run: the run checks again.
    *w.project.borrow_mut() = Ok(sim_apple_tooling::project_pins::parse("runtimes = [\"ios 18.6\"]").expect("pins"));
    let out = cleanup(&w.view(), &opts(json!({"dry_run": false, "plan_token": token, "confirm": true}))).expect("run");
    assert!(w.deleted.borrow().is_empty(), "{out}");
    let rt = out["results"].as_array().expect("results").iter().find(|r| r["id"] == "rt-free").expect("rt-free");
    assert_eq!(rt["status"], "skipped");
    assert!(rt["reason"].as_str().expect("reason").contains("tooling.toml"));
    // A fresh plan keeps it too.
    let plan = cleanup(&w.view(), &opts(json!({}))).expect("plan");
    // (The run above cleared U1's caches, and whether an emptied directory still counts bytes
    // depends on the file system: only the runtime matters here.)
    assert!(ids(&plan, "candidates").iter().all(|(kind, _)| *kind != "sim_runtime"), "{plan}");
    let why = plan["kept"].as_array().expect("kept").iter().find(|k| k["id"] == "rt-free").expect("kept");
    assert!(why["why"].as_str().expect("why").contains("\"ios 18.6\""));
}

#[test]
fn a_broken_pin_file_keeps_every_runtime() {
    let w = World::new("broken");
    *w.project.borrow_mut() = Err("/p/.simee/tooling.toml (isn't valid TOML)".into());
    let plan = cleanup(&w.view(), &opts(json!({}))).expect("plan");
    assert_eq!(ids(&plan, "candidates"), [("sim_cache", "U1")]);
    let why = plan["kept"].as_array().expect("kept").iter().find(|k| k["id"] == "rt-free").expect("kept");
    assert!(why["why"].as_str().expect("why").contains("isn't valid TOML"));
}
