//! Where a heap dump is kept: a record in the layout of the perf store (#664): a directory
//! `records/<device>/<id>/` under the perf root (`$SIMEE_PERF_DIR`, else `~/.simee/perf`) with the
//! artifact and a `manifest.json` of the fields that store's manifests have.
//!
//! This is the one place that knows how. `mem_heap` talks to [`Records`], a few calls, and
//! [`LocalRecords`] answers them until `sim_core::perf::store::Store` is in the tree: switching is
//! `fn store()` in `android_mem.rs` returning an adapter over `Store::records()` (`Records::dir`,
//! `commit`, `get`, `delete`; its retention and permissions then replace [`LocalRecords::room`]'s
//! and [`private_dir`]'s), and `perf_records {kind: "hprof"}` lists what this writes. Until then a
//! manifest written here is not in that store's index, so it isn't listed by it.

use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The most dumps kept per device, and the most bytes they may take together: older ones go to make
/// room (the perf store's own retention replaces this).
pub(super) const KEEP_COUNT: usize = 8;
pub(super) const KEEP_BYTES: u64 = 4 << 30;
/// Free space left on the host's disk after a dump is pulled.
pub(super) const HEADROOM: u64 = 1 << 30;

/// A record's manifest: the perf store's fields.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Manifest {
    pub id: String,
    /// `hprof`.
    pub kind: String,
    pub device: String,
    /// `android`.
    pub platform: String,
    pub app: Option<String>,
    /// When the dump started and ended, milliseconds since the epoch.
    pub t0: i64,
    pub t1: i64,
    pub tool: String,
    pub tool_version: Option<String>,
    pub format: String,
    /// The record directory's size.
    pub bytes: u64,
    /// The artifact's file name in the record's directory.
    pub path: String,
    pub open_with: Option<String>,
    pub summary: Value,
}

/// The calls `mem_heap` makes on a store of records.
pub(crate) trait Records {
    /// A new record id for `device`'s dump started at `t0`, with its (private) directory made.
    fn begin(&self, device: &str, t0: i64) -> io::Result<(String, PathBuf)>;
    /// Makes room for a dump of `incoming` bytes: older dumps of `device` go past the limits, and
    /// the host's disk must keep `HEADROOM` free after it.
    fn room(&self, device: &str, incoming: u64) -> Result<(), String>;
    /// Adds `m`, its artifact already in the directory `begin` made.
    fn commit(&self, m: Manifest) -> io::Result<Manifest>;
    /// The record `id` and the full path of its artifact.
    fn get(&self, id: &str) -> io::Result<Option<(Manifest, PathBuf)>>;
    /// Removes a record `begin` made and `commit` never saw (a dump that failed).
    fn abandon(&self, device: &str, id: &str);
}

/// Whether `id` names a record (and so a directory): letters, digits, `-` and `_`.
pub(crate) fn valid_id(id: &str) -> bool {
    (1..=96).contains(&id.len()) && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// Whether `name` is an artifact: one plain file name.
fn valid_path(name: &str) -> bool {
    (1..=128).contains(&name.len())
        && !name.starts_with('.')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

// Unused where the tests that read it don't build (Windows).
#[cfg(any(not(test), unix))]
/// The perf root: `$SIMEE_PERF_DIR` if it is an absolute path, else `~/.simee/perf` of an absolute `$HOME`.
pub(crate) fn default_root(var: impl Fn(&str) -> Option<String>) -> Option<PathBuf> {
    let absolute = |v: String| Some(PathBuf::from(v)).filter(|p| p.is_absolute());
    var("SIMEE_PERF_DIR").and_then(absolute).or_else(|| var("HOME").and_then(absolute).map(|h| h.join(".simee").join("perf")))
}

/// A directory only its owner can enter (0700 on Unix).
fn private_dir(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(path)?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(path)
    }
}

fn private_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let temp = path.with_extension("json.tmp");
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&temp)?;
        f.write_all(bytes)?;
        f.sync_data()?;
    }
    #[cfg(not(unix))]
    std::fs::write(&temp, bytes)?;
    std::fs::rename(&temp, path)
}

