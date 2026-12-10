//! `reclaim {dedupe: true}` (#2750): files of shut-down iOS simulators that are identical to
//! another device's of the same runtime replaced by APFS clones of one copy, the devices kept.
//! Which files qualify and which copy the others share is `sim_core::device_dedupe`; this module
//! walks each device's `data` directory (never following a symlink, never leaving its volume),
//! hashes the files that share a size, and replaces what a reviewed plan named.
//!
//! Each replacement, after checking again that the device and the devices it shares with are shut
//! down (their `device.plist` and no `launchd_sim`):
//!
//! 1. both files are opened without following a symlink and must still be the plan's (a regular
//!    file, one link, the planned size, on one volume), and compare equal byte for byte, with the
//!    same extended attributes and file flags;
//! 2. the shared copy is cloned (`clonefile(2)` from its open descriptor) to a temporary name
//!    beside the replaced file, which then gets the replaced file's owner, mode and access and
//!    modification times;
//! 3. right before the rename, the replaced file must be unchanged since it was compared (inode,
//!    size, modification and change times); the clone is renamed over it in one step, and read
//!    back against the plan's hash.
//!
//! Anything that doesn't hold leaves that file as it was and says why. A file's birth time is not
//! kept (the clone's is the dedupe's), nor its inode number.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use sim_core::device_dedupe::{self as dd, Candidate, Replacement};
use sim_core::storage::Item;

use crate::storage_trim::Facts;

/// What a dedupe across the selected devices replaces.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Plan {
    pub replacements: Vec<Replacement>,
    /// Each readable device's directory, by UDID.
    pub dirs: BTreeMap<String, PathBuf>,
    /// Each readable device's runtime, by UDID.
    pub runtimes: BTreeMap<String, String>,
    /// The devices that couldn't be read, and why.
    pub unreadable: BTreeMap<String, String>,
}

impl Plan {
    /// What it does to `id`; `None` when `id` neither loses a file nor is a source.
    pub fn summary(&self, id: &str) -> Option<dd::DeviceSummary> {
        dd::summaries(&self.replacements).remove(id)
    }

    pub fn token_lines(&self) -> Vec<String> {
        self.replacements.iter().map(Replacement::token_line).collect()
    }

    pub fn device_json(&self, id: &str) -> Value {
        let s = self.summary(id).unwrap_or_default();
        json!({"runtime": self.runtimes.get(id), "files": s.files, "bytes": s.bytes, "source_of": s.source_of})
    }

    fn data(&self, id: &str) -> Result<PathBuf, String> {
        self.dirs.get(id).map(|d| d.join("data")).ok_or_else(|| format!("device {id} isn't in the plan"))
    }
}

/// What the plan says about the bytes a dedupe frees.
pub(crate) const NOTE: &str = "a dedupe's bytes are the sizes of the files replaced by clones: a copy that already shares its blocks \
     (devices cloned from one golden share every file neither has written since) frees nothing, so the disk freed is at most this";

/// The dedupe of `items` (shut-down simulators): their files read, hashed where another file of
/// the same runtime, volume and size exists, and grouped by content.
pub(crate) fn plan(items: &[&Item]) -> Plan {
    let mut out = Plan::default();
    let mut files: Vec<(Candidate, PathBuf)> = Vec::new();
    for item in items {
        match scan(item) {
            Ok((dir, runtime, found)) => {
                files.extend(found.into_iter().map(|(rel, dev, size, path)| {
                    let device = item.id.clone();
                    (Candidate { device, runtime: runtime.clone(), rel, dev, size, hash: String::new(), meta: String::new() }, path)
                }));
                out.dirs.insert(item.id.clone(), dir);
                out.runtimes.insert(item.id.clone(), runtime);
            }
            Err(e) => {
                out.unreadable.insert(item.id.clone(), e);
            }
        }
    }
    let shared = dd::shared_sizes(files.iter().map(|(c, _)| (c.runtime.clone(), c.dev, c.size)));
    files.retain(|(c, _)| shared.contains(&(c.runtime.clone(), c.dev, c.size)));
    let total = files.len();
    let mut hashed: Vec<Candidate> = Vec::with_capacity(total);
    for (n, (mut c, path)) in files.into_iter().enumerate() {
        if n % 500 == 0 {
            crate::progress::call_progress(&format!("hashing files that share a size ({n} of {total})"));
        }
        // A file that can't be read now, or turns out to be a database, is left alone.
        if let Ok(Some((h, meta))) = fingerprint(&path) {
            (c.hash, c.meta) = (h, meta);
            hashed.push(c);
        }
    }
    out.replacements = dd::plan(&hashed);
    out
}

