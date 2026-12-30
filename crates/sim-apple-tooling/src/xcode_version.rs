//! A project's `.xcode-version` pin (#3662), in `xcodes`' convention: a file holding one release
//! name, `15.4`, `16.0 Beta 3` or `16.1 Release Candidate`, found by walking up from the working
//! directory. Pure parsing plus a walk over a caller-supplied reader; `read_up` is the one file read.

use std::io::{Error, ErrorKind, Read, Result as IoResult};
use std::path::{Path, PathBuf};

use sim_core::support::Version;

/// The file's name.
pub const FILE_NAME: &str = ".xcode-version";

/// The most of a project file that is read: they name a few releases.
pub(crate) const MAX_FILE: u64 = 64 * 1024;

/// The release a `.xcode-version` names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct XcodePin {
    /// The line as written, trimmed.
    pub raw: String,
    pub version: Version,
    /// What follows the number (`Beta 3`, `Release Candidate`), lower-cased and single-spaced;
    /// `None` for a final release.
    pub prerelease: Option<String>,
}

/// Why a `.xcode-version` could not be read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PinError {
    Empty,
    /// The first word is not `major[.minor[.patch]]`.
    NotAVersion(String),
    /// The file is there and couldn't be read.
    Unreadable(String),
}

impl std::fmt::Display for PinError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PinError::Unreadable(e) => write!(f, "{FILE_NAME} couldn't be read: {e}"),
            PinError::Empty => write!(f, "{FILE_NAME} is empty"),
            PinError::NotAVersion(w) => write!(f, "{FILE_NAME} names {w:?}, which is not a version like 16.2"),
        }
    }
}

impl std::error::Error for PinError {}

/// Parse the file's text: the first line that isn't blank or a `#` comment.
pub fn parse(text: &str) -> Result<XcodePin, PinError> {
    let line = text
        .lines()
        .map(|l| l.trim().trim_start_matches('\u{feff}').trim())
        .find(|l| !l.is_empty() && !l.starts_with('#'))
        .ok_or(PinError::Empty)?;
    let mut words = line.split_whitespace();
    let first = words.next().unwrap_or_default();
    let version = Version::parse(first).ok_or_else(|| PinError::NotAVersion(first.to_string()))?;
    let rest = words.collect::<Vec<_>>().join(" ").to_lowercase();
    Ok(XcodePin { raw: line.to_string(), version, prerelease: (!rest.is_empty()).then_some(rest) })
}

/// A pin and where it was found, which is what the pin explains itself with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FoundPin {
    pub file: PathBuf,
    pub pin: Result<XcodePin, PinError>,
}

/// The nearest `.xcode-version` at or above `start`; `read` gives a file's text, `NotFound` when it
/// doesn't exist. A file that exists but can't be read or doesn't parse stops the walk: it is the project's pin,
/// and falling through to a parent's would select the wrong Xcode quietly.
pub fn find(start: &Path, read: impl Fn(&Path) -> IoResult<String>) -> Option<FoundPin> {
    start.ancestors().find_map(|dir| {
        let file = dir.join(FILE_NAME);
        match read(&file) {
            Ok(text) => Some(FoundPin { file, pin: parse(&text) }),
            Err(e) if is_absent(&e) => None,
            Err(e) => Some(FoundPin { file, pin: Err(PinError::Unreadable(e.to_string())) }),
        }
    })
}

/// Whether a read failed because there is no such file (`NotADirectory`: a folder on its path is a file).
pub(crate) fn is_absent(e: &Error) -> bool {
    matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory)
}

/// The text of a regular file of at most [`MAX_FILE`] bytes: a pipe by that name would block.
pub(crate) fn read_small(file: &Path) -> IoResult<String> {
    if !std::fs::metadata(file)?.is_file() {
        return Err(Error::new(ErrorKind::InvalidInput, "it isn't a file"));
    }
    let mut text = String::new();
    std::fs::File::open(file)?.take(MAX_FILE + 1).read_to_string(&mut text)?;
    if text.len() as u64 > MAX_FILE {
        return Err(Error::new(ErrorKind::InvalidData, format!("it is larger than {MAX_FILE} bytes")));
    }
    Ok(text)
}

/// [`find`] over the real filesystem.
pub fn read_up(start: &Path) -> Option<FoundPin> {
    find(start, read_small)
}

