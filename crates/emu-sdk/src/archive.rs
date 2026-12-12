//! The SDK's zip archives, read in-process (#3671): one code path on every host, so Windows (which
//! ships no `unzip`) and minimal Linux images provision like a Mac. Member names that would leave
//! the destination are refused, every member's CRC-32 is checked as it is read, Unix modes are
//! kept, and a symlink member is a link on unix and a copy of its target on Windows (where a link
//! needs Developer Mode or an elevated process).

use std::fs::File;
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};

use zip::ZipArchive;
use zip::read::ZipFile;

use crate::{Error, Result, io, unsafe_member, write_sparse};

/// An open zip archive.
pub(crate) struct Archive {
    path: PathBuf,
    zip: ZipArchive<BufReader<File>>,
}

/// What [`Archive::extract`] does with a member.
type Keep<'a> = &'a dyn Fn(&str) -> bool;

/// Says whether the caller gave up; [`Error::Canceled`] stops an extraction between reads.
pub(crate) type Canceled<'a> = &'a dyn Fn() -> Result<()>;

impl Archive {
    pub(crate) fn open(path: &Path) -> Result<Archive> {
        let file = File::open(path).map_err(io(path))?;
        let zip = ZipArchive::new(BufReader::new(file)).map_err(|e| bad(path, e))?;
        Ok(Archive { path: path.to_path_buf(), zip })
    }

    /// Every member's name in archive order, directories excluded. An archive holding a member
    /// that would leave the destination (absolute, a drive, `..`) is refused whole.
    pub(crate) fn members(&self) -> Result<Vec<String>> {
        let mut names = Vec::with_capacity(self.zip.len());
        for name in self.zip.file_names() {
            let name = name.map_err(|e| bad(&self.path, e))?;
            if unsafe_member(&name) {
                return Err(Error::Command(format!(
                    "{} holds the member '{name}', which would leave the install directory",
                    self.path.display()
                )));
            }
            if !name.ends_with('/') {
                names.push(name.into_owned());
            }
        }
        Ok(names)
    }

    /// Unpacks every member `keep` accepts into `dest`, keeping directories, Unix modes and
    /// symlinks. Returns how many files and links were written.
    pub(crate) fn extract(&mut self, dest: &Path, keep: Keep, canceled: Canceled) -> Result<usize> {
        // Refuses the archive before anything is written.
        self.members()?;
        let mut count = 0;
        #[cfg(windows)]
        let mut links = Vec::new();
        for i in 0..self.zip.len() {
            canceled()?;
            let mut entry = self.zip.by_index(i).map_err(|e| bad(&self.path, e))?;
            let name = entry.name().map_err(|e| bad(&self.path, e))?.into_owned();
            if !keep(&name) {
                continue;
            }
            let out = dest.join(&name);
            if entry.is_dir() {
                std::fs::create_dir_all(&out).map_err(io(&out))?;
                continue;
            }
            if let Some(dir) = out.parent() {
                std::fs::create_dir_all(dir).map_err(io(dir))?;
            }
            if entry.is_symlink() {
                let mut target = String::new();
                entry.read_to_string(&mut target).map_err(|e| member_error(&self.path, &name, e))?;
                if !link_stays_inside(&name, &target) {
                    return Err(Error::Command(format!(
                        "{} holds the link '{name}' -> '{target}', which points out of the install directory",
                        self.path.display()
                    )));
                }
                #[cfg(unix)]
                std::os::unix::fs::symlink(&target, &out).map_err(io(&out))?;
                #[cfg(windows)]
                links.push((out, target));
                count += 1;
                continue;
            }
            let mut file = File::create(&out).map_err(io(&out))?;
            std::io::copy(&mut Watched { inner: &mut entry, canceled }, &mut file).map_err(|e| read_error(&self.path, &name, e))?;
            #[cfg(unix)]
            if let Some(mode) = entry.unix_mode().map(|m| m & 0o7777).filter(|m| *m != 0) {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&out, std::fs::Permissions::from_mode(mode & 0o777)).map_err(io(&out))?;
            }
            count += 1;
        }
        // After every file is out, so a link's target is there whatever the archive's order.
        #[cfg(windows)]
        for (out, target) in links {
            let src = out.parent().unwrap_or(dest).join(&target);
            std::fs::copy(&src, &out).map_err(io(&src))?;
        }
        Ok(count)
    }

    /// Unpacks the file `member` to `out`, writing only its non-zero blocks ([`write_sparse`]).
    /// Returns the file's length and the bytes written.
    pub(crate) fn extract_sparse(&mut self, member: &str, out: &Path, canceled: Canceled) -> Result<(u64, u64)> {
        if let Some(dir) = out.parent() {
            std::fs::create_dir_all(dir).map_err(io(dir))?;
        }
        let mut entry = self.zip.by_name(member).map_err(|e| bad(&self.path, e))?;
        let file = File::create(out).map_err(io(out))?;
        write_sparse(Watched { inner: &mut entry, canceled }, &file).map_err(|e| read_error(&self.path, member, e))
    }

    /// Unpacks the file `member` to `out`.
    pub(crate) fn extract_member(&mut self, member: &str, out: &Path) -> Result<()> {
        let mut entry = self.zip.by_name(member).map_err(|e| bad(&self.path, e))?;
        let mut file = File::create(out).map_err(io(out))?;
        std::io::copy(&mut entry, &mut file).map_err(|e| member_error(&self.path, member, e))?;
        Ok(())
    }
}

