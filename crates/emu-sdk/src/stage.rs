//! Stage, then apply: an update downloads, verifies and unpacks beside the SDK first, and switches
//! the installed package in a separate step that keeps the copy it replaces for rollback.
//!
//! Layout, all on the SDK's volume so every switch is a rename:
//!
//! - `<sdk>/.downloads/staged/<package-path>/<revision>/package/`: the unpacked package, ready to
//!   apply, with [`STAGED_META`] beside it ([`StagedMeta`]). A stage is built in a directory of its
//!   own (`.tmp-<unique>`) and renamed into place whole, metadata included.
//! - `<sdk>/simee/previous/<package-path>/<revision>-<unique>/package/`: the copy an apply replaced,
//!   with [`PREVIOUS_META`] ([`PreviousMeta`]), written before the copy moves in. One per package,
//!   kept until the next successful apply of that package or [`RETENTION_DAYS`] days, whichever is
//!   first. Each entry has a name of its own, so a rollback never lands on the entry it restores.
//! - `<sdk>/.downloads/scratch/<package>/`: what a switch sets aside, deleted when it ends. A run
//!   that stopped part way leaves its scratch behind; the next one removes it ([`Sdk::prune`] too),
//!   except a directory marked [`KEPT`] because an undo couldn't put its contents back.
//! - `<sdk>/simee/locks/<package>.lock`: held while a package is staged, applied or rolled back.
//! - [`crate::Sdk::history`]: one [`HistoryEntry`] per line for every apply and rollback.
//!
//! The renderer keeps its revisions side by side instead (`crate::renderer`).
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};

use crate::{Download, Error, Result, Revision, Sdk, TempDir, install_dir, io};

/// Beside a staged package: what it is and where it came from.
pub const STAGED_META: &str = "staged.json";
/// Beside a rollback copy: what it was and when it was replaced.
pub const PREVIOUS_META: &str = "previous.json";
/// The package directory inside a staged or previous entry.
pub const PACKAGE_DIR: &str = "package";
/// In a scratch directory: an undo failed and it holds something to move back by hand, so no
/// cleanup removes it.
pub const KEPT: &str = "KEPT";
/// How long a rollback copy outlives the apply that replaced it, unless another apply of the same
/// package replaces it first.
pub const RETENTION_DAYS: u64 = 7;
/// [`RETENTION_DAYS`] as a duration.
pub const RETENTION: Duration = Duration::from_secs(RETENTION_DAYS * 24 * 3600);

/// The contents of [`STAGED_META`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StagedMeta {
    /// The repository package path (`system-images;android-36;google_apis;arm64-v8a`).
    pub package: String,
    pub revision: String,
    pub sha1: String,
    pub url: String,
    /// Seconds since the Unix epoch.
    pub staged_at: u64,
    /// Bytes the unpacked package takes (its files' lengths; holes count as their length).
    pub bytes: u64,
}

/// A package staged and ready to apply.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Staged {
    /// `<sdk>/.downloads/staged/<package-path>/<revision>`.
    pub dir: PathBuf,
    pub meta: StagedMeta,
}

impl Staged {
    /// The unpacked package that an apply moves into place.
    pub fn package_dir(&self) -> PathBuf {
        self.dir.join(PACKAGE_DIR)
    }
}

/// The contents of [`PREVIOUS_META`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreviousMeta {
    pub package: String,
    /// The replaced install's `Pkg.Revision` ([`normalize_revision`]d), when its
    /// `source.properties` names one.
    pub revision: Option<String>,
    /// Seconds since the Unix epoch.
    pub replaced_at: u64,
    /// The revision that replaced it.
    pub replaced_by: Option<String>,
}

/// A package's rollback copy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Previous {
    /// `<sdk>/simee/previous/<package-path>/<revision>-<unique>`.
    pub dir: PathBuf,
    pub meta: PreviousMeta,
}

impl Previous {
    /// The package as it was installed.
    pub fn package_dir(&self) -> PathBuf {
        self.dir.join(PACKAGE_DIR)
    }
}

/// What a history line records.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Apply,
    Rollback,
}

/// One line of [`crate::Sdk::history`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub action: Action,
    pub package: String,
    /// The revision installed before; `None` for a first install or an unknown revision.
    pub from: Option<String>,
    /// The revision installed after.
    pub to: Option<String>,
    /// Seconds since the Unix epoch.
    pub at: u64,
    /// Who asked: `install` (emu's provisioning), a CLI command, an MCP client, the desktop, a
    /// policy.
    pub who: String,
}

/// Appends `entry` to the history file at `path` (made with its directory when missing): what
/// [`crate::Sdk::history`] holds, also written for an Apple runtime `xcodebuild` installed (#6021).
pub fn append_history(path: &Path, entry: &HistoryEntry) -> std::io::Result<()> {
    use std::io::Write;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut line = serde_json::to_vec(entry)?;
    line.push(b'\n');
    // One write of one line: appends from concurrent processes don't interleave.
    std::fs::OpenOptions::new().create(true).append(true).open(path)?.write_all(&line)
}

