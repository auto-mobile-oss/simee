//! CoreSimulator's leftovers over fake roots and device sets: no simulator is touched.
#![cfg(unix)]

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use sim_core::storage::Action;

use super::*;

const LIVE: &str = "5F0D2A4C-1B6E-4C0A-9D3F-7A8B9C0D1E2F";
const RUNNING: &str = "00000000-0000-4000-8000-000000000001";
const GONE: &str = "11111111-2222-4333-8444-555555555555";
const FRESH: &str = "22222222-3333-4444-8555-666666666666";
const DAY: u64 = 86_400;

fn temp(tag: &str) -> sim_core::scratch::Scratch {
    let root = sim_core::scratch::Scratch::new(&format!("simee-leftovers-{tag}"));
    fs::create_dir_all(&root).expect("root");
    root
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).expect("clock").as_secs()
}

/// A file `age` seconds old in `dir`, made, with its directory, that old.
fn aged(dir: &Path, age: u64) {
    fs::create_dir_all(dir).expect("dir");
    let file = dir.join("launchd.log");
    fs::write(&file, "log").expect("file");
    let when = SystemTime::now() - Duration::from_secs(age);
    fs::File::options().write(true).open(&file).expect("open").set_modified(when).expect("mtime");
    fs::File::open(dir).expect("dir").set_modified(when).expect("dir mtime");
}

struct World {
    root: sim_core::scratch::Scratch,
    host: Host,
}

/// Temp and log directories for a live device (in the default set), a running one (in no set),
/// a gone one, a fresh gone one and strays; every directory two days old unless said.
fn world(tag: &str) -> World {
    let root = temp(tag);
    let (tmp, logs, set) = (root.join("tmp"), root.join("logs"), root.join("Devices"));
    fs::create_dir_all(set.join(LIVE)).expect("device");
    for (udid, age) in [(LIVE, 2 * DAY), (RUNNING, 2 * DAY), (GONE, 2 * DAY), (FRESH, 60)] {
        aged(&tmp.join(format!("{TMP}{udid}")), age);
        aged(&logs.join(udid), age);
    }
    // Strays: a file, a directory that isn't a UDID's, another prefix.
    fs::write(tmp.join(format!("{TMP}{GONE}.lock")), "x").expect("stray");
    aged(&tmp.join("com.apple.CoreSimulator.SimDevice.Global"), 5 * DAY);
    aged(&tmp.join("unrelated"), 5 * DAY);
    let host = Host {
        tmp,
        logs,
        running: Ok(BTreeSet::from([RUNNING.to_owned()])),
        sets: Ok([set, root.join("no-such-set")].map(|path| SetPath { path, foreign: false, registered: false }).to_vec()),
        known_cache: Default::default(),
    };
    World { root, host }
}

const TMP: &str = sim_core::coresim_leftovers::TMP_PREFIX;

fn by_id<'a>(items: &'a [Item], id: &str) -> &'a Item {
    items.iter().find(|i| i.id == id).unwrap_or_else(|| panic!("{id} isn't listed: {:?}", items.iter().map(|i| &i.id).collect::<Vec<_>>()))
}

#[test]
fn both_places_are_listed_as_cache_with_strays_left_out() {
    let w = world("list");
    let (items, notes) = scan(&w.host, false, now());
    assert!(notes.iter().all(|n| n.starts_with("read 0 device set(s)")), "only the registry's limit: {notes:?}");
    assert_eq!(items.len(), 8, "four devices in two places: {:?}", items.iter().map(|i| &i.id).collect::<Vec<_>>());
    assert!(items.iter().all(|i| i.kind == Some(Kind::Cache) && i.platform == Some(Platform::Ios)));
    assert_eq!(
        by_id(&items, &format!("coresim_tmp:{GONE}")).path.as_deref(),
        Some(w.host.tmp.join(format!("{TMP}{GONE}")).to_str().expect("utf8"))
    );
    assert_eq!(by_id(&items, &format!("coresim_log:{GONE}")).source, "coresim_log");
    let _ = fs::remove_dir_all(w.root);
}

