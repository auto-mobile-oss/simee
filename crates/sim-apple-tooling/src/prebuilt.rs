//! Simulator helpers that came with simee already built (#3666). simee compiles its in-device
//! programs, the libraries it inserts and the audio helper on first use, which needs Xcode's
//! toolchain and simulator SDKs and takes seconds. A release puts them in [`DIR`] beside `simee`,
//! each under the name its build has in the cache. That name holds a hash of the source, so one
//! built from other sources is never used and the build on this Mac runs instead.
//!
//! One that matches is copied to where the build would have put it: a device keeps a library's path
//! while it runs, and an upgrade removes the release's own copy.

use std::io;
use std::path::{Path, PathBuf};

/// The directory of prebuilt helpers.
pub const DIR: &str = "ios-helpers";

/// The directories to look in for `exe`: beside it and one up (`target/ios-helpers` for
/// `target/release/simee`), links to it followed (Homebrew's `bin/simee` is one).
fn dirs(exe: &Path) -> Vec<PathBuf> {
    let exe = std::fs::canonicalize(exe).unwrap_or_else(|_| exe.to_owned());
    exe.ancestors().skip(1).take(2).map(|d| d.join(DIR)).collect()
}

fn find(exe: &Path, file: &str) -> Option<PathBuf> {
    dirs(exe).into_iter().map(|d| d.join(file)).find(|p| p.is_file())
}

/// How many prebuilt helpers this process has beside it.
pub fn count() -> usize {
    let dirs = std::env::current_exe().map(|e| dirs(&e)).unwrap_or_default();
    dirs.iter().find_map(|d| std::fs::read_dir(d).ok()).map_or(0, |entries| entries.flatten().filter(|e| e.path().is_file()).count())
}

/// Puts the prebuilt helper named as `out` is at `out`; false when there is none to use.
pub fn take(out: &Path) -> bool {
    std::env::current_exe().is_ok_and(|exe| take_for(&exe, out))
}

fn take_for(exe: &Path, out: &Path) -> bool {
    out.file_name().and_then(|n| n.to_str()).and_then(|file| find(exe, file)).is_some_and(|from| place(&from, out).is_ok())
}

/// Copies `from` to `out` in one rename: another process may be about to run it.
fn place(from: &Path, out: &Path) -> io::Result<()> {
    if let Some(dir) = out.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut tmp = out.as_os_str().to_owned();
    tmp.push(format!(".copying-{}", std::process::id()));
    let tmp = PathBuf::from(tmp);
    let copied = std::fs::copy(from, &tmp).and_then(|_| std::fs::rename(&tmp, out));
    if copied.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    copied
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_helper_is_taken_by_its_hashed_name_from_beside_simee_or_one_up() {
        let root = std::env::temp_dir().join(format!("simee-prebuilt-{}", std::process::id()));
        let exe = root.join("target/release/simee");
        for dir in ["target/release/ios-helpers", "target/ios-helpers", "cache"] {
            std::fs::create_dir_all(root.join(dir)).expect("dir");
        }
        std::fs::write(&exe, "").expect("exe");
        std::fs::write(root.join("target/release/ios-helpers/axserver-01"), "beside").expect("beside");
        std::fs::write(root.join("target/ios-helpers/axserver-02"), "one up").expect("one up");
        let take = |name: &str| {
            let out = root.join("cache").join(name);
            take_for(&exe, &out).then(|| std::fs::read_to_string(&out).expect("copied"))
        };
        assert_eq!(take("axserver-01").as_deref(), Some("beside"));
        assert_eq!(take("axserver-02").as_deref(), Some("one up"));
        assert_eq!(take("axserver-03"), None, "built from other sources");
        assert_eq!(std::fs::read_dir(root.join("cache")).expect("cache").count(), 2, "no temporary file is left");
        #[cfg(unix)]
        {
            let link = root.join("bin/simee");
            std::fs::create_dir_all(root.join("bin")).expect("bin");
            std::os::unix::fs::symlink(&exe, &link).expect("link");
            let out = root.join("cache/again");
            assert!(!take_for(&link, &out));
            std::fs::write(root.join("target/release/ios-helpers/again"), "linked").expect("helper");
            assert!(take_for(&link, &out), "through a link, as Homebrew's");
        }
        let _ = std::fs::remove_dir_all(&root);
    }
}
