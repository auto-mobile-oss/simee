//! A scratch directory for a test: made fresh under the host's temp directory and removed when
//! it drops, panic or not (#2754). A test that names a directory under `temp_dir()` and removes
//! it at its end leaves it behind whenever an assertion fails first, and one that never removes
//! it leaves one per run.

use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

/// A fresh, empty directory named `<tag>-<pid>-<n>`, removed with everything in it on drop.
#[derive(Debug)]
pub struct Scratch(PathBuf);

impl Scratch {
    /// Makes the directory. Panics when it can't: only tests use this.
    pub fn new(tag: &str) -> Scratch {
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!("{tag}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display()));
        Scratch(dir)
    }

    /// The directory.
    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl Deref for Scratch {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.0
    }
}

impl AsRef<Path> for Scratch {
    fn as_ref(&self) -> &Path {
        &self.0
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
