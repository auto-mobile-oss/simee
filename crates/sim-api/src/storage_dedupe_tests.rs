//! A dedupe over fake device directories (#2750): no device is touched. On macOS the files are
//! real APFS clones (`clonefile`); elsewhere a copy stands in for the clone.
#![cfg(unix)]

use std::cell::Cell;
use std::fs;
use std::io::{Seek, SeekFrom};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use sim_core::platform::Platform;
use sim_core::storage::{Item, Kind};

use super::*;

const A: &str = "0D2C1111-2222-3333-4444-55556666AAAA";
const B: &str = "0D2C1111-2222-3333-4444-55556666BBBB";
const C: &str = "0D2C1111-2222-3333-4444-55556666CCCC";
const RUNTIME: &str = "com.apple.CoreSimulator.SimRuntime.iOS-27-2";

/// Facts with a running flag a test can flip.
struct Fake {
    running: Cell<bool>,
}

impl Facts for Fake {
    fn ledger(&self, _udid: &str) -> Result<Option<String>, String> {
        Ok(None)
    }
    fn running(&self, _udid: &str) -> Result<bool, String> {
        Ok(self.running.get())
    }
}

fn shut_down() -> Fake {
    Fake { running: Cell::new(false) }
}

/// `clonefile` on macOS; elsewhere (no clones on the test file system) a copy.
fn clone(src: &fs::File, to: &Path) -> std::io::Result<()> {
    if cfg!(target_vendor = "apple") {
        return clone_file(src, to);
    }
    let mut from = src.try_clone()?;
    from.seek(SeekFrom::Start(0))?;
    let mut dst = fs::File::options().write(true).create_new(true).open(to)?;
    std::io::copy(&mut from, &mut dst).map(|_| ())
}

fn write(path: &Path, bytes: &[u8]) {
    fs::create_dir_all(path.parent().expect("parent")).expect("dir");
    fs::write(path, bytes).expect("write");
}

/// `n` bytes of a pattern `seed` picks.
fn blob(seed: u8, n: usize) -> Vec<u8> {
    (0..n).map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed)).collect()
}

/// A shut-down device `udid` in `root`, of `runtime`.
fn device(root: &Path, udid: &str, runtime: &str) -> Item {
    let dir = root.join(udid);
    fs::create_dir_all(dir.join("data")).expect("dir");
    fs::write(
        dir.join("device.plist"),
        "<?xml version=\"1.0\"?>\n<plist version=\"1.0\">\n<dict>\n\t<key>state</key>\n\t<integer>1</integer>\n</dict>\n</plist>\n",
    )
    .expect("plist");
    Item {
        platform: Some(Platform::Ios),
        kind: Some(Kind::Device),
        source: "sim_device".into(),
        id: udid.into(),
        name: udid[udid.len() - 4..].into(),
        path: Some(dir.display().to_string()),
        in_use: Some(false),
        depends_on: Some(runtime.into()),
        ..Item::default()
    }
}

fn data(item: &Item) -> PathBuf {
    Path::new(item.path.as_deref().expect("path")).join("data")
}

const BIG: usize = 128 * 1024;
const POSTER: &str = "Library/Application Support/PRBPosterExtensionDataStore";

