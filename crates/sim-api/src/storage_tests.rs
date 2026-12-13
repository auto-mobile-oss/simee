//! `storage`, `reclaim` and `storage_mark` through the real method table over a fake Android host:
//! what needs `create`, `delete` and the rest of the table stays here; the rest is
//! `simee-api-tooling`'s own tests.
#![cfg(unix)]

use std::fs;
use std::path::Path;

use serde_json::{Value, json};
use sim_api_tooling::storage::{self, SIZED_KINDS, UNSIZED_NOTE};
use sim_core::storage::Marks;

fn temp(tag: &str) -> sim_core::scratch::Scratch {
    let root = sim_core::scratch::Scratch::new(&format!("simee-storage-{tag}"));
    fs::create_dir_all(&root).expect("root");
    root
}

fn write(path: &Path, body: &str) {
    fs::create_dir_all(path.parent().expect("parent")).expect("dir");
    fs::write(path, body).expect("write");
}

fn session(tag: &str) -> (crate::methods::Session, sim_core::scratch::Scratch) {
    let root = temp(tag);
    let sdk = root.join("sdk");
    let image = sdk.join("system-images/android-36/google_apis/arm64-v8a");
    write(&image.join("system.img"), "s");
    write(&image.join("source.properties"), "AndroidVersion.ApiLevel=36\nSystemImage.TagId=google_apis\nPkg.Revision=3\n");
    let env = emu_avd::Env { sdk_root: Some(sdk), avd_home: root.join("avd") };
    let mut android = sim_android::Android::new(env);
    android.running_dir = Some(root.join("running"));
    let mut s = crate::methods::Session::with_android(android);
    s.fake_state_dir = Some(root.join("state"));
    // No host processes: a stock emulator running on the host (a CI runner's) would make every
    // stub read "in use can't be told" and be kept.
    s.fake_processes = Some(Some(Vec::new()));
    (s, root)
}

#[test]
fn storage_lists_a_fake_home_and_reclaim_removes_only_its_stubs() {
    let (mut s, root) = session("e2e");
    let home = root.join("avd");
    crate::methods::call(
        &mut s,
        "create",
        &json!({"platform": "android", "name": "keepme",
        "system_image": "system-images;android-36;google_apis;arm64-v8a"}),
    )
    .expect("create");
    write(&home.join("stub.avd/multiinstance.lock"), "");
    write(&home.join("gone.ini"), &format!("path={}\n", home.join("gone.avd").display()));

    let listed = crate::methods::call(&mut s, "storage", &json!({"platform": "android"})).expect("storage");
    let by = |id: &str| listed["items"].as_array().expect("items").iter().find(|i| i["id"] == id).cloned();
    let keepme = by("keepme").expect("the AVD");
    assert_eq!((keepme["kind"].as_str(), keepme["source"].as_str()), (Some("device"), Some("avd")));
    assert!(by("stub.avd").expect("stub")["broken"].is_string());
    assert!(by("gone.ini").expect("dangling")["broken"].is_string());
    assert_eq!(by("system-images;android-36;google_apis;arm64-v8a").expect("image")["kind"], "image");
    assert!(listed["totals"]["device"]["count"].as_u64() >= Some(3));

    // The test's tooling scan also reads the user's registered AVD homes (the real state dir), so
    // every reclaim here names the temp tree's paths: nothing else can be selected.
    let (stub, gone, keep) = (home.join("stub.avd"), home.join("gone.ini"), home.join("keepme.avd"));
    // `set: ""` as the CLI sends with every call (#409).
    let rule = json!({"platform": "android", "broken": true, "items": [stub, gone, keep], "set": ""});
    let plan = crate::methods::call(&mut s, "reclaim", &rule).expect("plan");
    assert_eq!(plan["dry_run"], true);
    let token = plan["plan_token"].as_str().expect("token").to_owned();
    let mut picked: Vec<&str> = plan["selected"].as_array().expect("selected").iter().filter_map(|i| i["id"].as_str()).collect();
    picked.sort_unstable();
    assert_eq!(picked, vec!["gone.ini", "stub.avd"], "{plan:#}");
    assert!(stub.exists(), "a dry run deletes nothing");

    let mut run = rule.clone();
    run["dry_run"] = json!(false);
    run["plan_token"] = json!(token);
    run["confirm"] = json!(true);
    let ran = crate::methods::call(&mut s, "reclaim", &run).expect("run");
    assert_eq!(ran["done"], 2, "{ran:#}");
    assert!(!stub.exists() && !gone.exists());
    assert!(keep.exists() && home.join("keepme.ini").exists());

    // Kept: a named run leaves it, and says why.
    let marked =
        crate::methods::call(&mut s, "storage_mark", &json!({"items": ["keepme"], "keep": true, "platform": "android"})).expect("mark");
    assert_eq!(marked["changed"], true);
    let r = crate::methods::call(&mut s, "reclaim", &json!({"platform": "android", "items": [keep], "dry_run": false, "confirm": true}))
        .expect("named run");
    assert_eq!(r["count"], 0, "{r:#}");
    assert!(r["kept"][0]["why"].as_str().expect("why").starts_with("kept"));
    assert!(keep.exists());
    fs::remove_dir_all(root).ok();
}