fn dir_bytes(dir: &Path) -> u64 {
    std::fs::read_dir(dir).into_iter().flatten().flatten().filter_map(|e| e.metadata().ok()).map(|m| m.len()).sum()
}

/// Bytes available to a user on the volume holding `path`, `None` where that isn't known.
fn free_bytes(path: &Path) -> Option<u64> {
    #[cfg(unix)]
    {
        let s = rustix::fs::statvfs(path).ok()?;
        Some(s.f_bavail.saturating_mul(s.f_frsize))
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
}

/// Records under `root/records/<device>/<id>/`, as the perf store lays them out (no index file).
pub(crate) struct LocalRecords {
    pub root: PathBuf,
    /// Free space to leave on the disk (`HEADROOM`; tests ask for none, so a full CI disk isn't one).
    pub headroom: u64,
}

impl LocalRecords {
    fn device_dir(&self, device: &str) -> PathBuf {
        self.root.join("records").join(device)
    }

    /// Removes `device`'s oldest records until one of `incoming` bytes fits the count and the bytes kept.
    fn prune(&self, device: &str, incoming: u64) {
        let mut kept = self.of(device);
        let mut total: u64 = kept.iter().map(|(m, _)| m.bytes).sum::<u64>() + incoming;
        // The oldest go until the new one fits the count and the bytes.
        while !kept.is_empty() && (kept.len() >= KEEP_COUNT || total > KEEP_BYTES) {
            let (m, dir) = kept.remove(0);
            total -= m.bytes;
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    /// `device`'s committed records, oldest first.
    fn of(&self, device: &str) -> Vec<(Manifest, PathBuf)> {
        let mut out: Vec<(Manifest, PathBuf)> = std::fs::read_dir(self.device_dir(device))
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| {
                let text = std::fs::read_to_string(e.path().join("manifest.json")).ok()?;
                Some((serde_json::from_str::<Manifest>(&text).ok()?, e.path()))
            })
            .collect();
        out.sort_by(|a, b| a.0.t0.cmp(&b.0.t0).then_with(|| a.0.id.cmp(&b.0.id)));
        out
    }
}

fn bad(msg: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, msg)
}

impl Records for LocalRecords {
    fn begin(&self, device: &str, t0: i64) -> io::Result<(String, PathBuf)> {
        if device.is_empty()
            || !device.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ' '))
            || device.starts_with('.')
        {
            return Err(bad(format!("`{device}` isn't a device name a record can live under")));
        }
        let mut tag = [0u8; 3];
        sim_core::entropy::fill(&mut tag)?;
        let id = format!("hprof-{t0}-{:02x}{:02x}{:02x}", tag[0], tag[1], tag[2]);
        private_dir(&self.root)?;
        private_dir(&self.root.join("records"))?;
        private_dir(&self.device_dir(device))?;
        let dir = self.device_dir(device).join(&id);
        private_dir(&dir)?;
        Ok((id, dir))
    }

    fn room(&self, device: &str, incoming: u64) -> Result<(), String> {
        self.prune(device, incoming);
        if let Some(free) = self.root.ancestors().find_map(free_bytes).filter(|free| *free < incoming.saturating_add(self.headroom)) {
            return Err(format!(
                "the dump is {incoming} bytes and the host has {free} free where simee keeps records ({}): it needs that and {} more; \
                 free some space or set SIMEE_PERF_DIR to a bigger disk",
                self.root.display(),
                self.headroom
            ));
        }
        Ok(())
    }

    fn commit(&self, mut m: Manifest) -> io::Result<Manifest> {
        if !valid_id(&m.id) || !valid_path(&m.path) {
            return Err(bad(format!("`{}`/`{}` isn't a record id and artifact name", m.id, m.path)));
        }
        let dir = self.device_dir(&m.device).join(&m.id);
        let manifest = dir.join("manifest.json");
        m.bytes = dir_bytes(&dir);
        let body = serde_json::to_vec_pretty(&m).map_err(io::Error::other)?;
        m.bytes += body.len() as u64;
        private_file(&manifest, &serde_json::to_vec_pretty(&m).map_err(io::Error::other)?)?;
        Ok(m)
    }

    fn get(&self, id: &str) -> io::Result<Option<(Manifest, PathBuf)>> {
        if !valid_id(id) {
            return Err(bad(format!("`{id}` isn't a record id")));
        }
        for device in std::fs::read_dir(self.root.join("records")).into_iter().flatten().flatten() {
            let dir = device.path().join(id);
            let Ok(text) = std::fs::read_to_string(dir.join("manifest.json")) else { continue };
            let m: Manifest = serde_json::from_str(&text).map_err(|e| bad(format!("{}: {e}", dir.join("manifest.json").display())))?;
            if m.id != id || !valid_path(&m.path) {
                return Err(bad(format!("{} names `{}`/`{}`", dir.join("manifest.json").display(), m.id, m.path)));
            }
            let artifact = dir.join(&m.path);
            return Ok(Some((m, artifact)));
        }
        Ok(None)
    }

    fn abandon(&self, device: &str, id: &str) {
        if valid_id(id) {
            let _ = std::fs::remove_dir_all(self.device_dir(device).join(id));
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn root(tag: &str) -> PathBuf {
        let r = PathBuf::from("/tmp").join(format!("sa-rec-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&r);
        r
    }

    fn keep(store: &LocalRecords, device: &str, t0: i64, bytes: usize) -> Manifest {
        let (id, dir) = store.begin(device, t0).expect("begin");
        std::fs::write(dir.join(format!("{id}.hprof")), vec![7u8; bytes]).expect("artifact");
        store
            .commit(Manifest {
                id: id.clone(),
                kind: "hprof".into(),
                device: device.into(),
                platform: "android".into(),
                app: Some("com.example.app".into()),
                t0,
                t1: t0 + 5,
                tool: "am dumpheap".into(),
                tool_version: None,
                format: "hprof".into(),
                bytes: 0,
                path: format!("{id}.hprof"),
                open_with: Some("android-studio".into()),
                summary: serde_json::json!({"pid": 1}),
            })
            .expect("commit")
    }

    #[test]
    fn the_root_is_the_perf_dir_else_under_home() {
        let env =
            |pairs: Vec<(&'static str, &'static str)>| move |k: &str| pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| (*v).to_owned());
        assert_eq!(default_root(env(vec![("HOME", "/home/u")])), Some(PathBuf::from("/home/u/.simee/perf")));
        assert_eq!(default_root(env(vec![("HOME", "/home/u"), ("SIMEE_PERF_DIR", "/data/perf")])), Some(PathBuf::from("/data/perf")));
        assert_eq!(default_root(env(vec![("HOME", "relative")])), None);
        assert_eq!(default_root(env(vec![("HOME", "/h"), ("SIMEE_PERF_DIR", "relative")])), Some(PathBuf::from("/h/.simee/perf")));
        assert_eq!(default_root(env(vec![])), None);
    }

    #[test]
    fn a_record_is_a_private_directory_with_its_artifact_and_manifest() {
        use std::os::unix::fs::PermissionsExt;
        let r = root("layout");
        let store = LocalRecords { root: r.clone(), headroom: 0 };
        let m = keep(&store, "phone", 1000, 100);
        assert!(m.id.starts_with("hprof-1000-") && valid_id(&m.id));
        let dir = r.join("records/phone").join(&m.id);
        assert!(dir.join("manifest.json").is_file() && dir.join(&m.path).is_file());
        let mode = |p: &Path| std::fs::metadata(p).expect("meta").permissions().mode() & 0o777;
        assert_eq!((mode(&dir), mode(dir.parent().expect("device")), mode(&r)), (0o700, 0o700, 0o700));
        assert_eq!(mode(&dir.join("manifest.json")), 0o600);
        // The size counts the artifact and the manifest; the manifest on disk says so.
        let text = std::fs::read_to_string(dir.join("manifest.json")).expect("manifest");
        let back: Manifest = serde_json::from_str(&text).expect("json");
        assert_eq!(back, m);
        assert!(m.bytes > 100);
        let (got, artifact) = store.get(&m.id).expect("get").expect("found");
        assert_eq!((got, artifact), (m.clone(), dir.join(&m.path)));
        assert_eq!(store.get("hprof-1-aaaaaa").expect("get"), None);
        std::fs::remove_dir_all(r).ok();
    }

    #[test]
    fn ids_and_artifact_names_that_could_leave_the_directory_are_refused() {
        let r = root("paths");
        let store = LocalRecords { root: r.clone(), headroom: 0 };
        for bad in ["../x", "a/b", "", "a b"] {
            assert!(store.get(bad).is_err(), "{bad:?}");
        }
        assert!(store.begin("../x", 1).is_err() && store.begin("", 1).is_err() && store.begin(".hidden", 1).is_err());
        let (id, _) = store.begin("phone", 1).expect("begin");
        let mut m = keep(&store, "phone", 2, 1);
        m.path = "../../escape".into();
        assert!(store.commit(Manifest { id, ..m }).is_err());
        std::fs::remove_dir_all(r).ok();
    }

    #[test]
    fn the_oldest_dumps_go_past_the_count_and_the_bytes() {
        let r = root("retention");
        let store = LocalRecords { root: r.clone(), headroom: 0 };
        let ids: Vec<String> = (0..KEEP_COUNT as i64).map(|t| keep(&store, "phone", 1000 + t, 10).id).collect();
        let other = keep(&store, "tablet", 1, 10).id;
        assert_eq!(store.of("phone").len(), KEEP_COUNT);
        // One more: the oldest of this device goes, nothing of another device's.
        store.prune("phone", 10);
        let left: Vec<String> = store.of("phone").into_iter().map(|(m, _)| m.id).collect();
        assert_eq!(left, ids[1..], "the oldest went");
        assert!(store.get(&other).expect("get").is_some());
        // Bytes: a dump that, with what's kept, passes the cap makes the older ones go first.
        store.prune("phone", KEEP_BYTES - 5);
        assert_eq!(store.of("phone").len(), 0, "everything of the device's went for one this big");
        assert!(store.get(&other).expect("get").is_some());
        std::fs::remove_dir_all(r).ok();
    }

    #[test]
    fn a_dump_the_disk_cant_hold_is_refused_with_where_and_what_to_do() {
        let r = root("space");
        let store = LocalRecords { root: r.clone(), headroom: 0 };
        let e = store.room("phone", u64::MAX / 2).expect_err("no room");
        assert!(e.contains("free where simee keeps records") && e.contains("SIMEE_PERF_DIR"), "{e}");
        assert!(store.room("phone", 1).is_ok());
        // The headroom is kept free too: a dump that fits only by eating it is refused.
        let tight = LocalRecords { root: r.clone(), headroom: u64::MAX / 2 };
        assert!(tight.room("phone", u64::MAX / 4).is_err());
        std::fs::remove_dir_all(r).ok();
    }

    #[test]
    fn an_abandoned_record_is_removed_and_a_committed_one_is_not_confused_with_it() {
        let r = root("abandon");
        let store = LocalRecords { root: r.clone(), headroom: 0 };
        let (id, dir) = store.begin("phone", 5).expect("begin");
        std::fs::write(dir.join("x"), b"partial").expect("write");
        // Not committed: not found.
        assert_eq!(store.get(&id).expect("get"), None);
        store.abandon("phone", &id);
        assert!(!dir.exists());
        store.abandon("phone", "../etc");
        std::fs::remove_dir_all(r).ok();
    }
}