/// A device's directory, its runtime, and its candidate files: `(rel, st_dev, size, path)`.
type Scanned = (PathBuf, String, Vec<(String, u64, u64, PathBuf)>);

fn scan(item: &Item) -> Result<Scanned, String> {
    let dir = crate::storage_trim::device_dir(item)?;
    let runtime = item.depends_on.clone().ok_or("its runtime isn't known")?;
    let data = dir.join("data");
    crate::storage_trim::require_plain_dir(&dir)?;
    crate::storage_trim::require_plain_dir(&data)?;
    let found = if data.is_dir() { walk(&data)? } else { Vec::new() };
    Ok((dir, runtime, found))
}

/// The candidate files under `data`: a directory on another volume, a symlink and anything that
/// isn't a regular file are skipped (never followed), and so is a directory that can't be read.
#[cfg(unix)]
fn walk(data: &Path) -> Result<Vec<(String, u64, u64, PathBuf)>, String> {
    use std::os::unix::fs::MetadataExt;
    let root = std::fs::symlink_metadata(data).map_err(|e| format!("{}: {e}", data.display()))?;
    let mut out = Vec::new();
    let mut todo = vec![data.to_path_buf()];
    while let Some(dir) = todo.pop() {
        let Ok(read) = std::fs::read_dir(&dir) else { continue };
        for entry in read.flatten() {
            let path = entry.path();
            let Ok(m) = std::fs::symlink_metadata(&path) else { continue };
            if m.dev() != root.dev() {
                continue;
            }
            if m.is_dir() {
                todo.push(path);
                continue;
            }
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if !m.is_file() || !dd::is_candidate(name, m.len(), m.nlink()) {
                continue;
            }
            let Ok(rel) = path.strip_prefix(data) else { continue };
            let Some(rel) = rel.to_str() else { continue };
            out.push((rel.to_owned(), m.dev(), m.len(), path));
        }
    }
    Ok(out)
}

#[cfg(not(unix))]
fn walk(_data: &Path) -> Result<Vec<(String, u64, u64, PathBuf)>, String> {
    Err("a dedupe needs copy-on-write clones: macOS only".into())
}

/// Opens `path` for reading without following a symlink at its last component.
#[cfg(unix)]
fn open_nofollow(path: &Path) -> Result<std::fs::File, String> {
    use std::os::unix::fs::OpenOptionsExt;
    let flags = rustix::fs::OFlags::NOFOLLOW.bits().cast_signed();
    std::fs::OpenOptions::new().read(true).custom_flags(flags).open(path).map_err(|e| format!("{}: {e}", path.display()))
}

/// The content hash of the file at `path` and a digest of what a clone carries besides its bytes
/// (its extended attributes and file flags; empty when it has none); `None` for a SQLite database
/// (by its header).
#[cfg(unix)]
fn fingerprint(path: &Path) -> Result<Option<(String, String)>, String> {
    let f = open_nofollow(path)?;
    let m = f.metadata().map_err(at(path))?;
    let attrs = xattrs(&f).map_err(at(path))?;
    let meta = if attrs.is_empty() && flags(&m) == 0 {
        String::new()
    } else {
        let mut bytes = flags(&m).to_le_bytes().to_vec();
        for (name, value) in &attrs {
            for part in [name, value] {
                bytes.extend((part.len() as u64).to_le_bytes());
                bytes.extend(part);
            }
        }
        sim_core::desktop_fetch::sha256_hex(&bytes[..]).map_err(at(path))?
    };
    Ok(content_hash(f, path)?.map(|h| (h, meta)))
}

