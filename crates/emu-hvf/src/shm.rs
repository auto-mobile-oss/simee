//! POSIX shared memory objects (`shm_open`) for the display server's frame rings: memory with a
//! name and no file on disk, so a ring's dirty pages are never written back. Unix only; elsewhere
//! every call answers [`std::io::ErrorKind::Unsupported`] and the caller keeps its file.
use std::fs::File;
use std::io;

/// Longest name macOS accepts, the strictest host (`PSHMNAMLEN`), with the leading `/`.
pub const NAME_MAX: usize = 31;

/// A new object `name` (`/something`, at most [`NAME_MAX`] bytes), readable and writable by this
/// user alone. `AlreadyExists` when the name is taken.
#[cfg(unix)]
pub fn create(name: &str) -> io::Result<File> {
    check(name)?;
    let fd = rustix::shm::open(
        name,
        rustix::shm::OFlags::CREATE | rustix::shm::OFlags::EXCL | rustix::shm::OFlags::RDWR,
        rustix::shm::Mode::RUSR | rustix::shm::Mode::WUSR,
    )?;
    Ok(File::from(fd))
}

/// The existing object `name`, opened read-only.
#[cfg(unix)]
pub fn open_read(name: &str) -> io::Result<File> {
    check(name)?;
    Ok(File::from(rustix::shm::open(name, rustix::shm::OFlags::RDONLY, rustix::shm::Mode::empty())?))
}

/// Removes the name; mappings and open handles keep the memory until they go.
#[cfg(unix)]
pub fn unlink(name: &str) -> io::Result<()> {
    check(name)?;
    Ok(rustix::shm::unlink(name)?)
}

/// Makes sure `len` bytes of `file` are really there. Linux's tmpfs only counts a length: pages
/// are taken when first touched, so a full `/dev/shm` shows up as `SIGBUS` in whoever touches
/// them. `fallocate` takes them now and fails with `StorageFull` instead. macOS allocates at
/// `ftruncate`, so there is nothing more to do there.
#[cfg(unix)]
pub fn reserve(file: &File, len: u64) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        file.set_len(len)?;
        rustix::fs::fallocate(file, rustix::fs::FallocateFlags::empty(), 0, len)?;
    }
    #[cfg(not(target_os = "linux"))]
    let _ = (file, len);
    Ok(())
}

/// A new object without a name: only who is given the handle has it. Closed in programs this one starts, unless they are
/// given it.
#[cfg(target_os = "linux")]
pub(crate) fn unnamed() -> io::Result<File> {
    use rustix::fs::{MemfdFlags, memfd_create};
    Ok(File::from(memfd_create("simee", MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING)?))
}

