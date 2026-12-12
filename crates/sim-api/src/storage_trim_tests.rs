//! A trim over fake device directories (#2751): no device is touched.
#![cfg(unix)]

use std::cell::Cell;
use std::fs;
use std::path::Path;

use sim_core::platform::Platform;
use sim_core::storage::{Item, Kind};

use super::*;

const UDID: &str = "0D2C1111-2222-3333-4444-555566667777";

/// Facts with a fixed ledger and a running flag a test can flip.
struct Fake {
    ledger: Option<&'static str>,
    running: Cell<bool>,
}

impl Facts for Fake {
    fn ledger(&self, _udid: &str) -> Result<Option<String>, String> {
        Ok(self.ledger.map(str::to_owned))
    }
    fn running(&self, _udid: &str) -> Result<bool, String> {
        Ok(self.running.get())
    }
}

fn slim() -> Fake {
    Fake { ledger: Some("applied slim\n"), running: Cell::new(false) }
}

fn write(path: &Path, bytes: usize) {
    fs::create_dir_all(path.parent().expect("parent")).expect("dir");
    fs::write(path, vec![7u8; bytes]).expect("write");
}

/// A shut-down device (`state` 1) with every piece, and data that isn't one.
fn device(tag: &str, state: u64) -> (sim_core::scratch::Scratch, Item) {
    let root = sim_core::scratch::Scratch::new(&format!("simee-trim-{tag}"));
    let dir = root.join(UDID);
    fs::create_dir_all(&dir).expect("dir");
    fs::write(
        dir.join("device.plist"),
        format!("<?xml version=\"1.0\"?>\n<plist version=\"1.0\">\n<dict>\n\t<key>state</key>\n\t<integer>{state}</integer>\n</dict>\n</plist>\n"),
    )
    .expect("plist");
    let data = dir.join("data");
    write(&data.join("var/db/diagnostics/Persist/0001.tracev3"), 64 * 1024);
    write(&data.join("var/db/diagnostics/logd.0.log"), 4096);
    write(&data.join("var/db/uuidtext/AB/CDEF"), 8192);
    write(&data.join("Library/Caches/com.apple.Safari/Cache.db"), 32 * 1024);
    write(&data.join("Library/Application Support/PRBPosterExtensionDataStore/61/Extensions/x/snapshot.png"), 16 * 1024);
    write(&data.join("private/var/MobileAsset/AssetsV2/com_apple_MobileAsset_UAF_Siri_Understanding/asset.bin"), 16 * 1024);
    write(&data.join("Containers/Data/Application/AAAA/Documents/user.txt"), 100);
    let item = Item {
        platform: Some(Platform::Ios),
        kind: Some(Kind::Device),
        source: "sim_device".into(),
        id: UDID.into(),
        name: "q51".into(),
        path: Some(dir.display().to_string()),
        in_use: Some(false),
        ..Item::default()
    };
    (root, item)
}

fn data(item: &Item) -> std::path::PathBuf {
    Path::new(item.path.as_deref().expect("path")).join("data")
}

#[test]
fn a_slim_device_plans_logs_caches_and_wallpapers_and_any_other_only_logs_and_caches() {
    let (_root, item) = device("plan", 1);
    let p = plan(&item, &slim(), true).expect("plan");
    assert!(p.slim);
    assert_eq!(p.names(), ["diagnostics", "caches", "poster_store"]);
    assert!(p.found.iter().all(|f| f.bytes > 0), "{p:?}");
    assert_eq!(p.to_json()["profile"], "slim");
    let default = Fake { ledger: None, running: Cell::new(false) };
    let p = plan(&item, &default, true).expect("plan");
    assert_eq!(p.names(), ["diagnostics", "caches"], "PosterBoard renders them again");
    assert_eq!(p.to_json()["profile"], serde_json::Value::Null);
    assert_eq!(p.token_lines(UDID), [format!("trim\t{UDID}\tdiagnostics"), format!("trim\t{UDID}\tcaches")]);
}

#[test]
fn a_run_removes_the_pieces_entries_and_nothing_else() {
    let (_root, item) = device("run", 1);
    let names = plan(&item, &slim(), true).expect("plan").names();
    let freed = run(&item, &names, &slim()).expect("run");
    assert!(freed >= (64 + 4 + 32 + 16) * 1024, "{freed}");
    let d = data(&item);
    for kept_dir in ["var/db/diagnostics", "Library/Caches", "Library/Application Support/PRBPosterExtensionDataStore"] {
        assert!(d.join(kept_dir).is_dir(), "the directory itself stays: {kept_dir}");
        assert_eq!(fs::read_dir(d.join(kept_dir)).expect("read").count(), 0, "{kept_dir} emptied");
    }
    for stays in [
        "var/db/uuidtext/AB/CDEF",
        "Containers/Data/Application/AAAA/Documents/user.txt",
        "private/var/MobileAsset/AssetsV2/com_apple_MobileAsset_UAF_Siri_Understanding/asset.bin",
    ] {
        assert!(d.join(stays).is_file(), "never trimmed: {stays}");
    }
    assert!(plan(&item, &slim(), true).expect("plan").found.is_empty(), "nothing left to trim");
}