#[cfg(not(unix))]
fn fingerprint(_path: &Path) -> Result<Option<(String, String)>, String> {
    Ok(None)
}

/// The content hash of the file at `path`; `None` for a SQLite database (by its header).
#[cfg(unix)]
fn hash(path: &Path) -> Result<Option<String>, String> {
    content_hash(open_nofollow(path)?, path)
}

/// The content hash of `f`, read from where it is; `None` for a SQLite database.
#[cfg(unix)]
fn content_hash(mut f: std::fs::File, path: &Path) -> Result<Option<String>, String> {
    use std::io::Read;
    let mut head = Vec::with_capacity(dd::SQLITE_HEADER.len());
    (&mut f).take(dd::SQLITE_HEADER.len() as u64).read_to_end(&mut head).map_err(|e| format!("{}: {e}", path.display()))?;
    if dd::is_sqlite_header(&head) {
        return Ok(None);
    }
    sim_core::desktop_fetch::sha256_hex(std::io::Cursor::new(head).chain(f)).map(Some).map_err(|e| format!("{}: {e}", path.display()))
}

/// How a copy-on-write clone of an open file is made at a new path: `clonefile` on APFS; tests
/// on file systems without clones copy.
pub(crate) type CloneFn = fn(&std::fs::File, &Path) -> std::io::Result<()>;

/// `clonefile(2)` from an open descriptor: `to` shares `src`'s blocks and carries its mode,
/// flags, ACL and extended attributes.
#[cfg(target_vendor = "apple")]
pub(crate) fn clone_file(src: &std::fs::File, to: &Path) -> std::io::Result<()> {
    rustix::fs::fclonefileat(src, rustix::fs::CWD, to, rustix::fs::CloneFlags::empty()).map_err(std::io::Error::from)
}

/// `FICLONE` into a new file, removed again if the file system can't.
#[cfg(target_os = "linux")]
pub(crate) fn clone_file(src: &std::fs::File, to: &Path) -> std::io::Result<()> {
    let dst = std::fs::File::options().write(true).create_new(true).open(to)?;
    let cloned = rustix::fs::ioctl_ficlone(&dst, src);
    drop(dst);
    if cloned.is_err() {
        let _ = std::fs::remove_file(to);
    }
    cloned.map_err(std::io::Error::from)
}

#[cfg(not(any(target_vendor = "apple", target_os = "linux")))]
pub(crate) fn clone_file(_src: &std::fs::File, _to: &Path) -> std::io::Result<()> {
    Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "copy-on-write clones: macOS and Linux only"))
}

/// How often a run checks again that its devices are shut down, in files replaced.
const RECHECK_EVERY: usize = 200;

/// Replaces the files of `item` that `plan` names with clones of their shared copies, after
/// checking that it and every device it shares with are shut down. The bytes of the files
/// replaced and, when some were left as they were, how many and the first reason; or, when a
/// device isn't shut down, why the run stopped.
pub(crate) fn run(item: &Item, plan: &Plan, facts: &dyn Facts, clone: CloneFn) -> Result<(u64, Option<String>), String> {
    let mine: Vec<&Replacement> = plan.replacements.iter().filter(|r| r.device == item.id).collect();
    let mut devices: Vec<&str> = dd::sources_of(&plan.replacements, &item.id).into_iter().collect();
    devices.push(item.id.as_str());
    let check = || -> Result<(), String> {
        for id in &devices {
            let dir = plan.dirs.get(*id).ok_or_else(|| format!("device {id} isn't in the plan"))?;
            crate::storage_trim::check_shut_down(dir, id, facts)?;
        }
        Ok(())
    };
    let mut replaced = 0u64;
    let mut failed: Vec<String> = Vec::new();
    for (n, r) in mine.iter().enumerate() {
        // A boot started since the last check stops the rest.
        if n % RECHECK_EVERY == 0 {
            check()?;
        }
        let dst = plan.data(&r.device)?.join(&r.rel);
        let src = plan.data(&r.source_device)?.join(&r.source_rel);
        match replace(&src, &dst, r, clone) {
            Ok(()) => replaced += r.size,
            Err(e) => failed.push(e),
        }
    }
    let left = failed.first().map(|first| {
        let n = failed.len();
        let verb = if n == 1 { "was" } else { "were" };
        format!("{n} of its {} files {verb} left as they were (first: {first})", mine.len())
    });
    Ok((replaced, left))
}