#[test]
fn live_and_running_devices_are_in_use_and_gone_ones_are_not() {
    let w = world("use");
    let (items, _) = scan(&w.host, false, now());
    for place in ["coresim_tmp", "coresim_log"] {
        assert_eq!(by_id(&items, &format!("{place}:{LIVE}")).in_use, Some(true));
        assert_eq!(by_id(&items, &format!("{place}:{RUNNING}")).in_use, Some(true));
        assert!(!by_id(&items, &format!("{place}:{LIVE}")).in_use_by.is_empty());
        assert_eq!(by_id(&items, &format!("{place}:{GONE}")).in_use, Some(false));
    }
    let _ = fs::remove_dir_all(w.root);
}

#[test]
fn orphaned_selects_only_the_old_idle_unknown_ones_in_both_places() {
    let w = world("select");
    let n = now();
    let (items, _) = scan(&w.host, false, n);
    let rule = sim_core::storage::Rule { orphaned: true, ..Default::default() };
    let s = sim_core::storage::select(&items, &rule, n);
    let mut ids: Vec<&str> = s.selected.iter().map(|&i| items[i].id.as_str()).collect();
    ids.sort_unstable();
    assert_eq!(ids, [format!("coresim_log:{GONE}"), format!("coresim_tmp:{GONE}")], "the live, running and fresh ones stay");
    assert!(s.selected.iter().all(|&i| sim_core::storage::action(&items[i]) == Action::RemoveLeftover));
    // A live device is matched by nothing, however old: it's in use, not a candidate.
    let old_rule = sim_core::storage::Rule { unused_days: Some(1), kinds: vec![Kind::Cache], ..Default::default() };
    let s = sim_core::storage::select(&items, &old_rule, n);
    assert!(s.selected.iter().all(|&i| items[i].in_use == Some(false)), "protection keeps a live device out of every rule");
    let _ = fs::remove_dir_all(w.root);
}

#[test]
fn nothing_is_removable_when_a_set_or_the_process_list_cant_be_read() {
    let mut w = world("unknown");
    w.host.running = Err("ps: not found".into());
    let (items, notes) = scan(&w.host, false, now());
    assert!(items.iter().all(|i| i.in_use.is_none()), "unknown, so protected");
    assert!(notes.iter().any(|n| n.contains("running simulators")), "{notes:?}");
    let protected = items.iter().filter_map(sim_core::storage::protection).count();
    assert_eq!(protected, items.len());

    let mut w2 = world("unknown-set");
    w2.host.sets = Err("simee's registry: unreadable".into());
    let (items, notes) = scan(&w2.host, false, now());
    assert!(items.iter().all(|i| i.in_use.is_none()));
    assert!(notes.iter().any(|n| n.contains("device sets")), "{notes:?}");
    let gone = by_id(&items, &format!("coresim_tmp:{GONE}")).clone();
    assert!(remove(&w2.host, &gone, now()).is_err());
    assert!(Path::new(gone.path.as_deref().expect("path")).exists());
    for r in [w.root, w2.root] {
        let _ = fs::remove_dir_all(r);
    }
}

#[test]
fn remove_deletes_a_gone_directory_and_refuses_every_live_or_new_one() {
    let w = world("remove");
    let n = now();
    let (items, _) = scan(&w.host, false, n);
    let gone = by_id(&items, &format!("coresim_tmp:{GONE}"));
    let path = PathBuf::from(gone.path.as_deref().expect("path"));
    assert!(remove(&w.host, gone, n).is_ok());
    assert!(!path.exists());
    for id in [LIVE, RUNNING, FRESH] {
        for place in ["coresim_tmp", "coresim_log"] {
            let item = by_id(&items, &format!("{place}:{id}"));
            let p = PathBuf::from(item.path.as_deref().expect("path"));
            assert!(remove(&w.host, item, n).is_err(), "{place}:{id}");
            assert!(p.exists(), "{place}:{id} stays");
        }
    }
    let _ = fs::remove_dir_all(w.root);
}

#[test]
fn a_device_that_appeared_after_the_plan_is_kept() {
    let w = world("late");
    let n = now();
    let (items, _) = scan(&w.host, false, n);
    let gone = by_id(&items, &format!("coresim_log:{GONE}")).clone();
    // A device with that UDID is created between the plan and the run.
    fs::create_dir_all(w.root.join("Devices").join(GONE)).expect("device");
    let err = remove(&w.host, &gone, n).expect_err("live now");
    assert!(err.contains("live"), "{err}");
    assert!(Path::new(gone.path.as_deref().expect("path")).exists());
    let _ = fs::remove_dir_all(w.root);
}

