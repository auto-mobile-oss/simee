//! Sparse files: deallocating a range of a file so it reads back as zeroes without taking space
//! (hole punching).
//!
//! Its own crate so the SDK installer (`emu-sdk`), the disk model (`emu-vmm`) and the API
//! (`sim-api`, through `emu-sdk`) share one implementation without linking the hypervisor crate.
//! Linux uses rustix's safe `fallocate`; Windows takes two `DeviceIoControl` calls (`windows.rs`); macOS needs `fcntl(F_PUNCHHOLE)`, which neither std nor
//! rustix wraps (`macos.rs`). [`compress`] is the other way a file takes less space: macOS's file system
//! compression, for the Xcode installer (`sim-apple-tooling`).
use std::fs::File;
use std::io;

use emu_blockmath::{Punch, close_run, scan_block};

pub mod compress;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod windows;

/// Deallocates `len` bytes of `file` at `offset`. The range reads back as zeroes and the file's
/// length is unchanged.
///
/// - macOS: `fcntl(F_PUNCHHOLE)`. `offset` and `len` must be multiples of the filesystem block
///   size (4096 on APFS).
/// - Linux: `fallocate(PUNCH_HOLE | KEEP_SIZE)`.
/// - Windows: `FSCTL_SET_SPARSE`, then `FSCTL_SET_ZERO_DATA` (NTFS and ReFS).
///
/// A filesystem without hole support fails with `EOPNOTSUPP`/`ENOTSUP` (Windows:
/// `ERROR_INVALID_FUNCTION`/`ERROR_NOT_SUPPORTED`). Other hosts always answer
/// [`io::ErrorKind::Unsupported`], which callers treat as a filesystem without holes.
pub fn punch_hole(file: &File, offset: u64, len: u64) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    return macos::punch_hole(file, offset, len);
    #[cfg(target_os = "linux")]
    return linux_punch_hole(file, offset, len);
    #[cfg(windows)]
    return windows::punch_hole(file, offset, len);
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    {
        let _ = (file, offset, len);
        Err(io::ErrorKind::Unsupported.into())
    }
}

/// The serial number of the volume `file` is on, and its index there, which std has only in unstable functions: the same for
/// two open handles of one file (on ReFS and some network drives two files may have one too). `sim_core::hostfs::file_id` is this and unix's `st_dev` and `st_ino`.
#[cfg(windows)]
pub fn file_id(file: &File) -> io::Result<(u64, u64)> {
    windows::file_id(file)
}

/// Bytes the filesystem allocated to `file`, so a sparse file counts its data only: `st_blocks` on
/// unix, the allocation size on Windows (std has neither there). Other hosts report the length.
pub fn allocated_bytes(file: &File) -> io::Result<u64> {
    #[cfg(unix)]
    return Ok(std::os::unix::fs::MetadataExt::blocks(&file.metadata()?) * 512);
    #[cfg(windows)]
    return windows::allocated_bytes(file);
    #[cfg(not(any(unix, windows)))]
    return Ok(file.metadata()?.len());
}

/// The bytes deleting the file at `path` (a regular file, symlinks not followed) would free, whose
/// metadata is `meta`: its allocated bytes less what APFS clones share with it. `None` where that
/// can't be told: not macOS, not APFS, or a compressed file (its private size reads 0 though its
/// data is in the resource fork), and a caller counts [`allocated_bytes`]-style then.
pub fn private_bytes(path: &std::path::Path, meta: &std::fs::Metadata) -> Option<u64> {
    #[cfg(target_os = "macos")]
    return if meta.is_file() && !macos::is_compressed(meta) { macos::private_size(path) } else { None };
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (path, meta);
        None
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
    #[cfg(windows)]
    return e.raw_os_error().is_some_and(|c| windows::NO_HOLES.contains(&c));
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    false
}

