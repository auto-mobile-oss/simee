//! In-depth records: `records/<device>/<id>/` holds a capture's artifact (a Perfetto or xctrace
//! trace, an hprof, a memgraph) or a detailed event's data, with its `manifest.json`; and
//! `records/index.jsonl` lists every manifest, one a line, append-only (a deletion appends
//! `{"deleted": id}`). A record links to the series by `device` and `[t0, t1]`.
//!
//! A record's `path` is one plain file name in its directory (letters, digits, `.`, `_`, `-`), checked
//! when it is committed and again when it is read back, so no index line can point outside the
//! directory or carry a shell metacharacter to the program that opens it.
//!
//! Every change to the index holds `records/index.lock` (an OS file lock) while it writes, so two
//! processes adding records never interleave a line, and a prune's rewrite of the index never
//! drops one added meanwhile. A torn last line (a crash mid-append) is skipped on read.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::platform::Platform;

use super::{private_dir, private_file, replace_file, valid_device};

/// The kinds of record the store keeps: capture artifacts, then detailed events, then measurements
/// whose result is the artifact (`ui_updates`: one window of recompositions, its JSON answer, and
/// `mem_report`: a memory tool's report as the tool printed it, #686).
pub const KINDS: &[&str] =
    &["trace", "hprof", "memgraph", "mem_report", "long_frames", "hang", "app_death", "audit", "budget_breach", "ui_updates"];

/// What one record is.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Manifest {
    pub id: String,
    /// One of [`KINDS`].
    pub kind: String,
    pub device: String,
    pub platform: Platform,
    /// The app's bundle id or package, when the record is about one.
    #[serde(default)]
    pub app: Option<String>,
    /// The span the record covers, Unix ms.
    pub t0: i64,
    pub t1: i64,
    /// What made it (`perfetto`, `xctrace`, `simee`) and its version.
    pub tool: String,
    #[serde(default)]
    pub tool_version: Option<String>,
    /// The artifact's format (`perfetto-trace`, `xctrace`, `hprof`, `memgraph`, `json`).
    pub format: String,
    /// The record directory's size.
    #[serde(default)]
    pub bytes: u64,
    /// The artifact's file name in the record's directory ([`valid_path`]).
    pub path: String,
    /// What opens it (`perfetto`, `instruments`, `xcode`, `android-studio`); the host's default
    /// app when unset.
    #[serde(default)]
    pub open_with: Option<String>,
    /// What it found, in brief (counts, the worst frame, the app's exit reason).
    #[serde(default)]
    pub summary: Value,
}

/// Which records a listing returns.
#[derive(Clone, Debug, Default)]
pub struct Filter<'a> {
    pub device: Option<&'a str>,
    pub kind: Option<&'a str>,
    pub app: Option<&'a str>,
    /// Records overlapping `[from, to]`, Unix ms.
    pub from: Option<i64>,
    pub to: Option<i64>,
}

impl Filter<'_> {
    fn keeps(&self, m: &Manifest) -> bool {
        self.device.is_none_or(|d| m.device == d)
            && self.kind.is_none_or(|k| m.kind == k)
            && self.app.is_none_or(|a| m.app.as_deref() == Some(a))
            && self.from.is_none_or(|f| m.t1 >= f)
            && self.to.is_none_or(|t| m.t0 <= t)
    }
}

/// The records directory.
#[derive(Clone, Debug)]
pub struct Records {
    root: PathBuf,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Line {
    Deleted { deleted: String },
    Record(Box<Manifest>),
}

fn invalid(msg: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, msg)
}

