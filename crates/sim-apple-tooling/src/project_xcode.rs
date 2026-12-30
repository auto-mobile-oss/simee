//! The Xcode a project asks for (#3662): the nearest `.xcode-version`, or `.simee/tooling.toml` with
//! an `xcode` key, at or above a directory, and the installed Xcode it selects.
//!
//! The walk ends at the home folder or at a repository's root, whichever comes first (both are still
//! looked in): a file above them isn't this project's. The readers that only *protect* what a pin names
//! (`xcode_version::read_up`, `project_pins::read_up`) go on to the filesystem root, since keeping
//! too much is the safe side there.
//!
//! In one directory `.xcode-version` decides over `.simee/tooling.toml`, because other tools read it
//! too. A file that can't be read or doesn't parse ends the walk and selects nothing, with a warning:
//! a parent's file would select the wrong Xcode quietly.
//!
//! The digest a project has for a release's `.xip` is looked up apart from that ([`find_digest`]).
//!
//! [`pick`] follows AutoMobile's rule for a release that isn't installed: the newest installed Xcode
//! of the same major that is newer than the release, never an older one and never another major. A beta
//! stands in only when no final one can.
//! `scripts/xcode-env.sh` does the same for scripts.

use std::cmp::Reverse;
use std::io::Result as IoResult;
use std::path::{Path, PathBuf};

use sim_core::support::{Version, xcode_app};

use crate::project_pins::{self, ProjectPins};
use crate::xcode::{Candidate, Choice, Source, is_beta};
use crate::xcode_version::{self, XcodePin};

/// A project's file and the release it names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Wanted {
    pub file: PathBuf,
    /// The release, or why the file doesn't say one.
    pub pin: Result<XcodePin, String>,
    /// The `.simee/tooling.toml` beside a `.xcode-version`, when it names another release.
    pub other: Option<(PathBuf, String)>,
}

/// The digest a project has for a `.xip`, and the `.simee/tooling.toml` that has it. `None`: it has none.
/// `Err`: a file that may have it can't be read.
pub type Digest = Result<Option<(PathBuf, String)>, String>;

fn same(a: &XcodePin, b: &XcodePin) -> bool {
    (a.version, &a.prerelease) == (b.version, &b.prerelease)
}

/// What `read` gives for `file`; `None`: there is none.
fn text(read: &impl Fn(&Path) -> IoResult<String>, file: &Path) -> Option<Result<String, String>> {
    match read(file) {
        Err(e) if xcode_version::is_absent(&e) => None,
        other => Some(other.map_err(|e| format!("it couldn't be read: {e}"))),
    }
}

/// The digest for the `.xip` of the final release `version`: of the nearest `.simee/tooling.toml` with one whose
/// `xcode` names that release, or which has no `xcode` and lies beside a `.xcode-version` that does. It looks where
/// [`find`] may, but goes on past the file that decides the project's release: that may be another, or have no
/// digest. A `.simee/tooling.toml` that can't be read ends the walk, whatever release is asked for: it may name it.
pub fn find_digest(
    version: Version,
    start: &Path,
    home: Option<&Path>,
    read: impl Fn(&Path) -> IoResult<String>,
    is_repo: impl Fn(&Path) -> bool,
) -> Digest {
    let names = |pin: &XcodePin| pin.version == version && pin.prerelease.is_none();
    for dir in start.ancestors() {
        let file = dir.join(project_pins::DIR_NAME).join(project_pins::FILE_NAME);
        let pins = match text(&read, &file) {
            Some(t) => t.and_then(|t| project_pins::parse(&t).map_err(|e| e.0)).map_err(|e| format!("{}: {e}", file.display()))?,
            None => ProjectPins::default(),
        };
        if let Some(sha) = pins.xcode_xip_sha256 {
            let beside = dir.join(xcode_version::FILE_NAME);
            let named = match (&pins.xcode, text(&read, &beside)) {
                (Some(own), _) => names(own),
                (None, None) => false,
                (None, Some(t)) => {
                    let pin = t.and_then(|t| xcode_version::parse(&t).map_err(|e| e.to_string()));
                    names(&pin.map_err(|e| {
                        format!("{} has a digest, and which release it is of can't be told: {}: {e}", file.display(), beside.display())
                    })?)
                }
            };
            if named {
                return Ok(Some((file, sha)));
            }
        }
        if home == Some(dir) || is_repo(dir) {
            break;
        }
    }
    Ok(None)
}

