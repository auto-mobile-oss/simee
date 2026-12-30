//! An Xcode's `.xip` through the user's own browser (#3662): the one address that may be opened, and the wait
//! for the file in the browser's download folder.
//!
//! - **The address** is simee's: `https://developer.apple.com`, with a path of Apple's download server that
//!   [`find`] checked character by character. The release list names the path only, so nothing in it can open
//!   another site.
//! - **The sign-in** is Apple's page in the user's browser. simee opens the page and looks at a folder: it sees
//!   no Apple Account, no password and no cookie, and asks for none.
//! - **The wait** ([`wait`]) takes a file named for the release that is whole by the archive's own table and
//!   didn't change between two looks. One that was there before counts. It is found, never moved or deleted;
//!   whether it is Apple's is checked by [`crate::xcode_install`], which reads its own copy.
//!
//! What touches the host besides reading that folder is a [`Desk`], so a test opens no browser.

use std::fs::{self, File};
use std::io::{self, BufReader, ErrorKind};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use sim_core::support::Version;

use crate::xcode_install::{Fail, Flavor, pick, release_of};
use crate::xcode_releases::{Release, SOURCE_URL};
use crate::xip::{self, XipError};

/// Apple's page of every download, for a person.
pub const PAGE: &str = "https://developer.apple.com/download/all/";
/// Signs in when the browser has no session, then downloads the file at the path.
const GATE: &str = "https://developer.apple.com/services-account/download?path=";
/// Where the list's addresses are; only what follows is used.
const SERVER: &str = "https://download.developer.apple.com";
/// Every Xcode's folder on that server.
const FOLDER: &str = "/Developer_Tools/";

/// How often the folder is looked at.
pub const PAUSE: Duration = Duration::from_secs(2);
/// A partial file not written to for this long is one the browser gave up on.
const STALE: Duration = Duration::from_secs(120);

/// A release's `.xip` on Apple's server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Download {
    pub version: Version,
    /// The oldest macOS the release runs on, as the list has it.
    pub requires: Option<String>,
    /// `/Developer_Tools/Xcode_27.2/Xcode_27.2.xip`, checked.
    path: String,
}

impl Download {
    /// What the browser opens.
    pub fn url(&self) -> String {
        format!("{GATE}{}", self.path)
    }

    /// The name the browser saves it as.
    pub fn file(&self) -> &str {
        self.path.rsplit('/').next().unwrap_or(&self.path)
    }
}

/// The path of `address` when it is Apple's server's, in its Xcode folder, of letters, digits, `_`, `-` and `.`
/// alone, and names the final release `version`.
fn checked(address: &str, version: Version) -> Option<&str> {
    let path = address.strip_prefix(SERVER)?;
    let rest = path.strip_prefix(FOLDER)?;
    let plain = |s: &str| !s.is_empty() && !s.starts_with('.') && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b));
    let file = rest.rsplit('/').next()?;
    (path.len() <= 200 && rest.split('/').all(plain) && release_of(file)?.0 == version).then_some(path)
}

/// Where Apple has the final release `version`, for this kind of Mac.
pub fn find(releases: &[Release], version: Version, arm64: bool) -> Result<Download, String> {
    let by_hand = format!("download it yourself from {PAGE} and name the file with `xip` (`--xip`)");
    let of: Vec<&Release> = releases.iter().filter(|r| r.version == version && r.channel.is_final()).collect();
    if of.is_empty() {
        return Err(format!("the release list ({SOURCE_URL}) has no final Xcode {version}: `simee tooling xcode list` shows what it has"));
    }
    let mut paths: Vec<(&str, &Release)> = of.iter().filter_map(|r| Some((checked(r.download.as_deref()?, version)?, *r))).collect();
    paths.sort_by_key(|(p, _)| *p);
    paths.dedup_by_key(|(p, _)| *p);
    if paths.is_empty() {
        return Err(format!(
            "the release list ({SOURCE_URL}) gives no address for Xcode {version} that is an Xcode on Apple's download server, so nothing is opened: {by_hand}"
        ));
    }
    let names: Vec<String> = paths.iter().map(|(p, _)| p.rsplit('/').next().unwrap_or(p).to_owned()).collect();
    let name = pick(&names, version, arm64).map_err(|e| format!("Apple's downloads for this Mac: {e}; {by_hand}"))?;
    let (path, release) = paths.iter().find(|(p, _)| p.rsplit('/').next() == Some(name)).ok_or("no download")?;
    Ok(Download { version, requires: release.requires.clone(), path: (*path).to_owned() })
}

/// The newest final release in the list.
pub fn newest(releases: &[Release]) -> Option<Version> {
    releases.iter().filter(|r| r.channel.is_final()).map(|r| r.version).max()
}

