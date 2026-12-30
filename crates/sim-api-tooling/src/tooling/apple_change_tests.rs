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
const TYPES: &str = include_str!("../../../sim-core/testdata/simctl-list-runtimes-types-xcode27.2.json");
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
            device_types: at::parse_device_types(TYPES),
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
    /// Installs the runtime itself, then fails (#6021).
    InstallsAndFails,
    /// The universal download isn't offered; the arm64 one installs the runtime, then fails.
    Arm64InstallsAndFails,
    /// Adds the runtime itself, which simctl then can't use, and fails.
    AddsUnusableAndFails,
    /// Installs the runtime itself and ends well, with no image.
    InstallsNoDmg,
}

/// What Xcode 26.6 printed after it had installed the runtime.
const NO_STATUS: &str = "DVTDownloadableErrorDomain Code=32 \"CoreSimulator did not return status for the downloaded disk image.\"";

/// Adds tvOS 27.2 `build` to an inventory, as CoreSimulator would list it.
fn add_runtime(inv: &mut Value, build: &str) {
    inv["items"].as_array_mut().expect("items").push(json!({
        "kind": "sim_runtime", "id": "com.apple.CoreSimulator.SimRuntime.tvOS-27-2", "platform": "tvos",
        "revision": build, "version": "27.2", "state": "Ready", "device_specific": false, "in_use": false, "in_use_by": []}));
}

type Runner = Box<dyn Fn(&str, &[String]) -> Exec>;
type Free = Box<dyn Fn(&Path) -> Option<u64>>;

struct World {
    _root: sim_core::scratch::Scratch,
    state: PathBuf,
    inventory: Rc<RefCell<Value>>,
    ran: Rc<RefCell<Vec<Vec<String>>>>,
    download: Rc<Cell<Download>>,
    free: Rc<Cell<Option<u64>>>,
    arm64: bool,
    runner: Runner,
    free_fn: Free,
    /// Whether `xcodebuild -license check` passes.
    license: Rc<Cell<bool>>,
    curl: sim_apple_tooling::runtime_fetch::Curl,
    catalog_url: RefCell<String>,
}

