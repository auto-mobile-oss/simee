//! The device's filesystem: app containers, sizes, files, preferences and crash reports. Every
//! path is confined to the device's data directory, symlinks resolved.

use std::ffi::OsString;
use std::fs;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

/// An app's containers.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct App {
    pub bundle_id: String,
    /// Data container (Documents, Library, tmp), relative to the device data directory.
    pub data: Option<String>,
    /// Bundle container (the installed .app), relative to the device data directory.
    pub bundle: Option<String>,
    /// Bytes, only when asked for (`sizes`): `None` is not measured, not an empty container.
    pub data_bytes: Option<u64>,
    pub bundle_bytes: Option<u64>,
}

/// One directory entry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub name: String,
    pub dir: bool,
    pub bytes: u64,
}

/// Joins `rel` under `root` lexically, refusing absolute paths and `..`. Symlinks are not looked
/// at: `confine` resolves them.
fn lexical(root: &Path, rel: &str) -> Result<PathBuf, String> {
    let rel = rel.trim_start_matches('/');
    let mut out = root.to_path_buf();
    for part in Path::new(rel).components() {
        match part {
            Component::Normal(p) => out.push(p),
            Component::CurDir => {}
            _ => return Err(format!("path escapes the device: {rel}")),
        }
    }
    Ok(out)
}

fn escapes(rel: &str) -> String {
    format!("path escapes the device: {}", rel.trim_start_matches('/'))
}

/// `path` (lexically under `croot`, the canonical data directory) with its symlinks resolved, or an
/// error when they lead out of `croot`. A path that doesn't exist yet resolves its deepest existing
/// ancestor and keeps the missing names below it; a dangling symlink is refused, since writing
/// through it would create its target wherever that is.
fn within(croot: &Path, path: &Path, rel: &str) -> Result<PathBuf, String> {
    let mut existing = path;
    let mut missing = Vec::new();
    while fs::symlink_metadata(existing).is_err() {
        missing.push(existing.file_name().ok_or_else(|| escapes(rel))?);
        existing = existing.parent().ok_or_else(|| escapes(rel))?;
    }
    let mut real = fs::canonicalize(existing).map_err(|_| escapes(rel))?;
    if !real.starts_with(croot) {
        return Err(escapes(rel));
    }
    real.extend(missing.into_iter().rev());
    Ok(real)
}

/// The canonical data directory and `rel` resolved under it.
fn resolve(root: &Path, rel: &str) -> Result<(PathBuf, PathBuf), String> {
    let croot = fs::canonicalize(root).map_err(|e| format!("{}: {e}", root.display()))?;
    let path = within(&croot, &lexical(&croot, rel)?, rel)?;
    Ok((croot, path))
}

/// Joins `rel` under `root`, refusing absolute paths, `..`, and symlinks that lead out of `root`:
/// the result is `root`'s canonical path joined with `rel`'s symlinks resolved, so every component
/// that exists is inside the device. The file methods don't open this path: they walk it
/// with `openat` and `O_NOFOLLOW`, so a symlink swapped in after the check is refused.
pub fn confine(root: &Path, rel: &str) -> Result<PathBuf, String> {
    resolve(root, rel).map(|(_, path)| path)
}

/// Total size of a file or directory tree (symlinks not followed).
pub fn size(path: &Path) -> u64 {
    let Ok(meta) = fs::symlink_metadata(path) else { return 0 };
    if !meta.is_dir() {
        return meta.len();
    }
    fs::read_dir(path).map(|it| it.flatten().map(|e| size(&e.path())).sum()).unwrap_or(0)
}

/// Called before each path component is opened, with the host path of that component. Production
/// passes `no_hook`; a test swaps a directory for a symlink here to play an app racing the walk.
type Hook<'a> = &'a dyn Fn(&Path);

fn no_hook(_: &Path) {}

#[cfg(unix)]
/// The names of `path` below `croot`, which is lexically under it.
fn parts(croot: &Path, path: &Path) -> Vec<OsString> {
    path.strip_prefix(croot)
        .map(|rel| rel.components().filter_map(|c| if let Component::Normal(n) = c { Some(n.to_os_string()) } else { None }).collect())
        .unwrap_or_default()
}

/// What `list` needs of an entry: its name, and when it could be stat'd, whether it is a directory,
/// whether it is a symlink, and its length. The entry itself, never a symlink's target.
type Raw = (OsString, Option<(bool, bool, u64)>);

/// The component-by-component `openat` walk (unix). Every step opens one name relative to the
/// directory descriptor the step before it returned, with `O_NOFOLLOW`, so a symlink swapped in at
/// any depth after `resolve` checked the path fails the open instead of leading out of the device.
#[cfg(unix)]
mod walk {
    use std::ffi::OsString;
    use std::os::fd::OwnedFd;
    use std::path::Path;

    use rustix::fs::{AtFlags, Dir, FileType, Mode, OFlags, mkdirat, openat, statat, unlinkat};
    use rustix::io::Errno;

    use super::{Hook, Raw};

    /// Why a walk stopped.
    pub enum Failure {
        /// A component is a symlink: the path leads somewhere `resolve` didn't see.
        Escapes,
        Io(Errno),
    }

    impl From<Errno> for Failure {
        fn from(e: Errno) -> Self {
            Failure::Io(e)
        }
    }

    const DIR: OFlags = OFlags::RDONLY.union(OFlags::DIRECTORY).union(OFlags::NOFOLLOW).union(OFlags::CLOEXEC);

    /// Opens `name` in `dir` as a directory without following a symlink. Linux answers a symlink
    /// with `ENOTDIR` and macOS with `ELOOP`; a stat tells that from a plain file.
    fn open_child(dir: &OwnedFd, name: &std::ffi::OsStr) -> Result<OwnedFd, Failure> {
        match openat(dir, name, DIR, Mode::empty()) {
            Ok(fd) => Ok(fd),
            Err(e @ (Errno::LOOP | Errno::NOTDIR)) => match statat(dir, name, AtFlags::SYMLINK_NOFOLLOW) {
                Ok(st) if FileType::from_raw_mode(st.st_mode) == FileType::Symlink => Err(Failure::Escapes),
                _ => Err(Failure::Io(e)),
            },
            Err(e) => Err(Failure::Io(e)),
        }
    }