/// Which Macs the `.xip` called `name` is for, when it is one of the release `version`: Apple's name, with spaces
/// for its underscores, or a browser's numbered copy of either (`Xcode_27.2 (1).xip`, `Xcode_27.2-2.xip`).
pub fn named_for(name: &str, version: Version) -> Option<Flavor> {
    let name = name.to_ascii_lowercase().replace(' ', "_");
    let stem = name.strip_suffix(".xip")?;
    let of = |stem: &str| release_of(&format!("{stem}.xip")).filter(|(v, _)| *v == version).map(|(_, f)| f);
    of(stem).or_else(|| of(uncopied(stem)?))
}

/// `stem` without the number a browser gave a copy.
fn uncopied(stem: &str) -> Option<&str> {
    let (rest, number) = match stem.strip_suffix(')') {
        Some(s) => s.rsplit_once('(')?,
        None => stem.rsplit_once(['-', '_'])?,
    };
    let number = (1..=4).contains(&number.len()) && number.bytes().all(|b| b.is_ascii_digit());
    number.then(|| rest.trim_end_matches('_'))
}

/// Whether `name` is what a browser calls the release while it downloads: Safari's `.download` (a folder),
/// Chrome's `.crdownload`, Firefox's `.part` (`Xcode_27.2.Ab3dE6gH.xip.part` too), Opera's `.opdownload`.
fn partial(name: &str, version: Version) -> bool {
    let name = name.to_ascii_lowercase();
    let Some(whole) = [".download", ".crdownload", ".part", ".opdownload"].iter().find_map(|end| name.strip_suffix(end)) else {
        return false;
    };
    let tagged = || {
        let (rest, tag) = whole.strip_suffix(".xip")?.rsplit_once('.')?;
        (tag.len() >= 6 && tag.bytes().all(|b| b.is_ascii_alphanumeric())).then(|| format!("{rest}.xip"))
    };
    named_for(whole, version).is_some() || tagged().is_some_and(|n| named_for(&n, version).is_some())
}

/// Whether the file at `path` has every byte its own table of contents counts.
fn whole(path: &Path) -> io::Result<bool> {
    let file = File::open(path)?;
    let len = file.metadata()?.len();
    match xip::read_xar(&mut BufReader::new(file)) {
        Ok(xar) => {
            let mut ends = xar.files.iter().map(|f| (f.offset, f.length)).chain(xar.checksum.iter().map(|c| (c.offset, c.size)));
            let held = |(offset, length): (u64, u64)| {
                xar.heap_start.checked_add(offset).and_then(|at| at.checked_add(length)).is_some_and(|end| end <= len)
            };
            Ok(xar.find("Content").is_some() && ends.all(held))
        }
        Err(XipError::Io(e)) => Err(e),
        Err(_) => Ok(false),
    }
}

/// A whole `.xip` of the release.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Whole {
    path: PathBuf,
    len: u64,
    modified: SystemTime,
    flavor: Flavor,
}

/// What a look at the folder saw of the release.
#[derive(Debug, Default)]
struct Look {
    /// Best first: the one for this kind of Mac, then the newest.
    whole: Vec<Whole>,
    /// The bytes of a download that is being written.
    coming: Option<u64>,
    /// A file with the release's name that isn't whole.
    unfinished: Option<PathBuf>,
}

fn look(folder: &Path, version: Version, arm64: bool) -> io::Result<Look> {
    let mut out = Look::default();
    let entries = match fs::read_dir(folder) {
        Ok(e) => e,
        // The browser makes it.
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(out),
        Err(e) => return Err(e),
    };
    for entry in entries {
        let entry = entry?;
        let Ok(name) = entry.file_name().into_string() else { continue };
        let flavor = named_for(&name, version);
        if flavor.is_none() && !partial(&name, version) {
            continue;
        }
        let path = entry.path();
        // It may go at any moment: a browser renames what it finished.
        let Ok(meta) = fs::metadata(&path) else { continue };
        let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        if let Some(flavor) = flavor {
            if !meta.is_file() || (flavor == Flavor::AppleSilicon && !arm64) {
                continue;
            }
            match whole(&path) {
                Ok(true) => {
                    out.whole.push(Whole { path, len: meta.len(), modified, flavor });
                    continue;
                }
                Ok(false) => out.unfinished = Some(path.clone()),
                Err(e) if e.kind() == ErrorKind::PermissionDenied => return Err(e),
                Err(_) => continue,
            }
        }
        // Safari's is a folder with the file in it.
        let (len, modified) = if meta.is_dir() {
            let inner = fs::read_dir(&path).into_iter().flatten().flatten().filter_map(|e| e.metadata().ok());
            inner.fold((0, modified), |(len, at), m| (len + m.len(), at.max(m.modified().unwrap_or(at))))
        } else {
            (meta.len(), modified)
        };
        // A time ahead of the clock counts as now.
        if SystemTime::now().duration_since(modified).unwrap_or_default() < STALE {
            out.coming = Some(out.coming.unwrap_or(0).max(len));
        }
    }
    let rank = |f: Flavor| match f {
        Flavor::AppleSilicon => 0,
        Flavor::Universal => 1,
        Flavor::Plain => 2,
    };
    out.whole.sort_by_key(|w| (rank(w.flavor), std::cmp::Reverse(w.modified)));
    Ok(out)
}