#[test]
fn a_stub_is_kept_while_an_emulator_nothing_accounts_for_runs() {
    let (mut s, root) = session("unaccounted");
    let home = root.join("avd");
    write(&home.join("stub.avd/multiinstance.lock"), "");
    let stub = home.join("stub.avd");
    // A stock emulator with no advertisement may be running the stub's directory.
    s.fake_processes = Some(Some(vec![(4242, "qemu-system-aarch64".into())]));
    let rule = json!({"platform": "android", "broken": true, "items": [stub]});
    let plan = crate::methods::call(&mut s, "reclaim", &rule).expect("plan");
    assert!(plan["selected"].as_array().expect("selected").is_empty(), "{plan:#}");
    let kept = plan["kept"].as_array().expect("kept").iter().find(|k| k["id"] == "stub.avd").expect("stub kept");
    assert!(kept["why"].as_str().expect("why").contains("an emulator nothing accounts for may be running"), "{plan:#}");
    // Processes that can't be listed keep it the same way.
    s.fake_processes = Some(None);
    let plan = crate::methods::call(&mut s, "reclaim", &rule).expect("plan");
    assert!(plan["selected"].as_array().expect("selected").is_empty(), "{plan:#}");
    assert!(stub.exists());
    fs::remove_dir_all(root).ok();
}

#[test]
fn marks_validate_and_persist() {
    let (mut s, root) = session("marks");
    crate::methods::call(
        &mut s,
        "create",
        &json!({"platform": "android", "name": "a", "system_image": "system-images;android-36;google_apis;arm64-v8a"}),
    )
    .expect("create");
    let mark = |s: &mut crate::methods::Session, mut p: Value| {
        p["platform"] = json!("android");
        crate::methods::call(s, "storage_mark", &p)
    };
    // An id nothing has is refused, not "changed".
    let e = mark(&mut s, json!({"items": ["a", "nope"], "keep": true})).expect_err("unknown id");
    assert!(e.contains("`nope`") && e.contains("nothing was marked"), "{e}");
    assert!(!root.join("state/storage/marks.json").exists());
    assert!(crate::methods::call(&mut s, "storage_mark", &json!({"items": ["a"]})).is_err());
    assert!(crate::methods::call(&mut s, "storage_mark", &json!({"keep": true})).is_err());
    assert!(crate::methods::call(&mut s, "storage_mark", &json!({"items": ["a"], "created_by": "Not A Tag"})).is_err());
    let r = mark(&mut s, json!({"items": ["a"], "created_by": "lane"})).expect("tag");
    assert_eq!(r["marks"]["a"], json!({"created_by": "lane"}));
    let again = mark(&mut s, json!({"items": ["a"], "created_by": "lane"})).expect("same");
    assert_eq!(again["changed"], false);
    // A mark on something gone can still be cleared.
    let mut stale = Marks::default();
    stale.set(&["gone".into()], Some(true), None);
    write(&root.join("state/storage/marks.json"), &{
        let mut m = Marks::parse(&fs::read_to_string(root.join("state/storage/marks.json")).expect("marks")).expect("parse");
        m.items.extend(stale.items);
        m.to_text()
    });
    let cleared = mark(&mut s, json!({"items": ["a", "gone"], "created_by": "", "keep": false})).expect("clear");
    assert_eq!((cleared["marks"]["a"].clone(), cleared["marks"]["gone"].clone()), (json!({}), json!({})));
    // A marks file that doesn't parse stops a reclaim rather than forgetting what is kept.
    write(&root.join("state/storage/marks.json"), "{broken");
    let e = crate::methods::call(&mut s, "reclaim", &json!({"platform": "android", "broken": true})).expect_err("unparsable marks");
    assert!(e.contains("nothing is reclaimed"), "{e}");
    fs::remove_dir_all(root).ok();
}