/// The nearest `.simee/tooling.toml` whose digest [`find_digest`] passes over for every release, since neither it nor a
/// `.xcode-version` beside it names one. It looks in the same places.
pub fn find_unnamed_digest(
    start: &Path,
    home: Option<&Path>,
    read: impl Fn(&Path) -> IoResult<String>,
    is_repo: impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    for dir in start.ancestors() {
        let file = dir.join(project_pins::DIR_NAME).join(project_pins::FILE_NAME);
        let pins = text(&read, &file).and_then(Result::ok).and_then(|t| project_pins::parse(&t).ok());
        if pins.is_some_and(|p| p.xcode_xip_sha256.is_some() && p.xcode.is_none())
            && text(&read, &dir.join(xcode_version::FILE_NAME)).is_none()
        {
            return Some(file);
        }
        if home == Some(dir) || is_repo(dir) {
            return None;
        }
    }
    None
}

/// The nearest file that asks for an Xcode, from `start` up to `home` or the first directory `is_repo`
/// calls a repository's root. `read` gives a file's text; `NotFound` goes on.
pub fn find(
    start: &Path,
    home: Option<&Path>,
    read: impl Fn(&Path) -> IoResult<String>,
    is_repo: impl Fn(&Path) -> bool,
) -> Option<Wanted> {
    for dir in start.ancestors() {
        let toml_file = dir.join(project_pins::DIR_NAME).join(project_pins::FILE_NAME);
        let toml = text(&read, &toml_file).map(|t| t.and_then(|t| project_pins::parse(&t).map_err(|e| e.0)));
        let file = dir.join(xcode_version::FILE_NAME);
        if let Some(t) = text(&read, &file) {
            let pin = t.and_then(|t| xcode_version::parse(&t).map_err(|e| e.to_string()));
            let named = toml.and_then(Result::ok).and_then(|p| p.xcode);
            let other = match (&pin, named) {
                (Ok(pin), Some(o)) if !same(&o, pin) => Some((toml_file, o.raw)),
                _ => None,
            };
            return Some(Wanted { file, pin, other });
        }
        // One that says nothing about Xcode doesn't end the walk.
        let own = match toml {
            Some(Ok(pins)) => pins.xcode.map(Ok),
            Some(Err(e)) => Some(Err(e)),
            None => None,
        };
        if let Some(pin) = own {
            return Some(Wanted { file: toml_file, pin, other: None });
        }
        if home == Some(dir) || is_repo(dir) {
            return None;
        }
    }
    None
}

/// [`find`] over the real filesystem, a few `stat`s per directory. `start` has its links resolved, as
/// the working directory does.
pub fn read_up(start: &Path) -> Option<Wanted> {
    find(start, home().as_deref(), xcode_version::read_small, is_repo)
}

/// [`find_digest`] over the real filesystem, from a `start` as [`read_up`]'s.
pub fn read_digest_up(start: &Path, version: Version) -> Digest {
    find_digest(version, start, home().as_deref(), xcode_version::read_small, is_repo)
}

/// [`find_unnamed_digest`] over the real filesystem, from a `start` as [`read_up`]'s.
pub fn read_unnamed_digest_up(start: &Path) -> Option<PathBuf> {
    find_unnamed_digest(start, home().as_deref(), xcode_version::read_small, is_repo)
}

fn home() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").filter(|h| !h.is_empty()).map(PathBuf::from);
    home.map(|h| h.canonicalize().unwrap_or(h))
}