#[test]
fn a_device_that_isnt_shut_down_or_has_a_launchd_sim_is_never_trimmed() {
    for state in [2, 3, 4] {
        let (_root, item) = device(&format!("state{state}"), state);
        let err = run(&item, &["caches".to_owned()], &slim()).expect_err("not shut down");
        assert!(err.contains("isn't shut down"), "{err}");
        assert!(data(&item).join("Library/Caches/com.apple.Safari/Cache.db").is_file());
    }
    let (_root, item) = device("running", 1);
    let facts = slim();
    facts.running.set(true);
    let err = run(&item, &["caches".to_owned()], &facts).expect_err("running");
    assert!(err.contains("launchd_sim"), "{err}");
    assert!(data(&item).join("Library/Caches/com.apple.Safari/Cache.db").is_file());
}

#[test]
fn a_run_removes_only_what_the_plan_named_and_the_device_still_allows() {
    let (_root, item) = device("allowed", 1);
    // Planned while slim; the profile was undone before the run: the wallpapers stay.
    let default = Fake { ledger: None, running: Cell::new(false) };
    run(&item, &["diagnostics".to_owned(), "poster_store".to_owned()], &default).expect("run");
    let d = data(&item);
    assert_eq!(fs::read_dir(d.join("var/db/diagnostics")).expect("read").count(), 0);
    assert!(d.join("Library/Application Support/PRBPosterExtensionDataStore/61/Extensions/x/snapshot.png").is_file());
    assert!(d.join("Library/Caches/com.apple.Safari/Cache.db").is_file(), "not in the plan");
}

#[test]
fn a_symlinked_piece_or_entry_is_never_followed() {
    let (root, item) = device("symlink", 1);
    let outside = root.join("outside");
    write(&outside.join("precious.txt"), 10);
    let d = data(&item);
    // A piece directory that is a symlink out of the device is skipped whole.
    fs::remove_dir_all(d.join("Library/Caches")).expect("rm");
    std::os::unix::fs::symlink(&outside, d.join("Library/Caches")).expect("symlink");
    // An entry that is a symlink is removed as itself.
    std::os::unix::fs::symlink(&outside, d.join("var/db/diagnostics/link")).expect("symlink");
    let p = plan(&item, &slim(), true).expect("plan");
    assert!(!p.names().contains(&"caches".to_owned()), "{p:?}");
    run(&item, &p.names(), &slim()).expect("run");
    assert!(outside.join("precious.txt").is_file(), "nothing outside the device goes");
    assert!(fs::symlink_metadata(d.join("var/db/diagnostics/link")).is_err(), "the link itself went");
}

/// Plan and run both refuse the device after `relink` pointed part of it at `outside`.
fn assert_refused(tag: &str, relink: impl Fn(&Path, &Path)) {
    let (root, item) = device(tag, 1);
    let outside = root.join("outside");
    write(&outside.join("Library/Caches/precious.txt"), 10);
    write(&outside.join("var/db/diagnostics/precious.txt"), 10);
    let dir = Path::new(item.path.as_deref().expect("path")).to_path_buf();
    relink(&dir, &outside);
    let e = plan(&item, &slim(), true).expect_err("plan refuses");
    assert!(e.contains("symlink"), "{e}");
    let e = run(&item, &["caches".to_owned(), "diagnostics".to_owned()], &slim()).expect_err("run refuses");
    assert!(e.contains("symlink"), "{e}");
    assert!(outside.join("Library/Caches/precious.txt").is_file());
    assert!(outside.join("var/db/diagnostics/precious.txt").is_file());
}

#[test]
fn a_symlinked_data_directory_refuses_the_device() {
    assert_refused("sl-data", |dir, outside| {
        fs::remove_dir_all(dir.join("data")).expect("rm");
        std::os::unix::fs::symlink(outside, dir.join("data")).expect("symlink");
    });
}

#[test]
fn a_symlinked_device_directory_refuses_the_device() {
    let (root, item) = device("sl-dev", 1);
    let real = root.join("real");
    fs::rename(root.join(UDID), &real).expect("mv");
    std::os::unix::fs::symlink(&real, root.join(UDID)).expect("symlink");
    assert!(plan(&item, &slim(), true).expect_err("plan").contains("symlink"));
    assert!(run(&item, &["caches".to_owned()], &slim()).expect_err("run").contains("symlink"));
    assert!(real.join("data/Library/Caches/com.apple.Safari/Cache.db").is_file());
}

#[test]
fn a_symlinked_parent_of_a_piece_refuses_the_device() {
    assert_refused("sl-parent", |dir, outside| {
        fs::remove_dir_all(dir.join("data/Library")).expect("rm");
        std::os::unix::fs::symlink(outside.join("Library"), dir.join("data/Library")).expect("symlink");
    });
    assert_refused("sl-parent2", |dir, outside| {
        fs::remove_dir_all(dir.join("data/var/db")).expect("rm");
        std::os::unix::fs::symlink(outside.join("var/db"), dir.join("data/var/db")).expect("symlink");
    });
}

#[test]
fn an_item_whose_path_isnt_its_device_directory_is_refused() {
    let (_root, mut item) = device("path", 1);
    item.id = "OTHER".into();
    assert!(plan(&item, &slim(), true).expect_err("mismatch").contains("isn't the directory of"));
    item.path = None;
    assert!(run(&item, &[], &slim()).is_err());
}
