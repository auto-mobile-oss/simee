//! Stage, then apply: an update downloads, verifies and unpacks beside the SDK first, and switches
//! the installed package in a separate step that keeps the copy it replaces for rollback.
//!
//! Layout, all on the SDK's volume so every switch is a rename:
//!
//! - `<sdk>/.downloads/staged/<package-path>/<revision>/package/`: the unpacked package, ready to
//!   apply, with [`STAGED_META`] beside it ([`StagedMeta`]). The metadata is written last, so a
//!   directory without it is an interrupted stage and is redone.
//! - `<sdk>/simee/previous/<package-path>/<revision>/package/`: the copy an apply replaced, with
//!   [`PREVIOUS_META`] ([`PreviousMeta`]). One per package, kept until the next successful apply
//!   of that package or [`RETENTION_DAYS`] days, whichever is first.
//! - [`crate::Sdk::history`]: one [`HistoryEntry`] per line for every apply and rollback.
//!
//! The renderer keeps its revisions side by side instead (`crate::renderer`).
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};

use crate::{Download, Error, Result, Sdk, install_dir, io};

/// Beside a staged package: what it is and where it came from.
pub const STAGED_META: &str = "staged.json";
/// Beside a rollback copy: what it was and when it was replaced.
pub const PREVIOUS_META: &str = "previous.json";
/// The package directory inside a staged or previous entry.
pub const PACKAGE_DIR: &str = "package";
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
    /// The replaced install's `Pkg.Revision`, when its `source.properties` names one.
    pub revision: Option<String>,
    /// Seconds since the Unix epoch.
    pub replaced_at: u64,
    /// The revision that replaced it.
    pub replaced_by: Option<String>,
}

/// A package's rollback copy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Previous {
    /// `<sdk>/simee/previous/<package-path>/<revision>`.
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

/// Seconds since the Unix epoch (0 before it).
pub fn unix_secs(t: SystemTime) -> u64 {
    t.duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Whether something replaced at `replaced_at` (Unix seconds) is past [`RETENTION`] at `now`.
pub fn past_retention(replaced_at: u64, now: SystemTime) -> bool {
    unix_secs(now).saturating_sub(replaced_at) >= RETENTION.as_secs()
}

/// `Pkg.Revision` from a package's `source.properties`.
pub fn installed_revision(dir: &Path) -> Option<String> {
    let text = std::fs::read_to_string(dir.join("source.properties")).ok()?;
    text.lines().filter_map(|l| l.split_once('=')).find(|(k, _)| k.trim() == "Pkg.Revision").map(|(_, v)| v.trim().to_owned())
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

/// Every directory under `root` (recursively) that holds `meta`, parsed. A directory that holds
/// it isn't searched further.
fn find_entries<T: for<'de> Deserialize<'de>>(root: &Path, meta: &str) -> Vec<(PathBuf, T)> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        if let Some(m) = read_json::<T>(&dir.join(meta)) {
            out.push((dir, m));
            continue;
        }
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        stack.extend(rd.flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_dir())).map(|e| e.path()));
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

    fn undo(self) {
        for (from, to) in self.0.into_iter().rev() {
            if let Err(e) = std::fs::rename(&to, &from) {
                eprintln!("warning: could not move {} back to {} ({e}); move it by hand", to.display(), from.display());
            }
        }
    }
}