/// The result of an apply or a rollback.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Applied {
    /// The installed package directory.
    pub dest: PathBuf,
    pub from: Option<String>,
    pub to: Option<String>,
    /// Where the replaced install was kept, if there was a complete one.
    pub previous: Option<PathBuf>,
}

/// Held while a package is staged, applied or rolled back; released on drop. Other processes and
/// threads that ask for the same package's lock wait for it.
#[derive(Debug)]
pub struct PackageLock {
    file: std::fs::File,
}

impl Drop for PackageLock {
    /// Unlocks before the file closes: a child forked meanwhile (any `Command` in the process)
    /// shares the open file until it execs, and closing alone would leave the lock held by it.
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

/// Seconds since the Unix epoch (0 before it).
pub fn unix_secs(t: SystemTime) -> u64 {
    t.duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Whether something replaced at `replaced_at` (Unix seconds) is past [`RETENTION`] at `now`.
pub fn past_retention(replaced_at: u64, now: SystemTime) -> bool {
    unix_secs(now).saturating_sub(replaced_at) >= RETENTION.as_secs()
}

/// A revision as [`Revision`] prints it, so `36.0.0` from a `source.properties` and `36` from a
/// repository manifest read the same. `37.0.0 rc1` becomes `37.0.0-rc1`. One that doesn't parse
/// stays as written.
pub fn normalize_revision(s: &str) -> String {
    let s = s.trim();
    s.replace(" rc", "-rc").parse::<Revision>().map_or_else(|_| s.to_owned(), |r| r.to_string())
}

/// `Pkg.Revision` from a package's `source.properties`, [`normalize_revision`]d.
pub fn installed_revision(dir: &Path) -> Option<String> {
    let text = std::fs::read_to_string(dir.join("source.properties")).ok()?;
    text.lines().filter_map(|l| l.split_once('=')).find(|(k, _)| k.trim() == "Pkg.Revision").map(|(_, v)| normalize_revision(v))
}

/// A name no other run, thread or earlier call is using: `<pid>-<nanos>-<n>`.
pub(crate) fn unique() -> String {
    static N: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    format!("{}-{nanos}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed))
}

/// Writes `value` as JSON to `path` through a temporary file, so a reader never sees half of it.
pub(crate) fn write_json(path: &Path, value: &impl Serialize) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(io(dir))?;
    }
    let text = serde_json::to_vec_pretty(value).map_err(|e| Error::Io(path.to_path_buf(), e.into()))?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, text).map_err(io(&tmp))?;
    std::fs::rename(&tmp, path).map_err(io(path))
}

fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Option<T> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

/// A path component that can't climb out of the directory it's joined to.
fn component(s: &str) -> String {
    let c: String = s.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') { c } else { '_' }).collect();
    if c.is_empty() || c.chars().all(|c| c == '.') { "unknown".to_owned() } else { c }
}

/// Whether `package` is a name sdkmanager could have: non-empty segments of `[A-Za-z0-9._-]`
/// joined by `;`, none of them `.` or `..`. Anything else could name a path outside simee's tree.
pub(crate) fn valid_package(package: &str) -> bool {
    !package.is_empty()
        && package.split(';').all(|seg| {
            !seg.is_empty() && seg != "." && seg != ".." && seg.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        })
}

/// Whether `dir`'s name is one simee made for an entry or a scratch directory:
/// `<label>-<pid>-<nanos>-<n>` (see [`unique`]).
fn is_entry_name(dir: &Path) -> bool {
    let Some(name) = dir.file_name().map(|n| n.to_string_lossy().into_owned()) else { return false };
    let mut parts = name.rsplitn(4, '-');
    let digits = |p: Option<&str>| p.is_some_and(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
    digits(parts.next()) && digits(parts.next()) && digits(parts.next()) && parts.next().is_some_and(|l| !l.is_empty())
}

/// Whether `path`'s last component starts with a dot: a directory being built, never an entry.
fn hidden(path: &Path) -> bool {
    path.file_name().is_some_and(|n| n.to_string_lossy().starts_with('.'))
}

/// Every directory under `root` (recursively) that holds `meta`, parsed. A directory that holds
/// it isn't searched further, and hidden ones (stages being built) aren't searched at all.
fn find_entries<T: for<'de> Deserialize<'de>>(root: &Path, meta: &str) -> Vec<(PathBuf, T)> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        if let Some(m) = read_json::<T>(&dir.join(meta)) {
            out.push((dir, m));
            continue;
        }
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        stack.extend(rd.flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_dir())).map(|e| e.path()).filter(|p| !hidden(p)));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// Bytes under `path`: file lengths, symlinks as themselves.
fn bytes_under(path: &Path) -> u64 {
    crate::renderer::disk_usage(path)
}

/// Removes `dir` and then each parent that's left empty, up to (not including) `stop`.
fn remove_with_empty_parents(dir: &Path, stop: &Path) {
    let _ = std::fs::remove_dir_all(dir);
    let mut p = dir.parent();
    while let Some(d) = p {
        if d == stop || !d.starts_with(stop) || std::fs::remove_dir(d).is_err() {
            break;
        }
        p = d.parent();
    }
}

/// The directories directly inside `dir`.
fn subdirs(dir: &Path) -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    rd.flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_dir())).map(|e| e.path()).collect()
}

