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
        let mut links: Vec<(PathBuf, String)> = Vec::new();
        for i in 0..self.zip.len() {
            canceled()?;
            let mut entry = self.zip.by_index(i).map_err(|e| bad(&self.path, e))?;
            let name = entry.name().map_err(|e| bad(&self.path, e))?.into_owned();
            if !keep(&name) {
                continue;
            }
            // Nothing is written through a link an earlier member made: a chain of links that each
            // stay inside on paper (`a/b` -> `..`, then `a/b/c` -> `../..`) would otherwise carry a
            // later file out of the directory.
            refuse_through_link(&self.path, dest, &name)?;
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
        for (out, target) in &links {
            let src = out.parent().unwrap_or(dest).join(target);
            // A copy stands in for a link, and only a file's: a link to a directory (`..` included)
            // would need a real symlink.
            if !src.is_file() {
                return Err(Error::Command(format!(
                    "{} holds the link '{}' -> '{target}', which isn't to a file in the archive: Windows unpacks a link as a copy of its file",
                    self.path.display(),
                    out.strip_prefix(dest).unwrap_or(out).display()
                )));
            }
            std::fs::copy(&src, out).map_err(io(&src))?;
        }
        // Each link resolved through every other: one that lands outside, by any chain, is refused.
        #[cfg(unix)]
        {
            let root = std::fs::canonicalize(dest).map_err(io(dest))?;
            for (out, target) in &links {
                if std::fs::canonicalize(out).is_ok_and(|real| !real.starts_with(&root)) {
                    return Err(Error::Command(format!(
                        "{} holds the link '{}' -> '{target}', which resolves out of the install directory",
                        self.path.display(),
                        out.strip_prefix(dest).unwrap_or(out).display()
                    )));
                }
            }
        }
        Ok(count)
    }

    /// Unpacks the file `member` to `dest/member`, writing only its non-zero blocks
    /// ([`write_sparse`]), and never through a link [`Archive::extract`] made. Returns the file's
    /// length and the bytes written.
    pub(crate) fn extract_sparse(&mut self, member: &str, dest: &Path, canceled: Canceled) -> Result<(u64, u64)> {
        refuse_through_link(&self.path, dest, member)?;
        let out = &dest.join(member);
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

/// Refuses `name` when `dest/name`, or a directory on the way to it, is already a symlink.
fn refuse_through_link(archive: &Path, dest: &Path, name: &str) -> Result<()> {
    let mut at = dest.to_path_buf();
    for c in name.split(['/', '\\']).filter(|c| !c.is_empty() && *c != ".") {
        at.push(c);
        if at.symlink_metadata().is_ok_and(|m| m.file_type().is_symlink()) {
            return Err(Error::Command(format!(
                "{} holds the member '{name}', which would be written through the link '{}' it made earlier",
                archive.display(),
                at.strip_prefix(dest).unwrap_or(&at).display()
            )));
        }
    }
    Ok(())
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

    /// Opens `entries` (name, data, Unix mode) as an archive under a fresh scratch directory,
    /// with `<scratch>/out` as the destination.
    fn archive(name: &str, entries: &[(&str, &[u8], u32)]) -> (sim_core::scratch::Scratch, Archive, PathBuf) {
        let work = sim_core::scratch::Scratch::new(&format!("emu-sdk-archive-{name}"));
        let zip = work.join("a.zip");
        std::fs::write(&zip, crate::testing::stored_zip_modes(entries)).expect("zip");
        let dest = work.join("out");
        std::fs::create_dir_all(&dest).expect("dest");
        let a = Archive::open(&zip).expect("open");
        (work, a, dest)
    }

    /// Zip-slip through a chain of links, each inside on paper: `a/b` -> `..` is the destination,
    /// `a/b/c` -> `../..` is its parent, and `a/b/c/x` would land beside the destination.
    #[test]
    fn a_chain_of_links_cannot_carry_a_file_out() {
        let (work, mut a, dest) =
            archive("chain", &[("a/b", b"..", 0o120_777), ("a/b/c", b"../..", 0o120_777), ("a/b/c/x", b"escaped", 0o100_644)]);
        let e = a.extract(&dest, &|_| true, &|| Ok(())).expect_err("refused");
        assert!(matches!(e, Error::Command(_)), "{e}");
        assert!(!work.join("x").exists(), "nothing was written beside the destination");
        assert!(!dest.parent().expect("parent").parent().expect("grandparent").join("x").exists());
    }

    /// A disk image streamed after the rest can't go through a link the rest made either.
    #[cfg(unix)]
    #[test]
    fn a_sparse_member_is_not_written_through_a_link() {
        let (_work, mut a, dest) = archive("sparse-link", &[("d/e", b"..", 0o120_777), ("d/e/system.img", b"img", 0o100_644)]);
        a.extract(&dest, &|m| m == "d/e", &|| Ok(())).expect("the link alone stays inside");
        let e = a.extract_sparse("d/e/system.img", &dest, &|| Ok(())).expect_err("refused");
        assert!(e.to_string().contains("through the link 'd/e'"), "{e}");
        assert!(!dest.join("d/system.img").exists());
    }

    /// Links that stay inside, and files beside them, unpack as before.
    #[cfg(unix)]
    #[test]
    fn links_inside_unpack_with_their_files() {
        let (_work, mut a, dest) = archive(
            "inside",
            &[("lib/libp.28.so", b"p", 0o100_755), ("lib/libp.so", b"libp.28.so", 0o120_777), ("lib/sub/x", b"x", 0o100_644)],
        );
        assert_eq!(a.extract(&dest, &|_| true, &|| Ok(())).expect("extract"), 3);
        assert_eq!(std::fs::read(dest.join("lib/libp.so")).expect("through the link"), b"p");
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
