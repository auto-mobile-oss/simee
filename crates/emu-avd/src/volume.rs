//! Trying what the file system under a directory can do (#5614), with small files in a directory
//! of the probe's own that is removed again. What each answer means is `sim_core::volume`'s.

use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use sim_core::volume::{DeviceSize, Locks, Volume};

use crate::clone::{self, CloneKind};

/// A file big enough that a file system's own rounding doesn't hide a hole.
const SIZE: u64 = 8 << 20;

/// Why an exclusive lock wasn't taken.
#[derive(Debug)]
pub enum LockError {
    /// Someone else has it.
    Held,
    /// The file system refuses locks, or lets two holders in; the text says which.
    Unsafe(String),
}

/// Takes `file`'s exclusive lock (it is open at `path`) and checks that it keeps others out: a
/// second opening of the file must not get it. A file system that ignores locks would let two
/// emulators write one disk.
pub fn take_lock(file: &File, path: &Path) -> Result<(), LockError> {
    match file.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => return Err(LockError::Held),
        Err(std::fs::TryLockError::Error(e)) => return Err(LockError::Unsafe(format!("the file system refuses file locks ({e})"))),
    }
    let second = File::options().read(true).write(true).open(path);
    match second.map(|f| f.try_lock().is_ok()) {
        Ok(true) => Err(LockError::Unsafe("the file system lets two programs hold one file lock".into())),
        // Held, as it must be. A second opening that fails says nothing about locks.
        _ => Ok(()),
    }
}

/// The probe's own directory, removed when it goes.
struct Room(PathBuf);

