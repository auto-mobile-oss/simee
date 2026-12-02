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
        // The host rounds an object up to whole pages: 16 KiB on Apple silicon's macOS, so the
        // view is longer than what was set there (rings are sized in 16 KiB pages, `ring::PAGE`).
        assert_eq!(view.len(), 4096usize.next_multiple_of(rustix::param::page_size()));
        let mut got = [0u8; 3];
        view.read_at(100, &mut got);
        assert_eq!(got, [7, 8, 9]);
        assert_eq!(view.load_u64(8), 42);
        unlink(&name).expect("unlink");
        assert_eq!(open_read(&name).expect_err("gone").kind(), io::ErrorKind::NotFound);
        // Mapped memory outlives its name.
        assert_eq!(map.load_u64(8), 42);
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
