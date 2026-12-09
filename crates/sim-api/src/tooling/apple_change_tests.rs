//! `tooling_stage`/`tooling_apply` with `platform: ios` over this Mac's simctl fixtures (Xcode
//! 27.2: a watch booted on watchOS 27.2, tvOS 27.2 installed as 24K150) and a fake runner that
//! records each command and writes the disk image xcodebuild would. No Xcode, no download.
#![cfg(unix)]

use std::cell::{Cell, RefCell};
use std::fs;
use std::path::PathBuf;
use std::rc::Rc;

use sim_apple_tooling::apple_tooling::{self as at, DeviceSet, Inventory, Xcode};
use sim_core::support::Version;

use super::*;

const RUNTIMES: &str = include_str!("../../../sim-core/testdata/simctl-runtime-list-xcode27.2.json");
const MATCHES: &str = include_str!("../../../sim-core/testdata/simctl-runtime-match-list-xcode27.2.json");
const DEVICES: &str = include_str!("../../../sim-core/testdata/simctl-list-devices-xcode27.2.json");
const WATCH: &str = "D72DC2DF-4543-499F-A00F-C678ABD873F3";

fn fixture() -> Value {
    let xcode = Xcode {
        app: "/Applications/Xcode-27.2.0.app".into(),
        version: Some(Version::new(27, 2, 0)),
        build: Some("27B52".into()),
        bytes: None,
        selected: false,
        simee: true,
        matches: at::parse_matches(MATCHES),
    };
    let sets = vec![DeviceSet {
        path: "/Users/USER/Library/Developer/CoreSimulator/Devices".into(),
        sources: vec!["default"],
        exists: true,
        devices: at::parse_devices(DEVICES),
    }];
    at::inventory(
        &Inventory {
            xcodes: vec![xcode],
            runtimes: sim_core::apple_runtime::parse_runtimes(RUNTIMES),
            sets,
            sizes: true,
            goldens: Vec::new(),
            goldens_error: None,
        },
        Some("sim_runtime"),
    )
}

/// How the fake xcodebuild download ends.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Download {
    Ok,
    /// Fails without the arm64 variant, works with it.
    Arm64Only,
    Fails,
    NoDmg,
}

type Runner = Box<dyn Fn(&str, &[String]) -> Exec>;
type Free = Box<dyn Fn(&Path) -> Option<u64>>;

struct World {
    root: PathBuf,
    state: PathBuf,
    inventory: Rc<RefCell<Value>>,
    ran: Rc<RefCell<Vec<Vec<String>>>>,
    download: Rc<Cell<Download>>,
    free: Rc<Cell<Option<u64>>>,
    arm64: bool,
    runner: Runner,
    free_fn: Free,
}

