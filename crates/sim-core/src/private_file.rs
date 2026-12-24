//! Files only their owner can read, written whole or not at all: screenshots, results and
//! recordings can hold anything a device showed.

use std::io::Write as _;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::hostfs::OpenOptionsExt as _;

/// Writes `bytes` to `path`, in place of what is there, making its directory.
pub fn write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    static WRITES: AtomicU64 = AtomicU64::new(0);
    let dir = path.parent().ok_or_else(|| format!("{} has no directory", path.display()))?;
    let tmp = dir.join(format!(".{}.{}.tmp", std::process::id(), WRITES.fetch_add(1, Ordering::Relaxed)));
    let write = || {
        std::fs::create_dir_all(dir)?;
        std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?.write_all(bytes)?;
        std::fs::rename(&tmp, path)
    };
    write().map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("{}: {e}", path.display())
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    #[test]
    fn a_file_is_replaced_whole_and_only_its_owner_reads_it() {
        let dir = crate::scratch::Scratch::new("simee-private-file");
        let path = dir.join("a/b.json");
        super::write(&path, b"one").unwrap();
        super::write(&path, b"two").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"two");
        assert_eq!(std::fs::read_dir(dir.join("a")).unwrap().count(), 1, "no temporary file is left");
        #[cfg(unix)]
        assert_eq!(std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(&path).unwrap().permissions()) & 0o777, 0o600);
        assert!(super::write(&path.join("under-a-file"), b"x").is_err());
    }
}
