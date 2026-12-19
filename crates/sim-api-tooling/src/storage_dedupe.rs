//! `reclaim {dedupe: true}` (#2750): files of shut-down iOS simulators that are identical to
//! another device's of the same runtime replaced by APFS clones of one copy, the devices kept.
//! Which files qualify and which copy the others share is `sim_core::device_dedupe`; this module
//! walks each device's `data` directory (never following a symlink, never leaving its volume),
//! hashes the files that share a size, and replaces what a reviewed plan named.
//!
//! Before each replacement the run checks again that the device and the devices it shares with
//! are shut down: their `device.plist` before every file (read again only when the file changed),
//! and that no `launchd_sim` runs for them at the first file and then at most once a second. The
//! first check that fails stops the device's run; the files already replaced stay replaced and
//! are reported with the reason. Then, for each file:
//!
//! 1. both files are opened without following a symlink and must still be the plan's (a regular
//!    file, one link, the planned size, on one volume), and compare equal byte for byte, with the
//!    same extended attributes and file flags;
//! 2. the shared copy is cloned (`clonefile(2)` from its open descriptor) to a temporary name
//!    beside the replaced file, which then gets the replaced file's owner, mode and access and
//!    modification times;
//! 3. right before the swap, the replaced file must be unchanged since it was compared (inode,
//!    size, modification and change times); the clone and the file then swap names in one step
//!    (`renameatx_np(RENAME_SWAP)`, `renameat2(RENAME_EXCHANGE)` on Linux), the file, now under
//!    the temporary name, must still be as it was compared (a write that landed before the swap
//!    is never lost: the two swap back), the clone is read back against the plan's hash (or the
//!    two swap back), and the file is removed.
//!
//! Anything that doesn't hold leaves that file as it was and says why. A file's birth time is not
//! kept (the clone's is the dedupe's), nor its inode number.
//!
//! A run that dies between the clone and the removal leaves a hidden temporary file
//! (`.<name>.simee-dedupe-<pid>-<seq>`, [`dd::temp_name`]) holding bytes the device already has.
//! The plan's walk and each run remove those whose name is exactly that pattern, whose process is
//! gone and whose bytes are the file beside it's; the plan counts them per device
//! (`temps_removed`) and names the ones it kept (`temps_kept`). When a swap back fails, the
//! original is renamed to `.<name>.simee-dedupe-original-<pid>-<seq>` (`kept_name`), which no
//! sweep matches, and the device's result names it.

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
    /// Per device, the temporary files a dead run left that the walk removed.
    pub swept: BTreeMap<String, usize>,
    /// Per device, the temporary files a dead run left that the walk kept: their bytes aren't the
    /// file beside them's, or there is no such file.
    pub temps_kept: BTreeMap<String, Vec<PathBuf>>,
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
        let mut v = json!({"runtime": self.runtimes.get(id), "files": s.files, "bytes": s.bytes, "source_of": s.source_of});
        if let Some(n) = self.swept.get(id).filter(|n| **n > 0) {
            v["temps_removed"] = json!(n);
        }
        if let Some(kept) = self.temps_kept.get(id).filter(|k| !k.is_empty()) {
            v["temps_kept"] = json!(kept.iter().map(|p| p.display().to_string()).collect::<Vec<_>>());
        }
        v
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
            Ok((dir, runtime, found, swept)) => {
                out.swept.insert(item.id.clone(), swept.removed);
                out.temps_kept.insert(item.id.clone(), swept.kept);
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

/// A candidate file found by the walk: `(rel, st_dev, size, path)`.
type Found = (String, u64, u64, PathBuf);

/// A device's directory, its runtime, its candidate files and what the walk did with the temporary
/// files of a dead run.
type Scanned = (PathBuf, String, Vec<Found>, Swept);

/// The temporary files of a dead run a walk or a sweep met: how many it removed, and the ones it
/// kept.
#[derive(Debug, Default)]
struct Swept {
    removed: usize,
    kept: Vec<PathBuf>,
}

impl Swept {
    /// Removes the temporary file at `path` (named `name`, lstat `m`) when [`stale_temp`] says a
    /// dead run left it with the bytes of the file beside it; keeps it otherwise when its run is
    /// gone. A live run's is left alone and not counted.
    #[cfg(unix)]
    fn temp(&mut self, path: &Path, name: &str, m: &std::fs::Metadata) {
        match stale_temp(path, name, m) {
            Some(true) => self.removed += usize::from(std::fs::remove_file(path).is_ok()),
            Some(false) => self.kept.push(path.to_path_buf()),
            None => {}
        }
    }
}

fn scan(item: &Item) -> Result<Scanned, String> {
    let dir = crate::storage_trim::device_dir(item)?;
    let runtime = item.depends_on.clone().ok_or("its runtime isn't known")?;
    let data = dir.join("data");
    crate::storage_trim::require_plain_dir(&dir)?;
    crate::storage_trim::require_plain_dir(&data)?;
    let (found, swept) = if data.is_dir() { walk(&data)? } else { (Vec::new(), Swept::default()) };
    Ok((dir, runtime, found, swept))
}

/// The candidate files under `data`: a directory on another volume, a symlink and anything that
/// isn't a regular file are skipped (never followed), and so is a directory that can't be read.
/// A dead run's temporary file is removed or kept ([`Swept::temp`]); a live run's is skipped.
#[cfg(unix)]
fn walk(data: &Path) -> Result<(Vec<Found>, Swept), String> {
    use std::os::unix::fs::MetadataExt;
    let root = std::fs::symlink_metadata(data).map_err(|e| format!("{}: {e}", data.display()))?;
    let mut out = Vec::new();
    let mut swept = Swept::default();
    let mut todo = vec![data.to_path_buf()];
    while let Some(dir) = todo.pop() {
        let Ok(read) = std::fs::read_dir(&dir) else { continue };
        for entry in read.flatten() {
            let path = entry.path();
            let Ok(m) = std::fs::symlink_metadata(&path) else { continue };
            // Only a directory's volume is compared with the root's: on overlayfs over layers on more
            // than one file system a directory reports the overlay's `st_dev` and a file its layer's, so
            // comparing a file's would skip every file. Files keep their own `st_dev` in the plan.
            if m.is_dir() && m.dev() != root.dev() {
                continue;
            }
            if m.is_dir() {
                todo.push(path);
                continue;
            }
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if dd::temp_pid(name).is_some() {
                swept.temp(&path, name, &m);
                continue;
            }
            if !m.is_file() || !dd::is_candidate(name, m.len(), m.nlink()) {
                continue;
            }
            let Ok(rel) = path.strip_prefix(data) else { continue };
            let Some(rel) = rel.to_str() else { continue };
            out.push((rel.to_owned(), m.dev(), m.len(), path));
        }
    }
    Ok((out, swept))
}

#[cfg(not(unix))]
fn walk(_data: &Path) -> Result<(Vec<Found>, Swept), String> {
    Err("a dedupe needs copy-on-write clones: macOS only".into())
}

/// Whether the file at `path` (named `name`, lstat `m`) is a temporary file a run that is gone
/// left: its name is exactly [`dd::temp_name`]'s, it is a regular file with one link, and no
/// process has its pid; `None` when it isn't. Then `Some(true)` when it may be removed: the file
/// beside it whose name it carries holds the same bytes (what a crash between the swap and the
/// removal leaves), and `Some(false)` when it must be kept (its bytes differ, or that file is gone).
#[cfg(unix)]
fn stale_temp(path: &Path, name: &str, m: &std::fs::Metadata) -> Option<bool> {
    use std::os::unix::fs::MetadataExt;
    if !(m.is_file() && m.nlink() == 1 && dd::temp_pid(name).is_some_and(|pid| !sim_api_core::process::alive(pid))) {
        return None;
    }
    let same = || -> std::io::Result<bool> {
        let base = temp_base(name).ok_or_else(|| std::io::Error::other("not a temporary name"))?;
        let (t, f) = (
            open_nofollow(path).map_err(std::io::Error::other)?,
            open_nofollow(&path.with_file_name(base)).map_err(std::io::Error::other)?,
        );
        let (tm, fm) = (t.metadata()?, f.metadata()?);
        Ok(fm.is_file() && fm.dev() == tm.dev() && (fm.ino() == tm.ino() || (fm.len() == tm.len() && same_bytes(&t, &f)?)))
    };
    Some(same().unwrap_or(false))
}

/// The name of the file a [`dd::temp_name`] stands beside: `.<name>.simee-dedupe-<pid>-<seq>`
/// without its dot and tag.
#[cfg(unix)]
fn temp_base(temp: &str) -> Option<&str> {
    dd::temp_pid(temp)?;
    let (base, _) = temp.strip_prefix('.')?.rsplit_once(".simee-dedupe-")?;
    Some(base)
}

/// The name the original of `name` is kept under when the swap back fails: hidden, beside it, and
/// never a [`dd::temp_name`], so no sweep removes it.
#[cfg(unix)]
fn kept_name(name: &str, pid: u32, seq: u64) -> String {
    format!(".{name}.simee-dedupe-original-{pid}-{seq}")
}

/// Removes the temporary files of a dead run directly in `dir` (not below it) that hold the bytes
/// of the file beside them.
#[cfg(unix)]
fn sweep(dir: &Path) -> Swept {
    let mut swept = Swept::default();
    let Ok(read) = std::fs::read_dir(dir) else { return swept };
    for entry in read.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let path = entry.path();
        if dd::temp_pid(name).is_some()
            && let Ok(m) = std::fs::symlink_metadata(&path)
        {
            swept.temp(&path, name, &m);
        }
    }
    swept
}