/// The extended attributes of an open file, names and values, sorted.
#[cfg(unix)]
fn xattrs(f: &std::fs::File) -> std::io::Result<Vec<(Vec<u8>, Vec<u8>)>> {
    let mut names = vec![0u8; rustix::fs::flistxattr_query(f)?];
    let n = rustix::fs::flistxattr(f, &mut names[..])?;
    names.truncate(n);
    let mut out = Vec::new();
    for name in names.split(|b| *b == 0).filter(|n| !n.is_empty()) {
        let name = std::ffi::CString::new(name).map_err(std::io::Error::other)?;
        let mut value = vec![0u8; rustix::fs::fgetxattr_query(f, name.as_c_str())?];
        let n = rustix::fs::fgetxattr(f, name.as_c_str(), &mut value[..])?;
        value.truncate(n);
        out.push((name.into_bytes(), value));
    }
    out.sort();
    Ok(out)
}

/// The BSD file flags that matter to a replacement: all but `UF_COMPRESSED`, which is how the
/// file system stores the bytes, not what they are.
#[cfg(target_os = "macos")]
fn flags(m: &std::fs::Metadata) -> u32 {
    use std::os::macos::fs::MetadataExt;
    const UF_COMPRESSED: u32 = 0x20;
    m.st_flags() & !UF_COMPRESSED
}

#[cfg(all(unix, not(target_os = "macos")))]
fn flags(_m: &std::fs::Metadata) -> u32 {
    0
}

/// Whether two open files hold the same bytes, read from the start.
#[cfg(unix)]
fn same_bytes(a: &std::fs::File, b: &std::fs::File) -> std::io::Result<bool> {
    use std::io::Read;
    let (mut a, mut b) = (a, b);
    let (mut x, mut y) = (vec![0u8; 1 << 16], vec![0u8; 1 << 16]);
    loop {
        let n = a.read(&mut x)?;
        if n == 0 {
            return Ok(b.read(&mut y[..1])? == 0);
        }
        match b.read_exact(&mut y[..n]) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(false),
            Err(e) => return Err(e),
        }
        if x[..n] != y[..n] {
            return Ok(false);
        }
    }
}

/// A temporary file this run made, removed again unless kept.
#[cfg(unix)]
struct Temp<'a>(Option<&'a Path>);

