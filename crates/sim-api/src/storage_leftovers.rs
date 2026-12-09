//! `storage`'s CoreSimulator leftovers (#2748): the per-device temp directories
//! (`/private/var/tmp/com.apple.CoreSimulator.SimDevice.<UDID>`) and log directories
//! (`~/Library/Logs/CoreSimulator/<UDID>`) a deleted device leaves behind, as `cache` items, and
//! their removal by `reclaim`. The decision is `sim_core::coresim_leftovers`; this module reads the
//! host into it: the roots, every device set's entries, the running `launchd_sim`s and the newest
//! file's time. Only macOS has the roots, so elsewhere nothing is listed.
//!
//! A directory is listed as in use (and so never selected) when its UDID is in any known device set
//! or a `launchd_sim` runs for it, and as unknown (also never selected) when a set or the process
//! list couldn't be read. Removal checks all of it again, right before it deletes.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use sim_core::coresim_leftovers::{self as left, Place, Verdict};
use sim_core::platform::Platform;
use sim_core::storage::{Item, Kind};

/// Where the leftovers are, and what runs.
pub(crate) struct Host {
    pub tmp: PathBuf,
    pub logs: PathBuf,
    /// Devices with a `launchd_sim`; an error when the process list couldn't be read.
    pub running: Result<BTreeSet<String>, String>,
    /// The device set directories to read (see [`set_paths`]), or why they couldn't be listed.
    pub sets: Result<Vec<PathBuf>, String>,
    /// What was skipped while finding them, for `storage`'s notes.
    pub notes: Vec<String>,
}

/// The host's roots, on macOS.
#[cfg(target_os = "macos")]
pub(crate) fn live_host() -> Option<Host> {
    let home = PathBuf::from(std::env::var_os("HOME")?);
    let ps = std::process::Command::new("ps").args(["-axww", "-o", "command="]).output();
    let running = match ps {
        Ok(o) if o.status.success() => Ok(left::running_udids(&String::from_utf8_lossy(&o.stdout))),
        Ok(o) => Err(format!("ps exited with {}", o.status)),
        Err(e) => Err(format!("ps: {e}")),
    };
    let mut notes = Vec::new();
    let sets = set_paths(&home, Path::new("/Users"), &mut notes);
    Some(Host { tmp: PathBuf::from("/private/var/tmp"), logs: home.join("Library/Logs/CoreSimulator"), running, sets, notes })
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn live_host() -> Option<Host> {
    None
}

/// The sets under a home: the default, Xcode's test and preview sets. (`set_paths` is built on every
/// host so its tests run everywhere; only macOS calls it outside them.)
#[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
const HOME_SETS: [&str; 3] = [
    "Library/Developer/CoreSimulator/Devices",
    "Library/Developer/XCTestDevices",
    "Library/Developer/Xcode/UserData/Previews/Simulator Devices",
];

/// Every device set directory a device could be in: the default set, the process's, Xcode's test
/// and preview sets, simee's registry, and the same under every other home in `users` (CI
/// runners' sets). Only real, visible directories of `users` count (`.localized` is a file, a
/// link may lead anywhere); a home that can't be read is skipped with a note, since its devices
/// can't be listed and a non-root simee couldn't remove its temp directories anyway. A registry
/// that can't be read is an error: the sets it names are then unknown.
#[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
fn set_paths(home: &Path, users: &Path, notes: &mut Vec<String>) -> Result<Vec<PathBuf>, String> {
    let mut out: Vec<PathBuf> = Vec::new();
    let mut homes = vec![home.to_path_buf()];
    for entry in std::fs::read_dir(users).into_iter().flatten().flatten() {
        let hidden = entry.file_name().to_string_lossy().starts_with('.');
        if hidden || entry.path() == home || !entry.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        match std::fs::read_dir(entry.path()) {
            Ok(_) => homes.push(entry.path()),
            Err(e) => notes.push(format!("{} couldn't be read ({e}): its device sets are skipped", entry.path().display())),
        }
    }
    for h in homes {
        out.extend(HOME_SETS.iter().map(|rel| h.join(rel)));
    }
    if let Ok(Some(set)) = crate::default_device_set() {
        out.push(PathBuf::from(set));
    }
    if let Some(state) = crate::state_dir() {
        let reg = crate::tooling::registry::read(&state).map_err(|e| format!("simee's registry of device sets: {e}"))?;
        out.extend(reg.device_sets.into_iter().map(|e| e.path));
    }
    out.sort();
    out.dedup();
    Ok(out)
}

/// The UDIDs in `sets`' directories. A set that doesn't exist has none; one that exists and can't
/// be read is an error (its devices are then unknown, and nothing is called an orphan).
pub(crate) fn known_udids(sets: &[PathBuf]) -> Result<BTreeSet<String>, String> {
    let mut known = BTreeSet::new();
    for set in sets {
        match std::fs::read_dir(set) {
            Ok(read) => {
                let names: Vec<String> = read.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
                known.extend(left::set_udids(names.iter().map(String::as_str)));
            }
            // No set there (a home without simulators, or a path that is a file).
            Err(e) if matches!(e.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory) => {}
            Err(e) => return Err(format!("{}: {e}", set.display())),
        }
    }
    Ok(known)
}

/// The newest modification time (unix seconds) of `dir` and everything under it, links not followed.
pub(crate) fn newest_mtime(dir: &Path) -> Option<u64> {
    let mut newest: Option<u64> = None;
    let mut todo = vec![dir.to_path_buf()];
    while let Some(d) = todo.pop() {
        let meta = std::fs::symlink_metadata(&d).ok()?;
        let t = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_secs();
        newest = Some(newest.map_or(t, |n| n.max(t)));
        if meta.is_dir() {
            // An unreadable directory leaves the age unknown: it is never called old.
            for e in std::fs::read_dir(&d).ok()? {
                todo.push(e.ok()?.path());
            }
        }
    }
    newest
}

fn root(h: &Host, place: Place) -> &Path {
    match place {
        Place::Tmp => &h.tmp,
        Place::Log => &h.logs,
    }
}

/// What the host says about the directory of `udid`, or why it can't be said: `Err` is unknown.
fn verdict(h: &Host, udid: &str, dir: &Path, now: u64) -> Result<Verdict, String> {
    let running = h.running.as_ref().map_err(|e| format!("the process list couldn't be read ({e})"))?;
    let sets = h.sets.as_ref().map_err(Clone::clone)?;
    let known = known_udids(sets).map_err(|e| format!("a device set couldn't be read ({e})"))?;
    Ok(left::decide(udid, &known, running, newest_mtime(dir), now))
}

/// The leftovers under the host's two roots, one cache item each. `bytes` only when `sizes`.
pub(crate) fn scan(h: &Host, sizes: bool, now: u64) -> (Vec<Item>, Vec<String>) {
    let mut notes = h.notes.clone();
    let mut items = Vec::new();
    if let Err(e) = &h.running {
        notes.push(format!("running simulators couldn't be listed ({e}): CoreSimulator's temp and log directories are kept"));
    }
    let known = match h.sets.as_ref().map_err(Clone::clone).and_then(|s| known_udids(s)) {
        Ok(k) => Some(k),
        Err(e) => {
            notes.push(format!("device sets couldn't be read ({e}): CoreSimulator's temp and log directories are kept"));
            None
        }
    };
    let empty = BTreeSet::new();
    let facts = known.as_ref().zip(h.running.as_ref().ok());
    for place in [Place::Tmp, Place::Log] {
        for entry in std::fs::read_dir(root(h, place)).into_iter().flatten().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Some(udid) = left::parse_udid(&name, place) else { continue };
            if !entry.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            let path = entry.path();
            let newest = newest_mtime(&path);
            let (known, running) = facts.unwrap_or((&empty, &empty));
            let (in_use, in_use_by) = match (facts.is_some(), left::decide(&udid, known, running, newest, now)) {
                (false, _) => (None, Vec::new()),
                (true, Verdict::Live(why)) => (Some(true), vec![format!("device {udid}: {why}")]),
                (true, Verdict::Orphan { .. }) => (Some(false), Vec::new()),
            };
            items.push(Item {
                platform: Some(Platform::Ios),
                kind: Some(Kind::Cache),
                source: place.source().into(),
                id: format!("{}:{udid}", place.source()),
                name: match place {
                    Place::Tmp => format!("CoreSimulator temp of {udid}"),
                    Place::Log => format!("CoreSimulator logs of {udid}"),
                },
                path: Some(path.display().to_string()),
                last_used_unix: newest,
                last_used_from: newest.map(|_| "mtime".into()),
                in_use,
                in_use_by,
                ..Item::default()
            });
        }
    }
    if sizes {
        let paths: Vec<PathBuf> = items.iter().filter_map(|i| i.path.as_deref().map(PathBuf::from)).collect();
        match crate::tooling::measure(&paths) {
            Ok(bytes) => items.iter_mut().zip(bytes).for_each(|(i, b)| i.bytes = Some(b)),
            Err(e) => notes.push(format!("CoreSimulator's temp and log directories weren't measured: {e}")),
        }
    }
    (items, notes)
}

