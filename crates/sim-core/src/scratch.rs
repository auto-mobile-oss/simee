//! A scratch directory for a test: made fresh under the host's temp directory and removed when
//! it drops, panic or not (#2754). A test that names a directory under `temp_dir()` and removes
//! it at its end leaves it behind whenever an assertion fails first, and one that never removes
//! it leaves one per run.

use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

/// A fresh, empty directory named `<tag>-<pid>-<n>` (the next `n` when another process already
/// holds the name), removed with everything in it on drop.
#[derive(Debug)]
pub struct Scratch(PathBuf);

impl Scratch {
    /// Makes the directory. Panics when it can't: only tests use this.
    pub fn new(tag: &str) -> Scratch {
        Scratch::under(&std::env::temp_dir(), tag)
    }

    fn under(base: &Path, tag: &str) -> Scratch {
        static N: AtomicU32 = AtomicU32::new(0);
        std::fs::create_dir_all(base).unwrap_or_else(|e| panic!("{}: {e}", base.display()));
        // `create_dir` fails on a directory that exists, so a name another process holds is never
        // taken or emptied: a sandbox that gives each test process its own pid namespace
        // (Bazel's) can run two processes with the same pid against one temp directory.
        loop {
            let dir = base.join(format!("{tag}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
            match std::fs::create_dir(&dir) {
                Ok(()) => return Scratch(dir),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => panic!("{}: {e}", dir.display()),
            }
        }
    }

    /// Like [`Scratch::new`], but under `/tmp` when the host's temp directory is long: a test
    /// that binds a Unix socket in it needs a path that fits `sockaddr_un` (104 bytes on macOS),
    /// and build wrappers point `TMPDIR` at long private directories.
    pub fn short(tag: &str) -> Scratch {
        #[cfg(unix)]
        if std::env::temp_dir().as_os_str().len() > 40 {
            return Scratch::under(Path::new("/tmp"), tag);
        }
        Scratch::new(tag)
    }

    /// The directory.
    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        // A child the test started can still be writing into the directory (a script's log line
        // landing mid-removal): `remove_dir_all` then stops at "not empty" and the directory stays.
        for _ in 0..20 {
            if std::fs::remove_dir_all(&self.0).is_ok() || !self.0.exists() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
    }
}

impl Deref for Scratch {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.0
    }
}

impl From<&Scratch> for PathBuf {
    fn from(scratch: &Scratch) -> PathBuf {
        scratch.0.clone()
    }
}

impl AsRef<Path> for Scratch {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

/// A file that takes what is free on a small file system of its own, for tests of a full disk
/// (`scripts/check-volumes.sh` mounts one). Removed on drop, which waits until its space is back.
#[derive(Debug)]
pub struct Ballast(PathBuf);

impl Ballast {
    /// Fills the file system `dir` is on until it has only about `leave` bytes. Panics when it takes
    /// more than 1 GiB: that is no small file system, but somebody's disk.
    pub fn fill(dir: &Path, leave: u64) -> Ballast {
        use std::io::Write;
        // Given back at the end by its removal: a full APFS can't shorten a file.
        let room = dir.join("room");
        std::fs::write(&room, vec![0xa5u8; leave as usize]).expect("room");
        let ballast = Ballast(dir.join("ballast"));
        let mut file = std::fs::File::create_new(&ballast.0).unwrap_or_else(|e| panic!("{}: {e}", ballast.0.display()));
        let mut len = 0u64;
        for piece in [1 << 20, 4096, 512] {
            let block = vec![0xa5u8; piece];
            while file.write_all(&block).is_ok() {
                len += piece as u64;
                assert!(len < 1 << 30, "not a small file system: {}", dir.display());
            }
        }
        let _ = file.sync_all();
        std::fs::remove_file(&room).expect("some space again");
        wait_for_space(&room, leave / 2);
        ballast
    }
}

/// Waits, for at most 5 s, until `probe` can take `bytes`; removes it again. A file system may take a moment
/// to give back what a removed file had (APFS).
fn wait_for_space(probe: &Path, bytes: u64) {
    for _ in 0..100 {
        let back = std::fs::write(probe, vec![0u8; bytes as usize]);
        let _ = std::fs::remove_file(probe);
        if back.is_ok() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

impl Drop for Ballast {
    fn drop(&mut self) {
        let len = std::fs::metadata(&self.0).map_or(0, |m| m.len());
        let _ = std::fs::remove_file(&self.0);
        // At most half, so that there is space whether or not the probe's own is back yet.
        wait_for_space(&self.0.with_file_name("room"), (len / 2).min(32 << 20));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_directory_is_fresh_and_goes_on_drop() {
        let a = Scratch::new("simee-scratch-test");
        let b = Scratch::new("simee-scratch-test");
        assert_ne!(a.path(), b.path());
        std::fs::write(a.join("f"), "x").expect("write");
        let p = a.path().to_owned();
        drop(a);
        assert!(!p.exists());
        assert!(b.is_dir());
    }

    #[test]
    fn a_directory_another_process_holds_is_never_taken_or_emptied() {
        // What a second test process with the same pid would find: the first name already there.
        let base = Scratch::new("simee-scratch-held");
        let held = base.join(format!("t-{}-0", std::process::id()));
        std::fs::create_dir(&held).expect("held");
        std::fs::write(held.join("theirs"), "x").expect("write");
        let ours = Scratch::under(&base, "t");
        assert_ne!(ours.path(), held);
        assert!(held.join("theirs").is_file(), "the other process's directory is untouched");
        assert_eq!(std::fs::read_dir(&ours).expect("dir").count(), 0);
    }

    #[test]
    fn a_short_directory_fits_a_socket_path_and_goes_on_drop() {
        let s = Scratch::short("simee-scratch-short");
        assert!(s.join("api.sock").as_os_str().len() < 100, "{}", s.display());
        let p = s.path().to_owned();
        assert!(p.is_dir());
        drop(s);
        assert!(!p.exists());
    }

    #[test]
    fn a_panicking_test_still_removes_it() {
        let seen = std::sync::Mutex::new(None);
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let s = Scratch::new("simee-scratch-test-panic");
            *seen.lock().expect("lock") = Some(s.path().to_owned());
            panic!("boom");
        }));
        assert!(r.is_err());
        assert!(!seen.lock().expect("lock").take().expect("path").exists());
    }
}