impl World {
    fn new(name: &str) -> World {
        let root = sim_core::scratch::Scratch::new(&format!("simee-apple-change-{name}"));
        let state = root.join("state");
        fs::create_dir_all(&state).expect("state");
        let inventory = Rc::new(RefCell::new(fixture()));
        let ran: Rc<RefCell<Vec<Vec<String>>>> = Rc::new(RefCell::new(Vec::new()));
        let download = Rc::new(Cell::new(Download::Ok));
        let (log, mode, inv) = (Rc::clone(&ran), Rc::clone(&download), Rc::clone(&inventory));
        let license = Rc::new(Cell::new(true));
        let lic = Rc::clone(&license);
        let runner = Box::new(move |_id: &str, argv: &[String]| {
            log.borrow_mut().push(argv.to_vec());
            match argv.first().map(String::as_str) {
                Some("xcodebuild") if argv.get(1).map(String::as_str) == Some("-license") => {
                    if lic.get() {
                        Exec::Done
                    } else {
                        Exec::Failed { status: "exit status: 1".into(), tail: "license not accepted".into() }
                    }
                }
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
                        Download::Arm64InstallsAndFails if !arm64 => {
                            return Exec::Failed { status: "exit status: 70".into(), tail: "not available for download".into() };
                        }
                        Download::InstallsAndFails | Download::Arm64InstallsAndFails => {
                            add_runtime(&mut inv.borrow_mut(), &argv[4]);
                            return Exec::Failed { status: "exit status: 70".into(), tail: NO_STATUS.into() };
                        }
                        Download::AddsUnusableAndFails => {
                            let mut inv = inv.borrow_mut();
                            add_runtime(&mut inv, &argv[4]);
                            let added = inv["items"].as_array_mut().and_then(|i| i.last_mut()).expect("added");
                            added["state"] = json!("Unusable");
                            return Exec::Failed { status: "exit status: 70".into(), tail: NO_STATUS.into() };
                        }
                        Download::InstallsNoDmg => {
                            add_runtime(&mut inv.borrow_mut(), &argv[4]);
                            return Exec::Done;
                        }
                        _ => {}
                    }
                    fs::write(dir.join(format!("appletvsimulator_27.2_{}.dmg", argv[4])), vec![0u8; 4096]).expect("dmg");
                    Exec::Done
                }
                Some("simctl") if argv[2] == "add" => {
                    let dmg = PathBuf::from(&argv[3]);
                    let build = dmg.file_stem().and_then(|s| s.to_str()).and_then(|s| s.rsplit('_').next()).unwrap_or_default();
                    // An entry made from an installed image ends in its digest.
                    let build = build.split('-').next().unwrap_or_default().to_owned();
                    fs::remove_file(&dmg).expect("moved");
                    let mut inv = inv.borrow_mut();
                    add_runtime(&mut inv, &build);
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
        World {
            _root: root,
            state,
            inventory,
            ran,
            download,
            free,
            arm64: true,
            runner,
            free_fn: Box::new(move |_| f.get()),
            license,
            curl: Default::default(),
            catalog_url: RefCell::new(String::new()),
        }
    }

    fn native(&self) -> Native<'_> {
        Native {
            fetch: &self.curl,
            catalog_url: self.catalog_url.borrow().clone(),
            cache_default: None,
            var: &|_| None,
            arch: sim_apple_tooling::runtime_catalog::Arch::Arm64,
        }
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
            native: self.native(),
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

    /// The commands that download or add something (not the license probe).
    fn changes(&self) -> Vec<String> {
        self.commands().into_iter().filter(|c| !c.contains("-license")).collect()
    }
}

fn stage_opts(items: &[&str], confirm: bool) -> StageOptions {
    let mut p = json!({"platform": "ios", "items": items, "confirm": confirm, "source": "xcodebuild"});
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
    // Under `auto` it also says why xcodebuild was asked: this host's catalog has no address.
    let auto = stage_options(&json!({"platform": "ios", "items": ["tvos:24K122"], "confirm": true, "source": "auto"})).expect("options");
    let r = stage(&w.view(), &auto).expect("stage");
    assert!(only(&r)["reason"].as_str().is_some_and(|s| s.contains("no .dmg")), "{r}");
    assert!(only(&r)["native_skipped"][0].as_str().is_some_and(|s| s.starts_with("catalog: ")), "{r}");
}

#[test]
fn a_failed_download_that_installed_the_runtime_is_installed_not_failed() {
    let shared = sim_core::scratch::Scratch::new("simee-apple-self-install");
    let cache = shared.join("runtimes");
    for (mode, runs) in [(Download::InstallsAndFails, 1), (Download::Arm64InstallsAndFails, 2), (Download::InstallsNoDmg, 1)] {
        let w = World::new("self-install");
        w.download.set(mode);
        let mut o = stage_opts(&["tvos:24K122"], true);
        o.cache = Some(cache.display().to_string());
        let out = stage(&w.view(), &o).expect("stage");
        let r = only(&out);
        assert_eq!(r["status"], "installed", "{out}");
        assert_eq!((r["staged"].as_bool(), r["installed_by"].as_str()), (Some(false), Some("xcodebuild")));
        assert_eq!(r["runtime"], "com.apple.CoreSimulator.SimRuntime.tvOS-27-2");
        assert!(r["reason"].as_str().is_some_and(|s| s.contains("`tooling_apply` isn't needed")), "{r}");
        let warning = r["warning"].as_str().expect("xcodebuild's error is kept");
        assert!(warning.contains(if mode == Download::InstallsNoDmg { "no .dmg" } else { "did not return status" }), "{warning}");
        assert_eq!(w.ran.borrow().len(), runs, "a runtime that is there isn't downloaded again");
        assert_eq!((out["done"].as_u64(), &r["cache_fill"]["stored"]), (Some(1), &json!(false)), "{out}");
        assert!(!cache.exists(), "the cache got no entry");
        assert!(!w.state.join("apple-staged/tvos-24K122").exists());

        let text = fs::read_to_string(w.state.join("tooling/history.jsonl")).expect("history");
        let entry: HistoryEntry = serde_json::from_str(text.trim()).expect("one line");
        assert_eq!((entry.action, entry.package.as_str(), entry.from.as_deref()), (HistoryAction::Apply, "tvos:24K122", None));
        assert_eq!((entry.to.as_deref(), entry.who.as_str()), (Some("24K122"), "api"));

        // Asked again, nothing is downloaded or recorded twice.
        let again = stage(&w.view(), &o).expect("stage");
        assert_eq!(only(&again)["status"], "skipped", "{again}");
        assert_eq!(w.ran.borrow().len(), runs);
        assert_eq!(fs::read_to_string(w.state.join("tooling/history.jsonl")).expect("history"), text);
    }
}

#[test]
fn a_runtime_that_was_added_but_is_unusable_is_not_installed() {
    let w = World::new("self-install-unusable");
    w.download.set(Download::AddsUnusableAndFails);
    let out = stage(&w.view(), &stage_opts(&["tvos:24K122"], true)).expect("stage");
    let r = only(&out);
    assert_eq!((r["status"].as_str(), r["state"].as_str(), out["done"].as_u64()), (Some("failed"), Some("Unusable"), Some(0)), "{out}");
    let why = r["reason"].as_str().expect("reason");
    assert!(why.contains("Unusable") && why.contains("did not return status"), "{why}");
    assert!(r["hint"].as_str().is_some_and(|h| h.contains("restart the simulator service")), "{r}");
    assert_eq!(w.ran.borrow().len(), 1, "the same image isn't downloaded again");
    assert!(!w.state.join("tooling/history.jsonl").exists(), "nothing was installed");
    // Asked again: still there, still said to be unusable.
    let again = stage(&w.view(), &stage_opts(&["tvos:24K122"], true)).expect("stage");
    assert_eq!((only(&again)["status"].as_str(), only(&again)["state"].as_str()), (Some("skipped"), Some("Unusable")), "{again}");
}

#[test]
fn a_failed_download_says_when_the_runtimes_cannot_be_read_again() {
    let w = World::new("self-install-unknown");
    w.download.set(Download::Fails);
    let reads = Cell::new(0);
    let mut v = w.view();
    // The stage reads it twice before it downloads.
    v.inventory = Box::new(|_| {
        reads.set(reads.get() + 1);
        if reads.get() <= 2 { Ok(fixture()) } else { Ok(json!({"items": [], "errors": ["simctl runtime list -j: no answer"]})) }
    });
    let out = stage(&v, &stage_opts(&["tvos:24K122"], true)).expect("stage");
    let r = only(&out);
    assert_eq!(r["status"], "failed", "{out}");
    assert!(r["installed_unknown"].as_str().is_some_and(|s| s.contains("no answer") && s.contains("isn't known")), "{r}");
    assert!(!w.state.join("tooling/history.jsonl").exists());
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
    static CURL: std::sync::OnceLock<sim_apple_tooling::runtime_fetch::Curl> = std::sync::OnceLock::new();
    AppleChangeView {
        state,
        inventory: Box::new(|_| Ok(fixture())),
        run,
        free: &no_limit,
        store: Path::new("/store"),
        minute: None,
        poll: Duration::from_millis(1),
        arm64: true,
        native: Native {
            fetch: CURL.get_or_init(Default::default),
            catalog_url: String::new(),
            cache_default: None,
            var: &|_| None,
            arch: sim_apple_tooling::runtime_catalog::Arch::Arm64,
        },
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

#[path = "apple_installed_tests.rs"]
mod installed;

// The catalog and cache sources (#3663), against a local server: no request leaves this machine.
mod native_sources {
    use sim_apple_tooling::fake_http::{Server, Slow};
    use sim_apple_tooling::fake_s3::{Fault, Store};
    use sim_apple_tooling::runtime_fetch::aws_credentials::{Source, Var};
    use sim_apple_tooling::runtime_fetch::s3::{S3Fetch, Stored};
    use sim_apple_tooling::runtime_fetch::{Cache, Curl, Fetch, Fill};

    use super::*;

    const BUILD: &str = "24K122";
    const PATH: &str = "/downloads/AppleTVSimulatorRuntime_27.2.dmg";

    /// A catalog with one tvOS runtime: a disk image on `server` of `size` bytes, or, with
    /// `mobile_asset`, a cryptex that has no link.
    fn catalog(server: &str, size: usize, mobile_asset: bool) -> String {
        let delivery = if mobile_asset {
            "<key>downloadMethod</key><string>mobileAsset</string>".to_owned()
        } else {
            format!("<key>source</key><string>{server}{PATH}</string>")
        };
        let content = if mobile_asset { "cryptexDiskImage" } else { "diskImage" };
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict><key>downloadables</key><array><dict>
<key>category</key><string>simulator</string><key>contentType</key><string>{content}</string>
<key>fileSize</key><integer>{size}</integer><key>identifier</key><string>com.apple.dmg.AppleTVSimulatorSDK27_2</string>
<key>name</key><string>tvOS 27.2 Simulator Runtime</string><key>platform</key><string>com.apple.platform.appletvos</string>
<key>simulatorVersion</key><dict><key>buildUpdate</key><string>{BUILD}</string><key>version</key><string>27.2</string></dict>
{delivery}<key>version</key><string>27.2.0.1</string></dict></array></dict></plist>"#
        )
    }

    fn image() -> Vec<u8> {
        (0..150_000u32).map(|i| (i % 253) as u8).collect()
    }

    /// A server with the image at [`PATH`] and the catalog at `/index.plist`.
    fn serve(image: &[u8], mobile_asset: bool) -> Server {
        let server = Server::start(Vec::new());
        server.set(PATH, image.to_vec());
        server.set("/index.plist", catalog(&server.base, image.len(), mobile_asset).into_bytes());
        server
    }

    fn catalog_world(name: &str, server: &Server) -> World {
        let w = World::new(name);
        *w.catalog_url.borrow_mut() = server.url("/index.plist");
        w
    }

    fn opts(extra: Value) -> StageOptions {
        let mut p = json!({"platform": "ios", "items": [format!("tvos:{BUILD}")], "confirm": true});
        for (k, v) in extra.as_object().expect("object") {
            p[k] = v.clone();
        }
        stage_options(&p).expect("options")
    }

    fn requests_for(server: &Server, path: &str) -> usize {
        server.requests().iter().filter(|r| *r == path).count()
    }

    #[test]
    fn the_catalog_source_downloads_verifies_and_stages_without_xcodebuild() {
        let img = image();
        let server = serve(&img, false);
        let w = catalog_world("catalog", &server);
        let out = stage(&w.view(), &opts(json!({"source": "catalog"}))).expect("stage");
        let r = only(&out);
        assert_eq!(r["status"], "staged", "{out}");
        assert_eq!(r["source"], "catalog");
        assert_eq!(r["runtime_version"], "27.2");
        assert_eq!(r["bytes"], img.len());
        assert!(w.changes().is_empty(), "no xcodebuild: {:?}", w.commands());
        let dir = w.state.join("apple-staged/tvos-24K122");
        assert_eq!(fs::read(dir.join("AppleTVSimulatorRuntime_27.2.dmg")).expect("dmg"), img);
        assert!(!dir.join("AppleTVSimulatorRuntime_27.2.dmg.part").exists());
        let m: Value = serde_json::from_str(&fs::read_to_string(dir.join(rt::MANIFEST)).expect("manifest")).expect("json");
        assert_eq!(m["source"], "catalog");
        assert_eq!(m["sha256"].as_str().map(str::len), Some(64));
        // The stage is the one `apply` reads.
        assert_eq!(read_stage(&w.state, &rt::parse_item("tvos:24K122").expect("item")).map(|s| s.bytes), Some(img.len() as u64));
    }

    #[test]
    fn a_release_resolves_through_the_catalog_to_its_build() {
        let server = serve(&image(), false);
        let w = catalog_world("release", &server);
        let out = stage(&w.view(), &opts(json!({"source": "catalog", "items": ["tvos:27.2"]}))).expect("stage");
        let r = only(&out);
        assert_eq!(r["status"], "staged", "{out}");
        assert_eq!(r["revision"], BUILD);
        assert!(
            stage_options(&json!({"platform": "ios", "items": ["ios:18.6"], "source": "xcodebuild"}))
                .expect_err("xcodebuild")
                .contains("catalog")
        );
        let missing = stage(&w.view(), &opts(json!({"source": "catalog", "items": ["tvos:19.0"]}))).expect("stage");
        assert_eq!(only(&missing)["status"], "failed", "{missing}");
    }

    #[test]
    fn a_size_that_differs_from_the_catalogs_is_refused_and_nothing_is_staged() {
        let img = image();
        let server = serve(&img, false);
        // The catalog says one more byte than the server sends.
        server.set("/index.plist", catalog(&server.base, img.len() + 1, false).into_bytes());
        let w = catalog_world("short", &server);
        let out = stage(&w.view(), &opts(json!({"source": "catalog"}))).expect("stage");
        let r = only(&out);
        assert_eq!(r["status"], "failed", "{out}");
        assert!(r["reason"].as_str().is_some_and(|s| s.contains("catalog")), "{r}");
        assert!(
            !w.state.join("apple-staged/tvos-24K122").exists()
                || read_stage(&w.state, &rt::parse_item("tvos:24K122").expect("item")).is_none()
        );
        assert!(w.changes().is_empty());
    }

    #[test]
    fn a_release_waits_for_the_policy_before_the_catalog_is_read() {
        let server = serve(&image(), false);
        let w = catalog_world("release-ask", &server);
        let mut o = opts(json!({"items": ["tvos:27.2"]}));
        o.confirm = false;
        let out = stage(&w.view(), &o).expect("stage");
        assert_eq!(only(&out)["status"], "needs_confirmation", "{out}");
        assert!(server.requests().is_empty(), "{:?}", server.requests());
        assert!(w.commands().is_empty());
    }

    #[test]
    fn a_release_under_auto_is_decided_by_the_lock_once_the_catalog_names_its_build() {
        let server = serve(&image(), false);
        let w = catalog_world("release-auto", &server);
        w.set_policy(&json!({"policy": {"download": "auto"}}));
        let lock = super::super::super::policy::default_lock(&w.state);
        fs::create_dir_all(lock.parent().expect("dir")).expect("dir");
        let body = |rev: &str| json!({"version": 1, "packages": [{"id": format!("tvos:{BUILD}"), "revision": rev}]}).to_string();
        let mut o = opts(json!({"source": "catalog", "items": ["tvos:27.2"]}));
        o.confirm = false;
        // The lock pins the build the release resolves to: no prompt.
        fs::write(&lock, body(BUILD)).expect("lock");
        let out = stage(&w.view(), &o).expect("stage");
        assert_eq!(only(&out)["status"], "staged", "{out}");
        // The lock pins another revision: the build is known by then, and `auto` asks.
        fs::write(&lock, body("24K999")).expect("lock");
        fs::remove_dir_all(w.state.join("apple-staged")).expect("unstage");
        let out = stage(&w.view(), &o).expect("stage");
        assert_eq!(only(&out)["status"], "needs_confirmation", "{out}");
    }

    #[test]
    fn a_release_already_installed_is_skipped_under_ask_with_a_yes() {
        let server = serve(&image(), false);
        server.set("/index.plist", catalog(&server.base, image().len(), false).replace(BUILD, "24K150").into_bytes());
        let w = catalog_world("release-installed", &server);
        w.set_policy(&json!({"policy": {"download": "ask"}}));
        let out = stage(&w.view(), &opts(json!({"source": "catalog", "items": ["tvos:27.2"]}))).expect("stage");
        assert_eq!(only(&out)["status"], "skipped", "{out}");
        assert!(server.requests().iter().all(|r| r != PATH));
    }

    #[test]
    fn a_relative_cache_dir_is_refused_on_the_server() {
        let err = stage_options(&json!({"platform": "ios", "cache": "rtcache"})).expect_err("relative");
        assert!(err.contains("absolute"), "{err}");
        // The environment's default is checked when the stage runs.
        let w = World::new("relative-cache");
        let mut view = w.view();
        view.native.cache_default = Some("rtcache".into());
        let err = stage(&view, &opts(json!({}))).expect_err("relative default");
        assert!(err.contains("absolute"), "{err}");
    }

    #[test]
    fn a_build_name_from_the_catalog_that_is_a_path_is_refused() {
        let server = serve(&image(), false);
        server.set("/index.plist", catalog(&server.base, 10, false).replace(BUILD, "../x").into_bytes());
        let w = catalog_world("evil-build", &server);
        fs::write(w.state.join("marker"), b"keep").expect("marker");
        let out = stage(&w.view(), &opts(json!({"source": "catalog", "items": ["tvos:27.2"]}))).expect("stage");
        assert_eq!(only(&out)["status"], "failed", "{out}");
        assert!(only(&out)["reason"].as_str().is_some_and(|s| s.contains("unusable")), "{out}");
        assert!(w.state.join("marker").is_file(), "nothing outside the stage directory was touched");
        assert!(server.requests().iter().all(|r| r != PATH));
    }

    #[test]
    fn the_catalog_waits_for_the_license() {
        let server = serve(&image(), false);
        let w = catalog_world("license", &server);
        w.license.set(false);
        let out = stage(&w.view(), &opts(json!({"source": "catalog"}))).expect("stage");
        let r = only(&out);
        assert_eq!(r["status"], "failed");
        assert!(r["reason"].as_str().is_some_and(|s| s.contains("license")), "{r}");
        assert!(server.requests().is_empty(), "nothing was requested before the license: {:?}", server.requests());
        // `auto` goes on to xcodebuild, saying why the catalog was passed over.
        let auto = stage(&w.view(), &opts(json!({}))).expect("stage");
        let r = only(&auto);
        assert_eq!(r["status"], "staged", "{auto}");
        assert_eq!(r["source"], "xcodebuild");
        assert!(r["native_skipped"][0].as_str().is_some_and(|s| s.contains("license")), "{r}");
        assert!(server.requests().is_empty());
    }

    #[test]
    fn a_runtime_without_a_link_falls_back_to_xcodebuild_under_auto_only() {
        let server = serve(&image(), true);
        let w = catalog_world("mobileasset", &server);
        let only_catalog = stage(&w.view(), &opts(json!({"source": "catalog"}))).expect("stage");
        let r = only(&only_catalog);
        assert_eq!(r["status"], "failed");
        assert!(r["reason"].as_str().is_some_and(|s| s.contains("MobileAsset")), "{r}");
        assert!(w.changes().is_empty());
        let auto = stage(&w.view(), &opts(json!({}))).expect("stage");
        let r = only(&auto);
        assert_eq!((r["status"].as_str(), r["source"].as_str()), (Some("staged"), Some("xcodebuild")), "{auto}");
        assert_eq!(w.changes().len(), 1);
    }

    #[test]
    fn a_second_host_reads_the_cache_and_asks_apple_for_nothing() {
        let img = image();
        let server = serve(&img, false);
        let shared = sim_core::scratch::Scratch::new("simee-apple-cache");
        let cache = shared.join("runtimes");
        let cache_arg = cache.display().to_string();

        let first = catalog_world("host-a", &server);
        let out = stage(&first.view(), &opts(json!({"cache": cache_arg}))).expect("stage");
        let r = only(&out);
        assert_eq!((r["status"].as_str(), r["source"].as_str()), (Some("staged"), Some("catalog")), "{out}");
        assert_eq!(r["cache_fill"]["stored"], true, "{r}");
        let before = server.requests();
        assert_eq!(requests_for(&server, PATH), 1);

        // A second state dir: it never sees the first host's stage.
        let second = catalog_world("host-b", &server);
        let out = stage(&second.view(), &opts(json!({"cache": cache_arg}))).expect("stage");
        let r = only(&out);
        assert_eq!((r["status"].as_str(), r["source"].as_str()), (Some("staged"), Some("cache")), "{out}");
        assert_eq!(server.requests(), before, "the second host made no request");
        assert!(second.changes().is_empty() && !second.commands().iter().any(|c| c.contains("-license")), "{:?}", second.commands());
        let dir = second.state.join("apple-staged/tvos-24K122");
        assert_eq!(fs::read(dir.join("AppleTVSimulatorRuntime_27.2.dmg")).expect("dmg"), img);
        assert_eq!(out["cache"], cache_arg.as_str());
    }

    #[test]
    fn a_cache_entry_that_fails_verification_is_not_staged() {
        let img = image();
        let server = serve(&img, false);
        let shared = sim_core::scratch::Scratch::new("simee-apple-cache-bad");
        let cache = shared.join("runtimes");
        let cache_arg = cache.display().to_string();
        let a = catalog_world("bad-a", &server);
        let first = stage(&a.view(), &opts(json!({"cache": cache_arg}))).expect("stage");
        let r = only(&first);
        assert_eq!((r["status"].as_str(), r["source"].as_str()), (Some("staged"), Some("catalog")), "{first}");
        // Same size, one byte flipped: only the digest can tell.
        let entry = cache.join("tvos-24K122/AppleTVSimulatorRuntime_27.2.dmg");
        let mut bytes = fs::read(&entry).expect("entry");
        bytes[10] ^= 0xff;
        fs::write(&entry, bytes).expect("tamper");
        let b = catalog_world("bad-b", &server);
        let out = stage(&b.view(), &opts(json!({"cache": cache_arg, "source": "cache"}))).expect("stage");
        let r = only(&out);
        assert_eq!(r["status"], "failed", "{out}");
        assert!(r["reason"].as_str().is_some_and(|s| s.contains("verification")), "{r}");
        assert!(read_stage(&b.state, &rt::parse_item("tvos:24K122").expect("item")).is_none());
        // Under `auto` the bad entry is passed over and the catalog serves the runtime.
        let c = catalog_world("bad-c", &server);
        let out = stage(&c.view(), &opts(json!({"cache": cache_arg}))).expect("stage");
        let r = only(&out);
        assert_eq!((r["status"].as_str(), r["source"].as_str()), (Some("staged"), Some("catalog")), "{out}");
        assert!(r["native_skipped"][0].as_str().is_some_and(|s| s.contains("verification")), "{r}");
        // The fill repaired the entry: a fourth host reads it from the cache.
        assert_eq!(fs::read(&entry).expect("entry"), img);
        let d = catalog_world("bad-d", &server);
        let out = stage(&d.view(), &opts(json!({"cache": cache_arg, "source": "cache"}))).expect("stage");
        assert_eq!(only(&out)["source"], "cache", "{out}");
    }

    #[test]
    fn a_manifest_that_names_a_path_outside_the_cache_is_refused() {
        let shared = sim_core::scratch::Scratch::new("simee-apple-cache-escape");
        let dir = shared.join("runtimes/tvos-24K122");
        fs::create_dir_all(&dir).expect("dir");
        fs::write(
            dir.join("manifest.json"),
            json!({"manifest_version": 1, "platform": "tvos", "build": BUILD, "name": "../../escape.dmg", "bytes": 4, "sha256": "0".repeat(64)})
                .to_string(),
        )
        .expect("manifest");
        let w = World::new("escape");
        let out =
            stage(&w.view(), &opts(json!({"cache": shared.join("runtimes").display().to_string(), "source": "cache"}))).expect("stage");
        assert_eq!(only(&out)["status"], "failed", "{out}");
        assert!(!shared.join("escape.dmg").exists() && !w.state.join("escape.dmg").exists());
    }

    #[test]
    fn a_mirror_serves_a_cache_over_http() {
        let img = image();
        let sha = sim_apple_tooling::runtime_fetch::hash_bytes(&img);
        let entry = sim_apple_tooling::runtime_fetch::Entry { name: "mirror.dmg".into(), bytes: img.len() as u64, sha256: sha };
        let server = Server::start(vec![
            ("/rt/tvos-24K122/manifest.json".into(), sim_apple_tooling::runtime_fetch::entry_manifest("tvos", BUILD, &entry).into_bytes()),
            ("/rt/tvos-24K122/mirror.dmg".into(), img.clone()),
        ]);
        // The mirror is `http` on this host only; Apple's own hosts are never named.
        let w = World::new("mirror");
        let out = stage(&w.view(), &opts(json!({"cache": server.url("/rt?token=s3cret"), "source": "cache"}))).expect("stage");
        let r = only(&out);
        assert!(!out.to_string().contains("s3cret"), "the query is never echoed: {out}");
        assert!(server.requests().iter().all(|p| p.ends_with("?token=s3cret")), "{:?}", server.requests());
        assert_eq!((r["status"].as_str(), r["source"].as_str()), (Some("staged"), Some("cache")), "{out}");
        assert_eq!(fs::read(w.state.join("apple-staged/tvos-24K122/mirror.dmg")).expect("dmg"), img);
        assert!(r.get("cache_fill").is_none(), "a mirror is read only");
    }

    /// The store of the bucket tests: `farm` with one entry for the runtime, whose image is `image`.
    fn bucket(image: &[u8], manifest_of: &[u8]) -> Server {
        let sha256 = sim_apple_tooling::runtime_fetch::hash_bytes(manifest_of);
        let entry = sim_apple_tooling::runtime_fetch::Entry { name: "shared.dmg".into(), bytes: manifest_of.len() as u64, sha256 };
        Server::start(vec![
            (
                "/farm/rt/tvos-24K122/manifest.json".into(),
                sim_apple_tooling::runtime_fetch::entry_manifest("tvos", BUILD, &entry).into_bytes(),
            ),
            ("/farm/rt/tvos-24K122/shared.dmg".into(), image.to_vec()),
        ])
    }

    /// The host's curl, with the credentials of a test's environment for a bucket.
    struct HostFetch<'a> {
        curl: Curl,
        var: Var<'a>,
    }

    impl HostFetch<'_> {
        fn s3(&self) -> S3Fetch<'_> {
            let program = std::env::temp_dir().join("simee-no-such-dir/aws");
            let source = Source::new(self.var, program, Duration::from_secs(20));
            S3Fetch { curl: &self.curl, source, now: &std::time::SystemTime::now }
        }
    }