/// Removes one leftover after checking again that it is one: a plain (non-symlink) directory
/// directly in its root, named for a UDID, whose device is in no set, runs nothing and whose newest
/// file is a day old. Returns the bytes it held.
pub(crate) fn remove(h: &Host, item: &Item, now: u64) -> Result<u64, String> {
    let place = Place::from_source(&item.source).ok_or_else(|| format!("a {} isn't a CoreSimulator leftover", item.source))?;
    let path = item.path.as_deref().map(PathBuf::from).ok_or("it has no path")?;
    if path.parent() != Some(root(h, place)) {
        return Err(format!("{} isn't directly in {}", path.display(), root(h, place).display()));
    }
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let udid = left::parse_udid(&name, place).ok_or_else(|| format!("{name} isn't named for a device"))?;
    if item.id != format!("{}:{udid}", place.source()) {
        return Err(format!("{} isn't the directory of {}", path.display(), item.id));
    }
    let meta = std::fs::symlink_metadata(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    if !meta.is_dir() {
        return Err(format!("{} isn't a plain directory", path.display()));
    }
    match verdict(h, &udid, &path, now)? {
        Verdict::Live(why) => return Err(format!("device {udid} is live now ({why}): kept")),
        v if !v.removable() => return Err("its newest file isn't a day old (or its age can't be told): kept".into()),
        Verdict::Orphan { .. } => {}
    }
    let bytes = item.bytes.unwrap_or_else(|| crate::tooling::allocated(&path));
    std::fs::remove_dir_all(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(bytes)
}

#[cfg(test)]
#[path = "storage_leftovers_tests.rs"]
mod tests;