    /// The directory `names` below `croot`, with missing ones made when `create` is set.
    pub fn open_dir(croot: &Path, names: &[OsString], create: bool, hook: Hook) -> Result<OwnedFd, Failure> {
        let mut dir = rustix::fs::open(croot, DIR, Mode::empty())?;
        let mut at = croot.to_path_buf();
        for name in names {
            at.push(name);
            hook(&at);
            dir = match open_child(&dir, name) {
                Err(Failure::Io(Errno::NOENT)) if create => {
                    match mkdirat(&dir, name, Mode::from_bits_truncate(0o777)) {
                        Ok(()) | Err(Errno::EXIST) => {}
                        Err(e) => return Err(e.into()),
                    }
                    open_child(&dir, name)?
                }
                other => other?,
            };
        }
        Ok(dir)
    }

    /// Opens the file `names` below `croot` without following a symlink in any component; for
    /// writing, creates missing parents and the file and truncates it.
    pub fn open_file(croot: &Path, names: &[OsString], write: bool, hook: Hook) -> Result<std::fs::File, Failure> {
        let Some((last, parents)) = names.split_last() else { return Err(Errno::ISDIR.into()) };
        let dir = open_dir(croot, parents, write, hook)?;
        hook(&croot.join(names.iter().collect::<std::path::PathBuf>()));
        let flags =
            OFlags::NOFOLLOW | OFlags::CLOEXEC | if write { OFlags::WRONLY | OFlags::CREATE | OFlags::TRUNC } else { OFlags::RDONLY };
        match openat(&dir, last, flags, Mode::from_bits_truncate(0o666)) {
            Ok(fd) => Ok(std::fs::File::from(fd)),
            Err(Errno::LOOP) => Err(Failure::Escapes),
            Err(e) => Err(e.into()),
        }
    }

    /// The entries of the directory `names` below `croot`.
    pub fn read_dir(croot: &Path, names: &[OsString], hook: Hook) -> Result<Vec<Raw>, Failure> {
        use std::os::unix::ffi::OsStringExt;
        let dir = open_dir(croot, names, false, hook)?;
        let mut out = Vec::new();
        for entry in Dir::read_from(&dir)? {
            let name = entry?.file_name().to_bytes().to_vec();
            if name == b"." || name == b".." {
                continue;
            }
            let name = OsString::from_vec(name);
            let stat = statat(&dir, &name, AtFlags::SYMLINK_NOFOLLOW).ok().map(|st| {
                let kind = FileType::from_raw_mode(st.st_mode);
                (kind == FileType::Directory, kind == FileType::Symlink, u64::try_from(st.st_size).unwrap_or(0))
            });
            out.push((name, stat));
        }
        Ok(out)
    }

    /// Removes `name` in `dir` with everything below it, symlinks as links.
    fn remove_in(dir: &OwnedFd, name: &std::ffi::OsStr) -> Result<(), Failure> {
        let st = statat(dir, name, AtFlags::SYMLINK_NOFOLLOW)?;
        if FileType::from_raw_mode(st.st_mode) != FileType::Directory {
            return Ok(unlinkat(dir, name, AtFlags::empty())?);
        }
        let child = open_child(dir, name)?;
        let mut names = Vec::new();
        for entry in Dir::read_from(&child)? {
            let bytes = entry?.file_name().to_bytes().to_vec();
            if bytes != b"." && bytes != b".." {
                names.push(bytes);
            }
        }
        for bytes in names {
            use std::os::unix::ffi::OsStringExt;
            remove_in(&child, &OsString::from_vec(bytes))?;
        }
        Ok(unlinkat(dir, name, AtFlags::REMOVEDIR)?)
    }

    /// Removes the file or tree `names` below `croot`; its parents are walked without following.
    pub fn remove(croot: &Path, names: &[OsString], hook: Hook) -> Result<(), Failure> {
        let Some((last, parents)) = names.split_last() else { return Err(Errno::PERM.into()) };
        let dir = open_dir(croot, parents, false, hook)?;
        hook(&croot.join(names.iter().collect::<std::path::PathBuf>()));
        remove_in(&dir, last)
    }
}

/// An I/O failure at `rel` (the path as the caller gave it, below the device's data) as a message:
/// what happened and where inside the device, never the host's path or the `(os error N)` suffix.
fn io_text(rel: &str, error: &std::io::Error) -> String {
    // The path is the device's, so a missing one reads as a Unix device says it, on every host
    // (Windows says "The system cannot find the file specified").
    if error.kind() == std::io::ErrorKind::NotFound {
        return format!("No such file or directory: {rel}");
    }
    let text = error.to_string();
    let reason = text.split(" (os error").next().unwrap_or(&text);
    format!("{reason}: {rel}")
}

/// A walk failure as the caller's message: the escape message, or the I/O error at `path`.
#[cfg(unix)]
fn failed(f: walk::Failure, rel: &str) -> String {
    match f {
        walk::Failure::Escapes => escapes(rel),
        walk::Failure::Io(e) => io_text(rel, &std::io::Error::from(e)),
    }
}

/// Lists a directory under the device data directory. A symlink entry is described by its target
/// when that is inside the device, and as a plain zero-byte entry otherwise.
pub fn list(root: &Path, rel: &str) -> Result<Vec<Entry>, String> {
    list_with(root, rel, &no_hook)
}

fn list_with(root: &Path, rel: &str, hook: Hook) -> Result<Vec<Entry>, String> {
    let (croot, dir) = resolve(root, rel)?;
    #[cfg(unix)]
    let raw = walk::read_dir(&croot, &parts(&croot, &dir), hook).map_err(|f| failed(f, rel))?;
    #[cfg(not(unix))]
    let raw: Vec<Raw> = {
        let _ = hook;
        fs::read_dir(&dir)
            .map_err(|e| io_text(rel, &e))?
            .flatten()
            .map(|e| {
                let stat = e.path().symlink_metadata().ok().map(|m| (m.is_dir(), m.is_symlink(), m.len()));
                (e.file_name(), stat)
            })
            .collect()
    };
    let mut out: Vec<Entry> = raw
        .into_iter()
        .map(|(name, stat)| {
            let (mut is_dir, mut bytes) = stat.map_or((false, 0), |(d, _, len)| (d, len));
            if stat.is_some_and(|(_, link, _)| link) {
                // Only a link's target is looked at, and only when it is inside the device.
                let meta = fs::canonicalize(dir.join(&name)).ok().filter(|t| t.starts_with(&croot)).and_then(|t| fs::metadata(t).ok());
                is_dir = meta.as_ref().is_some_and(fs::Metadata::is_dir);
                bytes = meta.map_or(0, |m| m.len());
            }
            Entry { name: name.to_string_lossy().into_owned(), dir: is_dir, bytes: if is_dir { 0 } else { bytes } }
        })
        .collect();
    out.sort_by(|a, b| b.dir.cmp(&a.dir).then(a.name.cmp(&b.name)));
    Ok(out)
}