    impl Fetch for HostFetch<'_> {
        fn get(&self, url: &str, dest: &Path, max: u64, canceled: &dyn Fn() -> bool, progress: &dyn Fn(u64)) -> Result<(), String> {
            self.curl.get(url, dest, max, canceled, progress)
        }

        fn get_from(
            &self,
            cache: &Cache,
            rel: &str,
            dest: &Path,
            max: u64,
            canceled: &dyn Fn() -> bool,
            progress: &dyn Fn(u64),
        ) -> Result<(), String> {
            self.s3().get(cache, rel, dest, max, canceled, progress)
        }

        fn store(&self, cache: &Cache, fill: &Fill<'_>, canceled: &dyn Fn() -> bool, progress: &dyn Fn(u64)) -> Result<Stored, String> {
            self.s3().store(cache, fill, canceled, progress)
        }
    }

    /// Stages from `s3://farm/rt` on `store`, with credentials or without.
    fn stage_from_bucket(w: &World, store: &Server, credentials: bool, extra: Value) -> Value {
        stage_from_bucket_with(Curl::default(), w, &store.base, credentials, extra)
    }

    fn stage_from_bucket_with(curl: Curl, w: &World, store: &str, credentials: bool, extra: Value) -> Value {
        let var = |key: &str| match key {
            "SIMEE_RUNTIME_CACHE_ENDPOINT" => Some(store.into()),
            "AWS_REGION" => Some("eu-west-1".into()),
            "AWS_ACCESS_KEY_ID" if credentials => Some("IDVALUE".into()),
            "AWS_SECRET_ACCESS_KEY" if credentials => Some("s3cret".into()),
            "AWS_SESSION_TOKEN" if credentials => Some("t0ken".into()),
            _ => None,
        };
        let fetch = HostFetch { curl, var: &var };
        let mut view = w.view();
        view.native.var = &var;
        view.native.fetch = &fetch;
        view.native.cache_default = Some("s3://farm/rt".into());
        let out = stage(&view, &opts(extra)).expect("stage");
        for hidden in ["IDVALUE", "s3cret", "t0ken", "Signature"] {
            assert!(!out.to_string().contains(hidden), "{out}");
        }
        assert_eq!(out["cache"], "s3://farm/rt");
        out
    }

    #[test]
    fn a_bucket_serves_a_runtime_and_apple_is_asked_for_nothing() {
        let img = image();
        let (apple, store) = (serve(&img, false), bucket(&img, &img));
        let w = catalog_world("bucket", &apple);
        let out = stage_from_bucket(&w, &store, true, json!({}));
        let r = only(&out);
        assert_eq!((r["status"].as_str(), r["source"].as_str()), (Some("staged"), Some("cache")), "{out}");
        assert_eq!(r["object"], "s3://farm/rt/tvos-24K122/shared.dmg");
        assert!(r.get("cache_fill").is_none() && r.get("native_skipped").is_none(), "{r}");
        assert_eq!(store.requests(), ["/farm/rt/tvos-24K122/manifest.json", "/farm/rt/tvos-24K122/shared.dmg"]);
        assert!(store.seen().iter().all(|s| s.header("authorization").is_some_and(|a| a.starts_with("AWS4-HMAC-SHA256 "))));
        assert!(apple.requests().is_empty(), "{:?}", apple.requests());
        assert!(w.commands().iter().all(|c| !c.contains("xcodebuild")), "{:?}", w.commands());
        assert_eq!(fs::read(w.state.join("apple-staged/tvos-24K122/shared.dmg")).expect("dmg"), img);
        let applied = apply(&w.view(), &apply_opts(json!({"confirm": true}))).expect("apply");
        assert_eq!(only(&applied)["status"], "applied", "{applied}");
        assert!(apple.requests().is_empty() && w.commands().iter().all(|c| !c.contains("xcodebuild")), "{:?}", w.commands());
    }

    #[test]
    fn a_store_that_stops_answering_is_passed_over_and_the_catalog_serves() {
        let img = image();
        let (apple, store) = (serve(&img, false), bucket(&img, &img));
        let object = "/farm/rt/tvos-24K122/shared.dmg";
        // The first try and its three retries.
        for _ in 0..4 {
            store.slow(object, Slow::Silent);
        }
        let w = catalog_world("bucket-silent", &apple);
        let curl = Curl { stall_secs: 3, longest_wait: Duration::ZERO, ..Curl::default() };
        let out = stage_from_bucket_with(curl, &w, &store.base, true, json!({}));
        let r = only(&out);
        assert_eq!((r["status"].as_str(), r["source"].as_str()), (Some("staged"), Some("catalog")), "{out}");
        assert!(r["native_skipped"][0].as_str().is_some_and(|s| s.starts_with("cache: ") && s.contains("stopped sending")), "{r}");
        assert_eq!(requests_for(&store, object), 4);
    }

    #[test]
    fn without_credentials_the_result_says_so_and_the_catalog_serves() {
        let img = image();
        let (apple, store) = (serve(&img, false), bucket(&img, &img));
        let w = catalog_world("bucket-no-credentials", &apple);
        let only_cache = stage_from_bucket(&w, &store, false, json!({"source": "cache"}));
        let r = only(&only_cache);
        assert_eq!(r["status"], "failed", "{r}");
        assert!(r["reason"].as_str().is_some_and(|s| s.contains("AWS_ACCESS_KEY_ID") && s.contains("s3://farm/rt")), "{r}");
        assert!(apple.requests().is_empty());
        let out = stage_from_bucket(&w, &store, false, json!({}));
        let r = only(&out);
        assert_eq!((r["status"].as_str(), r["source"].as_str()), (Some("staged"), Some("catalog")), "{out}");
        assert!(r["native_skipped"][0].as_str().is_some_and(|s| s.contains("no AWS credentials")), "{r}");
        assert!(r.get("object").is_none() && r.get("cache_fill").is_none(), "{r}");
        assert!(store.requests().is_empty(), "nothing is asked without a signature");
        assert_eq!(requests_for(&apple, PATH), 1);
    }

    #[test]
    fn a_tampered_object_is_refused_and_the_result_says_what_comes_next() {
        let img = image();
        let mut tampered = img.clone();
        tampered[10] ^= 0xff;
        let (apple, store) = (serve(&img, false), bucket(&tampered, &img));
        let w = catalog_world("bucket-tampered", &apple);
        let only_cache = stage_from_bucket(&w, &store, true, json!({"source": "cache"}));
        let r = only(&only_cache);
        assert_eq!(r["status"], "failed", "{r}");
        assert!(r["reason"].as_str().is_some_and(|s| s.contains("SHA-256") && s.contains("stays in the bucket")), "{r}");
        assert!(r["hint"].as_str().is_some_and(|s| s.contains("source: auto")), "{r}");
        assert!(read_stage(&w.state, &rt::parse_item("tvos:24K122").expect("item")).is_none());
        let out = stage_from_bucket(&w, &store, true, json!({}));
        let r = only(&out);
        assert_eq!((r["status"].as_str(), r["source"].as_str()), (Some("staged"), Some("catalog")), "{out}");
        assert!(r["native_skipped"][0].as_str().is_some_and(|s| s.contains("failed verification")), "{r}");
        assert_eq!(fs::read(w.state.join("apple-staged/tvos-24K122/AppleTVSimulatorRuntime_27.2.dmg")).expect("dmg"), img);
    }

    const MANIFEST: &str = "/farm/rt/tvos-24K122/manifest.json";

    /// Stages with `s3://farm/rt` on `store` as the cache, whose uploads have parts of 40,000 bytes.
    pub(super) fn stage_with_store(w: &World, store: &Store, credentials: bool, extra: Value) -> Value {
        let curl = Curl { longest_wait: Duration::ZERO, part_bytes: 40_000, ..Curl::default() };
        stage_from_bucket_with(curl, w, &store.base, credentials, extra)
    }

    #[test]
    fn a_fetched_runtime_is_stored_in_the_bucket_and_another_host_stages_it_from_there() {
        let img = image();
        let (apple, store) = (serve(&img, false), Store::start());
        let first = catalog_world("write-a", &apple);
        let out = stage_with_store(&first, &store, true, json!({"cache_write": true}));
        let r = only(&out);
        assert_eq!((r["status"].as_str(), r["source"].as_str()), (Some("staged"), Some("catalog")), "{out}");
        assert_eq!((&r["cache_fill"]["stored"], &r["cache_fill"]["was_there"]), (&json!(true), &json!(false)), "{r}");
        let object = r["cache_fill"]["object"].as_str().expect("object").to_owned();
        assert!(store.log().iter().any(|l| l.contains("partNumber=4")), "{:?}", store.log());
        assert_eq!((store.object(object.strip_prefix("s3:/").expect("s3")), store.unfinished()), (Some(img.clone()), 0));

        let before = apple.requests();
        let second = catalog_world("write-b", &apple);
        let out = stage_with_store(&second, &store, true, json!({"cache_write": true}));
        let r = only(&out);
        assert_eq!((r["status"].as_str(), r["source"].as_str()), (Some("staged"), Some("cache")), "{out}");
        assert_eq!(r["object"], object);
        assert!(r.get("cache_fill").is_none(), "it came from there: {r}");
        assert_eq!(r["runtime_version"], "27.2");
        assert_eq!(apple.requests(), before, "Apple is asked for nothing");
        let applied = apply(&second.view(), &apply_opts(json!({"confirm": true}))).expect("apply");
        assert_eq!(only(&applied)["status"], "applied", "{applied}");
    }

    #[test]
    fn what_xcodebuild_fetched_is_stored_too() {
        let (store, w) = (Store::start(), World::new("write-xcodebuild"));
        let out = stage_with_store(&w, &store, true, json!({"source": "xcodebuild", "cache_write": true}));
        let r = only(&out);
        assert_eq!((r["source"].as_str(), &r["cache_fill"]["stored"]), (Some("xcodebuild"), &json!(true)), "{out}");
        assert!(store.object(MANIFEST).is_some());
        assert_eq!(r["sha256"].as_str().map(str::len), Some(64));
    }

    #[test]
    fn without_the_option_nothing_is_written_to_a_bucket() {
        let apple = serve(&image(), false);
        for extra in [json!({}), json!({"cache_write": false}), json!({"source": "xcodebuild"})] {
            let (store, w) = (Store::start(), catalog_world("write-off", &apple));
            let out = stage_with_store(&w, &store, true, extra);
            let r = only(&out);
            assert_eq!(r["status"], "staged", "{out}");
            assert!(r.get("cache_fill").is_none(), "{r}");
            assert!(store.objects().is_empty() && store.log().iter().all(|l| l.starts_with("GET ")), "{:?}", store.log());
        }
        // A directory is filled unless the call says no.
        let shared = sim_core::scratch::Scratch::new("simee-apple-cache-off");
        let cache = shared.join("runtimes");
        let w = catalog_world("write-off-dir", &apple);
        let out = stage(&w.view(), &opts(json!({"cache": cache.display().to_string(), "cache_write": false}))).expect("stage");
        assert!(only(&out)["status"] == "staged" && only(&out).get("cache_fill").is_none() && !cache.exists(), "{out}");
    }

    #[test]
    fn a_host_that_may_not_write_stages_the_runtime_and_says_why_it_isnt_stored() {
        let apple = serve(&image(), false);
        for (credentials, says) in [(true, "s3:PutObject"), (false, "no AWS credentials")] {
            let (store, w) = (Store::start(), catalog_world("write-denied", &apple));
            store.read_only();
            let out = stage_with_store(&w, &store, credentials, json!({"cache_write": true}));
            let r = only(&out);
            assert_eq!((r["status"].as_str(), &r["cache_fill"]["stored"]), (Some("staged"), &json!(false)), "{out}");
            assert!(r["cache_fill"]["reason"].as_str().is_some_and(|s| s.contains(says)), "{r}");
            assert!(store.objects().is_empty());
            let applied = apply(&w.view(), &apply_opts(json!({"confirm": true}))).expect("apply");
            assert_eq!(only(&applied)["status"], "applied", "{applied}");
        }
    }

    #[test]
    fn a_store_that_failed_is_done_from_the_stage_by_the_next_call() {
        let apple = serve(&image(), false);
        let (store, w) = (Store::start(), catalog_world("write-again", &apple));
        store.fault("partNumber=2", Fault::Refuse(403, "AccessDenied"));
        let out = stage_with_store(&w, &store, true, json!({"cache_write": true}));
        assert_eq!(only(&out)["cache_fill"]["stored"], false, "{out}");
        assert_eq!((store.objects().len(), store.unfinished()), (0, 0));
        let before = apple.requests();
        let plain = stage_with_store(&w, &store, true, json!({}));
        assert!(only(&plain)["reused"] == true && only(&plain).get("cache_fill").is_none(), "{plain}");
        let out = stage_with_store(&w, &store, true, json!({"cache_write": true}));
        let r = only(&out);
        assert_eq!((&r["reused"], &r["cache_fill"]["stored"]), (&json!(true), &json!(true)), "{out}");
        assert_eq!(apple.requests(), before);
        // Once it is installed there is no image any more.
        add_runtime(&mut w.inventory.borrow_mut(), BUILD);
        let out = stage_with_store(&w, &store, true, json!({"cache_write": true}));
        let r = only(&out);
        assert_eq!((r["status"].as_str(), &r["cache_fill"]["stored"]), (Some("skipped"), &json!(false)), "{out}");
    }

    #[test]
    fn a_canceled_store_keeps_the_stage_and_leaves_nothing_in_the_bucket() {
        let apple = serve(&image(), false);
        let (store, w) = (Rc::new(Store::start()), catalog_world("write-cancel", &apple));
        let seen = Rc::clone(&store);
        let hooks = crate::progress::CallHooks {
            canceled: Box::new(move || seen.log().iter().any(|l| l.contains("partNumber=2"))),
            progress: Box::new(|_| {}),
        };
        let out = crate::progress::with_call_hooks(hooks, || stage_with_store(&w, &store, true, json!({"cache_write": true})));
        let r = only(&out);
        assert_eq!((r["status"].as_str(), &r["cache_fill"]["stored"]), (Some("staged"), &json!(false)), "{out}");
        assert_eq!(r["cache_fill"]["reason"], "canceled");
        assert_eq!((store.objects().len(), store.unfinished()), (0, 0), "{:?}", store.log());
        assert!(read_stage(&w.state, &rt::parse_item("tvos:24K122").expect("item")).is_some());
    }

    #[test]
    fn a_bad_entry_in_the_bucket_is_reported_and_not_replaced() {
        let img = image();
        let apple = serve(&img, false);
        let mut tampered = img.clone();
        tampered[10] ^= 0xff;
        let sha256 = sim_apple_tooling::runtime_fetch::hash_bytes(&img);
        let entry = sim_apple_tooling::runtime_fetch::Entry { name: "shared.dmg".into(), bytes: img.len() as u64, sha256 };
        let manifest = sim_apple_tooling::runtime_fetch::entry_manifest("tvos", BUILD, &entry).into_bytes();
        let (store, w) = (Store::start(), catalog_world("write-bad", &apple));
        store.set(MANIFEST, manifest.clone());
        store.set("/farm/rt/tvos-24K122/shared.dmg", tampered.clone());
        let out = stage_with_store(&w, &store, true, json!({"cache_write": true}));
        let r = only(&out);
        assert_eq!((r["source"].as_str(), &r["cache_fill"]["stored"]), (Some("catalog"), &json!(false)), "{out}");
        assert!(r["cache_fill"]["reason"].as_str().is_some_and(|s| s.contains("remove s3://farm/rt/tvos-24K122/")), "{r}");
        assert_eq!((store.object(MANIFEST), store.object("/farm/rt/tvos-24K122/shared.dmg")), (Some(manifest), Some(tampered)));
        assert_eq!(store.objects().len(), 2);

        // The next call has the same answer from the stage, which looks at the image's size only.
        let again = |w: &World| only(&stage_with_store(w, &store, true, json!({"cache_write": true}))).clone();
        let r = again(&w);
        assert_eq!((&r["reused"], &r["cache_fill"]["stored"]), (&json!(true), &json!(false)), "{r}");
        assert!(r["cache_fill"]["reason"].as_str().is_some_and(|s| s.contains("remove s3://farm/rt/tvos-24K122/")), "{r}");
        // So has one after a stage that wasn't to store it.
        let plain = catalog_world("write-bad-later", &apple);
        assert_eq!(only(&stage_with_store(&plain, &store, true, json!({})))["status"], "staged");
        assert_eq!(again(&plain)["cache_fill"]["stored"], false);
        // Once the entry is removed there, the stage's image is stored, and the refusal is forgotten.
        store.remove(MANIFEST);
        store.remove("/farm/rt/tvos-24K122/shared.dmg");
        assert_eq!(again(&w)["cache_fill"]["was_there"], false);
        let r = again(&w);
        assert_eq!((&r["cache_fill"]["stored"], &r["cache_fill"]["was_there"]), (&json!(true), &json!(true)), "{r}");
    }

    #[test]
    fn a_good_entry_that_couldnt_be_fetched_is_not_named_as_one_to_remove() {
        let img = image();
        let apple = serve(&img, false);
        let sha256 = sim_apple_tooling::runtime_fetch::hash_bytes(&img);
        let entry = sim_apple_tooling::runtime_fetch::Entry { name: "shared.dmg".into(), bytes: img.len() as u64, sha256 };
        let store = Store::start();
        store.set(MANIFEST, sim_apple_tooling::runtime_fetch::entry_manifest("tvos", BUILD, &entry).into_bytes());
        store.set("/farm/rt/tvos-24K122/shared.dmg", img);
        // The store drops the download, and says no to the try after it.
        store.fault("GET /farm/rt/tvos-24K122/shared.dmg", Fault::LoseAnswer);
        store.fault("GET /farm/rt/tvos-24K122/shared.dmg", Fault::Refuse(404, "NoSuchKey"));
        let w = catalog_world("write-dropped", &apple);
        let out = stage_with_store(&w, &store, true, json!({"cache_write": true}));
        let r = only(&out);
        assert_eq!(r["source"], "catalog", "{out}");
        assert!(r["native_skipped"][0].as_str().is_some_and(|s| s.starts_with("cache: ")), "{r}");
        assert_eq!((&r["cache_fill"]["stored"], &r["cache_fill"]["was_there"]), (&json!(true), &json!(true)), "{r}");
        assert!(!out.to_string().contains("remove s3://"), "{out}");
    }

    #[test]
    fn cache_write_needs_a_cache_that_can_be_written_and_the_question_names_it() {
        let w = World::new("write-where");
        let none = stage(&w.view(), &opts(json!({"cache_write": true}))).expect_err("no cache");
        assert!(none.contains("SIMEE_RUNTIME_CACHE"), "{none}");
        let mirror = stage(&w.view(), &opts(json!({"cache": "https://m.example/rt?t=s3cret", "cache_write": true}))).expect_err("a mirror");
        assert!(mirror.contains("https://m.example/rt is a read-only mirror") && !mirror.contains("s3cret"), "{mirror}");
        let asks = stage(&w.view(), &opts(json!({"cache": "s3://farm/rt", "cache_write": true, "confirm": false}))).expect("asks");
        assert!(only(&asks)["would"].as_str().is_some_and(|s| s.ends_with(", and store it in s3://farm/rt")), "{asks}");
        assert!(w.commands().is_empty());
    }

    #[test]
    fn an_endpoint_is_no_parameter_of_a_call() {
        for key in ["endpoint", "cache_endpoint"] {
            let mut p = json!({"platform": "ios", "cache": "s3://farm/rt"});
            p[key] = json!("https://store.example");
            let err = stage_options(&p).expect_err("refused");
            assert!(err.contains(&format!("unknown parameter `{key}`")) && err.contains("SIMEE_RUNTIME_CACHE_ENDPOINT"), "{err}");
        }
    }

    #[test]
    fn where_credentials_come_from_is_no_parameter_of_a_call() {
        for key in ["credentials", "cache_credentials"] {
            let mut p = json!({"platform": "ios", "cache": "s3://farm/rt"});
            p[key] = json!("instance");
            let err = stage_options(&p).expect_err("refused");
            assert!(err.contains(&format!("unknown parameter `{key}`")) && err.contains("SIMEE_RUNTIME_CACHE_CREDENTIALS"), "{err}");
        }
    }

    #[test]
    fn xcodebuild_fills_a_writable_cache_and_source_xcodebuild_ignores_it() {
        let shared = sim_core::scratch::Scratch::new("simee-apple-cache-fill");
        let cache = shared.join("runtimes");
        let w = World::new("fill");
        let out = stage(&w.view(), &opts(json!({"cache": cache.display().to_string(), "source": "xcodebuild"}))).expect("stage");
        let r = only(&out);
        assert_eq!((r["status"].as_str(), r["source"].as_str()), (Some("staged"), Some("xcodebuild")), "{out}");
        assert!(cache.join("tvos-24K122/manifest.json").is_file(), "{r}");
        assert!(!w.commands().iter().any(|c| c.contains("-license")), "the license is the catalog's gate only");
    }
}