#[cfg(all(test, target_os = "macos"))]
mod private_tests {
    #[test]
    fn a_clone_shares_what_it_has_not_changed() {
        let dir = std::env::temp_dir().join(format!("emu-sparse-private-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let (a, b) = (dir.join("a"), dir.join("b"));
        std::fs::write(&a, vec![0x5au8; 8 << 20]).expect("write");
        let cloned = std::process::Command::new("cp").arg("-c").arg(&a).arg(&b).status().is_ok_and(|s| s.success());
        let meta = std::fs::symlink_metadata(&b).expect("meta");
        let private = super::private_bytes(&b, &meta);
        let _ = std::fs::remove_dir_all(&dir);
        if !cloned {
            return; // not APFS: nothing to share
        }
        assert!(private.is_some_and(|p| p < 1 << 20), "a fresh clone owns almost nothing: {private:?}");
    }
}

/// The block size zero runs are found and punched in (APFS's; also a page).
pub const BLOCK: u64 = emu_blockmath::BLOCK;

/// Zero runs shorter than this many blocks are left alone: each punch is a filesystem transaction,
/// and a run this short frees little.
pub const MIN_RUN_BLOCKS: u64 = emu_blockmath::MIN_RUN_BLOCKS;

/// Whether every byte of `data` is zero. Looks at 64 bytes at a time, a loop the compiler turns into
/// vector instructions, and stops at the first that aren't: data usually shows in the first.
pub fn is_zero(data: &[u8]) -> bool {
    let (chunks, rest) = data.as_chunks::<64>();
    chunks.iter().all(|c| c.iter().fold(0, |any, &b| any | b) == 0) && rest.iter().all(|&b| b == 0)
}

/// What [`compact`] found in a file.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Scan {
    /// The file's length.
    pub len: u64,
    /// Bytes inside zero runs of at least [`MIN_RUN_BLOCKS`] blocks, which a punch takes back
    /// (some of them may already be holes).
    pub zero_bytes: u64,
}

/// Finds the all-zero runs of `src` (blocks of [`BLOCK`] bytes from offset 0, runs of at least
/// [`MIN_RUN_BLOCKS`]) and passes each as `(offset, len)` to `on_run` in order. A short last block
/// is never part of a run. Reads `src` once, in large chunks. Which runs it punches is
/// `emu_blockmath`'s `scan_block` and `close_run`, proved to cover only blocks read as zero.
pub fn zero_runs<R: io::Read>(mut src: R, mut on_run: impl FnMut(u64, u64) -> io::Result<()>) -> io::Result<Scan> {
    const CHUNK: usize = 1 << 20;
    let mut buf = vec![0u8; CHUNK];
    let mut offset = 0u64;
    let mut run_start: Option<u64> = None;
    let mut zero_bytes = 0u64;
    let mut punch = |p: Punch, zero_bytes: &mut u64| -> io::Result<()> {
        if let Punch::Hole { offset, len } = p {
            *zero_bytes += len;
            on_run(offset, len)?;
        }
        Ok(())
    };
    loop {
        let mut filled = 0;
        while filled < CHUNK {
            match src.read(&mut buf[filled..]) {
                Ok(0) => break,
                Ok(n) => filled += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        for (i, block) in buf[..filled].as_chunks::<{ BLOCK as usize }>().0.iter().enumerate() {
            let (run, p) = scan_block(run_start, offset + i as u64 * BLOCK, is_zero(block));
            run_start = run;
            punch(p, &mut zero_bytes)?;
        }
        let whole = filled - filled % BLOCK as usize;
        offset += filled as u64;
        if filled < CHUNK {
            // The end: a trailing short block is data, so a run ends where whole blocks do.
            if let Some(start) = run_start.take() {
                punch(close_run(start, offset - (filled - whole) as u64), &mut zero_bytes)?;
            }
            return Ok(Scan { len: offset, zero_bytes });
        }
    }
}

/// Punches every zero run of `file` ([`zero_runs`]) so it takes no space; the contents and the
/// length are unchanged. `file` must be open for reading, and for writing unless `dry`, which
/// only counts. A filesystem without holes fails with an error [`is_unsupported`] recognizes.
///
/// Nothing may write to the file meanwhile: a block written after it was read as zero would be
/// lost. Callers check that no device uses the image.
pub fn compact(file: &File, dry: bool) -> io::Result<Scan> {
    use std::io::Seek;
    let mut reader = file;
    reader.seek(io::SeekFrom::Start(0))?;
    zero_runs(&mut reader, |offset, len| if dry { Ok(()) } else { punch_hole(file, offset, len) })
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
    fn is_zero_sees_a_set_bit_anywhere() {
        assert!(is_zero(&[]));
        for len in [1, 63, 64, 65, 200, 4096] {
            let mut data = vec![0u8; len];
            assert!(is_zero(&data), "{len} zeros");
            for at in 0..len {
                data[at] = 1 << (at % 8);
                assert!(!is_zero(&data), "byte {at} of {len}");
                data[at] = 0;
            }
        }
    }

    fn runs_of(data: &[u8]) -> (Vec<(u64, u64)>, Scan) {
        let mut runs = Vec::new();
        let scan = zero_runs(data, |o, l| {
            runs.push((o, l));
            Ok(())
        })
        .expect("scan");
        (runs, scan)
    }

    #[test]
    fn zero_runs_finds_long_runs_and_ignores_short_ones() {
        let block = BLOCK as usize;
        let run = MIN_RUN_BLOCKS as usize * block;
        let mut data = vec![7u8; block]; // data
        data.extend(vec![0u8; run]); // a run
        data.extend(vec![7u8; block]);
        data.extend(vec![0u8; run - block]); // one block short: not a run
        data.extend(vec![7u8; block]);
        data.extend(vec![0u8; run + 3 * block]); // a longer run at the end
        let (runs, scan) = runs_of(&data);
        assert_eq!(runs, vec![(BLOCK, run as u64), (2 * BLOCK + 2 * run as u64, run as u64 + 3 * BLOCK)]);
        assert_eq!(scan.len, data.len() as u64);
    }

    #[test]
    fn a_short_last_block_is_data_and_ends_the_run_before_it() {
        let run = MIN_RUN_BLOCKS as usize * BLOCK as usize;
        let mut data = vec![0u8; run];
        data.extend([0u8; 100]); // a partial block of zeros: not punched
        let (runs, scan) = runs_of(&data);
        assert_eq!(runs, vec![(0, run as u64)]);
        assert_eq!(scan, Scan { len: data.len() as u64, zero_bytes: run as u64 });
    }

    #[test]
    fn runs_span_read_chunks() {
        // Longer than the 1 MiB chunk: one run, not one per chunk.
        let data = vec![0u8; 3 << 20];
        let (runs, scan) = runs_of(&data);
        assert_eq!(runs, vec![(0, 3 << 20)]);
        assert_eq!(scan.zero_bytes, 3 << 20);
    }

    #[test]
    fn compact_frees_zero_runs_and_keeps_contents() {
        let path = std::env::temp_dir().join(format!("emu-sparse-compact-{}", std::process::id()));
        let mut data = vec![0xcdu8; BLOCK as usize];
        data.extend(vec![0u8; 64 * BLOCK as usize]);
        data.extend(vec![0xefu8; BLOCK as usize]);
        std::fs::write(&path, &data).expect("write");
        let f = std::fs::OpenOptions::new().read(true).write(true).open(&path).expect("open");
        let dry = compact(&f, true).expect("dry");
        assert_eq!(dry.zero_bytes, 64 * BLOCK);
        let done = compact(&f, false);
        let back = std::fs::read(&path).expect("read");
        let _ = std::fs::remove_file(&path);
        match done {
            Ok(scan) => assert_eq!(scan, dry),
            Err(e) => assert!(is_unsupported(&e), "{e}"),
        }
        assert_eq!(back, data, "contents are byte-identical");
    }

    // The runner's temp dir is NTFS or ReFS, which have holes: a failure here is a real one.
    #[cfg(windows)]
    #[test]
    fn windows_punches_on_ntfs_and_accepts_an_empty_range() {
        let path = std::env::temp_dir().join(format!("emu-sparse-ntfs-{}", std::process::id()));
        std::fs::write(&path, vec![0xabu8; 3 * 65536]).expect("fill");
        let f = std::fs::OpenOptions::new().read(true).write(true).open(&path).expect("open");
        let punched = punch_hole(&f, 65536, 65536).and_then(|()| punch_hole(&f, 0, 0));
        let back = std::fs::read(&path).expect("read");
        let _ = std::fs::remove_file(&path);
        punched.expect("punch");
        assert_eq!(back.len(), 3 * 65536, "length unchanged");
        assert!(back[65536..2 * 65536].iter().all(|&b| b == 0), "hole reads as zeroes");
        assert!(back[2 * 65536..].iter().all(|&b| b == 0xab));
    }

    #[test]
    fn a_punched_file_allocates_less() {
        let path = std::env::temp_dir().join(format!("emu-sparse-alloc-{}", std::process::id()));
        std::fs::write(&path, vec![0xabu8; 4 << 20]).expect("fill");
        let f = std::fs::OpenOptions::new().read(true).write(true).open(&path).expect("open");
        f.sync_all().expect("sync");
        let before = allocated_bytes(&f).expect("before");
        let punched = punch_hole(&f, 1 << 20, 2 << 20);
        let after = allocated_bytes(&f).expect("after");
        let _ = std::fs::remove_file(&path);
        assert!(before >= 4 << 20, "{before}");
        match punched {
            Ok(()) => assert!(before - after >= 1 << 20, "allocated {before} -> {after}"),
            Err(e) => assert!(is_unsupported(&e), "{e}"),
        }
    }

    #[test]
    fn a_range_past_off_t_is_refused_before_any_call() {
        let path = std::env::temp_dir().join(format!("emu-sparse-range-{}", std::process::id()));
        let f = File::create(&path).expect("create");
        let e = punch_hole(&f, u64::MAX, 4096).expect_err("too big");
        let _ = std::fs::remove_file(&path);
        if cfg!(any(target_os = "macos", target_os = "linux", windows)) {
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