/// `.git` is a directory in a clone and a file in a worktree or a submodule.
fn is_repo(dir: &Path) -> bool {
    dir.join(".git").symlink_metadata().is_ok()
}

/// What a project's file selects.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pick {
    /// The Xcode, or `None` when the file is passed over.
    pub choice: Option<Choice>,
    /// What to tell the user: another release than the one named, or why the file is passed over.
    pub warning: Option<String>,
}

/// The Xcode in `pool` that `wanted` selects. Of several apps of one release the one simee's pin
/// names comes first, then `xcode-select`'s, then the smaller path; an app named a beta comes last
/// unless the project asks for a beta.
pub fn pick(wanted: &Wanted, pool: &[Candidate]) -> Pick {
    let file = wanted.file.display();
    let pin = match &wanted.pin {
        Ok(pin) => pin,
        Err(e) => return Pick { choice: None, warning: Some(format!("{file} doesn't select an Xcode: {e}")) },
    };
    let usable = || pool.iter().filter(|c| c.exists && c.simulator_kit).filter_map(|c| Some((c.version?, c)));
    let rank = |c: &Candidate| match c.source {
        Source::Pinned => 0,
        Source::Link | Source::XcodeSelect => 1,
        _ => 2,
    };
    let wants_beta = pin.prerelease.as_deref().is_some_and(|p| p.contains("beta"));
    let exact = usable().filter(|(v, _)| *v == pin.version).min_by_key(|(_, c)| (is_beta(&c.dir) != wants_beta, rank(c), c.dir.clone()));
    let newer = || {
        usable()
            .filter(|(v, _)| v.major == pin.version.major && *v > pin.version)
            .min_by_key(|(v, c)| (is_beta(&c.dir), Reverse(*v), rank(c), c.dir.clone()))
    };
    let names = format!("{file} pins Xcode {}", pin.raw);
    let Some((version, c)) = exact.or_else(newer) else {
        let warning = format!(
            "{names}, and neither it nor a newer {}.x is installed ({}): install it or change the file",
            pin.version.major,
            installed(pool)
        );
        return Pick { choice: None, warning: Some(warning) };
    };
    let mut warnings = Vec::new();
    if version != pin.version {
        let beta = if is_beta(&c.dir) { ", a beta by its name" } else { "" };
        warnings.push(format!("it isn't installed, so {version} stands in{beta}"));
    } else if is_beta(&c.dir) != wants_beta {
        let is = if wants_beta { "isn't a beta" } else { "is a beta" };
        warnings.push(format!("the {version} installed at {} {is} by its name", xcode_app(&c.dir).unwrap_or(&c.dir)));
    }
    if let Some((other, release)) = &wanted.other {
        warnings.push(format!("{} names {release} and is passed over", other.display()));
    }
    let reason = [names].into_iter().chain(warnings.iter().cloned()).collect::<Vec<_>>().join("; ");
    Pick {
        choice: Some(Choice { dir: c.dir.clone(), source: Source::Project, version: c.version, reason: reason.clone() }),
        warning: (!warnings.is_empty()).then_some(reason),
    }
}

/// The Xcodes in `pool`, for a message.
fn installed(pool: &[Candidate]) -> String {
    let mut have: Vec<_> = pool.iter().filter(|c| c.exists && xcode_app(&c.dir).is_some()).collect();
    have.sort_by_key(|c| (c.version, c.dir.clone()));
    have.dedup_by_key(|c| c.dir.clone());
    if have.is_empty() {
        return "no Xcode is".to_owned();
    }
    let one = |c: &&Candidate| {
        let version = c.version.map_or_else(|| "an unknown version".to_owned(), |v| v.to_string());
        if c.simulator_kit { version } else { format!("{version} without SimulatorKit") }
    };
    format!("installed: {}", have.iter().map(one).collect::<Vec<_>>().join(", "))
}

#[cfg(test)]
#[path = "project_xcode_tests.rs"]
mod tests;