/// Opens the file at `path` (resolved under `croot`), one `openat` per component.
fn open_walk(croot: &Path, path: &Path, rel: &str, write: bool, hook: Hook) -> Result<fs::File, String> {
    #[cfg(unix)]
    {
        walk::open_file(croot, &parts(croot, path), write, hook).map_err(|f| failed(f, rel))
    }
    #[cfg(not(unix))]
    {
        let _ = (croot, rel, hook);
        if write {
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).map_err(|e| io_text(rel, &e))?;
            }
            fs::File::create(path)
        } else {
            fs::File::open(path)
        }
        .map_err(|e| io_text(rel, &e))
    }
}

/// Reads a file under the device data directory.
pub fn read(root: &Path, rel: &str) -> Result<Vec<u8>, String> {
    read_with(root, rel, &no_hook)
}

fn read_with(root: &Path, rel: &str, hook: Hook) -> Result<Vec<u8>, String> {
    use std::io::Read;
    let (croot, path) = resolve(root, rel)?;
    let mut bytes = Vec::new();
    open_walk(&croot, &path, rel, false, hook)?.read_to_end(&mut bytes).map_err(|e| io_text(rel, &e))?;
    Ok(bytes)
}

/// Writes a file under the device data directory, creating parent directories.
pub fn write(root: &Path, rel: &str, bytes: &[u8]) -> Result<(), String> {
    write_with(root, rel, bytes, &no_hook)
}

fn write_with(root: &Path, rel: &str, bytes: &[u8], hook: Hook) -> Result<(), String> {
    use std::io::Write;
    let (croot, path) = resolve(root, rel)?;
    open_walk(&croot, &path, rel, true, hook)?.write_all(bytes).map_err(|e| io_text(rel, &e))
}

/// Removes a file or directory tree under the device data directory. A symlink is removed itself,
/// never its target; its parent must resolve inside the device.
pub fn remove(root: &Path, rel: &str) -> Result<(), String> {
    remove_with(root, rel, &no_hook)
}

fn remove_with(root: &Path, rel: &str, hook: Hook) -> Result<(), String> {
    let croot = fs::canonicalize(root).map_err(|e| format!("{}: {e}", root.display()))?;
    let lex = lexical(&croot, rel)?;
    let (Some(parent), Some(name)) = (lex.parent(), lex.file_name()) else {
        return Err("refusing to remove the whole device".into());
    };
    if lex == croot {
        return Err("refusing to remove the whole device".into());
    }
    let path = within(&croot, parent, rel)?.join(name);
    #[cfg(unix)]
    {
        walk::remove(&croot, &parts(&croot, &path), hook).map_err(|f| failed(f, rel))
    }
    #[cfg(not(unix))]
    {
        let _ = hook;
        let meta = fs::symlink_metadata(&path).map_err(|e| io_text(rel, &e))?;
        // `remove_dir_all` doesn't follow symlinks inside the tree.
        if meta.is_dir() { fs::remove_dir_all(&path) } else { fs::remove_file(&path) }.map_err(|e| io_text(rel, &e))
    }
}

/// What clearing an iOS data container does with one entry, by its path inside the container.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Clear {
    /// Left as is: the container manager's metadata, without which the container is lost.
    Keep,
    /// A directory a fresh install has: kept with its mode, its contents cleared.
    Empty,
    /// Removed, whatever it is.
    Remove,
}

/// The container manager's record of whose container this is.
const CONTAINER_METADATA: &str = ".com.apple.mobile_container_manager.metadata.plist";

/// The directories a fresh data container has and the app expects: `Library` only holds the two
/// that follow it, so it is emptied of everything else.
const CONTAINER_SKELETON: [&str; 6] = ["Documents", "Library", "Library/Caches", "Library/Preferences", "tmp", "SystemData"];

/// What to do with the entry at `rel` (`/`-separated, relative to the container) when clearing a
/// container. `real_dir` is true for a directory that is not a symlink: a link is never kept, since
/// emptying it would empty its target.
pub fn clear_action(rel: &str, real_dir: bool) -> Clear {
    if rel == CONTAINER_METADATA {
        Clear::Keep
    } else if real_dir && CONTAINER_SKELETON.contains(&rel) {
        Clear::Empty
    } else {
        Clear::Remove
    }
}

/// Empties the data container at `rel` under the device data directory: removes what the app wrote
/// and keeps the metadata plist and the skeleton directories (with their modes), so the container
/// is still the app's and the app can write to it. A symlink is removed, never followed.
pub fn clear_container(root: &Path, rel: &str) -> Result<(), String> {
    clear_dir(root, rel.trim_end_matches('/'), "")
}

fn clear_dir(root: &Path, dir_rel: &str, inner: &str) -> Result<(), String> {
    let dir = resolve(root, dir_rel)?.1;
    for entry in list(root, dir_rel)? {
        let entry_inner = if inner.is_empty() { entry.name.clone() } else { format!("{inner}/{}", entry.name) };
        let real_dir = fs::symlink_metadata(dir.join(&entry.name)).is_ok_and(|m| m.is_dir());
        match clear_action(&entry_inner, real_dir) {
            Clear::Keep => {}
            Clear::Empty => clear_dir(root, &format!("{dir_rel}/{}", entry.name), &entry_inner)?,
            Clear::Remove => remove(root, &format!("{dir_rel}/{}", entry.name))?,
        }
    }
    Ok(())
}

fn containers(root: &Path, kind: &str, container_id: &dyn Fn(&Path) -> Option<String>) -> Vec<(String, PathBuf)> {
    let base = root.join("Containers").join(kind).join("Application");
    fs::read_dir(base).map(|it| it.flatten().filter_map(|e| Some((container_id(&e.path())?, e.path()))).collect()).unwrap_or_default()
}

