//! Sparse files: deallocating a range of a file so it reads back as zeroes without taking space
//! (hole punching).
//!
//! Its own crate so the SDK installer (`emu-sdk`), the disk model (`emu-vmm`) and the API
//! (`sim-api`, through `emu-sdk`) share one implementation without linking the hypervisor crate.
//! Linux uses rustix's safe `fallocate`; macOS needs `fcntl(F_PUNCHHOLE)`, which neither std nor
//! rustix wraps: that one call is this crate's only `unsafe` (`macos.rs`).
use std::fs::File;
use std::io;

#[cfg(target_os = "macos")]
mod macos;

/// Deallocates `len` bytes of `file` at `offset`. The range reads back as zeroes and the file's
/// length is unchanged.
///
/// - macOS: `fcntl(F_PUNCHHOLE)`. `offset` and `len` must be multiples of the filesystem block
///   size (4096 on APFS).
/// - Linux: `fallocate(PUNCH_HOLE | KEEP_SIZE)`.
///
/// A filesystem without hole support fails with `EOPNOTSUPP`/`ENOTSUP`. Other hosts (Windows: a
/// sparse range would take `FSCTL_SET_ZERO_DATA` on a file marked sparse, which nothing here
/// does yet) always answer [`io::ErrorKind::Unsupported`], which callers treat as a filesystem
/// without holes.
pub fn punch_hole(file: &File, offset: u64, len: u64) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    return macos::punch_hole(file, offset, len);
    #[cfg(target_os = "linux")]
    return linux_punch_hole(file, offset, len);
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = (file, offset, len);
        Err(io::ErrorKind::Unsupported.into())
    }
}

/// Whether `e` says the filesystem has no holes (as opposed to a bad range or descriptor).
pub fn is_unsupported(e: &io::Error) -> bool {
    if e.kind() == io::ErrorKind::Unsupported {
        return true;
    }
    #[cfg(target_os = "linux")]
    return e.raw_os_error() == Some(rustix::io::Errno::OPNOTSUPP.raw_os_error());
    #[cfg(target_os = "macos")]
    return matches!(e.raw_os_error(), Some(libc::ENOTSUP) | Some(libc::EOPNOTSUPP));
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    false
}

#[cfg(target_os = "linux")]
fn linux_punch_hole(file: &File, offset: u64, len: u64) -> io::Result<()> {
    use rustix::fs::{FallocateFlags, fallocate};
    let too_big = || io::Error::new(io::ErrorKind::InvalidInput, "punch range exceeds off_t");
    if i64::try_from(offset).is_err() || i64::try_from(len).is_err() {
        return Err(too_big());
    }
    loop {
        match fallocate(file, FallocateFlags::PUNCH_HOLE | FallocateFlags::KEEP_SIZE, offset, len) {
            Ok(()) => return Ok(()),
            Err(rustix::io::Errno::INTR) => {}
            Err(e) => return Err(e.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Seek, SeekFrom, Write};

    use super::*;

    #[test]
    fn punched_range_reads_zero_and_keeps_length() {
        let path = std::env::temp_dir().join(format!("emu-sparse-punch-{}", std::process::id()));
        let mut f = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(true).open(&path).expect("create");
        f.write_all(&vec![0xab; 3 * 4096]).expect("fill");
        let punched = punch_hole(&f, 4096, 4096);
        let mut back = Vec::new();
        f.seek(SeekFrom::Start(0)).expect("seek");
        f.read_to_end(&mut back).expect("read");
        let _ = std::fs::remove_file(&path);
        if let Err(e) = punched {
            // tmpfs and some overlay filesystems have no holes; nothing to check there.
            assert!(is_unsupported(&e), "{e}");
            return;
        }
        assert_eq!(back.len(), 3 * 4096, "length unchanged");
        assert!(back[..4096].iter().all(|&b| b == 0xab));
        assert!(back[4096..8192].iter().all(|&b| b == 0), "hole reads as zeroes");
        assert!(back[8192..].iter().all(|&b| b == 0xab));
    }

    #[test]
    fn a_range_past_off_t_is_refused_before_any_call() {
        let path = std::env::temp_dir().join(format!("emu-sparse-range-{}", std::process::id()));
        let f = File::create(&path).expect("create");
        let e = punch_hole(&f, u64::MAX, 4096).expect_err("too big");
        let _ = std::fs::remove_file(&path);
        if cfg!(any(target_os = "macos", target_os = "linux")) {
            assert_eq!(e.kind(), io::ErrorKind::InvalidInput, "{e}");
        } else {
            assert!(is_unsupported(&e), "{e}");
        }
    }

    #[test]
    fn unsupported_means_no_holes_not_any_error() {
        assert!(is_unsupported(&io::ErrorKind::Unsupported.into()));
        assert!(!is_unsupported(&io::Error::from(io::ErrorKind::InvalidInput)));
        assert!(!is_unsupported(&io::Error::from(io::ErrorKind::PermissionDenied)));
    }
}