#[cfg(not(unix))]
fn sweep(_dir: &Path) -> Swept {
    Swept::default()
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

/// How often at most a run asks `ps` again whether a `launchd_sim` runs for its devices; their
/// `device.plist` is read before every file.
const PS_EVERY: std::time::Duration = std::time::Duration::from_secs(1);

/// What identifies one version of a `device.plist`: volume, inode, size and modification time.
type PlistStamp = (u64, u64, u64, i64, i64);

/// The shut-down check a run makes before every file, over the device and its sources.
struct Guard<'a> {
    devices: Vec<(&'a str, &'a Path)>,
    facts: &'a dyn Facts,
    /// Each device's `device.plist` as it was when it last said shut down: read again only when it
    /// changed (CoreSimulator writes it anew when a boot starts).
    seen: BTreeMap<&'a str, PlistStamp>,
    /// When `ps` was last asked.
    ps_at: Option<std::time::Instant>,
}

impl<'a> Guard<'a> {
    fn new(plan: &'a Plan, ids: &std::collections::BTreeSet<&'a str>, facts: &'a dyn Facts) -> Result<Self, String> {
        let devices = ids
            .iter()
            .map(|id| plan.dirs.get(*id).map(|d| (*id, d.as_path())).ok_or_else(|| format!("device {id} isn't in the plan")))
            .collect::<Result<_, _>>()?;
        Ok(Self { devices, facts, seen: BTreeMap::new(), ps_at: None })
    }