/// As on Linux, by a name that is removed at once.
#[cfg(all(unix, not(target_os = "linux")))]
pub(crate) fn unnamed() -> io::Result<File> {
    use std::sync::atomic::{AtomicU32, Ordering};
    static N: AtomicU32 = AtomicU32::new(0);
    loop {
        let name = format!("/simee-{:x}-{:x}", std::process::id(), N.fetch_add(1, Ordering::Relaxed));
        match create(&name) {
            Ok(file) => {
                unlink(&name)?;
                rustix::io::fcntl_setfd(&file, rustix::io::FdFlags::CLOEXEC)?;
                return Ok(file);
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
}

/// Takes the pages of an [`unnamed`] object now, and lets nobody change its length after this.
#[cfg(unix)]
pub(crate) fn fix_length(file: &File, len: u64) -> io::Result<()> {
    reserve(file, len)?;
    #[cfg(target_os = "linux")]
    rustix::fs::fcntl_add_seals(file, rustix::fs::SealFlags::SHRINK | rustix::fs::SealFlags::GROW | rustix::fs::SealFlags::SEAL)?;
    Ok(())
}

#[cfg(unix)]
fn check(name: &str) -> io::Result<()> {
    if name.len() > NAME_MAX || !name.starts_with('/') || name[1..].contains('/') || name.len() < 2 {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("bad shared memory name {name:?}")));
    }
    Ok(())
}

#[cfg(not(unix))]
fn unsupported<T>() -> io::Result<T> {
    Err(io::Error::new(io::ErrorKind::Unsupported, "POSIX shared memory needs a unix host"))
}

#[cfg(not(unix))]
pub fn create(_name: &str) -> io::Result<File> {
    unsupported()
}

#[cfg(not(unix))]
pub fn reserve(_file: &File, _len: u64) -> io::Result<()> {
    unsupported()
}

#[cfg(not(unix))]
pub fn open_read(_name: &str) -> io::Result<File> {
    unsupported()
}

#[cfg(not(unix))]
pub fn unlink(_name: &str) -> io::Result<()> {
    unsupported()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::{SharedMap, SharedView};

    #[test]
    fn an_object_is_created_mapped_read_and_unlinked() {
        let name = format!("/emu-hvf-t-{}", std::process::id());
        let file = create(&name).expect("create");
        assert_eq!(create(&name).expect_err("taken").kind(), io::ErrorKind::AlreadyExists);
        let mut map = SharedMap::new(&file, 4096).expect("map");
        map.as_mut_slice()[100..103].copy_from_slice(&[7, 8, 9]);
        map.store_u64(8, 42);
        let view = SharedView::new(&open_read(&name).expect("open")).expect("view");
        // macOS rounds an object up to whole pages: 16 KiB on Apple silicon, so the view is
        // longer than what was set there (rings are sized in 16 KiB pages, `ring::PAGE`). Linux's
        // tmpfs keeps the exact length, whatever its page size.
        #[cfg(target_os = "macos")]
        assert_eq!(view.len(), 4096usize.next_multiple_of(rustix::param::page_size()));
        #[cfg(not(target_os = "macos"))]
        assert_eq!(view.len(), 4096);
        let mut got = [0u8; 3];
        view.read_at(100, &mut got);
        assert_eq!(got, [7, 8, 9]);
        assert_eq!(view.load_u64(8), 42);
        unlink(&name).expect("unlink");
        assert_eq!(open_read(&name).expect_err("gone").kind(), io::ErrorKind::NotFound);
        // Mapped memory outlives its name.
        assert_eq!(map.load_u64(8), 42);
    }

    /// Whoever has the handle can write, and can't pull the memory away from under a reader.
    #[test]
    fn unnamed_memory_is_shared_by_its_handle_and_keeps_its_length() {
        let (map, file) = SharedMap::unnamed(65536).expect("memory");
        let mut theirs = SharedMap::of(&file, 65536).expect("the other side");
        theirs.as_mut_slice()[40_000] = 9;
        assert_eq!(map.as_slice()[40_000], 9);
        for len in [0, 16384, 1 << 20] {
            assert!(file.set_len(len).is_err(), "its length became {len}");
        }
        assert_eq!(map.as_slice()[65535], 0);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn reserve_takes_the_pages_and_reports_a_full_filesystem() {
        let name = format!("/emu-hvf-r-{}", std::process::id());
        let file = create(&name).expect("create");
        reserve(&file, 8192).expect("reserve");
        assert_eq!(file.metadata().expect("stat").len(), 8192);
        use std::os::unix::fs::MetadataExt;
        assert!(file.metadata().expect("stat").blocks() > 0, "pages are allocated, not just counted");
        // More than any filesystem has: an error to fall back on, never a signal.
        let err = reserve(&file, i64::MAX as u64 / 2).expect_err("too big");
        assert!(matches!(err.kind(), io::ErrorKind::StorageFull | io::ErrorKind::FileTooLarge | io::ErrorKind::InvalidInput), "{err}");
        unlink(&name).expect("unlink");
    }

    #[test]
    fn names_are_checked() {
        for bad in ["nope", "/", "/a/b", "/0123456789012345678901234567890"] {
            assert_eq!(create(bad).expect_err(bad).kind(), io::ErrorKind::InvalidInput, "{bad}");
        }
        // The longest allowed name is 31 bytes with its slash.
        let longest = format!("/e{:0>28}{}", std::process::id() % 10, 0);
        assert_eq!(longest.len(), NAME_MAX);
        create(&longest).expect("longest name");
        unlink(&longest).expect("unlink");
    }
}
