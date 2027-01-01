//! File and process operations whose std spelling is unix-only: positional reads and writes
//! (`pread`, `pwrite`), the space a file takes on disk, the `stat` fields, permission modes and
//! process groups.
//!
//! On unix these are std's own traits. On Windows they are stand-ins that let the code compile
//! and run, each documented where it only approximates: [`FileExt`] is over `seek_read` and
//! `seek_write`, which move the file's cursor (don't mix them with `Read`/`Write` on one
//! handle); [`MetadataExt`] has no inode or change time ([`file_id`] tells files apart); [`PermissionsExt`] only knows read-only;
//! [`OpenOptionsExt::mode`], [`DirBuilderExt::mode`] and [`CommandExt::process_group`] do nothing.
//! A directory that must be private there is made with [`PRIVATE_DIR_SDDL`] instead.

use std::fs::Metadata;

#[cfg(unix)]
pub use std::os::unix::fs::{DirBuilderExt, FileExt, MetadataExt, OpenOptionsExt, PermissionsExt};
#[cfg(unix)]
pub use std::os::unix::process::CommandExt;

#[cfg(windows)]
pub use windows::{CommandExt, DirBuilderExt, FileExt, MetadataExt, OpenOptionsExt, PermissionsExt};

/// The security descriptor, as SDDL, a directory unix would make 0700 gets on Windows, where
/// [`DirBuilderExt::mode`] does nothing: a protected list (`P`: nothing comes from the parent)
/// giving full access to SYSTEM, the Administrators and the directory's owner (Owner Rights) and
/// nobody else, inherited by every file and folder made in it (`OICI`). The parent alone isn't
/// enough: `%TEMP%` is the profile's for a user but `C:\Windows\Temp` for a service running as
/// SYSTEM, and `SIMEE_STATE_DIR` or an AVD home can name a shared folder. CPython's `os.mkdir`
/// with mode 0o700 does the same since 3.12.4 (CVE-2024-4030). `sim-winpipe`'s
/// `create_dir_with_sddl` makes a directory with it.
pub const PRIVATE_DIR_SDDL: &str = "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;OW)";

/// The `CreateProcess` flag that makes a child the root of its own process group, the target of
/// `GenerateConsoleCtrlEvent` (its group id is the child's PID).
pub const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;

/// Starts `command`'s child in its own console process group on Windows, so a Ctrl+Break can be
/// sent to it alone. Does nothing on unix, where `kill -INT <pid>` reaches one process.
///
/// Unlike unix, the child also stops answering Ctrl+C: `CREATE_NEW_PROCESS_GROUP` disables it for
/// the new group (Ctrl+Break still works), so a user's Ctrl+C in the parent's console doesn't
/// reach an emulator started this way; the parent stops it.
pub fn own_console_group(command: &mut std::process::Command) -> &mut std::process::Command {
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(command, CREATE_NEW_PROCESS_GROUP);
    command
}

/// Runs `read` until it stops failing with `PermissionDenied`, at most `attempts` times, a
/// millisecond apart. On Windows, opening a file while a rename replaces it can fail with
/// `ERROR_ACCESS_DENIED` (the old file is pending deletion), so a reader of an atomically
/// rewritten file sees an error instead of the old or the new contents; the next try succeeds.
pub fn retry_denied<T>(attempts: u32, mut read: impl FnMut() -> std::io::Result<T>) -> std::io::Result<T> {
    let mut tries = 1;
    loop {
        match read() {
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied && tries < attempts => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            done => return done,
        }
    }
}

/// `std::fs::read_to_string` for a file another process rewrites by rename (a token file): on
/// Windows a transient `PermissionDenied` during the rename is retried for up to about 100 ms
/// (see [`retry_denied`]); elsewhere there is one try, and a denial is a real one.
pub fn read_to_string_rewritten(path: &std::path::Path) -> std::io::Result<String> {
    let attempts = if cfg!(windows) { 100 } else { 1 };
    retry_denied(attempts, || std::fs::read_to_string(path))
}

