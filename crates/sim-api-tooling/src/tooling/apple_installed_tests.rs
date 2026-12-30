//! `apple_installed`'s tests: folders laid out as CoreSimulator's and MobileAsset's stand in for installed
//! runtimes, `apple_change_tests`' fake host for simctl and xcodebuild. No runtime of this Mac is read.

use std::os::unix::fs::PermissionsExt as _;

use sim_apple_tooling::fake_s3::Store;
use sim_apple_tooling::runtime_fetch::{Entry, entry_manifest, hash_bytes, parse_entry};
use sim_core::scratch::Scratch;

use super::super::super::apple_installed::{fill_with, sweep};
use super::native_sources::stage_with_store;
use super::*;

const BUILD: &str = "24K122";
const CRYPTEX: &str = "Patchable Cryptex Disk Image";
const DISK: &str = "Disk Image";

/// Larger than one 4 MiB block of a copy.
fn image() -> Vec<u8> {
    (0..5_000_000u32).map(|i| (i % 251) as u8).collect()
}

fn restore_plist(build: &str) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\"><dict><key>DeviceMap</key><array><dict><key>BDID</key>\
         <integer>65535</integer></dict></array><key>ProductBuildVersion</key><string>{build}</string></dict></plist>"
    )
}

/// A MobileAsset's `AssetData` in `root`, with the disk images `names` and a `Restore.plist` of `build`.
fn asset(root: &Path, names: &[&str], build: &str) -> PathBuf {
    let data = root.join("0f1e.asset/AssetData");
    let restore = data.join("Restore");
    fs::create_dir_all(restore.join("Firmware")).expect("Restore");
    for name in names {
        fs::write(restore.join(name), image()).expect("image");
        fs::write(restore.join(format!("Firmware/{name}.trustcache")), b"t").expect("trustcache");
    }
    fs::write(restore.join("Restore.plist"), restore_plist(build)).expect("Restore.plist");
    data
}

/// Says where the image of the runtime added last is.
fn image_at(inv: &mut Value, kind: &str, path: &Path) {
    let r = inv["items"].as_array_mut().and_then(|i| i.last_mut()).expect("a runtime");
    r["image_kind"] = json!(kind);
    r["image_path"] = json!(path);
}

/// A host with tvOS 27.2 (24K122) installed from the image at `path`.
fn host(name: &str, kind: &str, path: &Path) -> World {
    let w = World::new(name);
    add_runtime(&mut w.inventory.borrow_mut(), BUILD);
    image_at(&mut w.inventory.borrow_mut(), kind, path);
    w
}

fn installed_opts(cache: &Path) -> StageOptions {
    let p = json!({"platform": "ios", "items": ["tvos:24K122"], "source": "installed", "cache": cache.display().to_string()});
    stage_options(&p).expect("options")
}

/// The entry in the cache directory `cache`, and its image's path.
fn entry(cache: &Path) -> (Entry, PathBuf) {
    let dir = cache.join("tvos-24K122");
    let e = parse_entry(&fs::read_to_string(dir.join("manifest.json")).expect("manifest"), "tvos", BUILD).expect("entry");
    let at = dir.join(&e.name);
    (e, at)
}