/// Renames made so far, undone in reverse when a later step fails.
#[derive(Default)]
struct Moves(Vec<(PathBuf, PathBuf)>);

impl Moves {
    fn mv(&mut self, from: &Path, to: &Path) -> Result<()> {
        if let Some(dir) = to.parent() {
            std::fs::create_dir_all(dir).map_err(io(dir))?;
        }
        std::fs::rename(from, to).map_err(io(from))?;
        self.0.push((from.to_path_buf(), to.to_path_buf()));
        Ok(())
    }

    /// Puts every move back, newest first. False when one of them couldn't be (it says which).
    fn undo(self) -> bool {
        let mut all = true;
        for (from, to) in self.0.into_iter().rev() {
            if let Err(e) = std::fs::rename(&to, &from) {
                sim_core::serve_log::warn(
                    "emu_sdk",
                    &format!("warning: could not move {} back to {} ({e}); move it by hand", to.display(), from.display()),
                );
                all = false;
            }
        }
        all
    }
}

/// The note beside a package's lock file saying who holds the lock.
fn holder_path(lock: &Path) -> PathBuf {
    let mut p = lock.as_os_str().to_owned();
    p.push(".holder");
    PathBuf::from(p)
}

impl Sdk {
    /// `<sdk>/.downloads/staged`.
    pub fn staged_root(&self) -> PathBuf {
        self.downloads().join("staged")
    }

    /// `<sdk>/simee/previous`.
    pub fn previous_root(&self) -> PathBuf {
        self.root.join("simee/previous")
    }

    /// `<sdk>/.downloads/scratch`: one directory per package for what its switches set aside.
    fn scratch_root(&self) -> PathBuf {
        self.downloads().join("scratch")
    }

    /// The lock file of the package whose [`component`] is `slot`.
    pub(crate) fn lock_path(&self, slot: &str) -> PathBuf {
        self.root.join("simee/locks").join(format!("{slot}.lock"))
    }