    fn check(&mut self) -> Result<(), String> {
        use sim_core::hostfs::MetadataExt;
        for &(id, dir) in &self.devices {
            // Stamped before it is read: a plist written in between is read again next time.
            let stamp = std::fs::metadata(dir.join("device.plist")).ok().map(|m| (m.dev(), m.ino(), m.size(), m.mtime(), m.mtime_nsec()));
            if stamp.is_some() && stamp.as_ref() == self.seen.get(id) {
                continue;
            }
            self.seen.remove(id);
            crate::storage_trim::check_state(dir, id)?;
            if let Some(stamp) = stamp {
                self.seen.insert(id, stamp);
            }
        }
        if self.ps_at.is_none_or(|t| t.elapsed() >= PS_EVERY) {
            for &(id, _) in &self.devices {
                crate::storage_trim::check_not_running(id, self.facts)?;
            }
            self.ps_at = Some(std::time::Instant::now());
        }
        Ok(())
    }
}

/// What a run did to one device.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Outcome {
    /// The files replaced by clones, and their bytes.
    pub files: usize,
    pub bytes: u64,
    /// When files were left as they were: how many, and the first reason.
    pub left: Option<String>,
    /// When the device or a source was found booting partway: where the run stopped and why (the
    /// files it hadn't reached were kept as they were).
    pub stopped: Option<String>,
    /// The originals kept under another name because swapping them back failed.
    pub kept: Vec<PathBuf>,
}

impl Outcome {
    /// What the result's `reason` says: why it stopped, what was left, then where originals were
    /// kept.
    pub fn reason(&self) -> Option<String> {
        let kept = (!self.kept.is_empty()).then(|| {
            let paths: Vec<String> = self.kept.iter().map(|p| p.display().to_string()).collect();
            format!("swapping back failed, the originals are kept at: {}", paths.join(", "))
        });
        let parts: Vec<&str> = self.stopped.iter().chain(&self.left).chain(&kept).map(String::as_str).collect();
        (!parts.is_empty()).then(|| parts.join("; "))
    }
}

/// Why one file was left as it was, and where its original is when it no longer has its name.
#[derive(Debug)]
struct Left {
    why: String,
    kept: Option<PathBuf>,
}

impl From<String> for Left {
    fn from(why: String) -> Self {
        Self { why, kept: None }
    }
}