#[cfg(unix)]
impl Drop for Temp<'_> {
    fn drop(&mut self) {
        if let Some(p) = self.0 {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// What an I/O error on `p` says.
#[cfg(unix)]
fn at(p: &Path) -> impl Fn(std::io::Error) -> String + '_ {
    move |e| format!("{}: {e}", p.display())
}

/// Replaces `dst` with a clone of `src` (see the module's steps).
#[cfg(unix)]
fn replace(src: &Path, dst: &Path, r: &Replacement, clone: CloneFn) -> Result<(), String> {
    use std::os::unix::fs::MetadataExt;
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let before = std::fs::symlink_metadata(dst).map_err(at(dst))?;
    if !before.is_file() || before.nlink() != 1 || before.len() != r.size {
        return Err(format!("{} changed since the plan", dst.display()));
    }
    let s = open_nofollow(src)?;
    let d = open_nofollow(dst)?;
    let sm = s.metadata().map_err(at(src))?;
    let dm = d.metadata().map_err(at(dst))?;
    if !sm.is_file() || sm.len() != r.size || sm.nlink() != 1 {
        return Err(format!("{} changed since the plan", src.display()));
    }
    if (dm.dev(), dm.ino()) != (before.dev(), before.ino()) {
        return Err(format!("{} changed since the plan", dst.display()));
    }
    if sm.dev() != dm.dev() || sm.ino() == dm.ino() {
        return Err(format!("{} and {} aren't two files on one volume", src.display(), dst.display()));
    }
    if !same_bytes(&s, &d).map_err(at(dst))? {
        return Err(format!("{} no longer holds the same bytes as {}", dst.display(), src.display()));
    }
    if xattrs(&s).map_err(at(src))? != xattrs(&d).map_err(at(dst))? {
        return Err(format!("{}'s extended attributes differ from {}'s", dst.display(), src.display()));
    }
    if flags(&sm) != flags(&dm) {
        return Err(format!("{}'s file flags differ from {}'s", dst.display(), src.display()));
    }
    let name = dst.file_name().ok_or_else(|| format!("{} has no file name", dst.display()))?.to_string_lossy();
    let tmp = dst.with_file_name(format!(".{name}.simee-dedupe-{}-{}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed)));
    clone(&s, &tmp).map_err(at(&tmp))?;
    let mut made = Temp(Some(&tmp));
    let t = open_nofollow(&tmp)?;
    let tm = t.metadata().map_err(at(&tmp))?;
    // The replaced file's owner, mode and times; ownership first (it can clear set-id bits).
    if (tm.uid(), tm.gid()) != (dm.uid(), dm.gid()) {
        let (uid, gid) = (rustix::fs::Uid::from_raw(dm.uid()), rustix::fs::Gid::from_raw(dm.gid()));
        rustix::fs::fchown(&t, Some(uid), Some(gid)).map_err(|e| format!("{}: its owner can't be kept: {e}", dst.display()))?;
    }
    let mode = rustix::fs::RawMode::try_from(dm.mode() & 0o7777).map_err(|e| format!("{}: {e}", dst.display()))?;
    rustix::fs::fchmod(&t, rustix::fs::Mode::from_raw_mode(mode)).map_err(|e| format!("{}: {e}", tmp.display()))?;
    let ts = |sec: i64, nsec: i64| rustix::fs::Timespec { tv_sec: sec, tv_nsec: nsec as _ };
    let times = rustix::fs::Timestamps { last_access: ts(dm.atime(), dm.atime_nsec()), last_modification: ts(dm.mtime(), dm.mtime_nsec()) };
    rustix::fs::futimens(&t, &times).map_err(|e| format!("{}: {e}", tmp.display()))?;
    if xattrs(&t).map_err(at(&tmp))? != xattrs(&d).map_err(at(dst))? {
        return Err(format!("the clone of {} didn't carry its extended attributes", src.display()));
    }
    // The shared copy is the one compared (a clone is of its descriptor's inode), and the replaced
    // file must be unchanged since: its inode, size, and modification and change times.
    let stamp = |m: &std::fs::Metadata| (m.dev(), m.ino(), m.len(), m.mtime(), m.mtime_nsec(), m.ctime(), m.ctime_nsec());
    if stamp(&s.metadata().map_err(at(src))?) != stamp(&sm) {
        return Err(format!("{} changed while it was compared", src.display()));
    }
    let now = std::fs::symlink_metadata(dst).map_err(at(dst))?;
    if stamp(&now) != stamp(&dm) {
        return Err(format!("{} changed while it was compared", dst.display()));
    }
    std::fs::rename(&tmp, dst).map_err(at(dst))?;
    made.0 = None;
    let after = std::fs::symlink_metadata(dst).map_err(at(dst))?;
    let kept = after.len() == r.size && after.mode() == dm.mode() && (after.mtime(), after.mtime_nsec()) == (dm.mtime(), dm.mtime_nsec());
    if !kept || hash(dst)?.as_deref() != Some(r.hash.as_str()) {
        return Err(format!("{} was replaced but doesn't read back as planned", dst.display()));
    }
    Ok(())
}

#[cfg(not(unix))]
fn replace(_src: &Path, _dst: &Path, _r: &Replacement, _clone: CloneFn) -> Result<(), String> {
    Err("a dedupe needs copy-on-write clones: macOS only".into())
}

#[cfg(test)]
#[path = "storage_dedupe_tests.rs"]
mod tests;