/// A scratch directory under the download cache, removed on drop.
fn aside(sdk: &Sdk, what: &str) -> Result<crate::TempDir> {
    let nanos = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|t| t.subsec_nanos()).unwrap_or(0);
    let dir = sdk.downloads().join(format!("{what}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).map_err(io(&dir))?;
    Ok(crate::TempDir(dir))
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

    /// Where `package` at `revision` is staged.
    pub fn staged_dir(&self, package: &str, revision: &str) -> PathBuf {
        self.staged_root().join(install_dir(package)).join(component(revision))
    }

    /// Downloads `d` (resuming a partial download), verifies it and unpacks it into its staged
    /// directory, without touching the installed package. A complete stage of the same archive
    /// (same sha1) is reused; an interrupted one is redone. The archive is deleted afterwards.
    pub fn stage(&self, d: &Download) -> Result<Staged> {
        self.stage_with(d, false, |_| Ok(()))
    }

    /// [`Sdk::stage`], with `prepare` run on the unpacked package and `allow_flat` as in
    /// [`Sdk::install_with`].
    pub(crate) fn stage_with(&self, d: &Download, allow_flat: bool, prepare: impl FnOnce(&Path) -> Result<()>) -> Result<Staged> {
        let dir = self.staged_dir(&d.path, &d.revision.to_string());
        if let Some(meta) = read_json::<StagedMeta>(&dir.join(STAGED_META))
            && meta.sha1 == d.sha1
            && dir.join(PACKAGE_DIR).is_dir()
        {
            self.say(&format!("{} r{} already staged", d.path, d.revision));
            return Ok(Staged { dir, meta });
        }
        let (_tmp, top, part) = self.unpack_package(d, allow_flat, prepare)?;
        // Whatever was here is an interrupted or different stage of this revision.
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).map_err(io(&dir))?;
        let package = dir.join(PACKAGE_DIR);
        std::fs::rename(&top, &package).map_err(io(&package))?;
        // The unpacked package is the cache; a system image archive is close to 2 GB.
        let _ = std::fs::remove_file(&part);
        let meta = StagedMeta {
            package: d.path.clone(),
            revision: d.revision.to_string(),
            sha1: d.sha1.clone(),
            url: d.url.clone(),
            staged_at: unix_secs(SystemTime::now()),
            bytes: bytes_under(&package),
        };
        write_json(&dir.join(STAGED_META), &meta)?;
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
        let slot = self.previous_root().join(install_dir(package));
        let Ok(rd) = std::fs::read_dir(&slot) else { return Vec::new() };
        rd.flatten()
            .filter_map(|e| {
                let dir = e.path();
                let meta = read_json::<PreviousMeta>(&dir.join(PREVIOUS_META))?;
                (meta.package == package).then_some(Previous { dir, meta })
            })
            .collect()
    }

    /// Moves `staged` into place. A complete install it replaces becomes the package's rollback
    /// copy, and the rollback copy before it is deleted; an incomplete install is discarded. If a
    /// rename fails, every move made so far is undone and the install is as it was. The switch is
    /// recorded in [`Sdk::history`] with `who`, and rollback copies past retention are removed.
    ///
    /// It doesn't check for running devices: callers decide whether the package is in use.
    pub fn apply(&self, staged: &Staged, who: &str) -> Result<Applied> {
        let now = SystemTime::now();
        let package = &staged.meta.package;
        let src = staged.package_dir();
        if !src.is_dir() {
            return Err(Error::NotStaged(staged.dir.clone()));
        }
        let rel = install_dir(package);
        let dest = self.root.join(&rel);
        let scratch = aside(self, "apply")?;
        let mut moves = Moves::default();
        let result = (|| {
            // The rollback copy this apply supersedes, out of the way first.
            for (i, old) in self.previous_entries(package).iter().enumerate() {
                moves.mv(&old.dir, &scratch.0.join(format!("previous-{i}")))?;
            }
            let installed = self.is_installed(&rel);
            let from = installed.then(|| installed_revision(&dest)).flatten();
            let mut kept = None;
            if dest.symlink_metadata().is_ok() {
                if installed {
                    let entry = self.previous_root().join(&rel).join(component(from.as_deref().unwrap_or("unknown")));
                    // An entry without metadata is debris from an interrupted apply.
                    let _ = std::fs::remove_dir_all(&entry);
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
            Err(e) => {
                moves.undo();
                return Err(e);
            }
        };
        let to = Some(staged.meta.revision.clone());
        if let Some(entry) = &kept {
            let meta =
                PreviousMeta { package: package.clone(), revision: from.clone(), replaced_at: unix_secs(now), replaced_by: to.clone() };
            if let Err(e) = write_json(&entry.join(PREVIOUS_META), &meta) {
                self.say(&format!(
                    "warning: the replaced {package} at {} has no {PREVIOUS_META} ({e}); delete it by hand",
                    entry.display()
                ));
            }
        }
        drop(scratch);
        remove_with_empty_parents(&staged.dir, &self.downloads());
        self.record(&HistoryEntry {
            action: Action::Apply,
            package: package.clone(),
            from: from.clone(),
            to: to.clone(),
            at: unix_secs(now),
            who: who.to_owned(),
        });
        self.prune_previous(now);
        Ok(Applied { dest, from, to, previous: kept })
    }

    /// Puts `package`'s rollback copy back in place. The install it replaces becomes the rollback
    /// copy in turn (so a rollback can itself be undone), with the same undo on failure as
    /// [`Sdk::apply`], and the switch is recorded with `who`.
    pub fn rollback(&self, package: &str, who: &str) -> Result<Applied> {
        let now = SystemTime::now();
        let prev = self.previous(package).ok_or_else(|| Error::NoPrevious(package.to_owned()))?;
        let rel = install_dir(package);
        let dest = self.root.join(&rel);
        let scratch = aside(self, "rollback")?;
        let mut moves = Moves::default();
        let incoming = scratch.0.join("incoming");
        let result = (|| {
            moves.mv(&prev.dir, &incoming)?;
            let installed = self.is_installed(&rel);
            let from = installed.then(|| installed_revision(&dest)).flatten();
            let mut kept = None;
            if dest.symlink_metadata().is_ok() {
                if installed {
                    let entry = self.previous_root().join(&rel).join(component(from.as_deref().unwrap_or("unknown")));
                    let _ = std::fs::remove_dir_all(&entry);
                    moves.mv(&dest, &entry.join(PACKAGE_DIR))?;
                    kept = Some(entry);
                } else {
                    moves.mv(&dest, &scratch.0.join("incomplete"))?;
                }
            }
            moves.mv(&incoming.join(PACKAGE_DIR), &dest)?;
            Ok((from, kept))
        })();
        let (from, kept) = match result {
            Ok(r) => r,
            Err(e) => {
                moves.undo();
                return Err(e);
            }
        };
        let to = prev.meta.revision.clone();
        if let Some(entry) = &kept {
            let meta =
                PreviousMeta { package: package.to_owned(), revision: from.clone(), replaced_at: unix_secs(now), replaced_by: to.clone() };
            if let Err(e) = write_json(&entry.join(PREVIOUS_META), &meta) {
                self.say(&format!(
                    "warning: the replaced {package} at {} has no {PREVIOUS_META} ({e}); delete it by hand",
                    entry.display()
                ));
            }
        }
        drop(scratch);
        remove_with_empty_parents(&prev.dir, &self.root.join("simee"));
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
    /// nor its rollback copy within retention (`crate::renderer::expired`). Returns what was
    /// removed. It doesn't check for running devices: callers decide when it's safe.
    pub fn prune(&self, now: SystemTime) -> Vec<PathBuf> {
        let mut removed = self.prune_previous(now);
        for r in crate::renderer::expired(&self.root, now) {
            if std::fs::remove_dir_all(&r.dir).is_ok() {
                self.say(&format!("removed renderer r{}", r.marker.revision));
                removed.push(r.dir);
            }
        }
        removed
    }

    /// Removes rollback copies past retention at `now`.
    fn prune_previous(&self, now: SystemTime) -> Vec<PathBuf> {
        let root = self.root.join("simee");
        let mut removed = Vec::new();
        for p in self.previous_all().into_iter().filter(|p| past_retention(p.meta.replaced_at, now)) {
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
        use std::io::Write;
        let path = &self.history;
        let write = || -> std::io::Result<()> {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            let mut line = serde_json::to_vec(entry)?;
            line.push(b'\n');
            // One write of one line: appends from concurrent processes don't interleave.
            std::fs::OpenOptions::new().create(true).append(true).open(path)?.write_all(&line)
        };
        if let Err(e) = write() {
            eprintln!(
                "warning: could not record the {} of {} in {} ({e})",
                if entry.action == Action::Apply { "apply" } else { "rollback" },
                entry.package,
                path.display()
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

    /// A failed rename undoes the ones before it, newest first, so nothing is left half moved.
    #[test]
    fn a_failed_move_puts_earlier_ones_back() {
        let dir = std::env::temp_dir().join(format!("emu-sdk-moves-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("a")).expect("a");
        std::fs::create_dir_all(dir.join("b")).expect("b");
        std::fs::write(dir.join("file"), "x").expect("file");
        let mut moves = Moves::default();
        moves.mv(&dir.join("a"), &dir.join("x/a")).expect("a moves");
        moves.mv(&dir.join("b"), &dir.join("x/b")).expect("b moves");
        // A file can't be a directory's parent.
        assert!(moves.mv(&dir.join("x/a"), &dir.join("file/a")).is_err());
        moves.undo();
        let back = (dir.join("a").is_dir(), dir.join("b").is_dir(), dir.join("x/a").exists(), dir.join("x/b").exists());
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(back, (true, true, false, false));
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
