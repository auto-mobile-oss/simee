//! The AVD homes and iOS device sets simee has used, so the tooling inventory (and later its
//! cleanup) can see devices outside the default home: lanes create AVDs under their own
//! `ANDROID_AVD_HOME`, and an image only one of them uses must not look unreferenced (#859, #834).
//!
//! `<state dir>/tooling/registry.json`: `{"avd_homes": [entry], "device_sets": [entry]}`, each
//! entry `{"path", "first_seen_unix", "last_seen_unix"}`. Appended by `create`, `clone` and
//! `import`, under `registry.lock` so concurrent servers don't drop each other's entries.
//! `tooling_inventory` only reads it (it is catalogued read-only). Nothing is removed: a home
//! that's gone is reported as missing, never forgotten silently, and a file that doesn't parse is
//! kept aside as `registry.json.corrupt-<unix time>` before a new one starts, never overwritten.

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

/// The registry under `state_dir`: empty when there is none yet, an error naming the problem when
/// the file can't be read or doesn't parse (the caller says so; nothing is changed).
pub fn read(state_dir: &Path) -> Result<Registry, String> {
    let path = state_dir.join(DIR).join(FILE);
    match std::fs::read(&path) {
        Ok(b) => serde_json::from_slice(&b).map_err(|e| format!("{} doesn't parse ({e}); its homes are not scanned", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Registry::default()),
        Err(e) => Err(format!("{} can't be read ({e}); its homes are not scanned", path.display())),
    }
}

/// [`read`], empty when it fails.
pub fn load(state_dir: &Path) -> Registry {
    read(state_dir).unwrap_or_default()
}

/// Moves a registry file that doesn't parse to `registry.json.corrupt-<unix time>` and warns,
/// so the next write starts empty without destroying what was there.
fn quarantine(dir: &Path, now: u64, why: &str) {
    let from = dir.join(FILE);
    let to = dir.join(format!("{FILE}.corrupt-{now}"));
    match std::fs::rename(&from, &to) {
        Ok(()) => eprintln!("simee: {why}; kept as {} and starting an empty registry", to.display()),
        Err(e) => eprintln!("simee: {why}; couldn't keep it aside ({e})"),
    }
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
    let mut reg = match read(state_dir) {
        Ok(r) => r,
        Err(why) => {
            quarantine(&dir, now, &why);
            Registry::default()
        }
    };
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
        assert!(read(&state).expect_err("corrupt").contains("doesn't parse"));
        assert_eq!(std::fs::read_to_string(state.join(DIR).join(FILE)).expect("still there"), "{not json", "reading changes nothing");
        remember(&state, Kind::AvdHome, &two).expect("starts a new one");
        assert_eq!(load(&state).avd_homes.len(), 1);
        let kept: Vec<_> = std::fs::read_dir(state.join(DIR))
            .expect("dir")
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("registry.json.corrupt-"))
            .collect();
        assert_eq!(kept.len(), 1, "the corrupt file is kept aside");
        assert_eq!(std::fs::read_to_string(kept[0].path()).expect("kept"), "{not json");
        let _ = std::fs::remove_dir_all(&state);
    }
}