/// Three devices of one runtime and one of another, holding identical wallpapers under new
/// UUID paths, and files a dedupe must leave alone.
fn world(tag: &str) -> (sim_core::scratch::Scratch, Vec<Item>) {
    let root = sim_core::scratch::Scratch::new(&format!("simee-dedupe-{tag}"));
    let items = vec![device(&root, A, RUNTIME), device(&root, B, RUNTIME), device(&root, C, RUNTIME)];
    let other = device(&root, "0D2C1111-2222-3333-4444-55556666DDDD", "com.apple.CoreSimulator.SimRuntime.iOS-26-5");
    for (i, d) in items.iter().chain([&other]).enumerate() {
        let data = data(d);
        write(&data.join(format!("{POSTER}/uuid-{i}/snapshot.ktx")), &blob(1, BIG));
        write(&data.join("var/db/uuidtext/AB/CDEF"), &blob(2, BIG));
        write(&data.join("Library/small.plist"), &blob(3, 4096));
        let mut db = dd::SQLITE_HEADER.to_vec();
        db.extend(blob(4, BIG));
        write(&data.join("Library/store.bin"), &db);
        write(&data.join("Library/named.db"), &blob(5, BIG));
        // Same size, other bytes: never matched.
        write(&data.join("Library/own.bin"), &blob(10 + i as u8, BIG));
    }
    // A hard link is never replaced (it would split the link).
    let a = data(&items[0]);
    write(&a.join("Library/linked.bin"), &blob(6, BIG));
    fs::hard_link(a.join("Library/linked.bin"), a.join("Library/linked-2.bin")).expect("link");
    write(&data(&items[1]).join("Library/linked.bin"), &blob(6, BIG));
    // A symlink to an identical file outside the device is never followed.
    write(&root.join("outside.bin"), &blob(2, BIG));
    std::os::unix::fs::symlink(root.join("outside.bin"), data(&items[2]).join("Library/link.bin")).expect("symlink");
    let mut all = items;
    all.push(other);
    (root, all)
}

fn refs(items: &[Item]) -> Vec<&Item> {
    items.iter().collect()
}

#[cfg(target_vendor = "apple")]
fn plan_again(items: &[Item]) -> Plan {
    plan(&refs(items))
}

#[test]
fn identical_files_are_found_by_content_within_one_runtime_and_the_rest_left_alone() {
    let (_root, items) = world("plan");
    let plan = plan(&refs(&items));
    assert!(plan.unreadable.is_empty(), "{:?}", plan.unreadable);
    let got: Vec<(&str, &str, &str, &str)> = plan
        .replacements
        .iter()
        .map(|r| (&r.device[r.device.len() - 4..], r.rel.as_str(), &r.source_device[r.source_device.len() - 4..], r.source_rel.as_str()))
        .collect();
    let poster = |i: usize| format!("{POSTER}/uuid-{i}/snapshot.ktx");
    assert_eq!(
        got,
        [
            ("BBBB", poster(1).as_str(), "AAAA", poster(0).as_str()),
            ("BBBB", "var/db/uuidtext/AB/CDEF", "AAAA", "var/db/uuidtext/AB/CDEF"),
            ("CCCC", poster(2).as_str(), "AAAA", poster(0).as_str()),
            ("CCCC", "var/db/uuidtext/AB/CDEF", "AAAA", "var/db/uuidtext/AB/CDEF"),
        ],
        "no small file, database (by header or name), hard link, symlink, other runtime or other bytes"
    );
    let b = plan.summary(B).expect("B");
    assert_eq!((b.files, b.bytes), (2, 2 * BIG as u64));
    assert_eq!(plan.device_json(A)["source_of"], 4);
    assert_eq!(plan.device_json(A)["runtime"], RUNTIME);
    assert_eq!(plan.token_lines().len(), 4);
}

