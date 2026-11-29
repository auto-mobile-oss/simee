//! The store holds app memory (heap dumps, memory graphs) and what an app was doing, so only its
//! user may read it: directories are created 0700 and files 0600 (`sim_core::hostfs`; a no-op on
//! Windows, where the user's profile is private by its ACL). A root that exists with looser
//! bits is repaired to 0700 (refused when the repair fails, e.g. another user owns it).

use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Write};
use std::path::Path;

use crate::hostfs::{self, DirBuilderExt, OpenOptionsExt, PermissionsExt};

/// Makes `path` (and any missing parent) a directory only this user can use.
pub(crate) fn dir(path: &Path) -> io::Result<()> {
    match fs::metadata(path) {
        Ok(m) if m.is_dir() => {
            if cfg!(unix) && m.permissions().mode() & 0o077 != 0 {
                hostfs::set_mode(path, 0o700).map_err(|e| {
                    io::Error::new(e.kind(), format!("{} is readable by others and can't be made private: {e}", path.display()))
                })?;
            }
            Ok(())
        }
        Ok(_) => Err(io::Error::new(io::ErrorKind::AlreadyExists, format!("{} isn't a directory", path.display()))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => match DirBuilder::new().recursive(true).mode(0o700).create(path) {
            Ok(()) => Ok(()),
            // Made by another process meanwhile.
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && path.is_dir() => Ok(()),
            Err(e) => Err(e),
        },
        Err(e) => Err(e),
    }
}

/// Opens `path` for reading and writing, created 0600, and not truncated.
pub(crate) fn open(path: &Path) -> io::Result<File> {
    OpenOptions::new().read(true).write(true).create(true).truncate(false).mode(0o600).open(path)
}

/// Opens `path` for appending, created 0600.
pub(crate) fn append(path: &Path) -> io::Result<File> {
    OpenOptions::new().create(true).append(true).mode(0o600).open(path)
}

/// Writes `bytes` to `path` whole (created 0600) and flushes them to disk.
pub(crate) fn write_synced(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut f = OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(path)?;
    f.write_all(bytes)?;
    f.sync_all()
}

/// Renames `from` over `to` and makes the rename durable by flushing `to`'s directory.
pub(crate) fn replace(from: &Path, to: &Path) -> io::Result<()> {
    fs::rename(from, to)?;
    sync_dir(to);
    Ok(())
}

/// Flushes the directory holding `path`, so a rename in it survives a power loss. Best effort: a
/// directory can't be opened on Windows.
pub(crate) fn sync_dir(path: &Path) {
    if let Some(parent) = path.parent()
        && let Ok(d) = File::open(parent)
    {
        let _ = d.sync_all();
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn made_private_and_repaired() {
        let base = std::env::temp_dir().join(format!("simee-private-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let root = base.join("a").join("perf");
        dir(&root).expect("create");
        let mode = |p: &Path| fs::metadata(p).expect("meta").permissions().mode() & 0o777;
        assert_eq!((mode(&base.join("a")), mode(&root)), (0o700, 0o700));
        let f = root.join("x");
        write_synced(&f, b"1").expect("write");
        assert_eq!(mode(&f), 0o600);
        drop(open(&root.join("y")).expect("open"));
        drop(append(&root.join("z")).expect("append"));
        assert_eq!((mode(&root.join("y")), mode(&root.join("z"))), (0o600, 0o600));
        // A looser root is repaired.
        hostfs::set_mode(&root, 0o755).expect("loosen");
        dir(&root).expect("repair");
        assert_eq!(mode(&root), 0o700);
        // A file where a directory goes is refused.
        assert!(dir(&f).is_err());
        let _ = fs::remove_dir_all(&base);
    }
}