/// The host of #6022: Xcode 26.6 (its SDK 26.5.1, the 26.5 runtime installed) and 27.1 (its runtime
/// only for the iPhone Duo).
#[test]
fn no_items_on_a_point_release_and_a_one_device_runtime_stage_nothing() {
    let host: Value =
        serde_json::from_str(include_str!("../../../sim-apple-tooling/testdata/pairings-xcode26.6-27.1.json")).expect("fixture");
    let xcodes: Vec<Xcode> = host["xcodes"]
        .as_array()
        .expect("xcodes")
        .iter()
        .map(|x| Xcode {
            app: x["app"].as_str().expect("app").into(),
            version: x["version"].as_str().and_then(sim_core::apple_runtime::version_of),
            build: x["build"].as_str().map(str::to_owned),
            bytes: None,
            selected: false,
            simee: false,
            matches: at::parse_matches(&x["matches"].to_string()),
        })
        .collect();
    let w = World::new("stage-pairings");
    *w.inventory.borrow_mut() = at::inventory(
        &Inventory {
            xcodes,
            runtimes: sim_core::apple_runtime::parse_runtimes(&host["runtime_list"].to_string()),
            device_types: at::parse_device_types(&host["list_runtimes"].to_string()),
            sets: Vec::new(),
            sizes: false,
            goldens: Vec::new(),
            goldens_error: None,
        },
        Some("sim_runtime"),
    );
    let fetch = CatalogText(include_str!("../../../sim-apple-tooling/testdata/index2-pairings.plist"));
    *w.catalog_url.borrow_mut() = "https://catalog.test/index2".into();
    for source in ["auto", "xcodebuild"] {
        let mut v = w.view();
        v.native.fetch = &fetch;
        let o = stage_options(&json!({"platform": "ios", "confirm": true, "source": source})).expect("options");
        let r = stage(&v, &o).expect("stage");
        assert_eq!(r["done"], 0, "{r}");
        // 26.5's SDK has its runtime; 27.1's own build isn't published, so xcodebuild isn't asked.
        let one = only(&r);
        assert_eq!(
            (one["id"].as_str(), one["status"].as_str(), one["published"].as_bool()),
            (Some("ios:24A9275"), Some("skipped"), Some(false))
        );
        assert!(one["reason"].as_str().is_some_and(|s| s.contains("lists no iOS build 24A9275")), "{one}");
        assert!(!one.to_string().contains("24A94425"), "the iPhone Duo's runtime is no answer: {one}");
        assert_eq!(w.changes(), Vec::<String>::new());
        assert!(!w.state.join("apple-staged/ios-24A9275").exists());
    }
    // A cache that can't be read is named beside it.
    let mut v = w.view();
    v.native.fetch = &fetch;
    v.native.cache_default = Some("s3://farm/rt".into());
    let o = stage_options(&json!({"platform": "ios", "confirm": true})).expect("options");
    let r = stage(&v, &o).expect("stage");
    let one = only(&r);
    assert_eq!((one["status"].as_str(), one["published"].as_bool()), (Some("skipped"), Some(false)), "{one}");
    assert!(one["native_skipped"][0].as_str().is_some_and(|s| s.starts_with("cache: ") && s.contains("s3://farm/rt")), "{one}");
    // A build named by hand is still asked for.
    let mut v = w.view();
    v.native.fetch = &fetch;
    w.download.set(Download::Fails);
    let r = stage(&v, &stage_opts(&["ios:23F81a"], true)).expect("stage");
    assert_eq!(only(&r)["status"], "failed");
    assert!(w.changes()[0].contains("-buildVersion 23F81a"), "{:?}", w.changes());
}