impl World {
    fn new(name: &str) -> World {
        let root = std::env::temp_dir().join(format!("simee-apple-change-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let state = root.join("state");
        fs::create_dir_all(&state).expect("state");
        let inventory = Rc::new(RefCell::new(fixture()));
        let ran: Rc<RefCell<Vec<Vec<String>>>> = Rc::new(RefCell::new(Vec::new()));
        let download = Rc::new(Cell::new(Download::Ok));
        let (log, mode, inv) = (Rc::clone(&ran), Rc::clone(&download), Rc::clone(&inventory));
        let runner = Box::new(move |_id: &str, argv: &[String]| {
            log.borrow_mut().push(argv.to_vec());
            match argv.first().map(String::as_str) {
                Some("xcodebuild") => {
                    let arm64 = argv.iter().any(|a| a == "arm64");
                    let dir = PathBuf::from(&argv[argv.iter().position(|a| a == "-exportPath").expect("exportPath") + 1]);
                    match mode.get() {
                        Download::Fails => {
                            return Exec::Failed { status: "exit status: 70".into(), tail: "not available for download".into() };
                        }
                        Download::Arm64Only if !arm64 => {
                            return Exec::Failed { status: "exit status: 70".into(), tail: "universal: not available".into() };
                        }
                        Download::NoDmg => return Exec::Done,
                        _ => {}
                    }
                    fs::write(dir.join(format!("appletvsimulator_27.2_{}.dmg", argv[4])), vec![0u8; 4096]).expect("dmg");
                    Exec::Done
                }
                Some("simctl") if argv[2] == "add" => {
                    let dmg = PathBuf::from(&argv[3]);
                    let build = dmg.file_stem().and_then(|s| s.to_str()).and_then(|s| s.rsplit('_').next()).unwrap_or_default().to_owned();
                    fs::remove_file(&dmg).expect("moved");
                    let mut inv = inv.borrow_mut();
                    inv["items"].as_array_mut().expect("items").push(json!({
                        "kind": "sim_runtime", "id": "com.apple.CoreSimulator.SimRuntime.tvOS-27-2", "platform": "tvos",
                        "revision": build, "version": "27.2", "in_use": false, "in_use_by": []}));
                    // A pairing waiting for this build now has it; one an earlier `match set` chose stays.
                    for m in inv["mismatches"].as_array_mut().into_iter().flatten() {
                        if m["sdk_build"] == build.as_str() && m["status"] == "missing" {
                            m["status"] = json!("match");
                        }
                    }
                    Exec::Done
                }
                _ => Exec::Done,
            }
        });
        let free = Rc::new(Cell::new(None));
        let f = Rc::clone(&free);
        World { root, state, inventory, ran, download, free, arm64: true, runner, free_fn: Box::new(move |_| f.get()) }
    }

    fn view(&self) -> AppleChangeView<'_> {
        AppleChangeView {
            state: &self.state,
            inventory: Box::new(|_| Ok(self.inventory.borrow().clone())),
            run: &*self.runner,
            free: &*self.free_fn,
            store: Path::new("/store"),
            minute: None,
            poll: Duration::from_millis(1),
            arm64: self.arm64,
        }
    }

    fn set_policy(&self, body: &Value) {
        fs::write(self.state.join(super::super::policy::FILE), body.to_string()).expect("policy");
    }

    /// A finished stage on disk, as `stage` leaves it.
    fn staged(&self, item: &str, version: Option<&str>) -> PathBuf {
        let item = rt::parse_item(item).expect("item");
        let dir = self.state.join(rt::DIR).join(item.dir_name());
        fs::create_dir_all(&dir).expect("dir");
        let name = format!("appletvsimulator_27.2_{}.dmg", item.build);
        fs::write(dir.join(&name), vec![0u8; 4096]).expect("dmg");
        fs::write(dir.join(rt::MANIFEST), json!({"manifest_version": 1, "dmg": name, "version": version}).to_string()).expect("manifest");
        dir
    }

    fn commands(&self) -> Vec<String> {
        self.ran.borrow().iter().map(|a| rt::command(a)).collect()
    }
}

impl Drop for World {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn stage_opts(items: &[&str], confirm: bool) -> StageOptions {
    let mut p = json!({"platform": "ios", "items": items, "confirm": confirm});
    if items.is_empty() {
        p["items"] = Value::Null;
    }
    stage_options(&p).expect("options")
}

fn apply_opts(p: Value) -> ApplyOptions {
    let mut p = p;
    p["platform"] = json!("ios");
    apply_options(&p).expect("options")
}

fn only(v: &Value) -> &Value {
    let r = v["results"].as_array().expect("results");
    assert_eq!(r.len(), 1, "{v}");
    &r[0]
}

#[test]
fn options_name_builds_and_refuse_androids_channel() {
    assert!(is_ios(&json!({"platform": "ios"})) && !is_ios(&json!({})) && !is_ios(&json!({"platform": "android"})));
    let o = stage_opts(&["tvos:24K122"], false);
    assert_eq!(o.items.as_deref().map(|i| i[0].id()), Some("tvos:24K122".into()));
    assert!(stage_options(&json!({"platform": "ios", "channel": "beta"})).expect_err("channel").contains("Android"));
    assert!(stage_options(&json!({"platform": "ios", "items": ["system-images;android-36"]})).expect_err("bad").contains("<os>:<build>"));
    let a = apply_opts(json!({"when": "idle", "wait_secs": 5}));
    assert!(a.timing.idle && a.prewarm && a.items.is_none() && !a.confirm, "prewarm is on unless declined");
    assert!(!apply_opts(json!({"prewarm": false})).prewarm);
    let e = super::super::change::rollback_options(&json!({"platform": "ios", "item": "x"})).expect_err("no rollback");
    assert!(e.contains("no rollback copy") && e.contains("tooling_cleanup"), "{e}");
}

#[test]
fn a_stage_asks_first_then_downloads_into_the_state_dir_and_is_reused() {
    let w = World::new("stage");
    let asked = stage(&w.view(), &stage_opts(&["tvos:24K122"], false)).expect("stage");
    assert_eq!(asked["platform"], "ios");
    assert_eq!(asked["needs_confirmation"], true);
    let r = only(&asked);
    assert_eq!(r["status"], "needs_confirmation");
    assert!(r["would"].as_str().is_some_and(|s| s.contains("tvOS 24K122")), "{r}");
    assert!(w.ran.borrow().is_empty(), "nothing runs before a yes");

    let done = stage(&w.view(), &stage_opts(&["tvos:24K122"], true)).expect("stage");
    let r = only(&done);
    assert_eq!(r["status"], "staged", "{r}");
    assert_eq!(r["runtime_version"], "27.2", "read from the image's name");
    let dir = w.state.join("apple-staged/tvos-24K122");
    assert_eq!(w.commands(), [format!("xcrun xcodebuild -downloadPlatform tvOS -buildVersion 24K122 -exportPath {}", dir.display())]);
    assert!(dir.join("appletvsimulator_27.2_24K122.dmg").is_file() && dir.join(rt::MANIFEST).is_file());
    assert_eq!(done["done"], 1);
    assert!(done["note_xcode"].as_str().is_some_and(|n| n.contains("Apple ID")));

    let again = stage(&w.view(), &stage_opts(&["tvos:24K122"], true)).expect("stage");
    assert_eq!(only(&again)["reused"], true);
    assert_eq!(w.ran.borrow().len(), 1, "a finished stage isn't downloaded again");
}

#[test]
fn an_installed_build_a_policy_and_a_full_disk_stop_a_stage() {
    let w = World::new("stage-stops");
    let r = stage(&w.view(), &stage_opts(&["tvos:24K150"], true)).expect("stage");
    assert_eq!(only(&r)["status"], "skipped");
    assert!(only(&r)["reason"].as_str().is_some_and(|s| s.contains("already installed")));

    w.set_policy(&json!({"policy": {"download": "never"}}));
    let r = stage(&w.view(), &stage_opts(&["tvos:24K122"], true)).expect("stage");
    assert_eq!(only(&r)["status"], "refused", "{r}");
    w.set_policy(&json!({"pins": ["tvos:24K122"]}));
    let r = stage(&w.view(), &stage_opts(&["tvos:24K122"], true)).expect("stage");
    assert!(only(&r)["reason"].as_str().is_some_and(|s| s.contains("pinned")), "{r}");
    w.set_policy(&json!({}));

    // tvOS runtimes here take at most 3.75 GB: that and the margin.
    w.free.set(Some(1_000_000_000));
    let r = stage(&w.view(), &stage_opts(&["tvos:24K122"], true)).expect("stage");
    let r = only(&r);
    assert_eq!(r["status"], "refused");
    assert_eq!(r["space_needed"], 3_753_865_700u64 + tooling_apply::MARGIN, "{r}");
    assert!(w.ran.borrow().is_empty());
}

#[test]
fn the_default_stages_only_a_missing_pairing_that_needs_a_download() {
    let w = World::new("stage-default");
    let r = stage(&w.view(), &stage_opts(&[], true)).expect("stage");
    assert_eq!(r["results"], json!([]));
    assert!(r["note_nothing"].is_string());
    w.inventory.borrow_mut()["mismatches"] = json!([{"xcode": "xcode", "sdk": "appletvos27.3", "platform": "tvos", "sdk_build": "24K300",
        "status": "missing", "fix": "xcodebuild -downloadPlatform tvOS -buildVersion 24K300"}]);
    let r = stage(&w.view(), &stage_opts(&[], true)).expect("stage");
    assert_eq!(only(&r)["id"], "tvos:24K300");
    assert_eq!(only(&r)["runtime_version"], "27.3", "the SDK's version comes first");
}

#[test]
fn a_failed_download_retries_with_arm64_and_reports_xcodebuilds_errors() {
    let w = World::new("stage-retry");
    w.download.set(Download::Arm64Only);
    let r = stage(&w.view(), &stage_opts(&["tvos:24K122"], true)).expect("stage");
    assert_eq!(only(&r)["status"], "staged", "{r}");
    assert_eq!(w.ran.borrow().len(), 2);
    assert!(w.commands()[1].ends_with("-architectureVariant arm64"));

    let w = World::new("stage-fail");
    w.download.set(Download::Fails);
    let r = stage(&w.view(), &stage_opts(&["tvos:24K122"], true)).expect("stage");
    let r = only(&r);
    assert_eq!(r["status"], "failed");
    assert!(r["reason"].as_str().is_some_and(|s| s.matches("not available for download").count() == 2), "{r}");
    assert!(!w.state.join("apple-staged/tvos-24K122").exists(), "a failed download leaves nothing");

    let mut w = World::new("stage-intel");
    w.arm64 = false;
    w.download.set(Download::Fails);
    let _ = stage(&w.view(), &stage_opts(&["tvos:24K122"], true)).expect("stage");
    assert_eq!(w.ran.borrow().len(), 1, "no arm64 retry off Apple silicon");

    let w = World::new("stage-nodmg");
    w.download.set(Download::NoDmg);
    let r = stage(&w.view(), &stage_opts(&["tvos:24K122"], true)).expect("stage");
    assert!(only(&r)["reason"].as_str().is_some_and(|s| s.contains("no .dmg")), "{r}");
}

#[test]
fn apply_needs_a_stage_and_a_yes() {
    let w = World::new("apply-ask");
    let r = apply(&w.view(), &apply_opts(json!({"items": ["tvos:24K122"], "confirm": true}))).expect("apply");
    assert_eq!(only(&r)["status"], "not_staged");
    w.staged("tvos:24K122", Some("27.2"));
    let r = apply(&w.view(), &apply_opts(json!({}))).expect("apply");
    assert_eq!(only(&r)["status"], "needs_confirmation", "{r}");
    assert!(w.ran.borrow().is_empty());
}

#[test]
fn apply_adds_the_stage_moves_it_and_prewarms_the_new_runtime() {
    let w = World::new("apply");
    let dir = w.staged("tvos:24K122", Some("27.2"));
    let r = apply(&w.view(), &apply_opts(json!({"confirm": true}))).expect("apply");
    let r = only(&r);
    assert_eq!(r["status"], "applied", "{r}");
    assert_eq!(r["runtime"], "com.apple.CoreSimulator.SimRuntime.tvOS-27-2");
    assert_eq!(r["prewarm"]["status"], "done", "on by default");
    assert!(r.get("match").is_none(), "the SDK waiting for 24K122 pairs with it by itself: {r}");
    assert_eq!(
        w.commands(),
        [
            format!("xcrun simctl runtime add {}/appletvsimulator_27.2_24K122.dmg --move", dir.display()),
            "xcrun simctl runtime dyld_shared_cache update com.apple.CoreSimulator.SimRuntime.tvOS-27-2".to_owned(),
        ]
    );
    assert!(!dir.exists(), "the stage is gone once its image moved");
    // Applied again: the build is installed now, so nothing is staged to add.
    let again = apply(&w.view(), &apply_opts(json!({"items": ["tvos:24K122"], "confirm": true}))).expect("apply");
    assert_eq!(only(&again)["status"], "not_staged");
}

#[test]
fn apply_without_prewarm_only_adds() {
    let w = World::new("apply-no-prewarm");
    let dir = w.staged("tvos:24K122", Some("27.2"));
    let r = apply(&w.view(), &apply_opts(json!({"confirm": true, "prewarm": false}))).expect("apply");
    let r = only(&r);
    assert_eq!(r["status"], "applied", "{r}");
    assert_eq!(r["prewarm"]["status"], "skipped");
    assert_eq!(w.commands(), [format!("xcrun simctl runtime add {}/appletvsimulator_27.2_24K122.dmg --move", dir.display())]);
}

#[test]
fn an_earlier_match_set_is_reported_with_its_fix_and_left_alone() {
    let w = World::new("apply-match");
    for m in w.inventory.borrow_mut()["mismatches"].as_array_mut().expect("mismatches") {
        if m["sdk"] == "appletvos27.2" {
            m["status"] = json!("substitute");
            m["runtime"] = json!("24K150");
        }
    }
    w.staged("tvos:24K122", Some("27.2"));
    let r = apply(&w.view(), &apply_opts(json!({"confirm": true}))).expect("apply");
    let r = only(&r);
    assert_eq!(r["status"], "applied", "{r}");
    assert_eq!(r["match"]["status"], "not_run");
    assert_eq!(r["match"]["pairings"][0]["uses"], "24K150");
    assert_eq!(r["match"]["pairings"][0]["fix"], "xcrun simctl runtime match set appletvos27.2 24K122");
    assert!(w.commands().iter().all(|c| !c.contains("match set")), "simee never changes a pairing");
}

#[test]
fn apply_refuses_while_a_booted_device_uses_a_runtime_it_could_replace() {
    let w = World::new("apply-busy");
    w.staged("watchos:24S200", Some("27.2"));
    let r = apply(&w.view(), &apply_opts(json!({"confirm": true}))).expect("apply");
    let r = only(&r);
    assert_eq!(r["status"], "busy", "{r}");
    assert_eq!(r["in_use_by"], json!([WATCH]));
    let idle = apply(&w.view(), &apply_opts(json!({"confirm": true, "when": "idle", "wait_secs": 0}))).expect("apply");
    assert!(only(&idle)["reason"].as_str().is_some_and(|s| s.contains("still after waiting")), "{idle}");
    assert!(w.ran.borrow().is_empty(), "nothing is added beside a booted device's runtime");

    // A new version sits beside the booted one.
    let w = World::new("apply-beside");
    w.staged("watchos:24S300", Some("27.3"));
    let r = apply(&w.view(), &apply_opts(json!({"confirm": true}))).expect("apply");
    assert_eq!(only(&r)["status"], "applied", "{r}");

    // With no version known every watchOS runtime counts.
    let w = World::new("apply-unknown-version");
    w.staged("watchos:24S300", None);
    let r = apply(&w.view(), &apply_opts(json!({"confirm": true}))).expect("apply");
    assert_eq!(only(&r)["status"], "busy", "{r}");
}

#[test]
fn apply_checks_the_runtime_stores_space() {
    let w = World::new("apply-space");
    w.staged("tvos:24K122", Some("27.2"));
    w.free.set(Some(1000));
    let r = apply(&w.view(), &apply_opts(json!({"confirm": true}))).expect("apply");
    assert_eq!(only(&r)["status"], "refused", "{r}");
    assert!(only(&r)["reason"].as_str().is_some_and(|s| s.contains("to add tvos:24K122")));
    assert!(w.ran.borrow().is_empty());
}

fn no_limit(_: &Path) -> Option<u64> {
    None
}

/// A view over `state` and the fixture's inventory that another thread can build for itself.
fn bare_view<'a>(state: &'a Path, run: &'a dyn Fn(&str, &[String]) -> Exec) -> AppleChangeView<'a> {
    AppleChangeView {
        state,
        inventory: Box::new(|_| Ok(fixture())),
        run,
        free: &no_limit,
        store: Path::new("/store"),
        minute: None,
        poll: Duration::from_millis(1),
        arm64: true,
    }
}

fn export_dir(argv: &[String]) -> PathBuf {
    PathBuf::from(&argv[argv.iter().position(|a| a == "-exportPath").expect("exportPath") + 1])
}

/// Hooks that report each `waiting` step on `waits` and cancel once `cancel_on_wait` and one came.
fn hooks(waits: std::sync::mpsc::Sender<String>, cancel_on_wait: bool) -> crate::progress::CallHooks {
    let waited = Rc::new(Cell::new(false));
    let seen = Rc::clone(&waited);
    crate::progress::CallHooks {
        canceled: Box::new(move || cancel_on_wait && seen.get()),
        progress: Box::new(move |p| {
            if p.phase == "waiting" {
                waited.set(true);
                let _ = waits.send(p.message.clone());
            }
        }),
    }
}

#[test]
fn a_second_stage_of_the_same_build_waits_and_never_deletes_the_firsts_download() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;
    let w = World::new("stage-race");
    let state = w.state.as_path();
    let dir = state.join("apple-staged/tvos-24K122");
    let (started_tx, started_rx) = mpsc::channel::<()>();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let (wait_tx, wait_rx) = mpsc::channel::<String>();
    let second_ran = AtomicUsize::new(0);
    std::thread::scope(|s| {
        let first = s.spawn(move || {
            let run = move |_: &str, argv: &[String]| {
                let dir = export_dir(argv);
                fs::write(dir.join("partial.download"), b"half").expect("partial");
                started_tx.send(()).expect("started");
                release_rx.recv_timeout(Duration::from_secs(30)).expect("released");
                fs::write(dir.join("appletvsimulator_27.2_24K122.dmg"), vec![0u8; 4096]).expect("dmg");
                Exec::Done
            };
            stage(&bare_view(state, &run), &stage_opts(&["tvos:24K122"], true)).expect("first")
        });
        started_rx.recv_timeout(Duration::from_secs(30)).expect("the first download started");
        let ran = &second_ran;
        let second = s.spawn(move || {
            let run = |_: &str, _: &[String]| {
                ran.fetch_add(1, Ordering::SeqCst);
                Exec::Done
            };
            crate::progress::with_call_hooks(hooks(wait_tx, false), || {
                stage(&bare_view(state, &run), &stage_opts(&["tvos:24K122"], true)).expect("second")
            })
        });
        let said = wait_rx.recv_timeout(Duration::from_secs(30)).expect("the second waits");
        assert!(said.contains("tvos:24K122") && said.contains("waiting for another stage"), "{said}");
        assert!(dir.join("partial.download").is_file(), "the first's download is untouched while the second waits");
        release_tx.send(()).expect("release");
        let first = first.join().expect("first thread");
        let second = second.join().expect("second thread");
        assert_eq!(only(&first)["status"], "staged", "{first}");
        assert_eq!(only(&first)["reused"], Value::Null);
        assert_eq!(only(&second)["status"], "staged", "{second}");
        assert_eq!(only(&second)["reused"], true, "the second finds the first's stage");
    });
    assert_eq!(second_ran.load(std::sync::atomic::Ordering::SeqCst), 0, "the second never downloads");
    assert!(dir.join("appletvsimulator_27.2_24K122.dmg").is_file() && dir.join(rt::MANIFEST).is_file());
}

#[test]
fn a_stage_or_apply_waiting_on_a_held_build_can_be_canceled_and_leaves_its_work() {
    let w = World::new("lock-cancel");
    let item = rt::parse_item("tvos:24K122").expect("item");
    let path = lock_path(&w.state, &item);
    fs::create_dir_all(path.parent().expect("dir")).expect("locks");
    let held = fs::File::create(&path).expect("lock file");
    held.lock().expect("held");
    // Another call's download in progress: a directory with no manifest yet.
    let dir = w.state.join("apple-staged/tvos-24K122");
    fs::create_dir_all(&dir).expect("dir");
    fs::write(dir.join("partial.download"), b"half").expect("partial");

    let (tx, rx) = std::sync::mpsc::channel();
    let r =
        crate::progress::with_call_hooks(hooks(tx.clone(), true), || stage(&w.view(), &stage_opts(&["tvos:24K122"], true)).expect("stage"));
    assert_eq!(only(&r)["status"], "canceled", "{r}");
    assert!(only(&r)["reason"].as_str().is_some_and(|s| s.contains("waiting for another")), "{r}");
    assert!(rx.try_recv().is_ok(), "it said what it waited for");
    let a = crate::progress::with_call_hooks(hooks(tx, true), || apply(&w.view(), &apply_opts(json!({"confirm": true}))).expect("apply"));
    assert_eq!(only(&a)["status"], "canceled", "{a}");
    assert!(w.ran.borrow().is_empty() && dir.join("partial.download").is_file(), "nothing ran and nothing was removed");

    held.unlock().expect("unlock");
    let r = stage(&w.view(), &stage_opts(&["tvos:24K122"], true)).expect("stage");
    assert_eq!(only(&r)["status"], "staged", "with the lock free, a leftover is replaced: {r}");
    assert!(!dir.join("partial.download").exists());
}

#[test]
fn apply_with_nothing_staged_says_when_apples_tools_are_missing() {
    let w = World::new("apply-elsewhere");
    let mut v = w.view();
    v.inventory = Box::new(|_| Err("Apple's tools (Xcode, simulator runtimes, device sets) are only on macOS".into()));
    let e = apply(&v, &apply_opts(json!({}))).expect_err("no macOS");
    assert!(e.contains("only on macOS"), "{e}");
    // On a Mac with nothing staged: no results, not an error.
    let r = apply(&w.view(), &apply_opts(json!({}))).expect("apply");
    assert_eq!(r["results"], json!([]));
}
