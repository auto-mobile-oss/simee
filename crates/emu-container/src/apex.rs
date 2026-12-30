//! Android's APEX packages, unpacked while the image is.
//!
//! `apexd` mounts each `/system/apex/*.apex` (a zip that holds a filesystem image) through a loop
//! device, which a container without the host's root can't have. So the container's supervisor
//! (`emu_supervisor`) answers those mounts with a bind of a directory, [`emu_supervisor::APEX_ROOT`]
//! plus the package's path, and this fills those directories. The filesystem is read here
//! (`emu_ext4`), so nothing is mounted. It runs as root of the container's user namespace (the
//! helper's `unpack-apexes`), where files get the owners the container will see.
//!
//! Extended attributes are left out: SELinux is off in the container, and no package in the pinned
//! image needs a file capability to start.

use emu_ext4::read::{Kind, Reader};
use std::ffi::OsString;
use std::fs::{DirBuilder, File, Permissions};
use std::io::Error;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt, lchown, symlink};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

/// The filesystem's member in an APEX.
const PAYLOAD: &str = "apex_payload.img";
/// Partitions whose `apex` directory `apexd` scans, at the root or (where there is no partition
/// of that name, as in a container) inside `system`, with the root's a link to it.
const PARTITIONS: [&str; 5] = ["system", "system_ext", "product", "vendor", "odm"];
/// Packages unpacked at once: past this the disk is the limit.
const THREADS: usize = 4;

/// Unpacks every APEX of the image in `rootfs` and returns how many there were.
pub fn unpack_all(rootfs: &Path) -> Result<usize, String> {
    let found = find(rootfs)?;
    let top = under(rootfs, Path::new(emu_supervisor::APEX_ROOT));
    // An image has no such directory; a failed run's was removed with the whole tree.
    let above = top.parent().unwrap_or(rootfs);
    for dir in [above, &top] {
        make_dir(dir).map_err(|e| format!("creating {}: {e}", dir.display()))?;
    }
    let next = AtomicUsize::new(0);
    let threads = std::thread::available_parallelism().map_or(1, usize::from).min(THREADS);
    std::thread::scope(|s| {
        let work = || -> Result<(), String> {
            while let Some(path) = found.get(next.fetch_add(1, Ordering::Relaxed)) {
                let to = under(&top, path);
                std::fs::create_dir_all(to.parent().unwrap_or(&top)).map_err(|e| format!("creating {}: {e}", to.display()))?;
                unpack(&under(rootfs, path), &to).map_err(|e| format!("{}: {e}", path.display()))?;
            }
            Ok(())
        };
        let running: Vec<_> = (0..threads).map(|_| s.spawn(work)).collect();
        running.into_iter().try_for_each(|t| t.join().unwrap_or_else(|_| Err("a thread panicked".into())))
    })?;
    Ok(found.len())
}

/// `path`, absolute in the container, under `root`.
fn under(root: &Path, path: &Path) -> PathBuf {
    root.join(path.strip_prefix("/").unwrap_or(path))
}

/// The image's packages, as absolute paths in the container. No link is followed: an absolute one
/// would lead into the host's own files, and what it leads to in the image is found by itself
/// (`apexd` resolves links too before it mounts).
fn find(rootfs: &Path) -> Result<Vec<PathBuf>, String> {
    let is_dir = |p: &Path| std::fs::symlink_metadata(p).is_ok_and(|m| m.is_dir());
    let system = PARTITIONS[1..].iter().map(|p| Path::new("/system").join(p));
    let mut found = Vec::new();
    for part in PARTITIONS.iter().map(|p| Path::new("/").join(p)).chain(system) {
        let dir = part.join("apex");
        if !(is_dir(&under(rootfs, &part)) && is_dir(&under(rootfs, &dir))) {
            continue;
        }
        let at = |e: Error| format!("reading {}: {e}", dir.display());
        for entry in std::fs::read_dir(under(rootfs, &dir)).map_err(at)? {
            let entry = entry.map_err(at)?;
            let path = dir.join(entry.file_name());
            if path.extension().is_some_and(|e| e == "apex") && entry.file_type().map_err(at)?.is_file() {
                found.push(path);
            }
        }
    }
    found.sort();
    Ok(found)
}