#[test]
fn a_run_replaces_each_file_with_a_clone_and_keeps_its_owner_mode_and_times() {
    let (_root, items) = world("run");
    let plan = plan(&refs(&items));
    let dst = data(&items[1]).join("var/db/uuidtext/AB/CDEF");
    fs::set_permissions(&dst, fs::Permissions::from_mode(0o600)).expect("chmod");
    let old = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::new(1_700_000_000, 123_456_789);
    fs::File::options()
        .write(true)
        .open(&dst)
        .expect("open")
        .set_times(fs::FileTimes::new().set_modified(old).set_accessed(old))
        .expect("times");
    let before = fs::symlink_metadata(&dst).expect("meta");
    let o = run(&items[1], &plan, &shut_down(), clone).expect("run");
    assert_eq!(o, Outcome { files: 2, bytes: 2 * BIG as u64, left: None, stopped: None, kept: Vec::new() });
    let after = fs::symlink_metadata(&dst).expect("meta");
    assert_ne!(after.ino(), before.ino(), "a new file (the clone)");
    assert_eq!(fs::read(&dst).expect("read"), blob(2, BIG));
    assert_eq!(after.mode(), before.mode(), "the replaced file's mode, not the source's 0644");
    assert_eq!((after.mtime(), after.mtime_nsec()), (before.mtime(), before.mtime_nsec()));
    assert_eq!((after.uid(), after.gid()), (before.uid(), before.gid()));
    let leftovers: Vec<_> = fs::read_dir(dst.parent().expect("dir")).expect("dir").flatten().map(|e| e.file_name()).collect();
    assert_eq!(leftovers, [std::ffi::OsString::from("CDEF")], "no temporary file left");
    // The source device loses nothing; a second plan finds the same pairs (a clone is a file
    // with the same bytes) and a second run replaces them again harmlessly.
    assert_eq!(run(&items[0], &plan, &shut_down(), clone).expect("source"), Outcome::default());
    assert_eq!(fs::read(data(&items[0]).join("var/db/uuidtext/AB/CDEF")).expect("read"), blob(2, BIG));
}

#[test]
fn a_file_that_changed_since_the_plan_is_left_as_it_is() {
    let (_root, items) = world("changed");
    let plan = plan(&refs(&items));
    let d = data(&items[1]);
    // Other bytes of the same size.
    let changed = d.join("var/db/uuidtext/AB/CDEF");
    write(&changed, &blob(9, BIG));
    // A symlink where the file was: refused, never written through.
    let poster = d.join(format!("{POSTER}/uuid-1/snapshot.ktx"));
    fs::remove_file(&poster).expect("rm");
    std::os::unix::fs::symlink(data(&items[0]).join("Library/own.bin"), &poster).expect("symlink");
    let o = run(&items[1], &plan, &shut_down(), clone).expect("run");
    let left = o.left.expect("both left");
    assert!(o.bytes == 0 && left.starts_with("2 of its 2 files were left as they were"), "{left}");
    assert_eq!(fs::read(&changed).expect("read"), blob(9, BIG));
    assert!(fs::symlink_metadata(&poster).expect("meta").file_type().is_symlink());
    assert_eq!(fs::read(data(&items[0]).join("Library/own.bin")).expect("read"), blob(10, BIG), "the link's target untouched");
}

#[test]
fn a_run_stops_while_the_device_or_a_source_runs() {
    let (_root, items) = world("booted");
    let plan = plan(&refs(&items));
    let dst = data(&items[2]).join("var/db/uuidtext/AB/CDEF");
    let ino = fs::symlink_metadata(&dst).expect("meta").ino();
    let booted = Fake { running: Cell::new(true) };
    let e = run(&items[2], &plan, &booted, clone).expect_err("booted");
    assert!(e.contains("launchd_sim running"), "{e}");
    assert_eq!(fs::symlink_metadata(&dst).expect("meta").ino(), ino, "nothing replaced");
    // A source booted since the plan: its device.plist says so.
    let a_plist = Path::new(items[0].path.as_deref().expect("path")).join("device.plist");
    fs::write(&a_plist, "<plist><dict><key>state</key><integer>3</integer></dict></plist>").expect("plist");
    let e = run(&items[2], &plan, &shut_down(), clone).expect_err("source booted");
    assert!(e.contains(A) && e.contains("isn't shut down"), "{e}");
    assert_eq!(fs::symlink_metadata(&dst).expect("meta").ino(), ino, "nothing replaced");
}