#[test]
fn remove_refuses_a_path_outside_its_root_a_symlink_and_a_mismatched_id() {
    let w = world("paths");
    let n = now();
    let (items, _) = scan(&w.host, false, n);
    let gone = by_id(&items, &format!("coresim_tmp:{GONE}")).clone();

    let mut elsewhere = gone.clone();
    elsewhere.path = Some(w.root.join(format!("{TMP}{GONE}")).display().to_string());
    assert!(remove(&w.host, &elsewhere, n).expect_err("outside").contains("isn't directly in"));

    let mut other_id = gone.clone();
    other_id.id = format!("coresim_tmp:{LIVE}");
    assert!(remove(&w.host, &other_id, n).is_err());

    let mut not_a_udid = gone.clone();
    not_a_udid.path = Some(w.host.tmp.join("unrelated").display().to_string());
    assert!(remove(&w.host, &not_a_udid, n).expect_err("name").contains("isn't named"));

    let mut wrong_source = gone.clone();
    wrong_source.source = "avd".into();
    assert!(remove(&w.host, &wrong_source, n).is_err());

    // The directory replaced by a link to a live device's directory: the link is not followed.
    let target = w.root.join("precious");
    aged(&target, 5 * DAY);
    let link = PathBuf::from(gone.path.as_deref().expect("path"));
    fs::remove_dir_all(&link).expect("clear");
    std::os::unix::fs::symlink(&target, &link).expect("link");
    assert!(remove(&w.host, &gone, n).expect_err("link").contains("plain directory"));
    assert!(target.join("launchd.log").exists());
    let _ = fs::remove_dir_all(w.root);
}