/// The user's screen and the call that waits, so a test answers for both.
pub trait Desk {
    /// Why no browser can be opened for the user here; `None`: one can.
    fn no_browser(&self) -> Option<String>;
    /// Opens `url` in the user's default browser.
    fn open(&self, url: &str) -> Result<(), String>;
    /// Time since some fixed moment.
    fn now(&self) -> Duration;
    fn pause(&self, time: Duration);
    fn canceled(&self) -> bool;
    /// `waited` of `limit` seconds, and what it waits for.
    fn step(&self, waited: u64, limit: u64, message: &str);
}

/// How a wait ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Found {
    /// The whole file.
    File { path: PathBuf, opened: bool },
    /// Not yet: the user downloads it, and another call goes on.
    NotYet { why: Why, opened: bool, unfinished: Option<PathBuf> },
}

/// Why there is no file yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Why {
    /// No browser can be opened for the user from here.
    NoBrowser(String),
    /// The download folder can't be read, so a file in it wouldn't be seen.
    Unreadable(String),
    /// The time is up. `coming`: a download was still being written.
    Time { limit: Duration, coming: bool },
}

/// Finds the `.xip` of `download` in `folder`, after opening its page when neither the file nor a running download
/// of it is there. Waits up to `limit`, and longer only for the second look at a file that is there.
pub fn wait(desk: &dyn Desk, download: &Download, folder: &Path, limit: Duration, arm64: bool) -> Result<Found, Fail> {
    let start = desk.now();
    let (mut asked, mut opened) = (false, false);
    let mut before: Vec<Whole> = Vec::new();
    loop {
        if desk.canceled() {
            return Err(Fail::Canceled);
        }
        let look = match look(folder, download.version, arm64) {
            Ok(l) => l,
            Err(e) => return Ok(Found::NotYet { why: Why::Unreadable(e.to_string()), opened, unfinished: None }),
        };
        if let Some(same) = look.whole.iter().find(|w| before.contains(w)) {
            return Ok(Found::File { path: same.path.clone(), opened });
        }
        let not_yet = |why: Why, opened: bool| Ok(Found::NotYet { why, opened, unfinished: look.unfinished.clone() });
        if look.whole.is_empty() && look.coming.is_none() && !asked {
            asked = true;
            let refused = desk.no_browser().or_else(|| desk.open(&download.url()).err());
            if let Some(why) = refused {
                return not_yet(Why::NoBrowser(why), false);
            }
            opened = true;
        }
        let waited = desk.now().saturating_sub(start);
        let last = if look.whole.is_empty() { limit } else { limit + PAUSE * 2 };
        if waited >= last {
            return not_yet(Why::Time { limit, coming: look.coming.is_some() || !look.whole.is_empty() }, opened);
        }
        let message = match look.coming {
            _ if !look.whole.is_empty() => format!("{} is there: making sure it is finished", download.file()),
            Some(bytes) => format!("your browser downloads {}: {:.1} GB so far", download.file(), bytes as f64 / 1e9),
            None => format!("sign in to Apple in your browser and let it save {} in {}", download.file(), folder.display()),
        };
        desk.step(waited.as_secs().min(limit.as_secs()), limit.as_secs(), &message);
        before = look.whole;
        desk.pause(PAUSE);
    }
}

/// Why no browser window would reach the user: `var` reads the environment, `session` is what `launchctl
/// managername` says (`Aqua` with a desktop).
pub fn no_desktop(var: &dyn Fn(&str) -> bool, root: bool, container: bool, session: Option<&str>) -> Option<String> {
    let why = if container {
        "simee runs in a container"
    } else if ["SSH_CONNECTION", "SSH_CLIENT", "SSH_TTY"].iter().any(|v| var(v)) {
        "simee runs over SSH"
    } else if root {
        "simee runs as root, whose browser isn't yours"
    } else if session.map(str::trim) != Some("Aqua") {
        "simee runs without a desktop session"
    } else {
        return None;
    };
    Some(why.to_owned())
}

#[cfg(test)]
#[path = "xcode_download_tests.rs"]
mod tests;