/// Unpacks the filesystem in `apex` into the new directory `to`.
fn unpack(apex: &Path, to: &Path) -> Result<(), String> {
    let file = File::open(apex).map_err(|e| e.to_string())?;
    let (base, len) = {
        let mut zip = zip::ZipArchive::new(std::io::BufReader::new(&file)).map_err(|e| e.to_string())?;
        let payload = zip.by_name(PAYLOAD).map_err(|e| format!("{PAYLOAD}: {e}"))?;
        if payload.compression() != zip::CompressionMethod::Stored {
            return Err(format!("{PAYLOAD} is compressed; Android only mounts a stored one"));
        }
        (payload.data_start().ok_or_else(|| format!("{PAYLOAD} has no place in the file"))?, payload.size())
    };
    let fs = Reader::open(&file, base, len).map_err(|e| format!("{PAYLOAD}: {e}"))?;
    for entry in fs.tree().map_err(|e| format!("{PAYLOAD}: {e}"))? {
        let path = entry.path.iter().fold(to.to_path_buf(), |p, name| p.join(OsString::from_vec(name.clone())));
        // Each name is made new, never opened or followed, so nothing lands outside `to`.
        let made = match &entry.kind {
            Kind::Dir => make_dir(&path),
            Kind::Link(target) => symlink(OsString::from_vec(target.clone()), &path),
            Kind::File(_) => File::options().write(true).create_new(true).mode(0o600).open(&path).and_then(|out| fs.copy_to(&entry, &out)),
        };
        // The owner first: changing it clears setuid.
        made.and_then(|()| lchown(&path, Some(entry.uid), Some(entry.gid)))
            .and_then(|()| match entry.kind {
                Kind::Link(_) => Ok(()),
                _ => std::fs::set_permissions(&path, Permissions::from_mode(entry.mode.into())),
            })
            .map_err(|e| format!("{}: {e}", path.display()))?;
    }
    Ok(())
}

/// A new directory everyone may search, whatever the umask (Android's services aren't root).
fn make_dir(path: &Path) -> std::io::Result<()> {
    DirBuilder::new().mode(0o755).create(path)?;
    std::fs::set_permissions(path, Permissions::from_mode(0o755))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image::fixture::tmp;
    use std::io::Write;

    /// An APEX around `payload`.
    fn apex(path: &Path, payload: &[u8], method: zip::CompressionMethod) {
        std::fs::create_dir_all(path.parent().expect("a parent")).expect("mkdir");
        let mut zip = zip::ZipWriter::new(File::create(path).expect("create"));
        let how = zip::write::SimpleFileOptions::default().compression_method(method);
        for (name, data) in [("apex_manifest.pb", &b"manifest"[..]), (PAYLOAD, payload)] {
            zip.start_file(name, how).expect("member");
            zip.write_all(data).expect("write");
        }
        zip.finish().expect("finish");
    }

    #[test]
    fn packages_are_found_without_following_a_link() {
        let t = tmp("apex-find");
        let (root, elsewhere) = (t.path().join("root"), t.path().join("elsewhere"));
        for p in ["root/system/apex/b.apex", "root/system/apex/a.apex", "root/system/product/apex/p.apex", "elsewhere/apex/host.apex"] {
            apex(&t.path().join(p), b"", zip::CompressionMethod::Stored);
        }
        std::fs::write(root.join("system/apex/c.capex"), "").expect("another kind");
        std::fs::create_dir(root.join("system/apex/dir.apex")).expect("a flattened one");
        symlink("/system/product", root.join("product")).expect("link");
        symlink(&elsewhere, root.join("vendor")).expect("link");
        let want = ["/system/apex/a.apex", "/system/apex/b.apex", "/system/product/apex/p.apex"].map(PathBuf::from);
        assert_eq!(find(&root).expect("found"), want);
    }

    #[test]
    fn an_image_without_packages_only_gets_the_directory() {
        let t = tmp("apex-none");
        assert_eq!(unpack_all(t.path()), Ok(0));
        let mode = std::fs::metadata(t.path().join("simee/apex")).expect("made").permissions().mode();
        assert_eq!(mode & 0o777, 0o755);
        assert!(unpack_all(t.path()).is_err(), "never over what is there");
    }

    #[test]
    fn a_package_android_could_not_mount_is_an_error_that_names_it() {
        for (payload, method, why) in [
            (&b"not a filesystem"[..], zip::CompressionMethod::Stored, "ext4"),
            (&[0u8; 4096][..], zip::CompressionMethod::Deflated, "compressed"),
        ] {
            let t = tmp("apex-bad");
            apex(&t.path().join("system/apex/x.apex"), payload, method);
            let err = unpack_all(t.path()).expect_err("refused");
            assert!(err.starts_with("/system/apex/x.apex: ") && err.contains(why), "{err}");
        }
    }
}