/// A held lock file that lets go with `unlock()` before it closes. A `flock` belongs to the open
/// file description, so a child another thread forked and hasn't yet `exec`ed holds a copy of it:
/// closing our descriptor alone leaves the lock held until that `exec`, and a lock taken again
/// right after sees "busy" though its owner is gone (#4637). An explicit unlock releases it for
/// every copy, on every path out of the scope, a panic included. On Windows (`LockFileEx`) the
/// same call applies. Use it for a lock taken and released within the process, not for one meant
/// to be inherited by a child or held for the life of the process.
#[derive(Debug)]
pub struct Unlocking(pub std::fs::File);

impl std::ops::Deref for Unlocking {
    type Target = std::fs::File;
    fn deref(&self) -> &std::fs::File {
        &self.0
    }
}

impl Drop for Unlocking {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

/// Makes `link` a symbolic link to `target` (`symlink(2)`). Windows answers `Unsupported`: its
/// links are typed (file or directory) and need a privilege, and nothing there calls this yet
/// (an iOS clone's links are retargeted on macOS only).
pub fn symlink(target: &std::path::Path, link: &std::path::Path) -> std::io::Result<()> {
    #[cfg(unix)]
    return std::os::unix::fs::symlink(target, link);
    #[cfg(not(unix))]
    return Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        format!("making the symbolic link {} to {} needs a unix host", link.display(), target.display()),
    ));
}

/// Gives `path` (a file or directory, not followed through a link) its owner's write permission
/// when it lacks it, and returns the permissions to put back afterwards (`None`: it was writable
/// already). Unix adds `u+w` only; Windows clears the read-only attribute.
pub fn make_owner_writable(path: &std::path::Path) -> std::io::Result<Option<std::fs::Permissions>> {
    let before = std::fs::symlink_metadata(path)?.permissions();
    #[cfg(unix)]
    let writable = (before.mode() & 0o200 == 0).then(|| std::fs::Permissions::from_mode(before.mode() | 0o200));
    #[cfg(not(unix))]
    let writable = before.readonly().then(|| {
        let mut p = before.clone();
        // Only the read-only attribute: Windows has no group or other write bits to widen.
        #[allow(clippy::permissions_set_readonly_false)]
        p.set_readonly(false);
        p
    });
    match writable {
        Some(p) => std::fs::set_permissions(path, p).map(|()| Some(before)),
        None => Ok(None),
    }
}

/// A path's raw bytes: exact on unix; Windows (UTF-16 paths) gives them as UTF-8, lossily.
pub fn os_bytes(s: &std::ffi::OsStr) -> std::borrow::Cow<'_, [u8]> {
    #[cfg(unix)]
    return std::borrow::Cow::Borrowed(std::os::unix::ffi::OsStrExt::as_bytes(s));
    #[cfg(not(unix))]
    return match s.to_string_lossy() {
        std::borrow::Cow::Borrowed(b) => std::borrow::Cow::Borrowed(b.as_bytes()),
        std::borrow::Cow::Owned(o) => std::borrow::Cow::Owned(o.into_bytes()),
    };
}

/// The path [`os_bytes`] read: exact on unix; Windows reads the bytes as UTF-8, lossily.
pub fn os_from_bytes(bytes: Vec<u8>) -> std::ffi::OsString {
    #[cfg(unix)]
    return std::os::unix::ffi::OsStringExt::from_vec(bytes);
    #[cfg(not(unix))]
    return String::from_utf8_lossy(&bytes).into_owned().into();
}

/// Which file `file` is: the same for two handles of one file. `st_dev` and `st_ino` on unix, the volume's serial number and
/// the file's index on it on Windows, where [`MetadataExt`] has neither. NTFS gives every file its own index; ReFS and some
/// network drives may give two files one, so there different files may look the same.
#[cfg(any(unix, windows))]
pub fn file_id(file: &std::fs::File) -> std::io::Result<(u64, u64)> {
    #[cfg(unix)]
    return file.metadata().map(|m| (m.dev(), m.ino()));
    #[cfg(windows)]
    return emu_sparse::file_id(file);
}