/// The names in the entry's folder; empty when there is none.
fn files(cache: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(cache.join("tvos-24K122"))
        .into_iter()
        .flatten()
        .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn no_clone(_: &fs::File, _: &Path) -> std::io::Result<()> {
    Err(std::io::ErrorKind::Unsupported.into())
}

fn item() -> Item {
    rt::parse_item("tvos:24K122").expect("item")
}

#[test]
fn a_runtime_xcodebuild_installed_itself_fills_the_cache_and_a_second_host_installs_it_from_there() {
    let root = Scratch::new("simee-installed-self");
    let cache = root.join("runtimes");
    let data = asset(&root, &["094-56758-089.dmg"], BUILD);
    let w = World::new("installed-self");
    w.download.set(Download::InstallsAndFails);
    let run = |id: &str, argv: &[String]| {
        let done = (w.runner)(id, argv);
        image_at(&mut w.inventory.borrow_mut(), CRYPTEX, &data);
        done
    };
    let mut v = w.view();
    v.run = &run;
    let mut o = stage_opts(&["tvos:24K122"], true);
    o.cache = Some(cache.display().to_string());
    let out = stage(&v, &o).expect("stage");
    let r = only(&out);
    assert_eq!((r["status"].as_str(), r["staged"].as_bool()), (Some("installed"), Some(false)), "{out}");
    let fill = &r["cache_fill"];
    assert_eq!((&fill["stored"], &fill["was_there"], &fill["from"]), (&json!(true), &json!(false), &json!("installed image")), "{r}");
    let (e, at) = entry(&cache);
    assert_eq!((e.bytes, e.sha256.as_str()), (image().len() as u64, hash_bytes(&image()).as_str()));
    assert_eq!(e.name, format!("tvos_27.2_24K122-{}.dmg", &e.sha256[..16]));
    assert_eq!(fs::read(at).expect("image"), image());

    let second = World::new("installed-self-b");
    let p = json!({"platform": "ios", "items": ["tvos:24K122"], "source": "cache", "cache": cache.display().to_string(), "confirm": true});
    let out = stage(&second.view(), &stage_options(&p).expect("options")).expect("stage");
    let r = only(&out);
    assert_eq!((r["status"].as_str(), r["source"].as_str()), (Some("staged"), Some("cache")), "{out}");
    assert_eq!(r["runtime_version"], "27.2", "read from the entry's name, so an apply asks only about 27.2's devices");
    let applied = apply(&second.view(), &apply_opts(json!({"confirm": true}))).expect("apply");
    assert_eq!((&only(&applied)["status"], &only(&applied)["to"]), (&json!("applied"), &json!(BUILD)), "{applied}");
}

#[test]
fn source_installed_stores_both_kinds_without_a_download_or_a_stage() {
    let root = Scratch::new("simee-installed-kinds");
    let data = asset(&root, &["iOSSimulatorRuntime_Cryptex.dmg", ".hidden.dmg"], BUILD);
    let in_asset = data.join("Restore/iOSSimulatorRuntime_Cryptex.dmg");
    let added = root.join("Images/0DBE4B09-5F63-4EFB-84F9-3E4905463FBF.dmg");
    fs::create_dir_all(added.parent().expect("Images")).expect("Images");
    fs::write(&added, image()).expect("image");
    // Mode 0444, as some of an asset's files have.
    fs::set_permissions(&in_asset, fs::Permissions::from_mode(0o444)).expect("mode");
    let both = json!(["simctl runtime list", "Restore.plist"]);
    let cases = [
        (CRYPTEX, &data, &in_asset, both.clone()),
        (CRYPTEX, &in_asset, &in_asset, both),
        (DISK, &added, &added, json!(["simctl runtime list"])),
    ];
    for (n, (kind, path, original, checked)) in cases.into_iter().enumerate() {
        let cache = root.join(format!("cache-{n}"));
        let w = host("installed-kinds", kind, path);
        let before = fs::metadata(original).expect("image");
        let out = stage(&w.view(), &installed_opts(&cache)).expect("stage");
        let r = only(&out);
        assert_eq!(
            (r["status"].as_str(), r["source"].as_str(), out["done"].as_u64()),
            (Some("stored"), Some("installed"), Some(1)),
            "{out}"
        );
        assert_eq!((&r["cache_fill"]["from"], &r["cache_fill"]["build_checked"]), (&json!("installed image"), &checked), "{r}");
        assert!(w.commands().is_empty(), "nothing was run: {:?}", w.commands());
        assert!(!w.state.join("apple-staged/tvos-24K122").exists());
        let (_, at) = entry(&cache);
        assert_eq!(fs::read(&at).expect("image"), image());
        assert_eq!(files(&cache).len(), 2, "{:?}", files(&cache));
        let mode = |p: &Path| fs::metadata(p).expect("file").permissions().mode();
        assert_eq!(mode(&at), mode(&cache.join("tvos-24K122/manifest.json")), "the other hosts can read it as any entry");
        // The installed one is as it was.
        let after = fs::metadata(original).expect("image");
        assert_eq!((after.modified().ok(), after.permissions(), after.len()), (before.modified().ok(), before.permissions(), before.len()));
    }
}

#[test]
fn what_is_not_the_builds_one_ready_readable_image_is_refused_and_nothing_is_stored() {
    let root = Scratch::new("simee-installed-refused");
    let cache = root.join("runtimes");
    let of = |name: &str, names: &[&str], build: &str| {
        let dir = root.join(name);
        fs::create_dir_all(&dir).expect("dir");
        asset(&dir, names, build)
    };
    let good = of("good", &["a.dmg"], BUILD);
    let garbled = of("garbled", &["a.dmg"], BUILD);
    fs::write(garbled.join("Restore/Restore.plist"), b"no plist").expect("plist");
    let empty = of("empty", &["a.dmg"], BUILD);
    fs::write(empty.join("Restore/a.dmg"), b"").expect("empty");
    let cases: [(&str, PathBuf, &str); 9] = [
        (CRYPTEX, of("other", &["a.dmg"], "24K150"), "of build 24K150, not 24K122"),
        (CRYPTEX, of("two", &["a.dmg", "b.dmg"], BUILD), "2 .dmg files"),
        (CRYPTEX, of("none", &[], BUILD), "no .dmg"),
        (CRYPTEX, garbled, "can't be checked"),
        (CRYPTEX, empty, "empty"),
        (CRYPTEX, root.join("gone/AssetData"), "can't be read"),
        (DISK, root.join("gone.dmg"), "can't be read"),
        (DISK, good.join("Restore/Restore.plist"), "isn't a .dmg"),
        ("Bundled with Xcode", good.clone(), "Bundled with Xcode"),
    ];
    let refused = |w: &World, says: &str| {
        let out = stage(&w.view(), &installed_opts(&cache)).expect("stage");
        let r = only(&out);
        assert_eq!(
            (r["status"].as_str(), &r["cache_fill"]["stored"], out["done"].as_u64()),
            (Some("failed"), &json!(false), Some(0)),
            "{out}"
        );
        assert!(r["reason"].as_str().is_some_and(|s| s.contains(says)), "{says}: {r}");
        assert!(r["cache_fill"].get("from").is_none() && !cache.exists(), "{r}");
    };
    for (kind, path, says) in cases {
        refused(&host("installed-refused", kind, &path), says);
    }
    let w = host("installed-refused-state", CRYPTEX, &good);
    w.inventory.borrow_mut()["items"].as_array_mut().and_then(|i| i.last_mut()).expect("runtime")["state"] = json!("Unusable");
    refused(&w, "Unusable");
    // The same after an xcodebuild that installed it: the runtime is installed, the cache gets nothing.
    let two = root.join("two/0f1e.asset/AssetData");
    let w = host("installed-refused-self", CRYPTEX, &two);
    let inv = w.inventory.borrow().clone();
    let r = inv["items"].as_array().and_then(|i| i.last()).expect("runtime");
    let fill = super::super::super::apple_installed::fill(&w.view(), &Cache::Dir(cache.clone()), &item(), r, false);
    assert!(fill["stored"] == false && fill["reason"].as_str().is_some_and(|s| s.contains("2 .dmg files")) && !cache.exists(), "{fill}");
    // Not installed: said, and not downloaded.
    let w = World::new("installed-refused-none");
    let out = stage(&w.view(), &installed_opts(&cache)).expect("stage");
    assert!(only(&out)["reason"].as_str().is_some_and(|s| s.contains("isn't installed")), "{out}");
    assert!(w.commands().is_empty() && !cache.exists());
}

#[test]
fn an_intact_entry_is_left_alone_and_a_damaged_one_gets_a_new_image() {
    let root = Scratch::new("simee-installed-there");
    let cache = root.join("runtimes");
    let data = asset(&root, &["a.dmg"], BUILD);
    let w = host("installed-there", CRYPTEX, &data);
    // From Apple's catalog, say: other bytes than the installed image.
    let theirs = b"an image another host stored".to_vec();
    let e = Entry { name: "theirs.dmg".into(), bytes: theirs.len() as u64, sha256: hash_bytes(&theirs) };
    let dir = cache.join("tvos-24K122");
    fs::create_dir_all(&dir).expect("dir");
    fs::write(dir.join("theirs.dmg"), &theirs).expect("image");
    let manifest = entry_manifest("tvos", BUILD, &e);
    fs::write(dir.join("manifest.json"), &manifest).expect("manifest");
    let out = stage(&w.view(), &installed_opts(&cache)).expect("stage");
    let r = only(&out);
    assert_eq!((r["status"].as_str(), &r["cache_fill"]["was_there"]), (Some("stored"), &json!(true)), "{out}");
    assert!(r["cache_fill"].get("from").is_none(), "it isn't from here: {r}");
    assert_eq!((fs::read_to_string(dir.join("manifest.json")).expect("manifest"), files(&cache).len()), (manifest, 2));

    let mut bad = theirs.clone();
    bad[3] ^= 0xff;
    fs::write(dir.join("theirs.dmg"), &bad).expect("damage");
    let out = stage(&w.view(), &installed_opts(&cache)).expect("stage");
    let fill = &only(&out)["cache_fill"];
    assert_eq!((&fill["was_there"], &fill["from"]), (&json!(false), &json!("installed image")), "{out}");
    assert!(fill["note"].as_str().is_some_and(|n| n.contains("theirs.dmg can be removed")), "{fill}");
    assert_eq!(fs::read(entry(&cache).1).expect("image"), image());
    // A second time it is there, from the first.
    let out = stage(&w.view(), &installed_opts(&cache)).expect("stage");
    assert_eq!(only(&out)["cache_fill"]["was_there"], true, "{out}");
}

#[test]
fn without_a_clone_the_space_is_checked_and_the_image_is_copied() {
    let root = Scratch::new("simee-installed-copy");
    let cache = root.join("runtimes");
    let w = host("installed-copy", CRYPTEX, &asset(&root, &["a.dmg"], BUILD));
    let inv = w.inventory.borrow().clone();
    let r = inv["items"].as_array().and_then(|i| i.last()).expect("runtime");
    let store = || fill_with(&w.view(), &Cache::Dir(cache.clone()), &item(), r, false, no_clone);
    w.free.set(Some(1_000_000));
    let full = store();
    assert!(full["stored"] == false && full["reason"].as_str().is_some_and(|s| s.contains("not enough disk space")), "{full}");
    assert!(!cache.join("tvos-24K122").exists(), "no part of an entry stays");
    w.free.set(None);
    let done = store();
    assert_eq!((&done["stored"], &done["from"]), (&json!(true), &json!("installed image")), "{done}");
    let (e, at) = entry(&cache);
    assert_eq!((fs::read(at).expect("image"), e.sha256), (image(), hash_bytes(&image())));
}

#[test]
fn a_canceled_store_leaves_no_part_of_an_entry() {
    let root = Scratch::new("simee-installed-cancel");
    let cache = root.join("runtimes");
    let w = host("installed-cancel", CRYPTEX, &asset(&root, &["a.dmg"], BUILD));
    let clones = super::super::super::apple_installed::fill;
    let copies: fn(&AppleChangeView, &Cache, &Item, &Value, bool) -> Value = |v, c, i, r, f| fill_with(v, c, i, r, f, no_clone);
    for fill in [clones, copies] {
        // Once some of the image was read.
        let some = Rc::new(Cell::new(false));
        let seen = Rc::clone(&some);
        let hooks = crate::progress::CallHooks {
            canceled: Box::new(move || seen.get()),
            progress: Box::new(move |p| {
                if p.phase == "storing" && p.message.contains("into the cache") {
                    some.set(true);
                }
            }),
        };
        let inv = w.inventory.borrow().clone();
        let r = inv["items"].as_array().and_then(|i| i.last()).expect("runtime");
        let out = crate::progress::with_call_hooks(hooks, || fill(&w.view(), &Cache::Dir(cache.clone()), &item(), r, false));
        assert_eq!((&out["stored"], &out["reason"]), (&json!(false), &json!("canceled")), "{out}");
        assert!(!cache.join("tvos-24K122").exists(), "{:?}", files(&cache));
    }
    let hooks = crate::progress::CallHooks { canceled: Box::new(|| true), progress: Box::new(|_| {}) };
    let out = crate::progress::with_call_hooks(hooks, || stage(&w.view(), &installed_opts(&cache)).expect("stage"));
    assert_eq!(only(&out)["status"], "canceled", "{out}");
}

#[test]
fn a_bucket_takes_an_installed_image_and_keeps_another_one() {
    let root = Scratch::new("simee-installed-bucket");
    let w = host("installed-bucket", CRYPTEX, &asset(&root, &["a.dmg"], BUILD));
    let store = Store::start();
    let ask =
        |w: &World, store: &Store| only(&stage_with_store(w, store, true, json!({"source": "installed", "cache_write": true}))).clone();
    let r = ask(&w, &store);
    let fill = &r["cache_fill"];
    assert_eq!(
        (r["status"].as_str(), &fill["was_there"], &fill["from"]),
        (Some("stored"), &json!(false), &json!("installed image")),
        "{r}"
    );
    let object = fill["object"].as_str().and_then(|o| o.strip_prefix("s3:/")).expect("object").to_owned();
    assert_eq!((store.object(&object), store.unfinished()), (Some(image()), 0));
    assert!(object.ends_with(&format!("/tvos_27.2_24K122-{}.dmg", &hash_bytes(&image())[..16])), "the digest is in it once: {object}");
    let left: Vec<_> = fs::read_dir(w.state.join(rt::DIR)).expect("stages").map(|e| e.expect("entry").file_name()).collect();
    assert_eq!(left, [LOCKS], "the upload's folder is gone");
    let r = ask(&w, &store);
    assert!(r["cache_fill"]["was_there"] == true && r["cache_fill"].get("from").is_none(), "{r}");

    // Another image for the build stays, and is named.
    let (other, manifest) = (Store::start(), "/farm/rt/tvos-24K122/manifest.json");
    let e = Entry { name: "theirs.dmg".into(), bytes: 3, sha256: hash_bytes(b"abc") };
    other.set(manifest, entry_manifest("tvos", BUILD, &e).into_bytes());
    let r = ask(&w, &other);
    assert_eq!((r["status"].as_str(), &r["cache_fill"]["stored"]), (Some("failed"), &json!(false)), "{r}");
    assert!(r["reason"].as_str().is_some_and(|s| s.contains("already has another image")), "{r}");
    assert_eq!(other.objects().len(), 1);
}

#[test]
fn source_installed_needs_items_and_a_cache_it_may_write() {
    let refused = |p: Value| stage_options(&p).expect_err("refused");
    for items in [Value::Null, json!([])] {
        let e = refused(json!({"platform": "ios", "source": "installed", "cache": "/srv/rt", "items": items}));
        assert!(e.contains("named in `items`"), "{e}");
    }
    let e = refused(json!({"platform": "ios", "source": "installed", "items": ["tvos:24K122"], "cache_write": false}));
    assert!(e.contains("`cache_write: false`"), "{e}");
    let w = World::new("installed-where");
    for (cache, says) in [
        (None, "SIMEE_RUNTIME_CACHE"),
        (Some("s3://farm/rt"), "only with `cache_write: true`: s3://farm/rt"),
        (Some("https://m.example/rt?t=s3cret"), "https://m.example/rt is a read-only mirror"),
    ] {
        let p = json!({"platform": "ios", "source": "installed", "items": ["tvos:24K122"], "cache": cache});
        let e = stage(&w.view(), &stage_options(&p).expect("options")).expect_err("no cache to write");
        assert!(e.contains(says) && !e.contains("s3cret"), "{e}");
    }
    assert!(w.commands().is_empty());
}

#[test]
fn the_inventory_says_where_each_image_is() {
    let inv = fixture();
    let of = |build: &str| {
        let item = Item { os: AppleOs::WatchOs, build: build.to_owned() };
        let r = rt::installed(&inv, &item).expect("installed").clone();
        (r["image_kind"].clone(), r["image_path"].as_str().expect("a path").to_owned())
    };
    let (kind, path) = of("23T570");
    assert!(kind == CRYPTEX && path.ends_with("/AssetData/Restore/094-56758-089.dmg"), "{path}");
    assert!(of("24S118").1.ends_with("/AssetData"));
}

/// Stores the runtime of `w` in `cache` with `clone`, running `meanwhile` once some of the image was read.
fn store_while(w: &World, cache: &Path, clone: crate::storage_dedupe::CloneFn, meanwhile: impl Fn() + 'static) -> Value {
    let once = Cell::new(false);
    let hooks = crate::progress::CallHooks {
        canceled: Box::new(|| false),
        progress: Box::new(move |p| {
            if p.phase == "storing" && p.message.contains("into the cache") && !once.replace(true) {
                meanwhile();
            }
        }),
    };
    let inv = w.inventory.borrow().clone();
    let r = inv["items"].as_array().and_then(|i| i.last()).expect("runtime");
    crate::progress::with_call_hooks(hooks, || fill_with(&w.view(), &Cache::Dir(cache.to_owned()), &item(), r, false, clone))
}

fn refused_as(out: &Value, says: &str) {
    assert!(out["stored"] == false && out["reason"].as_str().is_some_and(|s| s.contains(says)), "{says}: {out}");
}

/// The unfinished image in the entry's folder.
fn part_in(dir: &Path) -> PathBuf {
    let mut all = fs::read_dir(dir).expect("dir").map(|e| e.expect("entry").path());
    all.find(|p| p.extension().is_some_and(|e| e == "part")).expect("a part")
}

fn copied(from: &fs::File, to: &Path) -> std::io::Result<()> {
    std::io::copy(&mut &*from, &mut fs::File::create_new(to)?).map(|_| ())
}

#[test]
fn a_file_put_in_the_parts_place_is_neither_followed_nor_stored() {
    let root = Scratch::new("simee-installed-swap");
    let cache = root.join("runtimes");
    let w = host("installed-swap", CRYPTEX, &asset(&root, &["a.dmg"], BUILD));
    let victim = root.join("victim");
    fs::write(&victim, image()).expect("victim");
    fs::set_permissions(&victim, fs::Permissions::from_mode(0o600)).expect("mode");
    // Between the clone and its opening: `<root>/runtimes/tvos-24K122/<part>`.
    let links: [crate::storage_dedupe::CloneFn; 2] = [
        |_, to| std::os::unix::fs::symlink(to.ancestors().nth(3).expect("root").join("victim"), to),
        |_, to| fs::hard_link(to.ancestors().nth(3).expect("root").join("victim"), to),
    ];
    for clone in links {
        assert_eq!(store_while(&w, &cache, clone, || {})["stored"], false);
    }
    // While it is hashed or copied.
    for clone in [copied, no_clone] {
        let (dir, target) = (cache.join("tvos-24K122"), victim.clone());
        let out = store_while(&w, &cache, clone, move || {
            let part = part_in(&dir);
            fs::remove_file(&part).expect("removed");
            std::os::unix::fs::symlink(&target, &part).expect("symlink");
        });
        refused_as(&out, "something else replaced");
    }
    assert_eq!(fs::metadata(&victim).expect("victim").permissions().mode() & 0o777, 0o600);
    assert_eq!(fs::read(&victim).expect("victim"), image());
    assert!(!cache.join("tvos-24K122").exists(), "{:?}", files(&cache));
}

#[test]
fn an_installed_image_that_changes_meanwhile_is_not_stored() {
    let root = Scratch::new("simee-installed-changes");
    let cache = root.join("runtimes");
    let data = asset(&root, &["a.dmg"], BUILD);
    let at = data.join("Restore/a.dmg");
    let w = host("installed-changes", CRYPTEX, &data);
    for clone in [copied, no_clone] {
        // Written to, then replaced: the same length both times.
        let path = at.clone();
        refused_as(&store_while(&w, &cache, clone, move || fs::write(&path, vec![7u8; image().len()]).expect("write")), "changed while");
        let path = at.clone();
        let replace = move || {
            let new = path.with_extension("new");
            fs::write(&new, image()).expect("write");
            fs::rename(&new, &path).expect("rename");
        };
        refused_as(&store_while(&w, &cache, clone, replace), "changed while");
        assert!(!cache.join("tvos-24K122").exists(), "{:?}", files(&cache));
    }
}

#[test]
fn an_image_whose_manifest_cannot_be_written_stays_for_the_host_that_names_it() {
    let root = Scratch::new("simee-installed-shared-name");
    let cache = root.join("runtimes");
    let w = host("installed-shared-name", CRYPTEX, &asset(&root, &["a.dmg"], BUILD));
    let manifest = cache.join("tvos-24K122/manifest.json");
    let blocks = manifest.clone();
    let out = store_while(&w, &cache, no_clone, move || fs::create_dir(&blocks).expect("in the way"));
    refused_as(&out, "the image stays as");
    let names = files(&cache);
    assert!(names.len() == 2 && names.iter().any(|n| n.ends_with(".dmg")), "the image, and what was in the way: {names:?}");
    fs::remove_dir(&manifest).expect("cleared");
    assert_eq!(store_while(&w, &cache, no_clone, || {})["stored"], true);
    assert_eq!(files(&cache).len(), 2);
}

#[test]
fn only_old_unfinished_files_are_swept() {
    let root = Scratch::new("simee-installed-sweep");
    let left = ["image.71-0123456789abcdef-0.part", "a.dmg.71-0123456789abcdef-12.part", "manifest.json.71-0123456789abcdef-1.tmp"];
    let kept = ["a.dmg", "manifest.json", "mine.part", "image.x-0123456789abcdef-0.part", "image.71-0123-0.part"];
    for name in left.iter().chain(&kept) {
        fs::write(root.join(name), b"x").expect("file");
        // A clone has the installed image's write time: that isn't its age.
        let f = fs::File::options().write(true).open(root.join(name)).expect("open");
        f.set_modified(std::time::UNIX_EPOCH).expect("time");
    }
    let names = || {
        let mut n: Vec<_> =
            fs::read_dir(&*root).expect("dir").map(|e| e.expect("entry").file_name().into_string().expect("name")).collect();
        n.sort();
        n
    };
    sweep(&root, 3600);
    assert_eq!(names().len(), left.len() + kept.len(), "another host may be writing them");
    sweep(&root, 0);
    let mut expected = kept.map(str::to_owned).to_vec();
    expected.sort();
    assert_eq!(names(), expected);
}

#[test]
fn a_stage_that_may_store_is_told_from_one_that_will_not() {
    let ios = |more: Value| {
        let mut p = json!({"platform": "ios"});
        p.as_object_mut().expect("object").extend(more.as_object().expect("object").clone());
        p
    };
    for (p, default, stores) in [
        (ios(json!({"cache": "/srv/rt"})), None, true),
        (ios(json!({"cache": "/srv/rt", "source": "xcodebuild"})), None, true),
        (ios(json!({})), Some("/srv/rt"), true),
        (ios(json!({"source": "installed"})), None, true),
        (ios(json!({"cache": "s3://farm/rt", "cache_write": true})), None, true),
        (ios(json!({"cache": "s3://farm/rt"})), Some("/srv/rt"), false),
        (ios(json!({"cache": "/srv/rt", "cache_write": false})), None, false),
        (ios(json!({"cache": "/srv/rt", "source": "cache"})), None, false),
        (ios(json!({})), None, false),
        (json!({"items": ["platform-tools"]}), Some("/srv/rt"), false),
    ] {
        assert_eq!(may_store(&p, default), stores, "{p} {default:?}");
    }
}