/// Replaces the files of `item` that `plan` names with clones of their shared copies, checking
/// before each that it and every device it shares with are shut down ([`Guard`]). `Err` when the
/// first check fails (nothing replaced) or nothing was replaced before a later one did.
pub(crate) fn run(item: &Item, plan: &Plan, facts: &dyn Facts, clone: CloneFn) -> Result<Outcome, String> {
    let mine: Vec<&Replacement> = plan.replacements.iter().filter(|r| r.device == item.id).collect();
    let mut ids = dd::sources_of(&plan.replacements, &item.id);
    ids.insert(item.id.as_str());
    let mut guard = Guard::new(plan, &ids, facts)?;
    guard.check()?;
    // A dead run's temporary files beside the files this one replaces.
    let parents: std::collections::BTreeSet<PathBuf> =
        mine.iter().filter_map(|r| Some(plan.data(&r.device).ok()?.join(&r.rel).parent()?.to_path_buf())).collect();
    for dir in &parents {
        sweep(dir);
    }
    let mut out = Outcome::default();
    let mut failed: Vec<String> = Vec::new();
    for (n, r) in mine.iter().enumerate() {
        // A boot started since the last check stops the rest.
        if n > 0
            && let Err(e) = guard.check()
        {
            if out.files == 0 {
                return Err(e);
            }
            let why = e.strip_suffix(": kept").unwrap_or(&e);
            let total = mine.len();
            out.stopped = Some(format!("stopped after {n} of its {total} files, the other {} kept as they were: {why}", total - n));
            break;
        }
        let dst = plan.data(&r.device)?.join(&r.rel);
        let src = plan.data(&r.source_device)?.join(&r.source_rel);
        match replace(&src, &dst, r, clone) {
            Ok(()) => {
                out.files += 1;
                out.bytes += r.size;
            }
            Err(e) => {
                out.kept.extend(e.kept);
                failed.push(e.why);
            }
        }
    }
    out.left = failed.first().map(|first| {
        let n = failed.len();
        let verb = if n == 1 { "was" } else { "were" };
        format!("{n} of its {} files {verb} left as they were (first: {first})", mine.len())
    });
    Ok(out)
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

/// A temporary name this run made, removed when the replacement is done: the clone, or after the
/// swap the replaced file. Disarmed (`None`) when it holds an original that must be kept.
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
fn replace(src: &Path, dst: &Path, r: &Replacement, clone: CloneFn) -> Result<(), Left> {
    use std::os::unix::fs::MetadataExt;
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let before = std::fs::symlink_metadata(dst).map_err(at(dst))?;
    if !before.is_file() || before.nlink() != 1 || before.len() != r.size {
        return Err(format!("{} changed since the plan", dst.display()).into());
    }
    let s = open_nofollow(src)?;
    let d = open_nofollow(dst)?;
    let sm = s.metadata().map_err(at(src))?;
    let dm = d.metadata().map_err(at(dst))?;
    if !sm.is_file() || sm.len() != r.size || sm.nlink() != 1 {
        return Err(format!("{} changed since the plan", src.display()).into());
    }
    if (dm.dev(), dm.ino()) != (before.dev(), before.ino()) {
        return Err(format!("{} changed since the plan", dst.display()).into());
    }
    if sm.dev() != dm.dev() || sm.ino() == dm.ino() {
        return Err(format!("{} and {} aren't two files on one volume", src.display(), dst.display()).into());
    }
    if !same_bytes(&s, &d).map_err(at(dst))? {
        return Err(format!("{} no longer holds the same bytes as {}", dst.display(), src.display()).into());
    }
    if xattrs(&s).map_err(at(src))? != xattrs(&d).map_err(at(dst))? {
        return Err(format!("{}'s extended attributes differ from {}'s", dst.display(), src.display()).into());
    }
    if flags(&sm) != flags(&dm) {
        return Err(format!("{}'s file flags differ from {}'s", dst.display(), src.display()).into());
    }
    let name = dst.file_name().ok_or_else(|| format!("{} has no file name", dst.display()))?.to_string_lossy();
    let (pid, seq) = (std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed));
    let tmp = dst.with_file_name(dd::temp_name(&name, pid, seq));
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
        return Err(format!("the clone of {} didn't carry its extended attributes", src.display()).into());
    }
    // The shared copy is the one compared (a clone is of its descriptor's inode), and the replaced
    // file must be unchanged since: its inode, size, and modification and change times.
    let stamp = |m: &std::fs::Metadata| (m.dev(), m.ino(), m.len(), m.mtime(), m.mtime_nsec(), m.ctime(), m.ctime_nsec());
    if stamp(&s.metadata().map_err(at(src))?) != stamp(&sm) {
        return Err(format!("{} changed while it was compared", src.display()).into());
    }
    let now = std::fs::symlink_metadata(dst).map_err(at(dst))?;
    if stamp(&now) != stamp(&dm) {
        return Err(format!("{} changed while it was compared", dst.display()).into());
    }
    // The clone takes the file's name and the file the temporary one, in one step. The file must
    // still be as it was compared (a rename changes only its change time): a write that landed
    // after the stamp above swaps the two back, so it is never lost. From here every failure swaps
    // back; `made` then removes whichever is under the temporary name.
    swap(&tmp, dst).map_err(at(dst))?;
    let Err(why) = verify(&tmp, dst, &dm, r, src) else { return Ok(()) };
    match fault(Fault::SwapBack).and_then(|()| swap(&tmp, dst)) {
        Ok(()) => Err(why.into()),
        Err(e) => {
            // The original is under the temporary name: never removed, and moved off the name a
            // sweep would match.
            made.0 = None;
            let kept = dst.with_file_name(kept_name(&name, pid, seq));
            match std::fs::rename(&tmp, &kept) {
                Ok(()) => Err(Left {
                    why: format!("{why}, and swapping it back failed ({e}): the original is at {}", kept.display()),
                    kept: Some(kept),
                }),
                Err(e2) => Err(Left {
                    why: format!(
                        "{why}, and swapping it back failed ({e}): the original is at {} (keeping it under another name failed: {e2})",
                        tmp.display()
                    ),
                    kept: Some(tmp.clone()),
                }),
            }
        }
    }
}