/// What is at `path` and its [`file_id`], from one look, so both are of the same file. Of a link, the link itself, as
/// `symlink_metadata` has it.
#[cfg(any(unix, windows))]
pub fn look(path: &std::path::Path) -> std::io::Result<(Metadata, (u64, u64))> {
    #[cfg(unix)]
    return std::fs::symlink_metadata(path).map(|m| {
        let id = (m.dev(), m.ino());
        (m, id)
    });
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        // As std's `symlink_metadata` opens it: no access to its contents, a directory too, and the link itself.
        let mut open = std::fs::OpenOptions::new();
        open.access_mode(0).custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT);
        let file = open.open(path)?;
        Ok((file.metadata()?, file_id(&file)?))
    }
}

/// Bytes the filesystem allocated to the file (`st_blocks`), so a sparse file counts its data
/// only. Windows reports the length: std has no allocated size there.
pub fn allocated_bytes(meta: &Metadata) -> u64 {
    #[cfg(unix)]
    return std::os::unix::fs::MetadataExt::blocks(meta) * 512;
    #[cfg(not(unix))]
    return meta.len();
}

#[cfg(windows)]
mod windows {
    use std::fs::{Metadata, Permissions};
    use std::io;
    use std::os::windows::fs::FileExt as WindowsFileExt;
    use std::process::Command;
    use std::time::UNIX_EPOCH;

    /// `stat` fields on Windows: the modification time and size as unix has them, no inode
    /// (`ino` and `dev` are always 0, so a stamp built from them leans on the other fields), no change time.
    pub trait MetadataExt {
        fn ino(&self) -> u64;
        fn dev(&self) -> u64;
        fn size(&self) -> u64;
        fn mtime(&self) -> i64;
        fn mtime_nsec(&self) -> i64;
    }

    impl MetadataExt for Metadata {
        fn ino(&self) -> u64 {
            0
        }

        fn dev(&self) -> u64 {
            0
        }

        fn size(&self) -> u64 {
            self.len()
        }

        fn mtime(&self) -> i64 {
            self.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs() as i64)
        }