/// `create {created_by}` tags what it makes (#1495): a tag that isn't one creates nothing, an
/// AVD carries it in its config, `storage` reports it and `reclaim {created_by}` selects only it.
#[test]
fn create_tags_what_it_makes_and_reclaim_selects_only_that() {
    let (mut s, root) = session("create-tag");
    let home = root.join("avd");
    let image = "system-images;android-36;google_apis;arm64-v8a";
    let create = |s: &mut crate::methods::Session, name: &str, tag: Value| {
        crate::methods::call(s, "create", &json!({"platform": "android", "name": name, "system_image": image, "created_by": tag}))
    };
    for bad in [json!("Lane"), json!(""), json!(7), json!("a".repeat(33))] {
        let e = create(&mut s, "bad", bad.clone()).expect_err("not a tag");
        assert!(e.contains("isn't a tag"), "{bad}: {e}");
    }
    assert!(!home.join("bad.avd").exists() && !home.join("bad.ini").exists(), "a refused tag creates nothing");
    let made = create(&mut s, "scratch", json!("lane")).expect("tagged");
    assert_eq!(made["created_by"], "lane");
    let config = fs::read_to_string(home.join("scratch.avd/config.ini")).expect("config");
    assert!(config.lines().any(|l| l == "simee.created_by=lane"), "{config}");
    let mine = create(&mut s, "mine", Value::Null).expect("untagged");
    assert!(mine.get("created_by").is_none(), "{mine:#}");

    let listed = crate::methods::call(&mut s, "storage", &json!({"platform": "android", "sizes": false})).expect("storage");
    let by = |id: &str| listed["items"].as_array().expect("items").iter().find(|i| i["id"] == id).cloned().expect(id);
    assert_eq!((by("scratch")["created_by"].clone(), by("mine")["created_by"].clone()), (json!("lane"), Value::Null));
    // Only the temp tree's paths: the test's inventory also reads the user's registered homes.
    let paths = [home.join("scratch.avd"), home.join("mine.avd")];
    let plan =
        crate::methods::call(&mut s, "reclaim", &json!({"platform": "android", "created_by": "lane", "items": paths})).expect("plan");
    let picked: Vec<&str> = plan["selected"].as_array().expect("selected").iter().filter_map(|i| i["id"].as_str()).collect();
    assert_eq!(picked, vec!["scratch"], "{plan:#}");
    fs::remove_dir_all(root).ok();
}