thread_local! {
    /// The `device.plist` [`clone_then_boot`] marks booted after its first clone.
    static BOOTS: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

/// [`clone`], then (once) a boot starting on the device [`BOOTS`] names.
fn clone_then_boot(src: &fs::File, to: &Path) -> std::io::Result<()> {
    clone(src, to)?;
    if let Some(plist) = BOOTS.with(|b| b.borrow_mut().take()) {
        fs::write(plist, "<plist><dict><key>state</key><integer>2</integer></dict></plist>")?;
    }
    Ok(())
}

/// The shut-down check runs before every file, not every few hundred: a boot that starts on the
/// device or on a source after its first file stops the rest, and the file already replaced is
/// reported with its bytes and why the run stopped.
#[test]
fn a_boot_after_the_first_file_stops_the_rest() {
    for (booting, tag) in [(2, "boot-self"), (0, "boot-source")] {
        let (_root, items) = world(tag);
        let plan = plan(&refs(&items));
        let d = data(&items[2]);
        let (first, second) = (d.join(format!("{POSTER}/uuid-2/snapshot.ktx")), d.join("var/db/uuidtext/AB/CDEF"));
        let (first_ino, second_ino) =
            (fs::symlink_metadata(&first).expect("meta").ino(), fs::symlink_metadata(&second).expect("meta").ino());
        BOOTS.with(|b| *b.borrow_mut() = Some(Path::new(items[booting].path.as_deref().expect("path")).join("device.plist")));
        let o = run(&items[2], &plan, &shut_down(), clone_then_boot).expect("one file replaced");
        assert_eq!((o.files, o.bytes, o.left.as_deref()), (1, BIG as u64, None), "{tag}: {o:?}");
        let stopped = o.stopped.as_deref().expect("stopped");
        assert!(stopped.starts_with("stopped after 1 of its 2 files, the other 1 kept as they were: device "), "{tag}: {stopped}");
        assert!(stopped.contains(&items[booting].id) && stopped.contains("isn't shut down"), "{tag}: {stopped}");
        assert_eq!(o.reason().as_deref(), Some(stopped));
        assert_ne!(fs::symlink_metadata(&first).expect("meta").ino(), first_ino, "{tag}: the first file was replaced");
        assert_eq!(fs::symlink_metadata(&second).expect("meta").ino(), second_ino, "{tag}: no file after the boot is replaced");
    }
}

/// A run that died between its clone and the removal leaves a hidden temporary file: the plan's
/// walk and the next run remove it when its name is exactly the pattern and its process is gone,
/// and never take it for a file to share.
#[test]
fn a_dead_runs_temporary_files_are_removed_and_nothing_else() {
    let (_root, items) = world("temps");
    let dir = data(&items[1]).join("var/db/uuidtext/AB");
    let dead = 2_000_000_000; // no such process
    let stale = dir.join(dd::temp_name("CDEF", dead, 0));
    let live = dir.join(dd::temp_name("CDEF", std::process::id(), 99));
    let near = dir.join(".CDEF.simee-dedupe-2000000000-0-1");
    for p in [&stale, &live, &near] {
        write(p, &blob(2, BIG));
    }
    let plan = plan(&refs(&items));
    assert!(!stale.exists(), "a dead run's temporary file is removed");
    assert!(live.exists(), "a live run's is left");
    assert!(near.exists(), "a name that isn't exactly the pattern is the device's own");
    assert_eq!((plan.swept[B], plan.swept[A]), (1, 0));
    assert_eq!(plan.device_json(B)["temps_removed"], 1);
    assert!(plan.device_json(A).get("temps_removed").is_none());
    let temps = [dd::temp_name("CDEF", dead, 0), dd::temp_name("CDEF", std::process::id(), 99)];
    assert!(plan.replacements.iter().all(|r| temps.iter().all(|t| !r.rel.ends_with(t.as_str()))), "never a candidate");
    // One left after the plan goes in the run, beside the files it replaces.
    write(&stale, &blob(2, BIG));
    let o = run(&items[1], &plan, &shut_down(), clone).expect("run");
    assert!(o.files > 0, "{o:?}");
    assert!(!stale.exists() && live.exists() && near.exists());
    fs::remove_file(&live).expect("rm");
}

#[test]
fn a_device_whose_data_is_a_symlink_or_whose_runtime_is_unknown_isnt_read() {
    let (root, mut items) = world("refused");
    let data_c = data(&items[2]);
    fs::rename(&data_c, root.join("moved")).expect("move");
    std::os::unix::fs::symlink(root.join("moved"), &data_c).expect("symlink");
    items[1].depends_on = None;
    let plan = plan(&refs(&items));
    assert!(plan.unreadable[C].contains("symlink"), "{:?}", plan.unreadable);
    assert!(plan.unreadable[B].contains("runtime"), "{:?}", plan.unreadable);
    assert!(plan.replacements.is_empty(), "A alone has nothing to share: {:?}", plan.replacements);
}

/// Extended attributes are compared (a clone carries the source's): files whose attributes differ
/// are never paired, two that agree are, and the clone keeps them; one changed after the plan is
/// left as it was.
#[cfg(target_vendor = "apple")]
#[test]
fn extended_attributes_must_match_and_are_kept() {
    let (_root, items) = world("xattr");
    let set = |p: &Path, v: &[u8]| {
        let f = fs::File::open(p).expect("open");
        rustix::fs::fsetxattr(&f, "com.example.simee", v, rustix::fs::XattrFlags::empty()).expect("xattr");
    };
    let rel = "var/db/uuidtext/AB/CDEF";
    // A keeps its file bare; B and C carry one attribute (the backup-exclude a wallpaper on one
    // device carries and its twin lacks).
    set(&data(&items[1]).join(rel), b"one");
    set(&data(&items[2]).join(rel), b"one");
    let plan = plan(&refs(&items));
    let pairs: Vec<(&str, &str)> =
        plan.replacements.iter().filter(|r| r.rel == rel).map(|r| (r.device.as_str(), r.source_device.as_str())).collect();
    assert_eq!(pairs, [(C, B)], "A's bare copy pairs with neither");
    let o = run(&items[2], &plan, &shut_down(), clone).expect("same attributes");
    assert!(o.bytes > 0 && o.left.is_none(), "{o:?}");
    let f = fs::File::open(data(&items[2]).join(rel)).expect("open");
    assert_eq!(xattrs(&f).expect("xattrs"), [(b"com.example.simee".to_vec(), b"one".to_vec())]);
    // Changed after the plan: compared again right before the clone, and left.
    let plan = plan_again(&items);
    set(&data(&items[2]).join(rel), b"two");
    let o = run(&items[2], &plan, &shut_down(), clone).expect("run");
    assert!(o.left.expect("left").contains("extended attributes differ"));
}

/// Runs `f` with `faults` injected after each swap on this thread.
fn with_faults<T>(faults: &'static [Fault], f: impl FnOnce() -> T) -> T {
    FAULTS.set(faults);
    let out = f();
    FAULTS.set(&[]);
    out
}

/// The names in `dir`, sorted.
fn names(dir: &Path) -> Vec<String> {
    let mut out: Vec<String> = fs::read_dir(dir).expect("dir").flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    out.sort();
    out
}

/// Every failure after the swap swaps the two back: the original keeps its name and its inode,
/// and no temporary file is left (#3013 D1: reading the clone's metadata and hashing it returned
/// early, so the original under the temporary name was removed and the unverified clone kept).
#[test]
fn a_failure_after_the_swap_swaps_the_original_back() {
    for (fault, tag) in [(Fault::Meta, "fault-meta"), (Fault::Hash, "fault-hash")] {
        let (_root, items) = world(tag);
        let plan = plan(&refs(&items));
        let dst = data(&items[1]).join("var/db/uuidtext/AB/CDEF");
        let ino = fs::symlink_metadata(&dst).expect("meta").ino();
        let faults: &'static [Fault] = if fault == Fault::Meta { &[Fault::Meta] } else { &[Fault::Hash] };
        let o = with_faults(faults, || run(&items[1], &plan, &shut_down(), clone)).expect("run");
        let left = o.left.as_deref().expect("left");
        assert!(o.files == 0 && left.starts_with("2 of its 2 files were left as they were"), "{tag}: {left}");
        assert!(left.contains("injected"), "{tag}: {left}");
        assert_eq!(fs::symlink_metadata(&dst).expect("meta").ino(), ino, "{tag}: the original is back under its name");
        assert_eq!(fs::read(&dst).expect("read"), blob(2, BIG), "{tag}");
        assert_eq!(names(dst.parent().expect("dir")), ["CDEF"], "{tag}: no temporary file left");
    }
}

/// When the swap back fails too, the original (under the temporary name) is never removed: it is
/// renamed to a kept name the stale-temporary sweep never matches, and the device's result names
/// it (#3013 D2).
#[test]
fn a_failed_swap_back_keeps_the_original_under_a_name_no_sweep_removes() {
    let (_root, items) = world("fault-swap-back");
    let plan = plan(&refs(&items));
    let dir = data(&items[1]).join("var/db/uuidtext/AB");
    let ino = fs::symlink_metadata(dir.join("CDEF")).expect("meta").ino();
    let o = with_faults(&[Fault::Hash, Fault::SwapBack], || run(&items[1], &plan, &shut_down(), clone)).expect("run");
    assert_eq!(o.files, 0, "{o:?}");
    let kept: Vec<String> = names(&dir).into_iter().filter(|n| n != "CDEF").collect();
    assert_eq!(kept.len(), 1, "the original is kept beside the file: {kept:?}");
    let kept = dir.join(&kept[0]);
    assert_eq!(fs::symlink_metadata(&kept).expect("meta").ino(), ino, "it is the original");
    assert!(dd::temp_pid(&kept.file_name().expect("name").to_string_lossy()).is_none(), "no sweep matches {}", kept.display());
    let reason = o.reason().expect("reason");
    assert!(reason.contains(&kept.display().to_string()), "the result names it: {reason}");
    // Neither the next plan's walk nor its run removes it.
    let again = plan_any(&items);
    assert!(kept.exists() && again.swept[B] == 0, "{:?}", again.swept);
}

fn plan_any(items: &[Item]) -> Plan {
    plan(&refs(items))
}

/// A dead run's temporary file is removed only when it holds the same bytes as the file beside it
/// (what a crash between the swap and the removal leaves); one that differs, or has no file beside
/// it, is kept and named in the plan (`temps_kept`).
#[test]
fn a_stale_temporary_file_that_differs_from_its_file_is_kept() {
    let (_root, items) = world("temps-differ");
    let dir = data(&items[1]).join("var/db/uuidtext/AB");
    let dead = 2_000_000_000;
    let same = dir.join(dd::temp_name("CDEF", dead, 0));
    let differs = dir.join(dd::temp_name("CDEF", dead, 1));
    let orphan = dir.join(dd::temp_name("GONE", dead, 2));
    write(&same, &blob(2, BIG));
    write(&differs, &blob(7, BIG));
    write(&orphan, &blob(2, BIG));
    let plan = plan(&refs(&items));
    assert!(!same.exists(), "a copy of the file beside it is removed");
    assert!(differs.exists() && orphan.exists(), "anything else is kept");
    assert_eq!(plan.swept[B], 1);
    let mut kept: Vec<String> =
        plan.device_json(B)["temps_kept"].as_array().expect("temps_kept").iter().map(|v| v.as_str().expect("path").to_owned()).collect();
    kept.sort();
    assert_eq!(kept, [differs.display().to_string(), orphan.display().to_string()]);
    assert!(plan.device_json(A).get("temps_kept").is_none());
    // The run's sweep keeps them too.
    let o = run(&items[1], &plan, &shut_down(), clone).expect("run");
    assert!(o.files > 0 && differs.exists() && orphan.exists(), "{o:?}");
}