        fn mtime_nsec(&self) -> i64 {
            self.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| i64::from(d.subsec_nanos()))
        }
    }

    /// Permission bits on Windows know only read-only: `0o555` when it is, `0o755` otherwise (a
    /// file there is executable by its extension, which a mode doesn't say). Nothing sets a
    /// mode: `from_mode` doesn't exist there.
    pub trait PermissionsExt {
        fn mode(&self) -> u32;
    }

    impl PermissionsExt for Permissions {
        fn mode(&self) -> u32 {
            if self.readonly() { 0o555 } else { 0o755 }
        }
    }

    /// Creation modes don't exist on Windows: `mode` is accepted and ignored. A file made in the
    /// per-user temp directory is private by that directory's ACL.
    pub trait OpenOptionsExt {
        fn mode(&mut self, mode: u32) -> &mut Self;
    }

    impl OpenOptionsExt for std::fs::OpenOptions {
        fn mode(&mut self, _mode: u32) -> &mut Self {
            self
        }
    }

    /// Directory modes don't exist on Windows either: `mode` is accepted and ignored. A directory
    /// under the user's profile is private by its ACL.
    pub trait DirBuilderExt {
        fn mode(&mut self, mode: u32) -> &mut Self;
    }

    impl DirBuilderExt for std::fs::DirBuilder {
        fn mode(&mut self, _mode: u32) -> &mut Self {
            self
        }
    }

    /// Process groups don't exist on Windows: `process_group` is accepted and ignored. A child
    /// that must be killed with everything it starts goes in a Job Object instead
    /// (`sim_winpipe::Job`, which `sim-api`'s `procgroup` picks per host).
    pub trait CommandExt {
        fn process_group(&mut self, pgroup: i32) -> &mut Command;
    }

    impl CommandExt for Command {
        fn process_group(&mut self, _pgroup: i32) -> &mut Command {
            self
        }
    }

    pub trait FileExt {
        fn read_at(&self, buf: &mut [u8], offset: u64) -> io::Result<usize>;
        fn write_at(&self, buf: &[u8], offset: u64) -> io::Result<usize>;

        fn read_exact_at(&self, mut buf: &mut [u8], mut offset: u64) -> io::Result<()> {
            while !buf.is_empty() {
                match self.read_at(buf, offset) {
                    Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
                    Ok(n) => (buf, offset) = (&mut buf[n..], offset + n as u64),
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                    Err(e) => return Err(e),
                }
            }
            Ok(())
        }

        fn write_all_at(&self, mut buf: &[u8], mut offset: u64) -> io::Result<()> {
            while !buf.is_empty() {
                match self.write_at(buf, offset) {
                    Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                    Ok(n) => (buf, offset) = (&buf[n..], offset + n as u64),
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                    Err(e) => return Err(e),
                }
            }
            Ok(())
        }
    }

    /// Windows' `seek_read` and `seek_write` move the file's cursor and `pread` and `pwrite` don't;
    /// callers rely on that (a sequential reader after a positional peek at the header or trailer).
    /// The cursor is put back afterwards. Two threads using the cursor and positions on one handle
    /// at once can still disturb each other's cursor, never each other's positional results.
    fn keeping_cursor<T>(file: &std::fs::File, op: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
        use std::io::{Seek, SeekFrom};
        let mut file = file;
        let cursor = file.stream_position()?;
        let done = op();
        file.seek(SeekFrom::Start(cursor))?;
        done
    }

    impl FileExt for std::fs::File {
        fn read_at(&self, buf: &mut [u8], offset: u64) -> io::Result<usize> {
            keeping_cursor(self, || self.seek_read(buf, offset))
        }

        fn write_at(&self, buf: &[u8], offset: u64) -> io::Result<usize> {
            keeping_cursor(self, || self.seek_write(buf, offset))
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::process::Command;

    use super::*;

    #[test]
    fn unlocking_releases_the_lock_for_a_copy_of_the_descriptor_that_stays_open() {
        let path = std::env::temp_dir().join(format!("simee-unlocking-{}.lock", std::process::id()));
        let open = || std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(&path).expect("open");
        let held = Unlocking(open());
        held.try_lock().expect("taken");
        // What a forked child holds until it execs: another descriptor of the same open file.
        let copy = held.try_clone().expect("dup");
        let other = open();
        assert!(matches!(other.try_lock(), Err(std::fs::TryLockError::WouldBlock)), "held while the guard lives");
        drop(held);
        assert!(other.try_lock().is_ok(), "freed by the guard, not by the copy's close");
        drop(copy);
        std::fs::remove_file(&path).ok();
    }

    /// Not by what a file has in it, nor its size: on Windows too.
    #[test]
    fn files_are_told_apart() {
        let dir = std::env::temp_dir().join(format!("simee-file-id-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let (one, other, name) = (dir.join("one"), dir.join("other"), dir.join("name"));
        std::fs::write(&one, "same").expect("write");
        std::fs::write(&other, "same").expect("write");
        let id = |p: &std::path::Path| file_id(&std::fs::File::open(p).expect("open")).expect("id");
        let path_id = |p: &std::path::Path| look(p).expect("look").1;
        assert_eq!((id(&one), path_id(&one)), (id(&one), id(&one)));
        assert!(look(&one).expect("look").0.is_file() && look(&dir).expect("look").0.is_dir());
        assert_ne!(id(&one), id(&other));
        assert_ne!(path_id(&dir), id(&one));
        std::fs::hard_link(&one, &name).expect("a second name");
        assert_eq!(path_id(&name), id(&one));
        // A link is itself. Windows lets only some accounts make one.
        std::fs::remove_file(&name).expect("remove");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&one, &name).expect("link");
        #[cfg(windows)]
        if let Err(e) = std::os::windows::fs::symlink_file(&one, &name) {
            eprintln!("files_are_told_apart: skipped the part about links: this account can't make one ({e})");
            std::fs::remove_dir_all(&dir).ok();
            return;
        }
        assert_eq!(id(&name), id(&one));
        assert_ne!(path_id(&name), id(&one));
        let link = look(&name).expect("look").0;
        assert!(link.is_symlink() && !link.is_file());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_denied_read_is_retried_until_it_succeeds_or_runs_out() {
        let mut calls = 0;
        let got = retry_denied(5, || {
            calls += 1;
            if calls < 3 { Err(io::ErrorKind::PermissionDenied.into()) } else { Ok(calls) }
        });
        assert_eq!(got.expect("third try"), 3);
        let mut calls = 0;
        let err = retry_denied(4, || -> io::Result<()> {
            calls += 1;
            Err(io::ErrorKind::PermissionDenied.into())
        });
        assert_eq!((calls, err.expect_err("gives up").kind()), (4, io::ErrorKind::PermissionDenied));
        let mut calls = 0;
        let err = retry_denied(4, || -> io::Result<()> {
            calls += 1;
            Err(io::ErrorKind::NotFound.into())
        });
        assert_eq!((calls, err.expect_err("not retried").kind()), (1, io::ErrorKind::NotFound));
    }

    #[test]
    fn positional_io_leaves_the_cursor_where_it_was() {
        use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
        let path = std::env::temp_dir().join(format!("hostfs-cursor-{}", std::process::id()));
        let mut f = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(true).open(&path).expect("open");
        f.write_all(b"0123456789").expect("write");
        f.seek(SeekFrom::Start(2)).expect("seek");
        let mut tail = [0u8; 3];
        f.read_exact_at(&mut tail, 7).expect("pread");
        assert_eq!(&tail, b"789");
        f.write_all_at(b"ab", 8).expect("pwrite");
        let mut next = [0u8; 2];
        f.read_exact(&mut next).expect("sequential");
        assert_eq!(&next, b"23", "the cursor stayed at 2");
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn a_console_group_request_is_accepted_everywhere() {
        let mut command = Command::new("any");
        own_console_group(&mut command);
        assert_eq!(CREATE_NEW_PROCESS_GROUP, 0x200, "CREATE_NEW_PROCESS_GROUP's documented value");
    }

    #[test]
    fn a_process_group_request_is_accepted_everywhere() {
        let mut command = Command::new("any");
        command.process_group(0);
        std::fs::OpenOptions::new().mode(0o600);
    }

    #[test]
    fn a_private_dir_is_for_system_the_administrators_and_its_owner_alone_and_passes_that_down() {
        let list = PRIVATE_DIR_SDDL.strip_prefix("D:P").expect("a protected DACL and nothing else (no owner, group or SACL)");
        let entries: Vec<Vec<&str>> = list
            .strip_prefix('(')
            .and_then(|l| l.strip_suffix(')'))
            .expect("entries")
            .split(")(")
            .map(|e| e.split(';').collect())
            .collect();
        let trustees: Vec<&str> = entries.iter().map(|e| e[5]).collect();
        assert_eq!(trustees, ["SY", "BA", "OW"], "SYSTEM, Administrators, Owner Rights; never Everyone (WD) or Users (BU)");
        for entry in &entries {
            // Allow, inherited by files and folders, full access, no object types.
            assert_eq!(entry[..5], ["A", "OICI", "FA", "", ""], "{entry:?}");
        }
    }

    #[test]
    fn positional_io_round_trips_and_reports_a_short_file() {
        let path = std::env::temp_dir().join(format!("sim-core-positional-{}", std::process::id()));
        let f = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(true).open(&path).expect("create");
        f.write_all_at(b"hello", 10).expect("write past the end");
        f.write_all_at(b"HE", 10).expect("overwrite");
        let mut back = [0u8; 15];
        f.read_exact_at(&mut back, 0).expect("read");
        assert_eq!(&back[..10], &[0; 10], "the gap reads as zeroes");
        assert_eq!(&back[10..], b"HEllo");
        let mut tail = [0u8; 4];
        assert_eq!(f.read_at(&mut tail, 13).expect("short read"), 2);
        assert_eq!(f.read_exact_at(&mut tail, 13).expect_err("past the end").kind(), io::ErrorKind::UnexpectedEof);
        let meta = f.metadata().expect("meta");
        assert!(allocated_bytes(&meta) > 0);
        assert_eq!(meta.size(), 15);
        assert!(meta.mtime() > 1_600_000_000, "modified after 2020");
        assert_ne!(meta.permissions().mode() & 0o200, 0, "a writable file");
        let _ = std::fs::remove_file(&path);
    }
}