/// `clone` and `import` take `created_by` as `create` does: a bad tag makes nothing, a good one is
/// the copy's `simee.created_by`, returned, and what `reclaim` selects. The template's own tag never
/// carries over: a person's copy of a lane's golden is theirs.
#[test]
fn clone_and_import_tag_what_they_make() {
    let (mut s, root) = session("clone-tag");
    let home = root.join("avd");
    let image = "system-images;android-36;google_apis;arm64-v8a";
    let props = root.join("sdk/system-images/android-36/google_apis/arm64-v8a/source.properties");
    fs::write(&props, fs::read_to_string(&props).expect("props") + "SystemImage.Abi=arm64-v8a\n").expect("props");
    let call = |s: &mut crate::methods::Session, method: &str, p: Value| crate::methods::call(s, method, &p);
    let golden = json!({"platform": "android", "name": "golden", "system_image": image, "created_by": "template"});
    call(&mut s, "create", golden).expect("golden");
    let state = s.android.backend().device("golden").expect("golden").state_dir().expect("state dir");
    fs::create_dir_all(&state).expect("state dir");
    fs::write(state.join("userdata.img"), [0u8; 16]).expect("user data");
    let bundle = root.join("golden.tar");
    call(&mut s, "export", json!({"device": "golden", "to": bundle})).expect("export");
    let tag_of = |name: &str| {
        let config = fs::read_to_string(home.join(format!("{name}.avd/config.ini"))).expect(name);
        config.lines().find_map(|l| l.strip_prefix("simee.created_by=").map(str::to_owned))
    };

    for bad in [json!("Lane"), json!(""), json!(7)] {
        let e = call(&mut s, "clone", json!({"device": "golden", "name": "bad", "created_by": bad})).expect_err("not a tag");
        assert!(e.contains("isn't a tag"), "clone {bad}: {e}");
        let e = call(&mut s, "import", json!({"from": bundle, "name": "bad", "created_by": bad})).expect_err("not a tag");
        assert!(e.contains("isn't a tag"), "import {bad}: {e}");
    }
    assert!(!home.join("bad.avd").exists() && !home.join("bad.ini").exists(), "a refused tag makes nothing");

    let cloned = call(&mut s, "clone", json!({"device": "golden", "name": "copy", "created_by": "lane"})).expect("clone");
    assert_eq!(cloned["created_by"], "lane", "{cloned:#}");
    assert_eq!(tag_of("copy").as_deref(), Some("lane"));
    assert_eq!(tag_of("golden").as_deref(), Some("template"), "the template keeps its own tag");
    let imported = call(&mut s, "import", json!({"from": bundle, "name": "moved", "created_by": "test"})).expect("import");
    assert_eq!(imported["device"]["created_by"], "test", "{imported:#}");
    assert_eq!(tag_of("moved").as_deref(), Some("test"));
    // Without a tag, the copy has none: not the template's either.
    let plain = call(&mut s, "clone", json!({"device": "golden", "name": "plain"})).expect("clone");
    assert!(plain.get("created_by").is_none() && tag_of("plain").is_none(), "{plain:#}");
    let unpacked = call(&mut s, "import", json!({"from": bundle, "name": "unpacked"})).expect("import");
    assert!(unpacked["device"].get("created_by").is_none() && tag_of("unpacked").is_none(), "{unpacked:#}");

    let paths = ["golden", "copy", "moved", "plain", "unpacked"].map(|n| home.join(format!("{n}.avd")));
    let plan =
        crate::methods::call(&mut s, "reclaim", &json!({"platform": "android", "created_by": "lane", "items": paths})).expect("plan");
    let picked: Vec<&str> = plan["selected"].as_array().expect("selected").iter().filter_map(|i| i["id"].as_str()).collect();
    assert_eq!(picked, vec!["copy"], "{plan:#}");
    fs::remove_dir_all(root).ok();
}

/// An iOS `create {created_by}` writes a `storage_mark` tag; marks written one after another, as
/// lanes creating devices at once do, keep each other's.
#[test]
fn a_created_tag_is_a_mark_that_keeps_the_others() {
    let (s, root) = session("tag-mark");
    storage::tag_created(&s, "0F0F0F0F-0000-4000-8000-000000001495", "test").expect("tag");
    storage::tag_created(&s, "0F0F0F0F-0000-4000-8000-000000001496", "lane").expect("tag");
    let marks = Marks::parse(&fs::read_to_string(root.join("state/storage/marks.json")).expect("marks")).expect("parse");
    let tags: Vec<(&str, Option<&str>)> = marks.items.iter().map(|(id, m)| (id.as_str(), m.created_by.as_deref())).collect();
    assert_eq!(tags, vec![("0F0F0F0F-0000-4000-8000-000000001495", Some("test")), ("0F0F0F0F-0000-4000-8000-000000001496", Some("lane"))]);
    assert_eq!(storage::created_by_param(&json!({"created_by": "lane"})), Ok(Some("lane")));
    assert_eq!(storage::created_by_param(&json!({})), Ok(None));
    assert!(storage::created_by_param(&json!({"created_by": "LANE"})).is_err());
    fs::remove_dir_all(root).ok();
}

/// A fake host with `avds` AVDs holding a few files each, the SDK's `platform-tools` and
/// `emulator` packages (which `storage` never lists), and an orphan `.avd` directory.
fn sized_session(tag: &str, avds: usize) -> (crate::methods::Session, sim_core::scratch::Scratch) {
    let (s, root) = session(tag);
    let home = root.join("avd");
    for i in 0..avds {
        let dir = home.join(format!("dev{i}.avd"));
        write(&dir.join("config.ini"), "image.sysdir.1=system-images/android-36/google_apis/arm64-v8a/\n");
        write(&dir.join("userdata-qemu.img"), &"u".repeat(5_000 + i * 3_001));
        write(&dir.join("snapshots/default_boot/ram.bin"), &"r".repeat(70_000 + i * 17));
        write(&home.join(format!("dev{i}.ini")), &format!("path={}\n", dir.display()));
    }
    write(&home.join("left.avd/data/big.img"), &"o".repeat(123_456));
    let sdk = root.join("sdk");
    write(&sdk.join("platform-tools/source.properties"), "Pkg.Revision=35.0.2\n");
    write(&sdk.join("platform-tools/adb"), &"a".repeat(40_000));
    write(&sdk.join("emulator/package.xml"), "<x/>");
    (s, root)
}