    fn open_lock(&self, slot: &str) -> Result<std::fs::File> {
        let path = self.lock_path(slot);
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(io(dir))?;
        }
        std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(&path).map_err(io(&path))
    }

    /// Takes `package`'s install lock, waiting while another process or thread holds it.
    /// [`Sdk::stage`], [`Sdk::apply`], [`Sdk::rollback`] and [`Sdk::install`] take it themselves.
    pub fn lock_package(&self, package: &str) -> Result<PackageLock> {
        if !valid_package(package) {
            return Err(Error::BadPackage(package.to_owned()));
        }
        let slot = component(package);
        let path = self.lock_path(&slot);
        let file = self.open_lock(&slot)?;
        match file.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => {
                let holder = std::fs::read_to_string(holder_path(&path))
                    .ok()
                    .and_then(|s| s.lines().next().map(str::to_owned))
                    .filter(|h| !h.is_empty());
                let held = holder.map_or_else(String::new, |h| format!(", held by {h}"));
                self.say(&format!("waiting for another install of {package} (lock {}{held})", path.display()));
                file.lock().map_err(io(&path))?;
            }
            Err(std::fs::TryLockError::Error(e)) => return Err(io(&path)(e)),
        }
        // Who holds it, for the next caller that has to wait. Best effort. A sidecar file: Windows'
        // lock covers the whole lock file, so a second handle can't read a note written inside it.
        let note = format!("pid {} since {}\n", std::process::id(), unix_secs(SystemTime::now()));
        let _ = std::fs::write(holder_path(&path), note);
        Ok(PackageLock { file })
    }

    /// `package`'s install lock if nobody holds it right now (a stage, apply or rollback of it
    /// would), `None` when one does or the package id isn't valid. Cleanup uses it so it never
    /// removes what a switch is working on.
    pub fn try_lock_package(&self, package: &str) -> Option<PackageLock> {
        valid_package(package).then(|| self.try_lock_slot(&component(package))).flatten()
    }

    /// The lock of the package whose [`component`] is `slot`, if nobody holds it.
    fn try_lock_slot(&self, slot: &str) -> Option<PackageLock> {
        let file = self.open_lock(slot).ok()?;
        file.try_lock().ok()?;
        Some(PackageLock { file })
    }

    /// Removes `package`'s scratch directory and the scratch root when they're empty.
    fn tidy_scratch(&self, package: &str) {
        let root = self.scratch_root();
        if std::fs::remove_dir(root.join(component(package))).is_ok() {
            let _ = std::fs::remove_dir(root);
        }
    }

    /// A scratch directory for one switch of `package`, removed on drop.
    fn aside(&self, package: &str, what: &str) -> Result<TempDir> {
        let dir = self.scratch_root().join(component(package)).join(format!("{what}-{}", unique()));
        std::fs::create_dir_all(&dir).map_err(io(&dir))?;
        Ok(TempDir(dir))
    }

    /// A rollback entry for `package` (installed at `rel`) at `revision` that no other entry uses.
    fn new_previous_entry(&self, rel: &Path, revision: Option<&str>) -> PathBuf {
        self.previous_root().join(rel).join(format!("{}-{}", component(revision.unwrap_or("unknown")), unique()))
    }

    /// Where `package` at `revision` is staged.
    pub fn staged_dir(&self, package: &str, revision: &str) -> PathBuf {
        self.staged_root().join(install_dir(package)).join(component(revision))
    }

    /// Removes what earlier runs on `package` left behind: their scratch directories (except
    /// [`KEPT`] ones), stages they were building, and rollback entries with no record or no
    /// package. Only with `package`'s lock held, so nothing it removes is in use.
    fn sweep(&self, package: &str) -> Vec<PathBuf> {
        let mut gone = Vec::new();
        if !valid_package(package) {
            return gone;
        }
        for dir in subdirs(&self.scratch_root().join(component(package))) {
            if is_entry_name(&dir) && !dir.join(KEPT).exists() {
                gone.push(dir);
            }
        }
        for dir in subdirs(&self.staged_root().join(install_dir(package))) {
            if dir.file_name().is_some_and(|n| n.to_string_lossy().starts_with(".tmp-")) {
                gone.push(dir);
            }
        }
        for dir in subdirs(&self.previous_root().join(install_dir(package))) {
            if !is_entry_name(&dir) {
                continue;
            }
            let record = read_json::<PreviousMeta>(&dir.join(PREVIOUS_META));
            if record.as_ref().is_none_or(|m| m.package == package) && !(record.is_some() && dir.join(PACKAGE_DIR).is_dir()) {
                gone.push(dir);
            }
        }
        gone.retain(|dir| {
            let _ = std::fs::remove_dir_all(dir);
            !dir.exists()
        });
        for dir in &gone {
            self.say(&format!("removed {}, left by an earlier run", dir.display()));
        }
        self.tidy_scratch(package);
        gone
    }

    /// Downloads `d` (resuming a partial download), verifies it and unpacks it into its staged
    /// directory, without touching the installed package. A complete stage of the same archive
    /// (same sha1 and size) is reused; an interrupted one is redone. The archive is deleted
    /// afterwards. Holds the package's lock while it runs.
    pub fn stage(&self, d: &Download) -> Result<Staged> {
        let _lock = self.lock_package(&d.path)?;
        self.stage_locked(d, false, |_| Ok(()))
    }

    /// [`Sdk::stage`] with the package's lock already held, `prepare` run on the unpacked package
    /// and `allow_flat` as in [`Sdk::install_with`].
    pub(crate) fn stage_locked(&self, d: &Download, allow_flat: bool, prepare: impl FnOnce(&Path) -> Result<()>) -> Result<Staged> {
        self.sweep(&d.path);
        let dir = self.staged_dir(&d.path, &d.revision.to_string());
        if let Some(meta) = read_json::<StagedMeta>(&dir.join(STAGED_META))
            && meta.sha1 == d.sha1
            && dir.join(PACKAGE_DIR).is_dir()
            && bytes_under(&dir.join(PACKAGE_DIR)) == meta.bytes
        {
            self.say(&format!("{} r{} already staged", d.path, d.revision));
            return Ok(Staged { dir, meta });
        }
        let (_tmp, top, part) = self.unpack_package(d, allow_flat, prepare)?;
        // Built beside its final place and renamed there whole, so a staged directory is always
        // complete; a run that stops here leaves a hidden directory that the next one sweeps.
        let slot = dir.parent().map_or_else(|| self.staged_root(), Path::to_path_buf);
        let building = TempDir(slot.join(format!(".tmp-{}", unique())));
        std::fs::create_dir_all(&building.0).map_err(io(&building.0))?;
        let package = building.0.join(PACKAGE_DIR);
        std::fs::rename(&top, &package).map_err(io(&package))?;
        crate::local::write_marker(&package, &d.channel, &d.revision.to_string())?;
        let meta = StagedMeta {
            package: d.path.clone(),
            revision: d.revision.to_string(),
            sha1: d.sha1.clone(),
            url: d.url.clone(),
            staged_at: unix_secs(SystemTime::now()),
            bytes: bytes_under(&package),
        };
        write_json(&building.0.join(STAGED_META), &meta)?;
        // Whatever was in place is an interrupted or different stage of this revision.
        let scratch = self.aside(&d.path, "stage")?;
        if dir.symlink_metadata().is_ok() {
            let old = scratch.0.join("old");
            std::fs::rename(&dir, &old).map_err(io(&dir))?;
        }
        std::fs::rename(&building.0, &dir).map_err(io(&dir))?;
        building.keep();
        drop(scratch);
        self.tidy_scratch(&d.path);
        // The unpacked package is the cache; a system image archive is close to 2 GB.
        let _ = std::fs::remove_file(&part);
        Ok(Staged { dir, meta })
    }

    /// Every complete stage, by path.
    pub fn staged(&self) -> Vec<Staged> {
        find_entries::<StagedMeta>(&self.staged_root(), STAGED_META)
            .into_iter()
            .filter(|(dir, _)| dir.join(PACKAGE_DIR).is_dir())
            .map(|(dir, meta)| Staged { dir, meta })
            .collect()
    }

    /// Every rollback copy, by path.
    pub fn previous_all(&self) -> Vec<Previous> {
        find_entries::<PreviousMeta>(&self.previous_root(), PREVIOUS_META).into_iter().map(|(dir, meta)| Previous { dir, meta }).collect()
    }

    /// `package`'s rollback copy, if it has one (the newest, should there be several).
    pub fn previous(&self, package: &str) -> Option<Previous> {
        self.previous_entries(package).into_iter().filter(|p| p.package_dir().is_dir()).max_by_key(|p| p.meta.replaced_at)
    }

    /// The entries directly under `package`'s previous directory, complete or not.
    fn previous_entries(&self, package: &str) -> Vec<Previous> {
        if !valid_package(package) {
            return Vec::new();
        }
        subdirs(&self.previous_root().join(install_dir(package)))
            .into_iter()
            .filter_map(|dir| {
                let meta = read_json::<PreviousMeta>(&dir.join(PREVIOUS_META))?;
                (meta.package == package).then_some(Previous { dir, meta })
            })
            .collect()
    }

    /// Undoes `moves` after `e` and returns `e`. When every move went back, `created` (the
    /// rollback entry made for this switch) and `scratch` are removed. When one didn't, `scratch`
    /// may hold the only copy of something, so it is marked [`KEPT`], kept and named.
    fn fail(&self, moves: Moves, scratch: TempDir, created: Option<PathBuf>, e: Error) -> Error {
        if moves.undo() {
            if let Some(entry) = created {
                remove_with_empty_parents(&entry, &self.root.join("simee"));
            }
            drop(scratch);
        } else {
            let _ = std::fs::write(scratch.0.join(KEPT), "an undo failed: move what is here back by hand, then delete this directory\n");
            let kept = scratch.keep();
            sim_core::serve_log::warn(
                "emu_sdk",
                &format!("warning: {} holds what could not be moved back; it is kept until you move it by hand", kept.display()),
            );
        }
        e
    }

    /// Moves `staged` into place. A complete install it replaces becomes the package's rollback
    /// copy, and the rollback copy before it is deleted; an incomplete install is discarded. If a
    /// rename fails, every move made so far is undone and the install is as it was. The switch is
    /// recorded in [`Sdk::history`] with `who`, and rollback copies past retention are removed.
    /// Holds the package's lock while it runs.
    ///
    /// It doesn't check for running devices: callers decide whether the package is in use.
    pub fn apply(&self, staged: &Staged, who: &str) -> Result<Applied> {
        let _lock = self.lock_package(&staged.meta.package)?;
        self.apply_locked(staged, who)
    }

    /// [`Sdk::apply`] with the package's lock already held.
    pub(crate) fn apply_locked(&self, staged: &Staged, who: &str) -> Result<Applied> {
        let now = SystemTime::now();
        let package = &staged.meta.package;
        let src = staged.package_dir();
        if !src.is_dir() {
            return Err(Error::NotStaged(staged.dir.clone()));
        }
        self.sweep(package);
        let rel = install_dir(package);
        let dest = self.root.join(&rel);
        let to = Some(normalize_revision(&staged.meta.revision));
        // Listed before this apply makes its own entry.
        let superseded = self.previous_entries(package);
        let scratch = self.aside(package, "apply")?;
        let mut moves = Moves::default();
        let mut created = None;
        let result = (|| {
            let installed = self.is_installed(&rel);
            let from = installed.then(|| installed_revision(&dest)).flatten();
            let mut kept = None;
            if dest.symlink_metadata().is_ok() {
                if installed {
                    let entry = self.new_previous_entry(&rel, from.as_deref());
                    // The record first: a run that stops before the move leaves an entry with no
                    // package, which the next run removes; one that stops after it leaves a
                    // rollback copy that rollback can find.
                    let meta = PreviousMeta {
                        package: package.clone(),
                        revision: from.clone(),
                        replaced_at: unix_secs(now),
                        replaced_by: to.clone(),
                    };
                    created = Some(entry.clone());
                    write_json(&entry.join(PREVIOUS_META), &meta)?;
                    moves.mv(&dest, &entry.join(PACKAGE_DIR))?;
                    kept = Some(entry);
                } else {
                    moves.mv(&dest, &scratch.0.join("incomplete"))?;
                }
            }
            moves.mv(&src, &dest)?;
            Ok((from, kept))
        })();
        let (from, kept) = match result {
            Ok(r) => r,
            Err(e) => return Err(self.fail(moves, scratch, created, e)),
        };
        // The rollback copies this apply supersedes go last, so a run that stops before here
        // still has one. One that can't be moved stays, older than the new copy.
        for (i, old) in superseded.iter().enumerate() {
            if let Err(e) = std::fs::rename(&old.dir, scratch.0.join(format!("previous-{i}"))) {
                self.say(&format!("warning: could not remove the older rollback copy {} ({e})", old.dir.display()));
            }
        }
        drop(scratch);
        self.tidy_scratch(package);
        remove_with_empty_parents(&staged.dir, &self.downloads());
        self.record(&HistoryEntry {
            action: Action::Apply,
            package: package.clone(),
            from: from.clone(),
            to: to.clone(),
            at: unix_secs(now),
            who: who.to_owned(),
        });
        self.prune_previous(now, Some(package));
        Ok(Applied { dest, from, to, previous: kept })
    }

    /// Puts `package`'s rollback copy back in place. The install it replaces becomes the rollback
    /// copy in turn (so a rollback can itself be undone), with the same undo on failure as
    /// [`Sdk::apply`], and the switch is recorded with `who`. Holds the package's lock while it
    /// runs.
    pub fn rollback(&self, package: &str, who: &str) -> Result<Applied> {
        let _lock = self.lock_package(package)?;
        let now = SystemTime::now();
        self.sweep(package);
        let prev = self.previous(package).ok_or_else(|| Error::NoPrevious(package.to_owned()))?;
        let rel = install_dir(package);
        let dest = self.root.join(&rel);
        let to = prev.meta.revision.as_deref().map(normalize_revision);
        let scratch = self.aside(package, "rollback")?;
        let mut moves = Moves::default();
        let mut created = None;
        let result = (|| {
            let installed = self.is_installed(&rel);
            let from = installed.then(|| installed_revision(&dest)).flatten();
            let mut kept = None;
            if dest.symlink_metadata().is_ok() {
                if installed {
                    // A new entry, never `prev.dir`, even at the same revision.
                    let entry = self.new_previous_entry(&rel, from.as_deref());
                    let meta = PreviousMeta {
                        package: package.to_owned(),
                        revision: from.clone(),
                        replaced_at: unix_secs(now),
                        replaced_by: to.clone(),
                    };
                    created = Some(entry.clone());
                    write_json(&entry.join(PREVIOUS_META), &meta)?;
                    moves.mv(&dest, &entry.join(PACKAGE_DIR))?;
                    kept = Some(entry);
                } else {
                    moves.mv(&dest, &scratch.0.join("incomplete"))?;
                }
            }
            moves.mv(&prev.package_dir(), &dest)?;
            Ok((from, kept))
        })();
        let (from, kept) = match result {
            Ok(r) => r,
            Err(e) => return Err(self.fail(moves, scratch, created, e)),
        };
        drop(scratch);
        self.tidy_scratch(package);
        // The restored entry's record goes last; its package has already moved out. Never the
        // entry this rollback kept.
        if kept.as_ref() != Some(&prev.dir) {
            remove_with_empty_parents(&prev.dir, &self.root.join("simee"));
        }
        self.record(&HistoryEntry {
            action: Action::Rollback,
            package: package.to_owned(),
            from: from.clone(),
            to: to.clone(),
            at: unix_secs(now),
            who: who.to_owned(),
        });
        Ok(Applied { dest, from, to, previous: kept })
    }

    /// Removes what retention lets go of at `now`: rollback copies replaced
    /// [`RETENTION_DAYS`] or more days ago, and renderer revisions that are neither `current`
    /// nor its rollback copy within retention (`crate::renderer::expired`). Also removes what
    /// interrupted runs left behind (scratch directories, half-built stages, rollback entries
    /// with no package) for every package whose lock is free. Returns what was removed. It doesn't
    /// check for running devices: callers decide when it's safe.
    pub fn prune(&self, now: SystemTime) -> Vec<PathBuf> {
        let mut removed = Vec::new();
        let mut packages: Vec<String> = self.previous_all().into_iter().map(|p| p.meta.package).collect();
        packages.extend(self.staged().into_iter().map(|s| s.meta.package));
        packages.sort();
        packages.dedup();
        for package in &packages {
            if let Some(_lock) = self.try_lock_slot(&component(package)) {
                removed.extend(self.sweep(package));
            }
        }
        // Scratch directories of packages nothing else names.
        for slot in subdirs(&self.scratch_root()) {
            let Some(name) = slot.file_name().map(|n| n.to_string_lossy().into_owned()) else { continue };
            let Some(_lock) = self.try_lock_slot(&name) else { continue };
            for dir in subdirs(&slot).into_iter().filter(|d| !d.join(KEPT).exists()) {
                if std::fs::remove_dir_all(&dir).is_ok() {
                    removed.push(dir);
                }
            }
            let _ = std::fs::remove_dir(&slot);
        }
        let _ = std::fs::remove_dir(self.scratch_root());
        removed.extend(self.prune_previous(now, None));
        for r in crate::renderer::expired(&self.root, now) {
            if std::fs::remove_dir_all(&r.dir).is_ok() {
                self.say(&format!("removed renderer r{}", r.marker.revision));
                removed.push(r.dir);
            }
        }
        for r in crate::fork::expired(&self.root) {
            if std::fs::remove_dir_all(&r.dir).is_ok() {
                self.say(&format!("removed gfxstream release {}", r.marker.release));
                removed.push(r.dir);
            }
        }
        removed
    }

    /// Removes rollback copies past retention at `now`: `held`'s (whose lock the caller holds) and
    /// those of packages whose lock is free.
    fn prune_previous(&self, now: SystemTime, held: Option<&str>) -> Vec<PathBuf> {
        let root = self.root.join("simee");
        let mut removed = Vec::new();
        for p in self.previous_all().into_iter().filter(|p| past_retention(p.meta.replaced_at, now)) {
            let _lock = if held == Some(p.meta.package.as_str()) {
                None
            } else {
                match self.try_lock_slot(&component(&p.meta.package)) {
                    Some(l) => Some(l),
                    None => continue,
                }
            };
            remove_with_empty_parents(&p.dir, &root);
            if !p.dir.exists() {
                self.say(&format!("removed the rollback copy of {} ({})", p.meta.package, p.dir.display()));
                removed.push(p.dir);
            }
        }
        removed
    }

    /// Appends `entry` to [`Sdk::history`]. Best effort: a switch that happened isn't undone
    /// because its record couldn't be written, but it says so.
    pub(crate) fn record(&self, entry: &HistoryEntry) {
        let path = &self.history;
        if let Err(e) = append_history(path, entry) {
            sim_core::serve_log::warn(
                "emu_sdk",
                &format!(
                    "warning: could not record the {} of {} in {} ({e})",
                    if entry.action == Action::Apply { "apply" } else { "rollback" },
                    entry.package,
                    path.display()
                ),
            );
        }
    }

    /// Every line of [`Sdk::history`] that parses, oldest first.
    pub fn history_entries(&self) -> Vec<HistoryEntry> {
        let Ok(text) = std::fs::read_to_string(&self.history) else { return Vec::new() };
        text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> sim_core::scratch::Scratch {
        sim_core::scratch::Scratch::new(&format!("emu-sdk-{name}"))
    }

    /// A failed rename undoes the ones before it, newest first, so nothing is left half moved.
    #[test]
    fn a_failed_move_puts_earlier_ones_back() {
        let dir = tmp("moves");
        std::fs::create_dir_all(dir.join("a")).expect("a");
        std::fs::create_dir_all(dir.join("b")).expect("b");
        std::fs::write(dir.join("file"), "x").expect("file");
        let mut moves = Moves::default();
        moves.mv(&dir.join("a"), &dir.join("x/a")).expect("a moves");
        moves.mv(&dir.join("b"), &dir.join("x/b")).expect("b moves");
        // A file can't be a directory's parent.
        assert!(moves.mv(&dir.join("x/a"), &dir.join("file/a")).is_err());
        let all = moves.undo();
        let back = (dir.join("a").is_dir(), dir.join("b").is_dir(), dir.join("x/a").exists(), dir.join("x/b").exists());
        let _ = std::fs::remove_dir_all(&dir);
        assert!(all);
        assert_eq!(back, (true, true, false, false));
    }

    /// When an undo can't put something back, the scratch directory (which may hold the only
    /// rollback copy) is kept and marked, and no later cleanup removes it.
    #[test]
    fn a_failed_undo_keeps_the_scratch_directory() {
        let dir = tmp("undo-fails");
        let mut sdk = Sdk::new(dir.join("sdk")).expect("sdk");
        sdk.quiet = true;
        let scratch = sdk.aside("platform-tools", "apply").expect("aside");
        let path = scratch.0.clone();
        std::fs::create_dir_all(path.join("previous-0/package")).expect("copy");
        std::fs::write(path.join("previous-0/package/adb"), "adb 36\n").expect("adb");
        // A move whose destination is gone can't be undone.
        let moves = Moves(vec![(dir.join("was-here"), dir.join("gone"))]);
        let created = sdk.previous_root().join("platform-tools/36-x");
        std::fs::create_dir_all(&created).expect("entry");
        let e = sdk.fail(moves, scratch, Some(created.clone()), Error::NoPrevious("platform-tools".into()));
        assert!(matches!(e, Error::NoPrevious(_)));
        let kept = (path.join("previous-0/package/adb").is_file(), path.join(KEPT).is_file(), created.is_dir());
        // Neither the next run's sweep nor prune removes it.
        let _lock = sdk.lock_package("platform-tools").expect("lock");
        sdk.sweep("platform-tools");
        drop(_lock);
        sdk.prune(SystemTime::now());
        let survives = path.join("previous-0/package/adb").is_file();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(kept, (true, true, true), "the scratch and the entry both stay");
        assert!(survives, "a kept scratch directory survives cleanup");
    }

    /// A second caller for a held package says it is waiting (who holds it, where), through the
    /// progress hook too, then proceeds once the holder lets go.
    #[test]
    fn a_waiting_lock_says_who_holds_it() {
        use std::sync::{Arc, Mutex};
        let dir = tmp("lock-wait");
        let mut sdk = Sdk::new(dir.join("sdk")).expect("sdk");
        sdk.quiet = true;
        let said = Arc::new(Mutex::new(Vec::<String>::new()));
        let s = Arc::clone(&said);
        sdk.hooks.progress = Some(Arc::new(move |m| s.lock().expect("lock").push(m.to_owned())));
        let first = sdk.lock_package("platform-tools").expect("lock");
        let sdk = Arc::new(sdk);
        let second = {
            let sdk = Arc::clone(&sdk);
            std::thread::spawn(move || drop(sdk.lock_package("platform-tools").expect("second lock")))
        };
        let started = std::time::Instant::now();
        while said.lock().expect("lock").is_empty() && started.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(10));
        }
        let lines = said.lock().expect("lock").clone();
        drop(first);
        second.join().expect("second finishes once the first lets go");
        let _ = std::fs::remove_dir_all(&dir);
        let [line] = lines.as_slice() else { panic!("one waiting line: {lines:?}") };
        assert!(line.starts_with("waiting for another install of platform-tools (lock "), "{line}");
        assert!(line.contains(&format!("held by pid {} since ", std::process::id())), "{line}");
    }

    /// Names that aren't sdkmanager's are refused before any filesystem work, and delete nothing.
    #[test]
    fn bad_package_names_are_refused_and_delete_nothing() {
        let dir = tmp("bad-names");
        let mut sdk = Sdk::new(dir.join("sdk")).expect("sdk");
        sdk.quiet = true;
        let image = sdk.previous_root().join("system-images/android-36/google_apis/36-1-2-3");
        std::fs::create_dir_all(image.join("package")).expect("entry");
        let record = image.join(PREVIOUS_META);
        std::fs::write(&record, "{}").expect("record");
        let renderer = sdk.root().join("simee/renderer/37.0.0");
        std::fs::create_dir_all(&renderer).expect("renderer");
        for name in ["", "system-images/", "../x", "../renderer", "/etc", "a;;b", "a;..;b", ".", "a b", ";", "a;"] {
            let r = sdk.rollback(name, "test");
            assert!(matches!(r, Err(Error::BadPackage(_))), "{name:?}: {r:?}");
            assert!(matches!(sdk.lock_package(name), Err(Error::BadPackage(_))), "{name:?}");
            assert!(sdk.sweep(name).is_empty(), "{name:?}");
        }
        // A real package name that is a prefix of other packages' paths isn't a package of its own.
        assert!(matches!(sdk.rollback("system-images", "test"), Err(Error::NoPrevious(_))));
        let survives = (image.join("package").is_dir(), record.is_file(), renderer.is_dir());
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(survives, (true, true, true));
    }

    /// `sweep` removes only directories named like simee's own, and never another package's.
    #[test]
    fn sweep_removes_only_simee_named_directories() {
        let dir = tmp("sweep-names");
        let mut sdk = Sdk::new(dir.join("sdk")).expect("sdk");
        sdk.quiet = true;
        let base = sdk.previous_root().join("system-images");
        let theirs = base.join("android-36/arm64"); // another package's install dir, no record
        let stray = base.join("not-ours");
        let ours = base.join("36-1234-5678-0"); // simee's own, no record
        for d in [&theirs, &stray, &ours] {
            std::fs::create_dir_all(d.join("package")).expect("dir");
        }
        let lock = sdk.lock_package("system-images").expect("lock");
        let gone = sdk.sweep("system-images");
        drop(lock);
        let left = (theirs.is_dir(), stray.is_dir(), ours.exists());
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(gone, vec![ours]);
        assert_eq!(left, (true, true, false));
    }

    #[test]
    fn package_and_entry_names() {
        assert!(valid_package("system-images;android-36;google_apis;arm64-v8a"));
        assert!(valid_package("platform-tools"));
        assert!(!valid_package("a/b") && !valid_package("a\\b") && !valid_package("a;b/../c"));
        assert!(is_entry_name(Path::new("x/37.0.3-1-2-3")));
        assert!(is_entry_name(Path::new("x/rollback-1-2-3")));
        assert!(!is_entry_name(Path::new("x/android-36")));
        assert!(!is_entry_name(Path::new("x/1-2-3")));
        assert!(!is_entry_name(Path::new("x/a-1-2-b")));
    }

    /// The lock is exclusive across open files, so across threads and processes.
    #[test]
    fn the_package_lock_excludes_others_until_dropped() {
        let dir = tmp("lock");
        let sdk = Sdk::new(dir.join("sdk")).expect("sdk");
        let lock = sdk.lock_package("system-images;android-36;google_apis;arm64-v8a").expect("lock");
        let slot = component("system-images;android-36;google_apis;arm64-v8a");
        assert!(sdk.try_lock_slot(&slot).is_none(), "held");
        assert!(sdk.try_lock_slot("platform-tools").is_some(), "another package's lock is separate");
        drop(lock);
        let free = sdk.try_lock_slot(&slot).is_some();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(free, "released on drop");
    }

    #[test]
    fn revisions_read_the_same_however_written() {
        assert_eq!(normalize_revision("36.0.0"), "36");
        assert_eq!(normalize_revision(" 36 "), "36");
        assert_eq!(normalize_revision("37.0.3"), "37.0.3");
        assert_eq!(normalize_revision("37.0.0 rc1"), "37.0.0-rc1");
        assert_eq!(normalize_revision("37.0.0-rc1"), "37.0.0-rc1");
        assert_eq!(normalize_revision("weird"), "weird");
    }

    #[test]
    fn unique_names_differ() {
        assert_ne!(unique(), unique());
    }

    #[test]
    fn components_cannot_climb_out() {
        assert_eq!(component("37.0.3"), "37.0.3");
        assert_eq!(component("37.0.3 rc1"), "37.0.3_rc1");
        assert_eq!(component(".."), "unknown");
        assert_eq!(component("../x"), ".._x");
        assert_eq!(component(""), "unknown");
    }
}