#[test]
fn newest_file_decides_the_age_not_the_directory() {
    let root = temp("newest");
    let dir = root.join("d");
    aged(&dir, 5 * DAY);
    fs::create_dir_all(dir.join("sub")).expect("sub");
    fs::write(dir.join("sub/new.log"), "x").expect("new");
    let t = newest_mtime(&dir).expect("time");
    assert!(now().saturating_sub(t) < 60, "the new file in a subdirectory counts");
    assert_eq!(newest_mtime(&root.join("missing")), None);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn sizes_are_measured_only_when_asked() {
    let w = world("sizes");
    let (items, _) = scan(&w.host, false, now());
    assert!(items.iter().all(|i| i.bytes.is_none()));
    let _ = fs::remove_dir_all(w.root);
}

#[test]
fn a_users_root_with_a_file_a_link_and_a_hidden_entry_yields_only_real_homes() {
    let root = temp("users");
    let (users, home) = (root.join("Users"), root.join("Users/me"));
    fs::create_dir_all(&home).expect("home");
    fs::write(users.join(".localized"), "").expect("file");
    fs::create_dir_all(users.join("Shared")).expect("shared");
    fs::create_dir_all(users.join(".hidden")).expect("hidden");
    let runner = users.join("runner");
    fs::create_dir_all(runner.join("Library/Developer/CoreSimulator/Devices").join(GONE)).expect("runner set");
    std::os::unix::fs::symlink(&runner, users.join("link")).expect("link");

    let sets = set_paths(&home, &users, Ok(Vec::new())).expect("sets");
    let under = |p: &Path| sets.iter().any(|s| s.path.starts_with(p));
    assert!(under(&runner) && under(&home) && under(&users.join("Shared")));
    assert!(!under(&users.join(".localized")) && !under(&users.join(".hidden")) && !under(&users.join("link")));
    assert!(sets.iter().filter(|s| s.path.starts_with(&home)).all(|s| !s.foreign), "the caller's own");
    assert!(sets.iter().filter(|s| s.path.starts_with(&runner)).all(|s| s.foreign));
    assert!(sets.iter().any(|s| s.path.ends_with("Library/Developer/XCPGDevices")));
    let (known, notes) = known_udids(&sets).expect("known");
    assert!(known.contains(GONE) && notes.is_empty(), "{notes:?}");
    let _ = fs::remove_dir_all(root);
}

#[test]
fn a_device_only_in_the_interface_builder_set_keeps_its_directories_under_any_home() {
    const IB: &str = "Library/Developer/Xcode/UserData/IB Support/Simulator Devices";
    let root = temp("ib");
    let (users, home) = (root.join("Users"), root.join("Users/me"));
    let runner = users.join("runner");
    fs::create_dir_all(home.join(IB).join(LIVE)).expect("own IB set");
    fs::create_dir_all(runner.join(IB).join(FRESH)).expect("runner IB set");
    let (tmp, logs) = (root.join("tmp"), root.join("logs"));
    for udid in [LIVE, FRESH, GONE] {
        aged(&tmp.join(format!("{TMP}{udid}")), 2 * DAY);
        aged(&logs.join(udid), 2 * DAY);
    }
    let host =
        Host { tmp, logs, running: Ok(BTreeSet::new()), sets: set_paths(&home, &users, Ok(Vec::new())), known_cache: Default::default() };
    let n = now();
    let (items, _) = scan(&host, false, n);
    for place in ["coresim_tmp", "coresim_log"] {
        assert_eq!(by_id(&items, &format!("{place}:{LIVE}")).in_use, Some(true), "the user's own IB set");
        assert_eq!(by_id(&items, &format!("{place}:{FRESH}")).in_use, Some(true), "another home's IB set");
        assert_eq!(by_id(&items, &format!("{place}:{GONE}")).in_use, Some(false));
    }
    let _ = fs::remove_dir_all(root);
}

#[test]
fn a_shut_down_device_only_in_a_registered_custom_set_keeps_its_directories() {
    let root = temp("registered");
    let (users, home) = (root.join("Users"), root.join("Users/me"));
    let custom = root.join("lane-set");
    fs::create_dir_all(custom.join(LIVE)).expect("custom set");
    fs::create_dir_all(&home).expect("home");
    let (tmp, logs) = (root.join("tmp"), root.join("logs"));
    for udid in [LIVE, GONE] {
        aged(&tmp.join(format!("{TMP}{udid}")), 2 * DAY);
        aged(&logs.join(udid), 2 * DAY);
    }
    let host_with = |registered: Vec<PathBuf>| Host {
        tmp: tmp.clone(),
        logs: logs.clone(),
        running: Ok(BTreeSet::new()),
        sets: set_paths(&home, &users, Ok(registered)),
        known_cache: Default::default(),
    };
    let n = now();

    // Unregistered, the set is unknown and its device looks gone: the limit, and the note says so.
    let (items, notes) = scan(&host_with(Vec::new()), false, n);
    assert_eq!(by_id(&items, &format!("coresim_tmp:{LIVE}")).in_use, Some(false));
    assert!(notes.iter().any(|m| m.contains("read 0 device set(s)") && m.contains("no simee call has used")), "{notes:?}");

    // Registered, it is read: the device keeps both directories, and a removal refuses them.
    let host = host_with(vec![custom.clone()]);
    let (items, notes) = scan(&host, false, n);
    for place in ["coresim_tmp", "coresim_log"] {
        assert_eq!(by_id(&items, &format!("{place}:{LIVE}")).in_use, Some(true));
        assert_eq!(by_id(&items, &format!("{place}:{GONE}")).in_use, Some(false));
    }
    assert!(notes.iter().any(|m| m.contains("read 1 device set(s)")), "{notes:?}");
    assert!(remove(&host, by_id(&items, &format!("coresim_log:{LIVE}")), n).is_err());
    assert!(logs.join(LIVE).exists());

    // A registry that can't be read leaves the sets unknown.
    assert!(set_paths(&home, &users, Err("unreadable".into())).is_err());
    let _ = fs::remove_dir_all(root);
}

#[test]
fn another_users_private_library_is_skipped_with_a_note_and_the_callers_own_is_fatal() {
    use std::os::unix::fs::PermissionsExt;
    let root = temp("private");
    let (users, home) = (root.join("Users"), root.join("Users/me"));
    let other = users.join("other");
    fs::create_dir_all(&home).expect("home");
    // A readable home whose Library is private, as on macOS.
    fs::create_dir_all(other.join("Library/Developer")).expect("other");
    fs::create_dir_all(home.join("Library/Developer/CoreSimulator/Devices").join(LIVE)).expect("own set");
    fs::set_permissions(other.join("Library"), fs::Permissions::from_mode(0o000)).expect("chmod");
    let unreadable = fs::read_dir(other.join("Library")).is_err(); // root reads anything

    let sets = set_paths(&home, &users, Ok(Vec::new())).expect("sets");
    let (known, notes) = known_udids(&sets).expect("a foreign denial isn't fatal");
    assert!(known.contains(LIVE));
    assert_eq!(notes.iter().any(|n| n.contains("other")), unreadable, "{notes:?}");
    assert_eq!(
        in_a_set_now(
            &Host {
                tmp: PathBuf::new(),
                logs: PathBuf::new(),
                running: Ok(BTreeSet::new()),
                sets: Ok(sets.clone()),
                known_cache: Default::default()
            },
            GONE
        ),
        Ok(false)
    );

    // The same denial in the caller's own set is an error: nothing is called an orphan.
    let own = [SetPath { path: other.join("Library/Developer/CoreSimulator/Devices"), foreign: false, registered: false }];
    assert_eq!(known_udids(&own).is_err(), unreadable);
    fs::set_permissions(other.join("Library"), fs::Permissions::from_mode(0o755)).expect("chmod back");
    let _ = fs::remove_dir_all(root);
}

#[test]
fn a_set_path_that_is_a_file_is_no_set() {
    let root = temp("fileset");
    fs::write(root.join("x"), "").expect("file");
    let sets = [root.join("x"), root.join("x/Library")].map(|path| SetPath { path, foreign: false, registered: false });
    assert_eq!(known_udids(&sets).expect("known").0, BTreeSet::new());
    let _ = fs::remove_dir_all(root);
}

#[test]
fn a_link_inside_a_leftover_is_removed_not_followed_and_counts_for_nothing() {
    let w = world("symlink");
    let n = now();
    let outside = w.root.join("outside");
    fs::create_dir_all(&outside).expect("outside");
    fs::write(outside.join("big.bin"), vec![1u8; 1 << 20]).expect("big"); // brand new, 1 MiB
    let dir = w.host.tmp.join(format!("{TMP}{GONE}"));
    std::os::unix::fs::symlink(&outside, dir.join("escape")).expect("link");
    // The target's time is ten days ahead: if the walk followed the link, that would be the newest.
    let ahead = SystemTime::now() + Duration::from_secs(10 * DAY);
    fs::File::options().write(true).open(outside.join("big.bin")).expect("open").set_modified(ahead).expect("mtime");
    fs::File::open(&dir).expect("dir").set_modified(SystemTime::now() - Duration::from_secs(2 * DAY)).expect("mtime");
    let (items, _) = scan(&w.host, true, n);
    let item = by_id(&items, &format!("coresim_tmp:{GONE}"));
    assert!(item.bytes.expect("sized") < 1 << 19, "the target's megabyte isn't the leftover's: {:?}", item.bytes);
    assert!(item.last_used_unix.expect("age") <= n + 5, "the link's own time, not its target's");
    // A day later the link (made now) is a day old, and the leftover goes with the link, not its target.
    let later = n + DAY + 10;
    assert!(remove(&w.host, item, later).is_ok());
    assert!(!dir.exists());
    assert!(outside.join("big.bin").exists(), "what the link led to survives");
    let _ = fs::remove_dir_all(w.root);
}

#[test]
fn the_sets_are_listed_once_for_a_run_of_removals() {
    let w = world("cache");
    let n = now();
    let (items, _) = scan(&w.host, false, n);
    assert!(w.host.known_cache.borrow().is_none());
    remove(&w.host, by_id(&items, &format!("coresim_tmp:{GONE}")), n).expect("first");
    let first = w.host.known_cache.borrow().as_ref().map(|(at, _)| *at).expect("read");
    remove(&w.host, by_id(&items, &format!("coresim_log:{GONE}")), n).expect("second");
    assert_eq!(w.host.known_cache.borrow().as_ref().map(|(at, _)| *at), Some(first), "the second removal reused the read");
    let _ = fs::remove_dir_all(w.root);
}