fn under(root: &Path, items: &Value) -> Vec<Value> {
    let root = root.display().to_string();
    items.as_array().expect("items").iter().filter(|i| i["path"].as_str().is_some_and(|p| p.starts_with(&root))).cloned().collect()
}

#[test]
fn private_bytes_follow_the_host_clone_support() {
    let (mut s, root) = sized_session("private", 3);
    let listed = crate::methods::call(&mut s, "storage", &json!({"platform": "android"})).expect("storage");
    for i in under(&root, &listed["items"]) {
        let path = Path::new(i["path"].as_str().expect("path"));
        if !matches!(i["kind"].as_str(), Some("device" | "snapshot")) {
            assert!(i.get("private_bytes").is_none(), "only devices and goldens are walked for it: {i:#}");
        } else if cfg!(target_os = "macos") {
            let private = i["private_bytes"].as_u64().expect("private bytes on macOS");
            assert!(private <= i["bytes"].as_u64().expect("bytes"), "{i:#}");
            assert_eq!(private, sim_api_tooling::tooling::private_allocated(path), "{i:#}");
        } else {
            assert!(i.get("private_bytes").is_none(), "no clone support off macOS: {i:#}");
            assert_eq!(sim_api_tooling::tooling::private_allocated(path), sim_api_tooling::tooling::allocated(path));
        }
    }
    assert!(listed["private_bytes"].as_u64() <= listed["bytes"].as_u64(), "{listed:#}");
    fs::remove_dir_all(root).ok();
}

#[test]
fn storage_sizes_are_each_paths_allocated_bytes_measured_in_parallel() {
    let (mut s, root) = sized_session("sized", 12);
    let listed = crate::methods::call(&mut s, "storage", &json!({"platform": "android"})).expect("storage");
    let items = under(&root, &listed["items"]);
    assert_eq!(items.len(), 12 + 1 + 1 + 12, "12 AVDs, the orphan, the image and each AVD's snapshot: {items:#?}");
    for i in &items {
        let path = Path::new(i["path"].as_str().expect("path"));
        assert_eq!(i["bytes"].as_u64(), Some(sim_api_tooling::tooling::allocated(path)), "{i:#}");
    }
    assert!(listed["bytes"].as_u64() > Some(12 * 70_000));
    // Largest first, as before.
    let bytes: Vec<u64> = listed["items"].as_array().expect("items").iter().map(|i| i["bytes"].as_u64().unwrap_or(0)).collect();
    assert!(bytes.windows(2).all(|w| w[0] >= w[1]), "{bytes:?}");
    fs::remove_dir_all(root).ok();
}

#[test]
fn storage_without_sizes_walks_nothing_and_says_so() {
    let (mut s, root) = sized_session("unsized", 3);
    let listed = crate::methods::call(&mut s, "storage", &json!({"platform": "android", "sizes": false})).expect("storage");
    let items = under(&root, &listed["items"]);
    assert_eq!(items.len(), 5 + 3, "3 AVDs, the orphan, the image and 3 snapshots: {items:#?}");
    assert!(items.iter().all(|i| i.get("bytes").is_none()), "{items:#?}");
    assert_eq!(listed["sizes"], false);
    assert!(listed.get("bytes").is_none() && listed.get("reclaimable_bytes").is_none(), "{listed:#}");
    assert!(listed["totals"]["device"].get("bytes").is_none() && listed["totals"]["device"]["count"].as_u64() >= Some(4));
    assert_eq!(listed["note"], UNSIZED_NOTE);
    // The same items, in the same kinds, as a sized listing.
    let sized = crate::methods::call(&mut s, "storage", &json!({"platform": "android"})).expect("storage");
    let ids = |v: &[Value]| {
        let mut ids: Vec<String> = v.iter().map(|i| format!("{}:{}", i["kind"], i["id"])).collect();
        ids.sort();
        ids
    };
    assert_eq!(ids(&items), ids(&under(&root, &sized["items"])));
    assert!(crate::methods::call(&mut s, "storage", &json!({"sizes": "no"})).is_err(), "sizes is a boolean");
    fs::remove_dir_all(root).ok();
}