/// Whether `id` names a record (and so a directory): letters, digits, `-` and `_`.
pub fn valid_id(id: &str) -> bool {
    (1..=96).contains(&id.len()) && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// Whether `name` is a record's artifact: one file name of letters, digits, `.`, `_` and `-`, not
/// starting with `.`, at most 128 bytes.
pub fn valid_path(name: &str) -> bool {
    (1..=128).contains(&name.len())
        && !name.starts_with('.')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

fn dir_bytes(dir: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(dir) else { return 0 };
    entries
        .filter_map(|e| e.ok())
        .map(|e| match e.file_type() {
            Ok(t) if t.is_dir() => dir_bytes(&e.path()),
            _ => e.metadata().map(|m| m.len()).unwrap_or(0),
        })
        .sum()
}

impl Records {
    pub fn new(root: impl Into<PathBuf>) -> Records {
        Records { root: root.into() }
    }

    fn lock(&self) -> io::Result<File> {
        private_dir(&self.root)?;
        let f = private_file().write(true).create(true).truncate(false).open(self.root.join("index.lock"))?;
        f.lock()?;
        Ok(f)
    }

    fn index(&self) -> PathBuf {
        self.root.join("index.jsonl")
    }

    /// A new record id: its kind, its start and 6 random hex digits.
    pub fn new_id(kind: &str, t0: i64) -> String {
        let tag = crate::entropy::hex(3).unwrap_or_else(|_| format!("{:06x}", std::process::id() & 0xFF_FFFF));
        let kind: String = kind.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
        format!("{kind}-{t0}-{tag}")
    }

    /// The directory of `device`'s record `id`, where its artifact is written before [`Records::commit`]
    /// (made, private, by [`Records::create_dir`]).
    pub fn dir(&self, device: &str, id: &str) -> io::Result<PathBuf> {
        if !valid_device(device) || !valid_id(id) {
            return Err(invalid(format!("`{device}`/`{id}` isn't a record's device and id")));
        }
        Ok(self.root.join(device).join(id))
    }

    /// Makes the (private) directory of `device`'s record `id` and returns it.
    pub fn create_dir(&self, device: &str, id: &str) -> io::Result<PathBuf> {
        let dir = self.dir(device, id)?;
        private_dir(&self.root)?;
        private_dir(&self.root.join(device))?;
        private_dir(&dir)?;
        Ok(dir)
    }

    /// Adds `m` (its artifact already in [`Records::dir`]): sizes the directory, writes
    /// `manifest.json` and appends the manifest to the index.
    pub fn commit(&self, m: Manifest) -> io::Result<Manifest> {
        self.commit_within(m, u64::MAX)
    }

    /// [`Records::commit`], refused (`InvalidInput`, before the manifest or the index is written)
    /// when the record's directory, its manifest included, is over `budget` bytes: a record the
    /// retention would delete the moment it was added.
    pub fn commit_within(&self, mut m: Manifest, budget: u64) -> io::Result<Manifest> {
        if !KINDS.contains(&m.kind.as_str()) {
            return Err(invalid(format!("`{}` isn't a record kind ({})", m.kind, KINDS.join(", "))));
        }
        if m.t1 < m.t0 {
            return Err(invalid(format!("record {} ends ({}) before it starts ({})", m.id, m.t1, m.t0)));
        }
        if !valid_path(&m.path) {
            return Err(invalid(format!(
                "a record's path is one file name in its directory (letters, digits, `.`, `_`, `-`), not `{}`",
                m.path
            )));
        }
        let dir = self.create_dir(&m.device, &m.id)?;
        let manifest = dir.join("manifest.json");
        let _ = fs::remove_file(&manifest);
        m.bytes = dir_bytes(&dir);
        let body = serde_json::to_vec_pretty(&m).map_err(io::Error::other)?;
        m.bytes += body.len() as u64;
        if m.bytes > budget {
            return Err(invalid(format!(
                "record {} is {} bytes, over the {budget} bytes the records may take (`records_gb` in perf_retention): \
                 it would be deleted as soon as it was added",
                m.id, m.bytes
            )));
        }
        replace_file(&manifest, &serde_json::to_vec_pretty(&m).map_err(io::Error::other)?)?;
        let line = serde_json::to_string(&m).map_err(io::Error::other)?;
        let _lock = self.lock()?;
        let mut f = private_file().create(true).append(true).open(self.index())?;
        f.write_all(format!("{line}\n").as_bytes())?;
        f.sync_data()?;
        Ok(m)
    }

    /// Every record, oldest first by `t0`, as the index has them now.
    pub fn all(&self) -> io::Result<Vec<Manifest>> {
        let text = match fs::read_to_string(self.index()) {
            Ok(t) => t,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        // By id: a later line replaces or deletes an earlier one.
        let mut by_id: HashMap<String, Manifest> = HashMap::new();
        for line in text.lines() {
            match serde_json::from_str::<Line>(line) {
                Ok(Line::Deleted { deleted }) => {
                    by_id.remove(&deleted);
                }
                // A line whose path isn't a plain file name was never written by `commit`.
                Ok(Line::Record(m)) if valid_path(&m.path) => {
                    by_id.insert(m.id.clone(), *m);
                }
                Ok(Line::Record(_)) | Err(_) => {}
            }
        }
        let mut out: Vec<Manifest> = by_id.into_values().collect();
        out.sort_by(|a, b| (a.t0, &a.id).cmp(&(b.t0, &b.id)));
        Ok(out)
    }

    /// The records `f` keeps.
    pub fn list(&self, f: &Filter<'_>) -> io::Result<Vec<Manifest>> {
        Ok(self.all()?.into_iter().filter(|m| f.keeps(m)).collect())
    }

    pub fn get(&self, id: &str) -> io::Result<Option<Manifest>> {
        Ok(self.all()?.into_iter().find(|m| m.id == id))
    }

    /// The artifact's full path.
    pub fn artifact(&self, m: &Manifest) -> io::Result<PathBuf> {
        if !valid_path(&m.path) {
            return Err(invalid(format!("record {}'s path `{}` isn't a plain file name", m.id, m.path)));
        }
        Ok(self.dir(&m.device, &m.id)?.join(&m.path))
    }

    /// Deletes record `id` (its directory, then its index entry); `None` when there is none.
    pub fn delete(&self, id: &str) -> io::Result<Option<Manifest>> {
        let Some(m) = self.get(id)? else { return Ok(None) };
        self.remove(&m)?;
        Ok(Some(m))
    }

    fn remove(&self, m: &Manifest) -> io::Result<()> {
        match fs::remove_dir_all(self.dir(&m.device, &m.id)?) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        let _lock = self.lock()?;
        let mut f = private_file().create(true).append(true).open(self.index())?;
        f.write_all(format!("{}\n", serde_json::json!({"deleted": m.id})).as_bytes())?;
        f.sync_data()
    }

    /// Deletes records that ended before `before` (Unix ms), then the oldest until the rest fit in
    /// `budget` bytes, and rewrites the index without them. Returns how many went and their bytes.
    pub fn prune(&self, before: i64, budget: u64) -> io::Result<(u64, u64)> {
        let all = self.all()?;
        if all.is_empty() {
            return Ok((0, 0));
        }
        let mut total: u64 = all.iter().map(|m| m.bytes).sum();
        let mut by_end = all.clone();
        by_end.sort_by_key(|m| m.t1);
        let mut gone = Vec::new();
        for m in by_end {
            if m.t1 < before || total > budget {
                total -= m.bytes;
                gone.push(m);
            }
        }
        if gone.is_empty() {
            return Ok((0, 0));
        }
        for m in &gone {
            match fs::remove_dir_all(self.dir(&m.device, &m.id)?) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
        }
        // Rewrite under the lock from what the index holds then, so a record added since stays.
        let _lock = self.lock()?;
        let kept: Vec<Manifest> = self.all()?.into_iter().filter(|m| !gone.iter().any(|g| g.id == m.id)).collect();
        let mut text = String::new();
        for m in &kept {
            text.push_str(&serde_json::to_string(m).map_err(io::Error::other)?);
            text.push('\n');
        }
        replace_file(&self.index(), text.as_bytes())?;
        Ok((gone.len() as u64, gone.iter().map(|m| m.bytes).sum()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> Records {
        let dir = std::env::temp_dir().join(format!("simee-records-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        Records::new(dir)
    }

    /// A record with an artifact of `size` bytes.
    pub(crate) fn add(r: &Records, device: &str, kind: &str, t0: i64, t1: i64, size: usize) -> Manifest {
        let id = Records::new_id(kind, t0);
        let dir = r.create_dir(device, &id).expect("dir");
        fs::write(dir.join("trace.perfetto-trace"), vec![0u8; size]).expect("artifact");
        r.commit(Manifest {
            id,
            kind: kind.into(),
            device: device.into(),
            platform: Platform::Android,
            app: Some("com.example".into()),
            t0,
            t1,
            tool: "perfetto".into(),
            tool_version: Some("v49".into()),
            format: "perfetto-trace".into(),
            bytes: 0,
            path: "trace.perfetto-trace".into(),
            open_with: Some("perfetto".into()),
            summary: serde_json::json!({"long_frames": 3}),
        })
        .expect("commit")
    }

    #[test]
    fn records_are_listed_filtered_and_deleted() {
        let r = temp("list");
        let a = add(&r, "pixel", "trace", 1_000, 2_000, 100);
        let b = add(&r, "pixel", "hang", 5_000, 5_500, 10);
        let c = add(&r, "iphone", "trace", 3_000, 4_000, 10);
        assert!(a.bytes >= 100, "the artifact and the manifest: {}", a.bytes);
        let dir = r.dir("pixel", &a.id).expect("dir");
        let on_disk: Manifest = serde_json::from_slice(&fs::read(dir.join("manifest.json")).expect("manifest")).expect("json");
        assert_eq!(on_disk, a);
        let ids = |f: Filter<'_>| r.list(&f).expect("list").into_iter().map(|m| m.id).collect::<Vec<_>>();
        assert_eq!(ids(Filter::default()), [a.id.clone(), c.id.clone(), b.id.clone()]);
        assert_eq!(ids(Filter { device: Some("pixel"), ..Filter::default() }), [a.id.clone(), b.id.clone()]);
        assert_eq!(ids(Filter { kind: Some("trace"), ..Filter::default() }), [a.id.clone(), c.id.clone()]);
        assert_eq!(ids(Filter { from: Some(1_900), to: Some(3_100), ..Filter::default() }), [a.id.clone(), c.id.clone()]);
        assert_eq!(ids(Filter { app: Some("other"), ..Filter::default() }), Vec::<String>::new());
        assert_eq!(r.artifact(&a).expect("artifact"), dir.join("trace.perfetto-trace"));
        assert_eq!(r.delete(&a.id).expect("delete"), Some(a.clone()));
        assert!(!dir.exists());
        assert_eq!(r.delete(&a.id).expect("again"), None);
        assert_eq!(r.get(&b.id).expect("get"), Some(b));
        // A torn last line is skipped.
        let mut f = fs::OpenOptions::new().append(true).open(r.index()).expect("index");
        f.write_all(b"{\"id\":\"half").expect("torn");
        assert_eq!(r.all().expect("all").len(), 2);
        let _ = fs::remove_dir_all(&r.root);
    }

    #[test]
    fn bad_records_are_refused() {
        let r = temp("bad");
        let mut m = add(&r, "pixel", "trace", 1, 2, 1);
        m.kind = "nonsense".into();
        assert!(r.commit(m.clone()).is_err());
        m.kind = "trace".into();
        for bad in ["../../escape", "a/b", "x & calc", ".hidden", "a^b|c"] {
            m.path = bad.into();
            assert!(r.commit(m.clone()).is_err(), "{bad}");
            assert!(r.artifact(&m).is_err(), "{bad}");
        }
        m.path = "trace.perfetto-trace".into();
        m.t1 = 0;
        assert!(r.commit(m).is_err());
        assert!(r.dir("pixel", "../x").is_err() && r.dir("..", "x").is_err());
        let _ = fs::remove_dir_all(&r.root);
    }

    #[test]
    fn pruning_by_age_then_by_bytes() {
        let r = temp("prune");
        let old = add(&r, "pixel", "trace", 0, 10, 1_000);
        let mid = add(&r, "pixel", "trace", 100, 200, 1_000);
        let new = add(&r, "pixel", "trace", 300, 400, 1_000);
        // By age: what ended before 50.
        let (n, bytes) = r.prune(50, u64::MAX).expect("age");
        assert_eq!((n, bytes), (1, old.bytes));
        assert!(!r.dir("pixel", &old.id).expect("dir").exists());
        // By bytes: room for one, so the older goes.
        let (n, _) = r.prune(0, new.bytes).expect("bytes");
        assert_eq!(n, 1);
        assert_eq!(r.all().expect("all"), std::slice::from_ref(&new));
        assert!(!r.dir("pixel", &mid.id).expect("dir").exists());
        assert_eq!(r.prune(0, u64::MAX).expect("nothing"), (0, 0));
        let _ = fs::remove_dir_all(&r.root);
    }
}