impl Room {
    fn new(under: &Path) -> io::Result<Room> {
        static N: AtomicU64 = AtomicU64::new(0);
        let dir = under.join(format!(".simee-probe-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        std::fs::create_dir(&dir).map(|()| Room(dir))
    }

    fn file(&self, name: &str) -> io::Result<(PathBuf, File)> {
        let at = self.0.join(name);
        File::options().read(true).write(true).create_new(true).open(&at).map(|f| (at, f))
    }
}

impl Drop for Room {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The nearest of `dir` and its parents that is a directory.
fn standing(dir: &Path) -> Option<&Path> {
    dir.ancestors().find(|p| p.is_dir())
}

/// Tries the file system under `dir`, in its nearest parent that exists. Leaves nothing behind.
pub fn measure(dir: &Path) -> Volume {
    let Some(at) = standing(dir) else {
        return Volume { path: dir.display().to_string(), problem: Some("no such directory".into()), ..Volume::default() };
    };
    let mounted = mounted(at);
    let mut v = Volume {
        path: at.display().to_string(),
        kind: mounted.kind,
        network: mounted.network,
        free_bytes: mounted.free,
        exec: mounted.exec,
        ..Volume::default()
    };
    let room = match Room::new(at) {
        Ok(r) => r,
        Err(e) => {
            v.problem = Some(e.to_string());
            return v;
        }
    };
    v.clones = clones(&room).ok();
    (v.holes, v.punch) = holes(&room).map_or((None, None), |(h, p)| (Some(h), if h { p } else { Some(false) }));
    v.locks = locks(&room).ok();
    v.sockets = sockets(&room);
    // Where owners are ignored every user is each file's owner, whatever its mode says.
    v.modes = if mounted.owners == Some(false) { Some(false) } else { private(&room).ok() };
    v.case_sensitive = room.file("CaSe").ok().map(|_| !room.0.join("cAsE").exists());
    v.rename = rename(&room).ok();
    v.fsync = room.file("sync").ok().map(|(_, f)| f.sync_all().is_ok());
    if v.clones == Some(false) {
        v.write_bytes_per_s = speed(&room).ok();
    }
    v
}

/// Bytes a second, from a file of [`SIZE`] written and synced.
fn speed(room: &Room) -> io::Result<u64> {
    let (_, f) = room.file("speed")?;
    let block = uneven(1 << 20);
    let start = std::time::Instant::now();
    for _ in 0..SIZE / block.len() as u64 {
        io::Write::write_all(&mut &f, &block)?;
    }
    f.sync_all()?;
    Ok((SIZE as f64 / start.elapsed().as_secs_f64().max(1e-6)) as u64)
}

/// The device in AVD directory `home` whose files take the most space.
pub fn largest_device(home: &Path) -> Option<DeviceSize> {
    let avds = std::fs::read_dir(home).ok()?.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "avd"));
    let sized = avds.filter_map(|p| Some(DeviceSize { name: p.file_stem()?.to_str()?.to_owned(), bytes: taken(&p) }));
    sized.max_by_key(|d| d.bytes)
}

/// The space the files under `dir` take, links not followed.
fn taken(dir: &Path) -> u64 {
    let entries = std::fs::read_dir(dir).into_iter().flatten().flatten();
    let of = |e: std::fs::DirEntry| match e.metadata() {
        Ok(m) if m.is_dir() => taken(&e.path()),
        Ok(m) if m.is_file() => sim_core::hostfs::allocated_bytes(&m),
        _ => 0,
    };
    entries.map(of).sum()
}

/// `len` bytes that aren't all one: a file system that compresses would store those in nothing.
fn uneven(len: u32) -> Vec<u8> {
    (0..len / 4).flat_map(|i| i.wrapping_mul(0x9E37_79B1).to_le_bytes()).collect()
}

fn clones(room: &Room) -> io::Result<bool> {
    let (from, f) = room.file("clone-from")?;
    io::Write::write_all(&mut &f, &[7; 4096])?;
    let kind = clone::clone_file(&from, &room.0.join("clone-to")).map_err(io::Error::other)?;
    Ok(kind == CloneKind::Reflink)
}

/// Whether a file's unwritten range takes no space, and whether a written one can be given back.
fn holes(room: &Room) -> io::Result<(bool, Option<bool>)> {
    let (_, sparse) = room.file("sparse")?;
    sparse.set_len(SIZE)?;
    sparse.sync_all()?;
    let holes = emu_sparse::allocated_bytes(&sparse)? < SIZE / 2;
    let (_, full) = room.file("full")?;
    let block = uneven(1 << 20);
    io::Write::write_all(&mut &full, &block)?;
    full.sync_all()?;
    let punch = match emu_sparse::punch_hole(&full, 0, block.len() as u64) {
        Ok(()) => Some(true),
        Err(e) if emu_sparse::is_unsupported(&e) => Some(false),
        Err(_) => None,
    };
    Ok((holes, punch))
}

fn locks(room: &Room) -> io::Result<Locks> {
    let (at, f) = room.file("lock")?;
    let found = match take_lock(&f, &at) {
        Ok(()) => Locks::Work,
        Err(LockError::Held) => return Err(io::ErrorKind::WouldBlock.into()),
        // Which of the two: a lock that was taken and kept nobody out is still held here.
        Err(LockError::Unsafe(_)) if f.try_lock().is_ok() => Locks::Shared,
        Err(LockError::Unsafe(_)) => Locks::Refused,
    };
    let _ = f.unlock();
    Ok(found)
}

/// `None` where the path is too long for a socket: that says nothing about the file system, and
/// simee serves such a device's screen elsewhere (`display_link`).
fn sockets(room: &Room) -> Option<bool> {
    #[cfg(unix)]
    {
        let at = room.0.join("s");
        crate::display_link::fits(&at).then(|| crate::display_link::Listener::bind(&at).is_ok())
    }
    #[cfg(not(unix))]
    {
        let _ = room;
        None
    }
}

fn private(room: &Room) -> io::Result<bool> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let (at, _) = room.file("private")?;
        // A file system that ignores modes may refuse the change or only pretend.
        let _ = std::fs::set_permissions(&at, std::fs::Permissions::from_mode(0o600));
        Ok(std::fs::metadata(&at)?.permissions().mode() & 0o077 == 0)
    }
    #[cfg(not(unix))]
    {
        let _ = room;
        Err(io::ErrorKind::Unsupported.into())
    }
}