#[test]
fn storage_measures_only_what_it_lists() {
    let (mut s, root) = sized_session("kinds", 2);
    let inv = sim_api_tooling::tooling::host_inventory(&mut s, None, sim_api_tooling::tooling::Sizes::Kinds(SIZED_KINDS), Some("android"))
        .expect("inventory");
    let item = |kind: &str| inv["items"].as_array().expect("items").iter().find(|i| i["kind"] == kind).cloned().expect(kind);
    assert!(item("platform_tools").get("bytes").is_none(), "storage doesn't list platform-tools, so it isn't walked");
    assert!(item("sdk_emulator").get("bytes").is_none());
    assert!(item("orphan_avd_dir")["bytes"].as_u64() > Some(123_456));
    assert!(inv["totals"]["platform_tools"].get("bytes").is_none() && inv["totals"]["avd"]["bytes"].as_u64() > Some(0));
    // `tooling_inventory` itself still measures everything by default.
    let all = sim_api_tooling::tooling::call(&mut s, "tooling_inventory", &json!({"platform": "android"})).expect("inventory");
    let pt = all["items"].as_array().expect("items").iter().find(|i| i["kind"] == "platform_tools").expect("platform-tools");
    assert!(pt["bytes"].as_u64() > Some(40_000), "{pt:#}");
    fs::remove_dir_all(root).ok();
}

#[test]
fn sized_kinds_are_the_kinds_storage_lists() {
    let kinds = sim_api_tooling::tooling::KINDS.iter().chain(sim_apple_tooling::apple_tooling::KINDS);
    let inv = json!({"items": kinds.map(|k| json!({"kind": k, "id": format!("x-{k}"), "path": "/nowhere"})).collect::<Vec<_>>()});
    let mut listed: Vec<String> =
        sim_core::storage::from_inventory(&inv, &sim_core::storage::Facts::default()).into_iter().map(|i| i.source).collect();
    listed.sort();
    let mut sized: Vec<&str> = SIZED_KINDS.to_vec();
    sized.sort_unstable();
    assert_eq!(listed, sized);
}

#[test]
fn storage_tells_its_caller_each_item_it_measured() {
    use std::sync::{Arc, Mutex};
    let (mut s, root) = sized_session("progress", 6);
    let seen: Arc<Mutex<Vec<crate::progress::Progress>>> = Arc::default();
    let theirs = seen.clone();
    let hooks = crate::progress::CallHooks {
        canceled: Box::new(|| false),
        progress: Box::new(move |p| theirs.lock().expect("lock").push(p.clone())),
    };
    crate::progress::with_call_hooks(hooks, || crate::methods::call(&mut s, "storage", &json!({"platform": "android"}))).expect("storage");
    let seen = seen.lock().expect("lock").clone();
    assert_eq!(seen.first().map(|p| p.message.as_str()), Some("listing devices, images, runtimes and caches"), "{seen:#?}");
    let steps: Vec<&crate::progress::Progress> = seen.iter().filter(|p| p.phase == "sizing").collect();
    let total = steps.first().and_then(|p| p.total).expect("sizing steps");
    assert!(total >= 8, "6 AVDs, the orphan and the image at least: {total}");
    assert_eq!(steps.iter().map(|p| p.done).collect::<Vec<_>>(), (1..=total).collect::<Vec<_>>());
    assert!(seen.iter().any(|p| p.message == "reading device links and marks"));
    fs::remove_dir_all(root).ok();
}

#[test]
fn a_canceled_storage_call_stops_measuring() {
    let (mut s, root) = sized_session("cancel", 2);
    let hooks = crate::progress::CallHooks { canceled: Box::new(|| true), progress: Box::new(|_| {}) };
    let r = crate::progress::with_call_hooks(hooks, || crate::methods::call(&mut s, "storage", &json!({"platform": "android"})));
    assert!(r.expect_err("canceled").contains("canceled"));
    fs::remove_dir_all(root).ok();
}
