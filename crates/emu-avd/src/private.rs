//! The modes of simee's own state beside an AVD (#1553): `<avd>/simee/` holds the console and emu
//! logs, the display socket, frame rings and the last frame's thumbnail, any of which can show
//! what is on the device's screen. The directory is the user's alone (0700) and so are the files
//! in it that hold screen content or logs (0600). Every program that makes the directory or such
//! a file (emu, its launcher, the API's thumbnail) goes through here, so the mode is decided once.
//!
//! On Windows modes don't exist (`sim_core::hostfs`): [`private_dir`] makes the directory with
//! its own access list instead (`sim_core::hostfs::PRIVATE_DIR_SDDL`), which the files made in
//! it inherit, and [`private_file`] only creates.

use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

#[cfg(not(windows))]
use sim_core::hostfs::DirBuilderExt as _;
use sim_core::hostfs::OpenOptionsExt as _;

/// The mode simee's private directories get.
pub const DIR_MODE: u32 = 0o700;
/// The mode simee's private files get.
pub const FILE_MODE: u32 = 0o600;

/// The mode an existing entry is tightened to, or `None` when it is left as it is: only one this
/// user owns (another's isn't ours to change, and a chmod would fail anyway) and only when group
/// or others have any access. `private` is the mode it should have ([`DIR_MODE`], [`FILE_MODE`]);
/// the owner's own bits are kept beyond it (a directory the user made 0750 becomes 0700, a file
/// they made executable keeps its execute bit).
pub fn tightened(owner: u32, mode: u32, me: u32, private: u32) -> Option<u32> {
    (owner == me && mode & 0o077 != 0).then_some((mode & 0o7700) | (private & 0o700))
}

/// Whether simee may write in a directory owned by `owner` when it runs as `me`: only in its own.
/// Another user's directory (even one left 0777) is refused, since its owner could unlink or
/// replace the socket and logs simee puts there. Root gets no exception: a user-owned directory
/// is just as open to that user's swaps when root writes in it.
pub fn owned(owner: u32, me: u32) -> bool {
    owner == me
}

/// Makes `dir` (and any missing parents) as this user's private directory, and tightens one that
/// was already there with a wider mode when it is the user's own ([`tightened`]). A directory
/// another user owns is refused ([`owned`]) with `PermissionDenied`. A link there is followed: its
/// target must be the user's own directory too, and it is never chmodded (the user put it there,
/// pointing at a directory they chose).
///
/// On Windows the directory is made with `sim_core::hostfs::PRIVATE_DIR_SDDL`'s access list (the
/// parents it needs with their inherited one); one that was already there is left as it is.
pub fn private_dir(dir: &Path) -> io::Result<()> {
    #[cfg(windows)]
    if !dir.is_dir() {
        if let Some(parent) = dir.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        // Made by another process in between: there now, which `create_dir_all` allows too.
        if let Err(e) = sim_winpipe::create_dir_with_sddl(dir, sim_core::hostfs::PRIVATE_DIR_SDDL)
            && !(e.kind() == io::ErrorKind::AlreadyExists && dir.is_dir())
        {
            return Err(e);
        }
    }
    #[cfg(not(windows))]
    std::fs::DirBuilder::new().recursive(true).mode(DIR_MODE).create(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
        let me = rustix::process::geteuid().as_raw();
        // The target's owner, for a link as for a directory.
        let target = std::fs::metadata(dir)?;
        if !owned(target.uid(), me) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "{} is owned by another user (uid {}, not {me}); simee writes its logs and display socket only in a directory it owns",
                    dir.display(),
                    target.uid()
                ),
            ));
        }
        let meta = std::fs::symlink_metadata(dir)?;
        if meta.is_dir()
            && let Some(mode) = tightened(meta.uid(), meta.mode(), me, DIR_MODE)
        {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode))?;
        }
    }
    Ok(())
}

/// `<avd>/simee`, made or tightened as [`private_dir`] does, for a program about to write in it.
pub fn private_state_dir(avd_dir: &Path) -> io::Result<PathBuf> {
    let dir = crate::state_dir(avd_dir);
    private_dir(&dir)?;
    Ok(dir)
}