/// Serves one text for every URL.
struct CatalogText(&'static str);

impl sim_apple_tooling::runtime_fetch::Fetch for CatalogText {
    fn get(&self, _: &str, dest: &Path, _: u64, _: &dyn Fn() -> bool, _: &dyn Fn(u64)) -> Result<(), String> {
        fs::write(dest, self.0).map_err(|e| e.to_string())
    }
}

#[test]
fn the_catalog_is_kept_for_the_next_check_and_has_a_time_limit() {
    use super::super::apple_native::{read_catalog, saved_catalog};
    let w = World::new("catalog-copy");
    let (url, hour) = ("https://catalog.test/index2", Duration::from_secs(3600));
    assert!(saved_catalog(url, &w.state, hour).is_none());
    let fetch = CatalogText(include_str!("../../../sim-apple-tooling/testdata/index2-pairings.plist"));
    let got = read_catalog(&fetch, url, &w.state).unwrap_or_else(|m| panic!("{}", m.reason()));
    let kept = saved_catalog(url, &w.state, hour).expect("kept");
    assert_eq!(kept.assets.len(), got.assets.len());
    assert!(saved_catalog("https://mirror.test/index2", &w.state, hour).is_none(), "another catalog's copy");
    assert!(saved_catalog(url, &w.state, Duration::ZERO).is_none(), "too old");

    /// Never answers; stops only when told to.
    struct Silent;
    impl sim_apple_tooling::runtime_fetch::Fetch for Silent {
        fn get(&self, _: &str, _: &Path, _: u64, canceled: &dyn Fn() -> bool, _: &dyn Fn(u64)) -> Result<(), String> {
            while !canceled() {
                std::thread::sleep(Duration::from_millis(5));
            }
            Err("stopped".into())
        }
    }
    let late = super::super::apple_native::read_catalog_within(&Silent, url, &w.state, Duration::from_millis(30));
    assert!(late.err().is_some_and(|m| m.reason().contains("didn't arrive within")));
}
