//! The AVD homes and iOS device sets simee has used, so the tooling inventory (and later its
//! cleanup) can see devices outside the default home: lanes create AVDs under their own
//! `ANDROID_AVD_HOME`, and an image only one of them uses must not look unreferenced (#859, #834).
//!
//! `<state dir>/tooling/registry.json`: `{"avd_homes": [entry], "device_sets": [entry]}`, each
//! entry `{"path", "first_seen_unix", "last_seen_unix"}`. Appended by `create`, `clone` and
//! `import` (and by `tooling_inventory` for the home it scans), under `registry.lock` so
//! concurrent servers don't drop each other's entries. Nothing is removed: a home that's gone is
//! reported as missing, never forgotten silently.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// Under the state directory.
pub const DIR: &str = "tooling";
pub const FILE: &str = "registry.json";
const LOCK: &str = "registry.lock";

/// What a registry entry names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    AvdHome,
    DeviceSet,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub path: PathBuf,
    pub first_seen_unix: u64,
    pub last_seen_unix: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Registry {
    #[serde(default)]
    pub avd_homes: Vec<Entry>,
    #[serde(default)]
    pub device_sets: Vec<Entry>,
}

impl Registry {
    fn list_mut(&mut self, kind: Kind) -> &mut Vec<Entry> {
        match kind {
            Kind::AvdHome => &mut self.avd_homes,
            Kind::DeviceSet => &mut self.device_sets,
        }
    }

    /// Adds `path` (or renews its `last_seen_unix`); whether anything changed.
    pub fn note(&mut self, kind: Kind, path: &Path, now: u64) -> bool {
        let list = self.list_mut(kind);
        match list.iter_mut().find(|e| e.path == path) {
            Some(e) if e.last_seen_unix >= now => false,
            Some(e) => {
                e.last_seen_unix = now;
                true
            }
            None => {
                list.push(Entry { path: path.to_path_buf(), first_seen_unix: now, last_seen_unix: now });
                list.sort_by(|a, b| a.path.cmp(&b.path));
                true
            }
        }
    }
}

fn now_unix() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// The registry under `state_dir`; empty when there is none yet or it doesn't parse (a corrupt
/// file is replaced by the next [`remember`], never trusted).
pub fn load(state_dir: &Path) -> Registry {
    std::fs::read(state_dir.join(DIR).join(FILE)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

/// Records that simee used `path` (an AVD home or a device set), at most once a minute per path.
/// A relative path is made absolute against the current directory; one that can't be is skipped.
pub fn remember(state_dir: &Path, kind: Kind, path: &Path) -> std::io::Result<()> {
    let path = std::path::absolute(path)?;
    let now = now_unix();
    // The common case, a path already noted within the minute, costs one read and no lock.
    let fresh = |r: &Registry| {
        match kind {
            Kind::AvdHome => &r.avd_homes,
            Kind::DeviceSet => &r.device_sets,
        }
        .iter()
        .any(|e| e.path == path && now.saturating_sub(e.last_seen_unix) < 60)
    };
    if fresh(&load(state_dir)) {
        return Ok(());
    }
    let dir = state_dir.join(DIR);
    std::fs::create_dir_all(&dir)?;
    let lock = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(dir.join(LOCK))?;
    lock.lock()?;
    let mut reg = load(state_dir);
    if reg.note(kind, &path, now) {
        let tmp = dir.join(format!(".{FILE}.{}", std::process::id()));
        let body = serde_json::to_vec_pretty(&reg).map_err(std::io::Error::other)?;
        std::fs::write(&tmp, body)?;
        if let Err(e) = std::fs::rename(&tmp, dir.join(FILE)) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("simee-registry-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn note_adds_sorted_and_renews() {
        let mut r = Registry::default();
        assert!(r.note(Kind::AvdHome, Path::new("/b"), 10));
        assert!(r.note(Kind::AvdHome, Path::new("/a"), 11));
        assert!(!r.note(Kind::AvdHome, Path::new("/a"), 11), "same time: nothing new");
        assert!(r.note(Kind::AvdHome, Path::new("/b"), 20));
        let paths: Vec<_> = r.avd_homes.iter().map(|e| e.path.display().to_string()).collect();
        assert_eq!(paths, ["/a", "/b"]);
        assert_eq!(r.avd_homes[1], Entry { path: "/b".into(), first_seen_unix: 10, last_seen_unix: 20 });
        assert!(r.device_sets.is_empty());
    }

    #[test]
    fn remember_writes_and_reads_back() {
        let state = tmp("rw");
        let (one, two, lane) = (state.join("homes/one"), state.join("homes/two"), state.join("sets/lane"));
        assert_eq!(load(&state), Registry::default(), "no file yet");
        remember(&state, Kind::AvdHome, &one).expect("remember");
        remember(&state, Kind::DeviceSet, &lane).expect("remember");
        remember(&state, Kind::AvdHome, &one).expect("again");
        let r = load(&state);
        assert_eq!(r.avd_homes.len(), 1);
        assert_eq!(r.avd_homes[0].path, one);
        assert_eq!(r.device_sets[0].path, lane);
        std::fs::write(state.join(DIR).join(FILE), "{not json").expect("corrupt");
        assert_eq!(load(&state), Registry::default(), "a corrupt file isn't trusted");
        remember(&state, Kind::AvdHome, &two).expect("replaces it");
        assert_eq!(load(&state).avd_homes.len(), 1);
        let _ = std::fs::remove_dir_all(&state);
    }
}