impl FoundPin {
    /// One sentence for `tooling_xcode`'s answer.
    pub fn explain(&self) -> String {
        match &self.pin {
            Ok(p) => format!("{} in {}", p.raw, self.file.display()),
            Err(e) => format!("{} ({e})", self.file.display()),
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn a_release_prerelease_and_comments() {
        let p = parse("15.4\n").unwrap();
        assert_eq!((p.version, p.prerelease), (Version::new(15, 4, 0), None));
        let p = parse("# pinned\n\n  16.0   Beta  3 \r\n16.1\n").unwrap();
        assert_eq!(p.version, Version::new(16, 0, 0));
        assert_eq!(p.prerelease.as_deref(), Some("beta 3"));
        assert_eq!(p.raw, "16.0   Beta  3");
        assert_eq!(parse("\u{feff}26.2.1").unwrap().version, Version::new(26, 2, 1));
    }

    #[test]
    fn bad_files_say_why() {
        assert_eq!(parse(""), Err(PinError::Empty));
        assert_eq!(parse("# only\n  \n"), Err(PinError::Empty));
        assert_eq!(parse("latest"), Err(PinError::NotAVersion("latest".into())));
        assert_eq!(parse("1.2.3.4"), Err(PinError::NotAVersion("1.2.3.4".into())));
    }

    fn files<'a>(list: &'a [(&'a str, &'a str)]) -> impl Fn(&Path) -> IoResult<String> + 'a {
        move |p| list.iter().find(|(f, _)| Path::new(f) == p).map(|(_, t)| t.to_string()).ok_or_else(|| ErrorKind::NotFound.into())
    }

    #[test]
    fn the_nearest_file_wins() {
        let read = files(&[("/work/.xcode-version", "15.4"), ("/work/app/.xcode-version", "16.2")]);
        let f = find(Path::new("/work/app/src"), &read).unwrap();
        assert_eq!(f.file, Path::new("/work/app/.xcode-version"));
        assert_eq!(f.pin.unwrap().version, Version::new(16, 2, 0));
        let f = find(Path::new("/work/other"), &read).unwrap();
        assert_eq!(f.file, Path::new("/work/.xcode-version"));
        assert!(find(Path::new("/elsewhere"), &read).is_none());
    }

    #[test]
    fn an_unreadable_pin_stops_the_walk() {
        let read = files(&[("/work/.xcode-version", "15.4"), ("/work/app/.xcode-version", "soon")]);
        let f = find(Path::new("/work/app"), read).unwrap();
        assert_eq!(f.pin, Err(PinError::NotAVersion("soon".into())));
        assert!(f.explain().contains("not a version"));
    }

    #[test]
    fn explains_where_it_came_from() {
        let f = find(Path::new("/p"), files(&[("/p/.xcode-version", "16.0 Beta 3")])).unwrap();
        // Built as `find` builds it, so the separator is the platform's (`\` on Windows).
        let file = Path::new("/p").join(FILE_NAME);
        assert_eq!(f.explain(), format!("16.0 Beta 3 in {}", file.display()));
    }

    #[test]
    fn reads_the_real_filesystem() {
        let d = std::env::temp_dir().join(format!("simee-xcver-{}", std::process::id()));
        std::fs::create_dir_all(d.join("a/b")).unwrap();
        std::fs::write(d.join(FILE_NAME), "26.2\n").unwrap();
        let f = read_up(&d.join("a/b")).unwrap();
        assert_eq!(f.file, d.join(FILE_NAME));
        assert_eq!(f.pin.unwrap().version, Version::new(26, 2, 0));
        // One that is there and can't be read is reported, never taken for absent.
        std::fs::create_dir_all(d.join("a").join(FILE_NAME)).unwrap();
        let f = read_up(&d.join("a/b")).unwrap();
        assert_eq!(f.file, d.join("a").join(FILE_NAME));
        assert!(f.explain().contains("couldn't be read: it isn't a file"), "{}", f.explain());
        std::fs::write(d.join("a/b").join(FILE_NAME), "#".repeat(MAX_FILE as usize + 1)).unwrap();
        assert!(read_up(&d.join("a/b")).unwrap().explain().contains("larger than"));
        std::fs::remove_dir_all(&d).ok();
    }
}