/// Every app with a container, with sizes when `sizes` is set (slow for large devices).
/// `container_id` names the app a container directory belongs to (the identifier in its
/// `.com.apple.mobile_container_manager.metadata.plist`), or `None` to leave the directory out; the
/// caller reads the metadata in process, so listing spawns nothing per container (#2743).
pub fn apps(root: &Path, sizes: bool, container_id: impl Fn(&Path) -> Option<String>) -> Vec<App> {
    // Container paths are data, reported with `/` on every host (Windows would print `\`).
    let rel =
        |p: &Path| p.strip_prefix(root).unwrap_or(p).components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/");
    let mut apps: Vec<App> = Vec::new();
    for (id, path) in containers(root, "Data", &container_id) {
        let data_bytes = sizes.then(|| size(&path));
        apps.push(App { bundle_id: id, data: Some(rel(&path)), data_bytes, ..App::default() });
    }
    for (id, path) in containers(root, "Bundle", &container_id) {
        let bundle_bytes = sizes.then(|| size(&path));
        match apps.iter_mut().find(|a| a.bundle_id == id) {
            Some(app) => {
                app.bundle = Some(rel(&path));
                app.bundle_bytes = bundle_bytes;
            }
            None => apps.push(App { bundle_id: id, bundle: Some(rel(&path)), bundle_bytes, ..App::default() }),
        }
    }
    apps.sort_by(|a, b| a.bundle_id.cmp(&b.bundle_id));
    apps
}

/// Whether `name` is a finished crash report's file: an `.ips` or `.crash`, not the hidden
/// `.<name>.ips` ReportCrash writes first and renames when done (#3188: `crash_app` named one that
/// was gone a moment later).
fn is_report_name(name: &str) -> bool {
    !name.starts_with('.') && (name.ends_with(".ips") || name.ends_with(".crash"))
}

/// What a report file was when it was last read: a changed size or time makes it stale.
type Stamp = (u64, std::time::SystemTime);

/// Whether each report file holds a device's UDID, kept per device and path with the file's stamp
/// so a repeat listing reads only new or changed files (#4018: the Failures page lists every few
/// seconds, and each call used to read every report on the Mac in full). A listing drops the
/// device's entries for files no longer in the directory, so the cache holds at most the reports
/// on the host per device and a steady state never re-reads an unchanged file.
#[derive(Default)]
struct ReportCache {
    seen: std::collections::HashMap<String, std::collections::HashMap<PathBuf, (Stamp, bool)>>,
    /// Each device's last whole listing, for [`listing`].
    last: std::collections::HashMap<String, Listing>,
}

/// One device's reports, as a look at every file in the directory gave them.
struct Listing {
    /// The directory's own time then: a file added, renamed or removed moves it.
    dir: std::time::SystemTime,
    at: std::time::SystemTime,
    found: Vec<String>,
}

/// How long after the directory last changed each listing still looks at every file: one that was
/// just added may still be written to, which doesn't move the directory's time.
const REPORTS_SETTLE: std::time::Duration = std::time::Duration::from_secs(60);

/// The longest an unchanged directory's listing is given again before every file is looked at: a
/// report edited in place, which nothing on macOS does, shows by then.
const REPORTS_RECHECK: std::time::Duration = std::time::Duration::from_secs(30);

impl Listing {
    /// Whether it still stands at `now`, in a directory whose time is `dir`. A clock set back says
    /// it doesn't.
    fn stands(&self, dir: std::time::SystemTime, now: std::time::SystemTime) -> bool {
        self.dir == dir
            && self.at.duration_since(dir).is_ok_and(|settled| settled >= REPORTS_SETTLE)
            && now.duration_since(self.at).is_ok_and(|age| age < REPORTS_RECHECK)
    }
}

/// The most devices the cache keeps answers for; past it the others' answers are dropped, so
/// devices created and deleted over time can't grow it without bound.
const REPORT_CACHE_DEVICES: usize = 64;

impl ReportCache {
    /// Whether the file at `path` (stamped `stamp`) mentions `udid`: the remembered answer while
    /// the stamp is unchanged, else `read`'s.
    fn holds(&mut self, udid: &str, path: &Path, stamp: Stamp, read: &dyn Fn(&Path) -> bool) -> bool {
        if !self.seen.contains_key(udid) && self.seen.len() >= REPORT_CACHE_DEVICES {
            self.seen.clear();
            self.last.clear();
        }
        let files = self.seen.entry(udid.to_owned()).or_default();
        if let Some((at, found)) = files.get(path)
            && *at == stamp
        {
            return *found;
        }
        let found = read(path);
        files.insert(path.to_path_buf(), (stamp, found));
        found
    }

    /// Forgets `udid`'s answers for files not in `listed`.
    fn keep_only(&mut self, udid: &str, listed: &std::collections::HashSet<PathBuf>) {
        if let Some(files) = self.seen.get_mut(udid) {
            files.retain(|p, _| listed.contains(p));
        }
    }
}

/// [`reports_in`] at `now`, or the last one while it stands ([`Listing::stands`]): the failures feed
/// asks twice a second, and a Mac can keep thousands of reports, each a `stat` (#5160).
fn listing(dir: &Path, udid: &str, cache: &mut ReportCache, now: std::time::SystemTime, read: &dyn Fn(&Path) -> bool) -> Vec<String> {
    // Read before the files are: one added meanwhile leaves a newer time for the next call.
    let changed = fs::metadata(dir).and_then(|m| m.modified()).ok();
    if let (Some(changed), Some(last)) = (changed, cache.last.get(udid))
        && last.stands(changed, now)
    {
        return last.found.clone();
    }
    let found = reports_in(dir, udid, cache, read);
    match changed {
        Some(dir) => cache.last.insert(udid.to_owned(), Listing { dir, at: now, found: found.clone() }),
        None => cache.last.remove(udid),
    };
    found
}

/// The reports in `dir` that mention `udid`, newest first; `read` says whether one file does.
fn reports_in(dir: &Path, udid: &str, cache: &mut ReportCache, read: &dyn Fn(&Path) -> bool) -> Vec<String> {
    let mut listed = std::collections::HashSet::new();
    let mut found: Vec<(std::time::SystemTime, String)> = fs::read_dir(dir)
        .map(|it| {
            it.flatten()
                .filter(|e| is_report_name(&e.file_name().to_string_lossy()))
                .filter_map(|e| {
                    let meta = e.metadata().ok()?;
                    let modified = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
                    let path = e.path();
                    let holds = cache.holds(udid, &path, (meta.len(), modified), read);
                    let out = holds.then(|| (modified, path.to_string_lossy().into_owned()));
                    listed.insert(path);
                    out
                })
                .collect()
        })
        .unwrap_or_default();
    cache.keep_only(udid, &listed);
    found.sort_by_key(|f| std::cmp::Reverse(f.0));
    found.into_iter().map(|(_, p)| p).collect()
}