fn rename(room: &Room) -> io::Result<bool> {
    let (old, new) = (room.0.join("old"), room.0.join("new"));
    std::fs::write(&old, b"old")?;
    std::fs::write(&new, b"new")?;
    Ok(std::fs::rename(&new, &old).is_ok() && std::fs::read(&old)? == b"new")
}

/// What the mount says of itself.
#[derive(Default)]
struct Mounted {
    kind: Option<String>,
    network: Option<bool>,
    exec: Option<bool>,
    free: Option<u64>,
    /// Files have owners there.
    owners: Option<bool>,
}

/// Whether `dir` is on a file system known to have no Unix sockets: exFAT and FAT.
pub fn no_sockets(dir: &Path) -> bool {
    #[cfg(target_os = "macos")]
    return matches!(mounted(dir).kind.as_deref(), Some("exfat" | "msdos"));
    #[cfg(target_os = "linux")]
    {
        // `EXFAT_SUPER_MAGIC` and `MSDOS_SUPER_MAGIC`: one call, where the mount table is a file to read.
        const FAT: [u64; 2] = [0x2011_BAB0, 0x4D44];
        rustix::fs::statfs(dir).is_ok_and(|s| FAT.contains(&(s.f_type as u64)))
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = dir;
        false
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
const NETWORK: [&str; 8] = ["nfs", "nfs4", "smbfs", "cifs", "afpfs", "9p", "ceph", "webdav"];

#[cfg(target_os = "macos")]
fn mounted(at: &Path) -> Mounted {
    /// `MNT_NOEXEC` of `sys/mount.h`.
    const NOEXEC: u32 = 4;
    /// `MNT_IGNORE_OWNERSHIP`: Finder's "Ignore ownership on this volume", usual for external drives.
    const NO_OWNERS: u32 = 0x0020_0000;
    let Ok(s) = rustix::fs::statfs(at) else { return Mounted::default() };
    let name: Vec<u8> = s.f_fstypename.iter().take_while(|c| **c != 0).map(|c| *c as u8).collect();
    let kind = String::from_utf8(name).ok();
    Mounted {
        network: kind.as_deref().map(|k| NETWORK.contains(&k)),
        exec: Some(s.f_flags & NOEXEC == 0),
        owners: Some(s.f_flags & NO_OWNERS == 0),
        free: Some(s.f_bavail.saturating_mul(u64::from(s.f_bsize))),
        kind,
    }
}

#[cfg(target_os = "linux")]
fn mounted(at: &Path) -> Mounted {
    let vfs = rustix::fs::statvfs(at).ok();
    // `statfs` gives only a number, one for ext2, ext3 and ext4: the mount table has the name.
    let kind = std::fs::read_to_string("/proc/self/mountinfo").ok().and_then(|t| kind_in(&t, &at.canonicalize().ok()?));
    Mounted {
        network: kind.as_deref().map(|k| NETWORK.contains(&k)),
        exec: vfs.as_ref().map(|s| !s.f_flag.contains(rustix::fs::StatVfsMountFlags::NOEXEC)),
        free: vfs.map(|s| s.f_bavail.saturating_mul(s.f_frsize)),
        owners: None,
        kind,
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn mounted(_: &Path) -> Mounted {
    Mounted::default()
}

/// The file system type `mountinfo` gives for `at`: that of the deepest mount point above it, the
/// last one mounted there.
#[cfg(any(target_os = "linux", test))]
fn kind_in(mountinfo: &str, at: &Path) -> Option<String> {
    let mut best: Option<(usize, &str)> = None;
    for line in mountinfo.lines() {
        let Some((mount, fs)) = line.split_once(" - ") else { continue };
        let Some(point) = mount.split(' ').nth(4) else { continue };
        let point = point.replace("\\040", " ").replace("\\011", "\t").replace("\\134", "\\");
        let depth = Path::new(&point).components().count();
        if at.starts_with(&point) && best.is_none_or(|(d, _)| depth >= d) {
            best = fs.split(' ').next().map(|k| (depth, k));
        }
    }
    best.map(|(_, k)| k.to_owned())
}

#[cfg(test)]
#[path = "volume_tests.rs"]
mod tests;