/// Opens `path` to write from the start (created, or truncated) as the user's alone: a new file is
/// made 0600, and one left from before with a wider mode is tightened ([`tightened`]) before
/// anything is written to it. For logs and anything else that can carry screen content.
pub fn private_file(path: &Path) -> io::Result<File> {
    let f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(FILE_MODE).open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
        let meta = f.metadata()?;
        if let Some(mode) = tightened(meta.uid(), meta.mode(), rustix::process::geteuid().as_raw(), FILE_MODE) {
            f.set_permissions(std::fs::Permissions::from_mode(mode))?;
        }
    }
    Ok(f)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_users_own_wider_entries_are_tightened() {
        assert_eq!(tightened(501, 0o40755, 501, DIR_MODE), Some(0o700), "a directory emu made 0755");
        assert_eq!(tightened(501, 0o40750, 501, DIR_MODE), Some(0o700));
        assert_eq!(tightened(501, 0o40700, 501, DIR_MODE), None, "already private");
        assert_eq!(tightened(502, 0o40777, 501, DIR_MODE), None, "another user's: not ours to change");
        assert_eq!(tightened(501, 0o100644, 501, FILE_MODE), Some(0o600), "a log made 0644");
        assert_eq!(tightened(501, 0o100755, 501, FILE_MODE), Some(0o700), "the owner's execute bit stays");
        assert_eq!(tightened(501, 0o100600, 501, FILE_MODE), None);
    }

    #[test]
    fn only_the_users_own_directory_is_written_in() {
        assert!(owned(501, 501));
        assert!(!owned(502, 501), "another user's, whatever its mode: refused");
        assert!(!owned(501, 0), "root writes only in root's own");
        assert!(owned(0, 0));
    }

    #[cfg(unix)]
    #[test]
    fn a_directory_another_user_owns_is_refused() {
        // Something on every unix host that this user doesn't own: `/` is root's. As root (a
        // container's CI), there is nothing to refuse, so the check is the pure one above.
        if rustix::process::geteuid().is_root() {
            return;
        }
        let e = private_dir(Path::new("/")).expect_err("refused");
        assert_eq!(e.kind(), io::ErrorKind::PermissionDenied);
        assert!(e.to_string().contains("owned by another user"), "{e}");
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_another_users_directory_is_refused() {
        if rustix::process::geteuid().is_root() {
            return;
        }
        let avd = tmp("foreign-link");
        std::os::unix::fs::symlink("/", avd.join("simee")).expect("link");
        let e = private_state_dir(&avd).expect_err("refused");
        assert_eq!(e.kind(), io::ErrorKind::PermissionDenied);
        assert!(e.to_string().contains("simee"), "names the path: {e}");
        let _ = std::fs::remove_dir_all(avd);
    }

    #[cfg(windows)]
    #[test]
    fn the_state_dir_is_made_with_a_private_access_list_on_windows() {
        let avd = std::env::temp_dir().join(format!("emu-avd-private-acl-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&avd);
        std::fs::create_dir_all(&avd).expect("avd");
        let dir = private_state_dir(&avd).expect("made");
        let dacl = sim_winpipe::path_dacl(&dir).expect("dacl");
        assert!(dacl.protected, "nothing inherited from the AVD directory: {dacl:?}");
        let sids: Vec<String> = dacl.entries.expect("a list").into_iter().map(|e| e.sid).collect();
        assert_eq!(sids, ["S-1-5-18", "S-1-5-32-544", "S-1-3-4"], "SYSTEM, Administrators, its owner");
        // Again with the directory there: fine, and still the same list.
        private_state_dir(&avd).expect("again");
        assert!(sim_winpipe::path_dacl(&dir).expect("dacl").protected);
        // Parents that are missing are made too, as on unix.
        let deep = avd.join("a").join("b");
        private_dir(&deep).expect("with parents");
        assert!(sim_winpipe::path_dacl(&deep).expect("dacl").protected);
        let _ = std::fs::remove_dir_all(avd);
    }

    #[cfg(unix)]
    fn tmp(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("emu-avd-private-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("tmp");
        dir
    }

    #[cfg(unix)]
    fn mode(p: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::symlink_metadata(p).expect("stat").permissions().mode() & 0o7777
    }

    #[cfg(unix)]
    #[test]
    fn the_state_dir_is_made_private_and_a_wider_one_tightened() {
        use std::os::unix::fs::PermissionsExt as _;
        let avd = tmp("dir");
        let dir = private_state_dir(&avd).expect("made");
        assert_eq!((dir.clone(), mode(&dir)), (avd.join("simee"), 0o700), "made 0700");
        // As emu (and the launcher) used to make it: 0755, other users could list the files.
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).expect("widen");
        std::fs::write(dir.join("console.log"), "kept").expect("log");
        private_state_dir(&avd).expect("again");
        assert_eq!(mode(&dir), 0o700, "tightened");
        assert_eq!(std::fs::read_to_string(dir.join("console.log")).expect("read"), "kept", "its files are left");
        // The AVD directory itself (the stock emulator's) is never touched.
        let avd_mode = mode(&avd);
        private_state_dir(&avd).expect("once more");
        assert_eq!(mode(&avd), avd_mode);
        let _ = std::fs::remove_dir_all(avd);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_the_users_own_directory_is_followed_but_not_chmodded() {
        use std::os::unix::fs::PermissionsExt as _;
        let root = tmp("link");
        let target = root.join("elsewhere");
        std::fs::create_dir(&target).expect("target");
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755)).expect("mode");
        let avd = root.join("a.avd");
        std::fs::create_dir(&avd).expect("avd");
        std::os::unix::fs::symlink(&target, avd.join("simee")).expect("link");
        private_state_dir(&avd).expect("followed");
        assert_eq!(mode(&target), 0o755, "a link to the user's own directory: allowed, left as it is");
        let _ = std::fs::remove_dir_all(root);
    }

    #[cfg(unix)]
    #[test]
    fn a_private_file_is_made_0600_and_a_wider_one_tightened_and_truncated() {
        use std::io::Write as _;
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tmp("file");
        let log = dir.join("emu.log");
        private_file(&log).expect("new").write_all(b"one").expect("write");
        assert_eq!(mode(&log), 0o600, "made 0600");
        std::fs::set_permissions(&log, std::fs::Permissions::from_mode(0o644)).expect("widen");
        private_file(&log).expect("again").write_all(b"two").expect("write");
        assert_eq!((mode(&log), std::fs::read_to_string(&log).expect("read")), (0o600, "two".into()), "tightened, from the start");
        let _ = std::fs::remove_dir_all(dir);
    }
}