/// After the swap: the original, now at `tmp`, must still be as it was compared (`dm`), and the
/// clone at `dst` must read back as the plan's (size, mode, times and hash).
#[cfg(unix)]
fn verify(tmp: &Path, dst: &Path, dm: &std::fs::Metadata, r: &Replacement, src: &Path) -> Result<(), String> {
    use std::os::unix::fs::MetadataExt;
    let same = |m: &std::fs::Metadata| (m.dev(), m.ino(), m.len(), m.mtime(), m.mtime_nsec(), m.mode(), m.uid(), m.gid());
    let m = std::fs::symlink_metadata(tmp).map_err(at(tmp))?;
    if same(&m) != same(dm) {
        return Err(format!("{} changed while it was replaced", dst.display()));
    }
    let after = fault(Fault::Meta).and_then(|()| std::fs::symlink_metadata(dst)).map_err(at(dst))?;
    let kept = after.len() == r.size && after.mode() == dm.mode() && (after.mtime(), after.mtime_nsec()) == (dm.mtime(), dm.mtime_nsec());
    if !kept || fault(Fault::Hash).map_err(at(dst)).and_then(|()| hash(dst))?.as_deref() != Some(r.hash.as_str()) {
        return Err(format!("the clone of {} didn't read back as planned", src.display()));
    }
    Ok(())
}

/// A failure a test injects after the swap: reading the clone's metadata, hashing it, or the
/// swap back.
#[cfg(unix)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fault {
    Meta,
    Hash,
    SwapBack,
}

#[cfg(all(test, unix))]
thread_local! {
    /// The failures [`fault`] injects on this thread.
    static FAULTS: std::cell::Cell<&'static [Fault]> = const { std::cell::Cell::new(&[]) };
}

/// `Err` when a test injects `f`; always `Ok` outside tests.
#[cfg(unix)]
fn fault(f: Fault) -> std::io::Result<()> {
    #[cfg(test)]
    if FAULTS.get().contains(&f) {
        return Err(std::io::Error::other(format!("injected {f:?}")));
    }
    let _ = f;
    Ok(())
}

/// Swaps the names of `a` and `b` in one step.
#[cfg(any(target_vendor = "apple", target_os = "linux"))]
fn swap(a: &Path, b: &Path) -> std::io::Result<()> {
    use rustix::fs::{CWD, RenameFlags, renameat_with};
    renameat_with(CWD, a, CWD, b, RenameFlags::EXCHANGE).map_err(std::io::Error::from)
}

#[cfg(all(unix, not(any(target_vendor = "apple", target_os = "linux"))))]
fn swap(_a: &Path, _b: &Path) -> std::io::Result<()> {
    Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "swapping two names: macOS and Linux only"))
}

#[cfg(not(unix))]
fn replace(_src: &Path, _dst: &Path, _r: &Replacement, _clone: CloneFn) -> Result<(), Left> {
    Err(Left::from(String::from("a dedupe needs copy-on-write clones: macOS only")))
}

#[cfg(test)]
#[path = "storage_dedupe_tests.rs"]
mod tests;