/// A member's reader that stops with [`Error::Canceled`] (carried in an `io::Error`) once the
/// caller gives up: an image member is gigabytes.
struct Watched<'a, 'z, R: Read> {
    inner: &'a mut ZipFile<'z, R>,
    canceled: Canceled<'a>,
}

impl<R: Read> Read for Watched<'_, '_, R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if (self.canceled)().is_err() {
            return Err(std::io::Error::other(CANCELED));
        }
        self.inner.read(buf)
    }
}

const CANCELED: &str = "simee: unpack canceled";

/// A read error, or the cancel [`Watched`] carried out of the copy.
fn read_error(archive: &Path, member: &str, e: std::io::Error) -> Error {
    if e.get_ref().is_some_and(|inner| inner.to_string() == CANCELED) {
        return Error::Canceled;
    }
    member_error(archive, member, e)
}

fn member_error(archive: &Path, member: &str, e: std::io::Error) -> Error {
    Error::Command(format!("unpacking {member} from {} failed: {e}", archive.display()))
}

fn bad(archive: &Path, e: zip::result::ZipError) -> Error {
    Error::Command(format!("{} isn't a readable zip archive: {e}", archive.display()))
}

/// Whether a link at `member` to `target` resolves inside the directory the archive unpacks into.
fn link_stays_inside(member: &str, target: &str) -> bool {
    let b = target.as_bytes();
    if target.is_empty() || target.starts_with(['/', '\\']) || (b.len() >= 2 && b[1] == b':') {
        return false;
    }
    // Depth below the destination of the link's directory, then walk the target from there.
    let mut depth = member.split(['/', '\\']).filter(|c| !c.is_empty()).count() as i64 - 1;
    for c in target.split(['/', '\\']) {
        match c {
            "" | "." => {}
            ".." => depth -= 1,
            _ => depth += 1,
        }
        if depth < 0 {
            return false;
        }
    }
    true
}

/// Whether `name` matches the `unzip`-style wildcard `pattern`: `*` is any run of characters
/// (`/` included, as unzip matches by default) and `?` one character.
pub fn wildcard(pattern: &str, name: &str) -> bool {
    let (p, n): (Vec<char>, Vec<char>) = (pattern.chars().collect(), name.chars().collect());
    let (mut pi, mut ni) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while ni < n.len() {
        match p.get(pi) {
            Some('*') => {
                star = Some((pi, ni));
                pi += 1;
            }
            Some(&c) if c == '?' || c == n[ni] => {
                pi += 1;
                ni += 1;
            }
            _ => match star {
                Some((sp, sn)) => {
                    pi = sp + 1;
                    ni = sn + 1;
                    star = Some((sp, sn + 1));
                }
                None => return false,
            },
        }
    }
    p[pi..].iter().all(|&c| c == '*')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wildcards_match_like_unzip() {
        assert!(wildcard("emulator/lib64/*", "emulator/lib64/libx.so"));
        assert!(wildcard("emulator/lib64/*", "emulator/lib64/qt/lib/QtCore.dylib"), "a star crosses directories");
        assert!(wildcard("emulator/lib64/qt/*", "emulator/lib64/qt/lib/QtCore.dylib"));
        assert!(!wildcard("emulator/lib64/qt/*", "emulator/lib64/libqt.so"));
        assert!(wildcard("emulator/LICENSE", "emulator/LICENSE"));
        assert!(!wildcard("emulator/LICENSE", "emulator/LICENSE.txt"));
        assert!(wildcard("a?c*", "abc"));
        assert!(wildcard("*.img", "x86_64/system.img"));
        assert!(!wildcard("*.img", "x86_64/system.img.zst"));
        assert!(wildcard("*", ""));
    }

    #[test]
    fn links_must_resolve_inside_the_destination() {
        assert!(link_stays_inside("emulator/lib64/libp.dylib", "libp.28.dylib"));
        assert!(link_stays_inside("emulator/lib64/libp.dylib", "../lib/libp.dylib"));
        assert!(link_stays_inside("a/b/c", "../../x"));
        assert!(!link_stays_inside("a/b/c", "../../../x"));
        assert!(!link_stays_inside("top", "../etc/passwd"));
        assert!(!link_stays_inside("a/link", "/etc/passwd"));
        assert!(!link_stays_inside("a/link", "C:\\Windows"));
        assert!(!link_stays_inside("a/link", ""));
    }
}