/// Crash reports on the host that belong to the device, newest first. Files already read and
/// unchanged (path, size and time) aren't read again, nor looked at while their directory stands
/// unchanged (`listing`).
pub fn crash_reports(udid: &str) -> Vec<String> {
    static CACHE: std::sync::OnceLock<std::sync::Mutex<ReportCache>> = std::sync::OnceLock::new();
    let Some(home) = std::env::var_os("HOME") else { return Vec::new() };
    let dir = Path::new(&home).join("Library/Logs/DiagnosticReports");
    let mut cache = CACHE.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
    listing(&dir, udid, &mut cache, std::time::SystemTime::now(), &|p| fs::read_to_string(p).is_ok_and(|t| t.contains(udid)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A settled directory's listing is given again without a look at its files; a file added or
    /// removed shows at once, one edited in place within the recheck.
    #[test]
    fn a_settled_report_directory_is_not_looked_through_again() {
        use std::cell::Cell;
        use std::time::Duration;
        let dir = std::env::temp_dir().join(format!("sim-debug-listing-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("dir");
        let write = |name: &str, text: &str| fs::write(dir.join(name), text).expect("report");
        let reads = Cell::new(0);
        let read = |p: &Path| {
            reads.set(reads.get() + 1);
            fs::read_to_string(p).is_ok_and(|t| t.contains("UDID"))
        };
        let mut cache = ReportCache::default();
        let names = |found: Vec<String>| -> Vec<String> {
            let mut v: Vec<String> = found.iter().filter_map(|p| Some(Path::new(p).file_name()?.to_string_lossy().into_owned())).collect();
            v.sort();
            v
        };
        write("a.ips", "UDID");
        write("b.ips", "other");
        let made = fs::metadata(&dir).and_then(|m| m.modified()).expect("time");

        // Just changed: every call looks, so a report still being written is seen growing.
        let soon = made + Duration::from_secs(1);
        assert_eq!(names(listing(&dir, "UDID", &mut cache, soon, &read)), ["a.ips"]);
        write("b.ips", "other, now UDID");
        assert_eq!(names(listing(&dir, "UDID", &mut cache, soon, &read)), ["a.ips", "b.ips"]);

        // Settled: the same answer without a look, until the recheck.
        let settled = made + REPORTS_SETTLE;
        assert_eq!(names(listing(&dir, "UDID", &mut cache, settled, &read)), ["a.ips", "b.ips"]);
        // Another length: a coarse file clock can give both writes one time.
        write("b.ips", "edited in place, longer");
        let before = reads.get();
        assert_eq!(names(listing(&dir, "UDID", &mut cache, settled + Duration::from_secs(1), &read)), ["a.ips", "b.ips"]);
        assert_eq!(reads.get(), before, "no file was read");
        assert_eq!(names(listing(&dir, "UDID", &mut cache, settled + REPORTS_RECHECK, &read)), ["a.ips"]);

        // Another device has its own listing.
        assert!(listing(&dir, "ELSE", &mut cache, settled + REPORTS_RECHECK, &|_| false).is_empty());

        // A file added or removed moves the directory's time: seen at once.
        let again = settled + REPORTS_RECHECK + Duration::from_secs(1);
        std::thread::sleep(Duration::from_millis(20));
        write("c.ips", "UDID");
        assert_eq!(names(listing(&dir, "UDID", &mut cache, again, &read)), ["a.ips", "c.ips"]);
        std::thread::sleep(Duration::from_millis(20));
        fs::remove_file(dir.join("a.ips")).expect("rm");
        assert_eq!(names(listing(&dir, "UDID", &mut cache, again, &read)), ["c.ips"]);

        // A clock set back never keeps an old answer.
        let old = Listing { dir: made, at: settled, found: Vec::new() };
        assert!(old.stands(made, settled) && !old.stands(made, made) && !old.stands(settled, settled));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn clear_action_keeps_metadata_and_skeleton() {
        assert_eq!(clear_action(CONTAINER_METADATA, false), Clear::Keep);
        for d in CONTAINER_SKELETON {
            assert_eq!(clear_action(d, true), Clear::Empty, "{d}");
            assert_eq!(clear_action(d, false), Clear::Remove, "{d} as a link or file");
        }
        assert_eq!(clear_action("Library/Application Support", true), Clear::Remove);
        assert_eq!(clear_action("Documents/Caches", true), Clear::Remove, "only the top-level skeleton");
        assert_eq!(clear_action("data.db", false), Clear::Remove);
    }

    #[cfg(unix)]
    #[test]
    fn clear_container_empties_and_keeps_the_skeleton() {
        use std::os::unix::fs::PermissionsExt;
        let base = std::env::temp_dir().join(format!("sim-debug-clear-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let root = base.join("dev");
        let c = root.join("Containers/Data/Application/U");
        for d in ["Documents/sub", "Library/Caches", "Library/Preferences", "Library/Application Support", "tmp", "SystemData", "Other"] {
            fs::create_dir_all(c.join(d)).expect("dir");
        }
        fs::set_permissions(c.join("tmp"), fs::Permissions::from_mode(0o700)).expect("mode");
        for f in [CONTAINER_METADATA, "Documents/a.txt", "Documents/sub/b", "Library/Preferences/p.plist", "Library/Caches/c", "stray"] {
            fs::write(c.join(f), b"x").expect("file");
        }
        let host = base.join("host");
        fs::create_dir_all(&host).expect("host");
        fs::write(host.join("secret"), b"s").expect("secret");
        fs::remove_dir_all(c.join("SystemData")).expect("rm");
        std::os::unix::fs::symlink(&host, c.join("SystemData")).expect("link");

        clear_container(&root, "Containers/Data/Application/U").expect("clear");

        assert!(c.join(CONTAINER_METADATA).is_file());
        for d in ["Documents", "Library", "Library/Caches", "Library/Preferences", "tmp"] {
            assert!(c.join(d).is_dir(), "{d}");
        }
        assert_eq!(fs::metadata(c.join("tmp")).expect("tmp").permissions().mode() & 0o777, 0o700);
        for gone in [
            "Documents/a.txt",
            "Documents/sub",
            "Library/Preferences/p.plist",
            "Library/Caches/c",
            "Library/Application Support",
            "Other",
            "stray",
        ] {
            assert!(fs::symlink_metadata(c.join(gone)).is_err(), "{gone}");
        }
        assert!(fs::symlink_metadata(c.join("SystemData")).is_err(), "a linked skeleton directory is removed");
        assert!(host.join("secret").is_file(), "the link's target is untouched");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn a_second_listing_reads_only_new_or_changed_reports() {
        use std::cell::Cell;
        let dir = std::env::temp_dir().join(format!("sim-debug-reports-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("dir");
        fs::write(dir.join("A.ips"), "device U1").expect("a");
        fs::write(dir.join("B.ips"), "device U2").expect("b");
        let reads = Cell::new(0);
        let read = |udid: &'static str| {
            let reads = &reads;
            move |p: &Path| {
                reads.set(reads.get() + 1);
                fs::read_to_string(p).is_ok_and(|t| t.contains(udid))
            }
        };
        let mut cache = ReportCache::default();
        let names =
            |v: Vec<String>| v.iter().map(|p| Path::new(p).file_name().expect("name").to_string_lossy().into_owned()).collect::<Vec<_>>();
        assert_eq!(names(reports_in(&dir, "U1", &mut cache, &read("U1"))), ["A.ips"]);
        assert_eq!(reads.get(), 2, "the first listing reads both files");
        assert_eq!(names(reports_in(&dir, "U1", &mut cache, &read("U1"))), ["A.ips"]);
        assert_eq!(reads.get(), 2, "an unchanged directory reads nothing");
        fs::write(dir.join("C.ips"), "device U1 again").expect("c");
        assert_eq!(reports_in(&dir, "U1", &mut cache, &read("U1")).len(), 2);
        assert_eq!(reads.get(), 3, "only the new file is read");
        fs::write(dir.join("B.ips"), "device U1 now, longer").expect("b changed");
        assert_eq!(reports_in(&dir, "U1", &mut cache, &read("U1")).len(), 3, "a changed file is read again and now matches");
        assert_eq!(reads.get(), 4);
        assert_eq!(names(reports_in(&dir, "U2", &mut cache, &read("U2"))).len(), 0, "another device has its own answers");
        assert_eq!(reads.get(), 7);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn many_devices_and_reports_never_re_read_in_a_steady_state() {
        let dir = std::env::temp_dir().join(format!("sim-debug-many-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("dir");
        let (files, devices) = (100, 50);
        for i in 0..files {
            fs::write(dir.join(format!("R{i}.ips")), format!("device <D{}>", i % devices)).expect("report");
        }
        let reads = std::cell::Cell::new(0);
        let mut cache = ReportCache::default();
        // 5000 (device, report) pairs: past any fixed cap on entries.
        for round in 0..3 {
            for d in 0..devices {
                let udid = format!("<D{d}>");
                let read = |p: &Path| {
                    reads.set(reads.get() + 1);
                    fs::read_to_string(p).is_ok_and(|t| t.contains(&udid))
                };
                assert_eq!(reports_in(&dir, &udid, &mut cache, &read).len(), files / devices, "round {round}");
            }
            assert_eq!(reads.get(), files * devices, "only the first round reads");
        }
        fs::remove_file(dir.join("R0.ips")).expect("rm");
        let read = |_: &Path| true;
        reports_in(&dir, "<D0>", &mut cache, &read);
        assert!(!cache.seen["<D0>"].contains_key(&dir.join("R0.ips")), "a file that is gone is forgotten");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_report_cache_keeps_a_bounded_number_of_devices() {
        let mut cache = ReportCache::default();
        let stamp = (1, std::time::UNIX_EPOCH);
        for i in 0..REPORT_CACHE_DEVICES + 10 {
            cache.holds(&format!("D{i}"), Path::new("/r/a.ips"), stamp, &|_| true);
        }
        assert!(cache.seen.len() <= REPORT_CACHE_DEVICES);
    }

    #[test]
    fn only_finished_reports_are_listed() {
        assert!(is_report_name("Maps-2026-12-11-234427.ips"));
        assert!(is_report_name("Demo_2026-12-11-101010_host.crash"));
        assert!(!is_report_name(".Maps-2026-12-11-234427.ips"), "ReportCrash's file in progress");
        assert!(!is_report_name("Maps.ips.tmp"));
        assert!(!is_report_name("ips"));
    }

    #[test]
    fn lexical_rejects_escapes() {
        let root = Path::new("/dev-data");
        assert_eq!(lexical(root, "Library/Preferences").ok(), Some(PathBuf::from("/dev-data/Library/Preferences")));
        assert_eq!(lexical(root, "/Documents/./a").ok(), Some(PathBuf::from("/dev-data/Documents/a")));
        assert!(lexical(root, "../etc").is_err());
        assert!(lexical(root, "a/../../b").is_err());
    }

    /// A device root and a sibling "host" directory with a secret file, plus links from the
    /// device's Documents to both.
    #[cfg(unix)]
    struct Escape {
        base: PathBuf,
        root: PathBuf,
        host: PathBuf,
    }

    #[cfg(unix)]
    impl Escape {
        fn new(tag: &str) -> Self {
            use std::os::unix::fs::symlink;
            let base = std::env::temp_dir().join(format!("sim-debug-{tag}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&base);
            let (root, host) = (base.join("device"), base.join("host"));
            fs::create_dir_all(root.join("Documents/inside")).expect("root");
            fs::create_dir_all(&host).expect("host");
            fs::write(host.join("secret.txt"), b"host secret").expect("secret");
            fs::write(root.join("Documents/inside/kept.txt"), b"kept").expect("kept");
            symlink(host.join("secret.txt"), root.join("Documents/link.txt")).expect("file link");
            symlink(&host, root.join("Documents/linkdir")).expect("dir link");
            symlink(root.join("Documents/inside"), root.join("Documents/insidelink")).expect("inside link");
            Escape { base, root, host }
        }

        fn refused(r: Result<impl std::fmt::Debug, String>, rel: &str) {
            assert_eq!(r.expect_err("refused"), format!("path escapes the device: {rel}"));
        }
    }

    #[cfg(unix)]
    impl Drop for Escape {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.base);
        }
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_out_of_the_device_are_refused() {
        let t = Escape::new("escape");
        Escape::refused(read(&t.root, "Documents/link.txt"), "Documents/link.txt");
        Escape::refused(write(&t.root, "Documents/link.txt", b"overwritten"), "Documents/link.txt");
        assert_eq!(fs::read(t.host.join("secret.txt")).expect("secret"), b"host secret", "the outside file is unchanged");
        Escape::refused(write(&t.root, "Documents/linkdir/planted.txt", b"x"), "Documents/linkdir/planted.txt");
        Escape::refused(write(&t.root, "Documents/linkdir/new/planted.txt", b"x"), "Documents/linkdir/new/planted.txt");
        assert_eq!(fs::read_dir(&t.host).expect("host").count(), 1, "nothing created outside");
        Escape::refused(read(&t.root, "Documents/linkdir/secret.txt"), "Documents/linkdir/secret.txt");
        Escape::refused(remove(&t.root, "Documents/linkdir/secret.txt"), "Documents/linkdir/secret.txt");
        Escape::refused(list(&t.root, "Documents/linkdir"), "Documents/linkdir");
        Escape::refused(confine(&t.root, "Documents/linkdir"), "Documents/linkdir");
        assert!(t.host.join("secret.txt").exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_dangling_link_is_refused_for_writes() {
        let t = Escape::new("dangling");
        std::os::unix::fs::symlink(t.host.join("absent.txt"), t.root.join("Documents/dangling")).expect("link");
        Escape::refused(write(&t.root, "Documents/dangling", b"x"), "Documents/dangling");
        assert!(!t.host.join("absent.txt").exists());
    }

    #[cfg(unix)]
    #[test]
    fn removing_a_symlink_removes_only_the_link() {
        let t = Escape::new("rm-link");
        remove(&t.root, "Documents/link.txt").expect("rm file link");
        remove(&t.root, "Documents/linkdir").expect("rm dir link");
        remove(&t.root, "/Documents/insidelink").expect("rm inside link");
        assert!(fs::symlink_metadata(t.root.join("Documents/link.txt")).is_err());
        assert!(fs::symlink_metadata(t.root.join("Documents/linkdir")).is_err());
        assert_eq!(fs::read(t.host.join("secret.txt")).expect("target survives"), b"host secret");
        assert_eq!(fs::read(t.root.join("Documents/inside/kept.txt")).expect("inside target survives"), b"kept");
    }

    #[cfg(unix)]
    #[test]
    fn list_and_size_stay_inside_the_device() {
        let t = Escape::new("ls-du");
        let docs = list(&t.root, "Documents").expect("ls");
        let entry = |n: &str| docs.iter().find(|e| e.name == n).cloned().expect(n);
        assert_eq!(entry("linkdir"), Entry { name: "linkdir".into(), dir: false, bytes: 0 }, "an outside dir is not described");
        assert_eq!(entry("link.txt"), Entry { name: "link.txt".into(), dir: false, bytes: 0 }, "an outside file is not sized");
        assert_eq!(entry("insidelink"), Entry { name: "insidelink".into(), dir: true, bytes: 0 }, "an inside link is followed");
        let root = confine(&t.root, "").expect("root");
        let links: u64 = ["link.txt", "linkdir", "insidelink"]
            .iter()
            .map(|n| fs::symlink_metadata(t.root.join("Documents").join(n)).expect("link").len())
            .sum();
        assert_eq!(size(&root), 4 + links, "du sums the links themselves, not the 11-byte host file");
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_inside_the_device_and_plain_paths_still_work() {
        let t = Escape::new("inside");
        assert_eq!(read(&t.root, "Documents/insidelink/kept.txt").expect("read via inside link"), b"kept");
        write(&t.root, "Documents/insidelink/new/b.txt", b"hello").expect("write via inside link");
        assert_eq!(fs::read(t.root.join("Documents/inside/new/b.txt")).expect("written inside"), b"hello");
        assert_eq!(list(&t.root, "Documents/insidelink").expect("ls").len(), 2);
        assert_eq!(size(&confine(&t.root, "Documents/insidelink").expect("du")), 9);
        write(&t.root, "Library/Preferences/p.plist", b"plist").expect("plain write");
        assert_eq!(read(&t.root, "./Library/Preferences/p.plist").expect("plain read"), b"plist");
        remove(&t.root, "Library").expect("plain rm");
        assert!(!t.root.join("Library").exists());
        assert!(remove(&t.root, "/").is_err() && remove(&t.root, ".").is_err(), "never the whole device");
    }

    /// Plays an app racing the walk: when the walker reaches `at` (relative to the device root),
    /// replaces whatever is there with a symlink to `to`. The walker's paths are under the
    /// canonical root (`/private/var/...` where `temp_dir()` says `/var/...`), so compare there.
    #[cfg(unix)]
    fn swap_at<'a>(t: &'a Escape, at: &'a str, to: &'a Path) -> impl Fn(&Path) + 'a {
        let target = fs::canonicalize(&t.root).expect("canonical root").join(at);
        move |p: &Path| {
            if p == target {
                let _ = fs::remove_dir_all(p).or_else(|_| fs::remove_file(p));
                std::os::unix::fs::symlink(to, p).expect("swap");
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_middle_directory_swapped_for_a_symlink_is_not_followed() {
        let t = Escape::new("race-mid");
        let hook = swap_at(&t, "Documents/inside", &t.host);
        Escape::refused(write_with(&t.root, "Documents/inside/planted.txt", b"x", &hook), "Documents/inside/planted.txt");
        assert_eq!(fs::read_dir(&t.host).expect("host").count(), 1, "nothing created outside");

        let t = Escape::new("race-mid-read");
        fs::write(t.host.join("kept.txt"), b"host kept").expect("host file");
        let hook = swap_at(&t, "Documents/inside", &t.host);
        Escape::refused(read_with(&t.root, "Documents/inside/kept.txt", &hook), "Documents/inside/kept.txt");

        let t = Escape::new("race-mid-rm");
        fs::write(t.host.join("kept.txt"), b"host kept").expect("host file");
        let hook = swap_at(&t, "Documents/inside", &t.host);
        Escape::refused(remove_with(&t.root, "Documents/inside/kept.txt", &hook), "Documents/inside/kept.txt");
        assert_eq!(fs::read(t.host.join("kept.txt")).expect("host file survives"), b"host kept");

        let t = Escape::new("race-mid-ls");
        let hook = swap_at(&t, "Documents/inside", &t.host);
        Escape::refused(list_with(&t.root, "Documents/inside", &hook), "Documents/inside");
    }

    #[cfg(unix)]
    #[test]
    fn a_race_is_caught_when_the_root_is_reached_through_a_symlink() {
        let mut t = Escape::new("race-alias");
        let alias = t.base.join("alias");
        std::os::unix::fs::symlink(&t.root, &alias).expect("alias");
        t.root = alias;
        let hook = swap_at(&t, "Documents/inside", &t.host);
        Escape::refused(write_with(&t.root, "Documents/inside/planted.txt", b"x", &hook), "Documents/inside/planted.txt");
        assert_eq!(fs::read_dir(&t.host).expect("host").count(), 1, "nothing created outside");
    }

    #[cfg(unix)]
    #[test]
    fn a_parent_swapped_in_before_it_is_created_is_not_followed() {
        let t = Escape::new("race-create");
        let hook = swap_at(&t, "Documents/fresh", &t.host);
        Escape::refused(write_with(&t.root, "Documents/fresh/deep/planted.txt", b"x", &hook), "Documents/fresh/deep/planted.txt");
        assert_eq!(fs::read_dir(&t.host).expect("host").count(), 1, "mkdir did not follow the link");
    }

    #[cfg(unix)]
    #[test]
    fn the_last_component_swapped_for_a_symlink_is_not_followed() {
        let t = Escape::new("race-last");
        fs::write(t.root.join("Documents/plain.txt"), b"plain").expect("plain");
        let secret = t.host.join("secret.txt");
        let hook = swap_at(&t, "Documents/plain.txt", &secret);
        Escape::refused(read_with(&t.root, "Documents/plain.txt", &hook), "Documents/plain.txt");
        fs::remove_file(t.root.join("Documents/plain.txt")).expect("unlink");
        fs::write(t.root.join("Documents/plain.txt"), b"plain").expect("plain again");
        Escape::refused(write_with(&t.root, "Documents/plain.txt", b"x", &hook), "Documents/plain.txt");
        assert_eq!(fs::read(t.host.join("secret.txt")).expect("secret"), b"host secret");
    }

    #[cfg(unix)]
    #[test]
    fn a_file_where_a_directory_is_expected_is_not_an_escape() {
        let t = Escape::new("notdir");
        let err = write(&t.root, "Documents/inside/kept.txt/x", b"x").expect_err("not a dir");
        assert!(!err.starts_with("path escapes"), "{err}");
    }

    #[cfg(unix)]
    #[test]
    fn removing_a_tree_keeps_links_in_it_as_links() {
        let t = Escape::new("rm-tree");
        remove(&t.root, "Documents").expect("rm tree");
        assert!(!t.root.join("Documents").exists());
        assert_eq!(fs::read(t.host.join("secret.txt")).expect("target survives"), b"host secret");
    }

    #[test]
    fn a_missing_file_is_named_by_its_device_path_not_the_hosts() {
        let root = std::env::temp_dir().join(format!("sim-debug-missing-{}", std::process::id()));
        fs::create_dir_all(&root).expect("tmp");
        let host = root.to_string_lossy().into_owned();
        for err in [
            read(&root, "Documents/nope.txt").expect_err("read"),
            list(&root, "Documents/nope").expect_err("ls"),
            remove(&root, "Documents/nope.txt").expect_err("rm"),
        ] {
            assert!(err.starts_with("No such file or directory: Documents/nope"), "{err}");
            assert!(!err.contains(&host) && !err.contains("os error"), "{err}");
        }
        // Neighbors: a path that escapes still says so, and a read that works is unchanged.
        assert!(read(&root, "../x").expect_err("escape").starts_with("path escapes"));
        fs::write(root.join("here.txt"), b"x").expect("file");
        assert_eq!(read(&root, "here.txt").expect("read"), b"x");
        fs::remove_dir_all(root).ok();
    }

    #[test]
    fn list_read_write_remove_and_size() {
        let root = std::env::temp_dir().join(format!("sim-debug-test-{}", std::process::id()));
        fs::create_dir_all(&root).expect("tmp");
        write(&root, "a/b.txt", b"hello").expect("write");
        assert_eq!(read(&root, "a/b.txt").expect("read"), b"hello");
        assert_eq!(list(&root, "a").expect("list"), vec![Entry { name: "b.txt".into(), dir: false, bytes: 5 }]);
        assert_eq!(size(&root), 5);
        assert!(remove(&root, "").is_err());
        remove(&root, "a").expect("remove");
        assert!(list(&root, "").expect("list").is_empty());
        fs::remove_dir_all(root).ok();
    }

    #[test]
    fn apps_pairs_data_and_bundle_containers_by_the_callers_id() {
        let root = std::env::temp_dir().join(format!("sim-debug-apps-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("root");
        for (kind, dir, id) in
            [("Data", "D1", "com.b"), ("Data", "D2", "com.a"), ("Bundle", "B1", "com.a"), ("Bundle", "B2", "com.c"), ("Data", "D3", "")]
        {
            write(&root, &format!("Containers/{kind}/Application/{dir}/id"), id.as_bytes()).expect("write");
        }
        let id = |dir: &Path| fs::read_to_string(dir.join("id")).ok().filter(|s| !s.is_empty());
        let got = apps(&root, true, id);
        let at = |k: &str, d: &str| Some(format!("Containers/{k}/Application/{d}"));
        assert_eq!(
            got,
            vec![
                App {
                    bundle_id: "com.a".into(),
                    data: at("Data", "D2"),
                    bundle: at("Bundle", "B1"),
                    data_bytes: Some(5),
                    bundle_bytes: Some(5)
                },
                App { bundle_id: "com.b".into(), data: at("Data", "D1"), data_bytes: Some(5), ..App::default() },
                App { bundle_id: "com.c".into(), bundle: at("Bundle", "B2"), bundle_bytes: Some(5), ..App::default() },
            ],
            "a container whose id is None (D3) is left out"
        );
        // Without `sizes` nothing is measured: unknown (null), not 0 bytes (#4202).
        let unsized_apps = apps(&root, false, id);
        assert!(unsized_apps.iter().all(|a| a.data_bytes.is_none() && a.bundle_bytes.is_none()), "{unsized_apps:?}");
        assert_eq!(serde_json::to_value(&unsized_apps[1]).expect("json")["data_bytes"], serde_json::Value::Null);
        assert!(apps(&root.join("missing"), false, id).is_empty());
        fs::remove_dir_all(root).ok();
    }
}
